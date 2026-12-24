//! The OmniFlake index, searched when GitHub search has no matching flake.
//!
//! The index is downloaded on first need, reduced to its `owner/repo` list and
//! cached for a day. Nothing is kept in memory between searches.

use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use directories::BaseDirs;
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::Mutex;

use super::{repository_relevance, valid_repo_name};

/// The index is regenerated about daily.
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const DOWNLOAD_SECONDS: &str = "10";
const INDEX_URL: &str = "https://raw.githubusercontent.com/fzakaria/omniflake/main/index.json";
/// Index matches worth looking up and evaluating.
const MAX_MATCHES: usize = 5;

#[derive(Deserialize)]
struct Entry {
	locked: Locked,
}

#[derive(Deserialize)]
struct Locked {
	#[serde(rename = "type")]
	kind: String,
	owner: Option<String>,
	repo: Option<String>,
}

/// The indexed repositories that best match `query` by name or owner, leaving
/// out the lowercased names in `tried`.
pub(super) async fn matches(query: &str, tried: &HashSet<String>) -> Result<Vec<String>> {
	// Concurrent searches wait for one download instead of starting their own.
	static LOADING: Mutex<()> = Mutex::const_new(());
	let path = cache_path()?;
	let repos = {
		let _loading = LOADING.lock().await;
		load(&path, CACHE_TTL, download).await?
	};
	Ok(best_matches(query, &repos, tried))
}

fn cache_path() -> Result<PathBuf> {
	let base = BaseDirs::new().context("locating user directories")?;
	Ok(base.cache_dir().join("nixbox").join("omniflake-repos.txt"))
}

async fn download() -> Result<Vec<u8>> {
	// `curl` asks for the index compressed, a third of its size, which `gh api`
	// does not. The file is public, so no authentication is needed.
	let output = Command::new("curl")
		.args([
			"--fail",
			"--silent",
			"--show-error",
			"--location",
			"--compressed",
		])
		.args(["--max-time", DOWNLOAD_SECONDS, INDEX_URL])
		.stdin(Stdio::null())
		.kill_on_drop(true)
		.output()
		.await
		.context("invoking `curl`")?;
	if !output.status.success() {
		bail!(
			"downloading the OmniFlake index failed: {}",
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	Ok(output.stdout)
}

/// Reads the cached list while it is younger than `ttl`, and otherwise fetches
/// a new one. A stale list is better than none when the fetch fails.
async fn load<F>(path: &Path, ttl: Duration, fetch: impl FnOnce() -> F) -> Result<Vec<String>>
where
	F: Future<Output = Result<Vec<u8>>>,
{
	let cached: Option<Vec<String>> = fs::read_to_string(path)
		.ok()
		.map(|text| {
			text.lines()
				.filter(|line| valid_repo_name(line))
				.map(str::to_string)
				.collect()
		})
		.filter(|repos: &Vec<String>| !repos.is_empty());
	let fresh = fs::metadata(path)
		.and_then(|metadata| metadata.modified())
		.ok()
		.and_then(|modified| modified.elapsed().ok())
		.is_some_and(|age| age < ttl);
	if fresh && let Some(repos) = cached {
		return Ok(repos);
	}

	let fetched = async {
		let index = fetch().await?;
		// Parsing several megabytes would otherwise stall the event loop.
		tokio::task::spawn_blocking(move || parse_index(&index)).await?
	}
	.await;
	match (fetched, cached) {
		(Ok(repos), _) => {
			if let Err(error) = store(path, &repos) {
				tracing::warn!("could not cache the OmniFlake index: {error:#}");
			}
			Ok(repos)
		}
		(Err(error), Some(repos)) => {
			tracing::warn!("using a stale OmniFlake index: {error:#}");
			Ok(repos)
		}
		(Err(error), None) => Err(error),
	}
}

fn parse_index(index: &[u8]) -> Result<Vec<String>> {
	let entries: std::collections::BTreeMap<String, Entry> =
		serde_json::from_slice(index).context("parsing the OmniFlake index")?;
	let repos: Vec<String> = entries
		.into_values()
		.filter(|entry| entry.locked.kind == "github")
		.filter_map(|entry| Some(format!("{}/{}", entry.locked.owner?, entry.locked.repo?)))
		.filter(|repo| valid_repo_name(repo))
		.collect();
	if repos.is_empty() {
		bail!("the OmniFlake index lists no GitHub repositories");
	}
	Ok(repos)
}

fn store(path: &Path, repos: &[String]) -> Result<()> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)?;
	}
	let partial = path.with_extension(format!("tmp.{}", std::process::id()));
	fs::write(&partial, repos.join("\n"))?;
	fs::rename(&partial, path)?;
	Ok(())
}

fn best_matches(query: &str, repos: &[String], tried: &HashSet<String>) -> Vec<String> {
	let mut scored: Vec<(u64, &String)> = repos
		.iter()
		.map(|repo| (repository_relevance(query, repo), repo))
		.filter(|(score, repo)| *score > 0 && !tried.contains(&repo.to_lowercase()))
		.collect();
	// Among equally relevant names the shorter one is the closer match.
	scored.sort_by_key(|(score, repo)| (std::cmp::Reverse(*score), repo.len(), *repo));
	scored
		.into_iter()
		.take(MAX_MATCHES)
		.map(|(_, repo)| repo.clone())
		.collect()
}

#[cfg(test)]
mod tests {
	use super::{MAX_MATCHES, best_matches, load, parse_index};
	use std::collections::HashSet;
	use std::time::Duration;

	const INDEX: &[u8] = br#"{
		"a": {"locked": {"type": "github", "owner": "o", "repo": "a", "rev": "1"}},
		"b": {"locked": {"type": "gitlab", "owner": "o", "repo": "b"}}
	}"#;

	#[test]
	fn the_index_yields_its_github_repositories() {
		assert_eq!(parse_index(INDEX).unwrap(), ["o/a"]);
		assert!(parse_index(b"{}").is_err());
	}

	#[test]
	fn matches_are_ranked_capped_and_skip_repositories_already_tried() {
		let mut repos: Vec<String> = (0..10).map(|n| format!("o/rex-{n}")).collect();
		repos.extend(["o/rex".into(), "o/tried-rex".into(), "o/other".into()]);
		let tried = HashSet::from(["o/tried-rex".to_string()]);

		let found = best_matches("rex", &repos, &tried);

		assert_eq!(found.len(), MAX_MATCHES);
		assert_eq!(found[0], "o/rex");
		assert!(!found.contains(&"o/tried-rex".to_string()));
		assert!(!found.contains(&"o/other".to_string()));
	}

	#[tokio::test]
	async fn the_cache_is_reused_while_fresh_and_when_a_refresh_fails() {
		let directory = tempfile::tempdir().unwrap();
		let path = directory.path().join("repos.txt");
		let day = Duration::from_secs(86_400);
		let fail = || async { anyhow::bail!("offline") };

		assert!(load(&path, day, fail).await.is_err());
		let fetched = load(&path, day, || async { Ok(INDEX.to_vec()) }).await;
		assert_eq!(fetched.unwrap(), ["o/a"]);
		assert_eq!(load(&path, day, fail).await.unwrap(), ["o/a"]);
		assert_eq!(load(&path, Duration::ZERO, fail).await.unwrap(), ["o/a"]);
	}
}
