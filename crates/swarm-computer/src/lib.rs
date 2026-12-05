//! Computer use for the Zeron swarm: an agent drives a real browser through
//! **structural snapshots with refs** rather than pixel guessing — the
//! approach validated by the pure-Rust computer-use repos
//! (`vercel-labs/agent-browser`, `agent-desktop`, `trycua/cua`).
//!
//! `snapshot()` injects one line of JS that labels every interactive
//! element with a stable `data-zswarm-ref` (e1, e2, ...) and returns a
//! compact text tree. `act()` targets those refs deterministically (click,
//! type, scroll, goto), and `screenshot()` captures PNG evidence for VLM
//! grounding when structure is not enough (canvas/WebGL).
//!
//! Backends: Chrome/Chromium via CDP (`chromiumoxide`). Set `CHROME_CDP_URL`
//! to attach to an existing browser, or `CHROME_PATH` to point at a binary;
//! headless Chrome-for-Testing is auto-detected on PATH. For desktop-native
//! apps, wrap `agent-desktop mcp` / `cua` as MCP sidecars (see docs/swarm.md).

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chromiumoxide::Browser;
use chromiumoxide::BrowserConfig;
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::handler::viewport::Viewport;
use chromiumoxide::page::ScreenshotParams;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// One interactive element from a page snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RefElement {
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub placeholder: String,
}

/// A page snapshot: the URL, title, and every labeled element.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub refs: Vec<RefElement>,
}

/// What an agent asks the computer to do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ComputerAction {
    Goto {
        url: String,
    },
    Click {
        #[serde(rename = "ref")]
        reference: String,
    },
    Type {
        #[serde(rename = "ref")]
        reference: String,
        text: String,
    },
    Scroll {
        dy: i32,
    },
    Screenshot,
    CurrentUrl,
}

const SNAPSHOT_JS: &str = r#"
(() => {
  const seen = new Set();
  const out = [];
  const interactive = document.querySelectorAll(
    'a[href], button, input, textarea, select, summary, [role="button"], [role="link"], [role="tab"], [role="checkbox"], [contenteditable="true"]'
  );
  for (const el of interactive) {
    const rect = el.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) continue;
    if (!el.isConnected || seen.has(el)) continue;
    seen.add(el);
    const ref = 'e' + (out.length + 1);
    el.setAttribute('data-zswarm-ref', ref);
    out.push({
      ref,
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || '',
      text: (el.innerText || el.getAttribute('aria-label') || '').trim().slice(0, 80),
      href: el.getAttribute('href') || '',
      name: el.getAttribute('name') || '',
      placeholder: el.getAttribute('placeholder') || '',
    });
  }
  return JSON.stringify({ url: location.href, title: document.title, refs: out });
})()
"#;

/// Find a Chrome-ish browser to launch, if any.
pub fn find_browser() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("CHROME_PATH").filter(|value| !value.is_empty()) {
        let path = std::path::PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    for binary in ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable", "chrome"] {
        if let Some(path) = which(binary) {
            return Some(path);
        }
    }
    None
}

fn which(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

/// The browser-driven computer.
pub struct BrowserComputer {
    browser: Browser,
    page: Mutex<chromiumoxide::Page>,
}

impl BrowserComputer {
    /// Launch a headless browser (auto-detected binary).
    pub async fn launch() -> Result<Self> {
        let Some(executable) = find_browser() else {
            bail!("no chrome/chromium binary found; set CHROME_PATH or install Chrome for Testing");
        };
        let config = BrowserConfig::builder()
            .chrome_executable(executable)
            .window_size(1280, 800)
            .viewport(Viewport::default())
            .arg("--no-sandbox")
            .arg("--disable-gpu")
            .arg("--disable-dev-shm-usage")
            .build()
            .map_err(|err| anyhow::anyhow!("browser config: {err}"))?;
        Self::launch_with(config).await
    }

    /// Attach to an already-running browser over CDP (`CHROME_CDP_URL`,
    /// e.g. `ws://127.0.0.1:9222/devtools/browser/...`).
    pub async fn attach(ws_url: &str) -> Result<Self> {
        let (browser, handler) = Browser::connect(ws_url.to_string())
            .await
            .context("connecting to browser over CDP")?;
        Self::drive(browser, handler).await
    }

    pub async fn from_env() -> Result<Self> {
        match std::env::var("CHROME_CDP_URL") {
            Ok(url) if !url.trim().is_empty() => Self::attach(url.trim()).await,
            _ => Self::launch().await,
        }
    }

    async fn launch_with(config: BrowserConfig) -> Result<Self> {
        let (browser, handler) = Browser::launch(config)
            .await
            .context("launching headless browser")?;
        Self::drive(browser, handler).await
    }

    async fn drive(browser: Browser, mut handler: chromiumoxide::Handler) -> Result<Self> {
        // Pump the CDP event stream in the background for as long as the
        // browser handle lives.
        tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    break;
                }
            }
        });
        let page = browser.new_page("about:blank").await.context("opening page")?;
        Ok(Self { browser, page: Mutex::new(page) })
    }

    /// Structural snapshot with refs (labels elements for later `act` calls).
    pub async fn snapshot(&self) -> Result<Snapshot> {
        let page = self.page.lock().await;
        let result = page
            .evaluate(SNAPSHOT_JS)
            .await
            .context("evaluating snapshot script")?;
        let json: String = result.into_value().context("snapshot result")?;
        drop(page);
        let snapshot: Snapshot = serde_json::from_str(&json).unwrap_or_default();
        Ok(snapshot)
    }

    /// Act on a previous snapshot.
    pub async fn act(&self, action: ComputerAction) -> Result<serde_json::Value> {
        let page = self.page.lock().await;
        match action {
            ComputerAction::Goto { url } => {
                page.goto(url.as_str()).await.with_context(|| format!("goto {url}"))?;
                Ok(serde_json::json!({ "ok": true, "url": url }))
            }
            ComputerAction::Click { reference } => {
                let script = format!(
                    r#"(() => {{ const el = document.querySelector('[data-zswarm-ref="{reference}"]'); if (!el) return JSON.stringify({{ ok: false, error: "ref {reference} not found" }}); el.scrollIntoView({{ block: "center" }}); el.click(); return JSON.stringify({{ ok: true }}); }})()"#
                );
                Self::eval_page(&page, &script).await
            }
            ComputerAction::Type { reference, text } => {
                let script = format!(
                    r#"(() => {{ const el = document.querySelector('[data-zswarm-ref="{reference}"]'); if (!el) return JSON.stringify({{ ok: false, error: "ref {reference} not found" }}); el.scrollIntoView({{ block: "center" }}); el.focus(); if (el.isContentEditable) {{ document.execCommand("insertText", false, {text:?}); }} else {{ el.value = {text:?}; el.dispatchEvent(new Event("input", {{ bubbles: true }})); el.dispatchEvent(new Event("change", {{ bubbles: true }})); }} return JSON.stringify({{ ok: true, typed: true }}); }})()"#
                );
                Self::eval_page(&page, &script).await
            }
            ComputerAction::Scroll { dy } => {
                let script = format!(
                    r#"(() => {{ window.scrollBy(0, {dy}); return JSON.stringify({{ ok: true, scrollY: window.scrollY }}); }})()"#
                );
                Self::eval_page(&page, &script).await
            }
            ComputerAction::Screenshot => {
                let png = page
                    .screenshot(ScreenshotParams::builder().format(CaptureScreenshotFormat::Png).build())
                    .await
                    .context("taking screenshot")?;
                use base64::Engine;
                let encoded = base64::engine::general_purpose::STANDARD.encode(png);
                Ok(serde_json::json!({ "imageDataUrl": format!("data:image/png;base64,{encoded}") }))
            }
            ComputerAction::CurrentUrl => {
                let result = page
                    .evaluate("(() => JSON.stringify({ url: location.href, title: document.title }))()")
                    .await
                    .context("evaluating url script")?;
                let json: String = result.into_value().context("url result")?;
                Ok(serde_json::from_str(&json).unwrap_or(serde_json::Value::Null))
            }
        }
    }

    async fn eval_page(
        page: &chromiumoxide::Page,
        script: &str,
    ) -> Result<serde_json::Value> {
        let result = page.evaluate(script).await.context("evaluating action script")?;
        let json: String = result.into_value().context("action result")?;
        Ok(serde_json::from_str(&json).unwrap_or(serde_json::Value::Null))
    }

    /// Convenience: navigate, settle, snapshot.
    pub async fn goto_snapshot(&self, url: &str) -> Result<Snapshot> {
        self.act(ComputerAction::Goto { url: url.to_string() }).await?;
        // Give the page a beat to settle dynamic content.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        self.snapshot().await
    }
}

/// A shared handle (the browser runs one page at a time).
pub async fn from_env_shared() -> Result<Arc<BrowserComputer>> {
    Ok(Arc::new(BrowserComputer::from_env().await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_serialize_with_refs() {
        let click = ComputerAction::Click { reference: "e3".into() };
        let json = serde_json::to_value(&click).unwrap();
        assert_eq!(json["t"], "click");
        assert_eq!(json["ref"], "e3");
        let back: ComputerAction = serde_json::from_value(json).unwrap();
        assert_eq!(back, click);

        let typed = ComputerAction::Type { reference: "e7".into(), text: "hello".into() };
        let json = serde_json::to_value(&typed).unwrap();
        assert_eq!(json["t"], "type");
        assert_eq!(json["ref"], "e7");
        assert_eq!(json["text"], "hello");
    }

    #[test]
    fn snapshot_parses_the_script_shape() {
        let json = r#"{"url":"https://example.com","title":"Example","refs":[{"ref":"e1","tag":"a","role":"","text":"More","href":"/more","name":"","placeholder":""}]}"#;
        let snapshot: Snapshot = serde_json::from_str(json).unwrap();
        assert_eq!(snapshot.refs.len(), 1);
        assert_eq!(snapshot.refs[0].reference, "e1");
        assert_eq!(snapshot.refs[0].tag, "a");
    }

    #[tokio::test]
    async fn launches_and_snapshots_when_a_browser_exists() {
        if find_browser().is_none() {
            // No browser in this environment: the structural path is still
            // verified by the serialization tests above.
            return;
        }
        let computer = BrowserComputer::launch().await.unwrap();
        let snapshot = computer.goto_snapshot("data:text/html,<html><body><a href='x'>link</a><button>go</button></body></html>").await.unwrap();
        assert!(snapshot.refs.len() >= 2, "refs: {:?}", snapshot.refs);
        assert_eq!(snapshot.refs[0].tag, "a");
        let click = computer.act(ComputerAction::Click { reference: snapshot.refs[0].reference.clone() }).await.unwrap();
        assert_eq!(click["ok"], serde_json::json!(true));
    }
}
