# Troubleshooting

## Start with the supported environment

When a build, linker, Clippy, or dependency problem appears in a checkout, reproduce it with the pinned environment before changing source:

```sh
devenv shell -- cargo build --workspace
devenv shell -- just ci
```

If the command succeeds there and fails with plain Cargo, the host Rust toolchain or environment is the likely cause.

## Builds use too much memory

NixBox's flake packages build and compile tests with every core Nix allows through its `cores` setting, so a machine with little RAM per core can run out of memory. This applies to the GUI, TUI, and CLI on every supported build platform, including a remote builder. It also applies when the Cargo-installed launcher runs the matching flake release.

Choose a positive integer `buildJobs` to cap compiler jobs for the machine doing the build:

```nix
home.packages = [
	(nixbox.packages.${pkgs.stdenv.hostPlatform.system}.default.override {
		buildJobs = 2;
	})
];
```

With the overlay, use `pkgs.nixbox.override { buildJobs = 2; }`. The TUI and CLI packages accept the same override. The effective concurrency is the smaller of this ceiling and Nix's `cores` allowance.

The package ceiling does not limit other packages that Nix builds at the same time. Nix's `max-jobs` controls simultaneous package builds, and `cores` supplies the per-package allowance. Configure those for the build machine's RAM and workload. The launcher inherits these settings and does not replace them. A compiler job or linker can still use substantial memory, so a job limit is not a memory ceiling.

For direct Cargo installations, supply the standard Cargo job limit:

```sh
cargo install nixbox --features native --locked --jobs 2
cargo install nixbox-tui --locked --jobs 2
cargo install nixbox-cli --locked --jobs 2
```

The native GUI command requires graphics development libraries. The default `cargo install nixbox` builds a small launcher instead. Cargo uses every core unless `--jobs` or `CARGO_BUILD_JOBS` selects a lower concurrency.

Checkout builds use every core by default. An explicit `--jobs` or `CARGO_BUILD_JOBS` lowers that, including for the `just` recipes:

```sh
CARGO_BUILD_JOBS=1 devenv shell -- just ci
CARGO_BUILD_JOBS=2 devenv shell -- just gui
```

## Using the binary cache

The public cache at `https://nixbox.cachix.org` stores compiled Nix outputs so matching downstream installations can download them. Direct builds of this flake can accept its cache settings with `nix build --accept-flake-config .#nixbox-nightly`. Using NixBox as an input of another flake does not automatically enable its cache. For a NixOS configuration, add:

```nix
nix.settings = {
	extra-substituters = [ "https://nixbox.cachix.org" ];
	extra-trusted-public-keys = [ "nixbox.cachix.org-1:aAlStGW7Q18EIEW91Ql9Iebuu/MsyXC/WKg/TlOxn0A=" ];
};
```

Apply the NixOS configuration to configure the daemon for later builds. These extra settings retain existing caches and trusted keys. Downloads require no account or private token. CI uploads require the repository's `CACHIX_AUTH_TOKEN` secret; the public key above verifies downloads and cannot upload. A missing cache entry falls back to a local build. Crane's dependency outputs can still be reused locally after application edits even without a remote cache. Different nixpkgs, compiler, features, or package overrides can produce a different output and miss the cache. A standalone Home Manager configuration must configure cache trust on the machine's Nix daemon separately.

## Rust linker wrapper points to a missing Nix store path

An error such as `ld.lld: ... /nix/store/.../nix-support/ld-wrapper.sh: No such file or directory` means the active Rustup toolchain contains a linker wrapper tied to a Nix store path that no longer exists. It is not a Rust source or NixBox linker-flag error when the same build succeeds in devenv.

Use the repository toolchain immediately:

```sh
nix develop --command cargo run
```

or:

```sh
devenv shell
cargo run
```

Repairing plain Cargo usually requires reinstalling the affected Rustup toolchain after the current Nix-provided Rustup is active. Removing a toolchain is destructive, so inspect `rustup show active-toolchain` and preserve required components before doing it.

## Package catalog is unavailable

The status line includes the catalog error and says live search will be used. Check the target configuration root and lock structure:

```sh
test -f "${NIXBOX_CONFIG_DIR:-$HOME/.config/nixos}/flake.lock"
jq '.root, .nodes[.root].inputs.nixpkgs' "${NIXBOX_CONFIG_DIR:-$HOME/.config/nixos}/flake.lock"
```

The root must have a direct `nixpkgs` input whose locked node contains `type`, `owner`, `repo`, and `rev`. Only `github` and `gitlab` locked types are supported by the catalog builder. Other layouts fall back to the channel in settings.

To force a clean catalog rebuild, move the cache aside rather than deleting it immediately:

```sh
mv ~/.cache/nixbox/package-catalog.json ~/.cache/nixbox/package-catalog.json.backup
```

The next start will evaluate the full locked package set.

## Search is slow again

Check the status line. `Preparing package catalog` means NixBox is performing the one-time full evaluation or reloading the cache. `Package catalog unavailable; using live search` means every query starts `nix search` and inherits its variable latency.

Common causes are a changed `flake.lock`, a missing direct root nixpkgs input, an unsupported lock type, an unreadable cache directory, a catalog output larger than 256 MiB, or a Nix evaluation failure. Run the locked full search directly to expose the Nix error:

```sh
nix --quiet search --json --extra-experimental-features "nix-command flakes" <locked-flake-reference> '^' >/dev/null
```

Replace `<locked-flake-reference>` with the exact GitHub or GitLab revision from the error or lock file. Do not use the moving unstable branch when testing a catalog tied to a revision.

## Search results changed after a lock update

This is expected. NixBox invalidates the catalog when the exact locked nixpkgs revision changes. It postpones package installation until the replacement catalog is ready so a selected attribute comes from the same revision the target will evaluate.

## GitHub flake search fails

If the tab asks you to sign in, follow the prompt or run `nixbox-cli flake login`; see [Signing in](FLAKE_BROWSER.md#signing-in). A `GH_TOKEN` or `GITHUB_TOKEN` in the environment takes precedence over a sign-in, so unset a stale one first.

To check the GitHub CLI and authentication by hand:

```sh
command -v gh
gh auth status
gh api user --jq .login
```

The flake browser consumes GitHub code-search and GraphQL quota. API errors, insufficient scopes, rate limits, and network failures appear in the status line. Package search does not depend on `gh`.

## A known flake does not appear

Search for the repository by name, as `owner/repo`, `github:owner/repo`, or its GitHub URL; that ranks it first whatever else matches. The repository must have a readable `flake.nix` at the root of its default branch. NixBox evaluates only the 12 strongest GitHub candidates, at the commit GitHub reports. A flake that fails evaluation is dropped, and so is one exposing no derivation package for the current system and no NixOS or Home Manager module, unless the query names it outright or exactly. A project whose evaluation outlasts the 20-second search wait, meaning one named outright or matching the query by repository name or owner, is still listed as "Outputs load on open"; its download continues for the rest of the session, so searching again or selecting it finds it further along. Other repositories that slow are dropped. Repositories with only a nested flake are excluded. GitHub indexing delay can also prevent a recent file from appearing in code search, although repository search can still find the repository. See [Flake browser](FLAKE_BROWSER.md#ranking) for how results are ranked.

## Flake details show the wrong capabilities

NixBox uses a pure, locked `nix eval` expression to inspect top-level output names, derivation package attributes for the current system, and conventional default module attributes. Input names are still inferred from source text. An evaluation failure removes the repository from the results. Inspect the current-system packages when the result differs from expectation:

```sh
nix eval --json 'github:<owner>/<repository>#packages.<system>' --apply builtins.attrNames
```

## Flake installation says the root must bind `inputs`

The installer requires the outputs function to bind the full input set as `inputs`. Any of these forms work:

```nix
outputs = inputs@{ self, nixpkgs, ... }: { };
outputs = { self, nixpkgs, ... }@inputs: { };
outputs = inputs: { };
```

## Flake installation cannot find inputs or a constructor

The text editor looks for the root `inputs` set (either `inputs = { ... };` or root-level `inputs.<name>` bindings), then `homeManagerConfiguration` or `nixosSystem`. When Home Manager runs as a NixOS module, it also needs a `home-manager = { ... };` block or a `home-manager.users` line in the NixOS entry file to attach `extraSpecialArgs` to. Helper functions, inherited input sets, different constructor spellings, or arguments built in another file are outside the current installer. Do not reshape a working flake merely to satisfy automation unless the new structure is acceptable on its own. Add the input, special arguments, generated-module import, and module path manually instead.

## A Home Manager flake falls back to nixos-rebuild

NixBox evaluates whether the root flake has `homeConfigurations.<USER>`. Missing output, a username mismatch, or any evaluation failure returns false and selects `sudo nixos-rebuild switch`. Check the exported names:

```sh
nix eval --json .#homeConfigurations --apply builtins.attrNames
printf '%s\n' "$USER"
```

If Home Manager is intentionally integrated into `nixosConfigurations`, the fallback is correct.

## A changed file exists but the rebuild cannot see it

Git-backed flakes ignore untracked paths. NixBox runs `git add --intent-to-add` for changed generated and entry files, but that can fail if Git is missing, permissions block the index, or the path is outside the discovered work tree.

Inspect the target repository and add the file explicitly:

```sh
git -C ~/.config/nixos status --short
git -C ~/.config/nixos add --intent-to-add -- home.nix
```

Use the correct filename and configuration root for the active target.

## NixBox cannot edit the main file

NixBox adds packages, flake outputs and options to the target's main file, so the file must exist; NixBox reports an error rather than creating it. It also refuses a package list that is not written as a plain list, such as `home.packages = lib.mkAfter [ ... ];`, because a second binding would not evaluate. Rewrite it as `home.packages = [ ... ];`, or keep managing that list by hand:

```nix
{ pkgs, ... }:
{
	home.packages = [
		pkgs.fd
	];
}
```

The NixOS target uses `environment.systemPackages` the same way.

## An external package is marked inline and cannot migrate

NixBox detects packages in same-line lists but refuses to remove one token automatically. Put each package on its own line, restart NixBox or complete another successful rebuild to trigger a rescan, then migrate it:

```nix
home.packages = with pkgs; [
	ripgrep
	fd
];
```

Complex expressions remain unsupported even when moved to a dedicated line. Keep those expressions in a hand-written module.

## A rebuild failed but files still changed

This is expected under the current operation model. NixBox writes manifests and source migrations before starting the rebuild and keeps them when it fails. In the TUI or GUI, the **Undo** recovery action restores the files the failed batch changed. It is offered in the same session while the files still match what the batch wrote. Otherwise, inspect the configuration repository diff, correct the Nix error, and rebuild again. For unfree, insecure, broken, and unsupported packages, and for a managed package that fails to build, see [Rebuild failure recovery](REBUILD_FAILURES.md). If the change should be abandoned, restore the relevant files through version control rather than editing only the generated marker block.

## A cancelled or crashed operation returns after restart

An interrupted rebuild is stored in `~/.config/nixbox/state.json` and resumes because its file changes were already written. Cancelling through the Building tab clears the in-progress descriptor and pauses queued work. Killing the process externally may leave the descriptor, causing the next launch to retry.

Inspect the file if recovery does not match expectations:

```sh
jq . ~/.config/nixbox/state.json
```

Move it aside only after checking that the target files and system state are consistent:

```sh
mv ~/.config/nixbox/state.json ~/.config/nixbox/state.json.backup
```

## The terminal remains in raw mode

A hard kill can prevent terminal cleanup. Restore a usable shell with:

```sh
reset
```

If ordinary errors leave the terminal broken, that is a cleanup bug because `run()` is designed to restore raw mode and the alternate screen after the event loop returns.

## The desktop GUI does not open

The desktop GUI needs a running Wayland or X11 session. The flake packages, stable from 0.5.3 and Nightly, retry initial renderer failures once with bundled Lavapipe. If the system driver crashes during probing, start directly in software mode with `nix run github:SINGH-RAJVEER/nixbox -- --software-rendering`. Set `VK_LOADER_DEBUG=error,warn` to see Vulkan loader diagnostics.

If the Vulkan loader reports a missing `GLIBC_` version from Mesa or LLVM, the host graphics driver requires a newer glibc than the GUI is using. For an unpackaged development build, update the toolchain pin with `devenv update nixpkgs`, exit the old shell, and rebuild with `just gui`. Stable packages before 0.5.3 lack the bundled fallback; update to 0.5.3 or use the Nightly package. Keep each build on its own glibc.

## The GUI rebuild fails with a sudo error

A system rebuild from the GUI runs `sudo -A`, and sudo starts `nixbox` again to ask for the password. Pressing Cancel in that window makes sudo fail on purpose. If no password window appears at all, check that the `nixbox` executable is still at the path it was started from, and that your sudo configuration does not disable askpass.

## Increase logging

Run with a tracing filter:

```sh
RUST_LOG=debug nixbox
```

Tracing goes to stderr. The `nixbox` TUI and `nixbox-cli` CLI accept the same variable; without it, the CLI and terminal UI log warnings and the desktop GUI only errors. The Building tab separately shows rebuild stdout and stderr and retains only the newest 1,000 lines.
