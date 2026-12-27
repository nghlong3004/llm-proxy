//! File configuration. Routing and provider-specific model rules live outside the parser.
use crate::adapters::outbound::codex::config::CodexConfig;
pub use crate::application::RecoveryConfig;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Providers {
    #[serde(flatten)]
    pub compatible: BTreeMap<String, crate::adapters::outbound::openai_compatible::Settings>,
    pub codex: CodexConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_provider: String,
    pub listen_address: IpAddr,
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
            listen_address: Ipv4Addr::LOCALHOST.into(),
            listen_port: 18765,
            providers: Providers::default(),
            log_level: "info".into(),
            auto_review: AutoReviewConfig::default(),
            recovery: RecoveryConfig::default(),
        }
    }
}
/// An omitted classifier is independent of the active conversation provider.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoReviewConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
}

impl Providers {
    pub(crate) fn mappings(&self) -> impl Iterator<Item = (&str, &BTreeMap<String, String>)> {
        std::iter::once(("codex", &self.codex.models)).chain(
            self.compatible
                .iter()
                .map(|(id, settings)| (id.as_str(), &settings.models)),
        )
    }
}

impl Config {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("config.toml");
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let table: toml::Table = toml::from_str(&text).context("Invalid config.toml")?;
                for (old, new) in [
                    ("default_backend", "default_provider"),
                    ("port", "listen_port"),
                    ("codex_endpoint", "providers.codex.endpoint"),
                    ("codex_account_endpoint", "providers.codex.account_endpoint"),
                ] {
                    if table.contains_key(old) {
                        bail!("config.toml: replace {old} with {new}");
                    }
                }
                for key in [
                    "aliases",
                    "models",
                    "profiles",
                    "model_mappings",
                    "default_model",
                ] {
                    if table.contains_key(key) {
                        bail!(
                            "config.toml: remove {key}. Put model mappings under [providers.<id>.models], e.g. [providers.codex.models] with sonnet = 'gpt-6.2-sol'"
                        );
                    }
                }
                if table.contains_key("tool_result_compaction") {
                    bail!(
                        "config.toml: remove [tool_result_compaction]. The proxy now preserves full tool results"
                    );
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
        for (id, settings) in &self.providers.compatible {
            if id.is_empty()
                || id == "codex"
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                bail!("Invalid compatible provider instance ID");
            }
            settings
                .validate()
                .with_context(|| format!("Invalid providers.{id}"))?;
        }
        validate_route_provider(&self.default_provider).context("Invalid default_provider")?;
        for (provider, mappings) in self.providers.mappings() {
            for (alias, model) in mappings {
                if alias.trim().is_empty() || model.trim().is_empty() {
                    bail!("providers.{provider}.models requires nonblank aliases and model IDs");
                }
                if mappings.get(model).is_some_and(|other| other != model) {
                    bail!(
                        "providers.{provider}.models must point directly to model IDs, not other aliases"
                    );
                }
            }
        }
        if self.listen_port == 0 {
            bail!("Port must be between 1 and 65535");
        }
        if let Some(provider) = &self.auto_review.provider {
            validate_route_provider(provider).context("Invalid auto_review.provider")?;
        }
        self.classifier_route()
            .context("Invalid auto_review configuration")?;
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

    #[test]
    fn nested_endpoints_roundtrip_and_obsolete_keys_are_rejected_without_rewriting() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("config.toml");
        for text in [
            "codex_endpoint = 'https://example.org/responses'",
            "codex_account_endpoint = 'https://example.org/accounts'",
            "default_backend = 'codex'",
            "port = 18765",
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(Config::load(state.path()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        let text = "[providers.codex]\nendpoint = 'http://localhost:8123/responses'\naccount_endpoint = 'https://example.org/accounts'";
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
    fn removed_routing_tables_fail_without_rewriting_configuration() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("config.toml");
        for text in [
            "default_model = 'legacy'",
            "[aliases]\nopus = 'custom'",
            "[models.custom]\nprovider = 'codex'",
            "[profiles.custom.aliases]\nsonnet = 'custom'",
            "[models.custom]\nresponses_lite = true\nnative_web_search = false",
            "[models.custom]\nunknown_setting = true",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = Config::load(state.path()).unwrap_err();
            assert!(error.to_string().contains("[providers.<id>.models]"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            assert!(toml::from_str::<Config>(text).is_err());
        }
    }

    #[test]
    fn provider_models_resolve_without_implicit_legacy_defaults() {
        let config: Config = toml::from_str("[providers.codex.models]\nopus='custom'").unwrap();
        let routing = config.routing();
        assert!(
            routing
                .resolve_route("claude-sonnet-4-6[1m]", None)
                .is_err()
        );
        assert!(routing.resolve_route("legacy", None).is_err());
        assert!(!routing.catalog().contains("legacy"));
        assert_eq!(routing.resolve_route("opus", None).unwrap().model, "custom");
        assert_eq!(
            routing.resolve_route("gpt-5.4", None).unwrap().model,
            "gpt-5.4"
        );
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
