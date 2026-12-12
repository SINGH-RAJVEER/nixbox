use gpui_kit::component::button::Button;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Task, div};
use nixbox_config::{ConfigurationIdentity, Target};
use nixbox_core::config_migration::{self, Plan, Verification};

use crate::app::{NixboxApp, Page};

#[derive(Default)]
pub(crate) struct MigrationView {
	task: Option<Task<()>>,
	preview: Option<Preview>,
	error: Option<String>,
}

struct Preview {
	context: ConfigurationIdentity,
	target: Target,
	plan: Plan,
	verification: Option<Result<Verification, String>>,
}

impl Preview {
	fn can_apply(&self, app: &NixboxApp) -> bool {
		let config = &app.session.engine.config;
		self.context == config.identity()
			&& self.target == config.target
			&& !self.plan.changes.is_empty()
			&& matches!(&self.verification, Some(Ok(result)) if result.refusal().is_none())
	}
}

impl NixboxApp {
	pub(crate) fn set_config_migration(&mut self, enabled: bool, cx: &mut Context<Self>) {
		self.migration = MigrationView::default();
		let config = &mut self.session.engine.config;
		let previous = config.config_migration;
		config.config_migration = enabled;
		let message: String = match config.save() {
			Ok(()) if enabled => "Configuration migration enabled.".into(),
			Ok(()) => "Configuration migration disabled.".into(),
			Err(error) => {
				config.config_migration = previous;
				format!("Saving settings failed: {error}")
			}
		};
		self.set_status(message, cx);
	}

	fn preview_config_migration(&mut self, cx: &mut Context<Self>) {
		let config = self.session.engine.config.clone();
		if !config.config_migration || self.migration.task.is_some() || self.repository.busy {
			return;
		}
		self.migration = MigrationView::default();
		let job = self.runtime.spawn(async move {
			let target = config.target;
			let plan = config_migration::plan(&config, target, true).await?;
			let verification = if plan.changes.is_empty() {
				None
			} else {
				Some(
					config_migration::verify(&config, target, &plan)
						.await
						.map_err(|error| format!("{error:#}")),
				)
			};
			Ok::<_, anyhow::Error>(Preview {
				context: config.identity(),
				target,
				plan,
				verification,
			})
		});
		self.migration.task = Some(cx.spawn(async move |this, cx| {
			let result = match job.await {
				Ok(result) => result.map_err(|error| format!("{error:#}")),
				Err(error) => Err(error.to_string()),
			};
			let _ = this.update(cx, |this, cx| {
				this.migration.task = None;
				match result {
					Ok(preview) => this.migration.preview = Some(preview),
					Err(error) => this.migration.error = Some(error),
				}
				cx.notify();
			});
		}));
		cx.notify();
	}
}

pub(crate) fn render(app: &NixboxApp, cx: &mut Context<NixboxApp>) -> AnyElement {
	let view = &app.migration;
	let blocked = app.repository.busy
		|| app.session.is_building()
		|| !app.session.queue.is_empty()
		|| !app.nixos.staged.is_empty()
		|| app
			.options
			.as_ref()
			.is_some_and(|options| !options.staged.is_empty());
	let preview = Button::new("migration-preview")
		.small()
		.outline()
		.label(if view.task.is_some() {
			"Evaluating…"
		} else {
			"Preview and verify"
		})
		.disabled(view.task.is_some() || app.repository.busy)
		.on_click(cx.listener(|app, _, _, cx| app.preview_config_migration(cx)));
	let apply = Button::new("migration-apply")
		.small()
		.outline()
		.label("Migrate and rebuild")
		.disabled(
			blocked
				|| !view
					.preview
					.as_ref()
					.is_some_and(|preview| preview.can_apply(app)),
		)
		.on_click(cx.listener(|app, _, window, cx| {
			let Some(preview) = app
				.migration
				.preview
				.as_ref()
				.filter(|preview| preview.can_apply(app))
			else {
				return;
			};
			if app.repository.busy
				|| !app.nixos.staged.is_empty()
				|| app
					.options
					.as_ref()
					.is_some_and(|options| !options.staged.is_empty())
			{
				return;
			}
			match app
				.session
				.apply_config_migration(preview.target, &preview.plan)
			{
				Ok(label) => {
					app.nixos.reset();
					app.options = None;
					app.set_page(Page::Build, window, cx);
					app.set_status(format!("Migrated. {label} is rebuilding."), cx);
				}
				Err(error) => {
					app.migration.error = Some(format!("{error:#}"));
					cx.notify();
				}
			}
		}));
	let mut panel = v_flex()
		.px_6()
		.pb_4()
		.gap_2()
		.child(h_flex().gap_2().child(preview).child(apply));
	if let Some(error) = &view.error {
		panel = panel.child(div().text_sm().child(error.clone()));
	}
	if let Some(preview) = &view.preview {
		let verification = preview
			.verification
			.as_ref()
			.and_then(|result| result.as_ref().ok());
		let summary = match &preview.verification {
			None => Some("Nothing to migrate.".to_owned()),
			Some(Err(error)) => Some(error.clone()),
			Some(Ok(verification)) => verification.refusal(),
		};
		if let Some(summary) = summary {
			panel = panel.child(div().text_sm().child(summary));
		}
		panel = panel.child(
			v_flex().text_sm().font_family("monospace").children(
				config_migration::render(&preview.plan, verification)
					.into_iter()
					.map(|line| div().child(line)),
			),
		);
	}
	panel.into_any_element()
}
