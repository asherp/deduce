//! Payment for a node that may have no internet, such as a phone sharing
//! its model over its own Wi-Fi hotspot.
//!
//! [`OfflineTreasury`] takes two kinds of payment:
//!
//! - **Ecash from an accepted mint.** It is redeemed at the issuing mint
//!   right away when that mint can be reached, exactly like
//!   [`EcashTreasury`]. When it cannot, the token is accepted on trust and
//!   kept to redeem later ([`OfflineTreasury::settle`]), but only if its
//!   DLEQ proofs check out against the issuing mint's keys (cached while
//!   online), so it was really signed by that mint. What is not known
//!   offline is whether it was already spent elsewhere: that is the node
//!   owner's risk, capped by `max_unverified_msat`.
//! - **Vouchers** the owner writes ([`OfflineTreasury::voucher`]): a
//!   single-use code worth a fixed amount, signed with a key only this node
//!   holds. The owner pastes one into their own wallet, or hands one to a
//!   friend, who pastes it into "Buy" like any token. No mint involved.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use cdk_common::wallet::KeysetLoadPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::treasury::{EcashTreasury, Treasury, TreasuryError};

use deduce_protocol::VOUCHER_PREFIX;

/// A token taken while its issuing mint could not be reached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingToken {
    pub token: String,
    pub mint_url: String,
    pub msat: u64,
    /// Unix seconds.
    pub at: u64,
    /// Proof Ys (hex), so the same proofs are not taken twice.
    pub ys: Vec<String>,
}

/// What the treasury has taken on trust and how it turned out. Kept on
/// disk so a restart forgets nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Book {
    pub pending: Vec<PendingToken>,
    /// Taken offline, later redeemed.
    pub settled_msat: u64,
    /// Taken offline, later found already spent.
    pub lost_msat: u64,
    /// Vouchers redeemed (nonce hex).
    pub used_vouchers: HashSet<String>,
    pub voucher_msat: u64,
}

impl Book {
    pub fn pending_msat(&self) -> u64 {
        self.pending.iter().map(|p| p.msat).sum()
    }
}

/// Outcome of retrying pending tokens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settled {
    pub redeemed_msat: u64,
    pub lost_msat: u64,
    pub still_pending: usize,
}

pub struct OfflineTreasury {
    ecash: EcashTreasury,
    /// Signs vouchers.
    key: [u8; 32],
    max_unverified_msat: u64,
    /// How long to wait for the issuing mint before treating it as offline.
    timeout: Duration,
    book: Mutex<Book>,
    path: PathBuf,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// No status code from the mint: it was not reached.
fn unreachable(e: &cdk::Error) -> bool {
    matches!(e, cdk::Error::HttpError(None, _))
}

impl OfflineTreasury {
    /// `key` signs vouchers (derive it from the node's seed). The book is
    /// read from and saved to `book_path`.
    pub fn new(ecash: EcashTreasury, key: [u8; 32], max_unverified_msat: u64, book_path: PathBuf) -> Self {
        let book = std::fs::read(&book_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { ecash, key, max_unverified_msat, timeout: Duration::from_secs(8), book: Mutex::new(book), path: book_path }
    }

    pub fn with_timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    pub fn book(&self) -> Book {
        self.book.lock().expect("book lock").clone()
    }

    fn save(&self, book: &Book) {
        if let Ok(json) = serde_json::to_vec_pretty(book) {
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    /// Fetch and cache every accepted mint's keys, so their tokens can be
    /// checked offline later. Returns the mints that could not be reached.
    pub async fn prepare(&self) -> Vec<String> {
        let mut missed = Vec::new();
        for w in self.ecash.wallets() {
            if !matches!(tokio::time::timeout(self.timeout, w.keysets(KeysetLoadPolicy::Refresh)).await, Ok(Ok(_))) {
                missed.push(w.mint_url.to_string());
            }
        }
        missed
    }

    /// A single-use voucher worth `msat`, redeemable only at this node.
    pub fn voucher(&self, msat: u64) -> String {
        let nonce: [u8; 16] = rand::random();
        let nonce = hex(&nonce);
        format!("{VOUCHER_PREFIX}{msat}:{nonce}:{}", self.mac(msat, &nonce))
    }

    fn mac(&self, msat: u64, nonce: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"deduce voucher v1");
        h.update(self.key);
        h.update(msat.to_be_bytes());
        h.update(nonce.as_bytes());
        hex(&h.finalize())
    }

    /// `(msat, nonce)` of a voucher signed by this node.
    fn parse_voucher(&self, token: &str) -> Result<Option<(u64, String)>, TreasuryError> {
        let Some(rest) = token.trim().strip_prefix(VOUCHER_PREFIX) else { return Ok(None) };
        let bad = || TreasuryError::Decode("not a voucher from this node".into());
        let mut parts = rest.split(':');
        let (Some(msat), Some(nonce), Some(mac), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(bad());
        };
        let msat: u64 = msat.parse().map_err(|_| bad())?;
        if self.mac(msat, nonce) != mac {
            return Err(bad());
        }
        Ok(Some((msat, nonce.to_string())))
    }

    /// Retry every token taken offline at its issuing mint.
    pub async fn settle(&self) -> Settled {
        let pending = self.book().pending;
        let mut out = Settled::default();
        let mut done: HashSet<String> = HashSet::new();
        for p in &pending {
            let Ok((_, w)) = self.ecash.check(&p.token) else { continue };
            match tokio::time::timeout(self.timeout, w.receive(&p.token, Default::default())).await {
                Ok(Ok(_)) => {
                    out.redeemed_msat += p.msat;
                    done.insert(p.token.clone());
                }
                Ok(Err(e)) if !unreachable(&e) => {
                    tracing::warn!(mint = %p.mint_url, msat = p.msat, error = %e, "token taken offline did not redeem");
                    out.lost_msat += p.msat;
                    done.insert(p.token.clone());
                }
                _ => {}
            }
        }
        let mut book = self.book.lock().expect("book lock");
        book.pending.retain(|p| !done.contains(&p.token));
        book.settled_msat += out.redeemed_msat;
        book.lost_msat += out.lost_msat;
        out.still_pending = book.pending.len();
        self.save(&book);
        out
    }

    /// Take `token` without its issuing mint: check its DLEQ proofs against
    /// cached keys, that its proofs are new here, and the trust cap.
    async fn take_offline(&self, token: &str, why: &str) -> Result<u64, TreasuryError> {
        let (t, w) = self.ecash.check(token)?;
        let offline = |m: String| TreasuryError::Redeem(format!("{why}; {m}"));
        match tokio::time::timeout(self.timeout, w.verify_token_dleq(&t)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) if unreachable(&e) => return Err(offline("its keys are not cached here, so it cannot be checked offline".into())),
            Ok(Err(e)) => return Err(offline(format!("it cannot be checked offline ({e})"))),
            Err(_) => return Err(offline("its keys are not cached here".into())),
        }
        let keysets = w.keysets(KeysetLoadPolicy::CacheOnly).await.map_err(|e| offline(e.to_string()))?;
        let infos: Vec<_> = keysets.iter().map(|k| deduce_protocol::cashu::nuts::KeySetInfo {
            id: k.id,
            unit: k.unit.clone(),
            active: true,
            input_fee_ppk: k.input_fee_ppk,
            final_expiry: k.final_expiry,
        }).collect();
        let proofs = t.proofs(&infos).map_err(|e| TreasuryError::Decode(e.to_string()))?;
        let ys: Vec<String> = proofs
            .iter()
            .map(|p| p.y().map(|y| y.to_string()))
            .collect::<Result<_, _>>()
            .map_err(|e| TreasuryError::Decode(e.to_string()))?;
        let msat = u64::from(t.value().map_err(|e| TreasuryError::Decode(e.to_string()))?) * 1000;

        let mut book = self.book.lock().expect("book lock");
        let seen: HashSet<&String> = book.pending.iter().flat_map(|p| p.ys.iter()).collect();
        if ys.iter().any(|y| seen.contains(y)) {
            return Err(TreasuryError::Redeem("this ecash was already paid in here".into()));
        }
        let room = self.max_unverified_msat.saturating_sub(book.pending_msat());
        if msat > room {
            return Err(offline(format!(
                "this node takes at most {} sat of unchecked ecash and has room for {} sat",
                self.max_unverified_msat / 1000,
                room / 1000
            )));
        }
        book.pending.push(PendingToken { token: token.trim().to_string(), mint_url: w.mint_url.to_string(), msat, at: unix_now(), ys });
        self.save(&book);
        tracing::info!(mint = %w.mint_url, msat, "issuing mint unreachable; took ecash on trust, will redeem later");
        Ok(msat)
    }
}

#[async_trait]
impl Treasury for OfflineTreasury {
    fn quote_msat(&self, token: &str) -> Result<u64, TreasuryError> {
        if let Some((msat, nonce)) = self.parse_voucher(token)? {
            if self.book.lock().expect("book lock").used_vouchers.contains(&nonce) {
                return Err(TreasuryError::Redeem("voucher already used".into()));
            }
            return Ok(msat);
        }
        self.ecash.quote_msat(token)
    }

    async fn receive(&self, token: &str) -> Result<u64, TreasuryError> {
        if let Some((msat, nonce)) = self.parse_voucher(token)? {
            let mut book = self.book.lock().expect("book lock");
            if !book.used_vouchers.insert(nonce) {
                return Err(TreasuryError::Redeem("voucher already used".into()));
            }
            book.voucher_msat += msat;
            self.save(&book);
            return Ok(msat);
        }
        let (_, w) = self.ecash.check(token)?;
        match tokio::time::timeout(self.timeout, w.receive(token, Default::default())).await {
            Ok(Ok(sat)) => Ok(u64::from(sat) * 1000),
            Ok(Err(e)) if unreachable(&e) => self.take_offline(token, &format!("{} is unreachable", w.mint_url)).await,
            Ok(Err(e)) => Err(TreasuryError::Redeem(e.to_string())),
            // A swap that timed out may still land at the mint; if it did,
            // `settle` finds the token spent and counts it lost though this
            // wallet holds it. Rare, and on the safe side.
            Err(_) => self.take_offline(token, &format!("{} did not answer", w.mint_url)).await,
        }
    }
}
