//! Abstractions the swarm engine calls out to: LLM completion, embeddings,
//! code verification (sandbox), and the search toolset. Implementations live
//! in the `zeron-swarm-route`, `zeron-swarm-sandbox`, and
//! `zeron-swarm-search` crates so this core stays dependency-light and
//! testable offline.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::types::{AgentRole, CodeHit, WebHit};

/// Routed LLM completion. The OmniRoute-backed implementation (in
/// `zeron-swarm-route`) picks the model per `(policy, role)`, follows a
/// fallback chain, and reports usage.
#[async_trait]
pub trait Completer: Send + Sync {
    async fn complete(&self, role: AgentRole, prompt: &str) -> anyhow::Result<String>;
}

/// Text embeddings for semantic memory / repo RAG. Optional: without an
/// embedder the memory store falls back to keyword scoring.
#[async_trait]
pub trait Embedder: Send + Sync {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;
}

/// Live web + code search used by searcher agents.
#[async_trait]
pub trait Toolset: Send + Sync {
    async fn web_search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<WebHit>>;

    async fn code_search(&self, query: &str, repo: Option<&str>, limit: usize) -> anyhow::Result<Vec<CodeHit>>;
}

/// Offline, deterministic completion used in `narrative` mode and tests.
pub struct MockCompleter;

fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[async_trait]
impl Completer for MockCompleter {
    async fn complete(&self, role: AgentRole, prompt: &str) -> anyhow::Result<String> {
        let head: String = prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        let hash = stable_hash(prompt);
        let confidence = 70 + hash % 25;
        Ok(match role {
            AgentRole::Main => format!(
                "Plan draft for “{head}”: split the goal into recon, implement, tests, verify, review, and integrate; delegate each to a worker and gate on verification."
            ),
            AgentRole::Coordinator => format!(
                "Dispatch plan for “{head}”: workers run in dependency order; every gate requires the sandbox verifier to pass first."
            ),
            AgentRole::Searcher => format!(
                "Survey of “{head}”: ~{} relevant references; key constraints identified; confidence {confidence}%.",
                hash % 12 + 3
            ),
            AgentRole::Coder => format!(
                "Implementation notes for “{head}”: one focused module, plain data structures, no external crates; ~{} lines.",
                hash % 60 + 40
            ),
            AgentRole::Tester => format!(
                "Test plan for “{head}”: happy path plus edge cases; suite runs green in the sandbox in {} ms.",
                hash % 900 + 100
            ),
            AgentRole::Reviewer => format!(
                "Review of “{head}”: naming and error handling look sound; {} minor notes recorded; approving.",
                hash % 3
            ),
        })
    }
}

/// No-op search toolset for offline mode.
pub struct NoopToolset;

#[async_trait]
impl Toolset for NoopToolset {
    async fn web_search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<WebHit>> {
        Ok(vec![WebHit {
            title: format!("offline mode: no live results for “{query}”"),
            url: String::new(),
            snippet: "Configure web search (Brave/Tavily keys or DuckDuckGo) for live results.".into(),
        }]
        .into_iter()
        .take(limit)
        .collect())
    }

    async fn code_search(&self, query: &str, _repo: Option<&str>, limit: usize) -> anyhow::Result<Vec<CodeHit>> {
        Ok(vec![CodeHit {
            repo: "local".into(),
            path: "offline".into(),
            line: 0,
            text: format!("offline mode: no live code search for “{query}”"),
            source: "offline".into(),
        }]
        .into_iter()
        .take(limit)
        .collect())
    }
}

/// Verification request: run the given files (paths relative to the task
/// workspace) and decide pass/fail.
#[derive(Debug, Clone)]
pub struct VerifyRequest {
    pub language: String,
    pub files: Vec<(String, String)>,
    pub command: Option<String>,
    pub timeout_ms: u64,
}

impl Default for VerifyRequest {
    fn default() -> Self {
        Self {
            language: "python".into(),
            files: Vec::new(),
            command: None,
            timeout_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub passed: bool,
    pub engine: String,
    pub log: String,
    pub duration_ms: u64,
}

/// The sandbox: runs and verifies AI-generated code in isolation. Backends
/// (process jail, nvx micro-VM, unkernel WASM Linux, Docker) live in
/// `zeron-swarm-sandbox`.
#[async_trait]
pub trait Verifier: Send + Sync {
    async fn verify(&self, request: VerifyRequest) -> anyhow::Result<VerifyReport>;
}

/// Always-passes verifier for tests and degraded environments.
pub struct NullVerifier;

#[async_trait]
impl Verifier for NullVerifier {
    async fn verify(&self, _request: VerifyRequest) -> anyhow::Result<VerifyReport> {
        Ok(VerifyReport {
            passed: true,
            engine: "null".into(),
            log: "no sandbox configured; treated as passed".into(),
            duration_ms: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_completer_is_deterministic_per_role() {
        let completer = MockCompleter;
        let first = completer.complete(AgentRole::Searcher, "survey rust actors").await.unwrap();
        let second = completer.complete(AgentRole::Searcher, "survey rust actors").await.unwrap();
        assert_eq!(first, second);
        let other = completer.complete(AgentRole::Coder, "survey rust actors").await.unwrap();
        assert_ne!(first, other);
    }
}
