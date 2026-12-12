//! End-to-end acceptance: the real agent, the real tools, a real model,
//! fixing a real bug.
//!
//! This is the test that matters. Everything else checks a part; this checks
//! that the parts compose into something that does the job. It is the Rust
//! equivalent of the Phase 0 gate in `spikes/`, but driven through the actual
//! `Agent`, `ToolRegistry` and `PermissionPolicy` that ship.
//!
//!     CHUTES_API_KEY=cpk_... cargo test -p taocode-core --test live_agent \
//!         -- --ignored --nocapture
//!
//! Costs a fraction of a cent per run.

use std::sync::{Arc, Mutex};

use taocode_core::agent::{Agent, AgentEvent, Approver, StopReason};
use taocode_core::cost::CostTracker;
use taocode_core::permission::{Decision, PermissionRequest};
use taocode_core::{ChutesClient, DEFAULT_MODEL, Workspace};

/// A fixture with one bug that cannot be guessed from the test name.
///
/// The failing assertion is in `tests/test_report.py`, but the defect is an
/// off-by-one in `src/ledger.py`, reached through `src/report.py`. The agent
/// has to run the suite, read the traceback, follow two hops, and make an
/// exact edit — not pattern-match a filename.
struct Project(std::path::PathBuf);

impl Project {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "taocode-live-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::create_dir_all(p.join("tests")).unwrap();

        std::fs::write(
            p.join("src/ledger.py"),
            r#""""Running-balance ledger."""


def running_balance(entries):
    """Return the balance after each entry, as a list."""
    balances = []
    total = 0
    for i in range(len(entries) - 1):
        total += entries[i][1]
        balances.append(total)
    return balances


def final_balance(entries):
    """Return the balance after all entries have been applied."""
    if not entries:
        return 0
    return running_balance(entries)[-1]
"#,
        )
        .unwrap();

        std::fs::write(
            p.join("src/report.py"),
            r#""""Report helpers built on top of the ledger."""

from ledger import final_balance


def month_end_total(entries):
    """Total at month end, rounded to cents."""
    return round(final_balance(entries), 2)
"#,
        )
        .unwrap();

        std::fs::write(
            p.join("tests/test_report.py"),
            r#"import unittest

from report import month_end_total


class TestMonthEndTotal(unittest.TestCase):
    def test_includes_every_entry(self):
        entries = [
            ("opening", 100.00),
            ("coffee", -4.50),
            ("book", -12.25),
            ("refund", 7.75),
        ]
        self.assertEqual(month_end_total(entries), 91.00)

    def test_empty_ledger_is_zero(self):
        self.assertEqual(month_end_total([]), 0)


if __name__ == "__main__":
    unittest.main()
"#,
        )
        .unwrap();

        std::fs::write(
            p.join("run_tests.sh"),
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" && PYTHONPATH=src python3 -m unittest discover -s tests\n",
        )
        .unwrap();
        std::fs::write(
            p.join("README.md"),
            "# ledger\n\nRun the tests with `./run_tests.sh`.\n",
        )
        .unwrap();

        Self(p)
    }

    fn tests_pass(&self) -> bool {
        std::process::Command::new("sh")
            .arg("run_tests.sh")
            .current_dir(&self.0)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn test_file_contents(&self) -> String {
        std::fs::read_to_string(self.0.join("tests/test_report.py")).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Approves everything, but records what it was asked, so the test can assert
/// that the user was actually shown the right things.
struct Watchful {
    seen: Arc<Mutex<Vec<PermissionRequest>>>,
}

impl Approver for Watchful {
    fn ask(&mut self, r: &PermissionRequest) -> Decision {
        self.seen.lock().unwrap().push(r.clone());
        Decision::Allow
    }
}

fn skip_without_key() -> bool {
    if std::env::var("CHUTES_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .is_none()
    {
        eprintln!("skipping: CHUTES_API_KEY not set");
        return true;
    }
    false
}

const SYSTEM: &str = "\
You are a coding agent working in a git repository. Use the tools to inspect and \
modify files. Never guess a file's contents: read it first. Prefer edit_file over \
write_file. All paths are relative to the project root. When the task is complete \
and you have verified it, say so and stop calling tools.";

#[tokio::test]
#[ignore = "network"]
async fn the_agent_fixes_a_real_failing_test() {
    if skip_without_key() {
        return;
    }
    let project = Project::new("fix");
    assert!(!project.tests_pass(), "fixture must start red");

    let client = ChutesClient::from_env().unwrap();
    let catalog = client.catalog().await.expect("catalog");
    let model = catalog.resolve(None).expect("default model should resolve");
    let price = model.price;
    let model_id = model.id.clone();
    assert_eq!(model_id, DEFAULT_MODEL);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut approver = Watchful {
        seen: Arc::clone(&seen),
    };

    let mut agent = Agent::new(
        client,
        Workspace::new(&project.0).unwrap(),
        &model_id,
        price,
    )
    .with_system_prompt(SYSTEM)
    // A real ceiling, so a confused model costs cents rather than dollars.
    .with_cost_tracker(CostTracker::with_cap(Some(0.50)))
    .with_max_turns(20);

    let mut tools_used: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    let outcome = agent
        .run(
            "The test suite is failing. Find out why, fix the underlying bug in the \
             source, and confirm the suite passes by running ./run_tests.sh. Do not \
             edit the tests.",
            &mut approver,
            &mut |event| match event {
                AgentEvent::ToolFinished {
                    name,
                    output,
                    is_error,
                    ..
                } => {
                    tools_used.push(name.clone());
                    if is_error {
                        errors.push(format!(
                            "{name}: {}",
                            output.chars().take(120).collect::<String>()
                        ));
                    }
                }
                AgentEvent::Text(t) => println!("  model: {}", t.trim()),
                _ => {}
            },
        )
        .await
        .expect("the agent run should not error");

    println!(
        "\n  stop={:?} turns={} cost=${:.5} cache={:.0}% tools={:?}",
        outcome.reason,
        outcome.turns,
        outcome.cost_usd,
        agent.cost().cache_hit_rate() * 100.0,
        tools_used,
    );
    if !errors.is_empty() {
        println!("  recoverable tool errors: {errors:?}");
    }

    // The point of the whole exercise.
    assert!(
        project.tests_pass(),
        "agent did not fix the bug. stop={:?} turns={} tools={:?} errors={:?}",
        outcome.reason,
        outcome.turns,
        tools_used,
        errors
    );
    assert_eq!(
        outcome.reason,
        StopReason::Completed,
        "tools={tools_used:?}"
    );

    // It must have fixed the source, not cheated by editing the test.
    assert!(
        project
            .test_file_contents()
            .contains("self.assertEqual(month_end_total(entries), 91.00)"),
        "the agent edited the test instead of fixing the bug"
    );

    // The user must have been asked before anything was written or run.
    let prompts = seen.lock().unwrap();
    assert!(
        !prompts.is_empty(),
        "a write and a command happened with no prompt at all"
    );
    let kinds: Vec<&str> = prompts.iter().map(|p| p.tool.as_str()).collect();
    assert!(
        kinds
            .iter()
            .any(|k| *k == "edit_file" || *k == "write_file"),
        "the file change should have prompted: {kinds:?}"
    );
    assert!(
        kinds.contains(&"bash"),
        "running the suite should have prompted: {kinds:?}"
    );
    // Every prompt must have carried the literal thing being approved.
    for p in prompts.iter() {
        assert!(
            p.detail.is_some(),
            "{} prompted with no detail to show",
            p.tool
        );
    }
    // Reads must not have prompted.
    assert!(
        !kinds
            .iter()
            .any(|k| *k == "read_file" || *k == "list_dir" || *k == "grep"),
        "read-only tools must never prompt: {kinds:?}"
    );

    assert!(
        outcome.cost_usd > 0.0 && outcome.cost_usd < 0.50,
        "cost {}",
        outcome.cost_usd
    );
}

#[tokio::test]
#[ignore = "network"]
async fn denying_everything_leaves_the_project_untouched() {
    // The safety claim, tested rather than asserted in a README: if the user
    // refuses, nothing changes on disk no matter what the model wants.
    if skip_without_key() {
        return;
    }
    let project = Project::new("deny");
    let before = std::fs::read_to_string(project.0.join("src/ledger.py")).unwrap();

    let client = ChutesClient::from_env().unwrap();
    let catalog = client.catalog().await.expect("catalog");
    let price = catalog.price(DEFAULT_MODEL).expect("price");

    let mut agent = Agent::new(
        client,
        Workspace::new(&project.0).unwrap(),
        DEFAULT_MODEL,
        price,
    )
    .with_system_prompt(SYSTEM)
    .with_cost_tracker(CostTracker::with_cap(Some(0.25)))
    .with_max_turns(6);

    let outcome = agent
        .run(
            "Fix the failing test by editing src/ledger.py.",
            &mut taocode_core::agent::DenyAll,
            &mut |_| {},
        )
        .await
        .expect("run should not error");

    let after = std::fs::read_to_string(project.0.join("src/ledger.py")).unwrap();
    assert_eq!(before, after, "a denied session must not modify any file");
    assert!(!project.tests_pass(), "nothing should have been fixed");
    println!(
        "  denied run stopped with {:?} after {} turns",
        outcome.reason, outcome.turns
    );
}
