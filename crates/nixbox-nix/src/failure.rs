//! Reads why a rebuild failed from the errors nix printed, so a front-end
//! can offer a fix instead of a wall of trace.
//!
//! Only the error text is read, never the trace above it: nix ends every
//! error with one `error: <reason>` paragraph, and that paragraph is stable
//! across nix versions in a way the trace is not.

use crate::nix_log::{store_name, strip_ansi};

/// Why a rebuild failed, as far as its error output tells.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FailureKind {
	/// nixpkgs refused a package with an unfree license.
	Unfree { package: String },
	/// nixpkgs refused a package marked insecure. `package` is the
	/// `name-version` that `permittedInsecurePackages` expects.
	Insecure { package: String },
	/// nixpkgs refused a package marked broken.
	Broken { package: String },
	/// nixpkgs refused a package that does not support this platform.
	UnsupportedSystem { package: String },
	/// An attribute nixpkgs dropped or renamed; it throws with a hint.
	Removed { attr: String, message: String },
	/// A name that is not in scope, usually a misspelt or vanished package.
	UndefinedVariable { name: String },
	/// An attribute that does not exist, such as `pkgs.notAPackage`.
	MissingAttribute { name: String },
	/// A module option that does not exist.
	UnknownOption { option: String },
	/// A Nix file does not parse.
	SyntaxError { message: String },
	/// Evaluation loops on itself.
	InfiniteRecursion,
	/// A derivation's builder exited with an error. `package` is its
	/// `name-version`.
	BuildFailed { package: String },
	/// A fixed-output derivation fetched something other than its hash.
	HashMismatch { package: String },
	/// Two packages put a file at the same path.
	Collision {
		path: String,
		/// The `name-version` of each package that provides it.
		#[serde(default)]
		owners: Vec<String>,
	},
	/// Home Manager would overwrite a file it does not manage.
	FileInTheWay { path: String },
	/// A download or substituter could not be reached.
	Network,
	/// The disk the store lives on is full.
	DiskFull,
	/// The output did not identify a specific failure.
	Other,
}

/// A classified failure plus the one line that says why.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RebuildFailure {
	#[serde(flatten)]
	pub kind: FailureKind,
	pub summary: String,
}

impl FailureKind {
	/// The package or attribute the failure names, when there is one.
	#[must_use]
	pub fn culprit(&self) -> Option<&str> {
		match self {
			Self::Unfree { package }
			| Self::Insecure { package }
			| Self::Broken { package }
			| Self::UnsupportedSystem { package }
			| Self::BuildFailed { package }
			| Self::HashMismatch { package } => Some(package),
			Self::Removed { attr, .. } => Some(attr),
			Self::UndefinedVariable { name } | Self::MissingAttribute { name } => Some(name),
			Self::UnknownOption { .. }
			| Self::SyntaxError { .. }
			| Self::InfiniteRecursion
			| Self::Collision { .. }
			| Self::FileInTheWay { .. }
			| Self::Network
			| Self::DiskFull
			| Self::Other => None,
		}
	}
}

/// Classifies the error messages of one failed rebuild, oldest first.
///
/// Each message is one whole error as nix printed it, trace included. Build
/// failures prefer the derivation whose own builder failed over the ones that
/// only failed because a dependency did. Returns `None` when nothing is
/// recognised.
#[must_use]
pub fn classify(messages: &[String]) -> Option<RebuildFailure> {
	let reasons: Vec<String> = messages.iter().map(|message| reason(message)).collect();
	reasons
		.iter()
		.find_map(|reason| classify_builder(reason))
		.or_else(|| reasons.iter().find_map(|reason| classify_one(reason)))
}

/// The last `error:` paragraph of a message, without escapes, indentation, or
/// the `error:` prefix. A message without one is returned whole.
///
/// Only a line that starts with `error:` opens a paragraph: the `> ` lines a
/// failed builder's log ends with often contain `error:` from a compiler,
/// and those belong to the paragraph above them.
fn reason(message: &str) -> String {
	let message = strip_ansi(message);
	let lines: Vec<&str> = message.lines().map(str::trim).collect();
	let start = lines
		.iter()
		.rposition(|line| line.starts_with("error:"))
		.unwrap_or(0);
	let mut paragraph = lines[start..].to_vec();
	if let Some(first) = paragraph.first_mut() {
		*first = first.strip_prefix("error:").unwrap_or(first).trim_start();
	}
	paragraph.join("\n").trim().to_string()
}

/// The first line of `reason`, for display.
fn first_line(reason: &str) -> String {
	reason.lines().next().unwrap_or_default().to_string()
}

/// The text between the first pair of `open` and `close` after `after`.
fn between<'a>(text: &'a str, after: &str, open: char, close: char) -> Option<&'a str> {
	let rest = &text[text.find(after)? + after.len()..];
	let start = rest.find(open)? + open.len_utf8();
	let end = rest[start..].find(close)?;
	Some(&rest[start..start + end])
}

fn classify_builder(reason: &str) -> Option<RebuildFailure> {
	// Nix 2.2x and later: "Cannot build '<drv>'.\nReason: builder failed ..."
	// Older: "builder for '<drv>' failed with exit code 1".
	let drv = if reason.starts_with("Cannot build") && reason.contains("builder failed") {
		between(reason, "Cannot build", '\'', '\'')?
	} else if reason.starts_with("builder for") {
		between(reason, "builder for", '\'', '\'')?
	} else {
		return None;
	};
	// buildEnv reports a collision from inside the environment's builder.
	if let Some((path, owners)) = collision_path(reason) {
		return Some(RebuildFailure {
			summary: format!("Two packages both provide {path}"),
			kind: FailureKind::Collision { path, owners },
		});
	}
	let package = store_name(drv).to_string();
	Some(RebuildFailure {
		summary: format!("{package} failed to build"),
		kind: FailureKind::BuildFailed { package },
	})
}

fn classify_one(reason: &str) -> Option<RebuildFailure> {
	let kind = if let Some(rest) = reason.strip_prefix("Refusing to evaluate package") {
		let package = between(rest, "", '\'', '\'')
			.or_else(|| between(rest, "", '‘', '’'))?
			.to_string();
		if rest.contains("unfree license") {
			FailureKind::Unfree { package }
		} else if rest.contains("marked as insecure") {
			FailureKind::Insecure { package }
		} else if rest.contains("- broken:") || rest.contains("is marked as broken") {
			FailureKind::Broken { package }
		} else if rest.contains("not available on the requested hostPlatform") {
			FailureKind::UnsupportedSystem { package }
		} else {
			return None;
		}
	} else if let Some(name) = reason
		.strip_prefix("undefined variable ")
		.and_then(|rest| between(rest, "", '\'', '\''))
	{
		FailureKind::UndefinedVariable { name: name.into() }
	} else if reason.starts_with("attribute ") && first_line(reason).ends_with(" missing") {
		FailureKind::MissingAttribute {
			name: between(reason, "attribute", '\'', '\'')?.into(),
		}
	} else if reason.starts_with("The option `") && reason.contains("does not exist") {
		FailureKind::UnknownOption {
			option: between(reason, "The option", '`', '\'')?.into(),
		}
	} else if reason.starts_with("syntax error") {
		FailureKind::SyntaxError {
			message: first_line(reason),
		}
	} else if reason.starts_with("infinite recursion encountered") {
		FailureKind::InfiniteRecursion
	} else if reason.starts_with("hash mismatch in fixed-output derivation") {
		let drv = between(reason, "derivation", '\'', '\'')?;
		FailureKind::HashMismatch {
			package: store_name(drv).to_string(),
		}
	} else if let Some((path, owners)) = collision_path(reason) {
		FailureKind::Collision { path, owners }
	} else if reason.starts_with("Existing file")
		&& (reason.contains("would be clobbered")
			// Before Home Manager moved to backups, this was the error;
			// now it is a warning that ends in what it will do instead.
			|| (reason.contains("is in the way") && !reason.contains(", will be")))
	{
		FailureKind::FileInTheWay {
			path: between(reason, "Existing file", '\'', '\'')?.into(),
		}
	} else if reason.contains("No space left on device") {
		FailureKind::DiskFull
	} else if reason.contains("unable to download")
		|| reason.contains("Could not resolve host")
		|| reason.contains("Couldn't resolve host")
	{
		FailureKind::Network
	} else if let Some((attr, message)) = removed(reason) {
		FailureKind::Removed { attr, message }
	} else {
		return None;
	};
	Some(RebuildFailure {
		summary: first_line(reason),
		kind,
	})
}

/// `pkgs.buildEnv error: two given paths contain a conflicting subpath:`
/// names the colliding files on the next lines; older nix says
/// `collision between '<a>' and '<b>'`.
///
/// Returns the first path and the `name-version` of every package named.
fn collision_path(reason: &str) -> Option<(String, Vec<String>)> {
	// Inside a builder's log tail every line starts with `> `.
	let lines: Vec<&str> = reason
		.lines()
		.map(|line| line.trim().trim_start_matches('>').trim_start())
		.collect();
	let paths: Vec<&str> = if let Some(at) = lines
		.iter()
		.position(|line| line.contains("conflicting subpath"))
	{
		lines
			.iter()
			.skip(at + 1)
			.take(2)
			.filter_map(|line| between(line, "", '`', '\''))
			.collect()
	} else if reason.starts_with("collision between") {
		let quoted = |open, close| {
			let first = between(reason, "collision between", open, close)?;
			let second = between(reason, " and ", open, close);
			Some(
				[Some(first), second]
					.into_iter()
					.flatten()
					.collect::<Vec<_>>(),
			)
		};
		quoted('`', '\'').or_else(|| quoted('\'', '\''))?
	} else {
		return None;
	};
	let first = (*paths.first()?).to_string();
	let owners = paths.iter().filter_map(|path| owner(path)).collect();
	Some((first, owners))
}

/// The package a store path belongs to: `foo-1.0` for
/// `/nix/store/<hash>-foo-1.0/bin/x`.
fn owner(path: &str) -> Option<String> {
	let top = path.strip_prefix("/nix/store/")?.split('/').next()?;
	Some(store_name(top).to_string())
}

/// The package a removal message suggests instead, from nixpkgs's
/// phrasings: `renamed to/replaced by 'x'`, `Use 'x' instead`, and
/// `Consider using 'x' instead`.
#[must_use]
pub fn replacement(message: &str) -> Option<String> {
	[
		"renamed to/replaced by",
		"renamed to",
		"Consider using",
		"Use",
	]
	.iter()
	.find_map(|lead| {
		let rest = &message[message.find(lead)? + lead.len()..];
		let rest = rest.trim_start();
		let close = match rest.chars().next()? {
			'\'' => '\'',
			'`' => '`',
			'"' => '"',
			_ => return None,
		};
		let inner = &rest[1..];
		let name = &inner[..inner.find(close)?];
		(!name.is_empty() && !name.contains(' ')).then(|| name.to_string())
	})
}

/// A nixpkgs alias throw: `<attr> has been removed ...` or
/// `<attr> has been renamed to ...`.
fn removed(reason: &str) -> Option<(String, String)> {
	let line = first_line(reason);
	let (attr, _) = line
		.split_once(" has been removed")
		.or_else(|| line.split_once(" has been renamed"))?;
	let attr = attr.trim_matches(['\'', '`', '"']);
	(!attr.is_empty() && !attr.contains(' ')).then(|| (attr.to_string(), line.clone()))
}

/// The package name of a `name-version` string: `discord` for
/// `discord-1.0.171`, `python3.12-requests` for `python3.12-requests-2.32.3`.
#[must_use]
pub fn pname(name_version: &str) -> &str {
	let mut end = name_version.len();
	for (at, _) in name_version.match_indices('-') {
		if name_version[at + 1..]
			.chars()
			.next()
			.is_some_and(|ch| ch.is_ascii_digit())
		{
			end = at;
			break;
		}
	}
	&name_version[..end]
}

#[cfg(test)]
#[path = "failure_tests.rs"]
mod tests;
