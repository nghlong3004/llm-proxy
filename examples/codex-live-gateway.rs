//! Explicitly authorized live smoke host, not an alternative server command.
//! Uses the normal account store without printing credentials or payloads, a
//! random loopback port and no persisted config changes.
use anyhow::{Context, Result, bail};
use llm_proxy::{
    adapters::outbound::accounts::Store, adapters::outbound::codex::client::Codex, config::Config,
    ports::llm_provider::ProviderRegistry,
};
use std::{path::PathBuf, sync::Arc};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--allow-live") {
        bail!("Requires --allow-live STATE_DIR MODEL [CLIENT_MODEL]");
    }
    let root = PathBuf::from(args.next().context("Missing state directory")?);
    let model = args.next().context("Missing model")?;
    let client_model = args.next();
    if args.next().is_some() {
        bail!("Unexpected argument");
    }
    let (store, mut config) = tokio::task::spawn_blocking(move || {
        let config = Config::load(&root)?;
        Ok::<_, anyhow::Error>((Store::open(&root)?, config))
    })
    .await??;
    // Use the requested test model without changing any saved config.
    config.default_provider = "codex".into();
    config.providers.codex.models.clear();
    config
        .providers
        .codex
        .models
        .insert(client_model.unwrap_or_else(|| model.clone()), model);
    config.validate()?;
    let provider_store = store.clone();
    let provider_config = config.providers.codex.clone();
    let codex =
        tokio::task::spawn_blocking(move || Codex::new(provider_store, provider_config)).await??;
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(codex));
    let state = llm_proxy::bootstrap::http_state(store, config, providers);
    let shutdown = state.clone();
    let providers = state.application.providers.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, llm_proxy::adapters::inbound::http::router(state))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.shutdown();
        })
        .await?;
    providers.shutdown().await;
    Ok(())
}
