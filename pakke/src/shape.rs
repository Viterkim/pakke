use super::{Encode, Pak};
use alloc::{borrow::ToOwned, format, string::String, vec::Vec};
use core::{
    any::type_name,
    fmt::{Arguments, Display, Write},
};

// Bump this when a value gets different bytes than in the last release. A handwritten
// impl hides the lists inside it, so its shape stays the same when their layout changes.
pub const FORMAT: usize = 3;

/// The text `assert_shape` compares, every type, field and limit that decides the bytes.
pub fn shape<T: Encode>() -> String {
    let mut text = Text {
        lines: format!("format {FORMAT}\n"),
        ..Text::default()
    };

    text.ty::<T>(None);
    text.lines
}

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

/// How a type is called without its module. The compiler decides if a lifetime is in there, so that goes.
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

/// The `Channel` in an `Id<Channel>`, for one that isn't in the bytes. It never has to be something we can send,
/// so its name is all there is.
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
    /// `of` is what its name needs besides that, for an `Id<Channel>` and an `Id<Server>` with the same bytes.
    fn record(&mut self, kind: &str, name: &str, of: &[&dyn Display]);
    fn variant(&mut self, name: &str);
    fn end_variant(&mut self);
    fn field<T: Encode>(&mut self, name: &str, max: Option<usize>);

    /// A `PhantomData`, that's only there for its `T`.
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

/// The types in a type, in the order of its [`Shape`].
pub trait Parts {
    fn part<T: Pak>(&mut self);
}

/// A type we're in.
struct Active {
    name: &'static str,
    /// Without the length around it, for a type that's a secret.
    open: bool,
    /// How much of the path is its own, for a struct, an enum or a secret. A `Vec<T>` in a `T` has to
    /// look the same as an `Rc<[T]>`, so it can't be the thing that repeats.
    end: Option<usize>,
    /// What's in the `<>` of its name.
    of: String,
}

#[derive(Default)]
struct Text {
    lines: String,
    path: String,
    active: Vec<Active>,
    max: Option<usize>,
}
impl Text {
    fn ty<T: Encode>(&mut self, max: Option<usize>) {
        self.max = max;
        self.enter::<T>(false, T::wire_shape);
    }

    fn enter<T: Encode>(&mut self, open: bool, describe: fn(&mut Self)) {
        let name = T::name();
        let same = |active: &&Active| active.name == name && active.open == open;
        if let Some(end) = self
            .active
            .iter()
            .filter(same)
            .find_map(|active| active.end)
        {
            let target = self.path[..end].to_owned();
            self.line(format_args!("recursive {target}"));
            return;
        }

        self.active.push(Active {
            name,
            open,
            end: None,
            of: String::new(),
        });
        describe(self);
        self.active.pop();
    }

    fn inside(&mut self, name: &str, describe: impl FnOnce(&mut Self)) {
        let end = self.path.len();
        if end > 0 {
            self.path.push('.');
        }
        self.path.push_str(name);

        describe(self);
        self.path.truncate(end);
    }

    fn line(&mut self, label: Arguments<'_>) {
        if !self.path.is_empty() {
            self.lines.push_str(&self.path);
            self.lines.push_str(": ");
        }

        let start = self.lines.len();
        let _ = self.lines.write_fmt(label);
        if let Some(name) = wire_name(&self.lines[start..]) {
            self.lines.replace_range(start.., name);
        }

        if let Some(max) = self.max.take() {
            let _ = write!(self.lines, " max_len = {max}");
        }
        self.lines.push('\n');
    }
}
impl Shape for Text {
    fn opaque<T: Encode>(&mut self) {
        // We can't see what it writes, and two of them can have the same name in different modules.
        // The compiler decides if a lifetime is in there, so it goes.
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
            // One with a `#[pak(secret)]` on the field too has the same bytes, so it's also this one.
            active.name = T::name();
            // At the top there's no path to point at, so the next one in there gets written out.
            let end = self.path.len();
            active.end = (end > 0).then_some(end);
        }
        self.inside("value", |shape| {
            shape.enter::<T>(T::SECRET, T::open_shape);
        });
    }

    fn item<T: Encode>(&mut self, name: &str) {
        self.field::<T>(name, None);
    }

    fn record(&mut self, kind: &str, name: &str, of: &[&dyn Display]) {
        // A `Split<'\n'>` would start another line.
        let of: Vec<_> = of
            .iter()
            .map(|of| format!("{of}").escape_debug().collect::<String>())
            .collect();
        let of = of.join(", ");
        match of.is_empty() {
            true => self.line(format_args!("{kind} {name}")),
            false => self.line(format_args!("{kind} {name}<{of}>")),
        }

        let name = name.rsplit(':').next().unwrap_or(name);
        if self.path.bytes().all(|byte| byte.is_ascii_digit()) {
            self.path.clear();
            self.path.push_str(name);
        }
        if let Some(active) = self.active.last_mut() {
            active.end = Some(self.path.len());
            active.of = of;
        }
    }

    // The derive doesn't know a `PhantomData` with another name when it sees one, then the `T` isn't in the `<>` yet.
    fn phantom<T: ?Sized>(&mut self) {
        let marker = marker::<T>();
        let around = self.active.iter().rev().nth(1);
        let is_known = around.is_some_and(|around| {
            words(&marker).all(|word| words(&around.of).any(|known| known == word))
        });
        match is_known {
            true => self.line(format_args!("PhantomData")),
            false => self.line(format_args!("PhantomData<{marker}>")),
        }
    }

    fn variant(&mut self, name: &str) {
        self.path.push_str("::");
        self.path.push_str(name);
        self.lines.push_str(&self.path);
        self.lines.push('\n');
    }

    fn end_variant(&mut self) {
        if let Some(end) = self.path.rfind("::") {
            self.path.truncate(end);
        }
    }

    fn field<T: Encode>(&mut self, name: &str, max: Option<usize>) {
        self.inside(name, |shape| shape.ty::<T>(max));
    }
}
