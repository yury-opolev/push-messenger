//! The text that stands for a message's attachments where they cannot be shown (image
//! attachments design §1): clients without `CAPABILITY_ATTACHMENTS`, and the owner view.

/// `[image]` (one attachment) or `[n images]`, then `" "` and the caption when there is
/// one. Without attachments, the caption as it is.
pub fn fallback_text(count: usize, caption: &[u8]) -> Vec<u8> {
    let mut text = match count {
        0 => return caption.to_vec(),
        1 => b"[image]".to_vec(),
        n => format!("[{n} images]").into_bytes(),
    };
    if !caption.is_empty() {
        text.push(b' ');
        text.extend_from_slice(caption);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_image_with_a_caption_is_its_label_and_the_caption() {
        assert_eq!(fallback_text(1, b"look"), b"[image] look");
    }

    #[test]
    fn several_images_without_a_caption_are_counted() {
        assert_eq!(fallback_text(3, b""), b"[3 images]");
    }

    #[test]
    fn no_attachments_leave_the_caption() {
        assert_eq!(fallback_text(0, b"plain"), b"plain");
    }
}
