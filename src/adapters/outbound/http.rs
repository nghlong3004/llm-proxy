//! Bounded body reads for native outbound HTTP adapters.
use crate::domain::error::ProxyError;
use futures_util::StreamExt;
use std::time::Duration;

pub async fn read_bounded(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ProxyError> {
    let mut out = vec![];
    let mut stream = response.bytes_stream();
    while let Some(bytes) = tokio::time::timeout(Duration::from_secs(300), stream.next())
        .await
        .map_err(|_| ProxyError::transport())?
    {
        let bytes = bytes.map_err(|_| ProxyError::transport())?;
        if out.len().saturating_add(bytes.len()) > limit {
            return Err(ProxyError::protocol("Upstream body exceeds size limit"));
        }
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// Bound serialization before allocating an oversized escaped representation.
pub(crate) fn encode_bounded(value: &impl serde::Serialize, limit: usize) -> Option<Vec<u8>> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.bytes.len().saturating_add(bytes.len()) > self.limit {
                return Err(std::io::Error::other("Upstream JSON exceeds size limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Bounded {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value).ok()?;
    Some(writer.bytes)
}
