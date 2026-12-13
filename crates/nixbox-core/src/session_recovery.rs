//! The remedies that need more than queueing an op: rebuilding with
//! one-off options, pinning and prioritizing packages, undoing a failed
//! batch, bisecting one, and remembering what failed at which nixpkgs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use nixbox_config::{CheckLevel, Target};
use nixbox_nix::failure::{FailureKind, RebuildFailure, pname};
use nixbox_nix::overrides::OverridesFile;
use nixbox_nix::preflight::read_locked_nixpkgs;
use nixbox_nix::search::SearchHit;

use super::{BuildEnded, Enqueued, Session};
use crate::failure::{BACKUP_EXTENSION, Bisect, FailedRebuild, FailureRecord, RemedyContext};
use crate::op::Op;
use crate::progress::Outcome;
use crate::report::LogReporter;
use crate::telemetry;

/// What the batch being rebuilt changed, kept until it succeeds so a failure
/// can be undone.
#[derive(Debug, Clone)]
pub(super) struct BatchRecord {
	pub scope: Target,
	/// Packages the batch installed.
	pub packages: Vec<String>,
	/// Every file an op may change, as it was before the batch.
	pub files: BTreeMap<PathBuf, Option<Vec<u8>>>,
	/// The VCS journal's length before the batch.
	pub journal: usize,
	pub written: BTreeMap<PathBuf, Option<Vec<u8>>>,
	pub written_journal: usize,
}

impl BatchRecord {
	fn can_undo(&self, config: &nixbox_config::Config) -> bool {
		!self.files.is_empty()
			&& crate::vcs::journal_len(config) == self.written_journal
			&& self.files.keys().all(|path| {
				path.symlink_metadata()
					.is_ok_and(|metadata| metadata.is_file())
					&& self.written.get(path) == Some(&std::fs::read(path).ok())
			})
	}
}

impl Session {
	/// What the session knows that the remedies depend on.
	pub(super) fn remedy_context(&self, scope: Target) -> RemedyContext {
		let current = read_locked_nixpkgs(&self.engine.config.config_root());
		RemedyContext {
			can_undo: self
				.batch
				.as_ref()
				.is_some_and(|batch| batch.scope == scope && batch.can_undo(&self.engine.config)),
			last_good: self
				.last_good
				.clone()
				.filter(|good| current.as_ref().is_none_or(|now| now.rev != good.rev)),
			retried: self.network_retried,
		}
	}

	/// Refuses a remedy that has to start a rebuild while one runs, or that
	/// could not be saved.
	fn ready_to_rebuild(&self) -> Result<(), String> {
		if self.is_building() {
			return Err("Wait for the running rebuild to end first.".into());
		}
		if !self.context_available() {
			return Err("The configuration identity changed; select its target first.".into());
		}
		Ok(())
	}

	/// What a remedy's rebuild runs: a failed update runs again, so the fix
	/// lands on the new lock. Anything else rebuilds the configuration, whose
	/// switch also sets a profile-mode target's profile.
	pub(super) fn remedy_activation(&self) -> crate::Activation {
		match self.last_failure.as_ref().map(|failed| failed.activation) {
			Some(crate::Activation::Update) => crate::Activation::Update,
			_ => crate::Activation::Configuration,
		}
	}

	/// Starts a rebuild of `scope` and reports whether it did.
	fn rebuild_now(&mut self, scope: Target, label: String) -> Result<Enqueued, String> {
		let activation = self.remedy_activation();
		self.last_failure = None;
		self.start_activation(scope, label.clone(), activation);
		if self.is_building() {
			Ok(Enqueued::Started(label))
		} else {
			Err(self
				.last_error
				.clone()
				.unwrap_or_else(|| format!("Could not start {label}.")))
		}
	}

	pub(super) fn replace_package(
		&mut self,
		scope: Target,
		from: String,
		to: String,
	) -> Result<Enqueued, String> {
		self.last_failure = None;
		Ok(self.enqueue_all(vec![
			Op::Uninstall { name: from, scope },
			Op::Install {
				hit: SearchHit {
					attr: to.clone(),
					pname: to,
					version: String::new(),
					description: String::new(),
				},
				scope,
			},
		]))
	}

	/// Rebuilds `scope` once with `options`.
	pub(super) fn rebuild_with(
		&mut self,
		scope: Target,
		label: String,
		options: nixbox_config::RunOptions,
	) -> Result<Enqueued, String> {
		self.ready_to_rebuild()?;
		self.next_run = options;
		self.rebuild_now(scope, label)
	}

	pub(super) fn retry(&mut self, scope: Target, fallback: bool) -> Result<Enqueued, String> {
		let label = format!("retry {}", scope.label());
		self.rebuild_with(
			scope,
			label,
			nixbox_config::RunOptions {
				fallback,
				..Default::default()
			},
		)
	}

	pub(super) fn backup_and_rebuild(&mut self, scope: Target) -> Result<Enqueued, String> {
		self.rebuild_with(
			scope,
			format!("rebuild {} moving files aside", scope.label()),
			nixbox_config::RunOptions {
				backup_extension: Some(BACKUP_EXTENSION.into()),
				..Default::default()
			},
		)
	}

	pub(super) fn collect_garbage_and_rebuild(
		&mut self,
		scope: Target,
	) -> Result<Enqueued, String> {
		self.rebuild_with(
			scope,
			format!("collect garbage and rebuild {}", scope.label()),
			nixbox_config::RunOptions {
				collect_garbage: true,
				..Default::default()
			},
		)
	}

	/// Changes `scope`'s overrides module with `edit`, writes it and the
	/// manifest, and makes sure the main file imports it.
	fn edit_overrides(
		&mut self,
		scope: Target,
		edit: impl FnOnce(&mut nixbox_nix::overrides::Overrides, &mut nixbox_nix::Manifest),
	) -> Result<(), String> {
		let file = OverridesFile::new(self.engine.config.overrides_file_for(scope));
		let mut overrides = file.load().map_err(|error| format!("{error:#}"))?;
		let before = self.engine.manifest_for(scope).clone();
		edit(&mut overrides, self.engine.manifest_for_mut(scope));
		let written = file
			.write(
				&overrides,
				scope == Target::HomeManager,
				&self.engine.config.nix_format,
			)
			.and_then(|()| self.engine.write_manifest(scope).map(|_| ()));
		if let Err(error) = written {
			*self.engine.manifest_for_mut(scope) = before;
			return Err(format!("{error:#}"));
		}
		let mut reporter = LogReporter::new();
		crate::engine::note_import(
			&self.engine.config.main_file_for(scope),
			file.path(),
			&mut reporter,
		);
		crate::engine::git_track(file.path(), &mut reporter);
		self.log.extend(reporter.into_lines());
		Ok(())
	}

	pub(super) fn pin(
		&mut self,
		scope: Target,
		package: String,
		locked: nixbox_nix::preflight::LockedNixpkgs,
	) -> Result<Enqueued, String> {
		self.ready_to_rebuild()?;
		let rev = locked.rev.get(..7).unwrap_or(&locked.rev).to_string();
		let name = package.clone();
		self.edit_overrides(scope, move |overrides, manifest| {
			manifest.remove(&name);
			overrides.pins.insert(name, locked);
		})?;
		let label = format!(
			"rebuild {} with {package} from nixpkgs {rev}",
			scope.label()
		);
		self.rebuild_now(scope, label)
	}

	/// Takes `package` off its pin and back into the manifest, then rebuilds.
	pub fn unpin(&mut self, scope: Target, package: &str) -> Result<Enqueued, String> {
		self.ready_to_rebuild()?;
		let name = package.to_string();
		self.edit_overrides(scope, move |overrides, manifest| {
			if overrides.pins.remove(&name).is_some() {
				manifest.add(&name);
			}
		})?;
		self.rebuild_now(
			scope,
			format!("rebuild {} with {package} unpinned", scope.label()),
		)
	}

	pub(super) fn prioritize(
		&mut self,
		scope: Target,
		package: String,
	) -> Result<Enqueued, String> {
		self.ready_to_rebuild()?;
		let name = package.clone();
		self.edit_overrides(scope, move |overrides, _| {
			overrides.priorities.insert(name);
		})?;
		self.rebuild_now(
			scope,
			format!("rebuild {} with {package} first", scope.label()),
		)
	}

	/// Puts back every file the failed batch changed and forgets its journal
	/// entries. Nothing is rebuilt: the system still runs what it ran before.
	/// Work queued behind the failure then resumes.
	pub(super) fn undo(&mut self, scope: Target) -> Result<Enqueued, String> {
		if self.is_building() {
			return Err("Wait for the running rebuild to end first.".into());
		}
		let Some(batch) = self
			.batch
			.as_ref()
			.filter(|batch| batch.scope == scope && batch.can_undo(&self.engine.config))
		else {
			return Err("There is nothing to undo.".into());
		};
		// Undo is all or nothing: a write that fails leaves its file as it was,
		// and the files restored before it are put back.
		let current: Vec<(&PathBuf, Option<Vec<u8>>)> = batch
			.files
			.keys()
			.map(|path| (path, std::fs::read(path).ok()))
			.collect();
		for (index, (path, bytes)) in batch.files.iter().enumerate() {
			if let Err(error) = put_file(path, bytes.as_deref()) {
				let mut message = format!("Could not restore {}: {error}", path.display());
				for (path, bytes) in &current[..index] {
					if let Err(error) = put_file(path, bytes.as_deref()) {
						message.push_str(&format!(
							"; {} could not be put back either: {error}",
							path.display()
						));
					}
				}
				return Err(message);
			}
		}
		if let Err(error) = crate::vcs::truncate_journal(&self.engine.config, batch.journal) {
			self.log.push(format!(
				"Warning: the VCS journal was not rewound: {error:#}"
			));
		}
		match crate::engine::Engine::with_config(self.engine.config.clone()) {
			Ok(engine) => self.engine = engine,
			Err(error) => return Err(format!("Files restored, but reloading failed: {error:#}")),
		}
		self.batch = None;
		self.last_failure = None;
		self.last_error = None;
		// Starting the queue clears the log, so the note follows it.
		let next = self.drain();
		self.log.push(format!(
			"Undid the failed {} changes; the files are as they were before them.",
			scope.label()
		));
		self.persist();
		Ok(next.map_or(Enqueued::NotWritten, Enqueued::Started))
	}

	/// Starts searching `packages` for the one that breaks `scope`'s
	/// rebuild. Every step only checks the configuration; nothing switches.
	pub(super) fn start_bisect(
		&mut self,
		scope: Target,
		packages: Vec<String>,
	) -> Result<Enqueued, String> {
		self.ready_to_rebuild()?;
		let build = self.last_failure.as_ref().is_none_or(|failed| {
			matches!(
				failed.failure.kind,
				FailureKind::Other
					| FailureKind::BuildFailed { .. }
					| FailureKind::HashMismatch { .. }
					| FailureKind::Collision { .. }
			)
		});
		self.last_failure = None;
		self.bisect = Some(Bisect {
			scope,
			suspects: packages,
			testing: Vec::new(),
			build,
			confirming: false,
		});
		self.bisect_step()
	}

	/// Leaves the next half of the suspects out and checks the rest.
	fn bisect_step(&mut self) -> Result<Enqueued, String> {
		let Some(bisect) = self.bisect.as_mut() else {
			return Err("No search is running.".into());
		};
		if bisect.suspects.len() == 1 {
			bisect.confirming = true;
		}
		bisect.testing = if bisect.confirming {
			bisect.suspects.clone()
		} else {
			bisect.suspects[..bisect.suspects.len() / 2].to_vec()
		};
		let (scope, testing, build) = (bisect.scope, bisect.testing.clone(), bisect.build);
		self.save_recovery()
			.map_err(|error| format!("Could not save package check: {error:#}"))?;
		for package in &testing {
			self.engine.manifest_for_mut(scope).remove(package);
		}
		if let Err(error) = self.engine.write_manifest(scope) {
			self.end_bisect();
			return Err(format!("Could not leave packages out: {error:#}"));
		}
		self.next_run = nixbox_config::RunOptions {
			check: Some(if build {
				CheckLevel::Build
			} else {
				CheckLevel::Evaluate
			}),
			..Default::default()
		};
		self.checking = true;
		let label = format!("check {} without {}", scope.label(), testing.join(", "));
		self.start_rebuild(scope, label.clone());
		if self.is_building() {
			Ok(Enqueued::Started(label))
		} else {
			self.checking = false;
			self.end_bisect();
			Err(self
				.last_error
				.clone()
				.unwrap_or_else(|| format!("Could not start {label}.")))
		}
	}

	/// Puts the packages of the current step back and drops the search.
	pub(super) fn end_bisect(&mut self) {
		let Some(bisect) = self.bisect.take() else {
			return;
		};
		if let Err(error) = bisect.put_back(&mut self.engine) {
			self.log.push(format!(
				"Could not add {} back: {error:#}",
				bisect.testing.join(", ")
			));
			self.bisect = Some(bisect);
		}
		self.persist();
	}

	/// Ends a check-only step: narrows the search and runs the next step,
	/// or reports the package it found.
	pub(super) fn finish_check(&mut self, result: Result<(), String>) -> BuildEnded {
		self.checking = false;
		self.progress.finish(if result.is_ok() {
			Outcome::Succeeded
		} else {
			Outcome::Failed
		});
		let label = self.finish_build(if result.is_ok() {
			telemetry::Outcome::Succeeded
		} else {
			telemetry::Outcome::Failed
		});
		self.errors.clear();
		let Some(mut bisect) = self.bisect.clone() else {
			return BuildEnded::Succeeded { label, next: None };
		};
		// The checked packages go back before anything else happens.
		self.end_bisect();
		if self.bisect.is_some() {
			return BuildEnded::Failed {
				label,
				error: "Could not restore the packages from the diagnostic build.".into(),
				next: None,
			};
		}
		let passed = result.is_ok();
		if bisect.confirming {
			let message = if passed {
				let package = bisect.suspects[0].clone();
				self.last_failure = Some(FailedRebuild {
					scope: bisect.scope,
					failure: RebuildFailure {
						kind: FailureKind::BuildFailed {
							package: package.clone(),
						},
						summary: format!("{package} breaks the {} rebuild", bisect.scope.label()),
					},
					batch: Vec::new(),
					activation: crate::Activation::Configuration,
				});
				format!(
					"Found it: {package} breaks the {} rebuild.",
					bisect.scope.label()
				)
			} else {
				"The rebuild still fails without any one package of the batch; the cause is elsewhere."
					.to_string()
			};
			self.last_error = Some(message.clone());
			self.log.push(message.clone());
			self.persist();
			// A culprit's recovery actions run before the queue, as after
			// any failure that offers them.
			let next = if self.remedies().is_empty() {
				self.drain()
			} else {
				None
			};
			return BuildEnded::Failed {
				label,
				error: message,
				next,
			};
		}
		bisect.suspects = if passed {
			bisect.testing.clone()
		} else {
			bisect
				.suspects
				.iter()
				.filter(|package| !bisect.testing.contains(package))
				.cloned()
				.collect()
		};
		bisect.testing.clear();
		self.bisect = Some(bisect);
		let next = match self.bisect_step() {
			Ok(Enqueued::Started(next)) => Some(next),
			Ok(_) => None,
			Err(error) => {
				self.log.push(error);
				None
			}
		};
		BuildEnded::Succeeded { label, next }
	}

	/// Records a classified failure against the nixpkgs it happened on.
	pub(super) fn remember_failure(&mut self, failed: &FailedRebuild) {
		let Some(culprit) = failed.failure.kind.culprit() else {
			return;
		};
		let rev = read_locked_nixpkgs(&self.engine.config.config_root()).map(|locked| locked.rev);
		let record = FailureRecord {
			package: pname(culprit).to_string(),
			scope: failed.scope,
			summary: failed.failure.summary.clone(),
			rev,
		};
		self.history
			.retain(|old| !(old.package == record.package && old.scope == record.scope));
		self.history.push(record);
		const KEEP: usize = 50;
		if let Some(excess) = self.history.len().checked_sub(KEEP) {
			self.history.drain(..excess);
		}
	}

	/// Warns about queueing `op` when its package failed before on the
	/// nixpkgs the configuration still uses.
	#[must_use]
	pub fn history_warning(&self, op: &Op) -> Option<String> {
		let Op::Install { hit, scope } = op else {
			return None;
		};
		let rev = read_locked_nixpkgs(&self.engine.config.config_root()).map(|locked| locked.rev);
		self.history
			.iter()
			.find(|record| {
				record.scope == *scope
					&& (record.package == hit.attr
						|| hit.attr.rsplit('.').next() == Some(&record.package))
					&& record.rev == rev
			})
			.map(|record| {
				format!(
					"Warning: {} failed on this nixpkgs before: {}",
					hit.attr, record.summary
				)
			})
	}

	/// Notes a successful rebuild of the configuration: its nixpkgs becomes
	/// the last good one, and when that moved, packages that failed on the
	/// old one are worth trying again.
	pub(super) fn record_success(&mut self) {
		self.batch = None;
		self.network_retried = false;
		let Some(now) = read_locked_nixpkgs(&self.engine.config.config_root()) else {
			return;
		};
		let moved: Vec<String> = self
			.history
			.iter()
			.filter(|record| record.rev.as_deref() != Some(now.rev.as_str()))
			.map(|record| record.package.clone())
			.collect();
		if !moved.is_empty() {
			self.log.push(format!(
				"nixpkgs moved on; {} failed before and may work now.",
				moved.join(", ")
			));
			self.history
				.retain(|record| record.rev.as_deref() == Some(now.rev.as_str()));
		}
		self.last_good = Some(now);
	}

	/// Retries a network failure once after a short delay.
	pub(super) fn auto_retry(&mut self, failed: &FailedRebuild) -> Option<String> {
		if self.network_retried || failed.failure.kind != FailureKind::Network {
			return None;
		}
		self.network_retried = true;
		self.next_run = nixbox_config::RunOptions {
			retry_delay: std::time::Duration::from_secs(3),
			..Default::default()
		};
		let label = format!("retry {} after a network error", failed.scope.label());
		// Runs unasked, so it repeats exactly what failed: a profile build
		// never turns into a switch that asks for a password.
		self.start_activation(failed.scope, label.clone(), failed.activation);
		self.is_building().then_some(label)
	}

	/// Packages that `ops` install, for bisecting a failed batch.
	pub(super) fn installed_by(ops: &[Op]) -> Vec<String> {
		ops.iter()
			.filter_map(|op| match op {
				Op::Install { hit, .. } => Some(hit.attr.clone()),
				_ => None,
			})
			.collect()
	}
}

/// Writes `bytes` to `path`, or removes it for `None`.
/// Writes through a temporary file renamed over `path`, so a write that
/// fails partway leaves `path` as it was rather than truncated.
fn put_file(path: &std::path::Path, bytes: Option<&[u8]>) -> std::io::Result<()> {
	match bytes {
		Some(bytes) => {
			use std::io::Write as _;
			let parent = path
				.parent()
				.filter(|parent| !parent.as_os_str().is_empty())
				.unwrap_or_else(|| std::path::Path::new("."));
			let mut file = tempfile::NamedTempFile::new_in(parent)?;
			if let Ok(metadata) = std::fs::metadata(path) {
				file.as_file().set_permissions(metadata.permissions())?;
			}
			file.write_all(bytes)?;
			file.as_file().sync_all()?;
			file.persist(path).map(drop).map_err(|error| error.error)
		}
		None if path.exists() => std::fs::remove_file(path),
		None => Ok(()),
	}
}
