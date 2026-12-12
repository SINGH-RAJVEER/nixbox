# Answers the questions a configuration migration asks of the evaluated
# configuration. Evaluated with `nix eval --impure --json --expr`; the query
# arrives as JSON in NIXBOX_MIGRATION_QUERY so no value is spliced into Nix
# source:
#
#   mode    "schema" or "verify"
#   root    configuration directory holding flake.nix
#   source  "nixos", "home", or "home-in-nixos"
#   host    nixosConfigurations attribute
#   user    homeConfigurations attribute, or home-manager.users attribute
#   paths   (schema) attribute paths the main file defines
#
# `schema` returns, for every path, the option that owns it: how many leading
# segments name the option, its type, and the files that define it.
# `verify` returns the derivation the target builds and the names of the
# packages it installs, so two trees can be compared.
let
	query = builtins.fromJSON (builtins.getEnv "NIXBOX_MIGRATION_QUERY");
	flake = builtins.getFlake (toString query.root);
	nixos = flake.nixosConfigurations.${query.host};
	home = flake.homeConfigurations.${query.user};

	target =
		if query.source == "nixos" then {
			options = nixos.options;
			config = nixos.config;
			lib = nixos.pkgs.lib;
			drv = nixos.config.system.build.toplevel;
			packages = nixos.config.environment.systemPackages;
		} else if query.source == "home" then {
			options = home.options;
			config = home.config;
			lib = home.pkgs.lib;
			drv = home.activationPackage;
			packages = home.config.home.packages;
		} else
			let user = nixos.config.home-manager.users.${query.user};
			in {
				options = nixos.options.home-manager.users.valueMeta.attrs.${query.user}.configuration.options;
				config = user;
				lib = nixos.pkgs.lib;
				drv = nixos.config.system.build.toplevel;
				packages = user.home.packages;
			};
	inherit (target) lib options;

	attempt = value:
		let result = builtins.tryEval (builtins.deepSeq value value);
		in if result.success then { ok = result.value; } else { failed = true; };

	describeType = depth: type: {
		name = type.name or "unspecified";
		description = type.description or type.name or "unspecified";
		elem =
			if depth > 0 && type ? nestedTypes && type.nestedTypes ? elemType
			then describeType (depth - 1) type.nestedTypes.elemType
			else null;
		values =
			if (type.name or "") == "enum" then
				let payload = type.functor.payload or [ ];
				in if builtins.isList payload then payload else payload.values or [ ]
			else null;
	};

	# The shortest prefix of `path` that names an option, or null when the
	# path leaves the option tree before reaching one.
	owner = path:
		let
			walk = length:
				if length > builtins.length path then null
				else
					let
						prefix = lib.take length path;
						found = builtins.tryEval (
							let value = lib.attrByPath prefix null options;
							in
								if value == null then "missing"
								else if lib.isOption value then "option"
								else if builtins.isAttrs value then "namespace"
								else "missing"
						);
						state = if found.success then found.value else "missing";
					in
						if state == "option" then length
						else if state == "namespace" then walk (length + 1)
						else null;
		in walk 1;

	describe = path:
		let length = owner path;
		in
			if length == null then { inherit path; option = null; }
			else
				let option = lib.attrByPath (lib.take length path) null options;
				in {
					inherit path;
					option = length;
					type = attempt (describeType 2 option.type);
					files = attempt (map (definition: toString definition.file) (option.definitionsWithLocations or [ ]));
					readOnly = option.readOnly or false;
				};

	profilePackages = (target.config.nixbox or { }).packages or [ ];
	package = value: {
		name = lib.getName value;
		out = let out = builtins.tryEval value.outPath; in if out.success then out.value else null;
	};

	# A value that always converts to JSON: derivations become their store
	# path, paths their string, and functions a marker the caller reports as
	# unverifiable.
	safe = depth: value:
		let kind = builtins.typeOf value;
		in
			if kind == "lambda" then { _nixbox = "function"; }
			else if lib.isDerivation value then
				let out = builtins.tryEval value.outPath;
				in { _nixbox = "derivation"; out = if out.success then out.value else null; }
			else if kind == "set" then
				if depth == 0 then { _nixbox = "truncated"; }
				else builtins.mapAttrs (_: safe (depth - 1)) value
			else if kind == "list" then
				if depth == 0 then { _nixbox = "truncated"; }
				else map (safe (depth - 1)) value
			else if kind == "path" then toString value
			else value;

	valueAt = path:
		let found = builtins.tryEval (lib.hasAttrByPath path target.config);
		in {
			inherit path;
			value =
				if !found.success then { failed = true; }
				else if !found.value then { missing = true; }
				else attempt (builtins.toJSON (safe 16 (lib.getAttrFromPath path target.config)));
		};
in
	if query.mode == "schema" then {
		root = toString flake.outPath;
		paths = map describe query.paths;
	} else {
		drv = target.drv.drvPath;
		packages = map package (target.packages ++ profilePackages);
		values = map valueAt query.paths;
	}
