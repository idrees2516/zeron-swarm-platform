//! OmniRoute model registry: the catalog every routing policy picks from.
//!
//! Prices are list prices in USD per million tokens; latency tiers are
//! relative (1 = fastest). The registry is data, so a deployment can extend
//! or override it (see `ModelRegistry::with_model`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    pub context_tokens: u32,
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    /// Relative latency tier, 1 (fastest) to 5.
    pub latency_tier: u8,
    /// Relative quality score, 0-100.
    pub quality: u8,
}

impl ModelInfo {
    pub fn cost_per_call(&self, input_tokens: u64, output_tokens: u64) -> f64 {
        (input_tokens as f64 * self.input_usd_per_mtok
            + output_tokens as f64 * self.output_usd_per_mtok)
            / 1_000_000.0
    }
}

fn model(
    id: &str,
    provider: &str,
    context_tokens: u32,
    input_usd_per_mtok: f64,
    output_usd_per_mtok: f64,
    latency_tier: u8,
    quality: u8,
) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        provider: provider.into(),
        context_tokens,
        input_usd_per_mtok,
        output_usd_per_mtok,
        latency_tier,
        quality,
    }
}

/// Default catalog. List prices are estimates for planning/fallback routing
/// when the gateway does not report its own; a live gateway's usage records
/// are authoritative for billing.
pub fn default_models() -> Vec<ModelInfo> {
    vec![
        model("claude-opus-4.6", "anthropic", 400_000, 15.0, 75.0, 3, 98),
        model("claude-sonnet-4.6", "anthropic", 400_000, 3.0, 15.0, 2, 92),
        model("gpt-5.2-omni", "openai", 400_000, 10.0, 40.0, 2, 95),
        model("deepseek-v4", "deepseek", 160_000, 0.5, 2.0, 3, 84),
        model("gemini-3-flash", "google", 1_000_000, 0.15, 0.6, 1, 78),
    ]
}

#[derive(Debug, Clone, Default)]
pub struct ModelRegistry {
    models: Vec<ModelInfo>,
}

impl ModelRegistry {
    pub fn new(models: Vec<ModelInfo>) -> Self {
        Self { models }
    }

    pub fn default_registry() -> Self {
        Self::new(default_models())
    }

    pub fn with_model(mut self, info: ModelInfo) -> Self {
        self.models.retain(|existing| existing.id != info.id);
        self.models.push(info);
        self
    }

    pub fn get(&self, id: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|info| info.id == id)
    }

    pub fn all(&self) -> &[ModelInfo] {
        &self.models
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_fallbacks_for_every_policy() {
        let registry = ModelRegistry::default_registry();
        assert!(registry.all().len() >= 5);
        assert!(registry.get("claude-opus-4.6").is_some());
        assert!(registry.get("gemini-3-flash").is_some());
    }

    #[test]
    fn cost_math_is_per_million_tokens() {
        let info = model("x", "p", 1_000, 1.0, 2.0, 1, 50);
        // 1M input at $1/M + 500k output at $2/M = $2
        let cost = info.cost_per_call(1_000_000, 500_000);
        assert!((cost - 2.0).abs() < 1e-9, "got {cost}");
    }
}
