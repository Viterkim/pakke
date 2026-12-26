use super::{
    GUARDS, Options,
    bounds::{Borrows, Half, add_whole_bounds, has_lifetime, is_generic, is_named},
    convert,
    generate::is_deprecated,
    parse::check_zeroizing,
    sent::{asked_whole, bytes_of},
};
use crate::names::Names;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote, quote_spanned};
use std::collections::HashSet;
use syn::{
    Attribute, Data, DeriveInput, Field, GenericArgument, Generics, Ident, PathArguments, Type,
    TypePath, ext::IdentExt, parse_quote, spanned::Spanned,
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
            let add = |generics: &mut Generics, half| {
                add_whole_bounds(generics, &own, wire, limited, half, pakke);
            };
            add(&mut encode_generics, Half::Encode);
            add(&mut generics, Half::Decode);
        }
    }

    let result = quote!(::core::result::Result);
    let itself: Type = parse_quote!(Self);
    let max = options.max_len.as_ref();

    let sent = convert::encode(&itself, wire, quote!(self), pakke, &tag, &sink);
    let sent = convert::hide(sent, wire, pakke);
    let (setup, value) = convert::keep(wire, quote!(#sent?), pakke, &tag, &sink);
    let put = convert::put(wire, max, &value, pakke, &sink);
    let limit = convert::limit(max);

    let most = convert::most_as(&itself, wire, max, pakke);
    let called = format!("`{}`", name.unraw());
    let most = quote!(#most.named(#called));

    let get = convert::read(wire, max, pakke, &source);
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

    let forgot = prints(wire)
        .then(|| check_said(name, &input.generics, pakke))
        .flatten();
    let mut shown = Vec::new();
    if GUARDS && prints(wire) {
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
    let sent_only = check_read([wire], &input.generics, bounded, pakke);

    let deprecated = is_deprecated(&input).then(|| quote!(#[allow(deprecated)]));
    let asked = asked_whole(name, &input.generics, options.bound.as_deref(), wire);
    let shows = asked.iter().map(|asked| &asked.ty);
    let shows = quote!(false #(|| <#shows as #pakke::Encode>::SHOWS)*);
    let bytes_type = bytes_of(
        &asked,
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
            #forgot
            #sent_only

            impl #encode_implementation #pakke::Encode for #own #encode_bounds {
                type Bytes = #bytes_type;

                const INLINE: ::core::primitive::usize = {
                    #(#generic;)*
                    #pakke::convert::inline_size(#pakke::opaque_size::<Self>())
                };
                // Half extra for the same reason as `copies` in layout.rs.
                const STACK: ::core::primitive::usize = #pakke::stack_size(
                    <Self as #pakke::Encode>::INLINE.saturating_add(<#wire as #pakke::Encode>::INLINE) / 2 * 3,
                    &[&[<#wire as #pakke::Encode>::STACK.saturating_add(1)]],
                );
                const SLOTS: #pakke::Slots = <#wire as #pakke::Encode>::SLOTS;
                const MAX_BYTES: ::core::primitive::usize = <#wire as #pakke::Encode>::MAX_BYTES;
                const MAX_ITEMS: ::core::primitive::usize = <#wire as #pakke::Encode>::MAX_ITEMS;
                const MOST: #pakke::Most = #most;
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
                    #sink.alias::<#wire>(#limit);
                }

                fn open_shape(#sink: &mut impl #pakke::Shape) {
                    if <#wire as #pakke::Encode>::SECRET {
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
                    <#wire as #pakke::Encode>::put_open(#value, #sink)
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

                    let #tag: #wire = <#wire as #pakke::Pak>::get_open(#source)?;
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

pub fn check_said(name: &Ident, generics: &Generics, pakke: &TokenStream) -> Option<TokenStream> {
    (GUARDS && generics.params.is_empty()).then(|| {
        quote! {
            const _: () = {
                #[allow(unused_imports)]
                use #pakke::{KeepsBytes as _, check_said as __pakke_check};
                __pakke_check(#pakke::Dropped::<#name>::WIPES)
            };
        }
    })
}

/// rustc only looks into a generic function when a program calls it, so without this it's an error in the middle
/// of somebody else's build.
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
        if is_ours(ty) || Borrows::of(ty).any() || has_lifetime(ty) {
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
    let generic = generic.into_iter();
    let generic: Vec<_> = generic
        .map(|ty| quote_spanned!(ty.span()=> #pakke::check_read::<#ty, false>();))
        .collect();
    let checks_all = generics.type_params().next().is_none() && !generic.is_empty();
    let generic = checks_all.then(|| {
        let (implementation, _, bounds) = generics.split_for_impl();
        quote! {
            const _: () = {
                #[allow(dead_code)]
                const fn check #implementation() #bounds {
                    #(#generic)*
                }
            };
        }
    });
    quote!(#(#plain)* #generic)
}

pub fn prints(wire: &Type) -> bool {
    let mut found = Vec::new();
    named(wire, &mut found);
    found.iter().all(|ty| is_ours(ty))
}

pub fn holds_itself(wire: &Type, name: &Ident) -> bool {
    let mut found = Vec::new();
    named(wire, &mut found);
    found.iter().any(|ty| match ty {
        Type::Path(ty) => {
            let path = &ty.path;
            let is_near = path.leading_colon.is_none() && path.segments.len() == 1;
            is_near && (is_named(path, "Self") || is_named(path, &name.to_string()))
        }
        _ => false,
    })
}

pub fn is_ours(ty: &Type) -> bool {
    let is_holder = match ty {
        Type::Path(path) => held(path).is_some(),
        _ => false,
    };
    is_holder || convert::is_primitive(ty)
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
            held(path)
                .into_iter()
                .flatten()
                .for_each(|ty| named(ty, found));
        }
        Type::Macro(_) => found.push(ty),
        _ => {}
    }
}

/// Only for types from std, in anybody else's `<>` a const looks just like a type.
fn held(path: &TypePath) -> Option<Vec<&Type>> {
    let last = path.path.segments.last()?;
    let types = match last.ident.to_string().as_str() {
        "str" | "Path" | "PathBuf" | "ArrayString" => 0,
        "Option" | "Box" | "Arc" | "Rc" | "Cow" | "Vec" | "VecDeque" | "HashSet" | "BTreeSet"
        | "ArrayVec" => 1,
        "HashMap" | "BTreeMap" | "Result" => 2,
        _ => return None,
    };

    let PathArguments::AngleBracketed(arguments) = &last.arguments else {
        return Some(Vec::new());
    };
    let held = arguments.args.iter().filter_map(|argument| match argument {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    });
    Some(held.take(types).collect())
}
