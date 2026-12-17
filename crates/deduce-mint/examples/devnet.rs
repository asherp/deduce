//! A throwaway deduce network on one machine, for trying a wallet (the
//! `deduce` CLI or the Android app) without real sats.
//!
//! Starts a plain sat Cashu mint with fake Lightning (standing in for an
//! accepted mint), a deduce node that accepts its ecash, and a faucet that
//! hands out that ecash:
//!
//!   cargo run -p deduce-mint --example devnet -- --listen 0.0.0.0:3338
//!
//! Then point the wallet at http://<this machine's LAN IP>:3338 and open
//! http://<same>:3338/dev/faucet?sat=100 (in the phone's browser, say) to
//! get a sat token to paste into "Buy".
//!
//! The model is fake unless DEDUCE_UPSTREAM_URL names an OpenAI-compatible
//! server (e.g. `python -m llama_cpp.server`). Both models publish cache
//! rules, so the node fetches their tokenizers from the Hugging Face hub at
//! start and bills prompts by its own count.

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::{Query, State};
use axum::routing::get;
use cdk::wallet::Wallet;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::{OpenAiCompatible, Upstream};
use deduce_protocol::{AcceptedMint, ChatMessage, Usage};

#[path = "../tests/common/mod.rs"]
mod common;

const CONFIG: &str = r#"
listen = "127.0.0.1:3338"
name = "deduce devnet"
operator = "devnet"
jurisdiction = "XX"
[upstream]
base_url = "unused"
api_key_env = "UNUSED"

[[models]]
model = "qwen3-0.6b"
upstream_model = "qwen3-0.6b"
max_output_tokens = 2048
tokenizer = { kind = "hugging_face", repo = "Qwen/Qwen3-0.6B" }
input = { msat_per_mtok = 200_000 }
output = { msat_per_mtok = 700_000 }
cache = { cached_input_ppm = 100_000, ttl_secs = 300, block_tokens = 16, min_prefix_tokens = 32 }

[[models]]
model = "gemma3-4b"
upstream_model = "gemma-3-4b-it"
max_output_tokens = 512
tokenizer = { kind = "hugging_face", repo = "unsloth/gemma-3-4b-it" }
input = { msat_per_mtok = 80_000 }
output = { msat_per_mtok = 300_000 }
cache = { cached_input_ppm = 100_000, ttl_secs = 300, block_tokens = 16, min_prefix_tokens = 32 }
"#;

/// Answers every prompt with a fixed line, so the wallet's payment and
/// change can be tried without a model.
struct Echo;

#[async_trait]
impl Upstream for Echo {
    async fn chat(&self, model: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        let last = messages.last().map(|m| m.content.as_str()).unwrap_or_default();
        let reply = format!("[devnet {model}, no real model] you said: {last}");
        let words = reply.split_whitespace().count() as u64;
        Ok((reply, Usage { input_tokens: 1, output_tokens: words.min(u64::from(max_tokens)) }))
    }
}

#[derive(serde::Deserialize)]
struct FaucetQuery {
    sat: Option<u64>,
}

async fn faucet(State(w): State<Arc<Wallet>>, Query(q): Query<FaucetQuery>) -> Result<String, (axum::http::StatusCode, String)> {
    let sat = q.sat.unwrap_or(100).clamp(1, 10_000);
    let err = |e: cdk::Error| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let have = u64::from(w.total_balance().await.map_err(err)?);
    if have < sat {
        let q = w.mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(100_000.into()), None, None).await.map_err(err)?;
        w.wait_and_mint_quote(q, Default::default(), Default::default(), std::time::Duration::from_secs(10)).await.map_err(err)?;
    }
    let token = w.prepare_send(sat.into(), Default::default()).await.map_err(err)?.confirm(None).await.map_err(err)?;
    Ok(format!("{token}\n"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let mut listen: SocketAddr = "127.0.0.1:3338".parse()?;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--listen" {
            listen = args.next().ok_or("--listen needs an address")?.parse()?;
        }
    }

    let sat_mint = common::start_sat_mint().await;
    let faucet_wallet = Arc::new(common::funded_sat_wallet(&sat_mint, 100_000).await);

    let mut config: MintConfig = toml::from_str(CONFIG)?;
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.clone(), unit: "sat".into() }];
    config.listen = listen;
    let upstream: Arc<dyn Upstream> = match std::env::var("DEDUCE_UPSTREAM_URL") {
        Ok(base_url) => Arc::new(OpenAiCompatible { client: reqwest::Client::new(), base_url, api_key: "none".into() }),
        Err(_) => Arc::new(Echo),
    };
    let db = Arc::new(cdk_sqlite::mint::memory::empty().await?);
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, db, &seed, Payments::AcceptedEcash).await?;
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, Arc::new(cdk_sqlite::wallet::memory::empty().await?), seed)?);
    let router = app(config, mint, upstream, treasury)
        .await?
        .merge(axum::Router::new().route("/dev/faucet", get(faucet)).with_state(faucet_wallet));

    println!("deduce devnet node:  http://{listen}");
    println!("accepted sat mint:   {sat_mint} (fake Lightning)");
    println!("sat faucet:          http://{listen}/dev/faucet?sat=100");
    axum::serve(tokio::net::TcpListener::bind(listen).await?, router).await?;
    Ok(())
}
