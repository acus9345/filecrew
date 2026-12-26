//! Excel (.xlsx): sheets as compact grids, cell edits in place.
//!
//! Refs: `s1` (sheet), `s1.B3` (cell), `s1.A1:D20` (range), `Sales!B3`.
//! New strings are written as inline strings, so `sharedStrings.xml` stays
//! byte-identical; only the edited sheet (and, when needed, the workbook's
//! calc settings) change.

use crate::pkg::{self, Changes, Package};
use crate::script::{Arg, Op};
use crate::text::{Range, addr, check_formula, col_name, days_in_month, parse_cell, parse_range, show_str};
use crate::xml::{Doc, Patch, esc_attr, esc_text};
use crate::{Lines, Plan, SeeOpts, check_text, num, plural, q};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, HashSet};

// ---------- workbook ----------

struct SheetRef {
    name: String,
    part: String,
    hidden: bool,
    /// Set when this isn't a worksheet: "chart sheet", "macro sheet", ...
    other: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
enum Fmt {
    General,
    Percent(usize),
    Date { date: bool, time: bool },
    Other(String),
}

struct Book {
    wb_part: String,
    sheets: Vec<SheetRef>,
    sst: Vec<String>,
    fmts: Vec<Fmt>,
    date1904: bool,
    /// `<calcPr fullCalcOnLoad="1">`: cached formula results may be stale.
    full_calc: bool,
    calc_chain: Option<String>,
}

impl Book {
    /// `with_sst`: load shared strings (only `see` needs them).
    fn load(pkg: &Package, with_sst: bool) -> Result<Book> {
        let wb_part = pkg::main_part(pkg)?;
        let wb_bytes = pkg.read(&wb_part)?;
        let wb = Doc::parse(&wb_bytes)?;
        if wb.node(wb.root).local() != "workbook" {
            bail!("main part is not an Excel workbook");
        }
        let rels = pkg::read_rels(pkg, &wb_part)?;
        let mut sheets = Vec::new();
        if let Some(ss) = wb.child(wb.root, "sheets") {
            for s in wb.children_named(ss, "sheet") {
                let n = wb.node(s);
                let rid = n.attr("id").unwrap_or_default();
                let rel = rels.iter().find(|r| r.id == rid);
                sheets.push(SheetRef {
                    name: n.attr("name").unwrap_or_default().to_string(),
                    part: rel.map(|r| r.target.clone()).unwrap_or_default(),
                    hidden: matches!(n.attr("state"), Some("hidden") | Some("veryHidden")),
                    other: match rel.map(|r| r.kind.rsplit('/').next().unwrap_or_default()) {
                        Some("worksheet") => None,
                        Some("chartsheet") => Some("chart sheet"),
                        Some("dialogsheet") => Some("dialog sheet"),
                        Some("xlMacrosheet") | Some("xlIntlMacrosheet") => Some("macro sheet"),
                        Some(_) => Some("sheet of an unknown kind"),
                        None => Some("sheet with a missing part"),
                    },
                });
            }
        }
        let date1904 = wb
            .child(wb.root, "workbookPr")
            .and_then(|p| wb.node(p).attr("date1904"))
            .is_some_and(|v| v == "1" || v == "true");
        let full_calc = wb
            .child(wb.root, "calcPr")
            .and_then(|p| wb.node(p).attr("fullCalcOnLoad"))
            .is_some_and(|v| v == "1" || v == "true");
        let mut sst = Vec::new();
        if let Some(bytes) = with_sst
            .then(|| pkg::rel_target(&rels, "/sharedStrings"))
            .flatten()
            .map(|p| pkg.read_opt(&p))
            .transpose()?
            .flatten()
        {
            let d = Doc::parse(&bytes)?;
            for si in d.children_named(d.root, "si") {
                let mut s = String::new();
                for c in d.children(si) {
                    match d.node(c).local() {
                        "t" => s.push_str(&d.text(c)),
                        "r" => s.extend(d.child(c, "t").map(|t| d.text(t))),
                        _ => {} // rPh: phonetic hints, not cell text
                    }
                }
                sst.push(unesc_xstring(s));
            }
        }
        let mut fmts = Vec::new();
        if let Some(bytes) = pkg::rel_target(&rels, "/styles").map(|p| pkg.read_opt(&p)).transpose()?.flatten() {
            let d = Doc::parse(&bytes)?;
            let mut custom: HashMap<u32, String> = HashMap::new();
            if let Some(nf) = d.child(d.root, "numFmts") {
                for f in d.children_named(nf, "numFmt") {
                    let n = d.node(f);
                    if let (Some(id), Some(code)) = (n.attr("numFmtId").and_then(|v| v.parse().ok()), n.attr("formatCode")) {
                        custom.insert(id, code.to_string());
                    }
                }
            }
            if let Some(xfs) = d.child(d.root, "cellXfs") {
                for xf in d.children_named(xfs, "xf") {
                    let id: u32 = d.node(xf).attr("numFmtId").and_then(|v| v.parse().ok()).unwrap_or(0);
                    fmts.push(fmt_for(id, custom.get(&id).map(String::as_str)));
                }
            }
        }
        Ok(Book { calc_chain: pkg::rel_target(&rels, "/calcChain"), wb_part, sheets, sst, fmts, date1904, full_calc })
    }

    fn fmt(&self, s: Option<&str>) -> &Fmt {
        s.and_then(|v| v.parse::<usize>().ok())
            .and_then(|i| self.fmts.get(i))
            .unwrap_or(&Fmt::General)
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
}

fn fmt_for(id: u32, code: Option<&str>) -> Fmt {
    if let Some(c) = code {
        return classify(c);
    }
    match id {
        0 => Fmt::General,
        9 => Fmt::Percent(0),
        10 => Fmt::Percent(2),
        14..=17 | 27..=31 | 34..=36 | 50..=58 => Fmt::Date { date: true, time: false },
        18..=21 | 32 | 33 | 45..=47 => Fmt::Date { date: false, time: true },
        22 => Fmt::Date { date: true, time: true },
        1 => Fmt::Other("0".into()),
        2 => Fmt::Other("0.00".into()),
        3 => Fmt::Other("#,##0".into()),
        4 => Fmt::Other("#,##0.00".into()),
        49 => Fmt::Other("@".into()),
        n => Fmt::Other(format!("#{n}")),
    }
}

fn classify(code: &str) -> Fmt {
    if code.eq_ignore_ascii_case("general") {
        return Fmt::General;
    }
    // Strip quoted text, escapes and [color]/[locale] brackets (keep [h]/[mm]/[ss]).
    let first = code.split(';').next().unwrap_or(code);
    let mut plain = String::new();
    let mut chars = first.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                for d in chars.by_ref() {
                    if d == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|&d| d != ']').collect();
                if inner.chars().all(|c| "hHmMsS".contains(c)) {
                    plain.push_str(&inner.to_lowercase());
                }
            }
            c => plain.push(c.to_ascii_lowercase()),
        }
    }
    if plain.contains('%') {
        let dec = plain.split_once('.').map(|(_, r)| r.chars().take_while(|&c| c == '0').count()).unwrap_or(0);
        return Fmt::Percent(dec);
    }
    let time = plain.contains('h') || plain.contains('s');
    let date = plain.contains('y') || plain.contains('d') || (plain.contains('m') && !time);
    if date || time {
        return Fmt::Date { date, time };
    }
    Fmt::Other(code.to_string())
}

// ---------- cell text ----------

/// The character code of a leading `_xHHHH_`, Excel's way to store a
/// character XML can't hold (`_x000D_` is a carriage return).
fn xstring_code(s: &str) -> Option<u32> {
    let hex = s.strip_prefix("_x")?.get(..4)?;
    let ok = hex.bytes().all(|b| b.is_ascii_hexdigit()) && s.as_bytes().get(6) == Some(&b'_');
    ok.then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

/// Stored cell text → what Excel shows.
fn unesc_xstring(s: String) -> String {
    if !s.contains("_x") {
        return s;
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(c) = rest.chars().next() {
        match xstring_code(rest).and_then(char::from_u32) {
            Some(ch) => {
                out.push(ch);
                rest = &rest[7..];
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// Cell text → stored text: a literal `_x0041_` would be read as `A`, so its
/// underscore is escaped, as Excel does.
fn esc_xstring(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        if c == '_' && xstring_code(&s[i..]).is_some() {
            out.push_str("_x005F");
        }
        out.push(c);
    }
    out
}

// ---------- dates ----------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// Day 0 of Excel's serials. The 1900 system counts a fake 1900-02-29
/// (serial 60), so dates from March 1900 on count from 1899-12-30.
fn epoch(d1904: bool, after_feb_1900: bool) -> i64 {
    if d1904 {
        days_from_civil(1904, 1, 1)
    } else if after_feb_1900 {
        days_from_civil(1899, 12, 30)
    } else {
        days_from_civil(1899, 12, 31)
    }
}

fn serial_to_text(x: f64, d1904: bool, date: bool, time: bool) -> String {
    // Round to whole seconds first, so 23:59:59.6 carries into the next day.
    let total = (x * 86400.0).round() as i64;
    let (days, secs) = (total.div_euclid(86400), total.rem_euclid(86400));
    let mut out = String::new();
    if date {
        let (y, m, d) = civil_from_days(epoch(d1904, days >= 60) + days);
        out.push_str(&format!("{y:04}-{m:02}-{d:02}"));
    }
    if time && (secs != 0 || !date) {
        if !out.is_empty() {
            out.push('T');
        }
        let (h, mi, s) = (secs / 3600, secs / 60 % 60, secs % 60);
        out.push_str(&format!("{h:02}:{mi:02}"));
        if s != 0 {
            out.push_str(&format!(":{s:02}"));
        }
    }
    out
}

/// `2025-11-30` or `2025-11-30T14:30[:00]` → Excel serial.
fn iso_to_serial(s: &str, d1904: bool) -> Option<f64> {
    let (date, time) = s.split_once('T').map(|(d, t)| (d, Some(t))).unwrap_or((s, None));
    let mut it = date.split('-');
    let (y, m, d): (i64, i64, i64) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    if it.next().is_some() || date.len() != 10 || !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    let abs = days_from_civil(y, m, d);
    let mut serial = (abs - epoch(d1904, abs >= days_from_civil(1900, 3, 1))) as f64;
    if serial < 0.0 {
        return None;
    }
    if let Some(t) = time {
        let p: Vec<i64> = t.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
        if p.len() < 2 || p.len() > 3 || p[0] > 23 || p[1] > 59 || p.get(2).copied().unwrap_or(0) > 59 {
            return None;
        }
        serial += (p[0] * 3600 + p[1] * 60 + p.get(2).copied().unwrap_or(0)) as f64 / 86400.0;
    }
    Some(serial)
}

// ---------- shared formulas ----------

/// A whole-column or whole-row range (`A:C`, `$1:3`) at `i`, shifted by
/// (dr, dc), as (end, text).
fn shift_line_range(b: &[char], i: usize, dr: i64, dc: i64) -> Option<(usize, String)> {
    let part = |i: usize| -> Option<(usize, bool, String)> {
        let abs = b.get(i) == Some(&'$');
        let from = i + usize::from(abs);
        let col = b.get(from)?.is_ascii_alphabetic();
        let same = |c: &&char| if col { c.is_ascii_alphabetic() } else { c.is_ascii_digit() };
        let word: String = b[from..].iter().take_while(same).collect();
        let n = if col { parse_cell(&format!("{word}1"))?.1 } else { parse_cell(&format!("A{word}"))?.0 };
        let shifted = i64::from(n) + if abs { 0 } else if col { dc } else { dr };
        let n = u32::try_from(shifted).ok().filter(|&n| n > 0)?;
        let name = if col { col_name(n) } else { n.to_string() };
        Some((from + word.len(), col, format!("{}{name}", if abs { "$" } else { "" })))
    };
    let (mid, col, first) = part(i)?;
    if b.get(mid) != Some(&':') {
        return None;
    }
    let (end, col2, last) = part(mid + 1)?;
    let more = b.get(end).is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '(' | '!'));
    (col == col2 && !more).then(|| (end, format!("{first}:{last}")))
}

/// Shift relative refs in `f` by (dr, dc), for shared-formula children.
fn shift_formula(f: &str, dr: i64, dc: i64) -> String {
    let b: Vec<char> = f.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '"' || c == '\'' {
            out.push(c);
            i += 1;
            while i < b.len() {
                out.push(b[i]);
                i += 1;
                if b[i - 1] == c {
                    break;
                }
            }
            continue;
        }
        if c == '[' {
            // `Table1[Q1]`, `[1]Sheet1!A1`: names and indexes, not cells.
            let mut depth = 0;
            while i < b.len() {
                out.push(b[i]);
                match b[i] {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    '\'' if i + 1 < b.len() => {
                        i += 1;
                        out.push(b[i]);
                    }
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            continue;
        }
        let prev_ok = i == 0 || !(b[i - 1].is_alphanumeric() || b[i - 1] == '_' || b[i - 1] == '.');
        if prev_ok && let Some((end, r)) = shift_line_range(&b, i, dr, dc) {
            out.push_str(&r);
            i = end;
            continue;
        }
        if prev_ok && (c == '$' || c.is_ascii_alphabetic()) {
            let mut j = i;
            let abs_c = b[j] == '$';
            if abs_c {
                j += 1;
            }
            let ls = j;
            while j < b.len() && b[j].is_ascii_alphabetic() && j - ls < 3 {
                j += 1;
            }
            let le = j;
            let abs_r = j < b.len() && b[j] == '$';
            if abs_r {
                j += 1;
            }
            let ds = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let next_ok = j >= b.len() || !(b[j].is_alphanumeric() || b[j] == '_' || b[j] == '(' || b[j] == '!');
            if le > ls && j > ds && next_ok {
                let letters: String = b[ls..le].iter().collect();
                let digits: String = b[ds..j].iter().collect();
                if let Some((r, col)) = parse_cell(&format!("{letters}{digits}")) {
                    let nc = if abs_c { col as i64 } else { col as i64 + dc };
                    let nr = if abs_r { r as i64 } else { r as i64 + dr };
                    if nc >= 1 && nr >= 1 {
                        out.push_str(&format!(
                            "{}{}{}{}",
                            if abs_c { "$" } else { "" },
                            col_name(nc as u32),
                            if abs_r { "$" } else { "" },
                            nr
                        ));
                        i = j;
                        continue;
                    }
                }
            }
            // Not a ref: copy the whole identifier so we don't re-scan inside it.
            let mut k = i;
            while k < b.len() && (b[k].is_alphanumeric() || b[k] == '_' || b[k] == '.' || b[k] == '$') {
                out.push(b[k]);
                k += 1;
            }
            i = k.max(i + 1);
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

// ---------- sheets ----------

struct Cell {
    node: usize,
    row: u32,
    col: u32,
}

struct Row {
    node: usize,
    r: u32,
    /// This row's cells, as indices into `Sheet::cells`.
    cells: std::ops::Range<usize>,
}

struct Table {
    name: String,
    range: Range,
    header: bool,
}

struct Sheet<'a> {
    doc: Doc<'a>,
    x: String,
    sheet_data: Option<usize>,
    rows: Vec<Row>,
    cells: Vec<Cell>,
    /// Shared-formula id → index of the cell holding its text.
    shared: HashMap<String, usize>,
    /// Ranges of shared formulas with more than one cell, keyed by master.
    shared_masters: HashMap<(u32, u32), Range>,
    /// Array formulas and what-if data tables, whose cells change together.
    arrays: Vec<(Range, &'static str)>,
    dimension: Option<usize>,
    merged: Vec<Range>,
    cols: Vec<(u32, u32, Option<String>)>,
    tables: Vec<Table>,
    charts: usize,
}

impl<'a> Sheet<'a> {
    fn parse(src: &'a [u8], pkg: &Package, part: &str) -> Result<Sheet<'a>> {
        let doc = Doc::parse(src)?;
        let x = doc.node(doc.root).prefix().to_string();
        let sheet_data = doc.child(doc.root, "sheetData");
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        let mut shared = HashMap::new();
        let mut shared_masters = HashMap::new();
        let mut arrays = Vec::new();
        if let Some(sd) = sheet_data {
            let mut last_r = 0;
            for rn in doc.children_named(sd, "row") {
                let r = doc.node(rn).attr_exact("r").and_then(|v| v.parse().ok()).unwrap_or(last_r + 1);
                last_r = r;
                let first = cells.len();
                let mut last_c = 0;
                for cn in doc.children_named(rn, "c") {
                    let (row, col) = doc.node(cn).attr_exact("r").and_then(parse_cell).unwrap_or((r, last_c + 1));
                    last_c = col;
                    if let Some(f) = doc.child(cn, "f") {
                        let n = doc.node(f);
                        let range = n.attr("ref").and_then(|v| parse_range(v).ok());
                        match n.attr("t") {
                            Some("shared") if range.is_some() => {
                                if let Some(si) = n.attr("si") {
                                    shared.insert(si.to_string(), cells.len());
                                }
                                if let Some(g) = range.filter(|g| g.single().is_none()) {
                                    shared_masters.insert((row, col), g);
                                }
                            }
                            Some("array") => arrays.extend(range.map(|g| (g, "array formula"))),
                            Some("dataTable") => arrays.extend(range.map(|g| (g, "data table"))),
                            _ => {}
                        }
                    }
                    cells.push(Cell { node: cn, row, col });
                }
                rows.push(Row { node: rn, r, cells: first..cells.len() });
            }
        }
        let mut merged = Vec::new();
        if let Some(m) = doc.child(doc.root, "mergeCells") {
            for mc in doc.children_named(m, "mergeCell") {
                merged.extend(doc.node(mc).attr("ref").and_then(|v| parse_range(v).ok()));
            }
        }
        let mut cols = Vec::new();
        if let Some(cs) = doc.child(doc.root, "cols") {
            for c in doc.children_named(cs, "col") {
                let n = doc.node(c);
                let min = n.attr("min").and_then(|v| v.parse().ok()).unwrap_or(0);
                let max = n.attr("max").and_then(|v| v.parse().ok()).unwrap_or(min);
                cols.push((min, max, n.attr("style").map(str::to_string)));
            }
        }
        let mut tables = Vec::new();
        let mut charts = 0;
        for rel in pkg::read_rels(pkg, part)?.into_iter().filter(|r| !r.external) {
            if rel.kind.ends_with("/table") {
                if let Some(b) = pkg.read_opt(&rel.target)? {
                    let td = Doc::parse(&b)?;
                    let n = td.node(td.root);
                    if let Some(range) = n.attr("ref").and_then(|v| parse_range(v).ok()) {
                        tables.push(Table {
                            name: n.attr("displayName").or(n.attr("name")).unwrap_or("table").to_string(),
                            range,
                            header: n.attr("headerRowCount") != Some("0"),
                        });
                    }
                }
            } else if rel.kind.ends_with("/drawing") {
                charts += pkg::read_rels(pkg, &rel.target)?
                    .iter()
                    .filter(|r| r.kind.ends_with("/chart") || r.kind.ends_with("/chartEx"))
                    .count();
            }
        }
        Ok(Sheet {
            dimension: doc.child(doc.root, "dimension"),
            doc,
            x,
            sheet_data,
            rows,
            cells,
            shared,
            shared_masters,
            arrays,
            merged,
            cols,
            tables,
            charts,
        })
    }

    fn c(&self, cell: &Cell, local: &str) -> Option<usize> {
        self.doc.child(cell.node, local)
    }

    fn formula(&self, cell: &Cell) -> Option<String> {
        let f = self.c(cell, "f")?;
        let text = self.doc.text(f);
        let n = self.doc.node(f);
        if !text.is_empty() || n.attr("t") != Some("shared") {
            return Some(text);
        }
        let master = &self.cells[*self.shared.get(n.attr("si")?)?];
        let mf = self.c(master, "f")?;
        Some(shift_formula(
            &self.doc.text(mf),
            cell.row as i64 - master.row as i64,
            cell.col as i64 - master.col as i64,
        ))
    }

    fn has_formula(&self, cell: &Cell) -> bool {
        self.c(cell, "f").is_some()
    }

    fn has_content(&self, c: &Cell) -> bool {
        self.c(c, "v").is_some() || self.c(c, "f").is_some() || self.c(c, "is").is_some()
    }

    /// Display form of the cell's value (not the formula).
    fn value(&self, book: &Book, cell: &Cell, grid: bool) -> Option<String> {
        let n = self.doc.node(cell.node);
        let t = n.attr_exact("t").unwrap_or("n");
        if t == "inlineStr" {
            let is = self.c(cell, "is")?;
            let s: String = self
                .doc
                .descendants(is)
                .into_iter()
                .filter(|&d| self.doc.node(d).local() == "t")
                .map(|d| self.doc.text(d))
                .collect();
            return Some(show_str(&unesc_xstring(s), grid));
        }
        let v = self.doc.text(self.c(cell, "v")?);
        Some(match t {
            "s" => show_str(
                v.trim().parse::<usize>().ok().and_then(|i| book.sst.get(i)).map(String::as_str).unwrap_or(""),
                grid,
            ),
            "str" => show_str(&unesc_xstring(v), grid),
            "b" => if v.trim() == "1" { "TRUE".into() } else { "FALSE".into() },
            "e" => v,
            _ => show_num(&v, book.fmt(n.attr_exact("s")), book.date1904),
        })
    }

    /// `marked` is set when a formula result is shown with its `?` (cached
    /// result that a recalculation on open may change).
    fn display(&self, book: &Book, cell: &Cell, marked: &mut bool) -> String {
        let val = self.value(book, cell, true);
        match self.formula(cell) {
            Some(f) => match val {
                Some(v) if !v.is_empty() => {
                    let mark = if book.full_calc { "?" } else { "" };
                    *marked |= book.full_calc;
                    format!("={f}→{v}{mark}")
                }
                _ => format!("={f}"),
            },
            None => val.unwrap_or_default(),
        }
    }

    fn used(&self) -> Option<Range> {
        let mut it = self.cells.iter().filter(|c| self.has_content(c));
        let first = it.next()?;
        let mut r = Range::cell(first.row, first.col);
        for c in it {
            r.extend(c.row, c.col);
        }
        Some(r)
    }

    fn summary(&self, idx: usize, sr: &SheetRef) -> String {
        let mut s = format!("s{} {}", idx + 1, q(&sr.name, 40));
        if sr.hidden {
            s.push_str(" hidden");
        }
        match self.used() {
            Some(r) => s.push_str(&format!(" {}", r.show())),
            None => s.push_str(" empty"),
        }
        for t in self.tables.iter().take(3) {
            s.push_str(&format!(", table {} {}", t.name, t.range.show()));
        }
        if self.tables.len() > 3 {
            s.push_str(&format!(", +{} tables", self.tables.len() - 3));
        }
        if !self.merged.is_empty() {
            let m: Vec<String> = self.merged.iter().take(3).map(Range::show).collect();
            s.push_str(&format!(", merged {}", m.join(" ")));
            if self.merged.len() > 3 {
                s.push_str(&format!(" +{}", self.merged.len() - 3));
            }
        }
        if self.charts > 0 {
            s.push_str(&format!(", {}", plural(self.charts, "chart")));
        }
        s
    }

    /// One line per row: `A2 North|1200|=SUM(B2:C2)→2500`. Gaps of more than
    /// three empty cells start a new `ref value` group on the same line.
    fn grid(&self, book: &Book, range: Option<Range>, out: &mut Lines, si: usize, marked: &mut bool) {
        let Some(area) = range.or_else(|| self.used()) else { return };
        for row in &self.rows {
            let mut live = self.cells[row.cells.clone()]
                .iter()
                .filter(|c| self.has_content(c) && area.contains(c.row, c.col));
            if out.full() {
                // Counted, not built.
                if let Some(first) = live.next() {
                    out.skip(|| format!("s{}.{}", si + 1, Range { r1: first.row, ..area }.show()));
                }
                continue;
            }
            let cells: Vec<&Cell> = live.collect();
            let Some(first) = cells.first() else { continue };
            // The "more" hint zooms into the rest of the area from this row.
            let rest = Range { r1: first.row, ..area };
            let r = format!("s{}.{}", si + 1, rest.show());
            let mut line = String::new();
            let mut prev: Option<u32> = None;
            for c in cells {
                match prev {
                    Some(p) if c.col > p && c.col - p <= 3 => line.push_str(&"|".repeat((c.col - p) as usize)),
                    Some(_) => line.push_str(&format!("  {} ", addr(c.row, c.col))),
                    None => line.push_str(&format!("{} ", addr(c.row, c.col))),
                }
                line.push_str(&self.display(book, c, marked));
                prev = Some(c.col);
            }
            out.push(&line, Some(&r));
        }
    }
}

fn show_num(v: &str, fmt: &Fmt, d1904: bool) -> String {
    let Ok(x) = v.trim().parse::<f64>() else { return v.to_string() };
    match fmt {
        Fmt::Percent(d) => format!("{:.*}%", *d, x * 100.0),
        Fmt::Date { date, time } if x >= 0.0 => serial_to_text(x, d1904, *date, *time),
        _ => v.trim().to_string(),
    }
}

fn fmt_label(f: &Fmt) -> String {
    match f {
        Fmt::General => "general".into(),
        Fmt::Percent(d) => format!("percent({d})"),
        Fmt::Date { date: true, time: true } => "datetime".into(),
        Fmt::Date { date: true, .. } => "date".into(),
        Fmt::Date { .. } => "time".into(),
        Fmt::Other(c) => format!("{c:?}"),
    }
}

// ---------- see ----------

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let book = Book::load(pkg, true)?;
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
            out.push_str(&format!("{name} xlsx {}\n", plural(book.sheets.len(), "sheet")));
            (0..book.sheets.len()).collect()
        }
    };
    let mut left = picked.len();
    let mut marked = false;
    for i in picked {
        let sr = &book.sheets[i];
        if let Some(kind) = sr.other {
            out.push_str(&format!("s{} {} {kind}\n", i + 1, q(&sr.name, 40)));
            left -= 1;
            continue;
        }
        let bytes = pkg.read(&sr.part)?;
        let sheet = Sheet::parse(&bytes, pkg, &sr.part)?;
        if let Some((r, c)) = range.and_then(|g| g.single()) {
            out.push_str(&cell_detail(&sheet, &book, i, r, c, &mut marked));
            continue;
        }
        out.push_str(&sheet.summary(i, sr));
        out.push('\n');
        // Split what's left of the budget evenly over the sheets still to print.
        let mut lines = Lines::new(limit.saturating_sub(out.len()) / left.max(1));
        sheet.grid(&book, range, &mut lines, i, &mut marked);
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
    if marked {
        // Under the first line (the file header, or the sheet or cell line).
        let at = out.find('\n').unwrap_or(out.len());
        out.insert_str(at, &format!("\n{CACHED_NOTE}"));
    }
    Ok(out)
}

/// Explains the `?` that `see` puts after a formula result in a workbook that
/// will be recalculated on open (`fullCalcOnLoad`).
const CACHED_NOTE: &str = "? = result from before the last edit; recalculated when opened";

fn cell_detail(sheet: &Sheet, book: &Book, si: usize, r: u32, c: u32, marked: &mut bool) -> String {
    let label = format!("s{}.{}", si + 1, addr(r, c));
    let Some(cell) = sheet.cells.iter().find(|x| x.row == r && x.col == c) else {
        return format!("{label} empty\n");
    };
    let n = sheet.doc.node(cell.node);
    let t = match n.attr_exact("t").unwrap_or("n") {
        "s" | "inlineStr" | "str" => "string",
        "b" => "bool",
        "e" => "error",
        _ => "number",
    };
    let mut s = label;
    if let Some(f) = sheet.formula(cell) {
        s.push_str(&format!(" ={f}"));
    }
    match sheet.value(book, cell, false) {
        Some(v) => {
            // A cached formula result in a workbook that recalculates on open.
            let stale = book.full_calc && sheet.has_formula(cell);
            *marked |= stale;
            s.push_str(&format!(" {v}{} {t}", if stale { "?" } else { "" }));
        }
        None if !sheet.has_formula(cell) => s.push_str(" empty"),
        None => {}
    }
    if let Some(raw) = sheet.c(cell, "v").map(|v| sheet.doc.text(v)) {
        let fmt = book.fmt(n.attr_exact("s"));
        if t == "number" && *fmt != Fmt::General {
            s.push_str(&format!(" raw {raw} fmt {}", fmt_label(fmt)));
        }
    }
    s.push('\n');
    s
}

// ---------- do ----------

#[derive(Clone, Debug)]
enum NewVal {
    Num(String),
    /// `41%`: stored as the fraction; only valid in a percentage-formatted cell.
    Percent(String),
    /// `2025-11-30`: stored as a serial; only valid in a date-formatted cell.
    Date(String),
    Str(String),
    Bool(bool),
    Formula(String),
    Clear,
}

fn parse_value(a: &Arg, d1904: bool) -> Result<NewVal> {
    let t = &a.text;
    if a.quoted {
        check_text(t)?;
        if t.chars().count() > 32767 {
            bail!("text is longer than Excel's 32,767-character cell limit");
        }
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
    if let Some(serial) = iso_to_serial(t, d1904) {
        return Ok(NewVal::Date(serial.to_string()));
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

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let book = Book::load(pkg, false)?;
    let mut changes: Vec<Change> = Vec::new();
    let mut seen: HashSet<(usize, u32, u32)> = HashSet::new();
    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        let (r, val) = match op.verb.as_str() {
            "set" => {
                op.expect_args(2, "set <cell> <value>   (quote text: 'Q3'; =SUM(A1:A3); 41%; 2025-11-30)")
                    .with_context(ctx)?;
                (&op.args[0].text, parse_value(&op.args[1], book.date1904).with_context(ctx)?)
            }
            "clear" => {
                op.expect_args(1, "clear <cell>").with_context(ctx)?;
                (&op.args[0].text, NewVal::Clear)
            }
            v => bail!("{}: unknown verb '{v}' for xlsx; use set, clear", ctx()),
        };
        let (sheet, range) = book.parse_ref(r).with_context(ctx)?;
        if let Some(kind) = book.sheets[sheet].other {
            bail!("{}: s{} is a {kind}; only worksheets can be edited", ctx(), sheet + 1);
        }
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

    let mut out = Changes::default();
    let mut lines: Vec<(usize, String)> = Vec::new();
    let mut dropped_formula = false;
    let mut set_formula = false;
    let mut any_formula = book.calc_chain.is_some();
    let mut took: Vec<crate::Took> = Vec::new();

    for &si in &touched {
        let part = &book.sheets[si].part;
        let bytes = pkg.read(part)?;
        let sheet = Sheet::parse(&bytes, pkg, part)?;
        any_formula |= sheet.cells.iter().any(|c| sheet.has_formula(c));
        let mine: Vec<&Change> = changes.iter().filter(|c| c.sheet == si).collect();
        let edit = sheet_patches(&sheet, &book, si, &mine)?;
        dropped_formula |= edit.dropped;
        set_formula |= edit.formula;
        lines.extend(edit.lines);
        took.extend(edit.took);
        if !edit.patches.is_empty() {
            let new = crate::xml::apply(&bytes, edit.patches)?;
            crate::xml::check(&new).context("internal error: edited sheet doesn't parse")?;
            out.replaced.insert(part.clone(), new);
        }
    }
    lines.sort_by_key(|(op, _)| *op);
    let mut lines: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
    lines.extend(crate::took_notes(took));
    if out.replaced.is_empty() {
        return Ok(Plan { lines, changes: out });
    }
    if !any_formula {
        any_formula = book
            .sheets
            .iter()
            .enumerate()
            .filter(|(i, s)| s.other.is_none() && !touched.contains(i))
            .any(|(_, s)| pkg.read(&s.part).is_ok_and(|b| has_formula_bytes(&b)));
    }
    if set_formula || any_formula {
        let wb_bytes = pkg.read(&book.wb_part)?;
        if let Some(new) = full_calc_on_load(&wb_bytes)? {
            out.replaced.insert(book.wb_part.clone(), new);
            lines.push("· formulas recalculate on open".into());
        }
    }
    if dropped_formula
        && let Some(cc) = &book.calc_chain {
            drop_part(pkg, &book.wb_part, cc, "/calcChain", &mut out)?;
            lines.push("· calcChain dropped (Excel rebuilds it)".into());
        }
    Ok(Plan { lines, changes: out })
}

/// Any `<f>` / `<x:f ...>` element.
fn has_formula_bytes(b: &[u8]) -> bool {
    b.windows(3)
        .any(|w| matches!(w[0], b'<' | b':') && w[1] == b'f' && matches!(w[2], b'>' | b' ' | b'/'))
}

struct SheetEdit {
    patches: Vec<Patch>,
    /// (op index, reply line)
    lines: Vec<(usize, String)>,
    /// A formula cell was overwritten or cleared.
    dropped: bool,
    /// A formula was written.
    formula: bool,
    /// Cells that took a date or percent format from the cell above.
    took: Vec<crate::Took>,
}

fn sheet_patches(sheet: &Sheet, book: &Book, si: usize, changes: &[&Change]) -> Result<SheetEdit> {
    let x = &sheet.x;
    let Some(sd) = sheet.sheet_data else { bail!("s{} has no sheetData", si + 1) };
    let cellmap: HashMap<(u32, u32), &Cell> = sheet.cells.iter().map(|c| ((c.row, c.col), c)).collect();
    let rowmap: HashMap<u32, &Row> = sheet.rows.iter().map(|r| (r.r, r)).collect();
    let mut edit = SheetEdit { patches: Vec::new(), lines: Vec::new(), dropped: false, formula: false, took: Vec::new() };
    // New cells, grouped by row, each as (col, xml).
    let mut row_inserts: BTreeMap<u32, Vec<(u32, String)>> = BTreeMap::new();
    let mut new_rows: BTreeMap<u32, Vec<(u32, String)>> = BTreeMap::new();
    let mut grow: Option<Range> = None;
    // Grouped inserts carry the first op's index.
    let op = changes.first().map(|c| c.op).unwrap_or(0);

    for ch in changes {
        let label = format!("s{}.{}", si + 1, addr(ch.row, ch.col));
        validate(sheet, ch.row, ch.col, &label).with_context(|| format!("op {} `{}`", ch.op + 1, ch.source))?;
        let a = addr(ch.row, ch.col);
        edit.formula |= matches!(ch.val, NewVal::Formula(_));
        if let Some(cell) = cellmap.get(&(ch.row, ch.col)) {
            let n = sheet.doc.node(cell.node);
            // A cell with no style of its own takes the format of the one above.
            let own = n.attr_exact("s").filter(|s| *s != "0");
            let lent = if own.is_none() && !suits(&ch.val, book.fmt(None)) {
                extend_format(sheet, book, ch.row, ch.col, &ch.val)
            } else {
                None
            };
            let style = lent.as_ref().map(|(s, _)| s.as_str()).or(n.attr_exact("s"));
            need_format(book, &label, &ch.val, style).with_context(|| format!("op {} `{}`", ch.op + 1, ch.source))?;
            let had = sheet.has_content(cell);
            edit.dropped |= sheet.has_formula(cell);
            if matches!(ch.val, NewVal::Clear) && !had {
                continue;
            }
            // Keep the style and other attributes; t/vm/cm describe the old value.
            let mut keep: Vec<(String, String)> = n
                .attrs
                .iter()
                .filter(|(k, _)| !matches!(*k, "r" | "t" | "vm" | "cm"))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            if let Some((s, from)) = &lent {
                match keep.iter_mut().find(|(k, _)| k == "s") {
                    Some(kv) => kv.1 = s.clone(),
                    None => keep.push(("s".to_string(), s.clone())),
                }
                edit.took.push(took(si, ch, *from));
            }
            let mut xml = cell_xml(x, &a, &keep, &ch.val);
            // A cell may leave out its `r` and is then placed by the cell before
            // it, so a cleared cell must stay when a cell after it does that.
            let placed_by_it = || {
                rowmap.get(&ch.row).is_some_and(|row| {
                    sheet.cells[row.cells.clone()].iter().any(|c| c.col > ch.col && sheet.doc.node(c.node).attr_exact("r").is_none())
                })
            };
            if xml.is_empty() && placed_by_it() {
                xml = format!("<{x}c r=\"{a}\"/>");
            }
            edit.patches.push(Patch::replace(n, xml, ch.op));
            edit.lines.push((ch.op, change_line(book, &label, &ch.val, style, had)));
        } else {
            if matches!(ch.val, NewVal::Clear) {
                continue;
            }
            let mut style = default_style(sheet, &rowmap, ch.row, ch.col);
            if style.is_none() && !suits(&ch.val, book.fmt(None))
                && let Some((s, from)) = extend_format(sheet, book, ch.row, ch.col, &ch.val) {
                    edit.took.push(took(si, ch, from));
                    style = Some(s);
                }
            need_format(book, &label, &ch.val, style.as_deref()).with_context(|| format!("op {} `{}`", ch.op + 1, ch.source))?;
            let keep: Vec<(String, String)> = style.iter().map(|s| ("s".to_string(), s.clone())).collect();
            let xml = cell_xml(x, &a, &keep, &ch.val);
            let target = if rowmap.contains_key(&ch.row) { &mut row_inserts } else { &mut new_rows };
            target.entry(ch.row).or_default().push((ch.col, xml));
            grow.get_or_insert(Range::cell(ch.row, ch.col)).extend(ch.row, ch.col);
            edit.lines.push((ch.op, change_line(book, &label, &ch.val, style.as_deref(), false)));
        }
    }

    // New cells in existing rows: before the first cell to their right.
    for (r, mut cells) in row_inserts {
        cells.sort_by_key(|c| c.0);
        let row = rowmap[&r];
        let existing = &sheet.cells[row.cells.clone()];
        let mut groups: BTreeMap<usize, String> = BTreeMap::new();
        for (col, xml) in cells {
            let at = existing
                .iter()
                .find(|c| c.col > col)
                .map(|c| sheet.doc.node(c.node).start)
                .unwrap_or(sheet.doc.node(row.node).close_start);
            groups.entry(at).or_default().push_str(&xml);
        }
        for (at, text) in groups {
            edit.patches.push(sheet.doc.insert_into(row.node, Some(at), text, op));
        }
    }
    // New rows: before the first row below them.
    let mut groups: BTreeMap<usize, String> = BTreeMap::new();
    for (r, mut cells) in new_rows {
        cells.sort_by_key(|c| c.0);
        let body: String = cells.into_iter().map(|c| c.1).collect();
        let next = sheet.rows.partition_point(|row| row.r <= r);
        let at = sheet
            .rows
            .get(next)
            .map(|row| sheet.doc.node(row.node).start)
            .unwrap_or(sheet.doc.node(sd).close_start);
        groups.entry(at).or_default().push_str(&format!("<{x}row r=\"{r}\">{body}</{x}row>"));
    }
    for (at, text) in groups {
        edit.patches.push(sheet.doc.insert_into(sd, Some(at), text, op));
    }
    // Grow <dimension> if new cells fall outside it.
    if let (Some(g), Some(dim)) = (grow, sheet.dimension) {
        let dn = sheet.doc.node(dim);
        let cur = dn.attr("ref").and_then(|v| parse_range(v).ok());
        let mut merged = g;
        // An empty sheet's dimension is a placeholder "A1".
        if let Some(c) = cur.filter(|_| sheet.used().is_some()) {
            merged.extend(c.r1, c.c1);
            merged.extend(c.r2, c.c2);
        }
        if Some(merged) != cur {
            let text = format!("<{x}dimension ref=\"{}\"/>", merged.show());
            edit.patches.push(Patch::replace(dn, text, op));
        }
    }
    Ok(edit)
}

fn took(si: usize, ch: &Change, from_row: u32) -> crate::Took {
    let kind = if matches!(ch.val, NewVal::Percent(_)) { "percent" } else { "date" };
    crate::Took {
        op: ch.op,
        cell: format!("s{}.{}", si + 1, addr(ch.row, ch.col)),
        kind,
        from: format!("s{}.{}", si + 1, addr(from_row, ch.col)),
    }
}

fn validate(sheet: &Sheet, r: u32, c: u32, label: &str) -> Result<()> {
    if let Some((g, what)) = sheet.arrays.iter().find(|(g, _)| g.contains(r, c)) {
        bail!("{label} is part of {what} {}; editing {what}s isn't supported yet", g.show());
    }
    if let Some(g) = sheet.shared_masters.get(&(r, c)) {
        bail!(
            "{label} holds the shared formula that {} copies; editing it isn't supported yet (edit the other cells, or rewrite them all)",
            g.show()
        );
    }
    if let Some(m) = sheet.merged.iter().find(|m| m.contains(r, c) && (m.r1, m.c1) != (r, c)) {
        bail!("{label} is inside merged {}; set {} instead", m.show(), addr(m.r1, m.c1));
    }
    if let Some(t) = sheet.tables.iter().find(|t| t.header && r == t.range.r1 && t.range.contains(r, c)) {
        bail!("{label} is a header of table {}; renaming table columns isn't supported yet", t.name);
    }
    Ok(())
}

/// Style for a new cell: the row's if it has a custom format, else its column's.
fn default_style(sheet: &Sheet, rows: &HashMap<u32, &Row>, r: u32, c: u32) -> Option<String> {
    if let Some(n) = rows.get(&r).map(|row| sheet.doc.node(row.node))
        && matches!(n.attr("customFormat"), Some("1") | Some("true"))
            && let Some(s) = n.attr_exact("s") {
                return Some(s.to_string());
            }
    sheet
        .cols
        .iter()
        .find(|(min, max, _)| c >= *min && c <= *max)
        .and_then(|(_, _, s)| s.clone())
        .filter(|s| s != "0")
}

fn cell_xml(x: &str, a: &str, keep: &[(String, String)], v: &NewVal) -> String {
    let mut attrs = format!("r=\"{a}\"");
    for (k, val) in keep {
        attrs.push_str(&format!(" {k}=\"{}\"", esc_attr(val)));
    }
    match v {
        NewVal::Num(n) | NewVal::Percent(n) | NewVal::Date(n) => format!("<{x}c {attrs}><{x}v>{n}</{x}v></{x}c>"),
        NewVal::Bool(b) => format!("<{x}c {attrs} t=\"b\"><{x}v>{}</{x}v></{x}c>", u8::from(*b)),
        NewVal::Str(s) => format!(
            "<{x}c {attrs} t=\"inlineStr\"><{x}is><{x}t xml:space=\"preserve\">{}</{x}t></{x}is></{x}c>",
            esc_text(&esc_xstring(s))
        ),
        NewVal::Formula(f) => format!("<{x}c {attrs}><{x}f>{}</{x}f></{x}c>", esc_text(f)),
        // A styled empty cell keeps its formatting; an unstyled one goes away.
        NewVal::Clear if keep.iter().any(|(k, _)| k == "s") => format!("<{x}c {attrs}/>"),
        NewVal::Clear => String::new(),
    }
}

/// Does number format `f` display `v` as written? Only a percentage or a
/// date needs a particular format.
fn suits(v: &NewVal, f: &Fmt) -> bool {
    match v {
        NewVal::Percent(_) => matches!(f, Fmt::Percent(_)),
        NewVal::Date(_) => matches!(f, Fmt::Date { date: true, .. }),
        _ => true,
    }
}

/// `41%` and dates are stored as plain numbers, so they only read back right
/// in a cell that is already formatted for them. Refuse otherwise rather than
/// store 0.41 or 45991 silently (styles.xml is never touched).
fn need_format(book: &Book, label: &str, v: &NewVal, style: Option<&str>) -> Result<()> {
    if suits(v, book.fmt(style)) {
        return Ok(());
    }
    match v {
        NewVal::Percent(x) => {
            bail!("{label} isn't formatted as a percentage, so the value would not display as one; set the fraction {x} or format the cell first")
        }
        _ => bail!("{label} isn't formatted as a date; quote the value to store it as text, or format the cell first"),
    }
}

/// How many non-empty rows above a cell are searched for a format to extend.
const FORMAT_LOOKUP_ROWS: usize = 20;

/// Excel's "extend list formats": a date or percentage typed into a cell with
/// no style of its own takes the style of the nearest cell above it in the
/// same column whose number format suits the value. Looks through the next
/// [`FORMAT_LOOKUP_ROWS`] non-empty rows up; returns the style index and that
/// cell's row. Only a cell's `s` attribute is copied: styles.xml is untouched.
fn extend_format(sheet: &Sheet, book: &Book, r: u32, c: u32, v: &NewVal) -> Option<(String, u32)> {
    if matches!(v, NewVal::Num(_) | NewVal::Str(_) | NewVal::Bool(_) | NewVal::Formula(_) | NewVal::Clear) {
        return None;
    }
    let above = sheet.rows.partition_point(|row| row.r < r);
    let mut seen = 0;
    for row in sheet.rows[..above].iter().rev() {
        let cells = &sheet.cells[row.cells.clone()];
        if !cells.iter().any(|x| sheet.has_content(x)) {
            continue;
        }
        seen += 1;
        if seen > FORMAT_LOOKUP_ROWS {
            break;
        }
        let Some(cell) = cells.iter().find(|x| x.col == c && sheet.has_content(x)) else { continue };
        let style = sheet.doc.node(cell.node).attr_exact("s").filter(|s| *s != "0");
        if let Some(s) = style.filter(|s| suits(v, book.fmt(Some(s)))) {
            return Some((s.to_string(), row.r));
        }
    }
    None
}

fn change_line(book: &Book, label: &str, v: &NewVal, style: Option<&str>, had: bool) -> String {
    let shown = match v {
        NewVal::Num(n) | NewVal::Percent(n) | NewVal::Date(n) => show_num(n, book.fmt(style), book.date1904),
        NewVal::Bool(b) => if *b { "TRUE".into() } else { "FALSE".into() },
        NewVal::Str(s) => q(s, 60),
        NewVal::Formula(f) => format!("={f}"),
        NewVal::Clear => return format!("- {label}"),
    };
    format!("{} {label} {shown}", if had { "~" } else { "+" })
}

/// Set `<calcPr fullCalcOnLoad="1"/>`; None if it is already set.
fn full_calc_on_load(wb: &[u8]) -> Result<Option<Vec<u8>>> {
    let d = Doc::parse(wb)?;
    let prefix = d.node(d.root).prefix();
    if let Some(cp) = d.child(d.root, "calcPr") {
        let n = d.node(cp);
        if matches!(n.attr("fullCalcOnLoad"), Some("1") | Some("true")) {
            return Ok(None);
        }
        let mut tag = format!("<{}", n.name);
        for (k, v) in n.attrs.iter().filter(|(k, _)| *k != "fullCalcOnLoad") {
            tag.push_str(&format!(" {k}=\"{}\"", esc_attr(v)));
        }
        tag.push_str(if n.empty { " fullCalcOnLoad=\"1\"/>" } else { " fullCalcOnLoad=\"1\">" });
        // Only the start tag changes.
        let p = Patch { start: n.start, end: n.open_end, text: tag, op: 0 };
        return Ok(Some(crate::xml::apply(wb, vec![p])?));
    }
    // CT_Workbook order: ... sheets, functionGroups, externalReferences, definedNames, calcPr ...
    let after = ["definedNames", "externalReferences", "functionGroups", "sheets"]
        .iter()
        .find_map(|l| d.child(d.root, l))
        .context("workbook has no <sheets>")?;
    let p = Patch::insert(d.node(after).end, format!("<{prefix}calcPr fullCalcOnLoad=\"1\"/>"), 0);
    Ok(Some(crate::xml::apply(wb, vec![p])?))
}

/// Remove a part plus its relationship and content-type override.
fn drop_part(pkg: &Package, owner: &str, part: &str, kind: &str, out: &mut Changes) -> Result<()> {
    fn remove_where(bytes: &[u8], child: &str, hit: impl Fn(&crate::xml::Node) -> bool) -> Result<Vec<u8>> {
        let d = Doc::parse(bytes)?;
        let ps = d.children_named(d.root, child).filter(|&c| hit(d.node(c))).map(|c| Patch::remove(d.node(c), 0)).collect();
        crate::xml::apply(bytes, ps)
    }
    out.removed.insert(part.to_string());
    let rels_path = pkg::rels_path(owner);
    let rels = remove_where(&pkg.read(&rels_path)?, "Relationship", |n| n.attr("Type").is_some_and(|t| t.ends_with(kind)))?;
    out.replaced.insert(rels_path, rels);
    let ct = "[Content_Types].xml";
    let name = format!("/{part}");
    let types = remove_where(&pkg.read(ct)?, "Override", |n| n.attr("PartName").is_some_and(|p| p.eq_ignore_ascii_case(&name)))?;
    out.replaced.insert(ct.to_string(), types);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_and_cols() {
        assert_eq!(parse_cell("B3"), Some((3, 2)));
        assert_eq!(parse_cell("$AA$10"), Some((10, 27)));
        assert_eq!(parse_cell("XFD1048576"), Some((1048576, 16384)));
        assert_eq!(parse_cell("XFE1"), None);
        assert_eq!(col_name(27), "AA");
        assert_eq!(col_name(16384), "XFD");
    }

    #[test]
    fn dates() {
        assert_eq!(serial_to_text(45991.0, false, true, false), "2025-11-30");
        assert_eq!(serial_to_text(45991.5, false, true, true), "2025-11-30T12:00");
        assert_eq!(iso_to_serial("2025-11-30", false), Some(45991.0));
        assert_eq!(iso_to_serial("1900-01-01", false), Some(1.0));
        assert_eq!(serial_to_text(1.0, false, true, false), "1900-01-01");
        assert_eq!(iso_to_serial("2025-13-01", false), None);
        assert_eq!(iso_to_serial("2025-02-30", false), None);
        assert_eq!(iso_to_serial("2024-02-29", false), Some(45351.0));
        assert_eq!(serial_to_text(45991.0 + 86399.6 / 86400.0, false, true, true), "2025-12-01");
    }

    #[test]
    fn formats() {
        assert_eq!(classify("0.0%"), Fmt::Percent(1));
        assert_eq!(classify("yyyy-mm-dd"), Fmt::Date { date: true, time: false });
        assert_eq!(classify("[h]:mm:ss"), Fmt::Date { date: false, time: true });
        assert_eq!(classify("[Red]#,##0"), Fmt::Other("[Red]#,##0".into()));
        assert_eq!(classify("\"Day\" 0"), Fmt::Other("\"Day\" 0".into()));
    }

    #[test]
    fn shifts_shared_formulas() {
        assert_eq!(shift_formula("SUM(B2:C2)", 1, 0), "SUM(B3:C3)");
        assert_eq!(shift_formula("$A$1+A1", 2, 1), "$A$1+B3");
        assert_eq!(shift_formula("LOG10(A1)&\"B2\"", 1, 0), "LOG10(A2)&\"B2\"");
        assert_eq!(shift_formula("'My Sheet'!A1*Sheet2!B$2", 1, 1), "'My Sheet'!B2*Sheet2!C$2");
    }

    #[test]
    fn shifts_whole_columns_and_rows_but_not_table_columns() {
        assert_eq!(shift_formula("SUM(A:A)+SUM($A:B)+Data!C:C", 1, 1), "SUM(B:B)+SUM($A:C)+Data!D:D");
        assert_eq!(shift_formula("SUM(3:3)+SUM(3:$4)", 1, 1), "SUM(4:4)+SUM(4:$4)");
        assert_eq!(shift_formula("SUM(T[Q1])+T[[#Totals],[Q2]]+[1]Data!A1", 1, 0), "SUM(T[Q1])+T[[#Totals],[Q2]]+[1]Data!A2");
        assert_eq!(shift_formula("IF(A1>1,A1:B2,12)", 1, 0), "IF(A2>1,A2:B3,12)");
    }

    #[test]
    fn hex_escapes_in_cell_text() {
        assert_eq!(unesc_xstring("a_x000D_b".into()), "a\rb");
        assert_eq!(unesc_xstring("_x005F_x0041_".into()), "_x0041_");
        for s in ["_x0041_b", "a_x000D_", "_x_x0041_", "_x005F_", "é_x00e9_", "_x12_", "_xZZZZ_", "plain"] {
            assert_eq!(unesc_xstring(esc_xstring(s)), s, "{s}");
        }
        assert_eq!(esc_xstring("_x0041_b"), "_x005F_x0041_b");
        assert_eq!(esc_xstring("my_xray_file"), "my_xray_file");
    }

    #[test]
    fn values() {
        let a = |t: &str, quoted| Arg { text: t.into(), quoted };
        assert!(matches!(parse_value(&a("42", false), false).unwrap(), NewVal::Num(n) if n == "42"));
        assert!(matches!(parse_value(&a("41%", false), false).unwrap(), NewVal::Percent(n) if n == "0.41"));
        assert!(matches!(parse_value(&a("42", true), false).unwrap(), NewVal::Str(_)));
        assert!(matches!(parse_value(&a("=A1*2", false), false).unwrap(), NewVal::Formula(f) if f == "A1*2"));
        assert!(matches!(parse_value(&a("inf", false), false).unwrap(), NewVal::Str(_)));
        assert!(matches!(parse_value(&a("2025-11-30", false), false).unwrap(), NewVal::Date(n) if n == "45991"));
    }
}
