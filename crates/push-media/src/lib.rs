//! Image attachment processing, with no I/O: the input is untrusted.
//!
//! [`sniff`] recognises the type from magic numbers alone, [`probe`] reads the dimensions from
//! the header and refuses oversized images before any pixel is decoded, and [`process`]
//! decodes the whole image under limits, strips its metadata, applies its EXIF orientation
//! and makes a small thumbnail, a WebP or a JPEG.

use std::fmt;
use std::str::FromStr;

mod probe;
mod process;
mod sniff;
mod strip;
mod thumbnail;

pub mod files;

pub use probe::probe;
pub use process::process;
pub use sniff::sniff;

/// The longest side of a thumbnail, in pixels.
pub const THUMBNAIL_MAX_SIDE: u32 = 160;
/// The largest encoded thumbnail, in bytes.
pub const THUMBNAIL_MAX_BYTES: usize = 8 * 1024;

/// The accepted image types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaType {
    Png,
    Jpeg,
    Gif,
    WebP,
}

impl MediaType {
    /// The MIME type.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::WebP => "image/webp",
        }
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MediaType {
    type Err = MediaError;

    /// Parses a MIME type as [`MediaType::as_str`] writes it (ASCII case aside).
    fn from_str(s: &str) -> Result<Self, MediaError> {
        [Self::Png, Self::Jpeg, Self::Gif, Self::WebP]
            .into_iter()
            .find(|media_type| media_type.as_str().eq_ignore_ascii_case(s))
            .ok_or(MediaError::UnsupportedType)
    }
}

/// The most bytes per pixel of [`Limits::max_pixels`] that processing one image holds at
/// once: the decoder may allocate eight (16-bit RGBA, or an APNG's two RGBA canvases), and
/// re-orienting adds a four-byte 8-bit copy. A process's image memory is about
/// concurrent decodes × this × `max_pixels`.
pub const PEAK_BYTES_PER_PIXEL: u64 = 12;

/// The resource limits on one image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most pixels (width × height) of the image or animation canvas; one image's peak
    /// memory is this × [`PEAK_BYTES_PER_PIXEL`] bytes.
    pub max_pixels: u64,
    /// The longest side, in pixels.
    pub max_side: u32,
    /// The most animation frames.
    pub max_frames: u32,
    /// The most pixels over all decoded animation frames.
    pub max_total_frame_pixels: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 40_000_000,
            max_side: 16_384,
            max_frames: 1000,
            max_total_frame_pixels: 400_000_000,
        }
    }
}

/// Why an image is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    #[error("unsupported image type")]
    UnsupportedType,
    #[error("image too large: {width}x{height}")]
    TooManyPixels { width: u32, height: u32 },
    /// Too many animation frames, or too many pixels over all of them.
    #[error("animation too long")]
    TooManyFrames,
    #[error("undecodable image: {0}")]
    Undecodable(String),
}

/// A processed image, ready to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Processed {
    pub media_type: MediaType,
    /// The stored bytes: the input without its metadata, or re-encoded when it had to be
    /// rotated.
    pub data: Vec<u8>,
    /// The stored (oriented) width.
    pub width: u32,
    /// The stored (oriented) height.
    pub height: u32,
    /// A lossless WebP or, when that is too large, a JPEG: the first bytes tell. At most
    /// [`THUMBNAIL_MAX_SIDE`] px and [`THUMBNAIL_MAX_BYTES`] bytes, without metadata.
    pub thumbnail: Vec<u8>,
    /// SHA-256 of `data`.
    pub sha256: [u8; 32],
}
