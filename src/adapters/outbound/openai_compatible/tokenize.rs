//! Optional vLLM preflight. Use the same messages and template inputs as inference.
use super::{Client, request, status_error};
use crate::{
    adapters::outbound::http::{encode_bounded, read_bounded},
    domain::{GenerationRequest, MAX_GENERATED_BYTES, MAX_REQUEST_BYTES, error::ProxyError},
};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

#[derive(Deserialize)]
struct TokenCount {
    count: u64,
}

impl Client {
    pub(super) async fn tokenize(
        &self,
        request: Arc<GenerationRequest>,
        model: String,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Option<u64>, ProxyError> {
        if !self.options.vllm_tokenize {
            return Ok(None);
        }
        let prefix = self
            .endpoint
            .strip_suffix("/v1/chat/completions")
            .ok_or_else(|| ProxyError::protocol("Invalid tokenizer endpoint"))?;
        let options = self.options.clone();
        let job = permit.clone();
        let body = tokio::task::spawn_blocking(move || {
            let _permit = job;
            let mut value = request::translate(&request, &model, &options)?.body;
            let fields = value
                .as_object_mut()
                .ok_or_else(|| ProxyError::protocol("Invalid tokenizer request"))?;
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "model" | "messages" | "tools" | "reasoning_effort" | "response_format"
                )
            });
            encode_bounded(&value, MAX_REQUEST_BYTES)
                .ok_or_else(|| ProxyError::invalid("Tokenize request exceeds 32 MiB"))
        })
        .await
        .map_err(|_| ProxyError::protocol("Tokenizer preparation failed"))??;
        let response = self
            .http
            .post(format!("{prefix}/tokenize"))
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .timeout(Duration::from_secs(15))
            .body(body)
            .send()
            .await
            .map_err(|_| ProxyError::transport())?;
        match response.status().as_u16() {
            404 | 405 | 501 => return Ok(None),
            200 => {}
            status => return Err(status_error(status)),
        }
        let bytes = read_bounded(response, MAX_GENERATED_BYTES).await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            serde_json::from_slice::<TokenCount>(&bytes)
                .map(|result| Some(result.count))
                .map_err(|_| ProxyError::protocol("Invalid upstream token count"))
        })
        .await
        .map_err(|_| ProxyError::protocol("Tokenizer decoding failed"))?
    }
}
