use super::{
    Body, Member, Options, Shape,
    bounds::{Borrows, unseen},
    convert, whole,
};
use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote};
use syn::{GenericParam, Generics, Ident, TypeParam, ext::IdentExt};

pub fn wire_shape(
    name: &Ident,
    body: &Body,
    generics: &Generics,
    options: &Options,
    wire: &Ident,
    pakke: &TokenStream,
) -> TokenStream {
    let type_name = name.unraw().to_string();
    let described = |shape: &Shape| {
        let fields = shape.active().map(|field| {
            let ty = field.wire();
            let name = field.label();
            let limit = convert::limit(field.max_len.as_ref());

            if field.secret() {
                quote! {
                    if const { #pakke::has_marks::<#ty>() } {
                        #wire.field::<#ty>(#name, #limit);
                    } else {
                        #wire.field::<#pakke::Secret<#ty>>(#name, #limit);
                    }
                }
            } else {
                quote!(#wire.field::<#ty>(#name, #limit);)
            }
        });

        quote!(#(#fields)*)
    };
    let limits = options.max_len.iter().chain(&options.max_items);
    let markers = unseen(generics, body, limits).into_iter();
    let markers = markers.map(|param| match param {
        GenericParam::Const(param) => param.ident.to_token_stream(),
        GenericParam::Type(TypeParam { ident, .. }) => quote!(#pakke::marker::<#ident>()),
        GenericParam::Lifetime(_) => TokenStream::new(),
    });
    let markers = quote!(&[#(&#markers),*]);
    match body {
        Body::Struct(shape) => {
            let fields = described(shape);
            quote! {
                #wire.record("struct", #type_name, #markers);
                #fields
            }
        }
        Body::Enum(variants) if body.fieldless() => {
            let names = variants.iter().map(|shape| shape.name.unraw().to_string());
            quote!(#wire.unit_variants(#type_name, #markers, &[#(#names),*]);)
        }
        Body::Enum(variants) => {
            let variants = variants.iter().map(|shape| {
                let variant = shape.name.unraw().to_string();
                let fields = described(shape);
                quote! {
                    #wire.variant(#variant);
                    #fields
                    #wire.end_variant();
                }
            });
            quote! {
                #wire.record("enum", #type_name, #markers);
                #(#variants)*
            }
        }
    }
}

pub fn old_names(body: &Body, options: &Options, pakke: &TokenStream) -> Option<TokenStream> {
    let whole = quote!(#pakke::Defaults::WHOLE.0, #pakke::Defaults::WHOLE.1);
    let mut was: Vec<_> = options
        .was
        .iter()
        .map(|name| quote!((#whole, #name)))
        .collect();
    for (variant, shape) in body.shapes().iter().enumerate() {
        let variant = Literal::usize_unsuffixed(variant);
        was.extend(
            shape
                .was
                .iter()
                .map(|name| quote!((#variant, #pakke::Defaults::VARIANT, #name))),
        );
    }
    for (variant, shape) in body.shapes().iter().enumerate() {
        let variant = Literal::usize_unsuffixed(variant);
        for (index, field) in shape.active().enumerate() {
            let index = Literal::usize_unsuffixed(index);
            was.extend(
                field
                    .was
                    .iter()
                    .map(|name| quote!((#variant, #index, #name))),
            );
        }
    }
    (!was.is_empty()).then(|| {
        quote! {
            const WAS: &'static [(::core::primitive::usize, ::core::primitive::usize, &'static ::core::primitive::str)] = &[#(#was),*];
        }
    })
}

pub fn limits(name: &Ident, body: &Body, hidden: bool, pakke: &TokenStream) -> TokenStream {
    let limits = |shape: &Shape| {
        let field_size = |field: &Member| {
            let (ty, wire, max) = (&field.ty, field.wire(), field.max_len.as_ref());
            if whole::contains_self(wire, name) {
                return quote!(#pakke::Most::UNLIMITED);
            }
            let limits = match field.send_as {
                Some(_) => convert::limits_as(ty, wire, max, pakke),
                None => convert::limits(ty, max, pakke),
            };
            match field.secret() {
                true => {
                    quote!(#limits.secret(<#ty as #pakke::Encode>::SECRET || #pakke::has_marks::<#ty>()))
                }
                false => limits,
            }
        };
        let named = |field: &Member| {
            let size = field_size(field);
            let at = body.at(name, shape, field);
            quote!(#size.named(#at))
        };

        // With &[...], even unused MOST constants can cause a cycle on mutually recursive types.
        let fields: Vec<_> = shape.active().map(named).collect();
        match fields.as_slice() {
            [] => quote!(#pakke::Most::NOTHING),
            [only] => only.clone(),
            _ => quote!(#pakke::Most::fields([#(#fields),*])),
        }
    };
    let limits = match body {
        Body::Struct(shape) => limits(shape),
        Body::Enum(variants) if body.fieldless() => {
            let count = Literal::usize_unsuffixed(variants.len());
            quote!(#pakke::Most::NOTHING.tagged(#count))
        }
        Body::Enum(variants) => {
            let variants = variants.iter().map(limits);
            quote!(#pakke::Most::variants([#(#variants),*]))
        }
    };
    match hidden {
        true => quote!(#limits.secret(false)),
        false => limits,
    }
}

pub struct Memory {
    pub inline: TokenStream,
    pub stack: TokenStream,
    pub borrows: TokenStream,
    pub align: Option<TokenStream>,
}

pub fn memory(body: &Body, generics: &Generics, pakke: &TokenStream) -> Memory {
    let sizes = |shape: &Shape| {
        let fields = shape.members.iter().map(|field| {
            let ty = &field.ty;
            if field.skip {
                convert::size(ty, pakke)
            } else if field.send_as.is_some() {
                let size = convert::size(ty, pakke);
                quote!(#pakke::convert::inline_size(#size))
            } else {
                quote!(<#ty as #pakke::Encode>::INLINE)
            }
        });
        quote!(&[#(#fields),*])
    };
    let inline = match body {
        Body::Struct(shape) => {
            let fields = sizes(shape);
            quote!(#pakke::struct_size::<Self>(#fields))
        }
        Body::Enum(variants) => {
            let count = Literal::usize_unsuffixed(variants.len());
            let fields = variants
                .iter()
                .filter(|shape| !shape.members.is_empty())
                .map(sizes);
            quote!(#pakke::aggregate_size::<Self>(#count, &[#(#fields),*]))
        }
    };

    if body.fieldless() {
        return Memory {
            inline,
            stack: quote!(0),
            borrows: quote!(false),
            align: None,
        };
    }

    let borrows = body.fields().map(|field| {
        let ty = &field.ty;
        if field.skip || field.send_as.is_some() {
            let borrows = Borrows::of(ty).any();
            quote!(#borrows)
        } else {
            quote!(<#ty as #pakke::Encode>::BORROWS)
        }
    });
    let borrows = quote!(false #(|| #borrows)*);
    let may_borrow = generics.lifetimes().next().is_some()
        || generics.type_params().next().is_some()
        || body.active().any(|field| Borrows::of(&field.ty).any());
    let align = may_borrow.then(|| {
        let fields = body.active().map(Member::wire);
        quote! {
            const ALIGN: ::core::primitive::usize = #pakke::alignment::<Self>(
                &[#(<#fields as #pakke::Encode>::ALIGN),*],
            );
        }
    });

    let stacks = body.active().map(|field| {
        let ty = field.wire();
        match field.send_as {
            Some(_) => quote!(<#ty as #pakke::Encode>::STACK.saturating_add(1)),
            None => quote!(<#ty as #pakke::Encode>::STACK),
        }
    });
    let converted: Vec<_> = body
        .fields()
        .filter_map(|field| {
            let wire = field.send_as.as_ref()?;
            Some(quote!(.saturating_add(<#wire as #pakke::Encode>::INLINE)))
        })
        .collect();
    // At opt-level "z" a conversion calling decode again leaves extra copies on the stack, so allow 50% more.
    let copies = (!converted.is_empty()).then(|| quote!(/ 2 * 3));
    let table = body
        .is_enum()
        .then(|| quote!(.saturating_add(#pakke::TABLE_STACK)));
    let own = quote!(<Self as #pakke::Encode>::INLINE #(#converted)* #table #copies);
    let stack = match body {
        Body::Struct(_) => quote!(#pakke::stack_size(#own, &[#(#stacks),*])),
        Body::Enum(variants) => {
            let width = variants
                .iter()
                .map(|shape| shape.active().count())
                .max()
                .unwrap_or(0);
            let width = Literal::usize_unsuffixed(width);
            quote!(#pakke::variant_stack(#own, #width, &[#(#stacks),*]))
        }
    };

    Memory {
        inline,
        stack,
        borrows,
        align,
    }
}
