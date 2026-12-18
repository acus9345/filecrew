//! Fonts, for reading page text: how a shown string splits into character
//! codes, what text each code stands for, and how wide each glyph is.
//!
//! Text comes from the font's `/ToUnicode` map when it has one; otherwise a
//! simple font's encoding (a standard one, plus `/Differences` glyph names),
//! or for a composite font a `UCS2`/`UTF16` CMap whose codes are the text,
//! or a CJK character collection whose CIDs have known characters (`cjk`).
//! A code with none of these is "unmapped": the caller leaves it out and
//! counts it. Widths only place the text, so a missing width is a guess.

use super::ap::builtin_width;
use super::cjk;
use super::content::for_each_op;
use super::file::File;
use super::lex::{Dict, Obj, Val};
use anyhow::Result;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Largest ToUnicode or encoding CMap read, decoded.
const MAX_CMAP: usize = 4 << 20;
/// Most `bfchar` entries plus `bfrange` and `/W` ranges kept for one font.
const MAX_ENTRIES: usize = 200_000;

pub struct Font {
    kind: Kind,
    to_unicode: Option<CMap>,
    /// Glyph-space units to text-space units (1/1000, or a Type 3 font's matrix).
    scale: f64,
    /// A one-byte font that is not embedded: the viewer brings its own copy,
    /// which has every character of the encoding, not only those the file uses.
    full: bool,
}

enum Kind {
    /// One byte per code: its text from the encoding, and its width.
    Simple { text: Vec<Option<String>>, widths: Vec<f64> },
    Composite {
        codespace: Vec<Space>,
        /// The codes are UTF-16 (a `UCS2` or `UTF16` CMap).
        unicode_codes: bool,
        default_width: f64,
        /// Sorted, non-overlapping `(first, last, width)` by CID.
        widths: Vec<(u32, u32, f64)>,
        /// A predefined CJK CMap (`ETen-B5-H`): codes to CIDs. Without one
        /// the code is the CID.
        encoding: Option<&'static cjk::Encoding>,
        /// The font's CJK character collection: what each CID stands for,
        /// for codes the `/ToUnicode` map (if any) doesn't cover.
        collection: Option<&'static cjk::Collection>,
    },
}

#[derive(Clone, Copy)]
struct Space {
    len: usize,
    lo: u32,
    hi: u32,
}

/// One glyph of a shown string.
pub struct Glyph {
    pub text: Option<String>,
    /// Width in text space for a 1-point font.
    pub width: f64,
    /// A single-byte code 32, which word spacing applies to.
    pub space: bool,
    /// Bytes of the string this glyph's code took.
    pub len: usize,
}

impl Font {
    /// The glyphs of the string `s` shown in this font.
    pub fn glyphs(&self, s: &[u8], mut each: impl FnMut(Glyph)) {
        match &self.kind {
            Kind::Simple { text, widths } => {
                for &b in s {
                    let i = usize::from(b);
                    let t = self.to_unicode.as_ref().and_then(|m| m.get(u32::from(b))).or_else(|| text[i].clone());
                    each(Glyph { text: t, width: widths[i] * self.scale, space: b == 32, len: 1 });
                }
            }
            Kind::Composite { codespace, unicode_codes, default_width, widths, encoding, collection } => {
                let mut i = 0;
                while i < s.len() {
                    let len = code_len(codespace, &s[i..]);
                    let code = s[i..i + len].iter().fold(0u32, |a, &b| a << 8 | u32::from(b));
                    i += len;
                    let cid = match encoding {
                        Some(e) => e.cid(len, code),
                        None => Some(code),
                    };
                    let t = self.to_unicode.as_ref().and_then(|m| m.get(code)).or_else(|| {
                        if *unicode_codes {
                            char::from_u32(code).filter(|c| !c.is_control()).map(String::from)
                        } else {
                            collection.zip(cid).and_then(|(c, cid)| c.text(cid))
                        }
                    });
                    let w = cid.and_then(|cid| lookup_width(widths, cid)).unwrap_or(*default_width);
                    each(Glyph { text: t, width: w * self.scale, space: len == 1 && code == 32, len });
                }
            }
        }
    }

    /// The code that shows `c`, for a font that has all of its encoding's
    /// characters. An embedded font may hold only the ones the file uses, so
    /// it gives none here.
    pub fn code_for(&self, c: char) -> Option<Vec<u8>> {
        let Kind::Simple { text, .. } = &self.kind else { return None };
        if !self.full {
            return None;
        }
        let mut buf = [0u8; 4];
        let want: &str = c.encode_utf8(&mut buf);
        (0..=255u8).find(|&b| {
            let t = self.to_unicode.as_ref().and_then(|m| m.get(u32::from(b)));
            t.as_deref().or(text[usize::from(b)].as_deref()) == Some(want)
        })
        .map(|b| vec![b])
    }

    /// Read the font dictionary `o` (a value from a `/Font` resource dictionary).
    pub fn load(file: &File, o: &Obj) -> Result<Font> {
        let r = file.resolve(o)?;
        let Some(fd) = r.obj().dict() else { anyhow::bail!("damaged PDF: a font is not a dictionary") };
        let subtype = fd.get("Subtype").and_then(Obj::name).unwrap_or(b"");
        let to_unicode = match fd.get("ToUnicode") {
            Some(t) => read_cmap(file, t).ok().filter(|m| !m.is_empty()),
            None => None,
        };
        if subtype == b"Type0" {
            return load_composite(file, fd, to_unicode);
        }
        let mut scale = 0.001;
        if subtype == b"Type3"
            && let Some(m) = fd.get("FontMatrix").map(|m| file.resolve(m)).transpose()?
            && let Some(a) = m.obj().array().and_then(|a| a.first()).and_then(Obj::num)
            && a.is_finite()
            && a != 0.0
        {
            scale = a;
        }
        let base = fd.get("BaseFont").and_then(Obj::name).map(|n| String::from_utf8_lossy(n).to_ascii_lowercase()).unwrap_or_default();
        let desc = match fd.get("FontDescriptor") {
            Some(d) => file.dict_of(d)?,
            None => None,
        };
        let desc = desc.as_ref().and_then(|r| r.obj().dict());
        let flags = desc.and_then(|d| d.get("Flags")).and_then(Obj::int).unwrap_or(0);
        let text = simple_encoding(file, fd, subtype, &base, flags)?;
        let widths = simple_widths(file, fd, desc, &base)?;
        let embedded = desc.is_some_and(|d| ["FontFile", "FontFile2", "FontFile3"].iter().any(|k| d.get(k).is_some()));
        let full = subtype != b"Type3" && !embedded;
        Ok(Font { kind: Kind::Simple { text, widths }, to_unicode, scale, full })
    }
}

fn code_len(codespace: &[Space], s: &[u8]) -> usize {
    for len in 1..=4.min(s.len()) {
        let code = s[..len].iter().fold(0u32, |a, &b| a << 8 | u32::from(b));
        if codespace.iter().any(|sp| sp.len == len && sp.lo <= code && code <= sp.hi) {
            return len;
        }
    }
    // No range matches: the shortest length any range has, as viewers do.
    codespace.iter().map(|sp| sp.len).min().unwrap_or(2).clamp(1, s.len())
}

fn lookup_width(widths: &[(u32, u32, f64)], cid: u32) -> Option<f64> {
    let i = widths.partition_point(|&(lo, _, _)| lo <= cid);
    let (_, hi, w) = *widths.get(i.checked_sub(1)?)?;
    (cid <= hi).then_some(w)
}

fn load_composite(file: &File, fd: &Dict, to_unicode: Option<CMap>) -> Result<Font> {
    let identity = vec![Space { len: 2, lo: 0, hi: 0xFFFF }];
    let (mut codespace, mut unicode_codes) = (identity.clone(), false);
    let (mut encoding, mut identity_codes) = (None, false);
    if let Some(e) = fd.get("Encoding") {
        let r = file.resolve(e)?;
        match &r.obj().val {
            Val::Name(n) => {
                let n = String::from_utf8_lossy(n);
                unicode_codes = n.contains("UCS2") || n.contains("UTF16");
                identity_codes = n.starts_with("Identity");
                encoding = cjk::encoding(n.as_bytes());
                if let Some(e) = encoding {
                    codespace = e.codespace.iter().map(|&(len, lo, hi)| Space { len, lo, hi }).collect();
                } else if !n.starts_with("Identity")
                    && !unicode_codes
                    && let Some(m) = &to_unicode
                    && !m.codespace.is_empty()
                {
                    codespace = m.codespace.clone();
                }
            }
            _ if r.stream => {
                if let Ok(m) = read_cmap(file, e)
                    && !m.codespace.is_empty()
                {
                    codespace = m.codespace;
                }
            }
            _ => {}
        }
    }
    let mut default_width = 1000.0;
    let mut widths = Vec::new();
    let mut collection = encoding.map(|e| e.collection());
    let desc = match fd.get("DescendantFonts") {
        Some(d) => Some(file.resolve(d)?),
        None => None,
    };
    let first = desc.as_ref().and_then(|d| d.obj().array()).and_then(|a| a.first());
    if let Some(cid) = first.map(|c| file.dict_of(c)).transpose()?.flatten()
        && let Some(cd) = cid.obj().dict()
    {
        if let Some(dw) = cd.get("DW").and_then(Obj::num) {
            default_width = dw;
        }
        if let Some(w) = cd.get("W") {
            widths = cid_widths(file, w)?;
        }
        // With Identity codes the CIDs are the font's own collection's.
        if identity_codes
            && let Some(info) = cd.get("CIDSystemInfo").map(|i| file.resolve(i)).transpose()?
            && let Some(ordering) = info.obj().dict().and_then(|d| d.get("Ordering")).and_then(Obj::string)
        {
            collection = cjk::collection(ordering);
        }
    }
    let kind = Kind::Composite { codespace, unicode_codes, default_width, widths, encoding, collection };
    Ok(Font { kind, to_unicode, scale: 0.001, full: false })
}

/// A CID font's `/W`: `c [w1 w2 ...]` and `first last w`.
fn cid_widths(file: &File, w: &Obj) -> Result<Vec<(u32, u32, f64)>> {
    let r = file.resolve(w)?;
    let Some(items) = r.obj().array() else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut i = 0;
    let to_u32 = |o: &Obj| o.int().and_then(|n| u32::try_from(n).ok());
    while i < items.len() && out.len() < MAX_ENTRIES {
        let Some(first) = to_u32(&items[i]) else { break };
        let next = items.get(i + 1).map(|o| file.resolve(o)).transpose()?;
        match next.as_ref().map(|n| n.obj()) {
            Some(n) if n.array().is_some() => {
                for (k, wv) in n.array().unwrap_or(&[]).iter().enumerate().take(MAX_ENTRIES) {
                    if let (Some(wv), Some(c)) = (wv.num(), u32::try_from(k).ok().and_then(|k| first.checked_add(k))) {
                        out.push((c, c, wv));
                    }
                }
                i += 2;
            }
            Some(n) => {
                let (Some(last), Some(wv)) = (to_u32(n), items.get(i + 2).and_then(Obj::num)) else { break };
                if last >= first {
                    out.push((first, last, wv));
                }
                i += 3;
            }
            None => break,
        }
    }
    out.sort_by_key(|&(lo, _, _)| lo);
    // Overlaps are a broken file; keep the first range that covers a CID.
    let mut clean: Vec<(u32, u32, f64)> = Vec::with_capacity(out.len());
    for (lo, hi, w) in out {
        match clean.last() {
            Some(&(_, phi, _)) if lo <= phi => {
                if hi > phi {
                    clean.push((phi + 1, hi, w));
                }
            }
            _ => clean.push((lo, hi, w)),
        }
    }
    Ok(clean)
}

fn simple_widths(file: &File, fd: &Dict, desc: Option<&Dict>, base: &str) -> Result<Vec<f64>> {
    let missing = desc.and_then(|d| d.get("MissingWidth")).and_then(Obj::num);
    let guess = |b: u8| builtin_width(base, b).unwrap_or(500.0);
    let explicit = match (fd.get("FirstChar").and_then(Obj::int), fd.get("Widths")) {
        (Some(first), Some(ws)) => {
            let ws = file.resolve(ws)?;
            ws.obj().array().map(|a| (first, a.iter().map(Obj::num).collect::<Vec<_>>()))
        }
        _ => None,
    };
    Ok((0..=255u8)
        .map(|b| match &explicit {
            Some((first, ws)) => {
                let w = (i64::from(b) - first).try_into().ok().and_then(|i: usize| ws.get(i).copied().flatten());
                w.or(missing).unwrap_or_else(|| guess(b))
            }
            None => guess(b),
        })
        .collect())
}

fn simple_encoding(file: &File, fd: &Dict, subtype: &[u8], base: &str, flags: i64) -> Result<Vec<Option<String>>> {
    let symbolic = flags & 4 != 0 && flags & 32 == 0;
    if base.contains("symbol") || base.contains("dingbats") {
        // Their own encodings hold Greek and pictographs; without a
        // ToUnicode map, only plain digits and punctuation are kept.
        return Ok((0..=255u8).map(|b| (b.is_ascii_digit() || b" .,()+-=/".contains(&b)).then(|| char::from(b).to_string())).collect());
    }
    let mut table = match subtype {
        b"TrueType" if symbolic => Base::Latin1,
        b"TrueType" => Base::WinAnsi,
        _ => Base::Standard,
    };
    let mut diffs: Option<Vec<Obj>> = None;
    if let Some(e) = fd.get("Encoding") {
        let r = file.resolve(e)?;
        match &r.obj().val {
            Val::Name(n) => table = Base::named(n).unwrap_or(table),
            Val::Dict(d) => {
                if let Some(n) = d.get("BaseEncoding").and_then(Obj::name) {
                    table = Base::named(n).unwrap_or(table);
                }
                if let Some(dv) = d.get("Differences") {
                    diffs = file.resolve(dv)?.obj().array().map(<[Obj]>::to_vec);
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<Option<String>> = (0..=255u8).map(|b| table.char(b).map(String::from)).collect();
    if let Some(diffs) = diffs {
        let mut code: Option<usize> = None;
        for d in diffs.iter().take(4096) {
            if let Some(n) = d.int() {
                code = usize::try_from(n).ok();
            } else if let Some(name) = d.name() {
                if let Some(c) = code.filter(|&c| c < 256) {
                    out[c] = glyph_text(&String::from_utf8_lossy(name));
                }
                code = code.map(|c| c + 1);
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Base {
    Standard,
    WinAnsi,
    MacRoman,
    /// Codes as Latin-1 (a symbolic TrueType font with no encoding).
    Latin1,
}

impl Base {
    fn named(n: &[u8]) -> Option<Base> {
        match n {
            b"WinAnsiEncoding" => Some(Base::WinAnsi),
            b"MacRomanEncoding" | b"MacExpertEncoding" => Some(Base::MacRoman),
            b"StandardEncoding" => Some(Base::Standard),
            _ => None,
        }
    }

    fn char(self, b: u8) -> Option<char> {
        match self {
            Base::WinAnsi => match b {
                0x20..=0x7E | 0xA0..=0xFF => Some(char::from(b)),
                0x80..=0x9F => WINANSI_HIGH.chars().nth(usize::from(b - 0x80)).filter(|&c| c != '\0'),
                _ => None,
            },
            Base::MacRoman => match b {
                0x20..=0x7E => Some(char::from(b)),
                0x80..=0xFF => MAC_ROMAN_HIGH.chars().nth(usize::from(b - 0x80)),
                _ => None,
            },
            Base::Latin1 => match b {
                0x20..=0x7E | 0xA0..=0xFF => Some(char::from(b)),
                _ => None,
            },
            Base::Standard => match b {
                0x27 => Some('\u{2019}'),
                0x60 => Some('\u{2018}'),
                0x20..=0x7E => Some(char::from(b)),
                _ => STANDARD_HIGH.iter().find(|&&(c, _)| c == b).map(|&(_, ch)| ch),
            },
        }
    }
}

/// Windows-1252 0x80..=0x9F; `\0` where undefined.
const WINANSI_HIGH: &str = "€\0‚ƒ„…†‡ˆ‰Š‹Œ\0Ž\0\0‘’“”•–—˜™š›œ\0žŸ";
/// Mac OS Roman 0x80..=0xFF.
const MAC_ROMAN_HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{A0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{F8FF}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
/// Adobe StandardEncoding above 0x7E.
const STANDARD_HIGH: &[(u8, char)] = &[
    (0xA1, '¡'), (0xA2, '¢'), (0xA3, '£'), (0xA4, '⁄'), (0xA5, '¥'), (0xA6, 'ƒ'), (0xA7, '§'), (0xA8, '¤'),
    (0xA9, '\''), (0xAA, '“'), (0xAB, '«'), (0xAC, '‹'), (0xAD, '›'), (0xAE, 'ﬁ'), (0xAF, 'ﬂ'), (0xB1, '–'),
    (0xB2, '†'), (0xB3, '‡'), (0xB4, '·'), (0xB6, '¶'), (0xB7, '•'), (0xB8, '‚'), (0xB9, '„'), (0xBA, '”'),
    (0xBB, '»'), (0xBC, '…'), (0xBD, '‰'), (0xBF, '¿'), (0xC1, '`'), (0xC2, '´'), (0xC3, 'ˆ'), (0xC4, '˜'),
    (0xC5, '¯'), (0xC6, '˘'), (0xC7, '˙'), (0xC8, '¨'), (0xCA, '˚'), (0xCB, '¸'), (0xCD, '˝'), (0xCE, '˛'),
    (0xCF, 'ˇ'), (0xD0, '—'), (0xE1, 'Æ'), (0xE3, 'ª'), (0xE8, 'Ł'), (0xE9, 'Ø'), (0xEA, 'Œ'), (0xEB, 'º'),
    (0xF1, 'æ'), (0xF5, 'ı'), (0xF8, 'ł'), (0xF9, 'ø'), (0xFA, 'œ'), (0xFB, 'ß'),
];

/// Glyph names for 0x20..=0x7E, then Latin-1 0xA1..=0xFF.
const ASCII_NAMES: &str = "space exclam quotedbl numbersign dollar percent ampersand quotesingle parenleft parenright asterisk plus comma hyphen period slash zero one two three four five six seven eight nine colon semicolon less equal greater question at";
const ASCII_NAMES_2: &str = "bracketleft backslash bracketright asciicircum underscore grave";
const ASCII_NAMES_3: &str = "braceleft bar braceright asciitilde";
const LATIN1_NAMES: &str = "exclamdown cent sterling currency yen brokenbar section dieresis copyright ordfeminine guillemotleft logicalnot sfthyphen registered macron degree plusminus twosuperior threesuperior acute mu paragraph periodcentered cedilla onesuperior ordmasculine guillemotright onequarter onehalf threequarters questiondown Agrave Aacute Acircumflex Atilde Adieresis Aring AE Ccedilla Egrave Eacute Ecircumflex Edieresis Igrave Iacute Icircumflex Idieresis Eth Ntilde Ograve Oacute Ocircumflex Otilde Odieresis multiply Oslash Ugrave Uacute Ucircumflex Udieresis Yacute Thorn germandbls agrave aacute acircumflex atilde adieresis aring ae ccedilla egrave eacute ecircumflex edieresis igrave iacute icircumflex idieresis eth ntilde ograve oacute ocircumflex otilde odieresis divide oslash ugrave uacute ucircumflex udieresis yacute thorn ydieresis";
const WINANSI_NAMES: &str = "Euro - quotesinglbase florin quotedblbase ellipsis dagger daggerdbl circumflex perthousand Scaron guilsinglleft OE - Zcaron - - quoteleft quoteright quotedblleft quotedblright bullet endash emdash tilde trademark scaron guilsinglright oe - zcaron Ydieresis";
const OTHER_NAMES: &[(&str, &str)] = &[
    ("fi", "fi"), ("fl", "fl"), ("ff", "ff"), ("ffi", "ffi"), ("ffl", "ffl"), ("minus", "−"), ("fraction", "⁄"),
    ("dotlessi", "ı"), ("Lslash", "Ł"), ("lslash", "ł"), ("hungarumlaut", "˝"), ("ogonek", "˛"), ("caron", "ˇ"),
    ("breve", "˘"), ("dotaccent", "˙"), ("ring", "˚"), ("Delta", "∆"), ("Omega", "Ω"), ("pi", "π"),
    ("summation", "∑"), ("product", "∏"), ("integral", "∫"), ("radical", "√"), ("infinity", "∞"),
    ("notequal", "≠"), ("lessequal", "≤"), ("greaterequal", "≥"), ("approxequal", "≈"), ("partialdiff", "∂"),
    ("lozenge", "◊"), ("arrowright", "→"), ("arrowleft", "←"), ("arrowup", "↑"), ("arrowdown", "↓"),
    ("nbspace", "\u{A0}"), ("nonbreakingspace", "\u{A0}"), ("checkmark", "✓"), ("periodcentered", "·"),
    ("quoteright", "’"), ("quoteleft", "‘"), ("square", "□"), ("filledbox", "■"), ("circle", "○"),
];

fn names() -> &'static HashMap<&'static str, String> {
    static NAMES: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut m = HashMap::new();
        for (i, n) in ASCII_NAMES.split(' ').enumerate() {
            m.insert(n, char::from(0x20 + i as u8).to_string());
        }
        for (i, n) in ASCII_NAMES_2.split(' ').enumerate() {
            m.insert(n, char::from(0x5B + i as u8).to_string());
        }
        for (i, n) in ASCII_NAMES_3.split(' ').enumerate() {
            m.insert(n, char::from(0x7B + i as u8).to_string());
        }
        for (i, n) in LATIN1_NAMES.split(' ').enumerate() {
            m.insert(n, char::from(0xA1 + i as u8).to_string());
        }
        for (n, c) in WINANSI_NAMES.split(' ').zip(WINANSI_HIGH.chars()) {
            if n != "-" {
                m.insert(n, c.to_string());
            }
        }
        for &(n, t) in OTHER_NAMES {
            m.insert(n, t.to_string());
        }
        m
    })
}

/// The text a glyph name stands for: a known name, `uniXXXX`, `uXXXX`, a
/// single letter, or ligatures and variants (`f_i`, `a.sc`) of those.
pub fn glyph_text(name: &str) -> Option<String> {
    let name = name.split('.').next().unwrap_or(name);
    if name.is_empty() {
        return None;
    }
    if name.contains('_') {
        return name.split('_').map(glyph_text).collect();
    }
    if let Some(t) = names().get(name) {
        return Some(t.clone());
    }
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
        return Some(name.to_string());
    }
    if let Some(hex) = name.strip_prefix("uni")
        && hex.len() >= 4
        && hex.len().is_multiple_of(4)
    {
        let units: Option<Vec<u16>> = hex.as_bytes().chunks(4).map(|c| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect();
        return units.map(|u| char::decode_utf16(u).map(|r| r.unwrap_or('\u{FFFD}')).collect());
    }
    if let Some(hex) = name.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    {
        return Some(c.to_string());
    }
    None
}

/// A CMap's code space and code-to-text entries.
#[derive(Default)]
pub struct CMap {
    codespace: Vec<Space>,
    chars: HashMap<u32, String>,
    /// Sorted by `lo`: `(lo, hi, dest)`.
    ranges: Vec<(u32, u32, Dest)>,
}

enum Dest {
    /// UTF-16 units of the first code's text; later codes add to the last unit.
    Start(Vec<u16>),
    List(Vec<String>),
}

impl CMap {
    fn is_empty(&self) -> bool {
        self.chars.is_empty() && self.ranges.is_empty()
    }

    fn get(&self, code: u32) -> Option<String> {
        if let Some(t) = self.chars.get(&code) {
            return Some(t.clone());
        }
        let i = self.ranges.partition_point(|r| r.0 <= code);
        let (lo, hi, dest) = self.ranges.get(i.checked_sub(1)?)?;
        if code > *hi {
            return None;
        }
        let off = code - lo;
        match dest {
            Dest::Start(units) => {
                let mut u = units.clone();
                let last = u.last_mut()?;
                *last = last.wrapping_add(u16::try_from(off).ok()?);
                Some(char::decode_utf16(u).map(|r| r.unwrap_or('\u{FFFD}')).collect())
            }
            Dest::List(l) => l.get(usize::try_from(off).ok()?).cloned(),
        }
    }
}

fn utf16_text(b: &[u8]) -> String {
    if b.len() % 2 == 1 {
        return b.iter().map(|&c| char::from(c)).collect();
    }
    let units = b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]]));
    char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

fn code_of(b: &[u8]) -> Option<(usize, u32)> {
    (1..=4).contains(&b.len()).then(|| (b.len(), b.iter().fold(0u32, |a, &c| a << 8 | u32::from(c))))
}

/// Read a CMap stream (`/ToUnicode`, or an embedded `/Encoding`).
fn read_cmap(file: &File, o: &Obj) -> Result<CMap> {
    let Some((_, ind)) = file.follow_ref(o)? else { anyhow::bail!("a CMap is not a stream") };
    let data = file.content_data(&ind, MAX_CMAP)?;
    Ok(parse_cmap(&data))
}

pub fn parse_cmap(data: &[u8]) -> CMap {
    let mut m = CMap::default();
    let mut count = 0usize;
    let _ = for_each_op(data, |op, args| {
        let str_of = |o: &Obj| match &o.val {
            Val::Str(s) => Some(s.clone()),
            _ => None,
        };
        match op {
            b"endcodespacerange" => {
                for pair in args.as_chunks::<2>().0 {
                    if let (Some(lo), Some(hi)) = (str_of(&pair[0]), str_of(&pair[1]))
                        && let (Some((len, lo)), Some((hl, hi))) = (code_of(&lo), code_of(&hi))
                        && len == hl
                    {
                        m.codespace.push(Space { len, lo, hi });
                    }
                }
            }
            b"endbfchar" => {
                for pair in args.as_chunks::<2>().0 {
                    count += 1;
                    if count > MAX_ENTRIES {
                        break;
                    }
                    let Some((_, code)) = str_of(&pair[0]).as_deref().and_then(code_of) else { continue };
                    let text = match &pair[1].val {
                        Val::Str(s) => utf16_text(s),
                        Val::Name(n) => match glyph_text(&String::from_utf8_lossy(n)) {
                            Some(t) => t,
                            None => continue,
                        },
                        _ => continue,
                    };
                    m.chars.insert(code, text);
                }
            }
            b"endbfrange" => {
                for tri in args.as_chunks::<3>().0 {
                    count += 1;
                    if count > MAX_ENTRIES {
                        break;
                    }
                    let (Some((_, lo)), Some((_, hi))) =
                        (str_of(&tri[0]).as_deref().and_then(code_of), str_of(&tri[1]).as_deref().and_then(code_of))
                    else {
                        continue;
                    };
                    if hi < lo {
                        continue;
                    }
                    let dest = match &tri[2].val {
                        Val::Str(s) if !s.is_empty() => {
                            if s.len() % 2 == 1 {
                                Dest::Start(s.iter().map(|&c| u16::from(c)).collect())
                            } else {
                                Dest::Start(s.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect())
                            }
                        }
                        Val::Array(items) => {
                            Dest::List(items.iter().take(MAX_ENTRIES).map(|o| str_of(o).map(|s| utf16_text(&s)).unwrap_or_default()).collect())
                        }
                        _ => continue,
                    };
                    m.ranges.push((lo, hi, dest));
                }
            }
            _ => {}
        }
        Ok(())
    });
    m.ranges.sort_by_key(|r| r.0);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_have_the_right_sizes() {
        assert_eq!(MAC_ROMAN_HIGH.chars().count(), 128);
        assert_eq!(WINANSI_HIGH.chars().count(), 32);
        assert_eq!(LATIN1_NAMES.split(' ').count(), 95);
        assert_eq!(WINANSI_NAMES.split(' ').count(), 32);
        assert_eq!(ASCII_NAMES.split(' ').count(), 0x41 - 0x20);
        assert_eq!(Base::MacRoman.char(0x8E), Some('é'));
        assert_eq!(Base::WinAnsi.char(0x93), Some('“'));
        assert_eq!(Base::WinAnsi.char(0x81), None);
        assert_eq!(Base::Standard.char(0x27), Some('’'));
    }

    #[test]
    fn glyph_names() {
        for (n, t) in [
            ("a", "a"), ("A", "A"), ("eacute", "é"), ("quotedblleft", "“"), ("f_i", "fi"), ("fi", "fi"),
            ("uni0041", "A"), ("uni00410042", "AB"), ("u1F600", "😀"), ("zero.oldstyle", "0"), ("bracketright", "]"),
            ("asciitilde", "~"), ("ydieresis", "ÿ"), ("Euro", "€"), ("space", " "),
        ] {
            assert_eq!(glyph_text(n).as_deref(), Some(t), "{n}");
        }
        assert_eq!(glyph_text("g123"), None);
        assert_eq!(glyph_text(".notdef"), None);
    }

    #[test]
    fn cmaps() {
        let m = parse_cmap(
            b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
              1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
              2 beginbfchar <0003> <0020> <0024> <00660069> endbfchar\n\
              2 beginbfrange <0010> <0012> <0041> <0020> <0021> [<0078> <D83DDE00>] endbfrange\n\
              endcmap CMapName currentdict /CMap defineresource pop end end",
        );
        assert_eq!(m.codespace.len(), 1);
        assert_eq!(m.get(3).as_deref(), Some(" "));
        assert_eq!(m.get(0x24).as_deref(), Some("fi"));
        assert_eq!(m.get(0x11).as_deref(), Some("B"));
        assert_eq!(m.get(0x12).as_deref(), Some("C"));
        assert_eq!(m.get(0x13), None);
        assert_eq!(m.get(0x21).as_deref(), Some("😀"));
        // Junk never panics.
        for junk in [&b"beginbfrange <01> endbfrange"[..], b"endbfchar endbfrange <ffffffffff> <00> <01>", b"\xff\xfe(((["] {
            let _ = parse_cmap(junk).get(1);
        }
    }

    #[test]
    fn code_lengths() {
        let cs = [Space { len: 1, lo: 0, hi: 0x80 }, Space { len: 2, lo: 0x8140, hi: 0x9FFC }];
        assert_eq!(code_len(&cs, b"\x41\x42"), 1);
        assert_eq!(code_len(&cs, b"\x81\x40"), 2);
        assert_eq!(code_len(&cs, b"\xff"), 1);
        assert_eq!(code_len(&[], b"\x01\x02\x03"), 2);
        assert_eq!(code_len(&[], b"\x01"), 1);
        let w = [(1, 1, 500.0), (5, 9, 250.0)];
        assert_eq!(lookup_width(&w, 1), Some(500.0));
        assert_eq!(lookup_width(&w, 7), Some(250.0));
        assert_eq!(lookup_width(&w, 3), None);
        assert_eq!(lookup_width(&w, 0), None);
    }
}
