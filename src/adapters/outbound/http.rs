//! Bounded outbound HTTP bodies and SSE JSON framing.
use crate::domain::error::ProxyError;
use anyhow::{Context, bail};
use futures_util::StreamExt;
use serde_json::Value;
use std::time::Duration;

pub(crate) fn validate_endpoint(endpoint: &str) -> anyhow::Result<()> {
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

pub(crate) async fn read_bounded(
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

const MAX_FRAME: usize = 8 * 1024 * 1024;

pub(crate) enum Frame {
    Json(Value),
    Done,
}

#[derive(Default)]
pub struct SseDecoder {
    frame: Vec<u8>,
    line_start: usize,
    skip_lf: bool,
}
impl SseDecoder {
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<Vec<Value>, ProxyError> {
        let mut out = vec![];
        while let Some(frame) = self.next_frame(&mut bytes)? {
            if let Frame::Json(value) = frame {
                out.push(value);
            }
        }
        Ok(out)
    }

    pub(crate) fn next_frame(&mut self, bytes: &mut &[u8]) -> Result<Option<Frame>, ProxyError> {
        while let Some((&byte, rest)) = bytes.split_first() {
            *bytes = rest;
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            let frame = match byte {
                b'\r' => {
                    self.skip_lf = true;
                    self.line_end()?
                }
                b'\n' => self.line_end()?,
                _ => {
                    if self.frame.len() >= MAX_FRAME {
                        return Err(ProxyError::protocol("Upstream SSE frame exceeds 8 MiB"));
                    }
                    self.frame.push(byte);
                    None
                }
            };
            if frame.is_some() {
                return Ok(frame);
            }
        }
        Ok(None)
    }
    fn line_end(&mut self) -> Result<Option<Frame>, ProxyError> {
        if self.frame.len() != self.line_start {
            if self.frame.len() >= MAX_FRAME {
                return Err(ProxyError::protocol("Upstream SSE frame exceeds 8 MiB"));
            }
            self.frame.push(b'\n');
            self.line_start = self.frame.len();
            return Ok(None);
        }
        let frame = std::str::from_utf8(&self.frame)
            .map_err(|_| ProxyError::protocol("Invalid UTF-8 in upstream SSE"))?;
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        self.frame.clear();
        self.line_start = 0;
        match data.as_str() {
            "" => Ok(None),
            "[DONE]" => Ok(Some(Frame::Done)),
            _ => serde_json::from_str(&data)
                .map(|value| Some(Frame::Json(value)))
                .map_err(|_| ProxyError::protocol("Invalid JSON in upstream SSE")),
        }
    }
    pub fn finish(&self) -> Result<(), ProxyError> {
        if self.frame.is_empty() {
            Ok(())
        } else {
            Err(ProxyError::protocol(
                "Upstream stream ended with an incomplete SSE frame",
            ))
        }
    }
}
