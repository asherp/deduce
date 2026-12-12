//! End to end on one machine. An ordinary sat Cashu mint (fake Lightning)
//! stands in for a mint like the ones Routstr providers accept. The deduce
//! node lists it as accepted, sells inference units for its ecash, and
//! proxies to a fake upstream model.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use deduce_core::transport::Transport;
use deduce_mint::config::MintConfig;
use cdk::nuts::CurrencyUnit;
use cdk::wallet::Wallet;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::treasury::EcashTreasury;
use deduce_mint::upstream::Upstream;
use deduce_protocol::AcceptedMint;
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
    /// The buyer's sat wallet at the accepted mint.
    sats: Wallet,
    treasury: Arc<EcashTreasury>,
}

/// A plain sat mint with fake Lightning, serving on a random port.
async fn start_sat_mint() -> String {
    use std::collections::{HashMap, HashSet};

    use cdk::mint::{MintBuilder, MintMeltLimits};
    use cdk_common::common::FeeReserve;
    use cdk_common::nut00::KnownMethod;
    use cdk_common::nuts::PaymentMethod;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let db = Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap());
    let fee = FeeReserve { min_fee_reserve: 1.into(), percent_fee_reserve: 1.0 };
    let ln = cdk_fake_wallet::FakeWallet::new(fee, HashMap::default(), HashSet::default(), 0, CurrencyUnit::Sat);
    let mut b = MintBuilder::new(db.clone()).with_name("sat mint".into()).with_urls(vec![url.clone()]);
    b.add_payment_processor(CurrencyUnit::Sat, PaymentMethod::Known(KnownMethod::Bolt11), MintMeltLimits::new(1, 1_000_000), Arc::new(ln))
        .await
        .unwrap();
    let seed: [u8; 64] = rand::random();
    let mint = Arc::new(b.build_with_seed(db, &seed).await.unwrap());
    mint.start().await.unwrap();
    let router = cdk_axum::create_mint_router(mint, vec!["bolt11".into()]).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

async fn start(usage: Usage) -> Harness {
    let sat_mint = start_sat_mint().await;

    let mut config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    config.accepted_mints = vec![AcceptedMint { url: sat_mint.clone(), unit: "sat".into() }];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    config.listen = addr;

    let db = Arc::new(cdk_sqlite::mint::memory::empty().await.unwrap());
    let seed: [u8; 64] = rand::random();
    let mint = build_mint(&config, db, &seed, Payments::AcceptedEcash).await.unwrap();
    let treasury_store = Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap());
    let treasury = Arc::new(EcashTreasury::new(&config.accepted_mints, treasury_store, seed).unwrap());
    let upstream = Arc::new(FakeUpstream { usage, fail: AtomicBool::new(false), seen: Mutex::default() });
    let router = app(config, mint, upstream.clone(), treasury.clone()).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // Buyer gets 1000 sat of ecash at the accepted mint.
    let sats = Wallet::new(&sat_mint, CurrencyUnit::Sat, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), rand::random(), None).unwrap();
    let q = sats.mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(1000.into()), None, None).await.unwrap();
    sats.wait_and_mint_quote(q, Default::default(), Default::default(), Duration::from_secs(10)).await.unwrap();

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
    Harness { account, upstream, sats, treasury }
}

/// Pay sats from the accepted mint for exactly `units`.
async fn buy(h: &Harness, dir: Direction, units: u64) {
    let price = h.account.offer.terms(dir).price_msat;
    let sat = (units * price).div_ceil(1000);
    let token = h.sats.prepare_send(sat.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    let got = h.account.buy_with_ecash(dir, &token.to_string()).await.unwrap();
    assert!(got >= units, "bought {got}, wanted {units}");
    let have = h.account.balance(dir).await.unwrap();
    // Burn any rounding surplus so tests can count exactly.
    if have > units {
        h.account.wallet_for_tests(dir).prepare_send((have - units).into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    }
}

fn msg() -> Vec<ChatMessage> {
    vec![ChatMessage { role: Role::User, content: "what is 6*7".into() }]
}

#[tokio::test]
async fn pay_proxy_and_change() {
    // Example config: 100 tokens per unit for input and output.
    let h = start(Usage { input_tokens: 150, output_tokens: 120 }).await;
    buy(&h, Direction::Input, 10).await;
    buy(&h, Direction::Output, 20).await;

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
async fn ecash_from_accepted_mint_buys_units() {
    let h = start(Usage::default()).await;
    // Example config: input 8 msat/unit, so 10 sat buys 1250 input units.
    let token = h.sats.prepare_send(10.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    assert_eq!(h.account.buy_with_ecash(Direction::Input, &token.to_string()).await.unwrap(), 1250);
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 1250);
    // The node now holds the sats at the accepted mint.
    assert_eq!(h.treasury.balances().await[0].1, 10);

    // The same ecash cannot buy twice.
    let again = h.account.buy_with_ecash(Direction::Input, &token.to_string()).await.unwrap_err();
    assert!(matches!(again, WalletError::Refused { status: 502, .. }), "{again:?}");
}

#[tokio::test]
async fn ecash_from_unlisted_mint_is_refused() {
    let h = start(Usage::default()).await;
    let other = start_sat_mint().await;
    let w = Wallet::new(&other, CurrencyUnit::Sat, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), rand::random(), None).unwrap();
    let q = w.mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(10.into()), None, None).await.unwrap();
    w.wait_and_mint_quote(q, Default::default(), Default::default(), Duration::from_secs(10)).await.unwrap();
    let token = w.prepare_send(10.into(), Default::default()).await.unwrap().confirm(None).await.unwrap();
    let err = h.account.buy_with_ecash(Direction::Input, &token.to_string()).await.unwrap_err();
    assert!(matches!(err, WalletError::Refused { status: 402, .. }), "{err:?}");
    // Nothing was redeemed: the buyer can still spend it.
    assert_eq!(w.receive(&token.to_string(), Default::default()).await.unwrap(), 10.into());
}

#[tokio::test]
async fn upstream_failure_returns_tokens() {
    let h = start(Usage { input_tokens: 10, output_tokens: 10 }).await;
    buy(&h, Direction::Input, 5).await;
    buy(&h, Direction::Output, 5).await;
    h.upstream.fail.store(true, Ordering::SeqCst);

    let err = h.account.ask(msg(), 1, 300).await.unwrap_err();
    assert!(matches!(err, WalletError::Refused { status: 502, .. }), "{err:?}");
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 5);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 5);
}

#[tokio::test]
async fn underpaid_input_keeps_tokens_and_withholds_answer() {
    let h = start(Usage { input_tokens: 250, output_tokens: 10 }).await;
    buy(&h, Direction::Input, 5).await;
    buy(&h, Direction::Output, 5).await;

    let err = h.account.ask(msg(), 2, 300).await.unwrap_err();
    assert!(matches!(err, WalletError::Refused { status: 402, .. }), "{err:?}");
    assert_eq!(h.account.balance(Direction::Input).await.unwrap(), 3);
    assert_eq!(h.account.balance(Direction::Output).await.unwrap(), 2);
}

#[tokio::test]
async fn spent_token_cannot_be_reused() {
    let h = start(Usage { input_tokens: 10, output_tokens: 10 }).await;
    buy(&h, Direction::Input, 2).await;
    buy(&h, Direction::Output, 2).await;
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
