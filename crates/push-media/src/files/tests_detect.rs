use super::{FileFamily, MAX_HEAD_BYTES, OCTET_STREAM, detect, reconcile};

fn media(head: &[u8]) -> &'static str {
    detect(head).media_type
}

pub(super) fn zip_entry(name: &str, data: &[u8], stored: bool) -> Vec<u8> {
    let mut entry = b"PK\x03\x04".to_vec();
    entry.extend([20, 0, 0, 0]);
    entry.extend(if stored { [0u8, 0] } else { [8, 0] });
    entry.extend([0; 8]);
    entry.extend((data.len() as u32).to_le_bytes());
    entry.extend((data.len() as u32).to_le_bytes());
    entry.extend((name.len() as u16).to_le_bytes());
    entry.extend([0, 0]);
    entry.extend(name.as_bytes());
    entry.extend(data);
    entry
}

pub(super) fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    entries
        .iter()
        .flat_map(|(name, data)| zip_entry(name, data, true))
        .collect()
}

fn central_only(names: &[&str]) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend([0; 26]);
    for name in names {
        bytes.extend(b"PK\x01\x02");
        bytes.extend([0; 24]);
        bytes.extend((name.len() as u16).to_le_bytes());
        bytes.extend([0; 16]);
        bytes.extend(name.as_bytes());
    }
    bytes
}

#[test]
fn binary_magic_numbers_name_their_type() {
    let cases: [(&[u8], &str); 14] = [
        (b"%PDF-1.7\n", "application/pdf"),
        (b"\x89PNG\r\n\x1a\n\0\0", "image/png"),
        (b"\xFF\xD8\xFF\xE0\0\x10JFIF", "image/jpeg"),
        (b"GIF89a\x01\0\x01\0", "image/gif"),
        (b"\x1f\x8b\x08\0\0\0\0\0", "application/gzip"),
        (b"7z\xBC\xAF\x27\x1C\0\x04", "application/x-7z-compressed"),
        (b"Rar!\x1a\x07\x01\0", "application/vnd.rar"),
        (b"BZh91AY&SY\0\0", "application/x-bzip2"),
        (b"\xFD7zXZ\0\0\x04", "application/x-xz"),
        (b"{\\rtf1\\ansi", "application/rtf"),
        (b"OggS\0\x02\0\0", "audio/ogg"),
        (b"fLaC\0\0\0\x22", "audio/flac"),
        (b"RIFF\x24\0\0\0WAVEfmt ", "audio/wav"),
        (b"RIFF\x24\0\0\0AVI LIST", "video/x-msvideo"),
    ];
    for (head, expected) in cases {
        assert_eq!(media(head), expected, "{:?}", String::from_utf8_lossy(head));
    }
}

#[test]
fn tar_mp3_mp4_and_matroska_are_found_at_their_offsets() {
    let mut tar = vec![0u8; 512];
    tar[257..262].copy_from_slice(b"ustar");
    assert_eq!(media(&tar), "application/x-tar");
    assert_eq!(media(b"ID3\x04\0\0\0\0\0\x21TIT2"), "audio/mpeg");
    assert_eq!(media(&[0xFF, 0xFB, 0x90, 0x00, 0, 0]), "audio/mpeg");
    assert_eq!(media(b"\0\0\0\x20ftypisom\0\0\x02\0"), "video/mp4");
    assert_eq!(media(b"\0\0\0\x20ftypM4A \0\0\0\0"), "audio/mp4");
    assert_eq!(media(b"\0\0\0\x14ftypqt  \0\0\0\0"), "video/quicktime");
    assert_eq!(media(b"\0\0\0\x18ftyp3gp4\0\0\0\0"), "video/3gpp");
    assert_eq!(media(b"\0\0\0\x1cftypheic\0\0\0\0"), "image/heic");
    let mut webm = b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm".to_vec();
    assert_eq!(media(&webm), "video/webm");
    webm = b"\x1A\x45\xDF\xA3\x9F\x42\x82\x88matroska".to_vec();
    assert_eq!(media(&webm), "video/x-matroska");
}

#[test]
fn executables_installers_and_scripts_are_recognised_by_bytes() {
    let mut pe = vec![0u8; 0x100];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3C] = 0x80;
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    assert_eq!(detect(&pe).family, FileFamily::Executable);
    assert_eq!(media(&pe), "application/vnd.microsoft.portable-executable");
    pe[0x3C] = 0x90;
    assert_ne!(
        detect(&pe).family,
        FileFamily::Executable,
        "no PE signature at the offset"
    );
    let cases: [(&[u8], FileFamily); 7] = [
        (b"\x7FELF\x02\x01\x01\0", FileFamily::Executable),
        (b"\xCF\xFA\xED\xFE\x07\0\0\x01", FileFamily::Executable),
        (b"\xCA\xFE\xBA\xBE\0\0\0\x34", FileFamily::Executable),
        (b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", FileFamily::Installer),
        (b"MSCF\0\0\0\0", FileFamily::Installer),
        (b"\xED\xAB\xEE\xDB\x03\0", FileFamily::Installer),
        (b"#!/bin/sh\necho hi\n", FileFamily::Script),
    ];
    for (head, family) in cases {
        assert_eq!(detect(head).family, family, "{:?}", &head[..4]);
    }
    assert_eq!(
        media(b"!<arch>\ndebian-binary   "),
        "application/vnd.debian.binary-package"
    );
}

#[test]
fn a_zip_is_told_from_office_odf_jar_and_apk_by_its_entry_names() {
    let docx = zip(&[
        ("[Content_Types].xml", b"<x/>"),
        ("word/document.xml", b"<w/>"),
    ]);
    assert_eq!(
        media(&docx),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    let xlsx = zip(&[("[Content_Types].xml", b""), ("xl/workbook.xml", b"")]);
    assert!(media(&xlsx).ends_with("spreadsheetml.sheet"));
    let pptx = zip(&[("ppt/presentation.xml", b"")]);
    assert!(media(&pptx).ends_with("presentationml.presentation"));
    let odt = zip(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text"),
        ("content.xml", b""),
    ]);
    assert_eq!(media(&odt), "application/vnd.oasis.opendocument.text");
    let jar = zip(&[
        ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
        ("A.class", b""),
    ]);
    assert_eq!(media(&jar), "application/java-archive");
    let apk = zip(&[("AndroidManifest.xml", b""), ("classes.dex", b"")]);
    assert_eq!(media(&apk), "application/vnd.android.package-archive");
    let appx = zip(&[("AppxManifest.xml", b"")]);
    assert_eq!(media(&appx), "application/vnd.ms-appx");
    let plain = zip(&[("notes.txt", b"hello"), ("dir/data.csv", b"a,b")]);
    assert_eq!(media(&plain), "application/zip");
    assert_eq!(
        media(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        "application/zip"
    );
}

#[test]
fn dangerous_entries_win_over_office_names_and_case_is_ignored() {
    let disguised = zip(&[("word/document.xml", b""), ("meta-inf/manifest.mf", b"")]);
    assert_eq!(media(&disguised), "application/java-archive");
    let odf = zip(&[("mimetype", b"application/vnd.oasis.opendocument.bogus")]);
    assert_eq!(media(&odf), "application/zip");
    let compressed = zip_entry(
        "mimetype",
        b"application/vnd.oasis.opendocument.text",
        false,
    );
    assert_eq!(
        media(&compressed),
        "application/zip",
        "only a stored mimetype is read"
    );
}

#[test]
fn a_zip_with_only_central_directory_names_in_the_head_is_still_classified() {
    assert!(media(&central_only(&["xl/sharedStrings.xml"])).ends_with("spreadsheetml.sheet"));
    assert_eq!(
        media(&central_only(&["lib/app.class"])),
        "application/java-archive"
    );
}

#[test]
fn hostile_zip_headers_never_panic_or_loop() {
    let mut huge_name = b"PK\x03\x04".to_vec();
    huge_name.extend([0; 22]);
    huge_name.extend([0xFF, 0xFF, 0xFF, 0xFF]);
    assert_eq!(media(&huge_name), "application/zip");
    let mut overflow = zip_entry("a", b"", true);
    overflow[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    overflow.extend(zip_entry("b", b"", true));
    assert_eq!(media(&overflow), "application/zip");
    let mut zero_sized = zip_entry("a", b"", true);
    zero_sized[6] = 8;
    zero_sized.extend(zip_entry("AndroidManifest.xml", b"", true));
    assert_eq!(
        media(&zero_sized),
        "application/zip",
        "unknown sizes end the walk"
    );
    let many: Vec<u8> = (0..5000)
        .flat_map(|n| zip_entry(&format!("f{n}"), b"", true))
        .collect();
    assert_eq!(media(&many), "application/zip");
    let sample = zip_entry("word/document.xml", b"data", true);
    for cut in 0..=sample.len() {
        let _ = detect(&sample[..cut]);
    }
}

mod properties {
    use super::{MAX_HEAD_BYTES, detect, reconcile, zip};
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn detection_never_panics_and_reconciles_to_a_known_type(
            head in proptest::collection::vec(any::<u8>(), 0..2048),
            declared in proptest::option::of(".{0,24}"),
            extension in proptest::option::of(".{0,24}"),
        ) {
            let detected = detect(&head);
            let (media_type, ext) = reconcile(detected, declared.as_deref(), extension.as_deref());
            prop_assert!(!media_type.is_empty());
            prop_assert!(ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric()));
            prop_assert_eq!(detect(&head[..head.len().min(MAX_HEAD_BYTES)]), detected);
        }

        #[test]
        fn a_zip_prefix_with_random_bytes_never_panics(
            tail in proptest::collection::vec(any::<u8>(), 0..512),
            cut in 0usize..200,
        ) {
            let mut bytes = zip(&[("a.txt", b"x"), ("word/b.xml", b"y")]);
            bytes.extend(tail);
            let _ = detect(&bytes[..cut.min(bytes.len())]);
        }
    }
}

#[test]
fn rare_container_cases_fall_back_safely() {
    assert_eq!(media(b"\0\0\0\x1cftypavif\0\0\0\0"), "image/avif");
    assert_eq!(media(b"RIFF\x24\0\0\0XXXXfmt "), OCTET_STREAM);
    let mut pe = vec![0u8; 0x80];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3C] = 0xF0;
    assert_eq!(
        detect(&pe).family,
        FileFamily::Executable,
        "the PE header lies past the head"
    );
    pe[0x3C] = 0;
    assert_ne!(detect(&pe).family, FileFamily::Executable);
    let mut cut = zip(&[("a.txt", b"x")]);
    cut.extend(b"PK\x01\x02\0\0");
    assert_eq!(media(&cut), "application/zip");
}

#[test]
fn text_is_json_xml_html_svg_or_plain_and_markup_is_never_an_image() {
    let cases: [(&[u8], &str); 12] = [
        (b"hello world\n", "text/plain"),
        (b"\xEF\xBB\xBFcaf\xC3\xA9 au lait", "text/plain"),
        (b"[INFO] started\n", "text/plain"),
        (b"[2024-01-02] started\n", "text/plain"),
        (b"{\"a\": 1}", "application/json"),
        (b"  \n[ {\"a\": 1} ]", "application/json"),
        (b"<?xml version=\"1.0\"?><root/>", "application/xml"),
        (
            b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            "image/svg+xml",
        ),
        (
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
            "image/svg+xml",
        ),
        (b"<!DOCTYPE html><html></html>", "text/html"),
        (b"<script>alert(1)</script>", "text/html"),
        (b"\x1b[31mred\x1b[0m\r\n", "text/plain"),
    ];
    for (head, expected) in cases {
        assert_eq!(media(head), expected, "{:?}", String::from_utf8_lossy(head));
    }
    assert_ne!(detect(b"<svg/>").family, FileFamily::Image);
    assert_eq!(detect(b"<svg/>").family, FileFamily::Markup);
}

#[test]
fn a_truncated_utf8_tail_is_text_but_binary_noise_and_empty_are_handled() {
    assert_eq!(media(b"caf\xC3"), "text/plain");
    assert_eq!(media(b""), "text/plain");
    assert_eq!(media(b"abc\0def"), OCTET_STREAM);
    assert_eq!(media(b"\xC3\x28 broken"), OCTET_STREAM);
    assert_eq!(media(b"MZ not a program"), "text/plain");
    assert_eq!(media(&[0x00, 0x01, 0x02, 0x03]), OCTET_STREAM);
    assert_eq!(detect(&[0x80, 0x81]).family, FileFamily::Unknown);
}

#[test]
fn only_the_first_64_kib_are_read() {
    let mut head = vec![b'a'; MAX_HEAD_BYTES];
    head.extend(b"\0\0\0");
    assert_eq!(media(&head), "text/plain");
    let mut late = vec![b' '; MAX_HEAD_BYTES];
    late.extend(zip(&[("AndroidManifest.xml", b"")]));
    assert_eq!(media(&late), "text/plain");
}

#[test]
fn a_pdf_named_exe_is_an_executable_and_a_declared_type_cannot_hide_it() {
    let mut pe = vec![0u8; 0x100];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3C] = 0x80;
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    let (media_type, extension) = reconcile(detect(&pe), Some("application/pdf"), Some("pdf"));
    assert_eq!(media_type, "application/vnd.microsoft.portable-executable");
    assert_eq!(extension, "exe");
}

#[test]
fn reconcile_keeps_agreeing_declarations_and_refines_text() {
    let pdf = detect(b"%PDF-1.4");
    assert_eq!(
        reconcile(pdf, Some("application/pdf"), Some(".PDF")),
        ("application/pdf", "pdf".into())
    );
    assert_eq!(
        reconcile(pdf, None, None),
        ("application/pdf", "pdf".into())
    );
    assert_eq!(
        reconcile(pdf, Some("text/plain"), Some("txt")).0,
        "application/pdf"
    );
    let text = detect(b"a,b\n1,2\n");
    assert_eq!(
        reconcile(text, Some("text/csv"), Some("csv")),
        ("text/csv", "csv".into())
    );
    assert_eq!(
        reconcile(text, None, Some("md")),
        ("text/markdown", "md".into())
    );
    assert_eq!(
        reconcile(text, Some("text/plain; charset=utf-8"), Some("log")).0,
        "text/x-log"
    );
    assert_eq!(
        reconcile(text, Some("text/markdown"), None).0,
        "text/markdown"
    );
    assert_eq!(
        reconcile(text, Some("text/markdown"), Some("csv")).0,
        "text/plain"
    );
    assert_eq!(
        reconcile(text, Some("application/pdf"), Some("csv")).0,
        "text/plain"
    );
    assert_eq!(
        reconcile(text, None, Some("yaml")),
        ("text/plain", "yaml".into())
    );
    assert_eq!(
        reconcile(text, None, Some("exe")),
        ("text/plain", "txt".into())
    );
}

#[test]
fn a_script_extension_on_text_makes_it_a_script_and_junk_extensions_are_dropped() {
    let text = detect(b"echo hi\n");
    assert_eq!(
        reconcile(text, Some("text/plain"), Some("bat")),
        ("application/x-bat", "bat".into())
    );
    assert_eq!(reconcile(text, None, Some("PS1")).0, "text/x-powershell");
    assert_eq!(reconcile(text, None, Some("js")).0, "text/javascript");
    let blob = detect(&[0, 1, 2, 3]);
    assert_eq!(
        reconcile(blob, None, Some("dat")),
        (OCTET_STREAM, String::new())
    );
    let zip = detect(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    assert_eq!(
        reconcile(zip, None, Some("../x\0")),
        ("application/zip", "zip".into())
    );
    assert_eq!(
        reconcile(zip, None, Some("")),
        ("application/zip", "zip".into())
    );
    assert_eq!(reconcile(zip, None, Some("gz")).1, "zip");
}
