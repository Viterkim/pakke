use super::{Member, Missing, Options};
use std::collections::HashSet;
use syn::{
    Attribute, Ident, LitStr, Meta, Path, Token, WherePredicate, ext::IdentExt,
    punctuated::Punctuated,
};

pub fn options(attrs: &[Attribute]) -> syn::Result<Options> {
    let mut options = Options {
        krate: None,
        bound: None,
        secret: false,
        default: None,
        was: Vec::new(),
    };

    for attribute in attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("pak"))
    {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                if options.krate.is_some() {
                    return Err(meta.error("duplicate pak(crate = path)"));
                }

                options.krate = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("bound") {
                if options.bound.is_some() {
                    return Err(meta.error("duplicate pak(bound = \"...\")"));
                }

                let written: syn::LitStr = meta.value()?.parse()?;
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
            } else if meta.path.is_ident("was") {
                options.was.push(old_name(&meta.value()?.parse()?)?);
                Ok(())
            } else {
                Err(meta.error(
                    "expected pak(secret), pak(default), pak(was = \"OldName\"), pak(bound = \"...\") or pak(crate = path) on the type",
                ))
            }
        })?;
    }

    Ok(options)
}

fn old_name(written: &LitStr) -> syn::Result<LitStr> {
    let name = written.parse_with(Ident::parse_any)?.unraw();
    Ok(LitStr::new(&name.to_string(), written.span()))
}

/// The first one in a tuple was called `0`.
pub fn is_place(name: &LitStr) -> bool {
    let name = name.value();
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())
}

/// What the fields next to each other are called and what they were, or the variants.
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
            let mut before = vec![first.value()];
            let mut index = 0;
            while let Some(next) = before.get(index) {
                if next == name {
                    return Err(syn::Error::new_spanned(
                        first,
                        "a file from before they swapped names looks the same as one from today, so nobody can tell. Give one of them a new name",
                    ));
                }

                let others = names.iter().filter(|(other, _)| other == next);
                let others = others.flat_map(|(_, was)| was.iter().map(LitStr::value));
                let new: Vec<_> = others.filter(|other| !before.contains(other)).collect();
                before.extend(new);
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

pub fn is_packed(attrs: &[Attribute]) -> syn::Result<bool> {
    let mut packed = false;
    for attribute in attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("repr"))
    {
        let options = attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
        packed |= options
            .iter()
            .any(|option| option.path().is_ident("packed"));
    }
    Ok(packed)
}

pub fn field_options(attrs: &[Attribute], field: &mut Member) -> syn::Result<()> {
    let mut secret = None;
    for attribute in attrs {
        if attribute.path().is_ident("pak") {
            attribute.parse_nested_meta(|meta| {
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
                    if field.send_as.is_some() {
                        return Err(meta.error("duplicate pak(as = Type)"));
                    }

                    field.send_as = Some(meta.value()?.parse()?);
                    Ok(())
                } else if meta.path.is_ident("max_len") {
                    if field.max_len.is_some() {
                        return Err(meta.error("duplicate pak(max_len = ...)"));
                    }

                    field.max_len = Some(meta.value()?.parse()?);
                    Ok(())
                } else if meta.path.is_ident("default") {
                    if field.missing.is_some() {
                        return Err(meta.error("duplicate pak(default)"));
                    }

                    field.missing = Some(match meta.input.peek(Token![=]) {
                        true => Missing::Value(meta.value()?.parse()?),
                        false => Missing::Default,
                    });
                    Ok(())
                } else if meta.path.is_ident("was") {
                    let name: LitStr = meta.value()?.parse()?;
                    field.was.push(match is_place(&name) {
                        true => name,
                        false => old_name(&name)?,
                    });
                    Ok(())
                } else {
                    Err(meta.error(
                        "expected pak(default), pak(was = \"old_name\"), pak(skip), pak(as = Type), pak(secret) or pak(max_len = ...)",
                    ))
                }
            })?;
        }
    }

    if let Some(secret) = secret {
        check_secret(&secret)?;
        if field.skip || field.send_as.is_some() {
            return Err(syn::Error::new_spanned(
                secret,
                "pak(secret) can't be combined with pak(skip) or pak(as = Type)",
            ));
        }

        field.secret = true;
    }

    if field.skip
        && let Some(ty) = &field.send_as
    {
        return Err(syn::Error::new_spanned(
            ty,
            "a skipped field isn't sent, so remove either pak(skip) or pak(as = Type)",
        ));
    }

    if field.skip
        && let Some(max_len) = &field.max_len
    {
        return Err(syn::Error::new_spanned(
            max_len,
            "a skipped field isn't sent, so there's no length for max_len to check",
        ));
    }

    if field.skip
        && let Some(was) = field.was.first()
    {
        return Err(syn::Error::new_spanned(
            was,
            "a skipped field isn't sent, so there's nothing to find under its old name",
        ));
    }

    if field.skip && field.missing.is_some() {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "a skipped field always gets its Default, so remove either pak(skip) or pak(default)",
        ));
    }

    Ok(())
}

/// What the variant was called before.
pub fn variant_options(variant: &syn::Variant) -> syn::Result<Vec<LitStr>> {
    let mut was = Vec::new();
    let options = variant.attrs.iter();
    for attribute in options.filter(|attribute| attribute.path().is_ident("pak")) {
        attribute.parse_nested_meta(|meta| {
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
