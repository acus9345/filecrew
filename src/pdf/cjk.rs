//! Text for Chinese, Japanese and Korean fonts that have no `/ToUnicode` map.
//!
//! Such a font names a character collection (`/CIDSystemInfo /Ordering`:
//! `CNS1`, `GB1`, `Japan1`, `Korea1`, `KR`) whose CIDs have fixed meanings,
//! and an `/Encoding` that turns the bytes of a shown string into CIDs:
//! `Identity-H` (the code is the CID) or a predefined CMap such as
//! `ETen-B5-H` (Big5) or `90ms-RKSJ-H` (Shift-JIS).
//!
//! The tables are built from Adobe's CMap resources by `make-cjk.py` (which
//! documents the format) and are unpacked on first use.

use std::io::Read;
use std::sync::OnceLock;

static PACKED: &[u8] = include_bytes!("cjk.bin");
/// The unpacked tables are about 0.5 MiB; anything larger is not ours.
const MAX_UNPACKED: u64 = 4 << 20;

/// The characters of one collection, by CID.
pub struct Collection {
    name: String,
    /// 0 = no character, 0xFFFF = look in `extras`.
    chars: Vec<u16>,
    /// `(cid, code point)` for characters outside the BMP, sorted by CID.
    extras: Vec<(u16, u32)>,
}

impl Collection {
    pub fn text(&self, cid: u32) -> Option<String> {
        let c = *self.chars.get(usize::try_from(cid).ok()?)?;
        let cp = match c {
            0 => return None,
            0xFFFF => {
                let i = self.extras.binary_search_by_key(&cid, |&(c, _)| u32::from(c)).ok()?;
                self.extras[i].1
            }
            c => u32::from(c),
        };
        char::from_u32(cp).filter(|c| !c.is_control()).map(String::from)
    }
}

/// A predefined CMap: the bytes of a string to CIDs.
pub struct Encoding {
    name: String,
    collection: usize,
    /// `(bytes, lo, hi)`.
    pub codespace: Vec<(usize, u32, u32)>,
    /// `(bytes, lo, hi, first cid)`, sorted by `(bytes, lo)`.
    ranges: Vec<(u8, u32, u32, u32)>,
}

impl Encoding {
    /// The CID of a code that is `len` bytes long.
    pub fn cid(&self, len: usize, code: u32) -> Option<u32> {
        let len = u8::try_from(len).ok()?;
        let i = self.ranges.partition_point(|&(l, lo, _, _)| (l, lo) <= (len, code));
        let (l, lo, hi, cid) = *self.ranges.get(i.checked_sub(1)?)?;
        (l == len && code <= hi).then(|| cid + (code - lo))
    }

    pub fn collection(&self) -> &'static Collection {
        &tables().collections[self.collection]
    }
}

struct Tables {
    collections: Vec<Collection>,
    encodings: Vec<Encoding>,
}

/// A cursor over the unpacked bytes. The data is ours, so a short read is a
/// build mistake; it yields empty tables rather than a panic.
struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn name(&mut self) -> Option<String> {
        let n = self.u8()?;
        self.take(usize::from(n)).map(|b| String::from_utf8_lossy(b).into_owned())
    }
}

fn parse(data: &[u8]) -> Option<Tables> {
    let mut d = In(data);
    if d.take(5)? != b"FCJK1" {
        return None;
    }
    let mut collections = Vec::new();
    for _ in 0..d.u8()? {
        let name = d.name()?;
        let n = d.u32()? as usize;
        let mut chars = Vec::with_capacity(n);
        let mut prev = 0u16;
        for pair in d.take(n.checked_mul(2)?)?.as_chunks::<2>().0 {
            prev = prev.wrapping_add(u16::from_le_bytes([pair[0], pair[1]]));
            chars.push(prev);
        }
        let mut extras = Vec::new();
        for _ in 0..d.u16()? {
            extras.push((d.u16()?, d.u32()?));
        }
        collections.push(Collection { name, chars, extras });
    }
    let mut encodings = Vec::new();
    for _ in 0..d.u16()? {
        let name = d.name()?;
        let collection = usize::from(d.u8()?);
        if collection >= collections.len() {
            return None;
        }
        let mut codespace = Vec::new();
        for _ in 0..d.u8()? {
            codespace.push((usize::from(d.u8()?), d.u32()?, d.u32()?));
        }
        let mut ranges = Vec::new();
        for _ in 0..d.u32()? {
            ranges.push((d.u8()?, d.u32()?, d.u32()?, d.u32()?));
        }
        encodings.push(Encoding { name, collection, codespace, ranges });
    }
    Some(Tables { collections, encodings })
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut data = Vec::new();
        let ok = flate2::read::ZlibDecoder::new(PACKED).take(MAX_UNPACKED).read_to_end(&mut data).is_ok();
        ok.then(|| parse(&data)).flatten().unwrap_or(Tables { collections: Vec::new(), encodings: Vec::new() })
    })
}

/// The collection for a `/CIDSystemInfo /Ordering` value.
pub fn collection(ordering: &[u8]) -> Option<&'static Collection> {
    tables().collections.iter().find(|c| c.name.as_bytes() == ordering)
}

/// The predefined CMap named by a composite font's `/Encoding`. A vertical
/// CMap (`…-V`, or `V`) reads as its horizontal one.
pub fn encoding(name: &[u8]) -> Option<&'static Encoding> {
    let name = String::from_utf8_lossy(name);
    let h = match name.strip_suffix('V') {
        Some(stem) if stem.is_empty() || stem.ends_with('-') => format!("{stem}H"),
        _ => name.into_owned(),
    };
    tables().encodings.iter().find(|e| e.name == h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_unpack_and_know_the_collections() {
        let t = tables();
        assert_eq!(t.collections.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["CNS1", "GB1", "Japan1", "Korea1", "KR"]);
        assert_eq!(t.encodings.len(), 22);
        // CID 1 is a space in every collection.
        for c in &t.collections {
            assert_eq!(c.text(1).as_deref(), Some(" "), "{}", c.name);
            assert_eq!(c.text(9_999_999), None);
        }
        assert!(collection(b"Identity").is_none());
    }

    #[test]
    fn predefined_cmaps_turn_legacy_codes_into_text() {
        let text = |enc: &str, len: usize, code: u32| {
            let e = encoding(enc.as_bytes()).unwrap_or_else(|| panic!("no {enc}"));
            e.cid(len, code).and_then(|cid| e.collection().text(cid))
        };
        // Big5 A4A4 中, GBK D6D0 中, Shift-JIS 93FA 日, EUC-JP C6FC 日, UHC C7D1 한.
        assert_eq!(text("ETen-B5-H", 2, 0xA4A4).as_deref(), Some("中"));
        assert_eq!(text("ETen-B5-V", 2, 0xA4A4).as_deref(), Some("中"));
        assert_eq!(text("B5pc-H", 2, 0xA4E5).as_deref(), Some("文"));
        assert_eq!(text("GBK-EUC-H", 2, 0xD6D0).as_deref(), Some("中"));
        assert_eq!(text("GB-EUC-H", 2, 0xCEC4).as_deref(), Some("文"));
        assert_eq!(text("90ms-RKSJ-H", 2, 0x93FA).as_deref(), Some("日"));
        assert_eq!(text("90ms-RKSJ-H", 1, 0x41).as_deref(), Some("A"));
        assert_eq!(text("EUC-H", 2, 0xC6FC).as_deref(), Some("日"));
        assert_eq!(text("H", 2, 0x467C).as_deref(), Some("日"));
        assert_eq!(text("V", 2, 0x467C).as_deref(), Some("日"));
        assert_eq!(text("KSCms-UHC-H", 2, 0xC7D1).as_deref(), Some("한"));
        assert_eq!(text("KSC-EUC-H", 2, 0xB1DB).as_deref(), Some("글"));
        // A code outside every range, and a length no range has.
        assert_eq!(text("ETen-B5-H", 2, 0xFFFF), None);
        assert_eq!(text("ETen-B5-H", 3, 0xA4A4), None);
        assert!(encoding(b"Identity-H").is_none() && encoding(b"NoSuch-V").is_none());
    }

    #[test]
    fn characters_outside_the_bmp_are_read() {
        // Adobe-Japan1 CID 13706 is U+20B9F (𠮟).
        let j = collection(b"Japan1").unwrap();
        let found = j.extras.iter().any(|&(cid, cp)| j.text(u32::from(cid)) == char::from_u32(cp).map(String::from));
        assert!(found && !j.extras.is_empty());
    }
}
