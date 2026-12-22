//! Images to and from the backend (spec 2026-12-09 image attachments §5): the owner's
//! images checked before they reach the backend, the notes a prompt carries for the
//! images that did not, and the files the backend's `send_image` may send.
//!
//! Bytes are never trusted by name: every image is sniffed and must be a PNG, JPEG, WebP
//! or GIF of at most [`MAX_IMAGE_BYTES`].

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

pub use push_sdk::MAX_IMAGE_BYTES;
use push_sdk::{IMAGE_MEDIA_TYPES, ImageUpload};

use crate::folders::{self, FolderError};

/// The most images of one message handed to the backend.
pub const MAX_INBOUND_IMAGES: usize = 4;

/// The most images that may wait for the agent's turn to end (all queued messages).
pub const MAX_QUEUED_IMAGES: usize = 8;

/// The media type of `bytes` when they are an image the backend may take: 1 to
/// [`MAX_IMAGE_BYTES`] bytes of PNG, JPEG, WebP or GIF, by their content.
pub fn sniffed(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let media_type = push_media::sniff(bytes)?.as_str();
    IMAGE_MEDIA_TYPES
        .contains(&media_type)
        .then_some(media_type)
}

/// "1 image" or "`count` images".
fn images(count: usize) -> String {
    match count {
        1 => "1 image".to_owned(),
        count => format!("{count} images"),
    }
}

/// The note for images a backend cannot take.
pub fn not_shown(count: usize) -> String {
    format!(
        "({} not shown: this backend cannot take images)",
        images(count)
    )
}

/// The note for images that could not be downloaded.
pub fn not_loaded(count: usize) -> String {
    format!("({} could not be loaded)", images(count))
}

/// The note for images that the server's content scan blocked.
pub fn blocked(count: usize) -> String {
    format!("({} blocked by the content scan)", images(count))
}

/// The note for images refused by their content or size (`max_bytes`: the largest the
/// backend takes), or beyond [`MAX_INBOUND_IMAGES`].
pub fn refused(count: usize, max_bytes: usize) -> String {
    format!(
        "({} refused: only up to {MAX_INBOUND_IMAGES} PNG, JPEG, WebP or GIF images of up to {} each)",
        images(count),
        size_text(max_bytes)
    )
}

/// `5 MiB`, `512 KiB` or `100 bytes`.
fn size_text(bytes: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * KIB;
    match bytes {
        bytes if bytes >= MIB && bytes % MIB == 0 => format!("{} MiB", bytes / MIB),
        bytes if bytes >= KIB && bytes % KIB == 0 => format!("{} KiB", bytes / KIB),
        bytes => format!("{bytes} bytes"),
    }
}

/// The note for images dropped because [`MAX_QUEUED_IMAGES`] were waiting.
pub fn dropped(count: usize) -> String {
    format!("({} dropped: too many were waiting)", images(count))
}

/// The owner's reply when `count` images were dropped because [`MAX_QUEUED_IMAGES`]
/// were waiting for `agent`.
pub fn too_many_waiting(count: usize, agent: &str) -> String {
    let verb = if count == 1 { "was" } else { "were" };
    format!(
        "{} {verb} dropped: too many images are already waiting for {agent}. Send {} again once it answers.",
        images(count),
        if count == 1 { "it" } else { "them" },
    )
}

/// After the agent's name: why it refused a steer's `count` images (Coda's
/// `imagesUnsupported`, else `invalidImage`). Nothing of the message was delivered.
pub fn refusal(reason: &str, count: usize) -> String {
    let (what, it) = if count == 1 {
        ("the image", "it")
    } else {
        ("the images", "them")
    };
    if reason == "imagesUnsupported" {
        format!(
            "could not take {what}: its current model cannot see images, so this message was not delivered. Switch to a model that can, then send {it} again."
        )
    } else {
        format!(
            "could not take {what}: {} is not a valid image, so this message was not delivered.",
            if count == 1 { "it" } else { "one of them" }
        )
    }
}

/// `(image)` or `(n images)`: a message's images where it reads as text.
pub fn marker(count: usize) -> String {
    match count {
        1 => "(image)".to_owned(),
        count => format!("({count} images)"),
    }
}

/// `[image] caption` or `[n images] caption`: a message's images in the peek.
pub fn peek_text(count: usize, caption: &str) -> String {
    let label = match count {
        1 => "[image]".to_owned(),
        count => format!("[{count} images]"),
    };
    if caption.trim().is_empty() {
        label
    } else {
        format!("{label} {caption}")
    }
}

/// `text` and the marker of its `count` images, as a contact's message reads to the backend.
pub fn with_marker(text: String, count: usize) -> String {
    match count {
        0 => text,
        count => with_note(&text, &marker(count)),
    }
}

/// `text` followed by `note` on its own line; just `note` when `text` is blank.
pub fn with_note(text: &str, note: &str) -> String {
    if text.trim().is_empty() {
        note.to_owned()
    } else {
        format!("{text}\n{note}")
    }
}

/// Why a file was not sent. The messages never name the file's real path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    NotFound,
    OutsideRoots,
    NotAFile,
    TooLarge,
    NotAnImage,
    Unreadable,
}

impl fmt::Display for ImageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "no such file",
            Self::OutsideRoots => "the file is outside the allowed roots",
            Self::NotAFile => "not a regular file",
            Self::TooLarge => "the image is larger than 10 MiB",
            Self::NotAnImage => "not a PNG, JPEG, WebP or GIF image",
            Self::Unreadable => "the file cannot be read",
        })
    }
}

impl std::error::Error for ImageError {}

/// The real path of `requested` (relative to `current`) when it is inside one of
/// `roots`, symlinks and `..` resolved; `None` otherwise.
pub fn inside_roots(requested: &str, current: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    folders::real_inside(requested, current, roots).ok()
}

/// The image file `requested` (relative to `current`) to send: inside one of `roots`
/// (its real path), a regular file of at most [`MAX_IMAGE_BYTES`] whose content is a
/// PNG, JPEG, WebP or GIF image. Returns its real path and the image.
///
/// The file is opened first (on Unix without blocking, so a FIFO cannot stall it) and checked by its handle (a regular file, its size); then
/// its path is resolved again, must still be the same real path inside the roots, and
/// must still name the opened file ([`still_at`]). The bytes are read from the handle,
/// at most one more than the limit. What remains: a file swapped out and back between
/// the first resolution and the second, with the same size and times (on Windows,
/// where std has no stable file id), would go unnoticed; that takes write access
/// inside the roots, where the backend's own tools write anyway.
pub fn load(
    requested: &str,
    current: &Path,
    roots: &[PathBuf],
) -> Result<(PathBuf, ImageUpload), ImageError> {
    let resolve = || {
        folders::real_inside(requested, current, roots).map_err(|error| match error {
            FolderError::OutsideRoots => ImageError::OutsideRoots,
            _ => ImageError::NotFound,
        })
    };
    let real = resolve()?;
    let file = open(&real).map_err(|_| match std::fs::metadata(&real) {
        Ok(metadata) if !metadata.is_file() => ImageError::NotAFile,
        Ok(_) => ImageError::Unreadable,
        Err(_) => ImageError::NotFound,
    })?;
    let metadata = file.metadata().map_err(|_| ImageError::Unreadable)?;
    if !metadata.is_file() {
        return Err(ImageError::NotAFile);
    }
    if metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(ImageError::TooLarge);
    }
    if resolve()? != real || !still_at(&real, &file) {
        return Err(ImageError::Unreadable);
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ImageError::Unreadable)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let media_type = sniffed(&bytes).ok_or(ImageError::NotAnImage)?;
    Ok((
        real,
        ImageUpload {
            bytes,
            media_type: media_type.to_owned(),
        },
    ))
}

/// Opens `path` for reading. On Unix without blocking: opening a FIFO would wait for a
/// writer (the handle is then refused as no regular file; reads of a regular file never
/// block anyway).
pub(crate) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

/// Whether the file at `path` is still the `file` opened from it: the same size and
/// times (and, on Unix, the same device and inode). A file replaced after it was opened
/// (renamed over, or the path pointed elsewhere) differs.
pub(crate) fn still_at(path: &Path, file: &std::fs::File) -> bool {
    let (Ok(at_path), Ok(opened)) = (std::fs::metadata(path), file.metadata()) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (at_path.dev(), at_path.ino()) != (opened.dev(), opened.ino()) {
            return false;
        }
    }
    at_path.is_file()
        && at_path.len() == opened.len()
        && at_path.modified().ok() == opened.modified().ok()
        && at_path.created().ok() == opened.created().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    /// The start of a PNG: enough for sniffing.
    pub(crate) fn png() -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(b"\0\0\0\rIHDR-test");
        bytes
    }

    struct Fixture {
        dir: TestDir,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = TestDir::new();
        let root = dir.mkdir("root");
        std::fs::write(root.join("shot.png"), png()).unwrap();
        std::fs::write(dir.path().join("outside.png"), png()).unwrap();
        Fixture { dir, root }
    }

    fn load_in(fixture: &Fixture, requested: &str) -> Result<ImageUpload, ImageError> {
        load(
            requested,
            &fixture.root,
            std::slice::from_ref(&fixture.root),
        )
        .map(|(_, image)| image)
    }

    #[test]
    fn a_png_inside_the_roots_is_loaded() {
        let fixture = fixture();
        let image = load_in(&fixture, "shot.png").unwrap();
        assert_eq!(
            (image.media_type.as_str(), image.bytes),
            ("image/png", png())
        );
        let absolute = fixture.root.join("shot.png");
        assert!(load_in(&fixture, absolute.to_str().unwrap()).is_ok());
    }

    #[test]
    fn a_file_outside_the_roots_is_refused_without_naming_it() {
        let fixture = fixture();
        let error = load_in(&fixture, "../outside.png").unwrap_err();
        assert_eq!(error, ImageError::OutsideRoots);
        let message = error.to_string();
        assert!(!message.contains("outside.png"), "{message}");
        assert!(
            !message.contains(&*fixture.dir.path().to_string_lossy()),
            "{message}"
        );
    }

    #[test]
    fn a_symlink_out_of_the_roots_is_refused() {
        let fixture = fixture();
        let link = fixture.root.join("escape.png");
        #[cfg(windows)]
        let linked =
            std::os::windows::fs::symlink_file(fixture.dir.path().join("outside.png"), &link);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(fixture.dir.path().join("outside.png"), &link);
        if linked.is_err() {
            eprintln!("note: this host does not allow file symlinks; skipped");
            return;
        }
        assert_eq!(
            load_in(&fixture, "escape.png").unwrap_err(),
            ImageError::OutsideRoots
        );
    }

    /// Without the privilege for symlinks, a junction (which needs none) to a folder
    /// outside the roots is resolved too.
    #[cfg(windows)]
    #[test]
    fn a_junction_out_of_the_roots_is_refused() {
        let fixture = fixture();
        let outside = fixture.dir.mkdir("elsewhere");
        std::fs::write(outside.join("secret.png"), png()).unwrap();
        let link = fixture.root.join("linked");
        let made = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(&outside)
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !made || !link.exists() {
            eprintln!("note: this host does not allow junctions; skipped");
            return;
        }
        assert_eq!(
            load_in(&fixture, "linked/secret.png").unwrap_err(),
            ImageError::OutsideRoots
        );
    }

    #[test]
    fn content_that_is_no_allowed_image_is_refused_whatever_its_name() {
        let fixture = fixture();
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>x</script></svg>";
        std::fs::write(fixture.root.join("logo.svg"), svg).unwrap();
        std::fs::write(
            fixture.root.join("page.png"),
            b"<html><body>hi</body></html>",
        )
        .unwrap();
        std::fs::write(fixture.root.join("empty.png"), b"").unwrap();
        for name in ["logo.svg", "page.png", "empty.png"] {
            assert_eq!(
                load_in(&fixture, name).unwrap_err(),
                ImageError::NotAnImage,
                "{name}"
            );
        }
    }

    #[test]
    fn a_file_over_10_mib_is_refused() {
        let fixture = fixture();
        let path = fixture.root.join("huge.png");
        let mut bytes = png();
        bytes.resize(MAX_IMAGE_BYTES + 1, 0);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_in(&fixture, "huge.png").unwrap_err(),
            ImageError::TooLarge
        );
    }

    #[test]
    fn a_file_replaced_after_it_was_opened_is_not_taken() {
        let fixture = fixture();
        let path = fixture.root.join("shot.png");
        let canonical = std::fs::canonicalize(&path).unwrap();
        let file = std::fs::File::open(&canonical).unwrap();
        assert!(still_at(&canonical, &file));
        let other = fixture.root.join("other.png");
        let mut bytes = png();
        bytes.extend_from_slice(b"-replaced");
        std::fs::write(&other, bytes).unwrap();
        if std::fs::rename(&other, &path).is_err() {
            eprintln!("note: this host does not replace an open file; skipped");
            return;
        }
        assert!(!still_at(&canonical, &file));
    }

    /// Opening a FIFO for reading blocks until a writer comes: it is refused at once.
    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let fixture = fixture();
        let fifo = fixture.root.join("pipe.png");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success());
        if !made {
            eprintln!("note: this host has no mkfifo; skipped");
            return;
        }
        let root = fixture.root.clone();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(load("pipe.png", &root, std::slice::from_ref(&root)).map(|_| ()));
        });
        let result = result
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("refused without blocking");
        assert_eq!(result.unwrap_err(), ImageError::NotAFile);
    }

    #[test]
    fn a_folder_or_a_missing_file_is_refused() {
        let fixture = fixture();
        std::fs::create_dir(fixture.root.join("dir.png")).unwrap();
        assert_eq!(
            load_in(&fixture, "dir.png").unwrap_err(),
            ImageError::NotAFile
        );
        assert_eq!(
            load_in(&fixture, "nope.png").unwrap_err(),
            ImageError::NotFound
        );
    }

    #[test]
    fn sniffing_takes_the_four_types_by_content_only() {
        assert_eq!(sniffed(&png()), Some("image/png"));
        assert_eq!(sniffed(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniffed(b"GIF89a...."), Some("image/gif"));
        assert_eq!(sniffed(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniffed(b"<html>"), None);
        assert_eq!(sniffed(b""), None);
    }

    #[test]
    fn notes_count_their_images() {
        assert_eq!(
            not_shown(1),
            "(1 image not shown: this backend cannot take images)"
        );
        assert_eq!(
            not_shown(2),
            "(2 images not shown: this backend cannot take images)"
        );
        assert_eq!(not_loaded(1), "(1 image could not be loaded)");
        assert_eq!(not_loaded(3), "(3 images could not be loaded)");
        assert_eq!(
            (marker(1).as_str(), marker(2).as_str()),
            ("(image)", "(2 images)")
        );
        assert_eq!(peek_text(1, "look"), "[image] look");
        assert_eq!(peek_text(2, " "), "[2 images]");
        assert_eq!(with_note("look", "(n)"), "look\n(n)");
        assert_eq!(with_note("", "(n)"), "(n)");
    }
}
