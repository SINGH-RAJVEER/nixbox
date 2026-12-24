//! What the user can do about a failed rebuild: change the setting that
//! refused a package, swap a removed package for its replacement, leave a
//! package out, pin it to the last nixpkgs that built it, give it priority
//! in a file collision, retry, free space, or undo the changes that failed.
//!
//! [`nixbox_nix::failure`] reads why the rebuild failed; this module maps
//! that onto the user's configuration and [`crate::Session`] carries the
//! chosen remedy out.

use nixbox_config::Target;
use nixbox_nix::SettingValue;
use nixbox_nix::failure::{FailureKind, RebuildFailure, pname, replacement};
use nixbox_nix::preflight::LockedNixpkgs;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::options::OptionChange;

/// The extension Home Manager moves a file in its way to.
pub const BACKUP_EXTENSION: &str = "nixbox-backup";

/// A failed rebuild, the target it rebuilt, and why it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRebuild {
	pub scope: Target,
	pub failure: RebuildFailure,
	/// Packages the failed batch added, which bisection searches.
	#[serde(default)]
	pub batch: Vec<String>,
	/// What the failed run did. Saved failures without one were configuration
	/// rebuilds.
	#[serde(default)]
	pub activation: crate::Activation,
}

/// A package left out of its manifest so the rest of a rebuild could go
/// through. A successful rebuild of `scope` writes it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldBack {
	pub scope: Target,
	pub package: String,
}

/// A search for the package of a failed batch that breaks the rebuild.
/// Each step leaves `testing` out of the manifest and only checks the
/// configuration, so nothing half-applied is ever switched to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bisect {
	pub scope: Target,
	/// Packages one of which breaks the rebuild.
	pub suspects: Vec<String>,
	/// Packages left out of the step that is running.
	pub testing: Vec<String>,
	/// Build each step; otherwise only evaluate it, which is enough for an
	/// evaluation error and much faster.
	pub build: bool,
	/// One suspect is left; this step checks that leaving only it out
	/// fixes the rebuild, so a failure from elsewhere is not pinned on it.
	pub confirming: bool,
}

impl Bisect {
	/// Writes the packages the running step left out back into the manifest.
	pub fn put_back(&self, engine: &mut Engine) -> anyhow::Result<()> {
		for package in &self.testing {
			engine.manifest_for_mut(self.scope).add(package);
		}
		engine.write_manifest(self.scope).map(|_| ())
	}
}

/// Writes held-back packages back into their manifests without rebuilding.
pub fn put_back_held(engine: &mut Engine, held_back: &[HeldBack]) -> anyhow::Result<()> {
	for scope in [Target::HomeManager, Target::NixosSystem] {
		let mut any = false;
		for held in held_back.iter().filter(|held| held.scope == scope) {
			engine.manifest_for_mut(scope).add(&held.package);
			any = true;
		}
		if any {
			engine.write_manifest(scope)?;
		}
	}
	Ok(())
}

/// A package that failed, and on which nixpkgs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureRecord {
	pub package: String,
	pub scope: Target,
	pub summary: String,
	pub rev: Option<String>,
}

/// What the session knows beyond the failure itself.
#[derive(Debug, Clone, Default)]
pub struct RemedyContext {
	/// The files the failed batch changed can be put back.
	pub can_undo: bool,
	/// The nixpkgs of the last successful rebuild, when it differs from the
	/// one that failed.
	pub last_good: Option<LockedNixpkgs>,
	/// A network failure already got its automatic retry.
	pub retried: bool,
}

/// One way out of a failed rebuild.
#[derive(Debug, Clone, PartialEq)]
pub enum Remedy {
	/// Set options in nixbox's settings module and rebuild.
	Allow {
		scope: Target,
		changes: Vec<OptionChange>,
	},
	/// Rebuild without `package`, then put it back in the manifest.
	HoldBack { scope: Target, package: String },
	/// Swap a removed package for the one its removal message names.
	Replace {
		scope: Target,
		from: String,
		to: String,
	},
	/// Take `package` from the last nixpkgs that built it until the current
	/// one does.
	Pin {
		scope: Target,
		package: String,
		locked: LockedNixpkgs,
	},
	/// Let `package` win the file collision.
	Prioritize { scope: Target, package: String },
	/// Rebuild again, building locally whatever a cache cannot serve.
	Retry { scope: Target, fallback: bool },
	/// Move files in Home Manager's way aside and rebuild.
	Backup { scope: Target },
	/// Delete old generations and unreferenced store paths, then rebuild.
	CollectGarbage { scope: Target },
	/// Put back the files the failed batch changed.
	Undo { scope: Target },
	/// Find which package of the failed batch breaks it, by checking
	/// halves of the batch without switching.
	Bisect {
		scope: Target,
		packages: Vec<String>,
	},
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
			Self::Replace { from, to, .. } => format!("Replace {from} with {to}"),
			Self::Pin {
				package, locked, ..
			} => format!(
				"Pin {package} to nixpkgs {}",
				locked.rev.get(..7).unwrap_or(&locked.rev)
			),
			Self::Prioritize { package, .. } => format!("Let {package} win the collision"),
			Self::Retry { fallback: true, .. } => "Retry, building locally if a cache fails".into(),
			Self::Retry { .. } => "Retry".into(),
			Self::Backup { .. } => {
				format!("Move the files aside (.{BACKUP_EXTENSION}) and rebuild")
			}
			Self::CollectGarbage { .. } => "Collect garbage and retry".into(),
			Self::Undo { .. } => "Undo the changes that failed".into(),
			Self::Bisect { packages, .. } => {
				format!("Find which of {} packages breaks it", packages.len())
			}
		}
	}
}

/// What the user can do about `failed`, best first. Empty when the failure
/// needs a hand edit, such as a syntax error.
///
/// Remedies that edit a package (hold back, replace, pin, prioritize) are
/// offered only for packages in nixbox's manifest for the failed target:
/// packages declared by hand in the user's own files are left alone.
#[must_use]
pub fn remedies(engine: &Engine, failed: &FailedRebuild, context: &RemedyContext) -> Vec<Remedy> {
	let scope = failed.scope;
	let kind = &failed.failure.kind;
	let mut out = Vec::new();
	if let Some(changes) = allow_changes(engine, scope, kind) {
		out.push(Remedy::Allow { scope, changes });
	}
	let culprit = managed_culprit(engine, scope, kind);
	if let (FailureKind::Removed { message, .. }, Some(from)) = (kind, &culprit)
		&& let Some(to) = replacement(message)
	{
		out.push(Remedy::Replace {
			scope,
			from: from.clone(),
			to,
		});
	}
	if let (FailureKind::BuildFailed { .. } | FailureKind::HashMismatch { .. }, Some(package)) =
		(kind, &culprit)
		&& let Some(locked) = &context.last_good
	{
		out.push(Remedy::Pin {
			scope,
			package: package.clone(),
			locked: locked.clone(),
		});
	}
	if let Some(package) = culprit {
		out.push(Remedy::HoldBack { scope, package });
	}
	match kind {
		FailureKind::Collision { owners, .. } => {
			for owner in owners {
				if let Some(package) = managed_entry(engine, scope, pname(owner)) {
					out.push(Remedy::Prioritize { scope, package });
				}
			}
		}
		FailureKind::Network => out.push(Remedy::Retry {
			scope,
			fallback: true,
		}),
		FailureKind::DiskFull => {
			out.push(Remedy::CollectGarbage { scope });
			out.push(Remedy::Retry {
				scope,
				fallback: false,
			});
		}
		FailureKind::FileInTheWay { .. } => match scope {
			// Standalone Home Manager reads the extension from its
			// environment; as a NixOS module it is a NixOS option.
			Target::HomeManager => out.push(Remedy::Backup { scope }),
			Target::NixosSystem => out.push(Remedy::Allow {
				scope,
				changes: vec![OptionChange {
					path: ["home-manager", "backupFileExtension"]
						.map(String::from)
						.to_vec(),
					value: Some(SettingValue::Str(BACKUP_EXTENSION.into())),
				}],
			}),
		},
		_ => {}
	}
	let named = out
		.iter()
		.any(|remedy| matches!(remedy, Remedy::HoldBack { .. }));
	// An update writes no batch: undoing or searching an earlier one would
	// not touch what the update changed.
	let update = failed.activation == crate::Activation::Update;
	if !named && !update && failed.batch.len() > 1 && bisectable(kind) {
		out.push(Remedy::Bisect {
			scope,
			packages: failed.batch.clone(),
		});
	}
	if context.can_undo && !update {
		out.push(Remedy::Undo { scope });
	}
	out
}

/// Failures a package of the batch can cause, which bisection can find.
const fn bisectable(kind: &FailureKind) -> bool {
	!matches!(
		kind,
		FailureKind::SyntaxError { .. }
			| FailureKind::UnknownOption { .. }
			| FailureKind::Network
			| FailureKind::DiskFull
			| FailureKind::FileInTheWay { .. }
	)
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
	managed_entry(engine, scope, wanted)
}

/// The one manifest entry of `scope` named `wanted`, matching either the
/// whole attribute or its last segment.
pub(crate) fn managed_entry(engine: &Engine, scope: Target, wanted: &str) -> Option<String> {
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
			batch: Vec::new(),
			activation: crate::Activation::Configuration,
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
			&RemedyContext::default(),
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
			&RemedyContext::default(),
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
		assert!(remedies(&engine, &build("bar-1.0"), &RemedyContext::default()).is_empty());
		assert!(remedies(&engine, &build("foo-1.0"), &RemedyContext::default()).is_empty());
		assert_eq!(
			remedies(
				&engine,
				&failed(FailureKind::Removed {
					attr: "python27".into(),
					message: String::new(),
				}),
				&RemedyContext::default(),
			),
			[Remedy::HoldBack {
				scope: Target::NixosSystem,
				package: "python27".into()
			}]
		);
	}

	fn locked() -> LockedNixpkgs {
		LockedNixpkgs {
			owner: "NixOS".into(),
			repo: "nixpkgs".into(),
			rev: "ef34387ddd751e1ab8857adf4676492d32eb24ec".into(),
			nar_hash: "sha256-x=".into(),
		}
	}

	#[test]
	fn a_failed_build_can_be_pinned_held_back_or_undone() {
		let (_dir, engine) = engine(&["zed-editor"]);
		let context = RemedyContext {
			can_undo: true,
			last_good: Some(locked()),
			retried: false,
		};
		let labels: Vec<String> = remedies(
			&engine,
			&failed(FailureKind::BuildFailed {
				package: "zed-editor-0.200.1".into(),
			}),
			&context,
		)
		.iter()
		.map(Remedy::label)
		.collect();
		assert_eq!(
			labels,
			[
				"Pin zed-editor to nixpkgs ef34387",
				"Rebuild without zed-editor, then add it back",
				"Undo the changes that failed"
			]
		);
	}

	#[test]
	fn removed_packages_offer_their_replacement() {
		let (_dir, engine) = engine(&["adb-sync"]);
		let found = remedies(
			&engine,
			&failed(FailureKind::Removed {
				attr: "adb-sync".into(),
				message: "'adb-sync' has been removed. Use 'better-adb-sync' instead.".into(),
			}),
			&RemedyContext::default(),
		);
		assert_eq!(
			found[0],
			Remedy::Replace {
				scope: Target::NixosSystem,
				from: "adb-sync".into(),
				to: "better-adb-sync".into()
			}
		);
	}

	#[test]
	fn environment_failures_offer_their_own_fixes() {
		let (_dir, engine) = engine(&["fd"]);
		let kinds = |kind| -> Vec<String> {
			remedies(&engine, &failed(kind), &RemedyContext::default())
				.iter()
				.map(Remedy::label)
				.collect()
		};
		assert_eq!(
			kinds(FailureKind::Collision {
				path: "/nix/store/x-fd-10/bin/fd".into(),
				owners: vec!["fd-10.5.2".into(), "fdclone-1.0".into()],
			}),
			["Let fd win the collision"]
		);
		assert_eq!(
			kinds(FailureKind::Network),
			["Retry, building locally if a cache fails"]
		);
		assert_eq!(
			kinds(FailureKind::DiskFull),
			["Collect garbage and retry", "Retry"]
		);
		assert_eq!(
			kinds(FailureKind::FileInTheWay {
				path: "/home/me/.config/x".into()
			}),
			["home-manager.backupFileExtension = \"nixbox-backup\""]
		);
	}

	#[test]
	fn an_unnamed_failure_in_a_batch_can_be_bisected() {
		let (_dir, engine) = engine(&["a", "b", "c"]);
		let mut failure = failed(FailureKind::InfiniteRecursion);
		failure.batch = vec!["a".into(), "b".into(), "c".into()];
		assert_eq!(
			remedies(&engine, &failure, &RemedyContext::default()),
			[Remedy::Bisect {
				scope: Target::NixosSystem,
				packages: vec!["a".into(), "b".into(), "c".into()]
			}]
		);
	}
}
