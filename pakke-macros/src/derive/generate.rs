use super::{
    Member, Shape,
    bounds::add_bounds,
    convert,
    parse::{check_variant, is_packed, options},
};
use crate::{names, path};
use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
};
use syn::{Data, DeriveInput, Ident, ext::IdentExt, parse_quote, spanned::Spanned};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let options = options(&input.attrs)?;
    let pakke = path::pakke(options.krate)?;
    let name = &input.ident;
    let mut generics = input.generics.clone();

    let mut reserved = HashSet::new();
    let tokens = input.to_token_stream();
    let macro_syntax = names::collect(tokens.clone(), &mut reserved);

    // We can't see which names a macro will expand to, so we add a hash to avoid collisions.
    let suffix = macro_syntax.then(|| {
        let mut hash = DefaultHasher::new();
        tokens.to_string().hash(&mut hash);
        format!("_{:016x}", hash.finish())
    });
    let suffix = suffix.unwrap_or_default();
    let writer = names::binding(&mut reserved, &format!("__pakke_writer{suffix}"));
    let reader = names::binding(&mut reserved, &format!("__pakke_reader{suffix}"));
    let tag = names::binding(&mut reserved, &format!("__pakke_tag{suffix}"));
    let columns = names::binding(&mut reserved, &format!("__pakke_columns{suffix}"));
    let in_columns = names::binding(
        &mut reserved,
        &format!("__PAKKE_COLUMNS{}", suffix.to_uppercase()),
    );
    let wire = &writer;

    let bounded = options.bound.is_some();

    if let Some(bound) = options.bound {
        generics.make_where_clause().predicates.extend(bound);
    }

    let mut shapes = Vec::new();
    let variants = match input.data {
        Data::Struct(structure) => {
            shapes.push(Shape::parse(structure.fields)?);
            None
        }
        Data::Enum(enumeration) => {
            let variants = enumeration
                .variants
                .into_iter()
                .map(|variant| {
                    check_variant(&variant)?;
                    shapes.push(Shape::parse(variant.fields)?);
                    Ok(variant.ident)
                })
                .collect::<syn::Result<Vec<_>>>()?;

            Some(variants)
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "Pak supports structs and enums",
            ));
        }
    };

    if !bounded {
        add_bounds(&mut generics, name, &shapes, &pakke);
    }

    let checked = |result: TokenStream, field: &Member| {
        let name = field.label();
        quote!(#pakke::field(#result, ::core::any::type_name::<Self>(), #name)?)
    };

    let encoded = |field: &Member, value: TokenStream, output: Option<&Ident>| {
        if let Some(wire) = &field.send_as {
            let converted = convert::encode(&field.ty, wire, value, &pakke, &tag, output);
            quote!(&#converted)
        } else {
            value
        }
    };
    let decoded = |field: &Member, result: TokenStream| {
        let result = if let Some(wire) = &field.send_as {
            let converted = convert::decode(&field.ty, wire, quote!(#tag), &pakke, &tag, &reader);
            quote!(#result.and_then(|#tag: #wire| #converted))
        } else {
            result
        };
        checked(result, field)
    };

    let write = |field: &Member, value: TokenStream, row: bool| {
        let ty = field.wire();
        let value = encoded(field, value, Some(&writer));
        let arg = if field.send_as.is_some() {
            quote!(#tag)
        } else {
            value.clone()
        };

        let mut limit = None;
        let result = if row {
            limit = field.max_len.as_ref().map(|max| {
                let check =
                    quote_spanned!(ty.span()=> #pakke::check_max::<#ty>(#arg, const { #max }));
                let call = checked(check, field);
                quote!(#call;)
            });
            quote!(#writer.write_field::<#ty, #in_columns>(#arg, #columns))
        } else if let Some(max) = &field.max_len {
            quote_spanned!(ty.span()=> #pakke::write_max::<#ty>(#writer, #arg, const { #max }))
        } else {
            quote!(#pakke::Writer::write(#writer, #arg))
        };

        let call = checked(result, field);
        if field.send_as.is_some() {
            quote!({ let #tag = #value; #limit #call; })
        } else {
            quote!(#limit #call;)
        }
    };
    let read = |field: &Member| {
        let ty = field.wire();
        let result = match &field.max_len {
            Some(max) => {
                quote_spanned!(ty.span()=> #pakke::read_max::<#ty>(#reader, const { #max }))
            }
            None => quote!(#pakke::Reader::read(#reader)),
        };
        decoded(field, result)
    };

    let type_name = name.unraw().to_string();
    let fields = |shape: &Shape| {
        let fields = shape
            .members
            .iter()
            .filter(|field| !field.skip)
            .map(|field| {
                let ty = field.wire();
                let name = field.label();
                let limit = match &field.max_len {
                    Some(max) => quote!(::core::option::Option::Some(const { #max })),
                    None => quote!(::core::option::Option::None),
                };

                quote!(#wire.field::<#ty>(#name, #limit);)
            });

        quote!(#(#fields)*)
    };
    let fieldless = shapes.iter().all(|shape| shape.members.is_empty());
    let wire_shape = match &variants {
        None => {
            let fields = fields(&shapes[0]);
            quote! {
                #wire.record("struct", #type_name);
                #fields
            }
        }
        Some(variants) if fieldless => {
            let names = variants.iter().map(|variant| variant.unraw().to_string());
            quote!(#wire.unit_variants(#type_name, &[#(#names),*]);)
        }
        Some(variants) => {
            let variants = variants.iter().zip(&shapes).map(|(variant, shape)| {
                let variant = variant.unraw().to_string();
                let fields = fields(shape);
                quote! {
                    #wire.variant(#variant);
                    #fields
                    #wire.end_variant();
                }
            });
            quote! {
                #wire.record("enum", #type_name);
                #(#variants)*
            }
        }
    };

    let sizes = shapes.iter().map(|shape| {
        let fields = shape.members.iter().map(|field| {
            let ty = &field.ty;
            if field.skip || field.send_as.is_some() {
                quote!(#pakke::opaque_size::<#ty>())
            } else {
                quote!(<#ty as #pakke::Pak>::INLINE)
            }
        });
        quote!(&[#(#fields),*])
    });
    let inline = quote!(#pakke::aggregate_size::<Self>(&[#(#sizes),*]));

    let mut extra = TokenStream::new();
    let (encode, decode) = match variants {
        None => {
            let shape = &shapes[0];
            let packed = is_packed(&input.attrs)?;
            let active: Vec<_> = shape.members.iter().filter(|field| !field.skip).collect();

            if packed && !generics.params.is_empty() {
                for field in &active {
                    let ty = &field.ty;
                    generics
                        .make_where_clause()
                        .predicates
                        .push(parse_quote!(#ty: ::core::marker::Copy));
                }
            }

            if packed
                && let Some(field) = active
                    .iter()
                    .find(|field| field.max_len.is_some() && field.send_as.is_none())
            {
                return Err(syn::Error::new_spanned(
                    &field.ty,
                    "packed structs send Copy fields, there's no length for max_len to check",
                ));
            }

            if !packed && !active.is_empty() {
                let layout = if active.len() == shape.members.len() {
                    quote!(#pakke::Layout::structure::<Self>)
                } else {
                    quote!(#pakke::Layout::fields)
                };
                let layouts = active.iter().map(|field| {
                    let ty = field.wire();
                    quote!(<#ty as #pakke::Pak>::ROW)
                });
                let surveys = active.iter().map(|field| {
                    let name = &field.name;
                    let ty = field.wire();
                    let value = encoded(field, quote!(&self.#name), None);
                    quote!(<#ty as #pakke::Pak>::survey_row(#value, #columns);)
                });

                let writes = active.iter().map(|field| {
                    let member = &field.name;
                    write(field, quote!(&self.#member), true)
                });
                let restored = shape.restore(quote!(Self), |_, field| {
                    let ty = field.wire();
                    let result = match &field.max_len {
                        Some(max) => {
                            quote_spanned!(ty.span()=> #pakke::read_max_field::<#ty, #in_columns>(#reader, #columns, const { #max }))
                        }
                        None => quote!(#reader.read_field::<#ty, #in_columns>(#columns)),
                    };
                    decoded(field, result)
                });

                extra = quote! {
                    const ROW: #pakke::Layout = #layout(&[#(#layouts),*]);

                    #[inline(always)]
                    fn survey_row(&self, #columns: &mut #pakke::Survey<'_>) {
                        #(#surveys)*
                    }

                    #[inline(always)]
                    fn encode_row<const #in_columns: ::core::primitive::bool>(
                        &self,
                        #writer: &mut #pakke::Writer,
                        #columns: &mut #pakke::Pack<'_>,
                    ) -> ::core::result::Result<(), #pakke::PakError> {
                        #(#writes)*
                        ::core::result::Result::Ok(())
                    }

                    #[inline(always)]
                    fn decode_row<const #in_columns: ::core::primitive::bool>(
                        #reader: &mut #pakke::Reader<'_>,
                        #columns: &mut #pakke::Unpack<'_>,
                    ) -> ::core::result::Result<Self, #pakke::PakError> {
                        ::core::result::Result::Ok(#restored)
                    }
                };

                (
                    quote!(#pakke::Pak::encode_row::<false>(self, #writer, &mut ::core::default::Default::default())),
                    quote!(<Self as #pakke::Pak>::decode_row::<false>(#reader, &mut ::core::default::Default::default())),
                )
            } else {
                let writes = active.iter().map(|field| {
                    let member = &field.name;

                    if field.send_as.is_some() {
                        return write(field, quote!(&#pakke::convert::copy(self.#member)), false);
                    }

                    let result = quote_spanned!(field.ty.span()=> #pakke::write_packed(#writer, self.#member));
                    let call = checked(result, field);
                    quote!(#call;)
                });
                let restored = shape.restore(quote!(Self), |_, field| read(field));

                (
                    quote! {
                        #(#writes)*
                        ::core::result::Result::Ok(())
                    },
                    quote!(::core::result::Result::Ok(#restored)),
                )
            }
        }
        Some(variants) if variants.is_empty() => (
            quote!(match *self {}),
            quote!(::core::result::Result::Err(#pakke::PakError::empty_enum::<Self>())),
        ),
        Some(variants) => {
            let field_count = shapes
                .iter()
                .map(|shape| shape.members.len())
                .max()
                .unwrap_or(0);
            let bindings: Vec<Ident> = (1..=field_count)
                .map(|index| names::binding(&mut reserved, &format!("__pakke_field_{index}")))
                .collect();
            let mut writes = Vec::new();
            let mut reads = Vec::new();

            for (index, (variant, shape)) in variants.iter().zip(&shapes).enumerate() {
                let index = Literal::usize_unsuffixed(index);
                let pattern = shape
                    .members
                    .iter()
                    .zip(&bindings)
                    .map(|(field, binding)| match field.skip {
                        true => quote!(_),
                        false => quote!(#binding),
                    })
                    .collect();
                let pattern = shape.construct(quote!(Self::#variant), pattern);
                let fields = shape
                    .members
                    .iter()
                    .zip(&bindings)
                    .filter(|(field, _)| !field.skip)
                    .map(|(field, binding)| write(field, quote!(#binding), false));

                if fieldless {
                    writes.push(quote!(#pattern => #index,));
                } else {
                    writes.push(quote! {
                        #pattern => {
                            #pakke::Writer::length(#writer, #index);
                            #(#fields)*
                        }
                    });
                }

                let restored = shape.restore(quote!(Self::#variant), |_, field| read(field));
                reads.push(quote!(#index => ::core::result::Result::Ok(#restored)));
            }

            let write_tag = if fieldless {
                if variants.len() > 1 {
                    let width = (variants.len() - 1).ilog2() + 1;
                    extra = quote! {
                        const ROW: #pakke::Layout = #pakke::Layout::BITS;

                        #[inline]
                        fn survey_row(&self, #columns: &mut #pakke::Survey<'_>) {
                            #columns.bits(#width);
                        }

                        #[inline]
                        fn encode_row<const #in_columns: ::core::primitive::bool>(
                            &self,
                            #writer: &mut #pakke::Writer,
                            #columns: &mut #pakke::Pack<'_>,
                        ) -> ::core::result::Result<(), #pakke::PakError> {
                            #columns.bits(#writer, match self { #(#writes)* }, #width);
                            ::core::result::Result::Ok(())
                        }

                        #[inline]
                        fn decode_row<const #in_columns: ::core::primitive::bool>(
                            _: &mut #pakke::Reader<'_>,
                            #columns: &mut #pakke::Unpack<'_>,
                        ) -> ::core::result::Result<Self, #pakke::PakError> {
                            match #columns.bits(#width)? as ::core::primitive::usize {
                                #(#reads,)*
                                #tag => ::core::result::Result::Err(#pakke::PakError::variant::<Self>(#tag)),
                            }
                        }
                    };
                }
                quote!(#pakke::Writer::length(#writer, match self { #(#writes)* });)
            } else {
                quote! {
                    #[allow(unused_imports)]
                    use ::core::mem::{#(drop as #bindings),*};

                    match self { #(#writes)* }
                }
            };

            (
                quote! {
                    #write_tag
                    ::core::result::Result::Ok(())
                },
                quote! {
                    match #pakke::field(
                        #pakke::Reader::length(#reader), ::core::any::type_name::<Self>(), "tag"
                    )? {
                        #(#reads,)*
                        #tag => ::core::result::Result::Err(#pakke::PakError::variant::<Self>(#tag)),
                    }
                },
            )
        }
    };

    let (implementation, arguments, bounds) = generics.split_for_impl();
    // A const in the caller's scope can turn a parameter into a pattern. We shadow it unless the bounds contain macros.
    let opaque_bounds =
        macro_syntax && names::collect(quote!(#implementation #bounds), &mut HashSet::new());
    let parameter_imports = (!opaque_bounds).then(|| {
        quote! {
            #[allow(unused_imports)]
            use ::core::mem::{drop as #writer, drop as #reader, drop as #tag, drop as #columns};
        }
    });

    Ok(quote! {
        const _: () = {
            #parameter_imports

            impl #implementation #pakke::Pak for #name #arguments #bounds {
                const INLINE: ::core::primitive::usize = #inline;

                #extra

                fn wire_shape(#wire: &mut impl #pakke::Shape) {
                    #wire_shape
                }

                #[inline]
                fn encode_data(
                    &self,
                    #writer: &mut #pakke::Writer,
                ) -> ::core::result::Result<(), #pakke::PakError> {
                    #encode
                }

                #[inline]
                fn decode_data(
                    #reader: &mut #pakke::Reader<'_>,
                ) -> ::core::result::Result<Self, #pakke::PakError> {
                    #decode
                }
            }
        };
    })
}
