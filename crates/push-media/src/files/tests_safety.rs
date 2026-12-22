use super::{
    Decision, DenyReason, Detected, FileFamily, FilePolicy, PolicyMode, detect, download_file_name,
    reconcile, stored_extension,
};

fn media(head: &[u8]) -> &'static str {
    detect(head).media_type
}

fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

fn utf16be(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFE, 0xFF];
    bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    bytes
}

fn mp3_frame(second: u8, third: u8, length: usize) -> Vec<u8> {
    let mut frame = vec![0xFF, second, third, 0x00];
    frame.resize(length, 0);
    frame
}

#[test]
fn text_launcher_extensions_make_text_a_script_that_is_always_denied() {
    let text = detect(b"anything at all\n");
    let always_deny = ["scripts".to_owned()];
    let policy = FilePolicy::parse(PolicyMode::Any, &[], &[], &always_deny).unwrap();
    for extension in [
        "hta", "wsf", "wsh", "jse", "vbe", "sct", "psm1", "reg", "url", "scf", "inf", "py", "pyw",
        "command", "desktop", "lnk", "webloc", "vbs", "ps1", "bat", "js", "sh",
    ] {
        let (media_type, kept) = reconcile(text, None, Some(extension));
        assert_eq!(kept, extension, "{extension}");
        let detected = Detected::of(media_type);
        assert_eq!(detected.family, FileFamily::Script, "{extension}");
        assert_eq!(
            policy.decide(&detected),
            Decision::Deny(DenyReason::AlwaysDenied),
            "{extension}"
        );
    }
}

#[test]
fn text_keeps_only_safe_extensions() {
    let text = detect(b"key: value\n");
    for safe in [
        "txt", "yaml", "yml", "ini", "toml", "conf", "csv", "md", "log", "json", "xml",
    ] {
        assert_eq!(reconcile(text, None, Some(safe)).1, safe, "{safe}");
    }
    for risky in [
        "html", "htm", "xhtml", "xht", "shtml", "mht", "mhtml", "svg", "exe", "xslt", "xyz", "docm",
    ] {
        assert_eq!(
            reconcile(text, None, Some(risky)),
            ("text/plain", "txt".into()),
            "{risky}"
        );
    }
}

#[test]
fn markup_preambles_do_not_hide_html() {
    let cases: [&[u8]; 6] = [
        b"<!-- note --><script>alert(1)</script>",
        b"\xEF\xBB\xBF  \n<!-- x -->\n<p>hi",
        b"<!DOCTYPE foo><p>hi",
        b"<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><body/></html>",
        b"<!-- <?xml version=\"1.0\"?> --><svg/>",
        b"<!-- unfinished",
    ];
    for head in cases {
        let detected = detect(head);
        assert_eq!(
            detected.family,
            FileFamily::Markup,
            "{:?}",
            String::from_utf8_lossy(head)
        );
    }
    assert_eq!(media(b"<!DOCTYPE svg PUBLIC \"-\"><svg/>"), "image/svg+xml");
    assert_eq!(media(b"<!-- a --><script>x</script>"), "text/html");
}

#[test]
fn utf16_text_with_a_byte_order_mark_is_text_not_audio() {
    assert_eq!(media(&utf16le("hello\r\nworld")), "text/plain");
    assert_eq!(media(&utf16be("hello")), "text/plain");
    assert_eq!(media(&utf16le("<html><body>x</body></html>")), "text/html");
    assert_eq!(media(&utf16be("<!-- c --><script>x</script>")), "text/html");
    assert_eq!(media(&utf16le("{\"a\": 1}")), "application/json");
    assert_eq!(media(&utf16le("<svg/>")), "image/svg+xml");
    assert_eq!(media(&utf16le("caf\u{e9} \u{1F600}")), "text/plain");
    assert_eq!(media(&[0xFF, 0xFE]), "text/plain");
    let mut odd = utf16le("abc");
    odd.push(b'd');
    assert_eq!(media(&odd), "text/plain", "a cut code unit is ignored");
    let mut cut_pair = utf16le("ab");
    cut_pair.extend([0x3D, 0xD8]);
    assert_eq!(
        media(&cut_pair),
        "text/plain",
        "a high surrogate cut at the end is fine"
    );
}

#[test]
fn bad_utf16_is_not_text() {
    let mut lone = utf16le("ab");
    lone.extend([0x3D, 0xD8]);
    lone.extend(utf16le("cd")[2..].iter());
    assert_eq!(
        media(&lone),
        "application/octet-stream",
        "a lone surrogate inside"
    );
    assert_eq!(media(&utf16le("a\u{0}b")), "application/octet-stream");
    assert_eq!(media(&utf16le("a\u{1}b")), "application/octet-stream");
}

#[test]
fn a_utf16_vbs_file_is_a_script_by_extension() {
    let (media_type, extension) = reconcile(detect(&utf16le("MsgBox 1\r\n")), None, Some("vbs"));
    assert_eq!(media_type, "text/vbscript");
    assert_eq!(extension, "vbs");
    let html = reconcile(detect(&utf16le("<html></html>")), None, Some("html"));
    assert_eq!(html.0, "text/html");
}

#[test]
fn a_real_mp3_is_still_detected() {
    let mut two_frames = mp3_frame(0xFB, 0x90, 417);
    two_frames.extend(mp3_frame(0xFB, 0x90, 417));
    assert_eq!(media(&two_frames), "audio/mpeg");
    assert_eq!(
        media(&mp3_frame(0xFB, 0x90, 100)),
        "audio/mpeg",
        "the next frame is past the head"
    );
    let mut padded = mp3_frame(0xFB, 0x92, 418);
    padded.extend(mp3_frame(0xFB, 0x90, 4));
    assert_eq!(media(&padded), "audio/mpeg");
    let mut mpeg2 = mp3_frame(0xF3, 0x90, 261);
    mpeg2.extend(mp3_frame(0xF3, 0x90, 261));
    assert_eq!(media(&mpeg2), "audio/mpeg");
    let mut layer2 = mp3_frame(0xFD, 0x80, 417);
    layer2.extend(mp3_frame(0xFD, 0x80, 4));
    assert_eq!(media(&layer2), "audio/mpeg");
    assert_ne!(
        media(&mp3_frame(0xFE, 0x10, 4)),
        "audio/mpeg",
        "second byte FE is refused"
    );
    let mut layer1 = mp3_frame(0xF7, 0x10, 68);
    layer1.extend(mp3_frame(0xF7, 0x10, 4));
    assert_eq!(media(&layer1), "audio/mpeg", "MPEG-2 layer I");
    let mut mpeg25 = mp3_frame(0xE3, 0x90, 522);
    mpeg25.extend(mp3_frame(0xE3, 0x90, 4));
    assert_eq!(media(&mpeg25), "audio/mpeg", "MPEG-2.5 layer III");
    assert_eq!(media(b"ID3\x04\0\0\0\0\0\x21TIT2"), "audio/mpeg");
    assert_ne!(media(b"ID3 report text"), "audio/mpeg");
    assert_ne!(
        media(b"ID3\x04\0\0\0\0\0\x80TIT2"),
        "audio/mpeg",
        "a size byte with the top bit set"
    );
}

#[test]
fn an_implausible_mp3_frame_header_is_refused() {
    let mut garbage_next = mp3_frame(0xFB, 0x90, 417);
    garbage_next.extend([0x12, 0x34, 0x56, 0x78]);
    assert_ne!(media(&garbage_next), "audio/mpeg");
    for (second, third) in [
        (0xFB, 0x00),
        (0xFB, 0xF0),
        (0xFB, 0x9C),
        (0xFE, 0x90),
        (0xFF, 0x90),
        (0xF9, 0x90),
        (0xE1, 0x90),
    ] {
        let head = mp3_frame(second, third, 100);
        assert_ne!(media(&head), "audio/mpeg", "{second:#x} {third:#x}");
    }
    assert_ne!(media(&[0xFF, 0xFE, 0x41, 0x00, 0x42, 0x00]), "audio/mpeg");
    assert_ne!(media(&[0xFF, 0xFB]), "audio/mpeg");
}

#[test]
fn the_download_name_always_ends_in_the_reconciled_extension() {
    assert_eq!(
        download_file_name("invoice.pdf.hta", "txt"),
        "invoice.pdf.hta.txt"
    );
    assert_eq!(download_file_name("report.PDF", "pdf"), "report.PDF");
    assert_eq!(download_file_name("photo", "pdf"), "photo.pdf");
    assert_eq!(download_file_name("a.jpeg", "jpeg"), "a.jpeg");
    assert_eq!(download_file_name("archive.tar.gz", "gz"), "archive.tar.gz");
    assert_eq!(download_file_name("../x/b.exe", "pdf"), "b.exe.pdf");
    assert_eq!(download_file_name("x.", "txt"), "x.txt");
    assert_eq!(download_file_name("", "txt"), "file.txt");
    assert_eq!(download_file_name("\u{202E}fdp.exe", "txt"), "fdp.exe.txt");
}

#[test]
fn an_unknown_type_downloads_as_bin_and_a_bad_extension_is_ignored() {
    assert_eq!(download_file_name("x.hta", ""), "x.hta.bin");
    assert_eq!(download_file_name("x.hta", "../x"), "x.hta.bin");
    assert_eq!(download_file_name("x", &"e".repeat(40)), "x.bin");
}

#[test]
fn a_long_download_name_keeps_the_extension_within_the_limit() {
    let name = download_file_name(&"é".repeat(300), "pdf");
    assert!(name.len() <= 255 && name.ends_with(".pdf"));
    assert_eq!(download_file_name(&name, "pdf"), name);
}

#[test]
fn a_stored_file_downloads_under_the_extension_that_fits_its_type() {
    assert_eq!(stored_extension("application/pdf", "report.PDF"), "pdf");
    assert_eq!(
        stored_extension("application/pdf", "invoice.pdf.hta"),
        "pdf"
    );
    assert_eq!(stored_extension("application/pdf", "report"), "pdf");
    assert_eq!(stored_extension("text/plain", "notes.toml"), "toml");
    assert_eq!(stored_extension("application/x-unknown", "a.hta"), "");
    let name = download_file_name("invoice.pdf.hta", &stored_extension("text/plain", "x.hta"));
    assert_eq!(name, "invoice.pdf.hta.txt");
}

mod properties {
    use super::{detect, download_file_name, reconcile};
    use crate::files::sanitize_file_name;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_download_name_is_clean_and_ends_in_the_extension(raw in any::<String>(), extension in ".{0,20}") {
            let name = download_file_name(&raw, &extension);
            prop_assert_eq!(sanitize_file_name(&name), name.clone());
            prop_assert!(name.len() <= 255);
            let usable = !extension.is_empty() && extension.len() <= 16 && extension.bytes().all(|b| b.is_ascii_alphanumeric());
            let expected = if usable { extension.to_ascii_lowercase() } else { "bin".to_owned() };
            let suffix = format!(".{}", expected);
            prop_assert!(name.to_ascii_lowercase().ends_with(&suffix));
        }

        #[test]
        fn utf16_input_never_panics(units in proptest::collection::vec(any::<u16>(), 0..64), little in any::<bool>()) {
            let mut bytes = if little { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
            bytes.extend(units.iter().flat_map(|u| if little { u.to_le_bytes() } else { u.to_be_bytes() }));
            let (media_type, _) = reconcile(detect(&bytes), None, Some("vbs"));
            prop_assert!(!media_type.is_empty());
        }
    }
}
