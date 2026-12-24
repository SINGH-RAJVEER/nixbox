//! Flake search: hits on the left, the selected flake's details on the right.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
	AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement as _, IntoElement,
	ParentElement as _, StatefulInteractiveElement as _, Styled as _, div,
	prelude::FluentBuilder as _,
};
use nixbox_core::{FlakeOutputGroup, flake_output_groups};
use nixbox_nix::flakes::{FlakeDetails, FlakeOutputKind, FlakeOverview};
use nixbox_nix::github::{self, Gate};

use super::{empty, muted, page_header, section};
use crate::app::NixboxApp;

pub fn render(app: &mut NixboxApp, cx: &mut Context<NixboxApp>) -> AnyElement {
	let header = page_header(
		"Flakes",
		"Find flakes on GitHub and add their package or module to your configuration.",
		None,
		cx,
	);
	let search = div()
		.on_mouse_down(
			gpui_kit::MouseButton::Left,
			cx.listener(|this, _, window, cx| this.enter_insert(window, cx)),
		)
		.px_6()
		.pb_3()
		.child(super::cursor::filter_input(
			app,
			&app.flake_input,
			IconName::Github,
		));

	if app.github != Gate::Open {
		let prompt = render_github_gate(&app.github, cx);
		return v_flex()
			.size_full()
			.child(header)
			.child(search)
			.child(
				div()
					.flex_1()
					.min_h_0()
					.border_t_1()
					.border_color(cx.theme().border)
					.child(prompt),
			)
			.into_any_element();
	}

	let hits = if app.flake_results.is_empty() {
		let text = if app.flake_searching {
			"Searching GitHub..."
		} else {
			"Search by project name or by what the flake contains."
		};
		empty(text, cx).into_any_element()
	} else {
		let (active, hover, border) = (
			cx.theme().list_active,
			cx.theme().list_hover,
			cx.theme().border,
		);
		v_flex()
			.id("flake-hits")
			.track_scroll(&app.keyboard.flake_scroll)
			.size_full()
			.overflow_y_scroll()
			.children(app.flake_results.iter().enumerate().map(|(index, hit)| {
				let selected = app.flake_selected == Some(index);
				let packages = hit.packages.len();
				v_flex()
					.id(("flake-hit", index))
					.px_6()
					.py_2()
					.gap_1()
					.border_b_1()
					.border_color(border)
					.cursor_pointer()
					.when(selected, |row| row.bg(active))
					.hover(move |row| row.bg(hover))
					.on_click(cx.listener(move |this, _, _, cx| this.open_flake(index, cx)))
					.child(
						div()
							.font_weight(FontWeight::MEDIUM)
							.child(hit.repo.clone()),
					)
					.child(
						h_flex()
							.gap_1()
							.when(packages > 0, |tags| {
								tags.child(Tag::secondary().xsmall().child(if packages == 1 {
									"1 package".to_string()
								} else {
									format!("{packages} packages")
								}))
							})
							.when(
								hit.modules
									.iter()
									.any(|path| path.starts_with("nixosModules.")),
								|tags| tags.child(Tag::secondary().xsmall().child("NixOS module")),
							)
							.when(
								hit.modules.iter().any(|path| {
									path.starts_with("homeManagerModules.")
										|| path.starts_with("homeModules.")
								}),
								|tags| {
									tags.child(
										Tag::secondary().xsmall().child("Home Manager module"),
									)
								},
							)
							.when(!hit.evaluated, |tags| {
								if app.flake_searching || (selected && app.flake_detail_loading) {
									tags.items_center()
										.child(Spinner::new().xsmall())
										.child(muted("Evaluating outputs", cx))
								} else {
									tags.child(
										Tag::secondary().xsmall().child("Outputs load on open"),
									)
								}
							}),
					)
			}))
			.into_any_element()
	};

	let overview = app
		.flake_details
		.as_ref()
		.map(FlakeDetails::overview)
		.or_else(|| app.flake_overview.clone());
	// The row's name stands in until GitHub answers.
	let repo = app
		.flake_selected
		.and_then(|index| app.flake_results.get(index))
		.map(|hit| hit.repo.clone())
		.or_else(|| overview.as_ref().map(|found| found.repo.clone()));
	let details = match repo {
		Some(repo) => render_details(app, &repo, overview.as_ref(), cx).into_any_element(),
		None => empty("Select a flake to see what it provides.", cx).into_any_element(),
	};

	v_flex()
		.size_full()
		.child(header)
		.child(search)
		.child(
			h_flex()
				.flex_1()
				.min_h_0()
				.border_t_1()
				.border_color(cx.theme().border)
				.child(div().w_2_5().h_full().child(hits))
				.child(
					div()
						.flex_1()
						.min_w_0()
						.h_full()
						.border_l_1()
						.border_color(cx.theme().border)
						.child(details),
				),
		)
		.into_any_element()
}

/// What stands in for the results while GitHub cannot be reached.
fn render_github_gate(gate: &Gate, cx: &mut Context<NixboxApp>) -> impl IntoElement + use<> {
	let column = v_flex()
		.size_full()
		.items_center()
		.justify_center()
		.gap_3()
		.px_6();
	let title = |text: &'static str| {
		div()
			.text_lg()
			.font_weight(FontWeight::SEMIBOLD)
			.child(text)
	};
	let proceed = |id: &'static str, label: &'static str, cx: &mut Context<NixboxApp>| {
		Button::new(id)
			.primary()
			.label(label)
			.on_click(cx.listener(|this, _, _, cx| this.continue_github_sign_in(cx)))
	};
	let cancel = |cx: &mut Context<NixboxApp>| {
		Button::new("github-cancel")
			.ghost()
			.label("Cancel")
			.on_click(cx.listener(|this, _, _, cx| this.cancel_github_sign_in(cx)))
	};
	match gate {
		Gate::Open => column,
		Gate::Missing => column
			.child(title("GitHub CLI not found"))
			.child(muted(github::INSTALL_HINT, cx))
			.child(proceed("github-recheck", "Check again", cx)),
		Gate::SignedOut { error } => column
			.child(title("Sign in to GitHub"))
			.child(muted("Searching flakes needs a GitHub account.", cx))
			.when_some(error.clone(), |column, error| {
				column.child(muted(error, cx))
			})
			.child(
				proceed("github-sign-in", "Sign in with your browser", cx).icon(IconName::Github),
			),
		Gate::SigningIn { code: None } => column
			.child(Spinner::new())
			.child(muted("Asking GitHub for a code...", cx))
			.child(cancel(cx)),
		Gate::SigningIn { code: Some(code) } => {
			let copied = code.clone();
			column
				.child(muted("Enter this code in your browser:", cx))
				.child(
					div()
						.text_2xl()
						.font_weight(FontWeight::BOLD)
						.child(code.clone()),
				)
				.child(muted(github::DEVICE_URL, cx))
				.child(
					h_flex()
						.gap_2()
						.child(
							Button::new("github-copy")
								.label("Copy code")
								.on_click(cx.listener(move |_, _, _, cx| {
									cx.write_to_clipboard(ClipboardItem::new_string(
										copied.clone(),
									));
								})),
						)
						.child(proceed("github-reopen", "Open browser", cx))
						.child(cancel(cx)),
				)
				.child(
					h_flex()
						.gap_2()
						.child(Spinner::new().xsmall())
						.child(muted("Waiting for authorization", cx)),
				)
		}
	}
}

/// The selected flake. GitHub's part shows as soon as it arrives; the outputs
/// follow once Nix has evaluated them.
fn render_details(
	app: &NixboxApp,
	repo: &str,
	overview: Option<&FlakeOverview>,
	cx: &mut Context<NixboxApp>,
) -> impl IntoElement {
	let target = app.session.engine.config.target;
	let keyboard = &app.keyboard;
	let groups = app
		.flake_details
		.as_ref()
		.map(|details| flake_output_groups(details, target));
	let installable = groups
		.iter()
		.flatten()
		.flat_map(|group| &group.items)
		.filter(|item| item.choice.is_some())
		.count();
	let action = match (&groups, installable) {
		(None, _) => None,
		(Some(_), 0) => Some(
			muted(format!("Nothing here installs into {}", target.title()), cx).into_any_element(),
		),
		(Some(_), 1) => Some(
			Button::new("install-flake")
				.primary()
				.icon(IconName::Plus)
				.label(format!("Install into {}", target.label()))
				.on_click(cx.listener(|this, _, window, cx| this.install_flake(window, cx)))
				.into_any_element(),
		),
		(Some(_), n) => Some(
			muted(format!("{n} outputs install into {}", target.title()), cx).into_any_element(),
		),
	};
	let highlighted = app.flake_picker_open.then_some(keyboard.choice);

	let outputs = match (&groups, &app.flake_error) {
		(Some(groups), _) => v_flex()
			.children(
				groups
					.iter()
					.map(|group| render_group(group, highlighted, cx)),
			)
			.into_any_element(),
		(None, Some(error)) => render_error(error, cx),
		(None, None) => v_flex()
			.px_6()
			.pt_6()
			.gap_1()
			.child(
				h_flex()
					.gap_2()
					.child(Spinner::new().small())
					.child("Evaluating outputs"),
			)
			.child(muted(
				"Nix downloads the repository and its inputs first. Large projects can take \
				several minutes.",
				cx,
			))
			.into_any_element(),
	};

	v_flex()
		.id("flake-details")
		.track_scroll(&keyboard.details_scroll)
		.size_full()
		.overflow_y_scroll()
		.pb_6()
		.child(
			h_flex()
				.px_6()
				.pt_4()
				.gap_4()
				.items_start()
				.child(
					v_flex()
						.flex_1()
						.min_w_0()
						.gap_1()
						.child(
							div()
								.text_lg()
								.font_weight(FontWeight::SEMIBOLD)
								.child(repo.to_string()),
						)
						.when_some(overview, |column, overview| {
							column.child(muted(
								overview
									.description
									.clone()
									.unwrap_or_else(|| "No description.".into()),
								cx,
							))
						}),
				)
				.children(action),
		)
		.when_some(overview, |panel, overview| {
			panel.child(render_metadata(overview, cx))
		})
		.child(outputs)
		.when_some(
			overview.filter(|overview| !overview.inputs.is_empty()),
			|panel, overview| {
				panel
					.child(section("Inputs", overview.inputs.len(), cx))
					.child(
						h_flex().px_6().pt_1().gap_1().flex_wrap().children(
							overview.inputs.iter().map(|input| {
								Tag::secondary().outline().xsmall().child(input.clone())
							}),
						),
					)
			},
		)
}

/// Stars, last push, branch and topics, with links out to GitHub.
fn render_metadata(overview: &FlakeOverview, cx: &mut Context<NixboxApp>) -> impl IntoElement {
	let mut facts = vec![if overview.stars == 1 {
		"1 star".to_string()
	} else {
		format!("{} stars", overview.stars)
	}];
	if let Some(date) = overview.pushed_at.as_deref().and_then(|at| at.get(..10)) {
		facts.push(format!("pushed {date}"));
	}
	facts.push(format!("branch {}", overview.default_branch));
	let link = |id: &'static str, label: &'static str, url: String| {
		Button::new(id)
			.link()
			.small()
			.icon(IconName::ExternalLink)
			.label(label)
			.tooltip(url.clone())
			.on_click(move |_, _, cx| cx.open_url(&url))
	};

	v_flex()
		.px_6()
		.pt_2()
		.pb_1()
		.gap_2()
		.child(
			h_flex()
				.gap_3()
				.flex_wrap()
				.child(muted(facts.join(" · "), cx))
				.when(overview.archived, |row| {
					row.child(Tag::warning().xsmall().child("archived"))
				})
				.child(link(
					"flake-repository",
					"Repository",
					overview.repo_url.clone(),
				))
				.when_some(overview.homepage.clone(), |row, url| {
					row.child(link("flake-homepage", "Homepage", url))
				}),
		)
		.when(!overview.topics.is_empty(), |column| {
			column.child(
				h_flex().gap_1().flex_wrap().children(
					overview
						.topics
						.iter()
						.take(8)
						.map(|topic| Tag::secondary().outline().xsmall().child(topic.clone())),
				),
			)
		})
}

/// Why the outputs are missing, with a way to try again.
fn render_error(error: &str, cx: &mut Context<NixboxApp>) -> AnyElement {
	// Nix prints its trace first and the cause last.
	let lines: Vec<&str> = error.lines().collect();
	let cause = lines[lines.len().saturating_sub(6)..].join("\n");
	v_flex()
		.px_6()
		.pt_6()
		.gap_2()
		.items_start()
		.child(
			div()
				.text_color(cx.theme().danger)
				.child("Could not load the outputs."),
		)
		.child(muted(cause, cx))
		.child(
			Button::new("retry-flake")
				.small()
				.outline()
				.label("Retry")
				.on_click(cx.listener(|this, _, _, cx| {
					if let Some(index) = this.flake_selected {
						this.select_flake(index, cx);
					}
				})),
		)
		.into_any_element()
}

/// One output family: a header, then a row per output with an Install
/// button when it fits the active target. Leftover top-level outputs, which
/// nothing can install, collapse into a line of tags.
fn render_group(
	group: &FlakeOutputGroup,
	highlighted: Option<usize>,
	cx: &mut Context<NixboxApp>,
) -> AnyElement {
	let header = section(group.title.clone(), group.items.len(), cx).when_some(
		group.unavailable.clone(),
		|header, note| {
			header.child(
				div()
					.font_weight(FontWeight::NORMAL)
					.child(format!("· {note}")),
			)
		},
	);
	if group.kind == FlakeOutputKind::Other {
		return v_flex()
			.child(header)
			.child(
				h_flex().px_6().gap_1().flex_wrap().children(
					group
						.items
						.iter()
						.map(|item| Tag::secondary().outline().xsmall().child(item.name.clone())),
				),
			)
			.into_any_element();
	}

	let theme = cx.theme();
	let (active, muted_color, border) = (theme.list_active, theme.muted_foreground, theme.border);
	v_flex()
		.child(header)
		.children(group.items.iter().map(|item| {
			let choice = item.choice;
			h_flex()
				.px_6()
				.py_2()
				.gap_3()
				.items_center()
				.border_b_1()
				.border_color(border)
				.when(choice.is_some() && choice == highlighted, |row| {
					row.bg(active)
				})
				.child(
					h_flex()
						.flex_1()
						.min_w_0()
						.gap_2()
						.child(
							div()
								.font_weight(FontWeight::MEDIUM)
								.when(choice.is_none(), |name| name.text_color(muted_color))
								.child(item.name.clone()),
						)
						.when_some(item.detail.clone(), |row, detail| {
							row.child(muted(detail, cx))
						}),
				)
				.when_some(choice, |row, index| {
					let path = item.path.clone();
					row.child(
						Button::new(("install-flake-output", index))
							.small()
							.outline()
							.icon(IconName::Plus)
							.label("Install")
							.tooltip(path.clone())
							.on_click(cx.listener(move |this, _, window, cx| {
								this.install_flake_choice(&path, window, cx);
							})),
					)
				})
		}))
		.into_any_element()
}
