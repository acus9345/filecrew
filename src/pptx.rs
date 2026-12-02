//! PowerPoint (.pptx): read slides as refs, edit text in place.
//!
//! Refs: `sl2` (slide, in presentation order), `sl2.sh3` (shape, in
//! `p:spTree` order), `sl2.sh5.sh1` (shape inside a group), `sl2.sh3.p2`
//! (paragraph), `sl3.sh2.r2.c3` (table cell) and `sl3.sh2.r2.c3.p1`,
//! `sl2.notes` and `sl2.notes.p1` (speaker notes). Edits splice the slide (or
//! notes) XML; every other part is copied raw.
//!
//! Only text is edited. Slides can't be added, removed or reordered, and
//! charts, SmartArt, pictures, masters and layouts are read-only.

use crate::pkg::{self, Changes, Package};
use crate::script::Op;
use crate::xml::{Doc, Node, Patch, esc_text};
use crate::{Lines, Plan, SeeOpts, cell, check_text, num, plural, q};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

// ---------- package ----------

/// One slide as stored: its part, its notes page (if any) and their bytes.
struct Raw {
    path: String,
    bytes: Vec<u8>,
    notes_path: Option<String>,
    notes: Option<Vec<u8>>,
}

fn rel_id(n: &Node) -> Option<&str> {
    n.attrs.iter().find(|(k, _)| k.ends_with(":id")).map(|(_, v)| v.as_str())
}

/// Refuse templates, slide shows and macro-enabled decks by content type.
fn check_main_type(pkg: &Package, main: &str) -> Result<()> {
    let Some(bytes) = pkg.read_opt("[Content_Types].xml")? else { return Ok(()) };
    let doc = Doc::parse(&bytes)?;
    for o in doc.children_named(doc.root, "Override") {
        let n = doc.node(o);
        if !n.attr("PartName").is_some_and(|p| p.trim_start_matches('/').eq_ignore_ascii_case(main)) {
            continue;
        }
        let ct = n.attr("ContentType").unwrap_or_default();
        if ct.ends_with("presentationml.presentation.main+xml") {
            return Ok(());
        }
        let what = if ct.contains("macroEnabled") {
            "a macro-enabled presentation"
        } else if ct.contains("template") {
            "a template"
        } else if ct.contains("slideshow") {
            "a slide show"
        } else {
            "not a plain presentation"
        };
        bail!("this is {what} ({ct}); filecrew edits plain .pptx presentations only");
    }
    Ok(())
}

fn load(pkg: &Package) -> Result<Vec<Raw>> {
    let main = pkg::main_part(pkg)?;
    check_main_type(pkg, &main)?;
    let bytes = pkg.read(&main)?;
    let doc = Doc::parse(&bytes)?;
    if doc.node(doc.root).local() != "presentation" {
        bail!("main part is not a presentation (<{}>)", doc.node(doc.root).name);
    }
    let rels = pkg::read_rels(pkg, &main)?;
    let mut out = Vec::new();
    let Some(list) = doc.child(doc.root, "sldIdLst") else { return Ok(out) };
    for s in doc.children_named(list, "sldId") {
        let rid = rel_id(doc.node(s)).context("a slide entry has no r:id")?;
        let rel = rels
            .iter()
            .find(|r| r.id == rid && !r.external && r.kind.ends_with("/slide"))
            .with_context(|| format!("slide {rid} has no relationship"))?;
        let notes_path = pkg::rel_target(&pkg::read_rels(pkg, &rel.target)?, "/notesSlide").filter(|p| pkg.has(p));
        let notes = notes_path.as_deref().map(|p| pkg.read(p)).transpose()?;
        out.push(Raw { path: rel.target.clone(), bytes: pkg.read(&rel.target)?, notes_path, notes });
    }
    Ok(out)
}

// ---------- shapes ----------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// `p:sp`: autoshape, text box or placeholder.
    Text,
    Pic,
    Table,
    Chart,
    SmartArt,
    Ole,
    Frame,
    Group,
    Cxn,
    Other,
}

impl Kind {
    /// How the shape reads in an error ("sh3 is a picture").
    fn noun(self) -> &'static str {
        match self {
            Kind::Text => "a text shape",
            Kind::Pic => "a picture",
            Kind::Table => "a table",
            Kind::Chart => "a chart",
            Kind::SmartArt => "a SmartArt diagram",
            Kind::Ole => "an embedded object",
            Kind::Frame => "a graphic frame",
            Kind::Group => "a group",
            Kind::Cxn => "a connector",
            Kind::Other => "an object",
        }
    }
}

struct Shape {
    node: usize,
    kind: Kind,
    /// Relative to the slide: `sh3`, or `sh5.sh1` inside a group.
    label: String,
    kids: Vec<usize>,
    parent: Option<usize>,
}

/// What a run child contributes to a paragraph's text.
enum Seg {
    T { run: usize, t: usize },
    Br(usize),
    Fld(usize),
}

/// How a shape is used by the slide's animation timeline.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Anim {
    None,
    Shape,
    Text,
}

/// A slide or notes page: the XML tree plus its shapes.
struct View<'a> {
    doc: Doc<'a>,
    /// Every shape, groups before their children, in document order.
    shapes: Vec<Shape>,
    top: Vec<usize>,
    /// Paragraph node → label relative to the slide (`sh2.p1`, `sh2.r2.c3.p1`, `notes.p1`).
    plabels: HashMap<usize, String>,
    /// Notes pages: the body placeholder that holds the notes text.
    body: Option<usize>,
    is_notes: bool,
}

impl<'a> View<'a> {
    fn new(src: &'a [u8]) -> Result<View<'a>> {
        let doc = Doc::parse(src)?;
        let root = doc.root;
        let is_notes = match doc.node(root).local() {
            "sld" => false,
            "notes" => true,
            other => bail!("not a slide (<{other}>)"),
        };
        let tree = doc
            .child(root, "cSld")
            .and_then(|c| doc.child(c, "spTree"))
            .context("slide has no shape tree")?;
        let mut me =
            View { doc, shapes: Vec::new(), top: Vec::new(), plabels: HashMap::new(), body: None, is_notes };
        me.top = me.collect(tree, "", None);
        me.index();
        Ok(me)
    }

    fn collect(&mut self, parent: usize, prefix: &str, group: Option<usize>) -> Vec<usize> {
        let kids: Vec<usize> = self.doc.children(parent).collect();
        let mut ids = Vec::new();
        for c in kids {
            let kind = match self.doc.node(c).local() {
                "sp" => Kind::Text,
                "pic" => Kind::Pic,
                "graphicFrame" => self.frame_kind(c),
                "grpSp" => Kind::Group,
                "cxnSp" => Kind::Cxn,
                "AlternateContent" => Kind::Other,
                _ => continue,
            };
            let label = format!("{prefix}sh{}", ids.len() + 1);
            let id = self.shapes.len();
            self.shapes.push(Shape { node: c, kind, label: label.clone(), kids: Vec::new(), parent: group });
            if kind == Kind::Group {
                let kids = self.collect(c, &format!("{label}."), Some(id));
                self.shapes[id].kids = kids;
            }
            ids.push(id);
        }
        ids
    }

    fn frame_kind(&self, n: usize) -> Kind {
        let uri = self
            .doc
            .child(n, "graphic")
            .and_then(|g| self.doc.child(g, "graphicData"))
            .and_then(|d| self.doc.node(d).attr("uri"))
            .unwrap_or("");
        if uri.ends_with("/table") {
            Kind::Table
        } else if uri.contains("chart") {
            Kind::Chart
        } else if uri.ends_with("/diagram") {
            Kind::SmartArt
        } else if uri.ends_with("/ole") {
            Kind::Ole
        } else {
            Kind::Frame
        }
    }

    fn index(&mut self) {
        self.body = self.find_notes_body();
        let mut labels = HashMap::new();
        for (sh, s) in self.shapes.iter().enumerate() {
            match s.kind {
                Kind::Text => {
                    let base = if self.body == Some(sh) { "notes" } else { s.label.as_str() };
                    for (i, p) in self.body_of(sh).map(|b| self.paras(b)).unwrap_or_default().into_iter().enumerate() {
                        labels.insert(p, format!("{base}.p{}", i + 1));
                    }
                }
                Kind::Table => {
                    for (ri, tr) in self.table_rows(sh).into_iter().enumerate() {
                        for (ci, tc) in self.cells(tr).into_iter().enumerate() {
                            for (pi, p) in self.cell_paras(tc).into_iter().enumerate() {
                                labels.insert(p, format!("{}.r{}.c{}.p{}", s.label, ri + 1, ci + 1, pi + 1));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.plabels = labels;
    }

    /// The placeholder that holds a notes page's text.
    fn find_notes_body(&self) -> Option<usize> {
        if !self.is_notes {
            return None;
        }
        let text_shapes = self.top.iter().copied().filter(|&s| self.shapes[s].kind == Kind::Text && self.body_of(s).is_some());
        let mut fallback = None;
        for s in text_shapes {
            match self.ph(s) {
                Some(Some("body")) => return Some(s),
                Some(Some("sldImg" | "hdr" | "dt" | "ftr" | "sldNum")) | None => {}
                Some(_) => fallback = fallback.or(Some(s)),
            }
        }
        fallback
    }

    // ----- shape facts -----

    /// The `p:nv*Pr` child of a shape.
    fn nv(&self, node: usize) -> Option<usize> {
        self.doc.children(node).find(|&c| self.doc.node(c).local().starts_with("nv"))
    }

    fn cnv(&self, sh: usize) -> Option<&Node> {
        let nv = self.nv(self.shapes[sh].node)?;
        self.doc.child(nv, "cNvPr").map(|c| self.doc.node(c))
    }

    fn shape_id(&self, sh: usize) -> Option<&str> {
        self.cnv(sh).and_then(|n| n.attr("id"))
    }

    /// `Some(type)` for a placeholder (`None` inside when it has no `type`).
    fn ph(&self, sh: usize) -> Option<Option<&str>> {
        let nv = self.nv(self.shapes[sh].node)?;
        let ph = self.doc.child(self.doc.child(nv, "nvPr")?, "ph")?;
        Some(self.doc.node(ph).attr("type"))
    }

    fn body_of(&self, sh: usize) -> Option<usize> {
        let s = &self.shapes[sh];
        if s.kind == Kind::Text { self.doc.child(s.node, "txBody") } else { None }
    }

    fn tbl_of(&self, sh: usize) -> Option<usize> {
        let s = &self.shapes[sh];
        if s.kind != Kind::Table {
            return None;
        }
        let g = self.doc.child(s.node, "graphic")?;
        self.doc.child(self.doc.child(g, "graphicData")?, "tbl")
    }

    fn table_rows(&self, sh: usize) -> Vec<usize> {
        self.tbl_of(sh).map(|t| self.doc.children_named(t, "tr").collect()).unwrap_or_default()
    }

    fn cells(&self, tr: usize) -> Vec<usize> {
        self.doc.children_named(tr, "tc").collect()
    }

    fn paras(&self, body: usize) -> Vec<usize> {
        self.doc.children_named(body, "p").collect()
    }

    fn cell_paras(&self, tc: usize) -> Vec<usize> {
        self.doc.child(tc, "txBody").map(|b| self.paras(b)).unwrap_or_default()
    }

    /// Every paragraph a shape holds (a group's, a table's and its own).
    fn shape_paras(&self, sh: usize) -> Vec<usize> {
        let s = &self.shapes[sh];
        match s.kind {
            Kind::Text => self.body_of(sh).map(|b| self.paras(b)).unwrap_or_default(),
            Kind::Table => self
                .table_rows(sh)
                .into_iter()
                .flat_map(|tr| self.cells(tr))
                .flat_map(|tc| self.cell_paras(tc))
                .collect(),
            Kind::Group => s.kids.iter().flat_map(|&k| self.shape_paras(k)).collect(),
            _ => Vec::new(),
        }
    }

    /// Every paragraph of the page in shape order.
    fn all_paras(&self) -> Vec<usize> {
        self.top.iter().flat_map(|&s| self.shape_paras(s)).collect()
    }

    fn kind_word(&self, sh: usize) -> String {
        let s = &self.shapes[sh];
        match s.kind {
            Kind::Text => match self.ph(sh) {
                Some(Some("title" | "ctrTitle")) => "title".to_string(),
                Some(None | Some("obj" | "body")) => "body".to_string(),
                Some(Some(t)) => t.to_string(),
                None => "box".to_string(),
            },
            Kind::Pic => "pic".into(),
            Kind::Table => {
                let rows = self.table_rows(sh);
                let cols = rows.iter().map(|&tr| self.cells(tr).len()).max().unwrap_or(0);
                format!("table {}x{cols}", rows.len())
            }
            Kind::Chart => "chart".into(),
            Kind::SmartArt => "smartart".into(),
            Kind::Ole => "ole".into(),
            Kind::Frame => "frame".into(),
            Kind::Group => format!("group {}", s.kids.len()),
            Kind::Cxn => "connector".into(),
            Kind::Other => "object".into(),
        }
    }

    /// `"alt text"`, else `name="Picture 4"`, else nothing.
    fn alt_or_name(&self, sh: usize) -> String {
        let Some(n) = self.cnv(sh) else { return String::new() };
        if let Some(d) = n.attr("descr").filter(|s| !s.is_empty()) {
            return q(d, 60);
        }
        match n.attr("name").filter(|s| !s.is_empty()) {
            Some(name) => format!("name={}", q(name, 40)),
            None => String::new(),
        }
    }

    /// Width and height in inches.
    fn size(&self, sh: usize) -> Option<(f64, f64)> {
        let n = self.shapes[sh].node;
        let xf = self.doc.child(n, "xfrm").or_else(|| {
            let pr = self.doc.children(n).find(|&c| matches!(self.doc.node(c).local(), "spPr" | "grpSpPr"))?;
            self.doc.child(pr, "xfrm")
        })?;
        let ext = self.doc.node(self.doc.child(xf, "ext")?);
        let inch = |k| ext.attr(k).and_then(|v| v.parse::<f64>().ok()).map(|v| v / 914_400.0);
        Some((inch("cx")?, inch("cy")?))
    }

    // ----- text -----

    fn segs(&self, p: usize) -> Vec<Seg> {
        let mut out = Vec::new();
        for c in self.doc.children(p) {
            match self.doc.node(c).local() {
                "r" => {
                    if let Some(t) = self.doc.child(c, "t") {
                        out.push(Seg::T { run: c, t });
                    }
                }
                "br" => out.push(Seg::Br(c)),
                "fld" => out.push(Seg::Fld(c)),
                _ => {}
            }
        }
        out
    }

    /// What a field shows in `see`: its cached value changes with the slide.
    fn fld_text(&self, f: usize) -> &'static str {
        match self.doc.node(f).attr("type").unwrap_or("") {
            "slidenum" => "‹#›",
            t if t.starts_with("datetime") => "‹date›",
            _ => "‹field›",
        }
    }

    fn text_of(&self, p: usize) -> String {
        let mut s = String::new();
        for seg in self.segs(p) {
            match seg {
                Seg::T { t, .. } => s.push_str(&self.doc.text(t)),
                Seg::Br(_) => s.push('\n'),
                Seg::Fld(f) => s.push_str(self.fld_text(f)),
            }
        }
        s
    }

    fn has_field(&self, p: usize) -> bool {
        self.segs(p).iter().any(|s| matches!(s, Seg::Fld(_)))
    }

    fn cell_text(&self, tc: usize) -> String {
        let parts: Vec<String> = self.cell_paras(tc).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ")
    }

    fn shape_text(&self, sh: usize) -> String {
        let parts: Vec<String> = self.shape_paras(sh).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ").replace('\n', " ").trim().to_string()
    }

    /// The title placeholder's text, if the page has one.
    fn title(&self) -> Option<String> {
        self.top
            .iter()
            .copied()
            .filter(|&s| self.shapes[s].kind == Kind::Text && matches!(self.ph(s), Some(Some("title" | "ctrTitle"))))
            .map(|s| self.shape_text(s))
            .find(|t| !t.is_empty())
    }

    /// `li` for a bulleted paragraph, `li2` for one indented a level.
    fn para_tag(&self, p: usize) -> String {
        let Some(ppr) = self.doc.child(p, "pPr") else { return String::new() };
        let lvl = self.doc.node(ppr).attr("lvl").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        if lvl > 0 {
            return format!("li{}", lvl + 1);
        }
        let bullet = self.doc.children(ppr).any(|c| matches!(self.doc.node(c).local(), "buChar" | "buAutoNum" | "buBlip"));
        if bullet { "li".into() } else { String::new() }
    }

    /// `b,i,18pt,#FF0000,link` for a run or field.
    fn run_flags(&self, r: usize) -> String {
        let Some(rpr) = self.doc.child(r, "rPr") else { return String::new() };
        let n = self.doc.node(rpr);
        let mut f: Vec<String> = Vec::new();
        let on = |k: &str| matches!(n.attr(k), Some("1" | "true"));
        if on("b") {
            f.push("b".into());
        }
        if on("i") {
            f.push("i".into());
        }
        if n.attr("u").is_some_and(|u| u != "none") {
            f.push("u".into());
        }
        if n.attr("strike").is_some_and(|s| s != "noStrike") {
            f.push("strike".into());
        }
        match n.attr("cap") {
            Some("all") => f.push("caps".into()),
            Some("small") => f.push("smallCaps".into()),
            _ => {}
        }
        if let Some(sz) = n.attr("sz").and_then(|v| v.parse::<f32>().ok()) {
            f.push(format!("{}pt", sz / 100.0));
        }
        match n.attr("baseline").and_then(|v| v.parse::<i32>().ok()) {
            Some(b) if b > 0 => f.push("super".into()),
            Some(b) if b < 0 => f.push("sub".into()),
            _ => {}
        }
        let color = self
            .doc
            .child(rpr, "solidFill")
            .and_then(|s| self.doc.child(s, "srgbClr"))
            .and_then(|c| self.doc.node(c).attr("val"));
        if let Some(c) = color {
            f.push(format!("#{c}"));
        }
        if self.doc.child(rpr, "hlinkClick").is_some() {
            f.push("link".into());
        }
        f.join(",")
    }

    // ----- checks -----

    fn animation(&self, sh: usize) -> Anim {
        let (Some(id), Some(t)) = (self.shape_id(sh), self.doc.child(self.doc.root, "timing")) else {
            return Anim::None;
        };
        let mut out = Anim::None;
        for d in self.doc.descendants(t) {
            let n = self.doc.node(d);
            if n.attr("spid") != Some(id) {
                continue;
            }
            let per_paragraph = (n.local() == "spTgt" && self.doc.child(d, "txEl").is_some())
                || (n.local() == "bldP" && n.attr("build") == Some("p"));
            out = out.max(if per_paragraph { Anim::Text } else { Anim::Shape });
        }
        out
    }

    /// A connector glued to the shape (`a:stCxn` / `a:endCxn` with its id).
    fn connected(&self, sh: usize) -> bool {
        let Some(id) = self.shape_id(sh) else { return false };
        self.doc.nodes.iter().any(|n| matches!(n.local(), "stCxn" | "endCxn") && n.attr("id") == Some(id))
    }

    /// A cell that a merged neighbour covers: its text is never shown.
    fn covered(&self, node: usize) -> bool {
        let mut cur = Some(node);
        while let Some(n) = cur {
            let node = self.doc.node(n);
            if node.local() == "tc" {
                return ["hMerge", "vMerge"].iter().any(|a| matches!(node.attr(a), Some("1" | "true")));
            }
            cur = node.parent;
        }
        false
    }

    // ----- edits -----

    fn raw(&self, id: usize) -> &str {
        let n = self.doc.node(id);
        std::str::from_utf8(&self.doc.src[n.start..n.end]).unwrap_or("")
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

    /// `<a:t>` with its own attributes and new text.
    fn t_xml(&self, t: usize, text: &str) -> String {
        let n = self.doc.node(t);
        let open = if n.empty {
            format!("<{}>", n.name)
        } else {
            self.doc.raw_open_tag(t).to_string()
        };
        format!("{open}{}</{}>", esc_text(text), n.name)
    }

    /// Run properties for new text: the first run's (without hyperlinks), else
    /// the paragraph mark's (`a:endParaRPr`, renamed).
    fn base_rpr(&self, p: usize) -> String {
        let a = self.doc.node(p).prefix();
        for seg in self.segs(p) {
            let holder = match seg {
                Seg::T { run, .. } => run,
                Seg::Fld(f) => f,
                Seg::Br(_) => continue,
            };
            return match self.doc.child(holder, "rPr") {
                Some(rpr) => self.no_links(rpr),
                None => String::new(),
            };
        }
        match self.doc.child(p, "endParaRPr") {
            Some(e) => retag(&self.no_links(e), &format!("{a}endParaRPr"), &format!("{a}rPr")),
            None => String::new(),
        }
    }

    fn no_links(&self, rpr: usize) -> String {
        let links: Vec<usize> = self
            .doc
            .children(rpr)
            .filter(|&c| matches!(self.doc.node(c).local(), "hlinkClick" | "hlinkMouseOver"))
            .collect();
        self.raw_without(rpr, links)
    }

    /// `<a:r>` runs for `text`, with `<a:br>` between its lines.
    fn runs_xml(&self, a: &str, text: &str, rpr: &str) -> String {
        let mut o = String::new();
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                o.push_str(&if rpr.is_empty() {
                    format!("<{a}br/>")
                } else {
                    format!("<{a}br>{rpr}</{a}br>")
                });
            }
            if !line.is_empty() {
                o.push_str(&format!("<{a}r>{rpr}<{a}t>{}</{a}t></{a}r>", esc_text(line)));
            }
        }
        o
    }

    fn end_para_rpr(&self, a: &str, rpr: &str) -> String {
        if rpr.is_empty() { String::new() } else { retag(rpr, &format!("{a}rPr"), &format!("{a}endParaRPr")) }
    }

    /// Set a paragraph's text, keeping the first run's formatting. A `\n`
    /// becomes a line break (`a:br`).
    fn replace_para(&self, p: usize, text: &str, label: &str, op: usize) -> Result<Vec<Patch>> {
        check_text(text)?;
        if self.has_field(p) {
            bail!("{label} holds a field (shown as ‹#›); replace would drop it. Use sub to edit the text around it");
        }
        let a = self.doc.node(p).prefix().to_string();
        let node = |n: usize| self.doc.node(n);
        let segs = self.segs(p);
        let rpr = self.base_rpr(p);
        let seg_node = |s: &Seg| match *s {
            Seg::T { run, .. } => run,
            Seg::Br(b) => b,
            Seg::Fld(f) => f,
        };
        if segs.is_empty() {
            if text.is_empty() {
                return Ok(Vec::new());
            }
            let xml = self.runs_xml(&a, text, &rpr);
            let at = self.doc.child(p, "pPr").map(|pp| node(pp).end);
            return Ok(vec![self.doc.insert_into(p, at, xml, op)]);
        }
        if text.is_empty() {
            let mut patches: Vec<Patch> = segs.iter().map(|s| Patch::remove(node(seg_node(s)), op)).collect();
            // Keep the formatting for whatever is typed next.
            if self.doc.child(p, "endParaRPr").is_none() && !rpr.is_empty() {
                patches.push(Patch::insert(node(p).close_start, self.end_para_rpr(&a, &rpr), op));
            }
            return Ok(patches);
        }
        let mut patches = Vec::new();
        let first_line = text.split('\n').next().unwrap_or("");
        match segs[0] {
            Seg::T { run, t } if !first_line.is_empty() => {
                // Only the text changes; the run's own bytes stay as they are.
                patches.push(Patch::replace(node(t), self.t_xml(t, first_line), op));
                if let Some((_, rest)) = text.split_once('\n') {
                    let more = self.runs_xml(&a, &format!("\n{rest}"), &rpr);
                    patches.push(Patch::insert(node(run).end, more, op));
                }
            }
            _ => patches.push(Patch::replace(node(seg_node(&segs[0])), self.runs_xml(&a, text, &rpr), op)),
        }
        patches.extend(segs[1..].iter().map(|s| Patch::remove(node(seg_node(s)), op)));
        Ok(patches)
    }

    /// Set the text of a shape or cell: one paragraph per line, each copying
    /// the first paragraph's properties.
    fn replace_body(&self, body: usize, text: &str, label: &str, op: usize) -> Result<Vec<Patch>> {
        check_text(text)?;
        let paras = self.paras(body);
        let Some(&first) = paras.first() else { bail!("{label} has no paragraphs") };
        if let Some(&p) = paras.iter().find(|&&p| self.has_field(p)) {
            let head = label.split('.').next().unwrap_or(label);
            let at = self.plabels.get(&p).map_or_else(|| label.to_string(), |l| format!("{head}.{l}"));
            bail!("{label} holds a field in {at} (shown as ‹#›); replace would drop it. Use sub to edit the text around it");
        }
        let lines: Vec<&str> = text.split('\n').collect();
        let mut patches = self.replace_para(first, lines[0], label, op)?;
        let more: String = lines[1..].iter().map(|l| self.new_para_xml(first, l)).collect();
        if !more.is_empty() {
            patches.push(Patch::insert(self.doc.node(first).end, more, op));
        }
        patches.extend(paras[1..].iter().map(|&p| Patch::remove(self.doc.node(p), op)));
        Ok(patches)
    }

    /// A new paragraph shaped like `like`: its `a:pPr` and first run's properties.
    fn new_para_xml(&self, like: usize, text: &str) -> String {
        let a = self.doc.node(like).prefix();
        let ppr = self.doc.child(like, "pPr").map(|x| self.raw(x)).unwrap_or_default();
        let rpr = self.base_rpr(like);
        if text.is_empty() {
            format!("<{a}p>{ppr}{}</{a}p>", self.end_para_rpr(a, &rpr))
        } else {
            format!("<{a}p>{ppr}<{a}r>{rpr}<{a}t>{}</{a}t></{a}r></{a}p>", esc_text(text))
        }
    }

    /// Replace `old` with `new` inside the paragraph's text, run by run, so
    /// each surviving character keeps its run's formatting.
    fn sub_para(&self, p: usize, old: &str, new: &str, op: usize) -> (usize, Vec<Patch>, String) {
        let segs = self.segs(p);
        let mut count = 0;
        let mut patches = Vec::new();
        let mut new_text = String::new();
        // Only the differing middle is rewritten, so "grew 12%" → "grew 14%"
        // touches just the "2" and a bold "12%" stays bold.
        let (cp, cs) = affixes(old, new);
        let ins = &new[cp..new.len() - cs];
        let mut i = 0;
        while i < segs.len() {
            // Breaks and fields end a stretch of runs and can't be matched.
            match segs[i] {
                Seg::Br(_) => {
                    new_text.push('\n');
                    i += 1;
                    continue;
                }
                Seg::Fld(f) => {
                    new_text.push_str(self.fld_text(f));
                    i += 1;
                    continue;
                }
                Seg::T { .. } => {}
            }
            let mut nodes = Vec::new();
            while let Some(Seg::T { run, t }) = segs.get(i) {
                nodes.push((*run, *t));
                i += 1;
            }
            let texts: Vec<String> = nodes.iter().map(|&(_, t)| self.doc.text(t)).collect();
            let joined = texts.concat();
            let mut bounds = vec![0usize];
            for t in &texts {
                bounds.push(bounds.last().copied().unwrap_or(0) + t.len());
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
            for (k, &(run, t)) in nodes.iter().enumerate() {
                if news[k] != texts[k] {
                    // A run without text is not valid, so an emptied run goes.
                    let patch = if news[k].is_empty() {
                        Patch::remove(self.doc.node(run), op)
                    } else {
                        Patch::replace(self.doc.node(t), self.t_xml(t, &news[k]), op)
                    };
                    patches.push(patch);
                }
            }
            new_text.push_str(&news.concat());
        }
        (count, patches, new_text)
    }

    /// The innermost paragraph whose bytes contain offset `at`.
    fn para_at(&self, at: usize) -> Option<usize> {
        let mut cur = Some(self.doc.nodes.partition_point(|n| n.start <= at).checked_sub(1)?);
        while let Some(n) = cur {
            let node = self.doc.node(n);
            if node.local() == "p" && at < node.end {
                return Some(n);
            }
            cur = node.parent;
        }
        None
    }

    fn check_delete_shape(&self, sh: usize, label: &str) -> Result<()> {
        let s = &self.shapes[sh];
        if self.is_notes {
            bail!("{label} is part of the notes page; use replace to change the notes");
        }
        if s.kind != Kind::Text {
            bail!("{label} is {}; filecrew only deletes text shapes and text boxes", s.kind.noun());
        }
        if self.animation(sh) != Anim::None {
            bail!("{label} is animated (the slide's timeline refers to it); deleting it would break the animation");
        }
        if self.connected(sh) {
            bail!("{label} has a connector attached; deleting it would leave the connector dangling");
        }
        if s.parent.is_some_and(|g| self.shapes[g].kids.len() <= 1) {
            bail!("{label} is the only shape in its group; deleting it would leave an empty group");
        }
        Ok(())
    }
}

/// `<a:endParaRPr .../>` ↔ `<a:rPr .../>`: the same element under another name.
fn retag(raw: &str, from: &str, to: &str) -> String {
    let mut s = raw.replacen(&format!("<{from}"), &format!("<{to}"), 1);
    let close = format!("</{from}>");
    if let Some(i) = s.rfind(&close) {
        s.replace_range(i.., &format!("</{to}>"));
    }
    s
}

/// Byte lengths of the common prefix and suffix of `a` and `b` (char-aligned, non-overlapping).
fn affixes(a: &str, b: &str) -> (usize, usize) {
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

// ---------- deck ----------

struct Slide<'a> {
    view: View<'a>,
    notes: Option<View<'a>>,
    hidden: bool,
}

/// `(slide index, is the notes page)`: which XML part a patch belongs to.
type Key = (usize, bool);

struct Deck<'a> {
    raws: &'a [Raw],
    slides: Vec<Slide<'a>>,
}

enum What {
    Slide,
    /// A shape of the part's view (for notes: the notes body).
    Shape(usize),
    Cell {
        tc: usize,
    },
    Para {
        node: usize,
        /// The `txBody` holding it.
        body: usize,
        /// The shape that owns the text (a table's frame, for a cell).
        owner: usize,
    },
}

struct Target {
    slide: usize,
    notes: bool,
    what: What,
    /// The ref as `see` and the reply print it.
    label: String,
}

const REF_HELP: &str = "use sl2, sl2.sh3, sl2.sh3.p1, sl2.sh5.sh1, sl3.sh2.r2.c3 or sl2.notes";

impl<'a> Deck<'a> {
    fn new(raws: &'a [Raw]) -> Result<Deck<'a>> {
        let mut slides = Vec::new();
        for (i, r) in raws.iter().enumerate() {
            let view = View::new(&r.bytes).with_context(|| format!("slide {} ({})", i + 1, r.path))?;
            let notes = match &r.notes {
                Some(b) => Some(View::new(b).with_context(|| format!("notes of slide {}", i + 1))?),
                None => None,
            };
            let hidden = matches!(view.doc.node(view.doc.root).attr("show"), Some("0" | "false"));
            slides.push(Slide { view, notes, hidden });
        }
        Ok(Deck { raws, slides })
    }

    fn view(&self, slide: usize, notes: bool) -> &View<'a> {
        let s = &self.slides[slide];
        if notes { s.notes.as_ref().unwrap_or(&s.view) } else { &s.view }
    }

    fn src(&self, key: Key) -> &[u8] {
        let r = &self.raws[key.0];
        match (&r.notes, key.1) {
            (Some(n), true) => n,
            _ => &r.bytes,
        }
    }

    fn part_path(&self, key: Key) -> String {
        let r = &self.raws[key.0];
        match (&r.notes_path, key.1) {
            (Some(p), true) => p.clone(),
            _ => r.path.clone(),
        }
    }

    fn resolve(&self, r: &str) -> Result<Target> {
        let l = r.trim().to_ascii_lowercase();
        let toks: Vec<&str> = l.split('.').collect();
        let head = toks[0];
        if head.starts_with("layout") || head.starts_with("master") || head.starts_with("slidelayout") {
            bail!("slide masters and layouts can't be read or edited; refs address slides ({REF_HELP})");
        }
        let Some(n) = num(head, "sl") else { bail!("bad ref '{r}': {REF_HELP}") };
        if n == 0 || n > self.slides.len() {
            bail!("no {head} (deck has {})", plural(self.slides.len(), "slide"));
        }
        let si = n - 1;
        let slide = &self.slides[si];
        let mk = |notes: bool, what: What| Target { slide: si, notes, what, label: l.clone() };
        let mut i = 1;
        let mut cur: Option<usize> = None;
        let mut notes = false;
        let view = if toks.get(1) == Some(&"notes") {
            let v = slide
                .notes
                .as_ref()
                .with_context(|| format!("{head} has no speaker notes (filecrew can't create a notes page)"))?;
            cur = Some(v.body.with_context(|| format!("{head}'s notes page has no notes placeholder"))?);
            notes = true;
            i = 2;
            v
        } else {
            &slide.view
        };
        if !notes {
            while let Some(k) = toks.get(i).and_then(|t| num(t, "sh")) {
                let list: &[usize] = match cur {
                    None => &view.top,
                    Some(c) if view.shapes[c].kind == Kind::Group => &view.shapes[c].kids,
                    Some(c) => bail!("{} is {}, not a group", view.shapes[c].label, view.shapes[c].kind.noun()),
                };
                if k == 0 || k > list.len() {
                    let at = cur.map(|c| view.shapes[c].label.clone()).unwrap_or_else(|| head.to_string());
                    bail!("no sh{k} in {at} (it has {})", plural(list.len(), "shape"));
                }
                cur = Some(list[k - 1]);
                i += 1;
            }
        }
        let Some(sh) = cur else {
            if toks.len() > 1 {
                bail!("bad ref '{r}': {REF_HELP}");
            }
            return Ok(mk(false, What::Slide));
        };
        let rest = &toks[i..];
        if rest.is_empty() {
            return Ok(mk(notes, What::Shape(sh)));
        }
        // Errors name the full ref (sl2.sh2, sl2.notes), not the slide-relative label.
        let label = if notes { format!("{head}.notes") } else { format!("{head}.{}", view.shapes[sh].label) };
        let kind = view.shapes[sh].kind;
        if let Some(&[pt]) = Some(rest).filter(|r| r.len() == 1) {
            let Some(k) = num(pt, "p") else { bail!("bad ref '{r}': {REF_HELP}") };
            let body = view
                .body_of(sh)
                .with_context(|| format!("{label} is {}; it has no paragraphs", kind.noun()))?;
            let paras = view.paras(body);
            if k == 0 || k > paras.len() {
                bail!("no {pt} in {label} (it has {})", plural(paras.len(), "paragraph"));
            }
            return Ok(mk(notes, What::Para { node: paras[k - 1], body, owner: sh }));
        }
        // Table cell: r2.c3 or r2.c3.p1
        if kind != Kind::Table {
            bail!("bad ref '{r}': {label} is {}, not a table", kind.noun());
        }
        let rows = view.table_rows(sh);
        let ri = rest.first().and_then(|t| num(t, "r")).with_context(|| format!("bad ref '{r}': expected r<N> after {label}"))?;
        if ri == 0 || ri > rows.len() {
            bail!("no r{ri} in {label} ({})", plural(rows.len(), "row"));
        }
        let cells = view.cells(rows[ri - 1]);
        let ci = rest.get(1).and_then(|t| num(t, "c")).with_context(|| format!("bad ref '{r}': expected c<N> after r{ri}"))?;
        if ci == 0 || ci > cells.len() {
            bail!("no c{ci} in {label}.r{ri} (the row has {})", plural(cells.len(), "cell"));
        }
        let tc = cells[ci - 1];
        match rest.get(2) {
            None if rest.len() == 2 => Ok(mk(notes, What::Cell { tc })),
            Some(pt) if rest.len() == 3 => {
                let paras = view.cell_paras(tc);
                let k = num(pt, "p").with_context(|| format!("bad ref '{r}': expected p<N> after c{ci}"))?;
                if k == 0 || k > paras.len() {
                    bail!("no {pt} in {label}.r{ri}.c{ci} (it has {})", plural(paras.len(), "paragraph"));
                }
                let body = view.doc.child(tc, "txBody").context("cell has no text")?;
                Ok(mk(notes, What::Para { node: paras[k - 1], body, owner: sh }))
            }
            _ => bail!("bad ref '{r}': {REF_HELP}"),
        }
    }

    // ---------- see ----------

    fn see(&self, name: &str, opts: &SeeOpts) -> Result<String> {
        let limit = if opts.full { usize::MAX } else { opts.budget };
        let mut out = Lines::new(limit);
        let n = self.slides.len();
        let mut range = 0..n;
        let mut ranged = false;
        if let Some(f) = &opts.focus {
            match self.slide_range(f)? {
                Some(rg) => {
                    range = rg;
                    ranged = true;
                }
                None => {
                    self.see_focus(f, &mut out)?;
                    return Ok(out.finish(name));
                }
            }
        }
        if !ranged {
            out.force(&format!("{name} pptx {}", plural(n, "slide")));
        }
        for si in range.clone() {
            self.slide_lines(si, Some(range.end), &mut out);
        }
        Ok(out.finish(name))
    }

    /// `sl3:sl8` → slides 3 through 8.
    fn slide_range(&self, f: &str) -> Result<Option<Range<usize>>> {
        let l = f.trim().to_ascii_lowercase();
        let Some((a, b)) = l.split_once(':') else { return Ok(None) };
        let (Some(a), Some(b)) = (num(a, "sl"), num(b, "sl")) else {
            bail!("bad range '{f}': use sl3:sl8");
        };
        let n = self.slides.len();
        if a == 0 || b < a || b > n {
            bail!("bad range '{f}' ({})", plural(n, "slide"));
        }
        Ok(Some(a - 1..b))
    }

    fn slide_lines(&self, si: usize, end: Option<usize>, out: &mut Lines) {
        let s = &self.slides[si];
        let h = Hint { slide: si + 1, end };
        let mut line = format!("sl{}", si + 1);
        if s.hidden {
            line.push_str(" hidden");
        }
        if let Some(t) = s.view.title() {
            line.push(' ');
            line.push_str(&q(&t, 80));
        }
        out.push(&line, Some(&h.r("")));
        for &sh in &s.view.top {
            shape_lines(&s.view, sh, 1, &h, out);
        }
        if let Some(nv) = &s.notes {
            if let Some(b) = nv.body {
                text_lines(nv, "  notes".into(), &nv.shape_paras(b), 1, "notes", &h, out);
            }
        }
    }

    fn see_focus(&self, f: &str, out: &mut Lines) -> Result<()> {
        let t = self.resolve(f)?;
        let v = self.view(t.slide, t.notes);
        let h = Hint { slide: t.slide + 1, end: None };
        match t.what {
            What::Slide => self.slide_lines(t.slide, None, out),
            What::Para { node, .. } => focus_para(v, node, "", out),
            What::Cell { tc } => {
                for p in v.cell_paras(tc) {
                    focus_para(v, p, "", out);
                }
            }
            What::Shape(sh) => {
                let s = &v.shapes[sh];
                let label = if t.notes { "notes".to_string() } else { s.label.clone() };
                match s.kind {
                    Kind::Text => {
                        out.force(&if t.notes { label } else { format!("{label} {}", v.kind_word(sh)) });
                        for p in v.shape_paras(sh) {
                            focus_para(v, p, "  ", out);
                        }
                    }
                    Kind::Table => {
                        let rows = v.table_rows(sh);
                        out.force(&format!("{label} table {}", plural(rows.len(), "row")));
                        for (ri, &tr) in rows.iter().enumerate() {
                            let cells: Vec<String> =
                                v.cells(tr).iter().map(|&tc| cell(&v.cell_text(tc), 200)).collect();
                            out.push(&format!("  r{} {}", ri + 1, cells.join("|")), None);
                        }
                    }
                    Kind::Group => {
                        out.force(&format!("{label} {}", v.kind_word(sh)));
                        for &k in &s.kids {
                            shape_lines(v, k, 1, &h, out);
                        }
                    }
                    _ => {
                        let mut line = format!("{label} {}", v.kind_word(sh));
                        if let Some(d) = v.cnv(sh).and_then(|n| n.attr("descr")).filter(|d| !d.is_empty()) {
                            line.push(' ');
                            line.push_str(&q(d, 200));
                        }
                        if let Some(name) = v.cnv(sh).and_then(|n| n.attr("name")).filter(|d| !d.is_empty()) {
                            line.push_str(&format!(" name={}", q(name, 60)));
                        }
                        if let Some((w, hh)) = v.size(sh) {
                            line.push_str(&format!(" {w:.2}x{hh:.2}in"));
                        }
                        if matches!(s.kind, Kind::Chart | Kind::SmartArt | Kind::Ole) {
                            line.push_str(" (read-only)");
                        }
                        out.force(&line);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Which ref a line carries for the "see FILE <ref>" hint of [`Lines::finish`].
struct Hint {
    /// 1-based.
    slide: usize,
    /// Overview and ranges hint at "this slide through the last one shown";
    /// a single slide hints at the exact shape or paragraph.
    end: Option<usize>,
}

impl Hint {
    fn r(&self, label: &str) -> String {
        match self.end {
            Some(e) if e > self.slide => format!("sl{}:sl{e}", self.slide),
            Some(_) => format!("sl{}", self.slide),
            None if label.is_empty() => format!("sl{}", self.slide),
            None => format!("sl{}.{label}", self.slide),
        }
    }
}

fn shape_lines(v: &View, sh: usize, depth: usize, h: &Hint, out: &mut Lines) {
    let s = &v.shapes[sh];
    let ind = "  ".repeat(depth);
    let head = format!("{ind}{} {}", s.label, v.kind_word(sh));
    let r = h.r(&s.label);
    match s.kind {
        Kind::Text => text_lines(v, head, &v.shape_paras(sh), depth, &s.label, h, out),
        Kind::Table => {
            out.push(&head, Some(&r));
            for (ri, tr) in v.table_rows(sh).into_iter().enumerate() {
                let cells: Vec<String> = v.cells(tr).iter().map(|&tc| cell(&v.cell_text(tc), 24)).collect();
                out.push(&format!("{ind}  r{} {}", ri + 1, cells.join("|")), Some(&r));
            }
        }
        Kind::Group => {
            out.push(&head, Some(&r));
            for &k in &s.kids {
                shape_lines(v, k, depth + 1, h, out);
            }
        }
        Kind::Pic | Kind::Chart | Kind::SmartArt | Kind::Ole | Kind::Frame => {
            let alt = v.alt_or_name(sh);
            out.push(&if alt.is_empty() { head } else { format!("{head} {alt}") }, Some(&r));
        }
        Kind::Cxn | Kind::Other => {
            out.push(&head, Some(&r));
        }
    }
}

/// A text shape: one line when it has a single paragraph, else the shape line
/// and a `p1 …` line per paragraph.
fn text_lines(v: &View, head: String, paras: &[usize], depth: usize, shape_label: &str, h: &Hint, out: &mut Lines) {
    let texts: Vec<String> = paras.iter().map(|&p| v.text_of(p)).collect();
    let r = h.r(shape_label);
    let describe = |p: usize, text: &str, mut line: String| {
        let tag = v.para_tag(p);
        if !tag.is_empty() {
            line.push(' ');
            line.push_str(&tag);
        }
        if !text.trim().is_empty() {
            line.push(' ');
            line.push_str(&q(text, 80));
        }
        line
    };
    if paras.len() <= 1 {
        let line = match paras.first() {
            Some(&p) => describe(p, &texts[0], head),
            None => head,
        };
        out.push(&line, Some(&r));
        return;
    }
    out.push(&head, Some(&r));
    if texts.iter().all(|t| t.trim().is_empty()) {
        return;
    }
    let ind = "  ".repeat(depth + 1);
    for (i, &p) in paras.iter().enumerate() {
        let pr = v.plabels.get(&p).map(|l| h.r(l)).unwrap_or_else(|| r.clone());
        out.push(&describe(p, &texts[i], format!("{ind}p{}", i + 1)), Some(&pr));
    }
}

/// One paragraph in full, plus its runs when the formatting varies.
fn focus_para(v: &View, p: usize, indent: &str, out: &mut Lines) {
    let short = v.plabels.get(&p).and_then(|l| l.rsplit('.').next()).unwrap_or("p");
    let mut line = format!("{indent}{short}");
    let tag = v.para_tag(p);
    if !tag.is_empty() {
        line.push(' ');
        line.push_str(&tag);
    }
    line.push(' ');
    line.push_str(&q(&v.text_of(p), 2000));
    out.force(&line);
    let mut any_flags = false;
    let parts: Vec<String> = v
        .segs(p)
        .iter()
        .map(|seg| {
            let (text, holder) = match *seg {
                Seg::T { run, t } => (q(&v.doc.text(t), 60), Some(run)),
                Seg::Fld(f) => (v.fld_text(f).to_string(), Some(f)),
                Seg::Br(_) => ("‹br›".to_string(), None),
            };
            let flags = holder.map(|h| v.run_flags(h)).unwrap_or_default();
            any_flags |= !flags.is_empty();
            if flags.is_empty() { text } else { format!("{text}[{flags}]") }
        })
        .collect();
    if parts.len() > 1 || any_flags {
        out.push(&format!("{indent}  runs {}", parts.join(" ")), None);
    }
}

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let raws = load(pkg)?;
    Deck::new(&raws)?.see(name, opts)
}

// ---------- edits ----------

/// Add `ps` to the part's patches; the index of the first one, if any.
fn add(map: &mut BTreeMap<Key, Vec<Patch>>, key: Key, ps: Vec<Patch>) -> Option<usize> {
    let v = map.entry(key).or_default();
    let first = (!ps.is_empty()).then_some(v.len());
    v.extend(ps);
    first
}

/// Text from a `do` script: line endings normalised to `\n`.
fn clean(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let raws = load(pkg)?;
    let deck = Deck::new(&raws)?;
    let mut patches: BTreeMap<Key, Vec<Patch>> = BTreeMap::new();
    let mut lines: Vec<String> = Vec::new();
    // (line index, part, patch index, quoted text) for inserts, whose ref is known only after applying.
    let mut inserted: Vec<(usize, Key, usize, String)> = Vec::new();
    // (line index, part, first patch index, ref) for replace/sub lines on one
    // paragraph. Ops can stack on a paragraph, so these lines are rewritten
    // after applying to show its final text, once per paragraph.
    let mut texted: Vec<(usize, Key, usize, String)> = Vec::new();
    // Refs after which later refs moved.
    let mut shifted: Vec<String> = Vec::new();

    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        match op.verb.as_str() {
            "replace" | "set" => {
                op.expect_args(2, "replace <ref> 'text'").with_context(ctx)?;
                let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                let v = deck.view(t.slide, t.notes);
                let key = (t.slide, t.notes);
                let text = clean(&op.args[1].text);
                let label = t.label.clone();
                // A single paragraph's line is rewritten to its final text after applying.
                let mut one_para = false;
                let ps = match t.what {
                    What::Para { node, .. } => {
                        if v.covered(node) {
                            bail!("{}: {label} is covered by a merged cell; edit the cell that spans it", ctx());
                        }
                        one_para = true;
                        v.replace_para(node, &text, &label, i).with_context(ctx)?
                    }
                    What::Cell { tc } => {
                        if v.covered(tc) {
                            bail!("{}: {label} is covered by a merged cell; edit the cell that spans it", ctx());
                        }
                        let body = v.doc.child(tc, "txBody").with_context(|| format!("{label} has no text")).with_context(ctx)?;
                        v.replace_body(body, &text, &label, i).with_context(ctx)?
                    }
                    What::Shape(sh) => {
                        let s = &v.shapes[sh];
                        match s.kind {
                            Kind::Text => {}
                            Kind::Table => bail!("{}: set a cell instead, e.g. {label}.r1.c1", ctx()),
                            Kind::Group => bail!("{}: {label} is a group; edit a shape inside it, e.g. {label}.sh1", ctx()),
                            k => bail!("{}: {label} is {}; filecrew edits text only", ctx(), k.noun()),
                        }
                        let body = v
                            .body_of(sh)
                            .with_context(|| format!("{label} has no text body; filecrew can't add one"))
                            .with_context(ctx)?;
                        if v.animation(sh) == Anim::Text && text.split('\n').count() != v.paras(body).len() {
                            bail!("{}: {label} animates its paragraphs one by one; keep the paragraph count (or edit in PowerPoint)", ctx());
                        }
                        v.replace_body(body, &text, &label, i).with_context(ctx)?
                    }
                    What::Slide => bail!(
                        "{}: {label} is a slide; replace a shape or paragraph in it, e.g. {label}.sh1",
                        ctx()
                    ),
                };
                if let Some(pi) = add(&mut patches, key, ps).filter(|_| one_para) {
                    texted.push((lines.len(), key, pi, label.clone()));
                }
                lines.push(format!("~ {label} {}", q(&text, 60)));
            }
            "sub" => {
                op.expect_args(3, "sub <ref|*> 'old' 'new'").with_context(ctx)?;
                let old = clean(&op.args[1].text);
                let new = clean(&op.args[2].text);
                if old.is_empty() {
                    bail!("{}: 'old' text is empty", ctx());
                }
                check_text(&new).with_context(ctx)?;
                if new.contains('\n') {
                    bail!("{}: sub can't insert a line break; use replace", ctx());
                }
                // (part, paragraph)
                let mut targets: Vec<(Key, usize)> = Vec::new();
                if op.args[0].text == "*" {
                    for si in 0..deck.slides.len() {
                        targets.extend(deck.slides[si].view.all_paras().into_iter().map(|p| ((si, false), p)));
                    }
                } else {
                    let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                    let v = deck.view(t.slide, t.notes);
                    let key = (t.slide, t.notes);
                    let paras = match t.what {
                        What::Slide => v.all_paras(),
                        What::Shape(sh) => {
                            if !matches!(v.shapes[sh].kind, Kind::Text | Kind::Table | Kind::Group) {
                                bail!("{}: {} is {}; it has no text", ctx(), t.label, v.shapes[sh].kind.noun());
                            }
                            v.shape_paras(sh)
                        }
                        What::Cell { tc } => v.cell_paras(tc),
                        What::Para { node, .. } => vec![node],
                    };
                    targets.extend(paras.into_iter().map(|p| (key, p)));
                }
                let mut total = 0;
                for (key, p) in targets {
                    let v = deck.view(key.0, key.1);
                    if v.covered(p) {
                        continue;
                    }
                    let (n, ps, new_text) = v.sub_para(p, &old, &new, i);
                    if n == 0 {
                        continue;
                    }
                    total += n;
                    let label = format!("sl{}.{}", key.0 + 1, v.plabels.get(&p).map(String::as_str).unwrap_or("?"));
                    let pi = add(&mut patches, key, ps);
                    if let Some(pi) = pi {
                        texted.push((lines.len(), key, pi, label.clone()));
                    }
                    lines.push(format!("~ {label} {}", q(&new_text, 60)));
                }
                if total == 0 {
                    let hint = if old.contains('‹') {
                        "; a field (shown as ‹#›) can't be matched or edited"
                    } else {
                        " (a match can't span a line break or a field)"
                    };
                    bail!("{}: no match for {}{hint}", ctx(), q(&old, 40));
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
                let t = deck.resolve(&args[0].text).with_context(ctx)?;
                let v = deck.view(t.slide, t.notes);
                let key = (t.slide, t.notes);
                let What::Para { node, body, owner } = t.what else {
                    bail!("{}: insert goes before or after a paragraph, e.g. insert sl{}.sh2.p1 'text'", ctx(), t.slide + 1);
                };
                if v.covered(node) {
                    bail!("{}: {} is covered by a merged cell; edit the cell that spans it", ctx(), t.label);
                }
                if v.animation(owner) == Anim::Text {
                    bail!("{}: {} animates its paragraphs one by one; adding one would shift the animation", ctx(), t.label);
                }
                let text = clean(&args[1].text);
                check_text(&text).with_context(ctx)?;
                let n = v.doc.node(node);
                let at = if before { n.start } else { n.end };
                for line in text.split('\n') {
                    let pi = add(&mut patches, key, vec![Patch::insert(at, v.new_para_xml(node, line), i)]);
                    inserted.push((lines.len(), key, pi.unwrap_or(0), q(line, 60)));
                    lines.push(String::new());
                }
                let last = v.paras(body).last().copied() == Some(node);
                if before || !last {
                    shifted.push(t.label.clone());
                }
            }
            "delete" => {
                op.expect_args(1, "delete <ref>").with_context(ctx)?;
                let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                let v = deck.view(t.slide, t.notes);
                let key = (t.slide, t.notes);
                let label = t.label.clone();
                match t.what {
                    What::Para { node, body, owner } => {
                        if v.covered(node) {
                            bail!("{}: {label} is covered by a merged cell; edit the cell that spans it", ctx());
                        }
                        let paras = v.paras(body);
                        if paras.len() <= 1 {
                            bail!("{}: {label} is the only paragraph in its text; PowerPoint needs one. Use replace {label} '' to empty it", ctx());
                        }
                        if v.animation(owner) == Anim::Text {
                            bail!("{}: {label} belongs to text that animates paragraph by paragraph; deleting one would break the animation", ctx());
                        }
                        add(&mut patches, key, vec![Patch::remove(v.doc.node(node), i)]);
                        if paras.last() != Some(&node) {
                            shifted.push(label.clone());
                        }
                    }
                    What::Shape(sh) => {
                        v.check_delete_shape(sh, &label).with_context(ctx)?;
                        add(&mut patches, key, vec![Patch::remove(v.doc.node(v.shapes[sh].node), i)]);
                        let siblings = match v.shapes[sh].parent {
                            Some(g) => &v.shapes[g].kids,
                            None => &v.top,
                        };
                        if siblings.last() != Some(&sh) {
                            shifted.push(label.clone());
                        }
                    }
                    What::Cell { .. } => bail!("{}: a cell can't be deleted; use replace {label} '' to empty it", ctx()),
                    What::Slide => bail!(
                        "{}: slides can't be added, deleted, reordered or duplicated by filecrew; do that in PowerPoint",
                        ctx()
                    ),
                }
                lines.push(format!("- {label}"));
            }
            "style" => bail!("{}: style isn't supported for pptx (slides use layouts, not paragraph styles)", ctx()),
            "add" | "duplicate" | "move" | "reorder" | "copy" => bail!(
                "{}: slides can't be added, deleted, reordered or duplicated by filecrew; do that in PowerPoint",
                ctx()
            ),
            v => bail!("{}: unknown verb '{v}' for pptx; use replace, set, sub, insert, delete", ctx()),
        }
    }

    if patches.values().all(Vec::is_empty) {
        return Ok(Plan { lines, changes: Changes::default() });
    }
    let mut news: BTreeMap<Key, (Vec<u8>, Vec<usize>)> = BTreeMap::new();
    for (&key, ps) in &patches {
        if !ps.is_empty() {
            news.insert(key, crate::xml::apply_at(deck.src(key), ps)?);
        }
    }
    let mut afters: HashMap<Key, View> = HashMap::new();
    for (&key, (bytes, _)) in &news {
        let v = View::new(bytes).context("internal error: an edited slide doesn't parse")?;
        afters.insert(key, v);
    }
    for (line, key, pi, text) in inserted {
        let label = afters
            .get(&key)
            .zip(news.get(&key))
            .and_then(|(av, (_, at))| av.doc.node_at(*at.get(pi)?).and_then(|id| av.plabels.get(&id)))
            .map(|l| format!("sl{}.{l}", key.0 + 1))
            .unwrap_or_else(|| "?".into());
        lines[line] = format!("+ {label} {text}");
    }
    // Show each edited paragraph once, with its final text, under the ref the
    // first op used. A line whose edit left no trace keeps its own text.
    let mut shown = HashSet::new();
    let mut repeats = HashSet::new();
    for (line, key, pi, label) in texted {
        let Some((av, (_, at))) = afters.get(&key).zip(news.get(&key)) else { continue };
        let Some(p) = at.get(pi).and_then(|&o| av.para_at(o)) else { continue };
        if shown.insert((key, p)) {
            lines[line] = format!("~ {label} {}", q(&av.text_of(p), 60));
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
    let mut seen = HashSet::new();
    for label in shifted {
        if seen.insert(label.clone()) {
            lines.push(format!("· refs after {label} shifted"));
        }
    }
    let mut changes = Changes::default();
    for (key, (bytes, _)) in news {
        changes.replaced.insert(deck.part_path(key), bytes);
    }
    Ok(Plan { lines, changes })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;

    fn slide(shapes: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld {NS}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#
        )
        .into_bytes()
    }

    fn sp(id: u32, ph: &str, paras: &str) -> String {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="S{id}"/><p:cNvSpPr/><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paras}</p:txBody></p:sp>"#
        )
    }

    fn apply(src: &[u8], v: &View, ps: Vec<Patch>) -> String {
        let _ = v;
        String::from_utf8(crate::xml::apply(src, ps).unwrap()).unwrap()
    }

    #[test]
    fn affix_split_is_char_aligned() {
        assert_eq!(affixes("grew 12%", "grew 14%"), (6, 1));
        assert_eq!(affixes("abc", "abc"), (3, 0));
        assert_eq!(affixes("é1", "é2"), (2, 0));
    }

    #[test]
    fn retag_swaps_open_and_close_names() {
        assert_eq!(retag(r#"<a:endParaRPr lang="en"/>"#, "a:endParaRPr", "a:rPr"), r#"<a:rPr lang="en"/>"#);
        assert_eq!(
            retag("<a:rPr b=\"1\"><a:latin/></a:rPr>", "a:rPr", "a:endParaRPr"),
            "<a:endParaRPr b=\"1\"><a:latin/></a:endParaRPr>"
        );
    }

    #[test]
    fn labels_words_and_text() {
        let src = slide(&format!(
            "{}{}",
            sp(2, r#"<p:ph type="ctrTitle"/>"#, "<a:p><a:r><a:t>Hello</a:t></a:r><a:br/><a:r><a:t>there</a:t></a:r></a:p>"),
            sp(
                3,
                r#"<p:ph idx="1"/>"#,
                r#"<a:p><a:pPr lvl="1"/><a:r><a:t>x</a:t></a:r><a:fld id="{1}" type="slidenum"><a:t>2</a:t></a:fld></a:p><a:p><a:endParaRPr/></a:p>"#
            )
        ));
        let v = View::new(&src).unwrap();
        assert_eq!(v.top.len(), 2);
        assert_eq!(v.kind_word(0), "title");
        assert_eq!(v.kind_word(1), "body");
        assert_eq!(v.title().as_deref(), Some("Hello there"));
        let paras = v.shape_paras(1);
        assert_eq!(v.text_of(paras[0]), "x‹#›");
        assert_eq!(v.para_tag(paras[0]), "li2");
        assert_eq!(v.plabels[&paras[1]], "sh2.p2");
        assert!(v.has_field(paras[0]));
    }

    #[test]
    fn replace_in_an_empty_paragraph_takes_the_paragraph_mark_format() {
        let src = slide(&sp(2, "", r#"<a:p><a:pPr algn="ctr"/><a:endParaRPr lang="en-US" b="1"/></a:p>"#));
        let v = View::new(&src).unwrap();
        let p = v.shape_paras(0)[0];
        let ps = v.replace_para(p, "Hi <&>", "x", 0).unwrap();
        let out = apply(&src, &v, ps);
        assert!(
            out.contains(r#"<a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US" b="1"/><a:t>Hi &lt;&amp;&gt;</a:t></a:r><a:endParaRPr lang="en-US" b="1"/></a:p>"#),
            "{out}"
        );
        View::new(out.as_bytes()).unwrap();
    }

    #[test]
    fn replace_keeps_the_first_run_and_drops_the_rest() {
        let src = slide(&sp(
            2,
            "",
            r#"<a:p><a:r><a:rPr b="1"/><a:t>one </a:t></a:r><a:r><a:rPr i="1"/><a:t>two</a:t></a:r><a:endParaRPr/></a:p>"#,
        ));
        let v = View::new(&src).unwrap();
        let p = v.shape_paras(0)[0];
        let out = apply(&src, &v, v.replace_para(p, "a\nb", "x", 0).unwrap());
        assert!(
            out.contains(r#"<a:p><a:r><a:rPr b="1"/><a:t>a</a:t></a:r><a:br><a:rPr b="1"/></a:br><a:r><a:rPr b="1"/><a:t>b</a:t></a:r><a:endParaRPr/></a:p>"#),
            "{out}"
        );
        // Emptying keeps a paragraph mark.
        let out = apply(&src, &v, v.replace_para(p, "", "x", 0).unwrap());
        assert!(out.contains("<a:p><a:endParaRPr/></a:p>"), "{out}");
    }

    #[test]
    fn replace_refuses_a_field() {
        let src = slide(&sp(2, "", r#"<a:p><a:r><a:t>n </a:t></a:r><a:fld id="{1}" type="slidenum"><a:t>2</a:t></a:fld></a:p>"#));
        let v = View::new(&src).unwrap();
        let p = v.shape_paras(0)[0];
        let e = v.replace_para(p, "x", "sl1.sh1.p1", 0).unwrap_err().to_string();
        assert!(e.contains("holds a field"), "{e}");
    }

    #[test]
    fn sub_removes_an_emptied_run_not_just_its_text() {
        let src = slide(&sp(2, "", r#"<a:p><a:r><a:t>keep </a:t></a:r><a:r><a:rPr b="1"/><a:t>gone</a:t></a:r></a:p>"#));
        let v = View::new(&src).unwrap();
        let p = v.shape_paras(0)[0];
        let (n, ps, text) = v.sub_para(p, "gone", "", 0);
        assert_eq!((n, text.as_str()), (1, "keep "));
        let out = apply(&src, &v, ps);
        assert!(out.contains("<a:p><a:r><a:t>keep </a:t></a:r></a:p>"), "{out}");
    }

    #[test]
    fn sub_cannot_cross_a_field_or_break() {
        let src = slide(&sp(
            2,
            "",
            r#"<a:p><a:r><a:t>ab</a:t></a:r><a:fld id="{1}" type="slidenum"><a:t>2</a:t></a:fld><a:r><a:t>cd</a:t></a:r></a:p>"#,
        ));
        let v = View::new(&src).unwrap();
        let p = v.shape_paras(0)[0];
        assert_eq!(v.sub_para(p, "bc", "x", 0).0, 0);
        assert_eq!(v.sub_para(p, "ab", "x", 0).0, 1);
    }
}
