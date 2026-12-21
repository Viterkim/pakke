use proc_macro2::{Span, TokenStream, TokenTree};
use std::collections::HashSet;
use syn::Ident;

pub fn collect(tokens: TokenStream, reserved: &mut HashSet<String>) -> bool {
    let mut macro_syntax = false;

    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                reserved.insert(ident.to_string().trim_start_matches("r#").to_owned());
            }
            TokenTree::Group(group) => macro_syntax |= collect(group.stream(), reserved),
            TokenTree::Punct(punct) => macro_syntax |= punct.as_char() == '!',
            _ => {}
        }
    }

    macro_syntax
}

pub fn binding(reserved: &mut HashSet<String>, base: &str) -> Ident {
    let mut name = base.to_owned();

    while reserved.contains(&name) {
        name.insert(0, '_');
    }

    reserved.insert(name.clone());
    Ident::new(&name, Span::mixed_site())
}
