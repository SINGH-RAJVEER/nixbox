//! The fixture follows ~/.config/nixos-dendritic's host/desktop split.

use nixbox_config::Target;
use nixbox_nix::{FlakeOutput, ManagedFile, Manifest, PackageMode, dendritic::Layout};

use crate::{Engine, ImportState, Op, SilentReporter};

fn fixture(dir: &crate::tests::TempConfigDir) {
	let root = dir.config().config_root();
	std::fs::create_dir(root.join("modules")).unwrap();
	for (path, source) in [
		(
			"flake.nix",
			include_str!("../../nixbox-nix/tests/fixtures/dendritic/flake.nix"),
		),
		(
			"modules/host.nix",
			include_str!("../../nixbox-nix/tests/fixtures/dendritic/modules/host.nix"),
		),
		(
			"modules/desktop.nix",
			include_str!("../../nixbox-nix/tests/fixtures/dendritic/modules/desktop.nix"),
		),
	] {
		std::fs::write(root.join(path), source).unwrap();
	}
}

#[tokio::test]
async fn full_updates_use_the_selected_host_and_standalone_output() {
	let dir = crate::tests::temp_dir("dendritic-update-selection");
	multiple_targets(&dir);
	let mut config = dir.config();
	config.nixos_host = Some("server".into());
	let config = Engine::resolve_config(config).unwrap();
	let commands = crate::rebuild::update_commands_for(&config).await.unwrap();
	assert_eq!(commands.len(), 2);
	assert_eq!(
		commands[0],
		crate::profile::update_command(&config.config_root())
	);
	assert_eq!(
		commands[1],
		crate::rebuild::resolve_for(&config, Target::NixosSystem)
			.await
			.unwrap()
	);
	std::fs::write(
		config.config_root().join("modules/standalone.nix"),
		r#"
{ config, inputs, ... }: {
	flake.homeConfigurations."alice@work" = inputs.home-manager.lib.homeManagerConfiguration {
		modules = [ config.flake.modules.homeManager.work ];
	};
	flake.modules.homeManager.work = { home.username = "alice"; };
}
"#,
	)
	.unwrap();
	let mut home = dir.config();
	home.home_configuration = Some("alice@work".into());
	let home = Engine::resolve_config(home).unwrap();
	let commands = crate::rebuild::update_commands_for(&home).await.unwrap();
	assert_eq!(commands.len(), 2);
	assert_eq!(
		commands[1],
		crate::rebuild::resolve_for(&home, Target::HomeManager)
			.await
			.unwrap()
	);
	assert_ne!(commands[1].program, "sudo");
	if crate::rebuild::builds_vm() {
		assert!(commands.iter().all(|command| command.program == "nix"));
		assert!(
			commands
				.iter()
				.all(|command| !command.args.iter().any(|arg| arg == "switch"))
		);
		assert!(
			commands[1]
				.args
				.iter()
				.any(|arg| arg.ends_with("activationPackage"))
		);
	}
}

#[tokio::test]
async fn detection_mode_switches_placement_and_blocks_disabled_dendritic_writes() {
	let dir = crate::tests::temp_dir("dendritic-detection-mode");
	fixture(&dir);
	let engine = Engine::with_config(dir.config()).unwrap();
	let native = engine.config.managed_file_for(Target::NixosSystem);
	let root = engine.config.config_root();
	let before = crate::vcs::operation_files(&engine.config);
	let original_identity = engine.config.identity();
	let (mut session, _events) = crate::Session::new(engine);
	session.set_dendritic_detection(false).unwrap();
	assert!(
		!nixbox_config::Config::load_or_default()
			.unwrap()
			.dendritic_detection
	);
	assert!(session.engine.config.native_modules_dir.is_none());
	assert_eq!(
		session.engine.config.managed_file_for(Target::NixosSystem),
		root.join("configuration.nix")
	);
	assert!(
		crate::configurations::choices(&session.engine.config)
			.unwrap()
			.is_empty()
	);
	assert_ne!(original_identity, session.engine.config.identity());
	let op = Op::Install {
		hit: crate::tests::hit("hello"),
		scope: Target::NixosSystem,
	};
	assert!(
		session
			.engine
			.apply(&op, &mut SilentReporter)
			.unwrap_err()
			.to_string()
			.contains("enable dendritic detection")
	);
	assert!(session.engine.write_manifest(Target::NixosSystem).is_err());
	assert!(
		crate::rebuild::resolve_for(&session.engine.config, Target::NixosSystem)
			.await
			.is_err()
	);
	assert!(
		crate::profile::command_for(&session.engine.config, Target::NixosSystem)
			.await
			.is_err()
	);
	assert!(!root.join("nixbox-system-packages.nix").exists());
	session.set_dendritic_detection(true).unwrap();
	assert_eq!(
		session.engine.config.managed_file_for(Target::NixosSystem),
		native
	);
	assert_eq!(crate::vcs::operation_files(&session.engine.config), before);
	assert!(
		nixbox_config::Config::load_or_default()
			.unwrap()
			.dendritic_detection
	);
	session.queue.push_back(op);
	assert!(session.set_dendritic_detection(false).is_err());
	assert!(session.engine.config.dendritic_detection);
	session.queue.clear();
	crate::PersistedState {
		pending_queue: vec![Op::Install {
			hit: crate::tests::hit("hello"),
			scope: Target::NixosSystem,
		}],
		..Default::default()
	}
	.save()
	.unwrap();
	assert!(session.set_dendritic_detection(false).is_err());
	assert!(session.engine.config.dendritic_detection);
}

#[test]
fn detection_disabled_keeps_conventional_imports_and_ignores_ambiguous_choices() {
	let dir = crate::tests::temp_dir("dendritic-detection-conventional");
	let root = dir.config().config_root();
	std::fs::write(
		root.join("configuration.nix"),
		"{ pkgs, ... }: { imports = []; }",
	)
	.unwrap();
	let mut config = dir.config();
	config.dendritic_detection = false;
	let mut engine = Engine::with_config(config).unwrap();
	engine
		.apply(
			&Op::Install {
				hit: crate::tests::hit("hello"),
				scope: Target::NixosSystem,
			},
			&mut SilentReporter,
		)
		.unwrap();
	assert_eq!(
		std::fs::read_to_string(root.join("configuration.nix")).unwrap(),
		"{ pkgs, ... }: { imports = [];\n  environment.systemPackages = [\n    pkgs.hello\n  ];\n}"
	);
	assert!(!root.join("nixbox-system-packages.nix").exists());
	multiple_targets(&dir);
	assert!(Engine::with_config(engine.config.clone()).is_ok());
	assert!(
		crate::configurations::choices(&engine.config)
			.unwrap()
			.is_empty()
	);
	engine.config.dendritic_detection = true;
	assert!(engine.ensure_identity().is_err());
}

#[tokio::test]
async fn standalone_home_outputs_use_their_own_class_and_activation() {
	let dir = crate::tests::temp_dir("dendritic-standalone");
	fixture(&dir);
	std::fs::write(
		dir.config().config_root().join("modules/standalone.nix"),
		r#"
{ config, inputs, ... }: {
	flake.homeConfigurations."alice@work" = inputs.home-manager.lib.homeManagerConfiguration {
		modules = [ config.flake.modules.homeManager.work ];
	};
	flake.modules.homeManager.work = { home.username = "alice"; };
}
"#,
	)
	.unwrap();
	let mut config = dir.config();
	config.home_configuration = Some("alice@work".into());
	let mut engine = Engine::with_config(config).unwrap();
	assert_eq!(engine.config.home_user.as_deref(), Some("alice"));
	assert_eq!(engine.config.target, Target::HomeManager);
	engine
		.apply(
			&Op::Install {
				hit: crate::tests::hit("hello"),
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();
	let source = engine.config.config_root().join("modules/standalone.nix");
	assert_eq!(engine.integration_file_for(Target::HomeManager), source);
	assert!(
		!engine
			.config
			.legacy_managed_file_for(Target::HomeManager)
			.exists()
	);
	assert_eq!(
		engine.import_state(Target::HomeManager),
		ImportState::Imported
	);
	let source = std::fs::read_to_string(source).unwrap();
	assert!(source.contains("pkgs.hello"));
	assert!(!source.contains("flake.modules.nixos"));
	assert!(engine.write_manifest(Target::NixosSystem).is_err());
	assert!(
		Engine::with_config(engine.config.clone())
			.unwrap()
			.home_manifest
			.packages
			.contains("hello")
	);
	let command = crate::rebuild::resolve_for(&engine.config, Target::HomeManager)
		.await
		.unwrap();
	assert!(command.args.iter().any(|arg| arg.contains("alice@work")));
	assert!(
		crate::profile::command_for(&engine.config, Target::HomeManager)
			.await
			.is_err()
	);
}

fn multiple_targets(dir: &crate::tests::TempConfigDir) {
	fixture(dir);
	let path = dir.config().config_root().join("modules/host.nix");
	let source = std::fs::read_to_string(&path).unwrap();
	let source = source.replace(
		"nixosConfigurations.nixos",
		"nixosConfigurations.workstation",
	);
	std::fs::write(path, source).unwrap();
	std::fs::write(
		dir.config().config_root().join("modules/server.nix"),
		r#"
{ config, inputs, ... }: {
	flake.nixosConfigurations.server = inputs.nixpkgs.lib.nixosSystem {
		modules = [ config.flake.modules.nixos.server ];
	};
	flake.modules.nixos.server = {
		home-manager.users.alice = { home.username = "alice"; };
		home-manager.users.bob = { home.username = "bob"; };
	};
}


"#,
	)
	.unwrap();
}

#[test]
fn aliases_inline_root_definitions_and_extra_imports_are_discovered() {
	let dir = crate::tests::temp_dir("dendritic-discovery-shapes");
	fixture(&dir);
	let root = dir.config().config_root();
	let source = std::fs::read_to_string(root.join("flake.nix")).unwrap();
	let source = source
		.replace(
			"inputs: inputs.flake-parts.lib.mkFlake",
			"inputs: let mk = inputs.flake-parts.lib.mkFlake; in mk",
		)
		.replace(
			"(inputs.import-tree ./modules)",
			"{ imports = [ (inputs.import-tree ./modules) ./extra.nix ]; flake.modules.nixos.extra = {}; }",
		);
	std::fs::write(root.join("flake.nix"), &source).unwrap();
	std::fs::write(
		root.join("extra.nix"),
		"{ ... }: { flake.modules.nixos.other = {}; }",
	)
	.unwrap();
	let path = root.join("modules/host.nix");
	let host = std::fs::read_to_string(&path)
		.unwrap()
		.replace("inputs.nixpkgs.lib.nixosSystem", "mk")
		.replace(
			"{ config, inputs, ... }:",
			"{ config, inputs, ... }: let mk = inputs.nixpkgs.lib.nixosSystem; in",
		)
		.replace(
			"modules = [ config.flake.modules.nixos.nixos ];",
			"modules = [ config.flake.modules.nixos.nixos { networking.hostName = \"work\"; } ];",
		);
	std::fs::write(path, host).unwrap();
	let discovery = Layout::inspect(&root).unwrap().unwrap();
	assert!(
		discovery
			.sources
			.iter()
			.any(|file| file.modules.contains(&"nixos.extra".into()))
	);
	assert!(
		discovery
			.sources
			.iter()
			.any(|file| file.path.ends_with("extra.nix"))
	);
	let engine = Engine::with_config(dir.config()).unwrap();
	engine.write_manifest(Target::NixosSystem).unwrap();
	assert_eq!(
		std::fs::read_to_string(root.join("flake.nix")).unwrap(),
		source
	);
}

#[tokio::test]
async fn selected_hosts_and_users_have_independent_native_files_and_rebuilds() {
	let dir = crate::tests::temp_dir("dendritic-targets");
	multiple_targets(&dir);
	let root = dir.config().config_root();
	let original = std::fs::read(root.join("flake.nix")).unwrap();
	assert!(Engine::with_config(dir.config()).is_err());
	let mut config = dir.config();
	config.nixos_host = Some("workstation".into());
	let mut workstation = Engine::with_config(config.clone()).unwrap();
	workstation
		.apply(
			&Op::Install {
				hit: crate::tests::hit("hello"),
				scope: Target::NixosSystem,
			},
			&mut SilentReporter,
		)
		.unwrap();
	let first = workstation.integration_file_for(Target::NixosSystem);
	let bytes = std::fs::read(&first).unwrap();
	assert_eq!(first, root.join("modules/host.nix"));
	config.nixos_host = Some("server".into());
	config.home_user = None;
	let mut server = Engine::with_config(config.clone()).unwrap();
	assert!(server.nixos_manifest.packages.is_empty());
	assert!(
		server
			.apply(
				&Op::Install {
					hit: crate::tests::hit("cowsay"),
					scope: Target::HomeManager
				},
				&mut SilentReporter
			)
			.is_err()
	);
	assert!(!server.config.managed_file_for(Target::HomeManager).exists());
	for user in ["alice", "bob"] {
		config.home_user = Some(user.into());
		let mut engine = Engine::with_config(config.clone()).unwrap();
		assert!(engine.home_manifest.packages.is_empty());
		engine
			.apply(
				&Op::Install {
					hit: crate::tests::hit(user),
					scope: Target::HomeManager,
				},
				&mut SilentReporter,
			)
			.unwrap();
		assert_eq!(
			engine.integration_file_for(Target::HomeManager),
			root.join("modules/server.nix")
		);
		let command = crate::rebuild::resolve_for(&engine.config, Target::HomeManager)
			.await
			.unwrap();
		assert!(command.args.iter().any(|arg| arg.contains("#server")));
		assert!(!command.args.iter().any(|arg| arg.contains("#workstation")));
	}
	assert_eq!(std::fs::read(first).unwrap(), bytes);
	assert_eq!(std::fs::read(root.join("flake.nix")).unwrap(), original);
	assert!(
		Engine::with_config(workstation.config.clone())
			.unwrap()
			.nixos_manifest
			.packages
			.contains("hello")
	);
	workstation.config.nixos_host = Some("server".into());
	assert!(workstation.write_manifest(Target::NixosSystem).is_err());
}

#[test]
fn recovery_is_bound_to_the_configuration_host_and_user() {
	let dir = crate::tests::temp_dir("dendritic-recovery");
	multiple_targets(&dir);
	let mut config = dir.config();
	config.nixos_host = Some("server".into());
	config.home_user = Some("alice".into());
	let config = Engine::resolve_config(config).unwrap();
	let saved = crate::PersistedState {
		context: Some(config.identity()),
		pending_queue: vec![Op::Install {
			hit: crate::tests::hit("hello"),
			scope: Target::HomeManager,
		}],
		..Default::default()
	};
	assert!(saved.ensure_context(&config).is_ok());
	let mut other = config.clone();
	other.home_user = Some("bob".into());
	assert!(saved.ensure_context(&other).is_err());
	saved.save().unwrap();
	let state_path = crate::state_path().unwrap();
	let original = std::fs::read(&state_path).unwrap();
	let (mut session, _events) = crate::Session::new(Engine::with_config(other).unwrap());
	assert!(matches!(
		session.enqueue(Op::Install {
			hit: crate::tests::hit("cowsay"),
			scope: Target::HomeManager
		}),
		crate::Enqueued::NotWritten
	));
	session.persist();
	assert!(matches!(session.restore(), crate::Restored::Nothing));
	assert!(session.queue.is_empty());
	assert!(!session.is_building());
	assert!(
		session
			.last_error
			.as_deref()
			.unwrap()
			.contains("another configuration")
	);
	assert_eq!(std::fs::read(state_path).unwrap(), original);
	other = config.clone();
	other.nixos_host = Some("workstation".into());
	assert!(saved.ensure_context(&other).is_err());
	let mut another_root = saved.clone();
	another_root.context.as_mut().unwrap().root = config.config_root().join("another");
	assert!(another_root.ensure_context(&config).is_err());
	let legacy = crate::PersistedState {
		context: None,
		..saved
	};
	assert!(legacy.ensure_context(&config).is_err());
}

#[test]
fn existing_root_flake_parts_fold_into_the_classed_modules() {
	let dir = crate::tests::temp_dir("dendritic-root-compatibility");
	fixture(&dir);
	let root = dir.config().config_root();
	for (scope, name) in [
		(Target::NixosSystem, "nixbox-system-packages.nix"),
		(Target::HomeManager, "nixbox-home-packages.nix"),
	] {
		let file = ManagedFile::new(root.join(name));
		let mut manifest = Manifest::default();
		manifest.add("hello");
		match scope {
			Target::NixosSystem => file.write_nixos(&manifest).unwrap(),
			Target::HomeManager => file.write_home_manager(&manifest).unwrap(),
		}
	}
	let layout = Layout::discover(&root).unwrap().unwrap();
	let changes = layout.plan_managed_migration(true).unwrap();
	assert!(changes.iter().all(|change| change.before.is_some()));
	assert!(changes.iter().any(
		|change| change.path == root.join("nixbox-home-packages.nix") && change.after.is_none()
	));
	nixbox_nix::dendritic::FileChange::apply_all(&changes).unwrap();
	let reloaded = Engine::with_config(dir.config()).unwrap();
	for scope in [Target::NixosSystem, Target::HomeManager] {
		assert!(!reloaded.config.legacy_managed_file_for(scope).exists());
		assert_eq!(reloaded.import_state(scope), ImportState::Imported);
		assert!(reloaded.manifest_for(scope).packages.contains("hello"));
	}
}

#[test]
fn dendritic_packages_profiles_and_flake_modules_round_trip_without_global_arguments() {
	let dir = crate::tests::temp_dir("dendritic-roundtrip");
	fixture(&dir);
	let config = dir.config();
	let root = config.config_root();
	let mut engine = Engine::with_config(config.clone()).unwrap();
	let config = engine.config.clone();
	for scope in [Target::NixosSystem, Target::HomeManager] {
		assert!(engine.has_main_file(scope));
		assert_eq!(engine.import_state(scope), ImportState::Imported);
		engine
			.apply(
				&Op::Install {
					hit: crate::tests::hit("hello"),
					scope,
				},
				&mut SilentReporter,
			)
			.unwrap();
		assert_eq!(engine.import_state(scope), ImportState::Imported);
		engine
			.apply(
				&Op::SetupProfile {
					scope,
					home_inside_nixos: scope == Target::HomeManager,
				},
				&mut SilentReporter,
			)
			.unwrap();
		assert_eq!(engine.manifest_for(scope).mode, PackageMode::Profile);
		engine
			.apply(
				&Op::InstallFlake {
					repo: "owner/tools".into(),
					module: if scope == Target::NixosSystem {
						"nixosModules.default"
					} else {
						"homeModules.default"
					}
					.into(),
					scope,
				},
				&mut SilentReporter,
			)
			.unwrap();
		let file = engine.integration_file_for(scope);
		let source = std::fs::read_to_string(&file).unwrap();
		assert!(source.contains("inputs.tools."));
		assert!(source.contains("/* nixbox:profile */"));
		assert!(!source.contains("lib, inputs, pkgs"));
		engine.write_manifest(scope).unwrap();
		assert_eq!(std::fs::read_to_string(file).unwrap(), source);
	}
	assert!(!root.join("modules/nixbox").exists());
	assert!(
		std::fs::read_to_string(root.join("modules/host.nix"))
			.unwrap()
			.contains("/* nixbox:home-integration */")
	);
	let flake = std::fs::read_to_string(config.flake_file()).unwrap();
	assert!(!flake.contains("specialArgs"));
	assert!(!flake.contains("extraSpecialArgs"));
	assert_eq!(flake.matches("./nixbox-system-packages.nix").count(), 0);
	assert_eq!(flake.matches("./nixbox-home-packages.nix").count(), 0);
	assert!(Layout::discover(&root).unwrap().is_some());
	let reloaded = Engine::with_config(config.clone()).unwrap();
	assert_eq!(
		reloaded.home_manifest.packages,
		engine.home_manifest.packages
	);
	assert_eq!(
		reloaded.nixos_manifest.packages,
		engine.nixos_manifest.packages
	);
	assert_eq!(reloaded.home_manifest.mode, engine.home_manifest.mode);
	assert!(
		reloaded
			.managed_flakes(Target::HomeManager)
			.unwrap()
			.iter()
			.any(|(_, output)| matches!(output, FlakeOutput::Module(_)))
	);
	for (scope, module) in [
		(Target::HomeManager, "homeModules.default"),
		(Target::NixosSystem, "nixosModules.default"),
	] {
		engine
			.apply(
				&Op::UninstallFlakeOutput {
					input: "tools".into(),
					output: FlakeOutput::Module(module.into()),
					scope,
				},
				&mut SilentReporter,
			)
			.unwrap();
		assert!(engine.manifest_for(scope).packages.contains("hello"));
		assert_eq!(engine.import_state(scope), ImportState::Imported);
		if scope == Target::HomeManager {
			assert!(
				std::fs::read_to_string(config.flake_file())
					.unwrap()
					.contains("tools")
			);
		}
	}
	assert!(
		!std::fs::read_to_string(config.flake_file())
			.unwrap()
			.contains("tools")
	);
}

#[test]
fn dendritic_overrides_are_native_modules_that_read_back() {
	use nixbox_nix::overrides::{Overrides, OverridesFile};
	use nixbox_nix::preflight::LockedNixpkgs;

	let dir = crate::tests::temp_dir("dendritic-overrides");
	fixture(&dir);
	let engine = Engine::with_config(dir.config()).unwrap();
	let config = engine.config.clone();
	let native = config.native_modules_dir.clone().unwrap().join("nixbox");
	let overrides = Overrides {
		priorities: ["fd".to_string()].into(),
		pins: [(
			"zed-editor".to_string(),
			LockedNixpkgs {
				owner: "NixOS".into(),
				repo: "nixpkgs".into(),
				rev: "ef34".into(),
				nar_hash: "sha256-x=".into(),
			},
		)]
		.into(),
	};
	for scope in [Target::NixosSystem, Target::HomeManager] {
		let file = OverridesFile::new(config.overrides_file_for(scope));
		assert!(
			file.path().starts_with(&native),
			"{}",
			file.path().display()
		);
		file.write(&overrides, scope == Target::HomeManager, &config.nix_format)
			.unwrap();
		let source = std::fs::read_to_string(file.path()).unwrap();
		assert!(source.contains("flake.modules."), "{source}");
		assert!(source.contains("nixboxOverrides-h"), "{source}");
		assert_eq!(file.load().unwrap(), overrides);
	}
	let reloaded = Engine::with_config(config).unwrap();
	for scope in [Target::NixosSystem, Target::HomeManager] {
		assert!(reloaded.is_tracked("zed-editor", scope));
	}
}

#[test]
fn dendritic_ambiguous_hosts_and_failed_installs_preserve_inputs_and_manifests() {
	let dir = crate::tests::temp_dir("dendritic-failure");
	fixture(&dir);
	let config = dir.config();
	let mut engine = Engine::with_config(config.clone()).unwrap();
	let config = engine.config.clone();
	let original = std::fs::read(config.flake_file()).unwrap();
	std::fs::create_dir_all(
		config
			.managed_file_for(Target::HomeManager)
			.parent()
			.unwrap(),
	)
	.unwrap();
	// A conventional managed file cannot be overwritten as a different module class.
	std::fs::write(
		config.managed_file_for(Target::HomeManager),
		"{ ... }: {}\n",
	)
	.unwrap();
	let result = engine.apply(
		&Op::InstallFlakePackage {
			repo: "owner/tools".into(),
			package: "default".into(),
			scope: Target::HomeManager,
		},
		&mut SilentReporter,
	);
	assert!(result.is_err());
	assert_eq!(std::fs::read(config.flake_file()).unwrap(), original);
	assert_eq!(engine.home_manifest.packages, ["git".to_owned()].into());
	assert_eq!(
		std::fs::read_to_string(config.managed_file_for(Target::HomeManager)).unwrap(),
		"{ ... }: {}\n"
	);
	std::fs::write(
		config.config_root().join("modules/second.nix"),
		"{ inputs, ... }: { flake.nixosConfigurations.other = inputs.nixpkgs.lib.nixosSystem {}; }",
	)
	.unwrap();
	assert!(
		engine
			.apply(
				&Op::Install {
					hit: crate::tests::hit("hello"),
					scope: Target::NixosSystem
				},
				&mut SilentReporter
			)
			.is_err()
	);
	assert!(!config.managed_file_for(Target::NixosSystem).exists());
	assert_eq!(std::fs::read(config.flake_file()).unwrap(), original);
}

#[test]
fn dendritic_discovery_ignores_excluded_files_and_import_comments() {
	let dir = crate::tests::temp_dir("dendritic-exclusions");
	fixture(&dir);
	let config = dir.config();
	std::fs::write(
		config.config_root().join("modules/_disabled.nix"),
		"this is deliberately invalid Nix",
	)
	.unwrap();
	let mut source = std::fs::read_to_string(config.flake_file()).unwrap();
	source.insert_str(0, "# ./nixbox-home-packages.nix is only a comment\n");
	std::fs::write(config.flake_file(), source).unwrap();
	let engine = Engine::with_config(config.clone()).unwrap();
	assert_eq!(
		engine.import_state(Target::HomeManager),
		ImportState::Imported
	);
	engine.write_manifest(Target::HomeManager).unwrap();
	assert_eq!(
		engine.import_state(Target::HomeManager),
		ImportState::Imported
	);
}

#[test]
fn dendritic_scanning_follows_selected_classes_and_keeps_external_entries_read_only() {
	let dir = crate::tests::temp_dir("dendritic-scan");
	fixture(&dir);
	let config = dir.config();
	std::fs::write(config.config_root().join("modules/unused.nix"),
		"{ ... }: { flake.modules.homeManager.unused = { pkgs, ... }: { home.packages = [ pkgs.cowsay ]; }; }").unwrap();
	let engine = Engine::with_config(config.clone()).unwrap();
	assert!(engine.home_manifest.packages.contains("git"));
	assert!(
		!engine
			.external_packages
			.iter()
			.any(|entry| entry.name == "cowsay"
				|| entry.scope == nixbox_nix::scan::ScanTarget::Nixos)
	);
	assert_eq!(
		engine.integration_file_for(Target::HomeManager),
		config.config_root().join("modules/desktop.nix")
	);
}

#[test]
fn dendritic_source_migration_preserves_other_declarations_and_refuses_shared_features() {
	let dir = crate::tests::temp_dir("dendritic-source-migration");
	fixture(&dir);
	let root = dir.config().config_root();
	let path = root.join("modules/desktop.nix");
	let original = std::fs::read_to_string(&path)
		.unwrap()
		.replacen("{ ... }:", "{ config, ... }:", 1)
		.replace(
			"home.packages = [ pkgs.git ];",
			"imports = [ config.flake.modules.homeManager.tools ];",
		);
	std::fs::write(&path, &original).unwrap();
	let tools = root.join("modules/tools.nix");
	let tools_source = "{ ... }: { flake.modules.homeManager.tools = { pkgs, ... }: {\n\thome.packages = [\n\t\tpkgs.git\n\t];\n}; }";
	std::fs::write(&tools, tools_source).unwrap();
	let mut engine = Engine::with_config(dir.config()).unwrap();
	assert!(
		engine
			.external_packages
			.iter()
			.any(|entry| entry.name == "git" && entry.migratable)
	);
	engine
		.apply(
			&Op::Migrate {
				names: vec!["git".into()],
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();
	assert!(engine.home_manifest.packages.contains("git"));
	assert_eq!(
		std::fs::read_to_string(&tools).unwrap(),
		tools_source.replace("\t\tpkgs.git\n", "")
	);
	std::fs::write(root.join("modules/other.nix"), "{ config, inputs, ... }: { flake.nixosConfigurations.other = inputs.nixpkgs.lib.nixosSystem { modules = [ config.flake.modules.nixos.other ]; }; flake.modules.nixos.other = { home-manager.users.friend = config.flake.modules.homeManager.desktop; }; }").unwrap();
	std::fs::write(&path, &original).unwrap();
	let mut config = engine.config.clone();
	config.nixos_host = Some("nixos".into());
	let mut engine = Engine::with_config(config).unwrap();
	assert!(
		engine
			.apply(
				&Op::Migrate {
					names: vec!["git".into()],
					scope: Target::HomeManager
				},
				&mut SilentReporter
			)
			.is_err()
	);
	assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn modified_legacy_modules_stop_adoption_without_losing_code() {
	let dir = crate::tests::temp_dir("dendritic-conversion");
	fixture(&dir);
	let root = dir.config().config_root();
	let legacy = root.join("nixbox-home-packages.nix");
	let plain = "# Managed by nixbox. Do not edit by hand.\n{ pkgs, ... }: {\n\thome.packages = [\n\t\t# nixbox:packages:start\n\t\tpkgs.hello\n\t\t# nixbox:packages:end\n\t];\n\tprograms.git.enable = true;\n}\n";
	std::fs::write(&legacy, plain).unwrap();
	let layout = Layout::discover(&root).unwrap().unwrap();
	assert!(
		layout
			.plan_managed_migration(false)
			.unwrap_err()
			.to_string()
			.contains("manual edits")
	);
	assert_eq!(std::fs::read_to_string(&legacy).unwrap(), plain);
	assert!(!root.join("modules/nixbox").exists());
}

#[test]
fn root_overrides_stop_adoption_while_native_ones_stay() {
	use nixbox_nix::overrides::{Overrides, OverridesFile};

	let dir = crate::tests::temp_dir("dendritic-overrides-conversion");
	fixture(&dir);
	let config = Engine::with_config(dir.config()).unwrap().config;
	let root = config.config_root();
	let overrides = Overrides {
		priorities: ["fd".to_string()].into(),
		pins: Default::default(),
	};
	let native = OverridesFile::new(config.overrides_file_for(Target::HomeManager));
	native.write(&overrides, true, &config.nix_format).unwrap();
	let layout = Layout::discover(&root).unwrap().unwrap();
	layout.plan_managed_migration(false).unwrap();

	let legacy = root.join("nixbox-home-overrides.nix");
	std::fs::copy(native.path(), &legacy).unwrap();
	let before = std::fs::read_to_string(&legacy).unwrap();
	let layout = Layout::discover(&root).unwrap().unwrap();
	assert!(
		layout
			.plan_managed_migration(false)
			.unwrap_err()
			.to_string()
			.contains("pins and priorities")
	);
	assert_eq!(std::fs::read_to_string(&legacy).unwrap(), before);
	assert!(native.path().exists());
}

#[test]
fn configuration_picker_lists_targets_and_blocks_switching_with_queued_work() {
	let dir = crate::tests::temp_dir("dendritic-picker");
	multiple_targets(&dir);
	let unresolved = Engine::for_interface(dir.config()).unwrap();
	let choices = crate::configurations::choices(&unresolved.config).unwrap();
	assert_eq!(choices.len(), 4);
	let choice = choices
		.iter()
		.find(|choice| {
			choice.host.as_deref() == Some("server") && choice.user.as_deref() == Some("bob")
		})
		.unwrap();
	let (mut session, _events) = crate::Session::new(unresolved);
	session.select_configuration(choice).unwrap();
	assert!(choice.selected(&session.engine.config));
	session.queue.push_back(Op::Install {
		hit: crate::tests::hit("hello"),
		scope: Target::HomeManager,
	});
	assert!(session.select_configuration(&choices[0]).is_err());
	assert!(choice.selected(&session.engine.config));
}

#[test]
fn a_failed_rebuild_does_not_lock_out_another_configuration() {
	let dir = crate::tests::temp_dir("dendritic-failure-switch");
	multiple_targets(&dir);
	let unresolved = Engine::for_interface(dir.config()).unwrap();
	let choices = crate::configurations::choices(&unresolved.config).unwrap();
	let (mut session, _events) = crate::Session::new(unresolved);
	session.select_configuration(&choices[0]).unwrap();
	let _cancel = session.fake_build(Target::HomeManager, "build");
	session.on_build_event(nixbox_nix::build::BuildEvent::Finished(Err("boom".into())));
	assert!(
		crate::PersistedState::load()
			.unwrap()
			.last_failure
			.is_some()
	);

	session.select_configuration(&choices[1]).unwrap();
	assert!(session.last_failure.is_none());
	assert!(session.last_error.is_none());
	session.start_rebuild(Target::HomeManager, "rebuild".into());
	assert!(session.is_building(), "{:?}", session.last_error);
}

#[test]
fn migration_folds_legacy_flake_files_into_existing_classed_modules() {
	let dir = crate::tests::temp_dir("dendritic-legacy-conversion");
	fixture(&dir);
	let root = dir.config().config_root();
	let legacy = root.join("nixbox-home-flakes.nix");
	std::fs::write(&legacy, "# Managed by nixbox. Do not edit by hand.\n{ inputs, pkgs, ... }: {\n\thome.packages = [\n\t\t# nixbox:flake-packages:start\n\t\tinputs.tools.packages.${pkgs.stdenv.hostPlatform.system}.default # github:owner/tools\n\t\t# nixbox:flake-packages:end\n\t];\n}\n").unwrap();
	let desktop = root.join("modules/desktop.nix");
	let source = std::fs::read_to_string(&desktop).unwrap().replace(
		"home.username",
		"imports = [ ../nixbox-home-flakes.nix ];\n\t\thome.username",
	);
	std::fs::write(desktop, source).unwrap();
	let layout = Layout::discover(&root).unwrap().unwrap();
	let changes = layout.plan_managed_migration(false).unwrap();
	nixbox_nix::dendritic::FileChange::apply_all(&changes).unwrap();
	assert!(!legacy.exists());
	let engine = Engine::with_config(dir.config()).unwrap();
	assert_eq!(
		engine.managed_flakes(Target::HomeManager).unwrap(),
		vec![("owner/tools".into(), FlakeOutput::Package("default".into()))]
	);
	assert!(!root.join("modules/nixbox").exists());
}

#[test]
fn flake_package_migration_keeps_the_output_and_releases_only_its_unused_input() {
	let dir = crate::tests::temp_dir("dendritic-flake-migration");
	fixture(&dir);
	let root = dir.config().config_root();
	let flake = root.join("flake.nix");
	let source = std::fs::read_to_string(&flake).unwrap().replace(
		"inputs = {",
		"inputs = {\n\t\ttools.url = \"github:owner/tools\";",
	);
	std::fs::write(&flake, source).unwrap();
	let desktop = root.join("modules/desktop.nix");
	let source = std::fs::read_to_string(&desktop).unwrap().replace("home.packages = [ pkgs.git ];", "home.packages = [\n\t\tpkgs.git\n\t\tinputs.tools.packages.${pkgs.stdenv.hostPlatform.system}.default\n\t];");
	std::fs::write(&desktop, source).unwrap();
	let mut engine = Engine::with_config(dir.config()).unwrap();
	engine
		.apply(
			&Op::MigrateFlakePackage {
				input: "tools".into(),
				package: "default".into(),
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();
	assert!(
		std::fs::read_to_string(&desktop)
			.unwrap()
			.contains("# github:owner/tools")
	);
	assert_eq!(
		engine.managed_flakes(Target::HomeManager).unwrap(),
		vec![("owner/tools".into(), FlakeOutput::Package("default".into()))]
	);
	assert!(
		std::fs::read_to_string(&flake)
			.unwrap()
			.contains("tools.url")
	);
	engine
		.apply(
			&Op::UninstallFlakeOutput {
				input: "tools".into(),
				output: FlakeOutput::Package("default".into()),
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();
	assert!(
		!std::fs::read_to_string(flake)
			.unwrap()
			.contains("tools.url")
	);
	assert!(
		std::fs::read_to_string(desktop)
			.unwrap()
			.contains("pkgs.git")
	);
}

#[test]
fn dendritic_formats_new_profile_imports_and_preserves_source_layout() {
	use nixbox_config::{IndentStyle, NixFormat};
	use nixbox_nix::SettingValue;

	let dir = crate::tests::temp_dir("dendritic-format");
	fixture(&dir);
	let mut config = dir.config();
	config.nix_format = NixFormat {
		indent: IndentStyle::Spaces,
		indent_width: 2,
		max_blank_lines: 0,
	};
	let mut engine = Engine::with_config(config).unwrap();
	engine
		.apply(
			&Op::Install {
				hit: crate::tests::hit("hello"),
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();

	for op in [
		Op::SetOptions {
			changes: vec![crate::OptionChange {
				path: vec!["programs".into(), "git".into(), "enable".into()],
				value: Some(SettingValue::Bool(true)),
			}],
			scope: Target::HomeManager,
		},
		Op::SetupProfile {
			scope: Target::HomeManager,
			home_inside_nixos: true,
		},
	] {
		engine.apply(&op, &mut SilentReporter).unwrap();
	}

	let config = engine.config.clone();
	let source_path = config.config_root().join("modules/desktop.nix");
	let source = std::fs::read_to_string(&source_path).unwrap();
	assert!(source.contains("\n\t\thome.username = \"rajveer\";\n"));
	assert!(source.contains("pkgs.hello"));
	assert!(source.contains("programs.git.enable = true;"));
	assert!(source.contains("/* nixbox:profile */"));
	assert!(source.contains("\n  options.nixbox = {"));
	let system_path = config.config_root().join("modules/host.nix");
	let system = std::fs::read_to_string(&system_path).unwrap();
	assert!(system.contains("/* nixbox:home-integration */"));
	assert!(system.contains("\n  environment.profiles = [ "));
	assert!(source.contains("\n\t\t\t\trun mkdir -p "));

	assert!(Layout::discover(&config.config_root()).unwrap().is_some());
	let mut reloaded = Engine::with_config(config).unwrap();
	assert!(reloaded.home_manifest.packages.contains("hello"));
	assert_eq!(reloaded.home_manifest.mode, PackageMode::Profile);
	let option = ["programs", "git", "enable"].map(str::to_string).to_vec();
	assert_eq!(
		reloaded
			.settings_for(Target::HomeManager)
			.values
			.get(&option),
		Some(&SettingValue::Bool(true))
	);
	reloaded.config.nix_format = NixFormat::default();
	reloaded
		.apply(
			&Op::TeardownProfile {
				scope: Target::HomeManager,
			},
			&mut SilentReporter,
		)
		.unwrap();
	let source = std::fs::read_to_string(source_path).unwrap();
	assert!(!source.contains("/* nixbox:profile */"));
	assert!(source.contains("pkgs.hello"));
	let system = std::fs::read_to_string(system_path).unwrap();
	assert!(!system.contains("/* nixbox:home-integration */"));
}
