# Rebuild failure recovery

When a rebuild fails, NixBox reads the errors Nix printed and, for the failures it recognises, offers a way out: change the nixpkgs setting that refused a package, or rebuild without the package that broke the build and put it back afterwards.

Status: the classifier, the remedies, and the `Session` API are implemented in `nixbox-nix` and `nixbox-core`. The terminal UI, the desktop GUI, and the CLI do not offer the remedies yet; they still show the failure as plain text.

## Before a rebuild

- Before switching a flake configuration, NixBox dry-runs its build. This catches evaluation failures before anything is built or activated, and reports managed package derivations that need a local build. Set `preflight_eval` to `false` in `settings.json`, or run `nixbox-cli config set preflight-eval false`, to skip the dry run and the update check below.
- The store space check warns when the filesystem containing `/nix/store` has less than 2 GiB free.
- A full flake update checks the selected configurations against the new lock before switching. If a check fails, NixBox reports managed packages it can identify as refused or missing and restores the previous lock.

## Recognised failures

NixBox classifies the last `error:` paragraph of each error Nix reports during the rebuild. A derivation whose own builder failed is preferred over the derivations that only failed because a dependency did.

| Failure | Example message | Fix offered | Hold back offered |
| --- | --- | --- | --- |
| Unfree package | `Refusing to evaluate package 'discord-1.0.171' ... because it has an unfree license` | `nixpkgs.config.allowUnfree = true` | Yes |
| Insecure package | `Refusing to evaluate package 'olm-3.2.16' ... because it is marked as insecure` | Append the exact `name-version` to `nixpkgs.config.permittedInsecurePackages` | Yes |
| Broken package | `Refusing to evaluate package 'hello-2.12.3' ... because it has problems: - broken` | `nixpkgs.config.allowBroken = true` | Yes |
| Unsupported platform | `... because it is not available on the requested hostPlatform` | `nixpkgs.config.allowUnsupportedSystem = true` | Yes |
| Removed or renamed attribute | `python27 has been removed from the top-level package set; ...` | None; the message names the replacement | Yes |
| Undefined variable | `undefined variable 'notAPackage'` | None | Yes |
| Missing attribute | `attribute 'notAPackage' missing` | None | Yes |
| Build failure | `Cannot build '/nix/store/...-foo-1.0.drv'. Reason: builder failed with exit code 1` | None | Yes |
| Hash mismatch | `hash mismatch in fixed-output derivation '/nix/store/...-foo.drv'` | None | Yes |
| Unknown option | ``The option `programs.foo' does not exist`` | None | No |
| Syntax error | `syntax error, unexpected ';'` | None | No |
| Infinite recursion | `infinite recursion encountered` | None | No |
| File collision | `pkgs.buildEnv error: two given paths contain a conflicting subpath`, from inside the environment's builder | None | No |
| Home Manager file in the way | `Existing file '/home/me/.config/x' would be clobbered` | None | No |
| Network | `unable to download ...`, `Could not resolve host` | None | No |
| Disk full | `No space left on device` | None | No |

Anything else stays unclassified, and only the error text is shown.

## Fixing a refused package

A fix is a `SetOptions` op for the failed target, so it goes through the same settings module as the package options editor and rebuilds that target. The failed batch was already written to the manifest before its rebuild ran, so the fix does not run the original operations again.

Allowing a package is a blanket change: `allowUnfree`, `allowBroken`, and `allowUnsupportedSystem` apply to every package, not only the one that failed. Permitting an insecure package is per package and keeps every entry already in the list.

For a Home Manager target that uses the NixOS configuration's package set (`home-manager.useGlobalPkgs`), Home Manager ignores its own `nixpkgs.config` and prints a warning; its source marks this to become an evaluation error. The fix then has to be made on the NixOS target. NixBox does not detect this case yet.

## Holding a package back

Holding back is offered only when the failure names exactly one entry in NixBox's manifest for the failed target. Packages you declared by hand in your own files are never edited, and a name that matches several manifest entries is not offered.

Holding back:

1. Removes the package from the manifest and writes it.
2. Records it in `held_back` in `state.json`, so a restart does not lose it.
3. Rebuilds the target without it.
4. After a successful rebuild of that target, writes the package back into the manifest without rebuilding again.

The package is then declared again but not built. The next rebuild of that target hits the same error unless something changed, such as a nixpkgs update or a settings fix. If the rebuild without it fails too, the package stays held back, so another package can be held back for the same rebuild.

## Session API

- `Session::last_failure` is the classified failure of the last rebuild and the target it rebuilt. It is persisted next to `last_error` and cleared by a successful rebuild or `Session::dismiss_error`.
- `Session::remedies` lists what can be done about it, best first.
- `Session::apply_remedy` carries one out. Holding back refuses to run while another rebuild is in progress.
- `Session::held_back` lists the packages waiting to go back, and `Session::restore_held_back` writes them back without a rebuild.

## Next steps

- Offer the remedies in the TUI's failure popup and the GUI's error bar.
- Detect `useGlobalPkgs` and move Home Manager fixes to the NixOS target.
- Offer `allowUnfreePredicate` for a single package as an alternative to `allowUnfree`.
- Hold back hand-declared packages by commenting out their line in the user's file, restoring it after the rebuild.
- Show held-back packages in the queue.
