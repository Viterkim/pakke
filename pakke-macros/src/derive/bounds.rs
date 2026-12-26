use super::{
    Body, Member, Missing,
    convert::{Conversion, conversion, item, pieces},
};
use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote};
use std::collections::{HashMap, HashSet};
use syn::visit_mut::VisitMut;
use syn::{
    Expr, GenericArgument, GenericParam, Generics, Ident, Lifetime, Path, Token, Type, TypeGroup,
    TypeParamBound, TypeParen, TypeReference, WherePredicate, ext::IdentExt, parse_quote,
    parse_quote_spanned, punctuated::Punctuated, spanned::Spanned, visit::Visit,
};

// For an `other::Node<T>` in our own `Node<T>`. rustc rejects a T that's only used recursively, so when that's
// the only use of T it has to be another type.
type Module = (bool, Vec<Ident>);

struct ParameterUses<'a> {
    name: &'a Ident,
    parameters: &'a HashSet<Ident>,
    module: Option<Module>,
    only_in: HashMap<Ident, Option<Module>>,
    foreign: HashSet<Module>,
}
impl ParameterUses<'_> {
    fn record(&mut self, ident: &Ident) {
        let previous = self
            .only_in
            .entry(ident.clone())
            .or_insert_with(|| self.module.clone());
        if *previous != self.module {
            *previous = None;
        }
    }
}
impl<'ast> Visit<'ast> for ParameterUses<'_> {
    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        let path = &ty.path;
        if ty.qself.is_none()
            && path
                .segments
                .last()
                .is_some_and(|last| last.ident.unraw() == *self.name)
        {
            if self.module.is_none() && path.segments.len() == 1 {
                return;
            }

            if path.leading_colon.is_none()
                && path.segments.first().is_some_and(|first| {
                    first.ident == "Self" || self.parameters.contains(&first.ident.unraw())
                })
            {
                self.foreign.insert(module(path));
            } else if self.module.is_none() {
                self.module = Some(module(path));
                syn::visit::visit_type_path(self, ty);
                self.module = None;
                return;
            }
        }
        syn::visit::visit_type_path(self, ty);
    }

    fn visit_ident(&mut self, ident: &'ast Ident) {
        let ident = ident.unraw();
        if self.parameters.contains(&ident) {
            self.record(&ident);
        }
    }

    fn visit_lifetime(&mut self, _: &'ast Lifetime) {}

    fn visit_macro(&mut self, _: &'ast syn::Macro) {
        for parameter in self.parameters {
            self.record(parameter);
        }
    }
}

fn module(path: &Path) -> Module {
    (
        path.leading_colon.is_some(),
        path.segments
            .iter()
            .take(path.segments.len() - 1)
            .map(|part| part.ident.unraw())
            .collect(),
    )
}

struct FieldBounds<'a, 'ast> {
    name: Ident,
    parameters: &'a HashSet<Ident>,
    unsized_parameters: HashSet<Ident>,
    foreign: HashSet<Module>,
    bounds: Vec<&'ast Type>,
    keyed: Vec<&'ast Type>,
    mentions: usize,
    borrowed: usize,
    recursive: usize,
}

impl<'ast> FieldBounds<'_, 'ast> {
    fn is_unsized(&self, ty: &Type) -> bool {
        match ty {
            Type::Path(path) => path
                .path
                .get_ident()
                .is_some_and(|ident| self.unsized_parameters.contains(&ident.unraw())),
            _ => false,
        }
    }

    fn parts(&mut self, ty: &'ast Type) {
        match ty {
            // rustc can't pick between a bound on `&'a T` and one on `&'b T`, so put it on what's behind the reference.
            Type::Reference(reference) if !self.is_unsized(&reference.elem) => {
                let mentions = self.mentions;
                match &*reference.elem {
                    Type::Slice(slice) => self.visit_type(&slice.elem),
                    to => self.visit_type(to),
                }
                self.borrowed += self.mentions - mentions;
                self.mentions = mentions;
                return;
            }
            Type::Path(path) if is_named(&path.path, "PhantomData") => return,
            _ => {}
        }

        let (bounds, keyed) = (self.bounds.len(), self.keyed.len());
        let (mentions, borrowed) = (self.mentions, self.borrowed);
        let recursive = self.recursive;
        syn::visit::visit_type(self, ty);

        let whole = self.mentions != mentions;
        let key = self.borrowed != borrowed && is_keyed(ty);
        if self.recursive != recursive || !whole && !key {
            return;
        }

        self.bounds.truncate(bounds);
        self.keyed.truncate(keyed);
        match whole {
            true => self.bounds.push(ty),
            false => self.keyed.push(ty),
        }
    }
}
impl<'ast> Visit<'ast> for FieldBounds<'_, 'ast> {
    fn visit_type(&mut self, ty: &'ast Type) {
        if let Type::Path(path) = ty
            && path.qself.is_none()
            && let Some(last) = path.path.segments.last()
            && (path.path.is_ident("Self")
                || (last.ident.unraw() == self.name
                    && (path.path.segments.len() == 1
                        || !self.foreign.contains(&module(&path.path)))))
        {
            self.recursive += 1;
            return;
        }

        self.parts(ty);
    }

    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        let self_projection = if let Some(qself) = &ty.qself {
            matches!(&*qself.ty, Type::Path(ty) if ty.qself.is_none() && ty.path.is_ident("Self"))
        } else {
            ty.path.segments.len() > 1
                && ty
                    .path
                    .segments
                    .first()
                    .is_some_and(|part| part.ident == "Self")
        };
        if self_projection {
            self.mentions += 1;
            self.visit_path(&ty.path);
        } else {
            syn::visit::visit_type_path(self, ty);
        }
    }

    fn visit_ident(&mut self, ident: &'ast Ident) {
        if self.parameters.contains(&ident.unraw()) {
            self.mentions += 1;
        }
    }

    fn visit_macro(&mut self, _: &'ast syn::Macro) {
        self.mentions += 1;
    }
}

fn is_keyed(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    let maps = ["BTreeMap", "BTreeSet", "HashMap", "HashSet"];
    maps.iter().any(|name| is_named(&path.path, name))
}

/// rustc can't pick between two bounds that differ only in their lifetimes.
#[derive(Default)]
struct Loose(Vec<Lifetime>);
impl VisitMut for Loose {
    fn visit_lifetime_mut(&mut self, lifetime: &mut Lifetime) {
        if lifetime.ident != "static" {
            let name = format!("'__pakke_{}", self.0.len());
            *lifetime = Lifetime::new(&name, lifetime.span());
            self.0.push(lifetime.clone());
        }
    }

    fn visit_type_fn_ptr_mut(&mut self, _: &mut syn::TypeFnPtr) {}

    fn visit_type_trait_object_mut(&mut self, _: &mut syn::TypeTraitObject) {}
}

fn first_bound(ty: &Type, seen: &mut HashSet<String>) -> bool {
    let spelling = ty.to_token_stream().to_string();

    // A macro or const block can expand differently at two places in the enum.
    spelling.contains(['!', '$', '{']) || seen.insert(spelling)
}

#[derive(Default)]
struct Generic {
    names: HashSet<String>,
}
impl Visit<'_> for Generic {
    fn visit_path(&mut self, path: &Path) {
        if path.leading_colon.is_none()
            && let Some(first) = path.segments.first()
        {
            self.names.insert(first.ident.unraw().to_string());
        }

        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &syn::Macro) {
        crate::names::collect(mac.tokens.clone(), &mut self.names);
    }
}

#[derive(Clone, Copy)]
pub enum Half {
    Encode,
    Decode,
}
impl Half {
    fn is_decode(self) -> bool {
        match self {
            Self::Encode => false,
            Self::Decode => true,
        }
    }

    fn encode(self, pakke: &TokenStream) -> TokenStream {
        match self {
            Self::Encode => quote!(#pakke::Encode),
            Self::Decode => quote!(#pakke::Pak),
        }
    }

    fn max_len(self, pakke: &TokenStream) -> TokenStream {
        match self {
            Self::Encode => quote!(#pakke::MaxLen),
            Self::Decode => quote!(#pakke::GetMax),
        }
    }
}

#[derive(Default)]
pub struct Borrows<'a> {
    pub references: Vec<&'a TypeReference>,
    pub lifetime: bool,
}
impl<'a> Borrows<'a> {
    pub fn of(ty: &'a Type) -> Self {
        let mut borrows = Self::default();
        borrows.visit_type(ty);
        borrows
    }

    pub fn any(&self) -> bool {
        !self.references.is_empty()
    }
}
impl<'a> Visit<'a> for Borrows<'a> {
    fn visit_type(&mut self, ty: &'a Type) {
        match ty {
            Type::Reference(reference) => {
                self.references.push(reference);
                let mut inside = Lifetimes(false);
                inside.visit_type_reference(reference);
                self.lifetime |= inside.0;
            }
            Type::Path(path) if is_named(&path.path, "PhantomData") => {}
            Type::FnPtr(_) | Type::TraitObject(_) => {}
            _ => syn::visit::visit_type(self, ty),
        }
    }
}

pub fn borrowed_from(mut ty: &Type) -> &Type {
    while let Type::Paren(TypeParen { elem, .. })
    | Type::Group(TypeGroup { elem, .. })
    | Type::Reference(TypeReference { elem, .. }) = ty
    {
        ty = elem;
    }
    ty
}

pub fn slice_item(ty: &Type) -> Option<&Type> {
    let ty = item(ty, "option", "Option").unwrap_or(ty);
    let Type::Reference(reference) = ty else {
        return None;
    };
    match &*reference.elem {
        Type::Slice(slice) => slice_item(&slice.elem).or(Some(&slice.elem)),
        _ => None,
    }
}

struct Lifetimes(bool);
impl Visit<'_> for Lifetimes {
    fn visit_lifetime(&mut self, lifetime: &Lifetime) {
        self.0 |= lifetime.ident != "static";
    }
}

pub fn is_named(path: &Path, name: &str) -> bool {
    path.segments.last().is_some_and(|last| last.ident == name)
}

pub fn check_endless(ty: &Type, name: &Ident) -> syn::Result<()> {
    match ty {
        Type::Reference(reference) => {
            let to = borrowed_from(ty);
            if let Type::Path(path) = to
                && path.path.segments.len() == 1
                && (is_named(&path.path, "Self") || is_named(&path.path, &name.to_string()))
            {
                return Err(syn::Error::new_spanned(
                    reference,
                    "whoever reads this can't have the type right in itself, so put the reference in a Box and read it into a `Box` of the owned type",
                ));
            }
            check_endless(to, name)
        }
        Type::Tuple(tuple) => tuple
            .elems
            .iter()
            .try_for_each(|ty| check_endless(ty, name)),
        Type::Array(array) => check_endless(&array.elem, name),
        Type::Paren(TypeParen { elem, .. }) | Type::Group(TypeGroup { elem, .. }) => {
            check_endless(elem, name)
        }
        Type::Path(path) if is_named(&path.path, "Option") => {
            let Some(last) = path.path.segments.last() else {
                return Ok(());
            };
            let syn::PathArguments::AngleBracketed(arguments) = &last.arguments else {
                return Ok(());
            };
            arguments
                .args
                .iter()
                .try_for_each(|argument| match argument {
                    syn::GenericArgument::Type(ty) => check_endless(ty, name),
                    _ => Ok(()),
                })
        }
        _ => Ok(()),
    }
}

/// Doesn't look in lists. A type in there can hold this one again, and then rustc goes around in circles.
fn hidden_borrow(ty: &Type) -> Option<&Type> {
    let ty = item(ty, "option", "Option").unwrap_or(ty);
    let Type::Path(path) = ty else {
        return None;
    };
    let syn::PathArguments::AngleBracketed(arguments) = &path.path.segments.last()?.arguments
    else {
        return None;
    };

    let mut arguments = arguments.args.iter();
    let only_lifetimes = arguments.all(|argument| matches!(argument, GenericArgument::Lifetime(_)));
    (only_lifetimes && has_lifetime(ty)).then_some(ty)
}

pub fn has_lifetime(ty: &Type) -> bool {
    let mut lifetimes = Lifetimes(false);
    lifetimes.visit_type(ty);
    lifetimes.0
}

pub fn holds(ty: &Type, name: &Ident) -> bool {
    struct Holds<'n>(&'n Ident, bool);
    impl Visit<'_> for Holds<'_> {
        fn visit_path(&mut self, path: &Path) {
            let from_here = |first: &syn::PathSegment| {
                first.ident == "crate" || first.ident == "self" || first.ident == "super"
            };
            let is_near = path.leading_colon.is_none()
                && (path.segments.len() == 1 || path.segments.first().is_some_and(from_here));
            self.1 |= is_near && (is_named(path, "Self") || is_named(path, &self.0.to_string()));
            syn::visit::visit_path(self, path);
        }
    }

    let mut holds = Holds(name, false);
    holds.visit_type(ty);
    holds.1
}

/// These bounds point the decode error at the borrowed field. The impl itself doesn't need them.
pub fn readable(
    generics: &mut Generics,
    name: &Ident,
    body: &Body,
    bounded: bool,
    pakke: &TokenStream,
) {
    let mut seen = HashSet::new();

    for field in body.active() {
        let own = Borrows::of(&field.ty);
        let own = match field.send_as.is_some() && !own.lifetime {
            true => Vec::new(),
            false => own.references,
        };
        let hidden = hidden_borrow(field.wire()).filter(|ty| !bounded && !holds(ty, name));
        let references = Borrows::of(field.wire()).references.into_iter().chain(own);
        let references = references.map(ToTokens::to_token_stream);
        for ty in references.chain(hidden.map(ToTokens::to_token_stream)) {
            if seen.insert(ty.to_string()) {
                let index = Literal::usize_unsuffixed(seen.len());
                let predicates = &mut generics.make_where_clause().predicates;
                predicates
                    .push(parse_quote!(for<'__pakke> #ty: #pakke::Readable<'__pakke, #index>));
            }
        }
    }
}

pub fn wiped<'a>(ty: &'a Type, found: &mut Vec<&'a Type>) {
    let lists = [("vec", "Vec"), ("option", "Option"), ("boxed", "Box")];
    let mut lists = lists.iter();
    match ty {
        Type::Array(array) => wiped(&array.elem, found),
        Type::Slice(slice) => wiped(&slice.elem, found),
        Type::Group(group) => wiped(&group.elem, found),
        Type::Paren(paren) => wiped(&paren.elem, found),
        Type::Tuple(tuple) => tuple.elems.iter().for_each(|ty| wiped(ty, found)),
        _ => match lists.find_map(|(module, name)| item(ty, module, name)) {
            Some(item) => wiped(item, found),
            None => found.push(ty),
        },
    }
}

pub fn unsized_parameters(generics: &Generics) -> HashSet<Ident> {
    let maybe = |bounds: &Punctuated<TypeParamBound, Token![+]>| {
        bounds.iter().any(|bound| match bound {
            TypeParamBound::Trait(bound) => bound.maybe.is_some(),
            _ => false,
        })
    };
    let parameters = generics.type_params().filter(|param| maybe(&param.bounds));
    let mut found: HashSet<_> = parameters.map(|param| param.ident.unraw()).collect();

    for predicate in generics
        .where_clause
        .iter()
        .flat_map(|clause| &clause.predicates)
    {
        if let WherePredicate::Type(predicate) = predicate
            && maybe(&predicate.bounds)
            && let Type::Path(path) = &predicate.bounded_ty
            && let Some(ident) = path.path.get_ident()
        {
            found.insert(ident.unraw());
        }
    }
    found
}

/// `T::Key` doesn't count as seeing `T`, two types can have the same key.
pub fn unseen<'a, 'l>(
    generics: &'a Generics,
    body: &Body,
    limits: impl Iterator<Item = &'l Expr>,
) -> Vec<&'a GenericParam> {
    let mut seen = Seen::default();
    limits.for_each(|max| seen.visit_expr(max));
    for field in body.fields() {
        seen.visit_type(field.wire());
        if let Some(max) = &field.max_len {
            seen.visit_expr(max);
        }
    }

    let is_unseen = |param: &&GenericParam| match param {
        GenericParam::Type(param) => !seen.0.contains(&param.ident.unraw()),
        GenericParam::Const(param) => !seen.0.contains(&param.ident.unraw()),
        GenericParam::Lifetime(_) => false,
    };
    generics.params.iter().filter(is_unseen).collect()
}

#[derive(Default)]
struct Seen(HashSet<Ident>);
impl Visit<'_> for Seen {
    fn visit_type_path(&mut self, ty: &syn::TypePath) {
        if ty.qself.is_none() && !is_named(&ty.path, "PhantomData") {
            self.visit_path(&ty.path);
        }
    }

    fn visit_path(&mut self, path: &Path) {
        if let Some(ident) = path.get_ident() {
            self.0.insert(ident.unraw());
        }
        for segment in &path.segments {
            self.visit_path_arguments(&segment.arguments);
        }
    }
}

pub fn is_generic(ty: &Type, generics: &Generics) -> bool {
    let mut uses = Generic::default();
    uses.visit_type(ty);

    let types = generics.type_params().map(|param| &param.ident);
    let consts = generics.const_params().map(|param| &param.ident);
    uses.names.contains("Self")
        || types
            .chain(consts)
            .any(|name| uses.names.contains(&name.unraw().to_string()))
}

fn has_type(ty: &Type, generics: &Generics) -> bool {
    let mut uses = Generic::default();
    uses.visit_type(ty);

    let mut types = generics.type_params().map(|param| &param.ident);
    let is_there = |name: &Ident| uses.names.contains(&name.unraw().to_string());
    match uses.names.contains("Self") {
        true => types.next().is_some(),
        false => types.any(is_there),
    }
}

fn converts(
    ty: &Type,
    wire: &Type,
    generics: &Generics,
    half: Half,
    pakke: &TokenStream,
) -> WherePredicate {
    let text = if is_generic(wire, generics) || has_lifetime(wire) {
        quote!(false)
    } else {
        quote!({
            #[allow(unused_imports)]
            use #pakke::convert::Cloned as _;
            #pakke::convert::SendAs::<'static, (), #wire>::TEXT
        })
    };
    let read = half
        .is_decode()
        .then(|| quote!(+ #pakke::convert::FromWire<#wire, #text, ()>));
    parse_quote!(#ty: #pakke::convert::ToWire<#wire, #text> #read)
}

pub fn add_whole_bounds(
    generics: &mut Generics,
    ty: &Type,
    wire: &Type,
    limited: bool,
    half: Half,
    pakke: &TokenStream,
) {
    if generics.type_params().next().is_none() {
        return;
    }

    let mut bounds = vec![converts(ty, wire, generics, half, pakke)];
    if has_type(wire, generics) {
        let encode = half.encode(pakke);
        bounds.push(parse_quote!(#wire: #encode));
        if limited {
            let max_len = half.max_len(pakke);
            bounds.push(parse_quote!(#wire: #max_len));
        }
    }
    generics.make_where_clause().predicates.extend(bounds);
}

pub fn add_bounds(
    generics: &mut Generics,
    name: &Ident,
    body: &Body,
    hidden: bool,
    half: Half,
    pakke: &TokenStream,
) {
    let is_secret = |field: &Member| field.secret() || hidden && !field.skip;
    let plain = body.fields().all(|field| !field.skip && !is_secret(field));
    if generics.params.is_empty() && plain {
        return;
    }

    let mut parameters: HashSet<_> = generics.type_params().map(|p| p.ident.unraw()).collect();
    let name = name.unraw();
    let mut uses = ParameterUses {
        name: &name,
        parameters: &parameters,
        module: None,
        only_in: Default::default(),
        foreign: HashSet::new(),
    };
    for field in body.fields() {
        uses.visit_type(&field.ty);
    }
    let mut foreign = uses.foreign;
    foreign.extend(uses.only_in.into_values().flatten());
    parameters.extend(generics.const_params().map(|p| p.ident.unraw()));

    let mut walk = FieldBounds {
        name,
        parameters: &parameters,
        unsized_parameters: unsized_parameters(generics),
        foreign,
        bounds: Vec::new(),
        keyed: Vec::new(),
        mentions: 0,
        borrowed: 0,
        recursive: 0,
    };
    let mut limited = Vec::new();
    for field in body.active() {
        let wire = field.wire();
        walk.parts(wire);

        if field.max_len.is_some()
            && let Some(&last) = walk.bounds.last()
            && std::ptr::eq(last, borrowed_from(wire))
        {
            limited.push(last);
        }
    }

    let encode = half.encode(pakke);

    if half.is_decode() {
        let defaulted = body.fields().filter(|field| match field.missing {
            Some(Missing::Default) => true,
            Some(Missing::FromStruct | Missing::Value(_)) => false,
            None => field.skip || field.reset,
        });
        let mut defaults = HashSet::new();
        let types = defaulted.map(|field| &field.ty);
        for ty in types.filter(|ty| first_bound(ty, &mut defaults)) {
            generics
                .make_where_clause()
                .predicates
                .push(parse_quote!(#ty: ::core::default::Default));
        }
    }

    let mut secrets = Vec::new();
    let marked = body.fields().filter(|field| is_secret(field));
    for field in marked.filter(|field| !Borrows::of(&field.ty).any()) {
        secrets.push(&field.ty);
        wiped(&field.ty, &mut secrets);
    }
    secrets.dedup_by(|ty, before| std::ptr::eq(*ty, *before));
    secrets.retain(|ty| is_generic(ty, generics));

    let mut secret_seen = HashSet::new();
    for ty in secrets
        .iter()
        .filter(|ty| first_bound(ty, &mut secret_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote_spanned!(ty.span()=> #ty: #pakke::Wipe));
    }

    if parameters.is_empty() {
        return;
    }

    // Without these a generic `[T; 2]` still compiles, but the first T isn't wiped when reading the second fails.
    let mut parts = Vec::new();
    let in_pieces = body
        .fields()
        .filter(|field| half.is_decode() && is_secret(field));
    for field in in_pieces.filter(|field| pieces(&field.ty, pakke).is_some()) {
        wiped(&field.ty, &mut parts);
    }
    parts.retain(|ty| {
        let mut names = HashSet::new();
        crate::names::collect(ty.to_token_stream(), &mut names);
        is_generic(ty, generics) && !names.contains(&walk.name.to_string())
    });
    let mut parts_seen = HashSet::new();
    for ty in parts
        .into_iter()
        .filter(|ty| first_bound(ty, &mut parts_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: #pakke::Pak));
    }

    for field in body.fields().filter(|field| field.send_as.is_some()) {
        let mut ty = &field.ty;
        let mut wire = field.wire();
        while let Conversion::Option(inner, target) | Conversion::Vec(inner, target) =
            conversion(ty, wire)
        {
            ty = inner;
            wire = target;
        }

        if has_type(wire, generics) || has_type(ty, generics) {
            let bound = converts(ty, wire, generics, half, pakke);
            generics.make_where_clause().predicates.push(bound);
        }
    }

    let max_len = half.max_len(pakke);
    let mut limited_seen = HashSet::new();
    for ty in limited
        .into_iter()
        .filter(|ty| first_bound(ty, &mut limited_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: #max_len));
    }

    let whole = walk.bounds.into_iter().map(|ty| (ty.clone(), None));
    let keyed = walk.keyed.into_iter().map(|ty| {
        let mut ty = ty.clone();
        let mut loose = Loose::default();
        loose.visit_type_mut(&mut ty);
        let lifetimes = loose.0;
        (ty, Some(quote!(for<#(#lifetimes),*>)))
    });

    let mut seen = HashSet::new();
    for (ty, lifetimes) in whole.chain(keyed) {
        if !first_bound(&ty, &mut seen) {
            continue;
        }

        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#lifetimes #ty: #encode));
    }
}
