use crate::{
    MAX_DEPTH, Number as _, PakError, PakReason, Slots,
    shape::{FORMAT, last_names},
    table::{ARRAY_COLUMNS, Kind},
    types::Budget,
};
use alloc::{
    borrow::{Cow, ToOwned},
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::mem;

/// What a line counts for, with the list its parent keeps it in.
const NODE_MEMORY: usize = 256;

/// A type the way [`shape`](crate::shape()) writes it. The types in it are indexes, so it can hold itself.
pub struct Node<'t> {
    pub form: Form,
    pub label: &'t str,
    /// How many bytes or values fit, from a `max_len` or an array it sits in.
    pub max: usize,
    /// Everything that isn't an enum has only one of these.
    pub variants: Vec<Variant<'t>>,
    /// The columns a row of it has, `None` before we counted them.
    pub columns: Option<usize>,
    /// What a value takes in memory at the very least, the shape doesn't say how much it really is.
    pub size: Option<usize>,
    /// Arrays of nothing but bytes or floats, a list of them is one long column.
    pub flat: bool,
}
impl Node<'_> {
    /// The texts are only for making the plan, and that stays around longer than they do.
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

    /// An array of these goes in words.
    pub fn is_byte(&self) -> bool {
        self.form
            == Form::Number(Number {
                what: What::Unsigned,
                bits: 8,
                nonzero: false,
            })
    }

    /// Its items are in the value and not behind a pointer.
    pub fn is_inline(&self) -> bool {
        self.label.starts_with("ArrayVec<") || self.label.starts_with("ArrayString<")
    }

    pub fn is_option(&self) -> bool {
        self.label == "Option"
    }

    /// A list of these is one long column, everything else starts a new table every so many rows.
    pub fn is_long(&self) -> bool {
        match self.form {
            Form::Number(number) => number.bits <= 64,
            _ => self.flat,
        }
    }

    /// Option and Result have their own variants, so an enum with the same names is another type.
    pub fn is_named(&self) -> bool {
        self.label.starts_with("struct ") || self.label.starts_with("enum ")
    }

    /// How an error says what it is.
    pub fn what(&self) -> String {
        let label = self.label;
        match self.form {
            Form::Array(count) => format!("an array of {count}"),
            Form::Struct if label == "()" => "nothing".to_owned(),
            Form::List => "a list".to_owned(),
            Form::Set => "a set".to_owned(),
            Form::Map => "a map".to_owned(),
            Form::Struct if label == "tuple" => "a tuple".to_owned(),
            Form::Struct | Form::Enum if self.is_yours() => format!("the {label}"),
            Form::Struct | Form::Enum if self.is_named() => {
                let whose = label.split_once(' ').map_or(label, |(_, name)| name);
                let whose = whose.split("::").next().unwrap_or(whose);
                format!("the {} from {whose}", self.name())
            }
            Form::Handwritten => format!("the handwritten {label}"),
            Form::Number(_)
            | Form::Text
            | Form::Bytes(_)
            | Form::Struct
            | Form::Enum
            | Form::Boxed
            | Form::Secret => match label.starts_with(['f', 'i', 'A', 'I', 'O']) {
                true => format!("an {label}"),
                false => format!("a {label}"),
            },
        }
    }

    /// What you call it, for a struct or an enum.
    pub fn name(&self) -> &str {
        let name = self.label.strip_prefix("struct ");
        let name = name.or_else(|| self.label.strip_prefix("enum "));
        name_of(name.unwrap_or(self.label))
    }

    /// The `Channel` in an `Id<Channel>`, none of its bytes say that.
    pub fn of(&self) -> &str {
        self.label.split_once('<').map_or("", |(_, of)| of)
    }

    /// A struct or an enum with a derive. The ones we wrote say whose they are, like `std::Range`.
    pub fn is_yours(&self) -> bool {
        let name = self.label.split('<').next().unwrap_or_default();
        self.is_named() && !name.contains("::")
    }

    /// The parts of anything that isn't an enum.
    pub fn parts(&self) -> &[Part<'_>] {
        match self.variants.as_slice() {
            [only] => &only.parts,
            _ => &[],
        }
    }

    /// Never any bytes, however many of them there are.
    pub fn is_nothing(&self) -> bool {
        self.columns == Some(0)
    }
}

#[derive(Default)]
pub struct Variant<'t> {
    pub name: &'t str,
    pub parts: Vec<Part<'t>>,
}

pub struct Part<'t> {
    /// Empty for what's in a list, a Box, an Option or a Result.
    pub name: &'t str,
    pub node: usize,
}
impl Part<'_> {
    /// It has no name and this is only where it stands.
    pub fn is_place(&self) -> bool {
        !self.name.is_empty() && self.name.bytes().all(|byte| byte.is_ascii_digit())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Number(Number),
    Text,
    /// A Uuid or an IP address.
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

    /// Whether every number of this type is also one of the other.
    pub fn fits(self, into: Self) -> bool {
        let bits = match (self.what, into.what) {
            (What::Unsigned, What::Signed) => self.bits < into.bits,
            (from, to) => from == to && self.bits <= into.bits,
        };
        bits && (self.nonzero || !into.nonzero)
    }

    /// For one that goes in a single column.
    pub fn kind(self) -> Kind {
        let bytes = (self.bits / 8) as u8;
        match self.what {
            What::Unsigned => Kind::unsigned(bytes),
            What::Signed => Kind::signed(bytes),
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
    Bool,
    Char,
}

// The shape doesn't say what's in these.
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

/// The type that wrote this text comes first. It's from a file, so it can say anything.
pub fn parse<'t>(text: &'t str, budget: &Budget) -> Result<Vec<Node<'t>>, PakError> {
    let mut lines = Lines {
        rest: text,
        line: 0,
        nodes: Vec::new(),
        active: Vec::new(),
        depth: 0,
        budget,
    };

    let format = lines.advance().strip_prefix("format ");
    match format.and_then(|format| format.parse::<usize>().ok()) {
        Some(FORMAT) => {}
        Some(other) => {
            return Err(PakError::invalid(
                "this shape is from a pakke with another format",
                Some(other as u64),
            ));
        }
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
    PakError::invalid("the shape stops making sense at this line", Some(line))
}

struct Lines<'t, 'b> {
    rest: &'t str,
    /// The one we just read, starting at 1.
    line: u64,
    nodes: Vec<Node<'t>>,
    /// The structs, enums and secrets we're in with their path, that's what `recursive` points at.
    active: Vec<(&'t str, usize)>,
    depth: usize,
    budget: &'b Budget,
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
        self.budget.charge(NODE_MEMORY)?;
        if self.depth == MAX_DEPTH {
            return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
        }

        let (label, max) = match label.rsplit_once(" max_len = ") {
            Some((label, max)) => (label, Some(max)),
            None => (label, None),
        };
        let mut most = usize::MAX;
        for max in capacity(label).into_iter().chain(max) {
            let max = max.parse::<u64>().map_err(|_| wrong(self.line))?;
            most = most.min(usize::try_from(max).unwrap_or(usize::MAX));
        }
        let index = self.nodes.len();
        self.nodes.push(Node {
            form: Form::Struct,
            label,
            max: most,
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
                    return self.record(index, path, kind, name);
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

    /// Goes through one of our own texts and then back to where we were.
    fn known(
        &mut self,
        index: usize,
        text: &'static str,
    ) -> Result<(Form, Vec<Variant<'t>>), PakError> {
        let rest = mem::replace(&mut self.rest, text);
        let line = self.line;
        let label = self.advance();
        let known = self.inside(index, "", label)?;

        self.rest = rest;
        self.line = line;
        Ok(known)
    }

    fn record(
        &mut self,
        index: usize,
        path: &'t str,
        kind: &str,
        name: &'t str,
    ) -> Result<(Form, Vec<Variant<'t>>), PakError> {
        // The path starts over at the first name there is.
        let path = match path.bytes().all(|byte| byte.is_ascii_digit()) {
            true => name_of(name),
            false => path,
        };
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
                    self.budget.charge(size_of::<Variant<'_>>())?;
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

    /// Every line that goes one name further than `parent`.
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

    /// The one thing in a list, a Box or a variant that has no names for it.
    fn wrapped(&mut self, parent: &str, name: &'t str) -> Result<Variant<'t>, PakError> {
        let line = self.line + 1;
        match self.part(parent)? {
            Some(part) if part.name == name => Ok(Variant {
                name,
                parts: vec![Part { name: "", ..part }],
            }),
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

/// The lines of both, equal when they say the same. A handwritten type can be in another module by now, so its path
/// only counts as far as it has to, see [`MOVED`].
fn keys<'t>(old: &'t str, new: &'t str) -> [Vec<Cow<'t, str>>; 2] {
    let is_handwritten = |line: &&str| line.contains(" VERSION = ");
    let names = [old, new].map(|shape| {
        let mut names = MOVED.map(|_| BTreeMap::<_, BTreeSet<_>>::new());
        for line in shape.lines().filter(is_handwritten) {
            let (_, label) = split(line);
            for (short, names) in MOVED.iter().zip(&mut names) {
                names.entry(short(label)).or_default().insert(label);
            }
        }
        names
    });

    let key = |line| {
        let (path, label) = split(line);
        let mut keys = MOVED.iter().map(|short| short(label)).enumerate();
        let key = keys.find(|(way, key)| {
            let labels = names.iter().map(|names| names[*way].get(key));
            labels.flatten().filter(|labels| labels.len() == 1).count() == names.len()
        });
        key.map(|(_, key)| format!("{path}: {key}"))
    };
    [old, new].map(|shape| {
        let lines = shape.lines().map(|line| {
            let key = Some(line).filter(is_handwritten).and_then(key);
            key.map_or(Cow::Borrowed(line), Cow::Owned)
        });
        lines.collect()
    })
}

fn split(line: &str) -> (&str, &str) {
    line.rsplit_once(": ").unwrap_or(("", line))
}

pub fn is_same(old: &str, new: &str) -> bool {
    // An old one can come from a stranger and have millions of lines.
    if old == new || old.lines().count() != new.lines().count() {
        return old == new;
    }

    let [old, new] = keys(old, new);
    old == new
}

/// What's still the same after a handwritten type moved to another module, and after its crate got another name.
/// Only when there's one of those. With two of the same last name one of them can have taken the place of the other.
pub const MOVED: [fn(&str) -> String; 2] = [last_names, without_crates];

fn without_crates(label: &str) -> String {
    let is_end = |letter: char| !letter.is_alphanumeric() && letter != '_' && letter != ':';
    let paths = label.split_inclusive(is_end);
    paths
        .map(|path| path.split_once("::").map_or(path, |(_, rest)| rest))
        .collect()
}

/// Only the `Range` in `std::Range`, or the `Id` in `Id<Channel>`.
fn name_of(name: &str) -> &str {
    let name = name.split('<').next().unwrap_or(name);
    name.rsplit(':').next().unwrap_or(name)
}

/// `ArrayVec<_, 4>` and `ArrayString<4>` say it themselves.
fn capacity(label: &str) -> Option<&str> {
    let inside = label.strip_prefix("ArrayVec<_, ");
    let inside = inside.or_else(|| label.strip_prefix("ArrayString<"))?;
    Some(inside.strip_suffix('>').unwrap_or_default())
}

/// Counts the columns once every type is there, one can hold another that isn't finished.
fn measure(nodes: &mut [Node<'_>]) -> Result<(), PakError> {
    for index in (0..nodes.len()).rev() {
        columns(nodes, index, 0)?;
    }
    // From the top, so every type is done before one inside it points back at it.
    for index in 0..nodes.len() {
        size(nodes, index);
    }
    Ok(())
}

fn size(nodes: &mut [Node<'_>], index: usize) -> usize {
    if let Some(size) = nodes[index].size {
        return size;
    }
    // One that holds itself gets here again.
    nodes[index].size = Some(0);

    let size = match nodes[index].form {
        Form::Number(number) => number.bits as usize / 8,
        Form::Bytes(count) => count,
        Form::Boxed => 4,
        Form::Text | Form::List | Form::Set | Form::Map => 8,
        Form::Handwritten => 0,
        // What's in a variant gets paid by the rows that are one.
        Form::Enum => 1,
        Form::Struct | Form::Secret | Form::Array(_) => {
            let mut sum = 0usize;
            for part in 0..nodes[index].parts().len() {
                let part = nodes[index].parts()[part].node;
                sum = sum.saturating_add(size(nodes, part));
            }
            match nodes[index].form {
                Form::Array(count) => sum.saturating_mul(count),
                _ => sum,
            }
        }
    };

    nodes[index].size = Some(size);
    size
}

fn columns(nodes: &mut [Node<'_>], index: usize, depth: usize) -> Result<usize, PakError> {
    if let Some(columns) = nodes[index].columns {
        return Ok(columns);
    }
    // Only one that holds itself without a list or a Box in between gets this far.
    if depth > 4 * MAX_DEPTH {
        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
    }

    let mut flat = false;
    let columns = match nodes[index].form {
        Form::Number(number) => {
            flat = match number.what {
                What::Unsigned | What::Signed => number.bits == 8 && !number.nonzero,
                What::Float => true,
                What::Bool | What::Char => false,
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
    nodes[index].flat = flat;
    Ok(columns)
}
