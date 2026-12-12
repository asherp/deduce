use std::path::Path;
use std::sync::Arc;

use deduce_mint::config::MintConfig;
use deduce_mint::node::{Payments, app, build_mint};
use deduce_mint::upstream::OpenAiCompatible;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();

    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "mint.toml".into());
    let fake = args.any(|a| a == "--dev-fake-payments");
    let config: MintConfig = toml::from_str(&std::fs::read_to_string(&path)?)?;

    if !fake {
        return Err("no real payment backend yet; pass --dev-fake-payments to issue units against a fake \
                    Lightning backend (development only)"
            .into());
    }
    tracing::warn!("fake payments: every invoice is treated as paid");

    let api_key = std::env::var(&config.upstream.api_key_env)
        .map_err(|_| format!("set {} to the upstream API key", config.upstream.api_key_env))?;
    let upstream = Arc::new(OpenAiCompatible {
        client: reqwest::Client::new(),
        base_url: config.upstream.base_url.clone(),
        api_key,
    });

    let db = Arc::new(cdk_sqlite::MintSqliteDatabase::new(config.db_path.as_str()).await?);
    let seed = load_or_create_seed(Path::new(&config.seed_path))?;
    let mint = build_mint(&config, db, &seed, Payments::Fake).await?;

    let listen = config.listen;
    let router = app(config, mint, upstream).await?;
    tracing::info!(%listen, "deduce mint listening");
    axum::serve(tokio::net::TcpListener::bind(listen).await?, router).await?;
    Ok(())
}

/// The mint's signing keys derive from this seed. Keep it secret and backed up.
fn load_or_create_seed(path: &Path) -> std::io::Result<[u8; 64]> {
    if let Ok(bytes) = std::fs::read(path) {
        return bytes.try_into().map_err(|_| std::io::Error::other("seed file must be 64 bytes"));
    }
    let seed: [u8; 64] = rand::random();
    std::fs::write(path, seed)?;
    Ok(seed)
}
