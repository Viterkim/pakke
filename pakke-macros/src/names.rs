use proc_macro2::{Span, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
};
use syn::{DeriveInput, Ident, Lifetime};

pub struct Names {
    reserved: HashSet<String>,
    /// A macro in the type can expand to any name and we can't see which, so our names get a hash then.
    suffix: Option<String>,
}
impl Names {
    pub fn of(input: &DeriveInput) -> Self {
        let mut reserved = HashSet::new();
        let tokens = input.to_token_stream();
        let has_macros = collect(tokens.clone(), &mut reserved);

        let suffix = has_macros.then(|| {
            let mut hash = DefaultHasher::new();
            tokens.to_string().hash(&mut hash);
            format!("_{:016x}", hash.finish())
        });
        Self { reserved, suffix }
    }

    pub fn binding(&mut self, base: &str) -> Ident {
        let mut name = base.to_owned();
        if let Some(suffix) = &self.suffix {
            name.push_str(suffix);
        }

        while self.reserved.contains(&name) {
            name.insert(0, '_');
        }

        let ident = Ident::new(&name, Span::mixed_site());
        self.reserved.insert(name);
        ident
    }

    pub fn lifetime(&mut self, base: &str) -> Lifetime {
        let name = self.binding(base);
        Lifetime::new(&format!("'{name}"), Span::mixed_site())
    }

    /// A const in the caller's scope can turn a parameter into a pattern. Shadow it unless the bounds contain macros.
    pub fn shadow(&self, bounds: TokenStream, names: &[&Ident]) -> Option<TokenStream> {
        if self.suffix.is_some() && collect(bounds, &mut HashSet::new()) {
            return None;
        }

        Some(quote! {
            #[allow(unused_imports)]
            use ::core::mem::{#(drop as #names),*};
        })
    }
}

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
