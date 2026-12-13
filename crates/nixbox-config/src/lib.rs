mod settings;
mod telemetry;

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};

pub use telemetry::{
	TELEMETRY_CONSENT_VERSION, TelemetryCategory, TelemetrySettings, TelemetryStatus,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
	HomeManager,
	NixosSystem,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum InputMode {
	#[default]
	Vim,
	Normal,
}

impl InputMode {
	pub fn label(self) -> &'static str {
		match self {
			InputMode::Vim => "Vim mode",
			InputMode::Normal => "Normal mode",
		}
	}
}

/// What the desktop GUI's navigation tabs show.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TabLabels {
	Icons,
	#[default]
	IconsAndNames,
	Names,
}

impl TabLabels {
	pub const ALL: [TabLabels; 3] = [TabLabels::Icons, TabLabels::IconsAndNames, TabLabels::Names];

	pub fn label(self) -> &'static str {
		match self {
			TabLabels::Icons => "Icons",
			TabLabels::IconsAndNames => "Icons and names",
			TabLabels::Names => "Names",
		}
	}

	/// The stored, kebab-case spelling.
	pub fn name(self) -> &'static str {
		match self {
			TabLabels::Icons => "icons",
			TabLabels::IconsAndNames => "icons-and-names",
			TabLabels::Names => "names",
		}
	}

	pub fn from_name(name: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|labels| labels.name() == name)
	}

	pub fn shows_icons(self) -> bool {
		self != TabLabels::Names
	}

	pub fn shows_names(self) -> bool {
		self != TabLabels::Icons
	}
}

impl Target {
	pub fn label(self) -> &'static str {
		match self {
			Target::HomeManager => "home-manager",
			Target::NixosSystem => "nixos",
		}
	}

	/// Short scope tag for compact display in the TUI.
	pub fn tag(self) -> &'static str {
		match self {
			Target::HomeManager => "hm",
			Target::NixosSystem => "nixos",
		}
	}

	/// Display name for prose and buttons.
	pub fn title(self) -> &'static str {
		match self {
			Target::HomeManager => "Home Manager",
			Target::NixosSystem => "NixOS",
		}
	}

	/// The target a package can be moved across to.
	#[must_use]
	pub fn other(self) -> Self {
		match self {
			Target::HomeManager => Target::NixosSystem,
			Target::NixosSystem => Target::HomeManager,
		}
	}
}

/// How managed Nix files indent nested code.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum IndentStyle {
	#[default]
	Tabs,
	Spaces,
}

impl IndentStyle {
	pub const ALL: [IndentStyle; 2] = [IndentStyle::Tabs, IndentStyle::Spaces];

	pub fn label(self) -> &'static str {
		match self {
			IndentStyle::Tabs => "Tabs",
			IndentStyle::Spaces => "Spaces",
		}
	}

	/// The stored, kebab-case spelling.
	pub fn name(self) -> &'static str {
		match self {
			IndentStyle::Tabs => "tabs",
			IndentStyle::Spaces => "spaces",
		}
	}

	pub fn from_name(name: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|style| style.name() == name)
	}
}

/// Formatting applied to every Nix file nixbox writes and owns. Files the
/// user owns, such as `flake.nix` or `configuration.nix`, are never
/// reformatted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NixFormat {
	pub indent: IndentStyle,
	/// Spaces per level when `indent` is `spaces`. Tabs ignore it.
	pub indent_width: u8,
	/// The most consecutive blank lines kept.
	pub max_blank_lines: u8,
}

impl NixFormat {
	pub const INDENT_WIDTHS: std::ops::RangeInclusive<u8> = 1..=8;
	pub const MAX_BLANK_LINES: std::ops::RangeInclusive<u8> = 0..=3;

	/// The text of one indentation level.
	pub fn unit(&self) -> String {
		match self.indent {
			IndentStyle::Tabs => "\t".to_string(),
			IndentStyle::Spaces => " ".repeat(usize::from(
				self.indent_width
					.clamp(*Self::INDENT_WIDTHS.start(), *Self::INDENT_WIDTHS.end()),
			)),
		}
	}
}

impl Default for NixFormat {
	fn default() -> Self {
		Self {
			indent: IndentStyle::Tabs,
			indent_width: 4,
			max_blank_lines: 1,
		}
	}
}

const MAX_RECENT_SEARCHES: usize = 20;
pub const DEFAULT_CHANNEL: &str = "nixpkgs-26.05";

/// The public build stamp for a nightly or the Cargo version for a stable release.
pub fn release_version() -> &'static str {
	env!("CARGO_PKG_VERSION_PRE")
		.strip_prefix("nightly.")
		.and_then(|suffix| suffix.split('.').next())
		.filter(|stamp| stamp.contains('T') && stamp.ends_with('Z'))
		.or(option_env!("NIXBOX_BUILD_STAMP"))
		.unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Identity shared by every operation in one session and its recovery file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigurationIdentity {
	pub root: PathBuf,
	#[serde(default = "default_dendritic_detection")]
	pub dendritic_detection: bool,
	pub host: Option<String>,
	pub user: Option<String>,
	#[serde(default)]
	pub home_configuration: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
	pub channel: String,
	pub target: Target,
	#[serde(default = "default_theme")]
	pub theme: String,
	#[serde(default)]
	pub input_mode: InputMode,
	#[serde(default)]
	pub tab_labels: TabLabels,
	/// Whether the desktop GUI draws a close button at the right of its tabs.
	#[serde(default = "default_close_button")]
	pub close_button: bool,
	/// Discover native flake-parts modules instead of conventional entry files.
	#[serde(default = "default_dendritic_detection")]
	pub dendritic_detection: bool,
	/// Add and remove packages with `nix profile` straight away, writing them
	/// to the configuration but leaving the rebuild for an explicit sync.
	#[serde(default)]
	pub quick_install: bool,
	/// Enable the experimental configuration migration preview.
	#[serde(default)]
	pub config_migration: bool,
	/// Evaluate the configuration before a switch, so evaluation errors stop
	/// it before anything is built or activated.
	#[serde(default = "default_preflight_eval")]
	pub preflight_eval: bool,
	/// How the next rebuild runs. Set by the session for one rebuild and
	/// never saved.
	#[serde(skip)]
	pub run: RunOptions,
	/// Desktop keyboard overrides. Missing actions use their defaults; empty lists disable them.
	#[serde(default)]
	pub gui_shortcuts: BTreeMap<String, Vec<String>>,
	/// Optional usage collection. Only explicit consent changes may persist this field.
	#[serde(default)]
	pub telemetry: TelemetrySettings,
	/// Formatting for the Nix files nixbox manages.
	#[serde(default)]
	pub nix_format: NixFormat,
	#[serde(default)]
	pub recent_searches: Vec<String>,
	/// The configuration directory nixbox edits and rebuilds. `None` uses
	/// `~/.config/nixos`; `NIXBOX_CONFIG_DIR` overrides both.
	#[serde(default)]
	pub config_dir: Option<PathBuf>,
	/// Override for the user's main home-manager config (defaults to
	/// `<config_root>/home.nix`). Scanned for externally-declared packages.
	#[serde(default)]
	pub home_manager_main_file: Option<PathBuf>,
	/// Override for the user's main NixOS config (defaults to a local
	/// `configuration.nix` if present, else `/etc/nixos/configuration.nix`).
	#[serde(default)]
	pub nixos_main_file: Option<PathBuf>,
	/// Selected flake output and attached Home Manager user.
	#[serde(default)]
	pub nixos_host: Option<String>,
	#[serde(default)]
	pub home_user: Option<String>,
	#[serde(default)]
	pub home_configuration: Option<String>,
	/// Resolved import-tree directory; discovered afresh, never persisted.
	#[serde(skip)]
	pub native_modules_dir: Option<PathBuf>,
	#[serde(skip)]
	pub legacy_system_module: bool,
	#[serde(skip)]
	pub legacy_home_module: bool,
}

/// Every theme name `theme` accepts.
///
/// The palettes themselves belong to the front-end that draws them, but the
/// name is a stored setting, so validating one must not require the TUI to be
/// compiled in. A test in `nixbox-tui` keeps the two lists in step.
pub const THEMES: [&str; 6] = [
	"default",
	"dracula",
	"gruvbox",
	"nord",
	"catppuccin",
	"monokai",
];

fn default_theme() -> String {
	"default".to_string()
}

fn default_close_button() -> bool {
	true
}

fn default_preflight_eval() -> bool {
	true
}

fn default_dendritic_detection() -> bool {
	true
}

impl Default for Config {
	fn default() -> Self {
		Self {
			channel: DEFAULT_CHANNEL.to_string(),
			target: Target::NixosSystem,
			theme: default_theme(),
			input_mode: InputMode::default(),
			tab_labels: TabLabels::default(),
			close_button: default_close_button(),
			dendritic_detection: default_dendritic_detection(),
			quick_install: false,
			config_migration: false,
			preflight_eval: default_preflight_eval(),
			run: RunOptions::default(),
			gui_shortcuts: BTreeMap::new(),
			telemetry: TelemetrySettings::default(),
			nix_format: NixFormat::default(),
			recent_searches: Vec::new(),
			config_dir: None,
			home_manager_main_file: None,
			nixos_main_file: None,
			nixos_host: None,
			home_user: None,
			home_configuration: None,
			native_modules_dir: None,
			legacy_system_module: false,
			legacy_home_module: false,
		}
	}
}

impl Config {
	pub fn identity(&self) -> ConfigurationIdentity {
		let root = self.config_root();
		ConfigurationIdentity {
			dendritic_detection: self.dendritic_detection,
			root: root.canonicalize().unwrap_or_else(|_| {
				if root.is_absolute() {
					root.clone()
				} else {
					std::env::current_dir().unwrap_or_default().join(&root)
				}
			}),
			host: self.nixos_host.clone(),
			user: self.home_user.clone(),
			home_configuration: self.home_configuration.clone(),
		}
	}

	/// Pushes a query to the front of recent_searches, dedups, caps the list.
	pub fn push_recent(&mut self, query: String) {
		let trimmed = query.trim().to_string();
		if trimmed.is_empty() {
			return;
		}
		self.recent_searches.retain(|q| q != &trimmed);
		self.recent_searches.insert(0, trimmed);
		if self.recent_searches.len() > MAX_RECENT_SEARCHES {
			self.recent_searches.truncate(MAX_RECENT_SEARCHES);
		}
	}
}

impl Config {
	/// Root of the configuration managed by nixbox, independent of the target.
	pub fn config_root(&self) -> PathBuf {
		config_dir_from_env()
			.or_else(|| self.config_dir.clone())
			.unwrap_or_else(default_config_dir)
	}

	/// Returns the path where nixbox writes its managed packages file for the
	/// current target.
	pub fn managed_file(&self) -> PathBuf {
		self.managed_file_for(self.target)
	}

	/// Returns the file that holds `target`'s packages. In a conventional
	/// configuration that is the user's own main file; a dendritic layout
	/// keeps them in a generated module.
	pub fn managed_file_for(&self, target: Target) -> PathBuf {
		if self.native_modules_dir.is_none() {
			return self.main_file_for(target);
		}
		self.legacy_managed_file_for(target)
	}

	/// The generated package module older releases wrote at the
	/// configuration root, and dendritic layouts still use.
	pub fn legacy_managed_file_for(&self, target: Target) -> PathBuf {
		match target {
			Target::HomeManager => self
				.generated_dir_for(target)
				.join("nixbox-home-packages.nix"),
			Target::NixosSystem => self
				.generated_dir_for(target)
				.join("nixbox-system-packages.nix"),
		}
	}

	pub fn generated_dir_for(&self, target: Target) -> PathBuf {
		let legacy = match target {
			Target::NixosSystem => self.legacy_system_module,
			Target::HomeManager => self.legacy_home_module,
		};
		let Some(tree) = self.native_modules_dir.as_ref().filter(|_| !legacy) else {
			return self.config_root();
		};
		let encoded = |name: &str| {
			name.as_bytes()
				.iter()
				.map(|byte| format!("{byte:02x}"))
				.collect::<String>()
		};
		if let Some(output) = &self.home_configuration {
			return tree.join("nixbox").join("homes").join(encoded(output));
		}
		let mut directory = tree
			.join("nixbox")
			.join("hosts")
			.join(encoded(self.nixos_host.as_deref().unwrap_or("nixos")));
		if target == Target::HomeManager {
			directory = directory
				.join("users")
				.join(encoded(self.home_user.as_deref().unwrap_or("unselected")));
		}
		directory
	}

	/// Flake outputs share the target's package module.
	pub fn flake_manifest_for(&self, target: Target) -> PathBuf {
		self.managed_file_for(target)
	}

	/// Previous releases kept flake outputs in a separate module. Only the
	/// automatic upgrade uses this path; new writes use `managed_file_for`.
	pub fn legacy_flake_manifest_for(&self, target: Target) -> PathBuf {
		match target {
			Target::HomeManager => self.config_root().join("nixbox-home-flakes.nix"),
			Target::NixosSystem => self.config_root().join("nixbox-system-flakes.nix"),
		}
	}

	/// The generated module holding package priorities and pins.
	pub fn overrides_file_for(&self, target: Target) -> PathBuf {
		self.generated_dir_for(target).join(match target {
			Target::HomeManager => "nixbox-home-overrides.nix",
			Target::NixosSystem => "nixbox-system-overrides.nix",
		})
	}

	/// Returns the file nixbox writes `target`'s package options into: the
	/// main file in a conventional configuration, a generated module in a
	/// dendritic layout.
	pub fn settings_file_for(&self, target: Target) -> PathBuf {
		if self.native_modules_dir.is_none() {
			return self.main_file_for(target);
		}
		self.legacy_settings_file_for(target)
	}

	/// The generated settings module older releases wrote, and dendritic
	/// layouts still use.
	pub fn legacy_settings_file_for(&self, target: Target) -> PathBuf {
		match target {
			Target::HomeManager => self
				.generated_dir_for(target)
				.join("nixbox-home-settings.nix"),
			Target::NixosSystem => self
				.generated_dir_for(target)
				.join("nixbox-system-settings.nix"),
		}
	}

	/// Returns the module that declares the independent package profile for
	/// a target whose packages live in its main file.
	pub fn profile_module_for(&self, target: Target) -> PathBuf {
		match target {
			Target::HomeManager => self.config_root().join("nixbox-home-profile.nix"),
			Target::NixosSystem => self.config_root().join("nixbox-system-profile.nix"),
		}
	}

	/// Returns the NixOS module that puts the Home Manager package profile on
	/// PATH when Home Manager runs inside NixOS.
	pub fn home_integration_file(&self) -> PathBuf {
		self.generated_dir_for(Target::HomeManager)
			.join("nixbox-home-integration.nix")
	}

	/// Returns the root flake that owns the inputs used by nixbox modules.
	pub fn flake_file(&self) -> PathBuf {
		self.config_root().join("flake.nix")
	}

	/// Returns the directory where nixbox keeps its generated nix files.
	pub fn home_manager_dir(&self) -> PathBuf {
		self.config_root()
	}

	/// Returns the user's main config file for the current target.
	pub fn main_file(&self) -> PathBuf {
		self.main_file_for(self.target)
	}

	/// Returns the user's main config file for an arbitrary target.
	pub fn main_file_for(&self, target: Target) -> PathBuf {
		match target {
			Target::HomeManager => self
				.home_manager_main_file
				.clone()
				.unwrap_or_else(|| self.config_root().join("home.nix")),
			Target::NixosSystem => self.nixos_main_file.clone().unwrap_or_else(|| {
				// Prefer the user-local config dir (common with flake setups),
				// fall back to the traditional system path otherwise.
				let local = self.config_root().join("configuration.nix");
				if local.exists() {
					local
				} else {
					PathBuf::from("/etc/nixos/configuration.nix")
				}
			}),
		}
	}

	pub fn load_or_default() -> Result<Self> {
		settings::load(&settings_path()?)
	}

	/// Saves ordinary preferences while preserving the latest saved consent.
	pub fn save(&self) -> Result<()> {
		settings::save(&settings_path()?, self)
	}

	/// Persists an explicit consent change without saving other in-memory preferences.
	/// A failed disable still leaves this instance opted out.
	pub fn set_telemetry_enabled(&mut self, enabled: bool) -> Result<()> {
		if !enabled {
			self.telemetry.enabled = false;
		}
		self.telemetry = settings::set_telemetry_enabled(&settings_path()?, enabled)?;
		Ok(())
	}
	pub fn set_telemetry_category(
		&mut self,
		category: TelemetryCategory,
		enabled: bool,
	) -> Result<()> {
		self.telemetry = settings::update_telemetry(&settings_path()?, |settings| {
			settings.with_category(category, enabled)
		})?;
		Ok(())
	}
}

pub fn settings_path() -> Result<PathBuf> {
	// Respect an explicit isolated configuration directory on every platform,
	// including macOS where BaseDirs otherwise uses Application Support.
	if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME")
		.map(PathBuf::from)
		.filter(|directory| directory.is_absolute())
	{
		return Ok(directory.join("nixbox").join("settings.json"));
	}
	let base = BaseDirs::new().context("locating user directories")?;
	Ok(base.config_dir().join("nixbox").join("settings.json"))
}

/// The directory `NIXBOX_CONFIG_DIR` names, which wins over the saved setting.
pub fn config_dir_from_env() -> Option<PathBuf> {
	std::env::var_os("NIXBOX_CONFIG_DIR").map(PathBuf::from)
}

/// The configuration directory used when nothing names another one.
pub fn default_config_dir() -> PathBuf {
	if let Some(base) = BaseDirs::new() {
		base.config_dir().join("nixos")
	} else {
		PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/nixos")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn nix_format_reads_snake_case_keys_and_fills_missing_ones() {
		let config: Config = serde_json::from_str(
			r#"{"channel":"x","target":"nixos-system","nix_format":{"indent":"spaces","indent_width":2}}"#,
		)
		.expect("settings with a partial nix_format");
		assert_eq!(config.nix_format.indent, IndentStyle::Spaces);
		assert_eq!(config.nix_format.indent_width, 2);
		assert_eq!(config.nix_format.max_blank_lines, 1);
		assert_eq!(config.nix_format.unit(), "  ");
		let legacy: Config = serde_json::from_str(r#"{"channel":"x","target":"nixos-system"}"#)
			.expect("settings without nix_format");
		assert_eq!(legacy.nix_format, NixFormat::default());
	}

	#[test]
	fn default_config_is_nixos_on_nixpkgs_with_default_theme() {
		let cfg = Config::default();
		assert_eq!(cfg.channel, "nixpkgs-26.05");
		assert_eq!(cfg.target, Target::NixosSystem);
		assert_eq!(cfg.theme, "default");
		assert_eq!(cfg.input_mode, InputMode::Vim);
		assert!(cfg.recent_searches.is_empty());
		assert_eq!(cfg.telemetry, TelemetrySettings::default());
		assert!(cfg.home_manager_main_file.is_none());
		assert!(cfg.nixos_main_file.is_none());
	}

	#[test]
	fn target_labels_and_tags_are_stable() {
		assert_eq!(Target::HomeManager.label(), "home-manager");
		assert_eq!(Target::HomeManager.tag(), "hm");
		assert_eq!(Target::NixosSystem.label(), "nixos");
		assert_eq!(Target::NixosSystem.tag(), "nixos");
	}

	#[test]
	fn push_recent_trims_deduplicates_and_moves_to_front() {
		let mut cfg = Config::default();
		cfg.push_recent(" ripgrep ".into());
		cfg.push_recent("fd".into());
		cfg.push_recent("ripgrep".into());
		cfg.push_recent("   ".into());

		assert_eq!(cfg.recent_searches, vec!["ripgrep", "fd"]);
	}

	#[test]
	fn push_recent_caps_history() {
		let mut cfg = Config::default();
		for i in 0..25 {
			cfg.push_recent(format!("pkg-{i}"));
		}

		assert_eq!(cfg.recent_searches.len(), 20);
		assert_eq!(cfg.recent_searches.first().unwrap(), "pkg-24");
		assert_eq!(cfg.recent_searches.last().unwrap(), "pkg-5");
	}

	#[test]
	fn config_deserialization_applies_defaults_for_new_fields() {
		let cfg: Config = serde_json::from_str(
			r#"{
                "channel": "nixpkgs-unstable",
                "target": "home-manager"
            }"#,
		)
		.expect("deserialize config");

		assert_eq!(cfg.channel, "nixpkgs-unstable");
		assert_eq!(cfg.target, Target::HomeManager);
		assert_eq!(cfg.theme, "default");
		assert_eq!(cfg.input_mode, InputMode::Vim);
		assert_eq!(cfg.tab_labels, TabLabels::IconsAndNames);
		assert!(cfg.close_button);
		assert!(cfg.dendritic_detection);
		assert!(cfg.gui_shortcuts.is_empty());
		assert_eq!(cfg.telemetry, TelemetrySettings::default());
		assert!(cfg.recent_searches.is_empty());
		assert!(cfg.home_manager_main_file.is_none());
		assert!(cfg.nixos_main_file.is_none());
	}

	#[test]
	fn input_modes_have_stable_names() {
		assert_eq!(serde_json::to_string(&InputMode::Vim).unwrap(), r#""vim""#);
		assert_eq!(
			serde_json::to_string(&InputMode::Normal).unwrap(),
			r#""normal""#
		);
		assert_eq!(InputMode::Vim.label(), "Vim mode");
		assert_eq!(InputMode::Normal.label(), "Normal mode");
	}

	#[test]
	fn desktop_shortcuts_round_trip_overrides_and_disabled_actions() {
		let mut config = Config::default();
		config
			.gui_shortcuts
			.insert("settings".into(), vec!["f2".into(), "ctrl-s".into()]);
		config.gui_shortcuts.insert("quit".into(), Vec::new());
		let restored: Config =
			serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
		assert_eq!(restored.gui_shortcuts, config.gui_shortcuts);
		assert_eq!(restored.input_mode, InputMode::Vim);
	}

	#[test]
	fn tab_labels_store_their_kebab_case_names() {
		for labels in TabLabels::ALL {
			assert_eq!(
				serde_json::to_string(&labels).unwrap(),
				format!("\"{}\"", labels.name())
			);
			assert_eq!(TabLabels::from_name(labels.name()), Some(labels));
		}
		assert_eq!(TabLabels::from_name("emoji"), None);
	}

	#[test]
	fn the_environment_then_the_setting_then_the_default_names_the_config_root() {
		let cfg = Config {
			config_dir: Some(PathBuf::from("/tmp/saved-config")),
			..Config::default()
		};
		// SAFETY: no other test in this crate reads or writes the environment.
		unsafe { std::env::remove_var("NIXBOX_CONFIG_DIR") };
		assert_eq!(cfg.config_root(), PathBuf::from("/tmp/saved-config"));
		assert_eq!(
			cfg.flake_file(),
			PathBuf::from("/tmp/saved-config/flake.nix")
		);
		assert_eq!(Config::default().config_root(), default_config_dir());
		unsafe { std::env::set_var("NIXBOX_CONFIG_DIR", "/tmp/env-config") };
		assert_eq!(cfg.config_root(), PathBuf::from("/tmp/env-config"));
		unsafe { std::env::remove_var("NIXBOX_CONFIG_DIR") };
	}

	#[test]
	fn explicit_main_file_overrides_are_respected() {
		let cfg = Config {
			home_manager_main_file: Some(PathBuf::from("/tmp/home.nix")),
			nixos_main_file: Some(PathBuf::from("/tmp/configuration.nix")),
			..Config::default()
		};

		assert_eq!(
			cfg.main_file_for(Target::HomeManager),
			PathBuf::from("/tmp/home.nix")
		);
		assert_eq!(
			cfg.main_file_for(Target::NixosSystem),
			PathBuf::from("/tmp/configuration.nix")
		);
	}
}

/// One-off adjustments to a single rebuild.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
	/// Build locally when a binary cache cannot be reached
	/// (`--option fallback true`).
	pub fallback: bool,
	/// Time to wait before retrying a transient failure.
	pub retry_delay: std::time::Duration,
	/// Only check the configuration instead of switching to it.
	pub check: Option<CheckLevel>,
	/// Have Home Manager move files in its way aside with this extension.
	pub backup_extension: Option<String>,
	/// Delete old generations and unreferenced store paths first.
	pub collect_garbage: bool,
}

/// How far a check-only rebuild goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckLevel {
	/// Evaluate the configuration.
	Evaluate,
	/// Build it, without activating anything.
	Build,
}
