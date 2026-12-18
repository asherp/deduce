//! A node with no internet: ecash taken on trust while its issuing mint is
//! unreachable, redeemed (or found spent) once it is back, and vouchers.

use std::sync::Arc;
use std::time::Duration;

use cdk::wallet::Wallet;
use deduce_mint::offline::OfflineTreasury;
use deduce_mint::treasury::{EcashTreasury, Treasury};
use deduce_protocol::AcceptedMint;

mod common;
use common::{SwitchableMint, funded_sat_wallet};

async fn token(w: &Wallet, sat: u64) -> String {
    w.prepare_send(sat.into(), Default::default()).await.unwrap().confirm(None).await.unwrap().to_string()
}

async fn treasury(mint: &SwitchableMint, dir: &std::path::Path, cap_sat: u64) -> OfflineTreasury {
    let accepted = vec![AcceptedMint { url: mint.url.clone(), unit: "sat".into() }];
    let store = Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap());
    let ecash = EcashTreasury::new(&accepted, store, rand::random()).unwrap();
    OfflineTreasury::new(ecash, rand::random(), cap_sat * 1000, dir.join("book.json")).with_timeout(Duration::from_secs(2))
}

fn tmpdir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("deduce-offline-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn ecash_taken_offline_is_redeemed_later() {
    let mut mint = SwitchableMint::start().await;
    let buyer = funded_sat_wallet(&mint.url, 1000).await;
    let dir = tmpdir();
    let t = treasury(&mint, &dir, 200).await;
    assert!(t.prepare().await.is_empty(), "keys cached while online");

    // Online: redeemed at once, nothing pending.
    let online = token(&buyer, 30).await;
    assert_eq!(t.receive(&online).await.unwrap(), 30_000);
    assert!(t.book().pending.is_empty());

    // Offline: taken on trust after checking its DLEQ proofs.
    let a = token(&buyer, 50).await;
    let b = token(&buyer, 40).await;
    let big = token(&buyer, 150).await;
    mint.stop().await;
    assert_eq!(t.quote_msat(&a).unwrap(), 50_000);
    assert_eq!(t.receive(&a).await.unwrap(), 50_000);
    let again = t.receive(&a).await.unwrap_err().to_string();
    assert!(again.contains("already paid in"), "{again}");
    assert_eq!(t.receive(&b).await.unwrap(), 40_000);
    // 90 of 200 sat used; 150 more does not fit.
    let capped = t.receive(&big).await.unwrap_err().to_string();
    assert!(capped.contains("room for 110 sat"), "{capped}");
    assert_eq!(t.book().pending_msat(), 90_000);

    // Still offline: nothing settles.
    let s = t.settle().await;
    assert_eq!((s.redeemed_msat, s.lost_msat, s.still_pending), (0, 0, 2));

    // The buyer double-spends `b` elsewhere once the mint is back; `a` is good.
    mint.resume().await;
    let elsewhere = Wallet::new(&mint.url, cdk::nuts::CurrencyUnit::Sat, Arc::new(cdk_sqlite::wallet::memory::empty().await.unwrap()), rand::random(), None).unwrap();
    elsewhere.receive(&b, Default::default()).await.unwrap();
    let s = t.settle().await;
    assert_eq!((s.redeemed_msat, s.lost_msat, s.still_pending), (50_000, 40_000, 0));

    // The book survives a restart.
    let reopened = treasury(&mint, &dir, 200).await;
    let book = reopened.book();
    assert_eq!((book.settled_msat, book.lost_msat, book.pending.len()), (50_000, 40_000, 0));
}

#[tokio::test]
async fn unknown_keys_are_not_taken_offline() {
    let mut mint = SwitchableMint::start().await;
    let buyer = funded_sat_wallet(&mint.url, 100).await;
    let t = treasury(&mint, &tmpdir(), 200).await;
    // Never prepared: no cached keys, so offline ecash cannot be checked.
    let a = token(&buyer, 20).await;
    mint.stop().await;
    let e = t.receive(&a).await.unwrap_err().to_string();
    assert!(e.contains("cannot be checked offline") || e.contains("not cached"), "{e}");
    assert!(t.book().pending.is_empty());
}

#[tokio::test]
async fn vouchers_are_single_use_and_unforgeable() {
    let mint = SwitchableMint::start().await;
    let t = treasury(&mint, &tmpdir(), 0).await;
    let v = t.voucher(25_000);
    assert_eq!(t.quote_msat(&v).unwrap(), 25_000);
    assert_eq!(t.receive(&v).await.unwrap(), 25_000);
    assert!(t.receive(&v).await.unwrap_err().to_string().contains("already used"));
    assert!(t.quote_msat(&v).is_err());

    // Raising the amount breaks the signature.
    let forged = v.replacen("25000", "99000", 1);
    assert!(t.quote_msat(&forged).unwrap_err().to_string().contains("not a voucher from this node"));
    // Another node's voucher is no good here.
    let other = treasury(&mint, &tmpdir(), 0).await;
    assert!(t.quote_msat(&other.voucher(1000)).is_err());
    assert_eq!(t.book().voucher_msat, 25_000);
}
