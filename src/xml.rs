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
        let mut reader = Reader::from_reader(src);
        reader.config_mut().trim_text(false);
        reader.config_mut().check_end_names = true;
        let mut nodes: Vec<Node> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut root = None;
        loop {
            let pos = reader.buffer_position() as usize;
            let ev = reader
                .read_event()
                .with_context(|| format!("XML error near byte {pos}"))?;
            match ev {
                Event::Start(e) => {
                    let id = push(&mut nodes, &mut stack, &mut root, &e, pos, false)?;
                    nodes[id].open_end = reader.buffer_position() as usize;
                    stack.push(id);
                }
                Event::Empty(e) => {
                    let id = push(&mut nodes, &mut stack, &mut root, &e, pos, true)?;
                    let end = reader.buffer_position() as usize;
                    let n = &mut nodes[id];
                    n.open_end = end;
                    n.close_start = end;
                    n.end = end;
                }
                Event::End(_) => {
                    let id = stack.pop().context("unbalanced XML")?;
                    nodes[id].close_start = pos;
                    nodes[id].end = reader.buffer_position() as usize;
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
    let name = String::from_utf8(e.name().as_ref().to_vec())?;
    let mut attrs = Vec::new();
    for a in e.attributes().with_checks(false) {
        let a = a?;
        let k = String::from_utf8(a.key.as_ref().to_vec())?;
        let v = a
            .unescape_value()
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(&a.value).into_owned());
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

    #[test]
    fn patch_conflict() {
        let src = b"0123456789";
        let p = |s, e, op| Patch { start: s, end: e, text: "x".into(), op };
        assert_eq!(apply(src, vec![p(1, 3, 0), p(5, 6, 1)]).unwrap(), b"0x34x6789");
        assert!(apply(src, vec![p(1, 4, 0), p(3, 6, 1)]).is_err());
    }
}
