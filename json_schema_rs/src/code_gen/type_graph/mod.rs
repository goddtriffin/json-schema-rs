//! The language-neutral type graph codegen builds from JSON Schema, before lowering to a target
//! language (see DESIGN.md, *Codegen intermediate representation*).
//!
//! A [`TypeGraph`] is an arena of [`TypeNode`]s addressed by [`TypeId`]. Children are ids, never
//! pointers, so a recursive schema is a graph with a cycle and needs no special shape. The graph is
//! built by [`build()`] (one walk of every input schema through its `$ref` registry), then the
//! [`passes`] rewrite it in a fixed order (DESIGN.md, *Passes*).

mod build;
mod keywords;
mod loops;
pub(crate) mod passes;

pub(crate) use build::{RawSubschemas, TargetSources, build};

use crate::json_schema::{IntegerSemantics, JsonType};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Index of a node in a [`TypeGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct TypeId(pub(crate) u32);

impl TypeId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// The width of an integer type, chosen from the schema's exact bounds (narrowest that holds
/// every allowed integer; `I64` when a side is unbounded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum IntWidth {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
}

impl IntWidth {
    /// The values the integer type holds: (lowest, highest).
    pub(crate) fn range(self) -> (i128, i128) {
        match self {
            IntWidth::U8 => (0, i128::from(u8::MAX)),
            IntWidth::U16 => (0, i128::from(u16::MAX)),
            IntWidth::U32 => (0, i128::from(u32::MAX)),
            IntWidth::U64 => (0, i128::from(u64::MAX)),
            IntWidth::I8 => (i128::from(i8::MIN), i128::from(i8::MAX)),
            IntWidth::I16 => (i128::from(i16::MIN), i128::from(i16::MAX)),
            IntWidth::I32 => (i128::from(i32::MIN), i128::from(i32::MAX)),
            IntWidth::I64 => (i128::from(i64::MIN), i128::from(i64::MAX)),
        }
    }
}

/// A string `format` that maps to its own type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum StringFormat {
    /// Any string.
    Plain,
    /// `format: "uuid"`: `uuid::Uuid` (the `uuid` feature).
    Uuid,
    /// `format: "date-time"`: `chrono::DateTime<chrono::FixedOffset>` (the `chrono` feature).
    DateTime,
    /// `format: "date"`: `chrono::NaiveDate` (the `chrono` feature).
    Date,
    /// `format: "ipv4"`: `std::net::Ipv4Addr`.
    Ipv4,
    /// `format: "ipv6"`: `std::net::Ipv6Addr`.
    Ipv6,
}

impl StringFormat {
    /// The format with a Rust type named `name`; [`StringFormat::Plain`] when there is none or
    /// its crate's feature is off.
    pub(crate) fn of(name: &str) -> Self {
        match name {
            "uuid" if cfg!(feature = "uuid") => Self::Uuid,
            "date-time" if cfg!(feature = "chrono") => Self::DateTime,
            "date" if cfg!(feature = "chrono") => Self::Date,
            "ipv4" => Self::Ipv4,
            "ipv6" => Self::Ipv6,
            _ => Self::Plain,
        }
    }

    /// The Rust type: a path, so no generated item name is taken by an import (a schema's
    /// `DateTime` definition stays `DateTime`); `Uuid` is imported.
    pub(crate) fn rust_type(self) -> &'static str {
        match self {
            Self::Plain => "String",
            Self::Uuid => "Uuid",
            Self::DateTime => "chrono::DateTime<chrono::FixedOffset>",
            Self::Date => "chrono::NaiveDate",
            Self::Ipv4 => "std::net::Ipv4Addr",
            Self::Ipv6 => "std::net::Ipv6Addr",
        }
    }
}

/// String keywords carried to the generated code as metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct StringConstraints {
    pub(crate) min_length: Option<u64>,
    pub(crate) max_length: Option<u64>,
    pub(crate) pattern: Option<String>,
}

/// Array keywords carried to the generated code as metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ArrayConstraints {
    pub(crate) min_items: Option<u64>,
    pub(crate) max_items: Option<u64>,
}

/// Number keywords of a constrained newtype, carried to its `#[json_schema(...)]` attributes:
/// the tightest bound of each kind, and `multipleOf` when the conjunction has one value for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct NumberConstraints {
    pub(crate) minimum: Option<serde_json::Number>,
    pub(crate) maximum: Option<serde_json::Number>,
    pub(crate) exclusive_minimum: Option<serde_json::Number>,
    pub(crate) exclusive_maximum: Option<serde_json::Number>,
    pub(crate) multiple_of: Option<serde_json::Number>,
}

/// A scalar node generated as a constrained newtype
/// ([`CodeGenSettings::constrained_newtypes`](crate::CodeGenSettings::constrained_newtypes)):
/// its schema asserts more than the Rust scalar holds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Newtype {
    /// The number keywords (empty for strings and booleans, whose keywords are on the node).
    pub(crate) numbers: NumberConstraints,
    pub(crate) annotations: Annotations,
}

/// Annotations that document a named type. With [`DedupeMode::Full`](crate::DedupeMode::Full)
/// every one takes part in deduplication; with `Functional` only `title` does.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Annotations {
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) comment: Option<String>,
    pub(crate) examples: Option<Vec<Value>>,
    pub(crate) deprecated: Option<bool>,
    pub(crate) id: Option<String>,
    /// The schema's `default` (only with
    /// [`CodeGenSettings::schema_defaults`](crate::CodeGenSettings::schema_defaults)).
    pub(crate) default: Option<Value>,
}

/// One field of an [`ObjectNode`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field {
    /// The property name in JSON.
    pub(crate) json_key: String,
    /// The value's type. A nullable value is an [`TypeNode::Option`].
    pub(crate) ty: TypeId,
    /// Whether the property must be present (`required`).
    pub(crate) required: bool,
    /// The property's `default`.
    pub(crate) default: Option<Value>,
    /// The property's `description` (from the property schema itself, not its `$ref` target).
    pub(crate) description: Option<String>,
    /// The property's `deprecated`.
    pub(crate) deprecated: Option<bool>,
}

/// An object with named properties.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ObjectNode {
    /// Fields in JSON key order.
    pub(crate) fields: Vec<Field>,
    /// `additionalProperties: false`.
    pub(crate) deny_unknown: bool,
    /// The value type of `additionalProperties` when it is a schema (other than `true`).
    pub(crate) additional: Option<TypeId>,
    /// The type that reads every key no field names, in place of `additional`: the conjunction's
    /// `$ref`'d union, flattened into the struct instead of distributed over (see
    /// DESIGN.md, *allOf*). `additional` is then `None` and `deny_unknown` false.
    pub(crate) rest: Option<TypeId>,
    pub(crate) annotations: Annotations,
}

/// Which keyword a union came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum UnionKind {
    AnyOf,
    OneOf,
    /// A `type` array with two or more non-null types.
    TypeArray,
}

/// One alternative of a [`UnionNode`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Variant {
    pub(crate) ty: TypeId,
    /// The branch's `title`, when it is an inline schema (not a `$ref`) that has one.
    pub(crate) title: Option<String>,
    /// What tells the branch apart from the others (its one string, a property only it
    /// requires, a JSON type only it has), when something does: its variant and its type are
    /// named after it.
    pub(crate) label: Option<String>,
    /// Whether the branch is a `$ref` (its variant is named after the target's type).
    pub(crate) is_ref: bool,
    /// When the variant stands for several branches (string `enum` / `const` branches merged
    /// into one enum), each branch's validation target, in branch order; when it stands for the
    /// union's own conjunction without the union (`Builder::loop_union`), the union's target.
    /// Empty for any other variant, which validates at its type's target.
    pub(crate) branches: Vec<Option<ValidationTarget>>,
    /// The `discriminator` values that select this variant (under
    /// [`Discriminators::Tagged`](crate::Discriminators::Tagged), when the union has a
    /// [`UnionNode::tag`]), in order; empty otherwise.
    pub(crate) tag_values: Vec<String>,
    /// Whether this variant is the `discriminator`'s `defaultMapping`: it is read when the tag
    /// is missing or maps to no variant.
    pub(crate) tag_default: bool,
}

/// `oneOf` / `anyOf` (or a multi-type `type` array): exactly one / at least one alternative.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UnionNode {
    pub(crate) kind: UnionKind,
    /// Alternatives in schema order (integers before numbers).
    pub(crate) variants: Vec<Variant>,
    /// The `discriminator`'s `propertyName` (under
    /// [`Discriminators::Tagged`](crate::Discriminators::Tagged), when every branch is a `$ref`
    /// with a tag value): the property whose value picks the variant.
    pub(crate) tag: Option<String>,
    pub(crate) annotations: Annotations,
}

/// `enum` / `const`: a closed set of JSON values.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EnumNode {
    /// The allowed values, deduplicated by JSON equality, in a fixed order: strings
    /// alphabetically when every value is a string, otherwise by their JSON text.
    pub(crate) values: Vec<Value>,
    pub(crate) annotations: Annotations,
}

impl EnumNode {
    /// Whether every value is a string.
    pub(crate) fn is_string_enum(&self) -> bool {
        self.values.iter().all(Value::is_string)
    }
}

/// One node of the type graph.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TypeNode {
    /// A reserved id whose node is being built; a finished graph has none.
    Pending,
    /// Any JSON value (`{}`, `true`, a schema with no type information).
    Any,
    /// Only `null`.
    Null,
    Boolean,
    /// An integer of the width, read by the dialect's integer rule (`Numeric`: `1.0` is an
    /// integer).
    Integer(IntWidth, IntegerSemantics),
    /// Always `f64`: bounds say nothing about precision, so a narrower type would lose digits
    /// of valid values.
    Number,
    String {
        format: StringFormat,
        constraints: StringConstraints,
    },
    Array {
        items: TypeId,
        unique: bool,
        constraints: ArrayConstraints,
        /// The schema's `default` (only with
        /// [`CodeGenSettings::schema_defaults`](crate::CodeGenSettings::schema_defaults)): the
        /// default of the array's own type when it is a recursive newtype.
        default: Option<Value>,
    },
    /// An object with no named properties: string keys to `values`.
    Map {
        values: TypeId,
        /// As [`TypeNode::Array`]'s `default`.
        default: Option<Value>,
    },
    /// `null` or the inner type.
    Option(TypeId),
    /// The inner type behind a pointer: placed on back-edges by cycle breaking.
    Box(TypeId),
    Object(ObjectNode),
    Enum(EnumNode),
    Union(UnionNode),
    /// A type of the user's, as a Rust path: a subschema matched by a conversion, a named type
    /// replaced (see [`CodeGenSettings::conversions`](crate::CodeGenSettings::conversions)), or
    /// a subschema's `x-rust-type` (see
    /// [`CodeGenSettings::crates`](crate::CodeGenSettings::crates)).
    External {
        /// The type as written by the user.
        path: String,
        /// The index of the matching conversion in the settings; `None` otherwise.
        conversion: Option<usize>,
        /// The type's generic arguments (an `x-rust-type`'s `parameters`).
        parameters: Vec<TypeId>,
    },
}

impl TypeNode {
    /// Whether this node becomes a named item (struct, enum, union) in the generated code.
    pub(crate) fn is_named(&self) -> bool {
        matches!(
            self,
            TypeNode::Object(_) | TypeNode::Enum(_) | TypeNode::Union(_)
        )
    }

    /// The node's children in a fixed order.
    pub(crate) fn children(&self) -> Vec<TypeId> {
        match self {
            TypeNode::Pending
            | TypeNode::Any
            | TypeNode::Null
            | TypeNode::Boolean
            | TypeNode::Integer(..)
            | TypeNode::Number
            | TypeNode::String { .. }
            | TypeNode::Enum(_) => Vec::new(),
            TypeNode::External { parameters, .. } => parameters.clone(),
            TypeNode::Array { items, .. } => vec![*items],
            TypeNode::Map { values, .. } => vec![*values],
            TypeNode::Option(inner) | TypeNode::Box(inner) => vec![*inner],
            TypeNode::Object(o) => o
                .fields
                .iter()
                .map(|f| f.ty)
                .chain(o.additional)
                .chain(o.rest)
                .collect(),
            TypeNode::Union(u) => u.variants.iter().map(|v| v.ty).collect(),
        }
    }

    /// Mutable references to the node's children, in the order of [`TypeNode::children`].
    pub(crate) fn children_mut(&mut self) -> Vec<&mut TypeId> {
        match self {
            TypeNode::Pending
            | TypeNode::Any
            | TypeNode::Null
            | TypeNode::Boolean
            | TypeNode::Integer(..)
            | TypeNode::Number
            | TypeNode::String { .. }
            | TypeNode::Enum(_) => Vec::new(),
            TypeNode::External { parameters, .. } => parameters.iter_mut().collect(),
            TypeNode::Array { items, .. } => vec![items],
            TypeNode::Map { values, .. } => vec![values],
            TypeNode::Option(inner) | TypeNode::Box(inner) => vec![inner],
            TypeNode::Object(o) => o
                .fields
                .iter_mut()
                .map(|f| &mut f.ty)
                .chain(o.additional.as_mut())
                .chain(o.rest.as_mut())
                .collect(),
            TypeNode::Union(u) => u.variants.iter_mut().map(|v| &mut v.ty).collect(),
        }
    }
}

/// A name a node could take, with where it came from. The naming pass picks the best one per
/// node: lowest [`NameTier`], then lowest origin.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct NameProposal {
    pub(crate) tier: NameTier,
    /// Where the proposal was made: (schema index, JSON Pointer), compared in that order.
    pub(crate) origin: (usize, String),
    /// The unsanitized name text.
    pub(crate) text: String,
    /// The provisional name of the nearest named type the node was reached from (the object
    /// whose property it is, the union it is a variant of), unsanitized: what a name that
    /// collides is qualified with before it is numbered.
    pub(crate) qualifier: Option<String>,
}

/// How strongly a name is wanted (lower wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NameTier {
    /// The root's name from [`CodeGenSettings::root_name`](crate::CodeGenSettings::root_name),
    /// used as written.
    Given,
    /// The key of a `$defs` / `definitions` entry.
    Definition,
    /// The schema's `title` (or the property key, with `ModelNameSource::PropertyKeyFirst`).
    Preferred,
    /// `Root`, for a schema's root without a title: it outranks the key of a property that
    /// refers back to the root (`{"children": {"items": {"$ref": "#"}}}`).
    Root,
    /// The property key (or the `title`, with `ModelNameSource::PropertyKeyFirst`).
    Secondary,
    /// The key of a `$defs` / `definitions` entry whose conjunction is not that definition's own
    /// alone (an `allOf` of a `$ref` and more): it names the type when nothing else does.
    SpareDefinition,
    /// The singular of the `$defs` / `definitions` key of the array the type is the items of.
    SpareItem,
    /// `Unnamed`, for a node with no usable proposal.
    Fallback,
}

impl NameTier {
    /// Whether the name is a `$defs` / `definitions` key as the author wrote it.
    pub(crate) fn is_definition_key(self) -> bool {
        matches!(self, Self::Definition | Self::SpareDefinition)
    }
}

/// Where a schema's roots sit in the graph.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SchemaRoots {
    /// The root schema's type.
    pub(crate) root: TypeId,
    /// Every `$defs` / `definitions` entry of the root, by key (`$defs` first).
    pub(crate) definitions: Vec<(String, TypeId)>,
}

/// What a node's instances must satisfy, for self-validating types
/// ([`CodeGenSettings::self_validating`](crate::CodeGenSettings::self_validating)): the schema
/// locations of its conjunction, each as an absolute URI that input `schema`'s registry resolves.
/// A location another one reaches through `$ref` or `allOf` is left out (validating the first
/// validates it); the type mask is not part of it, since the Rust type already holds only the
/// masked JSON types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ValidationTarget {
    /// The input schema whose registry resolves `uris`.
    pub(crate) schema: usize,
    /// The schema locations, in conjunction order.
    pub(crate) uris: Vec<String>,
    /// Whether the locations are in documents with no URI of their own (the placeholder base),
    /// which only `schema`'s registry knows: such targets are equal only between inputs whose
    /// registries hold the same documents (equal `class`).
    pub(crate) local: bool,
    /// The first input whose registry holds the same documents as `schema`'s (same URIs, kinds,
    /// dialect settings and content).
    pub(crate) class: usize,
}

impl ValidationTarget {
    /// Identity for deduplication: two nodes with equal keys validate the same instances.
    pub(crate) fn key(&self) -> String {
        let scope: String = if self.local {
            format!("{}", self.class)
        } else {
            String::new()
        };
        format!("{scope}|{}", self.uris.join("|"))
    }
}

/// One branch of a union as its variant validates it: the branch's target and the position of
/// the variant that reads it.
#[derive(Debug, Clone)]
pub(crate) struct VariantTarget {
    pub(crate) position: usize,
    pub(crate) target: Option<ValidationTarget>,
    /// Whether the branch is a plain nullable union (see [`TypeGraph::plain_nullables`]): then
    /// `target` is its non-null branch's, and the variant takes `null` without validating.
    pub(crate) nullable: bool,
}

/// The arena of type nodes plus, per node, the names proposed for it.
#[derive(Debug, Clone, Default)]
pub(crate) struct TypeGraph {
    pub(crate) nodes: Vec<TypeNode>,
    pub(crate) proposals: Vec<Vec<NameProposal>>,
    /// Per node, its validation target (with `self_validating`, and for a constrained newtype;
    /// `None` for a node that accepts any value, or whose conjunction includes a schema with no
    /// location).
    pub(crate) targets: Vec<Option<ValidationTarget>>,
    /// Per node, whether it is a constrained newtype (only with `constrained_newtypes`; every
    /// newtype has a target). Boxed, so a node that is not a newtype costs one pointer.
    pub(crate) newtypes: Vec<Option<Box<Newtype>>>,
    /// Per node, the target its schema `default` is checked against (only with
    /// [`CodeGenSettings::schema_defaults`](crate::CodeGenSettings::schema_defaults)).
    pub(crate) default_targets: Vec<Option<ValidationTarget>>,
    /// Per node, whether it is a recursive newtype: an array, map or user's generic type that
    /// reaches itself through no struct, enum or union, so it needs a name of its own
    /// (`pub struct A(pub Vec<A>);`). Set by [`passes::name_container_cycles`].
    pub(crate) recursive_newtypes: Vec<bool>,
    /// Per input schema, the root and its definitions.
    pub(crate) schemas: Vec<SchemaRoots>,
    /// Per `anyOf` / `oneOf` union with a variant target, its branches' targets as the union's
    /// walk built them, each with the position of the variant it reads (recorded before
    /// `dedup`, which may merge a variant with an equivalent type of another location).
    pub(crate) variant_targets: HashMap<TypeId, Vec<VariantTarget>>,
    /// The `Option` nodes of a plain nullable union (`{"anyOf": [X, {"type": "null"}]}` with
    /// nothing else that asserts, and for `oneOf` an `X` that rejects `null`): as a union's
    /// variant, each validates at `X`'s target and accepts `null` without validating (see
    /// [`VariantTarget::nullable`]).
    pub(crate) plain_nullables: HashSet<TypeId>,
    /// The unions on an in-place loop: each reaches itself through its variants' types, so its
    /// generated `Deserialize` guards against reading the same value again inside itself. Set by
    /// [`passes::in_place_loops`].
    pub(crate) in_place_loops: BTreeSet<TypeId>,
}

impl TypeGraph {
    pub(crate) fn node(&self, id: TypeId) -> &TypeNode {
        &self.nodes[id.index()]
    }

    /// Adds `node` and returns its id.
    pub(crate) fn push(&mut self, node: TypeNode) -> TypeId {
        let id: TypeId = TypeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes"));
        self.nodes.push(node);
        self.proposals.push(Vec::new());
        self.targets.push(None);
        self.newtypes.push(None);
        self.default_targets.push(None);
        self.recursive_newtypes.push(false);
        id
    }

    /// Whether `id` becomes a named item (struct, enum, newtype) in the generated code.
    pub(crate) fn is_named(&self, id: TypeId) -> bool {
        self.node(id).is_named()
            || self.newtypes[id.index()].is_some()
            || self.recursive_newtypes[id.index()]
    }

    /// `id` with every [`TypeNode::Option`] and [`TypeNode::Box`] around it removed.
    pub(crate) fn peel(&self, mut id: TypeId) -> TypeId {
        while let TypeNode::Option(inner) | TypeNode::Box(inner) = self.node(id) {
            id = *inner;
        }
        id
    }
}

/// The JSON types a node of each scalar kind holds, for ordering union variants.
pub(crate) fn scalar_json_type(node: &TypeNode) -> Option<JsonType> {
    match node {
        TypeNode::Null => Some(JsonType::Null),
        TypeNode::Boolean => Some(JsonType::Boolean),
        TypeNode::Integer(..) => Some(JsonType::Integer),
        TypeNode::Number => Some(JsonType::Number),
        TypeNode::String { .. } => Some(JsonType::String),
        TypeNode::Array { .. } => Some(JsonType::Array),
        TypeNode::Map { .. } | TypeNode::Object(_) => Some(JsonType::Object),
        TypeNode::Pending
        | TypeNode::Any
        | TypeNode::Option(_)
        | TypeNode::Box(_)
        | TypeNode::Enum(_)
        | TypeNode::Union(_)
        | TypeNode::External { .. } => None,
    }
}
