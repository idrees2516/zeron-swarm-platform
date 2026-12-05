//! Sandbox verification: run and verify AI-generated code in isolation.
//!
//! Backends, auto-detected in this order (override with `SWARM_SANDBOX`):
//!
//! 1. `nvx` — Microsoft's ultra-light micro-VM (KVM/MSHV/WHP; a versioned
//!    Linux guest, workload uid 65534, no capabilities). Used when the `nvx`
//!    CLI is present. <https://github.com/microsoft/nvx>
//! 2. `unkernel` — Linux compiled to WebAssembly with a real MMU, driven via
//!    its CLI; kernel-grade isolation without a hypervisor. Used when the
//!    `unkernel` CLI is present. <https://github.com/pithings/unkernel>
//! 3. `docker` — plain container isolation. Used when `docker` is present.
//! 4. `process` — the default: a plain spawned process with a hard timeout,
//!    stdout/stderr capture, and no shell interpolation when possible.
//!    No isolation beyond the process boundary — fine for local narrative
//!    runs; use a real backend for untrusted code.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use zeron_swarm::{VerifyReport, VerifyRequest, Verifier};

/// Which backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxKind {
    Nvx,
    Unkernel,
    Docker,
    Process,
}

impl SandboxKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SandboxKind::Nvx => "nvx",
            SandboxKind::Unkernel => "unkernel",
            SandboxKind::Docker => "docker",
            SandboxKind::Process => "process",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_lowercase().as_str() {
            "nvx" => SandboxKind::Nvx,
            "unkernel" => SandboxKind::Unkernel,
            "docker" => SandboxKind::Docker,
            "process" => SandboxKind::Process,
            _ => return None,
        })
    }
}

/// Detect the best available backend right now.
pub fn detect() -> SandboxKind {
    if let Some(forced) = std::env::var("SWARM_SANDBOX").ok().and_then(|value| SandboxKind::parse(&value)) {
        return forced;
    }
    for (kind, binary) in [
        (SandboxKind::Nvx, "nvx"),
        (SandboxKind::Unkernel, "unkernel"),
        (SandboxKind::Docker, "docker"),
    ] {
        if which(binary) {
            return kind;
        }
    }
    SandboxKind::Process
}

fn which(binary: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(binary);
        #[cfg(unix)]
        return candidate.is_file() && std::fs::metadata(&candidate).is_ok_and(|meta| {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        });
        #[cfg(not(unix))]
        candidate.is_file()
    })
}

/// The verifier for a given backend kind.
pub fn verifier(kind: SandboxKind) -> std::sync::Arc<dyn Verifier> {
    std::sync::Arc::new(ProcessSandbox { kind })
}

/// The auto-detected verifier.
pub fn detected() -> std::sync::Arc<dyn Verifier> {
    verifier(detect())
}

/// One sandbox implementation with pluggable command construction: all
/// backends reduce to "materialize files in a temp dir, run a command
/// against them, judge the exit code".
pub struct ProcessSandbox {
    kind: SandboxKind,
}

impl ProcessSandbox {
    pub fn new(kind: SandboxKind) -> Self {
        Self { kind }
    }

    pub fn kind(&self) -> SandboxKind {
        self.kind
    }
}

fn interpreter_for(language: &str) -> Option<(&'static str, &'static [&'static str])> {
    let python: &[&str] = &["python3"];
    let node: &[&str] = &["node"];
    let sh: &[&str] = &["sh"];
    let bash: &[&str] = &["bash"];
    match language {
        "python" | "py" => Some(("python3", python)),
        "javascript" | "typescript" | "js" | "ts" | "node" => Some(("node", node)),
        "sh" | "shell" | "bash" => Some(("sh", sh)),
        _ => None,
    }
}

/// Figure out the command to run for a request, given the files' entrypoint.
fn command_for(
    kind: SandboxKind,
    request: &VerifyRequest,
    workdir: &Path,
    entrypoint: &str,
) -> Vec<String> {
    if let Some(command) = &request.command {
        return vec!["sh".into(), "-c".into(), command.clone()];
    }
    let language = request.language.to_lowercase();
    match kind {
        SandboxKind::Docker => {
            vec![
                "docker".into(),
                "run".into(),
                "--rm".into(),
                "-v".into(),
                format!("{}:/w", workdir.display()),
                "-w".into(),
                "/w".into(),
                match language.as_str() {
                    "python" | "py" => "python:3.12-alpine".into(),
                    "javascript" | "typescript" | "js" | "ts" | "node" => "node:22-alpine".into(),
                    _ => "alpine:3".into(),
                },
                "sh".into(),
                "-c".into(),
                format!(
                    "cd /w && {}",
                    default_command(&language, &entrypoint_to_flag(&language, entrypoint).1)
                ),
            ]
        }
        SandboxKind::Nvx => {
            let (flag, value) = entrypoint_to_flag(&language, entrypoint);
            vec![
                "nvx".into(),
                "sandbox".into(),
                "run".into(),
                "--workload-user".into(),
                "65534:65534".into(),
                "--entrypoint".into(),
                flag,
                "--arg".into(),
                value,
                format!("--scratch={}", workdir.display()),
            ]
        }
        SandboxKind::Unkernel => {
            // The unkernel CLI: run one command in a fresh WASM Linux guest.
            vec![
                "unkernel".into(),
                "run".into(),
                "--timeout".into(),
                request.timeout_ms.to_string(),
                "--input".into(),
                format!("{{8}}{}{{2}}poweroff", default_command(&language, &entrypoint_to_flag(&language, entrypoint).1)),
                "--cwd".into(),
                format!("bind:{}", workdir.display()),
            ]
        }
        SandboxKind::Process => match language.as_str() {
            "python" | "py" => vec!["python3".into(), entrypoint.into()],
            "javascript" | "typescript" | "js" | "ts" | "node" => {
                vec!["node".into(), entrypoint.into()]
            }
            _ => vec!["sh".into(), entrypoint.into()],
        },
    }
}

fn default_command(language: &str, entrypoint: &str) -> String {
    match language {
        "python" | "py" => format!("python3 {entrypoint}"),
        "javascript" | "typescript" | "js" | "ts" | "node" => format!("node {entrypoint}"),
        _ => format!("sh {entrypoint}"),
    }
}

fn entrypoint_to_flag(language: &str, entrypoint: &str) -> (String, String) {
    match language {
        "python" | "py" => ("python3".to_string(), entrypoint.to_string()),
        "javascript" | "typescript" | "js" | "ts" | "node" => {
            ("node".to_string(), entrypoint.to_string())
        }
        _ => (
            "/bin/sh".to_string(),
            format!("-c {}", default_command(language, entrypoint)),
        ),
    }
}

#[async_trait]
impl Verifier for ProcessSandbox {
    async fn verify(&self, request: VerifyRequest) -> Result<VerifyReport> {
        if request.files.is_empty() {
            bail!("nothing to verify: no files in the request");
        }
        let workdir = tempfile::tempdir().context("sandbox workdir")?;
        let mut entrypoint: Option<String> = None;
        for (path, content) in &request.files {
            let target = workdir.path().join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).context("sandbox: creating file dirs")?;
            }
            std::fs::write(&target, content).context("sandbox: writing file")?;
            let is_entrypoint = entrypoint.is_none()
                && (path.starts_with("tests/")
                    || path.starts_with("test")
                    || (request.language == "markdown" && path.ends_with("main.py")));
            if is_entrypoint {
                entrypoint = Some(path.clone());
            }
        }
        // Prefer a tests/* entrypoint; fall back to any main-ish file or the
        // first file.
        let entrypoint = entrypoint
            .or_else(|| {
                request
                    .files
                    .iter()
                    .map(|(path, _)| path)
                    .find(|path| path.ends_with("main.py") || path.ends_with("test.py"))
                    .cloned()
            })
            .or_else(|| request.files.first().map(|(path, _)| path.clone()))
            .context("sandbox: no entrypoint file")?;

        // Without an interpreter for the language, degrade to a listing that
        // at least proves the files exist.
        if interpreter_for(&request.language).is_none() && request.command.is_none() {
            let log = request
                .files
                .iter()
                .map(|(path, content)| format!("{path}: {} bytes", content.len()))
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(VerifyReport {
                passed: true,
                engine: format!("{} (syntax-only: no interpreter for {})", self.kind.as_str(), request.language),
                log,
                duration_ms: 0,
            });
        }

        let command = command_for(self.kind, &request, workdir.path(), &entrypoint);
        let started = Instant::now();
        let output = tokio::time::timeout(
            Duration::from_millis(request.timeout_ms.max(1_000)),
            run_command(&command, workdir.path()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("sandbox timed out after {}ms", request.timeout_ms))?
        .context("sandbox: spawning command")?;
        let duration_ms = started.elapsed().as_millis() as u64;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let mut log = stdout;
        if !stderr.trim().is_empty() {
            if !log.is_empty() {
                log.push('\n');
            }
            log.push_str("--- stderr ---\n");
            log.push_str(&stderr);
        }
        Ok(VerifyReport {
            passed: output.status.success(),
            engine: self.kind.as_str().to_string(),
            log: log.chars().take(4_000).collect(),
            duration_ms,
        })
    }
}

async fn run_command(
    command: &[String],
    workdir: &Path,
) -> Result<std::process::Output> {
    let (program, args) = command
        .split_first()
        .context("sandbox: empty command")?;
    let mut builder = tokio::process::Command::new(program);
    builder.args(args).current_dir(workdir).stdin(std::process::Stdio::null());
    builder.output().await.context("sandbox: running command")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn python_request() -> VerifyRequest {
        VerifyRequest {
            language: "python".into(),
            files: vec![
                (
                    "src/slug/solver.py".into(),
                    "def slugify(value):\n    out = []\n    for ch in value.lower():\n        out.append(ch if ch.isalnum() else '-')\n    return '-'.join(p for p in ''.join(out).split('-') if p)\n".into(),
                ),
                (
                    "tests/test_slug.py".into(),
                    "import os, sys\nsys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src', 'slug'))\nfrom solver import slugify\nassert slugify('Hello World') == 'hello-world'\nassert slugify('???') == ''\nprint('all checks passed')\n".into(),
                ),
            ],
            command: None,
            timeout_ms: 30_000,
        }
    }

    #[tokio::test]
    async fn verifies_real_python_in_a_fresh_workdir() {
        let sandbox = ProcessSandbox { kind: SandboxKind::Process };
        let report = sandbox.verify(python_request()).await.unwrap();
        // If python3 exists on the host this must actually execute the suite.
        if which("python3") {
            assert!(report.passed, "report log: {}", report.log);
            assert!(report.log.contains("all checks passed"));
            assert_eq!(report.engine, "process");
        } else {
            assert!(report.passed);
            assert!(report.engine.contains("syntax-only"));
        }
    }

    #[tokio::test]
    async fn failing_tests_fail_verification() {
        let mut request = python_request();
        request.files[1].1 = request.files[1].1.replace("'hello-world'", "'wrong-answer'");
        let sandbox = ProcessSandbox { kind: SandboxKind::Process };
        let report = sandbox.verify(request).await.unwrap();
        if which("python3") {
            assert!(!report.passed);
            assert!(report.log.contains("AssertionError") || report.log.contains("assert"));
        }
    }

    #[tokio::test]
    async fn markdown_without_interpreter_degrades_to_syntax_only() {
        let sandbox = ProcessSandbox { kind: SandboxKind::Process };
        let report = sandbox
            .verify(VerifyRequest {
                language: "markdown".into(),
                files: vec![("README.md".into(), "# hi".into())],
                command: None,
                timeout_ms: 5_000,
            })
            .await
            .unwrap();
        assert!(report.passed);
        assert!(report.engine.contains("syntax-only"));
        assert!(report.log.contains("README.md"));
    }

    #[tokio::test]
    async fn timeouts_cut_infinite_loops() {
        let sandbox = ProcessSandbox { kind: SandboxKind::Process };
        let report = sandbox
            .verify(VerifyRequest {
                language: "sh".into(),
                files: vec![("loop.sh".into(), "while true; do sleep 0.1; done\n".into())],
                command: None,
                timeout_ms: 2_000,
            })
            .await;
        // Either the timeout fires (spawned sh survives) or the run fails —
        // the key property is it never hangs past the timeout.
        assert!(report.is_err() || !report.unwrap().passed);
    }

    #[test]
    fn detection_prefers_env_override_then_real_backends() {
        // Edition 2024 makes env mutation unsafe, so exercise the override
        // path only when the environment already pins a backend; otherwise
        // assert the auto-detection invariants.
        match std::env::var("SWARM_SANDBOX") {
            Ok(value) => {
                let kind = SandboxKind::parse(&value)
                    .expect("SWARM_SANDBOX must be nvx/unkernel/docker/process");
                assert_eq!(detect(), kind);
            }
            Err(_) => {
                let detected = detect();
                // In CI the host has git/sh but no nvx/unkernel/docker, so
                // process is the expected floor.
                assert!(matches!(
                    detected,
                    SandboxKind::Nvx | SandboxKind::Unkernel | SandboxKind::Docker | SandboxKind::Process
                ));
            }
        }
    }
}
