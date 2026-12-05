//! Semantic memory: keyword scoring plus optional cosine similarity over
//! stored embeddings — the local, dependency-free version of the repo/RAG
//! recall layer. Agents save research findings and repo chunks here; the UI
//! and MCP tools search it.

use crate::types::MemoryEntry;

/// Extract a canonical keyword string (space-separated tokens).
pub fn keywords_of(content: &str) -> String {
    let mut tokens: Vec<String> = content
        .to_lowercase()
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|token| token.len() > 2)
        .map(str::to_string)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens.truncate(64);
    tokens.join(" ")
}

fn token_set(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = text
        .to_lowercase()
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|token| token.len() > 2)
        .map(str::to_string)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

pub struct MemoryRow {
    pub entry: MemoryEntry,
    pub embedding: Option<Vec<f32>>,
}

fn keyword_score(entry_tokens: &[String], query_tokens: &[String]) -> f32 {
    if entry_tokens.is_empty() || query_tokens.is_empty() {
        return 0.0;
    }
    let hits = query_tokens
        .iter()
        .filter(|token| entry_tokens.iter().any(|candidate| candidate == *token || candidate.starts_with(token.as_str())))
        .count();
    hits as f32 / query_tokens.len() as f32
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let (dot, na, nb) = a
        .iter()
        .zip(b.iter())
        .fold((0.0f32, 0.0f32, 0.0f32), |(dot, na, nb), (x, y)| {
            (dot + x * y, na + x * x, nb + y * y)
        });
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// Blend keyword overlap with embedding cosine (when both exist) and return
/// the top `limit` entries, highest score first.
pub fn search(
    rows: Vec<MemoryRow>,
    query: &str,
    query_embedding: Option<&[f32]>,
    limit: usize,
) -> Vec<MemoryEntry> {
    let query_tokens = token_set(query);
    let mut scored: Vec<(f32, MemoryEntry)> = rows
        .into_iter()
        .map(|row| {
            let entry_tokens = token_set(&row.entry.keywords);
            let keyword = keyword_score(&entry_tokens, &query_tokens);
            let vector = row
                .embedding
                .as_deref()
                .zip(query_embedding)
                .map(|(entry, query)| cosine(entry, query))
                .unwrap_or(0.0);
            let score = match (keyword > 0.0, vector > 0.0) {
                (true, true) => 0.4 * keyword + 0.6 * vector,
                (true, false) => keyword,
                (false, true) => vector,
                (false, false) => 0.0,
            };
            let mut entry = row.entry;
            entry.score = (score * 1000.0).round() / 1000.0;
            (score, entry)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.1.id.cmp(&b.1.id)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, content: &str, embedding: Option<Vec<f32>>) -> MemoryRow {
        MemoryRow {
            entry: MemoryEntry {
                id: id.into(),
                task_id: None,
                scope: "global".into(),
                kind: "note".into(),
                content: content.into(),
                keywords: keywords_of(content),
                created_at: String::new(),
                score: 0.0,
            },
            embedding,
        }
    }

    #[test]
    fn keywords_drop_noise_and_dedupe() {
        let keywords = keywords_of("The the THE router routes a Router, and an option!");
        assert_eq!(keywords, "and option router routes the");
    }

    #[test]
    fn keyword_search_ranks_relevant_first() {
        let rows = vec![
            entry("a", "recipe for banana bread with walnuts", None),
            entry("b", "rust router with fallback chains", None),
            entry("c", "gardening tips for spring", None),
        ];
        let hits = search(rows, "router fallback", None, 2);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "b");
        assert!(hits[0].score > 0.99);
    }

    #[test]
    fn embedding_cosine_blends_with_keywords() {
        // Entry "b" has an embedding aligned with the query embedding.
        let rows = vec![
            entry("a", "rust router with fallback chains", None),
            entry(
                "b",
                "routing policy picks models by quality",
                Some(vec![1.0, 0.0, 0.0]),
            ),
        ];
        let hits = search(rows, "routing policy", Some(&[1.0, 0.0, 0.0]), 2);
        assert_eq!(hits.first().map(|hit| hit.id.as_str()), Some("b"));
    }

    #[test]
    fn cosine_handles_mismatched_lengths_and_zeros() {
        assert_eq!(cosine(&[], &[1.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
    }
}
