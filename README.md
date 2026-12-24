# NixBox

NixBox is a desktop package manager for NixOS and Home Manager, with a GUI, TUI and a CLI over the same engine.

![NixBox desktop GUI browsing GitHub flakes in the Dracula theme](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-flakes.png)

## Screenshots

The GUI and the terminal UI share six themes: default, Dracula, Gruvbox, Nord, Catppuccin, and Monokai.

### Desktop GUI

| Package search (default) | Installed packages (Gruvbox) |
| ------------------------ | ---------------------------- |
| ![Searching nixpkgs for ripgrep](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-search.png) | ![Packages managed by NixBox](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-installed.png) |

| NixOS settings (Nord) | Version control (Catppuccin) |
| --------------------- | ---------------------------- |
| ![NixOS settings overview](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-nixos.png) | ![Reviewing a configuration diff](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-vcs.png) |

| Settings (Monokai) |
| ------------------ |
| ![NixBox settings page](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/gui-settings.png) |

### Terminal UI

| Package search (Gruvbox) | GitHub flakes (Catppuccin) |
| ------------------------ | -------------------------- |
| ![Searching nixpkgs in the terminal](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/tui-search.png) | ![Browsing a flake's outputs in the terminal](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/tui-flakes.png) |

| Installed packages (Nord) | Version control (Dracula) |
| ------------------------- | ------------------------- |
| ![Installed packages in the terminal](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/tui-installed.png) | ![Reviewing a configuration diff in the terminal](https://raw.githubusercontent.com/SINGH-RAJVEER/nixbox/master/assets/screenshots/tui-vcs.png) |

## What it does

- Builds and caches a searchable package catalog from the direct `nixpkgs` input in your configuration's `flake.lock`.
- Installs packages straight into your own `home.nix` and `configuration.nix`, editing single lines and keeping everything else you wrote.
- Finds supported package declarations in existing configuration files and can move simple declarations into NixBox management.
- Searches GitHub for repositories with a root `flake.nix` and can install a default NixOS or Home Manager module, or a package output, from a conventional flake.
- Queues changes by target, combines changes that can share a rebuild, streams build output, and restores interrupted work after restart.
- Supports normal text input or Vim-style Normal, Insert, and Visual modes.

## Requirements

- A working Nix installation with flakes enabled.
- A flake-based NixOS or Home Manager configuration. NixBox looks in `~/.config/nixos` unless `NIXBOX_CONFIG_DIR` changes that location.
- `sudo` access for NixOS rebuilds.
- A GitHub account if you use the flake browser. NixBox offers to sign you in through your browser.

## Install

NixBox has three independently installed interfaces. Each package installs only its own interface:

| Package | Command | Run without a subcommand |
| ------- | ------- | ------------------------ |
| `nixbox` | `nixbox-gui` | opens the desktop GUI |
| `nixbox-tui` | `nixbox` | opens the terminal UI |
| `nixbox-cli` | `nixbox-cli`, `nb` | shows CLI help |

```sh
nix profile install github:SINGH-RAJVEER/nixbox
```

For the terminal UI, or the command line with no interface at all, install the sibling packages instead:

```sh
cargo install nixbox-tui   # installs the nixbox command
cargo install nixbox-cli
```

The flake defaults to the stable GUI on Linux and the stable TUI on macOS. Select `#nixbox`, `#nixbox-tui`, or `#nixbox-cli` for stable, and add `-nightly` to the output name to build from the checkout or exact nightly tag.

Add NixBox to another flake:

```nix
{
	inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
	inputs.nixbox.url = "github:SINGH-RAJVEER/nixbox";
	inputs.nixbox.inputs.nixpkgs.follows = "nixpkgs";

	outputs = { nixpkgs, nixbox, ... }: {
		nixosConfigurations.nixos = nixpkgs.lib.nixosSystem {
			modules = [
				./configuration.nix
				({ pkgs, ... }: {
					environment.systemPackages = [ nixbox.packages.${pkgs.stdenv.hostPlatform.system}.default ];
				})
			];
		};
	};
}
```

For a standalone Home Manager configuration, add the same input and include its package in the modules passed to `home-manager.lib.homeManagerConfiguration`:

```nix
({ pkgs, ... }: {
	home.packages = [ nixbox.packages.${pkgs.stdenv.hostPlatform.system}.default ];
})
```

The flake also exports `overlays.default`, which adds `pkgs.nixbox`, `pkgs.nixbox-tui`, and `pkgs.nixbox-cli`:

```nix
nixpkgs.overlays = [ inputs.nixbox.overlays.default ];
environment.systemPackages = [ pkgs.nixbox ];
```

Supported flake package systems are `x86_64-linux`, `aarch64-linux`, and `aarch64-darwin`. The desktop GUI is built for the Linux systems only.

## Documentation

- [Documentation index](docs/README.md)
- [User guide](docs/USER_GUIDE.md)
- [Command line interface](docs/CLI.md)
- [Configuration and stored state](docs/CONFIGURATION.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Package search](docs/SEARCH.md)
- [Managed files and package operations](docs/MANAGED_FILES.md)
- [GitHub flake browser](docs/FLAKE_BROWSER.md)
- [Development and testing](docs/DEVELOPMENT.md)
- [Troubleshooting](docs/TROUBLESHOOTING.md)
- [Release notes](docs/RELEASE_NOTES.md)

## CLI

Install the CLI separately with `nix profile add github:SINGH-RAJVEER/nixbox#nixbox-cli`. Run `nb` or `nixbox-cli` for help. Both accept the same commands and neither opens a GUI or TUI.

```sh
nixbox-cli search ripgrep            # search the configured channel
nixbox-cli install ripgrep           # add it to the configuration and your profile
nixbox-cli remove ripgrep            # drop it from both
nixbox-cli sync                      # rebuild to activate quick-installed changes
nixbox-cli list                      # what NixBox manages
nixbox-cli scan                      # packages you declared by hand
nixbox-cli migrate htop              # move one of them into the managed file
nixbox-cli apply                     # rewrite the managed file and rebuild
nixbox-cli profile setup             # install packages into a profile instead of rebuilding
nixbox-cli resume                    # finish an interrupted rebuild or a queued batch
nixbox-cli status                    # target, paths, and how they are wired
nixbox-cli doctor                    # check what NixBox depends on
```

Flake modules work the same way:

```sh
nixbox-cli flake login               # once, to sign in to GitHub
nixbox-cli flake search nix-index
nixbox-cli flake info Mic92/nix-index-database
nixbox-cli flake add Mic92/nix-index-database
nixbox-cli flake list
nixbox-cli flake remove Mic92/nix-index-database
```

Settings can be read and changed without opening an interface:

```sh
nixbox-cli config show
nixbox-cli config set channel nixpkgs-unstable
nixbox-cli config path
nixbox-cli completions fish > ~/.config/fish/completions/nixbox-cli.fish
```

### Flags

| flag                 | effect                                                          |
| -------------------- | --------------------------------------------------------------- |
| `-t`, `--target`     | act on `home-manager` or `nixos` for this invocation only        |
| `-c`, `--channel`    | use another channel for this invocation only                     |
| `--json`             | machine-readable output instead of a table                       |
| `--dry-run`          | print the plan and stop, writing nothing                         |
| `--no-rebuild`       | write the configuration but skip the rebuild or profile update   |
| `-y`, `--yes`        | do not ask before changing the configuration                     |

### Exit codes

| code | meaning                                                      |
| ---- | ------------------------------------------------------------ |
| 0    | success                                                       |
| 1    | NixBox could not do what you asked, or the run was cancelled  |
| 2    | the command line could not be parsed                          |
| 3    | the configuration was written but the rebuild failed          |

Structured output goes to stdout and progress to stderr, so `nixbox-cli list --json | jq` works while a rebuild is streaming.

## License

NixBox is licensed under the GNU General Public License, version 3 or (at your option) any later version (GPL-3.0-or-later). See [LICENSE](LICENSE).

Releases up to and including 0.5.3 were published under Apache-2.0, and those releases remain available under that license.
