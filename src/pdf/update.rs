//! The incremental update: changed objects are re-emitted as the original
//! bytes with only chosen spans replaced, new objects get numbers from the
//! old `/Size`, and a cross-reference section chains back to the old one with
//! `/Prev`: a classic table, or a cross-reference stream when the file's newest
//! section is one. An object that sat in an object stream is written out
//! again as a plain object. The original file is an exact prefix of the output.

use super::file::File;
use super::lex::Dict;
use anyhow::{Result, bail};
use std::collections::BTreeMap;

/// Largest offset a 10-digit cross-reference entry can hold.
const MAX_OFFSET: u64 = 9_999_999_999;
/// Highest object number an edit will use (a file whose `/Size` is past this is refused).
pub const MAX_OBJECT: u32 = 8_388_607;

/// Replace the bytes `start..end` of the original file with `text`.
#[derive(Debug, Clone)]
pub struct Splice {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Default)]
pub struct Updates {
    splices: BTreeMap<u32, Vec<Splice>>,
    objects: Vec<(u32, Vec<u8>)>,
    next: u32,
}

impl Updates {
    pub fn new(next: u32) -> Updates {
        Updates { next, ..Default::default() }
    }

    /// A fresh object number.
    pub fn alloc(&mut self) -> Result<u32> {
        let n = self.next;
        if n > MAX_OBJECT {
            bail!("PDF has no object numbers left (new ones must stay below {})", MAX_OBJECT + 1);
        }
        self.next = n + 1;
        Ok(n)
    }

    pub fn add_object(&mut self, num: u32, bytes: Vec<u8>) {
        self.objects.push((num, bytes));
    }

    pub fn splice(&mut self, num: u32, s: Splice) {
        self.splices.entry(num).or_default().push(s);
    }

    /// Give `key` of `dict` (a dictionary inside object `num`) the value
    /// `value`: over the old value's span, or as a new entry before `>>`.
    pub fn set_key(&mut self, num: u32, dict: &Dict, key: &str, value: &str) {
        let s = match dict.entry(key) {
            Some(e) => Splice { start: e.val.start, end: e.val.end, text: value.to_string() },
            None => Splice { start: dict.close, end: dict.close, text: format!(" /{key} {value}") },
        };
        self.splice(num, s);
        self.drop_dups(num, dict, key);
    }

    /// Delete the repeated copies of `key` in `dict` (see [`Dict::dups`]),
    /// for an edit that changes the first one.
    pub fn drop_dups(&mut self, num: u32, dict: &Dict, key: &str) {
        for d in dict.dups.iter().filter(|d| d.key == key.as_bytes()) {
            self.splice(num, Splice { start: d.key_start, end: d.val.end, text: String::new() });
        }
    }

    /// Delete `key` and its value from `dict`. Returns false if it had none.
    pub fn remove_key(&mut self, num: u32, dict: &Dict, key: &str) -> bool {
        match dict.entry(key) {
            Some(e) => {
                self.splice(num, Splice { start: e.key_start, end: e.val.end, text: String::new() });
                self.drop_dups(num, dict, key);
                true
            }
            None => false,
        }
    }

    /// The original bytes, then the update.
    pub fn write(self, file: &File) -> Result<Vec<u8>> {
        let buf = file.buf;
        let mut out = buf.to_vec();
        if !matches!(out.last(), Some(b'\n' | b'\r')) {
            out.push(b'\n');
        }
        let mut entries: Vec<(u32, u16, usize)> = Vec::new();
        for (num, mut splices) in self.splices {
            let ind = file.get(num)?;
            if ind.stream {
                bail!("internal error: object {num} has a stream and can't be re-emitted");
            }
            splices.sort_by_key(|s| (s.start, s.end));
            // An object that was inside an object stream becomes a plain
            // top-level object; the new cross-reference entry overrides the old one.
            let packed = ind.src.is_some();
            let src: &[u8] = ind.src.as_deref().map_or(buf, Vec::as_slice);
            let mut body = if packed { format!("{num} 0 obj\n").into_bytes() } else { Vec::new() };
            let mut at = ind.start;
            for s in &splices {
                if s.start < at || s.end < s.start || s.end > ind.end {
                    bail!("internal error: overlapping edits in object {num}");
                }
                body.extend_from_slice(&src[at..s.start]);
                body.extend_from_slice(s.text.as_bytes());
                at = s.end;
            }
            body.extend_from_slice(&src[at..ind.end]);
            if packed {
                body.extend_from_slice(b"\nendobj");
            }
            entries.push((num, ind.generation, out.len()));
            out.extend_from_slice(&body);
            out.push(b'\n');
        }
        for (num, bytes) in self.objects {
            entries.push((num, 0, out.len()));
            out.extend_from_slice(&bytes);
        }
        entries.sort_by_key(|e| e.0);
        if entries.windows(2).any(|w| w[0].0 == w[1].0) {
            bail!("internal error: an object was written twice");
        }
        if file.last_stream {
            write_xref_stream(out, entries, file)
        } else {
            write_xref_table(out, &entries, file)
        }
    }
}

/// Raw bytes, not text: /ID and /Info may hold binary strings. The trailer
/// (or, for a cross-reference stream, its dictionary) is parsed from the file.
fn trailer_raw<'f>(file: &'f File, key: &str) -> Option<&'f [u8]> {
    file.trailer.get(key).map(|o| &file.buf[o.start..o.end])
}

/// Append a classic cross-reference section and trailer.
fn write_xref_table(mut out: Vec<u8>, entries: &[(u32, u16, usize)], file: &File) -> Result<Vec<u8>> {
    let xref_at = out.len();
    if xref_at as u64 > MAX_OFFSET {
        bail!("PDF is too large for a classic cross-reference table");
    }
    out.extend_from_slice(b"xref\n");
    let mut i = 0;
    while i < entries.len() {
        let mut j = i + 1;
        while j < entries.len() && entries[j].0 == entries[j - 1].0 + 1 {
            j += 1;
        }
        out.extend_from_slice(format!("{} {}\n", entries[i].0, j - i).as_bytes());
        for &(_, generation, off) in &entries[i..j] {
            out.extend_from_slice(format!("{off:010} {generation:05} n \n").as_bytes());
        }
        i = j;
    }
    let size = entries.last().map_or(file.next_num, |e| e.0.saturating_add(1)).max(file.next_num);
    let Some(root) = trailer_raw(file, "Root") else { bail!("internal error: no /Root") };
    out.extend_from_slice(format!("trailer\n<</Size {size}/Root ").as_bytes());
    out.extend_from_slice(root);
    for key in ["Info", "ID"] {
        if let Some(v) = trailer_raw(file, key) {
            out.extend_from_slice(format!("/{key} ").as_bytes());
            out.extend_from_slice(v);
        }
    }
    out.extend_from_slice(format!("/Prev {}>>\nstartxref\n{xref_at}\n%%EOF\n", file.startxref).as_bytes());
    Ok(out)
}

/// Append a cross-reference stream (no filter) and `startxref`. The file's
/// newest section is a stream, so the update's is too: a classic table after
/// it would hide nothing but would not be what its writer used. The stream
/// object takes the next free number and lists itself.
fn write_xref_stream(mut out: Vec<u8>, mut entries: Vec<(u32, u16, usize)>, file: &File) -> Result<Vec<u8>> {
    let first_free = entries.last().map_or(Some(file.next_num), |e| e.0.checked_add(1)).map(|n| n.max(file.next_num));
    let Some(xnum) = first_free.filter(|&n| n < u32::MAX) else { bail!("PDF has no object number left for a cross-reference stream") };
    let xref_at = out.len();
    entries.push((xnum, 0, xref_at));
    // Entries are `1 offset generation`; the offset is as wide as the largest needs.
    let widest = entries.iter().map(|e| e.2).max().unwrap_or(0) as u64;
    let w = ((64 - widest.leading_zeros()).div_ceil(8) as usize).max(1);
    let mut data = Vec::with_capacity(entries.len() * (w + 3));
    let mut index = String::new();
    let mut i = 0;
    while i < entries.len() {
        let mut j = i + 1;
        while j < entries.len() && entries[j].0 == entries[j - 1].0 + 1 {
            j += 1;
        }
        index.push_str(&format!("{} {} ", entries[i].0, j - i));
        i = j;
    }
    for &(_, generation, off) in &entries {
        data.push(1);
        data.extend_from_slice(&(off as u64).to_be_bytes()[8 - w..]);
        data.extend_from_slice(&generation.to_be_bytes());
    }
    let Some(root) = trailer_raw(file, "Root") else { bail!("internal error: no /Root") };
    out.extend_from_slice(format!("{xnum} 0 obj\n<</Type/XRef/Size {}/W[1 {w} 2]/Index[{}]/Root ", xnum + 1, index.trim_end()).as_bytes());
    out.extend_from_slice(root);
    for key in ["Info", "ID"] {
        if let Some(v) = trailer_raw(file, key) {
            out.extend_from_slice(format!("/{key} ").as_bytes());
            out.extend_from_slice(v);
        }
    }
    out.extend_from_slice(format!("/Prev {}/Length {}>>\nstream\n", file.startxref, data.len()).as_bytes());
    out.extend_from_slice(&data);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    Ok(out)
}
