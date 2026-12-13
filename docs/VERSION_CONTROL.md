# Version control

NixBox can manage a Git or Jujutsu repository for the whole configuration directory. It includes manual edits and new files under that root, not only NixBox-generated modules. Ignored files are excluded. Initialization, commit, push, and GitHub repository creation are explicit actions; installing packages or rebuilding never publishes your configuration.

## Choose the configuration directory

Choose the configuration directory you want to version in GUI Settings, with `nixbox-cli config set config-dir <path>`, or with `NIXBOX_CONFIG_DIR`. By default it is `$XDG_CONFIG_HOME/nixos`, normally `~/.config/nixos`. Keep the main NixOS and Home Manager files inside it. The `/etc/nixos/configuration.nix` fallback and external main-file overrides are not included in a commit of another root. Pending journal entries for such files cause commit to refuse with an error.

Detection finds the nearest repository. A colocated JJ repository uses JJ controls. Git repositories in parent directories support config-only commits, but unrelated staged files must be unstaged first. JJ commits and pushes in parent repositories are refused; use a dedicated config repository instead. Initialization refuses to nest a new repository inside a detected one.

## Review and commit

Open the **Version control** tab in the GUI or the **VCS** tab in the TUI. `Ctrl-R` selects the TUI tab, and `Tab` / `Shift-Tab` cycles through it alongside the other tabs. Initialize with Git or colocated JJ if no repository exists. From the CLI, use Git or JJ directly for initialization, inspection, remotes, bookmarks, and pushing. NixBox exposes only `nixbox-cli commit`, with no `vcs` subcommand.

Both interactive clients review on refresh and show the changed files with their diff; select a file to narrow the diff. Review it before committing. The proposed message uses an action-specific subject for one operation, or the affected targets and operation count for several, followed by a numbered list in application order. Every applied package install, removal, migration, flake package or module change, and option set or unset appears individually. Repeated and reversed operations stay in the list. Versions, exact flake outputs, and targets are included; option values are omitted from both the message and journal. You can edit the message before approval. Manual-only changes use `nixbox: update configuration` because their operation history is unknown.

```text
nixbox: update NixOS configuration (4 operations)

Operations in application order:
1. Install package ripgrep version 15.2.0 for NixOS.
2. Set option programs.git.lfs.enable for NixOS.
3. Remove package ripgrep from NixOS.
4. Install package ripgrep version 15.2.0 for NixOS.
```

The list describes successful configuration writes, including writes followed by a failed or canceled rebuild. Queued changes, canceled edits, failed writes, and applies that change no files do not become journal entries. Package and option batches preserve their supplied order; the history reflects the order writes were applied, which can differ from queue insertion order when targets are batched. It is not a net semantic diff, so opposing operations remain visible. Legacy entries retain their original descriptions and available detail. See [Commit messages](COMMIT_MESSAGES.md) for the design and implementation references.

The backend rejects a blank message, an empty diff, or a review that no longer matches the files, revision, and journal. A successful app commit clears the reviewed journal even if a later push fails. Retry push separately; do not create another commit just to retry publication. Git HEAD and JJ's working change and parent set track the commit boundary; JJ snapshots alone do not reset history. An external commit reconciles the journal only when history advances and the whole configuration is clean, with all recorded paths inside the root. Partial commits, unrelated branches, rewritten history, and external paths retain uncertain records for review rather than silently dropping them. Journals from older releases have no boundary and are adopted without discarding their entries on the next successful write.

Git and JJ need your configured name and email. NixBox does not supply an identity or change your identity settings.

## Push or create origin

Push an explicit local Git branch or JJ bookmark to `origin`. There is no force-push action. For JJ, opt into **Create/advance nixbox bookmark** to create or fast-forward advance `nixbox` to the last committed change at `@-`. Without that opt-in, push uses the existing bookmark. Resolve divergent history outside NixBox before retrying.

If no origin exists, enter an explicit GitHub repository name and visibility. This action requires installed and authenticated `gh`, defaults to private, creates the GitHub repository, and adds origin. It neither commits nor pushes. If adding origin fails after creation, the GitHub repository remains; inspect it before retrying.

Review diffs can contain secrets, even though suggested messages omit option values. A private repository does not make committing credentials safe. Use ignore rules or move secrets outside the repository before approving a commit.

## Dependencies and limitations

Git controls require `git`; JJ controls require `jj`. GitHub creation alone requires `gh`. Nix packages include these executables in the wrapper path. Network authentication remains the user's responsibility.

Interactive clients run repository operations on workers and report errors in the version control tab. Subprocesses have no cancellation or timeout control. App mutations and commits share a journal lock, but external editors and VCS commands do not; avoid concurrent writes while committing. After a crash, inspect any `.lock` file under the journal directory before removing it.

See the [CLI reference](CLI.md), [TUI guide](USER_GUIDE.md), and [GUI guide](GUI.md) for individual controls.
