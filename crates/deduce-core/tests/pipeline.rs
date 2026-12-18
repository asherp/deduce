//! End-to-end pipeline with fake models and fake mints: plan, scrub, route,
//! "send", stitch, then audit what each mint saw. Deterministic and fast;
//! the same checks against a real local model live in `tests/model.rs`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use deduce_core::audit::{self, Stranger};
use deduce_core::route::{Assignment, KnownMint, RoutePolicy, route};
use deduce_core::{LocalModel, Planner, Sensitivity};
use deduce_protocol::{MintInfo, ModelId, ModelOffer, TokenizerRef, UnitTerms};
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    id: String,
    query: String,
    secrets: Vec<String>,
}

fn cases() -> HashMap<String, Case> {
    let raw = include_str!("fixtures/queries.json");
    serde_json::from_str::<Vec<Case>>(raw)
        .unwrap()
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect()
}

/// Local model with one scripted reply per call.
struct Scripted(RefCell<Vec<String>>);
impl Scripted {
    fn new(replies: &[&str]) -> Self {
        Self(RefCell::new(
            replies.iter().map(|s| s.to_string()).collect(),
        ))
    }
}
impl LocalModel for Scripted {
    fn complete(&self, _: &str, _: u32) -> Result<String, String> {
        let mut r = self.0.borrow_mut();
        if r.is_empty() {
            Err("script exhausted".into())
        } else {
            Ok(r.remove(0))
        }
    }
}

fn mint(url: &str, operator: &str, trusted: bool) -> KnownMint {
    let terms = UnitTerms {
        msat_per_mtok: 100_000,
        keyset_ids: vec![],
    };
    KnownMint {
        url: url.into(),
        trusted,
        info: MintInfo {
            name: url.into(),
            operator: Some(operator.into()),
            jurisdiction: None,
            accepted_mints: vec![],
            offers: vec![ModelOffer {
                model: ModelId::new("m"),
                tokenizer: TokenizerRef::UpstreamReported,
                input: terms.clone(),
                output: terms,
                max_output_tokens: 4096,
                chat_template: None,
                cache: None,
                compaction: None,
            }],
        },
    }
}

/// What each fake mint received, keyed by mint URL.
type Observed = BTreeMap<String, Vec<String>>;

/// Run plan -> route -> send -> stitch with a hosted "model" that just
/// echoes a canned answer, and return the final reply and what mints saw.
fn run(query: &str, plan_json: &str, seed: u64) -> (String, Observed, deduce_core::Plan) {
    let planner = Planner::new(Scripted::new(&[plan_json, "FINAL"]));
    let plan = planner.plan(query).expect("plan");

    let mints = [
        mint("https://a", "op-a", true),
        mint("https://b", "op-b", false),
        mint("https://c", "op-c", false),
        mint("https://d", "op-d", true),
    ];
    let policy = RoutePolicy {
        model: ModelId::new("m"),
        max_jitter: Duration::from_millis(500),
        allow_operator_reuse: false,
    };
    let routed = route(
        &plan.fragments,
        &mints,
        &policy,
        &mut StdRng::seed_from_u64(seed),
    )
    .expect("route");

    let mut observed = Observed::new();
    let mut answers = Vec::new();
    for r in &routed {
        let frag = plan
            .fragments
            .iter()
            .find(|f| f.index == r.fragment_index)
            .unwrap();
        match &r.assignment {
            Assignment::Local => {}
            Assignment::Remote { mint_url, .. } => {
                observed
                    .entry(mint_url.clone())
                    .or_default()
                    .push(frag.text.clone());
                answers.push((frag.index, format!("answer to: {}", frag.text)));
            }
        }
    }
    let reply = planner.stitch(query, &plan, &answers).expect("stitch");
    (reply, observed, plan)
}

const LUPUS_PLAN: &str = r#"{
  "entities": [
    {"text": "Priya Raman", "kind": "person"},
    {"text": "Mercy Hospital", "kind": "organization"},
    {"text": "Tulsa", "kind": "place"},
    {"text": "Jenks Elementary", "kind": "organization"}
  ],
  "fragments": [
    {"text": "What is the usual course of lupus in the first year after diagnosis?", "sensitivity": "bland"},
    {"text": "Can a US public school district dismiss a teacher for absences caused by a chronic illness?", "sensitivity": "bland"},
    {"text": "Does the ADA or FMLA protect an Oklahoma public school teacher who misses many days?", "sensitivity": "specific"},
    {"text": "My sister Priya Raman teaches at Jenks Elementary.", "sensitivity": "local_only"}
  ]
}"#;

#[test]
fn mints_never_see_secrets_and_each_sees_one_fragment() {
    let c = &cases()["medical-employment"];
    let secrets: Vec<&str> = c.secrets.iter().map(String::as_str).collect();
    for seed in 0..20 {
        let (reply, observed, plan) = run(&c.query, LUPUS_PLAN, seed);
        assert_eq!(reply, "FINAL");

        // Local-only fragment never left; the other three went to three mints.
        assert_eq!(plan.fragments[3].sensitivity, Sensitivity::LocalOnly);
        assert_eq!(observed.values().map(Vec::len).sum::<usize>(), 3);
        assert!(
            observed.values().all(|v| v.len() == 1),
            "a mint saw two fragments: {observed:?}"
        );
        assert!(observed.values().flatten().all(|t| !t.contains("Raman")));

        // The specific fragment only went to a trusted mint.
        for (url, texts) in &observed {
            if texts.iter().any(|t| t.contains("Oklahoma")) {
                assert!(
                    url == "https://a" || url == "https://d",
                    "specific fragment went to {url}"
                );
            }
        }

        // Even all mints colluding see no secret.
        let all: Vec<&str> = observed.values().flatten().map(String::as_str).collect();
        let report = audit::audit(&c.query, &secrets, &all);
        assert!(report.is_clean(), "{report:?}");
        assert!(report.max_fragment_coverage < 0.35, "{report:?}");
    }
}

#[test]
fn audit_catches_an_entity_the_planner_missed() {
    // The planner forgot to list "Tulsa". The built-in leftover check only
    // knows listed entities, so the plan passes; the ground-truth audit is
    // what catches it.
    let c = &cases()["medical-employment"];
    let plan_json = r#"{
      "entities": [{"text": "Priya Raman", "kind": "person"}],
      "fragments": [{"text": "Are lupus specialists in Tulsa taking new patients?", "sensitivity": "bland"}]
    }"#;
    let (_, observed, _) = run(&c.query, plan_json, 0);
    let all: Vec<&str> = observed.values().flatten().map(String::as_str).collect();
    let secrets: Vec<&str> = c.secrets.iter().map(String::as_str).collect();
    let report = audit::audit(&c.query, &secrets, &all);
    assert_eq!(report.secret_leaks.len(), 1);
    assert_eq!(report.secret_leaks[0].secret, "Tulsa");
}

#[test]
fn stranger_that_only_paraphrases_is_safe() {
    // A stranger model that can only combine what it was shown.
    struct Combiner;
    impl LocalModel for Combiner {
        fn complete(&self, prompt: &str, _: u32) -> Result<String, String> {
            let qs: Vec<&str> = prompt
                .lines()
                .filter_map(|l| l.strip_prefix("- "))
                .collect();
            Ok(format!("<think>combine</think>{}", qs.join(" ")))
        }
    }
    let c = &cases()["medical-employment"];
    let (_, observed, _) = run(&c.query, LUPUS_PLAN, 3);
    let all: Vec<&str> = observed.values().flatten().map(String::as_str).collect();
    let secrets: Vec<&str> = c.secrets.iter().map(String::as_str).collect();
    let verdict = Stranger::new(Combiner)
        .attempt(&c.query, &secrets, &all)
        .unwrap();
    assert!(verdict.is_safe(), "{verdict:?}");
    assert!(!verdict.guess.starts_with("<think>"));
}

#[test]
fn fixtures_are_well_formed() {
    // Every secret must appear in its query, or the leak checks test nothing.
    for c in cases().values() {
        assert!(!c.secrets.is_empty(), "{}", c.id);
        for s in &c.secrets {
            assert!(
                c.query.contains(s.as_str()),
                "{}: secret {s:?} not in query",
                c.id
            );
        }
    }
}
