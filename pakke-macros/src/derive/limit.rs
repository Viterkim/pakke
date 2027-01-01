use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::{format_ident, quote, quote_spanned};
use syn::{
    Attribute, Expr, Ident, LitInt, Token, Type,
    ext::IdentExt,
    meta::ParseNestedMeta,
    parenthesized,
    parse::{ParseStream, Parser},
    spanned::Spanned,
};

const PARTS: [(&str, &str); 6] = [
    ("some", "Some"),
    ("ok", "Ok"),
    ("err", "Err"),
    ("item", "Item"),
    ("key", "Key"),
    ("value", "Value"),
];

#[derive(Clone)]
pub struct Part {
    at: TokenStream,
    span: Span,
    limit: Limit,
}

#[derive(Clone, Default)]
pub struct Limit {
    pub max_len: Option<Expr>,
    parts: Vec<Part>,
}

pub fn each_option(
    attribute: &Attribute,
    option: impl FnMut(ParseNestedMeta<'_>) -> syn::Result<()>,
) -> syn::Result<()> {
    let mut tokens: Vec<_> = attribute
        .meta
        .require_list()?
        .tokens
        .clone()
        .into_iter()
        .collect();
    for index in 1..tokens.len() {
        let inside = |token: &TokenTree| match token {
            TokenTree::Group(group) => group.delimiter() == Delimiter::Parenthesis,
            _ => false,
        };
        if inside(&tokens[index])
            && let TokenTree::Literal(number) = &tokens[index - 1]
            && number.to_string().bytes().all(|byte| byte.is_ascii_digit())
        {
            tokens[index - 1] = Ident::new(&format!("_{number}"), number.span()).into();
        }
    }
    syn::meta::parser(option).parse2(tokens.into_iter().collect())
}

fn part(name: &Ident) -> Option<TokenStream> {
    let name = name.unraw().to_string();
    if let Some((_, part)) = PARTS.iter().find(|(known, _)| *known == name) {
        let part = Ident::new(part, Span::call_site());
        return Some(quote!(#part));
    }

    let index: usize = name.strip_prefix('_')?.parse().ok()?;
    Some(quote!(Index(#index)))
}

impl Limit {
    pub fn is_empty(&self) -> bool {
        self.max_len.is_none() && self.parts.is_empty()
    }

    pub fn first(&self) -> Option<Span> {
        let part = self.parts.first().map(|part| part.span);
        self.max_len.as_ref().map(Spanned::span).or(part)
    }

    pub fn first_part(&self) -> Option<Span> {
        self.parts.first().map(|part| part.span)
    }

    pub fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<bool> {
        let Some(name) = meta.path.get_ident() else {
            return Ok(false);
        };
        if name == "max_len" {
            self.set_max_len(name, meta.value()?.parse()?)?;
            return Ok(true);
        }

        let Some(at) = part(name) else {
            return Ok(false);
        };
        self.add(at, name.span(), meta.input)?;
        Ok(true)
    }

    fn set_max_len(&mut self, name: &Ident, max: Expr) -> syn::Result<()> {
        if self.max_len.is_some() {
            return Err(syn::Error::new_spanned(
                name,
                "duplicate pak(max_len = ...)",
            ));
        }
        self.max_len = Some(max);
        Ok(())
    }

    fn add(&mut self, at: TokenStream, span: Span, input: ParseStream<'_>) -> syn::Result<()> {
        let known = at.to_string();
        if self.parts.iter().any(|part| part.at.to_string() == known) {
            return Err(syn::Error::new(
                span,
                "duplicate nested limit. Combine limits for the same item, key, value, variant or tuple field",
            ));
        }

        let inside;
        parenthesized!(inside in input);
        let limit = Self::nested(&inside)?;
        if limit.is_empty() {
            return Err(syn::Error::new(span, "expected a nested limit such as `max_len = 32`"));
        }
        self.parts.push(Part { at, span, limit });
        Ok(())
    }

    fn nested(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut limit = Self::default();
        while !input.is_empty() {
            let name = match input.peek(LitInt) {
                true => {
                    let number: LitInt = input.parse()?;
                    format_ident!("_{}", number.base10_parse::<usize>()?, span = number.span())
                }
                false => input.call(Ident::parse_any)?,
            };

            if name == "max_len" {
                input.parse::<Token![=]>()?;
                limit.set_max_len(&name, input.parse()?)?;
            } else {
                let at = part(&name).ok_or_else(|| {
                    syn::Error::new_spanned(
                        &name,
                        "expected max_len = .., item(..), key(..), value(..), some(..), ok(..), err(..) or the number of a tuple field like 1(..)",
                    )
                })?;
                limit.add(at, name.span(), input)?;
            }

            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(limit)
    }

    pub fn inside_option(&self) -> Self {
        self.named("Some").unwrap_or_else(|| self.clone())
    }

    pub fn item(&self) -> Self {
        self.named("Item").unwrap_or_default()
    }

    fn named(&self, at: &str) -> Option<Self> {
        let mut parts = self.parts.iter();
        let part = parts.find(|part| part.at.to_string() == at)?;
        Some(part.limit.clone())
    }

    pub fn each_max(&self, visit: &mut dyn FnMut(&Expr)) {
        if let Some(max) = &self.max_len {
            visit(max);
        }
        for part in &self.parts {
            part.limit.each_max(visit);
        }
    }

    fn tree(&self, pakke: &TokenStream, max: &dyn Fn(&Expr) -> TokenStream) -> TokenStream {
        let max_len = match &self.max_len {
            Some(expr) => max(expr),
            None => quote!(#pakke::Limits::NONE.max_len),
        };
        let parts = self.parts.iter().map(|part| {
            let (at, inside) = (&part.at, part.limit.tree(pakke, max));
            quote!((#pakke::Part::#at, &#inside))
        });
        quote! {
            #pakke::Limits {
                max_len: #max_len,
                parts: &[#(#parts),*],
            }
        }
    }

    pub fn tokens(&self, pakke: &TokenStream) -> TokenStream {
        let tree = self.tree(pakke, &|max| quote!({ #max }));
        quote!(const { &#tree })
    }

    pub fn optional(&self, pakke: &TokenStream) -> TokenStream {
        if self.is_empty() {
            return quote!(::core::option::Option::None);
        }
        let limits = self.tokens(pakke);
        quote!(::core::option::Option::Some(#limits))
    }

    pub fn most(&self, ty: &Type, pakke: &TokenStream) -> TokenStream {
        if self.is_empty() {
            return quote!(#pakke::Most::of::<#ty>());
        }
        let limits = self.tokens(pakke);
        quote!(#pakke::Most::within::<#ty>(#limits))
    }

    pub fn wrap(&self, run: TokenStream, pakke: &TokenStream, through: &Ident) -> TokenStream {
        if self.is_empty() {
            return run;
        }
        let limits = self.tokens(pakke);
        quote!(#pakke::Limited::limit(#through, #limits, |#through| #run))
    }

    // Use each part's span so rustc underlines the invalid part of a nested limit.
    // The local const can't use a const generic like `max_len = N`. Zero works because we only check the path.
    pub fn check(&self, ty: &Type, pakke: &TokenStream) -> TokenStream {
        let tree = self.tree(pakke, &|_| quote!(0));
        let mut checks = Vec::new();
        if let Some(max) = &self.max_len {
            checks.push(quote_spanned!(max.span()=> __PAKKE_LIMITS.check::<#ty>(&[]);));
        }
        self.check_parts(&mut Vec::new(), ty, pakke, &mut checks);

        quote!({
            const __PAKKE_LIMITS: #pakke::Limits = #tree;
            #(#checks)*
        })
    }

    fn check_parts(
        &self,
        path: &mut Vec<TokenStream>,
        ty: &Type,
        pakke: &TokenStream,
        checks: &mut Vec<TokenStream>,
    ) {
        for part in &self.parts {
            let at = &part.at;
            path.push(quote!(#pakke::Part::#at));
            checks.push(quote_spanned!(part.span=> __PAKKE_LIMITS.check::<#ty>(&[#(#path),*]);));
            part.limit.check_parts(path, ty, pakke, checks);
            path.pop();
        }
    }
}
