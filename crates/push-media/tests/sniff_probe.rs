mod common;

use push_media::{Limits, MediaError, MediaType, probe, sniff};

#[test]
fn sniff_recognises_the_four_magic_numbers() {
    let image = common::gradient(8, 8);
    assert_eq!(sniff(&common::png(&image)), Some(MediaType::Png));
    assert_eq!(sniff(&common::jpeg(&image)), Some(MediaType::Jpeg));
    assert_eq!(sniff(&common::gif_animation(1, 8, 8)), Some(MediaType::Gif));
    let rgba = image::DynamicImage::ImageRgb8(image).to_rgba8();
    assert_eq!(sniff(&common::webp(&rgba)), Some(MediaType::WebP));
    assert_eq!(sniff(b"GIF87a\x01\0\x01\0"), Some(MediaType::Gif));
}

#[test]
fn sniff_refuses_markup_bmp_and_empty_input() {
    let refused: [&[u8]; 7] = [
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        b"<?xml version=\"1.0\"?><svg/>",
        b"<!doctype html><html><body>hi</body></html>",
        b"<html><script>alert(1)</script></html>",
        b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0",
        b"RIFF\x24\0\0\0WAVEfmt ",
        b"",
    ];
    for bytes in refused {
        assert_eq!(sniff(bytes), None, "{:?}", String::from_utf8_lossy(bytes));
    }
}

#[test]
fn media_type_round_trips_through_its_mime_string() {
    for media_type in [
        MediaType::Png,
        MediaType::Jpeg,
        MediaType::Gif,
        MediaType::WebP,
    ] {
        assert_eq!(media_type.as_str().parse::<MediaType>(), Ok(media_type));
    }
    assert_eq!(MediaType::WebP.as_str(), "image/webp");
    assert_eq!(
        "image/svg+xml".parse::<MediaType>(),
        Err(MediaError::UnsupportedType)
    );
}

/// A PNG with nothing but a signature and an IHDR: no pixel data at all.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&common::png_chunk(b"IHDR", &ihdr));
    out
}

#[test]
fn probe_refuses_too_many_pixels_from_the_header_alone() {
    let limits = Limits::default();
    assert_eq!(
        probe(&png_header(7000, 7000), &limits),
        Err(MediaError::TooManyPixels {
            width: 7000,
            height: 7000
        })
    );
    assert_eq!(
        probe(&png_header(20_000, 10), &limits),
        Err(MediaError::TooManyPixels {
            width: 20_000,
            height: 10
        })
    );
    assert_eq!(
        probe(&png_header(6000, 6000), &limits),
        Ok((MediaType::Png, 6000, 6000))
    );
}

#[test]
fn probe_reads_the_dimensions_of_every_type() {
    let limits = Limits::default();
    let image = common::gradient(30, 20);
    let rgba = image::DynamicImage::ImageRgb8(image.clone()).to_rgba8();
    assert_eq!(
        probe(&common::jpeg(&image), &limits),
        Ok((MediaType::Jpeg, 30, 20))
    );
    assert_eq!(
        probe(&common::png(&image), &limits),
        Ok((MediaType::Png, 30, 20))
    );
    assert_eq!(
        probe(&common::gif_animation(2, 30, 20), &limits),
        Ok((MediaType::Gif, 30, 20))
    );
    assert_eq!(
        probe(&common::webp(&rgba), &limits),
        Ok((MediaType::WebP, 30, 20))
    );
    assert_eq!(
        probe(&common::webp_animation(&[rgba.clone(), rgba]), &limits),
        Ok((MediaType::WebP, 30, 20))
    );
}

#[test]
fn probe_refuses_an_unknown_type_and_a_truncated_header() {
    let limits = Limits::default();
    assert_eq!(
        probe(b"<svg></svg>", &limits),
        Err(MediaError::UnsupportedType)
    );
    assert!(matches!(
        probe(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0", &limits),
        Err(MediaError::Undecodable(_))
    ));
}
