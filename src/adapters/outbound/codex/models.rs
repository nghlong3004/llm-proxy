//! Codex model recognition and service tiers, independent of account selection.
use crate::ports::request_routing::{
    CodexOptions, ModelRules, RequestRoute, RouteOptions, ServiceTier,
};

pub const RULES: ModelRules = ModelRules {
    provider: "codex",
    accepts,
    base_model,
    resolve,
};

/// Derive the diagnostic allowlist from trusted configuration, never from a request.
pub(crate) fn loggable_ids(
    routing: &crate::application::request_routing::ConfiguredRequestRoutingPolicy,
) -> std::collections::BTreeSet<String> {
    let mut models = std::collections::BTreeSet::new();
    for id in routing.catalog().iter().chain(
        routing
            .review_route
            .iter()
            .filter(|r| r.provider == "codex")
            .map(|r| &r.model),
    ) {
        let search = routing
            .models
            .get(id)
            .and_then(|policy| policy.search_model.as_deref());
        let route = resolve(id, search);
        models.insert(route.model);
        if let RouteOptions::Codex(options) = route.options {
            models.insert(options.search_model);
        }
    }
    models.retain(|id| id.len() <= 128);
    models
}

// Accept versioned GPT IDs without advertising an account-specific list of models.
fn accepts(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("gpt-") else {
        return false;
    };
    let mut parts = rest.split('-');
    let Some(version) = parts.next() else {
        return false;
    };
    id.len() <= 128
        && version
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && parts.all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn base_model(id: &str) -> &str {
    id.strip_suffix("-ultrafast")
        .or_else(|| id.strip_suffix("-fast"))
        .unwrap_or(id)
}

fn resolve(target: &str, search_model: Option<&str>) -> RequestRoute {
    let id = base_model(target);
    let service_tier = match &target[id.len()..] {
        "-fast" => Some(ServiceTier::Priority),
        "-ultrafast" => Some(ServiceTier::Ultrafast),
        _ => None,
    };
    RequestRoute {
        provider: RULES.provider.into(),
        model: id.into(),
        options: RouteOptions::Codex(CodexOptions {
            service_tier,
            search_model: search_model
                .map(str::to_owned)
                .unwrap_or_else(|| id.replace("-luna", "-sol")),
        }),
    }
}
