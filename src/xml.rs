//! A read-only element tree over the original XML bytes.
//!
//! Every element remembers its byte span in the source, so edits are applied
//! as splices on the original bytes ([`Patch`]). Bytes outside an edited span
//! are never re-serialized, which is how filecrew keeps untouched XML intact.

use anyhow::{Context, Result, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Clone)]
pub struct Node {
    /// Qualified name as written in the file, e.g. `w:p`.
    pub name: String,
    /// Offset of `<`.
    pub start: usize,
    /// Offset just after the start tag's `>`.
    pub open_end: usize,
    /// Offset of the closing tag's `<` (equals `end` for `<x/>`).
    pub close_start: usize,
    /// Offset just after the element.
    pub end: usize,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<usize>,
    pub parent: Option<usize>,
    pub empty: bool,
}

impl Node {
    pub fn local(&self) -> &str {
        local(&self.name)
    }
    pub fn attr(&self, local_name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| local(k) == local_name)
            .map(|(_, v)| v.as_str())
    }
    /// Namespace prefix with its colon (`w:`), or `""`.
    pub fn prefix(&self) -> &str {
        self.name.find(':').map(|i| &self.name[..=i]).unwrap_or("")
    }
    /// Exact attribute name match, e.g. `r` (not `r:id`).
    pub fn attr_exact(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Deepest element nesting [`Doc::parse`] accepts. Real documents stay far
/// below this; a deeper file is refused so that code walking the tree
/// recursively can't overflow the stack.
pub const MAX_DEPTH: usize = 256;

pub fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

pub struct Doc<'a> {
    pub src: &'a [u8],
    pub nodes: Vec<Node>,
    pub root: usize,
}

impl<'a> Doc<'a> {
    pub fn parse(src: &'a [u8]) -> Result<Doc<'a>> {
        // The reader drops a UTF-8 BOM without counting it in
        // `buffer_position`, which would shift every span left by 3 bytes. So
        // strip it here and add its length back to each position.
        let bom = if src.starts_with(b"\xEF\xBB\xBF") { 3 } else { 0 };
        let mut reader = Reader::from_reader(&src[bom..]);
        reader.config_mut().trim_text(false);
        reader.config_mut().check_end_names = true;
        let mut nodes: Vec<Node> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut root = None;
        loop {
            let pos = bom + reader.buffer_position() as usize;
            let ev = reader
                .read_event()
                .with_context(|| format!("XML error near byte {pos}"))?;
            match ev {
                Event::Start(e) => {
                    if stack.len() >= MAX_DEPTH {
                        bail!("XML nested too deep (more than {MAX_DEPTH} levels) near byte {pos}");
                    }
                    let id = push(&mut nodes, &mut stack, &mut root, &e, pos, false)?;
                    nodes[id].open_end = bom + reader.buffer_position() as usize;
                    stack.push(id);
                }
                Event::Empty(e) => {
                    let id = push(&mut nodes, &mut stack, &mut root, &e, pos, true)?;
                    let end = bom + reader.buffer_position() as usize;
                    let n = &mut nodes[id];
                    n.open_end = end;
                    n.close_start = end;
                    n.end = end;
                }
                Event::End(_) => {
                    let id = stack.pop().context("unbalanced XML")?;
                    nodes[id].close_start = pos;
                    nodes[id].end = bom + reader.buffer_position() as usize;
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !stack.is_empty() {
            bail!("XML ended inside <{}>", nodes[*stack.last().unwrap()].name);
        }
        Ok(Doc {
            src,
            nodes,
            root: root.context("XML part has no root element")?,
        })
    }

    pub fn node(&self, id: usize) -> &Node {
        &self.nodes[id]
    }

    pub fn children(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        self.nodes[id].children.iter().copied()
    }

    pub fn child(&self, id: usize, local_name: &str) -> Option<usize> {
        self.children(id).find(|&c| self.nodes[c].local() == local_name)
    }

    pub fn children_named<'b>(
        &'b self,
        id: usize,
        local_name: &'b str,
    ) -> impl Iterator<Item = usize> + 'b {
        self.children(id)
            .filter(move |&c| self.nodes[c].local() == local_name)
    }

    /// Depth-first descendants (excluding `id`), in document order.
    pub fn descendants(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack: Vec<usize> = self.nodes[id].children.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n].children.iter().rev());
        }
        out
    }

    pub fn raw_open_tag(&self, id: usize) -> &'a str {
        let n = &self.nodes[id];
        std::str::from_utf8(&self.src[n.start..n.open_end]).unwrap_or("")
    }

    /// Insert `text` inside `id` at offset `at` (default: right after the
    /// start tag). A self-closed `<x/>` is expanded to `<x>text</x>`.
    pub fn insert_into(&self, id: usize, at: Option<usize>, text: String, op: usize) -> Patch {
        let n = &self.nodes[id];
        if n.empty {
            let open = self.raw_open_tag(id).trim_end_matches("/>").trim_end();
            Patch::replace(n, format!("{open}>{text}</{}>", n.name), op)
        } else {
            Patch::insert(at.unwrap_or(n.open_end), text, op)
        }
    }

    /// The element whose start tag begins at byte `start` (nodes are stored
    /// in document order, so this is a binary search).
    pub fn node_at(&self, start: usize) -> Option<usize> {
        let i = self.nodes.partition_point(|n| n.start < start);
        (i < self.nodes.len() && self.nodes[i].start == start).then_some(i)
    }

    /// Unescaped text content of a leaf element such as `<w:t>` or `<v>`.
    pub fn text(&self, id: usize) -> String {
        let n = &self.nodes[id];
        if n.empty {
            return String::new();
        }
        let raw = std::str::from_utf8(&self.src[n.open_end..n.close_start]).unwrap_or("");
        if let Some(inner) = raw
            .strip_prefix("<![CDATA[")
            .and_then(|r| r.strip_suffix("]]>"))
        {
            return inner.to_string();
        }
        quick_xml::escape::unescape(raw)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw.to_string())
    }
}

fn push(
    nodes: &mut Vec<Node>,
    stack: &mut [usize],
    root: &mut Option<usize>,
    e: &BytesStart,
    pos: usize,
    empty: bool,
) -> Result<usize> {
    let name = e.name().as_ref().to_string();
    let mut attrs = Vec::new();
    for a in e.attributes().with_checks(false) {
        let a = a?;
        let k = a.key.as_ref().to_string();
        // Entities only. `Attribute::normalized_value` would also turn tab,
        // CR and LF into spaces, which the old `unescape_value` did not.
        let v = quick_xml::escape::unescape(&a.value)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| a.value.clone().into_owned());
        attrs.push((k, v));
    }
    let id = nodes.len();
    nodes.push(Node {
        name,
        start: pos,
        open_end: pos,
        close_start: pos,
        end: pos,
        attrs,
        children: Vec::new(),
        parent: stack.last().copied(),
        empty,
    });
    match stack.last() {
        Some(&p) => nodes[p].children.push(id),
        None => {
            if root.is_none() {
                *root = Some(id);
            }
        }
    }
    Ok(id)
}

pub fn esc_text(s: &str) -> String {
    quick_xml::escape::partial_escape(s).into_owned()
}

pub fn esc_attr(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

/// A splice on the original bytes: replace `start..end` with `text`.
#[derive(Debug, Clone)]
pub struct Patch {
    pub start: usize,
    pub end: usize,
    pub text: String,
    /// Which op produced it: orders inserts at the same offset, and names
    /// the ops in conflict messages.
    pub op: usize,
}

impl Patch {
    pub fn replace(n: &Node, text: String, op: usize) -> Patch {
        Patch { start: n.start, end: n.end, text, op }
    }
    pub fn remove(n: &Node, op: usize) -> Patch {
        Patch::replace(n, String::new(), op)
    }
    pub fn insert(at: usize, text: String, op: usize) -> Patch {
        Patch { start: at, end: at, text, op }
    }
}

pub fn apply(src: &[u8], patches: Vec<Patch>) -> Result<Vec<u8>> {
    apply_at(src, &patches).map(|(out, _)| out)
}

/// Apply patches; also returns where each patch's text starts in the output
/// (indexed like `patches`).
pub fn apply_at(src: &[u8], patches: &[Patch]) -> Result<(Vec<u8>, Vec<usize>)> {
    let mut order: Vec<usize> = (0..patches.len()).collect();
    order.sort_by_key(|&i| (patches[i].start, patches[i].end, patches[i].op));
    let mut out = Vec::with_capacity(src.len() + 256);
    let mut at = vec![0; patches.len()];
    let mut cur = 0usize;
    let mut prev: Option<&Patch> = None;
    for i in order {
        let p = &patches[i];
        if p.start < cur {
            let other = prev.map(|q| q.op + 1).unwrap_or(0);
            bail!(
                "ops {} and {} edit the same element; run them in separate `do` calls",
                other.min(p.op + 1),
                other.max(p.op + 1)
            );
        }
        out.extend_from_slice(&src[cur..p.start]);
        at[i] = out.len();
        out.extend_from_slice(p.text.as_bytes());
        cur = p.end;
        prev = Some(p);
    }
    out.extend_from_slice(&src[cur..]);
    Ok((out, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_text() {
        let src = br#"<?xml version="1.0"?><a x="1"><b>t &amp; u</b><c/></a>"#;
        let d = Doc::parse(src).unwrap();
        let a = d.root;
        assert_eq!(d.node(a).local(), "a");
        let b = d.child(a, "b").unwrap();
        assert_eq!(d.text(b), "t & u");
        let c = d.child(a, "c").unwrap();
        assert!(d.node(c).empty);
        let p = d.insert_into(c, None, "x".into(), 0);
        assert_eq!(apply(src, vec![p]).unwrap(), br#"<?xml version="1.0"?><a x="1"><b>t &amp; u</b><c>x</c></a>"#);
    }

    /// Every node's recorded spans must point at the right bytes of `src`.
    fn assert_spans(src: &[u8]) {
        let d = Doc::parse(src).unwrap();
        for (i, n) in d.nodes.iter().enumerate() {
            let what = format!("node {i} <{}>", n.name);
            assert!(src[n.start..n.open_end].starts_with(format!("<{}", n.name).as_bytes()), "{what} open tag");
            assert_eq!(src[n.open_end - 1], b'>', "{what} open_end");
            assert_eq!(src[n.end - 1], b'>', "{what} end");
            if n.empty {
                assert!(src[n.start..n.end].ends_with(b"/>"), "{what} self-closing");
                assert_eq!((n.open_end, n.close_start), (n.end, n.end), "{what} empty spans");
            } else {
                assert_eq!(&src[n.close_start..n.end], format!("</{}>", n.name).as_bytes(), "{what} close tag");
            }
        }
    }

    #[test]
    fn spans_with_utf8_bom() {
        let mut src = vec![0xEF, 0xBB, 0xBF];
        src.extend_from_slice(b"<?xml version=\"1.0\"?>\n<a><b>x</b><c/></a>");
        assert_spans(&src);
        let d = Doc::parse(&src).unwrap();
        let a = d.node(d.root);
        assert_eq!(&src[a.start..a.end], b"<a><b>x</b><c/></a>");
        let b = d.child(d.root, "b").unwrap();
        assert_eq!(&src[d.node(b).start..d.node(b).end], b"<b>x</b>");
        // A splice lands on the right bytes and keeps the BOM.
        let p = Patch::replace(d.node(b), "<b>y</b>".into(), 0);
        let mut want = vec![0xEF, 0xBB, 0xBF];
        want.extend_from_slice(b"<?xml version=\"1.0\"?>\n<a><b>y</b><c/></a>");
        assert_eq!(apply(&src, vec![p]).unwrap(), want);
    }

    #[test]
    fn spans_with_crlf() {
        let src = b"<?xml version=\"1.0\"?>\r\n<a>\r\n  <b x=\"1\">t\r\nu</b>\r\n  <c/>\r\n</a>\r\n";
        assert_spans(src);
        let d = Doc::parse(src).unwrap();
        let b = d.child(d.root, "b").unwrap();
        assert_eq!(&src[d.node(b).start..d.node(b).end], b"<b x=\"1\">t\r\nu</b>");
        // Text content is read as written, CRLF included.
        assert_eq!(d.text(b), "t\r\nu");
        let c = d.child(d.root, "c").unwrap();
        let p = d.insert_into(c, None, "z".into(), 0);
        assert_eq!(
            apply(src, vec![p]).unwrap(),
            b"<?xml version=\"1.0\"?>\r\n<a>\r\n  <b x=\"1\">t\r\nu</b>\r\n  <c>z</c>\r\n</a>\r\n"
        );
    }

    #[test]
    fn attribute_entities_are_unescaped() {
        let src = br#"<a n="Q&amp;A" m="&lt;&quot;&apos;&#65;&#x42;&gt;"><b k="&amp;amp;"/></a>"#;
        assert_spans(src);
        let d = Doc::parse(src).unwrap();
        let a = d.node(d.root);
        assert_eq!(a.attr("n"), Some("Q&A"));
        assert_eq!(a.attr("m"), Some("<\"'AB>"));
        assert_eq!(&src[a.start..a.open_end], br#"<a n="Q&amp;A" m="&lt;&quot;&apos;&#65;&#x42;&gt;">"#);
        // Entities are not unescaped twice.
        let b = d.node(d.child(d.root, "b").unwrap());
        assert_eq!(b.attr("k"), Some("&amp;"));
        assert_eq!(&src[b.start..b.end], br#"<b k="&amp;amp;"/>"#);
    }

    #[test]
    fn attribute_whitespace_is_not_normalized() {
        // Tab, CR and LF inside an attribute value are read as written (XML
        // attribute-value normalization would turn them into spaces).
        let src = b"<a n=\"x\ty\" m=\"p\nq\" k=\"r\r\ns\" e=\"&#9;&#10;&#13;\"><b/></a>";
        assert_spans(src);
        let d = Doc::parse(src).unwrap();
        let a = d.node(d.root);
        assert_eq!(a.attr("n"), Some("x\ty"));
        assert_eq!(a.attr("m"), Some("p\nq"));
        assert_eq!(a.attr("k"), Some("r\r\ns"));
        assert_eq!(a.attr("e"), Some("\t\n\r"));
        assert_eq!(&src[a.start..a.open_end], &src[..src.len() - b"<b/></a>".len()]);
    }

    #[test]
    fn escape_helpers() {
        assert_eq!(esc_text("a&b<c>d\"e'f"), "a&amp;b&lt;c&gt;d\"e'f");
        assert_eq!(esc_attr("a&b<c>d\"e'f"), "a&amp;b&lt;c&gt;d&quot;e&apos;f");
        assert_eq!(esc_text("plain"), "plain");
        // quick-xml 0.42 writes CR as a character reference, because a literal
        // CR would be read back as LF by any XML parser.
        assert_eq!(esc_text("a\rb"), "a&#13;b");
        assert_eq!(esc_attr("a\rb"), "a&#13;b");
        // Round trip through the parser.
        let src = format!("<a v=\"{}\"><t>{}</t></a>", esc_attr("x&\"y"), esc_text("1 < 2 & 3")).into_bytes();
        let d = Doc::parse(&src).unwrap();
        assert_eq!(d.node(d.root).attr("v"), Some("x&\"y"));
        let t = d.child(d.root, "t").unwrap();
        assert_eq!(d.text(t), "1 < 2 & 3");
    }

    #[test]
    fn malformed_xml_is_an_error() {
        assert!(Doc::parse(b"<a><b></a></b>").is_err());
        assert!(Doc::parse(b"<a><b>").is_err());
        assert!(Doc::parse(b"   ").is_err());
        // quick-xml 0.42 validates UTF-8 while reading.
        assert!(Doc::parse(&[&b"<a>"[..], &[0xFF], &b"</a>"[..]].concat()).is_err());
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        let nested = |d: usize| format!("<a>{}x{}</a>", "<b>".repeat(d), "</b>".repeat(d));
        // Right at the limit still parses (the root counts as one level).
        assert!(Doc::parse(nested(MAX_DEPTH - 1).as_bytes()).is_ok());
        let e = Doc::parse(nested(MAX_DEPTH).as_bytes()).err().expect("too deep");
        assert!(e.to_string().contains("nested too deep"), "{e}");
        // A file far deeper than any stack could recurse through.
        let e = Doc::parse(nested(200_000).as_bytes()).err().expect("too deep");
        assert!(e.to_string().contains("nested too deep"), "{e}");
        // Unclosed, too: the limit is hit while reading, before the mismatch.
        let e = Doc::parse("<a>".repeat(100_000).as_bytes()).err().expect("too deep");
        assert!(e.to_string().contains("nested too deep"), "{e}");
    }

    #[test]
    fn patch_conflict() {
        let src = b"0123456789";
        let p = |s, e, op| Patch { start: s, end: e, text: "x".into(), op };
        assert_eq!(apply(src, vec![p(1, 3, 0), p(5, 6, 1)]).unwrap(), b"0x34x6789");
        assert!(apply(src, vec![p(1, 4, 0), p(3, 6, 1)]).is_err());
    }
}
