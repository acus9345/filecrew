//! PDF object lexer. Every value remembers the byte span it was read from, so
//! an edit can splice new text over exactly that span and leave every other
//! byte of the file alone.
//!
//! The input is hostile: all reads are bounds-checked, nesting is limited,
//! each indirect object may hold at most [`MAX_NODES`] values, and numbers are
//! range-checked. Nothing here panics or allocates by a size the file claims.

use anyhow::{Result, bail};
use std::collections::{HashMap, HashSet};

/// Deepest nesting of `[` and `<<` accepted.
const MAX_DEPTH: usize = 48;
/// Most values one parse may create (an array of a million numbers is still
/// bounded; the file would need a million tokens to get there).
const MAX_NODES: usize = 1_000_000;

#[derive(Debug, Clone)]
pub struct Obj {
    pub start: usize,
    pub end: usize,
    pub val: Val,
}

#[derive(Debug, Clone)]
pub enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(Vec<u8>),
    /// A literal or hex string, decoded to its bytes.
    Str(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32, u16),
}

#[derive(Debug, Clone, Default)]
pub struct Dict {
    pub entries: Vec<Entry>,
    /// Offset of the closing `>>`: a new key goes in right before it.
    pub close: usize,
    /// Later copies of a key that repeats with the same value (Edge writes
    /// `/FT/Btn ... /FT/Btn`). They are left out of `entries`; an edit to
    /// that key deletes them, so no stale copy is left behind.
    pub dups: Vec<Entry>,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub key: Vec<u8>,
    /// Offset of the `/` that starts the key.
    pub key_start: usize,
    pub val: Obj,
}

impl Dict {
    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key.as_bytes())
    }
    pub fn get(&self, key: &str) -> Option<&Obj> {
        self.entry(key).map(|e| &e.val)
    }
}

impl Obj {
    pub fn int(&self) -> Option<i64> {
        match self.val {
            Val::Int(i) => Some(i),
            _ => None,
        }
    }
    pub fn num(&self) -> Option<f64> {
        match self.val {
            Val::Int(i) => Some(i as f64),
            Val::Real(r) => Some(r),
            _ => None,
        }
    }
    pub fn name(&self) -> Option<&[u8]> {
        match &self.val {
            Val::Name(n) => Some(n),
            _ => None,
        }
    }
    pub fn string(&self) -> Option<&[u8]> {
        match &self.val {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn dict(&self) -> Option<&Dict> {
        match &self.val {
            Val::Dict(d) => Some(d),
            _ => None,
        }
    }
    pub fn array(&self) -> Option<&[Obj]> {
        match &self.val {
            Val::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn reference(&self) -> Option<u32> {
        match self.val {
            Val::Ref(n, _) => Some(n),
            _ => None,
        }
    }
    pub fn is_true(&self) -> bool {
        matches!(self.val, Val::Bool(true))
    }
}

pub fn is_ws(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delim(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

pub fn is_regular(b: u8) -> bool {
    !is_ws(b) && !is_delim(b)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub struct Lexer<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
    nodes: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(buf: &'a [u8], pos: usize) -> Lexer<'a> {
        Lexer { buf, pos, nodes: 0 }
    }

    pub fn peek(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }

    /// Skip whitespace and `%` comments.
    pub fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if is_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                while let Some(c) = self.peek() {
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    /// After whitespace: consume `kw` if it is next and ends there.
    pub fn keyword(&mut self, kw: &str) -> bool {
        self.skip_ws();
        let kw = kw.as_bytes();
        let end = self.pos.saturating_add(kw.len());
        if self.buf.get(self.pos..end) == Some(kw) && self.buf.get(end).is_none_or(|&b| !is_regular(b)) {
            self.pos = end;
            return true;
        }
        false
    }

    /// After whitespace: an unsigned decimal integer of at most `max_digits` digits.
    pub fn uint(&mut self, max_digits: usize) -> Result<u64> {
        self.skip_ws();
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
            if self.pos - start > max_digits {
                bail!("number at byte {start} is too long");
            }
        }
        if self.pos == start {
            bail!("expected a number at byte {start}");
        }
        let mut n: u64 = 0;
        for &b in &self.buf[start..self.pos] {
            n = n * 10 + u64::from(b - b'0');
        }
        Ok(n)
    }

    pub fn parse(&mut self) -> Result<Obj> {
        self.nodes = 0;
        self.value(0)
    }

    fn value(&mut self, depth: usize) -> Result<Obj> {
        if depth > MAX_DEPTH {
            bail!("objects nested more than {MAX_DEPTH} deep");
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            bail!("object has more than {MAX_NODES} values");
        }
        self.skip_ws();
        let start = self.pos;
        let Some(b) = self.peek() else { bail!("unexpected end of file") };
        let val = match b {
            b'<' if self.buf.get(self.pos + 1) == Some(&b'<') => self.dict(depth)?,
            b'<' => Val::Str(self.hex_string()?),
            b'(' => Val::Str(self.literal_string()?),
            b'/' => Val::Name(self.name()?),
            b'[' => self.array(depth)?,
            b'0'..=b'9' | b'+' | b'-' | b'.' => self.number()?,
            _ => self.word(start)?,
        };
        Ok(Obj { start, end: self.pos, val })
    }

    fn word(&mut self, start: usize) -> Result<Val> {
        while self.peek().is_some_and(is_regular) {
            self.pos += 1;
        }
        match &self.buf[start..self.pos] {
            b"true" => Ok(Val::Bool(true)),
            b"false" => Ok(Val::Bool(false)),
            b"null" => Ok(Val::Null),
            _ => bail!("unexpected token at byte {start}"),
        }
    }

    fn name(&mut self) -> Result<Vec<u8>> {
        self.pos += 1; // the '/'
        let mut out = Vec::new();
        while let Some(b) = self.peek() {
            if !is_regular(b) {
                break;
            }
            self.pos += 1;
            if b == b'#' {
                let hi = self.buf.get(self.pos).copied().and_then(hex_val);
                let lo = self.buf.get(self.pos + 1).copied().and_then(hex_val);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(h * 16 + l);
                    self.pos += 2;
                    continue;
                }
            }
            out.push(b);
        }
        Ok(out)
    }

    fn hex_string(&mut self) -> Result<Vec<u8>> {
        let start = self.pos;
        self.pos += 1;
        let mut out = Vec::new();
        let mut half: Option<u8> = None;
        loop {
            let Some(b) = self.peek() else { bail!("unterminated hex string at byte {start}") };
            self.pos += 1;
            if b == b'>' {
                break;
            }
            if is_ws(b) {
                continue;
            }
            let Some(v) = hex_val(b) else { bail!("bad hex string at byte {start}") };
            match half.take() {
                Some(h) => out.push(h * 16 + v),
                None => half = Some(v),
            }
        }
        if let Some(h) = half {
            out.push(h * 16);
        }
        Ok(out)
    }

    fn literal_string(&mut self) -> Result<Vec<u8>> {
        let start = self.pos;
        self.pos += 1;
        let mut out = Vec::new();
        let mut depth = 1usize;
        loop {
            let Some(b) = self.peek() else { bail!("unterminated string at byte {start}") };
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b);
                }
                b'\r' => {
                    // A bare CR or CRLF inside a string reads as one LF.
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                b'\\' => {
                    let Some(e) = self.peek() else { bail!("unterminated string at byte {start}") };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                _ => out.push(b),
            }
        }
        Ok(out)
    }

    fn array(&mut self, depth: usize) -> Result<Val> {
        let start = self.pos;
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => bail!("unterminated array at byte {start}"),
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => items.push(self.value(depth + 1)?),
            }
        }
        Ok(Val::Array(items))
    }

    fn dict(&mut self, depth: usize) -> Result<Val> {
        let start = self.pos;
        self.pos += 2;
        let mut entries: Vec<Entry> = Vec::new();
        let close;
        loop {
            self.skip_ws();
            match self.peek() {
                None => bail!("unterminated dictionary at byte {start}"),
                Some(b'>') if self.buf.get(self.pos + 1) == Some(&b'>') => {
                    close = self.pos;
                    self.pos += 2;
                    break;
                }
                Some(b'/') => {
                    let key_start = self.pos;
                    let key = self.name()?;
                    let val = self.value(depth + 1)?;
                    entries.push(Entry { key, key_start, val });
                }
                Some(_) => bail!("expected a key in the dictionary at byte {}", self.pos),
            }
        }
        let mut seen = HashSet::new();
        let mut dups = Vec::new();
        if entries.iter().any(|e| !seen.insert(e.key.as_slice())) {
            let mut kept: Vec<Entry> = Vec::with_capacity(entries.len());
            let mut at: HashMap<Vec<u8>, usize> = HashMap::new();
            for e in entries {
                match at.get(&e.key).map(|&i| &kept[i]) {
                    None => {
                        at.insert(e.key.clone(), kept.len());
                        kept.push(e);
                    }
                    Some(k) => {
                        let (mut a, mut b) = (Vec::new(), Vec::new());
                        serialize(&k.val, &mut a);
                        serialize(&e.val, &mut b);
                        if a != b {
                            bail!("dictionary at byte {start} repeats the key /{} with different values", String::from_utf8_lossy(&e.key));
                        }
                        dups.push(e);
                    }
                }
            }
            entries = kept;
        }
        Ok(Val::Dict(Dict { entries, close, dups }))
    }

    fn number(&mut self) -> Result<Val> {
        let start = self.pos;
        while self.peek().is_some_and(is_regular) {
            self.pos += 1;
        }
        let tok = &self.buf[start..self.pos];
        let text = std::str::from_utf8(tok).ok();
        let bad = || anyhow::anyhow!("bad number at byte {start}");
        if tok.contains(&b'.') {
            let r: f64 = text.and_then(|t| t.parse().ok()).ok_or_else(bad)?;
            if !r.is_finite() {
                return Err(bad());
            }
            return Ok(Val::Real(r));
        }
        let i: i64 = text.and_then(|t| t.parse().ok()).ok_or_else(bad)?;
        // `12 0 R`: an unsigned integer, another one, then R.
        if tok.iter().all(u8::is_ascii_digit) && tok.len() <= 10 {
            let save = self.pos;
            if let Some(r) = self.try_ref(i) {
                return Ok(r);
            }
            self.pos = save;
        }
        Ok(Val::Int(i))
    }

    fn try_ref(&mut self, num: i64) -> Option<Val> {
        let num = u32::try_from(num).ok()?;
        self.skip_ws();
        let gs = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
            if self.pos - gs > 5 {
                return None;
            }
        }
        if self.pos == gs {
            return None;
        }
        let generation: u16 = std::str::from_utf8(&self.buf[gs..self.pos]).ok()?.parse().ok()?;
        self.skip_ws();
        if self.peek() != Some(b'R') || self.buf.get(self.pos + 1).is_some_and(|&b| is_regular(b)) {
            return None;
        }
        self.pos += 1;
        Some(Val::Ref(num, generation))
    }
}

/// `o` written out as PDF text. For a value that came from an object stream,
/// whose spans don't point into the file, or whenever its original bytes are
/// not at hand. Strings are written in hex, so binary content survives.
pub fn serialize(o: &Obj, out: &mut Vec<u8>) {
    match &o.val {
        Val::Null => out.extend_from_slice(b"null"),
        Val::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Val::Int(i) => out.extend_from_slice(i.to_string().as_bytes()),
        Val::Real(r) => out.extend_from_slice(r.to_string().as_bytes()),
        Val::Name(n) => out.extend_from_slice(&name_bytes(n)),
        Val::Str(s) => {
            out.push(b'<');
            for b in s {
                out.extend_from_slice(format!("{b:02X}").as_bytes());
            }
            out.push(b'>');
        }
        Val::Array(items) => {
            out.push(b'[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                serialize(it, out);
            }
            out.push(b']');
        }
        Val::Dict(d) => {
            out.extend_from_slice(b"<<");
            for e in &d.entries {
                out.extend_from_slice(&name_bytes(&e.key));
                out.push(b' ');
                serialize(&e.val, out);
                out.push(b' ');
            }
            out.extend_from_slice(b">>");
        }
        Val::Ref(n, g) => out.extend_from_slice(format!("{n} {g} R").as_bytes()),
    }
}

fn name_bytes(n: &[u8]) -> Vec<u8> {
    let mut out = vec![b'/'];
    for &b in n {
        if is_regular(b) && b != b'#' && (0x21..=0x7E).contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(format!("#{b:02X}").as_bytes());
        }
    }
    out
}

/// Parse one value from the start of `buf` (tests and DA strings).
#[cfg(test)]
pub fn parse_all(buf: &[u8]) -> Result<Obj> {
    Lexer::new(buf, 0).parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_and_spans() {
        let o = parse_all(b" 42 ").unwrap();
        assert_eq!((o.start, o.end), (1, 3));
        assert_eq!(o.int(), Some(42));
        assert!(matches!(parse_all(b"-1.5").unwrap().val, Val::Real(r) if r == -1.5));
        assert!(matches!(parse_all(b"+7").unwrap().val, Val::Int(7)));
        assert!(matches!(parse_all(b"12 0 R").unwrap().val, Val::Ref(12, 0)));
        assert!(matches!(parse_all(b"12 0 Rx").unwrap().val, Val::Int(12)));
        assert!(matches!(parse_all(b"true").unwrap().val, Val::Bool(true)));
        assert!(matches!(parse_all(b"null").unwrap().val, Val::Null));
    }

    #[test]
    fn strings_decode() {
        let s = |b: &[u8]| parse_all(b).unwrap().string().unwrap().to_vec();
        assert_eq!(s(b"(a\\(b\\)c (nested) \\101\\n)"), b"a(b)c (nested) A\n");
        assert_eq!(s(b"(line\\\nnext)"), b"linenext");
        assert_eq!(s(b"<FEFF 0041>"), vec![0xFE, 0xFF, 0x00, 0x41]);
        assert_eq!(s(b"<4>"), vec![0x40]);
        assert!(parse_all(b"(open").is_err());
        assert!(parse_all(b"<zz>").is_err());
    }

    #[test]
    fn names_decode() {
        assert_eq!(parse_all(b"/A#20B").unwrap().name().unwrap(), b"A B");
        assert_eq!(parse_all(b"/A#zz").unwrap().name().unwrap(), b"A#zz");
    }

    #[test]
    fn dict_remembers_spans() {
        let src = b"<</A 1/B [1 2 0 R]/C<</D (x)>> >>";
        let o = parse_all(src).unwrap();
        let d = o.dict().unwrap();
        assert_eq!(d.entries.len(), 3);
        assert_eq!(&src[d.close..], b">>");
        let b = d.entry("B").unwrap();
        assert_eq!(src[b.key_start], b'/');
        assert_eq!(&src[b.val.start..b.val.end], b"[1 2 0 R]");
        let c = d.get("C").unwrap().dict().unwrap();
        assert_eq!(&src[c.get("D").unwrap().start..c.get("D").unwrap().end], b"(x)");
    }

    #[test]
    fn serialize_reads_back_the_same() {
        let src = b"<</A 1/B[1.5 (a\\)b) <00FF> /N#20m null true 3 0 R]/C<</D -2>>>>";
        let o = parse_all(src).unwrap();
        let mut out = Vec::new();
        serialize(&o, &mut out);
        let again = parse_all(&out).unwrap();
        let mut out2 = Vec::new();
        serialize(&again, &mut out2);
        assert_eq!(out, out2);
        let b = again.dict().unwrap().get("B").unwrap().array().unwrap();
        assert_eq!(b[1].string().unwrap(), b"a)b");
        assert_eq!(b[2].string().unwrap(), &[0, 255]);
        assert_eq!(b[3].name().unwrap(), b"N m");
        assert!(matches!(b[6].val, Val::Ref(3, 0)));
    }

    #[test]
    fn hostile_input_is_an_error() {
        assert!(parse_all(b"<</A").is_err());
        assert!(parse_all(b"<</A 1/A 2>>").is_err(), "a key repeated with another value");
        // Repeated with the same value (as Edge writes it): one entry, one dup.
        let d = parse_all(b"<</FT/Btn/T(x)/FT /Btn>>").unwrap();
        let d = d.dict().unwrap();
        assert_eq!((d.entries.len(), d.dups.len()), (2, 1));
        assert_eq!(d.get("FT").and_then(Obj::name), Some(&b"Btn"[..]));
        assert!(parse_all(b"<<1 2>>").is_err());
        assert!(parse_all(b"[1 2").is_err());
        assert!(parse_all(b"1.2.3").is_err());
        assert!(parse_all(b"99999999999999999999").is_err());
        assert!(parse_all(b"").is_err());
        let deep = "[".repeat(100_000);
        assert!(parse_all(deep.as_bytes()).is_err());
        let deep_dict = "<</A ".repeat(100_000);
        assert!(parse_all(deep_dict.as_bytes()).is_err());
        let long = format!("[{}]", "0 ".repeat(2_000_000));
        assert!(parse_all(long.as_bytes()).is_err(), "node budget");
    }
}
