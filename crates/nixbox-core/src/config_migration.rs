//! Adopting old NixBox modules into an existing configuration.
//!
//! [`plan`] maps the main module and decides where each definition goes;
//! [`verify`] evaluates the configuration before and after on scratch copies;
//! [`apply`] writes the planned files in one step that rolls back on failure.
//! None of them rebuilds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use nixbox_config::{Config, Target};
use nixbox_nix::config_migration::{
	Build, BuiltPackage, BuiltValue, MigrationQuery, Module, PlannedEntry, Unnested, entries,
	fetch_build, fetch_schema, plan_nesting,
};
use nixbox_nix::dendritic::FileChange;
use nixbox_nix::settings::option_path_display;

pub use nixbox_nix::config_migration::{Destination, Plan};
use serde::Serialize;

use crate::options::evaluated_target;
use crate::state::PersistedState;

/// The first evaluation of a configuration can be slow; later ones hit
/// Nix's caches.
const EVALUATION_TIMEOUT: Duration = Duration::from_secs(600);

/// Why every entry point refuses while the setting is off.
const DISABLED: &str = "configuration migration is turned off; turn it on in Settings or with `nixbox-cli config set config-migration true`";

/// Directory names never copied into a verification tree.
const SKIPPED: [&str; 6] = [
	".git",
	".jj",
	".direnv",
	".devenv",
	"node_modules",
	"target",
];

fn legacy_pending(config: &Config, target: Target) -> bool {
	[
		config.legacy_managed_file_for(target),
		config.legacy_settings_file_for(target),
		config.legacy_flake_manifest_for(target),
		config.profile_module_for(target),
	]
	.iter()
	.any(|path| path.symlink_metadata().is_ok())
		|| target == Target::HomeManager
			&& config.home_integration_file().symlink_metadata().is_ok()
}

/// Whether either target still has generated files from an older release.
pub(crate) fn pending(config: &Config) -> bool {
	[Target::HomeManager, Target::NixosSystem]
		.into_iter()
		.any(|target| legacy_pending(config, target))
}

pub(crate) fn ensure_adopted(config: &Config, target: Target) -> Result<()> {
	ensure!(
		!legacy_pending(config, target),
		"finish configuration migration for {} before editing it",
		target.label()
	);
	Ok(())
}

fn check_imports(config: &Config) -> Result<()> {
	let root = std::path::absolute(config.config_root())?;
	nixbox_nix::manifest::check_legacy_imports(
		&root,
		&config.main_file_for(Target::HomeManager),
		&config.main_file_for(Target::NixosSystem),
	)
}

fn stage(
	config: &Config,
	targets: &[Target],
	source: &Path,
) -> Result<(tempfile::TempDir, Vec<FileChange>)> {
	let root = std::path::absolute(config.config_root())?;
	let mut changes = Vec::new();
	let staged = tempfile::Builder::new().prefix("nixbox-adopt-").tempdir()?;
	let copy = staged.path();
	copy_tree(source, copy)?;
	let staged_main = |scope| -> Result<PathBuf> {
		let source = std::path::absolute(config.main_file_for(scope))?;
		match within_root(&source, &root) {
			Ok(relative) => {
				let path = copy.join(relative);
				for ancestor in path.ancestors().take_while(|p| *p != copy) {
					ensure!(
						!ancestor.is_symlink(),
						"migration cannot edit symlink {}",
						source.display()
					);
				}
				Ok(path)
			}
			Err(error) if source.exists() => Err(error),
			Err(_) => Ok(copy.join(match scope {
				Target::HomeManager => "home.nix",
				Target::NixosSystem => "configuration.nix",
			})),
		}
	};
	let before = nix_sources(copy)?;
	for &target in targets {
		crate::legacy::fold_scope(
			copy,
			&staged_main(Target::HomeManager)?,
			&staged_main(Target::NixosSystem)?,
			target,
		)?;
	}
	let mut after = nix_sources(copy)?;
	for (path, original) in before {
		if let Some(updated) = after.remove(&path) {
			if updated != original {
				changes.push(FileChange {
					path: root.join(path),
					before: Some(original),
					after: Some(updated),
				});
			}
		} else {
			changes.push(FileChange {
				path: root.join(path),
				before: Some(original),
				after: None,
			});
		}
	}
	ensure!(
		after.is_empty(),
		"the migration attempted to create additional Nix files"
	);
	changes.sort_by_key(|change| change.after.is_none());
	Ok((staged, changes))
}

/// Verify the final tree for both targets before committing either one.
async fn upgrade(config: &Config, targets: &[Target]) -> Result<()> {
	let _journal = crate::vcs::AppliedJournal::acquire(config)?;
	check_imports(config)?;
	let root = std::path::absolute(config.config_root())?;
	let original = tempfile::Builder::new()
		.prefix("nixbox-original-")
		.tempdir()?;
	copy_tree(&root, original.path())?;
	let (staged, changes) = stage(config, targets, original.path())?;
	for &target in targets {
		let main = std::path::absolute(config.main_file_for(target))?;
		let preview = staged.path().join(within_root(&main, &root)?);
		let module = Module::read(&preview, target == Target::HomeManager)?;
		let result = compare(
			config,
			target,
			original.path(),
			staged.path(),
			&module.paths(),
		)
		.await?;
		if let Some(reason) = result.refusal() {
			bail!("cannot migrate {}: {reason}", target.label());
		}
	}
	check_imports(config)?;
	FileChange::apply_all(&changes)
}

pub(crate) fn upgrade_on_startup(config: &Config) -> Result<()> {
	let targets: Vec<_> = [Target::HomeManager, Target::NixosSystem]
		.into_iter()
		.filter(|&target| legacy_pending(config, target))
		.collect();
	if targets.is_empty() {
		return Ok(());
	}
	crate::configurations::ensure_detection_mode(config)?;
	// Engine construction is synchronous, including inside a current-thread Tokio runtime.
	// Only legacy installations need a separate runtime for the Nix subprocesses.
	std::thread::scope(|scope| {
		scope
			.spawn(|| {
				tokio::runtime::Builder::new_current_thread()
					.enable_all()
					.build()?
					.block_on(upgrade(config, &targets))
			})
			.join()
			.map_err(|_| anyhow::anyhow!("migration worker stopped unexpectedly"))?
	})
	.context("automatic configuration migration failed; fix the configuration and retry")
}

/// Maps the edited configuration and prepares any legacy-file adoption on a copy.
pub async fn plan(config: &Config, target: Target, evaluate: bool) -> Result<Plan> {
	ensure!(config.config_migration, DISABLED);
	ensure!(
		config.native_modules_dir.is_none(),
		"the configuration uses a dendritic layout; use the dendritic migration command"
	);
	let root = std::path::absolute(config.config_root())?;
	let main_file = std::path::absolute(config.main_file_for(target))?;
	let relative = within_root(&main_file, &root)?;
	let home = target == Target::HomeManager;
	let (scratch, mut changes) = if legacy_pending(config, target) {
		check_imports(config)?;
		let (staged, changes) = stage(config, &[target], &root)?;
		(Some(staged), changes)
	} else {
		(None, Vec::new())
	};
	let preview_root = scratch
		.as_ref()
		.map_or(root.as_path(), tempfile::TempDir::path);
	let preview_main = preview_root.join(relative);
	let unnested = nest_modules(preview_root, &preview_main, &root, &mut changes)?;
	let module = Module::read(&preview_main, home)?;
	let packages = nixbox_nix::ManagedFile::new(&preview_main)
		.scoped(home)
		.load()?;
	let settings = nixbox_nix::SettingsFile::new(&preview_main).load()?;
	let schema = if evaluate {
		let query = query(config, target, preview_root.to_path_buf()).await?;
		Some(fetch_schema(&query, relative, module.paths(), EVALUATION_TIMEOUT).await?)
	} else {
		None
	};
	Ok(Plan {
		main_file,
		entries: entries(
			&module,
			schema.as_ref(),
			&packages.packages,
			&settings.values,
		),
		changes,
		unnested,
	})
}

/// Adds the nesting of every module the preview's main file imports to
/// `changes`, with paths moved from the preview tree back to `root`.
fn nest_modules(
	preview_root: &Path,
	preview_main: &Path,
	root: &Path,
	changes: &mut Vec<FileChange>,
) -> Result<Vec<Unnested>> {
	let (nested, mut unnested) = plan_nesting(preview_root, preview_main)?;
	let base = preview_root.canonicalize()?;
	let into_root = |path: &Path| -> Result<PathBuf> { Ok(root.join(within_root(path, &base)?)) };
	for change in nested {
		let path = into_root(&change.path)?;
		match changes.iter_mut().find(|existing| existing.path == path) {
			Some(existing) => existing.after = change.after,
			None => changes.push(FileChange { path, ..change }),
		}
	}
	for module in &mut unnested {
		module.path = into_root(&module.path)?;
	}
	changes.sort_by_key(|change| change.after.is_none());
	Ok(unnested)
}

fn within_root<'a>(path: &'a Path, root: &Path) -> Result<&'a Path> {
	let relative = path
		.strip_prefix(root)
		.with_context(|| format!("{} is outside the configuration root", path.display()))?;
	ensure!(
		relative
			.components()
			.all(|part| matches!(part, std::path::Component::Normal(_))),
		"invalid migration path {}",
		path.display()
	);
	Ok(relative)
}

fn nix_sources(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
	fn collect(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, String>) -> Result<()> {
		for entry in fs::read_dir(dir)? {
			let entry = entry?;
			let kind = entry.file_type()?;
			let path = entry.path();
			if kind.is_dir() {
				collect(root, &path, files)?;
			} else if kind.is_file() && path.extension().is_some_and(|extension| extension == "nix")
			{
				files.insert(
					within_root(&path, root)?.to_path_buf(),
					fs::read_to_string(&path)?,
				);
			}
		}
		Ok(())
	}
	let mut files = BTreeMap::new();
	collect(root, root, &mut files)?;
	Ok(files)
}

async fn query(config: &Config, target: Target, root: PathBuf) -> Result<MigrationQuery> {
	let (source, host, user) = evaluated_target(config, target).await?;
	Ok(MigrationQuery {
		root,
		source,
		host,
		user,
	})
}

/// How the migrated configuration compares with the current one.
#[derive(Debug, Clone, Serialize)]
pub struct Verification {
	pub before: Build,
	pub after: Build,
	/// Why option values were not compared, when converting one failed.
	/// The derivation and package comparisons still apply.
	pub values_skipped: Option<String>,
}

impl Verification {
	/// Both trees build the same derivation.
	#[must_use]
	pub fn identical(&self) -> bool {
		self.before.drv == self.after.drv
	}

	/// Packages installed before and not after, compared by store path.
	#[must_use]
	pub fn missing(&self) -> Vec<String> {
		difference(&self.before.packages, &self.after.packages)
	}

	/// Packages installed after and not before, compared by store path.
	#[must_use]
	pub fn added(&self) -> Vec<String> {
		difference(&self.after.packages, &self.before.packages)
	}

	/// Paths whose evaluated value differs between the two trees.
	#[must_use]
	pub fn changed(&self) -> Vec<String> {
		self.compared()
			.filter(|(before, after)| {
				before.value.comparable() && after.value.comparable() && before.value != after.value
			})
			.map(|(before, _)| option_path_display(&before.path))
			.collect()
	}

	/// Paths that hold functions or failed to evaluate, so their values could
	/// not be compared.
	#[must_use]
	pub fn unverifiable(&self) -> Vec<String> {
		self.compared()
			.filter(|(before, after)| !before.value.comparable() || !after.value.comparable())
			.map(|(before, _)| option_path_display(&before.path))
			.collect()
	}

	fn compared(&self) -> impl Iterator<Item = (&BuiltValue, &BuiltValue)> {
		self.before.values.iter().filter_map(|before| {
			self.after
				.values
				.iter()
				.find(|after| after.path == before.path)
				.map(|after| (before, after))
		})
	}
}

/// Names of the packages in `left` whose store path `right` lacks.
fn difference(left: &[BuiltPackage], right: &[BuiltPackage]) -> Vec<String> {
	let keys: BTreeSet<String> = right.iter().map(BuiltPackage::key).collect();
	let mut out: Vec<String> = left
		.iter()
		.filter(|package| !keys.contains(&package.key()))
		.map(|package| package.name.clone())
		.collect();
	out.sort();
	out.dedup();
	out
}

/// Evaluates the configuration as it is and as `plan` would leave it, each in
/// a scratch copy of the configuration root, so untracked files and the
/// working tree's state are the same on both sides.
pub async fn verify(config: &Config, target: Target, plan: &Plan) -> Result<Verification> {
	let root = config.config_root().canonicalize()?;
	let scratch = tempfile::Builder::new()
		.prefix("nixbox-migrate-")
		.tempdir()?;
	let before = scratch.path().join("before");
	let after = scratch.path().join("after");
	copy_tree(&root, &before)?;
	copy_tree(&before, &after)?;
	let changes = plan
		.changes
		.iter()
		.map(|change| {
			let requested_path = std::path::absolute(&change.path)?;
			let requested_root = std::path::absolute(config.config_root())?;
			let relative = requested_path
				.strip_prefix(&requested_root)
				.with_context(|| {
					format!(
						"{} is outside the configuration root",
						change.path.display()
					)
				})?;
			ensure!(
				relative
					.components()
					.all(|part| matches!(part, std::path::Component::Normal(_))),
				"invalid migration path {}",
				change.path.display()
			);
			Ok(FileChange {
				path: after.join(relative),
				before: change.before.clone(),
				after: change.after.clone(),
			})
		})
		.collect::<Result<Vec<_>>>()?;
	FileChange::apply_all(&changes)?;
	compare(config, target, &before, &after, &plan.checked_paths()).await
}

async fn compare(
	config: &Config,
	target: Target,
	before: &Path,
	after: &Path,
	paths: &[Vec<String>],
) -> Result<Verification> {
	let before_query =
		tokio::time::timeout(EVALUATION_TIMEOUT, query(config, target, before.to_owned()))
			.await
			.context("timed out selecting the configuration")??;
	let mut after_query = before_query.clone();
	after_query.root = after.to_owned();
	// NixOS evaluations can each consume several GiB. Run them in sequence.
	// Converting a value can raise an error `tryEval` cannot catch, such as a
	// missing attribute deep in `systemd.services`. The current tree is the
	// configuration that already builds, so a failure there drops the value
	// comparison for both trees, and the derivation and packages still decide.
	let (before, values_skipped) = match fetch_build(&before_query, paths, EVALUATION_TIMEOUT).await
	{
		Ok(build) => (build, None),
		Err(error) if !paths.is_empty() => (
			fetch_build(&before_query, &[], EVALUATION_TIMEOUT)
				.await
				.context("evaluating the current configuration")?,
			Some(format!("{error:#}")),
		),
		Err(error) => return Err(error.context("evaluating the current configuration")),
	};
	let after_paths = if values_skipped.is_some() {
		&[][..]
	} else {
		paths
	};
	let after = fetch_build(&after_query, after_paths, EVALUATION_TIMEOUT)
		.await
		.context("evaluating the migrated configuration")?;
	Ok(Verification {
		before,
		after,
		values_skipped,
	})
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
	fs::create_dir_all(to)?;
	for entry in fs::read_dir(from)? {
		let entry = entry?;
		let name = entry.file_name();
		if SKIPPED.iter().any(|skipped| name == *skipped) {
			continue;
		}
		let source = entry.path();
		let destination = to.join(&name);
		let kind = entry.file_type()?;
		if kind.is_symlink() {
			std::os::unix::fs::symlink(fs::read_link(&source)?, &destination)?;
		} else if kind.is_dir() {
			copy_tree(&source, &destination)?;
		} else {
			fs::copy(&source, &destination)?;
		}
	}
	Ok(())
}

/// Writes `plan`. Every file is checked against the preview first; a failed
/// write restores the files already written.
pub fn apply(config: &Config, plan: &Plan) -> Result<()> {
	ensure!(config.config_migration, DISABLED);
	if let Some(saved) = PersistedState::load() {
		saved.ensure_idle("migrating the configuration")?;
	}
	if plan.changes.is_empty() {
		bail!("nothing to migrate");
	}
	let _guard = crate::vcs::AppliedJournal::acquire(config)?;
	check_imports(config)?;
	FileChange::apply_all(&plan.changes)?;
	for change in plan.changes.iter().filter(|change| change.after.is_some()) {
		crate::engine::git_track(&change.path, &mut crate::SilentReporter);
	}
	Ok(())
}

impl Verification {
	/// Why the migration must not be written, or `None` when the evaluations
	/// agree on every package and every compared value.
	#[must_use]
	pub fn refusal(&self) -> Option<String> {
		let missing = self.missing();
		let added = self.added();
		let changed = self.changed();
		if !missing.is_empty() || !added.is_empty() {
			Some("the migrated configuration installs different packages".into())
		} else if !changed.is_empty() {
			Some(format!(
				"the migrated configuration evaluates differently at {}",
				changed.join(", ")
			))
		} else if !self.identical() {
			Some("the migrated configuration builds a different derivation".into())
		} else {
			None
		}
	}
}

/// The plan as a tree of attribute paths, the files it writes, and the
/// verification result, one line per element. Shared by every front-end.
#[must_use]
pub fn render(plan: &Plan, verification: Option<&Verification>) -> Vec<String> {
	let mut root = Node::default();
	for entry in &plan.entries {
		root.insert(&entry.segments, entry);
	}
	let mut out = vec![plan.main_file.display().to_string()];
	root.print("", &mut out);
	out.push(String::new());
	if !plan.changes.is_empty() {
		out.push(String::new());
		out.push("Files:".into());
		for change in &plan.changes {
			let action = match (&change.before, &change.after) {
				(_, None) => "Remove",
				(None, Some(_)) => "Create",
				(Some(_), Some(_)) => "Update",
			};
			out.push(format!("  {action} {}", change.path.display()));
		}
	}
	if !plan.unnested.is_empty() {
		out.push(String::new());
		out.push("Not nested:".into());
		for module in &plan.unnested {
			out.push(format!("  {}: {}", module.path.display(), module.reason));
		}
	}
	if let Some(verification) = verification {
		out.push(String::new());
		out.push("Verification:".into());
		let missing = verification.missing();
		let added = verification.added();
		let changed = verification.changed();
		if verification.identical() {
			out.push("  The migrated configuration builds the identical derivation.".into());
		} else {
			out.push("  The migrated configuration builds a different derivation.".into());
		}
		out.extend(
			missing
				.iter()
				.map(|name| format!("  Missing after migration: {name}")),
		);
		out.extend(
			added
				.iter()
				.map(|name| format!("  Added by migration: {name}")),
		);
		out.extend(
			changed
				.iter()
				.map(|path| format!("  Evaluates differently: {path}")),
		);
		if verification.values_skipped.is_some() {
			out.push(
				"  Option values were not compared: converting one failed to evaluate. The derivation and packages were compared."
					.into(),
			);
		}
		out.extend(verification.unverifiable().iter().map(|path| {
			format!("  Not comparable (holds a function or failed to evaluate): {path}")
		}));
	}
	out
}

#[derive(Default)]
struct Node<'a> {
	children: BTreeMap<&'a str, Node<'a>>,
	entries: Vec<&'a PlannedEntry>,
}

impl<'a> Node<'a> {
	fn insert(&mut self, segments: &'a [String], entry: &'a PlannedEntry) {
		let Some((first, rest)) = segments.split_first() else {
			self.entries.push(entry);
			return;
		};
		self.children.entry(first).or_default().insert(rest, entry);
	}

	fn print(&self, prefix: &str, out: &mut Vec<String>) {
		for (index, (name, child)) in self.children.iter().enumerate() {
			let last = index + 1 == self.children.len();
			let (branch, indent) = if last {
				("└── ", "    ")
			} else {
				("├── ", "│   ")
			};
			let nested = format!("{prefix}{indent}");
			match child.entries.as_slice() {
				[entry] if child.children.is_empty() => {
					out.push(format!("{prefix}{branch}{name}  {}", describe(entry)));
				}
				entries => {
					out.push(format!("{prefix}{branch}{name}"));
					for entry in entries {
						out.push(format!("{nested}· {}", describe(entry)));
					}
				}
			}
			child.print(&nested, out);
		}
	}
}

fn describe(entry: &PlannedEntry) -> String {
	let detail = entry.detail.as_deref().unwrap_or_default();
	match entry.destination {
		Destination::Settings => "[editable setting]".into(),
		Destination::Packages => format!("[editable package] {detail}"),
		Destination::Main => "[main file]".into(),
		Destination::Custom => {
			let reason = entry.reason.as_deref().unwrap_or("kept verbatim");
			if detail.is_empty() {
				format!("[preserved] {reason}")
			} else {
				format!("[preserved] {detail}: {reason}")
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn startup_keeps_both_targets_when_the_second_module_has_hand_edits() {
		let dir = crate::tests::temp_dir("migration-atomic");
		let config = dir.config();
		let home = config.main_file_for(Target::HomeManager);
		let original = "{ ... }: { imports = [ ./nixbox-home-packages.nix ]; }";
		fs::write(&home, original).unwrap();
		let legacy = config.legacy_managed_file_for(Target::HomeManager);
		let mut manifest = nixbox_nix::Manifest::default();
		manifest.add("hello");
		nixbox_nix::ManagedFile::new(&legacy)
			.write_home_manager(&manifest)
			.unwrap();
		fs::write(config.main_file_for(Target::NixosSystem), "{ ... }: {}").unwrap();
		let system = config.legacy_settings_file_for(Target::NixosSystem);
		let edited = "{ ... }: { services.openssh.enable = true; }";
		fs::write(&system, edited).unwrap();
		let error = upgrade_on_startup(&config).unwrap_err();
		assert!(
			format!("{error:#}").contains("unrecognised edits"),
			"{error:#}"
		);
		assert_eq!(fs::read_to_string(home).unwrap(), original);
		assert!(legacy.exists());
		assert_eq!(fs::read_to_string(system).unwrap(), edited);
	}

	#[test]
	fn preview_nests_every_imported_module_once() {
		let dir = crate::tests::temp_dir("migration-nesting");
		let mut config = dir.config();
		config.config_migration = true;
		let target = Target::NixosSystem;
		let path = config.main_file_for(target);
		let root = path.parent().unwrap();
		fs::create_dir_all(root.join("modules")).unwrap();
		let hardware = "{ ... }:\n{\n\tboot.a = 1;\n\tboot.b = 2;\n}\n";
		fs::write(root.join("hardware-configuration.nix"), hardware).unwrap();
		fs::write(
			root.join("modules/default.nix"),
			"{ ... }:\n{\n\tservices.a.enable = true;\n\tservices.b.enable = true;\n}\n",
		)
		.unwrap();
		fs::write(
			&path,
			"{ ... }:\n{\n\timports = [ ./hardware-configuration.nix ./modules ];\n\tboot.loader.timeout = 0;\n\tnix.enable = true;\n\tboot.tmp.cleanOnBoot = true;\n}\n",
		)
		.unwrap();
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.unwrap();
		let preview = runtime.block_on(plan(&config, target, false)).unwrap();
		assert_eq!(preview.changes.len(), 2, "{:?}", preview.changes);
		assert!(preview.unnested.is_empty());
		apply(&config, &preview).unwrap();
		assert!(fs::read_to_string(&path).unwrap().contains(
			"\tboot = {\n\t\tloader.timeout = 0;\n\t\ttmp.cleanOnBoot = true;\n\t};\n\tnix.enable = true;"
		));
		assert!(
			fs::read_to_string(root.join("modules/default.nix"))
				.unwrap()
				.contains("\tservices = {\n\t\ta.enable = true;\n\t\tb.enable = true;\n\t};")
		);
		assert_eq!(
			fs::read_to_string(root.join("hardware-configuration.nix")).unwrap(),
			hardware
		);
		let again = runtime.block_on(plan(&config, target, false)).unwrap();
		assert!(again.changes.is_empty());
	}

	#[test]
	fn preview_adopts_legacy_packages_in_place_and_refuses_a_stale_write() {
		let dir = crate::tests::temp_dir("migration-preview");
		let mut config = dir.config();
		config.config_migration = true;
		let target = Target::NixosSystem;
		let path = config.main_file_for(target);
		let legacy = config.legacy_managed_file_for(target);
		let original = "{ pkgs, ... }:\n{\n\timports = [ ./nixbox-system-packages.nix ];\n\t# This stays where it is.\n\tservices.openssh.enable = true;\n}\n";
		fs::write(&path, original).unwrap();
		let mut manifest = nixbox_nix::Manifest::default();
		manifest.add("hello");
		nixbox_nix::ManagedFile::new(&legacy)
			.write_nixos(&manifest)
			.unwrap();
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.unwrap();
		let preview = runtime.block_on(plan(&config, target, false)).unwrap();
		assert_eq!(fs::read_to_string(&path).unwrap(), original);
		assert!(legacy.exists());
		assert_eq!(preview.changes.len(), 2);
		assert!(preview.changes.iter().all(|change| change.before.is_some()));
		let edited = format!("# Hand edit\n{original}");
		fs::write(&path, &edited).unwrap();
		assert!(apply(&config, &preview).is_err());
		assert_eq!(fs::read_to_string(&path).unwrap(), edited);
		assert!(legacy.exists());
		let refreshed = runtime.block_on(plan(&config, target, false)).unwrap();
		apply(&config, &refreshed).unwrap();
		assert!(!legacy.exists());
		let result = fs::read_to_string(&path).unwrap();
		assert!(result.starts_with("# Hand edit\n"));
		assert!(result.contains("# This stays where it is."));
		assert!(result.contains("pkgs.hello"));
		assert!(
			runtime
				.block_on(plan(&config, target, false))
				.unwrap()
				.changes
				.is_empty()
		);
	}

	#[test]
	fn a_failed_upgrade_still_opens_an_interface_but_refuses_edits() {
		let dir = crate::tests::temp_dir("migration-fallback");
		let mut config = dir.config();
		let target = Target::NixosSystem;
		let edited = "{ ... }: { services.openssh.enable = true; }";
		fs::write(config.main_file_for(target), "{ ... }: {}").unwrap();
		fs::write(config.legacy_settings_file_for(target), edited).unwrap();
		config.config_migration = true;
		assert!(crate::Engine::with_config(config.clone()).is_err());
		let engine = crate::Engine::for_interface(config.clone()).unwrap();
		let shown = engine.upgrade_error.as_deref().unwrap();
		assert!(shown.contains("unrecognised edits"), "{shown}");
		assert!(ensure_adopted(&engine.config, target).is_err());
		config.config_migration = false;
		assert!(crate::Engine::for_interface(config).is_err());
	}
}
