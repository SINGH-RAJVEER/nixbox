# Desktop GUI

The `nixbox` package installs `nixbox-gui`, a desktop window over the shared NixBox engine. It contains no CLI commands and does not install the terminal commands `nixbox` or `nixbox-cli`. Its settings and managed files are shared with the independently installed CLI and TUI.

Open Settings > Terminal applications for step-by-step flake installation commands for the terminal UI and CLI, with a copy button for each command. Nothing is installed automatically. See [Terminal applications](TERMINAL_APPS.md).

## Installing

The GUI is Linux only for now. Install it from the repository flake to get its native libraries and runtime wrapper without setting up a build environment:

```sh
nix profile install github:SINGH-RAJVEER/nixbox
```

The flake package includes a NixBox desktop entry and icon. NixOS and Home Manager installs expose it through their application menus, and a `nix profile` install exposes it in desktops that discover the profile's `share/applications` directory. The entry launches the wrapped GUI binary from its Nix store path.

You can also run it without installing it into your profile:

```sh
nix run github:SINGH-RAJVEER/nixbox
```

The crates.io package installs a small launcher that runs the matching tagged flake release. It needs Nix with flakes enabled and fetches or builds the GUI on first run, but it does not need graphics development libraries in your Cargo environment:

```sh
cargo install nixbox
nixbox-gui
```

To compile and run the native GUI from a checkout, use `just gui`. This command enters the pinned devenv shell automatically, including when invoked from an older shell. The native build needs `pkg-config` and the Wayland, X11, xkbcommon, Vulkan, fontconfig, and freetype development libraries; the repository's development shell supplies them.

The equivalent command is `devenv shell -- cargo run -p nixbox --features native`. Without `--features native`, Cargo builds the launcher for the tagged release, so it runs the published code rather than the checkout's code.

The flake packages, stable from 0.5.3 and Nightly, try the system graphics drivers first. If the renderer cannot initialize for the first window, NixBox starts again with Lavapipe, a CPU Vulkan driver built from the same nixpkgs as the GUI. Software rendering still requires a Wayland or X11 session and can be slower. To start directly in software mode, use:

```sh
nix run github:SINGH-RAJVEER/nixbox -- --software-rendering
```

Stable packages before 0.5.3 and ordinary Cargo builds lack the bundled driver. See [GUI startup troubleshooting](TROUBLESHOOTING.md#the-desktop-gui-does-not-open) for those builds.

To install it through your own flake, add `inputs.nixbox.url = "github:SINGH-RAJVEER/nixbox";` and include `nixbox.packages.${pkgs.stdenv.hostPlatform.system}.default` in `environment.systemPackages` or `home.packages`. Here `nixbox` is the input available in the enclosing `outputs` function. The package wraps the binary with `gh`, `git`, and `nix` on `PATH`, and the Vulkan loader, Wayland, xkbcommon, and X11 libraries on `LD_LIBRARY_PATH`.

## Pages

The GUI uses [GPUI Kit](https://gpui-kit.com/) components for tabs, buttons, inputs, and other controls. Tabs centered along the top of the window list the pages, with an underline marking the active tab. NixBox sits at the left of the same row and the current install target at the right. A round GTK-style close button sits eight pixels from the right edge, vertically centered in the header and quits NixBox like Ctrl-Q. Settings also has a Detect dendritic configurations switch that reloads configuration handling and output choices when no work is queued or staged. Settings can hide the close button for window managers that draw their own. In smaller windows, the tabs scroll horizontally. The tabs show icons and names by default; Settings switches them to icons only, which name themselves on hover, or names only. The Version control tab shows the Git or Jujutsu logo for the repository holding your configuration, or a branch icon when there is none. Queue shows the number of waiting operations, and Installed stays selected while a package's Options page is open. The status line at the bottom reports the last thing that happened, and shows the last failed rebuild until you dismiss it.

| Page | What it does |
| --- | --- |
| nixpkgs | Searches the package catalog for your locked nixpkgs revision, falling back to live `nix search` while the catalog is built. Each hit shows where it is already installed and has an Install button. A package the configuration would refuse, or one that failed a rebuild before on the same nixpkgs revision, opens a **Before installing** dialog first. |
| Flakes | Searches GitHub for flakes. Selecting a hit shows its GitHub details and inputs right away, then its outputs grouped by family (packages, modules for each target, other outputs) once Nix has evaluated them, which for a large repository can take minutes. Each output that fits the active target has an Install button; modules for the other target are dimmed. A flake with one compatible output can also be installed from the header button. When no GitHub account is signed in, the page offers to sign in through your browser instead; see [Signing in](FLAKE_BROWSER.md#signing-in). |
| Installed | Packages nixbox manages, flake outputs, and packages declared in your own config, with a filter. Managed packages and flake outputs can be removed; hand-declared packages can be migrated one at a time or all at once. Hovering a hand-declared package's Migrate button opens a bubble that migrates it to the other target instead, for example a font declared for Home Manager into the NixOS system packages. Options on a managed or hand-declared package opens its Options page. |
| Options | One package's module options, read from your configuration, with editors for the simple types. Staged changes are applied as one queued op. See [Package options](PACKAGE_OPTIONS.md). |
| NixOS | Settings pages that name common options in plain words, the changed settings, and the whole schema as a namespace tree, with one search across them. Simple values are staged, reviewed, and applied as one NixOS rebuild. |
| Queue | The running rebuild and every op waiting behind it. An op can be dropped before it runs, and Apply now restarts a queue left paused by a cancelled rebuild, or by a failed rebuild that offers recovery actions. Dismissing the failure in the status bar only clears it; the queue stays paused until Apply now. With [quick install](QUICK_INSTALL.md) on, a **Sync system** button appears while quick-installed changes wait for a rebuild. |
| Build | The output of the current or most recent rebuild, with a Cancel button while one runs and an Update system button otherwise. **Sync system** sits beside Update system while quick-installed changes wait for a rebuild. The Build tab shows a spinner while a rebuild runs, and a notification appears when it ends. After a rebuild failure NixBox recognises, **Recovery options** in the status bar lists the [recovery actions](REBUILD_FAILURES.md). |
| Version control | Changed files and their full diff beside an editable commit message, local commits, explicit pushes, and optional GitHub repository creation. |
| Settings | Grouped into sections separated by rules, each noting whether it is shared with the terminal UI and CLI or desktop-only. Nix configuration holds the configuration directory, host or output, install target, channel, dendritic detection, and the style for generated Nix code; Interface holds input mode and theme; Desktop window holds tab labels and the close button; then Privacy, Terminal applications, and Keyboard shortcuts, whose **Edit shortcuts** button opens the shortcut editor as a separate subpage, and Experimental, which holds [Quick install](QUICK_INSTALL.md) and Configuration migration. Lock notes appear only while a control is locked. Saved to `~/.config/nixbox/settings.json`. |

In **Settings → Experimental**, enable **Configuration migration**, then select **Preview and verify**. The tree lists the definitions and files for the selected install target. **Migrate and rebuild** becomes available after verification passes.

Zoom scales text and layout together, carries across theme changes, and resets when the GUI restarts.

## NixOS settings browser

Open **NixOS** to browse and change settings across the system without opening an installed package. The page has a sidebar, the open view, and a status bar.

The sidebar shows the NixOS logo, a Filters menu, Reload, the host menu, and the search field. Below them are the views: **Overview**, the System pages (General and region, Network, Desktop and login, Audio and devices, Graphics and power, Users and security, Boot and storage), the Software pages (Programs, Services, Virtualization, Nix and maintenance), and under Advanced, **Changed** and **All options**. A page's count is the number of edits staged on it.

Each settings page names common options in plain words, grouped into sections. A row shows the label, the option's documentation (the description its NixOS module declares, from the host's own nixpkgs, clamped to two lines until the row is selected, then in full), the option path, and a control: a switch for a boolean, a dropdown for an enumeration or a nullable boolean, and a text field for strings, numbers, and comma-separated string lists. Text fields appear in the selected row; press Enter to stage what you typed. Opening a page reads all of its values in one evaluation, at most 48; rows show a placeholder until the values arrive, and values already read are not evaluated again. A page lists only the settings the selected host declares, so options renamed or missing in a release drop out. Fields nested inside a submodule, such as `nix.settings.*`, cannot be read yet and are reached through search or All options.

A colored bar and tag mark settings that are staged, queued, or already set by nixbox. The undo button drops a staged edit, or stages removing nixbox's own value; setting a value back to the evaluated one drops its staged change too. A setting your own files define shows a warning with **Open source**, which opens the defining file; NixBox will not override it. Other settings that cannot be edited show their value read-only with a short reason: set by another module, declared read-only, a type without an editor, a withheld credential, a nested schema, or a value that could not be evaluated or is too large to edit here. Selecting a row also shows its default, example, and the files that define and declare it.

**Changed** lists every setting with a staged edit or an edit queued for the next NixOS rebuild. **All options** is a namespace tree over the whole schema, with each namespace's option count; a namespace holding a single option shows that option directly. Selecting an option opens it in the editor beside the tree together with its siblings under the same parent path, read in one evaluation. When an option also appears on a settings page, the editor links to it.

The search field matches settings' labels and descriptions first, then option paths and descriptions, with exact paths first. Results replace the view while the field has text, and show up to 200 options. Opening a setting goes to its page; opening an option goes to All options with the tree expanded to it. Ctrl-F focuses the search field.

The status bar names the host, configuration directory, and option count, with the staged count, **Update**, **Discard**, **Review**, and **Apply**. **Update** runs `nix flake update` on the configuration flake and then rebuilds the system, the same update as the Build page's **Update system** button, and opens the Build page. It is disabled while a rebuild runs, appears for read-only hosts too, and leaves staged edits staged. **Review** opens a sheet listing each staged change as its old and new value, with the settings it generates. **Apply** there, or in the status bar, queues every staged edit as one NixOS settings operation, written to `nixbox-system-settings.nix` and applied by the next NixOS rebuild. A switch or dropdown never applies a change by itself.

The Filters menu holds **Configured options only** and **Diagnostic options** for the tree and search, and the hardware controls: **Use this machine's hardware** for the selected host and **Show all hardware options**. Once linked, irrelevant CPU, GPU, Bluetooth, and supported battery-specific settings disappear from the tree, search, and editor groups. Configured and staged settings remain accessible; unknown detections stay visible. Switching hosts clears the link. See [Hardware-aware NixOS settings](HARDWARE_FILTERING.md) for detection coverage and host association.

Host names come from the configuration flake's `nixosConfigurations` outputs. The browser selects `nixos` when available, or the only host when there is one. Otherwise choose a host from the host menu, which is enabled when there is a choice. Editing is available only for the `nixos` host, the one nixbox's NixOS rebuild applies; other hosts open read-only, and the host menu and Overview say so. Choosing another host discards staged edits. The choice does not change the install target or the host used by existing package operations.

The schema includes disabled services and imported custom modules. Diagnostic options includes internal or hidden declarations. Values, defaults, examples, and definition locations are read separately from schema discovery. Unavailable values, null, nested templates, and withheld credential fields have different statuses. Previews limit nested depth, collection length, and long strings; sensitive attribute names are also withheld inside structured previews.

Nested schema entries describe fields such as `users.users.<name>.shell`, but concrete instance inspection is not available yet. Expansions deeper than four submodules and embedded full-system configurations have a partial marker instead of silently disappearing. Their declarations remain visible. Structured values, named instances, and writes for other hosts are later work; see the [implementation plan](NIXOS_SETTINGS_PLAN.md).

Reload discovers hosts and options again. Switching hosts cancels older evaluations, and stale results cannot replace the current values. The view, search, tree, values read, and staged state survive tab switches. A finished rebuild invalidates the schema, including failed or cancelled rebuilds; changing the configuration directory resets it. Source edits and lock changes made outside NixBox need an explicit Reload. In windows narrower than 900 pixels, the sidebar folds into a page menu above the content, and selecting an option in All options opens the editor as a full-width page with Back to options.

The nixpkgs results list fills the available space below the search box and scrolls through matches. Completed searches replace the displayed rows on the current page; clearing the search removes them.

Installing, removing, migrating, and applying option changes all queue an op. Ops for one target are written and rebuilt together; the other target's ops wait until that rebuild ends. After `nixbox-cli profile setup`, a target's package-only ops update its package profile instead of rebuilding, and the Build page says when the profile is not yet on PATH. This is the same `Session` the TUI uses, so the behavior described in [Managed files and package operations](MANAGED_FILES.md) applies unchanged.

## Build progress

The Build page groups the latest rebuild into preparation, configuration evaluation, downloads, builds, and activation. Each step shows its state, elapsed time, and expandable output. Downloads and builds can run together. The download step completes as soon as every path Nix expects has been fetched, even while builds continue. Counts, downloaded bytes, and determinate progress come from Nix's structured log; evaluation and activation show an indeterminate bar because Nix reports no completion count for them.

The current step opens automatically. Click a step to inspect its output or collapse it. Output follows the running step while it is open; inspecting an earlier step keeps that view in place. A failed rebuild opens the failed step and shows its error. Each step retains its latest 5,000 log lines. Cancel stops the rebuild process group.

## Keyboard

Settings has the same Normal/Vim input mode choice as the TUI. Normal mode types directly into search and filter fields. Vim starts those fields in Normal mode, with Insert and Visual modes shown in the status line. The cursor shape follows the mode: a block over the character in Normal mode, a line in Insert mode, and an outlined box around the moving end of the selection in Visual mode. Clicking a field or pressing Ctrl-F enters Insert mode; Esc returns to Normal. Other text fields, including option values, commit messages, paths, and shortcut editors, keep ordinary text editing.

| Default shortcut | Action |
| --- | --- |
| Tab / Shift-Tab, Ctrl-Tab / Ctrl-Shift-Tab | Next / previous page. Plain Tab traverses controls while editing other text fields. |
| Ctrl-S | Open Settings or return to the previous page. |
| Ctrl-R | Open version control. |
| Ctrl-F | Focus search/filter on nixpkgs, Flakes, Installed, Options, or NixOS; open nixpkgs search from other pages. |
| Up / Down, j / k in Vim Normal mode | Select a result, option, output choice, or queued operation. The selected row stays visible. |
| Enter | Install a search result or flake output, open an installed package's options, or focus an option value editor. |
| Delete, m, o, M in Installed | Remove the selected managed package/flake, migrate a declaration, migrate a declaration to the other target, or migrate all eligible declarations. Letter keys require Vim Normal mode or focus outside a text field; Delete edits text while typing. |
| Ctrl-W / w, Ctrl-U / u, Ctrl-Z / U, r in Options | Apply, unset, discard, or reload. Plain letters act in Vim Normal mode. |
| c in Build | Cancel the running build. |
| u in Build | Update flake inputs and rebuild the system. |
| s in Build or Queue | Sync system: rebuild the targets with quick-installed changes. |
| Ctrl-Enter / Delete in Queue | Apply the queue / drop its selected operation. |
| PageUp / PageDown | Scroll the installed list, flake details, options, queue, build log, or diff. |
| r, e, p, h in Version control | Refresh review, edit the commit message, edit the push branch/bookmark, or edit GitHub repository details. |
| Ctrl-Enter in Version control | Submit the commit, push, or remote-creation form selected with e, p, or h. The existing review and repository checks still apply. |
| g / j, Ctrl-B, Ctrl-V, Alt-Left / Alt-Right in Version control | Initialize Git/JJ when no repository exists, toggle the nixbox bookmark, show raw status, or pan the diff. |
| Ctrl-Q | Quit. Ctrl-C also quits outside text fields; inside them it copies. |
| Ctrl-+ / Ctrl-=, Ctrl--, Ctrl-0 | Zoom in, out, or reset, in 10% steps between 50% and 200%. |

Vim editing includes i/a/I/A for insertion, h/l and arrows for movement, w/b/e and W/B/E for word/WORD motions, 0/$ for the start/end, v for inclusive Visual selection, x or d for deleting that selection, c for changing it, x for deleting a character, D for deleting to the end, and dd for clearing the input. On the Options page, w applies staged changes in Normal mode and moves by word in Visual mode. Esc also clears the flake output highlight, returns from Options or Settings, or leaves another text field; it does not quit the GUI.

Edit any shortcut under **Settings > Keyboard shortcuts > Edit shortcuts**, a subpage of Settings; Esc or its **Settings** button returns to the main list. Separate alternatives with commas, such as `ctrl-f, f2`, and sequence keys with spaces, such as `d d`. Uppercase letters mean Shift. Clear a field to disable the action. Enter or **Apply** saves the binding immediately; **Reset** restores its default. Invalid keys and overlapping bindings are refused, including prefixes of another sequence. The status line explains the conflict. Page-specific actions take precedence over Vim motions, matching the TUI.

Bindings persist as `gui_shortcuts` overrides in `settings.json` and take effect without restarting. These overrides apply only to the GUI; `input_mode` is shared with the TUI.

## Optional usage data

Under **Settings > Privacy**, **Usage data** is the master switch. **App starts** defaults on for fresh installs, and **Rebuild outcomes** defaults off. Turn Usage data off to stop both categories. The master switch stays available during rebuilds and repository operations. The page shows the effective status and recipient. **Copy example report** copies a synthetic payload offline. See [Optional telemetry](TELEMETRY_PLAN.md).

## Configuration location

Settings shows the configuration directory nixbox edits and rebuilds. Type a path, where a leading `~` means your home directory, and press Enter or **Apply**, or pick a directory with **Browse**. **Use default** returns to `~/.config/nixos`. The directory must exist; NixBox warns when it has no `flake.nix`. Changing it reloads installed packages, flakes, and options from the new directory and restarts repository detection. It is refused while operations are queued or a rebuild runs, since those write to the current directory, and while [recovery](REBUILD_FAILURES.md) has packages held back or a package search running. Work saved in `state.json` for another configuration blocks it too, unless the new directory is that configuration: switching to it picks the work up as a restart would, and a saved queue stays paused until **Apply now**. When `NIXBOX_CONFIG_DIR` is set, it overrides the saved location and the field is read-only.

## Configuration repository

Open **Version control** in the top tabs to review the configuration repository. The header shows the repository's logo, backend, and root, with a **subdirectory** tag when the configuration is only part of a larger repository; hover the tag for what that limits. Below it is the result of the last repository command, or a warning while queued work blocks reviewing. The left side lists the changed files with their change kind and added and removed line counts, above the diff. Click a file to narrow the diff to it, and **All files** to return; the terminal button beside them adds the raw status output. Diff lines show old and new line numbers, are colored by kind, and scroll horizontally. Similar removed and added lines highlight the changed words using Delta token alignment. Unpaired lines, lines longer than 512 bytes, and blocks beyond the alignment limits keep their line colors without word highlighting. The right side has the commit message at the top and the commit, push, and GitHub remote controls at the bottom, so they stay visible however long the diff is. The message field grows with its text until it reaches the controls, then scrolls. Hover a disabled control to see why it is disabled. Git and JJ repositories are detected for the configuration directory. Colocated JJ takes priority over Git. If no repository exists, choose **Git** or **Jujutsu**, which is colocated with Git. Initialization does not commit or push.

**Refresh** shows the complete status, diff and commit message, including manual edits and untracked files that are not ignored. The message is suggested from the journal of successful configuration operations. Option values are omitted from that suggestion. The diff shows the actual file contents. You can edit the multiline message. Refresh keeps your edits, including a deliberately cleared message; a blank message cannot be reviewed or committed. Untouched generated messages follow updated suggestions. Editing while a refresh runs keeps the newer draft and requires another refresh. Editing the message after a review disables the commit until you refresh, so the committed message is always the reviewed one.

Read the review, then click **Commit**, which names the number of files and commits locally. The backend validates that the files, repository revision and operation journal still match that review before committing. A failed or stale commit requires a new explicit refresh. Nothing pushes automatically. Repository actions are blocked while operations are queued or a rebuild runs, including a paused queue. Configuration mutations are blocked while a repository command runs. Finish the queued work, or drop it, before reviewing again.

To push, enter an explicit local Git branch or JJ bookmark and click **Push to origin**. Only `origin` is used. For JJ, the optional **Advance the nixbox bookmark** checkbox fills in `nixbox` as the bookmark and creates or fast-forward advances only `nixbox` to the last nonempty committed change. Divergent history is refused. Pushes never force-update the remote.

If there is no origin, you can optionally create a GitHub repository with authenticated `gh`. Enter both an explicit owner and repository name, choose Private or Public, and click **Create**. Private is the default. This creates the remote and adds origin without pushing. Use the separate push control to publish a named branch or bookmark.

Git parent repositories are reviewed and committed only within the configuration directory; unrelated staged paths cause refusal. JJ parent repositories can be reviewed, but commit and push are refused because the working-copy commit is shared. GitHub repository creation requires a repository rooted at the configuration directory. Git, JJ and `gh` subprocesses run on background workers; results and errors appear on the Version control page. Opening this page refreshes the review when no writes are pending. Finishing a rebuild refreshes it while this page is open. Settings does not start repository commands. JJ must be on the GUI's `PATH`; the Nix package wrapper includes it.

## Themes

The GUI reads the same theme setting as the TUI. `default` follows your desktop's light or dark appearance, including changes while NixBox is open. The other themes (`dracula`, `gruvbox`, `nord`, `catppuccin`, `monokai`) use their own dark palettes throughout the window, including text, borders, lists, tabs, inputs, buttons, and scrollbars. Changing the theme in Settings applies it immediately and saves it for the next launch.


## System rebuilds and your password

A NixOS rebuild runs `sudo nixos-rebuild switch`, and a NixOS package profile update runs `sudo nix build --profile`. Both need your password. A desktop program has no terminal for sudo to ask on, so the GUI runs `sudo -A` with `SUDO_ASKPASS` pointing at its own executable, and sets `NIXBOX_ASKPASS=1` in the rebuild's environment. When sudo starts that executable to ask for a password, it sees the variable and shows a small password window instead of the main window. Authenticate passes the password to sudo; Cancel makes sudo fail, which ends the rebuild with an error.

The password goes only to sudo, through a pipe. The GUI never stores it. sudo's own credential caching still applies, so a second rebuild within sudo's timeout does not ask again.

sudo is setuid, so the loader strips `LD_LIBRARY_PATH` from the environment the password window inherits. The GUI copies it into `NIXBOX_LD_LIBRARY_PATH` for the rebuild, and the password window starts itself again with it restored, so it can load the same Vulkan and windowing libraries as the main window.

sudo stays the parent of `nixos-rebuild`, so Cancel on the Build page stops the whole process group, the same as in the TUI.

A Home Manager rebuild with no standalone `homeConfigurations` output falls back to `nixos-rebuild` and asks the same way.

## Limits

- Running the GUI and the TUI at the same time is not supported. Both write `state.json` and the managed files, and nothing coordinates them.
- `nixbox-gui` only opens the GUI. CLI commands belong to the separately installed `nixbox-cli` package and are invoked as `nixbox-cli`; the TUI package provides `nixbox`.
- The GUI is Linux only. On macOS the flake's default package remains the independently installed terminal UI; the GUI Cargo launcher does not fall back to another interface.
