//! The CLI package installs `nixbox-cli` and `nb` without either user interface.

mod entry;

use std::process::ExitCode;

fn main() -> ExitCode {
	entry::main()
}
