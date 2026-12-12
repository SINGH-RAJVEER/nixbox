use super::*;
use crate::dendritic::FileChange;

const LEGACY_HEADER: &str = "# Managed by nixbox. Do not edit by hand.\n# nixbox:generated-inputs ";

#[derive(serde::Deserialize)]
struct LegacyInput {
	repo: String,
	follows: bool,
}

pub(crate) fn plan_legacy_adoption(root: &Path, path: &Path) -> Result<Option<FileChange>> {
	let before = match fs::read_to_string(path) {
		Ok(before) => before,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(err.into()),
	};
	let encoded = before
		.strip_prefix(LEGACY_HEADER)
		.context("legacy flake-file input module has no ownership marker")?;
	let (metadata, body) = encoded
		.split_once('\n')
		.context("missing legacy input module body")?;
	let legacy: BTreeMap<String, LegacyInput> = serde_json::from_str(metadata)?;
	let mut expected = String::from("{ ... }:\n{\n\tflake-file.inputs = {\n");
	for (name, input) in &legacy {
		let name = attr_name(name);
		expected.push_str(&format!(
			"\t\t{name}.url = {};\n",
			serde_json::to_string(&format!("github:{}", input.repo))?
		));
		if input.follows {
			expected.push_str(&format!(
				"\t\t{name}.inputs.nixpkgs.follows = \"nixpkgs\";\n"
			));
		}
	}
	expected.push_str("\t};\n}\n");
	anyhow::ensure!(
		expected == body,
		"legacy flake-file input module has been edited manually"
	);
	let (destination, range) = crate::dendritic::Layout::generated_input_source(root)?
		.context("no existing flake-file.inputs set for legacy inputs")?;
	let source = fs::read_to_string(&destination)?;
	let mut synthetic = wrap_inputs(
		source
			.get(range.clone())
			.context("flake-file inputs changed during preview")?,
	);
	for (name, input) in legacy {
		let inputs = RootInputs::parse(&synthetic).context("unsupported flake-file.inputs set")?;
		let name = attr_name(&name);
		anyhow::ensure!(
			!inputs.entries.iter().any(|entry| entry.name == name),
			"legacy input {name} already exists in {}",
			destination.display()
		);
		synthetic = inputs.insert(&synthetic, &name, &input.repo, input.follows);
	}
	let mut after = source.clone();
	after.replace_range(range, unwrap_inputs(&synthetic)?);
	Ok(Some(FileChange {
		path: destination,
		before: Some(source),
		after: Some(after),
	}))
}

const INPUTS_PREFIX: &str = "{ inputs = ";

fn wrap_inputs(value: &str) -> String {
	format!("{INPUTS_PREFIX}{value}; }}")
}

fn unwrap_inputs(source: &str) -> Result<&str> {
	source
		.strip_prefix(INPUTS_PREFIX)
		.and_then(|source| source.strip_suffix("; }"))
		.context("could not recover updated flake-file.inputs set")
}

/// Edit the existing generator input set, then regenerate the existing root
/// flake. The generated flake and lock are restored if regeneration fails.
pub(super) fn change(
	flake: &Path,
	name: &str,
	value: Option<(&str, bool)>,
) -> Result<Option<bool>> {
	let root = flake.parent().context("flake has no directory")?;
	let Some((path, range)) = crate::dendritic::Layout::generated_input_source(root)? else {
		return Ok(None);
	};
	let before = fs::read_to_string(&path)?;
	let synthetic = wrap_inputs(
		before
			.get(range.clone())
			.context("flake-file inputs changed during editing")?,
	);
	let inputs = RootInputs::parse(&synthetic).context("unsupported flake-file.inputs set")?;
	let updated = if let Some((repo, follows)) = value {
		inputs.insert(&synthetic, name, repo, follows)
	} else {
		let mut entries: Vec<_> = inputs
			.entries
			.iter()
			.filter(|entry| entry.name == name)
			.collect();
		if entries.is_empty() {
			return Ok(Some(false));
		}
		entries.sort_by_key(|entry| std::cmp::Reverse(entry.start));
		let mut source = synthetic;
		for entry in entries {
			let (start, end) = removal_span(&source, entry.start, entry.end);
			source.replace_range(start..end, "");
		}
		source
	};
	let mut after = before.clone();
	after.replace_range(range, unwrap_inputs(&updated)?);
	let old_flake = fs::read(flake)?;
	let lock = root.join("flake.lock");
	let old_lock = fs::read(&lock).ok();
	crate::dendritic::FileChange::apply_all(&[crate::dendritic::FileChange {
		path: path.clone(),
		before: Some(before.clone()),
		after: Some(after.clone()),
	}])?;
	let result = (|| {
		let output = std::process::Command::new("nix")
			.current_dir(root)
			.args(["run", &format!("path:{}#write-flake", root.display())])
			.output()
			.context("running flake-file's write-flake app")?;
		anyhow::ensure!(
			output.status.success(),
			"write-flake failed: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		let source = fs::read_to_string(flake)?;
		let actual =
			RootInputs::parse(&source).context("write-flake produced unsupported inputs")?;
		if let Some((repo, _)) = value {
			anyhow::ensure!(
				actual.name_for_repo(repo) == Some(name),
				"write-flake did not declare {name}"
			);
		} else {
			anyhow::ensure!(
				!actual.entries.iter().any(|entry| entry.name == name),
				"input {name} is still declared in another flake-file module"
			);
		}
		Ok(())
	})();
	if let Err(error) = result {
		if fs::read_to_string(&path)? == after {
			fs::write(&path, before)?;
		}
		fs::write(flake, old_flake)?;
		if let Some(bytes) = old_lock {
			fs::write(lock, bytes)?;
		} else if lock.exists() {
			fs::remove_file(lock)?;
		}
		return Err(error);
	}
	Ok(Some(true))
}
