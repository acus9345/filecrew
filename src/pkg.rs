//! OOXML package (ZIP) access and atomic, byte-preserving save.
//!
//! Untouched entries are copied with `raw_copy_file`, so their compressed
//! bytes, CRC and timestamps are exactly what was in the original.

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zip::ZipArchive;
use zip::write::SimpleFileOptions;

type Archive = ZipArchive<Cursor<Arc<[u8]>>>;

/// Largest uncompressed part filecrew will read.
const MAX_PART: u64 = 1 << 30;
/// Largest file filecrew will read into memory.
const MAX_FILE: u64 = 1 << 30;

/// The file's bytes plus its parsed ZIP directory. Cloning the archive is
/// cheap (shared bytes and metadata), so reads don't re-parse the directory.
pub struct Package {
    zip: Archive,
    len: usize,
}

#[derive(Default)]
pub struct Changes {
    pub replaced: BTreeMap<String, Vec<u8>>,
    pub removed: BTreeSet<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.replaced.is_empty() && self.removed.is_empty()
    }
}

/// Read a whole file; the error names the path. Package formats go through
/// [`Package::open`], PDF (not a package) reads its bytes with this.
pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    let read = || -> std::io::Result<Option<Vec<u8>>> {
        let file = std::fs::File::open(path)?;
        // The size is checked before anything is allocated, and the read itself
        // is capped in case the file grows meanwhile.
        let len = file.metadata()?.len();
        if len > MAX_FILE {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        Ok((bytes.len() as u64 <= MAX_FILE).then_some(bytes))
    };
    match read().with_context(|| format!("can't read {}", path.display()))? {
        Some(bytes) => Ok(bytes),
        None => bail!("{} is larger than 1 GiB; filecrew won't load it", path.display()),
    }
}

impl Package {
    pub fn open(path: &Path) -> Result<Package> {
        Package::from_bytes(read_file(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Package> {
        if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
            bail!("this is not a ZIP package: it is password-protected or an old binary .doc/.xls file");
        }
        let len = bytes.len();
        let zip = ZipArchive::new(Cursor::new(Arc::from(bytes))).context("not a valid ZIP/OOXML package")?;
        Ok(Package { zip, len })
    }

    /// Part names are case-insensitive in OPC, so fall back to that.
    fn index(&self, name: &str) -> Option<usize> {
        self.zip
            .index_for_name(name)
            .or_else(|| (0..self.zip.len()).find(|&i| self.zip.name_for_index(i).is_some_and(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(name)))))
    }

    pub fn has(&self, name: &str) -> bool {
        self.index(name).is_some()
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let i = self.index(name).with_context(|| format!("package has no part {name}"))?;
        let mut zip = self.zip.clone();
        let f = zip.by_index(i)?;
        // The declared size comes from the file, so don't trust it for the
        // allocation, and stop at MAX_PART bytes (ZIP bombs).
        let mut out = Vec::with_capacity((f.size() as usize).min(64 << 20));
        f.take(MAX_PART + 1).read_to_end(&mut out)?;
        if out.len() as u64 > MAX_PART {
            bail!("part {name} is larger than {} MB uncompressed", MAX_PART >> 20);
        }
        Ok(out)
    }

    pub fn read_opt(&self, name: &str) -> Result<Option<Vec<u8>>> {
        if self.has(name) { self.read(name).map(Some) } else { Ok(None) }
    }

    /// The name entry `name` has in the ZIP, which can differ from the
    /// relationship target in case (see [`Package::index`]).
    fn stored_name(&self, name: &str) -> Result<String> {
        let i = self.index(name).with_context(|| format!("package has no part {name}"))?;
        Ok(self.zip.name_for_index(i).transpose()?.map_or_else(|| name.to_string(), |n| n.to_string()))
    }

    /// Build the new package bytes: original entry order, raw copies for
    /// everything not in `changes`. The result is reopened and every
    /// replaced entry decompressed before it is returned.
    pub fn rebuild(&self, changes: &Changes) -> Result<Vec<u8>> {
        let mut zip = self.zip.clone();
        let replaced: BTreeMap<String, &[u8]> =
            changes.replaced.iter().map(|(n, d)| Ok((self.stored_name(n)?, d.as_slice()))).collect::<Result<_>>()?;
        let removed: BTreeSet<String> = changes.removed.iter().map(|n| self.stored_name(n)).collect::<Result<_>>()?;
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::with_capacity(self.len + 4096)));
        let mut kept = 0;
        for i in 0..zip.len() {
            let f = zip.by_index_raw(i)?;
            let name = f.name()?.to_string();
            if removed.contains(&name) {
                continue;
            }
            kept += 1;
            match replaced.get(&name) {
                Some(&data) => {
                    let mut opts = SimpleFileOptions::default()
                        .compression_method(match f.compression() {
                            zip::CompressionMethod::Stored => zip::CompressionMethod::Stored,
                            _ => zip::CompressionMethod::Deflated,
                        })
                        .large_file(data.len() as u64 >= u32::MAX as u64);
                    if let Some(t) = f.last_modified() {
                        opts = opts.last_modified_time(t);
                    }
                    drop(f);
                    w.start_file(name, opts)?;
                    w.write_all(data)?;
                }
                None => w.raw_copy_file(f)?,
            }
        }
        let out = w.finish()?.into_inner();
        verify(&out, kept, &replaced)?;
        Ok(out)
    }
}

fn verify(bytes: &[u8], entries: usize, replaced: &BTreeMap<String, &[u8]>) -> Result<()> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).context("internal error: rebuilt ZIP is invalid")?;
    if zip.len() != entries {
        bail!("internal error: rebuilt ZIP has {} entries, expected {entries}", zip.len());
    }
    for (name, data) in replaced {
        let mut f = zip.by_name(name)?;
        let mut got = Vec::with_capacity(data.len());
        f.read_to_end(&mut got)
            .with_context(|| format!("internal error: rebuilt entry {name} is unreadable"))?;
        if got != *data {
            bail!("internal error: rebuilt entry {name} doesn't match");
        }
    }
    Ok(())
}

/// Most symbolic links `atomic_write` follows before giving up (as Linux does).
const MAX_LINK_HOPS: usize = 40;

/// Windows hidden and system attribute bits, the ones a save keeps.
#[cfg(windows)]
const KEPT_ATTRS: u32 = 0x2 | 0x4;

fn parent_dir(p: &Path) -> &Path {
    p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Follow `path` through symbolic links to the file that really holds the
/// bytes (a missing end of the chain is fine: it gets created). Not
/// `canonicalize`: on Windows that adds a `\\?\` prefix.
fn resolve_links(path: &Path) -> Result<PathBuf> {
    let mut cur = path.to_path_buf();
    let mut hops = 0;
    while std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
        if hops == MAX_LINK_HOPS {
            bail!(
                "{} is a symbolic link that loops or has more than {MAX_LINK_HOPS} links; save to another path. The original is unchanged.",
                path.display()
            );
        }
        hops += 1;
        let to = std::fs::read_link(&cur).with_context(|| format!("can't follow the link {}", cur.display()))?;
        // A relative target is relative to the folder holding the link.
        cur = parent_dir(&cur).join(to);
    }
    Ok(cur)
}

/// Write `bytes` to `dest` atomically: temp file in the same folder, flush,
/// then rename over `dest`.
///
/// The save keeps what a plain overwrite would: if `dest` is a symbolic link
/// the link stays and its target is replaced; the original's permissions are
/// kept (Unix mode bits; on Windows the read-only, hidden and system flags).
/// A read-only original is refused rather than overwritten. Owner, ACLs and
/// extended attributes are not carried over.
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<()> {
    let target = resolve_links(dest)?;
    let dir = parent_dir(&target);
    let existing = std::fs::metadata(&target).ok().filter(|m| m.is_file());
    if existing.as_ref().is_some_and(|m| m.permissions().readonly()) {
        bail!(
            "{} is read-only; clear it or save to another path. The original is unchanged.",
            dest.display()
        );
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        // `tempfile`'s own `persist` resets a file's attributes, so the temp
        // file is created with them and moved with `fs::rename` instead.
        if let Some(m) = &existing {
            opts.attributes(m.file_attributes() & KEPT_ATTRS);
        }
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".filecrew-")
        .suffix(".tmp")
        .make_in(dir, |p| opts.open(p))
        .with_context(|| format!("can't create a temp file in {}", dir.display()))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    // On Windows the only permission bit is read-only (refused above) and
    // hidden/system were set at creation; writing all attribute bits back
    // can fail on cloud-synced files, so this is Unix only.
    #[cfg(unix)]
    if let Some(m) = &existing {
        tmp.as_file().set_permissions(m.permissions())?;
    }
    // Dropping the `TempPath` removes the temp file if the rename fails.
    let tmp = tmp.into_temp_path();
    std::fs::rename(&tmp, &target).map_err(|e| {
        anyhow::anyhow!(
            "can't replace {} ({e}); is it open in another app? The original is unchanged.",
            dest.display()
        )
    })?;
    Ok(())
}

/// Resolve a relationship target relative to the part that owns the rels.
pub fn resolve(base_part: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = base_part.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Path of the `.rels` part for `part`, e.g. `xl/workbook.xml` →
/// `xl/_rels/workbook.xml.rels`.
pub fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

pub struct Rel {
    pub id: String,
    pub kind: String,
    pub target: String,
    pub external: bool,
}

pub fn read_rels(pkg: &Package, part: &str) -> Result<Vec<Rel>> {
    let path = rels_path(part);
    let Some(bytes) = pkg.read_opt(&path)? else {
        return Ok(Vec::new());
    };
    let doc = crate::xml::Doc::parse(&bytes)?;
    let mut out = Vec::new();
    for r in doc.children_named(doc.root, "Relationship") {
        let n = doc.node(r);
        let external = n.attr("TargetMode") == Some("External");
        let target = n.attr("Target").unwrap_or_default();
        out.push(Rel {
            id: n.attr("Id").unwrap_or_default().to_string(),
            kind: n.attr("Type").unwrap_or_default().to_string(),
            target: if external { target.to_string() } else { resolve(part, target) },
            external,
        });
    }
    Ok(out)
}

/// Target of the first relationship of `part` whose type ends with `suffix`.
pub fn rel_target(rels: &[Rel], suffix: &str) -> Option<String> {
    rels.iter()
        .find(|r| !r.external && r.kind.ends_with(suffix))
        .map(|r| r.target.clone())
}

/// The main part named by the package-level officeDocument relationship.
pub fn main_part(pkg: &Package) -> Result<String> {
    rel_target(&read_rels(pkg, "")?, "/officeDocument").context("package has no officeDocument relationship")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves() {
        assert_eq!(resolve("xl/workbook.xml", "worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve("xl/worksheets/sheet1.xml", "../tables/table1.xml"), "xl/tables/table1.xml");
        assert_eq!(resolve("", "word/document.xml"), "word/document.xml");
        assert_eq!(resolve("xl/workbook.xml", "/xl/styles.xml"), "xl/styles.xml");
        assert_eq!(rels_path("xl/workbook.xml"), "xl/_rels/workbook.xml.rels");
        assert_eq!(rels_path(""), "_rels/.rels");
    }
}
