//! Building and serving a provider node: a CDK mint with two keysets per
//! model, plus the deduce inference API on the same port.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use cdk::Mint;
use cdk::mint::{MintBuilder, MintMeltLimits, UnitConfig};
use cdk_common::common::FeeReserve;
use cdk_sqlite::MintSqliteDatabase;
use cdk_common::nut00::KnownMethod;
use cdk_common::nuts::{CurrencyUnit, PaymentMethod};
use cdk_common::payment::DynMintPayment;
use cdk_fake_wallet::FakeWallet;
use deduce_billing::{Biller, PromptCounter};
use deduce_protocol::{Direction, ModelId, TokenizerRef};

use crate::config::MintConfig;
use crate::ledger::CdkLedger;
use crate::pricing::PricedPayment;
use crate::treasury::Treasury;
use crate::upstream::Upstream;
use crate::{AppState, router};

/// How users pay for inference units.
pub enum Payments {
    /// Ecash from the mints in `accepted_mints`, via `POST /v1/deduce/buy`.
    /// No Lightning node needed.
    AcceptedEcash,
    /// Fake Lightning backend (NUT-04 mint quotes): every invoice is paid
    /// instantly. Development only; a real backend slots in here later.
    FakeLightning,
}

/// Build and start a mint with an input and an output keyset per model.
pub async fn build_mint(
    config: &MintConfig,
    db: Arc<MintSqliteDatabase>,
    seed: &[u8],
    payments: Payments,
) -> Result<Arc<Mint>, cdk::Error> {
    let mut builder = MintBuilder::new(db.clone() as _)
        .with_name(config.name.clone())
        .with_description(format!("deduce inference mint: {}", config.name));
    for m in &config.models {
        for dir in [Direction::Input, Direction::Output] {
            let unit = dir.unit_for(&m.model);
            if let Payments::AcceptedEcash = payments {
                builder.configure_unit(unit, UnitConfig { amounts: (0..32).map(|i| 1u64 << i).collect(), input_fee_ppk: 0 })?;
                continue;
            }
            let lightning: DynMintPayment = match payments {
                Payments::AcceptedEcash => unreachable!(),
                Payments::FakeLightning => Arc::new(FakeWallet::new(
                    FeeReserve { min_fee_reserve: 1.into(), percent_fee_reserve: 1.0 },
                    HashMap::default(),
                    HashSet::default(),
                    0,
                    CurrencyUnit::Msat,
                )),
            };
            let processor = Arc::new(PricedPayment {
                inner: lightning,
                unit: unit.clone(),
                msat_per_mtok: m.terms(dir).msat_per_mtok,
            });
            builder
                .add_payment_processor(
                    unit,
                    PaymentMethod::Known(KnownMethod::Bolt11),
                    MintMeltLimits::new(1, 1_000_000),
                    processor,
                )
                .await?;
        }
    }
    let mint = builder.build_with_seed(db as _, seed).await?;
    mint.start().await?;
    Ok(Arc::new(mint))
}

/// The full HTTP app: Cashu NUT endpoints plus `/v1/deduce/*`.
pub async fn app(
    config: MintConfig,
    mint: Arc<Mint>,
    upstream: Arc<dyn Upstream>,
    treasury: Arc<dyn Treasury>,
) -> Result<Router, String> {
    Ok(app_with_state(config, mint, upstream, treasury).await?.0)
}

/// [`app`], plus the state behind it (e.g. to inspect the prefix logs).
pub async fn app_with_state(
    config: MintConfig,
    mint: Arc<Mint>,
    upstream: Arc<dyn Upstream>,
    treasury: Arc<dyn Treasury>,
) -> Result<(Router, Arc<AppState>), String> {
    let cashu = cdk_axum::create_mint_router(mint.clone(), vec!["bolt11".into()]).await.map_err(|e| e.to_string())?;
    let billers = load_billers(&config).await?;
    let state = Arc::new(AppState::new(config, Arc::new(CdkLedger { mint }), upstream, treasury, billers));
    Ok((cashu.merge(router(state.clone())), state))
}

/// Prompt counters for the models the mint counts itself: from
/// `tokenizer_dir`, or fetched from the hub into `tokenizer_cache`.
pub async fn load_billers(config: &MintConfig) -> Result<HashMap<ModelId, Biller>, String> {
    let http = reqwest::Client::new();
    let mut out = HashMap::new();
    for m in config.models.iter().filter(|m| m.counts_locally()) {
        let counter = match (&m.tokenizer_dir, &m.tokenizer) {
            (Some(dir), _) => PromptCounter::load(Path::new(dir)),
            (None, TokenizerRef::HuggingFace { repo, revision }) => {
                PromptCounter::fetch(&http, repo, revision.as_deref(), Path::new(&config.tokenizer_cache)).await
            }
            (None, _) => return Err(format!("{}: cache rules need a public tokenizer (hugging_face or tokenizer_dir)", m.model)),
        }
        .map_err(|e| format!("{}: {e}", m.model))?
        .with_template(m.chat_template.clone());
        if counter.template().is_none() {
            return Err(format!("{}: no chat template; set chat_template", m.model));
        }
        out.insert(m.model.clone(), Biller::new(Arc::new(counter), m.cache.clone()));
    }
    Ok(out)
}
