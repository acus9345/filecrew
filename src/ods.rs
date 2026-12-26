//! OpenDocument spreadsheet (.ods): sheets as compact grids, cell edits in place.
//!
//! Refs are the xlsx ones: `s1` (sheet), `s1.B3` (cell), `s1.A1:D20`
//! (range), `Sales!B3`. Rows and cells are read through
//! `table:number-rows-repeated` / `table:number-columns-repeated`; setting a
//! cell inside a repeated run splits the run (before / edited / after) inside
//! the one `table:table-row`. Edits splice `content.xml`; every other part is
//! copied raw.
//!
//! LibreOffice trusts the cached results stored with formula cells, so after
//! an edit the cached values of the formulas that can depend on it are
//! stripped (see [`plan`]); the reply says so.

use crate::odf::{self, DataKind, DataStyle, Ns, Styles, child, copy_retagged, is, open_tag, retag};
use crate::pkg::{Changes, Package};
use crate::script::{Arg, Op};
use crate::text::{Range, addr, check_formula, days_in_month, parse_cell, parse_range, show_str};
use crate::xml::{Doc, Patch, esc_text};
use crate::{Lines, Plan, SeeOpts, check_text, num, plural, q};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashSet};

// ---------- cell addresses (as in xlsx) ----------

// ---------- formulas: OpenFormula <-> A1 ----------

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A sheet name as it is written in a reference: quoted unless plain.
fn quote_sheet(name: &str) -> String {
    let plain = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    if plain { name.to_string() } else { format!("'{}'", name.replace('\'', "''")) }
}

/// `$Sales.B2`, `$'My Sheet'.B2`, `.B2` → (sheet, cell text).
fn split_of_part(s: &str) -> Option<(Option<String>, &str)> {
    if let Some(rest) = s.strip_prefix('.') {
        return Some((None, rest));
    }
    let s = s.strip_prefix('$').unwrap_or(s);
    if let Some(rest) = s.strip_prefix('\'') {
        let mut name = String::new();
        let mut it = rest.char_indices();
        while let Some((i, c)) = it.next() {
            if c == '\'' {
                if rest[i + 1..].starts_with('\'') {
                    name.push('\'');
                    it.next();
                    continue;
                }
                let after = rest[i + 1..].strip_prefix('.')?;
                return Some((Some(name), after));
            }
            name.push(c);
        }
        return None;
    }
    let dot = s.find('.')?;
    Some((Some(s[..dot].to_string()), &s[dot + 1..]))
}

/// The inside of an OpenFormula `[...]` reference → A1 text, if it is a
/// plain cell or cell range.
fn ref_to_a1(inner: &str) -> Option<String> {
    // The first ':' outside a quoted sheet name splits a range.
    let mut quoted = false;
    let colon = inner.char_indices().find(|&(_, c)| {
        if c == '\'' {
            quoted = !quoted;
        }
        c == ':' && !quoted
    });
    let (a, b) = match colon {
        Some((i, _)) => (&inner[..i], Some(&inner[i + 1..])),
        None => (inner, None),
    };
    let (sa, ca) = split_of_part(a)?;
    parse_cell(ca)?;
    let mut out = String::new();
    if let Some(s) = &sa {
        out.push_str(&quote_sheet(s));
        out.push('!');
    }
    out.push_str(ca);
    if let Some(b) = b {
        let (sb, cb) = split_of_part(b)?;
        parse_cell(cb)?;
        out.push(':');
        if sb.is_some() && sb != sa {
            out.push_str(&quote_sheet(sb.as_deref().unwrap_or_default()));
            out.push('!');
        }
        out.push_str(cb);
    }
    Some(out)
}

/// An OpenFormula body (no leading `=`) → A1 syntax with `,` separators.
/// References it can't read are left as written.
fn of_to_a1(f: &str) -> String {
    let mut out = String::new();
    let mut it = f.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(d) = it.next() {
                    out.push(d);
                    if d == '"' {
                        if it.peek() == Some(&'"') {
                            out.push('"');
                            it.next();
                        } else {
                            break;
                        }
                    }
                }
            }
            '[' => {
                let mut inner = String::new();
                let mut quoted = false;
                for d in it.by_ref() {
                    if d == '\'' {
                        quoted = !quoted;
                    }
                    if d == ']' && !quoted {
                        break;
                    }
                    inner.push(d);
                }
                match ref_to_a1(&inner) {
                    Some(r) => out.push_str(&r),
                    None => out.push_str(&format!("[{inner}]")),
                }
            }
            ';' => out.push(','),
            c => out.push(c),
        }
    }
    out
}

/// A formula in A1 syntax (as typed after `=`) → OpenFormula body.
fn a1_to_of(f: &str) -> Result<String> {
    let ch: Vec<char> = f.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < ch.len() {
        let c = ch[i];
        match c {
            '"' => {
                out.push(c);
                i += 1;
                while i < ch.len() {
                    out.push(ch[i]);
                    i += 1;
                    if ch[i - 1] == '"' {
                        if ch.get(i) == Some(&'"') {
                            out.push('"');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            '{' | '[' => bail!("array literals and [..] in formulas aren't supported; write plain cell references"),
            ',' => {
                out.push(';');
                i += 1;
            }
            c if i > 0 && (is_ident(ch[i - 1]) || ch[i - 1] == '.') && (is_ident(c) || c == '.') => {
                // The tail of a word that was not a reference.
                out.push(c);
                i += 1;
            }
            c if is_ident(c) || c == '$' || c == '\'' => match read_ref(&ch, i) {
                Some((end, r)) => {
                    out.push_str(&r);
                    i = end;
                }
                None => {
                    let mut j = i;
                    if c == '\'' {
                        // A quoted name that is not a sheet reference.
                        j += 1;
                        while j < ch.len() && ch[j] != '\'' {
                            j += 1;
                        }
                        j = (j + 1).min(ch.len());
                    } else {
                        while j < ch.len() && (is_ident(ch[j]) || ch[j] == '.' || ch[j] == '$') {
                            j += 1;
                        }
                    }
                    let word: String = ch[i..j].iter().collect();
                    let letters = word.trim_start_matches('$');
                    let col_only = !letters.is_empty() && letters.len() <= 3 && letters.chars().all(|x| x.is_ascii_alphabetic());
                    let digits_only = !word.is_empty() && word.chars().all(|x| x.is_ascii_digit());
                    if (col_only || digits_only) && ch.get(j) == Some(&':') {
                        bail!("whole-column and whole-row references aren't supported; write a cell range like A1:A100");
                    }
                    out.push_str(&word);
                    i = j.max(i + 1);
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// A cell ref (`$B$3`) at `i`, as (end, text); not a function name or word.
fn read_cell(ch: &[char], mut i: usize) -> Option<(usize, String)> {
    let start = i;
    if ch.get(i) == Some(&'$') {
        i += 1;
    }
    let ls = i;
    while i < ch.len() && ch[i].is_ascii_alphabetic() && i - ls < 3 {
        i += 1;
    }
    if i == ls {
        return None;
    }
    if ch.get(i) == Some(&'$') {
        i += 1;
    }
    let ds = i;
    while i < ch.len() && ch[i].is_ascii_digit() {
        i += 1;
    }
    if i == ds || ch.get(i).is_some_and(|&c| is_ident(c) || c == '(' || c == '!') {
        return None;
    }
    let text: String = ch[start..i].iter().collect();
    parse_cell(&text)?;
    Some((i, text))
}

/// A reference at `i`: `B2`, `B2:C5`, `Sales!B2`, `'My Sheet'!B2:C5` → `[.B2:.C5]`.
fn read_ref(ch: &[char], i: usize) -> Option<(usize, String)> {
    let mut j = i;
    let mut sheet: Option<String> = None;
    if ch[j] == '\'' {
        let mut name = String::new();
        j += 1;
        loop {
            let c = *ch.get(j)?;
            j += 1;
            if c == '\'' {
                if ch.get(j) == Some(&'\'') {
                    name.push('\'');
                    j += 1;
                    continue;
                }
                break;
            }
            name.push(c);
        }
        if ch.get(j) != Some(&'!') {
            return None;
        }
        j += 1;
        sheet = Some(name);
    } else {
        let mut k = j;
        while k < ch.len() && (is_ident(ch[k]) || ch[k] == '.') {
            k += 1;
        }
        if ch.get(k) == Some(&'!') && k > j {
            sheet = Some(ch[j..k].iter().collect());
            j = k + 1;
        }
    }
    let (end1, a) = read_cell(ch, j)?;
    let mut end = end1;
    let mut second = None;
    if ch.get(end1) == Some(&':')
        && let Some((e2, b)) = read_cell(ch, end1 + 1) {
            end = e2;
            second = Some(b);
        }
    let first = match &sheet {
        Some(s) => format!("${}.{a}", quote_sheet(s)),
        None => format!(".{a}"),
    };
    Some((end, match second {
        Some(b) => format!("[{first}:.{b}]"),
        None => format!("[{first}]"),
    }))
}

/// The formula attribute `of:=SUM([.B2:.C2])` → `SUM(B2:C2)`; other
/// formula languages are shown as written.
fn show_formula(attr: &str) -> String {
    let (lang, body) = match attr.split_once(":=") {
        Some((l, b)) if !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric()) => (l, b),
        _ => ("", attr.strip_prefix('=').unwrap_or(attr)),
    };
    match lang {
        "of" | "oooc" | "" => of_to_a1(body),
        other => format!("{other}:{body}"),
    }
}

// ---------- dates ----------

/// `2025-11-30` or `2025-11-30T14:30[:00]` → the ISO text ODF stores
/// (`2025-11-30`, `2025-11-30T14:30:00`).
fn iso_date(s: &str) -> Option<String> {
    let (date, time) = s.split_once('T').map(|(d, t)| (d, Some(t))).unwrap_or((s, None));
    // Plain digits only: no signs, no spaces.
    let num = |x: &str, len: std::ops::RangeInclusive<usize>| {
        (len.contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit())).then(|| x.parse::<u32>().ok()).flatten()
    };
    let mut it = date.split('-');
    let (y, m, d) = (num(it.next()?, 4..=4)?, num(it.next()?, 2..=2)?, num(it.next()?, 2..=2)?);
    if it.next().is_some() || !(1..=12).contains(&m) || d < 1 || i64::from(d) > days_in_month(i64::from(y), i64::from(m)) {
        return None;
    }
    let Some(t) = time else { return Some(date.to_string()) };
    let p: Vec<u32> = t.split(':').map(|x| num(x, 1..=2)).collect::<Option<_>>()?;
    if p.len() < 2 || p.len() > 3 || p[0] > 23 || p[1] > 59 || p.get(2).copied().unwrap_or(0) > 59 {
        return None;
    }
    Some(format!("{date}T{:02}:{:02}:{:02}", p[0], p[1], p.get(2).copied().unwrap_or(0)))
}

/// `2025-11-30T12:00:00` → `2025-11-30T12:00`; midnight and zero seconds are dropped.
fn show_date(v: &str) -> String {
    match v.split_once('T') {
        Some((d, t)) => {
            let t = t.split('.').next().unwrap_or(t);
            let t = t.strip_suffix(":00").unwrap_or(t);
            if t == "00:00" { d.to_string() } else { format!("{d}T{t}") }
        }
        None => v.to_string(),
    }
}

/// `PT01H30M00S` → `01:30`.
fn show_time(v: &str) -> String {
    let Some(rest) = v.strip_prefix("PT").or_else(|| v.strip_prefix("pt")) else { return v.to_string() };
    let mut nums = [0u64; 3];
    let mut cur = String::new();
    for c in rest.chars() {
        match c.to_ascii_uppercase() {
            'H' => nums[0] = std::mem::take(&mut cur).parse().unwrap_or(0),
            'M' => nums[1] = std::mem::take(&mut cur).parse().unwrap_or(0),
            'S' => nums[2] = std::mem::take(&mut cur).split('.').next().unwrap_or("0").parse().unwrap_or(0),
            d => cur.push(d),
        }
    }
    if nums[2] != 0 { format!("{:02}:{:02}:{:02}", nums[0], nums[1], nums[2]) } else { format!("{:02}:{:02}", nums[0], nums[1]) }
}

// ---------- the workbook ----------

struct SheetInfo {
    node: usize,
    name: String,
    hidden: bool,
    protected: bool,
}

struct Book<'a> {
    doc: Doc<'a>,
    ns: Ns,
    styles: Styles,
    sheets: Vec<SheetInfo>,
    /// Embedded objects (by folder name) that are charts, from the manifest.
    charts: HashSet<String>,
}

impl<'a> Book<'a> {
    fn new(src: &'a [u8], styles: Option<&[u8]>, manifest: Option<&[u8]>) -> Result<Book<'a>> {
        let doc = Doc::parse(src)?;
        let ns = Ns::of(&doc);
        if !is(&doc, doc.root, &ns.office, "document-content") {
            bail!("content.xml is not an OpenDocument content part (<{}>)", doc.node(doc.root).name);
        }
        let body = child(&doc, doc.root, &ns.office, "body").context("document has no office:body")?;
        let sheet = child(&doc, body, &ns.office, "spreadsheet").context("this file has no spreadsheet body")?;
        let styles = Styles::load(&doc, &ns, styles)?;
        let mut sheets = Vec::new();
        for t in doc.children(sheet).filter(|&c| is(&doc, c, &ns.table, "table")) {
            let n = doc.node(t);
            let style = n.attr_exact(&format!("{}style-name", ns.table));
            sheets.push(SheetInfo {
                node: t,
                name: n.attr_exact(&format!("{}name", ns.table)).unwrap_or_default().to_string(),
                hidden: style.is_some_and(|s| styles.get("table", s).is_some_and(|d| d.hidden)),
                protected: n.attr_exact(&format!("{}protected", ns.table)) == Some("true"),
            });
        }
        let mut charts = HashSet::new();
        if let Some(m) = manifest {
            let md = Doc::parse(m)?;
            for e in md.nodes.iter().filter(|n| n.local() == "file-entry") {
                if let (Some(p), Some(t)) = (e.attr("full-path"), e.attr("media-type"))
                    && t.ends_with("opendocument.chart") {
                        charts.insert(p.trim_end_matches('/').to_string());
                    }
            }
        }
        Ok(Book { doc, ns, styles, sheets, charts })
    }

    fn tattr(&self, id: usize, local: &str) -> Option<&str> {
        self.doc.node(id).attr_ns(&self.ns.table, local)
    }

    fn oattr(&self, id: usize, local: &str) -> Option<&str> {
        self.doc.node(id).attr_ns(&self.ns.office, local)
    }

    fn sheet_index(&self, name: &str) -> Result<usize> {
        let l = name.to_lowercase();
        if let Some(i) = self.sheets.iter().position(|s| s.name.to_lowercase() == l) {
            return Ok(i);
        }
        if let Some(n) = num(&l, "s") {
            return self.nth_sheet(n).with_context(|| format!("no s{n} ({})", plural(self.sheets.len(), "sheet")));
        }
        let names: Vec<&str> = self.sheets.iter().map(|s| s.name.as_str()).collect();
        bail!("no sheet '{name}'; sheets: {}", names.join(", "))
    }

    /// The sheet `see` prints as `s<n>`.
    fn nth_sheet(&self, n: usize) -> Option<usize> {
        (1..=self.sheets.len()).contains(&n).then(|| n - 1)
    }

    /// `s2` as printed by `see`: the second sheet, even when another sheet is
    /// named "S2" (`S2!A1` means that one). Past the last sheet, a name.
    fn printed_sheet(&self, r: &str) -> Result<usize> {
        match num(&r.to_ascii_lowercase(), "s").and_then(|n| self.nth_sheet(n)) {
            Some(i) => Ok(i),
            None => self.sheet_index(r),
        }
    }

    /// `s1`, `s1.B3`, `s1.A1:C9`, `Sales!B3`, `B3` (one-sheet books).
    fn parse_ref(&self, r: &str) -> Result<(usize, Option<Range>)> {
        let r = r.trim();
        let is_sheet = |s: &str| num(&s.to_ascii_lowercase(), "s").is_some();
        if let Some((sheet, cells)) = r.rsplit_once('!') {
            return Ok((self.sheet_index(sheet.trim_matches('\''))?, Some(parse_range(cells)?)));
        }
        if let Some((head, cells)) = r.split_once('.').filter(|(h, _)| is_sheet(h)) {
            return Ok((self.printed_sheet(head)?, Some(parse_range(cells)?)));
        }
        if is_sheet(r) {
            return Ok((self.printed_sheet(r)?, None));
        }
        if let Ok(range) = parse_range(r) {
            if self.sheets.len() == 1 {
                return Ok((0, Some(range)));
            }
            bail!("which sheet? write s1.{r} ({} sheets)", self.sheets.len());
        }
        Ok((self.sheet_index(r)?, None))
    }

    fn count(&self, id: usize, local: &str) -> u32 {
        self.tattr(id, local)
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1)
            .clamp(1, 1_048_576) as u32
    }

    fn is_cell(&self, id: usize) -> bool {
        is(&self.doc, id, &self.ns.table, "table-cell") || is(&self.doc, id, &self.ns.table, "covered-table-cell")
    }

    fn is_covered(&self, id: usize) -> bool {
        is(&self.doc, id, &self.ns.table, "covered-table-cell")
    }

    /// Direct text children of a cell (`text:p` and friends).
    fn text_children(&self, c: usize) -> Vec<usize> {
        let t = &self.ns.text;
        self.doc
            .children(c)
            .filter(|&k| is(&self.doc, k, t, "p") || is(&self.doc, k, t, "h") || is(&self.doc, k, t, "list"))
            .collect()
    }

    fn formula_attr(&self, c: usize) -> Option<&str> {
        self.tattr(c, "formula")
    }

    fn has_content(&self, c: usize) -> bool {
        !self.is_covered(c)
            && (self.oattr(c, "value-type").is_some() || self.formula_attr(c).is_some() || !self.text_children(c).is_empty())
    }

    fn cell_text(&self, c: usize) -> Option<String> {
        let ps = self.text_children(c);
        if ps.is_empty() {
            return None;
        }
        let parts: Vec<String> = ps.iter().map(|&p| odf::para(&self.doc, &self.ns, p).text()).collect();
        Some(parts.join("\n"))
    }

    /// Display form of the cell's value (not the formula).
    fn value(&self, c: usize, grid: bool) -> Option<String> {
        let text = self.cell_text(c);
        let shown = |t: Option<String>, raw: Option<&str>| t.filter(|s| !s.is_empty()).or_else(|| raw.map(str::to_string));
        match self.oattr(c, "value-type") {
            Some("string") => {
                let s = text.or_else(|| self.oattr(c, "string-value").map(str::to_string))?;
                Some(show_str(&s, grid))
            }
            Some("float") | Some("percentage") | Some("currency") => shown(text, self.oattr(c, "value")),
            Some("date") => shown(self.oattr(c, "date-value").map(show_date), None).or(text),
            Some("time") => shown(self.oattr(c, "time-value").map(show_time), None).or(text),
            Some("boolean") => match self.oattr(c, "boolean-value") {
                Some("true") => Some("TRUE".into()),
                Some(_) => Some("FALSE".into()),
                None => text,
            },
            Some(_) | None => text.map(|t| show_str(&t, grid)),
        }
    }

    fn display(&self, c: usize) -> String {
        let val = self.value(c, true);
        match self.formula_attr(c).map(show_formula) {
            Some(f) => match val {
                Some(v) if !v.is_empty() => format!("={f}→{v}"),
                _ => format!("={f}"),
            },
            None => val.unwrap_or_default(),
        }
    }

    fn cell_style(&self, c: usize) -> Option<&str> {
        self.tattr(c, "style-name")
    }
}

// ---------- one sheet ----------

struct CellRun {
    node: usize,
    c1: u32,
    n: u32,
}

impl CellRun {
    fn last(&self) -> u32 {
        self.c1.saturating_add(self.n) - 1
    }
}

struct RowRun {
    node: usize,
    r1: u32,
    n: u32,
    cells: Vec<CellRun>,
}

impl RowRun {
    fn last(&self) -> u32 {
        self.r1.saturating_add(self.n) - 1
    }
}

struct ColRun {
    node: usize,
    c1: u32,
    n: u32,
    style: Option<String>,
}

/// The most rows and columns a sheet can have. Runs reaching past them are
/// cut off (harmless when empty) and, if they hold anything, flagged as
/// `overflow` so edits refuse the sheet.
const ROW_MAX: u32 = 1_048_576;
const COL_MAX: u32 = 16_384;

struct Sheet {
    idx: usize,
    /// Something sits past the last row or column the format allows.
    overflow: bool,
    rows: Vec<RowRun>,
    cols: Vec<ColRun>,
    merged: Vec<Range>,
    matrices: Vec<Range>,
    /// Elements directly under the sheet that hold rows.
    row_holders: Vec<usize>,
}

impl Sheet {
    fn load(book: &Book, idx: usize) -> Sheet {
        let t = book.sheets[idx].node;
        let mut sh = Sheet { idx, overflow: false, rows: Vec::new(), cols: Vec::new(), merged: Vec::new(), matrices: Vec::new(), row_holders: Vec::new() };
        let mut next_row = 1u32;
        let mut next_col = 1u32;
        for c in book.doc.children(t) {
            let rows_before = sh.rows.len();
            sh.walk(book, c, &mut next_row, &mut next_col);
            if sh.rows.len() > rows_before {
                sh.row_holders.push(c);
            }
        }
        sh
    }

    fn walk(&mut self, book: &Book, id: usize, next_row: &mut u32, next_col: &mut u32) {
        let tb = &book.ns.table;
        if is(&book.doc, id, tb, "table-column") {
            if *next_col > COL_MAX {
                return;
            }
            let n = book.count(id, "number-columns-repeated").min(COL_MAX - *next_col + 1);
            let style = book.tattr(id, "default-cell-style-name").map(str::to_string);
            self.cols.push(ColRun { node: id, c1: *next_col, n, style });
            *next_col += n;
        } else if is(&book.doc, id, tb, "table-row") {
            let r1 = *next_row;
            let held = book.doc.children(id).any(|c| book.is_cell(c) && book.has_content(c));
            if r1 > ROW_MAX {
                self.overflow |= held;
                return;
            }
            let mut n = book.count(id, "number-rows-repeated");
            if n > ROW_MAX - r1 + 1 {
                n = ROW_MAX - r1 + 1;
                self.overflow |= held;
            }
            let mut cells = Vec::new();
            let mut c1 = 1u32;
            for c in book.doc.children(id).filter(|&c| book.is_cell(c)) {
                let mut cn = book.count(c, "number-columns-repeated");
                if c1 > COL_MAX {
                    self.overflow |= book.has_content(c);
                    continue;
                }
                if cn > COL_MAX - c1 + 1 {
                    cn = COL_MAX - c1 + 1;
                    self.overflow |= book.has_content(c);
                }
                cells.push(CellRun { node: c, c1, n: cn });
                let cs = book.tattr(c, "number-columns-spanned").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
                let rs = book.tattr(c, "number-rows-spanned").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
                if !book.is_covered(c) && (cs > 1 || rs > 1) {
                    self.merged.push(Range { c1, r1, c2: c1.saturating_add(cs.max(1)) - 1, r2: r1.saturating_add(rs.max(1)) - 1 });
                }
                let ms = book.tattr(c, "number-matrix-columns-spanned").and_then(|v| v.parse::<u32>().ok());
                let mr = book.tattr(c, "number-matrix-rows-spanned").and_then(|v| v.parse::<u32>().ok());
                if let (Some(ms), Some(mr)) = (ms, mr) {
                    self.matrices.push(Range { c1, r1, c2: c1.saturating_add(ms.max(1)) - 1, r2: r1.saturating_add(mr.max(1)) - 1 });
                }
                c1 += cn;
            }
            self.rows.push(RowRun { node: id, r1, n, cells });
            *next_row += n;
        } else if ["table-header-rows", "table-rows", "table-row-group", "table-header-columns", "table-columns", "table-column-group"]
            .iter()
            .any(|l| is(&book.doc, id, tb, l))
        {
            for c in book.doc.children(id) {
                self.walk(book, c, next_row, next_col);
            }
        }
    }

    fn row_at(&self, r: u32) -> Option<&RowRun> {
        let i = self.rows.partition_point(|x| x.r1.saturating_add(x.n) <= r);
        self.rows.get(i).filter(|x| x.r1 <= r)
    }

    fn cell_at(&self, r: u32, c: u32) -> Option<(&RowRun, &CellRun)> {
        let row = self.row_at(r)?;
        let cr = row.cells.iter().find(|x| c >= x.c1 && c < x.c1.saturating_add(x.n))?;
        Some((row, cr))
    }

    fn col_style(&self, c: u32) -> Option<&str> {
        self.cols
            .iter()
            .find(|x| c >= x.c1 && c < x.c1.saturating_add(x.n))
            .and_then(|x| x.style.as_deref())
    }

    fn declared_cols(&self) -> u32 {
        self.cols.last().map_or(0, |c| c.c1.saturating_add(c.n) - 1)
    }

    fn last_row(&self) -> u32 {
        self.rows.last().map_or(0, |r| r.r1.saturating_add(r.n) - 1)
    }

    /// The cells of the sheet that hold something: (row, col, run index in row, node).
    fn used(&self, book: &Book) -> Option<Range> {
        let mut used: Option<Range> = None;
        for row in &self.rows {
            for cr in &row.cells {
                if book.has_content(cr.node) {
                    let (r2, c2) = (row.last(), cr.last());
                    match &mut used {
                        Some(u) => {
                            u.extend(row.r1, cr.c1);
                            u.extend(r2, c2);
                        }
                        None => used = Some(Range { c1: cr.c1, r1: row.r1, c2, r2 }),
                    }
                }
            }
        }
        used
    }

    fn chart_count(&self, book: &Book) -> usize {
        let t = book.sheets[self.idx].node;
        book.doc
            .descendants(t)
            .into_iter()
            .filter(|&d| is(&book.doc, d, &book.ns.draw, "object"))
            .filter(|&d| {
                book.doc
                    .node(d)
                    .attrs
                    .iter()
                    .find(|(k, _)| crate::xml::local(k) == "href")
                    .is_some_and(|(_, v)| book.charts.contains(v.trim_start_matches("./").trim_end_matches('/')))
            })
            .count()
    }

    fn summary(&self, book: &Book) -> String {
        let info = &book.sheets[self.idx];
        let mut s = format!("s{} {}", self.idx + 1, q(&info.name, 40));
        if info.hidden {
            s.push_str(" hidden");
        }
        match self.used(book) {
            Some(r) => s.push_str(&format!(" {}", r.show())),
            None => s.push_str(" empty"),
        }
        if !self.merged.is_empty() {
            let m: Vec<String> = self.merged.iter().take(3).map(Range::show).collect();
            s.push_str(&format!(", merged {}", m.join(" ")));
            if self.merged.len() > 3 {
                s.push_str(&format!(" +{}", self.merged.len() - 3));
            }
        }
        let charts = self.chart_count(book);
        if charts > 0 {
            s.push_str(&format!(", {}", plural(charts, "chart")));
        }
        s
    }

    /// One line per row: `A2 North|1200|=SUM(B2:C2)→2500`. Gaps of more than
    /// three empty cells start a new `ref value` group on the same line.
    fn grid(&self, book: &Book, range: Option<Range>, out: &mut Lines) {
        let Some(area) = range.or_else(|| self.used(book)) else { return };
        for row in &self.rows {
            if row.r1 > area.r2 || row.last() < area.r1 {
                continue;
            }
            let has = row.cells.iter().any(|cr| book.has_content(cr.node));
            if !has {
                continue;
            }
            // Identical rows of a repeated run: shown one by one, up to a cap.
            let first = row.r1.max(area.r1);
            let last = (row.last()).min(area.r2).min(first.saturating_add(99));
            for r in first..=last {
                if out.full() {
                    out.skip(|| format!("s{}.{}", self.idx + 1, Range { r1: r, ..area }.show()));
                    continue;
                }
                let mut cells: Vec<(u32, usize)> = Vec::new();
                for cr in row.cells.iter().filter(|cr| book.has_content(cr.node)) {
                    // A run of identical cells is shown at most 256 times over.
                    let from = cr.c1.max(area.c1);
                    for c in from..=cr.last().min(area.c2).min(from.saturating_add(255)) {
                        cells.push((c, cr.node));
                    }
                }
                let Some(&(fc, _)) = cells.first() else { break };
                let rest = Range { r1: r, ..area };
                let rf = format!("s{}.{}", self.idx + 1, rest.show());
                let mut line = String::new();
                let mut prev: Option<u32> = None;
                for (c, node) in cells {
                    match prev {
                        Some(p) if c > p && c - p <= 3 => line.push_str(&"|".repeat((c - p) as usize)),
                        Some(_) => line.push_str(&format!("  {} ", addr(r, c))),
                        None => line.push_str(&format!("{} ", addr(r, fc))),
                    }
                    line.push_str(&book.display(node));
                    prev = Some(c);
                }
                out.push(&line, Some(&rf));
            }
            if row.last() > last && last >= first {
                // The remaining identical rows are not listed.
                out.push(&format!("  … rows {}-{} repeat the row above", last + 1, (row.last()).min(area.r2)), None);
            }
        }
    }
}

// ---------- see ----------

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let bytes = odf::open(pkg, odf::MIME_SHEET, "ods")?;
    let styles = pkg.read_opt(odf::STYLES)?;
    let manifest = pkg.read_opt("META-INF/manifest.xml")?;
    let book = Book::new(&bytes, styles.as_deref(), manifest.as_deref())?;
    let limit = if opts.full { usize::MAX } else { opts.budget };
    let (only, range) = match &opts.focus {
        Some(f) => {
            let (i, r) = book.parse_ref(f)?;
            (Some(i), r)
        }
        None => (None, None),
    };
    let mut out = String::new();
    let picked: Vec<usize> = match only {
        Some(i) => vec![i],
        None => {
            out.push_str(&format!("{name} ods {}\n", plural(book.sheets.len(), "sheet")));
            (0..book.sheets.len()).collect()
        }
    };
    let mut left = picked.len();
    for i in picked {
        let sheet = Sheet::load(&book, i);
        if let Some((r, c)) = range.and_then(|g| g.single()) {
            out.push_str(&cell_detail(&book, &sheet, r, c));
            continue;
        }
        out.push_str(&sheet.summary(&book));
        out.push('\n');
        // Split what's left of the budget evenly over the sheets still to print.
        let mut lines = Lines::new(limit.saturating_sub(out.len()) / left.max(1));
        sheet.grid(&book, range, &mut lines);
        let grid = lines.finish(name);
        if !grid.is_empty() {
            out.push_str(&grid);
            out.push('\n');
        }
        left -= 1;
    }
    while out.ends_with('\n') {
        out.pop();
    }
    Ok(out)
}

fn cell_detail(book: &Book, sheet: &Sheet, r: u32, c: u32) -> String {
    let label = format!("s{}.{}", sheet.idx + 1, addr(r, c));
    let Some((_, cr)) = sheet.cell_at(r, c) else { return format!("{label} empty\n") };
    let node = cr.node;
    if book.is_covered(node) {
        let m = sheet.merged.iter().find(|m| m.contains(r, c));
        return match m {
            Some(m) => format!("{label} inside merged {}\n", m.show()),
            None => format!("{label} empty\n"),
        };
    }
    let vt = book.oattr(node, "value-type");
    let t = match vt {
        Some("string") => "string",
        Some("boolean") => "bool",
        Some("date") => "date",
        Some("time") => "time",
        Some(_) => "number",
        None => "string",
    };
    let mut s = label;
    if let Some(f) = book.formula_attr(node) {
        s.push_str(&format!(" ={}", show_formula(f)));
    }
    match book.value(node, false) {
        Some(v) => s.push_str(&format!(" {v} {t}")),
        None if book.formula_attr(node).is_none() => s.push_str(" empty"),
        None => {}
    }
    let raw = book.oattr(node, "value");
    let style = book.cell_style(node).or_else(|| sheet.row_at(r).and_then(|rr| book.tattr(rr.node, "default-cell-style-name"))).or_else(|| sheet.col_style(c));
    let data = style.and_then(|st| book.styles.data_style("table-cell", st));
    if let Some(raw) = raw
        && t == "number" && book.cell_text(node).is_some_and(|x| x != raw) {
            s.push_str(&format!(" raw {raw}"));
        }
    if let Some(d) = data.filter(|d| !matches!(d.kind, DataKind::Number | DataKind::Text)) {
        s.push_str(&format!(" fmt {}", kind_label(d.kind, d.decimals)));
    }
    s.push('\n');
    s
}

fn kind_label(k: DataKind, decimals: Option<usize>) -> String {
    match k {
        DataKind::Percent => format!("percent({})", decimals.unwrap_or(0)),
        DataKind::Date { time: true } => "datetime".into(),
        DataKind::Date { time: false } => "date".into(),
        DataKind::Time => "time".into(),
        DataKind::Currency => "currency".into(),
        DataKind::Number => "number".into(),
        DataKind::Text => "text".into(),
        DataKind::Boolean => "boolean".into(),
    }
}

// ---------- do ----------

#[derive(Clone, Debug)]
enum NewVal {
    Num(String),
    /// A fraction (0.41 for 41%).
    Percent(String),
    /// ISO date or date-time.
    Date(String),
    Str(String),
    Bool(bool),
    /// A formula as typed (A1 syntax, no `=`).
    Formula(String),
    Clear,
}

fn parse_value(a: &Arg) -> Result<NewVal> {
    let t = &a.text;
    if a.quoted {
        check_text(t)?;
        return Ok(NewVal::Str(t.clone()));
    }
    if let Some(f) = t.strip_prefix('=') {
        check_text(f)?;
        if f.trim().is_empty() {
            bail!("empty formula");
        }
        check_formula(f)?;
        return Ok(NewVal::Formula(f.to_string()));
    }
    if t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("false") {
        return Ok(NewVal::Bool(t.eq_ignore_ascii_case("true")));
    }
    let number = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_digit() || "+-.eE".contains(c))
            .then(|| s.parse::<f64>().ok())
            .flatten()
            .filter(|x| x.is_finite())
    };
    if let Some(x) = number(t) {
        return Ok(NewVal::Num(x.to_string()));
    }
    if let Some(x) = t.strip_suffix('%').and_then(number) {
        return Ok(NewVal::Percent(((x / 100.0 * 1e12).round() / 1e12).to_string()));
    }
    if let Some(d) = iso_date(t) {
        return Ok(NewVal::Date(d));
    }
    // YYYY-MM-DD at the start: a date typo, not text.
    let looks_like_date = t.len() >= 10
        && t.as_bytes()[..10]
            .iter()
            .enumerate()
            .all(|(i, &b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if looks_like_date {
        bail!("'{t}' is not a valid date; quote it to store it as text");
    }
    check_text(t)?;
    Ok(NewVal::Str(t.clone()))
}

struct Change {
    sheet: usize,
    row: u32,
    col: u32,
    val: NewVal,
    op: usize,
    source: String,
}

/// Attributes that describe a cell's value; dropped when it is rewritten.
fn value_attrs(book: &Book) -> Vec<String> {
    let o = &book.ns.office;
    let t = &book.ns.table;
    let mut v: Vec<String> = ["value-type", "value", "date-value", "time-value", "boolean-value", "string-value", "currency"]
        .iter()
        .map(|k| format!("{o}{k}"))
        .collect();
    v.extend(["formula", "number-matrix-columns-spanned", "number-matrix-rows-spanned"].iter().map(|k| format!("{t}{k}")));
    if let Some(c) = &book.ns.calcext {
        v.push(format!("{c}value-type"));
    }
    v
}

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let bytes = odf::open(pkg, odf::MIME_SHEET, "ods")?;
    let styles = pkg.read_opt(odf::STYLES)?;
    let book = Book::new(&bytes, styles.as_deref(), None)?;
    let mut changes: Vec<Change> = Vec::new();
    let mut seen: HashSet<(usize, u32, u32)> = HashSet::new();
    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        let (r, val) = match op.verb.as_str() {
            "set" => {
                op.expect_args(2, "set <cell> <value>   (quote text: 'Q3'; =SUM(A1:A3); 41%; 2025-11-30)")
                    .with_context(ctx)?;
                (&op.args[0].text, parse_value(&op.args[1]).with_context(ctx)?)
            }
            "clear" => {
                op.expect_args(1, "clear <cell>").with_context(ctx)?;
                (&op.args[0].text, NewVal::Clear)
            }
            v => bail!("{}: unknown verb '{v}' for ods; use set, clear", ctx()),
        };
        let (sheet, range) = book.parse_ref(r).with_context(ctx)?;
        let Some((row, col)) = range.and_then(|g| g.single()) else {
            bail!("{}: set one cell at a time, e.g. s{}.B3", ctx(), sheet + 1);
        };
        if !seen.insert((sheet, row, col)) {
            bail!("{}: s{}.{} is already set earlier in this call", ctx(), sheet + 1, addr(row, col));
        }
        changes.push(Change { sheet, row, col, val, op: i, source: op.source.clone() });
    }

    let mut touched: Vec<usize> = changes.iter().map(|c| c.sheet).collect();
    touched.sort();
    touched.dedup();

    // Which sheets can hold a formula that depends on an edit.
    let affected = affected_sheets(&book, &touched);
    let sheets: BTreeMap<usize, Sheet> = affected.iter().map(|&i| (i, Sheet::load(&book, i))).collect();
    let drop = value_attrs(&book);
    let mut patches: Vec<Patch> = Vec::new();
    let mut lines: Vec<(usize, String)> = Vec::new();
    let mut wrote_formula = false;
    let mut stripped = false;
    let mut took: Vec<crate::Took> = Vec::new();
    let mut live: BTreeMap<usize, Vec<&Change>> = BTreeMap::new();
    for (&si, sheet) in &sheets {
        let mine: Vec<&Change> = changes.iter().filter(|c| c.sheet == si).collect();
        live.insert(si, live_changes(&book, sheet, &mine)?);
    }
    let any_live = live.values().any(|v| !v.is_empty());
    if any_live {
        if let Some(sheet) = sheets.values().find(|s| !s.matrices.is_empty()) {
            bail!(
                "s{} holds a matrix formula ({}) whose stored result can't be refreshed here, so an edit that could feed it is refused; edit it in LibreOffice or Excel",
                sheet.idx + 1,
                sheet.matrices[0].show()
            );
        }
        if let Some(sheet) = sheets.values().find(|s| s.overflow) {
            bail!(
                "s{} holds rows or cells past the spreadsheet limits ({} rows, {} columns); editing it isn't supported",
                sheet.idx + 1,
                ROW_MAX,
                COL_MAX
            );
        }
    }
    for (&si, sheet) in &sheets {
        if !any_live {
            break;
        }
        let ed = sheet_patches(&book, sheet, &live[&si], &drop, true)?;
        wrote_formula |= ed.wrote_formula;
        stripped |= ed.stripped;
        took.extend(ed.took);
        patches.extend(ed.patches);
        lines.extend(ed.lines);
    }
    lines.sort_by_key(|(op, _)| *op);
    let mut lines: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
    lines.extend(crate::took_notes(took));
    if patches.is_empty() {
        return Ok(Plan { lines, changes: Changes::default() });
    }
    let new = crate::xml::apply(&bytes, patches)?;
    crate::xml::check(&new).context("internal error: edited content.xml doesn't parse")?;
    if wrote_formula || stripped {
        lines.push("· formulas recalculate on open".into());
    }
    let mut out = Changes::default();
    out.replaced.insert(odf::CONTENT.to_string(), new);
    Ok(Plan { lines, changes: out })
}

/// Words of a formula or name definition, lower case.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !is_ident(c)).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// True if OpenFormula text `f` refers to sheet `name` (`$Sales.A1`, `'My Sheet'.A1`).
fn mentions_sheet(f: &str, name: &str) -> bool {
    let f = f.to_lowercase();
    let name = name.to_lowercase();
    for pat in [format!("{name}."), format!("'{}'.", name.replace('\'', "''"))] {
        let mut from = 0;
        while let Some(i) = f[from..].find(&pat) {
            let at = from + i;
            let before = f[..at].trim_end_matches('$').chars().next_back();
            if !before.is_some_and(|c| is_ident(c) || c == '.') {
                return true;
            }
            from = at + pat.len();
        }
    }
    false
}

/// The sheet names at the two ends of each 3D range (`[$S1.A1:$S3.A1]`, or
/// `$S1.A1:$S3.A1` in a named range) in OpenFormula text.
fn ranges_3d(f: &str) -> Vec<(String, String)> {
    // The first ':' outside a quoted sheet name splits a range.
    fn split(inner: &str) -> Option<(&str, &str)> {
        let mut quoted = false;
        let (i, _) = inner.char_indices().find(|&(_, c)| {
            if c == '\'' {
                quoted = !quoted;
            }
            c == ':' && !quoted
        })?;
        Some((&inner[..i], &inner[i + 1..]))
    }
    let mut inners: Vec<&str> = Vec::new();
    if f.contains('[') {
        let mut rest = f;
        while let Some(i) = rest.find('[') {
            let r = &rest[i + 1..];
            let mut quoted = false;
            let end = r
                .char_indices()
                .find(|&(_, c)| {
                    if c == '\'' {
                        quoted = !quoted;
                    }
                    c == ']' && !quoted
                })
                .map_or(r.len(), |(k, _)| k);
            inners.push(&r[..end]);
            rest = r.get(end + 1..).unwrap_or("");
        }
    } else {
        inners.extend(f.split(' '));
    }
    inners
        .into_iter()
        .filter_map(|inner| {
            let (a, b) = split(inner)?;
            match (split_of_part(a)?, split_of_part(b)?) {
                ((Some(x), _), (Some(y), _)) if !x.eq_ignore_ascii_case(&y) => Some((x, y)),
                _ => None,
            }
        })
        .collect()
}

/// The edited sheets plus every sheet with a formula that can depend on one
/// of them: it names an affected sheet, spans one in a 3D range, or uses a
/// named range (or a name built from one) that does.
fn affected_sheets(book: &Book, edited: &[usize]) -> Vec<usize> {
    let t = &book.ns.table;
    let formulas: Vec<Vec<String>> = book
        .sheets
        .iter()
        .map(|s| {
            book.doc
                .descendants(s.node)
                .into_iter()
                .filter(|&d| is(&book.doc, d, t, "table-cell"))
                .filter_map(|d| book.formula_attr(d).map(str::to_string))
                .collect()
        })
        .collect();
    // Named ranges and expressions: (name, definition). The tag and attribute
    // names are built once, not per node: this scans every element.
    let (t_range, t_expr) = (format!("{t}named-range"), format!("{t}named-expression"));
    let (a_name, a_addr, a_expr) = (format!("{t}name"), format!("{t}cell-range-address"), format!("{t}expression"));
    let names: Vec<(String, String)> = book
        .doc
        .nodes
        .iter()
        .filter(|n| n.name == t_range || n.name == t_expr)
        .map(|n| {
            let name = n.attr_exact(&a_name).unwrap_or_default().to_lowercase();
            let def = n.attr_exact(&a_addr).or(n.attr_exact(&a_expr)).unwrap_or_default();
            (name, def.to_string())
        })
        .collect();
    let index = |name: &str| book.sheets.iter().position(|s| s.name.eq_ignore_ascii_case(name));
    // Does this formula text read from any sheet in `aff`?
    let reads = |text: &str, aff: &HashSet<usize>| {
        aff.iter().any(|&a| mentions_sheet(text, &book.sheets[a].name))
            || ranges_3d(text).iter().any(|(x, y)| match (index(x), index(y)) {
                (Some(i), Some(j)) => aff.iter().any(|&a| a >= i.min(j) && a <= i.max(j)),
                // A sheet that isn't there: can't tell where the range runs.
                _ => !aff.is_empty(),
            })
    };
    let mut affected: HashSet<usize> = edited.iter().copied().collect();
    loop {
        // Names that read an affected sheet, and names built from those.
        let mut hot: HashSet<&str> = names.iter().filter(|(_, def)| reads(def, &affected)).map(|(n, _)| n.as_str()).collect();
        loop {
            let before = hot.len();
            for (n, def) in &names {
                if !hot.contains(n.as_str()) && words(def).iter().any(|w| hot.contains(w.as_str())) {
                    hot.insert(n.as_str());
                }
            }
            if hot.len() == before {
                break;
            }
        }
        let mut grew = false;
        for (i, fs) in formulas.iter().enumerate() {
            if affected.contains(&i) {
                continue;
            }
            let hit = fs.iter().any(|f| reads(f, &affected) || (!hot.is_empty() && words(f).iter().any(|w| hot.contains(w.as_str()))));
            if hit {
                affected.insert(i);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let mut v: Vec<usize> = affected.into_iter().collect();
    v.sort();
    v
}

/// What the cell writers share: the workbook, the sheet being rewritten, the
/// value attributes to drop, and whether cached formula results go too.
#[derive(Clone, Copy)]
struct Ctx<'a, 'b> {
    book: &'a Book<'b>,
    sheet: &'a Sheet,
    drop: &'a [String],
    strip: bool,
}

struct SheetEdit {
    patches: Vec<Patch>,
    lines: Vec<(usize, String)>,
    wrote_formula: bool,
    stripped: bool,
    /// Cells that took a date or percent format from the cell above.
    took: Vec<crate::Took>,
}

/// The data style kind of the cell a change lands on.
fn effective_style(book: &Book, sheet: &Sheet, r: u32, c: u32) -> Option<String> {
    if let Some((row, cr)) = sheet.cell_at(r, c) {
        if let Some(s) = book.cell_style(cr.node) {
            return Some(s.to_string());
        }
        if let Some(s) = book.tattr(row.node, "default-cell-style-name") {
            return Some(s.to_string());
        }
    } else if let Some(row) = sheet.row_at(r)
        && let Some(s) = book.tattr(row.node, "default-cell-style-name") {
            return Some(s.to_string());
        }
    sheet.col_style(c).map(str::to_string)
}

/// Does a cell showing `data` display `v` as written? Only a percentage or a
/// date needs a particular format.
fn suits(v: &NewVal, data: Option<DataStyle>) -> bool {
    match v {
        NewVal::Percent(_) => data.is_some_and(|d| d.kind == DataKind::Percent),
        NewVal::Date(_) => data.is_some_and(|d| matches!(d.kind, DataKind::Date { .. })),
        _ => true,
    }
}

/// How many non-empty rows above a cell are searched for a format to extend.
const FORMAT_LOOKUP_ROWS: usize = 20;

/// Spreadsheet-style "extend list formats": a date or percentage typed into a
/// cell that shows as plain General (no data style, or a number style with no
/// decimals set, as LibreOffice writes for a cell nobody formatted) takes the
/// style of the nearest cell above it in the same column whose data style
/// suits the value, looking through the next [`FORMAT_LOOKUP_ROWS`] non-empty
/// rows up. Returns that style's name and the source row. Only the cell's
/// `table:style-name` changes; no style is added or edited.
fn extend_format(book: &Book, sheet: &Sheet, ch: &Change, own: Option<DataStyle>) -> Option<(String, u32)> {
    if own.is_some_and(|d| d.kind != DataKind::Number || d.decimals.is_some()) {
        return None; // a format somebody chose: keep it, and refuse
    }
    let above = sheet.rows.partition_point(|x| x.r1 < ch.row);
    let mut seen = 0;
    for row in sheet.rows[..above].iter().rev() {
        if !row.cells.iter().any(|cr| book.has_content(cr.node)) {
            continue;
        }
        seen += 1;
        if seen > FORMAT_LOOKUP_ROWS {
            break;
        }
        let Some(cr) = row.cells.iter().find(|x| ch.col >= x.c1 && ch.col <= x.last()) else { continue };
        if !book.has_content(cr.node) {
            continue;
        }
        let Some(style) = book.cell_style(cr.node) else { continue };
        if suits(&ch.val, book.styles.data_style("table-cell", style).copied()) {
            return Some((style.to_string(), row.last().min(ch.row - 1)));
        }
    }
    None
}

/// The style a change lands on, and the style lent by the cell above (with
/// that cell's row) when the cell had none that suits the value.
fn landing(book: &Book, sheet: &Sheet, ch: &Change) -> (Option<String>, Option<(String, u32)>) {
    let own = effective_style(book, sheet, ch.row, ch.col);
    let data = own.as_deref().and_then(|s| book.styles.data_style("table-cell", s)).copied();
    if suits(&ch.val, data) {
        return (own, None);
    }
    match extend_format(book, sheet, ch, data) {
        Some((s, row)) => (Some(s.clone()), Some((s, row))),
        None => (own, None),
    }
}

fn validate(book: &Book, sheet: &Sheet, ch: &Change) -> Result<()> {
    let (r, c) = (ch.row, ch.col);
    let label = format!("s{}.{}", sheet.idx + 1, addr(r, c));
    let info = &book.sheets[sheet.idx];
    if info.protected {
        bail!("{label}: sheet {} is protected; unprotect it first", q(&info.name, 40));
    }
    if let Some(m) = sheet.matrices.iter().find(|m| m.contains(r, c)) {
        bail!("{label} is part of matrix formula {}; editing matrix formulas isn't supported yet", m.show());
    }
    if let Some((_, cr)) = sheet.cell_at(r, c)
        && book.is_covered(cr.node) {
            match sheet.merged.iter().find(|m| m.contains(r, c)) {
                Some(m) => bail!("{label} is inside merged {}; set {} instead", m.show(), addr(m.r1, m.c1)),
                None => bail!("{label} is covered by a merged cell; set the cell that spans it"),
            }
        }
    let data = landing(book, sheet, ch).0.and_then(|s| book.styles.data_style("table-cell", &s).copied());
    match &ch.val {
        NewVal::Percent(x) if !data.is_some_and(|d| d.kind == DataKind::Percent) => {
            bail!("{label} isn't formatted as a percentage, so the value would not display as one; set the fraction {x} or format the cell first")
        }
        NewVal::Date(_) if !data.is_some_and(|d| matches!(d.kind, DataKind::Date { .. })) => {
            bail!("{label} isn't formatted as a date; quote the value to store it as text, or format the cell first")
        }
        NewVal::Formula(f) => {
            a1_to_of(f)?;
        }
        _ => {}
    }
    Ok(())
}

/// The new cell: the old start tag minus its value attributes (style, spans
/// and the rest stay), the new value, and every child of the old cell that
/// is not text (comments, shapes).
fn new_cell(cx: &Ctx, ch: &Change, existing: Option<usize>) -> Result<(String, Option<String>)> {
    let Ctx { book, sheet, drop, .. } = *cx;
    let (o, t, tx) = (&book.ns.office, &book.ns.table, &book.ns.text);
    let (style, lent) = landing(book, sheet, ch);
    let data = style.and_then(|s| book.styles.data_style("table-cell", &s).copied());
    let calc = |ty: &str| book.ns.calcext.as_ref().map(|c| (format!("{c}value-type"), ty.to_string()));
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut paras: Vec<String> = Vec::new();
    let mut shown: Option<String> = None;
    match &ch.val {
        NewVal::Num(n) => {
            attrs.push((format!("{o}value-type"), "float".into()));
            attrs.push((format!("{o}value"), n.clone()));
            attrs.extend(calc("float"));
            shown = Some(n.clone());
            paras.push(n.clone());
        }
        NewVal::Percent(x) => {
            attrs.push((format!("{o}value-type"), "percentage".into()));
            attrs.push((format!("{o}value"), x.clone()));
            attrs.extend(calc("percentage"));
            let d = data.and_then(|d| d.decimals).unwrap_or(0);
            let text = format!("{:.*}%", d, x.parse::<f64>().unwrap_or(0.0) * 100.0);
            shown = Some(text.clone());
            paras.push(text);
        }
        NewVal::Date(d) => {
            attrs.push((format!("{o}value-type"), "date".into()));
            attrs.push((format!("{o}date-value"), d.clone()));
            attrs.extend(calc("date"));
            shown = Some(show_date(d));
            paras.push(show_date(d));
        }
        NewVal::Bool(b) => {
            attrs.push((format!("{o}value-type"), "boolean".into()));
            attrs.push((format!("{o}boolean-value"), b.to_string()));
            attrs.extend(calc("boolean"));
            shown = Some(if *b { "TRUE".into() } else { "FALSE".into() });
            paras.push(shown.clone().unwrap_or_default());
        }
        NewVal::Str(s) => {
            attrs.push((format!("{o}value-type"), "string".into()));
            attrs.extend(calc("string"));
            shown = Some(q(s, 60));
            for line in s.split('\n') {
                paras.push(odf::text_xml(tx, line));
            }
        }
        NewVal::Formula(f) => {
            attrs.push((format!("{t}formula"), format!("of:={}", a1_to_of(f)?)));
            shown = Some(format!("={f}"));
        }
        NewVal::Clear => {}
    }
    if let Some((name, _)) = &lent {
        attrs.push((format!("{t}style-name"), name.clone()));
    }
    // Text paragraphs: the string case is already XML, the rest plain text.
    let is_str = matches!(ch.val, NewVal::Str(_));
    let mut body = String::new();
    if let Some(e) = existing {
        for k in book.doc.children(e).filter(|&k| !book.text_children(e).contains(&k)) {
            let n = book.doc.node(k);
            body.push_str(std::str::from_utf8(&book.doc.src[n.start..n.end]).unwrap_or(""));
        }
    }
    for p in &paras {
        let inner = if is_str { p.clone() } else { esc_text(p) };
        body.push_str(&format!("<{tx}p>{inner}</{tx}p>"));
    }
    let rep = format!("{t}number-columns-repeated");
    let mut drops: Vec<&str> = drop.iter().map(String::as_str).collect();
    drops.push(&rep);
    let set: Vec<(&str, &str)> = attrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let xml = match existing {
        Some(e) => {
            let tag = retag(open_tag(&book.doc, e), &drops, &set);
            join_cell(&tag, book.doc.node(e).name, &body)
        }
        None => {
            let mut tag = format!("<{t}table-cell");
            for (k, v) in &attrs {
                tag.push_str(&format!(" {k}=\"{}\"", crate::xml::esc_attr(v)));
            }
            tag.push('>');
            join_cell(&tag, &format!("{t}table-cell"), &body)
        }
    };
    Ok((xml, shown))
}

/// `tag` (a start tag, possibly self-closing) + `body` + end tag.
fn join_cell(tag: &str, name: &str, body: &str) -> String {
    let open = match tag.strip_suffix("/>") {
        Some(t) => format!("{}>", t.trim_end()),
        None => tag.to_string(),
    };
    if body.is_empty() {
        let t = open.strip_suffix('>').unwrap_or(&open);
        format!("{t}/>")
    } else {
        format!("{open}{body}</{name}>")
    }
}

/// Whether the cached result of this cell is dropped: formula cells, except
/// matrix formulas, which are never touched.
fn will_strip(book: &Book, node: usize, strip: bool) -> bool {
    strip && book.formula_attr(node).is_some() && book.tattr(node, "number-matrix-columns-spanned").is_none()
}

/// The text of a cell run's element with its cached value removed, repeated `k` times.
fn stripped_copy(cx: &Ctx, cr: &CellRun, k: u32) -> String {
    let Ctx { book, drop, strip, .. } = *cx;
    let t = &book.ns.table;
    let rep = format!("{t}number-columns-repeated");
    let kk = k.to_string();
    let set: Vec<(&str, &str)> = if k > 1 { vec![(rep.as_str(), kk.as_str())] } else { Vec::new() };
    let node = cr.node;
    if !will_strip(book, node, strip) {
        if k == cr.n {
            let n = book.doc.node(node);
            return std::str::from_utf8(&book.doc.src[n.start..n.end]).unwrap_or("").to_string();
        }
        return copy_retagged(&book.doc, node, &[rep.as_str()], &set);
    }
    // Keep the formula, drop its cached result.
    let formula = format!("{t}formula");
    let keep_formula: Vec<&str> = drop.iter().map(String::as_str).filter(|d| *d != formula).collect();
    let mut drops = keep_formula;
    drops.push(rep.as_str());
    let tag = retag(open_tag(&book.doc, node), &drops, &set);
    let mut body = String::new();
    let texts = book.text_children(node);
    for k in book.doc.children(node).filter(|k| !texts.contains(k)) {
        let n = book.doc.node(k);
        body.push_str(std::str::from_utf8(&book.doc.src[n.start..n.end]).unwrap_or(""));
    }
    join_cell(&tag, book.doc.node(node).name, &body)
}

/// A row element (`k` repeats of it, or one edited row) holding `body`.
fn row_xml(book: &Book, row: &RowRun, k: u32, body: &str) -> String {
    let t = &book.ns.table;
    let rep = format!("{t}number-rows-repeated");
    let kk = k.to_string();
    let set: Vec<(&str, &str)> = if k > 1 { vec![(rep.as_str(), kk.as_str())] } else { Vec::new() };
    let tag = retag(open_tag(&book.doc, row.node), &[rep.as_str()], &set);
    join_cell(&tag, book.doc.node(row.node).name, body)
}

/// The cells of `row` as XML: unchanged, with cached formula values stripped,
/// and with the edits in `edits` (sorted by column) applied.
fn row_body(cx: &Ctx, row: &RowRun, edits: &[&Change], edit_out: &mut SheetEdit) -> Result<String> {
    let Ctx { book, strip, .. } = *cx;
    let t = &book.ns.table;
    let mut body = String::new();
    let mut e = 0;
    let mut last_col = 0u32;
    let mut cells = row.cells.iter();
    for k in book.doc.children(row.node) {
        let n = book.doc.node(k);
        let Some(cr) = (if book.is_cell(k) { cells.next() } else { None }) else {
            body.push_str(std::str::from_utf8(&book.doc.src[n.start..n.end]).unwrap_or(""));
            continue;
        };
        let end = cr.last();
        last_col = end;
        let mut pos = cr.c1;
        let mut touched = false;
        // Only copies that stay count: an overwritten formula is not "recalculated".
        let keeps_formula = will_strip(book, cr.node, strip);
        while e < edits.len() && edits[e].col <= end {
            let ch = edits[e];
            touched = true;
            if ch.col > pos {
                body.push_str(&stripped_copy(cx, cr, ch.col - pos));
                edit_out.stripped |= keeps_formula;
            }
            edit_cell(cx, ch, Some(cr.node), &mut body, edit_out)?;
            pos = ch.col + 1;
            e += 1;
        }
        if touched {
            if pos <= end {
                body.push_str(&stripped_copy(cx, cr, end - pos + 1));
                edit_out.stripped |= keeps_formula;
            }
        } else {
            body.push_str(&stripped_copy(cx, cr, cr.n));
            edit_out.stripped |= keeps_formula;
        }
    }
    // Edits past the last cell of the row.
    let mut pos = last_col + 1;
    while e < edits.len() {
        let ch = edits[e];
        if ch.col > pos {
            body.push_str(&format!("<{t}table-cell {t}number-columns-repeated=\"{}\"/>", ch.col - pos));
        }
        edit_cell(cx, ch, None, &mut body, edit_out)?;
        pos = ch.col + 1;
        e += 1;
    }
    Ok(body)
}

/// Write the new cell for `ch` into `body` and record its reply line.
fn edit_cell(cx: &Ctx, ch: &Change, existing: Option<usize>, body: &mut String, out: &mut SheetEdit) -> Result<()> {
    let Ctx { book, sheet, .. } = *cx;
    let label = format!("s{}.{}", sheet.idx + 1, addr(ch.row, ch.col));
    let had = existing.is_some_and(|e| book.has_content(e));
    let (xml, shown) = new_cell(cx, ch, existing).with_context(|| format!("op {} `{}`", ch.op + 1, ch.source))?;
    body.push_str(&xml);
    out.wrote_formula |= matches!(ch.val, NewVal::Formula(_));
    if let (_, Some((_, from))) = landing(book, sheet, ch) {
        out.took.push(crate::Took {
            op: ch.op,
            cell: label.clone(),
            kind: if matches!(ch.val, NewVal::Percent(_)) { "percent" } else { "date" },
            from: format!("s{}.{}", sheet.idx + 1, addr(from, ch.col)),
        });
    }
    let line = match (&ch.val, shown) {
        (NewVal::Clear, _) => format!("- {label}"),
        (_, Some(s)) => format!("{} {label} {s}", if had { "~" } else { "+" }),
        (_, None) => format!("{} {label}", if had { "~" } else { "+" }),
    };
    out.lines.push((ch.op, line));
    Ok(())
}

/// The changes that really change something, after checking each one.
/// Clearing a cell that holds nothing changes nothing.
fn live_changes<'c>(book: &Book, sheet: &Sheet, changes: &[&'c Change]) -> Result<Vec<&'c Change>> {
    let mut live = Vec::new();
    for &ch in changes {
        validate(book, sheet, ch).with_context(|| format!("op {} `{}`", ch.op + 1, ch.source))?;
        let had = sheet.cell_at(ch.row, ch.col).is_some_and(|(_, cr)| book.has_content(cr.node));
        if matches!(ch.val, NewVal::Clear) && !had {
            continue;
        }
        live.push(ch);
    }
    live.sort_by_key(|c| (c.row, c.col));
    Ok(live)
}

/// Patches for one sheet. With `strip`, the cached results of its formula
/// cells are dropped too (set once any edit anywhere is real).
fn sheet_patches(book: &Book, sheet: &Sheet, live: &[&Change], drop: &[String], strip: bool) -> Result<SheetEdit> {
    let cx = &Ctx { book, sheet, drop, strip };
    let mut out = SheetEdit { patches: Vec::new(), lines: Vec::new(), wrote_formula: false, stripped: false, took: Vec::new() };
    let op = live.first().map(|c| c.op).unwrap_or(0);
    let mut by_row: BTreeMap<u32, Vec<&Change>> = BTreeMap::new();
    for &ch in live {
        by_row.entry(ch.row).or_default().push(ch);
    }
    let t = &book.ns.table;
    // Rows that exist.
    for row in &sheet.rows {
        let last = row.last();
        let edited: Vec<u32> = if row.r1 <= last { by_row.range(row.r1..=last).map(|(r, _)| *r).collect() } else { Vec::new() };
        let formulas = strip && row.cells.iter().any(|cr| book.formula_attr(cr.node).is_some());
        if edited.is_empty() && !formulas {
            continue;
        }
        let mut xml = String::new();
        let mut pos = row.r1;
        let copy = |count: u32, out: &mut SheetEdit| -> Result<String> {
            let body = row_body(cx, row, &[], out)?;
            Ok(row_xml(book, row, count, &body))
        };
        for r in edited {
            if r > pos {
                xml.push_str(&copy(r - pos, &mut out)?);
            }
            let body = row_body(cx, row, &by_row[&r], &mut out)?;
            xml.push_str(&row_xml(book, row, 1, &body));
            pos = r + 1;
        }
        if pos <= last {
            xml.push_str(&copy(last - pos + 1, &mut out)?);
        }
        out.patches.push(Patch::replace(book.doc.node(row.node), xml, op));
    }
    // Rows below the last one.
    let last = sheet.last_row();
    let new_rows: Vec<(&u32, &Vec<&Change>)> = by_row.range(last + 1..).collect();
    if !new_rows.is_empty() {
        let mut xml = String::new();
        let mut pos = last + 1;
        for (&r, edits) in new_rows {
            if r > pos {
                xml.push_str(&format!("<{t}table-row {t}number-rows-repeated=\"{}\"><{t}table-cell/></{t}table-row>", r - pos));
            }
            let mut body = String::new();
            let mut cpos = 1u32;
            for ch in edits {
                if ch.col > cpos {
                    body.push_str(&format!("<{t}table-cell {t}number-columns-repeated=\"{}\"/>", ch.col - cpos));
                }
                edit_cell(cx, ch, None, &mut body, &mut out)?;
                cpos = ch.col + 1;
            }
            xml.push_str(&format!("<{t}table-row>{body}</{t}table-row>"));
            pos = r + 1;
        }
        let tn = book.doc.node(book.sheets[sheet.idx].node);
        let at = sheet.row_holders.last().map(|&h| book.doc.node(h).end).unwrap_or_else(|| {
            sheet.cols.last().map(|c| book.doc.node(c.node).end).unwrap_or(tn.open_end)
        });
        out.patches.push(Patch::insert(at, xml, op));
    }
    // Columns beyond the declared ones: the last column element stands for more.
    // (A sheet with no column elements at all is left alone; readers cope.)
    let max_col = live.iter().map(|c| c.col).max().unwrap_or(0);
    if let Some(c) = sheet.cols.last().filter(|_| max_col > sheet.declared_cols()) {
        let rep = format!("{t}number-columns-repeated");
        let v = c.n.saturating_add(max_col - sheet.declared_cols()).to_string();
        let tag = retag(open_tag(&book.doc, c.node), &[], &[(rep.as_str(), v.as_str())]);
        let n = book.doc.node(c.node);
        out.patches.push(Patch { start: n.start, end: n.open_end, text: tag, op });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_convert_both_ways() {
        assert_eq!(show_formula("of:=SUM([.B2:.C2])"), "SUM(B2:C2)");
        assert_eq!(show_formula("of:=[.D2]/SUM([.$D$2:.$D$5])"), "D2/SUM($D$2:$D$5)");
        assert_eq!(show_formula("of:=DATE(2025;11;30)"), "DATE(2025,11,30)");
        assert_eq!(show_formula("of:=[$Data.B2]+[$'My Sheet'.A1:.B2]"), "Data!B2+'My Sheet'!A1:B2");
        assert_eq!(show_formula("of:=IF([.A1]>1;\"a;b\";\"c\")"), "IF(A1>1,\"a;b\",\"c\")");
        assert_eq!(show_formula("msoxl:=SUM(A1)"), "msoxl:SUM(A1)");
        assert_eq!(a1_to_of("SUM(B2:C2)").unwrap(), "SUM([.B2:.C2])");
        assert_eq!(a1_to_of("D2/SUM($D$2:$D$5)").unwrap(), "[.D2]/SUM([.$D$2:.$D$5])");
        assert_eq!(a1_to_of("IF(A1>1,\"a,b\",\"c\")").unwrap(), "IF([.A1]>1;\"a,b\";\"c\")");
        assert_eq!(a1_to_of("Data!B2+'My Sheet'!A1:B2").unwrap(), "[$Data.B2]+[$'My Sheet'.A1:.B2]");
        assert_eq!(a1_to_of("LOG10(A1)&\"B2\"").unwrap(), "LOG10([.A1])&\"B2\"");
        assert_eq!(a1_to_of("Totals*2").unwrap(), "Totals*2");
        assert!(a1_to_of("SUM(A:A)").is_err());
        assert!(a1_to_of("SUM({1,2})").is_err());
    }

    #[test]
    fn values() {
        let a = |t: &str, quoted| Arg { text: t.into(), quoted };
        assert!(matches!(parse_value(&a("42", false)).unwrap(), NewVal::Num(n) if n == "42"));
        assert!(matches!(parse_value(&a("41%", false)).unwrap(), NewVal::Percent(n) if n == "0.41"));
        assert!(matches!(parse_value(&a("42", true)).unwrap(), NewVal::Str(_)));
        assert!(matches!(parse_value(&a("=A1*2", false)).unwrap(), NewVal::Formula(f) if f == "A1*2"));
        assert!(matches!(parse_value(&a("2025-11-30", false)).unwrap(), NewVal::Date(d) if d == "2025-11-30"));
        assert!(matches!(parse_value(&a("2025-11-30T14:30", false)).unwrap(), NewVal::Date(d) if d == "2025-11-30T14:30:00"));
        assert!(parse_value(&a("2025-02-30", false)).is_err());
    }

    #[test]
    fn iso_dates_take_plain_digits_only() {
        assert_eq!(iso_date("2025-11-30").as_deref(), Some("2025-11-30"));
        assert_eq!(iso_date("2025-11-30T9:05").as_deref(), Some("2025-11-30T09:05:00"));
        for bad in ["2025-11-30T-1:30", "2025-11-30T+1:30", "2025-+1-30", "+025-11-30", "2025-11-30T24:00", "2025-2-3", "2025-11-30T"] {
            assert_eq!(iso_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn digit_leading_sheet_names_stay_quoted() {
        assert_eq!(a1_to_of("'2024'!A1").unwrap(), "[$'2024'.A1]");
        assert_eq!(a1_to_of("'My Sheet'!A1:B2").unwrap(), "[$'My Sheet'.A1:.B2]");
        assert_eq!(show_formula("of:=[$'2024'.A1]"), "'2024'!A1");
    }

    #[test]
    fn three_d_ranges_are_found() {
        assert_eq!(ranges_3d("of:=SUM([$S1.A1:$S3.B2])"), [("S1".to_string(), "S3".to_string())]);
        assert_eq!(ranges_3d("of:=SUM([$S1.A1:.B2])+[$'My S'.A1:$Other.A1]"), [("My S".to_string(), "Other".to_string())]);
        assert_eq!(ranges_3d("$S1.$A$1:$S3.$A$1 $S2.A1:.A5"), [("S1".to_string(), "S3".to_string())]);
        assert!(ranges_3d("of:=[$S1.A1:$s1.A2]").is_empty());
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(show_date("2025-11-30T12:00:00"), "2025-11-30T12:00");
        assert_eq!(show_date("2025-11-30T00:00:00"), "2025-11-30");
        assert_eq!(show_time("PT01H30M00S"), "01:30");
        assert_eq!(show_time("PT00H00M05S"), "00:00:05");
    }

    #[test]
    fn sheet_mentions() {
        assert!(mentions_sheet("of:=SUM([$Sales.B2:.C2])", "Sales"));
        assert!(mentions_sheet("of:=[$'My Sheet'.A1]", "My Sheet"));
        assert!(!mentions_sheet("of:=[$MySales.A1]", "Sales"));
        assert!(!mentions_sheet("of:=[.A1]", "Sales"));
    }
}
