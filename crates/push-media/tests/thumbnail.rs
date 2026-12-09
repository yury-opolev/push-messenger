mod common;

use image::{DynamicImage, ImageFormat};
use push_media::{Limits, THUMBNAIL_MAX_BYTES, THUMBNAIL_MAX_SIDE, process};

fn thumbnail(bytes: &[u8]) -> (Vec<u8>, DynamicImage) {
    let thumbnail = process(bytes, &Limits::default()).unwrap().thumbnail;
    assert_eq!(&thumbnail[..4], b"RIFF");
    assert_eq!(&thumbnail[8..12], b"WEBP");
    assert!(
        thumbnail.len() <= THUMBNAIL_MAX_BYTES,
        "{} bytes",
        thumbnail.len()
    );
    let decoded = image::load_from_memory_with_format(&thumbnail, ImageFormat::WebP).unwrap();
    (thumbnail, decoded)
}

#[test]
fn a_large_noisy_image_gets_a_small_thumbnail() {
    let (_, decoded) = thumbnail(&common::png(&common::noise(4000, 3000)));
    assert!(decoded.width() <= THUMBNAIL_MAX_SIDE);
    assert_eq!(decoded.width() * 3, decoded.height() * 4);
}

#[test]
fn a_small_image_is_never_upscaled() {
    let (_, decoded) = thumbnail(&common::png(&common::gradient(100, 50)));
    assert_eq!((decoded.width(), decoded.height()), (100, 50));
}

#[test]
fn a_tall_noisy_image_fits_too() {
    let (_, decoded) = thumbnail(&common::png(&common::noise(300, 2000)));
    assert_eq!(decoded.height().max(decoded.width()), decoded.height());
    assert!(decoded.height() <= THUMBNAIL_MAX_SIDE);
}

#[test]
fn the_thumbnail_is_oriented() {
    let input = common::jpeg_with_exif(&common::jpeg(&common::gradient(64, 32)), 6);
    let (_, decoded) = thumbnail(&input);
    assert_eq!((decoded.width(), decoded.height()), (32, 64));
}

#[test]
fn an_animation_thumbnail_is_its_first_frame() {
    let (_, decoded) = thumbnail(&common::gif_animation(3, 20, 10));
    assert_eq!((decoded.width(), decoded.height()), (20, 10));
    assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0, [0, 255, 0, 255]);
}
