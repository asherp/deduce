//! The cache rule: block hashes of token prefixes, and a log of when each
//! prefix was last sent.
//!
//! A prompt of `n` tokens is cut into blocks of `block_tokens`. Hash `i`
//! covers tokens `0 .. (i + 1) * block_tokens`, chained so it commits to the
//! whole prefix: `h_i = sha256(h_{i-1} || block_i)`. A trailing partial
//! block is never cached.
//!
//! The log maps each hash to the last time (unix seconds) a served request
//! contained that prefix. A request's cached tokens are the longest prefix
//! whose hash is still within the TTL, if it reaches `min_prefix_tokens`.
//! Recording a request refreshes all of its prefixes at once, so a prefix
//! is never fresher than a shorter prefix of it.
//!
//! The rule depends only on token ids. Logs are kept per mint and model.

use std::collections::HashMap;

use deduce_protocol::CacheRules;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

pub type BlockHash = [u8; 32];

const DOMAIN: &[u8] = b"deduce/prefix/v1";

/// Hashes of each whole-block prefix of `tokens`.
pub fn block_hashes(tokens: &[u32], block_tokens: u32) -> Vec<BlockHash> {
    let b = block_tokens.max(1) as usize;
    let mut prev: BlockHash = Sha256::digest(DOMAIN).into();
    tokens
        .chunks_exact(b)
        .map(|block| {
            let mut h = Sha256::new();
            h.update(prev);
            for t in block {
                h.update(t.to_le_bytes());
            }
            prev = h.finalize().into();
            prev
        })
        .collect()
}

/// When each prefix was last part of a served request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrefixLog {
    seen: HashMap<BlockHash, u64>,
}

impl PrefixLog {
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// Cached tokens for a request with these prefix hashes at `now`.
    ///
    /// `slack_secs` shortens the TTL. The mint uses 0. The wallet uses a few
    /// seconds, because its clock and the mint's differ by the network
    /// delay: it then gets a lower bound on what the mint must bill as cached.
    pub fn cached_tokens(&self, hashes: &[BlockHash], rules: &CacheRules, now: u64, slack_secs: u64) -> u64 {
        let ttl = rules.ttl_secs.saturating_sub(slack_secs);
        let live = |h: &BlockHash| self.seen.get(h).is_some_and(|&t| now.saturating_sub(t) <= ttl);
        let Some(i) = hashes.iter().rposition(live) else {
            return 0;
        };
        let tokens = (i as u64 + 1) * u64::from(rules.block_tokens.max(1));
        if tokens >= u64::from(rules.min_prefix_tokens) { tokens } else { 0 }
    }

    /// Mark these prefixes as sent at `now`.
    pub fn record(&mut self, hashes: &[BlockHash], now: u64) {
        for h in hashes {
            let t = self.seen.entry(*h).or_insert(now);
            *t = (*t).max(now);
        }
    }

    /// Drop entries older than `ttl_secs`.
    pub fn prune(&mut self, now: u64, ttl_secs: u64) {
        self.seen.retain(|_, t| now.saturating_sub(*t) <= ttl_secs);
    }
}

fn hex(h: &BlockHash) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<BlockHash> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

impl Serialize for PrefixLog {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let m: HashMap<String, u64> = self.seen.iter().map(|(h, t)| (hex(h), *t)).collect();
        m.serialize(s)
    }
}

impl<'de> Deserialize<'de> for PrefixLog {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let m = HashMap::<String, u64>::deserialize(d)?;
        let seen = m
            .into_iter()
            .map(|(k, t)| unhex(&k).map(|h| (h, t)).ok_or_else(|| serde::de::Error::custom(format!("bad prefix hash {k}"))))
            .collect::<Result<_, _>>()?;
        Ok(Self { seen })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> CacheRules {
        CacheRules { cached_input_ppm: 100_000, ttl_secs: 300, block_tokens: 4, min_prefix_tokens: 8 }
    }

    #[test]
    fn hashes_cover_whole_blocks_and_chain() {
        let a = block_hashes(&[1, 2, 3, 4, 5, 6, 7, 8, 9], 4);
        assert_eq!(a.len(), 2);
        let b = block_hashes(&[1, 2, 3, 4, 5, 6, 7, 0], 4);
        assert_eq!(a[0], b[0]);
        assert_ne!(a[1], b[1]);
        // Same second block after a different first block: different hash.
        let c = block_hashes(&[0, 2, 3, 4, 5, 6, 7, 8], 4);
        assert_ne!(a[1], c[1]);
    }

    #[test]
    fn longest_live_prefix_counts() {
        let r = rules();
        let first: Vec<u32> = (0..20).collect();
        let mut log = PrefixLog::default();
        log.record(&block_hashes(&first, 4), 1000);

        // Same 16 tokens, then different: 16 cached.
        let mut second: Vec<u32> = (0..16).collect();
        second.extend([99, 98, 97, 96, 95]);
        assert_eq!(log.cached_tokens(&block_hashes(&second, 4), &r, 1100, 0), 16);
        // Only one shared block: below the 8-token minimum.
        let third = [0, 1, 2, 3, 9, 9, 9, 9, 9];
        assert_eq!(log.cached_tokens(&block_hashes(&third, 4), &r, 1100, 0), 0);
        // TTL: still cached at 300 s, gone at 301 s.
        assert_eq!(log.cached_tokens(&block_hashes(&second, 4), &r, 1300, 0), 16);
        assert_eq!(log.cached_tokens(&block_hashes(&second, 4), &r, 1301, 0), 0);
        // Slack makes the wallet's bound conservative near the edge.
        assert_eq!(log.cached_tokens(&block_hashes(&second, 4), &r, 1296, 5), 0);
    }

    #[test]
    fn use_refreshes_and_prune_drops() {
        let r = rules();
        let t: Vec<u32> = (0..12).collect();
        let h = block_hashes(&t, 4);
        let mut log = PrefixLog::default();
        log.record(&h, 1000);
        log.record(&h, 1200);
        assert_eq!(log.cached_tokens(&h, &r, 1450, 0), 12);
        log.prune(1600, 300);
        assert!(log.is_empty());
    }

    #[test]
    fn log_round_trips_as_json() {
        let mut log = PrefixLog::default();
        log.record(&block_hashes(&[1, 2, 3, 4, 5, 6, 7, 8], 4), 42);
        let json = serde_json::to_string(&log).unwrap();
        assert_eq!(serde_json::from_str::<PrefixLog>(&json).unwrap(), log);
    }
}
