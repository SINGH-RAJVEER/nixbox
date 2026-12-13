//! Upgrade the two generated modules without discarding unrecognised Nix.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rnix::{SyntaxKind as Kind, SyntaxNode};

use super::{
	FlakeManifest, Manifest, fs, parse, parse_flakes, pathdiff_relative, render_home_manager,
	render_legacy_flakes, render_nixos,
};

/// Merge a previous release's flake module into its package module, update
/// literal imports under `sources` (directories or individual entry files),
/// then delete the obsolete module. No rebuild or configuration switch runs.
/// All contents and edits are checked before writing. On an I/O error the
/// original files are restored. A leftover legacy file can be merged again
/// without duplicating outputs.
pub fn migrate_flake_file(
	packages: &Path,
	legacy: &Path,
	sources: &[PathBuf],
	home_manager: bool,
) -> Result<bool> {
	if !legacy.try_exists()? {
		return Ok(false);
	}
	ensure!(packages != legacy, "package and legacy paths must differ");
	for path in [packages, legacy] {
		if let Ok(metadata) = fs::symlink_metadata(path) {
			ensure!(
				metadata.is_file() && !metadata.is_symlink(),
				"cannot migrate {}: expected a regular generated file",
				path.display()
			);
		}
	}
	let old = fs::read_to_string(legacy)?;
	let previous = if packages.try_exists()? {
		Some(fs::read_to_string(packages)?)
	} else {
		None
	};
	let manifest = previous.as_deref().map(parse).unwrap_or_default();
	let mut flakes = previous.as_deref().map(parse_flakes).unwrap_or_default();
	let incoming = parse_flakes(&old);
	let option = if home_manager {
		"home.packages"
	} else {
		"environment.systemPackages"
	};
	let old_signature = signature(&old).with_context(|| format!("parsing {}", legacy.display()))?;
	ensure!(
		[option, "nixbox.packages"].into_iter().any(|option| {
			signature(&render_legacy_flakes(&incoming, option))
				.ok()
				.as_ref()
				== Some(&old_signature)
		}),
		"cannot automatically merge {}: it contains unrecognised edits or incomplete markers; originals were left in place",
		legacy.display()
	);
	if let Some(previous) = &previous {
		ensure!(
			signature(previous)? == signature(&render(&manifest, &flakes, home_manager))?,
			"cannot automatically merge {}: it contains unrecognised edits or incomplete markers; originals were left in place",
			packages.display()
		);
	}
	for (repo, input) in &incoming.inputs {
		ensure!(
			!flakes.contains(repo) || flakes.input_for(repo) == *input,
			"cannot merge {repo}: the package and legacy files reference different inputs"
		);
		flakes.inputs.insert(repo.clone(), input.clone());
	}
	for (repo, outputs) in incoming.modules {
		flakes.modules.entry(repo).or_default().extend(outputs);
	}
	for (repo, outputs) in incoming.packages {
		flakes.packages.entry(repo).or_default().extend(outputs);
	}
	let combined = render(&manifest, &flakes, home_manager);
	ensure!(
		rnix::Root::parse(&combined).errors().is_empty(),
		"merged package module is invalid"
	);

	let mut files = BTreeSet::new();
	for source in sources {
		collect_sources(source, &mut files)?;
	}
	let mut changes = BTreeMap::new();
	for file in files {
		if file == packages || file == legacy {
			continue;
		}
		let source = fs::read_to_string(&file)?;
		// Other broken or unfinished files have no bearing on this migration.
		if !source.contains(
			legacy
				.file_name()
				.and_then(|name| name.to_str())
				.unwrap_or_default(),
		) {
			continue;
		}
		let updated = replace_imports(&source, &file, legacy, Some(packages))
			.with_context(|| format!("updating imports in {}", file.display()))?;
		if updated != source {
			changes.insert(file, (Some(source), updated));
		}
	}
	// Write the combined content before any import starts referring to it.
	let mut written = Vec::new();
	let result = (|| -> Result<()> {
		atomic_write(packages, &combined)?;
		written.push((packages.to_path_buf(), previous.clone()));
		for (file, (original, updated)) in &changes {
			atomic_write(file, updated)?;
			written.push((file.clone(), original.clone()));
		}
		fs::remove_file(legacy).with_context(|| format!("removing {}", legacy.display()))?;
		Ok(())
	})();
	if let Err(error) = result {
		let mut failures = Vec::new();
		for (file, original) in written.into_iter().rev() {
			let restored = match original {
				Some(original) => atomic_write(&file, &original),
				None => fs::remove_file(&file).map_err(Into::into),
			};
			if let Err(error) = restored {
				failures.push(format!("{}: {error}", file.display()));
			}
		}
		return Err(error.context(format!(
			"migrating {}; rollback errors: {failures:?}",
			legacy.display()
		)));
	}
	Ok(true)
}

fn render(manifest: &Manifest, flakes: &FlakeManifest, home_manager: bool) -> String {
	if home_manager {
		render_home_manager(manifest, flakes)
	} else {
		render_nixos(manifest, flakes)
	}
}

/// Compare the generated program, allowing formatting, comments, quoted
/// attribute names, the old system selector, and obsolete empty lists.
/// Everything executable must still be accounted for by the manifests.
fn signature(source: &str) -> Result<Vec<(Kind, String)>> {
	for section in ["packages", "flakes", "flake-packages"] {
		let start = format!("# nixbox:{section}:start");
		let end = format!("# nixbox:{section}:end");
		let starts: Vec<_> = source
			.lines()
			.enumerate()
			.filter(|(_, line)| line.trim() == start)
			.map(|(index, _)| index)
			.collect();
		let ends: Vec<_> = source
			.lines()
			.enumerate()
			.filter(|(_, line)| line.trim() == end)
			.map(|(index, _)| index)
			.collect();
		ensure!(
			(starts.is_empty() && ends.is_empty())
				|| (starts.len() == 1 && ends.len() == 1 && starts[0] < ends[0]),
			"incomplete or duplicate {section} markers; originals were left in place"
		);
	}
	let source = source.replace("${pkgs.system}", "${pkgs.stdenv.hostPlatform.system}");
	let parsed = rnix::Root::parse(&source);
	ensure!(
		parsed.errors().is_empty(),
		"invalid Nix syntax: {:?}",
		parsed.errors()
	);
	let root = parsed.syntax();
	let lambda = root.children().next().context("missing module function")?;
	ensure!(
		lambda.kind() == Kind::NODE_LAMBDA,
		"expected a generated module function"
	);
	let parameter = lambda
		.children()
		.next()
		.context("missing module arguments")?;
	ensure!(
		parameter.kind() == Kind::NODE_PATTERN,
		"expected generated module arguments"
	);
	for (kind, token) in rnix::tokenize(&parameter.to_string()) {
		ensure!(
			kind.is_trivia()
				|| ["{", "}", ",", "...", "inputs", "pkgs", "config", "lib"].contains(&token),
			"unrecognised module argument"
		);
	}
	let body = lambda.children().last().context("missing module body")?;
	let mut edits = Vec::new();
	for node in body.descendants() {
		if node.kind() == Kind::NODE_ATTRPATH_VALUE {
			let children: Vec<_> = node.children().collect();
			if children.len() == 2
				&& [
					"imports",
					"home.packages",
					"environment.systemPackages",
					"nixbox.packages",
				]
				.contains(&children[0].to_string().as_str())
				&& children[1].kind() == Kind::NODE_LIST
				&& children[1].children().next().is_none()
			{
				edits.push((node.text_range(), String::new()));
			}
		} else if node.kind() == Kind::NODE_STRING
			&& node
				.parent()
				.is_some_and(|parent| parent.kind() == Kind::NODE_ATTRPATH)
		{
			let text = node.to_string();
			let bare = super::unquote(&text);
			if super::attr_name(&bare) == bare {
				edits.push((node.text_range(), bare));
			}
		}
	}
	let mut normalized = body.to_string();
	let base = usize::from(body.text_range().start());
	edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start()));
	for (range, replacement) in edits {
		normalized.replace_range(
			usize::from(range.start()) - base..usize::from(range.end()) - base,
			&replacement,
		);
	}
	Ok(rnix::tokenize(&normalized)
		.filter(|(kind, _)| !kind.is_trivia())
		.map(|(kind, text)| (kind, text.to_string()))
		.collect())
}

/// Drops every literal import of `modules` from the Nix files under
/// `sources`, then deletes the modules. Every edit is checked before
/// anything is written, and the files already changed are restored when a
/// write fails. Returns the files whose imports changed.
pub fn retire_modules(modules: &[&Path], sources: &[PathBuf]) -> Result<Vec<PathBuf>> {
	let mut files = BTreeSet::new();
	for source in sources {
		collect_sources(source, &mut files)?;
	}
	let mut changes = BTreeMap::new();
	for file in files {
		if modules.contains(&file.as_path()) {
			continue;
		}
		let source = fs::read_to_string(&file)?;
		let mut updated = source.clone();
		for module in modules {
			let name = module
				.file_name()
				.and_then(|name| name.to_str())
				.context("missing module filename")?;
			if updated.contains(name) {
				updated = replace_imports(&updated, &file, module, None)
					.with_context(|| format!("updating imports in {}", file.display()))?;
			}
		}
		if updated != source {
			changes.insert(file, (source, updated));
		}
	}
	let mut written = Vec::new();
	let result = (|| -> Result<()> {
		for (file, (original, updated)) in &changes {
			atomic_write(file, updated)?;
			written.push((file.clone(), original.clone()));
		}
		Ok(())
	})();
	if let Err(error) = result {
		for (file, original) in written.into_iter().rev() {
			let _ = atomic_write(&file, &original);
		}
		return Err(error);
	}
	for module in modules {
		fs::remove_file(module).with_context(|| format!("removing {}", module.display()))?;
	}
	Ok(changes.into_keys().collect())
}

fn collect_sources(path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
	collect_nix(path, files, false)
}

fn collect_nix(path: &Path, files: &mut BTreeSet<PathBuf>, preflight: bool) -> Result<()> {
	let metadata = match fs::symlink_metadata(path) {
		Ok(metadata) => metadata,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
		Err(error) => return Err(error.into()),
	};
	if metadata.is_symlink() {
		if path.extension().is_some_and(|extension| extension == "nix") {
			if preflight {
				files.insert(path.to_path_buf());
				return Ok(());
			}
			// Replacing a symlink or skipping one of its imports could leave
			// a configuration referring to the file about to be deleted.
			let source = fs::read_to_string(path)?;
			ensure!(
				!source.contains("nixbox-home-flakes.nix")
					&& !source.contains("nixbox-system-flakes.nix"),
				"cannot automatically migrate imports through symlink {}; originals were left in place",
				path.display()
			);
		}
		return Ok(());
	}
	if metadata.is_dir() {
		for entry in fs::read_dir(path)? {
			let entry = entry?;
			let name = entry.file_name();
			let include = if preflight {
				!matches!(
					name.to_str(),
					Some(".git" | ".jj" | ".devenv" | ".direnv" | "node_modules" | "target")
				)
			} else {
				!name.to_string_lossy().starts_with('.')
			};
			if include {
				collect_nix(&entry.path(), files, preflight)?;
			}
		}
	} else if path.extension().is_some_and(|extension| extension == "nix") {
		files.insert(path.to_path_buf());
	}
	Ok(())
}

pub(crate) fn resolved(path: &Path) -> PathBuf {
	let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
	path.canonicalize().unwrap_or_else(|_| normalized(&path))
}

fn normalized(path: &Path) -> PathBuf {
	let mut result = PathBuf::new();
	for component in path.components() {
		match component {
			Component::CurDir => {}
			Component::ParentDir => {
				result.pop();
			}
			component => result.push(component.as_os_str()),
		}
	}
	result
}

pub(crate) fn literal_path(node: &SyntaxNode, directory: &Path) -> Option<PathBuf> {
	matches!(node.kind(), Kind::NODE_PATH_REL | Kind::NODE_PATH_ABS)
		.then(|| directory.join(node.to_string()))
		.map(|path| resolved(&path))
}

/// Points literal imports of `legacy` at `packages`, or drops them when
/// `packages` is `None`.
fn replace_imports(
	source: &str,
	file: &Path,
	legacy: &Path,
	packages: Option<&Path>,
) -> Result<String> {
	let parsed = rnix::Root::parse(source);
	ensure!(
		parsed.errors().is_empty(),
		"cannot update imports in invalid Nix syntax"
	);
	let directory = file.parent().context("missing source directory")?;
	let old = resolved(legacy);
	let new = packages.map(resolved);
	let name = legacy
		.file_name()
		.and_then(|name| name.to_str())
		.context("missing legacy filename")?;
	for node in parsed.syntax().descendants() {
		if !node.to_string().contains(name) {
			continue;
		}
		let computed_path = matches!(node.kind(), Kind::NODE_PATH_REL | Kind::NODE_PATH_ABS)
			&& node.to_string().contains("${");
		let string_import = node.kind() == Kind::NODE_STRING
			&& node
				.ancestors()
				.find(|ancestor| ancestor.kind() == Kind::NODE_ATTRPATH_VALUE)
				.and_then(|binding| binding.children().next())
				.is_some_and(|attribute| {
					["imports", "modules"].contains(&attribute.to_string().as_str())
				});
		ensure!(
			!computed_path && !string_import,
			"obsolete module uses a computed path or string import; originals were left in place"
		);
	}
	let paths: Vec<_> = parsed
		.syntax()
		.descendants()
		.filter(|node| literal_path(node, directory).is_some())
		.collect();
	let mut replacements = Vec::new();
	let mut used = BTreeSet::new();
	for node in &paths {
		if literal_path(node, directory).as_ref() != Some(&old) {
			continue;
		}
		let parent = node.parent().context("missing path parent")?;
		ensure!(
			parent.kind() == Kind::NODE_LIST,
			"obsolete module is referenced outside a literal import list; originals were left in place"
		);
		// A binding can combine lists with ++. Deduplicate within the whole
		// binding, but never across separate Home Manager users or hosts.
		let group = parent
			.ancestors()
			.find(|node| node.kind() == Kind::NODE_ATTRPATH_VALUE)
			.unwrap_or(parent.clone());
		let Some(packages) = packages else {
			replacements.push((node.text_range(), String::new()));
			continue;
		};
		let has_new = group
			.descendants()
			.any(|other| literal_path(&other, directory) == new);
		let replacement = if has_new || !used.insert(group.text_range().start()) {
			String::new()
		} else {
			let relative = pathdiff_relative(&resolved(packages), directory);
			if relative.starts_with('.') || relative.starts_with('/') {
				relative
			} else {
				format!("./{relative}")
			}
		};
		replacements.push((node.text_range(), replacement));
	}
	let mut updated = source.to_string();
	for (range, replacement) in replacements.into_iter().rev() {
		let mut start = usize::from(range.start());
		let mut end = usize::from(range.end());
		if replacement.is_empty() {
			// Take the line with it when the import had one to itself.
			let line_start = updated[..start].rfind('\n').map_or(0, |at| at + 1);
			let line_end = updated[end..]
				.find('\n')
				.map_or(updated.len(), |at| end + at);
			if updated[line_start..start].trim().is_empty()
				&& updated[end..line_end].trim().is_empty()
			{
				start = line_start;
				end = (line_end + 1).min(updated.len());
			} else if updated[end..].starts_with(' ') {
				end += 1;
			}
		}
		updated.replace_range(start..end, &replacement);
	}
	ensure!(
		rnix::Root::parse(&updated).errors().is_empty(),
		"updated imports would be invalid"
	);
	Ok(updated)
}

pub(crate) fn atomic_write(path: &Path, content: &str) -> Result<()> {
	use std::sync::atomic::{AtomicU64, Ordering};
	static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
	let parent = path.parent().context("missing destination directory")?;
	let temporary = parent.join(format!(
		".{}.nixbox-migrate-{}-{}",
		path.file_name()
			.context("missing filename")?
			.to_string_lossy(),
		std::process::id(),
		NEXT_FILE.fetch_add(1, Ordering::Relaxed)
	));
	let mut file = fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(&temporary)
		.with_context(|| format!("creating migration file for {}", path.display()))?;
	let result = (|| -> Result<()> {
		use std::io::Write;
		if let Ok(metadata) = fs::metadata(path) {
			file.set_permissions(metadata.permissions())?;
		}
		file.write_all(content.as_bytes())?;
		file.sync_all()?;
		fs::rename(&temporary, path)?;
		Ok(())
	})();
	if result.is_err() {
		let _ = fs::remove_file(&temporary);
	}
	result.with_context(|| format!("writing {}", path.display()))
}

fn legacy_paths(root: &Path, home: bool) -> [PathBuf; 5] {
	let scope = if home { "home" } else { "system" };
	["packages", "flakes", "settings", "profile", "integration"]
		.map(|kind| root.join(format!("nixbox-{scope}-{kind}.nix")))
}

pub(crate) fn import_list(node: &SyntaxNode) -> bool {
	if !node.parent().is_some_and(|p| p.kind() == Kind::NODE_LIST) {
		return false;
	}
	node.ancestors()
		.find(|p| p.kind() == Kind::NODE_ATTRPATH_VALUE)
		.and_then(|binding| binding.children().next())
		.and_then(|attr| attr.children().last())
		.is_some_and(|key| {
			matches!(
				super::unquote(&key.to_string()).as_str(),
				"imports" | "modules"
			)
		})
}

fn stays_in_copy(root: &Path, directory: &Path, path: &Path) -> bool {
	let mut cursor = directory.to_path_buf();
	path.components().all(|part| {
		match part {
			Component::ParentDir => {
				cursor.pop();
			}
			Component::CurDir => {}
			Component::Normal(name) => cursor.push(name),
			_ => return false,
		}
		cursor.starts_with(root) && !cursor.is_symlink()
	})
}

fn module_candidate(node: &SyntaxNode, target: &Path) -> bool {
	target.extension().is_some_and(|ext| ext == "nix")
		|| target.is_dir()
		|| import_list(node)
		|| node.parent().is_some_and(|p| {
			p.kind() == Kind::NODE_APPLY
				&& p.children()
					.next()
					.is_some_and(|f| matches!(f.to_string().as_str(), "import" | "builtins.import"))
		})
}

/// Check the original tree before copying it. An import escaping the copy
/// can still evaluate successfully against a module we are about to delete.
pub fn check_legacy_imports(root: &Path, home_main: &Path, nixos_main: &Path) -> Result<()> {
	let root = root
		.canonicalize()
		.with_context(|| format!("resolving {}", root.display()))?;
	let mut legacy = BTreeSet::new();
	for path in legacy_paths(&root, true)
		.into_iter()
		.chain(legacy_paths(&root, false).into_iter().take(4))
	{
		if path.is_symlink() || path.try_exists()? {
			ensure!(
				path.symlink_metadata()?.is_file(),
				"{} is not a regular generated file",
				path.display()
			);
			legacy.insert(path);
		}
	}
	if legacy.is_empty() {
		return Ok(());
	}
	let mut sources = BTreeSet::new();
	collect_nix(&root, &mut sources, true)?;
	// A source can be reachable both normally and through an absolute path.
	// Check both routes, even if the ordinary route was visited first.
	let mut pending: Vec<_> = sources.into_iter().map(|path| (path, true)).collect();
	for main in [home_main, nixos_main] {
		pending.push((std::path::absolute(main)?, true));
	}
	let mut seen = BTreeSet::new();
	while let Some((mut file, staged)) = pending.pop() {
		if file.is_dir() {
			file.push("default.nix");
		}
		if !file
			.try_exists()
			.with_context(|| format!("checking {}", file.display()))?
		{
			continue;
		}
		let real = file
			.canonicalize()
			.with_context(|| format!("resolving {}", file.display()))?;
		if legacy.contains(&real) {
			ensure!(
				file == real && staged,
				"replace symlink or indirect reference {} to {} before migration",
				file.display(),
				real.display()
			);
			continue;
		}
		let staged = staged
			&& file == real
			&& file.extension().is_some_and(|ext| ext == "nix")
			&& file.strip_prefix(&root).is_ok_and(|relative| {
				relative.iter().all(|part| {
					!part.to_string_lossy().starts_with('.')
						&& part != "target"
						&& part != "node_modules"
				})
			});
		if !seen.insert((real.clone(), staged)) || !real.is_file() {
			continue;
		}
		let source = fs::read_to_string(&real)
			.with_context(|| format!("checking imports in {}", file.display()))?;
		let parsed = rnix::Root::parse(&source);
		let directory = real.parent().context("missing source directory")?;
		for node in parsed.syntax().descendants().filter(|node| {
			matches!(
				node.kind(),
				Kind::NODE_PATH_REL
					| Kind::NODE_PATH_ABS
					| Kind::NODE_PATH_HOME
					| Kind::NODE_PATH_SEARCH
					| Kind::NODE_STRING
			)
		}) {
			let text = node.to_string();
			if !matches!(node.kind(), Kind::NODE_PATH_REL | Kind::NODE_PATH_ABS)
				|| node.children().next().is_some()
			{
				for module in &legacy {
					let name = module
						.file_name()
						.and_then(|n| n.to_str())
						.context("missing module name")?;
					ensure!(
						!text.contains(name),
						"cannot verify reference to {} in {}; use a literal relative import before migration",
						module.display(),
						file.display()
					);
				}
				continue;
			}
			let path = directory.join(&text);
			let target = normalized(&path);
			let local = staged && stays_in_copy(&root, directory, Path::new(&text));
			let resolved = resolved(&path);
			let alias_target = normalized(&file.with_file_name(&text));
			if legacy.contains(&resolved)
				|| legacy.contains(&target)
				|| legacy.contains(&alias_target)
			{
				ensure!(
					local && target == resolved && import_list(&node) && parsed.errors().is_empty(),
					"cannot safely rewrite {text} in {}; move the reference into a literal relative imports or modules list under {} before migration",
					file.display(),
					root.display()
				);
			} else if module_candidate(&node, &target) {
				if alias_target != target {
					pending.push((alias_target, false));
				}
				pending.push((target, local));
			}
		}
	}
	Ok(())
}

/// Fold a conventional target's generated modules into the supplied files.
pub fn fold_inline_scope(
	root: &Path,
	home_main: &Path,
	nixos_main: &Path,
	home: bool,
) -> Result<bool> {
	use super::{PackageMode, rendered_home_integration, rendered_profile_module};
	use crate::inline::{self, Doc};

	let paths = legacy_paths(root, home);
	let mut legacy = BTreeMap::new();
	for (index, path) in paths.iter().enumerate() {
		if index == 4 && !home {
			continue;
		}
		let metadata = match fs::symlink_metadata(path) {
			Ok(metadata) => metadata,
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
			Err(err) => return Err(err.into()),
		};
		ensure!(
			metadata.is_file(),
			"{} is not a regular generated file",
			path.display()
		);
		legacy.insert(index, fs::read_to_string(path)?);
	}
	if legacy.is_empty() {
		return Ok(false);
	}

	let main = if home { home_main } else { nixos_main };
	let mut updates = BTreeMap::new();
	if legacy.keys().any(|index| *index != 4) {
		let original =
			fs::read_to_string(main).with_context(|| format!("reading {}", main.display()))?;
		let main_source = paths
			.iter()
			.enumerate()
			.filter(|(index, _)| legacy.contains_key(index))
			.try_fold(original.clone(), |source, (_, path)| {
				replace_imports(&source, main, path, None)
			})?;
		let mut doc = Doc::parse(&main_source);
		let mut desired = inline::load_packages(&doc, home);
		let new_home_list = home && doc.find_list("home.packages")?.is_none();
		let mut flakes = inline::load_flakes(&doc, home);
		let mut adopt_flakes = false;
		if let Some(source) = legacy.get(&0) {
			let packages = parse(source);
			let incoming = parse_flakes(source);
			verify_generated(source, &[render(&packages, &incoming, home)], &paths[0])?;
			desired.packages.extend(packages.packages);
			if packages.mode == PackageMode::Profile {
				desired.mode = PackageMode::Profile;
			}
			adopt_flakes |= merge_generated_flakes(&mut flakes, incoming)?;
		}
		if let Some(source) = legacy.get(&1) {
			let incoming = parse_flakes(source);
			let option = inline::package_attr(home, PackageMode::Configuration);
			verify_generated(
				source,
				&[
					render_legacy_flakes(&incoming, option),
					render_legacy_flakes(&incoming, "nixbox.packages"),
				],
				&paths[1],
			)?;
			adopt_flakes |= merge_generated_flakes(&mut flakes, incoming)?;
		}
		if let Some(source) = legacy.get(&3) {
			verify_generated(source, &[rendered_profile_module(home)], &paths[3])?;
			desired.mode = PackageMode::Profile;
		}
		// Nix merges list definitions from sibling modules in reverse import
		// order. Preserve it when combining the two old lists into one.
		let flakes_first = adopt_flakes
			&& legacy.contains_key(&0)
			&& legacy.contains_key(&1)
			&& rnix::Root::parse(&original)
				.syntax()
				.descendants()
				.filter(import_list)
				.filter_map(|node| literal_path(&node, main.parent()?))
				.find(|path| *path == paths[0] || *path == paths[1])
				.is_some_and(|first| first == paths[0]);
		if flakes_first {
			inline::edit_flakes(&mut doc, home, &flakes, desired.mode)?;
		}
		if legacy.contains_key(&0) || legacy.contains_key(&3) {
			inline::edit_packages(
				&mut doc,
				home,
				&desired,
				&nixbox_config::NixFormat::default(),
			)?;
		}
		if adopt_flakes && !flakes_first {
			inline::edit_flakes(&mut doc, home, &flakes, desired.mode)?;
		}
		// Home Manager merges imported packages before its default XDG tools.
		// Moving the list into home.nix otherwise changes the activation derivation.
		if new_home_list && let Some(list) = doc.find_list("home.packages")? {
			doc.lines[list.open.0].insert_str(list.open.1, "lib.mkBefore ");
			doc.ensure_args(&["lib"])?;
		}
		if let Some(source) = legacy.get(&2) {
			let incoming = crate::settings::parse(source);
			verify_generated(source, &[crate::settings::render(&incoming)], &paths[2])?;
			let mut settings = inline::conventional::load(&doc.render());
			for (key, value) in incoming.values {
				settings.values.entry(key).or_insert(value);
			}
			doc = Doc::parse(&inline::conventional::render(&doc, Some(&settings))?);
		}
		updates.insert(main.to_path_buf(), (original, doc.nested()));
	}

	if let Some(source) = legacy.get(&4) {
		let enabled = rendered_home_integration(true);
		let active = signature(source)? == signature(&enabled)?;
		verify_generated(
			source,
			&[enabled.clone(), rendered_home_integration(false)],
			&paths[4],
		)?;
		if active {
			let (original, updated) = match updates.remove(nixos_main) {
				Some(change) => change,
				None => {
					let original = fs::read_to_string(nixos_main)
						.with_context(|| format!("reading {}", nixos_main.display()))?;
					(original.clone(), original)
				}
			};
			let mut doc = Doc::parse(&updated);
			doc.set_inline_import("home-integration", &enabled, true)?;
			updates.insert(nixos_main.to_path_buf(), (original, doc.nested()));
		}
	}

	let obsolete: Vec<_> = legacy
		.into_iter()
		.map(|(index, content)| (&paths[index], content))
		.collect();
	let mut sources = BTreeSet::new();
	for source in [root, home_main, nixos_main] {
		collect_sources(source, &mut sources)?;
	}
	sources.extend(updates.keys().cloned());
	for source in sources {
		if obsolete.iter().any(|(path, _)| **path == source) {
			continue;
		}
		let (original, mut updated) = match updates.remove(&source) {
			Some(change) => change,
			None => {
				let original = fs::read_to_string(&source)?;
				(original.clone(), original)
			}
		};
		for (path, _) in &obsolete {
			if updated.contains(
				path.file_name()
					.unwrap_or_default()
					.to_string_lossy()
					.as_ref(),
			) {
				updated = replace_imports(&updated, &source, path, None)
					.with_context(|| format!("updating imports in {}", source.display()))?;
			}
		}
		if original != updated {
			updates.insert(source, (original, updated));
		}
	}

	let mut changes: Vec<_> = updates
		.into_iter()
		.map(|(path, (before, after))| crate::dendritic::FileChange {
			path,
			before: Some(before),
			after: Some(after),
		})
		.collect();
	changes.extend(
		obsolete
			.into_iter()
			.map(|(path, before)| crate::dendritic::FileChange {
				path: path.clone(),
				before: Some(before),
				after: None,
			}),
	);
	crate::dendritic::FileChange::apply_all(&changes)?;
	Ok(true)
}

fn verify_generated(source: &str, candidates: &[String], path: &Path) -> Result<()> {
	let actual = signature(source).with_context(|| format!("parsing {}", path.display()))?;
	ensure!(
		candidates
			.iter()
			.any(|candidate| signature(candidate).is_ok_and(|expected| expected == actual)),
		"{} contains unrecognised edits; originals were left in place",
		path.display()
	);
	Ok(())
}

pub(crate) fn merge_generated_flakes(
	target: &mut FlakeManifest,
	incoming: FlakeManifest,
) -> Result<bool> {
	let changed = !(incoming.modules.is_empty() && incoming.packages.is_empty());
	for (repo, input) in incoming.inputs {
		ensure!(
			!target.contains(&repo) || target.input_for(&repo) == input,
			"{repo} is wired through different inputs"
		);
		target.inputs.insert(repo, input);
	}
	for (repo, modules) in incoming.modules {
		target.modules.entry(repo).or_default().extend(modules);
	}
	for (repo, packages) in incoming.packages {
		target.packages.entry(repo).or_default().extend(packages);
	}
	Ok(changed)
}

#[cfg(test)]
mod tests {
	use super::super::{ManagedFile, ManagedFlakeFile, PackageMode};
	use super::*;

	struct Fixture(PathBuf);
	impl Fixture {
		fn new(label: &str) -> Self {
			let path =
				std::env::temp_dir().join(format!("nixbox-merge-{label}-{}", std::process::id()));
			let _ = fs::remove_dir_all(&path);
			fs::create_dir_all(&path).unwrap();
			Self(path)
		}
	}
	impl Drop for Fixture {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	fn outputs() -> FlakeManifest {
		let mut flakes = FlakeManifest::default();
		flakes.add("owner/module".into(), "homeModules.default".into());
		flakes.add_package("owner/tools".into(), "default".into());
		flakes.add_package("owner/tools".into(), "extra".into());
		flakes.inputs.insert("owner/tools".into(), "tools".into());
		flakes
	}

	#[test]
	fn preflight_follows_external_directories_and_cycles_without_writing() {
		let fixture = Fixture::new("preflight-sibling");
		let root = fixture.0.join("config");
		let sibling = fixture.0.join("shared");
		fs::create_dir(&root).unwrap();
		fs::create_dir(&sibling).unwrap();
		let home = root.join("home.nix");
		let system = root.join("configuration.nix");
		let legacy = root.join("nixbox-home-settings.nix");
		let external = sibling.join("more.nix");
		fs::write(&legacy, "{}").unwrap();
		fs::write(
			&home,
			"{ imports = [ ../shared ./nixbox-home-settings.nix ]; }",
		)
		.unwrap();
		fs::write(
			sibling.join("default.nix"),
			format!("import {}", external.display()),
		)
		.unwrap();
		fs::write(&external, "{ imports = [ ./. ]; }").unwrap();
		check_legacy_imports(&root, &home, &system).unwrap();
		let original = "{ imports = [ ./. ../config/nixbox-home-settings.nix ]; }";
		fs::write(&external, original).unwrap();
		let err = check_legacy_imports(&root, &home, &system).unwrap_err();
		assert!(err.to_string().contains("more.nix"));
		assert_eq!(fs::read_to_string(&external).unwrap(), original);
		assert_eq!(fs::read_to_string(&legacy).unwrap(), "{}");
	}

	#[test]
	fn preflight_requires_relocatable_literal_imports() {
		let fixture = Fixture::new("preflight-paths");
		let root = &fixture.0;
		let system = root.join("configuration.nix");
		let home = root.join("home.nix");
		let legacy = root.join("nixbox-system-profile.nix");
		fs::write(&legacy, "{}").unwrap();
		for reference in [
			legacy.display().to_string(),
			"\"${./.}/nixbox-system-profile.nix\"".into(),
			"./${name}/nixbox-system-profile.nix".into(),
			format!(
				"../{}/nixbox-system-profile.nix",
				root.file_name().unwrap().to_string_lossy()
			),
		] {
			fs::write(&system, format!("{{ imports = [ {reference} ]; }}")).unwrap();
			let err = check_legacy_imports(root, &home, &system).unwrap_err();
			assert!(err.to_string().contains("configuration.nix"), "{err}");
		}
		let nested = root.join("host");
		fs::create_dir(&nested).unwrap();
		fs::write(
			nested.join("default.nix"),
			"{ host.modules = [ ../nixbox-system-profile.nix ]; }",
		)
		.unwrap();
		fs::write(
			&system,
			"{ imports = [ ./host ]; } # ./nixbox-system-profile.nix",
		)
		.unwrap();
		check_legacy_imports(root, &home, &system).unwrap();
		fs::write(
			&system,
			format!("{{ imports = [ {} ]; }}", nested.display()),
		)
		.unwrap();
		assert!(check_legacy_imports(root, &home, &system).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn preflight_rejects_hidden_importers_and_symlink_aliases() {
		let fixture = Fixture::new("preflight-links");
		let root = &fixture.0;
		let home = root.join("home.nix");
		let system = root.join("configuration.nix");
		let legacy = root.join("nixbox-home-integration.nix");
		fs::write(&legacy, "{}").unwrap();
		let hidden = root.join(".hidden.nix");
		fs::write(&hidden, "{ imports = [ ./nixbox-home-integration.nix ]; }").unwrap();
		fs::write(&system, "{ imports = [ ./.hidden.nix ]; }").unwrap();
		assert!(
			check_legacy_imports(root, &home, &system)
				.unwrap_err()
				.to_string()
				.contains(".hidden.nix")
		);
		fs::remove_file(hidden).unwrap();
		std::os::unix::fs::symlink(&legacy, root.join("alias")).unwrap();
		fs::write(&system, "{ imports = [ ./alias ]; }").unwrap();
		assert!(
			check_legacy_imports(root, &home, &system)
				.unwrap_err()
				.to_string()
				.contains("alias")
		);
	}

	#[test]
	fn folding_settings_merges_nested_options_and_groups_unrelated_paths() {
		use crate::settings::{SettingValue, SettingsManifest};
		let fixture = Fixture::new("nested-settings");
		let root = &fixture.0;
		let home = root.join("home.nix");
		let legacy = root.join("nixbox-home-settings.nix");
		let mut incoming = SettingsManifest::default();
		incoming.apply(
			&["programs".into(), "git".into(), "enable".into()],
			Some(&SettingValue::Bool(true)),
		);
		fs::write(&legacy, crate::settings::render(&incoming)).unwrap();
		fs::write(
			&home,
			"{\n  imports = [ ./nixbox-home-settings.nix ];\n  programs.git = { userName = \"me\"; };\n  home.username = \"me\";\n  home.stateVersion = \"25.05\";\n}\n",
		)
		.unwrap();
		assert!(fold_inline_scope(root, &home, &root.join("configuration.nix"), true).unwrap());
		let output = fs::read_to_string(home).unwrap();
		assert!(output.contains("programs.git = {\n    userName = \"me\";\n    enable = true;"));
		assert!(output.contains("home = {\n    username = \"me\";\n    stateVersion = \"25.05\";"));
		assert!(!legacy.exists());
	}

	#[test]
	fn upgrades_both_targets_and_modes_and_preserves_outputs_on_later_writes() {
		let fixture = Fixture::new("targets");
		for home in [true, false] {
			for mode in [PackageMode::Configuration, PackageMode::Profile] {
				let dir = fixture.0.join(format!("{home}-{mode:?}"));
				fs::create_dir_all(&dir).unwrap();
				let packages = dir.join("nixbox-packages.nix");
				let legacy = dir.join("nixbox-flakes.nix");
				let main = dir.join("main.nix");
				let mut manifest = Manifest {
					mode,
					..Manifest::default()
				};
				manifest.add("fd");
				let flakes = outputs();
				fs::write(
					&packages,
					render(&manifest, &FlakeManifest::default(), home),
				)
				.unwrap();
				let option = match (home, mode) {
					(_, PackageMode::Profile) => "nixbox.packages",
					(true, _) => "home.packages",
					(false, _) => "environment.systemPackages",
				};
				fs::write(&legacy, render_legacy_flakes(&flakes, option)).unwrap();
				fs::write(
					&main,
					"{ ... }: { imports = [ ./nixbox-packages.nix ./nixbox-flakes.nix ]; }",
				)
				.unwrap();
				assert!(
					migrate_flake_file(&packages, &legacy, std::slice::from_ref(&dir), home)
						.unwrap()
				);
				assert!(!legacy.exists());
				assert_eq!(ManagedFile::new(&packages).load().unwrap().mode, mode);
				assert_eq!(
					ManagedFlakeFile::new(&packages).load().unwrap().outputs(),
					flakes.outputs()
				);
				assert_eq!(
					fs::read_to_string(&main).unwrap(),
					"{ ... }: { imports = [ ./nixbox-packages.nix ]; }"
				);
				let combined = fs::read_to_string(&packages).unwrap();
				assert!(
					!migrate_flake_file(&packages, &legacy, std::slice::from_ref(&dir), home)
						.unwrap()
				);
				assert_eq!(fs::read_to_string(&packages).unwrap(), combined);

				manifest.add("ripgrep");
				let file = ManagedFile::new(&packages);
				if home {
					file.write_home_manager(&manifest).unwrap();
				} else {
					file.write_nixos(&manifest).unwrap();
				}
				assert_eq!(
					ManagedFlakeFile::new(&packages).load().unwrap().outputs(),
					flakes.outputs()
				);
				let mut trimmed = flakes.clone();
				trimmed.remove("owner/tools");
				let file = ManagedFlakeFile::new(&packages);
				if home {
					file.write_home_manager(&trimmed, mode).unwrap();
				} else {
					file.write_nixos(&trimmed, mode).unwrap();
				}
				assert_eq!(
					ManagedFile::new(&packages).load().unwrap().packages,
					manifest.packages
				);
				assert_eq!(ManagedFile::new(&packages).load().unwrap().mode, mode);
				// A leftover legacy file after an interrupted upgrade merges once.
				fs::write(&legacy, render_legacy_flakes(&flakes, option)).unwrap();
				assert!(migrate_flake_file(&packages, &legacy, &[dir], home).unwrap());
				assert_eq!(
					ManagedFlakeFile::new(&packages).load().unwrap().outputs(),
					flakes.outputs()
				);
			}
		}
	}

	#[test]
	fn accepts_old_selectors_quoted_attributes_empty_blocks_and_missing_package_file() {
		let fixture = Fixture::new("old-syntax");
		let packages = fixture.0.join("nixbox-packages.nix");
		let legacy = fixture.0.join("nixbox-flakes.nix");
		let main = fixture.0.join("main.nix");
		fs::write(&legacy, "{ inputs, pkgs, ... }: {\n\timports = [\n\t\t# nixbox:flakes:start\n\t\t# nixbox:flakes:end\n\t];\n\thome.packages = [\n\t\t# nixbox:flake-packages:start\n\t\tinputs.\"owner/tools\".packages.${pkgs.system}.\"bun-latest\"\n\t\t# nixbox:flake-packages:end\n\t];\n}").unwrap();
		fs::write(&main, "{ ... }: { imports = [ ./nixbox-flakes.nix ]; }").unwrap();
		migrate_flake_file(&packages, &legacy, std::slice::from_ref(&fixture.0), true).unwrap();
		assert!(
			fs::read_to_string(&main)
				.unwrap()
				.contains("[ ./nixbox-packages.nix ]")
		);
		assert!(
			ManagedFlakeFile::new(&packages).load().unwrap().packages["owner/tools"]
				.contains("bun-latest")
		);
	}

	#[test]
	fn edits_only_actual_import_paths_and_keeps_each_host_wired() {
		let fixture = Fixture::new("imports");
		let packages = fixture.0.join("nixbox-packages.nix");
		let legacy = fixture.0.join("nixbox-flakes.nix");
		let nested = fixture.0.join("hosts");
		fs::create_dir_all(&nested).unwrap();
		let main = nested.join("host.nix");
		fs::write(&legacy, render_legacy_flakes(&outputs(), "home.packages")).unwrap();
		let raw = "{ ... }: {\n\t# keep ./nixbox-flakes.nix\n\tx = \"../nixbox-flakes.nix\";\n\timports = [ ../nixbox-flakes.nix ../nixbox-flakes.nix.bak ] ++ [ ../nixbox-packages.nix ];\n\tother.imports = [ ../nixbox-flakes.nix ];\n}";
		fs::write(&main, raw).unwrap();
		migrate_flake_file(&packages, &legacy, std::slice::from_ref(&fixture.0), true).unwrap();
		let updated = fs::read_to_string(&main).unwrap();
		assert!(updated.contains("# keep ./nixbox-flakes.nix"));
		assert!(updated.contains("x = \"../nixbox-flakes.nix\";"));
		assert!(
			updated
				.contains("imports = [ ../nixbox-flakes.nix.bak ] ++ [ ../nixbox-packages.nix ];")
		);
		assert!(updated.contains("other.imports = [ ../nixbox-packages.nix ];"));
	}

	#[test]
	fn relative_configuration_paths_work_before_the_package_file_exists() {
		let fixture = Fixture::new("relative-config");
		let legacy = fixture.0.join("nixbox-flakes.nix");
		let main = fixture.0.join("main.nix");
		fs::write(&legacy, render_legacy_flakes(&outputs(), "home.packages")).unwrap();
		fs::write(
			&main,
			"{ ... }: { imports = [ ./nixbox-flakes.nix ./nixbox-packages.nix ]; }",
		)
		.unwrap();
		let relative = PathBuf::from(pathdiff_relative(
			&legacy,
			&std::env::current_dir().unwrap(),
		))
		.with_file_name("nixbox-packages.nix");
		migrate_flake_file(&relative, &legacy, std::slice::from_ref(&fixture.0), true).unwrap();
		assert_eq!(
			fs::read_to_string(&main).unwrap(),
			"{ ... }: { imports = [ ./nixbox-packages.nix ]; }"
		);
		assert!(relative.exists());
	}

	#[test]
	fn updates_an_overridden_entry_file_outside_the_configuration_root() {
		let fixture = Fixture::new("override");
		let root = fixture.0.join("config");
		fs::create_dir_all(&root).unwrap();
		let packages = root.join("nixbox-packages.nix");
		let legacy = root.join("nixbox-flakes.nix");
		let main = fixture.0.join("external.nix");
		fs::write(&legacy, render_legacy_flakes(&outputs(), "home.packages")).unwrap();
		fs::write(
			&main,
			format!("{{ ... }}: {{ imports = [ {} ]; }}", legacy.display()),
		)
		.unwrap();
		migrate_flake_file(&packages, &legacy, &[root, main.clone()], true).unwrap();
		assert_eq!(
			fs::read_to_string(&main).unwrap(),
			"{ ... }: { imports = [ ./config/nixbox-packages.nix ]; }"
		);
	}

	#[cfg(unix)]
	#[test]
	fn an_import_write_failure_restores_the_package_file_and_keeps_the_legacy_file() {
		use std::os::unix::fs::PermissionsExt;
		let fixture = Fixture::new("rollback");
		let packages = fixture.0.join("nixbox-packages.nix");
		let legacy = fixture.0.join("nixbox-flakes.nix");
		let locked = fixture.0.join("locked");
		fs::create_dir_all(&locked).unwrap();
		let main = locked.join("main.nix");
		let original = render(&Manifest::default(), &FlakeManifest::default(), true);
		let old = render_legacy_flakes(&outputs(), "home.packages");
		let entry = "{ ... }: { imports = [ ../nixbox-flakes.nix ]; }";
		fs::write(&packages, &original).unwrap();
		fs::write(&legacy, &old).unwrap();
		fs::write(&main, entry).unwrap();
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
		// Root ignores directory permissions; keep the test meaningful when
		// a downstream builder happens to run the test suite as root.
		if fs::write(locked.join("probe"), "").is_ok() {
			fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
			return;
		}
		let result = migrate_flake_file(&packages, &legacy, std::slice::from_ref(&fixture.0), true);
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
		assert!(result.is_err());
		assert_eq!(fs::read_to_string(&packages).unwrap(), original);
		assert_eq!(fs::read_to_string(&legacy).unwrap(), old);
		assert_eq!(fs::read_to_string(&main).unwrap(), entry);
	}

	#[test]
	fn unknown_generated_content_or_unsupported_imports_leave_all_files_untouched() {
		let fixture = Fixture::new("refuse");
		let packages = fixture.0.join("nixbox-packages.nix");
		let legacy = fixture.0.join("nixbox-flakes.nix");
		let main = fixture.0.join("main.nix");
		let package_source = render(&Manifest::default(), &FlakeManifest::default(), true);
		let legacy_source = render_legacy_flakes(&outputs(), "home.packages");
		for (package_source, legacy_source, main_source) in [
			(
				package_source.clone(),
				legacy_source.replace("\n}", "\n custom = true;\n}"),
				"{ ... }: { imports = [ ./nixbox-flakes.nix ]; }",
			),
			(
				package_source.replace("\n}", "\n custom = true;\n}"),
				legacy_source.clone(),
				"{ ... }: { imports = [ ./nixbox-flakes.nix ]; }",
			),
			(
				package_source.clone(),
				legacy_source.replace("# nixbox:flake-packages:start", "# missing marker"),
				"{ ... }: { imports = [ ./nixbox-flakes.nix ]; }",
			),
			(
				package_source.clone(),
				legacy_source.replace("# nixbox:flake-packages:end", "# missing marker"),
				"{ ... }: { imports = [ ./nixbox-flakes.nix ]; }",
			),
			(
				package_source.clone(),
				legacy_source.clone(),
				"{ ... }: { imports = [ ./some-${\"directory\"}/nixbox-flakes.nix ]; }",
			),
			(
				package_source.clone(),
				legacy_source.clone(),
				"{ ... }: { imports = [ \"/somewhere/nixbox-flakes.nix\" ]; }",
			),
			(
				package_source,
				legacy_source,
				"{ ... }: import ./nixbox-flakes.nix",
			),
		] {
			fs::write(&packages, &package_source).unwrap();
			fs::write(&legacy, &legacy_source).unwrap();
			fs::write(&main, main_source).unwrap();
			assert!(
				migrate_flake_file(&packages, &legacy, std::slice::from_ref(&fixture.0), true)
					.is_err()
			);
			assert_eq!(fs::read_to_string(&packages).unwrap(), package_source);
			assert_eq!(fs::read_to_string(&legacy).unwrap(), legacy_source);
			assert_eq!(fs::read_to_string(&main).unwrap(), main_source);
		}
	}
}
