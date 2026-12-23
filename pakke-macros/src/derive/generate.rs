use super::{
    Member, Missing, Shape,
    bounds::{
        Borrows, Half, add_bounds, borrowed_from, check_endless, is_generic, readable, slice_item,
        unseen,
    },
    convert,
    parse::{check_was, is_packed, options, variant_options},
};
use crate::{names, path};
use proc_macro2::{Literal, Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
};
use syn::{
    Attribute, Data, DeriveInput, Expr, Fields, GenericParam, Lifetime, Meta, Type, TypeParam,
    ext::IdentExt, parse_quote, spanned::Spanned, visit_mut::VisitMut,
};

// Without secrets there's nothing to wipe, and the guards double what the compiler gets to read.
const GUARDS: bool = cfg!(feature = "zeroize");

const UNUSED_DEFAULT: &str = "a secret can only be read when nothing in it changed, so pak(default) never gets used in there";

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let options = options(&input.attrs)?;
    let pakke = path::pakke(options.krate)?;
    let name = &input.ident;
    let mut encode_generics = input.generics.clone();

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
    let mut binding = |base: &str| names::binding(&mut reserved, &format!("{base}{suffix}"));
    let sink = binding("__pakke_sink");
    let source = binding("__pakke_source");
    let tag = binding("__pakke_tag");
    let secret = binding("__pakke_secret");
    let walk = binding("__pakke_walk");
    let error = binding("__pakke_error");
    let place = binding("__pakke_place");
    let rows = binding("__pakke_rows");
    let row = binding("__pakke_row");
    let block = binding("__pakke_block");
    let through = binding("__PakkeThrough");
    let with = binding("__pakke_with");
    let made = binding("__PakkeMade");
    let bytes = binding("__pakke_bytes");
    let bytes = Lifetime::new(&format!("'{bytes}"), Span::mixed_site());
    let failed = binding("__pakke_failed");
    let failed = Lifetime::new(&format!("'{failed}"), Span::mixed_site());
    let stuck = binding("__pakke_stuck");
    let stuck = Lifetime::new(&format!("'{stuck}"), Span::mixed_site());

    let deprecated = is_deprecated(&input).then(|| quote!(#[allow(deprecated)]));
    let bounded = options.bound.is_some();

    if let Some(bound) = options.bound {
        encode_generics.make_where_clause().predicates.extend(bound);
    }
    let mut generics = encode_generics.clone();

    let mut shapes = Vec::new();
    let mut variants_were = Vec::new();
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
                    variants_were.push(variant_options(&variant)?);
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

    let names = variants.iter().flatten().zip(&variants_were);
    let names: Vec<_> = names
        .map(|(name, was)| (name.unraw().to_string(), &**was))
        .collect();
    check_was(&names)?;

    let hidden = options.secret;
    if hidden {
        for field in shapes.iter().flat_map(|shape| &shape.members) {
            if let Some(wire) = &field.send_as {
                return Err(syn::Error::new_spanned(
                    wire,
                    "pak(secret) can't be combined with pak(as = Type)",
                ));
            }
        }
    }
    if let Some(default) = &options.default {
        if hidden {
            return Err(syn::Error::new_spanned(default, UNUSED_DEFAULT));
        }
        let (_, arguments, _) = input.generics.split_for_impl();
        if !input.generics.params.is_empty() && !bounded {
            let bound = parse_quote!(#name #arguments: ::core::default::Default);
            generics.make_where_clause().predicates.push(bound);
        }
    }

    for field in shapes.iter().flat_map(active) {
        check_endless(field.wire(), name)?;
        if hidden && field.missing.is_some() {
            return Err(syn::Error::new_spanned(&field.ty, UNUSED_DEFAULT));
        }
    }

    if !bounded {
        add_bounds(
            &mut encode_generics,
            name,
            &shapes,
            hidden,
            Half::Encode,
            &pakke,
        );
    }
    // Somebody can write a `Pak` for a `&'static Thing` that looks it up, everything else that borrows can only be sent.
    let sent_only = shapes.iter().flat_map(active).any(|field| {
        let borrows = Borrows::of(field.wire());
        let plain = !hidden && !field.secret && field.send_as.is_none();
        borrows.any() && !plain || borrows.lifetime || Borrows::of(&field.ty).lifetime
    });
    if sent_only {
        generics = encode_generics.clone();
    } else if !bounded {
        add_bounds(&mut generics, name, &shapes, hidden, Half::Decode, &pakke);
    }
    readable(&mut generics, &shapes, &pakke);

    let field_count = shapes
        .iter()
        .map(|shape| shape.members.len())
        .max()
        .unwrap_or(0);
    let bindings: Vec<_> = (1..=field_count)
        .map(|index| binding(&format!("__pakke_field_{index}")))
        .collect();
    let guards: Vec<_> = (1..=field_count)
        .map(|index| binding(&format!("__pakke_guard_{index}")))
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
    let blame = |field: &Member| {
        let out = if variants.is_some() { &stuck } else { &failed };
        let name = field.label();
        quote!(break #out (#error, #name))
    };
    // Every field breaks out to one place that says which one it was, that's a lot less code than doing it at each of them.
    let blamed = |body: TokenStream| {
        quote! {
            let (#error, #place) = #failed: { #body };
            #result::Err(#pakke::PakError::in_field(#error, ::core::any::type_name::<Self>(), #place))
        }
    };
    let read_checked = |value: TokenStream, field: &Member| {
        let name = field.label();
        quote! {
            match #value {
                #result::Ok(#tag) => #tag,
                #result::Err(_) => break #failed #name,
            }
        }
    };
    let read_blamed = |body: TokenStream| {
        quote! {
            let #place = #failed: { #body };
            #result::Err(#pakke::Source::blame(#source, ::core::any::type_name::<Self>(), #place))
        }
    };

    let send = |field: &Member, value: TokenStream, otherwise: TokenStream| {
        let ty = field.wire();
        let mut arg = value;
        let mut setup = TokenStream::new();

        if let Some(wire) = &field.send_as {
            let converted = convert::encode(&field.ty, wire, arg, &pakke, &tag, &sink);
            let converted = ok_or(converted, otherwise);
            let guard = GUARDS.then(|| {
                quote! {
                    #[allow(unused_imports)]
                    use #pakke::Fallback as _;
                    let #tag = #pakke::Guard::new(&mut #tag, #pakke::Encode::wipe, #pakke::Sink::is_secret(#sink)).protect();
                }
            });
            setup = quote! {
                #[allow(unused_mut)]
                let mut #tag: #wire = #converted;
                #guard
            };
            arg = if GUARDS {
                quote!(&*#tag)
            } else {
                quote!(&#tag)
            };
        }

        let put = match &field.max_len {
            _ if field.secret => {
                let max = limit(field);
                quote!(#pakke::Secret::<#ty>::put(#arg, #sink, #max))
            }
            Some(max) => {
                quote_spanned!(ty.span()=> #pakke::put_max::<#ty, _>(#arg, #sink, const { #max }))
            }
            None => quote!(<#ty as #pakke::Encode>::put_in(#arg, #sink)),
        };

        (setup, put)
    };
    let write = |field: &Member, value: TokenStream| {
        let (setup, put) = send(field, value, blame(field));
        let put = ok_or(put, blame(field));
        quote!({ #setup #put; })
    };
    let field_list = GUARDS.then(|| quote!(FieldList as _, FieldPieces as _,));
    let read = |field: &Member| {
        let ty = field.wire();
        let pieces = GUARDS.then(|| convert::pieces(ty, &pakke)).flatten();
        let made_of = pieces.as_ref().map(|pieces| quote!(, #pieces));
        // One more to go through before the ones without pieces.
        let more = pieces.is_some().then(|| quote!(&));
        let get = match &field.max_len {
            _ if field.secret => {
                let max = limit(field);
                match is_generic(ty, &input.generics) && pieces.is_none() {
                    true => quote!(#pakke::Secret::<#ty>::get_max(#source, #max)),
                    false => {
                        quote!((#more &&#pakke::Field::<#ty #made_of>::NEW).pakke_read_secret(#source, #max))
                    }
                }
            }
            Some(max) => quote_spanned! {ty.span()=>
                (#more &&#pakke::Field::<#ty #made_of>::NEW).pakke_read_max(#source, const { #max })
            },
            None if GUARDS => {
                quote_spanned!(ty.span()=> (#more &&#pakke::Field::<#ty #made_of>::NEW).pakke_read(#source))
            }
            // Only `FieldList` needs the method, and rustc takes a lot longer to look one up. The `<` is there
            // so the error for a reference starts at the field, without it that's the whole derive.
            None => quote_spanned!(ty.span()=> <#pakke::Field<#ty>>::pakke_get(#source)),
        };
        let Some(wire) = &field.send_as else {
            return read_checked(get, field);
        };

        let value = read_checked(get, field);
        let converted = convert::decode(&field.ty, wire, quote!(#tag), &pakke, &tag, &source);
        let checked = quote!(#pakke::Source::check(#source, #tag));
        let checked = read_checked(checked, field);
        quote!({
            let #tag: #wire = #value;
            let #tag = #converted;
            #checked
        })
    };

    let protect = |field: &Member, value: TokenStream, mode: TokenStream| {
        let mode = if field.secret || hidden {
            quote!(true)
        } else {
            mode
        };
        let wipe = if field.send_as.is_some() {
            quote!(|_, _| {})
        } else {
            quote!(#pakke::Encode::wipe)
        };
        quote!({
            #[allow(unused_imports)]
            use #pakke::Fallback as _;
            #pakke::Guard::new(#value, #wipe, #mode).protect()
        })
    };
    let restore = |shape: &Shape, prefix: TokenStream, setup: TokenStream, leave: TokenStream| {
        let mut reads = Vec::new();
        let mut releases = Vec::new();
        let mut values = Vec::new();

        for ((field, binding), guard) in shape.members.iter().zip(&bindings).zip(&guards) {
            values.push(quote!(#binding));
            if field.skip {
                reads.push(quote!(let #binding = ::core::default::Default::default();));
                continue;
            }

            let ty = &field.ty;
            let value = read(field);
            if !GUARDS {
                reads.push(quote!(let #binding: #ty = #value;));
                continue;
            }

            let secret = quote!(#pakke::Source::is_secret(#source));
            let protection = protect(field, quote!(&mut #binding), secret);
            reads.push(quote! {
                let mut #binding: #ty = #value;
                let #guard = #protection;
            });
            releases.push(quote!(#guard.disarm();));
        }

        let value = shape.construct(prefix, values);
        let value = if variants.is_none() {
            quote!(#with(#value))
        } else {
            value
        };
        if shape.members.iter().all(|field| field.skip) {
            return quote!(#(#reads)* #result::Ok(#value));
        }

        let read = read_blamed(quote! {
            #(#reads)*
            #(#releases)*
            #leave
            return #result::Ok(#value);
        });
        quote! {
            #[allow(unused_imports)]
            use ::core::mem::{#(drop as #bindings,)* #(drop as #guards,)*};
            #setup
            #read
        }
    };

    let type_name = name.unraw().to_string();
    let wire = &sink;
    let described = |shape: &Shape| {
        let fields = active(shape).map(|field| {
            let ty = field.wire();
            let name = field.label();
            let limit = match &field.max_len {
                Some(max) => quote!(::core::option::Option::Some(const { #max })),
                None => quote!(::core::option::Option::None),
            };

            if field.secret {
                quote!(#wire.field::<#pakke::Secret<#ty>>(#name, #limit);)
            } else {
                quote!(#wire.field::<#ty>(#name, #limit);)
            }
        });

        quote!(#(#fields)*)
    };
    let of = unseen(&input.generics, &shapes).into_iter();
    let of = of.map(|param| match param {
        GenericParam::Const(param) => param.ident.to_token_stream(),
        GenericParam::Type(TypeParam { ident, .. }) => quote!(#pakke::marker::<#ident>()),
        GenericParam::Lifetime(_) => TokenStream::new(),
    });
    let of = quote!(&[#(&#of),*]);
    let fieldless = shapes.iter().all(|shape| shape.members.is_empty());
    let wire_shape = match &variants {
        None => {
            let fields = described(&shapes[0]);
            quote! {
                #wire.record("struct", #type_name, #of);
                #fields
            }
        }
        Some(variants) if fieldless => {
            let names = variants.iter().map(|variant| variant.unraw().to_string());
            quote!(#wire.unit_variants(#type_name, #of, &[#(#names),*]);)
        }
        Some(variants) => {
            let variants = variants.iter().zip(&shapes).map(|(variant, shape)| {
                let variant = variant.unraw().to_string();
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
    };

    let sizes = shapes.iter().map(|shape| {
        let fields = shape.members.iter().map(|field| {
            let ty = &field.ty;
            if field.skip {
                convert::size(ty, &pakke)
            } else if field.send_as.is_some() {
                let size = convert::size(ty, &pakke);
                quote!(#pakke::convert::inline_size(#size))
            } else {
                quote!(<#ty as #pakke::Encode>::INLINE)
            }
        });
        quote!(&[#(#fields),*])
    });
    // An enum always has an index to go through, so one with a single variant can't be free.
    let index = match &variants {
        Some(variants) if variants.len() == 1 => quote!(&[],),
        Some(_) | None => TokenStream::new(),
    };
    let inline = quote!(#pakke::aggregate_size::<Self>(<Self as #pakke::Encode>::BORROWS, <Self as #pakke::Encode>::ALIGN, &[#index #(#sizes),*]));
    let borrows = shapes.iter().flat_map(|shape| &shape.members).map(|field| {
        let ty = &field.ty;
        if field.skip || field.send_as.is_some() {
            let borrows = Borrows::of(ty).any();
            quote!(#borrows)
        } else {
            quote!(<#ty as #pakke::Encode>::BORROWS)
        }
    });
    let borrows = quote!(false #(|| #borrows)*);
    let hides = input.generics.lifetimes().next().is_some()
        || input.generics.type_params().next().is_some()
        || shapes
            .iter()
            .flat_map(active)
            .any(|field| Borrows::of(&field.ty).any());
    let align = hides.then(|| {
        let fields = shapes.iter().flat_map(active).map(Member::wire);
        quote! {
            const ALIGN: ::core::primitive::usize = #pakke::alignment::<Self>(
                <Self as #pakke::Encode>::BORROWS,
                &[#(<#fields as #pakke::Encode>::ALIGN),*],
            );
        }
    });

    let stacks = shapes.iter().map(|shape| {
        let fields = active(shape).map(|field| {
            let ty = field.wire();
            match field.send_as {
                // The conversion can call decode again.
                Some(_) => quote!(<#ty as #pakke::Encode>::STACK.saturating_add(1)),
                None => quote!(<#ty as #pakke::Encode>::STACK),
            }
        });
        quote!(&[#(#fields),*])
    });
    // What gets converted is on the stack next to the field.
    let converted = shapes.iter().flat_map(|shape| &shape.members);
    let converted: Vec<_> = converted
        .filter_map(|field| {
            let wire = field.send_as.as_ref()?;
            Some(quote!(.saturating_add(<#wire as #pakke::Encode>::INLINE)))
        })
        .collect();
    // With opt-level "z" a conversion that calls decode again leaves a few more copies of it there.
    let copies = (!converted.is_empty()).then(|| quote!(/ 2 * 3));
    let table = match &variants {
        Some(_) => quote!(.saturating_add(#pakke::TABLE_STACK)),
        None => TokenStream::new(),
    };
    let own = quote!(<Self as #pakke::Encode>::INLINE #(#converted)* #table #copies);
    let stack = quote!(#pakke::stack_size(#own, &[#(#stacks),*]));

    let slot = |field: &Member| {
        if field.secret {
            return quote!(#pakke::Slots::STREAM);
        }

        let ty = field.wire();
        quote!(<#ty as #pakke::Encode>::SLOTS)
    };
    let slots = |shape: &Shape| {
        let slots = active(shape).map(slot);
        quote!(#pakke::Slots::sum(&[#(#slots),*]))
    };
    let columns = |shape: &Shape| {
        let columns = active(shape).map(|field| {
            let name = field.label();
            let ty = field.wire();
            if field.secret {
                quote!((#name, <#pakke::Secret::<#ty> as #pakke::Encode>::columns))
            } else {
                quote!((#name, <#ty as #pakke::Encode>::columns))
            }
        });
        quote!(#walk.fields(::core::any::type_name::<Self>(), &[#(#columns),*]))
    };

    let packed = is_packed(&input.attrs)?;
    let type_slots;
    let type_columns;
    let put;
    let get;
    let wipe;
    let mut put_block = None;
    let mut empty = None;

    match &variants {
        None => {
            let shape = &shapes[0];
            type_slots = slots(shape);
            type_columns = columns(shape);
            get = restore(shape, quote!(Self), TokenStream::new(), TokenStream::new());

            if packed {
                // With one on a `&'a str` rustc also wants to use it for every other `&str`.
                let fields = active(shape).map(|field| &field.ty);
                let fields = fields.filter(|ty| is_generic(ty, &input.generics));
                for ty in fields.filter(|ty| !Borrows::of(ty).any()) {
                    for generics in [&mut encode_generics, &mut generics] {
                        generics
                            .make_where_clause()
                            .predicates
                            .push(parse_quote!(#ty: ::core::marker::Copy));
                    }
                }
            }

            if packed
                && let Some(field) = active(shape).find(|field| {
                    !field.secret && field.max_len.is_some() && field.send_as.is_none()
                })
            {
                return Err(syn::Error::new_spanned(
                    &field.ty,
                    "packed structs send Copy fields, there's no length for max_len to check",
                ));
            }

            let writes = active(shape).zip(&bindings).map(|(field, binding)| {
                let member = &field.name;
                if !packed {
                    return write(field, quote!(&self.#member));
                }

                let guard = GUARDS.then(|| {
                    let secret = quote!(#pakke::Sink::is_secret(#sink));
                    let guard = protect(field, quote!(&mut #binding), secret);
                    quote!(let #binding = #guard;)
                });
                let value = if GUARDS {
                    quote!(&*#binding)
                } else {
                    quote!(&#binding)
                };
                let write = write(field, value);
                quote!({
                    #[allow(unused_mut)]
                    let mut #binding = #pakke::convert::copy(self.#member);
                    #guard
                    #write
                })
            });
            put = if active(shape).next().is_none() {
                quote!(#result::Ok(()))
            } else {
                blamed(quote!(#(#writes)* return #result::Ok(());))
            };

            let numbers = !active(shape).any(|field| is_never_numbers(field.wire()));
            if numbers && !packed && !hidden && active(shape).next().is_some() {
                let writes = active(shape).map(|field| {
                    let member = &field.name;
                    let ty = field.wire();

                    let plain = !field.secret && field.max_len.is_none() && field.send_as.is_none();
                    let put = if plain {
                        quote!(<#ty as #pakke::Encode>::put_block(#rows.clone().map(|#tag| &#tag.#member), #block))
                    } else {
                        let slots = slot(field);
                        let otherwise = quote!(return #result::Err(#error));
                        let (setup, put) = send(field, quote!(&#row.#member), otherwise);
                        quote!(#block.each(#slots, #rows.clone(), |#row, #sink| { #setup #put }))
                    };

                    let put = ok_or(put, blame(field));
                    quote!(#put;)
                });
                put_block = Some(blamed(quote!(#(#writes)* return #result::Ok(());)));
            }

            // A `RangeInclusive` only gets wiped when there's an `empty` to put in it.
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
                let value = shape.construct(quote!(Self), values.collect());
                empty = Some(quote! {
                    fn empty() -> ::core::option::Option<Self> {
                        ::core::option::Option::Some(#value)
                    }
                });
            }

            let wipes = active(shape).map(|field| {
                let member = &field.name;
                if !packed {
                    let guard = protect(field, quote!(&mut self.#member), quote!(#secret));
                    return quote!(::core::mem::drop(#guard););
                }

                let guard = protect(field, quote!(&mut #tag), quote!(#secret));
                quote!({
                    let mut #tag = #pakke::convert::copy(self.#member);
                    ::core::mem::drop(#guard);
                    self.#member = #tag;
                })
            });
            wipe = quote!(#(#wipes)*);
        }
        Some(variants) if variants.is_empty() => {
            type_slots = quote!(#pakke::Slots::NONE);
            type_columns = TokenStream::new();
            put = quote!(match *self {});
            get = quote!(#result::Err(#pakke::Source::fail(#source, #pakke::PakError::empty_enum::<Self>())));
            wipe = TokenStream::new();
        }
        Some(variants) => {
            let count = Literal::usize_unsuffixed(variants.len());
            let groups = shapes
                .iter()
                .filter(|shape| active(shape).next().is_some())
                .count();
            let groups = Literal::usize_unsuffixed(groups);
            type_slots = quote!(#pakke::Slots::variants(#count, #groups));

            let mut bare = variants.iter().zip(&shapes);
            if let Some((variant, shape)) = bare.find(|(_, shape)| shape.members.is_empty()) {
                let value = shape.construct(quote!(Self::#variant), Vec::new());
                empty = Some(quote! {
                    fn empty() -> ::core::option::Option<Self> {
                        ::core::option::Option::Some(#value)
                    }
                });
            }

            let mut writes = Vec::new();
            let mut reads = Vec::new();
            let mut wipes = Vec::new();
            let mut inner = Vec::new();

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

                if active(shape).next().is_none() {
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
                let enter = ok_or(enter, quote!(break #stuck (#error, "tag")));
                // Debug builds give every variable in a function its own stack space, so without a closure
                // each nested enum pays for all its variants.
                writes.push(quote! {
                    #pattern => {
                        let #tag = |#sink: &mut #through| -> #result<(), (#pakke::PakError, &'static ::core::primitive::str)> {
                            #result::Err(#stuck: {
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
                blamed(quote!(match self { #(#writes)* } return #result::Ok(());))
            };
        }
    }
    let read = |function: TokenStream, body: TokenStream| {
        quote! {
            #[inline]
            fn #function<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                #body
            }
        }
    };
    let get = match &variants {
        Some(_) if hidden => read(quote!(get_open), get),
        Some(_) => read(quote!(get_from), get),
        None if hidden => read(
            quote!(get_open),
            quote! {
                let #with = |#tag| #tag;
                #get
            },
        ),
        None => {
            let from = read(
                quote!(get_from),
                quote!(<Self as #pakke::Pak>::get_with(#source, |#tag| #tag)),
            );
            quote! {
                #from

                #[inline]
                fn get_with<#bytes, #through: #pakke::Source<#bytes>, #made>(
                    #source: &mut #through,
                    #with: impl ::core::ops::FnOnce(Self) -> #made,
                ) -> #result<#made, #pakke::Failed> {
                    #get
                }
            }
        }
    };
    let get_secret = hidden.then(|| {
        read(
            quote!(get_from),
            quote!(#pakke::Secret::<Self>::get(#source)),
        )
    });
    let wipe = GUARDS.then(|| {
        quote! {
            fn wipe(&mut self, #secret: ::core::primitive::bool) {
                #[allow(unused_imports)]
                use ::core::mem::{#(drop as #bindings),*};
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

    let parts = shapes.iter().flat_map(active).map(|field| {
        let ty = field.wire();
        match field.secret {
            true if is_generic(ty, &input.generics) => {
                quote!(#source.part::<#pakke::Secret<#ty>>();)
            }
            true => quote!((&&#pakke::Field::<#ty>::NEW).pakke_part_secret(#source);),
            false => quote!(#pakke::Field::<#ty>::pakke_part(#source);),
        }
    });
    let parts = quote!(#(#parts)*);

    // A default can have a secret in it, so it gets wiped like a value that's half read.
    let keep = |ty: TokenStream, value: TokenStream, guard: Option<TokenStream>| match guard {
        Some(guard) => {
            let made = quote! {
                let mut #row: #ty = #value;
                let #row = #guard;
            };
            (made, quote!(&*#row))
        }
        None => (quote!(let #row: #ty = #value;), quote!(&#row)),
    };

    let mut places = Vec::new();
    let mut whole = Vec::new();
    let mut whole_puts = Vec::new();
    let mut defaults = Vec::new();
    let mut plain_defaults = Vec::new();
    for (variant, shape) in shapes.iter().enumerate() {
        for (index, field) in active(shape).enumerate() {
            let value = match &field.missing {
                Some(Missing::Value(value)) => value.to_token_stream(),
                Some(Missing::Default) => quote!(::core::default::Default::default()),
                None if options.default.is_some() && variants.is_none() => TokenStream::new(),
                None => continue,
            };
            let (variant, index) = (
                Literal::usize_unsuffixed(variant),
                Literal::usize_unsuffixed(index),
            );
            places.push(quote!((#variant, #index)));

            let otherwise = quote!(return #result::Err(#error));
            let member = &field.name;
            if value.is_empty() {
                let value = match packed {
                    true => quote!(&#pakke::convert::copy(#row.#member)),
                    false => quote!(&#row.#member),
                };
                let (setup, put) = send(field, value, otherwise);
                whole.push(index.clone());
                whole_puts.push(quote!(#block.put(#index, |#sink| { #setup #put })?;));
                continue;
            }

            let ty = &field.ty;
            // Nobody can wipe the type of an `as`, and a literal is in the program anyway.
            let literal = matches!(&field.missing, Some(Missing::Value(Expr::Lit(_))));
            let guard = (GUARDS && field.send_as.is_none() && !literal)
                .then(|| protect(field, quote!(&mut #row), quote!(false)));
            let mut names = HashSet::new();
            let macros = names::collect(quote!(#ty #value), &mut names);
            let mut params = input.generics.type_params().map(|param| &param.ident);
            let is_plain = !macros
                && !names.contains("Self")
                && !params.any(|param| names.contains(&param.unraw().to_string()));

            let (made, value) = keep(quote!(#ty), value, guard);
            let (setup, put) = send(field, value, otherwise);
            let default = quote! {
                if #block.wants(#variant, &[#index]) {
                    #made
                    #block.put(#index, |#sink| { #setup #put })?;
                }
            };
            // A test can try these without knowing the `T`.
            if is_plain {
                plain_defaults.push(default.clone());
            }
            defaults.push(default);
        }
    }
    let (made, value) = keep(
        quote!(Self),
        quote!(::core::default::Default::default()),
        (GUARDS && !fieldless)
            .then(|| quote!(#pakke::Guard::new(&mut #row, #pakke::Encode::wipe, false))),
    );
    if !whole.is_empty() {
        defaults.push(quote! {
            if #block.wants(0, &[#(#whole),*]) {
                #made
                #(#whole_puts)*
            }
        });
    }
    if options.default.is_some() && variants.is_some() {
        places.push(quote!(#pakke::Defaults::WHOLE));
        defaults.push(quote! {
            #block.put_whole(|#sink| {
                #made
                #pakke::Encode::put_in(#value, #sink)
            })?;
        });
    }
    let only = sent_only.then(|| {
        quote!(
            const SENT_ONLY: ::core::primitive::bool = true;
        )
    });
    let skipped = shapes.iter().flat_map(|shape| &shape.members);
    let skipped = skipped.filter(|field| field.skip).map(|field| &field.ty);
    let skipped: Vec<_> = skipped.collect();
    let skips = (!skipped.is_empty()).then(|| {
        quote! {
            const SKIPS: ::core::primitive::bool = false #(|| ::core::mem::size_of::<#skipped>() > 0)*;
        }
    });
    let whole = quote!(#pakke::Defaults::WHOLE.0, #pakke::Defaults::WHOLE.1);
    let mut was: Vec<_> = options
        .was
        .iter()
        .map(|name| quote!((#whole, #name)))
        .collect();
    for (variant, names) in variants_were.iter().enumerate() {
        let variant = Literal::usize_unsuffixed(variant);
        was.extend(
            names
                .iter()
                .map(|name| quote!((#variant, #pakke::Defaults::VARIANT, #name))),
        );
    }
    for (variant, shape) in shapes.iter().enumerate() {
        let variant = Literal::usize_unsuffixed(variant);
        for (index, field) in active(shape).enumerate() {
            let index = Literal::usize_unsuffixed(index);
            was.extend(
                field
                    .was
                    .iter()
                    .map(|name| quote!((#variant, #index, #name))),
            );
        }
    }
    let was = (!was.is_empty()).then(|| {
        quote! {
            const WAS: &'static [(::core::primitive::usize, ::core::primitive::usize, &'static ::core::primitive::str)] = &[#(#was),*];
        }
    });
    let has_defaults = !sent_only && !places.is_empty();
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
                #pakke::Secret::<Self>::put(self, #sink, ::core::primitive::usize::MAX)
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
    let wiped = shapes.iter().flat_map(active).filter(|field| {
        (hidden || field.secret)
            && !Borrows::of(&field.ty).any()
            && !is_generic(&field.ty, &input.generics)
    });
    let wiped = wiped.map(|field| {
        let mut ty = field.ty.clone();
        Static.visit_type_mut(&mut ty);

        quote_spanned!(ty.span()=> const _: () = {
            #[allow(unused_imports)]
            use #pakke::{NotZeroize as _, check_wiped as __pakke_check};
            __pakke_check(#pakke::Field::<#ty>::READ, #pakke::Wiped::<#ty>::WIPED)
        };)
    });
    let open = shapes.iter().flat_map(active).filter_map(|field| {
        let wire = field.send_as.as_ref()?;
        GUARDS.then(|| convert::converted(&field.ty, wire))
    });
    let (generic, open): (Vec<_>, Vec<_>) = open.partition(|ty| is_generic(ty, &input.generics));
    let check_open = |ty: &Type| {
        quote_spanned!(ty.span()=> {
            #[allow(unused_imports)]
            use #pakke::{Open as _, check_open as __pakke_check};
            __pakke_check(#pakke::Hides::<#ty>::HIDES)
        })
    };
    let open = open.into_iter().map(|ty| {
        let mut ty = ty.clone();
        Static.visit_type_mut(&mut ty);

        let check = check_open(&ty);
        quote_spanned!(ty.span()=> const _: () = #check;)
    });
    // Only a T that has to be `Encode` for something else says if it's a secret.
    let inline = if generic.is_empty() {
        inline
    } else {
        let checks = generic.into_iter().map(check_open);
        quote!({ #(#checks;)* #inline })
    };
    let slices = shapes.iter().flat_map(active);
    let slices = slices.filter_map(|field| slice_item(field.wire()));
    let slices = slices.filter(|ty| !is_generic(ty, &input.generics));
    let slices = slices.map(|ty| {
        let mut ty = ty.clone();
        Static.visit_type_mut(&mut ty);
        quote_spanned!(ty.span()=> const _: () = #pakke::check_sent::<#ty>();)
    });
    let checks = quote!(#(#slices)* #(#wiped)* #(#open)*);
    let wipe_import = (hidden || shapes.iter().flat_map(active).any(|field| field.secret)).then(
        || quote!(#[allow(unused_imports)] use #pakke::{FieldSecret as _, Wipe as __PakkeWipe};),
    );

    let (_, _, encode_bounds) = encode_generics.split_for_impl();
    let (implementation, arguments, bounds) = generics.split_for_impl();
    // A const in the caller's scope can turn a parameter into a pattern. We shadow it unless the bounds contain macros.
    let opaque_bounds =
        macro_syntax && names::collect(quote!(#implementation #bounds), &mut HashSet::new());
    let parameter_imports = (!opaque_bounds).then(|| {
        let names = [
            &sink, &source, &tag, &secret, &walk, &error, &place, &rows, &row, &block,
        ];
        quote! {
            #[allow(unused_imports)]
            use ::core::mem::{#(drop as #names),*};
        }
    });

    let decode = if sent_only {
        quote! {
            fn get_from<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                #pakke::SentOnly::pakke_read(&#pakke::Field::<Self>::NEW, #source)
            }
        }
    } else {
        quote! {
            fn parts(#source: &mut impl #pakke::Parts) {
                #parts
            }

            #get

            #get_secret

            #generic_defaults
        }
    };

    Ok(quote! {
        #deprecated
        const _: () = {
            #parameter_imports
            #wipe_import
            #[allow(unused_imports)]
            use #pakke::{#field_list SentOnly as _};

            #checks

            #[allow(unused_variables)]
            impl #implementation #pakke::Encode for #name #arguments #encode_bounds {
                const INLINE: ::core::primitive::usize = #inline;
                const STACK: ::core::primitive::usize = #stack;
                const HANDWRITTEN: ::core::primitive::bool = false;
                const BORROWS: ::core::primitive::bool = #borrows;
                #align
                #only
                #skips
                #was
                #places

                #encode

                #[inline]
                fn #put_name<#through: #pakke::Sink>(&self, #sink: &mut #through) -> #result<(), #pakke::PakError> {
                    #[allow(unused_imports)]
                    use ::core::mem::{#(drop as #bindings),*};
                    #put
                }

                #put_block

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

/// An item outside the impl doesn't know its lifetimes.
struct Static;
impl VisitMut for Static {
    fn visit_lifetime_mut(&mut self, lifetime: &mut Lifetime) {
        *lifetime = Lifetime::new("'static", lifetime.span());
    }

    fn visit_type_fn_ptr_mut(&mut self, _: &mut syn::TypeFnPtr) {}
}

/// A struct with one of these never gets to `put_block` or `empty`, and rustc spends a lot of time on both.
/// Somebody can have a `String` of their own with only numbers in it, a list of those just goes slower.
fn is_never_numbers(ty: &Type) -> bool {
    const NAMES: [&str; 9] = [
        "String", "str", "Vec", "Option", "Box", "HashMap", "HashSet", "BTreeMap", "BTreeSet",
    ];

    let Type::Path(path) = borrowed_from(ty) else {
        return false;
    };
    let last = path.path.segments.last();
    last.is_some_and(|last| NAMES.iter().any(|name| last.ident == name))
}

/// Only when they have something deprecated in there. An allow for nothing doesn't compile with
/// `#![forbid(deprecated)]`.
fn is_deprecated(input: &DeriveInput) -> bool {
    let says_it = |attribute: &Attribute| match &attribute.meta {
        Meta::Path(path) => path.is_ident("deprecated"),
        Meta::NameValue(value) => value.path.is_ident("deprecated"),
        Meta::List(list) => {
            let allows = list.path.is_ident("allow") || list.path.is_ident("expect");
            list.path.is_ident("deprecated")
                || allows && list.tokens.to_string().contains("deprecated")
        }
    };
    let in_fields = |fields: &Fields| fields.iter().flat_map(|field| &field.attrs).any(says_it);

    input.attrs.iter().any(says_it)
        || match &input.data {
            Data::Struct(data) => in_fields(&data.fields),
            Data::Enum(data) => data
                .variants
                .iter()
                .any(|variant| variant.attrs.iter().any(says_it) || in_fields(&variant.fields)),
            Data::Union(_) => false,
        }
}

fn active(shape: &Shape) -> impl Iterator<Item = &Member> {
    shape.members.iter().filter(|field| !field.skip)
}

fn limit(field: &Member) -> TokenStream {
    match &field.max_len {
        Some(max) => quote!(const { #max }),
        None => quote!(::core::primitive::usize::MAX),
    }
}
