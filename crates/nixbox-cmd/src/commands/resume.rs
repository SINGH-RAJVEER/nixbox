//! `nixbox-cli resume` — finish work a previous run left behind.
//!
//! Both front-ends write the same `state.json`, so this picks up an
//! interrupted rebuild or a queue left by the TUI, and the TUI picks up
//! whatever the CLI leaves.

use std::collections::BTreeMap;
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;
use nixbox_config::Target;
use nixbox_core::{Op, PersistedState};

use crate::apply::{ApplyOpts, Plan, execute, run_activation};
use crate::cli::GlobalArgs;
use crate::commands::target_name;

#[derive(Args, Debug)]
pub struct ResumeArgs {
	/// Throw the saved work away instead of finishing it.
	#[arg(long, conflicts_with_all = ["dry_run", "no_rebuild"])]
	pub discard: bool,

	/// List recovery actions, or apply the action at INDEX.
	#[arg(long, num_args = 0..=1, default_missing_value = "0", value_name = "INDEX",
		conflicts_with_all = ["discard", "dry_run", "no_rebuild"])]
	pub recovery: Option<usize>,

	#[command(flatten)]
	pub apply: ApplyOpts,
}

pub async fn run(args: &ResumeArgs, global: &GlobalArgs) -> Result<ExitCode> {
	let Some(saved) = PersistedState::load().filter(|state| !state.is_empty()) else {
		eprintln!("Nothing to resume.");
		return Ok(ExitCode::SUCCESS);
	};
	if saved.pending_queue.is_empty()
		&& saved.in_progress.is_none()
		&& saved.last_error.is_none()
		&& !args.discard
	{
		eprintln!("Nothing to resume.");
		if !saved.unsynced.is_empty() {
			eprintln!(
				"Quick-installed changes are waiting for a rebuild; run `{} sync`.",
				crate::program()
			);
		}
		return Ok(ExitCode::SUCCESS);
	}

	if args.discard {
		// Packages a package search or a held-back rebuild left out go back
		// first; forgetting the record would leave them out for good.
		if saved.bisect.is_some() || !saved.held_back.is_empty() {
			let mut engine = global.engine()?;
			saved.ensure_context(&engine.config).map_err(|error| {
				error.context(
					"saved work left packages out of a manifest; discard it with the selection that wrote it, so they go back",
				)
			})?;
			if let Some(bisect) = &saved.bisect
				&& !bisect.testing.is_empty()
			{
				bisect.put_back(&mut engine)?;
				eprintln!(
					"Added {} back to the {} manifest.",
					bisect.testing.join(", "),
					target_name(bisect.scope)
				);
			}
			nixbox_core::failure::put_back_held(&mut engine, &saved.held_back)?;
			for held in &saved.held_back {
				eprintln!(
					"Added held-back {} back to the {} manifest.",
					held.package,
					target_name(held.scope)
				);
			}
		}
		PersistedState::clear()?;
		eprintln!("Discarded the saved work.");
		return Ok(ExitCode::SUCCESS);
	}
	let selected = global.engine()?;
	saved.ensure_context(&selected.config)?;
	if let Some(index) = args.recovery {
		return recover(selected, &saved, index, args, global).await;
	}

	if let Some(error) = &saved.last_error {
		eprintln!("The previous run reported: {error}");
	}

	// An interrupted rebuild had its files written before it started, so the
	// configuration is already correct and only the rebuild has to run again.
	// The queue is still worth reporting afterwards, so a skipped rebuild
	// falls through rather than returning.
	if let Some(in_progress) = &saved.in_progress {
		eprintln!(
			"Interrupted rebuild of {}: {}",
			target_name(in_progress.scope),
			in_progress.label
		);
		if args.apply.dry_run || args.apply.no_rebuild {
			eprintln!("  the configuration is already written; skipping the rebuild.");
		} else {
			let engine = global.engine()?;
			let code = run_activation(
				&engine,
				in_progress.scope,
				&in_progress.label,
				in_progress.activation,
				&global.telemetry,
			)
			.await?;
			clear_in_progress()?;
			if code != ExitCode::SUCCESS {
				return Ok(code);
			}
		}
	}

	if saved.pending_queue.is_empty() {
		return Ok(ExitCode::SUCCESS);
	}

	// Ops of different scopes cannot share a rebuild, so they are applied one
	// scope at a time, in the order the queue first mentions each.
	let mut batches: BTreeMap<usize, (Target, Vec<Op>)> = BTreeMap::new();
	let mut order: Vec<Target> = Vec::new();
	for op in saved.pending_queue {
		let scope = op.scope();
		let index = order
			.iter()
			.position(|seen| *seen == scope)
			.unwrap_or_else(|| {
				order.push(scope);
				order.len().saturating_sub(1)
			});
		batches
			.entry(index)
			.or_insert_with(|| (scope, Vec::new()))
			.1
			.push(op);
	}

	let mut last = ExitCode::SUCCESS;
	for (scope, ops) in batches.into_values() {
		let summary: Vec<String> = ops.iter().map(Op::label).collect();
		let mut engine = global.engine()?;
		last = execute(
			&mut engine,
			Plan {
				scope,
				ops,
				summary,
			},
			&args.apply,
			&global.telemetry,
		)
		.await?;
		if last != ExitCode::SUCCESS {
			return Ok(last);
		}
		if !args.apply.dry_run {
			drop_applied_scope(scope)?;
		}
	}
	Ok(last)
}

/// Clears the interrupted rebuild without touching a queue the TUI may have
/// saved alongside it.
fn clear_in_progress() -> Result<()> {
	let mut state = PersistedState::load().unwrap_or_default();
	state.in_progress = None;
	state.last_error = None;
	state.save()
}

/// Drops the ops that were just applied, leaving any other scope queued.
fn drop_applied_scope(scope: Target) -> Result<()> {
	let mut state = PersistedState::load().unwrap_or_default();
	state.pending_queue.retain(|op| op.scope() != scope);
	state.last_error = None;
	state.save()
}

async fn recover(
	engine: nixbox_core::Engine,
	saved: &PersistedState,
	index: usize,
	args: &ResumeArgs,
	global: &GlobalArgs,
) -> Result<ExitCode> {
	anyhow::ensure!(
		saved.in_progress.is_none(),
		"An interrupted rebuild is waiting. Run resume first."
	);
	let Some(failure) = saved.last_failure.as_ref() else {
		eprintln!("No recovery actions are available.");
		return Ok(ExitCode::SUCCESS);
	};
	let scope = failure.scope;
	let (mut session, mut events) = nixbox_core::Session::new(engine);
	session = session
		.with_escalation(nixbox_core::rebuild::Escalation::Terminal)
		.with_telemetry(global.telemetry.clone());
	session.restore();
	let remedies = session.remedies();
	if index == 0 {
		if remedies.is_empty() {
			eprintln!("No recovery actions are available.");
		}
		for (index, remedy) in remedies.iter().enumerate() {
			eprintln!("{}  {}", index + 1, remedy.label());
		}
		return Ok(ExitCode::SUCCESS);
	}
	let remedy = remedies
		.into_iter()
		.nth(index - 1)
		.ok_or_else(|| anyhow::anyhow!("Recovery action {index} is unavailable."))?;
	if !crate::apply::confirm(args.apply.yes, scope, &format!("{}?", remedy.label()))? {
		return Ok(ExitCode::SUCCESS);
	}
	session.apply_remedy(remedy).map_err(anyhow::Error::msg)?;
	let mut exit = ExitCode::SUCCESS;
	while session.is_building() {
		let event = tokio::select! {
			event = events.recv() => event.ok_or_else(|| anyhow::anyhow!("Recovery ended without a result."))?,
			_ = tokio::signal::ctrl_c() => {
				session.cancel_build();
				continue;
			}
		};
		match &event {
			nixbox_nix::build::BuildEvent::Line(line) => eprintln!("{line}"),
			nixbox_nix::build::BuildEvent::Nix(log) => {
				for line in log.plain_lines() {
					eprintln!("{line}");
				}
			}
			_ => {}
		}
		if let Some(ended) = session.on_build_event(event) {
			exit = match ended {
				nixbox_core::BuildEnded::Succeeded { .. } => ExitCode::SUCCESS,
				nixbox_core::BuildEnded::Failed { error, .. } => {
					eprintln!("{error}");
					ExitCode::from(crate::apply::EXIT_REBUILD_FAILED)
				}
				nixbox_core::BuildEnded::Cancelled { .. } => ExitCode::from(130),
			};
		}
	}
	Ok(exit)
}
