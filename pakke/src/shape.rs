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

// Stays 0 while we're on 0.0.x, nobody has files to keep yet
pub const FORMAT: usize = 0;

/// Describes the types, fields and limits of a message as text. [`save`](crate::save()) puts it in the file for you.
/// For a lot of rows keep it next to them once, and [`old_shape`](crate::old_shape()) reads them after an update.
///
/// You can compare the text when you connect too. `&str` and `String` look the same, but two structs need the same
/// name. Your own `impl Encode` has its whole module path and [`Encode::VERSION`] in there, so moving it counts too.
pub fn shape<T: Encode>() -> String {
    let mut text = Text {
        lines: format!("format {FORMAT}\n"),
        ..Text::default()
    };

    text.bytes = limit(T::MAX_BYTES);
    text.items = limit(T::MAX_ITEMS);
    text.ty::<T>(None);
    text.lines
}

/// Every field and variant in a type, with the paths that a [`PakChange`](crate::PakChange) has for them. You can use
/// it to check that nobody takes the name of an old field again.
pub fn shape_names<T: Encode>() -> Vec<PakPath> {
    let mut names = Names::default();
    names.enter::<T>();
    names.found
}

#[derive(Default)]
struct Names {
    found: Vec<PakPath>,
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

    fn found(&mut self) {
        // The Ok and the Err of a Result have the same path.
        let path = PakPath::read(&self.path);
        if !self.found.contains(&path) {
            self.found.push(path);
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
        self.found();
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
        self.found();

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

/// Whether a lifetime is in the name is up to the compiler, so that goes.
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
    fn record(&mut self, kind: &str, name: &str, of: &[&dyn Display]);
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

    fn alias<T: Encode>(&mut self, _max: Option<usize>)
    where
        Self: Sized,
    {
        T::wire_shape(self);
    }

    fn phantom<T: ?Sized>(&mut self) {
        self.leaf(format_args!("PhantomData"));
    }

    fn unit_variants(&mut self, name: &str, of: &[&dyn Display], variants: &[&str]) {
        self.record("enum", name, of);

        for variant in variants {
            self.variant(variant);
            self.end_variant();
        }
    }
}

fn is_place(path: &str) -> bool {
    path.bytes().all(|byte| byte.is_ascii_digit())
}

pub trait Parts {
    fn part<T: Pak>(&mut self);
}

struct Active {
    name: &'static str,
    open: bool,
    /// Only for a struct, an enum or a secret. A `Vec<T>` in a `T` has to look the same as an `Rc<[T]>`, so a list
    /// can't be what `recursive` points at.
    end: Option<usize>,
    of: String,
    label: Option<usize>,
    said: usize,
    reaches: usize,
    holds: Bits,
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
    max: Option<usize>,
    bytes: Option<usize>,
    items: Option<usize>,
    is_item: bool,
    is_alias: bool,
    said: String,
    known: BTreeMap<String, Like>,
    /// The types that are done, so we don't walk them again. With ten places for each type that takes forever.
    described: BTreeMap<(usize, bool), (Like, Bits)>,
    numbers: BTreeMap<&'static str, usize>,
    count: usize,
    roots: BTreeSet<String>,
}
impl Text {
    fn ty<T: Encode>(&mut self, max: Option<usize>) {
        self.max = max;
        self.enter::<T>(false, T::wire_shape);
    }

    fn enter<T: Encode>(&mut self, open: bool, describe: fn(&mut Self)) {
        let name = T::name();
        let same = self.active.iter().enumerate().find_map(|(index, active)| {
            let is_same = active.name == name && active.open == open;
            active.end.filter(|_| is_same).map(|end| (index, end))
        });
        if let Some((index, end)) = same {
            let target = self.path[..end].to_owned();
            let between = self.active[index..].iter();
            let between = between.filter(|active| active.end.is_some()).count();
            self.write(format_args!("recursive {target}"));
            self.say(&["recursive ", &between.to_string(), "\n"]);
            if let Some(active) = self.active.last_mut() {
                active.reaches = active.reaches.min(index);
            }
            return;
        }

        let is_plain = !self.path.is_empty() && !is_place(&self.path);
        let key = (describe as *const () as usize, open);
        let has_limit = self.max.is_some() || self.is_alias;
        let described = self.described.get(&key);
        if let Some((like, holds)) = described.filter(|_| is_plain && !has_limit) {
            // It holds a type we're in, so here it goes back to that one and the lines aren't the same.
            let mut around = self.active.iter().filter(|active| active.end.is_some());
            let goes_back = around.any(|active| {
                let number = self.numbers.get(active.name);
                number.is_some_and(|&number| holds.has(number))
            });
            if !goes_back {
                self.is_item = false;
                let _ = writeln!(self.lines, "{}: {LIKE}{}", self.path, like.path);
                let _ = writeln!(self.said, "#{}", like.number);
                if let Some(around) = self.active.last_mut() {
                    around.holds.add_all(holds);
                }
                return;
            }
        }

        let index = self.active.len();
        self.active.push(Active {
            name,
            open,
            end: None,
            of: String::new(),
            label: None,
            said: self.said.len(),
            reaches: index,
            holds: Bits::default(),
        });
        describe(self);

        let Some(mut done) = self.active.pop() else {
            return;
        };
        if self.active.is_empty() {
            return;
        }

        if done.end.is_some() {
            let next = self.numbers.len();
            done.holds
                .add(*self.numbers.entry(done.name).or_insert(next));
        }
        if let Some((label, end)) = done.label.zip(done.end)
            && done.reaches == index
            && let Some(like) = self.written(done.said, label, end)
        {
            self.described.insert(key, (like, done.holds.clone()));
        }
        if let Some(around) = self.active.last_mut() {
            around.reaches = around.reaches.min(done.reaches);
            around.holds.add_all(&done.holds);
        }
    }

    fn written(&mut self, said: usize, label: usize, end: usize) -> Option<Like> {
        self.said[said..].lines().nth(3)?;

        let like = match self.known.get(&self.said[said..]) {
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
                    .insert(self.said[said..].to_owned(), like.clone());
                like
            }
        };
        self.said.truncate(said);
        let _ = writeln!(self.said, "#{}", like.number);
        Some(like)
    }

    fn say(&mut self, what: &[&str]) {
        what.iter().for_each(|what| self.said.push_str(what));
    }

    fn inside(&mut self, name: &str, describe: impl FnOnce(&mut Self)) {
        let end = self.path.len();
        if end > 0 {
            self.path.push('.');
        }
        self.path.push_str(name);
        self.say(&[".", name, ": "]);

        describe(self);
        self.path.truncate(end);
    }

    fn line(&mut self, label: Arguments<'_>) -> usize {
        let start = self.write(label);
        self.said.push_str(&self.lines[start..]);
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

        for max in [self.max.take(), self.bytes.take()].into_iter().flatten() {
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
        // Two handwritten types can have the same name, so the path stays in. Lifetimes are up to the compiler.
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
        self.line(format_args!("secret"));

        if T::SECRET
            && let Some(active) = self.active.last_mut()
        {
            active.name = T::name();
            let end = self.path.len();
            active.end = (end > 0).then_some(end);
        }
        self.inside("value", |shape| {
            shape.enter::<T>(T::SECRET, T::open_shape);
        });
    }

    fn item<T: Encode>(&mut self, name: &str) {
        self.is_item = name == "item";
        self.field::<T>(name, None);
    }

    fn option<T: Encode>(&mut self) {
        let max = self.max.take();
        self.line(format_args!("Option"));
        self.field::<T>("Some", max);
    }

    // A list of numbers goes out in one piece and a list of these one by one, so in a list the text says which.
    fn alias<T: Encode>(&mut self, max: Option<usize>) {
        self.max = self.max.or(max);
        self.is_alias = self.is_item && T::BULK;
        T::wire_shape(self);
    }

    fn record(&mut self, kind: &str, name: &str, of: &[&dyn Display]) {
        // A `Split<'\n'>` would start another line.
        let of: Vec<_> = of
            .iter()
            .map(|of| format!("{of}").escape_debug().collect::<String>())
            .collect();
        let of = of.join(", ");
        let label = match of.is_empty() {
            true => self.line(format_args!("{kind} {name}")),
            false => self.line(format_args!("{kind} {name}<{of}>")),
        };

        let name = name.rsplit(':').next().unwrap_or(name);
        if is_place(&self.path) {
            self.path.clear();
            self.path.push_str(name);
            // Another type had this name before, and the paths we know are in that one.
            if !self.roots.insert(self.path.clone()) {
                self.known.clear();
                self.described.clear();
            }
        }
        if let Some(active) = self.active.last_mut() {
            active.end = Some(self.path.len());
            active.of = of;
            active.label = Some(label);
        }
    }

    // The derive doesn't see a `PhantomData` with another name, so its `T` isn't in the `<>` yet.
    fn phantom<T: ?Sized>(&mut self) {
        let marker = marker::<T>();
        let around = self.active.iter().rev().nth(1);
        let is_known = around.is_some_and(|around| {
            words(&marker).all(|word| words(&around.of).any(|known| known == word))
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
        self.say(&["::", name, "\n"]);
    }

    fn end_variant(&mut self) {
        self.say(&[";"]);
        if let Some(end) = self.path.rfind("::") {
            self.path.truncate(end);
        }
    }

    fn field<T: Encode>(&mut self, name: &str, max: Option<usize>) {
        self.inside(name, |shape| shape.ty::<T>(max));
    }
}
