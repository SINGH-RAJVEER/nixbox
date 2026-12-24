# TODO

- [ ] setup testing and compiling pipleine using watchexec and nextest
- [ ] Follow-ups: `nixbox options` CLI, flake module options, complex types, `mkForce` overrides
- [ ] The flake sercher should search for both the repo names and repo output names
- [ ] Make the textbox expand with the commit message in the vcs tab
- [ ] Make the application autodetect the entire setup of configuration.nix and other related files
- [ ] As soon as a download is finished, it should display a green checkmark like the rest in the build tab of the gui, instead of the loader it shows currently until the build is complete
- [ ] Add the ability to control remote hosts using nixbox via ssh or cloudflare tunnels or tailscale
- [ ] Add the ability to migrate nixos settings to nixbox
- [ ] Add a single-input flake update command to `nixbox-cli` (currently `flake` only has `search`, `info`, `list`, `add`, `remove`, and `migrate`, and `update` updates every input in `flake.lock` and rebuilds the whole system)
