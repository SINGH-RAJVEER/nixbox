# Quick install

Quick install makes package changes available without rebuilding the configuration. When it is on, adding or removing a package writes the change to the configuration as usual. Instead of rebuilding, NixBox then changes your own Nix profile with `nix profile`. The configuration is rebuilt later, when you choose **Sync system**.

The GUI, the TUI, and `nixbox-cli` behave the same way and share what they record, so a quick install made in one is synced by any of them.

Quick install is on by default. Turn it off, or back on, with the **Quick install** switch under Settings > Nix configuration in the GUI, the `Quick install` row of the TUI settings menu, or `nixbox-cli config set quick-install false`. The setting is saved as `quick_install` in `settings.json`. Settings saved before 0.6.0, including by nightly builds, are turned on once; a choice to turn it off afterwards is kept.

## What runs without a rebuild

Quick install covers only package changes:

- installing or removing a nixpkgs package
- installing or removing a flake package output

The queue still writes every op for the target at its front in one batch. A batch skips the rebuild only when every op in it is one of these package changes. A batch that also installs a flake module, sets options, migrates declarations, or sets up or tears down a package profile rebuilds as usual.

Targets in [profile mode](MANAGED_FILES.md#independent-package-profiles) are not affected, because package changes there already skip the configuration switch. VM builds are not affected either.

## Installing

After writing the configuration, NixBox runs this for a nixpkgs package:

```sh
nix profile add --priority 10 --inputs-from <configuration root> nixpkgs#<attr>
```

For a flake package, the installable is `<input>#<package>`, where `<input>` is the flake input name in your `flake.nix`, and NixBox runs `nix flake lock <configuration root>` first so that a new input is locked. `--inputs-from` resolves both through your configuration's `flake.lock`. The profile therefore gets the same nixpkgs revision and flake revisions that the next rebuild builds, and nixpkgs is usually already in the store.

The package goes into the invoking user's default profile (`~/.nix-profile`), without `sudo`, for both targets. A package installed this way for the NixOS target is on your own `PATH` straight away, but other users only get it after a sync.

Entries are added at priority 10, so they rank below nix's default of 5. When a later switch installs the same files into the same profile, as standalone Home Manager does, it wins without a file collision.

NixBox records each profile entry it adds in `state.json`. It compares `nix profile list --json` before and after each add to find the entry's name, and never touches entries it did not add.

## Removing

Removing a package always takes it out of the configuration. If NixBox added the package to your profile and it has not been synced yet, NixBox also runs `nix profile remove` on that entry. A package that the active configuration installed stays installed until the next sync, and the build log says so.

## Sync system

Targets whose configuration holds changes that no rebuild has activated yet are unsynced. While any target is unsynced:

- the GUI shows a **Sync system** button on the Build and Queue pages, and `s` on those pages runs it
- the TUI shows the Building tab, marked `(unsynced)`, and `s` on that tab runs a sync
- `nixbox-cli status` reports the target as waiting, and `nixbox-cli sync` runs a sync

A sync switches each unsynced target in turn, the same switch an ordinary package change would have run. Work queued during a sync runs first, and the sync then moves to the next unsynced target. A failed or cancelled rebuild stops the sync. Any successful configuration rebuild of a target syncs it, from any front-end, for example applying options, **Update system**, `nixbox-cli apply --configuration`, or `nixbox-cli update`.

After a switch succeeds, NixBox removes the profile entries it recorded for that target. The configuration's environment now provides those packages. If the removal fails, the switch still counts as successful and the log names the entries to remove by hand.

## Failures and recovery

If a profile change fails, for example for an unfree package that only the configuration allows, the configuration change stays written. The run reports how many profile changes failed, and the target stays unsynced, so **Sync system** brings in what the profile missed.

`state.json` keeps the unsynced targets and the recorded profile entries between launches. An interrupted quick install is not resumed: its target is already unsynced, and a sync covers it. Unsynced targets are tied to the configuration root, host, and user that wrote them: after you select another configuration, Sync system no longer offers them, so rebuild the original configuration to activate its changes. The recorded profile entries are kept for any selection, because they belong to your profile. `nixbox-cli resume` points to `nixbox-cli sync` when changes are waiting, and `nixbox-cli resume --discard` forgets both.

## Command line

With quick install on, `nixbox-cli install`, `nixbox-cli remove`, and the flake package commands take the same path as the GUI and TUI: they write the configuration, change your profile, and print the `nixbox-cli sync` command that rebuilds. Pass `--rebuild` to rebuild straight away for one command, for example in a script that needs the system switched when it returns. `--no-rebuild` still writes the configuration without touching the profile.

`nixbox-cli sync` rebuilds every unsynced target of the selected configuration, one at a time, and stops at the first failure. It accepts `--dry-run` and `--yes`, and asks first like other commands that rebuild.
