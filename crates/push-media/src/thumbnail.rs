//! The thumbnail: a lossless WebP when that fits, or else a JPEG, of at most
//! [`THUMBNAIL_MAX_SIDE`] px and [`THUMBNAIL_MAX_BYTES`] bytes.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageResult, Rgb, RgbImage, RgbaImage};

use crate::{MediaError, THUMBNAIL_MAX_BYTES, THUMBNAIL_MAX_SIDE};

/// JPEG qualities tried, in order, when the lossless thumbnail is too large.
const QUALITIES: [u8; 5] = [85, 75, 60, 45, LOWEST_QUALITY];
const LOWEST_QUALITY: u8 = 30;
/// Smaller sides tried, with the lowest quality, after that.
const SIDES: [u32; 5] = [120, 96, 64, 48, 32];

/// Encodes `image` (the first frame, oriented) as a thumbnail. Drawings and most
/// transparent pictures fit as a lossless WebP; a photo becomes a JPEG, which keeps its
/// colours. The last step, 32 px at the lowest quality, always fits.
pub(crate) fn thumbnail(image: &DynamicImage) -> Result<Vec<u8>, MediaError> {
    let base = fit(image, THUMBNAIL_MAX_SIDE).to_rgba8();
    let lossless = encode_webp(&base)?;
    if lossless.len() <= THUMBNAIL_MAX_BYTES {
        return Ok(lossless);
    }
    let opaque = DynamicImage::ImageRgb8(on_white(&base));
    let full_size = QUALITIES.map(|quality| (THUMBNAIL_MAX_SIDE, quality));
    let smaller = SIDES.map(|side| (side, LOWEST_QUALITY));
    for (side, quality) in full_size.into_iter().chain(smaller) {
        let encoded = encode_jpeg(&fit(&opaque, side), quality)?;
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

/// Puts `image` on a white background: a JPEG has no transparency.
fn on_white(image: &RgbaImage) -> RgbImage {
    RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [red, green, blue, alpha] = image.get_pixel(x, y).0;
        Rgb([red, green, blue].map(|value| over_white(value, alpha)))
    })
}

fn over_white(value: u8, alpha: u8) -> u8 {
    let (value, alpha) = (u32::from(value), u32::from(alpha));
    let mixed = (value * alpha + 255 * (255 - alpha) + 127) / 255;
    u8::try_from(mixed).unwrap_or(u8::MAX)
}

fn encode_webp(image: &RgbaImage) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    let image = DynamicImage::ImageRgba8(image.clone());
    written(image.write_with_encoder(WebPEncoder::new_lossless(&mut out)))?;
    Ok(out)
}

/// The encoder writes only what it is given, the pixels: no EXIF, no comment.
fn encode_jpeg(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    written(image.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality)))?;
    Ok(out)
}

fn written(result: ImageResult<()>) -> Result<(), MediaError> {
    result.map_err(|e| MediaError::Undecodable(e.to_string()))
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    /// Square noise, every pixel a different colour: what compresses worst.
    fn noise(side: u32) -> DynamicImage {
        let mut state = 0x9E37_79B9_u32;
        DynamicImage::ImageRgba8(RgbaImage::from_fn(side, side, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            Rgba(state.to_le_bytes())
        }))
    }

    #[test]
    fn the_last_step_always_fits() {
        let noise = DynamicImage::ImageRgb8(noise(SIDES[SIDES.len() - 1]).to_rgb8());
        let encoded = encode_jpeg(&noise, LOWEST_QUALITY).unwrap();
        assert!(encoded.len() <= THUMBNAIL_MAX_BYTES);
    }

    #[test]
    fn a_picture_too_large_at_every_quality_gets_a_smaller_side() {
        let noise = DynamicImage::ImageRgb8(noise(THUMBNAIL_MAX_SIDE).to_rgb8());
        let full_size = encode_jpeg(&noise, LOWEST_QUALITY).unwrap();
        assert!(full_size.len() > THUMBNAIL_MAX_BYTES);
        let encoded = thumbnail(&noise).unwrap();
        assert!(encoded.len() <= THUMBNAIL_MAX_BYTES);
        let side = image::load_from_memory(&encoded).unwrap().width();
        assert!(SIDES.contains(&side), "{side} px");
    }

    #[test]
    fn half_transparent_colours_mix_with_white() {
        assert_eq!(over_white(0, 0), 255);
        assert_eq!(over_white(200, 255), 200);
        assert_eq!(over_white(0, 128), 127);
    }
}
