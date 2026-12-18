//! Explicit model registration and route precedence with synthetic providers.
use llm_proxy::{
    adapters::inbound::http::anthropic::Messages,
    application::request_routing::ConfiguredRequestRoutingPolicy,
    config::Config,
    domain::RequestPurpose,
    ports::{
        protocol_adapter::ProtocolAdapter,
        request_routing::{RequestRoutingPolicy, RouteOptions, ServiceTier},
    },
};
use serde_json::json;

fn config(text: &str) -> ConfiguredRequestRoutingPolicy {
    let config: Config = toml::from_str(text).unwrap();
    config.validate().unwrap();
    config.routing()
}

#[test]
fn direct_gpt_models_do_not_populate_the_local_catalog() {
    let routing = config("");
    assert!(routing.catalog().is_empty());
    for id in ["gpt-5.5", "gpt-6-luna", "gpt-99.1-future-preview"] {
        let route = routing.resolve_route(id, None).unwrap();
        assert_eq!(route.model, id);
        assert_eq!(route.provider, "codex");
    }
    let direct = routing.resolve_route("gpt-99.1-future-fast", None).unwrap();
    assert_eq!(direct.model, "gpt-99.1-future");
    assert!(
        matches!(direct.options, RouteOptions::Codex(options) if options.service_tier == Some(ServiceTier::Priority))
    );
    assert!(routing.catalog().is_empty());
    for invalid in [
        "gpt-",
        "gpt-foo",
        "gpt-5..1",
        "gpt-5-",
        "gpt-5/a",
        "gpt-5 x",
        "gpt-5--fast",
        "unknown",
    ] {
        assert!(routing.recognize_model(invalid).is_err(), "{invalid}");
    }
    assert!(
        routing
            .recognize_model(&format!("gpt-5-{}", "x".repeat(128)))
            .is_err()
    );
}

#[test]
fn catalog_only_lists_explicit_registrations_and_aliases() {
    let routing = config("[aliases]\nquick = 'gpt-42'\n[models.custom]\n");
    assert_eq!(
        routing.catalog().into_iter().collect::<Vec<_>>(),
        ["custom", "gpt-42", "quick"]
    );
}

#[test]
fn native_claude_registration_and_explicit_family_alias_route_to_the_provider() {
    let config = config(
        "[models.'claude-sonnet-4-6']\nprovider = 'test-provider'\n\
         [aliases]\nsonnet = 'claude-sonnet-4-6'\n",
    );
    assert_eq!(
        config
            .resolve_route("claude-sonnet-4-6[1m]", None)
            .unwrap()
            .model,
        "claude-sonnet-4-6"
    );
    assert!(config.resolve_route("opus", None).is_err());
    let policy = config;
    let request = Messages
        .decode(json!({
            "model":"sonnet", "messages":[{"role":"user","content":"synthetic"}]
        }))
        .unwrap();
    let route = policy.route(&request).unwrap();
    assert_eq!(route.provider, "test-provider");
    assert_eq!(route.model, "claude-sonnet-4-6");
}

#[test]
fn explicit_review_route_overrides_model_policy_without_affecting_conversation() {
    let config = config(
        "default_provider = 'test-provider'\naliases.sonnet = 'claude-sonnet-4-6'\n\
         [auto_review]\nprovider = 'codex'\nmodel = 'gpt-6-luna'\n\
         [models.'claude-sonnet-4-6']\nprovider = 'test-provider'\n",
    );
    let policy = config;
    let mut request = Messages
        .decode(json!({
            "model":"sonnet", "messages":[{"role":"user","content":"synthetic"}]
        }))
        .unwrap();
    assert_eq!(policy.route(&request).unwrap().provider, "test-provider");
    request.purpose = RequestPurpose::ActionReview;
    let review = policy.route(&request).unwrap();
    assert_eq!(review.provider, "codex");
    assert_eq!(review.model, "gpt-6-luna");
}

#[test]
fn review_without_provider_override_uses_its_own_model_policy() {
    let config = config(
        "aliases.opus = 'gpt-6.1-sol'\n\
         [auto_review]\nmodel = 'claude-sonnet-4-6'\n\
         [models.'claude-sonnet-4-6']\nprovider = 'test-provider'\n",
    );
    let policy = config;
    let mut request = Messages
        .decode(json!({
            "model":"opus", "messages":[{"role":"user","content":"synthetic"}]
        }))
        .unwrap();
    assert_eq!(policy.route(&request).unwrap().provider, "codex");
    request.purpose = RequestPurpose::ActionReview;
    assert_eq!(policy.route(&request).unwrap().provider, "test-provider");
}

#[test]
fn provider_specific_suffixes_are_not_treated_as_codex_service_tiers() {
    let config = config(
        "[models.'native-fast']\nprovider = 'test-provider'\n\
         [models.'gpt-5.5']\nprovider = 'codex'\n",
    );
    let native = config.resolve_route("native-fast", None).unwrap();
    assert_eq!(native.model, "native-fast");
    assert_eq!(native.options, RouteOptions::Standard);
    assert!(matches!(
        config.resolve_route("gpt-5.5-fast", None).unwrap().options,
        RouteOptions::Codex(llm_proxy::ports::request_routing::CodexOptions {
            service_tier: Some(ServiceTier::Priority),
            ..
        })
    ));
}

#[test]
fn native_alias_target_is_registered_for_direct_requests() {
    let config = config(
        "default_provider = 'test-provider'\naliases.sonnet = 'claude-sonnet-4-6'\n\
         [auto_review]\nmodel = 'sonnet'\n",
    );
    assert_eq!(
        config
            .resolve_route("claude-sonnet-4-6", None)
            .unwrap()
            .model,
        "claude-sonnet-4-6"
    );
    assert_eq!(
        config.resolve_route("sonnet", None).unwrap().model,
        "claude-sonnet-4-6"
    );
    assert!(config.resolve_route("gemini-not-registered", None).is_err());
}

#[test]
fn exact_codex_lane_policy_overrides_a_native_default_provider() {
    let config = config(
        "default_provider = 'test-provider'\naliases.sonnet = 'claude-sonnet-4-6'\n\
         [auto_review]\nmodel = 'sonnet'\n\
         [models.'gpt-5.5-fast']\nprovider = 'codex'\n",
    );
    let policy = config;
    let request = Messages
        .decode(json!({
            "model":"gpt-5.5-fast", "messages":[{"role":"user","content":"synthetic"}]
        }))
        .unwrap();
    assert_eq!(policy.route(&request).unwrap().provider, "codex");
}

#[test]
fn review_override_normalizes_codex_lanes_after_alias_recognition_with_native_default() {
    let config = config(
        "default_provider='test-provider'\n[auto_review]\nprovider='codex'\nmodel='gpt-5.5-fast'\n[aliases]\nquick='gpt-5.5-ultrafast'\n",
    );
    for (name, tier) in [
        ("gpt-5.5-fast", ServiceTier::Priority),
        ("quick", ServiceTier::Ultrafast),
    ] {
        config.recognize_model(name).unwrap();
        let route = config.resolve_route(name, Some("codex")).unwrap();
        assert_eq!(route.provider, "codex");
        assert_eq!(route.model, "gpt-5.5");
        assert!(
            matches!(route.options, RouteOptions::Codex(options) if options.service_tier == Some(tier) && options.search_model == "gpt-5.5")
        );
    }
    assert_eq!(
        config.resolve_route("gpt-5.5-fast", None).unwrap().model,
        "gpt-5.5-fast"
    );
}

#[test]
fn empty_provider_and_blank_aliases_are_rejected() {
    for snippet in [
        "default_provider = ' '",
        "[models.native]\nprovider = ' '",
        "[aliases]\n' ' = 'gpt-5.5'",
        "[aliases]\nquick = ' '",
    ] {
        let config: Config = toml::from_str(snippet).unwrap();
        assert!(config.validate().is_err());
    }
}

#[test]
fn aliases_resolve_exact_ids_before_family_and_keep_direct_targets() {
    let config = config(
        r#"
        [aliases]
        sonnet = "gpt-6.2-sol"
        opus = "gpt-6.3-astra"
        haiku = "gpt-6-luna"
        "claude-sonnet-4-6" = "pinned"
        [models."claude-sonnet-4-5"]
        "#,
    );
    for (input, target) in [
        ("sonnet", "gpt-6.2-sol"),
        ("claude-sonnet-5-5[1m]", "gpt-6.2-sol"),
        ("claude-sonnet-4-6[1m]", "pinned"),
        ("claude-sonnet-4-5", "claude-sonnet-4-5"),
        ("claude-opus-4-6", "gpt-6.3-astra"),
        ("gpt-6.3-astra", "gpt-6.3-astra"),
        ("claude-haiku-4-5", "gpt-6-luna"),
    ] {
        config.recognize_model(input).unwrap();
        assert_eq!(
            config.resolve_route(input, None).unwrap().model,
            target,
            "{input}"
        );
    }
    assert!(config.catalog().contains("gpt-6.3-astra"));
    assert!(!config.catalog().contains("fable"));
    assert!(config.recognize_model("claude-fable-5").is_err());
    assert!(config.recognize_model("claude-unknown-5").is_err());
    assert!(matches!(
        config.resolve_route("claude-sonnet-5-5", None).unwrap().options,
        RouteOptions::Codex(options) if options.search_model == "gpt-6.2-sol"
    ));
}

#[test]
fn tier_suffix_on_alias_uses_target_model_and_its_policy() {
    let config = config(
        "[aliases]
quick = 'gpt-6.2-sol'
quick-fast = 'gpt-5.5'
[models.'gpt-6.2-sol']
search_model = 'custom-search'
",
    );
    assert_eq!(
        config.resolve_route("quick-fast", None).unwrap().model,
        "gpt-5.5"
    );
    assert_eq!(
        config.resolve_route("quick-ultrafast[1m]", None).unwrap(),
        config.resolve_route("gpt-6.2-sol-ultrafast", None).unwrap()
    );
}
