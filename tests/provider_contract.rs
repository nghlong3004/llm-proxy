//! Golden requests produced by the real upstream translator, not by our mock.
mod support;
use llm_proxy::{
    adapters::inbound::http::anthropic::Messages,
    adapters::outbound::codex::{
        client::headers, messages::request::translate, reasoning::ReasoningSigner,
    },
    config::Config,
    domain::RequestContext,
    domain::account::Credential,
    ports::protocol_adapter::ProtocolAdapter,
};
use serde_json::{Value, json};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/codex/raine-contract.json")).unwrap()
}
fn compare_case(case: &Value) {
    let request = Messages.decode(case["input"].clone()).unwrap();
    let config = Config {
        providers: support::mapped("codex", &[("sonnet", case["model"].as_str().unwrap())]),
        ..Default::default()
    };
    let actual = translate(
        &request,
        &config.routing().resolve_route("sonnet", None).unwrap(),
        "mock-account",
        "mock-generation",
        &ReasoningSigner::new([0; 32]),
        Some("contract-session"),
    )
    .unwrap();
    assert_eq!(
        actual, case["expected"],
        "upstream contract: {}",
        case["name"]
    );
}
#[test]
fn translated_messages_use_full_contract_for_both_model_families() {
    for case in fixtures().into_iter().filter(|case| case["lite"] == false) {
        compare_case(&case);
        let mut gpt6 = case;
        gpt6["model"] = json!("gpt-6.1-sol");
        gpt6["expected"]["model"] = gpt6["model"].clone();
        compare_case(&gpt6);
    }
}

#[test]
fn codex_protocol_headers_match_raine_with_local_full_lane_branding() {
    let credential = Credential {
        access_token: "mock-access".into(),
        refresh_token: "mock-refresh".into(),
        id_token: None,
        expires_at: u64::MAX,
        subject: "mock-user".into(),
        account_id: "mock-workspace".into(),
        generation: "mock-generation".into(),
    };
    let context = RequestContext {
        request_id: "contract-request".into(),
        session_id: Some("contract-session".into()),
    };
    for lite in [true, false] {
        let mut expected = fixtures()
            .into_iter()
            .find(|case| case["lite"] == lite)
            .unwrap()["expected_headers"]
            .clone();
        // Full lane identifies this application; Lite must use Codex's originator.
        if !lite {
            expected["originator"] = json!("llm-proxy");
            expected["user-agent"] = json!(format!("llm-proxy/{}", env!("CARGO_PKG_VERSION")));
        }
        let actual = headers(&credential, &context, lite, false)
            .unwrap()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), json!(value.to_str().unwrap())))
            .collect::<serde_json::Map<_, _>>();
        assert_eq!(Value::Object(actual), expected, "headers: lite={lite}");
    }
}
