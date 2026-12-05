//! The swarm engine: three-layer cowork orchestration with durable
//! checkpoints.
//!
//! Execution model: every agent owns a *script* of `Action`s plus a cursor.
//! The engine interprets actions one at a time, persisting the cursor after
//! each — so pause/resume/crash-recovery is "continue the loop at the
//! cursor", and the same state can be mirrored onto Rivet durable objects
//! (see `rivet.rs`) or replayed from the event journal by any UI.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;
use tokio::sync::{broadcast, watch};

use crate::llm::{Completer, Embedder, Toolset, Verifier, VerifyRequest};
use crate::narrative;
use crate::rivet::RivetMirror;
use crate::store::SwarmStore;
use crate::types::*;

#[derive(Debug, Clone)]
pub struct SwarmConfig {
    /// Broadcast buffer for live event subscribers.
    pub event_buffer: usize,
    /// Cap on plan size (defensive).
    pub max_steps: usize,
    /// Sandbox verification timeout.
    pub verify_timeout_ms: u64,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self { event_buffer: 1024, max_steps: 16, verify_timeout_ms: 30_000 }
    }
}

/// Flags shared between a run and its controllers (pause/cancel buttons in
/// the UI, `SwarmCancelTask` RPC, MCP callers).
#[derive(Debug, Default)]
pub struct RunControl {
    pub cancel: AtomicBool,
    pub pause: AtomicBool,
}

enum WorkerOutcome {
    Done,
    Paused,
    Canceled,
    Failed(String),
}

enum ActionOutcome {
    Continue,
    Stop,
}

struct AgentCtx {
    id: String,
    name: String,
    role: AgentRole,
    step_idx: Option<usize>,
}

pub struct Swarm {
    store: Arc<SwarmStore>,
    completer: Arc<dyn Completer>,
    toolset: Arc<dyn Toolset>,
    verifier: Arc<dyn Verifier>,
    embedder: Option<Arc<dyn Embedder>>,
    rivet: Option<Arc<RivetMirror>>,
    config: SwarmConfig,
    events: broadcast::Sender<SwarmEvent>,
    /// Monotonic counter bumped on every persisted event — drives the
    /// `WatchSwarmTasks` list stream.
    tick: watch::Sender<u64>,
    runs: Mutex<HashMap<String, Arc<RunControl>>>,
}

impl Swarm {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<SwarmStore>,
        completer: Arc<dyn Completer>,
        toolset: Arc<dyn Toolset>,
        verifier: Arc<dyn Verifier>,
        embedder: Option<Arc<dyn Embedder>>,
        rivet: Option<Arc<RivetMirror>>,
        config: SwarmConfig,
    ) -> Self {
        let (events, _) = broadcast::channel(config.event_buffer.max(64));
        let (tick, _) = watch::channel(0);
        Self {
            store,
            completer,
            toolset,
            verifier,
            embedder,
            rivet,
            config,
            events,
            tick,
            runs: Mutex::new(HashMap::new()),
        }
    }

    // ---- observability -------------------------------------------------

    pub fn subscribe(&self) -> broadcast::Receiver<SwarmEvent> {
        self.events.subscribe()
    }

    pub fn watch_tick(&self) -> watch::Receiver<u64> {
        self.tick.subscribe()
    }

    pub fn store(&self) -> &Arc<SwarmStore> {
        &self.store
    }

    pub fn agent_count(&self) -> Result<u64> {
        self.store.agent_count()
    }

    // ---- task lifecycle --------------------------------------------------

    pub async fn create_task(
        self: &Arc<Self>,
        prompt: &str,
        mode: RunMode,
        policy: &str,
    ) -> Result<TaskInfo> {
        let id = new_id();
        self.store.insert_task(&id, prompt, mode.as_str(), policy)?;
        let info = self.store.get_task(&id)?.context("task vanished after insert")?;
        self.emit(&id, None, "task.created", &json!({ "mode": mode.as_str(), "policy": policy }))?;
        self.spawn_run(id);
        Ok(info)
    }

    pub fn resume_task(self: &Arc<Self>, task_id: &str) -> Result<()> {
        let task = self
            .store
            .get_task(task_id)?
            .with_context(|| format!("task {task_id} not found"))?;
        if TaskStatus::parse(&task.status).is_some_and(|status| status.is_terminal()) {
            bail!("task {task_id} is already {}", task.status);
        }
        self.control(task_id).pause.store(false, Ordering::Relaxed);
        self.store.set_task_status(task_id, TaskStatus::Queued.as_str(), None)?;
        self.emit(task_id, None, "task.resumed", &json!({}))?;
        self.spawn_run(task_id.to_string());
        Ok(())
    }

    pub fn pause_task(&self, task_id: &str) -> Result<()> {
        self.control(task_id).pause.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn cancel_task(&self, task_id: &str) -> Result<()> {
        let control = self.control(task_id);
        control.cancel.store(true, Ordering::Relaxed);
        control.pause.store(false, Ordering::Relaxed);
        self.store.set_task_status(task_id, TaskStatus::Canceled.as_str(), None)?;
        self.emit(task_id, None, "task.canceled", &json!({}))?;
        Ok(())
    }

    fn spawn_run(self: &Arc<Self>, task_id: String) {
        let swarm = self.clone();
        tokio::spawn(async move {
            if let Err(err) = swarm.run_task(&task_id).await {
                tracing::warn!(task = %task_id, error = format!("{err:#}"), "swarm run failed");
                let _ = swarm
                    .store
                    .set_task_error(&task_id, &format!("{err:#}"), TaskStatus::Failed.as_str());
                let _ = swarm.emit(
                    &task_id,
                    None,
                    "task.failed",
                    &json!({ "error": format!("{err:#}") }),
                );
            }
        });
    }

    fn control(&self, task_id: &str) -> Arc<RunControl> {
        let mut runs = self.runs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        runs.entry(task_id.to_string()).or_default().clone()
    }

    // ---- the run loop ------------------------------------------------------

    async fn run_task(&self, task_id: &str) -> Result<()> {
        let task = self
            .store
            .get_task(task_id)?
            .with_context(|| format!("task {task_id} not found"))?;
        if TaskStatus::parse(&task.status).is_some_and(|status| status.is_terminal()) {
            return Ok(());
        }

        // The plan is deterministic for a prompt, so (re)inserting it is a
        // no-op on resume.
        let steps = narrative::plan(&task.prompt);
        let steps = &steps[..steps.len().min(self.config.max_steps)];
        for step in steps {
            self.store.insert_step(
                &format!("{task_id}:step:{}", step.idx),
                task_id,
                step.idx,
                &step.title,
                step.kind.as_str(),
            )?;
        }
        self.emit(task_id, None, "task.planned", &json!({ "steps": steps.len() }))?;

        // Layer 1: main planner.
        let main_id =
            self.ensure_agent(task_id, None, "main", AgentRole::Main, &narrative::main_actions(&task.prompt))?;
        match self.run_agent(task_id, &main_id, AgentRole::Main, None).await? {
            WorkerOutcome::Done => {}
            WorkerOutcome::Canceled | WorkerOutcome::Paused => return Ok(()),
            WorkerOutcome::Failed(error) => {
                return self.fail_task(task_id, &error);
            }
        }

        // Layer 2: coordinator drives layer-3 workers step by step.
        let coord_id =
            self.ensure_agent(task_id, Some(main_id.as_str()), "coordinator", AgentRole::Coordinator, &narrative::coordinator_actions())?;
        match self
            .run_agent(task_id, &coord_id, AgentRole::Coordinator, None)
            .await?
        {
            WorkerOutcome::Done => Ok(()),
            WorkerOutcome::Canceled | WorkerOutcome::Paused => Ok(()),
            WorkerOutcome::Failed(error) => self.fail_task(task_id, &error),
        }
    }

    fn fail_task(&self, task_id: &str, error: &str) -> Result<()> {
        self.store.set_task_error(task_id, error, TaskStatus::Failed.as_str())?;
        // Anything still pending after a failure is skipped, not lost.
        let pending = self
            .store
            .list_steps(task_id)?
            .into_iter()
            .filter(|step| step.status == StepStatus::Pending.as_str())
            .map(|step| step.idx)
            .collect::<Vec<_>>();
        for idx in pending {
            self.store.set_step_status(task_id, idx, StepStatus::Skipped.as_str(), "skipped after failure")?;
            self.emit(task_id, None, "step.status", &json!({ "idx": idx, "status": "skipped" }))?;
        }
        self.emit(task_id, None, "task.failed", &json!({ "error": error }))?;
        Ok(())
    }

    /// Deterministic agent id so `ensure_agent` is idempotent across resumes.
    fn ensure_agent(
        &self,
        task_id: &str,
        parent: Option<&str>,
        name: &str,
        role: AgentRole,
        actions: &[Action],
    ) -> Result<String> {
        let id = format!("{task_id}:{name}");
        self.store.insert_agent(&id, task_id, parent, name, role.as_str(), role.layer(), actions)?;
        let checkpoint = self.store.get_agent_checkpoint(&id)?.unwrap_or_default();
        let kind = if checkpoint.cursor > 0 { "agent.resumed" } else { "agent.spawned" };
        self.emit(
            task_id,
            Some(&id),
            kind,
            &json!({ "name": name, "role": role.as_str(), "layer": role.layer() }),
        )?;
        if let Some(rivet) = &self.rivet {
            let rivet = rivet.clone();
            let (task_id, agent_id, name) = (task_id.to_string(), id.clone(), name.to_string());
            let role_str = role.as_str();
            tokio::spawn(async move {
                if let Err(err) = rivet.spawn_agent(&task_id, &agent_id, &name, role_str).await {
                    tracing::warn!(task = %task_id, error = %err, "rivet mirror: spawn failed");
                }
            });
        }
        Ok(id)
    }

    async fn run_agent(
        &self,
        task_id: &str,
        agent_id: &str,
        role: AgentRole,
        step_idx: Option<usize>,
    ) -> Result<WorkerOutcome> {
        let Some(checkpoint) = self.store.get_agent_checkpoint(agent_id)? else {
            bail!("agent {agent_id} has no journal");
        };
        let control = self.control(task_id);
        self.store.set_agent_status(agent_id, AgentStatus::Running.as_str())?;
        let ctx = AgentCtx { id: agent_id.to_string(), name: role.as_str().to_string(), role, step_idx };
        for (idx, action) in checkpoint.actions.iter().enumerate().skip(checkpoint.cursor) {
            if control.cancel.load(Ordering::Relaxed) {
                self.store.set_agent_cursor(agent_id, idx)?;
                self.store.set_agent_status(agent_id, AgentStatus::Done.as_str())?;
                return Ok(WorkerOutcome::Canceled);
            }
            if control.pause.load(Ordering::Relaxed) {
                // Cursor stays at the current action; a resume re-executes it.
                self.store.set_agent_cursor(agent_id, idx)?;
                self.store.set_agent_status(agent_id, AgentStatus::Blocked.as_str())?;
                self.store.set_task_status(task_id, TaskStatus::Paused.as_str(), None)?;
                self.emit(task_id, Some(agent_id), "task.paused", &json!({ "agent": agent_id }))?;
                return Ok(WorkerOutcome::Paused);
            }
            if let Action::Wait { ms } = action {
                tokio::time::sleep(Duration::from_millis((*ms).min(2_000))).await;
                self.store.set_agent_cursor(agent_id, idx + 1)?;
                continue;
            }
            match self.apply_action(task_id, &ctx, action).await? {
                ActionOutcome::Continue => {
                    self.store.set_agent_cursor(agent_id, idx + 1)?;
                }
                ActionOutcome::Stop => {
                    self.store.set_agent_cursor(agent_id, idx + 1)?;
                    // A stop is a failure only when nobody asked to stop:
                    // canceled/paused workers stop their coordinator cleanly.
                    if control.cancel.load(Ordering::Relaxed) {
                        self.store.set_agent_status(agent_id, AgentStatus::Done.as_str())?;
                        return Ok(WorkerOutcome::Canceled);
                    }
                    if control.pause.load(Ordering::Relaxed) {
                        self.store.set_agent_status(agent_id, AgentStatus::Blocked.as_str())?;
                        return Ok(WorkerOutcome::Paused);
                    }
                    self.store.set_agent_status(agent_id, AgentStatus::Failed.as_str())?;
                    return Ok(WorkerOutcome::Failed("sandbox verification failed".into()));
                }
            }
        }
        self.store.set_agent_status(agent_id, AgentStatus::Done.as_str())?;
        if let Some(rivet) = &self.rivet {
            let rivet = rivet.clone();
            let (task_id, agent_id) = (task_id.to_string(), agent_id.to_string());
            tokio::spawn(async move {
                if let Err(err) = rivet.checkpoint(&task_id, &agent_id, u64::MAX).await {
                    tracing::warn!(task = %task_id, error = %err, "rivet mirror: checkpoint failed");
                }
            });
        }
        Ok(WorkerOutcome::Done)
    }

    async fn apply_action(
        &self,
        task_id: &str,
        ctx: &AgentCtx,
        action: &Action,
    ) -> Result<ActionOutcome> {
        match action {
            Action::Log { level, text } => {
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.log",
                    &json!({ "level": level, "text": text, "role": ctx.role.as_str() }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::Activity { text } => {
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.activity",
                    &json!({ "text": text, "role": ctx.role.as_str() }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::Progress { pct } => {
                self.emit(task_id, Some(&ctx.id), "agent.progress", &json!({ "pct": pct }))?;
                Ok(ActionOutcome::Continue)
            }
            Action::Llm { prompt } => {
                let mut enriched = prompt.clone();
                // Searchers gather live evidence before asking the model.
                if ctx.role == AgentRole::Searcher {
                    let query: String = prompt.lines().next().unwrap_or("").chars().take(160).collect();
                    let web = self
                        .toolset
                        .web_search(&query, 5)
                        .await
                        .unwrap_or_default();
                    let code = self
                        .toolset
                        .code_search(&query, None, 5)
                        .await
                        .unwrap_or_default();
                    self.emit(
                        task_id,
                        Some(&ctx.id),
                        "tool.results",
                        &json!({ "webHits": web.len(), "codeHits": code.len() }),
                    )?;
                    let evidence = format!(
                        "--- live web results ---\n{}\n--- live code results ---\n{}",
                        web.iter()
                            .map(|hit| format!("• {} — {} ({})", hit.title, hit.snippet, hit.url))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        code.iter()
                            .map(|hit| format!("• {}:{} {}", hit.repo, hit.path, hit.text))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                    let memory = self
                        .remember(Some(task_id), "research", &format!("{query}\n\n{evidence}"))
                        .await;
                    if let Some(memory) = memory {
                        self.emit(
                            task_id,
                            Some(&ctx.id),
                            "memory.saved",
                            &json!({ "id": memory.id, "kind": memory.kind }),
                        )?;
                    }
                    enriched = format!("{prompt}\n\n{evidence}");
                }
                let reply = self.completer.complete(ctx.role, &enriched).await?;
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.llm",
                    &json!({
                        "role": ctx.role.as_str(),
                        "prompt": enriched.chars().take(200).collect::<String>(),
                        "reply": reply,
                    }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::Artifact { path, content, language } => {
                self.store.upsert_artifact(&new_id(), task_id, &ctx.id, path, language, content)?;
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.artifact",
                    &json!({ "path": path, "language": language, "bytes": content.len() }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::ArtifactUpdate { path, verified, note, content } => {
                self.store
                    .upsert_artifact(&new_id(), task_id, &ctx.id, path, "text", content)?;
                self.store.set_artifact_result(task_id, path, verified, note)?;
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.artifact",
                    &json!({ "path": path, "verified": verified, "note": note }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::Verify { paths } => {
                let artifacts = self.store.get_artifacts_by_paths(task_id, paths)?;
                let files: Vec<(String, String)> = artifacts
                    .iter()
                    .map(|artifact| (artifact.path.clone(), artifact.content.clone()))
                    .collect();
                let language = if artifacts.iter().any(|artifact| artifact.language == "python") {
                    "python".to_string()
                } else {
                    artifacts.first().map(|a| a.language.clone()).unwrap_or_else(|| "sh".into())
                };
                let request = VerifyRequest {
                    language,
                    files,
                    command: None,
                    timeout_ms: self.config.verify_timeout_ms,
                };
                let report = self.verifier.verify(request).await?;
                for artifact in &artifacts {
                    let state = if report.passed { VerifyState::Passed } else { VerifyState::Failed };
                    let note = format!("{}: {}", report.engine, &report.log.chars().take(400).collect::<String>());
                    self.store
                        .set_artifact_result(task_id, &artifact.path, state.as_str(), &note)?;
                }
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.verify",
                    &json!({
                        "passed": report.passed,
                        "engine": report.engine,
                        "durationMs": report.duration_ms,
                        "paths": paths,
                        "log": report.log.chars().take(2_000).collect::<String>(),
                    }),
                )?;
                if !report.passed {
                    if let Some(idx) = ctx.step_idx {
                        self.store.set_step_status(task_id, idx, StepStatus::Failed.as_str(), "sandbox verification failed")?;
                        self.emit(task_id, Some(&ctx.id), "step.status", &json!({ "idx": idx, "status": "failed" }))?;
                    }
                    return Ok(ActionOutcome::Stop);
                }
                Ok(ActionOutcome::Continue)
            }
            Action::Step { idx, status, detail } => {
                self.store.set_step_status(task_id, *idx, status, detail)?;
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "step.status",
                    &json!({ "idx": idx, "status": status, "detail": detail }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::TaskStatus { status, summary } => {
                self.store.set_task_status(task_id, status, summary.as_deref())?;
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "task.status",
                    &json!({ "status": status, "summary": summary }),
                )?;
                if let Some(rivet) = &self.rivet {
                    let rivet = rivet.clone();
                    let (task_id, status, summary) = (
                        task_id.to_string(),
                        status.clone(),
                        summary.clone().unwrap_or_default(),
                    );
                    tokio::spawn(async move {
                        if let Err(err) = rivet.task_status(&task_id, &status, &summary).await {
                            tracing::warn!(task = %task_id, error = %err, "rivet mirror: status failed");
                        }
                    });
                }
                Ok(ActionOutcome::Continue)
            }
            Action::SpawnWorker { step_idx } => {
                let task = self
                    .store
                    .get_task(task_id)?
                    .with_context(|| format!("task {task_id} not found"))?;
                let steps = narrative::plan(&task.prompt);
                let Some(step) = steps.get(*step_idx) else {
                    return Ok(ActionOutcome::Continue);
                };
                let worker_id = self.ensure_agent(
                    task_id,
                    Some(ctx.id.as_str()),
                    &narrative::step_name(*step_idx),
                    step.role,
                    &narrative::worker_actions(step.idx, step.kind, &task.prompt),
                )?;
                self.store.set_step_agent(task_id, *step_idx, &worker_id)?;
                // Box the recursive run (worker runs inside the coordinator
                // action) so the async fn has a finite future size.
                match Box::pin(self.run_agent(task_id, &worker_id, step.role, Some(*step_idx))).await? {
                    WorkerOutcome::Done => Ok(ActionOutcome::Continue),
                    // Canceled/paused propagate: the coordinator's own loop
                    // observes the flags on its next action.
                    WorkerOutcome::Canceled | WorkerOutcome::Paused => Ok(ActionOutcome::Stop),
                    WorkerOutcome::Failed(error) => {
                        self.fail_task(task_id, &error)?;
                        Ok(ActionOutcome::Stop)
                    }
                }
            }
            Action::Wait { .. } => Ok(ActionOutcome::Continue),
            Action::Complete { summary } => {
                self.emit(
                    task_id,
                    Some(&ctx.id),
                    "agent.complete",
                    &json!({ "summary": summary, "role": ctx.role.as_str() }),
                )?;
                Ok(ActionOutcome::Continue)
            }
            Action::Fail { error } => {
                self.emit(task_id, Some(&ctx.id), "agent.fail", &json!({ "error": error }))?;
                Ok(ActionOutcome::Stop)
            }
        }
    }

    /// Persist an event and fan it out to every subscriber.
    fn emit(&self, task_id: &str, agent_id: Option<&str>, kind: &str, payload: &serde_json::Value) -> Result<()> {
        let event = self.store.append_event(task_id, agent_id, kind, payload)?;
        let _ = self.events.send(event.clone());
        self.tick.send_modify(|value| *value = value.wrapping_add(1));
        if let Some(rivet) = &self.rivet {
            let rivet = rivet.clone();
            let mirrored = event.clone();
            tokio::spawn(async move {
                if let Err(err) = rivet.event(&mirrored).await {
                    tracing::warn!(task = %mirrored.task_id, error = %err, "rivet mirror: event failed");
                }
            });
        }
        Ok(())
    }

    // ---- direct APIs (RPC/MCP surface) ---------------------------------------

    pub fn list_tasks(&self, limit: usize) -> Result<Vec<TaskInfo>> {
        self.store.list_tasks(limit)
    }

    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskInfo>> {
        self.store.get_task(task_id)
    }

    pub fn task_detail(&self, task_id: &str) -> Result<TaskDetail> {
        let task = self
            .store
            .get_task(task_id)?
            .with_context(|| format!("task {task_id} not found"))?;
        Ok(TaskDetail {
            steps: self.store.list_steps(task_id)?,
            agents: self.store.list_agents(task_id)?,
            artifacts: self.store.list_artifacts(task_id)?,
            events: self.store.list_events(task_id, 0, 500)?,
            task,
        })
    }

    pub async fn remember(&self, task_id: Option<&str>, kind: &str, content: &str) -> Option<MemoryEntry> {
        let embedding = match &self.embedder {
            Some(embedder) => embedder.embed(&[content.to_string()]).await.ok().and_then(|v| v.into_iter().next()),
            None => None,
        };
        self.store
            .save_memory(&new_id(), task_id, "global", kind, content, embedding.as_deref())
            .ok()
    }

    pub async fn search_memory(&self, query: &str, limit: usize) -> Result<Vec<MemoryEntry>> {
        let rows = self.store.list_memory_rows(1_000)?;
        let query_embedding = match &self.embedder {
            Some(embedder) => embedder.embed(&[query.to_string()]).await.ok().and_then(|v| v.into_iter().next()),
            None => None,
        };
        Ok(crate::memory::search(rows, query, query_embedding.as_deref(), limit))
    }

    pub async fn web_search(&self, query: &str, limit: usize) -> Result<Vec<WebHit>> {
        self.toolset.web_search(query, limit).await
    }

    pub async fn code_search(&self, query: &str, repo: Option<&str>, limit: usize) -> Result<Vec<CodeHit>> {
        self.toolset.code_search(query, repo, limit).await
    }

    pub async fn verify_now(&self, request: VerifyRequest) -> Result<crate::llm::VerifyReport> {
        self.verifier.verify(request).await
    }

    pub fn route_stats(&self) -> Result<Vec<RouteStat>> {
        self.store.route_stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{MockCompleter, NoopToolset, NullVerifier};

    fn swarm(dir: &std::path::Path) -> Arc<Swarm> {
        let store = Arc::new(SwarmStore::open(dir).unwrap());
        Arc::new(Swarm::new(
            store,
            Arc::new(MockCompleter),
            Arc::new(NoopToolset),
            Arc::new(NullVerifier),
            None,
            None,
            SwarmConfig::default(),
        ))
    }

    async fn wait_done(swarm: &Arc<Swarm>, task_id: &str) -> TaskInfo {
        for _ in 0..400 {
            if let Some(task) = swarm.get_task(task_id).unwrap() {
                if TaskStatus::parse(&task.status).is_some_and(|status| status.is_terminal()) {
                    return task;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("task did not finish in time");
    }

    #[tokio::test]
    async fn narrative_task_runs_to_done_with_events() {
        let dir = tempfile::tempdir().unwrap();
        let swarm = swarm(dir.path());
        let task = swarm.create_task("Build a slug helper", RunMode::Narrative, "balanced").await.unwrap();
        let done = wait_done(&swarm, &task.id).await;
        assert_eq!(done.status, "done");
        assert!(done.progress == 100, "progress was {}", done.progress);

        let detail = swarm.task_detail(&task.id).unwrap();
        // 8 agents: main, coordinator, six workers.
        assert_eq!(detail.agents.len(), 8, "agents: {:?}", detail.agents.iter().map(|a| a.name.clone()).collect::<Vec<_>>());
        assert!(detail.steps.iter().all(|step| step.status == "done"));
        assert_eq!(detail.artifacts.len(), 3); // module, test, readme
        assert!(!detail.events.is_empty());
        assert!(detail.events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
    }

    #[tokio::test]
    async fn cancel_mid_run_marks_canceled_and_keeps_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SwarmStore::open(dir.path()).unwrap());
        let swarm = Arc::new(Swarm::new(
            store.clone(),
            Arc::new(MockCompleter),
            Arc::new(NoopToolset),
            Arc::new(NullVerifier),
            None,
            None,
            SwarmConfig::default(),
        ));
        // Seed a slow script under the deterministic main-agent id so the
        // engine resumes *our* journal instead of the narrative one.
        store.insert_task("t1", "cancel me", "narrative", "balanced").unwrap();
        let script = vec![
            Action::Log { level: "info".into(), text: "slow start".into() },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::TaskStatus { status: "done".into(), summary: None },
        ];
        store.insert_agent("t1:main", "t1", None, "main", "main", 1, &script).unwrap();

        swarm.resume_task("t1").unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        swarm.cancel_task("t1").unwrap();

        for _ in 0..100 {
            if let Some(task) = swarm.get_task("t1").unwrap() {
                if TaskStatus::parse(&task.status).is_some_and(|status| status.is_terminal()) {
                    assert_eq!(task.status, "canceled");
                    let cp = store.get_agent_checkpoint("t1:main").unwrap().unwrap();
                    assert!(cp.cursor < script.len(), "cursor should not reach the end, was {}", cp.cursor);
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("task was not canceled in time");
    }

    #[tokio::test]
    async fn resume_replays_the_same_script_from_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SwarmStore::open(dir.path()).unwrap());
        let swarm = Arc::new(Swarm::new(
            store.clone(),
            Arc::new(MockCompleter),
            Arc::new(NoopToolset),
            Arc::new(NullVerifier),
            None,
            None,
            SwarmConfig::default(),
        ));
        store.insert_task("t2", "resume me", "narrative", "balanced").unwrap();
        let script = vec![
            Action::Log { level: "info".into(), text: "one".into() },
            Action::Log { level: "info".into(), text: "two".into() },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::Wait { ms: 120 },
            Action::Log { level: "info".into(), text: "three".into() },
            Action::TaskStatus { status: "done".into(), summary: None },
        ];
        store.insert_agent("t2:main", "t2", None, "main", "main", 1, &script).unwrap();

        // Run, pause mid-waits, resume, and check no event fired twice.
        swarm.resume_task("t2").unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        swarm.pause_task("t2").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        swarm.resume_task("t2").unwrap();
        for _ in 0..200 {
            if let Some(task) = swarm.get_task("t2").unwrap() {
                if TaskStatus::parse(&task.status).is_some_and(|status| status.is_terminal()) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let logs = store
            .list_events("t2", 0, 1000)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.kind == "agent.log" && event.agent_id.as_deref() == Some("t2:main")
            })
            .map(|event| event.payload["text"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        assert_eq!(logs, vec!["one", "two", "three"], "each log must fire exactly once: {logs:?}");
    }
}
