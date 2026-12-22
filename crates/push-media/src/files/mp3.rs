//! MPEG audio (MP3) detection: an ID3 tag, or a frame header that is plausible and, when the
//! head reaches that far, followed by another one.

/// Bitrates in kbit/s by table: MPEG-1 layers II and III, MPEG-2 and 2.5 layer I, then
/// MPEG-2 and 2.5 layers II and III. Index 0 (free) and 15 (bad) are not in the tables.
/// MPEG-1 layer I has no table: its header is `FF FE` or `FF FF`, which are refused.
const BITRATES: [[u32; 14]; 4] = [
    [
        32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ],
    [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ],
    [
        32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ],
    [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];
const MPEG1_SAMPLE_RATES: [u32; 3] = [44_100, 48_000, 32_000];
const HEADER_BYTES: usize = 4;

pub(super) fn is_mp3(head: &[u8]) -> bool {
    if head.starts_with(b"ID3") {
        return head.len() >= 10
            && (2..=4).contains(&head[3])
            && head[6..10].iter().all(|byte| byte & 0x80 == 0);
    }
    let Some(length) = frame_length(head) else {
        return false;
    };
    head.get(length..length + HEADER_BYTES)
        .is_none_or(|next| frame_length(next).is_some())
}

/// The fields of a valid frame header.
struct Header {
    version: u8,
    layer: u8,
    bitrate_index: usize,
    rate_index: usize,
    padding: u32,
}

impl Header {
    /// The fields of a header, or `None` when it is not a valid one. A second byte of `FE` or
    /// `FF` (UTF-16 byte order marks start with `FF FE`) is refused.
    fn parse(header: &[u8]) -> Option<Self> {
        let &[first, second, third, _] = header.get(..HEADER_BYTES)? else {
            return None;
        };
        if first != 0xFF || second & 0xE0 != 0xE0 || second >= 0xFE {
            return None;
        }
        let parsed = Self {
            version: (second >> 3) & 3,
            layer: (second >> 1) & 3,
            bitrate_index: usize::from(third >> 4),
            rate_index: usize::from((third >> 2) & 3),
            padding: u32::from((third >> 1) & 1),
        };
        parsed.is_allowed().then_some(parsed)
    }

    fn is_allowed(&self) -> bool {
        self.version != 1
            && self.layer != 0
            && (1..=14).contains(&self.bitrate_index)
            && self.rate_index != 3
    }

    fn bitrate(&self) -> u32 {
        let table = match (self.version, self.layer) {
            (3, 2) => 0,
            (3, _) => 1,
            (_, 3) => 2,
            _ => 3,
        };
        BITRATES[table][self.bitrate_index - 1] * 1000
    }

    fn sample_rate(&self) -> u32 {
        let shift = match self.version {
            3 => 0,
            2 => 1,
            _ => 2,
        };
        MPEG1_SAMPLE_RATES[self.rate_index] >> shift
    }
}

/// The length of the frame that a header starts, or `None` when it is not a valid header.
fn frame_length(header: &[u8]) -> Option<usize> {
    let header = Header::parse(header)?;
    let (bitrate, sample_rate) = (header.bitrate(), header.sample_rate());
    let length = match (header.layer, header.version) {
        (3, _) => (12 * bitrate / sample_rate + header.padding) * 4,
        (2, _) | (1, 3) => 144 * bitrate / sample_rate + header.padding,
        _ => 72 * bitrate / sample_rate + header.padding,
    };
    usize::try_from(length).ok()
}
