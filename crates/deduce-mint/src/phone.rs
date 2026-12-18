//! A node that runs inside an app, such as on a phone, serving a model the
//! phone runs itself to wallets on the same network: its own wallet over
//! loopback, nearby phones over Wi-Fi or its hotspot, no internet needed.
//!
//! Everything lives in one data folder. The node gets its own Tokio
//! runtime, so it keeps serving whatever the app's async code is doing,
//! and stopping it stops everything it started.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use deduce_protocol::{AcceptedMint, ChatMessage, ModelId, TokenizerRef, UnitTerms, Usage, msat_for_units};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::config::{CompactionConfig, MintConfig, ModelConfig, UpstreamConfig};
use crate::node::{Payments, app, build_mint};
use crate::offline::{Book, OfflineTreasury, Settled};
use crate::treasury::EcashTreasury;
use crate::upstream::Upstream;

/// What the app sets.
#[derive(Debug, Clone)]
pub struct PhoneConfig {
    pub data_dir: PathBuf,
    pub name: String,
    /// Listens on all interfaces at this port (0: any free port).
    pub port: u16,
    pub model: ModelId,
    pub input_msat_per_mtok: u64,
    pub output_msat_per_mtok: u64,
    pub max_output_tokens: u32,
    /// Sat mints whose ecash buys units here.
    pub accepted_mints: Vec<String>,
    /// Most ecash, in sat, taken on trust while its mint is unreachable.
    pub max_unverified_sat: u64,
    /// How often to retry ecash taken offline.
    pub settle_every: Duration,
}

/// Counts what the node has served.
#[derive(Debug, Default)]
pub struct Served {
    pub requests: AtomicU64,
    pub failed: AtomicU64,
    pub input_tokens: AtomicU64,
    pub output_tokens: AtomicU64,
    /// Requests running or waiting for the model.
    pub active: AtomicU64,
}

/// Wraps the model so the node can count what it serves.
struct Counted {
    inner: Arc<dyn Upstream>,
    served: Arc<Served>,
}

#[async_trait]
impl Upstream for Counted {
    async fn chat(&self, model: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        self.served.active.fetch_add(1, Ordering::Relaxed);
        let r = self.inner.chat(model, messages, max_tokens).await;
        self.served.active.fetch_sub(1, Ordering::Relaxed);
        match &r {
            Ok((_, u)) => {
                self.served.requests.fetch_add(1, Ordering::Relaxed);
                self.served.input_tokens.fetch_add(u.input_tokens, Ordering::Relaxed);
                self.served.output_tokens.fetch_add(u.output_tokens, Ordering::Relaxed);
            }
            Err(_) => {
                self.served.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
        r
    }
}

pub struct PhoneNode {
    pub addr: SocketAddr,
    pub config: PhoneConfig,
    pub served: Arc<Served>,
    treasury: Arc<OfflineTreasury>,
    /// Accepted mints whose keys could not be fetched at start (offline).
    unprepared: Arc<Mutex<Option<Vec<String>>>>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
}

fn load_or_create_seed(path: &Path) -> std::io::Result<[u8; 64]> {
    if let Ok(bytes) = std::fs::read(path) {
        return bytes.try_into().map_err(|_| std::io::Error::other("seed file must be 64 bytes"));
    }
    let seed: [u8; 64] = rand::random();
    std::fs::write(path, seed)?;
    Ok(seed)
}

impl PhoneNode {
    /// Build the mint (keys persist in `data_dir`) and start serving.
    /// Returns once the port is bound.
    pub async fn start(config: PhoneConfig, model: Arc<dyn Upstream>) -> Result<Self, String> {
        if config.input_msat_per_mtok == 0 || config.output_msat_per_mtok == 0 {
            return Err("prices must be above zero (vouchers make units free for friends)".into());
        }
        std::fs::create_dir_all(&config.data_dir).map_err(|e| e.to_string())?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("deduce-mint")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let served = Arc::new(Served::default());
        let unprepared = Arc::new(Mutex::new(None));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let setup = {
            let config = config.clone();
            let served = served.clone();
            let unprepared = unprepared.clone();
            runtime.spawn(async move { Self::serve(config, model, served, unprepared, shutdown_rx).await })
        };
        let (addr, treasury) = match setup.await.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(r) => r,
            Err(e) => {
                runtime.shutdown_background();
                return Err(e);
            }
        };
        Ok(Self {
            addr,
            config,
            served,
            treasury,
            unprepared,
            runtime: Mutex::new(Some(runtime)),
            shutdown: Mutex::new(Some(shutdown_tx)),
        })
    }

    async fn serve(
        cfg: PhoneConfig,
        model: Arc<dyn Upstream>,
        served: Arc<Served>,
        unprepared: Arc<Mutex<Option<Vec<String>>>>,
        shutdown: oneshot::Receiver<()>,
    ) -> Result<(SocketAddr, Arc<OfflineTreasury>), String> {
        let dir = &cfg.data_dir;
        let path = |f: &str| dir.join(f).to_string_lossy().into_owned();
        let listener = tokio::net::TcpListener::bind(("0.0.0.0", cfg.port))
            .await
            .map_err(|e| format!("cannot listen on port {}: {e}", cfg.port))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;

        let config = MintConfig {
            listen: addr,
            name: cfg.name.clone(),
            operator: None,
            jurisdiction: None,
            db_path: path("mint.sqlite"),
            seed_path: path("mint.seed"),
            treasury_db_path: path("treasury.sqlite"),
            accepted_mints: cfg.accepted_mints.iter().map(|u| AcceptedMint { url: u.clone(), unit: "sat".into() }).collect(),
            // The model is in-process; these are unused.
            upstream: UpstreamConfig { base_url: "in-process".into(), api_key_env: String::new() },
            models: vec![ModelConfig {
                model: cfg.model.clone(),
                upstream_model: cfg.model.to_string(),
                max_output_tokens: cfg.max_output_tokens,
                // The node bills the model's own counts. A wallet without
                // the tokenizer prepays a generous estimate and gets the
                // rest back as change; nothing to fetch, so it works offline.
                tokenizer: TokenizerRef::UpstreamReported,
                input: UnitTerms { msat_per_mtok: cfg.input_msat_per_mtok, keyset_ids: Vec::new() },
                output: UnitTerms { msat_per_mtok: cfg.output_msat_per_mtok, keyset_ids: Vec::new() },
                tokenizer_dir: None,
                chat_template: None,
                cache: None,
                compaction: CompactionConfig { advertise: false, ..Default::default() },
            }],
            tokenizer_cache: path("tokenizers"),
        };

        let seed = load_or_create_seed(&dir.join("mint.seed")).map_err(|e| e.to_string())?;
        let db = Arc::new(cdk_sqlite::MintSqliteDatabase::new(config.db_path.as_str()).await.map_err(|e| e.to_string())?);
        let mint = build_mint(&config, db, &seed, Payments::AcceptedEcash).await.map_err(|e| e.to_string())?;
        let store = Arc::new(cdk_sqlite::WalletSqliteDatabase::new(config.treasury_db_path.as_str()).await.map_err(|e| e.to_string())?);
        let ecash = EcashTreasury::new(&config.accepted_mints, store, seed).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        h.update(b"deduce voucher key");
        h.update(seed);
        let key: [u8; 32] = h.finalize().into();
        let treasury = Arc::new(OfflineTreasury::new(ecash, key, cfg.max_unverified_sat * 1000, dir.join("offline-book.json")));

        let upstream = Arc::new(Counted { inner: model, served });
        let router = app(config, mint, upstream, treasury.clone()).await?;
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown.await;
                })
                .await;
        });

        // Cache accepted mints' keys while there is internet, and redeem
        // ecash taken offline once there is again.
        let t = treasury.clone();
        let every = cfg.settle_every;
        tokio::spawn(async move {
            *unprepared.lock().expect("lock") = Some(t.prepare().await);
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                if !t.book().pending.is_empty() {
                    t.settle().await;
                }
                let missing = unprepared.lock().expect("lock").clone().unwrap_or_default();
                if !missing.is_empty() {
                    *unprepared.lock().expect("lock") = Some(t.prepare().await);
                }
            }
        });
        Ok((addr, treasury))
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The URL this phone's own wallet uses.
    pub fn local_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    pub fn book(&self) -> Book {
        self.treasury.book()
    }

    /// Accepted mints whose keys are not cached yet (None: still checking).
    /// Their ecash cannot be taken offline.
    pub fn unprepared(&self) -> Option<Vec<String>> {
        self.unprepared.lock().expect("lock").clone()
    }

    /// A single-use voucher worth `sat`, good only at this node.
    pub fn voucher(&self, sat: u64) -> String {
        self.treasury.voucher(sat * 1000)
    }

    /// A voucher that buys exactly `units` of input (or output) here.
    pub fn voucher_for_units(&self, output: bool, units: u64) -> String {
        let price = if output { self.config.output_msat_per_mtok } else { self.config.input_msat_per_mtok };
        self.treasury.voucher(msat_for_units(units, price))
    }

    /// Retry ecash taken offline now.
    pub async fn settle(&self) -> Settled {
        let t = self.treasury.clone();
        let handle = self.runtime.lock().expect("lock").as_ref().map(|rt| rt.handle().clone());
        match handle {
            Some(h) => h.spawn(async move { t.settle().await }).await.unwrap_or_default(),
            None => Settled { still_pending: t.book().pending.len(), ..Default::default() },
        }
    }

    /// Stop serving. Requests in flight are dropped.
    pub fn stop(&self) {
        if let Some(tx) = self.shutdown.lock().expect("lock").take() {
            let _ = tx.send(());
        }
        if let Some(rt) = self.runtime.lock().expect("lock").take() {
            rt.shutdown_background();
        }
    }

    pub fn running(&self) -> bool {
        self.runtime.lock().expect("lock").is_some()
    }
}

impl Drop for PhoneNode {
    fn drop(&mut self) {
        self.stop();
    }
}
