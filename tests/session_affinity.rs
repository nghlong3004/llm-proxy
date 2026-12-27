//! Exercise Codex affinity through real state and a synthetic provider.
mod support;
use futures_util::{StreamExt, future::BoxFuture};
use llm_proxy::{
    adapters::outbound::accounts::Store,
    application::Application,
    config::Config,
    domain::account::Credential,
    domain::{
        EventStream, GenerationEvent, GenerationRequest, NativeRequest, RequestContext,
        RequestPurpose, StopReason, ToolChoice, Usage,
        account::{AccountIdentity, AccountSelector, AccountSnapshot},
        error::{FailureKind, ProxyError},
        time::now,
    },
    ports::{
        account_repository::AccountCommandRepository,
        llm_provider::{Provider, ProviderRegistry},
        request_routing::RequestRoute,
        token_estimator::TokenEstimator,
    },
};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

#[derive(Default)]
struct Probe(Mutex<Vec<AccountIdentity>>);

impl Provider for Probe {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn generate(
        &self,
        _request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        let workspace = account.workspace.clone();
        self.0.lock().unwrap().push(account);
        Box::pin(async move {
            match context.request_id.as_str() {
                "rate-limit" => return Err(ProxyError::new(429, FailureKind::RateLimit, "probe")),
                "fail-quota" if workspace == "first" => {
                    return Err(ProxyError::new(
                        429,
                        FailureKind::Quota {
                            reset_at: now() + 3600,
                        },
                        "probe",
                    ));
                }
                _ => {}
            }
            let reason = if context.request_id == "incomplete" {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            };
            Ok(futures_util::stream::iter([
                Ok(GenerationEvent::Start {
                    id: "synthetic-response".into(),
                    model: route.model.clone(),
                    input_tokens: 1,
                }),
                Ok(GenerationEvent::Finish {
                    usage: Usage::default(),
                    reason,
                }),
            ])
            .boxed())
        })
    }
}

struct Estimator;

impl TokenEstimator for Estimator {
    fn estimate(&self, _: &GenerationRequest) -> u64 {
        1
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    store: Store,
    app: Application,
    probe: Arc<Probe>,
    first: AccountSnapshot,
    second: AccountSnapshot,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        let first = store.login("first", credential("first")).unwrap();
        let second = store.login("second", credential("second")).unwrap();
        let probe = Arc::new(Probe::default());
        let config = Config {
            providers: support::mapped(
                "codex",
                &[("alias", "canonical"), ("distinct-model", "distinct-model")],
            ),
            ..Config::default()
        };
        let mut providers = ProviderRegistry::default();
        providers.register(probe.clone());
        let app = Application::new(
            store.clone(),
            config.routing(),
            config.recovery,
            providers,
            Arc::new(Estimator),
        );
        Self {
            _temp: temp,
            store,
            app,
            probe,
            first,
            second,
        }
    }

    fn rotate(&self, current: &AccountSnapshot) {
        // Rotate ordinary sticky selection, but the old account will be eligible again
        // by the next request. This is not a manual override.
        self.store
            .mark_quota_at(&current.id, &current.generation, 1, 0)
            .unwrap();
    }

    async fn start(
        &self,
        request: GenerationRequest,
        session: Option<&str>,
        behavior: &str,
    ) -> EventStream {
        self.app
            .generate(
                request,
                RequestContext {
                    request_id: behavior.into(),
                    session_id: session.map(str::to_owned),
                },
                Arc::new(Arc::new(Semaphore::new(1)).acquire_owned().await.unwrap()),
            )
            .await
            .unwrap()
    }

    async fn complete(&self, model: &str, session: Option<&str>) {
        let stream = self.start(request(model, true), session, "complete").await;
        finish(stream).await;
    }

    fn take_accounts(&self) -> Vec<AccountIdentity> {
        std::mem::take(&mut *self.probe.0.lock().unwrap())
    }
}

fn credential(workspace: &str) -> Credential {
    Credential {
        access_token: "synthetic-access".into(),
        refresh_token: "synthetic-refresh".into(),
        id_token: None,
        expires_at: u64::MAX,
        subject: "same-subject".into(),
        account_id: workspace.into(),
        generation: String::new(),
    }
}

fn request(model: &str, responses: bool) -> GenerationRequest {
    GenerationRequest {
        transcript: responses.then(NativeRequest::default),
        purpose: RequestPurpose::Conversation,
        model: model.into(),
        system: String::new(),
        messages: vec![],
        tools: vec![],
        tool_choice: ToolChoice::None,
        parallel_tools: false,
        effort: None,
        thinking: false,
        max_output_tokens: None,
        sampling: Default::default(),
        output_format: None,
        stream: true,
        compact: false,
    }
}

async fn finish(mut stream: EventStream) {
    while let Some(event) = stream.next().await {
        if matches!(event.unwrap(), GenerationEvent::Finish { .. }) {
            assert!(stream.next().await.is_none());
            return;
        }
    }
    panic!("synthetic stream did not finish");
}

#[tokio::test]
async fn affinity_prefers_the_same_canonical_model_and_thread_without_moving_ordinary_sticky() {
    let f = Fixture::new();
    f.complete("alias", Some("thread")).await;
    f.rotate(&f.first);
    f.complete("canonical", Some("thread")).await;
    f.complete("distinct-model", Some("thread")).await;
    f.complete("canonical", Some("fork")).await;
    f.complete("canonical", None).await;
    finish(
        f.start(request("canonical", false), Some("thread"), "complete")
            .await,
    )
    .await;
    assert_eq!(
        f.take_accounts(),
        vec![
            f.first.identity(),
            f.first.identity(),
            f.second.identity(),
            f.second.identity(),
            f.second.identity(),
            f.second.identity(),
        ]
    );
}

#[tokio::test]
async fn manual_switch_overrides_affinity_and_prevents_an_old_completion_from_rebinding() {
    let f = Fixture::new();
    f.complete("canonical", Some("thread")).await;
    let mut old = f
        .start(request("canonical", true), Some("thread"), "complete")
        .await;
    assert!(matches!(
        old.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    let cli = Store::open(f.store.root()).unwrap();
    cli.use_account(&AccountSelector::Name("second".into()))
        .unwrap();
    finish(old).await;
    f.complete("canonical", Some("thread")).await;
    f.rotate(&f.second);
    f.complete("canonical", Some("thread")).await;
    assert_eq!(
        f.take_accounts(),
        vec![
            f.first.identity(),
            f.first.identity(),
            f.second.identity(),
            f.second.identity()
        ]
    );
}

#[tokio::test]
async fn replaced_generation_cannot_inherit_or_republish_a_binding() {
    let f = Fixture::new();
    f.complete("canonical", Some("thread")).await;
    let mut old = f
        .start(request("canonical", true), Some("thread"), "complete")
        .await;
    assert!(matches!(
        old.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    f.rotate(&f.first);
    let renewed = f.store.login("first", credential("first")).unwrap();
    assert_eq!(f.first.id, renewed.id);
    assert_ne!(f.first.generation, renewed.generation);
    finish(old).await;
    f.complete("canonical", Some("thread")).await;
    assert_eq!(
        f.take_accounts(),
        vec![f.first.identity(), f.first.identity(), f.second.identity()]
    );
}

#[tokio::test]
async fn confirmed_pre_output_quota_rebinds_after_a_successful_fallback() {
    let f = Fixture::new();
    f.complete("canonical", Some("thread")).await;
    finish(
        f.start(request("canonical", true), Some("thread"), "fail-quota")
            .await,
    )
    .await;
    f.store.login("first", credential("first")).unwrap();
    f.rotate(&f.second);
    f.complete("canonical", Some("thread")).await;
    assert_eq!(
        f.take_accounts(),
        vec![
            f.first.identity(),
            f.first.identity(),
            f.second.identity(),
            f.second.identity()
        ]
    );
}

#[tokio::test]
async fn incomplete_or_abandoned_generation_remains_unbound() {
    let f = Fixture::new();
    finish(
        f.start(request("canonical", true), Some("incomplete"), "incomplete")
            .await,
    )
    .await;
    let mut abandoned = f
        .start(request("canonical", true), Some("abandoned"), "complete")
        .await;
    assert!(matches!(
        abandoned.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    drop(abandoned);
    f.rotate(&f.first);
    f.complete("canonical", Some("incomplete")).await;
    f.complete("canonical", Some("abandoned")).await;
    assert_eq!(
        f.take_accounts(),
        vec![
            f.first.identity(),
            f.first.identity(),
            f.second.identity(),
            f.second.identity()
        ]
    );
}

#[tokio::test]
async fn generic_rate_limit_does_not_move_or_discard_a_live_binding() {
    let f = Fixture::new();
    f.complete("canonical", Some("thread")).await;
    f.rotate(&f.first);
    let mut failed = f
        .start(request("canonical", true), Some("thread"), "rate-limit")
        .await;
    assert_eq!(
        failed.next().await.unwrap().unwrap_err().kind,
        FailureKind::RateLimit
    );
    assert!(failed.next().await.is_none());
    f.complete("canonical", Some("thread")).await;
    assert_eq!(
        f.take_accounts(),
        vec![f.first.identity(), f.first.identity(), f.first.identity()]
    );
}

#[tokio::test]
async fn affinity_publication_does_not_wait_for_registry_lock() {
    let f = Fixture::new();
    let mut stream = f
        .start(request("canonical", true), Some("thread"), "complete")
        .await;
    assert!(matches!(
        stream.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.store.root().join("registry.lock"))
        .unwrap();
    lock.lock().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), finish(stream))
        .await
        .unwrap();
    drop(lock);
    f.rotate(&f.first);
    f.complete("canonical", Some("thread")).await;
    assert_eq!(
        f.take_accounts(),
        vec![f.first.identity(), f.second.identity()]
    );
}
