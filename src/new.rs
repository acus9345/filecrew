//! `filecrew new`: create a blank document, optionally filled by a batch.
//!
//! The blank files in `src/blank/` were saved by real Word, Excel, PowerPoint
//! and LibreOffice and then stripped of everything about the machine that
//! made them (`src/blank/make-blank.ps1`). A new file is one of them with
//! fresh document properties, so apps open it like any file of their own.

use crate::{Format, SeeOpts, pkg};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn blank(fmt: Format) -> Option<&'static [u8]> {
    Some(match fmt {
        Format::Docx => include_bytes!("blank/blank.docx"),
        Format::Xlsx => include_bytes!("blank/blank.xlsx"),
        Format::Pptx => include_bytes!("blank/blank.pptx"),
        Format::Odt => include_bytes!("blank/blank.odt"),
        Format::Ods => include_bytes!("blank/blank.ods"),
        Format::Odp => include_bytes!("blank/blank.odp"),
        Format::Pdf => return None,
    })
}

/// `2026-12-18T09:30:00Z` for a count of seconds since 1970 (UTC).
fn iso_utc(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from a day count (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The document-properties part with the creation time filled in.
fn stamp(pkg: &pkg::Package, fmt: Format, now: &str) -> Result<(String, Vec<u8>)> {
    let odf = matches!(fmt, Format::Odt | Format::Ods | Format::Odp);
    let (part, before, add) = if odf {
        let now = now.trim_end_matches('Z');
        (
            "meta.xml",
            "</office:meta>",
            format!(
                "<meta:creation-date>{now}</meta:creation-date><dc:date>{now}</dc:date><meta:generator>filecrew/{}</meta:generator>",
                env!("CARGO_PKG_VERSION")
            ),
        )
    } else {
        (
            "docProps/core.xml",
            "</cp:coreProperties>",
            format!(
                "<dcterms:created xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:created><dcterms:modified xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:modified>"
            ),
        )
    };
    let text = String::from_utf8(pkg.read(part)?).context("internal error: blank file properties are not UTF-8")?;
    let at = text.rfind(before).with_context(|| format!("internal error: no {before} in the blank {part}"))?;
    Ok((part.to_string(), format!("{}{add}{}", &text[..at], &text[at..]).into_bytes()))
}

/// Create `path` as a blank document and run `ops` on it, if any. Never
/// overwrites: an existing path is an error. If an op fails, no file is made.
pub fn create(path: &Path, ops: Option<&str>, budget: usize) -> Result<String> {
    let fmt = crate::detect(path)?;
    let name = crate::display_name(path);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let bytes = match blank(fmt) {
        Some(b) if ext == fmt.ext() => b,
        _ => bail!(
            "filecrew can't create a .{ext} file; it creates .docx, .xlsx, .pptx, .odt, .ods and .odp"
        ),
    };
    if path.symlink_metadata().is_ok() {
        bail!("{name} already exists; new never overwrites a file. Use do to edit it, or pick another name.");
    }
    let pkg = pkg::Package::from_bytes(bytes.to_vec())?;
    let now = iso_utc(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    let (part, props) = stamp(&pkg, fmt, &now)?;
    let ops = ops.map(str::trim).filter(|o| !o.is_empty());
    let (lines, mut changes) = match ops {
        Some(ops) => {
            let plan = crate::plan(&pkg, fmt, ops)?;
            (plan.lines, plan.changes)
        }
        None => (Vec::new(), pkg::Changes::default()),
    };
    changes.replaced.entry(part).or_insert(props);
    let out = pkg.rebuild(&changes)?;
    let closing = format!("created {name}");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("can't create {}", path.display()))?;
    if let Err(e) = file.write_all(&out).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e).with_context(|| format!("can't write {}", path.display()));
    }
    drop(file);
    if ops.is_none() {
        // Nothing was listed yet, so show what there is to fill in.
        let tree = crate::see(path, &SeeOpts { focus: None, budget, full: false })?;
        return Ok(format!("{closing}\n{}", tree.trim_end()));
    }
    let mut reply = crate::fit_changes(lines, budget, &closing, true).join("\n");
    if !reply.is_empty() {
        reply.push('\n');
    }
    reply.push_str(&closing);
    Ok(reply)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_utc(1_797_580_245), "2026-12-18T07:50:45Z");
        assert_eq!(iso_utc(4_102_444_799), "2099-12-31T23:59:59Z");
    }
}
