//! The incremental update: changed objects are re-emitted as the original
//! bytes with only chosen spans replaced, new objects get numbers from the
//! old `/Size`, and a classic cross-reference section chains back to the old
//! one with `/Prev`. The original file is an exact prefix of the output.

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
    }

    /// Delete `key` and its value from `dict`. Returns false if it had none.
    pub fn remove_key(&mut self, num: u32, dict: &Dict, key: &str) -> bool {
        match dict.entry(key) {
            Some(e) => {
                self.splice(num, Splice { start: e.key_start, end: e.val.end, text: String::new() });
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
            let mut body = Vec::new();
            let mut at = ind.start;
            for s in &splices {
                if s.start < at || s.end < s.start || s.end > ind.end {
                    bail!("internal error: overlapping edits in object {num}");
                }
                body.extend_from_slice(&buf[at..s.start]);
                body.extend_from_slice(s.text.as_bytes());
                at = s.end;
            }
            body.extend_from_slice(&buf[at..ind.end]);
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
        // Raw bytes, not text: /ID and /Info may hold binary strings.
        let raw = |k: &str| file.trailer.get(k).map(|o| &buf[o.start..o.end]);
        let Some(root) = raw("Root") else { bail!("internal error: no /Root") };
        out.extend_from_slice(format!("trailer
<</Size {size}/Root ").as_bytes());
        out.extend_from_slice(root);
        for key in ["Info", "ID"] {
            if let Some(v) = raw(key) {
                out.extend_from_slice(format!("/{key} ").as_bytes());
                out.extend_from_slice(v);
            }
        }
        out.extend_from_slice(format!("/Prev {}>>
startxref
{xref_at}
%%EOF
", file.startxref).as_bytes());
        Ok(out)
    }
}
