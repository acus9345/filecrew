//! PDF forms: see the AcroForm fields, fill them by incremental update.
//!
//! A PDF is not a ZIP package, so `lib.rs` never opens a [`crate::pkg::Package`]
//! for it. It reads the whole file (`pkg::read_file`), calls the two
//! functions below, and saves any returned bytes with `pkg::atomic_write`:
//!
//! - [`see`]: the compact tree (or one ref's detail when `opts.focus` is
//!   set), shaped like `docx::see`.
//! - [`plan`]: apply the parsed ops in memory. Returns the reply lines and the
//!   complete new file, which is the original bytes untouched with one
//!   update appended; it never writes anything itself.
//!
//! Refs are `f1`, `f2`... for the form's fields in tree order; a field's full
//! name (`name`, `addr.city`) works too. Ops: `set <field> <value>` (text, a
//! choice option, a radio state, `on`/`off` for a check box) and
//! `clear <field>`. Page text is read (`pg1`, `pg2.l30:pg5`, see [`pages`]);
//! `sub pg1 'old' 'new'` changes text one show operator draws (see [`retext`]).
//!
//! The update changes only what a field edit needs: the field's `/V`, its
//! widgets' `/AS` (check boxes and radios) or `/AP` (text and choice fields,
//! with a new uncompressed appearance stream), each spliced into the original
//! object's bytes. A file whose newest cross-reference section is a stream
//! (PDF 1.5, often with objects inside object streams) is read and updated
//! too: the update ends in a cross-reference stream, and an object that sat in
//! an object stream is written out again as a plain object. Anything outside
//! what is tested is refused: encryption, filters other than FlateDecode on
//! those two kinds of stream, XFA, signed files, read-only fields, rich text,
//! password and comb fields, push buttons.
//!
//! The parser reads hostile input: every offset and length is checked, nesting
//! and object sizes are bounded, and no input can panic it.

mod ap;
mod cjk;
mod content;
mod crypt;
mod file;
mod filter;
mod fonts;
mod form;
mod lex;
mod pages;
mod retext;
mod text;
mod update;

#[cfg(test)]
mod tests;

use crate::script::Op;
use crate::{Lines, SeeOpts, plural, q};
use anyhow::{Context, Result, bail};
use file::File;
use form::{Change, Form};
use std::collections::HashMap;
use update::Updates;

pub fn see(bytes: &[u8], name: &str, opts: &SeeOpts) -> Result<String> {
    let file = File::open(bytes)?;
    let form = Form::load(&file)?;
    // The page tree is walked only when pages are printed. A broken one
    // still leaves the form fields readable.
    let walk = || match pages::pages(&file) {
        Ok(p) => (p, None),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    };
    let n = form.fields.len();
    let limit = if opts.full { usize::MAX } else { opts.budget };
    let mut out = Lines::new(limit);
    let mut fonts = pages::FontCache::default();
    let Some(f) = &opts.focus else {
        let (pages, tree_err) = walk();
        let count = if tree_err.is_none() { Some(pages.len()) } else { form.pages() };
        let pages_text = match count {
            Some(p) => plural(p, "page"),
            None => "unknown page count".to_string(),
        };
        out.force(&format!("{name} pdf {pages_text}, {}", plural(n, "form field")));
        if let Some(sec) = &file.security {
            let copy = if sec.restricts_copy { "; its owner restricts copying text" } else { "" };
            out.force(&format!("· encrypted, opens without a password: read only{copy}"));
        }
        if let Some(e) = &tree_err {
            out.force(&format!("· page text not read: {e}"));
        }
        push_fields(&mut out, &form, 0..n)?;
        if !pages.is_empty() {
            emit_pages(&mut out, &file, &pages, &mut fonts, 1, 1, pages.len(), opts.full);
        }
        return Ok(out.finish(name));
    };
    // A field whose name looks like a page ref (`pg1`) is still the field.
    if let Some((first, line, last)) = page_ref(f).filter(|_| form.resolve_ref(f).is_err()) {
        let (pages, tree_err) = walk();
        let total = pages.len();
        if first == 0 || last < first || last > total {
            match &tree_err {
                Some(e) => bail!("can't read the pages: {e}"),
                None => bail!("no page {}; this PDF has {}", f.trim(), plural(total, "page")),
            }
        }
        if line > 1 {
            out.force(&format!("pg{first} from line {line}"));
        }
        emit_pages(&mut out, &file, &pages, &mut fonts, first, line, last, opts.full);
        return Ok(out.finish(name));
    }
    match form.range(f)? {
        Some(rg) => push_fields(&mut out, &form, rg)?,
        None => {
            let i = form.resolve_ref(f)?;
            out.force(&form.line(i)?);
            out.force(&form.detail(i)?);
        }
    }
    Ok(out.finish(name))
}

/// One line per field in `range`.
fn push_fields(out: &mut Lines, form: &Form, range: std::ops::Range<usize>) -> Result<()> {
    let n = form.fields.len();
    for i in range {
        if out.full() {
            out.push("", None);
            continue;
        }
        // The "more" hint reads on from here to the last field.
        let hint = format!("f{}:f{n}", i + 1);
        out.push(&form.line(i)?, Some(&hint));
    }
    Ok(())
}

/// `pg3`, `pg3:pg7` or `pg3.l40:pg7` as (first page, first line, last page), 1-based.
fn page_ref(r: &str) -> Option<(usize, usize, usize)> {
    let r = r.trim().to_ascii_lowercase();
    let (a, b) = match r.split_once(':') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (r, None),
    };
    let (page, line) = match a.split_once(".l") {
        Some((p, l)) => (p.to_string(), l.parse::<usize>().ok().filter(|&l| l > 0)?),
        None => (a, 1),
    };
    let first = page.strip_prefix("pg")?.parse::<usize>().ok()?;
    let last = match b {
        Some(b) => b.strip_prefix("pg")?.parse::<usize>().ok()?,
        None => first,
    };
    Some((first, line, last))
}

/// Longest text line printed within a budget; `--full` prints it whole.
const MAX_LINE: usize = 1000;

/// Pages `first..=last` (1-based): a `pgN` line each, then its text lines
/// indented, starting at line `line` of the first page (whose header the
/// caller has printed when `line > 1`). Once the budget is spent, the
/// remaining pages are counted without being read.
#[allow(clippy::too_many_arguments)]
fn emit_pages(
    out: &mut Lines,
    file: &File,
    pages: &[pages::Page],
    fonts: &mut pages::FontCache,
    first: usize,
    line: usize,
    last: usize,
    full: bool,
) {
    let n = pages.len();
    let upto = |i: usize| if i == n { String::new() } else { format!(":pg{n}") };
    for i in first..=last {
        if out.full() {
            out.skip(|| format!("pg{i}{}", upto(i)));
            continue;
        }
        let start = if i == first { line } else { 1 };
        let text = pages::text(file, &pages[i - 1], fonts);
        if start > 1
            && let Err(e) = &text
        {
            out.push(&format!("pg{i} text not read: {e:#}"), Some(&format!("pg{i}{}", upto(i))));
        }
        if start == 1 {
            let head = match &text {
                Err(e) => format!("pg{i} text not read: {e:#}"),
                Ok(t) if t.lines.is_empty() && t.unmapped == 0 => format!("pg{i} no text"),
                Ok(t) if t.unmapped > 0 => {
                    format!("pg{i} ({} without a Unicode map left out)", plural(t.unmapped, "character"))
                }
                Ok(_) => format!("pg{i}"),
            };
            if !out.push(&head, Some(&format!("pg{i}{}", upto(i)))) {
                continue;
            }
        }
        let Ok(t) = text else { continue };
        for (j, l) in t.lines.iter().enumerate().skip(start - 1) {
            if out.full() {
                out.skip(|| format!("pg{i}.l{}{}", j + 1, upto(i)));
                continue;
            }
            let shown = if !full && l.chars().count() > MAX_LINE {
                format!("  {}…", l.chars().take(MAX_LINE).collect::<String>())
            } else {
                format!("  {l}")
            };
            out.push(&shown, Some(&format!("pg{i}.l{}{}", j + 1, upto(i))));
        }
    }
}

pub fn plan(bytes: &[u8], ops: &[Op]) -> Result<(Vec<String>, Option<Vec<u8>>)> {
    // Verbs are checked before the file is opened: what a PDF edit can do is
    // the same whatever the file is.
    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        match op.verb.as_str() {
            "set" | "clear" | "sub" => {}
            "replace" | "insert" | "delete" | "style" => bail!(
                "{}: a PDF's page text changes only with sub pgN 'old' 'new' (text is not added, removed or restyled); form fields with set <field> '<value>' or clear <field>",
                ctx()
            ),
            v => bail!("{}: unknown verb '{v}' for pdf; use set, clear, sub", ctx()),
        }
    }
    let file = File::open(bytes)?;
    if file.security.is_some() {
        bail!("this PDF is encrypted; filecrew reads it but can't edit it");
    }
    let form = Form::load(&file)?;
    if form.fields.is_empty() && ops.iter().any(|op| op.verb != "sub") {
        bail!("this PDF has no form fields to fill");
    }
    form.check_editable_file()?;
    if file.next_num > update::MAX_OBJECT {
        bail!(
            "PDF's /Size is {}; filecrew only edits files whose object numbers stay below {}",
            file.next_num,
            update::MAX_OBJECT + 1
        );
    }

    // The last op on a field wins; the reply shows each field once, in the
    // order the ops first named it.
    let mut order: Vec<usize> = Vec::new();
    let mut changes: HashMap<usize, Change> = HashMap::new();
    let mut text_edits: Vec<retext::Edit> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        let (field, change) = match op.verb.as_str() {
            "sub" => {
                op.expect_args(3, "sub pgN 'old' 'new'").with_context(ctx)?;
                let r = op.args[0].text.trim().to_ascii_lowercase();
                let (page, line) = match page_ref(&r).filter(|_| !r.contains(':')) {
                    Some((p, l, _)) => (p, r.contains(".l").then_some(l)),
                    None => bail!("{}: sub changes page text, so its ref is a page or a line of one: pg1, pg2.l14", ctx()),
                };
                text_edits.push(retext::Edit {
                    page,
                    line,
                    old: op.args[1].text.clone(),
                    new: op.args[2].text.clone(),
                    ctx: ctx(),
                });
                continue;
            }
            "set" => {
                op.expect_args(2, "set <field> <value>").with_context(ctx)?;
                let f = form.resolve_ref(&op.args[0].text).with_context(ctx)?;
                (f, form.change_set(f, &op.args[1].text).with_context(ctx)?)
            }
            _ => {
                op.expect_args(1, "clear <field>").with_context(ctx)?;
                let f = form.resolve_ref(&op.args[0].text).with_context(ctx)?;
                (f, form.change_clear(f).with_context(ctx)?)
            }
        };
        if changes.insert(field, change).is_none() {
            order.push(field);
        }
    }

    let mut upd = Updates::new(file.next_num);
    let mut dropped: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    for &i in &order {
        let change = &changes[&i];
        if form.apply(i, change, &mut upd)? {
            dropped.push(format!("f{}", i + 1));
        }
        let shown = match change {
            Change::Check(_) => Form::expected(change),
            Change::Radio(None) => "off".to_string(),
            _ => q(&Form::expected(change), 60),
        };
        lines.push(format!("~ f{} {shown}", i + 1));
    }
    if !dropped.is_empty() {
        form.ensure_need_appearances(&mut upd);
        lines.push(format!(
            "· {}: no appearance could be built from the PDF's own font, so the stored one was dropped; NeedAppearances is set and viewers redraw the field from its value",
            field_list(&dropped)
        ));
    }
    let mut expects = Vec::new();
    if !text_edits.is_empty() {
        let pages = pages::pages(&file).context("can't read the pages")?;
        for e in &mut text_edits {
            if e.page == 0 || e.page > pages.len() {
                bail!("{}: no page pg{}; this PDF has {}", e.ctx, e.page, plural(pages.len(), "page"));
            }
            e.page -= 1;
        }
        let (text_lines, x) = retext::apply(&file, &pages, &text_edits, &mut upd)?;
        lines.extend(text_lines);
        expects = x;
    }
    let out = upd.write(&file)?;
    verify(bytes, &out, &form, &changes, &expects)?;
    Ok((lines, Some(out)))
}

/// `f1, f2, f3`, or for a long run the first 20 and a count, so one note
/// can't take the whole reply on a form with hundreds of such fields.
fn field_list(names: &[String]) -> String {
    const SHOWN: usize = 20;
    if names.len() <= SHOWN {
        return names.join(", ");
    }
    format!("{} … (+{} more)", names[..SHOWN].join(", "), names.len() - SHOWN)
}

/// Re-read the new file: the original is an exact prefix, every field is
/// still there, edited fields hold what was asked and the rest are as they were.
fn verify(orig: &[u8], out: &[u8], before: &Form, changes: &HashMap<usize, Change>, text: &[retext::Expect]) -> Result<()> {
    if !out.starts_with(orig) {
        bail!("internal error: the update does not keep the original bytes");
    }
    let file = File::open(out).context("internal error: the updated PDF does not parse")?;
    let after = Form::load(&file).context("internal error: the updated form does not parse")?;
    if after.fields.len() != before.fields.len() {
        bail!("internal error: the update changed the number of fields");
    }
    for (i, (b, a)) in before.fields.iter().zip(&after.fields).enumerate() {
        if a.name != b.name {
            bail!("internal error: the update renamed f{}", i + 1);
        }
        let want = match changes.get(&i) {
            Some(c) => Form::expected(c),
            None => before.display_value(b)?,
        };
        let got = after.display_value(a)?;
        if got != want {
            bail!("internal error: f{} reads back as {} instead of {}", i + 1, q(&got, 40), q(&want, 40));
        }
    }
    if !text.is_empty() {
        let pages = pages::pages(&file).context("internal error: the updated pages do not read")?;
        retext::verify(&file, &pages, text)?;
    }
    Ok(())
}
