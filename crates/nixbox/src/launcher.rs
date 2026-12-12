use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitCode};

/// The independently installed desktop GUI flake package.
const PACKAGE: &str = if env!("CARGO_PKG_VERSION_PRE").is_empty() {
	"nixbox"
} else {
	"nixbox-nightly"
};

fn nightly_suffix() -> Option<&'static str> {
	let suffix = env!("CARGO_PKG_VERSION_PRE").strip_prefix("nightly.")?;
	let stamp = suffix.split('.').next()?;
	(stamp.contains('T') && stamp.ends_with('Z')).then_some(suffix)
}

fn flake_ref() -> String {
	let tag = nightly_suffix().map_or_else(
		|| concat!("v", env!("CARGO_PKG_VERSION")).to_owned(),
		|suffix| format!("nightly-{suffix}"),
	);
	format!("github:SINGH-RAJVEER/nixbox/{tag}#{PACKAGE}")
}

#[rustfmt::skip]
pub(crate) fn main() -> ExitCode {
	let mut args = std::env::args_os().skip(1).peekable();
	if args.peek().is_some_and(|arg| arg == "--version" || arg == "-V") && args.len() == 1 {
		let version = nightly_suffix()
			.and_then(|suffix| suffix.split('.').next())
			.unwrap_or(env!("CARGO_PKG_VERSION"));
		println!("{} {version}", env!("CARGO_BIN_NAME"));
		return ExitCode::SUCCESS;
	}
	let error = Command::new("nix")
		.arg("run")
		.arg(flake_ref())
		.arg("--")
		.args(args)
		.exec();
	eprintln!("{}: could not run Nix package: {error}", env!("CARGO_BIN_NAME"));
	ExitCode::FAILURE
}
