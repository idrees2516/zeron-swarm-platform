//! The OmniRoute client: one OpenAI-compatible endpoint that routes per
//! `(policy, role)` across providers, retries down a fallback chain, and
//! reports usage for billing/telemetry.
//!
//! Configure with `OMNIROUTE_URL` (default `https://omniroute.zerion.sh`) and
//! `OMNIROUTE_API_KEY` / `OMNIROUTE_TOKEN`. Without configuration the
//! engine falls back to the offline mock completer.

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeron_swarm::{AgentRole, Completer, Embedder, RouteUsage};

use crate::models::{ModelRegistry, default_models};
use crate::policy::{Policy, route_for};

/// Where recorded usage goes (the engine wires this to the swarm store).
#[async_trait]
pub trait UsageSink: Send + Sync {
    async fn record(&self, usage: RouteUsage);
}

pub struct NoopSink;

#[async_trait]
impl UsageSink for NoopSink {
    async fn record(&self, _usage: RouteUsage) {}
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatReply {
    pub model: String,
    pub content: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub latency_ms: u64,
}

#[derive(Clone)]
pub struct OmniRouteClient {
    http: reqwest::Client,
    registry: ModelRegistry,
    policy: Policy,
    base_url: String,
    api_key: Option<String>,
    task_id: Option<String>,
    sink: Arc<dyn UsageSink>,
}

impl OmniRouteClient {
    pub fn from_env() -> Self {
        let base_url = std::env::var("OMNIROUTE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "https://omniroute.zerion.sh".into());
        let api_key = std::env::var("OMNIROUTE_API_KEY")
            .or_else(|_| std::env::var("OMNIROUTE_TOKEN"))
            .ok()
            .filter(|value| !value.trim().is_empty());
        let policy = std::env::var("OMNIROUTE_POLICY")
            .ok()
            .and_then(|value| Policy::parse(&value))
            .unwrap_or(Policy::Balanced);
        Self {
            http: reqwest::Client::new(),
            registry: ModelRegistry::default_registry(),
            policy,
            base_url,
            api_key,
            task_id: None,
            sink: Arc::new(NoopSink),
        }
    }

    pub fn with_policy(mut self, policy: Policy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_sink(mut self, sink: Arc<dyn UsageSink>) -> Self {
        self.sink = sink;
        self
    }

    pub fn with_task(mut self, task_id: Option<String>) -> Self {
        self.task_id = task_id;
        self
    }

    pub fn with_registry(mut self, registry: ModelRegistry) -> Self {
        self.registry = registry;
        self
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    pub fn fallback_chain(&self, role: AgentRole) -> Vec<String> {
        route_for(&self.registry, self.policy, role)
    }

    pub fn chat_url(&self) -> String {
        format!("{}/v1/chat/completions", self.base_url.trim_end_matches('/'))
    }

    pub fn embeddings_url(&self) -> String {
        format!("{}/v1/embeddings", self.base_url.trim_end_matches('/'))
    }

    fn request_body(&self, model: &str, system: Option<&str>, prompt: &str) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = system {
            messages.push(ChatMessage { role: "system".into(), content: system.into() });
        }
        messages.push(ChatMessage { role: "user".into(), content: prompt.into() });
        let request = ChatRequest {
            model: model.into(),
            messages,
            max_tokens: Some(2_048),
            temperature: Some(0.2),
        };
        serde_json::to_value(&request).unwrap_or(Value::Null)
    }

    /// Routed chat with a fallback chain. The first model is the primary;
    /// failures (network, 4xx/5xx, malformed body) advance the chain.
    pub async fn chat(&self, role: AgentRole, prompt: &str, system: Option<&str>) -> Result<ChatReply> {
        let chain = self.fallback_chain(role);
        if chain.is_empty() {
            bail!("no models available for {} routing", self.policy.as_str());
        }
        let mut last_error = String::new();
        for model in &chain {
            match self.try_chat(model, role, prompt, system).await {
                Ok(reply) => return Ok(reply),
                Err(err) => {
                    tracing::warn!(model = %model, error = format!("{err:#}"), "omniroute: falling back");
                    last_error = format!("{model}: {err:#}");
                }
            }
        }
        bail!("all models in the {policy} chain failed — {last_error}", policy = self.policy.as_str());
    }

    async fn try_chat(
        &self,
        model: &str,
        role: AgentRole,
        prompt: &str,
        system: Option<&str>,
    ) -> Result<ChatReply> {
        let started = Instant::now();
        let mut request = self
            .http
            .post(self.chat_url())
            .timeout(std::time::Duration::from_secs(120))
            .json(&self.request_body(model, system, prompt));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.context("omniroute request")?;
        let status = response.status();
        let body = response.text().await.context("omniroute body")?;
        if !status.is_success() {
            bail!("omniroute {status}: {}", body.chars().take(300).collect::<String>());
        }
        let parsed: Value = serde_json::from_str(&body).context("omniroute json")?;
        let content = parsed
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
            .context("omniroute reply missing choices[0].message.content")?
            .to_string();
        let usage = parsed.get("usage").cloned().unwrap_or(Value::Null);
        let input_tokens = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| (prompt.len() / 4).max(1) as u64);
        let output_tokens = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| (content.len() / 4).max(1) as u64);
        let reply = ChatReply {
            model: model.to_string(),
            content,
            input_tokens,
            output_tokens,
            latency_ms: started.elapsed().as_millis() as u64,
        };
        let usage = RouteUsage {
            model: reply.model.clone(),
            role: role.as_str().to_string(),
            policy: self.policy.as_str().to_string(),
            input_tokens: reply.input_tokens,
            output_tokens: reply.output_tokens,
            cost_usd: self.estimate_cost(&reply.model, reply.input_tokens, reply.output_tokens),
            latency_ms: reply.latency_ms,
            task_id: self.task_id.clone(),
            ts: zeron_swarm::now_iso(),
        };
        let sink = self.sink.clone();
        sink.record(usage).await;
        Ok(reply)
    }

    pub fn estimate_cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        // List-price estimate; no rounding — per-call costs are tiny and the
        // aggregate stats keep full precision.
        self.registry
            .get(model)
            .map(|info| info.cost_per_call(input_tokens, output_tokens))
            .unwrap_or(0.0)
    }
}

#[async_trait]
impl Completer for OmniRouteClient {
    async fn complete(&self, role: AgentRole, prompt: &str) -> Result<String> {
        let reply = self
            .chat(
                role,
                prompt,
                Some("You are a precise member of a coding swarm. Answer tersely and concretely."),
            )
            .await?;
        Ok(reply.content)
    }
}

#[async_trait]
impl Embedder for OmniRouteClient {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut request = self
            .http
            .post(self.embeddings_url())
            .timeout(std::time::Duration::from_secs(60))
            .json(&json!({ "model": "text-embedding-3-small", "input": texts }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.context("omniroute embeddings request")?;
        let status = response.status();
        let body = response.text().await.context("omniroute embeddings body")?;
        if !status.is_success() {
            bail!("omniroute embeddings {status}: {}", body.chars().take(300).collect::<String>());
        }
        let parsed: Value = serde_json::from_str(&body).context("omniroute embeddings json")?;
        let data = parsed
            .get("data")
            .and_then(Value::as_array)
            .context("omniroute embeddings missing data")?;
        let mut vectors = Vec::with_capacity(texts.len());
        for item in data.iter().take(texts.len()) {
            let vector = item
                .get("embedding")
                .and_then(Value::as_array)
                .context("omniroute embedding item missing vector")?
                .iter()
                .map(|value| value.as_f64().map(|f| f as f32).unwrap_or_default())
                .collect::<Vec<f32>>();
            vectors.push(vector);
        }
        Ok(vectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct RecordingSink(StdMutex<Vec<RouteUsage>>);

    #[async_trait]
    impl UsageSink for RecordingSink {
        async fn record(&self, usage: RouteUsage) {
            self.0.lock().unwrap().push(usage);
        }
    }

    /// Hand-rolled HTTP/1.1 server: answers each accepted connection with
    /// the next `(status, body)` in order, and returns every raw request.
    async fn serve_sequence(
        listener: tokio::net::TcpListener,
        responses: Vec<(&'static str, &'static str)>,
    ) -> Vec<String> {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4_096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buffer);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let content_length = text
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(str::to_string)
                        })
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(0);
                    if buffer.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            requests.push(String::from_utf8_lossy(&buffer).to_string());
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        requests
    }

    #[tokio::test]
    async fn chat_routes_by_role_records_usage_and_sends_bearer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink: Arc<RecordingSink> = Arc::new(RecordingSink(StdMutex::new(Vec::new())));
        let client = OmniRouteClient::from_env()
            .with_policy(Policy::Balanced)
            .with_sink(sink.clone())
            .with_task(Some("t1".into()))
            .with_registry({
                // Only one model in the registry: gemini-3-flash, so the
                // whole (single-entry) chain points at our test server.
                let mut registry = ModelRegistry::new(Vec::new());
                registry = registry.with_model(default_models().remove(4));
                registry
            });

        // Reroute the client at the test server.
        let mut client = client;
        client.base_url = format!("http://{addr}");
        client.api_key = Some("test-key".into());

        let server = tokio::spawn(serve_sequence(
            listener,
            vec![(
                "200 OK",
                r#"{"choices":[{"message":{"content":"plan ready"}}],"usage":{"prompt_tokens":12,"completion_tokens":7}}"#,
            )],
        ));

        let reply = client
            .chat(AgentRole::Main, "plan a slug helper", None)
            .await
            .unwrap();
        let requests = server.await.unwrap();
        let request = &requests[0];

        assert_eq!(reply.model, "gemini-3-flash");
        assert_eq!(reply.content, "plan ready");
        assert_eq!(reply.input_tokens, 12);
        assert_eq!(reply.output_tokens, 7);
        assert!(reply.latency_ms < 5_000);

        // The request hit the right path with auth and the right payload.
        assert!(request.starts_with("POST /v1/chat/completions"), "request line was {request}");
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer test-key"), "no auth header in {request}");
        assert!(request.contains("\"model\":\"gemini-3-flash\""));
        assert!(request.contains("plan a slug helper"));

        // Usage flowed to the sink with task tagging and estimated cost.
        let usages = sink.0.lock().unwrap().clone();
        assert_eq!(usages.len(), 1);
        assert_eq!(usages[0].model, "gemini-3-flash");
        assert_eq!(usages[0].role, "main");
        assert_eq!(usages[0].policy, "balanced");
        assert_eq!(usages[0].task_id.as_deref(), Some("t1"));
        assert!(usages[0].cost_usd > 0.0);
    }

    #[tokio::test]
    async fn chat_falls_back_when_the_primary_fails() {
        // Latency policy ranks gemini-3-flash first for every role; the
        // server answers 500 for the first attempt and 200 for the fallback.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead.local_addr().unwrap();
        drop(dead); // nothing listens here anymore: connections are refused

        let mut registry = ModelRegistry::new(Vec::new());
        let mut models = default_models();
        let flash = models.remove(4);
        let sonnet = models.remove(1);
        registry = registry.with_model(flash).with_model(sonnet);

        let client = OmniRouteClient::from_env()
            .with_policy(Policy::Latency)
            .with_registry(registry);
        let mut client = client;

        // Every chain entry points at the same dead port: all must fail.
        client.base_url = format!("http://{dead_addr}");
        let result = client.chat(AgentRole::Searcher, "search", None).await;
        assert!(result.is_err(), "all models dead must fail: {result:?}");

        // Now the chain order itself: flash first for latency policy.
        let chain = client.fallback_chain(AgentRole::Searcher);
        assert_eq!(chain[0], "gemini-3-flash", "chain was {chain:?}");
        assert!(chain.contains(&"claude-sonnet-4.6".to_string()));

        // Same server, first attempt 500, fallback 200: the chain recovers.
        let mut live_registry = ModelRegistry::new(Vec::new());
        let mut models = default_models();
        let flash = models.remove(4);
        let sonnet = models.remove(1);
        live_registry = live_registry.with_model(flash).with_model(sonnet);
        let live_client = OmniRouteClient::from_env()
            .with_policy(Policy::Latency)
            .with_registry(live_registry);
        let mut live_client = live_client;
        live_client.base_url = format!("http://{addr}");
        let server = tokio::spawn(serve_sequence(
            listener,
            vec![
                ("500 Internal Server Error", r#"{"error":"boom"}"#),
                ("200 OK", r#"{"choices":[{"message":{"content":"recovered"}}]}"#),
            ],
        ));
        let reply = live_client.chat(AgentRole::Searcher, "search", None).await.unwrap();
        assert_eq!(reply.content, "recovered");
        assert_eq!(reply.model, "claude-sonnet-4.6", "the fallback model must serve the reply");
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 2, "exactly one retry expected");
        assert!(requests[0].contains("\"model\":\"gemini-3-flash\""));
        assert!(requests[1].contains("\"model\":\"claude-sonnet-4.6\""));
    }

    #[test]
    fn request_body_is_openai_shaped() {
        let client = OmniRouteClient::from_env();
        let body = client.request_body("gemini-3-flash", Some("be terse"), "hello");
        assert_eq!(body["model"], "gemini-3-flash");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "hello");
    }
}
