//! Strategy pattern: routing selects a provider without depending on its protocol.
use super::request_routing::RequestRoute;
use crate::{
    domain::account::AccountIdentity,
    domain::error::{FailureKind, ProxyError},
    domain::{EventStream, GenerationRequest, RequestContext},
};
use futures_util::future::BoxFuture;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::time::Instant;

/// Every inference submission (including a definite 401 replay) shares this request bound.
#[derive(Clone, Default)]
pub struct DispatchBudget(Option<Arc<DispatchLimit>>);

struct DispatchLimit {
    deadline: Instant,
    max: usize,
    used: AtomicUsize,
}

impl DispatchBudget {
    pub(crate) fn new(max: usize, deadline: Instant) -> Self {
        Self(Some(Arc::new(DispatchLimit {
            deadline,
            max,
            used: AtomicUsize::new(0),
        })))
    }

    pub(crate) fn used(&self) -> usize {
        self.0
            .as_ref()
            .map_or(0, |limit| limit.used.load(Ordering::Relaxed))
    }

    /// Check whether more dispatches are possible without spending a slot.
    pub fn check_available(&self) -> Result<(), ProxyError> {
        let Some(limit) = &self.0 else { return Ok(()) };
        if Instant::now() >= limit.deadline {
            return Err(recovery_deadline_error());
        }
        if limit.used.load(Ordering::Relaxed) >= limit.max {
            return Err(dispatch_limit_error());
        }
        Ok(())
    }

    /// Spend immediately before submitting an inference request, not during preparation.
    /// A dispatched request is never refunded, even if the response is lost or cancelled.
    pub fn spend(&self) -> Result<(), ProxyError> {
        self.check_available()?;
        if let Some(limit) = &self.0 {
            limit
                .used
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    (used < limit.max).then(|| used + 1)
                })
                .map_err(|_| dispatch_limit_error())?;
        }
        Ok(())
    }
}

fn dispatch_limit_error() -> ProxyError {
    ProxyError::new(
        429,
        FailureKind::RateLimit,
        "Inference dispatch limit reached",
    )
    .with_code("inference_dispatch_limit")
}

pub(crate) fn recovery_deadline_error() -> ProxyError {
    ProxyError::new(
        504,
        FailureKind::Transport,
        "Generation recovery deadline exceeded",
    )
    .with_code("recovery_deadline_exceeded")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Authentication {
    Account,
    ApiKey,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    fn authentication(&self) -> Authentication {
        Authentication::Account
    }
    /// Return None when this provider has no compatible preflight counter.
    fn count_prompt(
        &self,
        _request: Arc<GenerationRequest>,
        _model: String,
        _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    ) -> BoxFuture<'_, Result<Option<u64>, ProxyError>> {
        Box::pin(async { Ok(None) })
    }
    fn generate_with_key(
        &self,
        _request: GenerationRequest,
        _route: Arc<RequestRoute>,
        _request_id: String,
        _ordered: bool,
        _budget: DispatchBudget,
        _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    ) -> EventStream {
        Box::pin(futures_util::stream::once(async {
            Err(ProxyError::protocol("Provider requires an account"))
        }))
    }
    /// Return a provider instance scoped to one client socket, if supported.
    fn websocket_session(&self) -> Option<Arc<dyn Provider>> {
        None
    }
    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    /// Validate account-independent semantics before account selection or dispatch.
    fn validate_request(
        &self,
        _request: &GenerationRequest,
        _route: &RequestRoute,
    ) -> Result<(), ProxyError> {
        Ok(())
    }
    fn generate(
        &self,
        _request: Arc<GenerationRequest>,
        _route: Arc<RequestRoute>,
        _account: AccountIdentity,
        _context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        Box::pin(async { Err(ProxyError::protocol("Provider does not accept accounts")) })
    }

    /// Providers with preparation or retries override this to count actual dispatches.
    /// The default supports single-dispatch implementations and existing mocks.
    fn generate_budgeted(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
        budget: DispatchBudget,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        if let Err(error) = budget.spend() {
            return Box::pin(async move { Err(error) });
        }
        self.generate(request, route, account, context)
    }
}
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, Arc<dyn Provider>>,
}
impl ProviderRegistry {
    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        self.providers.insert(provider.name().into(), provider);
    }
    pub fn register_instance(&mut self, id: String, provider: Arc<dyn Provider>) {
        self.providers.insert(id, provider);
    }
    pub(crate) fn websocket_session(&self) -> Self {
        let mut registry = Self::default();
        for (id, provider) in &self.providers {
            if let Some(session) = provider.websocket_session() {
                registry.register_instance(id.clone(), session);
            }
        }
        registry
    }
    pub async fn shutdown(&self) {
        futures_util::future::join_all(self.providers.values().map(|provider| provider.shutdown()))
            .await;
    }
    pub fn get(&self, name: &str) -> Result<Arc<dyn Provider>, ProxyError> {
        self.providers
            .get(name)
            .cloned()
            .ok_or_else(|| ProxyError::invalid(format!("Provider '{name}' is not registered")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::RecoveryConfig;
    use std::time::Duration;

    #[test]
    fn default_dispatch_budget_allows_two_sends_for_each_of_64_selections() {
        let config = RecoveryConfig::default();
        let budget = DispatchBudget::new(
            config.max_inference_dispatches,
            Instant::now() + Duration::from_secs(10),
        );
        for _ in 0..64 {
            let attempt = budget.clone();
            attempt.spend().unwrap();
            attempt.spend().unwrap(); // Definite 401 replay shares the same budget.
        }
        assert_eq!(budget.spend().unwrap_err().code, "inference_dispatch_limit");
        assert_eq!(budget.used(), 128);
    }

    #[test]
    fn expired_dispatch_budget_rejects_without_spending() {
        let budget = DispatchBudget::new(1, Instant::now());
        assert_eq!(
            budget.spend().unwrap_err().code,
            "recovery_deadline_exceeded"
        );
        assert_eq!(budget.used(), 0);
    }
}
