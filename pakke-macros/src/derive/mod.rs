mod bounds;
mod convert;
mod generate;
mod impls;
mod layout;
mod limit;
mod parse;
mod remote;
mod sent;
mod whole;

pub use generate::expand;
use limit::Limit;
use syn::{Expr, Ident, LitStr, Path, Type, WherePredicate};

const GUARDS: bool = cfg!(feature = "zeroize");

#[derive(Default)]
pub struct Options {
    pub krate: Option<Path>,
    pub bound: Option<Vec<WherePredicate>>,
    pub secret: bool,
    pub default: Option<Path>,
    pub was: Vec<LitStr>,
    pub send_as: Option<Box<Type>>,
    pub remote: Option<Path>,
    pub limit: Limit,
    pub max_items: Option<Expr>,
    pub check: Option<Path>,
}

pub enum Missing {
    Default,
    Value(Expr),
    FromStruct,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Named,
    Tuple,
    Unit,
}

pub struct Member {
    pub name: syn::Member,
    pub ty: Type,
    pub send_as: Option<Box<Type>>,
    pub skip: bool,
    pub marked: bool,
    pub limit: Limit,
    pub check: Option<Path>,
    pub missing: Option<Missing>,
    pub reset: bool,
    pub was: Vec<LitStr>,
}

pub struct Shape {
    pub name: Ident,
    pub was: Vec<LitStr>,
    pub style: Style,
    pub members: Vec<Member>,
}

pub enum Body {
    Struct(Shape),
    Enum(Vec<Shape>),
}
