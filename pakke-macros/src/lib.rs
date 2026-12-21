#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod derive;
mod names;
mod path;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Use `#[derive(Pak)]` on the types you send or save.
///
/// You can use `#[pak(as = Type)]`, `#[pak(skip)]` and `#[pak(max_len = N)]` on fields, `#[pak(bound = "...")]` and `#[pak(crate = path)]` on the type.
#[proc_macro_derive(Pak, attributes(pak))]
pub fn pakke(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match derive::expand(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
