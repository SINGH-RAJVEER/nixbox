use std::time::Duration;

use nixbox_config::Target;
use nixbox_core::{
	Enqueued, InstalledFlake, flake_choices,
	search::{catalog_cache_path, search_packages},
};
use nixbox_nix::{
	flakes::{FlakeHit, fetch_flake_details, search_flakes_with_progress},
	github::{self, AccessError, DEVICE_URL, Gate, access_error},
	scan::ScanTarget,
	search::PackageCatalog,
};
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::app::{App, AppEvent, InstalledCursor, QueuedOp, Tab};

pub(crate) fn cancel_build(app: &mut App) {
	if app.session.cancel_build() {
		app.status = "Cancelling build...".into();
	}
}

/// Applies the queue now, such as after a failed rebuild paused it.
pub(crate) fn apply_queue(app: &mut App) {
	if app.session.is_building() {
		app.status = "Wait for the running rebuild before applying the queue.".into();
		return;
	}
	if app.session.queue.is_empty() {
		return;
	}
	app.status = match app.session.drain() {
		Some(label) => format!("{label}..."),
		None => "The queued changes could not be written; see the build log.".into(),
	};
	app.tab = Tab::Building;
	app.clamp_installed_selection();
}

/// Updates every flake input and rebuilds the system onto them.
pub(crate) fn update_system(app: &mut App) {
	match app.session.start_update() {
		Some(label) => app.status = format!("{label}..."),
		None => app.status = "Wait for the running rebuild before updating.".into(),
	}
}

/// Rebuilds every target whose quick-installed changes are not active yet.
pub(crate) fn sync_system(app: &mut App) {
	if !app.session.needs_sync() {
		app.status = "The system already matches the configuration.".into();
		return;
	}
	match app.session.sync() {
		Some(label) => app.status = format!("{label}..."),
		None => app.status = "Wait for the running rebuild before syncing.".into(),
	}
}

/// Hands `op` to the session and reports what became of it: started, queued
/// behind the running rebuild, or already waiting.
fn enqueue(app: &mut App, op: QueuedOp, queued: String, duplicate: String) {
	let outcome = app.session.enqueue(op);
	report_enqueue(app, outcome, queued, duplicate);
}

fn report_enqueue(app: &mut App, outcome: Enqueued, queued: String, duplicate: String) {
	match outcome {
		Enqueued::Duplicate => app.status = duplicate,
		Enqueued::Queued => {
			app.status = queued;
			app.tab = Tab::Queue;
		}
		Enqueued::Started(label) => {
			app.status = format!("{label}...");
			app.tab = Tab::Building;
		}
		Enqueued::NotWritten => {
			app.status = "The queued changes could not be written; see the build log.".into();
			app.tab = Tab::Building;
		}
	}
	app.clamp_installed_selection();
}

pub(crate) fn install_selected(app: &mut App, tx: &mpsc::Sender<AppEvent>) {
	if app.package_catalog.as_ref().is_some_and(|catalog| {
		!catalog
			.is_current_for(&app.session.engine.config.home_manager_dir())
			.unwrap_or(false)
	}) {
		app.package_catalog = None;
		prepare_package_catalog(app, tx.clone());
		app.status = "The nixpkgs lock changed; refreshing the package catalog first.".into();
		return;
	}

	let Some(hit) = app.results.get(app.selected).cloned() else {
		app.status = "No selection.".into();
		return;
	};

	let scope = app.session.engine.config.target;
	let attr = hit.attr.clone();
	if app.session.engine.is_tracked(&attr, scope)
		|| app.session.queue.iter().any(|op| matches!(op, QueuedOp::Install { hit, scope: queued } if hit.attr == attr && *queued == scope))
	{
		app.status = format!("{attr} already tracked or queued.");
		return;
	}
	if app.install_checking {
		return;
	}
	let op = QueuedOp::Install { hit, scope };
	let config = app.session.engine.config.clone();
	if config.flake_file().is_file() {
		app.install_checking = true;
		app.status = format!("Checking {attr}...");
		let tx = tx.clone();
		tokio::spawn(async move {
			let reports = nixbox_core::preflight::package_reports(&config, scope, &[attr])
				.await
				.unwrap_or_default();
			let _ = tx
				.send(AppEvent::InstallChecked {
					identity: config.identity(),
					op: Box::new(op),
					reports,
				})
				.await;
		});
	} else {
		install_checked(app, op, &[]);
	}
}

pub(crate) fn install_checked(
	app: &mut App,
	op: QueuedOp,
	reports: &[nixbox_nix::preflight::PackageReport],
) {
	let QueuedOp::Install { hit, scope } = &op else {
		return;
	};
	let attr = hit.attr.clone();
	let mut messages: Vec<_> = app.session.history_warning(&op).into_iter().collect();
	let mut fixes = Vec::new();
	for warning in nixbox_core::preflight::warnings_from(&app.session.engine, *scope, reports) {
		messages.push(warning.message);
		nixbox_core::preflight::merge_fixes(&mut fixes, warning.fixes);
	}

	if messages.is_empty() {
		enqueue(
			app,
			op,
			format!("Queued install: {attr}."),
			format!("{attr} already tracked or queued."),
		);
	} else {
		app.install_warning = Some((op, messages.join("\n"), fixes));
	}
}

pub(crate) fn confirm_install_warning(app: &mut App, apply_fix: bool) {
	let Some((op, _, fixes)) = app.install_warning.take() else {
		return;
	};
	let mut ops = Vec::new();
	if apply_fix && !fixes.is_empty() {
		ops.push(QueuedOp::SetOptions {
			scope: op.scope(),
			changes: fixes,
		});
	}
	ops.push(op);
	let outcome = app.session.enqueue_all(ops);
	report_enqueue(
		app,
		outcome,
		"Queued install.".into(),
		"Already queued.".into(),
	);
}

pub(crate) fn install_selected_flake(app: &mut App) {
	let Some(details) = app.flake_details.clone() else {
		app.status = "Wait for flake details before installing.".into();
		return;
	};
	let scope = app.session.engine.config.target;
	let choices = flake_choices(&details, scope);
	if choices.len() > 1 {
		app.flake_picker = Some(0);
		app.status = format!("Choose an output from {}.", details.repo);
		return;
	}
	let Some(choice) = choices.first() else {
		app.status = format!(
			"{} has no installable package for this system or compatible {} module.",
			details.repo,
			scope.label()
		);
		return;
	};
	enqueue(
		app,
		choice.operation(details.repo.clone(), scope),
		format!("Queued {}#{}.", details.repo, choice.path),
		format!("{}#{} is already queued.", details.repo, choice.path),
	);
}

pub(crate) fn confirm_flake_choice(app: &mut App) {
	let Some(index) = app.flake_picker.take() else {
		return;
	};
	let Some(details) = app.flake_details.clone() else {
		return;
	};
	let scope = app.session.engine.config.target;
	let Some(choice) = flake_choices(&details, scope).get(index).cloned() else {
		return;
	};
	enqueue(
		app,
		choice.operation(details.repo.clone(), scope),
		format!("Queued {}#{}.", details.repo, choice.path),
		format!("{}#{} is already queued.", details.repo, choice.path),
	);
}

pub(crate) fn uninstall_selected(app: &mut App) {
	let Some(cursor) = app.installed_cursor() else {
		app.status = "No selection.".into();
		return;
	};
	let pkg = match cursor {
		InstalledCursor::Managed(p) => p,
		InstalledCursor::Flake(flake) => {
			uninstall_flake(app, flake);
			return;
		}
		InstalledCursor::External(ep) => {
			app.status = format!(
				"{} is external (in {}) — press m to migrate first.",
				ep.name, ep.source_attr,
			);
			return;
		}
	};

	let scope = pkg.scope;
	let name = pkg.name;
	enqueue(
		app,
		QueuedOp::Uninstall {
			name: name.clone(),
			scope,
		},
		format!("Queued remove: {} [{}].", name, scope.tag()),
		format!("{name} already queued for removal."),
	);
}

/// Queues removal of one flake output. The engine takes it out of whichever
/// file declares it and drops the flake's input once nothing uses it.
fn uninstall_flake(app: &mut App, flake: InstalledFlake) {
	let name = flake.name();
	if !flake.removable {
		app.status = format!(
			"{} shares a line in {} with other entries; remove it manually.",
			name,
			flake.declared_in.as_deref().unwrap_or("your config"),
		);
		return;
	}
	let scope = flake.scope;
	enqueue(
		app,
		QueuedOp::UninstallFlakeOutput {
			input: flake.input,
			output: flake.output,
			scope,
		},
		format!("Queued remove: {} [{}].", name, scope.tag()),
		format!("{name} already queued for removal."),
	);
}

pub(crate) fn migrate_selected(app: &mut App) {
	let Some(cursor) = app.installed_cursor() else {
		app.status = "No selection.".into();
		return;
	};
	let ep = match cursor {
		InstalledCursor::External(ep) => ep,
		InstalledCursor::Managed(p) => {
			app.status = format!("{} is already managed — press d to uninstall.", p.name);
			return;
		}
		InstalledCursor::Flake(flake) => {
			let name = flake.name();
			if !flake.migratable() {
				app.status = format!(
					"{name} cannot be migrated automatically. It needs a dedicated package line and a GitHub input."
				);
				return;
			}
			if let nixbox_nix::manifest::FlakeOutput::Package(package) = flake.output {
				enqueue(
					app,
					QueuedOp::MigrateFlakePackage {
						input: flake.input,
						package,
						scope: flake.scope,
					},
					format!("Queued migrate: {name} [{}].", flake.scope.tag()),
					format!("{name} already queued for migration."),
				);
			}
			return;
		}
	};
	if !ep.migratable {
		app.status = format!(
			"{} is on a same-line list in {}; remove it manually.",
			ep.name, ep.source_attr,
		);
		return;
	}
	let scope = match ep.scope {
		ScanTarget::HomeManager => Target::HomeManager,
		ScanTarget::Nixos => Target::NixosSystem,
	};
	let name = ep.name;
	enqueue(
		app,
		QueuedOp::Migrate {
			names: vec![name.clone()],
			scope,
		},
		format!("Queued migrate: {} [{}].", name, scope.tag()),
		format!("{name} already queued for migration."),
	);
}

/// Moves the selected hand-declared package into the other target's managed
/// file, e.g. a font declared in home.nix into the NixOS system packages.
pub(crate) fn migrate_selected_across(app: &mut App) {
	let Some(InstalledCursor::External(ep)) = app.installed_cursor() else {
		app.status = "Only packages declared in your config can move to the other target.".into();
		return;
	};
	if !ep.migratable {
		app.status = format!(
			"{} is on a same-line list in {}; remove it manually.",
			ep.name, ep.source_attr,
		);
		return;
	}
	let from = match ep.scope {
		ScanTarget::HomeManager => Target::HomeManager,
		ScanTarget::Nixos => Target::NixosSystem,
	};
	let scope = from.other();
	if !app.session.engine.has_main_file(scope) {
		app.status = format!("{} is not configured on this machine.", scope.label());
		return;
	}
	let name = ep.name;
	enqueue(
		app,
		QueuedOp::MigrateAcross {
			names: vec![name.clone()],
			from,
			scope,
		},
		format!(
			"Queued migrate: {name} [{} -> {}].",
			from.tag(),
			scope.tag()
		),
		format!("{name} already queued for migration."),
	);
}

pub(crate) fn migrate_all(app: &mut App) {
	let ops = app.session.migrate_all_ops();
	if ops.is_empty() {
		app.status = "No external packages or flake outputs left to migrate.".into();
		return;
	}
	let count = |target: Target| {
		ops.iter()
			.filter_map(|op| match op {
				QueuedOp::Migrate { names, scope } if *scope == target => Some(names.len()),
				QueuedOp::MigrateFlakePackage { scope, .. } if *scope == target => Some(1),
				_ => None,
			})
			.sum::<usize>()
	};
	let summary = format!(
		"Queued migrate-all ({} hm, {} nixos).",
		count(Target::HomeManager),
		count(Target::NixosSystem),
	);
	let outcome = app.session.enqueue_all(ops);
	app.tab = if matches!(outcome, Enqueued::Queued) {
		Tab::Queue
	} else {
		Tab::Building
	};
	app.status = summary;
	app.clamp_installed_selection();
}

pub(crate) fn prepare_package_catalog(app: &mut App, tx: mpsc::Sender<AppEvent>) {
	if let Some(task) = app.catalog_task.take() {
		task.abort();
	}

	let Some(cache_path) = catalog_cache_path() else {
		app.catalog_loading = false;
		return;
	};
	let config_dir = app.session.engine.config.home_manager_dir();
	app.catalog_loading = true;
	app.catalog_task = Some(tokio::spawn(async move {
		match PackageCatalog::load_or_build(&config_dir, &cache_path).await {
			Ok(catalog) => {
				let _ = tx
					.send(AppEvent::CatalogReady(std::sync::Arc::new(catalog)))
					.await;
			}
			Err(error) => {
				let _ = tx.send(AppEvent::CatalogFailed(error.to_string())).await;
			}
		}
	}));
}

pub(crate) fn schedule_search(app: &mut App, tx: mpsc::Sender<AppEvent>) {
	if let Some(task) = app.search_task.take() {
		task.abort();
	}

	let query = app.input.value().to_string();
	if query.is_empty() {
		app.search_epoch += 1;
		app.searching = false;
		app.results.clear();
		app.selected = 0;
		app.latest_query = String::new();
		app.status = "Type to search packages.".into();
		return;
	}
	app.searching = true;
	app.search_epoch += 1;
	let epoch = app.search_epoch;
	let channel = app.session.engine.config.channel.clone();
	app.latest_query = query.clone();

	if app.catalog_loading {
		app.status = "Preparing package catalog for your locked nixpkgs revision...".into();
		return;
	}

	if app.package_catalog.as_ref().is_some_and(|catalog| {
		!catalog
			.is_current_for(&app.session.engine.config.home_manager_dir())
			.unwrap_or(false)
	}) {
		app.package_catalog = None;
		prepare_package_catalog(app, tx);
		app.status = "The nixpkgs lock changed; refreshing the package catalog...".into();
		return;
	}

	let catalog = app.package_catalog.clone();

	app.search_task = Some(tokio::spawn(async move {
		sleep(Duration::from_millis(180)).await;
		match search_packages(catalog, &channel, query).await {
			Ok(hits) => {
				let _ = tx.send(AppEvent::SearchDone { epoch, hits }).await;
			}
			Err(e) => {
				let _ = tx
					.send(AppEvent::SearchFailed {
						epoch,
						error: e.to_string(),
					})
					.await;
			}
		}
	}));
}

pub(crate) fn schedule_flake_search(app: &mut App, tx: mpsc::Sender<AppEvent>) {
	if let Some(task) = app.flake_search_task.take() {
		task.abort();
	}
	if let Some(task) = app.flake_detail_task.take() {
		task.abort();
	}

	let query = app.flake_input.value().trim().to_string();
	if query.is_empty() {
		app.flake_search_epoch += 1;
		app.flake_detail_epoch += 1;
		app.flake_searching = false;
		app.flake_detail_loading = false;
		app.flake_results.clear();
		app.flake_details = None;
		app.flake_selected = 0;
		app.flake_query.clear();
		app.status = "Search GitHub for flakes by content or project name.".into();
		return;
	}

	// The query runs once GitHub is reachable.
	if app.github != Gate::Open {
		app.flake_search_epoch += 1;
		app.flake_detail_epoch += 1;
		app.flake_searching = false;
		app.flake_detail_loading = false;
		app.flake_query = query;
		return;
	}

	app.flake_searching = true;
	app.flake_detail_loading = false;
	app.flake_search_epoch += 1;
	let epoch = app.flake_search_epoch;
	app.flake_query = query.clone();
	app.flake_search_task = Some(tokio::spawn(async move {
		sleep(Duration::from_millis(250)).await;
		let progress_tx = tx.clone();
		// Progress is best effort; the final result is always delivered.
		let progress = move |hits| {
			let _ = progress_tx.try_send(AppEvent::FlakeSearchProgress { epoch, hits });
		};
		match search_flakes_with_progress(&query, progress).await {
			Ok(hits) => {
				let _ = tx.send(AppEvent::FlakeSearchDone { epoch, hits }).await;
			}
			Err(error) => {
				let event = match access_error(&error) {
					Some(problem) => AppEvent::GithubAccess(Some(problem)),
					None => AppEvent::FlakeSearchFailed {
						epoch,
						error: error.to_string(),
					},
				};
				let _ = tx.send(event).await;
			}
		}
	}));
}

pub(crate) fn check_github_access(tx: mpsc::Sender<AppEvent>) {
	tokio::spawn(async move {
		let _ = tx
			.send(AppEvent::GithubAccess(github::access().await))
			.await;
	});
}

/// Puts the browser behind a sign-in prompt, or lets it through again. A
/// sign-in under way is left to finish.
pub(crate) fn on_github_access(
	app: &mut App,
	problem: Option<AccessError>,
	tx: mpsc::Sender<AppEvent>,
) {
	if matches!(app.github, Gate::SigningIn { .. }) {
		return;
	}
	let Some(problem) = problem else {
		if app.github != Gate::Open {
			app.github = Gate::Open;
			app.status = "GitHub is ready.".into();
			schedule_flake_search(app, tx);
		}
		return;
	};
	app.status = match problem {
		AccessError::Missing => github::INSTALL_HINT.into(),
		AccessError::SignedOut => "Press Enter to sign in to GitHub.".into(),
	};
	// A failed sign-in keeps its reason through a recheck.
	if !(problem == AccessError::SignedOut && matches!(app.github, Gate::SignedOut { .. })) {
		app.github = problem.into();
	}
	if let Some(task) = app.flake_search_task.take() {
		task.abort();
	}
	if let Some(task) = app.flake_detail_task.take() {
		task.abort();
	}
	app.flake_search_epoch += 1;
	app.flake_detail_epoch += 1;
	app.flake_searching = false;
	app.flake_detail_loading = false;
	app.flake_results.clear();
	app.flake_details = None;
	app.flake_picker = None;
	app.flake_selected = 0;
}

/// Enter on a blocked flake browser: starts the sign-in, reopens the browser
/// page for one under way, or looks again for `gh`.
pub(crate) fn continue_github_sign_in(app: &mut App, tx: &mpsc::Sender<AppEvent>) {
	match app.github {
		Gate::Open => {}
		Gate::Missing => check_github_access(tx.clone()),
		Gate::SigningIn { ref code } => {
			if code.is_some() {
				github::open_url(DEVICE_URL);
			}
		}
		Gate::SignedOut { .. } => {
			app.github = Gate::SigningIn { code: None };
			app.status = "Starting GitHub sign-in...".into();
			let tx = tx.clone();
			app.github_task = Some(tokio::spawn(async move {
				let code_tx = tx.clone();
				let result = github::login(move |code| {
					let _ = code_tx.try_send(AppEvent::GithubCode(code));
				})
				.await
				.map_err(|error| error.to_string());
				let _ = tx.send(AppEvent::GithubSignedIn(result)).await;
			}));
		}
	}
}

pub(crate) fn cancel_github_sign_in(app: &mut App) {
	if let Some(task) = app.github_task.take() {
		task.abort();
	}
	app.github = Gate::SignedOut { error: None };
	app.status = "GitHub sign-in cancelled.".into();
}

/// Shows a new ranking of search results. The selection follows its
/// repository as the list re-sorts, so details already shown or loading stay
/// valid; only a selection that left the list loads new details.
pub(crate) fn show_flake_hits(app: &mut App, hits: Vec<FlakeHit>, tx: mpsc::Sender<AppEvent>) {
	let selected = app
		.flake_results
		.get(app.flake_selected)
		.map(|hit| hit.repo.clone());
	app.flake_results = hits;
	match selected.and_then(|repo| app.flake_results.iter().position(|hit| hit.repo == repo)) {
		Some(index) => app.flake_selected = index,
		None => {
			app.flake_selected = 0;
			app.flake_details = None;
			schedule_flake_details(app, tx);
		}
	}
}

pub(crate) fn schedule_flake_details(app: &mut App, tx: mpsc::Sender<AppEvent>) {
	app.flake_picker = None;
	app.flake_details_scroll = 0;
	let Some(hit) = app.flake_results.get(app.flake_selected).cloned() else {
		app.flake_details = None;
		app.flake_detail_loading = false;
		return;
	};
	if let Some(task) = app.flake_detail_task.take() {
		task.abort();
	}

	app.flake_detail_epoch += 1;
	let epoch = app.flake_detail_epoch;
	app.flake_detail_loading = true;
	app.flake_details = None;
	app.flake_detail_task = Some(tokio::spawn(async move {
		match fetch_flake_details(&hit).await {
			Ok(details) => {
				let _ = tx
					.send(AppEvent::FlakeDetailsDone {
						epoch,
						details: Box::new(details),
					})
					.await;
			}
			Err(error) => {
				let event = match access_error(&error) {
					Some(problem) => AppEvent::GithubAccess(Some(problem)),
					None => AppEvent::FlakeDetailsFailed {
						epoch,
						error: error.to_string(),
					},
				};
				let _ = tx.send(event).await;
			}
		}
	}));
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::app::tests::{hit, test_app};
	use crate::vim::VimInput;
	use nixbox_core::Op;
	use nixbox_nix::flakes::{FlakeDetails, FlakePackage};
	use tokio::sync::{mpsc, oneshot};
	use tokio::time::timeout;

	#[tokio::test]
	async fn a_signed_out_browser_holds_the_query_until_github_is_ready() {
		let mut app = test_app();
		app.tab = Tab::Flakes;
		let (tx, _rx) = mpsc::channel(8);
		on_github_access(&mut app, Some(AccessError::SignedOut), tx.clone());
		app.flake_input = VimInput::new("stylix".into());
		schedule_flake_search(&mut app, tx.clone());
		assert!(!app.flake_searching);
		assert!(app.flake_search_task.is_none());
		on_github_access(&mut app, None, tx);
		assert_eq!(app.github, Gate::Open);
		assert!(app.flake_searching);
		if let Some(task) = app.flake_search_task.take() {
			task.abort();
		}
	}

	#[tokio::test]
	async fn empty_query_clears_results_and_does_not_spawn_search() {
		let (tx, _rx) = mpsc::channel(1);
		let mut app = test_app();
		app.input = VimInput::new(String::new());
		app.results = vec![hit("ripgrep")];
		app.selected = 4;
		app.searching = true;
		app.latest_query = "ripgrep".into();

		schedule_search(&mut app, tx);

		assert_eq!(app.search_epoch, 1);
		assert!(!app.searching);
		assert!(app.results.is_empty());
		assert_eq!(app.selected, 0);
		assert_eq!(app.latest_query, "");
		assert_eq!(app.status, "Type to search packages.");
		assert!(app.search_task.is_none());
	}

	#[tokio::test]
	async fn new_query_aborts_previous_pending_search_task() {
		struct NotifyOnDrop(Option<oneshot::Sender<()>>);

		impl Drop for NotifyOnDrop {
			fn drop(&mut self) {
				if let Some(tx) = self.0.take() {
					let _ = tx.send(());
				}
			}
		}

		let (tx, _rx) = mpsc::channel(1);
		let (dropped_tx, dropped_rx) = oneshot::channel();
		let mut app = test_app();
		app.input = VimInput::new("ripgrep".into());
		app.search_task = Some(tokio::spawn(async move {
			let _guard = NotifyOnDrop(Some(dropped_tx));
			std::future::pending::<()>().await;
		}));
		tokio::task::yield_now().await;

		schedule_search(&mut app, tx);

		timeout(Duration::from_secs(1), dropped_rx)
			.await
			.expect("old search task should be aborted")
			.expect("drop notification should be sent");
		assert_eq!(app.search_epoch, 1);
		assert!(app.searching);
		assert_eq!(app.latest_query, "ripgrep");
		assert!(app.search_task.is_some());
	}

	#[tokio::test]
	async fn cancel_build_signals_active_rebuild() {
		let mut app = test_app();
		let cancel_rx = app.session.fake_build(Target::HomeManager, "build");

		cancel_build(&mut app);

		cancel_rx.await.expect("build should be signalled");
		assert!(app.session.is_building());
		assert_eq!(app.status, "Cancelling build...");
	}

	#[tokio::test]
	async fn installing_during_a_rebuild_queues_behind_it() {
		let (tx, mut rx) = mpsc::channel(1);
		let mut app = test_app();
		let _cancel = app.session.fake_build(Target::HomeManager, "build");
		app.results = vec![hit("ripgrep")];

		install_selected(&mut app, &tx);
		if app.install_checking {
			let event = rx.recv().await.expect("metadata check completes");
			crate::handlers::handle_app_event(&mut app, &tx, event);
		}
		install_selected(&mut app, &tx);

		assert_eq!(app.session.queue.len(), 1);
		assert_eq!(app.tab, Tab::Queue);
		assert_eq!(app.status, "ripgrep already tracked or queued.");
	}

	#[test]
	fn flake_picker_queues_only_the_confirmed_output() {
		let mut app = test_app();
		let _cancel = app.session.fake_build(Target::NixosSystem, "build");
		app.flake_details = Some(FlakeDetails {
			repo: "owner/repo".into(),
			repo_url: String::new(),
			path: "flake.nix".into(),
			description: None,
			stars: 0,
			topics: Vec::new(),
			homepage: None,
			default_branch: "main".into(),
			pushed_at: None,
			archived: false,
			inputs: Vec::new(),
			outputs: Vec::new(),
			output_entries: Vec::new(),
			system: "x86_64-linux".into(),
			packages: vec![FlakePackage {
				attr: "default".into(),
				name: "pkg".into(),
				version: String::new(),
			}],
			modules: vec!["nixosModules.server".into()],
			nixos_module: None,
			home_manager_module: None,
		});

		install_selected_flake(&mut app);
		assert_eq!(app.flake_picker, Some(0));
		assert!(app.session.queue.is_empty());
		app.flake_picker = Some(1);
		confirm_flake_choice(&mut app);
		assert_eq!(app.flake_picker, None);
		assert_eq!(app.session.queue.len(), 1);
		assert!(
			matches!(app.session.queue.front(), Some(Op::InstallFlake { module, .. }) if module == "nixosModules.server")
		);
	}
}
