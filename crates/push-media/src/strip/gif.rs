use super::slice;

/// A GIF's block structure.
pub(crate) struct Gif<'a> {
    /// The header, the logical screen descriptor and the global colour table.
    head: &'a [u8],
    blocks: Vec<Block<'a>>,
}

enum Block<'a> {
    /// An image descriptor, its local colour table and its image data.
    Image(&'a [u8]),
    /// An extension, with its label.
    Extension(u8, &'a [u8]),
}

/// A frame's position and size, from its image descriptor.
pub(crate) struct Frame {
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
}

impl<'a> Gif<'a> {
    /// Walks the blocks up to the trailer; anything after it is ignored.
    pub(crate) fn parse(bytes: &'a [u8]) -> Option<Self> {
        let header = slice(bytes, 0, 13)?;
        if !header.starts_with(b"GIF87a") && !header.starts_with(b"GIF89a") {
            return None;
        }
        let mut at: usize = 13;
        if let Some(len) = color_table(header[10]) {
            at = at.checked_add(len)?;
        }
        let head = bytes.get(..at)?;
        let mut blocks = Vec::new();
        loop {
            match *bytes.get(at)? {
                0x3B => return Some(Self { head, blocks }),
                0x2C => {
                    let descriptor = slice(bytes, at, 10)?;
                    let mut end = at + 10;
                    if let Some(len) = color_table(descriptor[9]) {
                        end = end.checked_add(len)?;
                    }
                    // The LZW minimum code size, then the data sub-blocks.
                    end = sub_blocks_end(bytes, end.checked_add(1)?)?;
                    blocks.push(Block::Image(bytes.get(at..end)?));
                    at = end;
                }
                0x21 => {
                    let label = *bytes.get(at + 1)?;
                    let end = sub_blocks_end(bytes, at + 2)?;
                    blocks.push(Block::Extension(label, bytes.get(at..end)?));
                    at = end;
                }
                _ => return None,
            }
        }
    }

    /// The logical screen width and height.
    pub(crate) fn screen(&self) -> (u16, u16) {
        (le16(self.head, 6), le16(self.head, 8))
    }

    /// The frames, in order.
    pub(crate) fn frames(&self) -> impl Iterator<Item = Frame> + '_ {
        self.blocks.iter().filter_map(|block| match block {
            Block::Image(image) => Some(Frame {
                left: le16(image, 1),
                top: le16(image, 3),
                width: le16(image, 5),
                height: le16(image, 7),
            }),
            Block::Extension(..) => None,
        })
    }
}

/// Keeps the header, the colour tables, the images and their graphic control extensions,
/// and the NETSCAPE2.0/ANIMEXTS1.0 loop extensions; drops comments, plain text and every
/// other application extension. Anything after the trailer is dropped.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    let gif = Gif::parse(bytes)?;
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(gif.head);
    for block in &gif.blocks {
        let keep = match *block {
            Block::Image(_) | Block::Extension(0xF9, _) => true,
            Block::Extension(0xFF, extension) => {
                let id = extension.get(2..14);
                id == Some(b"\x0bNETSCAPE2.0") || id == Some(b"\x0bANIMEXTS1.0")
            }
            Block::Extension(..) => false,
        };
        if keep {
            let (Block::Image(block) | Block::Extension(_, block)) = block;
            out.extend_from_slice(block);
        }
    }
    out.push(0x3B);
    Some(out)
}

/// A little-endian u16 at a position the parser has already bounds-checked.
fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// The size of the colour table a packed-fields byte announces, if any.
fn color_table(packed: u8) -> Option<usize> {
    (packed & 0x80 != 0).then(|| 3 << ((packed & 0x07) + 1))
}

/// The end of the sub-blocks starting at `at`, past their zero-length terminator.
fn sub_blocks_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = usize::from(*bytes.get(at)?);
        at = at.checked_add(1 + len)?;
        if len == 0 {
            return Some(at);
        }
        if at > bytes.len() {
            return None;
        }
    }
}
