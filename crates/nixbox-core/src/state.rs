//! The work that must survive a crash or a kill: operations that were queued
//! but never reached a manifest, the operation that was mid-rebuild, and the
//! last error.
//!
//! The manifest is written *before* the rebuild starts, so an interrupted
//! rebuild has already changed the files on disk. Recovering from one means
//! re-running the rebuild for that scope, not re-applying the operation.
//!
//! This lives in the engine rather than in a front-end because the file is
//! shared: work queued in the TUI is resumable from the CLI and the other way
//! round. The field names are an on-disk format.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use nixbox_config::{Config, ConfigurationIdentity, Target};
use serde::{Deserialize, Serialize};

use crate::op::Op;

/// The rebuild that was running when the process went away.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InProgress {
	pub scope: Target,
	pub label: String,
	#[serde(default)]
	pub activation: crate::Activation,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
	#[serde(default)]
	pub context: Option<ConfigurationIdentity>,
	#[serde(default)]
	pub pending_queue: Vec<Op>,
	#[serde(default)]
	pub in_progress: Option<InProgress>,
	#[serde(default)]
	pub last_error: Option<String>,
	/// Targets whose configuration holds quick-installed changes that no
	/// rebuild has activated yet. Read and written through
	/// [`crate::quick::QuickState`].
	#[serde(default)]
	pub unsynced: Vec<Target>,
	/// The configuration `unsynced` belongs to, separate from `context`,
	/// which binds queued work.
	#[serde(default)]
	pub unsynced_context: Option<ConfigurationIdentity>,
	/// Entries nixbox added to the user's profile, removed again on sync.
	#[serde(default)]
	pub quick_installs: Vec<crate::quick::QuickInstall>,
	/// Why the last rebuild failed, when nixbox recognised it.
	#[serde(default)]
	pub last_failure: Option<crate::failure::FailedRebuild>,
	/// Packages left out of their manifest until a rebuild succeeds.
	#[serde(default)]
	pub held_back: Vec<crate::failure::HeldBack>,
	/// The nixpkgs of the last successful configuration rebuild.
	#[serde(default)]
	pub last_good: Option<nixbox_nix::preflight::LockedNixpkgs>,
	/// A bisection that was running. It is not resumed: its packages go
	/// back into the manifest.
	#[serde(default)]
	pub bisect: Option<crate::failure::Bisect>,
	/// Packages that failed, and on which nixpkgs.
	#[serde(default)]
	pub history: Vec<crate::failure::FailureRecord>,
}

impl PersistedState {
	/// Refuses `config` when the saved work belongs to another configuration.
	/// The last failure is informational and is not checked: restoring reads
	/// it only when the context matches.
	pub fn ensure_context(&self, config: &Config) -> Result<()> {
		if self.pending_queue.is_empty()
			&& self.in_progress.is_none()
			&& self.held_back.is_empty()
			&& self.bisect.is_none()
		{
			return Ok(());
		}
		match &self.context {
			Some(context) => anyhow::ensure!(
				context == &config.identity(),
				"saved work belongs to another configuration/host/user; select its original target or explicitly discard it"
			),
			None => anyhow::ensure!(
				config.native_modules_dir.is_none(),
				"legacy saved work has no host/user identity; finish or discard it before using dendritic target selection"
			),
		}
		Ok(())
	}

	/// Refuses to `action` while saved work is bound to the selected
	/// configuration: a queue, an interrupted rebuild, packages held back, or
	/// a package search.
	pub fn ensure_idle(&self, action: &str) -> Result<()> {
		anyhow::ensure!(
			self.pending_queue.is_empty() && self.in_progress.is_none(),
			"finish or discard saved work before {action}"
		);
		ensure_no_recovery(&self.held_back, self.bisect.as_ref(), action)
	}

	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.pending_queue.is_empty()
			&& self.in_progress.is_none()
			&& self.last_error.is_none()
			&& self.unsynced.is_empty()
			&& self.quick_installs.is_empty()
			&& self.last_failure.is_none()
			&& self.held_back.is_empty()
			&& self.bisect.is_none()
			&& self.last_good.is_none()
			&& self.history.is_empty()
	}

	/// Reads the saved state, or `None` when there is nothing to resume.
	///
	/// A malformed file is treated as nothing rather than as an error: it is a
	/// cache of interrupted work, and refusing to start because of it would be
	/// worse than dropping it.
	#[must_use]
	pub fn load() -> Option<Self> {
		let path = state_path().ok()?;
		if !path.exists() {
			return None;
		}
		let raw = fs::read_to_string(&path).ok()?;
		serde_json::from_str(&raw).ok()
	}

	/// Writes the state, removing the file entirely once nothing is left.
	pub fn save(&self) -> Result<()> {
		let path = state_path()?;
		if self.is_empty() {
			if path.exists() {
				let _ = fs::remove_file(&path);
			}
			return Ok(());
		}
		if let Some(parent) = path.parent() {
			fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
		}
		let raw = serde_json::to_string_pretty(self)?;
		fs::write(&path, raw).with_context(|| format!("writing {}", path.display()))?;
		Ok(())
	}

	/// Forgets everything, removing the file.
	pub fn clear() -> Result<()> {
		Self::default().save()
	}
}

/// Refuses to `action` while packages are out of their manifest for a
/// held-back rebuild or a package search. Only the configuration that left
/// them out can put them back.
pub(crate) fn ensure_no_recovery(
	held_back: &[crate::failure::HeldBack],
	bisect: Option<&crate::failure::Bisect>,
	action: &str,
) -> Result<()> {
	if let Some(bisect) = bisect {
		anyhow::bail!(
			"a package search is running on the {} configuration; let it finish or cancel it before {action}",
			bisect.scope.label()
		);
	}
	if let Some(first) = held_back.first() {
		let names: Vec<&str> = held_back.iter().map(|held| held.package.as_str()).collect();
		anyhow::bail!(
			"{} {} held back from the {} manifest; rebuild that target on its original configuration, or discard the saved work there, before {action}",
			names.join(", "),
			if names.len() == 1 { "is" } else { "are" },
			first.scope.label()
		);
	}
	Ok(())
}

pub fn state_path() -> Result<PathBuf> {
	Ok(nixbox_config::settings_path()?.with_file_name("state.json"))
}
