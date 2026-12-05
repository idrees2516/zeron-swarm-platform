//! Web search providers, best-effort chained: Brave API (key) → Tavily API
//! (key) → DuckDuckGo Lite (no key, HTML scraping). The composite degrades
//! gracefully offline: failures log and fall through.

use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use zeron_swarm::WebHit;

pub struct WebSearchers {
    brave_key: Option<String>,
    tavily_key: Option<String>,
    ddg: DuckDuckGoLite,
}

impl WebSearchers {
    pub fn from_env() -> Self {
        Self {
            brave_key: keyed("BRAVE_API_KEY"),
            tavily_key: keyed("TAVILY_API_KEY"),
            ddg: DuckDuckGoLite::new(),
        }
    }

    pub async fn search(&self, query: &str, limit: usize) -> Vec<WebHit> {
        if let Some(key) = &self.brave_key {
            match brave_search(key, query, limit).await {
                Ok(hits) if !hits.is_empty() => return hits,
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "brave search failed; falling back"),
            }
        }
        if let Some(key) = &self.tavily_key {
            match tavily_search(key, query, limit).await {
                Ok(hits) if !hits.is_empty() => return hits,
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "tavily search failed; falling back"),
            }
        }
        self.ddg
            .search(query, limit)
            .await
            .unwrap_or_default()
    }
}

fn keyed(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|value| !value.trim().is_empty())
}

/// DuckDuckGo's lite HTML endpoint: no key, stable table layout.
pub struct DuckDuckGoLite {
    http: reqwest::Client,
}

impl DuckDuckGoLite {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .user_agent(concat!(
                    "zeron-swarm/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/zeronsh/zeron)"
                ))
                .build()
                .expect("reqwest client"),
        }
    }

    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<WebHit>> {
        let url = format!(
            "https://lite.duckduckgo.com/lite/?q={}",
            urlencode(query)
        );
        let html = self
            .http
            .get(url)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(parse_ddg_lite(&html, limit))
    }
}

impl Default for DuckDuckGoLite {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_ddg_lite(html: &str, limit: usize) -> Vec<WebHit> {
    // Match result links regardless of attribute order (DDG lite puts href
    // before class), then pull the href out of the matched tag.
    let link = Regex::new(
        r#"(?s)<a\b[^>]*class=["']result-link["'][^>]*>(.*?)</a>"#,
    )
    .expect("ddg link regex");
    let href = Regex::new(r#"href=["']([^"']+)["']"#).expect("ddg href regex");
    let snippet = Regex::new(
        r#"(?s)<td[^>]*class=["']result-snippet["'][^>]*>(.*?)</td>"#,
    )
    .expect("ddg snippet regex");
    let mut hits = Vec::new();
    for caps in link.captures_iter(html) {
        if hits.len() >= limit {
            break;
        }
        let whole = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
        let url = href
            .captures(whole)
            .and_then(|found| found.get(1))
            .map(|m| m.as_str())
            .unwrap_or_default()
            .to_string();
        let title = html_unescape(caps.get(1).map(|m| m.as_str()).unwrap_or_default());
        if url.is_empty() || url.starts_with("javascript:") {
            continue;
        }
        hits.push(WebHit {
            title: title.trim().to_string(),
            url,
            snippet: String::new(),
        });
    }
    let snippets: Vec<String> = snippet
        .captures_iter(html)
        .map(|caps| html_unescape(caps.get(1).map(|m| m.as_str()).unwrap_or_default()).trim().to_string())
        .collect();
    for (hit, snippet) in hits.iter_mut().zip(snippets) {
        hit.snippet = snippet;
    }
    hits
}

async fn brave_search(key: &str, query: &str, limit: usize) -> Result<Vec<WebHit>> {
    let url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
        urlencode(query),
        limit.min(20)
    );
    let value: Value = reqwest::Client::new()
        .get(url)
        .header("x-subscription-token", key)
        .header("accept", "application/json")
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let hits = value
        .get("web")
        .and_then(|web| web.get("results"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(limit)
                .map(|item| WebHit {
                    title: str_at(item, &["title"]),
                    url: str_at(item, &["url"]),
                    snippet: str_at(item, &["description"]),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(hits)
}

async fn tavily_search(key: &str, query: &str, limit: usize) -> Result<Vec<WebHit>> {
    let value: Value = reqwest::Client::new()
        .post("https://api.tavily.com/search")
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(20))
        .json(&serde_json::json!({ "query": query, "max_results": limit.min(20) }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let hits = value
        .get("results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(limit)
                .map(|item| WebHit {
                    title: str_at(item, &["title"]),
                    url: str_at(item, &["url"]),
                    snippet: str_at(item, &["content"]),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(hits)
}

fn str_at(value: &Value, path: &[&str]) -> String {
    path.iter()
        .try_fold(value, |current, key| current.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn html_unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("<b>", "")
        .replace("</b>", "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddg_lite_results_with_snippets() {
        let html = r#"
        <html><body><table>
        <tr><td><a rel="nofollow" href="https://example.com/rust" class='result-link'>Rust &amp; systems</a></td></tr>
        <tr><td class='result-snippet'>A &lt;language&gt; for <b>reliability</b></td></tr>
        <tr><td><a rel="nofollow" href="https://other.dev/actors" class="result-link">Actors</a></td></tr>
        <tr><td class="result-snippet">Actor model explained</td></tr>
        <tr><td><a rel="nofollow" href="javascript:void(0)" class="result-link">skip</a></td></tr>
        </table></body></html>"#;
        let hits = parse_ddg_lite(html, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust & systems");
        assert_eq!(hits[0].url, "https://example.com/rust");
        assert_eq!(hits[0].snippet, "A <language> for reliability");
        assert_eq!(hits[1].snippet, "Actor model explained");
        // Limit is respected.
        assert_eq!(parse_ddg_lite(html, 1).len(), 1);
    }

    #[test]
    fn url_encoding_matches_forms_encoding() {
        assert_eq!(urlencode("rust actors"), "rust+actors");
        assert_eq!(urlencode("a&b=c"), "a%26b%3Dc");
    }

    #[tokio::test]
    async fn offline_search_returns_empty_not_error() {
        let searchers = WebSearchers::from_env();
        // No keys in test env; the DDG fallback may fail offline — the
        // composite must swallow that into an empty list.
        let hits = searchers.search("definitely not a real query", 3).await;
        assert!(hits.len() <= 3);
    }
}
