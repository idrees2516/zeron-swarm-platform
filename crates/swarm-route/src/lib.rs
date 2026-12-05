//! zeron-swarm-route — OmniRoute client for the Zeron swarm.
//!
//! OmniRoute is a single OpenAI-compatible endpoint that routes requests
//! across providers by `(policy, role)`: quality / balanced / latency /
//! cost, with a fallback chain per route and usage accounting per call. This
//! crate implements the client side: the model registry, the routing table,
//! the fallback and retry loop, embedding calls, and a `UsageSink` the engine
//! wires to its stats store.

pub mod client;
pub mod models;
pub mod policy;

pub use client::{ChatReply, NoopSink, OmniRouteClient, UsageSink};
pub use models::{ModelInfo, ModelRegistry, default_models};
pub use policy::{Policy, route_for};
