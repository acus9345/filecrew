//! Helpers the format modules share: text substitution across runs (docx,
//! pptx, odt), paragraph-style lookup (docx, odt) and spreadsheet addresses
//! (xlsx, ods).

use crate::{cell, q};
use anyhow::{Result, bail};

// ---------- text substitution ----------

/// Byte lengths of the common prefix and suffix of `a` and `b` (char-aligned, non-overlapping).
pub(crate) fn affixes(a: &str, b: &str) -> (usize, usize) {
    let cp: usize = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let cs: usize = a[cp..]
        .chars()
        .rev()
        .zip(b[cp..].chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum();
    (cp, cs)
}

/// Replace `old` with `new` in one stretch of adjacent run texts, which are
/// matched as if they were one string. Returns the new text of each run and
/// the number of matches. `aff` is `affixes(old, new)`: only the differing
/// middle is rewritten, so "grew 12%" → "grew 14%" touches just the "2" and a
/// bold "12%" stays bold. A pure insertion takes the formatting of the
/// character before it.
pub(crate) fn sub_stretch<S: AsRef<str>>(texts: &[S], old: &str, new: &str, aff: (usize, usize)) -> (Vec<String>, usize) {
    let (cp, cs) = aff;
    let ins = &new[cp..new.len() - cs];
    let joined: String = texts.iter().map(AsRef::as_ref).collect();
    let mut bounds = vec![0usize];
    for t in texts {
        bounds.push(bounds.last().copied().unwrap_or(0) + t.as_ref().len());
    }
    let last = texts.len().saturating_sub(1);
    let seg_at = |pos: usize| (0..texts.len()).find(|&k| pos < bounds[k + 1]).unwrap_or(last);
    let mut news = vec![String::new(); texts.len()];
    let push_range = |news: &mut Vec<String>, from: usize, to: usize| {
        let mut pos = from;
        while pos < to {
            let k = seg_at(pos);
            let end = to.min(bounds[k + 1]);
            news[k].push_str(&joined[pos..end]);
            pos = end;
        }
    };
    let (mut cur, mut count) = (0, 0);
    for (ms, _) in joined.match_indices(old) {
        let (es, ee) = (ms + cp, ms + old.len() - cs);
        push_range(&mut news, cur, es);
        let k = if ee > es || es == 0 { seg_at(es) } else { seg_at(es - 1) };
        news[k].push_str(ins);
        cur = ee;
        count += 1;
    }
    push_range(&mut news, cur, joined.len());
    (news, count)
}

// ---------- paragraph styles ----------

/// `Heading 2` → `h2`, `List Paragraph` → `li`, a style in `plain` → none,
/// anything else its lower-case name without spaces.
pub(crate) fn abbrev(style: &str, plain: &[&str]) -> Option<String> {
    let l = style.to_ascii_lowercase().replace(' ', "");
    if let Some(n) = l.strip_prefix("heading")
        && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return Some(format!("h{n}"));
        }
    if plain.contains(&l.as_str()) {
        return None;
    }
    match l.as_str() {
        "listparagraph" => Some("li".into()),
        _ => Some(l),
    }
}

/// The id of the paragraph style `want` names, from `(id, readable name)`
/// pairs: its id or readable name in any case, with or without spaces, or
/// `h2` for `Heading 2`.
pub(crate) fn find_style(styles: &[(String, String)], want: &str) -> Option<String> {
    let want_l = want.to_ascii_lowercase();
    let alias = match want_l.strip_prefix('h') {
        Some(n) if n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()) => format!("heading{n}"),
        _ => want_l.clone(),
    };
    styles.iter().find_map(|(id, name)| {
        let name_l = name.to_ascii_lowercase();
        let keys = [id.to_ascii_lowercase(), name_l.replace(' ', ""), name_l];
        keys.iter().any(|k| *k == want_l || *k == alias).then(|| id.clone())
    })
}

// ---------- spreadsheet addresses and formulas ----------

/// Refuse a formula that can't be one, since a spreadsheet app reports the
/// whole file as damaged when it can't read a formula in it: unbalanced
/// parentheses, an open quote, or text in single quotes, which only name sheets.
pub(crate) fn check_formula(f: &str) -> Result<()> {
    let ch: Vec<char> = f.chars().collect();
    let (mut open, mut brackets, mut i) = (0usize, 0usize, 0);
    while i < ch.len() {
        let c = ch[i];
        i += 1;
        match c {
            // Inside `Table1[...]` a quote is an escape and parentheses are text.
            '\'' if brackets > 0 => i += 1,
            '[' => brackets += 1,
            ']' => brackets = brackets.saturating_sub(1),
            '"' | '\'' if brackets == 0 => {
                loop {
                    match ch.get(i) {
                        None => bail!("the formula has an unclosed {c} quote"),
                        Some(&d) if d == c && ch.get(i + 1) == Some(&c) => i += 2,
                        Some(&d) if d == c => break,
                        Some(_) => i += 1,
                    }
                }
                i += 1;
                if c == '\'' && ch.get(i) != Some(&'!') {
                    bail!("text inside a formula goes in double quotes; single quotes are only for sheet names, as in 'My Sheet'!A1");
                }
            }
            '(' if brackets == 0 => open += 1,
            ')' if brackets == 0 => match open.checked_sub(1) {
                Some(n) => open = n,
                None => bail!("the formula has a ')' with no '('"),
            },
            _ => {}
        }
    }
    if open > 0 {
        bail!("the formula has a '(' with no ')' (arguments are separated by ',')");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Range {
    pub c1: u32,
    pub r1: u32,
    pub c2: u32,
    pub r2: u32,
}

impl Range {
    pub(crate) fn cell(r: u32, c: u32) -> Range {
        Range { c1: c, r1: r, c2: c, r2: r }
    }
    pub(crate) fn single(&self) -> Option<(u32, u32)> {
        (self.c1 == self.c2 && self.r1 == self.r2).then_some((self.r1, self.c1))
    }
    pub(crate) fn contains(&self, r: u32, c: u32) -> bool {
        r >= self.r1 && r <= self.r2 && c >= self.c1 && c <= self.c2
    }
    /// Grow to cover cell (r, c).
    pub(crate) fn extend(&mut self, r: u32, c: u32) {
        self.c1 = self.c1.min(c);
        self.c2 = self.c2.max(c);
        self.r1 = self.r1.min(r);
        self.r2 = self.r2.max(r);
    }
    pub(crate) fn show(&self) -> String {
        match self.single() {
            Some((r, c)) => addr(r, c),
            None => format!("{}:{}", addr(self.r1, self.c1), addr(self.r2, self.c2)),
        }
    }
}

pub(crate) fn col_name(mut c: u32) -> String {
    let mut s = Vec::new();
    while c > 0 {
        s.push(b'A' + ((c - 1) % 26) as u8);
        c = (c - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

pub(crate) fn addr(r: u32, c: u32) -> String {
    format!("{}{r}", col_name(c))
}

/// Parse `B3` / `$B$3` into (row, col).
pub(crate) fn parse_cell(s: &str) -> Option<(u32, u32)> {
    let s = s.trim().replace('$', "");
    let split = s.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = s.split_at(split);
    if letters.is_empty() || letters.len() > 3 || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let col = letters.to_ascii_uppercase().bytes().fold(0u32, |a, b| a * 26 + (b - b'A' + 1) as u32);
    let row: u32 = digits.parse().ok()?;
    if row == 0 || row > 1_048_576 || col > 16_384 {
        return None;
    }
    Some((row, col))
}

pub(crate) fn parse_range(s: &str) -> Result<Range> {
    let (a, b) = s.split_once(':').unwrap_or((s, s));
    match (parse_cell(a), parse_cell(b)) {
        (Some((r1, c1)), Some((r2, c2))) => {
            let mut g = Range::cell(r1, c1);
            g.extend(r2, c2);
            Ok(g)
        }
        _ => bail!("bad cell ref '{s}'"),
    }
}

pub(crate) fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub(crate) fn show_str(s: &str, grid: bool) -> String {
    if !grid {
        return q(s, 2000);
    }
    let ambiguous = s.is_empty()
        || s.trim() != s
        || s.parse::<f64>().is_ok()
        || s.starts_with('=')
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("false")
        || s.contains(['\n', '"']);
    if ambiguous { q(s, 40) } else { cell(s, 40) }
}
