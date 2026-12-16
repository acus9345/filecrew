//! The AcroForm: the field tree, what each field holds, and the edits that
//! `set` and `clear` make to it.
//!
//! A field is a terminal node of the `/Fields` tree (one with no child that
//! has its own `/T`). Its widgets are the annotations that draw it: the node
//! itself when field and widget are one dictionary, or its `/Kids`.

use super::ap::{self, Style};
use super::file::{File, Indirect};
use super::lex::{Dict, Obj, Val};
use super::text::{decode_text, name_syntax, name_text, num, string_syntax};
use super::update::{Splice, Updates};
use crate::{cell, q};
use anyhow::{Result, bail};
use std::collections::{HashMap, HashSet};
use std::cell::RefCell;
use std::rc::Rc;

/// `/Ff` bits (the spec numbers them from 1).
pub mod flag {
    pub const READ_ONLY: u32 = 1;
    pub const REQUIRED: u32 = 1 << 1;
    pub const MULTILINE: u32 = 1 << 12;
    pub const PASSWORD: u32 = 1 << 13;
    pub const RADIO: u32 = 1 << 15;
    pub const PUSH: u32 = 1 << 16;
    pub const COMBO: u32 = 1 << 17;
    pub const EDIT: u32 = 1 << 18;
    pub const FILE_SELECT: u32 = 1 << 20;
    pub const MULTI_SELECT: u32 = 1 << 21;
    pub const COMB: u32 = 1 << 24;
    pub const RICH_TEXT: u32 = 1 << 25;
}

/// Deepest `/Kids` nesting followed, and most field nodes visited.
const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 100_000;
/// Options shown in a `see` line and in a zoomed view.
const SHOWN_OPTS: usize = 12;
const ZOOM_OPTS: usize = 100;
/// Most `/Opt` entries read, and most appearance states one field may have.
const MAX_OPTIONS: usize = 10_000;
const MAX_STATES: usize = 1_000;

static EMPTY: Dict = Dict { entries: Vec::new(), close: 0, dups: Vec::new() };

/// An indirect dictionary: a field or a widget.
#[derive(Clone)]
pub struct Node {
    pub num: u32,
    ind: Rc<Indirect>,
}

impl Node {
    pub fn dict(&self) -> &Dict {
        self.ind.dict().unwrap_or(&EMPTY)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Check,
    Radio,
    Button,
    Choice,
    Signature,
    Unknown,
}

pub struct Field {
    /// The full name, `addr.city`.
    pub name: String,
    /// The field first, then its ancestors.
    pub lineage: Vec<Node>,
    pub widgets: Vec<Node>,
    pub kind: Kind,
    pub ff: u32,
    /// Set when a widget of this field is also another field's: edits are refused.
    pub shared: Option<String>,
}

impl Field {
    pub fn node(&self) -> &Node {
        &self.lineage[0]
    }
    /// An inheritable key: the field's own value, else the nearest ancestor's.
    pub fn get(&self, key: &str) -> Option<&Obj> {
        self.lineage.iter().find_map(|n| n.dict().get(key))
    }
    /// Like `get`, with the number of the object the value is in: a direct
    /// value's offsets mean something only inside that object.
    pub fn get_in(&self, key: &str) -> Option<(u32, &Obj)> {
        self.lineage.iter().find_map(|n| n.dict().get(key).map(|o| (n.num, o)))
    }
    pub fn has(&self, bit: u32) -> bool {
        self.ff & bit != 0
    }
}

pub struct AcroForm {
    pub dict: Dict,
    /// The object the dictionary's bytes are in: its own, or the catalog.
    pub owner: u32,
}

pub struct Form<'f, 'a> {
    pub file: &'f File<'a>,
    catalog: Rc<Indirect>,
    pub acro: Option<AcroForm>,
    pub fields: Vec<Field>,
    by_name: HashMap<String, Vec<usize>>,
    /// Parsed `/Opt` arrays, by the array's object number (or, for a direct
    /// array, its offset), so a list shared by many fields is read once.
    opt_cache: RefCell<HashMap<OptKey, Rc<Vec<Opt>>>>,
}

/// Where an `/Opt` array lives: an object number and a byte offset can be the
/// same number, so they are kept apart. A direct array is named by the object
/// it is in and its offset there (an object in an object stream has offsets of
/// its own).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum OptKey {
    Obj(u32),
    At(u32, usize),
}

/// One entry of a choice field's `/Opt`.
pub struct Opt {
    pub export: String,
    pub display: String,
}

/// What a widget should show.
enum Look<'a> {
    /// A line of text (or several, in a multiline field).
    Text(&'a str, bool),
    /// A list box: every option, with the selected indices.
    List(Vec<String>, Vec<usize>),
}

/// An appearance stream to write: its size, the font it needs and its content.
struct Drawn {
    width: f64,
    height: f64,
    font: Option<ap::FontInfo>,
    content: Vec<u8>,
}

/// What an op decided to put in a field.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Text(String),
    Check(bool),
    /// The state name, or `None` for all off.
    Radio(Option<Vec<u8>>),
    Choice { export: String, display: String, index: Option<usize> },
}

pub enum Value {
    None,
    Text(String),
    Name(Vec<u8>),
    List(Vec<String>),
    Stream,
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

impl<'f, 'a> Form<'f, 'a> {
    pub fn load(file: &'f File<'a>) -> Result<Form<'f, 'a>> {
        let Some(root) = file.trailer.get("Root").and_then(Obj::reference) else {
            bail!("damaged PDF: no /Root");
        };
        let catalog = file.get(root)?;
        let Some(cd) = catalog.dict() else { bail!("damaged PDF: the catalog is not a dictionary") };
        let mut form = Form { file, catalog: catalog.clone(), acro: None, fields: Vec::new(), by_name: HashMap::new(), opt_cache: RefCell::new(HashMap::new()) };
        let Some(a) = cd.get("AcroForm") else { return Ok(form) };
        let r = file.resolve(a)?;
        let Some(d) = r.obj().dict() else { bail!("damaged PDF: /AcroForm is not a dictionary") };
        form.acro = Some(AcroForm { dict: d.clone(), owner: r.owner.unwrap_or(root) });
        if let Some(fields) = d.get("Fields") {
            let arr = file.resolve(fields)?;
            if let Some(items) = arr.obj().array() {
                let mut w = Walk { file, fields: Vec::new(), seen: HashSet::new(), widget_of: HashMap::new(), nodes: 0 };
                for item in items {
                    w.visit(item, &[], "", 0)?;
                }
                form.fields = w.fields;
            }
        }
        for (i, f) in form.fields.iter().enumerate() {
            form.by_name.entry(f.name.clone()).or_default().push(i);
        }
        Ok(form)
    }

    fn acro_get(&self, key: &str) -> Option<&Obj> {
        self.acro.as_ref().and_then(|a| a.dict.get(key))
    }

    /// Pages in the document (the page tree root's `/Count`).
    /// `None` when it can't be read; the count is only for the header line.
    pub fn pages(&self) -> Option<usize> {
        let p = self.catalog.dict()?.get("Pages")?;
        let r = self.file.resolve(p).ok()?;
        r.obj().dict()?.get("Count")?.int().and_then(|n| usize::try_from(n).ok())
    }

    /// `f3`, or a full field name, to an index into `fields`.
    pub fn resolve_ref(&self, r: &str) -> Result<usize> {
        let r = r.trim();
        let n = self.fields.len();
        if let Some(i) = crate::num(&r.to_ascii_lowercase(), "f") {
            if i >= 1 && i <= n {
                return Ok(i - 1);
            }
            bail!("no field {r}: this PDF has {}", crate::plural(n, "form field"));
        }
        let pick = |hits: &[usize]| -> Result<usize> {
            match hits {
                [one] => Ok(*one),
                _ => bail!(
                    "the name '{r}' is used by {} fields ({}); use their f-refs",
                    hits.len(),
                    hits.iter().take(4).map(|i| format!("f{}", i + 1)).collect::<Vec<_>>().join(", ")
                ),
            }
        };
        if let Some(hits) = self.by_name.get(r) {
            return pick(hits);
        }
        let folded: Vec<usize> =
            (0..n).filter(|&i| self.fields[i].name.eq_ignore_ascii_case(r)).collect();
        if !folded.is_empty() {
            return pick(&folded);
        }
        let prefix = format!("{r}.");
        if let Some(i) = (0..n).find(|&i| self.fields[i].name.starts_with(&prefix)) {
            bail!("'{r}' is a group of fields, not one field; try {} (f{})", self.fields[i].name, i + 1);
        }
        bail!("no field '{r}': use f1..f{n} or a field name from see")
    }

    /// Resolves a zoom ref: a field, or a range `f3:f9`.
    pub fn range(&self, r: &str) -> Result<Option<std::ops::Range<usize>>> {
        let l = r.trim().to_ascii_lowercase();
        let Some((a, b)) = l.split_once(':') else { return Ok(None) };
        let n = self.fields.len();
        let (Some(a), Some(b)) = (crate::num(a, "f"), crate::num(b, "f")) else { bail!("bad range '{r}': use f3:f9") };
        if a == 0 || b < a || b > n {
            bail!("bad range '{r}' ({})", crate::plural(n, "form field"));
        }
        Ok(Some(a - 1..b))
    }

    // ---- values ----

    pub fn value(&self, f: &Field) -> Result<Value> {
        let Some(v) = f.get("V") else { return Ok(Value::None) };
        let r = self.file.resolve(v)?;
        if r.stream {
            return Ok(Value::Stream);
        }
        Ok(match &r.obj().val {
            Val::Str(s) => Value::Text(decode_text(s)),
            Val::Name(n) => Value::Name(n.clone()),
            Val::Array(items) => Value::List(
                items
                    .iter()
                    .take(MAX_OPTIONS)
                    .filter_map(|o| self.file.resolve(o).ok())
                    .filter_map(|r| r.obj().string().map(decode_text))
                    .collect(),
            ),
            _ => Value::None,
        })
    }

    /// The field's `/Opt`, read once per array however many fields share it.
    pub fn options(&self, f: &Field) -> Result<Rc<Vec<Opt>>> {
        let Some((owner, o)) = f.get_in("Opt") else { return Ok(Rc::new(Vec::new())) };
        let key = o.reference().map_or(OptKey::At(owner, o.start), OptKey::Obj);
        if let Some(hit) = self.opt_cache.borrow().get(&key) {
            return Ok(hit.clone());
        }
        let arr = self.file.resolve(o)?;
        let mut out = Vec::new();
        for item in arr.obj().array().unwrap_or(&[]).iter().take(MAX_OPTIONS) {
            let r = self.file.resolve(item)?;
            match &r.obj().val {
                Val::Str(s) => {
                    let t = decode_text(s);
                    out.push(Opt { export: t.clone(), display: t });
                }
                Val::Array(pair) if pair.len() >= 2 => {
                    let text = |o: &Obj| -> Result<String> {
                        Ok(self.file.resolve(o)?.obj().string().map(decode_text).unwrap_or_default())
                    };
                    out.push(Opt { export: text(&pair[0])?, display: text(&pair[1])? });
                }
                _ => {}
            }
        }
        let out = Rc::new(out);
        self.opt_cache.borrow_mut().insert(key, out.clone());
        Ok(out)
    }

    /// The names of a widget's appearance states other than `Off`.
    fn on_states(&self, w: &Node) -> Result<Vec<Vec<u8>>> {
        let Some(ap) = w.dict().get("AP") else { return Ok(Vec::new()) };
        let Some(ap) = self.file.dict_of(ap)? else { return Ok(Vec::new()) };
        let Some(n) = ap.obj().dict().and_then(|d| d.get("N")) else { return Ok(Vec::new()) };
        let n = self.file.resolve(n)?;
        if n.stream {
            return Ok(Vec::new());
        }
        let Some(d) = n.obj().dict() else { return Ok(Vec::new()) };
        if d.entries.len() > MAX_STATES + 1 {
            bail!("a widget has more than {MAX_STATES} appearance states");
        }
        Ok(d.entries.iter().filter(|e| e.key != b"Off").map(|e| e.key.clone()).collect())
    }

    /// The distinct 'on' state names of a field's widgets, in widget order.
    fn all_states(&self, f: &Field) -> Result<Vec<Vec<u8>>> {
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut out: Vec<Vec<u8>> = Vec::new();
        for w in &f.widgets {
            for s in self.on_states(w)? {
                if seen.insert(s.clone()) {
                    out.push(s);
                }
            }
            if out.len() > MAX_STATES {
                bail!("field '{}' has more than {MAX_STATES} appearance states", f.name);
            }
        }
        Ok(out)
    }

    /// A check box's on-state name.
    fn check_on_state(&self, f: &Field, label: &str) -> Result<Vec<u8>> {
        let mut found = self.all_states(f)?;
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => bail!("{label} '{}' has no 'on' appearance state, so filecrew can't tell what on is", f.name),
            _ => bail!("{label} '{}' has several 'on' states; refusing to guess which one is on", f.name),
        }
    }

    /// A radio group's states, in widget order.
    fn radio_states(&self, f: &Field) -> Result<Vec<Vec<u8>>> {
        self.all_states(f)
    }

    fn is_on(&self, f: &Field) -> Result<bool> {
        Ok(match self.value(f)? {
            Value::Name(n) => n != b"Off",
            Value::None => {
                let mut on = false;
                for w in &f.widgets {
                    on |= w.dict().get("AS").and_then(Obj::name).is_some_and(|n| n != b"Off");
                }
                on
            }
            _ => false,
        })
    }

    /// The value as `see` shows it, and as a change is checked against it.
    pub fn display_value(&self, f: &Field) -> Result<String> {
        Ok(match f.kind {
            Kind::Check => (if self.is_on(f)? { "on" } else { "off" }).to_string(),
            Kind::Radio => match self.value(f)? {
                Value::Name(n) if n != b"Off" => name_text(&n),
                _ => String::new(),
            },
            Kind::Choice => {
                let raw = match self.value(f)? {
                    Value::Text(t) => t,
                    Value::List(l) => l.join(", "),
                    Value::Name(n) => name_text(&n),
                    _ => String::new(),
                };
                let opts = self.options(f)?;
                opts.iter().find(|o| o.export == raw).map_or(raw, |o| o.display.clone())
            }
            _ => match self.value(f)? {
                Value::Text(t) => normalize_newlines(&t),
                Value::Name(n) => name_text(&n),
                Value::List(l) => l.join(", "),
                Value::Stream => "<stream>".into(),
                Value::None => String::new(),
            },
        })
    }

    // ---- see ----

    fn show_name(n: &str) -> String {
        if !n.is_empty() && !n.chars().any(|c| c.is_whitespace() || c == '"' || c == '|') {
            n.to_string()
        } else {
            q(n, 40)
        }
    }

    fn opt_list(&self, f: &Field, max: usize) -> Result<String> {
        let opts = self.options(f)?;
        if opts.is_empty() {
            return Ok(String::new());
        }
        let mut shown: Vec<String> = opts.iter().take(max).map(|o| cell(&o.display, 30)).collect();
        if opts.len() > max {
            shown.push(format!("…+{}", opts.len() - max));
        }
        Ok(format!(" [{}]", shown.join("|")))
    }

    /// The `see` line of field `i`.
    pub fn line(&self, i: usize) -> Result<String> {
        let f = &self.fields[i];
        let label = format!("f{}", i + 1);
        let name = Self::show_name(&f.name);
        let mut s = match f.kind {
            Kind::Text => format!("{label} text {name} {}", q(&self.display_value(f)?, 60)),
            Kind::Check => format!("{label} check {name} {}", self.display_value(f)?),
            Kind::Radio => {
                let list = match self.radio_states(f) {
                    Ok(states) if states.is_empty() => String::new(),
                    Ok(states) => {
                        format!(" [{}]", states.iter().map(|s| cell(&name_text(s), 30)).collect::<Vec<_>>().join("|"))
                    }
                    // Too many to list (and refused for edits).
                    Err(_) => format!(" [more than {MAX_STATES} states]"),
                };
                format!("{label} radio {name} {}{list}", q(&self.display_value(f)?, 60))
            }
            Kind::Choice => {
                format!("{label} choice {name} {}{}", q(&self.display_value(f)?, 60), self.opt_list(f, SHOWN_OPTS)?)
            }
            Kind::Button => format!("{label} button {name}"),
            Kind::Signature => {
                let signed = f.get("V").is_some();
                format!("{label} sig {name} {}", if signed { "signed" } else { "unsigned" })
            }
            Kind::Unknown => format!("{label} field {name}"),
        };
        let mut words: Vec<&str> = Vec::new();
        match f.kind {
            Kind::Text => {
                for (bit, w) in [
                    (flag::MULTILINE, "multiline"),
                    (flag::PASSWORD, "password"),
                    (flag::COMB, "comb"),
                    (flag::RICH_TEXT, "rich"),
                    (flag::FILE_SELECT, "file"),
                ] {
                    if f.has(bit) {
                        words.push(w);
                    }
                }
            }
            Kind::Choice => {
                if !f.has(flag::COMBO) {
                    words.push("list");
                } else if f.has(flag::EDIT) {
                    words.push("editable");
                }
                if f.has(flag::MULTI_SELECT) {
                    words.push("multiselect");
                }
            }
            _ => {}
        }
        if f.has(flag::READ_ONLY) {
            words.push("readonly");
        }
        if f.has(flag::REQUIRED) {
            words.push("required");
        }
        for w in words {
            s.push(' ');
            s.push_str(w);
        }
        Ok(s)
    }

    /// The second line of a zoomed view.
    pub fn detail(&self, i: usize) -> Result<String> {
        let f = &self.fields[i];
        let mut parts = vec![format!("obj {}", f.node().num)];
        if f.name.contains('.') {
            parts.push(format!("full name {}", f.name));
        }
        if f.widgets.len() != 1 {
            parts.push(crate::plural(f.widgets.len(), "widget"));
        }
        if let Some(m) = f.get("MaxLen").and_then(Obj::int) {
            parts.push(format!("maxlen {m}"));
        }
        match f.kind {
            Kind::Check => {
                if let Ok(on) = self.check_on_state(f, "") {
                    parts.push(format!("on-state {}", name_text(&on)));
                }
            }
            Kind::Choice => {
                let opts = self.options(f)?;
                if opts.iter().any(|o| o.export != o.display) {
                    let ex: Vec<String> = opts.iter().take(ZOOM_OPTS).map(|o| cell(&o.export, 30)).collect();
                    parts.push(format!("exports [{}]", ex.join("|")));
                }
                if opts.len() > SHOWN_OPTS {
                    parts.push(format!("options{}", self.opt_list(f, ZOOM_OPTS)?));
                }
            }
            _ => {}
        }
        Ok(format!("  {}", parts.join(" · ")))
    }

    // ---- what blocks editing the whole file ----

    /// Reasons the file as a whole must not be edited, however the ops read.
    pub fn check_editable_file(&self) -> Result<()> {
        if self.catalog.dict().is_some_and(|d| d.get("Perms").is_some()) {
            bail!("PDF has a /Perms entry (certified or signed document); editing could invalidate its signature");
        }
        if self.acro_get("XFA").is_some() {
            bail!("PDF is an XFA form; filecrew fills only AcroForm fields, and an XFA form ignores them");
        }
        if self.acro_get("SigFlags").and_then(Obj::int).is_some_and(|v| v & 1 != 0) {
            bail!("PDF is signed (SigFlags); editing could invalidate the signature");
        }
        if self.fields.iter().any(|f| f.kind == Kind::Signature && f.get("V").is_some()) {
            bail!("PDF has a signed signature field; editing could invalidate the signature");
        }
        Ok(())
    }

    // ---- ops ----

    fn guard(&self, f: &Field, label: &str) -> Result<()> {
        let who = format!("{label} '{}'", f.name);
        if let Some(msg) = &f.shared {
            bail!("{who}: {msg}");
        }
        if f.has(flag::READ_ONLY) {
            bail!("{who} is read-only");
        }
        match f.kind {
            Kind::Button => bail!("{who} is a push button; it has no value to set"),
            Kind::Signature => bail!("{who} is a signature field; filecrew can't sign"),
            Kind::Unknown => bail!("{who} has no field type (/FT), so filecrew doesn't know how to fill it"),
            Kind::Text => {
                if f.has(flag::PASSWORD) {
                    bail!("{who} is a password field; filecrew doesn't fill those");
                }
                if f.has(flag::FILE_SELECT) {
                    bail!("{who} is a file-select field; filecrew doesn't fill those");
                }
                if f.has(flag::COMB) {
                    bail!("{who} is a comb field; filecrew doesn't fill those");
                }
                if f.has(flag::RICH_TEXT) || f.node().dict().get("RV").is_some() {
                    bail!("{who} is a rich text field; filecrew doesn't fill those");
                }
            }
            _ => {}
        }
        if let Some(v) = f.get("V")
            && self.file.resolve(v)?.stream {
                bail!("{who} stores its value as a stream; filecrew doesn't edit those");
            }
        Ok(())
    }

    pub fn change_set(&self, i: usize, value: &str) -> Result<Change> {
        let f = &self.fields[i];
        let label = format!("f{}", i + 1);
        self.guard(f, &label)?;
        let who = format!("{label} '{}'", f.name);
        match f.kind {
            Kind::Text => {
                let text = normalize_newlines(value);
                if let Some(c) = text.chars().find(|&c| c < ' ' && c != '\n') {
                    bail!("{who}: the value contains control character U+{:04X}", c as u32);
                }
                if text.contains('\n') && !f.has(flag::MULTILINE) {
                    bail!("{who} is single-line; line breaks need a multiline field");
                }
                if let Some(max) = f.get("MaxLen").and_then(Obj::int) {
                    let len = text.chars().count();
                    if max >= 0 && len as i64 > max {
                        bail!("{who} holds at most {max} characters; the value has {len}");
                    }
                }
                Ok(Change::Text(text))
            }
            Kind::Check => {
                let on = match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" | "1" => true,
                    "off" | "false" | "no" | "0" => false,
                    _ => bail!("{who} is a check box: set it to on or off, not {}", q(value, 30)),
                };
                if on {
                    self.check_on_state(f, &label)?;
                }
                Ok(Change::Check(on))
            }
            Kind::Radio => {
                let states = self.radio_states(f)?;
                if let Some(s) = states.iter().find(|s| name_text(s) == value) {
                    return Ok(Change::Radio(Some(s.clone())));
                }
                if let Some(s) = states.iter().find(|s| name_text(s).eq_ignore_ascii_case(value.trim())) {
                    return Ok(Change::Radio(Some(s.clone())));
                }
                if value.trim().eq_ignore_ascii_case("off") {
                    return Ok(Change::Radio(None));
                }
                let names: Vec<String> = states.iter().map(|s| name_text(s)).collect();
                bail!("{who} is a radio group: {} is not one of [{}] (or off)", q(value, 30), names.join("|"))
            }
            Kind::Choice => {
                let opts = self.options(f)?;
                let editable = f.has(flag::COMBO) && f.has(flag::EDIT);
                // An exact match always wins (even between options that differ
                // only by case).
                let mut hit = opts
                    .iter()
                    .position(|o| o.display == value)
                    .or_else(|| opts.iter().position(|o| o.export == value));
                // Otherwise, as for radio groups, ignore case and surrounding
                // spaces: 'yes' picks the option 'Yes'. Not in an editable
                // combo box, where typed text is stored as typed. Two options
                // that fit equally well are refused, not guessed between.
                if hit.is_none() && !editable {
                    let want = value.trim();
                    let like: Vec<usize> = (0..opts.len())
                        .filter(|&i| opts[i].display.eq_ignore_ascii_case(want) || opts[i].export.eq_ignore_ascii_case(want))
                        .collect();
                    if like.len() > 1 {
                        let names: Vec<String> = like.iter().take(SHOWN_OPTS).map(|&i| cell(&opts[i].display, 30)).collect();
                        bail!(
                            "{who}: {} fits more than one option [{}], which differ only by case; use the exact spelling",
                            q(value, 30),
                            names.join("|")
                        )
                    }
                    hit = like.first().copied();
                }
                if let Some(ix) = hit {
                    let o = &opts[ix];
                    return Ok(Change::Choice { export: o.export.clone(), display: o.display.clone(), index: Some(ix) });
                }
                if editable {
                    if value.chars().any(|c| c < ' ') {
                        bail!("{who}: the value contains a control character");
                    }
                    return Ok(Change::Choice { export: value.to_string(), display: value.to_string(), index: None });
                }
                let names: Vec<String> = opts.iter().take(SHOWN_OPTS).map(|o| cell(&o.display, 30)).collect();
                bail!("{who}: {} is not one of the options [{}]", q(value, 30), names.join("|"))
            }
            _ => bail!("{who} can't be set"),
        }
    }

    pub fn change_clear(&self, i: usize) -> Result<Change> {
        let f = &self.fields[i];
        let label = format!("f{}", i + 1);
        self.guard(f, &label)?;
        Ok(match f.kind {
            Kind::Text => Change::Text(String::new()),
            Kind::Check => Change::Check(false),
            Kind::Radio => Change::Radio(None),
            Kind::Choice => {
                // An option may itself have an empty export value: clearing selects it.
                let opts = self.options(&self.fields[i])?;
                match opts.iter().position(|o| o.export.is_empty()) {
                    Some(ix) => Change::Choice { export: String::new(), display: opts[ix].display.clone(), index: Some(ix) },
                    None => Change::Choice { export: String::new(), display: String::new(), index: None },
                }
            }
            _ => bail!("{label} can't be cleared"),
        })
    }

    /// The value `display_value` should read back after `change`.
    pub fn expected(change: &Change) -> String {
        match change {
            Change::Text(t) => t.clone(),
            Change::Check(on) => (if *on { "on" } else { "off" }).into(),
            Change::Radio(s) => s.as_deref().map(name_text).unwrap_or_default(),
            Change::Choice { display, .. } => display.clone(),
        }
    }

    /// Queue the edits for field `i`. Returns true if some widget lost its
    /// appearance, so the caller must set `/NeedAppearances`.
    pub fn apply(&self, i: usize, change: &Change, upd: &mut Updates) -> Result<bool> {
        let f = &self.fields[i];
        let node = f.node();
        let mut dropped = false;
        match change {
            Change::Text(t) => {
                let v = if f.has(flag::MULTILINE) { string_syntax(&t.replace('\n', "\r")) } else { string_syntax(t) };
                upd.set_key(node.num, node.dict(), "V", &v);
                let look = Look::Text(t, f.has(flag::MULTILINE));
                dropped |= self.refresh_appearances(f, &look, upd)?;
            }
            Change::Check(on) => {
                let on_state = if *on { self.check_on_state(f, &format!("f{}", i + 1))? } else { b"Off".to_vec() };
                upd.set_key(node.num, node.dict(), "V", &name_syntax(&on_state));
                for w in &f.widgets {
                    let own = self.on_states(w)?;
                    let state = if *on && own.contains(&on_state) { on_state.clone() } else { b"Off".to_vec() };
                    upd.set_key(w.num, w.dict(), "AS", &name_syntax(&state));
                }
            }
            Change::Radio(state) => {
                let v = state.clone().unwrap_or_else(|| b"Off".to_vec());
                upd.set_key(node.num, node.dict(), "V", &name_syntax(&v));
                for w in &f.widgets {
                    let own = self.on_states(w)?;
                    let st = match state {
                        Some(s) if own.contains(s) => s.clone(),
                        _ => b"Off".to_vec(),
                    };
                    upd.set_key(w.num, w.dict(), "AS", &name_syntax(&st));
                }
            }
            Change::Choice { export, display, index } => {
                upd.set_key(node.num, node.dict(), "V", &string_syntax(export));
                if let Some(ix) = node.dict().get("I") {
                    let text = match index {
                        Some(n) => format!("[{n}]"),
                        None if export.is_empty() => "[]".to_string(),
                        None => bail!("f{} '{}' has a selection index (/I); a free-text value can't keep it in step", i + 1, f.name),
                    };
                    upd.splice(node.num, Splice { start: ix.start, end: ix.end, text });
                    upd.drop_dups(node.num, node.dict(), "I");
                } else if f.get("I").is_some() {
                    bail!("f{} '{}' inherits its selection index (/I); filecrew can't update it", i + 1, f.name);
                }
                // A drop-down shows its value on one line; a list box shows every option.
                let look = if f.has(flag::COMBO) {
                    Look::Text(display, false)
                } else {
                    let names = self.options(f)?.iter().map(|o| o.display.clone()).collect();
                    Look::List(names, index.iter().copied().collect())
                };
                dropped |= self.refresh_appearances(f, &look, upd)?;
            }
        }
        Ok(dropped)
    }

    /// Give every widget of a text-like field a new appearance, or drop the
    /// old one. True if any appearance was dropped.
    fn refresh_appearances(&self, f: &Field, look: &Look, upd: &mut Updates) -> Result<bool> {
        let mut dropped = false;
        for w in &f.widgets {
            let built = self.appearance(f, w, look)?;
            match built {
                Some(d) => {
                    let n = upd.alloc()?;
                    upd.add_object(n, ap::form_object(n, d.width, d.height, d.font.as_ref(), &d.content));
                    let wd = w.dict();
                    let new_n = format!("{n} 0 R");
                    // Only /N is replaced when the widget has a direct /AP with one; other keys (/D, /R) stay.
                    let ap = wd.get("AP").and_then(Obj::dict);
                    match ap.and_then(|d| d.entry("N")) {
                        Some(e) => {
                            upd.splice(w.num, Splice { start: e.val.start, end: e.val.end, text: new_n });
                            upd.drop_dups(w.num, ap.unwrap_or(&EMPTY), "N");
                            upd.drop_dups(w.num, wd, "AP");
                        }
                        None => upd.set_key(w.num, wd, "AP", &format!("<</N {new_n}>>")),
                    }
                }
                None => {
                    upd.remove_key(w.num, w.dict(), "AP");
                    dropped = true;
                }
            }
        }
        Ok(dropped)
    }

    /// A widget's new appearance, or `None` if filecrew can't draw it.
    fn appearance(&self, f: &Field, w: &Node, look: &Look) -> Result<Option<Drawn>> {
        let Some(style) = self.style_of(f, w)? else { return Ok(None) };
        let (content, uses_font) = match look {
            Look::Text(text, multiline) => (ap::text_content(&style, text, *multiline), !text.is_empty()),
            Look::List(options, selected) => {
                let top = f.get("TI").and_then(Obj::int).and_then(|t| usize::try_from(t).ok()).unwrap_or(0);
                (ap::list_content(&style, options, selected, top), !options.is_empty())
            }
        };
        Ok(content.map(|content| Drawn {
            width: style.w,
            height: style.h,
            font: if uses_font { style.font.clone() } else { None },
            content,
        }))
    }

    /// Size, font, colours and alignment of a widget, or `None` if it has a
    /// shape or default appearance this module doesn't draw (a rotated
    /// widget, no `/DA`).
    fn style_of(&self, f: &Field, w: &Node) -> Result<Option<Style>> {
        let wd = w.dict();
        let Some(rect) = wd.get("Rect").and_then(Obj::array) else { return Ok(None) };
        let nums: Vec<f64> = rect.iter().filter_map(Obj::num).collect();
        let [x1, y1, x2, y2] = nums[..] else { return Ok(None) };
        let (width, height) = ((x2 - x1).abs(), (y2 - y1).abs());

        let mk = match wd.get("MK") {
            Some(m) => self.file.dict_of(m)?.and_then(|r| r.obj().dict().cloned()),
            None => None,
        };
        if mk.as_ref().and_then(|m| m.get("R")).and_then(Obj::int).is_some_and(|r| r % 360 != 0) {
            return Ok(None);
        }
        let colors = |key: &str, stroke: bool| -> Option<String> {
            let arr = mk.as_ref()?.get(key)?.array()?;
            let v: Vec<f64> = arr.iter().filter_map(Obj::num).collect();
            let v: Vec<String> = v.into_iter().map(num).collect();
            match v.len() {
                1 => Some(format!("{} {}", v[0], if stroke { "G" } else { "g" })),
                3 => Some(format!("{} {}", v.join(" "), if stroke { "RG" } else { "rg" })),
                4 => Some(format!("{} {}", v.join(" "), if stroke { "K" } else { "k" })),
                _ => None,
            }
        };
        let bg = colors("BG", false);
        let border = colors("BC", true).map(|c| {
            let bs = wd
                .get("BS")
                .and_then(|b| self.file.dict_of(b).ok().flatten())
                .and_then(|r| r.obj().dict().and_then(|d| d.get("W")).and_then(Obj::num));
            let border = wd.get("Border").and_then(Obj::array).and_then(|a| a.get(2)).and_then(Obj::num);
            (c, bs.or(border).unwrap_or(1.0).max(0.0))
        });

        let da = match w.dict().get("DA").or_else(|| f.get("DA")).or_else(|| self.acro_get("DA")) {
            Some(o) => self.file.resolve(o)?.obj().string().and_then(ap::parse_da),
            None => None,
        };
        let Some(da) = da else { return Ok(None) };
        let dr = f.get("DR").or_else(|| w.dict().get("DR")).or_else(|| self.acro_get("DR"));
        let font = ap::load_font(self.file, dr, &da.font)?;
        let q = match f.get("Q").or_else(|| self.acro_get("Q")) {
            Some(o) => self.file.resolve(o)?.obj().int().unwrap_or(0),
            None => 0,
        };
        Ok(Some(Style { w: width, h: height, da, font, q, bg, border }))
    }

    /// `/NeedAppearances true` in the AcroForm, if it is not already.
    pub fn ensure_need_appearances(&self, upd: &mut Updates) {
        if let Some(a) = &self.acro
            && !a.dict.get("NeedAppearances").is_some_and(Obj::is_true) {
                upd.set_key(a.owner, &a.dict, "NeedAppearances", "true");
            }
    }
}

struct Walk<'f, 'a> {
    file: &'f File<'a>,
    fields: Vec<Field>,
    seen: HashSet<u32>,
    /// Which field first claimed each widget object.
    widget_of: HashMap<u32, usize>,
    nodes: usize,
}

impl Walk<'_, '_> {
    fn visit(&mut self, o: &Obj, above: &[Node], prefix: &str, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            bail!("form fields are nested more than {MAX_DEPTH} deep");
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            bail!("form has more than {MAX_NODES} field nodes");
        }
        let Some(n) = o.reference() else { bail!("damaged PDF: a form field is a direct object, not a reference") };
        if !self.seen.insert(n) {
            return Ok(());
        }
        let Some((_, ind)) = self.file.follow_ref(o)? else { return Ok(()) };
        if ind.dict().is_none() || ind.stream {
            return Ok(());
        }
        let node = Node { num: n, ind };
        let mut name = prefix.to_string();
        if let Some(t) = node.dict().get("T").and_then(Obj::string) {
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&decode_text(t));
        }
        let mut lineage = vec![node.clone()];
        lineage.extend(above.iter().cloned());

        let kids = match node.dict().get("Kids") {
            Some(k) => Some(self.file.resolve(k)?),
            None => None,
        };
        let kids: &[Obj] = kids.as_ref().and_then(|r| r.obj().array()).unwrap_or(&[]);
        // A widget listed twice counts once.
        let mut listed: HashSet<u32> = HashSet::new();
        let mut kid_nodes: Vec<(&Obj, Node)> = Vec::new();
        for k in kids {
            let Some((kn, ind)) = self.file.follow_ref(k)? else { bail!("damaged PDF: a /Kids entry is not a reference") };
            if ind.dict().is_some() && !ind.stream && listed.insert(kn) {
                kid_nodes.push((k, Node { num: kn, ind }));
            }
        }
        if kid_nodes.iter().any(|(_, k)| k.dict().get("T").is_some()) {
            for (ko, k) in &kid_nodes {
                if k.dict().get("T").is_some() {
                    self.visit(ko, &lineage, &name, depth + 1)?;
                }
            }
            return Ok(());
        }
        let widgets: Vec<Node> = if kid_nodes.is_empty() { vec![node.clone()] } else { kid_nodes.into_iter().map(|(_, k)| k).collect() };
        let ff = lineage
            .iter()
            .find_map(|l| l.dict().get("Ff"))
            .and_then(Obj::int)
            // Some writers store the 32 flag bits as a negative number.
            .map_or(0, |v| v as u32);
        let ft = lineage
            .iter()
            .find_map(|l| l.dict().get("FT"))
            .or_else(|| widgets.iter().find_map(|w| w.dict().get("FT")))
            .and_then(Obj::name);
        let kind = match ft {
            Some(b"Tx") => Kind::Text,
            Some(b"Btn") if ff & flag::PUSH != 0 => Kind::Button,
            Some(b"Btn") if ff & flag::RADIO != 0 => Kind::Radio,
            Some(b"Btn") => Kind::Check,
            Some(b"Ch") => Kind::Choice,
            Some(b"Sig") => Kind::Signature,
            _ => Kind::Unknown,
        };
        // A widget drawn by two fields can't be edited for one without the other.
        let mine = self.fields.len();
        let mut shared = None;
        for w in &widgets {
            if let Some(&other) = self.widget_of.get(&w.num) {
                let msg = format!(
                    "widget object {} is shared by fields '{}' and '{}'; filecrew won't edit either",
                    w.num, self.fields[other].name, name
                );
                self.fields[other].shared = Some(msg.clone());
                shared = Some(msg);
            } else {
                self.widget_of.insert(w.num, mine);
            }
        }
        self.fields.push(Field { name, lineage, widgets, kind, ff, shared });
        Ok(())
    }
}
