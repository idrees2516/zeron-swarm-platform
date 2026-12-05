//! Code search over *online* repositories: ripgrep specific parts of GitHub
//! repos without cloning everything.
//!
//! Three tiers, in order:
//! 1. **Sourcegraph stream API** — anonymous, regex-capable, no key
//!    (`sourcegraph.com/.api/search/stream`).
//! 2. **GitHub code search API** — repo-scoped, needs `GITHUB_TOKEN`
//!    (10 req/min, 1,000-result ceilings).
//! 3. **Shallow clone + ripgrep-as-a-library** — exact, multi-file,
//!    gitignore-aware; the ripgrep crates (`grep-searcher`, `grep-regex`,
//!    `ignore`) running over a `git clone --depth 1` of the target repo.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks};
use zeron_swarm::CodeHit;

pub struct CodeSearchService {
    http: reqwest::Client,
    github_token: Option<String>,
}

impl CodeSearchService {
    pub fn from_env() -> Self {
        Self {
            http: reqwest::Client::builder()
                .user_agent(concat!(
                    "zeron-swarm/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/zeronsh/zeron)"
                ))
                .build()
                .expect("reqwest client"),
            github_token: std::env::var("GITHUB_TOKEN")
                .or_else(|_| std::env::var("ZERON_GITHUB_TOKEN"))
                .ok()
                .filter(|value| !value.trim().is_empty()),
        }
    }

    /// Search online code. `repo` may be `owner/name`, an absolute local
    /// path (searched directly with ripgrep), or `None` for a global search.
    pub async fn search(&self, query: &str, repo: Option<&str>, limit: usize) -> Result<Vec<CodeHit>> {
        let limit = limit.clamp(1, 100);
        if let Some(repo) = repo.filter(|repo| !repo.trim().is_empty()) {
            let repo = repo.trim();
            if Path::new(repo).exists() {
                return search_dir(repo, repo, query, limit);
            }
            if repo.starts_with("http://") || repo.starts_with("https://") {
                bail!("pass repos as owner/name, not URLs: {repo}");
            }
            if !repo.contains('/') || repo.contains(' ') {
                bail!("repo must look like owner/name: {repo}");
            }
            if self.github_token.is_some() {
                match self.github(query, Some(repo), limit).await {
                    Ok(hits) if !hits.is_empty() => return Ok(hits),
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "github code search failed; cloning instead")
                    }
                }
            }
            return search_github_repo(repo, query, limit).await;
        }
        self.sourcegraph(query, limit).await
    }

    /// Anonymous Sourcegraph streaming search (SSE).
    pub async fn sourcegraph(&self, query: &str, limit: usize) -> Result<Vec<CodeHit>> {
        let search = format!("context:global {query} patternType:literal count:{limit}");
        let url = format!(
            "https://sourcegraph.com/.api/search/stream?q={}",
            crate::web::urlencode(&search)
        );
        let response = self
            .http
            .get(url)
            .header("accept", "text/event-stream")
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .context("sourcegraph search request")?;
        let status = response.status();
        if !status.is_success() {
            bail!("sourcegraph search {status}");
        }
        let mut hits = Vec::new();
        let mut buffer = String::new();
        let mut stream = response.bytes_stream();
        let mut in_matches = false;
        while let Some(chunk) = stream.next().await {
            buffer.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(pos) = buffer.find('\n') {
                let line: String = buffer.drain(..=pos).collect();
                let line = line.trim_end_matches(['\n', '\r']);
                if let Some(event) = line.strip_prefix("event: ") {
                    in_matches = event.trim() == "matches";
                } else if let Some(data) = line.strip_prefix("data: ") {
                    if !in_matches {
                        continue;
                    }
                    parse_sourcegraph_matches(data, &mut hits, limit);
                    if hits.len() >= limit {
                        hits.truncate(limit);
                        return Ok(hits);
                    }
                }
            }
        }
        Ok(hits)
    }

    /// GitHub code search API (requires a token; 10 req/min, ≤100/page).
    pub async fn github(&self, query: &str, repo: Option<&str>, limit: usize) -> Result<Vec<CodeHit>> {
        let Some(token) = &self.github_token else {
            bail!("GitHub code search needs GITHUB_TOKEN or ZERON_GITHUB_TOKEN");
        };
        let qualified = match repo {
            Some(repo) => format!("repo:{repo} {query}"),
            None => query.to_string(),
        };
        let url = format!(
            "https://api.github.com/search/code?q={}&per_page={}",
            crate::web::urlencode(&qualified),
            limit.min(100)
        );
        let value: serde_json::Value = self
            .http
            .get(url)
            .header("authorization", format!("Bearer {token}"))
            .header("accept", "application/vnd.github.text-match+json")
            .header("x-github-api-version", "2022-11-28")
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .context("github code search request")?
            .error_for_status()
            .context("github code search response")?
            .json()
            .await
            .context("github code search body")?;
        let mut hits = Vec::new();
        for item in value
            .get("items")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if hits.len() >= limit {
                break;
            }
            let repo = item
                .pointer("/repository/full_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let path = item
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let text = item
                .pointer("/text_matches/0/fragment")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .unwrap_or_default();
            hits.push(CodeHit {
                repo,
                path,
                line: 0,
                text: text.replace('\n', " ").trim().to_string(),
                source: "github".into(),
            });
        }
        Ok(hits)
    }
}

fn parse_sourcegraph_matches(data: &str, hits: &mut Vec<CodeHit>, limit: usize) {
    let Ok(items) = serde_json::from_str::<serde_json::Value>(data) else {
        return;
    };
    let Some(items) = items.as_array() else { return };
    for item in items {
        if hits.len() >= limit {
            return;
        }
        if item.get("type").and_then(serde_json::Value::as_str) != Some("content-match") {
            continue;
        }
        let repo = item
            .get("repository")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let path = item
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        for line_match in item
            .get("lineMatches")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if hits.len() >= limit {
                return;
            }
            let preview = line_match
                .get("preview")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let line = line_match
                .get("lineNumber")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_default();
            hits.push(CodeHit {
                repo: repo.clone(),
                path: path.clone(),
                line: (line + 1) as usize,
                text: preview.trim().to_string(),
                source: "sourcegraph".into(),
            });
        }
    }
}

/// Ripgrep-as-a-library over a local directory (gitignore-aware).
pub fn search_dir(root: &str, repo: &str, pattern: &str, limit: usize) -> Result<Vec<CodeHit>> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(true)
        .build(pattern)
        .with_context(|| format!("compiling search pattern {pattern:?}"))?;
    let hits: Arc<Mutex<Vec<CodeHit>>> = Arc::new(Mutex::new(Vec::new()));
    let mut walker = ignore::WalkBuilder::new(root);
    // require_git(false): respect .gitignore files even outside a git repo
    // (temp dirs, plain folders).
    walker.hidden(true).git_ignore(true).git_global(true).require_git(false);
    walker.build_parallel().run(|| {
        let hits = hits.clone();
        let matcher = matcher.clone();
        Box::new(move |entry| {
            if hits.lock().map(|hits| hits.len() >= limit).unwrap_or(true) {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                return ignore::WalkState::Continue;
            }
            let mut searcher = SearcherBuilder::new()
                .line_number(true)
                .binary_detection(BinaryDetection::quit(b'\0'))
                .build();
            let hits_ref = hits.clone();
            let mut sink = sinks::UTF8(|line_number, line| {
                let keep = {
                    let mut hits = hits_ref.lock().unwrap();
                    if hits.len() < limit {
                        hits.push(CodeHit {
                            repo: repo.to_string(),
                            path: entry
                                .path()
                                .strip_prefix(root)
                                .unwrap_or(entry.path())
                                .display()
                                .to_string(),
                            line: line_number as usize,
                            text: line.trim_end().chars().take(240).collect(),
                            source: "ripgrep".into(),
                        });
                        true
                    } else {
                        false
                    }
                };
                Ok(keep)
            });
            let _ = searcher.search_path(&matcher, entry.path(), sink);
            ignore::WalkState::Continue
        })
    });
    let mut hits = Arc::try_unwrap(hits)
        .map(|mutex| mutex.into_inner().unwrap_or_default())
        .unwrap_or_default();
    hits.truncate(limit);
    Ok(hits)
}

/// Shallow-clone a GitHub repo into a temp dir and ripgrep it, then throw
/// the clone away.
pub async fn search_github_repo(owner_name: &str, pattern: &str, limit: usize) -> Result<Vec<CodeHit>> {
    if owner_name.contains("..") || owner_name.contains(';') || owner_name.contains('|') {
        bail!("refusing suspicious repo name {owner_name:?}");
    }
    let dir = tempfile::tempdir().context("temp dir for shallow clone")?;
    let url = format!("https://github.com/{owner_name}.git");
    let output = tokio::process::Command::new("git")
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--filter=blob:none")
        .arg("--quiet")
        .arg(&url)
        .arg(dir.path())
        .output()
        .await
        .context("spawning git clone")?;
    if !output.status.success() {
        bail!(
            "git clone {url} failed: {}",
            String::from_utf8_lossy(&output.stderr).chars().take(300).collect::<String>()
        );
    }
    let hits = tokio::task::spawn_blocking({
        let root = dir.path().display().to_string();
        let repo = owner_name.to_string();
        let pattern = pattern.to_string();
        move || search_dir(&root, &repo, &pattern, limit)
    })
    .await
    .context("join ripgrep task")??;
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.rs"), "fn main() {\n    let actor = Actor::spawn();\n}\n").unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub struct Actor;\nimpl Actor {\n    pub fn spawn() -> Self { Actor }\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("ignored.log"), "Actor should not appear here because .gitignore\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "ignored.log\n").unwrap();
        dir
    }

    #[test]
    fn ripgrep_over_local_dir_finds_and_limits() {
        let dir = fixture_repo();
        let root = dir.path().display().to_string();
        let hits = search_dir(&root, "repo", "Actor::spawn", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "main.rs");
        assert_eq!(hits[0].line, 2);
        assert!(hits[0].text.contains("Actor::spawn"));
        assert_eq!(hits[0].source, "ripgrep");

        // Case-insensitive regex works.
        let hits = search_dir(&root, "repo", "actor", 10).unwrap();
        assert!(hits.iter().any(|hit| hit.path == "src/lib.rs"));
        // gitignore respected.
        assert!(!hits.iter().any(|hit| hit.path == "ignored.log"));
        // Limit respected.
        assert_eq!(search_dir(&root, "repo", "Actor", 1).unwrap().len(), 1);
    }

    #[test]
    fn sourcegraph_sse_parses_matches_blocks() {
        let mut hits = Vec::new();
        parse_sourcegraph_matches(
            r#"[{"type":"content-match","repository":"tokio-rs/axum","path":"src/lib.rs","lineMatches":[{"preview":"pub use axum_core;","lineNumber":4}]}]"#,
            &mut hits,
            10,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].repo, "tokio-rs/axum");
        assert_eq!(hits[0].path, "src/lib.rs");
        assert_eq!(hits[0].line, 5);
        assert_eq!(hits[0].source, "sourcegraph");
    }

    #[test]
    fn suspicious_repo_names_are_refused() {
        let err = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(search_github_repo("../etc; rm -rf", "x", 5));
        assert!(err.is_err());
    }
}
