use crate::{
    Encode, Kind, Pak, PakError, Parts, Reader, Shape, Slots, Walk, levels,
    shape::last_names,
    slot,
    table::{Columns, Group},
};
use std::{
    any::type_name,
    cell::OnceCell,
    collections::{HashMap, HashSet},
    fmt::{Arguments, Display},
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6},
    rc::Rc,
    vec::IntoIter,
};

pub type Schemas = HashMap<fn() -> Schema, Rc<Schema>>;

type Read = fn(&mut Reader<'_>) -> Result<(), PakError>;

/// What stays hidden when the bytes in front of us could be the ones of a secret.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cover {
    Nothing,
    /// Text, lists and what somebody wrote by hand. A few small numbers can't show much of a key.
    Long,
    All,
}

/// This many bytes in numbers are a key too, however small each of them is.
pub const LONG: usize = 16;

pub struct Field {
    pub name: String,
    describe: fn() -> Schema,
}
impl Field {
    pub fn ty(&self, schemas: &mut Schemas) -> Rc<Schema> {
        schemas
            .entry(self.describe)
            .or_insert_with(|| Rc::new((self.describe)()))
            .clone()
    }
}

pub struct Variant {
    /// `Command::Move`, or only `Some` for an Option.
    pub label: String,
    pub fields: Vec<Field>,
}
impl Variant {
    pub fn name(&self) -> &str {
        self.label.rsplit("::").next().unwrap_or(&self.label)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Opaque,
    Secret,
    Leaf,
    Struct,
    Enum,
    Boxed,
    Array(usize),
    List,
    Set,
    Map,
}

pub struct Schema {
    pub form: Form,
    pub name: String,
    pub fields: Vec<Field>,
    pub variants: Vec<Variant>,
    pub slots: Slots,
    pub byte: bool,
    pub flat: bool,
    /// The memory one of them takes in a list.
    pub slot: usize,
    pub levels: usize,
    /// The columns it has when it's made of numbers.
    pub numbers: Vec<Kind>,
    pub text: bool,
    /// `None` when all we know is how to send it.
    pub read: Option<Read>,
    /// The types of its fields, the shape only has them as something to send.
    parts: IntoIter<fn() -> Schema>,
    /// What each variant has to hide, see [`Schema::cover`].
    covers: OnceCell<Vec<Cover>>,
}
impl Schema {
    pub fn of<T: Pak>() -> Self {
        let mut types = Types(Vec::new());
        T::parts(&mut types);
        Self::new::<T>(Some(read::<T>), types.0)
    }

    pub fn sent<T: Encode>() -> Self {
        Self::new::<T>(None, Vec::new())
    }

    fn new<T: Encode>(read: Option<Read>, parts: Vec<fn() -> Self>) -> Self {
        let mut schema = Self {
            form: Form::Opaque,
            name: String::new(),
            fields: Vec::new(),
            variants: Vec::new(),
            slots: T::SLOTS,
            byte: T::BYTE,
            flat: T::FLAT,
            slot: slot::<T>(),
            levels: levels::<T>(),
            numbers: Vec::new(),
            text: false,
            read,
            parts: parts.into_iter(),
            covers: OnceCell::new(),
        };
        T::wire_shape(&mut schema);
        T::columns(&mut schema);
        schema
    }

    /// A handwritten type can have a secret in it, we only know once we've read it.
    pub fn may_hide(&self, schemas: &mut Schemas) -> bool {
        let is_one = |form| matches!(form, Form::Opaque | Form::Secret);
        is_one(self.form) || finds(self.all_fields(), schemas, is_one)
    }

    /// If it says itself that there's a secret in it.
    pub fn hides(&self, schemas: &mut Schemas) -> bool {
        let is_one = |form| form == Form::Secret;
        is_one(self.form) || finds(self.all_fields(), schemas, is_one)
    }

    fn all_fields(&self) -> impl Iterator<Item = &Field> {
        let variants = self.variants.iter().flat_map(|variant| &variant.fields);
        self.fields.iter().chain(variants)
    }

    /// The tag of a message can be wrong or from another version, and then the secret of one variant gets read as
    /// the name in another one.
    pub fn cover(&self, tag: usize, schemas: &mut Schemas) -> Cover {
        let covers = self.covers.get_or_init(|| {
            let variants = self.variants.iter();
            let is_one = |form| form == Form::Secret;
            let hides = variants.map(|variant| finds(variant.fields.iter(), schemas, is_one));
            let hides: Vec<_> = hides.collect();

            let covers = self.variants.iter().enumerate().map(|(tag, variant)| {
                let mut others = hides.iter().enumerate();
                match others.any(|(other, &hides)| hides && other != tag) {
                    false => Cover::Nothing,
                    true if numbers(&mut variant.fields.iter(), schemas, 0) < LONG => Cover::Long,
                    true => Cover::All,
                }
            });
            covers.collect()
        });
        covers.get(tag).copied().unwrap_or(Cover::All)
    }

    /// If it's as long as a key on its own.
    pub fn is_long(&self) -> bool {
        let bytes = self.numbers.iter().map(|kind| usize::from(kind.bytes));
        self.text || !self.variants.is_empty() || bytes.sum::<usize>() >= LONG
    }

    /// The order of these is different every time.
    pub fn is_random(&self) -> bool {
        matches!(self.form, Form::Set | Form::Map) && self.name.starts_with("Hash")
    }

    /// Whether a list of these fits on one line.
    pub fn is_short(&self) -> bool {
        self.form == Form::Leaf
            && matches!(self.name.as_str(), "u8" | "i8" | "bool" | "f32" | "f64")
    }
}

/// If one of these is somewhere in the types of those fields.
fn finds<'f>(
    fields: impl Iterator<Item = &'f Field>,
    schemas: &mut Schemas,
    is_one: impl Fn(Form) -> bool,
) -> bool {
    let mut seen = HashSet::new();
    let mut left: Vec<_> = fields.map(|field| field.describe).collect();
    while let Some(describe) = left.pop() {
        if !seen.insert(describe) {
            continue;
        }

        let ty = schemas
            .entry(describe)
            .or_insert_with(|| Rc::new(describe()));
        if is_one(ty.form) {
            return true;
        }
        left.extend(ty.all_fields().map(|field| field.describe));
    }
    false
}

/// How many bytes the numbers in there have, without the ones in a list.
fn numbers(fields: &mut dyn Iterator<Item = &Field>, schemas: &mut Schemas, depth: usize) -> usize {
    // It holds itself, or it's so deep that nobody misses the numbers.
    if depth > 8 {
        return LONG;
    }

    let mut sum = 0usize;
    for field in fields {
        let ty = field.ty(schemas);
        let inside = |schemas| numbers(&mut ty.all_fields(), schemas, depth + 1);
        let bytes = match ty.form {
            Form::Leaf => ty.numbers.iter().map(|kind| usize::from(kind.bytes)).sum(),
            Form::Array(count) => inside(schemas).saturating_mul(count),
            Form::Struct | Form::Enum | Form::Boxed => inside(schemas),
            Form::Opaque | Form::Secret | Form::List | Form::Set | Form::Map => 0,
        };
        sum = sum.saturating_add(bytes);
    }
    sum
}

struct Types(Vec<fn() -> Schema>);
impl Parts for Types {
    fn part<T: Pak>(&mut self) {
        self.0.push(Schema::of::<T>);
    }
}
impl Shape for Schema {
    fn opaque<T: Encode>(&mut self) {
        self.name = last_names(type_name::<T>());
    }

    fn leaf(&mut self, name: Arguments<'_>) {
        self.form = Form::Leaf;
        self.name = name.to_string();

        let types: [fn() -> Self; 2] = match (self.name.as_str(), self.read) {
            ("IpAddr", Some(_)) => [Self::of::<Ipv4Addr>, Self::of::<Ipv6Addr>],
            ("IpAddr", None) => [Self::sent::<Ipv4Addr>, Self::sent::<Ipv6Addr>],
            ("SocketAddr", Some(_)) => [Self::of::<SocketAddrV4>, Self::of::<SocketAddrV6>],
            ("SocketAddr", None) => [Self::sent::<SocketAddrV4>, Self::sent::<SocketAddrV6>],
            _ => return,
        };
        for (describe, name) in types.into_iter().zip(["V4", "V6"]) {
            self.variant(name);
            self.push(Field {
                name: String::new(),
                describe,
            });
        }
    }

    fn container(&mut self, name: Arguments<'_>) {
        self.name = name.to_string();
        self.form = match self.name.as_str() {
            "tuple" => Form::Struct,
            "Option" | "Result" => Form::Enum,
            "Box" | "Rc" | "Arc" => Form::Boxed,
            "BTreeSet" | "HashSet" => Form::Set,
            "BTreeMap" | "HashMap" => Form::Map,
            name => {
                let length = name.strip_prefix("[_; ").and_then(|s| s.strip_suffix(']'));
                match length.and_then(|length| length.parse().ok()) {
                    Some(length) => Form::Array(length),
                    None => Form::List,
                }
            }
        };

        if self.name == "Option" {
            self.variants.push(Variant {
                label: "None".into(),
                fields: Vec::new(),
            });
        }
    }

    fn secret<T: Encode>(&mut self) {
        self.form = Form::Secret;
        self.name = "secret".into();
    }

    fn record(&mut self, kind: &str, name: &str, _: &[&dyn Display]) {
        self.form = if kind == "enum" {
            Form::Enum
        } else {
            Form::Struct
        };
        self.name = name.rsplit("::").next().unwrap_or(name).into();
    }

    fn variant(&mut self, name: &str) {
        self.variants.push(Variant {
            label: format!("{}::{name}", self.name),
            fields: Vec::new(),
        });
    }

    fn end_variant(&mut self) {}

    fn item<T: Encode>(&mut self, name: &str) {
        // The items of an Option or a Result are what's in their variants.
        if self.form == Form::Enum {
            self.variants.push(Variant {
                label: name.into(),
                fields: Vec::new(),
            });
            return self.field::<T>("", None);
        }
        self.field::<T>(name, None);
    }

    fn field<T: Encode>(&mut self, name: &str, _: Option<usize>) {
        let describe = match self.read {
            Some(_) => self.parts.next(),
            None => Some(Self::sent::<T> as fn() -> Self),
        };
        if let Some(describe) = describe {
            self.push(Field {
                name: name.into(),
                describe,
            });
        }
    }
}
impl Schema {
    fn push(&mut self, field: Field) {
        match self.variants.last_mut() {
            Some(variant) => variant.fields.push(field),
            None => self.fields.push(field),
        }
    }
}
impl Walk for Schema {
    fn number(&mut self, kind: Kind) {
        self.numbers.push(kind);
    }

    fn text(&mut self) {
        self.text = true;
    }

    fn fields(&mut self, _: &'static str, _: &[(&'static str, Columns)]) {}

    fn stream(&mut self) {}

    fn variants(&mut self, _: usize, _: &[(usize, Slots, Columns)]) {}

    fn list(&mut self, _: Group) {}

    fn repeat(&mut self, _: usize, _: Group) {}
}

pub fn read<T: Pak>(reader: &mut Reader<'_>) -> Result<(), PakError> {
    match T::get_from(reader) {
        Ok(mut value) => {
            value.wipe(false);
            Ok(())
        }
        Err(failed) => Err(reader.why(failed)),
    }
}
