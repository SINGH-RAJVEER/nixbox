# Configuration and stored state

## Settings file

NixBox stores user settings at `$XDG_CONFIG_HOME/nixbox/settings.json`. On a conventional Linux setup this resolves to `~/.config/nixbox/settings.json`. A missing file uses defaults. An unreadable or invalid file stops startup with an error rather than silently replacing it.

An absolute `XDG_CONFIG_HOME` override is honored on macOS as well as Linux. Recovery state and version-control journals use the same settings directory, so isolated sessions never fall back to the platform's normal application-data directory. Without an override, macOS uses its native Application Support directory.

The complete shape is:

```json
{
	"channel": "nixpkgs-26.05",
	"target": "nixos-system",
	"theme": "default",
	"input_mode": "vim",
	"tab_labels": "icons-and-names",
	"close_button": true,
	"dendritic_detection": true,
	"config_migration": true,
	"quick_install": true,
	"preflight_eval": true,
	"nix_format": {
		"indent": "tabs",
		"indent_width": 4,
		"max_blank_lines": 1
	},
	"telemetry": {
		"enabled": false,
		"consent_version": 0,
		"revision": 0
	},
	"config_dir": null,
	"recent_searches": [],
	"home_manager_main_file": null,
	"nixos_main_file": null,
	"nixos_host": null,
	"home_user": null,
	"home_configuration": null
}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `channel` | `nixpkgs-26.05` | Flake reference used when the revision-pinned catalog is unavailable and NixBox falls back to live `nix search`. The settings UI also offers `nixpkgs-unstable`. |
| `target` | `nixos-system` | Scope for new package and flake installs. Valid values are `home-manager` and `nixos-system`. |
| `theme` | `default` | Active color palette. Valid built-in names are `default`, `dracula`, `gruvbox`, `nord`, `catppuccin`, and `monokai`. An unknown value displays the default theme until another theme is selected. |
| `input_mode` | `vim` | Text editing behavior. Valid values are `vim` and `normal`. |
| `tab_labels` | `icons-and-names` | What the desktop GUI's navigation tabs show. Valid values are `icons`, `icons-and-names`, and `names`. `nixbox-cli config set tab-labels` accepts the same values. |
| `close_button` | `true` | Whether the desktop GUI shows a GTK-style close button at the top right. `nixbox-cli config set close-button` accepts `true` or `false`. |
| `dendritic_detection` | `true` | Detect supported flake-parts/import-tree configurations and use their native modules and output pickers. The GUI's Detect dendritic configurations switch and `nixbox-cli config set dendritic-detection true` or `false` control it. Off uses conventional file placement; dendritic writes and rebuilds require enabling detection again. |
| `nix_format.indent` | `tabs` | Indentation for the Nix files NixBox generates. Valid values are `tabs` and `spaces`. Set it with `nixbox-cli config set nix-indent`, GUI Settings > Managed file indentation, or TUI Settings > Nix indent. See [Formatting](MANAGED_FILES.md#formatting). |
| `nix_format.indent_width` | `4` | Spaces per level, from 1 to 8, when `indent` is `spaces`. `nixbox-cli config set nix-indent-width` sets it. The GUI offers 2, 4, and 8. |
| `nix_format.max_blank_lines` | `1` | The most consecutive blank lines kept in generated files, from 0 to 3. `nixbox-cli config set nix-blank-lines` sets it. |
| `config_migration` | `true` | Offer the configuration migration preview in the TUI and GUI settings and `nixbox-cli config migrate`. |
| `defaults_revision` | `1` | Set by NixBox. A file saved before 0.6.0 has no value, and `quick_install` and `config_migration` are turned on once when it is read. |
| `quick_install` | `true` | Add and remove packages with `nix profile` and write them to the configuration without rebuilding it. **Sync system** in the GUI and TUI, or `nixbox-cli sync`, rebuilds it later. The GUI's Quick install switch under Nix configuration, the `Quick install` row of the TUI settings menu, and `nixbox-cli config set quick-install true` or `false` control it. It applies to `nixbox-cli install` and `nixbox-cli remove` too; `--rebuild` overrides it for one command. See [Quick install](QUICK_INSTALL.md). |
| `preflight_eval` | `true` | Dry-run the build of a flake configuration before switching it, so evaluation errors stop the rebuild before anything is built or activated. A full flake update also checks the new lock first and restores the old one when the check fails. Package profile updates and VM builds skip the check. `nixbox-cli config set preflight-eval true` or `false` controls it. See [Before a rebuild](REBUILD_FAILURES.md#before-a-rebuild). |
| `telemetry.enabled` | `true` for fresh installs | Master switch. Off stops all collection and preserves the category choices. Existing settings that are off or lack telemetry settings stay off. |
| `telemetry.app_starts` | `true` | Count launches by release, interface, OS, and CPU architecture. |
| `telemetry.activation_outcomes` | `false` | Count completed rebuilds and profile updates. Also includes target, outcome, and coarse duration. |
| `telemetry.consent_version` | `4` for fresh installs | Version of the collection disclosure. Older consent versions need renewal. |
| `telemetry.revision` | `0` | Local counter advanced by explicit consent changes, so queued work can detect a disable/enable cycle. It is never part of a report. |
| `config_dir` | `null` | Optional configuration root. `null` uses `~/.config/nixos`; `NIXBOX_CONFIG_DIR` overrides it. |
| `recent_searches` | `[]` | Retained for compatibility with older settings. No frontend records or displays search history. |
| `home_manager_main_file` | `null` | Optional absolute or relative path to the Home Manager file that NixBox reads and edits for a conventional Home Manager configuration. |
| `nixos_main_file` | `null` | Optional absolute or relative path to the NixOS file that NixBox reads and edits for a conventional NixOS configuration. |

NixBox saves settings immediately after selecting an input mode, theme, tab labels, close button, Nix formatting, configuration location, target, or channel. Writers use a persistent `settings.lock` sibling to serialize updates, write formatted JSON to a private temporary file, synchronize it, and atomically replace the settings file. A linked settings file keeps its symlink; writers update and lock the resolved target. Invalid existing settings are never overwritten by a preference save.

Ordinary saves preserve the latest telemetry preferences on disk. Telemetry changes use the shared settings lock and preserve unrelated preferences. A failed opt-out stops the local collector and displays a save error.
Older NixBox releases can reject a settings file saved by a release with per-category telemetry controls. Update the GUI, TUI, and CLI together if they share a settings directory.

Saving settings from a release without `nix_format` drops that field.

The optional `nixos_host`, `home_user`, and `home_configuration` fields default to automatic selection. Standalone `home_configuration` is mutually exclusive with a NixOS host. These saved names are separate from the install scope. CLI global flags override them for one invocation. Resolved tree paths and legacy-placement flags are runtime discovery data and are never saved.

The consent foundation honors `NIXBOX_NO_TELEMETRY=1` and `DO_NOT_TRACK=1` as disabling overrides. Environment variables cannot enable collection. Debug and test builds, a present `CI` variable, and a present `NIXBOX_VM_BUILD` variable suppress delivery. These overrides leave saved consent unchanged.

GUI Settings and TUI Settings > Usage data expose the master switch and both categories. The matching CLI keys are `telemetry-enabled`, `telemetry-app-starts`, and `telemetry-activation-outcomes`. `nixbox-cli telemetry status` shows saved choices, effective status, disclosure, and the fixed recipient at `https://telemetry.rajveer.tech/v1/telemetry`. `nixbox-cli telemetry preview` prints a synthetic example offline. See [Optional telemetry](TELEMETRY_PLAN.md).

## Configuration root

NixBox detects the supported import-tree/flake-parts layout under this root. Named NixOS outputs and their directly attached Home Manager users are discovered from classed modules. `nixos_host` and `home_user` select a target; a unique host/user is selected automatically. Multiple hosts require an explicit host, and Home Manager writes require an explicit user when several are attached. NixBox edits an existing classed module when the selected output or user owns a unique literal binding. Existing legacy files can be adopted with `nixbox-cli config migrate-dendritic`. `home_configuration` selects a standalone Home Manager output and clears the host selection. GUI/TUI Settings > Configuration lists discovered targets. Conventional main-file settings continue to describe conventional configurations. See [Dendritic support](DENDRITIC_PLAN.md).

The configuration root is, in order: `NIXBOX_CONFIG_DIR` when it is set, then the saved `config_dir` setting, then `$XDG_CONFIG_HOME/nixos`, normally `~/.config/nixos`. Change the saved location in GUI Settings or with `nixbox-cli config set config-dir <path>`; an empty value returns to the default.

The configuration root determines these paths:

| Path | Purpose |
| --- | --- |
| `<root>/flake.nix` | Root flake modified by flake-module installation. |
| `<root>/flake.lock` | Source of the exact nixpkgs revision used to build and validate the package catalog. |
| `<root>/home.nix` | Default Home Manager entry file. NixBox adds Home Manager packages, flake outputs and package options to it. |
| `<root>/configuration.nix` | Preferred NixOS entry file when it exists. NixBox adds NixOS packages, flake outputs and package options to it. |

If `<root>/configuration.nix` does not exist and `nixos_main_file` is unset, NixBox uses `/etc/nixos/configuration.nix`. The profile modules stay under the configuration root.

The generated package, flake and settings modules of earlier releases, such as `nixbox-home-packages.nix` and `nixbox-home-settings.nix`, are [folded into the main files on startup](MANAGED_FILES.md#upgrading-existing-configurations), then deleted after their imports have been removed. The automatic upgrade runs whatever `config_migration` is set to. If it fails while the setting is on, the TUI and GUI still open and show the reason, so you can inspect the plan.

`<root>/nixbox-home-overrides.nix` and `<root>/nixbox-system-overrides.nix` are current generated modules, not legacy ones. NixBox creates one the first time a [rebuild recovery](REBUILD_FAILURES.md) action pins a package to an earlier nixpkgs or gives it priority in a file collision, and imports it from the target's main file. It holds only those pins and priorities, and neither the startup fold nor configuration migration folds or deletes it. Removing a package drops its entry. To remove an emptied module, delete it and its import line. See [Package overrides](MANAGED_FILES.md#package-overrides).

`NIXBOX_CONFIG_DIR` does not move `settings.json`, `state.json`, or the package catalog cache.

For host-side VM development, `NIXBOX_VM_BUILD=<absolute-output-link>` replaces rebuilds with `nix build <root>#nixosConfigurations.nixos.config.system.build.vm --out-link <absolute-output-link>`. It applies to both targets and recovery, builds without sudo, and leaves activation to a later VM boot. A target in package-profile mode gets the same VM build: package changes do not touch the host's package profile, and `nixbox-cli profile rollback` refuses to run. The `just vm-gui`, `just vm-tui`, and `just vm-cli` recipes set it together with isolated XDG directories. See [Development](DEVELOPMENT.md#testing-in-a-vm) for launch and boot commands.

## Version control journal

Repository controls use the configuration root above, not the directory containing NixBox's own settings. Successful operations that change files are recorded in `$XDG_CONFIG_HOME/nixbox/vcs-journal/<root-hash>.json`. The hash is stable for a canonical root path, and each journal also stores that full path to verify its scope. The journal stores operation descriptions and changed paths, not option values.

Commit-message suggestions enumerate pending operations in application order, preserving repetitions and reversals. New entries include a redacted subject summary and target; option and migration batches record each action separately. The journal also stores a commit boundary. A successful app commit clears it; pushing and JJ snapshots do not. An external commit reconciles it only after forward history and a clean configuration establish that no scoped changes remain; uncertain history stays available for review. Keep main-file overrides inside the configuration root. A pending operation that touched an external file prevents committing rather than silently omitting that change. See [Version control](VERSION_CONTROL.md) for repository scope and safety rules.

## Package catalog cache

The catalog lives at `$XDG_CACHE_HOME/nixbox/package-catalog.json`, normally `~/.cache/nixbox/package-catalog.json`. It contains a format version, the locked flake reference and revision, and all parsed package hits. NixBox accepts the cache only when its format and source match the current lock file.

NixBox writes a new catalog to `package-catalog.json.tmp` and renames it over the cache after serialization succeeds. Removing the cache is safe; the next launch rebuilds it from the locked nixpkgs revision.

## Recovery state

NixBox stores unfinished work at `$XDG_CONFIG_HOME/nixbox/state.json`, normally `~/.config/nixbox/state.json`. The file may contain queued operations, one in-progress rebuild descriptor, the last rebuild error, the targets with quick-installed changes awaiting a sync (`unsynced`), and the profile entries quick installs added (`quick_installs`). [Rebuild recovery](REBUILD_FAILURES.md) adds the classified last failure (`last_failure`), packages held back until a rebuild succeeds (`held_back`), the nixpkgs revision of the last successful configuration rebuild (`last_good`), a bisection that was running (`bisect`), and the packages that failed on each nixpkgs revision (`history`).

When state becomes empty, NixBox removes the file. Load and save failures are intentionally non-fatal. A malformed state file is ignored, so it may need manual inspection if expected recovery does not happen.

Every front-end reads and writes this one file. Starting the TUI restores whatever it holds, and `nixbox-cli resume` does the same from the command line: it re-runs an interrupted rebuild and applies a queued batch one target at a time. `nixbox-cli resume --dry-run` prints the contents without acting on them, and `nixbox-cli resume --discard` clears the file.

The format is defined by `nixbox-core`, not by the UI crate, so `nixbox-cli` reads the same file.

## Nix files NixBox edits

NixBox adds and removes single lines in your main files and leaves everything else in them as written, so you can edit them freely; it reads them again before every operation. The few files it still generates, such as the profile modules, begin with `# Managed by nixbox. Do not edit by hand.` and are rewritten whole.

See [Managed files and package operations](MANAGED_FILES.md) for the exact forms and editing rules.
