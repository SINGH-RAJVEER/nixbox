//! `nixbox-cli config migrate` — adopt legacy modules into the target's existing configuration.

use std::process::ExitCode;

use anyhow::{Result, bail};
use nixbox_config::Config;
use nixbox_core::config_migration;
use serde_json::json;

use crate::cli::GlobalArgs;
use crate::commands::target_name;

pub struct Options {
	pub dry_run: bool,
	pub yes: bool,
	pub no_eval: bool,
	pub verify: bool,
}

pub async fn run(options: &Options, global: &GlobalArgs) -> Result<ExitCode> {
	let mut config = Config::load_or_default()?;
	global.apply(&mut config);
	let config = nixbox_core::Engine::resolve_config(config)?;
	let target = config.target;
	if !global.json {
		eprintln!(
			"Mapping {} ({})...",
			config.main_file_for(target).display(),
			target_name(target)
		);
	}
	let plan = config_migration::plan(&config, target, !options.no_eval).await?;
	let verification =
		if (options.verify || (options.yes && !options.dry_run)) && !plan.changes.is_empty() {
			if !global.json {
				eprintln!("Evaluating the configuration before and after...");
			}
			Some(config_migration::verify(&config, target, &plan).await?)
		} else {
			None
		};

	if global.json {
		println!(
			"{}",
			serde_json::to_string_pretty(&json!({
				"plan": plan,
				"verification": verification.as_ref().map(|verification| json!({
					"identical": verification.identical(),
					"missing": verification.missing(),
					"added": verification.added(),
					"changed": verification.changed(),
					"unverifiable": verification.unverifiable(),
					"values_skipped": verification.values_skipped,
					"before": verification.before,
					"after": verification.after,
				})),
			}))?
		);
	} else {
		for line in config_migration::render(&plan, verification.as_ref()) {
			println!("{line}");
		}
	}

	if plan.changes.is_empty() {
		if !global.json {
			println!("Nothing to migrate.");
		}
		return Ok(ExitCode::SUCCESS);
	}
	if let Some(problem) = verification.as_ref().and_then(|v| v.refusal()) {
		bail!("{problem}; nothing was written");
	}
	if options.dry_run || !options.yes {
		return Ok(ExitCode::SUCCESS);
	}
	config_migration::apply(&config, &plan)?;
	if !global.json {
		println!(
			"Migrated. Run `nixbox-cli apply` or rebuild to activate; nothing has been built yet."
		);
	}
	Ok(ExitCode::SUCCESS)
}
