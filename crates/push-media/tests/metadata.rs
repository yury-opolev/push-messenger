mod common;

use std::io::Cursor;

use common::contains;
use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, ImageFormat, RgbaImage};
use push_media::{Limits, MediaError, MediaType, process};
use sha2::{Digest, Sha256};

fn decode(bytes: &[u8], format: ImageFormat) -> image::DynamicImage {
    image::load_from_memory_with_format(bytes, format).expect("the output decodes")
}

#[test]
fn rotated_jpeg_is_re_encoded_upright_without_exif() {
    let input = common::jpeg_with_exif(&common::jpeg(&common::gradient(64, 32)), 6);
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!(out.media_type, MediaType::Jpeg);
    assert_eq!((out.width, out.height), (32, 64));
    assert!(!contains(&out.data, b"Exif\0\0"));
    assert!(!contains(&out.data, common::GPS_SECRET));
    let decoded = decode(&out.data, ImageFormat::Jpeg);
    assert_eq!((decoded.width(), decoded.height()), (32, 64));
}

#[test]
fn upright_jpeg_loses_its_exif_but_keeps_its_scan_data() {
    let plain = common::jpeg(&common::gradient(64, 32));
    let input = common::jpeg_with_exif(&plain, 1);
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!((out.width, out.height), (64, 32));
    assert!(!contains(&out.data, b"Exif\0\0"));
    assert!(!contains(&out.data, common::GPS_SECRET));
    assert_eq!(common::jpeg_scan(&out.data), common::jpeg_scan(&plain));
    decode(&out.data, ImageFormat::Jpeg);
}

#[test]
fn jpeg_comments_and_foreign_app_segments_are_dropped() {
    let plain = common::jpeg(&common::gradient(16, 16));
    let mut input = plain[..2].to_vec();
    input.extend_from_slice(&[0xFF, 0xFE, 0, 9]);
    input.extend_from_slice(b"COMMENT");
    input.extend_from_slice(&[0xFF, 0xED, 0, 12]);
    input.extend_from_slice(b"Photoshop!");
    input.extend_from_slice(&plain[2..]);
    let out = process(&input, &Limits::default()).unwrap();
    assert!(!contains(&out.data, b"COMMENT"));
    assert!(!contains(&out.data, b"Photoshop!"));
    assert!(contains(&out.data, b"JFIF\0"));
}

#[test]
fn png_text_and_exif_chunks_are_dropped_and_pixels_kept() {
    let plain = common::png(&common::gradient(40, 30));
    let input = common::png_insert_after_ihdr(
        &plain,
        &[
            common::png_chunk(b"tEXt", b"Comment\0where I live"),
            common::png_chunk(b"eXIf", &common::exif_tiff(1)),
            common::png_chunk(b"tIME", &[7, 234, 12, 9, 12, 0, 0]),
        ],
    );
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!(out.media_type, MediaType::Png);
    let kinds: Vec<[u8; 4]> = common::png_chunks(&out.data)
        .into_iter()
        .map(|c| c.0)
        .collect();
    for dropped in [b"tEXt", b"eXIf", b"tIME"] {
        assert!(!kinds.contains(dropped));
    }
    assert!(!contains(&out.data, common::GPS_SECRET));
    let kept = |png: &[u8]| -> Vec<Vec<u8>> {
        common::png_chunks(png)
            .into_iter()
            .filter(|c| &c.0 == b"IHDR" || &c.0 == b"IDAT" || &c.0 == b"IEND")
            .map(|c| c.1)
            .collect()
    };
    assert_eq!(kept(&out.data), kept(&plain));
}

#[test]
fn rotated_png_is_re_encoded_upright() {
    let plain = common::png(&common::gradient(40, 30));
    let input =
        common::png_insert_after_ihdr(&plain, &[common::png_chunk(b"eXIf", &common::exif_tiff(8))]);
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!((out.width, out.height), (30, 40));
    assert!(!contains(&out.data, b"eXIf"));
    let decoded = decode(&out.data, ImageFormat::Png);
    assert_eq!((decoded.width(), decoded.height()), (30, 40));
}

fn gif_frames(bytes: &[u8]) -> usize {
    GifDecoder::new(Cursor::new(bytes))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap()
        .len()
}

#[test]
fn animated_gif_keeps_its_frames_and_loses_its_comments() {
    let plain = common::gif_animation(3, 20, 10);
    assert_eq!(gif_frames(&plain), 3);
    // A comment and an XMP application extension, before the trailer.
    let mut input = plain[..plain.len() - 1].to_vec();
    input.extend_from_slice(&[0x21, 0xFE, 14]);
    input.extend_from_slice(b"SECRET-COMMENT");
    input.extend_from_slice(&[0, 0x21, 0xFF, 11]);
    input.extend_from_slice(b"XMP DataXMP");
    input.extend_from_slice(&[10]);
    input.extend_from_slice(b"SECRET-XMP");
    input.extend_from_slice(&[0, 0x3B]);
    assert_eq!(gif_frames(&input), 3);

    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!(out.media_type, MediaType::Gif);
    assert_eq!((out.width, out.height), (20, 10));
    assert_eq!(gif_frames(&out.data), 3);
    assert!(!contains(&out.data, b"SECRET-COMMENT"));
    assert!(!contains(&out.data, b"SECRET-XMP"));
    assert!(contains(&out.data, b"NETSCAPE2.0"));
    assert_eq!(out.data.last(), Some(&0x3B));
}

#[test]
fn animation_over_the_frame_limits_is_refused() {
    let gif = common::gif_animation(3, 20, 10);
    let few_frames = Limits {
        max_frames: 2,
        ..Limits::default()
    };
    assert_eq!(process(&gif, &few_frames), Err(MediaError::TooManyFrames));
    let few_pixels = Limits {
        max_total_frame_pixels: 500,
        ..Limits::default()
    };
    assert_eq!(process(&gif, &few_pixels), Err(MediaError::TooManyFrames));
}

fn frame(shade: u8) -> RgbaImage {
    RgbaImage::from_fn(12, 8, |x, y| {
        image::Rgba([shade, (x * 20) as u8, (y * 30) as u8, 255])
    })
}

#[test]
fn animated_webp_keeps_its_frames() {
    let input = common::webp_animation(&[frame(10), frame(200)]);
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!(out.media_type, MediaType::WebP);
    assert_eq!((out.width, out.height), (12, 8));
    assert_eq!(out.data, input);
    let frames = image::codecs::webp::WebPDecoder::new(Cursor::new(&out.data))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap();
    assert_eq!(frames.len(), 2);
}

#[test]
fn webp_exif_and_xmp_chunks_are_removed_and_flags_cleared() {
    let still = frame(90);
    let input = common::riff(&[
        common::vp8x(
            common::VP8X_ALPHA | common::VP8X_EXIF | common::VP8X_XMP,
            12,
            8,
        ),
        common::vp8l_chunk(&still),
        common::riff_chunk(b"EXIF", &common::exif_tiff(1)),
        common::riff_chunk(b"XMP ", b"<x:xmpmeta>SECRET-XMP</x:xmpmeta>"),
    ]);
    decode(&input, ImageFormat::WebP);

    let out = process(&input, &Limits::default()).unwrap();
    assert!(!contains(&out.data, b"EXIF"));
    assert!(!contains(&out.data, b"XMP "));
    assert!(!contains(&out.data, common::GPS_SECRET));
    assert!(!contains(&out.data, b"SECRET-XMP"));
    assert_eq!(&out.data[12..16], b"VP8X");
    assert_eq!(out.data[20] & (common::VP8X_EXIF | common::VP8X_XMP), 0);
    assert_eq!(out.data[20] & common::VP8X_ALPHA, common::VP8X_ALPHA);
    let riff_size = u32::from_le_bytes(out.data[4..8].try_into().unwrap()) as usize;
    assert_eq!(riff_size, out.data.len() - 8);
    assert!(contains(&out.data, &common::vp8l_chunk(&still)));
    assert_eq!(decode(&out.data, ImageFormat::WebP).to_rgba8(), still);
}

#[test]
fn sha256_is_over_the_stored_bytes() {
    let input = common::jpeg_with_exif(&common::jpeg(&common::gradient(16, 16)), 1);
    let out = process(&input, &Limits::default()).unwrap();
    assert_eq!(out.sha256, <[u8; 32]>::from(Sha256::digest(&out.data)));
    assert_ne!(out.data, input);
}

#[test]
fn markup_is_refused_whatever_it_claims_to_be() {
    let limits = Limits::default();
    for bytes in [
        &b"<!doctype html><script>alert(1)</script>"[..],
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0",
    ] {
        assert_eq!(process(bytes, &limits), Err(MediaError::UnsupportedType));
    }
}
