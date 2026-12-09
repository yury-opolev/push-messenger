//! The fallback for clients without `CAPABILITY_ATTACHMENTS` (image attachments design
//! §1): a `Deliver` with attachments loses them, and its body says what it had instead.

use push_proto::v1::{Deliver, Response, response};

/// Clears the attachments of `deliver` and, unless the message is deleted (no body),
/// sets its body to `[image]` (or `[n images]`), then `" "` and the caption when there
/// is one. A `Deliver` without attachments is left as it is.
pub fn rewrite_deliver(deliver: &mut Deliver) {
    let count = deliver.attachments.len();
    if count == 0 {
        return;
    }
    deliver.attachments.clear();
    let Some(caption) = deliver.body.as_mut() else {
        return;
    };
    let mut body = if count == 1 {
        b"[image]".to_vec()
    } else {
        format!("[{count} images]").into_bytes()
    };
    if !caption.is_empty() {
        body.push(b' ');
        body.extend_from_slice(caption);
    }
    *caption = body;
}

/// [`rewrite_deliver`] on every entry of a history page; other responses carry no
/// entries and are left as they are.
pub fn rewrite_response(response: &mut Response) {
    if let Some(response::Body::History(history)) = response.body.as_mut() {
        history.entries.iter_mut().for_each(rewrite_deliver);
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{Attachment, HistoryPage};

    use super::*;

    fn image() -> Attachment {
        Attachment {
            attachment_id: vec![1; 16],
            media_type: "image/png".to_owned(),
            size: 10,
            width: 1,
            height: 1,
            thumbnail: vec![2; 4],
            sha256: vec![3; 32],
        }
    }

    fn entry(body: Option<&str>, images: usize) -> Deliver {
        Deliver {
            seq: 7,
            body: body.map(|body| body.as_bytes().to_vec()),
            attachments: vec![image(); images],
            ..Deliver::default()
        }
    }

    #[test]
    fn one_image_with_a_caption_becomes_its_label_and_the_caption() {
        let mut deliver = entry(Some("look"), 1);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body.as_deref(), Some(b"[image] look".as_slice()));
        assert!(deliver.attachments.is_empty());
        assert_eq!(deliver.seq, 7);
    }

    #[test]
    fn several_images_without_a_caption_are_counted() {
        let mut deliver = entry(Some(""), 3);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body.as_deref(), Some(b"[3 images]".as_slice()));
        assert!(deliver.attachments.is_empty());
    }

    #[test]
    fn an_entry_without_attachments_is_unchanged() {
        let original = entry(Some("plain"), 0);
        let mut deliver = original.clone();
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver, original);
    }

    #[test]
    fn a_deleted_entry_keeps_no_body() {
        let mut deliver = entry(None, 2);
        rewrite_deliver(&mut deliver);
        assert_eq!(deliver.body, None);
        assert!(deliver.attachments.is_empty());
    }

    #[test]
    fn every_entry_of_a_history_page_is_rewritten() {
        let mut page = Response {
            request_id: 4,
            body: Some(response::Body::History(HistoryPage {
                entries: vec![entry(Some("a"), 1), entry(Some("b"), 0), entry(None, 1)],
                ..HistoryPage::default()
            })),
        };
        rewrite_response(&mut page);
        let Some(response::Body::History(history)) = page.body else {
            panic!("still a history page");
        };
        let bodies: Vec<_> = history
            .entries
            .iter()
            .map(|entry| entry.body.clone())
            .collect();
        assert_eq!(
            bodies,
            vec![Some(b"[image] a".to_vec()), Some(b"b".to_vec()), None]
        );
        assert!(
            history
                .entries
                .iter()
                .all(|entry| entry.attachments.is_empty())
        );
    }
}
