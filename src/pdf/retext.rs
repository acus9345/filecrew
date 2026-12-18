//! Changing page text: `sub pgN 'old' 'new'`.
//!
//! A page draws its text with show operators (`Tj`, `TJ`, `'`, `"`), each a
//! string of character codes in the current font, placed by the operators
//! before it. An edit rewrites the operand of one show operator and nothing
//! else, so it is limited to what that can do without guessing:
//!
//! - `old` must be drawn by one operator. A viewer shows a line as one run of
//!   text, but the file may draw it as several pieces; a match that crosses
//!   pieces is refused, with the pieces named.
//! - Every character of `new` must have a code in that font. An embedded font
//!   usually holds only the characters the document uses, so the only ones
//!   allowed are those the page already shows in the font (a font that is not
//!   embedded has its whole encoding).
//! - Nothing is laid out again. Text after the change in the same piece
//!   moves; the rest of the page stays where it was.
//!
//! The page's content streams are joined, the operand is replaced, and the
//! result is written as one new stream that the page's `/Contents` points to.
//! The old streams stay in the file, as every incremental update leaves them.

use super::file::File;
use super::lex::{Obj, Val};
use super::pages::{self, Content, FontCache, Page, Piece, spell};
use super::update::Updates;
use crate::q;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::rc::Rc;

/// One `sub` op on a page.
pub struct Edit {
    /// The page, from 0.
    pub page: usize,
    /// The line it is limited to (`pg1.l4`), from 1.
    pub line: Option<usize>,
    pub old: String,
    pub new: String,
    /// `op 2 \`sub pg1 a b\``, for errors.
    pub ctx: String,
}

/// What a page must read as once the update is written.
pub struct Expect {
    pub page: usize,
    /// Each piece's text, without spaces.
    pub pieces: Vec<String>,
}

/// A character of a piece's text, and the glyphs (`g0..g1`) it comes from.
struct PChar {
    c: char,
    g0: usize,
    g1: usize,
}

/// Stands for a glyph with no text: it can't be part of a match.
const NO_TEXT: char = '\u{FFFF}';

/// The piece's text as `see` shows it: one space for any run of white space.
fn chars_of(p: &Piece) -> Vec<PChar> {
    let mut v: Vec<PChar> = Vec::new();
    for (i, g) in p.glyphs.iter().enumerate() {
        let Some(t) = &g.text else {
            v.push(PChar { c: NO_TEXT, g0: i, g1: i + 1 });
            continue;
        };
        for c in t.chars() {
            spell(c, |c| match v.last_mut() {
                Some(last) if c == ' ' && last.c == ' ' => last.g1 = i + 1,
                _ => v.push(PChar { c, g0: i, g1: i + 1 }),
            });
        }
    }
    v
}

fn text_of(t: &[PChar]) -> String {
    t.iter().map(|x| if x.c == NO_TEXT { '\u{FFFD}' } else { x.c }).collect()
}

fn squeeze(s: &str) -> String {
    s.chars().filter(|c| *c != ' ').collect()
}

/// `s` with each run of white space as one space, as page text has it.
fn one_space(s: &str) -> Vec<char> {
    let mut v: Vec<char> = Vec::new();
    for c in s.chars() {
        spell(c, |c| {
            if c != ' ' || v.last() != Some(&' ') {
                v.push(c);
            }
        });
    }
    v
}

enum Seg {
    Bytes(Vec<u8>),
    /// A `TJ` number.
    Gap(f64),
}

/// A string operand: literal when it is plain ASCII, else hex.
fn pdf_string(b: &[u8], out: &mut Vec<u8>) {
    if b.iter().all(|c| (0x20..0x7F).contains(c)) {
        out.push(b'(');
        for &c in b {
            if matches!(c, b'(' | b')' | b'\\') {
                out.push(b'\\');
            }
            out.push(c);
        }
        out.push(b')');
    } else {
        out.push(b'<');
        for c in b {
            out.extend_from_slice(format!("{c:02X}").as_bytes());
        }
        out.push(b'>');
    }
}

fn number(n: f64) -> String {
    let s = format!("{n:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Bytes `start..end` of the page's content data, to be replaced by `bytes`.
struct Cut {
    start: usize,
    end: usize,
    bytes: Vec<u8>,
}

struct Change {
    cut: Cut,
    /// How much wider the text is now, in points.
    wider: f64,
}

fn rewrite(c: &Content, p: &Piece, t: &[PChar], i: usize, j: usize, new: &str, page: usize) -> Result<Change> {
    let (ga, gb) = (t[i].g0, t[j - 1].g1);
    // A ligature that is only partly matched is replaced whole; the letters
    // of it that stay are written out again.
    let mut full: String = t[..i].iter().filter(|x| x.g1 > ga).map(|x| x.c).collect();
    full.push_str(new);
    full.extend(t[j..].iter().filter(|x| x.g0 < gb).map(|x| x.c));

    let seen = c.seen.get(&(Rc::as_ptr(&p.font) as usize)).map(|s| &s.1);
    // A space the font can't draw becomes a gap, as wide as the piece's own.
    let gap = p.glyphs.iter().find(|g| g.gap).map_or(-300.0, |g| -g.width * 1000.0);
    let mut segs: Vec<Seg> = Vec::new();
    let mut missing: Vec<char> = Vec::new();
    for ch in full.chars() {
        let code = seen.and_then(|s| s.get(&ch)).cloned().or_else(|| p.font.code_for(ch));
        match code {
            Some(b) => segs.push(Seg::Bytes(b)),
            None if ch == ' ' => segs.push(Seg::Gap(gap)),
            None => {
                if !missing.contains(&ch) {
                    missing.push(ch);
                }
            }
        }
    }
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().take(12).map(|c| format!("'{c}'")).collect();
        bail!(
            "the font of this text has no {} on pg{}; an embedded font holds only the characters the page already shows in it",
            list.join(", "),
            page + 1
        );
    }

    let width = |segs: &[Seg]| {
        let mut w = 0.0;
        for s in segs {
            match s {
                Seg::Bytes(b) => p.font.glyphs(b, |g| w += g.width),
                Seg::Gap(n) => w -= n / 1000.0,
            }
        }
        w
    };
    let old_width: f64 = p.glyphs[ga..gb].iter().map(|g| g.width).sum();
    let wider = (width(&segs) - old_width) * p.size;

    let (items, array): (Vec<&Obj>, bool) = match &p.operand.val {
        Val::Array(a) => (a.iter().collect(), true),
        _ => (vec![&p.operand], false),
    };
    let bytes_of = |g: &pages::PieceGlyph| -> Result<&[u8]> {
        match items.get(g.item).map(|o| &o.val) {
            Some(Val::Str(s)) if g.from <= g.to && g.to <= s.len() => Ok(s),
            _ => bail!("internal error: a glyph is outside its string"),
        }
    };
    let (first, last) = (&p.glyphs[ga], &p.glyphs[gb - 1]);
    let head = if first.gap { Vec::new() } else { bytes_of(first)?[..first.from].to_vec() };
    let tail = if last.gap { Vec::new() } else { bytes_of(last)?[last.to..].to_vec() };
    // Join neighbouring strings, so the new text is one string where it can be.
    let mut mid: Vec<Seg> = Vec::new();
    for s in std::iter::once(Seg::Bytes(head)).chain(segs).chain(std::iter::once(Seg::Bytes(tail))) {
        match (mid.last_mut(), s) {
            (_, Seg::Bytes(b)) if b.is_empty() => {}
            (Some(Seg::Bytes(a)), Seg::Bytes(b)) => a.extend_from_slice(&b),
            (_, s) => mid.push(s),
        }
    }
    let put = |out: &mut Vec<u8>, mid: &[Seg]| {
        for s in mid {
            if !matches!(out.last(), Some(b'[' | b' ') | None) {
                out.push(b' ');
            }
            match s {
                Seg::Bytes(b) => pdf_string(b, out),
                Seg::Gap(n) => out.extend_from_slice(number(*n).as_bytes()),
            }
        }
    };
    let verbatim = |out: &mut Vec<u8>, objs: &[&Obj]| -> Result<()> {
        for o in objs {
            let Some(raw) = c.data.get(o.start..o.end) else { bail!("internal error: an operand is outside the page's content") };
            if !matches!(out.last(), Some(b'[' | b' ') | None) {
                out.push(b' ');
            }
            out.extend_from_slice(raw);
        }
        Ok(())
    };
    let mut out = Vec::new();
    let end = if array {
        out.push(b'[');
        verbatim(&mut out, &items[..first.item])?;
        put(&mut out, &mid);
        verbatim(&mut out, &items[last.item + 1..])?;
        out.push(b']');
        p.operand.end
    } else if mid.iter().all(|s| matches!(s, Seg::Bytes(_))) && mid.len() <= 1 {
        match mid.first() {
            Some(Seg::Bytes(b)) => pdf_string(b, &mut out),
            _ => out.extend_from_slice(b"()"),
        }
        p.operand.end
    } else {
        // A single string can't hold a gap: the operator becomes `TJ`.
        match p.op.as_slice() {
            b"Tj" => {}
            b"'" => out.extend_from_slice(b"T* "),
            _ => bail!("a space can't be added here: this text's font has no space character, and it is drawn in a way that can't hold a gap"),
        }
        out.push(b'[');
        put(&mut out, &mid);
        out.extend_from_slice(b"] TJ");
        p.op_end
    };
    Ok(Change { cut: Cut { start: p.operand.start, end, bytes: out }, wider })
}

/// Where `e.old` is: (piece, first character, one past the last).
fn locate(c: &Content, texts: &[Vec<PChar>], e: &Edit) -> Result<(usize, usize, usize)> {
    let old = one_space(&e.old);
    if old.iter().all(|c| *c == ' ') {
        bail!("sub needs some text to look for");
    }
    let pg = e.page + 1;
    let on_line = |l: usize| e.line.is_none_or(|want| want == l);
    let mut hits: Vec<(usize, usize)> = Vec::new();
    for (pi, t) in texts.iter().enumerate() {
        if !on_line(c.pieces[pi].line) || t.len() < old.len() {
            continue;
        }
        for i in 0..=t.len() - old.len() {
            if t[i..i + old.len()].iter().map(|x| x.c).eq(old.iter().copied()) {
                hits.push((pi, i));
            }
        }
    }
    let shown: String = old.iter().collect();
    let shown = q(&shown, 60);
    if let [(pi, i)] = hits[..] {
        return Ok((pi, i, i + old.len()));
    }
    if !hits.is_empty() {
        let mut lines: Vec<usize> = hits.iter().map(|h| c.pieces[h.0].line).collect();
        lines.dedup();
        if let [l] = lines[..] {
            bail!("{shown} appears {} times on pg{pg} line {l}; include more of the text around it", hits.len());
        }
        let list: Vec<String> = lines.iter().take(8).map(usize::to_string).collect();
        bail!(
            "{shown} appears {} times on pg{pg} (lines {}{}); name the line, as in `sub pg{pg}.l{} ...`, or include more of the text around it",
            hits.len(),
            list.join(", "),
            if lines.len() > 8 { ", …" } else { "" },
            lines[0]
        );
    }
    // Not inside one piece. Say whether the page shows it at all, and how it is drawn.
    let wanted: String = old.iter().collect();
    let line = c.text.lines.iter().enumerate().find(|(l, text)| on_line(l + 1) && text.contains(wanted.trim()));
    let Some((l, _)) = line else {
        match e.line {
            Some(l) => bail!("no match for {shown} on pg{pg} line {l}"),
            None => bail!("no match for {shown} on pg{pg}"),
        }
    };
    let parts: Vec<String> = c.pieces.iter().zip(texts).filter(|(p, _)| p.line == l + 1).map(|(_, t)| text_of(t)).collect();
    if parts.is_empty() {
        bail!("{shown} is on pg{pg} line {}, but in artwork the page places (a form XObject), which filecrew doesn't edit", l + 1);
    }
    let list: Vec<String> = parts.iter().take(8).map(|s| q(s, 30)).collect();
    bail!(
        "{shown} is on pg{pg} line {}, but the file draws that line as {} pieces ({}{}); sub changes text inside one piece",
        l + 1,
        parts.len(),
        list.join(", "),
        if parts.len() > 8 { ", …" } else { "" }
    );
}

/// Plan every edit: new content streams go into `upd`. Returns one reply
/// line per edit (in order), notes, and what each edited page must read as.
pub fn apply(file: &File, pages: &[Page], edits: &[Edit], upd: &mut Updates) -> Result<(Vec<String>, Vec<Expect>)> {
    let mut by_page: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, e) in edits.iter().enumerate() {
        by_page.entry(e.page).or_default().push(i);
    }
    let mut lines = vec![String::new(); edits.len()];
    let mut expects = Vec::new();
    let mut moved = false;
    let mut fonts = FontCache::default();
    for (pi, which) in by_page {
        let page = &pages[pi];
        let c = pages::content(file, page, &mut fonts).with_context(|| format!("can't read pg{}", pi + 1))?;
        let texts: Vec<Vec<PChar>> = c.pieces.iter().map(chars_of).collect();
        let mut want: Vec<String> = texts.iter().map(|t| squeeze(&text_of(t))).collect();
        // (cut, the op that made it)
        let mut cuts: Vec<(Cut, usize)> = Vec::new();
        for &ei in &which {
            let e = &edits[ei];
            if e.new.chars().any(|c| c == '\n' || c == '\t') {
                bail!("{}: page text can't hold a tab or line break", e.ctx);
            }
            let (piece, i, j) = locate(&c, &texts, e).with_context(|| e.ctx.clone())?;
            let (p, t) = (&c.pieces[piece], &texts[piece]);
            let change = rewrite(&c, p, t, i, j, &e.new, pi).with_context(|| e.ctx.clone())?;
            if let Some((_, other)) = cuts.iter().find(|(k, _)| k.start < change.cut.end && change.cut.start < k.end) {
                bail!(
                    "ops {} and {} change the same piece of text on pg{}; put the change in one sub, or run them one at a time",
                    other + 1,
                    ei + 1,
                    pi + 1
                );
            }
            let new: String = one_space(&e.new).into_iter().collect();
            want[piece] = squeeze(&format!("{}{new}{}", text_of(&t[..i]), text_of(&t[j..])));
            let old: String = t[i..j].iter().map(|x| x.c).collect();
            let size = match change.wider {
                w if w >= 0.5 => {
                    moved = true;
                    format!(" ({} pt wider)", number((w * 10.0).round() / 10.0))
                }
                w if w <= -0.5 => format!(" ({} pt narrower)", number((-w * 10.0).round() / 10.0)),
                _ => String::new(),
            };
            lines[ei] = format!("~ pg{}.l{} {} -> {}{size}", pi + 1, p.line, q(&old, 40), q(&e.new, 40));
            cuts.push((change.cut, ei));
        }
        cuts.sort_by_key(|(k, _)| k.start);
        let mut data = Vec::with_capacity(c.data.len());
        let mut at = 0;
        for (k, _) in &cuts {
            data.extend_from_slice(&c.data[at..k.start]);
            data.extend_from_slice(&k.bytes);
            at = k.end;
        }
        data.extend_from_slice(&c.data[at..]);

        let Some(dict) = page.obj.dict() else { bail!("internal error: pg{} is not a dictionary", pi + 1) };
        let num = upd.alloc()?;
        let packed = deflate(&data)?;
        let mut obj = format!("{num} 0 obj\n<< /Length {} /Filter /FlateDecode >>\nstream\n", packed.len()).into_bytes();
        obj.extend_from_slice(&packed);
        obj.extend_from_slice(b"\nendstream\nendobj\n");
        upd.add_object(num, obj);
        // The space keeps the number apart from a key written as `/Contents[...]`.
        upd.set_key(page.obj.num, dict, "Contents", &format!(" {num} 0 R"));
        expects.push(Expect { page: pi, pieces: want });
    }
    if moved {
        lines.push("· longer text can run into what follows it on its line: nothing else on the page is moved".to_string());
    }
    Ok((lines, expects))
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data)?;
    Ok(e.finish()?)
}

/// Re-read the edited pages of the written file: every piece reads as planned.
pub fn verify(file: &File, pages: &[Page], expects: &[Expect]) -> Result<()> {
    let mut fonts = FontCache::default();
    for x in expects {
        let pg = x.page + 1;
        let Some(page) = pages.get(x.page) else { bail!("internal error: pg{pg} is gone after the update") };
        let c = pages::content(file, page, &mut fonts).with_context(|| format!("internal error: pg{pg} does not read after the update"))?;
        let got: Vec<String> = c.pieces.iter().map(|p| squeeze(&text_of(&chars_of(p)))).collect();
        if got != x.pieces {
            let at = got.iter().zip(&x.pieces).position(|(a, b)| a != b).unwrap_or(got.len().min(x.pieces.len()));
            bail!(
                "internal error: after the update pg{pg} reads {} where {} was planned",
                q(got.get(at).map_or("nothing", String::as_str), 40),
                q(x.pieces.get(at).map_or("nothing", String::as_str), 40)
            );
        }
    }
    Ok(())
}
