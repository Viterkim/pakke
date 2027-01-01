use super::{Encode, Limits, Pak, PakPath, Part, Place};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::{
    any::type_name,
    fmt::{Arguments, Display, Write},
    mem,
};

// Keep format 0 through 0.0.x.
pub const FORMAT: usize = 0;

/// The wire format version in [`protocol`]. It stays 0 through 0.0.x and any release can change
/// the bytes, so use the same pakke on both ends.
///
/// For saved files and rows, keep just the shape. [`load`](crate::load()) and
/// [`old_shape`](crate::old_shape()) can still read older encodings.
pub const WIRE_VERSION: u16 = 0;

/// Compare `protocol::<(ToServer, ToClient)>()` on both ends when you connect.
/// The first line is `pakke wire 0` (see [`WIRE_VERSION`]). The rest is the [`shape()`]
/// of both messages, each with its own limits.
pub fn protocol<T: Encode>() -> String {
    format!("pakke wire {WIRE_VERSION}\n{}", shape::<T>())
}

/// The types, fields and limits written by [`save`](crate::save()), as text.
/// Use [`protocol`] to include the [`WIRE_VERSION`] when you connect.
///
/// A tuple like `(ToServer, ToClient)` is a list of messages, each with its own limits. `&str` and `String` match.
/// Derived structs need the same name. For a handwritten `impl Encode` the shape includes the full module path and
/// [`Encode::VERSION`], so moving the type changes its shape.
pub fn shape<T: Encode>() -> String {
    text::<T>(true)
}

pub fn text<T: Encode>(is_cached: bool) -> String {
    let mut text = Text {
        lines: format!("format {FORMAT}\n"),
        is_cached,
        ..Text::default()
    };

    text.root::<T>(Scope::Message);
    text.enter(T::name(), false, T::wire_shape);
    text.lines
}

/// Field and variant paths as in [`PakChange`](crate::PakChange). Use this to check for reused names.
pub fn shape_names<T: Encode>() -> Vec<PakPath> {
    let mut names = Names::default();
    names.enter::<T>();
    names.paths
}

#[derive(Default)]
struct Names {
    paths: Vec<PakPath>,
    path: String,
    active: Vec<(&'static str, bool)>,
}
impl Names {
    fn enter<T: Encode>(&mut self) {
        let name = T::name();
        if self.active.contains(&(name, true)) {
            return;
        }

        let end = self.path.len();
        self.active.push((name, false));
        T::wire_shape(self);
        self.active.pop();
        self.path.truncate(end);
    }

    fn begin(&mut self, name: &str) {
        if self.path.is_empty() {
            self.path.push_str(name);
        }
    }

    fn record_path(&mut self) {
        let path = PakPath::read(&self.path);
        if !self.paths.contains(&path) {
            self.paths.push(path);
        }
    }
}
impl Shape for Names {
    fn opaque<T: Encode>(&mut self) {}

    fn leaf(&mut self, _: Arguments<'_>) {}

    fn container(&mut self, name: Arguments<'_>) {
        match name.to_string().as_str() {
            "tuple" => self.begin("tuple"),
            "HashMap" | "BTreeMap" => self.begin("map"),
            _ => {}
        }
    }

    fn pak_bytes<T: Encode>(&mut self) {
        self.enter::<T>();
    }

    fn secret<T: Encode>(&mut self) {
        match T::SECRET {
            true => T::open_shape(self),
            false => self.enter::<T>(),
        }
    }

    fn item<T: Encode>(&mut self, name: &str) {
        match name {
            "item" | "Some" | "Ok" | "Err" => self.enter::<T>(),
            _ => self.field::<T>(name, None),
        }
    }

    fn record(&mut self, _: &str, name: &str, _: &[&dyn Display]) {
        self.begin(name.rsplit(':').next().unwrap_or(name));
        if let Some((_, is_named)) = self.active.last_mut() {
            *is_named = true;
        }
    }

    fn variant(&mut self, name: &str) {
        self.path.push_str("::");
        self.path.push_str(name);
        self.record_path();
    }

    fn end_variant(&mut self) {
        if let Some(end) = self.path.rfind("::") {
            self.path.truncate(end);
        }
    }

    fn field<T: Encode>(&mut self, name: &str, _: Option<&'static Limits>) {
        let end = self.path.len();
        self.path.push('.');
        self.path.push_str(name);
        self.record_path();

        self.enter::<T>();
        self.path.truncate(end);
    }
}

fn limit(max: usize) -> Option<usize> {
    (max < usize::MAX).then_some(max)
}

pub const MAX_LEN: &str = " max_len = ";
pub const MAX_ITEMS: &str = " max_items = ";
pub const LIKE: &str = "like ";
pub const ALIAS: &str = "as ";

fn wire_name(label: &str) -> Option<&'static str> {
    match label {
        "Box<str>" | "Arc<str>" | "Rc<str>" | "Cow<str>" | "PathBuf" | "Box<Path>" => {
            Some("String")
        }
        "Box<[_]>" | "Arc<[_]>" | "Rc<[_]>" | "Cow<[_]>" => Some("Vec"),
        "Arc" | "Rc" => Some("Box"),
        "BTreeMap" => Some("HashMap"),
        "BTreeSet" => Some("HashSet"),
        _ => None,
    }
}

// rustc can include or omit lifetimes in `type_name`.
pub fn last_names(name: &str) -> String {
    let name = name.replace("'_, ", "").replace("<'_>", "");
    let mut names = String::new();
    let mut rest = name.as_str();
    while let Some((module, after)) = rest.split_once("::") {
        let is_name = |letter: char| letter.is_alphanumeric() || letter == '_';
        names.push_str(module.trim_end_matches(is_name));
        rest = after;
    }

    names.push_str(rest);
    names
}

pub fn marker<T: ?Sized>() -> String {
    let mut name = last_names(type_name::<T>()).replace("&mut ", "&");
    for text in ["Box<str>", "Arc<str>", "Rc<str>", "Cow<str>", "&str"] {
        name = name.replace(text, "String");
    }

    let name = name.replace('&', "");
    match name.as_str() {
        "str" => "String".to_owned(),
        name => wire_name(name).unwrap_or(name).to_owned(),
    }
}

fn words(names: &str) -> impl Iterator<Item = &str> {
    let words = names.split(|letter: char| !letter.is_alphanumeric() && letter != '_');
    words.filter(|word| !matches!(*word, "" | "fn" | "mut" | "const" | "dyn"))
}

pub trait Shape {
    fn opaque<T: Encode>(&mut self);
    fn leaf(&mut self, name: Arguments<'_>);
    fn container(&mut self, name: Arguments<'_>);
    fn secret<T: Encode>(&mut self);
    fn item<T: Encode>(&mut self, name: &str);
    fn record(&mut self, kind: &str, name: &str, type_args: &[&dyn Display]);
    fn variant(&mut self, name: &str);
    fn end_variant(&mut self);
    fn field<T: Encode>(&mut self, name: &str, limits: Option<&'static Limits>);

    fn pak_bytes<T: Encode>(&mut self) {
        self.container(format_args!("PakBytes"));
        self.item::<u8>("item");
    }

    fn limit(&mut self, _: Option<&'static Limits>) {}

    fn alias<T: Encode>(&mut self)
    where
        Self: Sized,
    {
        T::wire_shape(self);
    }

    fn phantom<T: ?Sized>(&mut self) {
        self.leaf(format_args!("PhantomData"));
    }

    fn unit_variants(&mut self, name: &str, type_args: &[&dyn Display], variants: &[&str]) {
        self.record("enum", name, type_args);

        for variant in variants {
            self.variant(variant);
            self.end_variant();
        }
    }
}

fn is_tuple_index(path: &str) -> bool {
    path.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_message(name: &str) -> bool {
    is_tuple_index(name) || matches!(name, "Ok" | "Err")
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Scope {
    #[default]
    Field,
    Message,
    Packed,
}

pub trait Parts {
    fn part<T: Pak>(&mut self);
}

struct Active {
    name: &'static str,
    open: bool,
    is_limited: bool,
    end: Option<usize>,
    type_args: String,
    label: Option<Label>,
    signature_start: usize,
    ancestor: usize,
    types: Bits,
}

#[derive(Clone, Copy)]
struct Label {
    start: usize,
    is_limited: bool,
}

// rustc can duplicate or merge functions. An address can speed up a lookup but it can't identify a type.
type Described = (usize, &'static str, bool, bool, bool);

#[derive(Clone, Default)]
struct Bits {
    first: u64,
    more: Vec<u64>,
}
impl Bits {
    fn add(&mut self, number: usize) {
        let bit = 1 << (number % 64);
        if number < 64 {
            self.first |= bit;
            return;
        }

        let word = number / 64 - 1;
        self.more.resize(self.more.len().max(word + 1), 0);
        self.more[word] |= bit;
    }

    fn add_all(&mut self, other: &Self) {
        self.first |= other.first;
        self.more.resize(self.more.len().max(other.more.len()), 0);
        for (word, other) in self.more.iter_mut().zip(&other.more) {
            *word |= other;
        }
    }

    fn has(&self, number: usize) -> bool {
        let word = match number / 64 {
            0 => self.first,
            n => self.more.get(n - 1).copied().unwrap_or(0),
        };
        word >> (number % 64) & 1 == 1
    }
}

#[derive(Default)]
struct Text {
    lines: String,
    path: String,
    scope: Scope,
    active: Vec<Active>,
    limits: Option<&'static Limits>,
    place: Place,
    bytes: Option<usize>,
    items: Option<usize>,
    is_item: bool,
    is_alias: bool,
    signature: String,
    known: BTreeMap<String, usize>,
    paths: Vec<String>,
    is_cached: bool,
    // Without caching, the work can grow exponentially with the depth of repeated nested types.
    described: BTreeMap<Described, (usize, Bits)>,
    numbers: BTreeMap<&'static str, usize>,
    roots: BTreeSet<String>,
}
impl Text {
    fn root<T: Encode>(&mut self, scope: Scope) {
        self.scope = scope;
        self.place = T::PLACE;
        self.bytes = limit(T::MAX_BYTES);
        self.items = limit(T::MAX_ITEMS);
    }

    fn enter(&mut self, name: &'static str, open: bool, describe: fn(&mut Self)) {
        let is_limited = self.bytes.is_some() || self.items.is_some();
        let recursive = self.active.iter().enumerate().find_map(|(index, active)| {
            let is_same =
                active.name == name && active.open == open && (!is_limited || active.is_limited);
            active.end.filter(|_| is_same).map(|end| (index, end))
        });
        if let Some((index, end)) = recursive {
            let target = self.path[..end].to_owned();
            let depth = self.active[index..]
                .iter()
                .filter(|active| active.end.is_some())
                .count();

            self.bytes = None;
            self.items = None;
            self.write(format_args!("recursive {target}"));
            let _ = writeln!(self.signature, "recursive {depth}");
            if let Some(active) = self.active.last_mut() {
                active.ancestor = active.ancestor.min(index);
            }
            return;
        }

        let key = (
            describe as *const () as usize,
            name,
            open,
            self.is_item,
            self.scope == Scope::Packed && is_limited,
        );
        let is_plain = self.limits.is_none() && !self.is_alias;
        if self.is_cached
            && is_plain
            && self.scope != Scope::Message
            && let Some((like, types)) = self.described.get(&key)
        {
            let mut parents = self.active.iter().filter(|active| active.end.is_some());
            let references_parent = parents.any(|active| {
                let number = self.numbers.get(active.name);
                number.is_some_and(|&number| types.has(number))
            });
            if !references_parent {
                self.bytes = None;
                self.items = None;
                self.is_item = false;
                let _ = writeln!(self.lines, "{}: {LIKE}{}", self.path, self.paths[*like]);
                let _ = writeln!(self.signature, "#{like}");
                if let Some(parent) = self.active.last_mut() {
                    parent.types.add_all(types);
                }
                return;
            }
        }

        let index = self.active.len();
        self.active.push(Active {
            name,
            open,
            is_limited,
            end: None,
            type_args: String::new(),
            label: None,
            signature_start: self.signature.len(),
            ancestor: index,
            types: Bits::default(),
        });
        describe(self);

        let Some(mut completed) = self.active.pop() else {
            return;
        };
        if self.active.is_empty() {
            return;
        }

        if completed.end.is_some() {
            let next = self.numbers.len();
            completed
                .types
                .add(*self.numbers.entry(completed.name).or_insert(next));
        }
        if let Some((label, end)) = completed.label.zip(completed.end)
            && completed.ancestor == index
            && let Some(like) = self.deduplicate(completed.signature_start, label, end)
            && is_plain
        {
            self.described.insert(key, (like, completed.types.clone()));
        }
        if let Some(parent) = self.active.last_mut() {
            parent.ancestor = parent.ancestor.min(completed.ancestor);
            parent.types.add_all(&completed.types);
        }
    }

    fn deduplicate(&mut self, start: usize, label: Label, end: usize) -> Option<usize> {
        self.signature[start..].lines().nth(3)?;

        let path = &self.path[..end];
        let like = match self.known.get(&self.signature[start..]) {
            Some(&like) if label.is_limited => {
                self.paths[like].replace_range(.., path);
                like
            }
            Some(&like) => {
                self.lines.truncate(label.start);
                let _ = writeln!(self.lines, "{LIKE}{}", self.paths[like]);
                like
            }
            None => {
                let like = self.paths.len();
                self.paths.push(path.to_owned());
                self.known.insert(self.signature[start..].to_owned(), like);
                like
            }
        };
        self.signature.truncate(start);
        let _ = writeln!(self.signature, "#{like}");
        Some(like)
    }

    fn inside(&mut self, name: &str, ty: &'static str, open: bool, describe: fn(&mut Self)) {
        let end = self.path.len();
        if end > 0 {
            self.path.push('.');
        }
        self.path.push_str(name);
        let _ = write!(self.signature, ".{name}: ");

        self.enter(ty, open, describe);
        self.path.truncate(end);
    }

    fn line(&mut self, label: Arguments<'_>) -> Label {
        let is_limited =
            self.scope == Scope::Message && (self.bytes.is_some() || self.items.is_some());
        let (start, end) = self.write(label);
        self.signature.push_str(&self.lines[start..end]);
        self.signature.push('\n');
        Label { start, is_limited }
    }

    fn write(&mut self, label: Arguments<'_>) -> (usize, usize) {
        if !self.path.is_empty() {
            self.lines.push_str(&self.path);
            self.lines.push_str(": ");
        }

        self.is_item = false;
        let first = self.lines.len();
        if mem::take(&mut self.is_alias) {
            self.lines.push_str(ALIAS);
        }
        let start = self.lines.len();
        let _ = self.lines.write_fmt(label);
        if let Some(name) = wire_name(&self.lines[start..]) {
            self.lines.replace_range(start.., name);
        }

        let limits = self.limits.filter(|_| self.place.has_length());
        if let Some(max) = limits.and_then(|limits| limit(limits.max_len)) {
            let _ = write!(self.lines, "{MAX_LEN}{max}");
        }

        let mut end = self.lines.len();
        if let Some(max) = self.bytes.take() {
            let _ = write!(self.lines, "{MAX_LEN}{max}");
        }
        if let Some(max) = self.items.take() {
            let _ = write!(self.lines, "{MAX_ITEMS}{max}");
        }
        if self.scope == Scope::Packed {
            end = self.lines.len();
        }
        self.lines.push('\n');
        (first, end)
    }
}
impl Shape for Text {
    fn opaque<T: Encode>(&mut self) {
        let name = T::name().replace("'_, ", "").replace("<'_>", "");
        self.line(format_args!("{name} VERSION = {}", T::VERSION));
    }

    fn leaf(&mut self, name: Arguments<'_>) {
        self.line(name);
    }

    fn container(&mut self, name: Arguments<'_>) {
        self.line(name);
    }

    fn pak_bytes<T: Encode>(&mut self) {
        self.line(format_args!("PakBytes"));
        let outer = (self.limits.take(), self.place, self.scope);

        self.root::<T>(Scope::Packed);
        self.inside("message", T::name(), false, T::wire_shape);
        (self.limits, self.place, self.scope) = outer;
    }

    fn secret<T: Encode>(&mut self) {
        self.line(format_args!("secret"));
        self.scope = Scope::Field;
        self.place = T::PLACE.opened();

        if T::SECRET
            && let Some(active) = self.active.last_mut()
        {
            active.name = T::name();
            let end = self.path.len();
            active.end = (end > 0).then_some(end);
        }
        self.inside("value", T::name(), T::SECRET, T::open_shape);
    }

    fn item<T: Encode>(&mut self, name: &str) {
        self.is_item = name == "item";
        let (limits, place) = (self.limits, self.place);
        let part = match place.is_pointer() {
            true => Some(Part::Inside),
            false => Part::of_shape(name),
        };
        let inside = limits
            .zip(part)
            .and_then(|(limits, part)| limits.inside::<T>(part));

        self.field::<T>(name, inside);
    }

    fn limit(&mut self, limits: Option<&'static Limits>) {
        self.limits = limits;
    }

    fn alias<T: Encode>(&mut self) {
        self.is_alias = self.is_item && T::BULK;
        self.place = T::PLACE;
        T::wire_shape(self);
    }

    fn record(&mut self, kind: &str, name: &str, type_args: &[&dyn Display]) {
        // A `Split<'\n'>` would start another line.
        let type_args: Vec<_> = type_args
            .iter()
            .map(|arg| format!("{arg}").escape_debug().collect::<String>())
            .collect();
        let type_args = type_args.join(", ");
        let label = match type_args.is_empty() {
            true => self.line(format_args!("{kind} {name}")),
            false => self.line(format_args!("{kind} {name}<{type_args}>")),
        };

        self.scope = Scope::Field;
        let name = name.rsplit(':').next().unwrap_or(name);
        if is_tuple_index(&self.path) {
            self.path.clear();
            self.path.push_str(name);
            if !self.roots.insert(self.path.clone()) {
                self.known.clear();
                self.described.clear();
            }
        }
        if let Some(active) = self.active.last_mut() {
            active.end = Some(self.path.len());
            active.type_args = type_args;
            active.label = Some(label);
        }
    }

    fn phantom<T: ?Sized>(&mut self) {
        let marker = marker::<T>();
        let parent = self.active.iter().rev().nth(1);
        let is_known = parent.is_some_and(|parent| {
            words(&marker).all(|word| words(&parent.type_args).any(|known| known == word))
        });
        match is_known {
            true => self.line(format_args!("PhantomData")),
            false => self.line(format_args!("PhantomData<{marker}>")),
        };
    }

    fn variant(&mut self, name: &str) {
        self.path.push_str("::");
        self.path.push_str(name);
        self.lines.push_str(&self.path);
        self.lines.push('\n');
        let _ = writeln!(self.signature, "::{name}");
    }

    fn end_variant(&mut self) {
        self.signature.push(';');
        if let Some(end) = self.path.rfind("::") {
            self.path.truncate(end);
        }
    }

    fn field<T: Encode>(&mut self, name: &str, limits: Option<&'static Limits>) {
        let outer = (self.limits, self.place, self.scope);
        self.limits = limits;
        if self.scope != Scope::Field && is_message(name) {
            self.root::<T>(self.scope);
        } else {
            self.place = T::PLACE;
            self.scope = Scope::Field;
        }
        self.inside(name, T::name(), false, T::wire_shape);
        (self.limits, self.place, self.scope) = outer;
    }
}
