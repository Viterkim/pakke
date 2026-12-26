use super::{GUARDS, bounds::borrowed_from, whole::prints};
use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{
    Expr, GenericArgument, Ident, Path, PathArguments, PathSegment, Type, ext::IdentExt,
    spanned::Spanned,
};

pub enum Conversion<'a> {
    Value,
    Option(&'a Type, &'a Type),
    Vec(&'a Type, &'a Type),
}

fn std_type<'a>(mut ty: &'a Type, module: &str, name: &str) -> Option<&'a PathSegment> {
    loop {
        match ty {
            Type::Group(group) => ty = &group.elem,
            Type::Paren(paren) => ty = &paren.elem,
            _ => break,
        }
    }

    let Type::Path(ty) = ty else { return None };
    let mut segments = ty.path.segments.iter();
    let last = segments.next_back()?;
    if ty.qself.is_some() || last.ident.unraw() != name {
        return None;
    }

    match (segments.next(), segments.next(), segments.next()) {
        (None, None, None) if ty.path.leading_colon.is_none() => Some(last),
        (Some(root), Some(middle), None) => {
            let krate = root.ident.unraw();
            let other = if module == "option" { "core" } else { "alloc" };

            ((krate == "std" || krate == other)
                && root.arguments.is_none()
                && middle.ident.unraw() == module
                && middle.arguments.is_none())
            .then_some(last)
        }
        _ => None,
    }
}

pub fn item<'a>(ty: &'a Type, module: &str, name: &str) -> Option<&'a Type> {
    let PathArguments::AngleBracketed(args) = &std_type(ty, module, name)?.arguments else {
        return None;
    };
    let Some(GenericArgument::Type(item)) = args.args.first() else {
        return None;
    };

    (args.args.len() == 1).then_some(item)
}

pub fn conversion<'a>(ty: &'a Type, wire: &'a Type) -> Conversion<'a> {
    if let (Some(ty), Some(wire)) = (item(ty, "option", "Option"), item(wire, "option", "Option")) {
        return Conversion::Option(ty, wire);
    }

    if let (Some(ty), Some(wire)) = (item(ty, "vec", "Vec"), item(wire, "vec", "Vec")) {
        return Conversion::Vec(ty, wire);
    }

    Conversion::Value
}

/// Look through `Box`, `Arc` and `Rc` too. They can print the secret inside.
pub fn converted<'a>(ty: &'a Type, wire: &'a Type) -> &'a Type {
    match conversion(ty, wire) {
        Conversion::Value => {
            let mut boxes = [("boxed", "Box"), ("sync", "Arc"), ("rc", "Rc")].iter();
            let inside = boxes.find_map(|(module, name)| item(borrowed_from(ty), module, name));
            inside.map_or(ty, |ty| converted(ty, wire))
        }
        Conversion::Option(ty, wire) | Conversion::Vec(ty, wire) => converted(ty, wire),
    }
}

/// For a field like `[Key; 2]`, so the first key gets wiped if reading the second fails.
pub fn pieces(ty: &Type, pakke: &TokenStream) -> Option<TokenStream> {
    let mut is_own = false;
    let pieces = spell(ty, pakke, &mut is_own)?;
    is_own.then_some(pieces)
}

fn spell(ty: &Type, pakke: &TokenStream, is_own: &mut bool) -> Option<TokenStream> {
    let mut piece = |ty: &Type| {
        spell(ty, pakke, is_own).unwrap_or_else(|| {
            *is_own |= !is_primitive(ty);
            quote!(#pakke::pieces::Whole<#ty>)
        })
    };
    match ty {
        Type::Group(group) => spell(&group.elem, pakke, is_own),
        Type::Paren(paren) => spell(&paren.elem, pakke, is_own),
        Type::Array(array) => {
            let (piece, len) = (piece(&array.elem), &array.len);
            Some(quote!([#piece; #len]))
        }
        Type::Tuple(tuple) if !tuple.elems.is_empty() => {
            let pieces = tuple.elems.iter().map(piece);
            Some(quote!((#(#pieces,)*)))
        }
        _ => {
            if let Some(ty) = item(ty, "vec", "Vec") {
                let piece = piece(ty);
                return Some(quote!(#pakke::pieces::Many<#piece>));
            }
            if let Some(ty) = item(ty, "option", "Option") {
                let piece = piece(ty);
                return Some(quote!(#pakke::pieces::Maybe<#piece>));
            }
            let Some(Type::Slice(slice)) = item(ty, "boxed", "Box") else {
                return None;
            };
            let piece = piece(&slice.elem);
            Some(quote!(#pakke::pieces::Slice<#piece>))
        }
    }
}

pub fn is_primitive(ty: &Type) -> bool {
    const NAMES: [&str; 17] = [
        "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
        "f32", "f64", "bool", "char", "String",
    ];
    match ty {
        Type::Path(path) => path
            .path
            .get_ident()
            .is_some_and(|name| NAMES.iter().any(|known| name == known)),
        _ => false,
    }
}

/// The number of `&` decides which impl rustc tries first, see `FieldPieces`. Drop one and a secret can stay in memory.
pub fn field(ty: &Type, pakke: &TokenStream) -> TokenStream {
    let pieces = GUARDS.then(|| pieces(ty, pakke)).flatten();
    match pieces {
        Some(pieces) => quote_spanned!(ty.span()=> (&&&#pakke::Field::<#ty, #pieces>::NEW)),
        None => quote_spanned!(ty.span()=> (&&#pakke::Field::<#ty>::NEW)),
    }
}

pub fn read(ty: &Type, max: Option<&Expr>, pakke: &TokenStream, source: &Ident) -> TokenStream {
    let field = field(ty, pakke);
    match max {
        Some(max) => {
            quote_spanned!(ty.span()=> #field.pakke_read_max(#source, const { #max }))
        }
        None if GUARDS => quote_spanned!(ty.span()=> #field.pakke_read(#source)),
        // The `<` makes the error for a reference start at the field, without it rustc marks the whole derive.
        None => quote_spanned!(ty.span()=> <#pakke::Field<#ty>>::pakke_get(#source)),
    }
}

pub fn put(
    ty: &Type,
    max: Option<&Expr>,
    value: &TokenStream,
    pakke: &TokenStream,
    sink: &Ident,
) -> TokenStream {
    match max {
        Some(max) => {
            quote_spanned!(ty.span()=> #pakke::put_max::<#ty, _>(#value, #sink, const { #max }))
        }
        None => quote!(<#ty as #pakke::Encode>::put_in(#value, #sink)),
    }
}

pub fn limit(max: Option<&Expr>) -> TokenStream {
    match max {
        Some(max) => quote!(::core::option::Option::Some(const { #max })),
        None => quote!(::core::option::Option::None),
    }
}

pub fn keep(
    wire: &Type,
    converted: TokenStream,
    pakke: &TokenStream,
    binding: &Ident,
    sink: &Ident,
) -> (TokenStream, TokenStream) {
    let guard = GUARDS.then(|| {
        quote! {
            #[allow(unused_imports)]
            use #pakke::Fallback as _;
            let #binding = #pakke::Guard::new(&mut #binding, #pakke::Encode::wipe, #pakke::Sink::is_secret(#sink)).protect();
        }
    });
    let setup = quote! {
        #[allow(unused_mut)]
        let mut #binding: #wire = #converted;
        #guard
    };
    match GUARDS {
        true => (setup, quote!(&*#binding)),
        false => (setup, quote!(&#binding)),
    }
}

pub fn check_open(ty: &Type, at: &str, pakke: &TokenStream) -> TokenStream {
    let msg = format!(
        "{at} is a secret here and its `as` would send it in the open. Leave the `as` out, a secret has its own `Pak`. On a type of your own it can also be `as = Zeroizing<String>`"
    );
    quote_spanned!(ty.span()=> {
        #[allow(unused_imports)]
        use #pakke::{Open as _, check_open as __pakke_check};
        __pakke_check(#pakke::Hides::<#ty>::HIDES, #msg)
    })
}

pub fn check(
    check: &Path,
    ty: &Type,
    value: TokenStream,
    row: &Ident,
    pakke: &TokenStream,
) -> TokenStream {
    let checked = match check.get_ident() {
        Some(method) => quote_spanned!(check.span()=> #row.#method()),
        None => quote_spanned!(check.span()=> #check(#row)),
    };
    let checked = quote_spanned!(check.span()=> |#row: &#ty| #checked);
    quote_spanned!(check.span()=> #pakke::convert::check(#value, #checked))
}

/// Somebody's error can have the secret in it.
pub fn hide(result: TokenStream, ty: &Type, pakke: &TokenStream) -> TokenStream {
    match GUARDS && !prints(ty) {
        true => quote!(#result.map_err(#pakke::redact::<#ty>)),
        false => result,
    }
}

pub fn most(ty: &Type, max: Option<&Expr>, pakke: &TokenStream) -> TokenStream {
    match max {
        Some(max) => {
            quote!(#pakke::Most::within::<#ty>(#max))
        }
        None => quote!(#pakke::Most::of::<#ty>()),
    }
}

pub fn most_as(ty: &Type, wire: &Type, max: Option<&Expr>, pakke: &TokenStream) -> TokenStream {
    match conversion(ty, wire) {
        Conversion::Value => {
            let (most, size) = (most(wire, max, pakke), size(ty, pakke));
            quote!(#most.with_memory(#pakke::convert::kept::<#wire>(#size)))
        }
        Conversion::Option(inner, target) => {
            let most = most_as(inner, target, max, pakke);
            quote!(#most.optional())
        }
        Conversion::Vec(inner, target) => {
            let (item, size) = (most_as(inner, target, None, pakke), size(inner, pakke));
            let max = match max {
                Some(max) => quote!(#max),
                None => quote!(::core::primitive::usize::MAX),
            };
            quote!(#pakke::Most::sent_list::<#target>(#item, #max, #size))
        }
    }
}

pub fn size(ty: &Type, pakke: &TokenStream) -> TokenStream {
    let Type::Reference(_) = ty else {
        return quote!(#pakke::opaque_size::<#ty>());
    };

    let owned = borrowed_from(ty);
    quote!({
        #[allow(unused_imports)]
        use #pakke::convert::Unsized as _;
        #pakke::convert::Owned::<#owned>::SIZE
    })
}

pub fn encode(
    ty: &Type,
    wire: &Type,
    value: TokenStream,
    pakke: &TokenStream,
    binding: &Ident,
    sink: &Ident,
) -> TokenStream {
    let span = ty.span();
    match conversion(ty, wire) {
        Conversion::Value => {
            let size = size(ty, pakke);
            quote_spanned!(span=> {
                #[allow(unused_imports)]
                use #pakke::convert::{Borrowed as _, Cloned as _};
                #pakke::Sink::charge(#sink, const { #pakke::convert::kept::<#wire>(#size) });
                #pakke::Sink::foreign(#sink, || #pakke::convert::SendAs::<#ty, #wire>::new(#value).send())
            })
        }
        Conversion::Option(inner, target) => {
            let item = encode(inner, target, quote!(#binding), pakke, binding, sink);
            quote!((#value).as_ref().map(|#binding| #item).transpose())
        }
        Conversion::Vec(inner, target) => {
            let item = encode(inner, target, quote!(#binding), pakke, binding, sink);
            let size = size(inner, pakke);
            quote!(#pakke::convert::send_vec::<#inner, #target, _>(#sink, #value, const { #size }, |#sink, #binding| #item))
        }
    }
}

pub fn decode(
    ty: &Type,
    wire: &Type,
    value: TokenStream,
    pakke: &TokenStream,
    binding: &Ident,
    source: &Ident,
) -> TokenStream {
    let span = ty.span();
    match conversion(ty, wire) {
        Conversion::Value => quote_spanned!(span=> {
            #[allow(unused_imports)]
            use #pakke::convert::Cloned as _;
            #pakke::convert::charge::<#ty, #wire, _>(#source, #value).and_then(|#binding| {
                #pakke::Source::foreign(#source, || #pakke::convert::SendAs::<#ty, #wire>::read(#binding))
            })
        }),
        Conversion::Option(inner, target) => {
            let item = decode(inner, target, quote!(#binding), pakke, binding, source);
            quote!((#value).map(|#binding| #item).transpose())
        }
        Conversion::Vec(inner, target) => {
            let item = decode(inner, target, quote!(#binding), pakke, binding, source);
            quote!(#pakke::convert::read_vec::<#inner, #target, _>(
                #source, #value,
                |#binding, #source| {
                    #[allow(unused_imports)]
                    use #pakke::Fallback as _;
                    ::core::mem::drop(#pakke::Guard::new(#binding, |_, _| {}, #source).protect());
                },
                |#source, #binding| #item,
            ))
        }
    }
}
