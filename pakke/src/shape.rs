use super::{Encode, Pak, PakPath};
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

/// The types, fields and limits in [`save`](crate::save()), as text.
///
/// You can compare shapes when you connect. `&str` and `String` match. Derived structs need the same
/// name. For a handwritten `impl Encode` the shape includes the full module path and [`Encode::VERSION`],
/// so moving the type changes its shape.
pub fn shape<T: Encode>() -> String {
    let mut text = Text {
        lines: format!("format {FORMAT}\n"),
        bytes: limit(T::MAX_BYTES),
        items: limit(T::MAX_ITEMS),
        ..Text::default()
    };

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
        // `Ok` and `Err` share a path.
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

    fn field<T: Encode>(&mut self, name: &str, _: Option<usize>) {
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
    fn field<T: Encode>(&mut self, name: &str, max: Option<usize>);

    fn option<T: Encode>(&mut self)
    where
        Self: Sized,
    {
        self.container(format_args!("Option"));
        self.item::<T>("Some");
    }

    fn limit(&mut self, _max: Option<usize>) {}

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

pub trait Parts {
    fn part<T: Pak>(&mut self);
}

struct Active {
    name: &'static str,
    open: bool,
    // Only structs, enums and secrets can be recursion targets. `Vec<T>` and `Rc<[T]>` inside `T` need the same shape.
    end: Option<usize>,
    type_args: String,
    label: Option<usize>,
    signature_start: usize,
    ancestor: usize,
    types: Bits,
}

#[derive(Clone)]
struct Like {
    number: usize,
    path: String,
}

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
    active: Vec<Active>,
    max_len: Option<usize>,
    bytes: Option<usize>,
    items: Option<usize>,
    is_item: bool,
    is_alias: bool,
    signature: String,
    known: BTreeMap<String, Like>,
    // Visiting every occurrence of a repeated nested type can take exponential time.
    described: BTreeMap<(usize, bool), (Like, Bits)>,
    numbers: BTreeMap<&'static str, usize>,
    count: usize,
    roots: BTreeSet<String>,
}
impl Text {
    fn enter(&mut self, name: &'static str, open: bool, describe: fn(&mut Self)) {
        let recursive = self.active.iter().enumerate().find_map(|(index, active)| {
            let is_same = active.name == name && active.open == open;
            active.end.filter(|_| is_same).map(|end| (index, end))
        });
        if let Some((index, end)) = recursive {
            let target = self.path[..end].to_owned();
            let depth = self.active[index..]
                .iter()
                .filter(|active| active.end.is_some())
                .count();

            self.write(format_args!("recursive {target}"));
            let _ = writeln!(self.signature, "recursive {depth}");
            if let Some(active) = self.active.last_mut() {
                active.ancestor = active.ancestor.min(index);
            }
            return;
        }

        let key = (describe as *const () as usize, open);
        let named = !self.path.is_empty() && !is_tuple_index(&self.path);
        if named
            && self.max_len.is_none()
            && !self.is_alias
            && let Some((like, types)) = self.described.get(&key)
        {
            // A recursive path can point to a different parent here.
            let mut parents = self.active.iter().filter(|active| active.end.is_some());
            let references_parent = parents.any(|active| {
                let number = self.numbers.get(active.name);
                number.is_some_and(|&number| types.has(number))
            });
            if !references_parent {
                self.is_item = false;
                let _ = writeln!(self.lines, "{}: {LIKE}{}", self.path, like.path);
                let _ = writeln!(self.signature, "#{}", like.number);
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
        {
            self.described.insert(key, (like, completed.types.clone()));
        }
        if let Some(parent) = self.active.last_mut() {
            parent.ancestor = parent.ancestor.min(completed.ancestor);
            parent.types.add_all(&completed.types);
        }
    }

    fn deduplicate(&mut self, start: usize, label: usize, end: usize) -> Option<Like> {
        self.signature[start..].lines().nth(3)?;

        let like = match self.known.get(&self.signature[start..]) {
            Some(like) => {
                self.lines.truncate(label);
                let _ = writeln!(self.lines, "{LIKE}{}", like.path);
                like.clone()
            }
            None => {
                self.count += 1;
                let like = Like {
                    number: self.count,
                    path: self.path[..end].to_owned(),
                };
                self.known
                    .insert(self.signature[start..].to_owned(), like.clone());
                like
            }
        };
        self.signature.truncate(start);
        let _ = writeln!(self.signature, "#{}", like.number);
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

    fn line(&mut self, label: Arguments<'_>) -> usize {
        let start = self.write(label);
        self.signature.push_str(&self.lines[start..]);
        start
    }

    fn write(&mut self, label: Arguments<'_>) -> usize {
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

        for max in [self.max_len.take(), self.bytes.take()]
            .into_iter()
            .flatten()
        {
            let _ = write!(self.lines, "{MAX_LEN}{max}");
        }
        if let Some(max) = self.items.take() {
            let _ = write!(self.lines, "{MAX_ITEMS}{max}");
        }
        self.lines.push('\n');
        first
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

    fn secret<T: Encode>(&mut self) {
        let max = self.max_len.take();
        self.line(format_args!("secret"));

        if T::SECRET
            && let Some(active) = self.active.last_mut()
        {
            active.name = T::name();
            let end = self.path.len();
            active.end = (end > 0).then_some(end);
        }
        self.max_len = max;
        self.inside("value", T::name(), T::SECRET, T::open_shape);
    }

    fn item<T: Encode>(&mut self, name: &str) {
        self.is_item = name == "item";
        self.field::<T>(name, None);
    }

    fn option<T: Encode>(&mut self) {
        let max = self.max_len.take();
        self.line(format_args!("Option"));
        self.field::<T>("Some", max);
    }

    fn limit(&mut self, max: Option<usize>) {
        self.max_len = [self.max_len, max].into_iter().flatten().min();
    }

    // Numbers sent through `as` skip bulk packing.
    fn alias<T: Encode>(&mut self) {
        self.is_alias = self.is_item && T::BULK;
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

        let name = name.rsplit(':').next().unwrap_or(name);
        if is_tuple_index(&self.path) {
            self.path.clear();
            self.path.push_str(name);
            // Cached paths refer to a different type with the same name.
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

    // The derive can miss `T` when `PhantomData<T>` has a type alias.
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

    fn field<T: Encode>(&mut self, name: &str, max: Option<usize>) {
        self.max_len = max;
        self.inside(name, T::name(), false, T::wire_shape);
    }
}
