//! Untrusted input never panics: truncated, mutated and random bytes all end in a value.

mod common;

use proptest::prelude::*;
use push_media::{Limits, THUMBNAIL_MAX_BYTES, probe, process, sniff};

/// Small limits, so a mutated header cannot make a case slow.
fn limits() -> Limits {
    Limits {
        max_pixels: 100_000,
        max_side: 1000,
        max_frames: 20,
        max_total_frame_pixels: 1_000_000,
    }
}

fn samples() -> Vec<Vec<u8>> {
    let image = common::gradient(24, 16);
    let rgba = image::DynamicImage::ImageRgb8(image.clone()).to_rgba8();
    vec![
        common::jpeg_with_exif(&common::jpeg(&image), 6),
        common::png_insert_after_ihdr(&common::png(&image), &[common::png_chunk(b"tEXt", b"a\0b")]),
        common::gif_animation(2, 24, 16),
        common::webp(&rgba),
        common::webp_animation(&[rgba.clone(), rgba.clone()]),
        zero_riff_size(common::webp(&rgba)),
    ]
}

/// A simple WebP decodes whatever its RIFF size says.
fn zero_riff_size(mut webp: Vec<u8>) -> Vec<u8> {
    webp[4..8].fill(0);
    webp
}

fn run(bytes: &[u8]) {
    let limits = limits();
    let _ = sniff(bytes);
    let _ = probe(bytes, &limits);
    if let Ok(processed) = process(bytes, &limits) {
        assert_eq!(sniff(&processed.data), Some(processed.media_type));
        assert!(probe(&processed.data, &limits).is_ok());
        assert!(processed.thumbnail.len() <= THUMBNAIL_MAX_BYTES);
    }
}

#[test]
fn every_truncation_of_a_valid_image_is_handled() {
    for sample in samples() {
        for len in 0..sample.len() {
            run(&sample[..len]);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn random_bytes_are_handled(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        run(&bytes);
    }

    #[test]
    fn random_bytes_behind_a_magic_number_are_handled(
        magic in 0usize..4,
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let mut input = [
            &b"\x89PNG\r\n\x1a\n"[..],
            &[0xFF, 0xD8, 0xFF],
            b"GIF89a",
            b"RIFF\0\0\0\0WEBP",
        ][magic]
            .to_vec();
        input.extend_from_slice(&bytes);
        run(&input);
    }

    #[test]
    fn mutated_images_are_handled(
        sample in 0usize..6,
        edits in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
    ) {
        let mut input = samples().swap_remove(sample);
        for (at, byte) in edits {
            let at = at.index(input.len());
            input[at] = byte;
        }
        run(&input);
    }
}
