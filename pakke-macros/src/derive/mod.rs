mod bounds;
mod convert;
mod generate;
mod impls;
mod parse;

pub use generate::expand;
use syn::{Expr, LitStr, Path, Type, WherePredicate};

pub struct Options {
    pub krate: Option<Path>,
    pub bound: Option<Vec<WherePredicate>>,
    pub secret: bool,
    /// The `default` in `#[pak(default)]`.
    pub default: Option<Path>,
    pub was: Vec<LitStr>,
}

/// What an older file gets for a field it doesn't have.
pub enum Missing {
    Default,
    Value(Expr),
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
    pub secret: bool,
    pub max_len: Option<Expr>,
    pub missing: Option<Missing>,
    /// What it was called before.
    pub was: Vec<LitStr>,
}

pub struct Shape {
    pub style: Style,
    pub members: Vec<Member>,
}
