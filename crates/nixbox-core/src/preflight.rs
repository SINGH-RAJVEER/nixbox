//! Warnings shown before a package is queued, from what the target's own
//! package set says about it. An unfree package the user already allowed
//! does not warn, because the check evaluates with their `nixpkgs.config`.

use nixbox_config::{Config, Target};
use nixbox_nix::failure::FailureKind;
use nixbox_nix::preflight::{self, ConfigRef, PackageReport};

use crate::engine::Engine;
use crate::failure;
use crate::options::OptionChange;
use crate::rebuild;

/// Why installing one package would fail, and the settings that let it.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallWarning {
	pub attr: String,
	/// `discord is unfree and not allowed`.
	pub message: String,
	/// Queue these with the install so it goes through. Empty when nothing
	/// short of picking another package helps.
	pub fixes: Vec<OptionChange>,
}

/// The configuration a rebuild of `scope` applies.
pub async fn config_for(config: &Config, scope: Target) -> anyhow::Result<ConfigRef> {
	let command = rebuild::resolve_for(config, scope).await?;
	rebuild::config_ref(&command).ok_or_else(|| {
		anyhow::anyhow!(
			"the {} rebuild applies no flake configuration",
			scope.label()
		)
	})
}

/// Checks `attrs` against `scope`'s package set. Clean packages produce
/// nothing.
pub async fn install_warnings(
	engine: &Engine,
	scope: Target,
	attrs: &[String],
) -> anyhow::Result<Vec<InstallWarning>> {
	let reports = package_reports(&engine.config, scope, attrs).await?;
	Ok(warnings_from(engine, scope, &reports))
}

/// Evaluates package metadata using the selected configuration.
pub async fn package_reports(
	config: &Config,
	scope: Target,
	attrs: &[String],
) -> anyhow::Result<Vec<PackageReport>> {
	tokio::time::timeout(std::time::Duration::from_secs(15), async {
		let target = config_for(config, scope).await?;
		preflight::package_report(&target, attrs).await
	})
	.await?
}

/// Merges suggested settings for a single install batch. Multiple insecure
/// packages extend the same allowlist.
pub fn merge_fixes(fixes: &mut Vec<OptionChange>, changes: Vec<OptionChange>) {
	for change in changes {
		if let Some(existing) = fixes.iter_mut().find(|item| item.path == change.path) {
			if let (
				Some(nixbox_nix::SettingValue::StrList(items)),
				Some(nixbox_nix::SettingValue::StrList(added)),
			) = (&mut existing.value, change.value)
			{
				for item in added {
					if !items.contains(&item) {
						items.push(item);
					}
				}
			}
		} else {
			fixes.push(change);
		}
	}
}

/// The warnings `reports` call for.
#[must_use]
pub fn warnings_from(
	engine: &Engine,
	scope: Target,
	reports: &[PackageReport],
) -> Vec<InstallWarning> {
	reports
		.iter()
		.filter(|report| !report.is_clean())
		.map(|report| {
			let package = report.name.clone().unwrap_or_else(|| report.attr.clone());
			let kind = if report.unfree {
				Some(FailureKind::Unfree { package })
			} else if report.insecure {
				Some(FailureKind::Insecure { package })
			} else if report.broken {
				Some(FailureKind::Broken { package })
			} else if !report.available {
				Some(FailureKind::UnsupportedSystem { package })
			} else {
				None
			};
			InstallWarning {
				attr: report.attr.clone(),
				message: format!("{} {}", report.attr, rebuild::why(report)),
				fixes: kind
					.and_then(|kind| failure::allow_changes(engine, scope, &kind))
					.unwrap_or_default(),
			}
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use nixbox_nix::Manifest;

	#[test]
	fn refused_packages_come_with_the_setting_that_allows_them() {
		let dir = crate::tests::temp_dir("install-warnings");
		let engine = Engine::from_parts(
			dir.config(),
			Manifest::default(),
			Manifest::default(),
			Vec::new(),
		);
		let reports: Vec<PackageReport> = serde_json::from_str(
			r#"[{"attr":"discord","available":true,"broken":false,"evaluates":false,"exists":true,"insecure":false,"name":"discord-1.0.171","out_path":null,"throws":false,"unfree":true},{"attr":"olm","available":true,"broken":false,"evaluates":false,"exists":true,"insecure":true,"name":"olm-3.2.16","out_path":null,"throws":false,"unfree":false},{"attr":"python27","available":true,"broken":false,"evaluates":false,"exists":true,"insecure":false,"name":null,"out_path":null,"throws":true,"unfree":false},{"attr":"hello","available":true,"broken":false,"evaluates":true,"exists":true,"insecure":false,"name":"hello-2.12.3","out_path":"/nix/store/dcg4mi1h810kl0q5skk995b8nb2idg1g-hello-2.12.3","throws":false,"unfree":false}]"#,
		)
		.unwrap();
		let warnings = warnings_from(&engine, Target::NixosSystem, &reports);
		let labels: Vec<(String, Vec<String>)> = warnings
			.iter()
			.map(|warning| {
				(
					warning.message.clone(),
					warning.fixes.iter().map(OptionChange::label).collect(),
				)
			})
			.collect();
		assert_eq!(
			labels,
			[
				(
					"discord is unfree and not allowed".to_string(),
					vec!["nixpkgs.config.allowUnfree = true".to_string()]
				),
				(
					"olm is marked insecure".to_string(),
					vec![
						"nixpkgs.config.permittedInsecurePackages = [ \"olm-3.2.16\" ]".to_string()
					]
				),
				("python27 was removed or renamed".to_string(), Vec::new()),
			]
		);
	}
}
