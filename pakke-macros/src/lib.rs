#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod derive;
mod names;
mod path;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Use `#[derive(Pak)]` on the types you send or save.
///
/// You can use `#[pak(as = Type)]`, `#[pak(skip)]`, `#[pak(default)]`, `#[pak(default = 80)]`, `#[pak(was = "old_name")]`, `#[pak(secret)]` (with the `zeroize` feature) and `#[pak(max_len = N)]` on fields, `#[pak(default)]`, `#[pak(secret)]`, `#[pak(was = "OldName")]` (also on a variant), `#[pak(bound = "...")]` and `#[pak(crate = path)]` on the type.
///
/// `as` sends whatever the type prints or turns into, so on a field with a `#[pak(secret)]` type it doesn't compile. Nobody can check that for one inside a type of your own or behind a type parameter. A `Login<Password>` with `#[pak(as = String)] password: T` sends it in the open.
///
/// A type with a reference in it can only be encoded. Give the owned one the same name and `shape()` gives both the same text.
///
/// When a `Node<T>` has a `Kids<T>` in it and that one has a list of nodes, rustc goes around in circles and stops with `overflow evaluating the requirement` (E0275). Put `#[pak(bound = "T: Pak")]` on both of them.
#[proc_macro_derive(Pak, attributes(pak))]
pub fn pakke(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match derive::expand(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
