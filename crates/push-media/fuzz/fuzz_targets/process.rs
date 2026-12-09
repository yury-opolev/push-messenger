//! The whole pipeline on arbitrary bytes, under small limits so that each run is fast: it
//! never panics, and what it accepts is within the limits, decodes again with the same
//! type, and has a thumbnail within bounds.

#![no_main]

use libfuzzer_sys::fuzz_target;
use push_media::{Limits, THUMBNAIL_MAX_BYTES, probe, process, sniff};

fuzz_target!(|data: &[u8]| {
    let limits = Limits {
        max_pixels: 1 << 16,
        max_side: 1024,
        max_frames: 16,
        max_total_frame_pixels: 1 << 18,
    };
    if let Ok(processed) = process(data, &limits) {
        assert_eq!(sniff(data), Some(processed.media_type));
        assert_eq!(sniff(&processed.data), Some(processed.media_type));
        assert!(probe(&processed.data, &limits).is_ok());
        assert!(processed.thumbnail.len() <= THUMBNAIL_MAX_BYTES);
        assert!(processed.width.max(processed.height) <= limits.max_side);
    }
});
