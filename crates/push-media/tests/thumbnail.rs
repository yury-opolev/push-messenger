mod common;

use std::collections::HashSet;

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use push_media::{Limits, MediaType, THUMBNAIL_MAX_BYTES, THUMBNAIL_MAX_SIDE, process, sniff};

/// The thumbnail of `bytes`: its type, by its first bytes, its bytes and its pixels.
fn thumbnail(bytes: &[u8]) -> (MediaType, Vec<u8>, DynamicImage) {
    let thumbnail = process(bytes, &Limits::default()).unwrap().thumbnail;
    assert!(
        thumbnail.len() <= THUMBNAIL_MAX_BYTES,
        "{} bytes",
        thumbnail.len()
    );
    let media_type = sniff(&thumbnail).unwrap();
    let format = match media_type {
        MediaType::WebP => ImageFormat::WebP,
        MediaType::Jpeg => ImageFormat::Jpeg,
        other => panic!("a thumbnail of type {other}"),
    };
    let decoded = image::load_from_memory_with_format(&thumbnail, format).unwrap();
    (media_type, thumbnail, decoded)
}

/// Like a photo of leaves: soft light over the whole picture, and small spots of many shades.
fn leaves(width: u32, height: u32) -> RgbImage {
    let spots = common::noise(width.div_ceil(12), height.div_ceil(12));
    RgbImage::from_fn(width, height, |x, y| {
        let light = [
            x * 120 / width,
            60 + y * 120 / height,
            (x + y) * 90 / (width + height),
        ];
        let spot = spots.get_pixel(x / 12, y / 12).0;
        Rgb([0, 1, 2].map(|i| (light[i] + u32::from(spot[i]) / 4) as u8))
    })
}

/// The mean difference per channel between two pictures of the same size.
fn difference(left: &RgbImage, right: &RgbImage) -> f64 {
    assert_eq!(left.dimensions(), right.dimensions());
    let pairs = left.as_raw().iter().zip(right.as_raw());
    let sum: u32 = pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
    f64::from(sum) / left.as_raw().len() as f64
}

/// The markers of the JPEG's segments before the pixels.
fn segments(jpeg: &[u8]) -> Vec<u8> {
    let mut markers = Vec::new();
    let mut at = 2;
    while jpeg[at + 1] != 0xDA {
        assert_eq!(jpeg[at], 0xFF);
        markers.push(jpeg[at + 1]);
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
    markers
}

#[test]
fn a_photo_with_much_detail_keeps_its_colours_at_the_full_size() {
    let photo = leaves(1200, 1600);
    let (media_type, _, decoded) = thumbnail(&common::jpeg(&photo));
    assert_eq!(media_type, MediaType::Jpeg);
    assert_eq!((decoded.width(), decoded.height()), (120, 160));
    let decoded = decoded.to_rgb8();
    let colours: HashSet<Rgb<u8>> = decoded.pixels().copied().collect();
    assert!(colours.len() > 1000, "{} colours", colours.len());
    let scaled = DynamicImage::ImageRgb8(photo).resize_exact(120, 160, FilterType::Triangle);
    let difference = difference(&decoded, &scaled.to_rgb8());
    assert!(difference < 10.0, "{difference} per channel");
}

#[test]
fn a_drawing_stays_lossless() {
    let drawing = RgbImage::from_fn(160, 120, |x, y| match (x / 20 + y / 20) % 3 {
        0 => Rgb([250, 250, 250]),
        1 => Rgb([20, 60, 200]),
        _ => Rgb([0, 0, 0]),
    });
    let (media_type, _, decoded) = thumbnail(&common::png(&drawing));
    assert_eq!(media_type, MediaType::WebP);
    assert_eq!(decoded.to_rgb8(), drawing);
}

#[test]
fn a_transparent_picture_that_fits_stays_transparent() {
    let logo = RgbaImage::from_fn(100, 100, |x, _| match x < 50 {
        true => Rgba([0, 0, 0, 0]),
        false => Rgba([200, 30, 30, 128]),
    });
    let (media_type, _, decoded) = thumbnail(&common::webp(&logo));
    assert_eq!(media_type, MediaType::WebP);
    assert_eq!(decoded.to_rgba8(), logo);
}

#[test]
fn a_transparent_picture_that_does_not_fit_is_put_on_white() {
    let detail = common::noise(160, 160);
    let picture = RgbaImage::from_fn(160, 160, |x, y| {
        let [r, g, b] = detail.get_pixel(x, y).0;
        match x < 80 {
            true => Rgba([0, 0, 0, 0]),
            false => Rgba([r, g, b, 255]),
        }
    });
    let (media_type, _, decoded) = thumbnail(&common::webp(&picture));
    assert_eq!(media_type, MediaType::Jpeg);
    let decoded = decoded.to_rgb8();
    let clear = decoded.get_pixel(decoded.width() / 4, decoded.height() / 2);
    assert!(clear.0.iter().all(|value| *value > 245), "{clear:?}");
}

#[test]
fn an_upright_jpeg_thumbnail_holds_no_metadata() {
    let photo = leaves(1600, 1200);
    let input = common::jpeg_with_exif(&common::jpeg(&photo), 6);
    assert!(common::contains(&input, common::GPS_SECRET));
    let (media_type, bytes, decoded) = thumbnail(&input);
    assert_eq!(media_type, MediaType::Jpeg);
    let upright = DynamicImage::ImageRgb8(photo).rotate90();
    let scaled = upright.resize_exact(120, 160, FilterType::Triangle);
    let difference = difference(&decoded.to_rgb8(), &scaled.to_rgb8());
    assert!(difference < 10.0, "{difference} per channel");
    assert!(!common::contains(&bytes, common::GPS_SECRET));
    // JFIF's header, and the tables and sizes that the pixels need: no EXIF, no comment.
    let known = [0xE0, 0xC0, 0xC4, 0xDB];
    let segments = segments(&bytes);
    assert!(
        segments.iter().all(|marker| known.contains(marker)),
        "{segments:x?}"
    );
}

#[test]
fn a_large_noisy_image_gets_a_small_thumbnail() {
    let (_, _, decoded) = thumbnail(&common::png(&common::noise(4000, 3000)));
    assert!(decoded.width() <= THUMBNAIL_MAX_SIDE);
    assert_eq!(decoded.width() * 3, decoded.height() * 4);
}

#[test]
fn a_small_image_is_never_upscaled() {
    let (_, _, decoded) = thumbnail(&common::png(&common::gradient(100, 50)));
    assert_eq!((decoded.width(), decoded.height()), (100, 50));
}

#[test]
fn a_tall_noisy_image_fits_too() {
    let (_, _, decoded) = thumbnail(&common::png(&common::noise(300, 2000)));
    assert_eq!(decoded.height().max(decoded.width()), decoded.height());
    assert!(decoded.height() <= THUMBNAIL_MAX_SIDE);
}

#[test]
fn the_thumbnail_is_oriented() {
    let input = common::jpeg_with_exif(&common::jpeg(&common::gradient(64, 32)), 6);
    let (_, _, decoded) = thumbnail(&input);
    assert_eq!((decoded.width(), decoded.height()), (32, 64));
}

#[test]
fn an_animation_thumbnail_is_its_first_frame() {
    let (_, _, decoded) = thumbnail(&common::gif_animation(3, 20, 10));
    assert_eq!((decoded.width(), decoded.height()), (20, 10));
    assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0, [0, 255, 0, 255]);
}
