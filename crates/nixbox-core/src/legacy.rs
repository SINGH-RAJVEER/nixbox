//! Adopt generated conventional modules in the user's existing Nix files.

use std::path::Path;

use anyhow::Result;
use nixbox_config::{Config, Target};

/// Fold one conventional target using explicit paths. The caller owns locking,
/// version control, and any subsequent rebuild.
pub fn fold_scope(root: &Path, home_main: &Path, nixos_main: &Path, scope: Target) -> Result<bool> {
	nixbox_nix::manifest::fold_inline_scope(
		root,
		home_main,
		nixos_main,
		scope == Target::HomeManager,
	)
}

pub(crate) fn fold_generated_modules(config: &Config) -> Result<()> {
	if ![Target::HomeManager, Target::NixosSystem]
		.into_iter()
		.any(|scope| {
			[
				config.legacy_managed_file_for(scope),
				config.legacy_flake_manifest_for(scope),
				config.legacy_settings_file_for(scope),
				config.profile_module_for(scope),
				config.home_integration_file(),
			]
			.iter()
			.any(|path| path.symlink_metadata().is_ok())
		}) {
		return Ok(());
	}
	crate::configurations::ensure_detection_mode(config)?;
	let _journal = crate::vcs::AppliedJournal::acquire(config)?;
	let home_main = config.main_file_for(Target::HomeManager);
	let nixos_main = config.main_file_for(Target::NixosSystem);
	let root = config.config_root();
	for scope in [Target::HomeManager, Target::NixosSystem] {
		fold_scope(&root, &home_main, &nixos_main, scope)?;
	}
	Ok(())
}
