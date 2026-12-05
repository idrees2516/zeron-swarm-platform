//! Repo RAG: chunk a repository into the swarm's semantic memory so agents
//! can ask "where in this repo does X happen" without cloning it everywhere.
//!
//! Chunking is line-window based (60-line windows, 10-line overlap) with a
//! path+range header per chunk — language-agnostic and predictable. Chunks
//! land in the memory store with scope `repo:{owner}/{name}`, so the engine's
//! blended keyword+embedding search covers them.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use zeron_swarm::SwarmStore;

const CHUNK_LINES: usize = 60;
const CHUNK_OVERLAP: usize = 10;
const MAX_FILE_BYTES: u64 = 256 * 1024;

const TEXT_EXTENSIONS: &[&str] = &[
    "rs", "py", "ts", "tsx", "js", "jsx", "go", "java", "kt", "c", "h", "cpp", "hpp", "rb",
    "php", "sh", "bash", "zsh", "sql", "toml", "yaml", "yml", "json", "md", "txt", "html",
    "css", "swift", "m", "lua", "nix",
];

fn is_indexable(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| TEXT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Index a local checkout into memory. Returns the number of chunks stored.
/// Idempotent per call (new chunks are appended; scope stays stable).
pub fn index_repo(store: &Arc<SwarmStore>, root: &Path, repo_id: &str) -> Result<usize> {
    let scope = format!("repo:{repo_id}");
    let mut stored = 0usize;
    for entry in ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || !is_indexable(entry.path()) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else { continue };
        if metadata.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let relative = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .display()
            .to_string();
        for (start, chunk) in line_windows(&content, CHUNK_LINES, CHUNK_OVERLAP) {
            let header = format!("{relative}:{start}-{}", start + CHUNK_LINES - 1);
            let body = format!("{header}\n{chunk}");
            store.save_memory(
                &zeron_swarm::new_id(),
                None,
                &scope,
                "code",
                &body,
                None,
            )?;
            stored += 1;
        }
    }
    Ok(stored)
}

pub fn line_windows(content: &str, window: usize, overlap: usize) -> Vec<(usize, String)> {
    if window == 0 {
        return Vec::new();
    }
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let step = window.saturating_sub(overlap).max(1);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < lines.len() {
        let end = (start + window).min(lines.len());
        chunks.push((start + 1, lines[start..end].join("\n")));
        if end == lines.len() {
            break;
        }
        start += step;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cover_all_lines_with_overlap() {
        let content: String = (1..=250).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let chunks = line_windows(&content, 60, 10);
        assert!(!chunks.is_empty());
        // Every line appears, verbatim, in at least one chunk.
        for n in 1..=250 {
            assert!(
                chunks
                    .iter()
                    .any(|(_, body)| body.lines().any(|line| line == format!("line {n}"))),
                "line {n} is missing from all chunks"
            );
        }
        // The first chunk is a full window; successors overlap.
        assert_eq!(chunks[0].1.lines().count(), 60);
        assert!(chunks.len() > 1);
    }

    #[test]
    fn indexing_a_repo_stores_code_chunks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("solver.rs"), "fn answer() -> u32 {\n    42\n}\n").unwrap();
        std::fs::write(dir.path().join("logo.png"), b"\x89PNG not text").unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(
            dir.path().join("nested/deep.md"),
            "# Deep\n\nSome long markdown file with words about routing policies.\n".repeat(25),
        )
        .unwrap();

        let store_dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SwarmStore::open(store_dir.path()).unwrap());
        let stored = index_repo(&store, dir.path(), "owner/repo").unwrap();
        // 75 lines of markdown -> 2 chunks (60-line window, 10 overlap) + 1 for the .rs.
        assert_eq!(stored, 3, "rs + two md chunks + skip binary");
        let rows = store.list_memory_rows(100).unwrap();
        assert!(rows.iter().all(|row| row.entry.scope == "repo:owner/repo"));
        assert!(rows.iter().all(|row| row.entry.kind == "code"));
        assert!(rows.iter().any(|row| row.entry.content.starts_with("solver.rs:1-")));
    }
}
