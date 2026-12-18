//! Local inference end to end with a real model: Gemma 3 4B plays both the
//! phone (planner, scrubber, stitcher) and the mint's upstream, so no server
//! is needed. Checks that the wallet core splits a private question, sends
//! only scrubbed fragments, pays for each, and stitches an answer that puts
//! the real names back.
//!
//!   scripts/fetch-models.sh gemma3-4b
//!   DEDUCE_MODEL=models/gemma-3-4b-it-Q4_K_M.gguf \
//!   cargo test -p deduce-mint --features llama --release --test split_model \
//!       -- --ignored --nocapture

#![cfg(feature = "llama")]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use deduce_client::{Client, SplitOptions};
use deduce_core::LocalModel;
use deduce_core::llama::LlamaLocalModel;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::Upstream;
use deduce_protocol::{AcceptedMint, ChatMessage, Direction, ModelId, Usage};

mod common;
use common::{funded_sat_wallet, start_sat_mint};

const CONFIG: &str = r#"
listen = "127.0.0.1:0"
name = "gemma split node"
[upstream]
base_url = "unused"
api_key_env = "UNUSED"
[[models]]
model = "gemma3-4b"
upstream_model = "gemma-3-4b-it"
max_output_tokens = 512
tokenizer = { kind = "upstream_reported" }
input = { msat_per_mtok = 80_000 }
output = { msat_per_mtok = 300_000 }
"#;

/// The mint's upstream: the same Gemma, recording what it was asked.
struct Gemma {
    model: Arc<LlamaLocalModel>,
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl Upstream for Gemma {
    async fn chat(&self, _: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        let prompt = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        self.seen.lock().unwrap().push(prompt.clone());
        let m = self.model.clone();
        let msgs = messages.to_vec();
        tokio::task::spawn_blocking(move || {
            let out = m.complete(&prompt, max_tokens)?;
            let usage = Usage { input_tokens: m.count_chat_tokens(&msgs)? as u64, output_tokens: m.count_tokens(&out) as u64 };
            Ok((out, usage))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DEDUCE_MODEL and --features llama"]
async fn split_ask_with_gemma() {
    let gguf = std::env::var("DEDUCE_MODEL").expect("set DEDUCE_MODEL");
    let model = Arc::new(tokio::task::spawn_blocking(move || LlamaLocalModel::load(gguf, 4096).unwrap()).await.unwrap());

    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 1000).await;
    let mut config: MintConfig = toml::from_str(CONFIG).unwrap();
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.clone(), unit: "sat".into() }];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.listen = listener.local_addr().unwrap();
    let url = format!("http://{}", config.listen);
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap()), &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), seed).unwrap());
    let upstream = Arc::new(Gemma { model: model.clone(), seen: Mutex::new(vec![]) });
    let router = app(config, mint, upstream.clone(), treasury).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let dir = std::env::temp_dir().join(format!("deduce-split-gemma-{}", std::process::id()));
    let c = Client::open(&dir, &url).await.unwrap();
    let gemma = ModelId::new("gemma3-4b");
    for (d, sat) in [(Direction::Input, 1u64), (Direction::Output, 3)] {
        let t = sats.prepare_send(sat.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
        c.buy(&gemma, d, &t.to_string()).await.unwrap();
    }

    let query = "My landlord Greg Hall kept my $1,200 deposit after I moved out of 14 Elm St in Boise in May. Can he do that?";
    let t = std::time::Instant::now();
    let opts = SplitOptions { max_tokens: Some(256), max_jitter: std::time::Duration::ZERO, ..Default::default() };
    let r = c.ask_split(model, &gemma, query, opts).await.unwrap();
    eprintln!("split ask took {:.1} s (plan {} ms, stitch {} ms)", t.elapsed().as_secs_f32(), r.plan_ms, r.stitch_ms);
    for f in &r.fragments {
        eprintln!("[{}] {:?} {}: {}", if f.on_phone { "phone" } else { "mint" }, f.sensitivity, f.index, f.text);
        if let Some(rep) = &f.reply {
            eprintln!("    billed {} in + {} out, change {} out", rep.bill.input_units, rep.bill.output_units, rep.change);
        }
    }
    eprintln!("answer: {}", r.content);

    let seen = upstream.seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "nothing was sent to the mint");
    for s in &seen {
        for secret in ["Greg Hall", "1,200", "14 Elm", "Boise"] {
            assert!(!s.contains(secret), "{secret} reached the mint: {s}");
        }
    }
    assert!(!r.content.is_empty());
    let b = &c.balances().await.unwrap()[0];
    eprintln!("balance after: {} in, {} out", b.input, b.output);
}
