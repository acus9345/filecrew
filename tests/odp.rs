//! Round-trip tests for .odp on decks saved by real LibreOffice Impress
//! (`tests/fixtures/make-lo-fixtures.ps1 -Only odp`, built by `lo-odp.py`) and
//! by PowerPoint (`make-fixtures.ps1 -Only odp-ms`, `SaveAs` format 35 of
//! `deck.pptx`). Both hold the content of `deck.pptx`, so the expectations
//! read like `tests/pptx.rs`.
//!
//! Each edit test changes a copy, saves it, reopens it and checks that:
//! - every ZIP entry not meant to change is byte-identical (compressed bytes
//!   and decompressed XML), in the same order, and `mimetype` stays first
//!   and stored;
//! - inside `content.xml`, the bytes that differ sit inside the one element
//!   the op targeted;
//! - `see --full` of the result differs from the original only where expected.
//!
//! Edge cases that neither app writes by default (charts, merged and
//! repeated cells, per-paragraph animation, glued connectors, templates) are
//! built by rewriting `content.xml` in memory or from a synthetic package.
//!
//! The ignored tests need LibreOffice and PowerPoint:
//! `cargo test --test odp -- --ignored`.

mod common;

use common::{Edited, assert_rebuild_identical, assert_unchanged_on_error, edit, entries, see_full, set, tmp_copy};
use filecrew::pkg::{Changes, Package};
use filecrew::xml::Doc;
use filecrew::{DoOpts, SeeOpts};
use std::io::Write;
use std::path::{Path, PathBuf};

const LO: &str = "tests/fixtures/deck.odp";
const PPT: &str = "tests/fixtures/deck-ppt.odp";
const CONTENT: &str = "content.xml";

/// What differs between the two producers.
struct Fx {
    path: &'static str,
    name: &'static str,
    /// PowerPoint wraps every bullet in a `text:list`, LibreOffice leaves the first level bare.
    p1_tag: &'static str,
    /// The element each producer writes for the group's rectangle.
    rect: &'static str,
}

const FIXTURES: [Fx; 2] = [
    Fx { path: LO, name: "deck.odp", p1_tag: "", rect: "rect" },
    Fx { path: PPT, name: "deck-ppt.odp", p1_tag: " li", rect: "custom-shape" },
];

fn content(parts: &[common::Entry]) -> String {
    String::from_utf8(Edited::part(parts, CONTENT).data.clone()).unwrap()
}

fn run(path: &Path, ops: &str) -> String {
    filecrew::run_do(path, ops, &DoOpts { dry: false, out: None }).unwrap()
}

fn focus(path: &Path, r: &str) -> String {
    filecrew::see(path, &SeeOpts { focus: Some(r.into()), ..Default::default() }).unwrap()
}

fn dry(path: &Path, ops: &str) -> anyhow::Result<String> {
    filecrew::run_do(path, ops, &DoOpts { dry: true, out: None })
}

/// Like [`Edited::assert_confined`], but the element must also sit directly in a `<parent>`.
fn assert_confined_in(e: &Edited, local: &str, parent: &str) {
    let old = &Edited::part(&e.before, CONTENT).data;
    let new = &Edited::part(&e.after, CONTENT).data;
    let pre = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
    let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (start, end) = (pre, old.len() - suf);
    let doc = Doc::parse(old).unwrap();
    let inside = (0..doc.nodes.len()).any(|i| {
        let n = doc.node(i);
        n.local() == local && n.start <= start && end <= n.end && n.parent.is_some_and(|p| doc.node(p).local() == parent)
    });
    assert!(inside, "change at bytes {start}..{end} is not inside a <{local}> in a <{parent}>");
}

/// A copy of a fixture whose `content.xml` is rewritten by `f`.
fn variant(fixture: &str, f: impl Fn(&str) -> String) -> (tempfile::TempDir, PathBuf) {
    let pkg = Package::open(Path::new(fixture)).unwrap();
    let old = String::from_utf8(pkg.read(CONTENT).unwrap()).unwrap();
    let new = f(&old);
    assert_ne!(old, new, "the variant changed nothing");
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), new.into_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(Path::new(fixture).file_name().unwrap());
    std::fs::write(&path, pkg.rebuild(&ch).unwrap()).unwrap();
    (dir, path)
}

// ---------- synthetic packages ----------

const NS: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:smil="urn:oasis:names:tc:opendocument:xmlns:smil-compatible:1.0" xmlns:anim="urn:oasis:names:tc:opendocument:xmlns:animation:1.0""#;
const MIME: &str = "application/vnd.oasis.opendocument.presentation";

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

/// A package whose `office:presentation` holds `pages` (`draw:page` elements).
fn synth_with(mime: &str, pages: &str, extra_manifest: &str) -> (tempfile::TempDir, PathBuf) {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {NS} office:version="1.3"><office:body><office:presentation>{pages}</office:presentation></office:body></office:document-content>"#
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.odp");
    std::fs::write(&path, zip_with(mime, &manifest(mime, extra_manifest), &xml)).unwrap();
    (dir, path)
}

fn synth(pages: &str) -> (tempfile::TempDir, PathBuf) {
    synth_with(MIME, pages, "")
}

/// One slide with the given shapes.
fn page(shapes: &str) -> String {
    format!(r#"<draw:page draw:name="page1">{shapes}</draw:page>"#)
}

fn text_frame(class: &str, paras: &str) -> String {
    let class = if class.is_empty() { String::new() } else { format!(r#" presentation:class="{class}""#) };
    format!(r#"<draw:frame{class}><draw:text-box>{paras}</draw:text-box></draw:frame>"#)
}

fn edit_path(path: &Path, ops: &str) -> Edited {
    let before = std::fs::read(path).unwrap();
    let see_before = see_full(path);
    let reply = run(path, ops);
    let after = std::fs::read(path).unwrap();
    Package::from_bytes(after.clone()).unwrap();
    Edited { reply, before: entries(&before), after: entries(&after), see_before, see_after: see_full(path) }
}

fn refuses(path: &Path, ops: &str, msg: &str) {
    let before = std::fs::read(path).unwrap();
    let e = dry(path, ops).unwrap_err();
    assert!(format!("{e:#}").contains(msg), "{ops}: error was: {e:#}");
    let e = filecrew::run_do(path, ops, &DoOpts { dry: false, out: None }).unwrap_err();
    assert!(format!("{e:#}").contains(msg), "{ops}: error was: {e:#}");
    assert_eq!(std::fs::read(path).unwrap(), before, "{ops}: file changed after a failed batch");
}

// ---------- package ----------

#[test]
fn rebuild_without_changes_is_identical() {
    for f in FIXTURES {
        assert_rebuild_identical(f.path);
    }
}

#[test]
fn mimetype_stays_first_stored_and_only_content_changes() {
    for f in FIXTURES {
        let e = edit(f.path, "set sl3.sh2.r2.c3 '41%'; replace sl1.sh1 'Y'; insert sl2.sh2.p1 'Z'; delete sl3.sh4; sub sl2.notes 'North' 'South'");
        assert_eq!(e.before[0].name, "mimetype", "{}", f.name);
        assert_eq!(e.after[0].name, "mimetype", "{}", f.name);
        assert!(e.after[0].raw == e.after[0].data, "{}: mimetype got compressed", f.name);
        assert!(e.after[0].raw == e.before[0].raw, "{}: mimetype bytes changed", f.name);
        assert_eq!(e.changed_parts(), set(&[CONTENT]), "{}", f.name);
        e.assert_untouched_raw();
    }
}

#[test]
fn templates_other_types_and_encrypted_files_are_refused() {
    let (_d, p) = synth_with("application/vnd.oasis.opendocument.presentation-template", &page(""), "");
    let e = filecrew::see(&p, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("templates"), "{e}");
    // A text document saved under a presentation name.
    let (_d, p) = synth_with("application/vnd.oasis.opendocument.text", &page(""), "");
    assert!(filecrew::see(&p, &SeeOpts::default()).is_err());
    // Encrypted: the manifest holds encryption data.
    let enc = r#"<manifest:file-entry manifest:full-path="x" manifest:media-type="text/xml"><manifest:encryption-data manifest:checksum-type="SHA1" manifest:checksum="AA=="/></manifest:file-entry>"#;
    let (_d, p) = synth_with(MIME, &page(""), enc);
    let e = filecrew::see(&p, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("password-protected"), "{e}");
    refuses(&p, "replace sl1.sh1 'y'", "password-protected");
    // Not a package at all.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.odp");
    std::fs::write(&p, b"not a zip").unwrap();
    assert!(filecrew::see(&p, &SeeOpts::default()).is_err());
}

#[test]
fn a_text_body_is_not_a_presentation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.odp");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {NS}><office:body><office:text><text:p>x</text:p></office:text></office:body></office:document-content>"#
    );
    std::fs::write(&p, zip_with(MIME, &manifest(MIME, ""), &xml)).unwrap();
    let e = filecrew::see(&p, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("no presentation body"), "{e}");
}

#[test]
fn flat_and_template_extensions_are_refused_and_odp_is_listed() {
    assert!(filecrew::SUPPORTED.iter().any(|(e, _)| *e == "odp"), ".odp not listed");
    for f in ["deck.otp", "deck.fodp", "deck.odg"] {
        let e = filecrew::see(Path::new(f), &SeeOpts::default()).unwrap_err().to_string();
        assert!(e.contains("unsupported file type"), "{f}: {e}");
    }
    let (_dir, path) = tmp_copy(LO);
    let e = filecrew::run_do(&path, "replace sl1.sh1 'x'", &DoOpts { dry: true, out: Some(PathBuf::from("x.pptx")) }).unwrap_err();
    assert!(e.to_string().contains("same file type"), "{e}");
}

// ---------- see ----------

#[test]
fn see_lists_slides_shapes_tables_and_notes() {
    for f in FIXTURES {
        let lines = see_full(Path::new(f.path));
        let p1 = format!("    p1{} \"Revenue grew 12% in Q3 ‹#›\"", f.p1_tag);
        let head = format!("{} odp 4 slides", f.name);
        let want = [
            head.as_str(),
            "sl1 \"Q3 review\"",
            "  sh1 title \"Q3 review\"",
            "  sh2 subtitle \"Acme Corp\"",
            "sl2 \"Results\"",
            "  sh1 title \"Results\"",
            "  sh2 body",
            p1.as_str(),
            "    p2 li2 \"North led\"",
            "  notes \"Mention the North figure\"",
            "sl3 \"Regional numbers\"",
            "  sh1 title \"Regional numbers\"",
            "  sh2 table 4x3",
            "    r1 Region|Q2|Q3",
            "    r2 North|35%|38%",
            "    r3 South|30%|29%",
            "    r4 East|22%|24%",
            "  sh3 pic \"Bar chart of Q3\"",
            "  sh4 box \"Figures are unaudited\"",
            "  sh5 group 2",
            "    sh5.sh1 box \"Legend\"",
            "    sh5.sh2 box",
            "sl4 hidden \"Backup\"",
            "  sh1 title \"Backup\"",
        ];
        assert_eq!(lines, want, "{}", f.name);
    }
}

#[test]
fn see_focus_shows_runs_cells_pictures_groups_and_notes() {
    for f in FIXTURES {
        let p = Path::new(f.path);
        assert_eq!(
            focus(p, "sl2.sh2.p1"),
            format!("p1{} \"Revenue grew 12% in Q3 ‹#›\"\n  runs \"Revenue grew \" \"12%\"[b] \" in Q3 \" ‹#›", f.p1_tag),
            "{}",
            f.name
        );
        assert_eq!(focus(p, "sl2.sh2").lines().next(), Some("sh2 body"));
        assert!(focus(p, "sl2.sh2").contains("  p2 li2 \"North led\""));
        let cell = format!("p1{} \"38%\"", f.p1_tag);
        assert_eq!(focus(p, "sl3.sh2.r2.c3"), cell, "{}", f.name);
        assert_eq!(focus(p, "SL3.SH2.R2.C3.P1"), cell, "{}", f.name);
        assert_eq!(focus(p, "sl3.sh2").lines().next(), Some("sh2 table 4 rows"));
        assert_eq!(focus(p, "sl3.sh2").lines().nth(2), Some("  r2 North|35%|38%"));
        let pic = focus(p, "sl3.sh3");
        assert!(pic.starts_with("sh3 pic \"Bar chart of Q3\" name=\"Picture 4\" ") && pic.ends_with("in"), "{pic}");
        assert_eq!(focus(p, "sl3.sh5"), "sh5 group 2\n  sh5.sh1 box \"Legend\"\n  sh5.sh2 box");
        assert_eq!(focus(p, "sl3.sh5.sh1"), "sh5.sh1 box\n  p1 \"Legend\"");
        assert_eq!(focus(p, "sl2.notes"), "notes\n  p1 \"Mention the North figure\"");
        assert_eq!(focus(p, "sl2.notes.p1"), "p1 \"Mention the North figure\"");
        // A range reads like the overview, without the header.
        let r = focus(p, "sl3:sl4");
        assert!(r.starts_with("sl3 \"Regional numbers\"") && r.ends_with("  sh1 title \"Backup\""), "{r}");
    }
}

#[test]
fn a_picture_alt_text_comes_from_svg_desc() {
    // LibreOffice writes only svg:desc; PowerPoint writes an empty svg:title next to it.
    for f in FIXTURES {
        assert!(see_full(Path::new(f.path)).contains(&"  sh3 pic \"Bar chart of Q3\"".to_string()), "{}", f.name);
    }
    let (_d, p) = synth(&page(
        r#"<draw:frame draw:name="Logo"><draw:image xlink:href="Pictures/a.png"/><svg:title>Logo title</svg:title><svg:desc></svg:desc></draw:frame><draw:frame draw:name="Plain"><draw:image xlink:href="Pictures/b.png"/></draw:frame>"#,
    ));
    let lines = see_full(&p);
    assert_eq!(lines[2], "  sh1 pic \"Logo title\"");
    assert_eq!(lines[3], "  sh2 pic name=\"Plain\"");
}

#[test]
fn see_hint_points_at_the_first_slide_left_out() {
    for f in FIXTURES {
        let p = Path::new(f.path);
        let cut = filecrew::see(p, &SeeOpts { budget: 330, ..Default::default() }).unwrap();
        let last = cut.lines().last().unwrap();
        assert!(last.starts_with("… +") && last.contains(&format!("more; see {} sl", f.name)) && last.ends_with(" or --full"), "{last}");
        // The ref in the hint is one `see` accepts.
        let r = last.split(&format!("see {} ", f.name)).nth(1).unwrap().split(' ').next().unwrap();
        let rest = focus(p, r);
        assert!(rest.starts_with("sl"), "{rest}");
    }
}

#[test]
fn see_refs_that_do_not_exist_say_why() {
    let p = Path::new(LO);
    let err = |r: &str| filecrew::see(p, &SeeOpts { focus: Some(r.into()), ..Default::default() }).unwrap_err().to_string();
    assert!(err("sl9").contains("deck has 4 slides"));
    assert!(err("sl1.sh9").contains("no sh9 in sl1"));
    assert!(err("sl3.sh3.p1").contains("is a picture"));
    assert!(err("sl4.notes.p1").contains("no p1 in sl4.notes"));
    assert!(err("sl2.sh1.sh1").contains("not a group"));
    assert!(err("p3").contains("bad ref"));
    assert!(err("layout1").contains("masters and layouts"));
    assert!(err("master2.sh1").contains("masters and layouts"));
    assert!(err("sl3.sh2.r9.c1").contains("no r9"));
    assert!(err("sl3.sh2.r1.c9").contains("no c9"));
    assert!(err("sl3.sh1.r1.c1").contains("not a table"));
    assert!(err("sl5:sl6").contains("bad range"));
    assert!(err("sl3:sl2").contains("bad range"));
    // The PowerPoint deck has no notes page on slide 4 at all.
    let e = filecrew::see(Path::new(PPT), &SeeOpts { focus: Some("sl4.notes".into()), ..Default::default() }).unwrap_err();
    assert!(e.to_string().contains("no speaker notes"), "{e}");
}

#[test]
fn hidden_slides_are_flagged_from_a_style_or_an_attribute() {
    // Both fixtures say it in the page style; also accept the attribute on the page.
    let (_d, p) = synth(&format!(
        r#"{}<draw:page draw:name="page2" presentation:visibility="hidden">{}</draw:page>"#,
        page(&text_frame("title", "<text:p>One</text:p>")),
        text_frame("title", "<text:p>Two</text:p>")
    ));
    assert_eq!(see_full(&p), ["t.odp odp 2 slides", "sl1 \"One\"", "  sh1 title \"One\"", "sl2 hidden \"Two\"", "  sh1 title \"Two\""]);
}

// ---------- edits ----------

#[test]
fn set_table_cell() {
    for f in FIXTURES {
        let e = edit(f.path, "set sl3.sh2.r2.c3 '41%'");
        assert_eq!(e.reply, format!("~ sl3.sh2.r2.c3 \"41%\"\nsaved {}", f.name));
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "table-cell");
        assert_eq!(e.see_diff(), (vec!["    r2 North|35%|38%".into()], vec!["    r2 North|35%|41%".into()]), "{}", f.name);
    }
}

#[test]
fn replace_title_leaves_the_package_alone() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl2.sh1 'Results (final)'");
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "frame");
        assert_eq!(
            e.see_diff(),
            (
                vec!["sl2 \"Results\"".into(), "  sh1 title \"Results\"".into()],
                vec!["sl2 \"Results (final)\"".into(), "  sh1 title \"Results (final)\"".into()]
            ),
            "{}",
            f.name
        );
        for part in ["styles.xml", "meta.xml", "META-INF/manifest.xml"] {
            assert_eq!(Edited::part(&e.before, part).raw, Edited::part(&e.after, part).raw, "{part} changed");
        }
    }
}

#[test]
fn set_works_on_shapes_and_paragraphs_too() {
    for f in FIXTURES {
        let e = edit(f.path, "set sl1.sh2 'Acme Inc'; set sl3.sh4.p1 'Audited'");
        e.assert_untouched_raw();
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        assert!(e.see_after.contains(&"  sh2 subtitle \"Acme Inc\"".to_string()), "{}", f.name);
        assert!(e.see_after.contains(&"  sh4 box \"Audited\"".to_string()), "{}", f.name);
    }
}

#[test]
fn sub_across_runs_keeps_run_formatting_and_the_field() {
    for f in FIXTURES {
        let e = edit(f.path, "sub sl2.sh2.p1 'grew 12%' 'grew 14%'");
        assert_eq!(e.reply, format!("~ sl2.sh2.p1 \"Revenue grew 14% in Q3 ‹#›\"\nsaved {}", f.name));
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "p");
        assert!(content(&e.after).contains("<text:page-number"), "{}: the page-number field is gone", f.name);
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "sub sl2.sh2.p1 'grew 12%' 'grew 14%'");
        let r = focus(&path, "sl2.sh2.p1");
        assert!(r.contains("\"14%\"[b]"), "{}: bold run lost: {r}", f.name);
        assert!(r.contains("‹#›"), "{r}");
    }
}

#[test]
fn sub_everywhere_skips_the_notes() {
    for f in FIXTURES {
        let e = edit(f.path, "sub * 'North' 'Northeast'");
        e.assert_untouched_raw();
        assert_eq!(e.reply, format!("~ sl2.sh2.p2 \"Northeast led\"\n~ sl3.sh2.r2.c1.p1 \"Northeast\"\nsaved {}", f.name));
        assert!(e.see_after.contains(&"  notes \"Mention the North figure\"".to_string()), "{}", f.name);
        // On the notes themselves it works when asked.
        let e = edit(f.path, "sub sl2.notes 'North' 'South'");
        assert!(e.see_after.contains(&"  notes \"Mention the South figure\"".to_string()), "{}", f.name);
        e.assert_untouched_raw();
    }
}

#[test]
fn sub_on_a_slide_a_shape_a_table_and_a_group() {
    for f in FIXTURES {
        let e = edit(f.path, "sub sl3 'Legend' 'Key'");
        assert!(e.see_after.contains(&"    sh5.sh1 box \"Key\"".to_string()), "{}", f.name);
        let e = edit(f.path, "sub sl3.sh2 '%' ' pct'");
        e.assert_confined(CONTENT, "table");
        assert!(e.see_after.contains(&"    r4 East|22 pct|24 pct".to_string()), "{:?}", e.see_after);
        let e = edit(f.path, "sub sl3.sh5 'Legend' 'Key'");
        assert!(e.reply.starts_with("~ sl3.sh5.sh1.p1 \"Key\""), "{}", e.reply);
    }
}

#[test]
fn stacked_subs_report_the_paragraph_once() {
    for f in FIXTURES {
        let e = edit(f.path, "sub sl2.sh2.p1 'grew' 'rose'; sub sl2.sh2.p1 '12%' '14%'");
        e.assert_untouched_raw();
        assert_eq!(e.reply, format!("~ sl2.sh2.p1 \"Revenue rose 14% in Q3 ‹#›\"\nsaved {}", f.name));
    }
}

#[test]
fn notes_edit_touches_only_the_notes_page() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl2.notes 'Say it twice'");
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "frame");
        assert_eq!(
            e.see_diff(),
            (vec!["  notes \"Mention the North figure\"".into()], vec!["  notes \"Say it twice\"".into()]),
            "{}",
            f.name
        );
        let e = edit(f.path, "replace sl2.notes.p1 'Again'");
        assert!(e.see_after.contains(&"  notes \"Again\"".to_string()), "{}", f.name);
        // Only the notes changed: the slide text is as it was.
        assert!(e.see_after.contains(&"  sh1 title \"Results\"".to_string()));
    }
}

#[test]
fn insert_and_delete_paragraphs() {
    for f in FIXTURES {
        let e = edit(f.path, "insert sl2.sh2.p1 'Added point'");
        assert_eq!(e.reply, format!("+ sl2.sh2.p2 \"Added point\"\n· refs after sl2.sh2.p1 shifted\nsaved {}", f.name));
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "text-box");
        // The new paragraph is shaped like the one it follows, and has no field.
        assert!(e.see_after.contains(&format!("    p2{} \"Added point\"", f.p1_tag)), "{}: {:?}", f.name, e.see_after);
        assert!(e.see_after.contains(&"    p3 li2 \"North led\"".to_string()));
        assert_eq!(content(&e.after).matches("<text:page-number").count(), content(&e.before).matches("<text:page-number").count(), "{}", f.name);

        let e = edit(f.path, "insert before sl2.sh2.p2 'Between'");
        assert!(e.reply.starts_with("+ sl2.sh2.p2 \"Between\""), "{}", e.reply);
        // Inserting before the level-2 paragraph copies its level.
        assert!(e.see_after.contains(&"    p2 li2 \"Between\"".to_string()), "{}: {:?}", f.name, e.see_after);

        let e = edit(f.path, "delete sl2.sh2.p2");
        assert_eq!(e.reply, format!("- sl2.sh2.p2\nsaved {}", f.name));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "text-box");
        let want = format!("  sh2 body{} \"Revenue grew 12% in Q3 ‹#›\"", f.p1_tag);
        assert!(e.see_after.contains(&want), "{}: {:?}", f.name, e.see_after);
        // The lists the paragraph sat in went with it: none is left empty.
        let after = content(&e.after);
        let doc = Doc::parse(after.as_bytes()).unwrap();
        for (i, n) in doc.nodes.iter().enumerate() {
            if matches!(n.local(), "list" | "list-item") {
                assert!(doc.children(i).next().is_some(), "{}: an empty <{}> is left", f.name, n.name);
            }
        }
    }
}

#[test]
fn insert_after_a_table_cell_paragraph_and_in_notes() {
    for f in FIXTURES {
        let e = edit(f.path, "insert sl3.sh2.r2.c1.p1 'Northwest'");
        assert!(e.reply.starts_with("+ sl3.sh2.r2.c1.p2 \"Northwest\""), "{}", e.reply);
        assert!(e.see_after.contains(&"    r2 North Northwest|35%|38%".to_string()), "{}: {:?}", f.name, e.see_after);
        let e = edit(f.path, "insert sl2.notes.p1 'Second note'");
        assert!(e.reply.starts_with("+ sl2.notes.p2 \"Second note\""), "{}", e.reply);
        assert!(e.see_after.contains(&"    p2 \"Second note\"".to_string()), "{:?}", e.see_after);
    }
}

#[test]
fn group_child_edit_stays_inside_its_shape() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl3.sh5.sh1 'Key'");
        assert_eq!(e.reply, format!("~ sl3.sh5.sh1 \"Key\"\nsaved {}", f.name));
        e.assert_untouched_raw();
        assert_confined_in(&e, f.rect, "g");
        assert_eq!(e.see_diff(), (vec!["    sh5.sh1 box \"Legend\"".into()], vec!["    sh5.sh1 box \"Key\"".into()]), "{}", f.name);
    }
}

#[test]
fn replace_a_shape_with_several_lines() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl3.sh4 'Figures are audited\nSee the notes'");
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "text-box");
        assert!(e.see_after.contains(&"  sh4 box".to_string()), "{:?}", e.see_after);
        assert!(e.see_after.contains(&"    p1 \"Figures are audited\"".to_string()));
        assert!(e.see_after.contains(&"    p2 \"See the notes\"".to_string()));
        // And back to one line.
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "replace sl3.sh4 'a\nb\nc'");
        run(&path, "replace sl3.sh4 'only'");
        assert!(see_full(&path).contains(&"  sh4 box \"only\"".to_string()), "{}", f.name);
    }
}

#[test]
fn replace_a_list_with_more_and_fewer_lines() {
    for f in FIXTURES {
        // The slide-number field would be dropped by a replace, so take it out first.
        let (_dir, path) = variant(f.path, |x| {
            let a = x.find("<text:page-number").unwrap();
            let b = a + x[a..].find("</text:page-number>").unwrap() + "</text:page-number>".len();
            format!("{}{}", &x[..a], &x[b..])
        });
        // The body holds one paragraph plus one nested a level; both are replaced.
        let r = run(&path, "replace sl2.sh2 'one\ntwo\nthree'");
        assert!(r.starts_with("~ sl2.sh2 \"one\\ntwo\\nthree\""), "{r}");
        let lines = see_full(&path);
        for want in [
            format!("    p1{} \"one\"", f.p1_tag),
            format!("    p2{} \"two\"", f.p1_tag),
            format!("    p3{} \"three\"", f.p1_tag),
        ] {
            assert!(lines.contains(&want), "{}: {want} not in {lines:?}", f.name);
        }
        assert!(!lines.iter().any(|l| l.contains("North led")), "{}: {lines:?}", f.name);
        // The rest of the deck is as it was, and the field-free body is editable again.
        run(&path, "replace sl2.sh2 'solo'");
        assert!(see_full(&path).contains(&format!("  sh2 body{} \"solo\"", f.p1_tag)), "{}", f.name);
    }
}

#[test]
fn replace_a_paragraph_with_line_breaks_keeps_one_paragraph() {
    for f in FIXTURES {
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "replace sl3.sh4.p1 'one\ntwo'");
        let s = see_full(&path);
        assert!(s.contains(&"  sh4 box \"one\\ntwo\"".to_string()), "{}: {s:?}", f.name);
        assert!(content(&entries(&std::fs::read(&path).unwrap())).contains("<text:line-break/>"));
    }
}

#[test]
fn emptying_a_shape_keeps_its_formatting_slot() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl1.sh2 ''");
        e.assert_untouched_raw();
        assert!(e.see_after.contains(&"  sh2 subtitle".to_string()), "{}: {:?}", f.name, e.see_after);
        // Text can be put back.
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "replace sl1.sh2 ''");
        run(&path, "replace sl1.sh2 'Back'");
        assert!(see_full(&path).contains(&"  sh2 subtitle \"Back\"".to_string()), "{}", f.name);
    }
}

#[test]
fn text_put_back_into_an_emptied_paragraph_keeps_its_span_format() {
    // PowerPoint keeps the character format of a paragraph in an (empty) span.
    let (_dir, path) = tmp_copy(PPT);
    run(&path, "replace sl1.sh2 ''");
    run(&path, "replace sl1.sh2 'Back'");
    let xml = content(&entries(&std::fs::read(&path).unwrap()));
    let at = xml.find("Back").unwrap();
    assert!(xml[..at].rfind("<text:span").unwrap() > xml[..at].rfind("<text:p").unwrap(), "the text is not inside a span: {}", &xml[at.saturating_sub(200)..at + 20]);
}

#[test]
fn special_characters_round_trip() {
    for f in FIXTURES {
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "replace sl3.sh4 '  A & B <c> \"d\" Zürich 東京\ttab  '");
        let s = see_full(&path);
        assert!(s.contains(&"  sh4 box \"  A & B <c> \\\"d\\\" Zürich 東京\\ttab  \"".to_string()), "{}: {s:?}", f.name);
        let xml = content(&entries(&std::fs::read(&path).unwrap()));
        assert!(xml.contains("A &amp; B &lt;c&gt;"), "text is escaped");
        assert!(xml.contains("<text:tab/>") && xml.contains("<text:s text:c=\"2\"/>"), "tabs and spaces are written the ODF way");
    }
}

#[test]
fn edits_to_two_slides_in_one_batch() {
    for f in FIXTURES {
        let e = edit(f.path, "replace sl1.sh1 'Q4 review'; set sl3.sh2.r4.c1 'West'; replace sl2.notes 'n'");
        assert_eq!(e.changed_parts(), set(&[CONTENT]));
        e.assert_untouched_raw();
        assert_eq!(e.reply, format!("~ sl1.sh1 \"Q4 review\"\n~ sl3.sh2.r4.c1 \"West\"\n~ sl2.notes \"n\"\nsaved {}", f.name));
    }
}

#[test]
fn deleting_a_text_box() {
    for f in FIXTURES {
        let e = edit(f.path, "delete sl3.sh4");
        assert_eq!(e.reply, format!("- sl3.sh4\n· refs after sl3.sh4 shifted\nsaved {}", f.name));
        e.assert_untouched_raw();
        e.assert_confined(CONTENT, "page");
        assert!(e.see_after.contains(&"  sh4 group 2".to_string()), "{}: {:?}", f.name, e.see_after);
        let e = edit(f.path, "delete sl3.sh5.sh2");
        assert!(e.see_after.contains(&"  sh5 group 1".to_string()), "{}: {:?}", f.name, e.see_after);
    }
}

#[test]
fn an_empty_notes_placeholder_can_be_filled() {
    // LibreOffice keeps an empty notes frame on every slide; PowerPoint writes none.
    let e = edit(LO, "replace sl1.notes 'Welcome\nthe room'");
    e.assert_untouched_raw();
    e.assert_confined(CONTENT, "frame");
    assert!(e.see_after.contains(&"  notes".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"    p1 \"Welcome\"".to_string()) && e.see_after.contains(&"    p2 \"the room\"".to_string()));
    // The frame is no longer an empty placeholder, so a viewer shows its text.
    let (b, a) = (content(&e.before), content(&e.after));
    assert_eq!(b.matches("presentation:placeholder=\"true\"").count(), a.matches("presentation:placeholder=\"true\"").count() + 1);
    assert_eq!(focus(&tmp_copy(LO).1, "sl1.notes"), "notes");
    refuses(&tmp_copy(PPT).1, "replace sl1.notes 'x'", "no speaker notes");
}

#[test]
fn an_empty_text_shape_and_an_empty_cell_can_be_filled() {
    let (_d, p) = synth(&page(&format!(
        r#"<draw:frame presentation:class="subtitle" presentation:placeholder="true"><draw:text-box/></draw:frame><draw:frame><table:table><table:table-column/><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell/></table:table-row></table:table></draw:frame>{}"#,
        r#"<draw:custom-shape><svg:title/><svg:desc/><draw:enhanced-geometry draw:type="rectangle"/></draw:custom-shape>"#
    )));
    assert_eq!(see_full(&p), ["t.odp odp 1 slide", "sl1", "  sh1 subtitle", "  sh2 table 1x2", "    r1 a|", "  sh3 box"]);
    let e = edit_path(&p, "replace sl1.sh1 'Hello\nworld'; set sl1.sh2.r1.c2 'b'; replace sl1.sh3 'Shape text'");
    assert_eq!(e.reply, "~ sl1.sh1 \"Hello\\nworld\"\n~ sl1.sh2.r1.c2 \"b\"\n~ sl1.sh3 \"Shape text\"\nsaved t.odp");
    let xml = content(&e.after);
    assert!(!xml.contains("presentation:placeholder"), "{xml}");
    assert!(xml.contains("<draw:text-box><text:p>Hello</text:p><text:p>world</text:p></draw:text-box>"), "{xml}");
    assert!(xml.contains("<table:table-cell><text:p>b</text:p></table:table-cell>"), "{xml}");
    // In an autoshape the text comes before its geometry.
    assert!(xml.contains("<svg:desc/><text:p>Shape text</text:p><draw:enhanced-geometry"), "{xml}");
    assert!(e.see_after.contains(&"    r1 a|b".to_string()), "{:?}", e.see_after);
}

// ---------- refusals ----------

#[test]
fn refusals_change_nothing() {
    let cases = [
        ("sub sl2.sh2.p1 'Q3 ‹#›' 'x'", "can't be matched"),
        ("sub sl2.sh2.p1 'in Q3' 'a\\nb'", "line break"),
        ("sub sl2.sh1 'nothing like this' 'x'", "no match"),
        ("sub sl2.sh1 '' 'x'", "'old' text is empty"),
        ("replace sl2.sh2.p1 'x'", "holds a field"),
        ("replace sl2.sh2 'x'", "holds a field in sl2.sh2.p1"),
        ("set sl2.notes.p9 'x'", "no p9 in sl2.notes"),
        ("set sl2.sh2.p9 'x'", "no p9 in sl2.sh2"),
        ("delete sl1.sh1.p1", "only paragraph"),
        ("delete sl2", "can't be added, deleted"),
        ("add sl5", "can't be added, deleted"),
        ("duplicate sl1", "can't be added, deleted"),
        ("replace sl2 'x'", "is a slide"),
        ("insert sl2 'x'", "paragraph"),
        ("insert sl2.sh2 'x'", "paragraph"),
        ("style sl2.sh1 h1", "style isn't supported"),
        ("replace sl3.sh2 'x'", "set a cell instead"),
        ("replace sl3.sh3 'x'", "is a picture"),
        ("delete sl3.sh3", "is a picture"),
        ("delete sl3.sh2", "is a table"),
        ("delete sl3.sh5", "is a group"),
        ("replace sl3.sh5 'x'", "is a group"),
        ("sub sl3.sh3 'a' 'b'", "is a picture"),
        ("delete sl2.notes", "notes page"),
        ("delete sl3.sh2.r2.c3", "can't be deleted"),
        ("replace sl1.sh1 'a\u{1}b'", "control character"),
        ("replace sl1.sh1 'x'; replace sl9.sh1 'y'", "no sl9"),
        ("replace sl1.sh1 'x'; sub sl1.sh1 'Q3' 'Q4'", "edit the same element"),
        ("replace sl1.sh1 'x'; delete sl1.sh1.p1", "only paragraph"),
        ("replace layout1.sh1 'x'", "masters and layouts"),
        ("replace sl1.sh1", "usage"),
        ("frobnicate sl1", "unknown verb"),
    ];
    for f in FIXTURES {
        for (ops, msg) in cases {
            assert_unchanged_on_error(f.path, ops, msg);
        }
    }
    // The animation of the body is on the shape, so the shape stays; its paragraphs can still go.
    for f in FIXTURES {
        assert_unchanged_on_error(f.path, "delete sl2.sh2", "animated");
    }
}

#[test]
fn a_chart_or_object_is_read_only() {
    let chart = r#"<draw:frame draw:name="Chart 1" svg:width="2in" svg:height="1in"><draw:object xlink:href="./Object 1"/><draw:image xlink:href="./ObjectReplacements/Object 1"/></draw:frame>"#;
    let ole = r#"<draw:frame draw:name="Embedded"><draw:object-ole xlink:href="./Object 2"/></draw:frame>"#;
    let other = r#"<draw:frame draw:name="Clip"><draw:plugin xlink:href="a.wav"/></draw:frame>"#;
    let extra = r#"<manifest:file-entry manifest:full-path="Object 1/" manifest:media-type="application/vnd.oasis.opendocument.chart"/>"#;
    let (_d, p) = synth_with(MIME, &page(&format!("{chart}{ole}{other}")), extra);
    assert_eq!(
        see_full(&p),
        ["t.odp odp 1 slide", "sl1", "  sh1 chart name=\"Chart 1\"", "  sh2 object name=\"Embedded\"", "  sh3 frame name=\"Clip\""]
    );
    assert_eq!(focus(&p, "sl1.sh1"), "sh1 chart name=\"Chart 1\" 2.00x1.00in (read-only)");
    for (sh, what) in [("sh1", "a chart"), ("sh2", "an embedded object"), ("sh3", "a frame")] {
        refuses(&p, &format!("replace sl1.{sh} 'x'"), &format!("is {what}"));
        refuses(&p, &format!("sub sl1.{sh} 'a' 'b'"), "it has no text");
        refuses(&p, &format!("delete sl1.{sh}"), &format!("is {what}"));
    }
}

#[test]
fn a_cell_covered_by_a_merge_or_repeated_is_refused() {
    let cell = |t: &str| format!("<table:table-cell><text:p>{t}</text:p></table:table-cell>");
    let tbl = format!(
        r#"<draw:frame><table:table><table:table-column table:number-columns-repeated="3"/><table:table-row>{}{}{}</table:table-row><table:table-row table:number-rows-repeated="3"><table:table-cell table:number-columns-repeated="3"/></table:table-row><table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>wide</text:p></table:table-cell><table:covered-table-cell><text:p>hidden</text:p></table:covered-table-cell>{}</table:table-row><table:table-row><table:table-cell table:number-columns-repeated="2"><text:p>same</text:p></table:table-cell>{}</table:table-row></table:table></draw:frame>"#,
        cell("a"),
        cell("b"),
        cell("c"),
        cell("x"),
        cell("z")
    );
    let (_d, p) = synth(&page(&tbl));
    assert_eq!(
        see_full(&p),
        ["t.odp odp 1 slide", "sl1", "  sh1 table 6x3", "    r1 a|b|c", "    r2 ||", "    r3 ||", "    r4 ||", "    r5 wide|hidden|x", "    r6 same|same|z"]
    );
    for (ops, msg) in [
        ("set sl1.sh1.r2.c1 'q'", "repeated run of"),
        ("set sl1.sh1.r3.c3 'q'", "repeated run of"),
        ("set sl1.sh1.r5.c2 'q'", "covered by a merged cell"),
        ("set sl1.sh1.r5.c2.p1 'q'", "covered by a merged cell"),
        ("insert sl1.sh1.r5.c2.p1 'q'", "covered by a merged cell"),
        ("delete sl1.sh1.r5.c2.p1", "covered by a merged cell"),
        ("set sl1.sh1.r6.c1 'q'", "repeated run of"),
        ("set sl1.sh1.r6.c2.p1 'q'", "repeated run of"),
        ("sub sl1.sh1.r6.c1 'same' 'q'", "repeated run of"),
        ("sub sl1.sh1.r6.c1.p1 'same' 'q'", "repeated run of"),
        ("sub sl1.sh1.r5.c2 'hidden' 'q'", "no match"),
        ("set sl1.sh1.r7.c1 'q'", "no r7"),
        ("set sl1.sh1.r1.c4 'q'", "no c4"),
    ] {
        refuses(&p, ops, msg);
    }
    // The neighbours are fine; `sub *` and a whole-table `sub` skip the covered and repeated cells.
    let e = edit_path(&p, "set sl1.sh1.r5.c1 'WIDE'; set sl1.sh1.r6.c3 'Z'");
    assert!(e.see_after.contains(&"    r5 WIDE|hidden|x".to_string()), "{:?}", e.see_after);
    refuses(&p, "sub * 'same' 'q'", "no match");
    refuses(&p, "sub sl1.sh1 'hidden' 'q'", "no match");
    let e = edit_path(&p, "sub * 'a' 'A'");
    assert_eq!(e.reply, "~ sl1.sh1.r1.c1.p1 \"A\"\nsaved t.odp");
}

#[test]
fn text_that_animates_paragraph_by_paragraph_keeps_its_paragraphs() {
    let anim = |target: &str| {
        format!(
            r#"<anim:par presentation:node-type="timing-root"><anim:seq presentation:node-type="main-sequence"><anim:par><anim:set smil:targetElement="{target}" smil:attributeName="visibility" smil:to="visible"/></anim:par></anim:seq></anim:par>"#
        )
    };
    let body = text_frame("outline", r#"<text:p text:id="p1">one</text:p><text:p text:id="p2">two</text:p>"#);
    let (_d, p) = synth(&page(&format!("{body}{}", anim("p2"))));
    refuses(&p, "insert sl1.sh1.p1 'x'", "animates its paragraphs");
    refuses(&p, "delete sl1.sh1.p2", "animates paragraph by paragraph");
    refuses(&p, "replace sl1.sh1 'a\nb\nc'", "animates its paragraphs");
    refuses(&p, "delete sl1.sh1", "animated");
    // A same-size edit is safe, and so is a replace that keeps the paragraph count.
    let e = edit_path(&p, "replace sl1.sh1.p2 'three'");
    assert!(e.see_after.contains(&"    p2 \"three\"".to_string()), "{:?}", e.see_after);
    let e = edit_path(&p, "replace sl1.sh1 'x\ny'");
    assert!(e.see_after.contains(&"    p1 \"x\"".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"    p2 \"y\"".to_string()), "{:?}", e.see_after);
    // Each paragraph was rewritten where it stands: the ids the animation names survive.
    let x = content(&e.after);
    assert!(x.contains(r#"<text:p text:id="p1">x</text:p><text:p text:id="p2">y</text:p>"#), "{x}");
    assert!(x.contains(r#"smil:targetElement="p2""#));
    // The same for a table cell with animated paragraphs, and a mismatch is refused with a pointer.
    let cell = r#"<draw:frame><table:table><table:table-row><table:table-cell><text:p text:id="c1">a</text:p><text:p text:id="c2">b</text:p></table:table-cell></table:table-row></table:table></draw:frame>"#;
    let (_d, cp) = synth(&page(&format!("{cell}{}", anim("c2"))));
    refuses(&cp, "set sl1.sh1.r1.c1 'x\ny\nz'", "animates its paragraphs one by one; keep the paragraph count");
    let e = edit_path(&cp, "set sl1.sh1.r1.c1 'x\ny'");
    assert!(content(&e.after).contains(r#"<text:p text:id="c1">x</text:p><text:p text:id="c2">y</text:p>"#), "{}", content(&e.after));
    // The shape as a whole animated (an id on the frame): paragraphs are free, the shape is not deletable.
    let body = format!(r#"<draw:frame xml:id="f1" presentation:class="outline"><draw:text-box><text:p>one</text:p><text:p>two</text:p></draw:text-box></draw:frame>{}"#, anim("f1"));
    let (_d, p) = synth(&page(&body));
    refuses(&p, "delete sl1.sh1", "animated");
    let e = edit_path(&p, "insert sl1.sh1.p1 'mid'; delete sl1.sh1.p2");
    assert!(e.see_after.contains(&"    p1 \"one\"".to_string()) || e.see_after.iter().any(|l| l.contains("mid")), "{:?}", e.see_after);
    // The old `presentation:animations` names a shape by `draw:shape-id`.
    let body = format!(
        r#"{}<presentation:animations><presentation:show-shape draw:shape-id="s9"/></presentation:animations>"#,
        text_frame("", "<text:p>a</text:p>").replace("<draw:frame", r#"<draw:frame draw:id="s9""#)
    );
    let (_d, p) = synth(&page(&body));
    refuses(&p, "delete sl1.sh1", "animated");
}

#[test]
fn a_placeholder_with_an_empty_paragraph_stops_being_one_once_it_has_text() {
    let frame = |paras: &str| format!(r#"<draw:frame presentation:class="subtitle" presentation:placeholder="true"><draw:text-box>{paras}</draw:text-box></draw:frame>"#);
    let (_d, p) = synth(&page(&frame("<text:p/>")));
    assert_eq!(see_full(&p)[2], "  sh1 subtitle");
    // Whole shape, one paragraph, and an insert next to the empty paragraph all do it, once per frame.
    for ops in ["replace sl1.sh1 'Hi'", "replace sl1.sh1.p1 'Hi'", "insert sl1.sh1.p1 'Hi'", "replace sl1.sh1 'Hi'; insert sl1.sh1.p1 'More'"] {
        let (_d, p) = synth(&page(&frame("<text:p/>")));
        let e = edit_path(&p, ops);
        let x = content(&e.after);
        assert!(!x.contains("presentation:placeholder"), "{ops}: {x}");
        assert!(x.contains(">Hi<"), "{ops}: {x}");
    }
    // Emptying it again, or a no-text edit, leaves the placeholder alone.
    let (_d, p) = synth(&page(&frame("<text:p/>")));
    let e = edit_path(&p, "replace sl1.sh1 ''");
    assert!(content(&e.after).contains("presentation:placeholder=\"true\""));
    // PowerPoint writes placeholder="false": not touched.
    let (_dir, ppt) = tmp_copy(PPT);
    let e = edit_path(&ppt, "replace sl1.sh1 'x'");
    assert_eq!(content(&e.before).matches("presentation:placeholder=").count(), content(&e.after).matches("presentation:placeholder=").count());
}

#[test]
fn a_shape_with_a_connector_attached_is_not_deleted() {
    let (_dir, path) = variant(LO, |x| {
        x.replacen(r#"<draw:frame draw:style-name="gr4""#, r#"<draw:frame draw:id="id7" draw:style-name="gr4""#, 1)
            .replacen("</draw:g>", r#"</draw:g><draw:connector draw:start-shape="id7" svg:x1="1cm" svg:y1="1cm" svg:x2="2cm" svg:y2="2cm"><text:p/></draw:connector>"#, 1)
    });
    let lines = see_full(&path);
    assert!(lines.contains(&"  sh6 connector".to_string()), "{lines:?}");
    refuses(&path, "delete sl3.sh4", "connector attached");
    refuses(&path, "delete sl3.sh6", "is a connector");
    // Without the glue, the same box goes.
    let e = edit(LO, "delete sl3.sh4");
    assert!(!e.see_after.iter().any(|l| l.contains("Figures")));
}

#[test]
fn a_shape_without_text_is_filled_not_refused_and_has_nothing_to_sub() {
    let (_dir, path) = variant(LO, |x| x.replacen("<draw:text-box><text:p>Figures are unaudited</text:p></draw:text-box>", "<draw:text-box/>", 1));
    assert!(see_full(&path).contains(&"  sh4 box".to_string()));
    refuses(&path, "sub sl3.sh4 'a' 'b'", "no match");
    refuses(&path, "delete sl3.sh4.p1", "no p1 in sl3.sh4");
    let e = edit_path(&path, "replace sl3.sh4 'New text'");
    assert!(e.see_after.contains(&"  sh4 box \"New text\"".to_string()), "{:?}", e.see_after);
}

#[test]
fn the_last_shape_of_a_group_is_not_deleted() {
    for f in FIXTURES {
        let (_dir, path) = tmp_copy(f.path);
        run(&path, "delete sl3.sh5.sh2");
        let e = dry(&path, "delete sl3.sh5.sh1").unwrap_err();
        assert!(format!("{e:#}").contains("only shape in its group"), "{}: {e:#}", f.name);
    }
}

#[test]
fn hyperlinks_stay_on_their_own_text() {
    let (_dir, path) = variant(LO, |x| {
        x.replacen(
            "<text:p>Acme Corp</text:p>",
            r#"<text:p><text:a xlink:href="https://example.com" xlink:type="simple">Acme Corp</text:a></text:p>"#,
            1,
        )
    });
    let r = focus(&path, "sl1.sh2.p1");
    assert!(r.contains("link"), "{r}");
    // The run keeps its link when its text changes.
    let e = edit_path(&path, "replace sl1.sh2.p1 'Acme Inc'");
    assert_eq!(content(&e.after).matches("<text:a ").count(), 1);
    assert!(e.see_after.contains(&"  sh2 subtitle \"Acme Inc\"".to_string()), "{:?}", e.see_after);
    // New paragraphs and extra lines do not become links.
    let e = edit_path(&path, "insert sl1.sh2.p1 'More'");
    assert_eq!(content(&e.after).matches("<text:a ").count(), 1);
    let e = edit_path(&path, "replace sl1.sh2 'a\nb'");
    assert_eq!(content(&e.after).matches("<text:a ").count(), 1);
}

#[test]
fn fields_are_shown_and_never_dropped() {
    let (_d, p) = synth(&page(&text_frame(
        "",
        r#"<text:p>Page <text:page-number>3</text:page-number> of <text:page-count>9</text:page-count> on <text:date style:data-style-name="D1">01/02/2026</text:date> <text:file-name>f</text:file-name></text:p>"#,
    )));
    assert_eq!(see_full(&p)[2], "  sh1 box \"Page ‹#› of ‹field› on ‹date› ‹field›\"");
    refuses(&p, "replace sl1.sh1 'x'", "holds a field");
    refuses(&p, "sub sl1.sh1 '‹#›' 'x'", "can't be matched");
    refuses(&p, "sub sl1.sh1 'of 9' 'x'", "no match");
    let e = edit_path(&p, "sub sl1.sh1 'Page ' 'Slide '; sub sl1.sh1 ' of ' ' / '");
    assert_eq!(e.reply, "~ sl1.sh1.p1 \"Slide ‹#› / ‹field› on ‹date› ‹field›\"\nsaved t.odp");
    assert_eq!(content(&e.after).matches("<text:page-number>3</text:page-number>").count(), 1);
}

#[test]
fn tracked_changes_in_a_paragraph_are_not_edited() {
    let (_d, p) = synth(&page(&text_frame(
        "",
        r#"<text:p>a <text:change-start text:change-id="c1"/>b<text:change-end text:change-id="c1"/></text:p><text:p>other</text:p>"#,
    )));
    refuses(&p, "replace sl1.sh1.p1 'x'", "tracked changes");
    refuses(&p, "sub sl1.sh1.p1 'a' 'x'", "tracked changes");
    refuses(&p, "delete sl1.sh1.p1", "tracked changes");
    let e = edit_path(&p, "sub sl1.sh1.p2 'other' 'OTHER'");
    assert!(e.reply.starts_with("~ sl1.sh1.p2 \"OTHER\""), "{}", e.reply);
}

#[test]
fn nested_lists_and_sections_are_flattened_into_paragraphs() {
    let body = r#"<text:p>head</text:p><text:list><text:list-header><text:p>hd</text:p></text:list-header><text:list-item><text:p>a</text:p><text:p>a2</text:p><text:list><text:list-item><text:p>deep</text:p></text:list-item></text:list></text:list-item><text:list-item><text:p>b</text:p></text:list-item></text:list><text:p>tail</text:p>"#;
    let (_d, p) = synth(&page(&text_frame("outline", body)));
    assert_eq!(
        see_full(&p)[2..],
        [
            "  sh1 body",
            "    p1 \"head\"",
            "    p2 li \"hd\"",
            "    p3 li \"a\"",
            "    p4 li \"a2\"",
            "    p5 li2 \"deep\"",
            "    p6 li \"b\"",
            "    p7 \"tail\""
        ]
    );
    // Deleting the only paragraph of a list item takes the item, and the list once it is empty.
    let (_d, q1) = synth(&page(&text_frame("outline", body)));
    let e = edit_path(&q1, "delete sl1.sh1.p6; delete sl1.sh1.p5");
    let x = content(&e.after);
    assert!(!x.contains(">b<") && !x.contains(">deep<"), "{x}");
    assert_eq!(x.matches("<text:list>").count(), 1, "{x}");
    // A new item next to the first paragraph of an item is an item; next to the second it is a plain paragraph.
    let (_d, q2) = synth(&page(&text_frame("outline", body)));
    let e = edit_path(&q2, "insert sl1.sh1.p3 'new item'; insert sl1.sh1.p4 'new para'");
    let x = content(&e.after);
    assert!(x.contains("<text:list-item><text:p>new item</text:p></text:list-item>"), "{x}");
    assert!(x.contains("<text:p>a2</text:p><text:p>new para</text:p><text:list>"), "{x}");
    // Replacing a body with one line keeps the first paragraph and takes the rest, lists included.
    let (_d, q3) = synth(&page(&text_frame("outline", body)));
    let e = edit_path(&q3, "replace sl1.sh1 'only'");
    assert_eq!(e.see_after[2..], ["  sh1 body \"only\""]);
    let (_d, p) = synth(&page(&text_frame("", "<text:numbered-paragraph text:level=\"1\"><text:p>n</text:p></text:numbered-paragraph>")));
    refuses(&p, "insert sl1.sh1.p1 'x'", "numbered paragraph");
}

#[test]
fn a_deck_with_other_namespace_prefixes_reads_and_edits() {
    // A prefix is only a local alias.
    let xml = r#"<?xml version="1.0"?><o:document-content xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:d="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:p="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" xmlns:tb="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><o:body><o:presentation><d:page><d:frame p:class="title"><d:text-box><t:p>Hi<t:s/>there</t:p></d:text-box></d:frame><d:frame><tb:table><tb:table-row><tb:table-cell><t:p>c</t:p></tb:table-cell></tb:table-row></tb:table></d:frame><p:notes><d:frame p:class="notes"><d:text-box><t:p>n</t:p></d:text-box></d:frame></p:notes></d:page></o:presentation></o:body></o:document-content>"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alias.odp");
    std::fs::write(&path, zip_with(MIME, &manifest(MIME, ""), xml)).unwrap();
    assert_eq!(
        see_full(&path),
        ["alias.odp odp 1 slide", "sl1 \"Hi there\"", "  sh1 title \"Hi there\"", "  sh2 table 1x1", "    r1 c", "  notes \"n\""]
    );
    let e = edit_path(&path, "replace sl1.sh1 'Bye'; set sl1.sh2.r1.c1 'd'; replace sl1.notes 'm'; insert sl1.notes.p1 'k'");
    assert!(e.see_after.contains(&"sl1 \"Bye\"".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"    p2 \"k\"".to_string()), "{:?}", e.see_after);
    assert!(content(&e.after).contains("<t:p>Bye</t:p>"));
}

// ---------- the ops that must never touch what they don't name ----------

#[test]
fn dry_run_and_no_op_write_nothing() {
    for f in FIXTURES {
        let (_dir, path) = tmp_copy(f.path);
        let before = std::fs::read(&path).unwrap();
        let r = dry(&path, "replace sl1.sh1 'x'").unwrap();
        assert!(r.ends_with("dry run: nothing saved"), "{r}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let r = run(&path, "sub sl1.sh1 'Q3' 'Q3'");
        assert_eq!(r, "~ sl1.sh1.p1 \"Q3 review\"\nno changes; file not written", "{}", f.name);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Not even the temp file of an atomic save is left behind.
        common::no_temp_files(path.parent().unwrap());
    }
}

#[test]
fn save_to_another_file_leaves_the_original() {
    for f in FIXTURES {
        let (dir, path) = tmp_copy(f.path);
        let before = std::fs::read(&path).unwrap();
        let out = dir.path().join("copy.odp");
        let r = filecrew::run_do(&path, "replace sl1.sh1 'x'", &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
        assert!(r.ends_with("saved copy.odp"), "{r}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(see_full(&out).contains(&"  sh1 title \"x\"".to_string()));
    }
}

#[test]
fn a_long_batch_reply_is_cut_but_saved() {
    // 300 edits of one deck: the reply stays within the cap and the file holds every one.
    let (_d, p) = synth(
        &(1..=300)
            .map(|i| format!(r#"<draw:page draw:name="p{i}">{}</draw:page>"#, text_frame("title", &format!("<text:p>Slide {i}</text:p>"))))
            .collect::<String>(),
    );
    let ops: String = (1..=300).map(|i| format!("replace sl{i}.sh1 'Changed {i} {}'; ", "x".repeat(20))).collect();
    let r = run(&p, &ops);
    assert!(r.chars().count() <= filecrew::DEFAULT_BUDGET, "{}", r.chars().count());
    assert!(r.contains("more changes (all saved"), "{r}");
    let s = see_full(&p);
    assert_eq!(s[1], format!("sl1 \"Changed 1 {}\"", "x".repeat(20)));
    assert_eq!(s[s.len() - 2], format!("sl300 \"Changed 300 {}\"", "x".repeat(20)));
}

#[test]
fn a_big_deck_is_cut_to_the_budget_with_a_hint() {
    let (_d, p) = synth(
        &(1..=400)
            .map(|i| format!(r#"<draw:page draw:name="p{i}">{}</draw:page>"#, text_frame("title", &format!("<text:p>Slide {i}</text:p>"))))
            .collect::<String>(),
    );
    let cut = filecrew::see(&p, &SeeOpts::default()).unwrap();
    assert!(cut.chars().count() <= filecrew::DEFAULT_BUDGET + 100, "{}", cut.chars().count());
    let last = cut.lines().last().unwrap();
    assert!(last.starts_with("… +") && last.contains("more; see t.odp sl"), "{last}");
    let r = last.split("see t.odp ").nth(1).unwrap().split(' ').next().unwrap();
    assert!(r.contains(':'), "the hint names a range: {r}");
    assert!(focus(&p, r).starts_with("sl"), "{r}");
}

// ---------- LibreOffice and PowerPoint themselves ----------
// (run with `cargo test --test odp -- --ignored`; needs LibreOffice and PowerPoint)

const EDITS: &str = "set sl3.sh2.r2.c3 '41%'; replace sl1.sh1 'Q4 review (final)'; replace sl1.sh2 'Acme Corp\nInvestor update'; \
     sub sl2.sh2.p1 'grew 12%' 'grew 14%'; insert sl2.sh2.p1 'Added point'; delete sl2.sh2.p2; \
     replace sl2.notes 'Say it twice\nthen move on'; replace sl3.sh4 'Figures are audited'; \
     replace sl3.sh5.sh1 'Key'; delete sl3.sh5.sh2; insert sl3.sh2.r2.c1.p1 'Northwest'";

fn out_dir() -> PathBuf {
    let dir = PathBuf::from("target/odp-check");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn edited(fixture: &str, name: &str, ops: &str) -> PathBuf {
    let out = out_dir().join(name);
    filecrew::run_do(Path::new(fixture), ops, &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
    out
}

fn check(script: &str, files: &[&Path]) -> (bool, String) {
    let out = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-File", script])
        .args(files)
        .output()
        .expect("pwsh not found");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
#[ignore]
fn libreoffice_opens_edited_odp() {
    // A subtitle that is still an empty placeholder (an empty paragraph), filled in.
    let (_d, ph) = variant(LO, |x| {
        x.replacen(r#"presentation:class="subtitle"><draw:text-box><text:p>Acme Corp</text:p>"#, r#"presentation:class="subtitle" presentation:placeholder="true"><draw:text-box><text:p/>"#, 1)
    });
    let ph_src = out_dir().join("deck-placeholder.odp");
    std::fs::copy(&ph, &ph_src).unwrap();
    let files = [
        edited(ph_src.to_str().unwrap(), "deck-placeholder-edited.odp", "replace sl1.sh2 'Filled in'"),
        edited(LO, "deck-edited.odp", EDITS),
        edited(PPT, "deck-ppt-edited.odp", EDITS),
        edited(LO, "deck-notes-edited.odp", "replace sl1.notes 'Welcome'; replace sl4.sh1 'Backup (final)'; insert before sl2.sh2.p2 'Between'; delete sl3.sh4"),
    ];
    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    let (ok, text) = check("tests/lo-check.ps1", &refs);
    assert!(ok, "{text}");
    for want in [
        "deck-edited.odp slides=4",
        "deck-ppt-edited.odp slides=4",
        "[SubtitleShape] Filled in",
        "[TitleTextShape] Q4 review (final)",
        "[SubtitleShape] Acme Corp / Investor update",
        "Revenue grew 14% in Q3 <number> / Added point",
        "[notes] Say it twice / then move on",
        "[table] r2 North / Northwest|35%|41%",
        "[TextShape] Figures are audited",
        "sl4 hidden=True",
        "[notes] Welcome",
        "[TitleTextShape] Backup (final)",
    ] {
        assert!(text.contains(want), "LibreOffice did not read {want:?}:\n{text}");
    }
    // The deleted shape is gone from the third deck.
    let third = text.split("OK deck-notes-edited.odp").nth(1).unwrap();
    assert!(!third.contains("Figures are"), "{third}");
}

#[test]
#[ignore]
fn libreoffice_rejects_a_broken_odp() {
    // The check must fail on a file LibreOffice can't load, or it proves nothing.
    let bad = out_dir().join("broken.odp");
    let pkg = Package::open(Path::new(LO)).unwrap();
    let mut ch = Changes::default();
    ch.replaced.insert(CONTENT.into(), b"<office:document-content><oops></office:document-content>".to_vec());
    std::fs::write(&bad, pkg.rebuild(&ch).unwrap()).unwrap();
    let (ok, text) = check("tests/lo-check.ps1", &[&bad]);
    assert!(!ok && text.contains("FAIL"), "{text}");
}

#[test]
#[ignore]
fn powerpoint_opens_edited_odp() {
    let files = [edited(PPT, "deck-ppt-office.odp", EDITS), edited(LO, "deck-office.odp", EDITS)];
    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    let (ok, text) = check("tests/office-check.ps1", &refs);
    assert!(ok, "{text}");
    for want in [
        "slides=4",
        "[Title 1] Q4 review (final)",
        "[Subtitle 2] Acme Corp / Investor update",
        "Revenue grew 14% in Q3 2 / Added point",
        "[notes] Say it twice / then move on",
        "r2 North / Northwest|35%|41%",
        "] Figures are audited",
        "] Key",
        "sl4 hidden=True",
    ] {
        assert!(text.contains(want), "PowerPoint did not read {want:?}:\n{text}");
    }
}
