//! Derive macro for `ToJsonSchema`: the JSON Schema of a struct or enum as serde deserializes
//! it, from its shape and its `serde` and `json_schema` attributes.

use crate::rename_rule::{RenameRule, rename_rule_from_attrs};
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{
    Attribute, DeriveInput, Error, Expr, Field, Fields, Generics, Ident, Lit, LitStr, Meta,
    Result as SynResult, Token, Type, Variant, WherePredicate,
};

/// Collects the values of `#[doc = ...]` attributes (what `///` desugars to), in order.
///
/// A value is a string literal or, as rustc allows, a macro that expands to one
/// (`include_str!`, `concat!`); both are kept as expressions and evaluated in the generated
/// code, so no doc line is dropped. List-form attributes (`#[doc(hidden)]`) carry no text and
/// are skipped.
fn doc_exprs(attrs: &[Attribute]) -> Vec<&Expr> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .filter_map(|attr| match &attr.meta {
            Meta::NameValue(nv) => Some(&nv.value),
            Meta::Path(_) | Meta::List(_) => None,
        })
        .collect()
}

/// Path of the library's run-time support for this derive (`FieldSpec`, the builders).
fn support() -> TokenStream2 {
    quote! { __json_schema_rs::reverse_code_gen::derive_support }
}

/// Builds an `Option<String>` expression from doc values through the library's non-generic
/// `doc_description` (each value trimmed, joined with `\n`, leading/trailing blank lines
/// removed; `None` when no doc text remains).
fn doc_description_expr(exprs: &[&Expr]) -> TokenStream2 {
    if exprs.is_empty() {
        return quote! { None };
    }
    let support: TokenStream2 = support();
    quote! { #support::doc_description(&[#(#exprs),*]) }
}

/// The generics of the impls for `input`: its own, with the container's
/// `#[json_schema(bound = "...")]` predicates added, else the inferred ones (see
/// [`inferred_bounds`]).
fn bounded_generics(input: &DeriveInput) -> SynResult<Generics> {
    let predicates: Vec<WherePredicate> = match str_attr(&input.attrs, "bound")? {
        Some(bound) => bound
            .parse_with(Punctuated::<WherePredicate, Token![,]>::parse_terminated)
            .map_err(|error: Error| {
                Error::new(
                    bound.span(),
                    format!("json_schema(bound = \"{}\"): {error}", bound.value()),
                )
            })?
            .into_iter()
            .collect(),
        None => inferred_bounds(&input.generics, &read_types(input)?),
    };
    let mut generics: Generics = input.generics.clone();
    if !predicates.is_empty() {
        generics.make_where_clause().predicates.extend(predicates);
    }
    Ok(generics)
}

/// `T: ToJsonSchema` for each type parameter of `generics` that `types` use, as `serde_derive`
/// bounds `T: Deserialize` (and schemars `T: JsonSchema`): a parameter only inside a
/// `PhantomData` is not bounded, and a path from a parameter (`T::Item`, `<T as Tr>::Item`) is
/// bounded whole, since its parameter need not implement the trait itself.
fn inferred_bounds(generics: &Generics, types: &[Type]) -> Vec<WherePredicate> {
    /// The bounded types found so far, in order and without repeats.
    struct Uses<'a> {
        params: Vec<&'a Ident>,
        bounded: Vec<Type>,
    }
    impl Uses<'_> {
        fn bound(&mut self, ty: Type) {
            let tokens: String = quote!(#ty).to_string();
            if !self
                .bounded
                .iter()
                .any(|bounded: &Type| quote!(#bounded).to_string() == tokens)
            {
                self.bounded.push(ty);
            }
        }

        /// Whether `ty` uses a type parameter at all.
        fn mentions_param(&self, ty: &Type) -> bool {
            let mut inner: Uses<'_> = Uses {
                params: self.params.clone(),
                bounded: Vec::new(),
            };
            inner.visit_type(ty);
            !inner.bounded.is_empty()
        }
    }
    impl<'ast> Visit<'ast> for Uses<'_> {
        fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
            if let Some(qself) = &ty.qself {
                if self.mentions_param(&qself.ty) {
                    self.bound(Type::Path(ty.clone()));
                }
                return;
            }
            let path: &syn::Path = &ty.path;
            if path.leading_colon.is_none()
                && let Some(first) = path.segments.first()
                && self.params.contains(&&first.ident)
            {
                self.bound(Type::Path(ty.clone()));
                return;
            }
            // `PhantomData<T>` is the same whatever `T` is, as serde_derive hardcodes it.
            if path
                .segments
                .last()
                .is_some_and(|segment: &syn::PathSegment| segment.ident == "PhantomData")
            {
                return;
            }
            syn::visit::visit_type_path(self, ty);
        }
    }
    let mut uses: Uses<'_> = Uses {
        params: generics
            .type_params()
            .map(|param: &syn::TypeParam| &param.ident)
            .collect(),
        bounded: Vec::new(),
    };
    if uses.params.is_empty() {
        return Vec::new();
    }
    for ty in types {
        uses.visit_type(ty);
    }
    uses.bounded
        .into_iter()
        .map(|ty: Type| syn::parse_quote!(#ty: __json_schema_rs::ToJsonSchema))
        .collect()
}

/// Every type whose `ToJsonSchema` the derive of `input` uses: the `from` / `try_from` type, the
/// field of a newtype or transparent struct, else the schema type of every field serde reads
/// (none for one with `schema_with`, which names a function).
fn read_types(input: &DeriveInput) -> SynResult<Vec<Type>> {
    if let Some(ty) = forwarded_type(&input.ident, &input.attrs)? {
        return Ok(vec![ty]);
    }
    if let Some(field) = transparent_field(&input.ident, &input.attrs, &input.data)? {
        return Ok(vec![field.ty]);
    }
    let mut types: Vec<Type> = Vec::new();
    match &input.data {
        syn::Data::Struct(data_struct) => match &data_struct.fields {
            Fields::Named(named) => named_field_types(named.named.iter(), &mut types)?,
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                types.push(unnamed.unnamed[0].ty.clone());
            }
            Fields::Unnamed(unnamed) => types.extend(
                read_tuple_fields(unnamed.unnamed.iter())?
                    .into_iter()
                    .map(|field: &Field| field.ty.clone()),
            ),
            Fields::Unit => {}
        },
        syn::Data::Enum(data_enum) => {
            for variant in read_variants(data_enum)? {
                match &variant.fields {
                    Fields::Named(named) => named_field_types(named.named.iter(), &mut types)?,
                    Fields::Unnamed(_) if skipped_newtype(variant)? => {}
                    Fields::Unnamed(unnamed) => {
                        for field in read_tuple_fields(unnamed.unnamed.iter())? {
                            types.push(schema_type(field)?);
                        }
                    }
                    Fields::Unit => {}
                }
            }
        }
        syn::Data::Union(_) => {}
    }
    Ok(types)
}

/// Pushes to `types` the schema type of each of the named `fields` serde reads that has one.
fn named_field_types<'a>(
    fields: impl Iterator<Item = &'a Field>,
    types: &mut Vec<Type>,
) -> SynResult<()> {
    for field in fields {
        if !serde_skipped(&field.attrs)? && field_str_attr(field, "schema_with")?.is_none() {
            types.push(schema_type(field)?);
        }
    }
    Ok(())
}

/// The type of value a `#[json_schema(...)]` key takes.
#[derive(Debug, Clone, Copy)]
enum ValueKind {
    /// `key = "..."`.
    String,
    /// `key`, `key = true` or `key = false`.
    Flag,
    /// `key = N`, a non-negative integer literal.
    Count,
    /// `key = N`, an integer or float literal, optionally negated.
    Number,
    /// `key = <literal>`, a string, boolean, integer or float literal.
    Default,
    /// `key = <JSON literal>`, read by [`variant_value_tokens`].
    Json,
}

const CONTAINER_KEYS: [(&str, ValueKind); 6] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
];

const NEWTYPE_KEYS: [(&str, ValueKind); 14] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("minimum", ValueKind::Number),
    ("maximum", ValueKind::Number),
    ("exclusive_minimum", ValueKind::Number),
    ("exclusive_maximum", ValueKind::Number),
    ("multiple_of", ValueKind::Number),
    ("min_length", ValueKind::Count),
    ("max_length", ValueKind::Count),
    ("pattern", ValueKind::String),
];

const UNTAGGED_ENUM_KEYS: [(&str, ValueKind); 8] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("one_of", ValueKind::Flag),
    ("flatten_single_entry", ValueKind::Flag),
];

const FIELD_KEYS: [(&str, ValueKind); 17] = [
    ("required", ValueKind::Flag),
    ("with", ValueKind::String),
    ("schema_with", ValueKind::String),
    ("description", ValueKind::String),
    ("default", ValueKind::Default),
    ("deprecated", ValueKind::Flag),
    ("minimum", ValueKind::Number),
    ("maximum", ValueKind::Number),
    ("exclusive_minimum", ValueKind::Number),
    ("exclusive_maximum", ValueKind::Number),
    ("multiple_of", ValueKind::Number),
    ("min_length", ValueKind::Count),
    ("max_length", ValueKind::Count),
    ("pattern", ValueKind::String),
    ("min_items", ValueKind::Count),
    ("max_items", ValueKind::Count),
    ("unique_items", ValueKind::Flag),
];

/// Where a `#[json_schema(...)]` attribute sits, which decides the keys it takes: exactly the
/// keys the derive reads there, so a misspelled key or one that would do nothing is an error
/// instead of a schema silently missing a keyword.
#[derive(Debug, Clone, Copy)]
enum Position {
    /// A struct with named fields, a tuple struct or a unit struct.
    Struct,
    /// A newtype struct or a `#[serde(transparent)]` struct.
    Newtype,
    /// An externally, internally or adjacently tagged enum, or a value enum.
    Enum,
    /// A `#[serde(untagged)]` enum: `one_of` and `flatten_single_entry` shape its branches.
    UntaggedEnum,
    /// A type serde reads through `#[serde(from)]` / `#[serde(try_from)]`: its schema is the
    /// source type's, so nothing but `crate` and `bound` applies.
    Forwarded,
    /// A named field of a struct or of a struct variant.
    Field,
    /// The field of a newtype or `#[serde(transparent)]` struct: the struct carries its keys.
    NewtypeField,
    /// The field of a newtype struct with `#[serde(from)]` / `#[serde(try_from)]`: the
    /// source type's schema is used, so nothing applies.
    ForwardedNewtypeField,
    /// A field of a tuple struct.
    TupleField,
    /// A field of a newtype or tuple variant.
    VariantField,
    Variant,
}

impl Position {
    fn keys(self) -> &'static [(&'static str, ValueKind)] {
        match self {
            Position::Struct | Position::Enum => &CONTAINER_KEYS,
            Position::Newtype => &NEWTYPE_KEYS,
            Position::UntaggedEnum => &UNTAGGED_ENUM_KEYS,
            Position::Forwarded => &[("crate", ValueKind::String), ("bound", ValueKind::String)],
            Position::Field => &FIELD_KEYS,
            Position::NewtypeField | Position::ForwardedNewtypeField | Position::TupleField => &[],
            Position::VariantField => &[("with", ValueKind::String)],
            Position::Variant => &[("value", ValueKind::Json)],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Position::Struct => "a struct",
            Position::Newtype => "a newtype struct",
            Position::Enum => "a tagged enum",
            Position::UntaggedEnum => "an untagged enum",
            Position::Forwarded => "a type with `#[serde(from)]` or `#[serde(try_from)]`",
            Position::Field => "a field",
            Position::NewtypeField => {
                "the field of a newtype or transparent struct, which takes no keys"
            }
            Position::ForwardedNewtypeField => {
                "the field of a type with `#[serde(from)]` or `#[serde(try_from)]`, which takes no \
                 keys (its schema is the source type's)"
            }
            Position::TupleField => "a tuple struct field, which takes no keys",
            Position::VariantField => "a tuple variant's field",
            Position::Variant => "an enum variant",
        }
    }
}

/// Where `key` applies, for the error on a key that is valid at another position: the
/// positions that take it, in plural (empty when none does).
fn places_taking(key: &str) -> Vec<&'static str> {
    let takes = |position: Position| position.keys().iter().any(|(name, _)| *name == key);
    let mut places: Vec<&'static str> = Vec::new();
    if takes(Position::Struct) {
        places.extend(["structs", "enums"]);
    } else {
        if takes(Position::Newtype) {
            places.push("newtype structs");
        }
        if takes(Position::UntaggedEnum) {
            places.push("untagged enums");
        }
    }
    if takes(Position::Field) {
        places.push("named fields");
    } else if takes(Position::VariantField) {
        places.push("tuple variant fields");
    }
    if takes(Position::Variant) {
        places.push("enum variants");
    }
    places
}

/// The error for the key `key`, which `position` does not take: where it applies when it is
/// valid elsewhere (else, for a likely typo, the closest key here), and the keys `position`
/// takes.
fn unknown_key(key: &Ident, position: Position) -> Error {
    let written: String = key.unraw().to_string();
    let names: Vec<&str> = position.keys().iter().map(|(name, _)| *name).collect();
    let places: Vec<&str> = places_taking(&written);
    let mut message: String = if places.is_empty() {
        let suggestion: String = closest_key(&written, &names)
            .map_or_else(String::new, |name: &str| {
                format!(" (did you mean `{name}`?)")
            });
        format!(
            "unknown json_schema key `{written}` on {}{suggestion}",
            position.name()
        )
    } else {
        format!(
            "json_schema key `{written}` does not apply to {}; it applies to {}",
            position.name(),
            and_list(&places)
        )
    };
    if !names.is_empty() {
        message.push_str("; expected ");
        message.push_str(&one_of(&names));
    }
    Error::new_spanned(key, message)
}

/// `items` joined as prose: `a`, `a and b`, `a, b and c`.
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// The name in `names` nearest to `written` by [`edit_distance`] (the first on a tie), if it is
/// near enough to be a typo of it: at most one edit per three characters.
fn closest_key<'a>(written: &str, names: &[&'a str]) -> Option<&'a str> {
    let limit: usize = written.chars().count().max(3) / 3;
    names
        .iter()
        .map(|name: &&str| (edit_distance(written, name), *name))
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

/// The optimal string alignment distance between `a` and `b`: the fewest insertions, deletions,
/// substitutions and swaps of two adjacent characters that turn one into the other.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // Rows i - 2, i - 1 and i of the distance table.
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        current[0] = i;
        for j in 1..=b.len() {
            let cost: usize = usize::from(a[i - 1] != b[j - 1]);
            let mut distance: usize = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                distance = distance.min(before[j - 2] + 1);
            }
            current[j] = distance;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// The arguments of one `#[json_schema(...)]` attribute.
fn json_schema_metas(attr: &Attribute) -> SynResult<Punctuated<Meta, Token![,]>> {
    attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
}

/// The `key` argument of the `#[json_schema(...)]` attributes in `attrs`, if present (a key
/// appears at most once: [`check_attrs`] rejects a repeat).
fn json_schema_arg(attrs: &[Attribute], key: &str) -> SynResult<Option<Meta>> {
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        if let Some(meta) = json_schema_metas(attr)?
            .into_iter()
            .find(|meta: &Meta| meta.path().is_ident(key))
        {
            return Ok(Some(meta));
        }
    }
    Ok(None)
}

/// An error at `meta`'s value (or at `meta` when it has none).
fn value_error(meta: &Meta, message: String) -> Error {
    match meta {
        Meta::NameValue(nv) => Error::new_spanned(&nv.value, message),
        Meta::Path(_) | Meta::List(_) => Error::new_spanned(meta, message),
    }
}

/// `expr` without the invisible groups around it: a `macro_rules!` fragment (`$t:literal`,
/// `$e:expr`) reaches a derive inside one, or several when macros nest.
fn ungrouped(mut expr: &Expr) -> &Expr {
    while let Expr::Group(group) = expr {
        expr = &group.expr;
    }
    expr
}

/// [`ungrouped`] for a type (`$t:ty`), also without the parentheses around it (`(Option<u8>)`).
fn ungrouped_type(mut ty: &Type) -> &Type {
    while let Type::Group(syn::TypeGroup { elem, .. }) | Type::Paren(syn::TypeParen { elem, .. }) =
        ty
    {
        ty = elem;
    }
    ty
}

/// The string literal of `key = "..."`.
fn string_value<'a>(meta: &'a Meta, key: &str) -> SynResult<&'a LitStr> {
    if let Meta::NameValue(nv) = meta
        && let Expr::Lit(syn::ExprLit {
            lit: Lit::Str(lit), ..
        }) = ungrouped(&nv.value)
    {
        return Ok(lit);
    }
    Err(value_error(
        meta,
        format!("json_schema({key} = ...) requires a string literal"),
    ))
}

/// The boolean of a flag: the bare `key` means true, `key = true` or `key = false` says which,
/// and any other form (`key = "yes"`, `key(...)`) is an error.
fn flag_value(meta: &Meta, key: &str) -> SynResult<bool> {
    match meta {
        Meta::Path(_) => Ok(true),
        Meta::NameValue(nv) => match ungrouped(&nv.value) {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Bool(b), ..
            }) => Ok(b.value()),
            other => Err(Error::new_spanned(
                other,
                format!("json_schema({key} = ...) requires a boolean literal (true or false)"),
            )),
        },
        Meta::List(list) => Err(Error::new_spanned(
            list,
            format!("json_schema({key}) takes no arguments; write `{key}` or `{key} = true`"),
        )),
    }
}

/// The non-negative integer of `key = N`.
fn count_value(meta: &Meta, key: &str) -> SynResult<u64> {
    if let Meta::NameValue(nv) = meta
        && let Expr::Lit(syn::ExprLit {
            lit: Lit::Int(lit), ..
        }) = ungrouped(&nv.value)
    {
        return lit.base10_parse();
    }
    Err(value_error(
        meta,
        format!("json_schema({key} = ...) requires a non-negative integer literal"),
    ))
}

/// The integer or float literal of `key = N`, optionally negated, as written.
fn number_value(meta: &Meta, key: &str) -> SynResult<NumericLiteral> {
    match meta {
        Meta::NameValue(nv) => numeric_literal(&nv.value, key),
        Meta::Path(_) | Meta::List(_) => Err(value_error(
            meta,
            format!("json_schema({key} = ...) requires an integer or float literal"),
        )),
    }
}

/// `default = <literal>` as a constant expression of the library's `DefaultLiteral`: a
/// string, a boolean, or an integer or float literal (optionally negated), kept exact
/// (`18446744073709551615`, `-5`, `2.5`).
fn default_value(meta: &Meta) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let error = || {
        value_error(
            meta,
            "json_schema(default = ...) requires a string, integer, float, or bool literal"
                .to_string(),
        )
    };
    let Meta::NameValue(nv) = meta else {
        return Err(error());
    };
    let expr: &Expr = ungrouped(&nv.value);
    if let Expr::Lit(expr_lit) = expr {
        match &expr_lit.lit {
            Lit::Str(lit) => return Ok(quote! { #support::DefaultLiteral::String(#lit) }),
            Lit::Bool(lit) => return Ok(quote! { #support::DefaultLiteral::Bool(#lit) }),
            _ => {}
        }
    }
    let number: TokenStream2 = numeric_literal(expr, "default")
        .map_err(|_| error())?
        .to_literal_tokens();
    Ok(quote! { #support::DefaultLiteral::Number(#number) })
}

/// Checks that `meta`'s value has the type `kind` asks for.
fn check_value(meta: &Meta, key: &str, kind: ValueKind) -> SynResult<()> {
    match kind {
        ValueKind::String => string_value(meta, key).map(drop),
        ValueKind::Flag => flag_value(meta, key).map(drop),
        ValueKind::Count => count_value(meta, key).map(drop),
        ValueKind::Number => number_value(meta, key).map(drop),
        ValueKind::Default => default_value(meta).map(drop),
        ValueKind::Json => Ok(()),
    }
}

/// Add `error` to `errors`, the errors found so far (each becomes its own compile error).
fn push_error(errors: &mut Option<Error>, error: Error) {
    match errors {
        Some(all) => all.combine(error),
        None => *errors = Some(error),
    }
}

/// Checks the `#[json_schema(...)]` attributes in `attrs` at `position`: each key is one the
/// position takes (at its span otherwise), appears once, and has a value of its type.
fn check_attrs(attrs: &[Attribute], position: Position, errors: &mut Option<Error>) {
    let mut seen: Vec<Ident> = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        let metas: Punctuated<Meta, Token![,]> = match json_schema_metas(attr) {
            Ok(metas) => metas,
            Err(error) => {
                push_error(errors, error);
                continue;
            }
        };
        for meta in &metas {
            let Some(key) = meta.path().get_ident() else {
                push_error(
                    errors,
                    Error::new_spanned(meta.path(), "expected a json_schema key, not a path"),
                );
                continue;
            };
            let Some((name, kind)) = position
                .keys()
                .iter()
                .find(|(name, _)| key == name)
                .copied()
            else {
                push_error(errors, unknown_key(key, position));
                continue;
            };
            if seen.contains(key) {
                push_error(
                    errors,
                    Error::new_spanned(key, format!("json_schema key `{name}` given twice")),
                );
                continue;
            }
            seen.push(key.clone());
            if let Err(error) = check_value(meta, name, kind) {
                push_error(errors, error);
            }
        }
    }
}

/// Checks every `#[json_schema(...)]` attribute of `input` (container, fields, variants) against
/// the keys its position takes, reporting every problem at once.
fn check_input_attrs(input: &DeriveInput) -> SynResult<()> {
    let mut errors: Option<Error> = None;
    let forwarded: bool = serde_str(&input.attrs, "from")?.is_some()
        || serde_str(&input.attrs, "try_from")?.is_some();
    match &input.data {
        syn::Data::Struct(data_struct) => {
            let newtype: bool = serde_has(&input.attrs, "transparent")?
                || matches!(&data_struct.fields, Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1);
            let container: Position = if forwarded {
                Position::Forwarded
            } else if newtype {
                Position::Newtype
            } else {
                Position::Struct
            };
            check_attrs(&input.attrs, container, &mut errors);
            let field_position: Position = match &data_struct.fields {
                _ if newtype && forwarded => Position::ForwardedNewtypeField,
                _ if newtype => Position::NewtypeField,
                Fields::Unnamed(_) => Position::TupleField,
                Fields::Named(_) | Fields::Unit => Position::Field,
            };
            for field in &data_struct.fields {
                check_attrs(&field.attrs, field_position, &mut errors);
            }
        }
        syn::Data::Enum(data_enum) => {
            let container: Position = if forwarded {
                Position::Forwarded
            } else if serde_has(&input.attrs, "untagged")? {
                Position::UntaggedEnum
            } else {
                Position::Enum
            };
            check_attrs(&input.attrs, container, &mut errors);
            for variant in &data_enum.variants {
                if let Err(error) = variant_value_tokens(variant) {
                    push_error(&mut errors, error);
                }
                let field_position: Position = match &variant.fields {
                    Fields::Named(_) => Position::Field,
                    Fields::Unnamed(_) | Fields::Unit => Position::VariantField,
                };
                for field in &variant.fields {
                    check_attrs(&field.attrs, field_position, &mut errors);
                }
            }
        }
        // `expand_body` rejects a union.
        syn::Data::Union(_) => {}
    }
    errors.map_or(Ok(()), Err)
}

/// The string literal of the `key = "..."` argument in `attrs`, if present.
fn str_attr(attrs: &[Attribute], key: &str) -> SynResult<Option<LitStr>> {
    json_schema_arg(attrs, key)?
        .map(|meta: Meta| string_value(&meta, key).cloned())
        .transpose()
}

fn container_title(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "title")?.map(|lit: LitStr| lit.value()))
}

fn container_id(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "id")?.map(|lit: LitStr| lit.value()))
}

/// Builds the container's `Option<String>` description expression: `description = "..."` from
/// the `#[json_schema(...)]` attribute if present, else the `///` doc comments (see
/// [`doc_description_expr`]). The attribute takes precedence; a blank one is no description.
fn container_description(attrs: &[Attribute]) -> SynResult<TokenStream2> {
    if let Some(lit) = str_attr(attrs, "description")? {
        let support: TokenStream2 = support();
        return Ok(quote! { #support::doc_description(&[#lit]) });
    }
    Ok(doc_description_expr(&doc_exprs(attrs)))
}

fn container_comment(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "comment")?.map(|lit: LitStr| lit.value()))
}

/// A numeric attribute value, kept exactly as written: integers stay integers.
#[derive(Debug, Clone, Copy)]
enum NumericLiteral {
    Unsigned(u64),
    Signed(i64),
    Float(f64),
}

impl NumericLiteral {
    /// A constant expression of the library's `NumberLiteral` for this value, which converts
    /// to a `serde_json::Number` at run time (`None` for a float that is not finite).
    fn to_literal_tokens(self) -> TokenStream2 {
        let support: TokenStream2 = support();
        match self {
            NumericLiteral::Unsigned(n) => {
                let lit = proc_macro2::Literal::u64_suffixed(n);
                quote! { #support::NumberLiteral::Unsigned(#lit) }
            }
            NumericLiteral::Signed(i64::MIN) => {
                quote! { #support::NumberLiteral::Signed(i64::MIN) }
            }
            NumericLiteral::Signed(n) => {
                let lit = proc_macro2::Literal::i64_suffixed(n.abs());
                if n < 0 {
                    quote! { #support::NumberLiteral::Signed(-#lit) }
                } else {
                    quote! { #support::NumberLiteral::Signed(#lit) }
                }
            }
            NumericLiteral::Float(f) => {
                let lit = proc_macro2::Literal::f64_suffixed(f.abs());
                if f.is_sign_negative() {
                    quote! { #support::NumberLiteral::Float(-#lit) }
                } else {
                    quote! { #support::NumberLiteral::Float(#lit) }
                }
            }
        }
    }
}

/// Reads an integer or float literal, optionally negated (`-5`, `1.5`), as written.
fn numeric_literal(expr: &Expr, key: &str) -> SynResult<NumericLiteral> {
    let error = || {
        Error::new_spanned(
            expr,
            format!("json_schema({key} = ...) requires an integer or float literal"),
        )
    };
    let (negative, lit): (bool, &Lit) = match ungrouped(expr) {
        Expr::Lit(expr_lit) => (false, &expr_lit.lit),
        Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Neg(_),
            expr: inner,
            ..
        }) => match ungrouped(inner) {
            Expr::Lit(expr_lit) => (true, &expr_lit.lit),
            _ => return Err(error()),
        },
        _ => return Err(error()),
    };
    // syn reads `-5` in an attribute value as one negative literal (digits `-5`), and `-(5)`
    // style input as a negation of a literal: both are negative.
    match lit {
        Lit::Int(lit_int) => {
            let digits: &str = lit_int.base10_digits();
            let (negative, magnitude): (bool, &str) = match digits.strip_prefix('-') {
                Some(rest) => (!negative, rest),
                None => (negative, digits),
            };
            let magnitude: u64 = magnitude
                .parse()
                .map_err(|e| Error::new_spanned(expr, format!("json_schema({key} = ...): {e}")))?;
            if !negative {
                return Ok(NumericLiteral::Unsigned(magnitude));
            }
            let value: i64 = 0_i64.checked_sub_unsigned(magnitude).ok_or_else(|| {
                Error::new_spanned(expr, format!("json_schema({key} = ...) is below i64::MIN"))
            })?;
            Ok(NumericLiteral::Signed(value))
        }
        Lit::Float(lit_float) => {
            let value: f64 = lit_float.base10_parse()?;
            Ok(NumericLiteral::Float(if negative { -value } else { value }))
        }
        _ => Err(error()),
    }
}

/// Extracts a numeric value (integer or float literal, optionally negated) from
/// `#[json_schema(key = N)]` on a field, exactly as written.
fn field_numeric_attr(field: &Field, key: &str) -> SynResult<Option<NumericLiteral>> {
    json_schema_arg(&field.attrs, key)?
        .map(|meta: Meta| number_value(&meta, key))
        .transpose()
}

/// A constant `Option<NumberLiteral>` expression for the numeric attribute `key`, `None` when
/// absent.
fn field_number_literal(field: &Field, key: &str) -> SynResult<TokenStream2> {
    Ok(field_numeric_attr(field, key)?.map_or_else(
        || quote! { None },
        |literal: NumericLiteral| {
            let tokens: TokenStream2 = literal.to_literal_tokens();
            quote! { Some(#tokens) }
        },
    ))
}

/// An `Option<serde_json::Number>` expression for the numeric attribute `key`, `None` when
/// absent.
fn field_number_expr(field: &Field, key: &str) -> SynResult<TokenStream2> {
    let literal: TokenStream2 = field_number_literal(field, key)?;
    let support: TokenStream2 = support();
    Ok(quote! {
        ::core::option::Option::<#support::NumberLiteral>::and_then(
            #literal,
            #support::NumberLiteral::to_number,
        )
    })
}

/// Extracts an integer value (u64) from `#[json_schema(key = N)]` on a field.
fn field_u64_attr(field: &Field, key: &str) -> SynResult<Option<u64>> {
    json_schema_arg(&field.attrs, key)?
        .map(|meta: Meta| count_value(&meta, key))
        .transpose()
}

fn field_min_items(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "min_items")
}

fn field_max_items(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "max_items")
}

fn field_min_length(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "min_length")
}

fn field_max_length(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "max_length")
}

/// Extracts a string value from `#[json_schema(key = "value")]` on a field.
fn field_str_attr(field: &Field, key: &str) -> SynResult<Option<String>> {
    Ok(str_attr(&field.attrs, key)?.map(|lit: LitStr| lit.value()))
}

fn field_pattern(field: &Field) -> SynResult<Option<String>> {
    field_str_attr(field, "pattern")
}

/// `#[json_schema(deprecated)]` (or `deprecated = true` / `false`) on a field.
fn field_deprecated(field: &Field) -> SynResult<bool> {
    json_schema_flag(&field.attrs, "deprecated")
}

/// Extracts `default = <literal>` from a field's `#[json_schema(...)]` attribute (see
/// [`default_value`]).
fn field_default(field: &Field) -> SynResult<Option<TokenStream2>> {
    json_schema_arg(&field.attrs, "default")?
        .map(|meta: Meta| default_value(&meta))
        .transpose()
}

/// One argument of a `#[serde(...)]` attribute: its name and, for the arguments whose string this
/// derive reads, that string.
struct SerdeArg {
    name: String,
    value: Option<String>,
}

/// The string of the serde argument `name = "..."`; any other value is an error at the value.
fn serde_string(meta: &syn::meta::ParseNestedMeta, name: &str) -> SynResult<String> {
    let expr: Expr = meta.value()?.parse()?;
    if let Expr::Lit(syn::ExprLit {
        lit: Lit::Str(lit), ..
    }) = ungrouped(&expr)
    {
        return Ok(lit.value());
    }
    Err(Error::new_spanned(
        &expr,
        format!("serde({name} = ...) requires a string literal"),
    ))
}

/// The arguments of every `#[serde(...)]` attribute in `attrs`, in order.
///
/// Each argument whose value this derive reads takes the forms serde takes, and any other form is
/// an error, never an argument silently without its value. The arguments whose value it does not
/// use (`bound(...)`, `default = "f"`) are skipped in every form; serde itself validates them.
fn serde_args(attrs: &[Attribute]) -> SynResult<Vec<SerdeArg>> {
    let mut args: Vec<SerdeArg> = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            let name: String = meta.path.get_ident().map_or_default(ToString::to_string);
            let mut value: Option<String> = None;
            match name.as_str() {
                // `rename(serialize = "a", deserialize = "b")`: the deserialize values name what
                // serde reads.
                "rename" if meta.input.peek(syn::token::Paren) => {
                    return meta.parse_nested_meta(|inner| {
                        let written: String = serde_string(&inner, "rename")?;
                        if inner.path.is_ident("deserialize") {
                            args.push(SerdeArg {
                                name: name.clone(),
                                value: Some(written),
                            });
                        }
                        Ok(())
                    });
                }
                "rename" | "alias" | "tag" | "content" | "from" | "try_from" => {
                    value = Some(serde_string(&meta, &name)?);
                }
                // Flags take no value: one left unread is an error.
                "flatten"
                | "untagged"
                | "transparent"
                | "deny_unknown_fields"
                | "other"
                | "skip"
                | "skip_deserializing" => {}
                _ if meta.input.peek(Token![=]) => {
                    let _: Expr = meta.value()?.parse()?;
                }
                _ if meta.input.peek(syn::token::Paren) => {
                    let content;
                    syn::parenthesized!(content in meta.input);
                    let _: TokenStream2 = content.parse()?;
                }
                _ => {}
            }
            args.push(SerdeArg { name, value });
            Ok(())
        })?;
    }
    Ok(args)
}

/// The string value of `#[serde(key = "...")]` in `attrs`, if present.
fn serde_str(attrs: &[Attribute], key: &str) -> SynResult<Option<String>> {
    Ok(serde_args(attrs)?
        .into_iter()
        .find(|arg| arg.name == key)
        .and_then(|arg| arg.value))
}

/// Every other name serde reads the field or variant `name` (as serde names it) by, in order, as
/// string literals: each `alias`, and each `rename(deserialize = "...")` after the first (which is
/// its name). serde keeps the names in a set, so a repeated one, or `name` itself, counts once.
fn serde_aliases(
    attrs: &[Attribute],
    name: &str,
    span: proc_macro2::Span,
) -> SynResult<Vec<LitStr>> {
    let mut named: bool = false;
    let mut aliases: Vec<String> = Vec::new();
    for arg in serde_args(attrs)? {
        let is_alias: bool =
            arg.name == "alias" || (arg.name == "rename" && std::mem::replace(&mut named, true));
        if let Some(alias) = arg.value.filter(|_| is_alias)
            && alias != name
            && !aliases.contains(&alias)
        {
            aliases.push(alias);
        }
    }
    Ok(aliases
        .iter()
        .map(|alias: &String| LitStr::new(alias, span))
        .collect())
}

/// Whether `attrs` carry the serde argument `name` (`flatten`, `default`, `default = "f"`).
fn serde_has(attrs: &[Attribute], name: &str) -> SynResult<bool> {
    Ok(serde_args(attrs)?.iter().any(|arg| arg.name == name))
}

/// Whether serde never reads `attrs`' field or variant (`skip`, `skip_deserializing`).
fn serde_skipped(attrs: &[Attribute]) -> SynResult<bool> {
    Ok(serde_has(attrs, "skip")? || serde_has(attrs, "skip_deserializing")?)
}

/// The fields of a tuple struct or tuple variant that serde reads, in order: one element each.
/// A field serde never reads (`skip`, `skip_deserializing`) takes no element; serde fills it in
/// from its default. A newtype keeps its one field whatever its attributes (see
/// [`skipped_newtype`]).
fn read_tuple_fields<'a>(fields: impl Iterator<Item = &'a Field>) -> SynResult<Vec<&'a Field>> {
    let mut read: Vec<&Field> = Vec::new();
    for field in fields {
        if !serde_skipped(&field.attrs)? {
            read.push(field);
        }
    }
    Ok(read)
}

/// How many of the tuple fields serde reads, `read` (see [`read_tuple_fields`]), an array must
/// hold: one past the last without a default. serde reads the elements in order and, once the
/// array runs out, fills in each remaining field from its default (its own `#[serde(default)]`, or
/// the tuple struct's when `container_default`) or rejects the array (`serde_derive`'s
/// `expr_is_missing_seq`).
fn required_tuple_len(read: &[&Field], container_default: bool) -> SynResult<usize> {
    if container_default {
        return Ok(0);
    }
    let mut required: usize = 0;
    for (index, field) in read.iter().enumerate() {
        if !serde_has(&field.attrs, "default")? {
            required = index + 1;
        }
    }
    Ok(required)
}

/// Whether `variant` is a newtype variant whose field serde never reads: `serde_derive` reads it as
/// a unit variant (its `effective_style`). A newtype struct ignores `skip` on its field.
fn skipped_newtype(variant: &Variant) -> SynResult<bool> {
    Ok(match &variant.fields {
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            serde_skipped(&unnamed.unnamed[0].attrs)?
        }
        _ => false,
    })
}

/// Whether `attrs` set the boolean `#[json_schema(...)]` argument `flag` (see [`flag_value`]).
fn json_schema_flag(attrs: &[Attribute], flag: &str) -> SynResult<bool> {
    json_schema_arg(attrs, flag)?.map_or(Ok(false), |meta: Meta| flag_value(&meta, flag))
}

/// Returns the JSON property key for a field, as serde names it: its `rename`, else its name
/// (without `r#`) under the container's `rename_all` rule.
fn field_property_key(field: &Field, rule: Option<RenameRule>) -> SynResult<String> {
    if let Some(renamed) = serde_str(&field.attrs, "rename")? {
        return Ok(renamed);
    }
    let ident = field.ident.as_ref().ok_or_else(|| {
        Error::new_spanned(
            field,
            "ToJsonSchema derive only supports named struct fields",
        )
    })?;
    let name: String = ident.unraw().to_string();
    Ok(rule.map_or(name.clone(), |rule: RenameRule| rule.apply_to_field(&name)))
}

/// Whether `ty` is a path whose last segment is `Option` (`Option<T>`, `std::option::Option<T>`).
fn is_option_type(ty: &Type) -> bool {
    last_segment_is(ty, "Option")
}

/// Std's wrappers that serde reads as the type they hold, so an absent key reaches it.
const WRAPPERS: [&str; 8] = [
    "Box", "Rc", "Arc", "Cow", "Cell", "RefCell", "Mutex", "RwLock",
];

/// Whether serde reads a field of type `ty` when its key is absent, judged by its name: an
/// `Option` or a `Nullable`, in any of the [`WRAPPERS`]. For a field whose schema is not its
/// type's, so the type may have no `ToJsonSchema` to ask.
fn name_reads_absent(ty: &Type) -> bool {
    let mut ty: &Type = ty;
    while WRAPPERS.iter().any(|name: &&str| last_segment_is(ty, name)) {
        let inner: &Type = optional_inner_type(ty);
        if std::ptr::eq(inner, ty) {
            return false;
        }
        ty = inner;
    }
    is_option_type(ty) || last_segment_is(ty, "Nullable")
}

/// Whether `ty` is a path whose last segment is `name` (`Nullable`, `json_schema_rs::Nullable`).
fn last_segment_is(ty: &Type, name: &str) -> bool {
    let Type::Path(type_path) = ungrouped_type(ty) else {
        return false;
    };
    type_path
        .path
        .segments
        .last()
        .is_some_and(|seg| seg.ident == name)
}

/// Returns the serde name of an enum variant: its `rename`, else its name under the
/// container's `rename_all` rule.
fn variant_external_name(variant: &Variant, rule: Option<RenameRule>) -> SynResult<String> {
    if let Some(renamed) = serde_str(&variant.attrs, "rename")? {
        return Ok(renamed);
    }
    let name: String = variant.ident.unraw().to_string();
    Ok(rule.map_or(name.clone(), |rule: RenameRule| {
        rule.apply_to_variant(&name)
    }))
}

/// The tokens of `#[json_schema(value = <JSON literal>)]` on an enum variant, if present.
///
/// The value is any JSON literal in `serde_json::json!` syntax (`"x"`, `1`, `-3`, `1.5`,
/// `true`, `null`, `[1, 2]`, `{"a": 1}`), so the tokens up to the next top-level comma are
/// kept as written and expanded through `json!` in the generated code. `value` is the only
/// argument a variant takes; any other is an error, as is a second `value`.
fn variant_value_tokens(variant: &Variant) -> SynResult<Option<TokenStream2>> {
    let mut found: Option<TokenStream2> = None;
    for attr in &variant.attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        attr.parse_args_with(|input: syn::parse::ParseStream| {
            while !input.is_empty() {
                let key: Ident = input.call(Ident::parse_any)?;
                if key != "value" {
                    return Err(unknown_key(&key, Position::Variant));
                }
                if found.is_some() {
                    return Err(Error::new_spanned(
                        &key,
                        "json_schema key `value` given twice",
                    ));
                }
                input.parse::<Token![=]>()?;
                let mut tokens: TokenStream2 = TokenStream2::new();
                while !input.is_empty() && !input.peek(Token![,]) {
                    tokens.extend(std::iter::once(input.parse::<proc_macro2::TokenTree>()?));
                }
                if tokens.is_empty() {
                    return Err(Error::new_spanned(
                        &key,
                        "json_schema(value = ...) requires a JSON literal",
                    ));
                }
                found = Some(tokens);
                if !input.is_empty() {
                    input.parse::<Token![,]>()?;
                }
            }
            Ok(())
        })?;
    }
    Ok(found)
}

/// The first type argument of `ty`'s last path segment, else `ty` itself: the `T` of
/// `Option<T>` or `Cow<'static, T>`.
fn optional_inner_type(ty: &Type) -> &Type {
    let Type::Path(type_path) = ungrouped_type(ty) else {
        return ty;
    };
    let path = &type_path.path;
    let Some(seg) = path.segments.last() else {
        return ty;
    };
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return ty;
    };
    args.args
        .iter()
        .find_map(|arg: &syn::GenericArgument| match arg {
            syn::GenericArgument::Type(inner) => Some(inner),
            _ => None,
        })
        .unwrap_or(ty)
}

/// The container-level `#[json_schema(...)]` values every derived type carries, as
/// expressions for the generated `JsonSchema` fields.
struct ContainerExprs {
    title: TokenStream2,
    description: TokenStream2,
    comment: TokenStream2,
    id_expr: TokenStream2,
    id: Option<String>,
}

/// Reads `title`, `description` (or doc comments), `comment` and `id` from a container.
fn container_exprs(attrs: &[Attribute]) -> SynResult<ContainerExprs> {
    let optional_string = |value: Option<&String>| -> TokenStream2 {
        value.map_or_else(
            || quote! { None },
            |v| {
                let lit = LitStr::new(v, proc_macro2::Span::call_site());
                quote! { Some(#lit.to_string()) }
            },
        )
    };
    let id: Option<String> = container_id(attrs)?;
    Ok(ContainerExprs {
        title: optional_string(container_title(attrs)?.as_ref()),
        description: container_description(attrs)?,
        comment: optional_string(container_comment(attrs)?.as_ref()),
        id_expr: optional_string(id.as_ref()),
        id,
    })
}

/// The `#[derive(ToJsonSchema)]` expansion, inside `const _: () = { ... };` with the library
/// imported as `__json_schema_rs` from its `#[json_schema(crate = "...")]` path (default
/// `::json_schema_rs`), as serde does for its own `crate` attribute: every path in the
/// expansion goes through that one import.
pub fn expand_to_json_schema(input: DeriveInput) -> SynResult<TokenStream2> {
    check_input_attrs(&input)?;
    let krate: syn::Path = crate_path(&input.attrs)?;
    let body: TokenStream2 = expand_body(input)?;
    Ok(quote! {
        const _: () = {
            use #krate as __json_schema_rs;
            #body
        };
    })
}

/// The path of the library for a derive on an item with `attrs`: its
/// `#[json_schema(crate = "path")]`, else `::json_schema_rs`.
pub(crate) fn crate_path(attrs: &[Attribute]) -> SynResult<syn::Path> {
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        let mut found: Option<syn::Path> = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                let value: LitStr = meta.value()?.parse()?;
                found = Some(value.parse().map_err(|_| {
                    Error::new(
                        value.span(),
                        format!("`{}` is not a Rust path", value.value()),
                    )
                })?);
            } else if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                let content;
                syn::parenthesized!(content in meta.input);
                let _: TokenStream2 = content.parse()?;
            }
            Ok(())
        })?;
        if let Some(path) = found {
            return Ok(path);
        }
    }
    Ok(syn::parse_quote!(::json_schema_rs))
}

fn expand_body(input: DeriveInput) -> SynResult<TokenStream2> {
    let generics: Generics = bounded_generics(&input)?;
    let name: Ident = input.ident;
    let attrs: &[Attribute] = &input.attrs;
    let target: (&Ident, &Generics) = (&name, &generics);

    if let Some(ty) = forwarded_type(&name, attrs)? {
        return Ok(forwarding_impl(&name, &generics, &ty));
    }
    if let Some(field) = transparent_field(&name, attrs, &input.data)? {
        return expand_newtype_to_json_schema(target, attrs, &field, true);
    }

    if let syn::Data::Enum(data_enum) = &input.data {
        return expand_enum_to_json_schema(target, attrs, data_enum);
    }

    let syn::Data::Struct(data_struct) = &input.data else {
        return Err(Error::new_spanned(
            name,
            "ToJsonSchema derive only supports structs and enums",
        ));
    };
    let container: ContainerExprs = container_exprs(attrs)?;
    let support: TokenStream2 = support();
    let denies: bool = serde_has(attrs, "deny_unknown_fields")?;
    let mut flattened_keys: Option<TokenStream2> = None;
    let schema_expr: TokenStream2 = match &data_struct.fields {
        Fields::Named(named) => {
            let rule: Option<RenameRule> = rename_rule_from_attrs(attrs, "rename_all")?;
            let spec: TokenStream2 = object_spec(
                &name.to_string(),
                named.named.iter(),
                rule,
                serde_has(attrs, "default")?,
                denies,
            )?;
            flattened_keys = Some(
                if let Some((keys, alias_groups)) = struct_taken_keys(named.named.iter(), rule)? {
                    flattened_keys_literal(&keys, &alias_groups, (false, None), denies)
                } else {
                    quote! {
                        #support::object_flattened_keys(
                            visiting,
                            <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                            const { &#spec },
                        )
                    }
                },
            );
            quote! {
                #support::object_schema(generator, const { &#spec })
            }
        }
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            return expand_newtype_to_json_schema(target, attrs, &unnamed.unnamed[0], false);
        }
        Fields::Unnamed(unnamed) => {
            let read: Vec<&Field> = read_tuple_fields(unnamed.unnamed.iter())?;
            let required: usize = required_tuple_len(&read, serde_has(attrs, "default")?)?;
            let items: Vec<&Type> = read.iter().map(|field: &&Field| &field.ty).collect();
            quote! {
                #support::tuple_schema(
                    generator,
                    const { &[#(<#items as __json_schema_rs::ToJsonSchema>::json_schema_with),*] },
                    #required,
                )
            }
        }
        // A unit struct deserializes from `null` (and, from a buffered copy, from an empty
        // object or array).
        Fields::Unit => quote! {
            #support::unit_struct_schema(generator)
        },
    };
    let body: TokenStream2 = with_container(&container, &schema_expr);
    Ok(named_type_impl(
        target,
        container.id.as_deref(),
        &body,
        None,
        flattened_keys.as_ref(),
        None,
    ))
}

/// An adjacently tagged enum's `(tag, content)` keys, the names and aliases of the variants
/// serde reads, and whether one is `#[serde(other)]` (see `AdjacentContent`).
type Adjacent<'a> = ((&'a str, &'a str), Vec<LitStr>, bool);

/// A constant `FlattenedKeys` of `keys`, with the names of each aliased field `alias_groups`,
/// taking only the first found when `first_only`, of the adjacently tagged enum `adjacent`,
/// with no nested enum, of a type that is `#[serde(deny_unknown_fields)]` when `denies` (it
/// takes its keys out of the map, so it never sees another one).
fn flattened_keys_literal(
    keys: &[LitStr],
    alias_groups: &[Vec<LitStr>],
    (first_only, adjacent): (bool, Option<Adjacent<'_>>),
    denies: bool,
) -> TokenStream2 {
    let support: TokenStream2 = support();
    let content: TokenStream2 = adjacent.map_or_else(
        || quote! { ::core::option::Option::None },
        |((tag, content), tags, any_tag): Adjacent<'_>| {
            quote! {
                ::core::option::Option::Some(#support::AdjacentContent {
                    key: #content,
                    tag: #tag,
                    tags: &[#(#tags),*],
                    any_tag: #any_tag,
                })
            }
        },
    );
    let alias_groups: Vec<TokenStream2> = alias_groups
        .iter()
        .map(|names: &Vec<LitStr>| quote! { &[#(#names),*] })
        .collect();
    quote! {
        #support::FlattenedKeys {
            keys: &[#(#keys),*],
            alias_groups: &[#(#alias_groups),*],
            first_only: #first_only,
            content: #content,
            nested: ::std::vec::Vec::new(),
            denies: #denies,
            closed: false,
            reads_unnamed: false,
            lenient: false,
            strict: ::std::collections::BTreeSet::new(),
            optional: false,
            endless: false,
        }
    }
}

/// Every key a struct takes (see [`struct_taken_keys`]), and the names of each aliased field.
type TakenKeys = (Vec<LitStr>, Vec<Vec<LitStr>>);

/// The keys serde takes out of its parent's map when it reads a struct of the named fields
/// `fields` (keys named by `rule`) under `#[serde(flatten)]`: every name and alias of a field it
/// reads, as `deserialize_struct` takes them, with the names of each aliased field, or `None`
/// when a field is flattened itself, since serde then reads the struct with `deserialize_map`,
/// which takes nothing (its keys are then `object_flattened_keys`, which reports the enums
/// flattened inside it).
fn struct_taken_keys<'a>(
    fields: impl Iterator<Item = &'a Field>,
    rule: Option<RenameRule>,
) -> SynResult<Option<TakenKeys>> {
    let mut keys: Vec<LitStr> = Vec::new();
    let mut alias_groups: Vec<Vec<LitStr>> = Vec::new();
    for field in fields {
        if serde_skipped(&field.attrs)? {
            continue;
        }
        if serde_has(&field.attrs, "flatten")? {
            return Ok(None);
        }
        let span = field
            .ident
            .as_ref()
            .map_or_else(proc_macro2::Span::call_site, syn::spanned::Spanned::span);
        let key: String = field_property_key(field, rule)?;
        let mut names: Vec<LitStr> = vec![LitStr::new(&key, span)];
        names.extend(serde_aliases(&field.attrs, &key, span)?);
        keys.extend(names.iter().cloned());
        if names.len() > 1 {
            alias_groups.push(names);
        }
    }
    Ok(Some((keys, alias_groups)))
}

/// `schema_expr` (statements ending in a `JsonSchema` expression) with the container's `$id`,
/// `title`, `description` (or doc comments) and `comment` on top: each one set replaces what
/// the schema has.
fn with_container(container: &ContainerExprs, schema_expr: &TokenStream2) -> TokenStream2 {
    let ContainerExprs {
        title,
        description,
        comment,
        id_expr,
        ..
    } = container;
    quote! {
        let schema: __json_schema_rs::JsonSchema = { #schema_expr };
        __json_schema_rs::JsonSchema {
            id: #id_expr.or(schema.id),
            title: #title.or(schema.title),
            description: #description.or(schema.description),
            comment: #comment.or(schema.comment),
            ..schema
        }
    }
}

/// The type serde deserializes the container through, if it is not the container's own
/// shape: the type of `#[serde(from = "...")]` / `#[serde(try_from = "...")]`.
fn forwarded_type(name: &Ident, attrs: &[Attribute]) -> SynResult<Option<Type>> {
    for key in ["from", "try_from"] {
        if let Some(path) = serde_str(attrs, key)? {
            let ty: Type = syn::parse_str(&path).map_err(|error: Error| {
                Error::new_spanned(name, format!("serde({key} = \"{path}\"): {error}"))
            })?;
            return Ok(Some(ty));
        }
    }
    Ok(None)
}

/// The one read field of a `#[serde(transparent)]` struct: serde reads the struct as that
/// field, so it is a newtype of the field's type (a named type carrying the container's
/// constraints and annotations). It is picked as `serde_derive`'s `check_transparent` picks it:
/// the one field that is not `skip` / `skip_deserializing`, has no field-level `default` and is
/// not a `PhantomData`. serde fills every other field from its default. Where no field or more
/// than one qualifies, serde's `Deserialize` derive rejects the type itself, and a type without
/// `Deserialize` is valid serde: the first field that is not skipped is read then.
fn transparent_field(
    name: &Ident,
    attrs: &[Attribute],
    data: &syn::Data,
) -> SynResult<Option<Field>> {
    if !serde_has(attrs, "transparent")? {
        return Ok(None);
    }
    let syn::Data::Struct(data_struct) = data else {
        return Err(Error::new_spanned(
            name,
            "#[serde(transparent)] applies to structs only",
        ));
    };
    let mut read: Vec<&Field> = Vec::new();
    for field in &data_struct.fields {
        if serde_reads_transparent(field)? {
            read.push(field);
        }
    }
    let field: &Field = if let [field] = read.as_slice() {
        field
    } else {
        let mut first_kept: Option<&Field> = None;
        for field in &data_struct.fields {
            if !serde_skipped(&field.attrs)? {
                first_kept = Some(field);
                break;
            }
        }
        first_kept.ok_or_else(|| {
            Error::new_spanned(
                name,
                "#[serde(transparent)] needs one field that is not skipped",
            )
        })?
    };
    Ok(Some(field.clone()))
}

/// Whether serde can read a `transparent` struct as `field` (`serde_derive`'s `allow_transparent`
/// for `Deserialize`). A container `default` does not count: serde gives it to no field here.
fn serde_reads_transparent(field: &Field) -> SynResult<bool> {
    // serde matches the last path segment by name, through invisible groups only.
    let mut ty: &Type = &field.ty;
    while let Type::Group(syn::TypeGroup { elem, .. }) = ty {
        ty = elem;
    }
    if let Type::Path(path) = ty
        && path
            .path
            .segments
            .last()
            .is_some_and(|segment: &syn::PathSegment| segment.ident == "PhantomData")
    {
        return Ok(false);
    }
    Ok(!serde_skipped(&field.attrs)? && !serde_has(&field.attrs, "default")?)
}

/// The `READS_ABSENT` of a type serde reads as `ty`.
fn reads_absent_const(ty: &Type) -> TokenStream2 {
    quote! {
        const READS_ABSENT: bool = <#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT;
    }
}

/// The impl of a type serde reads as another type `ty`: every item is `ty`'s, so the type
/// has exactly `ty`'s schema and shares its `$defs` entry. Only a type that holds itself with no
/// named type on the way has an entry of its own (`derive_support::forwarded_schema`).
fn forwarding_impl(name: &Ident, generics: &Generics, ty: &Type) -> TokenStream2 {
    let support: TokenStream2 = support();
    let name_expr: TokenStream2 = preferred_name(name, generics);
    let reads_absent: TokenStream2 = reads_absent_const(ty);
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    quote! {
        #[allow(deprecated)]
        impl #impl_generics __json_schema_rs::ToJsonSchema for #name #ty_generics #where_clause {
            #reads_absent

            fn json_schema() -> __json_schema_rs::ReverseCodeGenResult {
                #support::standalone_schema::<#ty>()
            }

            fn json_schema_root(
                generator: __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::GeneratedSchemaResult {
                <#ty as __json_schema_rs::ToJsonSchema>::json_schema_root(generator)
            }

            fn json_schema_with(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #support::forwarded_schema::<Self, #ty>(generator, #name_expr)
            }

            fn json_schema_flattened(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #support::forwarded_flattened::<Self, #ty>(generator)
            }

            fn json_schema_flattened_keys(
                visiting: &mut #support::KeyWalk,
            ) -> #support::FlattenedKeys {
                #support::forwarded_flattened_keys::<Self, #ty>(visiting)
            }

            fn schema_id() -> &'static str {
                <#ty as __json_schema_rs::ToJsonSchema>::schema_id()
            }
        }
    }
}

/// The constant `ObjectSpec` expression of the named fields `fields` of the struct or struct
/// variant `label`, keys named by `rule`; `container_default` is the container's
/// `#[serde(default)]`, which makes every field optional.
///
/// Fields serde never reads (`skip`, `skip_deserializing`) are left out; `#[serde(flatten)]`
/// fields become flatten entries, merged into the object by the library.
fn object_spec<'a>(
    label: &str,
    fields: impl Iterator<Item = &'a Field>,
    rule: Option<RenameRule>,
    container_default: bool,
    denies: bool,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let mut field_specs: Vec<TokenStream2> = Vec::new();
    let mut flattens: Vec<TokenStream2> = Vec::new();
    for field in fields {
        if serde_skipped(&field.attrs)? {
            continue;
        }
        if serde_has(&field.attrs, "flatten")? {
            let ty: Type = match field_str_attr(field, "with")? {
                Some(with) => {
                    let with: Type = parse_with(field, &with)?;
                    if is_option_type(&field.ty) {
                        syn::parse_quote!(::core::option::Option<#with>)
                    } else {
                        with
                    }
                }
                None => field.ty.clone(),
            };
            let field_name: String = field
                .ident
                .as_ref()
                .map_or_else(String::new, ToString::to_string);
            flattens.push(quote! {
                #support::FlattenSpec {
                    field: #field_name,
                    schema: <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened,
                    keys: <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
                }
            });
            continue;
        }
        field_specs.push(field_spec(field, rule, container_default)?);
    }
    Ok(quote! {
        #support::ObjectSpec {
            name: #label,
            fields: &[#(#field_specs),*],
            flattens: &[#(#flattens),*],
            denies: #denies,
        }
    })
}

/// The type named by a field's `#[json_schema(with = "Type")]`.
fn parse_with(field: &Field, with: &str) -> SynResult<Type> {
    syn::parse_str(with).map_err(|error: Error| {
        Error::new_spanned(field, format!("json_schema(with = \"{with}\"): {error}"))
    })
}

/// The type whose schema a variant's field has: its `#[json_schema(with = "Type")]`, else its
/// own type.
fn schema_type(field: &Field) -> SynResult<Type> {
    match field_str_attr(field, "with")? {
        Some(with) => parse_with(field, &with),
        None => Ok(field.ty.clone()),
    }
}

/// Whether a (non-flattened) field is required, as a constant `bool` expression:
/// by `#[json_schema(required)]` (`is_required`), or because serde does not fill it in when
/// absent. `own_schema` says that the field has its type's schema, so the type implements
/// `ToJsonSchema`.
fn field_required(
    field: &Field,
    is_required: bool,
    container_default: bool,
    own_schema: bool,
) -> SynResult<TokenStream2> {
    let has_default: bool = container_default || serde_has(&field.attrs, "default")?;
    // serde asks a field's type about an absent key only through its own deserializer: a field
    // with `deserialize_with` or `with` is required unless it has a default.
    let custom_deserializer: bool =
        serde_has(&field.attrs, "deserialize_with")? || serde_has(&field.attrs, "with")?;
    Ok(if is_required || has_default || custom_deserializer {
        let required: bool = is_required || !has_default;
        quote! { #required }
    } else if own_schema {
        let ty: &Type = &field.ty;
        quote! { !<#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT }
    } else {
        let required: bool = !name_reads_absent(&field.ty);
        quote! { #required }
    })
}

/// The `Positional` of `field`: how serde reads it as an element of a struct variant's sequence.
/// `stripped_option` is whether the field is written `Option` and has its inner type's own schema.
fn positional_spec(
    field: &Field,
    stripped_option: bool,
    container_default: bool,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let serde_default: bool = container_default || serde_has(&field.attrs, "default")?;
    Ok(quote! {
        #support::Positional {
            stripped_option: #stripped_option,
            serde_default: #serde_default,
        }
    })
}

/// Whether the derive strips the `Option` that `field`'s type is written as, giving it its inner
/// type's schema. Only an optional field is stripped, where an absent key stands for `None`; a
/// `#[json_schema(required)]` one (`is_required`) is not, nor a `deserialize_with` or `with` one
/// without a default, which serde requires (it does not read an absent key as `None` through
/// the function): there `None` is `null`.
fn strips_option(field: &Field, is_required: bool, container_default: bool) -> SynResult<bool> {
    let custom_deserializer: bool =
        serde_has(&field.attrs, "deserialize_with")? || serde_has(&field.attrs, "with")?;
    let has_default: bool = container_default || serde_has(&field.attrs, "default")?;
    Ok(is_option_type(&field.ty) && !is_required && (has_default || !custom_deserializer))
}

/// The constant `FieldSpec` expression of one (non-flattened) named field of type `name`.
///
/// A field is optional when serde fills it in when absent: its type reads an absent key
/// (`ToJsonSchema::READS_ABSENT`: an `Option`, a `Box` of one) through serde's own deserializer,
/// or it has `#[serde(default)]` (its own or the container's, `container_default`). An optional
/// field whose type is written `Option` has its inner type's schema; a required one (with
/// `deserialize_with` or `with` and no default) keeps its nullable schema.
/// `#[json_schema(required)]` makes any field required, an `Option` keeping its nullable
/// schema. `#[json_schema(with = "Type")]` gives the field `Type`'s schema, and
/// `#[json_schema(schema_with = "path")]` the schema `path(generator)` returns.
fn field_spec(
    field: &Field,
    rule: Option<RenameRule>,
    container_default: bool,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let ty: &Type = &field.ty;
    let key: String = field_property_key(field, rule)?;
    let span = field
        .ident
        .as_ref()
        .map_or_else(proc_macro2::Span::call_site, syn::spanned::Spanned::span);
    let key_lit: LitStr = LitStr::new(&key, span);
    let is_required: bool = json_schema_flag(&field.attrs, "required")?;
    let strip_option: bool = strips_option(field, is_required, container_default)?;
    let schema_with: Option<String> = field_str_attr(field, "schema_with")?;
    let with: Option<String> = field_str_attr(field, "with")?;
    let own_schema: bool = schema_with.is_none() && with.is_none();
    let required: TokenStream2 = field_required(field, is_required, container_default, own_schema)?;
    let positional: TokenStream2 =
        positional_spec(field, strip_option && own_schema, container_default)?;
    let schema_fn: TokenStream2 = if let Some(path) = schema_with {
        let path: syn::ExprPath = syn::parse_str(&path).map_err(|error: Error| {
            Error::new_spanned(
                field,
                format!("json_schema(schema_with = \"{path}\"): {error}"),
            )
        })?;
        quote! { #path }
    } else {
        let schema_ty: Type = if let Some(with) = with {
            parse_with(field, &with)?
        } else if strip_option {
            optional_inner_type(ty).clone()
        } else {
            ty.clone()
        };
        quote! { <#schema_ty as __json_schema_rs::ToJsonSchema>::json_schema_with }
    };
    // `#[json_schema(description = "...")]` replaces the doc comments (a blank one is no
    // description).
    let description: Option<String> = field_str_attr(field, "description")?;
    let description_lit: Option<LitStr> = description.map(|d| LitStr::new(&d, span));
    let doc: Vec<TokenStream2> = match &description_lit {
        Some(lit) => vec![quote! { #lit }],
        None => doc_exprs(&field.attrs)
            .into_iter()
            .map(|expr| quote! { #expr })
            .collect(),
    };
    let minimum: TokenStream2 = field_number_literal(field, "minimum")?;
    let maximum: TokenStream2 = field_number_literal(field, "maximum")?;
    let exclusive_minimum: TokenStream2 = field_number_literal(field, "exclusive_minimum")?;
    let exclusive_maximum: TokenStream2 = field_number_literal(field, "exclusive_maximum")?;
    let multiple_of: TokenStream2 = field_number_literal(field, "multiple_of")?;
    let u64_expr = |value: Option<u64>| -> TokenStream2 {
        value.map_or_else(
            || quote! { None },
            |n| {
                let lit = proc_macro2::Literal::u64_unsuffixed(n);
                quote! { Some(#lit) }
            },
        )
    };
    let min_items: TokenStream2 = u64_expr(field_min_items(field)?);
    let max_items: TokenStream2 = u64_expr(field_max_items(field)?);
    let min_length: TokenStream2 = u64_expr(field_min_length(field)?);
    let max_length: TokenStream2 = u64_expr(field_max_length(field)?);
    let unique_items: bool = json_schema_flag(&field.attrs, "unique_items")?;
    let pattern: TokenStream2 = field_pattern(field)?.map_or_else(
        || quote! { None },
        |p| {
            let lit = LitStr::new(&p, span);
            quote! { Some(#lit) }
        },
    );
    let deprecated: bool = field_deprecated(field)?;
    let aliases: Vec<LitStr> = serde_aliases(&field.attrs, &key, span)?;
    let default: TokenStream2 =
        field_default(field)?.map_or_else(|| quote! { None }, |d| quote! { Some(#d) });
    Ok(quote! {
        #support::FieldSpec {
            key: #key_lit,
            aliases: &[#(#aliases),*],
            schema: #schema_fn,
            required: #required,
            positional: #positional,
            doc: &[#(#doc),*],
            minimum: #minimum,
            maximum: #maximum,
            exclusive_minimum: #exclusive_minimum,
            exclusive_maximum: #exclusive_maximum,
            multiple_of: #multiple_of,
            min_items: #min_items,
            max_items: #max_items,
            unique_items: #unique_items,
            min_length: #min_length,
            max_length: #max_length,
            pattern: #pattern,
            deprecated: #deprecated,
            default: #default,
        }
    })
}

/// Expand `ToJsonSchema` for a newtype (`struct Name(T);`): `T`'s schema with the constraint
/// keywords of the container's `#[json_schema(...)]` (`min_length`, `max_length`, `pattern`,
/// `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, `multiple_of`) and its
/// `title`, `description` (or doc comments), `comment` and `id`. The newtype is a named type,
/// in `$defs` like a struct. serde reads an absent key as the field's type does only for a
/// `transparent` struct: a newtype struct is an error there.
fn expand_newtype_to_json_schema(
    (name, generics): (&Ident, &Generics),
    attrs: &[Attribute],
    field: &Field,
    transparent: bool,
) -> SynResult<TokenStream2> {
    let ty: &Type = &field.ty;
    // The constraint attributes are the container's: read them as a field's.
    let container_field: Field = Field {
        attrs: attrs.to_vec(),
        ..field.clone()
    };
    let field: &Field = &container_field;
    let ContainerExprs {
        title: title_expr,
        description: description_expr,
        comment: comment_expr,
        id_expr,
        id,
    } = container_exprs(attrs)?;
    let min_expr: TokenStream2 = field_number_expr(field, "minimum")?;
    let max_expr: TokenStream2 = field_number_expr(field, "maximum")?;
    let exclusive_min_expr: TokenStream2 = field_number_expr(field, "exclusive_minimum")?;
    let exclusive_max_expr: TokenStream2 = field_number_expr(field, "exclusive_maximum")?;
    let multiple_of_expr: TokenStream2 = field_number_expr(field, "multiple_of")?;
    let u64_expr = |value: Option<u64>| -> TokenStream2 {
        value.map_or_else(
            || quote! { None },
            |n| {
                let lit = proc_macro2::Literal::u64_unsuffixed(n);
                quote! { Some(#lit) }
            },
        )
    };
    let min_length_expr: TokenStream2 = u64_expr(field_min_length(field)?);
    let max_length_expr: TokenStream2 = u64_expr(field_max_length(field)?);
    let pattern_expr: TokenStream2 = field_pattern(field)?.map_or_else(
        || quote! { None },
        |p| {
            let lit = LitStr::new(&p, name.span());
            quote! { Some(#lit.to_string()) }
        },
    );
    let body: TokenStream2 = quote! {
        let mut schema: __json_schema_rs::JsonSchema =
            <#ty as __json_schema_rs::ToJsonSchema>::json_schema_with(generator);
        schema.id = #id_expr.or(schema.id);
        schema.title = #title_expr.or(schema.title);
        schema.description = #description_expr.or(schema.description);
        schema.comment = #comment_expr.or(schema.comment);
        schema.minimum = #min_expr.or(schema.minimum);
        schema.maximum = #max_expr.or(schema.maximum);
        schema.exclusive_minimum = #exclusive_min_expr.or(schema.exclusive_minimum);
        schema.exclusive_maximum = #exclusive_max_expr.or(schema.exclusive_maximum);
        schema.multiple_of = #multiple_of_expr.or(schema.multiple_of);
        schema.min_length = #min_length_expr.or(schema.min_length);
        schema.max_length = #max_length_expr.or(schema.max_length);
        schema.pattern = #pattern_expr.or(schema.pattern);
        schema
    };
    // serde reads a newtype (or a transparent struct) under `#[serde(flatten)]` as its field, so
    // it has the field's flattened schema. The constraints are left out: what serde reads there
    // is an object, and they judge only strings and numbers.
    let flattened_body: TokenStream2 = quote! {
        let mut schema: __json_schema_rs::JsonSchema =
            <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened(generator);
        schema.title = #title_expr.or(schema.title);
        schema.description = #description_expr.or(schema.description);
        schema.comment = #comment_expr.or(schema.comment);
        schema
    };
    // A newtype that holds itself ends the walk there.
    let support: TokenStream2 = support();
    let flattened_keys: TokenStream2 = quote! {
        visiting.named(
            <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
            #support::FlattenedKeys::ENDLESS,
            <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
        )
    };
    Ok(named_type_impl(
        (name, generics),
        id.as_deref(),
        &body,
        Some(&flattened_body),
        Some(&flattened_keys),
        transparent.then(|| reads_absent_const(ty)).as_ref(),
    ))
}

/// Whether each instantiation of a type with `generics` is a type of its own to the generator:
/// it has a type or const parameter. Lifetimes do not count, since serde reads every lifetime
/// alike.
fn per_instantiation(generics: &Generics) -> bool {
    generics.type_params().next().is_some() || generics.const_params().next().is_some()
}

/// The preferred `$defs` key of the type `name` with `generics`, as a `DefinitionName`
/// expression: its name, or for each instantiation of a generic one its name with its arguments
/// (`derive_support::generic_name`), so `Page<u8>` and `Page<String>` get keys of their own. The
/// generic name is built only when a definition is first added.
fn preferred_name(name: &Ident, generics: &Generics) -> TokenStream2 {
    if per_instantiation(generics) {
        let support: TokenStream2 = support();
        quote! {
            #support::LazyName(|| #support::generic_name(::core::any::type_name::<Self>()))
        }
    } else {
        let name_lit: LitStr = LitStr::new(&name.to_string(), name.span());
        quote! { #name_lit }
    }
}

/// Emits the `ToJsonSchema` impl for a named type (derived struct or enum) whose schema body
/// is `body`, statements ending in a `JsonSchema` that may use the generator `generator`.
///
/// The body lives in a hidden inherent fn so it is written once: `json_schema_with` registers
/// it in the generator's `$defs` and returns a `$ref`; `json_schema` builds it as the root
/// through `json_schema_root` (the generator adds `$schema`); `json_schema_flattened` inlines it
/// (without `$id`) for `#[serde(flatten)]`, or inlines `flattened_body` when the type reads differently
/// there (an externally tagged enum's unit variants, a newtype's field). The type's identity in the generator is
/// its full path (`module_path!()` expands where the type is defined), so same-name types from
/// different modules get separate `$defs` entries. `flattened_keys`, when given, is the
/// `json_schema_flattened_keys` expression (the trait's default takes none). `reads_absent`,
/// when given, is the `READS_ABSENT` item (the trait's default is `false`).
///
/// A type with `id` is its own schema resource, built through the generator's resource
/// methods so it carries the `$defs` its refs need and refers to itself as `#`.
fn named_type_impl(
    (name, generics): (&Ident, &Generics),
    id: Option<&str>,
    body: &TokenStream2,
    flattened_body: Option<&TokenStream2>,
    flattened_keys: Option<&TokenStream2>,
    reads_absent: Option<&TokenStream2>,
) -> TokenStream2 {
    let name_expr: TokenStream2 = preferred_name(name, generics);
    let (root_call, subschema_call): (TokenStream2, TokenStream2) =
        generator_calls(&name_expr, id, name.span());
    let (flattened_fn, flattened_path): (TokenStream2, TokenStream2) = match flattened_body {
        Some(flattened_body) => (
            quote! {
                #[doc(hidden)]
                fn __json_schema_rs_flattened_body(
                    generator: &mut __json_schema_rs::SchemaGenerator,
                ) -> __json_schema_rs::JsonSchema {
                    #flattened_body
                }
            },
            quote! { Self::__json_schema_rs_flattened_body },
        ),
        None => (quote! {}, quote! { Self::__json_schema_rs_body }),
    };
    let keys_fn: TokenStream2 = flattened_keys_fn(flattened_keys);
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let schema_id: TokenStream2 = if per_instantiation(generics) {
        quote! { ::core::any::type_name::<Self>() }
    } else {
        let name_lit: LitStr = LitStr::new(&name.to_string(), name.span());
        quote! { ::core::concat!(::core::module_path!(), "::", #name_lit) }
    };
    quote! {
        // A deprecated type is still described, as serde's derive reads and writes it.
        #[allow(deprecated)]
        impl #impl_generics #name #ty_generics #where_clause {
            #[doc(hidden)]
            fn __json_schema_rs_body(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #body
            }

            #flattened_fn
        }

        #[allow(deprecated)]
        impl #impl_generics __json_schema_rs::ToJsonSchema for #name #ty_generics #where_clause {
            #reads_absent

            fn json_schema() -> __json_schema_rs::ReverseCodeGenResult {
                <Self as __json_schema_rs::ToJsonSchema>::json_schema_root(
                    __json_schema_rs::SchemaGenerator::default(),
                )
                .map(__json_schema_rs::GeneratedSchema::into_schema)
            }

            fn json_schema_root(
                generator: __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::GeneratedSchemaResult {
                generator #root_call
            }

            fn json_schema_with(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #subschema_call
            }

            fn json_schema_flattened(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                let schema: __json_schema_rs::JsonSchema = generator.inline_named(
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    #name_expr,
                    #flattened_path,
                    <Self as __json_schema_rs::ToJsonSchema>::json_schema_with,
                );
                __json_schema_rs::JsonSchema { id: None, ..schema }
            }

            #keys_fn

            fn schema_id() -> &'static str {
                #schema_id
            }
        }
    }
}

/// The calls on the generator that make the document of the type with the preferred `$defs` key
/// `name_expr`, and its schema as part of another.
fn generator_calls(
    name_expr: &TokenStream2,
    id: Option<&str>,
    span: proc_macro2::Span,
) -> (TokenStream2, TokenStream2) {
    if let Some(id) = id {
        let id_lit: LitStr = LitStr::new(id, span);
        (
            quote! {
                .into_resource_root_schema(
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    #name_expr,
                    #id_lit,
                    Self::__json_schema_rs_body,
                )
            },
            quote! {
                generator.derived_resource_subschema(
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    #name_expr,
                    #id_lit,
                    Self::__json_schema_rs_body,
                )
            },
        )
    } else {
        (
            quote! {
                .into_named_root_schema(
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    #name_expr,
                    Self::__json_schema_rs_body,
                )
            },
            quote! {
                generator.named_subschema(
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    #name_expr,
                    Self::__json_schema_rs_body,
                )
            },
        )
    }
}

/// The `json_schema_flattened_keys` method returning `flattened_keys` (statements ending in the
/// keys, which may use `visiting`), or nothing, leaving the trait's default, for `None`.
fn flattened_keys_fn(flattened_keys: Option<&TokenStream2>) -> TokenStream2 {
    flattened_keys.map_or_else(TokenStream2::new, |keys| {
        quote! {
            fn json_schema_flattened_keys(
                visiting: &mut __json_schema_rs::reverse_code_gen::derive_support::KeyWalk,
            ) -> __json_schema_rs::reverse_code_gen::derive_support::FlattenedKeys {
                let _ = &visiting;
                #keys
            }
        }
    })
}

/// Expand `ToJsonSchema` for an enum, as serde deserializes it.
///
/// An externally tagged enum whose variants serde reads are all unit variants is a value enum
/// (see [`value_enum_body`]). Any other enum is described variant by variant by the library's
/// `enum_schema`, under serde's representation: external, internal (`tag`), adjacent (`tag`
/// and `content`) or untagged, with `#[serde(untagged)]` variants after the tagged ones.
fn expand_enum_to_json_schema(
    (name, generics): (&Ident, &Generics),
    attrs: &[Attribute],
    data_enum: &syn::DataEnum,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let container: ContainerExprs = container_exprs(attrs)?;
    let rule: Option<RenameRule> = rename_rule_from_attrs(attrs, "rename_all")?;
    let fields_rule: Option<RenameRule> = rename_rule_from_attrs(attrs, "rename_all_fields")?;
    let tag: Option<String> = serde_str(attrs, "tag")?;
    let content: Option<String> = serde_str(attrs, "content")?;
    let untagged: bool = serde_has(attrs, "untagged")?;
    let denies: bool = serde_has(attrs, "deny_unknown_fields")?;
    let one_of: bool = json_schema_flag(attrs, "one_of")?;
    let flatten_single_entry: bool = json_schema_flag(attrs, "flatten_single_entry")?;
    let tagging: TokenStream2 = match (&tag, &content, untagged) {
        (_, _, true) => quote! {
            #support::Tagging::Untagged {
                one_of: #one_of,
                flatten_single_entry: #flatten_single_entry,
            }
        },
        (Some(tag), Some(content), false) => {
            quote! { #support::Tagging::Adjacent { tag: #tag, content: #content } }
        }
        (Some(tag), None, false) => quote! { #support::Tagging::Internal { tag: #tag } },
        (None, _, false) => quote! { #support::Tagging::External },
    };
    let internal: bool = tag.is_some() && content.is_none() && !untagged;
    let variants: Vec<&Variant> = read_variants(data_enum)?;
    let flattened_keys: TokenStream2 = enum_flattened_keys_expr(
        name,
        data_enum,
        &variants,
        (rule, fields_rule, denies),
        (tag.as_deref(), content.as_deref()),
        untagged,
    )?;

    let mut value_enum: bool = tag.is_none() && !untagged;
    for variant in &variants {
        value_enum &= (matches!(variant.fields, Fields::Unit) || skipped_newtype(variant)?)
            && !serde_has(&variant.attrs, "untagged")?
            && !serde_has(&variant.attrs, "other")?;
    }
    if value_enum {
        let body: TokenStream2 =
            value_enum_read_body(name, &container, &variants, rule, (fields_rule, denies))?;
        // Under `#[serde(flatten)]` serde reads a unit variant as its key with a `null` value.
        let flattened: TokenStream2 = enum_spec_body(
            name,
            &variants,
            &quote! { #support::Tagging::External },
            rule,
            (fields_rule, denies),
            true,
        )?;
        return Ok(named_type_impl(
            (name, generics),
            container.id.as_deref(),
            &body,
            Some(&with_container(&container, &flattened)),
            Some(&flattened_keys),
            None,
        ));
    }
    for variant in &variants {
        if variant_value_tokens(variant)?.is_some() {
            return Err(Error::new_spanned(
                variant,
                "json_schema(value = ...) applies to the variants of an enum of unit variants only",
            ));
        }
        if internal
            && !serde_has(&variant.attrs, "untagged")?
            && matches!(&variant.fields, Fields::Unnamed(unnamed) if unnamed.unnamed.len() > 1)
        {
            return Err(Error::new_spanned(
                variant,
                "serde cannot deserialize a tuple variant of an internally tagged enum",
            ));
        }
    }
    let body: TokenStream2 = enum_spec_body(
        name,
        &variants,
        &tagging,
        rule,
        (fields_rule, denies),
        false,
    )?;
    // Under `#[serde(flatten)]` an externally tagged unit variant is its key with a `null`
    // value.
    let flattened: Option<TokenStream2> = Some(with_container(
        &container,
        &enum_spec_body(name, &variants, &tagging, rule, (fields_rule, denies), true)?,
    ));
    Ok(named_type_impl(
        (name, generics),
        container.id.as_deref(),
        &with_container(&container, &body),
        flattened.as_ref(),
        Some(&flattened_keys),
        None,
    ))
}

/// The body of a value enum (all unit, externally tagged): its values ([`value_enum_body`]),
/// and, read from a buffered copy, where serde also reads a unit variant as its name as the key
/// of a single-key object, the tagged form too (unless a variant has a value of its own).
fn value_enum_read_body(
    name: &Ident,
    container: &ContainerExprs,
    variants: &[&Variant],
    rule: Option<RenameRule>,
    fields: (Option<RenameRule>, bool),
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let body: TokenStream2 = value_enum_body(container, variants, rule)?;
    if variants_have_values(variants)? {
        return Ok(body);
    }
    let buffered: TokenStream2 = with_container(
        container,
        &enum_spec_body(
            name,
            variants,
            &quote! { #support::Tagging::External },
            rule,
            fields,
            false,
        )?,
    );
    Ok(quote! {
        if #support::reads_buffered(generator) {
            #buffered
        } else {
            #body
        }
    })
}

/// Whether any of `variants` has `#[json_schema(value = ...)]`.
fn variants_have_values(variants: &[&Variant]) -> SynResult<bool> {
    for variant in variants {
        if variant_value_tokens(variant)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The variants of `data_enum` serde reads (not `skip` or `skip_deserializing`).
fn read_variants(data_enum: &syn::DataEnum) -> SynResult<Vec<&Variant>> {
    Ok(data_enum
        .variants
        .iter()
        .map(|variant: &Variant| Ok((variant, serde_skipped(&variant.attrs)?)))
        .collect::<SynResult<Vec<(&Variant, bool)>>>()?
        .into_iter()
        .filter_map(|(variant, skipped)| (!skipped).then_some(variant))
        .collect())
}

/// The keys serde takes out of its parent's map when it reads the enum `data_enum` (variant
/// names under `rule`) under `#[serde(flatten)]`, and whether it takes only the first of them
/// it finds. Externally tagged, `deserialize_enum` takes the entry of the first key in map
/// order that is any name or alias of a variant it reads, so any one of them; adjacently
/// tagged, `deserialize_struct` takes the tag and the content. An internally tagged or untagged
/// enum, or one with an untagged variant (even a skipped one, as serde splits the variants
/// there), reads a buffered copy of the map and takes nothing.
fn enum_taken_keys(
    data_enum: &syn::DataEnum,
    rule: Option<RenameRule>,
    tag: Option<&str>,
    content: Option<&str>,
    untagged: bool,
) -> SynResult<(Vec<LitStr>, bool)> {
    let span: proc_macro2::Span = proc_macro2::Span::call_site();
    for variant in &data_enum.variants {
        if serde_has(&variant.attrs, "untagged")? {
            return Ok((Vec::new(), false));
        }
    }
    match (tag, content) {
        _ if untagged => Ok((Vec::new(), false)),
        (Some(tag), Some(content)) => Ok((
            vec![LitStr::new(tag, span), LitStr::new(content, span)],
            false,
        )),
        (Some(_), None) => Ok((Vec::new(), false)),
        (None, _) => Ok((variant_names(data_enum, rule)?, true)),
    }
}

/// Every name and alias of a variant of `data_enum` (names under `rule`) that serde reads: the
/// keys of an externally tagged enum, the tags of an adjacently tagged one.
fn variant_names(data_enum: &syn::DataEnum, rule: Option<RenameRule>) -> SynResult<Vec<LitStr>> {
    let mut names: Vec<LitStr> = Vec::new();
    for variant in &data_enum.variants {
        if serde_skipped(&variant.attrs)? {
            continue;
        }
        let span: proc_macro2::Span = variant.ident.span();
        let variant_name: String = variant_external_name(variant, rule)?;
        names.push(LitStr::new(&variant_name, span));
        names.extend(serde_aliases(&variant.attrs, &variant_name, span)?);
    }
    Ok(names)
}

/// The `json_schema_flattened_keys` statements of the enum `name` (`data_enum`, of which serde
/// reads `variants`), under its variant and field `rename_all` rules, whether it is
/// `#[serde(deny_unknown_fields)]`, its `(tag, content)` and `untagged`: the keys of
/// [`enum_taken_keys`], or, when variants read a buffered copy of the map, the nested enums of
/// [`buffered_variant_keys`] and whether every variant rejects the keys it does not read.
fn enum_flattened_keys_expr(
    name: &Ident,
    data_enum: &syn::DataEnum,
    variants: &[&Variant],
    (rule, fields_rule, denies): (Option<RenameRule>, Option<RenameRule>, bool),
    (tag, content): (Option<&str>, Option<&str>),
    untagged: bool,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let internal_tag: Option<&str> = tag.filter(|_| content.is_none() && !untagged);
    let mut buffers: bool = untagged || internal_tag.is_some();
    for variant in &data_enum.variants {
        buffers |= serde_has(&variant.attrs, "untagged")?;
    }
    if !buffers {
        let (keys, first_only): (Vec<LitStr>, bool) =
            enum_taken_keys(data_enum, rule, tag, content, untagged)?;
        let adjacent: Option<Adjacent<'_>> = match (tag, content) {
            (Some(tag), Some(content)) => {
                let mut any_tag: bool = false;
                for variant in &data_enum.variants {
                    any_tag |= serde_has(&variant.attrs, "other")?;
                }
                Some(((tag, content), variant_names(data_enum, rule)?, any_tag))
            }
            _ => None,
        };
        return Ok(flattened_keys_literal(
            &keys,
            &[],
            (first_only, adjacent),
            false,
        ));
    }
    let buffered: Vec<TokenStream2> =
        buffered_variant_keys(name, variants, internal_tag, untagged, fields_rule, denies)?;
    let closures: Vec<TokenStream2> = variant_closures(variants, internal_tag, untagged, denies)?;
    Ok(quote! {
        #support::enum_flattened_keys(
            visiting,
            <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
            const { &[#(#buffered),*] },
            const { &[#(#closures),*] },
        )
    })
}

/// The tag a variant of an enum serde reads from a buffered copy of the map hides from it: the
/// internal tag `internal_tag` (`Some(tag)`), none for an untagged variant (`Some(None)`), or
/// `None` for an externally or adjacently tagged variant, which reads its payload from under
/// its own key.
fn buffered_variant_tag(
    variant: &Variant,
    internal_tag: Option<&str>,
    untagged: bool,
) -> SynResult<Option<TokenStream2>> {
    Ok(if untagged || serde_has(&variant.attrs, "untagged")? {
        Some(quote! { ::core::option::Option::None })
    } else {
        internal_tag.map(|tag: &str| quote! { ::core::option::Option::Some(#tag) })
    })
}

/// The payload type serde reads for the newtype variant field `field` from a
/// buffered copy of the map: an `Option` payload reads as `Some` of its inner type
/// (`deserialize_option` on a map), and its error is the variant's.
fn buffered_payload_type(field: &Field) -> SynResult<Type> {
    let mut ty: Type = schema_type(field)?;
    if field_str_attr(field, "with")?.is_none() {
        while is_option_type(&ty) {
            ty = optional_inner_type(&ty).clone();
        }
    }
    Ok(ty)
}

/// The `VariantKeys` of each variant of the enum `name` that serde reads from a buffered copy of
/// the map under `#[serde(flatten)]` and that may hold a flattened externally tagged enum: a
/// struct variant with a flattened field (named by `fields_rule`, `deny_unknown_fields` when
/// `denies`), or a newtype variant (its payload, `Option`s stripped, may flatten one). The struct
/// variant of an enum with no other is there too, for the keys it always reads. An
/// internally tagged variant reads the copy without the tag, an untagged one reads it whole,
/// and an externally or adjacently tagged variant reads its payload from under its own key, so
/// it holds none.
fn buffered_variant_keys(
    name: &Ident,
    variants: &[&Variant],
    internal_tag: Option<&str>,
    untagged: bool,
    fields_rule: Option<RenameRule>,
    denies: bool,
) -> SynResult<Vec<TokenStream2>> {
    let support: TokenStream2 = support();
    let mut found: Vec<TokenStream2> = Vec::new();
    for variant in variants {
        let Some(tag) = buffered_variant_tag(variant, internal_tag, untagged)? else {
            continue;
        };
        let reads: TokenStream2 = match &variant.fields {
            Fields::Named(named) => {
                let mut flattens: bool = false;
                for field in &named.named {
                    flattens |=
                        !serde_skipped(&field.attrs)? && serde_has(&field.attrs, "flatten")?;
                }
                if !flattens && variants.len() > 1 {
                    continue;
                }
                let spec: TokenStream2 =
                    variant_object_spec(name, variant, named, (fields_rule, denies))?;
                quote! { #support::VariantReads::Struct(#spec) }
            }
            Fields::Unnamed(unnamed)
                if unnamed.unnamed.len() == 1 && !skipped_newtype(variant)? =>
            {
                let ty: Type = buffered_payload_type(&unnamed.unnamed[0])?;
                quote! {
                    #support::VariantReads::Newtype(
                        <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
                    )
                }
            }
            Fields::Unnamed(_) | Fields::Unit => continue,
        };
        let variant_name: String = variant.ident.to_string();
        found.push(quote! {
            #support::VariantKeys {
                variant: #variant_name,
                tag: #tag,
                reads: #reads,
            }
        });
    }
    Ok(found)
}

/// The `VariantClosure` of each variant of an enum (`deny_unknown_fields` when
/// `denies`) that serde reads from a buffered copy of the map: a struct variant rejects the keys
/// it does not read when the enum denies them, a newtype variant when its payload does, and any
/// other variant never does.
fn variant_closures(
    variants: &[&Variant],
    internal_tag: Option<&str>,
    untagged: bool,
    denies: bool,
) -> SynResult<Vec<TokenStream2>> {
    let support: TokenStream2 = support();
    let mut closures: Vec<TokenStream2> = Vec::new();
    for variant in variants {
        let reads_copy: bool = buffered_variant_tag(variant, internal_tag, untagged)?.is_some();
        closures.push(match &variant.fields {
            Fields::Named(_) if reads_copy => quote! { #support::VariantClosure::Fixed(#denies) },
            Fields::Unnamed(unnamed)
                if reads_copy && unnamed.unnamed.len() == 1 && !skipped_newtype(variant)? =>
            {
                let ty: Type = buffered_payload_type(&unnamed.unnamed[0])?;
                quote! {
                    #support::VariantClosure::Newtype(
                        <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
                    )
                }
            }
            _ => quote! { #support::VariantClosure::Fixed(false) },
        });
    }
    Ok(closures)
}

/// The `ObjectSpec` of the struct variant `variant` (fields `named`) of the enum `name`, its
/// fields named by its own `rename_all`, else the enum's `rename_all_fields` rule `fields_rule`.
fn variant_object_spec(
    name: &Ident,
    variant: &Variant,
    named: &syn::FieldsNamed,
    (fields_rule, denies): (Option<RenameRule>, bool),
) -> SynResult<TokenStream2> {
    let variant_rule: Option<RenameRule> =
        rename_rule_from_attrs(&variant.attrs, "rename_all")?.or(fields_rule);
    object_spec(
        &format!("{name}::{}", variant.ident),
        named.named.iter(),
        variant_rule,
        serde_has(&variant.attrs, "default")?,
        denies,
    )
}

/// Whether serde reads the newtype variant `variant` (field `field`) adjacently tagged without its
/// content key, as a constant `bool` expression. `serde_derive` reads an absent content through
/// its missing-field deserializer as the field's type, whatever the field's own attributes,
/// unless the variant has `deserialize_with` or `with`; only a type that reads an absent value
/// (`ToJsonSchema::READS_ABSENT`) accepts that. `own_schema` says that the field has its type's
/// schema, so the type implements `ToJsonSchema`; otherwise its name decides.
fn variant_reads_absent(
    variant: &Variant,
    field: &Field,
    own_schema: bool,
) -> SynResult<TokenStream2> {
    let custom_deserializer: bool =
        serde_has(&variant.attrs, "deserialize_with")? || serde_has(&variant.attrs, "with")?;
    let ty: &Type = &field.ty;
    Ok(if custom_deserializer {
        quote! { false }
    } else if own_schema {
        quote! { <#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT }
    } else {
        let reads_absent: bool = name_reads_absent(ty);
        quote! { #reads_absent }
    })
}

/// Statements building the enum's schema through the library's `enum_schema` from a static
/// `EnumSpec`; `flattened` selects the shape serde reads under `#[serde(flatten)]`.
fn enum_spec_body(
    name: &Ident,
    variants: &[&Variant],
    tagging: &TokenStream2,
    rule: Option<RenameRule>,
    (fields_rule, denies): (Option<RenameRule>, bool),
    flattened: bool,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let mut specs: Vec<TokenStream2> = Vec::new();
    for variant in variants {
        let variant_name: String = variant_external_name(variant, rule)?;
        let name_lit: LitStr = LitStr::new(&variant_name, variant.ident.span());
        let doc: Vec<&Expr> = doc_exprs(&variant.attrs);
        let shape: TokenStream2 = match &variant.fields {
            Fields::Unit => quote! { #support::VariantShape::Unit },
            Fields::Unnamed(unnamed) if skipped_newtype(variant)? => {
                let reads_absent: TokenStream2 =
                    variant_reads_absent(variant, &unnamed.unnamed[0], false)?;
                quote! { #support::VariantShape::SkippedNewtype { reads_absent: #reads_absent } }
            }
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                let field: &Field = &unnamed.unnamed[0];
                let ty: Type = schema_type(field)?;
                let own_schema: bool = field_str_attr(field, "with")?.is_none();
                let reads_absent: TokenStream2 = variant_reads_absent(variant, field, own_schema)?;
                quote! {
                    #support::VariantShape::Newtype {
                        schema: <#ty as __json_schema_rs::ToJsonSchema>::json_schema_with,
                        flattened: <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened,
                        reads_absent: #reads_absent,
                    }
                }
            }
            Fields::Unnamed(unnamed) => {
                let read: Vec<&Field> = read_tuple_fields(unnamed.unnamed.iter())?;
                // serde takes no `default` on an enum, so only a field's own counts.
                let required: usize = required_tuple_len(&read, false)?;
                let items: Vec<Type> = read
                    .into_iter()
                    .map(schema_type)
                    .collect::<SynResult<Vec<Type>>>()?;
                quote! {
                    #support::VariantShape::Tuple {
                        items: &[#(<#items as __json_schema_rs::ToJsonSchema>::json_schema_with),*],
                        required: #required,
                    }
                }
            }
            Fields::Named(named) => {
                let spec: TokenStream2 =
                    variant_object_spec(name, variant, named, (fields_rule, denies))?;
                quote! { #support::VariantShape::Struct(#spec) }
            }
        };
        let untagged: bool = serde_has(&variant.attrs, "untagged")?;
        let other: bool = serde_has(&variant.attrs, "other")?;
        let aliases: Vec<LitStr> =
            serde_aliases(&variant.attrs, &variant_name, variant.ident.span())?;
        specs.push(quote! {
            #support::VariantSpec {
                name: #name_lit,
                aliases: &[#(#aliases),*],
                doc: &[#(#doc),*],
                shape: #shape,
                untagged: #untagged,
                other: #other,
            }
        });
    }
    Ok(quote! {
        #support::enum_schema(
            generator,
            const {
                &#support::EnumSpec {
                    tagging: #tagging,
                    variants: &[#(#specs),*],
                    denies: #denies,
                    flattened: #flattened,
                }
            },
        )
    })
}

/// The schema of an enum of unit variants: its variants' values as `enum` (`const` for one
/// variant).
///
/// A variant's value is its `#[json_schema(value = <JSON literal>)]`, else its serde name as a
/// string. When every value is a serde name the schema also has `"type": "string"`; when any
/// variant has `value`, the values may be of any JSON type and no `type` is emitted. An enum
/// with no variants is `{"enum": []}`, which no instance matches.
///
/// The values are static data (a serde name is a string, a `value` literal a fn that builds
/// it), turned into `enum` / `const` by one library call whatever the number of variants.
fn value_enum_body(
    container: &ContainerExprs,
    variants: &[&Variant],
    rule: Option<RenameRule>,
) -> SynResult<TokenStream2> {
    let support: TokenStream2 = support();
    let mut values: Vec<TokenStream2> = Vec::new();
    let mut any_explicit_value: bool = false;
    for variant in variants {
        if let Some(tokens) = variant_value_tokens(variant)? {
            any_explicit_value = true;
            values.push(quote! { #support::EnumValue::Json(|| ::serde_json::json!(#tokens)) });
        } else {
            let external: String = variant_external_name(variant, rule)?;
            let lit: LitStr = LitStr::new(&external, variant.ident.span());
            values.push(quote! { #support::EnumValue::Name(#lit) });
            for alias in serde_aliases(&variant.attrs, &external, variant.ident.span())? {
                values.push(quote! { #support::EnumValue::Name(#alias) });
            }
        }
    }

    let type_expr: TokenStream2 = if any_explicit_value || values.is_empty() {
        quote! { None }
    } else {
        quote! { Some(__json_schema_rs::TypeSet::from(__json_schema_rs::JsonType::String)) }
    };

    let ContainerExprs {
        title,
        description,
        comment,
        id_expr,
        ..
    } = container;
    Ok(quote! {
        let _ = generator;
        let (enum_values, const_value): (
            ::core::option::Option<::std::vec::Vec<::serde_json::Value>>,
            ::core::option::Option<::serde_json::Value>,
        ) = #support::value_enum_keywords(const { &[#(#values),*] });
        __json_schema_rs::JsonSchema {
            id: #id_expr,
            type_: #type_expr,
            title: #title,
            description: #description,
            comment: #comment,
            enum_values,
            const_value,
            ..__json_schema_rs::JsonSchema::default()
        }
    })
}

/// `names` as `` `a`, `b` or `c` ``.
pub(crate) fn one_of(names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{closest_key, edit_distance, expand_to_json_schema};
    use syn::DeriveInput;

    /// An error's message and the column its span starts at (every source is one line).
    type Located = (String, usize);

    /// Every error `expand_to_json_schema` gives for `source`, each with where it points.
    fn expansion_errors(source: &str) -> Vec<Located> {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        expand_to_json_schema(input)
            .err()
            .map_or_else(Vec::new, |errors: syn::Error| {
                errors
                    .into_iter()
                    .map(|error: syn::Error| (error.to_string(), error.span().start().column))
                    .collect()
            })
    }

    /// The column of the first `needle` in `source`.
    fn column(source: &str, needle: &str) -> usize {
        source.find(needle).expect("needle in source")
    }

    const STRUCT_KEYS: &str = "`crate`, `bound`, `id`, `title`, `description` or `comment`";
    const FIELD_KEYS: &str = "`required`, `with`, `schema_with`, `description`, `default`, \
        `deprecated`, `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, \
        `multiple_of`, `min_length`, `max_length`, `pattern`, `min_items`, `max_items` or \
        `unique_items`";

    /// The error message `expand_to_json_schema` gives for `source`, or `None` when it expands.
    fn expansion_error(source: &str) -> Option<String> {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        expand_to_json_schema(input)
            .err()
            .map(|error: syn::Error| error.to_string())
    }

    #[test]
    fn crate_that_is_not_a_path_is_an_error() {
        let expected: Option<String> = Some("`not a path` is not a Rust path".to_string());
        let actual: Option<String> =
            expansion_error(r#"#[json_schema(crate = "not a path")] struct S { a: i32 }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn crate_beside_other_container_keys_expands() {
        let expected: Option<String> = None;
        let actual: Option<String> = expansion_error(
            r#"#[json_schema(title = "T", crate = "crate::facade::jsr", id = "urn:t")] struct S { a: i32 }"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn internally_tagged_tuple_variant_is_an_error() {
        let expected: Option<String> = Some(
            "serde cannot deserialize a tuple variant of an internally tagged enum".to_string(),
        );
        let actual: Option<String> =
            expansion_error(r#"#[serde(tag = "t")] enum E { A(i32, i32) }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn internally_tagged_untagged_tuple_variant_expands() {
        let expected: Option<String> = None;
        let actual: Option<String> = expansion_error(
            r#"#[serde(tag = "t")] enum E { A { x: i32 }, #[serde(untagged)] B(i32, i32) }"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_on_a_variant_of_a_non_unit_enum_is_an_error() {
        let expected: Option<String> = Some(
            "json_schema(value = ...) applies to the variants of an enum of unit variants only"
                .to_string(),
        );
        let actual: Option<String> =
            expansion_error("enum E { #[json_schema(value = 1)] A, B(i32) }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_without_a_field_that_is_not_skipped_is_an_error() {
        let no_field: String =
            "#[serde(transparent)] needs one field that is not skipped".to_string();
        let expected: Vec<Option<String>> = vec![Some(no_field); 5];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(skip)] a: i32 }",
            "#[serde(transparent)] struct S { #[serde(skip_deserializing)] a: i32 }",
            "#[serde(transparent)] struct S {}",
            "#[serde(transparent)] struct S();",
            "#[serde(transparent)] struct S;",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_enum_is_an_error() {
        let expected: Option<String> =
            Some("#[serde(transparent)] applies to structs only".to_string());
        let actual: Option<String> = expansion_error("#[serde(transparent)] enum E { A }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_with_one_field_that_serde_reads_expands() {
        let expected: Vec<Option<String>> = vec![None; 5];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(default)] a: i32, b: i32 }",
            "#[serde(transparent)] struct S { #[serde(skip)] a: i32, b: i32 }",
            "#[serde(transparent)] struct S(PhantomData<i32>, i32);",
            "#[serde(transparent)] struct S { a: core::marker::PhantomData<i32>, b: i32 }",
            "#[serde(transparent, default)] struct S { a: i32 }",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    /// serde's `Deserialize` derive rejects these, but a type that derives only `Serialize` (or
    /// no serde trait) is valid, so the derive expands them, reading the first kept field.
    #[test]
    fn transparent_without_exactly_one_field_that_serde_reads_expands() {
        let expected: Vec<Option<String>> = vec![None; 7];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(default)] a: i32 }",
            r#"#[serde(transparent)] struct S { #[serde(default = "f")] a: i32 }"#,
            "#[serde(transparent)] struct S { a: PhantomData<i32> }",
            "#[serde(transparent, default)] struct S(#[serde(default)] i32, std::marker::PhantomData<u8>);",
            "#[serde(transparent)] struct S { a: i32, b: i32 }",
            "#[serde(transparent)] struct S(i32, #[serde(skip_serializing)] i32);",
            "#[serde(transparent, default)] struct S { #[serde(default)] a: i32, b: i32, c: i32 }",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attributes_accept_the_bare_flag_and_boolean_literals() {
        let expected: Vec<Option<String>> = vec![None; 9];
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .flat_map(|flag: &&str| {
                [String::new(), " = true".to_string(), " = false".to_string()].map(
                    |rest: String| {
                        expansion_error(&format!(
                            "struct S {{ #[json_schema({flag}{rest})] a: Vec<i32> }}"
                        ))
                    },
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attribute_with_a_non_boolean_value_is_an_error() {
        let expected: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                Some(format!(
                    "json_schema({flag} = ...) requires a boolean literal (true or false)"
                ))
            })
            .collect();
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                expansion_error(&format!(
                    "struct S {{ #[json_schema({flag} = \"yes\")] a: Vec<i32> }}"
                ))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attribute_with_arguments_is_an_error() {
        let expected: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                Some(format!(
                    "json_schema({flag}) takes no arguments; write `{flag}` or `{flag} = true`"
                ))
            })
            .collect();
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                expansion_error(&format!(
                    "struct S {{ #[json_schema({flag}(true))] a: Vec<i32> }}"
                ))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_container_attributes_reject_other_forms() {
        let expected: Vec<Option<String>> = vec![
            None,
            None,
            Some(
                "json_schema(one_of = ...) requires a boolean literal (true or false)".to_string(),
            ),
            Some(
                "json_schema(flatten_single_entry) takes no arguments; write \
                 `flatten_single_entry` or `flatten_single_entry = true`"
                    .to_string(),
            ),
        ];
        let actual: Vec<Option<String>> = [
            "one_of = true",
            "flatten_single_entry = false",
            "one_of = 1",
            "flatten_single_entry(x)",
        ]
        .iter()
        .map(|arg: &&str| {
            expansion_error(&format!(
                "#[serde(untagged)] #[json_schema({arg})] enum E {{ A(i32), B(String) }}"
            ))
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unparsable_from_type_is_an_error() {
        let expected: bool = true;
        let actual: bool = expansion_error(r#"#[serde(from = "not a type")] struct S;"#)
            .is_some_and(|message: String| message.starts_with("serde(from = \"not a type\"): "));
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_values_that_are_not_strings_are_errors_at_the_value() {
        let keys: [&str; 6] = ["rename", "alias", "tag", "content", "from", "try_from"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("#[serde({key} = 1)] enum E {{ A {{ v: u8 }} }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("serde({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_rename_list_value_that_is_not_a_string_is_an_error_at_the_value() {
        let source: &str = "struct S { #[serde(rename(deserialize = 1))] a: i32 }";
        let expected: Vec<Located> = vec![(
            "serde(rename = ...) requires a string literal".to_string(),
            column(source, "1)"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_string_argument_without_a_value_is_an_error() {
        let expected: Option<String> = Some("expected `=`".to_string());
        let actual: Option<String> = expansion_error("#[serde(tag)] enum E { A { v: u8 } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_tag_in_the_list_form_is_an_error() {
        let expected: Option<String> = Some("expected `=`".to_string());
        let actual: Option<String> =
            expansion_error(r#"#[serde(tag(deserialize = "t"))] enum E { A { v: u8 } }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_flag_with_a_value_is_an_error() {
        let expected: Option<String> = Some("expected `,`".to_string());
        let actual: Option<String> =
            expansion_error("#[serde(untagged = true)] enum E { A { v: u8 } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_struct_key_is_an_error_at_the_key() {
        let source: &str = r#"#[json_schema(colour = "red")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            format!("unknown json_schema key `colour` on a struct; expected {STRUCT_KEYS}"),
            column(source, "colour"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_struct_key_suggests_the_closest() {
        let source: &str = r#"#[json_schema(titel = "x")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            format!(
                "unknown json_schema key `titel` on a struct (did you mean `title`?); expected \
                 {STRUCT_KEYS}"
            ),
            column(source, "titel"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_container_string_keys_are_errors_at_the_value() {
        let keys: [&str; 5] = ["crate", "id", "title", "description", "comment"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("#[json_schema({key} = 1)] struct S {{ a: i32 }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("json_schema({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn string_key_without_a_value_is_an_error() {
        let source: &str = "#[json_schema(title)] struct S { a: i32 }";
        let expected: Vec<Located> = vec![(
            "json_schema(title = ...) requires a string literal".to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_only_key_on_a_struct_is_an_error() {
        let source: &str = "#[json_schema(one_of)] struct S { a: i32 }";
        let expected: Vec<Located> = vec![(
            format!(
                "json_schema key `one_of` does not apply to a struct; it applies to untagged \
                 enums; expected {STRUCT_KEYS}"
            ),
            column(source, "one_of"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newtype_constraint_on_a_plain_struct_is_an_error() {
        let source: &str = "#[json_schema(min_length = 1)] struct S { a: String }";
        let expected: Vec<Located> = vec![(
            format!(
                "json_schema key `min_length` does not apply to a struct; it applies to newtype \
                 structs and named fields; expected {STRUCT_KEYS}"
            ),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_newtype_key_suggests_the_closest() {
        let source: &str = "#[json_schema(min_lenght = 1)] struct N(String);";
        let expected: Vec<Located> = vec![(
            "unknown json_schema key `min_lenght` on a newtype struct (did you mean \
             `min_length`?); expected `crate`, `bound`, `id`, `title`, `description`, \
             `comment`, `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, `multiple_of`, \
             `min_length`, `max_length` or `pattern`"
                .to_string(),
            column(source, "min_lenght"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_newtype_keys_are_errors_at_the_value() {
        let source: &str =
            r#"#[json_schema(pattern = 1, min_length = "1", minimum = "0")] struct N(String);"#;
        let expected: Vec<Located> = vec![
            (
                "json_schema(pattern = ...) requires a string literal".to_string(),
                column(source, "1,"),
            ),
            (
                "json_schema(min_length = ...) requires a non-negative integer literal".to_string(),
                column(source, r#""1""#),
            ),
            (
                "json_schema(minimum = ...) requires an integer or float literal".to_string(),
                column(source, r#""0""#),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_struct_takes_newtype_keys() {
        let expected: Vec<Located> = Vec::new();
        let actual: Vec<Located> = expansion_errors(
            "#[serde(transparent)] #[json_schema(min_length = 1, maximum = 2)] struct T { a: String }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_enum_key_suggests_the_closest() {
        let source: &str = "#[serde(untagged)] #[json_schema(oneof)] enum E { A(i32), B(String) }";
        let expected: Vec<Located> = vec![(
            "unknown json_schema key `oneof` on an untagged enum (did you mean `one_of`?); expected \
             `crate`, `bound`, `id`, `title`, `description`, `comment`, `one_of` or \
             `flatten_single_entry`"
                .to_string(),
            column(source, "oneof"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_enum_string_key_is_an_error_at_the_value() {
        let source: &str = "#[json_schema(title = 1)] enum E { A, B }";
        let expected: Vec<Located> = vec![(
            "json_schema(title = ...) requires a string literal".to_string(),
            column(source, "1)"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn forwarded_type_takes_only_crate_and_bound() {
        let source: &str =
            r#"#[serde(from = "u8")] #[json_schema(crate = "jsr", title = "T")] struct S(u8);"#;
        let expected: Vec<Located> = vec![(
            "json_schema key `title` does not apply to a type with `#[serde(from)]` or \
             `#[serde(try_from)]`; it applies to structs and enums; expected `crate` or `bound`"
                .to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_field_key_is_an_error_at_the_key() {
        let source: &str = "struct S { #[json_schema(format = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            format!("unknown json_schema key `format` on a field; expected {FIELD_KEYS}"),
            column(source, "format"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_field_key_suggests_the_closest() {
        let source: &str = "struct S { #[json_schema(minLength = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            format!(
                "unknown json_schema key `minLength` on a field (did you mean `min_length`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "minLength"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_field_string_keys_are_errors_at_the_value() {
        let keys: [&str; 4] = ["description", "pattern", "with", "schema_with"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("struct S {{ #[json_schema({key} = 1)] a: String }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("json_schema({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn skipped_field_keys_are_checked() {
        let source: &str = "struct S { #[serde(skip)] #[json_schema(maximun = 1)] a: i32 }";
        let expected: Vec<Located> = vec![(
            format!(
                "unknown json_schema key `maximun` on a field (did you mean `maximum`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "maximun"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_struct_variant_field_key_suggests_the_closest() {
        let source: &str = "enum E { A { #[json_schema(requird)] a: Option<i32> } }";
        let expected: Vec<Located> = vec![(
            format!(
                "unknown json_schema key `requird` on a field (did you mean `required`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "requird"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_variant_field_takes_only_with() {
        let source: &str = r#"enum E { A(#[json_schema(wiht = "u8")] i32), B(#[json_schema(with = 1)] i32, i32) }"#;
        let expected: Vec<Located> = vec![
            (
                "unknown json_schema key `wiht` on a tuple variant's field (did you mean \
                 `with`?); expected `with`"
                    .to_string(),
                column(source, "wiht"),
            ),
            (
                "json_schema(with = ...) requires a string literal".to_string(),
                column(source, "1)"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newtype_struct_field_takes_no_keys() {
        let source: &str = "struct N(#[json_schema(min_length = 1)] String);";
        let expected: Vec<Located> = vec![(
            "json_schema key `min_length` does not apply to the field of a newtype or \
             transparent struct, which takes no keys; it applies to newtype structs and named \
             fields"
                .to_string(),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_struct_field_takes_no_keys() {
        let source: &str =
            "#[serde(transparent)] struct T { #[json_schema(min_length = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            "json_schema key `min_length` does not apply to the field of a newtype or \
             transparent struct, which takes no keys; it applies to newtype structs and named \
             fields"
                .to_string(),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_struct_field_takes_no_keys() {
        let source: &str = "struct P(#[json_schema(minimum = 0)] i32, i32);";
        let expected: Vec<Located> = vec![(
            "json_schema key `minimum` does not apply to a tuple struct field, which takes no \
             keys; it applies to newtype structs and named fields"
                .to_string(),
            column(source, "minimum"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_variant_key_is_an_error_at_the_key() {
        let source: &str = "enum E { #[json_schema(title = 1)] A }";
        let expected: Vec<Located> = vec![(
            "json_schema key `title` does not apply to an enum variant; it applies to structs \
             and enums; expected `value`"
                .to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_variant_key_suggests_the_closest() {
        let source: &str = "enum E { #[json_schema(valeu = 1)] A }";
        let expected: Vec<Located> = vec![(
            "unknown json_schema key `valeu` on an enum variant (did you mean `value`?); \
             expected `value`"
                .to_string(),
            column(source, "valeu"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_key_is_an_error_at_the_repeat() {
        let source: &str = r#"#[json_schema(title = "a")] #[json_schema(title = "b")] enum E { #[json_schema(value = 1, value = 2)] A }"#;
        let expected: Vec<Located> = vec![
            (
                "json_schema key `title` given twice".to_string(),
                column(source, r#"title = "b""#),
            ),
            (
                "json_schema key `value` given twice".to_string(),
                column(source, "value = 2"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_key_is_an_error() {
        let source: &str = r#"#[json_schema(a::title = "x")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            "expected a json_schema key, not a path".to_string(),
            column(source, "a::title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_bad_key_is_reported_at_once() {
        let source: &str = r#"#[json_schema(titel = "x")] struct S { #[json_schema(min_lenght = 1)] a: String, #[json_schema(pattern = 1)] b: String }"#;
        let expected: Vec<String> = vec![
            format!(
                "unknown json_schema key `titel` on a struct (did you mean `title`?); expected \
                 {STRUCT_KEYS}"
            ),
            format!(
                "unknown json_schema key `min_lenght` on a field (did you mean `min_length`?); \
                 expected {FIELD_KEYS}"
            ),
            "json_schema(pattern = ...) requires a string literal".to_string(),
        ];
        let actual: Vec<String> = expansion_errors(source)
            .into_iter()
            .map(|(message, _)| message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_valid_key_expands_in_its_position() {
        let expected: Vec<Vec<Located>> = vec![Vec::new(); 5];
        let actual: Vec<Vec<Located>> = [
            r#"#[json_schema(crate = "jsr", id = "urn:s", title = "S", description = "d", comment = "c")]
               struct S {
                   #[json_schema(required, description = "a", deprecated = false, minimum = -1,
                       maximum = 2.5, exclusive_minimum = 0, exclusive_maximum = 3,
                       multiple_of = 0.5, default = 1)]
                   a: Option<f64>,
                   #[json_schema(min_length = 1, max_length = 2, pattern = "^a", default = "a")]
                   b: String,
                   #[json_schema(min_items = 0, max_items = 3, unique_items = true, with = "Vec<u8>")]
                   c: Vec<u8>,
                   #[json_schema(schema_with = "f", default = true)]
                   d: bool,
               }"#,
            r#"#[json_schema(id = "urn:n", title = "N", description = "d", comment = "c",
                   minimum = 0, maximum = 9, exclusive_minimum = -1, exclusive_maximum = 10,
                   multiple_of = 1, min_length = 1, max_length = 2, pattern = "^a")]
               struct N(String);"#,
            r#"#[serde(untagged)]
               #[json_schema(id = "urn:e", title = "E", description = "d", comment = "c", one_of,
                   flatten_single_entry = false)]
               enum E { A(#[json_schema(with = "u8")] i32), B { #[json_schema(minimum = 0)] b: i32 } }"#,
            r#"enum V { #[json_schema(value = {"a": [1, null]})] A, #[json_schema(value = -3)] B }"#,
            r#"#[serde(try_from = "u8")] #[json_schema(crate = "jsr")] struct F(u8);"#,
        ]
        .iter()
        .map(|source: &&str| expansion_errors(source))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn untagged_enum_keys_on_a_tagged_or_value_enum_are_errors() {
        let enums: [&str; 4] = [
            "enum E { A(i32), B(String) }",
            r#"#[serde(tag = "t")] enum E { A { a: i32 }, B { b: String } }"#,
            r#"#[serde(tag = "t", content = "c")] enum E { A(i32), B(String) }"#,
            "enum E { A, B }",
        ];
        let cases: Vec<(&str, String)> = ["one_of", "flatten_single_entry"]
            .iter()
            .flat_map(|key: &&str| {
                enums
                    .iter()
                    .map(move |item: &&str| (*key, format!("#[json_schema({key})] {item}")))
            })
            .collect();
        let expected: Vec<Vec<Located>> = cases
            .iter()
            .map(|(key, source): &(&str, String)| {
                vec![(
                    format!(
                        "json_schema key `{key}` does not apply to a tagged enum; it applies to \
                         untagged enums; expected {STRUCT_KEYS}"
                    ),
                    column(source, key),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = cases
            .iter()
            .map(|(_, source): &(&str, String)| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn untagged_enum_takes_one_of_and_flatten_single_entry() {
        let expected: Vec<Located> = Vec::new();
        let actual: Vec<Located> = expansion_errors(
            "#[serde(untagged)] #[json_schema(one_of, flatten_single_entry)] enum E { A(i32), B(String) }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn forwarded_newtype_field_takes_no_keys() {
        let source: &str = r#"#[serde(from = "u8")] struct S(#[json_schema(minimum = 0)] u8);"#;
        let expected: Vec<Located> = vec![(
            "json_schema key `minimum` does not apply to the field of a type with \
             `#[serde(from)]` or `#[serde(try_from)]`, which takes no keys (its schema is the \
             source type's); it applies to newtype structs and named fields"
                .to_string(),
            column(source, "minimum"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misplaced_keys_say_where_they_apply() {
        let sources: [&str; 4] = [
            r#"struct S { #[json_schema(title = "t")] a: i32 }"#,
            "enum E { A(#[json_schema(value = 1)] i32) }",
            "struct S { #[json_schema(one_of)] a: i32 }",
            r#"enum E { A(#[json_schema(description = "d")] i32) }"#,
        ];
        let expected: Vec<String> = vec![
            format!(
                "json_schema key `title` does not apply to a field; it applies to structs and \
                 enums; expected {FIELD_KEYS}"
            ),
            "json_schema key `value` does not apply to a tuple variant's field; it applies to \
             enum variants; expected `with`"
                .to_string(),
            format!(
                "json_schema key `one_of` does not apply to a field; it applies to untagged \
                 enums; expected {FIELD_KEYS}"
            ),
            "json_schema key `description` does not apply to a tuple variant's field; it \
             applies to structs, enums and named fields; expected `with`"
                .to_string(),
        ];
        let actual: Vec<String> = sources
            .iter()
            .flat_map(|source: &&str| expansion_errors(source))
            .map(|(message, _)| message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_field_key_across_attributes_is_an_error_at_the_repeat() {
        let source: &str =
            "struct S { #[json_schema(required)] #[json_schema(required = true)] a: Option<i32> }";
        let expected: Vec<Located> = vec![(
            "json_schema key `required` given twice".to_string(),
            column(source, "required = true"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn edit_distance_counts_each_edit_once() {
        let expected: Vec<usize> = vec![0, 1, 1, 1, 1, 2, 3, 5];
        let actual: Vec<usize> = [
            ("title", "title"),
            ("titel", "title"),
            ("titl", "title"),
            ("tiitle", "title"),
            ("tiFle", "title"),
            ("minLength", "min_length"),
            ("abc", ""),
            ("", "title"),
        ]
        .iter()
        .map(|(a, b): &(&str, &str)| edit_distance(a, b))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn closest_key_suggests_only_near_names() {
        let names: [&str; 4] = ["min_length", "max_length", "minimum", "id"];
        let expected: Vec<Option<&str>> =
            vec![Some("min_length"), Some("minimum"), Some("id"), None, None];
        let actual: Vec<Option<&str>> = ["min_lenght", "minimun", "ib", "length", "zz"]
            .iter()
            .map(|written: &&str| closest_key(written, &names))
            .collect();
        assert_eq!(expected, actual);
    }

    /// The where clause of the impls the derive emits for `source`.
    fn derived_where_clause(source: &str) -> String {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        let generics: syn::Generics = super::bounded_generics(&input).expect("bounds");
        generics
            .where_clause
            .map_or_else(String::new, |clause: syn::WhereClause| {
                quote::quote!(#clause).to_string()
            })
    }

    #[test]
    fn a_type_without_parameters_has_no_where_clause() {
        let expected: &str = "";
        let actual: String = derived_where_clause("struct S { a: u8 }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn each_read_type_parameter_is_bounded_once() {
        let expected: &str =
            "where A : __json_schema_rs :: ToJsonSchema , B : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("struct S<A, B> { a: Vec<A>, b: Option<B>, c: A }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_lifetime_and_a_const_parameter_are_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause("struct S<'a, const N: usize> { a: &'a [u8; N] }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_only_in_phantom_data_is_not_bounded() {
        let expected: &str = "";
        let actual: String = derived_where_clause("struct S<T> { a: std::marker::PhantomData<T> }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_beside_phantom_data_is_bounded() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T> { a: PhantomData<T>, b: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause("struct S<T> { #[serde(skip_deserializing)] a: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_schema_with_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause(r#"struct S<T> { #[json_schema(schema_with = "f")] a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_with_type_is_bounded_instead_of_the_field_type() {
        let expected: &str = "where U : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause(r#"struct S<T, U> { #[json_schema(with = "Vec<U>")] a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_variant_is_not_bounded() {
        let expected: &str = "where B : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("enum E<A, B> { #[serde(skip)] A(A), B { b: B } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_newtype_variant_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String = derived_where_clause("enum E<A> { A(#[serde(skip)] A), B }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_newtype_field_is_bounded_even_when_skipped() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T>(#[serde(skip)] T);");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_forwarded_type_bounds_the_source_type_parameters() {
        let expected: &str = "where U : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause(r#"#[serde(from = "Vec<U>")] struct S<T, U> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_transparent_struct_bounds_only_its_read_field() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause(
            "#[serde(transparent)] struct S<T, U> { a: T, #[serde(skip)] b: U }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_associated_type_path_is_bounded_whole() {
        let expected: &str = "where T :: Item : __json_schema_rs :: ToJsonSchema , < U as Tr > :: Out : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("struct S<T, U> { a: Vec<T::Item>, b: <U as Tr>::Out }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_existing_where_clause_keeps_its_predicates_first() {
        let expected: &str = "where T : Copy , T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T> where T: Copy { a: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_bound_attribute_replaces_the_inferred_predicates() {
        let expected: &str = "where T : Clone";
        let actual: String =
            derived_where_clause(r#"#[json_schema(bound = "T: Clone")] struct S<T> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_empty_bound_attribute_leaves_no_where_clause() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause(r#"#[json_schema(bound = "")] struct S<T> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_bound_that_is_not_where_predicates_is_an_error_at_the_value() {
        let source: &str = r#"#[json_schema(bound = "T Clone")] struct S<T> { a: T }"#;
        let expected: Vec<Located> = vec![(
            "json_schema(bound = \"T Clone\"): expected `:`".to_string(),
            column(source, r#""T Clone""#),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_bound_on_a_field_is_an_error() {
        let expected: Option<String> = Some(
            "json_schema key `bound` does not apply to a field; it applies to structs and enums; \
             expected "
                .to_string()
                + FIELD_KEYS,
        );
        let actual: Option<String> =
            expansion_error(r#"struct S<T> { #[json_schema(bound = "T: Clone")] a: T }"#);
        assert_eq!(expected, actual);
    }
}
