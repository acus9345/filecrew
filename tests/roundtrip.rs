//! Round-trip tests on files saved by real Word and Excel
//! (`tests/fixtures/make-fixtures.ps1`).
//!
//! Each test edits a copy, saves it, reopens it and checks that:
//! - every ZIP entry not meant to change is byte-identical (compressed bytes
//!   and decompressed XML), in the same order;
//! - inside an edited part, the bytes that differ sit inside the one element
//!   the op targeted (everything around it is byte-identical);
//! - `see --full` of the result differs from the original only where expected.

mod common;

use common::{Edited, assert_rebuild_identical, assert_unchanged_on_error, edit, set, tmp_copy};
use filecrew::{DoOpts, SeeOpts};
use std::path::{Path, PathBuf};

const DOCX: &str = "tests/fixtures/report.docx";
const XLSX: &str = "tests/fixtures/book.xlsx";

// ---------- package ----------

#[test]
fn rebuild_without_changes_is_identical() {
    for f in [DOCX, XLSX] {
        assert_rebuild_identical(f);
    }
}

/// The fixtures are public. Excel stores the folder it saved a workbook in;
/// `strip-path.py` takes it out, and no other path may slip in.
#[test]
fn fixtures_hold_no_path_from_the_machine_that_made_them() {
    let mut packages = 0;
    for f in std::fs::read_dir("tests/fixtures").unwrap() {
        let path = f.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        if !bytes.starts_with(b"PK") {
            continue;
        }
        packages += 1;
        for e in common::entries(&bytes) {
            let text = String::from_utf8_lossy(&e.data);
            for bad in ["\\Users\\", "/Users/", "absPath"] {
                assert!(!text.contains(bad), "{}: {} contains {bad}", path.display(), e.name);
            }
        }
    }
    assert!(packages >= 10, "only {packages} fixtures looked at");
}

#[test]
fn unsupported_formats_are_refused() {
    // Keynote's format is not published, so it stays unsupported.
    let e = filecrew::see(Path::new("deck.key"), &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("is not supported: the format is not published"), "{e}");
    let e = filecrew::run_do(Path::new("deck.key"), "set p1 x", &DoOpts { dry: true, out: None }).unwrap_err();
    assert!(e.to_string().contains("is not supported: the format is not published"), "{e}");
}

// ---------- docx ----------

#[test]
fn docx_set_table_cell() {
    let e = edit(DOCX, "set t1.r2.c3 '41%'");
    assert_eq!(e.reply, "~ t1.r2.c3 \"41%\"\nsaved report.docx");
    assert_eq!(e.changed_parts(), set(&["word/document.xml"]));
    e.assert_untouched_raw();
    e.assert_confined("word/document.xml", "tc");
    assert_eq!(e.see_diff(), (vec!["  r2 North|35%|38%".into()], vec!["  r2 North|35%|41%".into()]));
}

#[test]
fn docx_replace_paragraph_keeps_style() {
    let e = edit(DOCX, "replace p2 'Q3 results (final)'");
    e.assert_untouched_raw();
    e.assert_confined("word/document.xml", "p");
    assert_eq!(
        e.see_diff(),
        (vec!["p2 h1 \"Q3 results\"".into()], vec!["p2 h1 \"Q3 results (final)\"".into()])
    );
}

#[test]
fn docx_sub_across_runs_keeps_run_formatting() {
    let e = edit(DOCX, "sub p3 'grew 12%' 'grew 14%'");
    e.assert_untouched_raw();
    e.assert_confined("word/document.xml", "p");
    let (_dir, path) = tmp_copy(DOCX);
    filecrew::run_do(&path, "sub p3 'grew 12%' 'grew 14%'", &DoOpts { dry: false, out: None }).unwrap();
    let focus = filecrew::see(&path, &SeeOpts { focus: Some("p3".into()), ..Default::default() }).unwrap();
    assert!(focus.contains("\"14%\"[b]"), "bold run lost: {focus}");
    assert!(focus.contains("\"North\"[i]"), "italic run lost: {focus}");
}

#[test]
fn docx_sub_everywhere() {
    let e = edit(DOCX, "sub * 'North' 'Northeast'");
    e.assert_untouched_raw();
    assert!(e.reply.contains("~ p3 ") && e.reply.contains("~ t1.r2.c1 \"Northeast\""), "{}", e.reply);
}

#[test]
fn docx_stacked_subs_report_the_paragraph_once() {
    let e = edit(DOCX, "sub p3 'grew' 'rose'; sub p3 'North' 'NE'");
    e.assert_untouched_raw();
    e.assert_confined("word/document.xml", "p");
    assert_eq!(e.reply, "~ p3 \"Revenue rose 12% in Q3, led by NE.\"\nsaved report.docx");
    assert!(e.see_after.contains(&"p3 \"Revenue rose 12% in Q3, led by NE.\"".to_string()));
}

#[test]
fn docx_stacked_lines_keep_the_first_position_and_label() {
    // p3 is touched by two ops with p2's replace in between: one line, at
    // the first op's position.
    let e = edit(DOCX, "sub p3 'grew' 'rose'; replace p2 'Results'; sub p3 'North' 'NE'");
    assert_eq!(
        e.reply,
        "~ p3 \"Revenue rose 12% in Q3, led by NE.\"\n~ p2 \"Results\"\nsaved report.docx"
    );
    // After an insert the paragraph is p4, but its line keeps the ref the
    // first op used, and the later `sub p3` folds into it.
    let e = edit(DOCX, "insert before p2 'zz'; sub * 'North' 'NE'; sub p3 'grew' 'rose'");
    assert_eq!(
        e.reply,
        "+ p2 \"zz\"\n~ p3 \"Revenue rose 12% in Q3, led by NE.\"\n~ t1.r2.c1 \"NE\"\n· refs after p2 shifted\nsaved report.docx"
    );
}

#[test]
fn docx_a_line_without_a_net_edit_keeps_its_own_text() {
    let (_dir, path) = tmp_copy(DOCX);
    let r = filecrew::run_do(&path, "sub p3 'grew' 'grew'; replace p2 'Results'", &DoOpts { dry: true, out: None }).unwrap();
    assert_eq!(
        r,
        "~ p3 \"Revenue grew 12% in Q3, led by North.\"\n~ p2 \"Results\"\ndry run: nothing saved"
    );
}

#[test]
fn docx_style_insert_delete() {
    let e = edit(DOCX, "style p7 h2; insert p11 'New closing line.'; delete p8");
    assert_eq!(e.changed_parts(), set(&["word/document.xml"]));
    e.assert_untouched_raw();
    assert!(e.reply.contains("+ p11 \"New closing line.\""), "{}", e.reply);
    assert!(e.see_after.contains(&"p7 h2 \"Regional numbers:\"".to_string()));
    assert!(e.see_after.contains(&"p11 \"New closing line.\"".to_string()));
    assert!(!e.see_after.iter().any(|l| l.contains("Chart below.")));
    // The image, comment and footnote parts are untouched.
    for p in ["word/comments.xml", "word/footnotes.xml", "word/media/image1.png", "word/styles.xml"] {
        assert!(e.before.iter().any(|x| x.name == p), "fixture lacks {p}");
    }
}

#[test]
fn docx_style_only_edits_one_paragraph() {
    let e = edit(DOCX, "style p7 Heading2");
    e.assert_confined("word/document.xml", "p");
}

#[test]
fn docx_failed_batch_changes_nothing() {
    assert_unchanged_on_error(DOCX, "replace p2 'x'; replace p999 'y'", "no p999");
    assert_unchanged_on_error(DOCX, "replace p2 'x'; sub p2 'Q3' 'Q4'", "edit the same element");
    assert_unchanged_on_error(DOCX, "sub p3 'nothing like this' 'x'", "no match");
    assert_unchanged_on_error(DOCX, "style p3 NoSuchStyle", "no paragraph style");
    assert_unchanged_on_error(DOCX, "delete p3", "comment anchor");
}

#[test]
fn docx_dry_run_writes_nothing() {
    let (_dir, path) = tmp_copy(DOCX);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "replace p2 'x'", &DoOpts { dry: true, out: None }).unwrap();
    assert!(r.ends_with("dry run: nothing saved"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

// ---------- xlsx ----------

#[test]
fn xlsx_set_number_in_place() {
    let e = edit(XLSX, "set s1.B2 1250");
    assert_eq!(e.changed_parts(), set(&["xl/worksheets/sheet1.xml", "xl/workbook.xml"]));
    e.assert_untouched_raw();
    e.assert_confined("xl/worksheets/sheet1.xml", "c");
    e.assert_confined("xl/workbook.xml", "calcPr");
    assert_eq!(e.reply, "~ s1.B2 1250\n· formulas recalculate on open\nsaved book.xlsx");
}

#[test]
fn xlsx_text_leaves_shared_strings_alone() {
    let e = edit(XLSX, "set s2.A3 'Hex nut'");
    assert!(!e.changed_parts().contains("xl/sharedStrings.xml"));
    e.assert_confined("xl/worksheets/sheet2.xml", "c");
    assert!(e.see_after.contains(&"A3 Hex nut|25|0.1".to_string()), "{:?}", e.see_after);
}

#[test]
fn xlsx_new_cell_in_existing_row() {
    // F4 is inside the existing dimension (A1:F8), so only row 4 changes.
    let e = edit(XLSX, "set s1.F4 'note'");
    e.assert_confined("xl/worksheets/sheet1.xml", "row");
    assert!(e.reply.starts_with("+ s1.F4 \"note\""));
    // G2 is outside it, so <dimension> grows too.
    let e = edit(XLSX, "set s1.G2 'note'");
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<dimension ref=\"A1:G8\"/>"));
}

#[test]
fn xlsx_new_row_and_formula() {
    let e = edit(XLSX, "set s1.A10 =SUM(B2:B5)");
    e.assert_untouched_raw();
    assert!(e.see_after.contains(&"A10 =SUM(B2:B5)".to_string()));
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<row r=\"10\"><c r=\"A10\"><f>SUM(B2:B5)</f></c></row>"));
}

#[test]
fn xlsx_overwriting_a_formula_drops_calc_chain() {
    let e = edit(XLSX, "set s1.E3 50%");
    let changed = e.changed_parts();
    assert!(changed.contains("xl/calcChain.xml") && !e.after.iter().any(|x| x.name == "xl/calcChain.xml"));
    assert!(changed.contains("[Content_Types].xml") && changed.contains("xl/_rels/workbook.xml.rels"));
    e.assert_confined("[Content_Types].xml", "Types");
    e.assert_confined("xl/_rels/workbook.xml.rels", "Relationships");
    e.assert_untouched_raw();
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<v>0.5</v>"), "percent not stored as a number");
    assert!(e.reply.contains("~ s1.E3 50.0%"));
}

#[test]
fn xlsx_dates_are_serials() {
    let e = edit(XLSX, "set s1.F3 2026-01-15");
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<v>46037</v>"));
    assert!(e.reply.starts_with("~ s1.F3 2026-01-15"));
}

#[test]
fn xlsx_refusals_change_nothing() {
    assert_unchanged_on_error(XLSX, "set Data!B1 'Count'", "header of table Parts");
    assert_unchanged_on_error(XLSX, "set s1.B8 'x'", "inside merged A8:C8");
    assert_unchanged_on_error(XLSX, "set s1.D2 0", "shared formula");
    assert_unchanged_on_error(XLSX, "set s1.B2 1; set B3 2", "which sheet");
    assert_unchanged_on_error(XLSX, "set s1.B2 1; set s1.B2 2", "already set");
    assert_unchanged_on_error(XLSX, "set s1.F3 2025-02-30", "not a valid date");
    assert_unchanged_on_error(XLSX, "set Data!A1 1", "header of table");
}

#[test]
fn xlsx_percent_and_date_need_a_formatted_cell() {
    // B2 is a plain number cell, G2 does not exist yet: both would store a
    // bare 0.41 or serial that displays wrong, so they are refused.
    assert_unchanged_on_error(XLSX, "set s1.B2 41%", "isn't formatted as a percentage");
    assert_unchanged_on_error(XLSX, "set s1.G2 41%", "isn't formatted as a percentage");
    assert_unchanged_on_error(XLSX, "set s1.B2 2025-12-31", "isn't formatted as a date");
    assert_unchanged_on_error(XLSX, "set s1.G2 2025-12-31", "isn't formatted as a date");
    // A percent format is not a date format, and the other way round.
    assert_unchanged_on_error(XLSX, "set s1.E3 2025-12-31", "isn't formatted as a date");
    assert_unchanged_on_error(XLSX, "set s1.F3 41%", "isn't formatted as a percentage");
    // Quoted text and plain numbers are always fine, and so is the suggested
    // fraction.
    let e = edit(XLSX, "set s1.B2 0.41; set s1.G2 '41%'");
    assert!(e.reply.starts_with("~ s1.B2 0.41"), "{}", e.reply);
}

/// book.xlsx with extra styles: a time-only format (xf 5), a percent column
/// (G, style 1), a date column (H, style 2), a time column (I, style 5), and
/// styled empty rows 6 (percent), 7 (date).
fn styled_xlsx() -> (tempfile::TempDir, String) {
    let src = std::fs::read(XLSX).unwrap();
    let bytes = common::stress::rezip(
        &src,
        |name, data| {
            let text = String::from_utf8(data.clone()).unwrap_or_default();
            match name {
                "xl/styles.xml" => {
                    let t = text
                        .replacen("<numFmts count=\"2\">", "<numFmts count=\"3\"><numFmt numFmtId=\"178\" formatCode=\"hh:mm\"/>", 1)
                        .replacen("<cellXfs count=\"5\">", "<cellXfs count=\"6\">", 1)
                        .replacen("</cellXfs>", "<xf numFmtId=\"178\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/></cellXfs>", 1);
                    t.into_bytes()
                }
                "xl/worksheets/sheet1.xml" => {
                    let t = text
                        .replacen("</cols>", "<col min=\"7\" max=\"7\" width=\"9\" style=\"1\" customWidth=\"1\"/><col min=\"8\" max=\"8\" width=\"9\" style=\"2\" customWidth=\"1\"/><col min=\"9\" max=\"9\" width=\"9\" style=\"5\" customWidth=\"1\"/></cols>", 1)
                        .replacen("<row r=\"8\"", "<row r=\"6\" s=\"1\" customFormat=\"1\"/><row r=\"7\" s=\"2\" customFormat=\"1\"/><row r=\"8\"", 1);
                    assert!(t != text, "sheet1 not changed");
                    t.into_bytes()
                }
                _ => data,
            }
        },
        Vec::new(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("styled.xlsx");
    std::fs::write(&path, bytes).unwrap();
    let p = path.to_str().unwrap().to_string();
    (dir, p)
}

#[test]
fn xlsx_a_new_cell_inherits_its_column_or_row_format() {
    let (_d, f) = styled_xlsx();
    // G is a percent column, H a date column; rows 6 and 7 carry a style too.
    let e = edit(&f, "set s1.G2 41%; set s1.H2 2025-12-31; set s1.B6 12.5%; set s1.B7 2026-01-02");
    assert!(e.reply.contains("s1.G2 41.0%"), "{}", e.reply);
    assert!(e.reply.contains("s1.H2 2025-12-31"), "{}", e.reply);
    assert!(e.reply.contains("s1.B6 12.5%"), "{}", e.reply);
    assert!(e.reply.contains("s1.B7 2026-01-02"), "{}", e.reply);
    let sheet = String::from_utf8(common::Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<c r=\"G2\" s=\"1\"><v>0.41</v></c>"), "{sheet}");
    assert!(sheet.contains("<c r=\"H2\" s=\"2\"><v>46022</v></c>"), "{sheet}");
    assert!(sheet.contains("<c r=\"B6\" s=\"1\"><v>0.125</v></c>"), "{sheet}");
    assert!(sheet.contains("<c r=\"B7\" s=\"2\"><v>46024</v></c>"), "{sheet}");
}

#[test]
fn xlsx_a_time_only_format_refuses_a_date_and_custom_formats_are_accepted() {
    let (_d, f) = styled_xlsx();
    // I is a time-only column: a date would lose its day.
    assert_unchanged_on_error(&f, "set s1.I2 2025-12-31", "isn't formatted as a date");
    // E3 uses the custom format 0.0%, F3 the custom yyyy-mm-dd.
    let e = edit(&f, "set s1.E3 41%; set s1.F3 2025-12-31");
    assert!(e.reply.contains("s1.E3 41.0%"), "{}", e.reply);
    assert!(e.reply.contains("s1.F3 2025-12-31"), "{}", e.reply);
}

#[test]
fn xlsx_a_new_date_takes_the_format_of_the_dated_cell_above() {
    // F4 does not exist, and neither its row nor column has a style: the
    // nearest cell above it (F3) is a date, so F4 gets its style.
    let e = edit(XLSX, "set s1.F4 2025-12-05");
    assert_eq!(
        e.reply,
        "+ s1.F4 2025-12-05\n· s1.F4 took the date format of s1.F3\n· formulas recalculate on open\nsaved book.xlsx"
    );
    assert_eq!(e.changed_parts(), set(&["xl/worksheets/sheet1.xml", "xl/workbook.xml"]));
    e.assert_untouched_raw();
    // Only the new cell's bytes changed: styles.xml is not among the parts.
    e.assert_confined("xl/worksheets/sheet1.xml", "row");
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<c r=\"F4\" s=\"2\"><v>45996</v></c>"), "{sheet}");
    assert!(e.see_after.iter().any(|l| l.starts_with("A4 East|700|820|") && l.ends_with("|2025-12-05")), "{:?}", e.see_after);
    // The cell above was already a date: it needs no note.
    let e = edit(XLSX, "set s1.F3 2026-01-15");
    assert!(!e.reply.contains("took the"), "{}", e.reply);
}

#[test]
fn xlsx_a_new_percent_takes_the_format_of_the_percent_cell_above() {
    // E9 has no style; the nearest cell above it that has content is E5.
    let e = edit(XLSX, "set s1.E9 12%");
    assert!(e.reply.starts_with("+ s1.E9 12.0%\n· s1.E9 took the percent format of s1.E5\n"), "{}", e.reply);
    e.assert_untouched_raw();
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<c r=\"E9\" s=\"1\"><v>0.12</v></c>"), "{sheet}");
}

#[test]
fn xlsx_an_existing_unstyled_cell_gets_only_the_style_attribute() {
    // F4 exists but has no style: it gets s="2" and nothing else about it changes.
    let src = std::fs::read(XLSX).unwrap();
    let bytes = common::stress::rezip(
        &src,
        |name, data| match name {
            "xl/worksheets/sheet1.xml" => {
                let t = String::from_utf8(data).unwrap();
                let t2 = t.replacen("</c></row><row r=\"5\"", "</c><c r=\"F4\"/></row><row r=\"5\"", 1);
                assert!(t2 != t, "fixture row 4 not found");
                t2.into_bytes()
            }
            _ => data,
        },
        Vec::new(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty-f4.xlsx");
    std::fs::write(&path, bytes).unwrap();
    let f = path.to_str().unwrap();
    let e = edit(f, "set s1.F4 2025-12-05");
    assert!(e.reply.starts_with("+ s1.F4 2025-12-05\n· s1.F4 took the date format of s1.F3\n"), "{}", e.reply);
    e.assert_confined("xl/worksheets/sheet1.xml", "c");
    let sheet = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(sheet.contains("<c r=\"F4\" s=\"2\"><v>45996</v></c>"), "{sheet}");
}

#[test]
fn xlsx_extended_formats_are_named_once_per_source_cell() {
    let e = edit(XLSX, "set s1.F4 2025-12-05; set s1.F5 2025-12-06; set s1.F6 2025-12-07; set s1.F7 2025-12-08; set s1.F9 2025-12-09");
    assert!(
        e.reply.contains("\n· s1.F4, s1.F5, s1.F6 and 2 more took the date format of s1.F3\n"),
        "{}",
        e.reply
    );
    assert_eq!(e.reply.matches("took the").count(), 1, "{}", e.reply);
}

#[test]
fn xlsx_no_suitable_cell_above_keeps_the_refusal() {
    // Column F holds dates but no percentages, column E percentages but no dates.
    assert_unchanged_on_error(XLSX, "set s1.F9 41%", "isn't formatted as a percentage");
    assert_unchanged_on_error(XLSX, "set s1.E9 2025-12-31", "isn't formatted as a date");
    // Nothing above in these columns at all.
    assert_unchanged_on_error(XLSX, "set s1.B9 2025-12-31", "isn't formatted as a date");
    assert_unchanged_on_error(XLSX, "set Data!C9 2025-12-31", "isn't formatted as a date");
    assert_unchanged_on_error(XLSX, "set s1.G9 41%", "isn't formatted as a percentage");
    // A cell with a style of its own keeps it, and the refusal.
    assert_unchanged_on_error(XLSX, "set s1.F1 2025-12-31", "isn't formatted as a date");
    // Plain numbers and text never look for a format.
    let e = edit(XLSX, "set s1.F9 5; set s1.F10 'x'");
    assert!(!e.reply.contains("took the"), "{}", e.reply);
}

#[test]
fn xlsx_a_column_or_row_style_stops_the_lookup() {
    // G is a percent column, H a date column: they decide, as before, and a
    // date above G (or a percent above H) is not borrowed.
    let (_d, f) = styled_xlsx();
    assert_unchanged_on_error(&f, "set s1.G9 2025-12-31", "isn't formatted as a date");
    assert_unchanged_on_error(&f, "set s1.H9 41%", "isn't formatted as a percentage");
}

/// book.xlsx with `n` extra rows (9, 10, ...) that each hold one number in A.
fn xlsx_with_rows(n: u32) -> (tempfile::TempDir, String) {
    let src = std::fs::read(XLSX).unwrap();
    let rows: String = (9..9 + n).map(|r| format!("<row r=\"{r}\"><c r=\"A{r}\"><v>1</v></c></row>")).collect();
    let bytes = common::stress::rezip(
        &src,
        |name, data| match name {
            "xl/worksheets/sheet1.xml" => String::from_utf8(data).unwrap().replacen("</sheetData>", &format!("{rows}</sheetData>"), 1).into_bytes(),
            _ => data,
        },
        Vec::new(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.xlsx");
    std::fs::write(&path, bytes).unwrap();
    let p = path.to_str().unwrap().to_string();
    (dir, p)
}

#[test]
fn xlsx_the_format_lookup_stops_after_twenty_non_empty_rows() {
    // Rows 9..=23 plus 8, 5, 4 and 3 are 19 non-empty rows above F30: F3 is in reach.
    let (_d, f) = xlsx_with_rows(15);
    let e = edit(&f, "set s1.F30 2025-12-05");
    assert!(e.reply.contains("· s1.F30 took the date format of s1.F3"), "{}", e.reply);
    // With three more rows F3 is the 22nd one up, so there is nothing to borrow.
    let (_d, f) = xlsx_with_rows(18);
    assert_unchanged_on_error(&f, "set s1.F30 2025-12-05", "isn't formatted as a date");
}

#[test]
fn xlsx_shared_formula_children_are_editable() {
    // D2:D5 is one shared formula; D3 and D4 are its children.
    let e = edit(XLSX, "set s1.D3 0; clear s1.D4");
    e.assert_untouched_raw();
    assert!(e.see_after.iter().any(|l| l.starts_with("A3 South|900|950|0|")), "{:?}", e.see_after);
    assert!(e.see_after.iter().any(|l| l.starts_with("A5 West|640|610|=SUM(B5:C5)")), "{:?}", e.see_after);
}

#[test]
fn docx_sub_refuses_line_breaks() {
    assert_unchanged_on_error(DOCX, "sub p3 'Q3' 'Q3\\nfinal'", "use replace");
}

#[test]
fn xlsx_see_reads_formats_and_shared_formulas() {
    let out = filecrew::see(Path::new(XLSX), &SeeOpts::default()).unwrap();
    assert!(out.contains("A3 South|900|950|=SUM(B3:C3)→1850|=D3/SUM($D$2:$D$5)→26.0%|2025-12-01"), "{out}");
    assert!(out.contains("s2 \"Data\" A1:E4, table Parts A1:C4"));
    assert!(out.contains("s3 \"Hidden\" hidden A1"));
    let cell = filecrew::see(Path::new(XLSX), &SeeOpts { focus: Some("s1.E2".into()), ..Default::default() }).unwrap();
    assert!(cell.starts_with("s1.E2 =D2/SUM($D$2:$D$5) 35.1% number raw 0.35"), "{cell}");
}

// ---------- stale formula results ----------

#[test]
fn xlsx_see_marks_cached_results_after_an_edit() {
    let e = edit(XLSX, "set s1.C2 1350");
    // The saved file recalculates on open, so every formula result `see`
    // shows is the one cached before the edit, and says so.
    assert_eq!(e.see_after[1], "? = result from before the last edit; recalculated when opened", "{:?}", e.see_after);
    assert!(e.see_after.contains(&"A2 North|1200|1350|=SUM(B2:C2)→2500?|=D2/SUM($D$2:$D$5)→35.1%?|=DATE(2025,11,30)→2025-11-30?".to_string()), "{:?}", e.see_after);
    // One note line, whatever the number of marks; values that are not formulas get none.
    assert_eq!(e.see_after.iter().filter(|l| l.starts_with("? = ")).count(), 1);
    assert!(e.see_after.contains(&"A3 South|900|950|=SUM(B3:C3)→1850?|=D3/SUM($D$2:$D$5)→26.0%?|2025-12-01".to_string()), "{:?}", e.see_after);
    let (_dir, path) = tmp_copy(XLSX);
    filecrew::run_do(&path, "set s1.C2 1350", &DoOpts { dry: false, out: None }).unwrap();
    // Zoomed views carry the mark and the note too, under their first line.
    let sheet = filecrew::see(&path, &SeeOpts { focus: Some("s1".into()), ..Default::default() }).unwrap();
    assert!(sheet.lines().nth(1).unwrap().starts_with("? = result from before"), "{sheet}");
    let cell = filecrew::see(&path, &SeeOpts { focus: Some("s1.D2".into()), ..Default::default() }).unwrap();
    assert_eq!(cell, "s1.D2 =SUM(B2:C2) 2500? number\n? = result from before the last edit; recalculated when opened");
    // A sheet without formulas shows no marks and no note.
    let data = filecrew::see(&path, &SeeOpts { focus: Some("s2".into()), ..Default::default() }).unwrap();
    assert!(!data.contains('?'), "{data}");
}

#[test]
fn xlsx_see_of_an_unedited_workbook_has_no_marks() {
    let out = filecrew::see(Path::new(XLSX), &SeeOpts { full: true, ..Default::default() }).unwrap();
    assert!(!out.contains('?'), "{out}");
    let cell = filecrew::see(Path::new(XLSX), &SeeOpts { focus: Some("s1.D2".into()), ..Default::default() }).unwrap();
    assert_eq!(cell, "s1.D2 =SUM(B2:C2) 2500 number");
}

#[test]
fn xlsx_the_saved_bytes_do_not_depend_on_the_mark() {
    // Marks are display only: an edit that already set fullCalcOnLoad does
    // not change the file again.
    let (_dir, path) = tmp_copy(XLSX);
    let o = DoOpts { dry: false, out: None };
    filecrew::run_do(&path, "set s1.C2 1350", &o).unwrap();
    let before = std::fs::read(&path).unwrap();
    filecrew::see(&path, &SeeOpts::default()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let r = filecrew::run_do(&path, "set s1.C3 1000", &o).unwrap();
    assert_eq!(r, "~ s1.C3 1000\nsaved book.xlsx");
}

// ---------- Office itself (run with `cargo test -- --ignored`, needs Word and Excel) ----------

#[test]
#[ignore]
fn office_opens_edited_files() {
    let dir = PathBuf::from("target/office-check");
    std::fs::create_dir_all(&dir).unwrap();
    let docx = dir.join("report-edited.docx");
    let xlsx = dir.join("book-edited.xlsx");
    let o = |p: &Path| DoOpts { dry: false, out: Some(p.to_path_buf()) };
    filecrew::run_do(
        Path::new(DOCX),
        "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 'grew 12%' 'grew 14%'; insert p11 'New closing line.'; delete p8; style p7 h2",
        &o(&docx),
    )
    .unwrap();
    filecrew::run_do(
        Path::new(XLSX),
        "set s1.B2 1250; set s1.G2 'note'; set s1.A10 =SUM(B2:B5); set s1.F3 2026-01-15; set s1.E3 50%; clear s1.C5; set Data!B2 11; set s1.D4 0",
        &o(&xlsx),
    )
    .unwrap();
    let out = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-File", "tests/office-check.ps1"])
        .arg(&docx)
        .arg(&xlsx)
        .output()
        .expect("pwsh not found");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("[Heading 1] Q3 results (final)"), "{text}");
    assert!(text.contains("comments=1 footnotes=1"), "{text}");
    assert!(text.contains("D2 =SUM(B2:C2) = 2550"), "Excel did not recalc: {text}");
}
/// A workbook whose sheets are `(name, rows XML)`, built from the blank one.
/// Sheet 2 is stored in `Sheet2.xml` though its relationship says `sheet2.xml`.
fn xlsx_of(sheets: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let blank = std::fs::read("src/blank/blank.xlsx").unwrap();
    let mut sheet = String::new();
    common::stress::rezip(
        &blank,
        |name, data| {
            if name == "xl/worksheets/sheet1.xml" {
                sheet = String::from_utf8(data.clone()).unwrap();
            }
            data
        },
        Vec::new(),
    );
    let part = |rows: &str| sheet.replacen("<sheetData/>", &format!("<sheetData>{rows}</sheetData>"), 1);
    let each = |f: &dyn Fn(usize, &str) -> String| -> String { sheets.iter().enumerate().skip(1).map(|(i, s)| f(i + 1, s.0)).collect() };
    let bytes = common::stress::rezip(
        &blank,
        |name, data| {
            let s = || String::from_utf8(data.clone()).unwrap();
            match name {
                "xl/worksheets/sheet1.xml" => part(sheets[0].1),
                "xl/workbook.xml" => s().replacen("\"Sheet1\"", &format!("\"{}\"", sheets[0].0), 1).replacen(
                    "</sheets>",
                    &(each(&|n, name| format!("<sheet name=\"{name}\" sheetId=\"{n}\" r:id=\"rIdx{n}\"/>")) + "</sheets>"),
                    1,
                ),
                "xl/_rels/workbook.xml.rels" => s().replacen(
                    "</Relationships>",
                    &(each(&|n, _| {
                        format!("<Relationship Id=\"rIdx{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>")
                    }) + "</Relationships>"),
                    1,
                ),
                "[Content_Types].xml" => s().replacen(
                    "</Types>",
                    &(each(&|n, _| {
                        format!("<Override PartName=\"/xl/worksheets/sheet{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>")
                    }) + "</Types>"),
                    1,
                ),
                _ => s(),
            }
            .into_bytes()
        },
        sheets.iter().enumerate().skip(1).map(|(i, s)| (format!("xl/worksheets/{}heet{}.xml", if i == 1 { "S" } else { "s" }, i + 1), part(s.1).into_bytes())).collect(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.xlsx");
    std::fs::write(&path, bytes).unwrap();
    let p = path.to_str().unwrap().to_string();
    (dir, p)
}

#[test]
fn xlsx_a_printed_sheet_ref_wins_over_a_sheet_of_that_name() {
    let row = |v: u32| format!("<row r=\"1\"><c r=\"A1\"><v>{v}</v></c></row>");
    let (a, b, c) = (row(1), row(2), row(3));
    let (_d, f) = xlsx_of(&[("Summary", &a), ("S1", &b), ("S2", &c)]);
    assert_eq!(edit(&f, "set s2.A1 20").reply, "~ s2.A1 20\nsaved made.xlsx");
    // The name with `!` still means the name, and a number past the last sheet is a name too.
    assert_eq!(edit(&f, "set S2!A1 30").reply, "~ s3.A1 30\nsaved made.xlsx");
    let (_d, f) = xlsx_of(&[("Summary", &a), ("S9", &b)]);
    assert_eq!(edit(&f, "set s9.A1 90").reply, "~ s2.A1 90\nsaved made.xlsx");
    assert_unchanged_on_error(&f, "set s8.A1 1", "no s8 (2 sheets)");
}

#[test]
fn xlsx_a_part_stored_under_another_case_is_saved() {
    let (_d, f) = xlsx_of(&[("A", ""), ("B", "<row r=\"1\"><c r=\"A1\"><v>1</v></c></row>")]);
    let e = edit(&f, "set s2.A1 2");
    assert_eq!(e.changed_parts(), set(&["xl/worksheets/Sheet2.xml"]));
    e.assert_untouched_raw();
}

#[test]
fn xlsx_formulas_keep_their_quotes_and_spaces() {
    let e = edit(XLSX, "set s1.G2 =IF(A2=\"North\", 'Data'!B2 , \"a;b\"); set s1.G3 7");
    assert!(e.reply.contains("~ s1.G2 =IF(A2=\"North\", 'Data'!B2 , \"a;b\")") || e.reply.contains("+ s1.G2 =IF(A2=\"North\", 'Data'!B2 , \"a;b\")"), "{}", e.reply);
    let xml = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    assert!(xml.contains("<f>IF(A2=\"North\", 'Data'!B2 , \"a;b\")</f>"), "{xml}");
    // Excel won't open a workbook with a formula it can't read.
    for (f, msg) in [
        ("=TEXT(B2,'0%')", "double quotes"),
        ("=SUM(B2:B5", "'(' with no ')'"),
        ("=SUM(B2:B5))", "')' with no '('"),
        ("=A2&\"x", "unclosed"),
    ] {
        assert_unchanged_on_error(XLSX, &format!("set s1.G2 {f}"), msg);
    }
}

#[test]
fn xlsx_clearing_a_cell_does_not_move_cells_without_a_ref() {
    let (_d, f) = xlsx_of(&[("A", "<row><c><v>1</v></c><c><v>2</v></c><c><v>3</v></c></row><row><c><v>4</v></c></row>")]);
    let e = edit(&f, "clear s1.A1");
    assert_eq!(e.see_after[2..], ["B1 2|3", "A2 4"]);
    // Nothing after it depends on its place: the cell goes, as before.
    let e = edit(&f, "clear s1.C1");
    assert!(!String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap().contains("C1"));
}

#[test]
fn xlsx_data_tables_are_not_broken_up() {
    let (_d, f) = xlsx_of(&[(
        "A",
        "<row r=\"1\"><c r=\"A1\"><v>1</v></c><c r=\"B1\"><f>A1*2</f><v>2</v></c></row>\
         <row r=\"2\"><c r=\"A2\"><v>5</v></c><c r=\"B2\"><f t=\"dataTable\" ref=\"B2:B3\" dt2D=\"0\" dtr=\"0\" r1=\"A1\"/><v>10</v></c></row>\
         <row r=\"3\"><c r=\"A3\"><v>6</v></c><c r=\"B3\"><v>12</v></c></row>",
    )]);
    for cell in ["B2", "B3"] {
        assert_unchanged_on_error(&f, &format!("set s1.{cell} 9"), "is part of data table B2:B3");
    }
    edit(&f, "set s1.A3 7");
}

#[test]
fn xlsx_text_that_looks_like_an_escape_stays_text() {
    let e = edit(XLSX, "set s1.G2 '_x0041_b'; set s1.G3 'a\r\nb'");
    let xml = String::from_utf8(Edited::part(&e.after, "xl/worksheets/sheet1.xml").data.clone()).unwrap();
    // Excel reads `_x0041_` as "A" and writes a literal one this way.
    assert!(xml.contains(">_x005F_x0041_b</t>") && xml.contains(">a\nb</t>"), "{xml}");
    assert!(e.see_after.iter().any(|l| l.contains("_x0041_b") && !l.contains("005F")), "{:?}", e.see_after);
}

/// Each delete alone is fine, but a cell without a paragraph is a file Word calls corrupt.
#[test]
fn docx_a_batch_cannot_delete_every_paragraph_of_a_cell() {
    let (_d, path) = tmp_copy(DOCX);
    filecrew::run_do(&path, "insert t1.r2.c3.p1 'second'", &DoOpts { dry: false, out: None }).unwrap();
    let f = path.to_str().unwrap();
    assert_unchanged_on_error(f, "delete t1.r2.c3.p1; delete t1.r2.c3.p2", "op 2 `delete t1.r2.c3.p2`: this batch deletes every paragraph of t1.r2.c3");
    let e = edit(f, "insert t1.r2.c3.p2 'third'; delete t1.r2.c3.p1; delete t1.r2.c3.p2");
    assert!(e.see_after.contains(&"  r2 North|35%|third".to_string()), "{:?}", e.see_after);
}

