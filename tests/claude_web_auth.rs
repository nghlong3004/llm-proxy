//! Claude Web account import against an isolated, synthetic identity endpoint.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use llm_proxy::{
    accounts::{Account, Store},
    authentication::claude_web::ClaudeWebAuth,
};
use serde_json::{Value, json};
use std::{
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

const API_ORG: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const CHAT_ORG: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const OTHER_ORG: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const SUBJECT: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_SUBJECT: &str = "22222222-2222-4222-8222-222222222222";

#[derive(Default)]
struct Upstream(Mutex<Vec<&'static str>>);

async fn bootstrap(State(state): State<Arc<Upstream>>, headers: HeaderMap) -> Response {
    let subject = match headers.get("cookie").and_then(|value| value.to_str().ok()) {
        Some("sessionKey=synthetic-one" | "sessionKey=synthetic-renewed") => Some(SUBJECT),
        Some("sessionKey=synthetic-two") => Some(OTHER_SUBJECT),
        _ => None,
    };
    state.0.lock().unwrap().push("bootstrap");
    if let Some(subject) = subject {
        Json(json!({"account": {"uuid": subject}})).into_response()
    } else {
        (StatusCode::UNAUTHORIZED, "synthetic secret upstream body").into_response()
    }
}

async fn organizations(State(state): State<Arc<Upstream>>) -> Json<Value> {
    state.0.lock().unwrap().push("organizations");
    Json(json!([
        {"id": 10, "uuid": API_ORG, "capabilities": ["api"]},
        {"id": 20, "uuid": OTHER_ORG, "capabilities": ["chat"]},
        {"id": 30, "uuid": CHAT_ORG, "capabilities": ["chat", "claude_max"]}
    ]))
}

struct Fixture {
    _dir: tempfile::TempDir,
    upstream: Arc<Upstream>,
    store: Store,
    auth: ClaudeWebAuth,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let upstream = Arc::new(Upstream::default());
        let app = Router::new()
            .route("/api/bootstrap", get(bootstrap))
            .route("/api/organizations", get(organizations))
            .with_state(upstream.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth =
            ClaudeWebAuth::with_endpoint(&format!("http://{}/", listener.local_addr().unwrap()))
                .unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        Self {
            _dir: dir,
            upstream,
            store,
            auth,
            server,
        }
    }

    async fn add(&self, name: &str, cookie: &str, organization: Option<&str>) -> Account {
        let organization = organization.map(|id| id.parse().unwrap());
        llm_proxy::application::account_commands::login_for(
            self.store.clone(),
            "claude-web".into(),
            name.into(),
            async { Ok(self.auth.authenticate(cookie.into(), organization).await?) },
        )
        .await
        .unwrap()
    }

    fn take_calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.upstream.0.lock().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn bootstrap_import_pins_user_workspace_and_generation() {
    let fixture = Fixture::new().await;
    let invalid = fixture
        .auth
        .authenticate("sessionKey=synthetic-one; extra=bad".into(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(invalid.status, 400);
    assert!(fixture.take_calls().is_empty());
    let failure = fixture
        .auth
        .authenticate("unrecognized-session".into(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(failure.status, 401);
    assert!(!failure.to_string().contains("synthetic secret"));
    assert_eq!(fixture.take_calls(), ["bootstrap"]);
    let denied = fixture
        .auth
        .authenticate("synthetic-one".into(), Some(API_ORG.parse().unwrap()))
        .await
        .err()
        .unwrap();
    assert_eq!(denied.status, 403);

    let original = fixture
        .add("primary", "sessionKey=synthetic-one\n", None)
        .await;
    let renewed = fixture.add("primary", "synthetic-renewed", None).await;
    assert_eq!(original.id, renewed.id);
    assert_eq!(renewed.subject, SUBJECT);
    assert_eq!(renewed.workspace, CHAT_ORG);
    assert_ne!(original.generation, renewed.generation);
    let other_workspace = fixture
        .add("workspace", "synthetic-renewed", Some(OTHER_ORG))
        .await;
    let other_user = fixture.add("secondary", "synthetic-two", None).await;
    assert_ne!(renewed.id, other_workspace.id);
    assert_ne!(renewed.id, other_user.id);
    assert_eq!(other_workspace.workspace, OTHER_ORG);
}

#[test]
fn cli_rejects_malformed_session_without_network_or_secret_disclosure() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
        .arg("--state-dir")
        .arg(dir.path())
        .args(["accounts", "add", "claude-web", "--name", "synthetic"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"synthetic-secret; other=invalid\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("Provide a valid Claude Web sessionKey on stdin"));
    assert!(!error.contains("synthetic-secret"));
    assert!(
        Store::open(dir.path())
            .unwrap()
            .list()
            .unwrap()
            .accounts
            .is_empty()
    );
}
