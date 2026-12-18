//! The wallet app core (`deduce-client`, used by the CLI and the Android
//! app) against a real node: buy with accepted ecash, balances, ask with
//! change, refusals, and moving units between two wallets.

use std::sync::Arc;

use async_trait::async_trait;
use deduce_client::Client;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::Upstream;
use deduce_protocol::{AcceptedMint, ChatMessage, Direction, ModelId, Usage};

mod common;
use common::{funded_sat_wallet, start_sat_mint};

struct Fixed;

#[async_trait]
impl Upstream for Fixed {
    async fn chat(&self, _: &str, _: &[ChatMessage], _: u32) -> Result<(String, Usage), String> {
        Ok(("42".into(), Usage { input_tokens: 20, output_tokens: 30 }))
    }
}

async fn node(sat_mint: &str) -> String {
    node_with(sat_mint, Arc::new(Fixed), false).await
}

async fn node_with(sat_mint: &str, upstream: Arc<dyn Upstream>, upstream_counts: bool) -> String {
    let mut config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    config.models[0].cache = None; // bill from the upstream's report; tests/cache.rs covers caching
    if upstream_counts {
        // The wallet estimates instead of fetching a tokenizer.
        config.models[0].tokenizer = deduce_protocol::TokenizerRef::UpstreamReported;
    }
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.to_string(), unit: "sat".into() }];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.listen = listener.local_addr().unwrap();
    let url = format!("http://{}", config.listen);
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap()), &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), seed).unwrap());
    let router = app(config, mint, upstream, treasury).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("deduce-client-{name}-{}-{}", std::process::id(), rand::random::<u32>()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn app_core_buys_asks_and_moves_units() {
    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 1000).await;
    let url = node(&sat_mint).await;
    let model = ModelId::new("qwen3-32b");

    let dir = tmp("a");
    let c = Client::open(&dir, &url).await.unwrap();
    assert_eq!(c.info().await.unwrap().offers[0].model, model);

    // Example prices: 200 / 700 sat per million tokens.
    let t = sats.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    assert_eq!(c.buy(&model, Direction::Input, &t.to_string()).await.unwrap(), 5_000);
    let t = sats.prepare_send(7.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    assert_eq!(c.buy(&model, Direction::Output, &t.to_string()).await.unwrap(), 10_000);
    let b = &c.balances().await.unwrap()[0];
    assert_eq!((b.input, b.output), (5_000, 10_000));

    // Output cap above the mint's limit is refused before anything is spent.
    let err = c.ask(&model, Client::messages(None, "q"), Some(100_000), Some(20)).await.unwrap_err();
    assert!(err.to_string().contains("above the mint's limit"), "{err}");

    // 20 prompt tokens paid, 100 output prepaid, 30 used, 70 back.
    let r = c.ask(&model, Client::messages(Some("be brief"), "q"), Some(100), Some(20)).await.unwrap();
    assert_eq!(r.content, "42");
    assert_eq!((r.input_paid, r.output_paid, r.change), (20, 100, 70));
    let b = &c.balances().await.unwrap()[0];
    assert_eq!((b.input, b.output), (4_980, 9_970));

    // Ecash from a mint this node does not list is refused before it is sent.
    let other = start_sat_mint().await;
    let foreign = funded_sat_wallet(&other, 10).await.prepare_send(5.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    let err = c.buy(&model, Direction::Input, &foreign.to_string()).await.unwrap_err();
    assert!(err.to_string().contains("does not accept"), "{err}");

    // Move 500 output units to a second wallet (e.g. phone to laptop).
    let token = c.send_units(&model, Direction::Output, 500).await.unwrap();
    let c2 = Client::open(tmp("b"), &url).await.unwrap();
    assert_eq!(c2.receive_units(&token).await.unwrap(), (model.clone(), Direction::Output, 500));
    assert!(c2.receive_units(&token).await.is_err(), "spent token accepted twice");
    assert_eq!(c2.balances().await.unwrap()[0].output, 500);

    // A cap the wallet cannot cover is refused locally, before paying.
    let err = c2.ask(&model, Client::messages(None, "q"), Some(1000), Some(0)).await.unwrap_err();
    assert!(err.to_string().contains("wallet has 500"), "{err}");

    // Reopening the same directory keeps seed and units.
    drop(c);
    let again = Client::open(&dir, &url).await.unwrap();
    let b = &again.balances().await.unwrap()[0];
    assert_eq!((b.input, b.output), (4_980, 9_470));
}

/// Remembers every message the mint forwarded upstream.
#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl Upstream for Recording {
    async fn chat(&self, _: &str, messages: &[ChatMessage], _: u32) -> Result<(String, Usage), String> {
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        self.0.lock().unwrap().push(text);
        Ok(("[PERSON_1] can keep it only for damage beyond normal wear.".into(), Usage { input_tokens: 20, output_tokens: 12 }))
    }
}

/// Stands in for the model on the phone: a fixed plan, then local answers
/// and a stitch that echo what they were given.
#[derive(Default)]
struct PhoneModel(std::sync::Mutex<Vec<String>>);

impl deduce_core::LocalModel for PhoneModel {
    fn complete(&self, prompt: &str, _: u32) -> Result<String, String> {
        self.0.lock().unwrap().push(prompt.to_owned());
        if prompt.contains("You split a private question") {
            return Ok(r#"{"entities":[{"text":"Greg Hall","kind":"person"},{"text":"Boise","kind":"place"}],
                "fragments":[{"text":"When may a landlord like Greg Hall keep a deposit?","sensitivity":"bland","max_tokens":64},
                             {"text":"What are deposit rules in Boise?","sensitivity":"specific","max_tokens":64},
                             {"text":"Was Greg Hall right to keep mine?","sensitivity":"local_only","max_tokens":64}]}"#
                .into());
        }
        if prompt.starts_with("Answer the question using the notes") {
            return Ok(format!("stitched from {} notes", prompt.matches("- Q:").count()));
        }
        Ok("answered on the phone".into())
    }
}

#[tokio::test]
async fn split_ask_keeps_names_on_the_phone() {
    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 1000).await;
    let upstream = Arc::new(Recording::default());
    let url = node_with(&sat_mint, upstream.clone(), true).await;
    let model = ModelId::new("qwen3-32b");
    let c = Client::open(tmp("split"), &url).await.unwrap();
    for (dir, sat) in [(Direction::Input, 1), (Direction::Output, 7)] {
        let t = sats.prepare_send(sat.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
        c.buy(&model, dir, &t.to_string()).await.unwrap();
    }

    let phone = Arc::new(PhoneModel::default());
    let query = "My landlord Greg Hall in Boise kept my deposit. Can he?";
    let opts = deduce_client::SplitOptions { max_jitter: std::time::Duration::ZERO, ..Default::default() };
    let r = c.ask_split(phone.clone(), &model, query, opts).await.unwrap();

    // Only the bland fragment went out, scrubbed; specific and local_only stayed.
    let seen = upstream.0.lock().unwrap().clone();
    assert_eq!(seen, ["When may a landlord like [PERSON_1] keep a deposit?"]);
    assert!(seen.iter().all(|s| !s.contains("Greg") && !s.contains("Boise")));
    assert_eq!(r.fragments.len(), 3);
    let sent: Vec<_> = r.fragments.iter().filter(|f| !f.on_phone).collect();
    assert_eq!(sent.len(), 1);
    let bill = sent[0].reply.as_ref().unwrap();
    assert_eq!((bill.output_paid, bill.change), (64, 52));
    assert_eq!(r.content, "stitched from 3 notes");

    // The stitcher saw the mint's answer with the real name put back.
    let prompts = phone.0.lock().unwrap().clone();
    let stitch = prompts.last().unwrap();
    assert!(stitch.contains("Greg Hall can keep it only for damage"), "{stitch}");
    // Fragments answered on the phone got the real text.
    assert!(prompts.iter().any(|p| p == "What are deposit rules in Boise?"));

    // Trusting the mint sends the specific fragment too.
    let opts = deduce_client::SplitOptions { max_jitter: std::time::Duration::ZERO, trust_specific: true, ..Default::default() };
    let r = c.ask_split(phone, &model, query, opts).await.unwrap();
    assert_eq!(r.fragments.iter().filter(|f| !f.on_phone).count(), 2);
    assert!(upstream.0.lock().unwrap().contains(&"What are deposit rules in [PLACE_1]?".to_string()));

    // Not enough output units for every fragment: refused before any is sent.
    let before = upstream.0.lock().unwrap().len();
    let poor = Client::open(tmp("split-poor"), &url).await.unwrap();
    let err = poor.ask_split(Arc::new(PhoneModel::default()), &model, query, Default::default()).await.unwrap_err();
    assert!(err.to_string().contains("wallet has 0 and 0"), "{err}");
    assert_eq!(upstream.0.lock().unwrap().len(), before);
}
