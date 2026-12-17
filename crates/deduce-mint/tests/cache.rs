//! Cache-aware billing end to end: the node counts prompts with a public
//! tokenizer and bills cached prefixes at the published rate; the wallet
//! app core predicts the same bill, gets the discount back as input change,
//! and flags a bill that breaks the rule.

use std::sync::Arc;

use async_trait::async_trait;
use deduce_billing::testing;
use deduce_client::Client;
use deduce_mint::AppState;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app_with_state, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::Upstream;
use deduce_protocol::{AcceptedMint, CacheRules, ChatMessage, CountedBy, Direction, ModelId, Role, Usage};

mod common;
use common::{funded_sat_wallet, start_sat_mint};

/// Replies "42 42" and reports 2 output tokens; its input count is
/// deliberately wrong, since a counting mint bills its own count.
struct Fixed;

#[async_trait]
impl Upstream for Fixed {
    async fn chat(&self, _: &str, _: &[ChatMessage], _: u32) -> Result<(String, Usage), String> {
        Ok(("42 42".into(), Usage { input_tokens: 999, output_tokens: 2 }))
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("deduce-cache-{name}-{}-{}", std::process::id(), rand::random::<u32>()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

const REPO: &str = "test/tiny";

async fn node(sat_mint: &str) -> (String, Arc<AppState>) {
    let mut config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.to_string(), unit: "sat".into() }];
    let tok_dir = tmp("mint-tok");
    testing::write_files(&tok_dir).unwrap();
    let m = &mut config.models[0];
    m.tokenizer = deduce_protocol::TokenizerRef::HuggingFace { repo: REPO.into(), revision: None };
    m.tokenizer_dir = Some(tok_dir.to_string_lossy().into());
    m.cache = Some(CacheRules { cached_input_ppm: 100_000, ttl_secs: 300, block_tokens: 4, min_prefix_tokens: 8 });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.listen = listener.local_addr().unwrap();
    let url = format!("http://{}", config.listen);
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap()), &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), seed).unwrap());
    let (router, state) = app_with_state(config, mint, Arc::new(Fixed), treasury).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state)
}

/// A wallet directory with the test tokenizer already in its cache, as if
/// fetched from the hub.
fn wallet_dir(name: &str) -> std::path::PathBuf {
    let dir = tmp(name);
    let tok = dir.join("tokenizers").join("test_tiny@main");
    testing::write_files(&tok).unwrap();
    std::fs::write(tok.join("chat_template.jinja.missing"), b"").unwrap();
    dir
}

fn msg(role: Role, s: &str) -> ChatMessage {
    ChatMessage { role, content: s.into() }
}

#[tokio::test]
async fn cached_history_is_discounted_checked_and_cheating_flagged() {
    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 1000).await;
    let (url, state) = node(&sat_mint).await;
    let model = ModelId::new("qwen3-32b");

    let c = Client::open(wallet_dir("w"), &url).await.unwrap();
    let offer = c.info().await.unwrap().offers[0].clone();
    assert!(offer.cache.is_some());
    assert!(offer.chat_template.as_deref().unwrap().contains("add_generation_prompt"), "mint publishes its template");
    for dir in [Direction::Input, Direction::Output] {
        let t = sats.prepare_send(2.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
        c.buy(&model, dir, &t.to_string()).await.unwrap();
    }
    let start_in = c.balances().await.unwrap()[0].input;

    // Turn 1: nothing cached. <s> system : a b c d e f end user : g h end assistant : = 17 tokens.
    let turn1 = vec![msg(Role::System, "a b c d e f"), msg(Role::User, "g h")];
    let n = c.count_prompt(&model, &turn1).await.unwrap();
    assert_eq!((n.tokens, n.exact, n.cached, n.input_units), (17, true, 0, 17));
    let r = c.ask(&model, turn1.clone(), Some(64), None).await.unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.bill.counted_by, CountedBy::Tokenizer);
    assert_eq!((r.bill.prompt_tokens, r.bill.cached_tokens, r.bill.input_units, r.input_change), (17, 0, 17, 0));
    assert_eq!((r.bill.output_units, r.change), (2, 62));

    // Turn 2 resends the history with the reply. The finished first turn
    // (20 tokens, 5 blocks) is cached: 20 at 10% = 2 units, plus 6 uncached.
    let mut turn2 = turn1.clone();
    turn2.push(msg(Role::Assistant, "42 42"));
    turn2.push(msg(Role::User, "a"));
    let n = c.count_prompt(&model, &turn2).await.unwrap();
    assert_eq!((n.tokens, n.cached, n.input_units), (26, 20, 8));
    let r = c.ask(&model, turn2.clone(), Some(64), None).await.unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!((r.bill.cached_tokens, r.bill.input_units, r.input_paid, r.input_change), (20, 8, 26, 18));
    assert_eq!(c.balances().await.unwrap()[0].input, start_in - 17 - 8);

    // A second wallet sending the same opening gets the discount from the
    // first wallet's traffic: more cached than it could predict is fine.
    let c2 = Client::open(wallet_dir("w2"), &url).await.unwrap();
    let t = sats.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    c2.buy(&model, Direction::Input, &t.to_string()).await.unwrap();
    let t = sats.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    c2.buy(&model, Direction::Output, &t.to_string()).await.unwrap();
    assert_eq!(c2.count_prompt(&model, &turn2).await.unwrap().cached, 0);
    let r = c2.ask(&model, turn2.clone(), Some(64), None).await.unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.bill.cached_tokens, 24);

    // The mint "forgets" (an early eviction it should have absorbed) and
    // bills the cached prefix at full price: the wallet flags it.
    state.prefix_logs.lock().unwrap().clear();
    let r = c.ask(&model, turn2.clone(), Some(64), None).await.unwrap();
    assert_eq!(r.bill.cached_tokens, 0);
    assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    assert!(r.problems[0].contains("within the cache TTL"), "{}", r.problems[0]);
    let flags = c.billing_flags(false).await;
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].model, model);
    assert!(c2.billing_flags(true).await.is_empty());
}

#[tokio::test]
async fn underpaid_prompt_is_refused_before_anything_is_spent() {
    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 100).await;
    let (url, _) = node(&sat_mint).await;
    let model = ModelId::new("qwen3-32b");
    let c = Client::open(wallet_dir("u"), &url).await.unwrap();
    for dir in [Direction::Input, Direction::Output] {
        let t = sats.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
        c.buy(&model, dir, &t.to_string()).await.unwrap();
    }
    let before = c.balances().await.unwrap()[0].clone();
    // 17 tokens needed, 5 paid by hand.
    let msgs = vec![msg(Role::System, "a b c d e f"), msg(Role::User, "g h")];
    let err = c.ask(&model, msgs, Some(16), Some(5)).await.unwrap_err();
    assert!(err.to_string().contains("402"), "{err}");
    assert_eq!(c.balances().await.unwrap()[0], before);
}
