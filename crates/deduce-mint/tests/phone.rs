//! A node run inside an app (the phone sharing its own model): vouchers
//! for its own wallet and friends, a wallet on another phone that pays
//! with ecash while nobody has internet, and keys that survive a restart.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use deduce_client::Client;
use deduce_mint::phone::{PhoneConfig, PhoneNode};
use deduce_mint::upstream::Upstream;
use deduce_protocol::{ChatMessage, Direction, ModelId, Usage};

mod common;
use common::{SwitchableMint, funded_sat_wallet};

/// Stands in for the model on the phone.
struct OnPhone;

#[async_trait]
impl Upstream for OnPhone {
    async fn chat(&self, model: &str, _: &[ChatMessage], _: u32) -> Result<(String, Usage), String> {
        Ok((format!("answered by {model} on the phone"), Usage { input_tokens: 25, output_tokens: 40 }))
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("deduce-phone-{name}-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn config(dir: &std::path::Path, accepted: Vec<String>) -> PhoneConfig {
    PhoneConfig {
        data_dir: dir.to_path_buf(),
        name: "Asher's Pixel".into(),
        port: 0,
        model: ModelId::new("gemma3-4b"),
        // 1 sat buys 12,500 input or 3,333 output tokens.
        input_msat_per_mtok: 80_000,
        output_msat_per_mtok: 300_000,
        max_output_tokens: 512,
        accepted_mints: accepted,
        max_unverified_sat: 100,
        settle_every: Duration::from_secs(3600),
    }
}

#[tokio::test]
async fn phone_serves_its_model_offline() {
    let mut sat_mint = SwitchableMint::start().await;
    let dir = tmp("node");
    let node = PhoneNode::start(config(&dir, vec![sat_mint.url.clone()]), Arc::new(OnPhone)).await.unwrap();
    let model = ModelId::new("gemma3-4b");
    // Let the node cache the accepted mint's keys while it is online.
    for _ in 0..50 {
        if node.unprepared().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(node.unprepared(), Some(vec![]));

    // The owner's own wallet, over loopback, funded with vouchers.
    let own = Client::open(tmp("own"), &node.local_url()).await.unwrap();
    assert_eq!(own.buy(&model, Direction::Input, &node.voucher_for_units(false, 10_000)).await.unwrap(), 10_000);
    assert_eq!(own.buy(&model, Direction::Output, &node.voucher_for_units(true, 3_000)).await.unwrap(), 3_000);
    let r = own.ask(&model, Client::messages(None, "hello"), Some(100), None).await.unwrap();
    assert_eq!(r.content, "answered by gemma3-4b on the phone");
    // Billed the model's own count; the estimate's surplus came back.
    assert_eq!((r.bill.input_units, r.bill.output_units, r.change), (25, 40, 60));
    assert_eq!(r.input_paid - r.input_change, 25);

    // A friend's phone on the hotspot, with sat ecash from before, while
    // neither phone has internet.
    let friend_sats = funded_sat_wallet(&sat_mint.url, 100).await;
    let ecash = friend_sats.prepare_send(2.into(), Default::default()).await.unwrap().confirm(None).await.unwrap().to_string();
    sat_mint.stop().await;
    let friend = Client::open(tmp("friend"), &format!("http://127.0.0.1:{}", node.port())).await.unwrap();
    assert_eq!(friend.buy(&model, Direction::Output, &ecash).await.unwrap(), 6_666);
    let voucher = node.voucher(1);
    assert_eq!(friend.buy(&model, Direction::Input, &voucher).await.unwrap(), 12_500);
    assert!(friend.buy(&model, Direction::Input, &voucher).await.is_err(), "voucher used twice");
    friend.ask(&model, Client::messages(None, "hi"), Some(200), None).await.unwrap();
    assert_eq!(node.book().pending_msat(), 2_000);
    assert_eq!(node.served.requests.load(std::sync::atomic::Ordering::Relaxed), 2);

    // Internet is back: the ecash is redeemed at its mint.
    sat_mint.resume().await;
    let s = node.settle().await;
    assert_eq!((s.redeemed_msat, s.lost_msat, s.still_pending), (2_000, 0, 0));

    // Restarting the node (same port, same folder) keeps its keys, so
    // units bought before still spend.
    let port = node.port();
    node.stop();
    drop(node);
    let node = PhoneNode::start(PhoneConfig { port, ..config(&dir, vec![sat_mint.url.clone()]) }, Arc::new(OnPhone)).await.unwrap();
    let r = own.ask(&model, Client::messages(None, "still there?"), Some(100), None).await.unwrap();
    assert_eq!(r.bill.output_units, 40);
    assert_eq!(node.book().settled_msat, 2_000);
    assert_eq!(node.book().voucher_msat, 800 + 900 + 1_000);
}
