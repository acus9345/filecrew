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
    acro: &'a str,
    catalog: &'a str,
    trailer: &'a str,
    objs: Vec<(u32, &'a str)>,
}

impl Doc<'_> {
    fn build(&self) -> Vec<u8> {
        let catalog = format!(
            "<</Type/Catalog/Pages 2 0 R{}/AcroForm<</Fields[{}]/DR<</Font<</Helv 5 0 R>>>>/DA(/Helv 10 Tf 0 g){}>>>>",
            self.catalog, self.top, self.acro
        );
        let mut objs: Vec<(u32, String)> = vec![
            (1, catalog),
            (2, "<</Type/Pages/Kids[3 0 R]/Count 1>>".into()),
            (3, "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>".into()),
            (5, HELV.into()),
            (6, STREAM.into()),
            (7, STREAM.into()),
        ];
        objs.extend(self.objs.iter().map(|(n, b)| (*n, b.to_string())));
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

fn see_all(bytes: &[u8]) -> Vec<String> {
    let opts = SeeOpts { full: true, ..Default::default() };
    see(bytes, "t.pdf", &opts).unwrap().lines().map(str::to_string).collect()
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
        (w("", "Tx"), "replace p1 'text'", "PDF page text editing is not supported; only form fields"),
        (w("", "Tx"), "sub * a b", "page text editing"),
        (w("", "Tx"), "insert p1 'x'", "page text editing"),
        (w("", "Tx"), "delete p1", "page text editing"),
        (w("", "Tx"), "style p1 Title", "page text editing"),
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
    assert_eq!(see(&none, "n.pdf", &SeeOpts::default()).unwrap(), "n.pdf pdf 1 page, 0 form fields");
    assert!(fail(&none, "set a b").contains("no form fields"));
}

#[test]
fn hybrid_files_can_be_read_not_edited() {
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/XRefStm 7 0 R", ..Default::default() }.build();
    assert_eq!(see_all(&b)[1], "f1 text name \"Ada\"");
    assert!(fail(&b, "set name Grace").contains("compressed object streams"));
    // An object that only the stream lists is reported, not guessed at.
    let s = replace(&b, "/Fields[10 0 R]", "/Fields[40 0 R]");
    let e = see(&s, "h.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("compressed object stream"), "{e}");
}

#[test]
fn encrypted_and_stream_xref_files_are_refused_by_see_and_do() {
    let b = Doc { top: "10 0 R", objs: vec![T1], trailer: "/Encrypt 7 0 R", ..Default::default() }.build();
    let e = see(&b, "e.pdf", &SeeOpts::default()).unwrap_err().to_string();
    assert!(e.contains("encrypted"), "{e}");
    assert!(fail(&b, "set name x").contains("encrypted"));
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
            x[at] = if rng.next() % 2 == 0 { marks[(rng.next() % marks.len() as u64) as usize] } else { rng.next() as u8 };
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
