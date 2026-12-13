//! Process isolation for front-end tests that persist user preferences.

/// Run the named test in a subprocess with disposable settings. Returns true
/// inside the subprocess, where the caller can exercise the real save path.
pub fn in_isolated_settings(test_name: &str) -> bool {
	const CHILD: &str = "NIXBOX_ISOLATED_SETTINGS_TEST";
	if std::env::var(CHILD).as_deref() == Ok(test_name) {
		return true;
	}

	let dir = tempfile::tempdir().expect("temporary settings directory");
	let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
		.args(["--exact", test_name, "--format", "terse"])
		.env(CHILD, test_name)
		.env("XDG_CONFIG_HOME", dir.path().join("settings"))
		.env("XDG_STATE_HOME", dir.path().join("state"))
		.env("NIXBOX_CONFIG_DIR", dir.path())
		.output()
		.expect("run isolated settings test");
	let stdout = String::from_utf8_lossy(&output.stdout);
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(
		output.status.success() && stdout.contains("1 passed"),
		"{stdout}\n{stderr}"
	);
	false
}
