use super::Body;
use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::{Attribute, Generics, Ident, Member, Path, spanned::Spanned};

pub fn conversions(
    name: &Ident,
    generics: &Generics,
    attrs: &[Attribute],
    remote: &Path,
    body: &Body,
    pakke: &TokenStream,
) -> syn::Result<TokenStream> {
    if let Some(param) = generics.params.first() {
        return Err(syn::Error::new_spanned(
            param,
            "pak(remote = Type) is for one type, so this one can't have parameters",
        ));
    }

    let may_grow = attrs
        .iter()
        .any(|attribute| attribute.path().is_ident("non_exhaustive"));
    if may_grow && !body.is_enum() {
        return Err(syn::Error::new_spanned(
            remote,
            "nobody else can make a struct that's #[non_exhaustive], so convert this one yourself with pak(as = Type)",
        ));
    }

    // `Thing<u8> { .. }` isn't a valid pattern, so that goes through the alias. A plain one keeps its name in errors.
    let is_plain = remote
        .segments
        .iter()
        .all(|segment| segment.arguments.is_none());
    let alias = quote!(__PakkeRemote);
    let theirs = if is_plain {
        quote!(#remote)
    } else {
        alias.clone()
    };
    let shapes = body.shapes();
    let arms = |from: &TokenStream, to: &TokenStream, clone: bool| {
        let arms = shapes.iter().map(|shape| {
            let ident = &shape.name;
            let span = ident.span();
            let variant = body.is_enum().then(|| quote!(::#ident));
            let fields = shape.members.iter().enumerate().map(|(index, member)| {
                let (name, span) = (&member.name, member.ty.span());
                let binding = format_ident!("__pakke_{index}", span = span);
                let value = match clone {
                    true => quote_spanned!(span=> #pakke::convert::Cloning::cloned(#binding)),
                    false => quote_spanned!(span=> #binding),
                };
                (quote!(#name: #binding), quote!(#name: #value))
            });
            let (fields, values): (Vec<_>, Vec<_>) = fields.unzip();
            quote_spanned!(span=> #from #variant { #(#fields),* } => #to #variant { #(#values),* },)
        });
        quote!(#(#arms)*)
    };

    let span = remote.span();
    let ours = quote!(#name);
    let (into, back) = (arms(&theirs, &ours, false), arms(&ours, &theirs, false));
    let copy = arms(&theirs, &ours, true);
    // A `match` without arms only compiles on the empty enum itself, on a reference to it rustc wants an arm.
    let value = |is_borrowed: bool| match (shapes.is_empty(), is_borrowed) {
        (true, true) => quote_spanned!(span=> *value),
        (true, false) => quote_spanned!(span=> *&value),
        (false, _) => quote_spanned!(span=> value),
    };
    // With a field that isn't Clone the bound is always false, and rustc only accepts that because of the `for`.
    let types = body.fields().map(|member| &member.ty);
    let bounds = quote!(where #(for<'__pakke> #types: #pakke::convert::Cloning<'__pakke>),*);

    let from = |given: TokenStream,
                arms: &TokenStream,
                bounds: &TokenStream,
                value: TokenStream| match may_grow {
        true => {
            let message =
                format!("this value isn't in {name}, so {name} needs a new variant for it");
            quote! {
                impl ::core::convert::TryFrom<#given> for #name #bounds {
                    type Error = #pakke::PakError;

                    fn try_from(value: #given) -> ::core::result::Result<Self, #pakke::PakError> {
                        #[allow(unreachable_patterns)]
                        let value = match #value {
                            #arms
                            _ => return ::core::result::Result::Err(#pakke::PakError::new(#message)),
                        };
                        ::core::result::Result::Ok(value)
                    }
                }
            }
        }
        false => quote! {
            impl ::core::convert::From<#given> for #name #bounds {
                fn from(value: #given) -> Self {
                    match #value { #arms }
                }
            }
        },
    };
    let owned = from(quote!(#alias), &into, &TokenStream::new(), value(false));
    let borrowed = from(quote!(&#alias), &copy, &bounds, value(true));
    let value = value(false);

    // The braces also work for an alias of a `Key(..)`, only clippy doesn't like the numbers in there.
    let has_numbers = body
        .fields()
        .any(|member| matches!(member.name, Member::Unnamed(_)));
    let numbers = has_numbers.then(|| quote!(#[allow(clippy::init_numbered_fields)]));

    Ok(quote! {
        #numbers
        const _: () = {
            type __PakkeRemote = #remote;

            #owned
            #borrowed

            impl ::core::convert::From<#name> for #alias {
                fn from(value: #name) -> Self {
                    match #value { #back }
                }
            }
        };
    })
}
