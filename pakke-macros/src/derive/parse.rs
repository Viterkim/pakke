use super::{
    Body, Member, Missing, Options, bounds::check_recursive_reference, limit::each_option,
};
use crate::names;
use quote::ToTokens;
use std::collections::HashSet;
use syn::{
    Attribute, Ident, LitStr, Path, Token, Type, WherePredicate, ext::IdentExt,
    meta::ParseNestedMeta, parse::Parse, punctuated::Punctuated,
};

fn attributes(attrs: &[Attribute]) -> impl Iterator<Item = &Attribute> {
    attrs.iter().filter(|attr| attr.path().is_ident("pak"))
}

fn value<T: Parse>(
    meta: ParseNestedMeta<'_>,
    slot: &mut Option<T>,
    duplicate: &str,
) -> syn::Result<()> {
    if slot.is_some() {
        return Err(meta.error(duplicate));
    }

    *slot = Some(meta.value()?.parse()?);
    Ok(())
}

pub fn options(attrs: &[Attribute]) -> syn::Result<Options> {
    let mut options = Options::default();

    for attribute in attributes(attrs) {
        each_option(attribute, |meta| {
            if meta.path.is_ident("crate") {
                value(meta, &mut options.krate, "duplicate pak(crate = path)")
            } else if meta.path.is_ident("bound") {
                if options.bound.is_some() {
                    return Err(meta.error("duplicate pak(bound = \"...\")"));
                }

                let written: LitStr = meta.value()?.parse()?;
                let predicates = written
                    .parse_with(Punctuated::<WherePredicate, Token![,]>::parse_terminated)?;

                options.bound = Some(predicates.into_iter().collect());
                Ok(())
            } else if meta.path.is_ident("secret") {
                if options.secret {
                    return Err(meta.error("duplicate pak(secret)"));
                }

                check_secret(&meta.path)?;
                options.secret = true;
                Ok(())
            } else if meta.path.is_ident("default") {
                if options.default.is_some() {
                    return Err(meta.error("duplicate pak(default)"));
                }

                options.default = Some(meta.path);
                Ok(())
            } else if meta.path.is_ident("reset") {
                Err(meta.error("pak(reset) goes on the field whose old value can be thrown away"))
            } else if meta.path.is_ident("was") {
                options.was.push(old_name(&meta.value()?.parse()?)?);
                Ok(())
            } else if meta.path.is_ident("as") {
                value(meta, &mut options.send_as, "duplicate pak(as = Type)")
            } else if meta.path.is_ident("remote") {
                value(meta, &mut options.remote, "duplicate pak(remote = Type)")
            } else if options.limit.parse(&meta)? {
                Ok(())
            } else if meta.path.is_ident("max_items") {
                value(
                    meta,
                    &mut options.max_items,
                    "duplicate pak(max_items = ...)",
                )
            } else if meta.path.is_ident("check") {
                value(meta, &mut options.check, "duplicate pak(check = ...)")
            } else {
                Err(meta.error(
                    "expected pak(as = Type), pak(remote = Type), pak(max_len = ...), pak(max_items = ...), pak(check = method), pak(secret), pak(default), pak(was = \"OldName\"), pak(bound = \"...\") or pak(crate = path) on the type",
                ))
            }
        })?;
    }

    check_send_as(&options)?;
    Ok(options)
}

fn check_send_as(options: &Options) -> syn::Result<()> {
    let Some(wire) = &options.send_as else {
        return match options.limit.first_part() {
            Some(part) => Err(syn::Error::new(
                part,
                "this goes on the field, on the type only pak(max_len = ...) for the whole message",
            )),
            None => Ok(()),
        };
    };

    let message = if options.secret {
        "pak(secret) can't be combined with pak(as = Type), send it as something that's a secret itself like Zeroizing<String>"
    } else if options.default.is_some() {
        "pak(default) can't be combined with pak(as = Type), it goes on the field or on the type this gets sent as"
    } else if !options.was.is_empty() {
        "nobody sees the name of a type with pak(as = Type), so there's no old one to find with pak(was)"
    } else if options.max_items.is_some() {
        "pak(max_items = ...) can't be combined with pak(as = Type), it goes on the type this gets sent as"
    } else if options.remote.is_some() {
        "pak(remote = Type) makes the conversions for a copy of a type, and pak(as = Type) needs your own"
    } else if options.check.is_some() {
        "pak(as = Type) already asks TryFrom or FromStr, so the check goes in there"
    } else {
        return Ok(());
    };
    Err(syn::Error::new_spanned(wire, message))
}

const UNUSED_DEFAULT: &str = "a secret can only be read when nothing in it changed, so pak(default) never gets used in there";

const UNUSED_RESET: &str = "a secret can only be read when nothing in it changed, so put pak(reset) on the field that holds it";

pub fn check_fields(body: &Body, name: &Ident, options: &Options) -> syn::Result<()> {
    if let Body::Enum(variants) = body {
        let siblings: Vec<_> = variants
            .iter()
            .map(|variant| (variant.name.unraw().to_string(), variant.was.as_slice()))
            .collect();
        check_was(&siblings)?;
    }

    let hidden = options.secret;
    if hidden {
        for field in body.fields() {
            if let Some(wire) = &field.send_as {
                return Err(syn::Error::new_spanned(
                    wire,
                    "pak(secret) can't be combined with pak(as = Type)",
                ));
            }
        }
        if let Some(default) = &options.default {
            return Err(syn::Error::new_spanned(default, UNUSED_DEFAULT));
        }
    }

    for field in body.active() {
        check_recursive_reference(field.wire(), name)?;
        check_zeroizing(&field.ty)?;
        if hidden && field.reset {
            return Err(syn::Error::new_spanned(&field.ty, UNUSED_RESET));
        }
        if hidden && field.missing.is_some() {
            return Err(syn::Error::new_spanned(&field.ty, UNUSED_DEFAULT));
        }
    }

    Ok(())
}

fn old_name(written: &LitStr) -> syn::Result<LitStr> {
    let name = written.parse_with(Ident::parse_any)?.unraw();
    Ok(LitStr::new(&name.to_string(), written.span()))
}

pub fn is_tuple_index(name: &LitStr) -> bool {
    let name = name.value();
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn check_was(names: &[(String, &[LitStr])]) -> syn::Result<()> {
    let mut seen = HashSet::new();
    for name in names.iter().flat_map(|(_, was)| *was) {
        if !seen.insert(name.value()) {
            return Err(syn::Error::new_spanned(
                name,
                "only one of them can have been called that",
            ));
        }
    }

    for (name, was) in names {
        for first in was.iter().filter(|was| was.value() != *name) {
            let mut aliases = vec![first.value()];
            let mut index = 0;
            while let Some(next) = aliases.get(index) {
                if next == name {
                    return Err(syn::Error::new_spanned(
                        first,
                        "a file from before they swapped names looks the same as one from today, so nobody can tell. Give one of them a new name",
                    ));
                }

                let previous = names.iter().filter(|(name, _)| name == next);
                let new: Vec<_> = previous
                    .flat_map(|(_, was)| was.iter().map(LitStr::value))
                    .filter(|alias| !aliases.contains(alias))
                    .collect();
                aliases.extend(new);
                index += 1;
            }
        }
    }
    Ok(())
}

fn check_secret(secret: &Path) -> syn::Result<()> {
    if cfg!(feature = "zeroize") {
        return Ok(());
    }

    Err(syn::Error::new_spanned(
        secret,
        "pak(secret) needs the `zeroize` feature of pakke",
    ))
}

// Without the feature, `as` could copy a `Zeroizing` into a buffer we never wipe.
pub fn check_zeroizing(ty: &Type) -> syn::Result<()> {
    if cfg!(feature = "zeroize") {
        return Ok(());
    }

    let mut names = HashSet::new();
    names::collect(ty.to_token_stream(), &mut names);
    match names.contains("Zeroizing") {
        true => Err(syn::Error::new_spanned(
            ty,
            "a Zeroizing is a secret, that needs the `zeroize` feature of pakke",
        )),
        false => Ok(()),
    }
}

pub fn field_options(attrs: &[Attribute], field: &mut Member) -> syn::Result<()> {
    let mut secret = None;
    for attribute in attributes(attrs) {
        each_option(attribute, |meta| {
            if meta.path.is_ident("skip") {
                if field.skip {
                    return Err(meta.error("duplicate pak(skip)"));
                }

                field.skip = true;
                Ok(())
            } else if meta.path.is_ident("secret") {
                if secret.is_some() {
                    return Err(meta.error("duplicate pak(secret)"));
                }

                secret = Some(meta.path);
                Ok(())
            } else if meta.path.is_ident("as") {
                value(meta, &mut field.send_as, "duplicate pak(as = Type)")
            } else if field.limit.parse(&meta)? {
                Ok(())
            } else if meta.path.is_ident("check") {
                value(meta, &mut field.check, "duplicate pak(check = ...)")
            } else if meta.path.is_ident("max_items") {
                Err(meta.error(
                    "pak(max_items = ...) counts everything in the message, so it goes on the type. For this list alone put pak(max_len = ...) on the field",
                ))
            } else if meta.path.is_ident("default") {
                if field.missing.is_some() {
                    return Err(meta.error("duplicate pak(default)"));
                }

                field.missing = Some(match meta.input.peek(Token![=]) {
                    true => Missing::Value(meta.value()?.parse()?),
                    false => Missing::Default,
                });
                Ok(())
            } else if meta.path.is_ident("reset") {
                if field.reset {
                    return Err(meta.error("duplicate pak(reset)"));
                }
                if meta.input.peek(Token![=]) {
                    return Err(meta.error(
                        "pak(reset) has no value of its own, write it like pak(default = 80, reset)",
                    ));
                }

                field.reset = true;
                Ok(())
            } else if meta.path.is_ident("was") {
                let name: LitStr = meta.value()?.parse()?;
                field.was.push(match is_tuple_index(&name) {
                    true => name,
                    false => old_name(&name)?,
                });
                Ok(())
            } else {
                Err(meta.error(
                    "expected pak(default), pak(reset), pak(was = \"old_name\"), pak(skip), pak(as = Type), pak(secret), pak(max_len = ...), pak(item(max_len = ...)) or pak(check = method)",
                ))
            }
        })?;
    }

    if let Some(secret) = secret {
        check_secret(&secret)?;
        if field.skip {
            return Err(syn::Error::new_spanned(
                secret,
                "a skipped field isn't sent, so remove either pak(skip) or pak(secret)",
            ));
        }

        field.marked = true;
    }

    if !field.skip {
        return Ok(());
    }

    if let Some(ty) = &field.send_as {
        return Err(syn::Error::new_spanned(
            ty,
            "a skipped field isn't sent, so remove either pak(skip) or pak(as = Type)",
        ));
    }

    if let Some(limit) = field.limit.first() {
        return Err(syn::Error::new(
            limit,
            "a skipped field isn't sent, so there's no length for max_len to check",
        ));
    }

    if let Some(check) = &field.check {
        return Err(syn::Error::new_spanned(
            check,
            "a skipped field isn't sent, so there's nothing to check",
        ));
    }

    if let Some(was) = field.was.first() {
        return Err(syn::Error::new_spanned(
            was,
            "a skipped field isn't sent, so there's nothing to find under its old name",
        ));
    }

    if field.reset {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "a skipped field isn't sent, so there's no old value to reset",
        ));
    }

    if field.missing.is_some() {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "a skipped field always gets its Default, so remove either pak(skip) or pak(default)",
        ));
    }

    Ok(())
}

pub fn variant_options(variant: &syn::Variant) -> syn::Result<Vec<LitStr>> {
    let mut was = Vec::new();
    for attribute in attributes(&variant.attrs) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("reset") {
                return Err(meta.error(
                    "pak(reset) goes on a field in the variant. For a variant that's gone put pak(default) on the enum",
                ));
            }
            if !meta.path.is_ident("was") {
                return Err(meta.error(
                    "expected pak(was = \"OldName\") on a variant, everything else goes on its fields or on the enum",
                ));
            }

            was.push(old_name(&meta.value()?.parse()?)?);
            Ok(())
        })?;
    }
    Ok(was)
}
