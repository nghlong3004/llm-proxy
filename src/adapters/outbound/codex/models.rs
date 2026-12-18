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
