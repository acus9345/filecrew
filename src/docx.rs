//! Word (.docx): read the body as refs, edit text in place.
//!
//! Refs: `p3` (body paragraph), `t1` (table), `t1.r2.c3` (cell),
//! `t1.r2.c3.p2` (paragraph in a cell), `img1` (image, read only).
//! Edits splice `word/document.xml`; every other part is copied raw.

use crate::pkg::{self, Changes, Package};
use crate::script::Op;
use crate::text::{self, affixes};
use crate::xml::{Doc, Patch, esc_attr, esc_text};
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

enum Seg {
    T(usize),
    Fixed(char),
}

enum Target {
    /// `container` is the body or the `w:tc` holding the paragraph.
    P { node: usize, container: usize },
    Tbl { node: usize },
    Cell { node: usize },
    Img { idx: usize },
}

pub struct Word<'a> {
    doc: Doc<'a>,
    w: String,
    body: usize,
    blocks: Vec<Block>,
    paras: Vec<usize>,
    tables: Vec<usize>,
    /// `wp:docPr` node and its paragraph, in document order.
    images: Vec<(usize, usize)>,
    img_by_para: HashMap<usize, Vec<usize>>,
    /// Paragraph / table / cell node → the ref `see` prints.
    labels: HashMap<usize, String>,
}

/// Wrappers that hold runs inside a paragraph.
const CONTAINERS: &[&str] = &["hyperlink", "ins", "smartTag", "fldSimple", "customXml", "moveTo", "dir", "bdo"];
/// Revision marks that must not be copied into new text.
const TRACKED: &[&str] = &["ins", "del", "moveFrom", "moveTo", "rPrChange"];

impl<'a> Word<'a> {
    pub fn new(src: &'a [u8]) -> Result<Word<'a>> {
        let doc = Doc::parse(src)?;
        let root = doc.node(doc.root);
        if root.local() != "document" {
            bail!("main part is not a Word document (<{}>)", root.name);
        }
        let w = root.prefix().to_string();
        let body = doc.child(doc.root, "body").context("document has no body")?;
        let mut me = Word {
            doc,
            w,
            body,
            blocks: Vec::new(),
            paras: Vec::new(),
            tables: Vec::new(),
            images: Vec::new(),
            img_by_para: HashMap::new(),
            labels: HashMap::new(),
        };
        me.blocks = me.blocks_in(body);
        for b in &me.blocks {
            match *b {
                Block::P(p) => me.paras.push(p),
                Block::T(t) => me.tables.push(t),
            }
        }
        let mut labels = HashMap::new();
        let mut images = Vec::new();
        for &b in &me.blocks {
            me.collect_images(b, &mut images);
        }
        for (i, &p) in me.paras.iter().enumerate() {
            labels.insert(p, format!("p{}", i + 1));
        }
        for (ti, &t) in me.tables.iter().enumerate() {
            labels.insert(t, format!("t{}", ti + 1));
            for (ri, tr) in me.rows(t).into_iter().enumerate() {
                for (ci, tc) in me.cells(tr).into_iter().enumerate() {
                    let base = format!("t{}.r{}.c{}", ti + 1, ri + 1, ci + 1);
                    let ps = me.cell_paras(tc);
                    for (pi, &p) in ps.iter().enumerate() {
                        // A one-paragraph cell is just the cell.
                        let l = if ps.len() == 1 { base.clone() } else { format!("{base}.p{}", pi + 1) };
                        labels.insert(p, l);
                    }
                    labels.insert(tc, base);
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

    fn is(&self, id: usize, local: &str) -> bool {
        self.doc.node(id).name.strip_prefix(self.w.as_str()) == Some(local)
    }

    fn wchild(&self, id: usize, local: &str) -> Option<usize> {
        self.doc.children(id).find(|&c| self.is(c, local))
    }

    fn wchildren(&self, id: usize, local: &str) -> Vec<usize> {
        self.doc.children(id).filter(|&c| self.is(c, local)).collect()
    }

    fn blocks_in(&self, id: usize) -> Vec<Block> {
        let mut out = Vec::new();
        self.walk_blocks(id, &mut out);
        out
    }

    fn walk_blocks(&self, id: usize, out: &mut Vec<Block>) {
        for c in self.doc.children(id) {
            if self.is(c, "p") {
                out.push(Block::P(c));
            } else if self.is(c, "tbl") {
                out.push(Block::T(c));
            } else if self.is(c, "sdt") {
                if let Some(sc) = self.wchild(c, "sdtContent") {
                    self.walk_blocks(sc, out);
                }
            } else if self.is(c, "customXml") {
                self.walk_blocks(c, out);
            }
        }
    }

    fn rows(&self, tbl: usize) -> Vec<usize> {
        self.wchildren(tbl, "tr")
    }

    fn cells(&self, tr: usize) -> Vec<usize> {
        self.wchildren(tr, "tc")
    }

    fn cell_paras(&self, tc: usize) -> Vec<usize> {
        self.blocks_in(tc)
            .into_iter()
            .filter_map(|b| if let Block::P(p) = b { Some(p) } else { None })
            .collect()
    }

    /// Every top-level paragraph of every cell of `tbl`.
    fn table_paras(&self, tbl: usize) -> Vec<usize> {
        self.rows(tbl)
            .into_iter()
            .flat_map(|tr| self.cells(tr))
            .flat_map(|tc| self.cell_paras(tc))
            .collect()
    }

    fn collect_images(&self, b: Block, out: &mut Vec<(usize, usize)>) {
        match b {
            Block::P(p) => {
                let mut stack = vec![p];
                while let Some(n) = stack.pop() {
                    let node = self.doc.node(n);
                    if node.local() == "Fallback" {
                        continue;
                    }
                    // Shapes and text boxes have a docPr too; only pictures count.
                    if node.local() == "docPr"
                        && node.parent.is_some_and(|g| self.doc.descendants(g).iter().any(|&d| self.doc.node(d).local() == "pic"))
                    {
                        out.push((n, p));
                    }
                    stack.extend(node.children.iter().rev());
                }
            }
            Block::T(t) => {
                for tr in self.rows(t) {
                    for tc in self.cells(tr) {
                        for blk in self.blocks_in(tc) {
                            self.collect_images(blk, out);
                        }
                    }
                }
            }
        }
    }

    /// What a run child contributes to the paragraph's text, if anything.
    fn seg_of(&self, rc: usize) -> Option<Seg> {
        if self.is(rc, "t") {
            Some(Seg::T(rc))
        } else if self.is(rc, "tab") {
            Some(Seg::Fixed('\t'))
        } else if self.is(rc, "noBreakHyphen") {
            Some(Seg::Fixed('-'))
        } else if (self.is(rc, "br") || self.is(rc, "cr"))
            && !matches!(self.doc.node(rc).attr("type"), Some("page") | Some("column"))
        {
            Some(Seg::Fixed('\n'))
        } else {
            None
        }
    }

    fn push_seg(&self, seg: &Seg, s: &mut String) {
        match *seg {
            Seg::T(n) => s.push_str(&self.doc.text(n)),
            Seg::Fixed(c) => s.push(c),
        }
    }

    /// Text segments and text-bearing runs of a paragraph, in order.
    fn para_parts(&self, p: usize) -> (Vec<Seg>, Vec<usize>) {
        let mut segs = Vec::new();
        let mut runs = Vec::new();
        self.walk_para(p, &mut segs, &mut runs);
        (segs, runs)
    }

    fn walk_para(&self, id: usize, segs: &mut Vec<Seg>, runs: &mut Vec<usize>) {
        for c in self.doc.children(id) {
            if self.is(c, "r") {
                let before = segs.len();
                segs.extend(self.doc.children(c).filter_map(|rc| self.seg_of(rc)));
                if segs.len() > before {
                    runs.push(c);
                }
            } else if CONTAINERS.iter().any(|l| self.is(c, l)) {
                self.walk_para(c, segs, runs);
            } else if self.is(c, "sdt")
                && let Some(sc) = self.wchild(c, "sdtContent") {
                    self.walk_para(sc, segs, runs);
                }
        }
    }

    /// The innermost paragraph whose bytes contain offset `at`.
    fn para_at(&self, at: usize) -> Option<usize> {
        // Nodes are in document order, so the last one starting at or before
        // `at` is the deepest candidate; every paragraph that contains `at`
        // is it or one of its ancestors.
        let mut cur = Some(self.doc.nodes.partition_point(|n| n.start <= at).checked_sub(1)?);
        while let Some(n) = cur {
            let node = self.doc.node(n);
            if self.is(n, "p") && at < node.end {
                return Some(n);
            }
            cur = node.parent;
        }
        None
    }

    fn text_of(&self, p: usize) -> String {
        let mut s = String::new();
        for seg in self.para_parts(p).0 {
            self.push_seg(&seg, &mut s);
        }
        s
    }

    fn cell_text(&self, tc: usize) -> String {
        let parts: Vec<String> = self.cell_paras(tc).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ")
    }

    fn style(&self, p: usize) -> Option<String> {
        let ppr = self.wchild(p, "pPr")?;
        let id = self.wchild(ppr, "pStyle").and_then(|s| self.doc.node(s).attr("val"));
        let list = self.wchild(ppr, "numPr").is_some();
        match id.and_then(abbrev) {
            Some(s) => Some(s),
            None if list => Some("li".into()),
            None => None,
        }
    }

    fn run_flags(&self, r: usize) -> String {
        let Some(rpr) = self.wchild(r, "rPr") else { return String::new() };
        let mut f: Vec<String> = Vec::new();
        for c in self.doc.children(rpr) {
            let n = self.doc.node(c);
            let val = n.attr("val");
            let on = !matches!(val, Some("0") | Some("false") | Some("none"));
            match n.local() {
                "b" | "i" | "u" | "strike" | "caps" | "smallCaps" if on => f.push(n.local().into()),
                "color" => f.extend(val.map(|v| format!("#{v}"))),
                "sz" => f.extend(val.and_then(|v| v.parse::<f32>().ok()).map(|v| format!("{}pt", v / 2.0))),
                "highlight" => f.extend(val.map(|v| format!("hl:{v}"))),
                "rStyle" => f.extend(val.map(|v| format!("style:{v}"))),
                "vertAlign" => f.extend(val.map(str::to_string)),
                _ => {}
            }
        }
        f.join(",")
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
        let rows = self.rows(tbl);
        let ri = num(rp, "r").with_context(|| format!("bad ref '{r}': expected r<N> after {head}"))?;
        if ri == 0 || ri > rows.len() {
            bail!("no {head}.{rp} ({head} has {})", plural(rows.len(), "row"));
        }
        let cells = self.cells(rows[ri - 1]);
        let cp = parts.next().with_context(|| format!("ref '{r}' needs a cell: {head}.{rp}.c1"))?;
        let ci = num(cp, "c").with_context(|| format!("bad ref '{r}': expected c<N>"))?;
        if ci == 0 || ci > cells.len() {
            bail!("no {head}.{rp}.{cp} (row has {})", plural(cells.len(), "cell"));
        }
        let tc = cells[ci - 1];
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
            let empty = self.paras.iter().filter(|p| is_empty(p)).count();
            let mut head = format!(
                "{name} docx {}, {}, {}",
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
                    let r = self.label_of(p).unwrap_or("?");
                    // The "more" hint reads on from here to the end.
                    let rest = format!("{r}:{last}");
                    let r = rest.as_str();
                    let mut line = self.label_of(p).unwrap_or("?").to_string();
                    if let Some(s) = self.style(p) {
                        line.push(' ');
                        line.push_str(&s);
                    }
                    let text = &texts[&p];
                    if !text.trim().is_empty() {
                        line.push(' ');
                        line.push_str(&q(text, 80));
                    }
                    out.push(&line, Some(r));
                    for &i in self.img_by_para.get(&p).into_iter().flatten() {
                        out.push(&format!("  {}", self.image_line(i, false)), Some(r));
                    }
                }
                Block::T(t) => {
                    let r = self.label_of(t).unwrap_or("?").to_string();
                    let rows = self.rows(t);
                    if out.full() {
                        for _ in 0..=rows.len() {
                            out.push("", None);
                        }
                        continue;
                    }
                    let cols = rows.iter().map(|&tr| self.cells(tr).len()).max().unwrap_or(0);
                    out.push(&format!("{r} table {}x{cols}", rows.len()), Some(&r));
                    for (ri, &tr) in rows.iter().enumerate() {
                        let cells: Vec<String> =
                            self.cells(tr).iter().map(|&tc| cell(&self.cell_text(tc), 24)).collect();
                        out.push(&format!("  r{} {}", ri + 1, cells.join("|")), Some(&r));
                    }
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
        let (node, para) = self.images[i];
        let n = self.doc.node(node);
        let mut s = format!("img{} image", i + 1);
        if let Some(name) = n.attr("name").filter(|s| !s.is_empty()) {
            s.push(' ');
            s.push_str(&q(name, 40));
        }
        if let Some(d) = n.attr("descr").filter(|s| !s.is_empty()) {
            s.push_str(" alt=");
            s.push_str(&q(d, 60));
        }
        if with_place
            && let Some(l) = self.label_of(para) {
                s.push_str(" in ");
                s.push_str(l);
            }
        s
    }

    fn see_focus(&self, f: &str, out: &mut Lines) -> Result<()> {
        let t = self.resolve(f)?;
        let label = self.label(&t);
        match t {
            Target::P { node, .. } => self.focus_para(node, &label, out),
            Target::Tbl { node } => {
                let rows = self.rows(node);
                out.force(&format!("{label} table {}", plural(rows.len(), "row")));
                for (ri, &tr) in rows.iter().enumerate() {
                    let cells: Vec<String> =
                        self.cells(tr).iter().map(|&tc| cell(&self.cell_text(tc), 200)).collect();
                    out.push(&format!("  r{} {}", ri + 1, cells.join("|")), None);
                }
            }
            Target::Cell { node } => {
                for p in self.cell_paras(node) {
                    let l = self.label_of(p).unwrap_or("?").to_string();
                    self.focus_para(p, &l, out);
                }
            }
            Target::Img { idx } => {
                let mut s = self.image_line(idx, true);
                // wp:extent is a sibling of wp:docPr under wp:inline/wp:anchor.
                let ext = self.doc.node(self.images[idx].0).parent.and_then(|p| self.doc.child(p, "extent"));
                if let Some(ext) = ext {
                    let n = self.doc.node(ext);
                    let inch = |k| n.attr(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 914400.0;
                    s.push_str(&format!(" {:.2}x{:.2}in", inch("cx"), inch("cy")));
                }
                out.force(&s);
            }
        }
        Ok(())
    }

    fn focus_para(&self, p: usize, label: &str, out: &mut Lines) {
        let mut line = label.to_string();
        if let Some(s) = self.style(p) {
            line.push(' ');
            line.push_str(&s);
        }
        line.push(' ');
        line.push_str(&q(&self.text_of(p), 2000));
        out.force(&line);
        let (_, runs) = self.para_parts(p);
        if runs.len() > 1 || runs.first().is_some_and(|&r| !self.run_flags(r).is_empty()) {
            let parts: Vec<String> = runs
                .iter()
                .map(|&r| {
                    let mut t = String::new();
                    for seg in self.doc.children(r).filter_map(|rc| self.seg_of(rc)) {
                        self.push_seg(&seg, &mut t);
                    }
                    let fl = self.run_flags(r);
                    if fl.is_empty() { q(&t, 60) } else { format!("{}[{fl}]", q(&t, 60)) }
                })
                .collect();
            out.push(&format!("  runs {}", parts.join(" ")), None);
        }
    }

    // ---------- edits ----------

    fn text_xml(&self, s: &str) -> String {
        let w = &self.w;
        let mut o = String::new();
        let mut buf = String::new();
        let flush = |o: &mut String, buf: &mut String| {
            if !buf.is_empty() {
                o.push_str(&format!("<{w}t xml:space=\"preserve\">{}</{w}t>", esc_text(buf)));
                buf.clear();
            }
        };
        for ch in s.chars() {
            match ch {
                '\n' => {
                    flush(&mut o, &mut buf);
                    o.push_str(&format!("<{w}br/>"));
                }
                '\t' => {
                    flush(&mut o, &mut buf);
                    o.push_str(&format!("<{w}tab/>"));
                }
                '\r' => {}
                c => buf.push(c),
            }
        }
        flush(&mut o, &mut buf);
        o
    }

    /// Raw XML of `id` with some descendants cut out.
    fn raw_without(&self, id: usize, mut drop: Vec<usize>) -> String {
        let n = self.doc.node(id);
        drop.sort_by_key(|&d| self.doc.node(d).start);
        let mut s = String::new();
        let mut cur = n.start;
        for d in drop {
            let dn = self.doc.node(d);
            if dn.start < cur {
                continue;
            }
            s.push_str(std::str::from_utf8(&self.doc.src[cur..dn.start]).unwrap_or(""));
            cur = dn.end;
        }
        s.push_str(std::str::from_utf8(&self.doc.src[cur..n.end]).unwrap_or(""));
        s
    }

    fn tracked(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        self.doc.children(id).filter(|&c| TRACKED.iter().any(|l| self.is(c, l)))
    }

    /// Run properties for new text: the first text run's, else the paragraph mark's.
    fn base_rpr(&self, p: usize) -> String {
        let (_, runs) = self.para_parts(p);
        let rpr = match runs.first() {
            Some(&r) => self.wchild(r, "rPr"),
            None => self.wchild(p, "pPr").and_then(|pp| self.wchild(pp, "rPr")),
        };
        rpr.map(|x| self.raw_without(x, self.tracked(x).collect())).unwrap_or_default()
    }

    fn replace_para(&self, p: usize, text: &str, op: usize) -> Result<Vec<Patch>> {
        check_text(text)?;
        let w = &self.w;
        let new = self.text_xml(text);
        let (_, runs) = self.para_parts(p);
        let node = |n: usize| self.doc.node(n);
        if runs.is_empty() {
            if new.is_empty() {
                return Ok(Vec::new());
            }
            let run = format!("<{w}r>{}{new}</{w}r>", self.base_rpr(p));
            let at = self.wchild(p, "pPr").map(|pp| node(pp).end);
            return Ok(vec![self.doc.insert_into(p, at, run, op)]);
        }
        let mut patches = Vec::new();
        for (i, &r) in runs.iter().enumerate() {
            let texts: Vec<usize> = self.doc.children(r).filter(|&c| self.seg_of(c).is_some()).collect();
            let others = self
                .doc
                .children(r)
                .filter(|&c| self.seg_of(c).is_none() && !self.is(c, "rPr"))
                .count();
            if i == 0 {
                // All new text goes where the first run's text was.
                patches.push(Patch::replace(node(texts[0]), new.clone(), op));
                patches.extend(texts[1..].iter().map(|&t| Patch::remove(node(t), op)));
            } else if others == 0 {
                patches.push(Patch::remove(node(r), op));
            } else {
                // Keep runs that also hold drawings, fields or breaks.
                patches.extend(texts.iter().map(|&t| Patch::remove(node(t), op)));
            }
        }
        Ok(patches)
    }

    /// Replace `old` with `new` inside the paragraph's text, run by run, so
    /// each surviving character keeps its run's formatting.
    fn sub_para(&self, p: usize, old: &str, new: &str, op: usize) -> (usize, Vec<Patch>, String) {
        let (segs, _) = self.para_parts(p);
        let mut count = 0;
        let mut patches = Vec::new();
        let mut new_text = String::new();
        // Only the differing middle is rewritten, so "grew 12%" → "grew 14%"
        // touches just the "2" and a bold "12%" stays bold.
        let aff = affixes(old, new);
        let mut i = 0;
        while i < segs.len() {
            if let Seg::Fixed(c) = segs[i] {
                new_text.push(c);
                i += 1;
                continue;
            }
            // A maximal stretch of <w:t> segments; tabs and breaks end it.
            let mut nodes = Vec::new();
            while let Some(Seg::T(n)) = segs.get(i) {
                nodes.push(*n);
                i += 1;
            }
            let texts: Vec<String> = nodes.iter().map(|&n| self.doc.text(n)).collect();
            let (news, n) = text::sub_stretch(&texts, old, new, aff);
            count += n;
            for (k, &n) in nodes.iter().enumerate() {
                if news[k] != texts[k] {
                    let node = self.doc.node(n);
                    let text = if news[k].is_empty() {
                        String::new()
                    } else {
                        format!("<{0} xml:space=\"preserve\">{1}</{0}>", node.name, esc_text(&news[k]))
                    };
                    patches.push(Patch::replace(node, text, op));
                }
            }
            new_text.push_str(&news.concat());
        }
        (count, patches, new_text)
    }

    fn new_para_xml(&self, like: Option<usize>, text: &str) -> String {
        let w = &self.w;
        let mut ppr = String::new();
        let mut rpr = String::new();
        if let Some(p) = like {
            if let Some(pp) = self.wchild(p, "pPr") {
                let mut drop = Vec::new();
                for c in self.doc.children(pp) {
                    if self.is(c, "sectPr") || self.is(c, "pPrChange") {
                        drop.push(c);
                    } else if self.is(c, "rPr") {
                        drop.extend(self.tracked(c));
                    }
                }
                ppr = self.raw_without(pp, drop);
            }
            rpr = self.base_rpr(p);
        }
        format!("<{w}p>{ppr}<{w}r>{rpr}{}</{w}r></{w}p>", self.text_xml(text))
    }

    /// A new paragraph in the paragraph style `id`, with no other formatting.
    fn styled_para_xml(&self, id: &str, text: &str) -> String {
        let w = &self.w;
        format!("<{w}p><{w}pPr><{w}pStyle {w}val=\"{}\"/></{w}pPr><{w}r>{}</{w}r></{w}p>", esc_attr(id), self.text_xml(text))
    }

    fn check_delete_para(&self, p: usize, container: usize, label: &str) -> Result<()> {
        if self.wchild(p, "pPr").and_then(|pp| self.wchild(pp, "sectPr")).is_some() {
            bail!("{label} ends a section (it holds page size and margins), so it can't be deleted");
        }
        let anchors = self.doc.descendants(p).into_iter().any(|d| {
            ["commentRangeStart", "commentRangeEnd", "commentReference"].iter().any(|l| self.is(d, l))
        });
        if anchors {
            bail!("{label} holds a comment anchor; deleting it would orphan the comment");
        }
        let blocks = if container == self.body { self.blocks.clone() } else { self.blocks_in(container) };
        let pos = blocks.iter().position(|b| *b == Block::P(p)).unwrap_or(0);
        if blocks.iter().filter(|b| matches!(b, Block::P(_))).count() <= 1 {
            bail!("{label} is the only paragraph here; Word needs one. Use replace {label} '' to empty it");
        }
        if pos + 1 == blocks.len() && pos > 0 && matches!(blocks[pos - 1], Block::T(_)) {
            bail!("{label} follows a table at the end; Word needs a paragraph there");
        }
        Ok(())
    }

    fn set_style(&self, p: usize, id: &str, op: usize) -> Patch {
        let w = &self.w;
        let tag = format!("<{w}pStyle {w}val=\"{}\"/>", esc_attr(id));
        match self.wchild(p, "pPr") {
            // pStyle must be pPr's first child.
            Some(pp) => match self.wchild(pp, "pStyle") {
                Some(ps) => Patch::replace(self.doc.node(ps), tag, op),
                None => self.doc.insert_into(pp, None, tag, op),
            },
            None => self.doc.insert_into(p, None, format!("<{w}pPr>{tag}</{w}pPr>"), op),
        }
    }
}

/// Paragraph styles of a document: (styleId, name).
fn load_styles(pkg: &Package, part: &str) -> Result<Vec<(String, String)>> {
    let path = pkg::rel_target(&pkg::read_rels(pkg, part)?, "/styles").context("document has no styles part")?;
    let bytes = pkg.read(&path)?;
    let sd = Doc::parse(&bytes)?;
    Ok(sd
        .children_named(sd.root, "style")
        .filter(|&s| sd.node(s).attr("type") == Some("paragraph"))
        .map(|s| {
            let id = sd.node(s).attr("styleId").unwrap_or_default().to_string();
            let name = sd.child(s, "name").and_then(|x| sd.node(x).attr("val")).unwrap_or_default().to_string();
            (id, name)
        })
        .collect())
}

/// What a batch inserted next to and deleted from the paragraphs of the body
/// and of each cell. One delete is checked on its own
/// ([`Word::check_delete_para`]); several can still empty a cell together, and
/// Word calls a file with an empty cell corrupt.
#[derive(Default)]
struct Emptied {
    /// Container → blocks deleted from it, and the last op that did so.
    deleted: HashMap<usize, (HashSet<usize>, usize)>,
    /// Containers that got a new paragraph.
    filled: HashSet<usize>,
}

impl Emptied {
    fn check(&self, word: &Word, ops: &[Op]) -> Result<()> {
        let mut hit: Vec<(usize, usize)> = self
            .deleted
            .iter()
            .filter(|(c, (gone, _))| {
                !self.filled.contains(c)
                    && !word.blocks_in(**c).iter().any(|b| matches!(b, Block::P(p) if !gone.contains(p)))
            })
            .map(|(c, (_, op))| (*op, *c))
            .collect();
        hit.sort();
        let Some(&(op, c)) = hit.first() else { return Ok(()) };
        let place = word.label_of(c).unwrap_or("the document");
        bail!("op {} `{}`: this batch deletes every paragraph of {place}; Word needs one. Empty the last one with replace <ref> ''", op + 1, ops[op].source)
    }
}

fn find_style(styles: &[(String, String)], want: &str) -> Result<String> {
    if let Some(id) = text::find_style(styles, want) {
        return Ok(id);
    }
    let ids: Vec<&str> = styles.iter().take(12).map(|(id, _)| id.as_str()).collect();
    bail!("no paragraph style '{want}' in this document; it has: {}", ids.join(", "))
}

/// `Heading 2` → `h2`; `Normal` → none.
fn abbrev(style: &str) -> Option<String> {
    text::abbrev(style, &["normal", ""])
}

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let part = pkg::main_part(pkg)?;
    let bytes = pkg.read(&part)?;
    Word::new(&bytes)?.see(name, opts)
}

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let part = pkg::main_part(pkg)?;
    let bytes = pkg.read(&part)?;
    let word = Word::new(&bytes)?;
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
    let mut styles: Option<Vec<(String, String)>> = None;
    let mut emptied = Emptied::default();

    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        let mut note_shift = |node: usize, label: &str| {
            if let Some(pos) = word.blocks.iter().position(|b| b.node() == node)
                && shifted.as_ref().is_none_or(|(p, _)| pos < *p) {
                    shifted = Some((pos, label.to_string()));
                }
        };
        match op.verb.as_str() {
            "replace" | "set" => {
                op.expect_args(2, "replace <ref> 'text'").with_context(ctx)?;
                let t = word.resolve(&op.args[0].text).with_context(ctx)?;
                let label = word.label(&t);
                let text = &op.args[1].text;
                // Index of the first patch that edits the paragraph itself.
                let first_patch = match t {
                    Target::P { node, .. } => {
                        let ps = word.replace_para(node, text, i).with_context(ctx)?;
                        let first_patch = (!ps.is_empty()).then_some(patches.len());
                        patches.extend(ps);
                        first_patch
                    }
                    Target::Cell { node } => {
                        let blocks = word.blocks_in(node);
                        let first = blocks
                            .iter()
                            .find_map(|b| if let Block::P(p) = b { Some(*p) } else { None })
                            .with_context(|| format!("{label} has no paragraph"))
                            .with_context(ctx)?;
                        let ps = word.replace_para(first, text, i).with_context(ctx)?;
                        let first_patch = (!ps.is_empty()).then_some(patches.len());
                        patches.extend(ps);
                        for b in blocks.iter().filter(|b| b.node() != first) {
                            patches.push(Patch::remove(word.doc.node(b.node()), i));
                        }
                        first_patch
                    }
                    Target::Tbl { .. } => bail!("{}: set a cell instead, e.g. {label}.r1.c1", ctx()),
                    Target::Img { .. } => bail!("{}: images are read-only for now", ctx()),
                };
                if let Some(pi) = first_patch {
                    texted.push((lines.len(), pi, label.clone()));
                }
                lines.push(format!("~ {label} {}", q(text, 60)));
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
                let targets: Vec<usize> = if op.args[0].text == "*" {
                    let mut all = word.paras.clone();
                    all.extend(word.tables.iter().flat_map(|&t| word.table_paras(t)));
                    all
                } else {
                    match word.resolve(&op.args[0].text).with_context(ctx)? {
                        Target::P { node, .. } => vec![node],
                        Target::Cell { node } => word.cell_paras(node),
                        Target::Tbl { node } => word.table_paras(node),
                        Target::Img { .. } => bail!("{}: images have no text", ctx()),
                    }
                };
                let mut total = 0;
                for p in targets {
                    let (n, ps, new_text) = word.sub_para(p, old, new, i);
                    if n > 0 {
                        total += n;
                        let label = word.label_of(p).unwrap_or("?");
                        if !ps.is_empty() {
                            texted.push((lines.len(), patches.len(), label.to_string()));
                        }
                        patches.extend(ps);
                        lines.push(format!("~ {label} {}", q(&new_text, 60)));
                    }
                }
                if total == 0 {
                    bail!("{}: no match for {} (matches can't span a tab or line break)", ctx(), q(old, 40));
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
                if args.len() != 2 && args.len() != 3 {
                    bail!("{}: usage: insert [before|after] <ref> 'text' [Style]", ctx());
                }
                let t = word.resolve(&args[0].text).with_context(ctx)?;
                let label = word.label(&t);
                check_text(&args[1].text).with_context(ctx)?;
                let (node, like) = match t {
                    Target::P { node, container } => {
                        emptied.filled.insert(container);
                        (node, Some(node))
                    }
                    Target::Tbl { node } => {
                        emptied.filled.insert(word.body);
                        (node, None)
                    }
                    _ => bail!("{}: insert goes before or after a paragraph or table", ctx()),
                };
                // With a style named, the new paragraph is a plain one in that
                // style; without, it copies its neighbour's formatting.
                let xml = match args.get(2) {
                    Some(style) => {
                        if styles.is_none() {
                            styles = Some(load_styles(pkg, &part).with_context(ctx)?);
                        }
                        let id = find_style(styles.as_deref().unwrap_or_default(), &style.text).with_context(ctx)?;
                        word.styled_para_xml(&id, &args[1].text)
                    }
                    None => word.new_para_xml(like, &args[1].text),
                };
                let n = word.doc.node(node);
                let at = if before { n.start } else { n.end };
                patches.push(Patch::insert(at, xml, i));
                inserted.push((lines.len(), patches.len() - 1, q(&args[1].text, 60)));
                lines.push(String::new());
                note_shift(node, &label);
            }
            "delete" => {
                op.expect_args(1, "delete <ref>").with_context(ctx)?;
                let t = word.resolve(&op.args[0].text).with_context(ctx)?;
                let label = word.label(&t);
                let node = match t {
                    Target::P { node, container } => {
                        word.check_delete_para(node, container, &label).with_context(ctx)?;
                        let (gone, last) = emptied.deleted.entry(container).or_default();
                        gone.insert(node);
                        *last = i;
                        node
                    }
                    Target::Tbl { node } => node,
                    _ => bail!("{}: delete takes a paragraph or table", ctx()),
                };
                patches.push(Patch::remove(word.doc.node(node), i));
                lines.push(format!("- {label}"));
                note_shift(node, &label);
            }
            "style" => {
                op.expect_args(2, "style <ref> <StyleName>").with_context(ctx)?;
                let t = word.resolve(&op.args[0].text).with_context(ctx)?;
                let label = word.label(&t);
                let Target::P { node, .. } = t else { bail!("{}: style takes a paragraph", ctx()) };
                if styles.is_none() {
                    styles = Some(load_styles(pkg, &part).with_context(ctx)?);
                }
                let id = find_style(styles.as_deref().unwrap_or_default(), &op.args[1].text).with_context(ctx)?;
                patches.push(word.set_style(node, &id, i));
                lines.push(format!("~ {label} {}", abbrev(&id).unwrap_or_else(|| "normal".into())));
            }
            v => bail!("{}: unknown verb '{v}' for docx; use replace, set, sub, insert, delete, style", ctx()),
        }
    }

    if patches.is_empty() {
        return Ok(Plan { lines, changes: Changes::default() });
    }
    emptied.check(&word, ops)?;
    let (new, at) = crate::xml::apply_at(&bytes, &patches)?;
    let after = Word::new(&new).context("internal error: edited document.xml doesn't parse")?;
    for (line, pi, text) in inserted {
        let r = after.doc.node_at(at[pi]).and_then(|id| after.label_of(id)).unwrap_or("?");
        lines[line] = format!("+ {r} {text}");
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
    changes.replaced.insert(part, new);
    Ok(Plan { lines, changes })
}
