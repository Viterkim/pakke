use proc_macro_crate::{Error, FoundCrate, crate_name};
use proc_macro2::{Span, TokenStream};
use quote::quote;
use std::{env, sync::LazyLock};
use syn::{Ident, Path};

static DIRECT: LazyLock<bool> = LazyLock::new(|| {
    env::args_os().any(|arg| {
        arg.as_encoded_bytes().starts_with(b"pakke=")
            && std::path::Path::new(&arg)
                .file_name()
                .is_some_and(|file| file.as_encoded_bytes().starts_with(b"libpakke-"))
    })
});

pub fn pakke(overridden: Option<Path>) -> syn::Result<TokenStream> {
    if let Some(path) = overridden {
        return Ok(quote!(#path));
    }

    if *DIRECT {
        return Ok(quote!(::pakke));
    }

    let manifest = match crate_name("pakke") {
        Ok(FoundCrate::Itself) => return Ok(quote!(::pakke)),
        Ok(FoundCrate::Name(name)) => return root(&name),
        Err(Error::CrateNotFound { path, .. }) => path,
        Err(error) => return Err(syn::Error::new(Span::call_site(), error)),
    };

    match crate_name("aktor") {
        Ok(FoundCrate::Itself) => Ok(quote!(::aktor::pakke)),
        Ok(FoundCrate::Name(name)) => {
            let aktor = root(&name)?;
            Ok(quote!(#aktor::pakke))
        }
        Err(Error::CrateNotFound { .. }) => Err(syn::Error::new(
            Span::call_site(),
            format!(
                "neither `pakke` nor `aktor` is a dependency in `{}`\ntry #[pak(crate = path)]",
                manifest.display()
            ),
        )),
        Err(error) => Err(syn::Error::new(Span::call_site(), error)),
    }
}

fn root(name: &str) -> syn::Result<TokenStream> {
    let name = syn::parse_str::<Ident>(&format!("r#{name}"))?;
    Ok(quote!(::#name))
}
