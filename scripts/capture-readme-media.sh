#!/usr/bin/env bash
set -euo pipefail

target=${1:?Pass the exact NixBox flake tag and output}
output=${2:?Pass an output directory}
mkdir -p "$output"
output=$(cd "$output" && pwd)
sandbox=$(mktemp -d)
pid=""
cleanup() {
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi
    rm -r -- "$sandbox"
}
trap cleanup EXIT

pkg=$(nix --extra-experimental-features 'nix-command flakes' build --accept-flake-config --print-out-paths --no-link "$target")
export XDG_CONFIG_HOME="$sandbox/config"
export XDG_CACHE_HOME="$sandbox/cache"
export XDG_DATA_HOME="$sandbox/data"
export XDG_STATE_HOME="$sandbox/state"
export NIXBOX_CONFIG_DIR="$XDG_CONFIG_HOME/nixos"
# Let the app create a complete settings document. Disable telemetry via
# its supported process override, rather than writing a partial config.
export NIXBOX_NO_TELEMETRY=1
unset WAYLAND_DISPLAY
mkdir -p "$NIXBOX_CONFIG_DIR"
cat > "$NIXBOX_CONFIG_DIR/flake.nix" <<'NIX'
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs, ... }: {
    nixosConfigurations.demo = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [ ./configuration.nix ];
    };
  };
}
NIX
cat > "$NIXBOX_CONFIG_DIR/configuration.nix" <<'NIX'
{ pkgs, ... }: {
  networking.hostName = "demo";
  environment.systemPackages = with pkgs; [ git ripgrep ];
  system.stateVersion = "26.05";
}
NIX

nix --extra-experimental-features 'nix-command flakes' flake lock "$NIXBOX_CONFIG_DIR"
"$pkg/bin/nixbox-gui" --software-rendering >"$output/launch.log" 2>&1 &
pid=$!
window=""
for ((i=0; i<60; i++)); do
    kill -0 "$pid" 2>/dev/null || break
    windows=$(xdotool search --onlyvisible --name '^NixBox' 2>/dev/null || true)
    if [[ -n "$windows" ]]; then window=${windows%%$'\n'*}; break; fi
    sleep 1
done
if [[ -z "$window" ]]; then
    cat "$output/launch.log" >&2
    echo 'NixBox window not found' >&2
    exit 1
fi
xdotool windowmove "$window" 30 30 windowsize "$window" 1440 900 windowfocus --sync "$window"
sleep 2
import -window "$window" "$output/desktop.png"
xdotool key ctrl+f
xdotool type --clearmodifiers 'ripgrep'
sleep 25
import -window "$window" "$output/package-search.png"
