use crate::{Layout, Pak, Shape, shape::short_name};
use std::{any::type_name, collections::HashMap, fmt::Arguments, rc::Rc};

pub type Schemas = HashMap<fn() -> Schema, Rc<Schema>>;

pub struct Field {
    pub name: String,
    pub max: usize,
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
    pub name: String,
    pub fields: Vec<Field>,
}

#[derive(PartialEq)]
pub enum Kind {
    Opaque,
    Leaf,
    Container,
    Struct,
    Enum,
}

pub struct Schema {
    pub kind: Kind,
    pub name: String,
    pub ty: &'static str,
    pub row: Layout,
    pub size: usize,
    pub align: usize,
    pub memory: usize,
    pub extra: usize,
    pub fields: Vec<Field>,
    pub variants: Vec<Variant>,
}
impl Schema {
    pub fn of<T: Pak>() -> Self {
        let mut schema = Self {
            kind: Kind::Opaque,
            name: String::new(),
            ty: type_name::<T>(),
            row: T::ROW,
            size: size_of::<T>(),
            align: align_of::<T>(),
            memory: if T::MEMORY == T::INLINE {
                size_of::<T>()
            } else {
                T::MEMORY
            },
            extra: T::MEMORY.saturating_sub(T::INLINE),
            fields: Vec::new(),
            variants: Vec::new(),
        };
        T::wire_shape(&mut schema);
        schema
    }
}
impl Shape for Schema {
    fn opaque<T: Pak>(&mut self) {
        self.name = short_name::<T>();
    }

    fn leaf(&mut self, name: Arguments<'_>) {
        self.kind = Kind::Leaf;
        self.name = name.to_string();
    }

    fn container(&mut self, name: Arguments<'_>) {
        self.kind = Kind::Container;
        self.name = name.to_string();
    }

    fn record(&mut self, kind: &str, name: &str) {
        self.kind = if kind == "enum" {
            Kind::Enum
        } else {
            Kind::Struct
        };
        self.name = name.into();
    }

    fn variant(&mut self, name: &str) {
        self.variants.push(Variant {
            name: name.into(),
            fields: Vec::new(),
        });
    }

    fn end_variant(&mut self) {}

    fn item<T: Pak>(&mut self, name: &str) {
        self.field::<T>(name, None);
    }

    fn field<T: Pak>(&mut self, name: &str, max: Option<usize>) {
        let fields = match self.variants.last_mut() {
            Some(variant) => &mut variant.fields,
            None => &mut self.fields,
        };

        fields.push(Field {
            name: name.into(),
            max: max.unwrap_or(usize::MAX),
            describe: Self::of::<T>,
        });
    }
}
