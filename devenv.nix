{ pkgs, ... }:

let
	guiLibraries = [
		pkgs.vulkan-loader
		pkgs.wayland
		pkgs.libxkbcommon
		pkgs.libx11
		pkgs.libxcb
	];
in
{
	dotenv.disableHint = true;
	cachix.push = "nixbox";

	packages = [
		pkgs.bash
		pkgs.just
		pkgs.uv
		pkgs.cargo-nextest
		pkgs.nixd
		pkgs.nil

		pkgs.nix
		pkgs.nixos-rebuild
		pkgs.home-manager
		pkgs.git
		pkgs.jujutsu
		pkgs.gh
		pkgs.openssh

		pkgs.pkg-config
		pkgs.fontconfig
		pkgs.freetype
		pkgs.desktop-file-utils
	] ++ guiLibraries;

	env.LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath guiLibraries;

	languages.rust = {
		enable = true;
		channel = "nixpkgs";
		components = [
			"rustc"
			"cargo"
			"clippy"
			"rustfmt"
			"rust-analyzer"
		];
	};

	enterTest = ''
		just ci
	'';
}
