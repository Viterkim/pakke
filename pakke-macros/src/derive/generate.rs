use super::{
    Body, GUARDS, Member, Missing, Shape,
    bounds::{
        Borrows, Direction, ReplaceLifetimes::Static, add_bounds, borrowed_from, is_generic,
        readable, slice_item,
    },
    convert, layout,
    parse::{check_fields, options},
    remote,
    sent::{bytes_of, sent_bytes},
    whole,
};
use crate::{
    names::{self, Names},
    path,
};
use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use std::collections::HashSet;
use syn::{
    Attribute, Data, DeriveInput, Expr, Fields, Meta, Type, ext::IdentExt, parse_quote,
    spanned::Spanned, visit_mut::VisitMut,
};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let mut options = options(&input.attrs)?;
    let pakke = path::pakke(options.krate.take())?;
    if let Some(wire) = options.send_as.take() {
        return whole::expand(input, options, &wire, &pakke);
    }

    let name = &input.ident;
    let mut encode_generics = input.generics.clone();

    let mut names = Names::of(&input);
    let sink = names.binding("__pakke_sink");
    let source = names.binding("__pakke_source");
    let tag = names.binding("__pakke_tag");
    let secret = names.binding("__pakke_secret");
    let walk = names.binding("__pakke_walk");
    let error = names.binding("__pakke_error");
    let place = names.binding("__pakke_place");
    let rows = names.binding("__pakke_rows");
    let row = names.binding("__pakke_row");
    let block = names.binding("__pakke_block");
    let through = names.binding("__PakkeThrough");
    let sent_param = names.binding("__PakkeBytes");
    let with = names.binding("__pakke_with");
    let output = names.binding("__PakkeMade");
    let bytes = names.lifetime("__pakke_bytes");
    let failed = names.lifetime("__pakke_failed");
    let variant_failed = names.lifetime("__pakke_stuck");

    let deprecated = is_deprecated(&input).then(|| quote!(#[allow(deprecated)]));
    let bounded = options.bound.is_some();

    if let Some(bound) = &options.bound {
        encode_generics
            .make_where_clause()
            .predicates
            .extend(bound.iter().cloned());
    }
    let mut generics = encode_generics.clone();

    let body = &Body::parse(input.data, name, options.default.is_some())?;
    let shapes = body.shapes();
    let conversions = if let Some(remote) = &options.remote {
        let impls = remote::conversions(name, &input.generics, &input.attrs, remote, body, &pakke)?;
        Some(quote!(#deprecated #impls))
    } else {
        None
    };

    check_fields(body, name, &options)?;
    let hidden = options.secret;
    if options.default.is_some() && !input.generics.params.is_empty() && !bounded {
        let (_, arguments, _) = input.generics.split_for_impl();
        let bound = parse_quote!(#name #arguments: ::core::default::Default);
        generics.make_where_clause().predicates.push(bound);
    }

    if !bounded {
        add_bounds(
            &mut encode_generics,
            name,
            body,
            hidden,
            Direction::Encode,
            &pakke,
        );
    }

    let sent_only = body.active().any(|field| {
        let borrows = Borrows::of(field.wire());
        let converted = field.send_as.is_some();
        borrows.lifetime
            || (hidden || field.marked || converted) && borrows.any()
            || converted && Borrows::of(&field.ty).lifetime
    });
    if sent_only {
        generics = encode_generics.clone();
    } else if !bounded {
        add_bounds(&mut generics, name, body, hidden, Direction::Decode, &pakke);
    }
    readable(&mut generics, name, body, bounded, &pakke);

    let field_count = shapes
        .iter()
        .map(|shape| shape.members.len())
        .max()
        .unwrap_or(0);
    let bindings: Vec<_> = (1..=field_count)
        .map(|index| names.binding(&format!("__pakke_field_{index}")))
        .collect();
    let guards: Vec<_> = (1..field_count)
        .map(|index| names.binding(&format!("__pakke_guard_{index}")))
        .collect();

    let result = quote!(::core::result::Result);
    let ok_or = |value: TokenStream, otherwise: TokenStream| {
        quote! {
            match #value {
                #result::Ok(#tag) => #tag,
                #result::Err(#error) => #otherwise,
            }
        }
    };
    let error_label = if body.is_enum() {
        &variant_failed
    } else {
        &failed
    };
    let field_error = |field: &Member| {
        let name = field.label();
        quote!(break #error_label (#error, #name))
    };
    let encode_fields = |body: TokenStream| {
        quote! {
            let (#error, #place) = #failed: { #body };
            #result::Err(#pakke::PakError::in_field(#error, ::core::any::type_name::<Self>(), #place))
        }
    };
    let read_or_fail = |value: TokenStream, field: &Member| {
        let name = field.label();
        quote! {
            match #value {
                #result::Ok(#tag) => #tag,
                #result::Err(_) => break #failed #name,
            }
        }
    };
    let decode_fields = |body: TokenStream| {
        quote! {
            let #place = #failed: { #body };
            #result::Err(#pakke::Source::blame(#source, ::core::any::type_name::<Self>(), #place))
        }
    };

    let check_field = |field: &Member, value: TokenStream| {
        let checked = convert::check(field.check.as_ref()?, &field.ty, value, &row, &pakke);
        let wire = field.wire();
        let sent = match field.secret() {
            true => parse_quote!(#pakke::Secret<#wire>),
            false => wire.clone(),
        };
        Some(convert::hide(checked, &sent, &pakke))
    };
    let send = |field: &Member, value: TokenStream, otherwise: TokenStream| {
        let ty = field.wire();
        let checked = check_field(field, value.clone()).map(|check| {
            quote! {
                if let #result::Err(#error) = #pakke::Sink::aside(#sink, || #check) {
                    #otherwise;
                }
            }
        });
        let (setup, arg) = if let Some(wire) = &field.send_as {
            let converted = convert::encode(&field.ty, wire, value, &pakke, &tag, &sink);
            let converted = convert::hide(converted, wire, &pakke);
            let converted = ok_or(converted, otherwise);
            convert::keep(wire, converted, &pakke, &tag, &sink)
        } else {
            (TokenStream::new(), value)
        };
        let setup = match checked {
            Some(checked) => quote!(#checked #setup),
            None => setup,
        };

        let plain = quote!(<#ty as #pakke::Encode>::put_in(#arg, #sink));
        let put = match field.secret() {
            true => quote! {
                if const { #pakke::has_marks::<#ty>() } {
                    #plain
                } else {
                    #pakke::Secret::<#ty>::put(#arg, #sink)
                }
            },
            false => plain,
        };

        (setup, field.limit.wrap(put, &pakke, &sink))
    };
    let write = |field: &Member, value: TokenStream| {
        let failed = field_error(field);
        let (setup, put) = send(field, value, failed.clone());
        quote!({
            #setup
            if let #result::Err(#error) = #put {
                #failed;
            }
        })
    };
    let field_list = GUARDS.then(|| quote!(FieldList as _, FieldPieces as _, Fallback as _,));
    let protect = |field: &Member, value: TokenStream, mode: TokenStream| {
        let mode = if field.marked || hidden {
            quote!(true)
        } else {
            mode
        };
        let wipe = if field.send_as.is_some() {
            quote!(|_, _| {})
        } else {
            quote!(#pakke::Encode::wipe)
        };
        quote!(#pakke::Guard::new(#value, #wipe, #mode).protect())
    };
    let field_checks = |shape: &Shape| {
        let fields = shape
            .active()
            .filter(|field| !whole::is_plain(field.wire()));
        let checks = fields.map(|field| {
            let (ty, at) = (field.wire(), body.at(name, shape, field));
            let msg = format!(
                "{at} can only be sent, there's something borrowed in its type. Decode into another struct that has a `String` for a `&str`, a `Vec<T>` for a `&[T]` and a `T` for a `&T` in there"
            );
            quote_spanned! {ty.span()=> const {
                use #pakke::check_field as __pakke_check;
                __pakke_check(#pakke::Field::<#ty>::READ, #msg)
            };}
        });
        quote!(#(#checks)*)
    };
    let read_value = |field: &Member| {
        let ty = field.wire();
        let plain = convert::read(ty, &pakke, &source);
        let get = if field.secret() {
            let generic = is_generic(ty, &input.generics) && convert::pieces(ty, &pakke).is_none();
            let secret = if generic {
                quote!(#pakke::Secret::<#ty>::get_wiped(#source))
            } else {
                let reader = convert::field(ty, &pakke);
                quote!(#reader.pakke_read_secret(#source))
            };
            quote!(if const { #pakke::has_marks::<#ty>() } { #plain } else { #secret })
        } else {
            plain
        };

        let get = field.limit.wrap(get, &pakke, &source);
        let value = read_or_fail(get, field);
        let Some(wire) = &field.send_as else {
            return value;
        };

        let converted = convert::decode(&field.ty, wire, quote!(#tag), &pakke, &tag, &source);
        let converted = convert::hide(converted, wire, &pakke);
        let checked = quote!(#pakke::Source::check(#source, #tag));
        let checked = read_or_fail(checked, field);
        quote!({
            let #tag: #wire = #value;
            let #tag = #converted;
            #checked
        })
    };
    let read = |field: &Member| {
        let value = read_value(field);
        let Some(check) = check_field(field, quote!(&#tag)) else {
            return value;
        };

        let (ty, name) = (&field.ty, field.label());
        let wipe = GUARDS.then(|| {
            let secret = quote!(#pakke::Source::is_secret(#source));
            let guard = protect(field, quote!(&mut #tag), secret);
            quote!(::core::mem::drop(#guard);)
        });
        quote!({
            #[allow(unused_mut)]
            let mut #tag: #ty = #value;
            if let #result::Err(#error) = #pakke::Source::foreign(#source, || #check) {
                #wipe
                #pakke::Source::fail(#source, #error);
                break #failed #name;
            }
            #tag
        })
    };
    let get_with = !body.is_enum() && !hidden && options.check.is_none();
    let restore = |shape: &Shape, prefix: TokenStream, setup: TokenStream, leave: TokenStream| {
        let mut reads = vec![field_checks(shape)];
        let mut releases = Vec::new();
        let mut values = Vec::new();

        for (index, (field, binding)) in shape.members.iter().zip(&bindings).enumerate() {
            values.push(quote!(#binding));
            if field.skip {
                reads.push(quote!(let #binding = ::core::default::Default::default();));
                continue;
            }

            let ty = &field.ty;
            let value = read(field);
            if !GUARDS || index + 1 == shape.members.len() {
                reads.push(quote!(let #binding: #ty = #value;));
                continue;
            }

            let guard = &guards[index];
            let secret = quote!(#pakke::Source::is_secret(#source));
            let protection = protect(field, quote!(&mut #binding), secret);
            reads.push(quote! {
                let mut #binding: #ty = #value;
                let #guard = #protection;
            });
            releases.push(quote!(#guard.disarm();));
        }

        let value = shape.construct(prefix, values);
        let value = if get_with {
            quote!(#with(#value))
        } else {
            value
        };
        if !shape.has_active() {
            return quote!(#(#reads)* #result::Ok(#value));
        }

        let read = decode_fields(quote! {
            #(#reads)*
            #(#releases)*
            #leave
            return #result::Ok(#value);
        });
        quote!(#setup #read)
    };

    let fieldless = body.fieldless();
    let wire = &sink;
    let wire_shape = layout::wire_shape(name, body, &input.generics, &options, wire, &pakke);
    let limits = layout::limits(name, body, hidden, &pakke);
    let layout::Memory {
        inline,
        stack,
        borrows,
        align,
    } = layout::memory(body, &input.generics, &pakke);

    let slot = |field: &Member| {
        let ty = field.wire();
        let slots = quote!(<#ty as #pakke::Encode>::SLOTS);
        match field.secret() {
            true => quote!(if #pakke::has_marks::<#ty>() { #slots } else { #pakke::Slots::STREAM }),
            false => slots,
        }
    };
    let slots = |shape: &Shape| {
        let slots: Vec<_> = shape.active().map(slot).collect();
        match slots.as_slice() {
            [] => quote!(#pakke::Slots::NONE),
            [only] => only.clone(),
            _ => quote!(#pakke::Slots::sum(&[#(#slots),*])),
        }
    };
    let columns = |shape: &Shape| {
        let columns = shape.active().map(|field| {
            let name = field.label();
            let ty = field.wire();
            if field.secret() {
                quote!((#name, if const { #pakke::has_marks::<#ty>() } {
                    <#ty as #pakke::Encode>::columns
                } else {
                    <#pakke::Secret::<#ty> as #pakke::Encode>::columns
                }))
            } else {
                quote!((#name, <#ty as #pakke::Encode>::columns))
            }
        });
        quote!(#walk.fields(::core::any::type_name::<Self>(), &[#(#columns),*]))
    };

    let type_slots;
    let type_columns;
    let put;
    let get;
    let wipe;
    let mut put_block = None;
    let mut empty = None;

    match body {
        Body::Struct(shape) => {
            type_slots = slots(shape);
            type_columns = columns(shape);
            get = restore(shape, quote!(Self), TokenStream::new(), TokenStream::new());

            let writes = shape.active().map(|field| {
                let member = &field.name;
                write(field, quote!(&self.#member))
            });
            put = if !shape.has_active() {
                quote!(#result::Ok(()))
            } else {
                encode_fields(quote!(#(#writes)* return #result::Ok(());))
            };

            let numbers = !shape.active().any(|field| is_non_numeric(field.wire()));
            if numbers && !hidden && options.check.is_none() && shape.has_active() {
                let writes = shape.active().map(|field| {
                    let member = &field.name;
                    let ty = field.wire();

                    let plain = !field.marked
                        && field.limit.is_empty()
                        && field.send_as.is_none()
                        && field.check.is_none();
                    let put = if plain {
                        quote!(<#ty as #pakke::Encode>::put_block(#rows.clone().map(|#tag| &#tag.#member), #block))
                    } else {
                        let slots = slot(field);
                        let otherwise = quote!(return #result::Err(#error));
                        let (setup, put) = send(field, quote!(&#row.#member), otherwise);
                        quote!(#block.each(#slots, #rows.clone(), |#row, #sink| { #setup #put }))
                    };

                    let failed = field_error(field);
                    quote!(if let #result::Err(#error) = #put { #failed; })
                });
                put_block = Some(encode_fields(quote!(#(#writes)* return #result::Ok(());)));
            }

            if (numbers || GUARDS) && shape.members.iter().all(|field| field.send_as.is_none()) {
                let values = shape.members.iter().map(|field| match field.skip {
                    true => {
                        let ty = &field.ty;
                        quote!({
                            #[allow(unused_imports)]
                            use #pakke::NoBlank as _;
                            #pakke::Blank::<#ty>::make()?
                        })
                    }
                    false => quote!(#pakke::Encode::empty()?),
                });
                empty = Some(shape.construct(quote!(Self), values.collect()));
            }

            let wipes = shape.active().map(|field| {
                let member = &field.name;
                let guard = protect(field, quote!(&mut self.#member), quote!(#secret));
                quote!(::core::mem::drop(#guard);)
            });
            wipe = quote!(#(#wipes)*);
        }
        Body::Enum(variants) if variants.is_empty() => {
            type_slots = quote!(#pakke::Slots::NONE);
            type_columns = TokenStream::new();
            put = quote!(match *self {});
            get = quote!(#result::Err(#pakke::Source::fail(#source, #pakke::PakError::empty_enum::<Self>())));
            wipe = TokenStream::new();
        }
        Body::Enum(variants) => {
            let count = Literal::usize_unsuffixed(variants.len());
            let groups = variants.iter().filter(|shape| shape.has_active()).count();
            let groups = Literal::usize_unsuffixed(groups);
            type_slots = quote!(#pakke::Slots::variants(#count, #groups));

            if let Some(shape) = variants.iter().find(|shape| shape.members.is_empty()) {
                let variant = &shape.name;
                empty = Some(shape.construct(quote!(Self::#variant), Vec::new()));
            }

            let mut writes = Vec::new();
            let mut reads = Vec::new();
            let mut wipes = Vec::new();
            let mut inner = Vec::new();

            for (number, shape) in variants.iter().enumerate() {
                let variant = &shape.name;
                let index = Literal::usize_unsuffixed(number);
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

                if !shape.has_active() {
                    let value = restore(
                        shape,
                        quote!(Self::#variant),
                        TokenStream::new(),
                        TokenStream::new(),
                    );
                    reads.push(quote!(#index => { #value }));
                    wipes.push(quote!(#pattern => {}));
                    writes.push(if fieldless {
                        quote!(#pattern => #index,)
                    } else {
                        quote!(#pattern => #pakke::Sink::tag::<#count, #groups>(#sink, #index),)
                    });
                    continue;
                }

                let fields = shape.members.iter().zip(&bindings);
                let fields = fields.filter(|(field, _)| !field.skip);
                let group = Literal::usize_unsuffixed(inner.len());
                let columns = columns(shape);
                let slots = slots(shape);
                inner.push(quote!((#index, #slots, |#walk| #columns)));

                let guards = fields.clone().map(|(field, binding)| {
                    let guard = protect(field, quote!(#binding), quote!(#secret));
                    quote!(::core::mem::drop(#guard);)
                });
                wipes.push(quote!(#pattern => { #(#guards)* }));

                let puts = fields.map(|(field, binding)| write(field, quote!(#binding)));
                let enter = quote!(#pakke::Sink::enter(#sink, #group, const { #slots }));
                let enter = ok_or(enter, quote!(break #variant_failed (#error, "tag")));
                // Without the closure a debug build reserves stack space for every variant at once.
                writes.push(quote! {
                    #pattern => {
                        let #tag = |#sink: &mut #through| -> #result<(), (#pakke::PakError, &'static ::core::primitive::str)> {
                            #result::Err(#variant_failed: {
                                #pakke::Sink::tag::<#count, #groups>(#sink, #index);
                                let #place = #enter;
                                #(#puts)*
                                #pakke::Sink::leave(#sink, #place);
                                return #result::Ok(());
                            })
                        };
                        if let #result::Err(#error) = #tag(#sink) {
                            break #failed #error;
                        }
                    }
                });

                let value = restore(
                    shape,
                    quote!(Self::#variant),
                    quote!(let #place = #pakke::Source::enter(#source, #group, const { #slots })?;),
                    quote!(#pakke::Source::leave(#source, #place);),
                );
                reads.push(quote!(#index => {
                    let #tag = |#source: &mut #through| -> #result<Self, #pakke::Failed> { #value };
                    #tag(#source)
                }));
            }

            type_columns = quote!(#walk.variants(#count, &[#(#inner),*]));
            wipe = quote!(match self { #(#wipes)* });
            get = quote! {
                match #pakke::Source::tag::<#count, #groups>(#source)? {
                    #(#reads)*
                    #tag => #result::Err(#pakke::Source::fail(#source, #pakke::PakError::variant::<Self>(#tag))),
                }
            };
            put = if fieldless {
                quote! {
                    #pakke::Sink::tag::<#count, 0>(#sink, match self { #(#writes)* });
                    #result::Ok(())
                }
            } else if inner.is_empty() {
                quote!(match self { #(#writes)* } #result::Ok(()))
            } else {
                encode_fields(quote!(match self { #(#writes)* } return #result::Ok(());))
            };
        }
    }

    let empty = empty.map(|value| {
        quote! {
            fn empty() -> ::core::option::Option<Self> {
                ::core::option::Option::Some(#value)
            }
        }
    });
    let read_method = |function: TokenStream, body: TokenStream| {
        quote! {
            #[inline]
            fn #function<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                #body
            }
        }
    };
    let itself_type: Type = parse_quote!(Self);
    let plain = options.check.is_some()
        && body
            .active()
            .all(|field| !field.secret() && whole::is_plain(field.wire()));
    let check = |value: TokenStream| {
        let check = convert::check(options.check.as_ref()?, &itself_type, value, &row, &pakke);
        Some(match plain {
            true => check,
            false => convert::hide(check, &itself_type, &pakke),
        })
    };
    let put = match check(quote!(self)) {
        Some(check) => quote! {
            if let #result::Err(#error) = #pakke::Sink::aside(#sink, || #check) {
                return #result::Err(#error);
            }
            #put
        },
        None => put,
    };
    let get = match check(quote!(&#tag)) {
        Some(check) => quote! {
            let #tag = |#source: &mut #through| -> #result<Self, #pakke::Failed> {
                #get
            };
            let #tag = #tag(#source)?;
            let #error = #pakke::Source::foreign(#source, || #check);
            #pakke::convert::read_checked(&*#source, #tag, #error)
        },
        None => get,
    };
    let get = if hidden {
        let open = read_method(quote!(get_open), get);
        let from = read_method(
            quote!(get_from),
            quote!(#pakke::Secret::<Self>::get(#source)),
        );
        quote!(#open #from)
    } else if get_with {
        let from = read_method(
            quote!(get_from),
            quote!(<Self as #pakke::Pak>::get_with(#source, |#tag| #tag)),
        );
        quote! {
            #from

            #[inline]
            fn get_with<#bytes, #through: #pakke::Source<#bytes>, #output>(
                #source: &mut #through,
                #with: impl ::core::ops::FnOnce(Self) -> #output,
            ) -> #result<#output, #pakke::Failed> {
                #get
            }
        }
    } else {
        read_method(quote!(get_from), get)
    };
    let wipe = (GUARDS && !fieldless).then(|| {
        quote! {
            fn wipe(&mut self, #secret: ::core::primitive::bool) {
                #wipe
            }
        }
    });

    let put_block = put_block.map(|body| {
        quote! {
            #[inline]
            fn put_block<#bytes>(
                #rows: impl ::core::iter::Iterator<Item = &#bytes Self> + ::core::clone::Clone,
                #block: &mut #pakke::Block<'_>,
            ) -> #result<(), #pakke::PakError>
            where
                Self: #bytes,
            {
                #body
            }
        }
    });

    let parts = body.active().map(|field| {
        let ty = field.wire();
        match field.secret() {
            true if is_generic(ty, &input.generics) => {
                quote! {
                    if const { #pakke::has_marks::<#ty>() } {
                        #source.part::<#ty>();
                    } else {
                        #source.part::<#pakke::Secret<#ty>>();
                    }
                }
            }
            true => quote! {
                if const { #pakke::has_marks::<#ty>() } {
                    #pakke::Field::<#ty>::pakke_part(#source);
                } else {
                    (&&#pakke::Field::<#ty>::NEW).pakke_part_secret(#source);
                }
            },
            false => quote!(#pakke::Field::<#ty>::pakke_part(#source);),
        }
    });
    let parts = (!fieldless && !sent_only).then(|| {
        quote! {
            fn parts(#source: &mut impl #pakke::Parts) {
                #(#parts)*
            }
        }
    });

    let bind = |ty: TokenStream, value: TokenStream, guard: Option<TokenStream>| match guard {
        Some(guard) => {
            let setup_default = quote! {
                let mut #row: #ty = #value;
                let #row = #guard;
            };
            (setup_default, quote!(&*#row))
        }
        None => (quote!(let #row: #ty = #value;), quote!(&#row)),
    };

    let mut places = Vec::new();
    let mut resets = Vec::new();
    let mut tries = Vec::new();
    let mut from_struct = Vec::new();
    let mut struct_puts = Vec::new();
    let mut defaults = Vec::new();
    let mut plain_defaults = Vec::new();
    for (variant, shape) in shapes.iter().enumerate() {
        for (index, field) in shape.active().enumerate() {
            if field.missing.is_none() && !field.reset {
                continue;
            }

            let (variant, index) = (
                Literal::usize_unsuffixed(variant),
                Literal::usize_unsuffixed(index),
            );
            let place = quote!((#variant, #index));
            if field.missing.is_some() {
                places.push(place.clone());
            }
            if field.reset {
                let (ty, value) = (&field.ty, read(field));
                let guard = GUARDS.then(|| {
                    let secret = quote!(#pakke::Source::is_secret(#source));
                    protect(field, quote!(&mut #tag), secret)
                });
                tries.push(quote! {
                    #place => {
                        #[allow(unused_mut)]
                        let mut #tag: #ty = #value;
                        #guard;
                    }
                });
                resets.push(place);
            }

            let otherwise = quote!(return #result::Err(#error));
            let value = match &field.missing {
                Some(Missing::FromStruct) => {
                    let member = &field.name;
                    let (setup, put) = send(field, quote!(&#row.#member), otherwise);
                    from_struct.push(index.clone());
                    struct_puts.push(quote!(#block.put(#index, |#sink| { #setup #put })?;));
                    continue;
                }
                Some(Missing::Value(value)) => value.to_token_stream(),
                Some(Missing::Default) | None => {
                    quote_spanned!(field.ty.span()=> ::core::default::Default::default())
                }
            };

            let ty = &field.ty;
            let literal = matches!(&field.missing, Some(Missing::Value(Expr::Lit(_))));
            let guard = (GUARDS && field.send_as.is_none() && !literal)
                .then(|| protect(field, quote!(&mut #row), quote!(false)));
            let mut names = HashSet::new();
            let macros = names::collect(quote!(#ty #value), &mut names);
            let mut params = input.generics.type_params().map(|param| &param.ident);
            let is_plain = !macros
                && !names.contains("Self")
                && !params.any(|param| names.contains(&param.unraw().to_string()));

            let (setup_default, value) = bind(quote!(#ty), value, guard);
            let (setup, put) = send(field, value, otherwise);
            let default = quote! {
                if #block.wants(#variant, &[#index]) {
                    #setup_default
                    #block.put(#index, |#sink| { #setup #put })?;
                }
            };
            if is_plain {
                plain_defaults.push(default.clone());
            }
            defaults.push(default);
        }
    }

    let enum_default = options.default.is_some() && body.is_enum();
    if enum_default || !from_struct.is_empty() {
        let guard = (GUARDS && !fieldless)
            .then(|| quote!(#pakke::Guard::new(&mut #row, #pakke::Encode::wipe, false)));
        let (setup_default, value) = bind(
            quote!(Self),
            quote!(::core::default::Default::default()),
            guard,
        );

        if enum_default {
            places.push(quote!(#pakke::Defaults::WHOLE));
            defaults.push(quote! {
                #block.put_whole(|#sink| {
                    #setup_default
                    #pakke::Encode::put_in(#value, #sink)
                })?;
            });
        } else {
            defaults.push(quote! {
                if #block.wants(0, &[#(#from_struct),*]) {
                    #setup_default
                    #(#struct_puts)*
                }
            });
        }
    }

    let try_field = (!tries.is_empty()).then(|| {
        let tried = decode_fields(quote! {
            match #row {
                #(#tries)*
                _ => {}
            }
            return #result::Ok(());
        });
        quote! {
            fn try_field(
                #row: (::core::primitive::usize, ::core::primitive::usize),
                #source: &mut #pakke::Reader<'_>,
            ) -> #result<(), #pakke::Failed> {
                #tried
            }
        }
    });
    let has_defaults = !sent_only && (!places.is_empty() || !resets.is_empty());
    let has_params = input.generics.type_params().next().is_some();
    let put_defaults = |name: TokenStream, defaults: &[TokenStream]| {
        quote! {
            fn #name(#block: &mut #pakke::Defaults<'_>) -> #result<(), #pakke::PakError> {
                #(#defaults)*
                #result::Ok(())
            }
        }
    };
    let own = match has_params {
        true => &plain_defaults,
        false => &defaults,
    };
    let own_defaults =
        (has_defaults && !own.is_empty()).then(|| put_defaults(quote!(own_defaults), own));
    let generic_defaults =
        (has_defaults && has_params).then(|| put_defaults(quote!(defaults), &defaults));
    let places = has_defaults.then(|| {
        quote! {
            const DEFAULTS: &'static [(::core::primitive::usize, ::core::primitive::usize)] = &[#(#places),*];
            const RESETS: &'static [(::core::primitive::usize, ::core::primitive::usize)] = &[#(#resets),*];
        }
    });

    let was = layout::old_names(body, &options, &pakke);
    let max_bytes = options.limit.max_len.map(|max| {
        quote!(
            const MAX_BYTES: ::core::primitive::usize = #max;
        )
    });
    let max_items = options.max_items.map(|max| {
        quote!(
            const MAX_ITEMS: ::core::primitive::usize = #max;
        )
    });
    let only = sent_only.then(|| {
        quote!(
            const SENT_ONLY: ::core::primitive::bool = true;
        )
    });
    let skipped: Vec<_> = body
        .fields()
        .filter(|field| field.skip)
        .map(|field| &field.ty)
        .collect();
    let skips = (!skipped.is_empty()).then(|| {
        quote! {
            const SKIPS: ::core::primitive::bool = false #(|| ::core::mem::size_of::<#skipped>() > 0)*;
        }
    });

    let encode = if hidden {
        quote! {
            const SECRET: ::core::primitive::bool = true;

            fn wire_shape(#wire: &mut impl #pakke::Shape) {
                #wire.secret::<Self>();
            }

            fn open_shape(#wire: &mut impl #pakke::Shape) {
                #wire_shape
            }

            #[inline]
            fn put_in<#through: #pakke::Sink>(&self, #sink: &mut #through) -> #result<(), #pakke::PakError> {
                #pakke::Secret::<Self>::put(self, #sink)
            }
        }
    } else {
        quote! {
            const SLOTS: #pakke::Slots = #type_slots;

            fn wire_shape(#wire: &mut impl #pakke::Shape) {
                #wire_shape
            }

            fn columns(#walk: &mut dyn #pakke::Walk) {
                #type_columns
            }
        }
    };
    let put_name = if hidden {
        quote!(put_open)
    } else {
        quote!(put_in)
    };
    let wiped = body.active().filter(|field| {
        (hidden || field.secret())
            && !Borrows::of(&field.ty).any()
            && !is_generic(&field.ty, &input.generics)
    });
    let wiped = wiped.map(|field| {
        let mut ty = field.ty.clone();
        Static.visit_type_mut(&mut ty);

        let marks = (!hidden).then(|| quote!(|| #pakke::has_marks::<#ty>()));
        quote_spanned!(ty.span()=> const _: () = {
            #[allow(unused_imports)]
            use #pakke::{NotZeroize as _, check_wiped as __pakke_check};
            __pakke_check(#pakke::Field::<#ty>::READ, #pakke::Wiped::<#ty>::WIPED #marks)
        };)
    });
    let open = shapes.iter().flat_map(|shape| {
        shape.active().filter_map(move |field| {
            let ty = convert::converted(&field.ty, field.send_as.as_ref()?);
            GUARDS.then(|| (ty, body.at(name, shape, field)))
        })
    });
    let (generic, open): (Vec<_>, Vec<_>) =
        open.partition(|(ty, _)| is_generic(ty, &input.generics));
    let open = open.into_iter().map(|(ty, at)| {
        let mut ty = ty.clone();
        Static.visit_type_mut(&mut ty);

        let check = convert::check_open(&ty, &at, &pakke);
        quote_spanned!(ty.span()=> const _: () = #check;)
    });
    let limited = body.active().filter(|field| !field.limit.is_empty());
    let (generic_limits, limited): (Vec<_>, Vec<_>) =
        limited.partition(|field| is_generic(field.wire(), &input.generics));
    let limited = limited.into_iter().map(|field| {
        let mut ty = field.wire().clone();
        Static.visit_type_mut(&mut ty);
        let check = field.limit.check(&ty, &pakke);
        quote!(const _: () = #check;)
    });
    let inline = if generic.is_empty() && generic_limits.is_empty() {
        inline
    } else {
        let checks = generic
            .into_iter()
            .map(|(ty, at)| convert::check_open(ty, &at, &pakke));
        let limits = generic_limits
            .into_iter()
            .map(|field| field.limit.check(field.wire(), &pakke));
        quote!({ #(#checks;)* #(#limits;)* #inline })
    };
    let slices = body
        .active()
        .filter_map(|field| slice_item(field.wire()))
        .filter(|ty| !is_generic(ty, &input.generics));
    let slices = slices.map(|ty| {
        let mut ty = ty.clone();
        Static.visit_type_mut(&mut ty);
        quote_spanned!(ty.span()=> const _: () = #pakke::check_sent::<#ty>();)
    });
    let is_open = |field: &Member| {
        !field.skip && !field.marked && field.send_as.is_none() && whole::is_plain(&field.ty)
    };
    let secret_check = (!hidden && body.fields().all(is_open))
        .then(|| whole::check_secret_declared(name, &input.generics, &pakke))
        .flatten();
    let read_checks = (!sent_only).then(|| {
        let fields = body.active().map(Member::wire);
        whole::check_read(fields, &input.generics, bounded, &pakke)
    });
    let checks = quote!(#(#slices)* #(#wiped)* #(#open)* #(#limited)* #secret_check #read_checks);
    let wipe_import = (hidden || body.active().any(Member::secret))
        .then(|| quote!(#[allow(unused_imports)] use #pakke::FieldSecret as _;));

    let sent = sent_bytes(
        name,
        &input.generics,
        options.bound.as_deref(),
        body,
        hidden,
        &pakke,
    );
    let unmarked = sent.checks;
    let inline = match &*sent.generic_checks {
        [] => inline,
        checks => quote!({ #(#checks;)* #inline }),
    };
    let (bytes_type, shows) = bytes_of(
        &sent.sources,
        &mut encode_generics,
        &mut generics,
        &sent_param,
        &pakke,
    );
    let bytes_type = match sent.secret {
        true => quote!(#pakke::PakSecretBytes),
        false => bytes_type,
    };

    let (encode_implementation, _, encode_bounds) = encode_generics.split_for_impl();
    let (implementation, arguments, bounds) = generics.split_for_impl();
    let mut parameters = vec![
        &sink, &source, &tag, &secret, &walk, &error, &place, &rows, &row, &block, &with,
    ];
    parameters.extend(&bindings);
    if GUARDS {
        parameters.extend(&guards);
    }
    let parameter_imports = names.shadow(quote!(#implementation #bounds), &parameters);

    let decode = if sent_only {
        quote! {
            fn get_from<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                #pakke::SentOnly::pakke_read(&#pakke::Field::<Self>::NEW, #source)
            }
        }
    } else {
        quote! {
            #parts

            #get

            #generic_defaults

            #try_field
        }
    };

    let weigh = weigh(body, &mut names, &pakke);
    Ok(quote! {
        #conversions

        #deprecated
        const _: () = {
            #parameter_imports
            #wipe_import
            #[allow(unused_imports)]
            use #pakke::{#field_list SentOnly as _};

            #checks
            #unmarked

            #[allow(unused_variables)]
            impl #encode_implementation #pakke::Encode for #name #arguments #encode_bounds {
                type Bytes = #bytes_type;

                const INLINE: ::core::primitive::usize = #inline;
                const STACK: ::core::primitive::usize = #stack;
                const HANDWRITTEN: ::core::primitive::bool = false;
                const SHOWS: ::core::primitive::bool = #shows;
                const BORROWS: ::core::primitive::bool = #borrows;
                const MOST: #pakke::Most = #limits;
                #align
                const PLACE: #pakke::Place = #pakke::Place::OWN;
                #max_bytes
                #max_items
                #only
                #skips
                #was
                #places

                #encode

                #[inline]
                fn #put_name<#through: #pakke::Sink>(&self, #sink: &mut #through) -> #result<(), #pakke::PakError> {
                    #put
                }

                #put_block

                #weigh

                #empty

                #wipe

                #own_defaults

                #[inline]
                fn encode_data(&self, #sink: &mut #pakke::Writer) -> #result<(), #pakke::PakError> {
                    #pakke::Encode::put_in(self, #sink)
                }
            }

            #[allow(unused_variables)]
            impl #implementation #pakke::Pak for #name #arguments #bounds {
                #decode

                #[inline]
                fn decode_data(#source: &mut #pakke::Reader<'_>) -> #result<Self, #pakke::PakError> {
                    #pakke::decode_derived(#source)
                }
            }
        };
    })
}

fn is_non_numeric(ty: &Type) -> bool {
    const NAMES: [&str; 9] = [
        "String", "str", "Vec", "Option", "Box", "HashMap", "HashSet", "BTreeMap", "BTreeSet",
    ];

    let Type::Path(path) = borrowed_from(ty) else {
        return false;
    };
    let last = path.path.segments.last();
    last.is_some_and(|last| NAMES.iter().any(|name| last.ident == name))
}

// An unconditional #[allow(deprecated)] breaks crates with #![forbid(deprecated)].
pub fn is_deprecated(input: &DeriveInput) -> bool {
    let deprecated = |attribute: &Attribute| match &attribute.meta {
        Meta::Path(path) => path.is_ident("deprecated"),
        Meta::NameValue(value) => value.path.is_ident("deprecated"),
        Meta::List(list) => {
            let allows = list.path.is_ident("allow") || list.path.is_ident("expect");
            list.path.is_ident("deprecated")
                || allows && list.tokens.to_string().contains("deprecated")
        }
    };
    let in_fields = |fields: &Fields| fields.iter().flat_map(|field| &field.attrs).any(deprecated);

    input.attrs.iter().any(deprecated)
        || match &input.data {
            Data::Struct(data) => in_fields(&data.fields),
            Data::Enum(data) => data
                .variants
                .iter()
                .any(|variant| variant.attrs.iter().any(deprecated) || in_fields(&variant.fields)),
            Data::Union(_) => false,
        }
}

fn weigh(body: &Body, names: &mut Names, pakke: &TokenStream) -> Option<TokenStream> {
    let is_weighed = |field: &&Member| {
        !field.skip && field.send_as.is_none() && !field.secret() && !convert::is_number(&field.ty)
    };
    let shapes = match body {
        Body::Struct(shape) => std::slice::from_ref(shape),
        Body::Enum(variants) => variants,
    };
    if !shapes
        .iter()
        .any(|shape| shape.members.iter().any(|field| is_weighed(&field)))
    {
        return None;
    }

    let weight = names.binding("weight");
    let arms = shapes.iter().map(|shape| {
        let bindings: Vec<_> = (0..shape.members.len())
            .map(|index| names.binding(&format!("field_{index}")))
            .collect();
        let fields = shape.members.iter().zip(&bindings);
        let pattern = fields
            .clone()
            .map(|(field, binding)| match is_weighed(&field) {
                true => quote!(#binding),
                false => quote!(_),
            });
        let path = match body {
            Body::Struct(_) => quote!(Self),
            Body::Enum(_) => {
                let variant = &shape.name;
                quote!(Self::#variant)
            }
        };
        let pattern = shape.construct(path, pattern.collect());

        let weighed = fields
            .filter(|(field, _)| is_weighed(field))
            .map(|(field, binding)| {
                let ty = &field.ty;
                quote!(<#ty as #pakke::Encode>::weigh(#binding, #weight);)
            });
        quote!(#pattern => { #(#weighed)* })
    });
    let arms: Vec<_> = arms.collect();
    Some(quote! {
        #[inline]
        fn weigh(&self, #weight: &mut #pakke::Weight) {
            match self { #(#arms)* }
        }
    })
}
