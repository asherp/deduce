//! End to end on one machine: a CDK mint with fake Lightning, the deduce
//! API on the same port, a fake upstream model, and the client wallet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use deduce_core::transport::Transport;
use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::upstream::Upstream;
use deduce_protocol::{ChatMessage, Direction, ModelId, Role, Usage};
use deduce_wallet::{ModelAccount, WalletError, http_client};

struct FakeUpstream {
    usage: Usage,
    fail: AtomicBool,
    seen: Mutex<Vec<(String, u32)>>,
}

#[async_trait]
impl Upstream for FakeUpstream {
    async fn chat(&self, model: &str, _: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("upstream down".into());
        }
        self.seen.lock().unwrap().push((model.into(), max_tokens));
        Ok(("42".into(), self.usage))
    }
}

struct Harness {
    account: ModelAccount,
    upstream: Arc<FakeUpstream>,
}

async fn start(usage: Usage) -> Harness {
    let mut config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    config.listen = addr;

    let db = Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap());
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, db, &seed, Payments::Fake).await.unwrap();
    let upstream = Arc::new(FakeUpstream { usage, fail: AtomicBool::new(false), seen: Mutex::default() });
    let router = app(config, mint, upstream.clone()).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let store = Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap());
    let account = ModelAccount::open(
        &format!("http://{addr}"),
        &ModelId::new("qwen3-32b"),
        store,
        rand::random(),
        http_client(&Transport::Direct).unwrap(),
    )
    .await
    .unwrap();
    Harness { account, upstream }
}

async fn buy(a: &ModelAccount, dir: Direction, units: u64) {
    let q = a.quote(dir, units).await.unwrap();
    assert_eq!(a.claim(dir, q, Duration::from_secs(10)).await.unwrap(), units);
}

fn msg() -> Vec<ChatMessage> {
    vec![ChatMessage { role: Role::User, content: "what is 6*7".into() }]
}

#[tokio::test]
async fn pay_proxy_and_change() {
    // Example config: 100 tokens per unit for input and output.
    let h = start(Usage { input_tokens: 150, output_tokens: 120 }).await;
    buy(&h.account, Direction::Input, 10).await;
    buy(&h.account, Direction::Output, 20).await;

    // 150 prompt tokens -> 2 input units; max_tokens 400 -> 4 output units.
    let ans = h.account.ask(msg(), 2, 400).await.unwrap();
    assert_eq!(ans.content, "42");
    assert_eq!(ans.output_paid, 4);
    // 120 output tokens used -> 2 units spent, 2 back as change.
    assert_eq!(ans.change_received, 2);
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 8);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 18);
    assert_eq!(h.upstream.seen.lock().unwrap()[0], ("qwen/qwen3-32b".to_string(), 400));

    // Change proofs are real: they can pay for the next request.
    let ans = h.account.ask(msg(), 2, 1800).await.unwrap();
    assert_eq!(ans.output_paid, 18);
    assert_eq!(ans.change_received, 16);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 16);
}

#[tokio::test]
async fn upstream_failure_returns_tokens() {
    let h = start(Usage { input_tokens: 10, output_tokens: 10 }).await;
    buy(&h.account, Direction::Input, 5).await;
    buy(&h.account, Direction::Output, 5).await;
    h.upstream.fail.store(true, Ordering::SeqCst);

    let err = h.account.ask(msg(), 1, 300).await.unwrap_err();
    assert!(matches!(err, WalletError::Refused { status: 502, .. }), "{err:?}");
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 5);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 5);
}

#[tokio::test]
async fn underpaid_input_keeps_tokens_and_withholds_answer() {
    let h = start(Usage { input_tokens: 250, output_tokens: 10 }).await;
    buy(&h.account, Direction::Input, 5).await;
    buy(&h.account, Direction::Output, 5).await;

    let err = h.account.ask(msg(), 2, 300).await.unwrap_err();
    assert!(matches!(err, WalletError::Refused { status: 402, .. }), "{err:?}");
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 3);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 2);
}

#[tokio::test]
async fn spent_token_cannot_be_reused() {
    let h = start(Usage { input_tokens: 10, output_tokens: 10 }).await;
    buy(&h.account, Direction::Input, 2).await;
    buy(&h.account, Direction::Output, 2).await;
    let input = h.account.input.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap().to_string();
    let output = h.account.output.prepare_send(1.into(), Default::default()).await.unwrap().confirm(None).await.unwrap().to_string();

    let req = deduce_protocol::RedeemRequest {
        model: ModelId::new("qwen3-32b"),
        messages: msg(),
        input_token: input,
        output_token: output,
        max_tokens: 100,
        change_outputs: vec![],
    };
    let url = format!("{}{}/chat", h.account.mint_url, deduce_protocol::API_PREFIX);
    let http = reqwest::Client::new();
    assert!(http.post(&url).json(&req).send().await.unwrap().status().is_success());
    let second = http.post(&url).json(&req).send().await.unwrap();
    assert_eq!(second.status().as_u16(), 402);
}
