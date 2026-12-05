//! Core types for the Zeron swarm orchestration platform.
//!
//! Wire discipline follows the Zeron conventions: every struct serializes to
//! `camelCase`, and every field that may be added later carries
//! `#[serde(default)]` so older readers keep working (see ARCHITECTURE.md §8).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn now() -> DateTime<Utc> {
    Utc::now()
}

pub fn now_iso() -> String {
    now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Lifecycle of a swarm task, mirrored 1:1 onto Rivet durable objects when a
/// Rivet endpoint is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskStatus {
    Queued,
    Planning,
    Running,
    Reviewing,
    Verifying,
    Done,
    Failed,
    Paused,
    Canceled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Planning => "planning",
            TaskStatus::Running => "running",
            TaskStatus::Reviewing => "reviewing",
            TaskStatus::Verifying => "verifying",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
            TaskStatus::Paused => "paused",
            TaskStatus::Canceled => "canceled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "queued" => TaskStatus::Queued,
            "planning" => TaskStatus::Planning,
            "running" => TaskStatus::Running,
            "reviewing" => TaskStatus::Reviewing,
            "verifying" => TaskStatus::Verifying,
            "done" => TaskStatus::Done,
            "failed" => TaskStatus::Failed,
            "paused" => TaskStatus::Paused,
            "canceled" => TaskStatus::Canceled,
            _ => return None,
        })
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Failed | TaskStatus::Canceled)
    }
}

/// The three cowork layers: a main planner, coordinators that dispatch, and
/// workers that execute. Layer numbers match `SwarmAgentInfo::layer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentRole {
    Main,
    Coordinator,
    Coder,
    Searcher,
    Reviewer,
    Tester,
}

impl AgentRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentRole::Main => "main",
            AgentRole::Coordinator => "coordinator",
            AgentRole::Coder => "coder",
            AgentRole::Searcher => "searcher",
            AgentRole::Reviewer => "reviewer",
            AgentRole::Tester => "tester",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "main" => AgentRole::Main,
            "coordinator" => AgentRole::Coordinator,
            "coder" => AgentRole::Coder,
            "searcher" => AgentRole::Searcher,
            "reviewer" => AgentRole::Reviewer,
            "tester" => AgentRole::Tester,
            _ => return None,
        })
    }

    /// Every role is routed through OmniRoute; the role name is the routing
    /// key the gateway uses to pick a model per policy.
    pub fn layer(&self) -> u8 {
        match self {
            AgentRole::Main => 1,
            AgentRole::Coordinator => 2,
            _ => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentStatus {
    Idle,
    Running,
    Blocked,
    Done,
    Failed,
}

impl AgentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentStatus::Idle => "idle",
            AgentStatus::Running => "running",
            AgentStatus::Blocked => "blocked",
            AgentStatus::Done => "done",
            AgentStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepKind {
    Recon,
    Implement,
    Tests,
    Verify,
    Review,
    Integrate,
}

impl StepKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            StepKind::Recon => "recon",
            StepKind::Implement => "implement",
            StepKind::Tests => "tests",
            StepKind::Verify => "verify",
            StepKind::Review => "review",
            StepKind::Integrate => "integrate",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepStatus {
    Pending,
    Active,
    Done,
    Failed,
    Skipped,
}

impl StepStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            StepStatus::Pending => "pending",
            StepStatus::Active => "active",
            StepStatus::Done => "done",
            StepStatus::Failed => "failed",
            StepStatus::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => StepStatus::Pending,
            "active" => StepStatus::Active,
            "done" => StepStatus::Done,
            "failed" => StepStatus::Failed,
            "skipped" => StepStatus::Skipped,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerifyState {
    Pending,
    Passed,
    Failed,
}

impl VerifyState {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerifyState::Pending => "pending",
            VerifyState::Passed => "passed",
            VerifyState::Failed => "failed",
        }
    }
}

/// How a task runs: `narrative` is fully deterministic and offline (research
/// scaffolding, real sandbox verification), `llm` routes text work through
/// OmniRoute-backed completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunMode {
    Narrative,
    Llm,
}

impl RunMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunMode::Narrative => "narrative",
            RunMode::Llm => "llm",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "narrative" => Some(RunMode::Narrative),
            "llm" => Some(RunMode::Llm),
            _ => None,
        }
    }
}

/// One step of an agent's durable script. A checkpoint is `(cursor, actions)`:
/// the agent resumes by replaying from `cursor`, so every action must be
/// idempotent from the store's point of view (upserts, not blind appends).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum Action {
    Log {
        level: String,
        text: String,
    },
    Activity {
        text: String,
    },
    Progress {
        pct: u8,
    },
    /// Ask the routed LLM (via the `Completer` impl) for a reply. For
    /// `Searcher` agents the engine first gathers live web/code search
    /// results and prepends them to the prompt.
    Llm {
        prompt: String,
    },
    Artifact {
        path: String,
        content: String,
        #[serde(default = "default_language")]
        language: String,
    },
    ArtifactUpdate {
        path: String,
        content: String,
        verified: String,
        note: String,
    },
    /// Run the sandbox verifier over the given artifact paths.
    Verify {
        #[serde(default)]
        paths: Vec<String>,
    },
    Step {
        idx: usize,
        status: String,
        #[serde(default)]
        detail: String,
    },
    TaskStatus {
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Coordinator verb: spawn (or resume) the worker bound to a plan step.
    SpawnWorker {
        step_idx: usize,
    },
    Wait {
        ms: u64,
    },
    Complete {
        summary: String,
    },
    Fail {
        error: String,
    },
}

fn default_language() -> String {
    "text".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    #[serde(default)]
    pub cursor: usize,
    #[serde(default)]
    pub actions: Vec<Action>,
}

/// A live event, broadcast to subscribers (UI watches, MCP callers) and
/// persisted as a durable journal so a `WatchSwarmTask` connection can replay
/// from sequence zero after a reconnect.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmEvent {
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub policy: String,
    pub status: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub step_count: usize,
    #[serde(default)]
    pub steps_done: usize,
    #[serde(default)]
    pub progress: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepInfo {
    pub id: String,
    pub task_id: String,
    pub idx: usize,
    pub title: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub layer: u8,
    pub status: String,
    #[serde(default)]
    pub cursor: usize,
    #[serde(default)]
    pub action_count: usize,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInfo {
    pub id: String,
    pub task_id: String,
    pub agent_id: String,
    pub path: String,
    #[serde(default)]
    pub language: String,
    pub content: String,
    #[serde(default)]
    pub verified: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub kind: String,
    pub content: String,
    #[serde(default)]
    pub keywords: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteUsage {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub policy: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default)]
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteStat {
    pub model: String,
    pub role: String,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub avg_latency_ms: f64,
}

/// Everything the task cockpit screen needs in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub task: TaskInfo,
    #[serde(default)]
    pub steps: Vec<StepInfo>,
    #[serde(default)]
    pub agents: Vec<AgentInfo>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactInfo>,
    #[serde(default)]
    pub events: Vec<SwarmEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebHit {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeHit {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_wire_format_is_tagged_camel_case() {
        let action = Action::Progress { pct: 42 };
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["t"], "progress");
        assert_eq!(json["pct"], 42);
        let back: Action = serde_json::from_value(json).unwrap();
        assert_eq!(action, back);
    }

    #[test]
    fn statuses_roundtrip_through_strings() {
        for status in [
            TaskStatus::Queued,
            TaskStatus::Running,
            TaskStatus::Done,
            TaskStatus::Failed,
            TaskStatus::Paused,
            TaskStatus::Canceled,
        ] {
            assert_eq!(TaskStatus::parse(status.as_str()), Some(status));
        }
        assert!(TaskStatus::parse("nope").is_none());
    }

    #[test]
    fn layer_matches_cowork_topology() {
        assert_eq!(AgentRole::Main.layer(), 1);
        assert_eq!(AgentRole::Coordinator.layer(), 2);
        assert_eq!(AgentRole::Tester.layer(), 3);
    }

    #[test]
    fn checkpoint_replays_additive_defaults() {
        // Simulates an older payload without `actions` — must still parse.
        let cp: Checkpoint = serde_json::from_str(r#"{"cursor":3}"#).unwrap();
        assert_eq!(cp.cursor, 3);
        assert!(cp.actions.is_empty());
    }
}
