use super::{
    Member, Missing, Shape,
    convert::{Conversion, conversion, item, pieces},
};
use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote};
use std::collections::{HashMap, HashSet};
use syn::visit_mut::VisitMut;
use syn::{
    GenericArgument, GenericParam, Generics, Ident, Lifetime, Path, Token, Type, TypeGroup,
    TypeParamBound, TypeParen, TypeReference, ext::IdentExt, parse_quote, parse_quote_spanned,
    punctuated::Punctuated, spanned::Spanned, visit::Visit,
};

// Rust rejects a T used only recursively, so a path that's T's only use must be another type.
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
    arguments: Vec<RecursiveArgument>,
    parameters: &'a HashSet<Ident>,
    unsized_parameters: HashSet<Ident>,
    foreign: HashSet<Module>,
    different: HashSet<String>,
    permutations: Vec<HashMap<String, Ident>>,
    unchanged: HashSet<String>,
    bounds: Vec<&'ast Type>,
    /// Maps and sets with a parameter behind a reference.
    keyed: Vec<&'ast Type>,
    mentions: usize,
    borrowed: usize,
    recursive: usize,
}

struct RecursiveArgument {
    spelling: String,
    default_uses: HashSet<String>,
}

impl<'ast> FieldBounds<'_, 'ast> {
    /// A `T: ?Sized`, and there `&T` can be a `&str`.
    fn is_unsized(&self, ty: &Type) -> bool {
        match ty {
            Type::Path(path) => path
                .path
                .get_ident()
                .is_some_and(|ident| self.unsized_parameters.contains(&ident.unraw())),
            _ => false,
        }
    }

    fn recursive_arguments(&mut self, supplied: &syn::AngleBracketedGenericArguments) {
        if supplied
            .args
            .iter()
            .map(|value| value.to_token_stream().to_string().replace("r#", ""))
            .eq(self
                .arguments
                .iter()
                .map(|argument| argument.spelling.as_str()))
        {
            return;
        }

        // Recursive calls with swapped type params need the same bounds under those names.
        if supplied.args.len() == self.arguments.len() {
            let mut renamed = HashMap::new();
            let mut number = false;
            let mut pairs = self.arguments.iter().zip(&supplied.args);
            let simple = pairs.all(|(param, value)| match value {
                GenericArgument::Type(Type::Path(path)) => {
                    let ident = path.path.get_ident().map(|ident| ident.unraw());
                    let ident = ident.filter(|ident| self.parameters.contains(ident));
                    ident
                        .map(|ident| renamed.insert(param.spelling.clone(), ident))
                        .is_some()
                }
                GenericArgument::Lifetime(lifetime) => {
                    lifetime.to_token_stream().to_string().replace("r#", "") == param.spelling
                }
                GenericArgument::Const(_) => {
                    number = true;
                    true
                }
                _ => false,
            });

            if simple {
                self.permutations.push(renamed);
                // An `[A; 2]` isn't the `[A; N]` we have a bound for, so it needs the ones below too.
                if !number {
                    return;
                }
            }
        }

        let mut uses = Vec::<HashSet<String>>::new();

        for (position, argument) in self.arguments.iter().enumerate() {
            let mut found = HashSet::new();
            let unchanged = if let Some(value) = supplied.args.get(position) {
                let tokens = value.to_token_stream();
                let unchanged = tokens.to_string().replace("r#", "") == argument.spelling;

                crate::names::collect(tokens, &mut found);
                unchanged
            } else {
                for (earlier, names) in self.arguments.iter().zip(&uses) {
                    if argument.default_uses.contains(&earlier.spelling) {
                        found.extend(names.iter().cloned());
                    }
                }

                false
            };

            if unchanged {
                self.unchanged.extend(found.iter().cloned());
            } else {
                self.different.extend(found.iter().cloned());
            }
            uses.push(found);
        }
    }

    fn parts(&mut self, ty: &'ast Type) {
        match ty {
            // A bound on what it points at is enough. Two on `&'a T` and `&'b T` and rustc can't pick one.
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
            // It takes anything.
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

            if let syn::PathArguments::AngleBracketed(arguments) = &last.arguments {
                self.recursive_arguments(arguments);
            }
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

/// They ask more of what's in them than that it can be sent.
fn is_keyed(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    let maps = ["BTreeMap", "BTreeSet", "HashMap", "HashSet"];
    maps.iter().any(|name| is_named(&path.path, name))
}

/// Gives each lifetime its own name. Two bounds that only have another lifetime and rustc can't pick one.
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

struct Rename<'a>(&'a HashMap<String, Ident>);
impl Rename<'_> {
    fn path(&self, path: &mut Path) {
        if path.leading_colon.is_none()
            && let Some(first) = path.segments.first_mut()
            && let Some(ident) = self.0.get(&first.ident.unraw().to_string())
        {
            first.ident = ident.clone();
        }
    }
}
impl VisitMut for Rename<'_> {
    fn visit_type_path_mut(&mut self, ty: &mut syn::TypePath) {
        syn::visit_mut::visit_type_path_mut(self, ty);
        if ty.qself.is_none() {
            self.path(&mut ty.path);
        }
    }

    fn visit_expr_path_mut(&mut self, expr: &mut syn::ExprPath) {
        syn::visit_mut::visit_expr_path_mut(self, expr);
        if expr.qself.is_none() {
            self.path(&mut expr.path);
        }
    }
}

fn first_bound(ty: &Type, seen: &mut HashSet<String>) -> bool {
    let spelling = ty.to_token_stream().to_string();

    // A macro or const block can expand differently at two places in the enum.
    spelling.contains(['!', '$', '{']) || seen.insert(spelling)
}

fn renamed_bounds<'a>(
    bounds: impl Iterator<Item = &'a Type>,
    permutations: &[HashMap<String, Ident>],
) -> Vec<Type> {
    renamed(bounds.cloned().collect(), permutations, |rename, ty| {
        rename.visit_type_mut(ty)
    })
}

fn renamed<T: ToTokens + Clone>(
    mut pending: Vec<T>,
    permutations: &[HashMap<String, Ident>],
    rename: impl Fn(&mut Rename<'_>, &mut T),
) -> Vec<T> {
    if permutations.is_empty() {
        return pending;
    }

    let mut variants: HashSet<String> = pending
        .iter()
        .map(|ty| ty.to_token_stream().to_string())
        .collect();
    let mut index = 0;
    while index < pending.len() {
        for permutation in permutations {
            let mut ty = pending[index].clone();
            rename(&mut Rename(permutation), &mut ty);
            if variants.insert(ty.to_token_stream().to_string()) {
                pending.push(ty);
            }
        }
        index += 1;
    }

    pending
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

/// Which of the two impls the bounds are for.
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

/// The references in a type, without the ones inside another one.
#[derive(Default)]
pub struct Borrows<'a> {
    pub references: Vec<&'a TypeReference>,
    /// One that isn't `'static`.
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
            // The references in there are what it takes, it doesn't hold one.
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

/// The `T` in a `&[T]`, also in a `&[&[T]]` or with an Option around it. Anywhere else it can be the `T` of a
/// `PhantomData`, and that never gets sent.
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

fn is_named(path: &Path, name: &str) -> bool {
    path.segments.last().is_some_and(|last| last.ident == name)
}

/// `&'a Expr` right in an `Expr`. The one who reads it has the `Expr` itself there, and that never ends.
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

/// So somebody who decodes it hears which field borrows. Nothing in the impl needs these.
pub fn readable(generics: &mut Generics, shapes: &[Shape], pakke: &TokenStream) {
    let fields = shapes.iter().flat_map(|shape| &shape.members);
    let mut seen = HashSet::new();

    for field in fields.filter(|field| !field.skip) {
        let own = Borrows::of(&field.ty);
        // With an `as` a `&'static Thing` only has to come out of the other type.
        let own = match field.send_as.is_some() && !own.lifetime {
            true => Vec::new(),
            false => own.references,
        };
        for reference in Borrows::of(field.wire()).references.into_iter().chain(own) {
            if seen.insert(reference.to_token_stream().to_string()) {
                let index = Literal::usize_unsuffixed(seen.len());
                let predicates = &mut generics.make_where_clause().predicates;
                predicates.push(
                    parse_quote!(for<'__pakke> #reference: #pakke::Readable<'__pakke, #index>),
                );
            }
        }
    }
}

/// What has to get wiped in a list. From a `Vec<T>` nobody hears that it's the `T` that can't.
fn wiped<'a>(ty: &'a Type, found: &mut Vec<&'a Type>) {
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

fn unsized_parameters(generics: &Generics) -> HashSet<Ident> {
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
        if let syn::WherePredicate::Type(predicate) = predicate
            && maybe(&predicate.bounds)
            && let Type::Path(path) = &predicate.bounded_ty
            && let Some(ident) = path.path.get_ident()
        {
            found.insert(ident.unraw());
        }
    }
    found
}

/// The parameters that don't show in any of the bytes, like the `T` of an `Id<T>` that only has it in a
/// `PhantomData<T>`, or the scale in a `Fixed<2>`. A `T::Key` says what the key is and not whose, so that
/// doesn't count.
pub fn unseen<'a>(generics: &'a Generics, shapes: &[Shape]) -> Vec<&'a GenericParam> {
    let mut seen = Seen::default();
    for field in shapes.iter().flat_map(|shape| &shape.members) {
        // One that keeps a `cache: T` for itself is the same type with any of them.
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

/// If there's a type or const parameter in it.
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

pub fn add_bounds(
    generics: &mut Generics,
    name: &Ident,
    shapes: &[Shape],
    hidden: bool,
    half: Half,
    pakke: &TokenStream,
) {
    let fields = || shapes.iter().flat_map(|shape| &shape.members);
    let is_secret = |field: &Member| field.secret || hidden && !field.skip;
    let plain = fields().all(|field| !field.skip && !is_secret(field));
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
    for field in fields() {
        uses.visit_type(&field.ty);
    }
    let mut foreign = uses.foreign;
    foreign.extend(uses.only_in.into_values().flatten());
    parameters.extend(generics.const_params().map(|p| p.ident.unraw()));

    let arguments = generics
        .params
        .iter()
        .map(|parameter| {
            let (spelling, default) = match parameter {
                syn::GenericParam::Type(p) => (
                    p.ident.unraw().to_string(),
                    p.default
                        .as_ref()
                        .map(|(_, default)| default.to_token_stream()),
                ),
                syn::GenericParam::Lifetime(p) => (
                    p.lifetime.to_token_stream().to_string().replace("r#", ""),
                    None,
                ),
                syn::GenericParam::Const(p) => (
                    p.ident.unraw().to_string(),
                    p.default
                        .as_ref()
                        .map(|(_, default)| default.to_token_stream()),
                ),
            };
            let mut default_uses = HashSet::new();

            if let Some(default) = default {
                crate::names::collect(default, &mut default_uses);
            }

            RecursiveArgument {
                spelling,
                default_uses,
            }
        })
        .collect();
    let mut walk = FieldBounds {
        name,
        arguments,
        parameters: &parameters,
        unsized_parameters: unsized_parameters(generics),
        foreign,
        different: HashSet::new(),
        permutations: Vec::new(),
        unchanged: HashSet::new(),
        bounds: Vec::new(),
        keyed: Vec::new(),
        mentions: 0,
        borrowed: 0,
        recursive: 0,
    };
    let mut limited = Vec::new();
    for field in fields().filter(|field| !field.skip) {
        let wire = field.wire();
        walk.parts(wire);

        if !field.secret
            && field.max_len.is_some()
            && let Some(&last) = walk.bounds.last()
            && std::ptr::eq(last, borrowed_from(wire))
        {
            limited.push(last);
        }
    }

    let encode = half.encode(pakke);

    let defaulted = |field: &&Member| match field.missing {
        Some(Missing::Default) => true,
        Some(Missing::Value(_)) | None => field.skip,
    };
    let skipped = fields().filter(defaulted).filter(|_| half.is_decode());
    let skipped = skipped.map(|field| &field.ty);
    let mut defaults = HashSet::new();
    for ty in renamed_bounds(skipped, &walk.permutations)
        .iter()
        .filter(|ty| first_bound(ty, &mut defaults))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: ::core::default::Default));
    }

    // The derive checks the ones without a type parameter itself.
    let mut secrets = Vec::new();
    for field in fields().filter(|field| is_secret(field) && !Borrows::of(&field.ty).any()) {
        secrets.push(&field.ty);
        wiped(&field.ty, &mut secrets);
    }
    secrets.dedup_by(|ty, before| std::ptr::eq(*ty, *before));
    secrets.retain(|ty| is_generic(ty, generics));
    let secrets = renamed_bounds(secrets.into_iter(), &walk.permutations);

    let mut secret_seen = HashSet::new();
    for ty in secrets
        .iter()
        .filter(|ty| first_bound(ty, &mut secret_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote_spanned!(ty.span()=> #ty: __PakkeWipe));
    }

    if parameters.is_empty() {
        return;
    }

    // Without these nobody sees that a `[T; 2]` can be read and wiped piece by piece.
    let mut parts = Vec::new();
    let in_pieces = fields().filter(|field| half.is_decode() && is_secret(field));
    for field in in_pieces.filter(|field| pieces(&field.ty, pakke).is_some()) {
        wiped(&field.ty, &mut parts);
    }
    parts.retain(|ty| {
        let mut names = HashSet::new();
        crate::names::collect(ty.to_token_stream(), &mut names);
        is_generic(ty, generics) && !names.contains(&walk.name.to_string())
    });
    let mut parts_seen = HashSet::new();
    for ty in renamed_bounds(parts.into_iter(), &walk.permutations)
        .iter()
        .filter(|ty| first_bound(ty, &mut parts_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: #pakke::Pak));
    }

    for field in fields().filter(|field| field.send_as.is_some()) {
        let mut ty = &field.ty;
        let mut wire = field.wire();
        while let Conversion::Option(inner, target) | Conversion::Vec(inner, target) =
            conversion(ty, wire)
        {
            ty = inner;
            wire = target;
        }

        let generic_wire = is_generic(wire, generics);
        if generic_wire || is_generic(ty, generics) {
            let mut lifetimes = Lifetimes(false);
            lifetimes.visit_type(wire);

            let text = if generic_wire || lifetimes.0 {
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
            let bound: syn::WherePredicate = parse_quote!(
                #ty: #pakke::convert::ToWire<#wire, #text> #read
            );
            let bounds = renamed(vec![bound], &walk.permutations, |rename, bound| {
                rename.visit_where_predicate_mut(bound);
            });
            generics.make_where_clause().predicates.extend(bounds);
        }
    }

    let max_len = half.max_len(pakke);
    let mut limited_seen = HashSet::new();
    for ty in renamed_bounds(limited.into_iter(), &walk.permutations)
        .iter()
        .filter(|ty| first_bound(ty, &mut limited_seen))
    {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: #max_len));
    }

    let whole = renamed_bounds(walk.bounds.iter().copied(), &walk.permutations);
    let whole = whole.into_iter().map(|ty| (ty, None));
    let keyed = renamed_bounds(walk.keyed.iter().copied(), &walk.permutations);
    let keyed = keyed.into_iter().map(|mut ty| {
        let mut loose = Loose::default();
        loose.visit_type_mut(&mut ty);
        let lifetimes = loose.0;
        (ty, Some(quote!(for<#(#lifetimes),*>)))
    });

    let mut seen = HashSet::new();
    let mut serialized = HashSet::new();
    for (ty, lifetimes) in whole.chain(keyed) {
        if !first_bound(&ty, &mut seen) {
            continue;
        }

        if !walk.unchanged.is_empty() {
            let mut used = HashSet::new();
            crate::names::collect(ty.to_token_stream(), &mut used);
            if !used.is_disjoint(&walk.different) {
                serialized.extend(used);
            }
        }

        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#lifetimes #ty: #encode));
    }
    walk.different
        .extend(walk.unchanged.intersection(&serialized).cloned());

    let different: Vec<_> = generics
        .type_params()
        .map(|parameter| &parameter.ident)
        .filter(|ident| walk.different.contains(&ident.unraw().to_string()))
        .cloned()
        .collect();
    for parameter in different {
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#parameter: #encode));
    }
}
