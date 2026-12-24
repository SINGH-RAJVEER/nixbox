//! Checks that run before a rebuild, so the failures they can see stop it
//! before anything is built or activated: evaluating the configuration,
//! reading what a package's metadata says about it, what a build would
//! compile locally, and how much room the store has left.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::build::find_in_nix_profiles;
use crate::wiring::attr_name;

/// The store whose free space a rebuild needs.
pub const STORE: &str = "/nix/store";

/// Below this much free space in the store, a rebuild is warned about.
pub const LOW_DISK_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Which kind of configuration a flake output is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigKind {
	Nixos,
	Home,
}

/// One configuration in a flake: `nixosConfigurations.<name>` or
/// `homeConfigurations.<name>` under `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRef {
	pub root: PathBuf,
	pub kind: ConfigKind,
	pub name: String,
}

impl ConfigRef {
	/// The configuration's attribute path in the flake.
	#[must_use]
	pub fn attr(&self) -> String {
		let set = match self.kind {
			ConfigKind::Nixos => "nixosConfigurations",
			ConfigKind::Home => "homeConfigurations",
		};
		format!("{set}.{}", attr_name(&self.name))
	}

	/// The derivation a switch builds.
	#[must_use]
	pub fn toplevel_attr(&self) -> String {
		match self.kind {
			ConfigKind::Nixos => format!("{}.config.system.build.toplevel", self.attr()),
			ConfigKind::Home => format!("{}.activationPackage", self.attr()),
		}
	}

	/// `root#<toplevel>`, for `nix eval` and `nix build`.
	#[must_use]
	pub fn installable(&self) -> String {
		format!("{}#{}", self.root.display(), self.toplevel_attr())
	}

	/// A Nix expression for the configuration itself, for `--expr`.
	#[must_use]
	fn expr(&self) -> String {
		format!(
			"(builtins.getFlake {}).{}",
			nix_string(&self.root.display().to_string()),
			self.attr()
		)
	}
}

/// How far a check goes before the real rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckDepth {
	/// Evaluate the configuration to its derivation. Seconds, and catches
	/// every evaluation error.
	Eval,
	/// Also work out what would be built and what fetched.
	DryRun,
	/// Build it without activating anything.
	Build,
}

/// The program and arguments that check `config` to `depth`. None of them
/// need root.
#[must_use]
pub fn check_args(config: &ConfigRef, depth: CheckDepth) -> (String, Vec<String>) {
	let installable = config.installable();
	let args: Vec<String> = match depth {
		CheckDepth::Eval => vec![
			"eval".into(),
			"--raw".into(),
			format!("{installable}.drvPath"),
		],
		CheckDepth::DryRun => vec![
			"build".into(),
			"--dry-run".into(),
			"--no-link".into(),
			installable,
		],
		CheckDepth::Build => vec!["build".into(), "--no-link".into(), installable],
	};
	(nix_program(), args)
}

fn nix_program() -> String {
	find_in_nix_profiles("nix").map_or_else(|| "nix".into(), |nix| nix.display().to_string())
}

/// What `nix build --dry-run` says it would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DryRun {
	/// Derivations that would be built on this machine, as `name-version`.
	pub built: Vec<String>,
	/// Store paths that would be downloaded.
	pub fetched: usize,
}

/// Reads the plain output of `nix build --dry-run`.
#[must_use]
pub fn parse_dry_run(output: &str) -> DryRun {
	enum Section {
		None,
		Built,
		Fetched,
	}
	let mut dry = DryRun::default();
	let mut section = Section::None;
	for line in output.lines() {
		let trimmed = line.trim();
		if trimmed.ends_with("will be built:") {
			section = Section::Built;
		} else if trimmed.contains("will be fetched") {
			section = Section::Fetched;
		} else if let Some(path) = trimmed.strip_prefix("/nix/store/") {
			match section {
				Section::Built => dry.built.push(crate::nix_log::store_name(path).to_string()),
				Section::Fetched => dry.fetched += 1,
				Section::None => {}
			}
		} else {
			section = Section::None;
		}
	}
	dry
}

/// Runs a dry-run build of `config` and reads what it would do. The
/// configuration's own substituters decide what counts as fetched.
pub async fn dry_run(config: &ConfigRef) -> Result<DryRun> {
	let (program, args) = check_args(config, CheckDepth::DryRun);
	let output = Command::new(program)
		.args(&args)
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.output()
		.await
		.context("running nix build --dry-run")?;
	let stderr = String::from_utf8_lossy(&output.stderr);
	anyhow::ensure!(
		output.status.success(),
		"{}",
		stderr
			.lines()
			.rev()
			.find(|line| !line.trim().is_empty())
			.unwrap_or("dry run failed")
	);
	Ok(parse_dry_run(&stderr))
}

/// What a configuration's own package set says about one attribute.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageReport {
	pub attr: String,
	/// The attribute exists; false for a misspelt or never-existing name.
	pub exists: bool,
	/// Evaluating it throws, as a removed or renamed alias does.
	pub throws: bool,
	pub unfree: bool,
	pub insecure: bool,
	pub broken: bool,
	/// False when the package does not support this platform. Unlike
	/// `meta.available`, a license or security refusal leaves it true.
	pub available: bool,
	/// The package evaluates to an output path under the configuration's
	/// own `nixpkgs.config`: false when that config refuses it.
	pub evaluates: bool,
	/// `name-version`, which `permittedInsecurePackages` expects.
	pub name: Option<String>,
	pub out_path: Option<String>,
}

impl PackageReport {
	/// True when nothing about it is expected to fail.
	#[must_use]
	pub fn is_clean(&self) -> bool {
		self.exists && !self.throws && self.evaluates
	}
}

/// The expression that reports on `attrs` in `config`'s package set.
///
/// Every access is wrapped in `tryEval`, so one refused or removed package
/// does not hide the rest. Metadata is read even when the output path is
/// refused, which is what says why.
#[must_use]
pub fn report_expr(config: &ConfigRef, attrs: &[String]) -> String {
	let list: Vec<String> = attrs.iter().map(|attr| nix_string(attr)).collect();
	format!(
		r#"let
	pkgs = {cfg}.pkgs;
	lib = pkgs.lib;
	try = e: let r = builtins.tryEval e; in if r.success then r.value else null;
	report = attr: let
		path = lib.splitString "." attr;
		exists = try (lib.hasAttrByPath path pkgs) == true;
		value = builtins.tryEval (lib.getAttrFromPath path pkgs);
		pkg = if exists && value.success then value.value else null;
		meta = let m = if pkg == null then null else try (pkg.meta or {{ }}); in if builtins.isAttrs m then m else {{ }};
		flag = name: try (meta.${{name}} or false) == true;
		vulnerable = try ((meta.knownVulnerabilities or [ ]) != [ ]) == true;
		out = if pkg == null then null else try (builtins.seq pkg.drvPath pkg.outPath);
	in {{
		inherit attr exists;
		throws = exists && !value.success;
		unfree = flag "unfree";
		insecure = flag "insecure" || vulnerable;
		broken = flag "broken";
		available = if pkg == null then true else try (lib.meta.availableOn pkgs.stdenv.hostPlatform pkg) != false;
		evaluates = out != null;
		name = if pkg == null then null else try (pkg.name or null);
		out_path = out;
	}};
in map report [ {list} ]"#,
		cfg = config.expr(),
		list = list.join(" "),
	)
}

/// Reports on `attrs` in `config`'s own package set.
pub async fn package_report(config: &ConfigRef, attrs: &[String]) -> Result<Vec<PackageReport>> {
	if attrs.is_empty() {
		return Ok(Vec::new());
	}
	let output = Command::new(nix_program())
		.args([
			"eval",
			"--impure",
			"--json",
			"--expr",
			&report_expr(config, attrs),
		])
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.output()
		.await
		.context("running nix eval")?;
	anyhow::ensure!(
		output.status.success(),
		"{}",
		crate::nix_log::strip_ansi(&String::from_utf8_lossy(&output.stderr))
			.lines()
			.rev()
			.find(|line| !line.trim().is_empty())
			.unwrap_or("package report failed")
	);
	serde_json::from_slice(&output.stdout).context("reading the package report")
}

/// Home directories and enabled file targets for the selected configuration.
pub async fn home_file_targets(config: &ConfigRef) -> Result<Vec<(PathBuf, Vec<String>)>> {
	let configs = match config.kind {
		ConfigKind::Home => format!("[ {}.config ]", config.expr()),
		ConfigKind::Nixos => format!(
			"builtins.attrValues ({}.config.home-manager.users or {{ }})",
			config.expr()
		),
	};
	let expr = format!(
		"map (c: [ c.home.homeDirectory (map (f: f.target) (builtins.filter (f: f.enable) (builtins.attrValues c.home.file))) ]) ({configs})"
	);
	let output = Command::new(nix_program())
		.args(["eval", "--impure", "--json", "--expr", &expr])
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.kill_on_drop(true)
		.output()
		.await
		.context("running nix eval")?;
	anyhow::ensure!(output.status.success(), "could not read home.file");
	serde_json::from_slice(&output.stdout).context("reading home.file targets")
}

/// The targets under `home` that exist as something other than a symlink,
/// which Home Manager refuses to overwrite.
#[must_use]
pub fn clobbered(home: &Path, targets: &[String]) -> Vec<PathBuf> {
	targets
		.iter()
		.map(|target| home.join(target))
		.filter(|path| {
			if !path.starts_with(home) || path == home {
				return false;
			}
			match std::fs::read_link(path) {
				Ok(link) => !link.strip_prefix(STORE).is_ok_and(|relative| {
					relative.components().next().is_some_and(|entry| {
						entry
							.as_os_str()
							.to_string_lossy()
							.ends_with("-home-manager-files")
					})
				}),
				Err(_) => std::fs::symlink_metadata(path).is_ok(),
			}
		})
		.collect()
}

/// Free bytes on the filesystem that holds `path`.
#[must_use]
pub fn free_bytes(path: &Path) -> Option<u64> {
	use std::os::unix::ffi::OsStrExt;
	let raw = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
	// SAFETY: `raw` is a valid NUL-terminated path and `stat` is written by
	// statvfs before it is read.
	let status = unsafe { libc::statvfs(raw.as_ptr(), stat.as_mut_ptr()) };
	if status != 0 {
		return None;
	}
	// SAFETY: statvfs returned 0, so it filled `stat`.
	let stat = unsafe { stat.assume_init() };
	#[allow(clippy::unnecessary_cast)]
	Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

/// The nixpkgs a flake's lock pins, as `fetchTree` needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedNixpkgs {
	pub owner: String,
	pub repo: String,
	pub rev: String,
	pub nar_hash: String,
}

impl LockedNixpkgs {
	/// An expression for this nixpkgs's package set, sharing `pkgs`'s
	/// platform and config so allowed packages stay allowed.
	#[must_use]
	pub fn import_expr(&self) -> String {
		format!(
			"import (builtins.fetchTree {{ type = \"github\"; owner = {}; repo = {}; rev = {}; narHash = {}; }}) {{ system = pkgs.stdenv.hostPlatform.system; inherit (pkgs) config; }}",
			nix_string(&self.owner),
			nix_string(&self.repo),
			nix_string(&self.rev),
			nix_string(&self.nar_hash)
		)
	}
}

#[derive(Deserialize)]
struct Lock {
	root: String,
	nodes: BTreeMap<String, LockNode>,
}

#[derive(Deserialize)]
struct LockNode {
	#[serde(default)]
	inputs: BTreeMap<String, serde_json::Value>,
	#[serde(default)]
	locked: Option<serde_json::Value>,
}

/// Reads the nixpkgs the root flake's `nixpkgs` input is locked to. `None`
/// when there is no such input, it follows another input, or it is not a
/// GitHub input.
#[must_use]
pub fn locked_nixpkgs(lock: &str) -> Option<LockedNixpkgs> {
	let lock: Lock = serde_json::from_str(lock).ok()?;
	let node = lock
		.nodes
		.get(&lock.root)?
		.inputs
		.get("nixpkgs")?
		.as_str()?;
	let locked = lock.nodes.get(node)?.locked.as_ref()?;
	let field = |key: &str| locked.get(key)?.as_str().map(str::to_string);
	(field("type")? == "github").then_some(())?;
	Some(LockedNixpkgs {
		owner: field("owner")?,
		repo: field("repo")?,
		rev: field("rev")?,
		nar_hash: field("narHash")?,
	})
}

/// Reads `flake.lock` under `root` and returns its nixpkgs.
#[must_use]
pub fn read_locked_nixpkgs(root: &Path) -> Option<LockedNixpkgs> {
	locked_nixpkgs(&std::fs::read_to_string(root.join("flake.lock")).ok()?)
}

/// A Nix string literal.
fn nix_string(text: &str) -> String {
	let escaped = text
		.replace('\\', "\\\\")
		.replace('"', "\\\"")
		.replace("${", "\\${");
	format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn nixos() -> ConfigRef {
		ConfigRef {
			root: "/home/me/config".into(),
			kind: ConfigKind::Nixos,
			name: "laptop".into(),
		}
	}

	#[test]
	fn checks_target_the_derivation_a_switch_builds() {
		assert_eq!(
			check_args(&nixos(), CheckDepth::Eval).1,
			[
				"eval",
				"--raw",
				"/home/me/config#nixosConfigurations.laptop.config.system.build.toplevel.drvPath"
			]
		);
		let home = ConfigRef {
			root: "/c".into(),
			kind: ConfigKind::Home,
			name: "me@host".into(),
		};
		assert_eq!(
			check_args(&home, CheckDepth::DryRun).1,
			[
				"build",
				"--dry-run",
				"--no-link",
				"/c#homeConfigurations.\"me@host\".activationPackage"
			]
		);
	}

	#[test]
	fn dry_runs_list_what_is_built_here() {
		let dry = parse_dry_run(
			"this derivation will be built:\n  /nix/store/4cz9r60hansm4r2xjmxn00w9s87rpy0q-hello-x-2.12.3.drv\nthese 3 paths will be fetched (1.1 MiB download, 1.2 MiB unpacked):\n  /nix/store/88h1p4y89nh3p8jvs9sz7prpw4a7zjms-cowsay-3.8.4\n  /nix/store/ppyxpwmpsdxaas8yax0c5ilmy8lvblib-cowsay-3.8.4-man\n  /nix/store/wj7phsmi7ncidl8k00p489krqss7n9sd-hello-2.12.3.tar.gz\n",
		);
		assert_eq!(
			dry,
			DryRun {
				built: vec!["hello-x-2.12.3".into()],
				fetched: 3,
			}
		);
	}

	#[test]
	fn the_lock_names_the_root_nixpkgs() {
		let lock = r#"{
			"nodes": {
				"nixpkgs_2": { "locked": { "narHash": "sha256-x=", "owner": "NixOS", "repo": "nixpkgs", "rev": "ef34", "type": "github" } },
				"other": { "inputs": { "nixpkgs": ["root", "nixpkgs"] } },
				"root": { "inputs": { "nixpkgs": "nixpkgs_2", "other": "other" } }
			},
			"root": "root",
			"version": 7
		}"#;
		assert_eq!(
			locked_nixpkgs(lock),
			Some(LockedNixpkgs {
				owner: "NixOS".into(),
				repo: "nixpkgs".into(),
				rev: "ef34".into(),
				nar_hash: "sha256-x=".into(),
			})
		);
		assert_eq!(
			locked_nixpkgs(r#"{"nodes":{"root":{}},"root":"root"}"#),
			None
		);
	}

	#[test]
	fn reports_parse_from_nix_json() {
		let reports: Vec<PackageReport> = serde_json::from_str(
			r#"[{"attr":"discord","available":true,"broken":false,"evaluates":false,"exists":true,"insecure":false,"name":"discord-1.0.171","out_path":null,"throws":false,"unfree":true},{"attr":"python27","available":true,"broken":false,"evaluates":false,"exists":true,"insecure":false,"name":null,"out_path":null,"throws":true,"unfree":false},{"attr":"hello","available":true,"broken":false,"evaluates":true,"exists":true,"insecure":false,"name":"hello-2.12.3","out_path":"/nix/store/dcg4mi1h810kl0q5skk995b8nb2idg1g-hello-2.12.3","throws":false,"unfree":false}]"#,
		)
		.unwrap();
		assert!(reports[0].unfree && !reports[0].is_clean());
		assert!(reports[1].throws && !reports[1].is_clean());
		assert!(reports[2].is_clean());
	}

	#[test]
	fn the_store_has_a_size() {
		assert!(free_bytes(Path::new("/")).is_some());
		assert_eq!(free_bytes(Path::new("/does/not/exist")), None);
	}
}
