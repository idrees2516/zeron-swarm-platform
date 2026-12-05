//! Durable swarm state: one SQLite store (`swarm.sqlite3`) holding tasks,
//! agents (with their checkpoint scripts), steps, artifacts, the event
//! journal, semantic memory, and OmniRoute usage stats.
//!
//! Concurrency follows the "agents as state, not processes" pattern: the
//! store is a single `Mutex<Connection>` with short, synchronous critical
//! sections — the same trick that lets tiny hardware host thousands of
//! agents, and the same durability model Rivet gives a durable object
//! (per-actor SQLite).

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::types::*;

const MIGRATIONS: &[&str] = &[
    // v1 — initial schema
    "CREATE TABLE swarm_tasks (
        id TEXT PRIMARY KEY,
        prompt TEXT NOT NULL,
        mode TEXT NOT NULL,
        policy TEXT NOT NULL,
        status TEXT NOT NULL,
        summary TEXT NOT NULL DEFAULT '',
        error TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    ) STRICT",
    "CREATE TABLE swarm_steps (
        id TEXT PRIMARY KEY,
        task_id TEXT NOT NULL,
        idx INTEGER NOT NULL,
        title TEXT NOT NULL,
        kind TEXT NOT NULL,
        status TEXT NOT NULL,
        detail TEXT NOT NULL DEFAULT '',
        agent_id TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(task_id, idx)
    ) STRICT",
    "CREATE TABLE swarm_agents (
        id TEXT PRIMARY KEY,
        task_id TEXT NOT NULL,
        parent_id TEXT,
        name TEXT NOT NULL,
        role TEXT NOT NULL,
        layer INTEGER NOT NULL,
        status TEXT NOT NULL,
        cursor INTEGER NOT NULL DEFAULT 0,
        actions TEXT NOT NULL DEFAULT '[]',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    ) STRICT",
    "CREATE TABLE swarm_artifacts (
        id TEXT PRIMARY KEY,
        task_id TEXT NOT NULL,
        agent_id TEXT NOT NULL,
        path TEXT NOT NULL,
        language TEXT NOT NULL DEFAULT 'text',
        content TEXT NOT NULL,
        verified TEXT NOT NULL DEFAULT 'pending',
        note TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(task_id, path)
    ) STRICT",
    "CREATE TABLE swarm_events (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        task_id TEXT NOT NULL,
        agent_id TEXT,
        kind TEXT NOT NULL,
        payload TEXT NOT NULL,
        ts TEXT NOT NULL
    ) STRICT",
    "CREATE INDEX swarm_events_task ON swarm_events(task_id, seq)",
    "CREATE TABLE swarm_memory (
        id TEXT PRIMARY KEY,
        task_id TEXT,
        scope TEXT NOT NULL DEFAULT 'global',
        kind TEXT NOT NULL DEFAULT 'note',
        content TEXT NOT NULL,
        keywords TEXT NOT NULL DEFAULT '',
        embedding TEXT,
        created_at TEXT NOT NULL
    ) STRICT",
    "CREATE TABLE swarm_route_usage (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        task_id TEXT,
        model TEXT NOT NULL,
        role TEXT NOT NULL,
        policy TEXT NOT NULL,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cost_usd REAL NOT NULL DEFAULT 0.0,
        latency_ms INTEGER NOT NULL DEFAULT 0,
        ts TEXT NOT NULL
    ) STRICT",
];

pub struct SwarmStore {
    conn: Mutex<Connection>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn row_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskInfo> {
    Ok(TaskInfo {
        id: row.get(0)?,
        prompt: row.get(1)?,
        mode: row.get(2)?,
        policy: row.get(3)?,
        status: row.get(4)?,
        summary: row.get(5)?,
        error: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        step_count: 0,
        steps_done: 0,
        progress: 0,
    })
}

impl SwarmStore {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(dir.as_ref())?;
        let mut conn = Connection::open(dir.as_ref().join("swarm.sqlite3"))
            .with_context(|| "opening swarm.sqlite3")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Self::migrate(&mut conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn migrate(conn: &mut Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS swarm_schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL) STRICT",
        )?;
        let current: i64 = conn
            .query_row("SELECT COALESCE(MAX(version), 0) FROM swarm_schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap_or(0);
        for (idx, sql) in MIGRATIONS.iter().enumerate() {
            let version = (idx + 1) as i64;
            if version <= current {
                continue;
            }
            conn.execute_batch(sql)?;
            conn.execute(
                "INSERT INTO swarm_schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![version, now_iso()],
            )?;
        }
        Ok(())
    }

    // ---- tasks ---------------------------------------------------------

    pub fn insert_task(&self, id: &str, prompt: &str, mode: &str, policy: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT OR IGNORE INTO swarm_tasks (id, prompt, mode, policy, status, summary, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, '', '', ?6, ?6)",
            params![id, prompt, mode, policy, TaskStatus::Queued.as_str(), now_iso()],
        )?;
        Ok(())
    }

    pub fn set_task_status(&self, id: &str, status: &str, summary: Option<&str>) -> Result<()> {
        let conn = lock(&self.conn);
        match summary {
            Some(summary) => conn.execute(
                "UPDATE swarm_tasks SET status=?2, summary=?3, updated_at=?4 WHERE id=?1",
                params![id, status, summary, now_iso()],
            )?,
            None => conn.execute(
                "UPDATE swarm_tasks SET status=?2, updated_at=?3 WHERE id=?1",
                params![id, status, now_iso()],
            )?,
        };
        Ok(())
    }

    pub fn set_task_error(&self, id: &str, error: &str, status: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_tasks SET status=?2, error=?3, updated_at=?4 WHERE id=?1",
            params![id, status, error, now_iso()],
        )?;
        Ok(())
    }

    pub fn get_task(&self, id: &str) -> Result<Option<TaskInfo>> {
        let conn = lock(&self.conn);
        let mut task = conn
            .query_row(
                "SELECT id, prompt, mode, policy, status, summary, error, created_at, updated_at
                 FROM swarm_tasks WHERE id=?1",
                params![id],
                row_task,
            )
            .optional()?;
        if let Some(task) = task.as_mut() {
            let (count, done): (usize, usize) = conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status IN ('done','skipped') THEN 1 ELSE 0 END), 0)
                     FROM swarm_steps WHERE task_id=?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or((0, 0));
            task.step_count = count;
            task.steps_done = done;
            task.progress = if count == 0 { 0 } else { ((done as f32 / count as f32) * 100.0).round() as u8 };
        }
        Ok(task)
    }

    pub fn list_tasks(&self, limit: usize) -> Result<Vec<TaskInfo>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, prompt, mode, policy, status, summary, error, created_at, updated_at
             FROM swarm_tasks ORDER BY created_at DESC LIMIT ?1",
        )?;
        let mut tasks = stmt
            .query_map(params![limit as i64], row_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for task in tasks.iter_mut() {
            let (count, done): (usize, usize) = conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status IN ('done','skipped') THEN 1 ELSE 0 END), 0)
                     FROM swarm_steps WHERE task_id=?1",
                    params![task.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or((0, 0));
            task.step_count = count;
            task.steps_done = done;
            task.progress = if count == 0 { 0 } else { ((done as f32 / count as f32) * 100.0).round() as u8 };
        }
        Ok(tasks)
    }

    // ---- steps ---------------------------------------------------------

    pub fn insert_step(&self, id: &str, task_id: &str, idx: usize, title: &str, kind: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT OR IGNORE INTO swarm_steps (id, task_id, idx, title, kind, status, detail, agent_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', '', NULL, ?6, ?6)",
            params![id, task_id, idx as i64, title, kind, now_iso()],
        )?;
        Ok(())
    }

    pub fn set_step_status(&self, task_id: &str, idx: usize, status: &str, detail: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_steps SET status=?3, detail=?4, updated_at=?5 WHERE task_id=?1 AND idx=?2",
            params![task_id, idx as i64, status, detail, now_iso()],
        )?;
        Ok(())
    }

    pub fn set_step_agent(&self, task_id: &str, idx: usize, agent_id: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_steps SET agent_id=?3, updated_at=?4 WHERE task_id=?1 AND idx=?2",
            params![task_id, idx as i64, agent_id, now_iso()],
        )?;
        Ok(())
    }

    pub fn list_steps(&self, task_id: &str) -> Result<Vec<StepInfo>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, idx, title, kind, status, detail, agent_id, created_at, updated_at
             FROM swarm_steps WHERE task_id=?1 ORDER BY idx",
        )?;
        let steps = stmt
            .query_map(params![task_id], |row| {
                Ok(StepInfo {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    idx: row.get::<_, i64>(2)? as usize,
                    title: row.get(3)?,
                    kind: row.get(4)?,
                    status: row.get(5)?,
                    detail: row.get(6)?,
                    agent_id: row.get(7)?,
                    created_at: row.get(8)?,
                    updated_at: row.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(steps)
    }

    // ---- agents --------------------------------------------------------

    pub fn insert_agent(
        &self,
        id: &str,
        task_id: &str,
        parent_id: Option<&str>,
        name: &str,
        role: &str,
        layer: u8,
        actions: &[Action],
    ) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT OR IGNORE INTO swarm_agents (id, task_id, parent_id, name, role, layer, status, cursor, actions, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'idle', 0, ?7, ?8, ?8)",
            params![
                id,
                task_id,
                parent_id,
                name,
                role,
                layer as i64,
                serde_json::to_string(actions).unwrap_or_else(|_| "[]".into()),
                now_iso()
            ],
        )?;
        Ok(())
    }

    pub fn set_agent_status(&self, id: &str, status: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_agents SET status=?2, updated_at=?3 WHERE id=?1",
            params![id, status, now_iso()],
        )?;
        Ok(())
    }

    pub fn set_agent_cursor(&self, id: &str, cursor: usize) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_agents SET cursor=?2, updated_at=?3 WHERE id=?1",
            params![id, cursor as i64, now_iso()],
        )?;
        Ok(())
    }

    pub fn get_agent_checkpoint(&self, id: &str) -> Result<Option<Checkpoint>> {
        let conn = lock(&self.conn);
        let row = conn
            .query_row(
                "SELECT cursor, actions FROM swarm_agents WHERE id=?1",
                params![id],
                |row| Ok((row.get::<_, i64>(0)? as usize, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((cursor, actions_json)) = row else { return Ok(None) };
        let actions: Vec<Action> = serde_json::from_str(&actions_json).context("agent actions journal")?;
        Ok(Some(Checkpoint { cursor, actions }))
    }

    pub fn list_agents(&self, task_id: &str) -> Result<Vec<AgentInfo>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, parent_id, name, role, layer, status, cursor, actions, created_at, updated_at
             FROM swarm_agents WHERE task_id=?1 ORDER BY created_at",
        )?;
        let agents = stmt
            .query_map(params![task_id], |row| {
                let actions: String = row.get(8)?;
                let action_count = serde_json::from_str::<Vec<Action>>(&actions)
                    .map(|v| v.len())
                    .unwrap_or(0);
                Ok(AgentInfo {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    parent_id: row.get(2)?,
                    name: row.get(3)?,
                    role: row.get(4)?,
                    layer: row.get::<_, i64>(5)? as u8,
                    status: row.get(6)?,
                    cursor: row.get::<_, i64>(7)? as usize,
                    action_count,
                    created_at: row.get(9)?,
                    updated_at: row.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(agents)
    }

    pub fn agent_count(&self) -> Result<u64> {
        let conn = lock(&self.conn);
        let count = conn.query_row("SELECT COUNT(*) FROM swarm_agents", [], |row| row.get::<_, i64>(0))?;
        Ok(count as u64)
    }

    // ---- artifacts -----------------------------------------------------

    pub fn upsert_artifact(
        &self,
        id: &str,
        task_id: &str,
        agent_id: &str,
        path: &str,
        language: &str,
        content: &str,
    ) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT INTO swarm_artifacts (id, task_id, agent_id, path, language, content, verified, note, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', '', ?7, ?7)
             ON CONFLICT(task_id, path) DO UPDATE SET content=excluded.content, language=excluded.language, agent_id=excluded.agent_id, updated_at=excluded.updated_at",
            params![id, task_id, agent_id, path, language, content, now_iso()],
        )?;
        Ok(())
    }

    pub fn set_artifact_result(&self, task_id: &str, path: &str, verified: &str, note: &str) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE swarm_artifacts SET verified=?3, note=?4, updated_at=?5 WHERE task_id=?1 AND path=?2",
            params![task_id, path, verified, note, now_iso()],
        )?;
        Ok(())
    }

    pub fn list_artifacts(&self, task_id: &str) -> Result<Vec<ArtifactInfo>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, agent_id, path, language, content, verified, note, created_at, updated_at
             FROM swarm_artifacts WHERE task_id=?1 ORDER BY path",
        )?;
        let artifacts = stmt
            .query_map(params![task_id], |row| {
                Ok(ArtifactInfo {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    agent_id: row.get(2)?,
                    path: row.get(3)?,
                    language: row.get(4)?,
                    content: row.get(5)?,
                    verified: row.get(6)?,
                    note: row.get(7)?,
                    created_at: row.get(8)?,
                    updated_at: row.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(artifacts)
    }

    pub fn get_artifacts_by_paths(&self, task_id: &str, paths: &[String]) -> Result<Vec<ArtifactInfo>> {
        let all = self.list_artifacts(task_id)?;
        Ok(all
            .into_iter()
            .filter(|artifact| paths.is_empty() || paths.contains(&artifact.path))
            .collect())
    }

    // ---- event journal ---------------------------------------------------

    pub fn append_event(
        &self,
        task_id: &str,
        agent_id: Option<&str>,
        kind: &str,
        payload: &serde_json::Value,
    ) -> Result<SwarmEvent> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT INTO swarm_events (task_id, agent_id, kind, payload, ts) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task_id, agent_id, kind, payload.to_string(), now_iso()],
        )?;
        let seq = conn.last_insert_rowid();
        Ok(SwarmEvent {
            seq,
            task_id: task_id.to_string(),
            agent_id: agent_id.map(str::to_string),
            kind: kind.to_string(),
            payload: payload.clone(),
            ts: now_iso(),
        })
    }

    pub fn list_events(&self, task_id: &str, after_seq: i64, limit: usize) -> Result<Vec<SwarmEvent>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT seq, task_id, agent_id, kind, payload, ts FROM swarm_events
             WHERE task_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3",
        )?;
        let events = stmt
            .query_map(params![task_id, after_seq, limit as i64], |row| {
                Ok(SwarmEvent {
                    seq: row.get(0)?,
                    task_id: row.get(1)?,
                    agent_id: row.get(2)?,
                    kind: row.get(3)?,
                    payload: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or(serde_json::Value::Null),
                    ts: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events)
    }

    // ---- semantic memory ---------------------------------------------------

    pub fn save_memory(
        &self,
        id: &str,
        task_id: Option<&str>,
        scope: &str,
        kind: &str,
        content: &str,
        embedding: Option<&[f32]>,
    ) -> Result<MemoryEntry> {
        let keywords = crate::memory::keywords_of(content);
        let embedding_json = embedding
            .map(|vector| serde_json::to_string(vector).unwrap_or_else(|_| "null".into()))
            .unwrap_or_else(|| "null".into());
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT INTO swarm_memory (id, task_id, scope, kind, content, keywords, embedding, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO NOTHING",
            params![id, task_id, scope, kind, content, keywords, embedding_json, now_iso()],
        )?;
        Ok(MemoryEntry {
            id: id.to_string(),
            task_id: task_id.map(str::to_string),
            scope: scope.to_string(),
            kind: kind.to_string(),
            content: content.to_string(),
            keywords,
            created_at: now_iso(),
            score: 1.0,
        })
    }

    pub fn list_memory_rows(&self, limit: usize) -> Result<Vec<crate::memory::MemoryRow>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, scope, kind, content, keywords, embedding, created_at FROM swarm_memory
             ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let embedding_json: Option<String> = row.get(6)?;
                let entry = MemoryEntry {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    scope: row.get(2)?,
                    kind: row.get(3)?,
                    content: row.get(4)?,
                    keywords: row.get(5)?,
                    created_at: row.get(7)?,
                    score: 0.0,
                };
                let embedding = embedding_json
                    .and_then(|json| serde_json::from_str::<Vec<f32>>(&json).ok());
                Ok(crate::memory::MemoryRow { entry, embedding })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_memory(&self, limit: usize) -> Result<Vec<MemoryEntry>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, scope, kind, content, keywords, created_at FROM swarm_memory
             ORDER BY created_at DESC LIMIT ?1",
        )?;
        let entries = stmt
            .query_map(params![limit as i64], |row| {
                Ok(MemoryEntry {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    scope: row.get(2)?,
                    kind: row.get(3)?,
                    content: row.get(4)?,
                    keywords: row.get(5)?,
                    created_at: row.get(6)?,
                    score: 0.0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    }

    // ---- OmniRoute usage ----------------------------------------------------

    pub fn record_usage(&self, usage: &RouteUsage) -> Result<()> {
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT INTO swarm_route_usage (task_id, model, role, policy, input_tokens, output_tokens, cost_usd, latency_ms, ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                usage.task_id,
                usage.model,
                usage.role,
                usage.policy,
                usage.input_tokens as i64,
                usage.output_tokens as i64,
                usage.cost_usd,
                usage.latency_ms as i64,
                usage.ts
            ],
        )?;
        Ok(())
    }

    pub fn route_stats(&self) -> Result<Vec<RouteStat>> {
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT model, role, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cost_usd), AVG(latency_ms)
             FROM swarm_route_usage GROUP BY model, role ORDER BY SUM(cost_usd) DESC",
        )?;
        let stats = stmt
            .query_map([], |row| {
                Ok(RouteStat {
                    model: row.get(0)?,
                    role: row.get(1)?,
                    calls: row.get(2)?,
                    input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
                    output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0) as u64,
                    cost_usd: row.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                    avg_latency_ms: row.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> SwarmStore {
        let dir = tempfile::tempdir().unwrap();
        SwarmStore::open(dir.path()).unwrap()
    }

    #[test]
    fn task_roundtrip_and_progress() {
        let store = store();
        store.insert_task("t1", "Build a CLI tool", "narrative", "balanced").unwrap();
        for idx in 0..4 {
            store.insert_step(&format!("s{idx}"), "t1", idx, "step", "recon").unwrap();
        }
        store.set_step_status("t1", 0, "done", "ok").unwrap();
        let task = store.get_task("t1").unwrap().unwrap();
        assert_eq!(task.status, "queued");
        assert_eq!(task.step_count, 4);
        assert_eq!(task.steps_done, 1);
        assert_eq!(task.progress, 25);
        store.set_task_status("t1", "running", Some("on track")).unwrap();
        assert_eq!(store.get_task("t1").unwrap().unwrap().status, "running");
    }

    #[test]
    fn checkpoint_roundtrip() {
        let store = store();
        let actions = vec![
            Action::Log { level: "info".into(), text: "hello".into() },
            Action::Progress { pct: 50 },
        ];
        store
            .insert_agent("a1", "t1", None, "coord", "coordinator", 2, &actions)
            .unwrap();
        store.set_agent_cursor("a1", 2).unwrap();
        let cp = store.get_agent_checkpoint("a1").unwrap().unwrap();
        assert_eq!(cp.cursor, 2);
        assert_eq!(cp.actions.len(), 2);
        assert_eq!(cp.actions[1], Action::Progress { pct: 50 });
    }

    #[test]
    fn event_journal_is_monotonic() {
        let store = store();
        let first = store.append_event("t1", None, "task.status", &serde_json::json!({"status":"queued"})).unwrap();
        let second = store.append_event("t1", Some("a1"), "agent.log", &serde_json::json!({"text":"hi"})).unwrap();
        assert!(second.seq > first.seq);
        let replay = store.list_events("t1", 0, 10).unwrap();
        assert_eq!(replay.len(), 2);
        let tail = store.list_events("t1", first.seq, 10).unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].kind, "agent.log");
    }

    #[test]
    fn usage_aggregates_by_model() {
        let store = store();
        for cost in [0.01, 0.02] {
            store
                .record_usage(&RouteUsage {
                    model: "claude-sonnet-4.6".into(),
                    role: "coder".into(),
                    policy: "balanced".into(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cost_usd: cost,
                    latency_ms: 800,
                    task_id: Some("t1".into()),
                    ts: now_iso(),
                })
                .unwrap();
        }
        let stats = store.route_stats().unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].calls, 2);
        assert!((stats[0].cost_usd - 0.03).abs() < 1e-9);
        assert_eq!(stats[0].avg_latency_ms, 800.0);
    }
}
