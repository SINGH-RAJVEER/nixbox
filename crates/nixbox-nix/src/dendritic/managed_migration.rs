use super::*;
use crate::manifest::{ManagedFile, ManagedFlakeFile};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
	pub path: PathBuf,
	pub before: Option<String>,
	pub after: Option<String>,
}

impl FileChange {
	pub fn apply_all(changes: &[Self]) -> Result<()> {
		let read = |path: &Path| -> Result<Option<String>> {
			match fs::read_to_string(path) {
				Ok(content) => Ok(Some(content)),
				Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
				Err(error) => Err(error.into()),
			}
		};
		for change in changes {
			for path in change.path.ancestors() {
				if let Ok(metadata) = fs::symlink_metadata(path) {
					ensure!(
						!metadata.is_symlink(),
						"migration path became symlinked: {}",
						path.display()
					);
				}
			}
			ensure!(
				read(&change.path)? == change.before,
				"{} changed after the migration preview",
				change.path.display()
			);
			if let Some(after) = &change.after {
				parsed(after)?;
			}
		}
		let write = |path: &Path, content: Option<&str>| -> Result<()> {
			match content {
				Some(content) => {
					fs::create_dir_all(path.parent().context("migration path has no parent")?)?;
					crate::manifest::atomic_write(path, content)
				}
				None => {
					fs::remove_file(path).with_context(|| format!("removing {}", path.display()))
				}
			}
		};
		for (index, change) in changes.iter().enumerate() {
			let result = (|| {
				ensure!(
					read(&change.path)? == change.before,
					"{} changed during the migration",
					change.path.display()
				);
				write(&change.path, change.after.as_deref())
			})();
			if let Err(error) = result {
				let mut failed = Vec::new();
				for previous in changes[..index].iter().rev() {
					if !read(&previous.path).is_ok_and(|content| content == previous.after) {
						failed.push(format!(
							"{} changed during rollback",
							previous.path.display()
						));
					} else if let Err(err) = write(&previous.path, previous.before.as_deref()) {
						failed.push(format!("{}: {err}", previous.path.display()));
					}
				}
				if failed.is_empty() {
					return Err(error);
				}
				return Err(error.context(format!("rollback errors: {}", failed.join(", "))));
			}
		}
		Ok(())
	}
}

fn normalized(source: &str) -> Result<Vec<String>> {
	Ok(parsed(source)?
		.descendants_with_tokens()
		.filter_map(|item| item.into_token())
		.filter(|token| !matches!(token.kind(), Kind::TOKEN_WHITESPACE | Kind::TOKEN_COMMENT))
		.map(|token| token.to_string())
		.collect())
}

fn absolute(path: &Path) -> PathBuf {
	let mut result = PathBuf::new();
	for component in path.components() {
		match component {
			std::path::Component::ParentDir => {
				result.pop();
			}
			std::path::Component::CurDir => {}
			_ => result.push(component.as_os_str()),
		}
	}
	result
}

fn remove_imports(source: &str, file: &Path, removed: &[PathBuf]) -> Result<String> {
	let mut edits = Vec::new();
	let root = parsed(source)?;
	for node in root
		.descendants()
		.filter(|node| matches!(node.kind(), Kind::NODE_PATH_REL | Kind::NODE_PATH_ABS))
	{
		if node.children().next().is_some() {
			ensure!(
				!removed.iter().any(|path| node.to_string().contains(
					path.file_name()
						.unwrap_or_default()
						.to_string_lossy()
						.as_ref()
				)),
				"interpolated managed imports need manual migration"
			);
			continue;
		}
		let path = absolute(
			&file
				.parent()
				.context("source has no parent")?
				.join(node.to_string()),
		);
		if !removed.contains(&path) {
			continue;
		}
		ensure!(
			node.parent()
				.filter(|parent| parent.kind() == Kind::NODE_LIST)
				.and_then(|list| list.parent())
				.filter(|entry| entry.kind() == Kind::NODE_ATTRPATH_VALUE)
				.and_then(|entry| entry.children().next())
				.and_then(|path| attrpath(&path))
				.is_some_and(|path| path.last().is_some_and(|name| name == "imports")),
			"managed module is referenced outside a literal import list"
		);
		edits.push(std::ops::Range::<usize>::from(node.text_range()));
	}
	let mut out = source.to_owned();
	for range in edits.into_iter().rev() {
		out.replace_range(range, "");
	}
	Ok(out)
}

impl Layout {
	/// Fold pristine legacy modules into the selected editable classed modules.
	/// Shared or modified modules require manual placement before adoption.
	pub fn plan_managed_migration(&self, _relocate: bool) -> Result<Vec<FileChange>> {
		use crate::{PackageMode, inline};
		let mut retired = BTreeMap::new();
		let mut updates = BTreeMap::new();
		let legacy_inputs = self.tree.join("nixbox/inputs.nix");
		if let Some(change) = crate::wiring::plan_legacy_adoption(&self.root, &legacy_inputs)? {
			updates.insert(
				change.path,
				(
					change.before.context("missing input source")?,
					change.after.context("missing updated input source")?,
				),
			);
			retired.insert(
				legacy_inputs.clone(),
				(fs::read_to_string(&legacy_inputs)?, false, true),
			);
		}
		for (home, suffix) in [(false, "system"), (true, "home")] {
			if (self.standalone && !home) || (home && !self.standalone && self.home_user.is_none())
			{
				continue;
			}
			let native = if self.standalone {
				self.tree.join("nixbox/homes").join(encode_name(&self.host))
			} else {
				let directory = self.tree.join("nixbox/hosts").join(encode_name(&self.host));
				if home {
					directory
						.join("users")
						.join(encode_name(self.require_home()?))
				} else {
					directory
				}
			};
			let mut packages = crate::Manifest::default();
			let mut flakes = crate::FlakeManifest::default();
			let mut settings = crate::SettingsManifest::default();
			let mut integration = false;
			let mut present = false;
			for kind in [
				"packages",
				"flakes",
				"settings",
				"profile",
				"integration",
				"custom",
				"overrides",
			] {
				if kind == "integration" && !home {
					continue;
				}
				for directory in [&self.root, &native] {
					let path = directory.join(format!("nixbox-{suffix}-{kind}.nix"));
					let source = match fs::read_to_string(&path) {
						Ok(source) => source,
						Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
						Err(err) => return Err(err.into()),
					};
					// A native overrides module is current; a root one would be
					// orphaned, still imported, once the output turns native.
					if kind == "overrides" {
						if directory == &self.root {
							bail!(
								"{} holds package pins and priorities; delete it and its import before converting, then apply them again",
								path.display()
							);
						}
						continue;
					}
					if kind == "custom" {
						bail!(
							"move declarations in {} into an existing classed module before adopting it",
							path.display()
						);
					}
					let classed = source.lines().any(|line| line == MARKER);
					if classed
						&& directory == &self.root
						&& kind == "packages"
						&& !self.owns_root_file(&path)?
					{
						continue;
					}
					ensure!(
						source.starts_with("# Managed by nixbox. Do not edit by hand.\n"),
						"{} is not an owned generated module",
						path.display()
					);
					let canonical = match kind {
						"packages" => {
							let old = ManagedFile::new(&path).load()?;
							let old_flakes = ManagedFlakeFile::new(&path).load()?;
							let canonical =
								crate::manifest::rendered_module(&old, &old_flakes, home);
							packages.packages.extend(old.packages);
							if old.mode == PackageMode::Profile {
								packages.mode = old.mode;
							}
							crate::manifest::merge_generated_flakes(&mut flakes, old_flakes)?;
							canonical
						}
						"flakes" => {
							let old = ManagedFlakeFile::new(&path).load()?;
							let regular = crate::manifest::render_legacy_flakes(
								&old,
								inline::package_attr(home, PackageMode::Configuration),
							);
							let profile =
								crate::manifest::render_legacy_flakes(&old, "nixbox.packages");
							crate::manifest::merge_generated_flakes(&mut flakes, old)?;
							if normalized(&source)? == normalized(&profile)? {
								profile
							} else {
								regular
							}
						}
						"settings" => {
							let old = crate::SettingsFile::new(&path).load()?;
							let canonical = crate::settings::render(&old);
							for (key, value) in old.values {
								ensure!(
									settings
										.values
										.get(&key)
										.is_none_or(|previous| *previous == value),
									"legacy settings define conflicting values for {}",
									key.join(".")
								);
								settings.values.insert(key, value);
							}
							canonical
						}
						"profile" => {
							packages.mode = PackageMode::Profile;
							crate::manifest::rendered_profile_module(home)
						}
						"integration" => {
							let enabled = crate::manifest::rendered_home_integration(true);
							let expected = if classed {
								self.render(&path, &enabled)?
							} else {
								enabled.clone()
							};
							let active = normalized(&source)? == normalized(&expected)?;
							integration |= active;
							crate::manifest::rendered_home_integration(active)
						}
						_ => unreachable!(),
					};
					let canonical = if classed {
						self.render(&path, &canonical)?
					} else {
						canonical
					};
					ensure!(
						normalized(&source)? == normalized(&canonical)?,
						"{} has manual edits; move those declarations into an existing classed module before adopting it",
						path.display()
					);
					retired.insert(path, (source, home && kind != "integration", classed));
					present |= kind != "integration";
				}
			}
			if present {
				let module = self
					.editable_module(home)?
					.context("no unique writable module for legacy declarations")?;
				let mut source = planned_source(&mut updates, module.path())?;
				let needs_inputs = !flakes.outputs().is_empty();
				source.1 = module.updated_source(&source.1, needs_inputs, |doc| {
					let mut desired = inline::load_packages(doc, home);
					desired.packages.extend(packages.packages);
					if packages.mode == PackageMode::Profile {
						desired.mode = packages.mode;
					}
					inline::edit_packages(
						doc,
						home,
						&desired,
						&nixbox_config::NixFormat::default(),
					)?;
					if needs_inputs {
						doc.use_lexical_inputs();
						let mut desired_flakes = inline::load_flakes(doc, home);
						crate::manifest::merge_generated_flakes(&mut desired_flakes, flakes)?;
						inline::edit_flakes(doc, home, &desired_flakes, desired.mode)?;
					}
					let mut desired_settings = inline::load_settings(doc);
					for (key, value) in settings.values {
						desired_settings.values.entry(key).or_insert(value);
					}
					inline::edit_settings(doc, &desired_settings)
				})?;
				updates.insert(module.path().to_path_buf(), source);
			}
			if integration {
				let module = self
					.editable_module(false)?
					.context("no unique writable NixOS module for Home Manager PATH integration")?;
				let mut source = planned_source(&mut updates, module.path())?;
				source.1 = module.updated_source(&source.1, false, |doc| {
					doc.set_inline_import(
						"home-integration",
						&crate::manifest::rendered_home_integration(true),
						true,
					)
				})?;
				updates.insert(module.path().to_path_buf(), source);
			}
		}
		if retired.is_empty() {
			return Ok(Vec::new());
		}

		let removed: Vec<_> = retired.keys().map(|path| absolute(path)).collect();
		for file in &self.files {
			if removed.contains(&absolute(file)) {
				continue;
			}
			let (before, source) = planned_source(&mut updates, file)?;
			for node in parsed(&before)?.descendants().filter(|node| {
				matches!(node.kind(), Kind::NODE_PATH_REL | Kind::NODE_PATH_ABS)
					&& node.children().next().is_none()
			}) {
				let referenced = absolute(
					&file
						.parent()
						.context("missing source parent")?
						.join(node.to_string()),
				);
				let Some((_, (_, home, classed))) = retired
					.iter()
					.find(|(path, _)| absolute(path) == referenced)
				else {
					continue;
				};
				if *classed && *file == self.root.join("flake.nix") {
					continue;
				}
				let sources = self.connected_sources(*home)?;
				let shared = self.shared_sources(*home)?;
				let line = before[..usize::from(node.text_range().start())]
					.bytes()
					.filter(|byte| *byte == b'\n')
					.count();
				ensure!(
					sources
						.iter()
						.any(|(name, offset, body)| self.root.join(name) == *file
							&& line >= *offset
							&& line < offset + body.lines().count()
							&& !shared.contains(&(name.clone(), *offset))),
					"{} imports a legacy module for a shared or unselected target",
					file.display()
				);
			}
			let after = remove_imports(&source, file, &removed)?;
			if before != after {
				updates.insert(file.clone(), (before, after));
			}
		}
		let mut changes: Vec<_> = updates
			.into_iter()
			.filter(|(_, (before, after))| before != after)
			.map(|(path, (before, after))| FileChange {
				path,
				before: Some(before),
				after: Some(after),
			})
			.collect();
		changes.extend(retired.into_iter().map(|(path, (before, ..))| FileChange {
			path,
			before: Some(before),
			after: None,
		}));
		Ok(changes)
	}
}

fn planned_source(
	updates: &mut BTreeMap<PathBuf, (String, String)>,
	path: &Path,
) -> Result<(String, String)> {
	if let Some(source) = updates.remove(path) {
		return Ok(source);
	}
	let before = fs::read_to_string(path)?;
	Ok((before.clone(), before))
}
