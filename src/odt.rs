//! OpenDocument text (.odt): read the body as refs, edit text in place.
//!
//! Refs are the docx ones: `p3` (body paragraph, list items flattened),
//! `t1` (table), `t1.r2.c3` (cell), `t1.r2.c3.p2` (paragraph in a cell),
//! `img1` (picture, read only). Edits splice `content.xml`; every other part
//! of the package is copied raw. Text is read the ODF way (mixed content,
//! `text:s` runs of spaces, tabs, line breaks) by [`crate::odf::para`].

use crate::odf::{self, Leaf, LeafKind, Ns, Para, Styles, child, is, text_xml};
use crate::pkg::{Changes, Package};
use crate::script::Op;
use crate::xml::{Doc, Patch};
use crate::{Lines, Plan, SeeOpts, cell, check_text, num, plural, q};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq)]
enum Block {
    P(usize),
    T(usize),
}

impl Block {
    fn node(self) -> usize {
        match self {
            Block::P(n) | Block::T(n) => n,
        }
    }
}

enum Target {
    /// `container` is the body or the table cell holding the paragraph.
    P { node: usize, container: usize },
    Tbl { node: usize },
    Cell { node: usize },
    Img { idx: usize },
}

/// Largest repeat count of a row or cell that is believed (bigger is clamped).
const MAX_REPEAT: usize = 1 << 24;
/// Most identical rows of one repeated run `see` prints one by one.
const MAX_SHOWN_ROWS: usize = 100;
/// Most cells of one printed row.
const MAX_SHOWN_CELLS: usize = 256;

/// A row element and the rows it stands for, numbered from 1.
struct RowRun {
    first: usize,
    n: usize,
    cells: Vec<CellRun>,
}

/// A cell element and the columns it stands for, numbered from 1.
struct CellRun {
    node: usize,
    first: usize,
    n: usize,
}

impl RowRun {
    fn last(&self) -> usize {
        self.first + self.n - 1
    }
}

struct Text<'a> {
    doc: Doc<'a>,
    ns: Ns,
    styles: Styles,
    body: usize,
    blocks: Vec<Block>,
    paras: Vec<usize>,
    tables: Vec<usize>,
    /// The rows of each table in `tables`, by element: a repeated row or cell is
    /// one run with a count, never expanded.
    grids: Vec<Vec<RowRun>>,
    /// `draw:frame` holding a `draw:image`, and the paragraph it sits in.
    images: Vec<(usize, usize)>,
    img_by_para: HashMap<usize, Vec<usize>>,
    /// Paragraph / table / cell node → the ref `see` prints.
    labels: HashMap<usize, String>,
}

impl<'a> Text<'a> {
    /// `full` loads styles and pictures; a light copy (to read an edited part
    /// back) needs only the structure and labels.
    fn new(src: &'a [u8], styles: Option<&[u8]>, full: bool) -> Result<Text<'a>> {
        let doc = Doc::parse(src)?;
        let ns = Ns::of(&doc);
        if !is(&doc, doc.root, &ns.office, "document-content") {
            bail!("content.xml is not an OpenDocument content part (<{}>)", doc.node(doc.root).name);
        }
        let body = child(&doc, doc.root, &ns.office, "body").context("document has no office:body")?;
        let text = child(&doc, body, &ns.office, "text").context("this file has no text body (office:text)")?;
        let styles = if full { Styles::load(&doc, &ns, styles)? } else { Styles::default() };
        let mut me = Text {
            doc,
            ns,
            styles,
            body: text,
            blocks: Vec::new(),
            paras: Vec::new(),
            tables: Vec::new(),
            grids: Vec::new(),
            images: Vec::new(),
            img_by_para: HashMap::new(),
            labels: HashMap::new(),
        };
        me.blocks = me.blocks_in(text);
        for b in &me.blocks {
            match *b {
                Block::P(p) => me.paras.push(p),
                Block::T(t) => me.tables.push(t),
            }
        }
        me.grids = me.tables.iter().map(|&t| me.runs(t)).collect();
        let mut images = Vec::new();
        if full {
            for &b in &me.blocks {
                me.collect_images(b, &mut images);
            }
        }
        let mut labels = HashMap::new();
        for (i, &p) in me.paras.iter().enumerate() {
            labels.insert(p, format!("p{}", i + 1));
        }
        for (ti, &t) in me.tables.iter().enumerate() {
            labels.entry(t).or_insert_with(|| format!("t{}", ti + 1));
            // A repeated row or cell is labelled by its first copy.
            for row in &me.grids[ti] {
                for cr in &row.cells {
                    let base = format!("t{}.r{}.c{}", ti + 1, row.first, cr.first);
                    let ps = me.cell_paras(cr.node);
                    for (pi, &p) in ps.iter().enumerate() {
                        // A one-paragraph cell is just the cell.
                        let l = if ps.len() == 1 { base.clone() } else { format!("{base}.p{}", pi + 1) };
                        labels.entry(p).or_insert(l);
                    }
                    labels.entry(cr.node).or_insert(base);
                }
            }
        }
        for (i, &(_, p)) in images.iter().enumerate() {
            me.img_by_para.entry(p).or_default().push(i);
        }
        me.images = images;
        me.labels = labels;
        Ok(me)
    }

    fn tattr(&self, id: usize, local: &str) -> Option<&str> {
        self.doc.node(id).attr_exact(&format!("{}{local}", self.ns.text))
    }

    fn para(&self, p: usize) -> Para {
        odf::para(&self.doc, &self.ns, p)
    }

    fn text_of(&self, p: usize) -> String {
        self.para(p).text()
    }

    fn is_para(&self, id: usize) -> bool {
        is(&self.doc, id, &self.ns.text, "p") || is(&self.doc, id, &self.ns.text, "h")
    }

    // ---------- structure ----------

    fn blocks_in(&self, id: usize) -> Vec<Block> {
        let mut out = Vec::new();
        self.walk_blocks(id, &mut out);
        out
    }

    fn walk_blocks(&self, id: usize, out: &mut Vec<Block>) {
        let (t, tb) = (&self.ns.text, &self.ns.table);
        for c in self.doc.children(id) {
            if self.is_para(c) {
                out.push(Block::P(c));
            } else if is(&self.doc, c, tb, "table") {
                out.push(Block::T(c));
            } else if is(&self.doc, c, t, "list") {
                for it in self.doc.children(c) {
                    if is(&self.doc, it, t, "list-item") || is(&self.doc, it, t, "list-header") {
                        self.walk_blocks(it, out);
                    }
                }
            } else if is(&self.doc, c, t, "numbered-paragraph") || is(&self.doc, c, t, "section") {
                self.walk_blocks(c, out);
            }
        }
    }

    fn repeat(&self, id: usize, local: &str) -> usize {
        self.doc
            .node(id)
            .attr_exact(&format!("{}{local}", self.ns.table))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, MAX_REPEAT)
    }

    /// True if `id` (a row or cell) stands for several rows or cells.
    fn repeated(&self, id: usize) -> bool {
        let rep = |n: usize, l: &str| {
            self.doc
                .node(n)
                .attr_exact(&format!("{}{l}", self.ns.table))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .is_some_and(|v| v > 1)
        };
        rep(id, "number-columns-repeated")
            || rep(id, "number-rows-repeated")
            || self.doc.node(id).parent.is_some_and(|p| rep(p, "number-rows-repeated"))
    }

    /// True if paragraph `p` sits in a cell that stands for several cells:
    /// editing it would edit every copy.
    fn para_repeated(&self, p: usize) -> bool {
        let mut cur = self.doc.node(p).parent;
        while let Some(n) = cur {
            if is(&self.doc, n, &self.ns.table, "table-cell") || self.is_covered(n) {
                return self.repeated(n);
            }
            cur = self.doc.node(n).parent;
        }
        false
    }

    /// The rows of a table as runs of elements, with their counts summed into
    /// row and column numbers. Nothing is expanded.
    fn runs(&self, tbl: usize) -> Vec<RowRun> {
        fn go(me: &Text, id: usize, next: &mut usize, out: &mut Vec<RowRun>) {
            let tb = &me.ns.table;
            for c in me.doc.children(id) {
                if is(&me.doc, c, tb, "table-row") {
                    let n = me.repeat(c, "number-rows-repeated");
                    let mut cells = Vec::new();
                    let mut col = 1usize;
                    for k in me.doc.children(c) {
                        if is(&me.doc, k, tb, "table-cell") || me.is_covered(k) {
                            let cn = me.repeat(k, "number-columns-repeated");
                            cells.push(CellRun { node: k, first: col, n: cn });
                            col += cn;
                        }
                    }
                    out.push(RowRun { first: *next, n, cells });
                    *next += n;
                } else if ["table-header-rows", "table-rows", "table-row-group"].iter().any(|l| is(&me.doc, c, tb, l)) {
                    go(me, c, next, out);
                }
            }
        }
        let mut out = Vec::new();
        go(self, tbl, &mut 1, &mut out);
        out
    }

    fn grid(&self, tbl: usize) -> &[RowRun] {
        self.tables.iter().position(|&t| t == tbl).map_or(&[], |i| &self.grids[i])
    }

    fn n_rows(&self, tbl: usize) -> usize {
        self.grid(tbl).last().map_or(0, RowRun::last)
    }

    fn n_cols(&self, tbl: usize) -> usize {
        self.grid(tbl).iter().map(|r| r.cells.last().map_or(0, |c| c.first + c.n - 1)).max().unwrap_or(0)
    }

    fn is_covered(&self, tc: usize) -> bool {
        is(&self.doc, tc, &self.ns.table, "covered-table-cell")
    }

    /// One row as `a|b|c`, clipping each cell to `width` characters and the
    /// row to [`MAX_SHOWN_CELLS`] cells.
    fn row_text(&self, row: &RowRun, width: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        'cells: for cr in &row.cells {
            let t = cell(&self.cell_text(cr.node), width);
            for _ in 0..cr.n {
                if parts.len() >= MAX_SHOWN_CELLS {
                    parts.push("…".into());
                    break 'cells;
                }
                parts.push(t.clone());
            }
        }
        parts.join("|")
    }

    fn cell_paras(&self, tc: usize) -> Vec<usize> {
        self.blocks_in(tc)
            .into_iter()
            .filter_map(|b| if let Block::P(p) = b { Some(p) } else { None })
            .collect()
    }

    /// Every top-level paragraph of every cell of `tbl`, each once.
    fn table_paras(&self, tbl: usize) -> Vec<usize> {
        let mut out = Vec::new();
        for row in self.grid(tbl) {
            for cr in &row.cells {
                out.extend(self.cell_paras(cr.node));
            }
        }
        out
    }

    fn collect_images(&self, b: Block, out: &mut Vec<(usize, usize)>) {
        match b {
            Block::P(p) => {
                let (t, o, d) = (&self.ns.text, &self.ns.office, &self.ns.draw);
                let mut stack = vec![p];
                while let Some(n) = stack.pop() {
                    // Notes and comments are not part of the page's pictures.
                    if is(&self.doc, n, t, "note") || is(&self.doc, n, o, "annotation") {
                        continue;
                    }
                    if is(&self.doc, n, d, "frame") && child(&self.doc, n, d, "image").is_some() {
                        out.push((n, p));
                    }
                    stack.extend(self.doc.node(n).children.iter().rev());
                }
            }
            Block::T(t) => {
                for p in self.table_paras(t) {
                    self.collect_images(Block::P(p), out);
                }
            }
        }
    }

    fn label_of(&self, node: usize) -> Option<&str> {
        self.labels.get(&node).map(String::as_str)
    }

    fn label(&self, target: &Target) -> String {
        match *target {
            Target::Img { idx } => format!("img{}", idx + 1),
            Target::P { node, .. } | Target::Tbl { node } | Target::Cell { node } => {
                self.label_of(node).unwrap_or("?").to_string()
            }
        }
    }

    /// The innermost paragraph whose bytes contain offset `at`.
    fn para_at(&self, at: usize) -> Option<usize> {
        let mut cur = Some(self.doc.nodes.partition_point(|n| n.start <= at).checked_sub(1)?);
        while let Some(n) = cur {
            if self.is_para(n) && at < self.doc.node(n).end {
                return Some(n);
            }
            cur = self.doc.node(n).parent;
        }
        None
    }

    /// The paragraph that starts at, or is the first one inside the element starting at, `at`.
    fn first_para_at(&self, at: usize) -> Option<usize> {
        let id = self.doc.node_at(at)?;
        if self.is_para(id) {
            return Some(id);
        }
        self.doc.descendants(id).into_iter().find(|&d| self.is_para(d))
    }

    fn in_list(&self, p: usize) -> bool {
        let t = &self.ns.text;
        let mut cur = self.doc.node(p).parent;
        while let Some(n) = cur {
            if is(&self.doc, n, t, "list-item") || is(&self.doc, n, t, "list-header") {
                return true;
            }
            cur = self.doc.node(n).parent;
        }
        false
    }

    fn style(&self, p: usize) -> Option<String> {
        if is(&self.doc, p, &self.ns.text, "h") {
            let lvl = self.tattr(p, "outline-level").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(1);
            return Some(format!("h{lvl}"));
        }
        let name = self.tattr(p, "style-name");
        let shown = name.map(|nm| match self.styles.named("paragraph", nm) {
            Some(d) => d.display.clone().unwrap_or_else(|| odf::decode_name(&d.name)),
            None => odf::decode_name(nm),
        });
        let label = shown.and_then(|s| abbrev(&s));
        let in_list = self.in_list(p);
        match label {
            Some(l) if !(in_list && l.starts_with("list")) => Some(l),
            _ if in_list => Some("li".into()),
            _ => None,
        }
    }

    fn cell_text(&self, tc: usize) -> String {
        let parts: Vec<String> = self.cell_paras(tc).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ")
    }

    /// Flags for a run owned by `owner` (a span or link inside the paragraph).
    fn run_flags(&self, owner: usize, p: usize) -> String {
        let mut flags: Vec<String> = Vec::new();
        let mut cur = Some(owner);
        while let Some(n) = cur.filter(|&n| n != p) {
            if is(&self.doc, n, &self.ns.text, "a") {
                flags.push("link".into());
            }
            if let Some(name) = self.tattr(n, "style-name") {
                self.style_flags(name, &mut flags);
            }
            cur = self.doc.node(n).parent;
        }
        let mut seen = HashSet::new();
        flags.retain(|f| seen.insert(f.clone()));
        flags.join(",")
    }

    fn style_flags(&self, name: &str, flags: &mut Vec<String>) {
        let chain = self.styles.chain("text", name);
        let get = |k: &str| chain.iter().find_map(|d| d.text.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str()));
        let off = |v: &str| matches!(v, "none" | "normal" | "false");
        if let Some(def) = chain.iter().find(|d| !d.auto) {
            let shown = def.display.clone().unwrap_or_else(|| odf::decode_name(&def.name));
            // The character style every run has by default says nothing.
            if !matches!(shown.to_ascii_lowercase().replace(' ', "").as_str(), "defaultparagraphfont" | "defaultcharacterstyle") {
                flags.push(format!("style:{shown}"));
            }
        }
        if get("font-weight").is_some_and(|v| v == "bold" || v.parse::<u32>().is_ok_and(|n| n >= 600)) {
            flags.push("b".into());
        }
        if get("font-style").is_some_and(|v| !off(v)) {
            flags.push("i".into());
        }
        if get("text-underline-style").is_some_and(|v| !off(v)) {
            flags.push("u".into());
        }
        if get("text-line-through-style").is_some_and(|v| !off(v)) {
            flags.push("strike".into());
        }
        if get("text-transform").is_some_and(|v| v == "uppercase") {
            flags.push("caps".into());
        }
        if get("font-variant").is_some_and(|v| v == "small-caps") {
            flags.push("smallCaps".into());
        }
        if let Some(c) = get("color") {
            flags.push(c.to_string());
        }
        if let Some(s) = get("font-size") {
            flags.push(s.to_string());
        }
        if let Some(pos) = get("text-position") {
            if pos.starts_with("super") {
                flags.push("super".into());
            } else if pos.starts_with("sub") {
                flags.push("sub".into());
            }
        }
        if let Some(bg) = get("background-color").filter(|v| *v != "transparent") {
            flags.push(format!("hl:{bg}"));
        }
    }

    fn resolve(&self, r: &str) -> Result<Target> {
        let r = r.trim().to_ascii_lowercase();
        let mut parts = r.split('.');
        let head = parts.next().unwrap_or("");
        if let Some(n) = num(head, "img") {
            if n == 0 || n > self.images.len() {
                bail!("no {head} ({})", plural(self.images.len(), "image"));
            }
            return Ok(Target::Img { idx: n - 1 });
        }
        if let Some(n) = num(head, "p") {
            if n == 0 || n > self.paras.len() {
                bail!("no {head} ({})", plural(self.paras.len(), "paragraph"));
            }
            if parts.next().is_some() {
                bail!("bad ref {r}");
            }
            return Ok(Target::P { node: self.paras[n - 1], container: self.body });
        }
        let Some(n) = num(head, "t") else {
            bail!("bad ref '{r}': use p3, t1, t1.r2.c3, t1.r2.c3.p1 or img1");
        };
        if n == 0 || n > self.tables.len() {
            bail!("no {head} ({})", plural(self.tables.len(), "table"));
        }
        let tbl = self.tables[n - 1];
        let Some(rp) = parts.next() else { return Ok(Target::Tbl { node: tbl }) };
        let ri = num(rp, "r").with_context(|| format!("bad ref '{r}': expected r<N> after {head}"))?;
        let Some(row) = self.grid(tbl).iter().find(|x| ri >= x.first && ri <= x.last()) else {
            bail!("no {head}.{rp} ({head} has {})", plural(self.n_rows(tbl), "row"));
        };
        let cp = parts.next().with_context(|| format!("ref '{r}' needs a cell: {head}.{rp}.c1"))?;
        let ci = num(cp, "c").with_context(|| format!("bad ref '{r}': expected c<N>"))?;
        let cols = row.cells.last().map_or(0, |c| c.first + c.n - 1);
        let Some(cr) = row.cells.iter().find(|x| ci >= x.first && ci < x.first + x.n) else {
            bail!("no {head}.{rp}.{cp} (row has {})", plural(cols, "cell"));
        };
        let tc = cr.node;
        let Some(pp) = parts.next() else { return Ok(Target::Cell { node: tc }) };
        let paras = self.cell_paras(tc);
        let pi = num(pp, "p").with_context(|| format!("bad ref '{r}'"))?;
        if pi == 0 || pi > paras.len() {
            bail!("no {r} (cell has {})", plural(paras.len(), "paragraph"));
        }
        Ok(Target::P { node: paras[pi - 1], container: tc })
    }

    // ---------- see ----------

    fn see(&self, name: &str, opts: &SeeOpts) -> Result<String> {
        let limit = if opts.full { usize::MAX } else { opts.budget };
        let mut out = Lines::new(limit);
        let mut blocks = &self.blocks[..];
        let ranged = match &opts.focus {
            Some(f) => match self.para_range(f)? {
                Some(rg) => {
                    blocks = &self.blocks[rg];
                    true
                }
                None => {
                    self.see_focus(f, &mut out)?;
                    return Ok(out.finish(name));
                }
            },
            None => false,
        };
        let texts: HashMap<usize, String> = blocks
            .iter()
            .filter_map(|b| if let Block::P(p) = *b { Some((p, self.text_of(p))) } else { None })
            .collect();
        let is_empty = |p: &usize| texts[p].trim().is_empty() && !self.img_by_para.contains_key(p);
        if !ranged {
            let empty = self.paras.iter().filter(|p| texts[*p].trim().is_empty() && !self.img_by_para.contains_key(*p)).count();
            let mut head = format!(
                "{name} odt {}, {}, {}",
                plural(self.paras.len(), "paragraph"),
                plural(self.tables.len(), "table"),
                plural(self.images.len(), "image")
            );
            if empty > 0 {
                head.push_str(&format!(", {empty} empty hidden"));
            }
            out.force(&head);
        }
        let last = format!("p{}", self.paras.len());
        for &b in blocks {
            match b {
                Block::P(p) => {
                    if is_empty(&p) {
                        continue;
                    }
                    let l = self.label_of(p).unwrap_or("?");
                    // The "more" hint reads on from here to the end.
                    let rest = format!("{l}:{last}");
                    let mut line = l.to_string();
                    if let Some(s) = self.style(p) {
                        line.push(' ');
                        line.push_str(&s);
                    }
                    let text = &texts[&p];
                    if !text.trim().is_empty() {
                        line.push(' ');
                        line.push_str(&q(text, 80));
                    }
                    out.push(&line, Some(&rest));
                    for &i in self.img_by_para.get(&p).into_iter().flatten() {
                        out.push(&format!("  {}", self.image_line(i, false)), Some(&rest));
                    }
                }
                Block::T(t) => {
                    let r = self.label_of(t).unwrap_or("?").to_string();
                    if out.full() {
                        // Counted, not built: a table can stand for millions of rows.
                        let lines: usize = self.grid(t).iter().map(|x| x.n.min(MAX_SHOWN_ROWS) + 1).sum();
                        for _ in 0..=lines.min(10_000) {
                            out.push("", None);
                        }
                        continue;
                    }
                    out.push(&format!("{r} table {}x{}", self.n_rows(t), self.n_cols(t)), Some(&r));
                    self.table_rows(t, 24, |line| {
                        out.push(line, Some(&r));
                    });
                    for p in self.table_paras(t) {
                        for &i in self.img_by_para.get(&p).into_iter().flatten() {
                            out.push(&format!("  {}", self.image_line(i, true)), Some(&r));
                        }
                    }
                }
            }
        }
        Ok(out.finish(name))
    }

    /// The lines of a table's rows: `  r2 a|b|c`. A run of identical rows is
    /// printed [`MAX_SHOWN_ROWS`] times and then summarised.
    fn table_rows(&self, tbl: usize, width: usize, mut push: impl FnMut(&str)) {
        for row in self.grid(tbl) {
            let text = self.row_text(row, width);
            for i in 0..row.n.min(MAX_SHOWN_ROWS) {
                push(&format!("  r{} {text}", row.first + i));
            }
            if row.n > MAX_SHOWN_ROWS {
                push(&format!("  … r{}-r{} repeat the row above", row.first + MAX_SHOWN_ROWS, row.last()));
            }
        }
    }

    /// `p8:p40` → the block positions from p8 through p40.
    fn para_range(&self, f: &str) -> Result<Option<std::ops::Range<usize>>> {
        let l = f.trim().to_ascii_lowercase();
        let Some((a, b)) = l.split_once(':') else { return Ok(None) };
        let (Some(a), Some(b)) = (num(a, "p"), num(b, "p")) else {
            bail!("bad range '{f}': use p8:p40");
        };
        let n = self.paras.len();
        if a == 0 || b < a || b > n {
            bail!("bad range '{f}' ({})", plural(n, "paragraph"));
        }
        let pos = |i: usize| self.blocks.iter().position(|blk| *blk == Block::P(self.paras[i - 1])).unwrap_or(0);
        Ok(Some(pos(a)..pos(b) + 1))
    }

    fn image_line(&self, i: usize, with_place: bool) -> String {
        let (frame, para) = self.images[i];
        let n = self.doc.node(frame);
        let mut s = format!("img{} image", i + 1);
        if let Some(name) = n.attr_exact(&format!("{}name", self.ns.draw)).filter(|s| !s.is_empty()) {
            s.push(' ');
            s.push_str(&q(name, 40));
        }
        let svg = |l: &str| {
            child(&self.doc, frame, &self.ns.svg, l)
                .map(|c| self.doc.text(c))
                .filter(|s| !s.trim().is_empty())
        };
        if let Some(alt) = svg("title").or_else(|| svg("desc")) {
            s.push_str(" alt=");
            s.push_str(&q(&alt, 60));
        }
        if with_place {
            if let Some(l) = self.label_of(para) {
                s.push_str(" in ");
                s.push_str(l);
            }
        }
        s
    }

    fn see_focus(&self, f: &str, out: &mut Lines) -> Result<()> {
        let t = self.resolve(f)?;
        let label = self.label(&t);
        match t {
            Target::P { node, .. } => self.focus_para(node, &label, out),
            Target::Tbl { node } => {
                out.force(&format!("{label} table {}", plural(self.n_rows(node), "row")));
                self.table_rows(node, 200, |line| {
                    out.push(line, None);
                });
            }
            Target::Cell { node } => {
                for p in self.cell_paras(node) {
                    let l = self.label_of(p).unwrap_or("?").to_string();
                    self.focus_para(p, &l, out);
                }
            }
            Target::Img { idx } => {
                let mut s = self.image_line(idx, true);
                let n = self.doc.node(self.images[idx].0);
                let dim = |k: &str| n.attr_exact(&format!("{}{k}", self.ns.svg)).and_then(odf::inches);
                if let (Some(w), Some(h)) = (dim("width"), dim("height")) {
                    s.push_str(&format!(" {w:.2}x{h:.2}in"));
                }
                out.force(&s);
            }
        }
        Ok(())
    }

    fn focus_para(&self, p: usize, label: &str, out: &mut Lines) {
        let m = self.para(p);
        let mut line = label.to_string();
        if let Some(s) = self.style(p) {
            line.push(' ');
            line.push_str(&s);
        }
        line.push(' ');
        line.push_str(&q(&m.text(), 2000));
        out.force(&line);
        // Runs: consecutive pieces of text under the same span or link.
        let mut runs: Vec<(usize, String)> = Vec::new();
        for l in m.leaves.iter().filter(|l| !l.text.is_empty()) {
            match runs.last_mut() {
                Some((owner, t)) if *owner == l.owner => t.push_str(&l.text),
                _ => runs.push((l.owner, l.text.clone())),
            }
        }
        if runs.len() > 1 || runs.first().is_some_and(|(o, _)| !self.run_flags(*o, p).is_empty()) {
            let parts: Vec<String> = runs
                .iter()
                .map(|(o, t)| {
                    let fl = self.run_flags(*o, p);
                    if fl.is_empty() { q(t, 60) } else { format!("{}[{fl}]", q(t, 60)) }
                })
                .collect();
            out.push(&format!("  runs {}", parts.join(" ")), None);
        }
    }

    // ---------- edits ----------

    /// The paragraph must be free of tracked-change marks to be edited.
    fn check_editable(&self, m: &Para, label: &str) -> Result<()> {
        if m.changes {
            bail!("{label} has tracked changes; accept or reject them in the editor first");
        }
        Ok(())
    }

    fn replace_para(&self, p: usize, text: &str, label: &str, op: usize) -> Result<Vec<Patch>> {
        check_text(text)?;
        let m = self.para(p);
        self.check_editable(&m, label)?;
        if m.leaves.iter().any(|l| l.kind == LeafKind::Opaque) {
            bail!("{label} holds a field or other special text; edit around it with sub");
        }
        let new = text_xml(&self.ns.text, text);
        let Some(first) = m.leaves.first() else {
            if new.is_empty() {
                return Ok(Vec::new());
            }
            return Ok(vec![self.doc.insert_into(p, None, new, op)]);
        };
        // Containers whose text all goes: those not holding the first leaf and
        // holding nothing but text.
        let mut keep: HashSet<usize> = HashSet::new();
        let mut cur = Some(first.owner);
        while let Some(n) = cur.filter(|&n| n != p) {
            keep.insert(n);
            cur = self.doc.node(n).parent;
        }
        let t = &self.ns.text;
        let plain = |c: usize| {
            self.doc.descendants(c).into_iter().all(|d| {
                ["span", "a", "s", "tab", "line-break"].iter().any(|l| is(&self.doc, d, t, l))
            })
        };
        let mut gone: HashSet<usize> = HashSet::new();
        let mut patches = Vec::new();
        for &c in &m.containers {
            let under_gone = {
                let mut up = self.doc.node(c).parent;
                let mut hit = false;
                while let Some(n) = up.filter(|&n| n != p) {
                    hit |= gone.contains(&n);
                    up = self.doc.node(n).parent;
                }
                hit
            };
            if under_gone {
                continue;
            }
            if !keep.contains(&c) && plain(c) {
                gone.insert(c);
                patches.push(Patch::remove(self.doc.node(c), op));
            }
        }
        let inside_gone = |leaf: &Leaf| {
            let mut up = Some(leaf.owner);
            while let Some(n) = up.filter(|&n| n != p) {
                if gone.contains(&n) {
                    return true;
                }
                up = self.doc.node(n).parent;
            }
            false
        };
        for (i, leaf) in m.leaves.iter().enumerate() {
            if inside_gone(leaf) {
                continue;
            }
            let text = if i == 0 { new.clone() } else { String::new() };
            patches.push(match leaf.kind {
                LeafKind::Raw { start, end, .. } => Patch { start, end, text, op },
                LeafKind::Space { node, .. } | LeafKind::Fixed { node } => {
                    Patch::replace(self.doc.node(node), text, op)
                }
                LeafKind::Opaque => continue,
            });
        }
        Ok(patches)
    }

    /// Replace `old` with `new` inside the paragraph's text, leaf by leaf, so
    /// each surviving character keeps its span's formatting.
    fn sub_para(&self, p: usize, old: &str, new: &str, op: usize) -> (usize, Vec<Patch>, String) {
        let m = self.para(p);
        let mut count = 0;
        let mut patches = Vec::new();
        let mut new_text = String::new();
        // Only the differing middle is rewritten, so "grew 12%" → "grew 14%"
        // touches just the "2" and a bold "12%" stays bold.
        let (cp, cs) = odf::affixes(old, new);
        let ins = &new[cp..new.len() - cs];
        let leaves = &m.leaves;
        let mut i = 0;
        while i < leaves.len() {
            if !leaves[i].editable() {
                new_text.push_str(&leaves[i].text);
                i += 1;
                continue;
            }
            // A maximal stretch of editable leaves; tabs, breaks and fields end it.
            let mut idx = Vec::new();
            while i < leaves.len() && leaves[i].editable() {
                idx.push(i);
                i += 1;
            }
            let texts: Vec<&str> = idx.iter().map(|&k| leaves[k].text.as_str()).collect();
            let joined = texts.concat();
            let mut bounds = vec![0usize];
            for t in &texts {
                bounds.push(bounds.last().unwrap() + t.len());
            }
            let seg_at = |pos: usize| (0..texts.len()).find(|&k| pos < bounds[k + 1]).unwrap_or(texts.len() - 1);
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
            let mut cur = 0;
            for (ms, _) in joined.match_indices(old) {
                let (es, ee) = (ms + cp, ms + old.len() - cs);
                push_range(&mut news, cur, es);
                // A pure insertion takes the formatting of the character before it.
                let k = if ee > es || es == 0 { seg_at(es) } else { seg_at(es - 1) };
                news[k].push_str(ins);
                cur = ee;
                count += 1;
            }
            push_range(&mut news, cur, joined.len());
            for (k, &li) in idx.iter().enumerate() {
                if news[k] == texts[k] {
                    continue;
                }
                let xml = text_xml(&self.ns.text, &news[k]);
                patches.push(match leaves[li].kind {
                    LeafKind::Raw { start, end, .. } => Patch { start, end, text: xml, op },
                    LeafKind::Space { node, .. } => Patch::replace(self.doc.node(node), xml, op),
                    _ => continue,
                });
            }
            new_text.push_str(&news.concat());
        }
        (count, patches, new_text)
    }

    /// A new empty-styled paragraph like `like` (same element, style and, for
    /// headings, level), holding `text`.
    fn new_para_xml(&self, like: Option<usize>, text: &str) -> String {
        let t = &self.ns.text;
        let body = text_xml(t, text);
        match like {
            Some(p) => {
                let name = &self.doc.node(p).name;
                let mut attrs = String::new();
                if let Some(style) = self.style_for_copy(p) {
                    attrs.push_str(&format!(" {t}style-name=\"{}\"", crate::xml::esc_attr(&style)));
                }
                if let Some(v) = self.tattr(p, "outline-level") {
                    attrs.push_str(&format!(" {t}outline-level=\"{}\"", crate::xml::esc_attr(v)));
                }
                format!("<{name}{attrs}>{body}</{name}>")
            }
            None => format!("<{t}p>{body}</{t}p>"),
        }
    }

    /// The style a new paragraph like `p` gets: `p`'s own, unless that is an
    /// automatic style that starts a page style or breaks the page (a copy
    /// would add a page break nobody asked for); then its named parent, or
    /// none.
    fn style_for_copy(&self, p: usize) -> Option<String> {
        let name = self.tattr(p, "style-name")?;
        let chain = self.styles.chain("paragraph", name);
        let breaks = chain.iter().any(|d| d.auto && (d.master_page || d.page_break));
        if !breaks {
            return Some(name.to_string());
        }
        chain.iter().find(|d| !d.auto).map(|d| d.name.clone())
    }

    /// The `text:list-item` to repeat when inserting next to `p`, if `p` is the
    /// first paragraph of a list item.
    fn list_item_of(&self, p: usize) -> Result<Option<usize>> {
        let Some(par) = self.doc.node(p).parent else { return Ok(None) };
        let t = &self.ns.text;
        if is(&self.doc, par, t, "numbered-paragraph") {
            bail!("inserting next to a numbered paragraph isn't supported yet");
        }
        if !is(&self.doc, par, t, "list-item") {
            return Ok(None);
        }
        let first = self.doc.children(par).find(|&c| self.is_para(c));
        Ok((first == Some(p)).then_some(par))
    }

    fn check_not_repeated(&self, p: usize, label: &str) -> Result<()> {
        if self.para_repeated(p) {
            bail!("{label} is in a repeated run of table cells; editing it would change every copy, so it isn't supported");
        }
        Ok(())
    }

    fn check_delete_para(&self, p: usize, container: usize, label: &str) -> Result<()> {
        let m = self.para(p);
        self.check_editable(&m, label)?;
        self.check_anchors(&m, label)?;
        if let Some(name) = self.tattr(p, "style-name") {
            if self.styles.chain("paragraph", name).iter().any(|d| d.master_page) {
                bail!("{label} starts a new page style (it holds a page break or page layout), so it can't be deleted");
            }
        }
        let blocks = if container == self.body { self.blocks.clone() } else { self.blocks_in(container) };
        if blocks.iter().filter(|b| matches!(b, Block::P(_))).count() <= 1 {
            bail!("{label} is the only paragraph here; use replace {label} '' to empty it");
        }
        Ok(())
    }

    fn check_anchors(&self, m: &Para, label: &str) -> Result<()> {
        for &a in &m.anchors {
            if is(&self.doc, a, &self.ns.office, "annotation") || is(&self.doc, a, &self.ns.office, "annotation-end") {
                bail!("{label} holds a comment anchor; deleting it would orphan the comment");
            }
            if is(&self.doc, a, &self.ns.text, "note") {
                bail!("{label} holds a footnote or endnote; deleting it would lose the note");
            }
        }
        Ok(())
    }

    /// What to cut out to delete paragraph `p`: the paragraph, or the list
    /// item (and list) that would be left empty once `gone` (units already
    /// being removed) are out.
    fn removal_unit(&self, p: usize, gone: &HashSet<usize>) -> usize {
        let t = &self.ns.text;
        let mut n = p;
        loop {
            let Some(par) = self.doc.node(n).parent else { return n };
            let left = self.doc.children(par).filter(|&c| c != n && !gone.contains(&c)).count();
            if left == 0 && (is(&self.doc, par, t, "list-item") || is(&self.doc, par, t, "list")) {
                n = par;
            } else {
                return n;
            }
        }
    }

    /// True if `n` is `ancestor` or inside it.
    fn within(&self, n: usize, ancestor: usize) -> bool {
        let mut cur = Some(n);
        while let Some(c) = cur {
            if c == ancestor {
                return true;
            }
            cur = self.doc.node(c).parent;
        }
        false
    }

    /// Where `<style:style>` elements for content.xml go: just before the
    /// end of `office:automatic-styles`.
    fn auto_styles(&self) -> Option<usize> {
        child(&self.doc, self.doc.root, &self.ns.office, "automatic-styles")
    }

    /// Patches that give paragraph `p` the named paragraph style `target`
    /// (a style name as written in the file). An automatic style the
    /// paragraph carries (direct formatting) is copied onto the new parent.
    fn set_style(&self, p: usize, target: &str, clones: &mut HashMap<String, String>, op: usize) -> Result<Vec<Patch>> {
        let t = &self.ns.text;
        let mut patches = Vec::new();
        let heading = self.styles.chain("paragraph", target).iter().find_map(|d| d.outline.clone());
        let is_h = is(&self.doc, p, t, "h");
        if heading.is_some() != is_h {
            let label = self.label_of(p).unwrap_or("?");
            bail!(
                "{label} is a {}; turning it into a {} isn't supported (it changes the paragraph's element)",
                if is_h { "heading" } else { "plain paragraph" },
                if is_h { "plain paragraph" } else { "heading" }
            );
        }
        let cur = self.tattr(p, "style-name").map(str::to_string);
        let mut name = target.to_string();
        if let Some(cur) = cur.as_deref() {
            if self.styles.get("paragraph", cur).is_some_and(|d| d.auto) {
                let auto_el = self.auto_styles().and_then(|a| {
                    self.doc.children(a).find(|&s| {
                        is(&self.doc, s, &self.ns.style, "style")
                            && self.doc.node(s).attr_exact(&format!("{}name", self.ns.style)) == Some(cur)
                    })
                });
                if let Some(el) = auto_el {
                    let key = format!("{cur}>{target}");
                    name = match clones.get(&key) {
                        Some(n) => n.clone(),
                        None => {
                            let n = self.fresh_style_name(clones);
                            let sn = format!("{}name", self.ns.style);
                            let sp = format!("{}parent-style-name", self.ns.style);
                            let xml = odf::copy_retagged(&self.doc, el, &[], &[(&sn, &n), (&sp, target)]);
                            let at = self.doc.node(self.auto_styles().unwrap_or(el)).close_start;
                            patches.push(Patch::insert(at, xml, op));
                            clones.insert(key, n.clone());
                            n
                        }
                    };
                }
            }
        }
        let mut set: Vec<(String, String)> = vec![(format!("{t}style-name"), name)];
        if let Some(level) = heading.filter(|l| Some(l.as_str()) != self.tattr(p, "outline-level")) {
            set.push((format!("{t}outline-level"), level));
        }
        let set_ref: Vec<(&str, &str)> = set.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let n = self.doc.node(p);
        let tag = odf::retag(odf::open_tag(&self.doc, p), &[], &set_ref);
        patches.push(Patch { start: n.start, end: n.open_end, text: tag, op });
        Ok(patches)
    }

    fn fresh_style_name(&self, clones: &HashMap<String, String>) -> String {
        let mut i = 1;
        loop {
            let n = format!("FC{i}");
            let used = self.styles.list.iter().any(|d| d.name == n) || clones.values().any(|v| *v == n);
            if !used {
                return n;
            }
            i += 1;
        }
    }
}

/// Paragraphs (and the list items they leave empty) cut out so far. Cutting
/// the last item out of a list cuts the list, and the patches for the items
/// inside it are then no-ops.
#[derive(Default)]
struct Removals {
    gone: HashSet<usize>,
    done: Vec<(usize, usize)>,
}

impl Removals {
    fn push(&mut self, text: &Text, p: usize, patches: &mut Vec<Patch>, op: usize) {
        let unit = text.removal_unit(p, &self.gone);
        for &(n, pi) in &self.done {
            if n != unit && text.within(n, unit) {
                patches[pi] = Patch::insert(0, String::new(), op);
            }
        }
        self.gone.insert(unit);
        self.done.push((unit, patches.len()));
        patches.push(Patch::remove(text.doc.node(unit), op));
    }
}

/// Match `Heading 2`, `Heading_20_2`, `heading2` or `h2` to a paragraph
/// style's name in the file.
fn find_style(styles: &Styles, want: &str) -> Result<String> {
    let want_l = want.to_ascii_lowercase();
    let alias = match want_l.strip_prefix('h') {
        Some(n) if n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()) => format!("heading{n}"),
        _ => want_l.clone(),
    };
    let named: Vec<_> = styles.list.iter().filter(|d| d.family == "paragraph" && !d.auto).collect();
    for def in &named {
        let readable = def.display.clone().unwrap_or_else(|| odf::decode_name(&def.name)).to_ascii_lowercase();
        let keys = [def.name.to_ascii_lowercase(), readable.replace(' ', ""), readable];
        if keys.iter().any(|k| *k == want_l || *k == alias) {
            return Ok(def.name.clone());
        }
    }
    let names: Vec<String> = named
        .iter()
        .take(12)
        .map(|d| d.display.clone().unwrap_or_else(|| odf::decode_name(&d.name)))
        .collect();
    bail!("no paragraph style '{want}' in this document; it has: {}", names.join(", "))
}

/// `Heading 2` → `h2`; `Standard` → none.
fn abbrev(style: &str) -> Option<String> {
    let l = style.to_ascii_lowercase().replace(' ', "");
    if let Some(n) = l.strip_prefix("heading") {
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return Some(format!("h{n}"));
        }
    }
    match l.as_str() {
        "" | "standard" | "normal" | "defaultparagraphstyle" | "tablecontents" => None,
        "listparagraph" => Some("li".into()),
        _ => Some(l),
    }
}

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let bytes = odf::open(pkg, odf::MIME_TEXT, "odt")?;
    let styles = pkg.read_opt(odf::STYLES)?;
    Text::new(&bytes, styles.as_deref(), true)?.see(name, opts)
}

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let bytes = odf::open(pkg, odf::MIME_TEXT, "odt")?;
    let styles_bytes = pkg.read_opt(odf::STYLES)?;
    let text = Text::new(&bytes, styles_bytes.as_deref(), true)?;
    let mut patches: Vec<Patch> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    // (line index, patch index, quoted text) for inserts, whose ref is known only after applying.
    let mut inserted: Vec<(usize, usize, String)> = Vec::new();
    // (line index, first patch index, ref) for replace/set/sub lines. Ops can
    // stack on one paragraph, so these lines are rewritten after applying to
    // show the paragraph's final text, once per paragraph.
    let mut texted: Vec<(usize, usize, String)> = Vec::new();
    // Earliest body block an insert/delete touched: (block index, its ref).
    let mut shifted: Option<(usize, String)> = None;
    let mut clones: HashMap<String, String> = HashMap::new();
    let mut removals = Removals::default();

    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        let mut note_shift = |node: usize, label: &str| {
            if let Some(pos) = text.blocks.iter().position(|b| b.node() == node) {
                if shifted.as_ref().is_none_or(|(p, _)| pos < *p) {
                    shifted = Some((pos, label.to_string()));
                }
            }
        };
        match op.verb.as_str() {
            "replace" | "set" => {
                op.expect_args(2, "replace <ref> 'text'").with_context(ctx)?;
                let t = text.resolve(&op.args[0].text).with_context(ctx)?;
                let label = text.label(&t);
                let new = &op.args[1].text;
                // Index of the first patch that edits the paragraph itself.
                let first_patch = match t {
                    Target::P { node, .. } => {
                        text.check_not_repeated(node, &label).with_context(ctx)?;
                        let ps = text.replace_para(node, new, &label, i).with_context(ctx)?;
                        let first_patch = (!ps.is_empty()).then_some(patches.len());
                        patches.extend(ps);
                        first_patch
                    }
                    Target::Cell { node } => {
                        if text.is_covered(node) {
                            bail!("{}: {label} is covered by a merged cell; set the cell that spans it", ctx());
                        }
                        if text.repeated(node) {
                            bail!("{}: {label} is part of a repeated run of cells; editing it isn't supported", ctx());
                        }
                        let blocks = text.blocks_in(node);
                        let first = blocks
                            .iter()
                            .find_map(|b| if let Block::P(p) = b { Some(*p) } else { None })
                            .with_context(|| format!("{label} has no paragraph"))
                            .with_context(ctx)?;
                        let ps = text.replace_para(first, new, &label, i).with_context(ctx)?;
                        let first_patch = (!ps.is_empty()).then_some(patches.len());
                        patches.extend(ps);
                        for b in blocks.iter().filter(|b| b.node() != first) {
                            match *b {
                                Block::T(_) => bail!("{}: {label} holds a nested table; edit a paragraph instead", ctx()),
                                Block::P(p) => {
                                    let m = text.para(p);
                                    text.check_editable(&m, &label).with_context(ctx)?;
                                    text.check_anchors(&m, &label).with_context(ctx)?;
                                    removals.push(&text, p, &mut patches, i);
                                }
                            }
                        }
                        first_patch
                    }
                    Target::Tbl { .. } => bail!("{}: set a cell instead, e.g. {label}.r1.c1", ctx()),
                    Target::Img { .. } => bail!("{}: images are read-only for now", ctx()),
                };
                if let Some(pi) = first_patch {
                    texted.push((lines.len(), pi, label.clone()));
                }
                lines.push(format!("~ {label} {}", q(new, 60)));
            }
            "sub" => {
                op.expect_args(3, "sub <ref|*> 'old' 'new'").with_context(ctx)?;
                let old = &op.args[1].text;
                let new = &op.args[2].text;
                if old.is_empty() {
                    bail!("{}: 'old' text is empty", ctx());
                }
                check_text(new).with_context(ctx)?;
                if new.contains(['\n', '\t']) {
                    bail!("{}: sub can't insert line breaks or tabs; use replace", ctx());
                }
                // Paragraphs in a repeated cell are skipped by `*` and by a whole
                // table, and refused when named: one edit would change every copy.
                let targets: Vec<usize> = if op.args[0].text == "*" {
                    let mut all = text.paras.clone();
                    all.extend(text.tables.iter().flat_map(|&t| text.table_paras(t)));
                    all.retain(|&p| !text.para_repeated(p));
                    all
                } else {
                    match text.resolve(&op.args[0].text).with_context(ctx)? {
                        Target::P { node, .. } => {
                            text.check_not_repeated(node, text.label_of(node).unwrap_or("?")).with_context(ctx)?;
                            vec![node]
                        }
                        Target::Cell { node } => {
                            if text.repeated(node) {
                                bail!(
                                    "{}: {} is part of a repeated run of cells; editing it isn't supported",
                                    ctx(),
                                    text.label_of(node).unwrap_or("?")
                                );
                            }
                            text.cell_paras(node)
                        }
                        Target::Tbl { node } => {
                            let mut ps = text.table_paras(node);
                            ps.retain(|&p| !text.para_repeated(p));
                            ps
                        }
                        Target::Img { .. } => bail!("{}: images have no text", ctx()),
                    }
                };
                let mut total = 0;
                for p in targets {
                    let (n, ps, new_text) = text.sub_para(p, old, new, i);
                    if n > 0 {
                        let label = text.label_of(p).unwrap_or("?");
                        text.check_editable(&text.para(p), label).with_context(ctx)?;
                        total += n;
                        if !ps.is_empty() {
                            texted.push((lines.len(), patches.len(), label.to_string()));
                        }
                        patches.extend(ps);
                        lines.push(format!("~ {label} {}", q(&new_text, 60)));
                    }
                }
                if total == 0 {
                    bail!(
                        "{}: no match for {} (matches can't span a tab, line break, field or unusual spacing; paragraphs in repeated table cells are skipped)",
                        ctx(),
                        q(old, 40)
                    );
                }
            }
            "insert" => {
                let mut args = op.args.as_slice();
                let mut before = false;
                if let Some(a) = args.first().filter(|a| !a.quoted) {
                    match a.text.as_str() {
                        "before" => (before, args) = (true, &args[1..]),
                        "after" => args = &args[1..],
                        _ => {}
                    }
                }
                if args.len() != 2 {
                    bail!("{}: usage: insert [before|after] <ref> 'text'", ctx());
                }
                let t = text.resolve(&args[0].text).with_context(ctx)?;
                let label = text.label(&t);
                check_text(&args[1].text).with_context(ctx)?;
                let (node, like) = match t {
                    Target::P { node, .. } => {
                        text.check_not_repeated(node, &label).with_context(ctx)?;
                        // A paragraph that starts a page style must stay first on its page.
                        let starts_page = text
                            .tattr(node, "style-name")
                            .is_some_and(|n| text.styles.chain("paragraph", n).iter().any(|d| d.master_page));
                        if before && starts_page {
                            bail!("{}: {label} starts a page style (it holds a page break or page layout); insert after it", ctx());
                        }
                        (node, Some(node))
                    }
                    Target::Tbl { node } => (node, None),
                    _ => bail!("{}: insert goes before or after a paragraph or table", ctx()),
                };
                let mut xml = text.new_para_xml(like, &args[1].text);
                // Next to the first paragraph of a list item, the new one is
                // a list item of its own.
                let mut anchor = node;
                if let Some(item) = like.map(|p| text.list_item_of(p)).transpose().with_context(ctx)?.flatten() {
                    let it = &text.ns.text;
                    xml = format!("<{it}list-item>{xml}</{it}list-item>");
                    anchor = item;
                }
                let n = text.doc.node(anchor);
                let at = if before { n.start } else { n.end };
                patches.push(Patch::insert(at, xml, i));
                inserted.push((lines.len(), patches.len() - 1, q(&args[1].text, 60)));
                lines.push(String::new());
                note_shift(node, &label);
            }
            "delete" => {
                op.expect_args(1, "delete <ref>").with_context(ctx)?;
                let t = text.resolve(&op.args[0].text).with_context(ctx)?;
                let label = text.label(&t);
                let node = match t {
                    Target::P { node, container } => {
                        text.check_not_repeated(node, &label).with_context(ctx)?;
                        text.check_delete_para(node, container, &label).with_context(ctx)?;
                        removals.push(&text, node, &mut patches, i);
                        node
                    }
                    Target::Tbl { node } => {
                        for p in text.table_paras(node) {
                            let m = text.para(p);
                            text.check_editable(&m, &label).with_context(ctx)?;
                            text.check_anchors(&m, &label).with_context(ctx)?;
                        }
                        patches.push(Patch::remove(text.doc.node(node), i));
                        node
                    }
                    _ => bail!("{}: delete takes a paragraph or table", ctx()),
                };
                lines.push(format!("- {label}"));
                note_shift(node, &label);
            }
            "style" => {
                op.expect_args(2, "style <ref> <StyleName>").with_context(ctx)?;
                let t = text.resolve(&op.args[0].text).with_context(ctx)?;
                let label = text.label(&t);
                let Target::P { node, .. } = t else { bail!("{}: style takes a paragraph", ctx()) };
                text.check_not_repeated(node, &label).with_context(ctx)?;
                text.check_editable(&text.para(node), &label).with_context(ctx)?;
                let id = find_style(&text.styles, &op.args[1].text).with_context(ctx)?;
                patches.extend(text.set_style(node, &id, &mut clones, i).with_context(ctx)?);
                let shown = text
                    .styles
                    .get("paragraph", &id)
                    .map(|d| d.display.clone().unwrap_or_else(|| odf::decode_name(&d.name)))
                    .and_then(|s| abbrev(&s))
                    .unwrap_or_else(|| "normal".into());
                lines.push(format!("~ {label} {shown}"));
            }
            v => bail!("{}: unknown verb '{v}' for odt; use replace, set, sub, insert, delete, style", ctx()),
        }
    }

    if patches.is_empty() {
        return Ok(Plan { lines, changes: Changes::default() });
    }
    let (new, at) = crate::xml::apply_at(&bytes, &patches)?;
    let after = Text::new(&new, None, false).context("internal error: edited content.xml doesn't parse")?;
    for (line, pi, quoted) in inserted {
        let r = after.first_para_at(at[pi]).and_then(|id| after.label_of(id)).unwrap_or("?");
        lines[line] = format!("+ {r} {quoted}");
    }
    // Show each edited paragraph once, with its final text, under the ref the
    // first op used. A line whose edit left no trace keeps its own text.
    let mut shown = HashSet::new();
    let mut repeats = HashSet::new();
    for (line, pi, label) in texted {
        let Some(p) = after.para_at(at[pi]) else { continue };
        if shown.insert(p) {
            lines[line] = format!("~ {label} {}", q(&after.text_of(p), 60));
        } else {
            repeats.insert(line);
        }
    }
    if !repeats.is_empty() {
        let mut idx = 0;
        lines.retain(|_| {
            idx += 1;
            !repeats.contains(&(idx - 1))
        });
    }
    if let Some((_, label)) = shifted {
        lines.push(format!("· refs after {label} shifted"));
    }
    let mut changes = Changes::default();
    changes.replaced.insert(odf::CONTENT.to_string(), new);
    Ok(Plan { lines, changes })
}
