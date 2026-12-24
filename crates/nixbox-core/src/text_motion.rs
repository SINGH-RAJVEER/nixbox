//! Character-indexed Vim word motions shared by the terminal and desktop inputs.

/// Character class for vim small-word (`w`/`b`/`e`) motions: runs of word
/// characters (`a-z`, `0-9`, `_`) and runs of punctuation each count as one
/// word, mirroring nvim's default `iskeyword` behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordClass {
	Blank,
	Word,
	Punct,
}

fn big_class(ch: char) -> WordClass {
	if ch.is_whitespace() {
		WordClass::Blank
	} else {
		WordClass::Word
	}
}

fn small_class(ch: char) -> WordClass {
	if ch.is_whitespace() {
		WordClass::Blank
	} else if ch.is_alphanumeric() || ch == '_' {
		WordClass::Word
	} else {
		WordClass::Punct
	}
}

fn next_start(chars: &[char], cursor: usize, class: fn(char) -> WordClass) -> usize {
	let last = chars.len().saturating_sub(1);
	let Some(&ch) = chars.get(cursor) else {
		return last;
	};
	let current = class(ch);
	chars
		.iter()
		.enumerate()
		.skip(cursor)
		.skip_while(|&(_, &ch)| class(ch) == current)
		.find(|(_, ch)| !ch.is_whitespace())
		.map_or(last, |(index, _)| index)
}

fn prev_start(chars: &[char], cursor: usize, class: fn(char) -> WordClass) -> usize {
	let cursor = cursor.min(chars.len().saturating_sub(1));
	let mut before = chars.iter().enumerate().take(cursor).rev();
	let Some((index, &ch)) = before.find(|(_, ch)| !ch.is_whitespace()) else {
		return 0;
	};
	let current = class(ch);
	before
		.take_while(|&(_, &ch)| class(ch) == current)
		.last()
		.map_or(index, |(i, _)| i)
}

fn end(chars: &[char], cursor: usize, class: fn(char) -> WordClass) -> usize {
	let mut after = chars.iter().enumerate().skip(cursor.saturating_add(1));
	let Some((index, &ch)) = after.find(|(_, ch)| !ch.is_whitespace()) else {
		return chars.len().saturating_sub(1);
	};
	let current = class(ch);
	after
		.take_while(|&(_, &ch)| class(ch) == current)
		.last()
		.map_or(index, |(i, _)| i)
}

/// Start of the next small word (`w`). Falls back to the last character when
/// no further word exists, matching nvim on a single line.
pub fn next_word_start(chars: &[char], cursor: usize) -> usize {
	next_start(chars, cursor, small_class)
}

/// Start of the next blank-delimited WORD (`W`).
pub fn next_big_word_start(chars: &[char], cursor: usize) -> usize {
	next_start(chars, cursor, big_class)
}

/// Start of the current or previous small word (`b`).
pub fn prev_word_start(chars: &[char], cursor: usize) -> usize {
	prev_start(chars, cursor, small_class)
}

/// Start of the current or previous blank-delimited WORD (`B`).
pub fn prev_big_word_start(chars: &[char], cursor: usize) -> usize {
	prev_start(chars, cursor, big_class)
}

/// End of the current or next small word (`e`).
pub fn word_end(chars: &[char], cursor: usize) -> usize {
	end(chars, cursor, small_class)
}

/// End of the current or next blank-delimited WORD (`E`).
pub fn big_word_end(chars: &[char], cursor: usize) -> usize {
	end(chars, cursor, big_class)
}
