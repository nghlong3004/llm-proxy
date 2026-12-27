//! Request-local tool image scaling. Runs inside the existing blocking translation job.
use super::config::ImageHistory;
use crate::domain::{Content, GenerationRequest, MAX_GENERATED_BYTES, error::ProxyError};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits,
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
};
use std::{borrow::Cow, io::Cursor};

pub(super) struct History<'a> {
    policy: &'a ImageHistory,
    total: usize,
    pub number: usize,
    pub resized: usize,
    attempts: usize,
    pixels_left: u64,
    bytes_left: usize,
}

impl<'a> History<'a> {
    pub fn new(request: &GenerationRequest, policy: &'a ImageHistory) -> Self {
        let mut total = 0;
        if policy.enabled {
            for block in request.messages.iter().flat_map(|m| &m.content) {
                if let Content::ToolResult { content, .. } = block {
                    total += content
                        .iter()
                        .filter(|p| matches!(p, Content::Image { .. }))
                        .count();
                }
            }
        }
        Self {
            policy,
            total,
            number: 0,
            resized: 0,
            attempts: 0,
            pixels_left: 96_000_000,
            bytes_left: MAX_GENERATED_BYTES,
        }
    }

    pub fn next<'b>(&mut self, mime: &str, data: &'b str) -> Result<Cow<'b, str>, ProxyError> {
        self.number += 1;
        let p = self.policy;
        let age = self.total.saturating_sub(self.number);
        if !p.enabled || age < p.keep_original || !matches!(mime, "image/png" | "image/jpeg") {
            return Ok(Cow::Borrowed(data));
        }
        let scale = if age - p.keep_original < p.medium_count {
            p.medium_scale
        } else {
            p.old_scale
        };
        if scale == 1.0 {
            return Ok(Cow::Borrowed(data));
        }
        self.attempts += 1;
        if self.attempts > 128 {
            return Err(ProxyError::validation(
                "Too many tool screenshots to resize",
            ));
        }
        let invalid =
            |_| ProxyError::validation("Cannot decode tool screenshot within image limits");
        let raw = STANDARD
            .decode(data)
            .map_err(|_| ProxyError::validation("Invalid base64 tool screenshot"))?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(32 * 1024 * 1024);
        let source = Cursor::new(raw);
        let (mut decoder, format): (Box<dyn ImageDecoder>, _) = if mime == "image/png" {
            let png = PngDecoder::with_limits(source, limits.clone()).map_err(invalid)?;
            if png.is_apng().map_err(invalid)? {
                return Ok(Cow::Borrowed(data));
            }
            (Box::new(png), ImageFormat::Png)
        } else {
            (
                Box::new(JpegDecoder::new(source).map_err(invalid)?),
                ImageFormat::Jpeg,
            )
        };
        decoder.set_limits(limits).map_err(invalid)?;
        let (w, h) = decoder.dimensions();
        let pixels = u64::from(w) * u64::from(h);
        if pixels > 8_388_608 || pixels > self.pixels_left {
            return Err(ProxyError::validation(
                "Tool screenshot resize budget exceeded",
            ));
        }
        self.pixels_left -= pixels;
        let scaled = |n| (f64::from(n) * scale).round().max(1.0) as u32;
        let (width, height) = (scaled(w), scaled(h));
        if (width, height) == (w, h) {
            return Ok(Cow::Borrowed(data));
        }
        let orientation = decoder.orientation().map_err(invalid)?;
        let original = DynamicImage::from_decoder(decoder).map_err(invalid)?;
        let mut thumbnail = original.thumbnail_exact(width, height);
        drop(original);
        thumbnail.apply_orientation(orientation);
        let mut output = Cursor::new(Vec::new());
        thumbnail
            .write_to(&mut output, format)
            .map_err(|_| ProxyError::protocol("Tool screenshot encoding failed"))?;
        let bytes = output.into_inner();
        self.bytes_left = self
            .bytes_left
            .checked_sub(bytes.len().div_ceil(3) * 4)
            .ok_or_else(|| ProxyError::invalid("Resized tool images exceed 16 MiB"))?;
        self.resized += 1;
        Ok(Cow::Owned(STANDARD.encode(bytes)))
    }
}
