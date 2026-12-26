//! filecrew: see and edit document files by ref, keeping the original intact.
//!
//! The library has two entry points, [`see`] and [`run_do`]. Formats live in
//! their own modules and share the byte-span XML tree in [`xml`] and the
//! package writer in [`pkg`].

pub mod docx;
pub mod mcp;
mod new;
pub mod odf;
pub mod odp;
pub mod ods;
pub mod odt;
pub mod pdf;
pub mod pkg;
pub mod pptx;
pub mod script;
mod text;
pub mod xlsx;
pub mod xml;

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub const DEFAULT_BUDGET: usize = 4000;

pub use new::create as new_file;

/// A file type filecrew knows about. Knowing a format is not the same as
/// supporting it: `detect` only accepts the ones listed in [`SUPPORTED`], so
/// a format with a stub module stays refused until it is added there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Docx,
    Xlsx,
    Pptx,
    Odt,
    Ods,
    Odp,
    Pdf,
}

impl Format {
    pub const ALL: [Format; 7] =
        [Format::Docx, Format::Xlsx, Format::Pptx, Format::Odt, Format::Ods, Format::Odp, Format::Pdf];

    /// The file extension, lower case, no dot. It is also the key in [`SUPPORTED`].
    pub fn ext(self) -> &'static str {
        match self {
            Format::Docx => "docx",
            Format::Xlsx => "xlsx",
            Format::Pptx => "pptx",
            Format::Odt => "odt",
            Format::Ods => "ods",
            Format::Odp => "odp",
            Format::Pdf => "pdf",
        }
    }

    /// The format for an extension (no dot, any case), supported or not.
    /// A macro-enabled extension ([`MACRO`]) gives its plain format.
    pub fn from_ext(ext: &str) -> Option<Format> {
        Format::ALL
            .into_iter()
            .find(|f| f.ext().eq_ignore_ascii_case(ext))
            .or_else(|| MACRO.iter().find(|(e, _)| e.eq_ignore_ascii_case(ext)).map(|(_, f)| *f))
    }

    /// True once the format is listed in [`SUPPORTED`].
    pub fn is_supported(self) -> bool {
        SUPPORTED.iter().any(|(e, _)| *e == self.ext())
    }
}

/// Formats filecrew edits today. A format is listed only once it has
/// round-trip tests (see `tests/roundtrip.rs`). Adding a line here is what
/// turns a format on: `detect`, the error messages and `filecrew formats`
/// all follow this list.
pub const SUPPORTED: &[(&str, &str)] = &[
    ("docx", "Word documents: paragraphs, tables, images (read), text edits"),
    ("xlsx", "Excel workbooks: sheets, cells, formulas, tables (read), cell edits"),
    ("pptx", "PowerPoint decks: slides, shapes, tables, speaker notes, text edits"),
    ("odt", "OpenDocument text: paragraphs, tables, images (read), text edits"),
    ("ods", "OpenDocument spreadsheets: sheets, cells, formulas, cell edits"),
    ("odp", "OpenDocument presentations: slides, shapes, tables, speaker notes, text edits"),
    ("pdf", "PDF: page text (read; changed in place with sub); forms: fill text, check boxes, radios and choices"),
];

/// Macro-enabled Office files. Each is read and edited as its plain format:
/// the package differs only in the main part's content type and the macro
/// parts (`vbaProject.bin` and friends), which filecrew never reads, runs or
/// changes.
pub const MACRO: &[(&str, Format)] = &[("docm", Format::Docx), ("xlsm", Format::Xlsx), ("pptm", Format::Pptx)];

/// `.docx, .xlsx`
fn supported_list() -> String {
    SUPPORTED.iter().map(|(e, _)| format!(".{e}")).collect::<Vec<_>>().join(", ")
}

/// `.docx and .xlsx`, or `.docx, .xlsx and .pptx`.
fn supported_and() -> String {
    let all: Vec<String> = SUPPORTED.iter().map(|(e, _)| format!(".{e}")).collect();
    match all.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => all.join(""),
    }
}

/// The error for a format that is planned but not switched on. The stub
/// modules return it too, so it reads the same wherever it comes from.
pub(crate) fn planned_error(ext: &str) -> anyhow::Error {
    anyhow::anyhow!(
        ".{ext} is planned but not supported yet: filecrew only lists a format once it has round-trip tests. Supported: {}",
        supported_list()
    )
}

/// The format of `path` by extension, or an error if filecrew can't edit it
/// (yet). Every entry point calls this first, before opening the file.
pub fn detect(path: &Path) -> Result<Format> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Some(fmt) = Format::from_ext(&ext) {
        return if fmt.is_supported() { Ok(fmt) } else { Err(planned_error(&ext)) };
    }
    match ext.as_str() {
        // Apple publishes no specification for these, and filecrew has no
        // Pages, Numbers or Keynote to check that an edited file still opens.
        "pages" | "numbers" | "key" => bail!(
            ".{ext} (Apple Pages, Numbers and Keynote) is not supported: the format is not published, so an edit can't be checked. Export a .docx, .xlsx or .pptx copy from the app and use that"
        ),
        "dotx" | "dotm" | "xltx" | "xltm" | "potx" | "potm" | "ppsx" | "ppsm" => bail!(
            ".{ext} is not supported yet (only {} have round-trip tests)",
            supported_and()
        ),
        _ => bail!("unsupported file type '.{ext}'. Supported: {}", supported_list()),
    }
}

/// True when both paths have the same extension, ignoring case. A `.docm`
/// saved as `.docx` (or the other way round) is a file Word refuses to open,
/// because the extension no longer matches the main part's content type.
fn same_ext(a: &Path, b: &Path) -> bool {
    let ext = |p: &Path| p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ext(a) == ext(b)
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

/// Print a compact tree of the file. ZIP-based formats (docx, xlsx, pptx,
/// odt, ods, odp) are opened as a [`pkg::Package`] and read by their module's
/// `see(&Package, name, opts)`; PDF is not a package, so it gets the raw
/// bytes: `pdf::see(&[u8], name, opts)`.
pub fn see(path: &Path, opts: &SeeOpts) -> Result<String> {
    see_as(detect(path)?, path, opts)
}

/// `see` for an already-detected format (tests call it with formats that
/// `detect` still refuses, to check the dispatch).
fn see_as(fmt: Format, path: &Path, opts: &SeeOpts) -> Result<String> {
    let name = display_name(path);
    let open = || pkg::Package::open(path);
    match fmt {
        Format::Docx => docx::see(&open()?, &name, opts),
        Format::Xlsx => xlsx::see(&open()?, &name, opts),
        Format::Pptx => pptx::see(&open()?, &name, opts),
        Format::Odt => odt::see(&open()?, &name, opts),
        Format::Ods => ods::see(&open()?, &name, opts),
        Format::Odp => odp::see(&open()?, &name, opts),
        Format::Pdf => pdf::see(&pkg::read_file(path)?, &name, opts),
    }
}

pub struct DoOpts {
    pub dry: bool,
    pub out: Option<PathBuf>,
}

/// Result of planning a batch on a ZIP-based format: reply lines plus the
/// package changes.
pub struct Plan {
    pub lines: Vec<String>,
    pub changes: pkg::Changes,
}

/// Plan a batch on a ZIP-based format (docx, xlsx, pptx, odt, ods, odp) through
/// that module's `plan(&Package, &[Op]) -> Result<Plan>`. Nothing is written.
/// PDF is not a package: it is planned by `pdf::plan` on the raw bytes, which
/// `run_do` calls itself, so passing `Format::Pdf` here is an error.
pub fn plan(pkg: &pkg::Package, fmt: Format, script: &str) -> Result<Plan> {
    let ops = script::parse(script)?;
    match fmt {
        Format::Docx => docx::plan(pkg, &ops),
        Format::Xlsx => xlsx::plan(pkg, &ops),
        Format::Pptx => pptx::plan(pkg, &ops),
        Format::Odt => odt::plan(pkg, &ops),
        Format::Ods => ods::plan(pkg, &ops),
        Format::Odp => odp::plan(pkg, &ops),
        Format::Pdf => bail!("internal error: a PDF is not a package; use pdf::plan on its bytes"),
    }
}

/// What a planned batch would write. A package is rebuilt only when it is
/// really saved, so a dry run never pays for (or fails on) the rebuild.
enum Pending {
    Nothing,
    Package(pkg::Package, pkg::Changes),
    Bytes(Vec<u8>),
}

/// Run a batch. The reply is kept within [`DEFAULT_BUDGET`] characters by
/// shortening the list of changes; errors and notes are never cut. See
/// [`run_do_full`].
pub fn run_do(path: &Path, script: &str, opts: &DoOpts) -> Result<String> {
    run_do_budget(path, script, opts, DEFAULT_BUDGET)
}

/// [`run_do`] with the whole list of changes in the reply.
pub fn run_do_full(path: &Path, script: &str, opts: &DoOpts) -> Result<String> {
    run_do_budget(path, script, opts, usize::MAX)
}

fn run_do_budget(path: &Path, script: &str, opts: &DoOpts, budget: usize) -> Result<String> {
    let fmt = detect(path)?;
    if let Some(out) = &opts.out
        && (detect(out)? != fmt || !same_ext(path, out))
    {
        bail!("--out must have the same file type as the input");
    }
    do_as(fmt, path, script, opts, budget)
}

/// `run_do` for an already-detected format (see [`see_as`]).
fn do_as(fmt: Format, path: &Path, script: &str, opts: &DoOpts, budget: usize) -> Result<String> {
    let (lines, pending) = match fmt {
        Format::Pdf => {
            let bytes = pkg::read_file(path)?;
            let ops = script::parse(script)?;
            let (lines, new) = pdf::plan(&bytes, &ops)?;
            (lines, new.map_or(Pending::Nothing, Pending::Bytes))
        }
        _ => {
            let pkg = pkg::Package::open(path)?;
            let plan = plan(&pkg, fmt, script)?;
            let pending =
                if plan.changes.is_empty() { Pending::Nothing } else { Pending::Package(pkg, plan.changes) };
            (plan.lines, pending)
        }
    };
    let dest = opts.out.clone().unwrap_or_else(|| path.to_path_buf());
    let closing = match &pending {
        Pending::Nothing => "no changes; file not written".to_string(),
        _ if opts.dry => "dry run: nothing saved".to_string(),
        _ => format!("saved {}", display_name(&dest)),
    };
    let mut reply = fit_changes(lines, budget, &closing, !opts.dry).join("\n");
    if !reply.is_empty() {
        reply.push('\n');
    }
    let bytes = match pending {
        Pending::Nothing => None,
        _ if opts.dry => None,
        Pending::Package(pkg, changes) => Some(pkg.rebuild(&changes)?),
        Pending::Bytes(bytes) => Some(bytes),
    };
    if let Some(bytes) = bytes {
        pkg::atomic_write(&dest, &bytes)?;
    }
    reply.push_str(&closing);
    Ok(reply)
}

/// The line that replaces the cut changes. `saved`: the edits are already
/// written, and "(--full)" alone would read as "run it again with --full",
/// which would apply an insert or a delete twice.
fn more_changes(hidden: usize, saved: bool) -> String {
    let noun = if hidden == 1 { "change" } else { "changes" };
    if saved {
        format!("… +{hidden} more {noun} (all saved; use --dry --full first, or --out, to list them)")
    } else {
        format!("… +{hidden} more {noun} (--full)")
    }
}

/// A cell that took its number format from a neighbour (see `xlsx` and
/// `ods`: "extend list formats" for a date or a percentage).
pub(crate) struct Took {
    pub op: usize,
    pub cell: String,
    /// `date` or `percent`.
    pub kind: &'static str,
    pub from: String,
}

/// One note per source cell: `· s1.F4, s1.F5 took the date format of s1.F3`.
/// At most three cells are named, so a long fill stays one short line.
pub(crate) fn took_notes(mut took: Vec<Took>) -> Vec<String> {
    took.sort_by_key(|t| t.op);
    let mut groups: Vec<(&'static str, String, Vec<String>)> = Vec::new();
    for t in took {
        match groups.iter_mut().find(|g| g.0 == t.kind && g.1 == t.from) {
            Some(g) => g.2.push(t.cell),
            None => groups.push((t.kind, t.from, vec![t.cell])),
        }
    }
    groups
        .into_iter()
        .map(|(kind, from, cells)| {
            let shown = cells.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            let more = if cells.len() > 3 { format!(" and {} more", cells.len() - 3) } else { String::new() };
            format!("· {shown}{more} took the {kind} format of {from}")
        })
        .collect()
}

/// A per-edit line (`~ s1.B3 ...`, `+ ...`, `- ...`). Everything else in a
/// reply is a note or a refusal and is never cut.
fn is_change(line: &str) -> bool {
    line.starts_with("~ ") || line.starts_with("+ ") || line.starts_with("- ")
}

/// Keep a `do` reply within `budget` characters by dropping change lines from
/// the end of the list, replacing them with one `… +N more changes` line.
/// Notes (`· formulas recalculate on open`) are always kept, and the real
/// `closing` line is counted, so the whole reply stays within the budget
/// unless the notes alone are longer than it.
///
/// `saved`: the edits are already written. The marker then says so, because
/// "(--full)" alone reads as "run it again with --full", which would apply
/// an insert or a delete twice (see [`more_changes`]).
pub(crate) fn fit_changes(lines: Vec<String>, budget: usize, closing: &str, saved: bool) -> Vec<String> {
    let size = |l: &String| l.chars().count() + 1;
    let closing = closing.chars().count() + 1;
    if lines.iter().map(size).sum::<usize>() + closing <= budget {
        return lines;
    }
    let fixed: usize = lines.iter().filter(|l| !is_change(l)).map(size).sum();
    // Room for the marker as it will really read: the most digits it can
    // have is the count of every change line.
    let marker = size(&more_changes(lines.iter().filter(|l| is_change(l)).count(), saved));
    let mut room = budget.saturating_sub(fixed + closing + marker);
    let mut out = Vec::with_capacity(lines.len());
    let mut marker_at = None;
    let mut hidden = 0usize;
    for l in lines {
        if !is_change(&l) {
            out.push(l);
        } else if marker_at.is_none() && size(&l) <= room {
            room -= size(&l);
            out.push(l);
        } else {
            marker_at.get_or_insert(out.len());
            hidden += 1;
        }
    }
    if let Some(at) = marker_at {
        out.insert(at, more_changes(hidden, saved));
    }
    out
}

pub(crate) fn display_name(path: &Path) -> String {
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
            '\r' => o.push_str("\\r"),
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
    /// Count a line without building it. Only valid once [`Lines::full`] is
    /// true; `r` builds the zoom ref and runs only if no earlier dropped line
    /// left one for the "more" hint.
    pub fn skip(&mut self, r: impl FnOnce() -> String) {
        debug_assert!(self.omitted > 0);
        self.omitted += 1;
        if self.first_omitted.is_none() {
            self.first_omitted = Some(r());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_entry_is_a_known_format() {
        for (ext, _) in SUPPORTED {
            assert!(Format::from_ext(ext).is_some(), ".{ext} is in SUPPORTED but is not a Format");
        }
    }

    #[test]
    fn detect_accepts_exactly_what_supported_lists() {
        for fmt in Format::ALL {
            let path = PathBuf::from(format!("file.{}", fmt.ext().to_ascii_uppercase()));
            let listed = SUPPORTED.iter().any(|(e, _)| *e == fmt.ext());
            match detect(&path) {
                Ok(got) => assert!(listed && got == fmt, "{fmt:?} accepted but not listed"),
                Err(e) => {
                    assert!(!listed, "{fmt:?} is listed but refused: {e}");
                    assert!(e.to_string().contains("planned but not supported yet"), "{e}");
                }
            }
        }
    }

    #[test]
    fn refusals_name_what_is_supported() {
        let list = supported_list();
        for (name, want) in [
            ("deck.key", ".key (Apple Pages, Numbers and Keynote) is not supported: the format is not published, so an edit can't be checked. Export a .docx, .xlsx or .pptx copy from the app and use that".to_string()),
            ("a.PAGES", ".pages (Apple Pages, Numbers and Keynote) is not supported: the format is not published, so an edit can't be checked. Export a .docx, .xlsx or .pptx copy from the app and use that".to_string()),
            ("a.dotx", format!(".dotx is not supported yet (only {} have round-trip tests)", supported_and())),
            ("a.ppsm", format!(".ppsm is not supported yet (only {} have round-trip tests)", supported_and())),
            ("a.txt", format!("unsupported file type '.txt'. Supported: {list}")),
            ("noext", format!("unsupported file type '.'. Supported: {list}")),
        ] {
            assert_eq!(detect(Path::new(name)).unwrap_err().to_string(), want);
        }
    }

    #[test]
    fn supported_text_reads_naturally() {
        assert!(supported_list().starts_with(".docx, .xlsx"));
        assert!(supported_and().starts_with(".docx"));
        assert!(supported_and().contains(" and "));
    }

    /// Formats not yet switched on still reach their stub (ZIP formats through
    /// `Package`, PDF through raw bytes), and the stub refuses the same way
    /// `detect` does. A format that has been switched on is skipped.
    #[test]
    fn dispatch_reaches_each_new_format() {
        let dir = tempfile::tempdir().unwrap();
        // Any valid package will do for the ZIP formats; PDF must not need one.
        let zip = dir.path().join("pkg.zip");
        std::fs::copy("tests/fixtures/report.docx", &zip).unwrap();
        let raw = dir.path().join("raw.bin");
        std::fs::write(&raw, b"%PDF-1.4 not a zip").unwrap();
        let opts = DoOpts { dry: true, out: None };
        for fmt in [Format::Pptx, Format::Odt, Format::Ods, Format::Odp, Format::Pdf] {
            if fmt.is_supported() {
                continue;
            }
            let path = if fmt == Format::Pdf { &raw } else { &zip };
            let want = planned_error(fmt.ext()).to_string();
            assert_eq!(see_as(fmt, path, &SeeOpts::default()).unwrap_err().to_string(), want);
            assert_eq!(do_as(fmt, path, "set a b", &opts, DEFAULT_BUDGET).unwrap_err().to_string(), want);
        }
    }

    fn changes(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("~ s1.B{i} {}", i * 7)).collect()
    }

    #[test]
    fn a_short_reply_is_not_touched() {
        let l = changes(10);
        assert_eq!(fit_changes(l.clone(), DEFAULT_BUDGET, "saved a.xlsx", true), l);
    }

    #[test]
    fn a_long_list_of_changes_is_cut_with_a_count() {
        let closing = "saved a-rather-long-file-name.xlsx";
        let out = fit_changes(changes(1000), DEFAULT_BUDGET, closing, false);
        // The whole reply, closing line included, is within the budget.
        let text = format!("{}\n{closing}", out.join("\n"));
        assert!(text.chars().count() <= DEFAULT_BUDGET, "{}", text.chars().count());
        assert_eq!(out[0], "~ s1.B1 7");
        let shown = out.len() - 1;
        assert_eq!(out.last().unwrap(), &format!("… +{} more changes (--full)", 1000 - shown));
        // Nothing is cut with no budget.
        assert_eq!(fit_changes(changes(1000), usize::MAX, closing, false).len(), 1000);
    }

    #[test]
    fn a_saved_reply_says_the_changes_are_already_applied() {
        let out = fit_changes(changes(1000), DEFAULT_BUDGET, "saved a.xlsx", true);
        let marker = out.last().unwrap();
        assert!(marker.contains("all saved") && marker.contains("use --dry --full first"), "{marker}");
        let text = format!("{}\nsaved a.xlsx", out.join("\n"));
        assert!(text.chars().count() <= DEFAULT_BUDGET);
    }

    #[test]
    fn one_hidden_change_is_singular() {
        assert_eq!(more_changes(1, false), "… +1 more change (--full)");
        assert_eq!(more_changes(2, false), "… +2 more changes (--full)");
        assert_eq!(more_changes(1, true), "… +1 more change (all saved; use --dry --full first, or --out, to list them)");
    }

    #[test]
    fn the_cap_is_hard_for_any_budget_closing_line_and_count() {
        let closings = ["saved a.xlsx", "dry run: nothing saved", "saved a-very-long-file-name-for-a-report-2026-final-v7.xlsx"];
        for saved in [false, true] {
            for n in [30, 1000, 123_456] {
                for closing in closings {
                    for budget in (150..2000).step_by(37) {
                        let out = fit_changes(changes(n), budget, closing, saved);
                        let text = format!("{}\n{closing}", out.join("\n"));
                        assert!(text.chars().count() <= budget, "n={n} saved={saved} budget={budget}: {}", text.chars().count());
                    }
                }
            }
        }
    }

    #[test]
    fn notes_and_other_lines_are_never_cut() {
        let mut l = changes(1000);
        l.push("· formulas recalculate on open".into());
        l.push("· calcChain dropped (Excel rebuilds it)".into());
        l.push("some other line".into());
        // Even a budget too small for any change keeps every note.
        for budget in [DEFAULT_BUDGET, 300, 0] {
            let out = fit_changes(l.clone(), budget, "dry run: nothing saved", false);
            assert!(out.contains(&"· formulas recalculate on open".to_string()), "{budget}");
            assert!(out.contains(&"· calcChain dropped (Excel rebuilds it)".to_string()), "{budget}");
            assert!(out.contains(&"some other line".to_string()), "{budget}");
            assert!(out.iter().any(|x| x.starts_with("… +") && x.ends_with("more changes (--full)")), "{budget}");
        }
    }

    #[test]
    fn a_pdf_is_never_planned_as_a_package() {
        let pkg = pkg::Package::open(Path::new("tests/fixtures/report.docx")).unwrap();
        let e = plan(&pkg, Format::Pdf, "set a b").err().expect("a PDF must not plan as a package");
        assert!(e.to_string().contains("not a package"), "{e}");
    }
}
