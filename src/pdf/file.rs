//! Reading the file structure: header, the classic cross-reference chain and
//! indirect objects. Only what is tested is accepted: a classic `xref` table
//! with 20-byte entries. Cross-reference streams and encryption are refused.
//! A hybrid file (`/XRefStm`, as Word writes) can be read where its objects
//! are plain, never edited, because the stream's entries are not read.

use super::lex::{Dict, Lexer, Obj, Val};
use anyhow::{Result, bail};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Largest file read.
const MAX_FILE: usize = 1 << 30;
/// Most `/Prev` sections followed.
const MAX_SECTIONS: usize = 1024;
/// How far from the end `startxref` is searched.
const TAIL: usize = 2048;

#[derive(Debug, Clone, Copy)]
struct XEntry {
    offset: u64,
    generation: u16,
    used: bool,
}

/// An indirect object: where its bytes are and what they parse to.
#[derive(Debug)]
pub struct Indirect {
    pub generation: u16,
    /// Offset of the object number in `N G obj`.
    pub start: usize,
    /// One past `endobj`; for a stream object, one past the dictionary.
    pub end: usize,
    pub body: Obj,
    pub stream: bool,
}

impl Indirect {
    pub fn dict(&self) -> Option<&Dict> {
        self.body.dict()
    }
}

pub struct File<'a> {
    pub buf: &'a [u8],
    xref: HashMap<u32, XEntry>,
    /// The newest trailer.
    pub trailer: Dict,
    /// Where the newest cross-reference section starts.
    pub startxref: usize,
    /// First object number that is free for new objects.
    pub next_num: u32,
    /// Some section has `/XRefStm`: objects may hide in object streams.
    pub hybrid: bool,
    cache: RefCell<HashMap<u32, Rc<Indirect>>>,
}

fn find_last(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).rev().find(|&i| &hay[i..i + needle.len()] == needle)
}

impl<'a> File<'a> {
    pub fn open(buf: &'a [u8]) -> Result<File<'a>> {
        if buf.len() > MAX_FILE {
            bail!("PDF is larger than 1 GiB; filecrew won't load it");
        }
        let ok_header = buf.len() >= 8
            && buf.starts_with(b"%PDF-")
            && buf[5].is_ascii_digit()
            && buf[6] == b'.'
            && buf[7].is_ascii_digit();
        if !ok_header {
            bail!("not a PDF: no %PDF-x.y header at the start of the file");
        }
        let tail_from = buf.len().saturating_sub(TAIL);
        let Some(sx) = find_last(&buf[tail_from..], b"startxref") else {
            bail!("damaged PDF: no startxref near the end of the file");
        };
        let mut lex = Lexer::new(buf, tail_from + sx + "startxref".len());
        let first = usize::try_from(lex.uint(10)?).unwrap_or(usize::MAX);
        if first >= buf.len() {
            bail!("damaged PDF: startxref points outside the file");
        }

        let mut xref: HashMap<u32, XEntry> = HashMap::new();
        let mut trailer: Option<Dict> = None;
        let mut hybrid = false;
        let mut seen = HashSet::new();
        let mut next = Some(first);
        while let Some(off) = next {
            if !seen.insert(off) {
                bail!("damaged PDF: the /Prev chain of cross-reference sections loops");
            }
            if seen.len() > MAX_SECTIONS {
                bail!("PDF has more than {MAX_SECTIONS} cross-reference sections; filecrew won't follow them");
            }
            let t = read_section(buf, off, &mut xref)?;
            if t.get("Encrypt").is_some() {
                bail!("PDF is encrypted (password-protected); filecrew can't read or edit it");
            }
            if t.get("XRefStm").is_some() {
                hybrid = true;
            }
            next = match t.get("Prev") {
                None => None,
                Some(p) => match p.int().and_then(|i| usize::try_from(i).ok()) {
                    Some(o) if o < buf.len() => Some(o),
                    _ => bail!("damaged PDF: /Prev is not an offset inside the file"),
                },
            };
            if trailer.is_none() {
                trailer = Some(t);
            }
        }
        let Some(trailer) = trailer else { bail!("damaged PDF: no trailer") };
        if trailer.get("Root").and_then(Obj::reference).is_none() {
            bail!("damaged PDF: the trailer has no /Root");
        }
        let declared = trailer.get("Size").and_then(Obj::int).and_then(|i| u32::try_from(i).ok()).unwrap_or(0);
        let highest = xref.keys().copied().max().map_or(0, |m| m.saturating_add(1));
        let next_num = declared.max(highest);
        Ok(File { buf, xref, trailer, startxref: first, next_num, hybrid, cache: RefCell::new(HashMap::new()) })
    }

    /// The indirect object `num`.
    pub fn get(&self, num: u32) -> Result<Rc<Indirect>> {
        if let Some(hit) = self.cache.borrow().get(&num) {
            return Ok(hit.clone());
        }
        let Some(e) = self.xref.get(&num).filter(|e| e.used) else {
            if self.hybrid {
                bail!("object {num} is not in the plain cross-reference table (it may be in a compressed object stream, which filecrew can't read)");
            }
            bail!("damaged PDF: object {num} is missing");
        };
        let off = usize::try_from(e.offset).ok().filter(|&o| o < self.buf.len());
        let Some(off) = off else { bail!("damaged PDF: object {num} is outside the file") };
        let mut lex = Lexer::new(self.buf, off);
        let (n, g) = (lex.uint(10)?, lex.uint(5)?);
        if n != u64::from(num) || g != u64::from(e.generation) || !lex.keyword("obj") {
            bail!("damaged PDF: the cross-reference table is wrong for object {num}");
        }
        let body = lex.parse()?;
        let (end, stream) = if lex.keyword("endobj") {
            (lex.pos, false)
        } else if lex.keyword("stream") {
            (body.end, true)
        } else {
            bail!("damaged PDF: object {num} does not end with endobj");
        };
        let ind = Rc::new(Indirect { generation: e.generation, start: off, end, body, stream });
        self.cache.borrow_mut().insert(num, ind.clone());
        Ok(ind)
    }

    /// The object a reference value points to, checking its generation;
    /// `None` if `o` is not a reference.
    pub fn follow_ref(&self, o: &Obj) -> Result<Option<(u32, Rc<Indirect>)>> {
        let Val::Ref(n, g) = o.val else { return Ok(None) };
        let ind = self.get(n)?;
        if ind.generation != g {
            bail!("damaged PDF: a reference to object {n} names generation {g}, which is not the current one");
        }
        Ok(Some((n, ind)))
    }

    /// Follow references (a few hops at most) to a value. The result borrows
    /// `o` or shares the cached object: nothing is copied however large the
    /// value is.
    pub fn resolve<'o>(&self, o: &'o Obj) -> Result<Resolved<'o>> {
        let mut held = Held::Direct(o);
        let mut owner = None;
        let mut stream = false;
        for _ in 0..8 {
            let Some((n, ind)) = self.follow_ref(held.obj())? else {
                return Ok(Resolved { owner, stream, held });
            };
            owner = Some(n);
            stream = ind.stream;
            held = Held::Indirect(ind);
        }
        bail!("damaged PDF: references nest too deeply");
    }

    /// The resolved dictionary behind a value, if it is one.
    pub fn dict_of<'o>(&self, o: &'o Obj) -> Result<Option<Resolved<'o>>> {
        let r = self.resolve(o)?;
        Ok(r.obj().dict().is_some().then_some(r))
    }
}

enum Held<'o> {
    Direct(&'o Obj),
    Indirect(Rc<Indirect>),
}

impl Held<'_> {
    fn obj(&self) -> &Obj {
        match self {
            Held::Direct(o) => o,
            Held::Indirect(i) => &i.body,
        }
    }
}

pub struct Resolved<'o> {
    /// The indirect object the value is in, if it was reached through a reference.
    pub owner: Option<u32>,
    pub stream: bool,
    held: Held<'o>,
}

impl Resolved<'_> {
    pub fn obj(&self) -> &Obj {
        self.held.obj()
    }
}

/// One `xref` section at `off`: merges its entries (an entry already seen in a
/// newer section wins) and returns its trailer.
fn read_section(buf: &[u8], off: usize, xref: &mut HashMap<u32, XEntry>) -> Result<Dict> {
    let mut lex = Lexer::new(buf, off);
    if !lex.keyword("xref") {
        let mut probe = Lexer::new(buf, off);
        if probe.uint(10).is_ok() && probe.uint(5).is_ok() && probe.keyword("obj") {
            bail!("PDF uses a cross-reference stream (PDF 1.5 compression), which filecrew can't read or edit");
        }
        bail!("damaged PDF: no xref table at byte {off}");
    }
    loop {
        if lex.keyword("trailer") {
            break;
        }
        let start = lex.uint(10)?;
        let count = lex.uint(10)?;
        let first = u32::try_from(start).map_err(|_| anyhow::anyhow!("damaged PDF: bad xref subsection"))?;
        let count = u32::try_from(count).map_err(|_| anyhow::anyhow!("damaged PDF: bad xref subsection"))?;
        if first.checked_add(count).is_none() {
            bail!("damaged PDF: bad xref subsection");
        }
        // Entries start on the next line.
        lex.skip_ws();
        let mut pos = lex.pos;
        let room = (buf.len() - pos.min(buf.len())) / 20;
        if usize::try_from(count).map_or(true, |c| c > room) {
            bail!("damaged PDF: xref subsection is longer than the file");
        }
        for i in 0..count {
            let rec = buf.get(pos..pos + 20).ok_or_else(|| anyhow::anyhow!("damaged PDF: xref table is cut off"))?;
            pos += 20;
            let digits = |r: &[u8]| r.iter().all(u8::is_ascii_digit);
            let eol_ok = matches!(&rec[18..20], b" \n" | b" \r" | b"\r\n");
            if !(digits(&rec[0..10])
                && rec[10] == b' '
                && digits(&rec[11..16])
                && rec[16] == b' '
                && matches!(rec[17], b'n' | b'f')
                && eol_ok)
            {
                bail!("damaged PDF: unusual xref entry layout at byte {}; filecrew only reads 20-byte entries", pos - 20);
            }
            let num = first + i;
            let offset = rec[0..10].iter().fold(0u64, |a, &b| a * 10 + u64::from(b - b'0'));
            let generation = rec[11..16].iter().fold(0u32, |a, &b| a * 10 + u32::from(b - b'0'));
            let generation = u16::try_from(generation).unwrap_or(u16::MAX);
            xref.entry(num).or_insert(XEntry { offset, generation, used: rec[17] == b'n' });
        }
        lex.pos = pos;
    }
    let t = lex.parse()?;
    match t.val {
        Val::Dict(d) => Ok(d),
        _ => bail!("damaged PDF: the trailer is not a dictionary"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid PDF: catalog, pages, one page.
    fn tiny() -> Vec<u8> {
        let mut b = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for body in [
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Kids[3 0 R]/Count 1>>",
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 10 10]>>",
        ] {
            offs.push(b.len());
            b.extend(format!("{} 0 obj\n{body}\nendobj\n", offs.len()).bytes());
        }
        let x = b.len();
        b.extend(b"xref\n0 4\n0000000000 65535 f \n");
        for o in offs {
            b.extend(format!("{o:010} 00000 n \n").bytes());
        }
        b.extend(format!("trailer\n<</Size 4/Root 1 0 R>>\nstartxref\n{x}\n%%EOF\n").bytes());
        b
    }

    #[test]
    fn opens_a_plain_file() {
        let b = tiny();
        let f = File::open(&b).unwrap();
        assert_eq!(f.next_num, 4);
        assert!(!f.hybrid);
        let cat = f.get(1).unwrap();
        assert!(cat.dict().unwrap().get("Pages").is_some());
        assert!(f.get(9).is_err());
        assert!(f.get(0).is_err(), "object 0 is free");
    }

    #[test]
    fn refuses_structures_it_does_not_read() {
        let b = tiny();
        // Not a PDF.
        assert!(File::open(b"hello").is_err());
        assert!(File::open(b"").is_err());
        // Encrypted.
        let s = String::from_utf8(b.clone()).unwrap().replace("/Root 1 0 R", "/Root 1 0 R/Encrypt 3 0 R");
        let e = File::open(s.as_bytes()).err().unwrap().to_string();
        assert!(e.contains("encrypted"), "{e}");
        // startxref at an indirect object, as a cross-reference stream is.
        let sx = String::from_utf8(b.clone()).unwrap();
        let at = sx.find("1 0 obj").unwrap();
        let s2 = sx.replace(&format!("startxref\n{}", sx.rfind("xref\n0 4").unwrap()), &format!("startxref\n{at}"));
        let e = File::open(s2.as_bytes()).err().unwrap().to_string();
        assert!(e.contains("cross-reference stream"), "{e}");
    }

    #[test]
    fn hostile_tables_are_errors_not_panics() {
        let b = tiny();
        let s = String::from_utf8(b).unwrap();
        for bad in [
            s.replace("xref\n0 4", "xref\n0 4000000000"),
            s.replace("xref\n0 4", "xref\n4294967295 4"),
            s.replace("00000 n \n", "00000 n\n"),
            s.replace("startxref\n", "startxref\n99999999999"),
            s.replace("<</Size 4/Root 1 0 R>>", "<</Size 4/Root 1 0 R/Prev 0>>"),
            s.replace("<</Size 4/Root 1 0 R>>", "<</Size 4>>"),
            s.replace("3 0 obj", "7 0 obj"),
        ] {
            let r = File::open(bad.as_bytes()).and_then(|f| f.get(3).map(|_| ()));
            assert!(r.is_err(), "accepted:\n{bad}");
        }
    }

    #[test]
    fn prev_loop_is_caught() {
        let b = tiny();
        let s = String::from_utf8(b).unwrap();
        let x = s.rfind("xref\n0 4").unwrap();
        let looped = s.replace("<</Size 4/Root 1 0 R>>", &format!("<</Size 4/Root 1 0 R/Prev {x}>>"));
        let e = File::open(looped.as_bytes()).err().unwrap().to_string();
        assert!(e.contains("loops"), "{e}");
    }
}
