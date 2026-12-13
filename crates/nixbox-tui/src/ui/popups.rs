use nixbox_config::IndentStyle;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, ListState};

use super::titled_panel;
use crate::app::{
	App, CHANNELS, INPUT_MODES, NIX_INDENTS, SettingsPage, TARGETS, nix_indent_label,
};
use crate::theme;

pub(super) fn draw_settings_popup(f: &mut Frame, app: &App) {
	let t = app.theme();
	let area = f.area();
	let popup_width: u16 = if matches!(
		app.settings_page,
		SettingsPage::Telemetry
			| SettingsPage::TelemetryPreview
			| SettingsPage::Shortcuts
			| SettingsPage::Experimental
			| SettingsPage::Migration
	) {
		76
	} else {
		42
	};
	let (title, labels, selected) = settings_content(app);
	let popup_height = u16::try_from(labels.len())
		.unwrap_or(u16::MAX)
		.saturating_add(2);
	let x = area.x + area.width.saturating_sub(popup_width) / 2;
	let y = area.y + area.height.saturating_sub(popup_height) / 2;
	let popup_area = Rect::new(
		x,
		y,
		popup_width.min(area.width),
		popup_height.min(area.height),
	);

	f.render_widget(Clear, popup_area);

	let items: Vec<ListItem> = labels
		.into_iter()
		.map(|label| ListItem::new(Line::from(Span::styled(label, t.name_style()))))
		.collect();

	let list = List::new(items)
		.block(titled_panel(t, Span::styled(title, t.title_style())))
		.highlight_style(t.selection_style())
		.highlight_symbol("❯");

	let mut state = ListState::default();
	state.select(Some(selected));
	f.render_stateful_widget(list, popup_area, &mut state);
}

fn settings_content(app: &App) -> (&'static str, Vec<String>, usize) {
	let selected = app.settings_cursor;
	match app.settings_page {
		SettingsPage::Main => (
			" Settings ",
			vec![
				format!(
					"  {:<13} {}  ›",
					"Input mode",
					app.session.engine.config.input_mode.label()
				),
				format!("  {:<13} {}  ›", "Theme", theme::ALL[app.theme_index].name),
				format!(
					"  {:<13} {}  ›",
					"Target",
					app.session.engine.config.target.label()
				),
				format!(
					"  {:<13} {}  ›",
					"Channel", app.session.engine.config.channel
				),
				format!(
					"  {:<13} {}  >",
					"Usage data",
					if app.session.engine.config.telemetry.enabled {
						"On"
					} else {
						"Off"
					}
				),
				format!(
					"  {:<13} {}  >",
					"Configuration",
					app.session
						.engine
						.config
						.nixos_host
						.as_deref()
						.or(app.session.engine.config.home_configuration.as_deref())
						.unwrap_or("Select output")
				),
				format!("  {:<12} {}  >", "Experimental", "View"),
				format!("  {:<12} {}  >", "Shortcuts", "View"),
				format!(
					"  {:<13} {}  >",
					"Nix indent",
					nix_indent_label(
						app.session.engine.config.nix_format.indent,
						app.session.engine.config.nix_format.indent_width
					)
				),
			],
			selected,
		),
		SettingsPage::InputMode => (
			" Input Mode ",
			INPUT_MODES
				.iter()
				.map(|mode| {
					option_label(mode.label(), *mode == app.session.engine.config.input_mode)
				})
				.collect(),
			selected,
		),
		SettingsPage::Configurations => (
			" Configuration ",
			if app.configuration_choices.is_empty() {
				vec!["No supported configuration outputs discovered".into()]
			} else {
				app.configuration_choices
					.iter()
					.map(|choice| {
						option_label(&choice.label, choice.selected(&app.session.engine.config))
					})
					.collect()
			},
			selected,
		),
		SettingsPage::Theme => (
			" Theme ",
			theme::ALL
				.iter()
				.enumerate()
				.map(|(index, value)| option_label(value.name, index == app.theme_index))
				.collect(),
			selected,
		),
		SettingsPage::Target => (
			" Target ",
			TARGETS
				.iter()
				.map(|target| {
					option_label(target.label(), *target == app.session.engine.config.target)
				})
				.collect(),
			selected,
		),
		SettingsPage::Channel => (
			" Channel ",
			CHANNELS
				.iter()
				.map(|channel| option_label(channel, *channel == app.session.engine.config.channel))
				.collect(),
			selected,
		),
		SettingsPage::Telemetry => {
			use nixbox_core::telemetry;
			let consent = app.session.engine.config.telemetry;
			let mut labels = vec![
				option_label("Off (all usage data)", !consent.enabled),
				option_label(
					if telemetry::RECIPIENT.is_some() {
						"On"
					} else {
						"On unavailable: receiver not configured"
					},
					consent.enabled,
				),
				option_label("App starts", consent.app_starts),
				option_label("Rebuild outcomes", consent.activation_outcomes),
				"  View synthetic example report".into(),
				String::new(),
			];
			labels.extend(wrap(telemetry::DISCLOSURE, 68));
			labels.extend(wrap(
				&format!(
					"Status: {}. Recipient: {}.",
					telemetry::status_label(consent),
					telemetry::RECIPIENT.unwrap_or("not configured")
				),
				68,
			));
			(" Usage data ", labels, selected)
		}
		SettingsPage::Experimental => {
			let mut labels = vec![
				option_label("Quick install", app.session.engine.config.quick_install),
				option_label(
					"Configuration migration",
					app.session.engine.config.config_migration,
				),
			];
			if app.session.engine.config.config_migration {
				labels.push("  Preview configuration migration  >".into());
			}
			labels.push(String::new());
			labels.extend(wrap(
				"Quick install applies package changes to your profile and defers the rebuild. Press s on the Building tab to sync.",
				68,
			));
			(" Experimental ", labels, selected)
		}
		SettingsPage::Migration => {
			let mut labels = vec![
				"  Verify preview or retry planning".into(),
				"  Migrate and rebuild".into(),
			];
			labels.extend(app.migration.lines());
			let selected = selected.min(labels.len() - 1);
			(" Configuration migration ", labels, selected)
		}
		SettingsPage::Shortcuts => (
			" Keyboard shortcuts ",
			crate::shortcuts::lines(app.session.engine.config.input_mode),
			selected,
		),
		SettingsPage::NixIndent => {
			let format = app.session.engine.config.nix_format;
			(
				" Nix indent ",
				NIX_INDENTS
					.iter()
					.map(|&(indent, width)| {
						option_label(
							&nix_indent_label(indent, width),
							indent == format.indent
								&& (indent == IndentStyle::Tabs || width == format.indent_width),
						)
					})
					.collect(),
				selected,
			)
		}
		SettingsPage::TelemetryPreview => (
			" Synthetic example, nothing sent ",
			nixbox_core::telemetry::preview()
				.unwrap_or_default()
				.lines()
				.map(str::to_owned)
				.collect(),
			selected,
		),
	}
}

fn wrap(text: &str, width: usize) -> Vec<String> {
	let mut lines = Vec::new();
	let mut line = String::new();
	for word in text.split_whitespace() {
		if !line.is_empty() && line.len() + 1 + word.len() > width {
			lines.push(std::mem::take(&mut line));
		}
		if !line.is_empty() {
			line.push(' ');
		}
		line.push_str(word);
	}
	if !line.is_empty() {
		lines.push(line);
	}
	lines
}

fn option_label(label: &str, selected: bool) -> String {
	format!("  {}{}", label, if selected { "  ✓" } else { "" })
}
