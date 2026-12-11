//! Quick installs: package changes that reach the user's own `nix profile`
//! straight away while the configuration, already written, waits for an
//! explicit sync.
//!
//! Installables resolve through the configuration's `flake.lock`
//! (`--inputs-from`), so the profile carries the same nixpkgs revision and
//! flake inputs the next rebuild will build. Profile entries go in at a low
//! priority, so a later switch that installs the same files into the same
//! profile (standalone Home Manager) never collides with them. A successful
//! sync removes exactly the entries recorded here and nothing else in the
//! user's profile.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use nixbox_config::Target;
use nixbox_nix::build::BuildEvent;
use nixbox_nix::manifest::FlakeOutput;
use nixbox_nix::wiring::input_name_for;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::engine::Engine;
use crate::op::Op;

/// Priority of quick entries: lower precedence than nix's default of 5.
const PRIORITY: &str = "10";

/// A package nixbox added to the user's profile ahead of a sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickInstall {
	pub scope: Target,
	/// `nixpkgs#attr` or `input#package`, resolved against the configuration.
	pub installable: String,
	/// The profile element nix named it, which is how it is removed again.
	pub element: String,
}

/// One change to the user's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickStep {
	Add { scope: Target, installable: String },
	Remove { element: String },
}

/// What a quick run hands back to the session once it ends.
#[derive(Debug, Default)]
pub struct QuickResult {
	pub added: Vec<QuickInstall>,
}

/// True for an op that only adds or removes a package, which is all a quick
/// install can stand in for. Modules, options, and migrations still rebuild.
#[must_use]
pub fn is_package_op(op: &Op) -> bool {
	matches!(
		op,
		Op::Install { .. }
			| Op::Uninstall { .. }
			| Op::InstallFlakePackage { .. }
			| Op::UninstallFlakeOutput {
				output: FlakeOutput::Package(_),
				..
			}
	)
}

/// The installable `op` adds or removes, as recorded in [`QuickInstall`].
/// Call after the op was applied, so a new flake input already has its name.
#[must_use]
pub fn installable(engine: &Engine, op: &Op) -> Option<String> {
	match op {
		Op::Install { hit, .. } => Some(format!("nixpkgs#{}", hit.attr)),
		Op::Uninstall { name, .. } => Some(format!("nixpkgs#{name}")),
		Op::InstallFlakePackage {
			repo,
			package,
			scope,
		} => {
			let output = FlakeOutput::Package(package.clone());
			let input = engine
				.flakes
				.iter()
				.find(|flake| {
					flake.scope == *scope
						&& flake.repo.as_deref() == Some(repo.as_str())
						&& flake.output == output
				})
				.map_or_else(|| input_name_for(repo), |flake| flake.input.clone());
			Some(format!("{input}#{package}"))
		}
		Op::UninstallFlakeOutput {
			input,
			output: FlakeOutput::Package(package),
			..
		} => Some(format!("{input}#{package}")),
		_ => None,
	}
}

/// Runs `steps` against the user's profile, reporting to `tx` like a
/// rebuild. Entries it adds are recorded in `result` before `Finished` is
/// sent. A step that fails does not stop the rest: the configuration already
/// holds every change, so a sync brings in whatever the profile missed.
pub async fn run(
	config_root: PathBuf,
	steps: Vec<QuickStep>,
	result: Arc<Mutex<QuickResult>>,
	tx: mpsc::UnboundedSender<BuildEvent>,
	cancel: oneshot::Receiver<()>,
) {
	let work = async {
		let mut failed = 0_usize;
		let locks_inputs = steps.iter().any(|step| {
			matches!(step, QuickStep::Add { installable, .. } if !installable.starts_with("nixpkgs#"))
		});
		if locks_inputs {
			let root = config_root.to_string_lossy().into_owned();
			if !command(&tx, "nix", &["flake", "lock", &root]).await {
				failed += 1;
			}
		}
		for step in &steps {
			match step {
				QuickStep::Add { scope, installable } => {
					let before = elements().await;
					let root = config_root.to_string_lossy();
					let added = command(
						&tx,
						"nix",
						&[
							"profile",
							"add",
							"--priority",
							PRIORITY,
							"--inputs-from",
							&root,
							installable,
						],
					)
					.await;
					if !added {
						failed += 1;
						continue;
					}
					let after = elements().await;
					if let Ok(mut result) = result.lock() {
						result
							.added
							.extend(after.difference(&before).map(|element| QuickInstall {
								scope: *scope,
								installable: installable.clone(),
								element: element.clone(),
							}));
					}
				}
				QuickStep::Remove { element } => {
					if !command(&tx, "nix", &["profile", "remove", element]).await {
						failed += 1;
					}
				}
			}
		}
		failed
	};
	let failed = tokio::select! {
		failed = work => failed,
		_ = cancel => {
			let _ = tx.send(BuildEvent::Cancelled);
			return;
		}
	};
	let _ = tx.send(BuildEvent::Finished(if failed == 0 {
		Ok(())
	} else {
		Err(format!(
			"{failed} profile change(s) failed; the configuration has them, so Sync system applies them"
		))
	}));
}

/// Removes every recorded entry in `elements` from the user's profile,
/// logging rather than failing: the switch they were waiting for succeeded.
pub async fn remove(elements: &[String], tx: &mpsc::UnboundedSender<BuildEvent>) {
	if elements.is_empty() {
		return;
	}
	let present = self::elements().await;
	let names: Vec<&str> = elements
		.iter()
		.filter(|element| present.contains(*element))
		.map(String::as_str)
		.collect();
	if names.is_empty() {
		return;
	}
	let mut args = vec!["profile", "remove"];
	args.extend(names);
	if !command(tx, "nix", &args).await {
		let _ = tx.send(BuildEvent::Line(
			"Could not remove the quick profile entries; `nix profile remove` them by hand.".into(),
		));
	}
}

/// Names of the elements in the user's default profile.
async fn elements() -> BTreeSet<String> {
	let Ok(output) = Command::new("nix")
		.args(["profile", "list", "--json"])
		.kill_on_drop(true)
		.output()
		.await
	else {
		return BTreeSet::new();
	};
	parse_elements(&output.stdout)
}

fn parse_elements(raw: &[u8]) -> BTreeSet<String> {
	serde_json::from_slice::<serde_json::Value>(raw)
		.ok()
		.and_then(|value| {
			value
				.get("elements")
				.and_then(serde_json::Value::as_object)
				.map(|elements| elements.keys().cloned().collect())
		})
		.unwrap_or_default()
}

/// Runs one command to completion, logging it and its output. True on
/// success.
async fn command(tx: &mpsc::UnboundedSender<BuildEvent>, program: &str, args: &[&str]) -> bool {
	let _ = tx.send(BuildEvent::Line(format!("$ {program} {}", args.join(" "))));
	let output = Command::new(program)
		.args(args)
		.kill_on_drop(true)
		.output()
		.await;
	match output {
		Ok(output) => {
			for line in String::from_utf8_lossy(&output.stdout)
				.lines()
				.chain(String::from_utf8_lossy(&output.stderr).lines())
				.filter(|line| !line.trim().is_empty())
			{
				let _ = tx.send(BuildEvent::Line(line.to_string()));
			}
			output.status.success()
		}
		Err(error) => {
			let _ = tx.send(BuildEvent::Line(format!("{program}: {error}")));
			false
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn profile_elements_are_read_from_the_v3_listing() {
		let raw = br#"{"elements":{"ripgrep":{"active":true},"fd-1":{"active":true}},"version":3}"#;
		let names: Vec<String> = parse_elements(raw).into_iter().collect();
		assert_eq!(names, ["fd-1", "ripgrep"]);
		assert!(parse_elements(b"not json").is_empty());
	}
}
