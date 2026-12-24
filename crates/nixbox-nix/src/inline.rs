//! In-place edits of the user's own main file, such as `home.nix` or
//! `configuration.nix`.
//!
//! List edits splice lines or tokens. Conventional writes also regroup
//! literal option paths across the module body before saving.

pub(crate) mod conventional;

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use nixbox_config::NixFormat;
use rnix::{SyntaxKind as Kind, SyntaxNode};

use crate::manifest::{FlakeManifest, Manifest, PackageMode};
use crate::settings::{OptionPath, SettingValue, SettingsManifest};
use crate::wiring::attr_name;

/// Whether `path` is one of nixbox's own generated modules rather than a file
/// the user writes. Generated modules are always named `nixbox-*.nix`.
#[must_use]
pub fn is_generated(path: &Path) -> bool {
	path.file_name()
		.and_then(|name| name.to_str())
		.is_some_and(|name| name.starts_with("nixbox-"))
}

/// The file as lines, so edits can splice lines in and out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Doc {
	pub(crate) lines: Vec<String>,
	trailing_newline: bool,
	lexical_inputs: bool,
}

/// A position in a [`Doc`]: line index and byte column.
type Pos = (usize, usize);

/// A list bound to an attribute, such as `home.packages = with pkgs; [ ... ]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct List {
	/// The line the attribute name is on.
	pub(crate) attr_line: usize,
	/// The `[`.
	pub(crate) open: Pos,
	/// The matching `]`.
	pub(crate) close: Pos,
	/// Whether the list is written `with pkgs; [ ... ]`.
	pub(crate) with_pkgs: bool,
}

/// One whitespace-separated item at the top level of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
	pub(crate) line: usize,
	/// The item as written, without a trailing comment.
	pub(crate) token: String,
	/// The trailing comment on the item's line, without `#`, when the item
	/// has the line to itself.
	pub(crate) comment: Option<String>,
	/// Whether the item has its line to itself, so the whole line can go.
	pub(crate) own_line: bool,
	/// Byte range of the token in its line.
	pub(crate) range: (usize, usize),
}

impl Doc {
	pub(crate) fn parse(raw: &str) -> Self {
		Self {
			lines: raw.lines().map(str::to_string).collect(),
			trailing_newline: raw.ends_with('\n') || raw.is_empty(),
			lexical_inputs: false,
		}
	}

	pub(crate) fn render(&self) -> String {
		let mut out = self.lines.join("\n");
		if self.trailing_newline {
			out.push('\n');
		}
		out
	}

	pub(crate) fn read(path: &std::path::Path) -> Result<Self> {
		let raw =
			std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
		Ok(Self::parse(&raw))
	}

	pub(crate) fn nested(&self) -> String {
		conventional::render(self, None).unwrap_or_else(|_| self.render())
	}

	/// The indentation step the file uses: its first indented line's
	/// indentation, a tab when that is a tab, two spaces when nothing is
	/// indented yet.
	fn unit(&self) -> String {
		for line in &self.lines {
			let indent = indent_of(line);
			if line.trim().is_empty() || indent.is_empty() {
				continue;
			}
			if indent.starts_with('\t') {
				return "\t".into();
			}
			return indent.to_string();
		}
		"  ".into()
	}

	/// Every character outside comments and strings, with its position.
	/// Strings are reported as a single `"` at their opening quote.
	fn code_chars(&self) -> Vec<(Pos, char)> {
		#[derive(PartialEq)]
		enum State {
			Code,
			Str,
			Indented,
			Block,
		}
		let mut out = Vec::new();
		let mut state = State::Code;
		for (index, line) in self.lines.iter().enumerate() {
			let chars: Vec<(usize, char)> = line.char_indices().collect();
			let mut i = 0;
			while i < chars.len() {
				let (col, ch) = chars[i];
				let next = chars.get(i + 1).map(|(_, ch)| *ch);
				match state {
					State::Code => match ch {
						'#' => break,
						'/' if next == Some('*') => {
							state = State::Block;
							i += 1;
						}
						'"' => {
							out.push(((index, col), '"'));
							state = State::Str;
						}
						'\'' if next == Some('\'') => {
							out.push(((index, col), '"'));
							state = State::Indented;
							i += 1;
						}
						_ => out.push(((index, col), ch)),
					},
					State::Str => match ch {
						'\\' => i += 1,
						'"' => state = State::Code,
						_ => {}
					},
					State::Indented => {
						if ch == '\'' && next == Some('\'') {
							let after = chars.get(i + 2).map(|(_, ch)| *ch);
							if matches!(after, Some('\'' | '$' | '\\')) {
								i += 2;
							} else {
								state = State::Code;
								i += 1;
							}
						}
					}
					State::Block => {
						if ch == '*' && next == Some('/') {
							state = State::Code;
							i += 1;
						}
					}
				}
				i += 1;
			}
			if state == State::Code {
				out.push(((index, line.len()), '\n'));
			}
		}
		out
	}

	/// The `{` that opens the module's outer attribute set and its `}`.
	fn body(&self) -> Result<(Pos, Pos)> {
		let chars = self.code_chars();
		let closing = |from: usize| -> Option<usize> {
			let mut depth = 0i32;
			for (offset, (_, ch)) in chars[from..].iter().enumerate() {
				match ch {
					'{' | '[' | '(' => depth += 1,
					'}' | ']' | ')' => {
						depth -= 1;
						if depth == 0 {
							return Some(from + offset);
						}
					}
					_ => {}
				}
			}
			None
		};
		let significant = |from: usize| {
			chars[from..]
				.iter()
				.position(|(_, ch)| !ch.is_whitespace())
				.map(|at| from + at)
		};
		let mut at = significant(0).context("the file is empty")?;
		// `args@{ ... }:` and `{ ... }@args:` and `args:`.
		loop {
			let (_, ch) = chars[at];
			if ch == '{' {
				let close = closing(at).context("unbalanced braces")?;
				let after = significant(close + 1);
				match after.map(|index| chars[index].1) {
					Some(':') => {
						at = significant(after.unwrap() + 1).context("the module has no body")?;
						break;
					}
					Some('@') => {
						let mut index = after.unwrap() + 1;
						while index < chars.len()
							&& (chars[index].1.is_alphanumeric()
								|| matches!(chars[index].1, '_' | '-' | '\'')
								|| chars[index].1.is_whitespace())
						{
							index += 1;
						}
						anyhow::ensure!(
							chars.get(index).map(|(_, ch)| *ch) == Some(':'),
							"unsupported module header"
						);
						at = significant(index + 1).context("the module has no body")?;
						break;
					}
					_ => return Ok((chars[at].0, chars[close].0)),
				}
			}
			if ch.is_alphabetic() || ch == '_' {
				let mut index = at;
				while index < chars.len()
					&& (chars[index].1.is_alphanumeric()
						|| matches!(chars[index].1, '_' | '-' | '\''))
				{
					index += 1;
				}
				let next = significant(index).context("the module has no body")?;
				match chars[next].1 {
					'@' => {
						at = significant(next + 1).context("unsupported module header")?;
						continue;
					}
					':' => {
						at = significant(next + 1).context("the module has no body")?;
						break;
					}
					_ => bail!("the file does not start with a module"),
				}
			}
			bail!("the file does not start with a module");
		}
		// `let ... in { ... }`.
		if word_at(&chars, at) == Some("let") {
			let mut depth = 0i32;
			let mut index = at + 3;
			let mut found = None;
			while index < chars.len() {
				match chars[index].1 {
					'{' | '[' | '(' => depth += 1,
					'}' | ']' | ')' => depth -= 1,
					_ if depth == 0 && word_at(&chars, index) == Some("in") => {
						found = Some(index + 2);
						break;
					}
					_ => {}
				}
				index += 1;
			}
			at = significant(found.context("`let` without `in`")?)
				.context("the module has no body")?;
		}
		anyhow::ensure!(
			chars[at].1 == '{',
			"the module body is not an attribute set"
		);
		let close = closing(at).context("unbalanced braces")?;
		Ok((chars[at].0, chars[close].0))
	}

	fn find_attr(&self, attr: &str) -> Option<SyntaxNode> {
		let body = module_body(&self.render()).ok()?;
		binding(&body, attr)
	}

	/// The list bound to `attr`, or `None` when the file does not bind it.
	/// Binding it to anything other than a literal list is an error, since a
	/// second binding nixbox added would not evaluate.
	pub(crate) fn find_list(&self, attr: &str) -> Result<Option<List>> {
		let Some(binding) = self.find_attr(attr) else {
			return Ok(None);
		};
		let value = binding.children().last().context("missing binding value")?;
		let with_pkgs = value.kind() == Kind::NODE_WITH
			&& value
				.children()
				.next()
				.is_some_and(|namespace| namespace.to_string() == "pkgs");
		let ordered = attr == "home.packages"
			&& value.kind() == Kind::NODE_APPLY
			&& value
				.children()
				.next()
				.is_some_and(|function| function.to_string() == "lib.mkBefore");
		let list = if with_pkgs || ordered {
			value.children().last().context("missing list")?
		} else {
			value
		};
		ensure!(
			list.kind() == Kind::NODE_LIST,
			"{attr} is not written as a plain list"
		);
		let source = self.render();
		let position = |offset: usize| {
			let prefix = &source[..offset];
			(
				prefix.bytes().filter(|byte| *byte == b'\n').count(),
				prefix.rsplit('\n').next().unwrap_or_default().len(),
			)
		};
		Ok(Some(List {
			attr_line: position(usize::from(binding.text_range().start())).0,
			open: position(usize::from(list.text_range().start())),
			close: position(usize::from(list.text_range().end()) - 1),
			with_pkgs,
		}))
	}

	/// The items at the top level of `list`. Items inside nested
	/// expressions are skipped, as are tokens on lines that hold anything
	/// but plain items.
	pub(crate) fn entries(&self, list: &List) -> Vec<Entry> {
		let mut out = Vec::new();
		let (open_line, open_col) = list.open;
		let (close_line, close_col) = list.close;
		let mut depth = 0i32;
		for (index, line) in self
			.lines
			.iter()
			.enumerate()
			.take(close_line + 1)
			.skip(open_line)
		{
			let code = code(line);
			let start = if index == open_line { open_col + 1 } else { 0 };
			let end = if index == close_line {
				close_col
			} else {
				code.len()
			};
			let region = &code[start.min(end)..end];
			let delta = nesting(region);
			if depth == 0 && delta == 0 && !region.trim().is_empty() {
				let tokens = tokens(region, start);
				let own_line = tokens.len() == 1 && index != open_line && index != close_line;
				let plain = !region.contains(['(', '[', '"', '\'']);
				if own_line || plain {
					for (token, range) in tokens {
						let comment = own_line
							.then(|| line[code.len()..].strip_prefix('#'))
							.flatten()
							.map(|comment| comment.trim().to_string());
						out.push(Entry {
							line: index,
							token,
							comment,
							own_line,
							range,
						});
					}
				}
			}
			depth += delta;
		}
		out
	}

	/// The line indentation for a new item in `list`.
	fn entry_indent(&self, list: &List) -> String {
		let own: Vec<Entry> = self
			.entries(list)
			.into_iter()
			.filter(|entry| entry.own_line)
			.collect();
		if let Some(entry) = own.last() {
			return indent_of(&self.lines[entry.line]).to_string();
		}
		format!("{}{}", indent_of(&self.lines[list.close.0]), self.unit())
	}

	/// Splits a list written on one line into one item per line, so a new
	/// item can carry a trailing comment.
	fn explode(&mut self, list: &List) -> Result<()> {
		let (line_index, open) = list.open;
		let close = list.close.1;
		let line = self.lines[line_index].clone();
		let inside = &line[open + 1..close];
		anyhow::ensure!(
			!inside.contains(['(', '[', '{', '"', '\'']),
			"the list on line {} holds expressions nixbox cannot split; put its items on separate lines",
			line_index + 1
		);
		let base = indent_of(&line).to_string();
		let unit = self.unit();
		let mut replacement = vec![line[..=open].trim_end().to_string()];
		for token in inside.split_whitespace() {
			replacement.push(format!("{base}{unit}{token}"));
		}
		replacement.push(format!("{base}{}", &line[close..]));
		self.lines.splice(line_index..=line_index, replacement);
		Ok(())
	}

	/// Adds `item` to the list bound to `attr`, creating the binding when
	/// the file has none. `comment`, when given, follows the item on its
	/// line.
	pub(crate) fn add_item(&mut self, attr: &str, item: &str, comment: Option<&str>) -> Result<()> {
		let Some(list) = self.find_list(attr)? else {
			let unit = self.unit();
			let text = match comment {
				Some(comment) => format!("{item} # {comment}"),
				None => item.to_string(),
			};
			return self.add_binding(&[
				format!("{attr} = ["),
				format!("{unit}{text}"),
				"];".into(),
			]);
		};
		if list.open.0 == list.close.0 {
			if comment.is_none() {
				let line = &mut self.lines[list.open.0];
				let before = line[..list.close.1].trim_end().to_string();
				let after = line[list.close.1..].to_string();
				*line = format!("{before} {item} {after}");
				return Ok(());
			}
			self.explode(&list)?;
			let list = self.find_list(attr)?.context("the list disappeared")?;
			return self.add_item_multiline(&list, item, comment);
		}
		self.add_item_multiline(&list, item, comment)
	}

	fn add_item_multiline(&mut self, list: &List, item: &str, comment: Option<&str>) -> Result<()> {
		let indent = self.entry_indent(list);
		let mut text = format!("{indent}{item}");
		if let Some(comment) = comment {
			text.push_str(&format!(" # {comment}"));
		}
		let (close_line, close_col) = list.close;
		let before = &self.lines[close_line][..close_col];
		if before.trim().is_empty() {
			self.lines.insert(close_line, text);
		} else {
			// `  pkgs.fd ];`: the item goes on a line of its own after it.
			let line = self.lines[close_line].clone();
			let base = indent_of(&self.lines[list.attr_line]).to_string();
			self.lines.splice(
				close_line..=close_line,
				[
					before.trim_end().to_string(),
					text,
					format!("{base}{}", &line[close_col..]),
				],
			);
		}
		Ok(())
	}

	/// Removes every item of `attr`'s list for which `matches` holds, and
	/// returns how many it removed.
	pub(crate) fn remove_items(
		&mut self,
		attr: &str,
		matches: impl Fn(&Entry) -> bool,
	) -> Result<usize> {
		let Some(list) = self.find_list(attr)? else {
			return Ok(0);
		};
		let mut doomed: Vec<Entry> = self
			.entries(&list)
			.into_iter()
			.filter(|entry| matches(entry))
			.collect();
		let count = doomed.len();
		// Later positions first, so earlier ones stay valid.
		doomed.sort_by_key(|entry| std::cmp::Reverse((entry.line, entry.range.0)));
		for entry in doomed {
			if entry.own_line {
				self.lines.remove(entry.line);
				continue;
			}
			let line = &mut self.lines[entry.line];
			let (start, mut end) = entry.range;
			let mut start = start;
			if line[end..].starts_with(' ') {
				end += 1;
			} else if line[..start].ends_with(' ') {
				start -= 1;
			}
			line.replace_range(start..end, "");
		}
		Ok(count)
	}

	/// Deletes the whole `attr = [ ... ];` binding. Only a binding that has
	/// its lines to itself can go.
	pub(crate) fn remove_binding(&mut self, attr: &str) -> Result<bool> {
		let Some(list) = self.find_list(attr)? else {
			return Ok(false);
		};
		let first = &self.lines[list.attr_line];
		let last = &self.lines[list.close.0];
		let lead = code(first).trim_start();
		let tail = code(last)[list.close.1 + 1..].trim();
		// After nesting, `nixbox.packages` can be written as `packages`
		// inside `nixbox`. Check the actual local path before dropping lines.
		let local = self
			.find_attr(attr)
			.and_then(|binding| binding.children().next())
			.context("missing list path")?;
		anyhow::ensure!(
			lead.starts_with(&local.to_string()) && tail == ";",
			"`{attr}` shares its lines with other code; remove it by hand"
		);
		self.lines.drain(list.attr_line..=list.close.0);
		Ok(true)
	}

	/// Inserts `lines`, each relative to the body's indentation, as the
	/// last bindings of the module's outer attribute set.
	pub(crate) fn add_binding(&mut self, lines: &[String]) -> Result<()> {
		let (open, close) = self.body()?;
		let (close_line, close_col) = close;
		let indent = self.body_indent(open, close);
		let mut block: Vec<String> = lines.iter().map(|line| format!("{indent}{line}")).collect();
		let before = self.lines[close_line][..close_col].to_string();
		if before.trim().is_empty() {
			self.lines.splice(close_line..close_line, block);
			return Ok(());
		}
		// The closing brace shares its line: give the new bindings lines of
		// their own between what precedes it and the brace.
		let after = self.lines[close_line][close_col..].to_string();
		let base = if close_line == open.0 {
			String::new()
		} else {
			indent_of(&self.lines[close_line]).to_string()
		};
		let mut replacement = vec![before.trim_end().to_string()];
		replacement.append(&mut block);
		replacement.push(format!("{base}{after}"));
		self.lines.splice(close_line..=close_line, replacement);
		Ok(())
	}

	fn body_indent(&self, open: Pos, close: Pos) -> String {
		let starts = self.line_depths();
		let body = (open.0 + 1..close.0).map(|index| (&self.lines[index], starts[index]));
		for (line, depth) in body {
			if !code(line).trim().is_empty() && depth == (1, 0) {
				return indent_of(line).to_string();
			}
		}
		if close.0 == open.0 {
			return self.unit();
		}
		format!("{}{}", indent_of(&self.lines[close.0]), self.unit())
	}

	/// For every line, the brace depth and the bracket and parenthesis depth
	/// at its start.
	fn line_depths(&self) -> Vec<(i32, i32)> {
		let chars = self.code_chars();
		let mut out = vec![(0, 0); self.lines.len()];
		let mut braces = 0;
		let mut other = 0;
		let mut next = 0;
		for ((line, _), ch) in chars {
			while next <= line && next < out.len() {
				out[next] = (braces, other);
				next += 1;
			}
			match ch {
				'{' => braces += 1,
				'}' => braces -= 1,
				'[' | '(' => other += 1,
				']' | ')' => other -= 1,
				_ => {}
			}
		}
		while next < out.len() {
			out[next] = (braces, other);
			next += 1;
		}
		out
	}

	/// Lines that hold a whole binding of the module's outer attribute set,
	/// such as `programs.git.enable = true;`.
	pub(crate) fn top_level_lines(&self) -> Vec<usize> {
		let Ok((open, close)) = self.body() else {
			return Vec::new();
		};
		let depths = self.line_depths();
		(open.0 + 1..close.0)
			.filter(|&index| {
				depths[index] == (1, 0) && depths.get(index + 1).is_none_or(|next| *next == (1, 0))
			})
			.collect()
	}

	/// Replaces `line`'s code, keeping its indentation and trailing comment.
	pub(crate) fn replace_code(&mut self, line: usize, text: &str) {
		let old = &self.lines[line];
		let indent = indent_of(old).to_string();
		let comment = old[code(old).len()..].to_string();
		let comment = if comment.is_empty() {
			comment
		} else {
			format!(" {comment}")
		};
		self.lines[line] = format!("{indent}{text}{comment}");
	}

	/// Makes sure the module's argument set names every one of `names`,
	/// adding the missing ones. A module without arguments gains a
	/// `{ ..., ... }:` header.
	pub(crate) fn use_lexical_inputs(&mut self) {
		self.lexical_inputs = true;
	}

	pub(crate) fn ensure_args(&mut self, names: &[&str]) -> Result<()> {
		let filtered;
		let names = if self.lexical_inputs {
			filtered = names
				.iter()
				.copied()
				.filter(|name| *name != "inputs")
				.collect::<Vec<_>>();
			filtered.as_slice()
		} else {
			names
		};
		if names.is_empty() {
			return Ok(());
		}
		let chars = self.code_chars();
		let first = chars
			.iter()
			.position(|(_, ch)| !ch.is_whitespace())
			.context("the file is empty")?;
		let mut at = first;
		if chars[at].1 != '{' {
			// `args@{ ... }:`
			while at < chars.len() && chars[at].1 != '{' && chars[at].1 != ':' {
				at += 1;
			}
			anyhow::ensure!(
				chars.get(at).map(|(_, ch)| *ch) == Some('{'),
				"the module takes its arguments as one set; name {} in it by hand",
				names.join(" and ")
			);
		}
		let mut depth = 0i32;
		let mut close = None;
		for (index, (_, ch)) in chars.iter().enumerate().skip(at) {
			match ch {
				'{' | '[' | '(' => depth += 1,
				'}' | ']' | ')' => {
					depth -= 1;
					if depth == 0 {
						close = Some(index);
						break;
					}
				}
				_ => {}
			}
		}
		let close = close.context("unbalanced braces")?;
		let after = chars[close + 1..]
			.iter()
			.find(|(_, ch)| !ch.is_whitespace())
			.map(|(_, ch)| *ch);
		if !matches!(after, Some(':' | '@')) {
			// A plain attribute set: make it a function of the arguments.
			let header = format!("{{ {}, ... }}:", names.join(", "));
			self.lines.insert(0, header);
			return Ok(());
		}
		let inside: String = chars[at + 1..close].iter().map(|(_, ch)| *ch).collect();
		let mut present = Vec::new();
		let mut level = 0i32;
		let mut current = String::new();
		for ch in inside.chars() {
			match ch {
				'{' | '[' | '(' => level += 1,
				'}' | ']' | ')' => level -= 1,
				',' if level == 0 => {
					present.push(std::mem::take(&mut current));
					continue;
				}
				_ => {}
			}
			current.push(ch);
		}
		present.push(current);
		let present: Vec<String> = present
			.iter()
			.map(|part| {
				part.trim()
					.chars()
					.take_while(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '\'' | '.'))
					.collect()
			})
			.collect();
		let missing: Vec<&str> = names
			.iter()
			.copied()
			.filter(|name| !present.iter().any(|p| p == name))
			.collect();
		if missing.is_empty() {
			return Ok(());
		}
		let (open_pos, _) = chars[at];
		if present.iter().all(String::is_empty) {
			let (close_pos, _) = chars[close];
			anyhow::ensure!(open_pos.0 == close_pos.0, "unsupported empty argument set");
			let line = &mut self.lines[open_pos.0];
			line.replace_range(
				open_pos.1..=close_pos.1,
				&format!("{{ {}, ... }}", missing.join(", ")),
			);
			return Ok(());
		}
		let (insert_line, insert_col) = chars[at + 1..]
			.iter()
			.find(|(_, ch)| !ch.is_whitespace())
			.map(|(pos, _)| *pos)
			.context("unbalanced braces")?;
		let text: String = missing.iter().map(|name| format!("{name}, ")).collect();
		self.lines[insert_line].insert_str(insert_col, &text);
		Ok(())
	}
}

/// The part of `line` before a `#` comment that is not inside a string.
pub(crate) fn code(line: &str) -> &str {
	let mut in_string = false;
	let mut escaped = false;
	for (index, ch) in line.char_indices() {
		if escaped {
			escaped = false;
			continue;
		}
		match ch {
			'\\' if in_string => escaped = true,
			'"' => in_string = !in_string,
			'#' if !in_string => return &line[..index],
			_ => {}
		}
	}
	line
}

fn indent_of(line: &str) -> &str {
	&line[..line.len() - line.trim_start().len()]
}

/// The net change in bracket, brace and parenthesis depth over `text`.
fn nesting(text: &str) -> i32 {
	let mut depth = 0;
	let mut in_string = false;
	let mut escaped = false;
	for ch in text.chars() {
		if escaped {
			escaped = false;
			continue;
		}
		match ch {
			'\\' if in_string => escaped = true,
			'"' => in_string = !in_string,
			'[' | '(' | '{' if !in_string => depth += 1,
			']' | ')' | '}' if !in_string => depth -= 1,
			_ => {}
		}
	}
	depth
}

/// Whitespace-separated tokens of `region`, with byte ranges offset by
/// `base`.
fn tokens(region: &str, base: usize) -> Vec<(String, (usize, usize))> {
	let mut out = Vec::new();
	let mut start = None;
	for (index, ch) in region
		.char_indices()
		.chain(std::iter::once((region.len(), ' ')))
	{
		match (ch.is_whitespace(), start) {
			(true, Some(from)) => {
				out.push((region[from..index].to_string(), (base + from, base + index)));
				start = None;
			}
			(false, None) => start = Some(index),
			_ => {}
		}
	}
	out
}

fn word_at(chars: &[(Pos, char)], index: usize) -> Option<&'static str> {
	let word_char = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '\'');
	if index > 0 && chars.get(index - 1).is_some_and(|(_, ch)| word_char(*ch)) {
		return None;
	}
	for word in ["let", "in", "with"] {
		let matches = word
			.chars()
			.enumerate()
			.all(|(offset, ch)| chars.get(index + offset).map(|(_, found)| *found) == Some(ch));
		let ends = chars
			.get(index + word.len())
			.is_none_or(|(_, ch)| !word_char(*ch));
		if matches && ends {
			return Some(word);
		}
	}
	None
}

/// The list a target's packages live in for `mode`.
#[must_use]
pub fn package_attr(home: bool, mode: PackageMode) -> &'static str {
	match (mode, home) {
		(PackageMode::Profile, _) => "nixbox.packages",
		(PackageMode::Configuration, true) => "home.packages",
		(PackageMode::Configuration, false) => "environment.systemPackages",
	}
}

/// A file is in profile mode when it binds `nixbox.packages`.
pub(crate) fn mode(doc: &Doc) -> PackageMode {
	if doc.find_attr("nixbox.packages").is_some() {
		PackageMode::Profile
	} else {
		PackageMode::Configuration
	}
}

/// Guesses the target of a file nobody named a target for: only NixOS
/// modules set `environment.systemPackages`.
pub(crate) fn infer_home(doc: &Doc) -> bool {
	doc.find_attr("environment.systemPackages").is_none()
}

/// The nixpkgs packages in the file's package list, keyed by name, with
/// the entries that declare them.
fn package_entries(doc: &Doc, attr: &str) -> Vec<(String, Entry)> {
	let Ok(Some(list)) = doc.find_list(attr) else {
		return Vec::new();
	};
	doc.entries(&list)
		.into_iter()
		.filter_map(|entry| {
			Some((
				crate::scan::clean_token(&entry.token, list.with_pkgs)?,
				entry,
			))
		})
		.collect()
}

/// The flake output an entry nixbox wrote declares: its input, output path
/// and `owner/repo`. Only entries with a `# github:owner/repo` comment are
/// nixbox's; others are the user's own and are listed as such elsewhere.
fn flake_entry(entry: &Entry) -> Option<(String, String, String)> {
	if !entry.own_line {
		return None;
	}
	let comment = entry.comment.as_deref()?;
	comment.strip_prefix("github:")?;
	let line = format!("{} # {comment}", entry.token);
	let (input, output, repo) = crate::manifest::parse_flake_line(&line)?;
	Some((input.to_string(), output.to_string(), repo))
}

/// The packages declared in the target's package list.
pub(crate) fn load_packages(doc: &Doc, home: bool) -> Manifest {
	let mode = mode(doc);
	Manifest {
		packages: package_entries(doc, package_attr(home, mode))
			.into_iter()
			.map(|(name, _)| name)
			.collect(),
		mode,
	}
}

/// The flake outputs nixbox wired into the file.
pub(crate) fn load_flakes(doc: &Doc, home: bool) -> FlakeManifest {
	let mut manifest = FlakeManifest::default();
	let attr = package_attr(home, mode(doc));
	if let Ok(Some(list)) = doc.find_list(attr) {
		for entry in doc.entries(&list) {
			let Some((input, output, repo)) = flake_entry(&entry) else {
				continue;
			};
			let Some(package) = crate::manifest::PACKAGE_PREFIXES
				.iter()
				.find_map(|prefix| output.strip_prefix(prefix))
			else {
				continue;
			};
			manifest
				.packages
				.entry(repo.clone())
				.or_default()
				.insert(crate::manifest::unquote(package));
			manifest.inputs.insert(repo, input);
		}
	}
	if let Ok(Some(list)) = doc.find_list("imports") {
		for entry in doc.entries(&list) {
			let Some((input, output, repo)) = flake_entry(&entry) else {
				continue;
			};
			manifest
				.modules
				.entry(repo.clone())
				.or_default()
				.insert(output);
			manifest.inputs.insert(repo, input);
		}
	}
	manifest
}

/// `source` with options that share a prefix grouped into one attribute set,
/// or why the module cannot be grouped safely.
pub(crate) fn nest(source: &str) -> Result<String> {
	conventional::render(&Doc::parse(source), None)
}

pub(crate) fn validate_module(doc: &Doc) -> Result<()> {
	let body = module_body(&doc.render())?;
	ensure!(
		binding(&body, "config").is_none() && binding(&body, "options").is_none(),
		"edit packages and settings by hand in modules that use explicit config or options bindings"
	);
	Ok(())
}

fn module_body(source: &str) -> Result<SyntaxNode> {
	let parsed = rnix::Root::parse(source);
	ensure!(
		parsed.errors().is_empty(),
		"invalid Nix syntax: {:?}",
		parsed.errors()
	);
	let mut node = parsed
		.syntax()
		.children()
		.next()
		.context("empty Nix module")?;
	while matches!(
		node.kind(),
		Kind::NODE_LAMBDA | Kind::NODE_LET_IN | Kind::NODE_PAREN
	) {
		node = node.children().last().context("missing module body")?;
	}
	ensure!(
		node.kind() == Kind::NODE_ATTR_SET,
		"the module body is not a literal attribute set"
	);
	Ok(node)
}

fn binding(body: &SyntaxNode, attr: &str) -> Option<SyntaxNode> {
	fn find(body: &SyntaxNode, attr: &[&str]) -> Option<SyntaxNode> {
		body.children().find_map(|node| {
			if node.kind() != Kind::NODE_ATTRPATH_VALUE {
				return None;
			}
			let mut children = node.children();
			let path: Vec<_> = children
				.next()?
				.children()
				.map(|part| crate::manifest::unquote(&part.to_string()))
				.collect();
			if path == attr {
				return Some(node);
			}
			let value = children.next()?;
			if path.len() < attr.len()
				&& path == attr[..path.len()]
				&& value.kind() == Kind::NODE_ATTR_SET
			{
				return find(&value, &attr[path.len()..]);
			}
			None
		})
	}
	find(body, &attr.split('.').collect::<Vec<_>>())
}

/// Change profile mode and optional NixOS PATH wiring in one transaction.
pub fn write_profile_mode(
	path: &Path,
	home: bool,
	desired: &Manifest,
	integration: Option<(&Path, bool)>,
	style: &NixFormat,
) -> Result<()> {
	use crate::dendritic::FileChange;
	let mut changes = Vec::new();
	let before = std::fs::read_to_string(path)?;
	let mut doc = Doc::parse(&before);
	edit_packages(&mut doc, home, desired, style)?;
	if let Some((system, enabled)) = integration
		&& (enabled || system.try_exists()?)
	{
		let set_integration = |doc: &mut Doc| {
			doc.set_inline_import(
				"home-integration",
				&crate::format::format(&crate::manifest::rendered_home_integration(true), style),
				enabled,
			)
		};
		if system == path {
			set_integration(&mut doc)?;
		} else {
			let before = std::fs::read_to_string(system)?;
			let mut system_doc = Doc::parse(&before);
			set_integration(&mut system_doc)?;
			let after = system_doc.nested();
			if after != before {
				changes.push(FileChange {
					path: system.to_path_buf(),
					before: Some(before),
					after: Some(after),
				});
			}
		}
	}
	let after = doc.nested();
	if after != before {
		changes.push(FileChange {
			path: path.to_path_buf(),
			before: Some(before),
			after: Some(after),
		});
	}
	FileChange::apply_all(&changes)
}

impl Doc {
	pub(crate) fn set_inline_import(
		&mut self,
		kind: &str,
		module: &str,
		enabled: bool,
	) -> Result<()> {
		let mut source = self.render();
		let body = module_body(&source)?;
		let marker = format!("/* nixbox:{kind} */");
		let module = module
			.strip_prefix("# Managed by nixbox. Do not edit by hand.\n")
			.unwrap_or(module);
		let module = format!("( {marker}\n{}\n)", module.trim_end());
		let Some(imports) = binding(&body, "imports") else {
			if enabled {
				// Insert at the AST boundary without reindenting any Nix string.
				let end = usize::from(body.text_range().end()) - 1;
				source.insert_str(end, &format!("\n\timports = [\n\t\t{module}\n\t];\n"));
				*self = Self::parse(&source);
			}
			return Ok(());
		};
		let list = imports.children().last().context("missing imports value")?;
		if !enabled && !list.to_string().contains(&marker) {
			return Ok(());
		}
		ensure!(
			list.kind() == Kind::NODE_LIST,
			"use a literal imports list to edit nixbox {kind} wiring"
		);
		let mut marked = list.children().filter(|item| {
			item.kind() == Kind::NODE_PAREN
				&& item
					.children_with_tokens()
					.filter_map(|part| part.into_token())
					.any(|token| token.kind() == Kind::TOKEN_COMMENT && token.text() == marker)
		});
		if let Some(item) = marked.next() {
			ensure!(marked.next().is_none(), "duplicate nixbox {kind} imports");
			if enabled {
				return Ok(());
			}
			let tokens = |source: &str| {
				rnix::tokenize(source)
					.filter(|(kind, _)| *kind != Kind::TOKEN_WHITESPACE)
					.map(|(kind, token)| (kind, token.to_owned()))
					.collect::<Vec<_>>()
			};
			ensure!(
				tokens(&item.to_string()) == tokens(&module),
				"nixbox {kind} wiring has manual edits; remove or relocate it before teardown"
			);
			let range = item.text_range();
			source.replace_range(usize::from(range.start())..usize::from(range.end()), "");
		} else if enabled {
			let end = usize::from(list.text_range().end()) - 1;
			source.insert_str(end, &format!("\n\t\t{module}\n\t"));
		}
		*self = Self::parse(&source);
		Ok(())
	}
}

fn read_main(path: &Path) -> Result<Doc> {
	anyhow::ensure!(
		path.exists(),
		"{} does not exist; create it before nixbox adds to it",
		path.display()
	);
	Doc::read(path)
}

fn save(doc: &Doc, original: &Doc, path: &Path) -> Result<()> {
	if doc != original {
		ensure!(
			rnix::Root::parse(&doc.render()).errors().is_empty(),
			"edit would produce invalid Nix in {}",
			path.display()
		);
		ensure!(
			&Doc::read(path)? == original,
			"{} changed while nixbox was editing it",
			path.display()
		);
		std::fs::write(path, doc.nested())
			.with_context(|| format!("writing {}", path.display()))?;
	}
	Ok(())
}

/// Brings the file's package list to `desired` by adding and removing
/// lines, switching between `home.packages` (or `environment.systemPackages`)
/// and `nixbox.packages` first when the mode changes.
pub(crate) fn write_packages(
	path: &Path,
	home: bool,
	desired: &Manifest,
	style: &NixFormat,
) -> Result<()> {
	let original = read_main(path)?;
	let mut doc = original.clone();
	edit_packages(&mut doc, home, desired, style)?;
	save(&doc, &original, path)
}

pub(crate) fn edit_packages(
	doc: &mut Doc,
	home: bool,
	desired: &Manifest,
	style: &NixFormat,
) -> Result<()> {
	validate_module(doc)?;
	switch_mode(doc, home, desired.mode)?;
	let attr = package_attr(home, desired.mode);
	let current = package_entries(doc, attr);
	let stale: Vec<&String> = current
		.iter()
		.map(|(name, _)| name)
		.filter(|name| !desired.packages.contains(*name))
		.collect();
	if !stale.is_empty() {
		let list = doc
			.find_list(attr)?
			.context("the package list disappeared")?;
		doc.remove_items(attr, |entry| {
			crate::scan::clean_token(&entry.token, list.with_pkgs)
				.is_some_and(|name| stale.contains(&&name))
		})?;
	}
	let missing: Vec<&String> = desired
		.packages
		.iter()
		.filter(|name| !current.iter().any(|(found, _)| found == *name))
		.collect();
	if !missing.is_empty() {
		let with_pkgs = doc.find_list(attr)?.is_some_and(|list| list.with_pkgs);
		if !with_pkgs {
			doc.ensure_args(&["pkgs"])?;
		}
		for name in missing {
			let item = if with_pkgs {
				name.clone()
			} else {
				format!("pkgs.{name}")
			};
			doc.add_item(attr, &item, None)?;
		}
	}
	doc.set_inline_import(
		"profile",
		&crate::format::format(&crate::manifest::rendered_profile_module(home), style),
		desired.mode == PackageMode::Profile,
	)?;
	Ok(())
}

/// Moves every item between the configuration list and `nixbox.packages`
/// when the file is not in `to` already.
fn switch_mode(doc: &mut Doc, home: bool, to: PackageMode) -> Result<()> {
	let from = mode(doc);
	if from == to {
		return Ok(());
	}
	let from_attr = package_attr(home, from);
	let to_attr = package_attr(home, to);
	let moving = match doc.find_list(from_attr)? {
		Some(list) => {
			let entries = doc.entries(&list);
			entries
				.into_iter()
				.map(|entry| {
					let token = match crate::scan::clean_token(&entry.token, list.with_pkgs) {
						Some(name) if list.with_pkgs => format!("pkgs.{name}"),
						_ => entry.token.clone(),
					};
					(token, entry.comment.filter(|_| entry.own_line))
				})
				.collect::<Vec<_>>()
		}
		None => Vec::new(),
	};
	doc.remove_items(from_attr, |_| true)?;
	if from == PackageMode::Profile {
		let list = doc
			.find_list(from_attr)?
			.context("nixbox.packages disappeared")?;
		let leftover = (list.open.0..=list.close.0).any(|index| {
			let code = code(&doc.lines[index]);
			let start = if index == list.open.0 {
				list.open.1 + 1
			} else {
				0
			};
			let end = if index == list.close.0 {
				list.close.1
			} else {
				code.len()
			};
			!code[start.min(end)..end].trim().is_empty()
		});
		anyhow::ensure!(
			!leftover,
			"`nixbox.packages` holds expressions nixbox cannot move; move them into `{to_attr}` by hand"
		);
		doc.remove_binding(from_attr)?;
	}
	if moving.is_empty() && to == PackageMode::Profile {
		doc.add_binding(&["nixbox.packages = [ ];".into()])?;
	}
	if !moving.is_empty() {
		doc.ensure_args(&["pkgs"])?;
	}
	for (token, comment) in moving {
		doc.add_item(to_attr, &token, comment.as_deref())?;
	}
	Ok(())
}

/// Brings the file's nixbox flake outputs to `desired`: package lines in
/// the package list and module lines in `imports`.
pub(crate) fn write_flakes(
	path: &Path,
	home: bool,
	desired: &FlakeManifest,
	mode: PackageMode,
) -> Result<()> {
	let original = read_main(path)?;
	let mut doc = original.clone();
	edit_flakes(&mut doc, home, desired, mode)?;
	save(&doc, &original, path)
}

pub(crate) fn edit_flakes(
	doc: &mut Doc,
	home: bool,
	desired: &FlakeManifest,
	mode: PackageMode,
) -> Result<()> {
	validate_module(doc)?;
	switch_mode(doc, home, mode)?;
	let current = load_flakes(doc, home);
	let attr = package_attr(home, mode);

	let keep_package = |repo: &str, package: &str| {
		desired
			.packages
			.get(repo)
			.is_some_and(|packages| packages.contains(package))
			&& desired.input_for(repo) == current.input_for(repo)
	};
	let keep_module = |repo: &str, module: &str| {
		desired
			.modules
			.get(repo)
			.is_some_and(|modules| modules.contains(module))
			&& desired.input_for(repo) == current.input_for(repo)
	};
	doc.remove_items(attr, |entry| {
		flake_entry(entry).is_some_and(|(_, output, repo)| {
			crate::manifest::PACKAGE_PREFIXES
				.iter()
				.find_map(|prefix| output.strip_prefix(prefix))
				.is_some_and(|package| !keep_package(&repo, &crate::manifest::unquote(package)))
		})
	})?;
	doc.remove_items("imports", |entry| {
		flake_entry(entry).is_some_and(|(_, module, repo)| !keep_module(&repo, &module))
	})?;

	let kept = load_flakes(doc, home);
	let mut args_ready = false;
	for (repo, packages) in &desired.packages {
		for package in packages {
			if kept
				.packages
				.get(repo)
				.is_some_and(|found| found.contains(package))
			{
				continue;
			}
			if !args_ready {
				doc.ensure_args(&["inputs", "pkgs"])?;
				args_ready = true;
			}
			let input = desired.input_for(repo);
			let item = format!(
				"inputs.{input}.{}{}",
				crate::manifest::PACKAGE_PREFIXES[0],
				attr_name(package)
			);
			doc.add_item(attr, &item, Some(&format!("github:{repo}")))?;
		}
	}
	for (repo, modules) in &desired.modules {
		for module in modules {
			if kept
				.modules
				.get(repo)
				.is_some_and(|found| found.contains(module))
			{
				continue;
			}
			if !args_ready {
				doc.ensure_args(&["inputs"])?;
				args_ready = true;
			}
			let input = desired.input_for(repo);
			doc.add_item(
				"imports",
				&format!("inputs.{input}.{module}"),
				Some(&format!("github:{repo}")),
			)?;
		}
	}
	Ok(())
}

/// Marks hand-written lines declaring `input`'s `package` as nixbox's, by
/// giving them the `# github:owner/repo` comment nixbox writes.
pub(crate) fn adopt_flake_package(
	path: &Path,
	home: bool,
	input: &str,
	package: &str,
	repo: &str,
) -> Result<bool> {
	let original = read_main(path)?;
	let mut doc = original.clone();
	let attr = package_attr(home, mode(&doc));
	let Some(list) = doc.find_list(attr)? else {
		return Ok(false);
	};
	let mut adopted = false;
	for entry in doc.entries(&list) {
		if !entry.own_line || entry.comment.is_some() {
			continue;
		}
		let Some((found_input, found_package)) = crate::scan::flake_package_token(&entry.token)
		else {
			continue;
		};
		if found_input == input && found_package == package {
			doc.lines[entry.line].push_str(&format!(" # github:{repo}"));
			adopted = true;
		}
	}
	save(&doc, &original, path)?;
	Ok(adopted)
}

/// Options set on lines of their own at the top of the module, in the form
/// nixbox writes: `programs.git.enable = true;`.
pub(crate) fn load_settings(doc: &Doc) -> SettingsManifest {
	let mut manifest = SettingsManifest::default();
	for (path, value, _) in setting_lines(doc) {
		manifest.values.insert(path, value);
	}
	manifest
}

fn setting_lines(doc: &Doc) -> Vec<(OptionPath, SettingValue, usize)> {
	doc.top_level_lines()
		.into_iter()
		.filter_map(|index| {
			let (path, value) = crate::settings::parse_line(code(&doc.lines[index]).trim())?;
			Some((path, value, index))
		})
		.collect()
}

/// Conventional modules accept both dotted and nested literal settings.
pub(crate) fn write_settings(path: &Path, desired: &SettingsManifest) -> Result<()> {
	let original = read_main(path)?;
	validate_module(&original)?;
	let doc = Doc::parse(&conventional::render(&original, Some(desired))?);
	save(&doc, &original, path)
}

pub(crate) fn edit_settings(doc: &mut Doc, desired: &SettingsManifest) -> Result<()> {
	validate_module(doc)?;
	let current = setting_lines(doc);
	let render = |path: &OptionPath, value: &SettingValue| {
		format!(
			"{} = {};",
			crate::settings::option_path_display(path),
			value.to_nix()
		)
	};
	let mut doomed = Vec::new();
	for (path, value, line) in &current {
		match desired.values.get(path) {
			Some(wanted) if wanted != value => doc.replace_code(*line, &render(path, wanted)),
			Some(_) => {}
			None => doomed.push(*line),
		}
	}
	doomed.sort_unstable_by(|a, b| b.cmp(a));
	for line in doomed {
		doc.lines.remove(line);
	}
	for (path, value) in &desired.values {
		if !current.iter().any(|(found, _, _)| found == path) {
			let attr = crate::settings::option_path_display(path);
			ensure!(
				doc.find_attr(&attr).is_none(),
				"{attr} is already defined in a form nixbox cannot edit"
			);
			doc.add_binding(&[render(path, value)])?;
		}
	}
	Ok(())
}

/// Removes `module` from the file's `imports`, matching the import by file
/// name, and reports whether it was there.
pub(crate) fn remove_import(path: &Path, module: &Path) -> Result<bool> {
	if !path.exists() {
		return Ok(false);
	}
	let Some(name) = module.file_name().and_then(|name| name.to_str()) else {
		return Ok(false);
	};
	let original = Doc::read(path)?;
	let mut doc = original.clone();
	let removed = doc.remove_items("imports", |entry| {
		entry.token == name || entry.token.ends_with(&format!("/{name}"))
	})?;
	save(&doc, &original, path)?;
	Ok(removed > 0)
}

#[cfg(test)]
mod tests {
	use super::*;

	const HOME: &str = "{ config, pkgs, ... }:\n\n{\n  home.username = \"me\";\n\n  # Tools\n  home.packages = with pkgs; [\n    ripgrep # search\n    fd\n  ];\n\n  programs.git.enable = true;\n}\n";

	#[test]
	fn lists_are_found_with_their_items() {
		let doc = Doc::parse(HOME);
		let list = doc.find_list("home.packages").unwrap().unwrap();
		assert!(list.with_pkgs);
		let entries = doc.entries(&list);
		let tokens: Vec<_> = entries.iter().map(|entry| entry.token.as_str()).collect();
		assert_eq!(tokens, ["ripgrep", "fd"]);
		assert_eq!(entries[0].comment.as_deref(), Some("search"));
		assert!(
			doc.find_list("environment.systemPackages")
				.unwrap()
				.is_none()
		);
	}

	#[test]
	fn a_binding_that_is_not_a_list_is_refused() {
		let doc = Doc::parse("{ pkgs, ... }: {\n  home.packages = lib.mkAfter [ pkgs.fd ];\n}\n");
		assert!(doc.find_list("home.packages").is_err());
	}

	#[test]
	fn items_join_the_end_of_a_multiline_list_with_its_indentation() {
		let mut doc = Doc::parse(HOME);
		doc.add_item("home.packages", "bat", None).unwrap();
		assert!(doc.render().contains("    fd\n    bat\n  ];"));
		assert!(doc.render().contains("ripgrep # search"));
	}

	#[test]
	fn items_join_a_one_line_list_on_its_line() {
		let mut doc = Doc::parse("{ pkgs, ... }: {\n\thome.packages = [ pkgs.fd ];\n}\n");
		doc.add_item("home.packages", "pkgs.bat", None).unwrap();
		assert_eq!(
			doc.render(),
			"{ pkgs, ... }: {\n\thome.packages = [ pkgs.fd pkgs.bat ];\n}\n"
		);
		let mut empty = Doc::parse("{ pkgs, ... }: {\n\thome.packages = [ ];\n}\n");
		empty.add_item("home.packages", "pkgs.bat", None).unwrap();
		assert!(empty.render().contains("[ pkgs.bat ];"));
	}

	#[test]
	fn a_commented_item_splits_a_one_line_list() {
		let mut doc = Doc::parse("{ inputs, ... }: {\n\timports = [ ./a.nix ];\n}\n");
		doc.add_item(
			"imports",
			"inputs.x.homeModules.default",
			Some("github:o/x"),
		)
		.unwrap();
		assert_eq!(
			doc.render(),
			"{ inputs, ... }: {\n\timports = [\n\t\t./a.nix\n\t\tinputs.x.homeModules.default # github:o/x\n\t];\n}\n"
		);
	}

	#[test]
	fn a_missing_list_is_created_as_the_last_binding() {
		let mut doc = Doc::parse("{ pkgs, ... }:\n{\n\thome.username = \"me\";\n}\n");
		doc.add_item("home.packages", "pkgs.fd", None).unwrap();
		assert_eq!(
			doc.render(),
			"{ pkgs, ... }:\n{\n\thome.username = \"me\";\n\thome.packages = [\n\t\tpkgs.fd\n\t];\n}\n"
		);
		let mut one_line = Doc::parse("{ ... }: { imports = [ ./a.nix ]; }\n");
		one_line.add_item("home.packages", "pkgs.fd", None).unwrap();
		let rendered = one_line.render();
		assert!(rendered.contains("home.packages = [\n"), "{rendered}");
		assert!(rendered.trim_end().ends_with('}'));
	}

	#[test]
	fn the_body_after_let_is_found() {
		let mut doc = Doc::parse(
			"{ pkgs, ... }:\nlet\n  x = { a = 1; };\nin\n{\n  home.username = \"me\";\n}\n",
		);
		doc.add_item("home.packages", "pkgs.fd", None).unwrap();
		assert!(
			doc.render().ends_with(
				"  home.username = \"me\";\n  home.packages = [\n    pkgs.fd\n  ];\n}\n"
			)
		);
	}

	#[test]
	fn items_are_removed_by_line_or_by_token() {
		let mut doc = Doc::parse(HOME);
		assert_eq!(
			doc.remove_items("home.packages", |entry| entry.token == "ripgrep")
				.unwrap(),
			1
		);
		assert!(!doc.render().contains("ripgrep"));
		assert!(doc.render().contains("# Tools"));
		let mut inline =
			Doc::parse("{ pkgs, ... }: {\n\thome.packages = [ pkgs.fd pkgs.bat ];\n}\n");
		inline
			.remove_items("home.packages", |entry| entry.token == "pkgs.fd")
			.unwrap();
		assert!(inline.render().contains("[ pkgs.bat ];"));
	}

	#[test]
	fn nested_expressions_are_not_items() {
		let doc = Doc::parse(
			"{ pkgs, ... }: {\n  home.packages = [\n    (pkgs.foo.override {\n      x = 1;\n    })\n    pkgs.fd\n  ];\n}\n",
		);
		let list = doc.find_list("home.packages").unwrap().unwrap();
		let tokens: Vec<_> = doc
			.entries(&list)
			.into_iter()
			.map(|entry| entry.token)
			.collect();
		assert_eq!(tokens, ["pkgs.fd"]);
	}

	#[test]
	fn arguments_are_added_once() {
		let mut doc = Doc::parse("{ config, ... }:\n{\n}\n");
		doc.ensure_args(&["inputs", "pkgs"]).unwrap();
		doc.ensure_args(&["inputs", "pkgs"]).unwrap();
		assert_eq!(doc.lines[0], "{ inputs, pkgs, config, ... }:");
		let mut plain = Doc::parse("{\n  home.username = \"me\";\n}\n");
		plain.ensure_args(&["pkgs"]).unwrap();
		assert_eq!(plain.lines[0], "{ pkgs, ... }:");
		let mut empty = Doc::parse("{ }: { }\n");
		empty.ensure_args(&["pkgs"]).unwrap();
		assert_eq!(empty.lines[0], "{ pkgs, ... }: { }");
	}

	#[test]
	fn top_level_lines_skip_nested_bindings() {
		let doc = Doc::parse(
			"{ ... }:\n{\n  a.b = true;\n  programs.git = {\n    enable = true;\n  };\n  c = [\n    \"x\"\n  ];\n}\n",
		);
		assert_eq!(doc.top_level_lines(), [2]);
	}

	#[test]
	fn a_binding_on_its_own_lines_can_be_removed() {
		let mut doc =
			Doc::parse("{ ... }:\n{\n  nixbox.packages = [\n    pkgs.fd\n  ];\n  a = 1;\n}\n");
		assert!(doc.remove_binding("nixbox.packages").unwrap());
		assert_eq!(doc.render(), "{ ... }:\n{\n  a = 1;\n}\n");
	}

	#[test]
	fn generated_modules_are_recognised_by_name() {
		assert!(is_generated(std::path::Path::new(
			"/c/nixbox-home-packages.nix"
		)));
		assert!(!is_generated(std::path::Path::new("/c/home.nix")));
	}

	struct TempFile(std::path::PathBuf);

	impl TempFile {
		fn new(label: &str, content: &str) -> Self {
			let path = std::env::temp_dir()
				.join(format!("inline-nixbox-{label}-{}.nix", std::process::id()));
			std::fs::write(&path, content).unwrap();
			Self(path)
		}

		fn read(&self) -> String {
			std::fs::read_to_string(&self.0).unwrap()
		}
	}

	impl Drop for TempFile {
		fn drop(&mut self) {
			let _ = std::fs::remove_file(&self.0);
		}
	}

	#[test]
	fn packages_move_between_lists_with_the_mode() {
		let file = TempFile::new("mode", HOME);
		let mut manifest = load_packages(&Doc::read(&file.0).unwrap(), true);
		assert_eq!(manifest.packages.len(), 2);
		manifest.mode = PackageMode::Profile;
		manifest.add("bat");
		write_packages(&file.0, true, &manifest, &NixFormat::default()).unwrap();
		let profile = file.read();
		assert!(
			profile.contains(
				"  home = {\n    username = \"me\";\n\n    # Tools\n    packages = with pkgs; [\n    ];"
			),
			"{profile}"
		);
		assert!(
			profile.contains(
				"  nixbox.packages = [\n    pkgs.ripgrep # search\n    pkgs.fd\n    pkgs.bat\n  ];"
			),
			"{profile}"
		);
		let reloaded = load_packages(&Doc::read(&file.0).unwrap(), true);
		assert_eq!(reloaded.mode, PackageMode::Profile);
		assert_eq!(reloaded.packages, manifest.packages);

		manifest.mode = PackageMode::Configuration;
		write_packages(&file.0, true, &manifest, &NixFormat::default()).unwrap();
		let back = file.read();
		assert!(!back.contains("nixbox.packages"), "{back}");
		assert!(
			back.contains("      pkgs.ripgrep # search\n      pkgs.fd\n      pkgs.bat\n    ];"),
			"{back}"
		);
		assert!(back.contains("programs.git.enable = true;"));
	}

	#[test]
	fn switching_out_of_a_grouped_profile_collapses_the_remaining_option() {
		let file = TempFile::new(
			"grouped-profile",
			"{ pkgs, ... }: {\n  nixbox = {\n    packages = [ pkgs.fd ];\n    other = true;\n  };\n}\n",
		);
		let mut manifest = load_packages(&Doc::read(&file.0).unwrap(), true);
		manifest.mode = PackageMode::Configuration;
		write_packages(&file.0, true, &manifest, &NixFormat::default()).unwrap();
		let output = file.read();
		assert!(output.contains("nixbox.other = true;"), "{output}");
		assert!(output.contains("home.packages = [\n    pkgs.fd\n  ];"));
	}

	#[test]
	fn flake_outputs_are_lines_with_their_repository() {
		let file = TempFile::new(
			"flakes",
			"{ pkgs, ... }:\n{\n\thome.packages = [ pkgs.fd ];\n}\n",
		);
		let mut flakes = FlakeManifest::default();
		flakes.inputs.insert("owner/tool".into(), "tool".into());
		flakes.add_package("owner/tool".into(), "default".into());
		flakes.add("owner/tool".into(), "homeModules.default".into());
		write_flakes(&file.0, true, &flakes, PackageMode::Configuration).unwrap();
		assert_eq!(
			file.read(),
			"{ inputs, pkgs, ... }:\n{\n\thome.packages = [\n\t\tpkgs.fd\n\t\tinputs.tool.packages.${pkgs.stdenv.hostPlatform.system}.default # github:owner/tool\n\t];\n\timports = [\n\t\tinputs.tool.homeModules.default # github:owner/tool\n\t];\n}\n"
		);
		let loaded = load_flakes(&Doc::read(&file.0).unwrap(), true);
		assert_eq!(loaded.outputs(), flakes.outputs());
		assert_eq!(loaded.input_for("owner/tool"), "tool");
		assert_eq!(
			load_packages(&Doc::read(&file.0).unwrap(), true)
				.packages
				.len(),
			1
		);

		write_flakes(
			&file.0,
			true,
			&FlakeManifest::default(),
			PackageMode::Configuration,
		)
		.unwrap();
		assert_eq!(
			file.read(),
			"{ inputs, pkgs, ... }:\n{\n\thome.packages = [\n\t\tpkgs.fd\n\t];\n\timports = [\n\t];\n}\n"
		);
	}

	#[test]
	fn settings_are_rewritten_on_their_own_lines() {
		let file = TempFile::new("settings", HOME);
		let mut settings = conventional::load(&file.read());
		let enable = vec!["programs".to_string(), "git".into(), "enable".into()];
		let username = vec!["home".to_string(), "username".into()];
		assert_eq!(settings.values[&enable], SettingValue::Bool(true));
		settings.apply(&enable, Some(&SettingValue::Bool(false)));
		settings.apply(&username, None);
		settings.apply(
			&["programs".to_string(), "git".into(), "ignores".into()],
			Some(&SettingValue::StrList(vec![".direnv".into()])),
		);
		write_settings(&file.0, &settings).unwrap();
		let written = file.read();
		assert!(!written.contains("home.username"));
		assert!(
			written.contains(
				"  programs.git = {\n    enable = false;\n    ignores = [ \".direnv\" ];\n  };\n}\n"
			),
			"{written}"
		);
		assert_eq!(conventional::load(&file.read()), settings);
	}

	#[test]
	fn package_writes_group_the_whole_body_and_settings_collapse_it_again() {
		let file = TempFile::new(
			"branches",
			r#"{ pkgs, ... }:
let untouched = { a.b = 1; a.c = 2; }; in {
  # Git
  programs.git.enable = true; # keep
  home.packages = [ pkgs.fd ];
  programs.zsh.enable = true;
  programs.git.settings."a.b".color = "red";
  programs.git.settings."a.b".alias = ''
    exact ${pkgs.fd}
  '';
}"#,
		);
		let mut packages = load_packages(&Doc::read(&file.0).unwrap(), true);
		packages.add("bat");
		write_packages(&file.0, true, &packages, &NixFormat::default()).unwrap();
		let grouped = file.read();
		assert!(grouped.contains("let untouched = { a.b = 1; a.c = 2; }; in {"));
		assert!(
			grouped.contains("programs = {\n    git = {\n      # Git\n      enable = true; # keep"),
			"{grouped}"
		);
		assert!(grouped.contains("settings.\"a.b\" = {\n        color = \"red\";"));
		assert!(
			grouped.contains("alias = ''\n          exact ${pkgs.fd}\n        '';"),
			"{grouped}"
		);
		assert!(grouped.contains("    zsh.enable = true;"));
		assert_eq!(Doc::parse(&grouped).nested(), grouped);

		let settings = crate::settings::SettingsFile::new(&file.0);
		let mut desired = settings.load().unwrap();
		assert!(desired.apply(&["programs".into(), "zsh".into(), "enable".into()], None));
		assert!(desired.apply(
			&[
				"programs".into(),
				"git".into(),
				"settings".into(),
				"a.b".into(),
				"color".into()
			],
			None
		));
		desired.apply(
			&["programs".into(), "git".into(), "enable".into()],
			Some(&SettingValue::Bool(false)),
		);
		settings.write(&desired).unwrap();
		let collapsed = file.read();
		assert!(collapsed.contains("programs.git = {\n    # Git\n    enable = false; # keep"));
		assert!(collapsed.contains("settings.\"a.b\".alias = ''"));
		assert!(!collapsed.contains("zsh"));
		assert_eq!(settings.load().unwrap(), desired);
	}

	#[test]
	fn nesting_leaves_opaque_expressions_and_unsafe_modules_alone() {
		let source = r#"{
  a.b = 1;
  a.c = 2;
  x = rec { f.one = 1; f.two = f.one; };
  y = { inherit pkgs; f.one = 1; f.two = 2; };
  z = lib.mkIf cond { f.one = 1; f.two = 2; };
  dyn.${name}.one = true;
  imports = [ { f.one = 1; f.two = 2; } ];
}"#;
		let nested = Doc::parse(source).nested();
		assert!(nested.contains("a = {\n    b = 1;\n    c = 2;"));
		for line in source.lines().skip(3) {
			assert!(nested.contains(line), "{line}: {nested}");
		}
		for unsafe_source in [
			"rec { a.b = 1; a.c = 2; }",
			"{ config.a = 1; config.b = 2; }",
			"{ a.b = 1; a.b = 2; }",
			"{ a.b = 1; a.c = ; }",
		] {
			assert_eq!(Doc::parse(unsafe_source).nested(), unsafe_source);
		}
	}

	#[test]
	fn multi_line_values_move_with_their_binding() {
		let source = "{\n  a.b = [\n    x\n  ];\n  a.c = 1;\n}\n";
		let nested = nest(source).unwrap();
		assert_eq!(
			nested,
			"{\n  a = {\n    b = [\n      x\n    ];\n    c = 1;\n  };\n}\n"
		);
		assert_eq!(nest(&nested).unwrap(), nested);
	}

	#[test]
	fn a_blank_line_stays_before_the_new_group() {
		let source = "{\n  x = 1;\n\n  a.b = 1;\n  a.c = 2;\n}\n";
		assert_eq!(
			nest(source).unwrap(),
			"{\n  x = 1;\n\n  a = {\n    b = 1;\n    c = 2;\n  };\n}\n"
		);
	}

	#[test]
	fn indented_strings_move_only_when_their_value_is_kept() {
		let spaces = "{\n  a.b = ''\n    one\n\n      two\n  '';\n  a.c = 1;\n}\n";
		assert_eq!(
			nest(spaces).unwrap(),
			"{\n  a = {\n    b = ''\n      one\n\n        two\n    '';\n    c = 1;\n  };\n}\n"
		);
		// Nix strips only spaces, so tab-indented string lines stay put.
		let tabs = "{\n\ta.b = ''\n\t\tone\n\t'';\n\ta.c = 1;\n}\n";
		assert_eq!(
			nest(tabs).unwrap(),
			"{\n\ta = {\n\t\tb = ''\n\t\tone\n\t'';\n\t\tc = 1;\n\t};\n}\n"
		);
		// A line left of the binding would change the stripped indentation.
		let shallow = "{\n  a.b = ''\n    one\n two\n  '';\n  a.c = 1;\n}\n";
		assert!(nest(shallow).unwrap().contains("\n    one\n two\n  '';"));
	}

	#[test]
	fn a_single_nested_package_list_becomes_a_dotted_path() {
		let file = TempFile::new(
			"nested-list",
			"{ pkgs, ... }: { home = { packages = [ pkgs.fd ]; }; }",
		);
		let mut manifest = load_packages(&Doc::read(&file.0).unwrap(), true);
		assert!(manifest.packages.contains("fd"));
		manifest.add("ripgrep");
		write_packages(&file.0, true, &manifest, &NixFormat::default()).unwrap();
		assert_eq!(
			file.read(),
			"{ pkgs, ... }: {\n  home.packages = [ pkgs.fd pkgs.ripgrep ];\n}"
		);
	}

	#[test]
	fn a_missing_main_file_is_not_created() {
		let path =
			std::env::temp_dir().join(format!("nixbox-inline-missing-{}.nix", std::process::id()));
		assert!(write_packages(&path, true, &Manifest::default(), &NixFormat::default()).is_err());
		assert!(!path.exists());
	}
}
