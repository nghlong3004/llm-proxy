//! Composition root for concrete adapters and the proxy process lifecycle.
mod selection;
use crate::{
    adapters::{
        inbound::http::{AppState, anthropic::Messages, openai::Responses, router},
        outbound::{
            accounts::{Registry, Store},
            codex::{auth::AuthClient, client::Codex},
            token_estimator::LocalTokenEstimator,
        },
    },
    application::{Application, account_commands},
    config::{self, Config},
    domain::{RequestPurpose, account::AccountSnapshot},
    ports::{llm_provider::ProviderRegistry, request_routing::RequestRoute},
};
use anyhow::{Context, Result};
pub use selection::use_provider;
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

pub async fn login(store: Store, name: String, method: LoginMethod) -> Result<AccountSnapshot> {
    account_commands::login(store, "codex".into(), name, async move {
        let auth = tokio::task::spawn_blocking(AuthClient::new).await??;
        match method {
            LoginMethod::Browser => auth.browser_login().await,
            LoginMethod::DeviceCode => auth.device_login().await,
        }
    })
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
            crate::adapters::outbound::http::validate_endpoint(
                &config.providers.codex.account_endpoint,
            )
            .map_err(|_| UsageError::Configuration)?;
            let auth = AuthClient::new().map_err(|_| UsageError::Configuration)?;
            CodexAccountUsage::with_auth(
                client_store,
                config.providers.codex.account_endpoint,
                auth,
            )
        })
        .await
        .map_err(|_| UsageError::Configuration)??
    } else {
        CodexAccountUsage::cached()
    };
    Ok(AccountUsageService::new(
        store,
        vec![Arc::new(implementation)],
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

impl Config {
    /// Compose pure routing rules without creating a client or opening the account store.
    pub fn routing(&self) -> crate::application::request_routing::ConfiguredRequestRoutingPolicy {
        let mut policy = self.routing_for(&self.default_provider);
        // Config::validate reports invalid settings. Unvalidated callers fail closed.
        policy.review_route = self.classifier_route().ok();
        policy
    }

    pub(crate) fn classifier_route(&self) -> Result<RequestRoute> {
        match (&self.auto_review.provider, &self.auto_review.model) {
            (None, Some(model)) => self
                .routing_for(&self.default_provider)
                .resolve_route(model, None),
            (provider, model) => {
                self.classifier_for(provider.as_deref().unwrap_or("codex"), model.as_deref())
            }
        }
    }

    fn classifier_for(&self, provider: &str, configured: Option<&str>) -> Result<RequestRoute> {
        let policy = self.routing_for(provider);
        let model = match configured {
            Some(model) => model,
            None if policy.aliases.contains_key("classifier") => "classifier",
            None if provider == "codex" => {
                crate::adapters::outbound::codex::config::DEFAULT_REVIEW_MODEL
            }
            None if policy.aliases.contains_key("sonnet") => "sonnet",
            None => {
                anyhow::bail!("Configure classifier or sonnet under providers.{provider}.models")
            }
        };
        policy.resolve_route(model, Some(provider))
    }

    fn routing_for(
        &self,
        provider: &str,
    ) -> crate::application::request_routing::ConfiguredRequestRoutingPolicy {
        use crate::application::request_routing::{ConfiguredRequestRoutingPolicy, ModelPolicy};
        let mut aliases = std::collections::BTreeMap::new();
        let mut models = std::collections::BTreeMap::<String, ModelPolicy>::new();
        for (id, mapping) in self.providers.mappings() {
            if id == provider {
                aliases.clone_from(mapping);
            }
            for model in mapping.values() {
                models
                    .entry(model.clone())
                    .or_default()
                    .providers
                    .insert(id.to_owned());
            }
        }
        for (model, search) in &self.providers.codex.search_models {
            let policy = models.entry(model.clone()).or_default();
            policy.search_model = Some(search.clone());
            policy.providers.insert("codex".into());
        }
        ConfiguredRequestRoutingPolicy {
            default_provider: provider.to_owned(),
            aliases,
            models,
            review_route: None,
            review_inputs: self
                .providers
                .mappings()
                .flat_map(|(_, map)| map.keys().cloned())
                .collect(),
            rules: &[crate::adapters::outbound::codex::models::RULES],
        }
    }
}

pub fn http_state(store: Store, config: Config, providers: ProviderRegistry) -> AppState {
    let application = Application::new(
        store,
        config.routing(),
        config.recovery,
        providers,
        Arc::new(LocalTokenEstimator),
    );
    AppState::new(application, Arc::new(Messages), Arc::new(Responses))
}

pub async fn serve(
    store: Store,
    listen_address: Option<IpAddr>,
    listen_port: Option<u16>,
) -> Result<()> {
    let config_store = store.clone();
    let (mut config, _server_lock) = tokio::task::spawn_blocking(move || {
        let root = config_store.root();
        let lock = crate::private_state::private_open(&root.join("proxy.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("Another proxy serves this state directory")
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        Ok((Config::load(root)?, lock))
    })
    .await??;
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
    let provider_config = config.providers.codex.clone();
    let codex =
        tokio::task::spawn_blocking(move || Codex::new(provider_store, provider_config)).await??;
    let mut codex_policy = config.routing_for("codex");
    codex_policy.review_route = Some(config.classifier_route()?);
    let models = crate::adapters::outbound::codex::models::loggable_ids(&codex_policy);
    providers.register(Arc::new(codex.with_log_models(models)));
    for (id, settings) in config.providers.compatible.clone() {
        let client = tokio::task::spawn_blocking(move || {
            crate::adapters::outbound::openai_compatible::Client::new(settings)
        })
        .await??;
        providers.register_instance(id, Arc::new(client));
    }
    providers.get(&config.default_provider)?;
    if let Some(provider) = &config.auto_review.provider {
        providers.get(provider)?;
    }
    let address = SocketAddr::new(config.listen_address, config.listen_port);
    let codex_only = config.providers.compatible.is_empty();
    let choices = selection::Choices::new(&config)?;
    let root = store.root().to_owned();
    let mut state = http_state(store, config, providers);
    state.application.selection = Some(Arc::new(move |purpose| {
        choices
            .current(&root, purpose)
            .map_err(|_| crate::domain::error::ProxyError::storage())
    }));
    state.application.fixed_conversation = codex_only;
    state
        .application
        .refresh_routing(None, RequestPurpose::Conversation)
        .await?;
    let shutdown = state.clone();
    let application = state.application.clone();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("Cannot listen on {address}"))?;
    println!("llm-proxy listening at http://{address}");
    tracing::info!(
        listen_address = %address.ip(),
        listen_port = address.port(),
        provider = %state.application.routing.default_provider,
        event = "proxy_started"
    );
    let server = axum::serve(listener, router(state)).with_graceful_shutdown(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            shutdown.shutdown();
        }
    });
    let result = server.await.context("Proxy listener failed");
    application.shutdown();
    application.providers.shutdown().await;
    tracing::info!(event = "proxy_stopped");
    result
}

pub fn log_query(
    state_dir: Option<PathBuf>,
    filter: crate::domain::log::LogFilter,
) -> Result<crate::application::logs::LogQuery<impl crate::ports::log_repository::LogRepository>> {
    use crate::adapters::outbound::logs::{JsonLogs, account_names};
    let root = state_dir.map(Ok).unwrap_or_else(config::state_dir)?;
    Ok(crate::application::logs::LogQuery::new(
        JsonLogs::new(&root),
        account_names(&root),
        filter,
    ))
}
