# Architecture

Hardware-aware settings use `nixbox-nix::hardware` for read-only local facts and `nixbox-core::hardware::HardwareFilter` for applicability rules and configured/staged exceptions. Front-ends explicitly bind the local inventory to the selected configuration root and host, refresh it with schema reloads, and clear that binding on target changes. Shared search counts and editor groups apply the same hardware rules. See [Hardware-aware NixOS settings](HARDWARE_FILTERING.md).

## System boundary

NixBox is a local application with three front-ends: a terminal UI, a command line, and a desktop GUI. It does not run a daemon, expose an HTTP API, receive webhooks, or maintain a remote index. The process reads local configuration, calls the `nix`, `home-manager`, `nixos-rebuild`, `git`, and `gh` executables, writes local Nix and JSON files, and renders a Ratatui or gpui interface.

```mermaid
flowchart LR
		GUIUser[Desktop user] --> GUI[nixbox-gui]
		User[Terminal user] --> TUI[nixbox]
		Script[Scripts and SSH] --> CLI[nixbox-cli]
		CLI --> Cmd[nixbox-cmd]
		GUI --> Core[nixbox-core]
		TUI --> Core
		Cmd --> Core
		Core --> Config[nixbox-config]
		Core --> Nix[nixbox-nix]
		TUI --> Config
		TUI --> Nix
		Nix --> Config
		Config --> Settings[settings.json]
		Nix --> Target[flake.nix and Nix modules]
		Nix --> Commands[nix, home-manager, nixos-rebuild, git, gh]
		Core --> State[state.json]
		Nix --> Cache[package-catalog.json]
```

## Workspace crates

Optional telemetry lives in `nixbox-core::telemetry`. Front-ends explicitly own a handle and attach it to `Session` or pass it through CLI activation execution. Constructors and engine library use do not start collection. Versioned consent lives in `nixbox-config`; ordinary settings saves preserve the latest on-disk choice. Only typed start/outcome observations can enter the bounded collector. A consumed activation token prevents duplicate completion reporting and discards attempts crossing a consent change. The shared schema also validates the optional Axum receiver, exposed as a core example with feature-gated server dependencies. All application builds use `https://telemetry.rajveer.tech/v1/telemetry`, with default app-start counts for fresh installs and a separate opt-in for activation outcomes. A Cloudflare Worker with a Durable Object hosts the receiver. The wire format is custom JSON. See [Optional telemetry](TELEMETRY_PLAN.md).

The workspace uses Rust edition 2024 and contains seven crates. The dependency direction is intentionally simple.

| Crate | Responsibility | Local dependencies |
| --- | --- | --- |
| `nixbox-config` | Settings types, defaults, path resolution, JSON loading, JSON saving, and the list of theme names. | None. |
| `nixbox-nix` | Package search, package catalog, generated manifests, source scanning and migration, flake discovery and installation, NixOS option schema discovery and batched group inspection (`system_options.rs`), rebuild command selection, output streaming with Nix's structured log parsed by `nix_log.rs`, rebuild failure classification (`failure.rs`), pre-rebuild checks (`preflight.rs`), the package overrides module (`overrides.rs`), and cancellation. | `nixbox-config`, for the formatting style. |
| `nixbox-core` | The headless engine: the `Op` every front-end queues, the persisted `state.json` format, manifest mutation, import wiring, external-package scanning, flake input and output installation, rebuild command selection and privilege escalation, the NixOS settings browser's curated pages, namespace tree, search, editor groups, and edit locks, structured rebuild progress (`progress.rs`), and the `Session` that drives queued ops through rebuilds for the interactive front-ends. Reports progress through a `Reporter` rather than writing to a terminal. | `nixbox-config`, `nixbox-nix`. |
| `nixbox-cmd` | CLI command parsing, non-interactive commands, rendering, and tracing. Used only by the CLI package. | `nixbox-config`, `nixbox-core`, `nixbox-nix`. |
| `nixbox-tui` | Independently installed terminal UI, installing the `nixbox` command, with its own interface argument parser, event loop, and session. No CLI commands. | `nixbox-config`, `nixbox-core`, `nixbox-nix`. |
| `nixbox-cli` | Independently installed CLI, installing only `nixbox-cli`. | `nixbox-cmd`. |
| `nixbox` | Desktop package installing `nixbox-gui`. The default Cargo build is a Nix launcher; `native` builds the GUI and askpass helper. No CLI commands. | `nixbox-config`, `nixbox-core`, `nixbox-nix` with `native`. |

The crates.io publish order is `nixbox-config`, `nixbox-nix`, `nixbox-core`, `nixbox-cmd`, `nixbox-tui`, `nixbox-cli`, then `nixbox`. `nixbox-nix` reads its formatting style from `nixbox-config`, the only leaf. The engine sits on both libraries, the command tree sits on the engine, and only the CLI sits on the command tree. GUI and TUI use the engine directly.

`nixbox` is left out of `default-members`, `just ci`, and the workspace-wide checks because its native build needs the graphics stack (Wayland, xkbcommon, X11, Vulkan, fontconfig); `just gui-ci` and a separate CI job enable `native` and cover it. Publishing waits for both the workspace and GUI checks. The flake package also enables `native`, while the default Cargo build needs only the Rust toolchain and runs that flake package through Nix. The GUI launcher does not fall back to the separately installed TUI.

The GUI, TUI, and CLI are independent installs. Neither UI depends on `nixbox-cmd` or bundles a CLI executable. The CLI excludes both UI crates and their graphics and terminal-rendering dependencies.

Nothing the command line needs lives in the UI crate: the theme names the settings file accepts are declared in `nixbox-config` and the persisted-state format in `nixbox-core`, each with a test in the UI crate asserting the two stay in step.

The GUI owns `nixbox-gui`, the TUI owns `nixbox`, and the CLI owns `nixbox-cli`. Their names do not collide in one profile. The CLI entry point passes `CARGO_BIN_NAME` to `run_from` for usage, completions, and hints.

Every front-end goes through the same engine, so a change applied by `nixbox-cli install`, in the TUI, or in the GUI takes the identical code path. The TUI and the GUI also share the `Session`, so queue batching, rebuild cancellation, the build log, and recovery behave the same in both. The engine is also what keeps `state.json` compatible between them: the queue holds `nixbox_core::Op` values verbatim, and the TUI's `QueuedOp` is a re-export of that type rather than a parallel definition.

## Configuration version control

`nixbox-core::vcs` owns synchronous Git/Jujutsu discovery, initialization, review, commit, origin inspection, explicit push, and optional GitHub repository creation through `gh`. All frontends share this backend. The TUI and GUI dispatch subprocess calls to workers rather than blocking rendering.

`Engine::apply` takes a root-scoped journal lock before file mutation and records successful operations with changed paths before releasing it. Commit holds the same lock, revalidates the displayed review, then commits and clears the journal. Inspection does not depend on journal health. External programs do not honor this lock, so users should avoid editing config files concurrently with a commit.

The nearest repository boundary owns the config; colocated JJ takes precedence over Git at the same root. Git ancestor repositories support path-scoped commits and refuse unrelated staged files. JJ commits in ancestor repositories are refused because the working-copy change can include unrelated files. See [Version control](VERSION_CONTROL.md).

## Startup and terminal lifecycle

`crates/nixbox-cmd/src/lib.rs` runs only CLI commands, starts a Tokio runtime, initializes tracing to stderr, and resets SIGPIPE for output pipelines. The GUI and TUI have their own interface argument parsers and runtime setup. Neither UI can execute CLI subcommands. GUI Settings exposes flake installation instructions, without terminal detection or automatic downloads.

`run()` loads settings and manifests before changing terminal state. It then enables raw mode, enters the alternate screen, selects a blinking bar cursor, and starts the event loop. On normal return it disables raw mode, restores the cursor shape, leaves the alternate screen, and shows the cursor. Errors returned after terminal initialization still pass through this cleanup path because `run()` stores the event-loop result before restoring the terminal.

## Application state

`App` in `crates/nixbox-tui/src/app.rs` owns the complete live state. Important groups are:

- Package search: the input editor, results, selected row, epoch, latest query, catalog handle, loading state, and task handles.
- Flake search: a separate input editor, results, selected row, details, epochs, query, loading flags, and task handles.
- Installed view: filter input and selected combined row.
- Options panel: the open `OptionsPanel` (package, scope, evaluated options, filter, staged edits, and the active editor), a cache of evaluated option sets keyed by scope and package, an epoch, and the evaluation task handle.
- UI state: active tab, settings page, status, theme index, spinner frame, and quit flag.
- `session`: a `nixbox_core::Session` holding the engine, the pending queue, the build log, the running rebuild and its cancel sender, and the last error.

The application stores package catalogs in `Arc<PackageCatalog>` because searches move a cloned reference into `spawn_blocking` without copying more than 100,000 package documents.

## Event loop

The event loop redraws the full UI, then waits in `tokio::select!` for one of three inputs:

1. A Crossterm terminal event.
2. An `AppEvent` sent through a bounded channel with capacity 128.
3. A `BuildEvent` from the receiver `Session::new` returned, handed to `Session::on_build_event`.
4. An 80 ms spinner tick while any search, catalog, detail, or build task is active.

Terminal events mutate the `App` directly or schedule asynchronous work. Background work reports completion through `AppEvent`. Package search, flake search, and flake detail results include monotonically increasing epochs. The event handler ignores a result when its epoch no longer matches current state, so a slow old request cannot overwrite a newer query.

When the user quits, the event loop aborts package-search, flake-search, flake-detail, and catalog tasks. Rebuild work uses its own process cancellation path and persisted recovery state.

## Package operation flow

```mermaid
sequenceDiagram
		participant U as User
		participant T as TUI
		participant Q as Operation queue
		participant F as Local files
		participant R as Rebuild process
		U->>T: Install, remove, migrate, or install flake output
		T->>Q: Validate and enqueue operation
		Q->>F: Apply every queued operation for the first target
		F->>F: Re-read and edit the target's main file
		F->>F: git add --intent-to-add where applicable
		Q->>R: Start one rebuild for the target batch
		R-->>T: Stream stdout and stderr
		R-->>T: Finished, failed, or cancelled
		T->>Q: Persist state and continue next target when allowed
```

The queue contains `Install`, `InstallFlake`, `InstallFlakePackage`, `UninstallFlake`, `UninstallFlakeOutput`, `Uninstall`, `Migrate`, `MigrateAcross`, `MigrateFlakePackage`, `SetOptions`, `SetupProfile`, and `TeardownProfile` variants. `MigrateAcross` belongs to its destination target even though it also edits the source target's main file. `Session::enqueue` skips an op when the same work is already waiting (`Op::duplicates`). `Session::drain` takes the target from the first queued operation, removes every queued operation for that target, applies them in their existing order, and launches one activation: a profile build when the target is in profile mode and every applied op only changes packages, a rebuild otherwise. A failed op does not count towards that choice. With `quick_install` set, a configuration-mode batch made only of package installs and removals skips activation: `drain` writes it, marks the target unsynced, and runs `nix profile` changes from `quick.rs` in the build slot instead. `Session::sync` later switches each unsynced target, and any successful configuration switch removes the profile entries quick installs recorded for its target. The CLI's `execute_with` and `run_activation` apply the same `quick` rules and `QuickState` bookkeeping, and `nixbox-cli sync` mirrors `Session::sync`, so every front-end records and clears quick installs in `state.json` alike. See [Quick install](QUICK_INSTALL.md). Operations for the other target remain queued.

File mutation happens before the rebuild. A failed rebuild does not restore previous files. This matches the recovery model: an interrupted rebuild can run again because the edited files already represent the requested state.

## Module map

### `nixbox-config`

- `lib.rs` defines `Config`, `Target`, `InputMode`, `NixFormat`, default values, recent-search maintenance, settings persistence, and all target path calculations.

### `nixbox-nix`

The dendritic integration discovers import trees, resolves the selected host or user, and edits the matching classed module by syntax range. It also scans connected sources and plans legacy adoption. Sessions and recovery state use the selected root, host, and user. See [Dendritic support](DENDRITIC_PLAN.md).

- `search.rs` owns live search, the locked-revision catalog, cache serialization, bounded subprocess output, package-attribute normalization, and relevance ranking.
- `inline.rs` edits the user's own main files in place: it finds package, `imports` and `nixbox.packages` lists and top-level option lines with a comment- and string-aware tokenizer, and adds or removes single lines or list items. `ManagedFile`, `ManagedFlakeFile` and `SettingsFile` use it for every file not named `nixbox-*`.
- `manifest.rs` owns the package types, the generated modules dendritic layouts still use, nixpkgs and flake marker parsing, rendering, the profile module, relative import paths, and insertion into a main module's `imports` list. Its `manifest/migration.rs` submodule upgrades separate flake-output files on engine startup, validates generated code with rnix, updates or removes literal imports, and deletes obsolete files after successful writes. `nixbox-core`'s `legacy.rs` uses it to fold old package and settings modules into the main files.
- `settings.rs` owns option values and the generated settings modules of dendritic layouts: `SettingValue`, the `SettingsManifest` map from option path to value, rendering, and the strict line parser.
- `format.rs` formats generated Nix modules and newly inserted profile and Home Manager integration imports. It uses the rnix syntax tree, preserves multiline string and block comment contents, and keeps the original text if formatting changes any significant token.
- `options.rs` and `options.nix` evaluate a package's module options from the user's flake. The query goes to Nix as JSON in an environment variable, and the result is decoded into an `OptionSet` of `OptionEntry` values with an `OptionKind`, the evaluated value, and the files that define each option.
- `system_options.rs` and `system_options.nix` discover NixOS output names, index host-wide schema metadata, and inspect one option on demand. `NixosConfiguration` binds each inspection to its root and output key, independently of the package-operation target. Schema traversal does not read option values or defaults; it includes nested templates and flags bounded or failed submodule expansion. Selected-value previews have bounded depth and size and withhold credential fields.
- `SystemOption::is_configured` selects concrete options with surviving non-default definitions outside nixpkgs. Nested templates inherit metadata for hardware filtering but do not count as configured instances. The shared `filter_options` policy exposes this subset through the Configured options only filter of the namespace tree, including configured diagnostic settings.
- `scan.rs` detects simple package tokens in selected Nix lists and removes dedicated lines during migration.
- `flakes.rs` calls GitHub through `gh api`, ranks repository candidates, evaluates locked revisions for package and module outputs, caches inspections in memory, reads root `flake.nix` files for input names, and edits a conventional root flake for output installation.
- `preflight.rs` runs the checks before a rebuild or install: a dry-run evaluation of the configuration, what a package's metadata and evaluation say about it on the target's package set, which derivations a build would compile locally, the locked nixpkgs revision, and free space in the store.
- `overrides.rs` reads and writes the generated `nixbox-*-overrides.nix` module that holds package priorities and pins to an earlier nixpkgs. Its contents are stored as JSON on the marker line, so reading it back never parses Nix.
- `build.rs` resolves executables in common Nix profiles, chooses Home Manager or NixOS commands, starts rebuild process groups, forwards output, and cancels a complete process group.
- `lib.rs` exports these modules and their main types and functions.

### `nixbox-core`

- `op.rs` defines `Op`, the unit of work both front-ends queue. Its variant and field names are an on-disk format, because the queue is persisted verbatim in `state.json`.
- `state.rs` defines `PersistedState` and `InProgress`, the `state.json` format, and its load, save, and clear operations. It lives here rather than in the UI crate because `nixbox-cli resume` reads the same file.
- `engine.rs` owns `Engine`, which holds the settings and both manifests, applies an `Op`, writes the managed file, wires the import into the main config, stages files for Git-aware flake evaluation, and installs or removes flake inputs and outputs.
- `options.rs` defines `OptionChange`, picks the configuration an option query evaluates (`load_options`), and applies `Op::SetOptions` by writing option lines into the main file. It also holds the editing rules both front-ends share: why an option is locked, the values a choice offers, how typed text is read as a value, how an evaluated value is summarized, which options NixBox sets (`Engine::sets_option`), and what the queue holds for an option (`Session::queued_option`).
- `rebuild.rs` selects the rebuild command for a target, reports when a Home Manager rebuild falls back to `nixos-rebuild`, applies the `Escalation` (plain `sudo`, or `sudo -A` with an askpass helper), and `run_activation` runs either a profile build or a rebuild as one sequence with a single verdict, racing the cancel signal. Unless `preflight_eval` is off, a configuration switch is dry-run first, and a full flake update checks each switch against the new lock and restores the old lock when a check fails. The CLI and the `Session` both use it.
- `profile.rs` decides which activation a batch needs, builds the commands that update, list and roll back a target's package profile, and reports how far profile setup has got on this machine. The profile mode itself is read from the generated package file by `nixbox-nix`.
- `failure.rs` maps a failure classified by `nixbox_nix::failure` onto remedies: a nixpkgs setting to allow a refused package, holding one managed package back for a rebuild, replacing a removed package, pinning it to the last good nixpkgs, giving it priority in a file collision, retrying a network failure, backing up files in Home Manager's way, collecting garbage, undoing the failed batch, and bisecting it. It also holds the failure history and the bisection state saved in `state.json`.
- `preflight.rs` turns the `nixbox_nix::preflight` package report into the warnings and suggested settings shown before a package is queued.
- `quick.rs` decides which ops a quick install can stand in for, names their installables, runs `nix profile add` and `remove` against the user's default profile, and owns `QuickState`, the unsynced targets and recorded profile entries in `state.json` that the GUI, TUI, and CLI share.
- `session.rs` owns `Session`, the operation pipeline behind the TUI and the GUI: deduplicated enqueueing, merging of waiting `SetOptions` ops per scope, per-target batching, one rebuild at a time, cancellation, the capped build log, `state.json` persistence, and restoring an interrupted run. After a failure that offers recovery actions it pauses the queue until one runs, Undo, or a front-end drains it. Its `session_recovery.rs` submodule carries out the remedies that need more than queueing an op: one-off rebuild options, pins and priorities, undo, bisection, and the failure history. Rebuilds are spawned on a tokio runtime handle, so a front-end whose own loop is not tokio can still drive it.
- `search.rs` searches the package catalog when it is ready and falls back to live `nix search`, and names the catalog cache path.
- `system_options.rs` is the NixOS settings browser's schema policy: `filter_options` (path and description search, exact paths first, and the configured subset), `default_host`, sibling groups, edit locks and their wording, and the text both front-ends show for inspected values, read-only options, and partial schema branches.
- `settings_pages.rs` defines the curated NixOS settings pages: each entry names candidate option paths newest first and resolves to the first ordinary option the host declares. It also holds the views around the pages, the namespace tree, search across curated settings and the schema, the paths with staged or queued edits, and `stage_edit`, which both front-ends use to stage a value.
- `report.rs` defines the `Reporter` trait plus a silent and a log-collecting implementation, which is how the same engine feeds the TUI's log pane and the CLI's stderr.

### `nixbox-cmd`

- `lib.rs` runs the independently installed CLI command tree, initializes tracing and Tokio, and resets SIGPIPE for pipelines.
- `cli.rs` defines the Clap command tree, the global `--target`, `--channel`, and `--json` flags, and dispatch. The `nixbox-cli` entry point turns a bare invocation into `--help`; a direct `run_from` caller that reaches `cli.rs` with no subcommand gets the no-interface message and exits `1`.
- `apply.rs` is the shared path for every command that changes configuration: confirmation, the dry run, writing, the rebuild, and the exit code.
- `commands/` holds one module per subcommand.
- `commands/mod.rs` also holds `search_packages`, the shared lookup behind `search` and `install`: it prefers the cached package catalog and falls back to live search, and an explicit `--channel` always searches live.
- `commands/resume.rs` finishes an interrupted rebuild and drains a queue the TUI left, one target at a time.
- `render.rs` renders tables and field lists for the non-JSON output.

### `nixbox-cli`

- The `nixbox-cli` entry point shares `entry.rs`, which turns a bare invocation into `--help` and forwards the executable name and arguments to `nixbox_cmd::run_from`.


### `nixbox-tui`

- `main.rs` parses TUI configuration flags and starts a Tokio runtime around `run_with_config`; it installs as `nixbox` and accepts no CLI subcommands.
- `app.rs` owns `App`, startup scanning, terminal setup, the event loop, visible-tab rules, combined installed-package state, and task cleanup.
- `handlers.rs` translates key presses and `AppEvent` values into state changes.
- `ops.rs` schedules searches, prepares the package catalog, turns the selected row into an `Op`, and reports what the `Session` did with it.
- `state.rs` turns what `Session::restore` picked up into the starting tab and status line.
- `vim.rs` implements Unicode-aware cursor movement, Vim word and WORD motions, selection, deletion, and the two-key `dd` command. Its shared event handler owns text editing for the nixpkgs, Flakes, Installed, and NixOS fields; `handlers.rs` handles result navigation, tab actions, and refreshing results after edits.
- `nixos.rs` holds the NixOS tab: host and schema discovery on first visit, the pages pane, settings pages that read their values in one evaluation, the namespace tree, search, staged edits with their edit and review popups, epoch-guarded results, and invalidation after a rebuild. Applying queues one `SetOptions` op for the NixOS target.
- `nav.rs` handles wrapped row selection, tab movement, and settings entry.
- `theme.rs` defines the Ratatui styles for the six palettes named in `nixbox-config::THEMES`, with a test asserting the two lists match.
- `ui/` renders the shared bars, package search, flake search and detail panel, installed list, NixOS browser, build log, queue, and settings popup. The NixOS browser builds only the option rows on screen.

### `nixbox`

- `main.rs` picks the launcher or, with `native`, `native.rs`. The launcher runs `nix run` on the matching tagged flake release, forwarding every argument.
- `native.rs` parses only desktop configuration arguments, starts a multithreaded Tokio runtime for Nix work, builds a `Session` with `Escalation::Askpass` pointing at its own executable, and opens the window. Started by sudo as the askpass helper (`NIXBOX_ASKPASS` set), it shows the password prompt before parsing arguments. It never calls the CLI command crate or detects terminal invocations.

- `askpass.rs` is that prompt: it prints the password to stdout for sudo, or exits non-zero on cancel so the rebuild stops.
- `app.rs` owns `NixboxApp`, the window state. Searches and flake lookups run on the tokio runtime; gpui tasks await their join handles, debounce input, and discard stale results by epoch, as the TUI does. A gpui task feeds `BuildEvent`s to the `Session` and raises notifications when a rebuild ends.
- `options.rs` holds the Options page's state (`OptionsView`): the package and scope, the evaluated options, the selected option, and staged edits, plus the actions that load, stage, unset, discard, and apply them. Evaluations run on the tokio runtime and are cached per scope and package until a rebuild ends, as in the TUI.
- `nixos.rs` holds the separate `NixosView`: hosts, schema, the open view and its resolved sections, the namespace tree, search results, the values evaluated so far by path, staged edits, and lazy evaluation tasks. It aborts superseded Tokio jobs as well as rejecting stale results by epoch. Build completion and configuration-directory changes invalidate it. Applying queues one `SetOptions` op for the NixOS target, and its host selection never redirects package work. Edits to source files outside the application need explicit Reload.
- `model.rs` computes the Installed page's filtered sections and a search hit's installed scopes without gpui, so they are unit tested.
- `theme.rs` maps the theme names in `nixbox-config::THEMES` onto gpui-component: `default` follows the desktop appearance, the others are dark with the TUI palette's background and accent.
- `ui/` renders the horizontal top tabs, status line, and the nixpkgs, Flakes, Installed, Options, NixOS, Queue, Build, Version control, and Settings pages with GPUI Kit components, as flat lists separated by rules. `ui/nixos.rs` lays out the NixOS page with GPUI Kit's `Sidebar`, settings rows, a virtualized namespace tree beside the details, search results, a `StatusBar` with the staged edits, and a review `Sheet`; small windows fold the sidebar into a page menu and show full-width details. `ui/logo.rs` holds the brand logos, and `ui/cursor.rs` draws the Vim Normal block and Visual outline cursors over the filter inputs, whose own line caret serves Insert mode.

## Design constraints

- NixBox uses source-text heuristics instead of a full Nix parser for scanning user files, inserting imports, reading flake input names, and updating the root flake. Package and module eligibility comes from pure Nix evaluation of a locked GitHub revision. The mutation code rejects expressions it cannot handle safely, but conventional file structure is still required.
- Search consistency comes from the target's direct locked nixpkgs revision, not from a server-side index or notification system.
- State persistence is best effort. Settings and manifest failures return errors; queue-state save failures do not stop the TUI or the GUI.
- Nothing stops two front-ends running at once. Both would write `state.json` and the managed files, so running the TUI and the GUI side by side is not supported.
- Generated nixpkgs package sets use `BTreeSet`, and generated external-flake module and package mappings use `BTreeMap`, so output order is deterministic.
- The build log is bounded to 1,000 lines, live-search stdout to 50 MiB, catalog stdout to 256 MiB, search stderr retention to 64 KiB, package results to 200, and flake results to 20.

Dendritic source migration plans carry expected contents and proposed replacements. Managed-module conversion uses a separate previewable file transaction. Generated-flake input ownership lives in `wiring/generated.rs`, which edits a declarative module and regenerates the root through `write-flake`. `core/configurations.rs` is the shared target-selection interface for the CLI, GUI, and TUI.
