use crossterm::event::{Event as CtEvent, KeyCode, KeyEventKind, KeyModifiers};
use nixbox_config::{IndentStyle, InputMode};
use nixbox_core::{BuildEnded, flake_choices};
use nixbox_nix::github::{DEVICE_URL, Gate, open_url};
use nixbox_nix::search::MAX_SEARCH_RESULTS;
use tokio::sync::mpsc;

use crate::app::{
	App, AppEvent, CHANNELS, INPUT_MODES, Mode, NIX_INDENTS, SettingsPage, TARGETS, Tab,
	nix_indent_label,
};
use crate::nav::{
	cycle_tab, cycle_tab_back, move_flake_selection, move_installed_selection, move_selection,
	open_settings,
};
use crate::ops::{
	apply_queue, cancel_build, confirm_flake_choice, install_selected, install_selected_flake,
	migrate_all, migrate_selected, migrate_selected_across, schedule_flake_details,
	schedule_flake_search, schedule_search, show_flake_hits, sync_system, uninstall_selected,
	update_system,
};
use crate::options::{
	handle_panel_key, on_build_ended, on_options_failed, on_options_loaded, open_options_panel,
};
use crate::theme;
use crate::vim::{VimInput, VimMode};

pub(crate) fn handle_terminal_event(app: &mut App, tx: &mpsc::Sender<AppEvent>, ev: CtEvent) {
	let previous = app.tab;
	handle_key_event(app, tx, ev);
	// Signing in may have happened elsewhere since the last visit.
	if app.tab == Tab::Flakes && previous != Tab::Flakes && !app.should_quit {
		crate::ops::check_github_access(tx.clone());
	}
	// Any key may have switched tabs; the NixOS tab loads on its first visit.
	if app.tab == Tab::Nixos && !app.should_quit {
		crate::nixos::ensure_loaded(app, tx);
	}
}

fn handle_key_event(app: &mut App, tx: &mpsc::Sender<AppEvent>, ev: CtEvent) {
	let CtEvent::Key(key) = ev else { return };
	if key.kind != KeyEventKind::Press {
		return;
	}
	if app.repository.busy {
		if app.mode == Mode::SettingsSelect
			&& matches!(
				app.settings_page,
				SettingsPage::Telemetry | SettingsPage::TelemetryPreview
			) {
			handle_settings_select(app, tx, key.code, key.modifiers);
			return;
		}
		if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
			app.mode = Mode::SettingsSelect;
			app.settings_page = SettingsPage::Telemetry;
			app.settings_cursor = usize::from(app.session.engine.config.telemetry.enabled);
			return;
		}
		crate::repository::handle_key(app, tx, key);
		return;
	}

	if let Some(input) = active_input(app)
		&& input.mode() == VimMode::Normal
		&& key.code != KeyCode::Char('d')
	{
		input.clear_pending_d();
	}

	if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
		app.mode = Mode::Browsing;
		app.flake_picker = None;
		crate::nav::set_tab(app, Tab::Vcs);
		crate::repository::ensure_loaded(app, tx);
		return;
	}

	if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
		app.should_quit = true;
		return;
	}

	if let Some((_, _, fixes)) = &app.install_warning {
		match key.code {
			KeyCode::Esc => app.install_warning = None,
			KeyCode::Char('i') => crate::ops::confirm_install_warning(app, false),
			KeyCode::Char('f') if !fixes.is_empty() => {
				crate::ops::confirm_install_warning(app, true)
			}
			_ => {}
		}
		return;
	}

	if let Mode::SettingsSelect = app.mode {
		handle_settings_select(app, tx, key.code, key.modifiers);
		return;
	}
	if app.tab == Tab::Vcs {
		match key.code {
			KeyCode::Tab => cycle_tab(app),
			KeyCode::BackTab => cycle_tab_back(app),
			_ => crate::repository::handle_key(app, tx, key),
		}
		return;
	}

	if let Some(index) = app.flake_picker {
		let count = app.flake_details.as_ref().map_or(0, |details| {
			flake_choices(details, app.session.engine.config.target).len()
		});
		match key.code {
			KeyCode::Esc => app.flake_picker = None,
			KeyCode::Down | KeyCode::Char('j') if count > 0 => {
				app.flake_picker = Some((index + 1) % count)
			}
			KeyCode::Up | KeyCode::Char('k') if count > 0 => {
				app.flake_picker = Some((index + count - 1) % count)
			}
			KeyCode::Enter => confirm_flake_choice(app),
			_ => {}
		}
		return;
	}

	if app.tab == Tab::Flakes {
		match key.code {
			KeyCode::Esc if matches!(app.github, Gate::SigningIn { .. }) => {
				crate::ops::cancel_github_sign_in(app);
				return;
			}
			KeyCode::Enter if app.github != Gate::Open => {
				crate::ops::continue_github_sign_in(app, tx);
				return;
			}
			KeyCode::PageDown => {
				app.flake_details_scroll = app.flake_details_scroll.saturating_add(10)
			}
			KeyCode::PageUp => {
				app.flake_details_scroll = app.flake_details_scroll.saturating_sub(10)
			}
			_ => {}
		}
		if matches!(key.code, KeyCode::PageDown | KeyCode::PageUp) {
			return;
		}
	}

	if app.options_panel_active() && handle_panel_key(app, tx, key) {
		return;
	}

	if app.tab == Tab::Nixos && crate::nixos::handle_key(app, tx, key) {
		return;
	}

	if key.code == KeyCode::Esc
		&& app.session.engine.config.input_mode == InputMode::Vim
		&& let Some(input) = active_input(app)
		&& input.mode() != VimMode::Normal
	{
		input.handle_event(&ev);
		return;
	}

	match key.code {
		KeyCode::Tab => {
			cycle_tab(app);
			if app.tab == Tab::Vcs {
				crate::repository::ensure_loaded(app, tx);
			}
			return;
		}
		KeyCode::BackTab => {
			cycle_tab_back(app);
			if app.tab == Tab::Vcs {
				crate::repository::ensure_loaded(app, tx);
			}
			return;
		}
		KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
			open_settings(app);
			return;
		}
		KeyCode::Esc => {
			app.should_quit = true;
			return;
		}
		_ => {}
	}

	let vim = app.session.engine.config.input_mode == InputMode::Vim;
	let Some(input) = active_input(app) else {
		if app.tab == Tab::Building {
			match key.code {
				KeyCode::Char('c') => cancel_build(app),
				KeyCode::Char('u') => update_system(app),
				KeyCode::Char('s') => sync_system(app),
				KeyCode::Char(digit @ '1'..='9') if !app.session.is_building() => {
					let index = digit as usize - '1' as usize;
					if let Some(remedy) = app.session.remedies().into_iter().nth(index) {
						let label = remedy.label();
						app.status = match app.session.apply_remedy(remedy) {
							Ok(nixbox_core::Enqueued::NotWritten) => {
								"See the build log for the result.".into()
							}
							Ok(_) => label,
							Err(error) => error,
						};
						app.clamp_installed_selection();
					}
				}
				_ => {}
			}
		}
		if app.tab == Tab::Queue && key.code == KeyCode::Char('a') {
			apply_queue(app);
		}
		return;
	};
	if !vim && input.mode() != VimMode::Insert {
		input.enter_insert_before();
	}
	let mode = input.mode();
	let normal = vim && mode == VimMode::Normal;
	let delta = match key.code {
		KeyCode::Down if mode != VimMode::Visual => Some(1),
		KeyCode::Up if mode != VimMode::Visual => Some(-1),
		KeyCode::Char('j') if normal => Some(1),
		KeyCode::Char('k') if normal => Some(-1),
		_ => None,
	};
	if let Some(delta) = delta {
		match app.tab {
			Tab::Search => move_selection(app, delta),
			Tab::Flakes => {
				move_flake_selection(app, delta);
				schedule_flake_details(app, tx.clone());
			}
			Tab::Installed => move_installed_selection(app, delta),
			_ => {}
		}
		return;
	}
	match key.code {
		KeyCode::Enter if mode != VimMode::Visual => match app.tab {
			Tab::Search => install_selected(app, tx),
			Tab::Flakes => install_selected_flake(app),
			Tab::Installed => open_options_panel(app, tx),
			_ => {}
		},
		KeyCode::Delete if app.tab == Tab::Installed && normal => {
			uninstall_selected(app);
		}
		KeyCode::Char('m') if app.tab == Tab::Installed && normal => {
			migrate_selected(app);
		}
		KeyCode::Char('M') if app.tab == Tab::Installed && normal => {
			migrate_all(app);
		}
		KeyCode::Char('o') if app.tab == Tab::Installed && normal => {
			migrate_selected_across(app);
		}
		_ => {
			if let Some(input) = active_input(app)
				&& input.handle_event(&ev)
			{
				match app.tab {
					Tab::Search => schedule_search(app, tx.clone()),
					Tab::Flakes => schedule_flake_search(app, tx.clone()),
					Tab::Installed => app.clamp_installed_selection(),
					Tab::Nixos => crate::nixos::refilter(app),
					_ => {}
				}
			}
		}
	}
}

fn active_input(app: &mut App) -> Option<&mut VimInput> {
	match app.tab {
		Tab::Search => Some(&mut app.input),
		Tab::Flakes => Some(&mut app.flake_input),
		Tab::Installed => Some(&mut app.installed_input),
		Tab::Nixos => Some(&mut app.nixos_input),
		Tab::Building | Tab::Queue | Tab::Vcs => None,
	}
}

fn handle_settings_select(
	app: &mut App,
	tx: &mpsc::Sender<AppEvent>,
	code: KeyCode,
	modifiers: KeyModifiers,
) {
	if matches!(code, KeyCode::Char('s')) && modifiers.contains(KeyModifiers::CONTROL) {
		app.mode = Mode::Browsing;
		app.status = "Settings closed.".into();
		if app.settings_page == SettingsPage::Migration {
			app.migration.reset();
		}
		return;
	}

	match code {
		KeyCode::Up | KeyCode::Char('k')
			if matches!(code, KeyCode::Up)
				|| app.session.engine.config.input_mode == InputMode::Vim =>
		{
			let n = settings_option_count(app, app.settings_page);
			app.settings_cursor = app.settings_cursor.checked_sub(1).unwrap_or(n - 1);
		}
		KeyCode::Down | KeyCode::Char('j')
			if matches!(code, KeyCode::Down)
				|| app.session.engine.config.input_mode == InputMode::Vim =>
		{
			app.settings_cursor =
				(app.settings_cursor + 1) % settings_option_count(app, app.settings_page);
		}
		KeyCode::Enter => select_setting(app, tx),
		KeyCode::Esc => close_settings_page(app),
		_ => {}
	}
}

const QUICK_INSTALL_ROW: usize = 0;
const CONFIG_MIGRATION_ROW: usize = 1;
const OPEN_MIGRATION_ROW: usize = 2;
const NIX_INDENT_ROW: usize = 8;

fn settings_option_count(app: &App, page: SettingsPage) -> usize {
	match page {
		SettingsPage::Main => NIX_INDENT_ROW + 1,
		SettingsPage::Experimental => 2 + usize::from(app.session.engine.config.config_migration),
		SettingsPage::Migration => crate::migration::ACTIONS + app.migration.lines().len(),
		SettingsPage::Configurations => app.configuration_choices.len().max(1),
		SettingsPage::Shortcuts => {
			crate::shortcuts::lines(app.session.engine.config.input_mode).len()
		}
		SettingsPage::InputMode => INPUT_MODES.len(),
		SettingsPage::Theme => theme::ALL.len(),
		SettingsPage::Target => TARGETS.len(),
		SettingsPage::Channel => CHANNELS.len(),
		SettingsPage::NixIndent => NIX_INDENTS.len(),
		SettingsPage::Telemetry => 5,
		SettingsPage::TelemetryPreview => nixbox_core::telemetry::preview()
			.unwrap_or_default()
			.lines()
			.count()
			.max(1),
	}
}

fn select_setting(app: &mut App, tx: &mpsc::Sender<AppEvent>) {
	if app.settings_page == SettingsPage::Main {
		app.settings_page = match app.settings_cursor {
			0 => SettingsPage::InputMode,
			1 => SettingsPage::Theme,
			2 => SettingsPage::Target,
			3 => SettingsPage::Channel,
			4 => SettingsPage::Telemetry,
			5 => SettingsPage::Configurations,
			6 => SettingsPage::Experimental,
			NIX_INDENT_ROW => SettingsPage::NixIndent,
			_ => SettingsPage::Shortcuts,
		};
		app.settings_cursor = match app.settings_page {
			SettingsPage::InputMode => INPUT_MODES
				.iter()
				.position(|mode| *mode == app.session.engine.config.input_mode)
				.unwrap_or(0),
			SettingsPage::Theme => app.theme_index,
			SettingsPage::Target => TARGETS
				.iter()
				.position(|target| *target == app.session.engine.config.target)
				.unwrap_or(0),
			SettingsPage::Channel => CHANNELS
				.iter()
				.position(|channel| *channel == app.session.engine.config.channel)
				.unwrap_or(0),
			SettingsPage::Main => 0,
			SettingsPage::Configurations => app
				.configuration_choices
				.iter()
				.position(|choice| choice.selected(&app.session.engine.config))
				.unwrap_or(0),
			SettingsPage::Telemetry => usize::from(app.session.engine.config.telemetry.enabled),
			SettingsPage::NixIndent => {
				let format = app.session.engine.config.nix_format;
				NIX_INDENTS
					.iter()
					.position(|&(indent, width)| {
						indent == format.indent
							&& (indent == IndentStyle::Tabs || width == format.indent_width)
					})
					.unwrap_or(0)
			}
			SettingsPage::TelemetryPreview
			| SettingsPage::Shortcuts
			| SettingsPage::Experimental
			| SettingsPage::Migration => 0,
		};
		app.status = if app.settings_page == SettingsPage::Shortcuts {
			"Keyboard shortcuts for the current input mode. Esc returns.".into()
		} else {
			"↑/↓ select  ·  Enter confirm  ·  Esc back".into()
		};
		return;
	}
	// Experimental switches toggle in place, like the telemetry options.
	if app.settings_page == SettingsPage::Experimental {
		match app.settings_cursor {
			QUICK_INSTALL_ROW => toggle_quick_install(app),
			CONFIG_MIGRATION_ROW => toggle_config_migration(app),
			OPEN_MIGRATION_ROW if app.session.engine.config.config_migration => {
				app.settings_page = SettingsPage::Migration;
				app.settings_cursor = 0;
				crate::migration::start_plan(app, tx);
				app.status = "Planning the migration of the selected target. Esc returns.".into();
			}
			_ => {}
		}
		return;
	}
	if app.settings_page == SettingsPage::Migration {
		if app.settings_cursor < crate::migration::ACTIONS {
			crate::migration::select(app, app.settings_cursor, tx);
		}
		return;
	}
	// The shortcut reference is read-only; Enter does nothing there.
	if app.settings_page == SettingsPage::Shortcuts {
		return;
	}
	if app.settings_page == SettingsPage::TelemetryPreview {
		app.settings_page = SettingsPage::Telemetry;
		app.settings_cursor = 4;
		return;
	}
	if app.settings_page == SettingsPage::Telemetry {
		if app.settings_cursor == 4 {
			app.settings_page = SettingsPage::TelemetryPreview;
			app.settings_cursor = 0;
			app.status = "Synthetic example. Nothing collected or sent. Esc returns.".into();
			return;
		}
		use nixbox_core::telemetry::{self, TelemetryCategory};
		let category = match app.settings_cursor {
			2 => Some(TelemetryCategory::AppStarts),
			3 => Some(TelemetryCategory::ActivationOutcomes),
			_ => None,
		};
		let saved = app.session.engine.config.telemetry;
		let enabled = category.map_or(app.settings_cursor == 1, |category| {
			!category.enabled(saved)
		});
		app.status = match app.session.set_telemetry_preference(category, enabled) {
			Ok(()) => format!(
				"Usage data: {}.",
				telemetry::status_label(app.session.engine.config.telemetry)
			),
			Err(error) => format!("Saving telemetry preference failed: {error}"),
		};
		return;
	}

	let page = app.settings_page;
	app.status = match page {
		SettingsPage::Configurations => {
			if app
				.options_panel
				.as_ref()
				.is_some_and(|panel| !panel.staged.is_empty())
			{
				app.status =
					"Apply or discard staged options before changing configuration.".into();
				return;
			}
			match app.configuration_choices.get(app.settings_cursor).cloned() {
				Some(choice) => match app.session.select_configuration(&choice) {
					Ok(restored) => {
						app.nixos.abort();
						app.nixos = Default::default();
						app.options_cache.clear();
						app.options_epoch = app.options_epoch.wrapping_add(1);
						app.options_panel = None;
						if let Some(task) = app.options_task.take() {
							task.abort();
						}
						app.status = format!("Configuration set to {}.", choice.label);
						crate::state::show_restored(app, restored);
						std::mem::take(&mut app.status)
					}
					Err(error) => format!("Could not change configuration: {error:#}"),
				},
				None => "No supported configuration outputs were discovered.".into(),
			}
		}
		SettingsPage::InputMode => {
			let mode = INPUT_MODES[app.settings_cursor];
			app.apply_input_mode(mode);
			format!("Input set to {}.", mode.label())
		}
		SettingsPage::Theme => {
			app.theme_index = app.settings_cursor;
			app.session.engine.config.theme = theme::ALL[app.theme_index].name.to_string();
			format!("Theme set to {}.", theme::ALL[app.theme_index].name)
		}
		SettingsPage::Target => {
			app.session.engine.config.target = TARGETS[app.settings_cursor];
			format!(
				"Target set to {}.",
				app.session.engine.config.target.label()
			)
		}
		SettingsPage::Channel => {
			app.session.engine.config.channel = CHANNELS[app.settings_cursor].to_string();
			format!("Channel set to {}.", app.session.engine.config.channel)
		}
		SettingsPage::NixIndent => {
			let (indent, width) = NIX_INDENTS[app.settings_cursor];
			let format = &mut app.session.engine.config.nix_format;
			format.indent = indent;
			if indent == IndentStyle::Spaces {
				format.indent_width = width;
			}
			format!(
				"Managed Nix files indent with {}, from their next change.",
				nix_indent_label(indent, width).to_lowercase()
			)
		}
		SettingsPage::Main
		| SettingsPage::Telemetry
		| SettingsPage::TelemetryPreview
		| SettingsPage::Experimental
		| SettingsPage::Migration
		| SettingsPage::Shortcuts => {
			unreachable!()
		}
	};
	let _ = app.session.engine.config.save();
	app.settings_page = SettingsPage::Main;
	app.settings_cursor = settings_main_index(page);
}

fn toggle_quick_install(app: &mut App) {
	let config = &mut app.session.engine.config;
	config.quick_install = !config.quick_install;
	app.status = match config.save() {
		Ok(()) if config.quick_install => {
			"Quick install on: packages go to your profile; s on the Build tab syncs the system."
				.into()
		}
		Ok(()) => "Quick install off.".into(),
		Err(error) => format!("Saving settings failed: {error}"),
	};
}

fn toggle_config_migration(app: &mut App) {
	let config = &mut app.session.engine.config;
	let enabled = !config.config_migration;
	config.config_migration = enabled;
	app.status = match config.save() {
		Ok(()) if enabled => "Configuration migration enabled.".into(),
		Ok(()) => "Configuration migration disabled.".into(),
		Err(error) => {
			config.config_migration = !enabled;
			format!("Saving settings failed: {error}")
		}
	};
}

fn close_settings_page(app: &mut App) {
	if app.settings_page == SettingsPage::Migration {
		app.migration.reset();
		app.settings_page = SettingsPage::Experimental;
		app.settings_cursor = OPEN_MIGRATION_ROW;
		return;
	}
	if app.settings_page == SettingsPage::TelemetryPreview {
		app.settings_page = SettingsPage::Telemetry;
		app.settings_cursor = 4;
		return;
	}
	if app.repository.busy && app.settings_page == SettingsPage::Telemetry {
		app.mode = Mode::Browsing;
		return;
	}
	if app.settings_page == SettingsPage::Main {
		app.mode = Mode::Browsing;
		app.status = "Settings closed.".into();
	} else {
		let page = app.settings_page;
		app.settings_page = SettingsPage::Main;
		app.settings_cursor = settings_main_index(page);
		app.status = "↑/↓ select  ·  Enter open  ·  Esc close".into();
	}
}

fn settings_main_index(page: SettingsPage) -> usize {
	match page {
		SettingsPage::Main | SettingsPage::InputMode => 0,
		SettingsPage::Theme => 1,
		SettingsPage::Target => 2,
		SettingsPage::Channel => 3,
		SettingsPage::Telemetry | SettingsPage::TelemetryPreview => 4,
		SettingsPage::Configurations => 5,
		SettingsPage::Experimental | SettingsPage::Migration => 6,
		SettingsPage::Shortcuts => 7,
		SettingsPage::NixIndent => NIX_INDENT_ROW,
	}
}

pub(crate) fn handle_app_event(app: &mut App, tx: &mpsc::Sender<AppEvent>, ev: AppEvent) {
	match ev {
		AppEvent::Repository(result) => crate::repository::on_result(app, *result),
		AppEvent::Nixos(event) => crate::nixos::on_event(app, tx, event),
		AppEvent::SearchDone { epoch, hits } => {
			if epoch == app.search_epoch {
				app.search_task = None;
				app.searching = false;
				app.search_task = None;
				let count = hits.len();
				app.results = hits;
				app.selected = 0;
				app.status = if count == MAX_SEARCH_RESULTS {
					format!(
						"Showing first {} matches for `{}`; refine search for more.",
						count, app.latest_query
					)
				} else {
					format!("{} matches for `{}`", count, app.latest_query)
				};
			}
		}
		AppEvent::SearchFailed { epoch, error } => {
			if epoch == app.search_epoch {
				app.search_task = None;
				app.searching = false;
				app.search_task = None;
				app.results.clear();
				app.status = format!("search failed: {}", error);
			}
		}
		AppEvent::CatalogReady(catalog) => {
			app.catalog_task = None;
			app.catalog_loading = false;
			let revision: String = catalog.revision().chars().take(12).collect();
			app.package_catalog = Some(catalog);
			if app.input.value().is_empty()
				&& !app.session.is_building()
				&& app.session.last_error.is_none()
			{
				app.status = format!("Package catalog ready at {revision}.");
			} else if !app.input.value().is_empty() {
				schedule_search(app, tx.clone());
			}
		}
		AppEvent::CatalogFailed(error) => {
			app.catalog_task = None;
			app.catalog_loading = false;
			app.package_catalog = None;
			if app.input.value().is_empty()
				&& !app.session.is_building()
				&& app.session.last_error.is_none()
			{
				app.status =
					format!("Package catalog unavailable; live search will be used: {error}");
			} else if !app.input.value().is_empty() {
				app.status = format!("Package catalog unavailable; using live search: {error}");
				schedule_search(app, tx.clone());
			}
		}
		AppEvent::FlakeSearchProgress { epoch, hits } => {
			if epoch == app.flake_search_epoch {
				show_flake_hits(app, hits, tx.clone());
				let count = app.flake_results.len();
				app.status = format!(
					"{} GitHub flake matches for `{}` so far, still evaluating",
					count, app.flake_query
				);
			}
		}
		AppEvent::FlakeSearchDone { epoch, hits } => {
			if epoch == app.flake_search_epoch {
				app.flake_search_task = None;
				app.flake_searching = false;
				show_flake_hits(app, hits, tx.clone());
				let count = app.flake_results.len();
				app.status = format!("{} GitHub flake matches for `{}`", count, app.flake_query);
			}
		}
		AppEvent::FlakeSearchFailed { epoch, error } => {
			if epoch == app.flake_search_epoch {
				app.flake_search_task = None;
				app.flake_searching = false;
				app.flake_results.clear();
				app.flake_details = None;
				app.flake_picker = None;
				app.status = format!("flake search failed: {}", error);
			}
		}
		AppEvent::GithubAccess(problem) => crate::ops::on_github_access(app, problem, tx.clone()),
		AppEvent::GithubCode(code) => {
			if matches!(app.github, Gate::SigningIn { .. }) {
				app.status = format!("Enter {code} at {DEVICE_URL}");
				app.github = Gate::SigningIn { code: Some(code) };
				open_url(DEVICE_URL);
			}
		}
		AppEvent::GithubSignedIn(result) => {
			if matches!(app.github, Gate::SigningIn { .. }) {
				app.github_task = None;
				match result {
					Ok(()) => {
						app.github = Gate::Open;
						app.status = "Signed in to GitHub.".into();
						schedule_flake_search(app, tx.clone());
					}
					Err(error) => {
						app.status = format!("GitHub sign-in failed: {error}");
						app.github = Gate::SignedOut { error: Some(error) };
					}
				}
			}
		}
		AppEvent::FlakeDetailsDone { epoch, details } => {
			if epoch == app.flake_detail_epoch {
				app.flake_detail_task = None;
				app.flake_detail_loading = false;
				app.flake_details = Some(*details);
			}
		}
		AppEvent::FlakeDetailsFailed { epoch, error } => {
			if epoch == app.flake_detail_epoch {
				app.flake_detail_task = None;
				app.flake_detail_loading = false;
				app.status = format!("flake details failed: {}", error);
			}
		}
		AppEvent::OptionsLoaded { epoch, key, set } => on_options_loaded(app, epoch, key, set),
		AppEvent::OptionsFailed { epoch, error } => on_options_failed(app, epoch, error),
		AppEvent::Migration { epoch, finished } => {
			crate::migration::on_finished(app, epoch, *finished)
		}
		AppEvent::InstallChecked {
			identity,
			op,
			reports,
		} => {
			app.install_checking = false;
			let reason = if app.session.engine.config.identity() != identity {
				"the configuration changed"
			} else if app.repository.busy {
				"a repository operation is running"
			} else {
				crate::ops::install_checked(app, *op, &reports);
				return;
			};
			let name = match op.as_ref() {
				nixbox_core::Op::Install { hit, .. } => hit.attr.clone(),
				other => other.label(),
			};
			app.status = format!("Install of {name} cancelled: {reason}.");
		}
		AppEvent::Build(event) => {
			let Some(ended) = app.session.on_build_event(event) else {
				return;
			};
			on_build_ended(app, tx);
			crate::nixos::on_build_ended(app, tx);
			app.status = match ended {
				BuildEnded::Succeeded {
					next: Some(next), ..
				}
				| BuildEnded::Failed {
					next: Some(next), ..
				} => format!("{next}..."),
				BuildEnded::Succeeded { label, next: None } => format!("{label} done."),
				BuildEnded::Failed {
					label,
					error,
					next: None,
				} => format!("{label} failed: {error}."),
				BuildEnded::Cancelled { label, paused: 0 } => format!("{label} cancelled."),
				BuildEnded::Cancelled { label, paused } => {
					format!("{label} cancelled; {paused} queued operation(s) paused.")
				}
			};
			app.clamp_installed_selection();
			if !app.visible_tabs().contains(&app.tab) {
				app.tab = Tab::Search;
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::app::tests::test_app;
	use crossterm::event::KeyEvent;
	use nixbox_config::Config;

	fn press(app: &mut App, code: KeyCode) {
		press_with_modifiers(app, code, KeyModifiers::NONE);
	}

	fn press_with_modifiers(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
		let (tx, _rx) = mpsc::channel(1);
		let key = KeyEvent::new(code, modifiers);
		handle_terminal_event(app, &tx, CtEvent::Key(key));
	}

	#[tokio::test]
	async fn h_and_l_move_the_search_cursor_without_switching_tabs() {
		let mut app = test_app();
		app.input = VimInput::new("abc".into());

		press(&mut app, KeyCode::Char('h'));
		assert_eq!(app.input.cursor(), 1);
		assert_eq!(app.tab, Tab::Search);

		press(&mut app, KeyCode::Char('l'));
		assert_eq!(app.input.cursor(), 2);
		assert_eq!(app.tab, Tab::Search);
	}

	#[tokio::test]
	async fn repository_busy_intercepts_mutation_and_exit_keys() {
		for tab in [Tab::Vcs, Tab::Search, Tab::Flakes, Tab::Installed] {
			let mut app = test_app();
			app.tab = tab;
			app.repository.busy = true;
			press(&mut app, KeyCode::Enter);
			press(&mut app, KeyCode::Esc);
			press(&mut app, KeyCode::Tab);
			press(&mut app, KeyCode::BackTab);
			press(&mut app, KeyCode::Char('d'));
			press(&mut app, KeyCode::Delete);
			for code in ['c', 'r'] {
				press_with_modifiers(&mut app, KeyCode::Char(code), KeyModifiers::CONTROL);
			}
			assert_eq!(app.tab, tab);
			assert_eq!(app.mode, Mode::Browsing);
			assert!(!app.should_quit);
			assert!(app.session.queue.is_empty());
			press_with_modifiers(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
			assert_eq!(app.settings_page, SettingsPage::Telemetry);
			assert_eq!(app.mode, Mode::SettingsSelect);
			assert!(!app.session.engine.config.telemetry.enabled);
			press(&mut app, KeyCode::Esc);
			assert_eq!(app.mode, Mode::Browsing);
		}
	}

	#[tokio::test]
	async fn ctrl_r_clears_pending_delete_before_opening_vcs_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			let mut app = test_app();
			crate::repository::on_result(&mut app, Ok(crate::repository::Outcome::nothing()));
			app.tab = tab;
			*active_input(&mut app).unwrap() = VimInput::new("ripgrep".into());
			press(&mut app, KeyCode::Char('d'));
			app.mode = Mode::SettingsSelect;
			app.flake_picker = Some(0);

			press_with_modifiers(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
			assert_eq!(app.tab, Tab::Vcs);
			assert_eq!(app.mode, Mode::Browsing);
			assert!(app.flake_picker.is_none());
			assert!(active_input(&mut app).is_none());
			app.tab = tab;
			let input = active_input(&mut app).unwrap();
			assert!(!input.has_pending_d(), "{tab:?}");
			assert_eq!(input.value(), "ripgrep");
		}
	}

	#[tokio::test]
	async fn tab_and_backtab_switch_tabs_and_wrap_through_vcs() {
		let mut app = test_app();
		app.input = VimInput::new("abc".into());
		crate::repository::on_result(&mut app, Ok(crate::repository::Outcome::nothing()));
		// Keeps the NixOS tab from evaluating a real configuration.
		app.nixos.loaded = true;

		press(&mut app, KeyCode::Left);
		assert_eq!(app.tab, Tab::Search);
		assert_eq!(app.input.cursor(), 1);

		press(&mut app, KeyCode::Right);
		assert_eq!(app.tab, Tab::Search);
		assert_eq!(app.input.cursor(), 2);

		press(&mut app, KeyCode::Tab);
		assert_eq!(app.tab, Tab::Flakes);

		press(&mut app, KeyCode::BackTab);
		assert_eq!(app.tab, Tab::Search);
		press(&mut app, KeyCode::BackTab);
		assert_eq!(app.tab, Tab::Vcs);
		press(&mut app, KeyCode::BackTab);
		assert_eq!(app.tab, Tab::Nixos);
		press(&mut app, KeyCode::BackTab);
		assert_eq!(app.tab, Tab::Installed);
		press(&mut app, KeyCode::Tab);
		assert_eq!(app.tab, Tab::Nixos);
		press(&mut app, KeyCode::Tab);
		assert_eq!(app.tab, Tab::Vcs);
		press(&mut app, KeyCode::Tab);
		assert_eq!(app.tab, Tab::Search);
		app.mode = Mode::SettingsSelect;
		press_with_modifiers(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
		assert_eq!(app.tab, Tab::Vcs);
		assert_eq!(app.mode, Mode::Browsing);
		assert!(!app.repository.busy);
	}

	#[tokio::test]
	async fn double_d_deletes_the_search_line() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			let mut app = test_app();
			app.tab = tab;
			app.input = VimInput::new("ripgrep".into());
			app.flake_input = VimInput::new("ripgrep".into());
			app.installed_input = VimInput::new("ripgrep".into());

			press(&mut app, KeyCode::Char('d'));
			let input = match tab {
				Tab::Search => &app.input,
				Tab::Flakes => &app.flake_input,
				_ => &app.installed_input,
			};
			assert_eq!(input.value(), "ripgrep");

			press(&mut app, KeyCode::Char('d'));
			let input = match tab {
				Tab::Search => &app.input,
				Tab::Flakes => &app.flake_input,
				_ => &app.installed_input,
			};
			assert_eq!(input.value(), "", "tab: {tab:?}");
			assert!(!input.has_pending_d());
		}
	}

	#[tokio::test]
	async fn pending_delete_cancels_on_other_keys() {
		let mut app = test_app();
		app.input = VimInput::new("ab".into());

		press(&mut app, KeyCode::Char('d'));
		assert!(app.input.has_pending_d());

		press(&mut app, KeyCode::Char('e'));
		assert!(!app.input.has_pending_d());
		assert_eq!(app.input.value(), "ab");
	}

	#[tokio::test]
	async fn arrow_keys_move_visual_cursor_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			let mut app = test_app();
			app.tab = tab;
			*active_input(&mut app).unwrap() = VimInput::new("abcd".into());

			press(&mut app, KeyCode::Left);
			assert_eq!(active_input(&mut app).unwrap().cursor(), 2, "{tab:?}");
			press(&mut app, KeyCode::Char('v'));
			press(&mut app, KeyCode::Left);
			let input = active_input(&mut app).unwrap();
			assert_eq!(input.cursor(), 1, "{tab:?}");
			assert_eq!(input.selection_range(), Some((1, 2)), "{tab:?}");

			press(&mut app, KeyCode::Right);
			press(&mut app, KeyCode::Right);
			let input = active_input(&mut app).unwrap();
			assert_eq!(input.cursor(), 3, "{tab:?}");
			assert_eq!(input.selection_range(), Some((2, 3)), "{tab:?}");
			assert_eq!(input.value(), "abcd");
			assert_eq!(input.mode(), VimMode::Visual);
			assert_eq!(app.tab, tab);
			assert_eq!(app.search_epoch, 0);
			assert_eq!(app.flake_search_epoch, 0);
		}
	}

	#[tokio::test]
	async fn interrupted_double_d_does_not_delete_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			for code in [
				KeyCode::Char('e'),
				KeyCode::Left,
				KeyCode::Down,
				KeyCode::Char('j'),
				KeyCode::Enter,
				KeyCode::Tab,
				KeyCode::BackTab,
				KeyCode::PageDown,
			] {
				let mut app = test_app();
				crate::repository::on_result(&mut app, Ok(crate::repository::Outcome::nothing()));
				app.tab = tab;
				*active_input(&mut app).unwrap() = VimInput::new("ripgrep".into());
				press(&mut app, KeyCode::Char('d'));
				assert!(active_input(&mut app).unwrap().has_pending_d());

				press(&mut app, code);
				// Inspect the original tab's input without resetting its mode.
				app.tab = tab;
				assert!(
					!active_input(&mut app).unwrap().has_pending_d(),
					"tab: {tab:?}, interrupt: {code:?}"
				);
				press(&mut app, KeyCode::Char('d'));
				let input = active_input(&mut app).unwrap();
				assert_eq!(
					input.value(),
					"ripgrep",
					"tab: {tab:?}, interrupt: {code:?}"
				);
				assert!(input.has_pending_d());
			}
		}
	}

	#[tokio::test]
	async fn global_shortcuts_clear_pending_delete_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			for (code, modifiers) in [
				(KeyCode::Esc, KeyModifiers::NONE),
				(KeyCode::Char('s'), KeyModifiers::CONTROL),
				(KeyCode::Char('c'), KeyModifiers::CONTROL),
			] {
				let mut app = test_app();
				app.tab = tab;
				*active_input(&mut app).unwrap() = VimInput::new("ripgrep".into());
				press(&mut app, KeyCode::Char('d'));
				press_with_modifiers(&mut app, code, modifiers);
				let input = active_input(&mut app).unwrap();
				assert!(!input.has_pending_d(), "tab: {tab:?}, shortcut: {code:?}");
				assert_eq!(input.value(), "ripgrep");
			}
		}
	}

	#[tokio::test]
	async fn vim_escape_leaves_edit_mode_before_quitting_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			for mode in [VimMode::Insert, VimMode::Visual] {
				let mut app = test_app();
				app.tab = tab;
				let input = active_input(&mut app).unwrap();
				*input = VimInput::new("abc".into());
				match mode {
					VimMode::Insert => input.enter_insert_before(),
					VimMode::Visual => input.enter_visual(),
					VimMode::Normal => unreachable!(),
				}

				press(&mut app, KeyCode::Esc);
				assert_eq!(active_input(&mut app).unwrap().mode(), VimMode::Normal);
				assert!(!app.should_quit, "tab: {tab:?}, mode: {mode:?}");
				press(&mut app, KeyCode::Esc);
				assert!(app.should_quit);
			}
		}
	}

	#[tokio::test]
	async fn normal_config_keeps_insert_mode_across_search_tabs() {
		for tab in [Tab::Search, Tab::Flakes, Tab::Installed] {
			let mut app = test_app();
			app.apply_input_mode(InputMode::Normal);
			app.tab = tab;
			for code in ['j', 'k', 'd', 'm', 'M'] {
				press(&mut app, KeyCode::Char(code));
			}
			let input = active_input(&mut app).unwrap();
			assert_eq!(input.value(), "jkdmM", "{tab:?}");
			assert_eq!(input.mode(), VimMode::Insert);
			assert!(!input.has_pending_d());

			press(&mut app, KeyCode::Esc);
			assert!(app.should_quit);
			assert_eq!(active_input(&mut app).unwrap().mode(), VimMode::Insert);
		}
	}

	#[tokio::test]
	async fn flakes_tab_uses_vim_cursor_navigation() {
		let mut app = test_app();
		app.tab = Tab::Flakes;
		app.flake_input = VimInput::new("niri".into());

		press(&mut app, KeyCode::Char('h'));
		assert_eq!(app.flake_input.cursor(), 2);

		press(&mut app, KeyCode::Char('v'));
		press(&mut app, KeyCode::Char('l'));
		assert_eq!(app.flake_input.selection_range(), Some((2, 3)));
	}

	#[tokio::test]
	async fn ctrl_s_opens_and_closes_settings() {
		let mut app = test_app();

		press_with_modifiers(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
		assert_eq!(app.mode, Mode::SettingsSelect);
		assert_eq!(app.settings_page, SettingsPage::Main);
		assert_eq!(app.settings_cursor, 0);

		press(&mut app, KeyCode::Enter);
		assert_eq!(app.settings_page, SettingsPage::InputMode);
		assert_eq!(app.settings_cursor, 0);

		press(&mut app, KeyCode::Esc);
		assert_eq!(app.settings_page, SettingsPage::Main);
		assert_eq!(app.settings_cursor, 0);

		press(&mut app, KeyCode::Down);
		assert_eq!(app.settings_cursor, 1);

		press(&mut app, KeyCode::Enter);
		assert_eq!(app.settings_page, SettingsPage::Theme);

		press_with_modifiers(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
		assert_eq!(app.mode, Mode::Browsing);
		assert_eq!(app.session.engine.config.input_mode, InputMode::Vim);
	}

	#[tokio::test]
	async fn normal_mode_settings_navigation_uses_only_arrow_keys() {
		let mut app = test_app();
		app.apply_input_mode(InputMode::Normal);

		press_with_modifiers(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
		press(&mut app, KeyCode::Char('j'));
		assert_eq!(app.settings_cursor, 0);

		press(&mut app, KeyCode::Down);
		assert_eq!(app.settings_cursor, 1);

		press(&mut app, KeyCode::Char('k'));
		assert_eq!(app.settings_cursor, 1);

		press(&mut app, KeyCode::Up);
		assert_eq!(app.settings_cursor, 0);
	}

	#[tokio::test]
	async fn former_settings_shortcuts_are_unbound() {
		let mut app = test_app();

		for code in ['t', 'g', 'n'] {
			press_with_modifiers(&mut app, KeyCode::Char(code), KeyModifiers::CONTROL);
		}

		assert_eq!(app.mode, Mode::Browsing);
		assert_eq!(app.session.engine.config.target, Config::default().target);
		assert_eq!(app.session.engine.config.channel, Config::default().channel);
		assert_eq!(app.session.engine.config.theme, Config::default().theme);
	}

	#[test]
	fn every_settings_row_opens_its_own_page() {
		let mut app = test_app();
		let pages = [
			SettingsPage::InputMode,
			SettingsPage::Theme,
			SettingsPage::Target,
			SettingsPage::Channel,
			SettingsPage::Telemetry,
			SettingsPage::Configurations,
			SettingsPage::Experimental,
			SettingsPage::Shortcuts,
			SettingsPage::NixIndent,
		];

		for (index, page) in pages.into_iter().enumerate() {
			app.settings_page = SettingsPage::Main;
			app.settings_cursor = index;
			select_setting(&mut app, &tokio::sync::mpsc::channel(1).0);
			assert_eq!(app.settings_page, page);

			close_settings_page(&mut app);
			assert_eq!(app.settings_page, SettingsPage::Main);
			assert_eq!(app.settings_cursor, index);
		}
	}

	#[tokio::test]
	async fn nix_indent_settings_render_and_save_the_selected_preset() {
		use nixbox_config::NixFormat;

		if !nixbox_core::test_support::in_isolated_settings(
			"handlers::tests::nix_indent_settings_render_and_save_the_selected_preset",
		) {
			return;
		}

		let mut app = test_app();
		app.session.engine.config.nix_format.max_blank_lines = 0;
		press_with_modifiers(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
		for _ in 0..NIX_INDENT_ROW {
			press(&mut app, KeyCode::Down);
		}
		assert_eq!(app.settings_cursor, NIX_INDENT_ROW);
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.settings_page, SettingsPage::NixIndent);

		let mut terminal =
			ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
		terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
		let screen = terminal.backend().buffer();
		let rows: Vec<String> = (0..40)
			.map(|y| (0..120).map(|x| screen[(x, y)].symbol()).collect())
			.collect();
		for label in ["Nix indent", "Tabs", "2 spaces", "4 spaces", "8 spaces"] {
			assert!(
				rows.iter().any(|row| row.contains(label)),
				"missing {label} in the settings popup"
			);
		}

		press(&mut app, KeyCode::Down);
		press(&mut app, KeyCode::Enter);
		let spaces = NixFormat {
			indent: IndentStyle::Spaces,
			indent_width: 2,
			max_blank_lines: 0,
		};
		assert_eq!(Config::load_or_default().unwrap().nix_format, spaces);
		assert_eq!(app.settings_page, SettingsPage::Main);

		press(&mut app, KeyCode::Enter);
		assert_eq!(app.settings_cursor, 1);
		press(&mut app, KeyCode::Up);
		press(&mut app, KeyCode::Enter);
		assert_eq!(
			Config::load_or_default().unwrap().nix_format,
			NixFormat {
				indent: IndentStyle::Tabs,
				..spaces
			}
		);
	}

	#[tokio::test]
	async fn normal_input_mode_types_without_vim_transitions() {
		let mut app = test_app();
		app.apply_input_mode(InputMode::Normal);
		app.tab = Tab::Installed;

		press(&mut app, KeyCode::Char('h'));
		assert_eq!(app.installed_input.value(), "h");
		assert_eq!(app.installed_input.mode(), VimMode::Insert);

		press(&mut app, KeyCode::Esc);
		assert!(app.should_quit);
		assert_eq!(app.installed_input.mode(), VimMode::Insert);
	}
}
