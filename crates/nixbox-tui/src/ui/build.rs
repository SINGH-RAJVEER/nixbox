use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::titled_panel;
use crate::app::App;

pub(super) fn draw_build_body(f: &mut Frame, area: Rect, app: &App) {
	let t = app.theme();
	let title = match app.session.build_label() {
		Some(label) => format!("Build output  ·  {}", label),
		None => "Build output".to_string(),
	};
	let block = titled_panel(t, Span::styled(title, t.title_style()));
	let inner = block.inner(area);
	f.render_widget(block, area);

	let remedies = app.session.remedies();
	let actions: Vec<Line> = remedies
		.iter()
		.take(9)
		.enumerate()
		.map(|(index, remedy)| Line::from(format!("{}  {}", index + 1, remedy.label())))
		.collect();
	let available = usize::from(inner.height);
	let log_height = available.saturating_sub(actions.len());
	let start = app.session.log.len().saturating_sub(log_height);
	let mut text: Vec<Line> = app.session.log[start..]
		.iter()
		.map(|l| Line::from(l.clone()))
		.collect();
	text.extend(actions);
	f.render_widget(Paragraph::new(text), inner);
}
