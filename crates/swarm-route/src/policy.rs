//! Routing policy: given `(policy, role)`, pick an ordered fallback chain of
//! models. The first entry is the primary; the rest are fallbacks used in
//! order when a call fails or times out.

use zeron_swarm::AgentRole;

use crate::models::ModelRegistry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Quality,
    Balanced,
    Latency,
    Cost,
}

impl Policy {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_lowercase().as_str() {
            "quality" => Policy::Quality,
            "balanced" => Policy::Balanced,
            "latency" => Policy::Latency,
            "cost" => Policy::Cost,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Policy::Quality => "quality",
            Policy::Balanced => "balanced",
            Policy::Latency => "latency",
            Policy::Cost => "cost",
        }
    }
}

/// Primary model per `(policy, role)` — the "cheap fast model for grunt
/// work, premium model for planning" table. Fallbacks are policy-ranked
/// alternatives.
pub fn route_for(registry: &ModelRegistry, policy: Policy, role: AgentRole) -> Vec<String> {
    let preferred: &[&str] = match (policy, role) {
        // Planning and review want the strongest reasoning available.
        (Policy::Quality, AgentRole::Main)
        | (Policy::Quality, AgentRole::Reviewer)
        | (Policy::Quality, AgentRole::Coordinator) => &["claude-opus-4.6", "gpt-5.2-omni"],
        (Policy::Quality, AgentRole::Searcher)
        | (Policy::Quality, AgentRole::Coder)
        | (Policy::Quality, AgentRole::Tester) => &["gpt-5.2-omni", "claude-opus-4.6"],

        // Balanced: strong mid-tier for planning, fast mid-tier for workers.
        (Policy::Balanced, AgentRole::Main)
        | (Policy::Balanced, AgentRole::Coordinator) => &["claude-sonnet-4.6", "gpt-5.2-omni"],
        (Policy::Balanced, AgentRole::Reviewer) => &["claude-sonnet-4.6", "claude-opus-4.6"],
        (Policy::Balanced, AgentRole::Coder) | (Policy::Balanced, AgentRole::Tester) => {
            &["gpt-5.2-omni", "claude-sonnet-4.6"]
        }
        (Policy::Balanced, AgentRole::Searcher) => &["gemini-3-flash", "claude-sonnet-4.6"],

        // Latency: flash-class everything, big context for searchers.
        (Policy::Latency, _) => &["gemini-3-flash", "deepseek-v4", "claude-sonnet-4.6"],

        // Cost: deepseek workers, cheapest acceptable planner.
        (Policy::Cost, AgentRole::Main)
        | (Policy::Cost, AgentRole::Coordinator)
        | (Policy::Cost, AgentRole::Reviewer) => &["deepseek-v4", "claude-sonnet-4.6"],
        (Policy::Cost, _) => &["gemini-3-flash", "deepseek-v4"],
    };

    let mut chain: Vec<String> = preferred
        .iter()
        .filter_map(|id| registry.get(id).map(|info| info.id.clone()))
        .collect();
    if chain.is_empty() {
        // Registry without any of the preferred ids: rank everything.
        chain = rank(registry, policy).into_iter().map(|info| info.id.clone()).collect();
    } else {
        // Complete the chain with policy-ranked models not already present.
        for info in rank(registry, policy) {
            if !chain.contains(&info.id) {
                chain.push(info.id.clone());
            }
        }
    }
    chain.dedup();
    chain
}

fn rank(registry: &ModelRegistry, policy: Policy) -> Vec<&crate::models::ModelInfo> {
    let mut models: Vec<_> = registry.all().iter().collect();
    match policy {
        Policy::Quality => models.sort_by(|a, b| {
            b.quality.cmp(&a.quality).then_with(|| a.latency_tier.cmp(&b.latency_tier))
        }),
        Policy::Latency => models.sort_by(|a, b| {
            a.latency_tier.cmp(&b.latency_tier).then_with(|| b.quality.cmp(&a.quality))
        }),
        Policy::Cost => models.sort_by(|a, b| {
            a.output_usd_per_mtok
                .partial_cmp(&b.output_usd_per_mtok)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.quality.cmp(&a.quality))
        }),
        Policy::Balanced => models.sort_by(|a, b| {
            let score = |info: &&crate::models::ModelInfo| {
                info.quality as f64 / info.latency_tier as f64
                    / (info.output_usd_per_mtok + 1.0)
            };
            score(b)
                .partial_cmp(&score(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_swarm::AgentRole;

    #[test]
    fn every_policy_and_role_yields_a_nonempty_chain() {
        let registry = ModelRegistry::default_registry();
        for policy in [Policy::Quality, Policy::Balanced, Policy::Latency, Policy::Cost] {
            for role in [
                AgentRole::Main,
                AgentRole::Coordinator,
                AgentRole::Coder,
                AgentRole::Searcher,
                AgentRole::Reviewer,
                AgentRole::Tester,
            ] {
                let chain = route_for(&registry, policy, role);
                assert!(!chain.is_empty(), "{policy:?}/{role:?} gave an empty chain");
                assert!(chain.len() >= 2, "{policy:?}/{role:?} has no fallback: {chain:?}");
            }
        }
    }

    #[test]
    fn quality_plans_with_opus_and_cost_workers_run_cheap() {
        let registry = ModelRegistry::default_registry();
        assert_eq!(
            route_for(&registry, Policy::Quality, AgentRole::Main)[0],
            "claude-opus-4.6"
        );
        assert_eq!(
            route_for(&registry, Policy::Cost, AgentRole::Searcher)[0],
            "gemini-3-flash"
        );
        assert_eq!(
            route_for(&registry, Policy::Latency, AgentRole::Tester)[0],
            "gemini-3-flash"
        );
    }

    #[test]
    fn chains_fall_back_to_ranking_with_custom_registries() {
        let registry = ModelRegistry::new(vec![crate::models::ModelInfo {
            id: "custom-1".into(),
            provider: "test".into(),
            context_tokens: 8_000,
            input_usd_per_mtok: 1.0,
            output_usd_per_mtok: 1.0,
            latency_tier: 1,
            quality: 60,
        }]);
        let chain = route_for(&registry, Policy::Quality, AgentRole::Main);
        assert_eq!(chain, vec!["custom-1".to_string()]);
    }

    #[test]
    fn policy_parses_case_insensitively() {
        assert_eq!(Policy::parse("Balanced"), Some(Policy::Balanced));
        assert_eq!(Policy::parse("cost"), Some(Policy::Cost));
        assert!(Policy::parse("cheap").is_none());
    }
}
