//! Big, valid files for the performance tests, built at test time by scaling
//! the real fixtures (nothing large lives in git).
//!
//! Every generator renumbers what must stay unique when markup is repeated
//! (`w14:paraId`, `wp:docPr` ids, slide ids and relationship ids, sheet row
//! numbers, table and frame names), and drops what may appear only once per
//! document (comment anchors, footnote references, a slide's notes part), so
//! a big file still opens in Word, Excel, PowerPoint and LibreOffice.
//!
//! The ignored test `write_stress_files` in `tests/perf.rs` saves one big
//! file per format under `target/stress/` for checking that.

use std::io::{Cursor, Read, Write};

/// Rewrite a ZIP package: `f(name, bytes)` returns the new bytes of an entry
/// (or the same ones); `extra` entries are appended. Entries are deflated,
/// except an ODF `mimetype`, which stays first and stored.
pub fn rezip(src: &[u8], mut f: impl FnMut(&str, Vec<u8>) -> Vec<u8>, extra: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mut z = zip::ZipArchive::new(Cursor::new(src)).unwrap();
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..z.len() {
        let mut e = z.by_index(i).unwrap();
        let name = e.name().unwrap().to_string();
        let mut data = Vec::new();
        e.read_to_end(&mut data).unwrap();
        let data = f(&name, data);
        w.start_file(&name, if name == "mimetype" { stored } else { deflated }).unwrap();
        w.write_all(&data).unwrap();
    }
    for (name, data) in extra {
        w.start_file(&name, deflated).unwrap();
        w.write_all(&data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/fixtures/{name}")).unwrap()
}

fn text(b: Vec<u8>) -> String {
    String::from_utf8(b).unwrap()
}

/// `s` without every `open … close` span around `marker`: from the last
/// `open` that starts at or before the marker to the first `close` after it.
fn drop_spans(s: &str, marker: &str, open: &str, close: &str) -> String {
    let mut s = s.to_string();
    while let Some(m) = s.find(marker) {
        let a = s[..m + marker.len()].rfind(open).unwrap_or_else(|| panic!("no {open} before {marker}"));
        let b = m + s[m..].find(close).unwrap_or_else(|| panic!("no {close} after {marker}")) + close.len();
        s.replace_range(a..b, "");
    }
    s
}

/// Every value of `key"…"` (key ends in `="`) replaced by `f()`.
fn renumber(s: &str, key: &str, mut f: impl FnMut() -> String) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(key) {
        let a = i + key.len();
        let b = a + rest[a..].find('"').unwrap();
        out.push_str(&rest[..a]);
        out.push_str(&f());
        rest = &rest[b..];
    }
    out.push_str(rest);
    out
}

fn counter(start: u64, hex: bool) -> impl FnMut() -> String {
    let mut n = start;
    move || {
        n += 1;
        if hex { format!("{n:08X}") } else { n.to_string() }
    }
}

// ---------- docx ----------

/// `report.docx` with its body repeated `reps` times, each copy followed by 40
/// plain paragraphs: 55 paragraphs and one 4x3 table per repetition
/// (`docx(250)` is ~14,000 paragraphs and 250 tables, about 500 pages).
pub fn docx(reps: usize) -> Vec<u8> {
    rezip(
        &fixture("report.docx"),
        |name, data| {
            if name != "word/document.xml" {
                return data;
            }
            let doc = text(data);
            let a = doc.find("<w:body>").unwrap() + "<w:body>".len();
            let b = doc.rfind("<w:sectPr").unwrap();
            let unit = &doc[a..b];
            // Once-only markup stays in the first copy only.
            let rest = drop_spans(unit, "<w:commentReference", "<w:r>", "</w:r>");
            let rest = drop_spans(&rest, "<w:footnoteReference", "<w:r>", "</w:r>")
                .replace("<w:commentRangeStart w:id=\"0\"/>", "")
                .replace("<w:commentRangeEnd w:id=\"0\"/>", "");
            let mut body = String::with_capacity(unit.len() * reps * 2);
            for k in 0..reps {
                body.push_str(if k == 0 { unit } else { &rest });
                for j in 0..40 {
                    body.push_str(&format!(
                        "<w:p><w:pPr><w:pStyle w:val=\"Normal\"/></w:pPr><w:r><w:t xml:space=\"preserve\">Section {k} line {j}: the quick brown fox jumps over the lazy dog, then North and South agree on </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>{}%</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>",
                        (k + j) % 100
                    ));
                }
            }
            let body = renumber(&body, "w14:paraId=\"", counter(0x1000_0000, true));
            let body = renumber(&body, "<wp:docPr id=\"", counter(130_026_118, false));
            format!("{}{}{}", &doc[..a], body, &doc[b..]).into_bytes()
        },
        vec![],
    )
}

// ---------- xlsx ----------

/// `book.xlsx` with `rows` more rows on the first sheet (columns A-F: a shared
/// string, two numbers, a SUM formula, a percentage and a date).
pub fn xlsx(rows: usize) -> Vec<u8> {
    rezip(
        &fixture("book.xlsx"),
        |name, data| {
            if name != "xl/worksheets/sheet1.xml" {
                return data;
            }
            let s = text(data);
            let mut add = String::with_capacity(rows * 260);
            for i in 0..rows {
                let r = 9 + i;
                let (b, c) = (1000 + (i * 37) % 900, 500 + (i * 91) % 700);
                add.push_str(&format!(
                    "<row r=\"{r}\" spans=\"1:6\"><c r=\"A{r}\" t=\"s\"><v>{}</v></c><c r=\"B{r}\"><v>{b}</v></c><c r=\"C{r}\"><v>{c}</v></c><c r=\"D{r}\"><f>SUM(B{r}:C{r})</f><v>{}</v></c><c r=\"E{r}\" s=\"1\"><v>0.{:02}</v></c><c r=\"F{r}\" s=\"2\"><v>{}</v></c></row>",
                    3 + i % 4,
                    b + c,
                    i % 100,
                    45992 + i % 100
                ));
            }
            let s = s.replace("</sheetData>", &format!("{add}</sheetData>"));
            s.replace("<dimension ref=\"A1:F8\"/>", &format!("<dimension ref=\"A1:F{}\"/>", 8 + rows)).into_bytes()
        },
        vec![],
    )
}

// ---------- pptx ----------

/// `deck.pptx` with `slides` more slides: copies of its slides 2, 3 and 4 in
/// turn (text and bullets, a table with a picture, a plain slide), each with
/// its own part, relationships, content-type entry and `sldId`.
pub fn pptx(slides: usize) -> Vec<u8> {
    let src = fixture("deck.pptx");
    let mut z = zip::ZipArchive::new(Cursor::new(&src)).unwrap();
    let mut read = |n: &str| {
        let mut b = Vec::new();
        z.by_name(n).unwrap().read_to_end(&mut b).unwrap();
        text(b)
    };
    let templates: Vec<(String, String)> = (2..=4)
        .map(|i| {
            let rels = read(&format!("ppt/slides/_rels/slide{i}.xml.rels"));
            // A notes part belongs to one slide: a copy gets none.
            let rels = drop_spans(&rels, "relationships/notesSlide", "<Relationship ", "/>");
            (read(&format!("ppt/slides/slide{i}.xml")), rels)
        })
        .collect();
    let mut extra = Vec::new();
    let (mut types, mut prels, mut ids) = (String::new(), String::new(), String::new());
    for k in 0..slides {
        let n = 5 + k;
        let (xml, rels) = &templates[k % 3];
        extra.push((format!("ppt/slides/slide{n}.xml"), xml.clone().into_bytes()));
        extra.push((format!("ppt/slides/_rels/slide{n}.xml.rels"), rels.clone().into_bytes()));
        types.push_str(&format!("<Override PartName=\"/ppt/slides/slide{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"));
        prels.push_str(&format!("<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{n}.xml\"/>", 100 + k));
        ids.push_str(&format!("<p:sldId id=\"{}\" r:id=\"rId{}\"/>", 300 + k, 100 + k));
    }
    rezip(
        &src,
        |name, data| match name {
            "[Content_Types].xml" => text(data).replace("</Types>", &format!("{types}</Types>")).into_bytes(),
            "ppt/_rels/presentation.xml.rels" => {
                text(data).replace("</Relationships>", &format!("{prels}</Relationships>")).into_bytes()
            }
            "ppt/presentation.xml" => text(data).replace("</p:sldIdLst>", &format!("{ids}</p:sldIdLst>")).into_bytes(),
            _ => data,
        },
        extra,
    )
}

// ---------- odt ----------

/// `report.odt` with its body repeated `reps` times (each copy also gets 40
/// plain paragraphs, like [`docx`]).
pub fn odt(reps: usize) -> Vec<u8> {
    rezip(
        &fixture("report.odt"),
        |name, data| {
            if name != "content.xml" {
                return data;
            }
            let doc = text(data);
            let a = doc.find("</text:sequence-decls>").unwrap() + "</text:sequence-decls>".len();
            let b = doc.find("</office:text>").unwrap();
            let unit = &doc[a..b];
            // Comments, footnotes and names are once-only: the first copy keeps them.
            let rest = drop_spans(unit, "<office:annotation ", "<text:span ", "</text:span>");
            let rest = drop_spans(&rest, "<office:annotation-end ", "<office:annotation-end ", "/>");
            let rest = drop_spans(&rest, "<text:note ", "<text:note ", "</text:note>");
            let mut body = String::with_capacity(unit.len() * reps * 2);
            for k in 0..reps {
                if k == 0 {
                    body.push_str(unit);
                } else {
                    body.push_str(
                        &rest.replace("table:name=\"Table1\"", &format!("table:name=\"Table{}\"", k + 1)).replace(
                            "draw:name=\"Chart\"",
                            &format!("draw:name=\"Chart{}\"", k + 1),
                        ),
                    );
                }
                for j in 0..40 {
                    body.push_str(&format!(
                        "<text:p text:style-name=\"P3\">Section {k} line {j}: the quick brown fox jumps over the lazy dog, then North and South agree on {}%.</text:p>",
                        (k + j) % 100
                    ));
                }
            }
            format!("{}{}{}", &doc[..a], body, &doc[b..]).into_bytes()
        },
        vec![],
    )
}

// ---------- ods ----------

/// `book.ods` with `rows` more rows on its first sheet (columns A-F as in [`xlsx`]).
pub fn ods(rows: usize) -> Vec<u8> {
    rezip(
        &fixture("book.ods"),
        |name, data| {
            if name != "content.xml" {
                return data;
            }
            let s = text(data);
            let end = s.find("</table:table>").unwrap();
            // The sheet's row count: each `<table:table-row>` counts for its repeat.
            let first = 1 + s[..end]
                .match_indices("<table:table-row")
                .map(|(i, _)| {
                    let tag = &s[i..i + s[i..].find('>').unwrap()];
                    tag.split("number-rows-repeated=\"").nth(1).map_or(1, |r| r.split('"').next().unwrap().parse().unwrap())
                })
                .sum::<usize>();
            let mut add = String::with_capacity(rows * 700);
            for i in 0..rows {
                let r = first + i;
                let (b, c) = (1000 + (i * 37) % 900, 500 + (i * 91) % 700);
                let region = ["North", "South", "East", "West"][i % 4];
                add.push_str(&format!(
                    "<table:table-row table:style-name=\"ro1\"><table:table-cell office:value-type=\"string\" calcext:value-type=\"string\"><text:p>{region}</text:p></table:table-cell><table:table-cell office:value-type=\"float\" office:value=\"{b}\" calcext:value-type=\"float\"><text:p>{b}</text:p></table:table-cell><table:table-cell office:value-type=\"float\" office:value=\"{c}\" calcext:value-type=\"float\"><text:p>{c}</text:p></table:table-cell><table:table-cell table:formula=\"of:=SUM([.B{r}:.C{r}])\" office:value-type=\"float\" office:value=\"{}\" calcext:value-type=\"float\"><text:p>{}</text:p></table:table-cell><table:table-cell table:style-name=\"ce2\" office:value-type=\"percentage\" office:value=\"0.{:02}\" calcext:value-type=\"percentage\"><text:p>{}.0%</text:p></table:table-cell><table:table-cell table:style-name=\"ce3\" office:value-type=\"date\" office:date-value=\"2025-11-30\" calcext:value-type=\"date\"><text:p>2025-11-30</text:p></table:table-cell></table:table-row>",
                    b + c,
                    b + c,
                    i % 100,
                    i % 100
                ));
            }
            format!("{}{}{}", &s[..end], add, &s[end..]).into_bytes()
        },
        vec![],
    )
}

// ---------- pdf ----------

/// A classic-xref PDF form with `fields` fields in turn: text, text, check
/// box, drop-down (`t0`, `t1`, `k2`, `c3`, `t4`, …), one page that shows them,
/// and `filler` bytes of page content to make the file big.
pub fn pdf(fields: usize, filler: usize) -> Vec<u8> {
    const FIRST: usize = 20;
    let mut objs: Vec<(usize, String)> = Vec::new();
    let kids: String = (0..fields).map(|i| format!("{} 0 R ", FIRST + i)).collect();
    objs.push((1, format!("<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[{kids}]/DR<</Font<</Helv 5 0 R>>>>/DA(/Helv 10 Tf 0 g)>>>>")));
    objs.push((2, "<</Type/Pages/Kids[3 0 R]/Count 1>>".into()));
    objs.push((3, format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</Font<</Helv 5 0 R>>>>/Annots[{kids}]>>")));
    objs.push((5, "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".into()));
    // The appearance of a check box in both states (an empty form XObject).
    objs.push((6, "<</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Length 0>>
stream

endstream".into()));
    for i in 0..fields {
        let y = 20 + (i % 30) * 24;
        let rect = format!("/Rect[20 {y} 200 {}]", y + 18);
        let body = match i % 4 {
            2 => format!("<</Type/Annot/Subtype/Widget/P 3 0 R/FT/Btn/T(k{i})/V/Off/AS/Off/AP<</N<</Yes 6 0 R/Off 6 0 R>>>>{rect}>>"),
            3 => format!("<</Type/Annot/Subtype/Widget/P 3 0 R/FT/Ch/Ff 131072/T(c{i})/Opt[(red)(green)(blue)]/V(red){rect}>>"),
            _ => format!("<</Type/Annot/Subtype/Widget/P 3 0 R/FT/Tx/T(t{i})/V(value {i}){rect}>>"),
        };
        objs.push((FIRST + i, body));
    }
    let mut b = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let max = FIRST + fields;
    let mut offs = vec![None; max];
    for (n, body) in &objs {
        offs[*n] = Some(b.len());
        b.extend(format!("{n} 0 obj\n{body}\nendobj\n").bytes());
    }
    // The page content: `filler` bytes of harmless text operators.
    offs[4] = Some(b.len());
    let line = b"BT /Helv 10 Tf 20 700 Td (filler filler filler filler filler filler filler) Tj ET\n";
    let len = (filler / line.len()).max(1) * line.len();
    b.extend(format!("4 0 obj\n<</Length {len}>>\nstream\n").bytes());
    for _ in 0..len / line.len() {
        b.extend_from_slice(line);
    }
    b.extend(b"endstream\nendobj\n");
    let x = b.len();
    b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", max).bytes());
    for o in &offs[1..] {
        match o {
            Some(o) => b.extend(format!("{o:010} 00000 n \n").bytes()),
            None => b.extend(b"0000000000 00000 f \n"),
        }
    }
    b.extend(format!("trailer\n<</Size {max}/Root 1 0 R>>\nstartxref\n{x}\n%%EOF\n").bytes());
    b
}
