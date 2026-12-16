//! End to end against a real model instead of a fake upstream.
//!
//! A sat mint (fake Lightning) stands in for an accepted mint. The buyer pays
//! it to the deduce node for `gemma3-4b:in` / `gemma3-4b:out` units, then
//! redeems them on a chat request the node proxies to Gemma 3 4B served
//! locally by any OpenAI-compatible server. The test counts the prompt with
//! Gemma's own tokenizer (llama.cpp, same GGUF) before paying, as a client
//! would, and checks the node's charge and blinded change against the usage
//! the model reported.
//!
//! Needs a running server and the GGUF, so it is ignored by default:
//!
//!   scripts/fetch-models.sh gemma3-4b
//!   python -m llama_cpp.server --model models/gemma-3-4b-it-Q4_K_M.gguf \
//!       --model_alias gemma-3-4b-it --n_ctx 4096 --port 8080 &
//!   DEDUCE_MODEL=models/gemma-3-4b-it-Q4_K_M.gguf \
//!   DEDUCE_UPSTREAM_URL=http://127.0.0.1:8080/v1 \
//!   cargo test -p deduce-mint --features llama --release --test local_model \
//!       -- --ignored --nocapture
//!
//! `llama-server` from llama.cpp works the same way (`--alias gemma-3-4b-it`).

#![cfg(feature = "llama")]

use std::sync::Arc;

use deduce_core::llama::LlamaLocalModel;
use deduce_core::transport::Transport;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::OpenAiCompatible;
use deduce_protocol::accounting::units_for;
use deduce_protocol::{AcceptedMint, ChatMessage, Direction, ModelId, Role};
use deduce_wallet::{DEFAULT_MAX_TOKENS, ModelAccount, WalletError, http_client};

mod common;
use common::{funded_sat_wallet, start_sat_mint};

/// Small units (10 tokens each) so rounding and change are visible.
const CONFIG: &str = r#"
listen = "127.0.0.1:0"
name = "gemma test node"
[upstream]
base_url = "unused"
api_key_env = "UNUSED"
[[models]]
model = "gemma3-4b"
upstream_model = "gemma-3-4b-it"
max_output_tokens = 512
tokenizer = { kind = "hugging_face", repo = "google/gemma-3-4b-it" }
input = { tokens_per_unit = 10, price_msat = 8 }
output = { tokens_per_unit = 10, price_msat = 30 }
"#;

fn env(name: &str, default: Option<&str>) -> String {
    std::env::var(name).ok().or(default.map(str::to_string)).unwrap_or_else(|| panic!("set {name}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DEDUCE_MODEL, a local OpenAI-compatible server, and --features llama"]
async fn buy_redeem_and_change_with_gemma() {
    let gguf = env("DEDUCE_MODEL", None);
    let upstream_url = env("DEDUCE_UPSTREAM_URL", Some("http://127.0.0.1:8080/v1"));
    let tokenizer = tokio::task::spawn_blocking(move || LlamaLocalModel::load(gguf, 512).unwrap()).await.unwrap();

    // Accepted sat mint and a buyer holding 1000 sat there.
    let sat_mint = start_sat_mint().await;
    let sats = funded_sat_wallet(&sat_mint, 1000).await;

    // The deduce node, proxying to the local Gemma server.
    let mut config: MintConfig = toml::from_str(CONFIG).unwrap();
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.clone(), unit: "sat".into() }];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    config.listen = addr;
    let db = Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap());
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, db, &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury_store = Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap());
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, treasury_store, seed).unwrap());
    let upstream = Arc::new(OpenAiCompatible { client: reqwest::Client::new(), base_url: upstream_url, api_key: "none".into() });
    let router = app(config, mint, upstream, treasury.clone()).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let model = ModelId::new("gemma3-4b");
    let account = ModelAccount::open(
        &format!("http://{addr}"),
        &model,
        Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()),
        rand::random(),
        http_client(&Transport::Direct).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(account.input.unit.to_string(), "gemma3-4b:in");
    assert_eq!(account.output.unit.to_string(), "gemma3-4b:out");

    // Issuance: 10 sat at 8 msat/unit = 1250 input units; 30 sat at
    // 30 msat/unit = 1000 output units. The node holds the 40 sat.
    for (dir, sat, want) in [(Direction::Input, 10u64, 1250u64), (Direction::Output, 30, 1000)] {
        let token = sats.prepare_send(sat.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
        assert_eq!(account.buy_with_ecash(dir, &token.to_string()).await.unwrap(), want);
        assert_eq!(account.balance(dir).await.unwrap(), want);
    }
    assert_eq!(treasury.balances().await[0].1, 40);

    let mut input_bal = 1250;
    let mut output_bal = 1000;

    // The user does not know how long the reply will be, so the wallet
    // prepays an output cap per request (default 512 tokens, here 52 units),
    // the node passes it to the model as max_tokens, and unused output
    // units come back as blinded change.
    assert_eq!(account.default_max_tokens(), DEFAULT_MAX_TOKENS);
    // A cap above the node's limit is refused before anything is spent.
    let err = account.ask(vec![ChatMessage { role: Role::User, content: "hi".into() }], 1, 513).await.unwrap_err();
    assert!(matches!(err, WalletError::MaxTokens(513, 512)), "{err:?}");

    // A short answer under the default cap (most of it refunded), then one
    // cut off at a small cap (nothing refunded).
    let cases = [
        (
            vec![
                ChatMessage { role: Role::System, content: "Answer in one short sentence.".into() },
                ChatMessage { role: Role::User, content: "What does a Cashu mint do?".into() },
            ],
            account.default_max_tokens(),
        ),
        (
            vec![ChatMessage { role: Role::User, content: "Count slowly from one to one hundred in words.".into() }],
            20,
        ),
    ];
    for (i, (messages, max_tokens)) in cases.into_iter().enumerate() {
        // Client side: count the prompt with Gemma's tokenizer, pay exactly.
        let counted = tokenizer.count_chat_tokens(&messages).unwrap() as u64;
        let input_units = units_for(counted, 10).unwrap();
        let output_units = units_for(u64::from(max_tokens), 10).unwrap();

        let ans = if i == 0 {
            account.ask_default(messages, input_units).await.unwrap()
        } else {
            account.ask(messages, input_units, max_tokens).await.unwrap()
        };
        let used = ans.usage.output_tokens;
        let retokenized = tokenizer.count_tokens(&ans.content) as u64;
        println!(
            "prompt: counted {counted}, upstream {} | output: upstream {used}, re-tokenized {retokenized}, max {max_tokens} \
             | paid {input_units} in + {output_units} out, change {}\n  answer: {:?}",
            ans.usage.input_tokens, ans.change_received, ans.content
        );

        assert!(!ans.content.trim().is_empty());
        // Our tokenizer and the model server agree on the prompt, up to one
        // extra <bos>: llama-cpp-python adds BOS to a Gemma template that
        // already starts with one, and bills (and runs) both.
        let extra = ans.usage.input_tokens.checked_sub(counted).expect("server counted fewer prompt tokens");
        assert!(extra <= 1, "server counted {extra} more prompt tokens than Gemma's tokenizer");
        // Reported output matches the text it returned (re-tokenizing can
        // merge a token or two differently, nothing more).
        assert!(used <= u64::from(max_tokens));
        assert!(retokenized.abs_diff(used) <= 2, "reported {used} output tokens, text has {retokenized}");
        // Change is exactly the unused output units, and it was signed.
        let spent = units_for(used, 10).unwrap();
        assert_eq!(ans.output_paid, output_units);
        assert_eq!(ans.change_received, output_units - spent);
        if i == 0 {
            // Stopped on its own well under the cap.
            assert!(used < u64::from(max_tokens));
            assert!(ans.change_received > 0);
        }
        if i == 1 {
            // Cut off at the cap: every output unit paid was spent.
            assert_eq!(used, u64::from(max_tokens));
            assert_eq!(ans.change_received, 0);
        }

        input_bal -= input_units;
        output_bal -= spent;
        assert_eq!(account.balance(Direction::Input).await.unwrap(), input_bal);
        assert_eq!(account.balance(Direction::Output).await.unwrap(), output_bal);
    }

}
