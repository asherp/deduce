//! Shared harness for the end-to-end tests: a plain sat Cashu mint standing
//! in for a mint like the ones Routstr providers accept.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use cdk::mint::{MintBuilder, MintMeltLimits};
use cdk::nuts::CurrencyUnit;
use cdk::wallet::Wallet;
use cdk_common::common::FeeReserve;
use cdk_common::nut00::KnownMethod;
use cdk_common::nuts::PaymentMethod;

/// A plain sat mint with fake Lightning, serving on a random port.
pub async fn start_sat_mint() -> String {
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

/// A buyer's sat wallet at `mint_url`, holding `sats` of ecash.
pub async fn funded_sat_wallet(mint_url: &str, sats: u64) -> Wallet {
    let w = Wallet::new(mint_url, CurrencyUnit::Sat, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), rand::random(), None).unwrap();
    let q = w.mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(sats.into()), None, None).await.unwrap();
    w.wait_and_mint_quote(q, Default::default(), Default::default(), Duration::from_secs(10)).await.unwrap();
    w
}
