//! What the wallet remembers about its own requests, to check bills:
//!
//! - `prefix-log.json`: for each mint and model, the prefix hashes of every
//!   request it served this wallet, and when (see `deduce_billing::prefix`).
//!   Only hashes of token ids; entries past the TTL are dropped.
//! - `billing-flags.json`: every bill that did not follow the mint's
//!   published rule, newest last.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use deduce_billing::{BlockHash, PrefixLog};
use deduce_protocol::ModelId;
use serde::{Deserialize, Serialize};

/// A bill that broke the mint's rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingFlag {
    pub mint_url: String,
    pub model: ModelId,
    /// Unix seconds.
    pub at: u64,
    pub problems: Vec<String>,
}

pub struct LocalLedger {
    dir: PathBuf,
}

fn key(mint_url: &str, model: &ModelId) -> String {
    format!("{} {}", mint_url.trim_end_matches('/').to_ascii_lowercase(), model)
}

impl LocalLedger {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf() }
    }

    fn logs_path(&self) -> PathBuf {
        self.dir.join("prefix-log.json")
    }

    fn flags_path(&self) -> PathBuf {
        self.dir.join("billing-flags.json")
    }

    fn read<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn write<T: Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(v)?)?;
        std::fs::rename(tmp, path)
    }

    /// This wallet's prefix log for one mint and model.
    pub fn prefix_log(&self, mint_url: &str, model: &ModelId) -> PrefixLog {
        let mut all: HashMap<String, PrefixLog> = Self::read(&self.logs_path());
        all.remove(&key(mint_url, model)).unwrap_or_default()
    }

    /// Log a served request's prefixes, dropping entries past `ttl_secs`.
    pub fn record(&self, mint_url: &str, model: &ModelId, hashes: &[BlockHash], now: u64, ttl_secs: u64) -> std::io::Result<()> {
        let mut all: HashMap<String, PrefixLog> = Self::read(&self.logs_path());
        let log = all.entry(key(mint_url, model)).or_default();
        log.record(hashes, now);
        log.prune(now, ttl_secs);
        all.retain(|_, l| !l.is_empty());
        Self::write(&self.logs_path(), &all)
    }

    pub fn flag(&self, f: BillingFlag) -> std::io::Result<()> {
        let mut all: Vec<BillingFlag> = Self::read(&self.flags_path());
        all.push(f);
        Self::write(&self.flags_path(), &all)
    }

    /// Flags raised against `mint_url`, or every mint if `None`.
    pub fn flags(&self, mint_url: Option<&str>) -> Vec<BillingFlag> {
        let all: Vec<BillingFlag> = Self::read(&self.flags_path());
        let want = mint_url.map(|u| u.trim_end_matches('/').to_ascii_lowercase());
        all.into_iter().filter(|f| want.as_ref().is_none_or(|w| &f.mint_url.trim_end_matches('/').to_ascii_lowercase() == w)).collect()
    }
}
