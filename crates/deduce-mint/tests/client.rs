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
    let mut config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    config.models[0].cache = None; // bill from the upstream's report; tests/cache.rs covers caching
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.to_string(), unit: "sat".into() }];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.listen = listener.local_addr().unwrap();
    let url = format!("http://{}", config.listen);
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap()), &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), seed).unwrap());
    let router = app(config, mint, Arc::new(Fixed), treasury).await.unwrap();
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
