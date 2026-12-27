//! Attachments in JSON: what a message carries (images and files) and the files to send.

use std::path::PathBuf;

use push_sdk::{AttachmentInfo, AttachmentKind, FileSource, OutgoingFile, ScanState, SdkError};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{base64, from_base64};

/// An attachment on a message: `{id, mediaType, size, width, height, thumbnail, sha256,
/// kind, fileName, scanState}`. The thumbnail (a WebP or JPEG image, empty for a file) and the
/// SHA-256 (32 bytes) are base64. `kind` is `"image"` or `"file"`; `fileName` is the
/// cleaned name of a file (empty for an image); `scanState` is `"none"`, `"pending"`,
/// `"clean"` or `"quarantined"`: only a file that is not pending or quarantined downloads.
pub fn attachment(attachment: &AttachmentInfo) -> Value {
    let kind = match attachment.kind {
        AttachmentKind::Image => "image",
        AttachmentKind::File => "file",
    };
    let scan_state = match attachment.scan_state {
        ScanState::None => "none",
        ScanState::Pending => "pending",
        ScanState::Clean => "clean",
        ScanState::Quarantined => "quarantined",
    };
    json!({
        "id": attachment.id.to_string(),
        "mediaType": attachment.media_type,
        "size": attachment.size,
        "width": attachment.width,
        "height": attachment.height,
        "thumbnail": base64(&attachment.thumbnail),
        "sha256": base64(&attachment.sha256),
        "kind": kind,
        "fileName": attachment.file_name,
        "scanState": scan_state,
    })
}

/// A file to send: its name and exactly one of `path` (read when it is uploaded) and
/// `data` (its bytes).
pub fn outgoing_file(
    name: String,
    path: Option<String>,
    data: Option<Vec<u8>>,
) -> Result<OutgoingFile, SdkError> {
    let source = match (path, data) {
        (Some(path), None) => FileSource::Path(PathBuf::from(path)),
        (None, Some(data)) => FileSource::Bytes(data),
        _ => {
            return Err(SdkError::Invalid(
                "a file has either a path or data".to_owned(),
            ));
        }
    };
    Ok(OutgoingFile { name, source })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileFields {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    data: Option<String>,
}

/// The files to send from `[{"name", "path"?, "data"?}]`, `data` the file's bytes as
/// base64 (standard alphabet, padded). The SDK checks the files themselves.
pub fn files(value: Value) -> Result<Vec<OutgoingFile>, SdkError> {
    let fields: Vec<FileFields> = serde_json::from_value(value)
        .map_err(|error| SdkError::Invalid(format!("files: {error}")))?;
    fields
        .into_iter()
        .map(|file| {
            let data = file
                .data
                .map(|data| {
                    from_base64(&data)
                        .ok_or_else(|| SdkError::Invalid("a file's data is not base64".to_owned()))
                })
                .transpose()?;
            outgoing_file(file.name, file.path, data)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_to_send_come_as_a_name_and_a_path_or_base64_data() {
        let parsed = files(json!([
            {"name": "a.txt", "data": "aGk="},
            {"name": "b.bin", "path": "/tmp/b.bin"},
        ]))
        .unwrap();
        assert_eq!(parsed[0].source, FileSource::Bytes(b"hi".to_vec()));
        assert_eq!(
            parsed[1].source,
            FileSource::Path(PathBuf::from("/tmp/b.bin"))
        );
        for refused in [
            json!([{"name": "x"}]),
            json!([{"name": "x", "path": "p", "data": "aGk="}]),
            json!([{"name": "x", "data": "not base64!"}]),
            json!([{"path": "p"}]),
            json!([{"name": "x", "path": "p", "extra": 1}]),
            json!("not files"),
        ] {
            assert_eq!(
                files(refused.clone()).unwrap_err().code(),
                "invalid",
                "{refused}"
            );
        }
    }

    #[test]
    fn a_file_attachment_shows_its_kind_name_and_scan_state() {
        let file = AttachmentInfo {
            kind: AttachmentKind::File,
            file_name: "report.pdf".to_owned(),
            scan_state: ScanState::Quarantined,
            ..AttachmentInfo::default()
        };
        let shown = attachment(&file);
        assert_eq!(
            (&shown["kind"], &shown["fileName"], &shown["scanState"]),
            (&json!("file"), &json!("report.pdf"), &json!("quarantined"))
        );
        let image = attachment(&AttachmentInfo::default());
        assert_eq!(
            (&image["kind"], &image["scanState"]),
            (&json!("image"), &json!("none"))
        );
        for (state, name) in [(ScanState::Pending, "pending"), (ScanState::Clean, "clean")] {
            let shown = attachment(&AttachmentInfo {
                scan_state: state,
                ..AttachmentInfo::default()
            });
            assert_eq!(shown["scanState"], name);
        }
    }
}
