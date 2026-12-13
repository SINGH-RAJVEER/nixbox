//! Read-only mapping and evaluation for an in-place configuration migration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rnix::SyntaxNode;
use rnix::ast::{self, HasEntry, InterpolPart, UnaryOpKind};
use rowan::ast::AstNode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::time::timeout;

use crate::build::find_in_nix_profiles;
use crate::dendritic::FileChange;
use crate::options::{Attempt, OptionKind, OptionSource, RawType};
use crate::settings::{OptionPath, SettingValue, option_path_display};

const EXPRESSION: &str = include_str!("config_migration.nix");
const QUERY_ENV: &str = "NIXBOX_MIGRATION_QUERY";

/// Top-level keys the module system reads itself rather than as options.
const MODULE_KEYS: [&str; 7] = [
	"_class",
	"_file",
	"key",
	"disabledModules",
	"meta",
	"freeformType",
	"options",
];

/// Names every Nix expression can see without binding them. A bare name in a
/// `with pkgs;` list resolves to one of these before it reaches `pkgs`.
const GLOBALS: [&str; 18] = [
	"abort",
	"baseNameOf",
	"builtins",
	"derivation",
	"dirOf",
	"false",
	"fetchGit",
	"fetchMercurial",
	"fetchTarball",
	"fetchTree",
	"import",
	"isNull",
	"map",
	"null",
	"placeholder",
	"removeAttrs",
	"throw",
	"toString",
];

/// The main module, mapped into definitions.
#[derive(Debug, Clone)]
pub struct Module {
	let_names: BTreeSet<String>,
	param_names: BTreeSet<String>,
	imports: bool,
	/// Entries kept whole: module keys, `inherit`, and dynamic attributes.
	verbatim: Vec<Verbatim>,
	definitions: Vec<Definition>,
}

#[derive(Debug, Clone)]
struct Verbatim {
	label: String,
	line: usize,
}

/// One value the main module defines.
#[derive(Debug, Clone)]
struct Definition {
	path: OptionPath,
	/// The value, when it is a literal nixbox can write.
	literal: Option<SettingValue>,
	/// Set for the target's package list when its shape is understood.
	packages: Option<PackageSplit>,
	line: usize,
}

#[derive(Debug, Clone)]
struct PackageSplit {
	/// Attribute paths under `pkgs` the package module can declare.
	moved: Vec<String>,
	/// Every other item, verbatim.
	kept: Vec<String>,
}

/// Where one definition ends up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Destination {
	Settings,
	Packages,
	Custom,
	/// Stays in the main file: its imports.
	Main,
}

/// One node of the migration tree.
#[derive(Debug, Clone, Serialize)]
pub struct PlannedEntry {
	/// The attribute path, as Nix spells it.
	pub path: String,
	pub segments: OptionPath,
	/// A package name or a written value, when one applies.
	pub detail: Option<String>,
	pub destination: Destination,
	/// Why the expression stays under manual control.
	pub reason: Option<String>,
	pub line: usize,
	/// The path whose evaluated value `--verify` compares: the owning
	/// option, or the definition itself when no option owns it.
	pub checked: Option<OptionPath>,
}

/// A previewed migration. Applying it writes exactly `changes`.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
	pub main_file: PathBuf,
	pub entries: Vec<PlannedEntry>,
	pub changes: Vec<FileChange>,
	/// Modules the nesting pass reaches but cannot rewrite.
	pub unnested: Vec<Unnested>,
}

impl Plan {
	/// Every path `--verify` compares, once each.
	#[must_use]
	pub fn checked_paths(&self) -> Vec<OptionPath> {
		let paths: BTreeSet<OptionPath> = self
			.entries
			.iter()
			.filter_map(|entry| entry.checked.clone())
			.collect();
		paths.into_iter().collect()
	}
}

/// The option that owns a path, from the evaluated configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionOwner {
	/// How many leading segments of the path name the option.
	pub length: usize,
	pub kind: OptionKind,
	pub type_description: String,
	/// Files under the configuration root, other than the main file, that
	/// define the option.
	pub other_files: Vec<String>,
	/// True when a module outside the configuration also defines it.
	pub upstream: bool,
	pub read_only: bool,
}

/// The owner of every path the main module defines; `None` for paths that
/// no option owns.
pub type Schema = BTreeMap<OptionPath, Option<OptionOwner>>;

/// Which evaluated configuration to ask.
#[derive(Debug, Clone)]
pub struct MigrationQuery {
	pub root: PathBuf,
	pub source: OptionSource,
	pub host: String,
	pub user: String,
}

impl Module {
	/// Reads and maps `main_file`. `home` selects the package list
	/// (`home.packages` or `environment.systemPackages`).
	pub fn read(main_file: &Path, home: bool) -> Result<Self> {
		let source = fs::read_to_string(main_file)
			.with_context(|| format!("reading {}", main_file.display()))?;
		Self::parse(&source, home).with_context(|| format!("mapping {}", main_file.display()))
	}

	pub fn parse(source: &str, home: bool) -> Result<Self> {
		let parsed = rnix::Root::parse(source);
		ensure!(
			parsed.errors().is_empty(),
			"invalid Nix syntax: {:?}",
			parsed.errors()
		);
		let expr = parsed.tree().expr().context("the file is empty")?;
		let mut param_names = BTreeSet::new();
		let body = match expr {
			ast::Expr::Lambda(lambda) => {
				let param = lambda.param().context("module function has no argument")?;
				match &param {
					ast::Param::Pattern(pattern) => {
						for entry in pattern.pat_entries() {
							if let Some(name) = entry.ident().and_then(|ident| ident_text(&ident)) {
								param_names.insert(name);
							}
						}
						if let Some(name) = pattern
							.pat_bind()
							.and_then(|bind| bind.ident())
							.and_then(|ident| ident_text(&ident))
						{
							param_names.insert(name);
						}
					}
					ast::Param::IdentParam(ident) => {
						if let Some(name) = ident.ident().and_then(|ident| ident_text(&ident)) {
							param_names.insert(name);
						}
					}
				}
				lambda.body().context("module function has no body")?
			}
			other => other,
		};
		let body = unparen(body);
		let (let_names, body) = match body {
			ast::Expr::LetIn(let_in) => {
				let mut names = BTreeSet::new();
				for binding in let_in.attrpath_values() {
					if let Some(name) = binding
						.attrpath()
						.and_then(|path| static_path(&path))
						.and_then(|path| path.into_iter().next())
					{
						names.insert(name);
					}
				}
				for inherit in let_in.inherits() {
					for attr in inherit.attrs() {
						if let Some(name) = attr_text(&attr) {
							names.insert(name);
						}
					}
				}
				let body = let_in.body().context("let without a body")?;
				(names, unparen(body))
			}
			other => (BTreeSet::new(), other),
		};
		let ast::Expr::AttrSet(set) = body else {
			bail!(
				"the module does not end in an attribute set; only `{{ ... }}: {{ ... }}` and `{{ ... }}: let ... in {{ ... }}` modules can be migrated"
			);
		};
		ensure!(
			set.rec_token().is_none(),
			"the module body is a recursive attribute set, whose bindings refer to each other; migrate it by hand"
		);
		let mut module = Self {
			let_names,
			param_names,
			imports: false,
			verbatim: Vec::new(),
			definitions: Vec::new(),
		};
		module.collect(source, &set, home);
		Ok(module)
	}

	fn scope(&self) -> BTreeSet<String> {
		self.param_names.union(&self.let_names).cloned().collect()
	}

	fn collect(&mut self, source: &str, set: &ast::AttrSet, home: bool) {
		let full_form = set.attrpath_values().any(|binding| {
			binding
				.attrpath()
				.and_then(|path| static_path(&path))
				.and_then(|path| path.into_iter().next())
				.is_some_and(|first| first == "config" || first == "options")
		});
		for entry in set.entries() {
			let line = line_of(source, entry.syntax());
			let binding = match entry {
				ast::Entry::Inherit(_) => {
					self.verbatim.push(Verbatim {
						label: "inherit".into(),

						line,
					});
					continue;
				}
				ast::Entry::AttrpathValue(binding) => binding,
			};
			let (Some(path), Some(value)) = (
				binding.attrpath().and_then(|path| static_path(&path)),
				binding.value(),
			) else {
				self.verbatim.push(Verbatim {
					label: binding
						.attrpath()
						.map_or_else(|| "?".into(), |path| path.syntax().to_string()),

					line,
				});
				continue;
			};
			let first = path[0].as_str();
			if path.len() == 1 && first == "imports" {
				self.imports = true;
				continue;
			}
			if full_form && first == "config" {
				if path.len() == 1 && !flattenable(&value) {
					self.verbatim.push(Verbatim {
						label: "config".into(),

						line,
					});
				} else {
					self.walk(path[1..].to_vec(), value, line, home);
				}
				continue;
			}
			if MODULE_KEYS.contains(&first) {
				self.verbatim.push(Verbatim {
					label: option_path_display(&path),

					line,
				});
				continue;
			}
			self.walk(path, value, line, home);
		}
	}

	fn walk(&mut self, path: OptionPath, value: ast::Expr, line: usize, home: bool) {
		if let ast::Expr::AttrSet(set) = unparen(value.clone())
			&& flattenable(&value)
		{
			let source = set.syntax().text().to_string();
			let offset = usize::from(set.syntax().text_range().start());
			for binding in set.attrpath_values() {
				let (Some(sub), Some(inner)) = (
					binding.attrpath().and_then(|path| static_path(&path)),
					binding.value(),
				) else {
					continue;
				};
				let relative = usize::from(binding.syntax().text_range().start()) - offset;
				let nested_line = line + source[..relative.min(source.len())].matches('\n').count();
				let mut full = path.clone();
				full.extend(sub);
				self.walk(full, inner, nested_line, home);
			}
			return;
		}
		let package_path: [&str; 2] = if home {
			["home", "packages"]
		} else {
			["environment", "systemPackages"]
		};
		let packages = (path == package_path || path == ["nixbox", "packages"])
			.then(|| self.split_packages(&value))
			.flatten();
		let scope = self.scope();
		self.definitions.push(Definition {
			literal: literal(&value, &scope),

			path,
			packages,

			line,
		});
	}

	fn split_packages(&self, value: &ast::Expr) -> Option<PackageSplit> {
		if self.let_names.contains("pkgs") || !self.param_names.contains("pkgs") {
			return None;
		}
		let (with_pkgs, list) = match unparen(value.clone()) {
			ast::Expr::List(list) => (false, list),
			ast::Expr::Apply(call) if call.lambda()?.to_string() == "lib.mkBefore" => {
				let ast::Expr::List(list) = call.argument()? else {
					return None;
				};
				(false, list)
			}
			ast::Expr::With(with) => {
				let namespace = with.namespace().map(unparen)?;
				let ast::Expr::Ident(ident) = namespace else {
					return None;
				};
				if ident_text(&ident).as_deref() != Some("pkgs") {
					return None;
				}
				let ast::Expr::List(list) = unparen(with.body()?) else {
					return None;
				};
				(true, list)
			}
			_ => return None,
		};
		let scope = self.scope();
		let mut split = PackageSplit {
			moved: Vec::new(),
			kept: Vec::new(),
		};
		for item in list.items() {
			match package_name(&item, with_pkgs, &scope) {
				Some(name) => split.moved.push(name),
				None => split.kept.push(item.syntax().to_string()),
			}
		}
		Some(split)
	}

	/// Every attribute path the module defines, for the schema query.
	#[must_use]
	pub fn paths(&self) -> Vec<OptionPath> {
		self.definitions
			.iter()
			.map(|definition| definition.path.clone())
			.collect()
	}
}

/// Asks the evaluated configuration which option owns each path.
/// `main_file` is relative to the configuration root.
pub async fn fetch_schema(
	query: &MigrationQuery,
	main_file: &Path,
	paths: Vec<OptionPath>,
	limit: Duration,
) -> Result<Schema> {
	#[derive(Deserialize)]
	struct Raw {
		root: String,
		paths: Vec<RawPath>,
	}
	#[derive(Deserialize)]
	#[serde(rename_all = "camelCase")]
	struct RawPath {
		path: OptionPath,
		option: Option<usize>,
		#[serde(rename = "type")]
		kind: Option<Attempt<RawType>>,
		files: Option<Attempt<Vec<String>>>,
		#[serde(default)]
		read_only: bool,
	}

	let output = evaluate(
		json!({
			"mode": "schema",
			"root": query.root,
			"source": query.source.as_str(),
			"host": query.host,
			"user": query.user,
			"paths": paths,
		}),
		limit,
	)
	.await?;
	let raw: Raw = serde_json::from_slice(&output).context("parsing the option schema")?;
	let root = format!("{}/", raw.root.trim_end_matches('/'));
	let main_file = main_file.to_string_lossy().into_owned();
	// Each path's defining files under the root, with repeats, and whether a
	// module outside the root also defines it.
	let located: Vec<(RawPath, Vec<String>, bool)> = raw
		.paths
		.into_iter()
		.map(|mut entry| {
			let files = entry.files.take().and_then(Attempt::ok).unwrap_or_default();
			let upstream = files.iter().any(|file| !file.starts_with(&root));
			let local = files
				.iter()
				.filter_map(|file| file.strip_prefix(&root).map(str::to_string))
				.collect();
			(entry, local, upstream)
		})
		.collect();
	let alias = alias(
		&main_file,
		located
			.iter()
			.filter(|(entry, _, _)| entry.option.is_some())
			.map(|(_, local, _)| local.as_slice()),
	);
	Ok(located
		.into_iter()
		.map(|(entry, local, upstream)| {
			let owner = entry.option.map(|length| {
				let (kind, type_description) = match entry.kind.and_then(Attempt::ok) {
					Some(raw) => (raw.kind(), raw.description.clone()),
					None => (OptionKind::Other("unknown".into()), "unknown".into()),
				};
				OptionOwner {
					length,
					kind,
					type_description,
					other_files: other_files(&main_file, alias.as_deref(), &local),
					upstream,
					read_only: entry.read_only,
				}
			});
			(entry.path, owner)
		})
		.collect())
}

/// The file Nix names for the main file's definitions when it names the main
/// file nowhere. `home-manager.users.<name> = import ./home.nix;` hands the
/// module over as a value, so its definitions are attributed to the file that
/// imports it. That file must appear for every option the main file defines,
/// and must be the only one that does.
fn alias<'a>(main_file: &str, owned: impl Iterator<Item = &'a [String]>) -> Option<String> {
	let mut common: Option<BTreeSet<&str>> = None;
	for files in owned {
		if files.iter().any(|file| file == main_file) {
			return None;
		}
		let here: BTreeSet<&str> = files.iter().map(String::as_str).collect();
		common = Some(match common {
			Some(common) => common.intersection(&here).copied().collect(),
			None => here,
		});
	}
	let mut only = common?.into_iter();
	match (only.next(), only.next()) {
		(Some(file), None) => Some(file.to_string()),
		_ => None,
	}
}

/// Files other than the main file that define an option. Under an alias, one
/// of the alias's definitions is the main file's own.
fn other_files(main_file: &str, alias: Option<&str>, local: &[String]) -> Vec<String> {
	let mut rest: Vec<&String> = local.iter().filter(|file| *file != main_file).collect();
	if let Some(alias) = alias
		&& let Some(index) = rest.iter().position(|file| *file == alias)
	{
		rest.remove(index);
	}
	let distinct: BTreeSet<String> = rest.into_iter().cloned().collect();
	distinct.into_iter().collect()
}

/// What a target builds, for comparing a configuration with its migrated
/// copy.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Build {
	pub drv: String,
	pub packages: Vec<BuiltPackage>,
	pub values: Vec<BuiltValue>,
}

/// One package the target installs.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BuiltPackage {
	pub name: String,
	/// The store path, or `None` when it failed to evaluate.
	pub out: Option<String>,
}

impl BuiltPackage {
	/// What identifies the package: its store path, or its name when that
	/// failed to evaluate.
	#[must_use]
	pub fn key(&self) -> String {
		self.out
			.clone()
			.unwrap_or_else(|| format!("name:{}", self.name))
	}
}

/// The evaluated value at one path.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BuiltValue {
	pub path: OptionPath,
	pub value: Evaluated,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Evaluated {
	/// The value as JSON text.
	Ok {
		ok: String,
	},
	Missing {
		missing: bool,
	},
	Failed {
		failed: bool,
	},
}

impl Evaluated {
	/// Whether the value can be compared: it evaluated and holds no
	/// function.
	#[must_use]
	pub fn comparable(&self) -> bool {
		match self {
			Evaluated::Ok { ok } => !ok.contains(r#""_nixbox":"function""#),
			Evaluated::Missing { .. } => true,
			Evaluated::Failed { .. } => false,
		}
	}
}

/// Evaluates what `query` builds.
pub async fn fetch_build(
	query: &MigrationQuery,
	paths: &[OptionPath],
	limit: Duration,
) -> Result<Build> {
	let output = evaluate(
		json!({
			"mode": "verify",
			"paths": paths,
			"root": query.root,
			"source": query.source.as_str(),
			"host": query.host,
			"user": query.user,
		}),
		limit,
	)
	.await?;
	serde_json::from_slice(&output).context("parsing the evaluated build")
}

async fn evaluate(request: serde_json::Value, limit: Duration) -> Result<Vec<u8>> {
	let nix = find_in_nix_profiles("nix").unwrap_or_else(|| PathBuf::from("nix"));
	let command = Command::new(nix)
		.args(["eval", "--impure", "--json", "--expr", EXPRESSION])
		.env(QUERY_ENV, request.to_string())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.output();
	let output = timeout(limit, command)
		.await
		.context("timed out evaluating the configuration")??;
	if !output.status.success() {
		bail!(
			"evaluating the configuration failed: {}",
			nix_error(&String::from_utf8_lossy(&output.stderr))
		);
	}
	Ok(output.stdout)
}

/// The last error Nix reported, with the lines that follow it: Nix often
/// prints `error:` alone and the message on the next line.
fn nix_error(stderr: &str) -> String {
	let lines: Vec<&str> = stderr.lines().collect();
	let Some(start) = lines
		.iter()
		.rposition(|line| line.trim_start().starts_with("error:"))
	else {
		return lines
			.iter()
			.rev()
			.find(|line| !line.trim().is_empty())
			.map_or_else(|| "no output".into(), |line| line.trim().to_string());
	};
	lines[start..]
		.iter()
		.map(|line| line.trim())
		.filter(|line| !line.is_empty())
		.take(4)
		.collect::<Vec<_>>()
		.join(" ")
}

/// Describe the definitions NixBox can edit and those it preserves in place.
pub fn entries(
	module: &Module,
	schema: Option<&Schema>,
	managed_packages: &BTreeSet<String>,
	managed_settings: &BTreeMap<OptionPath, SettingValue>,
) -> Vec<PlannedEntry> {
	let mut entries = Vec::new();
	for definition in &module.definitions {
		let checked = Some(
			schema
				.and_then(|schema| schema.get(&definition.path))
				.and_then(Option::as_ref)
				.map_or_else(
					|| definition.path.clone(),
					|owner| definition.path[..owner.length.min(definition.path.len())].to_vec(),
				),
		);
		let path = option_path_display(&definition.path);
		let mut push = |destination, detail, reason| {
			entries.push(PlannedEntry {
				path: path.clone(),
				segments: definition.path.clone(),
				detail,
				destination,
				reason,
				line: definition.line,
				checked: checked.clone(),
			})
		};
		if let Some(packages) = &definition.packages {
			for name in &packages.moved {
				let destination = if managed_packages.contains(name) {
					Destination::Packages
				} else {
					Destination::Custom
				};
				push(destination, Some(format!("pkgs.{name}")), None);
			}
			for item in &packages.kept {
				push(
					Destination::Custom,
					Some(item.lines().next().unwrap_or_default().to_owned()),
					None,
				);
			}
		} else {
			let (destination, reason) = if managed_settings.contains_key(&definition.path) {
				classify(definition, schema)
			} else {
				(Destination::Custom, None)
			};
			push(destination, None, reason);
		}
	}
	entries.extend(module.verbatim.iter().map(|item| PlannedEntry {
		path: item.label.clone(),
		segments: vec![item.label.clone()],
		detail: None,
		destination: Destination::Custom,
		reason: None,
		line: item.line,
		checked: None,
	}));
	if module.imports {
		entries.push(PlannedEntry {
			path: "imports".into(),
			segments: vec!["imports".into()],
			detail: None,
			destination: Destination::Main,
			reason: None,
			line: 0,
			checked: None,
		});
	}
	entries
}

fn classify(definition: &Definition, schema: Option<&Schema>) -> (Destination, Option<String>) {
	let custom = |reason: String| (Destination::Custom, Some(reason));
	let Some(schema) = schema else {
		return custom("option types were not evaluated".into());
	};
	let Some(owner) = schema.get(&definition.path).cloned().flatten() else {
		return custom("no single option owns this path".into());
	};
	if owner.length < definition.path.len() {
		return custom(format!(
			"part of the value of {}",
			option_path_display(&definition.path[..owner.length])
		));
	}
	let Some(value) = &definition.literal else {
		return custom("expression kept verbatim".into());
	};
	if owner.read_only {
		return custom("read-only option".into());
	}
	if !fits(&owner.kind, value) {
		return custom(format!(
			"nixbox does not write values of type {}",
			owner.type_description
		));
	}
	if let Some(file) = owner.other_files.first() {
		return custom(format!("also defined in {file}"));
	}
	if owner.upstream && matches!(owner.kind.inner(), OptionKind::StrList) {
		return custom("other modules add to this list; its order is kept".into());
	}
	(Destination::Settings, None)
}

fn fits(kind: &OptionKind, value: &SettingValue) -> bool {
	match (kind, value) {
		(OptionKind::Nullable(_), SettingValue::Null) => true,
		(OptionKind::Nullable(inner), value) => fits(inner, value),
		(OptionKind::Bool, SettingValue::Bool(_))
		| (OptionKind::Int, SettingValue::Int(_))
		| (OptionKind::Float, SettingValue::Float(_))
		| (OptionKind::Str, SettingValue::Str(_))
		| (OptionKind::StrList, SettingValue::StrList(_)) => true,
		(OptionKind::Enum(values), SettingValue::Str(value)) => values.contains(value),
		_ => false,
	}
}

/// The text of a plain attribute set that can be followed into: not
/// recursive, no `inherit`, and every key static.
fn flattenable(value: &ast::Expr) -> bool {
	let ast::Expr::AttrSet(set) = unparen(value.clone()) else {
		return false;
	};
	set.rec_token().is_none()
		&& set.inherits().next().is_none()
		&& set.attrpath_values().next().is_some()
		&& set.attrpath_values().all(|binding| {
			binding.value().is_some()
				&& binding
					.attrpath()
					.and_then(|path| static_path(&path))
					.is_some()
		})
}

fn unparen(mut expr: ast::Expr) -> ast::Expr {
	while let ast::Expr::Paren(paren) = &expr {
		match paren.expr() {
			Some(inner) => expr = inner,
			None => break,
		}
	}
	expr
}

fn ident_text(ident: &ast::Ident) -> Option<String> {
	ident.ident_token().map(|token| token.text().to_string())
}

fn static_path(path: &ast::Attrpath) -> Option<OptionPath> {
	path.attrs().map(|attr| attr_text(&attr)).collect()
}

fn attr_text(attr: &ast::Attr) -> Option<String> {
	match attr {
		ast::Attr::Ident(ident) => ident_text(ident),
		ast::Attr::Str(string) => plain_string(string),
		ast::Attr::Dynamic(dynamic) => match dynamic.expr().map(unparen) {
			Some(ast::Expr::Str(string)) => plain_string(&string),
			_ => None,
		},
	}
}

/// A string without interpolation.
fn plain_string(string: &ast::Str) -> Option<String> {
	let mut out = String::new();
	for part in string.normalized_parts() {
		match part {
			InterpolPart::Literal(text) => out.push_str(&text),
			InterpolPart::Interpolation(_) => return None,
		}
	}
	Some(out)
}

/// A value nixbox could write itself. Indented strings are left out: their
/// indentation rules are easy to change by accident.
fn literal(expr: &ast::Expr, scope: &BTreeSet<String>) -> Option<SettingValue> {
	match unparen(expr.clone()) {
		ast::Expr::Ident(ident) => {
			let name = ident_text(&ident)?;
			if scope.contains(&name) {
				return None;
			}
			match name.as_str() {
				"true" => Some(SettingValue::Bool(true)),
				"false" => Some(SettingValue::Bool(false)),
				"null" => Some(SettingValue::Null),
				_ => None,
			}
		}
		ast::Expr::Literal(literal) => number(&literal, false),
		ast::Expr::UnaryOp(op) if op.operator() == Some(UnaryOpKind::Negate) => {
			match op.expr().map(unparen) {
				Some(ast::Expr::Literal(literal)) => number(&literal, true),
				_ => None,
			}
		}
		ast::Expr::Str(string) => quoted(&string).map(SettingValue::Str),
		ast::Expr::List(list) => list
			.items()
			.map(|item| match unparen(item) {
				ast::Expr::Str(string) => quoted(&string),
				_ => None,
			})
			.collect::<Option<Vec<_>>>()
			.map(SettingValue::StrList),
		_ => None,
	}
}

fn quoted(string: &ast::Str) -> Option<String> {
	let multiline = string
		.syntax()
		.first_token()
		.is_some_and(|token| token.text() == "''");
	if multiline {
		return None;
	}
	plain_string(string)
}

fn number(literal: &ast::Literal, negative: bool) -> Option<SettingValue> {
	match literal.kind() {
		ast::LiteralKind::Integer(integer) => {
			let value = integer.value().ok()?;
			Some(SettingValue::Int(if negative {
				value.checked_neg()?
			} else {
				value
			}))
		}
		ast::LiteralKind::Float(float) => {
			let value = float.value().ok()?;
			value
				.is_finite()
				.then_some(SettingValue::Float(if negative { -value } else { value }))
		}
		ast::LiteralKind::Uri(_) => None,
	}
}

/// The attribute under `pkgs` a list item names, when the package module can
/// declare it.
fn package_name(item: &ast::Expr, with_pkgs: bool, scope: &BTreeSet<String>) -> Option<String> {
	match item {
		ast::Expr::Select(select) => {
			if select.or_token().is_some() {
				return None;
			}
			let ast::Expr::Ident(base) = select.expr()? else {
				return None;
			};
			if ident_text(&base).as_deref() != Some("pkgs") {
				return None;
			}
			let segments = select
				.attrpath()?
				.attrs()
				.map(|attr| match attr {
					ast::Attr::Ident(ident) => ident_text(&ident),
					_ => None,
				})
				.collect::<Option<Vec<_>>>()?;
			Some(segments.join("."))
		}
		ast::Expr::Ident(ident) if with_pkgs => {
			let name = ident_text(ident)?;
			(!scope.contains(&name) && !GLOBALS.contains(&name.as_str()) && !name.starts_with("__"))
				.then_some(name)
		}
		_ => None,
	}
}

/// Every identifier token in `text`.
fn line_of(source: &str, node: &SyntaxNode) -> usize {
	let offset = usize::from(node.text_range().start());
	source[..offset].matches('\n').count() + 1
}

/// A module the nesting pass reaches but leaves as it is, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Unnested {
	pub path: PathBuf,
	pub reason: String,
}

/// Files nixos-generate-config or nixbox regenerate, and flakes, whose inputs
/// Nix reads before evaluating anything.
fn owned_elsewhere(path: &Path) -> bool {
	crate::inline::is_generated(path)
		|| path
			.file_name()
			.is_some_and(|name| name == "hardware-configuration.nix" || name == "flake.nix")
}

/// Rewrites every module `main` reaches through literal `imports` inside
/// `root` so options sharing a prefix share one attribute set. Returns the
/// changes, keyed by path inside `root`, and the modules it cannot nest.
pub fn plan_nesting(root: &Path, main: &Path) -> Result<(Vec<FileChange>, Vec<Unnested>)> {
	let root = crate::manifest::resolved_path(root);
	let mut queue = vec![crate::manifest::resolved_path(main)];
	let mut seen = BTreeSet::new();
	let mut changes = Vec::new();
	let mut unnested = Vec::new();
	while let Some(path) = queue.pop() {
		let path = if path.is_dir() {
			path.join("default.nix")
		} else {
			path
		};
		if !path.starts_with(&root) || !path.is_file() || !seen.insert(path.clone()) {
			continue;
		}
		let source =
			fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
		let parsed = rnix::Root::parse(&source);
		if !parsed.errors().is_empty() {
			unnested.push(Unnested {
				path,
				reason: "invalid Nix syntax".into(),
			});
			continue;
		}
		let directory = path.parent().context("missing module directory")?;
		queue.extend(
			parsed
				.syntax()
				.descendants()
				.filter(crate::manifest::import_list)
				.filter_map(|node| crate::manifest::literal_path(&node, directory)),
		);
		if owned_elsewhere(&path) {
			continue;
		}
		match crate::inline::nest(&source) {
			Ok(nested) if nested != source => changes.push(FileChange {
				path,
				before: Some(source),
				after: Some(nested),
			}),
			Ok(_) => {}
			Err(error) => unnested.push(Unnested {
				path,
				reason: format!("{error:#}"),
			}),
		}
	}
	changes.sort_by(|a, b| a.path.cmp(&b.path));
	unnested.sort_by(|a, b| a.path.cmp(&b.path));
	Ok((changes, unnested))
}
/// Comments directly above `node`, without blank lines between.
#[cfg(test)]
#[path = "config_migration_tests.rs"]
mod tests;
