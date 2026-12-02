//! The `nb` binary: every CLI subcommand, no user interface.
//!
//! The CLI package installs only `nb`. The terminal UI owns `nixbox` and the
//! desktop package owns `nixbox-gui`.

mod entry;

use std::process::ExitCode;

fn main() -> ExitCode {
	entry::main()
}
