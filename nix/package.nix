{ crane }:

{
	pkgs,
	package ? "nixbox",
	source,
	buildJobs ? null,
	checkoutStamp ? null,
}:

let
	inherit (pkgs) lib;
	craneLib = crane.mkLib pkgs;
	gui = package == "nixbox";
	# Older stable source snapshots predate renderer selection.
	bundlesLavapipe = gui && builtins.pathExists (source + "/crates/nixbox/src/rendering.rs");
	lavapipeIcd = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json";
	# The stable channel builds an older source snapshot whose binaries have
	# other names, so the installed commands come from that source's manifest.
	binaries =
		if gui then
			[ "nixbox-gui" ]
		else
			map (bin: bin.name) (builtins.fromTOML (builtins.readFile (source + "/crates/${package}/Cargo.toml"))).bin;
	binary = if package == "nixbox-cli" then "nixbox-cli" else lib.head binaries;
	installedBinaries = if package == "nixbox-cli" then [ "nixbox-cli" "nb" ] else binaries;
	workspace = (builtins.fromTOML (builtins.readFile (source + "/Cargo.toml"))).workspace;
	cargoVersion = workspace.package.version;
	nightlyStamp = builtins.match ".*-nightly[.]([0-9]{8}T[0-9]{6}Z)([.][0-9]+)?" cargoVersion;
	stamp = if nightlyStamp == null then checkoutStamp else lib.head nightlyStamp;
	version = if stamp == null then cargoVersion else stamp;
	versionEnv = lib.optionalAttrs (stamp != null) { NIXBOX_BUILD_STAMP = stamp; };
	crates = map builtins.baseNameOf workspace.members;
	limitBuildJobs =
		lib.optionalString (buildJobs != null) ''
					if (( NIX_BUILD_CORES > ${toString buildJobs} )); then
						export NIX_BUILD_CORES=${toString buildJobs}
					fi
				''
		+ ''
					# Nextest's -j controls execution, not test compilation.
					export CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
				'';
	guiLibraries = with pkgs; [
		vulkan-loader
		wayland
		libxkbcommon
		libx11
		libxcb
	];
	src = import ./source.nix { inherit lib source package; };
	testSrc = import ./source.nix {
		inherit lib source package;
		tests = true;
	};
	cargoExtraArgs = "--locked --package ${package}" + lib.optionalString gui " --features native";
	commonArgs = {
		inherit version cargoExtraArgs;
		pname = package;
		strictDeps = true;
		preBuild = limitBuildJobs;
		preCheck = limitBuildJobs;
		nativeBuildInputs = lib.optionals gui [ pkgs.pkg-config ];
		buildInputs = lib.optionals gui (
			guiLibraries
			++ [
				pkgs.fontconfig
				pkgs.freetype
			]
		);
	};
	# Dependency artifacts must not depend on the workspace version, which CI
	# changes on every nightly: that would miss the binary cache on every run.
	# Crane reads manifests at evaluation time, so dropping the version fields
	# and rewriting the lockfile here keeps the version out of the derivation.
	# Cargo treats a package without a version as 0.0.0.
	dependencyLockContents =
		builtins.replaceStrings
			(map (crate: "name = \"${crate}\"\nversion = \"${cargoVersion}\"") crates)
			(map (crate: "name = \"${crate}\"\nversion = \"0.0.0\"") crates)
			(builtins.unsafeDiscardStringContext (builtins.readFile (source + "/Cargo.lock")));
	dependencyLock = pkgs.writeText "Cargo.lock" dependencyLockContents;
	isWorkspaceVersion =
		path:
		let
			length = builtins.length path;
		in
		length >= 2
		&& lib.last path == "version"
		&& (
			path == [
				"package"
				"version"
			]
			|| path == [
				"workspace"
				"package"
				"version"
			]
			|| builtins.elem (builtins.elemAt path (length - 2)) crates
		);
	# The terminal interfaces share one derivation, so the source must not vary
	# between them. Only the manifests and entry points matter here.
	dependencySrc = lib.cleanSourceWith {
		src =
			if gui then
				src
			else
				import ./source.nix {
					inherit lib source;
					package = "nixbox-tui";
					tests = true;
				};
		filter = path: _: builtins.baseNameOf path != "Cargo.lock";
	};
	# No check/test builds in the dependency derivation used by installations.
	cargoArtifacts = craneLib.buildDepsOnly (
		commonArgs
		// {
			pname = if gui then package else "nixbox-terminal";
			version = "0.0.0";
			dummySrc = craneLib.mkDummySrc {
				src = dependencySrc;
				cargoLock = dependencyLock;
				cleanCargoTomlFilter = path: craneLib.filters.cargoTomlDefault path && !isWorkspaceVersion path;
			};
			cargoVendorDir = craneLib.vendorCargoDeps { cargoLockContents = dependencyLockContents; };
			doCheck = false;
			cargoCheckCommand = "true";
		}
		// lib.optionalAttrs (!gui) {
			# Separate builds, because features unify across packages built
			# together: `--package nixbox-cli` alone would then miss the artifacts.
			cargoExtraArgs = "--locked";
			buildPhaseCargoCommand = ''
				cargoWithProfile build --locked --package nixbox-tui
				cargoWithProfile build --locked --package nixbox-cli
			'';
		}
	);
	unitTests = craneLib.cargoNextest (
		commonArgs
		// {
			src = testSrc;
			inherit cargoArtifacts;
			doInstallCargoArtifacts = false;
			cargoNextestExtraArgs = "--test-threads \"$NIX_BUILD_CORES\"";
			cargoExtraArgs =
				if package == "nixbox-tui" then
					"--locked --workspace --exclude nixbox"
				else if gui then
					cargoExtraArgs
				else
					"--locked --package nixbox-cli --package nixbox-cmd";
			nativeBuildInputs = commonArgs.nativeBuildInputs ++ [
				pkgs.git
				pkgs.jujutsu
			];
		}
		// versionEnv
	);
in
assert lib.assertMsg (
	buildJobs == null || (builtins.isInt buildJobs && buildJobs > 0)
) "NixBox buildJobs must be null or a positive integer";
craneLib.buildPackage (
	commonArgs
	// {
		inherit src cargoArtifacts;
		doCheck = false;
		nativeBuildInputs =
			commonArgs.nativeBuildInputs ++ [ pkgs.makeWrapper ] ++ lib.optional gui pkgs.desktop-file-utils;
		# The pinned stable source predates the second CLI target. Build it
		# under its own name so help and completions use CARGO_BIN_NAME.
		postPatch = lib.optionalString (package == "nixbox-cli" && !(builtins.elem "nb" binaries)) ''
			cp crates/nixbox-cli/src/{main,nb}.rs
			printf '\n[[bin]]\nname = "nb"\npath = "src/nb.rs"\n' >> crates/nixbox-cli/Cargo.toml
		'';
		postInstall = lib.optionalString bundlesLavapipe ''
			test -r ${lib.escapeShellArg lavapipeIcd}
		'' + ''
				for executable in ${toString installedBinaries}; do
						wrapProgram "$out/bin/$executable" \
							--prefix PATH : ${
						lib.makeBinPath [
							pkgs.gh
							pkgs.git
							pkgs.curl
							pkgs.jujutsu
							pkgs.nix
						]
					} \
							--suffix PATH : ${lib.makeBinPath [ pkgs.xdg-utils ]}${lib.optionalString gui " --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath guiLibraries}"}
					done
				''
		+ lib.optionalString gui ''
					install -Dm644 assets/nixbox.svg "$out/share/icons/hicolor/scalable/apps/nixbox.svg"
					install -Dm644 assets/nixbox.desktop.in "$out/share/applications/nixbox.desktop"
					substituteInPlace "$out/share/applications/nixbox.desktop" \
						--replace-fail '@NIXBOX_EXEC@' "$out/bin/nixbox-gui"
					desktop-file-validate "$out/share/applications/nixbox.desktop"
				'';
		passthru = {
			inherit cargoArtifacts;
			tests.unit = unitTests;
		};
		meta = {
			description =
				if gui then
					"Desktop package manager for NixOS and Home Manager"
				else if package == "nixbox-tui" then
					"Terminal UI package manager for NixOS and Home Manager"
				else
					"Command-line package manager for NixOS and Home Manager";
			homepage = "https://github.com/SINGH-RAJVEER/nixbox";
			license = lib.licenses.gpl3Plus;
			mainProgram = binary;
			platforms = if gui then lib.platforms.linux else lib.platforms.unix;
		};
	}
	// lib.optionalAttrs bundlesLavapipe {
		NIXBOX_LAVAPIPE_ICD = lavapipeIcd;
	}
	// versionEnv
)
