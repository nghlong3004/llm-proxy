//! Errors preserve retry classification without retaining credential-bearing bodies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailureKind {
    AccountChanged,
    Quota { reset_at: u64 },
    Authentication,
    RateLimit,
    Permission,
    InvalidRequest,
    Upstream,
    Transport,
    Protocol,
    NoAccounts,
    Storage,
}
/// Only static descriptions, known enum labels and schema paths belong here.
/// The client-facing error message may include arbitrary input.
#[derive(Clone, Debug, Default)]
pub(crate) struct Diagnostic {
    pub message: &'static str,
    pub field: String,
    pub websocket_close_code: Option<u16>,
    pub received: Option<&'static str>,
    pub supported: &'static [&'static str],
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProxyError {
    /// Stable, static diagnostic label: safe to log without payloads or error text.
    pub code: &'static str,
    pub(crate) diagnostic: Option<Box<Diagnostic>>,
    pub status: u16,
    pub kind: FailureKind,
    pub message: String,
    /// The provider explicitly identified a transient failure before inference submission.
    pub(crate) retry_before_dispatch: bool,
    pub retry_after: Option<u64>,
    pub upstream_status: Option<u16>,
    /// Only recognized wire field names; never retain an upstream-supplied value.
    pub upstream_parameter: Option<&'static str>,
}
impl ProxyError {
    pub fn new(status: u16, kind: FailureKind, message: impl Into<String>) -> Self {
        let code = match kind {
            FailureKind::InvalidRequest => "invalid_request",
            FailureKind::AccountChanged => "account_changed",
            FailureKind::Quota { .. } => "subscription_quota_exhausted",
            FailureKind::Authentication => "account_authentication_failed",
            FailureKind::RateLimit => "rate_limited",
            FailureKind::Permission => "upstream_permission_denied",
            FailureKind::Upstream => "upstream_error",
            FailureKind::Transport => "upstream_transport_error",
            FailureKind::Protocol => "upstream_protocol_error",
            FailureKind::NoAccounts => "no_usable_account",
            FailureKind::Storage => "account_storage_error",
        };
        Self {
            code,
            status,
            kind,
            message: message.into(),
            retry_before_dispatch: false,
            retry_after: None,
            upstream_status: None,
            upstream_parameter: None,
            diagnostic: None,
        }
    }
    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = code;
        self
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(400, FailureKind::InvalidRequest, message)
    }
    pub(crate) fn validation(message: &'static str) -> Self {
        Self::invalid(message).describe(message)
    }

    pub(crate) fn describe(mut self, message: &'static str) -> Self {
        self.diagnostic.get_or_insert_default().message = message;
        self
    }

    pub(crate) fn websocket_close(mut self, code: Option<u16>) -> Self {
        self.diagnostic.get_or_insert_default().websocket_close_code = code;
        self
    }

    pub(crate) fn choices(
        mut self,
        received: Option<&'static str>,
        supported: &'static [&'static str],
    ) -> Self {
        let detail = self.diagnostic.get_or_insert_default();
        detail.received = received;
        detail.supported = supported;
        self
    }

    pub(crate) fn at(self, field: &'static str) -> Self {
        self.prepend(field)
    }

    pub(crate) fn at_index(self, field: &'static str, index: usize) -> Self {
        self.prepend(&format!("{field}[{index}]"))
    }

    fn prepend(mut self, prefix: &str) -> Self {
        let field = &mut self.diagnostic.get_or_insert_default().field;
        if !field.is_empty() {
            field.insert(0, '.');
        }
        field.insert_str(0, prefix);
        self
    }

    /// Protocol descriptions are static because upstream data must never reach logs.
    pub fn protocol(message: &'static str) -> Self {
        Self::new(502, FailureKind::Protocol, message).describe(message)
    }
    pub fn storage() -> Self {
        Self::new(
            500,
            FailureKind::Storage,
            "Cannot access proxy account storage",
        )
    }
    pub fn transport() -> Self {
        Self::new(
            502,
            FailureKind::Transport,
            "Provider connection failed; this request was not automatically replayed",
        )
    }
    pub fn is_quota(&self) -> bool {
        matches!(self.kind, FailureKind::Quota { .. })
    }
    pub fn quota_reset(&self) -> Option<u64> {
        match self.kind {
            FailureKind::Quota { reset_at } => Some(reset_at),
            _ => None,
        }
    }
}
impl From<crate::domain::account::SelectionError> for ProxyError {
    fn from(error: crate::domain::account::SelectionError) -> Self {
        match error {
            crate::domain::account::SelectionError::Exhausted { retry_after } => Self {
                code: "subscription_quota_exhausted",
                status: 429,
                kind: FailureKind::Quota {
                    reset_at: crate::domain::time::now().saturating_add(retry_after),
                },
                message: "All signed-in accounts have exhausted their quota".into(),
                retry_before_dispatch: false,
                retry_after: Some(retry_after),
                upstream_status: None,
                upstream_parameter: None,
                diagnostic: None,
            },
            crate::domain::account::SelectionError::NoAccounts => Self::new(
                503,
                FailureKind::NoAccounts,
                "No usable account. Run: llm-proxy accounts add codex --name NAME",
            ),
            crate::domain::account::SelectionError::Storage(_) => Self::storage(),
        }
    }
}
