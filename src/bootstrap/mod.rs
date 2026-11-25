//! Composition root for concrete adapters and the proxy process lifecycle.
use crate::{
    accounts::{Account, Registry, Store},
    adapters::{
        inbound::http::{AppState, anthropic::Anthropic, router},
        outbound::{
            agy::client::Agy,
            claude_web::{ClaudeWeb, ClaudeWebAccountUsage},
            codex::{CodexTokenEstimator, client::Codex},
        },
    },
    application::{Application, account_commands},
    authentication::AuthClient,
    config::{self, Config},
    ports::llm_provider::ProviderRegistry,
};
use anyhow::{Context, Result};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

pub enum LoginMethod {
    Browser,
    DeviceCode,
}

pub async fn open_store(state_dir: Option<PathBuf>) -> Result<Store> {
    let directory = state_dir.map(Ok).unwrap_or_else(config::state_dir)?;
    tokio::task::spawn_blocking(move || Store::open(directory)).await?
}

/// Legacy raw list serialization remains at the concrete CLI composition boundary.
pub async fn list_accounts(store: Store) -> Result<Registry> {
    tokio::task::spawn_blocking(move || store.list()).await?
}

pub async fn login(store: Store, name: String, method: LoginMethod) -> Result<Account> {
    login_provider(store, "codex".into(), name, method).await
}

pub async fn login_provider(
    store: Store,
    provider: String,
    name: String,
    method: LoginMethod,
) -> Result<Account> {
    anyhow::ensure!(
        matches!(provider.as_str(), "codex" | "agy"),
        "Unsupported login provider; available: codex, agy"
    );
    anyhow::ensure!(
        provider != "agy" || matches!(method, LoginMethod::Browser),
        "Antigravity does not support device-code login; use accounts add agy --name NAME"
    );
    let agy = provider == "agy";
    let state_dir = store.root().to_owned();
    account_commands::login_for(store, provider, name, async move {
        if agy {
            return AuthClient::agy_with_state_dir(&state_dir)?
                .agy_browser_login()
                .await;
        }
        let auth = AuthClient::new()?;
        match method {
            LoginMethod::Browser => auth.browser_login().await,
            LoginMethod::DeviceCode => auth.device_login().await,
        }
    })
    .await
}

pub async fn login_claude_web(
    store: Store,
    name: String,
    session: String,
    organization: Option<uuid::Uuid>,
) -> Result<Account> {
    let auth_store = store.clone();
    account_commands::login_for(
        store,
        config::CLAUDE_WEB_PROVIDER.into(),
        name,
        async move {
            let client = tokio::task::spawn_blocking(move || ClaudeWeb::new(auth_store)).await??;
            Ok(client.authenticate(session, organization).await?)
        },
    )
    .await
}

async fn account_usage_service(
    store: Store,
    live: bool,
) -> std::result::Result<
    crate::application::account_usage::AccountUsageService,
    crate::domain::account_usage::UsageError,
> {
    use crate::{
        adapters::outbound::codex::account_usage::CodexAccountUsage,
        application::account_usage::AccountUsageService, domain::account_usage::UsageError,
    };
    let implementation = if live {
        let client_store = store.clone();
        tokio::task::spawn_blocking(move || {
            let config =
                Config::load(client_store.root()).map_err(|_| UsageError::Configuration)?;
            config::validate_endpoint(&config.codex_account_endpoint)
                .map_err(|_| UsageError::Configuration)?;
            let auth = AuthClient::new().map_err(|_| UsageError::Configuration)?;
            CodexAccountUsage::with_auth(client_store, config.codex_account_endpoint, auth)
        })
        .await
        .map_err(|_| UsageError::Configuration)??
    } else {
        CodexAccountUsage::cached()
    };
    Ok(AccountUsageService::new(
        store,
        vec![
            Arc::new(implementation),
            Arc::new(crate::adapters::outbound::agy::account_usage::AgyAccountUsage),
            Arc::new(ClaudeWebAccountUsage),
        ],
    ))
}

pub async fn account_status(
    store: Store,
    provider: Option<String>,
    refresh: bool,
) -> std::result::Result<
    crate::domain::account_usage::StatusReport,
    crate::domain::account_usage::UsageError,
> {
    use crate::domain::account_usage::UsageError;
    let codex_live = refresh && matches!(provider.as_deref(), None | Some("codex"));
    let service = account_usage_service(store, codex_live).await?;
    let result = tokio::select! {
        result = service.status(provider.as_deref(), refresh) => result,
        _ = tokio::signal::ctrl_c() => Err(UsageError::Interrupted),
    };
    service.shutdown().await;
    result
}

pub async fn reset_quota(
    store: Store,
    provider: String,
    id: String,
    confirm: bool,
    retry: Option<String>,
) -> std::result::Result<
    crate::domain::account_usage::ResetReport,
    crate::domain::account_usage::UsageError,
> {
    use crate::domain::account_usage::UsageError;
    if provider != "codex" {
        return Err(UsageError::Unsupported);
    }
    let service = account_usage_service(store, true).await?;
    let result = tokio::select! {
        result = service.reset(&provider, &id, confirm, retry.as_deref()) => result,
        _ = tokio::signal::ctrl_c() => Err(UsageError::Interrupted),
    };
    service.shutdown().await;
    result
}

pub fn http_state(store: Store, config: Config, providers: ProviderRegistry) -> AppState {
    let application = Application::new(store, config, providers, Arc::new(CodexTokenEstimator));
    AppState::new(application, Arc::new(Anthropic))
}

pub async fn use_provider(directory: &std::path::Path, provider: &str) -> Result<()> {
    #[cfg(unix)]
    return crate::adapters::inbound::control::select_provider(directory, provider).await;

    #[cfg(not(unix))]
    {
        let _ = (directory, provider);
        anyhow::bail!("Live provider switching requires a Unix platform");
    }
}

pub async fn serve(
    store: Store,
    default_model: Option<String>,
    listen_address: Option<IpAddr>,
    listen_port: Option<u16>,
) -> Result<()> {
    let config_store = store.clone();
    let mut config =
        tokio::task::spawn_blocking(move || Config::load(config_store.root())).await??;
    if let Some(model) = default_model {
        config.default_model = Some(model);
    }
    if let Some(address) = listen_address {
        config.listen_address = address;
    }
    if let Some(port) = listen_port {
        config.listen_port = port;
    }
    config.validate()?;
    let log_directory = store.root().to_owned();
    let log_level = config.log_level.clone();
    let _log_guard =
        tokio::task::spawn_blocking(move || crate::logging::initialize(&log_directory, &log_level))
            .await??;
    let mut providers = ProviderRegistry::default();
    let provider_store = store.clone();
    let provider_config = Arc::new(config.clone());
    let codex =
        tokio::task::spawn_blocking(move || Codex::new(provider_store, provider_config)).await??;
    providers.register(Arc::new(codex));
    let provider_store = store.clone();
    let provider_config = Arc::new(config.clone());
    let agy =
        tokio::task::spawn_blocking(move || Agy::new(provider_store, provider_config)).await??;
    providers.register(Arc::new(agy));
    let provider_store = store.clone();
    let claude_web = tokio::task::spawn_blocking(move || ClaudeWeb::new(provider_store)).await??;
    providers.register(Arc::new(claude_web));
    providers.get(&config.default_provider)?;
    for policy in config.models.values() {
        if let Some(provider) = &policy.provider {
            providers.get(provider)?;
        }
    }
    if let Some(provider) = &config.auto_review.provider {
        providers.get(provider)?;
    }
    let address = SocketAddr::new(config.listen_address, config.listen_port);
    #[cfg(unix)]
    let control_dir = store.root().to_owned();
    let state = http_state(store, config, providers);
    let shutdown = state.clone();
    let application = state.application.clone();
    let providers = state.application.providers.clone();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("Cannot listen on {address}"))?;
    #[cfg(unix)]
    let control = crate::adapters::inbound::control::Control::bind(control_dir).await?;
    println!("llm-proxy listening at http://{address}");
    tracing::info!(
        listen_address = %address.ip(),
        listen_port = address.port(),
        provider = %state.application.config.default_provider,
        default_model = ?state.application.config.default_model,
        event = "proxy_started"
    );
    let server = axum::serve(listener, router(state)).with_graceful_shutdown(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            shutdown.shutdown();
        }
    });
    #[cfg(unix)]
    let result = if let Some(control) = &control {
        tokio::select! {
            result = async { server.await } => result.context("Proxy listener failed"),
            result = control.serve(application.clone()) => result.context("Proxy control listener failed"),
        }
    } else {
        server.await.context("Proxy listener failed")
    };
    #[cfg(not(unix))]
    let result = server.await.context("Proxy listener failed");
    application.shutdown();
    #[cfg(unix)]
    let control_closed = match control {
        Some(control) => control.close().await,
        None => Ok(()),
    };
    providers.shutdown().await;
    tracing::info!(event = "proxy_stopped");
    result?;
    #[cfg(unix)]
    control_closed?;
    Ok(())
}
