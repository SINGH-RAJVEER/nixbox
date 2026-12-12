//! The operation pipeline an interactive front-end drives.
//!
//! A [`Session`] owns the engine, the queue of pending [`Op`]s, the rebuild
//! that is running, and the build log. Front-ends queue work with
//! [`Session::enqueue`], feed every [`BuildEvent`] from the receiver
//! [`Session::new`] hands back into [`Session::on_build_event`], and render
//! whatever state they like from the public fields. Everything that has to
//! survive a crash is written to `state.json` as it changes.
//!
//! Ops of one scope are written and rebuilt together; other scopes wait in
//! the queue, in order, until the rebuild in front of them ends.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use nixbox_config::Target;
use nixbox_nix::build::BuildEvent;
use nixbox_nix::nix_log::NixLog;
use nixbox_nix::scan::ScanTarget;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};

use crate::engine::Engine;
use crate::failure::{self, FailedRebuild, HeldBack, Remedy};
use crate::op::Op;
use crate::progress::{BuildProgress, Outcome};
use crate::quick::{self, QuickInstall, QuickResult, QuickStep};
use crate::rebuild::{self, Escalation, LogFormat};
use crate::report::LogReporter;
use crate::state::{InProgress, PersistedState};
use crate::telemetry::{self, ActivationAttempt, Telemetry};

/// Lines kept in the build log. Older lines are dropped first.
pub const LOG_LIMIT: usize = 1000;

/// The most nix errors one rebuild keeps for classifying its failure.
const ERROR_LIMIT: usize = 32;

/// The label of a [`Session::start_update`] rebuild.
pub const UPDATE_LABEL: &str = "update the system";

/// The label of a [`Session::sync`] rebuild of `scope`.
#[must_use]
pub fn sync_label(scope: Target) -> String {
	format!("sync {}", scope.label())
}

/// The rebuild currently running.
#[derive(Debug)]
struct ActiveBuild {
	scope: Target,
	label: String,
	activation: crate::Activation,
	cancel: Option<oneshot::Sender<()>>,
	attempt: Option<ActivationAttempt>,
	/// Set for a quick install, which changes the user's profile rather than
	/// activating anything. Entries it added land here before it finishes.
	quick: Option<Arc<Mutex<QuickResult>>>,
	/// Targets a successful run brings in step with their configuration.
	syncs: Vec<Target>,
	/// Quick profile entries a successful run removes again.
	cleanup: Vec<String>,
	/// Started by [`Session::sync`], which goes on to the next unsynced
	/// target once the queue is empty.
	syncing: bool,
}

/// What [`Session::enqueue`] did with an op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enqueued {
	/// The same work is already waiting; nothing changed.
	Duplicate,
	/// Added behind the rebuild that is running.
	Queued,
	/// Added and started straight away, as a rebuild with this label.
	Started(String),
	/// Added, but no manifest could be written for it; see the log.
	NotWritten,
}

/// How the rebuild that just ended went, returned from
/// [`Session::on_build_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildEnded {
	Succeeded {
		label: String,
		/// The label of the next queued rebuild, if one started.
		next: Option<String>,
	},
	Failed {
		label: String,
		error: String,
		next: Option<String>,
	},
	/// The user stopped it. Queued work is left paused, not started.
	Cancelled { label: String, paused: usize },
}

/// What [`Session::restore`] picked back up from the last run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restored {
	Nothing,
	/// A rebuild was killed mid-way; it is running again under this label.
	Rebuild(String),
	/// Queued ops were waiting; this many are queued and draining.
	Queue(usize),
}

pub struct Session {
	/// Settings, both manifests, the external-package scan, and every
	/// mutation of the user's configuration.
	pub engine: Engine,
	pub telemetry: Telemetry,
	/// Ops waiting for their turn, oldest first.
	pub queue: VecDeque<Op>,
	/// Output of the current or most recent rebuild, plus engine notes.
	pub log: Vec<String>,
	/// The steps of the current or most recent rebuild, read from nix's
	/// structured log.
	pub progress: BuildProgress,
	/// The last rebuild failure, kept across launches until a rebuild
	/// succeeds.
	pub last_error: Option<String>,
	/// Why the last rebuild failed, when the error is one nixbox knows.
	/// [`Session::remedies`] lists what can be done about it.
	pub last_failure: Option<FailedRebuild>,
	/// Packages taken out of their manifest by [`Remedy::HoldBack`]. A
	/// successful rebuild of their target writes them back.
	pub held_back: Vec<HeldBack>,
	/// Every error nix printed during the current rebuild, oldest first.
	errors: Vec<String>,
	/// Targets whose configuration has quick-installed changes no rebuild
	/// has activated yet, oldest first. [`Session::sync`] rebuilds them.
	pub unsynced: Vec<Target>,
	/// Entries quick installs added to the user's profile, removed again
	/// once a rebuild of their target succeeds.
	pub quick_installs: Vec<QuickInstall>,
	build: Option<ActiveBuild>,
	build_tx: mpsc::UnboundedSender<BuildEvent>,
	escalation: Escalation,
	runtime: Option<Handle>,
	persistent: bool,
	recovery_blocked: bool,
}

impl Session {
	pub(crate) fn clear_recovery_block(&mut self) {
		self.recovery_blocked = false;
	}
	/// Wraps `engine`, returning the session and the receiver its rebuilds
	/// report to. Rebuilds are spawned on the tokio runtime this is called
	/// from, if any; see [`Session::with_runtime`] otherwise.
	#[must_use]
	pub fn new(engine: Engine) -> (Self, mpsc::UnboundedReceiver<BuildEvent>) {
		let (build_tx, build_rx) = mpsc::unbounded_channel();
		let session = Self {
			engine,
			telemetry: Telemetry::default(),
			queue: VecDeque::new(),
			log: Vec::new(),
			progress: BuildProgress::default(),
			last_error: None,
			last_failure: None,
			held_back: Vec::new(),
			errors: Vec::new(),
			unsynced: Vec::new(),
			quick_installs: Vec::new(),
			build: None,
			build_tx,
			escalation: Escalation::default(),
			runtime: Handle::try_current().ok(),
			persistent: true,
			recovery_blocked: false,
		};
		(session, build_rx)
	}

	/// Spawns rebuilds on `runtime`, for a front-end whose own event loop
	/// is not tokio.
	#[must_use]
	pub fn with_runtime(mut self, runtime: Handle) -> Self {
		self.runtime = Some(runtime);
		self
	}

	#[must_use]
	pub fn with_telemetry(mut self, telemetry: Telemetry) -> Self {
		self.telemetry = telemetry;
		self
	}

	/// Sets how rebuilds that need root obtain it.
	#[must_use]
	pub fn with_escalation(mut self, escalation: Escalation) -> Self {
		self.escalation = escalation;
		self
	}

	/// Keeps the session from reading or writing `state.json`, so tests
	/// never touch the real file.
	#[must_use]
	pub const fn without_persistence(mut self) -> Self {
		self.persistent = false;
		self
	}

	/// True while a rebuild is running.
	#[must_use]
	pub const fn is_building(&self) -> bool {
		self.build.is_some()
	}

	/// The label of the running rebuild.
	#[must_use]
	pub fn build_label(&self) -> Option<&str> {
		self.build.as_ref().map(|build| build.label.as_str())
	}

	/// True when `op`, or the same work, is already waiting in the queue.
	#[must_use]
	pub fn is_queued(&self, op: &Op) -> bool {
		self.queue.iter().any(|queued| queued.duplicates(op))
	}

	/// The part of `op` not already waiting: `None` for a duplicate, and a
	/// migrate op without the names another queued migrate already covers,
	/// so a batch that overlaps an earlier one still queues the rest.
	fn unqueued_part(&self, op: Op) -> Option<Op> {
		let Op::Migrate { mut names, scope } = op else {
			return (!self.is_queued(&op)).then_some(op);
		};
		names.retain(|name| {
			!self.queue.iter().any(|queued| {
				matches!(queued, Op::Migrate { names: queued_names, scope: queued_scope }
                    if *queued_scope == scope && queued_names.contains(name))
			})
		});
		(!names.is_empty()).then_some(Op::Migrate { names, scope })
	}

	/// Folds a [`Op::SetOptions`] into one already waiting for the same
	/// scope, newer values winning, so staged edits share one rebuild.
	/// Hands back any op it did not merge.
	fn merge_settings(&mut self, op: Op) -> Result<(), Op> {
		let Op::SetOptions { changes, scope } = op else {
			return Err(op);
		};
		let waiting = self.queue.iter_mut().find_map(|queued| match queued {
			Op::SetOptions {
				changes,
				scope: queued_scope,
			} if *queued_scope == scope => Some(changes),
			_ => None,
		});
		let Some(waiting) = waiting else {
			return Err(Op::SetOptions { changes, scope });
		};
		for change in changes {
			waiting.retain(|queued| queued.path != change.path);
			waiting.push(change);
		}
		Ok(())
	}

	/// Queues `op` and starts it if nothing else is running.
	pub fn enqueue(&mut self, op: Op) -> Enqueued {
		self.enqueue_all(vec![op])
	}

	/// Queues every op in `ops`, skipping any already waiting, then starts
	/// the queue if nothing else is running.
	pub fn enqueue_all(&mut self, ops: Vec<Op>) -> Enqueued {
		if !self.context_available() {
			self.log.push("Configuration identity changed or recovery belongs to another target; reload with the original selection.".into());
			return Enqueued::NotWritten;
		}
		let mut added = false;
		for op in ops {
			let op = match self.merge_settings(op) {
				Ok(()) => {
					added = true;
					continue;
				}
				Err(op) => op,
			};
			if let Some(op) = self.unqueued_part(op) {
				self.queue.push_back(op);
				added = true;
			}
		}
		if !added {
			return Enqueued::Duplicate;
		}
		self.persist();
		if self.is_building() {
			return Enqueued::Queued;
		}
		self.drain().map_or(Enqueued::NotWritten, Enqueued::Started)
	}

	/// Drops the queued op at `index` without applying it.
	pub fn dequeue(&mut self, index: usize) -> Option<Op> {
		let op = self.queue.remove(index)?;
		self.persist();
		Some(op)
	}

	/// Forgets the last rebuild failure once the user has seen it.
	pub fn dismiss_error(&mut self) {
		let failure = self.last_failure.take();
		if self.last_error.take().is_some() || failure.is_some() {
			self.persist();
		}
	}

	/// What can be done about the last failed rebuild, best first.
	#[must_use]
	pub fn remedies(&self) -> Vec<Remedy> {
		self.last_failure
			.as_ref()
			.map(|failed| failure::remedies(&self.engine, failed))
			.unwrap_or_default()
	}

	/// Carries out `remedy`. Allowing a package queues the settings change,
	/// which rebuilds its target; holding one back takes it out of the
	/// manifest and rebuilds straight away. The failed batch is already in
	/// the manifest, so neither runs its ops again.
	pub fn apply_remedy(&mut self, remedy: Remedy) -> Result<Enqueued, String> {
		match remedy {
			Remedy::Allow { scope, changes } => {
				self.last_failure = None;
				Ok(self.enqueue(Op::SetOptions { changes, scope }))
			}
			Remedy::HoldBack { scope, package } => {
				if self.is_building() {
					return Err("Wait for the running rebuild to end first.".into());
				}
				// Without the context the held-back record could not be
				// saved, and the package would vanish from the manifest.
				if !self.context_available() {
					return Err(
						"The configuration identity changed; select its target first.".into(),
					);
				}
				self.engine
					.reload()
					.map_err(|error| format!("Could not read the configuration: {error:#}"))?;
				if !self.engine.manifest_for_mut(scope).remove(&package) {
					return Err(format!(
						"{package} is not in the {} manifest.",
						scope.label()
					));
				}
				if let Err(error) = self.engine.write_manifest(scope) {
					self.engine.manifest_for_mut(scope).add(&package);
					return Err(format!("Could not leave out {package}: {error:#}"));
				}
				self.held_back.push(HeldBack {
					scope,
					package: package.clone(),
				});
				self.last_failure = None;
				let label = format!("rebuild {} without {package}", scope.label());
				// Starting clears the log, so the note follows it.
				self.start_rebuild(scope, label.clone());
				if !self.is_building() {
					self.held_back.pop();
					self.engine.manifest_for_mut(scope).add(&package);
					let _ = self.engine.write_manifest(scope);
					return Err(self
						.last_error
						.clone()
						.unwrap_or_else(|| format!("Could not start {label}.")));
				}
				self.log.push(format!(
					"Left {package} out of the {} manifest; it goes back once this rebuild succeeds.",
					scope.label()
				));
				Ok(Enqueued::Started(label))
			}
		}
	}

	/// Writes every package held back from `scope` into its manifest again,
	/// without rebuilding. The next rebuild of `scope` includes them.
	pub fn restore_held_back(&mut self, scope: Target) {
		let (restored, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held_back)
			.into_iter()
			.partition(|held| held.scope == scope);
		self.held_back = kept;
		if restored.is_empty() {
			return;
		}
		if let Err(error) = self.engine.reload() {
			self.log.push(format!(
				"Could not read the configuration to restore packages: {error:#}"
			));
			self.held_back.extend(restored);
			return;
		}
		for held in &restored {
			self.engine.manifest_for_mut(scope).add(&held.package);
		}
		let names: Vec<&str> = restored.iter().map(|held| held.package.as_str()).collect();
		match self.engine.write_manifest(scope) {
			Ok(_) => self.log.push(format!(
				"Added {} back to the {} manifest. The next rebuild includes {}.",
				names.join(", "),
				scope.label(),
				if names.len() == 1 { "it" } else { "them" },
			)),
			Err(error) => {
				self.log.push(format!(
					"Could not add {} back to the {} manifest: {error:#}",
					names.join(", "),
					scope.label()
				));
				self.held_back.extend(restored);
			}
		}
		self.persist();
	}

	/// Takes the oldest scope in the queue, writes all of its ops, and starts
	/// one rebuild for them. Returns the rebuild's label, or `None` when
	/// something is already running or nothing could be written.
	pub fn drain(&mut self) -> Option<String> {
		if !self.context_available() {
			return None;
		}
		loop {
			if self.is_building() {
				return None;
			}
			let Some(scope) = self.queue.front().map(Op::scope) else {
				self.persist();
				return None;
			};

			let batch = self.take_scope(scope);
			if self.quick_applies(scope, &batch) {
				match self.start_quick(scope, batch) {
					Some(label) => return Some(label),
					None => continue,
				}
			}
			let mut activation = crate::Activation::Packages;
			let mut applied = 0_usize;
			for op in batch {
				let required = self.engine.activation_for(std::slice::from_ref(&op));
				let mut reporter = LogReporter::new();
				let result = self.engine.apply(&op, &mut reporter);
				self.log.extend(reporter.into_lines());
				match result {
					Ok(()) => {
						applied = applied.saturating_add(1);
						if required == crate::Activation::Configuration {
							activation = crate::Activation::Configuration;
						}
					}
					Err(e) => self
						.log
						.push(format!("{}: failed to write manifest: {e}", op.label())),
				}
			}
			if applied == 0 {
				self.log.push(format!(
					"No queued {} changes could be written.",
					scope.label()
				));
				self.persist();
				continue;
			}
			let label = format!("apply {applied} queued {} change(s)", scope.label());
			self.start_activation(scope, label.clone(), activation);
			return Some(label);
		}
	}

	/// True when `batch` can skip its rebuild: quick installs are on, the
	/// target installs packages through its configuration (a profile-mode
	/// target already skips the switch), and every op only adds or removes a
	/// package.
	fn quick_applies(&self, scope: Target, batch: &[Op]) -> bool {
		self.engine.config.quick_install
			&& !rebuild::builds_vm()
			&& self.engine.manifest_for(scope).mode == nixbox_nix::PackageMode::Configuration
			&& !batch.is_empty()
			&& batch.iter().all(quick::is_package_op)
	}

	/// Writes `batch` and changes the user's profile to match, leaving the
	/// configuration for [`Session::sync`]. Returns the run's label, or
	/// `None` when nothing could be written.
	fn start_quick(&mut self, scope: Target, batch: Vec<Op>) -> Option<String> {
		let mut steps = Vec::new();
		let mut notes = Vec::new();
		let mut applied = 0_usize;
		for op in batch {
			let mut reporter = LogReporter::new();
			let result = self.engine.apply(&op, &mut reporter);
			notes.extend(reporter.into_lines());
			if let Err(e) = result {
				notes.push(format!("{}: failed to write manifest: {e}", op.label()));
				continue;
			}
			applied = applied.saturating_add(1);
			let Some(installable) = quick::installable(&self.engine, &op) else {
				continue;
			};
			if matches!(op, Op::Uninstall { .. } | Op::UninstallFlakeOutput { .. }) {
				// Only an entry a quick install added can leave the profile
				// now; anything the configuration installed stays until sync.
				let (removed, kept) = std::mem::take(&mut self.quick_installs)
					.into_iter()
					.partition(|entry| entry.scope == scope && entry.installable == installable);
				self.quick_installs = kept;
				let removed: Vec<QuickInstall> = removed;
				if removed.is_empty() {
					notes.push(format!(
						"{}: stays installed until Sync system rebuilds the configuration.",
						op.label()
					));
				}
				steps.extend(removed.into_iter().map(|entry| QuickStep::Remove {
					element: entry.element,
				}));
			} else if !self
				.quick_installs
				.iter()
				.any(|entry| entry.scope == scope && entry.installable == installable)
			{
				steps.push(QuickStep::Add { scope, installable });
			}
		}
		if applied == 0 {
			self.log.extend(notes);
			self.log.push(format!(
				"No queued {} changes could be written.",
				scope.label()
			));
			self.persist();
			return None;
		}
		if !self.unsynced.contains(&scope) {
			self.unsynced.push(scope);
		}
		let label = format!("quick apply {applied} {} change(s)", scope.label());
		let (cancel_tx, cancel_rx) = oneshot::channel();
		let result = Arc::new(Mutex::new(QuickResult::default()));
		self.log = notes;
		self.progress.start(&label);
		self.build = Some(ActiveBuild {
			scope,
			label: label.clone(),
			activation: crate::Activation::Packages,
			cancel: Some(cancel_tx),
			attempt: None,
			quick: Some(Arc::clone(&result)),
			syncs: Vec::new(),
			cleanup: Vec::new(),
			syncing: false,
		});
		self.persist();
		let task = quick::run(
			self.engine.config.config_root(),
			steps,
			result,
			self.build_tx.clone(),
			cancel_rx,
		);
		match self.runtime.clone().or_else(|| Handle::try_current().ok()) {
			Some(runtime) => {
				runtime.spawn(task);
			}
			None => {
				let _ = self.build_tx.send(BuildEvent::Finished(Err(
					"no async runtime to run the quick install on".into(),
				)));
			}
		}
		Some(label)
	}

	/// True when a target has quick-installed changes waiting for a rebuild.
	#[must_use]
	pub fn needs_sync(&self) -> bool {
		!self.unsynced.is_empty()
	}

	/// Rebuilds the oldest unsynced target, then each one after it, so the
	/// system matches the configuration quick installs wrote. Returns the
	/// label, or `None` while something else runs or nothing is unsynced.
	pub fn sync(&mut self) -> Option<String> {
		if self.is_building() || !self.context_available() {
			return None;
		}
		let scope = *self.unsynced.first()?;
		let label = sync_label(scope);
		self.start_activation(scope, label.clone(), crate::Activation::Configuration);
		if let Some(build) = self.build.as_mut() {
			build.syncing = true;
		}
		Some(label)
	}

	/// Removes every pending op for `scope`, keeping the rest in order.
	fn take_scope(&mut self, scope: Target) -> Vec<Op> {
		let (batch, remaining): (Vec<Op>, Vec<Op>) = std::mem::take(&mut self.queue)
			.into_iter()
			.partition(|op| op.scope() == scope);
		self.queue = remaining.into();
		batch
	}

	/// Starts a rebuild for `scope` without writing anything first, for
	/// changes that are already on disk.
	pub fn start_rebuild(&mut self, scope: Target, label: String) {
		self.start_activation(scope, label, crate::Activation::Configuration);
	}

	/// Writes a previewed configuration migration for `scope`, re-reads the
	/// files it changed, and rebuilds `scope`. Refused while anything is
	/// queued or building, so the migration never races a write. Returns the
	/// rebuild's label.
	pub fn apply_config_migration(
		&mut self,
		scope: Target,
		plan: &crate::config_migration::Plan,
	) -> anyhow::Result<String> {
		anyhow::ensure!(
			self.queue.is_empty() && !self.is_building(),
			"finish queued and running work before migrating the configuration"
		);
		anyhow::ensure!(
			self.context_available(),
			"the configuration changed since it was opened; reopen it before migrating"
		);
		crate::config_migration::apply(&self.engine.config, plan)?;
		self.engine.reload()?;
		let label = format!("Migrate configuration [{}]", scope.tag());
		self.start_rebuild(scope, label.clone());
		Ok(label)
	}

	/// Updates every flake input and switches the whole system onto them.
	/// Queued ops stay queued and run once it ends. Returns the label, or
	/// `None` while another rebuild is running.
	pub fn start_update(&mut self) -> Option<String> {
		if self.is_building() || !self.context_available() {
			return None;
		}
		let label = UPDATE_LABEL.to_string();
		let scope = if self.engine.config.home_configuration.is_some() {
			Target::HomeManager
		} else {
			Target::NixosSystem
		};
		self.start_activation(scope, label.clone(), crate::Activation::Update);
		Some(label)
	}

	pub fn start_activation(
		&mut self,
		scope: Target,
		label: String,
		activation: crate::Activation,
	) {
		if !self.context_available() {
			self.last_error =
				Some("Activation refused because the configuration identity changed.".into());
			return;
		}
		let (cancel_tx, cancel_rx) = oneshot::channel();
		self.log.clear();
		self.errors.clear();
		self.progress.start(&label);
		let syncs = match activation {
			crate::Activation::Packages => Vec::new(),
			crate::Activation::Configuration => vec![scope],
			crate::Activation::Update => vec![Target::HomeManager, Target::NixosSystem],
		};
		let cleanup: Vec<String> = self
			.quick_installs
			.iter()
			.filter(|entry| syncs.contains(&entry.scope))
			.map(|entry| entry.element.clone())
			.collect();
		self.build = Some(ActiveBuild {
			scope,
			label,
			activation,
			cancel: Some(cancel_tx),
			attempt: self.telemetry.begin_activation(scope, activation),
			quick: None,
			syncs,
			cleanup: cleanup.clone(),
			syncing: false,
		});
		self.persist();

		let config = self.engine.config.clone();
		let escalation = self.escalation.clone();
		let session_tx = self.build_tx.clone();
		let task = async move {
			let (tx, mut rx) = mpsc::channel(64);
			let forward = async {
				while let Some(event) = rx.recv().await {
					// Once the switch has put them in the configuration's
					// environment, the quick profile entries can go.
					if matches!(event, BuildEvent::Finished(Ok(()))) {
						quick::remove(&cleanup, &session_tx).await;
					}
					if session_tx.send(event).is_err() {
						break;
					}
				}
			};
			tokio::join!(
				rebuild::run_activation_for(
					config,
					scope,
					activation,
					escalation,
					LogFormat::Structured,
					tx,
					cancel_rx
				),
				forward
			);
		};
		match self.runtime.clone().or_else(|| Handle::try_current().ok()) {
			Some(runtime) => {
				runtime.spawn(task);
			}
			None => {
				let _ = self.build_tx.send(BuildEvent::Finished(Err(
					"no async runtime to run the rebuild on".into(),
				)));
			}
		}
	}

	/// Asks the running rebuild to stop. Returns false when there is nothing
	/// to cancel or it was already asked.
	pub fn cancel_build(&mut self) -> bool {
		self.build
			.as_mut()
			.and_then(|build| build.cancel.take())
			.is_some_and(|cancel| cancel.send(()).is_ok())
	}

	/// Folds one event from the rebuild into the session. Returns how the
	/// rebuild ended once it has; a successful one moves straight on to the
	/// next scope in the queue.
	pub fn on_build_event(&mut self, event: BuildEvent) -> Option<BuildEnded> {
		match event {
			BuildEvent::Line(line) => {
				self.progress.on_line(&line);
				let trimmed = line.trim_start();
				if trimmed.starts_with("error:") || trimmed.starts_with("Existing file") {
					self.push_error(line.clone());
				}
				self.push_log(line);
				None
			}
			BuildEvent::Nix(log) => {
				self.progress.on_nix(&log);
				if let NixLog::Message { level: 0, text } = &log {
					self.push_error(text.clone());
				}
				for line in log.plain_lines() {
					self.push_log(line);
				}
				None
			}
			BuildEvent::Finished(result) => {
				let scope = self.build.as_ref().map(|build| build.scope);
				// A quick install changes the profile, not the configuration,
				// so it says nothing about packages held back from it.
				let rebuilt = self
					.build
					.as_ref()
					.filter(|build| build.quick.is_none())
					.map(|build| build.scope);
				self.progress.finish(if result.is_ok() {
					Outcome::Succeeded
				} else {
					Outcome::Failed
				});
				let (label, syncing) = self.finish_build(if result.is_ok() {
					telemetry::Outcome::Succeeded
				} else {
					telemetry::Outcome::Failed
				});
				let ended = match result {
					Ok(()) => {
						self.last_error = None;
						self.last_failure = None;
						if let Some(scope) = rebuilt {
							self.restore_held_back(scope);
						}
						self.engine.refresh_externals();
						self.persist();
						let next = self.drain();
						let next = if next.is_none() && syncing {
							self.sync()
						} else {
							next
						};
						BuildEnded::Succeeded { label, next }
					}
					Err(error) => {
						self.last_error = Some(format!("{label}: {error}"));
						self.last_failure = scope.and_then(|scope| {
							nixbox_nix::failure::classify(&self.errors)
								.map(|failure| FailedRebuild { scope, failure })
						});
						self.errors.clear();
						self.persist();
						BuildEnded::Failed {
							label,
							error,
							next: self.drain(),
						}
					}
				};
				Some(ended)
			}
			BuildEvent::Cancelled => {
				self.progress.finish(Outcome::Cancelled);
				let (label, _) = self.finish_build(telemetry::Outcome::Cancelled);
				self.errors.clear();
				self.persist();
				Some(BuildEnded::Cancelled {
					label,
					paused: self.queue.len(),
				})
			}
		}
	}

	/// Ends the running build, folding in what it changed about quick
	/// installs. Returns its label and whether it was part of a sync.
	fn finish_build(&mut self, outcome: telemetry::Outcome) -> (String, bool) {
		let Some(build) = self.build.take() else {
			return ("build".into(), false);
		};
		if let Some(attempt) = build.attempt {
			attempt.finish(outcome);
		}
		if let Some(result) = build.quick
			&& let Ok(mut result) = result.lock()
		{
			self.quick_installs.append(&mut result.added);
		}
		if outcome == telemetry::Outcome::Succeeded {
			self.unsynced.retain(|scope| !build.syncs.contains(scope));
			self.quick_installs
				.retain(|entry| !build.cleanup.contains(&entry.element));
		}
		(build.label, build.syncing)
	}

	fn push_error(&mut self, text: String) {
		if self.errors.len() < ERROR_LIMIT {
			self.errors.push(text);
		}
	}

	fn push_log(&mut self, line: String) {
		self.log.push(line);
		if let Some(excess) = self.log.len().checked_sub(LOG_LIMIT)
			&& excess > 0
		{
			self.log.drain(..excess);
		}
	}

	/// Picks up what the last run left in `state.json`: an interrupted
	/// rebuild is run again, otherwise waiting ops are drained.
	pub fn restore(&mut self) -> Restored {
		if !self.persistent {
			return Restored::Nothing;
		}
		let Some(saved) = PersistedState::load() else {
			return Restored::Nothing;
		};
		// Profile entries belong to the user whatever configuration is
		// selected; unsynced targets only mean something for their own.
		self.quick_installs = saved.quick_installs.clone();
		if saved.context.as_ref() == Some(&self.engine.config.identity()) {
			self.unsynced = saved.unsynced.clone();
		}
		if let Err(error) = saved.ensure_context(&self.engine.config) {
			self.recovery_blocked = true;
			self.last_error = Some(error.to_string());
			self.log.push(error.to_string());
			return Restored::Nothing;
		}
		self.last_error = saved.last_error;
		self.last_failure = saved.last_failure;
		self.held_back = saved.held_back;
		self.queue.extend(saved.pending_queue);

		if let Some(ip) = saved.in_progress {
			// The manifest was written before the rebuild was killed, so
			// only the rebuild needs to run again.
			let label = if ip.label.starts_with("resume ") {
				ip.label
			} else {
				format!("resume {}", ip.label)
			};
			self.start_activation(ip.scope, label.clone(), ip.activation);
			return Restored::Rebuild(label);
		}
		if self.queue.is_empty() {
			return Restored::Nothing;
		}
		let queued = self.queue.len();
		self.drain();
		Restored::Queue(queued)
	}

	/// One migrate op per scope covering every external package that can be
	/// moved into a managed file and is not already queued for migration.
	#[must_use]
	pub fn migrate_all_ops(&self) -> Vec<Op> {
		let mut home = Vec::new();
		let mut nixos = Vec::new();
		for package in self
			.engine
			.external_packages
			.iter()
			.filter(|p| p.migratable)
		{
			match package.scope {
				ScanTarget::HomeManager => home.push(package.name.clone()),
				ScanTarget::Nixos => nixos.push(package.name.clone()),
			}
		}
		let mut ops: Vec<Op> = [(home, Target::HomeManager), (nixos, Target::NixosSystem)]
			.into_iter()
			.filter(|(names, _)| !names.is_empty())
			.filter_map(|(names, scope)| self.unqueued_part(Op::Migrate { names, scope }))
			.collect();
		ops.extend(
			self.engine
				.flakes
				.iter()
				.filter(|flake| flake.migratable())
				.filter_map(|flake| {
					let nixbox_nix::manifest::FlakeOutput::Package(package) = &flake.output else {
						return None;
					};
					self.unqueued_part(Op::MigrateFlakePackage {
						input: flake.input.clone(),
						package: package.clone(),
						scope: flake.scope,
					})
				}),
		);
		ops
	}

	/// Writes the part of the session that must survive a crash. Failing to
	/// is swallowed: it only costs the ability to resume.
	pub fn persist(&self) {
		if !self.persistent || !self.context_available() {
			return;
		}
		let snapshot = PersistedState {
			context: Some(self.engine.config.identity()),
			pending_queue: self.queue.iter().cloned().collect(),
			// An interrupted quick install has nothing to resume: its target
			// is already unsynced, so a sync covers whatever it missed.
			in_progress: self
				.build
				.as_ref()
				.filter(|build| build.quick.is_none())
				.map(|build| InProgress {
					scope: build.scope,
					label: build.label.clone(),
					activation: build.activation,
				}),
			last_error: self.last_error.clone(),
			unsynced: self.unsynced.clone(),
			quick_installs: self.quick_installs.clone(),
			last_failure: self.last_failure.clone(),
			held_back: self.held_back.clone(),
		};
		let _ = snapshot.save();
	}

	fn context_available(&self) -> bool {
		!self.recovery_blocked
			&& self.engine.ensure_identity().is_ok()
			&& (!self.persistent
				|| PersistedState::load()
					.is_none_or(|saved| saved.ensure_context(&self.engine.config).is_ok()))
	}

	/// The directory the rebuild evaluates, for display.
	#[must_use]
	pub fn config_dir(&self) -> PathBuf {
		self.engine.config.home_manager_dir()
	}

	/// Marks a rebuild as running without spawning one, so front-end tests
	/// can exercise their "busy" paths. Returns the cancel signal.
	#[cfg(any(test, feature = "test-util"))]
	pub fn fake_build(&mut self, scope: Target, label: &str) -> oneshot::Receiver<()> {
		let (cancel_tx, cancel_rx) = oneshot::channel();
		self.build = Some(ActiveBuild {
			scope,
			label: label.into(),
			activation: crate::Activation::Configuration,
			cancel: Some(cancel_tx),
			attempt: self
				.telemetry
				.begin_activation(scope, crate::Activation::Configuration),
			quick: None,
			syncs: vec![scope],
			cleanup: Vec::new(),
			syncing: false,
		});
		self.progress.start(label);
		cancel_rx
	}
}

#[cfg(test)]
mod tests {
	use super::{BuildEnded, Enqueued, Session};
	use crate::engine::Engine;
	use crate::op::Op;
	use crate::tests::{hit, temp_dir};
	use nixbox_config::Target;
	use nixbox_nix::build::BuildEvent;
	use nixbox_nix::manifest::Manifest;

	fn session(config: nixbox_config::Config) -> Session {
		Session::new(Engine::from_parts(
			config,
			Manifest::default(),
			Manifest::default(),
			Vec::new(),
		))
		.0
		.without_persistence()
	}

	fn install(attr: &str, scope: Target) -> Op {
		Op::Install {
			hit: hit(attr),
			scope,
		}
	}

	#[test]
	fn duplicate_ops_are_not_queued_twice() {
		let dir = temp_dir("session-dup");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::HomeManager, "busy");

		assert_eq!(
			session.enqueue(install("fd", Target::HomeManager)),
			Enqueued::Queued
		);
		assert_eq!(
			session.enqueue(install("fd", Target::HomeManager)),
			Enqueued::Duplicate
		);
		assert_eq!(session.queue.len(), 1);
	}

	#[test]
	fn taking_a_scope_batches_all_of_its_pending_operations() {
		let dir = temp_dir("session-scope");
		let mut session = session(dir.config());
		session
			.queue
			.push_back(install("ripgrep", Target::HomeManager));
		session.queue.push_back(install("fd", Target::NixosSystem));
		session.queue.push_back(Op::Uninstall {
			name: "neovim".into(),
			scope: Target::HomeManager,
		});

		let batch = session.take_scope(Target::HomeManager);

		assert_eq!(batch.len(), 2);
		assert!(batch.iter().all(|op| op.scope() == Target::HomeManager));
		assert_eq!(session.queue.len(), 1);
		assert!(matches!(
			session.queue.front(),
			Some(Op::Install { hit, scope: Target::NixosSystem }) if hit.attr == "fd"
		));
	}

	#[test]
	fn a_failed_setup_does_not_turn_a_package_batch_into_a_system_switch() {
		let dir = temp_dir("session-package-only");
		let config = dir.config();
		std::fs::write(
			config.main_file_for(Target::HomeManager),
			"{ pkgs, ... }:\n{\n\tnixbox.packages = [ ];\n}\n",
		)
		.unwrap();
		// The Home Manager profile can accept packages, but setup cannot wire
		// its PATH into the missing NixOS configuration.
		let mut session = session(config);
		session.engine.home_manifest.mode = nixbox_nix::PackageMode::Profile;
		session.queue.push_back(install("fd", Target::HomeManager));
		session.queue.push_back(Op::SetupProfile {
			scope: Target::HomeManager,
			home_inside_nixos: true,
		});
		assert!(session.drain().is_some());
		assert_eq!(
			session.build.as_ref().map(|build| build.activation),
			Some(crate::Activation::Packages)
		);
	}

	#[tokio::test]
	async fn cancel_signals_the_running_rebuild_once() {
		let dir = temp_dir("session-cancel");
		let mut session = session(dir.config());
		let cancel = session.fake_build(Target::HomeManager, "busy");

		assert!(session.cancel_build());
		assert!(!session.cancel_build());
		cancel.await.expect("rebuild should be signalled");
		assert!(session.is_building());
	}

	#[test]
	fn cancelling_leaves_queued_work_paused() {
		let dir = temp_dir("session-paused");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::HomeManager, "apply 1");
		session.enqueue(install("fd", Target::NixosSystem));

		let ended = session.on_build_event(BuildEvent::Cancelled);

		assert_eq!(
			ended,
			Some(BuildEnded::Cancelled {
				label: "apply 1".into(),
				paused: 1
			})
		);
		assert!(!session.is_building());
		assert_eq!(session.queue.len(), 1);
	}

	#[test]
	fn a_failed_rebuild_is_remembered_until_one_succeeds() {
		let dir = temp_dir("session-failed");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::HomeManager, "apply 1");

		let ended = session.on_build_event(BuildEvent::Finished(Err("exit 1".into())));

		assert_eq!(
			ended,
			Some(BuildEnded::Failed {
				label: "apply 1".into(),
				error: "exit 1".into(),
				next: None
			})
		);
		assert_eq!(session.last_error.as_deref(), Some("apply 1: exit 1"));

		let _cancel = session.fake_build(Target::HomeManager, "apply 2");
		session.on_build_event(BuildEvent::Finished(Ok(())));
		assert!(session.last_error.is_none());
	}

	#[test]
	fn a_held_back_package_returns_after_the_rebuild_without_it_succeeds() {
		use crate::failure::Remedy;
		use nixbox_nix::nix_log::NixLog;

		let dir = temp_dir("session-hold-back");
		let config = dir.config();
		let path = config.main_file_for(Target::NixosSystem);
		std::fs::write(
			&path,
			"{ pkgs, ... }:\n{\n\tenvironment.systemPackages = [ pkgs.discord ];\n}\n",
		)
		.unwrap();
		let mut session = session(config);
		session.engine.reload().unwrap();
		let _cancel = session.fake_build(Target::NixosSystem, "apply 1");
		session.on_build_event(BuildEvent::Nix(NixLog::Message {
			level: 0,
			text: "error: Refusing to evaluate package 'discord-1.0.171' in /nix/store/x/metadata.nix:68 because it has an unfree license (‘unfree’)".into(),
		}));
		session.on_build_event(BuildEvent::Finished(Err("exit 1".into())));

		let remedies = session.remedies();
		assert_eq!(remedies.len(), 2);
		assert!(matches!(remedies[0], Remedy::Allow { .. }));
		let hold = remedies[1].clone();
		assert!(matches!(
			session.apply_remedy(hold),
			Ok(Enqueued::Started(label)) if label.ends_with("without discord")
		));
		assert!(!session.engine.is_tracked("discord", Target::NixosSystem));
		assert_eq!(session.held_back.len(), 1);

		let source = std::fs::read_to_string(&path).unwrap();
		let manually_edited = source.replace(
			"environment.systemPackages = [",
			"environment.systemPackages = [ pkgs.ripgrep",
		);
		assert_ne!(source, manually_edited);
		std::fs::write(&path, manually_edited).unwrap();
		session.on_build_event(BuildEvent::Finished(Ok(())));
		assert!(session.engine.is_tracked("ripgrep", Target::NixosSystem));
		assert!(session.engine.is_tracked("discord", Target::NixosSystem));
		assert!(session.held_back.is_empty());
		let written =
			std::fs::read_to_string(session.engine.config.managed_file_for(Target::NixosSystem))
				.expect("manifest written back");
		assert!(written.contains("discord"));
	}

	#[test]
	fn the_build_log_is_capped() {
		let dir = temp_dir("session-log");
		let mut session = session(dir.config());
		for n in 0..super::LOG_LIMIT + 5 {
			session.on_build_event(BuildEvent::Line(n.to_string()));
		}

		assert_eq!(session.log.len(), super::LOG_LIMIT);
		assert_eq!(session.log.first().map(String::as_str), Some("5"));
	}

	#[test]
	fn structured_output_reads_as_plain_lines_and_tracks_steps() {
		use crate::progress::{StepKind, StepState};
		use nixbox_nix::nix_log::NixLog;

		let dir = temp_dir("session-structured");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::NixosSystem, "apply 1");
		let nix = |line: &str| BuildEvent::Nix(NixLog::parse(line).expect("structured line"));

		session.on_build_event(BuildEvent::Line("$ sudo nixos-rebuild switch".into()));
		session.on_build_event(nix(
			r#"@nix {"action":"msg","level":4,"msg":"evaluating file '/x.nix'"}"#,
		));
		session.on_build_event(nix(
			r#"@nix {"action":"msg","level":3,"msg":"these 2 derivations will be built:"}"#,
		));
		session.on_build_event(BuildEvent::Finished(Ok(())));

		assert_eq!(
			session.log,
			[
				"$ sudo nixos-rebuild switch",
				"these 2 derivations will be built:"
			]
		);
		let evaluate = session.progress.step(StepKind::Evaluate).unwrap();
		assert_eq!(evaluate.state, StepState::Succeeded);
		assert_eq!(evaluate.lines, ["these 2 derivations will be built:"]);
	}

	#[test]
	fn an_overlapping_migrate_queues_only_the_new_names() {
		let dir = temp_dir("session-migrate");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::HomeManager, "busy");
		let migrate = |names: &[&str]| Op::Migrate {
			names: names.iter().map(|name| (*name).to_string()).collect(),
			scope: Target::HomeManager,
		};

		session.enqueue(migrate(&["git"]));
		assert_eq!(
			session.enqueue_all(vec![migrate(&["git", "fd"])]),
			Enqueued::Queued
		);
		assert_eq!(session.enqueue(migrate(&["fd"])), Enqueued::Duplicate);

		let queued: Vec<&str> = session
			.queue
			.iter()
			.flat_map(|op| match op {
				Op::Migrate { names, .. } => names.iter().map(String::as_str).collect(),
				_ => Vec::new(),
			})
			.collect();
		assert_eq!(queued, ["git", "fd"]);
	}

	#[test]
	fn option_edits_for_a_scope_merge_into_the_waiting_op() {
		use crate::options::OptionChange;
		use nixbox_nix::settings::SettingValue;

		let dir = temp_dir("session-settings");
		let mut session = session(dir.config());
		let _cancel = session.fake_build(Target::NixosSystem, "busy");
		let set = |name: &str, value: Option<bool>| Op::SetOptions {
			changes: vec![OptionChange {
				path: vec!["programs".into(), "git".into(), name.into()],
				value: value.map(SettingValue::Bool),
			}],
			scope: Target::HomeManager,
		};

		assert_eq!(session.enqueue(set("enable", Some(true))), Enqueued::Queued);
		assert_eq!(session.enqueue(set("lfs", Some(true))), Enqueued::Queued);
		assert_eq!(session.enqueue(set("enable", None)), Enqueued::Queued);

		assert_eq!(session.queue.len(), 1);
		let Some(Op::SetOptions { changes, .. }) = session.queue.front() else {
			panic!("expected one settings op");
		};
		let summary: Vec<String> = changes.iter().map(OptionChange::label).collect();
		assert_eq!(
			summary,
			["programs.git.lfs = true", "unset programs.git.enable"]
		);
	}

	#[test]
	fn quick_installs_write_the_package_and_defer_the_rebuild() {
		let dir = temp_dir("session-quick");
		let mut config = dir.config();
		config.quick_install = true;
		std::fs::write(
			config.main_file_for(Target::NixosSystem),
			"{ pkgs, ... }: {\n}\n",
		)
		.unwrap();
		let mut session = session(config);
		session.queue.push_back(install("fd", Target::NixosSystem));

		let label = session.drain().expect("quick run starts");

		assert!(label.starts_with("quick apply 1"));
		assert!(session.engine.nixos_manifest.packages.contains("fd"));
		assert_eq!(session.unsynced, [Target::NixosSystem]);
		let build = session.build.as_ref().expect("quick run");
		assert!(build.quick.is_some());
		assert!(build.syncs.is_empty());
	}

	#[test]
	fn a_batch_with_more_than_packages_still_rebuilds() {
		let dir = temp_dir("session-quick-mixed");
		let mut config = dir.config();
		config.quick_install = true;
		std::fs::write(
			config.main_file_for(Target::NixosSystem),
			"{ pkgs, ... }: {\n}\n",
		)
		.unwrap();
		let mut session = session(config);
		session.queue.push_back(install("fd", Target::NixosSystem));
		session.queue.push_back(Op::Migrate {
			names: vec!["htop".into()],
			scope: Target::NixosSystem,
		});

		session.drain();

		assert!(session.unsynced.is_empty());
		assert!(
			session
				.build
				.as_ref()
				.is_some_and(|build| build.quick.is_none())
		);
	}

	#[test]
	fn a_successful_switch_syncs_its_target_and_drops_its_quick_entries() {
		use crate::quick::QuickInstall;

		let dir = temp_dir("session-sync");
		let mut session = session(dir.config());
		session.unsynced = vec![Target::NixosSystem, Target::HomeManager];
		session.quick_installs = vec![
			QuickInstall {
				scope: Target::NixosSystem,
				installable: "nixpkgs#fd".into(),
				element: "fd".into(),
			},
			QuickInstall {
				scope: Target::HomeManager,
				installable: "nixpkgs#jq".into(),
				element: "jq".into(),
			},
		];

		assert_eq!(session.sync().as_deref(), Some("sync nixos"));
		let build = session.build.as_ref().expect("sync rebuild");
		assert_eq!(build.cleanup, ["fd"]);
		assert!(build.syncing);

		let ended = session.on_build_event(BuildEvent::Finished(Ok(())));

		assert_eq!(session.unsynced, [Target::HomeManager]);
		assert_eq!(session.quick_installs.len(), 1);
		assert!(matches!(
			ended,
			Some(BuildEnded::Succeeded { next: Some(next), .. }) if next == super::sync_label(Target::HomeManager)
		));
	}
}
