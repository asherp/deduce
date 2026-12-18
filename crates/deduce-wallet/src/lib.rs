//! Client wallet for one model at one mint.
//!
//! Holds two CDK wallets, one per unit (`<model>:in`, `<model>:out`). Units
//! are bought ahead of time, so buying and spending are separate events
//! that the mint cannot link (blind signatures). Each request carries its
//! own tokens and blank outputs; unused input and output units come back as
//! blinded change and go straight into the local store, with no extra round
//! trip.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use cdk::Amount;
use cdk::nuts::{PaymentMethod, PreMintSecrets, State};
use cdk::wallet::{ReceiveOptions, SendOptions, Wallet};
use cdk_common::common::ProofInfo;
use cdk_common::database::WalletDatabase;
use cdk_common::dhke::construct_proofs;
use deduce_core::transport::Transport;
use deduce_protocol::{
    API_PREFIX, BuyRequest, BuyResponse, ChatMessage, Direction, MintInfo, ModelId, ModelOffer, RedeemRequest, RedeemResponse,
};
use thiserror::Error;

pub use cdk::wallet::MintQuote;

/// Output cap the wallet prepays when the caller sets none. A fragment's
/// answer is usually short; whatever it does not use comes back as change,
/// so a generous cap costs only the units held in flight.
pub const DEFAULT_MAX_TOKENS: u32 = 512;

#[derive(Debug, Error)]
pub enum WalletError {
    #[error("cashu wallet: {0}")]
    Cdk(#[from] cdk::Error),
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("mint does not offer {0}")]
    NoOffer(ModelId),
    #[error("max_tokens {0} above the mint's limit {1}")]
    MaxTokens(u32, u32),
    #[error("mint refused the request ({status}): {body}")]
    Refused { status: u16, body: String },
    #[error("bad change from mint: {0}")]
    BadChange(String),
}

/// Build the HTTP client for a transport. Tor uses `socks5h` so DNS also
/// goes through Tor.
pub fn http_client(t: &Transport) -> Result<reqwest::Client, WalletError> {
    let b = reqwest::Client::builder();
    let b = match t {
        Transport::Tor { socks_url, .. } => b.proxy(reqwest::Proxy::all(socks_url)?),
        Transport::Relay { url } => b.proxy(reqwest::Proxy::all(url)?),
        Transport::Direct => b,
    };
    #[cfg(target_os = "android")]
    let b = b.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|c| reqwest::Certificate::from_der(c).ok()),
    );
    Ok(b.build()?)
}

/// Result of one paid request.
#[derive(Debug, Clone)]
pub struct Answer {
    pub content: String,
    pub usage: deduce_protocol::Usage,
    /// What the mint says it charged.
    pub bill: deduce_protocol::Bill,
    pub input_paid: u64,
    pub output_paid: u64,
    /// Output units returned.
    pub change_received: u64,
    /// Input units returned.
    pub input_change_received: u64,
}

pub struct ModelAccount {
    pub mint_url: String,
    pub offer: ModelOffer,
    pub input: Wallet,
    pub output: Wallet,
    http: reqwest::Client,
}

impl ModelAccount {
    /// Fetch the mint's offer for `model` and open wallets for both units.
    pub async fn open(
        mint_url: &str,
        model: &ModelId,
        store: Arc<dyn WalletDatabase<cdk_common::database::Error> + Send + Sync>,
        seed: [u8; 64],
        http: reqwest::Client,
    ) -> Result<Self, WalletError> {
        let base = mint_url.trim_end_matches('/');
        let info: MintInfo = http.get(format!("{base}{API_PREFIX}/info")).send().await?.error_for_status()?.json().await?;
        let offer = info.offer(model).cloned().ok_or_else(|| WalletError::NoOffer(model.clone()))?;
        Self::from_offer(base, offer, store, seed, http)
    }

    /// Open wallets for an offer already fetched from the mint's info, so a
    /// client holding several models does not refetch it per model.
    pub fn from_offer(
        mint_url: &str,
        offer: ModelOffer,
        store: Arc<dyn WalletDatabase<cdk_common::database::Error> + Send + Sync>,
        seed: [u8; 64],
        http: reqwest::Client,
    ) -> Result<Self, WalletError> {
        let base = mint_url.trim_end_matches('/');
        let input = Wallet::new(base, Direction::Input.unit_for(&offer.model), store.clone(), seed, None)?;
        let output = Wallet::new(base, Direction::Output.unit_for(&offer.model), store, seed, None)?;
        Ok(Self { mint_url: base.to_string(), offer, input, output, http })
    }

    #[doc(hidden)]
    pub fn wallet_for_tests(&self, dir: Direction) -> &Wallet {
        self.wallet(dir)
    }

    fn wallet(&self, dir: Direction) -> &Wallet {
        match dir {
            Direction::Input => &self.input,
            Direction::Output => &self.output,
        }
    }

    /// Ask the mint for an invoice for `units` of one direction. The user
    /// pays `quote.request`, then calls [`Self::claim`].
    pub async fn quote(&self, dir: Direction, units: u64) -> Result<MintQuote, WalletError> {
        Ok(self.wallet(dir).mint_quote(PaymentMethod::BOLT11, Some(Amount::from(units)), None, None).await?)
    }

    /// Wait for a quote to be paid and mint the units.
    pub async fn claim(&self, dir: Direction, quote: MintQuote, timeout: Duration) -> Result<u64, WalletError> {
        let proofs = self
            .wallet(dir)
            .wait_and_mint_quote(quote, Default::default(), Default::default(), timeout)
            .await?;
        Ok(proofs.iter().map(|p| u64::from(p.amount)).sum())
    }

    /// Buy units with an ecash token from one of the mint's accepted mints
    /// (see `MintInfo::accepted_mints`), or with a voucher the node wrote.
    /// Returns units received.
    pub async fn buy_with_ecash(&self, dir: Direction, payment_token: &str) -> Result<u64, WalletError> {
        let msat = match deduce_protocol::voucher_msat(payment_token) {
            Some(msat) => msat,
            None => {
                let token = cdk::nuts::Token::from_str(payment_token).map_err(cdk::Error::from)?;
                u64::from(token.value().map_err(cdk::Error::from)?) * 1000
            }
        };
        let max_units = deduce_protocol::units_for_msat(msat, self.offer.terms(dir).msat_per_mtok);
        let wallet = self.wallet(dir);
        let keyset = wallet.active_keyset().await?;
        // One blank per bit of the largest possible purchase.
        let blanks = PreMintSecrets::blank(keyset.id, Amount::from(max_units.max(2) * 2 - 1)).map_err(cdk::Error::from)?;
        let req = BuyRequest {
            model: self.offer.model.clone(),
            direction: dir,
            payment_token: payment_token.to_string(),
            outputs: blanks.blinded_messages(),
        };
        let r = self.http.post(format!("{}{API_PREFIX}/buy", self.mint_url)).json(&req).send().await?;
        if !r.status().is_success() {
            return Err(WalletError::Refused { status: r.status().as_u16(), body: r.text().await.unwrap_or_default() });
        }
        let resp: BuyResponse = r.json().await?;
        self.store_signed(wallet, &resp.signatures, resp.units, &blanks, &keyset.keys).await
    }

    pub async fn balance(&self, dir: Direction) -> Result<u64, WalletError> {
        Ok(self.wallet(dir).total_balance().await?.into())
    }

    /// The cap [`Self::ask_default`] uses: [`DEFAULT_MAX_TOKENS`], or the
    /// mint's own limit if that is lower.
    pub fn default_max_tokens(&self) -> u32 {
        DEFAULT_MAX_TOKENS.min(self.offer.max_output_tokens)
    }

    /// [`Self::ask`] with the default output cap.
    pub async fn ask_default(&self, messages: Vec<ChatMessage>, prompt_tokens: u64) -> Result<Answer, WalletError> {
        self.ask(messages, prompt_tokens, self.default_max_tokens()).await
    }

    /// Pay for and send one fragment. `prompt_tokens` input units are paid:
    /// the prompt as counted with the model's tokenizer (or an estimate);
    /// whatever the bill does not use, such as the cache discount, comes
    /// back as input change. Output is paid for `max_tokens`.
    pub async fn ask(
        &self,
        messages: Vec<ChatMessage>,
        prompt_tokens: u64,
        max_tokens: u32,
    ) -> Result<Answer, WalletError> {
        if max_tokens > self.offer.max_output_tokens {
            return Err(WalletError::MaxTokens(max_tokens, self.offer.max_output_tokens));
        }
        // One unit per token: prepay the whole output cap.
        let output_units = u64::from(max_tokens);

        let input_token = self.input.prepare_send(Amount::from(prompt_tokens), SendOptions::default()).await?.confirm(None).await?.to_string();
        let output_token = match self.output.prepare_send(Amount::from(output_units), SendOptions::default()).await {
            Ok(p) => p.confirm(None).await?.to_string(),
            Err(e) => {
                let _ = self.input.receive(&input_token, ReceiveOptions::default()).await;
                return Err(e.into());
            }
        };

        let keyset = self.output.active_keyset().await?;
        let blanks = PreMintSecrets::blank(keyset.id, Amount::from(output_units)).map_err(cdk::Error::from)?;
        let in_keyset = self.input.active_keyset().await?;
        let in_blanks = PreMintSecrets::blank(in_keyset.id, Amount::from(prompt_tokens.max(1))).map_err(cdk::Error::from)?;
        let req = RedeemRequest {
            model: self.offer.model.clone(),
            messages,
            input_token: input_token.clone(),
            output_token: output_token.clone(),
            max_tokens,
            change_outputs: blanks.blinded_messages(),
            input_change_outputs: in_blanks.blinded_messages(),
        };

        let resp = self.http.post(format!("{}{API_PREFIX}/chat", self.mint_url)).json(&req).send().await;
        let resp = match resp {
            Ok(r) if r.status().is_success() => r.json::<RedeemResponse>().await?,
            other => {
                // If the mint released the tokens (e.g. upstream failed), take
                // them back. If it kept them, these calls fail harmlessly.
                let _ = self.input.receive(&input_token, ReceiveOptions::default()).await;
                let _ = self.output.receive(&output_token, ReceiveOptions::default()).await;
                return Err(match other {
                    Ok(r) => WalletError::Refused { status: r.status().as_u16(), body: r.text().await.unwrap_or_default() },
                    Err(e) => e.into(),
                });
            }
        };

        let change_received = self.store_signed(&self.output, &resp.change, resp.change_amount, &blanks, &keyset.keys).await?;
        let input_change_received =
            self.store_signed(&self.input, &resp.input_change, resp.input_change_amount, &in_blanks, &in_keyset.keys).await?;
        Ok(Answer {
            content: resp.content,
            usage: resp.usage,
            bill: resp.bill,
            input_paid: prompt_tokens,
            output_paid: output_units,
            change_received,
            input_change_received,
        })
    }

    /// Unblind signatures on blank outputs and add the proofs to `wallet`.
    async fn store_signed(
        &self,
        wallet: &Wallet,
        sigs: &[cdk::nuts::BlindSignature],
        announced: u64,
        blanks: &PreMintSecrets,
        keys: &cdk::nuts::Keys,
    ) -> Result<u64, WalletError> {
        if sigs.is_empty() {
            return Ok(0);
        }
        let n = sigs.len();
        if n > blanks.secrets.len() {
            return Err(WalletError::BadChange(format!("{n} signatures for {} outputs", blanks.secrets.len())));
        }
        let proofs = construct_proofs(sigs.to_vec(), blanks.rs()[..n].to_vec(), blanks.secrets()[..n].to_vec(), keys)
            .map_err(|e| WalletError::BadChange(e.to_string()))?;
        let total: u64 = proofs.iter().map(|p| u64::from(p.amount)).sum();
        if total != announced {
            return Err(WalletError::BadChange(format!("signed {total}, announced {announced}")));
        }
        let unit = wallet.unit.clone();
        let infos = proofs
            .into_iter()
            .map(|p| ProofInfo::new(p, wallet.mint_url.clone(), State::Unspent, unit.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| WalletError::BadChange(e.to_string()))?;
        wallet.localstore.update_proofs(infos, vec![]).await.map_err(|e| WalletError::BadChange(e.to_string()))?;
        Ok(total)
    }
}
