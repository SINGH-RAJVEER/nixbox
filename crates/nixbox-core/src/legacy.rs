//! Adopt generated conventional modules in the user's existing Nix files.

use std::path::Path;

use anyhow::Result;
use nixbox_config::Target;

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
