//! Git patch sections and line classification shared by both interfaces.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
	Added,
	Deleted,
	Renamed,
	Modified,
}

impl Change {
	pub fn letter(self) -> &'static str {
		match self {
			Self::Added => "A",
			Self::Deleted => "D",
			Self::Renamed => "R",
			Self::Modified => "M",
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
	/// `diff --git`, which starts a file.
	File,
	/// Metadata between a file header and its first hunk.
	Header,
	Hunk,
	Added,
	Removed,
	Context,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
	pub path: String,
	pub change: Change,
	pub added: usize,
	pub removed: usize,
	/// This file's lines within `Diff::lines`.
	pub lines: Range<usize>,
	/// Index of the widest line in this file.
	pub widest: usize,
}

/// A Git-format diff split into kinds of lines and per-file sections.
#[derive(Debug, Default)]
pub struct Diff {
	pub lines: Vec<(Kind, String)>,
	pub files: Vec<FileDiff>,
}

impl Diff {
	pub fn parse(text: &str) -> Self {
		let mut diff = Self::default();
		let mut in_hunk = false;
		for (index, raw) in text.lines().enumerate() {
			let kind = if let Some(header) = raw.strip_prefix("diff --git ") {
				in_hunk = false;
				diff.files.push(FileDiff {
					path: header
						.split_once(" b/")
						.map_or(header, |(_, path)| path)
						.to_owned(),
					change: Change::Modified,
					added: 0,
					removed: 0,
					lines: index..index,
					widest: index,
				});
				Kind::File
			} else if raw.starts_with("@@") {
				in_hunk = true;
				Kind::Hunk
			} else if !in_hunk {
				Kind::Header
			} else if raw.starts_with('+') {
				Kind::Added
			} else if raw.starts_with('-') {
				Kind::Removed
			} else {
				Kind::Context
			};
			let text = raw.replace('\t', "    ");
			if let Some(file) = diff.files.last_mut() {
				if diff
					.lines
					.get(file.widest)
					.is_some_and(|(_, line)| text.len() >= line.len())
				{
					file.widest = index;
				}
				file.lines.end = index.saturating_add(1);
				match kind {
					Kind::Added => file.added = file.added.saturating_add(1),
					Kind::Removed => file.removed = file.removed.saturating_add(1),
					Kind::Header if raw.starts_with("new file mode") => file.change = Change::Added,
					Kind::Header if raw.starts_with("deleted file mode") => {
						file.change = Change::Deleted
					}
					Kind::Header if raw.starts_with("rename from") => file.change = Change::Renamed,
					_ => {}
				}
			}
			diff.lines.push((kind, text));
		}
		diff
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn diffs_split_into_files_with_counts_and_kinds() {
		let diff = Diff::parse(
			"diff --git a/home.nix b/home.nix\n\
			 index 1..2 100644\n\
			 --- a/home.nix\n\
			 +++ b/home.nix\n\
			 @@ -1,2 +1,2 @@\n\
			 -  old\n\
			 +  new\n\
			 +\tadded with a much longer line\n\
			 diff --git a/nixbox/packages.nix b/nixbox/packages.nix\n\
			 new file mode 100644\n\
			 --- /dev/null\n\
			 +++ b/nixbox/packages.nix\n\
			 @@ -0,0 +1 @@\n\
			 +[ ]\n",
		);
		assert_eq!(diff.files.len(), 2);
		let home = &diff.files[0];
		assert_eq!(home.path, "home.nix");
		assert_eq!(home.change, Change::Modified);
		assert_eq!((home.added, home.removed), (2, 1));
		assert_eq!(home.lines, 0..8);
		assert_eq!(home.widest, 7);
		assert_eq!(diff.lines[7].1, "+    added with a much longer line");
		let kinds: Vec<Kind> = diff.lines.iter().map(|line| line.0).collect();
		assert_eq!(
			kinds[..8],
			[
				Kind::File,
				Kind::Header,
				Kind::Header,
				Kind::Header,
				Kind::Hunk,
				Kind::Removed,
				Kind::Added,
				Kind::Added,
			]
		);
		let packages = &diff.files[1];
		assert_eq!(packages.path, "nixbox/packages.nix");
		assert_eq!(packages.change, Change::Added);
		assert_eq!((packages.added, packages.removed), (1, 0));
		assert_eq!(packages.lines, 8..14);
		assert!(Diff::parse("").files.is_empty());
	}
}
