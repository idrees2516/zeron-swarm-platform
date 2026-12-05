//! zeron-swarm — the swarm agent orchestration core for Zeron.
//!
//! Three-layer cowork with durable checkpoints:
//!
//! - **Layer 1 — main planner**: drafts the plan from the prompt.
//! - **Layer 2 — coordinator**: dispatches one worker per plan step and
//!   gates each step on the sandbox verifier.
//! - **Layer 3 — workers**: searcher (live web + code search), coder
//!   (artifacts), tester (test suite + sandbox verification), reviewer
//!   (quality gate).
//!
//! Every agent is a *durable script*: `(cursor, Vec<Action>)` persisted in
//! SQLite, so pause/resume/crash-recovery is resuming the loop at the cursor,
//! and the same state can be mirrored onto Rivet durable objects (see
//! [`rivet`]) or replayed from the event journal by any UI.
//!
//! The other swarm crates plug in here: `zeron-swarm-route` provides the
//! OmniRoute-backed `Completer`/`Embedder`, `zeron-swarm-sandbox` provides
//! sandbox `Verifier` backends (process jail, nvx micro-VM, unkernel,
//! Docker), and `zeron-swarm-search` provides the live `Toolset`.

pub mod engine;
pub mod llm;
pub mod memory;
pub mod narrative;
pub mod rivet;
pub mod store;
pub mod types;

pub use engine::{RunControl, Swarm, SwarmConfig};
pub use llm::{Completer, Embedder, MockCompleter, NoopToolset, NullVerifier, Toolset, VerifyReport, VerifyRequest, Verifier};
pub use memory::{MemoryRow, keywords_of};
pub use rivet::{RivetConfig, RivetMirror};
pub use store::SwarmStore;
pub use types::*;
