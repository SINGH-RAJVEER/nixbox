//! Messages are trimmed copies of what nix 2.3x and nixpkgs unstable print
//! through `--log-format internal-json`, escapes included.

use super::*;

const TRACE: &str = "\u{1b}[31;1merror:\u{1b}[0m\n       … while evaluating the attribute '\u{1b}[35;1mdrvPath\u{1b}[0m'\n         \u{1b}[34;1mat \u{1b}[35;1m/nix/store/x-source/lib/customisation.nix:420:11\u{1b}[0m:\n\n       \u{1b}[35;1m(stack trace truncated; use '--show-trace' to show the full, detailed trace)\u{1b}[0m\n\n       ";

fn failure(reason: &str) -> RebuildFailure {
	classify(&[format!("{TRACE}\u{1b}[31;1merror:\u{1b}[0m {reason}")]).expect("classified")
}

#[test]
fn unfree_packages_name_their_version() {
	let found = failure(
		"Refusing to evaluate package 'discord-1.0.171' in /nix/store/x-source/pkgs/by-name/di/discord/metadata.nix:68 because it has an unfree license (‘unfree’)\n       a) To temporarily allow unfree packages, you can use an environment variable\n\n       b) For `nixos-rebuild` you can set\n         { nixpkgs.config.allowUnfree = true; }",
	);
	assert_eq!(
		found.kind,
		FailureKind::Unfree {
			package: "discord-1.0.171".into()
		}
	);
	assert!(
		found
			.summary
			.starts_with("Refusing to evaluate package 'discord-1.0.171'")
	);
}

#[test]
fn insecure_broken_and_unsupported_packages_are_told_apart() {
	assert_eq!(
		failure("Refusing to evaluate package 'olm-3.2.16' in /nix/store/x/package.nix:45 because it is marked as insecure\n\n       Known issues:\n        - CVE-2024-45191").kind,
		FailureKind::Insecure {
			package: "olm-3.2.16".into()
		}
	);
	assert_eq!(
		failure("Refusing to evaluate package 'hello-2.12.3' in /nix/store/x/package.nix:58 because it has problems:\n       - broken: This package is broken.").kind,
		FailureKind::Broken {
			package: "hello-2.12.3".into()
		}
	);
	assert_eq!(
		failure("Refusing to evaluate package 'hello-2.12.3' in /nix/store/x/package.nix:58 because it is not available on the requested hostPlatform:\n         hostPlatform.system = \"x86_64-linux\"").kind,
		FailureKind::UnsupportedSystem {
			package: "hello-2.12.3".into()
		}
	);
}

#[test]
fn evaluation_errors_name_what_is_missing() {
	assert_eq!(
		failure("python27 has been removed from the top-level package set; Python 2 is end-of-life. Use `python3` instead.").kind,
		FailureKind::Removed {
			attr: "python27".into(),
			message: "python27 has been removed from the top-level package set; Python 2 is end-of-life. Use `python3` instead.".into(),
		}
	);
	assert_eq!(
		failure("undefined variable '\u{1b}[35;1mnotAPackageXyz\u{1b}[0m'").kind,
		FailureKind::UndefinedVariable {
			name: "notAPackageXyz".into()
		}
	);
	assert_eq!(
		failure("attribute '\u{1b}[35;1mnotAPackageXyz\u{1b}[0m' missing").kind,
		FailureKind::MissingAttribute {
			name: "notAPackageXyz".into()
		}
	);
	assert_eq!(
		failure("The option `programs.notAnOption' does not exist. Definition values:\n       - In `<unknown-file>':").kind,
		FailureKind::UnknownOption {
			option: "programs.notAnOption".into()
		}
	);
	assert_eq!(
		failure("syntax error, unexpected ';'").kind,
		FailureKind::SyntaxError {
			message: "syntax error, unexpected ';'".into()
		}
	);
}

#[test]
fn the_derivation_whose_builder_failed_wins_over_its_dependents() {
	let messages = [
		"\u{1b}[31;1merror:\u{1b}[0m Cannot build '\u{1b}[35;1m/nix/store/h7j03kfnx6x5hmwfx7ng3z7xicx4bhix-failing-1.0.drv\u{1b}[0m'.\n       Reason: \u{1b}[31;1mbuilder failed with exit code 3\u{1b}[0m.\n       Last 2 log lines:\n       > main.c:3:1: error: expected ';' before '}' token\n       > make: *** [Makefile:4: all] Error 1".to_string(),
		"\u{1b}[31;1merror:\u{1b}[0m Cannot build '/nix/store/z91qddwj7wi5cy096nqchdfy7a83gpjs-nixos-system-host-25.11.drv'.\n       Reason: 1 dependency failed.".to_string(),
	];
	assert_eq!(
		classify(&messages).map(|found| found.kind),
		Some(FailureKind::BuildFailed {
			package: "failing-1.0".into()
		})
	);
	assert_eq!(
		classify(&["error: builder for '/nix/store/z91qddwj7wi5cy096nqchdfy7a83gpjs-foo-2.0.drv' failed with exit code 1".into()])
			.map(|found| found.kind),
		Some(FailureKind::BuildFailed {
			package: "foo-2.0".into()
		})
	);
}

#[test]
fn activation_and_environment_failures() {
	assert_eq!(
		classify(&["Existing file '/home/me/.config/git/config' would be clobbered".into()])
			.map(|found| found.kind),
		Some(FailureKind::FileInTheWay {
			path: "/home/me/.config/git/config".into()
		})
	);
	assert_eq!(
		classify(&["error: Cannot build '/nix/store/z91qddwj7wi5cy096nqchdfy7a83gpjs-system-path.drv'.\n       Reason: builder failed with exit code 255.\n       Last 4 log lines:\n       > pkgs.buildEnv error: two given paths contain a conflicting subpath:\n       >   `/nix/store/z91qddwj7wi5cy096nqchdfy7a83gpjs-fd-10.5.2/bin/fd' and\n       >   `/nix/store/h7j03kfnx6x5hmwfx7ng3z7xicx4bhix-fdclone-1.0/bin/fd'\n       > hint: this may be caused by two different versions of the same package in buildEnv's `paths` parameter".into()])
			.map(|found| found.kind),
		Some(FailureKind::Collision {
			path: "/nix/store/z91qddwj7wi5cy096nqchdfy7a83gpjs-fd-10.5.2/bin/fd".into(),
			owners: vec!["fd-10.5.2".into(), "fdclone-1.0".into()],
		})
	);
	assert_eq!(
		classify(&["error: writing to file: No space left on device".into()])
			.map(|found| found.kind),
		Some(FailureKind::DiskFull)
	);
	assert_eq!(classify(&["error: something new".into()]), None);
}

#[test]
fn pnames_drop_the_version() {
	assert_eq!(pname("discord-1.0.171"), "discord");
	assert_eq!(pname("python3.12-requests-2.32.3"), "python3.12-requests");
	assert_eq!(pname("no-version"), "no-version");
}

#[test]
fn removal_messages_name_their_replacement() {
	assert_eq!(
		replacement("'zyn-fusion' has been renamed to/replaced by 'zynaddsubfx'").as_deref(),
		Some("zynaddsubfx")
	);
	assert_eq!(
		replacement("'adb-sync' has been removed. Use 'better-adb-sync' instead.").as_deref(),
		Some("better-adb-sync")
	);
	assert_eq!(
		replacement("'_2048-cli' has been removed due to archived upstream. Consider using '_2048-in-terminal' instead.").as_deref(),
		Some("_2048-in-terminal")
	);
	assert_eq!(
		replacement("python27 has been removed from the top-level package set; Python 2 is end-of-life. Use `python3` instead.").as_deref(),
		Some("python3")
	);
	assert_eq!(
		replacement("'foo' has been removed as it was unmaintained"),
		None
	);
}
