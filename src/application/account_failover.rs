//! Account failover policy, independent of HTTP delivery.
use super::{
    Application, WorkPermit,
    session_affinity::{Observation, SelectedAccount, SelectedAffinity},
};
use crate::{
    domain::error::{FailureKind, ProxyError},
    domain::*,
    domain::{account::AccountSnapshot, time::now},
    ports::{
        llm_provider::{DispatchBudget, recovery_deadline_error},
        request_routing::RequestRoute,
    },
};
use futures_util::StreamExt;
use std::{collections::HashSet, future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, Sleep},
};

/// Hard request bounds, separate from any per-provider timeout or idle limits.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecoveryConfig {
    pub max_account_selections: usize,
    pub max_inference_dispatches: usize,
    pub pre_output_timeout_seconds: u64,
}

impl RecoveryConfig {
    const MAX_SELECTIONS: usize = 64;
    const MAX_DISPATCHES: usize = 128;
    const MAX_TIMEOUT_SECONDS: u64 = 3600;

    pub fn validate(self) -> anyhow::Result<()> {
        if !(1..=Self::MAX_SELECTIONS).contains(&self.max_account_selections) {
            anyhow::bail!(
                "recovery.max_account_selections must be 1–{}",
                Self::MAX_SELECTIONS
            );
        }
        if !(1..=Self::MAX_DISPATCHES).contains(&self.max_inference_dispatches) {
            anyhow::bail!(
                "recovery.max_inference_dispatches must be 1–{}",
                Self::MAX_DISPATCHES
            );
        }
        if !(1..=Self::MAX_TIMEOUT_SECONDS).contains(&self.pre_output_timeout_seconds) {
            anyhow::bail!(
                "recovery.pre_output_timeout_seconds must be 1–{}",
                Self::MAX_TIMEOUT_SECONDS
            );
        }
        Ok(())
    }
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        Self {
            max_account_selections: Self::MAX_SELECTIONS,
            max_inference_dispatches: Self::MAX_DISPATCHES,
            pre_output_timeout_seconds: 300,
        }
    }
}

pub(super) struct RecoveryBudget {
    pub(super) deadline: Instant,
    max_selections: usize,
    pub(super) dispatches: DispatchBudget,
}

impl RecoveryBudget {
    pub(super) fn new(config: RecoveryConfig) -> Self {
        let deadline = Instant::now() + Duration::from_secs(config.pre_output_timeout_seconds);
        Self {
            deadline,
            max_selections: config.max_account_selections,
            dispatches: DispatchBudget::new(config.max_inference_dispatches, deadline),
        }
    }
}

pub(super) async fn await_step<T>(
    work: impl Future<Output = T>,
    shutdown: &mut watch::Receiver<bool>,
    deadline: Pin<&mut Sleep>,
    committed: bool,
) -> Result<T, ProxyError> {
    if *shutdown.borrow() {
        return Err(shutdown_error());
    }
    if !committed && Instant::now() >= deadline.deadline() {
        return Err(recovery_deadline_error());
    }
    tokio::select! {
        biased;
        _ = shutdown.changed() => Err(shutdown_error()),
        _ = deadline, if !committed => Err(recovery_deadline_error()),
        result = work => Ok(result),
    }
}

/// Instance credentials never participate in account selection, affinity or recovery.
pub(super) fn single_dispatch(
    mut events: EventStream,
    purpose: RequestPurpose,
    route: Arc<RequestRoute>,
    context: RequestContext,
    budget: RecoveryBudget,
    mut shutdown: watch::Receiver<bool>,
) -> EventStream {
    Box::pin(async_stream::stream! {
        let mut log = AttemptLog::new(
            &context.request_id, "", &route, purpose, 1, &budget.dispatches,
        );
        let deadline = tokio::time::sleep_until(budget.deadline);
        tokio::pin!(deadline);
        let error = loop {
            match await_step(events.next(), &mut shutdown, deadline.as_mut(), log.committed()).await {
                Ok(Some(Ok(event))) => {
                    if event.commits_generation() {
                        log.commit();
                    }
                    if let Some((_, reason)) = event.completion() {
                        log.finish(if reason.incomplete() { "incomplete" } else { "completed" }, None);
                        yield Ok(event);
                        return;
                    }
                    yield Ok(event);
                }
                Ok(Some(Err(error))) | Err(error) => break error,
                Ok(None) => break ProxyError::protocol("Provider ended before reporting completion"),
            }
        };
        log.finish("failed", Some(&error));
        yield Err(error);
    })
}

pub(super) fn generate(
    state: Application,
    request: Arc<GenerationRequest>,
    context: RequestContext,
    first_account: SelectedAccount,
    permit: WorkPermit,
    route: Arc<RequestRoute>,
    budget: RecoveryBudget,
) -> EventStream {
    Box::pin(async_stream::stream! {
        let mut first_account = Some(first_account);
        let mut retry_affinity = None;
        let mut excluded = HashSet::new();
        let mut shutdown = state.shutdown.subscribe();
        let deadline = tokio::time::sleep_until(budget.deadline);
        tokio::pin!(deadline);

        for selection in 1..=budget.max_selections {
            if *shutdown.borrow() {
                yield Err(shutdown_error());
                return;
            }
            if let Err(error) = budget.dispatches.check_available() {
                yield Err(error);
                return;
            }
            let SelectedAccount { account, mut affinity } = if let Some(account) = first_account.take() {
                account
            } else {
                let store = state.store.clone();
                let skip = excluded.clone();
                let provider_name = route.provider.clone();
                let preparation_permit = permit.clone();
                let observation = retry_affinity.take();
                let work = async move {
                    tokio::task::spawn_blocking(move || {
                        let _permit = preparation_permit;
                        SelectedAccount::select(store.as_ref(), &provider_name, &skip, observation)
                    })
                    .await
                    .map_err(|_| ProxyError::storage())?
                    .map_err(ProxyError::from)
                };
                match await_step(work, &mut shutdown, deadline.as_mut(), false).await {
                    Ok(Ok(account)) => account,
                    Ok(Err(error)) | Err(error) => {
                        yield Err(error);
                        return;
                    }
                }
            };
            excluded.insert(account.id.clone());
            let provider = match state.providers.get(&route.provider) {
                Ok(provider) => provider,
                Err(error) => {
                    yield Err(error);
                    return;
                }
            };
            let mut log = AttemptLog::new(
                &context.request_id, &account.id, &route, request.purpose, selection,
                &budget.dispatches,
            );
            let start = async {
                provider.generate_budgeted(
                    request.clone(), route.clone(), account.identity(), context.clone(),
                    budget.dispatches.clone(),
                ).await
            };
            let error = match await_step(start, &mut shutdown, deadline.as_mut(), false).await {
                Ok(Ok(mut stream)) => loop {
                    let next = await_step(
                        stream.next(), &mut shutdown, deadline.as_mut(), log.committed(),
                    ).await;
                    match next {
                        Ok(Some(Ok(GenerationEvent::QuotaSnapshot(usage)))) => {
                            let store = state.store.clone();
                            let id = account.id.clone();
                            let generation = account.generation.clone();
                            let preparation_permit = permit.clone();
                            let save = async move {
                                tokio::task::spawn_blocking(move || {
                                    let _permit = preparation_permit;
                                    store.record_usage(&id, &generation, usage)
                                }).await
                            };
                            match await_step(
                                save, &mut shutdown, deadline.as_mut(), log.committed(),
                            ).await {
                                Ok(Ok(Ok(()))) => {},
                                Ok(_) => break ProxyError::storage(),
                                Err(error) => break error,
                            }
                        }
                        Ok(Some(Ok(event))) => {
                            if event.commits_generation() {
                                log.commit();
                            }
                            if let Some((_, reason)) = event.completion() {
                                if matches!(reason, StopReason::EndTurn | StopReason::ToolUse)
                                    && let Some(affinity) = affinity.take()
                                {
                                    // Optional post-completion bookkeeping does not spend dispatch
                                    // budget or turn an observed success into a failure.
                                    let _ = await_step(
                                        affinity.publish(state.store.clone(), &account, permit.clone()),
                                        &mut shutdown,
                                        deadline.as_mut(),
                                        true,
                                    ).await;
                                }
                                let outcome = if reason.incomplete() {
                                    "incomplete"
                                } else {
                                    "completed"
                                };
                                log.finish(outcome, None);
                                yield Ok(event);
                                return;
                            }
                            yield Ok(event);
                        }
                        Ok(Some(Err(error))) | Err(error) => break error,
                        Ok(None) => break ProxyError::protocol(
                            "Provider ended before reporting completion",
                        ),
                    }
                },
                Ok(Err(error)) | Err(error) => error,
            };
            let mut failure = match await_step(
                handle_failure(&state, &account, &error, affinity, permit.clone()),
                &mut shutdown,
                deadline.as_mut(),
                log.committed(),
            ).await {
                Ok(Ok(FailureAction::Reselect(observation))) if !log.committed() => {
                    retry_affinity = observation;
                    if error.kind == FailureKind::AccountChanged {
                        excluded.remove(&account.id);
                    }
                    let exhausted = if selection == budget.max_selections {
                        Some(selection_limit_error())
                    } else {
                        budget.dispatches.check_available().err()
                    };
                    if let Some(exhausted) = exhausted {
                        log.finish("recovery_stopped", Some(&exhausted));
                        yield Err(exhausted);
                        return;
                    }
                    log.finish("reselect", Some(&error));
                    continue;
                }
                Ok(Ok(_)) => error,
                Ok(Err(terminal)) | Err(terminal) => terminal,
            };
            // A fresh connection can fail after another selection already submitted this turn.
            failure.retry_before_dispatch &= budget.dispatches.used() == 0 && !log.committed();
            log.finish("failed", Some(&failure));
            yield Err(failure);
            return;
        }
        yield Err(selection_limit_error());
    })
}

enum FailureAction {
    Stop,
    Reselect(Option<Observation>),
}

async fn handle_failure(
    state: &Application,
    account: &AccountSnapshot,
    error: &ProxyError,
    affinity: Option<SelectedAffinity>,
    permit: WorkPermit,
) -> Result<FailureAction, ProxyError> {
    let kind = error.kind.clone();
    if !matches!(
        kind,
        FailureKind::Quota { .. } | FailureKind::Authentication | FailureKind::AccountChanged
    ) {
        return Ok(FailureAction::Stop);
    }
    if kind == FailureKind::AccountChanged && affinity.is_none() {
        return Ok(FailureAction::Reselect(None));
    }
    let store = state.store.clone();
    let id = account.id.clone();
    let generation = account.generation.clone();
    let observation = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match kind {
            FailureKind::Quota { reset_at } => {
                store.mark_quota_at(&id, &generation, reset_at, now())
            }
            FailureKind::Authentication => store.mark_needs_login(&id, &generation),
            _ => Ok(()),
        }
        .map_err(|_| ProxyError::storage())?;
        Ok::<_, ProxyError>(affinity.map(SelectedAffinity::invalidate))
    })
    .await
    .map_err(|_| ProxyError::storage())??;
    Ok(FailureAction::Reselect(observation))
}

fn selection_limit_error() -> ProxyError {
    ProxyError::new(
        429,
        FailureKind::RateLimit,
        "Account failover attempt limit reached",
    )
    .with_code("account_selection_limit")
}

pub(super) fn shutdown_error() -> ProxyError {
    ProxyError::new(503, FailureKind::Upstream, "Proxy is shutting down")
        .with_code("proxy_shutting_down")
}

/// Only sinks metadata explicitly; never formats provider errors or request contents.
struct AttemptLog<'a> {
    request_id: &'a str,
    account_id: &'a str,
    route: &'a RequestRoute,
    purpose: RequestPurpose,
    selection: usize,
    budget: &'a DispatchBudget,
    dispatches_before: usize,
    started: Instant,
    committed_after: Option<Duration>,
    finished: bool,
}

impl<'a> AttemptLog<'a> {
    fn new(
        request_id: &'a str,
        account_id: &'a str,
        route: &'a RequestRoute,
        purpose: RequestPurpose,
        selection: usize,
        budget: &'a DispatchBudget,
    ) -> Self {
        Self {
            request_id,
            account_id,
            route,
            purpose,
            selection,
            budget,
            dispatches_before: budget.used(),
            started: Instant::now(),
            committed_after: None,
            finished: false,
        }
    }

    fn committed(&self) -> bool {
        self.committed_after.is_some()
    }

    fn commit(&mut self) {
        if !self.committed() {
            self.committed_after = Some(self.started.elapsed());
        }
    }

    fn finish(&mut self, outcome: &'static str, error: Option<&ProxyError>) {
        self.finished = true;
        self.emit(outcome, error);
    }

    fn emit(&self, outcome: &'static str, error: Option<&ProxyError>) {
        let dispatches = self.budget.used();
        tracing::info!(
            event = "provider_attempt_finished",
            request_id = self.request_id,
            account_id = self.account_id,
            provider = self.route.provider,
            request_purpose = self.purpose.as_str(),
            selection = self.selection,
            attempt_dispatches = dispatches - self.dispatches_before,
            request_dispatches = dispatches,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            committed = self.committed(),
            time_to_commit_ms = self
                .committed_after
                .map(|elapsed| elapsed.as_millis() as u64),
            outcome,
            kind = error.map(|error| tracing::field::debug(&error.kind)),
            error_code = error.map(|error| error.code),
            upstream_status = error.and_then(|error| error.upstream_status),
            upstream_parameter = error.and_then(|error| error.upstream_parameter),
        );
    }
}

impl Drop for AttemptLog<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.emit("cancelled", None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::request_routing::RouteOptions;
    use std::{io, sync::Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn attempt_records_emit_once_with_only_allowlisted_metadata() {
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let budget = DispatchBudget::new(2, Instant::now() + Duration::from_secs(10));
            let route = RequestRoute {
                provider: "synthetic".into(),
                model: "synthetic-model".into(),
                options: RouteOptions::Standard,
            };
            let mut failed = AttemptLog::new(
                "synthetic-request",
                "synthetic-account",
                &route,
                RequestPurpose::Conversation,
                1,
                &budget,
            );
            budget.spend().unwrap();
            failed.finish(
                "reselect",
                Some(&ProxyError::new(
                    401,
                    FailureKind::Authentication,
                    "SECRET_ERROR_PAYLOAD",
                )),
            );
            let mut cancelled = AttemptLog::new(
                "synthetic-request",
                "synthetic-account",
                &route,
                RequestPurpose::Conversation,
                2,
                &budget,
            );
            budget.spend().unwrap();
            cancelled.commit();
        });
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(!log.contains("SECRET_ERROR_PAYLOAD"));
        let records: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        let failed = &records[0]["fields"];
        let cancelled = &records[1]["fields"];
        assert_eq!(failed["outcome"], "reselect");
        assert_eq!(failed["error_code"], "account_authentication_failed");
        assert_eq!(failed["committed"], false);
        assert_eq!(failed["request_dispatches"], 1);
        assert_eq!(cancelled["outcome"], "cancelled");
        assert_eq!(cancelled["committed"], true);
        assert_eq!(cancelled["attempt_dispatches"], 1);
        assert_eq!(cancelled["request_dispatches"], 2);
    }
}
