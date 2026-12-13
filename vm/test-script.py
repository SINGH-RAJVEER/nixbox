# Driven by vm/test.nix against the VM that vm/host.nix describes.
#
# The test VM has no network, so everything here is scoped to what works
# offline. `nixbox-cli search` counts: it resolves against the nixpkgs pinned
# into the guest registry. A real rebuild does not — it needs a substituter
# for anything outside the system closure — so it belongs in the interactive
# VM (`just vm`) rather than here.

import json

start_all()
machine.wait_for_unit("multi-user.target")


def nixbox(args: str) -> str:
	return machine.succeed("su -l tester -c 'nixbox-cli " + args + "'")


def nixbox_fails(args: str) -> str:
	return machine.fail("su -l tester -c 'nixbox-cli " + args + "'")


def main_config() -> str:
	return machine.succeed("cat /home/tester/.config/nixos/configuration.nix")


def declared_in_main_config() -> str:
	# Comments in the seeded file mention the package by name, so only the
	# code is meaningful when asking what is still declared.
	lines = main_config().splitlines()
	return "\n".join(line for line in lines if not line.lstrip().startswith("#"))


def declares(name: str) -> bool:
	# NixBox edits the main file itself, so its packages are what it declares.
	for line in declared_in_main_config().splitlines():
		token = line.split("#", 1)[0].strip()
		if token in (name, f"pkgs.{name}"):
			return True
	return False


with subtest("the testbed was seeded"):
	machine.succeed("test -d /home/tester/.config/nixos/.git")
	machine.succeed("test -f /home/tester/.config/nixos/flake.nix")
	machine.succeed("test -f /home/tester/.config/nixos/guest.nix")

with subtest("status reports the seeded configuration"):
	status = nixbox("status")
	assert "nixos" in status, status
	assert "/home/tester/.config/nixos" in status, status

with subtest("doctor passes on a well-formed testbed"):
	doctor = nixbox("doctor")
	assert "fail" not in doctor, doctor

with subtest("the hand-declared package is managed in place"):
	assert declares("hello"), main_config()
	assert "nixbox-" not in declared_in_main_config(), main_config()
	machine.fail("test -e /home/tester/.config/nixos/nixbox-system-packages.nix")

with subtest("list reports the main file's packages, as text and as json"):
	assert "hello" in nixbox("list")
	parsed = machine.succeed("su -l tester -c 'nixbox-cli list --json' | jq -r '.[0].name'")
	assert parsed.strip() == "hello", parsed

with subtest("a change without a terminal needs --yes"):
	nixbox_fails("remove hello --no-rebuild < /dev/null")
	assert "hello" in nixbox("list")

with subtest("a dry run writes nothing"):
	nixbox("remove hello --no-rebuild --dry-run")
	assert "hello" in nixbox("list")

with subtest("remove drops it again"):
	nixbox("remove hello --no-rebuild --yes")
	assert not declares("hello"), main_config()

with subtest("removing something nixbox does not manage is an error"):
	nixbox_fails("remove nosuchpackage --no-rebuild --yes")

with subtest("a hand edit to the main file is kept by the next change"):
	nixbox("config set channel flake:nixpkgs")
	machine.succeed(
		"sed -i 's/^\\(\\s*\\)environment.systemPackages = with pkgs; \\[$/&\\n\\1\\tjq # added by hand/' "
		+ "/home/tester/.config/nixos/configuration.nix"
	)
	assert declares("jq"), main_config()
	nixbox("install hello --no-rebuild --yes")
	assert declares("jq") and declares("hello"), main_config()
	assert "jq # added by hand" in main_config(), main_config()
	nixbox("remove hello jq --no-rebuild --yes")
	assert not declares("jq") and not declares("hello"), main_config()

with subtest("settings round-trip through the config command"):
	nixbox("config set channel nixpkgs-unstable")
	assert nixbox("config get channel").strip() == "nixpkgs-unstable"
	nixbox_fails("config set theme nosuchtheme")

with subtest("completions are generated for a real shell"):
	assert "_nixbox__cli()" in nixbox("completions bash")

with subtest("search resolves against the nixpkgs pinned into the registry"):
	nixbox("config set channel flake:nixpkgs")
	assert "hello" in nixbox("search hello")

with subtest("install resolves a name and declares it"):
	nixbox("install hello --no-rebuild --yes")
	assert declares("hello"), main_config()
	assert "hello" in nixbox("list")
	nixbox("remove hello --no-rebuild --yes")

# Shaped exactly as the TUI writes it: `nixbox-core::Op` is serialized
# verbatim, so this doubles as a check that the on-disk format has not moved.
QUEUED_STATE = """{
  "pending_queue": [
    {
      "Install": {
        "hit": {
          "attr": "hello",
          "pname": "hello",
          "version": "2.12.2",
          "description": "greeting"
        },
        "scope": "nixos-system"
      }
    }
  ],
  "in_progress": null,
  "last_error": null
}"""

with subtest("resume is a no-op with nothing saved"):
	# Progress goes to stderr, so it has to be folded in to be asserted on.
	assert "Nothing to resume" in nixbox("resume 2>&1")

with subtest("resume applies a queue the TUI could have left behind"):
	machine.succeed(
		"su -l tester -c 'cat > ~/.config/nixbox/state.json' <<'JSON'\n"
		+ QUEUED_STATE
		+ "\nJSON\n"
	)
	nixbox("resume --no-rebuild --yes")
	assert declares("hello"), main_config()
	# Applied work is dropped, so a second resume has nothing to do.
	machine.fail("test -f /home/tester/.config/nixbox/state.json")
	nixbox("remove hello --no-rebuild --yes")

with subtest("the separately installed CLI owns terminal commands"):
	# Both binaries are on PATH, so this compares them on one machine rather
	# than assuming the independently installed interfaces include commands.
	cli = machine.succeed("su -l tester -c 'nixbox-cli --help'")
	assert "Usage: nixbox-cli" in cli, cli
	assert "Usage: nb " in machine.succeed("su -l tester -c 'nb'")
	assert "no user interface" in cli, cli
	# A bare invocation shows help instead of opening an interface. The TUI
	# owns `nixbox`, so `nixbox-cli` must not try to fall back to it.
	bare = machine.succeed("su -l tester -c 'nixbox-cli'")
	assert "Usage: nixbox-cli" in bare, bare
	machine.fail("su -l tester -c 'nixbox-cli --tui'")
	machine.fail("su -l tester -c 'nixbox-cli --gui'")
	# Hints name the binary that was actually run.
	assert "nixbox-cli" in machine.succeed(
		"su -l tester -c 'nixbox-cli completions bash' | tail -5"
	)
	# And it does real work against the same managed file.
	machine.succeed("su -l tester -c 'nixbox-cli install hello --no-rebuild --yes'")
	assert declares("hello"), main_config()
	assert "hello" in nixbox("list")
	machine.succeed("su -l tester -c 'nixbox-cli remove hello --no-rebuild --yes'")

with subtest("resume --discard throws the queue away instead"):
	machine.succeed(
		"su -l tester -c 'cat > ~/.config/nixbox/state.json' <<'JSON'\n"
		+ QUEUED_STATE
		+ "\nJSON\n"
	)
	nixbox("resume --discard")
	machine.fail("test -f /home/tester/.config/nixbox/state.json")
	assert "hello" not in nixbox("list")

with subtest("quick install adds to the profile and defers the rebuild"):
	nixbox("config set quick-install true")
	assert nixbox("config get quick-install").strip() == "true"
	nixbox("install hello --yes")
	assert declares("hello"), main_config()
	assert "hello" in machine.succeed("su -l tester -c 'nix profile list'")
	machine.succeed("su -l tester -c 'command -v hello'")
	status = json.loads(nixbox("status --json"))
	system = next(t for t in status["targets"] if t["active"])
	assert system["needs_sync"], status
	assert system["quick_installs"], status
	assert "rebuild nixos" in nixbox("sync --dry-run 2>&1")
	# Removing deletes the profile entry it added; the rebuild still waits.
	nixbox("remove hello --yes")
	assert not declares("hello"), main_config()
	assert "hello" not in machine.succeed("su -l tester -c 'nix profile list'")
	status = json.loads(nixbox("status --json"))
	system = next(t for t in status["targets"] if t["active"])
	assert system["needs_sync"], status
	assert not system["quick_installs"], status
	# Leave no unsynced state for the checks that follow.
	nixbox("config set quick-install false")
	machine.succeed("rm -f /home/tester/.config/nixbox/state.json")


# ── Flakes ─────────────────────────────────────────────────────────────────
#
# `nixbox-cli flake add` first asks GitHub which outputs a flake has, and the VM
# has no network. Everything after that question is local text editing, so
# the flake ops are queued exactly as the TUI queues them and applied with
# `resume`, which runs the same engine code. Nothing here rebuilds: the new
# input points at GitHub and could not be fetched.

CONFIG = "/home/tester/.config/nixos"
REPO = "oxcl/nix-flake-helium-browser"
HAND_WRITTEN = "inputs.helium-browser.packages.${pkgs.stdenv.hostPlatform.system}.cli"


def read(name: str) -> str:
	return machine.succeed(f"cat {CONFIG}/{name}")


def write(name: str, content: str) -> None:
	machine.succeed(
		f"su -l tester -c 'cat > {CONFIG}/{name}' <<'NIX'\n" + content + "\nNIX\n"
	)


def apply_queued(*ops: dict) -> None:
	state = {"pending_queue": list(ops), "in_progress": None, "last_error": None}
	machine.succeed(
		"su -l tester -c 'cat > ~/.config/nixbox/state.json' <<'JSON'\n"
		+ json.dumps(state)
		+ "\nJSON\n"
	)
	nixbox("resume --no-rebuild --yes")


def install(package: str) -> dict:
	return {
		"InstallFlakePackage": {"repo": REPO, "package": package, "scope": "nixos-system"}
	}


def uninstall(package: str) -> dict:
	return {
		"UninstallFlakeOutput": {
			"input": "helium-browser",
			"output": {"Package": package},
			"scope": "nixos-system",
		}
	}


def managed_flakes() -> str:
	return read("configuration.nix")


def tui(keys: str) -> None:
	machine.succeed(f"su -l tester -c 'tmux send-keys -t nb {keys}'")


def stop_tui() -> None:
	# The file becomes visible before the journal write completes. Killing
	# tmux in that window strands the lock and blocks the next CLI command.
	machine.wait_until_succeeds("! compgen -G '/home/tester/.config/nixbox/vcs-journal/*.lock'", timeout=60)
	machine.succeed("su -l tester -c 'tmux kill-session -t nb'")


def screen() -> str:
	return machine.succeed("su -l tester -c 'tmux capture-pane -p -t nb'")


with subtest("the root flake binds inputs the way hand-written configs do"):
	# The seed uses `inputs@{ ... }`; most configurations in the wild, and
	# the one this feature was written against, use `{ ... }@inputs`.
	machine.succeed(
		f"sed -i 's/inputs@{{ self, nixpkgs }}:/{{ self, nixpkgs }}@inputs:/' {CONFIG}/flake.nix"
	)
	assert "{ self, nixpkgs }@inputs:" in read("flake.nix"), read("flake.nix")
	machine.succeed(f"cp {CONFIG}/flake.nix /tmp/flake.before")

with subtest("a queued flake package is wired in as a person would write it"):
	apply_queued(install("default"))
	flake = read("flake.nix")
	assert "helium-browser = {" in flake, flake
	assert f'url = "github:{REPO}";' in flake, flake
	assert 'inputs.nixpkgs.follows = "nixpkgs";' in flake, flake
	# `specialArgs` already inherited `inputs`; it must not be added twice.
	assert flake.count("specialArgs") == 1, flake
	line = f"inputs.helium-browser.packages.${{pkgs.stdenv.hostPlatform.system}}.default # github:{REPO}"
	assert line in managed_flakes(), managed_flakes()
	assert "nixbox-" not in declared_in_main_config(), main_config()

with subtest("flake list reports the managed package, as text and as json"):
	listed = nixbox("flake list")
	assert REPO in listed and "package" in listed and "default" in listed, listed
	kind = machine.succeed("su -l tester -c 'nixbox-cli flake list --json' | jq -r '.[0].kind'")
	assert kind.strip() == "package", kind

with subtest("a second package from the same flake sits next to the first"):
	apply_queued(install("extra"))
	assert ".default # github:" in managed_flakes(), managed_flakes()
	assert ".extra # github:" in managed_flakes(), managed_flakes()
	assert read("flake.nix").count(f"github:{REPO}") == 1, read("flake.nix")

with subtest("a package configuration.nix already declares is not added twice"):
	opener = "environment.systemPackages = with pkgs; ["
	config = main_config()
	assert opener in config, config
	write(
		"configuration.nix",
		config.replace(opener, opener + "\n\t\t" + HAND_WRITTEN, 1).rstrip("\n"),
	)
	apply_queued(install("cli"))
	assert main_config().count(HAND_WRITTEN) == 1, main_config()
	assert ".cli # github:" not in managed_flakes(), managed_flakes()

with subtest("the Installed tab lists flake packages from both places"):
	nixbox("config set input-mode vim")
	machine.succeed("su -l tester -c 'tmux new-session -d -s nb -x 200 -y 50 nixbox'")
	machine.wait_until_succeeds(
		"su -l tester -c 'tmux capture-pane -p -t nb' | grep -q Installed", timeout=60
	)
	tui("Tab")
	tui("Tab")
	machine.wait_until_succeeds(
		"su -l tester -c 'tmux capture-pane -p -t nb' | grep -q 'Flakes  ('", timeout=30
	)
	shown = screen()
	assert "helium-browser#default" in shown, shown
	assert "helium-browser#extra" in shown, shown
	assert "helium-browser#cli" in shown, shown
	assert f"github:{REPO}" in shown, shown
	assert "environment.systemPackages" in shown, shown

with subtest("Del in the Installed tab removes a hand-written flake package"):
	# Escape in Normal mode quits, so only send it to leave Insert mode.
	if "esc normal" in screen():
		tui("Escape")
	tui("i")
	machine.succeed("su -l tester -c \"tmux send-keys -t nb -l '#cli'\"")
	tui("Escape")
	machine.wait_until_succeeds(
		"su -l tester -c 'tmux capture-pane -p -t nb' | grep -q 'Del uninstall'", timeout=30
	)
	tui("DC")
	machine.wait_until_succeeds(f"! grep -qF '.cli' {CONFIG}/configuration.nix", timeout=60)
	# The flake still provides two managed packages, so its input stays.
	assert f"github:{REPO}" in read("flake.nix"), read("flake.nix")
	# The TUI goes on to rebuild, which cannot fetch the input offline.
	stop_tui()
	nixbox("config set input-mode normal")

with subtest("removing one package keeps the input while another uses it"):
	apply_queued(uninstall("default"))
	assert ".default # github:" not in managed_flakes(), managed_flakes()
	assert ".extra # github:" in managed_flakes(), managed_flakes()
	assert f"github:{REPO}" in read("flake.nix"), read("flake.nix")

with subtest("removing the last package drops the input again"):
	apply_queued(uninstall("extra"))
	machine.succeed(f"diff -u /tmp/flake.before {CONFIG}/flake.nix")
	assert "helium-browser" not in managed_flakes(), managed_flakes()
	assert "not managing any" in nixbox("flake list 2>&1")

with subtest("flake remove drops every managed output of a flake at once"):
	apply_queued(install("default"), install("extra"))
	assert read("flake.nix").count(f"github:{REPO}") == 1, read("flake.nix")
	nixbox(f"flake remove {REPO} --no-rebuild --yes")
	machine.succeed(f"diff -u /tmp/flake.before {CONFIG}/flake.nix")
	assert "helium-browser" not in managed_flakes(), managed_flakes()


# ── Package options ────────────────────────────────────────────────────────
#
# The options panel evaluates the guest's own configuration, which works
# offline. Applying writes the settings module and then rebuilds; the
# rebuild needs git-lfs from a substituter and fails here, which is fine:
# what is checked is the file nixbox wrote and that Nix accepts it.

SETTINGS = "configuration.nix"


def screen_has(text: str, timeout: int = 60) -> None:
	machine.wait_until_succeeds(
		f"su -l tester -c 'tmux capture-pane -p -t nb' | grep -qF -- '{text}'",
		timeout=timeout,
	)


def evaluated(option: str) -> str:
	return machine.succeed(
		"su -l tester -c \"nix eval --impure --json --expr "
		+ "'(builtins.getFlake \\\"/home/tester/.config/nixos\\\").nixosConfigurations.nixos.config."
		+ option
		+ "'\""
	).strip()


with subtest("Enter on an Installed package opens its options"):
	nixbox("install git --no-rebuild --yes")
	nixbox("config set input-mode vim")
	machine.succeed("su -l tester -c 'tmux new-session -d -s nb -x 200 -y 50 nixbox'")
	screen_has("Installed")
	tui("Tab")
	tui("Tab")
	screen_has("Managed  (")
	tui("i")
	machine.succeed("su -l tester -c \"tmux send-keys -t nb -l 'git'\"")
	tui("Escape")
	screen_has("Del uninstall")
	tui("Enter")
	screen_has("options in programs.git", timeout=600)
	shown = screen()
	assert "lfs.enable" in shown, shown
	assert "<git-" in shown, shown

with subtest("a staged option is applied to the main file"):
	tui("/")
	machine.succeed("su -l tester -c \"tmux send-keys -t nb -l 'lfs.enable'\"")
	tui("Escape")
	tui("Enter")
	screen_has("Staged programs.git.lfs.enable = true.")
	tui("w")
	machine.wait_until_succeeds(
		f"grep -qF 'programs.git.lfs.enable = true;' {CONFIG}/{SETTINGS}", timeout=60
	)
	assert "nixbox-" not in declared_in_main_config(), main_config()
	assert evaluated("programs.git.lfs.enable") == "true"

with subtest("the refreshed panel shows the saved option as nixbox's"):
	# A failed rebuild pauses queued edits for recovery. Wait for the active
	# build label to disappear before submitting the unset as a fresh edit.
	machine.wait_until_succeeds(
		"su -l tester -c 'tmux capture-pane -p -t nb' | grep -F 'Build output' | grep -v 'Build output  ·'",
		timeout=180,
	)
	# Wrap from Building through Search and Flakes to Installed. Entering VCS
	# starts repository detection, which consumes navigation keys while busy.
	tui("Tab Tab Tab")
	screen_has("· nixbox", timeout=600)

with subtest("unsetting removes the line again"):
	tui("u")
	screen_has("Staged unset programs.git.lfs.enable.")
	tui("w")
	machine.wait_until_succeeds(f"! grep -qF 'lfs' {CONFIG}/{SETTINGS}", timeout=600)
	assert evaluated("programs.git.lfs.enable") == "false"
	stop_tui()
	nixbox("config set input-mode normal")
	nixbox("remove git --no-rebuild --yes")

with subtest("profile setup and teardown move the main file's packages"):
	# Offline, so nothing is rebuilt: this checks the files and that the
	# guest's real module system accepts them.
	nixbox("install hello --no-rebuild --yes")
	nixbox("profile setup --no-rebuild --yes")
	assert "nixbox.packages = [" in main_config(), main_config()
	assert "/* nixbox:profile */" in main_config(), main_config()
	assert declares("hello"), main_config()
	assert "nixbox-packages" in evaluated("nixbox.profile.drvPath")
	# The profile build and the activation script share one store path, so
	# a rebuild after a profile update leaves the profile alone.
	environment = evaluated("nixbox.profile.outPath").strip('"')
	assert environment in evaluated("system.activationScripts.nixboxProfile")
	assert "/nix/var/nix/profiles/nixbox" in evaluated("environment.profiles")
	nixbox("profile teardown --no-rebuild --yes")
	assert "nixbox.packages" not in main_config(), main_config()
	assert "nixbox-" not in declared_in_main_config(), main_config()
	machine.fail("test -e /home/tester/.config/nixos/nixbox-system-profile.nix")
	assert declares("hello"), main_config()
	nixbox("remove hello --no-rebuild --yes")
