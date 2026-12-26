//! Round-trip tests for .odt and .ods on files saved by real LibreOffice
//! (`tests/fixtures/make-lo-fixtures.ps1`, built by `lo-odf.py`) and by Word
//! and Excel (`make-fixtures.ps1 -Only odf-ms`).
//!
//! Each test edits a copy, saves it, reopens it and checks that:
//! - every ZIP entry not meant to change is byte-identical (compressed bytes
//!   and decompressed XML), in the same order, and `mimetype` stays first
//!   and stored;
//! - inside `content.xml`, the bytes that differ sit inside the one element
//!   the op targeted (when no formula can be affected);
//! - `see --full` of the result differs from the original only where expected.
//!
//! The ignored tests need LibreOffice: `cargo test --test odf -- --ignored`.

mod common;

use common::{Edited, assert_rebuild_identical, assert_unchanged_on_error, edit, entries, set, tmp_copy};
use filecrew::pkg::{Changes, Package};
use filecrew::xml::Doc;
use filecrew::{DoOpts, SeeOpts};
use std::io::Write;
use std::path::{Path, PathBuf};

const ODT: &str = "tests/fixtures/report.odt";
const ODS: &str = "tests/fixtures/book.ods";
const ODT_WORD: &str = "tests/fixtures/report-word.odt";
const ODS_EXCEL: &str = "tests/fixtures/book-excel.ods";
const CONTENT: &str = "content.xml";

fn content(parts: &[common::Entry]) -> String {
    String::from_utf8(Edited::part(parts, CONTENT).data.clone()).unwrap()
}

fn focus(path: &Path, r: &str) -> String {
    filecrew::see(path, &SeeOpts { focus: Some(r.into()), ..Default::default() }).unwrap()
}

fn run(path: &Path, ops: &str) -> String {
    filecrew::run_do(path, ops, &DoOpts { dry: false, out: None }).unwrap()
}

// ---------- synthetic packages ----------

const NS: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:number="urn:oasis:names:tc:opendocument:xmlns:datastyle:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:calcext="urn:org:documentfoundation:names:experimental:calc:xmlns:calcext:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/""#;
const MIME_TEXT: &str = "application/vnd.oasis.opendocument.text";
const MIME_SHEET: &str = "application/vnd.oasis.opendocument.spreadsheet";

fn zip_with(mime: &str, manifest: &str, content: &str) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    w.start_file("mimetype", stored).unwrap();
    w.write_all(mime.as_bytes()).unwrap();
    w.start_file("META-INF/manifest.xml", deflated).unwrap();
    w.write_all(manifest.as_bytes()).unwrap();
    w.start_file("content.xml", deflated).unwrap();
    w.write_all(content.as_bytes()).unwrap();
    w.finish().unwrap().into_inner()
}

fn manifest(mime: &str, extra: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>{extra}</manifest:manifest>"#
    )
}

/// A package file in a temp folder: `body` goes inside `office:text` or `office:spreadsheet`.
fn synth(name: &str, mime: &str, body: &str, extra_manifest: &str) -> (tempfile::TempDir, PathBuf) {
    let kind = if mime == MIME_SHEET { "spreadsheet" } else { "text" };
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {NS} office:version="1.3"><office:body><office:{kind}>{body}</office:{kind}></office:body></office:document-content>"#
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, zip_with(mime, &manifest(mime, extra_manifest), &xml)).unwrap();
    (dir, path)
}

fn synth_ods(body: &str) -> (tempfile::TempDir, PathBuf) {
    synth("t.ods", MIME_SHEET, body, "")
}

fn synth_odt(body: &str) -> (tempfile::TempDir, PathBuf) {
    synth("t.odt", MIME_TEXT, body, "")
}

fn str_cell(s: &str) -> String {
    format!(r#"<table:table-cell office:value-type="string"><text:p>{s}</text:p></table:table-cell>"#)
}

/// The cells of the row whose first cell reads `first`: (repeat count, value attribute or text).
fn row_cells(xml: &[u8], first: &str) -> Vec<(u32, String)> {
    let d = Doc::parse(xml).unwrap();
    for (i, n) in d.nodes.iter().enumerate() {
        if n.local() != "table-row" {
            continue;
        }
        let cells: Vec<usize> = d.children(i).collect();
        let text = |c: usize| d.children(c).find(|&k| d.node(k).local() == "p").map(|p| d.text(p)).unwrap_or_default();
        if cells.first().is_some_and(|&c| text(c) == first) {
            return cells
                .iter()
                .map(|&c| {
                    let n = d.node(c);
                    let rep = n.attr("number-columns-repeated").and_then(|v| v.parse().ok()).unwrap_or(1);
                    let v = n.attr("value").map(str::to_string).unwrap_or_else(|| text(c));
                    (rep, v)
                })
                .collect();
        }
    }
    panic!("no row starting with {first:?}");
}

// ---------- package ----------

#[test]
fn rebuild_without_changes_is_identical() {
    for f in [ODT, ODS, ODT_WORD, ODS_EXCEL] {
        assert_rebuild_identical(f);
    }
}

#[test]
fn mimetype_stays_first_stored_and_raw_identical() {
    for (fixture, ops) in [(ODT, "replace p2 'x'"), (ODS, "set s1.B2 1"), (ODT_WORD, "replace p2 'x'"), (ODS_EXCEL, "set s1.B2 1")] {
        let e = edit(fixture, ops);
        assert_eq!(e.before[0].name, "mimetype", "{fixture}");
        assert_eq!(e.after[0].name, "mimetype", "{fixture}");
        assert!(e.after[0].raw == e.after[0].data, "{fixture}: mimetype got compressed");
        assert!(e.after[0].raw == e.before[0].raw, "{fixture}: mimetype bytes changed");
    }
}

#[test]
fn only_content_xml_changes_and_the_rest_is_raw() {
    for (fixture, ops) in [
        (ODT, "set t1.r2.c3 '41%'; replace p2 'Y'; insert p3 'Z'; delete p8; style p4 'Text body'"),
        (ODS, "set s1.B2 1250; set Data!B2 11; clear s1.D3"),
        (ODT_WORD, "set t1.r2.c3 '41%'"),
        (ODS_EXCEL, "set s1.B2 1250"),
    ] {
        let e = edit(fixture, ops);
        assert_eq!(e.changed_parts(), set(&["content.xml"]), "{fixture}");
        e.assert_untouched_raw();
        // The parts that carry styles, settings, the manifest and the picture are byte for byte as saved.
        for part in ["styles.xml", "settings.xml", "META-INF/manifest.xml", "meta.xml", "Thumbnails/thumbnail.png"] {
            if let Some(b) = e.before.iter().find(|x| x.name == part) {
                let a = Edited::part(&e.after, part);
                assert!(a.raw == b.raw && a.data == b.data, "{fixture}: {part} changed");
            }
        }
    }
}

#[test]
fn unsupported_kinds_of_file_are_refused() {
    // A template says so in its mimetype.
    let (_d, p) = synth("t.odt", "application/vnd.oasis.opendocument.text-template", "<text:p>x</text:p>", "");
    let e = filecrew::see(&p, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("templates"), "{e}");
    // So does a spreadsheet saved under a text name.
    let (_d, p) = synth("t.odt", MIME_SHEET, "<text:p>x</text:p>", "");
    assert!(filecrew::see(&p, &SeeOpts::default()).is_err());
    // Encrypted: the manifest holds encryption data.
    let enc = r#"<manifest:file-entry manifest:full-path="x" manifest:media-type="text/xml"><manifest:encryption-data manifest:checksum-type="SHA1" manifest:checksum="AA=="/></manifest:file-entry>"#;
    for (name, mime) in [("t.odt", MIME_TEXT), ("t.ods", MIME_SHEET)] {
        let (_d, p) = synth(name, mime, "<text:p>x</text:p>", enc);
        let e = filecrew::see(&p, &SeeOpts::default()).unwrap_err();
        assert!(e.to_string().contains("password-protected"), "{e}");
        let before = std::fs::read(&p).unwrap();
        let e = filecrew::run_do(&p, "replace p1 'y'", &DoOpts { dry: false, out: None }).unwrap_err();
        assert!(e.to_string().contains("password-protected"), "{e}");
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }
    // Not a package at all.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.ods");
    std::fs::write(&p, b"not a zip").unwrap();
    assert!(filecrew::see(&p, &SeeOpts::default()).is_err());
}

#[test]
fn odf_formats_are_listed_as_supported() {
    for ext in ["odt", "ods"] {
        assert!(filecrew::SUPPORTED.iter().any(|(e, _)| *e == ext), ".{ext} not listed");
    }
    // iWork is not: its format is not published.
    let e = filecrew::see(Path::new("deck.key"), &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("is not supported: the format is not published"), "{e}");
}

// ---------- odt: reading ----------

#[test]
fn odt_see_reads_structure() {
    let lines = common::see_full(Path::new(ODT));
    assert_eq!(lines[0], "report.odt odt 11 paragraphs, 1 table, 1 image");
    for want in [
        "p1 title \"Annual report\"",
        "p2 h1 \"Q3 results\"",
        "p3 \"Revenue grew 12% in Q3, led by North.\"",
        "p4 \"See the full report for details.\"",
        "p5 li \"First point\"",
        "p6 li \"Second point\"",
        "p7 \"Note with   spaces\"",
        "t1 table 4x3",
        "  r1 Region|Q2|Q3",
        "  r2 North|35%|38%",
        "p9 \"Chart below.\"",
        "  img1 image \"Chart\" alt=\"Bar chart of Q3\"",
        "p10 h2 \"Outlook\"",
        "p11 \"We expect steady growth next year.\"",
    ] {
        assert!(lines.contains(&want.to_string()), "missing {want:?} in {lines:#?}");
    }
    // The comment, footnote, header and footer are not body paragraphs.
    assert!(!lines.iter().any(|l| l.contains("Check the North") || l.contains("Based on current") || l.contains("Acme Corp")));
    let p3 = focus(Path::new(ODT), "p3");
    assert!(p3.contains("runs \"Revenue grew \" \"12%\"[b] \" in Q3, led by \" \"North\"[i] \".\""), "{p3}");
    let p4 = focus(Path::new(ODT), "p4");
    assert!(p4.contains("\"full report\"[link"), "{p4}");
    assert_eq!(focus(Path::new(ODT), "t1.r2.c3"), "t1.r2.c3 \"38%\"");
    let img = focus(Path::new(ODT), "img1");
    assert!(img.starts_with("img1 image \"Chart\" alt=\"Bar chart of Q3\" in p9 1.25x0.63in"), "{img}");
}

#[test]
fn odt_made_by_word_reads_and_edits() {
    let lines = common::see_full(Path::new(ODT_WORD));
    assert!(lines[0].starts_with("report-word.odt odt "), "{lines:?}");
    for want in [
        "p2 h1 \"Q3 results\"",
        "p3 \"Revenue grew 12% in Q3, led by North.\"",
        "p4 li \"First point\"",
        "t1 table 4x3",
        "  r2 North|35%|38%",
    ] {
        assert!(lines.contains(&want.to_string()), "missing {want:?} in {lines:#?}");
    }
    assert!(lines.iter().any(|l| l.contains("img1 image") && l.contains("Bar chart of Q3")), "{lines:#?}");
    let e = edit(ODT_WORD, "set t1.r2.c3 '41%'; sub p3 'grew 12%' 'grew 14%'");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    e.assert_untouched_raw();
    assert!(e.see_after.contains(&"  r2 North|35%|41%".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"p3 \"Revenue grew 14% in Q3, led by North.\"".to_string()), "{:?}", e.see_after);
    let (_d, path) = tmp_copy(ODT_WORD);
    run(&path, "sub p3 'grew 12%' 'grew 14%'");
    assert!(focus(&path, "p3").contains("\"14%\"[b]"));
}

// ---------- odt: editing ----------

#[test]
fn odt_set_table_cell() {
    let e = edit(ODT, "set t1.r2.c3 '41%'");
    assert_eq!(e.reply, "~ t1.r2.c3 \"41%\"\nsaved report.odt");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "table-cell");
    assert_eq!(e.see_diff(), (vec!["  r2 North|35%|38%".into()], vec!["  r2 North|35%|41%".into()]));
}

#[test]
fn odt_replace_heading_keeps_style() {
    let e = edit(ODT, "replace p2 'Q3 results (final)'");
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "h");
    assert_eq!(
        e.see_diff(),
        (vec!["p2 h1 \"Q3 results\"".into()], vec!["p2 h1 \"Q3 results (final)\"".into()])
    );
}

#[test]
fn odt_replace_paragraph_with_formatting_and_a_comment() {
    // p3 has a bold run, an italic run and a comment anchored on "North".
    let e = edit(ODT, "replace p3 'All new text.'");
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "p");
    assert!(e.see_after.contains(&"p3 \"All new text.\"".to_string()), "{:?}", e.see_after);
    let xml = content(&e.after);
    assert!(xml.contains("Check the North figure"), "the comment was lost");
    assert!(xml.contains("office:annotation-end"), "the comment's end mark was lost");
}

#[test]
fn odt_sub_across_spans_keeps_run_formatting() {
    let e = edit(ODT, "sub p3 'grew 12%' 'grew 14%'");
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "p");
    e.assert_confined(CONTENT, "span");
    assert_eq!(e.reply, "~ p3 \"Revenue grew 14% in Q3, led by North.\"\nsaved report.odt");
    let (_d, path) = tmp_copy(ODT);
    run(&path, "sub p3 'grew 12%' 'grew 14%'");
    let f = focus(&path, "p3");
    assert!(f.contains("\"14%\"[b]"), "bold run lost: {f}");
    assert!(f.contains("\"North\"[i]"), "italic run lost: {f}");
}

#[test]
fn odt_sub_everywhere() {
    let e = edit(ODT, "sub * 'North' 'Northeast'");
    e.assert_untouched_raw();
    assert!(e.reply.contains("~ p3 ") && e.reply.contains("~ t1.r2.c1 \"Northeast\""), "{}", e.reply);
    // The comment keeps its own wording: it is not body text.
    assert!(content(&e.after).contains("Check the North figure"));
}

#[test]
fn odt_stacked_subs_report_the_paragraph_once() {
    let e = edit(ODT, "sub p3 'grew' 'rose'; sub p3 'North' 'NE'");
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "p");
    assert_eq!(e.reply, "~ p3 \"Revenue rose 12% in Q3, led by NE.\"\nsaved report.odt");
}

#[test]
fn odt_spaces_round_trip() {
    // "a   b" is one space plus text:s c=2; it reads back exactly.
    let e = edit(ODT, "replace p7 'a   b  c'");
    assert!(e.see_after.contains(&"p7 \"a   b  c\"".to_string()), "{:?}", e.see_after);
    let xml = content(&e.after);
    assert!(xml.contains("a <text:s text:c=\"2\"/>b <text:s/>c"), "spaces not written as text:s");
    e.assert_confined(CONTENT, "p");
    // Leading and trailing spaces would be dropped as plain text: they become text:s.
    let e = edit(ODT, "replace p7 '  edge '");
    assert!(e.see_after.contains(&"p7 \"  edge \"".to_string()), "{:?}", e.see_after);
    assert!(content(&e.after).contains("<text:s text:c=\"2\"/>edge<text:s/>"));
    // sub across an existing text:s: three spaces become one.
    let e = edit(ODT, "sub p7 'with   spaces' 'with spaces'");
    assert!(e.see_after.contains(&"p7 \"Note with spaces\"".to_string()), "{:?}", e.see_after);
    e.assert_confined(CONTENT, "p");
    // And back: one space to three.
    let (_d, path) = tmp_copy(ODT);
    run(&path, "sub p7 'Note with' 'Note with  '");
    assert!(common::see_full(&path).contains(&"p7 \"Note with     spaces\"".to_string()));
    // Tabs and line breaks.
    let e = edit(ODT, "replace p8 'one\\ttwo\\nthree'");
    let xml = content(&e.after);
    assert!(xml.contains("one<text:tab/>two<text:line-break/>three"), "tab or break not written as an element");
}

#[test]
fn odt_insert_delete_and_list_items() {
    let e = edit(ODT, "insert after p6 'Third point'; delete p8; insert before p2 'Intro'");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    e.assert_untouched_raw();
    assert!(e.reply.contains("+ p8 \"Third point\""), "{}", e.reply);
    assert!(e.reply.contains("+ p2 \"Intro\""), "{}", e.reply);
    assert!(e.reply.contains("- p8"), "{}", e.reply);
    assert!(e.reply.contains("· refs after p2 shifted"), "{}", e.reply);
    for want in ["p2 h1 \"Intro\"", "p3 h1 \"Q3 results\"", "p8 li \"Third point\""] {
        assert!(e.see_after.contains(&want.to_string()), "missing {want:?} in {:?}", e.see_after);
    }
    assert!(!e.see_after.iter().any(|l| l.contains("Regional numbers")));
    // A new list item is a list item of its own, not a second paragraph in the old one.
    assert!(content(&e.after).contains("<text:list-item><text:p text:style-name=\"P4\">Third point</text:p></text:list-item>"));
    // Deleting the only paragraph of a list item removes the item; the last one removes the list.
    let e = edit(ODT, "delete p5; delete p6");
    assert!(!content(&e.after).contains("<text:list"), "the emptied list was left behind");
    // The default is after; a table can be an anchor too.
    let e = edit(ODT, "insert p11 'New closing line.'; insert before t1 'Before the table'");
    assert!(e.see_after.contains(&"p13 \"New closing line.\"".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"p9 \"Before the table\"".to_string()), "{:?}", e.see_after);
    // Delete a whole table.
    let e = edit(ODT, "delete t1");
    assert!(!e.see_after.iter().any(|l| l.contains("table 4x3") || l.contains("r2 North")), "{:?}", e.see_after);
    e.assert_untouched_raw();
}

#[test]
fn odt_style_changes_between_paragraph_styles() {
    let e = edit(ODT, "style p4 'Text body'; style p2 h2");
    e.assert_untouched_raw();
    assert!(e.reply.contains("~ p4 textbody") && e.reply.contains("~ p2 h2"), "{}", e.reply);
    assert!(e.see_after.contains(&"p4 textbody \"See the full report for details.\"".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"p2 h2 \"Q3 results\"".to_string()), "{:?}", e.see_after);
    let xml = content(&e.after);
    // The heading level follows the style, and direct formatting is carried over to a copy on the new parent.
    assert!(xml.contains("text:outline-level=\"2\""), "heading level not updated");
    assert!(xml.contains("style:parent-style-name=\"Text_20_body\""), "style copy missing");
    // One paragraph only.
    let e = edit(ODT, "style p4 'Text body'");
    // The style copy and the paragraph's start tag are the only changes.
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
}

#[test]
fn odt_refusals_change_nothing() {
    assert_unchanged_on_error(ODT, "replace p2 'x'; replace p999 'y'", "no p999");
    assert_unchanged_on_error(ODT, "replace p2 'x'; sub p2 'Q3' 'Q4'", "edit the same element");
    assert_unchanged_on_error(ODT, "sub p3 'nothing like this' 'x'", "no match");
    assert_unchanged_on_error(ODT, "sub p3 'Q3' 'Q3\\nfinal'", "use replace");
    assert_unchanged_on_error(ODT, "style p3 NoSuchStyle", "no paragraph style");
    // text:h <-> text:p conversion.
    assert_unchanged_on_error(ODT, "style p3 h2", "plain paragraph");
    assert_unchanged_on_error(ODT, "style p2 'Text body'", "is a heading");
    // The comment anchor and the footnote keep their paragraphs.
    assert_unchanged_on_error(ODT, "delete p3", "comment anchor");
    assert_unchanged_on_error(ODT, "delete p11", "footnote");
    assert_unchanged_on_error(ODT, "replace img1 'x'", "images are read-only");
    assert_unchanged_on_error(ODT, "set t1 'x'", "set a cell instead");
    assert_unchanged_on_error(ODT, "insert after t1.r2.c3 'x'", "insert goes before or after");
    assert_unchanged_on_error(ODT, "style t1 h1", "style takes a paragraph");
    assert_unchanged_on_error(ODT, "frobnicate p1", "unknown verb");
    // Word's title opens a new page style; deleting it would lose that.
    assert_unchanged_on_error(ODT_WORD, "delete p1", "new page style");
}

#[test]
fn odt_special_content_is_refused_not_damaged() {
    let body = concat!(
        "<text:tracked-changes><text:changed-region text:id=\"ct1\"><text:deletion><text:p>gone text</text:p></text:deletion></text:changed-region></text:tracked-changes>",
        "<text:p>Plain</text:p>",
        "<text:p>A<text:change-start text:change-id=\"ct1\"/>B<text:change-end text:change-id=\"ct1\"/>C</text:p>",
        "<text:p>Page <text:page-number>3</text:page-number> of text</text:p>",
        "<text:p text:style-name=\"P1\">Last</text:p>",
    );
    let (_d, path) = synth_odt(body);
    let lines = common::see_full(&path);
    // The deleted text lives in the change record, not in the body.
    assert_eq!(lines[0], "t.odt odt 4 paragraphs, 0 tables, 0 images");
    assert!(!lines.iter().any(|l| l.contains("gone text")), "{lines:?}");
    assert!(lines.contains(&"p3 \"Page 3 of text\"".to_string()), "{lines:?}");
    let before = std::fs::read(&path).unwrap();
    for (ops, msg) in [
        ("replace p2 'x'", "tracked changes"),
        ("sub p2 'B' 'x'", "tracked changes"),
        ("delete p2", "tracked changes"),
        ("replace p3 'x'", "field"),
        ("sub p3 '3 of' '4 of'", "no match"),
    ] {
        let e = filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap_err();
        assert!(format!("{e:#}").contains(msg), "{ops}: {e:#}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "{ops}");
    }
    // Text around the field can still be edited.
    run(&path, "sub p3 'of text' 'of words'");
    assert!(common::see_full(&path).contains(&"p3 \"Page 3 of words\"".to_string()));
}

#[test]
fn odt_dry_run_writes_nothing() {
    let (_dir, path) = tmp_copy(ODT);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "replace p2 'x'", &DoOpts { dry: true, out: None }).unwrap();
    assert!(r.ends_with("dry run: nothing saved"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

// ---------- ods: reading ----------

#[test]
fn ods_see_reads_values_formulas_and_formats() {
    let out = filecrew::see(Path::new(ODS), &SeeOpts { full: true, ..Default::default() }).unwrap();
    assert!(out.starts_with("book.ods ods 3 sheets\n"), "{out}");
    assert!(out.contains("s1 \"Sales\" A1:F12, merged A8:C8, 1 chart"), "{out}");
    assert!(out.contains("A1 Region|Q1|Q2|Total|Share|Updated"), "{out}");
    assert!(out.contains("A2 North|1200|1300|=SUM(B2:C2)→2500|=D2/SUM($D$2:$D$5)→35.1%|=DATE(2025,11,30)→2025-11-30"), "{out}");
    assert!(out.contains("A3 South|900|950|=SUM(B3:C3)→1850|=D3/SUM($D$2:$D$5)→26.0%|2025-12-01"), "{out}");
    assert!(out.contains("A8 Figures are unaudited"), "{out}");
    // Repeated cells and rows are expanded.
    assert!(out.contains("A10 Flat|5|5|5|5"), "{out}");
    assert!(out.contains("s2 \"Data\" A1:E4"), "{out}");
    assert!(out.contains("A1 Item|Qty|Price||Note with   spaces"), "{out}");
    assert!(out.contains("s3 \"Hidden\" hidden A1"), "{out}");
    let cell = focus(Path::new(ODS), "s1.E2");
    assert!(cell.starts_with("s1.E2 =D2/SUM($D$2:$D$5) 35.1% number raw 0.3511"), "{cell}");
    assert!(cell.contains("fmt percent(1)"), "{cell}");
    assert_eq!(focus(Path::new(ODS), "s1.B2"), "s1.B2 1200 number");
    assert_eq!(focus(Path::new(ODS), "Sales!A1"), "s1.A1 \"Region\" string");
    assert_eq!(focus(Path::new(ODS), "s1.B8"), "s1.B8 inside merged A8:C8");
    assert_eq!(focus(Path::new(ODS), "s1.H1"), "s1.H1 empty");
    let part = focus(Path::new(ODS), "s1.A2:C3");
    assert!(part.contains("A2 North|1200|1300") && part.contains("A3 South|900|950"), "{part}");
}

#[test]
fn ods_made_by_excel_reads_and_edits() {
    let lines = common::see_full(Path::new(ODS_EXCEL));
    assert_eq!(lines[0], "book-excel.ods ods 2 sheets");
    assert!(lines.iter().any(|l| l.starts_with("s1 \"Sales\"") && l.contains("merged A8:C8")), "{lines:#?}");
    assert!(lines.contains(&"A2 North|1200|1300|=SUM(B2:C2)→2500|=D2/SUM($D$2:$D$5)→35.1%".to_string()), "{lines:#?}");
    assert!(lines.contains(&"A3 Nut|25|0.1".to_string()), "{lines:#?}");
    let e = edit(ODS_EXCEL, "set s1.B2 1250");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    e.assert_untouched_raw();
    assert!(e.reply.starts_with("~ s1.B2 1250\n· formulas recalculate on open"), "{}", e.reply);
    assert!(e.see_after.contains(&"A2 North|1250|1300|=SUM(B2:C2)|=D2/SUM($D$2:$D$5)".to_string()), "{:?}", e.see_after);
    // A sheet nothing refers to keeps its values.
    let e = edit(ODS_EXCEL, "set Data!B2 11");
    assert_eq!(e.reply, "~ s2.B2 11\nsaved book-excel.ods");
    e.assert_confined(CONTENT, "table-cell");
}

// ---------- ods: editing ----------

#[test]
fn ods_set_number_in_place() {
    // Data has no formulas and nothing refers to it: the change is that one cell.
    let e = edit(ODS, "set Data!B2 11");
    assert_eq!(e.reply, "~ s2.B2 11\nsaved book.ods");
    assert_eq!(e.changed_parts(), set(&["content.xml"]));
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "table-cell");
    assert_eq!(e.see_diff(), (vec!["A2 Bolt|10|0.25".into()], vec!["A2 Bolt|11|0.25".into()]));
    // The value and the display text both changed; the style stays.
    let xml = content(&e.after);
    assert!(xml.contains("office:value=\"11\" calcext:value-type=\"float\"><text:p>11</text:p>"), "{xml}");
}

#[test]
fn ods_set_text_and_keep_the_cell_comment() {
    let e = edit(ODS, "set s1.B2 'n/a'");
    let xml = content(&e.after);
    // B2 has a comment: it stays, and the cell becomes a string.
    assert!(xml.contains("From the CRM export"), "the cell comment was lost");
    assert!(e.see_after.iter().any(|l| l.starts_with("A2 North|n/a|1300|")), "{:?}", e.see_after);
    assert_eq!(e.reply, "~ s1.B2 \"n/a\"\n· formulas recalculate on open\nsaved book.ods");
    // New text on a styled header cell keeps the style.
    let e = edit(ODS, "set s1.B1 'Qtr 1'");
    let xml = content(&e.after);
    assert!(xml.contains("table:style-name=\"ce1\" office:value-type=\"string\" calcext:value-type=\"string\"><text:p>Qtr 1</text:p>"), "{xml}");
    // Line breaks become paragraphs, spaces keep their count.
    let e = edit(ODS, "set Data!A2 'two\\nlines  here'");
    let xml = content(&e.after);
    assert!(xml.contains("<text:p>two</text:p><text:p>lines <text:s/>here</text:p>"), "{xml}");
    assert!(e.see_after.contains(&"A2 \"two\\nlines  here\"|10|0.25".to_string()), "{:?}", e.see_after);
}

#[test]
fn ods_percent_dates_and_booleans() {
    let e = edit(ODS, "set s1.E3 50%");
    assert!(e.reply.starts_with("~ s1.E3 50.0%"), "{}", e.reply);
    let xml = content(&e.after);
    assert!(xml.contains("office:value-type=\"percentage\" office:value=\"0.5\""), "{xml}");
    let e = edit(ODS, "set s1.F3 2026-01-15");
    assert!(e.reply.starts_with("~ s1.F3 2026-01-15"), "{}", e.reply);
    assert!(content(&e.after).contains("office:value-type=\"date\" office:date-value=\"2026-01-15\""));
    assert!(e.see_after.iter().any(|l| l.starts_with("A3 South|900|950|") && l.ends_with("|2026-01-15")), "{:?}", e.see_after);
    let e = edit(ODS, "set Data!D2 TRUE; set Data!D3 false");
    assert!(content(&e.after).contains("office:value-type=\"boolean\" office:boolean-value=\"true\""));
    assert!(e.see_after.contains(&"A2 Bolt|10|0.25|TRUE".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"A3 Nut|25|0.1|FALSE".to_string()), "{:?}", e.see_after);
}

#[test]
fn ods_a_new_date_or_percent_takes_the_format_of_the_cell_above() {
    for file in [ODS, ODS_EXCEL] {
        // F4 and E7 are plain General cells (absent, or in a repeated empty run).
        let e = edit(file, "set s1.F4 2025-12-05; set s1.E7 12%");
        let name = Path::new(file).file_name().unwrap().to_str().unwrap();
        assert_eq!(
            e.reply,
            format!(
                "+ s1.F4 2025-12-05
+ s1.E7 12.0%
· s1.F4 took the date format of s1.F3
· s1.E7 took the percent format of s1.E5
· formulas recalculate on open
saved {name}"
            ),
            "{file}"
        );
        assert_eq!(e.changed_parts(), set(&["content.xml"]), "{file}");
        e.assert_untouched_raw();
        let xml = content(&e.after);
        // Only the cell's style-name moved: ce3 is the date style, ce2 the percent one.
        let tag = |needle: &str| {
            let at = xml.find(needle).unwrap_or_else(|| panic!("{file}: no {needle}"));
            let start = xml[..at].rfind("<table:table-cell").unwrap();
            xml[start..start + xml[start..].find('>').unwrap()].to_string()
        };
        assert!(tag("office:date-value=\"2025-12-05\"").contains("table:style-name=\"ce3\""), "{file}: {xml}");
        assert!(tag("office:value=\"0.12\"").contains("table:style-name=\"ce2\""), "{file}: {xml}");
        // Read back: the date shows as a date, the percentage as a percentage.
        assert!(e.see_after.iter().any(|l| l.starts_with("A4 East|700|820|") && l.ends_with("|2025-12-05")), "{file}: {:?}", e.see_after);
        assert!(e.see_after.iter().any(|l| l == "E7 12.0%"), "{file}: {:?}", e.see_after);
    }
}

#[test]
fn ods_no_suitable_cell_above_keeps_the_refusal() {
    // Nothing date-like above in B, nothing percent-like above in F, no date above in E.
    assert_unchanged_on_error(ODS, "set s1.B9 2025-12-05", "isn't formatted as a date");
    assert_unchanged_on_error(ODS, "set s1.F9 41%", "isn't formatted as a percentage");
    assert_unchanged_on_error(ODS, "set s1.E9 2025-12-05", "isn't formatted as a date");
    assert_unchanged_on_error(ODS_EXCEL, "set s1.B9 2025-12-05", "isn't formatted as a date");
    assert_unchanged_on_error(ODS_EXCEL, "set s1.F9 41%", "isn't formatted as a percentage");
    // A cell with a format of its own keeps it: E3 is a percentage cell.
    assert_unchanged_on_error(ODS, "set s1.E3 2025-12-05", "isn't formatted as a date");
}

#[test]
fn ods_set_inside_repeated_cells() {
    // Row 10 is "Flat" and four 5s stored as one repeated cell.
    let before = row_cells(&Edited::part(&entries(&std::fs::read(ODS).unwrap()), CONTENT).data, "Flat");
    assert_eq!(before, vec![(1, "Flat".into()), (4, "5".into()), (1, String::new())]);
    for (cell, want) in [
        ("B10", vec![(1, "Flat"), (1, "9"), (3, "5"), (1, "")]),
        ("C10", vec![(1, "Flat"), (1, "5"), (1, "9"), (2, "5"), (1, "")]),
        ("D10", vec![(1, "Flat"), (2, "5"), (1, "9"), (1, "5"), (1, "")]),
        ("E10", vec![(1, "Flat"), (3, "5"), (1, "9"), (1, "")]),
    ] {
        let e = edit(ODS, &format!("set s1.{cell} 9"));
        let got = row_cells(&Edited::part(&e.after, CONTENT).data, "Flat");
        let want: Vec<(u32, String)> = want.into_iter().map(|(n, v)| (n, v.to_string())).collect();
        assert_eq!(got, want, "set {cell}");
        // The row still reads as one row of five cells.
        let col = (cell.as_bytes()[0] - b'A') as usize;
        let shown = e.see_after.iter().find(|l| l.starts_with("A10 Flat")).unwrap();
        assert_eq!(shown.split('|').nth(col).unwrap(), "9", "{shown}");
        e.assert_untouched_raw();
    }
    // Where nothing computes from it, the split is the only change, inside the one row.
    let e = edit(ODS, "set Data!D2 'x'");
    e.assert_confined(CONTENT, "table-row");
    let got = row_cells(&Edited::part(&e.after, CONTENT).data, "Bolt");
    assert_eq!(got, vec![(1, "Bolt".into()), (1, "10".into()), (1, "0.25".into()), (1, "x".into()), (1, String::new())]);
    // The first of a run of two, the last of a run of two.
    let e = edit(ODS, "set Data!E3 'y'");
    e.assert_confined(CONTENT, "table-row");
    let got = row_cells(&Edited::part(&e.after, CONTENT).data, "Nut");
    assert_eq!(got, vec![(1, "Nut".into()), (1, "25".into()), (1, "0.1".into()), (1, String::new()), (1, "y".into())]);
}

#[test]
fn ods_set_in_a_repeated_empty_row() {
    // Rows 6 and 7 are one element with number-rows-repeated="2".
    for (cell, row_text) in [("A6", "x"), ("C7", "y")] {
        let e = edit(ODS, &format!("set s1.{cell} '{row_text}'"));
        assert!(e.see_after.iter().any(|l| l.starts_with(&format!("{cell} {row_text}"))), "{:?}", e.see_after);
        // Everything else is still empty: rows 6 and 7 hold exactly one value.
        let lines: Vec<&String> = e.see_after.iter().filter(|l| l.starts_with("A6") || l.starts_with("A7") || l.starts_with("C7") || l.starts_with("C6")).collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let xml = Edited::part(&e.after, CONTENT).data.clone();
        let d = Doc::parse(&xml).unwrap();
        // Row numbering below the split is unchanged: "Figures are unaudited" is still row 8.
        let mut row = 1u32;
        let mut found = None;
        for (i, n) in d.nodes.iter().enumerate() {
            if n.local() == "table-row" && d.node(n.parent.unwrap()).attr("name") == Some("Sales") {
                if d.descendants(i).iter().any(|&k| d.node(k).local() == "p" && d.text(k) == "Figures are unaudited") {
                    found = Some(row);
                }
                row += n.attr("number-rows-repeated").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
            }
        }
        assert_eq!(found, Some(8), "{cell}");
        assert_eq!(row, 13, "Sales still has 12 rows");
    }
}

#[test]
fn ods_splitting_stays_inside_the_original_row() {
    // Rows 2-4 are one element; B2:E4 are one repeated empty cell in each. No formulas, so
    // nothing else changes: the whole edit is inside that one row element.
    let c = |v: &str| format!("<table:table-cell office:value-type=\"string\"><text:p>{v}</text:p></table:table-cell>");
    let body = format!(
        "<table:table table:name=\"S\"><table:table-row>{}</table:table-row><table:table-row table:number-rows-repeated=\"3\">{}<table:table-cell table:number-columns-repeated=\"4\"/></table:table-row><table:table-row>{}</table:table-row></table:table>",
        c("top"),
        c("mid"),
        c("end")
    );
    let (_d, p) = synth_ods(&body);
    let path = p.to_str().unwrap();
    for r in 2..=4 {
        let e = edit(path, &format!("set A{r} 'X'"));
        e.assert_confined(CONTENT, "table-row");
        e.assert_untouched_raw();
        assert_eq!(e.reply, format!("~ s1.A{r} \"X\"
saved t.ods"));
        let want: Vec<String> = ["top", "mid", "mid", "mid", "end"]
            .iter()
            .enumerate()
            .map(|(i, v)| format!("A{} {}", i + 1, if i + 1 == r { "X" } else { v }))
            .collect();
        assert_eq!(e.see_after[2..], want[..], "set A{r}");
    }
    // A cell in the middle of the repeated empty run, in the middle row.
    let e = edit(path, "set D3 'X'");
    e.assert_confined(CONTENT, "table-row");
    assert_eq!(e.reply, "+ s1.D3 \"X\"
saved t.ods");
    assert_eq!(e.see_after[2..], ["A1 top", "A2 mid", "A3 mid|||X", "A4 mid", "A5 end"]);
    // The same cell at the first, and at the last, position of the run.
    for (cell, row) in [("B2", "A2 mid|X"), ("E4", "A4 mid  E4 X")] {
        let e = edit(path, &format!("set {cell} 'X'"));
        e.assert_confined(CONTENT, "table-row");
        assert!(e.see_after.contains(&row.to_string()), "{cell}: {:?}", e.see_after);
    }
}

#[test]
fn ods_set_beyond_the_used_area() {
    // Rows 13..19 are empty, A20 is new; G2 is past the last declared column.
    let e = edit(ODS, "set s1.A20 'far'; set s1.G2 'wide'");
    e.assert_untouched_raw();
    assert!(e.see_after.iter().any(|l| l.starts_with("A20 far")), "{:?}", e.see_after);
    assert!(e.see_after.iter().any(|l| l.starts_with("A2 North|") && l.ends_with("|wide")), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"s1 \"Sales\" A1:G20, merged A8:C8, 1 chart".to_string()), "{:?}", e.see_after);
    let xml = content(&e.after);
    assert!(xml.contains("table:number-columns-repeated=\"7\" table:default-cell-style-name=\"Default\"/><table:table-row"), "column count not grown");
    assert!(xml.contains("<table:table-row table:number-rows-repeated=\"7\"><table:table-cell/></table:table-row>"), "gap rows missing");
}

#[test]
fn ods_formulas_round_trip() {
    let e = edit(ODS, "set s1.A9 =SUM(B2:B5); set s1.B9 =Data!B2*2; set s1.C9 =IF(B2>1,B3,B4)");
    let xml = content(&e.after);
    assert!(xml.contains("table:formula=\"of:=SUM([.B2:.B5])\""), "formula not written as OpenFormula");
    assert!(xml.contains("table:formula=\"of:=[$Data.B2]*2\""), "sheet reference not written as OpenFormula");
    assert!(xml.contains("table:formula=\"of:=IF([.B2]&gt;1;[.B3];[.B4])\""), "arguments not separated by ;");
    assert!(e.see_after.iter().any(|l| l.starts_with("A9 =SUM(B2:B5)|=Data!B2*2|")), "{:?}", e.see_after);
    assert!(e.reply.contains("+ s1.A9 =SUM(B2:B5)") && e.reply.contains("· formulas recalculate on open"), "{}", e.reply);
    // An existing formula reads back as typed, minus the cached result.
    let e = edit(ODS, "set s1.D2 =SUM(B2:C2)");
    assert!(e.see_before.iter().any(|l| l.contains("|=SUM(B2:C2)→2500|")));
    assert!(e.see_after.iter().any(|l| l.starts_with("A2 North|1200|1300|=SUM(B2:C2)|")), "{:?}", e.see_after);
    // Sheet names with spaces read back quoted. (They can't be typed into a
    // `do` script: the quote inside the word turns the whole formula into text.)
    let (_d, path) = synth_ods(&format!(
        "<table:table table:name=\"My Sheet\"><table:table-row>{}</table:table-row></table:table><table:table table:name=\"B\"><table:table-row><table:table-cell table:formula=\"of:=[$&apos;My Sheet&apos;.A1:.B2]\"/></table:table-row></table:table>",
        str_cell("a"),
    ));
    assert!(common::see_full(&path).contains(&"A1 ='My Sheet'!A1:B2".to_string()), "{:?}", common::see_full(&path));
}

#[test]
fn ods_recalc_after_an_edit() {
    // Spike (tests::spike_libreoffice_keeps_stale_caches, run with --ignored):
    // LibreOffice trusts a formula cell's stored result, so after B2 changes
    // D2 is recomputed but E2:E5 (which depend on D2) keep their old results.
    // filecrew therefore drops the stored results of the formulas that can
    // depend on an edit, and LibreOffice computes them on open.
    let e = edit(ODS, "set s1.B2 1250");
    assert_eq!(e.reply, "~ s1.B2 1250\n· formulas recalculate on open\nsaved book.ods");
    e.assert_untouched_raw();
    let xml = Edited::part(&e.after, CONTENT).data.clone();
    let d = Doc::parse(&xml).unwrap();
    let sales = d.nodes.iter().position(|n| n.local() == "table" && n.attr("name") == Some("Sales")).unwrap();
    let formulas: Vec<usize> = d.descendants(sales).into_iter().filter(|&c| d.node(c).attr("formula").is_some()).collect();
    assert_eq!(formulas.len(), 9, "D2:D5, E2:E5 and F2");
    for c in formulas {
        let n = d.node(c);
        assert!(n.attr("value-type").is_none() && n.attr("value").is_none(), "cached result left on {:?}", n.attrs);
        assert!(!d.children(c).any(|k| d.node(k).local() == "p"), "cached text left on {:?}", n.attrs);
    }
    // Sheets that cannot depend on Sales are byte for byte as before.
    let (old, new) = (content(&e.before), content(&e.after));
    let tail = |s: &str| s[s.find("<table:table table:name=\"Data\"").unwrap()..].to_string();
    assert_eq!(tail(&old), tail(&new));
    // The edited cell keeps its comment and style.
    assert!(new.contains("From the CRM export"));
    // Clearing a cell that is already empty changes nothing, so nothing is stripped either.
    let (_dir, path) = tmp_copy(ODS);
    let before = std::fs::read(&path).unwrap();
    let r = run(&path, "clear s1.A9");
    assert_eq!(r, "no changes; file not written");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn ods_recalc_follows_sheet_references_and_names() {
    let row = |cells: &[String]| format!("<table:table-row>{}</table:table-row>", cells.concat());
    let f = |formula: &str| format!("<table:table-cell table:formula=\"of:={formula}\" office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p></table:table-cell>");
    let sheet = |name: &str, rows: &str| format!("<table:table table:name=\"{name}\">{rows}</table:table>");
    let body = [
        sheet("A", &row(&[str_cell("x")])),
        sheet("B", &row(&[f("[$A.A1]")])),
        sheet("C", &row(&[f("[$B.A1]+1")])),
        sheet("D", &row(&[f("SUM(Watched)")])),
        sheet("E", &row(&[f("[.A1]")])),
        "<table:named-expressions><table:named-range table:name=\"Watched\" table:base-cell-address=\"$A.$A$1\" table:cell-range-address=\"$A.$A$1:.$A$3\"/></table:named-expressions>".to_string(),
    ]
    .concat();
    let (_d, path) = synth_ods(&body);
    let e = edit(path.to_str().unwrap(), "set A!A1 'y'");
    let xml = Edited::part(&e.after, CONTENT).data.clone();
    let d = Doc::parse(&xml).unwrap();
    let cached = |sheet: &str| {
        let t = d.nodes.iter().position(|n| n.local() == "table" && n.attr("name") == Some(sheet)).unwrap();
        d.descendants(t).into_iter().any(|c| d.node(c).attr("value").is_some())
    };
    // B names A; C names B; D uses a name defined over A. E is only its own sheet.
    assert!(!cached("B") && !cached("C") && !cached("D"));
    assert!(cached("E"));
    assert!(e.reply.contains("· formulas recalculate on open"));
}

#[test]
fn ods_refusals_change_nothing() {
    assert_unchanged_on_error(ODS, "set s1.B8 'x'", "inside merged A8:C8");
    assert_unchanged_on_error(ODS, "set B3 2", "which sheet");
    assert_unchanged_on_error(ODS, "set s1.B2 1; set s1.B2 2", "already set");
    assert_unchanged_on_error(ODS, "set s1.F4 2025-02-30", "not a valid date");
    assert_unchanged_on_error(ODS, "set s1.B2 41%", "isn't formatted as a percentage");
    assert_unchanged_on_error(ODS, "set s1.B2 2026-01-15", "isn't formatted as a date");
    assert_unchanged_on_error(ODS, "set s1.A9 =SUM(A:A)", "whole-column");
    assert_unchanged_on_error(ODS, "set s1.A1:B2 1", "one cell at a time");
    assert_unchanged_on_error(ODS, "set Nope!A1 1", "no sheet 'Nope'");
    assert_unchanged_on_error(ODS, "set s9.A1 1", "no s9");
    assert_unchanged_on_error(ODS, "replace s1.A1 'x'", "unknown verb");
    assert_unchanged_on_error(ODS, "set s1.XFE1 1", "bad cell ref");
}

#[test]
fn ods_matrix_formulas_and_protected_sheets_are_refused() {
    let matrix = "<table:table table:name=\"M\"><table:table-row>\
        <table:table-cell table:formula=\"of:=MMULT([.A3:.B4];[.A3:.B4])\" table:number-matrix-columns-spanned=\"2\" table:number-matrix-rows-spanned=\"2\" office:value-type=\"float\" office:value=\"7\"><text:p>7</text:p></table:table-cell>\
        <table:covered-table-cell office:value-type=\"float\" office:value=\"8\"><text:p>8</text:p></table:covered-table-cell></table:table-row>\
        <table:table-row><table:covered-table-cell office:value-type=\"float\" office:value=\"9\"><text:p>9</text:p></table:covered-table-cell>\
        <table:covered-table-cell office:value-type=\"float\" office:value=\"10\"><text:p>10</text:p></table:covered-table-cell></table:table-row></table:table>";
    let (_d, path) = synth_ods(matrix);
    let before = std::fs::read(&path).unwrap();
    for cell in ["A1", "B1", "A2", "B2"] {
        let e = filecrew::run_do(&path, &format!("set {cell} 0"), &DoOpts { dry: false, out: None }).unwrap_err();
        assert!(format!("{e:#}").contains("matrix formula A1:B2"), "{cell}: {e:#}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let protected = format!("<table:table table:name=\"P\" table:protected=\"true\"><table:table-row>{}</table:table-row></table:table>", str_cell("a"));
    let (_d, path) = synth_ods(&protected);
    let e = filecrew::run_do(&path, "set A1 'b'", &DoOpts { dry: false, out: None }).unwrap_err();
    assert!(format!("{e:#}").contains("is protected"), "{e:#}");
}

#[test]
fn ods_huge_repeated_runs_split_without_off_by_one() {
    // One element stands for 1,048,576 rows of 16,384 cells.
    let body = "<table:table table:name=\"S\"><table:table-column table:number-columns-repeated=\"16384\"/>\
        <table:table-row table:number-rows-repeated=\"1048576\"><table:table-cell table:number-columns-repeated=\"16384\"/></table:table-row></table:table>";
    let (_d, path) = synth_ods(body);
    let bytes = |p: &Path| entries(&std::fs::read(p).unwrap());
    let before = bytes(&path);
    assert_eq!(Edited::part(&before, CONTENT).data.len(), content(&before).len());
    for (cell, row, col) in [("A1", 1u32, 1u32), ("XFD1", 1, 16384), ("A1048576", 1_048_576, 1), ("XFD1048576", 1_048_576, 16384), ("C500", 500, 3), ("B2", 2, 2)] {
        let (_d2, p) = tmp_copy(path.to_str().unwrap());
        let r = run(&p, &format!("set {cell} 'v'"));
        assert!(r.starts_with(&format!("+ s1.{cell} \"v\"")), "{r}");
        let xml = Edited::part(&bytes(&p), CONTENT).data.clone();
        let d = Doc::parse(&xml).unwrap();
        let t = d.nodes.iter().position(|n| n.local() == "table").unwrap();
        let (mut rows, mut hit_row, mut hit_col) = (0u64, 0u64, 0u64);
        for r in d.children(t).filter(|&r| d.node(r).local() == "table-row") {
            let n = d.node(r).attr("number-rows-repeated").and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
            let mut cols = 0u64;
            let mut value_at = None;
            for c in d.children(r) {
                let k = d.node(c).attr("number-columns-repeated").and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
                if d.node(c).attr("value-type").is_some() {
                    value_at = Some(cols + 1);
                }
                cols += k;
            }
            assert_eq!(cols, 16384, "{cell}: a row lost or gained cells");
            if let Some(c) = value_at {
                assert_eq!(n, 1, "{cell}: the edited row must stand alone");
                hit_row = rows + 1;
                hit_col = c;
            }
            rows += n;
        }
        assert_eq!(rows, 1_048_576, "{cell}: the sheet lost or gained rows");
        assert_eq!((hit_row, hit_col), (row as u64, col as u64), "{cell}");
    }
    // Past the end of the sheet is refused, not wrapped.
    assert_unchanged_on_error(path.to_str().unwrap(), "set A1048577 1", "no sheet 'A1048577'");
}

#[test]
fn hostile_counts_and_spans_are_errors_or_ignored_never_panics() {
    // Absurd repeat counts, spans and space counts in otherwise real files:
    // reading and editing may refuse, but must not panic, hang or allocate wildly.
    let mutate = |src: &str, from: &str, to: &str, ops: &str| {
        let pkg = Package::open(Path::new(src)).unwrap();
        let xml = String::from_utf8(pkg.read(CONTENT).unwrap()).unwrap();
        assert!(xml.contains(from), "{src} lacks {from}");
        let mut ch = Changes::default();
        ch.replaced.insert(CONTENT.into(), xml.replace(from, to).into_bytes());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(Path::new(src).file_name().unwrap());
        std::fs::write(&path, pkg.rebuild(&ch).unwrap()).unwrap();
        let _ = filecrew::see(&path, &SeeOpts { full: true, ..Default::default() });
        let _ = filecrew::run_do(&path, ops, &DoOpts { dry: true, out: None });
    };
    for to in ["99999999999999999999", "4294967295", "0", "-3", "x"] {
        mutate(ODS, "table:number-columns-repeated=\"4\"", &format!("table:number-columns-repeated=\"{to}\""), "set s1.C10 7; set s1.F10 'x'");
        mutate(ODS, "table:number-rows-repeated=\"2\"", &format!("table:number-rows-repeated=\"{to}\""), "set s1.A6 'x'; set s1.A20 'y'");
        mutate(ODS, "table:number-columns-spanned=\"3\"", &format!("table:number-columns-spanned=\"{to}\""), "set s1.B8 'x'");
        mutate(ODT, "text:c=\"2\"", &format!("text:c=\"{to}\""), "replace p7 'x'; sub p7 'with' 'w'");
        mutate(ODT, "table:number-columns-repeated=\"3\"", &format!("table:number-columns-repeated=\"{to}\""), "set t1.r2.c3 'x'");
    }
    // Truncated or empty parts.
    for (src, ops) in [(ODT, "replace p1 'x'"), (ODS, "set s1.A1 'x'")] {
        let pkg = Package::open(Path::new(src)).unwrap();
        for body in ["", "<office:document-content/>", "<a><b></a>"] {
            let mut ch = Changes::default();
            ch.replaced.insert(CONTENT.into(), body.as_bytes().to_vec());
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(Path::new(src).file_name().unwrap());
            std::fs::write(&path, pkg.rebuild(&ch).unwrap()).unwrap();
            assert!(filecrew::see(&path, &SeeOpts::default()).is_err());
            assert!(filecrew::run_do(&path, ops, &DoOpts { dry: true, out: None }).is_err());
        }
    }
}

// ---------- review fixes ----------

fn dry(path: &Path, ops: &str) -> anyhow::Result<String> {
    filecrew::run_do(path, ops, &DoOpts { dry: true, out: None })
}

#[test]
fn ods_runs_past_the_sheet_limit_neither_panic_nor_wrap() {
    // One valued row, then 4,097 empty runs of 1,048,576 rows (4.3e9 rows in all), then a plain row.
    let row = |c: &str| format!("<table:table-row>{c}</table:table-row>");
    let num = "<table:table-cell office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p></table:table-cell>";
    let empty_run = "<table:table-row table:number-rows-repeated=\"1048576\"><table:table-cell/></table:table-row>";
    let body = format!("<table:table table:name=\"S\">{}{}{}</table:table>", row(num), empty_run.repeat(4097), row("<table:table-cell/>"));
    let (_d, path) = synth_ods(&body);
    assert_eq!(common::see_full(&path), ["sat.ods ods 1 sheet".replace("sat", "t"), "s1 \"S\" A1".into(), "A1 1".into()]);
    // Empty runs past the limit are harmless: the edit goes through, and the cut-off rows are not written back.
    assert_eq!(dry(&path, "set A1 2").unwrap(), "~ s1.A1 2\ndry run: nothing saved");
    let e = edit(path.to_str().unwrap(), "set A1 2");
    assert_eq!(e.reply, "~ s1.A1 2\nsaved t.ods");
    // A cell reached through the cut-off is not there.
    assert_unchanged_on_error(path.to_str().unwrap(), "set A1048577 1", "no sheet 'A1048577'");
    // Something past the limit (a run of valued rows crossing it) is refused, not mangled.
    let valued = format!("<table:table-row table:number-rows-repeated=\"1048575\">{num}</table:table-row>");
    let (_d, path) = synth_ods(&format!("<table:table table:name=\"S\">{}{}{}</table:table>", row(num), valued, valued));
    assert!(filecrew::see(&path, &SeeOpts::default()).is_ok());
    assert_unchanged_on_error(path.to_str().unwrap(), "set A1 2", "past the spreadsheet limits");
    // The same for columns.
    let wide = format!("<table:table table:name=\"S\"><table:table-row>{}<table:table-cell table:number-columns-repeated=\"16384\" office:value-type=\"float\" office:value=\"1\"/></table:table-row></table:table>", num);
    let (_d, path) = synth_ods(&wide);
    assert!(filecrew::see(&path, &SeeOpts::default()).is_ok());
    assert_unchanged_on_error(path.to_str().unwrap(), "set A1 2", "past the spreadsheet limits");
}

#[test]
fn odt_tables_of_repeated_rows_and_cells_are_not_expanded() {
    // Ten tables of 1000 rows x 1000 cells, each stored as one repeated row of one repeated cell.
    let table = "<table:table><table:table-row table:number-rows-repeated=\"1000\"><table:table-cell table:number-columns-repeated=\"1000\"><text:p>x</text:p></table:table-cell></table:table-row></table:table>";
    let (_d, path) = synth_odt(&format!("<text:p>hi</text:p>{}", table.repeat(10)));
    let start = std::time::Instant::now();
    let lines = common::see_full(&path);
    assert_eq!(lines[0], "t.odt odt 1 paragraph, 10 tables, 0 images");
    assert!(lines.contains(&"t10 table 1000x1000".to_string()), "{:?}", &lines[..4]);
    // 100 identical rows are listed, the rest summarised, each row clipped.
    assert!(lines.contains(&"  … r101-r1000 repeat the row above".to_string()));
    assert!(lines.iter().all(|l| l.len() < 1200), "a row line was not clipped");
    // A ref anywhere in the grid resolves without building it.
    assert_eq!(focus(&path, "t3.r1000.c1000"), "t3.r1.c1 \"x\"");
    for bad in ["t3.r1001", "t3.r1.c1001"] {
        let e = filecrew::see(&path, &SeeOpts { focus: Some(bad.into()), ..Default::default() }).unwrap_err();
        assert!(e.to_string().contains("1000"), "{bad}: {e}");
    }
    // Editing the body still works, and reading the result back is just as cheap.
    assert_eq!(dry(&path, "replace p1 'y'").unwrap(), "~ p1 \"y\"\ndry run: nothing saved");
    let e = edit(path.to_str().unwrap(), "replace p1 'y'; insert before t2 'new'");
    assert!(e.see_after.contains(&"p2 \"new\"".to_string()), "{:?}", &e.see_after[..4]);
    assert!(start.elapsed().as_secs() < 10, "tables of repeated cells were expanded: {:?}", start.elapsed());
}

#[test]
fn odt_edits_of_repeated_cells_are_refused_or_skipped() {
    let rep = "<table:table-row><table:table-cell table:number-columns-repeated=\"2\"><text:p>twin</text:p></table:table-cell><table:table-cell><text:p>solo</text:p></table:table-cell></table:table-row>\
        <table:table-row table:number-rows-repeated=\"2\"><table:table-cell><text:p>twin</text:p></table:table-cell><table:table-cell><text:p>other</text:p></table:table-cell></table:table-row>";
    let (_d, path) = synth_odt(&format!("<text:p>twin</text:p><table:table>{rep}</table:table>"));
    let lines = common::see_full(&path);
    // The runs count: r1 has three cells, rows 2 and 3 are one element.
    assert_eq!(lines[1..], ["p1 \"twin\"", "t1 table 3x3", "  r1 twin|twin|solo", "  r2 twin|other", "  r3 twin|other"]);
    assert_eq!(focus(&path, "t1.r1.c3"), "t1.r1.c3 \"solo\"");
    // Named, they are refused: one edit would change every copy.
    for ops in [
        "replace t1.r1.c1.p1 'x'",
        "replace t1.r1.c2 'x'",
        "set t1.r3.c1 'x'",
        "sub t1.r1.c2 'twin' 'x'",
        "sub t1.r1.c1.p1 'twin' 'x'",
        "delete t1.r2.c2.p1",
        "insert after t1.r1.c1.p1 'x'",
        "style t1.r1.c1.p1 'Text body'",
    ] {
        let before = std::fs::read(&path).unwrap();
        let e = dry(&path, ops).unwrap_err();
        assert!(format!("{e:#}").contains("repeated"), "{ops}: {e:#}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    // `sub *` and `sub t1` skip them and still edit what is single.
    let e = edit(path.to_str().unwrap(), "sub * 'twin' 'T'");
    assert_eq!(e.reply, "~ p1 \"T\"\nsaved t.odt");
    assert_eq!(e.see_after[3..], ["  r1 twin|twin|solo", "  r2 twin|other", "  r3 twin|other"]);
    let e = edit(path.to_str().unwrap(), "sub t1 'solo' 'one'");
    assert_eq!(e.see_after[3], "  r1 twin|twin|one");
    assert_unchanged_on_error(path.to_str().unwrap(), "sub t1 'twin' 'T'", "no match");
    // The single cell next to a repeated one edits fine.
    let e = edit(path.to_str().unwrap(), "set t1.r1.c3 'x'");
    assert_eq!(e.see_after[3], "  r1 twin|twin|x");
    e.assert_confined(CONTENT, "table-cell");
}

#[test]
fn odt_insert_next_to_a_page_break_style_does_not_copy_the_break() {
    // Word's title paragraph starts a page style (P1 -> MP0) with a page break before it.
    // Before it would push the page style (MP0) onto the new paragraph's page: refused.
    assert_unchanged_on_error(ODT_WORD, "insert before p1 'Pre'", "p1 starts a page style");
    assert_unchanged_on_error(ODT_WORD, "insert before p1 'Pre'; replace p2 'x'", "insert after it");
    for ops in ["insert after p1 'New'", "insert p1 'New'"] {
        let e = edit(ODT_WORD, ops);
        let old = content(&e.before);
        let new = content(&e.after);
        assert!(old.contains("text:style-name=\"P1\">Annual report"), "fixture changed");
        // The new paragraph is in the named parent style, not in a copy of P1.
        assert!(new.contains("<text:p text:style-name=\"Title\">New</text:p>"), "{ops}");
        assert_eq!(new.matches("text:style-name=\"P1\"").count(), 1, "{ops}: P1 was copied");
        e.assert_untouched_raw();
    }
    // Without a page break the paragraph's own (automatic) style is still copied.
    let e = edit(ODT, "insert after p3 'Same look'");
    assert!(content(&e.after).contains("<text:p text:style-name=\"P3\">Same look</text:p>"));
    // A synthetic automatic style that only breaks the page, with no named parent: no style at all.
    let (_d, path) = synth_odt("<text:p text:style-name=\"B\">first</text:p>");
    let pkg = Package::open(&path).unwrap();
    let xml = String::from_utf8(pkg.read(CONTENT).unwrap()).unwrap();
    let styled = xml.replace(
        "<office:body>",
        "<office:automatic-styles><style:style style:name=\"B\" style:family=\"paragraph\"><style:paragraph-properties fo:break-before=\"page\"/></style:style></office:automatic-styles><office:body>",
    );
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), styled.into_bytes());
    std::fs::write(&path, pkg.rebuild(&ch).unwrap()).unwrap();
    run(&path, "insert after p1 'second'");
    let after = entries(&std::fs::read(&path).unwrap());
    assert!(content(&after).contains("<text:p text:style-name=\"B\">first</text:p><text:p>second</text:p>"), "{}", content(&after));
}

#[test]
fn deeply_nested_xml_is_refused_not_a_stack_overflow() {
    let deep = format!("<text:p>{}x{}</text:p>", "<text:span>".repeat(20_000), "</text:span>".repeat(20_000));
    let (_d, path) = synth_odt(&deep);
    let before = std::fs::read(&path).unwrap();
    let e = filecrew::see(&path, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("nested too deep"), "{e}");
    let e = dry(&path, "replace p1 'y'").unwrap_err();
    assert!(e.to_string().contains("nested too deep"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // The same through a spreadsheet cell.
    let cell = format!("<table:table table:name=\"S\"><table:table-row><table:table-cell><text:p>{}x{}</text:p></table:table-cell></table:table-row></table:table>", "<text:span>".repeat(20_000), "</text:span>".repeat(20_000));
    let (_d, path) = synth_ods(&cell);
    assert!(filecrew::see(&path, &SeeOpts::default()).unwrap_err().to_string().contains("nested too deep"));
    // Ordinary nesting is fine.
    let ok = format!("<text:p>{}x{}</text:p>", "<text:span>".repeat(40), "</text:span>".repeat(40));
    let (_d, path) = synth_odt(&ok);
    assert!(common::see_full(&path).contains(&"p1 \"x\"".to_string()));
}

/// A one-row sheet: `cells` are (value, formula) pairs; a formula cell carries a cached result of 1.
fn sheet_with(name: &str, cells: &[(&str, Option<&str>)]) -> String {
    let c = |v: &str, f: Option<&str>| match f {
        Some(f) => format!("<table:table-cell table:formula=\"of:={f}\" office:value-type=\"float\" office:value=\"{v}\"><text:p>{v}</text:p></table:table-cell>"),
        None => format!("<table:table-cell office:value-type=\"float\" office:value=\"{v}\"><text:p>{v}</text:p></table:table-cell>"),
    };
    let row: String = cells.iter().map(|(v, f)| c(v, *f)).collect();
    format!("<table:table table:name=\"{name}\"><table:table-row>{row}</table:table-row></table:table>")
}

/// Sheets whose formula cells lost their stored results after `ops`.
fn recalculated(body: &str, ops: &str) -> Vec<String> {
    let (_d, path) = synth_ods(body);
    let e = edit(path.to_str().unwrap(), ops);
    let xml = Edited::part(&e.after, CONTENT).data.clone();
    let d = Doc::parse(&xml).unwrap();
    let mut out = Vec::new();
    for (i, n) in d.nodes.iter().enumerate() {
        if n.local() == "table" {
            let formulas: Vec<usize> = d.descendants(i).into_iter().filter(|&c| d.node(c).attr("formula").is_some()).collect();
            if !formulas.is_empty() && formulas.iter().all(|&c| d.node(c).attr("value").is_none()) {
                out.push(n.attr("name").unwrap().to_string());
            }
        }
    }
    out
}

#[test]
fn ods_recalc_covers_3d_ranges() {
    // Sum adds A1 over S1:S3, so S2 sits inside its range without being named.
    let body = |extra: &str| {
        ["S1", "S2", "S3", "S4"].iter().map(|n| sheet_with(n, &[("1", None)])).collect::<String>()
            + &sheet_with("Sum", &[("3", Some("SUM([$S1.A1:$S3.A1])"))])
            + &sheet_with("Other", &[("1", Some("[.A1]"))])
            + extra
    };
    assert_eq!(recalculated(&body(""), "set S2!A1 5"), ["Sum"]);
    assert_eq!(recalculated(&body(""), "set S1!A1 5"), ["Sum"]);
    // Past the end of the range, or in a sheet the range doesn't reach: nothing depends on it.
    assert!(recalculated(&body(""), "set S4!A1 5").is_empty());
    // The same range written backwards, and quoted names.
    let rev = ["S1", "S2", "S3"].iter().map(|n| sheet_with(n, &[("1", None)])).collect::<String>()
        + &sheet_with("Sum", &[("3", Some("SUM([$S3.A1:$S1.A1])"))]);
    assert_eq!(recalculated(&rev, "set S2!A1 5"), ["Sum"]);
    // A name defined over the range.
    let named = ["S1", "S2", "S3"].iter().map(|n| sheet_with(n, &[("1", None)])).collect::<String>()
        + &sheet_with("Sum", &[("3", Some("SUM(Span)"))])
        + "<table:named-expressions><table:named-range table:name=\"Span\" table:base-cell-address=\"$S1.$A$1\" table:cell-range-address=\"$S1.$A$1:$S3.$A$1\"/></table:named-expressions>";
    assert_eq!(recalculated(&named, "set S2!A1 5"), ["Sum"]);
}

#[test]
fn ods_recalc_follows_names_built_from_names() {
    let body = sheet_with("A", &[("1", None)])
        + &sheet_with("B", &[("1", Some("Outer*2"))])
        + &sheet_with("C", &[("1", Some("Unrelated"))])
        + "<table:named-expressions>\
           <table:named-range table:name=\"Inner\" table:base-cell-address=\"$A.$A$1\" table:cell-range-address=\"$A.$A$1\"/>\
           <table:named-expression table:name=\"Outer\" table:expression=\"Inner+1\"/>\
           <table:named-expression table:name=\"Unrelated\" table:expression=\"7\"/>\
           </table:named-expressions>";
    assert_eq!(recalculated(&body, "set A!A1 5"), ["B"]);
}

#[test]
fn ods_matrix_formulas_stop_an_edit_that_could_feed_them() {
    let matrix = "<table:table table:name=\"M\"><table:table-row>\
        <table:table-cell table:formula=\"of:=MMULT([.A3:.B4];[.A3:.B4])\" table:number-matrix-columns-spanned=\"2\" table:number-matrix-rows-spanned=\"2\" office:value-type=\"float\" office:value=\"7\"><text:p>7</text:p></table:table-cell>\
        <table:covered-table-cell office:value-type=\"float\" office:value=\"8\"><text:p>8</text:p></table:covered-table-cell></table:table-row>\
        <table:table-row><table:covered-table-cell/><table:covered-table-cell/></table:table-row>\
        <table:table-row><table:table-cell office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p></table:table-cell></table:table-row></table:table>";
    let body = format!("{matrix}{}", sheet_with("Plain", &[("1", None)]));
    let (_d, path) = synth_ods(&body);
    let before = std::fs::read(&path).unwrap();
    // A cell next to the matrix on its own sheet: its result would go stale.
    let e = dry(&path, "set M!A3 9").unwrap_err();
    assert!(format!("{e:#}").contains("matrix formula (A1:B2)") && format!("{e:#}").contains("refused"), "{e:#}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // A sheet the matrix can't read is still editable.
    assert_eq!(dry(&path, "set Plain!A1 9").unwrap(), "~ s2.A1 9\ndry run: nothing saved");
    // A formula elsewhere that reads the matrix's sheet makes the matrix sheet... not affected (it reads, not read).
    let reader = format!("{matrix}{}", sheet_with("R", &[("1", Some("[$M.A3]"))]));
    let (_d, path) = synth_ods(&reader);
    assert_eq!(dry(&path, "set R!A1 9").unwrap(), "~ s2.A1 9\ndry run: nothing saved");
    // But a matrix that reads the edited sheet is.
    let feeds = "<table:table table:name=\"X\"><table:table-row><table:table-cell office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p></table:table-cell></table:table-row></table:table>\
        <table:table table:name=\"M\"><table:table-row><table:table-cell table:formula=\"of:=MMULT([$X.A1:.A2];[$X.A1:.A2])\" table:number-matrix-columns-spanned=\"1\" table:number-matrix-rows-spanned=\"1\" office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p></table:table-cell></table:table-row></table:table>";
    let (_d, path) = synth_ods(feeds);
    let e = dry(&path, "set X!A1 9").unwrap_err();
    assert!(format!("{e:#}").contains("holds a matrix formula"), "{e:#}");
}

#[test]
fn ods_dates_take_only_plain_digits() {
    let table = "<table:table table:name=\"S\"><table:table-row><table:table-cell table:style-name=\"d\"/></table:table-row></table:table>";
    let (_d, path) = synth_ods(table);
    let pkg = Package::open(&path).unwrap();
    let xml = String::from_utf8(pkg.read(CONTENT).unwrap()).unwrap().replace(
        "<office:body>",
        "<office:automatic-styles><number:date-style style:name=\"N1\"><number:year/><number:text>-</number:text><number:month/><number:text>-</number:text><number:day/></number:date-style><style:style style:name=\"d\" style:family=\"table-cell\" style:data-style-name=\"N1\"/></office:automatic-styles><office:body>",
    );
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), xml.into_bytes());
    std::fs::write(&path, pkg.rebuild(&ch).unwrap()).unwrap();
    for bad in ["2025-11-30T-1:30", "2025-11-30T+1:30", "2025-11-30T01:-5", "2025-11-30T24:00", "2025-11-30T1:2:3:4"] {
        let e = dry(&path, &format!("set A1 {bad}")).unwrap_err();
        assert!(format!("{e:#}").contains("not a valid date"), "{bad}: {e:#}");
    }
    // Things that only look a bit like dates are text.
    for text in ["2025-+1-30", "2025-11-+9", "+025-11-30"] {
        assert_eq!(dry(&path, &format!("set A1 {text}")).unwrap(), format!("+ s1.A1 \"{text}\"
dry run: nothing saved"));
    }
    assert_eq!(dry(&path, "set A1 2025-11-30T01:05").unwrap(), "~ s1.A1 2025-11-30T01:05\ndry run: nothing saved".replace('~', "+"));
    let e = edit(path.to_str().unwrap(), "set A1 2025-11-30T9:05:07");
    assert!(content(&e.after).contains("office:date-value=\"2025-11-30T09:05:07\""));
}

#[test]
fn ods_see_stops_building_rows_once_the_budget_is_spent() {
    let rows: String = (1..=300).map(|i| format!("<table:table-row><table:table-cell office:value-type=\"float\" office:value=\"{i}\"><text:p>{i}</text:p></table:table-cell></table:table-row>")).collect();
    let (_d, path) = synth_ods(&format!("<table:table table:name=\"S\">{rows}</table:table>"));
    let out = filecrew::see(&path, &SeeOpts { budget: 120, ..Default::default() }).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    let printed = lines.iter().filter(|l| l.starts_with('A')).count();
    let more = lines.last().unwrap();
    assert!(more.starts_with("… +") && more.contains("see t.ods s1.A"), "{more}");
    let n: usize = more["… +".len()..].split(' ').next().unwrap().parse().unwrap();
    assert_eq!(printed + n, 300, "every row is either printed or counted");
}

#[test]
fn ods_dry_run_writes_nothing() {
    let (_dir, path) = tmp_copy(ODS);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "set s1.B2 1", &DoOpts { dry: true, out: None }).unwrap();
    assert!(r.ends_with("dry run: nothing saved"), "{r}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

// ---------- LibreOffice itself (run with `cargo test --test odf -- --ignored`, needs LibreOffice) ----------

fn lo_check(files: &[&Path]) -> (bool, String) {
    let out = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-File", "tests/lo-check.ps1"])
        .args(files)
        .output()
        .expect("pwsh not found");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string())
}

fn out_dir() -> PathBuf {
    let dir = PathBuf::from("target/lo-check");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore]
fn libreoffice_opens_edited_files() {
    let dir = out_dir();
    let o = |p: &Path| DoOpts { dry: false, out: Some(p.to_path_buf()) };
    let jobs: [(&str, &str, &str); 4] = [
        (
            ODT,
            "report-edited.odt",
            "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 'grew 12%' 'grew 14%'; replace p7 'a   b  c'; insert after p6 'Third point'; insert before t1 'Before the table'; delete p8; style p4 'Text body'; style p10 h1",
        ),
        (ODT_WORD, "report-word-edited.odt", "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 'grew 12%' 'grew 14%'; insert p3 'New line'"),
        (
            ODS,
            "book-edited.ods",
            "set s1.B2 1250; set s1.G2 'note'; set s1.A9 =SUM(B2:B5); set s1.B9 =Data!B2*2; set s1.F3 2026-01-15; set s1.E3 50%; clear s1.C5; set Data!B2 11; set s1.D4 0; set s1.C10 7; set s1.A6 'in a repeated empty row'; set s1.A20 'far'; set Data!D2 TRUE",
        ),
        (ODS_EXCEL, "book-excel-edited.ods", "set s1.B2 1250; set s1.A9 =SUM(B2:B5); set Data!B2 11"),
    ];
    let mut files = Vec::new();
    for (src, name, ops) in jobs {
        let dest = dir.join(name);
        filecrew::run_do(Path::new(src), ops, &o(&dest)).unwrap();
        files.push(dest);
    }
    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    let (ok, text) = lo_check(&refs);
    assert!(ok, "{text}");
    assert!(text.contains("[Heading 1] Q3 results (final)"), "{text}");
    assert!(text.contains("[Heading 1] Outlook"), "{text}");
    assert!(text.contains("[Text body] See the full report for details."), "{text}");
    assert!(text.contains("Third point"), "{text}");
    // The formulas LibreOffice computes on open: D2 = 1250 + 1300, E2 follows D2.
    assert!(text.contains("D2 =SUM(B2:C2) = 2550"), "LibreOffice did not recalculate: {text}");
    assert!(text.contains("A9 =SUM(B2:B5)"), "{text}");
    assert!(text.contains("E2 =D2/SUM($D$2:$D$5) = 35.6%"), "a dependent formula kept a stale result: {text}");
}

#[test]
#[ignore]
fn libreoffice_rejects_a_broken_file() {
    // The check must fail on a file LibreOffice can't load, or it proves nothing.
    let dir = out_dir();
    let bad = dir.join("broken.ods");
    let pkg = Package::open(Path::new(ODS)).unwrap();
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), b"<office:document-content><oops></office:document-content>".to_vec());
    std::fs::write(&bad, pkg.rebuild(&ch).unwrap()).unwrap();
    let (ok, text) = lo_check(&[&bad]);
    assert!(!ok && text.contains("FAIL"), "{text}");
}

/// The recalculation spike, recorded: edit B2 by hand in the file (no
/// stripping), load it in LibreOffice, and see which formulas it recomputes.
#[test]
#[ignore]
fn spike_libreoffice_keeps_stale_caches() {
    let dir = out_dir();
    let pkg = Package::open(Path::new(ODS)).unwrap();
    let xml = String::from_utf8(pkg.read(CONTENT).unwrap()).unwrap();
    let naive = xml.replace("office:value=\"1200\"", "office:value=\"1250\"").replace("<text:p>1200</text:p>", "<text:p>1250</text:p>");
    assert_ne!(naive, xml);
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), naive.into_bytes());
    let stale = dir.join("book-naive.ods");
    std::fs::write(&stale, pkg.rebuild(&ch).unwrap()).unwrap();
    let fixed = dir.join("book-filecrew.ods");
    filecrew::run_do(Path::new(ODS), "set s1.B2 1250", &DoOpts { dry: false, out: Some(fixed.clone()) }).unwrap();
    let (ok, naive_out) = lo_check(&[&stale]);
    assert!(ok, "{naive_out}");
    let (ok, fixed_out) = lo_check(&[&fixed]);
    assert!(ok, "{fixed_out}");
    // Outcome on LibreOffice 26.2: D2 is recomputed, but E2, which depends on D2, keeps its stored result.
    assert!(naive_out.contains("D2 =SUM(B2:C2) = 2550"), "{naive_out}");
    assert!(naive_out.contains("E2 =D2/SUM($D$2:$D$5) = 35.1%"), "LibreOffice now recalculates on load; the stripping may be unnecessary: {naive_out}");
    // With the stored results dropped, everything is right.
    assert!(fixed_out.contains("E2 =D2/SUM($D$2:$D$5) = 35.6%"), "{fixed_out}");
}

#[test]
fn ods_a_printed_sheet_ref_wins_over_a_sheet_of_that_name() {
    let body = ["Summary", "S1", "S2"].iter().map(|n| sheet_with(n, &[("1", None)])).collect::<String>();
    let (_d, path) = synth("names.ods", MIME_SHEET, &body, "");
    assert!(run(&path, "set s2.A1 20").starts_with("~ s2.A1 20"));
    assert!(run(&path, "set S2!A1 30").starts_with("~ s3.A1 30"));
}

#[test]
fn ods_formulas_keep_their_quotes_and_spaces() {
    let e = edit(ODS, "set s1.A9 =IF(A2=\"North\", 'Data'!B2, \"a;b\")");
    let xml = String::from_utf8(Edited::part(&e.after, CONTENT).data.clone()).unwrap();
    assert!(xml.contains("table:formula=\"of:=IF([.A2]=&quot;North&quot;; [$Data.B2]; &quot;a;b&quot;)\""), "{}", e.reply);
}
