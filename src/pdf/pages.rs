//! Page text, read only: walk the page tree, run each page's content stream
//! far enough to know where every glyph lands, and join the glyphs into
//! lines in the order the page draws them.
//!
//! A new line starts where the baseline moves by more than half the text
//! size; a space goes in where the gap to the previous glyph is wider than a
//! fifth of it. Form XObjects are followed; images, paths and colours are
//! skipped. Text drawn invisibly (the OCR layer of a scan) is kept.
//!
//! Hostile input: the page tree walk, XObject nesting and calls, the bytes
//! decoded per page, and the text kept per page are all bounded.

use super::content::for_each_op;
use super::file::File;
use super::fonts::Font;
use super::lex::{Obj, Val};
use anyhow::{Result, bail};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Most pages read from the page tree.
const MAX_PAGES: usize = 100_000;
/// Deepest page tree accepted.
const MAX_TREE_DEPTH: usize = 64;
/// Most bytes one content stream may decode to.
const MAX_STREAM: usize = 32 << 20;
/// Most bytes one page's streams (with its XObjects) may decode to in total.
const MAX_PAGE_DECODED: usize = 64 << 20;
/// Deepest form XObject nesting followed.
const MAX_XOBJECT_DEPTH: usize = 12;
/// Most form XObjects drawn on one page.
const MAX_XOBJECT_CALLS: usize = 2_000;
/// Most characters kept for one page.
const MAX_PAGE_TEXT: usize = 2 << 20;

pub struct Page {
    pub obj: Rc<super::file::Indirect>,
    /// `/Resources`, inherited from the nearest ancestor that has it.
    resources: Option<Obj>,
}

/// The document's pages in order. Errors only when there is no page tree at all.
pub fn pages(file: &File) -> Result<Vec<Page>> {
    let Some(root) = file.trailer.get("Root") else { bail!("damaged PDF: no /Root") };
    let Some(cat) = file.dict_of(root)? else { bail!("damaged PDF: /Root is not a dictionary") };
    let Some(top) = cat.obj().dict().and_then(|d| d.get("Pages")) else { bail!("damaged PDF: no page tree") };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // Stack of (node reference, inherited resources, depth), walked in order.
    let mut stack: Vec<(Obj, Option<Obj>, usize)> = vec![(top.clone(), None, 0)];
    while let Some((node, inherited, depth)) = stack.pop() {
        if out.len() >= MAX_PAGES {
            bail!("this PDF has more than {MAX_PAGES} pages; filecrew reads at most that many");
        }
        // A kid that can't be read is skipped, as viewers do; the rest still read.
        let Ok(Some((num, ind))) = file.follow_ref(&node) else { continue };
        if !seen.insert(num) {
            continue;
        }
        let Some(d) = ind.dict() else { continue };
        let resources = d.get("Resources").cloned().or(inherited);
        let kids = match d.get("Kids") {
            Some(k) => file.resolve(k).ok().and_then(|r| r.obj().array().map(<[Obj]>::to_vec)),
            None => None,
        };
        match kids {
            Some(kids) if d.get("Type").and_then(Obj::name) != Some(b"Page") => {
                if depth >= MAX_TREE_DEPTH {
                    bail!("damaged PDF: the page tree is more than {MAX_TREE_DEPTH} levels deep");
                }
                for k in kids.into_iter().rev() {
                    stack.push((k, resources.clone(), depth + 1));
                }
            }
            _ => out.push(Page { obj: ind, resources }),
        }
    }
    Ok(out)
}

/// One page's text.
pub struct PageText {
    pub lines: Vec<String>,
    /// Glyphs whose font gives no text for them.
    pub unmapped: usize,
}

/// Fonts already read, by object number, shared across pages.
#[derive(Default)]
pub struct FontCache(HashMap<u32, Option<Rc<Font>>>);

pub fn text(file: &File, page: &Page, fonts: &mut FontCache) -> Result<PageText> {
    Ok(read(file, page, fonts, false)?.text)
}

/// One show operator (`Tj`, `TJ`, `'`, `"`) of a page's own content stream.
pub struct Piece {
    /// The operand in [`Content::data`]: a string, or the array of `TJ`.
    pub operand: Obj,
    pub op: Vec<u8>,
    /// Where the operator word ends in the data.
    pub op_end: usize,
    pub font: Rc<Font>,
    /// Size of the text on the page, in points.
    pub size: f64,
    /// The line of [`PageText::lines`] it is part of, from 1.
    pub line: usize,
    pub glyphs: Vec<PieceGlyph>,
}

pub struct PieceGlyph {
    /// What it reads as; `None` when the font gives no text for it.
    pub text: Option<String>,
    /// The string it is in (the index in a `TJ` array, else 0) and its bytes there.
    pub item: usize,
    pub from: usize,
    pub to: usize,
    /// Advance for a 1-point font.
    pub width: f64,
    /// A gap in a `TJ` array wide enough to read as a space, not a glyph.
    pub gap: bool,
}

/// A page's content as one piece of data, and what its text operators show.
pub struct Content {
    pub data: Vec<u8>,
    pub text: PageText,
    pub pieces: Vec<Piece>,
    /// Per font (by address): the characters this page shows in it, and their codes.
    pub seen: HashMap<usize, Seen>,
}

/// Read a page for editing its text.
pub fn content(file: &File, page: &Page, fonts: &mut FontCache) -> Result<Content> {
    read(file, page, fonts, true)
}

fn read(file: &File, page: &Page, fonts: &mut FontCache, record: bool) -> Result<Content> {
    let d = page.obj.dict().cloned().unwrap_or_default();
    let mut data = Vec::new();
    let mut run =
        Run { file, fonts, decoded: 0, calls: 0, layout: Layout::default(), stack: Vec::new(), record: record.then(Record::default) };
    if let Some(c) = d.get("Contents") {
        let r = file.resolve(c)?;
        let parts: Vec<Obj> = match r.obj().array() {
            Some(a) => a.to_vec(),
            None => vec![c.clone()],
        };
        for p in parts {
            let Some((_, ind)) = file.follow_ref(&p)? else { continue };
            let bytes = file.content_data(&ind, MAX_STREAM.min(MAX_PAGE_DECODED - run.decoded))?;
            run.decoded += bytes.len();
            data.extend_from_slice(&bytes);
            data.push(b'\n');
        }
    }
    run.exec(&data, page.resources.as_ref(), Matrix::IDENTITY, 0)?;
    let rec = run.record.take().unwrap_or_default();
    Ok(Content { text: run.layout.finish(), data, pieces: rec.pieces, seen: rec.seen })
}

#[derive(Default)]
struct Record {
    pieces: Vec<Piece>,
    seen: HashMap<usize, Seen>,
}

/// The font is held so that its address, the key, can't be given to another
/// font while the page is read.
pub type Seen = (Rc<Font>, HashMap<char, Vec<u8>>);

/// A `TJ` number below this (thousandths of the font size, leftwards
/// negative) leaves a gap that reads as a space, as [`Layout::glyph`] has it.
const GAP: f64 = -200.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Matrix([f64; 6]);

impl Matrix {
    const IDENTITY: Matrix = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn of(args: &[Obj]) -> Option<Matrix> {
        let a: Vec<f64> = args.iter().map(Obj::num).collect::<Option<_>>()?;
        let m: [f64; 6] = a.try_into().ok()?;
        m.iter().all(|v| v.is_finite()).then_some(Matrix(m))
    }

    /// `self` then `o` (PDF's row-vector order: `self × o`).
    fn then(self, o: Matrix) -> Matrix {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = o.0;
        Matrix([
            a * a2 + b * c2,
            a * b2 + b * d2,
            c * a2 + d * c2,
            c * b2 + d * d2,
            e * a2 + f * c2 + e2,
            e * b2 + f * d2 + f2,
        ])
    }

    fn translate(tx: f64, ty: f64) -> Matrix {
        Matrix([1.0, 0.0, 0.0, 1.0, tx, ty])
    }
}

#[derive(Clone)]
struct TextState {
    ctm: Matrix,
    font: Option<Rc<Font>>,
    size: f64,
    char_space: f64,
    word_space: f64,
    scale: f64,
    leading: f64,
    rise: f64,
}

struct Run<'r, 'f, 'a> {
    file: &'f File<'a>,
    fonts: &'r mut FontCache,
    decoded: usize,
    calls: usize,
    layout: Layout,
    /// Form XObjects being drawn, so one that draws itself is not followed.
    stack: Vec<u32>,
    /// Set when the page is read for editing.
    record: Option<Record>,
}

impl Run<'_, '_, '_> {
    fn font(&mut self, res: Option<&Obj>, name: &[u8]) -> Result<Option<Rc<Font>>> {
        let Some(fonts) = self.sub_dict(res, "Font")? else { return Ok(None) };
        let Some(entry) = fonts.iter().find(|e| e.key == name) else { return Ok(None) };
        let num = match entry.val.val {
            Val::Ref(n, _) => Some(n),
            _ => None,
        };
        if let Some(n) = num
            && let Some(f) = self.fonts.0.get(&n)
        {
            return Ok(f.clone());
        }
        // A font that can't be read shows no text, but the page still reads.
        let f = Font::load(self.file, &entry.val).ok().map(Rc::new);
        if let Some(n) = num {
            self.fonts.0.insert(n, f.clone());
        }
        Ok(f)
    }

    /// The entries of `res`'s sub-dictionary `key` (`/Font`, `/XObject`).
    fn sub_dict(&self, res: Option<&Obj>, key: &str) -> Result<Option<Vec<super::lex::Entry>>> {
        let Some(res) = res else { return Ok(None) };
        let Some(r) = self.file.dict_of(res)? else { return Ok(None) };
        let Some(sub) = r.obj().dict().and_then(|d| d.get(key)) else { return Ok(None) };
        let Some(s) = self.file.dict_of(sub)? else { return Ok(None) };
        Ok(s.obj().dict().map(|d| d.entries.clone()))
    }

    fn exec(&mut self, data: &[u8], res: Option<&Obj>, ctm: Matrix, depth: usize) -> Result<()> {
        let mut gs = TextState {
            ctm,
            font: None,
            size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
        };
        let mut saved: Vec<TextState> = Vec::new();
        let (mut tm, mut tlm) = (Matrix::IDENTITY, Matrix::IDENTITY);
        let num = |o: Option<&Obj>| o.and_then(Obj::num).filter(|v| v.is_finite());
        for_each_op(data, |op, args| {
            let last = args.last();
            match op {
                b"q" => {
                    if saved.len() < 256 {
                        saved.push(gs.clone());
                    }
                }
                b"Q" => {
                    if let Some(s) = saved.pop() {
                        gs = s;
                    }
                }
                b"cm" => {
                    if let Some(m) = Matrix::of(args) {
                        gs.ctm = m.then(gs.ctm);
                    }
                }
                b"BT" => {
                    tm = Matrix::IDENTITY;
                    tlm = Matrix::IDENTITY;
                }
                b"Tc" => gs.char_space = num(last).unwrap_or(0.0),
                b"Tw" => gs.word_space = num(last).unwrap_or(0.0),
                b"Tz" => gs.scale = num(last).unwrap_or(100.0) / 100.0,
                b"TL" => gs.leading = num(last).unwrap_or(0.0),
                b"Ts" => gs.rise = num(last).unwrap_or(0.0),
                b"Tf" => {
                    if let [name, size] = args {
                        gs.size = num(Some(size)).unwrap_or(0.0);
                        gs.font = match name.name() {
                            Some(n) => self.font(res, n)?,
                            None => None,
                        };
                    }
                }
                b"Td" | b"TD" => {
                    if let [x, y] = args
                        && let (Some(x), Some(y)) = (num(Some(x)), num(Some(y)))
                    {
                        if op == b"TD" {
                            gs.leading = -y;
                        }
                        tlm = Matrix::translate(x, y).then(tlm);
                        tm = tlm;
                    }
                }
                b"Tm" => {
                    if let Some(m) = Matrix::of(args) {
                        tlm = m;
                        tm = m;
                    }
                }
                b"T*" => {
                    tlm = Matrix::translate(0.0, -gs.leading).then(tlm);
                    tm = tlm;
                }
                b"Tj" | b"'" | b"\"" => {
                    if op != b"Tj" {
                        if op == b"\"" && args.len() == 3 {
                            gs.word_space = num(args.first()).unwrap_or(gs.word_space);
                            gs.char_space = num(args.get(1)).unwrap_or(gs.char_space);
                        }
                        tlm = Matrix::translate(0.0, -gs.leading).then(tlm);
                        tm = tlm;
                    }
                    if let Some(Val::Str(s)) = last.map(|o| &o.val) {
                        let mut shown = Shown::default();
                        self.show(&gs, &mut tm, s, 0, &mut shown);
                        self.keep(depth, data, op, last, &gs, shown);
                    }
                }
                b"TJ" => {
                    if let Some(items) = last.and_then(Obj::array) {
                        let mut shown = Shown::default();
                        for (i, it) in items.iter().enumerate() {
                            match &it.val {
                                Val::Str(s) => self.show(&gs, &mut tm, s, i, &mut shown),
                                _ => {
                                    if let Some(n) = num(Some(it)) {
                                        let tx = -n / 1000.0 * gs.size * gs.scale;
                                        tm = Matrix::translate(tx, 0.0).then(tm);
                                        if n < GAP && self.record.is_some() {
                                            let text = Some(" ".to_string());
                                            shown.glyphs.push(PieceGlyph { text, item: i, from: 0, to: 0, width: -n / 1000.0, gap: true });
                                        }
                                    }
                                }
                            }
                        }
                        self.keep(depth, data, op, last, &gs, shown);
                    }
                }
                b"Do" => {
                    if let Some(name) = last.and_then(Obj::name) {
                        self.draw_xobject(res, name, gs.ctm, depth)?;
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }

    fn draw_xobject(&mut self, res: Option<&Obj>, name: &[u8], ctm: Matrix, depth: usize) -> Result<()> {
        if depth >= MAX_XOBJECT_DEPTH || self.calls >= MAX_XOBJECT_CALLS {
            return Ok(());
        }
        let Some(xs) = self.sub_dict(res, "XObject")? else { return Ok(()) };
        let Some(entry) = xs.iter().find(|e| e.key == name) else { return Ok(()) };
        let Some((n, ind)) = self.file.follow_ref(&entry.val)? else { return Ok(()) };
        let Some(d) = ind.dict() else { return Ok(()) };
        if d.get("Subtype").and_then(Obj::name) != Some(b"Form") || self.stack.contains(&n) {
            return Ok(());
        }
        self.calls += 1;
        let left = MAX_PAGE_DECODED.saturating_sub(self.decoded);
        if left == 0 {
            bail!("this page's content expands to more than {} MiB; filecrew won't unpack it", MAX_PAGE_DECODED >> 20);
        }
        let data = self.file.content_data(&ind, MAX_STREAM.min(left))?;
        self.decoded += data.len();
        let m = d.get("Matrix").map(|m| self.file.resolve(m)).transpose()?;
        let m = m.as_ref().and_then(|m| m.obj().array()).and_then(Matrix::of).unwrap_or(Matrix::IDENTITY);
        let own = d.get("Resources").cloned();
        self.stack.push(n);
        let r = self.exec(&data, own.as_ref().or(res), m.then(ctm), depth + 1);
        self.stack.pop();
        r
    }

    /// Keep a show operator of the page's own content (not a form's) for editing.
    fn keep(&mut self, depth: usize, data: &[u8], op: &[u8], operand: Option<&Obj>, gs: &TextState, shown: Shown) {
        let (Some(rec), Some(operand), Some(font)) = (&mut self.record, operand, &gs.font) else { return };
        if depth > 0 || shown.glyphs.is_empty() {
            return;
        }
        // `op` is a slice of `data`, so this is where the operator ends.
        let op_end = (op.as_ptr() as usize).wrapping_sub(data.as_ptr() as usize).wrapping_add(op.len());
        if op_end > data.len() || op_end < operand.end {
            return;
        }
        rec.pieces.push(Piece {
            operand: operand.clone(),
            op: op.to_vec(),
            op_end,
            font: font.clone(),
            size: shown.size,
            line: shown.line.max(1),
            glyphs: shown.glyphs,
        });
    }

    fn show(&mut self, gs: &TextState, tm: &mut Matrix, s: &[u8], item: usize, shown: &mut Shown) {
        let Some(font) = gs.font.clone() else { return };
        let mut at = 0;
        let seen = self.record.as_mut().map(|r| &mut r.seen.entry(Rc::as_ptr(&font) as usize).or_insert_with(|| (font.clone(), HashMap::new())).1);
        let recording = seen.is_some();
        let mut seen = seen;
        font.glyphs(s, |g| {
            if recording {
                let code = s.get(at..at + g.len).unwrap_or(&[]);
                if let (Some(seen), Some(t)) = (seen.as_deref_mut(), &g.text) {
                    let mut cs = t.chars();
                    if let (Some(c), None) = (cs.next(), cs.next()) {
                        seen.entry(c).or_insert_with(|| code.to_vec());
                    }
                }
                shown.glyphs.push(PieceGlyph { text: g.text.clone(), item, from: at, to: at + g.len, width: g.width, gap: false });
                at += g.len;
            }
            let trm = Matrix([gs.size * gs.scale, 0.0, 0.0, gs.size, 0.0, gs.rise]).then(*tm).then(gs.ctm);
            let size = (trm.0[2].powi(2) + trm.0[3].powi(2)).sqrt();
            let tx = (g.width * gs.size + gs.char_space + if g.space { gs.word_space } else { 0.0 }) * gs.scale;
            let next = Matrix::translate(tx, 0.0).then(*tm);
            let end = Matrix([gs.size * gs.scale, 0.0, 0.0, gs.size, 0.0, gs.rise]).then(next).then(gs.ctm);
            let g_at = (trm.0[4], trm.0[5]);
            self.layout.glyph(g_at, (end.0[4], end.0[5]), (trm.0[0], trm.0[1]), size, g.text.as_deref());
            if recording && shown.line == 0 {
                shown.line = self.layout.lines.len() + 1;
                shown.size = if size.is_finite() { size } else { 0.0 };
            }
            *tm = next;
        });
    }
}

/// What one show operator drew, while the page is read for editing.
#[derive(Default)]
struct Shown {
    glyphs: Vec<PieceGlyph>,
    line: usize,
    size: f64,
}

/// A character as page text has it: white space and control characters are
/// a space, ligatures are spelled out, and soft hyphens are dropped.
pub fn spell(c: char, mut put: impl FnMut(char)) {
    match c {
        'ﬀ' => "ff".chars().for_each(put),
        'ﬁ' => "fi".chars().for_each(put),
        'ﬂ' => "fl".chars().for_each(put),
        'ﬃ' => "ffi".chars().for_each(put),
        'ﬄ' => "ffl".chars().for_each(put),
        '\u{AD}' => {}
        c if c.is_whitespace() || c.is_control() => put(' '),
        c => put(c),
    }
}

type Point = (f64, f64);

#[derive(Default)]
struct Layout {
    lines: Vec<String>,
    cur: String,
    /// Where the previous glyph ended, its baseline direction (a unit
    /// vector) and its size.
    last: Option<(Point, Point, f64)>,
    unmapped: usize,
    chars: usize,
}

impl Layout {
    /// A glyph from `at` to `end` (device space), whose baseline runs along
    /// `dir` (any length). Distances are measured along and across the
    /// baseline, so rotated and vertical-reading lines join like level ones.
    fn glyph(&mut self, at: (f64, f64), end: (f64, f64), dir: (f64, f64), size: f64, text: Option<&str>) {
        if self.chars >= MAX_PAGE_TEXT {
            return;
        }
        let size = if size.is_finite() && size > 0.0 { size } else { 1.0 };
        let len = (dir.0 * dir.0 + dir.1 * dir.1).sqrt();
        let dir = if len.is_finite() && len > 0.0 { (dir.0 / len, dir.1 / len) } else { (1.0, 0.0) };
        if let Some((pend, pdir, ps)) = self.last {
            let (dx, dy) = (at.0 - pend.0, at.1 - pend.1);
            let along = dx * pdir.0 + dy * pdir.1;
            let across = -dx * pdir.1 + dy * pdir.0;
            let turned = dir.0 * pdir.0 + dir.1 * pdir.1 < 0.9;
            if turned || across.abs() > 0.5 * size.min(ps) {
                self.break_line();
            } else if along > 0.2 * size && !self.cur.ends_with(' ') {
                self.cur.push(' ');
            }
        }
        self.last = Some((end, dir, size));
        match text {
            Some(t) => {
                for c in t.chars() {
                    spell(c, |c| {
                        if c != ' ' || !(self.cur.is_empty() || self.cur.ends_with(' ')) {
                            self.cur.push(c);
                        }
                    });
                    self.chars += 1;
                }
            }
            None => self.unmapped += 1,
        }
    }

    fn break_line(&mut self) {
        let line = self.cur.trim_end();
        if !line.is_empty() {
            self.lines.push(line.to_string());
        }
        self.cur.clear();
    }

    fn finish(mut self) -> PageText {
        self.break_line();
        PageText { lines: self.lines, unmapped: self.unmapped }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrices() {
        let m = Matrix::translate(10.0, 20.0).then(Matrix([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]));
        assert_eq!(m, Matrix([2.0, 0.0, 0.0, 2.0, 20.0, 40.0]));
        assert!(Matrix::of(&[]).is_none());
    }

    #[test]
    fn layout_joins_and_breaks() {
        let mut l = Layout::default();
        // "He" "llo" touching, then a gap, then "world", then a new line.
        let x = (1.0, 0.0);
        l.glyph((0.0, 700.0), (10.0, 700.0), x, 12.0, Some("He"));
        l.glyph((10.0, 700.0), (20.0, 700.0), x, 12.0, Some("llo"));
        l.glyph((25.0, 700.0), (40.0, 700.0), x, 12.0, Some("world"));
        l.glyph((0.0, 686.0), (5.0, 686.0), x, 12.0, Some("ﬁne\u{AD}"));
        l.glyph((5.0, 686.0), (6.0, 686.0), x, 12.0, None);
        l.glyph((6.0, 687.0), (9.0, 687.0), x, 12.0, Some("  x \t"));
        // Rotated a quarter turn: reads up the page, one line.
        let up = (0.0, 30.0);
        l.glyph((100.0, 100.0), (100.0, 120.0), up, 30.0, Some("Sec"));
        l.glyph((100.0, 120.0), (100.0, 150.0), up, 30.0, Some("ond"));
        l.glyph((100.0, 160.0), (100.0, 190.0), up, 30.0, Some("ary"));
        // Then a level line again.
        l.glyph((0.0, 50.0), (5.0, 50.0), x, 12.0, Some("end"));
        let t = l.finish();
        assert_eq!(t.lines, vec!["Hello world", "fine x", "Second ary", "end"]);
        assert_eq!(t.unmapped, 1);
    }
}
