use crate::{Engine, PersistedState, Restored, Session};
use anyhow::{Result, ensure};
use nixbox_config::{Config, ConfigurationIdentity, Target};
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
				// With migration on, a failed upgrade still opens the app so
				// the preview can show what is in the way.
				if config.config_migration
					&& Self::resolve_config(config.clone())
						.is_ok_and(|resolved| crate::config_migration::pending(&resolved))
					&& let Ok(mut engine) = Self::open(config.clone(), false)
				{
					// A status line cuts long text off, so the cause goes first.
					let causes: Vec<_> = error.chain().skip(1).map(ToString::to_string).collect();
					engine.upgrade_error = Some(format!(
						"Migration failed, edits are refused: {}",
						causes.join(": ")
					));
					return Ok(engine);
				}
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
	/// Refuses to move onto `target` while work bound to the current
	/// configuration is queued, running, or saved. Moving onto the
	/// configuration that owns saved work is allowed: it is the way back.
	fn ensure_selection_idle(&self, target: &ConfigurationIdentity) -> Result<()> {
		const ACTION: &str = "changing configuration";
		ensure!(
			!self.is_building() && self.queue.is_empty(),
			"finish or drop queued work before {ACTION}"
		);
		crate::state::ensure_no_recovery(&self.held_back, self.bisect.as_ref(), ACTION)?;
		if let Some(saved) = PersistedState::load() {
			if saved.context.as_ref() == Some(target) && *target != self.engine.config.identity() {
				return Ok(());
			}
			// Work saved for another configuration was never loaded here, so
			// switching would overwrite it; name its owner and the way out.
			let owner = saved
				.context
				.as_ref()
				.filter(|context| **context != self.engine.config.identity());
			saved.ensure_idle(ACTION).map_err(|error| match owner {
				Some(owner) => error.context(format!(
					"the saved work belongs to {}; select that configuration to pick the work up, or discard it with `nixbox-cli resume --discard` and that selection",
					describe_identity(owner)
				)),
				None => error,
			})?;
		}
		Ok(())
	}

	/// Reload placement and manifests before saving a detection-mode change.
	pub fn set_dendritic_detection(&mut self, enabled: bool) -> Result<Restored> {
		let mut config = self.engine.config.clone();
		config.dendritic_detection = enabled;
		self.ensure_selection_idle(&resolved_identity(&config))?;
		let engine = Engine::for_interface(config)?;
		engine.config.save()?;
		Ok(self.switch_engine(engine))
	}

	pub fn select_configuration(&mut self, choice: &ConfigurationChoice) -> Result<Restored> {
		ensure!(
			self.engine.config.dendritic_detection,
			"enable dendritic detection before selecting a dendritic output"
		);
		let mut config = self.engine.config.clone();
		choice.apply(&mut config);
		self.ensure_selection_idle(&resolved_identity(&config))?;
		let engine = Engine::with_config(config)?;
		engine.config.save()?;
		Ok(self.switch_engine(engine))
	}

	/// Moves the session onto another configuration, such as another
	/// directory. Refused while work is queued, running, or holding packages
	/// out of a manifest, which all belong to the current one. Moving onto
	/// the configuration that owns saved work picks that work up as a
	/// restart would, except that a saved queue stays paused.
	pub fn change_engine(&mut self, engine: Engine) -> Result<Restored> {
		self.ensure_selection_idle(&engine.config.identity())?;
		Ok(self.switch_engine(engine))
	}
}

/// The identity an engine built from `config` carries, found without
/// building one, since building can fold generated modules into the tree.
fn resolved_identity(config: &Config) -> ConfigurationIdentity {
	Engine::resolve_config(config.clone())
		.map_or_else(|_| config.identity(), |resolved| resolved.identity())
}

/// Names a configuration for a message: its root, then the host and user or
/// the standalone Home Manager output that select it.
fn describe_identity(identity: &nixbox_config::ConfigurationIdentity) -> String {
	let mut parts = Vec::new();
	if let Some(output) = &identity.home_configuration {
		parts.push(format!("Home Manager output {output}"));
	}
	if let Some(host) = &identity.host {
		parts.push(format!("host {host}"));
	}
	if let Some(user) = &identity.user {
		parts.push(format!("user {user}"));
	}
	if parts.is_empty() {
		format!("the configuration at {}", identity.root.display())
	} else {
		format!(
			"the configuration at {} ({})",
			identity.root.display(),
			parts.join(", ")
		)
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
