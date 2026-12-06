//! Helpers shared by the integration tests (`mod common;` in each test file).
//!
//! The ZIP-package helpers (`entries`, `edit`, `Edited`, `assert_confined`)
//! work for every package format: docx, xlsx, pptx, odt, ods. A PDF is not a
//! package, so its tests compare raw bytes and use only the generic ones
//! (`tmp_copy`, `no_temp_files`, `set_readonly`, `assert_unchanged_on_error`).
//!
//! Each test file uses a different subset, so unused helpers are expected.
#![allow(dead_code)]

pub mod stress;

use filecrew::pkg::{Changes, Package};
use filecrew::xml::Doc;
use filecrew::{DoOpts, SeeOpts};
use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

/// One ZIP entry: its name, compressed bytes as stored, and decompressed bytes.
pub struct Entry {
    pub name: String,
    pub raw: Vec<u8>,
    pub data: Vec<u8>,
}

pub fn entries(bytes: &[u8]) -> Vec<Entry> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = Vec::new();
    for i in 0..z.len() {
        let (name, raw) = {
            let mut f = z.by_index_raw(i).unwrap();
            let mut raw = Vec::new();
            f.read_to_end(&mut raw).unwrap();
            (f.name().unwrap().to_string(), raw)
        };
        let mut data = Vec::new();
        z.by_index(i).unwrap().read_to_end(&mut data).unwrap();
        out.push(Entry { name, raw, data });
    }
    out
}

/// A copy of a fixture in a fresh temp folder, under the fixture's file name.
pub fn tmp_copy(fixture: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join(Path::new(fixture).file_name().unwrap());
    std::fs::copy(fixture, &dest).unwrap();
    (dir, dest)
}

/// No `.filecrew-*.tmp` file is left in `dir` (saves go through a temp file).
pub fn no_temp_files(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".filecrew-"))
        .collect();
    assert!(left.is_empty(), "temp files left behind: {left:?}");
}

pub fn set_readonly(path: &Path, on: bool) {
    let mut p = std::fs::metadata(path).unwrap().permissions();
    p.set_readonly(on);
    std::fs::set_permissions(path, p).unwrap();
}

/// `see --full` as lines.
pub fn see_full(path: &Path) -> Vec<String> {
    let opts = SeeOpts { full: true, ..Default::default() };
    filecrew::see(path, &opts).unwrap().lines().map(str::to_string).collect()
}

/// Before and after of one saved edit of a package file.
pub struct Edited {
    pub reply: String,
    pub before: Vec<Entry>,
    pub after: Vec<Entry>,
    pub see_before: Vec<String>,
    pub see_after: Vec<String>,
}

impl Edited {
    pub fn part<'a>(v: &'a [Entry], name: &str) -> &'a Entry {
        v.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no part {name}"))
    }
    /// Parts whose decompressed bytes differ (or that were dropped).
    pub fn changed_parts(&self) -> BTreeSet<String> {
        let mut s = BTreeSet::new();
        for b in &self.before {
            match self.after.iter().find(|a| a.name == b.name) {
                Some(a) if a.data == b.data => {}
                _ => {
                    s.insert(b.name.clone());
                }
            }
        }
        s
    }
    /// Untouched parts: identical compressed bytes, same order.
    pub fn assert_untouched_raw(&self) {
        let changed = self.changed_parts();
        let order_before: Vec<&str> =
            self.before.iter().map(|e| e.name.as_str()).filter(|n| self.after.iter().any(|a| a.name == *n)).collect();
        let order_after: Vec<&str> = self.after.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(order_before, order_after, "entry order changed");
        for b in &self.before {
            if changed.contains(&b.name) {
                continue;
            }
            let a = Self::part(&self.after, &b.name);
            assert!(a.raw == b.raw, "{} was re-compressed", b.name);
        }
    }
    /// The differing bytes of `part` lie inside one `<local>` element of the original.
    pub fn assert_confined(&self, part: &str, local: &str) {
        let old = &Self::part(&self.before, part).data;
        let new = &Self::part(&self.after, part).data;
        let pre = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
        let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (start, end) = (pre, old.len() - suf);
        let doc = Doc::parse(old).unwrap();
        let inside = (0..doc.nodes.len()).find(|&i| {
            let n = doc.node(i);
            n.local() == local && n.start <= start && end <= n.end
        });
        assert!(
            inside.is_some(),
            "{part}: change at bytes {start}..{end} is not inside one <{local}>:\n old: {}\n new: {}",
            String::from_utf8_lossy(&old[start.saturating_sub(40)..(end + 40).min(old.len())]),
            String::from_utf8_lossy(&new[start.saturating_sub(40)..(new.len() - suf + 40).min(new.len())])
        );
    }
    /// `see --full` lines that were removed and added by the edit.
    pub fn see_diff(&self) -> (Vec<String>, Vec<String>) {
        let removed = self.see_before.iter().filter(|l| !self.see_after.contains(l)).cloned().collect();
        let added = self.see_after.iter().filter(|l| !self.see_before.contains(l)).cloned().collect();
        (removed, added)
    }
}

/// Run `ops` on a copy of a package fixture and keep before/after views.
pub fn edit(fixture: &str, ops: &str) -> Edited {
    let (_dir, path) = tmp_copy(fixture);
    let before_bytes = std::fs::read(&path).unwrap();
    let see_before = see_full(&path);
    let reply = filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap();
    let after_bytes = std::fs::read(&path).unwrap();
    // Reopens as a package and as a document.
    Package::from_bytes(after_bytes.clone()).unwrap();
    let see_after = see_full(&path);
    no_temp_files(path.parent().unwrap());
    Edited { reply, before: entries(&before_bytes), after: entries(&after_bytes), see_before, see_after }
}

pub fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// `ops` fail with an error containing `msg`, and the file is left as it was.
pub fn assert_unchanged_on_error(fixture: &str, ops: &str, msg: &str) {
    let (_dir, path) = tmp_copy(fixture);
    let before = std::fs::read(&path).unwrap();
    let err = filecrew::run_do(&path, ops, &DoOpts { dry: false, out: None }).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains(msg), "error was: {text}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "file changed after a failed batch");
}

/// Rebuilding a package with no changes gives back every entry byte for byte.
pub fn assert_rebuild_identical(fixture: &str) {
    let bytes = std::fs::read(fixture).unwrap();
    let pkg = Package::from_bytes(bytes.clone()).unwrap();
    let out = pkg.rebuild(&Changes::default()).unwrap();
    let (a, b) = (entries(&bytes), entries(&out));
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.name, y.name);
        assert!(x.raw == y.raw && x.data == y.data, "{fixture}: {} differs", x.name);
    }
}
