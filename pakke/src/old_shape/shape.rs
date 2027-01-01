use crate::{
    MAX_DEPTH, Number as _, PakError, PakReason, Slots,
    shape::{ALIAS, FORMAT, LIKE, MAX_ITEMS, MAX_LEN, last_names},
    table::{ARRAY_COLUMNS, Kind},
    types::Budget,
};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::mem;

const NODE_MEMORY: usize = 256;

const MAX_SHAPE_DEPTH: usize = 2 * MAX_DEPTH;

#[derive(Clone)]
pub struct Node<'t> {
    pub form: Form,
    pub label: &'t str,
    pub max_len: usize,
    pub max_items: usize,
    pub is_alias: bool,
    pub message: Option<usize>,
    pub variants: Vec<Variant<'t>>,
    pub columns: Option<usize>,
    pub size: Option<usize>,
    pub flat: bool,
}
impl Node<'_> {
    pub fn without_text(self) -> Node<'static> {
        let variants = self.variants.into_iter().map(|variant| Variant {
            name: "",
            parts: variant
                .parts
                .into_iter()
                .map(|part| Part { name: "", ..part })
                .collect(),
        });
        Node {
            label: "",
            variants: variants.collect(),
            ..self
        }
    }

    pub fn is_byte(&self) -> bool {
        let byte = Number {
            what: What::Unsigned,
            bits: 8,
            nonzero: false,
        };
        self.form == Form::Number(byte) && !self.is_alias
    }

    pub fn is_inline(&self) -> bool {
        self.label.starts_with("ArrayVec<") || self.label.starts_with("ArrayString<")
    }

    pub fn has_length(&self) -> bool {
        match self.form {
            Form::Text | Form::List | Form::Set | Form::Map => true,
            Form::Number(_)
            | Form::Bytes(_)
            | Form::Struct
            | Form::Enum
            | Form::Boxed
            | Form::Array(_)
            | Form::Secret
            | Form::Handwritten => false,
        }
    }

    pub fn is_option(&self) -> bool {
        self.label == "Option"
    }

    #[cfg(feature = "std")]
    pub fn has_messages(&self) -> bool {
        matches!(self.label, "tuple" | "Result")
    }

    pub fn single_chunk(&self) -> bool {
        match self.form {
            Form::Number(number) => number.bits <= 64 && !self.is_alias,
            _ => self.flat,
        }
    }

    pub fn is_named(&self) -> bool {
        self.label.starts_with("struct ") || self.label.starts_with("enum ")
    }

    pub fn name(&self) -> &str {
        let name = self.label.strip_prefix("struct ");
        let name = name.or_else(|| self.label.strip_prefix("enum "));
        name_of(name.unwrap_or(self.label))
    }

    pub fn type_args(&self) -> &str {
        self.label.split_once('<').map_or("", |(_, args)| args)
    }

    pub fn is_derived(&self) -> bool {
        let name = self.label.split('<').next().unwrap_or_default();
        self.is_named() && !name.contains("::")
    }

    pub fn can_name_tuple(&self, tuple: &Self) -> bool {
        tuple.label == "tuple"
            && self.form == Form::Struct
            && self.is_derived()
            && !tuple.parts().is_empty()
            && tuple.parts().iter().all(Part::is_positional)
            && !self.parts().is_empty()
            && self.parts().iter().all(|part| !part.is_positional())
    }

    pub fn names(&self) -> Vec<&str> {
        match self.form {
            Form::Enum => self.variants.iter().map(|variant| variant.name).collect(),
            _ => self.parts().iter().map(|part| part.name).collect(),
        }
    }

    pub fn parts(&self) -> &[Part<'_>] {
        match self.variants.as_slice() {
            [only] => &only.parts,
            _ => &[],
        }
    }
}

pub fn written(nodes: &[Node<'_>], index: usize) -> String {
    let node = &nodes[index];
    if let Some(message) = node.message {
        return format!("PakBytes<{}>", written(nodes, message));
    }

    let parts = node.variants.iter().flat_map(|variant| &variant.parts);
    let parts = || {
        let parts: Vec<_> = parts.map(|part| written(nodes, part.node)).collect();
        parts.join(", ")
    };
    match node.form {
        Form::Array(count) => format!("[{}; {count}]", parts()),
        Form::Struct if node.label == "tuple" && node.parts().len() == 1 => {
            format!("({},)", parts())
        }
        Form::Struct if node.label == "tuple" => format!("({})", parts()),
        Form::List if node.is_inline() => node.label.replacen('_', &parts(), 1),
        Form::Boxed | Form::List => format!("{}<{}>", node.label, parts()),
        Form::Set => format!("set<{}>", parts()),
        Form::Map => format!("map<{}>", parts()),
        Form::Enum if matches!(node.label, "Option" | "Result") => {
            format!("{}<{}>", node.label, parts())
        }
        Form::Struct | Form::Enum if node.is_named() => {
            let name = node.label.split_once(' ');
            name.map_or(node.label, |(_, name)| name).to_owned()
        }
        Form::Secret => "a secret".to_owned(),
        Form::Handwritten => format!("the handwritten {}", node.label),
        Form::Number(_) | Form::Text | Form::Bytes(_) | Form::Struct | Form::Enum => {
            node.label.to_owned()
        }
    }
}

#[derive(Clone, Default)]
pub struct Variant<'t> {
    pub name: &'t str,
    pub parts: Vec<Part<'t>>,
}
impl<'t> Variant<'t> {
    fn single(name: &'t str, node: usize) -> Self {
        Self {
            name,
            parts: vec![Part { name: "", node }],
        }
    }
}

#[derive(Clone)]
pub struct Part<'t> {
    pub name: &'t str,
    pub node: usize,
}
impl Part<'_> {
    pub fn is_positional(&self) -> bool {
        !self.name.is_empty() && self.name.bytes().all(|byte| byte.is_ascii_digit())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Number(Number),
    Text,
    Bytes(usize),
    Struct,
    Enum,
    Boxed,
    Array(usize),
    List,
    Set,
    Map,
    Secret,
    Handwritten,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Number {
    pub what: What,
    pub bits: u32,
    pub nonzero: bool,
}
impl Number {
    fn parse(label: &str) -> Option<Self> {
        let inner = label
            .strip_prefix("NonZero<")
            .and_then(|label| label.strip_suffix('>'));
        let nonzero = inner.is_some();
        if let Some(per) = label.strip_prefix("PakFixed<") {
            let per = per.strip_suffix('>')?.parse().ok()?;
            return Some(Self {
                what: What::Fixed { per },
                bits: 64,
                nonzero: false,
            });
        }
        let (what, bits) = match inner.unwrap_or(label) {
            "u8" => (What::Unsigned, 8),
            "u16" => (What::Unsigned, 16),
            "u32" => (What::Unsigned, 32),
            "u64" | "usize" => (What::Unsigned, 64),
            "u128" => (What::Unsigned, 128),
            "i8" => (What::Signed, 8),
            "i16" => (What::Signed, 16),
            "i32" => (What::Signed, 32),
            "i64" | "isize" => (What::Signed, 64),
            "i128" => (What::Signed, 128),
            "f32" if !nonzero => (What::Float, 32),
            "f64" if !nonzero => (What::Float, 64),
            "bool" if !nonzero => (What::Bool, 8),
            "char" if !nonzero => (What::Char, 32),
            _ => return None,
        };
        Some(Self {
            what,
            bits,
            nonzero,
        })
    }

    pub fn fits(self, into: Self) -> bool {
        let bits = match (self.what, into.what) {
            (What::Unsigned, What::Signed) => self.bits < into.bits,
            (from, to) => from == to && self.bits <= into.bits,
        };
        bits && (self.nonzero || !into.nonzero)
    }

    pub fn kind(self) -> Kind {
        let bytes = (self.bits / 8) as u8;
        match self.what {
            What::Unsigned => Kind::unsigned(bytes),
            What::Signed | What::Fixed { per: _ } => Kind::signed(bytes),
            What::Float => Kind::float(bytes),
            What::Bool => bool::KIND,
            What::Char => char::KIND,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum What {
    Unsigned,
    Signed,
    Float,
    Fixed { per: u32 },
    Bool,
    Char,
}

const IP_ADDR: &str = "\
enum IpAddr
IpAddr::V4
IpAddr::V4.0: Ipv4Addr
IpAddr::V6
IpAddr::V6.0: Ipv6Addr
";
const SOCKET_ADDR: &str = "\
enum SocketAddr
SocketAddr::V4
SocketAddr::V4.0: struct std::SocketAddrV4
SocketAddr::V4.0.ip: Ipv4Addr
SocketAddr::V4.0.port: u16
SocketAddr::V6
SocketAddr::V6.0: struct std::SocketAddrV6
SocketAddr::V6.0.ip: Ipv6Addr
SocketAddr::V6.0.port: u16
SocketAddr::V6.0.flowinfo: u32
SocketAddr::V6.0.scope_id: u32
";

pub fn parse<'t>(text: &'t str, budget: &Budget) -> Result<Vec<Node<'t>>, PakError> {
    parse_with(text, Some(budget))
}

pub fn parse_current(text: &str) -> Result<Vec<Node<'_>>, PakError> {
    parse_with(text, None)
}

fn parse_with<'t>(text: &'t str, budget: Option<&Budget>) -> Result<Vec<Node<'t>>, PakError> {
    let mut lines = Lines {
        rest: text,
        line: 0,
        nodes: Vec::new(),
        active: Vec::new(),
        written: BTreeMap::new(),
        depth: 0,
        deepest: 0,
        budget,
    };

    let format = lines.advance().strip_prefix("format ");
    match format.and_then(|format| format.parse::<usize>().ok()) {
        Some(FORMAT) => {}
        Some(format) => return Err(PakReason::OtherFormat { format }.into()),
        None => return Err(wrong(1)),
    }

    let root = lines.advance();
    lines.ty("", root)?;
    if !lines.rest.is_empty() {
        return Err(wrong(lines.line + 1));
    }

    let mut nodes = lines.nodes;
    measure(&mut nodes)?;
    Ok(nodes)
}

#[cold]
fn wrong(line: u64) -> PakError {
    PakError::invalid("invalid shape at line number", Some(line))
}

struct Written {
    node: usize,
    levels: usize,
}

struct Lines<'t, 'b> {
    rest: &'t str,
    line: u64,
    nodes: Vec<Node<'t>>,
    active: Vec<(&'t str, usize)>,
    written: BTreeMap<&'t str, Written>,
    depth: usize,
    deepest: usize,
    budget: Option<&'b Budget>,
}
impl<'t> Lines<'t, '_> {
    fn peek(&self) -> (&'t str, &'t str) {
        let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
        (line.strip_suffix('\r').unwrap_or(line), rest)
    }

    fn advance(&mut self) -> &'t str {
        let (line, rest) = self.peek();
        self.rest = rest;
        self.line += 1;
        line
    }

    fn ty(&mut self, path: &'t str, label: &'t str) -> Result<usize, PakError> {
        self.charge(NODE_MEMORY)?;
        self.check_depth(1)?;

        if let Some(path) = label.strip_prefix(LIKE) {
            let Some(same) = self.written.get(path) else {
                return Err(wrong(self.line));
            };
            let (node, levels) = (same.node, same.levels);
            self.check_depth(levels)?;
            return Ok(node);
        }

        let (label, items) = cut(label, MAX_ITEMS);
        let (label, max_len) = cut(label, MAX_LEN);
        let (label, is_alias) = match label.strip_prefix(ALIAS) {
            Some(label) => (label, true),
            None => (label, false),
        };

        let max_len = self.limit(capacity(label).into_iter().chain(max_len))?;
        let max_items = self.limit(items.into_iter())?;
        let index = self.nodes.len();
        self.nodes.push(Node {
            form: Form::Struct,
            label,
            max_len,
            max_items,
            is_alias,
            message: None,
            variants: Vec::new(),
            columns: None,
            size: None,
            flat: false,
        });

        self.depth += 1;
        let (form, variants) = self.inside(index, path, label)?;
        self.depth -= 1;

        self.nodes[index].form = form;
        self.nodes[index].variants = variants;
        Ok(index)
    }

    fn charge(&self, memory: usize) -> Result<(), PakError> {
        self.budget.map_or(Ok(()), |budget| budget.charge(memory))
    }

    // A chain of `like` references can exceed the depth limit even in a short file.
    fn check_depth(&mut self, levels: usize) -> Result<(), PakError> {
        let depth = self.depth + levels;
        if depth > MAX_SHAPE_DEPTH {
            return Err(PakReason::TooDeep {
                max: MAX_SHAPE_DEPTH,
            }
            .into());
        }
        self.deepest = self.deepest.max(depth);
        Ok(())
    }

    fn limit<'l>(&self, limits: impl Iterator<Item = &'l str>) -> Result<usize, PakError> {
        let mut limit = usize::MAX;
        for max in limits {
            let max = max.parse::<u64>().map_err(|_| wrong(self.line))?;
            limit = limit.min(usize::try_from(max).unwrap_or(usize::MAX));
        }
        Ok(limit)
    }

    fn inside(
        &mut self,
        index: usize,
        path: &'t str,
        label: &'t str,
    ) -> Result<(Form, Vec<Variant<'t>>), PakError> {
        if let Some(number) = Number::parse(label) {
            return Ok((Form::Number(number), Vec::new()));
        }

        let form = match label {
            "String" => return Ok((Form::Text, Vec::new())),
            "Ipv4Addr" => return Ok((Form::Bytes(4), Vec::new())),
            "Ipv6Addr" | "Uuid" => return Ok((Form::Bytes(16), Vec::new())),
            "()" | "PhantomData" => return Ok((Form::Struct, vec![Variant::default()])),
            _ if label.starts_with("PhantomData<") => {
                return Ok((Form::Struct, vec![Variant::default()]));
            }
            "Infallible" => return Ok((Form::Enum, Vec::new())),
            "IpAddr" => return self.known(index, IP_ADDR),
            "SocketAddr" => return self.known(index, SOCKET_ADDR),
            "Option" => {
                let variants = vec![
                    Variant {
                        name: "None",
                        parts: Vec::new(),
                    },
                    self.wrapped(path, "Some")?,
                ];
                return Ok((Form::Enum, variants));
            }
            "Result" => {
                let variants = vec![self.wrapped(path, "Ok")?, self.wrapped(path, "Err")?];
                return Ok((Form::Enum, variants));
            }
            "HashMap" => {
                let map = self.fields(path)?;
                return match map.parts.as_slice() {
                    [key, value] if key.name == "key" && value.name == "value" => {
                        Ok((Form::Map, vec![map]))
                    }
                    _ => Err(wrong(self.line + 1)),
                };
            }
            "tuple" => return Ok((Form::Struct, vec![self.fields(path)?])),
            "secret" => {
                self.active.push((path, index));
                let value = self.wrapped(path, "value")?;
                self.active.pop();
                return Ok((Form::Secret, vec![value]));
            }
            "Box" => Form::Boxed,
            "Vec" | "VecDeque" => Form::List,
            "PakBytes" => {
                self.nodes[index].message = Some(self.child(path, "message")?);

                let item = Variant::single("item", self.ty("", "u8")?);
                return Ok((Form::List, vec![item]));
            }
            "HashSet" => Form::Set,
            _ => {
                if label.starts_with("ArrayString<") {
                    return Ok((Form::Text, Vec::new()));
                }
                if label.contains(" VERSION = ") {
                    return Ok((Form::Handwritten, Vec::new()));
                }
                if let Some((kind, name)) = label.split_once(' ')
                    && matches!(kind, "struct" | "enum")
                {
                    let path = match path.bytes().all(|byte| byte.is_ascii_digit()) {
                        true => name_of(name),
                        false => path,
                    };
                    let outside = mem::replace(&mut self.deepest, self.depth);
                    let record = self.record(index, path, kind)?;
                    let same = Written {
                        node: index,
                        levels: self.deepest + 1 - self.depth,
                    };
                    self.deepest = self.deepest.max(outside);
                    self.written.insert(path, same);
                    return Ok(record);
                }

                let length = label.strip_prefix("[_; ").and_then(|s| s.strip_suffix(']'));
                match length.and_then(|length| length.parse().ok()) {
                    Some(length) => Form::Array(length),
                    None if label.starts_with("ArrayVec<_, ") => Form::List,
                    None => return Err(wrong(self.line)),
                }
            }
        };
        Ok((form, vec![self.wrapped(path, "item")?]))
    }

    fn known(
        &mut self,
        index: usize,
        text: &'static str,
    ) -> Result<(Form, Vec<Variant<'t>>), PakError> {
        let rest = mem::replace(&mut self.rest, text);
        let line = self.line;
        let written = mem::take(&mut self.written);
        let label = self.advance();
        let known = self.inside(index, "", label)?;

        self.written = written;
        self.rest = rest;
        self.line = line;
        Ok(known)
    }

    fn record(
        &mut self,
        index: usize,
        path: &'t str,
        kind: &str,
    ) -> Result<(Form, Vec<Variant<'t>>), PakError> {
        self.active.push((path, index));

        let mut variants = Vec::new();
        let mut names = BTreeSet::new();
        let form = match kind {
            "struct" => {
                variants.push(self.fields(path)?);
                Form::Struct
            }
            _ => {
                while let (line, _) = self.peek()
                    && let Some(variant) = line.strip_prefix(path)
                    && let Some(variant) = variant.strip_prefix("::")
                    && !variant.is_empty()
                    && !variant.contains([':', '.'])
                {
                    self.advance();
                    if !names.insert(variant) {
                        return Err(wrong(self.line));
                    }
                    self.charge(size_of::<Variant<'_>>())?;
                    let fields = self.fields(line)?;
                    variants.push(Variant {
                        name: variant,
                        parts: fields.parts,
                    });
                }
                Form::Enum
            }
        };

        self.active.pop();
        Ok((form, variants))
    }

    fn fields(&mut self, parent: &str) -> Result<Variant<'t>, PakError> {
        let mut parts = Vec::new();
        let mut names = BTreeSet::new();
        loop {
            let line = self.line + 1;
            let Some(part) = self.part(parent)? else {
                break;
            };
            if !names.insert(part.name) {
                return Err(wrong(line));
            }
            parts.push(part);
        }
        Ok(Variant { name: "", parts })
    }

    fn wrapped(&mut self, parent: &str, name: &'t str) -> Result<Variant<'t>, PakError> {
        Ok(Variant::single(name, self.child(parent, name)?))
    }

    fn child(&mut self, parent: &str, name: &str) -> Result<usize, PakError> {
        let line = self.line + 1;
        match self.part(parent)? {
            Some(part) if part.name == name => Ok(part.node),
            _ => Err(wrong(line)),
        }
    }

    fn part(&mut self, parent: &str) -> Result<Option<Part<'t>>, PakError> {
        let (line, _) = self.peek();
        let Some((path, label)) = line.split_once(": ") else {
            return Ok(None);
        };
        let name = match path.strip_prefix(parent) {
            Some(name) if parent.is_empty() => Some(name),
            Some(name) => name.strip_prefix('.'),
            None => None,
        };
        let name = name.filter(|name| !name.is_empty() && !name.contains(['.', ':']));
        let Some(name) = name else {
            return Ok(None);
        };

        self.advance();
        let node = match label.strip_prefix("recursive ") {
            Some(target) => {
                let mut active = self.active.iter().rev();
                match active.find(|(path, _)| *path == target) {
                    Some(&(_, node)) => node,
                    None => return Err(wrong(self.line)),
                }
            }
            None => self.ty(path, label)?,
        };
        Ok(Some(Part { name, node }))
    }
}

pub const MOVED: [fn(&str) -> String; 2] = [last_names, without_crates];

fn without_crates(label: &str) -> String {
    let is_end = |letter: char| !letter.is_alphanumeric() && letter != '_' && letter != ':';
    let paths = label.split_inclusive(is_end);
    paths
        .map(|path| path.split_once("::").map_or(path, |(_, rest)| rest))
        .collect()
}

fn name_of(name: &str) -> &str {
    let name = name.split('<').next().unwrap_or(name);
    name.rsplit(':').next().unwrap_or(name)
}

fn cut<'t>(label: &'t str, limit: &str) -> (&'t str, Option<&'t str>) {
    match label.rsplit_once(limit) {
        Some((label, max)) => (label, Some(max)),
        None => (label, None),
    }
}

fn capacity(label: &str) -> Option<&str> {
    let inside = label.strip_prefix("ArrayVec<_, ");
    let inside = inside.or_else(|| label.strip_prefix("ArrayString<"))?;
    Some(inside.strip_suffix('>').unwrap_or_default())
}

fn measure(nodes: &mut [Node<'_>]) -> Result<(), PakError> {
    for index in (0..nodes.len()).rev() {
        columns(nodes, index, 0)?;
    }
    // Measure parents first so a recursive field can refer back to its parent.
    for index in 0..nodes.len() {
        size(nodes, index, 0)?;
    }
    Ok(())
}

fn size(nodes: &mut [Node<'_>], index: usize, depth: usize) -> Result<usize, PakError> {
    if let Some(size) = nodes[index].size {
        return Ok(size);
    }
    if depth > 4 * MAX_DEPTH {
        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
    }
    nodes[index].size = Some(0);

    let size = match nodes[index].form {
        Form::Number(number) => number.bits as usize / 8,
        Form::Bytes(count) => count,
        Form::Boxed => 4,
        Form::Text | Form::List | Form::Set | Form::Map => 8,
        Form::Handwritten => 0,
        Form::Enum => 1,
        Form::Struct | Form::Secret | Form::Array(_) => {
            let mut sum = 0usize;
            for part in 0..nodes[index].parts().len() {
                let part = nodes[index].parts()[part].node;
                sum = sum.saturating_add(size(nodes, part, depth + 1)?);
            }
            match nodes[index].form {
                Form::Array(count) => sum.saturating_mul(count),
                _ => sum,
            }
        }
    };

    nodes[index].size = Some(size);
    Ok(size)
}

fn columns(nodes: &mut [Node<'_>], index: usize, depth: usize) -> Result<usize, PakError> {
    if let Some(columns) = nodes[index].columns {
        return Ok(columns);
    }
    if depth > 4 * MAX_DEPTH {
        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
    }

    let mut flat = false;
    let columns = match nodes[index].form {
        Form::Number(number) => {
            flat = match number.what {
                What::Unsigned | What::Signed => number.bits == 8 && !number.nonzero,
                What::Float => true,
                What::Bool | What::Char | What::Fixed { per: _ } => false,
            };
            if number.bits == 128 { 2 } else { 1 }
        }
        Form::Bytes(count) => Slots::bytes(count).columns,
        Form::Struct => {
            let mut sum = 0usize;
            for part in 0..nodes[index].parts().len() {
                let part = nodes[index].parts()[part].node;
                sum = sum.saturating_add(columns(nodes, part, depth + 1)?);
            }
            sum
        }
        Form::Enum => usize::from(!nodes[index].variants.is_empty()),
        Form::Array(count) => {
            let item = nodes[index].parts()[0].node;
            let all = columns(nodes, item, depth + 1)?.saturating_mul(count);
            flat = nodes[item].flat && count > 0;
            match nodes[item].is_byte() {
                true => Slots::bytes(count).columns,
                false if all <= ARRAY_COLUMNS => all,
                false => 1,
            }
        }
        Form::Text
        | Form::Boxed
        | Form::List
        | Form::Set
        | Form::Map
        | Form::Secret
        | Form::Handwritten => 1,
    };

    nodes[index].columns = Some(columns);
    nodes[index].flat = flat && !nodes[index].is_alias;
    Ok(columns)
}
