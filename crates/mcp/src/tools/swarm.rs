//! Swarm tools for MCP callers: agents can spawn swarms, search the web and
//! online code, use the shared memory and sandbox, drive the browser, and
//! read routing stats — all through the engine's swarm RPC surface.

use serde::Deserialize;
use serde_json::{Value, json};
use zeron_rpc::methods;

use super::{ToolDef, Tools};

pub(super) const NAMES: [&str; 12] = [
    "swarm_task_create",
    "swarm_task_list",
    "swarm_task_get",
    "swarm_task_cancel",
    "swarm_web_search",
    "swarm_code_search",
    "swarm_memory_save",
    "swarm_memory_search",
    "swarm_memory_list",
    "swarm_sandbox_verify",
    "swarm_computer_use",
    "swarm_route_stats",
];

fn task_id_schema() -> Value {
    json!({ "type": "string", "description": "The swarm task id, from swarm_task_create or swarm_task_list." })
}

pub(super) fn catalog() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "swarm_task_create",
            description: "Start a swarm task: a main agent plans, a coordinator dispatches one worker per step (recon with live web + code search, implementation, tests, sandbox verification, review, integration), and every step gates on the sandbox verifier. Returns the task; poll it with swarm_task_get. `mode`: `narrative` (deterministic, offline) or `llm` (routed through OmniRoute). `policy`: quality, balanced, latency, or cost.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "What the swarm should research, build, test, and hand off." },
                    "mode": { "type": "string", "enum": ["narrative", "llm"], "default": "narrative" },
                    "policy": { "type": "string", "enum": ["quality", "balanced", "latency", "cost"], "default": "balanced" }
                },
                "required": ["prompt"]
            }),
        },
        ToolDef {
            name: "swarm_task_list",
            description: "The swarm tasks on this device: id, prompt, status, progress, and step counts.",
            input_schema: json!({
                "type": "object",
                "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50 } }
            }),
        },
        ToolDef {
            name: "swarm_task_get",
            description: "One swarm task's full board: task, plan steps, agents with their checkpoints, artifacts with sandbox verification results, and the event journal.",
            input_schema: json!({ "type": "object", "properties": { "taskId": task_id_schema() }, "required": ["taskId"] }),
        },
        ToolDef {
            name: "swarm_task_cancel",
            description: "Cancel a running swarm task. Its agents stop at their next action; checkpoints keep their cursors so a resume would continue there.",
            input_schema: json!({ "type": "object", "properties": { "taskId": task_id_schema() }, "required": ["taskId"] }),
        },
        ToolDef {
            name: "swarm_web_search",
            description: "Web search through the configured provider chain (Brave, then Tavily, then DuckDuckGo Lite). Returns title, url, and snippet for each hit.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 5 }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "swarm_code_search",
            description: "Search online code: a global Sourcegraph search by default, a GitHub repo's code (owner/name; the GitHub API when GITHUB_TOKEN is set, otherwise a shallow clone + ripgrep) when `repo` is given, or ripgrep a local checkout when `repo` is an absolute path. Returns repo, path, line, and the matching text.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search pattern (regex for ripgrep, literal otherwise)." },
                    "repo": { "type": "string", "description": "owner/name, an absolute local path, or omit for a global search." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "swarm_memory_save",
            description: "Save a note or finding to the swarm's semantic memory (keyword-searchable, embedding-searchable when OmniRoute is configured) so later agents can recall it.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "kind": { "type": "string", "default": "note", "description": "e.g. note, research, decision." },
                    "taskId": { "type": "string", "description": "Optional swarm task to attribute the memory to." }
                },
                "required": ["content"]
            }),
        },
        ToolDef {
            name: "swarm_memory_search",
            description: "Search the swarm's semantic memory (blended keyword and embedding scores). Returns matching entries with scores.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "swarm_memory_list",
            description: "The newest entries in the swarm's semantic memory.",
            input_schema: json!({
                "type": "object",
                "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50 } }
            }),
        },
        ToolDef {
            name: "swarm_sandbox_verify",
            description: "Run files in the swarm's sandbox and report pass/fail with the full log. The backend auto-detects nvx (micro-VM), unkernel (WASM Linux), Docker, or a plain process; default command is python3/node/sh on a tests/* entrypoint. Use it to verify code before claiming it works.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "language": { "type": "string", "enum": ["python", "javascript", "sh"], "default": "python" },
                    "files": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative path, e.g. src/mod.py or tests/test_mod.py." },
                                "content": { "type": "string" }
                            },
                            "required": ["path", "content"]
                        },
                        "minItems": 1
                    },
                    "command": { "type": "string", "description": "Optional shell command (run in the sandbox workdir) instead of the language default." },
                    "timeoutMs": { "type": "integer", "minimum": 1000, "maximum": 120000, "default": 30000 }
                },
                "required": ["files"]
            }),
        },
        ToolDef {
            name: "swarm_computer_use",
            description: "Drive the swarm's browser computer use: structural snapshots with refs (e1, e2, ...) and deterministic act-on-ref — click, type, scroll, goto, or screenshot (PNG data URL for vision grounding). Launches headless Chrome on first use.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": { "t": { "const": "goto" }, "url": { "type": "string" } },
                                "required": ["t", "url"]
                            },
                            {
                                "type": "object",
                                "properties": { "t": { "const": "click" }, "ref": { "type": "string", "description": "Element ref from a snapshot, e.g. e3." } },
                                "required": ["t", "ref"]
                            },
                            {
                                "type": "object",
                                "properties": { "t": { "const": "type" }, "ref": { "type": "string" }, "text": { "type": "string" } },
                                "required": ["t", "ref", "text"]
                            },
                            {
                                "type": "object",
                                "properties": { "t": { "const": "scroll" }, "dy": { "type": "integer" } },
                                "required": ["t", "dy"]
                            },
                            { "type": "object", "properties": { "t": { "const": "screenshot" } }, "required": ["t"] },
                            { "type": "object", "properties": { "t": { "const": "currentUrl" } }, "required": ["t"] },
                            {
                                "type": "object",
                                "properties": { "t": { "const": "snapshot" }, "url": { "type": "string", "description": "Optional URL to navigate to first." } },
                                "required": ["t"]
                            }
                        ]
                    }
                },
                "required": ["action"]
            }),
        },
        ToolDef {
            name: "swarm_route_stats",
            description: "OmniRoute usage stats grouped by model and role: calls, tokens, cost, and average latency.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
    ]
}

#[derive(Deserialize)]
struct TaskIdArgs {
    #[serde(rename = "taskId")]
    task_id: String,
}

fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, String> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))
}

impl Tools {
    pub(super) async fn swarm(&self, tool: &str, args: Value) -> Result<Value, String> {
        let result = match tool {
            "swarm_task_create" => {
                #[derive(Deserialize)]
                struct Args {
                    prompt: String,
                    mode: Option<String>,
                    policy: Option<String>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(
                        methods::SWARM_CREATE_TASK,
                        json!({ "prompt": args.prompt, "mode": args.mode, "policy": args.policy }),
                    )
                    .await
            }
            "swarm_task_list" => {
                #[derive(Deserialize)]
                struct Args {
                    limit: Option<usize>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(methods::SWARM_LIST_TASKS, json!({ "limit": args.limit }))
                    .await
            }
            "swarm_task_get" => {
                let args: TaskIdArgs = parse(args)?;
                self.zeron
                    .call(methods::SWARM_GET_TASK, json!({ "taskId": args.task_id }))
                    .await
            }
            "swarm_task_cancel" => {
                let args: TaskIdArgs = parse(args)?;
                self.zeron
                    .call(methods::SWARM_CANCEL_TASK, json!({ "taskId": args.task_id }))
                    .await
            }
            "swarm_web_search" => {
                #[derive(Deserialize)]
                struct Args {
                    query: String,
                    limit: Option<usize>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(
                        methods::SWARM_SEARCH_WEB,
                        json!({ "query": args.query, "limit": args.limit }),
                    )
                    .await
            }
            "swarm_code_search" => {
                #[derive(Deserialize)]
                struct Args {
                    query: String,
                    repo: Option<String>,
                    limit: Option<usize>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(
                        methods::SWARM_SEARCH_CODE,
                        json!({ "query": args.query, "repo": args.repo, "limit": args.limit }),
                    )
                    .await
            }
            "swarm_memory_save" => {
                #[derive(Deserialize)]
                struct Args {
                    content: String,
                    kind: Option<String>,
                    task_id: Option<String>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(
                        methods::SWARM_MEMORY_SAVE,
                        json!({ "content": args.content, "kind": args.kind, "taskId": args.task_id }),
                    )
                    .await
            }
            "swarm_memory_search" => {
                #[derive(Deserialize)]
                struct Args {
                    query: String,
                    limit: Option<usize>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(
                        methods::SWARM_MEMORY_SEARCH,
                        json!({ "query": args.query, "limit": args.limit }),
                    )
                    .await
            }
            "swarm_memory_list" => {
                #[derive(Deserialize)]
                struct Args {
                    limit: Option<usize>,
                }
                let args: Args = parse(args)?;
                self.zeron
                    .call(methods::SWARM_MEMORY_LIST, json!({ "limit": args.limit }))
                    .await
            }
            "swarm_sandbox_verify" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Args {
                    language: Option<String>,
                    files: Vec<FileArg>,
                    command: Option<String>,
                    timeout_ms: Option<u64>,
                }
                #[derive(Deserialize)]
                struct FileArg {
                    path: String,
                    content: String,
                }
                let args: Args = parse(args)?;
                let files: Vec<Value> = args
                    .files
                    .into_iter()
                    .map(|file| json!({ "path": file.path, "content": file.content }))
                    .collect();
                self.zeron
                    .call(
                        methods::SWARM_SANDBOX_VERIFY,
                        json!({
                            "language": args.language,
                            "files": files,
                            "command": args.command,
                            "timeoutMs": args.timeout_ms
                        }),
                    )
                    .await
            }
            "swarm_computer_use" => {
                #[derive(Deserialize)]
                struct Args {
                    action: Value,
                }
                let args: Args = parse(args)?;
                // The `snapshot` shape is sugar: run it through the engine's
                // snapshot RPC (with optional URL) instead of the act RPC.
                if args.action.get("t").and_then(Value::as_str) == Some("snapshot") {
                    let url = args.action.get("url").and_then(Value::as_str);
                    return self
                        .zeron
                        .call(methods::SWARM_COMPUTER_SNAPSHOT, json!({ "url": url }))
                        .await
                        .map_err(|e| format!("{e:#}"));
                }
                self.zeron
                    .call(methods::SWARM_COMPUTER_ACT, json!({ "action": args.action }))
                    .await
            }
            "swarm_route_stats" => {
                self.zeron.call(methods::SWARM_ROUTE_STATS, json!({})).await
            }
            other => Err(anyhow::anyhow!("unknown swarm tool: {other}")),
        };
        result.map_err(|e| format!("{e:#}"))
    }
}
