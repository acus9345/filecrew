//! Round-trip tests on files saved by real Word and Excel
//! (`tests/fixtures/make-fixtures.ps1`).
//!
//! Each test edits a copy, saves it, reopens it and checks that:
//! - every ZIP entry not meant to change is byte-identical (compressed bytes
//!   and decompressed XML), in the same order;
//! - inside an edited part, the bytes that differ sit inside the one element
//!   the op targeted (everything around it is byte-identical);
//! - `see --full` of the result differs from the original only where expected.

use filecrew::pkg::{Changes, Package};
use filecrew::xml::Doc;
use filecrew::{DoOpts, SeeOpts};
use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

const DOCX: &str = "tests/fixtures/report.docx";
const XLSX: &str = "tests/fixtures/book.xlsx";

struct Entry {
    name: String,
    raw: Vec<u8>,
    data: Vec<u8>,
}

fn entries(bytes: &[u8]) -> Vec<Entry> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = Vec::new();
    for i in 0..z.len() {
        let (name, raw) = {
            let mut f = z.by_index_raw(i).unwrap();
            let mut raw = Vec::new();
            f.read_to_end(&mut raw).unwrap();
            (f.name().unwrap().to_string(), raw)
        };
        let mut data = Vec::new();
        z.by_index(i).unwrap().read_to_end(&mut data).unwrap();
        out.push(Entry { name, raw, data });
    }
    out
}

fn tmp_copy(fixture: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join(Path::new(fixture).file_name().unwrap());
    std::fs::copy(fixture, &dest).unwrap();
    (dir, dest)
}

fn see_full(path: &Path) -> Vec<String> {
    let opts = SeeOpts { full: true, ..Default::default() };
    filecrew::see(path, &opts).unwrap().lines().map(str::to_string).collect()
}

struct Edited {
    reply: String,
    before: Vec<Entry>,
    after: Vec<Entry>,
    see_before: Vec<String>,
    see_after: Vec<String>,
}

impl Edited {
    fn part<'a>(v: &'a [Entry], name: &str) -> &'a Entry {
        v.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no part {name}"))
    }
    fn changed_parts(&self) -> BTreeSet<String> {
        let mut s = BTreeSet::new();
        for b in &self.before {
            match self.after.iter().find(|a| a.name == b.name) {
                Some(a) if a.data == b.data => {}
                _ => {
                    s.insert(b.name.clone());
                }
            }
        }
        s
    }
    /// Untouched parts: identical compressed bytes, same order.
    fn assert_untouched_raw(&self) {
        let changed = self.changed_parts();
        let order_before: Vec<&str> =
            self.before.iter().map(|e| e.name.as_str()).filter(|n| self.after.iter().any(|a| a.name == *n)).collect();
        let order_after: Vec<&str> = self.after.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(order_before, order_after, "entry order changed");
        for b in &self.before {
            if changed.contains(&b.name) {
                continue;
            }
            let a = Self::part(&self.after, &b.name);
            assert!(a.raw == b.raw, "{} was re-compressed", b.name);
        }
    }
    /// The differing bytes of `part` lie inside one `<local>` element of the original.
    fn assert_confined(&self, part: &str, local: &str) {
        let old = &Self::part(&self.before, part).data;
        let new = &Self::part(&self.after, part).data;
        let pre = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
        let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (start, end) = (pre, old.len() - suf);
        let doc = Doc::parse(old).unwrap();
        let inside = (0..doc.nodes.len()).find(|&i| {
            let n = doc.node(i);
            n.local() == local && n.start <= start && end <= n.end
        });
        assert!(
            inside.is_some(),
            "{part}: change at bytes {start}..{end} is not inside one <{local}>:\n old: {}\n new: {}",
            String::from_utf8_lossy(&old[start.saturating_sub(40)..(end + 40).min(old.len())]),
            String::from_utf8_lossy(&new[start.saturating_sub(40)..(new.len() - suf + 40).min(new.len())])
        );
    }
    fn see_diff(&self) -> (Vec<String>, Vec<String>) {
        let removed = self.see_before.iter().filter(|l| !self.see_after.contains(l)).cloned().collect();
        let added = self.see_after.iter().filter(|l| !self.see_before.contains(l)).cloned().collect();
        (removed, added)
    }
}

fn edit(fixture: &str, ops: &str) -> Edited {
    let (_dir, path) = tmp_copy(fixture);
    let before_bytes = std::fs::read(&path).unwrap();
    let see_before = see_full(&path);
    let reply = filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap();
    let after_bytes = std::fs::read(&path).unwrap();
    // Reopens as a package and as a document.
    Package::from_bytes(after_bytes.clone()).unwrap();
    let see_after = see_full(&path);
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".filecrew-"))
        .collect();
    assert!(leftovers.is_empty(), "temp files left behind");
    Edited { reply, before: entries(&before_bytes), after: entries(&after_bytes), see_before, see_after }
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn assert_unchanged_on_error(fixture: &str, ops: &str, msg: &str) {
    let (_dir, path) = tmp_copy(fixture);
    let before = std::fs::read(&path).unwrap();
    let err = filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains(msg), "error was: {text}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "file changed after a failed batch");
}

// ---------- package ----------

#[test]
fn rebuild_without_changes_is_identical() {
    for f in [DOCX, XLSX] {
        let bytes = std::fs::read(f).unwrap();
        let pkg = Package::from_bytes(bytes.clone()).unwrap();
        let out = pkg.rebuild(&Changes::default()).unwrap();
        let (a, b) = (entries(&bytes), entries(&out));
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.name, y.name);
            assert!(x.raw == y.raw && x.data == y.data, "{f}: {} differs", x.name);
        }
    }
}

#[test]
fn unsupported_formats_are_refused() {
    let e = filecrew::see(Path::new("deck.pptx"), &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("not supported yet"));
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
    assert_eq!(e.reply, "~ s1.B2 1250\n· formulas recalc on open\nsaved book.xlsx");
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
