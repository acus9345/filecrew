//! OpenDocument presentations (.odp): read slides as refs, edit text in place.
//!
//! The refs are the pptx ones: `sl2` (a `draw:page`, in presentation order),
//! `sl2.sh3` (a shape of the page: `draw:frame`, `draw:custom-shape`,
//! `draw:g` ... in document order), `sl2.sh5.sh1` (a shape inside a group),
//! `sl2.sh3.p2` (a paragraph, lists flattened), `sl3.sh2.r2.c3` and
//! `sl3.sh2.r2.c3.p1` (a cell of the `table:table` inside a frame) and
//! `sl2.notes`, `sl2.notes.p1` (the `presentation:notes` body). Edits splice
//! `content.xml`; every other part of the package is copied raw. Text is read
//! the ODF way by [`crate::odf::para`] (mixed content, `text:s`, tabs, line
//! breaks, fields).
//!
//! Only text is edited. Slides can't be added, removed or reordered, and
//! charts, objects, pictures, masters and layouts are read-only.

use crate::odf::{self, Leaf, LeafKind, Ns, Para, Styles, child, is, text_xml};
use crate::pkg::{Changes, Package};
use crate::script::Op;
use crate::text::{self, affixes};
use crate::xml::{Doc, Patch};
use crate::{Lines, Plan, SeeOpts, cell, check_text, num, plural, q};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

// ---------- shapes ----------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// A text box, placeholder or autoshape: something whose body can hold paragraphs.
    Text,
    Pic,
    Table,
    Chart,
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
            Kind::Ole => "an embedded object",
            Kind::Frame => "a frame",
            Kind::Group => "a group",
            Kind::Cxn => "a connector",
            Kind::Other => "an object",
        }
    }
}

struct Shape {
    node: usize,
    kind: Kind,
    slide: usize,
    /// Relative to the slide: `sh3`, or `sh5.sh1` inside a group; `notes` for the notes body.
    label: String,
    kids: Vec<usize>,
    parent: Option<usize>,
    /// A text shape: the element whose children are its paragraphs (the
    /// frame's `draw:text-box`, or the shape itself). A table: its `table:table`.
    inner: Option<usize>,
}

struct Slide {
    node: usize,
    top: Vec<usize>,
    /// The notes body: a shape of its own, not in `top`.
    notes: Option<usize>,
    hidden: bool,
    /// Ids the page's animations name (`smil:targetElement`, `draw:shape-id`).
    targets: HashSet<String>,
    /// Ids connectors on the page are glued to.
    glued: HashSet<String>,
}

/// How a shape is used by the slide's animations.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Anim {
    None,
    Shape,
    Text,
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

enum What {
    Slide,
    Shape(usize),
    Cell {
        tc: usize,
    },
    Para {
        node: usize,
        /// The element holding it: the shape's body, or the cell.
        body: usize,
        /// The shape that owns the text (a table's frame, for a cell).
        owner: usize,
    },
}

struct Target {
    slide: usize,
    what: What,
    /// The ref as `see` and the reply print it.
    label: String,
}

const REF_HELP: &str = "use sl2, sl2.sh3, sl2.sh3.p1, sl2.sh5.sh1, sl3.sh2.r2.c3 or sl2.notes";
const SLIDES_FIXED: &str = "slides can't be added, deleted, reordered or duplicated by filecrew; do that in Impress or PowerPoint";

/// The deck: `content.xml` with its slides and their shapes.
struct Deck<'a> {
    doc: Doc<'a>,
    ns: Ns,
    styles: Styles,
    slides: Vec<Slide>,
    /// Every shape of every slide (groups before their children), plus the notes bodies.
    shapes: Vec<Shape>,
    /// `table:table` node → its rows.
    grids: HashMap<usize, Vec<RowRun>>,
    /// Paragraph node → label relative to the slide (`sh2.p1`, `sh2.r2.c3.p1`, `notes.p1`).
    plabels: HashMap<usize, String>,
    /// Package paths (`Object 1`) that hold a chart.
    charts: HashSet<String>,
}

impl<'a> Deck<'a> {
    /// `full` loads styles; a light copy (to read an edited part back) needs
    /// only the structure and labels.
    fn new(src: &'a [u8], styles: Option<&[u8]>, charts: HashSet<String>, full: bool) -> Result<Deck<'a>> {
        let doc = Doc::parse(src)?;
        let ns = Ns::of(&doc);
        if !is(&doc, doc.root, &ns.office, "document-content") {
            bail!("content.xml is not an OpenDocument content part (<{}>)", doc.node(doc.root).name);
        }
        let body = child(&doc, doc.root, &ns.office, "body").context("document has no office:body")?;
        let pres = child(&doc, body, &ns.office, "presentation")
            .context("this file has no presentation body (office:presentation)")?;
        let styles = if full { Styles::load(&doc, &ns, styles)? } else { Styles::default() };
        let mut me = Deck {
            doc,
            ns,
            styles,
            slides: Vec::new(),
            shapes: Vec::new(),
            grids: HashMap::new(),
            plabels: HashMap::new(),
            charts,
        };
        let pages: Vec<usize> = me.doc.children(pres).filter(|&c| is(&me.doc, c, &me.ns.draw, "page")).collect();
        for page in pages {
            me.load_slide(page);
        }
        me.index();
        Ok(me)
    }

    fn load_slide(&mut self, page: usize) {
        let si = self.slides.len();
        let mut glued = HashSet::new();
        let top = self.collect(page, "", None, si, &mut glued);
        let mut targets = HashSet::new();
        let mut notes = None;
        let kids: Vec<usize> = self.doc.children(page).collect();
        for c in kids {
            if is(&self.doc, c, &self.ns.presentation, "notes") {
                notes = self.notes_body(c, si);
            } else if self.shape_kind(c).is_none() {
                // Animations (`anim:par`) and the old `presentation:animations`.
                for d in std::iter::once(c).chain(self.doc.descendants(c)) {
                    let n = self.doc.node(d);
                    for a in ["targetElement", "shape-id"] {
                        if let Some(v) = n.attr(a) {
                            targets.insert(v.to_string());
                        }
                    }
                }
            }
        }
        let hidden = self.page_hidden(page);
        self.slides.push(Slide { node: page, top, notes, hidden, targets, glued });
    }

    fn page_hidden(&self, page: usize) -> bool {
        let n = self.doc.node(page);
        if let Some(v) = n.attr_exact(&format!("{}visibility", self.ns.presentation)) {
            return v == "hidden";
        }
        let Some(name) = n.attr_exact(&format!("{}style-name", self.ns.draw)) else { return false };
        self.styles.chain("drawing-page", name).iter().find_map(|d| d.visibility.as_deref()) == Some("hidden")
    }

    /// The frame of a `presentation:notes` that holds the notes text.
    fn notes_body(&mut self, notes: usize, slide: usize) -> Option<usize> {
        let frame = self.doc.children(notes).find(|&c| {
            is(&self.doc, c, &self.ns.draw, "frame")
                && self.doc.node(c).attr_exact(&format!("{}class", self.ns.presentation)) == Some("notes")
                && child(&self.doc, c, &self.ns.draw, "text-box").is_some()
        })?;
        let inner = child(&self.doc, frame, &self.ns.draw, "text-box");
        let id = self.shapes.len();
        self.shapes.push(Shape { node: frame, kind: Kind::Text, slide, label: "notes".into(), kids: Vec::new(), parent: None, inner });
        Some(id)
    }

    fn shape_kind(&self, c: usize) -> Option<Kind> {
        let n = self.doc.node(c);
        if let Some(local) = n.name.strip_prefix(self.ns.draw.as_str()) {
            return match local {
                "frame" => Some(self.frame_kind(c)),
                "g" => Some(Kind::Group),
                "custom-shape" | "rect" | "ellipse" | "circle" | "polygon" | "polyline" | "path" | "regular-polygon"
                | "caption" => Some(Kind::Text),
                "line" | "connector" => Some(Kind::Cxn),
                "control" | "a" | "measure" => Some(Kind::Other),
                _ => None,
            };
        }
        (n.local() == "scene" && n.name.starts_with("dr3d:")).then_some(Kind::Other)
    }

    fn frame_kind(&self, f: usize) -> Kind {
        let (d, t) = (&self.ns.draw, &self.ns.table);
        if child(&self.doc, f, t, "table").is_some() {
            return Kind::Table;
        }
        if child(&self.doc, f, d, "text-box").is_some() {
            return Kind::Text;
        }
        if let Some(o) = child(&self.doc, f, d, "object") {
            let href = self.doc.node(o).attr("href").unwrap_or("");
            return if self.charts.contains(href.trim_start_matches("./").trim_end_matches('/')) {
                Kind::Chart
            } else {
                Kind::Ole
            };
        }
        if child(&self.doc, f, d, "object-ole").is_some() {
            return Kind::Ole;
        }
        if child(&self.doc, f, d, "image").is_some() {
            return Kind::Pic;
        }
        Kind::Frame
    }

    fn collect(&mut self, parent: usize, prefix: &str, group: Option<usize>, slide: usize, glued: &mut HashSet<String>) -> Vec<usize> {
        let kids: Vec<usize> = self.doc.children(parent).collect();
        let mut ids = Vec::new();
        for c in kids {
            let Some(kind) = self.shape_kind(c) else { continue };
            let label = format!("{prefix}sh{}", ids.len() + 1);
            let id = self.shapes.len();
            let inner = match kind {
                Kind::Text if is(&self.doc, c, &self.ns.draw, "frame") => child(&self.doc, c, &self.ns.draw, "text-box"),
                Kind::Text => Some(c),
                Kind::Table => child(&self.doc, c, &self.ns.table, "table"),
                _ => None,
            };
            self.shapes.push(Shape { node: c, kind, slide, label: label.clone(), kids: Vec::new(), parent: group, inner });
            match kind {
                Kind::Group => {
                    let kids = self.collect(c, &format!("{label}."), Some(id), slide, glued);
                    self.shapes[id].kids = kids;
                }
                Kind::Table => {
                    if let Some(t) = inner {
                        let g = self.runs(t);
                        self.grids.insert(t, g);
                    }
                }
                Kind::Cxn => {
                    for a in ["start-shape", "end-shape"] {
                        if let Some(v) = self.doc.node(c).attr(a) {
                            glued.insert(v.to_string());
                        }
                    }
                }
                _ => {}
            }
            ids.push(id);
        }
        ids
    }

    fn index(&mut self) {
        let mut labels = HashMap::new();
        for s in &self.shapes {
            match (s.kind, s.inner) {
                (Kind::Text, Some(b)) => {
                    for (i, p) in self.paras_in(b).into_iter().enumerate() {
                        labels.insert(p, format!("{}.p{}", s.label, i + 1));
                    }
                }
                (Kind::Table, Some(t)) => {
                    for row in self.grid(t) {
                        for cr in &row.cells {
                            for (pi, p) in self.paras_in(cr.node).into_iter().enumerate() {
                                // A repeated row or cell is labelled by its first copy.
                                labels.entry(p).or_insert_with(|| format!("{}.r{}.c{}.p{}", s.label, row.first, cr.first, pi + 1));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.plabels = labels;
    }

    // ----- tables -----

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

    fn is_covered(&self, tc: usize) -> bool {
        is(&self.doc, tc, &self.ns.table, "covered-table-cell")
    }

    /// The rows of a table as runs of elements, with their counts summed into
    /// row and column numbers. Nothing is expanded.
    fn runs(&self, tbl: usize) -> Vec<RowRun> {
        fn go(me: &Deck, id: usize, next: &mut usize, out: &mut Vec<RowRun>) {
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
        self.grids.get(&tbl).map_or(&[], Vec::as_slice)
    }

    fn n_rows(&self, tbl: usize) -> usize {
        self.grid(tbl).last().map_or(0, RowRun::last)
    }

    fn n_cols(&self, tbl: usize) -> usize {
        self.grid(tbl).iter().map(|r| r.cells.last().map_or(0, |c| c.first + c.n - 1)).max().unwrap_or(0)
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

    /// The lines of a table's rows: `  r2 a|b|c`. A run of identical rows is
    /// printed [`MAX_SHOWN_ROWS`] times and then summarised.
    fn table_rows(&self, tbl: usize, width: usize, ind: &str, mut push: impl FnMut(&str)) {
        for row in self.grid(tbl) {
            let text = self.row_text(row, width);
            for i in 0..row.n.min(MAX_SHOWN_ROWS) {
                push(&format!("{ind}  r{} {text}", row.first + i));
            }
            if row.n > MAX_SHOWN_ROWS {
                push(&format!("{ind}  … r{}-r{} repeat the row above", row.first + MAX_SHOWN_ROWS, row.last()));
            }
        }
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

    /// True if paragraph `p` is in a cell that a merged neighbour covers.
    fn para_covered(&self, p: usize) -> bool {
        let mut cur = self.doc.node(p).parent;
        while let Some(n) = cur {
            if is(&self.doc, n, &self.ns.table, "table-cell") {
                return false;
            }
            if self.is_covered(n) {
                return true;
            }
            cur = self.doc.node(n).parent;
        }
        false
    }

    // ----- paragraphs -----

    fn is_para(&self, id: usize) -> bool {
        is(&self.doc, id, &self.ns.text, "p") || is(&self.doc, id, &self.ns.text, "h")
    }

    /// The paragraphs under `id` in document order, lists flattened.
    fn paras_in(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        self.walk_paras(id, &mut out);
        out
    }

    fn walk_paras(&self, id: usize, out: &mut Vec<usize>) {
        let t = &self.ns.text;
        for c in self.doc.children(id) {
            if self.is_para(c) {
                out.push(c);
            } else if is(&self.doc, c, t, "list") {
                for it in self.doc.children(c) {
                    if is(&self.doc, it, t, "list-item") || is(&self.doc, it, t, "list-header") {
                        self.walk_paras(it, out);
                    }
                }
            } else if is(&self.doc, c, t, "numbered-paragraph") || is(&self.doc, c, t, "section") {
                self.walk_paras(c, out);
            }
        }
    }

    /// Every paragraph a shape holds (a group's, a table's and its own).
    fn shape_paras(&self, sh: usize) -> Vec<usize> {
        let s = &self.shapes[sh];
        match (s.kind, s.inner) {
            (Kind::Text, Some(b)) => self.paras_in(b),
            (Kind::Table, Some(t)) => {
                self.grid(t).iter().flat_map(|r| r.cells.iter()).flat_map(|c| self.paras_in(c.node)).collect()
            }
            (Kind::Group, _) => s.kids.iter().flat_map(|&k| self.shape_paras(k)).collect(),
            _ => Vec::new(),
        }
    }

    /// Every paragraph of the slide in shape order (not the notes).
    fn all_paras(&self, slide: usize) -> Vec<usize> {
        self.slides[slide].top.iter().flat_map(|&s| self.shape_paras(s)).collect()
    }

    fn para_model(&self, p: usize) -> Para {
        odf::para(&self.doc, &self.ns, p)
    }

    /// What a field shows in `see`: its cached value changes with the slide.
    fn field_text(&self, e: usize) -> &'static str {
        let n = self.doc.node(e);
        let local = n.local();
        if local == "page-number" {
            "‹#›"
        } else if local.contains("date") || local.contains("time") {
            "‹date›"
        } else {
            "‹field›"
        }
    }

    fn leaf_string(&self, l: &Leaf) -> String {
        match (&l.kind, l.elem) {
            (LeafKind::Opaque, Some(e)) => self.field_text(e).to_string(),
            _ => l.text.clone(),
        }
    }

    fn text_of(&self, p: usize) -> String {
        self.para_model(p).leaves.iter().map(|l| self.leaf_string(l)).collect()
    }

    fn has_field(&self, p: usize) -> bool {
        self.para_model(p).leaves.iter().any(|l| l.kind == LeafKind::Opaque)
    }

    fn cell_text(&self, tc: usize) -> String {
        let parts: Vec<String> = self.paras_in(tc).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ")
    }

    fn shape_text(&self, sh: usize) -> String {
        let parts: Vec<String> = self.shape_paras(sh).iter().map(|&p| self.text_of(p)).collect();
        parts.join(" ").replace('\n', " ").trim().to_string()
    }

    /// `presentation:class` of a shape.
    fn class(&self, sh: usize) -> Option<&str> {
        self.doc.node(self.shapes[sh].node).attr_exact(&format!("{}class", self.ns.presentation))
    }

    /// The title placeholder's text, if the slide has one.
    fn title(&self, slide: usize) -> Option<String> {
        self.slides[slide]
            .top
            .iter()
            .copied()
            .filter(|&s| self.shapes[s].kind == Kind::Text && self.class(s) == Some("title"))
            .map(|s| self.shape_text(s))
            .find(|t| !t.is_empty())
    }

    /// `li` for a paragraph in a list, `li2` for one nested a level.
    fn para_tag(&self, p: usize) -> String {
        let mut depth = 0;
        let mut cur = self.doc.node(p).parent;
        while let Some(n) = cur {
            if is(&self.doc, n, &self.ns.text, "list") {
                depth += 1;
            }
            cur = self.doc.node(n).parent;
        }
        match depth {
            0 => String::new(),
            1 => "li".into(),
            d => format!("li{d}"),
        }
    }

    fn kind_word(&self, sh: usize) -> String {
        let s = &self.shapes[sh];
        match s.kind {
            Kind::Text => match self.class(sh) {
                Some("outline" | "text") => "body".to_string(),
                Some(c) => c.to_string(),
                None => "box".to_string(),
            },
            Kind::Pic => "pic".into(),
            Kind::Table => {
                let t = s.inner.unwrap_or(s.node);
                format!("table {}x{}", self.n_rows(t), self.n_cols(t))
            }
            Kind::Chart => "chart".into(),
            Kind::Ole => "object".into(),
            Kind::Frame => "frame".into(),
            Kind::Group => format!("group {}", s.kids.len()),
            Kind::Cxn => "connector".into(),
            Kind::Other => match self.doc.node(s.node).local() {
                "scene" => "3d".to_string(),
                "control" => "control".to_string(),
                "a" => "link".to_string(),
                _ => "object".to_string(),
            },
        }
    }

    /// The alt text (`svg:desc`, else `svg:title`).
    fn alt(&self, sh: usize) -> Option<String> {
        let n = self.shapes[sh].node;
        ["desc", "title"]
            .iter()
            .filter_map(|l| child(&self.doc, n, &self.ns.svg, l))
            .map(|c| self.doc.text(c))
            .find(|t| !t.trim().is_empty())
    }

    fn name(&self, sh: usize) -> Option<&str> {
        self.doc
            .node(self.shapes[sh].node)
            .attr_exact(&format!("{}name", self.ns.draw))
            .filter(|s| !s.is_empty())
    }

    /// `"alt text"`, else `name="Picture 4"`, else nothing.
    fn alt_or_name(&self, sh: usize) -> String {
        if let Some(a) = self.alt(sh) {
            return q(&a, 60);
        }
        match self.name(sh) {
            Some(name) => format!("name={}", q(name, 40)),
            None => String::new(),
        }
    }

    /// Width and height in inches.
    fn size(&self, sh: usize) -> Option<(f64, f64)> {
        let n = self.doc.node(self.shapes[sh].node);
        let dim = |k: &str| n.attr_exact(&format!("{}{k}", self.ns.svg)).and_then(odf::inches);
        Some((dim("width")?, dim("height")?))
    }

    /// `b,i,u,strike,caps,smallCaps,super,sub,link` for a run: the character
    /// formatting that says something. Fonts, sizes and colours are left out
    /// (a file saved by PowerPoint spells all of them out on every run).
    fn run_flags(&self, owner: usize, p: usize) -> String {
        let mut flags: Vec<&'static str> = Vec::new();
        let mut cur = Some(owner);
        while let Some(n) = cur.filter(|&n| n != p) {
            if is(&self.doc, n, &self.ns.text, "a") {
                flags.push("link");
            }
            if let Some(name) = self.doc.node(n).attr_exact(&format!("{}style-name", self.ns.text)) {
                self.style_flags(name, &mut flags);
            }
            cur = self.doc.node(n).parent;
        }
        let mut seen = HashSet::new();
        flags.retain(|f| seen.insert(*f));
        flags.join(",")
    }

    fn style_flags(&self, name: &str, flags: &mut Vec<&'static str>) {
        let chain = self.styles.chain("text", name);
        let get = |k: &str| chain.iter().find_map(|d| d.text.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str()));
        let off = |v: &str| matches!(v, "none" | "normal" | "false");
        if get("font-weight").is_some_and(|v| v == "bold" || v.parse::<u32>().is_ok_and(|n| n >= 600)) {
            flags.push("b");
        }
        if get("font-style").is_some_and(|v| !off(v)) {
            flags.push("i");
        }
        if get("text-underline-style").is_some_and(|v| !off(v)) {
            flags.push("u");
        }
        if get("text-line-through-style").is_some_and(|v| !off(v)) {
            flags.push("strike");
        }
        if get("text-transform").is_some_and(|v| v == "uppercase") {
            flags.push("caps");
        }
        if get("font-variant").is_some_and(|v| v == "small-caps") {
            flags.push("smallCaps");
        }
        if let Some(pos) = get("text-position") {
            let first = pos.split_whitespace().next().unwrap_or("");
            let pct = first.strip_suffix('%').and_then(|v| v.parse::<f32>().ok());
            if first.starts_with("super") || pct.is_some_and(|v| v > 0.0) {
                flags.push("super");
            } else if first.starts_with("sub") || pct.is_some_and(|v| v < 0.0) {
                flags.push("sub");
            }
        }
    }

    // ----- checks -----

    /// The ids a node answers to in `smil:targetElement` (`xml:id`, `draw:id`, `text:id`).
    fn ids(&self, n: usize) -> Vec<&str> {
        let node = self.doc.node(n);
        [
            node.attr_exact("xml:id"),
            node.attr_exact(&format!("{}id", self.ns.draw)),
            node.attr_exact(&format!("{}id", self.ns.text)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn animation(&self, sh: usize) -> Anim {
        let slide = &self.slides[self.shapes[sh].slide];
        if slide.targets.is_empty() {
            return Anim::None;
        }
        if self.shape_paras(sh).iter().any(|&p| self.ids(p).iter().any(|i| slide.targets.contains(*i))) {
            return Anim::Text;
        }
        if self.ids(self.shapes[sh].node).iter().any(|i| slide.targets.contains(*i)) { Anim::Shape } else { Anim::None }
    }

    /// A connector glued to the shape.
    fn connected(&self, sh: usize) -> bool {
        let slide = &self.slides[self.shapes[sh].slide];
        self.ids(self.shapes[sh].node).iter().any(|i| slide.glued.contains(*i))
    }

    fn is_notes(&self, sh: usize) -> bool {
        self.slides[self.shapes[sh].slide].notes == Some(sh)
    }

    fn check_delete_shape(&self, sh: usize, label: &str) -> Result<()> {
        let s = &self.shapes[sh];
        if self.is_notes(sh) {
            bail!("{label} is part of the notes page; use replace to change the notes");
        }
        if s.kind != Kind::Text {
            bail!("{label} is {}; filecrew only deletes text shapes and text boxes", s.kind.noun());
        }
        if self.animation(sh) != Anim::None {
            bail!("{label} is animated (the slide's animations refer to it); deleting it would break the animation");
        }
        if self.connected(sh) {
            bail!("{label} has a connector attached; deleting it would leave the connector dangling");
        }
        if s.parent.is_some_and(|g| self.shapes[g].kids.len() <= 1) {
            bail!("{label} is the only shape in its group; deleting it would leave an empty group");
        }
        Ok(())
    }

    /// The paragraph must be free of tracked-change marks to be edited.
    fn check_editable(&self, m: &Para, label: &str) -> Result<()> {
        if m.changes {
            bail!("{label} has tracked changes; accept or reject them in the editor first");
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

    fn check_not_repeated(&self, p: usize, label: &str) -> Result<()> {
        if self.para_repeated(p) {
            bail!("{label} is in a repeated run of table cells; editing it would change every copy, so it isn't supported");
        }
        Ok(())
    }

    fn check_not_covered(&self, p: usize, label: &str) -> Result<()> {
        if self.para_covered(p) {
            bail!("{label} is covered by a merged cell; edit the cell that spans it");
        }
        Ok(())
    }

    // ----- resolving refs -----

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
        let mk = |what: What| Target { slide: si, what, label: l.clone() };
        let mut i = 1;
        let mut cur: Option<usize> = None;
        let mut notes = false;
        if toks.get(1) == Some(&"notes") {
            let sh = slide.notes.with_context(|| format!("{head} has no speaker notes (filecrew can't create a notes page)"))?;
            cur = Some(sh);
            notes = true;
            i = 2;
        } else {
            while let Some(k) = toks.get(i).and_then(|t| num(t, "sh")) {
                let list: &[usize] = match cur {
                    None => &slide.top,
                    Some(c) if self.shapes[c].kind == Kind::Group => &self.shapes[c].kids,
                    Some(c) => bail!("{} is {}, not a group", self.shapes[c].label, self.shapes[c].kind.noun()),
                };
                if k == 0 || k > list.len() {
                    let at = cur.map(|c| self.shapes[c].label.clone()).unwrap_or_else(|| head.to_string());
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
            return Ok(mk(What::Slide));
        };
        let rest = &toks[i..];
        if rest.is_empty() {
            return Ok(mk(What::Shape(sh)));
        }
        // Errors name the full ref (sl2.sh2, sl2.notes), not the slide-relative label.
        let label = if notes { format!("{head}.notes") } else { format!("{head}.{}", self.shapes[sh].label) };
        let kind = self.shapes[sh].kind;
        if let Some(&[pt]) = Some(rest).filter(|r| r.len() == 1) {
            let Some(k) = num(pt, "p") else { bail!("bad ref '{r}': {REF_HELP}") };
            let body = self.shapes[sh]
                .inner
                .filter(|_| kind == Kind::Text)
                .with_context(|| format!("{label} is {}; it has no paragraphs", kind.noun()))?;
            let paras = self.paras_in(body);
            if k == 0 || k > paras.len() {
                bail!("no {pt} in {label} (it has {})", plural(paras.len(), "paragraph"));
            }
            return Ok(mk(What::Para { node: paras[k - 1], body, owner: sh }));
        }
        // Table cell: r2.c3 or r2.c3.p1
        let tbl = match self.shapes[sh].inner {
            Some(t) if kind == Kind::Table => t,
            _ => bail!("bad ref '{r}': {label} is {}, not a table", kind.noun()),
        };
        let grid = self.grid(tbl);
        let ri = rest.first().and_then(|t| num(t, "r")).with_context(|| format!("bad ref '{r}': expected r<N> after {label}"))?;
        let Some(row) = grid.iter().find(|x| ri >= x.first && ri <= x.last()) else {
            bail!("no r{ri} in {label} ({})", plural(self.n_rows(tbl), "row"));
        };
        let ci = rest.get(1).and_then(|t| num(t, "c")).with_context(|| format!("bad ref '{r}': expected c<N> after r{ri}"))?;
        let cols = row.cells.last().map_or(0, |c| c.first + c.n - 1);
        let Some(cr) = row.cells.iter().find(|x| ci >= x.first && ci < x.first + x.n) else {
            bail!("no c{ci} in {label}.r{ri} (the row has {})", plural(cols, "cell"));
        };
        let tc = cr.node;
        match rest.get(2) {
            None if rest.len() == 2 => Ok(mk(What::Cell { tc })),
            Some(pt) if rest.len() == 3 => {
                let paras = self.paras_in(tc);
                let k = num(pt, "p").with_context(|| format!("bad ref '{r}': expected p<N> after c{ci}"))?;
                if k == 0 || k > paras.len() {
                    bail!("no {pt} in {label}.r{ri}.c{ci} (it has {})", plural(paras.len(), "paragraph"));
                }
                Ok(mk(What::Para { node: paras[k - 1], body: tc, owner: sh }))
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
            out.force(&format!("{name} odp {}", plural(n, "slide")));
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
        if let Some(t) = self.title(si) {
            line.push(' ');
            line.push_str(&q(&t, 80));
        }
        out.push(&line, Some(&h.r("")));
        for &sh in &s.top {
            self.shape_lines(sh, 1, &h, out);
        }
        if let Some(b) = s.notes {
            let paras = self.shape_paras(b);
            if !paras.is_empty() {
                self.text_lines("  notes".into(), &paras, 1, "notes", &h, out);
            }
        }
    }

    fn see_focus(&self, f: &str, out: &mut Lines) -> Result<()> {
        let t = self.resolve(f)?;
        let h = Hint { slide: t.slide + 1, end: None };
        match t.what {
            What::Slide => self.slide_lines(t.slide, None, out),
            What::Para { node, .. } => self.focus_para(node, "", out),
            What::Cell { tc } => {
                for p in self.paras_in(tc) {
                    self.focus_para(p, "", out);
                }
            }
            What::Shape(sh) => {
                let s = &self.shapes[sh];
                let notes = self.is_notes(sh);
                let label = s.label.clone();
                match s.kind {
                    Kind::Text => {
                        out.force(&if notes { label } else { format!("{label} {}", self.kind_word(sh)) });
                        for p in self.shape_paras(sh) {
                            self.focus_para(p, "  ", out);
                        }
                    }
                    Kind::Table => {
                        let tbl = s.inner.unwrap_or(s.node);
                        out.force(&format!("{label} table {}", plural(self.n_rows(tbl), "row")));
                        self.table_rows(tbl, 200, "", |line| {
                            out.push(line, None);
                        });
                    }
                    Kind::Group => {
                        out.force(&format!("{label} {}", self.kind_word(sh)));
                        for &k in &s.kids {
                            self.shape_lines(k, 1, &h, out);
                        }
                    }
                    _ => {
                        let mut line = format!("{label} {}", self.kind_word(sh));
                        if let Some(d) = self.alt(sh) {
                            line.push(' ');
                            line.push_str(&q(&d, 200));
                        }
                        if let Some(name) = self.name(sh) {
                            line.push_str(&format!(" name={}", q(name, 60)));
                        }
                        if let Some((w, hh)) = self.size(sh) {
                            line.push_str(&format!(" {w:.2}x{hh:.2}in"));
                        }
                        if matches!(s.kind, Kind::Chart | Kind::Ole) {
                            line.push_str(" (read-only)");
                        }
                        out.force(&line);
                    }
                }
            }
        }
        Ok(())
    }

    fn shape_lines(&self, sh: usize, depth: usize, h: &Hint, out: &mut Lines) {
        let s = &self.shapes[sh];
        let ind = "  ".repeat(depth);
        let head = format!("{ind}{} {}", s.label, self.kind_word(sh));
        let r = h.r(&s.label);
        match s.kind {
            Kind::Text => self.text_lines(head, &self.shape_paras(sh), depth, &s.label, h, out),
            Kind::Table => {
                out.push(&head, Some(&r));
                self.table_rows(s.inner.unwrap_or(s.node), 24, &ind, |line| {
                    out.push(line, Some(&r));
                });
            }
            Kind::Group => {
                out.push(&head, Some(&r));
                for &k in &s.kids {
                    self.shape_lines(k, depth + 1, h, out);
                }
            }
            Kind::Pic | Kind::Chart | Kind::Ole | Kind::Frame => {
                let alt = self.alt_or_name(sh);
                out.push(&if alt.is_empty() { head } else { format!("{head} {alt}") }, Some(&r));
            }
            Kind::Cxn | Kind::Other => {
                out.push(&head, Some(&r));
            }
        }
    }

    /// A text shape: one line when it has a single paragraph, else the shape
    /// line and a `p1 …` line per paragraph.
    fn text_lines(&self, head: String, paras: &[usize], depth: usize, shape_label: &str, h: &Hint, out: &mut Lines) {
        let texts: Vec<String> = paras.iter().map(|&p| self.text_of(p)).collect();
        let r = h.r(shape_label);
        let describe = |p: usize, text: &str, mut line: String| {
            let tag = self.para_tag(p);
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
            let pr = self.plabels.get(&p).map(|l| h.r(l)).unwrap_or_else(|| r.clone());
            out.push(&describe(p, &texts[i], format!("{ind}p{}", i + 1)), Some(&pr));
        }
    }

    /// One paragraph in full, plus its runs when the formatting varies.
    fn focus_para(&self, p: usize, indent: &str, out: &mut Lines) {
        let short = self.plabels.get(&p).and_then(|l| l.rsplit('.').next()).unwrap_or("p");
        let mut line = format!("{indent}{short}");
        let tag = self.para_tag(p);
        if !tag.is_empty() {
            line.push(' ');
            line.push_str(&tag);
        }
        line.push(' ');
        line.push_str(&q(&self.text_of(p), 2000));
        out.force(&line);
        // Runs: consecutive text under the same span or link; a field or a
        // line break stands alone.
        enum Part {
            Text(usize, String),
            Mark(usize, &'static str),
        }
        let m = self.para_model(p);
        let mut parts: Vec<Part> = Vec::new();
        for l in &m.leaves {
            match (&l.kind, l.elem) {
                (LeafKind::Opaque, Some(e)) => parts.push(Part::Mark(l.owner, self.field_text(e))),
                (LeafKind::Fixed { .. }, _) if l.text == "\n" => parts.push(Part::Mark(l.owner, "‹br›")),
                _ if l.text.is_empty() => {}
                _ => match parts.last_mut() {
                    Some(Part::Text(o, t)) if *o == l.owner => t.push_str(&l.text),
                    _ => parts.push(Part::Text(l.owner, l.text.clone())),
                },
            }
        }
        let mut any_flags = false;
        let shown: Vec<String> = parts
            .iter()
            .map(|part| {
                let (owner, text) = match part {
                    Part::Text(o, t) => (*o, q(t, 60)),
                    Part::Mark(o, m) => (*o, m.to_string()),
                };
                let flags = self.run_flags(owner, p);
                any_flags |= !flags.is_empty();
                if flags.is_empty() { text } else { format!("{text}[{flags}]") }
            })
            .collect();
        if shown.len() > 1 || any_flags {
            out.push(&format!("{indent}  runs {}", shown.join(" ")), None);
        }
    }

    // ---------- edits ----------

    /// Set a paragraph's text, keeping the first run's formatting. A `\n`
    /// becomes a line break and a `\t` a tab.
    fn replace_para(&self, p: usize, text: &str, label: &str, op: usize) -> Result<Vec<Patch>> {
        check_text(text)?;
        let m = self.para_model(p);
        self.check_editable(&m, label)?;
        if m.leaves.iter().any(|l| l.kind == LeafKind::Opaque) {
            bail!("{label} holds a field (shown as ‹#›); replace would drop it. Use sub to edit the text around it");
        }
        let new = text_xml(&self.ns.text, text);
        let Some(first) = m.leaves.first() else {
            if new.is_empty() {
                return Ok(Vec::new());
            }
            // The paragraph holds no text: put it in the first span, which keeps the formatting.
            let into = m.containers.iter().copied().find(|&c| is(&self.doc, c, &self.ns.text, "span")).unwrap_or(p);
            return Ok(vec![self.doc.insert_into(into, None, new, op)]);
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
            self.doc.descendants(c).into_iter().all(|d| ["span", "a", "s", "tab", "line-break"].iter().any(|l| is(&self.doc, d, t, l)))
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
                LeafKind::Space { node, .. } | LeafKind::Fixed { node } => Patch::replace(self.doc.node(node), text, op),
                LeafKind::Opaque => continue,
            });
        }
        Ok(patches)
    }

    /// Set the text of a shape body or a cell: one paragraph per line, each
    /// shaped like the first paragraph. The other paragraphs go.
    fn replace_body(
        &self,
        body: usize,
        text: &str,
        label: &str,
        op: usize,
        patches: &mut Vec<Patch>,
        rem: &mut Removals,
    ) -> Result<()> {
        check_text(text)?;
        let paras = self.paras_in(body);
        let lines: Vec<&str> = text.split('\n').collect();
        let Some(&first) = paras.first() else {
            return self.fill_empty(body, text, op, patches, &mut rem.placeholders);
        };
        if let Some(&p) = paras.iter().find(|&&p| self.has_field(p)) {
            let head = label.split('.').next().unwrap_or(label);
            let at = self.plabels.get(&p).map_or_else(|| label.to_string(), |l| format!("{head}.{l}"));
            bail!("{label} holds a field in {at} (shown as ‹#›); replace would drop it. Use sub to edit the text around it");
        }
        if !text.is_empty() {
            patches.extend(self.placeholder_patch(body, op, &mut rem.placeholders));
        }
        if paras.iter().any(|&p| self.targeted(p)) {
            // Text that animates paragraph by paragraph: each paragraph is
            // rewritten where it stands, so the ids the animation names stay.
            if lines.len() != paras.len() {
                bail!(
                    "{label} animates its paragraphs one by one; keep the paragraph count, or replace one paragraph at a time (e.g. {label}.p1)"
                );
            }
            for (&p, line) in paras.iter().zip(&lines) {
                patches.extend(self.replace_para(p, line, label, op)?);
            }
            return Ok(());
        }
        patches.extend(self.replace_para(first, lines[0], label, op)?);
        if lines.len() > 1 {
            let (anchor, wrap) = self.anchor_of(first)?;
            let more: String = lines[1..].iter().map(|l| self.new_item_xml(first, l, wrap)).collect();
            patches.push(Patch::insert(self.doc.node(anchor).end, more, op));
        }
        for &p in &paras[1..] {
            let m = self.para_model(p);
            self.check_editable(&m, label)?;
            self.check_anchors(&m, label)?;
            rem.push(self, p, patches, op);
        }
        Ok(())
    }

    /// Put `text` in a body that holds no paragraph yet (an empty placeholder
    /// or cell). A placeholder is no longer one once it has text.
    fn fill_empty(&self, body: usize, text: &str, op: usize, patches: &mut Vec<Patch>, done: &mut HashSet<usize>) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let t = &self.ns.text;
        let xml: String = text.split('\n').map(|l| format!("<{t}p>{}</{t}p>", text_xml(t, l))).collect();
        let n = self.doc.node(body);
        // In an autoshape, the text comes before its geometry.
        let at = self
            .doc
            .children(body)
            .find(|&c| self.doc.node(c).local() == "enhanced-geometry")
            .map(|c| self.doc.node(c).start)
            .or_else(|| (!n.children.is_empty() && !n.empty).then_some(n.close_start));
        patches.push(self.doc.insert_into(body, at, xml, op));
        patches.extend(self.placeholder_patch(body, op, done));
        Ok(())
    }

    /// The patch that makes the text frame around `node` an ordinary frame:
    /// it drops `presentation:placeholder`, which a viewer reads as "empty,
    /// show the prompt". Once per frame (`done`).
    fn placeholder_patch(&self, node: usize, op: usize, done: &mut HashSet<usize>) -> Option<Patch> {
        let key = format!("{}placeholder", self.ns.presentation);
        let mut cur = Some(node);
        while let Some(n) = cur {
            if is(&self.doc, n, &self.ns.draw, "text-box") {
                let frame = self.doc.node(n).parent.filter(|&f| is(&self.doc, f, &self.ns.draw, "frame"))?;
                if self.doc.node(frame).attr_exact(&key) != Some("true") || !done.insert(frame) {
                    return None;
                }
                let f = self.doc.node(frame);
                let tag = odf::retag(odf::open_tag(&self.doc, frame), &[key.as_str()], &[]);
                return Some(Patch { start: f.start, end: f.open_end, text: tag, op });
            }
            cur = self.doc.node(n).parent;
        }
        None
    }

    /// True if an animation of the slide names paragraph `p` (by its `text:id` or `xml:id`).
    fn targeted(&self, p: usize) -> bool {
        let Some(si) = self.slide_of(p) else { return false };
        let targets = &self.slides[si].targets;
        let node = self.doc.node(p);
        [node.attr_exact("xml:id"), node.attr_exact(&format!("{}id", self.ns.text))]
            .into_iter()
            .flatten()
            .any(|i| targets.contains(i))
    }

    /// Replace `old` with `new` inside the paragraph's text, leaf by leaf, so
    /// each surviving character keeps its span's formatting.
    fn sub_para(&self, p: usize, old: &str, new: &str, op: usize) -> (usize, Vec<Patch>, String) {
        let m = self.para_model(p);
        let mut count = 0;
        let mut patches = Vec::new();
        let mut new_text = String::new();
        // Only the differing middle is rewritten, so "grew 12%" → "grew 14%"
        // touches just the "2" and a bold "12%" stays bold.
        let aff = affixes(old, new);
        let leaves = &m.leaves;
        let mut i = 0;
        while i < leaves.len() {
            if !leaves[i].editable() {
                new_text.push_str(&self.leaf_string(&leaves[i]));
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
            let (news, n) = text::sub_stretch(&texts, old, new, aff);
            count += n;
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

    /// The character style a new paragraph like `like` writes its text in:
    /// the first span around its text (or the first empty span), if any.
    fn char_style(&self, like: usize) -> Option<String> {
        let m = self.para_model(like);
        let key = format!("{}style-name", self.ns.text);
        let span_style = |mut cur: Option<usize>| {
            while let Some(n) = cur.filter(|&n| n != like) {
                if is(&self.doc, n, &self.ns.text, "span") {
                    if let Some(s) = self.doc.node(n).attr_exact(&key) {
                        return Some(s.to_string());
                    }
                }
                cur = self.doc.node(n).parent;
            }
            None
        };
        match m.leaves.first() {
            Some(l) => span_style(Some(l.owner)),
            None => m.containers.first().and_then(|&c| span_style(Some(c))),
        }
    }

    /// A new paragraph like `like` (same element, style and, for headings,
    /// level), holding `text`; a list item of its own if `wrap`.
    fn new_item_xml(&self, like: usize, text: &str, wrap: bool) -> String {
        let t = &self.ns.text;
        let name = self.doc.node(like).name;
        let mut attrs = String::new();
        for k in ["style-name", "outline-level"] {
            if let Some(v) = self.doc.node(like).attr_exact(&format!("{t}{k}")) {
                attrs.push_str(&format!(" {t}{k}=\"{}\"", crate::xml::esc_attr(v)));
            }
        }
        let mut body = text_xml(t, text);
        if let (false, Some(style)) = (body.is_empty(), self.char_style(like)) {
            body = format!("<{t}span {t}style-name=\"{}\">{body}</{t}span>", crate::xml::esc_attr(&style));
        }
        let p = format!("<{name}{attrs}>{body}</{name}>");
        if wrap { format!("<{t}list-item>{p}</{t}list-item>") } else { p }
    }

    /// Where a paragraph inserted next to `p` goes: `p` itself, or the list
    /// item around it (then the new paragraph is a list item of its own).
    fn anchor_of(&self, p: usize) -> Result<(usize, bool)> {
        let Some(par) = self.doc.node(p).parent else { return Ok((p, false)) };
        let t = &self.ns.text;
        if is(&self.doc, par, t, "numbered-paragraph") {
            bail!("inserting next to a numbered paragraph isn't supported yet");
        }
        if is(&self.doc, par, t, "list-item") && self.doc.children(par).find(|&c| self.is_para(c)) == Some(p) {
            return Ok((par, true));
        }
        Ok((p, false))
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

    /// The slide a node of the part is on.
    fn slide_of(&self, n: usize) -> Option<usize> {
        let mut cur = Some(n);
        while let Some(c) = cur {
            if let Some(i) = self.slides.iter().position(|s| s.node == c) {
                return Some(i);
            }
            cur = self.doc.node(c).parent;
        }
        None
    }
}

/// Paragraphs (and the list items they leave empty) cut out so far. Cutting
/// the last item out of a list cuts the list, and the patches for the items
/// inside it are then no-ops.
#[derive(Default)]
struct Removals {
    /// Frames whose `presentation:placeholder` an op already dropped.
    placeholders: HashSet<usize>,
    gone: HashSet<usize>,
    done: Vec<(usize, usize)>,
}

impl Removals {
    fn push(&mut self, deck: &Deck, p: usize, patches: &mut Vec<Patch>, op: usize) {
        let unit = deck.removal_unit(p, &self.gone);
        for &(n, pi) in &self.done {
            if n != unit && deck.within(n, unit) {
                patches[pi] = Patch::insert(0, String::new(), op);
            }
        }
        self.gone.insert(unit);
        self.done.push((unit, patches.len()));
        patches.push(Patch::remove(deck.doc.node(unit), op));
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

// ---------- entry points ----------

/// Package paths whose manifest media type says they hold a chart.
fn chart_paths(pkg: &Package) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(Some(bytes)) = pkg.read_opt("META-INF/manifest.xml") else { return out };
    let Ok(m) = Doc::parse(&bytes) else { return out };
    for e in m.nodes.iter().filter(|n| n.local() == "file-entry") {
        if e.attr("media-type").is_some_and(|t| t.ends_with(".chart")) {
            if let Some(p) = e.attr("full-path") {
                out.insert(p.trim_start_matches("./").trim_end_matches('/').to_string());
            }
        }
    }
    out
}

pub fn see(pkg: &Package, name: &str, opts: &SeeOpts) -> Result<String> {
    let bytes = odf::open(pkg, odf::MIME_PRESENTATION, "odp")?;
    let styles = pkg.read_opt(odf::STYLES)?;
    Deck::new(&bytes, styles.as_deref(), chart_paths(pkg), true)?.see(name, opts)
}

/// Text from a `do` script: line endings normalised to `\n`.
fn clean(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn plan(pkg: &Package, ops: &[Op]) -> Result<Plan> {
    let bytes = odf::open(pkg, odf::MIME_PRESENTATION, "odp")?;
    let styles = pkg.read_opt(odf::STYLES)?;
    let deck = Deck::new(&bytes, styles.as_deref(), chart_paths(pkg), true)?;
    let mut patches: Vec<Patch> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    // (line index, patch index, quoted text) for inserts, whose ref is known only after applying.
    let mut inserted: Vec<(usize, usize, String)> = Vec::new();
    // (line index, first patch index, ref) for replace/sub lines on one
    // paragraph. Ops can stack on a paragraph, so these lines are rewritten
    // after applying to show its final text, once per paragraph.
    let mut texted: Vec<(usize, usize, String)> = Vec::new();
    // Refs after which later refs moved.
    let mut shifted: Vec<String> = Vec::new();
    let mut rem = Removals::default();

    for (i, op) in ops.iter().enumerate() {
        let ctx = || format!("op {} `{}`", i + 1, op.source);
        match op.verb.as_str() {
            "replace" | "set" => {
                op.expect_args(2, "replace <ref> 'text'").with_context(ctx)?;
                let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                let text = clean(&op.args[1].text);
                let label = t.label.clone();
                // A single paragraph's line is rewritten to its final text after applying.
                let mut first_patch = None;
                match t.what {
                    What::Para { node, .. } => {
                        deck.check_not_covered(node, &label).with_context(ctx)?;
                        deck.check_not_repeated(node, &label).with_context(ctx)?;
                        let ps = deck.replace_para(node, &text, &label, i).with_context(ctx)?;
                        first_patch = (!ps.is_empty()).then_some(patches.len());
                        patches.extend(ps);
                        if !text.is_empty() {
                            patches.extend(deck.placeholder_patch(node, i, &mut rem.placeholders));
                        }
                    }
                    What::Cell { tc } => {
                        if deck.is_covered(tc) {
                            bail!("{}: {label} is covered by a merged cell; edit the cell that spans it", ctx());
                        }
                        if deck.repeated(tc) {
                            bail!("{}: {label} is part of a repeated run of cells; editing it isn't supported", ctx());
                        }
                        deck.replace_body(tc, &text, &label, i, &mut patches, &mut rem).with_context(ctx)?;
                    }
                    What::Shape(sh) => {
                        let s = &deck.shapes[sh];
                        match s.kind {
                            Kind::Text => {}
                            Kind::Table => bail!("{}: set a cell instead, e.g. {label}.r1.c1", ctx()),
                            Kind::Group => bail!("{}: {label} is a group; edit a shape inside it, e.g. {label}.sh1", ctx()),
                            k => bail!("{}: {label} is {}; filecrew edits text only", ctx(), k.noun()),
                        }
                        let body = s
                            .inner
                            .with_context(|| format!("{label} has no text body; filecrew can't add one"))
                            .with_context(ctx)?;
                        if deck.animation(sh) == Anim::Text && text.split('\n').count() != deck.paras_in(body).len() {
                            bail!("{}: {label} animates its paragraphs one by one; keep the paragraph count (or edit in Impress or PowerPoint)", ctx());
                        }
                        deck.replace_body(body, &text, &label, i, &mut patches, &mut rem).with_context(ctx)?;
                    }
                    What::Slide => bail!("{}: {label} is a slide; replace a shape or paragraph in it, e.g. {label}.sh1", ctx()),
                }
                if let Some(pi) = first_patch {
                    texted.push((lines.len(), pi, label.clone()));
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
                if new.contains(['\n', '\t']) {
                    bail!("{}: sub can't insert line breaks or tabs; use replace", ctx());
                }
                // Paragraphs in a covered or repeated cell are skipped by `*` and
                // by a whole table, and refused when named: one edit would
                // change every copy.
                let targets: Vec<(usize, usize)> = if op.args[0].text == "*" {
                    (0..deck.slides.len()).flat_map(|si| deck.all_paras(si).into_iter().map(move |p| (si, p))).collect()
                } else {
                    let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                    let paras = match t.what {
                        What::Slide => deck.all_paras(t.slide),
                        What::Shape(sh) => {
                            if !matches!(deck.shapes[sh].kind, Kind::Text | Kind::Table | Kind::Group) {
                                bail!("{}: {} is {}; it has no text", ctx(), t.label, deck.shapes[sh].kind.noun());
                            }
                            deck.shape_paras(sh)
                        }
                        What::Cell { tc } => {
                            if deck.repeated(tc) {
                                bail!("{}: {} is part of a repeated run of cells; editing it isn't supported", ctx(), t.label);
                            }
                            deck.paras_in(tc)
                        }
                        What::Para { node, .. } => {
                            deck.check_not_repeated(node, &t.label).with_context(ctx)?;
                            vec![node]
                        }
                    };
                    paras.into_iter().map(|p| (t.slide, p)).collect()
                };
                let mut total = 0;
                for (si, p) in targets {
                    if deck.para_covered(p) || deck.para_repeated(p) {
                        continue;
                    }
                    let (n, ps, new_text) = deck.sub_para(p, &old, &new, i);
                    if n == 0 {
                        continue;
                    }
                    let label = format!("sl{}.{}", si + 1, deck.plabels.get(&p).map(String::as_str).unwrap_or("?"));
                    deck.check_editable(&deck.para_model(p), &label).with_context(ctx)?;
                    total += n;
                    if !ps.is_empty() {
                        texted.push((lines.len(), patches.len(), label.clone()));
                    }
                    patches.extend(ps);
                    lines.push(format!("~ {label} {}", q(&new_text, 60)));
                }
                if total == 0 {
                    let hint = if old.contains('‹') {
                        "; a field (shown as ‹#›) can't be matched or edited"
                    } else {
                        " (a match can't span a line break, a tab, a field or unusual spacing; paragraphs in merged or repeated cells are skipped)"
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
                let What::Para { node, body, owner } = t.what else {
                    bail!("{}: insert goes before or after a paragraph, e.g. insert sl{}.sh2.p1 'text'", ctx(), t.slide + 1);
                };
                deck.check_not_covered(node, &t.label).with_context(ctx)?;
                deck.check_not_repeated(node, &t.label).with_context(ctx)?;
                if deck.animation(owner) == Anim::Text {
                    bail!("{}: {} animates its paragraphs one by one; adding one would shift the animation", ctx(), t.label);
                }
                let text = clean(&args[1].text);
                check_text(&text).with_context(ctx)?;
                deck.check_editable(&deck.para_model(node), &t.label).with_context(ctx)?;
                let (anchor, wrap) = deck.anchor_of(node).with_context(ctx)?;
                let n = deck.doc.node(anchor);
                let at = if before { n.start } else { n.end };
                if !text.is_empty() {
                    patches.extend(deck.placeholder_patch(node, i, &mut rem.placeholders));
                }
                for line in text.split('\n') {
                    inserted.push((lines.len(), patches.len(), q(line, 60)));
                    patches.push(Patch::insert(at, deck.new_item_xml(node, line, wrap), i));
                    lines.push(String::new());
                }
                let last = deck.paras_in(body).last().copied() == Some(node);
                if before || !last {
                    shifted.push(t.label.clone());
                }
            }
            "delete" => {
                op.expect_args(1, "delete <ref>").with_context(ctx)?;
                let t = deck.resolve(&op.args[0].text).with_context(ctx)?;
                let label = t.label.clone();
                match t.what {
                    What::Para { node, body, owner } => {
                        deck.check_not_covered(node, &label).with_context(ctx)?;
                        deck.check_not_repeated(node, &label).with_context(ctx)?;
                        let paras = deck.paras_in(body);
                        if paras.len() <= 1 {
                            bail!("{}: {label} is the only paragraph in its text; delete needs another one. Use replace {label} '' to empty it", ctx());
                        }
                        if deck.animation(owner) == Anim::Text {
                            bail!("{}: {label} belongs to text that animates paragraph by paragraph; deleting one would break the animation", ctx());
                        }
                        let m = deck.para_model(node);
                        deck.check_editable(&m, &label).with_context(ctx)?;
                        deck.check_anchors(&m, &label).with_context(ctx)?;
                        rem.push(&deck, node, &mut patches, i);
                        if paras.last() != Some(&node) {
                            shifted.push(label.clone());
                        }
                    }
                    What::Shape(sh) => {
                        deck.check_delete_shape(sh, &label).with_context(ctx)?;
                        patches.push(Patch::remove(deck.doc.node(deck.shapes[sh].node), i));
                        let siblings = match deck.shapes[sh].parent {
                            Some(g) => &deck.shapes[g].kids,
                            None => &deck.slides[t.slide].top,
                        };
                        if siblings.last() != Some(&sh) {
                            shifted.push(label.clone());
                        }
                    }
                    What::Cell { .. } => bail!("{}: a cell can't be deleted; use replace {label} '' to empty it", ctx()),
                    What::Slide => bail!("{}: {SLIDES_FIXED}", ctx()),
                }
                lines.push(format!("- {label}"));
            }
            "style" => bail!("{}: style isn't supported for odp (slides use layouts, not paragraph styles)", ctx()),
            "add" | "duplicate" | "move" | "reorder" | "copy" => bail!("{}: {SLIDES_FIXED}", ctx()),
            v => bail!("{}: unknown verb '{v}' for odp; use replace, set, sub, insert, delete", ctx()),
        }
    }

    if patches.iter().all(|p| p.start == p.end && p.text.is_empty()) {
        return Ok(Plan { lines, changes: Changes::default() });
    }
    let (new, at) = crate::xml::apply_at(&bytes, &patches)?;
    let after = Deck::new(&new, None, HashSet::new(), false).context("internal error: edited content.xml doesn't parse")?;
    let slide_label = |p: usize| {
        let si = after.slide_of(p)?;
        Some(format!("sl{}.{}", si + 1, after.plabels.get(&p)?))
    };
    for (line, pi, quoted) in inserted {
        let r = after.first_para_at(at[pi]).and_then(slide_label).unwrap_or_else(|| "?".into());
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
    let mut seen = HashSet::new();
    for label in shifted {
        if seen.insert(label.clone()) {
            lines.push(format!("· refs after {label} shifted"));
        }
    }
    let mut changes = Changes::default();
    changes.replaced.insert(odf::CONTENT.to_string(), new);
    Ok(Plan { lines, changes })
}
