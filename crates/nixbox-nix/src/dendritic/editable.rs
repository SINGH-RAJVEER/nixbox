use super::*;
use crate::inline::{self, Doc};

/// An attribute in an existing flake-parts source. Resolve the binding again
/// for every read or edit because source ranges change when users edit it.
#[derive(Clone, Debug)]
pub struct EditableModule {
	path: PathBuf,
	binding: Vec<String>,
	root_flake: bool,
}

impl EditableModule {
	pub fn path(&self) -> &Path {
		&self.path
	}

	fn expression(&self, source: &str) -> Result<SyntaxNode> {
		let mut entries = Vec::new();
		bindings(source_module(source, self.root_flake)?, &[], &mut entries);
		let mut values = entries
			.into_iter()
			.filter(|(path, _)| path == &self.binding);
		let (_, value) = values
			.next()
			.context("classed module binding disappeared")?;
		ensure!(
			values.next().is_none(),
			"classed module binding is ambiguous"
		);
		Ok(value)
	}

	pub(crate) fn read(&self) -> Result<Doc> {
		let source = fs::read_to_string(&self.path)?;
		Ok(Doc::parse(&self.expression(&source)?.to_string()))
	}

	pub(crate) fn edit(
		&self,
		needs_inputs: bool,
		edit: impl FnOnce(&mut Doc) -> Result<()>,
	) -> Result<()> {
		let before = fs::read_to_string(&self.path)?;
		let after = self.updated_source(&before, needs_inputs, edit)?;
		if before == after {
			return Ok(());
		}
		FileChange::apply_all(&[FileChange {
			path: self.path.clone(),
			before: Some(before),
			after: Some(after),
		}])
	}

	pub fn write_profile_mode(
		&self,
		home: bool,
		desired: &crate::Manifest,
		integration: Option<(&Self, bool)>,
		style: &NixFormat,
	) -> Result<()> {
		let before = fs::read_to_string(&self.path)?;
		let mut after = self.updated_source(&before, false, |doc| {
			inline::edit_packages(doc, home, desired, style)
		})?;
		let mut changes = Vec::new();
		if let Some((system, enabled)) = integration {
			let edit = |doc: &mut Doc| {
				doc.set_inline_import(
					"home-integration",
					&crate::format::format(
						&crate::manifest::rendered_home_integration(true),
						style,
					),
					enabled,
				)
			};
			if system.path == self.path {
				after = system.updated_source(&after, false, edit)?;
			} else {
				let original = fs::read_to_string(&system.path)?;
				let updated = system.updated_source(&original, false, edit)?;
				if original != updated {
					changes.push(FileChange {
						path: system.path.clone(),
						before: Some(original),
						after: Some(updated),
					});
				}
			}
		}
		if before != after {
			changes.push(FileChange {
				path: self.path.clone(),
				before: Some(before),
				after: Some(after),
			});
		}
		FileChange::apply_all(&changes)
	}

	pub(crate) fn updated_source(
		&self,
		source: &str,
		needs_inputs: bool,
		edit: impl FnOnce(&mut Doc) -> Result<()>,
	) -> Result<String> {
		let expression = self.expression(source)?;
		let mut doc = Doc::parse(&expression.to_string());
		inline::validate_module(&doc)?;
		// Inputs in a classed module come from the enclosing flake-parts
		// module. Requesting inputs as a NixOS module argument can recurse
		// during import resolution.
		doc.use_lexical_inputs();
		edit(&mut doc)?;
		let mut text = doc.render();
		if !expression.to_string().ends_with('\n') && text.ends_with('\n') {
			text.pop();
		}
		let mut source = source.to_owned();
		source.replace_range(
			std::ops::Range::<usize>::from(expression.text_range()),
			&text,
		);
		if needs_inputs && !self.root_flake {
			let mut outer = Doc::parse(&source);
			outer.ensure_args(&["inputs"])?;
			source = outer.render();
		}
		parsed(&source)?;
		Ok(source)
	}
}

fn source_module(source: &str, root_flake: bool) -> Result<SyntaxNode> {
	if root_flake {
		root_module(source)?.context("root module disappeared")
	} else {
		parsed(source)
	}
}

impl Layout {
	/// Choose one existing, exclusively connected classed module. Ambiguous
	/// or shared contributions are kept available for scanning.
	pub fn editable_module(&self, home: bool) -> Result<Option<EditableModule>> {
		if (self.standalone && !home) || (home && !self.standalone && self.home_user.is_none()) {
			return Ok(None);
		}
		let host_path = vec![
			"flake".into(),
			"modules".into(),
			(if self.standalone {
				"homeManager"
			} else {
				"nixos"
			})
			.into(),
			self.host_module.clone(),
		];
		let mut target = host_path.clone();
		if home && !self.standalone {
			target.extend([
				"home-manager".into(),
				"users".into(),
				self.require_home()?.into(),
			]);
		}

		let mut definitions = Vec::new();
		for file in &self.files {
			let source = fs::read_to_string(file)?;
			let root_flake = *file == self.root.join("flake.nix");
			let mut entries = Vec::new();
			bindings(source_module(&source, root_flake)?, &[], &mut entries);
			for (key, value) in entries {
				definitions.push((file.clone(), root_flake, key, value));
			}
		}
		if home && !self.standalone {
			let mut candidates = definitions.iter().filter(|(_, _, path, _)| path == &target);
			let Some((_, _, _, value)) = candidates.next() else {
				return Ok(None);
			};
			if candidates.next().is_some() {
				return Ok(None);
			}
			if let Some(reference) = select(value.clone()) {
				if reference.len() != 5
					|| !matches_path(
						&reference[..4],
						&["config", "flake", "modules", "homeManager"],
					) {
					return Ok(None);
				}
				target = reference[1..].to_vec();
			}
		}
		let mut matches = definitions.iter().filter(|(_, _, path, _)| path == &target);
		let Some((file, root_flake, _, value)) = matches.next() else {
			return Ok(None);
		};
		if matches.next().is_some()
			|| inline::validate_module(&Doc::parse(&value.to_string())).is_err()
		{
			return Ok(None);
		}
		let owner = if target.len() > host_path.len() {
			&host_path
		} else {
			&target
		};
		let shared = self.shared_sources(home)?;
		for (file, _, key, value) in &definitions {
			if key != owner {
				continue;
			}
			let source = fs::read_to_string(file)?;
			let line = source[..usize::from(value.text_range().start())]
				.bytes()
				.filter(|byte| *byte == b'\n')
				.count();
			if shared.contains(&(file.strip_prefix(&self.root)?.display().to_string(), line)) {
				return Ok(None);
			}
		}
		if owner == &host_path && home && !self.standalone {
			// An embedded user body is shared if several output names reuse
			// the same host class, even if the user has no classed reference.
			let discovery = Self::inspect(&self.root)?.context("layout disappeared")?;
			if discovery
				.hosts
				.iter()
				.any(|host| host.output != self.host && host.module == self.host_module)
			{
				return Ok(None);
			}
		}
		Ok(Some(EditableModule {
			path: file.clone(),
			binding: target,
			root_flake: *root_flake,
		}))
	}
}

impl Layout {
	/// Resolve an existing generator-owned input set in the import tree.
	pub fn generated_input_source(
		root: &Path,
	) -> Result<Option<(PathBuf, std::ops::Range<usize>)>> {
		let Some(discovery) = Self::inspect(root)? else {
			return Ok(None);
		};
		if !discovery.generated_inputs {
			return Ok(None);
		}
		let mut candidates = Vec::new();
		for file in &discovery.files {
			if *file == root.join("flake.nix") || *file == discovery.tree.join("nixbox/inputs.nix")
			{
				continue;
			}
			let source = fs::read_to_string(file)?;
			let mut entries = Vec::new();
			bindings(parsed(&source)?, &[], &mut entries);
			for (key, expression) in entries {
				if key == ["flake-file", "inputs"] && expression.kind() == Kind::NODE_ATTR_SET {
					candidates.push((file.clone(), expression.text_range().into()));
				}
			}
		}
		ensure!(
			candidates.len() == 1,
			"flake-file needs a unique existing literal flake-file.inputs set for in-place input edits"
		);
		Ok(candidates.pop())
	}
}
