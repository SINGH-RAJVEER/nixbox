//! What the user can do about a failed rebuild: change the nixpkgs setting
//! that refused a package, or hold a nixbox-managed package back for one
//! rebuild and put it back once that rebuild succeeds.
//!
//! [`nixbox_nix::failure`] reads why the rebuild failed; this module maps
//! that onto the user's configuration and [`crate::Session`] carries the
//! chosen remedy out.

use nixbox_config::Target;
use nixbox_nix::SettingValue;
use nixbox_nix::failure::{FailureKind, RebuildFailure, pname};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::options::OptionChange;

/// A failed rebuild, the target it rebuilt, and why it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRebuild {
	pub scope: Target,
	pub failure: RebuildFailure,
}

/// A package left out of its manifest so the rest of a rebuild could go
/// through. A successful rebuild of `scope` writes it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldBack {
	pub scope: Target,
	pub package: String,
}

/// One way out of a failed rebuild.
#[derive(Debug, Clone, PartialEq)]
pub enum Remedy {
	/// Set nixpkgs options in nixbox's settings module and rebuild.
	Allow {
		scope: Target,
		changes: Vec<OptionChange>,
	},
	/// Rebuild without `package`, then put it back in the manifest.
	HoldBack { scope: Target, package: String },
}

impl Remedy {
	/// A short label for a button or a menu entry.
	#[must_use]
	pub fn label(&self) -> String {
		match self {
			Self::Allow { changes, .. } => changes
				.iter()
				.map(OptionChange::label)
				.collect::<Vec<_>>()
				.join(", "),
			Self::HoldBack { package, .. } => {
				format!("Rebuild without {package}, then add it back")
			}
		}
	}
}

/// What the user can do about `failed`, best first. Empty when the failure
/// needs a hand edit, such as a syntax error.
///
/// Holding back is offered only when the failure names exactly one package
/// in nixbox's manifest for the failed target: packages declared by hand
/// in the user's own files are left alone.
#[must_use]
pub fn remedies(engine: &Engine, failed: &FailedRebuild) -> Vec<Remedy> {
	let scope = failed.scope;
	let mut out = Vec::new();
	if let Some(changes) = allow_changes(engine, scope, &failed.failure.kind) {
		out.push(Remedy::Allow { scope, changes });
	}
	if let Some(package) = managed_culprit(engine, scope, &failed.failure.kind) {
		out.push(Remedy::HoldBack { scope, package });
	}
	out
}

/// The nixpkgs settings that let the refused package evaluate.
pub(crate) fn allow_changes(
	engine: &Engine,
	scope: Target,
	kind: &FailureKind,
) -> Option<Vec<OptionChange>> {
	let flag = |name: &str| OptionChange {
		path: config_path(name),
		value: Some(SettingValue::Bool(true)),
	};
	let change = match kind {
		FailureKind::Unfree { .. } => flag("allowUnfree"),
		FailureKind::Broken { .. } => flag("allowBroken"),
		FailureKind::UnsupportedSystem { .. } => flag("allowUnsupportedSystem"),
		FailureKind::Insecure { package } => {
			let path = config_path("permittedInsecurePackages");
			// Append, so packages permitted earlier stay permitted.
			let mut permitted = match engine.settings_for(scope).values.get(&path) {
				Some(SettingValue::StrList(items)) => items.clone(),
				_ => Vec::new(),
			};
			if !permitted.contains(package) {
				permitted.push(package.clone());
			}
			OptionChange {
				path,
				value: Some(SettingValue::StrList(permitted)),
			}
		}
		_ => return None,
	};
	Some(vec![change])
}

fn config_path(name: &str) -> Vec<String> {
	["nixpkgs", "config", name]
		.into_iter()
		.map(str::to_string)
		.collect()
}

/// The one manifest entry of `scope` the failure points at.
fn managed_culprit(engine: &Engine, scope: Target, kind: &FailureKind) -> Option<String> {
	let culprit = kind.culprit()?;
	// Refusals and build failures name `name-version`; evaluation errors
	// name the attribute itself.
	let wanted = match kind {
		FailureKind::Removed { .. }
		| FailureKind::UndefinedVariable { .. }
		| FailureKind::MissingAttribute { .. } => culprit,
		_ => pname(culprit),
	};
	let mut matches = engine
		.manifest_for(scope)
		.packages
		.iter()
		.filter(|entry| *entry == wanted || entry.rsplit('.').next() == Some(wanted));
	let found = matches.next()?;
	matches.next().is_none().then(|| found.clone())
}

#[cfg(test)]
mod tests {
	use super::*;
	use nixbox_nix::Manifest;

	fn engine(packages: &[&str]) -> (crate::tests::TempConfigDir, Engine) {
		let dir = crate::tests::temp_dir("failure-remedies");
		let mut manifest = Manifest::default();
		for package in packages {
			manifest.add(package);
		}
		let engine = Engine::from_parts(dir.config(), Manifest::default(), manifest, Vec::new());
		(dir, engine)
	}

	fn failed(kind: FailureKind) -> FailedRebuild {
		FailedRebuild {
			scope: Target::NixosSystem,
			failure: RebuildFailure {
				kind,
				summary: String::new(),
			},
		}
	}

	#[test]
	fn an_unfree_managed_package_can_be_allowed_or_held_back() {
		let (_dir, engine) = engine(&["discord", "ripgrep"]);
		let found = remedies(
			&engine,
			&failed(FailureKind::Unfree {
				package: "discord-1.0.171".into(),
			}),
		);
		assert_eq!(found.len(), 2);
		assert_eq!(found[0].label(), "nixpkgs.config.allowUnfree = true");
		assert_eq!(
			found[1],
			Remedy::HoldBack {
				scope: Target::NixosSystem,
				package: "discord".into()
			}
		);
	}

	#[test]
	fn insecure_packages_are_permitted_by_name_and_version() {
		let (_dir, engine) = engine(&[]);
		let found = remedies(
			&engine,
			&failed(FailureKind::Insecure {
				package: "olm-3.2.16".into(),
			}),
		);
		assert_eq!(
			found,
			[Remedy::Allow {
				scope: Target::NixosSystem,
				changes: vec![OptionChange {
					path: config_path("permittedInsecurePackages"),
					value: Some(SettingValue::StrList(vec!["olm-3.2.16".into()])),
				}],
			}]
		);
	}

	#[test]
	fn hand_declared_and_ambiguous_packages_are_not_held_back() {
		let (_dir, engine) = engine(&["python3Packages.foo", "nodePackages.foo", "python27"]);
		let build = |package: &str| {
			failed(FailureKind::BuildFailed {
				package: package.into(),
			})
		};
		assert!(remedies(&engine, &build("bar-1.0")).is_empty());
		assert!(remedies(&engine, &build("foo-1.0")).is_empty());
		assert_eq!(
			remedies(
				&engine,
				&failed(FailureKind::Removed {
					attr: "python27".into(),
					message: String::new(),
				})
			),
			[Remedy::HoldBack {
				scope: Target::NixosSystem,
				package: "python27".into()
			}]
		);
	}
}
