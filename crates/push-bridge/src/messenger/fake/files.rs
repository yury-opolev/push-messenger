//! Files in the test messenger: what the server delivers, and what a save writes.

use std::path::{Path, PathBuf};

use push_sdk::AttachmentKind;

use super::*;

/// A file the test server delivered.
#[derive(Clone)]
pub(in crate::messenger) struct Delivered {
    pub name: String,
    pub bytes: Vec<u8>,
    pub scan: ScanState,
}

/// A file to deliver: its name, bytes and scan state.
pub type TestFile<'a> = (&'a str, &'a [u8], ScanState);

impl TestMessenger {
    /// The owner sends `files` with `caption`; returns the delivered message.
    pub fn owner_sends_files(&self, caption: &str, files: &[TestFile<'_>]) -> Message {
        self.sends_files(self.owner, caption, files)
    }

    /// `sender` sends `files` with `caption` in their direct conversation with the agent.
    pub fn sends_files(&self, sender: UserId, caption: &str, files: &[TestFile<'_>]) -> Message {
        self.sends_mixed(sender, caption, &[], files)
    }

    /// `sender` sends `images` and `files` in one message with `caption`.
    pub fn sends_mixed(
        &self,
        sender: UserId,
        caption: &str,
        images: &[(&str, Vec<u8>)],
        files: &[TestFile<'_>],
    ) -> Message {
        let conversation = self.conversation_with(sender);
        let mut message = self.message(conversation, sender, MessageKind::Text, caption);
        let scan = self.lock().next_image_scan.take();
        for (media_type, bytes) in images {
            let id = AttachmentId::new();
            self.lock().attachments.insert(id, bytes.clone());
            if let Some(scan) = scan {
                self.lock().image_scans.insert(id, scan);
            }
            message.attachments.push(AttachmentInfo {
                id,
                scan_state: scan.unwrap_or(ScanState::None),
                media_type: (*media_type).to_owned(),
                size: bytes.len() as u64,
                width: 1,
                height: 1,
                ..AttachmentInfo::default()
            });
        }
        for (name, bytes, scan) in files {
            let id = AttachmentId::new();
            let delivered = Delivered {
                name: (*name).to_owned(),
                bytes: bytes.to_vec(),
                scan: *scan,
            };
            self.lock().files.insert(id, delivered);
            message.attachments.push(AttachmentInfo {
                id,
                media_type: "application/octet-stream".to_owned(),
                size: bytes.len() as u64,
                kind: AttachmentKind::File,
                file_name: (*name).to_owned(),
                scan_state: *scan,
                ..AttachmentInfo::default()
            });
        }
        self.inject(Event::MessageAdded(message.clone()));
        message
    }
    /// The images of the next message arrive in scan state `scan`, as when the server
    /// scans images.
    pub fn next_images_scan(&self, scan: ScanState) {
        self.lock().next_image_scan = Some(scan);
    }

    /// The server finishes scanning `attachment`: it is now `scan`.
    pub fn scanned(&self, attachment: AttachmentId, scan: ScanState) {
        let mut recorded = self.lock();
        if let Some(file) = recorded.files.get_mut(&attachment) {
            file.scan = scan;
        }
        if let Some(image) = recorded.image_scans.get_mut(&attachment) {
            *image = scan;
        }
    }

    /// The files sent: `(id, conversation, files, caption)`.
    pub fn sent_files(&self) -> Vec<(ClientMsgId, ConversationId, Vec<OutgoingFile>, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendFiles {
                    id,
                    conversation,
                    files,
                    caption,
                } => Some((id, conversation, files, caption)),
                _ => None,
            })
            .collect()
    }

    /// The bytes of the files sent, read as each send was asked: what an upload would take.
    pub fn sent_file_bytes(&self) -> Vec<Vec<u8>> {
        self.lock().sent_bytes.clone()
    }

    /// How many saves were asked for.
    pub fn saves(&self) -> usize {
        let calls = self.calls();
        let saved = calls
            .iter()
            .filter(|call| matches!(call, Call::SaveAttachment { .. }));
        saved.count()
    }

    /// What the SDK's save does: refuses a file that is pending or blocked, else writes its
    /// bytes under its name (a taken name gets a number) and returns the path.
    pub(super) fn save(
        &self,
        attachment: AttachmentId,
        directory: &Path,
    ) -> Result<PathBuf, SdkError> {
        let (name, bytes) = {
            let recorded = self.lock();
            let file = recorded
                .files
                .get(&attachment)
                .ok_or_else(|| server_error("not_found"))?;
            match file.scan {
                ScanState::Pending => return Err(server_error("scan_pending")),
                ScanState::Quarantined => return Err(server_error("blocked_content")),
                ScanState::Clean | ScanState::None => (file.name.clone(), file.bytes.clone()),
            }
        };
        let path = (0..)
            .map(|number| numbered(directory, &name, number))
            .find(|path| !path.exists())
            .expect("a free name");
        std::fs::write(&path, bytes).map_err(|error| SdkError::Invalid(error.to_string()))?;
        Ok(path)
    }
}

/// `name`, or `stem (number).ext` from number 1.
fn numbered(directory: &Path, name: &str, number: u32) -> PathBuf {
    if number == 0 {
        return directory.join(name);
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension) => directory.join(format!("{stem} ({number}).{extension}")),
        None => directory.join(format!("{stem} ({number})")),
    }
}
