//! The whole pipeline: sniff, probe, decode under limits, strip or re-orient, thumbnail.
//!
//! A still image with an EXIF orientation is re-encoded upright from an 8-bit copy: a 16-bit
//! or float image that needs rotating or flipping comes out as 8-bit RGB or RGBA, so that
//! orientation never holds more than [`crate::PEAK_BYTES_PER_PIXEL`] per pixel.

use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{PngDecoder, PngEncoder};
use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::metadata::Orientation;
use image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder, ImageError};
use sha2::{Digest, Sha256};

use crate::probe::check;
use crate::strip::{Gif, strip};
use crate::thumbnail::thumbnail;
use crate::{Limits, MediaError, MediaType, Processed, probe};

/// The JPEG quality of a re-oriented image.
const JPEG_QUALITY: u8 = 90;

/// Validates and processes an untrusted image: its type comes from its magic number, its
/// size is checked from the header before any pixel is decoded, every frame is decoded
/// under limits, its metadata is stripped (keeping pixels and frames byte-exact) or, for a
/// still image with an EXIF orientation, it is re-encoded upright.
pub fn process(bytes: &[u8], limits: &Limits) -> Result<Processed, MediaError> {
    let (media_type, width, height) = probe(bytes, limits)?;
    let decoded = decode(media_type, bytes, limits).map_err(|e| match e {
        Error::Media(e) => e,
        Error::Image(ImageError::Limits(_)) => MediaError::TooManyPixels { width, height },
        Error::Image(e) => MediaError::Undecodable(e.to_string()),
    })?;
    let (data, image) = match decoded {
        Decoded::Still(image, orientation) if orientation != Orientation::NoTransforms => {
            let mut image = narrow(image);
            image.apply_orientation(orientation);
            (encode(media_type, &image)?, image)
        }
        Decoded::Still(image, _) | Decoded::Animated(image) => (strip(media_type, bytes)?, image),
    };
    let (width, height) = (image.width(), image.height());
    let thumbnail = thumbnail(&image)?;
    let sha256 = Sha256::digest(&data).into();
    Ok(Processed {
        media_type,
        data,
        width,
        height,
        thumbnail,
        sha256,
    })
}

enum Decoded {
    /// A still image and its EXIF orientation.
    Still(DynamicImage, Orientation),
    /// The first frame of an animation, every frame decoded and counted.
    Animated(DynamicImage),
}

enum Error {
    Media(MediaError),
    Image(ImageError),
}

impl From<MediaError> for Error {
    fn from(e: MediaError) -> Self {
        Self::Media(e)
    }
}

impl From<ImageError> for Error {
    fn from(e: ImageError) -> Self {
        Self::Image(e)
    }
}

fn image_limits(limits: &Limits) -> image::Limits {
    let mut image_limits = image::Limits::default();
    image_limits.max_image_width = Some(limits.max_side);
    image_limits.max_image_height = Some(limits.max_side);
    image_limits.max_alloc = Some(max_alloc(limits));
    image_limits
}

/// Eight bytes per pixel: 16-bit RGBA, or the two RGBA canvases of an APNG.
fn max_alloc(limits: &Limits) -> u64 {
    limits.max_pixels.saturating_mul(8)
}

/// Converts an image of more than four bytes per pixel (16-bit or float) to 8 bits, keeping
/// its alpha, and drops the original before it is rotated: a rotation copies the pixels, so
/// rotating the wide original would hold two 8-byte buffers at once. The peak stays at the
/// decoded 8 bytes plus the 4-byte copy, then two 4-byte buffers: [`crate::PEAK_BYTES_PER_PIXEL`].
fn narrow(image: DynamicImage) -> DynamicImage {
    if u64::from(image.color().bytes_per_pixel()) <= 4 {
        return image;
    }
    let narrowed = if image.color().has_alpha() {
        DynamicImage::ImageRgba8(image.to_rgba8())
    } else {
        DynamicImage::ImageRgb8(image.to_rgb8())
    };
    drop(image);
    narrowed
}

fn decode(media_type: MediaType, bytes: &[u8], limits: &Limits) -> Result<Decoded, Error> {
    let cursor = Cursor::new(bytes);
    match media_type {
        MediaType::Jpeg => still(image::codecs::jpeg::JpegDecoder::new(cursor)?, limits),
        MediaType::Png => {
            let decoder = PngDecoder::with_limits(cursor, image_limits(limits))?;
            if decoder.is_apng()? {
                let (width, height) = decoder.dimensions();
                check(width, height, limits)?;
                frames(decoder.apng()?.into_frames(), limits)
            } else {
                still(decoder, limits)
            }
        }
        MediaType::Gif => {
            check_gif_frames(bytes, limits)?;
            let mut decoder = GifDecoder::new(cursor)?;
            prepare(&mut decoder, limits)?;
            frames(decoder.into_frames(), limits)
        }
        MediaType::WebP => {
            let mut decoder = WebPDecoder::new(cursor)?;
            if decoder.has_animation() {
                prepare(&mut decoder, limits)?;
                frames(decoder.into_frames(), limits)
            } else {
                still(decoder, limits)
            }
        }
    }
}

/// Every GIF frame is decoded at its own size, whatever the logical screen: before decoding,
/// refuses a frame that is not inside the screen, and counts the frames and their pixels
/// against the limits.
fn check_gif_frames(bytes: &[u8], limits: &Limits) -> Result<(), MediaError> {
    let gif = Gif::parse(bytes).ok_or_else(|| MediaError::Undecodable("malformed GIF".into()))?;
    let (screen_width, screen_height) = gif.screen();
    let mut count: u32 = 0;
    let mut pixels: u64 = 0;
    for frame in gif.frames() {
        let inside = |offset: u16, size: u16, screen: u16| {
            u32::from(offset)
                .checked_add(u32::from(size))
                .is_some_and(|end| end <= u32::from(screen))
        };
        if !inside(frame.left, frame.width, screen_width)
            || !inside(frame.top, frame.height, screen_height)
        {
            return Err(MediaError::Undecodable(
                "a GIF frame outside the logical screen".into(),
            ));
        }
        count = count.saturating_add(1);
        pixels = pixels.saturating_add(u64::from(frame.width) * u64::from(frame.height));
        if count > limits.max_frames || pixels > limits.max_total_frame_pixels {
            return Err(MediaError::TooManyFrames);
        }
    }
    Ok(())
}

/// Applies the limits, and re-checks the decoder's own idea of the dimensions.
fn prepare(decoder: &mut impl ImageDecoder, limits: &Limits) -> Result<(), Error> {
    decoder.set_limits(image_limits(limits))?;
    let (width, height) = decoder.dimensions();
    check(width, height, limits)?;
    if decoder.total_bytes() > max_alloc(limits) {
        return Err(MediaError::TooManyPixels { width, height }.into());
    }
    Ok(())
}

fn still(mut decoder: impl ImageDecoder, limits: &Limits) -> Result<Decoded, Error> {
    prepare(&mut decoder, limits)?;
    // An unreadable EXIF block is metadata we drop anyway, not a reason to refuse the image.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Ok(Decoded::Still(
        DynamicImage::from_decoder(decoder)?,
        orientation,
    ))
}

/// Decodes every frame, counting them and their pixels against the limits, and keeps the
/// first.
fn frames(frames: Frames<'_>, limits: &Limits) -> Result<Decoded, Error> {
    let mut count: u32 = 0;
    let mut pixels: u64 = 0;
    let mut first = None;
    for frame in frames {
        let frame = frame?;
        count += 1;
        let buffer = frame.buffer();
        pixels = pixels.saturating_add(u64::from(buffer.width()) * u64::from(buffer.height()));
        if count > limits.max_frames || pixels > limits.max_total_frame_pixels {
            return Err(MediaError::TooManyFrames.into());
        }
        if first.is_none() {
            first = Some(DynamicImage::ImageRgba8(frame.into_buffer()));
        }
    }
    first
        .map(Decoded::Animated)
        .ok_or_else(|| MediaError::Undecodable("an animation without frames".into()).into())
}

/// Re-encodes an oriented still image in its own format, without metadata.
fn encode(media_type: MediaType, image: &DynamicImage) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    let result = match media_type {
        MediaType::Jpeg => {
            let encoder = JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
            match image {
                DynamicImage::ImageLuma8(_) => image.write_with_encoder(encoder),
                _ => DynamicImage::ImageRgb8(image.to_rgb8()).write_with_encoder(encoder),
            }
        }
        MediaType::Png => image.write_with_encoder(PngEncoder::new(&mut out)),
        MediaType::WebP => {
            let encoder = WebPEncoder::new_lossless(&mut out);
            match image {
                DynamicImage::ImageLuma8(_)
                | DynamicImage::ImageLumaA8(_)
                | DynamicImage::ImageRgb8(_)
                | DynamicImage::ImageRgba8(_) => image.write_with_encoder(encoder),
                _ => DynamicImage::ImageRgba8(image.to_rgba8()).write_with_encoder(encoder),
            }
        }
        MediaType::Gif => {
            return Err(MediaError::Undecodable("a GIF has no orientation".into()));
        }
    };
    result.map_err(|e| MediaError::Undecodable(e.to_string()))?;
    Ok(out)
}
