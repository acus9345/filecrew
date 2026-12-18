//! Tests on small hand-built PDFs: structures the LibreOffice fixtures don't
//! have (inheritance, choice kinds, direct dictionaries, hybrid files), every
//! refusal, and hostile input.

use super::*;
use crate::script;

const HELV: &str = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>";
const STREAM: &str = "<</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Length 0>>\nstream\n\nendstream";

/// A PDF with a catalog (AcroForm as a direct dictionary, as LibreOffice
/// writes it), one page, font object 5, empty streams 6 and 7, and `objs`.
#[derive(Default)]
struct Doc<'a> {
    top: &'a str,
    /// More keys for the page dictionary (object 3).
    page: &'a str,
    /// More page references after `3 0 R` in the page tree's `/Kids`.
    kids: &'a str,
    acro: &'a str,
    catalog: &'a str,
    trailer: &'a str,
    objs: Vec<(u32, &'a str)>,
}

impl Doc<'_> {
    /// Every object of the document, in number order of the list.
    fn objects(&self) -> Vec<(u32, String)> {
        let catalog = format!(
            "<</Type/Catalog/Pages 2 0 R{}/AcroForm<</Fields[{}]/DR<</Font<</Helv 5 0 R>>>>/DA(/Helv 10 Tf 0 g){}>>>>",
            self.catalog, self.top, self.acro
        );
        let mut objs: Vec<(u32, String)> = vec![
            (1, catalog),
            (2, format!("<</Type/Pages/Kids[3 0 R {}]/Count {}>>", self.kids, 1 + self.kids.matches(" R").count())),
            (3, format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]{}>>", self.page)),
            (5, HELV.into()),
            (6, STREAM.into()),
            (7, STREAM.into()),
        ];
        objs.extend(self.objs.iter().map(|(n, b)| (*n, b.to_string())));
        objs
    }

    fn build(&self) -> Vec<u8> {
        let objs = self.objects();
        let max = objs.iter().map(|o| o.0).max().unwrap_or(0);
        let mut b = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offs = vec![None; max as usize + 1];
        for (n, body) in &objs {
            offs[*n as usize] = Some(b.len());
            b.extend(format!("{n} 0 obj\n{body}\nendobj\n").bytes());
        }
        let x = b.len();
        b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", max + 1).bytes());
        for o in &offs[1..] {
            match o {
                Some(o) => b.extend(format!("{o:010} 00000 n \n").bytes()),
                None => b.extend(b"0000000000 00000 f \n"),
            }
        }
        b.extend(format!("trailer\n<</Size {}/Root 1 0 R{}>>\nstartxref\n{x}\n%%EOF\n", max + 1, self.trailer).bytes());
        b
    }
}

fn text_field(n: u32, extra: &str) -> String {
    format!("{n} 0 R|<</Type/Annot/Subtype/Widget/FT/Tx/T(t{n})/Rect[10 10 110 30]{extra}>>")
}

/// A doc whose top-level fields are the given `(number, dictionary)` pairs.
fn doc_of(fields: &[(u32, &str)]) -> Vec<u8> {
    let top: String = fields.iter().map(|(n, _)| format!("{n} 0 R ")).collect();
    Doc { top: &top, objs: fields.to_vec(), ..Default::default() }.build()
}

fn run(bytes: &[u8], ops: &str) -> Result<(Vec<String>, Vec<u8>)> {
    let ops = script::parse(ops)?;
    let (lines, out) = plan(bytes, &ops)?;
    Ok((lines, out.expect("an update")))
}

fn fail(bytes: &[u8], ops: &str) -> String {
    match run(bytes, ops) {
        Ok(_) => panic!("`{ops}` was accepted"),
        Err(e) => format!("{e:#}"),
    }
}

/// The `see` lines about the form: the page text lines (`pg1 ...` and the
/// indented text under it) are left out; `page_text` tests those.
fn see_all(bytes: &[u8]) -> Vec<String> {
    let opts = SeeOpts { full: true, ..Default::default() };
    see(bytes, "t.pdf", &opts).unwrap().lines().filter(|l| !l.starts_with("pg") && !l.starts_with("  ")).map(str::to_string).collect()
}

/// `from` replaced by `to` in the bytes (the files have a binary comment, so not a `String`).
fn replace(b: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = b.windows(from.len()).position(|w| w == from.as_bytes()).unwrap_or_else(|| panic!("no {from:?} in the file"));
    [&b[..at], to.as_bytes(), &b[at + from.len()..]].concat()
}

fn appended(orig: &[u8], out: &[u8]) -> String {
    assert!(out.starts_with(orig), "the original is not a prefix");
    String::from_utf8_lossy(&out[orig.len()..]).into_owned()
}

const T1: (u32, &str) = (10, "<</Type/Annot/Subtype/Widget/FT/Tx/T(name)/Rect[10 10 110 30]/V(Ada)>>");

#[test]
fn inherited_keys_and_dotted_names() {
    let b = Doc {
        top: "10 0 R",
        objs: vec![
            (10, "<</T(addr)/FT/Tx/DA(/Helv 9 Tf 0 g)/Kids[11 0 R 12 0 R]>>"),
            (11, "<</Parent 10 0 R/T(city)/Subtype/Widget/Rect[10 10 110 30]/V(Oslo)>>"),
            (12, "<</Parent 10 0 R/T(zip)/Subtype/Widget/Rect[10 40 110 60]>>"),
        ],
        ..Default::default()
    }
    .build();
    assert_eq!(see_all(&b), ["t.pdf pdf 1 page, 2 form fields", "f1 text addr.city \"Oslo\"", "f2 text addr.zip \"\""]);
    let (lines, out) = run(&b, "set addr.zip 12345; set f1 Bergen").unwrap();
    assert_eq!(lines, ["~ f2 \"12345\"", "~ f1 \"Bergen\""]);
    let new = appended(&b, &out);
    // The inherited DA (9 pt) is used, and keys the field lacked are inserted.
    assert!(new.contains("/Helv 9 Tf"), "{new}");
    assert!(new.contains("(12345) Tj"), "{new}");
    assert!(new.contains("/V (12345)"), "{new}");
    assert!(new.contains("/AP <</N "), "{new}");
    assert_eq!(see_all(&out)[1..], ["f1 text addr.city \"Bergen\"", "f2 text addr.zip \"12345\""]);
    assert!(fail(&b, "set addr x").contains("group of fields"));
    assert!(fail(&b, "set city x").contains("no field 'city'"));
    assert!(fail(&b, "set f3 x").contains("no field f3"));
}

#[test]
fn choice_kinds() {
    let combo = "<</Type/Annot/Subtype/Widget/FT/Ch/T(c)/Ff 131072/Rect[10 10 110 30]/Opt[(Norway)[(se)(Sweden)]]/V(Norway)/DA(/Helv 8 Tf 0 g)>>";
    let edit = "<</Type/Annot/Subtype/Widget/FT/Ch/T(e)/Ff 393216/Rect[10 40 110 60]/Opt[(A)(B)]/V(A)>>";
    let list = "<</Type/Annot/Subtype/Widget/FT/Ch/T(l)/Rect[10 70 110 120]/Opt[(A)(B)(C)]/V(A)/I[0]/AP<</N 6 0 R>>>>";
    let b = doc_of(&[(10, combo), (11, edit), (12, list)]);
    assert_eq!(
        see_all(&b)[1..],
        [
            "f1 choice c \"Norway\" [Norway|Sweden]",
            "f2 choice e \"A\" [A|B] editable",
            "f3 choice l \"A\" [A|B|C] list"
        ]
    );
    // A pair's display text is accepted and its export value is stored.
    let (_, out) = run(&b, "set c Sweden").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/V(se)"), "{new}");
    assert!(new.contains("(Sweden) Tj"), "the drop-down shows the display text: {new}");
    assert_eq!(see_all(&out)[1], "f1 choice c \"Sweden\" [Norway|Sweden]");
    // The export value works as well.
    run(&b, "set c se").unwrap();
    assert!(fail(&b, "set c Narnia").contains("not one of the options [Norway|Sweden]"));
    assert!(fail(&b, "set l D").contains("not one of the options"));
    // An editable combo takes anything.
    let (_, out) = run(&b, "set e Narnia").unwrap();
    assert_eq!(see_all(&out)[2], "f2 choice e \"Narnia\" [A|B] editable");
    // A list box is drawn option by option, the selection highlighted, and its index follows.
    let (lines, out) = run(&b, "set l C").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/I[2]"), "{new}");
    assert!(new.contains("0.6 0.756 0.854 rg"), "the selected row is highlighted: {new}");
    assert!(new.contains("(A) Tj") && new.contains("(B) Tj") && new.contains("(C) Tj"), "{new}");
    assert!(new.contains("/N 13 0 R"), "the old appearance is replaced, not dropped: {new}");
    assert!(!new.contains("NeedAppearances") && lines == ["~ f3 \"C\""], "{lines:?}");
    assert_eq!(see_all(&out)[3], "f3 choice l \"C\" [A|B|C] list");
    // clear
    let (_, out) = run(&b, "clear l; clear c").unwrap();
    assert_eq!(see_all(&out)[1..=1], ["f1 choice c \"\" [Norway|Sweden]"]);
    assert!(appended(&b, &out).contains("/I[]"));
    // An editable value can't keep an /I in step.
    let with_i = "<</Type/Annot/Subtype/Widget/FT/Ch/T(e)/Ff 393216/Rect[10 40 110 60]/Opt[(A)(B)]/V(A)/I[0]>>";
    let b2 = doc_of(&[(11, with_i)]);
    assert!(fail(&b2, "set e Narnia").contains("selection index"));
    run(&b2, "set e B").unwrap();
}

#[test]
fn need_appearances_is_set_only_when_needed() {
    // Text the PDF's font can't draw (Cyrillic) leaves no appearance to build.
    let t = "<</Type/Annot/Subtype/Widget/FT/Tx/T(l)/Rect[10 70 110 120]/V(A)>>";
    // Missing: inserted into the catalog's direct AcroForm dictionary.
    let b = Doc { top: "10 0 R", objs: vec![(10, t)], ..Default::default() }.build();
    let (_, out) = run(&b, "set l 'Ада'").unwrap();
    let new = appended(&b, &out);
    assert!(new.starts_with("1 0 obj") && new.contains("/NeedAppearances true"), "{new}");
    // false: replaced.
    let b = Doc { top: "10 0 R", acro: "/NeedAppearances false", objs: vec![(10, t)], ..Default::default() }.build();
    let (_, out) = run(&b, "set l 'Ада'").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/NeedAppearances true") && !new.contains("false"), "{new}");
    // Already true: the catalog is not rewritten.
    let b = Doc { top: "10 0 R", acro: "/NeedAppearances true", objs: vec![(10, t)], ..Default::default() }.build();
    let (_, out) = run(&b, "set l 'Ада'").unwrap();
    assert!(!appended(&b, &out).starts_with("1 0 obj"));
    // Text that can be drawn leaves the AcroForm alone.
    let b = doc_of(&[T1]);
    let (_, out) = run(&b, "set name Grace").unwrap();
    assert!(!appended(&b, &out).contains("NeedAppearances"));
    // A list box whose font can't draw an option is left to the viewer too.
    let list = "<</Type/Annot/Subtype/Widget/FT/Ch/T(l)/Rect[10 70 110 120]/Opt[(A)<FEFF0416>]/V(A)>>";
    let b = doc_of(&[(10, list)]);
    let (lines, out) = run(&b, "set l A").unwrap();
    assert!(appended(&b, &out).contains("/NeedAppearances true") && lines.iter().any(|l| l.starts_with("· f1:")), "{lines:?}");
}

#[test]
fn value_encodings_and_appearance_strategy() {
    let b = doc_of(&[T1]);
    // Latin-1 fits PDFDocEncoding and the font: literal /V, drawn appearance.
    let (_, out) = run(&b, "set name 'Zoë (Å)'").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/V(Zo\\353 \\(\\305\\))"), "{new}");
    assert!(new.contains("(Zo\\353 \\(\\305\\)) Tj"), "{new}");
    assert_eq!(see_all(&out)[1], "f1 text name \"Zoë (Å)\"");
    // Cyrillic needs UTF-16BE, and the font can't draw it: no appearance, NeedAppearances.
    let (lines, out) = run(&b, "set name 'Ада'").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/V<FEFF041004340430>"), "{new}");
    assert!(new.contains("/NeedAppearances true"), "{new}");
    assert!(!new.contains("/AP"), "{new}");
    assert!(lines.iter().any(|l| l.starts_with("· f1:")), "{lines:?}");
    assert_eq!(see_all(&out)[1], "f1 text name \"Ада\"");
    // Emoji (a surrogate pair) round-trips.
    let (_, out) = run(&b, "set name 'x😀'").unwrap();
    assert_eq!(see_all(&out)[1], "f1 text name \"x😀\"");
    // Euro is in WinAnsi but not PDFDocEncoding: UTF-16 value, drawn appearance.
    let (_, out) = run(&b, "set name '5€'").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/V<FEFF0035"), "{new}");
    assert!(new.contains("(5\\200) Tj"), "{new}");
}

#[test]
fn newer_value_wins_and_shows_once() {
    let b = doc_of(&[T1]);
    let (lines, out) = run(&b, "set f1 a; set name b; set f1 c").unwrap();
    assert_eq!(lines, ["~ f1 \"c\""]);
    assert_eq!(see_all(&out)[1], "f1 text name \"c\"");
    // One object, one appearance, not three.
    let new = appended(&b, &out);
    assert_eq!(new.matches("/Subtype/Form").count(), 1);
}

#[test]
fn border_and_background_come_from_mk() {
    let w = "<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/Rect[10 10 110 30]/MK<</BC[0 0 1]/BG[1 1 0.5]>>/BS<</W 2>>>>";
    let b = doc_of(&[(10, w)]);
    let (_, out) = run(&b, "set a x").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("1 1 0.5 rg\n0 0 100 20 re f\n0 0 1 RG\n2 w\n1 1 98 18 re S"), "{new}");
    // A rotated widget is not drawn by filecrew.
    let w = "<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/Rect[10 10 110 30]/MK<</R 90>>>>";
    let (lines, _) = run(&doc_of(&[(10, w)]), "set a x").unwrap();
    assert!(lines.iter().any(|l| l.starts_with("· f1:")), "{lines:?}");
}

#[test]
fn every_widget_of_a_field_is_redrawn() {
    let b = Doc {
        top: "10 0 R",
        objs: vec![
            (10, "<</T(n)/FT/Tx/Kids[11 0 R 12 0 R]>>"),
            (11, "<</Parent 10 0 R/Subtype/Widget/Rect[0 0 50 20]/AP<</N 6 0 R/D 7 0 R>>>>"),
            (12, "<</Parent 10 0 R/Subtype/Widget/Rect[0 40 80 60]>>"),
        ],
        ..Default::default()
    }
    .build();
    let (_, out) = run(&b, "set n hi").unwrap();
    let new = appended(&b, &out);
    assert_eq!(new.matches("/Subtype/Form").count(), 2, "{new}");
    // Only /N is replaced; the widget's /D survives.
    assert!(new.contains("/N 13 0 R/D 7 0 R"), "{new}");
    assert!(new.contains("BBox[0 0 50 20]") && new.contains("BBox[0 0 80 20]"), "{new}");
}

#[test]
fn check_and_radio_edit_only_v_and_as() {
    let on = "<</Type/Annot/Subtype/Widget/FT/Btn/T(c)/Rect[0 0 10 10]/V/Off/AS/Off/AP<</N<</Yes 6 0 R/Off 7 0 R>>>>>>";
    let radio = "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R 13 0 R]/V/a>>";
    let k1 = "<</Parent 11 0 R/Subtype/Widget/Rect[0 20 10 30]/AS/a/AP<</N<</a 6 0 R/Off 7 0 R>>>>>>";
    let k2 = "<</Parent 11 0 R/Subtype/Widget/Rect[0 40 10 50]/AS/Off/AP<</N<</b 6 0 R/Off 7 0 R>>>>>>";
    let b = Doc { top: "10 0 R 11 0 R", objs: vec![(10, on), (11, radio), (12, k1), (13, k2)], ..Default::default() }.build();
    assert_eq!(see_all(&b)[1..], ["f1 check c off", "f2 radio r \"a\" [a|b]"]);
    let (lines, out) = run(&b, "set c on; set r b").unwrap();
    assert_eq!(lines, ["~ f1 on", "~ f2 \"b\""]);
    let new = appended(&b, &out);
    assert!(new.contains("/V/Yes") && new.contains("/AS/Yes"), "{new}");
    assert!(!new.contains("/Subtype/Form"), "no new appearance objects: {new}");
    assert_eq!(see_all(&out)[1..], ["f1 check c on", "f2 radio r \"b\" [a|b]"]);
    // Off again; a radio can be cleared.
    let (_, out2) = run(&out, "set c off; clear r").unwrap();
    assert_eq!(see_all(&out2)[1..], ["f1 check c off", "f2 radio r \"\" [a|b]"]);
    let (lines, _) = run(&out, "set r off").unwrap();
    assert_eq!(lines, ["~ f2 off"]);
    // Words people use.
    for v in ["on", "ON", "true", "yes", "1"] {
        run(&b, &format!("set c {v}")).unwrap();
    }
    assert!(fail(&b, "set c maybe").contains("on or off"));
    assert!(fail(&b, "set r c").contains("not one of [a|b]"));
    assert_eq!(run(&b, "set r B").unwrap().0, ["~ f2 \"b\""], "state names match without case");
}

#[test]
fn a_check_box_needs_one_on_state() {
    let none = "<</FT/Btn/T(c)/Subtype/Widget/Rect[0 0 10 10]/AP<</N<</Off 6 0 R>>>>>>";
    let two = "<</FT/Btn/T(c)/Subtype/Widget/Rect[0 0 10 10]/AP<</N<</Yes 6 0 R/Ja 7 0 R/Off 7 0 R>>>>>>";
    let bare = "<</FT/Btn/T(c)/Subtype/Widget/Rect[0 0 10 10]>>";
    assert!(fail(&doc_of(&[(10, none)]), "set c on").contains("no 'on' appearance state"));
    assert!(fail(&doc_of(&[(10, two)]), "set c on").contains("several 'on' states"));
    assert!(fail(&doc_of(&[(10, bare)]), "set c on").contains("no 'on' appearance state"));
    // Turning one off needs no state, and writes the keys that were missing.
    let (_, out) = run(&doc_of(&[(10, bare)]), "set c off").unwrap();
    assert_eq!(see_all(&out)[1], "f1 check c off");
}

#[test]
fn what_is_refused_and_why() {
    let w = |extra: &str, ft: &str| format!("<</Type/Annot/Subtype/Widget/FT/{ft}/T(x)/Rect[0 0 10 10]{extra}>>");
    for (dict, op, want) in [
        (w("/Ff 1", "Tx"), "set x y", "read-only"),
        (w("/Ff 1", "Tx"), "clear x", "read-only"),
        (w("", "Sig"), "set x y", "signature field"),
        (w("/Ff 65536", "Btn"), "set x y", "push button"),
        (w("/Ff 8192", "Tx"), "set x y", "password field"),
        (w("/Ff 1048576", "Tx"), "set x y", "file-select"),
        (w("/Ff 16777216/MaxLen 5", "Tx"), "set x y", "comb field"),
        (w("/Ff 33554432", "Tx"), "set x y", "rich text"),
        (w("/RV(<body/>)", "Tx"), "set x y", "rich text"),
        (w("/MaxLen 3", "Tx"), "set x abcd", "holds at most 3 characters; the value has 4"),
        (w("", "Tx"), "set x 'a\\nb'", "single-line"),
        (w("", "Tx"), "set x 'a\\tb'", "control character U+0009"),
        (w("/V 7 0 R", "Tx"), "set x y", "stream"),
        ("<</Type/Annot/Subtype/Widget/T(x)/Rect[0 0 10 10]>>".to_string(), "set x y", "no field type"),
        (w("", "Tx"), "set x", "usage: set <field> <value>"),
        (w("", "Tx"), "set x y z", "usage: set <field> <value>"),
        (w("", "Tx"), "clear", "usage: clear <field>"),
        (w("", "Tx"), "frobnicate x", "unknown verb 'frobnicate' for pdf"),
        (w("", "Tx"), "replace p1 'text'", "a PDF's page text changes only with sub pgN 'old' 'new'"),
        (w("", "Tx"), "sub * a b", "its ref is a page or a line of one: pg1, pg2.l14"),
        (w("", "Tx"), "sub pg1:pg2 a b", "its ref is a page or a line of one"),
        (w("", "Tx"), "sub pg1 a", "usage: sub pgN 'old' 'new'"),
        (w("", "Tx"), "sub pg9 a b", "no page pg9; this PDF has 1 page"),
        (w("", "Tx"), "insert p1 'x'", "page text changes only with sub"),
        (w("", "Tx"), "delete p1", "page text changes only with sub"),
        (w("", "Tx"), "style p1 Title", "page text changes only with sub"),
    ] {
        let b = doc_of(&[(10, &dict)]);
        let got = fail(&b, op);
        assert!(got.contains(want), "`{op}` on {dict}\n  got: {got}\n want: {want}");
    }
    // A multiline field takes line breaks, stored as CR.
    let m = "<</Type/Annot/Subtype/Widget/FT/Tx/Ff 4096/T(m)/Rect[0 0 100 40]/DA(/Helv 8 Tf 0 g)>>";
    let b = doc_of(&[(10, m)]);
    let (_, out) = run(&b, "set m 'a\\nb\\nc'").unwrap();
    assert!(appended(&b, &out).contains("/V (a\\rb\\rc)"));
    assert_eq!(see_all(&out)[1], "f1 text m \"a\\nb\\nc\" multiline");
}

#[test]
fn file_level_refusals() {
    let ok = |extra: Doc| {
        let b = Doc { top: "10 0 R", objs: vec![T1], ..extra }.build();
        // Reading always works; only editing is refused.
        assert_eq!(see_all(&b)[1], "f1 text name \"Ada\"");
        fail(&b, "set name Grace")
    };
    assert!(ok(Doc { acro: "/XFA 7 0 R", ..Default::default() }).contains("XFA"));
    assert!(ok(Doc { catalog: "/Perms<</DocMDP 7 0 R>>", ..Default::default() }).contains("/Perms"));
    assert!(ok(Doc { acro: "/SigFlags 3", ..Default::default() }).contains("signed"));
    // SigFlags without "signatures exist" (append-only alone) is fine.
    let b = Doc { top: "10 0 R", acro: "/SigFlags 2", objs: vec![T1], ..Default::default() }.build();
    run(&b, "set name Grace").unwrap();
    // An unsigned signature field is not a reason to refuse.
    let sig = "<</Type/Annot/Subtype/Widget/FT/Sig/T(s)/Rect[0 0 10 10]>>";
    let b = doc_of(&[T1, (11, sig)]);
    assert_eq!(see_all(&b)[1..], ["f1 text name \"Ada\"", "f2 sig s unsigned"]);
    run(&b, "set name Grace").unwrap();
    // A signed one is.
    let signed = "<</Type/Annot/Subtype/Widget/FT/Sig/T(s)/Rect[0 0 10 10]/V 7 0 R>>";
    let b = doc_of(&[T1, (11, signed)]);
    assert_eq!(see_all(&b)[2], "f2 sig s signed");
    assert!(fail(&b, "set name Grace").contains("signed signature field"));
    // No form at all.
    let none = Doc::default().build();
    // Blank the AcroForm out without moving any byte.
    let acro = "/AcroForm<</Fields[]/DR<</Font<</Helv 5 0 R>>>>/DA(/Helv 10 Tf 0 g)>>";
    let none = replace(&none, acro, &" ".repeat(acro.len()));
    assert_eq!(see(&none, "n.pdf", &SeeOpts::default()).unwrap(), "n.pdf pdf 1 page, 0 form fields\npg1 no text");
    assert!(fail(&none, "set a b").contains("no form fields"));
}

#[test]
fn a_bad_xrefstm_is_refused() {
    // /XRefStm is a byte offset of a cross-reference stream, not a reference.
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/XRefStm 7 0 R", ..Default::default() }.build();
    let e = see(&b, "h.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("/XRefStm"), "{e}");
    assert!(fail(&b, "set name Grace").contains("/XRefStm"));
    // An offset that is not a cross-reference stream.
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/XRefStm 9", ..Default::default() }.build();
    assert!(see(&b, "h.pdf", &SeeOpts::default()).is_err());
}

#[test]
fn encrypted_files_are_refused_by_see_and_do() {
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/Encrypt 7 0 R", ..Default::default() }.build();
    let e = see(&b, "e.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("encrypted"), "{e}");
    assert!(fail(&b, "set name x").contains("encrypted"));
    // Also when the cross-reference is a stream or a hybrid.
    for p in [Pack::default(), Pack { hybrid: true, ..Default::default() }] {
        let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/Encrypt 7 0 R", ..Default::default() }.build_stream(p);
        assert!(see(&b, "e.pdf", &SeeOpts::default()).unwrap_err().to_string().contains("encrypted"));
        assert!(fail(&b, "set name x").contains("encrypted"));
    }
}

#[test]
fn appended_trailer_chains_back() {
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/ID[<AA><BB>]/Info 3 0 R", ..Default::default() }.build();
    let old_x: usize = {
        let s = String::from_utf8_lossy(&b).into_owned();
        s[s.rfind("startxref\n").unwrap() + 10..].lines().next().unwrap().parse().unwrap()
    };
    let (_, out) = run(&b, "set name Grace").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains(&format!("/Prev {old_x}")), "{new}");
    assert!(new.contains("/Root 1 0 R/Info 3 0 R/ID [<AA><BB>]"), "{new}");
    assert!(new.contains("/Size 12"), "{new}");
    assert!(new.ends_with("%%EOF\n"));
    // startxref names the new xref section.
    let x: usize = new.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
    assert!(out[x..].starts_with(b"xref\n"));
    // Object 10 (the field) and 11 (its new appearance) only: one subsection.
    assert!(new.contains("xref\n10 2\n"), "{new}");
    assert!(new.starts_with("10 0 obj"), "{new}");
}

#[test]
fn trailing_garbage_and_missing_newline() {
    let b = doc_of(&[T1]);
    let mut raw = b.clone();
    raw.truncate(raw.len() - 1); // no newline after %%EOF
    for tail in [&b""[..], b"\x00\x00trailing junk", b"\r\n\r\n"] {
        let mut x = raw.clone();
        x.extend(tail);
        let (_, out) = run(&x, "set name Grace").unwrap();
        assert!(out.starts_with(&x));
        assert_eq!(see_all(&out)[1], "f1 text name \"Grace\"");
        // The update starts on its own line.
        let new = &out[x.len()..];
        assert!(new.starts_with(b"\n") || tail.ends_with(b"\n"), "{:?}", &new[..10]);
    }
    // Garbage past the search window hides the trailer.
    let mut far = b.clone();
    far.extend(vec![b' '; 3000]);
    assert!(see(&far, "f.pdf", &SeeOpts::default()).is_err());
}

#[test]
fn one_save_chains_onto_the_last() {
    let b = doc_of(&[T1]);
    let (_, one) = run(&b, "set name Grace").unwrap();
    let (_, two) = run(&one, "set name Alan").unwrap();
    assert!(two.starts_with(&one) && one.starts_with(&b));
    assert_eq!(see_all(&two)[1], "f1 text name \"Alan\"");
    let (_, three) = run(&two, "clear name").unwrap();
    assert_eq!(see_all(&three)[1], "f1 text name \"\"");
}

#[test]
fn broken_trees_are_errors_not_hangs() {
    // Kids that point back up.
    let b = doc_of(&[(10, "<</T(a)/Kids[10 0 R]>>")]);
    assert_eq!(see_all(&b), ["t.pdf pdf 1 page, 0 form fields"]);
    // The same field listed twice shows once.
    let b = Doc { top: "10 0 R 10 0 R", objs: vec![T1], ..Default::default() }.build();
    assert_eq!(see_all(&b).len(), 2);
    // Nesting beyond the limit.
    let mut objs: Vec<(u32, String)> = Vec::new();
    for i in 0..60u32 {
        objs.push((10 + i, format!("<</T(n{i})/Kids[{} 0 R]>>", 11 + i)));
    }
    objs.push((70, "<</T(leaf)/FT/Tx/Subtype/Widget/Rect[0 0 1 1]>>".into()));
    let refs: Vec<(u32, &str)> = objs.iter().map(|(n, s)| (*n, s.as_str())).collect();
    let b = Doc { top: "10 0 R", objs: refs, ..Default::default() }.build();
    let e = see(&b, "d.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("nested more than"), "{e}");
    // A field that is a direct object.
    let b = Doc { top: "<</T(a)>>", ..Default::default() }.build();
    assert!(see(&b, "d.pdf", &SeeOpts::default()).is_err());
    // A reference with the wrong generation.
    let b = Doc { top: "10 7 R", objs: vec![T1], ..Default::default() }.build();
    let e = see(&b, "g.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("generation"), "{e}");
}

#[test]
fn zoom_ranges_and_budget_hint() {
    let objs: Vec<(u32, String)> = (0..30).map(|i| (10 + i, text_field(10 + i, "").split('|').nth(1).unwrap().to_string())).collect();
    let refs: Vec<(u32, &str)> = objs.iter().map(|(n, s)| (*n, s.as_str())).collect();
    let b = doc_of(&refs);
    let opts = SeeOpts { budget: 300, ..Default::default() };
    let s = see(&b, "m.pdf", &opts).unwrap();
    assert!(s.starts_with("m.pdf pdf 1 page, 30 form fields\nf1 text t10"), "{s}");
    let last = s.lines().last().unwrap();
    assert!(last.starts_with("… +") && last.contains("see m.pdf f") && last.contains(":f30 or --full"), "{last}");
    // The hint's ref works.
    let from = last.split("see m.pdf ").nth(1).unwrap().split(' ').next().unwrap();
    let z = see(&b, "m.pdf", &SeeOpts { focus: Some(from.into()), ..Default::default() }).unwrap();
    assert!(z.lines().count() > 3 && z.lines().last().unwrap().starts_with("f30 text"), "{z}");
    // Single field: line plus details.
    let one = see(&b, "m.pdf", &SeeOpts { focus: Some("t12".into()), ..Default::default() }).unwrap();
    assert_eq!(one, "f3 text t12 \"\"\n  obj 12");
    for bad in ["f0", "f31", "f5:f2", "f1:x", "nope"] {
        assert!(see(&b, "m.pdf", &SeeOpts { focus: Some(bad.into()), ..Default::default() }).is_err(), "{bad}");
    }
}

/// Deterministic noise.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn hostile_input_never_panics() {
    let radio = "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/a>>";
    let k1 = "<</Parent 11 0 R/Subtype/Widget/Rect[0 20 10 30]/AS/a/AP<</N<</a 6 0 R/Off 7 0 R>>>>>>";
    let combo = "<</Type/Annot/Subtype/Widget/FT/Ch/T(c)/Ff 131072/Rect[10 10 110 30]/Opt[(A)(B)]/V(A)>>";
    let b = Doc { top: "10 0 R 11 0 R 13 0 R", objs: vec![T1, (11, radio), (12, k1), (13, combo)], ..Default::default() }.build();
    let ops = script::parse("set name Grace; set r on; set c B").unwrap();
    let poke = |bytes: &[u8]| {
        let _ = see(bytes, "h.pdf", &SeeOpts { full: true, ..Default::default() });
        let _ = see(bytes, "h.pdf", &SeeOpts { focus: Some("f1".into()), ..Default::default() });
        let _ = plan(bytes, &ops);
    };
    // Every truncation.
    for n in 0..b.len() {
        poke(&b[..n]);
    }
    // Random byte changes, with bias toward structure characters.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let marks = b"<>[]()/ \n0123456789%#\\RobjendstreamxrefV";
    for _ in 0..4000 {
        let mut x = b.clone();
        for _ in 0..1 + rng.next() % 4 {
            let at = (rng.next() % x.len() as u64) as usize;
            x[at] = if rng.next().is_multiple_of(2) { marks[(rng.next() % marks.len() as u64) as usize] } else { rng.next() as u8 };
        }
        poke(&x);
    }
    // Absurd sizes: no allocation by claimed size.
    let huge = replace(&replace(&b, "xref\n0 ", "xref\n0 99999999999999"), "/Count 1", "/Count 99999999999999999999");
    poke(&huge);
    let deep = format!("%PDF-1.4\n1 0 obj\n{}\nendobj\nxref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<</Size 2/Root 1 0 R>>\nstartxref\n{}\n%%EOF\n", "[".repeat(200_000), 9 + 20 + 200_000);
    poke(deep.as_bytes());
}

/// A file in the layout of a linearized PDF: the last `startxref` names a
/// first-page section near the top, whose trailer chains back with /Prev to
/// the main section at the end.
fn two_section_file() -> Vec<u8> {
    use std::collections::HashMap;
    fn put(b: &mut Vec<u8>, at: &mut HashMap<u32, usize>, n: u32, body: &str) {
        at.insert(n, b.len());
        b.extend(format!("{n} 0 obj\n{body}\nendobj\n").bytes());
    }
    fn entry(at: &HashMap<u32, usize>, n: u32) -> String {
        format!("{:010} 00000 n \n", at[&n])
    }
    let mut b = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut at = HashMap::new();
    put(&mut b, &mut at, 1, "<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[10 0 R]/DR<</Font<</Helv 5 0 R>>>>/DA(/Helv 10 Tf 0 g)>>>>");
    put(&mut b, &mut at, 3, "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>");
    let first = b.len();
    // Section A. Its /Prev is a fixed-width placeholder, patched once section B's offset is known.
    b.extend(
        format!(
            "xref\n1 1\n{}3 1\n{}trailer\n<</Size 11/Root 1 0 R/Prev 0000000000>>\nstartxref\n0\n%%EOF\n",
            entry(&at, 1),
            entry(&at, 3)
        )
        .bytes(),
    );
    put(&mut b, &mut at, 2, "<</Type/Pages/Kids[3 0 R]/Count 1>>");
    put(&mut b, &mut at, 5, HELV);
    put(&mut b, &mut at, 10, "<</Type/Annot/Subtype/Widget/FT/Tx/T(name)/Rect[10 10 110 30]/V(Ada)>>");
    let main = b.len();
    b.extend(
        format!(
            "xref\n2 1\n{}5 1\n{}10 1\n{}trailer\n<</Size 11/Root 1 0 R>>\nstartxref\n{first}\n%%EOF\n",
            entry(&at, 2),
            entry(&at, 5),
            entry(&at, 10)
        )
        .bytes(),
    );
    let prev = b.windows(15).position(|w| w == b"/Prev 000000000").unwrap() + 6;
    b[prev..prev + 10].copy_from_slice(format!("{main:010}").as_bytes());
    b
}

#[test]
fn linearized_layout_chains_from_the_first_page_section() {
    let b = two_section_file();
    assert_eq!(see_all(&b), ["t.pdf pdf 1 page, 1 form field", "f1 text name \"Ada\""]);
    let (_, out) = run(&b, "set name Grace").unwrap();
    assert_eq!(see_all(&out)[1], "f1 text name \"Grace\"");
    // The new section chains to the one the file's last startxref named.
    let first: usize = {
        let s = String::from_utf8_lossy(&b).into_owned();
        s[s.rfind("startxref\n").unwrap() + 10..].lines().next().unwrap().parse().unwrap()
    };
    assert!(appended(&b, &out).contains(&format!("/Prev {first}")));
    // And once more on the result.
    let (_, again) = run(&out, "set name Alan").unwrap();
    assert_eq!(see_all(&again)[1], "f1 text name \"Alan\"");
}

// ---- review fixes ----

/// `from` replaced by `to` (bytes, any length) in the first place it occurs.
fn replace_bytes(b: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = b.windows(from.len()).position(|w| w == from).expect("pattern in the file");
    [&b[..at], to, &b[at + from.len()..]].concat()
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Run `f` and fail if it takes longer than `secs`.
fn within<T>(secs: u64, what: &str, f: impl FnOnce() -> T) -> T {
    let t = std::time::Instant::now();
    let r = f();
    assert!(t.elapsed().as_secs() < secs, "{what} took {:?}", t.elapsed());
    r
}

#[test]
fn many_choice_fields_share_one_huge_option_list_without_quadratic_cost() {
    // 1,000 drop-downs on one 200,000-entry /Opt array: the list is read once.
    let opts = format!("[{}]", "() ".repeat(200_000));
    let fields: Vec<(u32, String)> = (0..1000u32)
        .map(|i| (20 + i, format!("<</FT/Ch/Ff 131072/T(c{i})/Opt 5 0 R/Rect[0 0 100 20]/Subtype/Widget/V()>>")))
        .collect();
    let top: String = fields.iter().map(|(n, _)| format!("{n} 0 R ")).collect();
    let mut objs: Vec<(u32, &str)> = vec![(8, &opts)];
    objs.extend(fields.iter().map(|(n, b)| (*n, b.as_str())));
    let b = Doc { top: &top, objs, ..Default::default() }.build();
    // The array is object 8 above; point the fields at it.
    let b = replace_all(&b, "/Opt 5 0 R", "/Opt 8 0 R");
    let lines = within(20, "see", || see_all(&b));
    assert_eq!(lines.len(), 1001);
    assert!(lines[1].starts_with("f1 choice c0 \"\" [") && lines[1].contains("|…+"), "{}", lines[1]);
    let (reply, out) = within(20, "set + verify", || run(&b, "set f1 ''").unwrap());
    assert_eq!(reply, ["~ f1 \"\""]);
    assert!(out.starts_with(&b));
}

/// Every occurrence of `from` replaced by `to` (not the same length: only for
/// objects that sit after the offsets that matter, or in a rebuilt file).
fn replace_all(b: &[u8], from: &str, to: &str) -> Vec<u8> {
    // Same length keeps every xref offset valid.
    assert_eq!(from.len(), to.len());
    let mut out = b.to_vec();
    let f = from.as_bytes();
    let mut i = 0;
    while i + f.len() <= out.len() {
        if &out[i..i + f.len()] == f {
            out[i..i + f.len()].copy_from_slice(to.as_bytes());
            i += f.len();
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn a_radio_widget_with_a_huge_number_of_states_is_listed_and_refused_quickly() {
    let states: String = (0..40_000).map(|i| format!("/s{i} 6 0 R ")).collect();
    let w = format!("<</Subtype/Widget/Parent 10 0 R/Rect[0 0 10 10]/AS/Off/AP<</N<</Off 6 0 R {states}>>>>>>");
    let r = "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/Off>>";
    let b = Doc { top: "10 0 R", objs: vec![(10, r), (12, &w)], ..Default::default() }.build();
    let lines = within(3, "see", || see_all(&b));
    assert_eq!(lines[1], "f1 radio r \"\" [more than 1000 states]");
    let e = within(3, "set", || fail(&b, "set r s1"));
    assert!(e.contains("more than 1000 appearance states"), "{e}");
    // Many widgets that add up to too many states are refused as well.
    let kids: String = (0..1200).map(|i| format!("{} 0 R ", 100 + i)).collect();
    let r = format!("<</FT/Btn/Ff 49152/T(r)/Kids[{kids}]/V/Off>>");
    let ws: Vec<(u32, String)> = (0..1200u32)
        .map(|i| (100 + i, format!("<</Subtype/Widget/Parent 10 0 R/Rect[0 0 10 10]/AS/Off/AP<</N<</Off 6 0 R/s{i} 6 0 R>>>>>>")))
        .collect();
    let mut objs: Vec<(u32, &str)> = vec![(10, &r)];
    objs.extend(ws.iter().map(|(n, b)| (*n, b.as_str())));
    let b = Doc { top: "10 0 R", objs, ..Default::default() }.build();
    let e = within(5, "set", || fail(&b, "set r s1"));
    assert!(e.contains("more than 1000 appearance states"), "{e}");
    // A normal group is untouched.
    let w = "<</Subtype/Widget/Parent 10 0 R/Rect[0 0 10 10]/AS/Off/AP<</N<</Off 6 0 R/a 6 0 R>>>>>>";
    let b = Doc { top: "10 0 R", objs: vec![(10, "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/Off>>"), (12, w)], ..Default::default() }.build();
    run(&b, "set r a").unwrap();
}

#[test]
fn binary_strings_in_the_trailer_and_the_font_survive_byte_for_byte() {
    let id = b"/ID [(\xe2\x00\xff\x81)(\xe2\x00\xff\x81)]";
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/ID[(abcd)(abcd)]", ..Default::default() }.build();
    let b = replace_bytes(&replace_bytes(&b, b"(abcd)", b"(\xe2\x00\xff\x81)"), b"(abcd)", b"(\xe2\x00\xff\x81)");
    let (_, out) = run(&b, "set name Grace").unwrap();
    assert!(find_bytes(&out[b.len()..], id), "the /ID bytes changed: {:?}", String::from_utf8_lossy(&out[b.len()..]));
    assert!(!find_bytes(&out[b.len()..], "\u{FFFD}".as_bytes()));
    // A binary string inside a direct font dictionary is copied into the appearance's resources.
    let f = "<</Type/Annot/Subtype/Widget/FT/Tx/T(n)/Rect[10 10 110 30]/DA(/Fx 10 Tf 0 g)/DR<</Font<</Fx <</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding/Junk(ABCD)>>>>>>>>";
    let b = replace_bytes(&doc_of(&[(10, f)]), b"(ABCD)", b"(\xe2\x00\xff\x81)");
    let (lines, out) = run(&b, "set n x").unwrap();
    assert_eq!(lines, ["~ f1 \"x\""], "the appearance was drawn");
    assert!(find_bytes(&out[b.len()..], b"/Junk(\xe2\x00\xff\x81)"), "{:?}", String::from_utf8_lossy(&out[b.len()..]));
}

#[test]
fn fonts_whose_encoding_is_not_known_are_not_drawn() {
    let field = |font: &str| {
        format!("<</FT/Tx/T(n)/Rect[0 0 100 20]/Subtype/Widget/DA(/F1 10 Tf 0 g)/DR<</Font<</F1 {font}>>>>>>")
    };
    let drawn = |font: &str| -> bool {
        let f = field(font);
        let b = doc_of(&[(10, &f)]);
        let (lines, out) = run(&b, "set n Ada").unwrap();
        let wrote_ap = appended(&b, &out).contains("/Subtype/Form");
        assert_eq!(wrote_ap, !lines.iter().any(|l| l.starts_with("· f1:")), "{lines:?}");
        wrote_ap
    };
    let base = "/Type/Font/Subtype/Type1";
    assert!(drawn(&format!("<<{base}/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>")));
    assert!(drawn(&format!("<<{base}/BaseFont/Helvetica>>")), "a standard font with its own encoding");
    assert!(drawn(&format!("<<{base}/BaseFont/Courier/Encoding/MacRomanEncoding>>")));
    // /Differences can remap ASCII (diffs.pdf).
    assert!(!drawn(&format!("<<{base}/BaseFont/Helvetica/Encoding<</Differences[65/B 66/C]>>>>")));
    assert!(!drawn(&format!("<<{base}/BaseFont/Helvetica/Encoding<</BaseEncoding/WinAnsiEncoding/Differences[65/B]>>>>")));
    // Symbol fonts (zadb.pdf).
    assert!(!drawn(&format!("<<{base}/BaseFont/ZapfDingbats>>")));
    assert!(!drawn(&format!("<<{base}/BaseFont/Symbol/Encoding/WinAnsiEncoding>>")));
    // No /Encoding and not a standard family: its own encoding is unknown.
    assert!(!drawn(&format!("<<{base}/BaseFont/Fancy>>")));
    assert!(!drawn(&format!("<<{base}/BaseFont/Fancy/FirstChar 32/LastChar 33/Widths[300 300]>>")));
    assert!(drawn(&format!("<<{base}/BaseFont/Fancy/Encoding/WinAnsiEncoding/FirstChar 32/LastChar 126/Widths[{}]>>", "500 ".repeat(95))));
    // An encoding name filecrew doesn't know.
    assert!(!drawn(&format!("<<{base}/BaseFont/Helvetica/Encoding/MacExpertEncoding>>")));
}

#[test]
fn a_da_font_name_is_decoded_before_the_lookup() {
    let f = "<</FT/Tx/T(n)/Rect[0 0 100 20]/Subtype/Widget/DA(/F#201 10 Tf 0 g)/DR<</Font<</F#201 5 0 R>>>>>>";
    let b = doc_of(&[(10, f)]);
    let (lines, out) = run(&b, "set n Ada").unwrap();
    assert_eq!(lines, ["~ f1 \"Ada\""]);
    let new = appended(&b, &out);
    assert!(new.contains("/F#201 10 Tf") && new.contains("<</F#201 5 0 R>>"), "{new}");
}

#[test]
fn a_widget_shared_by_two_fields_is_refused_not_an_internal_error() {
    let stream = "<</Length 0>>\nstream\n\nendstream";
    let w = "<</Subtype/Widget/Rect[0 0 10 10]/AP<</N<</Yes 13 0 R/Off 13 0 R>>>>>>";
    let b = Doc {
        top: "10 0 R 11 0 R",
        objs: vec![
            (10, "<</FT/Btn/T(a)/Kids[12 0 R]>>"),
            (11, "<</FT/Btn/T(b)/Kids[12 0 R]>>"),
            (12, w),
            (13, stream),
        ],
        ..Default::default()
    }
    .build();
    assert_eq!(see_all(&b)[1..], ["f1 check a off", "f2 check b off"]);
    for op in ["set a on", "set b on", "clear a"] {
        let e = fail(&b, op);
        assert!(e.contains("widget object 12 is shared by fields 'a' and 'b'"), "{op}: {e}");
    }
    // A field that is also another field's widget (a kid pointing at a field).
    let b = Doc {
        top: "10 0 R 11 0 R",
        objs: vec![(10, "<</FT/Btn/T(a)/Kids[11 0 R]>>"), (11, "<</FT/Btn/T(b)/Subtype/Widget/Rect[0 0 1 1]>>")],
        ..Default::default()
    }
    .build();
    // 11 has a /T, so it is a field under 10, not a widget: nothing is shared.
    assert_eq!(see_all(&b).len(), 2);
}

#[test]
fn a_widget_listed_twice_in_kids_counts_once() {
    let stream = "<</Length 0>>\nstream\n\nendstream";
    let w = "<</Subtype/Widget/Rect[0 0 10 10]/AP<</N<</Yes 13 0 R/Off 13 0 R>>>>>>";
    let b = Doc {
        top: "10 0 R",
        objs: vec![(10, "<</FT/Btn/T(a)/Kids[12 0 R 12 0 R]>>"), (12, w), (13, stream)],
        ..Default::default()
    }
    .build();
    let (lines, out) = run(&b, "set a on").unwrap();
    assert_eq!(lines, ["~ f1 on"]);
    assert_eq!(see_all(&out)[1], "f1 check a on");
    // The widget's /AS is written once.
    assert_eq!(appended(&b, &out).matches("/AS").count(), 1);
}

#[test]
fn clearing_a_choice_with_an_empty_export_option_selects_it() {
    let c = "<</FT/Ch/Ff 131072/T(c)/Opt[[()(None)][(a)(A)]]/V(a)/Rect[0 0 100 20]/Subtype/Widget>>";
    let b = doc_of(&[(10, c)]);
    assert_eq!(see_all(&b)[1], "f1 choice c \"A\" [None|A]");
    let (lines, out) = run(&b, "clear c").unwrap();
    assert_eq!(lines, ["~ f1 \"None\""]);
    assert_eq!(see_all(&out)[1], "f1 choice c \"None\" [None|A]");
    // And selecting it by name gives the same.
    let (_, out2) = run(&b, "set c None").unwrap();
    assert_eq!(see_all(&out2)[1], see_all(&out)[1]);
    // With an /I array the index follows.
    let c = "<</FT/Ch/Ff 131072/T(c)/Opt[[()(None)][(a)(A)]]/V(a)/I[1]/Rect[0 0 100 20]/Subtype/Widget>>";
    let (_, out) = run(&doc_of(&[(10, c)]), "clear c").unwrap();
    assert!(appended(&doc_of(&[(10, c)]), &out).contains("/I[0]"));
}

#[test]
fn utf8_state_names_read_and_write() {
    let w = "<</Subtype/Widget/Parent 10 0 R/Rect[0 0 10 10]/AS/Off/AP<</N<</M#C3#A4nnlich 6 0 R/Off 6 0 R>>>>>>";
    let b = Doc { top: "10 0 R", objs: vec![(10, "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/Off>>"), (12, w)], ..Default::default() }.build();
    assert_eq!(see_all(&b)[1], "f1 radio r \"\" [Männlich]");
    let (lines, out) = run(&b, "set r Männlich").unwrap();
    assert_eq!(lines, ["~ f1 \"Männlich\""]);
    let new = appended(&b, &out);
    assert!(new.contains("/V/M#C3#A4nnlich") || new.contains("/V /M#C3#A4nnlich"), "{new}");
    assert_eq!(see_all(&out)[1], "f1 radio r \"Männlich\" [Männlich]");
    // A name that is not UTF-8 still reads (as PDFDocEncoding).
    assert_eq!(text::name_text(b"M\xe4nnlich"), "Männlich");
}

#[test]
fn object_numbers_stay_below_the_limit() {
    let b = doc_of(&[T1]);
    // /Size 8388607: the new appearance gets 8388607, the last number allowed.
    let ok = replace_bytes(&b, b"/Size 11", b"/Size 8388607");
    let (_, out) = run(&ok, "set name Grace").unwrap();
    assert!(appended(&ok, &out).contains("8388607 0 obj"));
    assert!(appended(&ok, &out).contains("/Size 8388608"));
    // One more, or the largest possible, is refused for edits and still readable.
    for size in ["8388608", "4294967295"] {
        let big = replace_bytes(&b, b"/Size 11", format!("/Size {size}").as_bytes());
        assert_eq!(see_all(&big)[1], "f1 text name \"Ada\"");
        let e = fail(&big, "set name Grace");
        assert!(e.contains("object numbers stay below 8388608"), "{e}");
    }
}

#[test]
fn an_indirect_opt_and_a_direct_one_at_the_same_number_do_not_share_options() {
    // Field f1 uses `/Opt N 0 R`; f2 has a direct /Opt array that starts at byte N.
    let f2 = "<</FT/Ch/Ff 131072/T(direct)/Opt[(A)(B)]/V(A)/Rect[0 0 100 20]/Subtype/Widget>>";
    let build = |n: u32| {
        let f1 = format!("<</FT/Ch/Ff 131072/T(indirect)/Opt {n} 0 R/V(X)/Rect[0 0 100 20]/Subtype/Widget>>");
        let list = "[(X)(Y)]";
        Doc { top: "10 0 R 11 0 R", objs: vec![(10, f2), (11, &f1), (n, list)], ..Default::default() }.build()
    };
    let probe = build(999);
    let at = probe.windows(8).position(|w| w == b"[(A)(B)]").unwrap() as u32;
    assert!((100..1000).contains(&at), "{at}");
    let b = build(at);
    assert!(find_bytes(&b, format!("/Opt {at} 0 R").as_bytes()) && find_bytes(&b, b"/Opt[(A)(B)]"));
    // f2 comes first in /Fields.
    assert_eq!(see_all(&b)[1..], ["f1 choice direct \"A\" [A|B]", "f2 choice indirect \"X\" [X|Y]"]);
    // Each field accepts its own options only.
    assert!(fail(&b, "set direct Y").contains("not one of the options [A|B]"));
    assert!(fail(&b, "set indirect B").contains("not one of the options [X|Y]"));
    let (_, out) = run(&b, "set direct B; set indirect Y").unwrap();
    assert_eq!(see_all(&out)[1..], ["f1 choice direct \"B\" [A|B]", "f2 choice indirect \"Y\" [X|Y]"]);
}

#[test]
fn a_long_list_of_fields_in_a_note_is_cut() {
    let names = |n: usize| (1..=n).map(|i| format!("f{i}")).collect::<Vec<_>>();
    assert_eq!(super::field_list(&names(3)), "f1, f2, f3");
    assert_eq!(super::field_list(&names(20)), names(20).join(", "));
    let long = super::field_list(&names(500));
    assert!(long.starts_with("f1, f2, ") && long.contains("f20 … (+480 more)"), "{long}");
    assert!(long.len() < 150, "{long}");
}

#[test]
fn a_choice_matches_ignoring_case_except_where_that_would_guess() {
    let combo = "<</Type/Annot/Subtype/Widget/FT/Ch/T(c)/Ff 131072/Rect[10 10 110 30]/Opt[(Norway)[(se)(Sweden)]]/V(Norway)/DA(/Helv 8 Tf 0 g)>>";
    let edit = "<</Type/Annot/Subtype/Widget/FT/Ch/T(e)/Ff 393216/Rect[10 40 110 60]/Opt[(Red)(Blue)]/V(Red)>>";
    let twins = "<</Type/Annot/Subtype/Widget/FT/Ch/T(t)/Ff 131072/Rect[10 70 110 90]/Opt[(Red)(RED)(Blue)]/V(Blue)/DA(/Helv 8 Tf 0 g)>>";
    let b = doc_of(&[(10, combo), (11, edit), (12, twins)]);
    // A drop-down takes the option's own spelling, by display text or export value.
    let (_, out) = run(&b, "set c ' sweden '").unwrap();
    assert!(appended(&b, &out).contains("/V(se)"));
    run(&b, "set c SE").unwrap();
    // An editable combo stores what was typed, even when it differs from an option only by case.
    let (_, out) = run(&b, "set e red").unwrap();
    assert_eq!(see_all(&out)[2], "f2 choice e \"red\" [Red|Blue] editable");
    // Options that differ only by case: an exact match wins, else it is refused.
    let (_, out) = run(&b, "set t RED").unwrap();
    assert_eq!(see_all(&out)[3], "f3 choice t \"RED\" [Red|RED|Blue]");
    let (_, out) = run(&b, "set t Red").unwrap();
    assert_eq!(see_all(&out)[3], "f3 choice t \"Red\" [Red|RED|Blue]");
    let e = fail(&b, "set t red");
    assert!(e.contains("fits more than one option [Red|RED]") && e.contains("exact spelling"), "{e}");
}

// ---- cross-reference streams, object streams and hybrid files ----
//
// No program on the machine that made the fixtures writes a PDF with both a
// cross-reference stream and form fields (LibreOffice writes classic tables;
// Word's export is a hybrid file without fields), so these files are built
// here: the same documents as `Doc::build`, with the non-stream objects
// packed into object streams and the table replaced by a cross-reference
// stream, or, for a hybrid file, a classic table that lists the packed
// objects as free plus a stream that says where they are.

use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::collections::BTreeMap;
use std::io::Write as _;

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// The PNG "Up" predictor over rows of `width` bytes.
fn predict_up(data: &[u8], width: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = vec![0u8; width];
    for row in data.chunks(width) {
        out.push(2);
        out.extend(row.iter().zip(&prev).map(|(c, p)| c.wrapping_sub(*p)));
        prev = row.to_vec();
    }
    out
}

/// One `/W [1 4 2]` row.
fn xrow(kind: u8, a: usize, b: usize) -> [u8; 7] {
    let (a, b) = ((a as u32).to_be_bytes(), (b as u16).to_be_bytes());
    [kind, a[0], a[1], a[2], a[3], b[0], b[1]]
}

type Slots = BTreeMap<u32, [u8; 7]>;

#[derive(Clone, Copy, Default)]
struct Pack {
    /// Deflate the object streams and the cross-reference stream.
    flate: bool,
    /// PNG "Up" predictor on the cross-reference stream (with `flate`).
    predictor: bool,
    /// A classic table plus `/XRefStm`, as Word writes.
    hybrid: bool,
    /// One object stream per object instead of one for all.
    per_object: bool,
    /// Spaces after the last object of each object stream: a bomb when deflated.
    pad: usize,
    /// Zero bytes after the cross-reference stream's rows (a multiple of 7 with a predictor).
    pad_xref: usize,
    /// First row's predictor tag replaced by a bad one.
    bad_tag: bool,
    /// Each object stream's `/Length` is an indirect object (numbered after the streams).
    indirect_len: bool,
    /// Rewrites the dictionary text of the cross-reference stream.
    mangle: Option<fn(&str) -> String>,
    /// Rewrites the dictionary text of every object stream.
    mangle_stm: Option<fn(&str) -> String>,
    /// Edits the entries before they are written; gets the number of the first object stream.
    slots: Option<fn(&mut Slots, u32)>,
    /// Encrypt every stream with 40-bit RC4 (no user password); see [`RC4_TRAILER`].
    rc4: bool,
}

/// The `/Encrypt` dictionary and `/ID` for [`Pack::rc4`]: the standard
/// handler, revision 2, with an empty user password.
fn rc4_trailer() -> String {
    let hex = |b: &[u8]| b.iter().map(|c| format!("{c:02X}")).collect::<String>();
    let mut u = crypt::PAD;
    crypt::rc4(&rc4_key(), &mut u);
    format!("/Encrypt<</Filter/Standard/V 1/R 2/O<{}>/U<{}>/P -4>>/ID[<0102><0102>]", hex(&[b'o'; 32]), hex(&u))
}

fn rc4_key() -> Vec<u8> {
    use md5::{Digest, Md5};
    let h = Md5::new().chain_update(crypt::PAD).chain_update([b'o'; 32]).chain_update((-4i32).to_le_bytes()).chain_update([1u8, 2]);
    h.finalize()[..5].to_vec()
}

fn rc4_object(num: u32, data: &mut [u8]) {
    use md5::{Digest, Md5};
    let k = Md5::new().chain_update(rc4_key()).chain_update(&num.to_le_bytes()[..3]).chain_update([0u8, 0]).finalize();
    crypt::rc4(&k[..10], data);
}

/// Runs of consecutive numbers, `[first, count]` each.
fn runs(nums: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &n in nums {
        match out.last_mut() {
            Some((f, c)) if *f + *c == n => *c += 1,
            _ => out.push((n, 1)),
        }
    }
    out
}

impl Doc<'_> {
    fn build_stream(&self, p: Pack) -> Vec<u8> {
        let objs = self.objects();
        let max = objs.iter().map(|o| o.0).max().unwrap_or(0);
        let mut b = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut slots = Slots::new();
        let mangle = |d: String| p.mangle.map_or(d.clone(), |f| f(&d));
        let mangle_stm = |d: String| p.mangle_stm.map_or(d.clone(), |f| f(&d));
        let (streams, packed): (Vec<_>, Vec<_>) = objs.iter().partition(|(_, body)| body.contains("\nstream\n"));
        for (n, body) in &streams {
            slots.insert(*n, xrow(1, b.len(), 0));
            let at = body.find("\nstream\n").unwrap() + 8;
            let end = body.rfind("\nendstream").unwrap();
            let mut data = body.as_bytes()[at..end].to_vec();
            if p.rc4 {
                rc4_object(*n, &mut data);
            }
            b.extend(format!("{n} 0 obj\n{}", &body[..at]).bytes());
            b.extend(&data);
            b.extend(format!("{}\nendobj\n", &body[end..]).bytes());
        }
        let groups: Vec<Vec<&(u32, String)>> =
            if p.per_object { packed.iter().map(|o| vec![*o]).collect() } else { vec![packed.clone()] };
        let first_stm = max + 1;
        let mut next = first_stm;
        for (gi, g) in groups.iter().enumerate() {
            let n = next;
            next += 1;
            let (mut head, mut body) = (String::new(), String::new());
            for (num, text) in g.iter().map(|o| (o.0, &o.1)) {
                head.push_str(&format!("{num} {} ", body.len()));
                body.push_str(text);
                body.push('\n');
            }
            let first = head.len() + 1;
            let mut data = format!("{head}\n{body}").into_bytes();
            data.extend(vec![b' '; p.pad]);
            let (filter, mut bytes) = if p.flate { ("/Filter/FlateDecode", zlib(&data)) } else { ("", data) };
            if p.rc4 {
                rc4_object(n, &mut bytes);
            }
            slots.insert(n, xrow(1, b.len(), 0));
            for (i, o) in g.iter().enumerate() {
                slots.insert(o.0, xrow(2, n as usize, i));
            }
            // Length objects are numbered after the object streams.
            let lnum = first_stm + groups.len() as u32 + gi as u32;
            let length = if p.indirect_len { format!("{lnum} 0 R") } else { bytes.len().to_string() };
            let dict = mangle_stm(format!("<</Type/ObjStm/N {}/First {first}{filter}/Length {length}>>", g.len()));
            b.extend(format!("{n} 0 obj\n{dict}\nstream\n").bytes());
            b.extend(&bytes);
            b.extend(b"\nendstream\nendobj\n");
            if p.indirect_len {
                slots.insert(lnum, xrow(1, b.len(), 0));
                b.extend(format!("{lnum} 0 obj\n{}\nendobj\n", bytes.len()).bytes());
            }
        }
        if p.indirect_len {
            next += groups.len() as u32;
        }
        let (xnum, packed_nums): (u32, Vec<u32>) = (next, packed.iter().map(|o| o.0).collect());
        let size = xnum + 1;
        if let Some(f) = p.slots {
            f(&mut slots, first_stm);
        }
        // The cross-reference stream object `xnum`, with `rows` as its data.
        let stream_obj = |b: &mut Vec<u8>, index: &str, rows: Vec<u8>, keys: &str| {
            let mut data = rows;
            let pad = if p.predictor { p.pad_xref.div_ceil(7) * 7 } else { p.pad_xref };
            data.extend(vec![0u8; pad]);
            let (filter, bytes) = if p.flate {
                let raw = if p.predictor { predict_up(&data, 7) } else { data };
                let mut raw = raw;
                if p.bad_tag {
                    raw[0] = 9;
                }
                let parms = if p.predictor { "/DecodeParms<</Predictor 12/Columns 7>>" } else { "" };
                (format!("/Filter/FlateDecode{parms}"), zlib(&raw))
            } else {
                (String::new(), data)
            };
            let dict = mangle(format!("<</Type/XRef/Size {size}/W[1 4 2]{index}{keys}{filter}/Length {}>>", bytes.len()));
            b.extend(format!("{xnum} 0 obj\n{dict}\nstream\n").bytes());
            b.extend(&bytes);
            b.extend(b"\nendstream\nendobj\n");
        };
        let at = b.len();
        if !p.hybrid {
            slots.insert(xnum, xrow(1, at, 0));
            let mut rows = Vec::new();
            for n in 0..size {
                rows.extend(slots.get(&n).copied().unwrap_or(if n == 0 { xrow(0, 0, 65535) } else { xrow(0, 0, 0) }));
            }
            stream_obj(&mut b, "", rows, &format!("/Root 1 0 R{}", self.trailer));
            b.extend(format!("startxref\n{at}\n%%EOF\n").bytes());
            return b;
        }
        // Hybrid: the stream lists the packed objects, the table everything else.
        let listed: Vec<u32> = packed_nums.iter().copied().filter(|n| slots.get(n).is_some_and(|s| s[0] == 2)).collect();
        let index: String = runs(&listed).iter().map(|(f, c)| format!("{f} {c} ")).collect();
        let rows: Vec<u8> = listed.iter().flat_map(|n| slots[n]).collect();
        stream_obj(&mut b, &format!("/Index[{}]", index.trim_end()), rows, "");
        let table = b.len();
        b.extend(format!("xref\n0 {size}\n").bytes());
        for n in 0..size {
            let s = if n == xnum { Some(xrow(1, at, 0)) } else { slots.get(&n).copied().filter(|s| s[0] == 1) };
            match s {
                Some(s) => {
                    let off = u32::from_be_bytes([s[1], s[2], s[3], s[4]]);
                    b.extend(format!("{off:010} 00000 n \n").bytes());
                }
                None if n == 0 => b.extend(b"0000000000 65535 f \n"),
                None => b.extend(b"0000000000 00000 f \n"),
            }
        }
        b.extend(format!("trailer\n<</Size {size}/Root 1 0 R{}/XRefStm {at}>>\nstartxref\n{table}\n%%EOF\n", self.trailer).bytes());
        b
    }
}

const CHECK: &str = "<</Type/Annot/Subtype/Widget/FT/Btn/T(agree)/Rect[0 0 10 10]/V/Off/AS/Off/AP<</N<</Yes 6 0 R/Off 7 0 R>>>>>>";
const COMBO: &str = "<</Type/Annot/Subtype/Widget/FT/Ch/T(country)/Ff 131072/Rect[10 10 110 30]/Opt[(Norway)(Sweden)]/V(Norway)/DA(/Helv 8 Tf 0 g)>>";
const RADIO: &str = "<</FT/Btn/Ff 49152/T(plan)/Kids[14 0 R 15 0 R]/V/basic>>";
const KID1: &str = "<</Parent 13 0 R/Subtype/Widget/Rect[0 20 10 30]/AS/basic/AP<</N<</basic 6 0 R/Off 7 0 R>>>>>>";
const KID2: &str = "<</Parent 13 0 R/Subtype/Widget/Rect[0 40 10 50]/AS/Off/AP<</N<</pro 6 0 R/Off 7 0 R>>>>>>";

/// A text field, a check box, a drop-down and a radio group.
fn form_doc() -> Doc<'static> {
    Doc {
        top: "10 0 R 11 0 R 12 0 R 13 0 R",
        objs: vec![T1, (11, CHECK), (12, COMBO), (13, RADIO), (14, KID1), (15, KID2)],
        trailer: "/ID[<AA><BB>]/Info 3 0 R",
        ..Default::default()
    }
}

const FORM_TREE: [&str; 5] = [
    "t.pdf pdf 1 page, 4 form fields",
    "f1 text name \"Ada\"",
    "f2 check agree off",
    "f3 choice country \"Norway\" [Norway|Sweden]",
    "f4 radio plan \"basic\" [basic|pro]",
];

const EDITS: &str = "set name Grace; set agree on; set country Sweden; set plan pro";

fn layouts() -> Vec<(&'static str, Pack)> {
    vec![
        ("stream", Pack::default()),
        ("stream, deflated", Pack { flate: true, ..Default::default() }),
        ("stream, deflated + predictor", Pack { flate: true, predictor: true, ..Default::default() }),
        ("one object stream each", Pack { flate: true, per_object: true, ..Default::default() }),
        ("hybrid", Pack { hybrid: true, ..Default::default() }),
        ("hybrid, deflated", Pack { hybrid: true, flate: true, ..Default::default() }),
    ]
}

fn startxref(b: &[u8]) -> usize {
    let s = String::from_utf8_lossy(&b[b.len().saturating_sub(64)..]).into_owned();
    s[s.rfind("startxref\n").unwrap() + 10..].lines().next().unwrap().parse().unwrap()
}

#[test]
fn every_layout_reads_like_the_classic_file() {
    assert_eq!(see_all(&form_doc().build()), FORM_TREE);
    for (name, p) in layouts() {
        let b = form_doc().build_stream(p);
        assert_eq!(see_all(&b), FORM_TREE, "{name}");
        let f = File::open(&b).unwrap();
        assert_eq!(f.last_stream, !p.hybrid, "{name}");
        // The catalog is in an object stream: it still reads.
        assert!(f.get(1).unwrap().dict().unwrap().get("AcroForm").is_some(), "{name}");
        assert!(f.get(1).unwrap().src.is_some(), "{name}");
        assert!(f.get(6).unwrap().src.is_none(), "{name}: streams stay where they were");
        assert!(f.get(9).is_err() && f.get(0).is_err(), "{name}");
    }
}

#[test]
fn a_stream_file_is_edited_with_a_stream_update() {
    for (name, p) in layouts().into_iter().filter(|(_, p)| !p.hybrid) {
        let b = form_doc().build_stream(p);
        let old_size = File::open(&b).unwrap().next_num;
        let (lines, out) = run(&b, EDITS).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(lines, ["~ f1 \"Grace\"", "~ f2 on", "~ f3 \"Sweden\"", "~ f4 \"pro\""], "{name}");
        assert!(out.starts_with(&b), "{name}: the original is not a prefix");
        let new = appended(&b, &out);
        // A cross-reference stream, never a classic table or trailer.
        assert!(new.contains("/Type/XRef") && new.contains(&format!("/Prev {}", startxref(&b))), "{name}: {new}");
        assert!(!new.contains("\nxref\n") && !new.contains("trailer"), "{name}: {new}");
        assert!(new.contains("/Root 1 0 R/Info 3 0 R/ID [<AA><BB>]"), "{name}: {new}");
        assert!(new.contains("/W[1 2 2]"), "{name}: small offsets use narrow fields: {new}");
        assert!(new.ends_with("%%EOF\n"), "{name}");
        // startxref names the new stream object, which takes the number after the new appearances.
        let x = startxref(&out);
        let f = File::open(&out).unwrap();
        let xnum = f.next_num - 1;
        assert!(x >= b.len() && out[x..].starts_with(format!("{xnum} 0 obj\n<</Type/XRef/Size {}/", xnum + 1).as_bytes()), "{name}");
        assert!(f.last_stream && f.startxref == x, "{name}");
        assert!(xnum > old_size, "{name}: the new appearances come first");
        // Edited objects that were packed are plain now; the others still are packed.
        for n in [10, 11, 12, 13, 14, 15] {
            assert!(f.get(n).unwrap().src.is_none(), "{name}: object {n} was edited and is re-emitted plain");
        }
        assert!(f.get(1).unwrap().src.is_some() && f.get(2).unwrap().src.is_some(), "{name}: untouched objects stay packed");
        assert_eq!(see_all(&out), ["t.pdf pdf 1 page, 4 form fields", "f1 text name \"Grace\"", "f2 check agree on", "f3 choice country \"Sweden\" [Norway|Sweden]", "f4 radio plan \"pro\" [basic|pro]"], "{name}");
        // The new appearance objects number from the old /Size.
        assert!(f.next_num > old_size, "{name}");
    }
}

#[test]
fn the_xref_stream_field_widths_follow_the_offsets() {
    // Offsets over 65,535 need 3 bytes.
    let big = format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(big)/Rect[0 0 10 10]/V({})>>", "x".repeat(70_000));
    let b = Doc { top: "10 0 R", objs: vec![(10, &big)], ..Default::default() }.build_stream(Pack::default());
    let (_, out) = run(&b, "set big y").unwrap();
    let new = appended(&b, &out);
    assert!(new.contains("/W[1 3 2]"), "{}", &new[..200.min(new.len())]);
    assert_eq!(see_all(&out)[1], "f1 text big \"y\"");
}

#[test]
fn two_saves_chain_through_cross_reference_streams() {
    let b = form_doc().build_stream(Pack { flate: true, predictor: true, ..Default::default() });
    let (_, one) = run(&b, "set name Grace; set agree on").unwrap();
    let (_, two) = run(&one, "set name Alan; set plan pro").unwrap();
    let (_, three) = run(&two, "clear name; set country Sweden").unwrap();
    assert!(three.starts_with(&two) && two.starts_with(&one) && one.starts_with(&b));
    // Each section chains to the one the file named before.
    assert!(appended(&b, &one).contains(&format!("/Prev {}", startxref(&b))));
    assert!(appended(&one, &two).contains(&format!("/Prev {}", startxref(&one))));
    assert!(appended(&two, &three).contains(&format!("/Prev {}", startxref(&two))));
    assert!(!appended(&one, &three).contains("trailer"));
    assert_eq!(
        see_all(&three),
        [
            "t.pdf pdf 1 page, 4 form fields",
            "f1 text name \"\"",
            "f2 check agree on",
            "f3 choice country \"Sweden\" [Norway|Sweden]",
            "f4 radio plan \"pro\" [basic|pro]"
        ]
    );
    // Object numbers don't collide: each save's new objects and stream come after the last /Size.
    assert!(File::open(&three).unwrap().next_num > File::open(&two).unwrap().next_num);
}

#[test]
fn a_hybrid_file_is_edited_with_a_classic_update() {
    for p in [Pack { hybrid: true, ..Default::default() }, Pack { hybrid: true, flate: true, ..Default::default() }] {
        let b = form_doc().build_stream(p);
        let (_, out) = run(&b, EDITS).unwrap();
        assert!(out.starts_with(&b));
        let new = appended(&b, &out);
        // The newest section of the file is a classic table, so the update is one too.
        assert!(new.contains("\nxref\n") && new.contains("trailer") && !new.contains("/Type/XRef"), "{new}");
        assert!(new.contains(&format!("/Prev {}", startxref(&b))), "{new}");
        assert_eq!(see_all(&out)[1..], ["f1 text name \"Grace\"", "f2 check agree on", "f3 choice country \"Sweden\" [Norway|Sweden]", "f4 radio plan \"pro\" [basic|pro]"]);
        // The classic update lists edited objects that were hidden in object streams as plain ones.
        let f = File::open(&out).unwrap();
        assert!(!f.last_stream && f.get(10).unwrap().src.is_none() && f.get(1).unwrap().src.is_some());
        let (_, again) = run(&out, "set name Alan").unwrap();
        assert_eq!(see_all(&again)[1], "f1 text name \"Alan\"");
    }
}

#[test]
fn a_classic_update_over_a_stream_file_is_read_and_stays_classic() {
    let b = form_doc().build_stream(Pack { flate: true, ..Default::default() });
    // Another tool appends a classic section that rewrites the field.
    let mut x = b.clone();
    let at = x.len();
    x.extend(b"10 0 obj\n<</Type/Annot/Subtype/Widget/FT/Tx/T(name)/Rect[10 10 110 30]/V(Zed)>>\nendobj\n");
    let table = x.len();
    let size = File::open(&b).unwrap().next_num;
    x.extend(format!("xref\n10 1\n{at:010} 00000 n \ntrailer\n<</Size {size}/Root 1 0 R/Prev {}>>\nstartxref\n{table}\n%%EOF\n", startxref(&b)).bytes());
    assert_eq!(see_all(&x)[1], "f1 text name \"Zed\"");
    assert_eq!(see_all(&x)[2], "f2 check agree off");
    let (_, out) = run(&x, "set name Grace").unwrap();
    let new = appended(&x, &out);
    assert!(new.contains("\nxref\n") && !new.contains("/Type/XRef"), "{new}");
    assert_eq!(see_all(&out)[1], "f1 text name \"Grace\"");
}

#[test]
fn a_catalog_in_an_object_stream_takes_need_appearances_as_a_plain_object() {
    let t = "<</Type/Annot/Subtype/Widget/FT/Tx/T(l)/Rect[10 70 110 120]/V(A)>>";
    let b = Doc { top: "10 0 R", objs: vec![(10, t)], ..Default::default() }.build_stream(Pack { flate: true, ..Default::default() });
    let (lines, out) = run(&b, "set l 'Ада'").unwrap();
    assert!(lines.iter().any(|l| l.starts_with("· f1:")), "{lines:?}");
    let new = appended(&b, &out);
    assert!(new.starts_with("1 0 obj\n<</Type/Catalog") && new.contains("/NeedAppearances true"), "{new}");
    let f = File::open(&out).unwrap();
    assert!(f.get(1).unwrap().src.is_none(), "the catalog is a plain object now");
    assert_eq!(see_all(&out)[1], "f1 text l \"Ада\"");
}

#[test]
fn a_direct_font_in_an_object_stream_is_copied_into_the_appearance() {
    let font = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>";
    let t = format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(n)/Rect[10 10 110 30]/DR<</Font<</Helv{font}>>>>>>");
    let b = Doc { top: "10 0 R", objs: vec![(10, &t)], ..Default::default() }.build_stream(Pack::default());
    let (lines, out) = run(&b, "set n Grace").unwrap();
    assert_eq!(lines, ["~ f1 \"Grace\""]);
    let new = appended(&b, &out);
    assert!(new.contains("/BaseFont /Helvetica") && new.contains("(Grace) Tj"), "{new}");
    assert_eq!(see_all(&out)[1], "f1 text n \"Grace\"");
}

#[test]
fn direct_option_lists_in_different_object_streams_are_not_mixed_up() {
    // Both dictionaries are the first object of their own stream, so /Opt sits
    // at the same offset in each; the cache must still tell them apart.
    let a = "<</Type/Annot/Subtype/Widget/FT/Ch/T(aa)/Ff 131072/Rect[10 10 110 30]/Opt[(Red)(Green)]/V(Red)>>";
    let c = "<</Type/Annot/Subtype/Widget/FT/Ch/T(bb)/Ff 131072/Rect[10 10 110 30]/Opt[(One)(Two!)]/V(One)>>";
    let b = Doc { top: "10 0 R 11 0 R", objs: vec![(10, a), (11, c)], ..Default::default() }
        .build_stream(Pack { per_object: true, ..Default::default() });
    let f = File::open(&b).unwrap();
    assert_eq!(f.get(10).unwrap().body.dict().unwrap().get("Opt").unwrap().start, f.get(11).unwrap().body.dict().unwrap().get("Opt").unwrap().start);
    assert_eq!(see_all(&b)[1..], ["f1 choice aa \"Red\" [Red|Green]", "f2 choice bb \"One\" [One|Two!]"]);
    let (_, out) = run(&b, "set bb 'Two!'").unwrap();
    assert_eq!(see_all(&out)[2], "f2 choice bb \"Two!\" [One|Two!]");
}


#[test]
fn the_length_of_an_object_stream_may_be_an_object() {
    for p in [Pack { indirect_len: true, ..Default::default() }, Pack { indirect_len: true, flate: true, hybrid: true, ..Default::default() }] {
        let b = form_doc().build_stream(p);
        assert_eq!(see_all(&b), FORM_TREE);
        let (_, out) = run(&b, "set name Grace").unwrap();
        assert_eq!(see_all(&out)[1], "f1 text name \"Grace\"");
    }
}

/// `see` and an edit both refuse `b` with an error that mentions `want`.
fn refused(what: &str, b: &[u8], want: &str) {
    let e = see(b, "h.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains(want), "{what}: see said {e}");
    let e = fail(b, "set name Grace");
    assert!(e.contains(want), "{what}: set said {e}");
}

#[test]
fn bad_cross_reference_streams_are_refused() {
    let doc = form_doc();
    let cases: Vec<(&str, Pack, &str)> = vec![
        ("/W with a field wider than 8", Pack { mangle: Some(|d| d.replace("/W[1 4 2]", "/W[1 4 9]")), ..Default::default() }, "/W"),
        ("/W with no width", Pack { mangle: Some(|d| d.replace("/W[1 4 2]", "/W[0 0 0]")), ..Default::default() }, "/W"),
        ("/W with two fields", Pack { mangle: Some(|d| d.replace("/W[1 4 2]", "/W[1 4]")), ..Default::default() }, "/W"),
        ("/W that is not numbers", Pack { mangle: Some(|d| d.replace("/W[1 4 2]", "/W[1 4 x]")), ..Default::default() }, "unexpected token"),
        ("/W with a negative width", Pack { mangle: Some(|d| d.replace("/W[1 4 2]", "/W[1 4 -2]")), ..Default::default() }, "/W"),
        ("no /Size", Pack { mangle: Some(|d| d.replace("/Size", "/Sizz")), ..Default::default() }, "/Size"),
        ("negative /Size", Pack { mangle: Some(|d| d.replace("/Size ", "/Size -")), ..Default::default() }, "/Size"),
        ("a huge /Index", Pack { mangle: Some(|d| d.replace("/Root", "/Index[0 99999999999]/Root")), ..Default::default() }, "Index"),
        ("an /Index of 20 million", Pack { mangle: Some(|d| d.replace("/Root", "/Index[0 20000000]/Root")), ..Default::default() }, "at most"),
        ("an /Index longer than the data", Pack { mangle: Some(|d| d.replace("/Root", "/Index[0 5000]/Root")), ..Default::default() }, "shorter"),
        ("an /Index past the last number", Pack { mangle: Some(|d| d.replace("/Root", "/Index[4294967295 2]/Root")), ..Default::default() }, "4294967295"),
        ("an /Index of odd length", Pack { mangle: Some(|d| d.replace("/Root", "/Index[0 1 2]/Root")), ..Default::default() }, "/Index"),
        ("a negative /Index", Pack { mangle: Some(|d| d.replace("/Root", "/Index[0 -1]/Root")), ..Default::default() }, "/Index"),
        ("not /Type /XRef", Pack { mangle: Some(|d| d.replace("/Type/XRef", "/Type/Foo")), ..Default::default() }, "not a cross-reference stream"),
        ("a /Length past the file", Pack { mangle: Some(|d| d.replace("/Length ", "/Length 9")), ..Default::default() }, "longer than the file"),
        ("a /Length that is short", Pack { mangle: Some(|d| d.replace("/Length ", "/Length 1/Old ")), ..Default::default() }, "/Length"),
        ("an indirect /Length", Pack { mangle: Some(|d| d.replace("/Length ", "/Length 2 0 R/Old ")), ..Default::default() }, "direct /Length"),
        ("the LZW filter", Pack { mangle: Some(|d| d.replace("/W[", "/Filter/LZWDecode/W[")), ..Default::default() }, "LZWDecode"),
        ("a filter chain", Pack { flate: true, mangle: Some(|d| d.replace("/Filter/FlateDecode", "/Filter[/ASCIIHexDecode/FlateDecode]")), ..Default::default() }, "several filters"),
        ("deflate over plain data", Pack { mangle: Some(|d| d.replace("/W[", "/Filter/FlateDecode/W[")), ..Default::default() }, "inflate"),
        ("the TIFF predictor", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Predictor 12", "/Predictor 2")), ..Default::default() }, "TIFF"),
        ("an unknown predictor", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Predictor 12", "/Predictor 99")), ..Default::default() }, "/Predictor 99"),
        ("zero predictor columns", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Columns 7", "/Columns 0")), ..Default::default() }, "Columns"),
        ("huge predictor columns", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Columns 7", "/Columns 9223372036854775807")), ..Default::default() }, "too wide"),
        ("predictor columns that don't fit the data", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Columns 7", "/Columns 6")), ..Default::default() }, "whole number of rows"),
        ("a bad predictor tag", Pack { flate: true, predictor: true, bad_tag: true, ..Default::default() }, "unknown tag"),
        ("16-bit predictor components", Pack { flate: true, predictor: true, mangle: Some(|d| d.replace("/Columns 7", "/Columns 7/BitsPerComponent 16")), ..Default::default() }, "8 bits"),
    ];
    for (what, p, want) in cases {
        refused(what, &doc.build_stream(p), want);
    }
    // The same damage in a hybrid file's stream.
    let b = doc.build_stream(Pack { hybrid: true, mangle: Some(|d| d.replace("/W[1 4 2]", "/W[1 4 9]")), ..Default::default() });
    refused("a hybrid's /W", &b, "/W");
}

#[test]
fn bad_object_streams_are_refused() {
    let doc = form_doc();
    let cases: Vec<(&str, Pack, &str)> = vec![
        ("not /Type /ObjStm", Pack { mangle_stm: Some(|d| d.replace("/Type/ObjStm", "/Type/Foo")), ..Default::default() }, "not an object stream"),
        ("a huge /N", Pack { mangle_stm: Some(|d| d.replace("/N ", "/N 99999999999/Old ")), ..Default::default() }, "at most"),
        ("an /N of 5 million", Pack { mangle_stm: Some(|d| d.replace("/N ", "/N 5000000/Old ")), ..Default::default() }, "at most"),
        ("an /N past the header", Pack { mangle_stm: Some(|d| d.replace("/N ", "/N 20/Old ")), ..Default::default() }, "expected a number"),
        ("no /N", Pack { mangle_stm: Some(|d| d.replace("/N ", "/Z ")), ..Default::default() }, "/N"),
        ("a negative /N", Pack { mangle_stm: Some(|d| d.replace("/N ", "/N -")), ..Default::default() }, "/N"),
        ("a /First past the data", Pack { mangle_stm: Some(|d| d.replace("/First ", "/First 9")), ..Default::default() }, "/First"),
        ("a negative /First", Pack { mangle_stm: Some(|d| d.replace("/First ", "/First -")), ..Default::default() }, "/First"),
        ("a short /Length", Pack { mangle_stm: Some(|d| d.replace("/Length ", "/Length 1/Old ")), ..Default::default() }, "/Length"),
        ("a /Length past the file", Pack { mangle_stm: Some(|d| d.replace("/Length ", "/Length 9")), ..Default::default() }, "longer than the file"),
        ("an unsupported filter", Pack { mangle_stm: Some(|d| d.replace("/First", "/Filter/RunLengthDecode/First")), ..Default::default() }, "RunLengthDecode"),
        ("a /Length that names an object in the same stream", Pack { mangle_stm: Some(|d| d.replace("/Length ", "/Length 5 0 R/Old ")), ..Default::default() }, "depend on each other"),
        (
            "an entry that names a stream that is no object stream",
            Pack { slots: Some(|s, _| { s.insert(10, xrow(2, 6, 0)); }), ..Default::default() },
            "not an object stream",
        ),
        (
            "an entry that names an object stream that is not there",
            Pack { slots: Some(|s, _| { s.insert(10, xrow(2, 77, 0)); }), ..Default::default() },
            "not an object written out",
        ),
        (
            "an object stream that is itself inside one",
            Pack { slots: Some(|s, first| { s.insert(first, xrow(2, first as usize, 0)); }), ..Default::default() },
            "not an object written out",
        ),
        (
            "an entry whose object is not in the stream it names",
            Pack { per_object: true, slots: Some(|s, first| { s.insert(10, xrow(2, first as usize, 0)); }), ..Default::default() },
            "is not in object stream",
        ),
        (
            "an offset past the file",
            Pack { slots: Some(|s, first| { s.insert(first, xrow(1, 99_999_999, 0)); }), ..Default::default() },
            "outside the file",
        ),
    ];
    for (what, p, want) in cases {
        let b = doc.build_stream(p);
        let e = see(&b, "h.pdf", &SeeOpts::default());
        let e = e.err().unwrap_or_else(|| panic!("{what}: see accepted it")).to_string();
        assert!(e.contains(want), "{what}: {e}");
    }
}

#[test]
fn an_object_index_that_is_only_a_hint_is_looked_up_by_number() {
    // The entry's index is wrong but the stream does hold the object.
    let p = Pack { slots: Some(|s, first| { s.insert(10, xrow(2, first as usize, 999)); }), ..Default::default() };
    assert_eq!(see_all(&form_doc().build_stream(p)), FORM_TREE);
}

#[test]
fn an_inflate_bomb_is_refused() {
    // 33 MiB of spaces after the last object: a few dozen KB deflated.
    let bomb = Pack { flate: true, pad: 33 << 20, ..Default::default() };
    let b = form_doc().build_stream(bomb);
    assert!(b.len() < 200_000, "{}", b.len());
    let t = std::time::Instant::now();
    refused("an object stream bomb", &b, "expands to more than");
    // The cross-reference stream too, and its predictor.
    let bomb = Pack { flate: true, predictor: true, pad_xref: 7 * 5_000_000, ..Default::default() };
    let b = form_doc().build_stream(bomb);
    assert!(b.len() < 400_000, "{}", b.len());
    refused("a cross-reference stream bomb", &b, "expands to more than");
    // Stopping at the limit takes seconds at most, not the time to inflate gigabytes.
    assert!(t.elapsed().as_secs() < 60, "{:?}", t.elapsed());
    // A big but legitimate stream still works.
    let ok = Pack { flate: true, pad: 8 << 20, ..Default::default() };
    assert_eq!(see_all(&form_doc().build_stream(ok)), FORM_TREE);
}

#[test]
fn damaged_stream_files_never_panic() {
    let ops = script::parse(EDITS).unwrap();
    let poke = |bytes: &[u8]| {
        let _ = see(bytes, "h.pdf", &SeeOpts { full: true, ..Default::default() });
        let _ = see(bytes, "h.pdf", &SeeOpts { focus: Some("f1".into()), ..Default::default() });
        let _ = plan(bytes, &ops);
    };
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let marks = b"<>[]()/ \n0123456789%#\\RobjendstreamxrefVWFirstN";
    for p in [
        Pack::default(),
        Pack { flate: true, predictor: true, ..Default::default() },
        Pack { hybrid: true, flate: true, ..Default::default() },
        Pack { per_object: true, indirect_len: true, ..Default::default() },
    ] {
        let b = form_doc().build_stream(p);
        for n in (0..b.len()).step_by(3) {
            poke(&b[..n]);
        }
        for _ in 0..1500 {
            let mut x = b.clone();
            for _ in 0..1 + rng.next() % 4 {
                let at = (rng.next() % x.len() as u64) as usize;
                x[at] = if rng.next().is_multiple_of(2) { marks[(rng.next() % marks.len() as u64) as usize] } else { rng.next() as u8 };
            }
            poke(&x);
        }
    }
}

// ---- review fixes: memory and time bounds in the stream readers ----

/// A file made of `sections` cross-reference streams chained with /Prev, each
/// listing `count` objects with 1-byte rows (a thousandfold deflate) in
/// numbers no other section lists. It has no objects: `File::open` is the test.
fn xref_chain(sections: u32, count: u32) -> Vec<u8> {
    let mut b = b"%PDF-1.7\n".to_vec();
    let mut prev: Option<usize> = None;
    for k in 0..sections {
        let at = b.len();
        let data = zlib(&vec![0u8; count as usize]);
        let p = prev.map_or(String::new(), |p| format!("/Prev {p}"));
        b.extend(
            format!(
                "{} 0 obj\n<</Type/XRef/Size {}/W[0 0 1]/Index[{} {count}]/Root 1 0 R{p}/Filter/FlateDecode/Length {}>>\nstream\n",
                k + 1,
                (k + 1) * count + 10,
                k * count + 10,
                data.len()
            )
            .bytes(),
        );
        b.extend(&data);
        b.extend(b"\nendstream\nendobj\n");
        prev = Some(at);
    }
    let last = prev.unwrap();
    b.extend(format!("startxref\n{last}\n%%EOF\n").bytes());
    b
}

#[test]
fn chained_compressible_xref_streams_are_refused_not_expanded_in_memory() {
    // One section claiming 2 million objects in a ~3 KB file.
    let b = xref_chain(1, 2_000_000);
    assert!(b.len() < 10_000, "{}", b.len());
    let e = File::open(&b).err().unwrap().to_string();
    assert!(e.contains("reads at most"), "{e}");
    // Many sections that each pass the per-file bound but together list far too many.
    let b = xref_chain(40, 60_000);
    assert!(b.len() < 20_000, "{}", b.len());
    let t = std::time::Instant::now();
    let e = File::open(&b).err().unwrap().to_string();
    assert!(e.contains("in all"), "{e}");
    assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
    // A few of them are fine.
    let ok = xref_chain(3, 60_000);
    assert_eq!(File::open(&ok).unwrap().next_num, 3 * 60_000 + 10);
    // And the same through `see`, with a message and no panic.
    assert!(see(&b, "x.pdf", &SeeOpts::default()).is_err());
}

/// An object stream of `n` objects (`null`, numbered 10..) and a
/// cross-reference stream that names each one with the wrong index.
fn many_packed(n: usize) -> Vec<u8> {
    let (mut head, mut body) = (String::new(), String::new());
    for i in 0..n {
        head.push_str(&format!("{} {} ", 10 + i, body.len()));
        body.push_str("null\n");
    }
    let first = head.len();
    let mut b = b"%PDF-1.7\n".to_vec();
    let stm = b.len();
    b.extend(format!("2 0 obj\n<</Type/ObjStm/N {n}/First {first}/Length {}>>\nstream\n{head}{body}\nendstream\nendobj\n", head.len() + body.len()).bytes());
    let at = b.len();
    let size = 10 + n;
    let mut rows = Vec::new();
    for num in 0..size {
        rows.extend(match num {
            2 => xrow(1, stm, 0),
            1 => xrow(1, 0, 0),
            // Every object claims to be first in its stream.
            n if n >= 10 => xrow(2, 2, 0),
            _ => xrow(0, 0, 0),
        });
    }
    b.extend(format!("{size} 0 obj\n<</Type/XRef/Size {}/W[1 4 2]/Root 1 0 R/Length {}>>\nstream\n", size, rows.len()).bytes());
    b.extend(&rows);
    b.extend(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n").bytes());
    b
}

#[test]
fn a_wrong_index_hint_on_every_object_is_not_quadratic() {
    let n = 100_000;
    let b = many_packed(n);
    let f = File::open(&b).unwrap();
    let t = std::time::Instant::now();
    for i in 0..n {
        let o = f.get(10 + i as u32).unwrap_or_else(|e| panic!("object {}: {e:#}", 10 + i));
        assert!(matches!(o.body.val, crate::pdf::lex::Val::Null));
    }
    assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
    assert!(f.get(10 + n as u32).is_err());
}

#[test]
fn a_failed_object_stream_is_not_inflated_again() {
    let b = form_doc().build_stream(Pack { flate: true, pad: 33 << 20, ..Default::default() });
    let f = File::open(&b).unwrap();
    let t = std::time::Instant::now();
    let first = f.get(10).err().unwrap().to_string();
    assert!(first.contains("expands to more than"), "{first}");
    let once = t.elapsed();
    let t = std::time::Instant::now();
    for n in [1, 2, 10, 11, 12, 13, 14, 15, 1, 2, 10, 11, 12, 13, 14, 15] {
        let e = f.get(n).err().unwrap().to_string();
        assert_eq!(e, first);
    }
    // Sixteen more reads cost a lookup each, not sixteen inflates.
    assert!(t.elapsed() < once, "first {once:?}, then {:?}", t.elapsed());
}

// ---- page text ----

/// A stream object with `dict` keys and `data`.
fn stream(dict: &str, data: &str) -> String {
    format!("<<{dict}/Length {}>>\nstream\n{data}\nendstream", data.len())
}

const TOUNICODE: &str = "1 begincodespacerange <0000> <FFFF> endcodespacerange 2 beginbfchar <0001> <0048> <0002> <0069> endbfchar 1 beginbfrange <0010> <0012> <4E2D> endbfrange";

/// One page drawing text in a WinAnsi Helvetica (F1), a composite font with
/// a ToUnicode map (F2), a Type 1 font with /Differences (F3), and through a
/// form XObject; plus a second page with nothing on it.
fn text_doc() -> Vec<u8> {
    let content = "BT /F1 12 Tf 20 180 Td (Caf\\351 au lait) Tj 0 -14 Td [(Hel) 10 (lo) -400 (there)] TJ ET \
                   BI /W 1 /H 1 /BPC 8 /CS /G ID \x01 EI \
                   BT /F2 10 Tf 1 0 0 1 20 140 Tm <00010002> Tj <001000110012> Tj <0099> Tj ET \
                   q 1 0 0 1 0 -40 cm /X1 Do Q /X1 Do /Loop Do \
                   BT /F3 10 Tf 20 60 Td <0102> Tj T* ET";
    let x1 = stream("/Type/XObject/Subtype/Form/BBox[0 0 200 200]/Resources<</Font<</F1 5 0 R>>>>", "BT /F1 9 Tf 20 120 Td (In a form) Tj ET");
    let lp = stream("/Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources<</XObject<</Loop 24 0 R>>>>", "/Loop Do");
    let page = "/Contents 20 0 R/Resources<</Font<</F1 5 0 R/F2 21 0 R/F3 26 0 R>>/XObject<</X1 23 0 R/Loop 24 0 R>>>>";
    let doc = Doc {
        page,
        kids: "30 0 R",
        objs: vec![
            (20, Box::leak(stream("", content).into_boxed_str())),
            (21, "<</Type/Font/Subtype/Type0/BaseFont/X/Encoding/Identity-H/DescendantFonts[<</Type/Font/Subtype/CIDFontType2/DW 500/W[1 [600 300]]>>]/ToUnicode 22 0 R>>"),
            (22, Box::leak(stream("", TOUNICODE).into_boxed_str())),
            (23, Box::leak(x1.into_boxed_str())),
            (24, Box::leak(lp.into_boxed_str())),
            (26, "<</Type/Font/Subtype/Type1/BaseFont/Y/Encoding<</Differences[1/f_i/uni00E9]>>>>"),
            (30, "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>"),
        ],
        ..Default::default()
    };
    doc.build()
}

#[test]
fn page_text_reads_fonts_layout_and_xobjects() {
    let b = text_doc();
    let got = see(&b, "t.pdf", &SeeOpts::default()).unwrap();
    assert_eq!(
        got,
        "t.pdf pdf 2 pages, 0 form fields\n\
         pg1 (1 character without a Unicode map left out)\n\
         \x20 Café au lait\n\
         \x20 Hello there\n\
         \x20 Hi中丮丯\n\
         \x20 In a form\n\
         \x20 In a form\n\
         \x20 fié\n\
         pg2 no text"
            .replace("\\x20", " ")
    );
}

#[test]
fn page_refs_zoom_and_continue() {
    let b = text_doc();
    let zoom = |r: &str, budget: usize| see(&b, "t.pdf", &SeeOpts { focus: Some(r.into()), budget, ..Default::default() });
    assert_eq!(zoom("pg2", 4000).unwrap(), "pg2 no text");
    assert_eq!(zoom("PG1.l3:pg2", 4000).unwrap(), "pg1 from line 3\n  Hi中丮丯\n  In a form\n  In a form\n  fié\npg2 no text");
    // A small budget points at the next line to read, through the last page.
    let cut = zoom("pg1:pg2", 79).unwrap();
    assert!(cut.ends_with("… +5 more; see t.pdf pg1.l3:pg2 or --full"), "{cut}");
    let tree = see(&b, "t.pdf", &SeeOpts { budget: 100, ..Default::default() }).unwrap();
    assert!(tree.ends_with("; see t.pdf pg1.l2:pg2 or --full"), "{tree}");
    for bad in ["pg3", "pg0", "pg2:pg1", "pg1:pg9"] {
        let e = zoom(bad, 4000).unwrap_err().to_string();
        assert!(e.contains("this PDF has 2 pages"), "{bad}: {e}");
    }
    assert!(zoom("pg1.l0", 4000).is_err());
    // Text one operator draws can be changed; text is not added or removed.
    let (lines, out) = run(&b, "sub pg1 'Hello' 'Bye'").unwrap();
    assert_eq!(lines, ["~ pg1.l2 \"Hello\" -> \"Bye\" (6.7 pt narrower)"]);
    assert!(see(&out, "t.pdf", &SeeOpts::default()).unwrap().contains("\n  Bye there\n"));
    assert!(fail(&b, "insert pg1 'x'").contains("page text changes only with sub"));
}

#[test]
fn page_text_survives_hostile_content() {
    let b = text_doc();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let marks = b"<>[]()/ \n0123456789%#\\RTjTJTfDocmBTETqQ";
    let start = b.windows(8).position(|w| w == b"20 0 obj").unwrap();
    let t0 = std::time::Instant::now();
    for _ in 0..3000 {
        let mut x = b.clone();
        for _ in 0..1 + rng.next() % 6 {
            let at = start + (rng.next() % (x.len() - start) as u64) as usize;
            x[at] = if rng.next().is_multiple_of(2) { marks[(rng.next() % marks.len() as u64) as usize] } else { rng.next() as u8 };
        }
        let _ = see(&x, "h.pdf", &SeeOpts { full: true, ..Default::default() });
    }
    assert!(t0.elapsed().as_secs() < 60, "fuzzing took {:?}", t0.elapsed());
    // A form XObject that draws itself many times over is bounded.
    let fan = stream("/Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources<</XObject<</A 40 0 R/B 41 0 R>>/Font<</F1 5 0 R>>>>", &"/B Do (x) Tj ".repeat(50));
    let fan2 = stream("/Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources<</XObject<</A 40 0 R>>/Font<</F1 5 0 R>>>>", &"/A Do ".repeat(50));
    let doc = Doc {
        page: "/Contents 20 0 R/Resources<</XObject<</A 40 0 R>>>>",
        objs: vec![
            (20, Box::leak(stream("", "/A Do /A Do").into_boxed_str())),
            (40, Box::leak(fan.into_boxed_str())),
            (41, Box::leak(fan2.into_boxed_str())),
        ],
        ..Default::default()
    }
    .build();
    let t0 = std::time::Instant::now();
    let _ = see(&doc, "f.pdf", &SeeOpts { full: true, ..Default::default() }).unwrap();
    assert!(t0.elapsed().as_secs() < 30, "{:?}", t0.elapsed());
}

#[test]
fn a_key_repeated_with_the_same_value_is_read_and_cleaned_up_on_edit() {
    // A radio parent and a text field that repeat keys the way Edge does,
    // and a widget whose /AP repeats too.
    let radio = "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/a/FT/Btn/V/a>>";
    let k1 = "<</Parent 11 0 R/Subtype/Widget/Rect[0 20 10 30]/AS/a/AP<</N<</a 6 0 R/Off 7 0 R>>>>/AS/a>>";
    let text = "<</Type/Annot/Subtype/Widget/FT/Tx/T(t)/Rect[10 10 110 30]/V(old)/AP<</N 6 0 R>>/AP<</N 6 0 R>>/V (old)>>";
    let b = Doc { top: "11 0 R 13 0 R", objs: vec![(11, radio), (12, k1), (13, text)], ..Default::default() }.build();
    assert_eq!(see_all(&b)[1..], ["f1 radio r \"a\" [a]", "f2 text t \"old\""]);
    let (_, out) = run(&b, "set r off; set t new").unwrap();
    let tail = appended(&b, &out);
    // Every copy of an edited key is gone but the new one; untouched repeats stay.
    assert!(tail.contains("/V/Off/FT/Btn>>") || tail.contains("/V/Off /FT/Btn>>"), "{tail}");
    assert_eq!(tail.matches("/AS").count(), 1, "{tail}");
    assert!(tail.contains("/V(new)/AP<</N 14 0 R>>>>"), "{tail}");
    assert!(!tail.contains("(old)"), "{tail}");
    assert_eq!(see_all(&out)[1..], ["f1 radio r \"\" [a]", "f2 text t \"new\""]);
    // A key repeated with a different value is ambiguous: refused.
    let clash = Doc { top: "11 0 R", objs: vec![(11, "<</FT/Btn/Ff 49152/T(r)/Kids[12 0 R]/V/a/V/b>>"), (12, k1)], ..Default::default() }.build();
    let e = format!("{:#}", see(&clash, "c.pdf", &SeeOpts::default()).unwrap_err());
    assert!(e.contains("repeats the key /V with different values"), "{e}");
}

#[test]
fn review_fixes_bounds_and_lenience() {
    // A field named like a page ref is still the field.
    let pg = "<</Type/Annot/Subtype/Widget/FT/Tx/T(pg1)/Rect[10 10 110 30]/V(x)>>";
    let b = Doc { top: "10 0 R", objs: vec![(10, pg)], ..Default::default() }.build();
    let z = see(&b, "t.pdf", &SeeOpts { focus: Some("pg1".into()), ..Default::default() }).unwrap();
    assert!(z.starts_with("f1 text pg1 \"x\""), "{z}");
    // A huge dictionary with one repeated key parses in linear time.
    let keys: String = (0..200_000).map(|i| format!("/K{i} 1")).collect();
    let big = format!("<<{keys}/K7 1>>");
    let t0 = std::time::Instant::now();
    let d = super::lex::parse_all(big.as_bytes()).unwrap();
    assert_eq!(d.dict().unwrap().dups.len(), 1);
    assert!(t0.elapsed().as_secs() < 30, "{:?}", t0.elapsed());
    // A broken page in the tree is skipped; the others still read.
    let doc = Doc {
        page: "/Contents 20 0 R/Resources<</Font<</F1 5 0 R>>>>",
        kids: "99 0 R",
        objs: vec![(20, Box::leak(stream("", "BT /F1 9 Tf 9 9 Td (kept) Tj ET").into_boxed_str()))],
        ..Default::default()
    }
    .build();
    let got = see(&doc, "b.pdf", &SeeOpts::default()).unwrap();
    assert!(got.contains("pg1\n  kept"), "{got}");
    // Many pages sharing one stream that inflates hugely stop at the total budget.
    let bomb = {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let mut e = ZlibEncoder::new(Vec::new(), Compression::best());
        e.write_all(&vec![b' '; 30 << 20]).unwrap();
        e.finish().unwrap()
    };
    let mut objs: Vec<(u32, &str)> = Vec::new();
    let kids: String = (0..40).map(|i| format!("{} 0 R ", 100 + i)).collect();
    for i in 0..40u32 {
        objs.push((100 + i, "<</Type/Page/Parent 2 0 R/Contents 20 0 R>>"));
    }
    let mut doc = Doc { page: "/Contents 20 0 R", kids: Box::leak(kids.into_boxed_str()), objs, ..Default::default() }.build();
    // Object 20: the bomb, appended with a classic section of its own.
    let sx = doc.windows(9).rposition(|w| w == b"startxref").unwrap();
    let prev: usize = String::from_utf8_lossy(&doc[sx + 9..]).trim().trim_end_matches("%%EOF").trim().parse().unwrap();
    let at = doc.len();
    doc.extend(format!("20 0 obj\n<</Filter/FlateDecode/Length {}>>\nstream\n", bomb.len()).bytes());
    doc.extend(&bomb);
    doc.extend(b"\nendstream\nendobj\n");
    let x = doc.len();
    doc.extend(format!("xref\n20 1\n{at:010} 00000 n \ntrailer\n<</Size 140/Root 1 0 R/Prev {prev}>>\nstartxref\n{x}\n%%EOF\n").bytes());
    let t0 = std::time::Instant::now();
    let got = see(&doc, "bomb.pdf", &SeeOpts { full: true, ..Default::default() }).unwrap();
    assert!(got.contains("in total"), "{}", &got[..got.len().min(600)]);
    assert!(t0.elapsed().as_secs() < 60, "{:?}", t0.elapsed());
}

/// CJK fonts with no /ToUnicode: an Identity-H font in a known character
/// collection, and predefined legacy CMaps (Big5, GBK, Shift-JIS, UHC).
#[test]
fn cjk_fonts_without_a_unicode_map_are_read() {
    let font = |ordering: &str| -> &'static str {
        Box::leak(
            format!(
                "<</Type/Font/Subtype/CIDFontType0/BaseFont/X/CIDSystemInfo<</Registry(Adobe)/Ordering({ordering})/Supplement 0>>/DW 1000>>"
            )
            .into_boxed_str(),
        )
    };
    let top = |enc: &str, desc: u32| -> &'static str {
        Box::leak(format!("<</Type/Font/Subtype/Type0/BaseFont/X/Encoding/{enc}/DescendantFonts[{desc} 0 R]>>").into_boxed_str())
    };
    // Adobe-CNS1 CID 595 is 一 and 596 is 乙 (the first Big5 hanzi, A440 and A441).
    let content = "BT /F1 10 Tf 10 700 Td <02530254> Tj ET \
                   BT /F2 10 Tf 10 680 Td <A4A4A4E5> Tj (A) Tj ET \
                   BT /F3 10 Tf 10 660 Td <D6D0CEC4> Tj ET \
                   BT /F4 10 Tf 10 640 Td <93FA967B> Tj ET \
                   BT /F5 10 Tf 10 620 Td <C7D1B1DB> Tj ET \
                   BT /F6 10 Tf 10 600 Td <02530254> Tj ET";
    let doc = Doc {
        page: "/Contents 20 0 R/Resources<</Font<</F1 30 0 R/F2 32 0 R/F3 34 0 R/F4 36 0 R/F5 38 0 R/F6 40 0 R>>>>",
        objs: vec![
            (20, Box::leak(stream("", content).into_boxed_str())),
            (30, top("Identity-H", 31)),
            (31, font("CNS1")),
            (32, top("ETen-B5-H", 33)),
            (33, font("CNS1")),
            (34, top("GBK-EUC-H", 35)),
            (35, font("GB1")),
            (36, top("90ms-RKSJ-V", 37)),
            (37, font("Japan1")),
            (38, top("KSCms-UHC-H", 39)),
            (39, font("Korea1")),
            // Identity codes in a collection filecrew has no table for.
            (40, top("Identity-H", 41)),
            (41, font("Identity")),
        ],
        ..Default::default()
    }
    .build();
    let got = see(&doc, "c.pdf", &SeeOpts::default()).unwrap();
    assert_eq!(
        got,
        "c.pdf pdf 1 page, 0 form fields\n\
         pg1 (2 characters without a Unicode map left out)\n\
         \x20 一乙\n\
         \x20 中文A\n\
         \x20 中文\n\
         \x20 日本\n\
         \x20 한글"
            .replace("\\x20", " ")
    );
}

// ---------- changing page text ----------

/// A page whose text is drawn every way `sub` has to handle. F1 is a
/// Helvetica that is not embedded (the whole encoding can be typed); F2 is a
/// composite font with a ToUnicode map (only what the page shows); F3 is an
/// embedded one-byte font with no space character.
fn retext_doc(content: &str) -> Doc<'static> {
    let content: &'static str = Box::leak(stream("", content).into_boxed_str());
    Doc {
        page: "/Contents 20 0 R/Resources<</Font<</F1 5 0 R/F2 21 0 R/F3 24 0 R>>/XObject<</X1 28 0 R>>>>",
        objs: vec![
            (20, content),
            (21, "<</Type/Font/Subtype/Type0/BaseFont/AAAAAA+X/Encoding/Identity-H/DescendantFonts[22 0 R]/ToUnicode 23 0 R>>"),
            (22, "<</Type/Font/Subtype/CIDFontType2/BaseFont/AAAAAA+X/CIDSystemInfo<</Registry(Adobe)/Ordering(Identity)/Supplement 0>>/DW 500>>"),
            (23, Box::leak(stream("", "1 begincodespacerange <0000> <FFFF> endcodespacerange 6 beginbfchar <0001> <0048> <0002> <0069> <0003> <4E2D> <0004> <6587> <0005> <FB01> <0006> <006E> endbfchar").into_boxed_str())),
            (24, "<</Type/Font/Subtype/TrueType/BaseFont/BBBBBB+Y/Encoding/WinAnsiEncoding/FirstChar 65/LastChar 122/Widths 25 0 R/FontDescriptor 26 0 R>>"),
            (25, Box::leak(format!("[{}]", "600 ".repeat(58)).into_boxed_str())),
            (26, "<</Type/FontDescriptor/FontName/BBBBBB+Y/Flags 32/FontFile2 27 0 R>>"),
            (27, Box::leak(stream("", "x").into_boxed_str())),
            (28, Box::leak(stream("/Type/XObject/Subtype/Form/BBox[0 0 200 200]/Resources<</Font<</F1 5 0 R>>>>", "BT /F1 9 Tf 20 20 Td (Stamped once) Tj ET").into_boxed_str())),
        ],
        ..Default::default()
    }
}

const RETEXT: &str = "BT /F1 12 Tf 20 180 Td (Total: 100 (net)) Tj 0 -14 Td [(Dra) 10 (ft) -400 (copy)] TJ \
                      0 -14 Td (Year) Tj ( 2025) Tj 0 -14 Td (same) Tj 60 0 Td (same) Tj ET \
                      BT /F2 10 Tf 20 120 Td <0001000200030004> Tj 0 -14 Td <000500060002> Tj ET \
                      BT /F3 10 Tf 20 90 Td [(One) -500 (Two)] TJ 0 -14 Td (Abc) Tj 0 -14 TD (Qed) ' ET \
                      /X1 Do";

fn page_lines(b: &[u8]) -> Vec<String> {
    let opts = SeeOpts { full: true, ..Default::default() };
    see(b, "t.pdf", &opts).unwrap().lines().filter_map(|l| l.strip_prefix("  ")).map(str::to_string).collect()
}

/// What the update appended, with its content streams unpacked.
fn new_content(orig: &[u8], out: &[u8]) -> String {
    let tail = &out[orig.len()..];
    let at = tail.windows(7).position(|w| w == b"stream\n").expect("a new stream") + 7;
    let end = tail.windows(10).position(|w| w == b"\nendstream").unwrap();
    let mut d = flate2::read::ZlibDecoder::new(&tail[at..end]);
    let mut s = Vec::new();
    std::io::Read::read_to_end(&mut d, &mut s).unwrap();
    String::from_utf8_lossy(&s).into_owned()
}

#[test]
fn sub_changes_text_inside_one_show_operator() {
    let b = retext_doc(RETEXT).build();
    assert_eq!(
        page_lines(&b),
        ["Total: 100 (net)", "Draft copy", "Year 2025", "same same", "Hi中文", "fini", "One Two", "Abc", "Qed", "Stamped once"]
    );
    // A literal string: brackets are escaped again, any character of the
    // encoding can be typed, the rest of the stream is byte for byte the same.
    let (lines, out) = run(&b, "sub pg1 '100 (net)' '2,450.75 (gross)'").unwrap();
    assert_eq!(lines[0], "~ pg1.l1 \"100 (net)\" -> \"2,450.75 (gross)\" (39.3 pt wider)");
    assert!(lines[1].starts_with("· longer text can run into what follows it"), "{lines:?}");
    assert_eq!(new_content(&b, &out), RETEXT.replace("(Total: 100 (net))", "(Total: 2,450.75 \\(gross\\))") + "\n");
    assert_eq!(page_lines(&out)[0], "Total: 2,450.75 (gross)");
    assert!(out.starts_with(&b));
    assert!(appended(&b, &out).contains("/Contents  29 0 R"), "the page points at the new stream: {}", appended(&b, &out));

    // Across the strings and the gap of a TJ array; the untouched items stay.
    let (lines, out) = run(&b, "sub pg1 'raft co' 'RAFT of a co'").unwrap();
    assert_eq!(lines[0], "~ pg1.l2 \"raft co\" -> \"RAFT of a co\" (35.9 pt wider)");
    assert!(new_content(&b, &out).contains("[(DRAFT of a copy)] TJ"), "{}", new_content(&b, &out));
    let (_, out) = run(&b, "sub pg1 'Dra' 'Cra'").unwrap();
    assert!(new_content(&b, &out).contains("[(Cra) 10 (ft) -400 (copy)] TJ"));
    assert_eq!(page_lines(&out)[1], "Craft copy");
    // Text can be taken out.
    let (_, out) = run(&b, "sub pg1 ' copy' ''").unwrap();
    assert!(new_content(&b, &out).contains("[(Dra) 10 (ft)] TJ"));

    // A composite font: two-byte codes, written as hex, and only the
    // characters the page shows in that font.
    let (lines, out) = run(&b, "sub pg1 '中文' '文中文'").unwrap();
    assert_eq!(lines[0], "~ pg1.l5 \"中文\" -> \"文中文\" (5 pt wider)");
    assert!(new_content(&b, &out).contains("<00010002000400030004> Tj"));
    assert_eq!(page_lines(&out)[4], "Hi文中文");
    let e = fail(&b, "sub pg1 '中文' '日本'");
    assert!(e.contains("the font of this text has no '日', '本' on pg1; an embedded font holds only the characters the page already shows in it"), "{e}");
    // A ligature is one glyph. Text next to it changes freely; changing half
    // of it means writing the other half out, which needs that letter's glyph.
    let (_, out) = run(&b, "sub pg1 'ni' 'n'").unwrap();
    assert!(new_content(&b, &out).contains("<00050006> Tj"));
    // Typed as its own character, the ligature is that glyph again.
    let (_, out2) = run(&b, "sub pg1 'Hi' 'Hi\u{FB01}'").unwrap();
    assert_eq!(page_lines(&out2)[4], "Hifi中文");
    assert_eq!(page_lines(&out)[5], "fin");
    let e = fail(&b, "sub pg1 'in' 'n'");
    assert!(e.contains("has no 'f'"), "the f of the ligature has no glyph of its own: {e}");

    // A font with no space character: a space is a gap. In an array it is
    // as wide as the array's own; a plain string becomes an array.
    let (_, out) = run(&b, "sub pg1 'One Two' 'Two One Two'").unwrap();
    assert!(new_content(&b, &out).contains("[(Two) -500 (One) -500 (Two)] TJ"), "{}", new_content(&b, &out));
    assert_eq!(page_lines(&out)[6], "Two One Two");
    let (_, out) = run(&b, "sub pg1 'Abc' 'A bc'").unwrap();
    assert!(new_content(&b, &out).contains("0 -14 Td [(A) -300 (bc)] TJ 0 -14 TD"), "{}", new_content(&b, &out));
    assert_eq!(page_lines(&out)[7], "A bc");
    let (_, out) = run(&b, "sub pg1 'Qed' 'Q e'").unwrap();
    assert!(new_content(&b, &out).contains("T* [(Q) -300 (e)] TJ ET"), "{}", new_content(&b, &out));
    assert_eq!(page_lines(&out)[8], "Q e");

    // Several edits in one call, on different pieces; and a form field too.
    let (lines, out) = run(&b, "sub pg1 2025 2026; sub pg1 Year Years; sub pg1.l4 'same same' 'x'").unwrap_or_else(|e| {
        // 'same same' is two pieces: that one is refused, so try without it.
        assert!(format!("{e:#}").contains("draws that line as 2 pieces (\"same\", \"same\")"), "{e:#}");
        run(&b, "sub pg1 2025 2026; sub pg1 Year Years").unwrap()
    });
    assert_eq!(lines.len(), 2 + 1);
    assert_eq!(page_lines(&out)[2], "Years 2026");
}

#[test]
fn sub_says_why_it_can_not_find_or_change_text() {
    let b = retext_doc(RETEXT).build();
    for (ops, want) in [
        ("sub pg1 'Year 2025' 'Year 2026'", "\"Year 2025\" is on pg1 line 3, but the file draws that line as 2 pieces (\"Year\", \" 2025\"); sub changes text inside one piece"),
        ("sub pg1 same other", "\"same\" appears 2 times on pg1 line 4; include more of the text around it"),
        ("sub pg1 e x", "appears 6 times on pg1 (lines 1, 3, 4, 7, 9); name the line, as in `sub pg1.l1 ...`"),
        ("sub pg1 'Stamped' 'Signed'", "is on pg1 line 10, but in artwork the page places (a form XObject), which filecrew doesn't edit"),
        ("sub pg1 'not there' x", "no match for \"not there\" on pg1"),
        ("sub pg1.l2 'Total' x", "no match for \"Total\" on pg1 line 2"),
        ("sub pg1 '  ' x", "sub needs some text to look for"),
        ("sub pg1 Total 'a\\nb'", "page text can't hold a tab or line break"),
        ("sub pg1 Total 'Tötal'; sub pg1 100 200", "ops 1 and 2 change the same piece of text on pg1"),
        ("sub pg1 Hi 'Hi there'", "has no 't', 'h', 'e', 'r' on pg1"),
    ] {
        let got = fail(&b, ops);
        assert!(got.contains(want), "`{ops}`\n  got: {got}\n want: {want}");
    }
    // A line ref picks one of several.
    let (lines, out) = run(&b, "sub pg1.l3 e E").unwrap();
    assert_eq!(lines, ["~ pg1.l3 \"e\" -> \"E\" (1.3 pt wider)", "· longer text can run into what follows it on its line: nothing else on the page is moved"]);
    assert_eq!(page_lines(&out)[2], "YEar 2025");
    // A space the font can't draw can't go into a `"` operator.
    let b2 = retext_doc("BT /F3 10 Tf 20 90 Td 12 TL 0 0 (Abc) \" ET").build();
    assert!(fail(&b2, "sub pg1 Abc 'A c'").contains("a space can't be added here"));
    let (_, out) = run(&b2, "sub pg1 Abc cbA").unwrap();
    assert_eq!(page_lines(&out), ["cbA"]);
    // Signed and encrypted files are left alone.
    let signed = Doc { acro: "/SigFlags 3", ..retext_doc(RETEXT) }.build();
    assert!(fail(&signed, "sub pg1 Total Sum").contains("signed"));
}

#[test]
fn sub_works_in_every_file_layout_and_with_fields() {
    // Two content streams; the page object in an object stream; classic and stream cross-references; a second save.
    let mut doc = retext_doc("BT /F1 12 Tf 20 180 Td (First part) Tj");
    doc.page = "/Contents[20 0 R 29 0 R]/Resources<</Font<</F1 5 0 R>>>>";
    doc.objs.push((29, Box::leak(stream("", "0 -14 Td (Second part) Tj ET").into_boxed_str())));
    doc.top = "10 0 R";
    doc.objs.push(T1);
    for (name, b) in [("classic", doc.build())].into_iter().chain(layouts().into_iter().map(|(n, p)| (n, doc.build_stream(p)))) {
        let (lines, out) = run(&b, "sub pg1 Second Third; set name Grace; sub pg1 First 'The first'").unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(lines[0], "~ f1 \"Grace\"", "{name}");
        assert_eq!(lines[1], "~ pg1.l2 \"Second\" -> \"Third\" (13.4 pt narrower)", "{name}");
        assert!(out.starts_with(&b), "{name}");
        assert_eq!(page_lines(&out), ["The first part", "Third part"], "{name}");
        assert_eq!(see_all(&out)[1], "f1 text name \"Grace\"", "{name}");
        // And again on the result.
        let (_, again) = run(&out, "sub pg1 Third Fourth").unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(page_lines(&again), ["The first part", "Fourth part"], "{name}");
        assert!(again.starts_with(&out), "{name}");
    }
}

#[test]
fn sub_on_hostile_content_never_panics() {
    let base = retext_doc(RETEXT).build();
    let mut rng = Rng(0x5EED_1234);
    for _ in 0..600 {
        let mut b = base.clone();
        for _ in 0..1 + rng.next() % 3 {
            let i = (rng.next() % b.len() as u64) as usize;
            b[i] = rng.next() as u8;
        }
        for ops in ["sub pg1 Total Sum", "sub pg1 'raft co' 'x y'", "sub pg1 '中' '文'", "sub pg1 One 'T w o'"] {
            if let Ok(ops) = script::parse(ops) {
                let _ = plan(&b, &ops);
            }
        }
    }
}

/// Not a test: how much of real files' text `sub` can reach. Set
/// FILECREW_SURVEY to a folder of PDFs; prints counts only, no names or text.
#[test]
#[ignore]
fn survey_how_text_is_drawn() {
    let Ok(dir) = std::env::var("FILECREW_SURVEY") else { return };
    let mut files: Vec<_> = walk(std::path::Path::new(&dir));
    files.sort();
    let (mut all_words, mut all_whole) = (0usize, 0usize);
    for (n, f) in files.iter().take(80).enumerate() {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let Ok(file) = File::open(&bytes) else { continue };
        let Ok(pages) = pages::pages(&file) else { continue };
        let mut fonts = pages::FontCache::default();
        let (mut words, mut whole, mut pieces) = (0usize, 0usize, 0usize);
        for p in pages.iter().take(30) {
            let Ok(c) = pages::content(&file, p, &mut fonts) else { continue };
            pieces += c.pieces.len();
            let mut by_line: HashMap<usize, Vec<String>> = HashMap::new();
            for piece in &c.pieces {
                let t: String = piece.glyphs.iter().filter_map(|g| g.text.clone()).collect();
                by_line.entry(piece.line).or_default().push(t);
            }
            for (i, l) in c.text.lines.iter().enumerate() {
                for w in l.split(' ').filter(|w| w.chars().count() > 1) {
                    words += 1;
                    if by_line.get(&(i + 1)).is_some_and(|ps| ps.iter().any(|p| p.contains(w))) {
                        whole += 1;
                    }
                }
            }
        }
        all_words += words;
        all_whole += whole;
        if words > 0 {
            println!("#{n}: {words} words, {:.0}% inside one piece, {pieces} pieces", 100.0 * whole as f64 / words as f64);
        }
    }
    println!("all: {all_words} words, {:.1}% inside one piece", 100.0 * all_whole as f64 / all_words.max(1) as f64);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")) {
            out.push(p);
        }
    }
    out
}

#[test]
fn an_encrypted_file_with_object_streams_is_read() {
    // Objects inside an object stream are not encrypted one by one: the
    // stream is. The cross-reference stream is never encrypted.
    let trailer: &'static str = Box::leak(rc4_trailer().into_boxed_str());
    let mut doc = retext_doc("BT /F1 12 Tf 20 180 Td (Kept secret) Tj ET");
    doc.top = "10 0 R";
    doc.objs.push(T1);
    doc.trailer = trailer;
    let plain = { let mut d = retext_doc("BT /F1 12 Tf 20 180 Td (Kept secret) Tj ET"); d.top = "10 0 R"; d.objs.push(T1); d.build_stream(Pack::default()) };
    for (name, p) in layouts() {
        let b = doc.build_stream(Pack { rc4: true, ..p });
        assert!(!find_bytes(&b, b"Kept secret"), "{name}: the content stream is encrypted");
        let got = see(&b, "t.pdf", &SeeOpts { full: true, ..Default::default() }).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        let want = see(&plain, "t.pdf", &SeeOpts { full: true, ..Default::default() }).unwrap();
        let mut lines: Vec<&str> = got.lines().collect();
        assert_eq!(lines.remove(1), "· encrypted, opens without a password: read only", "{name}");
        assert_eq!(lines, want.lines().collect::<Vec<_>>(), "{name}");
        assert_eq!(fail(&b, "set name x"), "this PDF is encrypted; filecrew reads it but can't edit it", "{name}");
        assert_eq!(fail(&b, "sub pg1 Kept Held"), "this PDF is encrypted; filecrew reads it but can't edit it", "{name}");
    }
    // A wrong key (another /ID) means a password is needed.
    let b = doc.build_stream(Pack { rc4: true, ..Default::default() });
    let other = replace(&b, "/ID[<0102>", "/ID[<0103>");
    assert_eq!(see(&other, "t.pdf", &SeeOpts::default()).unwrap_err().to_string(), "PDF needs a password to open; filecrew can't read it");
}
