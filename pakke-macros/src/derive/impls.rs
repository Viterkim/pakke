use super::{
    Member, Shape, Style,
    parse::{check_was, field_options, is_place},
};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Fields, ext::IdentExt};

impl Member {
    pub fn wire(&self) -> &syn::Type {
        self.send_as.as_deref().unwrap_or(&self.ty)
    }

    pub fn label(&self) -> String {
        match &self.name {
            syn::Member::Named(name) => name.unraw().to_string(),
            syn::Member::Unnamed(index) => index.index.to_string(),
        }
    }
}

impl Shape {
    pub fn parse(fields: Fields) -> syn::Result<Self> {
        let style = match &fields {
            Fields::Named(_) => Style::Named,
            Fields::Unnamed(_) => Style::Tuple,
            Fields::Unit => Style::Unit,
        };
        let members = fields
            .into_iter()
            .enumerate()
            .map(|(index, field)| {
                let mut member = Member {
                    name: field
                        .ident
                        .map_or_else(|| syn::Member::Unnamed(index.into()), syn::Member::Named),
                    ty: field.ty,
                    skip: false,
                    secret: false,
                    max_len: None,
                    send_as: None,
                    missing: None,
                    was: Vec::new(),
                };
                field_options(&field.attrs, &mut member)?;

                Ok(member)
            })
            .collect::<syn::Result<Vec<_>>>()?;

        let names = members.iter();
        let names: Vec<_> = names.map(|member| (member.label(), &*member.was)).collect();
        check_was(&names)?;

        let mut was = members.iter().flat_map(|member| &member.was);
        if style == Style::Tuple
            && let Some(place) = was.find(|name| is_place(name))
        {
            return Err(syn::Error::new_spanned(
                place,
                "nobody can tell if a file is from before that or from today, so give the fields names first",
            ));
        }

        Ok(Self { style, members })
    }

    pub fn construct(&self, prefix: TokenStream, values: Vec<TokenStream>) -> TokenStream {
        match self.style {
            Style::Named => {
                let fields = self.members.iter().zip(values).map(|(member, value)| {
                    let name = &member.name;
                    quote!(#name: #value)
                });

                quote!(#prefix { #(#fields,)* })
            }
            Style::Tuple => quote!(#prefix(#(#values,)*)),
            Style::Unit => prefix,
        }
    }
}
