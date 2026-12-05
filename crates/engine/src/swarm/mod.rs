//! The engine's swarm subsystem: three-layer cowork orchestration with
//! durable checkpoints, exposed over engine RPC (`Swarm*` methods) and MCP
//! tools.
//!
//! Composition happens here: the pure `zeron-swarm` engine gets its
//! OmniRoute completer (`zeron-swarm-route`), its live search toolset
//! (`zeron-swarm-search`), its sandbox verifier (`zeron-swarm-sandbox`,
//! auto-detecting nvx / unkernel / docker / process), and its browser
//! computer-use backend (`zeron-swarm-computer`). When a Rivet control
//! plane is configured (`RIVET_ENDPOINT`), every task and agent is mirrored
//! onto Rivet durable objects.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use futures::StreamExt;
use zeron_rpc::methods;
use zeron_rpc::{RpcError, RpcReply, parse_params};
use zeron_swarm::{
    Completer, Embedder, MockCompleter, RunMode, Swarm, SwarmConfig, SwarmStore, TaskDetail,
    Toolset, rivet::RivetMirror,
};
use zeron_swarm_computer::BrowserComputer;
use zeron_swarm_route::{OmniRouteClient, UsageSink};
use zeron_swarm_search::SearchToolset;

/// Wire a store-backed usage sink: OmniRoute usage lands in `swarm.sqlite3`.
struct StoreUsageSink(Arc<SwarmStore>);

#[async_trait::async_trait]
impl UsageSink for StoreUsageSink {
    async fn record(&self, usage: zeron_swarm::RouteUsage) {
        if let Err(err) = self.0.record_usage(&usage) {
            tracing::warn!(error = %err, "swarm: recording route usage failed");
        }
    }
}

/// Is OmniRoute configured (endpoint/key present in the environment)?
fn omniroute_configured() -> bool {
    std::env::var("OMNIROUTE_API_KEY")
        .or_else(|_| std::env::var("OMNIROUTE_TOKEN"))
        .is_ok_and(|value| !value.trim().is_empty())
        || std::env::var("OMNIROUTE_URL").is_ok_and(|value| !value.trim().is_empty())
}

pub struct SwarmHost {
    inner: Arc<HostInner>,
}

struct HostInner {
    swarm: Arc<Swarm>,
    computer: tokio::sync::Mutex<Option<Arc<BrowserComputer>>>,
}

impl Clone for SwarmHost {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl SwarmHost {
    /// Open the host under the profile store root (`swarm.sqlite3` lives
    /// beside `docs.sqlite3`).
    pub fn open(store_root: &std::path::Path) -> anyhow::Result<Self> {
        let store = Arc::new(SwarmStore::open(store_root)?);
        let swarm = compose_swarm(store)?;
        Ok(Self {
            inner: Arc::new(HostInner {
                swarm,
                computer: tokio::sync::Mutex::new(None),
            }),
        })
    }

    pub fn swarm(&self) -> &Arc<Swarm> {
        &self.inner.swarm
    }

    /// The shared browser computer-use backend, launched on first use.
    pub async fn computer(&self) -> Result<Arc<BrowserComputer>, RpcError> {
        let mut slot = self.inner.computer.lock().await;
        if let Some(computer) = slot.as_ref() {
            return Ok(computer.clone());
        }
        let computer = Arc::new(
            BrowserComputer::from_env()
                .await
                .map_err(|err| RpcError::Failed(format!("browser unavailable: {err:#}")))?,
        );
        *slot = Some(computer.clone());
        Ok(computer)
    }
}

fn compose_swarm(store: Arc<SwarmStore>) -> anyhow::Result<Arc<Swarm>> {
    let toolset: Arc<dyn Toolset> = Arc::new(SearchToolset::from_env());
    let verifier = zeron_swarm_sandbox::detected();
    let (completer, embedder): (Arc<dyn Completer>, Option<Arc<dyn Embedder>>) =
        if omniroute_configured() {
            let client = OmniRouteClient::from_env()
                .with_sink(Arc::new(StoreUsageSink(store.clone())));
            let embedder: Arc<dyn Embedder> = Arc::new(OmniRouteEmbedder(client.clone()));
            (Arc::new(client), Some(embedder))
        } else {
            tracing::info!(
                "swarm: OmniRoute not configured (OMNIROUTE_URL/OMNIROUTE_API_KEY); using the offline narrative completer"
            );
            (Arc::new(MockCompleter), None)
        };
    let rivet = RivetMirror::from_env().map(Arc::new);
    Ok(Arc::new(Swarm::new(
        store,
        completer,
        toolset,
        verifier,
        embedder,
        rivet,
        SwarmConfig::default(),
    )))
}

/// Small adapter so the same client serves as embedder.
struct OmniRouteEmbedder(OmniRouteClient);

#[async_trait::async_trait]
impl Embedder for OmniRouteEmbedder {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.0.embed(texts).await
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::SWARM_CREATE_TASK
            | methods::SWARM_CANCEL_TASK
            | methods::SWARM_PAUSE_TASK
            | methods::SWARM_RESUME_TASK
            | methods::SWARM_LIST_TASKS
            | methods::SWARM_GET_TASK
            | methods::WATCH_SWARM_TASKS
            | methods::WATCH_SWARM_TASK
            | methods::SWARM_SEARCH_WEB
            | methods::SWARM_SEARCH_CODE
            | methods::SWARM_MEMORY_SAVE
            | methods::SWARM_MEMORY_SEARCH
            | methods::SWARM_MEMORY_LIST
            | methods::SWARM_SANDBOX_VERIFY
            | methods::SWARM_COMPUTER_LAUNCH
            | methods::SWARM_COMPUTER_SNAPSHOT
            | methods::SWARM_COMPUTER_ACT
            | methods::SWARM_ROUTE_STATS
            | methods::SWARM_STATS
    )
}

pub async fn dispatch(host: &SwarmHost, method: &str, params: Value) -> Result<RpcReply, RpcError> {
    let swarm = host.swarm().clone();
    match method {
        methods::SWARM_CREATE_TASK => {
            #[derive(Deserialize)]
            struct Params {
                prompt: String,
                #[serde(default)]
                mode: Option<String>,
                #[serde(default)]
                policy: Option<String>,
            }
            let params = parse_params::<Params>(params)?;
            let mode = params
                .mode
                .as_deref()
                .and_then(RunMode::parse)
                .unwrap_or(RunMode::Narrative);
            let policy = params.policy.unwrap_or_else(|| "balanced".into());
            let task = swarm
                .create_task(&params.prompt, mode, &policy)
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&task)
        }
        methods::SWARM_CANCEL_TASK => {
            let task_id = task_id_param(&params)?;
            swarm
                .cancel_task(&task_id)
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&json!({ "canceled": true }))
        }
        methods::SWARM_PAUSE_TASK => {
            let task_id = task_id_param(&params)?;
            swarm
                .pause_task(&task_id)
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&json!({ "paused": true }))
        }
        methods::SWARM_RESUME_TASK => {
            let task_id = task_id_param(&params)?;
            swarm
                .resume_task(&task_id)
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&json!({ "resumed": true }))
        }
        methods::SWARM_LIST_TASKS => {
            #[derive(Deserialize)]
            struct Params {
                #[serde(default)]
                limit: Option<usize>,
            }
            let params = parse_params::<Params>(params)?;
            let tasks = swarm
                .list_tasks(params.limit.unwrap_or(100).min(500))
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&tasks)
        }
        methods::SWARM_GET_TASK => {
            let task_id = task_id_param(&params)?;
            let detail: TaskDetail = swarm
                .task_detail(&task_id)
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&detail)
        }
        methods::WATCH_SWARM_TASKS => {
            let rx = swarm.watch_tick();
            let stream = swarm_tasks_stream(swarm, rx);
            Ok(RpcReply::Stream(stream))
        }
        methods::WATCH_SWARM_TASK => {
            #[derive(Deserialize)]
            struct Params {
                #[serde(rename = "taskId", alias = "task_id")]
                task_id: String,
                #[serde(rename = "afterSeq", alias = "after_seq", default)]
                after_seq: i64,
            }
            let params = parse_params::<Params>(params)?;
            let stream = task_events_stream(swarm, params.task_id, params.after_seq);
            Ok(RpcReply::Stream(stream))
        }
        methods::SWARM_SEARCH_WEB => {
            #[derive(Deserialize)]
            struct Params {
                query: String,
                #[serde(default)]
                limit: Option<usize>,
            }
            let params = parse_params::<Params>(params)?;
            let hits = swarm
                .web_search(&params.query, params.limit.unwrap_or(5).min(20))
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&hits)
        }
        methods::SWARM_SEARCH_CODE => {
            #[derive(Deserialize)]
            struct Params {
                query: String,
                #[serde(default)]
                repo: Option<String>,
                #[serde(default)]
                limit: Option<usize>,
            }
            let params = parse_params::<Params>(params)?;
            let hits = swarm
                .code_search(
                    &params.query,
                    params.repo.as_deref(),
                    params.limit.unwrap_or(10).min(50),
                )
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&hits)
        }
        methods::SWARM_MEMORY_SAVE => {
            #[derive(Deserialize)]
            struct Params {
                content: String,
                #[serde(default)]
                kind: Option<String>,
                #[serde(rename = "taskId", alias = "task_id", default)]
                task_id: Option<String>,
            }
            let params = parse_params::<Params>(params)?;
            let entry = swarm
                .remember(
                    params.task_id.as_deref(),
                    params.kind.as_deref().unwrap_or("note"),
                    &params.content,
                )
                .await
                .ok_or_else(|| RpcError::Failed("saving memory failed".into()))?;
            RpcReply::value(&entry)
        }
        methods::SWARM_MEMORY_SEARCH => {
            #[derive(Deserialize)]
            struct Params {
                query: String,
                #[serde(default)]
                limit: Option<usize>,
            }
            let params = parse_params::<Params>(params)?;
            let hits = swarm
                .search_memory(&params.query, params.limit.unwrap_or(10).min(100))
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&hits)
        }
        methods::SWARM_MEMORY_LIST => {
            #[derive(Deserialize)]
            struct Params {
                #[serde(default)]
                limit: Option<usize>,
            }
            let params = parse_params::<Params>(params)?;
            let entries = swarm
                .store()
                .list_memory_rows(params.limit.unwrap_or(50).min(500))
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            let entries: Vec<_> = entries.into_iter().map(|row| row.entry).collect();
            RpcReply::value(&entries)
        }
        methods::SWARM_SANDBOX_VERIFY => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Params {
                #[serde(default)]
                language: Option<String>,
                files: Vec<FileParam>,
                #[serde(default)]
                command: Option<String>,
                #[serde(default)]
                timeout_ms: Option<u64>,
            }
            #[derive(Deserialize)]
            struct FileParam {
                path: String,
                content: String,
            }
            let params = parse_params::<Params>(params)?;
            let request = zeron_swarm::VerifyRequest {
                language: params.language.unwrap_or_else(|| "python".into()),
                files: params.files.into_iter().map(|file| (file.path, file.content)).collect(),
                command: params.command,
                timeout_ms: params.timeout_ms.unwrap_or(30_000).min(120_000),
            };
            let report = swarm
                .verify_now(request)
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&report)
        }
        methods::SWARM_COMPUTER_LAUNCH => {
            let computer = host.computer().await?;
            let snapshot = computer
                .snapshot()
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&snapshot)
        }
        methods::SWARM_COMPUTER_SNAPSHOT => {
            #[derive(Deserialize)]
            struct Params {
                #[serde(default)]
                url: Option<String>,
            }
            let params = parse_params::<Params>(params)?;
            let computer = host.computer().await?;
            let snapshot = match params.url {
                Some(url) => computer
                    .goto_snapshot(&url)
                    .await
                    .map_err(|err| RpcError::Failed(format!("{err:#}")))?,
                None => computer
                    .snapshot()
                    .await
                    .map_err(|err| RpcError::Failed(format!("{err:#}")))?,
            };
            RpcReply::value(&snapshot)
        }
        methods::SWARM_COMPUTER_ACT => {
            #[derive(Deserialize)]
            struct Params {
                #[serde(flatten)]
                action: zeron_swarm_computer::ComputerAction,
            }
            let params = parse_params::<Params>(params)?;
            let computer = host.computer().await?;
            let result = computer
                .act(params.action)
                .await
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&result)
        }
        methods::SWARM_ROUTE_STATS => {
            let stats = swarm
                .route_stats()
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            RpcReply::value(&stats)
        }
        methods::SWARM_STATS => {
            let tasks = swarm
                .list_tasks(1_000)
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            let agents = swarm
                .agent_count()
                .map_err(|err| RpcError::Failed(format!("{err:#}")))?;
            let sandbox = zeron_swarm_sandbox::detect().as_str().to_string();
            let rivet = std::env::var("RIVET_ENDPOINT").is_ok_and(|value| !value.trim().is_empty());
            RpcReply::value(&json!({
                "tasks": tasks.len(),
                "runningTasks": tasks.iter().filter(|task| task.status == "running").count(),
                "agents": agents,
                "sandbox": sandbox,
                "rivetMirror": rivet,
                "omniroute": omniroute_configured(),
            }))
        }
        other => Err(RpcError::UnknownMethod(other.into())),
    }
}

fn task_id_param(params: &Value) -> Result<String, RpcError> {
    #[derive(Deserialize)]
    struct Params {
        #[serde(rename = "taskId", alias = "task_id")]
        task_id: String,
    }
    Ok(parse_params::<Params>(params.clone())?.task_id)
}

/// Emit the task list now and again on every store change (driven by the
/// engine's tick watch channel).
fn swarm_tasks_stream(
    swarm: Arc<Swarm>,
    mut tick: tokio::sync::watch::Receiver<u64>,
) -> futures::stream::BoxStream<'static, Value> {
    futures::stream::unfold(
        (swarm, tick, false),
        |(swarm, mut tick, emitted)| async move {
            if emitted && tick.changed().await.is_err() {
                return None;
            }
            let tasks = swarm.list_tasks(200).unwrap_or_default();
            let value = serde_json::to_value(tasks).ok()?;
            Some((value, (swarm, tick, true)))
        },
    )
    .boxed()
}

/// Watch one task's live events: replay the journal from `after_seq`, then
/// tail the broadcast bus (deduplicated by sequence number).
fn task_events_stream(
    swarm: Arc<Swarm>,
    task_id: String,
    after_seq: i64,
) -> futures::stream::BoxStream<'static, Value> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        // Subscribe live first so events between snapshot and subscription
        // are not lost.
        let mut live = swarm.subscribe();
        // A detail snapshot first, so a fresh subscriber sees the full board.
        if let Ok(detail) = swarm.task_detail(&task_id) {
            let Ok(value) = serde_json::to_value(detail) else { return };
            if tx.send(value).is_err() {
                return;
            }
        }
        let mut last = after_seq;
        let replay = swarm.store().list_events(&task_id, after_seq, 1_000).unwrap_or_default();
        for event in replay {
            last = event.seq.max(last);
            let Ok(value) = serde_json::to_value(&event) else { continue };
            if tx.send(value).is_err() {
                return;
            }
        }
        loop {
            match live.recv().await {
                Ok(event) => {
                    if event.task_id == task_id && event.seq > last {
                        last = event.seq;
                        let Ok(value) = serde_json::to_value(&event) else { continue };
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // Missed live events: catch up from the durable journal.
                    let catch_up = swarm
                        .store()
                        .list_events(&task_id, last, 1_000)
                        .unwrap_or_default();
                    for event in catch_up {
                        last = event.seq.max(last);
                        let Ok(value) = serde_json::to_value(&event) else { continue };
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|value| (value, rx))
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_covers_exactly_the_swarm_surface() {
        assert!(handles(methods::SWARM_CREATE_TASK));
        assert!(handles(methods::WATCH_SWARM_TASK));
        assert!(handles(methods::SWARM_COMPUTER_ACT));
        assert!(!handles("WatchChats"));
        assert!(!handles("EngineInfo"));
    }

    #[tokio::test]
    async fn narrative_task_lifecycle_over_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let host = SwarmHost::open(dir.path()).unwrap();
        // Create + run a narrative task to completion through the RPC surface.
        let reply = dispatch(
            &host,
            methods::SWARM_CREATE_TASK,
            json!({ "prompt": "Build a slug helper", "policy": "balanced" }),
        )
        .await
        .unwrap();
        let value = match reply {
            RpcReply::Value(value) => value,
            _ => panic!("expected a value reply"),
        };
        let task_id = value["id"].as_str().unwrap().to_string();

        for _ in 0..400 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let reply =
                dispatch(&host, methods::SWARM_GET_TASK, json!({ "taskId": task_id }))
                    .await
                    .unwrap();
            if let RpcReply::Value(value) = reply {
                if value["task"]["status"].as_str() == Some("done") {
                    assert_eq!(value["steps"].as_array().map(Vec::len), Some(6));
                    assert_eq!(value["agents"].as_array().map(Vec::len), Some(8));
                    return;
                }
            }
        }
        panic!("swarm task did not finish through the RPC surface");
    }

    #[tokio::test]
    async fn stats_reflect_the_engine_state() {
        let dir = tempfile::tempdir().unwrap();
        let host = SwarmHost::open(dir.path()).unwrap();
        let reply = dispatch(&host, methods::SWARM_STATS, json!({})).await.unwrap();
        if let RpcReply::Value(value) = reply {
            assert_eq!(value["tasks"].as_u64(), Some(0));
            assert!(value["agents"].as_u64().is_some());
            assert!(value["sandbox"].as_str().is_some());
        } else {
            panic!("expected a value reply");
        }
    }
}
