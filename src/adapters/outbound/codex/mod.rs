//! Codex provider: native wire protocol, independent transport and error classification.
pub mod account_usage;
pub mod auth;
pub mod client;
pub mod config;
pub mod messages;
pub mod models;
pub mod quota;
pub mod reasoning;
mod responses;

/// Tokenizer implementation injected by the composition root.
pub struct CodexTokenEstimator;
impl crate::ports::token_estimator::TokenEstimator for CodexTokenEstimator {
    fn estimate(&self, input: &crate::domain::GenerationRequest) -> u64 {
        messages::request::estimate_tokens(input)
    }
}
