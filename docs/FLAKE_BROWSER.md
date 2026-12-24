# GitHub flake browser

## Purpose and requirements

The Flakes tab finds GitHub repositories with a root `flake.nix`, shows repository and evaluated flake properties, and can wire a NixOS or Home Manager module or a package output into the target configuration.

NixBox delegates authentication and API access to the GitHub CLI.

## Signing in

When no GitHub account is signed in, the Flakes tab offers to sign in instead of searching:

1. Press `Enter` in the terminal UI, or select **Sign in with your browser** in the desktop app.
2. NixBox shows a one-time code and opens `https://github.com/login/device`. Enter the code there.
3. Once GitHub authorizes it, the tab runs whatever query you had typed.

`Esc` (or **Cancel**) stops waiting. If no browser opens, such as over SSH, visit the address on any device. The CLI equivalent is `nixbox-cli flake login`, and signing in with `gh auth login` yourself works too: NixBox looks again each time you open the tab.

An expired or revoked token is noticed when GitHub refuses a request, and brings the same prompt back. Signing in also covers creating a remote from the VCS tab.

The Nix package exported by this repository wraps each installed executable with `curl`, `gh`, `git`, and `nix` on `PATH`, and `xdg-open` as a fallback for opening the browser. A Cargo installation relies on those commands already being available; without `gh` the tab says to install it.

## Search pipeline

After 250 ms without another input edit, NixBox runs GitHub code search through `gh api` and, at the same time, one `gh api graphql` request holding every repository search.

A query that names a repository, as `owner/repo`, `github:owner/repo`, or a `https://github.com/owner/repo` URL, makes that repository a candidate outright and ranks it above every other result. The remaining searches then use the bare repository name for repository search and scoring, and the `owner/repo` form for code search, so consumer flakes that take it as an input still contribute.

Code search looks for the user's query in files named `flake.nix` at repository root and asks GitHub for up to 20 text-match fragments. The GraphQL request runs up to four repository searches, all excluding archived repositories:

| Search | Query | Finds |
| --- | --- | --- |
| Flake | the query and the word `flake` in names, descriptions, or topics (20) | projects that call themselves flakes |
| Name | the query in repository names (20) | projects named after the query, which rarely mention flakes |
| Owner | `user:<query> nix` in names, descriptions, or topics (10) | the Nix repositories of an account named like the query, such as `catppuccin/nix` for `catppuccin` |
| Topic | `topic:<query>` (10) | repositories tagged with the query |

The owner search runs only when the query is a valid GitHub login, and the topic search only when it is a valid topic. The same request also looks up a named repository. Every user-supplied string travels as a GraphQL variable.

Text fragments are also scanned for `github:<owner>/<repository>` references whose name or owner matches the query. This lets consumer configurations point NixBox toward the upstream project flake, and counts how many of them use it. Branch or path suffixes after the first owner and repository segments are discarded.

Code-search hits and references arrive by name alone, so a second GraphQL request looks them up. For every repository, the searches and the lookup report its current name, stars, fork and archived state, whether `flake.nix` exists at the root of the default branch, and the default branch's `HEAD` commit. Candidates are keyed by that current name, so a reference to a renamed repository such as `LnL7/nix-darwin` merges into `nix-darwin/nix-darwin` instead of listing twice. Repositories without a root `flake.nix` are dropped before they cost an evaluation.

## OmniFlake fallback

When no result matches the query by repository name, owner, package or module, NixBox searches the [OmniFlake](https://github.com/fzakaria/omniflake) index by repository name and owner. The five closest matches that GitHub search has not already tried are looked up and evaluated like any other candidate. A search that GitHub answers never touches the index.

The index is downloaded with `curl` the first time it is needed, about 1.8 MB compressed. Only its `owner/repo` list is kept, in `nixbox/omniflake-repos.txt` under the user cache directory (about 450 KB), for a day. A stale list is used when a refresh fails. If there is none, the search returns GitHub's results and logs a warning. The download stops after 10 seconds. Nothing is held in memory between searches.

The index lists GitHub repositories, so it does not add flakes that are published only as tarballs or on other hosts.

## Ranking

A candidate's score is its relevance to the query plus its standing.

- **Relevance** compares the normalized query with the repository name: an exact name scores 500, a prefix 400, a substring 300. An owner named exactly like the query scores 350.
- **Standing** adds 80 points per tenfold increase in stars, 40 points for each consumer flake found taking it as an input (up to 5), and up to 20 points for code search's own order. Forks lose 400 and archived repositories 200, so a starless fork with the original's name ranks below it.

NixBox keeps the best 12 candidates by that score, holding back up to 4 of those places for code-search matches because a repository's name may say nothing about the outputs it exposes. It evaluates each at the commit GitHub reported, with a pure `nix eval`. Evaluation records top-level output names, derivation package attributes under `packages.<current-system>`, and named NixOS and Home Manager module attributes.

After evaluation, NixBox compares the query with every package attribute and named module, without its `nixosModules.`, `homeManagerModules.`, or `homeModules.` prefix. An exact name scores 400, a prefix 300, a substring 200, and a similar name 100: a query that contains the output name (`zen` for `zen-browser`) or a small typo (`ripgerp` for `ripgrep`). The `default` attribute never matches. Relevance becomes the higher of the repository's and the best output's, never their sum. A flake named after the query gains nothing from also exporting it, so a copy that exports `zen-browser` does not outrank the original flake that consumer configurations depend on, while a flake named otherwise is still found by its outputs.

A flake whose evaluation fails is dropped. A flake with no installable package or module is dropped too, unless the query names its repository outright or exactly; it then stays 2,000 points below, so every installable flake ranks above it.

Package ordering inside a flake is separate and is not changed by a match. It favors the `default` attribute, then exact, prefix, and substring matches, then the attribute name. The final result list is capped at 20, although at most 12 inspected candidates can reach it in the current implementation.

Normalization removes non-alphanumeric characters and lowercases the remaining text. A query for `zen-browser` can therefore match a repository named `zen_browser`.

## Evaluation and streaming

Nix fetches a flake's whole repository, and every input its outputs need, before it can report anything. A small project takes seconds on a warm cache; a large project, or a personal configuration that pulls in its own nixpkgs, can take minutes. A search therefore waits at most 20 seconds for each evaluation, and treats candidates differently by what they are:

- **Projects** are candidates the query points at: named outright, or matching by repository name or owner. One that outlasts the wait is listed with its outputs unknown, ranked by its initial score, and reads "Outputs load on open" (the GUI shows "Evaluating outputs" while the search is still running). Its evaluation keeps running, so the download is not thrown away.
- **Other code matches**, mostly personal configurations, are dropped when they outlast the wait, and their evaluation stops so it does not hold a slot that the next search needs.

Evaluations are shared by repository and commit across every search and detail view in the process. A later search, or selecting a row that reads "Outputs load on open", waits on the evaluation already running instead of starting another; selecting one waits until that evaluation finishes or reaches its 10-minute limit. A finished evaluation is cached for the rest of the process, and a failed one is forgotten so a later search retries it. An evaluation is kept, and so carries on with nothing waiting on it, once it outlasts the wait of a project search or a detail view. Any other evaluation stops once nothing waits on it, so a search superseded by further typing, or a selection left before its details arrive, takes its unfinished evaluation with it instead of leaving it to hold a slot. At most 12 `nix` processes run at once, any single evaluation stops after 10 minutes, and every one stops when the program exits. A background download therefore helps later searches in the same GUI or terminal UI session; separate CLI runs only share what Nix had already cached.

The GUI and terminal UI show results in two steps. As soon as GitHub answers, typically within a few seconds, the projects appear in their ranked places with their outputs unknown. Each row then settles as its evaluation finishes, code matches named otherwise join the list as they are evaluated, and flakes with nothing installable drop out. The selection follows its repository as rows move. The status line reads "so far, still evaluating" until the last evaluation settles. The CLI prints the final list.

## Detail inspection

Selecting a result fetches repository metadata and raw `flake.nix` while the evaluation runs, and never waits for one before the other. The GUI shows GitHub's part as soon as it answers, usually within a second or two: description, stars, archived state, default branch, last push date, topics, links to the repository and homepage, and detected inputs. The terminal UI and CLI wait for everything.

The evaluated outputs are grouped by family: packages for the current system (with package name and version), modules for the active target, modules for the other target, and other top-level outputs. Until they arrive the GUI says they are being evaluated, and if evaluation fails it shows the end of the error with a Retry button. Once they arrive, a result row that had been left without outputs is filled in. Rows drop the family prefix, so `packages.x86_64-linux.default` reads as `default` under "Packages for x86_64-linux"; the full path is still what gets installed. Modules for the other target are dimmed with a note to switch targets, and other outputs such as `devShells` or `apps` are listed by name only. The terminal UI scrolls long inventories with `PageUp` and `PageDown`; the GUI detail pane scrolls normally.

Input detection is textual: it reads identifier-like names from the first balanced block after `inputs`, so unusual input construction can be missed. Package and module detection comes from pure evaluation of the locked GitHub revision. Output labels combine those evaluated package and module results with top-level attribute names for `overlays`, `devShells`, `apps`, and `formatter`.

Search results and details remain in memory only. NixBox does not clone repositories or persist flake-browser results. The one thing kept on disk is the OmniFlake repository list described above.

## Output installation

In the terminal UI, pressing `Enter` on a flake with multiple compatible outputs opens an output picker. Use the arrow keys or `j` and `k` to select a full output path, `Enter` to install it, or `Esc` to close the picker. A flake with one compatible output installs directly. In the GUI, every installable row in the details panel has its own Install button, whose tooltip shows the full output path. A flake with exactly one compatible output also gets an install button in the panel header. With several, the arrow keys move a highlight through the installable rows and `Enter` installs the highlighted one. The CLI prints discovered paths with `nixbox-cli flake info <owner/repo>` (`available_outputs` and `installable_outputs` with `--json`); install one with `nixbox-cli flake add <owner/repo> --output '<path>'`. The path must be compatible with the active target: packages are available to both targets, `nixosModules` to NixOS, and `homeManagerModules` and `homeModules` to Home Manager. Package paths include the evaluated current system, such as `packages.x86_64-linux.default`.

Without `--output`, the CLI retains its automatic choice:

| Priority | Active target | Condition | Generated expression |
| --- | --- | --- | --- |
| 1 | Home Manager | The flake has packages for the current system. | The first ranked `inputs.<input>.packages.${pkgs.stdenv.hostPlatform.system}.<attribute>`, added to `home.packages`. |
| 2 | Home Manager | No packages, but evaluation finds a compatible module. | The default module when present, otherwise the first named module. |
| 1 | NixOS | Evaluation finds a compatible module. | The default module when present, otherwise the first named module. |
| 2 | NixOS | No compatible module, but the flake has packages for the current system. | The first ranked package, added to `environment.systemPackages`. |

Home Manager prefers packages because a Home Manager module installs nothing until its options are set, while a package in `home.packages` is usable after one rebuild. The first evaluated package is already sorted to favor the `default` attribute, then exact, prefix, and substring query matches.

The queued installer performs these mutations:

1. Read `<configuration-root>/flake.nix` and require the outputs function to bind the whole input set as `inputs`, written as `outputs = inputs@{ ... }:`, `outputs = { ... }@inputs:`, or `outputs = inputs:`.
2. Look for an existing root input whose URL is `github:<owner>/<repository>`, compared case-insensitively and ignoring any branch or query suffix. If one exists, its name is reused and `flake.nix` is left alone for this step.
3. Otherwise add a new input under a short name derived from the repository: a `.nix` suffix, a `-flake` suffix, and a `nix-flake-` or `flake-` prefix are dropped, so `0xc000022070/zen-browser-flake` becomes `zen-browser` and `numtide/llm-agents.nix` becomes `llm-agents`. When that name is taken by another repository, `<owner>-<name>` is used. When the root flake has a `nixpkgs` input, the new input follows it. The entry copies the indentation and blank-line spacing of the existing inputs, and both the `inputs = { ... };` block and root-level `inputs.<name>.url = ...;` layouts are supported.
4. Make `inputs` reachable from the target's modules:
	- NixOS: ensure `nixosSystem` has `specialArgs` that inherits `inputs`.
	- Home Manager with a standalone `homeManagerConfiguration`: ensure its `extraSpecialArgs` inherits `inputs`.
	- Home Manager as a NixOS module (`home-manager.nixosModules.home-manager`): ensure `nixosSystem` has `specialArgs` with `inputs`, then ensure `home-manager.extraSpecialArgs` inherits `inputs`, either in `flake.nix` or in the NixOS entry file (usually `configuration.nix`). When it is missing, it is added to the `home-manager = { ... };` block or next to `home-manager.users`, and `inputs` is added to that file's module arguments.
	An existing setting that lacks `inputs` gets `inherit inputs;` added to it. Settings bound to something other than a literal set are left alone.
5. Add the selected package to the target entry file's package list, or the selected module to its `imports` list, adding `inputs` to the file's arguments when needed.
6. Mark every touched file with `git add --intent-to-add` when it is inside a Git work tree.
7. Run the target rebuild through the normal queue.

For a configuration that wires `inputs` into Home Manager through the NixOS module and lists flake packages in `home.nix`, the result matches what a hand edit would produce. Installing `oxcl/nix-flake-helium-browser` adds this to `flake.nix`:

```nix
helium-browser = {
	url = "github:oxcl/nix-flake-helium-browser";
	inputs.nixpkgs.follows = "nixpkgs";
};
```

The target's main file then has this shape when one module and one package have been selected in separate operations:

```nix
{ inputs, pkgs, ... }:
{
	imports = [
		./hardware.nix
		inputs.some-module.homeManagerModules.default # github:owner/some-module
	];
	home.packages = with pkgs; [
		fd
		inputs.helium-browser.packages.${pkgs.stdenv.hostPlatform.system}.default # github:oxcl/nix-flake-helium-browser
	];
}
```

The trailing comment marks the line as NixBox's and records which repository it belongs to, so the input can be found again when the flake is removed. Keep it if you move the line. Multiple packages and multiple modules from one repository can coexist and can be removed individually from the Installed tab.

## Duplicate outputs

Installing a package that your target entry file already declares, through the same input, changes nothing: NixBox reports that the package is already declared and does not add a second copy. Because an existing input for the repository is always reused, the two declarations would name the same package anyway.

## Output removal

The Installed tab lists every flake output in the configuration and removes one at a time: see the Installed section of the user guide. Every dedicated line declaring the output is deleted from your entry file, whether NixBox or you wrote it.

`nixbox-cli flake remove <owner>/<repository>` drops all of the repository's lines from the generated module at once.

Either way, NixBox then removes the root input only when nothing else uses it: the input stays when the flake's outputs mention it, another input `follows` it, or any `.nix` file under the configuration root other than `flake.nix` still references `inputs.<input>`. An input you declared yourself and also use in `home.nix` therefore survives removal of the nixbox-managed copy.

## Required root-flake shape

Dendritic discovery starts from flake-parts and one literal import-tree. Named hosts, directly attached users, and standalone Home Manager outputs can be selected. Literal constructor aliases, inline root definitions, extra literal imports, and supported tree filters also work. Generated modules capture inputs lexically, so constructors can remain in feature files without global special arguments. Hand-maintained inputs are edited in the root. For `flake-file`, NixBox edits its own declarative input module and runs the generator, restoring the source and generated files on failure. See [Dendritic support](DENDRITIC_PLAN.md) for scope and unsupported layouts. The conventional shape below remains supported.

The text editor expects conventional literal text similar to:

```nix
{
	inputs = {
		nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
	};

	outputs = { self, nixpkgs, ... }@inputs: {
		nixosConfigurations.nixos = nixpkgs.lib.nixosSystem {
			specialArgs = { inherit inputs; };
			modules = [ ./configuration.nix ];
		};
	};
}
```

The installer reads the root attribute set of `flake.nix` with a small scanner that skips strings and comments, and searches for the literal constructor names `nixosSystem` and `homeManagerConfiguration`. It does not understand helper functions that move constructor arguments elsewhere. Commit the configuration before installation and inspect the diff afterward.

## Current limitations

- The Flakes tab has no uninstall key. Remove flake outputs from the Installed tab or with `nixbox-cli flake remove`.
- Only flake packages are picked up from your own entry files. Module imports you wrote yourself, such as `inputs.zen-browser.homeModules.twilight`, are not listed, because removing one usually leaves options behind that no longer exist.
- Only GitHub repositories are discoverable and installable in this tab.
- Only root `flake.nix` files qualify.
- Module inspection lists attributes under `nixosModules`, `homeManagerModules`, and `homeModules`; it does not evaluate each module's configuration options or guarantee it will work without further settings.
- `apps`, `devShells`, overlays, and formatters are shown as output categories but cannot be added to `home.packages`, `environment.systemPackages`, or module imports through this picker.
- Search and metadata use GitHub API quota from the authenticated `gh` account: one code search, which GitHub limits to 10 a minute, and two GraphQL requests per search. A search that falls back to OmniFlake makes one more GraphQL request.
- Package inspection evaluates only `packages.<current-system>` and rejects entries whose `type` is not `derivation`.
- A search ends once its slowest evaluation settles or the 20-second wait runs out, so an uncached search takes about 25 seconds in total even though the front-ends show results earlier. The OmniFlake fallback runs after that, adding its download and another evaluation wait. Candidates whose evaluation fails are omitted instead of reported individually.
- Root-flake mutation is not transactional and has no automatic backup or rollback.
