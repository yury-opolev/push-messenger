//! Type sniffing and the header probe on arbitrary bytes: they never panic, a probed image
//! is within the limits, and probing agrees with sniffing.

#![no_main]

use libfuzzer_sys::fuzz_target;
use push_media::{Limits, MediaError, probe, sniff};

fuzz_target!(|data: &[u8]| {
    let limits = Limits::default();
    let sniffed = sniff(data);
    match probe(data, &limits) {
        Ok((media_type, width, height)) => {
            assert_eq!(sniffed, Some(media_type));
            assert!(width > 0 && height > 0);
            assert!(width <= limits.max_side && height <= limits.max_side);
            assert!(u64::from(width) * u64::from(height) <= limits.max_pixels);
        }
        Err(MediaError::UnsupportedType) => assert_eq!(sniffed, None),
        Err(_) => assert!(sniffed.is_some()),
    }
});
