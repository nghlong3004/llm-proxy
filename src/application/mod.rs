//! Transport-independent use cases; concrete implementations enter only through ports.
pub mod account_commands;
mod account_failover;
pub mod account_usage;
pub mod request_routing;
mod session_affinity;
mod tool_output;

use crate::{
    config::Config,
    domain::{
        EventStream, GenerationEvent, GenerationRequest, RequestContext, RequestPurpose,
        account::AccountStatus, error::ProxyError, time::now,
    },
    ports::{
        account_repository::InferenceAccountRepository, llm_provider::ProviderRegistry,
        request_routing::RequestRoutingPolicy, token_estimator::TokenEstimator,
    },
};
use futures_util::StreamExt;
use request_routing::ConfiguredRequestRoutingPolicy;
use std::{collections::HashSet, sync::Arc, time::Instant};
use tokio::sync::{OwnedSemaphorePermit, watch};

/// Keeps admitted work bounded while blocking jobs outlive their HTTP waiter.
pub type WorkPermit = Arc<OwnedSemaphorePermit>;

#[derive(Clone)]
pub struct Application {
    pub store: Arc<dyn InferenceAccountRepository>,
    pub config: Arc<Config>,
    pub providers: ProviderRegistry,
    pub request_policy: Arc<dyn RequestRoutingPolicy>,
    token_estimator: Arc<dyn TokenEstimator>,
    shutdown: watch::Sender<bool>,
    selected_provider: watch::Sender<Option<String>>,
    session_affinity: Arc<session_affinity::Cache>,
}
#[derive(serde::Serialize)]
pub struct HealthStatus {
    pub status: &'static str,
    pub ready: bool,
    pub accounts: usize,
    pub usable_accounts: usize,
    pub provider: String,
}
impl Application {
    pub fn new<R: InferenceAccountRepository + 'static>(
        store: R,
        config: Config,
        providers: ProviderRegistry,
        token_estimator: Arc<dyn TokenEstimator>,
    ) -> Self {
        let config = Arc::new(config);
        let request_policy = Arc::new(ConfiguredRequestRoutingPolicy::new(config.clone()));
        let (shutdown, _) = watch::channel(false);
        Self {
            store: Arc::new(store),
            config,
            providers,
            request_policy,
            token_estimator,
            shutdown,
            selected_provider: watch::channel(None).0,
            session_affinity: Arc::default(),
        }
    }
    pub fn select_provider(&self, provider: &str) -> Result<(), ProxyError> {
        self.providers.get(provider)?;
        self.selected_provider.send_replace(Some(provider.into()));
        Ok(())
    }
    pub fn shutdown(&self) {
        self.shutdown.send_replace(true);
    }
    /// Complete preflight before returning a lazy stream, preserving pre-SSE errors.
    pub async fn generate(
        &self,
        request: GenerationRequest,
        mut context: RequestContext,
        permit: WorkPermit,
    ) -> Result<EventStream, ProxyError> {
        let budget = account_failover::RecoveryBudget::new(self.config.recovery);
        self.config
            .recognize_model(&request.model)
            .map_err(|error| ProxyError::invalid(error.to_string()).with_code("unknown_model"))?;
        let selected = self.selected_provider.borrow().clone();
        let route = Arc::new(match selected {
            Some(provider) => self
                .config
                .resolve_selected_route(&request.model, &provider)
                .map_err(|error| {
                    ProxyError::invalid(error.to_string()).with_code("unmapped_provider_model")
                })?,
            None => self.request_policy.route(&request)?,
        });
        let provider = self.providers.get(&route.provider)?;
        provider.validate_request(&request, &route)?;
        let requested_model = request.model.clone();
        tracing::debug!(
            request_id = %context.request_id,
            request_purpose = request.purpose.as_str(),
            requested_model = %requested_model,
            routed_model = %route.model,
            provider = %route.provider,
            event = "request_route_selected"
        );
        if request.purpose == RequestPurpose::ActionReview {
            context.session_id = None;
        }
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            // Keep the legacy lazy terminal error for streaming callers. Clients that
            // prime the stream can still return the error before opening SSE.
            return Ok(futures_util::stream::once(async move {
                let _permit = permit;
                Err(account_failover::shutdown_error())
            })
            .boxed());
        }
        let affinity_key = session_affinity::Key::new(&request, &context, &route);
        let cache = self.session_affinity.clone();
        let store = self.store.clone();
        let provider_name = route.provider.clone();
        let preparation_permit = permit.clone();
        let compaction = self.config.tool_result_compaction;
        let prepare = async move {
            tokio::task::spawn_blocking(move || {
                let _permit = preparation_permit;
                let observation = affinity_key.and_then(|key| cache.observe(key, Instant::now()));
                let account = session_affinity::SelectedAccount::select(
                    store.as_ref(),
                    &provider_name,
                    &HashSet::new(),
                    observation,
                )?;
                Ok::<_, ProxyError>((account, tool_output::prepare(request, compaction)))
            })
            .await
            .map_err(|_| ProxyError::storage())?
        };
        let deadline = tokio::time::sleep_until(budget.deadline);
        tokio::pin!(deadline);
        let (account, request) =
            account_failover::await_step(prepare, &mut shutdown, deadline, false).await??;
        Ok(account_failover::generate(
            self.clone(),
            Arc::new(request),
            context,
            account,
            permit,
            route,
            budget,
        )
        .map(move |event| {
            event.map(|event| match event {
                GenerationEvent::Start {
                    id, input_tokens, ..
                } => GenerationEvent::Start {
                    id,
                    input_tokens,
                    model: requested_model.clone(),
                },
                event => event,
            })
        })
        .boxed())
    }
    pub async fn count_tokens(
        &self,
        request: GenerationRequest,
        permit: WorkPermit,
    ) -> Result<u64, ProxyError> {
        self.config
            .recognize_model(&request.model)
            .map_err(|error| ProxyError::invalid(error.to_string()).with_code("unknown_model"))?;
        let estimator = self.token_estimator.clone();
        let compaction = self.config.tool_result_compaction;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            estimator.estimate(&tool_output::prepare(request, compaction))
        })
        .await
        .map_err(|_| ProxyError::protocol("Token estimator failed"))
    }
    pub async fn health(&self) -> Result<HealthStatus, ProxyError> {
        let provider = self
            .selected_provider
            .borrow()
            .clone()
            .unwrap_or_else(|| self.config.default_provider.clone());
        let store = self.store.clone();
        let registry = tokio::task::spawn_blocking(move || store.list())
            .await
            .map_err(|_| ProxyError::storage())?
            .map_err(|_| ProxyError::storage())?;
        let usable = registry.accounts.iter()
            .filter(|account| account.provider == provider)
            .filter(|account| matches!(account.status, AccountStatus::Available)
                || matches!(account.status, AccountStatus::QuotaExhausted { reset_at } if reset_at <= now()))
            .count();
        Ok(HealthStatus {
            status: "ok",
            ready: usable > 0 && self.providers.get(&provider).is_ok(),
            accounts: registry.accounts.len(),
            usable_accounts: usable,
            provider,
        })
    }
}
