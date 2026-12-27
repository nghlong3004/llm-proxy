use crate::adapters::outbound::http::validate_endpoint;
use crate::domain::ReasoningEffort;
use anyhow::{Context, ensure};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Read, path::PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(rename = "type")]
    implementation: Implementation,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_file: Option<PathBuf>,
    #[serde(default)]
    pub(super) options: Options,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Options {
    pub(super) image_history: ImageHistory,
    pub(super) single_system_message: bool,
    pub(super) max_completion_tokens: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream_usage: Option<bool>,
    pub(super) vllm_tokenize: bool,
    pub(super) reasoning_effort: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) effort_map: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) reasoning_content: bool,
    pub(super) parallel_tool_calls: bool,
    pub(super) structured_output: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ImageHistory {
    pub enabled: bool,
    pub keep_original: usize,
    pub medium_count: usize,
    pub medium_scale: f64,
    pub old_scale: f64,
}

impl Default for ImageHistory {
    fn default() -> Self {
        Self {
            enabled: false,
            keep_original: 3,
            medium_count: 7,
            medium_scale: 0.5,
            old_scale: 0.25,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_endpoint(&self.base_url)?;
        let history = &self.options.image_history;
        ensure!(
            0.0 < history.old_scale
                && history.old_scale <= history.medium_scale
                && history.medium_scale <= 1.0,
            "image_history requires 0 < old_scale <= medium_scale <= 1"
        );
        ensure!(
            !self.options.vllm_tokenize || self.base_url.trim_end_matches('/').ends_with("/v1"),
            "vllm_tokenize requires a base URL ending in /v1"
        );
        for (model, levels) in &self.options.effort_map {
            ensure!(
                self.options.reasoning_effort,
                "effort_map requires reasoning_effort = true"
            );
            ensure!(
                self.models.values().any(|id| id == model),
                "effort_map must use a configured upstream model ID"
            );
            ensure!(!levels.is_empty(), "effort_map requires at least one level");
            for (from, to) in levels {
                ensure!(
                    from.parse::<ReasoningEffort>().is_ok()
                        && to.parse::<ReasoningEffort>().is_ok(),
                    "effort_map levels must be none, low, medium, high, xhigh or max"
                );
            }
        }
        match (&self.api_key_env, &self.api_key_file) {
            (Some(name), None)
                if !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                Ok(())
            }
            (None, Some(path)) if path.is_absolute() => Ok(()),
            _ => anyhow::bail!("Set exactly one api_key_env or absolute api_key_file"),
        }
    }

    pub(super) fn authorization(&self) -> anyhow::Result<HeaderValue> {
        self.validate()?;
        let mut key = String::new();
        if let Some(name) = &self.api_key_env {
            key = std::env::var(name)
                .with_context(|| format!("Missing API key environment variable {name}"))?;
        } else if let Some(path) = &self.api_key_file {
            let file = std::fs::File::open(path).context("Cannot open api_key_file")?;
            ensure!(file.metadata()?.is_file(), "Expected regular api_key_file");
            file.take(8193)
                .read_to_string(&mut key)
                .context("Cannot read api_key_file")?;
        }
        ensure!(
            key.len() <= 8192
                && !key.trim().is_empty()
                && key.trim().bytes().all(|b| b.is_ascii_graphic()),
            "Invalid or empty API key"
        );
        let mut header = HeaderValue::from_str(&format!("Bearer {}", key.trim()))?;
        header.set_sensitive(true);
        Ok(header)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Implementation {
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
}
