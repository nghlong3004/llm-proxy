//! Identity verification for explicit Claude.ai session import (not an inference client).
//! Protocol reference: Xerxes-2/clewdr v0.13.8, AGPL-3.0,
//! commit 14824f4eae60cedb76f06ee8a235e94d87712f04; bootstrap, organizations and headers.
//! https://github.com/Xerxes-2/clewdr/tree/14824f4eae60cedb76f06ee8a235e94d87712f04

use crate::{
    accounts::Credential,
    adapters::outbound::http::read_bounded,
    config::validate_endpoint,
    domain::error::{FailureKind, ProxyError},
};
use reqwest::{
    RequestBuilder, Response, Url,
    header::{ACCEPT, COOKIE, HeaderValue, ORIGIN, REFERER, RETRY_AFTER},
};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

const CLAUDE_WEB_ENDPOINT: &str = "https://api.anthropic.com/";
pub const MAX_SESSION_BYTES: usize = 16 * 1024;
const MAX_IDENTITY_BYTES: usize = 1024 * 1024;
const HEADERS_TIMEOUT: Duration = Duration::from_secs(30);

/// Verifies stored user and workspace identity using the pinned Clewdr login contract.
pub struct ClaudeWebAuth {
    http: reqwest::Client,
    endpoint: Url,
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
}

impl ClaudeWebAuth {
    pub fn new() -> anyhow::Result<Self> {
        Self::with_endpoint(CLAUDE_WEB_ENDPOINT)
    }

    /// Permit an isolated loopback upstream for contract tests.
    pub fn with_endpoint(endpoint: &str) -> anyhow::Result<Self> {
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
        Ok(Self { http, endpoint })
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
            .json(self.get("api/bootstrap", cookie, &referer)?)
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
            .json(self.get("api/organizations", cookie, &referer)?)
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
            let response = request
                .header(ACCEPT, "application/json")
                .send()
                .await
                .map_err(|_| ProxyError::transport())?;
            if !response.status().is_success() {
                return Err(status_error(&response));
            }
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

    fn get(
        &self,
        path: &str,
        cookie: &HeaderValue,
        referer: &Url,
    ) -> Result<RequestBuilder, ProxyError> {
        Ok(self
            .http
            .get(self.url(path)?)
            .header(COOKIE, cookie)
            .header(ORIGIN, self.endpoint.origin().ascii_serialization())
            .header(REFERER, referer.as_str()))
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
