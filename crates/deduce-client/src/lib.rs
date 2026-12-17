//! The wallet app's core, shared by the `deduce` CLI and the Android app.
//!
//! A [`Client`] is one wallet (one seed, one local store) talking to one
//! deduce mint. It keeps:
//!
//! - `seed.txt`: a BIP-39 mnemonic the CDK wallets derive from. It is not
//!   a backup: units bought or received as change are signed onto random
//!   blank outputs, so they live only in `wallet.sqlite`. To move or keep
//!   units, send them out as a token ([`Client::send_units`]).
//! - `wallet.sqlite`: the CDK wallet store (proofs for every
//!   `<model>:in` / `<model>:out` unit, at every mint this wallet has used).
//! - `tokenizers/`: cached `tokenizer.json` and chat templates.
//!
//! Switching mints is opening a new `Client` on the same directory: the
//! store keys proofs by mint and unit, so balances at other mints stay.

pub mod prompt;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use cdk::Amount;
use cdk::nuts::Token;
use cdk::wallet::{ReceiveOptions, SendOptions};
use cdk_sqlite::WalletSqliteDatabase;
use deduce_core::transport::Transport;
use deduce_protocol::{API_PREFIX, ChatMessage, Direction, MintInfo, ModelId, Role};
use deduce_wallet::{ModelAccount, WalletError, http_client};
use tokio::sync::Mutex;

pub use deduce_protocol;
pub use deduce_wallet::DEFAULT_MAX_TOKENS;
pub use prompt::PromptCounter;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    Wallet(#[from] WalletError),
    #[error("cashu: {0}")]
    Cdk(#[from] cdk::Error),
    #[error("store: {0}")]
    Store(String),
    #[error("seed: {0}")]
    Seed(String),
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("mint does not offer {0}")]
    NoOffer(String),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

/// Units held for one model at the current mint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balance {
    pub model: ModelId,
    pub input: u64,
    pub output: u64,
}

/// How many input units a prompt needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCount {
    pub tokens: u64,
    /// True when counted with the model's tokenizer and chat template; false
    /// for a deliberately high estimate.
    pub exact: bool,
    /// Why the count is an estimate, if it is.
    pub note: Option<String>,
}

/// One answered request and what it cost.
#[derive(Debug, Clone)]
pub struct Reply {
    pub content: String,
    /// Tokens the mint reported (its accounting is trusted).
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Units spent from each balance before change.
    pub input_paid: u64,
    pub output_paid: u64,
    /// Output units returned as blinded change.
    pub change: u64,
    pub count: PromptCount,
}

pub struct Client {
    mint_url: String,
    data_dir: PathBuf,
    seed: [u8; 64],
    store: Arc<WalletSqliteDatabase>,
    http: reqwest::Client,
    info: Mutex<Option<MintInfo>>,
    counters: Mutex<HashMap<String, Arc<PromptCounter>>>,
}

impl Client {
    /// Open (or create) the wallet in `data_dir`, talking to `mint_url`.
    pub async fn open(data_dir: impl AsRef<Path>, mint_url: &str) -> Result<Self> {
        Self::open_with(data_dir, mint_url, &Transport::Direct).await
    }

    pub async fn open_with(data_dir: impl AsRef<Path>, mint_url: &str, transport: &Transport) -> Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let mint_url = normalize_url(mint_url)?;
        std::fs::create_dir_all(&data_dir)?;
        let mnemonic = load_or_create_mnemonic(&data_dir.join("seed.txt"))?;
        let seed = mnemonic.to_seed("");
        let db_path = data_dir.join("wallet.sqlite");
        let store = WalletSqliteDatabase::new(db_path.to_string_lossy().as_ref()).await.map_err(|e| ClientError::Store(e.to_string()))?;
        Ok(Self {
            mint_url,
            data_dir,
            seed,
            store: Arc::new(store),
            http: http_client(transport)?,
            info: Mutex::new(None),
            counters: Mutex::new(HashMap::new()),
        })
    }

    pub fn mint_url(&self) -> &str {
        &self.mint_url
    }

    /// The mint's models, prices and accepted mints, fetched once and cached.
    pub async fn info(&self) -> Result<MintInfo> {
        let mut cached = self.info.lock().await;
        if let Some(i) = cached.as_ref() {
            return Ok(i.clone());
        }
        let r = self.http.get(format!("{}{API_PREFIX}/info", self.mint_url)).send().await?.error_for_status()?;
        let info: MintInfo = r.json().await?;
        *cached = Some(info.clone());
        Ok(info)
    }

    /// Fetch the mint's info again.
    pub async fn refresh(&self) -> Result<MintInfo> {
        *self.info.lock().await = None;
        self.info().await
    }

    async fn account(&self, model: &ModelId) -> Result<ModelAccount> {
        let info = self.info().await?;
        let offer = info.offer(model).cloned().ok_or_else(|| ClientError::NoOffer(model.to_string()))?;
        Ok(ModelAccount::from_offer(&self.mint_url, offer, self.store.clone(), self.seed, self.http.clone())?)
    }

    /// Units held for every model the mint offers.
    pub async fn balances(&self) -> Result<Vec<Balance>> {
        let info = self.info().await?;
        let mut out = Vec::new();
        for offer in info.offers {
            let model = offer.model.clone();
            let acct = ModelAccount::from_offer(&self.mint_url, offer, self.store.clone(), self.seed, self.http.clone())?;
            out.push(Balance { model, input: acct.balance(Direction::Input).await?, output: acct.balance(Direction::Output).await? });
        }
        Ok(out)
    }

    /// Buy `model` units in one direction with sat ecash from one of the
    /// mint's accepted mints. Returns units received.
    pub async fn buy(&self, model: &ModelId, dir: Direction, payment_token: &str) -> Result<u64> {
        let token = payment_token.trim();
        let parsed = Token::from_str(token).map_err(|e| ClientError::Invalid(format!("not a Cashu token: {e}")))?;
        let info = self.info().await?;
        let from = parsed.mint_url().map_err(|e| ClientError::Invalid(e.to_string()))?.to_string();
        let accepted = info.accepted_mints.iter().any(|m| same_url(&m.url, &from));
        if !accepted {
            let list: Vec<&str> = info.accepted_mints.iter().map(|m| m.url.as_str()).collect();
            return Err(ClientError::Invalid(format!("this mint does not accept ecash from {from}; it accepts: {}", list.join(", "))));
        }
        Ok(self.account(model).await?.buy_with_ecash(dir, token).await?)
    }

    /// Input units `messages` need on `model`.
    pub async fn count_prompt(&self, model: &ModelId, messages: &[ChatMessage]) -> Result<PromptCount> {
        let info = self.info().await?;
        let offer = info.offer(model).ok_or_else(|| ClientError::NoOffer(model.to_string()))?;
        let Some((repo, rev)) = prompt::hub_repo(&offer.tokenizer) else {
            return Ok(PromptCount {
                tokens: prompt::estimate(messages),
                exact: false,
                note: Some("the mint lists no public tokenizer for this model".into()),
            });
        };
        let key = format!("{repo}@{}", rev.unwrap_or("main"));
        let counter = {
            let mut cache = self.counters.lock().await;
            match cache.get(&key) {
                Some(c) => Ok(c.clone()),
                None => match PromptCounter::fetch(&self.http, repo, rev, &self.data_dir.join("tokenizers")).await {
                    Ok(c) => {
                        let c = Arc::new(c);
                        cache.insert(key, c.clone());
                        Ok(c)
                    }
                    Err(e) => Err(e),
                },
            }
        };
        let counted = counter.and_then(|c| c.count(messages));
        Ok(match counted {
            Ok(tokens) => PromptCount { tokens, exact: true, note: None },
            Err(e) => PromptCount { tokens: prompt::estimate(messages), exact: false, note: Some(e.to_string()) },
        })
    }

    /// Count, pay for and send one request. `max_tokens` defaults to
    /// [`DEFAULT_MAX_TOKENS`] (or the mint's limit if lower); unused output
    /// comes back as change. `prompt_tokens` overrides the count.
    pub async fn ask(&self, model: &ModelId, messages: Vec<ChatMessage>, max_tokens: Option<u32>, prompt_tokens: Option<u64>) -> Result<Reply> {
        let acct = self.account(model).await?;
        let count = match prompt_tokens {
            Some(tokens) => PromptCount { tokens, exact: true, note: Some("set by hand".into()) },
            None => self.count_prompt(model, &messages).await?,
        };
        let max_tokens = max_tokens.unwrap_or_else(|| acct.default_max_tokens());
        if max_tokens > acct.offer.max_output_tokens {
            return Err(WalletError::MaxTokens(max_tokens, acct.offer.max_output_tokens).into());
        }
        let have_in = acct.balance(Direction::Input).await?;
        let have_out = acct.balance(Direction::Output).await?;
        if have_in < count.tokens {
            return Err(ClientError::Invalid(format!("prompt needs {} {model} input units, wallet has {have_in}", count.tokens)));
        }
        if have_out < u64::from(max_tokens) {
            return Err(ClientError::Invalid(format!(
                "output cap {max_tokens} needs {max_tokens} {model} output units, wallet has {have_out}; lower the cap or buy more"
            )));
        }
        let a = acct.ask(messages, count.tokens, max_tokens).await?;
        Ok(Reply {
            content: a.content,
            input_tokens: a.usage.input_tokens,
            output_tokens: a.usage.output_tokens,
            input_paid: a.input_paid,
            output_paid: a.output_paid,
            change: a.change_received,
            count,
        })
    }

    /// A single-turn prompt with an optional system message.
    pub fn messages(system: Option<&str>, user: &str) -> Vec<ChatMessage> {
        let mut m = Vec::new();
        if let Some(s) = system.filter(|s| !s.trim().is_empty()) {
            m.push(ChatMessage { role: Role::System, content: s.to_string() });
        }
        m.push(ChatMessage { role: Role::User, content: user.to_string() });
        m
    }

    /// Take `amount` units out of the wallet as a `cashuB...` token, e.g. to
    /// move them to another device.
    pub async fn send_units(&self, model: &ModelId, dir: Direction, amount: u64) -> Result<String> {
        let acct = self.account(model).await?;
        let w = match dir {
            Direction::Input => &acct.input,
            Direction::Output => &acct.output,
        };
        let token = w.prepare_send(Amount::from(amount), SendOptions::default()).await?.confirm(None).await?;
        Ok(token.to_string())
    }

    /// Add an inference-unit token from this mint (e.g. from
    /// [`Self::send_units`] on another device). Returns `(model, direction, units)`.
    pub async fn receive_units(&self, token: &str) -> Result<(ModelId, Direction, u64)> {
        let token = token.trim();
        let parsed = Token::from_str(token).map_err(|e| ClientError::Invalid(format!("not a Cashu token: {e}")))?;
        let from = parsed.mint_url().map_err(|e| ClientError::Invalid(e.to_string()))?.to_string();
        if !same_url(&from, &self.mint_url) {
            return Err(ClientError::Invalid(format!("token is from {from}, not this mint ({})", self.mint_url)));
        }
        let unit = parsed.unit().ok_or_else(|| ClientError::Invalid("token has no unit".into()))?.to_string();
        let (model, dir) = parse_unit(&unit).ok_or_else(|| ClientError::Invalid(format!("{unit} is not an inference unit")))?;
        let acct = self.account(&model).await?;
        let w = match dir {
            Direction::Input => &acct.input,
            Direction::Output => &acct.output,
        };
        let got = w.receive(token, ReceiveOptions::default()).await?;
        Ok((model, dir, u64::from(got)))
    }
}

/// `qwen3-32b:in` -> (`qwen3-32b`, Input).
pub fn parse_unit(unit: &str) -> Option<(ModelId, Direction)> {
    let (model, suffix) = unit.rsplit_once(':')?;
    let dir = match suffix {
        "in" => Direction::Input,
        "out" => Direction::Output,
        _ => return None,
    };
    Some((ModelId::new(model), dir))
}

/// `in`/`input` or `out`/`output`.
pub fn parse_direction(s: &str) -> Option<Direction> {
    match s.to_ascii_lowercase().as_str() {
        "in" | "input" => Some(Direction::Input),
        "out" | "output" => Some(Direction::Output),
        _ => None,
    }
}

fn normalize_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ClientError::Invalid(format!("mint URL must start with http:// or https:// (got {url:?})")));
    }
    Ok(url.to_string())
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

fn load_or_create_mnemonic(path: &Path) -> Result<bip39::Mnemonic> {
    if path.exists() {
        let words = std::fs::read_to_string(path)?;
        return bip39::Mnemonic::parse(words.trim()).map_err(|e| ClientError::Seed(e.to_string()));
    }
    let m = bip39::Mnemonic::generate(12).map_err(|e| ClientError::Seed(e.to_string()))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, m.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_parse() {
        assert_eq!(parse_unit("qwen3-32b:in"), Some((ModelId::new("qwen3-32b"), Direction::Input)));
        assert_eq!(parse_unit("gemma3-4b:out"), Some((ModelId::new("gemma3-4b"), Direction::Output)));
        assert_eq!(parse_unit("sat"), None);
        assert_eq!(parse_direction("Output"), Some(Direction::Output));
    }

    #[test]
    fn seed_persists() {
        let dir = std::env::temp_dir().join(format!("deduce-seed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("seed.txt");
        let a = load_or_create_mnemonic(&p).unwrap();
        let b = load_or_create_mnemonic(&p).unwrap();
        assert_eq!(a.to_string(), b.to_string());
        assert_eq!(a.word_count(), 12);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
