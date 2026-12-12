use std::sync::Arc;

use deduce_mint::config::MintConfig;
use deduce_mint::ledger::UnverifiedDevLedger;
use deduce_mint::upstream::OpenAiCompatible;
use deduce_mint::{AppState, router};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();

    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "mint.toml".into());
    let dev = args.any(|a| a == "--dev-unverified-ledger");
    let config: MintConfig = toml::from_str(&std::fs::read_to_string(&path)?)?;

    if !dev {
        return Err("the CDK-backed ledger is not built yet; pass --dev-unverified-ledger to run without \
                    verifying tokens (development only)"
            .into());
    }
    tracing::warn!("running with an UNVERIFIED ledger: tokens are not checked or marked spent");

    let api_key = std::env::var(&config.upstream.api_key_env)
        .map_err(|_| format!("set {} to the upstream API key", config.upstream.api_key_env))?;
    let upstream = OpenAiCompatible {
        client: reqwest::Client::new(),
        base_url: config.upstream.base_url.clone(),
        api_key,
    };
    let listen = config.listen;
    let state = Arc::new(AppState { config, ledger: Arc::new(UnverifiedDevLedger), upstream: Arc::new(upstream) });

    tracing::info!(%listen, "deduce mint listening");
    axum::serve(tokio::net::TcpListener::bind(listen).await?, router(state)).await?;
    Ok(())
}
