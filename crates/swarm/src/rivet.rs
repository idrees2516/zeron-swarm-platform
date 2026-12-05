//! Rivet durable objects integration.
//!
//! Rivet (rivet.dev, Apache-2.0) gives every actor a durable process: cold
//! start on demand, per-actor SQLite, sleep/wake, and a plain HTTP gateway
//! API. When a Rivet control plane is configured (`RIVET_ENDPOINT`,
//! optionally `RIVET_NAMESPACE` / `RIVET_TOKEN`), the swarm mirrors its
//! state onto Rivet durable objects — every agent becomes a
//! `swarm-agent` actor keyed `[taskId, agentId]`, every task a
//! `swarm-task` actor — so a distributed fleet (or the 10,000-agents-on-a-$2
//! -Pi style of density) keeps its state even when local processes die.
//!
//! The mirror is strictly best-effort: swarm correctness never depends on
//! Rivet being reachable; mirroring failures are logged and dropped.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Event kinds worth mirroring by default (skip chatty progress noise).
fn should_mirror(kind: &str) -> bool {
    !matches!(kind, "agent.log" | "agent.progress" | "agent.activity")
}

#[derive(Debug, Clone)]
pub struct RivetConfig {
    /// Control-plane base URL, e.g. `http://localhost:6420` or
    /// `https://<namespace>:<token>@edge.example.com`.
    pub endpoint: String,
    /// Actor namespace (`rvt-namespace`), defaults to `default`.
    pub namespace: String,
    /// Bearer token, if the endpoint URL does not embed one.
    pub token: Option<String>,
}

impl RivetConfig {
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("RIVET_ENDPOINT").ok()?.trim().to_string();
        if endpoint.is_empty() {
            return None;
        }
        Some(Self {
            endpoint,
            namespace: std::env::var("RIVET_NAMESPACE")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "default".into()),
            token: std::env::var("RIVET_TOKEN").ok().filter(|value| !value.is_empty()),
        })
    }
}

pub struct RivetMirror {
    client: reqwest::Client,
    config: RivetConfig,
}

impl RivetMirror {
    pub fn from_env() -> Option<Self> {
        RivetConfig::from_env().map(|config| {
            Self { client: reqwest::Client::new(), config }
        })
    }

    pub fn config(&self) -> &RivetConfig {
        &self.config
    }

    /// Raw gateway action call:
    /// `POST {endpoint}/gateway/{actor}/action/{action}
    ///      ?rvt-namespace=..&rvt-method=getOrCreate&rvt-key=k0-k1`
    /// with body `{"args":[...]}`.
    pub async fn call(
        &self,
        actor: &str,
        action: &str,
        key: &[&str],
        args: Vec<Value>,
    ) -> Result<Value> {
        let url = format!(
            "{}/gateway/{}/action/{}?rvt-namespace={}&rvt-method=getOrCreate&rvt-key={}",
            self.config.endpoint.trim_end_matches('/'),
            actor,
            action,
            urlencode(&self.config.namespace),
            urlencode(&key.join("-")),
        );
        let mut request = self
            .client
            .post(url)
            .timeout(std::time::Duration::from_secs(10))
            .json(&json!({ "args": args }));
        if let Some(token) = &self.config.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.context("rivet gateway call")?;
        let status = response.status();
        let body = response.text().await.context("rivet gateway body")?;
        if !status.is_success() {
            bail!("rivet gateway {actor}/{action} -> {status}: {}", body.chars().take(300).collect::<String>());
        }
        serde_json::from_str(&body).context("rivet gateway json")
    }

    pub async fn spawn_agent(&self, task_id: &str, agent_id: &str, name: &str, role: &str) -> Result<Value> {
        self.call(
            "swarm-agent",
            "spawn",
            &[task_id, agent_id],
            vec![json!(name), json!(role)],
        )
        .await
    }

    pub async fn checkpoint(&self, task_id: &str, agent_id: &str, cursor: u64) -> Result<Value> {
        self.call(
            "swarm-agent",
            "checkpoint",
            &[task_id, agent_id],
            vec![json!(cursor)],
        )
        .await
    }

    pub async fn task_status(&self, task_id: &str, status: &str, summary: &str) -> Result<Value> {
        self.call("swarm-task", "setStatus", &[task_id], vec![json!(status), json!(summary)]).await
    }

    pub async fn event(&self, event: &crate::types::SwarmEvent) -> Result<()> {
        if !should_mirror(&event.kind) {
            return Ok(());
        }
        let agent_id = event.agent_id.clone().unwrap_or_default();
        self.call(
            "swarm-task",
            "appendEvent",
            &[&event.task_id],
            vec![
                json!(event.seq),
                json!(agent_id),
                json!(event.kind),
                event.payload.clone(),
                json!(event.ts),
            ],
        )
        .await?;
        Ok(())
    }
}

fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SwarmEvent;

    #[test]
    fn env_absent_means_no_mirror() {
        // No env mutation (edition 2024 makes set_var/remove_var unsafe):
        // when RIVET_ENDPOINT is unset the mirror must be absent; if the
        // running environment happens to set it, verify the positive path.
        match std::env::var("RIVET_ENDPOINT") {
            Ok(endpoint) => {
                let mirror = RivetMirror::from_env();
                assert!(mirror.is_some(), "endpoint {endpoint:?} should configure a mirror");
            }
            Err(_) => assert!(RivetMirror::from_env().is_none()),
        }
    }

    #[test]
    fn chatty_kinds_are_not_mirrored() {
        assert!(!should_mirror("agent.log"));
        assert!(!should_mirror("agent.progress"));
        assert!(should_mirror("task.status"));
        assert!(should_mirror("agent.verify"));
        assert!(should_mirror("step.status"));
    }

    #[test]
    fn url_encoding_keeps_keys_injection_safe() {
        assert_eq!(urlencode("user-123"), "user-123");
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
        let event = SwarmEvent {
            seq: 1,
            task_id: "t".into(),
            agent_id: None,
            kind: "agent.log".into(),
            payload: serde_json::Value::Null,
            ts: String::new(),
        };
        // A log event must be a no-op (no HTTP call attempted).
        let mirror = RivetMirror {
            client: reqwest::Client::new(),
            config: RivetConfig {
                endpoint: "http://localhost:1".into(),
                namespace: "default".into(),
                token: None,
            },
        };
        let no_op = mirror.event(&event);
        // Completes without contacting anyone.
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(no_op)
            .unwrap();
    }
}
