//! Fixtures built in code: images from image's encoders, with metadata spliced in by hand.

#![allow(dead_code)]

use image::codecs::gif::{GifEncoder, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{Delay, Frame, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};

/// A distinctive string in the GPS IFD, to look for in the output.
pub const GPS_SECRET: &[u8] = b"SECRETDATUM";

pub fn gradient(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x * 255 / width) as u8, (y * 255 / height) as u8, 128])
    })
}

/// Deterministic noise (xorshift), which compresses badly.
pub fn noise(width: u32, height: u32) -> RgbImage {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    RgbImage::from_fn(width, height, |_, _| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let [a, b, c, ..] = state.to_le_bytes();
        Rgb([a, b, c])
    })
}

pub fn jpeg(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 85)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

pub fn png(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

pub fn webp(image: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    out
}

pub fn gif_animation(frames: u32, width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..frames {
            let shade = (i * 80) as u8;
            let buffer = RgbaImage::from_pixel(width, height, Rgba([shade, 255 - shade, 0, 255]));
            encoder
                .encode_frame(Frame::from_parts(
                    buffer,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
    }
    out
}

/// A big-endian TIFF structure (the EXIF payload) with an orientation and a GPS IFD.
pub fn exif_tiff(orientation: u16) -> Vec<u8> {
    let mut t = b"MM\0\x2a".to_vec();
    t.extend_from_slice(&8u32.to_be_bytes());
    // IFD0 at 8: two entries.
    let gps_offset: u32 = 8 + 2 + 2 * 12 + 4;
    t.extend_from_slice(&2u16.to_be_bytes());
    entry(&mut t, 0x0112, 3, 1, &orientation.to_be_bytes());
    entry(&mut t, 0x8825, 4, 1, &gps_offset.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    // GPS IFD: latitude ref and a map datum stored out of line.
    let datum_offset: u32 = gps_offset + 2 + 2 * 12 + 4;
    t.extend_from_slice(&2u16.to_be_bytes());
    entry(&mut t, 0x0001, 2, 2, b"N\0");
    entry(&mut t, 0x0012, 2, 12, &datum_offset.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    t.extend_from_slice(GPS_SECRET);
    t.push(0);
    t
}

fn entry(t: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: &[u8]) {
    t.extend_from_slice(&tag.to_be_bytes());
    t.extend_from_slice(&kind.to_be_bytes());
    t.extend_from_slice(&count.to_be_bytes());
    let mut v = [0u8; 4];
    v[..value.len()].copy_from_slice(value);
    t.extend_from_slice(&v);
}

/// Inserts an APP1 Exif segment right after SOI.
pub fn jpeg_with_exif(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    let tiff = exif_tiff(orientation);
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Everything from the first SOS marker on: the scan header and the entropy-coded data.
pub fn jpeg_scan(jpeg: &[u8]) -> &[u8] {
    let at = jpeg
        .windows(2)
        .position(|w| w == [0xFF, 0xDA])
        .expect("an SOS marker");
    &jpeg[at..]
}

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
    out
}

/// The PNG's chunks as (type, whole chunk bytes).
pub fn png_chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut chunks = Vec::new();
    let mut at = 8;
    while at < png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[at + 4..at + 8].try_into().unwrap();
        chunks.push((kind, png[at..at + 12 + len].to_vec()));
        at += 12 + len;
    }
    chunks
}

/// Inserts chunks right after IHDR (which always ends 8 + 25 bytes in).
pub fn png_insert_after_ihdr(png: &[u8], chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = png[..33].to_vec();
    for chunk in chunks {
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&png[33..]);
    out
}

pub fn riff_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = fourcc.to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

pub fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = chunks.concat();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    out
}

/// The VP8L chunk (header included) of a simple lossless WebP from image's encoder.
pub fn vp8l_chunk(image: &RgbaImage) -> Vec<u8> {
    let file = webp(image);
    assert_eq!(
        &file[12..16],
        b"VP8L",
        "the encoder writes a simple VP8L file"
    );
    file[12..].to_vec()
}

fn u24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.to_le_bytes();
    [a, b, c]
}

pub fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![flags, 0, 0, 0];
    data.extend_from_slice(&u24(width - 1));
    data.extend_from_slice(&u24(height - 1));
    riff_chunk(b"VP8X", &data)
}

pub const VP8X_ANIMATION: u8 = 0x02;
pub const VP8X_XMP: u8 = 0x04;
pub const VP8X_EXIF: u8 = 0x08;
pub const VP8X_ALPHA: u8 = 0x10;

/// A hand-assembled animated WebP: VP8X, ANIM and one ANMF per frame, each frame a lossless
/// VP8L bitstream from image's encoder.
pub fn webp_animation(frames: &[RgbaImage]) -> Vec<u8> {
    let (width, height) = frames[0].dimensions();
    let mut chunks = vec![
        vp8x(VP8X_ANIMATION | VP8X_ALPHA, width, height),
        riff_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]),
    ];
    for frame in frames {
        let mut data = Vec::new();
        data.extend_from_slice(&u24(0));
        data.extend_from_slice(&u24(0));
        data.extend_from_slice(&u24(frame.width() - 1));
        data.extend_from_slice(&u24(frame.height() - 1));
        data.extend_from_slice(&u24(100));
        data.push(0);
        data.extend_from_slice(&vp8l_chunk(frame));
        chunks.push(riff_chunk(b"ANMF", &data));
    }
    riff(&chunks)
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The offsets of the GIF's image descriptors (0x2C), walking the block structure.
pub fn gif_image_offsets(gif: &[u8]) -> Vec<usize> {
    let table = |packed: u8| {
        if packed & 0x80 != 0 {
            3 << ((packed & 0x07) + 1)
        } else {
            0
        }
    };
    let sub_blocks = |mut at: usize| loop {
        let len = gif[at] as usize;
        at += 1 + len;
        if len == 0 {
            return at;
        }
    };
    let mut offsets = Vec::new();
    let mut at = 13 + table(gif[10]);
    loop {
        match gif[at] {
            0x3B => return offsets,
            0x2C => {
                offsets.push(at);
                at = sub_blocks(at + 10 + table(gif[at + 9]) + 1);
            }
            0x21 => at = sub_blocks(at + 2),
            other => panic!("unexpected GIF block {other:#x}"),
        }
    }
}
