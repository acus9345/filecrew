//! Round-trip tests on a deck saved by real PowerPoint
//! (`tests/fixtures/make-fixtures.ps1 -Only pptx`).
//!
//! Each edit test changes a copy, saves it, reopens it and checks that:
//! - every ZIP entry not meant to change is byte-identical (compressed bytes
//!   and decompressed XML), in the same order;
//! - inside an edited part, the bytes that differ sit inside the one element
//!   the op targeted;
//! - `see --full` of the result differs from the original only where expected.
//!
//! A few edge cases (merged cells, per-paragraph animation, attached
//! connectors, templates, hyperlinks) are built by rewriting one part of the
//! fixture in memory, since PowerPoint's own output rarely has them.

mod common;

use common::{Edited, assert_rebuild_identical, assert_unchanged_on_error, edit, entries, see_full, set, tmp_copy};
use filecrew::xml::Doc;
use filecrew::{DoOpts, SeeOpts};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

const DECK: &str = "tests/fixtures/deck.pptx";
const S1: &str = "ppt/slides/slide1.xml";
const S2: &str = "ppt/slides/slide2.xml";
const S3: &str = "ppt/slides/slide3.xml";
const NOTES1: &str = "ppt/notesSlides/notesSlide1.xml";

fn run(path: &Path, ops: &str) -> String {
    filecrew::run_do(path, ops, &DoOpts { dry: false, out: None }).unwrap()
}

fn focus(path: &Path, r: &str) -> String {
    filecrew::see(path, &SeeOpts { focus: Some(r.into()), ..Default::default() }).unwrap()
}

fn text_of(e: &Edited, part: &str) -> String {
    String::from_utf8(Edited::part(&e.after, part).data.clone()).unwrap()
}

/// A copy of the deck with some parts rewritten: `f(part name, text)` returns
/// the new text of a part, or `None` to keep it.
fn variant(f: impl Fn(&str, &str) -> Option<String>) -> (tempfile::TempDir, PathBuf) {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for e in entries(&std::fs::read(DECK).unwrap()) {
        w.start_file(e.name.clone(), SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated))
            .unwrap();
        let text = (e.name.ends_with(".xml") || e.name.ends_with(".rels")).then(|| String::from_utf8_lossy(&e.data).into_owned());
        match text.and_then(|t| f(&e.name, &t)) {
            Some(new) => w.write_all(new.as_bytes()).unwrap(),
            None => w.write_all(&e.data).unwrap(),
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("variant.pptx");
    std::fs::write(&path, w.finish().unwrap().into_inner()).unwrap();
    (dir, path)
}

/// Like [`Edited::assert_confined`], but the element must also sit directly in a `<parent>`.
fn assert_confined_in(e: &Edited, part: &str, local: &str, parent: &str) {
    let old = &Edited::part(&e.before, part).data;
    let new = &Edited::part(&e.after, part).data;
    let pre = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
    let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (start, end) = (pre, old.len() - suf);
    let doc = Doc::parse(old).unwrap();
    let inside = (0..doc.nodes.len()).any(|i| {
        let n = doc.node(i);
        n.local() == local && n.start <= start && end <= n.end && n.parent.is_some_and(|p| doc.node(p).local() == parent)
    });
    assert!(inside, "{part}: change at bytes {start}..{end} is not inside a <{local}> in a <{parent}>");
}

// ---------- package ----------

#[test]
fn rebuild_without_changes_is_identical() {
    assert_rebuild_identical(DECK);
}

#[test]
fn template_and_slideshow_extensions_are_refused() {
    for f in ["deck.potx", "deck.ppsx"] {
        let e = filecrew::see(Path::new(f), &SeeOpts::default()).unwrap_err().to_string();
        assert!(e.contains("unsupported file type") || e.contains("not supported"), "{f}: {e}");
    }
}

#[test]
fn a_template_saved_as_pptx_is_refused() {
    let (_dir, path) = variant(|name, t| {
        (name == "[Content_Types].xml").then(|| t.replace("presentationml.presentation.main+xml", "presentationml.template.main+xml"))
    });
    let e = filecrew::see(&path, &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("a template") && e.contains(".pptx"), "{e}");
    let e = filecrew::run_do(&path, "replace sl1.sh1 'x'", &DoOpts { dry: true, out: None }).unwrap_err().to_string();
    assert!(e.contains("a template"), "{e}");
}

// ---------- see ----------

#[test]
fn see_lists_slides_shapes_tables_and_notes() {
    let lines = see_full(Path::new(DECK));
    let want = [
        "deck.pptx pptx 4 slides",
        "sl1 \"Q3 review\"",
        "  sh1 title \"Q3 review\"",
        "  sh2 subTitle \"Acme Corp\"",
        "sl2 \"Results\"",
        "  sh1 title \"Results\"",
        "  sh2 body",
        "    p1 \"Revenue grew 12% in Q3 ‹#›\"",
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
    assert_eq!(lines, want);
}

#[test]
fn see_focus_shows_runs_cells_pictures_groups_and_notes() {
    let p = Path::new(DECK);
    assert_eq!(
        focus(p, "sl2.sh2.p1"),
        "p1 \"Revenue grew 12% in Q3 ‹#›\"\n  runs \"Revenue grew \" \"12%\"[b] \" in Q3 \" ‹#›"
    );
    assert_eq!(focus(p, "sl2.sh2").lines().next(), Some("sh2 body"));
    assert!(focus(p, "sl2.sh2").contains("  p2 li2 \"North led\""));
    assert_eq!(focus(p, "sl3.sh2.r2.c3"), "p1 \"38%\"");
    assert_eq!(focus(p, "SL3.SH2.R2.C3.P1"), "p1 \"38%\"");
    assert_eq!(focus(p, "sl3.sh2").lines().next(), Some("sh2 table 4 rows"));
    assert_eq!(focus(p, "sl3.sh3"), "sh3 pic \"Bar chart of Q3\" name=\"Picture 4\" 1.67x0.83in");
    assert_eq!(focus(p, "sl3.sh5"), "sh5 group 2\n  sh5.sh1 box \"Legend\"\n  sh5.sh2 box");
    assert_eq!(focus(p, "sl3.sh5.sh1"), "sh5.sh1 box\n  p1 \"Legend\"");
    assert_eq!(focus(p, "sl2.notes"), "notes\n  p1 \"Mention the North figure\"");
    assert_eq!(focus(p, "sl2.notes.p1"), "p1 \"Mention the North figure\"");
    // A range reads like the overview, without the header.
    let r = focus(p, "sl3:sl4");
    assert!(r.starts_with("sl3 \"Regional numbers\"") && r.ends_with("  sh1 title \"Backup\""), "{r}");
}

#[test]
fn see_hint_points_at_the_first_slide_left_out() {
    let p = Path::new(DECK);
    let cut = filecrew::see(p, &SeeOpts { budget: 330, ..Default::default() }).unwrap();
    let last = cut.lines().last().unwrap();
    assert!(last.starts_with("… +") && last.contains("more; see deck.pptx sl") && last.ends_with(" or --full"), "{last}");
    // The ref in the hint is one `see` accepts.
    let r = last.split("see deck.pptx ").nth(1).unwrap().split(' ').next().unwrap();
    let rest = focus(p, r);
    assert!(rest.starts_with("sl"), "{rest}");
}

#[test]
fn see_refs_that_do_not_exist_say_why() {
    let p = Path::new(DECK);
    let err = |r: &str| filecrew::see(p, &SeeOpts { focus: Some(r.into()), ..Default::default() }).unwrap_err().to_string();
    assert!(err("sl9").contains("deck has 4 slides"));
    assert!(err("sl1.sh9").contains("no sh9 in sl1"));
    assert!(err("sl3.sh3.p1").contains("is a picture"));
    assert!(err("sl4.notes").contains("no speaker notes"));
    assert!(err("sl2.sh1.sh1").contains("not a group"));
    assert!(err("p3").contains("bad ref"));
    assert!(err("layout1").contains("masters and layouts"));
    assert!(err("sl3.sh2.r9.c1").contains("no r9"));
    assert!(err("sl5:sl6").contains("bad range"));
}

// ---------- edits ----------

#[test]
fn set_table_cell() {
    let e = edit(DECK, "set sl3.sh2.r2.c3 '41%'");
    assert_eq!(e.reply, "~ sl3.sh2.r2.c3 \"41%\"\nsaved deck.pptx");
    assert_eq!(e.changed_parts(), set(&[S3]));
    e.assert_untouched_raw();
    e.assert_confined(S3, "tc");
    assert_eq!(e.see_diff(), (vec!["    r2 North|35%|38%".into()], vec!["    r2 North|35%|41%".into()]));
}

#[test]
fn replace_title_leaves_the_package_alone() {
    let e = edit(DECK, "replace sl2.sh1 'Results (final)'");
    assert_eq!(e.changed_parts(), set(&[S2]));
    e.assert_untouched_raw();
    e.assert_confined(S2, "sp");
    // The title list in docProps/app.xml goes stale; filecrew doesn't touch it.
    for part in ["ppt/presentation.xml", "docProps/app.xml"] {
        assert_eq!(Edited::part(&e.before, part).raw, Edited::part(&e.after, part).raw, "{part} changed");
    }
    assert_eq!(
        e.see_diff(),
        (
            vec!["sl2 \"Results\"".into(), "  sh1 title \"Results\"".into()],
            vec!["sl2 \"Results (final)\"".into(), "  sh1 title \"Results (final)\"".into()]
        )
    );
}

#[test]
fn set_works_on_shapes_and_paragraphs_too() {
    let e = edit(DECK, "set sl1.sh2 'Acme Inc'; set sl3.sh4.p1 'Audited'");
    e.assert_untouched_raw();
    assert_eq!(e.changed_parts(), set(&[S1, S3]));
    assert!(e.see_after.contains(&"  sh2 subTitle \"Acme Inc\"".to_string()));
    assert!(e.see_after.contains(&"  sh4 box \"Audited\"".to_string()));
}

#[test]
fn sub_across_runs_keeps_run_formatting_and_the_field() {
    let e = edit(DECK, "sub sl2.sh2.p1 'grew 12%' 'grew 14%'");
    assert_eq!(e.reply, "~ sl2.sh2.p1 \"Revenue grew 14% in Q3 ‹#›\"\nsaved deck.pptx");
    assert_eq!(e.changed_parts(), set(&[S2]));
    e.assert_untouched_raw();
    e.assert_confined(S2, "p");
    assert!(text_of(&e, S2).contains("type=\"slidenum\""), "the slide-number field is gone");
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "sub sl2.sh2.p1 'grew 12%' 'grew 14%'");
    let f = focus(&path, "sl2.sh2.p1");
    assert!(f.contains("\"14%\"[b]"), "bold run lost: {f}");
    assert!(f.contains("‹#›"), "{f}");
}

#[test]
fn sub_everywhere_skips_the_notes() {
    let e = edit(DECK, "sub * 'North' 'Northeast'");
    assert_eq!(e.changed_parts(), set(&[S2, S3]), "notesSlide1 must stay as it was");
    e.assert_untouched_raw();
    assert_eq!(e.reply, "~ sl2.sh2.p2 \"Northeast led\"\n~ sl3.sh2.r2.c1.p1 \"Northeast\"\nsaved deck.pptx");
    assert!(e.see_after.contains(&"  notes \"Mention the North figure\"".to_string()));
    // On the notes themselves it works when asked.
    let e = edit(DECK, "sub sl2.notes 'North' 'South'");
    assert_eq!(e.changed_parts(), set(&[NOTES1]));
}

#[test]
fn sub_on_a_slide_a_shape_a_table_and_a_group() {
    let e = edit(DECK, "sub sl3 'Legend' 'Key'");
    assert_eq!(e.changed_parts(), set(&[S3]));
    assert!(e.see_after.contains(&"    sh5.sh1 box \"Key\"".to_string()));
    let e = edit(DECK, "sub sl3.sh2 '%' ' pct'");
    e.assert_confined(S3, "tbl");
    assert!(e.see_after.contains(&"    r4 East|22 pct|24 pct".to_string()), "{:?}", e.see_after);
    let e = edit(DECK, "sub sl3.sh5 'Legend' 'Key'");
    assert!(e.reply.starts_with("~ sl3.sh5.sh1.p1 \"Key\""), "{}", e.reply);
}

#[test]
fn stacked_subs_report_the_paragraph_once() {
    let e = edit(DECK, "sub sl2.sh2.p1 'grew' 'rose'; sub sl2.sh2.p1 '12%' '14%'");
    e.assert_untouched_raw();
    assert_eq!(e.reply, "~ sl2.sh2.p1 \"Revenue rose 14% in Q3 ‹#›\"\nsaved deck.pptx");
}

#[test]
fn notes_edit_touches_only_the_notes_page() {
    let e = edit(DECK, "replace sl2.notes 'Say it twice'");
    assert_eq!(e.changed_parts(), set(&[NOTES1]));
    e.assert_untouched_raw();
    e.assert_confined(NOTES1, "sp");
    assert_eq!(
        e.see_diff(),
        (vec!["  notes \"Mention the North figure\"".into()], vec!["  notes \"Say it twice\"".into()])
    );
    // The slide-number placeholder on the notes page is still there.
    assert!(text_of(&e, NOTES1).contains("type=\"slidenum\""));
    let e = edit(DECK, "replace sl2.notes.p1 'Again'");
    assert_eq!(e.changed_parts(), set(&[NOTES1]));
}

#[test]
fn insert_and_delete_paragraphs() {
    let e = edit(DECK, "insert sl2.sh2.p1 'Added point'");
    assert_eq!(e.reply, "+ sl2.sh2.p2 \"Added point\"\n· refs after sl2.sh2.p1 shifted\nsaved deck.pptx");
    assert_eq!(e.changed_parts(), set(&[S2]));
    e.assert_untouched_raw();
    e.assert_confined(S2, "txBody");
    assert!(e.see_after.contains(&"    p2 \"Added point\"".to_string()));
    assert!(e.see_after.contains(&"    p3 li2 \"North led\"".to_string()));
    // The new paragraph is shaped like the one it follows (and has no field).
    let s = text_of(&e, S2);
    assert_eq!(s.matches("type=\"slidenum\"").count(), 1);

    let e = edit(DECK, "insert before sl2.sh2.p2 'Between'");
    assert!(e.reply.starts_with("+ sl2.sh2.p2 \"Between\""), "{}", e.reply);
    // Inserting before the level-2 paragraph copies its level.
    assert!(e.see_after.contains(&"    p2 li2 \"Between\"".to_string()), "{:?}", e.see_after);

    let e = edit(DECK, "delete sl2.sh2.p2");
    assert_eq!(e.reply, "- sl2.sh2.p2\nsaved deck.pptx");
    e.assert_untouched_raw();
    e.assert_confined(S2, "txBody");
    assert!(e.see_after.contains(&"  sh2 body \"Revenue grew 12% in Q3 ‹#›\"".to_string()), "{:?}", e.see_after);
}

#[test]
fn insert_after_a_table_cell_paragraph_and_in_notes() {
    let e = edit(DECK, "insert sl3.sh2.r2.c1.p1 'Northwest'");
    assert!(e.reply.starts_with("+ sl3.sh2.r2.c1.p2 \"Northwest\""), "{}", e.reply);
    assert!(e.see_after.contains(&"    r2 North Northwest|35%|38%".to_string()), "{:?}", e.see_after);
    let e = edit(DECK, "insert sl2.notes.p1 'Second note'");
    assert_eq!(e.changed_parts(), set(&[NOTES1]));
    assert!(e.reply.starts_with("+ sl2.notes.p2 \"Second note\""), "{}", e.reply);
}

#[test]
fn group_child_edit_stays_inside_its_shape() {
    let e = edit(DECK, "replace sl3.sh5.sh1 'Key'");
    assert_eq!(e.reply, "~ sl3.sh5.sh1 \"Key\"\nsaved deck.pptx");
    e.assert_untouched_raw();
    assert_confined_in(&e, S3, "sp", "grpSp");
    assert_eq!(e.see_diff(), (vec!["    sh5.sh1 box \"Legend\"".into()], vec!["    sh5.sh1 box \"Key\"".into()]));
}

#[test]
fn replace_a_shape_with_several_lines() {
    let e = edit(DECK, "replace sl3.sh4 'Figures are audited\nSee the notes'");
    e.assert_untouched_raw();
    e.assert_confined(S3, "txBody");
    assert!(e.see_after.contains(&"  sh4 box".to_string()), "{:?}", e.see_after);
    assert!(e.see_after.contains(&"    p1 \"Figures are audited\"".to_string()));
    assert!(e.see_after.contains(&"    p2 \"See the notes\"".to_string()));
    // And back to one line.
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "replace sl3.sh4 'a\nb\nc'");
    run(&path, "replace sl3.sh4 'only'");
    assert!(see_full(&path).contains(&"  sh4 box \"only\"".to_string()));
}

#[test]
fn replace_a_paragraph_with_line_breaks_keeps_one_paragraph() {
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "replace sl3.sh4.p1 'one\ntwo'");
    let s = see_full(&path);
    assert!(s.contains(&"  sh4 box \"one\\ntwo\"".to_string()), "{s:?}");
}

#[test]
fn emptying_a_shape_keeps_its_formatting_slot() {
    let e = edit(DECK, "replace sl1.sh2 ''");
    e.assert_untouched_raw();
    assert!(e.see_after.contains(&"  sh2 subTitle".to_string()), "{:?}", e.see_after);
    // Text can be put back.
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "replace sl1.sh2 ''");
    run(&path, "replace sl1.sh2 'Back'");
    assert!(see_full(&path).contains(&"  sh2 subTitle \"Back\"".to_string()));
}

#[test]
fn special_characters_round_trip() {
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "replace sl3.sh4 '  A & B <c> \"d\" Zürich 東京\ttab  '");
    let s = see_full(&path);
    assert!(s.contains(&"  sh4 box \"  A & B <c> \\\"d\\\" Zürich 東京\\ttab  \"".to_string()), "{s:?}");
    let bytes = std::fs::read(&path).unwrap();
    let slide = String::from_utf8(entries(&bytes).into_iter().find(|e| e.name == S3).unwrap().data).unwrap();
    assert!(slide.contains("  A &amp; B &lt;c&gt;"), "text is escaped");
}

#[test]
fn edits_to_two_slides_in_one_batch() {
    let e = edit(DECK, "replace sl1.sh1 'Q4 review'; set sl3.sh2.r4.c1 'West'; replace sl2.notes 'n'");
    assert_eq!(e.changed_parts(), set(&[S1, S3, NOTES1]));
    e.assert_untouched_raw();
    assert_eq!(e.reply, "~ sl1.sh1 \"Q4 review\"\n~ sl3.sh2.r4.c1 \"West\"\n~ sl2.notes \"n\"\nsaved deck.pptx");
}

#[test]
fn deleting_a_text_box() {
    let e = edit(DECK, "delete sl3.sh4");
    assert_eq!(e.reply, "- sl3.sh4\n· refs after sl3.sh4 shifted\nsaved deck.pptx");
    e.assert_untouched_raw();
    e.assert_confined(S3, "spTree");
    assert!(e.see_after.contains(&"  sh4 group 2".to_string()), "{:?}", e.see_after);
    let e = edit(DECK, "delete sl3.sh5.sh2");
    assert!(e.see_after.contains(&"  sh5 group 1".to_string()), "{:?}", e.see_after);
}

// ---------- refusals ----------

#[test]
fn refusals_change_nothing() {
    let cases = [
        ("sub sl2.sh2.p1 'Q3 ‹#›' 'x'", "can't be matched"),
        ("sub sl2.sh2.p1 'in Q3' 'a\\nb'", "line break"),
        ("sub sl2.sh1 'nothing like this' 'x'", "no match"),
        ("replace sl2.sh2.p1 'x'", "holds a field"),
        ("replace sl2.sh2 'x'", "holds a field in sl2.sh2.p1"),
        ("set sl2.notes.p9 'x'", "no p9 in sl2.notes"),
        ("set sl2.sh2.p9 'x'", "no p9 in sl2.sh2"),
        ("delete sl2.sh2", "animated"),
        ("delete sl1.sh1.p1", "only paragraph"),
        ("delete sl2", "can't be added, deleted"),
        ("add sl5", "can't be added, deleted"),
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
        ("delete sl2.notes", "notes page"),
        ("delete sl3.sh2.r2.c3", "can't be deleted"),
        ("replace sl4.notes 'x'", "no speaker notes"),
        ("replace sl1.sh1 'a\u{1}b'", "control character"),
        ("replace sl1.sh1 'x'; replace sl9.sh1 'y'", "no sl9"),
        ("replace sl1.sh1 'x'; sub sl1.sh1 'Q3' 'Q4'", "edit the same element"),
        ("replace sl1.sh1 'x'; delete sl1.sh1.p1", "only paragraph"),
        ("replace layout1.sh1 'x'", "masters and layouts"),
        ("replace sl1.sh1", "usage"),
        ("frobnicate sl1", "unknown verb"),
    ];
    for (ops, msg) in cases {
        assert_unchanged_on_error(DECK, ops, msg);
    }
}

#[test]
fn a_chart_picture_or_frame_is_never_edited() {
    // The fixture has no chart, so rebuild one: an existing frame is re-labelled as a chart.
    let (_dir, path) = variant(|name, t| {
        (name == S3).then(|| t.replace("http://schemas.openxmlformats.org/drawingml/2006/table", "http://schemas.openxmlformats.org/drawingml/2006/chart"))
    });
    let lines = see_full(&path);
    assert!(lines.contains(&"  sh2 chart name=\"Table 2\"".to_string()), "{lines:?}");
    assert_unchanged_on_error(path.to_str().unwrap(), "replace sl3.sh2 'x'", "is a chart");
    assert_unchanged_on_error(path.to_str().unwrap(), "sub sl3.sh2 'North' 'x'", "is a chart");
    assert_unchanged_on_error(path.to_str().unwrap(), "delete sl3.sh2", "is a chart");
}

#[test]
fn a_cell_covered_by_a_merge_is_refused() {
    let (_dir, path) = variant(|name, t| {
        (name == S3).then(|| {
            t.replace(
                "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"en-US\" altLang=\"zh-HK\"/><a:t>38%",
                "<a:tc hMerge=\"1\"><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"en-US\" altLang=\"zh-HK\"/><a:t>38%",
            )
        })
    });
    let p = path.to_str().unwrap();
    assert_unchanged_on_error(p, "set sl3.sh2.r2.c3 'x'", "covered by a merged cell");
    assert_unchanged_on_error(p, "set sl3.sh2.r2.c3.p1 'x'", "covered by a merged cell");
    assert_unchanged_on_error(p, "insert sl3.sh2.r2.c3.p1 'x'", "covered by a merged cell");
    assert_unchanged_on_error(p, "sub sl3.sh2.r2.c3 '38' 'x'", "no match");
    // The neighbours are fine, and `sub *` skips the covered cell.
    let e = edit(p, "set sl3.sh2.r2.c2 '36%'");
    assert!(e.see_after.contains(&"    r2 North|36%|38%".to_string()), "{:?}", e.see_after);
    let e = edit(p, "sub * '%' ' pct'");
    assert!(e.see_after.contains(&"    r2 North|35 pct|38%".to_string()), "{:?}", e.see_after);
}

#[test]
fn text_that_animates_paragraph_by_paragraph_keeps_its_paragraphs() {
    let (_dir, path) = variant(|name, t| {
        (name == S2).then(|| {
            t.replace("<p:spTgt spid=\"3\"/>", "<p:spTgt spid=\"3\"><p:txEl><p:pRg st=\"0\" end=\"0\"/></p:txEl></p:spTgt>")
        })
    });
    let p = path.to_str().unwrap();
    assert_unchanged_on_error(p, "insert sl2.sh2.p1 'x'", "animates its paragraphs");
    assert_unchanged_on_error(p, "delete sl2.sh2.p2", "animates paragraph by paragraph");
    // A same-size edit of a paragraph is safe.
    let e = edit(p, "replace sl2.sh2.p2 'South led'");
    assert!(e.see_after.contains(&"    p2 li2 \"South led\"".to_string()));
}

#[test]
fn a_shape_with_a_connector_attached_is_not_deleted() {
    let (_dir, path) = variant(|name, t| {
        (name == S3).then(|| {
            t.replace(
                "</p:spTree>",
                "<p:cxnSp><p:nvCxnSpPr><p:cNvPr id=\"20\" name=\"Connector 19\"/><p:cNvCxnSpPr><a:stCxn id=\"6\" idx=\"0\"/></p:cNvCxnSpPr><p:nvPr/></p:nvCxnSpPr><p:spPr/></p:cxnSp></p:spTree>",
            )
        })
    });
    let lines = see_full(&path);
    assert!(lines.contains(&"  sh6 connector".to_string()), "{lines:?}");
    assert_unchanged_on_error(path.to_str().unwrap(), "delete sl3.sh4", "connector attached");
    assert_unchanged_on_error(path.to_str().unwrap(), "delete sl3.sh6", "is a connector");
}

#[test]
fn a_shape_without_a_text_body_is_refused() {
    let (_dir, path) = variant(|name, t| {
        (name == S3).then(|| {
            let start = t.find("<p:txBody><a:bodyPr vert=\"horz\"").unwrap();
            let end = start + t[start..].find("</p:txBody>").unwrap() + "</p:txBody>".len();
            format!("{}{}", &t[..start], &t[end..])
        })
    });
    assert_unchanged_on_error(path.to_str().unwrap(), "replace sl3.sh4 'x'", "no text body");
    assert_unchanged_on_error(path.to_str().unwrap(), "sub sl3.sh4 'a' 'b'", "no match");
}

#[test]
fn the_last_shape_of_a_group_is_not_deleted() {
    let (_dir, path) = tmp_copy(DECK);
    run(&path, "delete sl3.sh5.sh2");
    let e = filecrew::run_do(&path, "delete sl3.sh5.sh1", &DoOpts { dry: true, out: None }).unwrap_err();
    assert!(format!("{e:#}").contains("only shape in its group"), "{e:#}");
}

#[test]
fn hyperlinks_stay_on_their_own_text() {
    let (_dir, path) = variant(|name, t| {
        (name == S1).then(|| {
            t.replace(
                "<a:rPr lang=\"en-US\" altLang=\"zh-HK\"/><a:t>Acme Corp",
                "<a:rPr lang=\"en-US\" altLang=\"zh-HK\"><a:hlinkClick r:id=\"rId9\"/></a:rPr><a:t>Acme Corp",
            )
        })
    });
    let p = path.to_str().unwrap();
    assert!(focus(&path, "sl1.sh2.p1").contains("link"), "{}", focus(&path, "sl1.sh2.p1"));
    // The run keeps its link when its text changes.
    let e = edit(p, "replace sl1.sh2.p1 'Acme Inc'");
    assert_eq!(text_of(&e, S1).matches("hlinkClick").count(), 1);
    // New paragraphs and extra lines do not become links.
    let e = edit(p, "insert sl1.sh2.p1 'More'");
    assert_eq!(text_of(&e, S1).matches("hlinkClick").count(), 1);
    let e = edit(p, "replace sl1.sh2 'a\nb'");
    assert_eq!(text_of(&e, S1).matches("hlinkClick").count(), 1);
}

#[test]
fn dry_run_and_no_op_write_nothing() {
    let (_dir, path) = tmp_copy(DECK);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "replace sl1.sh1 'x'", &DoOpts { dry: true, out: None }).unwrap();
    assert!(r.ends_with("dry run: nothing saved"), "{r}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let r = run(&path, "sub sl1.sh1 'Q3' 'Q3'");
    assert_eq!(r, "~ sl1.sh1.p1 \"Q3 review\"\nno changes; file not written");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn save_to_another_file_leaves_the_original() {
    let (dir, path) = tmp_copy(DECK);
    let before = std::fs::read(&path).unwrap();
    let out = dir.path().join("copy.pptx");
    let r = filecrew::run_do(&path, "replace sl1.sh1 'x'", &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
    assert!(r.ends_with("saved copy.pptx"), "{r}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(see_full(&out).contains(&"  sh1 title \"x\"".to_string()));
}

// ---------- PowerPoint itself (run with `cargo test --test pptx -- --ignored`, needs PowerPoint) ----------

#[test]
#[ignore]
fn office_opens_edited_pptx() {
    let dir = PathBuf::from("target/office-check");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("deck-edited.pptx");
    filecrew::run_do(
        Path::new(DECK),
        "set sl3.sh2.r2.c3 '41%'; replace sl1.sh1 'Q4 review (final)'; replace sl1.sh2 'Acme Corp\nInvestor update'; \
         sub sl2.sh2.p1 'grew 12%' 'grew 14%'; insert sl2.sh2.p1 'Added point'; delete sl2.sh2.p2; \
         replace sl2.notes 'Say it twice\nthen move on'; replace sl3.sh4 'Figures are audited'; \
         replace sl3.sh5.sh1 'Key'; delete sl3.sh5.sh2; insert sl3.sh2.r2.c1.p1 'Northwest'",
        &DoOpts { dry: false, out: Some(out.clone()) },
    )
    .unwrap();
    let res = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-File", "tests/office-check.ps1"])
        .arg(&out)
        .output()
        .expect("pwsh not found");
    let text = String::from_utf8_lossy(&res.stdout);
    assert!(res.status.success(), "{text}");
    for want in [
        "slides=4",
        "[Title 1] Q4 review (final)",
        "[Subtitle 2] Acme Corp / Investor update",
        "[Content Placeholder 2] Revenue grew 14% in Q3 2 / Added point",
        "[notes] Say it twice / then move on",
        "r2 North / Northwest|35%|41%",
        "[TextBox 5] Figures are audited",
        "[Group 8/Rectangle 6] Key",
        "sl4 hidden=True",
    ] {
        assert!(text.contains(want), "PowerPoint did not read {want:?}:\n{text}");
    }
}

/// Each delete alone is fine, but PowerPoint can't open text without a paragraph.
#[test]
fn a_batch_cannot_delete_every_paragraph_of_a_text() {
    assert_unchanged_on_error(DECK, "delete sl2.sh2.p1; delete sl2.sh2.p2", "op 2 `delete sl2.sh2.p2`: this batch deletes every paragraph");
    let e = edit(DECK, "insert sl2.sh2.p2 'New'; delete sl2.sh2.p1; delete sl2.sh2.p2");
    assert!(e.reply.contains("\"New\""), "{}", e.reply);
}
