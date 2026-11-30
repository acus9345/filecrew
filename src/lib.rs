//! filecrew: see and edit document files by ref, keeping the original intact.
//!
//! The library has two entry points, [`see`] and [`run_do`]. Formats live in
//! their own modules and share the byte-span XML tree in [`xml`] and the
//! package writer in [`pkg`].

pub mod docx;
pub mod mcp;
pub mod pkg;
pub mod script;
pub mod xlsx;
pub mod xml;

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub const DEFAULT_BUDGET: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Docx,
    Xlsx,
}

/// Formats filecrew edits today. A format is listed only once it has
/// round-trip tests (see `tests/roundtrip.rs`).
pub const SUPPORTED: &[(&str, &str)] = &[
    ("docx", "Word documents: paragraphs, tables, images (read), text edits"),
    ("xlsx", "Excel workbooks: sheets, cells, formulas, tables (read), cell edits"),
];

pub fn detect(path: &Path) -> Result<Format> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "docx" => Ok(Format::Docx),
        "xlsx" => Ok(Format::Xlsx),
        "pptx" | "pdf" | "odt" | "ods" | "odp" | "pages" | "numbers" | "key" => bail!(
            ".{ext} is planned but not supported yet: filecrew only lists a format once it has round-trip tests. Supported: .docx, .xlsx"
        ),
        "docm" | "xlsm" | "dotx" | "xltx" => bail!(
            ".{ext} is not supported yet (only .docx and .xlsx have round-trip tests)"
        ),
        _ => bail!("unsupported file type '.{ext}'. Supported: .docx, .xlsx"),
    }
}

pub struct SeeOpts {
    pub focus: Option<String>,
    pub budget: usize,
    pub full: bool,
}

impl Default for SeeOpts {
    fn default() -> Self {
        SeeOpts { focus: None, budget: DEFAULT_BUDGET, full: false }
    }
}

pub fn see(path: &Path, opts: &SeeOpts) -> Result<String> {
    let fmt = detect(path)?;
    let pkg = pkg::Package::open(path)?;
    let name = display_name(path);
    match fmt {
        Format::Docx => docx::see(&pkg, &name, opts),
        Format::Xlsx => xlsx::see(&pkg, &name, opts),
    }
}

pub struct DoOpts {
    pub dry: bool,
    pub out: Option<PathBuf>,
}

/// Result of planning a batch: reply lines plus the package changes.
pub struct Plan {
    pub lines: Vec<String>,
    pub changes: pkg::Changes,
}

pub fn plan(pkg: &pkg::Package, fmt: Format, script: &str) -> Result<Plan> {
    let ops = script::parse(script)?;
    match fmt {
        Format::Docx => docx::plan(pkg, &ops),
        Format::Xlsx => xlsx::plan(pkg, &ops),
    }
}

pub fn run_do(path: &Path, script: &str, opts: &DoOpts) -> Result<String> {
    let fmt = detect(path)?;
    if let Some(out) = &opts.out {
        if detect(out)? != fmt {
            bail!("--out must have the same file type as the input");
        }
    }
    let pkg = pkg::Package::open(path)?;
    let plan = plan(&pkg, fmt, script)?;
    let mut reply = plan.lines.join("\n");
    if !reply.is_empty() {
        reply.push('\n');
    }
    let dest = opts.out.clone().unwrap_or_else(|| path.to_path_buf());
    if plan.changes.is_empty() {
        reply.push_str("no changes; file not written");
    } else if opts.dry {
        reply.push_str("dry run: nothing saved");
    } else {
        let bytes = pkg.rebuild(&plan.changes)?;
        pkg::atomic_write(&dest, &bytes)?;
        reply.push_str(&format!("saved {}", display_name(&dest)));
    }
    Ok(reply)
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Quote text for a reply line, escaping and clipping to `max` chars.
pub fn q(s: &str, max: usize) -> String {
    let mut o = String::from("\"");
    let total = s.chars().count();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            o.push('…');
            break;
        }
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('"');
    if total > max {
        o.push_str(&format!(" ({total} chars)"));
    }
    o
}

/// Unquoted text for a `|`-joined row: one line, clipped, `|` escaped.
pub fn cell(s: &str, max: usize) -> String {
    let mut o = String::new();
    for (i, ch) in s.trim().chars().enumerate() {
        if i >= max {
            o.push('…');
            break;
        }
        match ch {
            '\n' | '\t' | '\r' => o.push(' '),
            '|' => o.push_str("\\|"),
            c => o.push(c),
        }
    }
    o
}

pub fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// `num("p12", "p")` → `Some(12)`.
pub fn num(s: &str, prefix: &str) -> Option<usize> {
    let rest = s.strip_prefix(prefix)?;
    if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Reject characters XML 1.0 can't carry.
pub fn check_text(s: &str) -> Result<()> {
    if let Some(c) = s
        .chars()
        .find(|&c| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{FFFE}' || c == '\u{FFFF}')
    {
        bail!("text contains control character U+{:04X}, which XML can't store", c as u32);
    }
    Ok(())
}

/// A line buffer with a character budget. Once full, further lines are
/// counted, and the first one's ref is kept for the "more" hint.
pub struct Lines {
    out: String,
    limit: usize,
    omitted: usize,
    first_omitted: Option<String>,
}

impl Lines {
    pub fn new(limit: usize) -> Lines {
        Lines { out: String::new(), limit, omitted: 0, first_omitted: None }
    }
    pub fn push(&mut self, line: &str, r: Option<&str>) -> bool {
        if self.omitted > 0 || self.out.len() + line.len() + 1 > self.limit {
            self.omitted += 1;
            if self.first_omitted.is_none() {
                self.first_omitted = r.map(str::to_string);
            }
            return false;
        }
        self.out.push_str(line);
        self.out.push('\n');
        true
    }
    /// Always printed (headers, summaries).
    pub fn force(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }
    /// True once a line has been dropped; later pushes are only counted.
    pub fn full(&self) -> bool {
        self.omitted > 0
    }
    /// The buffer plus, if lines were dropped, a hint to read the rest. Each
    /// pushed ref must be one `see FILE <ref>` accepts.
    pub fn finish(mut self, file: &str) -> String {
        if self.omitted > 0 {
            let how = match self.first_omitted {
                Some(r) => format!("see {file} {r} or --full"),
                None => "--full".into(),
            };
            self.out.push_str(&format!("… +{} more; {how}\n", self.omitted));
        }
        while self.out.ends_with('\n') {
            self.out.pop();
        }
        self.out
    }
}
