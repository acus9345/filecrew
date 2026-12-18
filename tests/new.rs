//! `filecrew new`: blank files, filled in one call, never overwriting.
mod common;

use common::*;
use filecrew::{DEFAULT_BUDGET, new_file};
use std::path::Path;

const ALL: [&str; 6] = ["docx", "xlsx", "pptx", "odt", "ods", "odp"];

fn new(path: &Path, ops: Option<&str>) -> anyhow::Result<String> {
    new_file(path, ops, DEFAULT_BUDGET)
}

#[test]
fn a_blank_file_of_each_type_opens_and_lists_what_to_fill() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ALL {
        let path = dir.path().join(format!("a.{ext}"));
        let reply = new(&path, None).unwrap();
        let want = match ext {
            "docx" | "odt" => format!("created a.{ext}\na.{ext} {ext} 1 paragraph, 0 tables, 0 images, 1 empty hidden"),
            "xlsx" | "ods" => format!("created a.{ext}\na.{ext} {ext} 1 sheet\ns1 \"Sheet1\" empty"),
            "pptx" => "created a.pptx\na.pptx pptx 1 slide\nsl1\n  sh1 title\n  sh2 subTitle".to_string(),
            _ => "created a.odp\na.odp odp 1 slide\nsl1\n  sh1 title\n  sh2 subtitle".to_string(),
        };
        assert_eq!(reply, want);
        // A rebuild with no change keeps every entry: the file is a sound package.
        assert_rebuild_identical(path.to_str().unwrap());
    }
}

#[test]
fn ops_fill_the_new_file_in_the_same_call() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ["docx", "odt"] {
        let path = dir.path().join(format!("r.{ext}"));
        let plain = if ext == "docx" { "normal" } else { "standard" };
        let ops = format!(
            "insert before p1 'Annual report' Title; insert before p1 'Summary' h1; insert before p1 'Revenue grew 14%.' {plain}; replace p1 'The end.'"
        );
        let reply = new(&path, Some(&ops)).unwrap();
        assert!(reply.ends_with(&format!("created r.{ext}")), "{reply}");
        assert_eq!(
            see_full(&path)[1..],
            ["p1 title \"Annual report\"", "p2 h1 \"Summary\"", "p3 \"Revenue grew 14%.\"", "p4 \"The end.\""]
        );
    }
    for ext in ["xlsx", "ods"] {
        let path = dir.path().join(format!("b.{ext}"));
        new(&path, Some("set s1.A1 'Region'; set s1.B1 'Q1'; set s1.A2 'North'; set s1.B2 1200; set s1.B3 =SUM(B2:B2)")).unwrap();
        let see = see_full(&path).join("\n");
        assert!(see.contains("A1 Region|Q1\nA2 North|1200\nB3 =SUM(B2:B2)"), "{see}");
    }
    for ext in ["pptx", "odp"] {
        let path = dir.path().join(format!("d.{ext}"));
        let reply = new(&path, Some("replace sl1.sh1 'Q3 review'; replace sl1.sh2 'Acme Ltd'")).unwrap();
        assert_eq!(reply, format!("~ sl1.sh1 \"Q3 review\"\n~ sl1.sh2 \"Acme Ltd\"\ncreated d.{ext}"));
        assert_eq!(see_full(&path)[1], "sl1 \"Q3 review\"");
    }
}

#[test]
fn new_never_overwrites_and_a_failed_op_makes_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.docx");
    new(&path, None).unwrap();
    let before = std::fs::read(&path).unwrap();
    let e = new(&path, Some("replace p1 'x'")).unwrap_err().to_string();
    assert!(e.contains("a.docx already exists") && e.contains("never overwrites"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let path = dir.path().join("b.docx");
    let e = format!("{:#}", new(&path, Some("replace p1 'x'; replace p9 'y'")).unwrap_err());
    assert!(e.contains("no p9"), "{e}");
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn only_plain_document_types_can_be_created() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.pdf", "a.docm", "a.xlsm", "a.pptm"] {
        let e = new(&dir.path().join(name), None).unwrap_err().to_string();
        assert!(e.contains("can't create") && e.contains(".docx, .xlsx, .pptx, .odt, .ods and .odp"), "{name}: {e}");
    }
    let e = new(&dir.path().join("a.txt"), None).unwrap_err().to_string();
    assert!(e.contains("unsupported file type"), "{e}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The blank files were saved by apps on one machine. Nothing of that
/// machine or its user may be left in them: no author, no folder path, no
/// thumbnail, no regional language, no timestamps of their making.
#[test]
fn blank_files_carry_no_trace_of_the_machine_that_made_them() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ALL {
        let path = dir.path().join(format!("a.{ext}"));
        new(&path, None).unwrap();
        for e in entries(&std::fs::read(&path).unwrap()) {
            assert!(!e.name.to_lowercase().contains("thumbnail"), "{ext}: {}", e.name);
            let text = String::from_utf8_lossy(&e.data);
            for bad in ["Users\\", "Users/", "C:\\", "file:///", "absPath", "zh-TW", "zh-HK", "lastModifiedBy>", "dc:creator>", "initial-creator>"] {
                assert!(!text.contains(bad), "{ext}: {} contains {bad}", e.name);
            }
        }
    }
}

#[test]
fn a_new_file_is_stamped_with_the_time_it_was_made() {
    let dir = tempfile::tempdir().unwrap();
    let year = |text: &str, tag: &str| -> u32 {
        let at = text.find(tag).unwrap_or_else(|| panic!("no {tag} in {text}"));
        text[at..].split('>').nth(1).unwrap()[..4].parse().unwrap()
    };
    let path = dir.path().join("a.xlsx");
    new(&path, None).unwrap();
    let all = entries(&std::fs::read(&path).unwrap());
    let core = String::from_utf8(Edited::part(&all, "docProps/core.xml").data.clone()).unwrap();
    assert!(year(&core, "<dcterms:created") >= 2026, "{core}");
    let path = dir.path().join("a.ods");
    new(&path, None).unwrap();
    let all = entries(&std::fs::read(&path).unwrap());
    let meta = String::from_utf8(Edited::part(&all, "meta.xml").data.clone()).unwrap();
    assert!(year(&meta, "<meta:creation-date") >= 2026 && meta.contains("<meta:generator>filecrew/"), "{meta}");
    // ODF: the mimetype entry is still first and stored, as readers require.
    assert_eq!(all[0].name, "mimetype");
    assert_eq!(all[0].raw, all[0].data);
}

#[test]
fn insert_takes_a_style_in_existing_documents_too() {
    let e = edit("tests/fixtures/report.docx", "insert after p3 'Outlook' h2; insert after p3 'Plain line' Normal");
    let (_, added) = e.see_diff();
    assert!(added.contains(&"p4 h2 \"Outlook\"".to_string()) && added.contains(&"p5 \"Plain line\"".to_string()), "{added:?}");
    assert_eq!(e.changed_parts(), set(&["word/document.xml"]));
    e.assert_untouched_raw();
    assert_unchanged_on_error("tests/fixtures/report.docx", "insert after p3 'x' NoSuchStyle", "no paragraph style 'NoSuchStyle'");
    assert_unchanged_on_error("tests/fixtures/report.docx", "insert after p3 'x' h2 extra", "usage: insert [before|after] <ref> 'text' [Style]");

    let e = edit("tests/fixtures/report.odt", "insert after p3 'Outlook' h2");
    let (_, added) = e.see_diff();
    assert!(added.contains(&"p4 h2 \"Outlook\"".to_string()), "{added:?}");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    assert_unchanged_on_error("tests/fixtures/report.odt", "insert after p3 'x' NoSuchStyle", "no paragraph style 'NoSuchStyle'");
}
