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
//! - `prefix-log.json` and `billing-flags.json`: see [`ledger`]. Every bill
//!   is recomputed with the shared rule in `deduce-billing` and checked
//!   against the change that came back.
//!
//! Switching mints is opening a new `Client` on the same directory: the
//! store keys proofs by mint and unit, so balances at other mints stay.

pub mod ledger;
pub mod split;

/// Prompt counting, shared with the mint.
pub use deduce_billing::prompt;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use cdk::Amount;
use cdk::nuts::Token;
use cdk::wallet::{ReceiveOptions, SendOptions};
use cdk_sqlite::WalletSqliteDatabase;
use deduce_billing::{Biller, CLOCK_SLACK_SECS, Expected, Prepared};
use deduce_core::transport::Transport;
use deduce_protocol::accounting::input_units;
use deduce_protocol::{API_PREFIX, Bill, ChatMessage, Direction, MintInfo, ModelId, ModelOffer, Role};
use deduce_wallet::{ModelAccount, WalletError, http_client};
use tokio::sync::Mutex;

pub use deduce_protocol;
pub use deduce_wallet::DEFAULT_MAX_TOKENS;
pub use ledger::BillingFlag;
pub use prompt::PromptCounter;
pub use split::{SentFragment, SplitOptions, SplitReply};
pub use deduce_core;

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
    /// The model on the phone failed (load, plan, answer or stitch).
    #[error("{0}")]
    Local(String),
}

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

/// Units held for one model at the current mint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balance {
    pub model: ModelId,
    pub input: u64,
    pub output: u64,
}

/// A prompt counted, and what it should cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCount {
    /// Input units paid up front: the whole prompt at the uncached rate.
    pub tokens: u64,
    /// True when counted with the model's tokenizer and chat template; false
    /// for a deliberately high estimate.
    pub exact: bool,
    /// Why the count is an estimate, if it is.
    pub note: Option<String>,
    /// Prompt tokens the mint must bill as cached, by this wallet's own
    /// history with it. The mint may grant more (other users), never fewer.
    pub cached: u64,
    /// Input units the bill should come to at most; the rest of `tokens`
    /// comes back as change.
    pub input_units: u64,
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
    /// Input units returned as blinded change.
    pub input_change: u64,
    /// What the mint says it charged.
    pub bill: Bill,
    pub count: PromptCount,
    /// Where the bill broke the mint's published rule. Each is also saved
    /// as a [`BillingFlag`] against the mint.
    pub problems: Vec<String>,
}

pub struct Client {
    mint_url: String,
    data_dir: PathBuf,
    seed: [u8; 64],
    store: Arc<WalletSqliteDatabase>,
    http: reqwest::Client,
    info: Mutex<Option<MintInfo>>,
    counters: Mutex<HashMap<String, Arc<PromptCounter>>>,
    ledger: Mutex<ledger::LocalLedger>,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A prompt counted for one request.
struct Counted {
    count: PromptCount,
    prepared: Option<(Biller, Prepared)>,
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
            data_dir: data_dir.clone(),
            seed,
            store: Arc::new(store),
            http: http_client(transport)?,
            info: Mutex::new(None),
            counters: Mutex::new(HashMap::new()),
            ledger: Mutex::new(ledger::LocalLedger::new(&data_dir)),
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
        if deduce_protocol::voucher_msat(token).is_some() {
            // Only the node that wrote it can check a voucher.
            return Ok(self.account(model).await?.buy_with_ecash(dir, token).await?);
        }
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

    /// Count `messages` on `model` and predict the input bill from this
    /// wallet's history with the mint.
    pub async fn count_prompt(&self, model: &ModelId, messages: &[ChatMessage]) -> Result<PromptCount> {
        Ok(self.count(model, messages, unix_now()).await?.count)
    }

    async fn counter(&self, offer: &ModelOffer) -> std::result::Result<Option<Arc<PromptCounter>>, prompt::PromptError> {
        let Some((repo, rev)) = prompt::hub_repo(&offer.tokenizer) else {
            return Ok(None);
        };
        let key = format!("{repo}@{}", rev.unwrap_or("main"));
        let mut cache = self.counters.lock().await;
        if let Some(c) = cache.get(&key) {
            return Ok(Some(c.clone()));
        }
        let c = Arc::new(PromptCounter::fetch(&self.http, repo, rev, &self.data_dir.join("tokenizers")).await?);
        cache.insert(key, c.clone());
        Ok(Some(c))
    }

    async fn count(&self, model: &ModelId, messages: &[ChatMessage], now: u64) -> Result<Counted> {
        let info = self.info().await?;
        let offer = info.offer(model).ok_or_else(|| ClientError::NoOffer(model.to_string()))?;
        let estimate = |note: String| {
            let tokens = prompt::estimate(messages);
            Counted { count: PromptCount { tokens, exact: false, note: Some(note), cached: 0, input_units: tokens }, prepared: None }
        };
        let counter = match self.counter(offer).await {
            Ok(Some(c)) => c,
            Ok(None) => return Ok(estimate("the mint lists no public tokenizer for this model".into())),
            Err(e) => return Ok(estimate(e.to_string())),
        };
        // Render with the template the mint publishes, so both sides count alike.
        let counter = match &offer.chat_template {
            Some(t) if counter.template() != Some(t.as_str()) => {
                Arc::new((*counter).clone().with_template(Some(t.clone())))
            }
            _ => counter,
        };
        let biller = Biller::new(counter, offer.cache.clone());
        let prepared = match biller.prepare(messages) {
            Ok(p) => p,
            Err(e) => return Ok(estimate(e.to_string())),
        };
        let log = self.ledger.lock().await.prefix_log(&self.mint_url, model);
        let cached = biller.cached(&log, &prepared, now, CLOCK_SLACK_SECS);
        let count = PromptCount {
            tokens: prepared.prompt_tokens,
            exact: true,
            note: None,
            cached,
            input_units: input_units(prepared.prompt_tokens, cached, offer.cache.as_ref()),
        };
        Ok(Counted { count, prepared: Some((biller, prepared)) })
    }

    /// Count, pay for and send one request, then check the bill. Input is
    /// paid for the whole prompt; the cache discount and any overcount come
    /// back as input change. `max_tokens` defaults to [`DEFAULT_MAX_TOKENS`]
    /// (or the mint's limit if lower); unused output comes back as change.
    /// `prompt_tokens` overrides the count (and skips the prompt check).
    pub async fn ask(&self, model: &ModelId, messages: Vec<ChatMessage>, max_tokens: Option<u32>, prompt_tokens: Option<u64>) -> Result<Reply> {
        let acct = self.account(model).await?;
        let sent_at = unix_now();
        let counted = match prompt_tokens {
            Some(tokens) => Counted {
                count: PromptCount { tokens, exact: true, note: Some("set by hand".into()), cached: 0, input_units: tokens },
                prepared: None,
            },
            None => self.count(model, &messages, sent_at).await?,
        };
        let count = counted.count;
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
        let a = acct.ask(messages.clone(), count.tokens, max_tokens).await?;

        let expected = Expected {
            prompt_tokens: counted.prepared.as_ref().map(|(_, p)| p.prompt_tokens),
            min_cached: count.cached,
            input_paid: a.input_paid,
            output_paid: a.output_paid,
            max_tokens,
        };
        let problems = deduce_billing::check(&expected, acct.offer.cache.as_ref(), &a.bill, a.input_change_received, a.change_received);
        {
            let ledger = self.ledger.lock().await;
            if let (Some((biller, prepared)), Some(rules)) = (&counted.prepared, &acct.offer.cache) {
                let served = biller.served(&messages, prepared, &a.content);
                ledger.record(&self.mint_url, model, &served, sent_at, rules.ttl_secs)?;
            }
            if !problems.is_empty() {
                ledger.flag(BillingFlag { mint_url: self.mint_url.clone(), model: model.clone(), at: sent_at, problems: problems.clone() })?;
            }
        }
        Ok(Reply {
            content: a.content,
            input_tokens: a.usage.input_tokens,
            output_tokens: a.usage.output_tokens,
            input_paid: a.input_paid,
            output_paid: a.output_paid,
            change: a.change_received,
            input_change: a.input_change_received,
            bill: a.bill,
            count,
            problems,
        })
    }

    /// Bills from this mint (or every mint) that broke the published rule.
    pub async fn billing_flags(&self, all_mints: bool) -> Vec<BillingFlag> {
        self.ledger.lock().await.flags((!all_mints).then_some(self.mint_url.as_str()))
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
