//! Quick installs: package changes that reach the user's own `nix profile`
//! straight away while the configuration, already written, waits for an
//! explicit sync.
//!
//! Every front-end goes through this module, so the GUI, the TUI, and `nixbox-cli`
//! decide, run, record, and sync quick installs the same way. What they
//! record lives in `state.json` ([`QuickState`]), so a quick install made in
//! one front-end is synced, and its profile entries cleaned up, by any other.
//!
//! Installables resolve through the configuration's `flake.lock`
//! (`--inputs-from`), so the profile carries the same nixpkgs revision and
//! flake inputs the next rebuild will build. Profile entries go in at a low
//! priority, so a later switch that installs the same files into the same
//! profile (standalone Home Manager) never collides with them. A successful
//! sync removes exactly the entries recorded here and nothing else in the
//! user's profile.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use nixbox_config::{ConfigurationIdentity, Target};
use nixbox_nix::PackageMode;
use nixbox_nix::manifest::FlakeOutput;
use nixbox_nix::wiring::input_name_for;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::engine::Engine;
use crate::op::Op;
use crate::profile::Activation;
use crate::state::PersistedState;

/// Priority of quick entries: lower precedence than nix's default of 5.
const PRIORITY: &str = "10";

/// The label of a sync rebuild of `scope`.
#[must_use]
pub fn sync_label(scope: Target) -> String {
	format!("sync {}", scope.label())
}

/// A package nixbox added to the user's profile ahead of a sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickInstall {
	pub scope: Target,
	/// `nixpkgs#attr` or `input#package`, resolved against the configuration.
	pub installable: String,
	/// The profile element nix named it, which is how it is removed again.
	pub element: String,
}

/// The quick-install part of `state.json`, shared by every front-end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickState {
	/// The configuration `unsynced` belongs to.
	pub context: Option<ConfigurationIdentity>,
	/// Targets whose configuration holds quick-installed changes that no
	/// rebuild has activated yet, oldest first.
	pub unsynced: Vec<Target>,
	/// Entries quick installs added to the user's profile. They belong to
	/// the profile, so they are kept whatever configuration is selected.
	pub installs: Vec<QuickInstall>,
}

impl QuickState {
	/// Reads the saved state; nothing saved reads as empty.
	#[must_use]
	pub fn load() -> Self {
		PersistedState::load().map_or_else(Self::default, |saved| Self {
			context: saved.unsynced_context.or(saved.context),
			unsynced: saved.unsynced,
			installs: saved.quick_installs,
		})
	}

	/// Writes this state, leaving queued work and recovery untouched.
	pub fn save(&self) -> anyhow::Result<()> {
		let saved = PersistedState::load().unwrap_or_default();
		PersistedState {
			context: saved.context,
			pending_queue: saved.pending_queue,
			in_progress: saved.in_progress,
			last_error: saved.last_error,
			last_failure: saved.last_failure,
			held_back: saved.held_back,
			last_good: saved.last_good,
			bisect: saved.bisect,
			history: saved.history,
			..self.clone().into_persisted()
		}
		.save()
	}

	/// A saved state holding only this quick-install state.
	#[must_use]
	pub fn into_persisted(self) -> PersistedState {
		PersistedState {
			unsynced_context: (!self.unsynced.is_empty())
				.then_some(self.context)
				.flatten(),
			unsynced: self.unsynced,
			quick_installs: self.installs,
			..PersistedState::default()
		}
	}

	/// The unsynced targets of `identity`'s configuration.
	#[must_use]
	pub fn unsynced_for(&self, identity: &ConfigurationIdentity) -> &[Target] {
		if self.context.as_ref() == Some(identity) {
			&self.unsynced
		} else {
			&[]
		}
	}

	/// Records that `scope` of `identity` has changes waiting for a sync.
	/// Unsynced targets of another configuration are forgotten.
	pub fn mark_unsynced(&mut self, identity: &ConfigurationIdentity, scope: Target) {
		if self.context.as_ref() != Some(identity) {
			self.unsynced.clear();
			self.context = Some(identity.clone());
		}
		if !self.unsynced.contains(&scope) {
			self.unsynced.push(scope);
		}
	}

	/// The recorded entries a successful activation of `scopes` replaces.
	#[must_use]
	pub fn cleanup_for(&self, scopes: &[Target]) -> Vec<String> {
		self.installs
			.iter()
			.filter(|entry| scopes.contains(&entry.scope))
			.map(|entry| entry.element.clone())
			.collect()
	}

	/// Records a successful activation of `scopes` in `identity`'s
	/// configuration, which removed the profile entries in `cleanup`.
	pub fn mark_synced(
		&mut self,
		identity: &ConfigurationIdentity,
		scopes: &[Target],
		cleanup: &[String],
	) {
		if self.context.as_ref() == Some(identity) {
			self.unsynced.retain(|scope| !scopes.contains(scope));
		}
		self.installs
			.retain(|entry| !cleanup.contains(&entry.element));
	}

	/// Plans the profile change for `op`, already applied to the files.
	/// A removal takes its entries out of the state here; the caller saves
	/// it. Returns a note when the profile cannot follow straight away.
	pub fn plan(
		&mut self,
		engine: &Engine,
		scope: Target,
		op: &Op,
		steps: &mut Vec<QuickStep>,
	) -> Option<String> {
		let installable = installable(engine, op)?;
		if matches!(op, Op::Uninstall { .. } | Op::UninstallFlakeOutput { .. }) {
			// Only an entry a quick install added can leave the profile now;
			// anything the configuration installed stays until sync.
			let (removed, kept): (Vec<QuickInstall>, Vec<QuickInstall>) =
				std::mem::take(&mut self.installs)
					.into_iter()
					.partition(|entry| entry.scope == scope && entry.installable == installable);
			self.installs = kept;
			if removed.is_empty() {
				return Some(format!(
					"{}: stays installed until a sync rebuilds the configuration.",
					op.label()
				));
			}
			steps.extend(removed.into_iter().map(|entry| QuickStep::Remove {
				element: entry.element,
			}));
		} else if !self
			.installs
			.iter()
			.any(|entry| entry.scope == scope && entry.installable == installable)
			&& !steps.iter().any(|step| {
				matches!(step, QuickStep::Add { scope: s, installable: i } if *s == scope && *i == installable)
			}) {
			steps.push(QuickStep::Add { scope, installable });
		}
		None
	}
}

/// One change to the user's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickStep {
	Add { scope: Target, installable: String },
	Remove { element: String },
}

/// How a quick run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickOutcome {
	Succeeded,
	/// Some profile changes failed; the configuration still has them.
	Failed(String),
	Cancelled,
}

/// True for an op that only adds or removes a package, which is all a quick
/// install can stand in for. Modules, options, and migrations still rebuild.
#[must_use]
pub fn is_package_op(op: &Op) -> bool {
	matches!(
		op,
		Op::Install { .. }
			| Op::Uninstall { .. }
			| Op::InstallFlakePackage { .. }
			| Op::UninstallFlakeOutput {
				output: FlakeOutput::Package(_),
				..
			}
	)
}

/// True when `ops` for `scope` can skip their rebuild: quick installs are
/// on, the target installs packages through its configuration (a
/// profile-mode target already skips the switch), and every op only adds or
/// removes a package. Decide before applying, like the activation.
#[must_use]
pub fn applies(engine: &Engine, scope: Target, ops: &[Op]) -> bool {
	engine.config.quick_install
		&& !crate::rebuild::builds_vm()
		&& engine.manifest_for(scope).mode == PackageMode::Configuration
		&& !ops.is_empty()
		&& ops.iter().all(is_package_op)
}

/// The targets a successful `activation` of `scope` brings in step with
/// their configuration.
#[must_use]
pub fn syncs(scope: Target, activation: Activation) -> Vec<Target> {
	match activation {
		Activation::Packages => Vec::new(),
		Activation::Configuration => vec![scope],
		Activation::Update => vec![Target::HomeManager, Target::NixosSystem],
	}
}

/// The installable `op` adds or removes, as recorded in [`QuickInstall`].
/// Call after the op was applied, so a new flake input already has its name.
#[must_use]
pub fn installable(engine: &Engine, op: &Op) -> Option<String> {
	match op {
		Op::Install { hit, .. } => Some(format!("nixpkgs#{}", hit.attr)),
		Op::Uninstall { name, .. } => Some(format!("nixpkgs#{name}")),
		Op::InstallFlakePackage {
			repo,
			package,
			scope,
		} => {
			let output = FlakeOutput::Package(package.clone());
			let input = engine
				.flakes
				.iter()
				.find(|flake| {
					flake.scope == *scope
						&& flake.repo.as_deref() == Some(repo.as_str())
						&& flake.output == output
				})
				.map_or_else(|| input_name_for(repo), |flake| flake.input.clone());
			Some(format!("{input}#{package}"))
		}
		Op::UninstallFlakeOutput {
			input,
			output: FlakeOutput::Package(package),
			..
		} => Some(format!("{input}#{package}")),
		_ => None,
	}
}

/// Runs `steps` against the user's profile, sending every line of output to
/// `log`. Returns how it ended and the entries it added, including those
/// added before a cancellation. A step that fails does not stop the rest:
/// the configuration already holds every change, so a sync brings in
/// whatever the profile missed.
pub async fn run(
	config_root: PathBuf,
	steps: Vec<QuickStep>,
	log: impl Fn(String) + Send + Sync,
	cancel: oneshot::Receiver<()>,
) -> (QuickOutcome, Vec<QuickInstall>) {
	let added = Mutex::new(Vec::new());
	let work = async {
		let mut failed = 0_usize;
		let root = config_root.to_string_lossy().into_owned();
		let locks_inputs = steps.iter().any(|step| {
			matches!(step, QuickStep::Add { installable, .. } if !installable.starts_with("nixpkgs#"))
		});
		if locks_inputs && !command(&log, "nix", &["flake", "lock", &root]).await {
			failed += 1;
		}
		for step in &steps {
			match step {
				QuickStep::Add { scope, installable } => {
					let before = elements().await;
					let args = [
						"profile",
						"add",
						"--priority",
						PRIORITY,
						"--inputs-from",
						&root,
						installable,
					];
					if !command(&log, "nix", &args).await {
						failed += 1;
						continue;
					}
					let after = elements().await;
					if let Ok(mut added) = added.lock() {
						added.extend(after.difference(&before).map(|element| QuickInstall {
							scope: *scope,
							installable: installable.clone(),
							element: element.clone(),
						}));
					}
				}
				QuickStep::Remove { element } => {
					if !command(&log, "nix", &["profile", "remove", element]).await {
						failed += 1;
					}
				}
			}
		}
		failed
	};
	let outcome = tokio::select! {
		failed = work => if failed == 0 {
			QuickOutcome::Succeeded
		} else {
			QuickOutcome::Failed(format!(
				"{failed} profile change(s) failed; the configuration has them, so a sync applies them"
			))
		},
		_ = cancel => QuickOutcome::Cancelled,
	};
	(outcome, added.into_inner().unwrap_or_default())
}

/// Removes every recorded entry in `elements` that is still in the user's
/// profile, logging rather than failing: the switch they were waiting for
/// succeeded.
pub async fn remove(elements: &[String], log: impl Fn(String) + Send + Sync) {
	if elements.is_empty() {
		return;
	}
	let present = self::elements().await;
	let names: Vec<&str> = elements
		.iter()
		.filter(|element| present.contains(*element))
		.map(String::as_str)
		.collect();
	if names.is_empty() {
		return;
	}
	let mut args = vec!["profile", "remove"];
	args.extend(names);
	if !command(&log, "nix", &args).await {
		log(
			"Could not remove the quick profile entries; `nix profile remove` them by hand.".into(),
		);
	}
}

/// Names of the elements in the user's default profile.
async fn elements() -> BTreeSet<String> {
	let Ok(output) = Command::new("nix")
		.args(["profile", "list", "--json"])
		.kill_on_drop(true)
		.output()
		.await
	else {
		return BTreeSet::new();
	};
	parse_elements(&output.stdout)
}

fn parse_elements(raw: &[u8]) -> BTreeSet<String> {
	serde_json::from_slice::<serde_json::Value>(raw)
		.ok()
		.and_then(|value| {
			value
				.get("elements")
				.and_then(serde_json::Value::as_object)
				.map(|elements| elements.keys().cloned().collect())
		})
		.unwrap_or_default()
}

/// Runs one command to completion, logging it and its output. True on
/// success.
async fn command(log: &(impl Fn(String) + Send + Sync), program: &str, args: &[&str]) -> bool {
	log(format!("$ {program} {}", args.join(" ")));
	let output = Command::new(program)
		.args(args)
		.kill_on_drop(true)
		.output()
		.await;
	match output {
		Ok(output) => {
			for line in String::from_utf8_lossy(&output.stdout)
				.lines()
				.chain(String::from_utf8_lossy(&output.stderr).lines())
				.filter(|line| !line.trim().is_empty())
			{
				log(line.to_string());
			}
			output.status.success()
		}
		Err(error) => {
			log(format!("{program}: {error}"));
			false
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn identity(root: &str) -> ConfigurationIdentity {
		ConfigurationIdentity {
			root: root.into(),
			dendritic_detection: true,
			host: None,
			user: None,
			home_configuration: None,
		}
	}

	#[test]
	fn profile_elements_are_read_from_the_v3_listing() {
		let raw = br#"{"elements":{"ripgrep":{"active":true},"fd-1":{"active":true}},"version":3}"#;
		let names: Vec<String> = parse_elements(raw).into_iter().collect();
		assert_eq!(names, ["fd-1", "ripgrep"]);
		assert!(parse_elements(b"not json").is_empty());
	}

	#[test]
	fn unsynced_targets_belong_to_the_configuration_that_wrote_them() {
		let (here, there) = (identity("/here"), identity("/there"));
		let mut state = QuickState::default();
		state.mark_unsynced(&here, Target::NixosSystem);
		state.installs.push(QuickInstall {
			scope: Target::NixosSystem,
			installable: "nixpkgs#fd".into(),
			element: "fd".into(),
		});
		assert_eq!(state.unsynced_for(&here), [Target::NixosSystem]);
		assert!(state.unsynced_for(&there).is_empty());

		state.mark_unsynced(&there, Target::HomeManager);
		assert!(state.unsynced_for(&here).is_empty());
		assert_eq!(state.installs.len(), 1);

		let cleanup = state.cleanup_for(&[Target::NixosSystem]);
		state.mark_synced(&there, &[Target::HomeManager], &cleanup);
		assert!(state.unsynced_for(&there).is_empty());
		assert!(state.installs.is_empty());
	}
}
