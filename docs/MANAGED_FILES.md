# Managed files and package operations

## Ownership rule

Your main files are NixBox's working area. In a conventional configuration, Home Manager packages, flake outputs and package options go into the Home Manager main file (`home.nix` by default), and NixOS ones into the NixOS main file (`configuration.nix`). There is no separate package or settings module to keep in sync, and you can edit everything NixBox writes. The one exception is the generated [overrides module](#package-overrides), which holds package pins and priorities set by rebuild recovery.

NixBox reads the main file from disk before each edit. When it saves package or option changes or folds in legacy modules, it groups related options across the whole conventional module, including options you wrote by hand. A group appears where its first member appeared. Comments and value expressions travel with their bindings, so the order and indentation can change.

NixBox also edits `flake.nix` during flake installation. It does not create backups and does not roll changes back after a failed rebuild. Commit the configuration repository before a large migration or flake installation.

Conventional configurations keep package lists, options, profile wiring and Home Manager PATH wiring in the existing main files.

## Formatting

NixBox applies `nix_format` to generated modules and to the bodies of new inline profile and Home Manager PATH imports. The settings are:

- `indent`: `tabs` by default, or `spaces`.
- `indent_width`: 1 to 8 spaces per level, with a default of 4.
- `max_blank_lines`: 0 to 3 consecutive blank lines, with a default of 1.

The formatter uses the Nix syntax tree to set indentation, trim trailing whitespace, limit blank lines, and end generated files with one newline. It preserves the contents of multiline strings and block comments. If the result fails to parse or changes a significant token, NixBox keeps the original text.

Packages and settings inserted directly into an existing module follow that module's indentation. Changing the style applies on the next generated write or insertion. Existing inline imports stay as written, and startup migration uses the default style.

## Packages in the main file

In configuration mode, the default, Home Manager packages are the items of `home.packages` in the Home Manager main file:

```nix
{ pkgs, ... }:
{
	home = {
		username = "me";

		# Command-line tools
		packages = with pkgs; [
			ripgrep # search
			fd
		];
	};
}
```

NixOS packages are the items of `environment.systemPackages` in the NixOS main file. Every item NixBox recognises as a nixpkgs package counts as installed, whether NixBox or you added it: `pkgs.<attribute>`, or a bare attribute inside a `with pkgs;` list. Dotted attributes such as `python3Packages.black` work. Items NixBox does not recognise, such as `(pkgs.foo.override { ... })`, are left alone.

Installing appends one item at the end of the list, with the indentation of the list's last item: a bare name in a `with pkgs;` list, `pkgs.<attribute>` otherwise. A list written on one line gains the item on that line. When the file has no such list, NixBox adds `home.packages = [ ... ];` as the last binding of the module's outer attribute set, and adds `pkgs` to the module's arguments when it is missing. Removing deletes the item's line, or only the item when it shares its line with others. Removing the last package leaves an empty list.

NixBox refuses to edit a list it cannot see as a plain list, such as `home.packages = lib.mkAfter [ ... ];`, because a second `home.packages` binding would not evaluate. Rewrite it as `home.packages = [ ... ];` or manage it by hand. The main file must exist: NixBox reports an error instead of creating one.

The editor uses the Nix syntax tree to locate direct bindings in the module body. It edits individual list entries and leaves surrounding comments and expressions in place.

## Independent package profiles

`nixbox-cli profile setup` switches one target into profile mode, and `nixbox-cli profile teardown` switches it back. Nothing else changes a target's mode: installs, removals and `apply` keep whatever mode the main file is in. A main file that binds `nixbox.packages` is in profile mode; one that does not is in configuration mode. Keeping the mode in the main file rather than in `settings.json` means it travels with the configuration repository to other machines.

Setup moves every item of `home.packages` (or `environment.systemPackages`) into a new `nixbox.packages` list in the same file, leaving the original list empty, and imports a profile module:

```nix
{ pkgs, ... }:
{
	imports = [
		( /* nixbox:profile */ { ... }: { /* profile wiring */ })
	];
	home.packages = with pkgs; [
	];
	nixbox.packages = [
		pkgs.ripgrep # search
		pkgs.fd
	];
}
```

Packages you install afterwards go into `nixbox.packages`, and you can edit that list by hand like any other. Items of `home.packages` then show as external packages that can be migrated into the profile. The inline profile module holds the option declarations and activation wiring. It declares the `nixbox.packages` option and builds the list into one environment, `nixbox.profile`:

```nix
# Builds the `nixbox.packages` list set in your main file into its own profile.
{ config, lib, pkgs, ... }:
let
	profile = "${config.home.homeDirectory}/.local/state/nix/profiles/nixbox";
	nix = if (config.nix.package or null) != null then config.nix.package else pkgs.nix;
in
{
	options.nixbox = {
		packages = lib.mkOption { ... };
		profile = lib.mkOption { ... };
	};
	config = {
		nixbox.profile = pkgs.buildEnv {
			name = "nixbox-packages";
			paths = config.nixbox.packages;
			...
		};
		home.activation.nixboxProfile = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
			if [ "$(readlink -f ${lib.escapeShellArg profile})" != ${config.nixbox.profile} ]; then
				run mkdir -p ${lib.escapeShellArg (dirOf profile)}
				run ${nix}/bin/nix-env --profile ${lib.escapeShellArg profile} --set ${config.nixbox.profile}
			fi
		'';
		home.sessionPath = [ "${profile}/bin" ];
		xdg.systemDirs.data = [ "${profile}/share" ];
		programs.nushell.extraEnv = lib.mkIf config.programs.nushell.enable ''...'';
		home.file.".local/state/nixbox/profile-ready".text = profile;
	};
}
```

Package operations keep existing profile wiring. Teardown removes the marked inline import. If you edited its contents, teardown asks you to remove or relocate that code first.

The NixOS file has the same options. Its wiring is `environment.profiles`, a `system.activationScripts.nixboxProfile` entry with the same `readlink` guard, and `/etc/nixbox/profile-ready`. Flake packages share the same `nixbox.packages` list as nixpkgs packages, so they join the same environment.

| Target | Profile | Owner |
| --- | --- | --- |
| Home Manager | `~/.local/state/nix/profiles/nixbox` | You |
| NixOS | `/nix/var/nix/profiles/nixbox` | root, through `sudo` |

### Package changes

A package-only change runs `nix flake lock <configuration-root>` as you, so a build under sudo never rewrites `flake.lock` as root, and then builds the option itself into a new profile generation:

```sh
sudo nix build --no-link --profile /nix/var/nix/profiles/nixbox <configuration-root>#nixosConfigurations.nixos.config.nixbox.profile
nix build --no-link --profile ~/.local/state/nix/profiles/nixbox <configuration-root>#homeConfigurations.<USER>.config.nixbox.profile
nix build --no-link --profile ~/.local/state/nix/profiles/nixbox <configuration-root>#nixosConfigurations.nixos.config.home-manager.users.<USER>.nixbox.profile
```

The Home Manager attribute follows the same detection as the rebuild command: a standalone `homeConfigurations.<USER>` output, or Home Manager inside the `nixos` configuration. A missing configuration fails the build. A failed build leaves the previous generation active, and removing the last package builds an empty environment.

Installs, removals and flake packages update only the profile. Module installations, option changes, migrations, removal of a module or of a hand-declared flake package, setup and teardown rebuild the configuration. A batch containing any of them rebuilds once and builds nothing separately, because the rebuild sets the profile itself.

### Rebuilds set the profile

The activation script sets the profile to `nixbox.profile` whenever the profile points anywhere else. It runs on every rebuild and, on NixOS, at every boot. The package build and the rebuild use the same option, so they produce the same store path, and an ordinary rebuild leaves the profile alone. In return the configuration stays the source of truth:

- On a fresh machine, the first rebuild installs every package.
- `nixos-rebuild --rollback`, the boot menu, and `home-manager` generation switches restore the matching package set.
- After `nix flake update`, the rebuild moves the profile to the new nixpkgs.

`nixbox-cli profile rollback` and `--to` switch the profile's own generations with `nix-env`. That undo lasts until the next install, `apply`, rebuild or reboot: NixOS runs activation scripts at boot, and so does the Home Manager service when Home Manager runs inside NixOS. Each sets the profile from the generated file again.

### PATH and desktop entries

On NixOS, `environment.profiles` adds the profile to the PAM environment, which every shell and the desktop session inherit.

Home Manager's `home.sessionPath` only reaches shells that source `hm-session-vars.sh`, such as bash, zsh and fish, so the profile module also adds the profile to nushell's `env.nu`. When Home Manager runs inside NixOS, setup inserts a marked inline import into the NixOS main file:

```nix
# Puts the nixbox Home Manager profile on every user's PATH through PAM,
# which shells that skip Home Manager's session variables still read.
{ ... }:
{
	environment.profiles = [ "$HOME/.local/state/nix/profiles/nixbox" ];
}
```

Setup fails before writing anything when that NixOS main file is missing. Teardown removes the marked import from the system configuration.

Start a new login session after setup. `status` and `doctor` report one of four states: not set up, set up but not activated on this machine, activated but not on this process's PATH, or active. The check reads the profile-ready marker and the PATH of the running NixBox process, so a shell started before setup, `sudo`, or a desktop launcher can differ from a fresh login.

### Teardown

Teardown moves every item of `nixbox.packages` back into `home.packages` (or `environment.systemPackages`), deletes the `nixbox.packages` binding, removes the profile module and its import, and rebuilds. It refuses when `nixbox.packages` holds expressions it cannot move; move those by hand first. The profile and its generations stay on disk and off PATH. Delete them with `rm ~/.local/state/nix/profiles/nixbox*` or `sudo rm /nix/var/nix/profiles/nixbox*`, then collect garbage.

## Flake outputs in the main file

Outputs selected from external flake inputs also go into the main file, one line each. Packages join the target's package list, and modules join the module's `imports` list:

```nix
{ inputs, pkgs, ... }:
{
	imports = [
		./hardware.nix
		inputs.module.homeManagerModules.default # github:owner/module
	];
	home.packages = with pkgs; [
		fd
		inputs.package.packages.${pkgs.stdenv.hostPlatform.system}.default # github:owner/package
	];
}
```

The trailing `# github:<owner>/<repository>` comment marks a line as NixBox's and ties it to its repository, so the input can be found again when the output is removed. A flake package line without that comment is your own and is listed as declared by hand; migrating it adds the comment and changes nothing else. Keep the comment when you move such a line around. Input and package attribute names are quoted and escaped only when they are not plain Nix identifiers.

The input declarations stay in the root `flake.nix`. NixBox adds `inputs` (and `pkgs` for packages) to the main file's arguments the first time it writes a flake output, and never removes them. A one-line list that needs a commented line is split into one item per line first; NixBox refuses when that list holds expressions it cannot split. On the Home Manager target the Flakes tab enqueues a flake-package operation whenever the selected repository has packages, and on the NixOS target when it has no default module, using the first package from the evaluated and ranked package list.

### Upgrading existing configurations

Earlier releases kept packages, flake outputs and options in generated modules at the configuration root: `nixbox-home-packages.nix`, `nixbox-system-packages.nix`, `nixbox-home-settings.nix` and `nixbox-system-settings.nix`, with older `nixbox-home-flakes.nix` and `nixbox-system-flakes.nix` before them. When the shared engine starts in a conventional configuration, NixBox folds each of them into the target's main file. This runs in the CLI, TUI and GUI, including when opening the application or listing packages, and does not build or activate anything.

The fold adds every package, flake output and option the module held to the main file, keeping what the main file already declares. A module in profile mode moves its packages to `nixbox.packages` and gets the inline profile wiring. Legacy profile and Home Manager integration files are folded in the same operation when present. NixBox then removes literal imports of the old modules from the Nix files under the configuration root and both main files, including `modules = [ ... ]` lists in `flake.nix`, and deletes the modules. Repeated startup finds nothing left to fold.

Before writing, NixBox checks the old modules contain only code it generated and that their imports can be removed. Unexpected hand edits, incomplete markers, conflicting input names, string or computed imports, and imports through symlinked Nix files stop the upgrade with an error, and a missing main file stops it too. When a step fails, the main file and every import already edited are restored and the old modules stay in place. NixBox follows literal imports into sibling files and directory modules. If an external file still references a generated module, the error identifies the file. Move that import into a module under the root and retry. NixBox cannot safely rewrite files outside the copy it evaluates.

On the first startup with legacy files, NixBox evaluates the original and proposed trees for each affected target. A change to the build derivation, package set or a compared option stops the entire upgrade. If Nix cannot evaluate the configuration, for example because an input is unavailable, the files stay in place and startup retries next time. With [configuration migration](#configuration-migration) on, as it is by default, the TUI and GUI still open and show why the upgrade failed, and edits to the affected target are refused until it succeeds. `nixbox-cli` stops with the error, apart from `nixbox-cli config migrate`, which shows the plan. The current `nixbox-*-overrides.nix` modules keep their pins, priorities and imports.

When a migration creates `home.packages`, it uses `lib.mkBefore` to keep imported packages ahead of Home Manager's defaults. The list stays editable. If the evaluated order still changes, NixBox refuses the migration.

`just vm-test` runs the upgrade and CLI guests. The upgrade guest uses the packaged CLI, real Home Manager and NixOS modules, and a local flake fixture.

## Options in the main file

NixBox uses a dotted path until two options branch, then starts a set. It repeats this rule inside each group:

```nix
{ pkgs, ... }:
{
	home.packages = [ pkgs.git ];
	programs.git = {
		ignores = [ ".direnv" "*.swp" ];
		signing.format = "ssh";
	};
}
```

Removing `ignores` leaves `programs.git.signing.format = "ssh";`. Removing the last setting removes the empty group. Quoted path segments such as `"a.b"` count as one name. NixBox keeps trailing comments when it changes a value.

The [options panel](PACKAGE_OPTIONS.md#what-can-be-edited) reads supported literals from both dotted and nested bindings: `null`, booleans, integers, floats, strings and lists of strings. It escapes string interpolation when writing values. NixBox leaves expressions such as `lib.mkIf` intact and skips the contents of recursive sets, sets with `inherit` or dynamic keys, and modules inside lists. Options it cannot read back or that another file defines stay locked.

## Package overrides

Two [rebuild recovery](REBUILD_FAILURES.md) actions need more than a package list item. **Let `<package>` win the collision** gives one package priority over another that provides the same file. **Pin `<package>` to nixpkgs `<rev>`** takes a package from the last nixpkgs revision that built it while the current one fails. NixBox keeps both in a generated module per target, `nixbox-home-overrides.nix` or `nixbox-system-overrides.nix`, instead of the main file:

```nix
# Managed by nixbox. Do not edit by hand.
# nixbox:overrides {"priorities":["fd"],"pins":{"zed-editor":{"owner":"NixOS","repo":"nixpkgs","rev":"...","nar_hash":"..."}}}
{ lib, pkgs, ... }:
let
	pinned0 = import (builtins.fetchTree { type = "github"; owner = "NixOS"; repo = "nixpkgs"; rev = "..."; narHash = "..."; }) { system = pkgs.stdenv.hostPlatform.system; inherit (pkgs) config; };
in
{
	environment.systemPackages = [
		(lib.hiPrio pkgs.fd)
		pinned0.zed-editor
	];
}
```

This is a current generated file, not a legacy module. The [startup fold](#upgrading-existing-configurations) and [configuration migration](#configuration-migration) never fold or delete it, and they leave its import in place. NixBox reads it back from the JSON on the marker line and rewrites the whole file on every change, so do not edit it by hand.

- A package given priority stays in the main file's package list; the module only adds `lib.hiPrio`. A pinned package leaves the package list while it is pinned and still shows as managed in the Installed tab.
- The file is created the first time either action runs. In a conventional configuration it sits at the configuration root, and NixBox adds its import to the target's main file. In a dendritic layout it is a classed module in the selected output's generated `nixbox/` directory, which import-tree loads, so `flake.nix` is not edited.
- `nixbox-cli config migrate-dendritic` refuses to adopt legacy modules while a root-level overrides module exists, because the converted output would read an empty native module while the old one stays imported. Delete the module and its import line, convert, then apply those recovery actions again. An overrides module already in the native `nixbox/` directory does not block it.
- Removing a package also drops its pin or priority. The module stays in place, with an empty list, once nothing is left in it. To remove an empty module, delete the file, and in a conventional configuration its import line in the main file, then rebuild.

## Dendritic layouts and imports

For dendritic configurations, NixBox edits the existing classed module of the selected output or user. Shared and computed modules are read-only until there is a unique literal module to edit. Input declarations live in the root flake or in its existing flake-file input set. Preview legacy adoption with `nixbox-cli config migrate-dendritic --dry-run --json`. See [Dendritic support](DENDRITIC_PLAN.md).

Conventional profile setup and Home Manager PATH wiring append marked inline imports to the appropriate existing files. Repeating setup keeps the existing entries.

## Git visibility

Nix flakes ignore untracked files in a Git work tree. After mutation, NixBox checks whether each changed path is inside Git and runs this equivalent command:

```sh
git -C <parent-directory> add --intent-to-add -- <path>
```

This does not commit the file or stage its full contents. It makes a newly generated path visible to flake evaluation. Failure is recorded as a warning in the build log. Outside a Git work tree, the step is skipped. A colocated Jujutsu repository normally exposes the Git work tree needed by this check, but NixBox invokes `git`, not `jj`.

## Installing a package

Pressing `Enter` in package search performs these checks before queuing work:

1. If a local catalog exists, verify that it still matches `flake.lock`. A mismatch starts catalog refresh and postpones installation.
2. Require a selected result.
3. Reject a package already managed or already queued for the selected target.
4. In a flake configuration, check the package against the target's nixpkgs settings. A package that would be refused, or that failed a rebuild before on the same nixpkgs revision, opens a **Before installing** dialog: install anyway, apply the suggested setting with the install when there is one, or cancel.
5. Append an `Install` operation to the queue and persist recovery state.

When the queue drains, NixBox reads the main file again, adds the package to its package list, marks changed paths for Git visibility, and starts a rebuild, or a profile build for a target in profile mode. A build already in progress leaves the new operation queued.

## Removing a package

The Installed tab allows removal only for packages in the target's package list. NixBox rejects direct removal of an external declaration, such as one in `fonts.packages` or another file, and asks the user to migrate it first. A queued uninstall removes every item naming the package from the list and rebuilds the target or its profile. Removing the last package leaves an empty list in place.

## External-package scanning

On startup and after successful rebuilds, NixBox scans the configured Home Manager and NixOS entry files. Packages in the target's own package list, `home.packages` or `environment.systemPackages`, or `nixbox.packages` in profile mode, are installed packages, not external ones; every other package list counts as external. It searches assignment lists whose final attribute segment ends in `Packages`, `packages`, `Portals`, `portals`, `Themes`, or `themes`. Lists containing `with pkgs;` also qualify when their attribute falls within the selected target scope. Names containing `exclude` or `disable` are rejected.

Home Manager scanning accepts `home.*` attributes and a bare `packages` attribute. NixOS scanning rejects `home.*` attributes and accepts other package-like paths such as `environment.systemPackages`, `fonts.packages`, `xdg.portal.extraPortals`, and `hardware.graphics.extraPackages`.

The scanner accepts `pkgs.<attribute>` tokens and bare tokens inside `with pkgs;` lists. Dotted attributes are supported. It rejects strings, function calls, nested lists, interpolations, `inputs.*`, `self.*`, invalid Nix identifiers, and entries with extra tokens on the same dedicated line.

Same-line declarations such as `[ pkgs.git pkgs.curl ]` are detected for display but marked non-migratable because deleting one token without a parser could damage the expression. Dedicated one-token lines at the outer list depth are migratable.

The scanner strips text after `#` as a comment without parsing string context. A `#` inside a quoted string can therefore confuse detection, although string expressions are rejected as package entries.

## Migrating external packages

Migration rescans the source file, removes every dedicated line associated with the requested package names, adds the names to the target's package list, and rebuilds. The remover preserves all other lines and whether the file ended with a newline.

Migration is not transactional across the source file and the main file. If removing source lines succeeds and a later write or rebuild fails, the files remain in their latest state. Use version control as the rollback mechanism.

Flake-package migration of a dedicated line already in the target's package list adds the `# github:<owner>/<repository>` comment to it. In profile mode, the line moves from `home.packages` into `nixbox.packages`. It preserves the root input and other outputs. Inline entries, non-GitHub inputs, and hand-declared module imports are not migrated automatically. If a write fails between these steps, inspect both files before retrying.

Migrating to the other target removes the dedicated lines from the source target's main file and adds the names to the other target's package list, in one operation that belongs to the destination. NixBox refuses the move when the destination has no main file, so a Home Manager-only machine never loses a declaration to a NixOS target it does not have. The GUI bubble and the TUI `o` hint only appear when the other target exists. Only the destination rebuilds. The source target keeps the package installed until its next rebuild, which picks up the removed lines.

`M` queues separate Home Manager and NixOS migration operations. Queue batching produces at most one rebuild per affected target for that migration run.

## Configuration migration

**Configuration migration** is on by default. Open it from the TUI or GUI settings, or run `nixbox-cli config migrate`. The preview shows which declarations NixBox can edit and which expressions it preserves. A configuration with no legacy modules still gets a write plan when any module it imports can be nested.

The legacy migration brings supported NixBox package and settings declarations into the existing target configuration. It also removes obsolete imports and generated files. NixBox compares the resulting evaluation with the original before making changes. A changed build derivation, package set, or compared option blocks the migration. This can happen if folding a list changes its order. If converting an option value raises an evaluation error that cannot be caught, the preview says so and compares only the derivation and packages.

The migration also nests the whole configuration. Starting from the target's main file, it follows literal `imports` paths that stay inside the configuration root. In each module it reaches, options that share a prefix are grouped into one attribute set, and a prefix with a single child stays a dotted path. Comments stay with their bindings. Multi-line values move with their binding's new depth. Flat lines such as `boot.tmp.cleanOnBoot = true;` join an existing `boot = { ... };` block. `flake.nix`, `hardware-configuration.nix` and NixBox's generated `nixbox-*.nix` modules are left as they are. The preview lists every module it cannot nest under **Not nested**, with the reason. This includes recursive sets and modules with explicit `config` or `options` bindings. Nesting changes no definitions, so a nesting-only plan must evaluate to the identical derivation before it is written. Each target is planned separately, so switch the target to nest the modules the other target imports.

CLI writes require `--yes`. Add `--verify` to compare evaluations during a dry run and `--no-eval` to skip option-type discovery in the preview. Run `nixbox-cli apply` to activate after a CLI migration. **Migrate and rebuild** starts activation in the TUI and GUI.

## Queue and recovery

Each queued operation records its target. `drain_queue` takes the target of the first item, extracts every queued operation for that target, applies them in order, and starts one rebuild if at least one file mutation succeeded. It leaves operations for the other target in the queue.

Before a rebuild starts, NixBox stores the active target, label and activation in `state.json`: `packages` for a profile build, `configuration` for a rebuild. Records without one, and the `packages-and-configuration` value an unreleased build wrote, mean a rebuild. The configuration files have already been written at this point. On restart, an in-progress descriptor causes NixBox to run the same activation again before draining the pending queue. If there is no interrupted rebuild, queued operations resume immediately, unless a failed rebuild was saved with them.

Successful rebuilds clear the previous error, rescan external packages, persist state, and continue the queue. Failed rebuilds keep the changed files and save the error. When NixBox has [recovery actions](REBUILD_FAILURES.md) for the failure, pending operations stay paused so a fix runs before them; otherwise the queue continues. Undo, Apply now in the GUI, `a` in the TUI Queue tab, and queueing another operation resume it. Dismissing the error in the GUI only clears it. A restart does not resume a queue saved with a failure either, because the batch Undo needs is kept only in memory, so a restart cannot tell which failures paused the queue. Cancellation clears the active rebuild descriptor but leaves pending operations paused.

## Rebuild command selection

For the NixOS target, NixBox runs:

```sh
sudo nixos-rebuild switch --flake <configuration-root>#nixos
```

For the Home Manager target, NixBox first evaluates whether the root flake exports `homeConfigurations.<USER>`. If it does, NixBox uses an installed `home-manager` executable when available:

```sh
home-manager switch --flake <configuration-root>#<USER>
```

If `home-manager` is not found in common Nix profiles, NixBox falls back to:

```sh
nix run nixpkgs#home-manager -- switch --flake <configuration-root>#<USER>
```

If no standalone Home Manager output exists or the detection evaluation fails, NixBox assumes Home Manager is integrated as a NixOS module and uses the NixOS rebuild command.

Executable discovery checks `/run/wrappers/bin`, the user's Nix profile, the per-user system profile, the current system profile, and the default Nix profile before falling back to `PATH`.

## Build output and cancellation

The child process runs in a new Unix process group so wrapper programs and their descendants can be cancelled together. Separate tasks read newline-delimited stdout and stderr and send both streams to the TUI. Blank lines are retained because the build reader trims only line endings. The UI keeps the newest 1,000 lines.

Cancellation sends `SIGTERM` to the negative process-group ID. After three seconds it sends `SIGKILL` and reaps the child. This implementation depends on Unix process-group APIs and is not portable to native Windows.
