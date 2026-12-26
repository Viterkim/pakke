use super::{
    Body, GUARDS, Member,
    bounds::{Borrows, holds, is_generic, is_named, unsized_parameters},
    generate::Static,
    whole,
};
use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use std::collections::HashSet;
use syn::{
    Generics, Ident, Token, Type, TypeParamBound, WherePredicate, ext::IdentExt, parse_quote,
    punctuated::Punctuated, spanned::Spanned, visit_mut::VisitMut,
};

pub struct Sent {
    pub secret: bool,
    pub asked: Vec<Asked>,
    pub checks: TokenStream,
    pub generic_checks: Vec<TokenStream>,
}

pub struct Asked {
    pub ty: TokenStream,
    behind: bool,
}
impl Asked {
    fn new(ty: impl ToTokens) -> Self {
        Self {
            ty: ty.to_token_stream(),
            behind: false,
        }
    }
}

pub fn sent_bytes(
    name: &Ident,
    generics: &Generics,
    bound: Option<&[WherePredicate]>,
    body: &Body,
    hidden: bool,
    pakke: &TokenStream,
) -> Sent {
    let (_, arguments, _) = generics.split_for_impl();
    let mut own = Own(parse_quote!(#name #arguments));
    let mut wire = |field: &Member| {
        let mut ty = field.wire().clone();
        own.visit_type_mut(&mut ty);
        ty
    };

    let open = body.active().filter(|field| !field.marked && !hidden);
    let (generic, plain): (Vec<_>, Vec<_>) = open
        .map(|field| (wire(field), field.label()))
        .partition(|(ty, _)| is_generic(ty, generics));

    let plain = plain.into_iter().map(|(ty, _)| ty);
    let checked = plain.filter(|ty| GUARDS && !whole::prints(ty));
    let checks = checked.map(|mut ty| {
        Static.visit_type_mut(&mut ty);
        quote_spanned!(ty.span()=> const _: () = #pakke::check_unmarked::<#ty, <#ty as #pakke::Encode>::Bytes>();)
    });
    let sent_as = body
        .active()
        .filter(|field| field.marked && field.send_as.is_some());
    let (generic_as, sent_as): (Vec<_>, Vec<_>) =
        sent_as.map(wire).partition(|ty| is_generic(ty, generics));
    let check = |ty: &Type| quote_spanned!(ty.span()=> #pakke::check_sent_as(<<#ty as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET));
    let sent_as = sent_as.into_iter().map(|mut ty| {
        Static.visit_type_mut(&mut ty);
        let check = check(&ty);
        quote!(const _: () = #check;)
    });
    let checks = quote!(#(#checks)* #(#sent_as)*);
    let mut generic_checks: Vec<_> = generic_as.iter().map(check).collect();

    let secret = hidden || body.active().any(|field| field.marked);
    let mut asked = Vec::new();
    if !hidden {
        if let Some(bound) = bound {
            bounded(generics, bound, &mut asked);
        }
        for (ty, label) in &generic {
            if !ask(ty, name, generics, bound.is_some(), &mut asked) && GUARDS && !secret {
                let msg = format!(
                    "there's a secret in `{}.{label}`, so put `#[pak(secret)]` above that field",
                    name.unraw()
                );
                generic_checks.push(quote_spanned! {ty.span()=> #pakke::check_open(
                    <<#ty as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET
                        && !<<Self as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET,
                    #msg,
                )});
            }
        }
    }

    Sent {
        secret,
        asked,
        checks,
        generic_checks,
    }
}

struct Own(Type);
impl VisitMut for Own {
    fn visit_type_mut(&mut self, ty: &mut Type) {
        match ty {
            Type::Path(path) if path.qself.is_none() && path.path.is_ident("Self") => {
                *ty = self.0.clone();
            }
            _ => syn::visit_mut::visit_type_mut(self, ty),
        }
    }
}

fn is_other(ty: &Type, generics: &Generics) -> bool {
    let Type::Path(path) = ty else {
        return true;
    };
    let first = path.path.segments.first();
    let is_param = |ident: &Ident| generics.type_params().any(|param| param.ident == *ident);
    let known = path.qself.is_some()
        || first.is_some_and(|first| is_param(&first.ident))
        || is_named(&path.path, "Zeroizing");
    !known && !whole::is_ours(ty) && is_generic(ty, generics)
}

fn has_other(ty: &Type, generics: &Generics) -> bool {
    let mut found = Vec::new();
    whole::named(ty, &mut found);
    found.into_iter().any(|ty| is_other(ty, generics))
}

pub fn asked_whole(
    name: &Ident,
    generics: &Generics,
    bound: Option<&[WherePredicate]>,
    wire: &Type,
) -> Vec<Asked> {
    let mut asked = Vec::new();
    if let Some(bound) = bound {
        bounded(generics, bound, &mut asked);
    }
    ask(wire, name, generics, bound.is_some(), &mut asked);
    asked
}

/// With a `bound` two types can hold each other, and asking through their fields would never end.
fn ask(
    ty: &Type,
    name: &Ident,
    generics: &Generics,
    bounded: bool,
    asked: &mut Vec<Asked>,
) -> bool {
    let is_open = !holds(ty, name) && !(bounded && has_other(ty, generics));
    match is_open {
        true => ask_open(ty, generics, asked),
        false => around(ty, generics, (!bounded).then_some(name), asked),
    }
    is_open
}

/// rustc can't pick between a bound on `&'a T` and one on `&'b T`, so ask what's behind the reference. A `T: ?Sized`
/// can be a `str`, and only the reference to that one can be sent.
fn ask_open(ty: &Type, generics: &Generics, asked: &mut Vec<Asked>) {
    let mut names = HashSet::new();
    crate::names::collect(ty.to_token_stream(), &mut names);
    let is_unsized = unsized_parameters(generics)
        .iter()
        .any(|param| names.contains(&param.to_string()));
    if !Borrows::of(ty).any() || is_unsized {
        asked.push(Asked::new(ty));
        return;
    }

    let mut found = Vec::new();
    whole::named(ty, &mut found);
    let found = found.into_iter().filter(|ty| !whole::is_ours(ty));
    asked.extend(found.map(|ty| Asked {
        behind: true,
        ..Asked::new(ty)
    }));
}

fn around(ty: &Type, generics: &Generics, name: Option<&Ident>, asked: &mut Vec<Asked>) {
    let mut found = Vec::new();
    whole::named(ty, &mut found);
    let found = found.into_iter().filter(|ty| {
        !whole::is_ours(ty)
            && match name {
                Some(name) => !holds(ty, name),
                None => !is_generic(ty, generics),
            }
    });
    asked.extend(found.map(Asked::new));
}

fn bounded(generics: &Generics, bound: &[WherePredicate], asked: &mut Vec<Asked>) {
    let can_send = |bounds: &Punctuated<TypeParamBound, Token![+]>| {
        bounds.iter().any(|bound| match bound {
            TypeParamBound::Trait(bound) => {
                let last = bound.path.segments.last();
                last.is_some_and(|last| last.ident == "Pak" || last.ident == "Encode")
            }
            _ => false,
        })
    };

    let params = generics.type_params();
    asked.extend(
        params
            .filter(|param| can_send(&param.bounds))
            .map(|param| Asked::new(&param.ident)),
    );
    let own = generics
        .where_clause
        .iter()
        .flat_map(|clause| &clause.predicates);
    for predicate in own.chain(bound) {
        if let WherePredicate::Type(predicate) = predicate
            && predicate.lifetimes.is_none()
            && can_send(&predicate.bounds)
        {
            asked.push(Asked::new(&predicate.bounded_ty));
        }
    }
}

/// A public struct can't name a private field type in its `Encode::Bytes`. A bound lets rustc infer the bytes instead.
pub fn bytes_of(
    asked: &[Asked],
    generics: &mut Generics,
    decode: &mut Generics,
    base: &Ident,
    pakke: &TokenStream,
) -> TokenStream {
    let params: HashSet<_> = generics
        .type_params()
        .map(|param| param.ident.to_string())
        .collect();
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let asked = asked
        .iter()
        .filter(|asked| seen.insert(asked.ty.to_string()));
    for (index, Asked { ty, behind }) in asked.enumerate() {
        if *behind {
            for generics in [&mut *generics, &mut *decode] {
                let predicates = &mut generics.make_where_clause().predicates;
                predicates.push(parse_quote!(#ty: #pakke::Encode));
            }
        }
        if params.contains(&ty.to_string()) {
            found.push(quote!(<#ty as #pakke::Encode>::Bytes));
            continue;
        }

        let bytes = format_ident!("{base}{index}");
        generics
            .params
            .push(parse_quote!(#bytes: #pakke::SentBytes));
        let predicates = &mut generics.make_where_clause().predicates;
        predicates.push(parse_quote!(#ty: #pakke::Encode<Bytes = #bytes>));
        found.push(bytes.to_token_stream());
    }
    together(&found, pakke)
}

/// In halves, rustc only goes 128 types deep and somebody has a struct with more fields than that.
fn together(found: &[TokenStream], pakke: &TokenStream) -> TokenStream {
    match found {
        [] => quote!(#pakke::PlainBytes),
        [one] => one.clone(),
        many => {
            let (first, second) = many.split_at(many.len() / 2);
            let (first, second) = (together(first, pakke), together(second, pakke));
            quote!(<#first as #pakke::SentBytes>::And<#second>)
        }
    }
}
