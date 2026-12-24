use crate::github::{self, AccessError};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::{Semaphore, watch};
use tokio::task::AbortHandle;
use tokio::time::timeout;

use crate::wiring::attr_name;

mod omniflake;

pub const MAX_FLAKE_RESULTS: usize = 20;
const MAX_FLAKE_CANDIDATES: usize = 12;
/// Evaluation slots kept for code-search matches. Their repository names often
/// say nothing about the query, and only evaluating them reveals a matching
/// output.
const RESERVED_CODE_CANDIDATES: usize = 4;
/// Puts a repository the query names outright above every other hit.
const NAMED_REPOSITORY_SCORE: i64 = 10_000;
/// Sinks a flake with nothing installable below every installable hit.
const NOTHING_INSTALLABLE_PENALTY: i64 = 2_000;
/// Relevance of a repository whose owner, not its name, matches the query.
const OWNER_MATCH_SCORE: u64 = 350;
/// Points per tenfold increase in stars: 1,000 stars add 240.
const STAR_SCORE: f64 = 80.0;
/// Points per consumer flake found taking the repository as an input, and the
/// number of consumers that count.
const REFERENCE_SCORE: i64 = 40;
const MAX_COUNTED_REFERENCES: usize = 5;
/// Outweighs an exact name match on a fork with no stars, so the original
/// ranks first.
const FORK_PENALTY: i64 = 400;
const ARCHIVED_PENALTY: i64 = 200;
/// How long a search waits on one evaluation before listing the flake with
/// its outputs unknown. The evaluation itself carries on.
const SEARCH_EVALUATION_WAIT: Duration = Duration::from_secs(20);
/// How long opening a hit, or naming a repository to the CLI, waits on its
/// evaluation. It outlasts `EVALUATION_LIMIT`, so a view does not report a
/// failure while its evaluation is still running.
const DETAIL_EVALUATION_WAIT: Duration = Duration::from_secs(660);
/// Stops an evaluation that hangs, download included.
const EVALUATION_LIMIT: Duration = Duration::from_secs(600);
/// `nix` processes running at once across every search.
const MAX_RUNNING_EVALUATIONS: usize = 12;

#[derive(Debug, Clone)]
pub struct FlakeHit {
	pub repo: String,
	pub repo_url: String,
	pub path: String,
	pub match_fragment: Option<String>,
	pub packages: Vec<FlakePackage>,
	pub system: String,
	pub modules: Vec<String>,
	pub nixos_module: Option<String>,
	pub home_manager_module: Option<String>,
	/// False while the flake's evaluation outlasts the search. The outputs are
	/// then unknown, and `fetch_flake_details` waits for that evaluation.
	pub evaluated: bool,
	/// The commit the search evaluated, so opening the hit joins the same
	/// evaluation.
	revision: Option<String>,
	outputs: Vec<String>,
	output_entries: Vec<FlakeOutputEntry>,
	content_url: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FlakePackage {
	pub attr: String,
	pub name: String,
	pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlakeOutputKind {
	Package,
	NixosModule,
	HomeManagerModule,
	HomeModule,
	Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlakeOutputEntry {
	pub path: String,
	pub kind: FlakeOutputKind,
}

impl FlakeOutputEntry {
	#[must_use]
	pub fn category(&self) -> &'static str {
		match self.kind {
			FlakeOutputKind::Package => "package",
			FlakeOutputKind::NixosModule => "NixOS module",
			FlakeOutputKind::HomeManagerModule | FlakeOutputKind::HomeModule => {
				"Home Manager module"
			}
			FlakeOutputKind::Other => "other output",
		}
	}
}

impl FlakeHit {
	/// Fills in a hit the search gave up waiting for, once its details are in.
	pub fn settle(&mut self, details: &FlakeDetails) {
		self.packages.clone_from(&details.packages);
		self.modules.clone_from(&details.modules);
		self.nixos_module.clone_from(&details.nixos_module);
		self.home_manager_module
			.clone_from(&details.home_manager_module);
		self.system.clone_from(&details.system);
		self.outputs.clone_from(&details.outputs);
		self.output_entries.clone_from(&details.output_entries);
		self.evaluated = true;
	}

	/// A hit for `flake.nix` in the root of `owner/repo`, for when the user
	/// names a repository outright instead of searching for one.
	///
	/// This evaluates the flake. `fetch_flake_details` reads the module and
	/// package fields straight off the hit rather than evaluating anything
	/// itself, so a hit that skipped inspection would report a flake with no
	/// installable outputs at all.
	pub async fn for_repo(repo: &str) -> Result<Self> {
		let inspection = inspect_flake(repo, None, DETAIL_EVALUATION_WAIT, true).await?;
		Ok(Self::evaluated(repo.to_string(), None, None, inspection))
	}

	/// Builds a hit from an evaluated flake, so search results and named
	/// repositories describe their outputs the same way.
	fn from_inspection(
		repo: String,
		repo_url: String,
		match_fragment: Option<String>,
		revision: Option<String>,
		inspection: FlakeInspection,
	) -> Self {
		Self::build(repo, repo_url, match_fragment, revision, inspection, true)
	}

	/// A hit for a named repository or an opened search result, its packages
	/// ordered for its own name: `sort_packages` puts `default` first whatever
	/// the query is, and the repository name only breaks ties below it.
	fn evaluated(
		repo: String,
		match_fragment: Option<String>,
		revision: Option<String>,
		mut inspection: FlakeInspection,
	) -> Self {
		let name = repo.rsplit('/').next().unwrap_or(&repo).to_string();
		sort_packages(&name, &mut inspection.packages);
		let repo_url = format!("https://github.com/{repo}");
		Self::from_inspection(repo, repo_url, match_fragment, revision, inspection)
	}

	/// A hit for a flake whose evaluation outlasted the search, kept so a
	/// large repository is not silently replaced by smaller, less relevant
	/// ones.
	#[must_use]
	pub fn unevaluated(
		repo: String,
		repo_url: String,
		match_fragment: Option<String>,
		revision: Option<String>,
	) -> Self {
		let inspection = FlakeInspection {
			output_names: Vec::new(),
			packages: Vec::new(),
			system: nix_system().unwrap_or_default().to_string(),
			modules: Vec::new(),
		};
		Self::build(repo, repo_url, match_fragment, revision, inspection, false)
	}

	fn build(
		repo: String,
		repo_url: String,
		match_fragment: Option<String>,
		revision: Option<String>,
		inspection: FlakeInspection,
		evaluated: bool,
	) -> Self {
		let outputs = classify_output_names(&inspection);
		let output_entries = output_entries(&inspection);
		let home_manager_module = if inspection
			.modules
			.iter()
			.any(|path| path == "homeManagerModules.default")
		{
			Some("homeManagerModules.default".into())
		} else if inspection
			.modules
			.iter()
			.any(|path| path == "homeModules.default")
		{
			Some("homeModules.default".into())
		} else {
			None
		};
		let nixos_module = inspection
			.modules
			.iter()
			.any(|path| path == "nixosModules.default")
			.then(|| "nixosModules.default".into());
		Self {
			content_url: format!("repos/{repo}/contents/flake.nix"),
			repo,
			repo_url,
			path: "flake.nix".into(),
			match_fragment,
			packages: inspection.packages,
			system: inspection.system,
			modules: inspection.modules,
			nixos_module,
			home_manager_module,
			evaluated,
			revision,
			outputs,
			output_entries,
		}
	}
}

#[derive(Debug, Clone)]
pub struct FlakeDetails {
	pub repo: String,
	pub repo_url: String,
	pub path: String,
	pub description: Option<String>,
	pub stars: u64,
	pub topics: Vec<String>,
	pub homepage: Option<String>,
	pub default_branch: String,
	pub pushed_at: Option<String>,
	pub archived: bool,
	pub inputs: Vec<String>,
	pub outputs: Vec<String>,
	pub output_entries: Vec<FlakeOutputEntry>,
	pub packages: Vec<FlakePackage>,
	pub system: String,
	pub modules: Vec<String>,
	pub nixos_module: Option<String>,
	pub home_manager_module: Option<String>,
}

/// What GitHub alone says about a flake. It arrives in about a second, while
/// the outputs wait on Nix.
#[derive(Debug, Clone)]
pub struct FlakeOverview {
	pub repo: String,
	pub repo_url: String,
	pub description: Option<String>,
	pub stars: u64,
	pub topics: Vec<String>,
	pub homepage: Option<String>,
	pub default_branch: String,
	pub pushed_at: Option<String>,
	pub archived: bool,
	pub inputs: Vec<String>,
}

impl FlakeDetails {
	#[must_use]
	pub fn overview(&self) -> FlakeOverview {
		FlakeOverview {
			repo: self.repo.clone(),
			repo_url: self.repo_url.clone(),
			description: self.description.clone(),
			stars: self.stars,
			topics: self.topics.clone(),
			homepage: self.homepage.clone(),
			default_branch: self.default_branch.clone(),
			pushed_at: self.pushed_at.clone(),
			archived: self.archived,
			inputs: self.inputs.clone(),
		}
	}
}

#[derive(Deserialize)]
struct CodeSearchResponse {
	items: Vec<CodeSearchItem>,
}

#[derive(Deserialize)]
struct CodeSearchItem {
	repository: SearchRepository,
	#[serde(default)]
	text_matches: Vec<TextMatch>,
}

#[derive(Deserialize)]
struct TextMatch {
	fragment: String,
}

#[derive(Deserialize)]
struct SearchRepository {
	full_name: String,
}

/// A repository as GitHub's GraphQL API reports it: under its current name,
/// even when it was asked for by a name it has since dropped.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryNode {
	name_with_owner: String,
	stargazer_count: u64,
	is_fork: bool,
	is_archived: bool,
	flake: Option<GitObject>,
	default_branch_ref: Option<BranchRef>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitObject {
	#[serde(rename = "__typename")]
	kind: String,
}

#[derive(Debug, Clone, Deserialize)]
struct BranchRef {
	target: Option<GitTarget>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitTarget {
	oid: String,
}

impl RepositoryNode {
	fn has_root_flake(&self) -> bool {
		self.flake
			.as_ref()
			.is_some_and(|object| object.kind == "Blob")
	}

	fn revision(&self) -> Option<String> {
		self.default_branch_ref
			.as_ref()?
			.target
			.as_ref()
			.map(|target| target.oid.clone())
	}
}

/// What the repository searches found, and the named repository if any.
struct RepositorySearches {
	found: Vec<RepositoryNode>,
	named: Option<RepositoryNode>,
}

/// One way a repository turned up in a search.
enum Sighting {
	/// The query names it.
	Named,
	/// A repository search found it.
	Search,
	/// A consumer flake found by code search takes it as an input.
	Reference,
	/// Code search matched its own `flake.nix`.
	Code {
		position: usize,
		fragment: Option<String>,
	},
}

struct RankedHit {
	score: i64,
	hit: FlakeHit,
}

#[derive(Debug, Clone)]
struct Candidate {
	/// The current `owner/repo`.
	repo: String,
	match_fragment: Option<String>,
	stars: u64,
	fork: bool,
	archived: bool,
	/// The `HEAD` commit GitHub reported, evaluated as is.
	revision: Option<String>,
	named: bool,
	/// The best place code search gave the repository's own `flake.nix`.
	code_position: Option<usize>,
	/// Consumer flakes found taking the repository as an input.
	references: usize,
}

impl Candidate {
	fn is_code_match(&self) -> bool {
		self.code_position.is_some()
	}
}

#[derive(Clone)]
struct FlakeInspection {
	output_names: Vec<String>,
	packages: Vec<FlakePackage>,
	system: String,
	modules: Vec<String>,
}

#[derive(Deserialize)]
struct EvaluatedOutputs {
	system: String,
	output_names: Vec<String>,
	package_attrs: Vec<String>,
	nixos_modules: Vec<String>,
	home_manager_modules: Vec<String>,
	home_modules: Vec<String>,
}

#[derive(Deserialize)]
struct GitHubCommit {
	sha: String,
}

#[derive(Deserialize)]
struct Repository {
	#[serde(default)]
	description: Option<String>,
	stargazers_count: u64,
	#[serde(default)]
	topics: Vec<String>,
	#[serde(default)]
	homepage: Option<String>,
	default_branch: String,
	#[serde(default)]
	pushed_at: Option<String>,
	archived: bool,
}

/// Searches GitHub for flakes at the root of their repositories.
/// Authentication is delegated to `gh`; see [`crate::github`] for signing in.
///
/// A query naming a repository, as `owner/repo`, `github:owner/repo` or a
/// GitHub URL, puts that repository first and searches for its name.
pub async fn search_flakes(query: &str) -> Result<Vec<FlakeHit>> {
	search_flakes_with_progress(query, |_| {}).await
}

/// Runs `search_flakes`, handing `progress` the ranked results so far: first
/// the projects matching the query by name, before any evaluation, then again
/// each time a candidate's evaluation settles. A front-end can show results
/// in seconds instead of waiting for the slowest flake.
pub async fn search_flakes_with_progress(
	query: &str,
	mut progress: impl FnMut(Vec<FlakeHit>) + Send,
) -> Result<Vec<FlakeHit>> {
	let query = query.trim();
	let named = repository_reference(query);
	// Scoring and repository search use the bare repository name, since
	// `owner/repo` normalizes to a string no repository name contains.
	let name_query = named
		.as_deref()
		.and_then(|repo| repo.rsplit('/').next())
		.unwrap_or(query);
	let code_query = named.as_deref().unwrap_or(query);
	let (code_items, searches) = tokio::try_join!(
		search_code(code_query),
		search_repositories(name_query, named.as_deref()),
	)?;
	let candidates = gather_candidates(name_query, code_items, searches).await?;

	let selected = select_candidates(name_query, candidates);
	let mut tried: HashSet<String> = selected
		.iter()
		.map(|candidate| candidate.repo.to_lowercase())
		.collect();
	// The projects stand at their place before evaluation, which rarely moves
	// them, so they show at once with their outputs unknown and settle in
	// place. Code matches named otherwise appear once evaluated.
	let mut provisional: BTreeMap<String, RankedHit> = selected
		.iter()
		.filter(|candidate| is_project(name_query, candidate))
		.map(|candidate| {
			(
				candidate.repo.clone(),
				pending_hit(name_query, candidate.clone()),
			)
		})
		.collect();
	if !provisional.is_empty() {
		progress(ranked_hits(&[], &provisional));
	}
	let mut tasks = tokio::task::JoinSet::new();
	for candidate in selected {
		let query = name_query.to_string();
		tasks.spawn(async move {
			let repo = candidate.repo.clone();
			(repo, inspect_candidate(&query, candidate).await)
		});
	}
	let mut ranked: Vec<RankedHit> = Vec::new();
	while let Some(result) = tasks.join_next().await {
		let Ok((repo, hit)) = result else {
			continue;
		};
		provisional.remove(&repo);
		ranked.extend(hit);
		progress(ranked_hits(&ranked, &provisional));
	}
	if !ranked
		.iter()
		.any(|found| is_relevant(name_query, &found.hit))
	{
		// The named repository was already looked up directly.
		tried.extend(named.iter().map(|repo| repo.to_lowercase()));
		let mut tasks = tokio::task::JoinSet::new();
		for candidate in omniflake_candidates(name_query, &tried).await {
			let query = name_query.to_string();
			tasks.spawn(async move { inspect_candidate(&query, candidate).await });
		}
		while let Some(result) = tasks.join_next().await {
			if let Ok(Some(hit)) = result {
				ranked.push(hit);
				progress(ranked_hits(&ranked, &provisional));
			}
		}
	}
	Ok(ranked_hits(&ranked, &provisional))
}

/// Whether a hit matches the query by repository, owner or output name. Code
/// search also returns flakes that only mention it.
fn is_relevant(query: &str, hit: &FlakeHit) -> bool {
	let modules = hit
		.modules
		.iter()
		.filter_map(|path| path.split_once('.').map(|(_, name)| name));
	repository_relevance(query, &hit.repo) > 0
		|| hit
			.packages
			.iter()
			.map(|package| package.attr.as_str())
			.chain(modules)
			.filter(|name| *name != "default")
			.any(|name| output_name_score(query, name) > 0)
}

/// Candidates from the OmniFlake index, for a query GitHub search did not
/// answer. A failure here leaves the GitHub results as they are.
async fn omniflake_candidates(query: &str, tried: &HashSet<String>) -> Vec<Candidate> {
	if normalize(query).is_empty() {
		return Vec::new();
	}
	let found = async {
		let names = omniflake::matches(query, tried).await?;
		let known = repository_metadata(&names).await?;
		let mut candidates = BTreeMap::new();
		for name in &names {
			if let Some(node) = known.get(&name.to_lowercase()) {
				insert_candidate(&mut candidates, node, Sighting::Search);
			}
		}
		anyhow::Ok(candidates)
	}
	.await;
	match found {
		Ok(candidates) => candidates
			.into_values()
			.filter(|candidate| !tried.contains(&candidate.repo.to_lowercase()))
			.collect(),
		Err(error) => {
			tracing::warn!("OmniFlake search failed: {error:#}");
			Vec::new()
		}
	}
}

/// The settled results and the projects still evaluating, best first.
fn ranked_hits(ranked: &[RankedHit], provisional: &BTreeMap<String, RankedHit>) -> Vec<FlakeHit> {
	let mut all: Vec<&RankedHit> = ranked.iter().chain(provisional.values()).collect();
	all.sort_by(|a, b| {
		b.score
			.cmp(&a.score)
			.then_with(|| a.hit.repo.cmp(&b.hit.repo))
	});
	all.into_iter()
		.take(MAX_FLAKE_RESULTS)
		.map(|ranked| ranked.hit.clone())
		.collect()
}

/// Whether the candidate is a project the query points at: named outright, or
/// matching by repository name or owner. Only these are worth listing before
/// their outputs are known, and worth evaluating after the search stops
/// waiting. Other code matches are mostly personal configurations, which pull
/// in every input they use and can take minutes.
fn is_project(query: &str, candidate: &Candidate) -> bool {
	candidate.named || repository_relevance(query, &candidate.repo) > 0
}

/// A hit for a candidate whose outputs are not known yet, ranked by what is.
fn pending_hit(query: &str, candidate: Candidate) -> RankedHit {
	let score = initial_score(query, &candidate);
	let repo_url = format!("https://github.com/{}", candidate.repo);
	RankedHit {
		score,
		hit: FlakeHit::unevaluated(
			candidate.repo,
			repo_url,
			candidate.match_fragment,
			candidate.revision,
		),
	}
}

async fn search_code(query: &str) -> Result<Vec<CodeSearchItem>> {
	let query = format!("{query} in:file filename:flake.nix path:/");
	let raw = gh_api(vec![
		"--method".into(),
		"GET".into(),
		"-H".into(),
		"Accept: application/vnd.github.text-match+json".into(),
		"-H".into(),
		"X-GitHub-Api-Version: 2026-03-10".into(),
		"search/code".into(),
		"-f".into(),
		format!("q={query}"),
		"-f".into(),
		"per_page=20".into(),
	])
	.await?;
	let response: CodeSearchResponse =
		serde_json::from_slice(&raw).context("parsing GitHub code search response")?;
	Ok(response.items)
}

/// Reads `owner/repo` out of a query that names a GitHub repository: bare,
/// as a `github:` flake reference, or as a URL. A prefixed form may go on to
/// name a branch or a directory; a bare one must be exactly `owner/repo`.
fn repository_reference(query: &str) -> Option<String> {
	let query = query.split(['#', '?']).next().unwrap_or(query);
	let (path, prefixed) = [
		"github:",
		"https://github.com/",
		"http://github.com/",
		"github.com/",
	]
	.iter()
	.find_map(|prefix| query.strip_prefix(prefix))
	.map_or((query, false), |path| (path, true));
	let mut segments = path.split('/');
	let owner = segments.next()?;
	let repo = segments.next()?;
	let repo = repo.strip_suffix(".git").unwrap_or(repo);
	let reference = format!("{owner}/{repo}");
	(valid_repo_name(&reference) && (prefixed || segments.next().is_none())).then_some(reference)
}

/// The repository searches for a query, by GraphQL alias, query and size.
///
/// - `flake` finds projects that call themselves flakes.
/// - `name` finds projects named after the query. Most never mention flakes.
/// - `owner` finds the Nix repositories of an account named like the query,
///   such as `catppuccin/nix` for `catppuccin`.
/// - `topic` finds repositories tagged with the query.
fn repository_searches(query: &str) -> Vec<(&'static str, String, usize)> {
	if normalize(query).is_empty() {
		return Vec::new();
	}
	let mut searches = vec![
		(
			"flake",
			format!("{query} flake in:name,description,topics archived:false"),
			20,
		),
		("name", format!("{query} in:name archived:false"), 20),
	];
	if is_github_login(query) {
		searches.push((
			"owner",
			format!("user:{query} nix in:name,description,topics archived:false"),
			10,
		));
	}
	if let Some(topic) = github_topic(query) {
		searches.push(("topic", format!("topic:{topic} archived:false"), 10));
	}
	searches
}

fn is_github_login(value: &str) -> bool {
	!value.is_empty()
		&& value.len() <= 39
		&& !value.starts_with('-')
		&& !value.ends_with('-')
		&& !value.contains("--")
		&& value
			.chars()
			.all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

fn github_topic(value: &str) -> Option<String> {
	let topic = value.to_ascii_lowercase();
	(!topic.is_empty()
		&& topic.len() <= 50
		&& !topic.starts_with('-')
		&& topic
			.chars()
			.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'))
	.then_some(topic)
}

/// Runs every repository search, and looks up the named repository, in one
/// GraphQL request.
async fn search_repositories(query: &str, named: Option<&str>) -> Result<RepositorySearches> {
	let searches = repository_searches(query);
	let mut request = GraphqlQuery::default();
	for (alias, search, first) in &searches {
		request.search(alias, search.clone(), *first);
	}
	if let Some(repo) = named {
		request.repository("named", repo);
	}
	let mut data = request.run().await?;
	let mut found = Vec::new();
	for (alias, _, _) in searches {
		let nodes = data
			.get_mut(alias)
			.and_then(|search| search.get_mut("nodes"))
			.map(serde_json::Value::take)
			.and_then(|nodes| serde_json::from_value::<Vec<serde_json::Value>>(nodes).ok())
			.unwrap_or_default();
		found.extend(
			nodes
				.into_iter()
				.filter_map(|node| serde_json::from_value::<RepositoryNode>(node).ok()),
		);
	}
	let named = data
		.get_mut("named")
		.map(serde_json::Value::take)
		.and_then(|node| serde_json::from_value(node).ok());
	Ok(RepositorySearches { found, named })
}

/// Looks repositories up by the names other flakes or the code index use for
/// them, keyed by that name in lowercase. GitHub answers with the current name
/// of a renamed repository, and leaves out one that no longer exists.
async fn repository_metadata(names: &[String]) -> Result<HashMap<String, RepositoryNode>> {
	let mut found = HashMap::new();
	let names: Vec<&String> = names.iter().filter(|name| valid_repo_name(name)).collect();
	for chunk in names.chunks(50) {
		let mut request = GraphqlQuery::default();
		for (index, name) in chunk.iter().enumerate() {
			request.repository(&format!("r{index}"), name);
		}
		let mut data = request.run().await?;
		for (index, name) in chunk.iter().enumerate() {
			if let Some(node) = data
				.get_mut(format!("r{index}"))
				.map(serde_json::Value::take)
				.and_then(|node| serde_json::from_value::<RepositoryNode>(node).ok())
			{
				found.insert(name.to_lowercase(), node);
			}
		}
	}
	Ok(found)
}

/// A GraphQL request built from fixed fields, with every user-supplied string
/// passed as a variable.
#[derive(Default)]
struct GraphqlQuery {
	declarations: Vec<String>,
	fields: Vec<String>,
	variables: Vec<(String, String)>,
}

impl GraphqlQuery {
	fn variable(&mut self, name: String, value: String) -> String {
		self.declarations.push(format!("${name}: String!"));
		self.variables.push((name.clone(), value));
		format!("${name}")
	}

	fn search(&mut self, alias: &str, query: String, first: usize) {
		let query = self.variable(alias.to_string(), query);
		self.fields.push(format!(
			"{alias}: search(type: REPOSITORY, query: {query}, first: {first}) {{ nodes {{ ...Repo }} }}"
		));
	}

	fn repository(&mut self, alias: &str, repo: &str) {
		let Some((owner, name)) = repo.split_once('/') else {
			return;
		};
		let owner = self.variable(format!("{alias}Owner"), owner.to_string());
		let name = self.variable(format!("{alias}Name"), name.to_string());
		self.fields.push(format!(
			"{alias}: repository(owner: {owner}, name: {name}) {{ ...Repo }}"
		));
	}

	async fn run(self) -> Result<serde_json::Value> {
		if self.fields.is_empty() {
			return Ok(serde_json::Value::Null);
		}
		let query = format!(
			"query({}) {{ {} }} {REPOSITORY_FRAGMENT}",
			self.declarations.join(", "),
			self.fields.join(" ")
		);
		gh_graphql(&query, &self.variables).await
	}
}

const REPOSITORY_FRAGMENT: &str = "fragment Repo on Repository { nameWithOwner stargazerCount \
	isFork isArchived flake: object(expression: \"HEAD:flake.nix\") { __typename } \
	defaultBranchRef { target { oid } } }";

/// Turns everything the searches found into candidates under each
/// repository's current name. Code-search hits and the inputs their flakes
/// reference arrive by name alone, so one lookup supplies their metadata.
async fn gather_candidates(
	query: &str,
	code_items: Vec<CodeSearchItem>,
	searches: RepositorySearches,
) -> Result<Vec<Candidate>> {
	let mut sightings: Vec<(String, Sighting)> = Vec::new();
	let mut known: HashMap<String, RepositoryNode> = HashMap::new();
	if let Some(node) = searches.named {
		sightings.push((node.name_with_owner.clone(), Sighting::Named));
		known.insert(node.name_with_owner.to_lowercase(), node);
	}
	for node in searches.found {
		sightings.push((node.name_with_owner.clone(), Sighting::Search));
		known.insert(node.name_with_owner.to_lowercase(), node);
	}
	for (position, item) in code_items.into_iter().enumerate() {
		let consumer = item.repository.full_name;
		let mut references: Vec<String> = item
			.text_matches
			.iter()
			.flat_map(|matched| github_references(&matched.fragment))
			.filter(|reference| !reference.eq_ignore_ascii_case(&consumer))
			.filter(|reference| repository_relevance(query, reference) > 0)
			.collect();
		references.sort_by_key(|reference| reference.to_lowercase());
		references.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
		sightings.extend(
			references
				.into_iter()
				.map(|reference| (reference, Sighting::Reference)),
		);
		let fragment = item
			.text_matches
			.first()
			.map(|matched| compact_fragment(&matched.fragment));
		sightings.push((consumer, Sighting::Code { position, fragment }));
	}

	let mut unknown: Vec<String> = sightings
		.iter()
		.map(|(name, _)| name.clone())
		.filter(|name| !known.contains_key(&name.to_lowercase()))
		.collect();
	unknown.sort_by_key(|name| name.to_lowercase());
	unknown.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
	known.extend(repository_metadata(&unknown).await?);

	let mut candidates = BTreeMap::new();
	for (name, sighting) in sightings {
		if let Some(node) = known.get(&name.to_lowercase()) {
			insert_candidate(&mut candidates, node, sighting);
		}
	}
	Ok(candidates.into_values().collect())
}

/// Records one way a repository was found. Sightings of the same repository
/// under an old name merge, because the metadata carries its current name.
/// Repositories without a root `flake.nix` are skipped before they cost an
/// evaluation.
fn insert_candidate(
	candidates: &mut BTreeMap<String, Candidate>,
	node: &RepositoryNode,
	sighting: Sighting,
) {
	if !node.has_root_flake() {
		return;
	}
	let candidate = candidates
		.entry(node.name_with_owner.to_lowercase())
		.or_insert_with(|| Candidate {
			repo: node.name_with_owner.clone(),
			match_fragment: None,
			stars: node.stargazer_count,
			fork: node.is_fork,
			archived: node.is_archived,
			revision: node.revision(),
			named: false,
			code_position: None,
			references: 0,
		});
	match sighting {
		Sighting::Named => candidate.named = true,
		// Relevance, owner matches included, is scored from the name itself;
		// a repository search only has to bring the repository in.
		Sighting::Search => {}
		Sighting::Reference => candidate.references += 1,
		Sighting::Code { position, fragment } => {
			candidate.code_position = Some(
				candidate
					.code_position
					.map_or(position, |known| known.min(position)),
			);
			if candidate.match_fragment.is_none() {
				candidate.match_fragment = fragment;
			}
		}
	}
}

/// Keeps the highest-scoring candidates for evaluation, holding back slots so
/// that code-search matches are not all crowded out by repository names.
fn select_candidates(query: &str, mut candidates: Vec<Candidate>) -> Vec<Candidate> {
	candidates.sort_by(|a, b| {
		initial_score(query, b)
			.cmp(&initial_score(query, a))
			.then_with(|| a.repo.cmp(&b.repo))
	});
	let mut code_left = candidates.iter().filter(|c| c.is_code_match()).count();
	let mut code_kept = 0;
	let mut kept = 0;
	candidates.retain(|candidate| {
		let reserved = RESERVED_CODE_CANDIDATES
			.saturating_sub(code_kept)
			.min(code_left);
		let keep = kept < MAX_FLAKE_CANDIDATES
			&& (candidate.is_code_match() || kept + reserved < MAX_FLAKE_CANDIDATES);
		if candidate.is_code_match() {
			code_left -= 1;
			code_kept += usize::from(keep);
		}
		kept += usize::from(keep);
		keep
	});
	candidates
}

async fn inspect_candidate(query: &str, candidate: Candidate) -> Option<RankedHit> {
	let repo_url = format!("https://github.com/{}", candidate.repo);
	let project = is_project(query, &candidate);
	match inspect_flake(
		&candidate.repo,
		candidate.revision.as_deref(),
		SEARCH_EVALUATION_WAIT,
		project,
	)
	.await
	{
		Ok(mut inspection) => {
			let score = evaluated_score(query, &candidate, &inspection)?;
			sort_packages(query, &mut inspection.packages);
			Some(RankedHit {
				score,
				hit: FlakeHit::from_inspection(
					candidate.repo,
					repo_url,
					candidate.match_fragment,
					candidate.revision,
					inspection,
				),
			})
		}
		// Large projects outlast the wait while Nix downloads them. They stay
		// listed with their outputs unknown, ranked by what is known, and the
		// evaluation carries on so a later search or opening the hit finds it
		// done. Anything else that slow has already been stopped.
		Err(error) if project && error.is::<EvaluationPending>() => {
			Some(pending_hit(query, candidate))
		}
		Err(_) => None,
	}
}

fn repository_name_score(query: &str, repo: &str) -> u64 {
	let query = normalize(query);
	let name = repo.rsplit('/').next().map(normalize).unwrap_or_default();
	if query.is_empty() || name.is_empty() {
		0
	} else if name == query {
		500
	} else if name.starts_with(&query) {
		400
	} else if name.contains(&query) {
		300
	} else {
		0
	}
}

/// How closely a repository's name, or failing that its owner's, matches the
/// query. An owner named exactly like the query, as in `catppuccin/nix` for
/// `catppuccin`, ranks just below a repository name containing it.
fn repository_relevance(query: &str, repo: &str) -> u64 {
	let owner = repo.split('/').next().map(normalize).unwrap_or_default();
	let owner_score = if !owner.is_empty() && owner == normalize(query) {
		OWNER_MATCH_SCORE
	} else {
		0
	};
	repository_name_score(query, repo).max(owner_score)
}

/// Everything about a candidate except its relevance to the query: how many
/// stars it has, how many of the consumer flakes found take it as an input,
/// where the code index placed it, and whether it is a fork or archived.
fn standing(candidate: &Candidate) -> i64 {
	if candidate.named {
		return NAMED_REPOSITORY_SCORE;
	}
	let stars = (STAR_SCORE * ((candidate.stars + 1) as f64).log10()) as i64;
	let references = REFERENCE_SCORE * candidate.references.min(MAX_COUNTED_REFERENCES) as i64;
	let code = candidate
		.code_position
		.map_or(0, |position| 20 - position.min(20) as i64);
	let fork = if candidate.fork { FORK_PENALTY } else { 0 };
	let archived = if candidate.archived {
		ARCHIVED_PENALTY
	} else {
		0
	};
	stars + references + code - fork - archived
}

/// The score before evaluation, which picks the candidates to evaluate and
/// ranks those whose evaluation is still running.
fn initial_score(query: &str, candidate: &Candidate) -> i64 {
	standing(candidate) + repository_relevance(query, &candidate.repo) as i64
}

/// The score after evaluation, or `None` to drop the flake.
///
/// Relevance is the closer of the repository's name and its best-matching
/// output, never their sum: a flake named after the query gains nothing from
/// also exporting it, while a flake named otherwise is found by its outputs.
/// A flake with nothing installable is kept only when the query names its
/// repository, and then below every installable flake.
fn evaluated_score(
	query: &str,
	candidate: &Candidate,
	inspection: &FlakeInspection,
) -> Option<i64> {
	let relevance =
		repository_relevance(query, &candidate.repo).max(best_output_score(query, inspection));
	let score = standing(candidate) + relevance as i64;
	if inspection.packages.is_empty() && inspection.modules.is_empty() {
		return (candidate.named || repository_name_score(query, &candidate.repo) == 500)
			.then_some(score - NOTHING_INSTALLABLE_PENALTY);
	}
	Some(score)
}

/// The score of the evaluated package or module whose name best matches the
/// query, or 0 when none does. `default` names nothing, so it cannot match.
fn best_output_score(query: &str, inspection: &FlakeInspection) -> u64 {
	let packages = inspection
		.packages
		.iter()
		.map(|package| package.attr.as_str());
	let modules = inspection
		.modules
		.iter()
		.filter_map(|path| path.split_once('.').map(|(_, name)| name));
	packages
		.chain(modules)
		.filter(|name| *name != "default")
		.map(|name| output_name_score(query, name))
		.max()
		.unwrap_or(0)
}

fn output_name_score(query: &str, name: &str) -> u64 {
	let query = normalize(query);
	let name = normalize(name);
	if query.is_empty() || name.is_empty() {
		0
	} else if name == query {
		400
	} else if name.starts_with(&query) {
		300
	} else if name.contains(&query) {
		200
	} else if names_are_similar(&query, &name) {
		100
	} else {
		0
	}
}

/// Catches a shortened name (`zen` for `zen-browser`) and a small typo
/// (`ripgerp` for `ripgrep`) in two already normalized names.
fn names_are_similar(query: &str, name: &str) -> bool {
	let (query_len, name_len) = (query.len(), name.len());
	if name_len >= 3 && (query.starts_with(name) || query.ends_with(name)) {
		return true;
	}
	let allowed = match query_len {
		0..=3 => return false,
		4..=7 => 1,
		_ => 2,
	};
	query_len.abs_diff(name_len) <= allowed && edit_distance(query, name) <= allowed
}

/// Edit distance counting an adjacent swap as one edit. Normalized names are
/// ASCII, so this can work on bytes.
fn edit_distance(a: &str, b: &str) -> usize {
	let (a, b) = (a.as_bytes(), b.as_bytes());
	let mut before_previous = vec![0; b.len() + 1];
	let mut previous: Vec<usize> = (0..=b.len()).collect();
	for (i, a_byte) in a.iter().enumerate() {
		let mut current = vec![i + 1; b.len() + 1];
		for (j, b_byte) in b.iter().enumerate() {
			let substitution = previous[j] + usize::from(a_byte != b_byte);
			current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
			if i > 0 && j > 0 && a[i - 1] == *b_byte && *a_byte == b[j - 1] {
				current[j + 1] = current[j + 1].min(before_previous[j - 1] + 1);
			}
		}
		before_previous = previous;
		previous = current;
	}
	previous[b.len()]
}

fn normalize(value: &str) -> String {
	value
		.chars()
		.filter(|ch| ch.is_ascii_alphanumeric())
		.flat_map(char::to_lowercase)
		.collect()
}

fn valid_repo_name(repo: &str) -> bool {
	repo.split_once('/').is_some_and(|(owner, name)| {
		[owner, name].iter().all(|part| {
			!part.is_empty()
				&& part
					.chars()
					.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
		})
	})
}

/// A search stopped waiting for this evaluation.
#[derive(Debug, thiserror::Error)]
#[error("github:{0} is still being evaluated")]
struct EvaluationPending(String);

/// An evaluation's result once it has one.
type Outcome = Option<Result<FlakeInspection, String>>;

/// One evaluation, shared by every search and detail view that waits on it.
#[derive(Clone)]
struct Evaluation {
	outcome: watch::Receiver<Outcome>,
	task: AbortHandle,
	/// Set once any waiter asks the evaluation to outlive its wait.
	keep: Arc<AtomicBool>,
	/// Waiters still waiting. Changed only under the `evaluations` lock.
	waiting: Arc<AtomicUsize>,
}

/// Evaluations by repository and revision. A finished one is the cache for the
/// rest of the process. A failed one is removed so a later search retries it.
fn evaluations() -> &'static std::sync::Mutex<HashMap<String, Evaluation>> {
	static EVALUATIONS: OnceLock<std::sync::Mutex<HashMap<String, Evaluation>>> = OnceLock::new();
	EVALUATIONS.get_or_init(Default::default)
}

fn lock_evaluations() -> std::sync::MutexGuard<'static, HashMap<String, Evaluation>> {
	evaluations()
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Bounds the `nix` processes running at once across every search, since an
/// evaluation can outlive the search that started it.
fn evaluation_slots() -> &'static Semaphore {
	static SLOTS: OnceLock<Semaphore> = OnceLock::new();
	SLOTS.get_or_init(|| Semaphore::new(MAX_RUNNING_EVALUATIONS))
}

/// Evaluates a flake at `revision`, or at the repository's current `HEAD`,
/// waiting at most `wait` for the result.
///
/// With `keep_if_slow`, an evaluation that outlasts the wait carries on, so the
/// download Nix started is not thrown away: the next search, or opening the
/// hit, finds it further along or done. Otherwise, and whenever the wait is
/// cancelled first, as a superseded search is, the evaluation stops once
/// nothing waits on it, which frees its slot for evaluations that matter more.
async fn inspect_flake(
	repo: &str,
	revision: Option<&str>,
	wait: Duration,
	keep_if_slow: bool,
) -> Result<FlakeInspection> {
	if !valid_repo_name(repo) {
		bail!("invalid GitHub repository name: {repo}");
	}
	let revision = match revision {
		Some(revision) => revision.to_string(),
		None => repository_revision(repo).await?,
	};
	let key = format!("{repo}@{revision}");
	let waiter = {
		let mut evaluations = lock_evaluations();
		let evaluation = evaluations
			.entry(key.clone())
			.or_insert_with(|| start_evaluation(key.clone(), repo.to_string(), revision))
			.clone();
		evaluation.waiting.fetch_add(1, Ordering::SeqCst);
		Waiter { key, evaluation }
	};
	let mut outcome = waiter.evaluation.outcome.clone();
	match timeout(wait, outcome.wait_for(Option::is_some)).await {
		Err(_) => {
			if keep_if_slow {
				waiter.evaluation.keep.store(true, Ordering::SeqCst);
			}
			Err(EvaluationPending(repo.to_string()).into())
		}
		Ok(Err(_)) => bail!("the evaluation of github:{repo} stopped"),
		Ok(Ok(done)) => match &*done {
			Some(Ok(inspection)) => Ok(inspection.clone()),
			Some(Err(error)) => Err(anyhow!("{error}")),
			None => bail!("the evaluation of github:{repo} stopped"),
		},
	}
}

/// A wait on an evaluation. When the last waiter leaves an unfinished
/// evaluation that no waiter asked to keep, by timing out or by being
/// cancelled with its search, the evaluation is aborted and its `nix` process
/// killed.
struct Waiter {
	key: String,
	evaluation: Evaluation,
}

impl Drop for Waiter {
	fn drop(&mut self) {
		let mut evaluations = lock_evaluations();
		let last = self.evaluation.waiting.fetch_sub(1, Ordering::SeqCst) == 1;
		if !last
			|| self.evaluation.keep.load(Ordering::SeqCst)
			|| self.evaluation.outcome.borrow().is_some()
		{
			return;
		}
		self.evaluation.task.abort();
		if evaluations
			.get(&self.key)
			.is_some_and(|current| Arc::ptr_eq(&current.keep, &self.evaluation.keep))
		{
			evaluations.remove(&self.key);
		}
	}
}

fn start_evaluation(key: String, repo: String, revision: String) -> Evaluation {
	let (sender, outcome) = watch::channel(None);
	let keep = Arc::new(AtomicBool::new(false));
	let identity = keep.clone();
	let task = tokio::spawn(async move {
		let result = async {
			let _slot = evaluation_slots().acquire().await?;
			evaluate_flake(&repo, &revision).await
		}
		.await
		.map_err(|error| format!("{error:#}"));
		if result.is_err() {
			let mut evaluations = lock_evaluations();
			if evaluations
				.get(&key)
				.is_some_and(|current| Arc::ptr_eq(&current.keep, &identity))
			{
				evaluations.remove(&key);
			}
		}
		sender.send_replace(Some(result));
	});
	Evaluation {
		outcome,
		task: task.abort_handle(),
		keep,
		waiting: Arc::new(AtomicUsize::new(0)),
	}
}

/// Runs the evaluation itself. The `nix` process is killed with its task:
/// when the evaluation is aborted, when it passes `EVALUATION_LIMIT`, and when
/// the program exits.
async fn evaluate_flake(repo: &str, revision: &str) -> Result<FlakeInspection> {
	let system = nix_system().context("unsupported platform for flake package inspection")?;
	let expression = format!(
		r#"
let
	flake = builtins.getFlake "github:{repo}/{revision}";
	packages =
		if flake ? packages && builtins.hasAttr "{system}" flake.packages
		then builtins.getAttr "{system}" flake.packages
		else {{}};
	is_derivation = attr:
		let result = builtins.tryEval ((builtins.getAttr attr packages).type or null);
		in result.success && result.value == "derivation";
	module_attrs = name:
		let result = builtins.tryEval (builtins.attrNames (builtins.getAttr name flake));
		in if builtins.hasAttr name flake && result.success then result.value else [];
in {{
	system = "{system}";
	output_names = builtins.attrNames flake;
	package_attrs = builtins.filter is_derivation (builtins.attrNames packages);
	nixos_modules = module_attrs "nixosModules";
	home_manager_modules = module_attrs "homeManagerModules";
	home_modules = module_attrs "homeModules";
}}
"#
	);
	let command = Command::new("nix")
		.args(["eval", "--json", "--expr", &expression])
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.output();
	let output = timeout(EVALUATION_LIMIT, command)
		.await
		.with_context(|| format!("timed out evaluating github:{repo}"))?
		.context("running `nix eval`")?;
	if !output.status.success() {
		bail!(
			"Nix flake evaluation failed for github:{repo}: {}",
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	let evaluated: EvaluatedOutputs = serde_json::from_slice(&output.stdout)
		.with_context(|| format!("parsing evaluated outputs for github:{repo}"))?;
	Ok(inspection_from_evaluation(evaluated))
}

async fn repository_revision(repo: &str) -> Result<String> {
	let raw = gh_api(vec![
		"-H".into(),
		"Accept: application/vnd.github+json".into(),
		format!("repos/{repo}/commits/HEAD"),
	])
	.await?;
	let commit: GitHubCommit = serde_json::from_slice(&raw)
		.with_context(|| format!("parsing the HEAD revision for github:{repo}"))?;
	Ok(commit.sha)
}

fn nix_system() -> Option<&'static str> {
	match (std::env::consts::ARCH, std::env::consts::OS) {
		("x86_64", "linux") => Some("x86_64-linux"),
		("aarch64", "linux") => Some("aarch64-linux"),
		("x86_64", "macos") => Some("x86_64-darwin"),
		("aarch64", "macos") => Some("aarch64-darwin"),
		_ => None,
	}
}

fn inspection_from_evaluation(evaluated: EvaluatedOutputs) -> FlakeInspection {
	let modules = [
		("nixosModules", evaluated.nixos_modules),
		("homeManagerModules", evaluated.home_manager_modules),
		("homeModules", evaluated.home_modules),
	]
	.into_iter()
	.flat_map(|(family, names)| {
		names
			.into_iter()
			.map(move |name| format!("{family}.{}", attr_name(&name)))
	})
	.collect();
	FlakeInspection {
		system: evaluated.system,
		output_names: evaluated.output_names,
		packages: evaluated
			.package_attrs
			.into_iter()
			.map(|attr| FlakePackage {
				name: attr.clone(),
				attr,
				version: String::new(),
			})
			.collect(),
		modules,
	}
}

fn flake_package_score(query: &str, package: &FlakePackage) -> u64 {
	let query = normalize(query);
	let attr = normalize(&package.attr);
	let name = normalize(&package.name);
	if attr == "default" && (name == query || name.starts_with(&query)) {
		450
	} else if attr == query {
		400
	} else if name == query {
		350
	} else if attr.starts_with(&query) || name.starts_with(&query) {
		250
	} else if attr.contains(&query) || name.contains(&query) {
		150
	} else {
		0
	}
}

fn sort_packages(query: &str, packages: &mut [FlakePackage]) {
	packages.sort_by(|a, b| {
		let a_default = a.attr == "default";
		let b_default = b.attr == "default";
		b_default
			.cmp(&a_default)
			.then_with(|| flake_package_score(query, b).cmp(&flake_package_score(query, a)))
			.then_with(|| b.version.cmp(&a.version))
			.then_with(|| a.attr.cmp(&b.attr))
	});
}

fn classify_output_names(inspection: &FlakeInspection) -> Vec<String> {
	const OUTPUTS: [(&str, &str); 7] = [
		("nixosModules", "NixOS modules"),
		("homeManagerModules", "Home Manager modules"),
		("homeModules", "Home Manager modules"),
		("overlays", "overlays"),
		("devShells", "dev shells"),
		("apps", "apps"),
		("formatter", "formatter"),
	];
	let mut outputs = Vec::new();
	if !inspection.packages.is_empty() {
		outputs.push("packages".to_string());
	}
	for (name, label) in OUTPUTS {
		if inspection.output_names.iter().any(|output| output == name)
			&& !outputs.iter().any(|output| output == label)
		{
			outputs.push(label.to_string());
		}
	}
	outputs
}

fn output_entries(inspection: &FlakeInspection) -> Vec<FlakeOutputEntry> {
	let mut entries: Vec<_> = inspection
		.packages
		.iter()
		.map(|package| FlakeOutputEntry {
			path: format!(
				"packages.{}.{}",
				inspection.system,
				attr_name(&package.attr)
			),
			kind: FlakeOutputKind::Package,
		})
		.collect();
	entries.extend(inspection.modules.iter().map(|path| FlakeOutputEntry {
		path: path.clone(),
		kind: if path.starts_with("nixosModules.") {
			FlakeOutputKind::NixosModule
		} else if path.starts_with("homeManagerModules.") {
			FlakeOutputKind::HomeManagerModule
		} else {
			FlakeOutputKind::HomeModule
		},
	}));
	for name in &inspection.output_names {
		let has_entries = match name.as_str() {
			"packages" => !inspection.packages.is_empty(),
			"nixosModules" | "homeManagerModules" | "homeModules" => inspection
				.modules
				.iter()
				.any(|path| path.starts_with(&format!("{name}."))),
			_ => false,
		};
		if !has_entries
			&& !matches!(
				name.as_str(),
				"outPath"
					| "lastModified"
					| "lastModifiedDate"
					| "rev"
					| "shortRev"
					| "narHash"
					| "_type"
					| "inputs"
					| "outputs"
					| "sourceInfo"
			) {
			entries.push(FlakeOutputEntry {
				path: name.clone(),
				kind: FlakeOutputKind::Other,
			});
		}
	}
	entries
}

fn github_references(fragment: &str) -> Vec<String> {
	let mut references = Vec::new();
	let mut remaining = fragment;
	while let Some(start) = remaining.find("github:") {
		remaining = &remaining[start + "github:".len()..];
		let path: String = remaining
			.chars()
			.take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/'))
			.collect();
		let mut segments = path.split('/');
		let Some(owner) = segments.next() else {
			continue;
		};
		let Some(repo) = segments.next() else {
			continue;
		};
		if !owner.is_empty() && !repo.is_empty() {
			let reference = format!("{owner}/{repo}");
			if !references.contains(&reference) {
				references.push(reference);
			}
		}
	}
	references
}

fn compact_fragment(fragment: &str) -> String {
	fragment.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Evaluates the selected flake and fetches its GitHub metadata.
pub async fn fetch_flake_details(hit: &FlakeHit) -> Result<FlakeDetails> {
	fetch_flake_details_with_overview(hit, |_| {}).await
}

/// Runs `fetch_flake_details`, handing `overview` what GitHub knows as soon as
/// it answers. A front-end can show that while Nix downloads the repository.
pub async fn fetch_flake_details_with_overview(
	hit: &FlakeHit,
	overview: impl FnOnce(FlakeOverview) + Send,
) -> Result<FlakeDetails> {
	let metadata = async {
		let fetched = fetch_flake_overview(hit).await?;
		overview(fetched.clone());
		Ok(fetched)
	};
	let outputs = async {
		if hit.evaluated {
			return Ok(hit.clone());
		}
		let inspection = inspect_flake(
			&hit.repo,
			hit.revision.as_deref(),
			DETAIL_EVALUATION_WAIT,
			true,
		)
		.await?;
		Ok::<_, anyhow::Error>(FlakeHit::evaluated(
			hit.repo.clone(),
			hit.match_fragment.clone(),
			hit.revision.clone(),
			inspection,
		))
	};
	let (metadata, hit) = tokio::try_join!(metadata, outputs)?;

	Ok(FlakeDetails {
		repo: metadata.repo,
		repo_url: metadata.repo_url,
		path: hit.path,
		description: metadata.description,
		stars: metadata.stars,
		topics: metadata.topics,
		homepage: metadata.homepage,
		default_branch: metadata.default_branch,
		pushed_at: metadata.pushed_at,
		archived: metadata.archived,
		inputs: metadata.inputs,
		outputs: hit.outputs,
		output_entries: hit.output_entries,
		packages: hit.packages,
		system: hit.system,
		modules: hit.modules,
		nixos_module: hit.nixos_module,
		home_manager_module: hit.home_manager_module,
	})
}

/// Fetches the repository and its flake source concurrently, then extracts
/// the public metadata and the declared inputs.
async fn fetch_flake_overview(hit: &FlakeHit) -> Result<FlakeOverview> {
	let metadata = gh_api(vec![
		"-H".into(),
		"Accept: application/vnd.github+json".into(),
		format!("repos/{}", hit.repo),
	]);
	let source = gh_api(vec![
		"-H".into(),
		"Accept: application/vnd.github.raw+json".into(),
		hit.content_url.clone(),
	]);
	let (metadata, source) = tokio::try_join!(metadata, source)?;
	let repository: Repository =
		serde_json::from_slice(&metadata).context("parsing GitHub repository response")?;
	let source = String::from_utf8(source).context("flake.nix was not valid UTF-8")?;

	Ok(FlakeOverview {
		repo: hit.repo.clone(),
		repo_url: hit.repo_url.clone(),
		description: repository
			.description
			.filter(|value| !value.trim().is_empty()),
		stars: repository.stargazers_count,
		topics: repository.topics,
		homepage: repository.homepage.filter(|value| !value.trim().is_empty()),
		default_branch: repository.default_branch,
		pushed_at: repository.pushed_at,
		archived: repository.archived,
		inputs: classify_inputs(&source),
	})
}

async fn gh_api(args: Vec<String>) -> Result<Vec<u8>> {
	let output = Command::new("gh")
		.arg("api")
		.args(args)
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.output()
		.await
		.map_err(github::spawn_error)?;
	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		if github::rejected(output.status.code(), &stderr) {
			return Err(AccessError::SignedOut.into());
		}
		bail!("GitHub API request failed: {}", stderr.trim());
	}
	Ok(output.stdout)
}

/// Runs a GraphQL query through `gh` and returns its `data`. `gh` exits with
/// an error when any part of a query fails, such as a lookup of a repository
/// that no longer exists, yet still prints the data for the rest, so the exit
/// status alone does not decide failure.
async fn gh_graphql(query: &str, variables: &[(String, String)]) -> Result<serde_json::Value> {
	let mut command = Command::new("gh");
	command
		.args(["api", "graphql", "-f"])
		.arg(format!("query={query}"));
	for (name, value) in variables {
		command.arg("-f").arg(format!("{name}={value}"));
	}
	let output = command
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.output()
		.await
		.map_err(github::spawn_error)?;
	let mut response: serde_json::Value =
		serde_json::from_slice(&output.stdout).unwrap_or_default();
	match response.get_mut("data").map(serde_json::Value::take) {
		Some(data) if !data.is_null() => Ok(data),
		_ => {
			let stderr = String::from_utf8_lossy(&output.stderr);
			if github::rejected(output.status.code(), &stderr) {
				return Err(AccessError::SignedOut.into());
			}
			bail!("GitHub GraphQL request failed: {}", stderr.trim());
		}
	}
}

fn classify_inputs(source: &str) -> Vec<String> {
	let Some(start) = source.find("inputs") else {
		return Vec::new();
	};
	let Some(open) = source[start..].find('{').map(|offset| start + offset) else {
		return Vec::new();
	};
	let Some(block) = balanced_block(source, open) else {
		return Vec::new();
	};

	let mut inputs = Vec::new();
	for line in block.lines() {
		let line = line.trim_start();
		if line.starts_with('#') || line.is_empty() {
			continue;
		}
		let name: String = line
			.chars()
			.take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-')
			.collect();
		if !name.is_empty() && !inputs.contains(&name) {
			inputs.push(name);
		}
	}
	inputs
}

fn balanced_block(source: &str, open: usize) -> Option<&str> {
	let mut depth = 0;
	for (offset, ch) in source[open..].char_indices() {
		match ch {
			'{' => depth += 1,
			'}' => {
				depth -= 1;
				if depth == 0 {
					return Some(&source[open + 1..open + offset]);
				}
			}
			_ => {}
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::time::Duration;

	use tokio::sync::watch;
	use tokio::time::timeout;

	use super::{
		BranchRef, Candidate, EvaluatedOutputs, Evaluation, EvaluationPending, FlakeDetails,
		FlakeHit, FlakeInspection, FlakePackage, GitObject, GitTarget, MAX_FLAKE_CANDIDATES,
		RESERVED_CODE_CANDIDATES, RepositoryNode, Sighting, best_output_score, classify_inputs,
		classify_output_names, compact_fragment, evaluated_score, github_references, initial_score,
		insert_candidate, inspect_flake, inspection_from_evaluation, is_project, is_relevant,
		lock_evaluations, output_entries, output_name_score, pending_hit, ranked_hits,
		repository_name_score, repository_reference, repository_searches, select_candidates,
	};
	use std::collections::BTreeMap;

	#[test]
	fn only_a_name_match_keeps_the_omniflake_index_out_of_a_search() {
		let hit = |repo: &str, package: &str| {
			let inspection = FlakeInspection {
				output_names: Vec::new(),
				packages: vec![FlakePackage {
					attr: package.into(),
					name: package.into(),
					version: "1".into(),
				}],
				system: "x86_64-linux".into(),
				modules: Vec::new(),
			};
			FlakeHit::from_inspection(repo.into(), String::new(), None, None, inspection)
		};

		assert!(is_relevant("rex", &hit("o/rex", "default")));
		assert!(is_relevant("rex", &hit("o/dotfiles", "rex")));
		assert!(!is_relevant("rex", &hit("o/dotfiles", "default")));
	}

	fn candidate(repo: &str, stars: u64) -> Candidate {
		Candidate {
			repo: repo.into(),
			match_fragment: None,
			stars,
			fork: false,
			archived: false,
			revision: None,
			named: false,
			code_position: None,
			references: 0,
		}
	}

	fn inspection(packages: &[&str], modules: &[&str]) -> FlakeInspection {
		FlakeInspection {
			output_names: Vec::new(),
			packages: packages
				.iter()
				.map(|attr| FlakePackage {
					attr: (*attr).into(),
					name: (*attr).into(),
					version: String::new(),
				})
				.collect(),
			system: "x86_64-linux".into(),
			modules: modules.iter().map(|path| (*path).into()).collect(),
		}
	}

	fn node(repo: &str, flake: bool) -> RepositoryNode {
		RepositoryNode {
			name_with_owner: repo.into(),
			stargazer_count: 10,
			is_fork: false,
			is_archived: false,
			flake: flake.then(|| GitObject {
				kind: "Blob".into(),
			}),
			default_branch_ref: Some(BranchRef {
				target: Some(GitTarget { oid: "abc".into() }),
			}),
		}
	}

	#[test]
	fn settling_a_hit_keeps_every_evaluated_field() {
		let evaluated = FlakeHit::evaluated(
			"owner/repo".into(),
			None,
			None,
			inspection(
				&["default"],
				&["nixosModules.default", "homeModules.default"],
			),
		);
		let details = FlakeDetails {
			repo: evaluated.repo.clone(),
			repo_url: evaluated.repo_url.clone(),
			path: evaluated.path.clone(),
			description: None,
			stars: 0,
			topics: Vec::new(),
			homepage: None,
			default_branch: "main".into(),
			pushed_at: None,
			archived: false,
			inputs: Vec::new(),
			outputs: evaluated.outputs.clone(),
			output_entries: evaluated.output_entries.clone(),
			packages: evaluated.packages.clone(),
			system: evaluated.system.clone(),
			modules: evaluated.modules.clone(),
			nixos_module: evaluated.nixos_module.clone(),
			home_manager_module: evaluated.home_manager_module.clone(),
		};
		let mut hit = FlakeHit::unevaluated("owner/repo".into(), String::new(), None, None);
		hit.settle(&details);
		assert!(hit.evaluated);
		assert_eq!(hit.outputs, evaluated.outputs);
		assert_eq!(hit.output_entries, evaluated.output_entries);
		assert_eq!(hit.nixos_module, evaluated.nixos_module);
		assert_eq!(hit.home_manager_module, evaluated.home_manager_module);
	}

	#[tokio::test]
	async fn a_cancelled_search_stops_only_evaluations_nothing_kept() {
		// A stand-in evaluation that never finishes, so no `nix` runs.
		let insert = |key: &str| {
			let (sender, outcome) = watch::channel(None);
			let task = tokio::spawn(async move {
				let _sender = sender;
				std::future::pending::<()>().await;
			});
			lock_evaluations().insert(
				key.to_string(),
				Evaluation {
					outcome,
					task: task.abort_handle(),
					keep: Arc::default(),
					waiting: Arc::default(),
				},
			);
		};

		// Cancelled before its wait ran out, as a superseded search is.
		insert("test/cancelled@rev");
		let cancelled = timeout(
			Duration::from_millis(10),
			inspect_flake("test/cancelled", Some("rev"), Duration::from_secs(60), true),
		)
		.await;
		assert!(cancelled.is_err());
		assert!(!lock_evaluations().contains_key("test/cancelled@rev"));

		insert("test/slow@rev");
		let slow = inspect_flake("test/slow", Some("rev"), Duration::from_millis(10), true).await;
		assert!(slow.is_err_and(|error| error.is::<EvaluationPending>()));
		assert!(lock_evaluations().contains_key("test/slow@rev"));
	}

	#[test]
	fn compacts_github_match_fragments_for_result_rows() {
		assert_eq!(
			compact_fragment("  inputs.nixpkgs.url =\n  \"github:NixOS/nixpkgs\";  "),
			"inputs.nixpkgs.url = \"github:NixOS/nixpkgs\";"
		);
	}

	#[test]
	fn extracts_upstream_github_references_without_branch_suffixes() {
		assert_eq!(
			github_references(
				"zen.url = \"github:0xc000022070/zen-browser-flake/beta\"; other = \"github:NixOS/nixpkgs\";"
			),
			["0xc000022070/zen-browser-flake", "NixOS/nixpkgs"]
		);
	}

	#[test]
	fn ranks_canonical_repository_names_above_consumer_repositories() {
		assert!(
			repository_name_score("zen-browser", "0xc000022070/zen-browser-flake")
				> repository_name_score("zen-browser", "Baitinq/nixos-config")
		);
	}

	#[test]
	fn classifies_evaluated_flake_properties() {
		assert_eq!(
			classify_inputs(
				r#"{
	inputs = {
		nixpkgs.url = "github:NixOS/nixpkgs";
		home-manager.url = "github:nix-community/home-manager";
	};
}"#
			),
			["nixpkgs", "home-manager"]
		);
		let inspection = FlakeInspection {
			system: "x86_64-linux".into(),
			output_names: vec![
				"packages".into(),
				"nixosModules".into(),
				"homeManagerModules".into(),
				"devShells".into(),
			],
			packages: vec![FlakePackage {
				attr: "default".into(),
				name: "bun".into(),
				version: "1.4.2".into(),
			}],
			modules: vec![
				"nixosModules.default".into(),
				"homeManagerModules.default".into(),
			],
		};

		assert_eq!(
			classify_output_names(&inspection),
			[
				"packages",
				"NixOS modules",
				"Home Manager modules",
				"dev shells"
			]
		);
		assert_eq!(
			output_entries(&inspection)
				.iter()
				.map(|entry| entry.path.as_str())
				.collect::<Vec<_>>(),
			[
				"packages.x86_64-linux.default",
				"nixosModules.default",
				"homeManagerModules.default",
				"devShells"
			]
		);
	}

	#[test]
	fn reads_repository_references_out_of_queries() {
		for query in [
			"sonorahq/sonora",
			"github:sonorahq/sonora",
			"github:sonorahq/sonora/main#default",
			"https://github.com/sonorahq/sonora",
			"https://github.com/sonorahq/sonora.git",
			"github.com/sonorahq/sonora/tree/main",
		] {
			assert_eq!(
				repository_reference(query).as_deref(),
				Some("sonorahq/sonora"),
				"{query}"
			);
		}
		for query in ["sonora", "music player", "a/b/c", "/sonora", "foo bar/baz"] {
			assert_eq!(repository_reference(query), None, "{query}");
		}
	}

	#[test]
	fn plans_owner_and_topic_searches_only_for_valid_names() {
		let aliases = |query| {
			repository_searches(query)
				.into_iter()
				.map(|(alias, _, _)| alias)
				.collect::<Vec<_>>()
		};
		assert_eq!(aliases("catppuccin"), ["flake", "name", "owner", "topic"]);
		assert_eq!(aliases("zen browser"), ["flake", "name"]);
		assert_eq!(aliases("-zen"), ["flake", "name"]);
		assert!(aliases("--").is_empty());
		assert_eq!(
			repository_searches("catppuccin")[2].1,
			"user:catppuccin nix in:name,description,topics archived:false"
		);
	}

	#[test]
	fn merges_sightings_under_the_current_repository_name() {
		// `LnL7/nix-darwin` was renamed; the lookup reports the current name,
		// so a reference by the old name and a code match on the new one are
		// one candidate.
		let current = node("nix-darwin/nix-darwin", true);
		let mut candidates = BTreeMap::new();
		insert_candidate(&mut candidates, &current, Sighting::Reference);
		insert_candidate(
			&mut candidates,
			&current,
			Sighting::Code {
				position: 3,
				fragment: Some("darwin".into()),
			},
		);
		insert_candidate(&mut candidates, &current, Sighting::Reference);
		insert_candidate(
			&mut candidates,
			&node("owner/no-flake", false),
			Sighting::Search,
		);

		assert_eq!(candidates.len(), 1);
		let merged = &candidates["nix-darwin/nix-darwin"];
		assert_eq!(merged.references, 2);
		assert_eq!(merged.code_position, Some(3));
		assert_eq!(merged.revision.as_deref(), Some("abc"));
	}

	#[test]
	fn ranks_projects_above_forks_consumers_and_copies() {
		let installable = inspection(&["default"], &[]);
		let score = |query: &str, candidate: &Candidate, inspection: &FlakeInspection| {
			evaluated_score(query, candidate, inspection).unwrap()
		};

		// A starless fork with the same name loses to the original.
		let fork = Candidate {
			fork: true,
			..candidate("JordanForks/helix", 1)
		};
		assert!(
			score(
				"helix",
				&candidate("helix-editor/helix", 40_000),
				&installable
			) > score("helix", &fork, &inspection(&["helix"], &[]))
		);

		// A copy exporting the query by name does not beat the original that
		// consumer flakes depend on, since name and output relevance do not add.
		let original = Candidate {
			references: 3,
			..candidate("0xc000022070/zen-browser-flake", 1_078)
		};
		assert!(
			score("zen-browser", &original, &inspection(&["beta"], &[]))
				> score(
					"zen-browser",
					&candidate("youwen5/zen-browser-flake", 174),
					&inspection(&["zen-browser"], &[])
				)
		);

		// A personal configuration exporting a module of that name loses to the
		// project.
		assert!(
			score(
				"stylix",
				&candidate("nix-community/stylix", 2_488),
				&installable
			) > score(
				"stylix",
				&candidate("MortenMunk/nixos", 5),
				&inspection(&[], &["nixosModules.stylix"])
			)
		);

		// An owner named like the query counts.
		assert!(
			initial_score("catppuccin", &candidate("catppuccin/nix", 776))
				> initial_score("catppuccin", &candidate("someone/dotfiles", 776))
		);
	}

	#[test]
	fn lists_projects_before_evaluation_and_settles_them_in_place() {
		let project = candidate("helix-editor/helix", 40_000);
		let consumer = Candidate {
			code_position: Some(0),
			..candidate("someone/dotfiles", 3)
		};
		assert!(is_project("helix", &project) && !is_project("helix", &consumer));

		let mut provisional = BTreeMap::new();
		provisional.insert(project.repo.clone(), pending_hit("helix", project));
		let settled = [pending_hit("helix", consumer)];
		let hits = ranked_hits(&settled, &provisional);
		assert_eq!(
			hits.iter().map(|hit| hit.repo.as_str()).collect::<Vec<_>>(),
			["helix-editor/helix", "someone/dotfiles"]
		);
		assert!(!hits[0].evaluated);
		assert_eq!(hits[0].repo_url, "https://github.com/helix-editor/helix");
	}

	#[test]
	fn keeps_a_flake_with_nothing_installable_only_when_named() {
		let nothing = inspection(&[], &[]);
		let exact = candidate("oven-sh/bun", 80_000);
		let exact_score = evaluated_score("bun", &exact, &nothing).unwrap();
		assert!(
			exact_score
				< evaluated_score(
					"bun",
					&candidate("a/bun-overlay", 0),
					&inspection(&["bun"], &[])
				)
				.unwrap()
		);
		assert_eq!(
			evaluated_score("bun", &candidate("someone/bun-dotfiles", 0), &nothing),
			None
		);
		let named = Candidate {
			named: true,
			..candidate("someone/anything", 0)
		};
		assert!(evaluated_score("bun", &named, &nothing).is_some());
	}

	#[test]
	fn grades_output_names_by_similarity() {
		let scores = [
			"zen-browser",
			"zen-browser-beta",
			"my-zen-browser",
			"zen",
			"zenbrowsr",
		]
		.map(|name| output_name_score("zen-browser", name));
		assert_eq!(scores[0], output_name_score("zen-browser", "zen_browser"));
		assert!(scores[0] > scores[1] && scores[1] > scores[2] && scores[2] > scores[3]);
		assert_eq!(scores[3], scores[4]);

		assert_eq!(output_name_score("ripgerp", "ripgrep"), 100);
		assert_eq!(output_name_score("zen-browser", "firefox"), 0);
		assert_eq!(output_name_score("bun", "bat"), 0);
		assert_eq!(output_name_score("cargo", "go"), 0);
	}

	#[test]
	fn scores_outputs_behind_default_and_in_modules() {
		assert_eq!(
			best_output_score("bun", &inspection(&["default", "bun"], &[])),
			400
		);
		assert_eq!(
			best_output_score("bun", &inspection(&[], &["homeModules.bun"])),
			400
		);
		assert_eq!(
			best_output_score(
				"default",
				&inspection(&["default"], &["nixosModules.default"])
			),
			0
		);

		// A flake named otherwise is found by its outputs.
		assert!(
			evaluated_score(
				"bun",
				&candidate("a/overlay", 0),
				&inspection(&["bun"], &[])
			) > evaluated_score(
				"bun",
				&candidate("a/overlay", 0),
				&inspection(&["node"], &[])
			)
		);
	}

	#[test]
	fn reserves_evaluation_slots_for_code_matches() {
		// Repository-name matches outscore code matches named otherwise.
		let candidate = |index: u64, code_match: bool| Candidate {
			code_position: code_match.then_some(index as usize),
			..candidate(
				&if code_match {
					format!("owner/repo-{index}")
				} else {
					format!("owner/query-{index}")
				},
				index,
			)
		};
		let code_kept = |candidates: Vec<Candidate>| {
			let selected = select_candidates("query", candidates);
			assert!(selected.len() <= MAX_FLAKE_CANDIDATES);
			(
				selected.len(),
				selected.iter().filter(|c| c.is_code_match()).count(),
			)
		};

		let crowded = (0..20)
			.map(|index| candidate(index, false))
			.chain((0..20).map(|index| candidate(index, true)))
			.collect();
		assert_eq!(
			code_kept(crowded),
			(MAX_FLAKE_CANDIDATES, RESERVED_CODE_CANDIDATES)
		);

		// Unused reservations go back to the other candidates.
		let few_code_matches = (0..20)
			.map(|index| candidate(index, false))
			.chain((0..2).map(|index| candidate(index, true)))
			.collect();
		assert_eq!(code_kept(few_code_matches), (MAX_FLAKE_CANDIDATES, 2));
	}

	#[test]
	fn converts_current_system_package_attributes_into_installable_outputs() {
		let inspection = inspection_from_evaluation(EvaluatedOutputs {
			system: "x86_64-linux".into(),
			output_names: vec!["devShells".into(), "packages".into()],
			package_attrs: vec!["bun".into(), "default".into()],
			nixos_modules: vec!["default".into(), "server".into()],
			home_manager_modules: vec![],
			home_modules: vec!["desktop".into()],
		});

		assert_eq!(inspection.packages.len(), 2);
		assert!(
			inspection
				.packages
				.iter()
				.all(|package| package.name == package.attr)
		);
		assert_eq!(
			inspection.modules,
			[
				"nixosModules.default",
				"nixosModules.server",
				"homeModules.desktop"
			]
		);
	}

	#[tokio::test]
	#[ignore = "requires authenticated gh access and Nix evaluation"]
	async fn for_repo_evaluates_the_flake_it_names() {
		// `fetch_flake_details` reads these fields straight off the hit, so a
		// `for_repo` that skipped evaluation would describe every named
		// repository as having nothing installable.
		let hit = super::FlakeHit::for_repo("nix-community/nix-index-database")
			.await
			.unwrap();

		assert_eq!(hit.nixos_module.as_deref(), Some("nixosModules.default"));
		assert_eq!(
			hit.home_manager_module.as_deref(),
			Some("homeModules.default")
		);
		assert!(hit.packages.iter().any(|package| package.attr == "default"));
		assert!(hit.outputs.iter().any(|output| output == "NixOS modules"));
	}

	#[tokio::test]
	#[ignore = "requires authenticated gh access and consumes GitHub search quota"]
	async fn live_zen_browser_search_promotes_the_upstream_flake() {
		let hits = super::search_flakes("zen-browser").await.unwrap();

		assert_eq!(
			hits.first().map(|hit| hit.repo.as_str()),
			Some("0xc000022070/zen-browser-flake")
		);
	}

	#[tokio::test]
	#[ignore = "requires authenticated gh access and consumes GitHub search quota"]
	async fn live_named_repository_search_puts_that_repository_first() {
		for query in ["sonorahq/sonora", "sonora"] {
			let hits = super::search_flakes(query).await.unwrap();

			assert_eq!(
				hits.first().map(|hit| hit.repo.as_str()),
				Some("sonorahq/sonora"),
				"{query}"
			);
		}
	}

	#[tokio::test]
	#[ignore = "requires authenticated gh access, Nix evaluation, and GitHub search quota"]
	async fn live_bun_search_finds_an_installable_community_flake() {
		let hits = super::search_flakes("bun").await.unwrap();

		// `oven-sh/bun` exports nothing installable. It may be listed, named
		// exactly by the query, but below every installable flake once
		// evaluated.
		if let Some(upstream) = hits
			.iter()
			.position(|hit| hit.repo == "oven-sh/bun" && hit.evaluated)
		{
			assert!(
				hits[upstream..]
					.iter()
					.all(|hit| hit.packages.is_empty() && hit.modules.is_empty())
			);
		}
		assert!(
			hits.first()
				.and_then(|hit| hit.packages.first())
				.is_some_and(|package| package.attr == "default")
		);
		assert!(
			hits.first()
				.is_some_and(|hit| hit.packages.iter().any(|package| package.attr == "bun"))
		);
	}
}
