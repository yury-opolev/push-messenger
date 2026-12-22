use super::{MAX_FILE_NAME_BYTES, sanitize_file_name as clean};

#[test]
fn an_ordinary_name_is_kept() {
    assert_eq!(clean("report.pdf"), "report.pdf");
    assert_eq!(
        clean("Quarterly report (final) v2.docx"),
        "Quarterly report (final) v2.docx"
    );
    assert_eq!(clean("日本語のファイル.txt"), "日本語のファイル.txt");
}

#[test]
fn it_is_normalised_to_nfc() {
    assert_eq!(clean("cafe\u{301}.txt"), "caf\u{e9}.txt");
    assert_eq!(clean("\u{212B}.txt"), "\u{c5}.txt");
}

#[test]
fn a_path_is_cut_to_its_last_component() {
    assert_eq!(clean("../../etc/passwd"), "passwd");
    assert_eq!(clean("C:\\fakepath\\report.pdf"), "report.pdf");
    assert_eq!(clean("a/b\\c/d.txt"), "d.txt");
    assert_eq!(clean("dir/"), "dir");
    assert_eq!(clean("/"), "file");
    assert_eq!(clean("..\\.."), "file");
}

#[test]
fn control_bidi_and_invisible_characters_are_removed() {
    assert_eq!(clean("a\u{0}b\tc\nd\re\u{7f}f\u{85}g.txt"), "abcdefg.txt");
    assert_eq!(clean("photo\u{202E}gpj.exe"), "photogpj.exe");
    assert_eq!(
        clean("\u{2066}x\u{2069}\u{200E}\u{200F}\u{061C}.txt"),
        "x.txt"
    );
    assert_eq!(clean("a\u{200B}\u{200D}\u{2060}\u{FEFF}\u{00AD}b"), "ab");
    assert_eq!(clean("a\u{2028}\u{2029}b"), "ab");
    assert_eq!(clean("a\u{E0041}\u{E007F}b"), "ab");
}

#[test]
fn reserved_characters_become_underscores_and_edges_are_trimmed() {
    assert_eq!(clean("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
    assert_eq!(clean("  spaced name.txt  "), "spaced name.txt");
    assert_eq!(clean("name.txt. . "), "name.txt");
    assert_eq!(clean(".hidden"), ".hidden");
}

#[test]
fn empty_dot_and_blank_names_become_file() {
    for raw in ["", " ", ".", "..", "...", "\u{202E}", "\u{0}\u{1}", " . "] {
        assert_eq!(clean(raw), "file", "{raw:?}");
    }
}

#[test]
fn windows_device_names_are_prefixed() {
    assert_eq!(clean("CON"), "_CON");
    assert_eq!(clean("nul.txt"), "_nul.txt");
    assert_eq!(clean("Com1.log"), "_Com1.log");
    assert_eq!(clean("lpt9"), "_lpt9");
    assert_eq!(clean("console.txt"), "console.txt");
    assert_eq!(clean("COM10"), "COM10");
}

#[test]
fn a_long_name_is_cut_on_a_character_boundary_and_keeps_its_extension() {
    let long = format!("{}.pdf", "é".repeat(300));
    let cleaned = clean(&long);
    assert!(cleaned.len() <= MAX_FILE_NAME_BYTES);
    assert!(cleaned.ends_with(".pdf"));
    assert!(cleaned.starts_with('é'));
    let no_extension = clean(&"日".repeat(200));
    assert!(no_extension.len() <= MAX_FILE_NAME_BYTES);
    assert!(no_extension.chars().all(|c| c == '日'));
    let long_extension = clean(&format!("a.{}", "x".repeat(400)));
    assert_eq!(long_extension.len(), MAX_FILE_NAME_BYTES);
    let exact = "a".repeat(MAX_FILE_NAME_BYTES);
    assert_eq!(clean(&exact), exact);
}

#[test]
fn trailing_dots_exposed_by_the_cut_are_trimmed() {
    let name = format!("{}.{}", "a".repeat(253), "b".repeat(10));
    let cleaned = clean(&name);
    assert!(cleaned.len() <= MAX_FILE_NAME_BYTES);
    assert!(!cleaned.ends_with('.'));
}

mod properties {
    use super::{MAX_FILE_NAME_BYTES, clean};
    use proptest::prelude::*;

    fn forbidden(c: char) -> bool {
        c.is_control() || "/\\<>:\"|?*\u{202E}".contains(c)
    }

    proptest! {
        #[test]
        fn the_result_is_always_safe_and_stable(raw in any::<String>()) {
            let cleaned = clean(&raw);
            prop_assert!(!cleaned.is_empty());
            prop_assert!(cleaned.len() <= MAX_FILE_NAME_BYTES);
            prop_assert!(!cleaned.chars().any(forbidden));
            prop_assert!(cleaned != "." && cleaned != "..");
            prop_assert_eq!(clean(&cleaned), cleaned);
        }
    }
}
