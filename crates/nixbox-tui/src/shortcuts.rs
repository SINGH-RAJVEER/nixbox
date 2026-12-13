//! The read-only shortcut reference shown under Settings.
//!
//! Terminal bindings are fixed, so this is a table kept beside the handlers
//! rather than a configurable keymap.

use nixbox_config::InputMode;

/// Which input modes a binding applies in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Modes {
	Both,
	Normal,
	Vim,
}

/// A group heading followed by its bindings as (keys, action, modes).
type Group = (&'static str, &'static [(&'static str, &'static str, Modes)]);

const GROUPS: &[Group] = &[
	(
		"Global",
		&[
			("ctrl-s", "Open / close Settings", Modes::Both),
			("ctrl-r", "Open version control", Modes::Both),
			("tab / shift-tab", "Next / previous tab", Modes::Both),
			("esc", "Back, or quit from a tab", Modes::Both),
			("ctrl-c", "Quit", Modes::Both),
		],
	),
	(
		"Search, Flakes, Installed",
		&[
			("type", "Search or filter", Modes::Normal),
			("↑ / ↓", "Move selection", Modes::Both),
			("j / k", "Move selection in Normal mode", Modes::Vim),
			("enter", "Install, or open package options", Modes::Both),
			("pgup / pgdn", "Scroll flake details", Modes::Both),
		],
	),
	(
		"Vim editing",
		&[
			(
				"i / a / I / A",
				"Insert before, after, start, end",
				Modes::Vim,
			),
			("/", "Insert, to search", Modes::Vim),
			("esc", "Back to Normal mode", Modes::Vim),
			("h / l / w / b / e", "Move cursor", Modes::Vim),
			("0 / $", "Start / end of field", Modes::Vim),
			("x / D / dd", "Delete character, to end, field", Modes::Vim),
			("v", "Visual selection", Modes::Vim),
			("d / x / c", "Delete or change selection", Modes::Vim),
		],
	),
	(
		"Installed",
		&[
			("del", "Uninstall selected", Modes::Vim),
			("m", "Migrate selected declaration", Modes::Vim),
			("o", "Migrate to the other target", Modes::Vim),
			("M", "Migrate all declarations", Modes::Vim),
		],
	),
	(
		"Package options",
		&[
			("type", "Filter options", Modes::Normal),
			("/", "Filter options", Modes::Vim),
			("↑ / ↓", "Move", Modes::Both),
			("j / k", "Move", Modes::Vim),
			("enter", "Edit selected option", Modes::Both),
			("ctrl-u", "Unset selected option", Modes::Normal),
			("u", "Unset selected option", Modes::Vim),
			("ctrl-z", "Discard staged changes", Modes::Normal),
			("U", "Discard staged changes", Modes::Vim),
			("ctrl-w", "Apply staged changes", Modes::Normal),
			("w", "Apply staged changes", Modes::Vim),
			("r", "Reload options", Modes::Vim),
			("esc", "Close", Modes::Both),
		],
	),
	(
		"NixOS",
		&[
			("↑ / ↓ / j / k", "Move", Modes::Both),
			("enter / →", "Open page", Modes::Both),
			("/", "Search options", Modes::Both),
			("enter", "Edit option", Modes::Both),
			("space", "Toggle option", Modes::Both),
			("u", "Unset option", Modes::Both),
			("d", "Show / hide details", Modes::Both),
			("pgup / pgdn", "Scroll details", Modes::Both),
			("← / →", "Fold groups in All options", Modes::Both),
			("c", "Configured options only", Modes::Both),
			("alt-h", "Hardware filter", Modes::Both),
			("alt-a", "All hardware options", Modes::Both),
			("ctrl-d", "Diagnostic options", Modes::Both),
			("r", "Reload options", Modes::Both),
			("R", "Review staged changes", Modes::Both),
			("a", "Apply staged changes", Modes::Both),
			("x", "Discard staged changes", Modes::Both),
			("U", "Update and rebuild", Modes::Both),
			("ctrl-t", "Choose host", Modes::Both),
			("esc", "Back to pages", Modes::Both),
		],
	),
	(
		"Build",
		&[
			("c", "Cancel build", Modes::Both),
			("u", "Update flake inputs and rebuild", Modes::Both),
			("s", "Sync system after quick installs", Modes::Both),
			("1 - 9", "Apply a recovery action", Modes::Both),
		],
	),
	("Queue", &[("a", "Apply the queue now", Modes::Both)]),
	(
		"Version control",
		&[
			("↑ / ↓ / j / k", "Select file", Modes::Both),
			("r", "Refresh review", Modes::Both),
			("m", "Edit commit message", Modes::Both),
			("c", "Commit", Modes::Both),
			("p", "Push", Modes::Both),
			("h", "Create GitHub repository", Modes::Both),
			("s", "Show / hide raw status", Modes::Both),
			("pgup / pgdn", "Scroll diff", Modes::Both),
			("alt-← / alt-→", "Pan diff", Modes::Both),
			("g / j", "Initialize Git / Jujutsu", Modes::Both),
			("ctrl-b", "Toggle nixbox bookmark when pushing", Modes::Both),
			("ctrl-v", "Toggle visibility of a new remote", Modes::Both),
			("y / n", "Confirm / cancel", Modes::Both),
		],
	),
];

/// Width of the keys column.
const KEYS_WIDTH: usize = 18;

/// The reference as popup lines, limited to bindings for the current mode.
pub(crate) fn lines(mode: InputMode) -> Vec<String> {
	let mut lines = Vec::new();
	for (title, bindings) in GROUPS {
		let rows: Vec<_> = bindings
			.iter()
			.filter(|(_, _, modes)| match modes {
				Modes::Both => true,
				Modes::Normal => mode == InputMode::Normal,
				Modes::Vim => mode == InputMode::Vim,
			})
			.collect();
		if rows.is_empty() {
			continue;
		}
		if !lines.is_empty() {
			lines.push(String::new());
		}
		lines.push(format!(" {title}"));
		for (keys, action, _) in rows {
			lines.push(format!("  {keys:<KEYS_WIDTH$} {action}"));
		}
	}
	lines
}
