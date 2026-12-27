use super::{
    GUARDS, Options,
    bounds::{Borrows, Direction, add_whole_bounds, has_lifetime, is_generic, is_named},
    convert,
    generate::is_deprecated,
    parse::check_zeroizing,
    sent::{bytes_of, wire_sources},
};
use crate::names::Names;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote, quote_spanned};
use std::collections::HashSet;
use syn::{
    Attribute, Data, DeriveInput, Field, GenericArgument, Generics, Ident, PathArguments, Type,
    ext::IdentExt, parse_quote, spanned::Spanned,
};

pub fn expand(
    input: DeriveInput,
    options: Options,
    wire: &Type,
    pakke: &TokenStream,
) -> syn::Result<TokenStream> {
    let fields = fields(&input)?;
    fields.iter().try_for_each(|ty| check_zeroizing(ty))?;
    if let Some(lifetime) = input.generics.lifetimes().next() {
        return Err(syn::Error::new_spanned(
            lifetime,
            "whoever reads this has to own it, so pak(as = Type) can't be on a type that borrows. Put it on the field",
        ));
    }

    let mut names = Names::of(&input);
    let sink = names.binding("__pakke_sink");
    let source = names.binding("__pakke_source");
    let tag = names.binding("__pakke_tag");
    let secret = names.binding("__pakke_secret");
    let walk = names.binding("__pakke_walk");
    let through = names.binding("__PakkeThrough");
    let sent_param = names.binding("__PakkeBytes");
    let bytes = names.lifetime("__pakke_bytes");

    let name = &input.ident;
    let (_, arguments, _) = input.generics.split_for_impl();
    let own: Type = parse_quote!(#name #arguments);
    let mut encode_generics = input.generics.clone();
    let mut generics = input.generics.clone();
    match &options.bound {
        Some(bound) => {
            for generics in [&mut encode_generics, &mut generics] {
                let predicates = &mut generics.make_where_clause().predicates;
                predicates.extend(bound.iter().cloned());
            }
        }
        None => {
            let limited = options.max_len.is_some();
            add_whole_bounds(
                &mut encode_generics,
                &own,
                wire,
                limited,
                Direction::Encode,
                pakke,
            );
            add_whole_bounds(&mut generics, &own, wire, limited, Direction::Decode, pakke);
        }
    }

    let result = quote!(::core::result::Result);
    let itself: Type = parse_quote!(Self);
    let max = options.max_len.as_ref();

    let sent = convert::encode(&itself, wire, quote!(self), pakke, &tag, &sink);
    let sent = convert::hide(sent, wire, pakke);
    let (setup, value) = convert::keep(wire, quote!(#sent?), pakke, &tag, &sink);
    let put = quote!(<#wire as #pakke::Encode>::put_in(#value, #sink));
    let put = convert::put_with_max_len(wire, max, put, pakke, &sink);
    let put_open = quote!(<#wire as #pakke::Encode>::put_open(#value, #sink));
    let put_open = convert::put_with_max_len(wire, max, put_open, pakke, &sink);

    let limit = convert::limit(max);
    let limits = convert::limits_as(&itself, wire, max, pakke);
    let label = format!("`{}`", name.unraw());
    let limits = quote!(#limits.named(#label));

    let get = convert::read(wire, pakke, &source);
    let get = convert::get_with_max_len(wire, max, get, pakke, &source);
    let get_open = quote!(<#wire as #pakke::Pak>::get_open(#source));
    let get_open = convert::get_with_max_len(wire, max, get_open, pakke, &source);

    let read = convert::decode(&itself, wire, quote!(#tag), pakke, &tag, &source);
    let read = convert::hide(read, wire, pakke);
    let read = quote! {
        let #tag = #read;
        #pakke::Source::check(#source, #tag)
    };

    let wipe = GUARDS.then(|| {
        quote! {
            fn wipe(&mut self, #secret: ::core::primitive::bool) {
                #[allow(unused_imports)]
                use #pakke::Fallback as _;
                let #secret = #secret || <#wire as #pakke::Encode>::SECRET;
                ::core::mem::drop(#pakke::Guard::new(self, |_, _| {}, #secret).protect());
            }
        }
    });
    let field_list = GUARDS.then(|| quote!(FieldList as _, FieldPieces as _,));

    let plain = is_plain(wire);
    let secret_check = plain
        .then(|| check_secret_declared(name, &input.generics, pakke))
        .flatten();
    let mut shown = Vec::new();
    if GUARDS && plain {
        fields.iter().for_each(|ty| named(ty, &mut shown));
        shown.retain(|ty| !convert::is_primitive(ty));
    }
    let (generic, shown): (Vec<_>, Vec<_>) = shown
        .into_iter()
        .partition(|ty| is_generic(ty, &input.generics));
    let shown = shown.into_iter().map(|ty| {
        let check = convert::check_open(ty, &name.to_string(), pakke);
        quote_spanned!(ty.span()=> const _: () = #check;)
    });
    let generic = generic
        .into_iter()
        .map(|ty| convert::check_open(ty, &name.to_string(), pakke));

    let bounded = options.bound.is_some();
    let read_checks = check_read([wire], &input.generics, bounded, pakke);

    let deprecated = is_deprecated(&input).then(|| quote!(#[allow(deprecated)]));
    let sources = wire_sources(name, &input.generics, options.bound.as_deref(), wire);
    let (bytes_type, shows) = bytes_of(
        &sources,
        &mut encode_generics,
        &mut generics,
        &sent_param,
        pakke,
    );
    let (encode_implementation, _, encode_bounds) = encode_generics.split_for_impl();
    let (implementation, _, bounds) = generics.split_for_impl();
    let parameters = [&sink, &source, &tag, &secret, &walk];
    let parameter_imports = names.shadow(quote!(#implementation #bounds), &parameters);

    Ok(quote! {
        #deprecated
        const _: () = {
            #parameter_imports
            #[allow(unused_imports)]
            use #pakke::{#field_list SentOnly as _};

            #(#shown)*
            #secret_check
            #read_checks

            impl #encode_implementation #pakke::Encode for #own #encode_bounds {
                type Bytes = #bytes_type;

                const INLINE: ::core::primitive::usize = {
                    #(#generic;)*
                    #pakke::convert::inline_size(#pakke::opaque_size::<Self>())
                };
                // See `copies` in layout.rs.
                const STACK: ::core::primitive::usize = #pakke::stack_size(
                    <Self as #pakke::Encode>::INLINE.saturating_add(<#wire as #pakke::Encode>::INLINE) / 2 * 3,
                    &[<#wire as #pakke::Encode>::STACK.saturating_add(1)],
                );
                const SLOTS: #pakke::Slots = <#wire as #pakke::Encode>::SLOTS;
                const MAX_BYTES: ::core::primitive::usize = <#wire as #pakke::Encode>::MAX_BYTES;
                const MAX_ITEMS: ::core::primitive::usize = <#wire as #pakke::Encode>::MAX_ITEMS;
                const MOST: #pakke::Most = #limits;
                const HANDWRITTEN: ::core::primitive::bool = false;
                const SHOWS: ::core::primitive::bool = #shows;
                const SECRET: ::core::primitive::bool = <#wire as #pakke::Encode>::SECRET;
                const BORROWS: ::core::primitive::bool = <#wire as #pakke::Encode>::BORROWS;
                const DEFAULTS: &'static [(::core::primitive::usize, ::core::primitive::usize)] = <#wire as #pakke::Encode>::DEFAULTS;
                const RESETS: &'static [(::core::primitive::usize, ::core::primitive::usize)] = <#wire as #pakke::Encode>::RESETS;
                const SKIPS: ::core::primitive::bool = <#wire as #pakke::Encode>::SKIPS;
                const WAS: &'static [(::core::primitive::usize, ::core::primitive::usize, &'static ::core::primitive::str)] = <#wire as #pakke::Encode>::WAS;

                fn name() -> &'static ::core::primitive::str {
                    <#wire as #pakke::Encode>::name()
                }

                fn wire_shape(#sink: &mut impl #pakke::Shape) {
                    #sink.limit(#limit);
                    #sink.alias::<#wire>();
                }

                fn open_shape(#sink: &mut impl #pakke::Shape) {
                    if <#wire as #pakke::Encode>::SECRET {
                        #sink.limit(#limit);
                        <#wire as #pakke::Encode>::open_shape(#sink);
                    } else {
                        <Self as #pakke::Encode>::wire_shape(#sink);
                    }
                }

                fn columns(#walk: &mut dyn #pakke::Walk) {
                    <#wire as #pakke::Encode>::columns(#walk);
                }

                fn own_defaults(#sink: &mut #pakke::Defaults<'_>) -> #result<(), #pakke::PakError> {
                    <#wire as #pakke::Encode>::own_defaults(#sink)
                }

                #[inline]
                fn put_in<#through: #pakke::Sink>(&self, #sink: &mut #through) -> #result<(), #pakke::PakError> {
                    #setup
                    #put
                }

                #[inline]
                fn put_open<#through: #pakke::Sink>(&self, #sink: &mut #through) -> #result<(), #pakke::PakError> {
                    if const { !<#wire as #pakke::Encode>::SECRET } {
                        return #pakke::Encode::put_in(self, #sink);
                    }

                    #setup
                    #put_open
                }

                #wipe

                #[inline]
                fn encode_data(&self, #sink: &mut #pakke::Writer) -> #result<(), #pakke::PakError> {
                    #pakke::Encode::put_in(self, #sink)
                }
            }

            impl #implementation #pakke::Pak for #own #bounds {
                fn parts(#source: &mut impl #pakke::Parts) {
                    <#wire as #pakke::Pak>::parts(#source);
                }

                fn defaults(#sink: &mut #pakke::Defaults<'_>) -> #result<(), #pakke::PakError> {
                    <#wire as #pakke::Pak>::defaults(#sink)
                }

                fn try_field(
                    #tag: (::core::primitive::usize, ::core::primitive::usize),
                    #source: &mut #pakke::Reader<'_>,
                ) -> #result<(), #pakke::Failed> {
                    <#wire as #pakke::Pak>::try_field(#tag, #source)
                }

                #[inline]
                fn get_from<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                    let #tag: #wire = #get?;
                    #read
                }

                #[inline]
                fn get_open<#bytes, #through: #pakke::Source<#bytes>>(#source: &mut #through) -> #result<Self, #pakke::Failed> {
                    if const { !<#wire as #pakke::Encode>::SECRET } {
                        return <Self as #pakke::Pak>::get_from(#source);
                    }

                    let #tag: #wire = #get_open?;
                    #read
                }

                #[inline]
                fn decode_data(#source: &mut #pakke::Reader<'_>) -> #result<Self, #pakke::PakError> {
                    #pakke::decode_derived(#source)
                }
            }
        };
    })
}

fn fields(input: &DeriveInput) -> syn::Result<Vec<&Type>> {
    let refuse = |attributes: &[Attribute]| {
        let mut attributes = attributes.iter();
        match attributes.find(|attribute| attribute.path().is_ident("pak")) {
            Some(attribute) => Err(syn::Error::new_spanned(
                attribute,
                "the pak(as = Type) on the type sends all of it as something else, so there's nothing to say about what's in it",
            )),
            None => Ok(()),
        }
    };

    let fields: Vec<&Field> = match &input.data {
        Data::Struct(data) => data.fields.iter().collect(),
        Data::Enum(data) => {
            for variant in &data.variants {
                refuse(&variant.attrs)?;
            }
            let variants = data.variants.iter();
            variants.flat_map(|variant| &variant.fields).collect()
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "Pak supports structs and enums",
            ));
        }
    };

    for field in &fields {
        refuse(&field.attrs)?;
    }
    Ok(fields.into_iter().map(|field| &field.ty).collect())
}

pub fn check_secret_declared(
    name: &Ident,
    generics: &Generics,
    pakke: &TokenStream,
) -> Option<TokenStream> {
    (GUARDS && generics.params.is_empty()).then(|| {
        quote! {
            const _: () = {
                #[allow(unused_imports)]
                use #pakke::{KeepsBytes as _, check_secret_declared as __pakke_check};
                __pakke_check(#pakke::Dropped::<#name>::WIPES)
            };
        }
    })
}

// Check at the derive, otherwise the first decode in another crate can get the error.
pub fn check_read<'a>(
    fields: impl IntoIterator<Item = &'a Type>,
    generics: &Generics,
    bounded: bool,
    pakke: &TokenStream,
) -> TokenStream {
    if bounded {
        return TokenStream::new();
    }

    let mut found = Vec::new();
    for ty in fields {
        named(ty, &mut found);
    }

    let mut seen = HashSet::new();
    found.retain(|ty| {
        if is_builtin(ty) || Borrows::of(ty).any() || has_lifetime(ty) {
            return false;
        }

        let tokens = ty.to_token_stream();
        let mut names = HashSet::new();
        crate::names::collect(tokens.clone(), &mut names);
        !names.contains("Self") && seen.insert(tokens.to_string())
    });
    let (generic, plain): (Vec<_>, Vec<_>) =
        found.into_iter().partition(|ty| is_generic(ty, generics));

    let plain = plain.into_iter().map(|ty| {
        quote_spanned! {ty.span()=>
            const _: () = #pakke::check_read::<#ty, { <#ty as #pakke::Encode>::BORROWS }>();
        }
    });
    if generic.is_empty() || generics.type_params().next().is_some() {
        return quote!(#(#plain)*);
    }

    let generic = generic
        .into_iter()
        .map(|ty| quote_spanned!(ty.span()=> #pakke::check_read::<#ty, false>();));
    let (implementation, _, bounds) = generics.split_for_impl();
    quote! {
        #(#plain)*
        const _: () = {
            #[allow(dead_code)]
            const fn check #implementation() #bounds {
                #(#generic)*
            }
        };
    }
}

pub fn is_plain(wire: &Type) -> bool {
    let mut found = Vec::new();
    named(wire, &mut found);
    found.iter().all(|ty| is_builtin(ty))
}

pub fn contains_self(wire: &Type, name: &Ident) -> bool {
    let mut found = Vec::new();
    named(wire, &mut found);
    found.iter().any(|ty| match ty {
        Type::Path(ty) => {
            let path = &ty.path;
            let unqualified = path.leading_colon.is_none() && path.segments.len() == 1;
            unqualified && (is_named(path, "Self") || is_named(path, &name.to_string()))
        }
        _ => false,
    })
}

pub fn is_builtin(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => {
            path.path
                .segments
                .last()
                .is_some_and(|last| container_arity(&last.ident).is_some())
                || convert::is_primitive(ty)
        }
        _ => false,
    }
}

pub fn named<'a>(ty: &'a Type, found: &mut Vec<&'a Type>) {
    match ty {
        Type::Group(group) => named(&group.elem, found),
        Type::Paren(paren) => named(&paren.elem, found),
        Type::Array(array) => named(&array.elem, found),
        Type::Slice(slice) => named(&slice.elem, found),
        Type::Reference(reference) => named(&reference.elem, found),
        Type::Tuple(tuple) => tuple.elems.iter().for_each(|ty| named(ty, found)),
        Type::Path(path) => {
            found.push(ty);
            let Some(last) = path.path.segments.last() else {
                return;
            };
            let PathArguments::AngleBracketed(arguments) = &last.arguments else {
                return;
            };

            let Some(count) = container_arity(&last.ident) else {
                return;
            };
            let types = arguments.args.iter().filter_map(|argument| match argument {
                GenericArgument::Type(ty) => Some(ty),
                _ => None,
            });
            for ty in types.take(count) {
                named(ty, found);
            }
        }
        Type::Macro(_) => found.push(ty),
        _ => {}
    }
}

// Stick to known types. In Foo<N> we can't tell if N is a type or a const.
fn container_arity(name: &Ident) -> Option<usize> {
    match name.to_string().as_str() {
        "str" | "Path" | "PathBuf" | "ArrayString" => Some(0),
        "Option" | "Box" | "Arc" | "Rc" | "Cow" | "Vec" | "VecDeque" | "HashSet" | "BTreeSet"
        | "ArrayVec" => Some(1),
        "HashMap" | "BTreeMap" | "Result" => Some(2),
        _ => None,
    }
}
