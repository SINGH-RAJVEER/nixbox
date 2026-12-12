{ pkgs, packages, apps, overlay, nightlyVersion, checkoutStamp }:

let
	interfaces = [ "nixbox" "nixbox-tui" "nixbox-cli" ];
	stamp = builtins.match ".*-nightly[.]([0-9]{8}T[0-9]{6}Z)([.][0-9]+)?" nightlyVersion;
	expectedNightly =
		if stamp != null then pkgs.lib.head stamp
		else if checkoutStamp != null then checkoutStamp
		else nightlyVersion;
	consistent = package:
		let
			stable = packages.${package};
			nightly = packages."${package}-nightly";
		in
		stable.version == "0.5.3"
		&& nightly.version == expectedNightly
		&& stable.src != nightly.src
		&& overlay.${package}.drvPath == stable.drvPath
		&& overlay."${package}-nightly".drvPath == nightly.drvPath
		&& apps.${package}.program == pkgs.lib.getExe stable
		&& apps."${package}-nightly".program == pkgs.lib.getExe nightly;
	expected = builtins.sort builtins.lessThan (interfaces ++ map (name: "${name}-nightly") interfaces);
in
assert builtins.all consistent interfaces;
assert builtins.attrNames (removeAttrs packages [ "default" ]) == expected;
assert builtins.attrNames (removeAttrs apps [ "default" ]) == expected;
assert builtins.attrNames overlay == expected;
assert packages.nixbox-cli.meta.mainProgram == "nixbox-cli";
assert packages.nixbox-cli-nightly.meta.mainProgram == "nixbox-cli";
assert stamp != null || nightlyVersion == packages.nixbox.version;
assert packages.default.drvPath == packages.nixbox.drvPath;
assert packages.default.meta.mainProgram == "nixbox-gui";
assert apps.default.program == apps.nixbox.program;
pkgs.runCommand "nixbox-release-channels" { } ''
	touch "$out"
''
