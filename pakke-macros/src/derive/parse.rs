use super::{Member, Options};
use syn::{Attribute, Meta, Token, WherePredicate, punctuated::Punctuated};

pub fn options(attrs: &[Attribute]) -> syn::Result<Options> {
    let mut options = Options {
        krate: None,
        bound: None,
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
            } else {
                Err(meta.error("expected pak(bound = \"...\") or pak(crate = path) on the type"))
            }
        })?;
    }

    Ok(options)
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
    for attribute in attrs {
        if attribute.path().is_ident("pak") {
            attribute.parse_nested_meta(|meta| {
                if meta.path.is_ident("skip") {
                    if field.skip {
                        return Err(meta.error("duplicate pak(skip)"));
                    }

                    field.skip = true;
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
                } else {
                    Err(meta.error("expected pak(skip), pak(as = Type) or pak(max_len = ...)"))
                }
            })?;
        }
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

    Ok(())
}

pub fn check_variant(variant: &syn::Variant) -> syn::Result<()> {
    for attribute in &variant.attrs {
        if attribute.path().is_ident("pak") {
            return Err(syn::Error::new_spanned(
                attribute,
                "Pak does not support skipped variants; pak(skip) applies to fields",
            ));
        }
    }

    Ok(())
}
