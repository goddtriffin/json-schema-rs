//! The reader of `#[derive(ToJsonSchema)]`: a `syn::DeriveInput` with its `serde` and `json_schema`
//! attributes, read into a [`TypeModel`] as serde deserializes the type. Every attribute rule and every
//! error of the derive lives here; the macro's emitter turns the model into tokens and reads no
//! attribute. The model borrows the input's types, idents and doc expressions instead of cloning
//! them.
//!
//! Every function is `#[inline]`, so it is compiled into the calling crate, as it was when the
//! reader lived in the macro: compiled here instead, the derive's expansion ran about 7% slower
//! (`make benchmark_reverse`).

use crate::codes::{self, Code};
use crate::depth;
use crate::model::{
    AdjacentKeys, Body, Bound, Container, DefaultValue, Description, Doc, EnumKeys, EnumModel,
    EnumValue, ExtraKeywords, FieldModel, FlattenModel, NewtypeModel, NumericLiteral, ObjectModel,
    Omitted, Positional, ReadsAbsent, Required, SchemaOf, StructTag, Tagging, TakenKeys, TypeModel,
    TypeRef, Validation, VariantClosure, VariantKeys, VariantModel, VariantReads, VariantShape,
    WrittenOnly,
};
use crate::rename_rule::{RenameRule, rename_rule_from_attrs, written_rename_rule_from_attrs};
use crate::validation::read_validation;
use proc_macro2::TokenStream as TokenStream2;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, DeriveInput, Error, Expr, Field, Fields, Ident, Lit, LitStr, Meta,
    Result as SynResult, Token, Type, Variant, WherePredicate,
};

/// Collects the values of `#[doc = ...]` attributes (what `///` desugars to), in order.
///
/// A value is a string literal or, as rustc allows, a macro that expands to one
/// (`include_str!`, `concat!`); both are kept as expressions and evaluated in the generated
/// code, so no doc line is dropped. List-form attributes (`#[doc(hidden)]`) carry no text and
/// are skipped.
#[inline]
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

/// Every type whose `ToJsonSchema` the derive of `input` uses: the `from` / `try_from` type, the
/// field of a newtype or transparent struct, else the schema type of every field serde reads
/// (none for one with `schema_with`, which names a function).
#[inline]
fn read_types(input: &DeriveInput) -> SynResult<Vec<TypeRef<'_>>> {
    if let Some(ty) = forwarded_type(&input.ident, &input.attrs)? {
        return Ok(vec![TypeRef::Parsed(Box::new(ty))]);
    }
    if let Some(field) = transparent_field(&input.ident, &input.attrs, &input.data)? {
        return Ok(vec![TypeRef::Written(&field.ty)]);
    }
    let mut types: Vec<TypeRef<'_>> = Vec::new();
    match &input.data {
        syn::Data::Struct(data_struct) => match &data_struct.fields {
            Fields::Named(named) => named_field_types(named.named.iter(), &mut types)?,
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                types.push(TypeRef::Written(&unnamed.unnamed[0].ty));
            }
            Fields::Unnamed(unnamed) => types.extend(
                read_tuple_fields(unnamed.unnamed.iter())?
                    .into_iter()
                    .map(|field: &Field| TypeRef::Written(&field.ty)),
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
#[inline]
fn named_field_types<'a>(
    fields: impl Iterator<Item = &'a Field>,
    types: &mut Vec<TypeRef<'a>>,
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
    /// `key = <JSON literal>` (see [`JsonSchemaMeta`]).
    Json,
    /// `key("name" = <JSON literal>, ...)` (see [`extend_entries`]).
    Extend,
    /// `key = <expression>`, not a string literal: a transform (see [`transform_value`]).
    Transform,
}

const CONTAINER_KEYS: [(&str, ValueKind); 12] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("rename", ValueKind::String),
    ("inline", ValueKind::Flag),
    ("deprecated", ValueKind::Flag),
    ("example", ValueKind::Json),
    ("extend", ValueKind::Extend),
    ("transform", ValueKind::Transform),
];

const ENUM_KEYS: [(&str, ValueKind); 13] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("rename", ValueKind::String),
    ("inline", ValueKind::Flag),
    ("deprecated", ValueKind::Flag),
    ("example", ValueKind::Json),
    ("extend", ValueKind::Extend),
    ("repr", ValueKind::Flag),
    ("transform", ValueKind::Transform),
];

const NEWTYPE_KEYS: [(&str, ValueKind); 20] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("rename", ValueKind::String),
    ("inline", ValueKind::Flag),
    ("deprecated", ValueKind::Flag),
    ("example", ValueKind::Json),
    ("extend", ValueKind::Extend),
    ("minimum", ValueKind::Number),
    ("maximum", ValueKind::Number),
    ("exclusive_minimum", ValueKind::Number),
    ("exclusive_maximum", ValueKind::Number),
    ("multiple_of", ValueKind::Number),
    ("min_length", ValueKind::Count),
    ("max_length", ValueKind::Count),
    ("pattern", ValueKind::String),
    ("transform", ValueKind::Transform),
];

const UNTAGGED_ENUM_KEYS: [(&str, ValueKind); 14] = [
    ("crate", ValueKind::String),
    ("bound", ValueKind::String),
    ("id", ValueKind::String),
    ("title", ValueKind::String),
    ("description", ValueKind::String),
    ("comment", ValueKind::String),
    ("rename", ValueKind::String),
    ("inline", ValueKind::Flag),
    ("deprecated", ValueKind::Flag),
    ("example", ValueKind::Json),
    ("extend", ValueKind::Extend),
    ("one_of", ValueKind::Flag),
    ("flatten_single_entry", ValueKind::Flag),
    ("transform", ValueKind::Transform),
];

const FIELD_KEYS: [(&str, ValueKind); 20] = [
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
    ("example", ValueKind::Json),
    ("extend", ValueKind::Extend),
    ("transform", ValueKind::Transform),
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
            Position::Struct => &CONTAINER_KEYS,
            Position::Enum => &ENUM_KEYS,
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
#[inline]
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
        if takes(Position::Enum) {
            places.push("enums without `#[serde(untagged)]`");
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
#[inline]
fn unknown_key(key: &Ident, position: Position) -> Error {
    let written: String = key.unraw().to_string();
    let names: Vec<&str> = position.keys().iter().map(|(name, _)| *name).collect();
    let places: Vec<&str> = places_taking(&written);
    let (code, mut message): (Code, String) = if places.is_empty() {
        let suggestion: String = closest_key(&written, &names)
            .map_or_else(String::new, |name: &str| {
                format!(" (did you mean `{name}`?)")
            });
        (
            codes::UNKNOWN_ATTRIBUTE_KEY,
            format!(
                "unknown json_schema key `{written}` on {}{suggestion}",
                position.name()
            ),
        )
    } else {
        (
            codes::MISPLACED_ATTRIBUTE_KEY,
            format!(
                "json_schema key `{written}` does not apply to {}; it applies to {}",
                position.name(),
                and_list(&places)
            ),
        )
    };
    if !names.is_empty() {
        message.push_str("; expected ");
        message.push_str(&one_of(&names));
    }
    Error::new_spanned(key, code.label(message))
}

/// `items` joined as prose: `a`, `a and b`, `a, b and c`.
#[inline]
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// The name in `names` nearest to `written` by [`edit_distance`] (the first on a tie), if it is
/// near enough to be a typo of it: at most one edit per three characters.
#[inline]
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
#[inline]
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

/// One argument of a `#[json_schema(...)]` attribute. The value of `value = ...` and
/// `example = ...` is JSON in `serde_json::json!` syntax (`{"a": null}` is no Rust expression),
/// so its tokens up to the next top-level comma are kept as written, in an [`Expr::Verbatim`].
struct JsonSchemaMeta(Meta);

impl Parse for JsonSchemaMeta {
    fn parse(input: ParseStream<'_>) -> SynResult<Self> {
        let ahead = input.fork();
        let json: bool = ahead
            .call(Ident::parse_any)
            .is_ok_and(|key: Ident| key == "value" || key == "example")
            && ahead.peek(Token![=]);
        if !json {
            return input.parse().map(JsonSchemaMeta);
        }
        let key: Ident = input.call(Ident::parse_any)?;
        let eq_token: Token![=] = input.parse()?;
        let tokens: TokenStream2 = json_tokens(input)?;
        if tokens.is_empty() {
            return Err(Error::new_spanned(
                &key,
                codes::INVALID_ATTRIBUTE_VALUE
                    .label(format!("json_schema({key} = ...) requires a JSON literal")),
            ));
        }
        Ok(JsonSchemaMeta(Meta::NameValue(syn::MetaNameValue {
            path: key.into(),
            eq_token,
            value: Expr::Verbatim(tokens),
        })))
    }
}

/// The tokens of `input` up to the next top-level comma.
#[inline]
fn json_tokens(input: ParseStream<'_>) -> SynResult<TokenStream2> {
    let mut tokens: TokenStream2 = TokenStream2::new();
    while !input.is_empty() && !input.peek(Token![,]) {
        tokens.extend(std::iter::once(input.parse::<proc_macro2::TokenTree>()?));
    }
    Ok(tokens)
}

/// The arguments of one `#[json_schema(...)]` attribute.
#[inline]
fn parse_json_schema_metas(attr: &Attribute) -> SynResult<Vec<Meta>> {
    let metas: Punctuated<JsonSchemaMeta, Token![,]> =
        attr.parse_args_with(Punctuated::parse_terminated)?;
    Ok(metas
        .into_iter()
        .map(|JsonSchemaMeta(meta): JsonSchemaMeta| meta)
        .collect())
}

/// [`parse_json_schema_metas`], parsed once per [`read_model`] call (see [`PARSED`]).
#[inline]
fn json_schema_metas(attr: &Attribute) -> SynResult<Rc<[Meta]>> {
    let key: usize = std::ptr::from_ref(attr) as usize;
    if let Some(known) = PARSED.with_borrow(|parsed| parsed.json_schema.get(&key).cloned()) {
        return known;
    }
    let metas: SynResult<Rc<[Meta]>> = parse_json_schema_metas(attr).map(Rc::from);
    PARSED.with_borrow_mut(|parsed| parsed.json_schema.insert(key, metas.clone()));
    metas
}

/// The `key` argument of the `#[json_schema(...)]` attributes in `attrs`, if present (a key
/// appears at most once: [`check_attrs`] rejects a repeat).
#[inline]
fn json_schema_arg(attrs: &[Attribute], key: &str) -> SynResult<Option<Meta>> {
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        if let Some(meta) = json_schema_metas(attr)?
            .iter()
            .find(|meta: &&Meta| meta.path().is_ident(key))
        {
            return Ok(Some(meta.clone()));
        }
    }
    Ok(None)
}

/// The error `message` about the value of `meta`, at that value (or at `meta` when it has none).
#[inline]
fn value_error(meta: &Meta, message: impl Display) -> Error {
    let code: Code = codes::INVALID_ATTRIBUTE_VALUE;
    match meta {
        Meta::NameValue(nv) => Error::new_spanned(&nv.value, code.label(message)),
        Meta::Path(_) | Meta::List(_) => Error::new_spanned(meta, code.label(message)),
    }
}

/// `expr` without the invisible groups around it: a `macro_rules!` fragment (`$t:literal`,
/// `$e:expr`) reaches a derive inside one, or several when macros nest.
#[inline]
fn ungrouped(mut expr: &Expr) -> &Expr {
    while let Expr::Group(group) = expr {
        expr = &group.expr;
    }
    expr
}

/// [`ungrouped`] for a type (`$t:ty`), also without the parentheses around it (`(Option<u8>)`).
#[inline]
pub(crate) fn ungrouped_type(mut ty: &Type) -> &Type {
    while let Type::Group(syn::TypeGroup { elem, .. }) | Type::Paren(syn::TypeParen { elem, .. }) =
        ty
    {
        ty = elem;
    }
    ty
}

/// The string literal of `key = "..."`.
#[inline]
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
#[inline]
fn flag_value(meta: &Meta, key: &str) -> SynResult<bool> {
    match meta {
        Meta::Path(_) => Ok(true),
        Meta::NameValue(nv) => match ungrouped(&nv.value) {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Bool(b), ..
            }) => Ok(b.value()),
            other => Err(Error::new_spanned(
                other,
                codes::INVALID_ATTRIBUTE_VALUE.label(format!(
                    "json_schema({key} = ...) requires a boolean literal (true or false)"
                )),
            )),
        },
        Meta::List(list) => Err(Error::new_spanned(
            list,
            codes::INVALID_ATTRIBUTE_VALUE.label(format!(
                "json_schema({key}) takes no arguments; write `{key}` or `{key} = true`"
            )),
        )),
    }
}

/// The non-negative integer of `key = N`.
#[inline]
fn count_value(meta: &Meta, key: &str) -> SynResult<u64> {
    if let Meta::NameValue(nv) = meta
        && let Expr::Lit(syn::ExprLit {
            lit: Lit::Int(lit), ..
        }) = ungrouped(&nv.value)
    {
        return lit
            .base10_parse()
            .map_err(|error: Error| codes::coded(error, codes::INVALID_ATTRIBUTE_VALUE));
    }
    Err(value_error(
        meta,
        format!("json_schema({key} = ...) requires a non-negative integer literal"),
    ))
}

/// The integer or float literal of `key = N`, optionally negated, as written.
#[inline]
fn number_value(meta: &Meta, key: &str) -> SynResult<NumericLiteral> {
    match meta {
        Meta::NameValue(nv) => numeric_literal(&nv.value, key),
        Meta::Path(_) | Meta::List(_) => Err(value_error(
            meta,
            format!("json_schema({key} = ...) requires an integer or float literal"),
        )),
    }
}

/// `default = <literal>`: a string, a boolean, or an integer or float literal (optionally
/// negated), kept exact (`18446744073709551615`, `-5`, `2.5`).
#[inline]
fn default_value(meta: &Meta) -> SynResult<DefaultValue> {
    let error = || {
        value_error(
            meta,
            "json_schema(default = ...) requires a string, integer, float, or bool literal",
        )
    };
    let Meta::NameValue(nv) = meta else {
        return Err(error());
    };
    let expr: &Expr = ungrouped(&nv.value);
    if let Expr::Lit(expr_lit) = expr {
        match &expr_lit.lit {
            Lit::Str(lit) => return Ok(DefaultValue::String(lit.clone())),
            Lit::Bool(lit) => return Ok(DefaultValue::Bool(lit.clone())),
            _ => {}
        }
    }
    let number: NumericLiteral = numeric_literal(expr, "default").map_err(|_| error())?;
    Ok(DefaultValue::Number(number))
}

/// Checks that `meta`'s value has the type `kind` asks for.
#[inline]
fn check_value(meta: &Meta, key: &str, kind: ValueKind) -> SynResult<()> {
    match kind {
        ValueKind::String => string_value(meta, key).map(drop),
        ValueKind::Flag => flag_value(meta, key).map(drop),
        ValueKind::Count => count_value(meta, key).map(drop),
        ValueKind::Number => number_value(meta, key).map(drop),
        ValueKind::Default => default_value(meta).map(drop),
        ValueKind::Json => json_tokens_value(meta, key).map(drop),
        ValueKind::Extend => extend_entries(meta).map(drop),
        ValueKind::Transform => transform_value(meta).map(drop),
    }
}

/// The tokens of `key = <JSON literal>`.
#[inline]
fn json_tokens_value(meta: &Meta, key: &str) -> SynResult<TokenStream2> {
    if let Meta::NameValue(nv) = meta
        && let Expr::Verbatim(tokens) = &nv.value
    {
        return Ok(tokens.clone());
    }
    Err(value_error(
        meta,
        format!("json_schema({key} = ...) requires a JSON literal"),
    ))
}

/// The keywords of `extend("name" = <JSON literal>, ...)`, in order: at least one, each a string
/// literal given once in the list, and none `$id`, which moves the base of every `$ref` in the
/// schema.
#[inline]
fn extend_entries(meta: &Meta) -> SynResult<Vec<(LitStr, TokenStream2)>> {
    let usage = || "json_schema(extend(...)) takes keywords as `\"name\" = <JSON literal>`, separated by commas";
    let Meta::List(list) = meta else {
        return Err(value_error(meta, usage()));
    };
    let entries: Vec<(LitStr, TokenStream2)> = list.parse_args_with(|input: ParseStream<'_>| {
        let mut entries: Vec<(LitStr, TokenStream2)> = Vec::new();
        while !input.is_empty() {
            let invalid = |error: Error| {
                Error::new(error.span(), codes::INVALID_ATTRIBUTE_VALUE.label(usage()))
            };
            let name: LitStr = input.parse().map_err(invalid)?;
            input.parse::<Token![=]>().map_err(invalid)?;
            let tokens: TokenStream2 = json_tokens(input)?;
            if name.value() == "$id" {
                return Err(Error::new_spanned(
                    &name,
                    codes::MISPLACED_ATTRIBUTE_KEY.label(
                        "json_schema(extend(...)) does not take `$id`: the type's `$ref`s would no \
                         longer resolve; use `#[json_schema(id = \"...\")]` on the type",
                    ),
                ));
            }
            if tokens.is_empty() {
                return Err(Error::new_spanned(
                    &name,
                    codes::INVALID_ATTRIBUTE_VALUE.label(usage()),
                ));
            }
            if entries
                .iter()
                .any(|(known, _)| known.value() == name.value())
            {
                return Err(Error::new_spanned(
                    &name,
                    codes::DUPLICATE_ATTRIBUTE_KEY.label(format!(
                        "json_schema(extend(...)) sets `{}` twice",
                        name.value()
                    )),
                ));
            }
            entries.push((name, tokens));
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(entries)
    })?;
    if entries.is_empty() {
        return Err(value_error(meta, usage()));
    }
    Ok(entries)
}

/// The keywords `attrs` add with `example = ...` (one per example) and `extend(...)`, and
/// whether they mark a container `deprecated`.
#[inline]
fn read_extras(attrs: &[Attribute], deprecated: bool) -> SynResult<ExtraKeywords> {
    let mut examples: Vec<TokenStream2> = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        for meta in json_schema_metas(attr)?.iter() {
            if meta.path().is_ident("example") {
                examples.push(json_tokens_value(meta, "example")?);
            }
        }
    }
    let extend: Vec<(LitStr, TokenStream2)> = json_schema_arg(attrs, "extend")?
        .map_or_else(|| Ok(Vec::new()), |meta: Meta| extend_entries(&meta))?;
    Ok(ExtraKeywords {
        deprecated,
        examples,
        extend,
    })
}

/// Whether an item with `attrs` is deprecated: by its `#[json_schema(deprecated)]` (`false` says
/// no), else by Rust's own `#[deprecated]`.
#[inline]
fn is_deprecated(attrs: &[Attribute]) -> SynResult<bool> {
    json_schema_arg(attrs, "deprecated")?.map_or_else(
        || {
            Ok(attrs
                .iter()
                .any(|attr: &Attribute| attr.path().is_ident("deprecated")))
        },
        |meta: Meta| flag_value(&meta, "deprecated"),
    )
}

/// The expression of `transform = expr`: any expression whose value is a
/// `json_schema_rs::transform::Transform`, such as a function path or a closure. A string
/// literal is an error naming the expression form (schemars 0.8 took a string).
#[inline]
fn transform_value(meta: &Meta) -> SynResult<&Expr> {
    let Meta::NameValue(nv) = meta else {
        return Err(value_error(
            meta,
            "json_schema(transform = ...) requires an expression, such as a function path",
        ));
    };
    let expr: &Expr = ungrouped(&nv.value);
    if let Expr::Lit(syn::ExprLit {
        lit: Lit::Str(lit), ..
    }) = expr
    {
        return Err(Error::new_spanned(
            lit,
            codes::INVALID_ATTRIBUTE_VALUE.label(format!(
                "json_schema(transform = ...) takes an expression, not a string: did you mean \
                 `transform = {}`?",
                lit.value()
            )),
        ));
    }
    Ok(expr)
}

/// The `#[json_schema(transform = expr)]` expression in `attrs`, if any.
#[inline]
fn transform_attr(attrs: &[Attribute]) -> SynResult<Option<Expr>> {
    json_schema_arg(attrs, "transform")?
        .map(|meta: Meta| transform_value(&meta).cloned())
        .transpose()
}

/// Add `error` to `errors`, the errors found so far (each becomes its own compile error).
#[inline]
fn push_error(errors: &mut Option<Error>, error: Error) {
    match errors {
        Some(all) => all.combine(error),
        None => *errors = Some(error),
    }
}

/// Checks the `#[json_schema(...)]` attributes in `attrs` at `position`: each key is one the
/// position takes (at its span otherwise), appears once (`example` may repeat), and has a value
/// of its type.
#[inline]
fn check_attrs(attrs: &[Attribute], position: Position, errors: &mut Option<Error>) {
    let mut seen: Vec<Ident> = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        let metas: Rc<[Meta]> = match json_schema_metas(attr) {
            Ok(metas) => metas,
            Err(error) => {
                push_error(errors, error);
                continue;
            }
        };
        for meta in metas.iter() {
            let Some(key) = meta.path().get_ident() else {
                push_error(
                    errors,
                    Error::new_spanned(
                        meta.path(),
                        codes::UNKNOWN_ATTRIBUTE_KEY
                            .label("expected a json_schema key, not a path"),
                    ),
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
            if name != "example" && seen.contains(key) {
                push_error(
                    errors,
                    Error::new_spanned(
                        key,
                        codes::DUPLICATE_ATTRIBUTE_KEY
                            .label(format!("json_schema key `{name}` given twice")),
                    ),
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
#[inline]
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
                check_attrs(&variant.attrs, Position::Variant, &mut errors);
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
#[inline]
fn str_attr(attrs: &[Attribute], key: &str) -> SynResult<Option<LitStr>> {
    json_schema_arg(attrs, key)?
        .map(|meta: Meta| string_value(&meta, key).cloned())
        .transpose()
}

#[inline]
fn container_title(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "title")?.map(|lit: LitStr| lit.value()))
}

#[inline]
fn container_id(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "id")?.map(|lit: LitStr| lit.value()))
}

/// The container's description: `description = "..."` from the `#[json_schema(...)]` attribute
/// if present, else the `///` doc comments. The attribute takes precedence; a blank one is no
/// description.
#[inline]
fn container_description(attrs: &[Attribute]) -> SynResult<Description<'_>> {
    if let Some(lit) = str_attr(attrs, "description")? {
        return Ok(Description::Attribute(lit));
    }
    Ok(Description::Docs(doc_exprs(attrs)))
}

#[inline]
fn container_comment(attrs: &[Attribute]) -> SynResult<Option<String>> {
    Ok(str_attr(attrs, "comment")?.map(|lit: LitStr| lit.value()))
}

/// Reads an integer or float literal, optionally negated (`-5`, `1.5`), as written.
#[inline]
pub(crate) fn numeric_literal(expr: &Expr, key: &str) -> SynResult<NumericLiteral> {
    let error = || {
        Error::new_spanned(
            expr,
            codes::INVALID_ATTRIBUTE_VALUE.label(format!(
                "json_schema({key} = ...) requires an integer or float literal"
            )),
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
            let magnitude: u64 = magnitude.parse().map_err(|e| {
                Error::new_spanned(
                    expr,
                    codes::INVALID_ATTRIBUTE_VALUE.label(format!("json_schema({key} = ...): {e}")),
                )
            })?;
            if !negative {
                return Ok(NumericLiteral::Unsigned(magnitude));
            }
            let value: i64 = 0_i64.checked_sub_unsigned(magnitude).ok_or_else(|| {
                Error::new_spanned(
                    expr,
                    codes::INVALID_ATTRIBUTE_VALUE
                        .label(format!("json_schema({key} = ...) is below i64::MIN")),
                )
            })?;
            Ok(NumericLiteral::Signed(value))
        }
        Lit::Float(lit_float) => {
            let value: f64 = lit_float
                .base10_parse()
                .map_err(|error: Error| codes::coded(error, codes::INVALID_ATTRIBUTE_VALUE))?;
            if !value.is_finite() {
                return Err(Error::new_spanned(
                    expr,
                    codes::INVALID_ATTRIBUTE_VALUE
                        .label(format!("json_schema({key} = ...) is out of an f64's range")),
                ));
            }
            Ok(NumericLiteral::Float(if negative { -value } else { value }))
        }
        _ => Err(error()),
    }
}

/// Extracts a numeric value (integer or float literal, optionally negated) from
/// `#[json_schema(key = N)]` on a field, exactly as written.
#[inline]
fn field_numeric_attr(field: &Field, key: &str) -> SynResult<Option<NumericLiteral>> {
    numeric_attr(&field.attrs, key)
}

/// The numeric value of `#[json_schema(key = N)]` in `attrs` (see [`field_numeric_attr`]).
#[inline]
fn numeric_attr(attrs: &[Attribute], key: &str) -> SynResult<Option<NumericLiteral>> {
    json_schema_arg(attrs, key)?
        .map(|meta: Meta| number_value(&meta, key))
        .transpose()
}

/// Extracts an integer value (u64) from `#[json_schema(key = N)]` on a field.
#[inline]
fn field_u64_attr(field: &Field, key: &str) -> SynResult<Option<u64>> {
    u64_attr(&field.attrs, key)
}

/// The integer value (u64) of `#[json_schema(key = N)]` in `attrs`.
#[inline]
fn u64_attr(attrs: &[Attribute], key: &str) -> SynResult<Option<u64>> {
    json_schema_arg(attrs, key)?
        .map(|meta: Meta| count_value(&meta, key))
        .transpose()
}

#[inline]
fn field_min_items(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "min_items")
}

#[inline]
fn field_max_items(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "max_items")
}

#[inline]
fn field_min_length(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "min_length")
}

#[inline]
fn field_max_length(field: &Field) -> SynResult<Option<u64>> {
    field_u64_attr(field, "max_length")
}

/// Extracts a string value from `#[json_schema(key = "value")]` on a field.
#[inline]
fn field_str_attr(field: &Field, key: &str) -> SynResult<Option<String>> {
    Ok(str_attr(&field.attrs, key)?.map(|lit: LitStr| lit.value()))
}

#[inline]
fn field_pattern(field: &Field) -> SynResult<Option<String>> {
    field_str_attr(field, "pattern")
}

/// Extracts `default = <literal>` from a field's `#[json_schema(...)]` attribute (see
/// [`default_value`]).
#[inline]
fn field_default(field: &Field) -> SynResult<Option<DefaultValue>> {
    json_schema_arg(&field.attrs, "default")?
        .map(|meta: Meta| default_value(&meta))
        .transpose()
}

/// One argument of a `#[serde(...)]` attribute: its name and, for the arguments whose string this
/// derive reads, that string.
#[derive(Clone)]
struct SerdeArg {
    name: String,
    value: Option<String>,
}

/// The string literal of the serde argument `key = "..."`.
///
/// # Errors
///
/// A value of another kind, as an `invalid-attribute-value`; a missing or malformed one, as syn's own error,
/// without a code (the attribute does not parse).
#[inline]
pub fn string_literal(meta: &syn::meta::ParseNestedMeta<'_>) -> SynResult<LitStr> {
    let value: ParseStream<'_> = meta.value()?;
    let written = value.fork();
    value.parse().map_err(|error: Error| {
        if written.parse::<Expr>().is_ok() {
            codes::coded(error, codes::INVALID_ATTRIBUTE_VALUE)
        } else {
            error
        }
    })
}

/// The string of the serde argument `name = "..."`; any other value is an error at the value.
#[inline]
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
        codes::INVALID_ATTRIBUTE_VALUE
            .label(format!("serde({name} = ...) requires a string literal")),
    ))
}

/// The arguments of every `#[serde(...)]` attribute in `attrs`, in order.
///
/// Each argument whose value this derive reads takes the forms serde takes, and any other form is
/// an error, never an argument silently without its value. The arguments whose value it does not
/// use (`bound(...)`, `default = "f"`) are skipped in every form; serde itself validates them.
///
/// The reader asks for the same attributes many times (a container's for each variant, a
/// field's for each argument it reads), so each list is parsed once per [`read_model`] call and
/// kept in [`PARSED`].
#[inline]
fn serde_args(attrs: &[Attribute]) -> SynResult<Rc<[SerdeArg]>> {
    if !attrs
        .iter()
        .any(|attr: &Attribute| attr.path().is_ident("serde"))
    {
        return Ok(Rc::from([]));
    }
    let key: (usize, usize) = (attrs.as_ptr() as usize, attrs.len());
    if let Some(known) = PARSED.with_borrow(|parsed| parsed.serde.get(&key).cloned()) {
        return known;
    }
    let written: bool = reads_written();
    let args: SynResult<Rc<[SerdeArg]>> = parse_serde_args(attrs)
        .map(|args: Vec<SerdeArg>| Rc::from(if written { written_args(args) } else { args }));
    PARSED.with_borrow_mut(|parsed| parsed.serde.insert(key, args.clone()));
    args
}

/// Hashes [`Parsed`]'s keys.
type ByAddress = BuildHasherDefault<AddressHasher>;

/// One multiplication per address: they are the input's own, so nobody picks them to collide.
#[derive(Default)]
struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_usize(usize::from(*byte));
        }
    }

    fn write_usize(&mut self, address: usize) {
        // 2^64 over the golden ratio spreads the address over the high bits; the table reads both ends.
        self.0 = (self.0 ^ address as u64)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(26);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// The attributes the running [`read_model`] call has parsed, by address. The reader asks for
/// the same attribute many times, and parsing it is most of the reader's time. Every attribute
/// it reads is the input's own (never a temporary copy, whose address a later one could reuse).
#[derive(Default)]
struct Parsed {
    /// Each `#[serde(...)]` attribute list's arguments, by the list's address and length.
    serde: HashMap<(usize, usize), SynResult<Rc<[SerdeArg]>>, ByAddress>,
    /// Each `#[json_schema(...)]` attribute's arguments, by the attribute's address.
    json_schema: HashMap<usize, SynResult<Rc<[Meta]>>, ByAddress>,
    /// Whether the input is anyone's text ([`read_source_model`]), so that the types and paths in
    /// its strings are measured before they are parsed.
    untrusted: bool,
    /// Whether the input is read as serde writes it (see [`written_args`]).
    written: bool,
}

thread_local! {
    /// The running [`read_model`] call's [`Parsed`]. Its input is borrowed for the whole call,
    /// so an address names one attribute (list); [`ParsedScope`] empties it when the call starts
    /// and ends.
    static PARSED: RefCell<Parsed> = RefCell::new(Parsed::default());
}

/// Empties [`PARSED`] when created and when dropped (also on a panic), so no entry outlives the
/// input its address belongs to.
struct ParsedScope;

impl ParsedScope {
    fn new(untrusted: bool, written: bool) -> Self {
        PARSED.replace(Parsed {
            untrusted,
            written,
            ..Parsed::default()
        });
        Self
    }
}

impl Drop for ParsedScope {
    fn drop(&mut self) {
        PARSED.take();
    }
}

/// Checks that `text` (a type, path or bound in a string) is safe to parse, when the input is
/// anyone's. A derive's is its program's own: rustc and `serde_derive` parse the same text with no
/// limit, so the derive has none either.
fn check_text(text: &str) -> SynResult<()> {
    if PARSED.with_borrow(|parsed: &Parsed| parsed.untrusted) {
        depth::check_text(text)?;
    }
    Ok(())
}

/// Parses `text` (a type, path or bound in a string) with `parse`, after [`check_text`]. An error comes with the
/// code of the error to report about the attribute the text is in.
fn read_text<T>(text: &str, parse: impl FnOnce(&str) -> SynResult<T>) -> Result<T, (Code, Error)> {
    check_text(text).map_err(|error: Error| (codes::RUST_RECURSION_LIMIT, error))?;
    parse(text).map_err(|error: Error| (codes::MALFORMED_ATTRIBUTE_STRING, error))
}

/// [`read_text`] with the parser of `T`.
fn parse_text<T: Parse>(text: &str) -> Result<T, (Code, Error)> {
    read_text(text, syn::parse_str)
}

/// The [`SerdeArg::name`] of the name `rename` gives what serde writes: that of the plain form, or
/// its `serialize = "..."`.
const WRITTEN_NAME: &str = "rename(serialize)";

/// The [`SerdeArg::name`] of a `rename_all` or `rename_all_fields` with a rule for each direction.
const RULES_BY_DIRECTION: &str = "rename_all(...)";

/// Whether the running call reads the input as serde writes it.
#[inline]
fn reads_written() -> bool {
    PARSED.with_borrow(|parsed: &Parsed| parsed.written)
}

/// The arguments with which serde would read what a type with `args` writes. The rest of the
/// reader then describes a written value with the rules it has for a read one.
#[inline]
fn written_args(args: Vec<SerdeArg>) -> Vec<SerdeArg> {
    let mut written: Vec<SerdeArg> = Vec::with_capacity(args.len());
    for mut arg in args {
        let name: &str = match arg.name.as_str() {
            "rename" | "alias" | "default" | "from" | "try_from" | "deserialize_with"
            | "skip_deserializing" | "other" => continue,
            WRITTEN_NAME => {
                written.push(arg.clone());
                "rename"
            }
            "skip_serializing" => "skip",
            "into" => "from",
            "serialize_with" => "deserialize_with",
            _ => {
                written.push(arg);
                continue;
            }
        };
        arg.name = name.to_string();
        written.push(arg);
    }
    written
}

/// Whether serde may write the type `input` in another shape than it reads. Often `true` for no
/// more than an attribute that names both the same; never `false` when they differ.
#[inline]
fn written_differs(input: &DeriveInput) -> SynResult<bool> {
    let attrs: &[Attribute] = &input.attrs;
    let read_as: Option<String> = match serde_str(attrs, "from")? {
        Some(from) => Some(from),
        None => serde_str(attrs, "try_from")?,
    };
    let forwarded: bool = read_as.is_some();
    if read_as != serde_str(attrs, "into")? {
        return Ok(true);
    }
    if forwarded || json_schema_flag(attrs, "repr")? {
        return Ok(false);
    }
    if serde_has(attrs, RULES_BY_DIRECTION)? {
        return Ok(true);
    }
    match &input.data {
        syn::Data::Struct(data) => {
            if matches!(data.fields, Fields::Named(_)) && serde_has(attrs, "tag")? {
                return Ok(true);
            }
            let transparent: bool = serde_has(attrs, "transparent")?;
            for field in &data.fields {
                if transparent && serde_has(&field.attrs, "default")? {
                    return Ok(true);
                }
            }
            fields_written_differ(&data.fields)
        }
        syn::Data::Enum(data) => {
            for variant in &data.variants {
                if attrs_written_differ(&variant.attrs)?
                    || serde_has(&variant.attrs, RULES_BY_DIRECTION)?
                    || (serde_has(&variant.attrs, "alias")?
                        && matches!(variant.fields, Fields::Unit))
                    || fields_written_differ(&variant.fields)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        syn::Data::Union(_) => Ok(false),
    }
}

/// [`written_differs`] for the fields of a struct or variant.
#[inline]
fn fields_written_differ(fields: &Fields) -> SynResult<bool> {
    let tuple: bool = matches!(fields, Fields::Unnamed(unnamed) if unnamed.unnamed.len() > 1);
    for field in fields {
        if attrs_written_differ(&field.attrs)?
            || (tuple && serde_has(&field.attrs, "skip_serializing_if")?)
            || required_without_null(field)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `field` is an `Option` that `#[json_schema(required)]` makes nullable to read and that
/// serde writes only when it is `Some`.
#[inline]
fn required_without_null(field: &Field) -> SynResult<bool> {
    Ok(field_omitted(field)? == Omitted::WhenNone
        && json_schema_flag(&field.attrs, "required")?
        && !serde_has(&field.attrs, "serialize_with")?
        && !serde_has(&field.attrs, "with")?
        && field_str_attr(field, "with")?.is_none()
        && field_str_attr(field, "schema_with")?.is_none())
}

/// Whether serde only reads or only writes the field or variant with `attrs`, or names it
/// differently.
#[inline]
fn attrs_written_differ(attrs: &[Attribute]) -> SynResult<bool> {
    let one_way: bool = !serde_has(attrs, "skip")?
        && serde_has(attrs, "skip_serializing")? != serde_has(attrs, "skip_deserializing")?;
    Ok(one_way || serde_str(attrs, "rename")? != serde_str(attrs, WRITTEN_NAME)?)
}

/// The container's or variant's rule `key` (see [`rename_rule_from_attrs`]) for the keys the
/// running call reads.
#[inline]
fn rename_rule(attrs: &[Attribute], key: &str) -> SynResult<Option<RenameRule>> {
    if reads_written() {
        written_rename_rule_from_attrs(attrs, key)
    } else {
        rename_rule_from_attrs(attrs, key)
    }
}

/// The arguments of every `#[serde(...)]` attribute in `attrs`, parsed (see [`serde_args`]).
#[inline]
fn parse_serde_args(attrs: &[Attribute]) -> SynResult<Vec<SerdeArg>> {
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
                        let name: &str = if inner.path.is_ident("deserialize") {
                            "rename"
                        } else {
                            WRITTEN_NAME
                        };
                        args.push(SerdeArg {
                            name: name.to_string(),
                            value: Some(written),
                        });
                        Ok(())
                    });
                }
                "rename" | "alias" | "tag" | "content" | "from" | "try_from" => {
                    value = Some(serde_string(&meta, &name)?);
                    if name == "rename" {
                        args.push(SerdeArg {
                            name: WRITTEN_NAME.to_string(),
                            value: value.clone(),
                        });
                    }
                }
                "into" | "skip_serializing_if" if meta.input.peek(Token![=]) => {
                    if let Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(lit),
                        ..
                    }) = meta.value()?.parse()?
                    {
                        value = Some(lit.value());
                    }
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
                    if name == "rename_all" || name == "rename_all_fields" {
                        args.push(SerdeArg {
                            name: RULES_BY_DIRECTION.to_string(),
                            value: None,
                        });
                    }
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
#[inline]
fn serde_str(attrs: &[Attribute], key: &str) -> SynResult<Option<String>> {
    Ok(serde_args(attrs)?
        .iter()
        .find(|arg| arg.name == key)
        .and_then(|arg| arg.value.clone()))
}

/// Every other name serde reads the field or variant `name` (as serde names it) by, in order, as
/// string literals: each `alias`, and each `rename(deserialize = "...")` after the first (which is
/// its name). serde keeps the names in a set, so a repeated one, or `name` itself, counts once.
#[inline]
fn serde_aliases(
    attrs: &[Attribute],
    name: &str,
    span: proc_macro2::Span,
) -> SynResult<Vec<LitStr>> {
    let mut named: bool = false;
    let mut aliases: Vec<String> = Vec::new();
    for arg in serde_args(attrs)?.iter() {
        let is_alias: bool =
            arg.name == "alias" || (arg.name == "rename" && std::mem::replace(&mut named, true));
        if let Some(alias) = arg.value.clone().filter(|_| is_alias)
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
#[inline]
fn serde_has(attrs: &[Attribute], name: &str) -> SynResult<bool> {
    Ok(serde_args(attrs)?.iter().any(|arg| arg.name == name))
}

/// Whether serde never reads `attrs`' field or variant (`skip`, `skip_deserializing`).
#[inline]
fn serde_skipped(attrs: &[Attribute]) -> SynResult<bool> {
    Ok(serde_has(attrs, "skip")? || serde_has(attrs, "skip_deserializing")?)
}

/// The fields of a tuple struct or tuple variant that serde reads, in order: one element each.
/// A field serde never reads (`skip`, `skip_deserializing`) takes no element; serde fills it in
/// from its default. A newtype keeps its one field whatever its attributes (see
/// [`skipped_newtype`]).
#[inline]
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
#[inline]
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

/// Whether serde may leave out each of the tuple fields `fields` when it writes them, if any and
/// if the running call reads the input as serde writes it.
#[inline]
fn omitted_elements(fields: &[&Field]) -> SynResult<Vec<bool>> {
    if !reads_written() {
        return Ok(Vec::new());
    }
    let omitted: Vec<bool> = fields
        .iter()
        .map(|field: &&Field| serde_has(&field.attrs, "skip_serializing_if"))
        .collect::<SynResult<Vec<bool>>>()?;
    Ok(if omitted.contains(&true) {
        omitted
    } else {
        Vec::new()
    })
}

/// The type whose schema the element `field` of a tuple has: its own, or the inner type of an
/// `Option` that serde writes only when it is `Some`.
#[inline]
fn element_type(field: &Field) -> SynResult<&Type> {
    let never_null: bool = reads_written()
        && field_omitted(field)? == Omitted::WhenNone
        && strips_option(field, false, false)?;
    Ok(if never_null {
        optional_inner_type(&field.ty)
    } else {
        &field.ty
    })
}

/// Whether serde leaves `field` out of the object it writes.
#[inline]
fn field_omitted(field: &Field) -> SynResult<Omitted> {
    if !serde_has(&field.attrs, "skip_serializing_if")? {
        return Ok(Omitted::Never);
    }
    let path: String = serde_str(&field.attrs, "skip_serializing_if")?.unwrap_or_default();
    let path: String = path.split_whitespace().collect();
    let path: &str = path.strip_prefix("::").unwrap_or(&path);
    let is_none: bool = matches!(
        path,
        "Option::is_none" | "std::option::Option::is_none" | "core::option::Option::is_none"
    );
    Ok(if is_none && is_option_type(&field.ty) {
        Omitted::WhenNone
    } else {
        Omitted::Sometimes
    })
}

/// Whether `variant` is a newtype variant whose field serde never reads: `serde_derive` reads it as
/// a unit variant (its `effective_style`). A newtype struct ignores `skip` on its field.
#[inline]
fn skipped_newtype(variant: &Variant) -> SynResult<bool> {
    Ok(match &variant.fields {
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            serde_skipped(&unnamed.unnamed[0].attrs)?
        }
        _ => false,
    })
}

/// Whether `attrs` set the boolean `#[json_schema(...)]` argument `flag` (see [`flag_value`]).
#[inline]
fn json_schema_flag(attrs: &[Attribute], flag: &str) -> SynResult<bool> {
    json_schema_arg(attrs, flag)?.map_or(Ok(false), |meta: Meta| flag_value(&meta, flag))
}

/// Returns the JSON property key for a field, as serde names it: its `rename`, else its name
/// (without `r#`) under the container's `rename_all` rule.
#[inline]
fn field_property_key(field: &Field, rule: Option<RenameRule>) -> SynResult<String> {
    if let Some(renamed) = serde_str(&field.attrs, "rename")? {
        return Ok(renamed);
    }
    let ident = field.ident.as_ref().ok_or_else(|| {
        Error::new_spanned(
            field,
            codes::UNDERIVABLE_TYPE.label("ToJsonSchema derive only supports named struct fields"),
        )
    })?;
    let name: String = ident.unraw().to_string();
    Ok(rule.map_or(name.clone(), |rule: RenameRule| rule.apply_to_field(&name)))
}

/// The name serde writes `field` by, under the container's `rename_all` rule for writing.
#[inline]
fn written_property_key(field: &Field, rule: Option<RenameRule>) -> SynResult<String> {
    if let Some(renamed) = serde_str(&field.attrs, WRITTEN_NAME)? {
        return Ok(renamed);
    }
    let name: String = field
        .ident
        .as_ref()
        .map_or_else(String::new, |ident: &Ident| ident.unraw().to_string());
    Ok(rule.map_or(name.clone(), |rule: RenameRule| rule.apply_to_field(&name)))
}

/// What serde writes for `field` beside a key it reads, if anything. `rules` are the container's
/// `rename_all` for reading and writing.
#[inline]
fn field_written_only(field: &Field, rules: RenameRules) -> SynResult<Option<WrittenOnly>> {
    if serde_has(&field.attrs, "skip")? || serde_has(&field.attrs, "skip_serializing")? {
        return Ok(None);
    }
    let read: bool = !serde_skipped(&field.attrs)?;
    if serde_has(&field.attrs, "flatten")? {
        let as_its_type: bool = field_str_attr(field, "with")?.is_some()
            || !(serde_has(&field.attrs, "serialize_with")? || serde_has(&field.attrs, "with")?);
        return Ok((!(read && as_its_type)).then_some(WrittenOnly::Unknown));
    }
    let written: String = written_property_key(field, rules.written)?;
    if read {
        let key: String = field_property_key(field, rules.read)?;
        let span: proc_macro2::Span = field.span();
        if written == key
            || serde_aliases(&field.attrs, &key, span)?
                .iter()
                .any(|alias: &LitStr| alias.value() == written)
        {
            return Ok(None);
        }
    }
    Ok(Some(WrittenOnly::Key(LitStr::new(&written, field.span()))))
}

/// Whether serde writes the type as another one than it reads (`#[serde(into = "...")]`).
#[inline]
fn written_as_other(attrs: &[Attribute]) -> SynResult<bool> {
    serde_has(attrs, "into")
}

/// Whether serde writes a variant of `data_enum` that it does not read (`skip_deserializing`), or
/// writes one under a name it does not read it by. `rules` are the container's `rename_all` for
/// reading and writing, and `untagged` says whether it is untagged.
#[inline]
fn writes_unread_variant(
    data_enum: &syn::DataEnum,
    rules: RenameRules,
    untagged: bool,
) -> SynResult<bool> {
    for variant in &data_enum.variants {
        let attrs: &[Attribute] = &variant.attrs;
        if serde_has(attrs, "skip")? || serde_has(attrs, "skip_serializing")? {
            continue;
        }
        if serde_skipped(attrs)? {
            return Ok(true);
        }
        if untagged || serde_has(attrs, "untagged")? {
            // Its name is not written.
            continue;
        }
        let read: String = variant_external_name(variant, rules.read)?;
        let written: String = variant_name(variant, WRITTEN_NAME, rules.written)?;
        if written != read
            && !serde_aliases(attrs, &read, variant.ident.span())?
                .iter()
                .any(|alias: &LitStr| alias.value() == written)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `ty` is a path whose last segment is `Option` (`Option<T>`, `std::option::Option<T>`).
#[inline]
pub(crate) fn is_option_type(ty: &Type) -> bool {
    last_segment_is(ty, "Option")
}

/// Std's wrappers that serde reads as the type they hold, so an absent key reaches it.
const WRAPPERS: [&str; 8] = [
    "Box", "Rc", "Arc", "Cow", "Cell", "RefCell", "Mutex", "RwLock",
];

/// Whether serde reads a field of type `ty` when its key is absent, judged by its name: an
/// `Option` or a `Nullable`, in any of the [`WRAPPERS`]. For a field whose schema is not its
/// type's, so the type may have no `ToJsonSchema` to ask.
#[inline]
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
#[inline]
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
#[inline]
fn variant_external_name(variant: &Variant, rule: Option<RenameRule>) -> SynResult<String> {
    variant_name(variant, "rename", rule)
}

/// The name the serde argument `renamed` gives `variant`, else its identifier under `rule`.
#[inline]
fn variant_name(variant: &Variant, renamed: &str, rule: Option<RenameRule>) -> SynResult<String> {
    if let Some(renamed) = serde_str(&variant.attrs, renamed)? {
        return Ok(renamed);
    }
    let name: String = variant.ident.unraw().to_string();
    Ok(rule.map_or(name.clone(), |rule: RenameRule| {
        rule.apply_to_variant(&name)
    }))
}

/// The tokens of `#[json_schema(value = <JSON literal>)]` on an enum variant, if present: any
/// JSON literal in `serde_json::json!` syntax (`"x"`, `1`, `-3`, `1.5`, `true`, `null`, `[1, 2]`,
/// `{"a": 1}`), expanded through `json!` in the generated code.
#[inline]
fn variant_value_tokens(variant: &Variant) -> SynResult<Option<TokenStream2>> {
    json_schema_arg(&variant.attrs, "value")?
        .map(|meta: Meta| json_tokens_value(&meta, "value"))
        .transpose()
}

/// The first type argument of `ty`'s last path segment, else `ty` itself: the `T` of
/// `Option<T>` or `Cow<'static, T>`.
#[inline]
pub(crate) fn optional_inner_type(ty: &Type) -> &Type {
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

/// The path of the library for a derive on an item with `attrs`: its
/// `#[json_schema(crate = "path")]`, else `::json_schema_rs`.
///
/// # Errors
///
/// A `crate` value that is not a string literal naming a Rust path, or a `json_schema` attribute
/// that does not parse.
#[inline]
pub fn crate_path(attrs: &[Attribute]) -> SynResult<syn::Path> {
    for attr in attrs {
        if !attr.path().is_ident("json_schema") {
            continue;
        }
        // Parsed without [`PARSED`]: other derives call this outside a [`read_model`] call.
        for meta in parse_json_schema_metas(attr)? {
            if !meta.path().is_ident("crate") {
                continue;
            }
            let value: &LitStr = string_value(&meta, "crate")?;
            return parse_text::<syn::Path>(&value.value()).map_err(|(code, _)| {
                Error::new(
                    value.span(),
                    code.label(format!("`{}` is not a Rust path", value.value())),
                )
            });
        }
    }
    Ok(syn::parse_quote!(::json_schema_rs))
}

/// Every key a struct takes (see [`struct_taken_keys`]), and the names of each aliased field.
type StructKeys = (Vec<LitStr>, Vec<Vec<LitStr>>);

/// The keys serde takes out of its parent's map when it reads a struct of the named fields
/// `fields` (keys named by `rule`) under `#[serde(flatten)]`: every name and alias of a field it
/// reads, as `deserialize_struct` takes them, with the names of each aliased field, or `None`
/// when a field is flattened itself, since serde then reads the struct with `deserialize_map`,
/// which takes nothing (its keys are then `object_flattened_keys`, which reports the enums
/// flattened inside it).
#[inline]
fn struct_taken_keys<'a>(
    fields: impl Iterator<Item = &'a Field>,
    rule: Option<RenameRule>,
) -> SynResult<Option<StructKeys>> {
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

/// The type serde deserializes the container through, if it is not the container's own
/// shape: the type of `#[serde(from = "...")]` / `#[serde(try_from = "...")]`.
#[inline]
fn forwarded_type(name: &Ident, attrs: &[Attribute]) -> SynResult<Option<Type>> {
    for key in ["from", "try_from"] {
        if let Some(path) = serde_str(attrs, key)? {
            let ty: Type = parse_text(&path).map_err(|(code, error): (Code, Error)| {
                Error::new_spanned(
                    name,
                    code.label(format!("serde({key} = \"{path}\"): {error}")),
                )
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
#[inline]
fn transparent_field<'a>(
    name: &Ident,
    attrs: &[Attribute],
    data: &'a syn::Data,
) -> SynResult<Option<&'a Field>> {
    if !serde_has(attrs, "transparent")? {
        return Ok(None);
    }
    let syn::Data::Struct(data_struct) = data else {
        return Err(Error::new_spanned(
            name,
            codes::INVALID_TRANSPARENT.label("#[serde(transparent)] applies to structs only"),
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
                codes::INVALID_TRANSPARENT
                    .label("#[serde(transparent)] needs one field that is not skipped"),
            )
        })?
    };
    Ok(Some(field))
}

/// Whether serde can read a `transparent` struct as `field` (`serde_derive`'s `allow_transparent`
/// for `Deserialize`). A container `default` does not count: serde gives it to no field here.
#[inline]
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

/// The type named by a field's `#[json_schema(with = "Type")]`.
#[inline]
fn parse_with(field: &Field, with: &str) -> SynResult<Type> {
    parse_text(with).map_err(|(code, error): (Code, Error)| {
        Error::new_spanned(
            field,
            code.label(format!("json_schema(with = \"{with}\"): {error}")),
        )
    })
}

/// The type whose schema a variant's field has: its `#[json_schema(with = "Type")]`, else its
/// own type.
#[inline]
fn schema_type(field: &Field) -> SynResult<TypeRef<'_>> {
    Ok(match field_str_attr(field, "with")? {
        Some(with) => TypeRef::Parsed(Box::new(parse_with(field, &with)?)),
        None => TypeRef::Written(&field.ty),
    })
}

/// Whether the derive strips the `Option` that `field`'s type is written as, giving it its inner
/// type's schema. Only an optional field is stripped, where an absent key stands for `None`; a
/// `#[json_schema(required)]` one (`is_required`) is not, nor a `deserialize_with` or `with` one
/// without a default, which serde requires (it does not read an absent key as `None` through
/// the function): there `None` is `null`. A required one is stripped when serde writes it only if
/// it is `Some`.
#[inline]
fn strips_option(field: &Field, is_required: bool, container_default: bool) -> SynResult<bool> {
    let custom_deserializer: bool =
        serde_has(&field.attrs, "deserialize_with")? || serde_has(&field.attrs, "with")?;
    let has_default: bool = container_default || serde_has(&field.attrs, "default")?;
    let nullable: bool =
        is_required && !(reads_written() && field_omitted(field)? == Omitted::WhenNone);
    Ok(is_option_type(&field.ty) && !nullable && (has_default || !custom_deserializer))
}

/// The variants of `data_enum` serde reads (not `skip` or `skip_deserializing`).
#[inline]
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
#[inline]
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
#[inline]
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

/// The payload type serde reads for the newtype variant field `field` from a
/// buffered copy of the map: an `Option` payload reads as `Some` of its inner type
/// (`deserialize_option` on a map), and its error is the variant's.
#[inline]
fn buffered_payload_type(field: &Field) -> SynResult<TypeRef<'_>> {
    Ok(match schema_type(field)? {
        TypeRef::Written(mut ty) => {
            while is_option_type(ty) {
                ty = optional_inner_type(ty);
            }
            TypeRef::Written(ty)
        }
        parsed @ TypeRef::Parsed(_) => parsed,
    })
}

/// `names` as `` `a`, `b` or `c` ``.
#[must_use]
#[inline]
pub fn one_of(names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

/// Reads `input` into its [`TypeModel`]: every attribute is checked, then read as serde reads the
/// type.
///
/// # Errors
///
/// Every error of the derive, at the span it points to: a `#[json_schema(...)]` key the
/// derive does not take where it is written (all of them at once), a value of the wrong type, a
/// `serde` attribute it cannot read, a shape serde cannot deserialize, or a union.
#[inline]
pub fn read_model(input: &DeriveInput) -> SynResult<TypeModel<'_>> {
    let (mut model, differs): (TypeModel<'_>, bool) = {
        let parsed: ParsedScope = ParsedScope::new(false, false);
        (read_model_in(input, &parsed)?, written_differs(input)?)
    };
    if differs {
        // An error here must not stop the derive of a type that is only read, and serde's own
        // `Serialize` derive may accept the type: the schema of what it writes reports it.
        model.written = Some(read_model_in(input, &ParsedScope::new(false, true)).map(Box::new));
    }
    Ok(model)
}

/// The model of an input scanned from source text, which anyone may have written: as serde
/// writes the type when `written`, else as it reads it. [`TypeModel::written`] is `None`.
///
/// # Errors
///
/// [`read_model`]'s, and a type, path or bound in a string that nests more than
/// [`depth::SYNTAX_NESTING_LIMIT`] levels deep.
#[cfg(feature = "source")]
pub fn read_source_model(input: &DeriveInput, written: bool) -> SynResult<TypeModel<'_>> {
    {
        let parsed: ParsedScope = ParsedScope::new(true, false);
        let model: TypeModel<'_> = read_model_in(input, &parsed)?;
        if !written || !written_differs(input)? {
            return Ok(model);
        }
    }
    read_model_in(input, &ParsedScope::new(true, true))
}

/// The model of `input`, whose attributes are parsed once in `_parsed`.
#[inline]
fn read_model_in<'i>(input: &'i DeriveInput, parsed: &ParsedScope) -> SynResult<TypeModel<'i>> {
    read_uncoded(input, parsed)
        .map_err(|error: Error| codes::coded(error, codes::INVALID_ATTRIBUTE))
}

/// [`read_model_in`], syn's own errors still without a code.
#[inline]
fn read_uncoded<'i>(input: &'i DeriveInput, _parsed: &ParsedScope) -> SynResult<TypeModel<'i>> {
    // The first read has checked them, and an attribute may describe only what serde reads.
    if !reads_written() {
        check_input_attrs(input)?;
    }
    let crate_path: syn::Path = crate_path(&input.attrs)?;
    let bound: Bound<'_> = read_bound(input)?;
    let body: Body<'_> = read_body(input)?;
    Ok(TypeModel {
        ident: &input.ident,
        generics: &input.generics,
        crate_path,
        bound,
        body,
        written: None,
    })
}

/// The container's `#[json_schema(bound = "...")]` predicates, else the types the derive reads,
/// whose type parameters the impls bound (see [`read_types`]).
#[inline]
fn read_bound(input: &DeriveInput) -> SynResult<Bound<'_>> {
    Ok(match str_attr(&input.attrs, "bound")? {
        Some(bound) => Bound::Explicit(
            read_text(&bound.value(), |_| {
                bound.parse_with(Punctuated::<WherePredicate, Token![,]>::parse_terminated)
            })
            .map_err(|(code, error): (Code, Error)| {
                Error::new(
                    bound.span(),
                    code.label(format!(
                        "json_schema(bound = \"{}\"): {error}",
                        bound.value()
                    )),
                )
            })?
            .into_iter()
            .collect(),
        ),
        None => Bound::Inferred(read_types(input)?),
    })
}

/// The body of `input`: a forwarded type, a newtype or transparent struct, an enum, or a struct
/// with named, tuple or no fields.
#[inline]
fn read_body(input: &DeriveInput) -> SynResult<Body<'_>> {
    let name: &Ident = &input.ident;
    let attrs: &[Attribute] = &input.attrs;
    if let Some(ty) = forwarded_type(name, attrs)? {
        return Ok(Body::Forwarded(Box::new(ty)));
    }
    if let Some(field) = transparent_field(name, attrs, &input.data)? {
        let container: Container = read_container(attrs)?;
        return Ok(Body::Newtype(read_newtype(attrs, field, true, container)?));
    }
    if let syn::Data::Enum(data_enum) = &input.data {
        return read_enum(name, attrs, data_enum);
    }
    let syn::Data::Struct(data_struct) = &input.data else {
        return Err(Error::new_spanned(
            name,
            codes::UNDERIVABLE_TYPE.label("ToJsonSchema derive only supports structs and enums"),
        ));
    };
    let container: Container = read_container(attrs)?;
    let denies: bool = serde_has(attrs, "deny_unknown_fields")?;
    Ok(match &data_struct.fields {
        Fields::Named(named) => {
            let rule: Option<RenameRule> = rename_rule(attrs, "rename_all")?;
            let rules: RenameRules = RenameRules {
                read: rule,
                written: written_rename_rule_from_attrs(attrs, "rename_all")?,
            };
            let mut spec: ObjectModel = read_object(
                &name.to_string(),
                named.named.iter(),
                rules,
                serde_has(attrs, "default")?,
                denies,
            )?;
            // serde writes a struct's tag and ignores it when it reads.
            if let Some(tag) = serde_str(attrs, "tag")? {
                let key: LitStr = LitStr::new(&tag, name.span());
                if reads_written() {
                    let written: String =
                        serde_str(attrs, "rename")?.unwrap_or_else(|| name.unraw().to_string());
                    spec.tag = Some(StructTag {
                        key,
                        name: LitStr::new(&written, name.span()),
                    });
                } else {
                    spec.written.push(WrittenOnly::Key(key));
                }
            }
            let keys: Option<TakenKeys> = struct_taken_keys(named.named.iter(), rule)?.map(
                |(keys, alias_groups): StructKeys| TakenKeys {
                    keys,
                    alias_groups,
                    first_only: false,
                    adjacent: None,
                    denies,
                },
            );
            Body::Object {
                container,
                spec,
                keys,
            }
        }
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            Body::Newtype(read_newtype(attrs, &unnamed.unnamed[0], false, container)?)
        }
        Fields::Unnamed(unnamed) => {
            let read: Vec<&Field> = read_tuple_fields(unnamed.unnamed.iter())?;
            let required: usize = required_tuple_len(&read, serde_has(attrs, "default")?)?;
            let items: Vec<&Type> = read
                .iter()
                .map(|field: &&Field| element_type(field))
                .collect::<SynResult<Vec<&Type>>>()?;
            Body::Tuple {
                container,
                items,
                required,
                omitted: omitted_elements(&read)?,
            }
        }
        // A unit struct deserializes from `null` (and, from a buffered copy, from an empty
        // object or array).
        Fields::Unit => Body::Unit { container },
    })
}

/// Reads a container's annotations: `title`, `description` (or doc comments), `comment`, `id`,
/// `rename`, `inline`, `deprecated`, `example`, `extend` and `transform`.
#[inline]
fn read_container(attrs: &[Attribute]) -> SynResult<Container<'_>> {
    let id: Option<String> = container_id(attrs)?;
    Ok(Container {
        title: container_title(attrs)?,
        description: container_description(attrs)?,
        comment: container_comment(attrs)?,
        id,
        rename: container_rename(attrs)?,
        inline: container_inline(attrs)?,
        extras: read_extras(attrs, is_deprecated(attrs)?)?,
        transform: transform_attr(attrs)?,
        written_as_other: written_as_other(attrs)?,
    })
}

/// The container's `#[json_schema(rename = "...")]`: the name of its definition.
#[inline]
fn container_rename(attrs: &[Attribute]) -> SynResult<Option<String>> {
    let Some(name) = str_attr(attrs, "rename")? else {
        return Ok(None);
    };
    if name.value().is_empty() {
        return Err(Error::new_spanned(
            &name,
            codes::INVALID_ATTRIBUTE_VALUE
                .label("json_schema(rename = \"...\") requires a name that is not empty"),
        ));
    }
    Ok(Some(name.value()))
}

/// Whether the container is `#[json_schema(inline)]`. One with an `id` is a schema resource of
/// its own, which is never written in place, so the two together are an error.
#[inline]
fn container_inline(attrs: &[Attribute]) -> SynResult<bool> {
    let Some(meta) = json_schema_arg(attrs, "inline")? else {
        return Ok(false);
    };
    let inline: bool = flag_value(&meta, "inline")?;
    if inline && json_schema_arg(attrs, "id")?.is_some() {
        return Err(Error::new_spanned(
            meta.path(),
            codes::MISPLACED_ATTRIBUTE_KEY.label(
                "json_schema key `inline` does not apply to a type with an `id`: its schema is a \
                 resource of its own, always referred to; remove one of the two",
            ),
        ));
    }
    Ok(inline)
}

/// A newtype (`struct Name(T);`), or a `transparent` struct read as `field`: `T` with the
/// constraint keywords of the container's `#[json_schema(...)]` (`min_length`, `max_length`,
/// `pattern`, `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, `multiple_of`) and
/// its annotations `container`. serde reads an absent key as the field's type does only for a
/// `transparent` struct: a newtype struct is an error there.
#[inline]
fn read_newtype<'a>(
    attrs: &[Attribute],
    field: &'a Field,
    transparent: bool,
    container: Container<'a>,
) -> SynResult<NewtypeModel<'a>> {
    // The constraint attributes are the container's: read them as a field's.
    let ty: &'a Type = &field.ty;
    let minimum: Option<NumericLiteral> = numeric_attr(attrs, "minimum")?;
    let maximum: Option<NumericLiteral> = numeric_attr(attrs, "maximum")?;
    let exclusive_minimum: Option<NumericLiteral> = numeric_attr(attrs, "exclusive_minimum")?;
    let exclusive_maximum: Option<NumericLiteral> = numeric_attr(attrs, "exclusive_maximum")?;
    let multiple_of: Option<NumericLiteral> = numeric_attr(attrs, "multiple_of")?;
    let min_length: Option<u64> = u64_attr(attrs, "min_length")?;
    let max_length: Option<u64> = u64_attr(attrs, "max_length")?;
    let pattern: Option<String> = str_attr(attrs, "pattern")?.map(|lit: LitStr| lit.value());
    let validation: Option<Validation> = field_validation(field, pattern.is_some(), false)?;
    Ok(NewtypeModel {
        ty,
        transparent,
        container,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        multiple_of,
        min_length,
        max_length,
        pattern,
        validation,
    })
}

/// The constraints of the `validator` and `garde` rules of `field`; `takes_required` is whether the one
/// that an `Option` is `Some` has a place. None when another type than the field's own describes it
/// (`with`, `schema_with`, and serde's functions): the rules check the Rust value, whose JSON is then
/// unknown.
#[inline]
fn field_validation(
    field: &Field,
    own_pattern: bool,
    takes_required: bool,
) -> SynResult<Option<Validation>> {
    let Some(mut validation) = read_validation(field, own_pattern) else {
        return Ok(None);
    };
    validation.required &= takes_required;
    let described_elsewhere: bool = serde_has(&field.attrs, "with")?
        || serde_has(&field.attrs, "deserialize_with")?
        || serde_has(&field.attrs, "serialize_with")?
        || field_str_attr(field, "with")?.is_some()
        || field_str_attr(field, "schema_with")?.is_some();
    let says_something: bool = validation.required || !validation.levels.is_empty();
    Ok((says_something && !described_elsewhere).then_some(validation))
}

/// A container's `rename_all` rules.
#[derive(Clone, Copy)]
struct RenameRules {
    /// The rule of the keys serde reads.
    read: Option<RenameRule>,
    /// The rule of the keys serde writes.
    written: Option<RenameRule>,
}

/// The named fields `fields` of the struct or struct variant `label`, keys named by `rules`;
/// `container_default` is the container's `#[serde(default)]`, which makes every field optional.
///
/// Fields serde never reads (`skip`, `skip_deserializing`) are left out; `#[serde(flatten)]`
/// fields become flatten entries, merged into the object by the library.
#[inline]
fn read_object<'a>(
    label: &str,
    fields: impl Iterator<Item = &'a Field>,
    rules: RenameRules,
    container_default: bool,
    denies: bool,
) -> SynResult<ObjectModel<'a>> {
    let mut field_models: Vec<FieldModel<'a>> = Vec::new();
    let mut flattens: Vec<FlattenModel<'a>> = Vec::new();
    let mut written: Vec<WrittenOnly> = Vec::new();
    for field in fields {
        if !reads_written() {
            written.extend(field_written_only(field, rules)?);
        }
        if serde_skipped(&field.attrs)? {
            continue;
        }
        if serde_has(&field.attrs, "flatten")? {
            // A flattened field's keys merge into the enclosing object: there is no schema of
            // the field's own to change, so these keys would do nothing.
            for key in ["example", "extend", "transform"] {
                if let Some(meta) = json_schema_arg(&field.attrs, key)? {
                    // An example describes a whole value, so a flattened type's is left out.
                    let place: &str = if key == "example" {
                        "this struct"
                    } else {
                        "the flattened type or on this struct"
                    };
                    return Err(Error::new_spanned(
                        meta.path(),
                        codes::MISPLACED_ATTRIBUTE_KEY.label(format!(
                            "json_schema key `{key}` does not apply to a `#[serde(flatten)]` \
                             field: its keys merge into the enclosing object, which has no schema \
                             of the field's own; put `{key}` on {place}"
                        )),
                    ));
                }
            }
            let ty: TypeRef<'a> = match field_str_attr(field, "with")? {
                Some(with) => {
                    let with: Type = parse_with(field, &with)?;
                    TypeRef::Parsed(Box::new(if is_option_type(&field.ty) {
                        syn::parse_quote!(::core::option::Option<#with>)
                    } else {
                        with
                    }))
                }
                None => TypeRef::Written(&field.ty),
            };
            let field_name: String = field
                .ident
                .as_ref()
                .map_or_else(String::new, ToString::to_string);
            flattens.push(FlattenModel {
                field: field_name,
                ty,
                omitted: serde_has(&field.attrs, "skip_serializing_if")?,
            });
            continue;
        }
        field_models.push(read_field(field, rules.read, container_default)?);
    }
    Ok(ObjectModel {
        label: label.to_string(),
        fields: field_models,
        flattens,
        denies,
        written,
        tag: None,
    })
}

/// Whether a (non-flattened) field is required: by `#[json_schema(required)]` (`is_required`),
/// or because serde does not fill it in when absent. `own_schema` says that the field has its
/// type's schema, so the type implements `ToJsonSchema`.
#[inline]
fn field_required(
    field: &Field,
    is_required: bool,
    container_default: bool,
    own_schema: bool,
) -> SynResult<Required<'_>> {
    let has_default: bool = container_default || serde_has(&field.attrs, "default")?;
    // serde asks a field's type about an absent key only through its own deserializer: a field
    // with `deserialize_with` or `with` is required unless it has a default.
    let custom_deserializer: bool =
        serde_has(&field.attrs, "deserialize_with")? || serde_has(&field.attrs, "with")?;
    Ok(if is_required || has_default || custom_deserializer {
        Required::Const(is_required || !has_default)
    } else if own_schema {
        Required::UnlessReadsAbsent(&field.ty)
    } else {
        Required::Const(!name_reads_absent(&field.ty))
    })
}

/// The `Positional` of `field`: how serde reads it as an element of a struct variant's sequence.
/// `stripped_option` is whether the field is written `Option` and has its inner type's own schema.
#[inline]
fn positional_spec(
    field: &Field,
    stripped_option: bool,
    container_default: bool,
) -> SynResult<Positional> {
    let serde_default: bool = container_default || serde_has(&field.attrs, "default")?;
    Ok(Positional {
        stripped_option,
        serde_default,
    })
}

/// One (non-flattened) named field.
///
/// A field is optional when serde fills it in when absent: its type reads an absent key
/// (`ToJsonSchema::READS_ABSENT`: an `Option`, a `Box` of one) through serde's own deserializer,
/// or it has `#[serde(default)]` (its own or the container's, `container_default`). An optional
/// field whose type is written `Option` has its inner type's schema; a required one (with
/// `deserialize_with` or `with` and no default) keeps its nullable schema.
/// `#[json_schema(required)]` makes any field required, an `Option` keeping its nullable
/// schema. `#[json_schema(with = "Type")]` gives the field `Type`'s schema, and
/// `#[json_schema(schema_with = "path")]` the schema `path(generator)` returns.
#[inline]
fn read_field(
    field: &Field,
    rule: Option<RenameRule>,
    container_default: bool,
) -> SynResult<FieldModel<'_>> {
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
    let required: Required = field_required(field, is_required, container_default, own_schema)?;
    let positional: Positional =
        positional_spec(field, strip_option && own_schema, container_default)?;
    let schema: SchemaOf<'_> = if let Some(path) = schema_with {
        let path: syn::ExprPath = parse_text(&path).map_err(|(code, error): (Code, Error)| {
            Error::new_spanned(
                field,
                code.label(format!("json_schema(schema_with = \"{path}\"): {error}")),
            )
        })?;
        SchemaOf::Function(path)
    } else if let Some(with) = with {
        SchemaOf::Type(TypeRef::Parsed(Box::new(parse_with(field, &with)?)))
    } else if strip_option {
        SchemaOf::Type(TypeRef::Written(optional_inner_type(ty)))
    } else {
        SchemaOf::Type(TypeRef::Written(ty))
    };
    // `#[json_schema(description = "...")]` replaces the doc comments (a blank one is no
    // description).
    let doc: Vec<Doc<'_>> = match field_str_attr(field, "description")? {
        Some(description) => vec![Doc::Lit(LitStr::new(&description, span))],
        None => doc_exprs(&field.attrs).into_iter().map(Doc::Expr).collect(),
    };
    let minimum: Option<NumericLiteral> = field_numeric_attr(field, "minimum")?;
    let maximum: Option<NumericLiteral> = field_numeric_attr(field, "maximum")?;
    let exclusive_minimum: Option<NumericLiteral> = field_numeric_attr(field, "exclusive_minimum")?;
    let exclusive_maximum: Option<NumericLiteral> = field_numeric_attr(field, "exclusive_maximum")?;
    let multiple_of: Option<NumericLiteral> = field_numeric_attr(field, "multiple_of")?;
    let min_items: Option<u64> = field_min_items(field)?;
    let max_items: Option<u64> = field_max_items(field)?;
    let min_length: Option<u64> = field_min_length(field)?;
    let max_length: Option<u64> = field_max_length(field)?;
    let unique_items: bool = json_schema_flag(&field.attrs, "unique_items")?;
    let pattern: Option<LitStr> = field_pattern(field)?.map(|p: String| LitStr::new(&p, span));
    let deprecated: bool = is_deprecated(&field.attrs)?;
    let aliases: Vec<LitStr> = serde_aliases(&field.attrs, &key, span)?;
    let default: Option<DefaultValue> = field_default(field)?;
    // The field's `deprecated` is a keyword of its own above.
    let extras: ExtraKeywords = read_extras(&field.attrs, false)?;
    let transform: Option<Expr> = transform_attr(&field.attrs)?;
    let explicit_option: bool = !own_schema
        && is_option_type(ty)
        && !serde_has(&field.attrs, "with")?
        && !serde_has(&field.attrs, "serialize_with")?;
    // `#[json_schema(required = false)]` wins over the rule. Where the `Option` stays, the key's value
    // may be `null` for another reason.
    let takes_required: bool =
        strip_option && (is_required || json_schema_arg(&field.attrs, "required")?.is_none());
    let validation: Option<Validation> =
        field_validation(field, pattern.is_some(), takes_required)?;
    Ok(FieldModel {
        key: key_lit,
        aliases,
        schema,
        required,
        positional,
        omitted: field_omitted(field)?,
        explicit_option,
        doc,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        multiple_of,
        min_items,
        max_items,
        unique_items,
        min_length,
        max_length,
        pattern,
        deprecated,
        default,
        extras,
        transform,
        validation,
    })
}

/// An enum, as serde deserializes it.
///
/// An externally tagged enum whose variants serde reads are all unit variants is a value enum
/// (see [`read_enum_values`]). Any other enum is described variant by variant by the library's
/// `enum_schema`, under serde's representation: external, internal (`tag`), adjacent (`tag`
/// and `content`) or untagged, with `#[serde(untagged)]` variants after the tagged ones.
#[inline]
fn read_enum<'a>(
    name: &Ident,
    attrs: &'a [Attribute],
    data_enum: &'a syn::DataEnum,
) -> SynResult<Body<'a>> {
    let mut container: Container = read_container(attrs)?;
    if json_schema_flag(attrs, "repr")? {
        return read_repr_enum(name, attrs, data_enum, container);
    }
    let rule: Option<RenameRule> = rename_rule(attrs, "rename_all")?;
    let rules: RenameRules = RenameRules {
        read: rule,
        written: written_rename_rule_from_attrs(attrs, "rename_all")?,
    };
    let fields_rules: RenameRules = RenameRules {
        read: rename_rule(attrs, "rename_all_fields")?,
        written: written_rename_rule_from_attrs(attrs, "rename_all_fields")?,
    };
    let tag: Option<String> = serde_str(attrs, "tag")?;
    let content: Option<String> = serde_str(attrs, "content")?;
    let untagged: bool = serde_has(attrs, "untagged")?;
    container.written_as_other |= writes_unread_variant(data_enum, rules, untagged)?;
    let denies: bool = serde_has(attrs, "deny_unknown_fields")?;
    let one_of: bool = json_schema_flag(attrs, "one_of")?;
    let flatten_single_entry: bool = json_schema_flag(attrs, "flatten_single_entry")?;
    let tagging: Tagging = match (&tag, &content, untagged) {
        (_, _, true) => Tagging::Untagged {
            one_of,
            flatten_single_entry,
        },
        (Some(tag), Some(content), false) => Tagging::Adjacent {
            tag: tag.clone(),
            content: content.clone(),
        },
        (Some(tag), None, false) => Tagging::Internal { tag: tag.clone() },
        (None, _, false) => Tagging::External,
    };
    let internal: bool = tag.is_some() && content.is_none() && !untagged;
    let variants: Vec<&Variant> = read_variants(data_enum)?;
    let keys: EnumKeys = read_enum_keys(
        name,
        data_enum,
        &variants,
        (rule, fields_rules, denies),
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
        let values: Vec<EnumValue> = read_enum_values(&variants, rule)?;
        let tagged_when_buffered: bool = values
            .iter()
            .all(|value: &EnumValue| matches!(value, EnumValue::Name(_)));
        let spec: EnumModel = read_enum_spec(
            name,
            &variants,
            Tagging::External,
            rule,
            (fields_rules, denies),
        )?;
        return Ok(Body::ValueEnum {
            container,
            values,
            spec,
            tagged_when_buffered,
            keys,
        });
    }
    for variant in &variants {
        if variant_value_tokens(variant)?.is_some() {
            return Err(Error::new_spanned(
                variant, codes::MISPLACED_ATTRIBUTE_KEY.label("json_schema(value = ...) applies to the variants of an enum of unit variants only"),
            ));
        }
        if internal
            && !serde_has(&variant.attrs, "untagged")?
            && matches!(&variant.fields, Fields::Unnamed(unnamed) if unnamed.unnamed.len() > 1)
        {
            return Err(Error::new_spanned(
                variant,
                codes::INTERNALLY_TAGGED_TUPLE
                    .label("serde cannot deserialize a tuple variant of an internally tagged enum"),
            ));
        }
    }
    let spec: EnumModel = read_enum_spec(name, &variants, tagging, rule, (fields_rules, denies))?;
    Ok(Body::Enum {
        container,
        spec,
        keys,
    })
}

/// The integer types of `#[repr(...)]` whose every value is a JSON number of ours.
const REPR_INTEGERS: [&str; 10] = [
    "u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "isize",
];

/// The enum `name` with `#[json_schema(repr)]`: its values are its discriminants, as `serde_repr`
/// (or an impl like it) reads and writes them.
///
/// A derive cannot see which impl of serde's traits a type has, so what `serde_repr` takes is
/// checked here: a `#[repr(...)]` of an integer type, and unit variants only. It reads no serde
/// attribute but `#[serde(other)]`, so an attribute here means serde's own derive, or does nothing;
/// `other` makes every integer valid, which a list of values does not say.
#[inline]
fn read_repr_enum<'a>(
    name: &Ident,
    attrs: &[Attribute],
    data_enum: &'a syn::DataEnum,
    container: Container<'a>,
) -> SynResult<Body<'a>> {
    if !has_integer_repr(attrs)? {
        return Err(Error::new_spanned(
            name,
            codes::INVALID_REPR.label(format!(
                "json_schema(repr) requires `#[repr(...)]` with an integer type of at most 64 bits: {}",
                one_of(&REPR_INTEGERS)
            )),
        ));
    }
    if data_enum.variants.is_empty() {
        return Err(Error::new_spanned(
            name,
            codes::INVALID_REPR.label("json_schema(repr) requires at least one variant"),
        ));
    }
    let serde_attr = |attrs: &[Attribute]| -> Option<Attribute> {
        attrs
            .iter()
            .find(|attr: &&Attribute| attr.path().is_ident("serde"))
            .cloned()
    };
    let no_serde: &str = "json_schema(repr) takes no `#[serde(...)]` attribute: `serde_repr` \
                          ignores it, and serde's own derive reads names, not integers";
    if let Some(attr) = serde_attr(attrs) {
        return Err(Error::new_spanned(
            attr,
            codes::INVALID_REPR.label(no_serde),
        ));
    }
    for variant in &data_enum.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(Error::new_spanned(
                variant,
                codes::INVALID_REPR
                    .label("json_schema(repr) applies to an enum of unit variants only"),
            ));
        }
        if serde_has(&variant.attrs, "other")? {
            return Err(Error::new_spanned(
                variant,
                codes::INVALID_REPR.label(
                    "json_schema(repr) does not support `#[serde(other)]`, which makes \
                     every integer valid; use `schema_with` where the enum is used, or implement `ToJsonSchema`",
                ),
            ));
        }
        if let Some(attr) = serde_attr(&variant.attrs) {
            return Err(Error::new_spanned(
                attr,
                codes::INVALID_REPR.label(no_serde),
            ));
        }
        if let Some(meta) = json_schema_arg(&variant.attrs, "value")? {
            return Err(Error::new_spanned(
                &meta,
                codes::INVALID_REPR.label(
                    "json_schema(repr) takes each value from the variant's \
                     discriminant, so `value` does not apply",
                ),
            ));
        }
    }
    Ok(Body::Repr {
        container,
        variants: data_enum.variants.iter().collect(),
    })
}

/// Whether a `#[repr(...)]` in `attrs` names one of [`REPR_INTEGERS`].
#[inline]
fn has_integer_repr(attrs: &[Attribute]) -> SynResult<bool> {
    let mut found: bool = false;
    for attr in attrs {
        if !attr.path().is_ident("repr") {
            continue;
        }
        let metas: Punctuated<Meta, Token![,]> =
            attr.parse_args_with(Punctuated::parse_terminated)?;
        found |= metas.iter().any(|meta: &Meta| {
            REPR_INTEGERS
                .iter()
                .any(|name: &&str| meta.path().is_ident(name))
        });
    }
    Ok(found)
}

/// The value of a discriminant that is an integer or byte literal, or a constant `constant` knows,
/// optionally negated, in any number of parentheses; `None` for any other expression.
#[inline]
pub fn discriminant_value(
    expr: &Expr,
    constant: impl FnOnce(&Ident) -> Option<i128>,
) -> Option<i128> {
    let mut expr: &Expr = expr;
    let mut negative: bool = false;
    loop {
        match expr {
            Expr::Group(group) => expr = &group.expr,
            Expr::Paren(paren) => expr = &paren.expr,
            Expr::Unary(syn::ExprUnary {
                op: syn::UnOp::Neg(_),
                expr: inner,
                ..
            }) => {
                negative = !negative;
                expr = inner;
            }
            _ => break,
        }
    }
    let value: i128 = match expr {
        Expr::Lit(syn::ExprLit {
            lit: Lit::Int(lit), ..
        }) => lit.base10_parse().ok()?,
        Expr::Lit(syn::ExprLit {
            lit: Lit::Byte(lit),
            ..
        }) => i128::from(lit.value()),
        Expr::Path(path) if path.qself.is_none() => constant(path.path.get_ident()?)?,
        _ => return None,
    };
    Some(if negative { -value } else { value })
}

/// The keys of the enum `name` (`data_enum`, of which serde reads `variants`) under
/// `#[serde(flatten)]`, under its variant and field `rename_all` rules, whether it is
/// `#[serde(deny_unknown_fields)]`, its `(tag, content)` and `untagged`: the keys of
/// [`enum_taken_keys`], or, when variants read a buffered copy of the map, the nested enums of
/// [`buffered_variant_keys`] and whether every variant rejects the keys it does not read.
#[inline]
fn read_enum_keys<'a>(
    name: &Ident,
    data_enum: &syn::DataEnum,
    variants: &[&'a Variant],
    (rule, fields_rules, denies): (Option<RenameRule>, RenameRules, bool),
    (tag, content): (Option<&str>, Option<&str>),
    untagged: bool,
) -> SynResult<EnumKeys<'a>> {
    let internal_tag: Option<&str> = tag.filter(|_| content.is_none() && !untagged);
    let mut buffers: bool = untagged || internal_tag.is_some();
    for variant in &data_enum.variants {
        buffers |= serde_has(&variant.attrs, "untagged")?;
    }
    if !buffers {
        let (keys, first_only): (Vec<LitStr>, bool) =
            enum_taken_keys(data_enum, rule, tag, content, untagged)?;
        let adjacent: Option<AdjacentKeys> = match (tag, content) {
            (Some(tag), Some(content)) => {
                let mut any_tag: bool = false;
                for variant in &data_enum.variants {
                    any_tag |= serde_has(&variant.attrs, "other")?;
                }
                Some(AdjacentKeys {
                    tag: tag.to_string(),
                    content: content.to_string(),
                    tags: variant_names(data_enum, rule)?,
                    any_tag,
                })
            }
            _ => None,
        };
        return Ok(EnumKeys::Taken(TakenKeys {
            keys,
            alias_groups: Vec::new(),
            first_only,
            adjacent,
            denies: false,
        }));
    }
    Ok(EnumKeys::Buffered {
        variants: buffered_variant_keys(
            name,
            variants,
            internal_tag,
            untagged,
            fields_rules,
            denies,
        )?,
        closures: variant_closures(variants, internal_tag, untagged, denies)?,
    })
}

/// The tag a variant of an enum serde reads from a buffered copy of the map hides from it: the
/// internal tag `internal_tag` (`Some(Some(tag))`), none for an untagged variant (`Some(None)`),
/// or `None` for an externally or adjacently tagged variant, which reads its payload from under
/// its own key.
#[expect(
    clippy::option_option,
    reason = "whether the variant reads the copy, then the tag it hides"
)]
#[inline]
fn buffered_variant_tag(
    variant: &Variant,
    internal_tag: Option<&str>,
    untagged: bool,
) -> SynResult<Option<Option<String>>> {
    Ok(if untagged || serde_has(&variant.attrs, "untagged")? {
        Some(None)
    } else {
        internal_tag.map(|tag: &str| Some(tag.to_string()))
    })
}

/// Each variant of the enum `name` that serde reads from a buffered copy of the map under
/// `#[serde(flatten)]` and that may hold a flattened externally tagged enum: a struct variant
/// with a flattened field (named by `fields_rules`, `deny_unknown_fields` when `denies`), or a
/// newtype variant (its payload, `Option`s stripped, may flatten one). The struct variant of an
/// enum with no other is there too, for the keys it always reads. An internally tagged variant
/// reads the copy without the tag, an untagged one reads it whole, and an externally or
/// adjacently tagged variant reads its payload from under its own key, so it holds none.
#[inline]
fn buffered_variant_keys<'a>(
    name: &Ident,
    variants: &[&'a Variant],
    internal_tag: Option<&str>,
    untagged: bool,
    fields_rules: RenameRules,
    denies: bool,
) -> SynResult<Vec<VariantKeys<'a>>> {
    let mut found: Vec<VariantKeys<'a>> = Vec::new();
    for variant in variants {
        let Some(tag) = buffered_variant_tag(variant, internal_tag, untagged)? else {
            continue;
        };
        let reads: VariantReads<'a> = match &variant.fields {
            Fields::Named(named) => {
                let mut flattens: bool = false;
                for field in &named.named {
                    flattens |=
                        !serde_skipped(&field.attrs)? && serde_has(&field.attrs, "flatten")?;
                }
                if !flattens && variants.len() > 1 {
                    continue;
                }
                VariantReads::Struct(read_variant_object(
                    name,
                    variant,
                    named,
                    (fields_rules, denies),
                )?)
            }
            Fields::Unnamed(unnamed)
                if unnamed.unnamed.len() == 1 && !skipped_newtype(variant)? =>
            {
                VariantReads::Newtype(buffered_payload_type(&unnamed.unnamed[0])?)
            }
            Fields::Unnamed(_) | Fields::Unit => continue,
        };
        found.push(VariantKeys {
            variant: variant.ident.to_string(),
            tag,
            reads,
        });
    }
    Ok(found)
}

/// Whether each variant of an enum (`deny_unknown_fields` when `denies`) that serde reads from a
/// buffered copy of the map rejects the keys it does not read: a struct variant when the enum
/// denies them, a newtype variant when its payload does, and any other variant never.
#[inline]
fn variant_closures<'a>(
    variants: &[&'a Variant],
    internal_tag: Option<&str>,
    untagged: bool,
    denies: bool,
) -> SynResult<Vec<VariantClosure<'a>>> {
    let mut closures: Vec<VariantClosure<'a>> = Vec::new();
    for variant in variants {
        let reads_copy: bool = buffered_variant_tag(variant, internal_tag, untagged)?.is_some();
        closures.push(match &variant.fields {
            Fields::Named(_) if reads_copy => VariantClosure::Fixed(denies),
            Fields::Unnamed(unnamed)
                if reads_copy && unnamed.unnamed.len() == 1 && !skipped_newtype(variant)? =>
            {
                VariantClosure::Newtype(buffered_payload_type(&unnamed.unnamed[0])?)
            }
            _ => VariantClosure::Fixed(false),
        });
    }
    Ok(closures)
}

/// The struct variant `variant` (fields `named`) of the enum `name`, its fields named by its own
/// `rename_all`, else the enum's `rename_all_fields` rules `fields_rules`.
#[inline]
fn read_variant_object<'a>(
    name: &Ident,
    variant: &Variant,
    named: &'a syn::FieldsNamed,
    (fields_rules, denies): (RenameRules, bool),
) -> SynResult<ObjectModel<'a>> {
    let variant_rules: RenameRules = RenameRules {
        read: rename_rule(&variant.attrs, "rename_all")?.or(fields_rules.read),
        written: written_rename_rule_from_attrs(&variant.attrs, "rename_all")?
            .or(fields_rules.written),
    };
    read_object(
        &format!("{name}::{}", variant.ident),
        named.named.iter(),
        variant_rules,
        serde_has(&variant.attrs, "default")?,
        denies,
    )
}

/// Whether serde reads the newtype variant `variant` (field `field`) adjacently tagged without its
/// content key. `serde_derive` reads an absent content through its missing-field deserializer as
/// the field's type, whatever the field's own attributes, unless the variant has
/// `deserialize_with` or `with`; only a type that reads an absent value
/// (`ToJsonSchema::READS_ABSENT`) accepts that. `own_schema` says that the field has its type's
/// schema, so the type implements `ToJsonSchema`; otherwise its name decides.
#[inline]
fn variant_reads_absent<'a>(
    variant: &Variant,
    field: &'a Field,
    own_schema: bool,
) -> SynResult<ReadsAbsent<'a>> {
    let custom_deserializer: bool =
        serde_has(&variant.attrs, "deserialize_with")? || serde_has(&variant.attrs, "with")?;
    let ty: &Type = &field.ty;
    Ok(if custom_deserializer {
        ReadsAbsent::Const(false)
    } else if own_schema {
        ReadsAbsent::OfType(ty)
    } else {
        ReadsAbsent::Const(name_reads_absent(ty))
    })
}

/// The variants serde reads of the enum `name`, under `tagging`, variant names by `rule`.
#[inline]
fn read_enum_spec<'a>(
    name: &Ident,
    variants: &[&'a Variant],
    tagging: Tagging,
    rule: Option<RenameRule>,
    (fields_rules, denies): (RenameRules, bool),
) -> SynResult<EnumModel<'a>> {
    let mut models: Vec<VariantModel<'a>> = Vec::new();
    for variant in variants {
        let variant_name: String = variant_external_name(variant, rule)?;
        let name_lit: LitStr = LitStr::new(&variant_name, variant.ident.span());
        let doc: Vec<&Expr> = doc_exprs(&variant.attrs);
        let shape: VariantShape<'a> = match &variant.fields {
            Fields::Unit => VariantShape::Unit,
            Fields::Unnamed(unnamed) if skipped_newtype(variant)? => VariantShape::SkippedNewtype {
                reads_absent: variant_reads_absent(variant, &unnamed.unnamed[0], false)?,
            },
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                let field: &Field = &unnamed.unnamed[0];
                let ty: TypeRef<'a> = schema_type(field)?;
                let own_schema: bool = field_str_attr(field, "with")?.is_none();
                let reads_absent: ReadsAbsent<'a> =
                    variant_reads_absent(variant, field, own_schema)?;
                VariantShape::Newtype { ty, reads_absent }
            }
            Fields::Unnamed(unnamed) => {
                let read: Vec<&Field> = read_tuple_fields(unnamed.unnamed.iter())?;
                // serde takes no `default` on an enum, so only a field's own counts.
                let required: usize = required_tuple_len(&read, false)?;
                let omitted: Vec<bool> = omitted_elements(&read)?;
                let items: Vec<TypeRef<'a>> = read
                    .into_iter()
                    .map(|field: &Field| {
                        Ok(match schema_type(field)? {
                            TypeRef::Written(_) => TypeRef::Written(element_type(field)?),
                            parsed @ TypeRef::Parsed(_) => parsed,
                        })
                    })
                    .collect::<SynResult<Vec<TypeRef<'a>>>>()?;
                VariantShape::Tuple {
                    items,
                    required,
                    omitted,
                }
            }
            Fields::Named(named) => VariantShape::Struct(read_variant_object(
                name,
                variant,
                named,
                (fields_rules, denies),
            )?),
        };
        let untagged: bool = serde_has(&variant.attrs, "untagged")?;
        let other: bool = serde_has(&variant.attrs, "other")?;
        let aliases: Vec<LitStr> =
            serde_aliases(&variant.attrs, &variant_name, variant.ident.span())?;
        models.push(VariantModel {
            name: name_lit,
            aliases,
            doc,
            shape,
            untagged,
            other,
        });
    }
    Ok(EnumModel {
        tagging,
        variants: models,
        denies,
    })
}

/// The values of an enum of unit variants: a variant's `#[json_schema(value = <JSON literal>)]`,
/// else its serde name and aliases as strings.
#[inline]
fn read_enum_values(variants: &[&Variant], rule: Option<RenameRule>) -> SynResult<Vec<EnumValue>> {
    let mut values: Vec<EnumValue> = Vec::new();
    for variant in variants {
        if let Some(tokens) = variant_value_tokens(variant)? {
            values.push(EnumValue::Json(tokens));
        } else {
            let external: String = variant_external_name(variant, rule)?;
            values.push(EnumValue::Name(LitStr::new(
                &external,
                variant.ident.span(),
            )));
            for alias in serde_aliases(&variant.attrs, &external, variant.ident.span())? {
                values.push(EnumValue::Name(alias));
            }
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::{closest_key, edit_distance};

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

    /// Inputs whose attribute strings nest or repeat operators 135 times.
    #[cfg(feature = "source")]
    fn deep_inputs() -> Vec<syn::DeriveInput> {
        let ty: String = format!("{}u8{}", "Vec<".repeat(135), ">".repeat(135));
        let bound: String = format!("T: Into<{ty}>");
        [
            format!("#[serde(from = \"{ty}\")] struct S {{ a: u8 }}"),
            format!("struct S {{ #[json_schema(with = \"{ty}\")] a: u8 }}"),
            format!("#[json_schema(bound = \"{bound}\")] struct S<T> {{ a: T }}"),
        ]
        .iter()
        .map(|source: &String| syn::parse_str(source).expect("derive input"))
        .collect()
    }

    #[cfg(feature = "source")]
    #[test]
    fn a_derive_reads_attribute_strings_of_any_depth() {
        let expected: Vec<bool> = vec![true; 3];
        let read = || -> Vec<bool> {
            deep_inputs()
                .iter()
                .map(|input: &syn::DeriveInput| super::read_model(input).is_ok())
                .collect()
        };
        // As much stack as rustc gives a derive: a test's 2 MB is too small for an unoptimized syn.
        let actual: Vec<bool> = std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(read)
            .expect("spawns")
            .join()
            .expect("no panic");
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "source")]
    #[test]
    fn a_source_file_reads_attribute_strings_up_to_the_nesting_limit() {
        // A long sum of bounds does not nest, so it is read whatever its length.
        let flat: syn::DeriveInput = syn::parse_str(&format!(
            "#[json_schema(bound = \"T: {}\")] struct S<T> {{ a: T }}",
            vec!["Clone"; 300].join(" + ")
        ))
        .expect("derive input");
        let expected: (Vec<bool>, bool) = (vec![true; 3], true);
        let actual: (Vec<bool>, bool) = (
            deep_inputs()
                .iter()
                .map(|input: &syn::DeriveInput| {
                    super::read_source_model(input, false)
                        .is_err_and(|error: syn::Error| error.to_string().contains("128 levels"))
                })
                .collect(),
            super::read_source_model(&flat, false).is_ok(),
        );
        assert_eq!(expected, actual);
    }
}
