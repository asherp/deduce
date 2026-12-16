//! How requests leave the phone.
//!
//! The mint sees the redeemer's IP unless the request goes through Tor or a
//! relay, so `Direct` is for local development only. The HTTP client itself
//! is left to the app shell (Android) so this crate stays free of TLS and C
//! dependencies.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Transport {
    /// Tor SOCKS5 proxy, e.g. `socks5h://127.0.0.1:9050` (Orbot) or an
    /// embedded Arti client. Use a fresh circuit per fragment.
    Tor {
        socks_url: String,
        isolate_per_fragment: bool,
    },
    /// Oblivious relay that forwards to the mint without seeing content.
    Relay { url: String },
    /// No network privacy. Development only.
    Direct,
}

impl Transport {
    pub fn hides_ip(&self) -> bool {
        !matches!(self, Transport::Direct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_is_flagged() {
        assert!(!Transport::Direct.hides_ip());
        assert!(
            Transport::Relay {
                url: "https://r".into()
            }
            .hides_ip()
        );
    }
}
