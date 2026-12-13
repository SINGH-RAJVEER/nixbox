//! Picking the rebuild command for a target, and running it.
//!
//! `resolve` evaluates the user's flake, which can take a while, so [`run_activation`]
//! races it against the caller's cancel signal as well as the rebuild itself.

use std::path::{Path, PathBuf};

use nixbox_config::{CheckLevel, Config, RunOptions, Target};
use nixbox_nix::build::{
	BuildEvent, NIXOS_HOST, flake_has_home_configuration, home_manager_switch_cmd,
	nixos_rebuild_switch_cmd, rebuild,
};
use nixbox_nix::nix_log::{NixLog, STRUCTURED_ARGS};
use nixbox_nix::preflight::{self, CheckDepth, ConfigKind, ConfigRef};
use tokio::sync::{mpsc, oneshot};

use crate::profile::{self, Activation};

/// Emitted when a home-manager change has to be applied through
/// `nixos-rebuild` because there is no standalone home configuration.
pub const HOME_FALLBACK_NOTE: &str =
	"No standalone homeConfigurations found; applying via nixos-rebuild.";

/// Set to `1` in the environment of a rebuild that uses
/// [`Escalation::Askpass`].
pub const ASKPASS_ENV: &str = "NIXBOX_ASKPASS";

/// Carries `LD_LIBRARY_PATH` to the askpass helper. sudo is setuid, so the
/// loader strips every `LD_` variable from its environment before the helper
/// inherits it, and a helper that loads its graphics libraries at runtime
/// needs the path back.
pub const ASKPASS_LIBRARY_PATH_ENV: &str = "NIXBOX_LD_LIBRARY_PATH";

/// When set, build a VM runner at this output link instead of switching NixOS.
pub const VM_BUILD_ENV: &str = "NIXBOX_VM_BUILD";

/// How a rebuild reports its output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogFormat {
	/// Nix's own plain output, for a terminal that shows it as it comes.
	#[default]
	Plain,
	/// Nix's structured log, which [`crate::progress::BuildProgress`] reads.
	Structured,
}

/// True when [`VM_BUILD_ENV`] sends rebuilds to a VM. Package profiles live on
/// the host, so nothing may build or roll them back while it is set.
#[must_use]
pub fn builds_vm() -> bool {
	std::env::var_os(VM_BUILD_ENV).is_some()
}

/// How a rebuild that needs root gets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Escalation {
	/// Plain `sudo`, which prompts on the controlling terminal. Right for
	/// the TUI and the CLI, which always have one.
	#[default]
	Terminal,
	/// `sudo -A` with `SUDO_ASKPASS` pointing at this program, for a
	/// front-end started without a terminal. sudo stays the parent of the
	/// rebuild, so cancelling can still signal the whole process group.
	///
	/// sudo runs the helper with the prompt as its only argument and the
	/// rebuild's environment, so [`ASKPASS_ENV`] is set there too: it is how
	/// the helper knows to ask for a password instead of starting normally.
	Askpass(PathBuf),
}

/// A resolved rebuild invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildCommand {
	pub program: String,
	pub args: Vec<String>,
	/// Added to the inherited environment when the command is spawned.
	pub envs: Vec<(String, String)>,
	/// True when a home-manager rebuild fell back to `nixos-rebuild` because
	/// the flake exposes no `homeConfigurations.<user>` output — i.e. the user
	/// wires home-manager in as a NixOS module.
	pub via_nixos_fallback: bool,
}

impl RebuildCommand {
	/// Borrowed args, in the shape [`nixbox_nix::build::rebuild`] wants.
	#[must_use]
	pub fn arg_refs(&self) -> Vec<&str> {
		self.args.iter().map(String::as_str).collect()
	}

	/// Switches a `sudo` invocation over to `escalation`. Anything that does
	/// not go through sudo is left alone.
	#[must_use]
	pub fn escalated(mut self, escalation: &Escalation) -> Self {
		if let Escalation::Askpass(helper) = escalation
			&& self.program == "sudo"
		{
			self.args.insert(0, "-A".into());
			self.envs
				.push(("SUDO_ASKPASS".into(), helper.display().to_string()));
			self.envs.push((ASKPASS_ENV.into(), "1".into()));
			if let Ok(path) = std::env::var("LD_LIBRARY_PATH") {
				self.envs.push((ASKPASS_LIBRARY_PATH_ENV.into(), path));
			}
		}
		self
	}

	/// Asks for `format`. Every command a rebuild runs is nix or a wrapper
	/// that forwards trailing nix flags, so the flags go at the end.
	#[must_use]
	pub fn with_log(mut self, format: LogFormat) -> Self {
		if format == LogFormat::Structured {
			self.args
				.extend(STRUCTURED_ARGS.iter().map(|arg| (*arg).to_string()));
		}
		self
	}

	/// The command as a user could retype it.
	#[must_use]
	pub fn display(&self) -> String {
		if self.args.is_empty() {
			self.program.clone()
		} else {
			format!("{} {}", self.program, self.args.join(" "))
		}
	}
}

/// Returns the command that applies pending changes for `scope`.
///
/// For [`Target::HomeManager`] this evaluates the flake to decide between
/// `home-manager switch` and `nixos-rebuild switch`.
/// [`VM_BUILD_ENV`] routes both targets to a VM build without activation.
pub async fn resolve(config_dir: &Path, scope: Target) -> RebuildCommand {
	if builds_vm() {
		return nixos(config_dir);
	}
	match scope {
		Target::NixosSystem => nixos(config_dir),
		Target::HomeManager => {
			if flake_has_home_configuration(config_dir).await {
				let (program, args) = home_manager_switch_cmd(config_dir);
				RebuildCommand {
					program,
					args,
					envs: Vec::new(),
					via_nixos_fallback: false,
				}
			} else {
				RebuildCommand {
					via_nixos_fallback: true,
					..nixos(config_dir)
				}
			}
		}
	}
}

/// Resolve a command using the selection frozen into the engine/session.
pub async fn resolve_for(config: &Config, scope: Target) -> anyhow::Result<RebuildCommand> {
	crate::configurations::ensure_detection_mode(config)?;
	if let Some(layout) = crate::configurations::selected_layout(config)? {
		if scope == Target::HomeManager {
			layout.require_home()?;
		}
		let root = config.config_root();
		let host = nixbox_nix::wiring::attr_name(&layout.host);
		if layout.standalone {
			anyhow::ensure!(
				scope == Target::HomeManager,
				"standalone Home Manager has no NixOS scope"
			);
			if let Some(output) = std::env::var_os(VM_BUILD_ENV) {
				return Ok(RebuildCommand {
					program: "nix".into(),
					args: vec![
						"build".into(),
						"--out-link".into(),
						output.to_string_lossy().into_owned(),
						format!(
							"{}#homeConfigurations.{host}.activationPackage",
							root.display()
						),
					],
					envs: Vec::new(),
					via_nixos_fallback: false,
				});
			}
			let (program, mut args) = home_manager_switch_cmd(&root);
			*args
				.last_mut()
				.expect("Home Manager command includes a flake reference") =
				format!("{}#{}", root.display(), layout.host);
			return Ok(RebuildCommand {
				program,
				args,
				envs: Vec::new(),
				via_nixos_fallback: false,
			});
		}
		if let Some(output) = std::env::var_os(VM_BUILD_ENV) {
			return Ok(RebuildCommand {
				program: "nix".into(),
				args: vec![
					"build".into(),
					"--print-build-logs".into(),
					"--out-link".into(),
					output.to_string_lossy().into_owned(),
					format!(
						"{}#nixosConfigurations.{host}.config.system.build.vm",
						root.display()
					),
				],
				envs: Vec::new(),
				via_nixos_fallback: false,
			});
		}
		return Ok(RebuildCommand {
			program: "sudo".into(),
			args: vec![
				"nixos-rebuild".into(),
				"switch".into(),
				"--flake".into(),
				format!("{}#{host}", root.display()),
			],
			envs: Vec::new(),
			via_nixos_fallback: scope == Target::HomeManager,
		});
	}
	Ok(resolve(&config.config_root(), scope).await)
}

/// The NixOS switch or, with [`VM_BUILD_ENV`], VM build for `config_dir`,
/// without evaluating anything.
#[must_use]
pub fn nixos(config_dir: &Path) -> RebuildCommand {
	if let Some(output) = std::env::var_os(VM_BUILD_ENV) {
		return vm_build(config_dir, Path::new(&output));
	}
	let (program, args) = nixos_rebuild_switch_cmd(config_dir);
	RebuildCommand {
		program,
		args,
		envs: Vec::new(),
		via_nixos_fallback: false,
	}
}

/// Builds the selected configuration's VM without activation or escalation.
#[must_use]
fn vm_build(config_dir: &Path, output: &Path) -> RebuildCommand {
	RebuildCommand {
		program: "nix".into(),
		args: vec![
			"build".into(),
			"--print-build-logs".into(),
			"--out-link".into(),
			output.display().to_string(),
			format!(
				"{}#nixosConfigurations.{NIXOS_HOST}.config.system.build.vm",
				config_dir.display()
			),
		],
		envs: Vec::new(),
		via_nixos_fallback: false,
	}
}

/// Runs `activation` for `scope`: a profile build, or a configuration switch,
/// which also sets a profile-mode target's profile. Sends its output and
/// exactly one closing [`BuildEvent::Finished`] or [`BuildEvent::Cancelled`]
/// to `tx`; cancellation stops whichever step is running.
///
/// Each command line goes out first as a `$ ...` line, preceded by
/// [`HOME_FALLBACK_NOTE`] when a home rebuild goes through `nixos-rebuild`.
pub async fn run_activation(
	config_dir: PathBuf,
	scope: Target,
	activation: Activation,
	escalation: Escalation,
	log: LogFormat,
	tx: mpsc::Sender<BuildEvent>,
	cancel: oneshot::Receiver<()>,
) {
	let config = Config {
		config_dir: Some(config_dir),
		..Config::default()
	};
	run_activation_for(config, scope, activation, escalation, log, tx, cancel).await;
}

pub async fn run_activation_for(
	config: Config,
	scope: Target,
	activation: Activation,
	escalation: Escalation,
	log: LogFormat,
	tx: mpsc::Sender<BuildEvent>,
	mut cancel: oneshot::Receiver<()>,
) {
	if !config.run.retry_delay.is_zero() {
		tokio::select! {
			_ = &mut cancel => {
				let _ = tx.send(BuildEvent::Cancelled).await;
				return;
			}
			() = tokio::time::sleep(config.run.retry_delay) => {}
		}
	}
	let config_dir = config.config_root();
	// The VM build carries the profile inside its own system instead.
	let activation = if builds_vm() && activation == Activation::Packages {
		Activation::Configuration
	} else {
		activation
	};
	let commands = match activation {
		Activation::Packages => {
			if let Err(error) = profile_parent(scope) {
				let _ = tx
					.send(BuildEvent::Finished(Err(format!("{error:#}"))))
					.await;
				return;
			}
			let build = tokio::select! {
				command = profile::command_for(&config, scope) => command,
				_ = &mut cancel => {
					let _ = tx.send(BuildEvent::Cancelled).await;
					return;
				}
			};
			match build {
				Ok(build) => vec![
					profile::lock_command(&config_dir),
					build.escalated(&escalation).with_log(log),
				],
				Err(error) => {
					let _ = tx
						.send(BuildEvent::Finished(Err(format!("{error:#}"))))
						.await;
					return;
				}
			}
		}
		Activation::Configuration => {
			let command = tokio::select! {
				command = resolve_for(&config, scope) => match command {
					Ok(command) => match &config.run.check {
						Some(level) => match check_only(&command, *level) {
							Some(check) => adjusted(check.with_log(log), &config.run),
							None => { let _ = tx.send(BuildEvent::Finished(Err("this rebuild applies no flake configuration to check".into()))).await; return; }
						},
						None => adjusted(command.escalated(&escalation).with_log(log), &config.run),
					},
					Err(error) => { let _ = tx.send(BuildEvent::Finished(Err(error.to_string()))).await; return; }
				},
				_ = &mut cancel => {
					let _ = tx.send(BuildEvent::Cancelled).await;
					return;
				}
			};
			vec![command]
		}
		Activation::Update => {
			let commands = tokio::select! {
				commands = update_commands_for(&config) => match commands {
					Ok(commands) => commands,
					Err(error) => { let _ = tx.send(BuildEvent::Finished(Err(format!("{error:#}")))).await; return; }
				},
				_ = &mut cancel => {
					let _ = tx.send(BuildEvent::Cancelled).await;
					return;
				}
			};
			// Only the NixOS switch reports a structured log. The lock update
			// never needs root, and a Home Manager switch after activation
			// would otherwise reopen the build and download steps; its plain
			// output stays under activation instead.
			commands
				.into_iter()
				.enumerate()
				.map(|(step, command)| match step {
					1 => adjusted(command.escalated(&escalation).with_log(log), &config.run),
					0 => command.escalated(&escalation),
					_ => adjusted(command.escalated(&escalation), &config.run),
				})
				.collect()
		}
	};
	if config.run.collect_garbage
		&& !run_commands(vec![garbage_collection()], &tx, &mut cancel).await
	{
		return;
	}
	warn_low_disk(&tx).await;
	let managed = managed_attrs(&config, &[Target::HomeManager, Target::NixosSystem]);
	let checks = config.preflight_eval
		&& config.run.check.is_none()
		&& !builds_vm()
		&& activation != Activation::Packages;
	let commands = if checks && activation == Activation::Update {
		// The lock update runs first, alone, so the new lock can be checked
		// before anything switches onto it.
		let mut commands = commands.into_iter();
		let lock_update: Vec<RebuildCommand> = commands.next().into_iter().collect();
		let lock_path = config_dir.join("flake.lock");
		let lock_before = std::fs::read(&lock_path).ok();
		if !run_commands(lock_update, &tx, &mut cancel).await {
			return;
		}
		let switches: Vec<RebuildCommand> = commands.collect();
		for switch in &switches {
			match run_check(switch, &managed, &config.run, log, &tx, &mut cancel).await {
				Check::Passed => {}
				result => {
					if matches!(result, Check::Failed(_)) {
						report_broken_after_update(&config, switch, &tx).await;
					}
					let restored = match &lock_before {
						Some(before) => std::fs::write(&lock_path, before),
						None => std::fs::remove_file(&lock_path),
					};
					let note = match restored {
						Ok(()) => UPDATE_RESTORED_NOTE.into(),
						Err(error) => format!("Could not restore {}: {error}", lock_path.display()),
					};
					let _ = tx.send(BuildEvent::Line(note)).await;
					let verdict = match result {
						Check::Failed(error) => BuildEvent::Finished(Err(error)),
						_ => BuildEvent::Cancelled,
					};
					let _ = tx.send(verdict).await;
					return;
				}
			}
		}
		switches
	} else {
		if checks {
			for command in &commands {
				match run_check(command, &managed, &config.run, log, &tx, &mut cancel).await {
					Check::Passed => {}
					Check::Cancelled => {
						let _ = tx.send(BuildEvent::Cancelled).await;
						return;
					}
					Check::Failed(error) => {
						let _ = tx.send(BuildEvent::Finished(Err(error))).await;
						return;
					}
				}
			}
		}
		commands
	};
	if !run_commands(commands, &tx, &mut cancel).await {
		return;
	}
	let status = profile::activation_status(scope);
	if activation == Activation::Packages && status != profile::SetupStatus::Active {
		let _ = tx
			.send(BuildEvent::Line(format!(
				"Package profile updated. Profile setup: {}.",
				status.describe(scope)
			)))
			.await;
	}
	let _ = tx.send(BuildEvent::Finished(Ok(()))).await;
}

/// Resolve a full update using the same configuration selection as other builds.
pub async fn update_commands_for(config: &Config) -> anyhow::Result<Vec<RebuildCommand>> {
	crate::configurations::ensure_detection_mode(config)?;
	let root = config.config_root();
	if builds_vm() || crate::configurations::selected_layout(config)?.is_some() {
		let scope = if config.home_configuration.is_some() {
			Target::HomeManager
		} else {
			Target::NixosSystem
		};
		return Ok(vec![
			profile::update_command(&root),
			resolve_for(config, scope).await?,
		]);
	}
	let standalone = flake_has_home_configuration(&root).await;
	Ok(update_commands(&root, standalone))
}

/// The steps of a full system update: refresh every flake input, switch
/// NixOS, then switch a standalone Home Manager configuration. Without one,
/// Home Manager is a NixOS module and the NixOS switch already applied it.
#[must_use]
pub fn update_commands(config_dir: &Path, standalone_home: bool) -> Vec<RebuildCommand> {
	let mut commands = vec![profile::update_command(config_dir), nixos(config_dir)];
	if standalone_home {
		let (program, args) = home_manager_switch_cmd(config_dir);
		commands.push(RebuildCommand {
			program,
			args,
			envs: Vec::new(),
			via_nixos_fallback: false,
		});
	}
	commands
}

/// `nix build --profile` does not create the directory a user profile lives
/// in; the system's already exists and belongs to root.
fn profile_parent(scope: Target) -> anyhow::Result<()> {
	if scope == Target::HomeManager {
		let path = profile::profile_path(scope)?;
		if let Some(parent) = path.parent() {
			std::fs::create_dir_all(parent)?;
		}
	}
	Ok(())
}

/// Logged when an update's new lock failed its check and the old one was
/// put back.
pub const UPDATE_RESTORED_NOTE: &str =
	"This update would break the configuration, so flake.lock was restored. Nothing was switched.";

/// How long old generations are kept when collecting garbage.
pub const GARBAGE_AGE: &str = "14d";

/// Deletes the user's generations older than [`GARBAGE_AGE`] and every
/// store path nothing refers to. System generations need root and stay.
#[must_use]
pub fn garbage_collection() -> RebuildCommand {
	RebuildCommand {
		program: "nix-collect-garbage".into(),
		args: vec!["--delete-older-than".into(), GARBAGE_AGE.into()],
		envs: Vec::new(),
		via_nixos_fallback: false,
	}
}

/// Home Manager's own name for the extension `-b` sets; its activation
/// moves a file in the way to `<file>.<extension>`.
pub const HOME_MANAGER_BACKUP_ENV: &str = "HOME_MANAGER_BACKUP_EXT";

/// `command` with this rebuild's one-off options applied.
#[must_use]
pub fn adjusted(mut command: RebuildCommand, run: &RunOptions) -> RebuildCommand {
	let Some(target) = config_ref(&command).or_else(|| check_target(&command)) else {
		return command;
	};
	if run.fallback {
		command
			.args
			.extend(["--option", "fallback", "true"].map(String::from));
	}
	if let Some(extension) = &run.backup_extension
		&& target.kind == ConfigKind::Home
	{
		command
			.envs
			.push((HOME_MANAGER_BACKUP_ENV.into(), extension.clone()));
	}
	command
}

/// The configuration a check command built by [`check_only`] or the
/// pre-switch check targets.
fn check_target(command: &RebuildCommand) -> Option<ConfigRef> {
	(command.program.ends_with("nix")
		&& command
			.args
			.first()
			.is_some_and(|arg| arg == "eval" || arg == "build"))
	.then_some(())?;
	let installable = command.args.iter().find(|arg| arg.contains('#'))?;
	let (root, attr) = installable.split_once('#')?;
	let kind = if attr.starts_with("nixosConfigurations.") {
		ConfigKind::Nixos
	} else if attr.starts_with("homeConfigurations.") {
		ConfigKind::Home
	} else {
		return None;
	};
	Some(ConfigRef {
		root: root.into(),
		kind,
		name: String::new(),
	})
}

/// A command that only checks what `switch` would apply, to `level`.
#[must_use]
pub fn check_only(switch: &RebuildCommand, level: CheckLevel) -> Option<RebuildCommand> {
	let target = config_ref(switch)?;
	let depth = match level {
		CheckLevel::Evaluate => CheckDepth::Eval,
		CheckLevel::Build => CheckDepth::Build,
	};
	let (program, args) = preflight::check_args(&target, depth);
	Some(RebuildCommand {
		program,
		args,
		envs: Vec::new(),
		via_nixos_fallback: false,
	})
}

/// The configuration a switch command applies, read from its `--flake`
/// argument. `None` for commands that switch nothing, such as a VM build.
#[must_use]
pub fn config_ref(command: &RebuildCommand) -> Option<ConfigRef> {
	let flake = command
		.args
		.iter()
		.position(|arg| arg == "--flake")
		.and_then(|at| command.args.get(at + 1))?;
	let (root, name) = flake.split_once('#')?;
	let runs = |tool: &str| {
		command.program.ends_with(tool) || command.args.iter().any(|arg| arg.ends_with(tool))
	};
	let kind = if runs("nixos-rebuild") {
		ConfigKind::Nixos
	} else if runs("home-manager") {
		ConfigKind::Home
	} else {
		return None;
	};
	Some(ConfigRef {
		root: root.into(),
		kind,
		name: name.into(),
	})
}

/// How a pre-switch check went.
enum Check {
	Passed,
	/// The check failed; the error is not sent yet.
	Failed(String),
	/// Cancelled; [`BuildEvent::Cancelled`] is already sent.
	Cancelled,
}

/// Dry-runs the build `switch` would do, streaming its output. An
/// evaluation error stops here, before anything is built or activated, and
/// what would be compiled on this machine is reported.
async fn run_check(
	switch: &RebuildCommand,
	managed: &[String],
	run: &RunOptions,
	log: LogFormat,
	tx: &mpsc::Sender<BuildEvent>,
	cancel: &mut oneshot::Receiver<()>,
) -> Check {
	let Some(config) = config_ref(switch) else {
		return Check::Passed;
	};
	let (program, args) = preflight::check_args(&config, CheckDepth::DryRun);
	let check = RebuildCommand {
		program,
		args,
		envs: Vec::new(),
		via_nixos_fallback: false,
	}
	.with_log(log);
	let check = adjusted(check, run);
	let _ = tx
		.send(BuildEvent::Line(format!("$ {}", check.display())))
		.await;
	let (step_tx, mut step_rx) = mpsc::channel(64);
	let (stop_tx, stop_rx) = oneshot::channel();
	let mut stop_tx = Some(stop_tx);
	let task = tokio::spawn(async move {
		if let Err(error) = rebuild(
			&check.program,
			&check.arg_refs(),
			&check.envs,
			step_tx.clone(),
			stop_rx,
		)
		.await
		{
			let _ = step_tx
				.send(BuildEvent::Finished(Err(error.to_string())))
				.await;
		}
	});
	let mut output = String::new();
	let outcome = loop {
		tokio::select! {
			_ = &mut *cancel, if stop_tx.is_some() => {
				if let Some(stop) = stop_tx.take() {
					let _ = stop.send(());
				}
			}
			event = step_rx.recv() => match event {
				Some(BuildEvent::Line(line)) => {
					output.push_str(&line);
					output.push('\n');
					let _ = tx.send(BuildEvent::Line(line)).await;
				}
				Some(BuildEvent::Nix(entry)) => {
					if let NixLog::Message { text, .. } = &entry {
						output.push_str(text);
						output.push('\n');
					}
					let _ = tx.send(BuildEvent::Nix(entry)).await;
				}
				Some(BuildEvent::Finished(Ok(()))) if stop_tx.is_some() => break Check::Passed,
				Some(BuildEvent::Finished(Ok(())) | BuildEvent::Cancelled) => {
					break Check::Cancelled;
				}
				Some(BuildEvent::Finished(Err(error))) => break Check::Failed(error),
				None => break Check::Failed("the configuration check ended without a verdict".into()),
			}
		}
	};
	let _ = task.await;
	if matches!(outcome, Check::Passed) {
		let dry = preflight::parse_dry_run(&output);
		if let Some(note) = local_build_note(&dry, managed) {
			let _ = tx.send(BuildEvent::Line(note)).await;
		}
		if run.backup_extension.is_none() {
			let homes = tokio::select! {
				_ = &mut *cancel => {
					return Check::Cancelled;
				}
				result = tokio::time::timeout(
					std::time::Duration::from_secs(10), preflight::home_file_targets(&config)
				) => result.ok().and_then(Result::ok).unwrap_or_default(),
			};
			for (home, targets) in homes {
				for path in preflight::clobbered(&home, &targets) {
					let _ = tx
						.send(BuildEvent::Line(format!(
							"Warning: Home Manager may need to back up {}",
							path.display()
						)))
						.await;
				}
			}
		}
	}
	outcome
}

/// Names the managed packages a rebuild compiles on this machine, which is
/// slow and where builds fail. Every switch also builds small generated
/// derivations (`etc`, units, the system path); only derivations whose
/// package name is a managed attribute are counted, so those never show.
#[must_use]
pub fn local_build_note(dry: &preflight::DryRun, managed: &[String]) -> Option<String> {
	let packages: Vec<&str> = dry
		.built
		.iter()
		.map(|name| nixbox_nix::failure::pname(name))
		.filter(|pname| {
			managed
				.iter()
				.any(|attr| attr == pname || attr.rsplit('.').next() == Some(pname))
		})
		.collect();
	if packages.is_empty() {
		return None;
	}
	Some(format!(
		"Warning: no binary cache has {}; {} on this machine, which can take a while.",
		packages.join(", "),
		if packages.len() == 1 {
			"it will be built"
		} else {
			"they will be built"
		}
	))
}

/// Every package nixbox manages for either target.
fn managed_attrs(config: &Config, scopes: &[Target]) -> Vec<String> {
	let mut attrs: Vec<String> = scopes
		.iter()
		.filter_map(|scope| crate::engine::load_manifest(config, *scope).ok())
		.flat_map(|manifest| manifest.packages.into_iter())
		.collect();
	attrs.sort();
	attrs.dedup();
	attrs
}

/// Warns before a rebuild when the store is nearly full.
async fn warn_low_disk(tx: &mpsc::Sender<BuildEvent>) {
	if let Some(free) = preflight::free_bytes(Path::new(preflight::STORE))
		&& free < preflight::LOW_DISK_BYTES
	{
		#[allow(clippy::cast_precision_loss)]
		let gib = free as f64 / (1024.0 * 1024.0 * 1024.0);
		let _ = tx
			.send(BuildEvent::Line(format!(
				"Warning: only {gib:.1} GiB free in {}. Collecting garbage first may avoid running out of space.",
				preflight::STORE
			)))
			.await;
	}
}

/// After an update's lock failed its check, lists every managed package of
/// the switch's target that the new nixpkgs refuses or dropped, not only
/// the first one evaluation stopped at.
async fn report_broken_after_update(
	config: &Config,
	switch: &RebuildCommand,
	tx: &mpsc::Sender<BuildEvent>,
) {
	let Some(target) = config_ref(switch) else {
		return;
	};
	let scope = match target.kind {
		ConfigKind::Nixos => Target::NixosSystem,
		ConfigKind::Home => Target::HomeManager,
	};
	let attrs = managed_attrs(config, &[scope]);
	let Ok(reports) = preflight::package_report(&target, &attrs).await else {
		return;
	};
	for line in broken_lines(&reports) {
		let _ = tx.send(BuildEvent::Line(line)).await;
	}
}

/// One line per package the reports say will not evaluate, and why.
#[must_use]
pub fn broken_lines(reports: &[preflight::PackageReport]) -> Vec<String> {
	reports
		.iter()
		.filter(|report| !report.is_clean())
		.map(|report| format!("After this update, {} {}.", report.attr, why(report)))
		.collect()
}

/// Why a package report is not clean, as a phrase.
#[must_use]
pub fn why(report: &preflight::PackageReport) -> &'static str {
	if !report.exists {
		"no longer exists"
	} else if report.throws {
		"was removed or renamed"
	} else if report.unfree {
		"is unfree and not allowed"
	} else if report.insecure {
		"is marked insecure"
	} else if report.broken {
		"is marked broken"
	} else if !report.available {
		"does not support this platform"
	} else {
		"does not evaluate"
	}
}

async fn run_commands(
	commands: Vec<RebuildCommand>,
	tx: &mpsc::Sender<BuildEvent>,
	cancel: &mut oneshot::Receiver<()>,
) -> bool {
	for command in commands {
		if cancel.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
			let _ = tx.send(BuildEvent::Cancelled).await;
			return false;
		}
		if command.via_nixos_fallback {
			let _ = tx.send(BuildEvent::Line(HOME_FALLBACK_NOTE.into())).await;
		}
		let _ = tx
			.send(BuildEvent::Line(format!("$ {}", command.display())))
			.await;
		let (step_tx, mut step_rx) = mpsc::channel(64);
		let (stop_tx, stop_rx) = oneshot::channel();
		let mut stop_tx = Some(stop_tx);
		let task = tokio::spawn(async move {
			if let Err(error) = rebuild(
				&command.program,
				&command.arg_refs(),
				&command.envs,
				step_tx.clone(),
				stop_rx,
			)
			.await
			{
				let _ = step_tx
					.send(BuildEvent::Finished(Err(error.to_string())))
					.await;
			}
		});
		let succeeded = loop {
			tokio::select! {
				_ = &mut *cancel, if stop_tx.is_some() => {
					if let Some(stop) = stop_tx.take() {
						let _ = stop.send(());
					}
				}
				event = step_rx.recv() => match event {
					Some(event @ (BuildEvent::Line(_) | BuildEvent::Nix(_))) => { let _ = tx.send(event).await; }
					Some(BuildEvent::Finished(Ok(()))) if stop_tx.is_some() => break true,
					Some(BuildEvent::Finished(Ok(())) | BuildEvent::Cancelled) => {
						let _ = tx.send(BuildEvent::Cancelled).await;
						break false;
					}
					Some(BuildEvent::Finished(Err(error))) => {
						let _ = tx.send(BuildEvent::Finished(Err(error))).await;
						break false;
					}
					None => {
						let _ = tx.send(BuildEvent::Finished(Err("activation ended without a verdict".into()))).await;
						break false;
					}
				}
			}
		};
		let _ = task.await;
		if !succeeded {
			return false;
		}
	}
	true
}

#[cfg(test)]
mod tests {
	use super::{
		Escalation, LogFormat, RebuildCommand, nixos, run_commands, update_commands, vm_build,
	};
	use nixbox_nix::BuildEvent;
	use std::path::{Path, PathBuf};
	use tokio::sync::{mpsc, oneshot};

	fn shell(script: &str) -> RebuildCommand {
		RebuildCommand {
			program: "sh".into(),
			args: vec!["-c".into(), script.into()],
			envs: vec![],
			via_nixos_fallback: false,
		}
	}

	#[tokio::test]
	async fn steps_do_not_emit_intermediate_success_or_run_after_failure() {
		let (tx, mut rx) = mpsc::channel(64);
		let (_cancel, mut stop) = oneshot::channel();
		assert!(
			run_commands(
				vec![shell("echo package"), shell("echo configuration")],
				&tx,
				&mut stop
			)
			.await
		);
		let mut lines = Vec::new();
		while let Ok(event) = rx.try_recv() {
			let BuildEvent::Line(line) = event else {
				panic!("an intermediate step emitted a final verdict");
			};
			lines.push(line);
		}
		assert!(lines.iter().any(|line| line == "package"));
		assert!(lines.iter().any(|line| line == "configuration"));

		let (_cancel, mut stop) = oneshot::channel();
		assert!(
			!run_commands(
				vec![shell("exit 1"), shell("echo must-not-run")],
				&tx,
				&mut stop
			)
			.await
		);
		let mut failed = 0;
		while let Ok(event) = rx.try_recv() {
			match event {
				BuildEvent::Finished(Err(_)) => failed += 1,
				BuildEvent::Line(line) => assert!(!line.contains("must-not-run")),
				_ => panic!("unexpected verdict"),
			}
		}
		assert_eq!(failed, 1);
	}

	#[tokio::test]
	async fn cancellation_stops_the_step_and_prevents_configuration_activation() {
		let (tx, mut rx) = mpsc::channel(64);
		let (cancel, mut stop) = oneshot::channel();
		let job = tokio::spawn(async move {
			run_commands(
				vec![
					shell("echo ready; exec sleep 30"),
					shell("echo must-not-run"),
				],
				&tx,
				&mut stop,
			)
			.await
		});
		loop {
			if matches!(rx.recv().await, Some(BuildEvent::Line(line)) if line == "ready") {
				break;
			}
		}
		cancel.send(()).unwrap();
		assert!(!job.await.unwrap());
		assert!(matches!(rx.recv().await, Some(BuildEvent::Cancelled)));
		assert!(rx.recv().await.is_none());
	}

	#[test]
	fn nixos_command_targets_the_config_dir() {
		let cmd = nixos(Path::new("/tmp/nixos"));

		assert!(!cmd.via_nixos_fallback);
		assert!(cmd.display().contains("/tmp/nixos"));
		assert_eq!(cmd.arg_refs().len(), cmd.args.len());
	}

	#[test]
	fn vm_build_targets_the_configuration_without_sudo() {
		let cmd = vm_build(Path::new("/tmp/vm config"), Path::new("/tmp/vm result"));
		assert_eq!(cmd.program, "nix");
		assert_eq!(
			cmd.args,
			[
				"build",
				"--print-build-logs",
				"--out-link",
				"/tmp/vm result",
				"/tmp/vm config#nixosConfigurations.nixos.config.system.build.vm",
			]
		);
		assert!(!cmd.via_nixos_fallback);
		assert_eq!(
			cmd.clone()
				.escalated(&Escalation::Askpass(PathBuf::from("/bin/helper"))),
			cmd
		);
	}

	#[tokio::test]
	async fn vm_environment_routes_both_scopes_to_a_build() {
		// Nextest runs each test in its own process.
		unsafe { std::env::set_var(super::VM_BUILD_ENV, "/tmp/vm-result") };
		let expected = vm_build(Path::new("/tmp/nixos"), Path::new("/tmp/vm-result"));
		for scope in [
			nixbox_config::Target::NixosSystem,
			nixbox_config::Target::HomeManager,
		] {
			let cmd = super::resolve(Path::new("/tmp/nixos"), scope).await;
			assert_eq!(cmd, expected);
		}
	}

	#[test]
	fn only_a_structured_log_adds_flags() {
		let cmd = nixos(Path::new("/tmp/nixos"));

		assert_eq!(cmd.clone().with_log(LogFormat::Plain), cmd);
		assert!(
			cmd.with_log(LogFormat::Structured)
				.display()
				.ends_with("#nixos --log-format internal-json -v")
		);
	}

	#[test]
	fn an_update_refreshes_the_lock_before_switching_each_configuration() {
		let dir = Path::new("/tmp/nixos");
		let module = update_commands(dir, false);
		assert_eq!(module.len(), 2);
		assert_eq!(module[0].display(), "nix flake update --flake /tmp/nixos");
		assert_eq!(module[1], nixos(dir));

		let standalone = update_commands(dir, true);
		assert_eq!(standalone.len(), 3);
		assert!(standalone[2].display().contains("switch"));
		assert!(standalone[2].display().contains("/tmp/nixos#"));
	}

	#[test]
	fn display_handles_an_argless_command() {
		let cmd = RebuildCommand {
			program: "true".into(),
			args: Vec::new(),
			envs: Vec::new(),
			via_nixos_fallback: false,
		};

		assert_eq!(cmd.display(), "true");
	}

	#[test]
	fn askpass_escalation_makes_sudo_ask_through_the_helper() {
		let helper = PathBuf::from("/run/current-system/sw/bin/nixbox");
		let cmd = nixos(Path::new("/tmp/nixos")).escalated(&Escalation::Askpass(helper));

		assert_eq!(cmd.program, "sudo");
		assert_eq!(cmd.args[0], "-A");
		assert_eq!(cmd.args[1], "nixos-rebuild");
		assert_eq!(
			cmd.envs[..2],
			[
				(
					"SUDO_ASKPASS".to_string(),
					"/run/current-system/sw/bin/nixbox".to_string()
				),
				(super::ASKPASS_ENV.to_string(), "1".to_string()),
			]
		);
	}

	#[test]
	fn escalation_leaves_commands_without_sudo_alone() {
		let cmd = RebuildCommand {
			program: "home-manager".into(),
			args: vec!["switch".into()],
			envs: Vec::new(),
			via_nixos_fallback: false,
		};

		let escalated = cmd
			.clone()
			.escalated(&Escalation::Askpass(PathBuf::from("/bin/helper")));

		assert_eq!(escalated, cmd);
		assert_eq!(
			nixos(Path::new("/tmp"))
				.escalated(&Escalation::Terminal)
				.args[0],
			"nixos-rebuild"
		);
	}

	#[test]
	fn switches_name_the_configuration_they_apply() {
		use nixbox_nix::preflight::ConfigKind;

		let nixos = super::config_ref(&nixos(Path::new("/c"))).expect("nixos switch");
		assert_eq!(
			(nixos.root, nixos.kind, nixos.name.as_str()),
			(PathBuf::from("/c"), ConfigKind::Nixos, "nixos")
		);
		let home = RebuildCommand {
			program: "nix".into(),
			args: [
				"run",
				"nixpkgs#home-manager",
				"--",
				"switch",
				"--flake",
				"/c#me",
			]
			.map(String::from)
			.to_vec(),
			envs: vec![],
			via_nixos_fallback: false,
		};
		let home = super::config_ref(&home).expect("home switch");
		assert_eq!((home.kind, home.name.as_str()), (ConfigKind::Home, "me"));
		assert!(super::config_ref(&vm_build(Path::new("/c"), Path::new("/o"))).is_none());
	}

	#[test]
	fn only_managed_packages_count_as_local_builds() {
		let dry = nixbox_nix::preflight::DryRun {
			built: vec![
				"etc".into(),
				"unit-foo.service".into(),
				"zed-editor-0.200.1".into(),
				"python3.13-requests-2.32.3".into(),
			],
			fetched: 4,
		};
		let managed = ["zed-editor".to_string(), "ripgrep".to_string()];
		assert_eq!(
			super::local_build_note(&dry, &managed).as_deref(),
			Some(
				"Warning: no binary cache has zed-editor; it will be built on this machine, which can take a while."
			)
		);
		assert_eq!(super::local_build_note(&dry, &["ripgrep".into()]), None);
	}

	#[test]
	fn broken_packages_say_why() {
		use nixbox_nix::preflight::PackageReport;

		let clean = PackageReport {
			attr: "hello".into(),
			exists: true,
			evaluates: true,
			available: true,
			..PackageReport::default()
		};
		let removed = PackageReport {
			attr: "python27".into(),
			exists: true,
			throws: true,
			available: true,
			..PackageReport::default()
		};
		let unfree = PackageReport {
			attr: "discord".into(),
			exists: true,
			unfree: true,
			available: true,
			..PackageReport::default()
		};
		assert_eq!(
			super::broken_lines(&[clean, removed, unfree]),
			[
				"After this update, python27 was removed or renamed.",
				"After this update, discord is unfree and not allowed."
			]
		);
	}
}
