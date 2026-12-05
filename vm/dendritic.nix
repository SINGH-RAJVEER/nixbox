# VM-only support for testing package-profile activation on a fresh disk.
{ ... }:
{
	flake.modules.nixos.nixos.virtualisation.vmVariant =
		{ config, ... }:
		{
			system.activationScripts."000-nixboxStoreRegistration".text = ''
				if [[ "$(cat /proc/cmdline)" =~ regInfo=([^[:space:]]*) ]]; then
					${config.nix.package}/bin/nix-store --load-db < "''${BASH_REMATCH[1]}"
				fi
			'';
		};
}
