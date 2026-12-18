//! Reading the file structure: header, the cross-reference chain and indirect
//! objects. A section is a classic `xref` table with 20-byte entries, or a
//! cross-reference stream (PDF 1.5: `/Type /XRef`, `/W`, `/Index`); a hybrid
//! file's `/XRefStm` stream is read together with its table. An object can
//! sit in the file or inside an object stream (`/Type /ObjStm`). Streams may
//! be unfiltered or one FlateDecode with a PNG predictor (see `filter`).
//! Every other filter is refused. An encrypted file is read when it opens
//! without a password (see `crypt`).
//!
//! The input is hostile: counts, sizes and offsets are checked, inflating is
//! capped per stream and in total, and nothing here recurses without a bound.

use super::{crypt, filter};
use super::lex::{Dict, Lexer, Obj, Val};
use anyhow::{Result, anyhow, bail};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Largest file read.
const MAX_FILE: usize = 1 << 30;
/// Most `/Prev` sections followed.
const MAX_SECTIONS: usize = 1024;
/// How far from the end `startxref` is searched.
const TAIL: usize = 2048;
/// Most objects one cross-reference stream may list (edits stop at the same number).
const MAX_XREF_ENTRIES: usize = 1 << 23;
/// Most entries every cross-reference stream of a file may list, together.
/// A stream of 1-byte rows deflates a thousandfold, so a small file could
/// otherwise chain many streams that each claim millions of objects.
const MAX_STREAM_ENTRIES: usize = 1 << 21;
/// A stream may list this many entries per byte of the file (at least 65,536 in all).
const ENTRIES_PER_BYTE: usize = 32;
/// Most objects one object stream may hold (`/N`).
const MAX_OBJSTM_OBJECTS: usize = 1 << 20;
/// Most bytes every stream the file asks for may inflate to, together.
const MAX_TOTAL_DECODED: usize = 96 << 20;
/// Bytes all text streams (page content, form XObjects, ToUnicode maps)
/// may decode to, in total, for one file: a few kilobytes can point many
/// pages or fonts at one stream that inflates hugely.
const MAX_TEXT_DECODED: usize = 256 << 20;
/// Deepest chain of object streams that need each other to be read
/// (a stream whose `/Length` is an object in another object stream).
const MAX_NESTING: u32 = 4;

/// What the cross-reference says about one object number.
#[derive(Debug, Clone, Copy)]
enum Slot {
    Free,
    At { offset: u64, generation: u16 },
    /// In object stream `stream`, at position `index` of its header.
    In { stream: u32, index: u32 },
}

/// An indirect object: where its bytes are and what they parse to.
#[derive(Debug)]
pub struct Indirect {
    pub num: u32,
    pub generation: u16,
    /// Offset of the object number in `N G obj`. For an object that sits in an
    /// object stream, where its value starts in `src`.
    pub start: usize,
    /// One past `endobj`; for a stream object, one past the dictionary. For an
    /// object in an object stream, where its value ends in `src`.
    pub end: usize,
    pub body: Obj,
    pub stream: bool,
    /// For a stream object, where its data starts.
    pub data_at: usize,
    /// The inflated object stream this object came out of. Every span of
    /// `body` points into it rather than into the file.
    pub src: Option<Rc<Vec<u8>>>,
}

impl Indirect {
    pub fn dict(&self) -> Option<&Dict> {
        self.body.dict()
    }
}

/// An inflated object stream: its bytes, and each object's number and offset.
struct ObjStm {
    data: Rc<Vec<u8>>,
    items: Vec<(u32, usize)>,
    /// Object number to position in `items`, built the first time an index hint misses.
    by_num: OnceCell<HashMap<u32, usize>>,
}

pub struct File<'a> {
    pub buf: &'a [u8],
    xref: HashMap<u32, Slot>,
    /// The newest trailer (for a cross-reference stream, its dictionary).
    pub trailer: Dict,
    /// Where the newest cross-reference section starts.
    pub startxref: usize,
    /// First object number that is free for new objects.
    pub next_num: u32,
    /// The newest section is a cross-reference stream: an update must be one too.
    pub last_stream: bool,
    cache: RefCell<HashMap<u32, Rc<Indirect>>>,
    objstms: RefCell<HashMap<u32, Rc<ObjStm>>>,
    /// Object streams that failed to read, and why: a failed 32 MiB inflate is not repeated.
    failed: RefCell<HashMap<u32, String>>,
    /// Bytes streams may still inflate to.
    budget: Cell<usize>,
    /// What is left of [`MAX_TEXT_DECODED`].
    text_budget: Cell<usize>,
    nesting: Cell<u32>,
    /// Set for an encrypted file that opens without a password.
    pub security: Option<crypt::Security>,
}

fn find_last(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).rev().find(|&i| &hay[i..i + needle.len()] == needle)
}

/// One cross-reference section: its entries and trailer.
struct Section {
    entries: HashMap<u32, Slot>,
    trailer: Dict,
    stream: bool,
    /// How many of the entries came out of cross-reference streams.
    streamed: usize,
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

        let budget = Cell::new(MAX_TOTAL_DECODED);
        let mut xref: HashMap<u32, Slot> = HashMap::new();
        let mut trailer: Option<Dict> = None;
        let mut last_stream = false;
        let mut streamed = 0usize;
        let mut seen = HashSet::new();
        let mut next = Some(first);
        while let Some(off) = next {
            if !seen.insert(off) {
                bail!("damaged PDF: the /Prev chain of cross-reference sections loops");
            }
            if seen.len() > MAX_SECTIONS {
                bail!("PDF has more than {MAX_SECTIONS} cross-reference sections; filecrew won't follow them");
            }
            let Section { entries, trailer: t, stream, streamed: n } = read_section(buf, off, &budget)?;
            streamed = streamed.saturating_add(n);
            if streamed > MAX_STREAM_ENTRIES {
                bail!("PDF's cross-reference streams list more than {MAX_STREAM_ENTRIES} objects in all; filecrew won't read them");
            }
            // An entry already seen in a newer section wins.
            for (num, slot) in entries {
                xref.entry(num).or_insert(slot);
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
                last_stream = stream;
            }
        }
        let Some(trailer) = trailer else { bail!("damaged PDF: no trailer") };
        if trailer.get("Root").and_then(Obj::reference).is_none() {
            bail!("damaged PDF: the trailer has no /Root");
        }
        let declared = trailer.get("Size").and_then(Obj::int).and_then(|i| u32::try_from(i).ok()).unwrap_or(0);
        let highest = xref.keys().copied().max().map_or(0, |m| m.saturating_add(1));
        let next_num = declared.max(highest);
        let mut file = File {
            buf,
            xref,
            trailer,
            startxref: first,
            next_num,
            last_stream,
            cache: RefCell::new(HashMap::new()),
            objstms: RefCell::new(HashMap::new()),
            failed: RefCell::new(HashMap::new()),
            budget,
            text_budget: Cell::new(MAX_TEXT_DECODED),
            nesting: Cell::new(0),
            security: None,
        };
        if let Some(e) = file.trailer.get("Encrypt").cloned() {
            // Read before the handler is set, so its own strings stay as written.
            let enc = file.resolve(&e)?;
            let Some(dict) = enc.obj().dict() else { bail!("damaged PDF: /Encrypt is not a dictionary") };
            let id0 = file.trailer.get("ID").and_then(Obj::array).and_then(|a| a.first()).and_then(Obj::string).unwrap_or(&[]);
            let security = crypt::Security::open(dict, id0)?;
            drop(enc);
            file.security = Some(security);
        }
        Ok(file)
    }

    /// The indirect object `num`.
    pub fn get(&self, num: u32) -> Result<Rc<Indirect>> {
        if let Some(hit) = self.cache.borrow().get(&num) {
            return Ok(hit.clone());
        }
        let ind = match self.xref.get(&num) {
            Some(Slot::At { offset, generation }) => self.read_at(num, *offset, *generation)?,
            Some(Slot::In { stream, index }) => self.read_packed(num, *stream, *index)?,
            Some(Slot::Free) | None => bail!("damaged PDF: object {num} is missing"),
        };
        let ind = Rc::new(ind);
        self.cache.borrow_mut().insert(num, ind.clone());
        Ok(ind)
    }

    /// An object written out in the file, at `offset`.
    fn read_at(&self, num: u32, offset: u64, generation: u16) -> Result<Indirect> {
        let off = usize::try_from(offset).ok().filter(|&o| o < self.buf.len());
        let Some(off) = off else { bail!("damaged PDF: object {num} is outside the file") };
        let mut lex = Lexer::new(self.buf, off);
        let (n, g) = (lex.uint(10)?, lex.uint(5)?);
        if n != u64::from(num) || g != u64::from(generation) || !lex.keyword("obj") {
            bail!("damaged PDF: the cross-reference is wrong for object {num}");
        }
        let mut body = lex.parse()?;
        let (end, stream, data_at) = if lex.keyword("endobj") {
            (lex.pos, false, 0)
        } else if lex.keyword("stream") {
            (body.end, true, data_start(self.buf, lex.pos))
        } else {
            bail!("damaged PDF: object {num} does not end with endobj");
        };
        // The strings of an encrypted file are decrypted here, once. Spans
        // still point at the encrypted bytes, which is why edits are refused.
        if let Some(sec) = &self.security {
            sec.strings(num, generation, &mut body);
        }
        Ok(Indirect { num, generation, start: off, end, body, stream, data_at, src: None })
    }

    /// An object inside object stream `stream`.
    fn read_packed(&self, num: u32, stream: u32, index: u32) -> Result<Indirect> {
        let st = self.objstm(stream)?;
        // The index is a hint: take it if it names this object, else look the number up.
        let hit = usize::try_from(index).ok().and_then(|i| st.items.get(i)).filter(|it| it.0 == num);
        let off = match hit {
            Some(&(_, off)) => off,
            None => {
                // One map per stream, so a wrong hint on every object costs one pass, not one each.
                let map = st.by_num.get_or_init(|| {
                    let mut m = HashMap::with_capacity(st.items.len());
                    for (i, it) in st.items.iter().enumerate() {
                        m.entry(it.0).or_insert(i);
                    }
                    m
                });
                match map.get(&num) {
                    Some(&i) => st.items[i].1,
                    None => bail!("damaged PDF: object {num} is not in object stream {stream}"),
                }
            }
        };
        let body = Lexer::new(&st.data, off).parse()?;
        Ok(Indirect { num, generation: 0, start: body.start, end: body.end, body, stream: false, data_at: 0, src: Some(st.data.clone()) })
    }

    /// The inflated object stream `num`, read once.
    fn objstm(&self, num: u32) -> Result<Rc<ObjStm>> {
        if let Some(hit) = self.objstms.borrow().get(&num) {
            return Ok(hit.clone());
        }
        if let Some(why) = self.failed.borrow().get(&num) {
            bail!("{why}");
        }
        if self.nesting.get() >= MAX_NESTING {
            bail!("damaged PDF: object streams depend on each other more than {MAX_NESTING} deep");
        }
        self.nesting.set(self.nesting.get() + 1);
        let r = self.read_objstm(num);
        self.nesting.set(self.nesting.get() - 1);
        let st = match r {
            Ok(st) => Rc::new(st),
            Err(e) => {
                let why = format!("{e:#}");
                self.failed.borrow_mut().insert(num, why.clone());
                bail!("{why}");
            }
        };
        self.objstms.borrow_mut().insert(num, st.clone());
        Ok(st)
    }

    fn read_objstm(&self, num: u32) -> Result<ObjStm> {
        // The stream itself has to be an object written out in the file.
        if !matches!(self.xref.get(&num), Some(Slot::At { .. })) {
            bail!("damaged PDF: object stream {num} is not an object written out in the file");
        }
        let ind = self.get(num)?;
        let Some(d) = ind.dict().filter(|_| ind.stream) else { bail!("damaged PDF: object {num} is not a stream") };
        if d.get("Type").and_then(Obj::name) != Some(b"ObjStm") {
            bail!("damaged PDF: object {num} is not an object stream");
        }
        let count = d.get("N").and_then(Obj::int).and_then(|i| usize::try_from(i).ok());
        let first = d.get("First").and_then(Obj::int).and_then(|i| usize::try_from(i).ok());
        let (Some(count), Some(first)) = (count, first) else { bail!("damaged PDF: object stream {num} has no usable /N and /First") };
        if count > MAX_OBJSTM_OBJECTS {
            bail!("object stream {num} holds {count} objects; filecrew reads at most {MAX_OBJSTM_OBJECTS} in one");
        }
        let len = self.length_of(d)?;
        let raw = raw_bytes(self.buf, ind.data_at, len)?;
        let plain = self.security.as_ref().map(|s| s.stream(ind.num, ind.generation, d, raw));
        let data = decode_budgeted(plain.as_deref().unwrap_or(raw), d, &self.budget)?;
        if first > data.len() {
            bail!("damaged PDF: object stream {num}'s /First is past its data");
        }
        // The header is `count` pairs of object number and offset (from /First).
        let mut lex = Lexer::new(&data[..first], 0);
        let mut items = Vec::new();
        for _ in 0..count {
            let (n, off) = (lex.uint(10)?, lex.uint(10)?);
            let n = u32::try_from(n).map_err(|_| anyhow!("damaged PDF: object stream {num} lists a bad object number"))?;
            let at = usize::try_from(off).ok().and_then(|o| o.checked_add(first)).filter(|&a| a < data.len());
            let Some(at) = at else { bail!("damaged PDF: object stream {num} lists an offset past its data") };
            items.push((n, at));
        }
        Ok(ObjStm { data: Rc::new(data), items, by_num: OnceCell::new() })
    }

    /// A stream object's data decoded for reading text (page content, a
    /// form XObject, a ToUnicode map), at most `limit` bytes. A `/Length`
    /// that is missing or runs past the file falls back to `endstream`.
    pub fn content_data(&self, ind: &Indirect, limit: usize) -> Result<Vec<u8>> {
        let Some(d) = ind.dict().filter(|_| ind.stream) else { bail!("damaged PDF: page content is not a stream") };
        let raw = match self.length_of(d).ok().and_then(|len| raw_bytes(self.buf, ind.data_at, len).ok()) {
            Some(raw) => raw,
            None => {
                let rest = self.buf.get(ind.data_at..).unwrap_or(&[]);
                let end = rest.windows(9).position(|w| w == b"endstream").unwrap_or(rest.len());
                &rest[..end]
            }
        };
        let left = self.text_budget.get();
        if left == 0 {
            bail!("this PDF's text streams expand to more than {} MiB in total; filecrew won't unpack more", MAX_TEXT_DECODED >> 20);
        }
        let plain = self.security.as_ref().map(|s| s.stream(ind.num, ind.generation, d, raw));
        let data = filter::decode_content(plain.as_deref().unwrap_or(raw), d, limit.min(left))?;
        self.text_budget.set(left.saturating_sub(data.len()));
        Ok(data)
    }

    /// A stream dictionary's `/Length`, which may be an indirect integer.
    fn length_of(&self, d: &Dict) -> Result<usize> {
        let len = match d.get("Length") {
            Some(o) => match o.val {
                Val::Int(i) => Some(i),
                Val::Ref(n, g) => {
                    let ind = self.get(n)?;
                    if ind.generation != g {
                        bail!("damaged PDF: /Length names generation {g} of object {n}, which is not the current one");
                    }
                    ind.body.int()
                }
                _ => None,
            },
            None => None,
        };
        len.and_then(|l| usize::try_from(l).ok()).ok_or_else(|| anyhow!("damaged PDF: a stream has no usable /Length"))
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

/// Where a stream's data starts: after `stream` and one line break.
fn data_start(buf: &[u8], after_keyword: usize) -> usize {
    match buf.get(after_keyword) {
        Some(b'\r') if buf.get(after_keyword + 1) == Some(&b'\n') => after_keyword + 2,
        Some(b'\r' | b'\n') => after_keyword + 1,
        _ => after_keyword,
    }
}

/// `len` bytes of stream data from `start`, which `endstream` must follow.
fn raw_bytes(buf: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    let Some(end) = start.checked_add(len).filter(|&e| e <= buf.len()) else {
        bail!("damaged PDF: a stream is longer than the file");
    };
    if !Lexer::new(buf, end).keyword("endstream") {
        bail!("damaged PDF: a stream's /Length doesn't end at endstream");
    }
    Ok(&buf[start..end])
}

/// Decode a stream, within what is left of the total inflate budget.
fn decode_budgeted(raw: &[u8], dict: &Dict, budget: &Cell<usize>) -> Result<Vec<u8>> {
    let limit = filter::MAX_DECODED.min(budget.get());
    let out = filter::decode(raw, dict, limit)?;
    budget.set(budget.get().saturating_sub(out.len()));
    Ok(out)
}

/// The section at `off`: a classic table, or a cross-reference stream.
fn read_section(buf: &[u8], off: usize, budget: &Cell<usize>) -> Result<Section> {
    let mut lex = Lexer::new(buf, off);
    if !lex.keyword("xref") {
        let mut probe = Lexer::new(buf, off);
        if probe.uint(10).is_ok() && probe.uint(5).is_ok() && probe.keyword("obj") {
            let (entries, trailer) = read_xref_stream(buf, off, budget)?;
            let streamed = entries.len();
            return Ok(Section { entries, trailer, stream: true, streamed });
        }
        bail!("damaged PDF: no xref table at byte {off}");
    }
    let mut entries: HashMap<u32, Slot> = HashMap::new();
    loop {
        if lex.keyword("trailer") {
            break;
        }
        let start = lex.uint(10)?;
        let count = lex.uint(10)?;
        let first = u32::try_from(start).map_err(|_| anyhow!("damaged PDF: bad xref subsection"))?;
        let count = u32::try_from(count).map_err(|_| anyhow!("damaged PDF: bad xref subsection"))?;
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
            let rec = buf.get(pos..pos + 20).ok_or_else(|| anyhow!("damaged PDF: xref table is cut off"))?;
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
            let slot = if rec[17] == b'n' { Slot::At { offset, generation } } else { Slot::Free };
            entries.entry(num).or_insert(slot);
        }
        lex.pos = pos;
    }
    let t = lex.parse()?;
    let Val::Dict(trailer) = t.val else { bail!("damaged PDF: the trailer is not a dictionary") };
    // A hybrid file keeps some objects in object streams: the table lists
    // them as free, and the stream `/XRefStm` names says where they are.
    let mut streamed = 0;
    if let Some(x) = trailer.get("XRefStm") {
        let at = x.int().and_then(|i| usize::try_from(i).ok()).filter(|&o| o < buf.len());
        let Some(at) = at else { bail!("damaged PDF: /XRefStm is not an offset inside the file") };
        let (more, _) = read_xref_stream(buf, at, budget)?;
        streamed = more.len();
        for (num, slot) in more {
            if matches!(entries.get(&num), None | Some(Slot::Free)) {
                entries.insert(num, slot);
            }
        }
    }
    Ok(Section { entries, trailer, stream: false, streamed })
}

/// The cross-reference stream (`N G obj << /Type /XRef ... >> stream`) at `off`.
fn read_xref_stream(buf: &[u8], off: usize, budget: &Cell<usize>) -> Result<(HashMap<u32, Slot>, Dict)> {
    let mut lex = Lexer::new(buf, off);
    if lex.uint(10).is_err() || lex.uint(5).is_err() || !lex.keyword("obj") {
        bail!("damaged PDF: no cross-reference stream at byte {off}");
    }
    let body = lex.parse()?;
    let Val::Dict(d) = body.val else { bail!("damaged PDF: the object at byte {off} is not a cross-reference stream") };
    if d.get("Type").and_then(Obj::name) != Some(b"XRef") || !lex.keyword("stream") {
        bail!("damaged PDF: the object at byte {off} is not a cross-reference stream");
    }
    // Direct: the table that would say where an indirect length lives is the one being read.
    let len = match d.get("Length").map(|o| &o.val) {
        Some(Val::Int(i)) => usize::try_from(*i).ok(),
        _ => None,
    };
    let Some(len) = len else { bail!("damaged PDF: the cross-reference stream at byte {off} has no direct /Length") };
    let raw = raw_bytes(buf, data_start(buf, lex.pos), len)?;
    let data = decode_budgeted(raw, &d, budget)?;

    let w: Option<Vec<usize>> = d
        .get("W")
        .and_then(Obj::array)
        .filter(|a| a.len() == 3)
        .and_then(|a| a.iter().map(|o| o.int().and_then(|i| usize::try_from(i).ok()).filter(|&i| i <= 8)).collect());
    let Some([w0, w1, w2]) = w.as_deref().and_then(|w| <[usize; 3]>::try_from(w).ok()) else {
        bail!("damaged PDF: the cross-reference stream's /W is not three field widths of 0 to 8 bytes");
    };
    let row = w0 + w1 + w2;
    if row == 0 {
        bail!("damaged PDF: the cross-reference stream's /W has no bytes");
    }
    let size = d.get("Size").and_then(Obj::int).and_then(|i| u32::try_from(i).ok());
    let Some(size) = size else { bail!("damaged PDF: the cross-reference stream has no usable /Size") };
    let index: Vec<(u32, u32)> = match d.get("Index") {
        None => vec![(0, size)],
        Some(o) => {
            let nums: Option<Vec<u32>> =
                o.array().and_then(|a| a.iter().map(|x| x.int().and_then(|i| u32::try_from(i).ok())).collect());
            match nums {
                Some(n) if n.len() % 2 == 0 => n.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])).collect(),
                _ => bail!("damaged PDF: the cross-reference stream's /Index is not pairs of numbers"),
            }
        }
    };
    let mut total = 0usize;
    for &(first, count) in &index {
        if u64::from(first) + u64::from(count) > 1 << 32 {
            bail!("damaged PDF: the cross-reference stream lists object numbers past 4294967295");
        }
        total = total.saturating_add(count as usize);
    }
    // Bounded by the file, too: rows deflate a thousandfold, and each entry costs memory.
    let limit = MAX_XREF_ENTRIES.min(buf.len().saturating_mul(ENTRIES_PER_BYTE).max(1 << 16));
    if total > limit {
        bail!("PDF's cross-reference stream lists {total} objects; filecrew reads at most {limit} from one in a file this size");
    }
    if total.saturating_mul(row) > data.len() {
        bail!("damaged PDF: the cross-reference stream is shorter than its /Index says");
    }
    let field = |b: &[u8]| b.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x));
    let mut entries = HashMap::new();
    let mut rows = data.chunks_exact(row);
    for &(first, count) in &index {
        for i in 0..count {
            let Some(r) = rows.next() else { bail!("damaged PDF: the cross-reference stream is cut off") };
            // No type field: every entry is type 1.
            let kind = if w0 == 0 { 1 } else { field(&r[..w0]) };
            let (a, b) = (field(&r[w0..w0 + w1]), field(&r[w0 + w1..]));
            let slot = match kind {
                0 => Slot::Free,
                1 => Slot::At { offset: a, generation: u16::try_from(b).unwrap_or(u16::MAX) },
                2 => match (u32::try_from(a), u32::try_from(b)) {
                    (Ok(stream), Ok(index)) => Slot::In { stream, index },
                    _ => bail!("damaged PDF: the cross-reference stream names an object stream number that is too large"),
                },
                // Types the spec doesn't define read as references to the null object.
                _ => Slot::Free,
            };
            entries.entry(first + i).or_insert(slot);
        }
    }
    Ok((entries, d))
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
        assert!(!f.last_stream);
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
        // startxref at an indirect object that is not a cross-reference stream.
        let sx = String::from_utf8(b.clone()).unwrap();
        let at = sx.find("1 0 obj").unwrap();
        let s2 = sx.replace(&format!("startxref\n{}", sx.rfind("xref\n0 4").unwrap()), &format!("startxref\n{at}"));
        let e = File::open(s2.as_bytes()).err().unwrap().to_string();
        assert!(e.contains("not a cross-reference stream"), "{e}");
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
            // /XRefStm that is not an offset, or not a stream.
            s.replace("<</Size 4/Root 1 0 R>>", "<</Size 4/Root 1 0 R/XRefStm 7 0 R>>"),
            s.replace("<</Size 4/Root 1 0 R>>", "<</Size 4/Root 1 0 R/XRefStm 99999>>"),
            s.replace("<</Size 4/Root 1 0 R>>", "<</Size 4/Root 1 0 R/XRefStm 0>>"),
        ] {
            let r = File::open(bad.as_bytes()).and_then(|f| f.get(3).map(|_| ()));
            assert!(r.is_err(), "accepted:\n{bad}");
        }
    }

    #[test]
    fn streams_share_one_inflate_budget() {
        use crate::pdf::lex::parse_all;
        let d = parse_all(b"<<>>").unwrap().dict().unwrap().clone();
        let budget = Cell::new(1000);
        assert_eq!(decode_budgeted(&[7; 600], &d, &budget).unwrap().len(), 600);
        assert_eq!(budget.get(), 400);
        // The second 600 bytes no longer fit in what is left.
        assert!(decode_budgeted(&[7; 600], &d, &budget).is_err());
        assert_eq!(decode_budgeted(&[7; 400], &d, &budget).unwrap().len(), 400);
        assert_eq!(budget.get(), 0);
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
