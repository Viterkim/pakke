use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{
    GenericArgument, Ident, PathArguments, PathSegment, Type, ext::IdentExt, spanned::Spanned,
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

fn item<'a>(ty: &'a Type, module: &str, name: &str) -> Option<&'a Type> {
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

pub fn encode(
    ty: &Type,
    wire: &Type,
    value: TokenStream,
    pakke: &TokenStream,
    binding: &Ident,
    writer: Option<&Ident>,
) -> TokenStream {
    let span = ty.span();
    match conversion(ty, wire) {
        Conversion::Value => quote_spanned!(span=> {
            #[allow(unused_imports)]
            use #pakke::convert::{Borrowed as _, Owned as _};
            #pakke::convert::SendAs::<#ty, #wire>::new(#value).send()
        }),
        Conversion::Option(inner, target) => {
            let item = encode(inner, target, quote!(#binding), pakke, binding, writer);
            quote!((#value).as_ref().map(|#binding| #item))
        }
        Conversion::Vec(inner, target) => {
            let item = encode(inner, target, quote!(#binding), pakke, binding, writer);
            if let Some(writer) = writer {
                quote!(#pakke::convert::send_vec::<#inner, #target>(#writer, #value, |#writer, #binding| #item))
            } else {
                quote!(::core::iter::Iterator::collect::<#wire>(
                    ::core::iter::Iterator::map((#value).iter(), |#binding| #item)
                ))
            }
        }
    }
}

pub fn decode(
    ty: &Type,
    wire: &Type,
    value: TokenStream,
    pakke: &TokenStream,
    binding: &Ident,
    reader: &Ident,
) -> TokenStream {
    let span = ty.span();
    match conversion(ty, wire) {
        Conversion::Value => quote_spanned!(span=> {
            #[allow(unused_imports)]
            use #pakke::convert::Owned as _;
            #pakke::convert::SendAs::<#ty, #wire>::read(#value)
        }),
        Conversion::Option(inner, target) => {
            let item = decode(inner, target, quote!(#binding), pakke, binding, reader);
            quote!((#value).map(|#binding| #item).transpose())
        }
        Conversion::Vec(inner, target) => {
            let item = decode(inner, target, quote!(#binding), pakke, binding, reader);
            quote!(#pakke::convert::read_vec::<#inner, #target>(#reader, #value, |#reader, #binding| #item))
        }
    }
}
