//! The configuration migration page under Settings > Experimental.
//!
//! Opening the page plans a migration of the selected target's main file in
//! the background and shows the plan's tree. The first two rows verify the
//! plan against an evaluation of both trees and apply it, which rebuilds.

use std::sync::Arc;

use nixbox_core::config_migration::{self, Plan, Verification};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::app::{App, AppEvent};

/// Rows above the plan's lines.
pub(crate) const ACTIONS: usize = 2;
pub(crate) const VERIFY_ROW: usize = 0;
pub(crate) const MIGRATE_ROW: usize = 1;

/// What the page is doing and what it last learned.
#[derive(Default)]
pub(crate) struct MigrationView {
	pub(crate) plan: Option<Arc<Plan>>,
	pub(crate) verification: Option<Arc<Verification>>,
	/// What runs in the background, for the page to show.
	pub(crate) busy: Option<&'static str>,
	pub(crate) error: Option<String>,
	pub(crate) epoch: u64,
	pub(crate) task: Option<JoinHandle<()>>,
}

impl MigrationView {
	/// Stops whatever runs and forgets results, so a late result is dropped.
	pub(crate) fn reset(&mut self) {
		if let Some(task) = self.task.take() {
			task.abort();
		}
		self.epoch = self.epoch.wrapping_add(1);
		self.plan = None;
		self.verification = None;
		self.busy = None;
		self.error = None;
	}

	/// The lines under the action rows.
	pub(crate) fn lines(&self) -> Vec<String> {
		let mut lines = Vec::new();
		if let Some(busy) = self.busy {
			lines.push(format!("  {busy}..."));
		}
		if let Some(error) = &self.error {
			lines.push(format!("  {error}"));
		}
		if let Some(plan) = &self.plan {
			lines.extend(
				config_migration::render(plan, self.verification.as_deref())
					.into_iter()
					.map(|line| format!("  {line}")),
			);
		}
		lines
	}
}

/// A finished background step.
#[derive(Debug, Clone)]
pub(crate) enum Finished {
	Planned(Result<Plan, String>),
	Verified(Result<Verification, String>),
}

/// Plans a migration of the selected target, replacing any earlier plan.
pub(crate) fn start_plan(app: &mut App, tx: &mpsc::Sender<AppEvent>) {
	app.migration.reset();
	app.migration.busy = Some("Mapping the main file and reading option types");
	let epoch = app.migration.epoch;
	let config = app.session.engine.config.clone();
	let target = config.target;
	let tx = tx.clone();
	app.migration.task = Some(tokio::spawn(async move {
		let result = config_migration::plan(&config, target, true)
			.await
			.map_err(|error| format!("{error:#}"));
		let _ = tx
			.send(AppEvent::Migration {
				epoch,
				finished: Box::new(Finished::Planned(result)),
			})
			.await;
	}));
}

/// Enter on one of the action rows.
pub(crate) fn select(app: &mut App, row: usize, tx: &mpsc::Sender<AppEvent>) {
	if app.migration.busy.is_some() {
		app.status = "Wait for the migration page to finish.".into();
		return;
	}
	let Some(plan) = app.migration.plan.clone() else {
		start_plan(app, tx);
		return;
	};
	if plan.changes.is_empty() {
		app.status = "Nothing to migrate.".into();
		return;
	}
	match row {
		VERIFY_ROW => start_verify(app, plan, tx),
		MIGRATE_ROW => migrate(app, &plan),
		_ => {}
	}
}

fn start_verify(app: &mut App, plan: Arc<Plan>, tx: &mpsc::Sender<AppEvent>) {
	app.migration.busy = Some("Evaluating the configuration before and after");
	app.migration.verification = None;
	app.migration.error = None;
	let epoch = app.migration.epoch;
	let config = app.session.engine.config.clone();
	let target = config.target;
	let tx = tx.clone();
	app.migration.task = Some(tokio::spawn(async move {
		let result = config_migration::verify(&config, target, &plan)
			.await
			.map_err(|error| format!("{error:#}"));
		let _ = tx
			.send(AppEvent::Migration {
				epoch,
				finished: Box::new(Finished::Verified(result)),
			})
			.await;
	}));
}

fn migrate(app: &mut App, plan: &Plan) {
	if !app.nixos.staged.is_empty()
		|| app
			.options_panel
			.as_ref()
			.is_some_and(|panel| !panel.staged.is_empty())
	{
		app.status = "Apply or discard staged option edits before migrating.".into();
		return;
	}
	let Some(verification) = &app.migration.verification else {
		app.status = "Verify the preview before migrating.".into();
		return;
	};
	if let Some(problem) = verification.refusal() {
		app.status = problem;
		return;
	}
	let target = app.session.engine.config.target;
	app.status = match app.session.apply_config_migration(target, plan) {
		Ok(label) => {
			app.migration.reset();
			app.mode = crate::app::Mode::Browsing;
			app.tab = crate::app::Tab::Building;
			format!("Migrated. {label} is rebuilding.")
		}
		Err(error) => format!("Migration failed: {error:#}"),
	};
}

/// Takes a finished background step, ignoring ones a reset replaced.
pub(crate) fn on_finished(app: &mut App, epoch: u64, finished: Finished) {
	if epoch != app.migration.epoch {
		return;
	}
	app.migration.task = None;
	app.migration.busy = None;
	match finished {
		Finished::Planned(Ok(plan)) => {
			app.status = if plan.changes.is_empty() {
				"Nothing to migrate.".into()
			} else {
				"Review the plan. Verify compares evaluations. Migrate writes and rebuilds.".into()
			};
			app.migration.plan = Some(Arc::new(plan));
		}
		Finished::Verified(Ok(verification)) => {
			app.status = match verification.refusal() {
				Some(problem) => format!("Verification failed: {problem}."),
				None => "Verified. Migrate writes the files and rebuilds.".into(),
			};
			app.migration.verification = Some(Arc::new(verification));
		}
		Finished::Planned(Err(error)) | Finished::Verified(Err(error)) => {
			app.status = "Configuration migration failed.".into();
			app.migration.error = Some(error);
		}
	}
}
