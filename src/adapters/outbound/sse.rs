//! Bounded SSE JSON framing shared by native outbound providers.
use crate::domain::error::ProxyError;
use serde_json::Value;
const MAX_FRAME: usize = 8 * 1024 * 1024;

pub(crate) enum Frame {
    Json(Value),
    Done,
}

#[derive(Default)]
pub struct Decoder {
    frame: Vec<u8>,
    line_start: usize,
    skip_lf: bool,
}
impl Decoder {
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
