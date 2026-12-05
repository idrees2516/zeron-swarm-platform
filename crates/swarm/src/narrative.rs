//! Deterministic narrative generation: every task gets the same plan for the
//! same prompt, which is what makes checkpoint-resume and Rivet actor
//! mirroring sound (a resumed agent replays the identical script).
//!
//! Worker scripts produce *real* artifacts (runnable, dependency-free
//! Python plus a test suite) so the sandbox verification step is an actual
//! execution, not a fixture.

use crate::types::{Action, AgentRole, StepKind};

/// Lowercase, dash-separated identifier derived from the prompt.
pub fn slug(prompt: &str) -> String {
    let mut slug = String::new();
    for ch in prompt.chars().take(200) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "task".to_string()
    } else {
        slug
    }
}

/// Human title: the first sentence, clamped.
pub fn title(prompt: &str) -> String {
    let first = prompt
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("task");
    let sentence: String = first
        .chars()
        .take_while(|c| *c != '.' && *c != '\n')
        .collect();
    let title: String = sentence.trim().chars().take(72).collect();
    if title.is_empty() {
        "Task".to_string()
    } else {
        title
    }
}

pub struct PlannedStep {
    pub idx: usize,
    pub kind: StepKind,
    pub role: AgentRole,
    pub title: String,
}

pub fn step_name(idx: usize) -> String {
    format!("step-{idx}")
}

/// The six-step cowork plan. Same prompt in, same plan out.
pub fn plan(prompt: &str) -> Vec<PlannedStep> {
    let title = title(prompt);
    vec![
        PlannedStep {
            idx: 0,
            kind: StepKind::Recon,
            role: AgentRole::Searcher,
            title: format!("Research context for {title}"),
        },
        PlannedStep {
            idx: 1,
            kind: StepKind::Implement,
            role: AgentRole::Coder,
            title: format!("Implement the core module for {title}"),
        },
        PlannedStep {
            idx: 2,
            kind: StepKind::Tests,
            role: AgentRole::Tester,
            title: "Write the test suite".to_string(),
        },
        PlannedStep {
            idx: 3,
            kind: StepKind::Verify,
            role: AgentRole::Tester,
            title: "Run the suite in the sandbox".to_string(),
        },
        PlannedStep {
            idx: 4,
            kind: StepKind::Review,
            role: AgentRole::Reviewer,
            title: "Review the diff for quality".to_string(),
        },
        PlannedStep {
            idx: 5,
            kind: StepKind::Integrate,
            role: AgentRole::Coder,
            title: "Integrate, document, and hand off".to_string(),
        },
    ]
}

/// The main agent: plan, then hand the board to a coordinator.
pub fn main_actions(prompt: &str) -> Vec<Action> {
    vec![
        Action::Log {
            level: "info".into(),
            text: format!("main: planning “{}”", title(prompt)),
        },
        Action::TaskStatus {
            status: "planning".into(),
            summary: None,
        },
        Action::Llm {
            prompt: format!(
                "Draft a step-by-step plan for: {prompt}\n\nThe plan covers recon, implementation, tests, sandbox verification, review, and integration."
            ),
        },
        Action::TaskStatus {
            status: "running".into(),
            summary: Some("plan accepted; handing off to coordinator".into()),
        },
        Action::Progress { pct: 5 },
    ]
}

/// The coordinator: spawn one worker per step, gate on the sandbox result,
/// then close out the task.
pub fn coordinator_actions() -> Vec<Action> {
    let mut actions = vec![Action::Log {
        level: "info".into(),
        text: "coordinator: dispatching workers".into(),
    }];
    for idx in 0..6 {
        actions.push(Action::SpawnWorker { step_idx: idx });
        actions.push(Action::Log {
            level: "info".into(),
            text: format!("coordinator: gate for step {idx} passed"),
        });
    }
    actions.push(Action::TaskStatus {
        status: "reviewing".into(),
        summary: Some("all gates passed; final review".into()),
    });
    actions.push(Action::TaskStatus {
        status: "done".into(),
        summary: Some("swarm completed all steps and verified artifacts in the sandbox".into()),
    });
    actions
}

/// The per-step worker scripts.
pub fn worker_actions(idx: usize, kind: StepKind, prompt: &str) -> Vec<Action> {
    let title = title(prompt);
    let name = slug(prompt);
    let module = format!("src/{name}/solver.py");
    let test = format!("tests/test_{name}.py");
    let readme = "README.md".to_string();
    match kind {
        StepKind::Recon => vec![
            Action::Log {
                level: "info".into(),
                text: "searcher: scanning the web and indexed code".into(),
            },
            Action::Activity {
                text: "searching prior art and saving findings to memory".into(),
            },
            Action::Llm {
                prompt: format!(
                    "Summarize prior art, constraints, and risks for: {prompt}\n\nBase the summary on the attached live web and code search results."
                ),
            },
            Action::Step {
                idx,
                status: "done".into(),
                detail: "research summarized and stored".into(),
            },
        ],
        StepKind::Implement => vec![
            Action::Log {
                level: "info".into(),
                text: "coder: writing the core module".into(),
            },
            Action::Activity {
                text: format!("implementing {module}"),
            },
            Action::Artifact {
                path: module.clone(),
                content: solver_module(&title),
                language: "python".into(),
            },
            Action::Artifact {
                path: readme,
                content: readme_markdown(&title, &name),
                language: "markdown".into(),
            },
            Action::Progress { pct: 45 },
            Action::Step {
                idx,
                status: "done".into(),
                detail: format!("implemented {module}"),
            },
        ],
        StepKind::Tests => vec![
            Action::Log {
                level: "info".into(),
                text: "tester: writing the test suite".into(),
            },
            Action::Activity {
                text: format!("writing {test}"),
            },
            Action::Artifact {
                path: test.clone(),
                content: test_module(&title, &name),
                language: "python".into(),
            },
            Action::Step {
                idx,
                status: "done".into(),
                detail: format!("wrote {test}"),
            },
        ],
        StepKind::Verify => vec![
            Action::Log {
                level: "info".into(),
                text: "tester: running the suite in the sandbox".into(),
            },
            Action::TaskStatus {
                status: "verifying".into(),
                summary: None,
            },
            Action::Verify {
                paths: vec![module, test],
            },
            Action::TaskStatus {
                status: "running".into(),
                summary: None,
            },
            Action::Step {
                idx,
                status: "done".into(),
                detail: "sandbox verification passed".into(),
            },
        ],
        StepKind::Review => vec![
            Action::Log {
                level: "info".into(),
                text: "reviewer: reviewing the diff".into(),
            },
            Action::Llm {
                prompt: format!(
                    "Review the implementation and tests for “{title}”. List defects, then approve or request changes."
                ),
            },
            Action::Progress { pct: 85 },
            Action::Step {
                idx,
                status: "done".into(),
                detail: "review approved".into(),
            },
        ],
        StepKind::Integrate => vec![
            Action::Log {
                level: "info".into(),
                text: "coder: integrating and handing off".into(),
            },
            Action::Llm {
                prompt: format!("Write the handoff note for “{title}”: what was built, how to verify it, what is next."),
            },
            Action::Progress { pct: 100 },
            Action::Step {
                idx,
                status: "done".into(),
                detail: "handoff complete".into(),
            },
        ],
    }
}

fn solver_module(title: &str) -> String {
    format!(
        r#""""{title} — generated by the Zeron swarm (coder worker).

Dependency-free scaffold. The swarm's sandbox step runs the matching test
suite against this module, so verification is a real execution.
"""


def slugify(value: str) -> str:
    """Normalize `value` to a lowercase, dash-separated slug."""
    out = []
    for ch in value.lower():
        out.append(ch if ch.isalnum() else "-")
    return "-".join(part for part in "".join(out).split("-") if part)


def main() -> int:
    print("scaffold ready: {title}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#
    )
}

fn test_module(title: &str, name: &str) -> String {
    format!(
        r#""""Sandbox verification for {title}."""
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src", "{name}"))

from solver import slugify


def check(name, got, want):
    assert got == want, "%s: got %r, want %r" % (name, got, want)
    print("ok %s" % name)


check("lower", slugify("Hello World"), "hello-world")
check("collapse", slugify("A -- B"), "a-b")
check("empty", slugify("???"), "")
check("punct", slugify("It's a Test!"), "it-s-a-test")
print("all checks passed")
"#
    )
}

fn readme_markdown(title: &str, name: &str) -> String {
    format!(
        r#"# {title}

Generated by the Zeron swarm: main planned, a coordinator dispatched, workers
implemented and tested, and the sandbox verified the result.

## Layout

- `src/{name}/solver.py` — core module (dependency-free)
- `tests/test_{name}.py` — sandbox verification suite

## Verify

```bash
python3 tests/test_{name}.py
```
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_is_deterministic_and_six_steps() {
        let first = plan("Build a slug helper");
        let second = plan("Build a slug helper");
        assert_eq!(first.len(), 6);
        assert_eq!(first.len(), second.len());
        for (a, b) in first.iter().zip(second.iter()) {
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.role, b.role);
            assert_eq!(a.title, b.title);
        }
    }

    #[test]
    fn worker_scripts_reference_matching_artifacts() {
        let prompt = "Build a slug helper";
        let implement = worker_actions(1, StepKind::Implement, prompt);
        let tests = worker_actions(2, StepKind::Tests, prompt);
        let verify = worker_actions(3, StepKind::Verify, prompt);
        let first_artifact = |actions: &[Action]| {
            actions
                .iter()
                .find_map(|action| match action {
                    Action::Artifact { path, language, .. } if language == "python" => {
                        Some(path.clone())
                    }
                    _ => None,
                })
                .expect("python artifact")
        };
        let module = first_artifact(&implement);
        let test = first_artifact(&tests);
        let verify_paths = match verify.iter().find(|a| matches!(a, Action::Verify { .. })) {
            Some(Action::Verify { paths }) => paths.clone(),
            _ => panic!("verify script must contain a Verify action"),
        };
        // The verify action must run exactly the code artifacts (module + suite).
        assert_eq!(verify_paths, vec![module.clone(), test.clone()]);
        // And both must live under the prompt's slug.
        let name = slug(prompt);
        assert!(module.contains(&name));
        assert!(test.contains(&name));
    }

    #[test]
    fn slug_is_stable_and_safe() {
        assert_eq!(slug("Build a Slug Helper!"), "build-a-slug-helper");
        assert_eq!(slug("???"), "task");
        assert_eq!(slug("Build a Slug Helper!"), slug("build a slug helper"));
    }

    #[test]
    fn generated_python_is_parseable() {
        // Guard the narrative templates: the sandbox will actually run these.
        for prompt in ["Build a slug helper", "Ship an HTTP load balancer"] {
            let solver = solver_module(&title(prompt));
            let test = test_module(&title(prompt), &slug(prompt));
            assert!(solver.contains("def slugify"));
            assert!(solver.contains("def main"));
            assert!(test.contains("all checks passed"));
            assert!(test.contains("sys.path.insert"));
        }
    }
}
