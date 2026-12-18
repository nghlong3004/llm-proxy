//! Codex transport and inference defaults.
use crate::{adapters::outbound::http::validate_endpoint, domain::ReasoningEffort};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const DEFAULT_EFFORT: ReasoningEffort = ReasoningEffort::Medium;
pub const DEFAULT_REVIEW_MODEL: &str = "gpt-6-luna";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexConfig {
    pub endpoint: String,
    pub account_endpoint: String,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            endpoint: "https://chatgpt.com/backend-api/codex/responses".into(),
            account_endpoint: "https://chatgpt.com/backend-api".into(),
        }
    }
}

impl CodexConfig {
    pub fn validate(&self) -> Result<()> {
        validate_endpoint(&self.endpoint).context("Invalid providers.codex.endpoint")?;
        validate_endpoint(&self.account_endpoint)
            .context("Invalid providers.codex.account_endpoint")
    }
}

// Accept old flat keys without rewriting a user's file or silently changing destinations.
pub(crate) fn normalize_provider_keys(table: &mut toml::Table) -> Result<()> {
    for (old, key) in [
        ("codex_endpoint", "endpoint"),
        ("codex_account_endpoint", "account_endpoint"),
    ] {
        let Some(value) = table.remove(old) else {
            continue;
        };
        let providers = table
            .entry("providers")
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .context("Expected [providers] table")?;
        let codex = providers
            .entry("codex")
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .context("Expected [providers.codex] table")?;
        if codex.contains_key(key) {
            bail!("Set only providers.codex.{key}, not both providers.codex.{key} and {old}");
        }
        codex.insert(key.into(), value);
    }
    Ok(())
}
