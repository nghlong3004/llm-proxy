//! Transport-independent use cases; concrete implementations enter only through ports.
pub mod account_commands;
mod account_failover;
pub use account_failover::RecoveryConfig;
pub mod account_usage;
pub mod logs;
pub mod request_routing;
mod session_affinity;

use crate::{
    domain::{
        EventStream, GenerationEvent, GenerationRequest, RequestContext, RequestPurpose,
        account::AccountStatus, error::ProxyError, time::now,
    },
    ports::{
        account_repository::InferenceAccountRepository,
        llm_provider::{Authentication, ProviderRegistry},
        request_routing::RequestRoutingPolicy,
        token_estimator::TokenEstimator,
    },
};
use futures_util::StreamExt;
use request_routing::ConfiguredRequestRoutingPolicy;
use std::{collections::HashSet, sync::Arc, time::Instant};
use tokio::sync::{OwnedSemaphorePermit, watch};

/// Keeps admitted work bounded while blocking jobs outlive their HTTP waiter.
pub type WorkPermit = Arc<OwnedSemaphorePermit>;

pub(crate) type Selection =
    dyn Fn(RequestPurpose) -> Result<Arc<ConfiguredRequestRoutingPolicy>, ProxyError> + Send + Sync;

#[derive(Clone)]
pub struct Application {
    pub(crate) fixed_conversation: bool,
    pub(crate) selection: Option<Arc<Selection>>,
    pub store: Arc<dyn InferenceAccountRepository>,
    pub routing: Arc<ConfiguredRequestRoutingPolicy>,
    recovery: RecoveryConfig,
    pub providers: ProviderRegistry,
    pub request_policy: Arc<dyn RequestRoutingPolicy>,
    token_estimator: Arc<dyn TokenEstimator>,
    shutdown: watch::Sender<bool>,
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
        routing: ConfiguredRequestRoutingPolicy,
        recovery: RecoveryConfig,
        providers: ProviderRegistry,
        token_estimator: Arc<dyn TokenEstimator>,
    ) -> Self {
        let routing = Arc::new(routing);
        let (shutdown, _) = watch::channel(false);
        Self {
            selection: None,
            fixed_conversation: false,
            store: Arc::new(store),
            request_policy: routing.clone(),
            routing,
            recovery,
            providers,
            token_estimator,
            shutdown,
            session_affinity: Arc::default(),
        }
    }
    /// Each admitted request owns its routing snapshot through dispatch and retries.
    pub(crate) async fn refresh_routing(
        &mut self,
        permit: Option<WorkPermit>,
        purpose: RequestPurpose,
    ) -> Result<(), ProxyError> {
        if self.fixed_conversation && purpose == RequestPurpose::Conversation {
            return Ok(());
        }
        if let Some(select) = self.selection.clone() {
            let routing = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                select(purpose)
            })
            .await
            .map_err(|_| ProxyError::storage())??;
            self.request_policy = routing.clone();
            self.routing = routing;
        }
        Ok(())
    }
    pub fn shutdown(&self) {
        self.shutdown.send_replace(true);
    }
    pub(crate) async fn cancelled(&self) {
        let mut shutdown = self.shutdown.subscribe();
        let _ = shutdown.wait_for(|value| *value).await;
    }

    /// Complete preflight before returning a lazy stream, preserving pre-SSE errors.
    pub async fn generate(
        &self,
        request: GenerationRequest,
        context: RequestContext,
        permit: WorkPermit,
    ) -> Result<EventStream, ProxyError> {
        self.generate_for(request, context, permit, None).await
    }

    pub(crate) async fn generate_for(
        &self,
        request: GenerationRequest,
        mut context: RequestContext,
        permit: WorkPermit,
        protocol: Option<Arc<dyn crate::ports::protocol_adapter::ProtocolAdapter>>,
    ) -> Result<EventStream, ProxyError> {
        let budget = account_failover::RecoveryBudget::new(self.recovery);
        self.routing
            .recognize_input(&request)
            .map_err(|error| ProxyError::invalid(error.to_string()).with_code("unknown_model"))?;
        let route = Arc::new(self.request_policy.route(&request)?);
        let provider = self.providers.get(&route.provider)?;
        provider.validate_request(&request, &route)?;
        let requested_model = request.model.clone();
        tracing::debug!(
            request_id = %context.request_id,
            request_purpose = request.purpose.as_str(),
            requested_model = self.routing.diagnostic_model(&requested_model),
            routed_model = self.routing.diagnostic_model(&route.model),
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
        if provider.authentication() == Authentication::ApiKey {
            let ordered = request.transcript.is_some();
            let request = if ordered {
                let protocol =
                    protocol.ok_or_else(|| ProxyError::validation("Missing transcript decoder"))?;
                let job = permit.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = job;
                    protocol.normalize(request)
                })
                .await
                .map_err(|_| ProxyError::protocol("Transcript decoding failed"))??
            } else {
                request
            };
            let purpose = request.purpose;
            let events = provider.generate_with_key(
                request,
                route.clone(),
                context.request_id.clone(),
                ordered,
                budget.dispatches.clone(),
                permit,
            );
            return Ok(account_failover::single_dispatch(
                events, purpose, route, context, budget, shutdown,
            ));
        }
        let affinity_key = session_affinity::Key::new(&request, &context, &route);
        let cache = self.session_affinity.clone();
        let store = self.store.clone();
        let provider_name = route.provider.clone();
        let preparation_permit = permit.clone();
        let prepare = async move {
            tokio::task::spawn_blocking(move || {
                let _permit = preparation_permit;
                let observation = affinity_key.and_then(|key| cache.observe(key, Instant::now()));
                session_affinity::SelectedAccount::select(
                    store.as_ref(),
                    &provider_name,
                    &HashSet::new(),
                    observation,
                )
            })
            .await
            .map_err(|_| ProxyError::storage())?
            .map_err(ProxyError::from)
        };
        let deadline = tokio::time::sleep_until(budget.deadline);
        tokio::pin!(deadline);
        let account =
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
        Ok(self.count_with_source(request, permit).await?.0)
    }

    pub(crate) async fn count_with_source(
        &self,
        request: GenerationRequest,
        permit: WorkPermit,
    ) -> Result<(u64, &'static str), ProxyError> {
        self.routing
            .recognize_input(&request)
            .map_err(|error| ProxyError::invalid(error.to_string()).with_code("unknown_model"))?;
        let request = Arc::new(request);
        // Native and unregistered providers retain account-free local counting.
        if let Ok(route) = self.routing.route(&request)
            && let Ok(provider) = self.providers.get(&route.provider)
            && provider.authentication() == Authentication::ApiKey
            && let Some(count) = provider
                .count_prompt(request.clone(), route.model, permit.clone())
                .await?
        {
            return Ok((count, "upstream"));
        }
        let estimator = self.token_estimator.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            (estimator.estimate(&request), "local_estimate")
        })
        .await
        .map_err(|_| ProxyError::protocol("Token estimator failed"))
    }
    pub async fn health(&self) -> Result<HealthStatus, ProxyError> {
        let provider = self.routing.default_provider.clone();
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
            ready: self
                .providers
                .get(&provider)
                .is_ok_and(|p| usable > 0 || p.authentication() == Authentication::ApiKey),
            accounts: registry.accounts.len(),
            usable_accounts: usable,
            provider,
        })
    }
}
