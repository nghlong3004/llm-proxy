//! Configuration and explicit model routing, independent of account selection.
use crate::ports::request_routing::{CodexOptions, RequestRoute, RouteOptions, ServiceTier};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

pub const DEFAULT_CODEX_EFFORT: crate::domain::ReasoningEffort =
    crate::domain::ReasoningEffort::Medium;
pub const CODEX_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
pub const CODEX_ACCOUNT_ENDPOINT: &str = "https://chatgpt.com/backend-api";
pub const CLAUDE_WEB_PROVIDER: &str = "claude-web";
pub const BUILTIN_MODELS: &[&str] = &[
    "gpt-5.2",
    "gpt-5.3-codex",
    "gpt-5.3-codex-spark",
    "gpt-5.4",
    "gpt-5.4-mini",
    "gpt-5.5",
    "gpt-5.6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-6-astra",
    "gpt-6-luna",
    "gpt-6-sol",
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6.2-sol",
    "gpt-6.2-astra",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_model: Option<String>,
    #[serde(alias = "default_backend")]
    pub default_provider: String,
    pub aliases: BTreeMap<String, String>,
    pub models: BTreeMap<String, ModelPolicy>,
    pub listen_address: IpAddr,
    #[serde(alias = "port")]
    pub listen_port: u16,
    pub codex_endpoint: String,
    pub codex_account_endpoint: String,
    pub log_level: String,
    pub auto_review: AutoReviewConfig,
    pub recovery: RecoveryConfig,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            default_model: None,
            default_provider: "codex".into(),
            aliases: BTreeMap::new(),
            models: BTreeMap::new(),
            listen_address: Ipv4Addr::LOCALHOST.into(),
            listen_port: 18765,
            codex_endpoint: CODEX_ENDPOINT.into(),
            codex_account_endpoint: CODEX_ACCOUNT_ENDPOINT.into(),
            log_level: "info".into(),
            auto_review: AutoReviewConfig::default(),
            recovery: RecoveryConfig::default(),
        }
    }
}
/// Action-review routing defaults to Luna; the provider inherits the default route.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoReviewConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
}
impl Default for AutoReviewConfig {
    fn default() -> Self {
        Self {
            provider: None,
            model: Some("gpt-6-luna".into()),
        }
    }
}

/// Hard request bounds, separate from any per-provider timeout or idle limits.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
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

    fn validate(self) -> Result<()> {
        if !(1..=Self::MAX_SELECTIONS).contains(&self.max_account_selections) {
            bail!(
                "recovery.max_account_selections must be 1–{}",
                Self::MAX_SELECTIONS
            );
        }
        if !(1..=Self::MAX_DISPATCHES).contains(&self.max_inference_dispatches) {
            bail!(
                "recovery.max_inference_dispatches must be 1–{}",
                Self::MAX_DISPATCHES
            );
        }
        if !(1..=Self::MAX_TIMEOUT_SECONDS).contains(&self.pre_output_timeout_seconds) {
            bail!(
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

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelPolicy {
    /// Outbound provider for this canonical model; otherwise inherits default_provider.
    pub provider: Option<String>,
    pub search_model: Option<String>,
}
impl Config {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("config.toml");
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut table: toml::Table =
                    toml::from_str(&text).context("Invalid config.toml")?;
                if table.contains_key("model_mappings") {
                    bail!(
                        "config.toml: model_mappings was removed. Move Codex targets to \
                         [aliases], e.g. sonnet = \"gpt-6.2-sol\""
                    );
                }
                if table.contains_key("tool_result_compaction") {
                    bail!(
                        "config.toml: remove [tool_result_compaction]. The proxy now preserves full tool results"
                    );
                }
                if let Some(models) = table.get_mut("models").and_then(toml::Value::as_table_mut) {
                    for key in ["responses_lite", "native_web_search"] {
                        let removed = models
                            .iter_mut()
                            .filter_map(|(_, value)| value.as_table_mut())
                            .filter_map(|policy| policy.remove(key))
                            .count();
                        if removed > 0 {
                            eprintln!(
                                "WARN config.toml: remove models.*.{key}. This setting is ignored. Responses follows the client format and web search settings."
                            );
                        }
                    }
                }
                table.try_into().context("Invalid config.toml")
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.log_level
            .parse::<tracing::level_filters::LevelFilter>()
            .context("Invalid log_level; use off, error, warn, info, debug or trace")?;
        self.recovery.validate()?;
        let model = self
            .default_model
            .as_deref()
            .context("Set default_model in config.toml or pass serve --default-model MODEL")?;
        if model.trim().is_empty() {
            bail!("Default model cannot be empty");
        }
        validate_endpoint(&self.codex_endpoint)?;
        validate_endpoint(&self.codex_account_endpoint)?;
        validate_route_provider(&self.default_provider).context("Invalid default_provider")?;
        for (model, policy) in &self.models {
            if let Some(provider) = &policy.provider {
                validate_route_provider(provider)
                    .with_context(|| format!("Invalid provider for model '{model}'"))?;
            }
        }
        if self.listen_port == 0 {
            bail!("Port must be between 1 and 65535");
        }
        for (name, target) in &self.aliases {
            if name.trim().is_empty() || target.trim().is_empty() {
                bail!("Model aliases require nonblank names and targets");
            }
        }
        if let Some(provider) = &self.auto_review.provider {
            validate_route_provider(provider).context("Invalid auto_review.provider")?;
        }
        if let Some(model) = &self.auto_review.model {
            if model.trim().is_empty() {
                bail!("auto_review.model cannot be empty");
            }
            self.resolve_route(model, self.auto_review.provider.as_deref())
                .context("Invalid auto_review.model")?;
        }
        Ok(())
    }
    /// Recognize aliases and registered models without provider capability or account checks.
    pub fn recognize_model(&self, requested: &str) -> Result<()> {
        self.model_target(requested).map(|_| ())
    }

    fn model_target<'a>(&'a self, requested: &'a str) -> Result<Cow<'a, str>> {
        let requested = requested.strip_suffix("[1m]").unwrap_or(requested);
        let base = base_model(requested);
        if let Some(target) = self.aliases.get(requested) {
            Ok(Cow::Borrowed(target))
        } else if self.is_registered(requested) {
            Ok(Cow::Borrowed(requested))
        } else if let Some(family) = claude_family(requested) {
            self.aliases
                .get(family)
                .or(self.default_model.as_ref())
                .map(|target| Cow::Borrowed(target.as_str()))
                .context("No default model configured")
        } else if base != requested
            && let Some(target) = self.aliases.get(base)
        {
            let suffix = &requested[base.len()..];
            Ok(Cow::Owned(format!("{}{suffix}", base_model(target))))
        } else if base != requested && self.is_registered(base) {
            Ok(Cow::Borrowed(requested))
        } else {
            bail!("Unknown model '{requested}'; use GET /v1/models or configure a model alias")
        }
    }

    /// Only configured IDs and known model families with numeric versions are loggable.
    pub(crate) fn diagnostic_model<'a>(&self, requested: &'a str) -> Option<&'a str> {
        if requested.len() > 128 {
            return None;
        }
        let id = requested.strip_suffix("[1m]").unwrap_or(requested);
        let known = self.is_registered(id) || self.is_registered(base_model(id));
        let family = claude_family(id).is_some_and(|family| {
            id == family
                || id
                    .strip_prefix("claude-")
                    .and_then(|s| s.strip_prefix(family))
                    .and_then(|s| s.strip_prefix('-'))
                    .is_some_and(|version| {
                        version.split(['-', '.']).all(|part| {
                            (1..=8).contains(&part.len())
                                && part.bytes().all(|b| b.is_ascii_digit())
                        })
                    })
        });
        (known || family).then_some(requested)
    }

    fn is_registered(&self, id: &str) -> bool {
        BUILTIN_MODELS.contains(&id)
            || self.models.contains_key(id)
            || self.default_model.as_deref() == Some(id)
            || self.aliases.contains_key(id)
            || self.aliases.values().any(|target| target == id)
    }

    /// Resolve the final provider before applying provider-specific model normalization.
    pub fn resolve_route(
        &self,
        requested: &str,
        provider_override: Option<&str>,
    ) -> Result<RequestRoute> {
        let target = self.model_target(requested)?;
        let target = target.as_ref();
        let policy = self
            .models
            .get(target)
            .or_else(|| self.models.get(base_model(target)));
        let provider = provider_override
            .or_else(|| policy.and_then(|policy| policy.provider.as_deref()))
            .unwrap_or(&self.default_provider);
        if provider.trim().is_empty() || target.trim().is_empty() {
            bail!("Request route provider and model must not be empty");
        }
        if provider != "codex" {
            return Ok(RequestRoute {
                provider: provider.into(),
                model: target.into(),
                options: RouteOptions::Standard,
            });
        }
        let (id, service_tier) = if let Some(id) = target.strip_suffix("-ultrafast") {
            (id, Some(ServiceTier::Ultrafast))
        } else if let Some(id) = target.strip_suffix("-fast") {
            (id, Some(ServiceTier::Priority))
        } else {
            (target, None)
        };
        let options = CodexOptions {
            service_tier,
            search_model: policy
                .and_then(|policy| policy.search_model.clone())
                .unwrap_or_else(|| id.replace("-luna", "-sol")),
        };
        Ok(RequestRoute {
            provider: provider.into(),
            model: id.into(),
            options: RouteOptions::Codex(options),
        })
    }
    pub fn catalog(&self) -> BTreeSet<String> {
        let mut models: BTreeSet<String> = BUILTIN_MODELS.iter().map(|s| (*s).into()).collect();
        models.extend(self.default_model.iter().cloned());
        models.extend(self.aliases.keys().cloned());
        models.extend(self.aliases.values().cloned());
        models.extend(self.models.keys().cloned());
        models.extend(["haiku", "sonnet", "opus", "fable"].map(str::to_owned));
        models
    }
}
fn validate_route_provider(provider: &str) -> Result<()> {
    if provider.trim().is_empty() {
        bail!("Provider cannot be empty");
    }
    if matches!(provider, "agy" | CLAUDE_WEB_PROVIDER) {
        bail!("Inference provider '{provider}' was removed; use Codex");
    }
    Ok(())
}

fn base_model(id: &str) -> &str {
    id.strip_suffix("-ultrafast")
        .or_else(|| id.strip_suffix("-fast"))
        .unwrap_or(id)
}
fn claude_family(id: &str) -> Option<&'static str> {
    ["haiku", "sonnet", "opus", "fable"]
        .into_iter()
        .find(|family| {
            id == *family
                || id
                    .strip_prefix("claude-")
                    .and_then(|suffix| suffix.split_once('-'))
                    .is_some_and(|(head, _)| head == *family)
        })
}
pub fn state_dir() -> Result<PathBuf> {
    if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(state).join("llm-proxy"));
    }
    Ok(
        PathBuf::from(std::env::var_os("HOME").context("HOME is not set; pass --state-dir")?)
            .join(".local/state/llm-proxy"),
    )
}
pub fn validate_endpoint(endpoint: &str) -> Result<()> {
    let url = url::Url::parse(endpoint).context("Invalid upstream URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("Upstream URL cannot contain credentials, query or fragment");
    }
    let loopback = url
        .host_str()
        .is_some_and(|s| s == "localhost" || s == "127.0.0.1" || s == "[::1]");
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        bail!("Upstream URL must use HTTPS (HTTP is only permitted on loopback)");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_config_defaults_and_rejects_unbounded_settings() {
        let with_defaults: Config = toml::from_str("default_model = 'gpt-6.1-sol'").unwrap();
        with_defaults.validate().unwrap();
        assert_eq!(with_defaults.recovery.max_account_selections, 64);
        assert_eq!(with_defaults.recovery.max_inference_dispatches, 128);
        assert_eq!(with_defaults.recovery.pre_output_timeout_seconds, 300);
        for (name, upper) in [
            ("max_account_selections", 64),
            ("max_inference_dispatches", 128),
            ("pre_output_timeout_seconds", 3600),
        ] {
            for value in [0, upper + 1] {
                let configured: Config = toml::from_str(&format!(
                    "default_model = 'gpt-6.1-sol'\n[recovery]\n{name} = {value}"
                ))
                .unwrap();
                assert!(
                    configured
                        .validate()
                        .unwrap_err()
                        .to_string()
                        .contains(name)
                );
            }
        }
    }

    #[test]
    fn aliases_use_selected_default_and_unknown_models_do_not_fall_back() {
        let c = Config {
            default_model: Some("gpt-6.1-sol".into()),
            ..Config::default()
        };
        assert_eq!(
            c.resolve_route("claude-sonnet-4-6[1m]", None)
                .unwrap()
                .model,
            "gpt-6.1-sol"
        );
        assert!(c.resolve_route("made-up-model", None).is_err());
        assert_eq!(c.resolve_route("gpt-5.4", None).unwrap().model, "gpt-5.4");
    }
    #[test]
    fn obsolete_model_flags_are_ignored_without_accepting_unknown_keys() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("config.toml");
        let text = r#"
            default_model = "custom"
            [models.custom]
            responses_lite = true
            native_web_search = false
            search_model = "search"
            [models.other]
            responses_lite = false
            [aliases]
            small = "custom"
        "#;
        std::fs::write(&path, text).unwrap();
        let config = Config::load(state.path()).unwrap();
        let route = config.resolve_route("small", None).unwrap();
        assert_eq!(route.model, "custom");
        assert!(
            matches!(route.options, RouteOptions::Codex(options) if options.search_model == "search")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let encoded = toml::to_string(&config).unwrap();
        assert!(!encoded.contains("responses_lite") && !encoded.contains("native_web_search"));
        std::fs::write(&path, "[models.custom]\nunknown_setting = true").unwrap();
        assert!(Config::load(state.path()).is_err());
    }
    #[test]
    fn listen_address_defaults_to_loopback_and_can_be_explicitly_set_for_containers() {
        let default = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(default["listen_address"], "127.0.0.1");
        let config: Config =
            toml::from_str("default_model = 'gpt-6.1-sol'\nlisten_address = '0.0.0.0'\n").unwrap();
        config.validate().unwrap();
        assert_eq!(
            serde_json::to_value(config).unwrap()["listen_address"],
            "0.0.0.0"
        );
        assert!(toml::from_str::<Config>("listen_address = 'not-an-ip'").is_err());
    }
}
