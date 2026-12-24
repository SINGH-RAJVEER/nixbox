pub mod build;
pub mod config_migration;
pub mod dendritic;
pub mod failure;
pub mod flakes;
pub mod format;
pub mod github;
pub mod hardware;
pub mod inline;
pub mod manifest;
pub mod nix_log;
pub mod options;
pub mod overrides;
pub mod preflight;
pub mod scan;
pub mod search;
pub mod settings;
pub mod system_options;
pub mod wiring;

pub use build::{
	BuildEvent, NIXOS_HOST, flake_has_home_configuration, home_configuration_name,
	home_manager_switch_cmd, nixos_rebuild_switch_cmd, rebuild,
};
pub use flakes::{
	FlakeDetails, FlakeHit, fetch_flake_details, search_flakes, search_flakes_with_progress,
};
pub use manifest::{
	FlakeManifest, FlakeOutput, ImportStatus, ManagedFile, ManagedFlakeFile, Manifest, PackageMode,
	ensure_home_nix, ensure_imported, remove_import, write_home_integration, write_profile_module,
};
pub use options::{OptionEntry, OptionKind, OptionQuery, OptionSet, OptionSource, fetch_options};
pub use scan::{
	ExternalFlakePackage, ExternalPackage, ScanTarget, remove_flake_package_from_source,
	remove_from_source, scan, scan_flake_packages,
};
pub use search::{SearchHit, search};
pub use settings::{OptionPath, SettingValue, SettingsFile, SettingsManifest};
