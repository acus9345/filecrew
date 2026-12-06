//! PDF text: reading strings (PDFDocEncoding, UTF-16) and writing values,
//! names and numbers as PDF syntax.

/// PDFDocEncoding for 0x18..=0x1F.
const PDFDOC_LOW: [char; 8] = ['\u{2D8}', '\u{2C7}', '\u{2C6}', '\u{2D9}', '\u{2DD}', '\u{2DB}', '\u{2DA}', '\u{2DC}'];
/// PDFDocEncoding for 0x80..=0x9F (U+FFFD where undefined).
const PDFDOC_HIGH: [char; 32] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{192}', '\u{2044}', '\u{2039}',
    '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}',
    '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{141}', '\u{152}', '\u{160}', '\u{178}', '\u{17D}', '\u{131}',
    '\u{142}', '\u{153}', '\u{161}', '\u{17E}', '\u{FFFD}',
];

/// A PDF text string as Rust text.
pub fn decode_text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        let units = rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]]));
        return char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect();
    }
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        let units = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]]));
        return char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect();
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    b.iter()
        .map(|&c| match c {
            0x18..=0x1F => PDFDOC_LOW[usize::from(c - 0x18)],
            0x7F | 0x9F | 0xAD => '\u{FFFD}',
            0x80..=0x9E => PDFDOC_HIGH[usize::from(c - 0x80)],
            0xA0 => '\u{20AC}',
            c => char::from(c),
        })
        .collect()
}

/// The PDFDocEncoding byte for `c` when it is one this module writes as itself.
fn pdfdoc_byte(c: char) -> Option<u8> {
    match u32::from(c) {
        v @ (0x09 | 0x0A | 0x0D | 0x20..=0x7E | 0xA1..=0xAC | 0xAE..=0xFF) => Some(v as u8),
        _ => None,
    }
}

/// `text` as a PDF string object: a literal string in PDFDocEncoding when
/// every character fits, else a hex string in UTF-16BE with a byte order mark.
pub fn string_syntax(text: &str) -> String {
    let bytes: Option<Vec<u8>> = text.chars().map(pdfdoc_byte).collect();
    match bytes {
        Some(b) => literal(&b),
        None => {
            let mut s = String::from("<FEFF");
            for u in text.encode_utf16() {
                s.push_str(&format!("{u:04X}"));
            }
            s.push('>');
            s
        }
    }
}

/// Bytes as a literal string; anything outside printable ASCII is escaped.
pub fn literal(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() + 2);
    s.push('(');
    for &c in b {
        match c {
            b'(' | b')' | b'\\' => {
                s.push('\\');
                s.push(char::from(c));
            }
            b'\r' => s.push_str("\\r"),
            b'\n' => s.push_str("\\n"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7E => s.push(char::from(c)),
            c => s.push_str(&format!("\\{c:03o}")),
        }
    }
    s.push(')');
    s
}

/// A name object: `/Yes`, with anything unusual escaped as `#xx`.
pub fn name_syntax(n: &[u8]) -> String {
    let mut s = String::from("/");
    for &c in n {
        let plain = (0x21..=0x7E).contains(&c)
            && !matches!(c, b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
        if plain {
            s.push(char::from(c));
        } else {
            s.push_str(&format!("#{c:02X}"));
        }
    }
    s
}

/// A name as text for messages.
pub fn name_text(n: &[u8]) -> String {
    // Names are UTF-8 by convention; anything else reads as PDFDocEncoding.
    match std::str::from_utf8(n) {
        Ok(t) => t.to_string(),
        Err(_) => decode_text(n),
    }
}

/// A number with at most three decimals, no trailing zeros.
pub fn num(v: f64) -> String {
    let mut s = format!("{v:.3}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".into() } else { s }
}

/// The WinAnsiEncoding (Windows-1252) byte for `c`.
pub fn winansi_byte(c: char) -> Option<u8> {
    let v = u32::from(c);
    match v {
        0x20..=0x7E | 0xA0..=0xFF => Some(v as u8),
        0x20AC => Some(0x80),
        0x201A => Some(0x82),
        0x192 => Some(0x83),
        0x201E => Some(0x84),
        0x2026 => Some(0x85),
        0x2020 => Some(0x86),
        0x2021 => Some(0x87),
        0x2C6 => Some(0x88),
        0x2030 => Some(0x89),
        0x160 => Some(0x8A),
        0x2039 => Some(0x8B),
        0x152 => Some(0x8C),
        0x17D => Some(0x8E),
        0x2018 => Some(0x91),
        0x2019 => Some(0x92),
        0x201C => Some(0x93),
        0x201D => Some(0x94),
        0x2022 => Some(0x95),
        0x2013 => Some(0x96),
        0x2014 => Some(0x97),
        0x2DC => Some(0x98),
        0x2122 => Some(0x99),
        0x161 => Some(0x9A),
        0x203A => Some(0x9B),
        0x153 => Some(0x9C),
        0x17E => Some(0x9E),
        0x178 => Some(0x9F),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip() {
        for s in ["Grace", "a (b) \\ c", "Zoë Ångström", "line\rbreak", "日本語 ✓", "emoji 😀", ""] {
            let syn = string_syntax(s);
            let parsed = crate::pdf::lex::parse_all(syn.as_bytes()).unwrap();
            assert_eq!(decode_text(parsed.string().unwrap()), s, "{syn}");
        }
    }

    #[test]
    fn picks_the_shorter_encoding_that_fits() {
        assert_eq!(string_syntax("Grace"), "(Grace)");
        assert_eq!(string_syntax("Zoë"), "(Zo\\353)");
        assert!(string_syntax("日本").starts_with("<FEFF"));
        // 0x80..=0x9F and 0xAD are not Latin-1 in PDFDocEncoding.
        assert!(string_syntax("€").starts_with("<FEFF"));
        assert!(string_syntax("a\u{AD}b").starts_with("<FEFF"));
    }

    #[test]
    fn decodes_the_three_encodings() {
        assert_eq!(decode_text(&[0xFE, 0xFF, 0, 0x41, 0xD8, 0x3D, 0xDE, 0x00]), "A😀");
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x41, 0]), "A");
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'h', b'i']), "hi");
        assert_eq!(decode_text(&[b'a', 0x80, 0xA0, 0xE9]), "a\u{2022}\u{20AC}é");
        // Odd trailing byte and lone surrogates don't panic.
        assert_eq!(decode_text(&[0xFE, 0xFF, 0, 0x41, 0]), "A");
        assert_eq!(decode_text(&[0xFE, 0xFF, 0xD8, 0x00]), "\u{FFFD}");
    }

    #[test]
    fn names_and_numbers() {
        assert_eq!(name_syntax(b"Yes"), "/Yes");
        assert_eq!(name_syntax(b"A B#"), "/A#20B#23");
        assert_eq!(num(12.0), "12");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(-0.0001), "0");
        assert_eq!(num(1.23456), "1.235");
    }

    #[test]
    fn winansi() {
        assert_eq!(winansi_byte('A'), Some(0x41));
        assert_eq!(winansi_byte('é'), Some(0xE9));
        assert_eq!(winansi_byte('€'), Some(0x80));
        assert_eq!(winansi_byte('日'), None);
        assert_eq!(winansi_byte('\n'), None);
    }
}
