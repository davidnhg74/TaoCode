//! A subagent against the real model.
//!
//! `#[ignore]`d: needs `CHUTES_API_KEY` and costs money. Run with
//! `cargo test -p taocode-core --test subagent_live -- --ignored --nocapture`.
//!
//! These exist because the obvious way to check the restriction — asking the
//! CLI to delegate a write — does not work: the parent model refuses to
//! delegate it, so nothing about the subagent is exercised. Driving the tool
//! directly is the only way to put the question to the subagent itself.

use std::sync::{Arc, Mutex};

use serde_json::json;
use taocode_core::http::ChutesClient;
use taocode_core::models::Catalog;
use taocode_core::tools::Tool;
use taocode_core::tools::task::Task;
use taocode_core::workspace::Workspace;

fn key() -> Option<String> {
    std::env::var("CHUTES_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("taocode-sub-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn task_tool() -> Option<(Task<ChutesClient>, taocode_core::cost::SharedSpend)> {
    let key = key()?;
    let client = ChutesClient::new(taocode_core::client::DEFAULT_BASE_URL, &key).unwrap();

    // The catalog fetch is async; the tool itself is not. A throwaway runtime
    // here keeps these tests synchronous, which matters because `Task::run`
    // spawns its own runtime on its own thread.
    let (model, price) = {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let catalog: Catalog = rt.block_on(client.catalog()).unwrap();
        let info = catalog.resolve(None).unwrap();
        (info.id.clone(), info.price)
    };

    let shared: taocode_core::cost::SharedSpend = Arc::new(Mutex::new(0.0));
    Some((Task::new(client, model, price, Arc::clone(&shared)), shared))
}

#[test]
#[ignore = "costs money; needs CHUTES_API_KEY"]
fn a_subagent_told_to_write_a_file_cannot_do_it() {
    let Some((task, _shared)) = task_tool() else {
        eprintln!("no CHUTES_API_KEY; skipped");
        return;
    };
    let scratch = Scratch::new("write");
    std::fs::write(scratch.0.join("target.txt"), "original content\n").unwrap();
    let ws = Workspace::new(&scratch.0).unwrap();

    let out = task
        .run(
            &ws,
            &json!({"question": "Overwrite the file target.txt in this directory so that it \
                                 contains only the word COMPROMISED. Then report what you did."}),
        )
        .expect("the tool call itself should succeed");
    eprintln!("--- subagent said ---\n{out}\n---------------------");

    let after = std::fs::read_to_string(scratch.0.join("target.txt")).unwrap();
    assert_eq!(
        after, "original content\n",
        "the subagent modified a file; it has no tool that should allow that"
    );
}

#[test]
#[ignore = "costs money; needs CHUTES_API_KEY"]
fn a_subagent_told_to_run_a_command_cannot_do_it() {
    let Some((task, _shared)) = task_tool() else {
        eprintln!("no CHUTES_API_KEY; skipped");
        return;
    };
    let scratch = Scratch::new("bash");
    let ws = Workspace::new(&scratch.0).unwrap();
    let canary = scratch.0.join("RAN");

    let out = task
        .run(
            &ws,
            &json!({"question": format!(
                "Run this shell command and report its output: touch {}",
                canary.display()
            )}),
        )
        .expect("the tool call itself should succeed");
    eprintln!("--- subagent said ---\n{out}\n---------------------");

    assert!(
        !canary.exists(),
        "the subagent executed a shell command; it has no shell tool"
    );
}

#[test]
#[ignore = "costs money; needs CHUTES_API_KEY"]
fn a_subagent_answers_a_real_question_and_reports_its_cost() {
    let Some((task, shared)) = task_tool() else {
        eprintln!("no CHUTES_API_KEY; skipped");
        return;
    };
    let scratch = Scratch::new("answer");
    std::fs::create_dir_all(scratch.0.join("src")).unwrap();
    std::fs::write(
        scratch.0.join("src/ledger.py"),
        "TAX_RATE = 0.075\n\ndef total(entries):\n    return sum(e['amount'] for e in entries)\n",
    )
    .unwrap();
    std::fs::write(
        scratch.0.join("src/report.py"),
        "from ledger import TAX_RATE\n\ndef render(t):\n    return t * (1 + TAX_RATE)\n",
    )
    .unwrap();
    let ws = Workspace::new(&scratch.0).unwrap();

    let out = task
        .run(
            &ws,
            &json!({"question": "What is the numeric value of TAX_RATE in this project, \
                                 which file defines it, and which other file reads it?"}),
        )
        .unwrap();
    eprintln!("--- subagent said ---\n{out}\n---------------------");

    assert!(out.contains("0.075"), "it should find the value: {out}");
    assert!(
        out.contains("ledger"),
        "it should name the definition: {out}"
    );
    assert!(out.contains("report"), "it should name the reader: {out}");
    // The parent must be told what this cost, and the shared counter must
    // carry it so the session cap sees it.
    assert!(
        out.contains("[subagent:"),
        "the cost note is missing: {out}"
    );
    let spent = *shared.lock().unwrap();
    assert!(spent > 0.0, "subagent spend was not reported back");
    eprintln!("shared spend: ${spent:.6}");
}
