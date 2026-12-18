//! The phone as a mint: the model on the phone ([`LocalEngine`]) serves
//! wallets on the same network, this phone's own over loopback and nearby
//! phones over Wi-Fi or this phone's hotspot. No internet needed: see
//! `deduce_mint::phone` and `deduce_mint::offline`.
//!
//! The records are always built so the app's screens can show them; the
//! mint itself ([`PhoneMint`]) needs the `local` feature.

/// What the owner sets before starting the mint.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PhoneMintConfig {
    /// Folder for the mint's keys, spent tokens and offline book. Keep it:
    /// units sold earlier are only good while the keys are.
    pub data_dir: String,
    /// Shown to wallets.
    pub name: String,
    /// 0 picks any free port.
    pub port: u16,
    /// Model id wallets see, e.g. `gemma3-4b`.
    pub model: String,
    pub input_msat_per_mtok: u64,
    pub output_msat_per_mtok: u64,
    pub max_output_tokens: u32,
    /// Sat mints whose ecash buys units here.
    pub accepted_mints: Vec<String>,
    /// Most ecash, in sat, taken on trust while its mint is unreachable.
    pub max_unverified_sat: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PhoneMintStatus {
    pub running: bool,
    pub port: u16,
    /// Requests answered by the model, and the tokens in them.
    pub requests: u64,
    pub failed: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Requests running or waiting for the model now.
    pub active: u64,
    /// Ecash taken while its mint was unreachable, not yet redeemed.
    pub pending_sat: u64,
    pub pending_tokens: u32,
    /// Ecash taken offline and later redeemed, or found already spent.
    pub settled_sat: u64,
    pub lost_sat: u64,
    /// Units given away with vouchers, at the listed prices.
    pub voucher_sat: u64,
    /// Accepted mints whose keys are not cached, so their ecash cannot be
    /// taken offline. None while still checking.
    pub unprepared_mints: Option<Vec<String>>,
}

#[cfg(feature = "local")]
pub use mint::PhoneMint;

#[cfg(feature = "local")]
mod mint {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use async_trait::async_trait;
    use deduce_client::deduce_protocol::{ChatMessage, ModelId, Usage};
    use deduce_mint::phone::{PhoneConfig, PhoneNode};
    use deduce_mint::upstream::Upstream;

    use super::{PhoneMintConfig, PhoneMintStatus};
    use crate::split::Serial;
    use crate::{DeduceError, Direction, LocalEngine};

    /// The model on the phone, as the mint's upstream. Shares the loaded
    /// model (and its one-at-a-time lock) with the wallet's splitting.
    struct OnPhone(Arc<Serial>);

    #[async_trait]
    impl Upstream for OnPhone {
        async fn chat(&self, _: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
            let m = self.0.clone();
            let messages = messages.to_vec();
            tokio::task::spawn_blocking(move || m.with(|m| m.chat(&messages, max_tokens)))
                .await
                .map_err(|e| e.to_string())??
        }
    }

    #[derive(uniffi::Object)]
    pub struct PhoneMint {
        node: PhoneNode,
    }

    fn msat_to_sat(msat: u64) -> u64 {
        msat.div_ceil(1000)
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl PhoneMint {
        /// Start serving `engine`'s model. Listens on every interface.
        #[uniffi::constructor]
        pub async fn start(config: PhoneMintConfig, engine: Arc<LocalEngine>) -> Result<Arc<Self>, DeduceError> {
            let cfg = PhoneConfig {
                data_dir: config.data_dir.into(),
                name: config.name,
                port: config.port,
                model: ModelId::new(config.model),
                input_msat_per_mtok: config.input_msat_per_mtok,
                output_msat_per_mtok: config.output_msat_per_mtok,
                max_output_tokens: config.max_output_tokens,
                accepted_mints: config.accepted_mints,
                max_unverified_sat: config.max_unverified_sat,
                settle_every: Duration::from_secs(60),
            };
            let node = PhoneNode::start(cfg, Arc::new(OnPhone(engine.model.clone()))).await.map_err(DeduceError::Failed)?;
            Ok(Arc::new(Self { node }))
        }

        pub fn port(&self) -> u16 {
            self.node.port()
        }

        /// `http://127.0.0.1:<port>`, for this phone's own wallet.
        pub fn local_url(&self) -> String {
            self.node.local_url()
        }

        pub fn status(&self) -> PhoneMintStatus {
            let s = &self.node.served;
            let book = self.node.book();
            PhoneMintStatus {
                running: self.node.running(),
                port: self.node.port(),
                requests: s.requests.load(Ordering::Relaxed),
                failed: s.failed.load(Ordering::Relaxed),
                input_tokens: s.input_tokens.load(Ordering::Relaxed),
                output_tokens: s.output_tokens.load(Ordering::Relaxed),
                active: s.active.load(Ordering::Relaxed),
                pending_sat: msat_to_sat(book.pending_msat()),
                pending_tokens: book.pending.len() as u32,
                settled_sat: msat_to_sat(book.settled_msat),
                lost_sat: msat_to_sat(book.lost_msat),
                voucher_sat: msat_to_sat(book.voucher_msat),
                unprepared_mints: self.node.unprepared(),
            }
        }

        /// A single-use voucher worth `sat`, good only at this mint. Paste
        /// it into "Buy" like a token.
        pub fn voucher(&self, sat: u64) -> String {
            self.node.voucher(sat)
        }

        /// A voucher that buys exactly `units` of `direction` here.
        pub fn voucher_for_units(&self, direction: Direction, units: u64) -> String {
            self.node.voucher_for_units(direction == Direction::Output, units)
        }

        /// Redeem ecash taken offline now (also tried every minute).
        pub async fn settle(&self) -> PhoneMintStatus {
            self.node.settle().await;
            self.status()
        }

        /// Stop serving. Units sold stay good: the keys are in `data_dir`.
        pub fn stop(&self) {
            self.node.stop();
        }
    }
}
