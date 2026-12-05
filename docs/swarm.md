# Zeron Swarm — agent orchestration on the engine

The swarm subsystem turns Zeron's engine into an orchestrator for **agent
swarms**: give it a prompt and a **main agent** plans it, a **coordinator**
dispatches one **worker** per plan step, and every step gates on a **sandbox
verifier** that actually runs the generated code. Everything streams live to
the desktop app (Settings → Swarm), is durable across restarts, and can be
mirrored onto Rivet durable objects for distributed fleets.

```
SwarmCreateTask "Build a slug helper"
  │
  ├─ layer 1  main        plans (recon → implement → tests → verify → review → integrate)
  ├─ layer 2  coordinator spawns workers, gates each step on the sandbox
  └─ layer 3  workers     searcher (web + code search) · coder (artifacts)
                         tester (suite + sandbox run) · reviewer
  │
  ├─ sandbox verifier     nvx ▸ unkernel ▸ docker ▸ process (auto-detected)
  ├─ OmniRoute            one endpoint, per-(policy, role) model routing + fallbacks
  ├─ Rivet mirror         every task/agent = a durable object (optional)
  └─ semantic memory      research + repo chunks, keyword + embedding recall
```

## The execution model: agents as durable scripts

Every agent owns a **script** — a `Vec<Action>` — plus a **cursor**. The
engine interprets one action at a time, persists the cursor after each, and
emits every side effect to a durable event journal (`swarm.sqlite3`):

- **Pause/resume**: the pause flag parks the loop; resume continues at the
  cursor. Nothing is recomputed.
- **Crash recovery**: same thing — restart the engine, resume the task.
- **Rivet mirroring**: the same `(cursor, actions)` state is what a
  `swarm-agent` durable object holds, so a mirrored run survives a dead
  local process.
- **Agent density**: agents are state (SQLite rows), not processes — the
  same trick behind "10,000 agents on a $2 Pi"-style setups. Idle agents
  cost one row; only the running loop exists as a task.

Actions are idempotent from the store's point of view (upserts, LWW
statuses), so replay after a crash mid-action is safe.

## Crate map

| Crate | What lives there |
| --- | --- |
| `crates/swarm` | Core: types, store (`swarm.sqlite3`), narrative planner, the run engine, semantic memory, the Rivet mirror client |
| `crates/swarm-route` | OmniRoute client: model registry, policy × role routing table, fallback chains, usage accounting, embeddings |
| `crates/swarm-search` | Web search (Brave → Tavily → DDG Lite), online code search (Sourcegraph stream → GitHub API → shallow clone + ripgrep), repo RAG chunking |
| `crates/swarm-sandbox` | The `Verifier`: nvx / unkernel / docker / process backends with timeouts and captured logs |
| `crates/swarm-computer` | Computer use: chromiumoxide browser backend, structural snapshots with refs, act-on-ref, screenshots |
| `crates/engine/src/swarm` | Composition + the `Swarm*` RPC surface |
| `crates/mcp/src/tools/swarm.rs` | The same surface as MCP tools, so any agent can spawn swarms |
| `apps/zgx/src/swarm.rs` + `ui/screens/settings/swarm.luau` | The desktop dashboard |

## Sandboxes: run and verify AI-generated code

`zeron-swarm-sandbox` picks the strongest isolation available and falls back
until something runs (`SWARM_SANDBOX` forces one):

1. **nvx** (`github.com/microsoft/nvx`, MIT) — ultra-light micro-VM on
   OpenVMM/KVM: a versioned Linux guest, workload uid 65534, no capabilities,
   EROFS root + ext4 scratch. The strongest server-side isolation per agent.
2. **unkernel** (`github.com/pithings/unkernel`) — Linux compiled to
   WebAssembly with a real MMU: kernel-grade isolation with no hypervisor, so
   it also runs where nested VMs cannot (and, via its npm SDK, in the
   browser). `NJannasch/unkernel-rs` wraps it for pure-Rust hosts.
3. **docker** — plain container isolation when a daemon is present.
4. **process** — the default floor: spawned process, hard timeout, captured
   stdout/stderr. Fine for trusted local runs.

The narrative always produces real, runnable artifacts (a dependency-free
module + a test suite), so `passed` means "the suite executed and exited 0",
never a fixture. Timeout and log ceilings are enforced regardless of
backend.

## Computer use: structure first, pixels second

`zeron-swarm-computer` follows the structural computer-use approach (the
one `vercel-labs/agent-browser`, `agent-desktop`, and `trycua/cua` use):

1. `snapshot()` labels every interactive element with a ref (`e1`, `e2`, …)
   and returns a compact text tree.
2. `act()` targets refs deterministically — click, type, scroll, goto.
3. `screenshot()` captures PNG evidence when a vision model is needed
   (canvas, WebGL).

Backend: headless Chrome/Chromium over CDP via `chromiumoxide`
(`CHROME_PATH` or `CHROME_CDP_URL` to attach to a running browser). For
desktop-native apps, wrap `agent-desktop mcp` or `cua` as an MCP sidecar and
expose it next to Zeron's MCP server — the same pattern the engine already
uses for external MCP servers.

## Ripgrep over online codebases

`SwarmSearchCode` tiers, cheapest first:

1. **Sourcegraph stream API** — anonymous, regex-capable, no key
   (`sourcegraph.com/.api/search/stream`).
2. **GitHub code search API** — repo-scoped, needs `GITHUB_TOKEN`
   (10 req/min; ≤1,000 results; forks excluded).
3. **Shallow clone + ripgrep-as-a-library** — `git clone --depth 1
   --filter=blob:none` into a temp dir, then the actual ripgrep crates
   (`grep-searcher`, `grep-regex`, `ignore`) with gitignore semantics.
   Exact, multi-file, no API limits.

A local absolute path skips straight to tier 3. Repo RAG chunks checkouts
(60-line windows, 10-line overlap) into semantic memory under
`repo:{owner}/{name}`, so "where does X happen in this repo" is answerable
without re-cloning.

## OmniRoute: one endpoint, routed by policy

`zeron-swarm-route` routes every model call by `(policy, role)`:

| Policy | Planner/coordinator | Workers |
| --- | --- | --- |
| quality | claude-opus-4.6 | gpt-5.2-omni |
| balanced | claude-sonnet-4.6 | gpt-5.2-omni / flash for search |
| latency | gemini-3-flash everywhere |
| cost | deepseek-v4 / flash |

Failures walk a fallback chain; every call records model, role, tokens,
latency, and estimated cost into the swarm store (`SwarmRouteStats`
aggregates it). Without `OMNIROUTE_URL`/`OMNIROUTE_API_KEY` the engine runs
the deterministic offline completer instead — narrative mode never needs a
key.

## Rivet durable objects

With `RIVET_ENDPOINT` set (plus optional `RIVET_NAMESPACE`, `RIVET_TOKEN`),
the swarm mirrors onto Rivet (rivet.dev, Apache-2.0) actors: one
`swarm-task` actor per task, one `swarm-agent` actor keyed `[taskId,
agentId]`, all through the raw gateway API:

```
POST {endpoint}/gateway/{actor}/action/{action}
     ?rvt-namespace=default&rvt-method=getOrCreate&rvt-key=task-123
{ "args": [...] }
```

Mirroring is best-effort by design — the swarm is correct without Rivet;
Rivet adds cross-machine durability and the 10k-agents-style density.

A matching actor app (Rust, `rivetkit`) implements the mirrored actions:

```rust
use rivetkit::{Actor, Ctx, Handler, Registry, actor::raw, event, action, Result};

pub struct SwarmAgent;

#[derive(serde::Deserialize)]
pub struct Checkpoint { pub cursor: usize, pub actions: serde_json::Value }

#[rivetkit::action]
impl SwarmAgent {
    #[action(name = "spawn")]
    async fn spawn(self: std::sync::Arc<Self>, ctx: Ctx<Self>, name: String, role: String) -> Result<String> {
        ctx.sql().exec(
            "CREATE TABLE IF NOT EXISTS agent (name TEXT PRIMARY KEY, role TEXT, cursor INTEGER)",
            [],
        ).await?;
        ctx.sql().exec("INSERT OR REPLACE INTO agent (name, role, cursor) VALUES (?1, ?2, 0)",
            [name.clone(), role.clone()]).await?;
        Ok(name)
    }

    #[action(name = "checkpoint")]
    async fn checkpoint(self: std::sync::Arc<Self>, ctx: Ctx<Self>, cursor: u64) -> Result<()> {
        ctx.sql().exec("UPDATE agent SET cursor = ?1", [cursor]).await?;
        Ok(())
    }
}

rivetkit::actor!(SwarmAgent, ["swarm-agent"]);
```

Deploy it with the Rivet engine (`RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 cargo
run`), then point this repo at the control plane with `RIVET_ENDPOINT`.
(See rivet.dev/actors/docs — the gateway contract above is what
`zeron-swarm`'s `RivetMirror` speaks.)

## Environment

| Variable | Effect |
| --- | --- |
| `OMNIROUTE_URL` | OmniRoute gateway base (default `https://omniroute.zerion.sh`) |
| `OMNIROUTE_API_KEY` / `OMNIROUTE_TOKEN` | Gateway auth; unset = offline narrative completer |
| `OMNIROUTE_POLICY` | Default routing policy (quality/balanced/latency/cost) |
| `RIVET_ENDPOINT` / `RIVET_NAMESPACE` / `RIVET_TOKEN` | Mirror swarm state onto Rivet durable objects |
| `GITHUB_TOKEN` (or `ZERON_GITHUB_TOKEN`) | GitHub code search API + higher clone limits |
| `BRAVE_API_KEY`, `TAVILY_API_KEY` | Preferred web search providers (DDG Lite needs none) |
| `SWARM_SANDBOX` | Force nvx / unkernel / docker / process |
| `CHROME_PATH`, `CHROME_CDP_URL` | Computer-use browser binary or attach target |

## Surfaces

- **RPC** (`crates/rpc`, engine dispatch in `crates/engine/src/swarm`):
  `SwarmCreateTask`, `SwarmCancelTask`, `SwarmPauseTask`, `SwarmResumeTask`,
  `SwarmListTasks`, `SwarmGetTask`, `WatchSwarmTasks`, `WatchSwarmTask`,
  `SwarmSearchWeb`, `SwarmSearchCode`, `SwarmMemorySave/Search/List`,
  `SwarmSandboxVerify`, `SwarmComputerLaunch/Snapshot/Act`,
  `SwarmRouteStats`, `SwarmStats`. All local-only; agents may call the read
  and tool methods, never pause/cancel/resume.
- **MCP** (`crates/mcp/src/tools/swarm.rs`): the same surface as
  `swarm_*` tools for every agent in every chat.
- **UI** (Settings → Swarm): create tasks, watch steps/agents/artifacts
  stream in live, pause/resume/cancel, sandbox + Rivet + OmniRoute status.

## Storage

`swarm.sqlite3` sits beside `docs.sqlite3` in the profile store root —
STRICT tables, WAL, append-only migrations. Tables: `swarm_tasks`,
`swarm_steps`, `swarm_agents` (checkpoint scripts), `swarm_artifacts`
(verification results), `swarm_events` (the journal), `swarm_memory`
(keywords + optional embeddings), `swarm_route_usage`.
