//! Conventional modules only. Walk the literal option sets, never expressions
//! inside a list, lambda, `let`, function call or recursive set.

use super::{Doc, Kind, SettingValue, SettingsManifest, SyntaxNode, indent_of, module_body};
use crate::settings::{option_path_display, parse_path, parse_value};
use anyhow::{Context, Result, ensure};

#[derive(Default)]
struct Branch {
	// Preserve first occurrence order, including non-adjacent siblings.
	children: Vec<Binding>,
	end_comments: Vec<String>,
}

#[derive(Default)]
struct Binding {
	name: String,
	spelling: String,
	before: Vec<String>,
	after: String,
	branch: Branch,
	// Everything after the path, including the semicolon. An opaque
	// declaration (e.g. inherit) has no path and keeps its entire text.
	suffix: String,
	setting: Option<SettingValue>,
	// The indentation of the line a multi-line suffix started on.
	indent: Option<String>,
}

impl Branch {
	fn insert(&mut self, path: Vec<(String, String)>, changed: &mut bool) -> Result<&mut Binding> {
		let mut branch = self;
		let mut parts = path.into_iter().peekable();
		while let Some((name, spelling)) = parts.next() {
			let entry = match branch
				.children
				.iter()
				.position(|c| c.name == name && !c.spelling.is_empty())
			{
				Some(index) => {
					*changed = true;
					&mut branch.children[index]
				}
				None => {
					branch.children.push(Binding {
						name: name.clone(),
						spelling,
						..Default::default()
					});
					branch.children.last_mut().unwrap()
				}
			};
			ensure!(
				entry.suffix.is_empty(),
				"conflicting definitions under {name}"
			);
			if parts.peek().is_none() {
				return Ok(entry);
			}
			branch = &mut entry.branch;
		}
		anyhow::bail!("missing option path")
	}

	fn collect(&mut self, set: &SyntaxNode, source: &str, changed: &mut bool) -> Result<()> {
		let mut pending = Vec::new();
		let mut consumed = set.text_range().start();
		for element in set.children_with_tokens() {
			if element.text_range().start() < consumed {
				continue;
			}
			let node = match element {
				rnix::NodeOrToken::Token(token) => {
					match token.kind() {
						Kind::TOKEN_WHITESPACE if token.text().contains("\n\n") => {
							pending.push(String::new());
						}
						Kind::TOKEN_COMMENT => {
							pending.push(token.to_string());
						}
						_ => {}
					}
					continue;
				}
				rnix::NodeOrToken::Node(node) => node,
			};
			// Attach same-line comments before regrouping non-adjacent paths.
			let end = node.text_range().end();
			consumed = end;
			for item in node.siblings_with_tokens(rowan::Direction::Next).skip(1) {
				match item.kind() {
					Kind::TOKEN_WHITESPACE if !item.to_string().contains('\n') => {}
					Kind::TOKEN_COMMENT => consumed = item.text_range().end(),
					_ => break,
				}
			}
			let after = &source[usize::from(end)..usize::from(consumed)];
			let Some(parts) = static_path(&node) else {
				self.children.push(Binding {
					before: std::mem::take(&mut pending),
					suffix: node.to_string(),
					after: after.to_owned(),
					..Default::default()
				});
				continue;
			};
			let path = node.children().next().context("missing path")?;
			let value = node.children().last().context("missing option value")?;
			// A blank line before the first binding under a new prefix separates
			// that prefix's group, not its first child.
			let fresh = parts.len() > 1
				&& !self
					.children
					.iter()
					.any(|c| c.name == parts[0].0 && !c.spelling.is_empty());
			if fresh && pending.first().is_some_and(String::is_empty) {
				pending.remove(0);
				self.children.push(Binding {
					name: parts[0].0.clone(),
					spelling: parts[0].1.clone(),
					before: vec![String::new()],
					..Default::default()
				});
			}
			let unchanged = *changed;
			let entry = self.insert(parts, changed)?;
			if fresh {
				*changed = unchanged;
			}
			entry.before.append(&mut pending);
			if !after.is_empty() {
				ensure!(
					entry.after.is_empty(),
					"ambiguous trailing comments at {path}"
				);
				entry.after = after.to_owned();
			}
			let commented = node
				.children_with_tokens()
				.any(|t| t.kind() == Kind::TOKEN_COMMENT);
			if plain_set(&value)
				&& value.children().next().is_some()
				&& value.children().all(|child| static_path(&child).is_some())
				&& !commented
			{
				entry.branch.collect(&value, source, changed)?;
				*changed |= entry.branch.children.len() == 1;
			} else {
				ensure!(
					entry.branch.children.is_empty(),
					"conflicting definitions of {path}"
				);
				entry.suffix = source
					[usize::from(path.text_range().end())..usize::from(node.text_range().end())]
					.to_owned();
				if !commented {
					entry.setting = parse_value(&value.to_string());
				}
				// A multi-line value that moves to another depth takes its
				// continuation lines with it.
				if entry.suffix.contains('\n') {
					let start = usize::from(node.text_range().start());
					entry.indent = Some(
						indent_of(source[..start].rsplit('\n').next().unwrap_or_default())
							.to_owned(),
					);
				}
			}
		}
		self.end_comments.append(&mut pending);
		Ok(())
	}

	fn settings(&self, path: &mut Vec<String>, out: &mut SettingsManifest) {
		for entry in &self.children {
			path.push(entry.name.clone());
			if let Some(value) = &entry.setting {
				out.values.insert(path.clone(), value.clone());
			}
			entry.branch.settings(path, out);
			path.pop();
		}
	}

	fn edit(&mut self, path: &[String], value: Option<&SettingValue>) -> Result<()> {
		let (name, rest) = path.split_first().context("empty option path")?;
		let index = self
			.children
			.iter()
			.position(|c| !c.spelling.is_empty() && c.name == *name)
			.unwrap_or_else(|| {
				self.children.push(Binding {
					name: name.clone(),
					spelling: option_path_display(&path[..1]),
					..Default::default()
				});
				self.children.len() - 1
			});
		let entry = &mut self.children[index];
		if rest.is_empty() {
			ensure!(
				entry.branch.children.is_empty()
					&& (entry.setting.is_some() || entry.suffix.is_empty()),
				"cannot overwrite expression at {name}"
			);
			if let Some(value) = value {
				entry.suffix = format!(" = {};", value.to_nix());
				entry.indent = None;
				return Ok(());
			}
		} else {
			ensure!(entry.suffix.is_empty(), "cannot add options below {name}");
			entry.branch.edit(rest, value)?;
			if !entry.branch.children.is_empty() {
				return Ok(());
			}
		}
		let removed = self.children.remove(index);
		let mut comments = removed.before;
		comments.extend(removed.branch.end_comments);
		if !removed.after.is_empty() {
			comments.push(removed.after.trim_start().to_owned());
		}
		let following = self
			.children
			.get_mut(index)
			.map_or(&mut self.end_comments, |e| &mut e.before);
		following.splice(..0, comments);
		Ok(())
	}

	fn render(&self, out: &mut String, indent: &str, unit: &str) {
		for (index, mut entry) in self.children.iter().enumerate() {
			let mut path = entry.spelling.clone();
			let mut leading = entry.before.as_slice();
			if index == 0 && leading.first().is_some_and(String::is_empty) {
				leading = &leading[1..];
			}
			comments(out, leading, indent);
			while let [child] = entry.branch.children.as_slice() {
				comments(out, &entry.branch.end_comments, indent);
				if !entry.after.is_empty() {
					out.push_str(indent);
					out.push_str(entry.after.trim_start());
					out.push('\n');
				}
				entry = child;
				comments(out, &entry.before, indent);
				path.push('.');
				path.push_str(&entry.spelling);
			}
			out.push_str(indent);
			out.push_str(&path);
			if entry.suffix.is_empty() {
				out.push_str(" = {\n");
				entry.branch.render(out, &format!("{indent}{unit}"), unit);
				out.push_str(indent);
				out.push_str("};");
			} else {
				if let Some(old) = &entry.indent
					&& old != indent
				{
					out.push_str(&reindent(&entry.suffix, old, indent));
				} else {
					out.push_str(&entry.suffix);
				}
			}
			out.push_str(&entry.after);
			out.push('\n');
		}
		comments(out, &self.end_comments, indent);
	}
}

/// `suffix` with lines indented by `old` indented by `new` instead. Code
/// whitespace always moves. Indented strings move only when every non-blank
/// line in them starts with `old` and both indents are spaces: Nix strips the
/// smallest run of leading spaces from such a string, so shifting every line
/// alike keeps its value. Other string and comment text stays as written.
fn reindent(suffix: &str, old: &str, new: &str) -> String {
	let from = format!("\n{old}");
	let to = format!("\n{new}");
	let tokens: Vec<_> = rnix::tokenize(suffix).collect();
	// Each token's enclosing string, if any: true for an indented string.
	let mut stack = Vec::new();
	let mut owners = Vec::with_capacity(tokens.len());
	for (kind, text) in &tokens {
		match kind {
			Kind::TOKEN_STRING_START => {
				owners.push(None);
				stack.push(Some(*text == "''"));
			}
			Kind::TOKEN_INTERPOL_START => {
				owners.push(stack.last().copied().flatten());
				stack.push(None);
			}
			Kind::TOKEN_STRING_END | Kind::TOKEN_INTERPOL_END => {
				stack.pop();
				owners.push(stack.last().copied().flatten());
			}
			_ => owners.push(stack.last().copied().flatten()),
		}
	}
	let spaces = |text: &str| text.bytes().all(|b| b == b' ');
	let strings = spaces(old)
		&& spaces(new)
		&& tokens.iter().zip(&owners).all(|((kind, text), owner)| {
			*kind != Kind::TOKEN_STRING_CONTENT
				|| *owner != Some(true)
				|| text.split('\n').skip(1).enumerate().all(|(index, line)| {
					let last = index + 1 == text.matches('\n').count();
					line.starts_with(old) || (!last && line.trim().is_empty())
				})
		});
	tokens
		.iter()
		.zip(&owners)
		.map(|((kind, text), owner)| {
			let moves = *kind == Kind::TOKEN_WHITESPACE && owner.is_none()
				|| strings && *kind == Kind::TOKEN_STRING_CONTENT && *owner == Some(true);
			if moves {
				text.replace(&from, &to)
			} else {
				(*text).to_owned()
			}
		})
		.collect()
}

fn comments(out: &mut String, comments: &[String], indent: &str) {
	for comment in comments {
		if !comment.is_empty() {
			out.push_str(indent);
			out.push_str(comment);
		}
		out.push('\n');
	}
}

fn static_path(node: &SyntaxNode) -> Option<Vec<(String, String)>> {
	let path = node.children().next()?;
	if node.kind() != Kind::NODE_ATTRPATH_VALUE
		|| path
			.children_with_tokens()
			.any(|t| t.kind() == Kind::TOKEN_COMMENT)
	{
		return None;
	}
	path.children()
		.map(|part| {
			let spelling = part.to_string();
			let (mut names, "") = parse_path(&spelling)? else {
				return None;
			};
			Some((names.pop()?, spelling))
		})
		.collect()
}

fn plain_set(node: &SyntaxNode) -> bool {
	node.kind() == Kind::NODE_ATTR_SET && node.first_token().is_some_and(|t| t.text() == "{")
}

fn tree(source: &str) -> Result<(SyntaxNode, Branch, bool)> {
	let body = module_body(source)?;
	ensure!(plain_set(&body), "recursive module body");
	let mut root = Branch::default();
	let mut changed = false;
	root.collect(&body, source, &mut changed)?;
	ensure!(
		!root
			.children
			.iter()
			.any(|entry| matches!(entry.name.as_str(), "options" | "config")),
		"explicit options or config binding"
	);
	Ok((body, root, changed))
}

pub(crate) fn load(source: &str) -> SettingsManifest {
	let mut settings = SettingsManifest::default();
	if let Ok((_, root, _)) = tree(source) {
		root.settings(&mut Vec::new(), &mut settings);
	}
	settings
}

pub(crate) fn render(doc: &Doc, desired: Option<&SettingsManifest>) -> Result<String> {
	let mut source = doc.render();
	let (body, mut root, mut changed) = tree(&source)?;
	if let Some(desired) = desired {
		let mut current = SettingsManifest::default();
		root.settings(&mut Vec::new(), &mut current);
		for path in current.values.keys() {
			if !desired.values.contains_key(path) {
				root.edit(path, None)?;
				changed = true;
			}
		}
		for (path, value) in &desired.values {
			if current.values.get(path) != Some(value) {
				root.edit(path, Some(value))?;
				changed = true;
			}
		}
	}
	if changed {
		let unit = doc.unit();
		let range = body.text_range();
		let start = usize::from(range.start());
		let base = indent_of(source[..start].rsplit('\n').next().unwrap_or_default());
		let mut out = String::from("{\n");
		root.render(&mut out, &format!("{base}{unit}"), &unit);
		out.push_str(base);
		out.push('}');
		source.replace_range(start..usize::from(range.end()), &out);
		module_body(&source)?;
		if let Some(desired) = desired {
			ensure!(
				&load(&source) == desired,
				"cannot safely rewrite the requested options"
			);
		}
	}
	Ok(source)
}
