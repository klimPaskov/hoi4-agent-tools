//! Ported from the format, path and diff cases of `tests/unit/localisation-write.test.ts`. The
//! plan itself is checked there against the built engine.

use super::diff::document_diff;
use super::format::*;
use super::plan::normalize_path;

const BOM: &str = "\u{feff}";

fn bom(text: &str) -> Vec<u8> {
    format!("{BOM}{text}").into_bytes()
}

fn broken(content: &str) -> BrokenLine {
    match classify_line(content) {
        LineKind::Broken(line) => line,
        other => panic!("expected a broken line, got {other:?}"),
    }
}

#[test]
fn reads_entries_headers_and_comments() {
    let LineKind::Entry(entry) = classify_line(" a.b-c:0 \"Text\" # note") else { panic!("expected an entry") };
    assert_eq!((entry.key.as_str(), entry.version.as_str(), entry.value.as_str(), entry.tail.as_str()), ("a.b-c", "0", "Text", " # note"));
    assert!(matches!(classify_line(" k: \"He said \"hi\" now\""), LineKind::Entry(_)));
    assert_eq!(classify_line("l_english:"), LineKind::Header("english".to_owned()));
    assert_eq!(classify_line("  # comment"), LineKind::Blank);
    broken(" k: \"open");
    assert_eq!(escape_text("Say \"no\" and \\\"yes\\\" and \\n"), "Say \\\"no\\\" and \\\"yes\\\" and \\n");
}

#[test]
fn repairs_only_an_unambiguous_quote() {
    assert_eq!(repair_value(&broken(" k: \"Open text  # note"), Some(" next: \"x\"")), Ok(" k: \"Open text\"  # note".to_owned()));
    assert_eq!(repair_value(&broken(" k: \u{201c}Hello\u{201d}"), None), Ok(" k: \"Hello\"".to_owned()));
    assert_eq!(repair_value(&broken(" k: \"Hello\u{201d}  "), None), Ok(" k: \"Hello\"  ".to_owned()));
    assert!(repair_value(&broken(" k: \"first part"), Some("second part of the same value\"")).is_err());
    assert!(repair_value(&broken(" k: \"a \"b\" c"), None).is_err());
    assert!(repair_value(&broken(" k: no quotes"), None).is_err());
    assert!(repair_value(&broken(" k: \u{201c}a\u{201d} # \u{201c}b\u{201d}"), None).is_err());
}

#[test]
fn appends_under_the_right_header_and_keeps_the_newlines() {
    let mut document = new_document();
    append_entries(&mut document, "english", &[" a: \"A\"".to_owned()]);
    assert_eq!(encode(&document), bom("l_english:\n a: \"A\"\n"));

    let mut document = decode(&bom("l_english:\r\n a: \"A\"")).expect("utf-8");
    let lines = append_entries(&mut document, "english", &[" b: \"B\"".to_owned(), " c: \"C\"".to_owned()]);
    assert_eq!(lines, vec![3, 4]);
    assert_eq!(encode(&document), bom("l_english:\r\n a: \"A\"\r\n b: \"B\"\r\n c: \"C\""));

    let mut document = decode(&bom("l_english:\n a: \"A\"\nl_german:\n a: \"AA\"\n")).expect("utf-8");
    append_entries(&mut document, "english", &[" b: \"B\"".to_owned()]);
    assert_eq!(encode(&document), bom("l_english:\n a: \"A\"\n b: \"B\"\nl_german:\n a: \"AA\"\n"));
}

#[test]
fn refuses_paths_outside_localisation() {
    for path in ["events/x.yml", "localisation/../events/x.yml", "../game/localisation/x.yml", "/etc/passwd", "C:\\x.yml", "localisation/a./x.yml"] {
        assert_eq!(normalize_path(path, "file").expect_err(path).code, "LOCALISATION_PATH_INVALID");
    }
    assert_eq!(normalize_path("localisation\\english\\a_l_english.yml", "file").expect("inside"), "localisation/english/a_l_english.yml");
}

#[test]
fn diffs_a_change_and_cuts_a_long_one() {
    let mut document = decode(b"l_english:\n a: \"A\"\n b: \"B\"\n c: \"C\"\n d: \"D\"\n").expect("utf-8");
    document.target = LocEncoding::Utf8Bom;
    document.lines[3].content = " c: \"CC\"".to_owned();
    let (diff, truncated) = document_diff(&document, "localisation/english/x_l_english.yml", 5000);
    assert!(!truncated);
    assert!(diff.contains("+[BOM]l_english:") && diff.contains("- c: \"C\"") && diff.contains("+ c: \"CC\""));

    let mut document = new_document();
    let lines: Vec<String> = (0..500).map(|index| format!(" key_{index}: \"Text {index}\"")).collect();
    append_entries(&mut document, "english", &lines);
    let (diff, truncated) = document_diff(&document, "localisation/english/n_l_english.yml", 1000);
    assert!(truncated && diff.len() < 1300 && diff.contains("diff truncated"));
}
