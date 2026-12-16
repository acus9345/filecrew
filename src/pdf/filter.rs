//! Stream filters, for the two kinds of stream the reader needs: the
//! cross-reference stream and object streams. Only what those use is read:
//! no filter, or one `/FlateDecode` with an optional PNG predictor. Anything
//! else (LZW, ASCII filters, a chain of filters, a TIFF predictor) is refused.
//!
//! The input is hostile, so inflating is capped (a few kilobytes can claim
//! gigabytes), predictor sizes are checked before anything is allocated, and
//! nothing here panics.

use super::lex::{Dict, Obj, Val};
use anyhow::{Result, anyhow, bail};
use std::io::Read;

/// Most bytes one stream may inflate to.
pub const MAX_DECODED: usize = 32 << 20;
/// Most `/Columns` x `/Colors` bytes in one predictor row.
const MAX_ROW: usize = 1 << 24;

/// The bytes of a stream whose raw (still encoded) data is `raw`, decoded as
/// its dictionary says. The result is at most `limit` bytes.
pub fn decode(raw: &[u8], dict: &Dict, limit: usize) -> Result<Vec<u8>> {
    let filters = filter_names(dict.get("Filter"))?;
    match filters.as_slice() {
        [] => {
            if raw.len() > limit {
                bail!("{}", too_big(limit));
            }
            Ok(raw.to_vec())
        }
        [f] if f.as_slice() == b"FlateDecode" => {
            let parms = Parms::of(dict)?;
            let data = inflate(raw, limit)?;
            parms.undo(data)
        }
        [f] => bail!("stream filter /{} isn't supported; filecrew reads only FlateDecode", String::from_utf8_lossy(f)),
        _ => bail!("a stream with several filters isn't supported"),
    }
}

/// Most filters in one content stream's chain.
const MAX_CHAIN: usize = 4;

/// The data of a page content stream (or a font's ToUnicode map), for reading
/// text only. Unlike [`decode`] it takes a chain of filters and the common
/// ones besides FlateDecode (LZW, ASCIIHex, ASCII85, RunLength), and it keeps
/// what a damaged deflate stream yields before the damage. Image filters
/// (DCT, JPX, JBIG2, CCITT) are refused: they never hold text.
pub fn decode_content(raw: &[u8], dict: &Dict, limit: usize) -> Result<Vec<u8>> {
    let filters = filter_names(dict.get("Filter"))?;
    if filters.len() > MAX_CHAIN {
        bail!("a stream has {} filters; filecrew reads at most {MAX_CHAIN}", filters.len());
    }
    if filters.is_empty() && raw.len() > limit {
        bail!("{}", too_big(limit));
    }
    let mut data = raw.to_vec();
    for f in &filters {
        data = match f.as_slice() {
            b"FlateDecode" | b"Fl" => inflate_lenient(&data, limit)?,
            b"LZWDecode" | b"LZW" => lzw(&data, limit, early_change(dict))?,
            b"ASCIIHexDecode" | b"AHx" => ascii_hex(&data),
            b"ASCII85Decode" | b"A85" => ascii85(&data)?,
            b"RunLengthDecode" | b"RL" => run_length(&data, limit)?,
            other => bail!("stream filter /{} isn't supported for text", String::from_utf8_lossy(other)),
        };
        if data.len() > limit {
            bail!("{}", too_big(limit));
        }
    }
    // A predictor on a content stream is rare; it is only undone where the
    // reader already understands it: one FlateDecode or LZWDecode filter.
    if let [f] = filters.as_slice()
        && matches!(f.as_slice(), b"FlateDecode" | b"Fl" | b"LZWDecode" | b"LZW")
    {
        data = Parms::of(dict)?.undo(data)?;
    }
    Ok(data)
}

/// `/EarlyChange` of an LZW stream (default 1).
fn early_change(dict: &Dict) -> bool {
    let parms = dict.get("DecodeParms").or_else(|| dict.get("DP"));
    let d = match parms.map(|o| &o.val) {
        Some(Val::Dict(d)) => Some(d),
        Some(Val::Array(a)) => a.iter().find_map(|o| o.dict()),
        _ => None,
    };
    d.and_then(|d| d.get("EarlyChange")).and_then(Obj::int) != Some(0)
}

/// Inflate, keeping whatever comes out before a damaged or truncated end.
fn inflate_lenient(raw: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut dec = flate2::read::ZlibDecoder::new(raw).take(limit as u64 + 1);
    let mut buf = [0u8; 16 << 10];
    loop {
        match dec.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                if out.is_empty() {
                    bail!("damaged PDF: a compressed stream does not inflate ({e})");
                }
                break;
            }
        }
    }
    if out.len() > limit {
        bail!("{}", too_big(limit));
    }
    Ok(out)
}

fn lzw(raw: &[u8], limit: usize, early: bool) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    // Each entry is (prefix code, last byte, length); 0..=255 are the bytes.
    let mut table: Vec<(u16, u8, u32)> = (0..=255u8).map(|b| (u16::MAX, b, 1)).collect();
    table.push((0, 0, 0)); // 256 clear
    table.push((0, 0, 0)); // 257 end
    let mut width = 9u32;
    let (mut acc, mut nbits) = (0u32, 0u32);
    let mut prev: Option<u16> = None;
    let mut entry = Vec::new();
    let emit = |code: u16, table: &[(u16, u8, u32)], entry: &mut Vec<u8>| {
        entry.clear();
        let mut c = code;
        loop {
            let (p, b, _) = table[usize::from(c)];
            entry.push(b);
            if p == u16::MAX {
                break;
            }
            c = p;
        }
        entry.reverse();
    };
    for &byte in raw {
        acc = (acc << 8) | u32::from(byte);
        nbits += 8;
        while nbits >= width {
            nbits -= width;
            let code = ((acc >> nbits) & ((1 << width) - 1)) as u16;
            acc &= (1 << nbits) - 1;
            match code {
                256 => {
                    table.truncate(258);
                    width = 9;
                    prev = None;
                    continue;
                }
                257 => return Ok(out),
                _ => {}
            }
            let first;
            if usize::from(code) < table.len() && table[usize::from(code)].2 > 0 {
                emit(code, &table, &mut entry);
                first = entry[0];
            } else if usize::from(code) == table.len() {
                let Some(p) = prev else { bail!("damaged PDF: an LZW stream is corrupt") };
                emit(p, &table, &mut entry);
                first = entry[0];
                entry.push(first);
            } else {
                bail!("damaged PDF: an LZW stream is corrupt");
            }
            out.extend_from_slice(&entry);
            if out.len() > limit {
                bail!("{}", too_big(limit));
            }
            if let Some(p) = prev
                && table.len() < 4096
            {
                let len = table[usize::from(p)].2 + 1;
                table.push((p, first, len));
            }
            prev = Some(code);
            let next = table.len() + usize::from(early);
            width = match next {
                n if n >= 2048 => 12,
                n if n >= 1024 => 11,
                n if n >= 512 => 10,
                _ => 9,
            };
        }
    }
    Ok(out)
}

fn ascii_hex(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2);
    let mut half: Option<u8> = None;
    for &b in raw {
        if b == b'>' {
            break;
        }
        let v = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        match half.take() {
            Some(h) => out.push(h << 4 | v),
            None => half = Some(v),
        }
    }
    if let Some(h) = half {
        out.push(h << 4);
    }
    out
}

fn ascii85(raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 4 / 5);
    let mut group = [0u8; 5];
    let mut n = 0;
    let body = raw.strip_prefix(b"<~").unwrap_or(raw);
    for &b in body {
        match b {
            b'~' => break,
            b'z' if n == 0 => out.extend_from_slice(&[0; 4]),
            b'!'..=b'u' => {
                group[n] = b - b'!';
                n += 1;
                if n == 5 {
                    let v = group.iter().fold(0u64, |a, &d| a * 85 + u64::from(d));
                    let v = u32::try_from(v).map_err(|_| anyhow!("damaged PDF: an ASCII85 stream is corrupt"))?;
                    out.extend_from_slice(&v.to_be_bytes());
                    n = 0;
                }
            }
            _ => {}
        }
    }
    if n > 1 {
        for d in group.iter_mut().skip(n) {
            *d = 84;
        }
        let v = group.iter().fold(0u64, |a, &d| a * 85 + u64::from(d));
        let v = u32::try_from(v).map_err(|_| anyhow!("damaged PDF: an ASCII85 stream is corrupt"))?;
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    Ok(out)
}

fn run_length(raw: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let len = raw[i];
        i += 1;
        match len {
            128 => break,
            0..=127 => {
                let end = (i + usize::from(len) + 1).min(raw.len());
                out.extend_from_slice(&raw[i..end]);
                i = end;
            }
            _ => {
                let Some(&b) = raw.get(i) else { break };
                out.extend(std::iter::repeat_n(b, 257 - usize::from(len)));
                i += 1;
            }
        }
        if out.len() > limit {
            bail!("{}", too_big(limit));
        }
    }
    Ok(out)
}

fn too_big(limit: usize) -> String {
    format!(
        "a compressed stream in this PDF expands to more than {} MiB (or the PDF's streams do in total); filecrew won't unpack it",
        limit >> 20
    )
}

/// `/Filter`: absent, one name, or an array of names.
fn filter_names(o: Option<&Obj>) -> Result<Vec<Vec<u8>>> {
    let Some(o) = o else { return Ok(Vec::new()) };
    match &o.val {
        Val::Null => Ok(Vec::new()),
        Val::Name(n) => Ok(vec![n.clone()]),
        Val::Array(items) => {
            let mut out = Vec::new();
            for it in items {
                match it.name() {
                    Some(n) => out.push(n.to_vec()),
                    None => bail!("a stream's /Filter array holds something that is not a filter name"),
                }
            }
            Ok(out)
        }
        _ => bail!("a stream's /Filter is not a name or an array; filecrew can't read it"),
    }
}

fn inflate(raw: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    // One byte past the limit tells "exactly the limit" from "more".
    let mut dec = flate2::read::ZlibDecoder::new(raw).take(limit as u64 + 1);
    dec.read_to_end(&mut out).map_err(|e| anyhow!("damaged PDF: a compressed stream does not inflate ({e})"))?;
    if out.len() > limit {
        bail!("{}", too_big(limit));
    }
    Ok(out)
}

/// `/DecodeParms` of a FlateDecode stream.
struct Parms {
    predictor: i64,
    columns: i64,
    colors: i64,
    bits: i64,
}

impl Parms {
    fn of(dict: &Dict) -> Result<Parms> {
        let mut p = Parms { predictor: 1, columns: 1, colors: 1, bits: 8 };
        let Some(o) = dict.get("DecodeParms").or_else(|| dict.get("DP")) else { return Ok(p) };
        let d = match &o.val {
            Val::Null => return Ok(p),
            Val::Dict(d) => d,
            // One filter, so one entry: a dictionary or null.
            Val::Array(a) => match a.as_slice() {
                [one] => match &one.val {
                    Val::Null => return Ok(p),
                    Val::Dict(d) => d,
                    _ => bail!("a stream's /DecodeParms is not a dictionary; filecrew can't read it"),
                },
                _ => bail!("a stream's /DecodeParms array doesn't match its one filter"),
            },
            _ => bail!("a stream's /DecodeParms is not a direct dictionary; filecrew can't read it"),
        };
        let int = |key: &str, into: &mut i64| -> Result<()> {
            if let Some(v) = d.get(key) {
                match v.int() {
                    Some(i) => *into = i,
                    None => bail!("a stream's /DecodeParms /{key} is not an integer"),
                }
            }
            Ok(())
        };
        int("Predictor", &mut p.predictor)?;
        int("Columns", &mut p.columns)?;
        int("Colors", &mut p.colors)?;
        int("BitsPerComponent", &mut p.bits)?;
        Ok(p)
    }

    fn undo(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        match self.predictor {
            1 => Ok(data),
            10..=15 => {
                let (Ok(columns), Ok(colors)) = (usize::try_from(self.columns), usize::try_from(self.colors)) else {
                    bail!("a stream's predictor has a negative /Columns or /Colors");
                };
                if columns == 0 || colors == 0 || self.bits != 8 {
                    bail!("a stream's predictor needs /Columns of at least 1 and 8 bits per component; filecrew can't read this one");
                }
                png_undo(&data, columns, colors)
            }
            2 => bail!("a stream uses the TIFF predictor (/Predictor 2), which filecrew doesn't read"),
            n => bail!("a stream has /Predictor {n}, which is not one of 1, 2 or 10-15"),
        }
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i16::from(a), i16::from(b), i16::from(c));
    let p = ia + ib - ic;
    let (pa, pb, pc) = ((p - ia).abs(), (p - ib).abs(), (p - ic).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Undo the PNG predictors: every row is a tag byte (0 none, 1 sub, 2 up,
/// 3 average, 4 Paeth) and `columns * colors` bytes.
fn png_undo(data: &[u8], columns: usize, colors: usize) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let row = columns.checked_mul(colors).filter(|&r| r <= MAX_ROW).ok_or_else(|| anyhow!("a stream's predictor rows are too wide"))?;
    let stride = row + 1;
    // Checked before `prev` and `cur` are allocated: a row can't be longer than the data.
    if !data.len().is_multiple_of(stride) {
        bail!("damaged PDF: a stream's predictor data is not a whole number of rows");
    }
    let mut out = Vec::with_capacity(data.len() - data.len() / stride);
    let mut prev = vec![0u8; row];
    let mut cur = vec![0u8; row];
    for chunk in data.chunks_exact(stride) {
        let (tag, src) = (chunk[0], &chunk[1..]);
        if tag > 4 {
            bail!("damaged PDF: a stream's predictor row has the unknown tag {tag}");
        }
        for i in 0..row {
            let a = if i >= colors { cur[i - colors] } else { 0 };
            let b = prev[i];
            let c = if i >= colors { prev[i - colors] } else { 0 };
            let add = match tag {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                _ => paeth(a, b, c),
            };
            cur[i] = src[i].wrapping_add(add);
        }
        out.extend_from_slice(&cur);
        std::mem::swap(&mut prev, &mut cur);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::lex::parse_all;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn zip(b: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn dict(src: &str) -> Dict {
        parse_all(src.as_bytes()).unwrap().dict().unwrap().clone()
    }

    #[test]
    fn no_filter_and_flate() {
        assert_eq!(decode(b"abc", &dict("<<>>"), 10).unwrap(), b"abc");
        assert!(decode(b"abcdef", &dict("<<>>"), 3).is_err());
        let z = zip(b"hello hello hello");
        assert_eq!(decode(&z, &dict("<</Filter/FlateDecode>>"), 100).unwrap(), b"hello hello hello");
        assert_eq!(decode(&z, &dict("<</Filter[/FlateDecode]>>"), 100).unwrap(), b"hello hello hello");
        assert!(decode(&z, &dict("<</Filter/FlateDecode>>"), 5).is_err(), "over the limit");
        // Exactly the limit is fine.
        assert_eq!(decode(&z, &dict("<</Filter/FlateDecode>>"), 17).unwrap().len(), 17);
    }

    #[test]
    fn refused_filters() {
        for src in [
            "<</Filter/LZWDecode>>",
            "<</Filter/ASCII85Decode>>",
            "<</Filter[/ASCIIHexDecode/FlateDecode]>>",
            "<</Filter[/FlateDecode/FlateDecode]>>",
            "<</Filter 5>>",
            "<</Filter[5]>>",
            "<</Filter/FlateDecode/DecodeParms 7 0 R>>",
            "<</Filter/FlateDecode/DecodeParms[<<>><<>>]>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor 2>>>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor 9>>>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 0>>>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns -3>>>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 4/BitsPerComponent 4>>>>",
            "<</Filter/FlateDecode/DecodeParms<</Predictor/x>>>>",
        ] {
            let z = zip(&[0, 1, 2, 3, 4]);
            assert!(decode(&z, &dict(src), 1000).is_err(), "accepted {src}");
        }
        assert!(decode(b"not zlib at all", &dict("<</Filter/FlateDecode>>"), 1000).is_err());
    }

    #[test]
    fn png_predictors_round_trip() {
        // Four rows of four bytes, one per tag; the expected rows are worked out by hand.
        let rows: [[u8; 4]; 4] = [[10, 20, 30, 40], [11, 22, 33, 44], [5, 6, 7, 8], [100, 90, 80, 70]];
        let mut enc = Vec::new();
        let mut prev = [0u8; 4];
        for (tag, row) in rows.iter().enumerate() {
            enc.push(tag as u8 + 1);
            for i in 0..4 {
                let a = if i >= 1 { row[i - 1] } else { 0 };
                let b = prev[i];
                let c = if i >= 1 { prev[i - 1] } else { 0 };
                let p = match tag + 1 {
                    1 => a,
                    2 => b,
                    3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                    _ => paeth(a, b, c),
                };
                enc.push(row[i].wrapping_sub(p));
            }
            prev = *row;
        }
        let z = zip(&enc);
        let d = dict("<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 4>>>>");
        let want: Vec<u8> = rows.iter().flatten().copied().collect();
        assert_eq!(decode(&z, &d, 1000).unwrap(), want);
        // Tag 0 and a multi-colour row (bytes per pixel 2).
        let z = zip(&[0, 1, 2, 3, 4, 1, 1, 1, 1, 1]);
        let d = dict("<</Filter/FlateDecode/DecodeParms<</Predictor 15/Columns 2/Colors 2>>>>");
        assert_eq!(decode(&z, &d, 1000).unwrap(), [1, 2, 3, 4, 1, 1, 2, 2]);
    }

    #[test]
    fn hostile_predictor_data() {
        let d = dict("<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 4>>>>");
        // Not a whole number of rows.
        assert!(decode(&zip(&[2, 1, 1, 1, 1, 2, 1]), &d, 1000).is_err());
        // An unknown tag.
        assert!(decode(&zip(&[9, 1, 1, 1, 1]), &d, 1000).is_err());
        // A row far wider than the data, or than the cap: refused before allocating.
        let wide = dict("<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 2000000000/Colors 2000000000>>>>");
        assert!(decode(&zip(&[2, 1, 1, 1, 1]), &wide, 1000).is_err());
        let wide = dict("<</Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 9223372036854775807>>>>");
        assert!(decode(&zip(&[2, 1, 1, 1, 1]), &wide, 1000).is_err());
        // Empty data is empty.
        assert!(decode(&zip(&[]), &d, 1000).unwrap().is_empty());
    }

    #[test]
    fn an_inflate_bomb_stops_at_the_limit() {
        let z = zip(&vec![0u8; 8 << 20]);
        assert!(z.len() < 100_000, "{}", z.len());
        let e = decode(&z, &dict("<</Filter/FlateDecode>>"), 1 << 20).unwrap_err().to_string();
        assert!(e.contains("expands to more than"), "{e}");
    }

    #[test]
    fn content_filters_decode() {
        let d = |f: &str| match parse_all(format!("<< /Filter {f} >>").as_bytes()).unwrap().val {
            Val::Dict(d) => d,
            _ => unreachable!(),
        };
        assert_eq!(decode_content(b"48656c6c6f>", &d("/ASCIIHexDecode"), 100).unwrap(), b"Hello");
        assert_eq!(decode_content(b"87cURD]i,\"Ebo80~>", &d("/A85"), 100).unwrap(), b"Hello World!");
        assert_eq!(decode_content(&[2, b'a', b'b', b'c', 254, b'x', 128], &d("/RunLengthDecode"), 100).unwrap(), b"abcxxx");
        // The LZW example from the PDF reference: 45 45 45 45 45 65 45 45 45 66.
        let lzw_in = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(decode_content(&lzw_in, &d("/LZWDecode"), 100).unwrap(), b"-----A---B");
        // A chain: ASCIIHex of a zlib stream.
        let z = zip(b"BT (Hi) Tj ET");
        let hex: String = z.iter().map(|b| format!("{b:02x}")).collect::<String>() + ">";
        assert_eq!(decode_content(hex.as_bytes(), &d("[/AHx /Fl]"), 100).unwrap(), b"BT (Hi) Tj ET");
        // A truncated deflate stream keeps what it decoded.
        let long = b"BT (Hello there) Tj ET ".repeat(200);
        let z = zip(&long);
        let cut = decode_content(&z[..z.len() - 8], &d("/FlateDecode"), 1 << 20).unwrap();
        assert!(!cut.is_empty() && long.starts_with(&cut));
        assert!(decode_content(b"x", &d("/DCTDecode"), 100).is_err());
        assert!(decode_content(&zip(&[0; 1000]), &d("/Fl"), 100).is_err());
        assert!(decode_content(&[b' '; 101], &d("null"), 100).is_err());
        assert_eq!(decode_content(b"BT ET", &d("null"), 100).unwrap(), b"BT ET");
    }
}
