//! Codex transport and inference defaults.
use crate::{adapters::outbound::http::validate_endpoint, domain::ReasoningEffort};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_EFFORT: ReasoningEffort = ReasoningEffort::Medium;
pub const DEFAULT_REVIEW_MODEL: &str = "gpt-6-luna";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexConfig {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub implementation: Option<CodexType>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub search_models: BTreeMap<String, String>,
    pub endpoint: String,
    pub account_endpoint: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodexType {
    Codex,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            implementation: None,
            models: BTreeMap::new(),
            search_models: BTreeMap::new(),
            endpoint: "https://chatgpt.com/backend-api/codex/responses".into(),
            account_endpoint: "https://chatgpt.com/backend-api".into(),
        }
    }
}

impl CodexConfig {
    pub fn validate(&self) -> Result<()> {
        for (model, search) in &self.search_models {
            ensure!(
                !model.trim().is_empty() && !search.trim().is_empty(),
                "Codex search model IDs cannot be blank"
            );
        }
        validate_endpoint(&self.endpoint).context("Invalid providers.codex.endpoint")?;
        validate_endpoint(&self.account_endpoint)
            .context("Invalid providers.codex.account_endpoint")
    }
}
