//! Appearance streams for text and choice fields: a fresh, uncompressed form
//! XObject built from the field's `/DA`, its font and its border and
//! background. It is built only when the font can show the text exactly (a
//! plain, non-embedded font with a known encoding); otherwise the caller
//! drops the widget's `/AP` and sets `/NeedAppearances` so a viewer redraws it.

use super::file::File;
use super::lex::Obj;
use super::text::{name_syntax, num, winansi_byte};
use anyhow::Result;

/// A name's bytes with `#xx` escapes decoded, as the lexer reads names in `/DR`.
fn unhash(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |c: u8| char::from(c).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'#'
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// A parsed `/DA` default appearance string.
#[derive(Debug, Clone, PartialEq)]
pub struct Da {
    /// Colour operators, e.g. `0 0 0 rg`.
    pub color: String,
    pub font: Vec<u8>,
    /// Font size; 0 means auto.
    pub size: f64,
}

/// Accepts only colour operators and `Tf`; anything else (a `Tc`, a `Tr`...)
/// is a style this module would not reproduce.
pub fn parse_da(da: &[u8]) -> Option<Da> {
    let text = std::str::from_utf8(da).ok()?;
    let mut operands: Vec<&str> = Vec::new();
    let mut color = None;
    let mut font = None;
    for tok in text.split_ascii_whitespace() {
        let is_operand = tok.starts_with('/') || tok.parse::<f64>().is_ok();
        if is_operand {
            operands.push(tok);
            if operands.len() > 8 {
                return None;
            }
            continue;
        }
        let nums = |n: usize| -> Option<Vec<f64>> {
            if operands.len() != n {
                return None;
            }
            operands.iter().map(|o| o.parse::<f64>().ok().filter(|v| v.is_finite())).collect()
        };
        match tok {
            "g" => color = Some(format!("{} g", num(nums(1)?[0]))),
            "rg" => {
                let v = nums(3)?;
                color = Some(format!("{} {} {} rg", num(v[0]), num(v[1]), num(v[2])));
            }
            "k" => {
                let v = nums(4)?;
                color = Some(format!("{} {} {} {} k", num(v[0]), num(v[1]), num(v[2]), num(v[3])));
            }
            "Tf" => {
                if operands.len() != 2 || !operands[0].starts_with('/') {
                    return None;
                }
                let size: f64 = operands[1].parse().ok().filter(|s: &f64| s.is_finite() && (*s == 0.0 || (1.0..=1000.0).contains(s)))?;
                font = Some((unhash(&operands[0][1..]), size));
            }
            _ => return None,
        }
        operands.clear();
    }
    if !operands.is_empty() {
        return None;
    }
    let (font, size) = font?;
    Some(Da { color: color.unwrap_or_else(|| "0 g".into()), font, size })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Family {
    Helvetica,
    HelveticaBold,
    Times,
    Courier,
}

// Advance widths (1/1000 em) of the standard fonts for 0x20..=0x7E.
#[rustfmt::skip]
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
#[rustfmt::skip]
const HELVETICA_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];
#[rustfmt::skip]
const TIMES: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444,
    921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722,
    556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500,
    333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500,
    500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];

impl Family {
    fn width(self, b: u8) -> f64 {
        let table = match self {
            Family::Helvetica => &HELVETICA,
            Family::HelveticaBold => &HELVETICA_BOLD,
            Family::Times => &TIMES,
            Family::Courier => return 600.0,
        };
        match b {
            0x20..=0x7E => f64::from(table[usize::from(b - 0x20)]),
            // Latin-1 letters and symbols: an average glyph.
            _ => f64::from(table[usize::from(b'n' - 0x20)]),
        }
    }
}

#[derive(Debug, Clone)]
enum Metrics {
    Explicit { first: u32, widths: Vec<f64>, missing: f64 },
    Builtin(Family),
    Unknown,
}

#[derive(Debug, Clone)]
pub struct FontInfo {
    /// The name in `/DA` and in the new stream's resources.
    pub name: Vec<u8>,
    /// The font's value as PDF text (`5 0 R`, or the dictionary itself).
    pub res: Vec<u8>,
    metrics: Metrics,
    /// The encoding covers Windows-1252, not just ASCII.
    winansi: bool,
}

impl FontInfo {
    /// The font's bytes for `s`, or `None` if it can't show a character.
    pub fn encode(&self, s: &str) -> Option<Vec<u8>> {
        s.chars()
            .map(|c| match c {
                ' '..='~' => Some(c as u8),
                c if self.winansi => winansi_byte(c),
                _ => None,
            })
            .collect()
    }

    pub fn has_metrics(&self) -> bool {
        !matches!(self.metrics, Metrics::Unknown)
    }

    fn width(&self, b: u8) -> f64 {
        match &self.metrics {
            Metrics::Builtin(f) => f.width(b),
            Metrics::Explicit { first, widths, missing } => u32::from(b)
                .checked_sub(*first)
                .and_then(|i| widths.get(i as usize))
                .copied()
                .unwrap_or(*missing),
            Metrics::Unknown => 500.0,
        }
    }

    /// Width in points of `bytes` at `size`.
    pub fn text_width(&self, bytes: &[u8], size: f64) -> f64 {
        bytes.iter().map(|&b| self.width(b)).sum::<f64>() * size / 1000.0
    }
}

/// The width (glyph space, per 1000) of byte `b` in a standard font named
/// `base` (lower case), for reading page text; `None` for other fonts.
pub fn builtin_width(base: &str, b: u8) -> Option<f64> {
    let fam = if base.contains("courier") {
        Family::Courier
    } else if base.contains("helvetica") || base.contains("arial") {
        if base.contains("bold") { Family::HelveticaBold } else { Family::Helvetica }
    } else if base.contains("times") {
        Family::Times
    } else {
        return None;
    };
    Some(fam.width(b))
}

/// True for the font families whose built-in encoding and metrics are known.
fn standard_family(base: &str) -> bool {
    ["helvetica", "arial", "times", "courier"].iter().any(|f| base.contains(f))
}

/// The font `name` from the resource dictionary `dr` (`/DR`), if it is a
/// simple, non-embedded font whose encoding is understood. A font with
/// `/Differences`, a symbol font, or one with no `/Encoding` that isn't a
/// standard family is not drawn: the caller falls back to `/NeedAppearances`.
pub fn load_font(file: &File, dr: Option<&Obj>, name: &[u8]) -> Result<Option<FontInfo>> {
    let Some(dr) = dr else { return Ok(None) };
    let Some(dr) = file.dict_of(dr)? else { return Ok(None) };
    let Some(fonts) = dr.obj().dict().and_then(|d| d.get("Font")) else { return Ok(None) };
    let Some(fonts) = file.dict_of(fonts)? else { return Ok(None) };
    let Some(entry) = fonts.obj().dict().and_then(|d| d.entries.iter().find(|e| e.key == name)) else {
        return Ok(None);
    };
    let Some(font) = file.dict_of(&entry.val)? else { return Ok(None) };
    let Some(fd) = font.obj().dict() else { return Ok(None) };
    if !fd.get("Subtype").is_some_and(|s| matches!(s.name(), Some(b"Type1" | b"TrueType" | b"MMType1"))) {
        return Ok(None);
    }
    let desc = match fd.get("FontDescriptor") {
        Some(d) => file.dict_of(d)?,
        None => None,
    };
    let desc = desc.as_ref().and_then(|r| r.obj().dict());
    if let Some(d) = desc
        && (d.get("FontFile").is_some() || d.get("FontFile2").is_some() || d.get("FontFile3").is_some()) {
            return Ok(None);
        }
    let base = fd.get("BaseFont").and_then(Obj::name).map(|n| String::from_utf8_lossy(n).to_ascii_lowercase()).unwrap_or_default();
    if base.contains("symbol") || base.contains("dingbats") {
        return Ok(None);
    }
    let flags = desc.and_then(|d| d.get("Flags")).and_then(Obj::int).unwrap_or(0);
    let enc = match fd.get("Encoding") {
        Some(e) => Some(file.resolve(e)?),
        None => None,
    };
    let winansi = match enc.as_ref().map(|e| e.obj()) {
        // No encoding: the font's own, which is only known for the standard families.
        None => {
            if !standard_family(&base) || (flags & 4 != 0 && flags & 32 == 0) {
                return Ok(None);
            }
            false
        }
        Some(e) => match (e.name(), e.dict()) {
            (Some(b"WinAnsiEncoding"), _) => true,
            (Some(b"MacRomanEncoding" | b"StandardEncoding"), _) => false,
            (Some(_), _) => return Ok(None),
            (None, Some(d)) => {
                if d.get("Differences").is_some() {
                    return Ok(None);
                }
                match d.get("BaseEncoding").map(Obj::name) {
                    None => false,
                    Some(Some(b"WinAnsiEncoding")) => true,
                    Some(Some(b"MacRomanEncoding" | b"StandardEncoding")) => false,
                    Some(_) => return Ok(None),
                }
            }
            (None, None) => return Ok(None),
        },
    };
    let metrics = match explicit_widths(file, fd, desc.and_then(|d| d.get("MissingWidth")).and_then(Obj::num))? {
        Some(m) => m,
        None if base.contains("helvetica") || base.contains("arial") => {
            Metrics::Builtin(if base.contains("bold") { Family::HelveticaBold } else { Family::Helvetica })
        }
        None if base.contains("times") && !base.contains("bold") && !base.contains("italic") => Metrics::Builtin(Family::Times),
        None if base.contains("courier") => Metrics::Builtin(Family::Courier),
        None => Metrics::Unknown,
    };
    // The font's value as PDF text. Written out from the parsed value, not
    // sliced from the file, since it may sit in an object stream; strings come
    // out in hex, so a direct dictionary's binary strings survive.
    let mut res = Vec::new();
    super::lex::serialize(&entry.val, &mut res);
    Ok(Some(FontInfo { name: name.to_vec(), res, metrics, winansi }))
}

fn explicit_widths(file: &File, fd: &super::lex::Dict, missing: Option<f64>) -> Result<Option<Metrics>> {
    let (Some(first), Some(ws)) = (fd.get("FirstChar").and_then(Obj::int), fd.get("Widths")) else { return Ok(None) };
    let ws = file.resolve(ws)?;
    let (Some(arr), Ok(first)) = (ws.obj().array(), u32::try_from(first)) else { return Ok(None) };
    if arr.len() > 256 {
        return Ok(None);
    }
    let Some(widths) = arr.iter().map(Obj::num).collect::<Option<Vec<f64>>>() else { return Ok(None) };
    Ok(Some(Metrics::Explicit { first, widths, missing: missing.unwrap_or(0.0) }))
}

/// Everything a text appearance depends on besides the text.
#[derive(Debug, Clone)]
pub struct Style {
    pub w: f64,
    pub h: f64,
    pub da: Da,
    pub font: Option<FontInfo>,
    /// `/Q`: 0 left, 1 centred, 2 right.
    pub q: i64,
    /// Fill and stroke colour operators from `/MK`.
    pub bg: Option<String>,
    pub border: Option<(String, f64)>,
}

const PAD: f64 = 2.0;
/// Longest text an appearance is built for; longer is left to the viewer.
const MAX_TEXT: usize = 20_000;
/// Most options a list box appearance is built for.
const MAX_OPTIONS: usize = 10_000;

/// Greedy word wrap of `text` (font bytes, newline between paragraphs) to `avail` points.
fn wrap(font: &FontInfo, text: &[u8], size: f64, avail: f64) -> Vec<Vec<u8>> {
    let w = |b: u8| font.text_width(&[b], size);
    let space = w(b' ');
    let mut lines = Vec::new();
    for para in text.split(|&b| b == b'\n') {
        let mut line: Vec<u8> = Vec::new();
        let mut lw = 0.0;
        for word in para.split(|&b| b == b' ') {
            let ww = font.text_width(word, size);
            if !line.is_empty() && lw + space + ww <= avail {
                line.push(b' ');
                line.extend_from_slice(word);
                lw += space + ww;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // A word wider than the box is cut where it overflows.
            lw = 0.0;
            for &b in word {
                if !line.is_empty() && lw + w(b) > avail {
                    lines.push(std::mem::take(&mut line));
                    lw = 0.0;
                }
                line.push(b);
                lw += w(b);
            }
        }
        lines.push(line);
    }
    lines
}

fn push_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(super::text::literal(bytes).as_bytes());
}

/// The start of every appearance: marked content, background and border.
/// Returns the border width too, or `None` for a box too small to draw in.
fn frame(st: &Style) -> Option<(String, f64)> {
    let bw = st.border.as_ref().map_or(0.0, |b| b.1);
    if !(st.w.is_finite() && st.h.is_finite() && st.w >= 1.0 && st.h >= 1.0) || st.w - 2.0 * (bw + PAD) <= 0.0 {
        return None;
    }
    let mut out = String::from("/Tx BMC
q
");
    if let Some(bg) = &st.bg {
        out.push_str(&format!("{bg}
0 0 {} {} re f
", num(st.w), num(st.h)));
    }
    if let Some((stroke, w)) = &st.border {
        out.push_str(&format!(
            "{stroke}
{} w
{} {} {} {} re S
",
            num(*w),
            num(w / 2.0),
            num(w / 2.0),
            num(st.w - w),
            num(st.h - w)
        ));
    }
    Some((out, bw))
}

/// The content stream of a text appearance, or `None` if this module can't
/// draw `text` faithfully (the caller then drops the appearance).
pub fn text_content(st: &Style, text: &str, multiline: bool) -> Option<Vec<u8>> {
    let (head, bw) = frame(st)?;
    let inner_w = st.w - 2.0 * (bw + PAD);
    let out = head;
    let mut out = out.into_bytes();
    if !text.is_empty() {
        let font = st.font.as_ref()?;
        if text.len() > MAX_TEXT {
            return None;
        }
        let mut encoded: Vec<u8> = Vec::new();
        for (n, line) in text.replace("\r\n", "\n").replace('\r', "\n").split('\n').enumerate() {
            if n > 0 {
                encoded.push(b'\n');
            }
            encoded.extend(font.encode(line)?);
        }
        let size_fixed = st.da.size > 0.0;
        let single_height = (st.h - 2.0 * bw - 2.0) / 1.15;
        let mut size = if size_fixed { st.da.size } else if multiline { 12.0 } else { single_height.clamp(4.0, 12.0) };
        if (st.q != 0 || multiline || !size_fixed) && !font.has_metrics() {
            return None;
        }
        let lines: Vec<Vec<u8>> = if multiline {
            let fits = |s: f64, lines: &[Vec<u8>]| lines.len() as f64 * s * 1.15 <= st.h - 2.0 * (bw + PAD) + s * 0.35;
            let mut lines = wrap(font, &encoded, size, inner_w);
            if !size_fixed {
                while size > 4.0 && !fits(size, &lines) {
                    size -= 1.0;
                    lines = wrap(font, &encoded, size, inner_w);
                }
            }
            lines
        } else {
            if encoded.contains(&b'\n') {
                return None;
            }
            if !size_fixed && font.has_metrics() {
                let tw = font.text_width(&encoded, size);
                if tw > inner_w {
                    size = (size * inner_w / tw).max(4.0);
                }
            }
            vec![encoded]
        };
        out.extend_from_slice(
            format!(
                "{} {} {} {} re W n\nBT\n{}\n{} {} Tf\n",
                num(bw),
                num(bw),
                num(st.w - 2.0 * bw),
                num(st.h - 2.0 * bw),
                st.da.color,
                name_syntax(&font.name),
                num(size)
            )
            .as_bytes(),
        );
        let lh = size * 1.15;
        let mut y = if multiline { st.h - bw - PAD - 0.8 * size } else { (st.h - size * 0.7) / 2.0 };
        let (mut px, mut py) = (0.0, 0.0);
        for line in &lines {
            if y < bw - lh {
                break;
            }
            let tw = if st.q != 0 { font.text_width(line, size) } else { 0.0 };
            let x = match st.q {
                1 => ((st.w - tw) / 2.0).max(bw + PAD),
                2 => (st.w - bw - PAD - tw).max(bw + PAD),
                _ => bw + PAD,
            };
            out.extend_from_slice(format!("{} {} Td\n", num(x - px), num(y - py)).as_bytes());
            push_string(&mut out, line);
            out.extend_from_slice(b" Tj\n");
            (px, py) = (x, y);
            y -= lh;
        }
        out.extend_from_slice(b"ET\n");
    }
    out.extend_from_slice(b"Q\nEMC\n");
    Some(out)
}

/// The content stream of a list box: the options one to a line from `top`,
/// the selected ones highlighted. `None` if the font can't draw an option.
pub fn list_content(st: &Style, options: &[String], selected: &[usize], top: usize) -> Option<Vec<u8>> {
    let (head, bw) = frame(st)?;
    if options.len() > MAX_OPTIONS {
        return None;
    }
    let font = st.font.as_ref()?;
    let size = if st.da.size > 0.0 { st.da.size } else { 12.0 };
    let lh = size * 1.15;
    let shown: Vec<(usize, Vec<u8>)> = options
        .iter()
        .enumerate()
        .skip(top)
        .take(((st.h / lh).ceil() as usize).min(MAX_OPTIONS) + 1)
        .map(|(i, o)| font.encode(o).map(|b| (i, b)))
        .collect::<Option<_>>()?;
    let mut out = head;
    out.push_str(&format!("{} {} {} {} re W n
", num(bw), num(bw), num(st.w - 2.0 * bw), num(st.h - 2.0 * bw)));
    for (row, (i, _)) in shown.iter().enumerate() {
        if selected.contains(i) {
            let y = st.h - bw - (row + 1) as f64 * lh;
            out.push_str(&format!("0.6 0.756 0.854 rg {} {} {} {} re f
", num(bw), num(y), num(st.w - 2.0 * bw), num(lh)));
        }
    }
    out.push_str(&format!("BT
{}
{} {} Tf
", st.da.color, name_syntax(&font.name), num(size)));
    let (mut px, mut py) = (0.0, 0.0);
    let mut out = out.into_bytes();
    for (row, (_, bytes)) in shown.iter().enumerate() {
        let (x, y) = (bw + PAD, st.h - bw - row as f64 * lh - 0.85 * size);
        out.extend_from_slice(format!("{} {} Td
", num(x - px), num(y - py)).as_bytes());
        push_string(&mut out, bytes);
        out.extend_from_slice(b" Tj
");
        (px, py) = (x, y);
    }
    out.extend_from_slice(b"ET
Q
EMC
");
    Some(out)
}

/// A complete form XObject as an indirect object.
pub fn form_object(number: u32, w: f64, h: f64, font: Option<&FontInfo>, content: &[u8]) -> Vec<u8> {
    let mut out = format!("{number} 0 obj
<</Type/XObject/Subtype/Form/BBox[0 0 {} {}]", num(w), num(h)).into_bytes();
    match font {
        Some(f) => {
            out.extend_from_slice(format!("/Resources<</Font<<{} ", name_syntax(&f.name)).as_bytes());
            out.extend_from_slice(&f.res);
            out.extend_from_slice(b">>>>");
        }
        None => out.extend_from_slice(b"/Resources<<>>"),
    }
    out.extend_from_slice(format!("/Length {}>>
stream
", content.len()).as_bytes());
    out.extend_from_slice(content);
    out.extend_from_slice(b"endstream
endobj
");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helv() -> FontInfo {
        FontInfo { name: b"He".to_vec(), res: b"5 0 R".to_vec(), metrics: Metrics::Builtin(Family::Helvetica), winansi: true }
    }

    fn style(w: f64, h: f64, size: f64, q: i64) -> Style {
        Style {
            w,
            h,
            da: Da { color: "0 0 0 rg".into(), font: b"He".to_vec(), size },
            font: Some(helv()),
            q,
            bg: None,
            border: None,
        }
    }

    fn text(c: &[u8]) -> String {
        String::from_utf8_lossy(c).into_owned()
    }

    #[test]
    fn da_strings() {
        let d = parse_da(b"0 0 0 rg /He 8 Tf").unwrap();
        assert_eq!((d.color.as_str(), d.font.as_slice(), d.size), ("0 0 0 rg", &b"He"[..], 8.0));
        assert_eq!(parse_da(b"/Helv 0 Tf 0.5 g").unwrap().color, "0.5 g");
        assert_eq!(parse_da(b"/Helv 12 Tf").unwrap().color, "0 g");
        for bad in ["", "0 g", "/F 8 Tf 2 Tc", "/F Tf", "1 2 rg /F 8 Tf", "/F 8 Tf 3", "/F -1 Tf", "/F 9999 Tf", "/F 0.5 Tf"] {
            assert!(parse_da(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn widths_of_known_fonts() {
        let f = helv();
        assert_eq!(f.text_width(b"Hi", 10.0), (722.0 + 222.0) / 100.0);
        assert!(f.has_metrics());
        assert_eq!(f.encode("Zoë").unwrap(), vec![b'Z', b'o', 0xEB]);
        assert!(f.encode("日").is_none());
        let ascii_only = FontInfo { winansi: false, ..helv() };
        assert!(ascii_only.encode("Zoë").is_none());
    }

    #[test]
    fn single_line_left() {
        let c = text(&text_content(&style(100.0, 20.0, 8.0, 0), "Grace", false).unwrap());
        assert!(c.starts_with("/Tx BMC\nq\n"), "{c}");
        assert!(c.contains("0 0 0 rg\n/He 8 Tf\n"), "{c}");
        assert!(c.contains("2 7.2 Td\n(Grace) Tj\n"), "{c}");
        assert!(c.ends_with("ET\nQ\nEMC\n"), "{c}");
    }

    #[test]
    fn alignment_needs_metrics() {
        let c = text(&text_content(&style(100.0, 20.0, 10.0, 2), "ab", false).unwrap());
        // right edge minus pad minus width of "ab" (556+556)/100
        assert!(c.contains("86.88 6.5 Td"), "{c}");
        let mut st = style(100.0, 20.0, 10.0, 1);
        st.font.as_mut().unwrap().metrics = Metrics::Unknown;
        assert!(text_content(&st, "ab", false).is_none());
        st.q = 0;
        assert!(text_content(&st, "ab", false).is_some(), "left aligned, fixed size needs no widths");
    }

    #[test]
    fn auto_size_shrinks_to_fit() {
        let c = text(&text_content(&style(40.0, 20.0, 0.0, 0), "Some long text here", false).unwrap());
        let size: f64 = c.split("/He ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
        assert!((4.0..12.0).contains(&size), "{c}");
    }

    #[test]
    fn multiline_wraps_and_stops_at_the_box() {
        let c = text(&text_content(&style(60.0, 40.0, 10.0, 0), "one two three four five six seven", true).unwrap());
        assert!(c.matches(" Tj").count() >= 3, "{c}");
        let tall = "word ".repeat(500);
        let c = text(&text_content(&style(60.0, 40.0, 10.0, 0), &tall, true).unwrap());
        assert!(c.matches(" Tj").count() <= 5, "lines below the box are not drawn: {c}");
    }

    #[test]
    fn unsupported_text_is_none() {
        assert!(text_content(&style(100.0, 20.0, 8.0, 0), "日本", false).is_none());
        assert!(text_content(&style(100.0, 20.0, 8.0, 0), "a\nb", false).is_none());
        assert!(text_content(&style(0.5, 20.0, 8.0, 0), "a", false).is_none());
        assert!(text_content(&style(f64::NAN, 20.0, 8.0, 0), "a", false).is_none());
        // Empty text needs no font at all.
        let mut st = style(100.0, 20.0, 8.0, 0);
        st.font = None;
        assert!(text_content(&st, "", false).is_some());
        assert!(text_content(&st, "x", false).is_none());
    }

    #[test]
    fn list_box_rows_and_selection() {
        let opts: Vec<String> = ["Norway", "Sweden", "Denmark", "Finland"].iter().map(|s| s.to_string()).collect();
        let c = text(&list_content(&style(100.0, 40.0, 10.0, 0), &opts, &[1], 0).unwrap());
        // 11.5 pt rows from the top: the highlight is the second row.
        assert!(c.contains("0.6 0.756 0.854 rg 0 17 100 11.5 re f"), "{c}");
        assert!(c.contains("2 31.5 Td
(Norway) Tj
0 -11.5 Td
(Sweden) Tj"), "{c}");
        assert!(c.contains("(Denmark) Tj"), "{c}");
        // Rows from `top` on.
        let c = text(&list_content(&style(100.0, 40.0, 10.0, 0), &opts, &[3], 2).unwrap());
        assert!(c.contains("(Denmark) Tj") && !c.contains("(Norway)"), "{c}");
        assert!(c.contains("0.6 0.756 0.854 rg 0 17 100 11.5 re f"), "the selected row is the second shown: {c}");
        // Auto size is 12 pt; an option the font can't draw means no appearance.
        let c = text(&list_content(&style(100.0, 40.0, 0.0, 0), &opts, &[], 0).unwrap());
        assert!(c.contains("/He 12 Tf"), "{c}");
        assert!(list_content(&style(100.0, 40.0, 10.0, 0), &["日本".to_string()], &[], 0).is_none());
        let mut st = style(100.0, 40.0, 10.0, 0);
        st.font = None;
        assert!(list_content(&st, &opts, &[], 0).is_none());
    }

    #[test]
    fn border_and_background_are_redrawn() {
        let mut st = style(100.0, 20.0, 8.0, 0);
        st.bg = Some("1 1 0.8 rg".into());
        st.border = Some(("0 G".into(), 1.0));
        let c = text(&text_content(&st, "x", false).unwrap());
        assert!(c.contains("1 1 0.8 rg\n0 0 100 20 re f\n0 G\n1 w\n0.5 0.5 99 19 re S\n"), "{c}");
    }

    #[test]
    fn form_object_has_exact_length() {
        let content = b"/Tx BMC\nEMC\n";
        let o = form_object(46, 100.0, 20.5, Some(&helv()), content);
        let s = text(&o);
        assert!(s.starts_with("46 0 obj\n<</Type/XObject/Subtype/Form/BBox[0 0 100 20.5]/Resources<</Font<</He 5 0 R>>>>/Length 12>>\nstream\n"), "{s}");
        assert!(s.ends_with("EMC\nendstream\nendobj\n"));
    }
}
