//! Macro-enabled Office files (`.docm`, `.xlsm`, `.pptm`): read and edited as
//! their plain formats, with every macro part kept byte for byte. The fixtures
//! were saved by real Office (`tests/fixtures/make-macro-fixtures.ps1`).
mod common;

use common::*;
use filecrew::{DoOpts, SeeOpts};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

const DOCM: &str = "tests/fixtures/report.docm";
const XLSM: &str = "tests/fixtures/book.xlsm";
const PPTM: &str = "tests/fixtures/deck.pptm";

#[test]
fn rebuild_without_changes_is_identical() {
    for f in [DOCM, XLSM, PPTM] {
        assert_rebuild_identical(f);
    }
}

#[test]
fn macro_files_read_like_their_plain_formats() {
    for (macro_file, plain) in
        [(DOCM, "tests/fixtures/report.docx"), (PPTM, "tests/fixtures/deck.pptx")]
    {
        let (a, b) = (see_full(macro_file.as_ref()), see_full(plain.as_ref()));
        // The header names the file; the body is the same document.
        assert_eq!(a[1..], b[1..], "{macro_file}");
    }
    let x = see_full(XLSM.as_ref()).join("\n");
    assert!(x.starts_with("book.xlsm xlsx 4 sheets"), "{x}");
    assert!(x.contains("macro sheet"), "{x}");
}

#[test]
fn edits_touch_one_part_and_keep_the_macro_content_type() {
    for (f, ops, part, ct) in [
        (DOCM, "replace p3 'Revenue grew 14%.'", "word/document.xml", "application/vnd.ms-word.document.macroEnabled.main+xml"),
        (XLSM, "set s1.B2 1250", "xl/worksheets/sheet1.xml", "application/vnd.ms-excel.sheet.macroEnabled.main+xml"),
        (PPTM, "replace sl1.sh2 'Acme Ltd'", "ppt/slides/slide1.xml", "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml"),
    ] {
        let e = edit(f, ops);
        let changed = e.changed_parts();
        assert!(changed.contains(part), "{f}: {changed:?}");
        // xlsx also drops the calc chain and flags the workbook to recalculate.
        assert!(changed.iter().all(|p| p == part || f == XLSM), "{f}: {changed:?}");
        assert!(!changed.iter().any(|p| p.contains("macro") || p.contains("vba")), "{f}: {changed:?}");
        e.assert_untouched_raw();
        let types = String::from_utf8(Edited::part(&e.after, "[Content_Types].xml").data.clone()).unwrap();
        assert!(types.contains(ct), "{f}: main content type changed");
    }
}

/// A copy of `fixture` with a `vbaProject.bin` part added the way Office
/// stores one (content type default, relationship from the main part is not
/// needed for this test: filecrew must not read it at all).
fn with_vba(fixture: &str, part: &str, payload: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opt = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for e in entries(&std::fs::read(fixture).unwrap()) {
        w.start_file(e.name.clone(), opt).unwrap();
        w.write_all(&e.data).unwrap();
    }
    w.start_file(part, opt).unwrap();
    w.write_all(payload).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(std::path::Path::new(fixture).file_name().unwrap());
    std::fs::write(&path, w.finish().unwrap().into_inner()).unwrap();
    (dir, path)
}

#[test]
fn a_vba_project_is_kept_byte_for_byte() {
    // Not valid XML, not valid anything: an edit must not open it.
    let payload: Vec<u8> = (0..20_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    for (f, part, ops) in [
        (DOCM, "word/vbaProject.bin", "replace p3 'x'; insert after p3 'y'"),
        (XLSM, "xl/vbaProject.bin", "set s1.B2 1; set s1.A9 'new'"),
        (PPTM, "ppt/vbaProject.bin", "replace sl1.sh1 'x'"),
    ] {
        let (_dir, path) = with_vba(f, part, &payload);
        let before = entries(&std::fs::read(&path).unwrap());
        filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap();
        let after = entries(&std::fs::read(&path).unwrap());
        let (b, a) = (Edited::part(&before, part), Edited::part(&after, part));
        assert!(a.raw == b.raw && a.data == payload, "{f}: {part} changed");
    }
}

#[test]
fn out_must_keep_the_extension() {
    for (f, out) in [(DOCM, "o.docx"), ("tests/fixtures/report.docx", "o.docm"), (XLSM, "o.xlsx"), (PPTM, "o.pptx")] {
        let (dir, path) = tmp_copy(f);
        let out = dir.path().join(out);
        let e = filecrew::run_do(&path, "set p1 x", &DoOpts { dry: false, out: Some(out.clone()) }).unwrap_err();
        assert_eq!(e.to_string(), "--out must have the same file type as the input");
        assert!(!out.exists());
    }
    // Same extension in another case is the same type.
    let (dir, path) = tmp_copy(DOCM);
    let out = dir.path().join("o.DOCM");
    filecrew::run_do(&path, "replace p3 'x'", &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
    assert!(out.exists());
}

#[test]
fn templates_and_slide_shows_stay_refused() {
    for f in ["a.dotx", "a.dotm", "a.xltx", "a.xltm", "a.potx", "a.potm", "a.ppsx", "a.ppsm"] {
        let e = filecrew::see(f.as_ref(), &SeeOpts::default()).unwrap_err().to_string();
        assert!(e.contains("is not supported yet"), "{f}: {e}");
    }
}
