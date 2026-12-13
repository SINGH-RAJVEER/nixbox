# Automated VM check for the nixbox CLI.
#
# The script it runs lives in ./test-script.py — the test driver type-checks
# it, so keeping it in a real .py file means editors and the checker see the
# same thing.
{
	nixboxTui,
	nixboxCli,
	nixpkgsFlake,
	testers,
	upgrade ? false,
}:
testers.runNixOSTest {
	name = if upgrade then "nixbox-upgrade" else "nixbox-cli";

	node.specialArgs = { inherit nixboxTui nixboxCli nixpkgsFlake; };

	nodes.machine =
		{ pkgs, ... }:
		{
			imports = [ ./host.nix ];
			# Repeated offline evaluations read tens of thousands of nixpkgs
			# files. Keep that traffic off the host's virtiofs bridge.
			virtualisation.useNixStoreImage = true;
			# Gives the check a terminal to run the TUI in and read it back
			# from. Kept out of host.nix, which the interactive VM shares.
			environment.systemPackages = [ pkgs.tmux ];
			# Exercise the Home Manager target with its real module system,
			# using the version pinned by this test's nixpkgs, entirely offline.
			environment.etc."nixbox-test-home-manager".source = pkgs.home-manager.src;
			# The guest has no substituters. Populate the real profile closures
			# before boot so `nix build --profile` can update generations there.
			system.extraDependencies = let
				profile = paths: pkgs.buildEnv {
					name = "nixbox-packages";
					inherit paths;
					pathsToLink = [ "/bin" "/sbin" "/share" "/lib" "/libexec" "/etc" ];
					extraOutputsToInstall = [ "man" ];
				};
			# `hello` lets quick install run `nix profile add` without a
			# substituter.
			in [ pkgs.hello (profile [ pkgs.coreutils ]) (profile [ pkgs.coreutils pkgs.git ]) ];
		};

	# Separate guests keep the upgrade profiles out of the CLI and TUI tests.
	testScript = builtins.readFile (if upgrade then ./upgrade-test.py else ./test-script.py);
}
