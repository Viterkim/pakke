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
                Err(meta.error("put pak(reset) on the field whose old value you can discard"))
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
                "put nested limits on the field. Use pak(max_len = ...) on the type to limit the whole message",
            )),
            None => Ok(()),
        };
    };

    let message = if options.secret {
        "replace pak(secret) and pak(as = Type) with a conversion to a secret type, like pak(as = Zeroizing<String>)"
    } else if options.default.is_some() {
        "with pak(as = Type), put pak(default) on the field or on the target type"
    } else if !options.was.is_empty() {
        "pak(as = Type) omits the original type name from the saved shape, so pak(was) can't match it"
    } else if options.max_items.is_some() {
        "with pak(as = Type), put pak(max_items = ...) on the target type"
    } else if options.remote.is_some() {
        "choose pak(remote = Type) to generate conversions for your copy of Type or pak(as = Type) to use your own conversions"
    } else if options.check.is_some() {
        "with pak(as = Type), validate the value in TryFrom or FromStr and remove pak(check)"
    } else {
        return Ok(());
    };
    Err(syn::Error::new_spanned(wire, message))
}

const UNUSED_DEFAULT: &str = "Pakke requires an unchanged shape to read a secret, so pak(default) never applies inside a secret";

const UNUSED_RESET: &str = "Pakke requires an unchanged shape to read a secret, so put pak(reset) on the field containing the whole secret";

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
                "duplicate old name in pak(was). Each old name must identify a single field or variant",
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
                        "pak(was) forms a cycle. Pakke can't distinguish the old names from the new ones, so give one field or variant a fresh name",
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

// Without the zeroize feature, `as` could copy a `Zeroizing` value into a buffer Pakke never wipes.
pub fn check_zeroizing(ty: &Type) -> syn::Result<()> {
    if cfg!(feature = "zeroize") {
        return Ok(());
    }

    let mut names = HashSet::new();
    names::collect(ty.to_token_stream(), &mut names);
    match names.contains("Zeroizing") {
        true => Err(syn::Error::new_spanned(
            ty,
            "Zeroizing values are secret. Enable Pakke's `zeroize` feature",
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
                    "put pak(max_items = ...) on the type to limit the total item count in the message. Use pak(max_len = ...) on the field to limit just this list",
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
                        "pak(reset) accepts no value. Specify the default separately, as in pak(default = 80, reset)",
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
            "Pakke skips encoding this field, so remove either pak(skip) or its length limit",
        ));
    }

    if let Some(check) = &field.check {
        return Err(syn::Error::new_spanned(
            check,
            "Pakke never validates skipped fields, so remove either pak(skip) or pak(check)",
        ));
    }

    if let Some(was) = field.was.first() {
        return Err(syn::Error::new_spanned(
            was,
            "Pakke ignores old names for skipped fields, so remove either pak(skip) or pak(was)",
        ));
    }

    if field.reset {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "Pakke ignores old values for skipped fields, so remove either pak(skip) or pak(reset)",
        ));
    }

    if field.missing.is_some() {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "Pakke always uses Default::default() for a skipped field, so remove either pak(skip) or pak(default)",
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
                    "put pak(reset) on a field of the variant. To handle removed variants, put pak(default) on the enum",
                ));
            }
            if !meta.path.is_ident("was") {
                return Err(meta.error(
                    "variants only support pak(was = \"OldName\"). Put other attributes on fields or on the enum",
                ));
            }

            was.push(old_name(&meta.value()?.parse()?)?);
            Ok(())
        })?;
    }
    Ok(was)
}
