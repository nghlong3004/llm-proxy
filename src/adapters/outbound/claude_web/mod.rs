//! Native adapter for the Clewdr Claude Web request flow.
mod request;
mod stream;

use crate::{
    accounts::{AccountStatus, Credential, Store},
    adapters::outbound::http::read_bounded,
    config::{CLAUDE_WEB_ENDPOINT, CLAUDE_WEB_PROVIDER, validate_endpoint},
    domain::{
        EventStream, GenerationRequest, RequestContext,
        account::AccountIdentity,
        account_usage::{UsageCapabilities, UsageData, UsageError},
        error::{FailureKind, ProxyError},
    },
    ports::{
        account_usage::AccountUsageProvider, llm_provider::Provider, request_routing::RequestRoute,
    },
};
use futures_util::future::BoxFuture;
use reqwest::{
    Method, RequestBuilder, Response, Url,
    header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderValue, ORIGIN, REFERER, RETRY_AFTER},
    multipart::{Form, Part},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::Uuid;

pub const MAX_SESSION_BYTES: usize = 16 * 1024;
const MAX_IDENTITY_BYTES: usize = 1024 * 1024;
const HEADERS_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct ClaudeWeb {
    store: Store,
    http: reqwest::Client,
    endpoint: Url,
    preparation: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct Profile {
    uuid: Uuid,
}

#[derive(Deserialize)]
struct Bootstrap {
    account: Value,
}

#[derive(Deserialize)]
struct Organization {
    uuid: Uuid,
    capabilities: Option<Vec<String>>,
}

impl Organization {
    fn capabilities(&self) -> &[String] {
        self.capabilities.as_deref().unwrap_or_default()
    }

    fn chat(&self) -> bool {
        !self.uuid.is_nil() && self.capabilities().iter().any(|cap| cap == "chat")
    }

    fn paid(&self) -> bool {
        self.capabilities().iter().any(|cap| {
            ["pro", "enterprise", "raven", "max"]
                .iter()
                .any(|plan| cap.contains(plan))
        })
    }
}

impl ClaudeWeb {
    pub fn new(store: Store) -> anyhow::Result<Self> {
        Self::with_endpoint(store, CLAUDE_WEB_ENDPOINT)
    }

    /// Permit an isolated loopback upstream for contract tests.
    pub fn with_endpoint(store: Store, endpoint: &str) -> anyhow::Result<Self> {
        validate_endpoint(endpoint)?;
        let endpoint = Url::parse(endpoint)?;
        anyhow::ensure!(
            matches!(
                endpoint.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]")
            ) || endpoint.as_str() == CLAUDE_WEB_ENDPOINT,
            "Invalid Claude Web endpoint"
        );
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            store,
            http,
            endpoint,
            preparation: Arc::new(Semaphore::new(32)),
        })
    }

    pub async fn authenticate(
        &self,
        session: String,
        organization: Option<Uuid>,
    ) -> Result<Credential, ProxyError> {
        let session = session.trim();
        let session = session.strip_prefix("sessionKey=").unwrap_or(session);
        let cookie = session_header(session)
            .ok_or_else(|| ProxyError::invalid("Provide a valid Claude Web sessionKey on stdin"))?;
        let (subject, workspace) = self.session(&cookie, organization).await?;
        Ok(Credential {
            access_token: session.to_owned(),
            refresh_token: String::new(),
            id_token: None,
            expires_at: u64::MAX,
            subject: subject.to_string(),
            account_id: workspace.uuid.to_string(),
            generation: String::new(),
        })
    }

    async fn session(
        &self,
        cookie: &HeaderValue,
        organization: Option<Uuid>,
    ) -> Result<(Uuid, Organization), ProxyError> {
        let referer = self.url("new")?;
        let bootstrap: Bootstrap = self
            .json(self.request(Method::GET, "api/bootstrap", cookie, &referer)?)
            .await?;
        if bootstrap.account.is_null() {
            return Err(authentication_error());
        }
        let profile: Profile = serde_json::from_value(bootstrap.account)
            .map_err(|_| ProxyError::protocol("Invalid Claude Web account identity"))?;
        if profile.uuid.is_nil() {
            return Err(ProxyError::protocol("Claude Web account UUID is missing"));
        }
        let organizations: Vec<Organization> = self
            .json(self.request(Method::GET, "api/organizations", cookie, &referer)?)
            .await?;
        let workspace = organizations
            .into_iter()
            .filter(|org| org.chat() && organization.is_none_or(|id| id == org.uuid))
            .max_by_key(|org| org.capabilities().len())
            .ok_or_else(|| {
                ProxyError::new(
                    403,
                    FailureKind::Permission,
                    "No eligible Claude Web chat organization",
                )
            })?;
        Ok((profile.uuid, workspace))
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> Result<T, ProxyError> {
        tokio::time::timeout(HEADERS_TIMEOUT, async {
            let response = self
                .send(request.header(ACCEPT, "application/json"))
                .await?;
            let bytes = read_bounded(response, MAX_IDENTITY_BYTES).await?;
            serde_json::from_slice(&bytes)
                .map_err(|_| ProxyError::protocol("Invalid Claude Web JSON response"))
        })
        .await
        .map_err(|_| ProxyError::transport())?
    }

    fn url(&self, path: &str) -> Result<Url, ProxyError> {
        self.endpoint
            .join(path)
            .map_err(|_| ProxyError::protocol("Invalid Claude Web request URL"))
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        cookie: &HeaderValue,
        referer: &Url,
    ) -> Result<RequestBuilder, ProxyError> {
        Ok(self
            .http
            .request(method, self.url(path)?)
            .header(COOKIE, cookie)
            .header(ORIGIN, self.endpoint.origin().ascii_serialization())
            .header(REFERER, referer.as_str()))
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, ProxyError> {
        let response = tokio::time::timeout(HEADERS_TIMEOUT, request.send())
            .await
            .map_err(|_| ProxyError::transport())?
            .map_err(|_| ProxyError::transport())?;
        if !response.status().is_success() {
            return Err(status_error(&response));
        }
        Ok(response)
    }

    async fn start(
        self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
    ) -> Result<EventStream, ProxyError> {
        self.validate_request(&request, &route)?;
        if account.provider != CLAUDE_WEB_PROVIDER {
            return Err(ProxyError::storage());
        }
        let permit = self.preparation.clone().try_acquire_owned().map_err(|_| {
            ProxyError::new(
                503,
                FailureKind::Upstream,
                "Claude Web preparation capacity reached",
            )
        })?;
        let permit = Arc::new(permit);
        let lease_permit = permit.clone();
        let store = self.store.clone();
        let streaming = request.stream;
        let (turn, subject, organization, cookie) = tokio::task::spawn_blocking(move || {
            let _permit = lease_permit;
            let turn = request::Turn::prepare(&request)?;
            let lease = store
                .lease_for_generation(&account.id, &account.generation)
                .map_err(|_| ProxyError::storage())?
                .ok_or_else(|| {
                    ProxyError::new(
                        503,
                        FailureKind::AccountChanged,
                        "Claude Web account changed before dispatch",
                    )
                })?;
            if lease.account.identity() != account {
                return Err(ProxyError::storage());
            }
            if lease.account.status == AccountStatus::NeedsLogin {
                return Err(ProxyError::new(
                    503,
                    FailureKind::AccountChanged,
                    "Claude Web session changed before dispatch",
                ));
            }
            let organization =
                Uuid::parse_str(&lease.credential.account_id).map_err(|_| ProxyError::storage())?;
            let subject =
                Uuid::parse_str(&lease.credential.subject).map_err(|_| ProxyError::storage())?;
            let cookie =
                session_header(&lease.credential.access_token).ok_or_else(ProxyError::storage)?;
            Ok::<_, ProxyError>((turn, subject, organization, cookie))
        })
        .await
        .map_err(|_| ProxyError::protocol("Claude Web request preparation failed"))??;
        let (verified_subject, workspace) = self.session(&cookie, Some(organization)).await?;
        if verified_subject != subject {
            return Err(authentication_error());
        }
        let paid = workspace.paid();
        let model = paid.then(|| route.model.clone());
        let preflight_model = model.clone();
        let preflight_permit = permit.clone();
        let (mut turn, body) = tokio::task::spawn_blocking(move || {
            let _permit = preflight_permit;
            // File UUIDs have a fixed JSON width, so the request can be bounded before any writes.
            let placeholders = vec![Uuid::nil(); turn.images.len()];
            let body = turn.encode(preflight_model.as_deref(), &placeholders)?;
            Ok::<_, ProxyError>((turn, body))
        })
        .await
        .map_err(|_| ProxyError::protocol("Claude Web request encoding failed"))??;
        let id = turn.id;
        let collection = format!("api/organizations/{organization}/chat_conversations");
        let conversation = format!("{collection}/{id}");
        let incognito = self.url("new?incognito")?;
        self.send(
            self.request(Method::POST, &collection, &cookie, &incognito)?
                .json(&json!({
                    "uuid": id,
                    "name": "",
                    "is_temporary": true,
                })),
        )
        .await?;

        let referer = self.url(&format!("chat/{id}"))?;
        let paprika = (paid && turn.thinking).then_some("extended");
        self.send(
            self.request(Method::PUT, &conversation, &cookie, &referer)?
                .json(&json!({
                    "settings": {"paprika_mode": paprika},
                })),
        )
        .await?;

        #[derive(Deserialize)]
        struct UploadedFile {
            file_uuid: Uuid,
        }
        let mut files = Vec::with_capacity(turn.images.len());
        let upload_path = format!("api/{organization}/upload");
        for image in std::mem::take(&mut turn.images) {
            let form = Form::new().part("file", Part::bytes(image.bytes).file_name(image.filename));
            let uploaded: UploadedFile = self
                .json(
                    self.request(Method::POST, &upload_path, &cookie, &referer)?
                        .multipart(form),
                )
                .await?;
            if uploaded.file_uuid.is_nil() {
                return Err(ProxyError::protocol(
                    "Claude Web returned an invalid file UUID",
                ));
            }
            files.push(uploaded.file_uuid);
        }
        let body = if files.is_empty() {
            drop(permit);
            body
        } else {
            drop(body);
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                turn.encode(model.as_deref(), &files)
            })
            .await
            .map_err(|_| ProxyError::protocol("Claude Web request encoding failed"))??
        };
        let response = self
            .send(
                self.request(
                    Method::POST,
                    &format!("{conversation}/completion"),
                    &cookie,
                    &referer,
                )?
                .header(ACCEPT, "text/event-stream")
                .header(CONTENT_TYPE, "application/json")
                .body(body),
            )
            .await?;
        let sse = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
        if !sse {
            return Err(ProxyError::protocol(
                "Claude Web did not return an SSE response",
            ));
        }
        Ok(stream::translate(
            response,
            id,
            route.model.clone(),
            paid,
            streaming,
        ))
    }
}

impl Provider for ClaudeWeb {
    fn name(&self) -> &'static str {
        CLAUDE_WEB_PROVIDER
    }

    fn validate_request(
        &self,
        request: &GenerationRequest,
        route: &RequestRoute,
    ) -> Result<(), ProxyError> {
        request::validate(request, route)
    }

    fn generate(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        _context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        Box::pin(self.clone().start(request, route, account))
    }
}

pub struct ClaudeWebAccountUsage;

impl AccountUsageProvider for ClaudeWebAccountUsage {
    fn name(&self) -> &'static str {
        CLAUDE_WEB_PROVIDER
    }

    fn capabilities(&self) -> UsageCapabilities {
        UsageCapabilities::default()
    }

    fn empty_usage(&self) -> UsageData {
        UsageData::unsupported()
    }

    fn decode_cached(&self, _snapshot: &serde_json::Value) -> Result<UsageData, UsageError> {
        Ok(UsageData::unsupported())
    }
}

fn session_header(session: &str) -> Option<HeaderValue> {
    if session.is_empty()
        || session.len() > MAX_SESSION_BYTES
        || !session
            .bytes()
            .all(|b| matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
    {
        return None;
    }
    let mut header = HeaderValue::from_str(&format!("sessionKey={session}")).ok()?;
    header.set_sensitive(true);
    Some(header)
}

fn authentication_error() -> ProxyError {
    ProxyError::new(
        401,
        FailureKind::Authentication,
        "Claude Web session was rejected",
    )
}

fn status_error(response: &Response) -> ProxyError {
    let status = response.status().as_u16();
    let challenge = response
        .headers()
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge");
    let mut error = match status {
        400 | 422 => ProxyError::new(
            status,
            FailureKind::InvalidRequest,
            "Claude Web did not accept the request payload",
        ),
        401 => authentication_error(),
        403 if challenge => ProxyError::new(
            403,
            FailureKind::Permission,
            "Claude Web returned a browser challenge",
        )
        .with_code("claude_web_browser_challenge"),
        403 => ProxyError::new(
            403,
            FailureKind::Permission,
            "Claude Web denied the request",
        ),
        429 => ProxyError::new(
            429,
            FailureKind::RateLimit,
            "Claude Web rate limited the request",
        ),
        _ => ProxyError::new(
            502,
            FailureKind::Upstream,
            "Claude Web rejected the upstream request",
        ),
    };
    error.upstream_status = Some(status);
    if status == 429 {
        error.retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| *seconds <= 86_400);
    }
    error
}
