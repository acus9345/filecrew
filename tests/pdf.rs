//! PDF forms against real files: `form.pdf` and `form-locked.pdf` come from
//! LibreOffice (tests/fixtures/lo-pdf.py), `plain.pdf` from Word. The
//! fixtures are regenerated with new bytes now and then, so nothing here
//! hard-codes an offset: object numbers and offsets are read back out of the
//! files with the small PDF reader at the bottom of this file.
//!
//! An edit appends to the original, so the tests check what a viewer relies
//! on: the original bytes are an exact prefix, only the expected objects are
//! rewritten, a rewritten object differs from the old one only inside the
//! value spans of the keys that were edited, and the new cross-reference
//! section chains back with /Prev.

mod common;

use common::{assert_unchanged_on_error, no_temp_files, see_full, set_readonly, tmp_copy};
use filecrew::{DoOpts, SeeOpts};
use std::collections::BTreeSet;
use std::path::Path;

const FORM: &str = "tests/fixtures/form.pdf";
const LOCKED: &str = "tests/fixtures/form-locked.pdf";
const PLAIN: &str = "tests/fixtures/plain.pdf";

const TREE: [&str; 18] = [
    "form.pdf pdf 1 page, 6 form fields",
    "f1 text name \"Ada\"",
    "f2 text notes \"\" multiline",
    "f3 check agree off",
    "f4 choice country \"Norway\" [Norway|Sweden|Denmark]",
    "f5 radio plan \"basic\" [basic|pro]",
    "f6 text id \"A-1\" readonly",
    "pg1",
    "  Name:",
    "  Notes:",
    "  Terms:",
    "  Country:",
    "  Plan:",
    "  Plan:",
    "  Id:",
    "  I agree",
    "  basic",
    "  pro",
];

fn save() -> DoOpts {
    DoOpts { dry: false, out: None }
}

fn nums(v: &[u32]) -> BTreeSet<u32> {
    v.iter().copied().collect()
}

/// One saved edit: the file before and after, and what `see` said each time.
struct Saved {
    reply: String,
    before: Vec<u8>,
    after: Vec<u8>,
    see_before: Vec<String>,
    see_after: Vec<String>,
}

fn edit(fixture: &str, ops: &str) -> Saved {
    let (_dir, path) = tmp_copy(fixture);
    step(&path, ops)
}

/// Run `ops` on the file at `path` and keep the bytes either side.
fn step(path: &Path, ops: &str) -> Saved {
    let before = std::fs::read(path).unwrap();
    let see_before = common::see_full(path);
    let reply = filecrew::run_do(path, ops, &save()).unwrap();
    let after = std::fs::read(path).unwrap();
    no_temp_files(path.parent().unwrap());
    let see_after = common::see_full(path);
    Saved { reply, before, after, see_before, see_after }
}

impl Saved {
    fn see_diff(&self) -> (Vec<String>, Vec<String>) {
        let removed = self.see_before.iter().filter(|l| !self.see_after.contains(l)).cloned().collect();
        let added = self.see_after.iter().filter(|l| !self.see_before.contains(l)).cloned().collect();
        (removed, added)
    }

    /// The original is an exact prefix, and the new section chains back to the old.
    fn assert_appended(&self) {
        assert!(self.after.len() > self.before.len());
        assert!(self.after[..self.before.len()] == self.before[..], "the original bytes changed");
        let (old, new) = (Rev::last(&self.before), Rev::last(&self.after));
        assert_eq!(new.prev(), Some(old.xref_at), "trailer /Prev is not the old startxref");
        assert_eq!(new.trailer_ref("Root"), old.trailer_ref("Root"), "/Root changed");
        assert_eq!(new.trailer_ref("Info"), old.trailer_ref("Info"));
        assert_eq!(new.trailer_key("ID"), old.trailer_key("ID"), "/ID changed");
        assert!(new.xref_at >= self.before.len());
        // New object numbers come from the old /Size.
        let size = old.size();
        assert!(new.size() >= size);
        for off in new.entries.values() {
            assert!(self.after.len() > *off, "xref offset past the end");
        }
        assert!(self.after.ends_with(b"%%EOF\n"));
    }

    fn appended(&self) -> BTreeSet<u32> {
        Rev::last(&self.after).entries.keys().copied().collect()
    }

    /// Object numbers the update adds (not rewrites): at or above the old /Size.
    fn new_numbers(&self) -> Vec<u32> {
        let size = Rev::last(&self.before).size();
        self.appended().into_iter().filter(|&n| n >= size).collect()
    }

    fn old_obj(&self, n: u32) -> Obj {
        Rev::last(&self.before).object(&self.before, n)
    }

    fn new_obj(&self, n: u32) -> Obj {
        Rev::last(&self.after).object(&self.after, n)
    }

    /// Object `n` was rewritten and differs from the old one only inside the
    /// value spans of `keys`: with those values blanked, the bytes are equal.
    fn assert_only_values_changed(&self, n: u32, keys: &[&str]) {
        let (old, new) = (self.old_obj(n), self.new_obj(n));
        assert_ne!(old.text, new.text, "object {n} was not changed");
        assert_eq!(
            old.blank(keys),
            new.blank(keys),
            "object {n} changed outside /{}:\n old: {}\n new: {}",
            keys.join(", /"),
            old.text,
            new.text
        );
    }
}

/// Object numbers in `form.pdf`, found by what the objects say, so a
/// regenerated fixture with different numbering still works.
struct Ids {
    name: u32,
    notes: u32,
    agree: u32,
    country: u32,
    plan: u32,
    basic: u32,
    pro: u32,
    catalog: u32,
}

fn ids() -> Ids {
    let bytes = std::fs::read(FORM).unwrap();
    let rev = Rev::last(&bytes);
    let find_all = |needle: &str| -> Vec<u32> {
        rev.entries.keys().copied().filter(|&n| rev.object(&bytes, n).text.contains(needle)).collect()
    };
    let one = |needle: &str| -> u32 {
        let hits = find_all(needle);
        assert_eq!(hits.len(), 1, "{needle} is in objects {hits:?}");
        hits[0]
    };
    let plan = one("/T(plan)");
    let kids = find_all(&format!("/Parent {plan} 0 R"));
    let kid = |state: &str| -> u32 {
        let hits: Vec<u32> = kids.iter().copied().filter(|&k| rev.object(&bytes, k).text.contains(state)).collect();
        assert_eq!(hits.len(), 1, "{state} kids: {hits:?}");
        hits[0]
    };
    Ids {
        name: one("/T(name)"),
        notes: one("/T(notes)"),
        agree: one("/T(agree)"),
        country: one("/T(country)"),
        plan,
        basic: kid("/basic "),
        pro: kid("/pro "),
        catalog: one("/Type/Catalog"),
    }
}

fn str_of(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// ---- see ----

#[test]
fn the_tree_matches_the_spec() {
    let got = common::see_full(Path::new(FORM));
    assert_eq!(got, TREE);
    let plain = filecrew::see(Path::new(FORM), &SeeOpts::default()).unwrap();
    assert_eq!(plain.lines().collect::<Vec<_>>(), TREE);
}

#[test]
fn zoom_by_ref_name_and_range() {
    let zoom = |r: &str| filecrew::see(Path::new(FORM), &SeeOpts { focus: Some(r.into()), ..Default::default() });
    assert_eq!(zoom("f1").unwrap().lines().next().unwrap(), TREE[1]);
    let detail = zoom("f1").unwrap();
    assert!(detail.contains("maxlen 20"), "{detail}");
    assert_eq!(zoom("country").unwrap().lines().next().unwrap(), TREE[4]);
    assert_eq!(zoom("f3:f5").unwrap(), TREE[3..=5].join("\n"));
    assert!(zoom("f7").unwrap_err().to_string().contains("no field f7"));
    assert!(zoom("nope").unwrap_err().to_string().contains("no field 'nope'"));
    assert!(zoom("f4:f2").is_err());
}

#[test]
fn see_does_not_touch_the_file() {
    let (dir, path) = tmp_copy(FORM);
    let before = std::fs::read(&path).unwrap();
    filecrew::see(&path, &SeeOpts::default()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    no_temp_files(dir.path());
}

// ---- set ----

#[test]
fn set_text_field() {
    let id = ids();
    let e = edit(FORM, "set f1 'Grace'");
    assert_eq!(e.reply, "~ f1 \"Grace\"\nsaved form.pdf");
    e.assert_appended();
    // The field and one new appearance stream: nothing else is written.
    let size = Rev::last(&e.before).size();
    assert_eq!(e.appended(), nums(&[id.name, size]), "appended objects");
    assert_eq!(e.new_numbers(), [size]);
    e.assert_only_values_changed(id.name, &["V", "AP"]);
    let field = e.new_obj(id.name).text;
    assert!(field.contains("/V (Grace)"), "{field}");
    assert!(field.contains(&format!("/N {size} 0 R")), "{field}");
    // The new stream is plain text, drawn with the field's own font and size.
    let ap = e.new_obj(size).text;
    assert!(ap.contains("/He 8 Tf") && ap.contains("(Grace) Tj"), "{ap}");
    assert!(ap.contains("/Subtype/Form") && ap.contains("/BBox[0 0 166.152 18.748]"), "{ap}");
    assert!(!ap.contains("FlateDecode"));
    assert_eq!(e.see_diff(), (vec![TREE[1].to_string()], vec!["f1 text name \"Grace\"".to_string()]));
    // Nothing else in the file was reached: the catalog is untouched.
    assert!(!e.appended().contains(&Rev::last(&e.before).trailer_ref("Root").unwrap()));
}

#[test]
fn a_field_name_works_like_its_ref() {
    let a = edit(FORM, "set f1 Grace");
    let b = edit(FORM, "set name Grace");
    assert_eq!(a.reply, b.reply);
    assert_eq!(a.see_after, b.see_after);
}

#[test]
fn set_multiline_and_clear() {
    let id = ids();
    let e = edit(FORM, "set notes 'first line\\nsecond line'");
    e.assert_appended();
    let size = Rev::last(&e.before).size();
    assert_eq!(e.appended(), nums(&[id.notes, size]));
    e.assert_only_values_changed(id.notes, &["V", "AP"]);
    assert!(e.new_obj(id.notes).text.contains("/V (first line\\rsecond line)"), "{}", e.new_obj(id.notes).text);
    let ap = e.new_obj(size).text;
    assert!(ap.contains("(first line) Tj") && ap.contains("(second line) Tj"), "{ap}");
    assert_eq!(e.see_diff().1, ["f2 text notes \"first line\\nsecond line\" multiline"]);
    // clear gives an empty value and an appearance with no text.
    let c = edit(FORM, "clear f1");
    c.assert_appended();
    assert_eq!(c.reply, "~ f1 \"\"\nsaved form.pdf");
    c.assert_only_values_changed(id.name, &["V", "AP"]);
    assert_eq!(c.see_diff().1, ["f1 text name \"\""]);
    assert!(!c.new_obj(Rev::last(&c.before).size()).text.contains("Tj"));
}

#[test]
fn checkbox_on_and_off_change_only_v_and_as() {
    let id = ids();
    let (_dir, path) = tmp_copy(FORM);
    let on = step(&path, "set agree on");
    on.assert_appended();
    assert_eq!(on.appended(), nums(&[id.agree]));
    assert!(on.new_numbers().is_empty(), "a check box needs no new objects");
    on.assert_only_values_changed(id.agree, &["V", "AS"]);
    let t = on.new_obj(id.agree).text;
    assert!(t.contains("/V /Yes") && t.contains("/AS /Yes"), "{t}");
    assert_eq!(on.see_diff(), (vec![TREE[3].to_string()], vec!["f3 check agree on".to_string()]));
    let off = step(&path, "set f3 off");
    off.assert_appended();
    assert_eq!(off.appended(), nums(&[id.agree]));
    off.assert_only_values_changed(id.agree, &["V", "AS"]);
    assert!(off.new_obj(id.agree).text.contains("/V /Off") && off.new_obj(id.agree).text.contains("/AS /Off"));
    assert_eq!(off.see_after, TREE);
    // clear is off.
    let cleared = step(&path, "set f3 on; clear f3");
    assert_eq!(cleared.see_after, TREE);
}

#[test]
fn radio_sets_the_parent_value_and_each_kid_state() {
    let id = ids();
    let e = edit(FORM, "set f5 pro");
    e.assert_appended();
    assert_eq!(e.appended(), nums(&[id.basic, id.plan, id.pro]), "the parent and its two widgets");
    e.assert_only_values_changed(id.plan, &["V"]);
    e.assert_only_values_changed(id.basic, &["AS"]);
    e.assert_only_values_changed(id.pro, &["AS"]);
    assert!(e.new_obj(id.plan).text.contains("/V /pro"), "{}", e.new_obj(id.plan).text);
    assert!(e.new_obj(id.basic).text.contains("/AS /Off"), "{}", e.new_obj(id.basic).text);
    assert!(e.new_obj(id.pro).text.contains("/AS /pro"), "{}", e.new_obj(id.pro).text);
    assert_eq!(e.see_diff().1, ["f5 radio plan \"pro\" [basic|pro]"]);
    // Exactly one kid is on in the new file, so a reader sees one selection.
    let on = [id.basic, id.pro].iter().filter(|&&n| !e.new_obj(n).text.contains("/AS /Off")).count();
    assert_eq!(on, 1);
    // By name, and turned off again.
    let off = edit(FORM, "set plan off");
    assert!(off.new_obj(id.plan).text.contains("/V /Off"));
    assert!(off.new_obj(id.basic).text.contains("/AS /Off") && off.new_obj(id.pro).text.contains("/AS /Off"));
    assert_eq!(off.see_diff().1, ["f5 radio plan \"\" [basic|pro]"]);
}

#[test]
fn choice_takes_only_listed_options() {
    let id = ids();
    let e = edit(FORM, "set country Sweden");
    e.assert_appended();
    let size = Rev::last(&e.before).size();
    assert_eq!(e.appended(), nums(&[id.country, size]));
    e.assert_only_values_changed(id.country, &["V", "AP"]);
    assert!(e.new_obj(id.country).text.contains("/V (Sweden)"), "{}", e.new_obj(id.country).text);
    // The drop-down is drawn with its own font (/F4, SegoeUI with widths).
    assert!(e.new_obj(size).text.contains("/F4 8 Tf") && e.new_obj(size).text.contains("(Sweden) Tj"), "{}", e.new_obj(size).text);
    assert_eq!(e.see_diff().1, ["f4 choice country \"Sweden\" [Norway|Sweden|Denmark]"]);
    assert_unchanged_on_error(FORM, "set country Finland", "not one of the options [Norway|Sweden|Denmark]");
    // Case and surrounding spaces don't matter (as for radio groups); the
    // stored value is the option's own spelling.
    let ci = edit(FORM, "set f4 ' sweden '");
    ci.assert_only_values_changed(id.country, &["V", "AP"]);
    assert!(ci.new_obj(id.country).text.contains("/V (Sweden)"), "{}", ci.new_obj(id.country).text);
    assert_eq!(ci.see_diff().1, e.see_diff().1);
    assert_unchanged_on_error(FORM, "set f4 swede", "not one of the options");
}

#[test]
fn unicode_text_is_utf16_and_decides_the_appearance() {
    let id = ids();
    // Latin-1: PDFDocEncoding in /V, and the Helvetica appearance can draw it.
    let e = edit(FORM, "set name 'Zoë Ångström'");
    e.assert_appended();
    e.assert_only_values_changed(id.name, &["V", "AP"]);
    assert!(e.new_obj(id.name).text.contains("/V (Zo\\353 \\305ngstr\\366m)"), "{}", e.new_obj(id.name).text);
    assert_eq!(e.see_after[1], "f1 text name \"Zoë Ångström\"");
    assert_eq!(e.new_numbers().len(), 1, "an appearance was drawn");

    // Not in Latin-1: UTF-16BE in /V. Helvetica can't draw it, so the old
    // appearance is dropped and NeedAppearances (already true in this file)
    // tells a viewer to redraw. The catalog is not rewritten.
    let u = edit(FORM, "set name 'Ωmega ✓'");
    u.assert_appended();
    assert_eq!(u.appended(), nums(&[id.name]), "{}", u.reply);
    let t = u.new_obj(id.name).text;
    assert!(t.contains("/V <FEFF03A9006D00650067006100202713>"), "{t}");
    assert!(!t.contains("/AP"), "{t}");
    assert!(u.old_obj(id.name).text.contains("/AP"));
    // Apart from the value and the dropped /AP entry, the object is as it was.
    assert_eq!(u.old_obj(id.name).strip(&["AP"]).blank(&["V"]), u.new_obj(id.name).blank(&["V"]));
    assert_eq!(u.see_after[1], "f1 text name \"Ωmega ✓\"");
    assert!(u.reply.contains("· f1:") && u.reply.contains("NeedAppearances"), "{}", u.reply);
    assert!(u.old_obj(id.catalog).text.contains("/NeedAppearances true"), "the file already asks viewers to redraw");
    // Characters outside the BMP survive too.
    let s = edit(FORM, "set name 'a😀'");
    assert_eq!(s.see_after[1], "f1 text name \"a😀\"");
}

#[test]
fn two_saves_chain() {
    let id = ids();
    let (_dir, path) = tmp_copy(FORM);
    let b0 = std::fs::read(&path).unwrap();
    let one = step(&path, "set f1 Grace");
    let two = step(&path, "set f1 Alan; set agree on");
    one.assert_appended();
    two.assert_appended();
    let b2 = &two.after;
    assert!(b2.starts_with(&one.after) && one.after.starts_with(&b0), "both originals are prefixes");
    let (r0, r1, r2) = (Rev::last(&b0), Rev::last(&one.after), Rev::last(b2));
    assert_eq!(r2.prev(), Some(r1.xref_at), "the second save chains to the first's xref");
    assert_eq!(r1.prev(), Some(r0.xref_at));
    // The second save's new objects are numbered after the first's.
    assert!(r2.size() > r1.size() && r1.size() > r0.size());
    assert_eq!(two.see_after[1], "f1 text name \"Alan\"");
    assert_eq!(two.see_after[3], "f3 check agree on");
    // The old appearance (object r0.size()) is still in the file, unreferenced.
    assert!(two.new_obj(id.name).text.contains(&format!("/N {} 0 R", two.new_numbers()[0])));
}

#[test]
fn several_ops_in_one_batch() {
    let e = edit(FORM, "set f1 Grace; set agree on; set country Sweden; set f5 pro; set f2 'hi'");
    e.assert_appended();
    assert_eq!(
        e.reply.lines().collect::<Vec<_>>(),
        ["~ f1 \"Grace\"", "~ f3 on", "~ f4 \"Sweden\"", "~ f5 \"pro\"", "~ f2 \"hi\"", "saved form.pdf"]
    );
    assert_eq!(
        e.see_after[..7],
        [
            "form.pdf pdf 1 page, 6 form fields",
            "f1 text name \"Grace\"",
            "f2 text notes \"hi\" multiline",
            "f3 check agree on",
            "f4 choice country \"Sweden\" [Norway|Sweden|Denmark]",
            "f5 radio plan \"pro\" [basic|pro]",
            "f6 text id \"A-1\" readonly",
        ]
    );
    // Three appearances (name, notes, country); the check box and radio add none.
    assert_eq!(e.new_numbers().len(), 3);
}

// ---- refusals leave the file alone ----

#[test]
fn refusals_change_nothing() {
    for (ops, msg) in [
        ("replace p1 'x'", "a PDF's page text changes only with sub pgN 'old' 'new'"),
        ("sub * a b", "its ref is a page or a line of one"),
        ("sub pg1 'no such text' b", "no match for \"no such text\" on pg1"),
        ("insert p1 'x'", "page text changes only with sub"),
        ("delete p1", "page text changes only with sub"),
        ("style p1 Title", "page text changes only with sub"),
        ("set f6 'changed'", "read-only"),
        ("clear id", "read-only"),
        ("set f1 'a name that is longer than twenty chars'", "holds at most 20 characters"),
        ("set f1 'line\\nbreak'", "single-line"),
        ("set f3 maybe", "on or off"),
        ("set f5 gold", "not one of [basic|pro]"),
        ("set f9 x", "no field f9"),
        ("set nope x", "no field 'nope'"),
        ("set f1", "usage: set <field> <value>"),
        ("frobnicate f1", "unknown verb"),
        // One bad op sinks the batch: the good op before it is not saved.
        ("set f1 Grace; set f6 x", "read-only"),
    ] {
        assert_unchanged_on_error(FORM, ops, msg);
    }
}

#[test]
fn a_pdf_that_needs_a_password_is_refused() {
    assert_unchanged_on_error(LOCKED, "set f1 x", "needs a password to open");
    let e = filecrew::see(Path::new(LOCKED), &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("needs a password to open"), "{e}");
}

#[test]
fn a_pdf_without_a_form_has_no_fields_to_fill() {
    // Word writes a hybrid file (classic table, `/XRefStm`, object streams); it
    // is read through the stream (the page tree is in an object stream), and
    // has no AcroForm.
    let tree = filecrew::see(Path::new(PLAIN), &SeeOpts::default()).unwrap();
    let head = tree.lines().next().unwrap();
    assert!(head.starts_with("plain.pdf pdf ") && head.ends_with(", 0 form fields"), "{tree}");
    assert!(!tree.contains("unknown page count"), "{tree}");
    let bytes = std::fs::read(PLAIN).unwrap();
    assert!(bytes.windows(8).any(|w| w == b"/XRefStm") && bytes.windows(7).any(|w| w == b"/ObjStm"), "plain.pdf is no longer a Word hybrid");
    // Its page text reads, through the object streams.
    assert!(tree.contains("\npg1\n") && tree.contains("\n  Annual report\n"), "{tree}");
    assert_unchanged_on_error(PLAIN, "set f1 x", "no form fields");
    assert_unchanged_on_error(PLAIN, "replace p1 x", "page text changes only with sub");
    assert!(filecrew::see(Path::new(PLAIN), &SeeOpts { focus: Some("f1".into()), ..Default::default() }).is_err());
}

#[test]
fn not_a_pdf_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("empty.pdf", &b""[..]),
        ("text.pdf", b"hello world"),
        ("header.pdf", b"%PDF-1.7\n"),
        ("cut.pdf", &std::fs::read(FORM).unwrap()[..2000]),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        assert!(filecrew::see(&p, &SeeOpts::default()).is_err(), "{name}");
        assert!(filecrew::run_do(&p, "set f1 x", &save()).is_err(), "{name}");
        assert_eq!(std::fs::read(&p).unwrap(), bytes, "{name} changed");
    }
}

/// Damaged copies of a real file are errors or clean edits, never panics or
/// hangs: random byte changes aimed at the structure (the field objects and
/// the cross-reference table at the end), and cuts at random lengths.
#[test]
fn damaged_copies_never_panic() {
    let original = std::fs::read(FORM).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.pdf");
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    // Where the field objects start: the first `/Type/Annot` and everything after it.
    let from = original.windows(11).position(|w| w == b"/Type/Annot").unwrap().saturating_sub(40);
    let marks = b"<>[]()/ \n0123456789%#\\RobjendstreamxrefVAS";
    let ops = "set f1 Grace; set agree on; set country Sweden; set plan pro";
    let mut outcomes = [0usize; 2];
    for round in 0..600 {
        let mut bytes = original.clone();
        if round % 6 == 0 {
            bytes.truncate((next() % bytes.len() as u64) as usize);
        } else {
            for _ in 0..1 + next() % 3 {
                let at = from + (next() % (bytes.len() - from) as u64) as usize;
                bytes[at] = if next() % 2 == 0 { marks[(next() % marks.len() as u64) as usize] } else { next() as u8 };
            }
        }
        std::fs::write(&path, &bytes).unwrap();
        let _ = filecrew::see(&path, &SeeOpts { full: true, ..Default::default() });
        match filecrew::run_do(&path, ops, &DoOpts { dry: true, out: None }) {
            Ok(_) => outcomes[0] += 1,
            Err(_) => outcomes[1] += 1,
        }
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "a dry run changed the file");
    }
    // Most single-byte hits land in places the edit doesn't read; some don't.
    assert!(outcomes[0] > 0 && outcomes[1] > 0, "{outcomes:?}");
}

/// A file over 1 GiB is refused from its size, before any of it is read.
#[test]
fn a_file_over_1_gib_is_refused_before_it_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.pdf");
    let f = std::fs::File::create(&path).unwrap();
    f.set_len((1 << 30) + 1).unwrap();
    drop(f);
    let t = std::time::Instant::now();
    let e = filecrew::see(&path, &SeeOpts::default()).unwrap_err();
    assert!(e.to_string().contains("larger than 1 GiB"), "{e}");
    let e = filecrew::run_do(&path, "set f1 x", &save()).unwrap_err();
    assert!(e.to_string().contains("larger than 1 GiB"), "{e}");
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
}

// ---- saving ----

#[test]
fn dry_run_and_out() {
    let (dir, path) = tmp_copy(FORM);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "set f1 Grace", &DoOpts { dry: true, out: None }).unwrap();
    assert_eq!(r, "~ f1 \"Grace\"\ndry run: nothing saved");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let out = dir.path().join("copy.pdf");
    let r = filecrew::run_do(&path, "set f1 Grace", &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
    assert!(r.ends_with("saved copy.pdf"), "{r}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the original is untouched");
    let copy = std::fs::read(&out).unwrap();
    assert!(copy.starts_with(&before) && copy.len() > before.len());
    assert!(filecrew::run_do(&path, "set f1 x", &DoOpts { dry: false, out: Some(dir.path().join("x.docx")) }).is_err());
    no_temp_files(dir.path());
}

#[test]
fn a_read_only_file_is_refused() {
    let (dir, path) = tmp_copy(FORM);
    let before = std::fs::read(&path).unwrap();
    set_readonly(&path, true);
    let err = filecrew::run_do(&path, "set f1 Grace", &save()).unwrap_err();
    set_readonly(&path, false);
    assert!(err.to_string().contains("is read-only"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    no_temp_files(dir.path());
}

// ---- the fixture rewritten with a cross-reference stream ----
//
// No program on this machine writes a PDF with a cross-reference stream and
// form fields (LibreOffice writes classic tables; Word's export is a hybrid
// file without fields), so the files below are `form.pdf` rewritten here: its
// non-stream objects (the fields, widgets, catalog) go into one object
// stream, the streams stay where they are, and the classic table becomes a
// cross-reference stream or, for a hybrid file, a table plus `/XRefStm`.

#[derive(Clone, Copy, Debug)]
enum Layout {
    Stream,
    StreamDeflated,
    Hybrid,
}

const LAYOUTS: [Layout; 3] = [Layout::Stream, Layout::StreamDeflated, Layout::Hybrid];

fn zlib(b: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

/// `/W [1 4 2]` row.
fn xrow(kind: u8, a: usize, b: usize) -> [u8; 7] {
    let (a, b) = ((a as u32).to_be_bytes(), (b as u16).to_be_bytes());
    [kind, a[0], a[1], a[2], a[3], b[0], b[1]]
}

fn rewrite(classic: &[u8], layout: Layout) -> Vec<u8> {
    let rev = Rev::last(classic);
    let head_end = *rev.entries.values().min().unwrap();
    let mut out = classic[..head_end].to_vec();
    let max = *rev.entries.keys().max().unwrap();
    let mut slots: std::collections::BTreeMap<u32, [u8; 7]> = Default::default();
    let mut packed: Vec<(u32, Vec<u8>)> = Vec::new();
    for (&n, &off) in &rev.entries {
        let end = off + classic[off..].windows(6).position(|w| w == b"endobj").unwrap() + 6;
        let raw = &classic[off..end];
        let is_stream = raw.windows(6).enumerate().any(|(i, w)| w == b"stream" && i > 0 && raw[i - 1] != b'd');
        if is_stream {
            slots.insert(n, xrow(1, out.len(), 0));
            out.extend_from_slice(raw);
            out.push(b'\n');
        } else {
            let at = raw.windows(3).position(|w| w == b"obj").unwrap() + 3;
            packed.push((n, raw[at..raw.len() - 6].trim_ascii().to_vec()));
        }
    }
    // One object stream holds every other object.
    let (stm, xnum) = (max + 1, max + 2);
    let (mut head, mut body) = (String::new(), Vec::new());
    for (n, text) in &packed {
        head.push_str(&format!("{n} {} ", body.len()));
        body.extend_from_slice(text);
        body.push(b'\n');
    }
    let first = head.len() + 1;
    let data = [format!("{head}\n").into_bytes(), body].concat();
    let deflate = !matches!(layout, Layout::Stream);
    let (filter, bytes) = if deflate { ("/Filter/FlateDecode", zlib(&data)) } else { ("", data) };
    slots.insert(stm, xrow(1, out.len(), 0));
    for (i, (n, _)) in packed.iter().enumerate() {
        slots.insert(*n, xrow(2, stm as usize, i));
    }
    out.extend(format!("{stm} 0 obj\n<</Type/ObjStm/N {}/First {first}{filter}/Length {}>>\nstream\n", packed.len(), bytes.len()).bytes());
    out.extend(&bytes);
    out.extend(b"\nendstream\nendobj\n");

    let size = xnum + 1;
    let keys: String = ["Root", "Info", "ID"].iter().filter_map(|k| rev.trailer_key(k).map(|v| format!("/{k} {v}"))).collect();
    let at = out.len();
    let xref_obj = |out: &mut Vec<u8>, index: &str, rows: Vec<u8>, trailer: &str, predict: bool| {
        let (filter, bytes) = if deflate {
            let raw = if predict {
                let mut p = Vec::new();
                let mut prev = [0u8; 7];
                for r in rows.chunks(7) {
                    p.push(2);
                    p.extend(r.iter().zip(&prev).map(|(c, q)| c.wrapping_sub(*q)));
                    prev.copy_from_slice(r);
                }
                p
            } else {
                rows
            };
            let parms = if predict { "/DecodeParms<</Predictor 12/Columns 7>>" } else { "" };
            (format!("/Filter/FlateDecode{parms}"), zlib(&raw))
        } else {
            (String::new(), rows)
        };
        out.extend(format!("{xnum} 0 obj\n<</Type/XRef/Size {size}/W[1 4 2]{index}{trailer}{filter}/Length {}>>\nstream\n", bytes.len()).bytes());
        out.extend(&bytes);
        out.extend(b"\nendstream\nendobj\n");
    };
    if let Layout::Hybrid = layout {
        let listed: Vec<u32> = packed.iter().map(|p| p.0).collect();
        let mut index = String::new();
        let mut i = 0;
        while i < listed.len() {
            let mut j = i + 1;
            while j < listed.len() && listed[j] == listed[j - 1] + 1 {
                j += 1;
            }
            index.push_str(&format!("{} {} ", listed[i], j - i));
            i = j;
        }
        let rows = listed.iter().flat_map(|n| slots[n]).collect();
        xref_obj(&mut out, &format!("/Index[{}]", index.trim_end()), rows, "", false);
        let table = out.len();
        out.extend(format!("xref\n0 {size}\n").bytes());
        for n in 0..size {
            let s = if n == xnum { Some(xrow(1, at, 0)) } else { slots.get(&n).copied().filter(|s| s[0] == 1) };
            match s {
                Some(s) => out.extend(format!("{:010} 00000 n \n", u32::from_be_bytes([s[1], s[2], s[3], s[4]])).bytes()),
                None if n == 0 => out.extend(b"0000000000 65535 f \n"),
                None => out.extend(b"0000000000 00000 f \n"),
            }
        }
        out.extend(format!("trailer\n<</Size {size}{keys}/XRefStm {at}>>\nstartxref\n{table}\n%%EOF\n").bytes());
    } else {
        slots.insert(xnum, xrow(1, at, 0));
        let rows: Vec<u8> = (0..size).flat_map(|n| slots.get(&n).copied().unwrap_or(if n == 0 { xrow(0, 0, 65535) } else { xrow(0, 0, 0) })).collect();
        xref_obj(&mut out, "", rows, &keys, true);
        out.extend(format!("startxref\n{at}\n%%EOF\n").bytes());
    }
    out
}

/// `form.pdf` rewritten as `layout`, saved as `form.pdf` in a fresh folder.
fn rewritten(layout: Layout) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("form.pdf");
    std::fs::write(&path, rewrite(&std::fs::read(FORM).unwrap(), layout)).unwrap();
    (dir, path)
}

/// The last `startxref` of a file.
fn last_startxref(b: &[u8]) -> usize {
    let at = b.windows(9).rposition(|w| w == b"startxref").unwrap();
    str_of(&b[at + 9..]).split_whitespace().next().unwrap().parse().unwrap()
}

#[test]
fn the_rewritten_fixtures_read_like_the_original() {
    for layout in LAYOUTS {
        let (_dir, path) = rewritten(layout);
        let b = std::fs::read(&path).unwrap();
        assert!(b.windows(8).any(|w| w == b"/ObjStm/"), "{layout:?} has an object stream");
        assert_eq!(b.windows(6).any(|w| w == b"\nxref\n"), matches!(layout, Layout::Hybrid), "{layout:?}");
        assert_eq!(common::see_full(&path), TREE, "{layout:?}");
        let zoom = filecrew::see(&path, &SeeOpts { focus: Some("country".into()), ..Default::default() }).unwrap();
        assert_eq!(zoom.lines().next().unwrap(), TREE[4], "{layout:?}");
    }
}

#[test]
fn a_cross_reference_stream_file_is_updated_with_a_stream() {
    for layout in [Layout::Stream, Layout::StreamDeflated] {
        let (dir, path) = rewritten(layout);
        let before = std::fs::read(&path).unwrap();
        let reply = filecrew::run_do(&path, "set f1 Grace; set agree on; set country Sweden; set f5 pro; set f2 'one\\ntwo'", &save()).unwrap();
        assert!(reply.contains("~ f1 \"Grace\""), "{reply}");
        no_temp_files(dir.path());
        let after = std::fs::read(&path).unwrap();
        assert!(after[..before.len()] == before[..], "{layout:?}: the original bytes changed");
        let new = &after[before.len()..];
        let text = str_of(new);
        assert!(text.contains("/Type/XRef") && !text.contains("trailer") && !text.contains("\nxref\n"), "{layout:?}: {text}");
        assert!(text.contains(&format!("/Prev {}", last_startxref(&before))), "{layout:?}: {text}");
        // /Root, /Info and /ID are copied raw from the old stream's dictionary.
        let old_dict = str_of(&before[before.windows(10).rposition(|w| w == b"/Type/XRef").unwrap()..]);
        for key in ["/Root ", "/Info ", "/ID "] {
            let copy = |d: &str| d[d.find(key).unwrap() + key.len()..].split("/Length").next().unwrap().to_string();
            let (old_v, new_v) = (copy(&old_dict), text.split(key).nth(1).unwrap().to_string());
            assert!(new_v.starts_with(old_v.split('/').next().unwrap().trim_end()), "{layout:?} {key}: {old_v} / {new_v}");
        }
        let x = last_startxref(&after);
        assert!(x >= before.len() && str_of(&after[x..x + 30]).contains(" 0 obj\n<</Type/XRef"), "startxref");
        assert_eq!(
            common::see_full(&path)[..7],
            [
                TREE[0],
                "f1 text name \"Grace\"",
                "f2 text notes \"one\\ntwo\" multiline",
                "f3 check agree on",
                "f4 choice country \"Sweden\" [Norway|Sweden|Denmark]",
                "f5 radio plan \"pro\" [basic|pro]",
                TREE[6],
            ],
            "{layout:?}"
        );
        // Two more saves chain on.
        filecrew::run_do(&path, "set f1 Alan", &save()).unwrap();
        let two = std::fs::read(&path).unwrap();
        assert!(two[..after.len()] == after[..]);
        assert!(str_of(&two[after.len()..]).contains(&format!("/Prev {x}")));
        filecrew::run_do(&path, "clear f1; set f3 off", &save()).unwrap();
        let three = std::fs::read(&path).unwrap();
        assert!(str_of(&three[two.len()..]).contains(&format!("/Prev {}", last_startxref(&two))));
        assert_eq!(common::see_full(&path)[1], "f1 text name \"\"");
        assert_eq!(common::see_full(&path)[3], "f3 check agree off");
        // A rejected op leaves the file as it was.
        assert_unchanged_on_error(path.to_str().unwrap(), "set f6 x", "read-only");
    }
}

#[test]
fn a_hybrid_file_is_updated_with_a_classic_section() {
    let (dir, path) = rewritten(Layout::Hybrid);
    let before = std::fs::read(&path).unwrap();
    filecrew::run_do(&path, "set f1 Grace; set f5 pro", &save()).unwrap();
    no_temp_files(dir.path());
    let after = std::fs::read(&path).unwrap();
    assert!(after[..before.len()] == before[..]);
    let text = str_of(&after[before.len()..]);
    assert!(text.contains("\nxref\n") && text.contains("trailer") && !text.contains("/Type/XRef"), "{text}");
    assert!(text.contains(&format!("/Prev {}", last_startxref(&before))), "{text}");
    let tree = common::see_full(&path);
    assert_eq!(tree[1], "f1 text name \"Grace\"");
    assert_eq!(tree[5], "f5 radio plan \"pro\" [basic|pro]");
}

#[test]
fn a_dry_run_on_a_stream_file_changes_nothing() {
    let (_dir, path) = rewritten(Layout::StreamDeflated);
    let before = std::fs::read(&path).unwrap();
    let r = filecrew::run_do(&path, "set f1 Grace", &DoOpts { dry: true, out: None }).unwrap();
    assert_eq!(r, "~ f1 \"Grace\"\ndry run: nothing saved");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Damaged copies of the rewritten files are errors or clean edits, never panics.
#[test]
fn damaged_stream_copies_never_panic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.pdf");
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let ops = "set f1 Grace; set agree on; set country Sweden; set plan pro";
    for layout in LAYOUTS {
        let original = rewrite(&std::fs::read(FORM).unwrap(), layout);
        for round in 0..300 {
            let mut bytes = original.clone();
            if round % 5 == 0 {
                bytes.truncate((next() % bytes.len() as u64) as usize);
            } else {
                for _ in 0..1 + next() % 3 {
                    let at = (next() % bytes.len() as u64) as usize;
                    bytes[at] = next() as u8;
                }
            }
            std::fs::write(&path, &bytes).unwrap();
            let _ = filecrew::see(&path, &SeeOpts { full: true, ..Default::default() });
            let _ = filecrew::run_do(&path, ops, &DoOpts { dry: true, out: None });
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "a dry run changed the file");
        }
    }
}

// ---- the Windows PDF reader ----

/// Loads and renders page 1 of every edited file with Windows.Data.Pdf, in
/// Windows PowerShell 5.1. Run it with:
///   cargo test --test pdf -- --ignored
#[test]
#[ignore = "needs Windows PowerShell 5.1 (Windows.Data.Pdf); run with --ignored"]
fn windows_pdf_reader_renders_every_edit() {
    let dir = tempfile::tempdir().unwrap();
    let mut files = vec![FORM.to_string(), PLAIN.to_string()];
    let cases = [
        ("text", "set f1 Grace"),
        ("multiline", "set f2 'one\\ntwo\\nthree'"),
        ("check", "set f3 on"),
        ("choice", "set f4 Sweden"),
        ("radio", "set f5 pro"),
        ("unicode-latin1", "set f1 'Zoë Ångström'"),
        ("unicode-utf16", "set f1 'Ωmega ✓'"),
        ("cleared", "set f3 on; set f5 pro; clear f3; clear f5; clear f1; clear f4"),
        ("all", "set f1 Grace; set agree on; set country Sweden; set f5 pro; set f2 'Hello\\nthere'"),
    ];
    for (name, ops) in cases {
        let path = dir.path().join(format!("{name}.pdf"));
        std::fs::copy(FORM, &path).unwrap();
        filecrew::run_do(&path, ops, &save()).unwrap();
        files.push(path.display().to_string());
    }
    // Two saves in a row.
    let chain = dir.path().join("chain.pdf");
    std::fs::copy(FORM, &chain).unwrap();
    filecrew::run_do(&chain, "set f1 Grace", &save()).unwrap();
    filecrew::run_do(&chain, "set f1 Alan; set f3 on", &save()).unwrap();
    files.push(chain.display().to_string());
    // Page text changed in place.
    let text = dir.path().join("page-text.pdf");
    std::fs::copy(PLAIN, &text).unwrap();
    filecrew::run_do(&text, "sub pg1 '12%' '21%'; sub pg1 'Annual report' 'Annual plan'", &save()).unwrap();
    files.push(text.display().to_string());

    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tests/pdf-check.ps1"])
        .args(&files)
        .output()
        .expect("powershell.exe must be on PATH (this test needs Windows)");
    let text = str_of(&out.stdout);
    assert!(out.status.success(), "pdf-check.ps1 failed:\n{text}\n{}", str_of(&out.stderr));
    for f in &files {
        assert!(text.lines().any(|l| l.starts_with("OK ") && l.contains(f.as_str())), "no OK line for {f}:\n{text}");
    }
    println!("{text}");
}

// ---- a small PDF reader for the checks above ----

/// One cross-reference section and its trailer, read from the end of `bytes`.
struct Rev {
    xref_at: usize,
    entries: std::collections::BTreeMap<u32, usize>,
    trailer: String,
}

impl Rev {
    /// The section the last `startxref` names.
    fn last(bytes: &[u8]) -> Rev {
        // Offsets are byte offsets: slice the bytes, and turn into text only
        // the cross-reference table and trailer (plain ASCII) at the end.
        let at = bytes.windows(9).rposition(|w| w == b"startxref").expect("startxref");
        let xref_at: usize = str_of(&bytes[at + 9..]).split_whitespace().next().unwrap().parse().unwrap();
        let table = str_of(&bytes[xref_at..]);
        assert!(table.starts_with("xref"), "startxref does not point at an xref table");
        let mut lines = table[4..].split('\n').map(|l| l.trim_end_matches('\r'));
        let mut entries = std::collections::BTreeMap::new();
        let mut trailer = String::new();
        while let Some(line) = lines.next() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line == "trailer" {
                trailer = lines.take_while(|l| *l != "startxref").collect::<Vec<_>>().join("\n");
                break;
            }
            let (first, count) = line.split_once(' ').expect("subsection header");
            let (first, count): (u32, u32) = (first.parse().unwrap(), count.parse().unwrap());
            for i in 0..count {
                let e = lines.next().unwrap();
                let (off, rest) = e.split_once(' ').unwrap();
                if rest.trim_end().ends_with('n') {
                    entries.insert(first + i, off.parse().unwrap());
                }
            }
        }
        Rev { xref_at, entries, trailer }
    }

    fn trailer_key(&self, key: &str) -> Option<String> {
        let at = self.trailer.find(&format!("/{key}"))? + key.len() + 1;
        let rest = &self.trailer[at..];
        let end = value_end(rest.as_bytes(), skip_ws(rest.as_bytes(), 0));
        Some(rest[..end].trim().to_string())
    }

    fn trailer_ref(&self, key: &str) -> Option<u32> {
        self.trailer_key(key)?.split(' ').next()?.parse().ok()
    }

    fn size(&self) -> u32 {
        self.trailer_key("Size").unwrap().parse().unwrap()
    }

    fn prev(&self) -> Option<usize> {
        self.trailer_key("Prev").map(|p| p.parse().unwrap())
    }

    /// Object `n` as written in this section.
    fn object(&self, bytes: &[u8], n: u32) -> Obj {
        let off = *self.entries.get(&n).unwrap_or_else(|| panic!("object {n} is not in this section"));
        let end = bytes[off..].windows(6).position(|w| w == b"endobj").unwrap() + off + 6;
        let text = str_of(&bytes[off..end]);
        assert!(text.starts_with(&format!("{n} 0 obj")), "{text}");
        Obj { text }
    }
}

/// An object's text, `N 0 obj ... endobj`.
struct Obj {
    text: String,
}

impl Obj {
    /// `(key, key start, value start, value end)` for each top-level key of the first dictionary.
    fn keys(&self) -> Vec<(String, usize, usize, usize)> {
        let b = self.text.as_bytes();
        let mut i = self.text.find("<<").expect("a dictionary") + 2;
        let mut out = Vec::new();
        loop {
            i = skip_ws(b, i);
            if b[i..].starts_with(b">>") {
                return out;
            }
            assert_eq!(b[i], b'/', "expected a key at {i} in {}", self.text);
            let mut j = i + 1;
            while !b[j].is_ascii_whitespace() && !b"/<>[](){}%".contains(&b[j]) {
                j += 1;
            }
            let key = self.text[i + 1..j].to_string();
            let start = skip_ws(b, j);
            let end = value_end(b, start);
            out.push((key, i, start, end));
            i = end;
        }
    }

    /// The text with the value of each of `keys` replaced by `…` (every key must be there).
    fn blank(&self, keys: &[&str]) -> String {
        let spans = self.keys();
        let mut out = String::new();
        let mut at = 0;
        for (k, _, s, e) in spans {
            if keys.contains(&k.as_str()) {
                out.push_str(&self.text[at..s]);
                out.push('…');
                at = e;
            }
        }
        out.push_str(&self.text[at..]);
        out
    }

    /// The object with each of `keys` and its value cut out.
    fn strip(&self, keys: &[&str]) -> Obj {
        let mut out = String::new();
        let mut at = 0;
        for (k, ks, _, e) in self.keys() {
            if keys.contains(&k.as_str()) {
                out.push_str(&self.text[at..ks]);
                at = e;
            }
        }
        out.push_str(&self.text[at..]);
        Obj { text: out }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// One past the PDF value that starts at `i`.
fn value_end(b: &[u8], i: usize) -> usize {
    match b[i] {
        b'<' if b.get(i + 1) == Some(&b'<') => balanced(b, i),
        b'[' => balanced(b, i),
        b'(' => string_end(b, i),
        b'<' => i + b[i..].iter().position(|&c| c == b'>').unwrap() + 1,
        b'/' => {
            let mut j = i + 1;
            while j < b.len() && !b[j].is_ascii_whitespace() && !b"/<>[](){}%".contains(&b[j]) {
                j += 1;
            }
            j
        }
        _ => {
            let mut j = i;
            while j < b.len() && !b[j].is_ascii_whitespace() && !b"/<>[](){}%".contains(&b[j]) {
                j += 1;
            }
            // `12 0 R`
            let k = skip_ws(b, j);
            let mut m = k;
            while b.get(m).is_some_and(u8::is_ascii_digit) {
                m += 1;
            }
            let r = skip_ws(b, m);
            if m > k && b[i..j].iter().all(u8::is_ascii_digit) && b.get(r) == Some(&b'R') {
                return r + 1;
            }
            j
        }
    }
}

fn string_end(b: &[u8], i: usize) -> usize {
    let (mut depth, mut j) = (0, i);
    loop {
        match b[j] {
            b'\\' => j += 1,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
}

/// End of the `<<...>>` or `[...]` that starts at `i`.
fn balanced(b: &[u8], i: usize) -> usize {
    let (mut depth, mut j) = (0i32, i);
    loop {
        match b[j] {
            b'(' => {
                j = string_end(b, j);
                continue;
            }
            b'<' if b.get(j + 1) == Some(&b'<') => {
                depth += 1;
                j += 1;
            }
            b'>' if b.get(j + 1) == Some(&b'>') => {
                depth -= 1;
                j += 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            b'<' => j += b[j..].iter().position(|&c| c == b'>').unwrap(),
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
}

/// Edge saves a filled form with an update whose radio parent repeats
/// `/FT/Btn`. Such a file reads, and edits on top of Edge's update.
#[test]
fn a_form_saved_by_edge_reads_and_edits() {
    const EDGE: &str = "tests/fixtures/form-edge.pdf";
    let bytes = std::fs::read(EDGE).unwrap();
    assert!(bytes.windows(13).any(|w| w == b"/DV/basic/FT/"), "form-edge.pdf no longer has Edge's repeated key");
    let e = edit(EDGE, "set plan pro; set name 'After Edge'; set agree off");
    e.assert_appended();
    assert_eq!(e.see_before[1..6], ["f1 text name \"Edge Ada\"", "f2 text notes \"\" multiline", "f3 check agree on", "f4 choice country \"Sweden\" [Norway|Sweden|Denmark]", "f5 radio plan \"basic\" [basic|pro]"]);
    assert_eq!(e.see_after[1..6], ["f1 text name \"After Edge\"", "f2 text notes \"\" multiline", "f3 check agree off", "f4 choice country \"Sweden\" [Norway|Sweden|Denmark]", "f5 radio plan \"pro\" [basic|pro]"]);
}

// ---------- encrypted files ----------

/// Files encrypted by pypdf from form.pdf, with an owner
/// password only, so they open without one:
///   w = pypdf.PdfWriter(clone_from=pypdf.PdfReader("form.pdf"))
///   w.encrypt(user_password="", owner_password="owner-pw", algorithm="AES-256",
///             permissions_flag=UserAccessPermissions(0xFFFFF0C4))   # print only
/// enc-text.pdf has every permission; enc-locked.pdf has the
/// user password "secret".
#[test]
fn an_encrypted_file_that_opens_without_a_password_is_read() {
    let plain = see_full(FORM.as_ref());
    for alg in ["rc4-40", "rc4-128", "aes-128", "aes-256-r5", "aes-256"] {
        let name = format!("enc-{alg}.pdf");
        let got = see_full(format!("tests/fixtures/{name}").as_ref());
        assert_eq!(got[0], format!("{name} pdf 1 page, 6 form fields"));
        assert_eq!(got[1], "· encrypted, opens without a password: read only; its owner restricts copying text");
        // Field values (strings) and page text (streams) both decrypt.
        assert_eq!(got[2..], plain[1..], "{alg}");
    }
    let text = see_full("tests/fixtures/enc-text.pdf".as_ref());
    assert_eq!(text[1], "· encrypted, opens without a password: read only");
    assert_eq!(text[2..], plain[1..]);
}

#[test]
fn encrypted_files_are_not_edited_and_locked_ones_are_refused() {
    let (_dir, path) = tmp_copy("tests/fixtures/enc-aes-256.pdf");
    let before = std::fs::read(&path).unwrap();
    for dry in [true, false] {
        let e = filecrew::run_do(&path, "set name 'Grace'", &DoOpts { dry, out: None }).unwrap_err().to_string();
        assert_eq!(e, "this PDF is encrypted; filecrew reads it but can't edit it");
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let e = filecrew::see("tests/fixtures/enc-locked.pdf".as_ref(), &SeeOpts::default()).unwrap_err().to_string();
    assert_eq!(e, "PDF needs a password to open; filecrew can't read it");
}

#[test]
fn damaged_encryption_dictionaries_are_errors_not_panics() {
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    // Flip bytes all over the file, the encryption dictionary included.
    for f in ["enc-rc4-40.pdf", "enc-aes-128.pdf", "enc-aes-256.pdf"] {
        let good = std::fs::read(format!("tests/fixtures/{f}")).unwrap();
        for _ in 0..120 {
            let mut bad = good.clone();
            for _ in 0..1 + next() % 4 {
                let i = (next() % bad.len() as u64) as usize;
                bad[i] = next() as u8;
            }
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path().join("x.pdf");
            std::fs::write(&p, &bad).unwrap();
            let _ = filecrew::see(&p, &SeeOpts { full: true, ..Default::default() });
        }
    }
}
