use super::{
    Body, GUARDS, Member,
    bounds::{Borrows, ReplaceLifetimes::Static, holds, is_generic, is_named, unsized_parameters},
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
    pub sources: Vec<ByteSource>,
    pub checks: TokenStream,
    pub generic_checks: Vec<TokenStream>,
}

pub struct ByteSource {
    ty: TokenStream,
    borrowed: bool,
}
impl ByteSource {
    fn new(ty: impl ToTokens) -> Self {
        Self {
            ty: ty.to_token_stream(),
            borrowed: false,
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
    let mut replace_self = ReplaceSelf(parse_quote!(#name #arguments));
    let mut wire = |field: &Member| {
        let mut ty = field.wire().clone();
        replace_self.visit_type_mut(&mut ty);
        ty
    };

    let mut conversion_checks = TokenStream::new();
    let mut generic_checks = Vec::new();
    let conversions = body
        .active()
        .filter(|field| field.marked && field.send_as.is_some());
    for field in conversions {
        let mut ty = wire(field);
        let generic = is_generic(&ty, generics);
        if !generic {
            Static.visit_type_mut(&mut ty);
        }

        let check = quote_spanned! {ty.span()=>
            #pakke::check_sent_as(<<#ty as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET)
        };
        if generic {
            generic_checks.push(check);
        } else {
            conversion_checks.extend(quote!(const _: () = #check;));
        }
    }

    let secret = hidden || body.active().any(|field| field.marked);
    let mut sources = Vec::new();
    if let Some(bound) = bound.filter(|_| !hidden) {
        add_bound_sources(generics, bound, &mut sources);
    }

    let mut checks = TokenStream::new();
    for field in body.active().filter(|field| !hidden && !field.marked) {
        let mut ty = wire(field);
        if is_generic(&ty, generics) {
            let recursive = add_sources(&ty, name, generics, bound.is_some(), &mut sources);
            if GUARDS && recursive && !secret {
                let msg = format!(
                    "there's a secret in `{}.{}`, so put `#[pak(secret)]` above that field",
                    name.unraw(),
                    field.label()
                );
                generic_checks.push(quote_spanned! {ty.span()=> #pakke::check_open(
                    <<#ty as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET
                        && !<<Self as #pakke::Encode>::Bytes as #pakke::SentBytes>::SECRET,
                    #msg,
                )});
            }
        } else if GUARDS && !whole::is_plain(&ty) {
            Static.visit_type_mut(&mut ty);
            checks.extend(quote_spanned! {ty.span()=>
                const _: () = #pakke::check_unmarked::<#ty, <#ty as #pakke::Encode>::Bytes>();
            });
        }
    }

    checks.extend(conversion_checks);
    Sent {
        secret,
        sources,
        checks,
        generic_checks,
    }
}

struct ReplaceSelf(Type);
impl VisitMut for ReplaceSelf {
    fn visit_type_mut(&mut self, ty: &mut Type) {
        match ty {
            Type::Path(path) if path.qself.is_none() && path.path.is_ident("Self") => {
                *ty = self.0.clone();
            }
            _ => syn::visit_mut::visit_type_mut(self, ty),
        }
    }
}

fn is_custom_generic(ty: &Type, generics: &Generics) -> bool {
    let Type::Path(path) = ty else {
        return true;
    };
    let first = path.path.segments.first();
    let is_param = |ident: &Ident| generics.type_params().any(|param| param.ident == *ident);
    let known = path.qself.is_some()
        || first.is_some_and(|first| is_param(&first.ident))
        || is_named(&path.path, "Zeroizing");
    !known && !whole::is_builtin(ty) && is_generic(ty, generics)
}

pub fn wire_sources(
    name: &Ident,
    generics: &Generics,
    bound: Option<&[WherePredicate]>,
    wire: &Type,
) -> Vec<ByteSource> {
    let mut sources = Vec::new();
    if let Some(bound) = bound {
        add_bound_sources(generics, bound, &mut sources);
    }

    add_sources(wire, name, generics, bound.is_some(), &mut sources);
    sources
}

// Following every field can hit a cycle when `bound` allows mutual recursion.
fn add_sources(
    ty: &Type,
    name: &Ident,
    generics: &Generics,
    bounded: bool,
    sources: &mut Vec<ByteSource>,
) -> bool {
    let mut types = Vec::new();
    let recursive = holds(ty, name);
    if bounded || recursive {
        whole::named(ty, &mut types);
    }

    if recursive || bounded && types.iter().any(|ty| is_custom_generic(ty, generics)) {
        let independent = types.into_iter().filter(|ty| {
            if whole::is_builtin(ty) {
                return false;
            }
            if bounded {
                !is_generic(ty, generics)
            } else {
                !holds(ty, name)
            }
        });
        sources.extend(independent.map(ByteSource::new));
        return true;
    }

    // Use T to avoid ambiguous &'a T and &'b T bounds. For str only &str implements Encode.
    if !Borrows::of(ty).any() || uses_unsized_parameter(ty, generics) {
        sources.push(ByteSource::new(ty));
        return false;
    }

    if !bounded {
        whole::named(ty, &mut types);
    }
    let borrowed = types.into_iter().filter(|ty| !whole::is_builtin(ty));
    sources.extend(borrowed.map(|ty| ByteSource {
        borrowed: true,
        ..ByteSource::new(ty)
    }));
    false
}

fn uses_unsized_parameter(ty: &Type, generics: &Generics) -> bool {
    let mut names = HashSet::new();
    crate::names::collect(ty.to_token_stream(), &mut names);

    unsized_parameters(generics)
        .iter()
        .any(|param| names.contains(&param.to_string()))
}

fn add_bound_sources(generics: &Generics, bound: &[WherePredicate], sources: &mut Vec<ByteSource>) {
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
    sources.extend(
        params
            .filter(|param| can_send(&param.bounds))
            .map(|param| ByteSource::new(&param.ident)),
    );
    let predicates = generics
        .where_clause
        .iter()
        .flat_map(|clause| &clause.predicates);
    for predicate in predicates.chain(bound) {
        if let WherePredicate::Type(predicate) = predicate
            && predicate.lifetimes.is_none()
            && can_send(&predicate.bounds)
        {
            sources.push(ByteSource::new(&predicate.bounded_ty));
        }
    }
}

// A public struct can't name a private field type in Encode::Bytes. Let rustc infer it from a bound.
pub fn bytes_of(
    sources: &[ByteSource],
    generics: &mut Generics,
    decode: &mut Generics,
    base: &Ident,
    pakke: &TokenStream,
) -> (TokenStream, TokenStream) {
    let types = sources.iter().map(|source| &source.ty);
    let shows = quote!(false #(|| <#types as #pakke::Encode>::SHOWS)*);

    let params: HashSet<_> = generics
        .type_params()
        .map(|param| param.ident.to_string())
        .collect();
    let mut buffers = Vec::new();
    let mut seen = HashSet::new();
    let sources = sources
        .iter()
        .filter(|source| seen.insert(source.ty.to_string()));
    for (index, ByteSource { ty, borrowed }) in sources.enumerate() {
        if *borrowed {
            for generics in [&mut *generics, &mut *decode] {
                let predicates = &mut generics.make_where_clause().predicates;
                predicates.push(parse_quote!(#ty: #pakke::Encode));
            }
        }
        if params.contains(&ty.to_string()) {
            buffers.push(quote!(<#ty as #pakke::Encode>::Bytes));
            continue;
        }

        let bytes = format_ident!("{base}{index}");
        generics
            .params
            .push(parse_quote!(#bytes: #pakke::SentBytes));
        let predicates = &mut generics.make_where_clause().predicates;
        predicates.push(parse_quote!(#ty: #pakke::Encode<Bytes = #bytes>));
        buffers.push(bytes.to_token_stream());
    }
    (combine(&buffers, pakke), shows)
}

// Split in half to stay below rustc's default recursion limit (128) on large structs.
fn combine(buffers: &[TokenStream], pakke: &TokenStream) -> TokenStream {
    match buffers {
        [] => quote!(#pakke::PlainBytes),
        [one] => one.clone(),
        many => {
            let (first, second) = many.split_at(many.len() / 2);
            let (first, second) = (combine(first, pakke), combine(second, pakke));
            quote!(<#first as #pakke::SentBytes>::And<#second>)
        }
    }
}
