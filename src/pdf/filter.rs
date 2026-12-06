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
}
