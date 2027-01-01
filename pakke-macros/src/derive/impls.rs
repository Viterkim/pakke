use super::{
    Body, Limit, Member, Missing, Shape, Style,
    parse::{check_was, field_options, is_tuple_index, variant_options},
};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, Fields, Ident, LitStr, ext::IdentExt};

impl Member {
    pub fn wire(&self) -> &syn::Type {
        self.send_as.as_deref().unwrap_or(&self.ty)
    }

    // With `as`, sent_bytes checks that the target type is already secret.
    pub fn secret(&self) -> bool {
        self.marked && self.send_as.is_none()
    }

    pub fn label(&self) -> String {
        match &self.name {
            syn::Member::Named(name) => name.unraw().to_string(),
            syn::Member::Unnamed(index) => index.index.to_string(),
        }
    }
}

impl Shape {
    fn parse(
        name: Ident,
        was: Vec<LitStr>,
        fields: Fields,
        from_struct: bool,
    ) -> syn::Result<Self> {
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
                    marked: false,
                    limit: Limit::default(),
                    check: None,
                    send_as: None,
                    missing: None,
                    reset: false,
                    was: Vec::new(),
                };
                field_options(&field.attrs, &mut member)?;
                if from_struct && !member.skip {
                    member.missing.get_or_insert(Missing::FromStruct);
                }

                Ok(member)
            })
            .collect::<syn::Result<Vec<_>>>()?;

        let names: Vec<_> = members
            .iter()
            .map(|member| (member.label(), member.was.as_slice()))
            .collect();
        check_was(&names)?;

        let mut old_names = members.iter().flat_map(|member| &member.was);
        if style == Style::Tuple
            && let Some(place) = old_names.find(|name| is_tuple_index(name))
        {
            return Err(syn::Error::new_spanned(
                place,
                "tuple indices can't distinguish old and new field positions. Give the fields names before using pak(was) with an old index",
            ));
        }

        Ok(Self {
            name,
            was,
            style,
            members,
        })
    }

    pub fn active(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|field| !field.skip)
    }

    pub fn has_active(&self) -> bool {
        self.active().next().is_some()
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

impl Body {
    pub fn parse(data: Data, name: &Ident, default: bool) -> syn::Result<Self> {
        match data {
            Data::Struct(data) => {
                let shape = Shape::parse(name.clone(), Vec::new(), data.fields, default)?;
                Ok(Self::Struct(shape))
            }
            Data::Enum(data) => {
                let variants = data
                    .variants
                    .into_iter()
                    .map(|variant| {
                        let was = variant_options(&variant)?;
                        Shape::parse(variant.ident, was, variant.fields, false)
                    })
                    .collect::<syn::Result<_>>()?;
                Ok(Self::Enum(variants))
            }
            Data::Union(_) => Err(syn::Error::new_spanned(
                name,
                "Pak supports structs and enums",
            )),
        }
    }

    pub fn shapes(&self) -> &[Shape] {
        match self {
            Self::Struct(shape) => std::slice::from_ref(shape),
            Self::Enum(variants) => variants,
        }
    }

    pub fn fields(&self) -> impl Iterator<Item = &Member> {
        self.shapes().iter().flat_map(|shape| &shape.members)
    }

    pub fn active(&self) -> impl Iterator<Item = &Member> {
        self.shapes().iter().flat_map(Shape::active)
    }

    pub fn fieldless(&self) -> bool {
        self.shapes().iter().all(|shape| shape.members.is_empty())
    }

    pub fn is_enum(&self) -> bool {
        match self {
            Self::Struct(_) => false,
            Self::Enum(_) => true,
        }
    }

    pub fn at(&self, name: &Ident, shape: &Shape, field: &Member) -> String {
        let name = name.unraw();
        let field = field.label();
        match self {
            Self::Struct(_) => format!("`{name}.{field}`"),
            Self::Enum(_) => format!("`{name}::{}.{field}`", shape.name.unraw()),
        }
    }
}
