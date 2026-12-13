{
	description = "NixBox, a desktop package manager for NixOS and Home Manager";

	inputs.crane.url = "github:ipetkov/crane";
	nixConfig = {
		extra-substituters = [ "https://nixbox.cachix.org" ];
		extra-trusted-public-keys = [ "nixbox.cachix.org-1:aAlStGW7Q18EIEW91Ql9Iebuu/MsyXC/WKg/TlOxn0A=" ];
	};
	inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
	inputs.stable-source = {
		url = "github:SINGH-RAJVEER/nixbox/source-v0.5.5";
		flake = false;
	};

	outputs =
		{
			self,
			nixpkgs,
			stable-source,
			crane,
		}:
		let
			supportedSystems = [
				"x86_64-linux"
				"aarch64-linux"
				"aarch64-darwin"
			];
			forAllSystems = nixpkgs.lib.genAttrs supportedSystems;
			# nixosConfigurations is a flat attribute set, so the test VM is pinned
			# to one system rather than generated per system.
			vmSystem = "x86_64-linux";
			# `nixbox` is the desktop front-end, Linux only for now, and the only
			# one that needs the graphics stack. `nixbox-tui` adds the terminal UI
			# and only `nixbox-cli` includes CLI commands. The interfaces share
			# the engine and install different executables, so each is optional.
			mkNixbox = nixpkgs.lib.makeOverridable (
				{
					source ? ./.,
					...
				}@args:
				(import ./nix/package.nix { inherit crane; }) (args // { inherit source; })
			);
			isLinux = nixpkgs.lib.hasSuffix "-linux";
			stableSource = stable-source.outPath;
			sourceTime = builtins.match "([0-9]{8})([0-9]{6})" (self.lastModifiedDate or "");
			checkoutStamp =
				if sourceTime == null then null else "${builtins.elemAt sourceTime 0}T${builtins.elemAt sourceTime 1}Z";
			channelPackages =
				pkgs: system:
				let
					interfaces = [
						"nixbox-tui"
						"nixbox-cli"
					]
					++ nixpkgs.lib.optional (isLinux system) "nixbox";
				in
				nixpkgs.lib.foldl' (
					outputs: package:
					let
						stablePackage = mkNixbox {
							inherit pkgs package;
							source = stableSource;
						};
					in
					outputs
					// {
						"${package}-nightly" = mkNixbox { inherit pkgs package checkoutStamp; };
						"${package}" = stablePackage;
					}
				) { } interfaces;
		in
		{
			packages = forAllSystems (
				system:
				let
					pkgs = nixpkgs.legacyPackages.${system};
				in
				channelPackages pkgs system
				// {
					# The stable desktop GUI on Linux, stable TUI on macOS.
					default =
						self.packages.${system}.${if isLinux system then "nixbox" else "nixbox-tui"};
				}
			);

			apps = forAllSystems (
				system:
				let
					app = package: description: {
						type = "app";
						program = nixpkgs.lib.getExe self.packages.${system}.${package};
						meta = { inherit description; };
					};
				in
				{
					default = app "default" "Run NixBox";
					nixbox-tui-nightly = app "nixbox-tui-nightly" "Run the nightly NixBox terminal UI";
					nixbox-cli-nightly = app "nixbox-cli-nightly" "Run the nightly NixBox command line";
					nixbox-tui = app "nixbox-tui" "Run the NixBox terminal UI";
					nixbox-cli = app "nixbox-cli" "Run the NixBox command line";
				}
				// nixpkgs.lib.optionalAttrs (isLinux system) {
					nixbox = app "nixbox" "Run the NixBox desktop GUI";
					nixbox-nightly = app "nixbox-nightly" "Run the nightly NixBox desktop GUI";
				}
			);

			overlays.default = final: _prev: channelPackages final final.stdenv.hostPlatform.system;

			# A throwaway VM for exercising NixBox against a real rebuild. Build and
			# boot it with `just vm`. Nothing here is ever applied to the host: the
			# only safe subcommands are `build-vm` and `build-vm-with-bootloader`.
			# It is headless, so it gets the terminal UI rather than the default.
			nixosConfigurations.nixbox-testvm = nixpkgs.lib.nixosSystem {
				system = vmSystem;
				specialArgs = {
					nixboxTui = self.packages.${vmSystem}.nixbox-tui-nightly;
					nixboxCli = self.packages.${vmSystem}.nixbox-cli-nightly;
					nixpkgsFlake = nixpkgs;
				};
				modules = [ ./vm/host.nix ];
			};

			checks = forAllSystems (
				system:
				let
					pkgs = nixpkgs.legacyPackages.${system};
					vmTest = upgrade: import ./vm/test.nix {
						nixboxTui = self.packages.${system}.nixbox-tui-nightly;
						nixboxCli = self.packages.${system}.nixbox-cli-nightly;
						nixpkgsFlake = nixpkgs;
						inherit (pkgs) testers;
						inherit upgrade;
					};
				in
				{
					# Tests are separate from installation derivations and reuse compiled dependencies.
					nixbox-tui = self.packages.${system}.nixbox-tui.tests.unit;
					nixbox-tui-nightly = self.packages.${system}.nixbox-tui-nightly.tests.unit;
					nixbox-cli = self.packages.${system}.nixbox-cli.tests.unit;
					nixbox-cli-nightly = self.packages.${system}.nixbox-cli-nightly.tests.unit;
					build-jobs = import ./nix/build-jobs-test.nix {
						inherit pkgs;
						packages = self.packages.${system};
					};
				}
				// nixpkgs.lib.optionalAttrs (isLinux system) {
					nixbox = self.packages.${system}.nixbox.tests.unit;
					nixbox-nightly = self.packages.${system}.nixbox-nightly.tests.unit;
					release-channels = import ./nix/release-channels-test.nix {
						inherit pkgs checkoutStamp;
						packages = self.packages.${system};
						apps = self.apps.${system};
						overlay = self.overlays.default pkgs { };
						nightlyVersion = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
					};
					cli = vmTest false;
					upgrade = vmTest true;
				}
			);
		};
}
