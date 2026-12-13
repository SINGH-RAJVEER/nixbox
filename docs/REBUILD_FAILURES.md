# Rebuild failure recovery

Open the **Building** tab and press the number next to a recovery action in the TUI. In the desktop app, choose **Recovery options** in the status bar. After a classified CLI rebuild failure, run `nixbox-cli resume --recovery` to list actions and `nixbox-cli resume --recovery 1` to apply the first one. Use the same configuration selection you used for the rebuild.

## Before a rebuild

- When installing a nixpkgs package into a flake configuration, NixBox checks its package metadata and tries to evaluate it with the selected package set. The interactive apps show refused packages and the settings they can apply before queueing the install. The CLI prints the same findings and accepts `nixbox-cli install --apply-package-fixes PACKAGE` to include the suggested settings.
- The NixOS and Home Manager option editors get their option names from the evaluated schema. Changes from outside the editors are checked by Nix during the pre-switch dry run.
- Before switching a flake configuration, NixBox dry-runs its build. This catches evaluation failures before anything is built or activated, and reports managed package derivations that need a local build. Set `preflight_eval` to `false` in `settings.json`, or run `nixbox-cli config set preflight-eval false`, to skip the dry run and the update check below. The store space check warns when the filesystem containing `/nix/store` has less than 2 GiB free.
- NixBox warns about existing paths at enabled Home Manager file targets. Home Manager decides which files can stay in place during activation.
- A full flake update checks the selected configurations against the new lock before switching. If a check fails, NixBox reports managed packages it can identify as refused or missing and restores the previous lock.

## Recognised failures

NixBox classifies the last `error:` paragraph of each error Nix reports during the rebuild. A derivation whose own builder failed is preferred over the derivations that only failed because a dependency did.

| Failure | Example message | Fix offered | Hold back offered |
| --- | --- | --- | --- |
| Unfree package | `Refusing to evaluate package 'discord-1.0.171' ... because it has an unfree license` | `nixpkgs.config.allowUnfree = true` | Yes |
| Insecure package | `Refusing to evaluate package 'olm-3.2.16' ... because it is marked as insecure` | Append the exact `name-version` to `nixpkgs.config.permittedInsecurePackages` | Yes |
| Broken package | `Refusing to evaluate package 'hello-2.12.3' ... because it has problems: - broken` | `nixpkgs.config.allowBroken = true` | Yes |
| Unsupported platform | `... because it is not available on the requested hostPlatform` | `nixpkgs.config.allowUnsupportedSystem = true` | Yes |
| Removed or renamed attribute | `python27 has been removed from the top-level package set; ...` | Replace it when the removal message names a replacement | Yes |
| Undefined variable | `undefined variable 'notAPackage'` | None | Yes |
| Missing attribute | `attribute 'notAPackage' missing` | None | Yes |
| Build failure | `Cannot build '/nix/store/...-foo-1.0.drv'. Reason: builder failed with exit code 1` | Pin to the last successful nixpkgs revision when available | Yes |
| Hash mismatch | `hash mismatch in fixed-output derivation '/nix/store/...-foo.drv'` | Pin to an earlier nixpkgs revision when available | Yes |
| Unknown option | ``The option `programs.foo' does not exist`` | None | No |
| Syntax error | `syntax error, unexpected ';'` | None | No |
| Infinite recursion | `infinite recursion encountered` | None | No |
| File collision | `pkgs.buildEnv error: two given paths contain a conflicting subpath`, from inside the environment's builder | Give one managed package priority | No |
| Home Manager file in the way | `Existing file '/home/me/.config/x' would be clobbered` | Back up the existing file with the `.nixbox-backup` suffix | No |
| Network | `unable to download ...`, `Could not resolve host` | Retry once after three seconds, then offer cache fallback | No |
| Disk full | `No space left on device` | Offer garbage collection of old generations, followed by a retry | No |

If a batch added several packages and the failure does not identify one, NixBox can test the batch in halves. Each step evaluates or builds the target without switching. NixBox restores the original manifest and verifies that leaving the final suspect out makes the check pass. You can then choose to rebuild without that package.

Profile builds and full updates are classified too. A recovery action that rebuilds runs a configuration rebuild after a failed profile build, since that switch also sets the profile, and runs the update again after a failed update. The automatic network retry repeats exactly the run that failed. After a failed update, Undo and batch diagnosis are not offered, because an update writes no batch.

Undo is available in the same session when NixBox has the files from before the failed batch and the current files still match what the batch wrote. Undo restores those files. If one cannot be written, the files already restored are put back as they were, so Undo changes all of them or none. If activation had already begun, restoring the files does not reverse activation side effects.

NixBox remembers named failures with the nixpkgs revision that produced them. The TUI and desktop warn when you select a package that previously failed on that revision.

Pins and priorities are written to a generated overrides module for the target, `nixbox-home-overrides.nix` or `nixbox-system-overrides.nix`, which NixBox creates on first use. See [Package overrides](MANAGED_FILES.md#package-overrides).

## Fixing a refused package

A fix is a `SetOptions` op for the failed target, so it goes through the same settings module as the package options editor and rebuilds that target. The failed batch was already written to the manifest before its rebuild ran, so the fix does not run the original operations again.

Allowing a package is a blanket change: `allowUnfree`, `allowBroken`, and `allowUnsupportedSystem` apply to every package, not only the one that failed. Permitting an insecure package is per package and keeps every entry already in the list.

For a Home Manager target that uses the NixOS configuration's package set (`home-manager.useGlobalPkgs`), Home Manager ignores its own `nixpkgs.config` and prints a warning; its source marks this to become an evaluation error. The fix then has to be made on the NixOS target. NixBox does not detect this case yet.

## Holding a package back

Holding back is offered only when the failure names exactly one entry in NixBox's manifest for the failed target. Packages you declared by hand in your own files are never edited, and a name that matches several manifest entries is not offered.

Holding back:

1. Records the package in `held_back` in `state.json`.
2. Removes it from the manifest and writes the manifest.
3. Rebuilds the target without it.
4. After a successful rebuild of that target, writes the package back into the manifest without rebuilding again.

The package is then declared again but not built. The next rebuild of that target hits the same error unless something changed, such as a nixpkgs update or a settings fix. If the rebuild without it fails too, the package stays held back, so another package can be held back for the same rebuild.

While packages are held back or a package search runs, NixBox refuses to select another configuration, change dendritic detection, or migrate the configuration, because only the configuration that left them out can put them back. Finish the rebuild on that configuration, or run `nixbox-cli resume --discard` with its selection, which writes the left-out packages back into their manifests before forgetting the saved work. Selecting the configuration that owns saved work is always allowed, and picks that work up.

## Session API

- `Session::last_failure` is the classified failure of the last rebuild and the target it rebuilt. It is persisted next to `last_error` and cleared by a successful rebuild, `Session::dismiss_error`, or selecting another configuration. It records whether the failed run was a configuration rebuild, a profile build, or a full update. It does not bind saved work to its configuration, so a failure on one host never blocks rebuilding another.
- `Session::remedies` lists what can be done about it, best first.
- `Session::apply_remedy` carries one out. Holding back refuses to run while another rebuild is in progress.
- `Session::held_back` lists the packages waiting to go back, and `Session::restore_held_back` writes them back without a rebuild.
- While `Session::remedies` is not empty, a failed rebuild, or a package search that names its culprit, does not drain the queue. `Session::restore` leaves a queue saved with a failure paused. Undo drains it after restoring the files; `Session::drain` resumes it otherwise, which the GUI's Apply now and the TUI's `a` in the Queue tab call. Dismissing the failure does not resume it.

## Limits

Recovery edits packages managed by NixBox. Hand-written declarations remain a manual edit. The package report and update guard require a recognizable flake configuration. A passing pre-switch check still leaves build and activation to Nix. The CLI can apply saved recovery actions. Its direct rebuild runner records classified failures without a batch snapshot, so undo and batch diagnosis are available through the interactive apps.
