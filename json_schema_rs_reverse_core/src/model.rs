//! The model of a type as `#[derive(ToJsonSchema)]` reads it (the reader's output, the emitter's
//! input). It mirrors the library's `derive_support` specs: every value that depends on the input
//! is here, already decided by the attribute rules, and field types stay `syn::Type`s.

use proc_macro2::TokenStream;
use std::ops::Deref;
use syn::{
    Expr, ExprPath, Generics, Ident, LitBool, LitStr, Path, Result as SynResult, Type, Variant,
    WherePredicate,
};

/// A derived type: its name, generics, library path, bounds and schema body.
pub struct TypeModel<'a> {
    /// The type's name.
    pub ident: &'a Ident,
    /// The type's own generics (the bounds are in [`TypeModel::bound`]).
    pub generics: &'a Generics,
    /// The library's path: `#[json_schema(crate = "...")]`, else `::json_schema_rs`.
    pub crate_path: Path,
    /// The `where` predicates the impls add.
    pub bound: Bound<'a>,
    /// How the type's schema is built.
    pub body: Body<'a>,
    /// The type as serde writes it, its [`TypeModel::body`] one that describes a written value.
    /// `None` when `body` describes that too; an error when only the written type has one, which
    /// matters only to a schema of what serde writes.
    pub written: Option<SynResult<Box<TypeModel<'a>>>>,
}

/// The predicates the impls of a generic type add.
pub enum Bound<'a> {
    /// `#[json_schema(bound = "...")]`, replacing the inferred ones.
    Explicit(Vec<WherePredicate>),
    /// No `bound`: every type the derive reads, whose type parameters get `T: ToJsonSchema`.
    Inferred(Vec<TypeRef<'a>>),
}

/// The shape of a derived type's schema.
pub enum Body<'a> {
    /// `#[serde(from = "...")]` / `#[serde(try_from = "...")]`: the type serde reads instead
    /// (`#[serde(into = "...")]` in [`TypeModel::written`]).
    Forwarded(Box<Type>),
    /// A newtype struct, or a `#[serde(transparent)]` struct read as its one field.
    Newtype(NewtypeModel<'a>),
    /// A struct with named fields.
    Object {
        /// The container's annotations.
        container: Container<'a>,
        /// The fields.
        spec: ObjectModel<'a>,
        /// The keys serde takes under `#[serde(flatten)]`, or `None` when a field is flattened
        /// itself (the keys are then walked through `spec`).
        keys: Option<TakenKeys>,
    },
    /// A tuple struct of more than one field.
    Tuple {
        /// The container's annotations.
        container: Container<'a>,
        /// The types of the fields serde reads, in order.
        items: Vec<&'a Type>,
        /// How many leading items serde requires.
        required: usize,
        /// See [`VariantShape::Tuple`]'s.
        omitted: Vec<bool>,
    },
    /// A unit struct.
    Unit {
        /// The container's annotations.
        container: Container<'a>,
    },
    /// An enum with `#[json_schema(repr)]`: its values are its discriminants.
    Repr {
        /// The container's annotations.
        container: Container<'a>,
        /// The variants, in order.
        variants: Vec<&'a Variant>,
    },
    /// An externally tagged enum whose variants serde reads are all unit variants.
    ValueEnum {
        /// The container's annotations.
        container: Container<'a>,
        /// The variants' values.
        values: Vec<EnumValue>,
        /// The enum as tagged variants (externally tagged): under `#[serde(flatten)]`, and read
        /// from a buffered copy if `tagged_when_buffered`.
        spec: EnumModel<'a>,
        /// Whether the enum read from a buffered copy is `spec`: serde reads a unit variant's
        /// name there as the key of a single-key object too. Not when a variant has a value of
        /// its own.
        tagged_when_buffered: bool,
        /// The keys serde takes under `#[serde(flatten)]`.
        keys: EnumKeys<'a>,
    },
    /// Any other enum.
    Enum {
        /// The container's annotations.
        container: Container<'a>,
        /// The variants.
        spec: EnumModel<'a>,
        /// The keys serde takes under `#[serde(flatten)]`.
        keys: EnumKeys<'a>,
    },
}

/// The container-level `#[json_schema(...)]` values every derived type carries.
pub struct Container<'a> {
    /// `title`.
    pub title: Option<String>,
    /// `description`, else the doc comments.
    pub description: Description<'a>,
    /// `comment`.
    pub comment: Option<String>,
    /// `id`.
    pub id: Option<String>,
    /// `rename`: the type's name in `$defs`, in place of its Rust name.
    pub rename: Option<String>,
    /// `inline`: the type's schema is written in place where it is used.
    pub inline: bool,
    /// `deprecated` (or Rust's `#[deprecated]`), `example` and `extend`.
    pub extras: ExtraKeywords,
    /// `transform`: an expression whose value rewrites the finished schema.
    pub transform: Option<Expr>,
    /// Whether serde may write the type in a shape the schema does not know: as another type
    /// (`#[serde(into = "...")]`), or as a variant it does not read, or reads by another name.
    pub written_as_other: bool,
}

impl Body<'_> {
    /// The container's annotations; `None` for a type serde reads as another.
    #[inline]
    #[must_use]
    pub fn container(&self) -> Option<&Container<'_>> {
        match self {
            Body::Forwarded(_) => None,
            Body::Newtype(newtype) => Some(&newtype.container),
            Body::Object { container, .. }
            | Body::Tuple { container, .. }
            | Body::Unit { container }
            | Body::Repr { container, .. }
            | Body::ValueEnum { container, .. }
            | Body::Enum { container, .. } => Some(container),
        }
    }
}

/// The keywords attributes add as JSON, on a container or a field: set after every other
/// attribute, before `transform`.
pub struct ExtraKeywords {
    /// The container is deprecated (a field's is [`FieldModel::deprecated`]).
    pub deprecated: bool,
    /// Each `example`'s JSON literal, in order.
    pub examples: Vec<TokenStream>,
    /// The keywords of `extend(...)` with their JSON literals, in order.
    pub extend: Vec<(LitStr, TokenStream)>,
}

impl ExtraKeywords {
    /// Whether no attribute adds a keyword.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.deprecated && self.examples.is_empty() && self.extend.is_empty()
    }

    /// Whether a type with these has the same keywords under `#[serde(flatten)]`: `deprecated`
    /// and `example` describe the type as a value of its own, so a flattened one leaves them out.
    #[inline]
    #[must_use]
    pub fn flattens_alike(&self) -> bool {
        !self.deprecated && self.examples.is_empty()
    }
}

/// A container's description.
pub enum Description<'a> {
    /// `#[json_schema(description = "...")]`.
    Attribute(LitStr),
    /// The values of its `#[doc = ...]` attributes, in order (none: no description).
    Docs(Vec<&'a Expr>),
}

/// One line of a field's description: its `#[json_schema(description = "...")]`, or a
/// `#[doc = ...]` value.
pub enum Doc<'a> {
    /// `#[json_schema(description = "...")]`.
    Lit(LitStr),
    /// A `#[doc = ...]` value: a string literal or a macro that expands to one.
    Expr(&'a Expr),
}

/// A numeric attribute value, kept exactly as written: integers stay integers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NumericLiteral {
    /// A non-negative integer.
    Unsigned(u64),
    /// A negative integer.
    Signed(i64),
    /// A float.
    Float(f64),
}

/// What the `#[validate(...)]` and `#[garde(...)]` rules of a field say of its JSON.
#[derive(Debug)]
pub struct Validation {
    /// The field is written `Option` and must be `Some`.
    pub required: bool,
    /// The constraints on the value, then on its items, then on theirs, as deep as there are any.
    pub levels: Vec<Constraints>,
}

/// The constraints `validator` and `garde` rules put on one value.
#[derive(Debug, Default, PartialEq)]
pub struct Constraints {
    /// `minimum`.
    pub minimum: Option<NumericLiteral>,
    /// `maximum`.
    pub maximum: Option<NumericLiteral>,
    /// `exclusiveMinimum`.
    pub exclusive_minimum: Option<NumericLiteral>,
    /// `exclusiveMaximum`.
    pub exclusive_maximum: Option<NumericLiteral>,
    /// `minLength`.
    pub min_length: Option<u64>,
    /// `maxLength`.
    pub max_length: Option<u64>,
    /// `minItems`.
    pub min_items: Option<u64>,
    /// `maxItems`.
    pub max_items: Option<u64>,
    /// `minProperties`.
    pub min_properties: Option<u64>,
    /// `maxProperties`.
    pub max_properties: Option<u64>,
    /// The patterns the string matches, all of them.
    pub patterns: Vec<String>,
    /// The pattern no string matches.
    pub excluded: Option<String>,
    /// The formats the string has one of: its `format`, when there is one.
    pub formats: &'static [&'static str],
}

/// A field's `#[json_schema(default = <literal>)]`.
pub enum DefaultValue {
    /// A string literal.
    String(LitStr),
    /// A boolean literal.
    Bool(LitBool),
    /// An integer or float literal, optionally negated.
    Number(NumericLiteral),
}

/// A newtype struct (`struct Name(T);`), or a `#[serde(transparent)]` struct read as its field.
pub struct NewtypeModel<'a> {
    /// The field's type.
    pub ty: &'a Type,
    /// Whether the struct is `#[serde(transparent)]` (it then reads an absent key as `ty` does).
    pub transparent: bool,
    /// The container's annotations.
    pub container: Container<'a>,
    /// `minimum`.
    pub minimum: Option<NumericLiteral>,
    /// `maximum`.
    pub maximum: Option<NumericLiteral>,
    /// `exclusive_minimum`.
    pub exclusive_minimum: Option<NumericLiteral>,
    /// `exclusive_maximum`.
    pub exclusive_maximum: Option<NumericLiteral>,
    /// `multiple_of`.
    pub multiple_of: Option<NumericLiteral>,
    /// `min_length`.
    pub min_length: Option<u64>,
    /// `max_length`.
    pub max_length: Option<u64>,
    /// `pattern`.
    pub pattern: Option<String>,
    /// The rules of `validator` and `garde` on its field.
    pub validation: Option<Validation>,
}

/// The named fields of a struct or struct variant.
pub struct ObjectModel<'a> {
    /// The struct (`Name`) or variant (`Enum::Variant`).
    pub label: String,
    /// The fields serde reads, not flattened.
    pub fields: Vec<FieldModel<'a>>,
    /// The `#[serde(flatten)]` fields serde reads.
    pub flattens: Vec<FlattenModel<'a>>,
    /// `#[serde(deny_unknown_fields)]`.
    pub denies: bool,
    /// What serde writes beside the keys of the fields it reads.
    pub written: Vec<WrittenOnly>,
    /// In [`TypeModel::written`]: a struct's `#[serde(tag = "...")]`.
    pub tag: Option<StructTag>,
}

/// The key of a struct's `#[serde(tag = "...")]`, which serde writes first.
pub struct StructTag {
    /// The key.
    pub key: LitStr,
    /// Its value: the struct's serde name.
    pub name: LitStr,
}

/// Whether serde leaves a field out of the object it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omitted {
    /// Never.
    Never,
    /// `#[serde(skip_serializing_if = "...")]`.
    Sometimes,
    /// `#[serde(skip_serializing_if = "Option::is_none")]`: whenever it is `None`.
    WhenNone,
}

/// What serde writes in an object and does not read back.
pub enum WrittenOnly {
    /// A key: a `skip_deserializing` field's, a `rename(serialize = "...")`, or a struct's `tag`.
    Key(LitStr),
    /// Keys the attributes do not name (a flattened `skip_deserializing` field's).
    Unknown,
}

/// A `#[serde(flatten)]` field.
pub struct FlattenModel<'a> {
    /// The field's name.
    pub field: String,
    /// The type whose flattened schema and keys it has.
    pub ty: TypeRef<'a>,
    /// Whether serde may write nothing for it (`#[serde(skip_serializing_if = "...")]`).
    pub omitted: bool,
}

/// A (non-flattened) named field.
pub struct FieldModel<'a> {
    /// The property name.
    pub key: LitStr,
    /// serde's aliases of the field.
    pub aliases: Vec<LitStr>,
    /// Where its schema comes from.
    pub schema: SchemaOf<'a>,
    /// Whether it is required.
    pub required: Required<'a>,
    /// How serde reads it as an element of a struct variant's sequence.
    pub positional: Positional,
    /// Whether serde leaves it out when it writes.
    pub omitted: Omitted,
    /// Whether it is an `Option` that serde itself writes, with the schema of an attribute.
    pub explicit_option: bool,
    /// Its description lines.
    pub doc: Vec<Doc<'a>>,
    /// `minimum`.
    pub minimum: Option<NumericLiteral>,
    /// `maximum`.
    pub maximum: Option<NumericLiteral>,
    /// `exclusive_minimum`.
    pub exclusive_minimum: Option<NumericLiteral>,
    /// `exclusive_maximum`.
    pub exclusive_maximum: Option<NumericLiteral>,
    /// `multiple_of`.
    pub multiple_of: Option<NumericLiteral>,
    /// `min_items`.
    pub min_items: Option<u64>,
    /// `max_items`.
    pub max_items: Option<u64>,
    /// `unique_items`.
    pub unique_items: bool,
    /// `min_length`.
    pub min_length: Option<u64>,
    /// `max_length`.
    pub max_length: Option<u64>,
    /// `pattern`.
    pub pattern: Option<LitStr>,
    /// `deprecated`, else Rust's `#[deprecated]`.
    pub deprecated: bool,
    /// `default`.
    pub default: Option<DefaultValue>,
    /// `example` and `extend`.
    pub extras: ExtraKeywords,
    /// `transform`: an expression whose value rewrites the field's finished schema.
    pub transform: Option<Expr>,
    /// The rules of `validator` and `garde`.
    pub validation: Option<Validation>,
}

/// Where a field's schema comes from.
pub enum SchemaOf<'a> {
    /// A type's `ToJsonSchema`.
    Type(TypeRef<'a>),
    /// `#[json_schema(schema_with = "path")]`: the schema `path(generator)` returns.
    Function(ExprPath),
}

/// Whether a field is required.
pub enum Required<'a> {
    /// Decided by its attributes.
    Const(bool),
    /// Unless the type reads an absent key (`!<T as ToJsonSchema>::READS_ABSENT`).
    UnlessReadsAbsent(&'a Type),
}

/// How serde reads a field as an element of a struct variant's sequence.
#[derive(Debug, Clone, Copy)]
pub struct Positional {
    /// Whether the field is written `Option` and has its inner type's own schema.
    pub stripped_option: bool,
    /// Whether it has a serde default.
    pub serde_default: bool,
}

/// Whether serde reads a newtype variant adjacently tagged without its content key.
pub enum ReadsAbsent<'a> {
    /// Decided by its attributes or its type's name.
    Const(bool),
    /// As the type reads an absent value (`<T as ToJsonSchema>::READS_ABSENT`).
    OfType(&'a Type),
}

/// serde's representation of an enum.
pub enum Tagging {
    /// Externally tagged.
    External,
    /// `#[serde(tag = "...")]`.
    Internal {
        /// The tag key.
        tag: String,
    },
    /// `#[serde(tag = "...", content = "...")]`.
    Adjacent {
        /// The tag key.
        tag: String,
        /// The content key.
        content: String,
    },
    /// `#[serde(untagged)]`.
    Untagged {
        /// `#[json_schema(one_of)]`.
        one_of: bool,
        /// `#[json_schema(flatten_single_entry)]`.
        flatten_single_entry: bool,
    },
}

/// The variants of an enum serde reads, under its representation.
pub struct EnumModel<'a> {
    /// The representation.
    pub tagging: Tagging,
    /// The variants serde reads.
    pub variants: Vec<VariantModel<'a>>,
    /// `#[serde(deny_unknown_fields)]`.
    pub denies: bool,
}

/// A variant serde reads.
pub struct VariantModel<'a> {
    /// Its serde name.
    pub name: LitStr,
    /// Its serde aliases.
    pub aliases: Vec<LitStr>,
    /// Its `#[doc = ...]` values.
    pub doc: Vec<&'a Expr>,
    /// Its fields.
    pub shape: VariantShape<'a>,
    /// `#[serde(untagged)]`.
    pub untagged: bool,
    /// `#[serde(other)]`.
    pub other: bool,
}

/// The fields of a variant.
pub enum VariantShape<'a> {
    /// No fields.
    Unit,
    /// A newtype variant whose field serde skips.
    SkippedNewtype {
        /// Whether serde reads it adjacently tagged without its content.
        reads_absent: ReadsAbsent<'a>,
    },
    /// A newtype variant.
    Newtype {
        /// The type whose schema the field has.
        ty: TypeRef<'a>,
        /// Whether serde reads it adjacently tagged without its content.
        reads_absent: ReadsAbsent<'a>,
    },
    /// A tuple variant.
    Tuple {
        /// The schema types of the fields serde reads.
        items: Vec<TypeRef<'a>>,
        /// How many leading items serde requires.
        required: usize,
        /// In [`TypeModel::written`]: whether serde may leave out each of `items`
        /// (`#[serde(skip_serializing_if = "...")]`). Empty when it writes them all.
        omitted: Vec<bool>,
    },
    /// A struct variant.
    Struct(ObjectModel<'a>),
}

/// A value of an enum of unit variants.
pub enum EnumValue {
    /// A serde name (or alias), a string.
    Name(LitStr),
    /// `#[json_schema(value = <JSON literal>)]`, in `serde_json::json!` syntax.
    Json(TokenStream),
}

/// The keys serde takes out of its parent's map when it reads a type under `#[serde(flatten)]`.
pub struct TakenKeys {
    /// Every key taken.
    pub keys: Vec<LitStr>,
    /// The names of each aliased field.
    pub alias_groups: Vec<Vec<LitStr>>,
    /// Whether only the first found is taken.
    pub first_only: bool,
    /// An adjacently tagged enum's keys.
    pub adjacent: Option<AdjacentKeys>,
    /// `#[serde(deny_unknown_fields)]`.
    pub denies: bool,
}

/// An adjacently tagged enum under `#[serde(flatten)]`.
pub struct AdjacentKeys {
    /// The tag key.
    pub tag: String,
    /// The content key.
    pub content: String,
    /// Every name and alias of a variant serde reads.
    pub tags: Vec<LitStr>,
    /// Whether a variant is `#[serde(other)]`.
    pub any_tag: bool,
}

/// The keys of an enum under `#[serde(flatten)]`.
pub enum EnumKeys<'a> {
    /// Keys it takes from the map.
    Taken(TakenKeys),
    /// Its variants read a buffered copy of the map.
    Buffered {
        /// The variants that may hold a flattened externally tagged enum.
        variants: Vec<VariantKeys<'a>>,
        /// Whether each variant rejects the keys it does not read.
        closures: Vec<VariantClosure<'a>>,
    },
}

/// A variant that reads a buffered copy of the map and may hold a flattened externally tagged
/// enum.
pub struct VariantKeys<'a> {
    /// The variant's Rust name.
    pub variant: String,
    /// The internal tag it hides from the copy (`None`: untagged).
    pub tag: Option<String>,
    /// What it reads.
    pub reads: VariantReads<'a>,
}

/// What a variant reads from a buffered copy of the map.
pub enum VariantReads<'a> {
    /// A struct variant's fields.
    Struct(ObjectModel<'a>),
    /// A newtype variant's payload type.
    Newtype(TypeRef<'a>),
}

/// Whether a variant read from a buffered copy rejects the keys it does not read.
pub enum VariantClosure<'a> {
    /// Decided by the attributes.
    Fixed(bool),
    /// As its payload type does.
    Newtype(TypeRef<'a>),
}

/// A type the derive names: one written in the input, or one parsed from an attribute's string
/// (`#[json_schema(with = "...")]`), boxed so the model stays small.
pub enum TypeRef<'a> {
    /// A type written in the input.
    Written(&'a Type),
    /// A type parsed from an attribute.
    Parsed(Box<Type>),
}

impl Deref for TypeRef<'_> {
    type Target = Type;

    #[inline]
    fn deref(&self) -> &Type {
        match self {
            Self::Written(ty) => ty,
            Self::Parsed(ty) => ty,
        }
    }
}
