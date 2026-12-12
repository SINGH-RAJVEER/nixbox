use super::*;

#[test]
fn preview_maps_editable_options_and_preserves_custom_values() {
	let module = Module::parse("{ pkgs, lib, ... }: { home.packages = [ pkgs.hello ]; programs.git.enable = true; custom.option = lib.mkDefault 1; }", true).unwrap();
	let key = vec!["programs".into(), "git".into(), "enable".into()];
	let schema = BTreeMap::from([(
		key,
		Some(OptionOwner {
			length: 3,
			kind: OptionKind::Bool,
			type_description: "boolean".into(),
			other_files: Vec::new(),
			upstream: false,
			read_only: false,
		}),
	)]);
	let entries = entries(
		&module,
		Some(&schema),
		&BTreeSet::from(["hello".into()]),
		&BTreeMap::from([(
			vec!["programs".into(), "git".into(), "enable".into()],
			SettingValue::Bool(true),
		)]),
	);
	assert_eq!(entries[0].destination, Destination::Packages);
	assert_eq!(entries[1].destination, Destination::Settings);
	assert_eq!(entries[2].destination, Destination::Custom);
}

#[test]
fn an_imported_main_file_is_recognised_through_the_file_that_imports_it() {
	let files = |names: &[&str]| {
		names
			.iter()
			.map(|name| (*name).to_string())
			.collect::<Vec<_>>()
	};
	let owned = [
		files(&["configuration.nix"]),
		files(&["configuration.nix", "git.nix"]),
		files(&["configuration.nix", "configuration.nix"]),
	];
	let found = alias("home.nix", owned.iter().map(Vec::as_slice));
	assert_eq!(found.as_deref(), Some("configuration.nix"));
	assert!(other_files("home.nix", found.as_deref(), &owned[0]).is_empty());
	assert_eq!(
		other_files("home.nix", found.as_deref(), &owned[1]),
		["git.nix"]
	);
	// A second definition in the importing file is a real one.
	assert_eq!(
		other_files("home.nix", found.as_deref(), &owned[2]),
		["configuration.nix"]
	);

	// Named directly, or with two candidates, there is no alias.
	let named = [files(&["home.nix", "configuration.nix"])];
	assert_eq!(alias("home.nix", named.iter().map(Vec::as_slice)), None);
	let ambiguous = [files(&["a.nix", "b.nix"])];
	assert_eq!(alias("home.nix", ambiguous.iter().map(Vec::as_slice)), None);
}
