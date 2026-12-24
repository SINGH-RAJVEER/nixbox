<p align="center"><img src="assets/nixbox.svg" width="84" alt="NixBox logo"></p>

<h1 align="center">NixBox</h1>

<p align="center"><strong>A package manager for NixOS and Home Manager.</strong><br>
Find packages, manage them in your Nix configuration, and follow each rebuild from one place.</p>

<p align="center"><a href="#quick-start">Quick start</a> · <a href="#stable-and-nightly">Stable &amp; Nightly</a> · <a href="docs/GUI.md">GUI guide</a> · <a href="docs/README.md">Docs</a></p>

## Quick start

On Linux with Nix and flakes enabled, try the desktop app without installing it:

```sh
nix run github:SINGH-RAJVEER/nixbox/v0.5.5#nixbox
```

The GUI, terminal UI, and CLI use the same engine, so you can browse in the app, manage packages from the terminal, or script the same workflow.

| Interface | When to use it |
| --- | --- |
| [Desktop GUI](docs/GUI.md) | Browse nixpkgs, review installed packages, and keep an eye on the rebuild queue. |
| [Terminal UI](docs/TERMINAL_APPS.md) | Use a keyboard-driven interface without leaving the terminal. |
| [CLI](#cli) | Script and repeat package operations with `nixbox-cli` or `nb`. |

## Stable and Nightly

- [Stable releases](https://github.com/SINGH-RAJVEER/nixbox/releases/latest) are the default starting point.
- [Nightly](https://github.com/SINGH-RAJVEER/nixbox/releases/tag/nightly) previews upcoming changes. Use the exact timestamped build and installation commands on that page.

![NixBox desktop GUI browsing GitHub flakes in the Dracula theme](assets/screenshots/gui-flakes.png)

## Screenshots

The GUI and the terminal UI share six themes: default, Dracula, Gruvbox, Nord, Catppuccin, and Monokai.

### Desktop GUI

| Package search (default) | Installed packages (Gruvbox) |
| ------------------------ | ---------------------------- |
| ![Searching nixpkgs for ripgrep](assets/screenshots/gui-search.png) | ![Packages managed by NixBox](assets/screenshots/gui-installed.png) |

| NixOS settings (Nord) | Version control (Catppuccin) |
| --------------------- | ---------------------------- |
| ![NixOS settings overview](assets/screenshots/gui-nixos.png) | ![Reviewing a configuration diff](assets/screenshots/gui-vcs.png) |

| Settings (Monokai) |
| ------------------ |
| ![NixBox settings page](assets/screenshots/gui-settings.png) |

### Terminal UI

| Package search (Gruvbox) | GitHub flakes (Catppuccin) |
| ------------------------ | -------------------------- |
| ![Searching nixpkgs in the terminal](assets/screenshots/tui-search.png) | ![Browsing a flake's outputs in the terminal](assets/screenshots/tui-flakes.png) |

| Installed packages (Nord) | Version control (Dracula) |
| ------------------------- | ------------------------- |
| ![Installed packages in the terminal](assets/screenshots/tui-installed.png) | ![Reviewing a configuration diff in the terminal](assets/screenshots/tui-vcs.png) |

## What it does

- Builds and caches a searchable package catalog from the direct `nixpkgs` input in your configuration's `flake.lock`.
- Installs packages into separate generated modules for Home Manager and NixOS.
- Finds supported package declarations in existing configuration files and can move simple declarations into NixBox management.
- Searches GitHub for repositories with a root `flake.nix` and can install a default NixOS or Home Manager module, or a package output, from a conventional flake.
- Queues changes by target, combines changes that can share a rebuild, streams build output, and restores interrupted work after restart.
- Supports normal text input or Vim-style Normal, Insert, and Visual modes.

## Requirements

- A working Nix installation with flakes enabled.
- A flake-based NixOS or Home Manager configuration. NixBox looks in `~/.config/nixos` unless `NIXBOX_CONFIG_DIR` changes that location.
- `sudo` access for NixOS rebuilds.
- An authenticated GitHub CLI session from `gh auth login` if you use the flake browser.

## Install

NixBox has three independently installed interfaces. Each package installs only its own interface:

| Package | Command | Run without a subcommand |
| ------- | ------- | ------------------------ |
| `nixbox` | `nixbox-gui` | opens the desktop GUI |
| `nixbox-tui` | `nixbox` | opens the terminal UI |
| `nixbox-cli` | `nixbox-cli`, `nb` | shows CLI help |

On Linux, install the desktop GUI from the flake to get its native libraries and runtime wrapper without configuring a build environment. The package includes a desktop entry and icon for application menus:

```sh
nix profile install github:SINGH-RAJVEER/nixbox
```

The CLI is a separate installation. Installing the GUI does not provide terminal commands, and installing the TUI provides only `nixbox`; the CLI package provides `nixbox-cli` and its `nb` alias. No package includes both interfaces or intercepts terminal commands. The GUI's Settings > Terminal applications shows flake installation commands for the TUI and CLI. See [Terminal applications](docs/TERMINAL_APPS.md).

The GUI is also published to crates.io. Its default Cargo installation is a small launcher that runs the matching flake package, so it needs Nix with flakes enabled but no graphics development libraries:

```sh
cargo install nixbox
```

For the terminal UI, or the command line with no interface at all, install the sibling packages instead:

```sh
cargo install nixbox-tui   # installs the nixbox command
cargo install nixbox-cli
```

[Latest stable](https://github.com/SINGH-RAJVEER/nixbox/releases/latest) uses semantic release versions. [NixBox Nightly](https://github.com/SINGH-RAJVEER/nixbox/releases/tag/nightly) shows the current UTC build timestamp and the exact installation pins for Nix and Cargo.

The flake defaults to the stable GUI on Linux and the stable TUI on macOS. Select `#nixbox`, `#nixbox-tui`, or `#nixbox-cli` for stable, and add `-nightly` to the output name to build from the checkout or exact nightly tag.

Run NixBox directly from its flake:

```sh
nix run github:SINGH-RAJVEER/nixbox
```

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

Here `nixbox` is the flake input available in the enclosing `outputs` function. `.default` is the desktop GUI on Linux and the terminal UI on macOS. Use `.nixbox-tui` for the terminal UI, which installs the `nixbox` command, or `.nixbox-cli` for the command line, which installs `nixbox-cli`.

The flake also exports `overlays.default`, which adds `pkgs.nixbox`, `pkgs.nixbox-tui`, and `pkgs.nixbox-cli`:

```nix
nixpkgs.overlays = [ inputs.nixbox.overlays.default ];
environment.systemPackages = [ pkgs.nixbox ];
```

Supported flake package systems are `x86_64-linux`, `aarch64-linux`, and `aarch64-darwin`. The desktop GUI is built for the Linux systems only.

Nix builds reuse compiled dependency artifacts after application source edits. Installation packages build separately from their test checks. The public [NixBox binary cache](docs/TROUBLESHOOTING.md#using-the-binary-cache) can supply matching builds without local compilation; downstream NixOS configurations must enable its cache and verification key explicitly.

NixBox's flake packages build with every core Nix allows, including test compilation. On a machine with little RAM, cap the package with `(nixbox.packages.${pkgs.stdenv.hostPlatform.system}.default.override { buildJobs = 2; })`, or `pkgs.nixbox.override { buildJobs = 2; }` when using the overlay. The Cargo launcher inherits your Nix settings. To cap direct native Cargo installs, use `cargo install nixbox --features native --locked --jobs 2`; the same `--jobs` option applies to `nixbox-tui` and `nixbox-cli`. See [build resource limits](docs/TROUBLESHOOTING.md#builds-use-too-much-memory) for tuning and the distinction between package and system-wide limits.

## Run

```sh
nixbox-gui
```

Run `nixbox-gui` or use the desktop entry for the GUI, and `nixbox` for the terminal UI. Install `nixbox-cli` separately for the `nixbox-cli` command. All interfaces share the engine, settings, and managed files.

## First run

NixBox loads both generated package modules, scans the configured Home Manager and NixOS entry files, restores queued work from `~/.config/nixbox/state.json`, and starts preparing the package catalog. If the catalog cache does not match the locked nixpkgs revision, Nix evaluates the full package set once. Later searches use the cache without starting Nix.

Installing a package writes a generated module before the rebuild starts. NixBox does not roll back that file if the rebuild fails, so the generated module continues to describe the requested state and the failure remains visible on the next launch.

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
nixbox-cli install ripgrep           # add it, wire the import, rebuild
nixbox-cli remove ripgrep            # drop it and rebuild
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
nixbox-cli flake search nix-index    # needs `gh auth login`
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

Anything that changes your configuration asks first. Without a terminal to ask at, it refuses unless you pass `--yes`, so a script can never trigger a rebuild by accident. `--target` and `--channel` never touch `settings.json` — only `nixbox-cli config set` does.

The configuration is always written before the rebuild starts. If a rebuild fails or you interrupt it with Ctrl-C, your files already hold the change: fix the problem and run the `nixbox-cli apply` command the failure message names to finish.

Every front-end shares `~/.config/nixbox/state.json`. `nixbox-cli resume` picks up a rebuild that was killed partway, or applies a batch you queued in an interface and never ran; `--dry-run` shows it first and `--discard` throws it away.

Every command above is available under `nixbox-cli`. The independently installed GUI and TUI do not accept CLI subcommands.

### Exit codes

| code | meaning                                                      |
| ---- | ------------------------------------------------------------ |
| 0    | success                                                       |
| 1    | NixBox could not do what you asked, or the run was cancelled  |
| 2    | the command line could not be parsed                          |
| 3    | the configuration was written but the rebuild failed          |

Structured output goes to stdout and progress to stderr, so `nixbox-cli list --json | jq` works while a rebuild is streaming.

## Development

Use the pinned devenv shell so Cargo, Rust, Nix, and Clippy come from one toolchain:

```sh
devenv shell
just ci
```

See the [development guide](docs/DEVELOPMENT.md) for repository layout, commands, tests, lint policy, Nix packaging, Jujutsu usage, and release preparation.

## License

NixBox is licensed under the GNU General Public License, version 3 or (at your option) any later version (GPL-3.0-or-later). See [LICENSE](LICENSE).

Releases up to and including 0.5.3 were published under Apache-2.0, and those releases remain available under that license.
