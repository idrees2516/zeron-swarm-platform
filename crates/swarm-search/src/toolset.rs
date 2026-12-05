//! The `Toolset` implementation the swarm engine uses for searcher agents.

use anyhow::Result;
use async_trait::async_trait;
use zeron_swarm::{CodeHit, Toolset, WebHit};

use crate::code::CodeSearchService;
use crate::web::WebSearchers;

pub struct SearchToolset {
    web: WebSearchers,
    code: CodeSearchService,
}

impl SearchToolset {
    pub fn from_env() -> Self {
        Self { web: WebSearchers::from_env(), code: CodeSearchService::from_env() }
    }
}

impl Default for SearchToolset {
    fn default() -> Self {
        Self::from_env()
    }
}

#[async_trait]
impl Toolset for SearchToolset {
    async fn web_search(&self, query: &str, limit: usize) -> Result<Vec<WebHit>> {
        Ok(self.web.search(query, limit).await)
    }

    async fn code_search(&self, query: &str, repo: Option<&str>, limit: usize) -> Result<Vec<CodeHit>> {
        self.code.search(query, repo, limit).await
    }
}
