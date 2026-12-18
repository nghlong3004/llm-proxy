//! File configuration. Routing and provider-specific model rules live outside the parser.
use crate::adapters::outbound::codex::config::{
    CodexConfig, DEFAULT_REVIEW_MODEL, normalize_provider_keys,
};
pub use crate::application::{RecoveryConfig, request_routing::ModelPolicy};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Providers {
    pub codex: CodexConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(alias = "default_backend")]
    pub default_provider: String,
    pub aliases: BTreeMap<String, String>,
    pub models: BTreeMap<String, ModelPolicy>,
    pub listen_address: IpAddr,
    #[serde(alias = "port")]
    pub listen_port: u16,
    pub providers: Providers,
    pub log_level: String,
    pub auto_review: AutoReviewConfig,
    pub recovery: RecoveryConfig,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            default_provider: "codex".into(),
            aliases: BTreeMap::new(),
            models: BTreeMap::new(),
            listen_address: Ipv4Addr::LOCALHOST.into(),
            listen_port: 18765,
            providers: Providers::default(),
            log_level: "info".into(),
            auto_review: AutoReviewConfig::default(),
            recovery: RecoveryConfig::default(),
        }
    }
}
/// The review provider inherits the default route unless overridden.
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
            model: Some(DEFAULT_REVIEW_MODEL.into()),
        }
    }
}

impl Config {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("config.toml");
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut table: toml::Table =
                    toml::from_str(&text).context("Invalid config.toml")?;
                normalize_provider_keys(&mut table)?;
                if table.remove("default_model").is_some() {
                    eprintln!(
                        "WARN config.toml: default_model is ignored. Remove it and configure Claude families in [aliases]."
                    );
                }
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
        self.providers.codex.validate()?;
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
            self.routing()
                .resolve_route(model, self.auto_review.provider.as_deref())
                .context("Invalid auto_review.model")?;
        }
        Ok(())
    }
}

fn validate_route_provider(provider: &str) -> Result<()> {
    if provider.trim().is_empty() {
        bail!("Provider cannot be empty");
    }
    Ok(())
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::request_routing::RouteOptions;

    #[test]
    fn old_endpoint_keys_load_without_rewriting_and_serialize_as_nested_settings() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("config.toml");
        let text = "codex_endpoint = 'http://localhost:8123/responses'\ncodex_account_endpoint = 'https://example.org/accounts'";
        std::fs::write(&path, text).unwrap();
        let config = Config::load(state.path()).unwrap();
        config.validate().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let nested = toml::to_string(&config).unwrap();
        assert!(nested.contains("[providers.codex]"));
        assert!(!nested.contains("codex_endpoint") && !nested.contains("codex_account_endpoint"));
        let parsed: Config = toml::from_str(&nested).unwrap();
        assert_eq!(
            parsed.providers.codex.endpoint,
            "http://localhost:8123/responses"
        );
        assert_eq!(
            parsed.providers.codex.account_endpoint,
            "https://example.org/accounts"
        );
    }

    #[test]
    fn ambiguous_unknown_and_unsafe_provider_settings_are_rejected() {
        let state = tempfile::tempdir().unwrap();
        for text in [
            "codex_endpoint='https://a'\n[providers.codex]\nendpoint='https://b'",
            "codex_account_endpoint='https://a'\n[providers.codex]\naccount_endpoint='https://b'",
            "[providers.unknown]",
            "[providers.codex]\nendpont='https://a'",
            "[providers.codex]\nendpoint='http://example.org'",
            "[providers.codex]\naccount_endpoint='https://user@example.org'",
        ] {
            std::fs::write(state.path().join("config.toml"), text).unwrap();
            assert!(
                Config::load(state.path())
                    .and_then(|config| config.validate())
                    .is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn recovery_config_defaults_and_rejects_unbounded_settings() {
        let with_defaults: Config = toml::from_str("").unwrap();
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
                let configured: Config =
                    toml::from_str(&format!("[recovery]\n{name} = {value}")).unwrap();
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
    fn legacy_default_neither_registers_a_model_nor_routes_unmapped_families() {
        let state = tempfile::tempdir().unwrap();
        std::fs::write(
            state.path().join("config.toml"),
            "default_model = 'legacy'\n[aliases]\nopus = 'custom'",
        )
        .unwrap();
        let config = Config::load(state.path()).unwrap();
        config.validate().unwrap();
        let config = config.routing();
        let error = config
            .resolve_route("claude-sonnet-4-6[1m]", None)
            .unwrap_err();
        assert!(error.to_string().contains("'sonnet' in [aliases]"));
        assert!(config.resolve_route("legacy", None).is_err());
        assert!(!config.catalog().contains("legacy"));
        assert_eq!(config.resolve_route("opus", None).unwrap().model, "custom");
        assert_eq!(
            config.resolve_route("gpt-5.4", None).unwrap().model,
            "gpt-5.4"
        );
    }
    #[test]
    fn obsolete_model_flags_are_ignored_without_accepting_unknown_keys() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("config.toml");
        let text = r#"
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
        let route = config.routing().resolve_route("small", None).unwrap();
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
        let config: Config = toml::from_str("listen_address = '0.0.0.0'\n").unwrap();
        config.validate().unwrap();
        assert_eq!(
            serde_json::to_value(config).unwrap()["listen_address"],
            "0.0.0.0"
        );
        assert!(toml::from_str::<Config>("listen_address = 'not-an-ip'").is_err());
    }
}
