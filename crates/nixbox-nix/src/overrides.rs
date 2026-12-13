//! The generated module for packages that need more than `pkgs.<name>`:
//! packages given priority over another that provides the same file, and
//! packages pinned to an older nixpkgs while the current one fails to build
//! them.
//!
//! What the module holds is stored as JSON on its marker line, so reading it
//! back never parses Nix.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::preflight::LockedNixpkgs;

const HEADER: &str = "# Managed by nixbox. Do not edit by hand.";
const MARKER: &str = "# nixbox:overrides ";

/// Every override for one target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overrides {
	/// Packages that win file collisions (`lib.hiPrio`). They stay in the
	/// package manifest; this only adds the priority.
	#[serde(default)]
	pub priorities: BTreeSet<String>,
	/// Packages taken from an older nixpkgs, by attribute. They are left out
	/// of the package manifest while pinned.
	#[serde(default)]
	pub pins: BTreeMap<String, LockedNixpkgs>,
}

impl Overrides {
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.priorities.is_empty() && self.pins.is_empty()
	}
}

/// Renders the module. `home` picks `home.packages` over
/// `environment.systemPackages`.
#[must_use]
pub fn render(overrides: &Overrides, home: bool) -> String {
	let option = if home {
		"home.packages"
	} else {
		"environment.systemPackages"
	};
	let json = serde_json::to_string(overrides).unwrap_or_else(|_| "{}".into());
	let mut sources: Vec<&LockedNixpkgs> = Vec::new();
	for locked in overrides.pins.values() {
		if !sources.contains(&locked) {
			sources.push(locked);
		}
	}
	let mut bindings = String::new();
	for (index, locked) in sources.iter().enumerate() {
		bindings.push_str(&format!("\tpinned{index} = {};\n", locked.import_expr()));
	}
	let mut entries = String::new();
	for attr in &overrides.priorities {
		entries.push_str(&format!("\t\t(lib.hiPrio pkgs.{attr})\n"));
	}
	for (attr, locked) in &overrides.pins {
		let index = sources
			.iter()
			.position(|source| *source == locked)
			.unwrap_or_default();
		entries.push_str(&format!("\t\tpinned{index}.{attr}\n"));
	}
	let body = if bindings.is_empty() {
		format!("{{\n\t{option} = [\n{entries}\t];\n}}\n")
	} else {
		format!("let\n{bindings}in\n{{\n\t{option} = [\n{entries}\t];\n}}\n")
	};
	format!("{HEADER}\n{MARKER}{json}\n{{ lib, pkgs, ... }}:\n{body}")
}

/// Reads what a rendered module holds.
#[must_use]
pub fn parse(raw: &str) -> Overrides {
	raw.lines()
		.find_map(|line| line.strip_prefix(MARKER))
		.and_then(|json| serde_json::from_str(json).ok())
		.unwrap_or_default()
}

pub struct OverridesFile {
	path: PathBuf,
}

impl OverridesFile {
	pub fn new(path: impl Into<PathBuf>) -> Self {
		Self { path: path.into() }
	}

	pub fn path(&self) -> &Path {
		&self.path
	}

	pub fn load(&self) -> Result<Overrides> {
		if !self.path.exists() {
			return Ok(Overrides::default());
		}
		let raw = fs::read_to_string(&self.path)
			.with_context(|| format!("reading {}", self.path.display()))?;
		Ok(parse(&raw))
	}

	pub fn write(
		&self,
		overrides: &Overrides,
		home: bool,
		style: &nixbox_config::NixFormat,
	) -> Result<()> {
		crate::dendritic::write(&self.path, render(overrides, home), style)
			.with_context(|| format!("writing {}", self.path.display()))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn priorities_and_pins_render_and_read_back() {
		let locked = LockedNixpkgs {
			owner: "NixOS".into(),
			repo: "nixpkgs".into(),
			rev: "ef34".into(),
			nar_hash: "sha256-x=".into(),
		};
		let overrides = Overrides {
			priorities: ["fd".to_string()].into(),
			pins: [
				("zed-editor".to_string(), locked.clone()),
				("python3Packages.foo".to_string(), locked),
			]
			.into(),
		};
		let rendered = render(&overrides, false);
		assert_eq!(parse(&rendered), overrides);
		assert!(rendered.contains("\t\t(lib.hiPrio pkgs.fd)\n"));
		assert!(rendered.contains("\t\tpinned0.zed-editor\n"));
		assert!(rendered.contains("\t\tpinned0.python3Packages.foo\n"));
		assert_eq!(rendered.matches("fetchTree").count(), 1);
		assert!(rendered.contains("environment.systemPackages = ["));
		assert!(render(&Overrides::default(), true).contains("home.packages = [\n\t];"));
	}
}
