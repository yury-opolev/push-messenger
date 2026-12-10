//! The thumbnail: a lossless WebP of at most [`THUMBNAIL_MAX_SIDE`] px and
//! [`THUMBNAIL_MAX_BYTES`] bytes.

use color_quant::NeuQuant;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};

use crate::{MediaError, THUMBNAIL_MAX_BYTES, THUMBNAIL_MAX_SIDE};

/// Palette sizes tried, in order, when the full-colour thumbnail is too large.
const COLORS: [usize; 4] = [256, 64, 16, 4];
/// Smaller sides tried, with the smallest palette, after that.
const SIDES: [u32; 5] = [120, 96, 64, 48, 32];
/// NeuQuant's sampling factor: 1 is the best quality, 30 the fastest.
const SAMPLE_FACTOR: i32 = 10;

/// Encodes `image` (the first frame, oriented) as a thumbnail, walking down the quality
/// ladder until it fits. The last step, 4 colours at 32 px, always fits.
pub(crate) fn thumbnail(image: &DynamicImage) -> Result<Vec<u8>, MediaError> {
    let base = fit(image, THUMBNAIL_MAX_SIDE).to_rgba8();
    let full = encode(&base)?;
    if full.len() <= THUMBNAIL_MAX_BYTES {
        return Ok(full);
    }
    for colors in COLORS {
        let encoded = encode(&quantize(&base, colors))?;
        if encoded.len() <= THUMBNAIL_MAX_BYTES {
            return Ok(encoded);
        }
    }
    let base = DynamicImage::ImageRgba8(base);
    let fewest = COLORS[COLORS.len() - 1];
    for side in SIDES {
        let encoded = encode(&quantize(&fit(&base, side).to_rgba8(), fewest))?;
        if encoded.len() <= THUMBNAIL_MAX_BYTES {
            return Ok(encoded);
        }
    }
    Err(MediaError::Undecodable("the thumbnail does not fit".into()))
}

/// Scales `image` down so that its longest side is at most `side`; never up.
fn fit(image: &DynamicImage, side: u32) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width.max(height) <= side {
        return image.clone();
    }
    let scale = |short: u32, long: u32| {
        let scaled = (u64::from(short) * u64::from(side) + u64::from(long) / 2) / u64::from(long);
        u32::try_from(scaled.max(1)).unwrap_or(side)
    };
    let (width, height) = if width >= height {
        (side, scale(height, width))
    } else {
        (scale(width, height), side)
    };
    image.resize_exact(width, height, FilterType::Triangle)
}

fn quantize(image: &RgbaImage, colors: usize) -> RgbaImage {
    let quantizer = NeuQuant::new(SAMPLE_FACTOR, colors, image.as_raw());
    let mut out = image.clone();
    for pixel in out.as_chunks_mut::<4>().0 {
        quantizer.map_pixel(pixel);
    }
    out
}

fn encode(image: &RgbaImage) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(image.clone())
        .write_with_encoder(WebPEncoder::new_lossless(&mut out))
        .map_err(|e| MediaError::Undecodable(e.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    /// The worst case for the last step: square noise, every pixel a different colour.
    #[test]
    fn the_last_step_always_fits() {
        let side = SIDES[SIDES.len() - 1];
        let mut state = 0x9E37_79B9_u32;
        let noise = RgbaImage::from_fn(side, side, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            Rgba(state.to_le_bytes())
        });
        let colors = COLORS[COLORS.len() - 1];
        assert!(encode(&quantize(&noise, colors)).unwrap().len() <= THUMBNAIL_MAX_BYTES);
        assert!(encode(&noise).unwrap().len() <= THUMBNAIL_MAX_BYTES);
    }
}
