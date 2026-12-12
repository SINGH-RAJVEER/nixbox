//! `nixbox-cli sync` — rebuild every target whose quick-installed changes are not
//! active yet, the Sync system action of the GUI and TUI.

use std::process::ExitCode;

use anyhow::Result;
use clap::Args;
use nixbox_core::Activation;
use nixbox_core::quick::{QuickState, sync_label};

use crate::apply::{confirm, run_activation};
use crate::cli::GlobalArgs;
use crate::commands::target_name;

#[derive(Args, Debug)]
pub struct SyncArgs {
	/// Print what would rebuild and exit without touching anything.
	#[arg(long)]
	pub dry_run: bool,

	/// Do not ask before rebuilding.
	#[arg(long, short = 'y')]
	pub yes: bool,
}

pub async fn run(args: &SyncArgs, global: &GlobalArgs) -> Result<ExitCode> {
	let engine = global.engine()?;
	let targets = QuickState::load()
		.unsynced_for(&engine.config.identity())
		.to_vec();
	let Some(&first) = targets.first() else {
		eprintln!("Nothing to sync: the system matches the configuration.");
		return Ok(ExitCode::SUCCESS);
	};
	for target in &targets {
		eprintln!("  rebuild {}", target_name(*target));
	}
	if args.dry_run {
		eprintln!("Dry run: nothing changed. Drop --dry-run to sync.");
		return Ok(ExitCode::SUCCESS);
	}
	if !confirm(args.yes, first, "Rebuild to sync the system?")? {
		eprintln!("Cancelled.");
		return Ok(ExitCode::SUCCESS);
	}
	// One target at a time, stopping at the first that does not succeed,
	// as a sync in the GUI or TUI does.
	for target in targets {
		let code = run_activation(
			&engine,
			target,
			&sync_label(target),
			Activation::Configuration,
			&global.telemetry,
		)
		.await?;
		if code != ExitCode::SUCCESS {
			return Ok(code);
		}
	}
	Ok(ExitCode::SUCCESS)
}
