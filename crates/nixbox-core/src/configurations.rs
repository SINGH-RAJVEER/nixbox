use crate::{Engine, PersistedState, Session};
use anyhow::{Result, ensure};
use nixbox_config::{Config, Target};
use nixbox_nix::{Manifest, dendritic::Layout};

/// All configuration-aware consumers use the same detection preference.
pub fn selected_layout(config: &Config) -> Result<Option<Layout>> {
	if !config.dendritic_detection {
		return Ok(None);
	}
	Layout::select_output(
		&config.config_root(),
		config.nixos_host.as_deref(),
		config.home_user.as_deref(),
		config.home_configuration.as_deref(),
	)
}

/// Never write conventional imports or activate a fallback host inside a
/// dendritic tree while its handling is disabled. Inspection remains read-only.
pub(crate) fn ensure_detection_mode(config: &Config) -> Result<()> {
	if !config.dendritic_detection {
		ensure!(
			Layout::inspect(&config.config_root())?.is_none(),
			"enable dendritic detection before changing or rebuilding a dendritic configuration"
		);
	}
	Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationChoice {
	pub label: String,
	pub host: Option<String>,
	pub user: Option<String>,
	pub home: Option<String>,
}

impl ConfigurationChoice {
	pub fn selected(&self, config: &Config) -> bool {
		self.host == config.nixos_host
			&& self.user == config.home_user
			&& self.home == config.home_configuration
	}
	pub fn apply(&self, config: &mut Config) {
		config.nixos_host.clone_from(&self.host);
		config.home_user.clone_from(&self.user);
		config.home_configuration.clone_from(&self.home);
		if self.home.is_some() {
			config.target = Target::HomeManager;
		}
	}
}

pub fn choices(config: &Config) -> Result<Vec<ConfigurationChoice>> {
	if !config.dendritic_detection {
		return Ok(Vec::new());
	}
	let Some(discovery) = Layout::inspect(&config.config_root())? else {
		return Ok(Vec::new());
	};
	let mut choices = Vec::new();
	for host in discovery.hosts {
		if host.users.len() != 1 {
			choices.push(ConfigurationChoice {
				label: format!("NixOS: {}", host.output),
				host: Some(host.output.clone()),
				user: None,
				home: None,
			});
		}
		for user in host.users {
			choices.push(ConfigurationChoice {
				label: format!("NixOS: {} / Home Manager: {user}", host.output),
				host: Some(host.output.clone()),
				user: Some(user),
				home: None,
			});
		}
	}
	for home in discovery.homes {
		choices.push(ConfigurationChoice {
			label: format!("Home Manager: {}", home.output),
			host: None,
			user: home.user,
			home: Some(home.output),
		});
	}
	Ok(choices)
}

impl Engine {
	/// Ambiguous supported layouts can open an interface for target selection.
	/// Operations still go through discovery and refuse an unresolved selection.
	pub fn for_interface(config: Config) -> Result<Self> {
		match Self::with_config(config.clone()) {
			Ok(engine) => Ok(engine),
			Err(error) => {
				if !config.dendritic_detection
					|| Layout::inspect(&config.config_root())?.is_none()
					|| Layout::select_output(
						&config.config_root(),
						config.nixos_host.as_deref(),
						config.home_user.as_deref(),
						config.home_configuration.as_deref(),
					)
					.is_ok()
				{
					return Err(error);
				}
				Ok(Self::from_parts(
					config,
					Manifest::default(),
					Manifest::default(),
					Vec::new(),
				))
			}
		}
	}
}

impl Session {
	fn ensure_selection_idle(&self) -> Result<()> {
		ensure!(
			!self.is_building() && self.queue.is_empty(),
			"finish or drop queued work before changing configuration"
		);
		if let Some(saved) = PersistedState::load() {
			ensure!(
				saved.pending_queue.is_empty() && saved.in_progress.is_none(),
				"finish or discard saved work before changing configuration"
			);
		}
		Ok(())
	}

	/// Reload placement and manifests before saving a detection-mode change.
	pub fn set_dendritic_detection(&mut self, enabled: bool) -> Result<()> {
		self.ensure_selection_idle()?;
		let mut config = self.engine.config.clone();
		config.dendritic_detection = enabled;
		let engine = Engine::for_interface(config)?;
		engine.config.save()?;
		self.engine = engine;
		self.clear_recovery_block();
		self.last_error = None;
		Ok(())
	}

	pub fn select_configuration(&mut self, choice: &ConfigurationChoice) -> Result<()> {
		self.ensure_selection_idle()?;
		ensure!(
			self.engine.config.dendritic_detection,
			"enable dendritic detection before selecting a dendritic output"
		);
		let mut config = self.engine.config.clone();
		choice.apply(&mut config);
		let engine = Engine::with_config(config)?;
		engine.config.save()?;
		self.engine = engine;
		self.clear_recovery_block();
		self.last_error = None;
		Ok(())
	}
}

/// Resolve the package declaration file without writing or adopting any files.
pub fn package_file(config: &Config, scope: Target) -> Result<nixbox_nix::ManagedFile> {
	let legacy = config.managed_file_for(scope);
	let home = scope == Target::HomeManager;
	if let Some(layout) = selected_layout(config)?
		&& !legacy.exists()
		&& let Some(module) = layout.editable_module(home)?
	{
		return Ok(nixbox_nix::ManagedFile::in_module(module, home).with_format(config.nix_format));
	}
	Ok(nixbox_nix::ManagedFile::new(legacy)
		.scoped(home)
		.with_format(config.nix_format))
}

pub(crate) fn flake_file(config: &Config, scope: Target) -> Result<nixbox_nix::ManagedFlakeFile> {
	let legacy = config.flake_manifest_for(scope);
	let home = scope == Target::HomeManager;
	if let Some(layout) = selected_layout(config)?
		&& !legacy.exists()
		&& let Some(module) = layout.editable_module(home)?
	{
		return Ok(
			nixbox_nix::ManagedFlakeFile::in_module(module, home).with_format(config.nix_format)
		);
	}
	Ok(nixbox_nix::ManagedFlakeFile::new(legacy)
		.scoped(home)
		.with_format(config.nix_format))
}

pub(crate) fn settings_file(config: &Config, scope: Target) -> Result<nixbox_nix::SettingsFile> {
	let legacy = config.settings_file_for(scope);
	if let Some(layout) = selected_layout(config)?
		&& !legacy.exists()
		&& let Some(module) = layout.editable_module(scope == Target::HomeManager)?
	{
		return Ok(nixbox_nix::SettingsFile::in_module(module).with_format(config.nix_format));
	}
	Ok(nixbox_nix::SettingsFile::new(legacy).with_format(config.nix_format))
}
