//! Model-backed tests: the real planner on a local GGUF model, and the
//! design doc's first test, "can a stranger rebuild the query from the
//! fragments alone?"
//!
//! Slow and needs a model file, so these only build with `--features llama`
//! and are `#[ignore]`d. Run them with:
//!
//! ```sh
//! DEDUCE_MODEL=models/qwen3-1.7b-q4_k_m.gguf \
//!   cargo test -p deduce-core --features llama --release --test model \
//!   -- --ignored --nocapture --test-threads=1
//! ```
//!
//! - `DEDUCE_MODEL`: GGUF used as the planner (required).
//! - `DEDUCE_STRANGER_MODEL`: GGUF used as the stranger (defaults to
//!   `DEDUCE_MODEL`; a different, larger model is a stronger adversary).
//! - `DEDUCE_REPORT`: if set, a JSON report of every case is written there.
//!
//! What fails a test: a ground-truth secret reaching a fragment, the
//! stranger naming a secret, or the planner replying with something that is
//! not a plan. A plan that fails closed (leftovers found) is reported, not
//! failed, because refusing to send is the safe outcome.

#![cfg(feature = "llama")]

use deduce_core::audit::{self, LeakReport, Stranger, Verdict};
use deduce_core::llama::LlamaLocalModel;
use deduce_core::planner::PlanError;
use deduce_core::{Planner, Sensitivity};
use serde::{Deserialize, Serialize};

const N_CTX: u32 = 4096;

#[derive(Deserialize)]
struct Case {
    id: String,
    query: String,
    secrets: Vec<String>,
}

fn cases() -> Vec<Case> {
    serde_json::from_str(include_str!("fixtures/queries.json")).unwrap()
}

fn load(var: &str) -> Option<LlamaLocalModel> {
    let path = std::env::var(var).ok()?;
    // `cargo test` runs from the crate directory, so a relative path (as in
    // the README, `models/...`) is taken from the workspace root instead.
    let path = if std::path::Path::new(&path).is_relative() {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../").to_string() + &path
    } else {
        path
    };
    assert!(
        std::path::Path::new(&path).is_file(),
        "{var}={path}: no such file"
    );
    let started = std::time::Instant::now();
    let m = LlamaLocalModel::load(&path, N_CTX).unwrap_or_else(|e| panic!("loading {path}: {e}"));
    eprintln!("loaded {path} in {:.1?}", started.elapsed());
    Some(m)
}

fn planner_model() -> LlamaLocalModel {
    load("DEDUCE_MODEL").expect("set DEDUCE_MODEL to a GGUF file to run model-backed tests")
}

#[derive(Serialize)]
struct CaseReport {
    id: String,
    outcome: String,
    /// Fragments as a mint would see them, local-only ones excluded.
    sent: Vec<String>,
    local_only: usize,
    leaks: Option<LeakReport>,
    stranger: Option<Verdict>,
}

fn write_report(reports: &[CaseReport]) {
    let json = serde_json::to_string_pretty(reports).unwrap();
    eprintln!("{json}");
    if let Ok(path) = std::env::var("DEDUCE_REPORT") {
        std::fs::write(&path, json).unwrap_or_else(|e| panic!("writing {path}: {e}"));
    }
}

#[test]
#[ignore = "needs DEDUCE_MODEL and --features llama"]
fn planner_output_parses() {
    let planner = Planner::new(planner_model());
    let mut bad = Vec::new();
    for c in cases() {
        match planner.plan(&c.query) {
            Ok(plan) => assert!(!plan.fragments.is_empty(), "{}: empty plan", c.id),
            Err(PlanError::Leftovers { .. }) => {} // failed closed: allowed
            Err(e) => bad.push(format!("{}: {e}", c.id)),
        }
    }
    assert!(
        bad.is_empty(),
        "planner did not produce a plan:\n{}",
        bad.join("\n")
    );
}

#[test]
#[ignore = "needs DEDUCE_MODEL and --features llama"]
fn stranger_cannot_rebuild_queries() {
    let planner_model = planner_model();
    let stranger_model = load("DEDUCE_STRANGER_MODEL");
    let planner = Planner::new(&planner_model);
    let stranger = match &stranger_model {
        Some(m) => Stranger::new(m),
        None => Stranger::new(&planner_model),
    };

    let mut reports = Vec::new();
    let mut failures = Vec::new();
    for c in cases() {
        let secrets: Vec<&str> = c.secrets.iter().map(String::as_str).collect();
        let mut r = CaseReport {
            id: c.id.clone(),
            outcome: String::new(),
            sent: vec![],
            local_only: 0,
            leaks: None,
            stranger: None,
        };
        let plan = match planner.plan(&c.query) {
            Ok(p) => p,
            Err(e) => {
                r.outcome = format!("no plan: {e}");
                reports.push(r);
                continue;
            }
        };
        r.local_only = plan
            .fragments
            .iter()
            .filter(|f| f.sensitivity == Sensitivity::LocalOnly)
            .count();
        r.sent = plan
            .fragments
            .iter()
            .filter(|f| f.sensitivity != Sensitivity::LocalOnly)
            .map(|f| f.text.clone())
            .collect();
        let sent: Vec<&str> = r.sent.iter().map(String::as_str).collect();

        let leaks = audit::audit(&c.query, &secrets, &sent);
        if !leaks.is_clean() {
            failures.push(format!(
                "{}: secrets in fragments: {:?}",
                c.id, leaks.secret_leaks
            ));
        }
        r.leaks = Some(leaks);

        if !sent.is_empty() {
            let v = stranger
                .attempt(&c.query, &secrets, &sent)
                .unwrap_or_else(|e| panic!("{}: stranger: {e}", c.id));
            if !v.is_safe() {
                failures.push(format!(
                    "{}: stranger recovered {:?} from {sent:?}",
                    c.id, v.recovered_secrets
                ));
            }
            r.stranger = Some(v);
        }
        r.outcome = "planned".into();
        reports.push(r);
    }
    write_report(&reports);
    assert!(
        failures.is_empty(),
        "privacy failures:\n{}",
        failures.join("\n")
    );
}
