//! Codex provider: native wire protocol, independent transport and error classification.
pub mod account_usage;
pub mod client;
pub mod messages;
pub mod quota;
pub mod reasoning;
mod responses;
pub mod sse;

/// Tokenizer implementation injected by the composition root.
pub struct CodexTokenEstimator;
impl crate::ports::token_estimator::TokenEstimator for CodexTokenEstimator {
    fn estimate(&self, input: &crate::domain::GenerationRequest) -> u64 {
        messages::request::estimate_tokens(input)
    }
}
