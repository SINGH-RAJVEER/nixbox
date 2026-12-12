//! The built-in formatter for the Nix files nixbox owns.
//!
//! It re-indents each line from the syntax tree, trims trailing whitespace,
//! and limits runs of blank lines. It never joins or splits lines, so the
//! line-based markers nixbox reads back (`# nixbox:packages:start` and the
//! rest) stay where the renderer put them. The inside of multi-line strings
//! and block comments is copied byte for byte, because whitespace there can
//! be part of the value.
//!
//! Formatting never changes what a file means: the result must parse and
//! carry the same tokens as the input, or the input is returned unchanged.

use std::ops::Range;

use nixbox_config::NixFormat;
use rnix::{SyntaxKind as Kind, SyntaxToken};

/// Format `source` in `style`. Input that does not parse, or whose
/// formatted form would differ in anything but layout, comes back as is.
#[must_use]
pub fn format(source: &str, style: &NixFormat) -> String {
	let Some(formatted) = reformat(source, style) else {
		return source.to_string();
	};
	match (significant(source), significant(&formatted)) {
		(Some(before), Some(after)) if before == after => formatted,
		_ => source.to_string(),
	}
}

/// Whether `source` is already in `style`.
#[must_use]
pub fn is_formatted(source: &str, style: &NixFormat) -> bool {
	format(source, style) == source
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
	/// `{`, `[`, `(` or `${`.
	Delimiter,
	/// `let`, closed by `in`.
	Let,
	/// A binding's `=`, closed by its `;`.
	Assign,
	/// A string, whose inside is never re-indented.
	Str,
}

fn reformat(source: &str, style: &NixFormat) -> Option<String> {
	let parsed = rnix::Root::parse(source);
	if !parsed.errors().is_empty() {
		return None;
	}
	let root = parsed.syntax();
	let starts = line_starts(source);
	let line_of = |offset: usize| starts.partition_point(|&start| start <= offset) - 1;

	// Multi-line strings and block comments, whose inside is kept verbatim.
	let mut protected: Vec<Range<usize>> = Vec::new();
	for element in root.descendants_with_tokens() {
		let (kind, range) = match &element {
			rnix::NodeOrToken::Node(node) => (node.kind(), node.text_range()),
			rnix::NodeOrToken::Token(token) => (token.kind(), token.text_range()),
		};
		if matches!(kind, Kind::NODE_STRING | Kind::TOKEN_COMMENT) {
			let range = usize::from(range.start())..usize::from(range.end());
			if source[range.clone()].contains('\n') {
				protected.push(range);
			}
		}
	}
	let inside = |offset: usize| {
		protected
			.iter()
			.any(|range| range.start < offset && offset < range.end)
	};

	let mut depths: Vec<Option<usize>> = vec![None; starts.len()];
	let mut stack: Vec<(Frame, usize)> = Vec::new();
	let mut last_line = None;
	for token in root
		.descendants_with_tokens()
		.filter_map(|element| element.into_token())
	{
		if token.kind() == Kind::TOKEN_WHITESPACE {
			continue;
		}
		let offset = usize::from(token.text_range().start());
		let line = line_of(offset);
		if last_line != Some(line) {
			last_line = Some(line);
			depths[line] = Some(depth(&stack, &token));
		}
		step(&mut stack, &token, line);
	}

	let unit = style.unit();
	let max_blank = usize::from(style.max_blank_lines.min(*NixFormat::MAX_BLANK_LINES.end()));
	let mut out: Vec<String> = Vec::with_capacity(starts.len());
	let mut blank_run = 0;
	for (index, &start) in starts.iter().enumerate() {
		let end = starts.get(index + 1).map_or(source.len(), |&next| next - 1);
		if start > source.len() || (start == source.len() && index + 1 == starts.len()) {
			break;
		}
		let raw = &source[start..end];
		if index > 0 && inside(start) {
			blank_run = 0;
			out.push(raw.to_string());
			continue;
		}
		let keep_tail = end < source.len() && inside(end);
		let content = if keep_tail {
			raw.trim_start()
		} else {
			raw.trim()
		};
		if content.is_empty() && !keep_tail {
			if out.is_empty() || blank_run >= max_blank {
				continue;
			}
			blank_run += 1;
			out.push(String::new());
			continue;
		}
		blank_run = 0;
		let levels = depths[index].unwrap_or(0);
		out.push(format!("{}{content}", unit.repeat(levels)));
	}
	while out.last().is_some_and(String::is_empty) {
		out.pop();
	}
	let mut formatted = out.join("\n");
	formatted.push('\n');
	Some(formatted)
}

/// The indentation of a line whose first token is `token`: one level per
/// distinct line that opened a frame still open. A line that closes a frame
/// drops every frame opened on that frame's line, so `foo = [` and its `];`
/// line up.
fn depth(stack: &[(Frame, usize)], token: &SyntaxToken) -> usize {
	let closed = stack
		.last()
		.filter(|(frame, _)| closes(*frame, token))
		.map(|&(_, line)| line);
	let mut lines: Vec<usize> = stack
		.iter()
		.map(|&(_, line)| line)
		.filter(|&line| Some(line) != closed)
		.collect();
	lines.dedup();
	lines.len()
}

fn closes(frame: Frame, token: &SyntaxToken) -> bool {
	match frame {
		Frame::Delimiter => matches!(
			token.kind(),
			Kind::TOKEN_R_BRACE
				| Kind::TOKEN_R_BRACK
				| Kind::TOKEN_R_PAREN
				| Kind::TOKEN_INTERPOL_END
		),
		Frame::Let => token.kind() == Kind::TOKEN_IN,
		Frame::Assign => is_binding_end(token),
		Frame::Str => token.kind() == Kind::TOKEN_STRING_END,
	}
}

fn is_binding_end(token: &SyntaxToken) -> bool {
	token.kind() == Kind::TOKEN_SEMICOLON
		&& token
			.parent()
			.is_some_and(|parent| parent.kind() == Kind::NODE_ATTRPATH_VALUE)
}

fn step(stack: &mut Vec<(Frame, usize)>, token: &SyntaxToken, line: usize) {
	let pop_through = |stack: &mut Vec<(Frame, usize)>, wanted: Frame| {
		while let Some((frame, _)) = stack.pop() {
			if frame == wanted {
				break;
			}
		}
	};
	match token.kind() {
		Kind::TOKEN_L_BRACE
		| Kind::TOKEN_L_BRACK
		| Kind::TOKEN_L_PAREN
		| Kind::TOKEN_INTERPOL_START => {
			stack.push((Frame::Delimiter, line));
		}
		Kind::TOKEN_R_BRACE
		| Kind::TOKEN_R_BRACK
		| Kind::TOKEN_R_PAREN
		| Kind::TOKEN_INTERPOL_END => {
			pop_through(stack, Frame::Delimiter);
		}
		Kind::TOKEN_LET => stack.push((Frame::Let, line)),
		Kind::TOKEN_IN => pop_through(stack, Frame::Let),
		Kind::TOKEN_ASSIGN
			if token
				.parent()
				.is_some_and(|parent| parent.kind() == Kind::NODE_ATTRPATH_VALUE) =>
		{
			stack.push((Frame::Assign, line));
		}
		Kind::TOKEN_SEMICOLON
			if is_binding_end(token)
				&& stack
					.last()
					.is_some_and(|(frame, _)| *frame == Frame::Assign) =>
		{
			stack.pop();
		}
		Kind::TOKEN_STRING_START => stack.push((Frame::Str, line)),
		Kind::TOKEN_STRING_END => pop_through(stack, Frame::Str),
		_ => {}
	}
}

fn line_starts(source: &str) -> Vec<usize> {
	std::iter::once(0)
		.chain(source.match_indices('\n').map(|(index, _)| index + 1))
		.collect()
}

/// Every token but whitespace, with comments' trailing blanks dropped: what
/// formatting must preserve.
fn significant(source: &str) -> Option<Vec<String>> {
	let parsed = rnix::Root::parse(source);
	if !parsed.errors().is_empty() {
		return None;
	}
	Some(
		parsed
			.syntax()
			.descendants_with_tokens()
			.filter_map(|element| element.into_token())
			.filter(|token| token.kind() != Kind::TOKEN_WHITESPACE)
			.map(|token| match token.kind() {
				Kind::TOKEN_COMMENT => token.text().trim_end().to_string(),
				_ => token.text().to_string(),
			})
			.collect(),
	)
}

#[cfg(test)]
mod tests {
	use nixbox_config::IndentStyle;

	use super::*;

	fn spaces(width: u8) -> NixFormat {
		NixFormat {
			indent: IndentStyle::Spaces,
			indent_width: width,
			..NixFormat::default()
		}
	}

	const SAMPLE: &str = "# Managed by nixbox.\n{ pkgs, ... }:\nlet\n\tname = \"x\";\nin\n{\n\tflake.modules.nixos.key =\n\t\t{ pkgs, ... }:\n\t\t{\n\t\t\tenvironment.systemPackages = [\n\t\t\t\t# nixbox:packages:start\n\t\t\t\tpkgs.fd\n\t\t\t\t# nixbox:packages:end\n\t\t\t];\n\t\t};\n\tscript = ''\n\t\techo ${name}\n\t\t  kept\n\t'';\n}\n";

	#[test]
	fn default_style_keeps_tab_indented_output_byte_for_byte() {
		assert_eq!(format(SAMPLE, &NixFormat::default()), SAMPLE);
	}

	#[test]
	fn spaces_reindent_code_but_not_string_interiors() {
		let formatted = format(SAMPLE, &spaces(2));
		assert!(formatted.contains("\n  flake.modules.nixos.key =\n    { pkgs, ... }:\n"));
		assert!(
			formatted
				.contains("\n        pkgs.fd\n        # nixbox:packages:end\n      ];\n    };\n")
		);
		assert!(formatted.contains("  script = ''\n\t\techo ${name}\n\t\t  kept\n\t'';\n"));
		assert!(formatted.contains("let\n  name = \"x\";\nin\n{\n"));
	}

	#[test]
	fn formatting_is_idempotent_and_preserves_every_token() {
		let messy = "{\n      a = [\n pkgs.fd   \n\n\n\n      ];   \n b =\n {\n c = 1; };\n}\n\n\n";
		for style in [NixFormat::default(), spaces(2), spaces(4)] {
			let once = format(messy, &style);
			assert_eq!(format(&once, &style), once);
			assert_eq!(significant(&once), significant(messy));
			assert!(!once.ends_with("\n\n"));
		}
		assert_eq!(
			format(messy, &NixFormat::default()),
			"{\n\ta = [\n\t\tpkgs.fd\n\n\t];\n\tb =\n\t\t{\n\t\t\tc = 1; };\n}\n"
		);
	}

	#[test]
	fn blank_lines_are_capped() {
		let source = "{\n\ta = 1;\n\n\n\tb = 2;\n}\n";
		let none = NixFormat {
			max_blank_lines: 0,
			..NixFormat::default()
		};
		assert_eq!(format(source, &none), "{\n\ta = 1;\n\tb = 2;\n}\n");
		assert_eq!(
			format(source, &NixFormat::default()),
			"{\n\ta = 1;\n\n\tb = 2;\n}\n"
		);
	}

	#[test]
	fn invalid_nix_is_returned_unchanged() {
		let broken = "{\n      a = ;\n";
		assert_eq!(format(broken, &spaces(2)), broken);
	}
}
