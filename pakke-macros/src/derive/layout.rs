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
    let of = unseen(generics, body, limits).into_iter();
    let of = of.map(|param| match param {
        GenericParam::Const(param) => param.ident.to_token_stream(),
        GenericParam::Type(TypeParam { ident, .. }) => quote!(#pakke::marker::<#ident>()),
        GenericParam::Lifetime(_) => TokenStream::new(),
    });
    let of = quote!(&[#(&#of),*]);
    match body {
        Body::Struct(shape) => {
            let fields = described(shape);
            quote! {
                #wire.record("struct", #type_name, #of);
                #fields
            }
        }
        Body::Enum(variants) if body.fieldless() => {
            let names = variants.iter().map(|shape| shape.name.unraw().to_string());
            quote!(#wire.unit_variants(#type_name, #of, &[#(#names),*]);)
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
                #wire.record("enum", #type_name, #of);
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

pub fn most(
    name: &Ident,
    body: &Body,
    hidden: bool,
    tag: &Ident,
    pakke: &TokenStream,
) -> TokenStream {
    let most = |shape: &Shape| {
        let names = shape.active().map(|field| body.at(name, shape, field));
        let fields = shape.active().map(|field| {
            let (ty, wire, max) = (&field.ty, field.wire(), field.max_len.as_ref());
            if whole::holds_itself(wire, name) {
                return quote!(#pakke::Most::UNLIMITED);
            }
            let most = match field.send_as {
                Some(_) => convert::most_as(ty, wire, max, pakke),
                None => convert::most(ty, max, pakke),
            };
            match field.secret() {
                true => quote!(#most.secret(<#ty as #pakke::Encode>::SECRET || #pakke::has_marks::<#ty>())),
                false => most,
            }
        });
        // With &[...] rustc evaluates MOST even when nobody asked, and types that hold each other are a cycle.
        quote!({
            let #tag = [#(#fields.named(#names)),*];
            #pakke::Most::fields(&#tag)
        })
    };
    let most = match body {
        Body::Struct(shape) => most(shape),
        Body::Enum(variants) if body.fieldless() => {
            let count = Literal::usize_unsuffixed(variants.len());
            quote!(#pakke::Most::NOTHING.tagged(#count))
        }
        Body::Enum(variants) => {
            let variants = variants.iter().map(most);
            quote!({
                let #tag = [#(#variants),*];
                #pakke::Most::variants(&#tag)
            })
        }
    };
    match hidden {
        true => quote!(#most.secret(false)),
        false => most,
    }
}

pub struct Memory {
    pub inline: TokenStream,
    pub stack: TokenStream,
    pub borrows: TokenStream,
    pub align: Option<TokenStream>,
}

pub fn memory(body: &Body, generics: &Generics, pakke: &TokenStream) -> Memory {
    let sizes = body.shapes().iter().map(|shape| {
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
    });
    // The extra empty variant makes `aggregate_size` add a byte for the index, also when there's only one variant.
    let index = match body {
        Body::Enum(variants) if variants.len() == 1 => quote!(&[],),
        Body::Enum(_) | Body::Struct(_) => TokenStream::new(),
    };
    let inline = quote!(#pakke::aggregate_size::<Self>(
        <Self as #pakke::Encode>::BORROWS,
        <Self as #pakke::Encode>::ALIGN,
        &[#index #(#sizes),*]
    ));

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
    let hides = generics.lifetimes().next().is_some()
        || generics.type_params().next().is_some()
        || body.active().any(|field| Borrows::of(&field.ty).any());
    let align = hides.then(|| {
        let fields = body.active().map(Member::wire);
        quote! {
            const ALIGN: ::core::primitive::usize = #pakke::alignment::<Self>(
                <Self as #pakke::Encode>::BORROWS,
                &[#(<#fields as #pakke::Encode>::ALIGN),*],
            );
        }
    });

    let stacks = body.shapes().iter().map(|shape| {
        let fields = shape.active().map(|field| {
            let ty = field.wire();
            match field.send_as {
                Some(_) => quote!(<#ty as #pakke::Encode>::STACK.saturating_add(1)),
                None => quote!(<#ty as #pakke::Encode>::STACK),
            }
        });
        quote!(&[#(#fields),*])
    });
    let converted: Vec<_> = body
        .fields()
        .filter_map(|field| {
            let wire = field.send_as.as_ref()?;
            Some(quote!(.saturating_add(<#wire as #pakke::Encode>::INLINE)))
        })
        .collect();
    // With opt-level "z" a conversion that calls decode again leaves a few more copies on the stack, so count half extra.
    let copies = (!converted.is_empty()).then(|| quote!(/ 2 * 3));
    let table = body
        .is_enum()
        .then(|| quote!(.saturating_add(#pakke::TABLE_STACK)));
    let own = quote!(<Self as #pakke::Encode>::INLINE #(#converted)* #table #copies);
    let stack = quote!(#pakke::stack_size(#own, &[#(#stacks),*]));

    Memory {
        inline,
        stack,
        borrows,
        align,
    }
}
