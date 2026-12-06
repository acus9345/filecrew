//! Helpers shared by [`crate::odt`], [`crate::ods`] and [`crate::odp`] (OpenDocument:
//! `mimetype`, `META-INF/manifest.xml`, `content.xml`, `styles.xml`).
//!
//! - [`open`] checks the package is a plain, unencrypted OpenDocument file of
//!   the right kind and returns `content.xml`.
//! - [`Ns`] holds the namespace prefixes a file really uses.
//! - [`para`] reads the mixed content of a `text:p` / `text:h` / cell paragraph
//!   as a list of [`Leaf`]s (raw text, `text:s`, tabs, line breaks, opaque
//!   fields), and [`text_xml`] writes text back the way LibreOffice does.
//! - [`retag`] rewrites a start tag's attributes without touching the bytes
//!   around them, so edits stay byte splices.
//! - [`Styles`] indexes the style definitions of `content.xml` and `styles.xml`.

use crate::pkg::Package;
use crate::xml::{Doc, esc_attr, esc_text};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;

pub const MIME_TEXT: &str = "application/vnd.oasis.opendocument.text";
pub const MIME_SHEET: &str = "application/vnd.oasis.opendocument.spreadsheet";
pub const MIME_PRESENTATION: &str = "application/vnd.oasis.opendocument.presentation";
pub const CONTENT: &str = "content.xml";
pub const STYLES: &str = "styles.xml";

/// Check that `pkg` is an unencrypted OpenDocument package whose `mimetype`
/// is `want_mime`, and return its `content.xml`. `ext` names the format in
/// the error messages.
pub fn open(pkg: &Package, want_mime: &str, ext: &str) -> Result<Vec<u8>> {
    let mime = pkg
        .read_opt("mimetype")?
        .with_context(|| format!("not an OpenDocument file: this .{ext} has no mimetype entry"))?;
    let mime = String::from_utf8_lossy(&mime).trim().to_string();
    if mime != want_mime {
        bail!(
            "this .{ext} says it is '{mime}', not '{want_mime}'; templates, master documents and other OpenDocument types are not supported"
        );
    }
    let manifest = pkg
        .read_opt("META-INF/manifest.xml")?
        .with_context(|| format!("not an OpenDocument file: this .{ext} has no META-INF/manifest.xml"))?;
    let m = Doc::parse(&manifest)?;
    if m.nodes.iter().any(|n| n.local() == "encryption-data") {
        bail!("this .{ext} is password-protected (encrypted); save an unprotected copy first");
    }
    pkg.read(CONTENT).with_context(|| format!("this .{ext} has no content.xml"))
}

/// Namespace prefixes (with the colon) as the file declares them. LibreOffice
/// and Word/Excel all use the conventional ones, but a prefix is only a
/// local alias, so nothing here assumes it.
pub struct Ns {
    pub text: String,
    pub table: String,
    pub office: String,
    pub style: String,
    pub draw: String,
    pub presentation: String,
    pub svg: String,
    pub number: String,
    pub fo: String,
    /// `calcext:` (LibreOffice's value-type extension), when declared.
    pub calcext: Option<String>,
}

impl Ns {
    pub fn of(doc: &Doc) -> Ns {
        let root = doc.node(doc.root);
        let find = |uri: &str| -> Option<String> {
            root.attrs
                .iter()
                .find(|(k, v)| k.starts_with("xmlns:") && v == uri)
                .map(|(k, _)| format!("{}:", &k["xmlns:".len()..]))
        };
        let od = |s: &str| format!("urn:oasis:names:tc:opendocument:xmlns:{s}");
        Ns {
            text: find(&od("text:1.0")).unwrap_or_else(|| "text:".into()),
            table: find(&od("table:1.0")).unwrap_or_else(|| "table:".into()),
            office: find(&od("office:1.0")).unwrap_or_else(|| "office:".into()),
            style: find(&od("style:1.0")).unwrap_or_else(|| "style:".into()),
            draw: find(&od("drawing:1.0")).unwrap_or_else(|| "draw:".into()),
            presentation: find(&od("presentation:1.0")).unwrap_or_else(|| "presentation:".into()),
            svg: find(&od("svg-compatible:1.0")).unwrap_or_else(|| "svg:".into()),
            number: find(&od("datastyle:1.0")).unwrap_or_else(|| "number:".into()),
            fo: find(&od("xsl-fo-compatible:1.0")).unwrap_or_else(|| "fo:".into()),
            calcext: find("urn:org:documentfoundation:names:experimental:calc:xmlns:calcext:1.0"),
        }
    }
}

/// True if element `id` is `<prefix>local`, with `prefix` as in [`Ns`].
pub fn is(doc: &Doc, id: usize, prefix: &str, local: &str) -> bool {
    doc.node(id).name.strip_prefix(prefix) == Some(local)
}

/// First child of `id` that is `<prefix>local`.
pub fn child(doc: &Doc, id: usize, prefix: &str, local: &str) -> Option<usize> {
    doc.children(id).find(|&c| is(doc, c, prefix, local))
}

/// A style name as ODF writes it (`Heading_20_1`) → its readable form.
pub fn decode_name(s: &str) -> String {
    s.replace("_20_", " ")
}

/// `1.25in`, `3.2cm`, `20mm`, `72pt` → inches.
pub fn inches(s: &str) -> Option<f64> {
    let s = s.trim();
    let at = s.find(|c: char| c.is_ascii_alphabetic())?;
    let x: f64 = s[..at].parse().ok()?;
    match &s[at..] {
        "in" => Some(x),
        "cm" => Some(x / 2.54),
        "mm" => Some(x / 25.4),
        "pt" => Some(x / 72.0),
        "pc" => Some(x / 6.0),
        _ => None,
    }
}

// ---------- start tags ----------

struct AttrSpan<'a> {
    name: &'a str,
    /// From the whitespace before the name to just after the closing quote.
    start: usize,
    end: usize,
    /// The value between the quotes.
    val_start: usize,
    val_end: usize,
}

fn attr_spans(raw: &str) -> Vec<AttrSpan<'_>> {
    let b = raw.as_bytes();
    let mut i = 1;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let mut out = Vec::new();
    loop {
        let start = i;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] == b'>' || b[i] == b'/' {
            break;
        }
        let ns = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        let name = &raw[ns..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            break;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || (b[i] != b'"' && b[i] != b'\'') {
            break;
        }
        let quote = b[i];
        i += 1;
        let val_start = i;
        while i < b.len() && b[i] != quote {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let val_end = i;
        i += 1;
        out.push(AttrSpan { name, start, end: i, val_start, val_end });
    }
    out
}

/// Rewrite a raw start tag (`<a b="1">` or `<a b="1"/>`): attributes named in
/// `drop` go, those in `set` get the new (unescaped) value in place or, if
/// the tag lacks them, at the end. Every other byte of the tag is kept.
pub fn retag(raw: &str, drop: &[&str], set: &[(&str, &str)]) -> String {
    let spans = attr_spans(raw);
    let tail = if raw.ends_with("/>") { raw.len() - 2 } else { raw.len() - 1 };
    let mut out = String::with_capacity(raw.len() + 24);
    let mut cur = 0;
    let mut done: Vec<&str> = Vec::new();
    for a in &spans {
        if drop.contains(&a.name) {
            out.push_str(&raw[cur..a.start]);
            cur = a.end;
        } else if let Some((_, v)) = set.iter().find(|(k, _)| *k == a.name) {
            out.push_str(&raw[cur..a.val_start]);
            out.push_str(&esc_attr(v));
            cur = a.val_end;
            done.push(a.name);
        }
    }
    out.push_str(&raw[cur..tail]);
    for (k, v) in set {
        if !done.contains(k) {
            out.push_str(&format!(" {k}=\"{}\"", esc_attr(v)));
        }
    }
    out.push_str(&raw[tail..]);
    out
}

/// The start tag of `id` as written.
pub fn open_tag<'a>(doc: &Doc<'a>, id: usize) -> &'a str {
    doc.raw_open_tag(id)
}

/// Everything after the start tag through the end tag of `id` (empty for `<x/>`).
pub fn after_open<'a>(doc: &Doc<'a>, id: usize) -> &'a str {
    let n = doc.node(id);
    std::str::from_utf8(&doc.src[n.open_end..n.end]).unwrap_or("")
}

/// A copy of element `id` with its start tag rewritten by [`retag`].
pub fn copy_retagged(doc: &Doc, id: usize, drop: &[&str], set: &[(&str, &str)]) -> String {
    let n = doc.node(id);
    let mut s = retag(open_tag(doc, id), drop, set);
    if !n.empty {
        s.push_str(after_open(doc, id));
    }
    s
}

// ---------- paragraph text ----------

/// One piece of a paragraph's text, in document order.
#[derive(Debug, Clone, PartialEq)]
pub enum LeafKind {
    /// Character data between elements: bytes `start..end` of the part. When
    /// `exact`, its visible text is the unescaped bytes (no whitespace was
    /// collapsed), so edits can be mapped onto it.
    Raw { start: usize, end: usize, exact: bool },
    /// `<text:s text:c="n"/>`: `n` spaces.
    Space { node: usize, n: usize },
    /// `<text:tab/>` or `<text:line-break/>`.
    Fixed { node: usize },
    /// Text of a field, ruby or other element filecrew doesn't edit.
    Opaque,
}

#[derive(Debug, Clone)]
pub struct Leaf {
    pub kind: LeafKind,
    /// What a reader sees for this leaf.
    pub text: String,
    /// The paragraph or the innermost `text:span` / `text:a` around it.
    pub owner: usize,
    /// For an [`LeafKind::Opaque`] leaf made by an element (a field, ruby): that element.
    pub elem: Option<usize>,
}

impl Leaf {
    /// Editable text: raw text that maps 1:1, spaces.
    pub fn editable(&self) -> bool {
        match self.kind {
            LeafKind::Raw { exact, .. } => exact,
            LeafKind::Space { .. } => true,
            _ => false,
        }
    }
    /// Text that `replace` removes: everything but fields and opaque content.
    pub fn removable(&self) -> bool {
        !matches!(self.kind, LeafKind::Opaque)
    }
}

#[derive(Debug, Default, Clone)]
pub struct Para {
    pub leaves: Vec<Leaf>,
    /// Inline objects with no text of their own: notes, comments, bookmarks,
    /// frames, change marks.
    pub anchors: Vec<usize>,
    /// `text:span` / `text:a` elements inside the paragraph, outer first.
    pub containers: Vec<usize>,
    /// The paragraph holds tracked-change marks.
    pub changes: bool,
}

impl Para {
    pub fn text(&self) -> String {
        self.leaves.iter().map(|l| l.text.as_str()).collect()
    }
}

struct Walk<'a, 'b> {
    doc: &'a Doc<'b>,
    ns: &'a Ns,
    out: Para,
    prev_space: bool,
    at_start: bool,
}

/// The text model of paragraph `p` (a `text:p`, `text:h`, or any element
/// holding ODF inline content).
pub fn para(doc: &Doc, ns: &Ns, p: usize) -> Para {
    let mut w = Walk { doc, ns, out: Para::default(), prev_space: false, at_start: true };
    w.container(p, p);
    w.out
}

impl Walk<'_, '_> {
    fn container(&mut self, id: usize, owner: usize) {
        let n = self.doc.node(id);
        if n.empty {
            return;
        }
        let mut pos = n.open_end;
        for c in self.doc.children(id) {
            let cn = self.doc.node(c);
            self.raw(pos, cn.start, owner);
            self.element(c, owner);
            pos = cn.end;
        }
        self.raw(pos, n.close_start, owner);
    }

    fn push(&mut self, kind: LeafKind, text: String, owner: usize) {
        self.out.leaves.push(Leaf { kind, text, owner, elem: None });
    }

    fn raw(&mut self, start: usize, end: usize, owner: usize) {
        if start >= end {
            return;
        }
        let s = std::str::from_utf8(&self.doc.src[start..end]).unwrap_or("");
        if s.contains('<') {
            // A comment, processing instruction or CDATA section between elements.
            let text = flatten_markup(s);
            if !text.is_empty() {
                self.at_start = false;
                self.prev_space = false;
                self.push(LeafKind::Opaque, text, owner);
            }
            return;
        }
        let un = quick_xml::escape::unescape(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string());
        let mut exact = true;
        let mut vis = String::new();
        for ch in un.chars() {
            if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                if ch != ' ' || self.prev_space || self.at_start {
                    exact = false;
                }
                if self.prev_space || self.at_start {
                    continue;
                }
                vis.push(' ');
                self.prev_space = true;
            } else {
                vis.push(ch);
                self.prev_space = false;
                self.at_start = false;
            }
        }
        self.push(LeafKind::Raw { start, end, exact }, vis, owner);
    }

    fn element(&mut self, c: usize, owner: usize) {
        let name = self.doc.node(c).name;
        let ns = self.ns;
        let (text, office, draw) = (&ns.text, &ns.office, &ns.draw);
        if let Some(local) = name.strip_prefix(text.as_str()) {
            match local {
                "s" => {
                    let n = self
                        .doc
                        .node(c)
                        .attr_exact(&format!("{text}c"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(1);
                    self.at_start = false;
                    self.prev_space = false;
                    if n > 10_000 {
                        self.push(LeafKind::Opaque, " ".into(), owner);
                    } else {
                        self.push(LeafKind::Space { node: c, n }, " ".repeat(n), owner);
                    }
                }
                "tab" | "line-break" => {
                    self.at_start = false;
                    self.prev_space = false;
                    let ch = if local == "tab" { "\t" } else { "\n" };
                    self.push(LeafKind::Fixed { node: c }, ch.into(), owner);
                }
                "span" | "a" => {
                    self.out.containers.push(c);
                    self.container(c, c);
                }
                "change-start" | "change-end" | "change" => {
                    self.out.changes = true;
                    self.out.anchors.push(c);
                }
                "note" | "bookmark" | "bookmark-start" | "bookmark-end" | "reference-mark"
                | "reference-mark-start" | "reference-mark-end" | "soft-page-break"
                | "alphabetical-index-mark" | "alphabetical-index-mark-start" | "alphabetical-index-mark-end"
                | "toc-mark" | "toc-mark-start" | "toc-mark-end" | "user-index-mark"
                | "user-index-mark-start" | "user-index-mark-end" | "lineage-mark" => self.out.anchors.push(c),
                _ => self.opaque(c, owner),
            }
        } else if name.strip_prefix(office.as_str()).is_some_and(|l| l == "annotation" || l == "annotation-end")
            || name.starts_with(draw.as_str())
        {
            self.out.anchors.push(c);
        } else {
            self.opaque(c, owner);
        }
    }

    fn opaque(&mut self, c: usize, owner: usize) {
        let mut inner = Walk { doc: self.doc, ns: self.ns, out: Para::default(), prev_space: false, at_start: true };
        inner.container(c, c);
        let text = inner.out.text();
        self.at_start = false;
        self.prev_space = false;
        self.push(LeafKind::Opaque, text, owner);
        if let Some(l) = self.out.leaves.last_mut() {
            l.elem = Some(c);
        }
    }
}

/// Text of a markup fragment with comments and processing instructions
/// dropped and CDATA sections unwrapped.
fn flatten_markup(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&unescape(&rest[..i]));
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>").unwrap_or(r.len());
            out.push_str(&r[..end]);
            rest = r.get(end + 3..).unwrap_or("");
        } else if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map_or("", |e| &r[e + 3..]);
        } else if let Some(r) = rest.strip_prefix("<?") {
            rest = r.find("?>").map_or("", |e| &r[e + 2..]);
        } else {
            break;
        }
    }
    out.push_str(&unescape(rest));
    out
}

fn unescape(s: &str) -> String {
    quick_xml::escape::unescape(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string())
}

/// Write `s` as ODF inline content: `\t` → `text:tab`, `\n` → `text:line-break`,
/// and runs of spaces the way LibreOffice does. A run at either end of `s`
/// (or next to a tab or break) is all `text:s`, so it can't merge with
/// neighbouring character data; inside, one space is plain and the rest are
/// `text:s`. `t` is the text prefix (`text:`).
pub fn text_xml(t: &str, s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut buf = String::new();
    let flush = |out: &mut String, buf: &mut String| {
        if !buf.is_empty() {
            out.push_str(&esc_text(buf));
            buf.clear();
        }
    };
    let spaces = |k: usize| {
        if k == 1 { format!("<{t}s/>") } else { format!("<{t}s {t}c=\"{k}\"/>") }
    };
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\n' => {
                flush(&mut out, &mut buf);
                out.push_str(&format!("<{t}line-break/>"));
                i += 1;
            }
            '\t' => {
                flush(&mut out, &mut buf);
                out.push_str(&format!("<{t}tab/>"));
                i += 1;
            }
            '\r' => i += 1,
            ' ' => {
                let mut j = i;
                while j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                let k = j - i;
                let edge = i == 0 || j == chars.len() || matches!(chars[i - 1], '\n' | '\t') || matches!(chars[j], '\n' | '\t');
                if edge {
                    flush(&mut out, &mut buf);
                    out.push_str(&spaces(k));
                } else {
                    buf.push(' ');
                    if k > 1 {
                        flush(&mut out, &mut buf);
                        out.push_str(&spaces(k - 1));
                    }
                }
                i = j;
            }
            c => {
                buf.push(c);
                i += 1;
            }
        }
    }
    flush(&mut out, &mut buf);
    out
}

// ---------- styles ----------

/// A `style:style` definition.
#[derive(Debug, Clone, Default)]
pub struct StyleDef {
    pub name: String,
    pub family: String,
    /// An automatic style (`P1`, `T2`, `ce3`): it only refines another one.
    pub auto: bool,
    pub parent: Option<String>,
    pub display: Option<String>,
    /// `style:default-outline-level`: this is a heading style.
    pub outline: Option<String>,
    /// `style:master-page-name`: the paragraph starts a page style.
    pub master_page: bool,
    /// `fo:break-before` / `fo:break-after` other than `auto` (a page or column break).
    pub page_break: bool,
    pub data_style: Option<String>,
    /// `table:display="false"` in the style's table properties.
    pub hidden: bool,
    /// `presentation:visibility` in a page style's `style:drawing-page-properties`.
    pub visibility: Option<String>,
    /// Attributes of `style:text-properties`, by local name.
    pub text: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DataKind {
    Number,
    Percent,
    Currency,
    /// A date, with a time part when `time` is set.
    Date { time: bool },
    Time,
    Text,
    Boolean,
}

#[derive(Debug, Clone, Copy)]
pub struct DataStyle {
    pub kind: DataKind,
    pub decimals: Option<usize>,
}

/// Style definitions of `content.xml` (automatic) and `styles.xml` (named).
#[derive(Default)]
pub struct Styles {
    pub list: Vec<StyleDef>,
    by_key: HashMap<(String, String), usize>,
    pub data: HashMap<String, DataStyle>,
}

impl Styles {
    /// `styles` is the `styles.xml` bytes; `content` the parsed content part.
    pub fn load(content: &Doc, ns: &Ns, styles: Option<&[u8]>) -> Result<Styles> {
        let mut me = Styles::default();
        if let Some(bytes) = styles {
            let d = Doc::parse(bytes)?;
            let n = Ns::of(&d);
            me.add_from(&d, &n);
        }
        me.add_from(content, ns);
        Ok(me)
    }

    fn add_from(&mut self, doc: &Doc, ns: &Ns) {
        for (part, auto) in [("styles", false), ("automatic-styles", true)] {
            let Some(sec) = child(doc, doc.root, &ns.office, part) else { continue };
            for c in doc.children(sec) {
                let node = doc.node(c);
                let Some(name) = node.attr_exact(&format!("{}name", ns.style)) else { continue };
                if let Some(local) = node.name.strip_prefix(ns.number.as_str()) {
                    if let Some(ds) = data_style(doc, ns, c, local) {
                        self.data.insert(name.to_string(), ds);
                    }
                    continue;
                }
                if !is(doc, c, &ns.style, "style") {
                    continue;
                }
                let a = |k: &str| node.attr_exact(&format!("{}{k}", ns.style)).map(str::to_string);
                let mut def = StyleDef {
                    name: name.to_string(),
                    family: a("family").unwrap_or_default(),
                    auto,
                    parent: a("parent-style-name"),
                    display: a("display-name"),
                    outline: a("default-outline-level").filter(|v| !v.is_empty()),
                    master_page: a("master-page-name").is_some_and(|v| !v.is_empty()),
                    data_style: a("data-style-name").filter(|v| !v.is_empty()),
                    ..Default::default()
                };
                for p in doc.children(c) {
                    if is(doc, p, &ns.style, "text-properties") {
                        for (k, v) in &doc.node(p).attrs {
                            def.text.push((crate::xml::local(k).to_string(), v.to_string()));
                        }
                    } else if is(doc, p, &ns.style, "paragraph-properties") {
                        let pn = doc.node(p);
                        def.page_break |= ["break-before", "break-after"]
                            .iter()
                            .any(|k| pn.attr_exact(&format!("{}{k}", ns.fo)).is_some_and(|v| v != "auto"));
                    } else if is(doc, p, &ns.style, "table-properties") {
                        def.hidden = doc.node(p).attr_exact(&format!("{}display", ns.table)) == Some("false");
                    } else if is(doc, p, &ns.style, "drawing-page-properties") {
                        def.visibility =
                            doc.node(p).attr_exact(&format!("{}visibility", ns.presentation)).map(str::to_string);
                    }
                }
                let key = (def.family.clone(), def.name.clone());
                match self.by_key.get(&key) {
                    Some(&i) => self.list[i] = def,
                    None => {
                        self.by_key.insert(key, self.list.len());
                        self.list.push(def);
                    }
                }
            }
        }
    }

    pub fn get(&self, family: &str, name: &str) -> Option<&StyleDef> {
        self.by_key.get(&(family.to_string(), name.to_string())).map(|&i| &self.list[i])
    }

    /// The style, then its parents (at most 16 levels).
    pub fn chain(&self, family: &str, name: &str) -> Vec<&StyleDef> {
        let mut out = Vec::new();
        let mut cur = Some(name.to_string());
        while let Some(n) = cur.take() {
            let Some(def) = self.get(family, &n) else { break };
            if out.len() >= 16 {
                break;
            }
            cur = def.parent.clone();
            out.push(def);
        }
        out
    }

    /// The nearest style in the chain that is not automatic.
    pub fn named(&self, family: &str, name: &str) -> Option<&StyleDef> {
        self.chain(family, name).into_iter().find(|d| !d.auto)
    }

    pub fn data_style(&self, family: &str, name: &str) -> Option<&DataStyle> {
        let n = self.chain(family, name).into_iter().find_map(|d| d.data_style.as_ref())?;
        self.data.get(n)
    }
}

fn data_style(doc: &Doc, ns: &Ns, id: usize, local: &str) -> Option<DataStyle> {
    let has = |l: &str| doc.children(id).any(|c| is(doc, c, &ns.number, l));
    let kind = match local {
        "number-style" => DataKind::Number,
        "percentage-style" => DataKind::Percent,
        "currency-style" => DataKind::Currency,
        "date-style" => DataKind::Date { time: has("hours") },
        "time-style" => DataKind::Time,
        "text-style" => DataKind::Text,
        "boolean-style" => DataKind::Boolean,
        _ => return None,
    };
    let decimals = child(doc, id, &ns.number, "number")
        .and_then(|n| doc.node(n).attr_exact(&format!("{}decimal-places", ns.number)))
        .and_then(|v| v.parse().ok());
    Some(DataStyle { kind, decimals })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retag_keeps_untouched_bytes() {
        let raw = "<table:table-cell  a='1' table:number-columns-repeated=\"4\" b=\"x\"/>";
        assert_eq!(
            retag(raw, &["table:number-columns-repeated"], &[]),
            "<table:table-cell  a='1' b=\"x\"/>"
        );
        assert_eq!(
            retag(raw, &[], &[("table:number-columns-repeated", "2")]),
            "<table:table-cell  a='1' table:number-columns-repeated=\"2\" b=\"x\"/>"
        );
        assert_eq!(retag("<x>", &[], &[("k", "a\"b")]), "<x k=\"a&quot;b\">");
        assert_eq!(retag("<x k=\"1\">", &["k"], &[("m", "2")]), "<x m=\"2\">");
        // '>' inside a value does not end the tag.
        assert_eq!(retag("<x f=\"a>b\" g=\"1\">", &["g"], &[]), "<x f=\"a>b\">");
    }

    #[test]
    fn spaces_are_written_like_libreoffice() {
        let t = "text:";
        assert_eq!(text_xml(t, "a b"), "a b");
        assert_eq!(text_xml(t, "a   b"), "a <text:s text:c=\"2\"/>b");
        assert_eq!(text_xml(t, "a  b"), "a <text:s/>b");
        assert_eq!(text_xml(t, " a"), "<text:s/>a");
        assert_eq!(text_xml(t, "a  "), "a<text:s text:c=\"2\"/>");
        assert_eq!(text_xml(t, "a\tb\nc"), "a<text:tab/>b<text:line-break/>c");
        assert_eq!(text_xml(t, "x < y & z"), "x &lt; y &amp; z");
    }

    #[test]
    fn paragraph_text_collapses_like_odf() {
        let src = b"<text:p xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\"> a  b<text:s text:c=\"2\"/>c<text:tab/>d <text:span>e</text:span> f</text:p>";
        let d = Doc::parse(src).unwrap();
        let ns = Ns::of(&d);
        let p = para(&d, &ns, d.root);
        // Leading space dropped, the double space collapses, text:s is real.
        assert_eq!(p.text(), "a b  c\td e f");
        assert!(!matches!(p.leaves[0].kind, LeafKind::Raw { exact: true, .. }));
        assert_eq!(p.containers.len(), 1);
    }
}
