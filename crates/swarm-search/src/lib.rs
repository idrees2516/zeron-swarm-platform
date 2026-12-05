//! zeron-swarm-search — live web search, ripgrep over online codebases, and
//! repo RAG for the Zeron swarm.
//!
//! - `web`: Brave → Tavily → DuckDuckGo Lite provider chain.
//! - `code`: Sourcegraph stream API (anonymous) → GitHub code search API
//!   (token) → shallow clone + ripgrep-as-a-library (exact, gitignore-aware).
//! - `rag`: line-window chunking of repos into the swarm's semantic memory.
//! - `toolset`: the `zeron_swarm::Toolset` impl wiring it all into searcher
//!   agents.

pub mod code;
pub mod rag;
pub mod toolset;
pub mod web;

pub use code::{CodeSearchService, search_dir, search_github_repo};
pub use rag::index_repo;
pub use toolset::SearchToolset;
pub use web::WebSearchers;
