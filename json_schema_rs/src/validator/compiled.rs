//! The compiled form of a schema: an arena of [`Node`]s linked by [`NodeId`], built once from a
//! [`Registry`] so validation never re-reads the schema model.
//!
//! Each node holds the keywords of one schema object as a closed enum ([`Keyword`]), ordered so
//! the cheap assertions run before the applicators and `unevaluated*` runs last. Every `$ref` is
//! resolved to a [`NodeId`] at compile time; a schema reached twice (two `$ref`s to one
//! definition, a recursive schema) is compiled once. Regular expressions are compiled once per
//! distinct pattern.

use super::content::{Content, ContentCodecs, Decoder, MediaTypeCheck};
use super::ecma_regex;
use super::eval::DEPTH_LIMIT;
use super::format::Format;
use super::instance::{Instance, InstanceObject, InstanceRef};
#[cfg(feature = "linear-regex")]
use super::linear_regex;
use super::member_summary::{MemberSummaries, MemberSummary};
use super::mutate::{CoerceTypes, Mutations, RemoveAdditional};
use super::name_index::{NameIndex, PropertyTable};
use super::recursion;
#[cfg(feature = "linear-regex")]
use super::simple_pattern::SimplePattern;
use crate::error_list::ErrorList;
use crate::json_pointer::JsonPointer;
use crate::json_schema::draft3;
use crate::json_schema::{
    ContentMode, Dialect, ExclusiveBounds, FormatMode, IntegerSemantics, JsonSchema, JsonType,
    Keyword as DialectKeyword, RefSiblings, Registry, Schema, SchemaRef, Scope, SpecVersion,
    TypeSet, UnknownFormats, ValueShape, VocabularyKind, boolean_bounds, checked_shape,
    takes_boolean_schemas, vocabulary_read,
};
use crate::number;
use crate::shown::escaped;
use serde::Deserialize;
use serde_json::{Map, Number, Value};
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

/// A problem that keeps a schema from compiling, with its location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    /// A `pattern` or `patternProperties` key that is not a valid ECMA-262 regular expression,
    /// or that the chosen regular expression engine cannot run (a backreference or lookaround
    /// under the linear engine, or a pattern over its size limit).
    InvalidPattern {
        /// JSON Pointer to the pattern within its document: the `pattern` keyword
        /// (`/properties/a/pattern`), or the `patternProperties` key (`/patternProperties/(`).
        location: String,
        /// The pattern as written.
        pattern: String,
        /// Why the regular expression engine refused it.
        reason: String,
    },
    /// A keyword the model keeps raw whose value has the wrong shape (`"minContains": "x"`).
    InvalidKeywordValue {
        /// JSON Pointer to the schema object holding the keyword, within its document.
        location: String,
        /// The keyword.
        keyword: String,
        /// The shape the keyword needs.
        expected: &'static str,
    },
    /// An asserted `format` naming a format the draft does not define and no user format,
    /// where unknown formats are rejected: under the `format-assertion` vocabulary, which
    /// requires it, or with `UnknownFormats::Reject`.
    UnknownFormat {
        /// JSON Pointer to the schema object holding the format, within its document.
        location: String,
        /// The format name.
        format: String,
    },
    /// A custom keyword's factory (see [`CompiledSchemaBuilder::keyword`]) refused the
    /// keyword's value.
    InvalidCustomKeyword {
        /// JSON Pointer to the schema object holding the keyword, within its document.
        location: String,
        /// The keyword.
        keyword: String,
        /// Why the factory refused it.
        reason: String,
    },
    /// A custom keyword registered under the name of a keyword some JSON Schema draft defines:
    /// the standard keyword always wins, so the custom one could never run.
    StandardKeywordName {
        /// The keyword.
        keyword: String,
    },
    /// A `$ref` the registry does not know: the schema was not part of the registry it was
    /// compiled from.
    UnknownRef {
        /// JSON Pointer to the schema object holding the reference, within its document.
        location: String,
        /// The reference as written.
        ref_str: String,
    },
}

/// Every problem found while compiling a schema (see [`CompiledSchema::new`]).
pub type CompileErrors = ErrorList<CompileError>;

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = |location: &str| -> String {
            if location.is_empty() {
                "root".to_string()
            } else {
                escaped(location).into_owned()
            }
        };
        match self {
            CompileError::InvalidPattern {
                location,
                pattern,
                reason,
            } => write!(
                f,
                "{}: invalid regular expression \"{}\": {}",
                at(location),
                escaped(pattern),
                escaped(reason)
            ),
            CompileError::InvalidKeywordValue {
                location,
                keyword,
                expected,
            } => write!(
                f,
                "{}: the value of \"{keyword}\" must be {expected}",
                at(location)
            ),
            CompileError::UnknownFormat { location, format } => {
                write!(f, "{}: unknown format \"{format}\"", at(location))
            }
            CompileError::InvalidCustomKeyword {
                location,
                keyword,
                reason,
            } => write!(f, "{}: invalid \"{keyword}\": {reason}", at(location)),
            CompileError::StandardKeywordName { keyword } => write!(
                f,
                "custom keyword \"{keyword}\" is a standard JSON Schema keyword"
            ),
            CompileError::UnknownRef { location, ref_str } => write!(
                f,
                "{}: $ref \"{ref_str}\" is not in the schema's registry",
                at(location)
            ),
        }
    }
}

impl std::error::Error for CompileError {}

/// The index of a [`Node`] in a [`CompiledSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct NodeId(u32);

impl NodeId {
    pub(crate) const fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) fn from_index(index: usize) -> NodeId {
        NodeId(u32::try_from(index).unwrap_or(u32::MAX))
    }
}

/// The index of an interned regular expression in a [`CompiledSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RegexId(u32);

/// The index of an interned `enum` list in a [`CompiledSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EnumId(u32);

/// The index of a `properties` list in a [`CompiledSchema`], shared by the node's
/// `additionalProperties`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PropertiesId(u32);

impl PropertiesId {
    /// Its position in [`CompiledSchema::properties`].
    pub(crate) fn position(self) -> u32 {
        self.0
    }
}

/// The index of a user-defined format in a [`CompiledSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UserFormatId(u32);

/// The index of a compiled custom keyword in a [`CompiledSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CustomKeywordId(u32);

macro_rules! keywords {
    ($($keyword:ident => $name:literal,)*) => {
        /// A keyword's name, for the keyword locations of errors (one byte, so the evaluator's
        /// location frames and packed errors stay small).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Kw {
            $($keyword,)*
        }

        impl Kw {
            /// Every keyword, at the index `as u8` gives.
            pub(crate) const ALL: &'static [Kw] = &[$(Kw::$keyword,)*];

            /// The keyword as written in a schema.
            pub(crate) const fn as_str(self) -> &'static str {
                match self {
                    $(Kw::$keyword => $name,)*
                }
            }
        }
    };
}

keywords! {
    Type => "type",
    Const => "const",
    Enum => "enum",
    Minimum => "minimum",
    Maximum => "maximum",
    ExclusiveMinimum => "exclusiveMinimum",
    ExclusiveMaximum => "exclusiveMaximum",
    MultipleOf => "multipleOf",
    MinLength => "minLength",
    MaxLength => "maxLength",
    Pattern => "pattern",
    Format => "format",
    ContentEncoding => "contentEncoding",
    ContentMediaType => "contentMediaType",
    MinItems => "minItems",
    MaxItems => "maxItems",
    UniqueItems => "uniqueItems",
    Required => "required",
    MinProperties => "minProperties",
    MaxProperties => "maxProperties",
    DependentRequired => "dependentRequired",
    Dependencies => "dependencies",
    DependentSchemas => "dependentSchemas",
    Properties => "properties",
    PatternProperties => "patternProperties",
    AdditionalProperties => "additionalProperties",
    PropertyNames => "propertyNames",
    UnevaluatedProperties => "unevaluatedProperties",
    Items => "items",
    PrefixItems => "prefixItems",
    AdditionalItems => "additionalItems",
    Contains => "contains",
    MinContains => "minContains",
    MaxContains => "maxContains",
    UnevaluatedItems => "unevaluatedItems",
    AllOf => "allOf",
    AnyOf => "anyOf",
    OneOf => "oneOf",
    Not => "not",
    If => "if",
    Then => "then",
    Else => "else",
    Ref => "$ref",
    DynamicRef => "$dynamicRef",
    RecursiveRef => "$recursiveRef",
    Requires => "requires",
    MinimumCanEqual => "minimumCanEqual",
    MaximumCanEqual => "maximumCanEqual",
    MaxDecimal => "maxDecimal",
}

/// A user-defined format check: answers whether an instance is a member of the format.
#[derive(Clone)]
pub(crate) enum FormatCheck {
    /// Checks strings; other instances pass ([`CompiledSchemaBuilder::format`]).
    String(Arc<dyn Fn(&str) -> bool + Send + Sync>),
    /// Checks every instance ([`CompiledSchemaBuilder::value_format`]).
    Value(Arc<dyn Fn(&Value) -> bool + Send + Sync>),
}

/// A format the user registered with [`CompiledSchemaBuilder::format`].
#[derive(Clone)]
pub(crate) struct UserFormat {
    pub(crate) name: Box<str>,
    pub(crate) check: FormatCheck,
}

impl UserFormat {
    /// Whether `instance` is a member of the format: a string check passes every other type.
    #[inline(never)]
    pub(crate) fn check<I: Instance>(&self, instance: &I) -> bool {
        match &self.check {
            FormatCheck::String(check) => match instance.view() {
                InstanceRef::String(s) => check(s),
                _ => true,
            },
            FormatCheck::Value(check) => check(&instance.to_value()),
        }
    }
}

impl fmt::Debug for UserFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserFormat")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A keyword the user defines (see [`CompiledSchemaBuilder::keyword`]), built once per schema
/// object that has it, from the keyword's value, and asked about each instance that object
/// applies to.
///
/// A custom keyword is an assertion on the instance alone: it applies no subschema and
/// produces no annotation.
pub trait CustomKeyword: Send + Sync {
    /// Checks `instance`: `Err` carries the message of the
    /// [`ValidationErrorKind::Custom`](super::ValidationErrorKind::Custom) error.
    ///
    /// # Errors
    ///
    /// Returns the error message when `instance` does not satisfy the keyword.
    fn validate(&self, instance: &Value) -> Result<(), String>;

    /// Whether `instance` satisfies the keyword. [`CompiledSchema::is_valid`] and the branches
    /// of `anyOf`, `oneOf`, `not`, `if` and `contains` call this rather than
    /// [`validate`](Self::validate); override it when the message costs something to build.
    fn is_valid(&self, instance: &Value) -> bool {
        self.validate(instance).is_ok()
    }
}

/// Builds a [`CustomKeyword`] from the keyword's value, or says why the value is invalid.
type KeywordFactory = Arc<dyn Fn(&Value) -> Result<Box<dyn CustomKeyword>, String> + Send + Sync>;

/// A keyword the user registered with [`CompiledSchemaBuilder::keyword`].
#[derive(Clone)]
struct CustomKeywordDefinition {
    name: Box<str>,
    factory: KeywordFactory,
}

impl fmt::Debug for CustomKeywordDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomKeywordDefinition")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A custom keyword compiled for one schema object.
pub(crate) struct CompiledCustomKeyword {
    pub(crate) name: Box<str>,
    /// The keyword's value: two schema objects with the same name and value validate alike.
    pub(crate) value: Value,
    pub(crate) keyword: Box<dyn CustomKeyword>,
}

impl fmt::Debug for CompiledCustomKeyword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledCustomKeyword")
            .field("name", &self.name)
            .field("value", &self.value)
            .finish_non_exhaustive()
    }
}

/// The engine that runs `pattern` and `patternProperties` (see
/// [`CompiledSchemaBuilder::regex_engine`]). Needs the `linear-regex` feature.
#[cfg(feature = "linear-regex")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RegexEngine {
    /// ECMA-262 regular expressions, as the specification requires: every pattern a schema may
    /// hold compiles. A backtracking engine, so a crafted pattern can take time exponential in
    /// the length of the string it matches. A pattern with a loop inside a loop runs on a
    /// backend whose memory grows with the string; a match estimated over 64 MiB is not run,
    /// and validation fails with [`ValidationErrorKind::PatternMemoryLimitExceeded`].
    ///
    /// [`ValidationErrorKind::PatternMemoryLimitExceeded`]: crate::ValidationErrorKind::PatternMemoryLimitExceeded
    #[default]
    Ecma,
    /// A linear-time engine (the `regex` crate): matching takes time linear in the length of
    /// the string whatever the pattern, so an untrusted schema cannot stall validation with a
    /// pathological pattern. It matches what ECMA-262 matches, but refuses the patterns it
    /// cannot run in linear time, those with a backreference (`\1`, `\k<name>`) or lookaround
    /// (`(?=`, `(?!`, `(?<=`, `(?<!`), with [`CompileError::InvalidPattern`]. Memory is bounded
    /// too: a pattern that would compile to more than the size limit (10 MiB by default) is
    /// refused the same way (see [`CompiledSchemaBuilder::regex_size_limit`]), and matching uses a
    /// bounded cache.
    Linear,
}

/// A compiled regular expression, in the engine it was compiled for.
#[derive(Debug)]
pub(crate) enum Matcher {
    /// The ECMA-262 engine, which tries the regular-subset automaton first.
    Ecma(ecma_regex::EcmaRegex),
    /// The linear engine, with the regular-subset automaton, which answers first when the
    /// pattern is in its subset (its verdicts are exact and it allocates nothing).
    #[cfg(feature = "linear-regex")]
    Linear {
        simple: Option<SimplePattern>,
        regex: regex::Regex,
    },
}

/// A compiled regular expression and its source.
#[derive(Debug)]
pub(crate) struct Pattern {
    /// The pattern as written. Shared, so each `PatternMismatch` error holds a handle to it
    /// instead of a copy.
    pub(crate) source: Arc<str>,
    pub(crate) regex: Matcher,
}

impl PartialEq for Pattern {
    /// Two patterns compiled from the same source (under the same dialect, which a
    /// [`CompiledSchema::same_validation`] comparison holds equal) match the same strings.
    fn eq(&self, other: &Pattern) -> bool {
        self.source == other.source
    }
}

impl Pattern {
    /// Whether the pattern matches somewhere in `text` (ECMA-262 search semantics); `None` when
    /// matching `text` would exceed the ECMA engine's memory limit for a pattern with a loop
    /// inside a loop (see [`ecma_regex::EcmaRegex`]), so no engine runs it.
    pub(crate) fn is_match(&self, text: &str) -> Option<bool> {
        match &self.regex {
            Matcher::Ecma(regex) => regex.is_match(text),
            #[cfg(feature = "linear-regex")]
            Matcher::Linear {
                simple: Some(simple),
                ..
            } => Some(simple.is_match(text)),
            #[cfg(feature = "linear-regex")]
            Matcher::Linear { regex, .. } => Some(regex.is_match(text)),
        }
    }

    /// Whether an automaton of our own decides the pattern: one table lookup per byte, so a
    /// short string takes little time whatever the pattern.
    fn is_simple(&self) -> bool {
        match &self.regex {
            Matcher::Ecma(regex) => regex.is_simple(),
            #[cfg(feature = "linear-regex")]
            Matcher::Linear { simple, .. } => simple.is_some(),
        }
    }

    /// Whether [`Pattern::is_match`] may return `None`.
    pub(crate) fn may_exceed_limit(&self) -> bool {
        match &self.regex {
            Matcher::Ecma(regex) => regex.may_exceed_limit(),
            #[cfg(feature = "linear-regex")]
            Matcher::Linear { .. } => false,
        }
    }
}

/// One schema object: its keywords and the resource it sits in.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about a node, not states"
)]
pub(crate) struct Node {
    pub(crate) keywords: Box<[Keyword]>,
    /// The schema resource the keywords are evaluated in (its dynamic scope entry).
    pub(crate) scope: Scope,
    /// Whether the node has `unevaluatedProperties` / `unevaluatedItems`, so its keywords'
    /// annotations must be collected.
    pub(crate) has_unevaluated: bool,
    /// How many levels of the depth limit a leaf check of the node takes: 1 for a
    /// [`Node::is_leaf`]; one more than its items' or target's for an array leaf, whose keywords
    /// are leaf keywords, `minItems`, `maxItems` and an `items` whose schema is a leaf, and for a
    /// reference leaf, whose keywords are leaf keywords and a `$ref` to a leaf; 2 for a union
    /// leaf, whose keywords are leaf keywords and an `anyOf` / `oneOf` that pins the instance to
    /// strings, or a lone one that amounts to a `type` (at most [`MOST_LEAF_LEVELS`]); 0
    /// otherwise. Callers that decide a child before evaluating it take all of these, where the
    /// last level stays below the limit. [`CompiledSchema::eval`] takes only a plain leaf: there
    /// `items` may have to annotate the items it evaluated, and a reference may close a loop.
    pub(crate) leaf_levels: u8,
    /// The node's `type`, when that is its only keyword, or its only keyword is a union that
    /// amounts to one (see [`union_of_types`]) or a reference to such a node: a caller deciding
    /// the node as a leaf tests it in place, without a call or a walk over the keywords.
    pub(crate) only_type: Option<(TypeSet, IntegerSemantics)>,
    /// Whether the node has [`Node::only_type`] through a union an object or an array can pass,
    /// whose chosen branch a generated type may want recorded, which a leaf check does not.
    pub(crate) chooses: bool,
    /// Whether deciding the node takes a time that only the schema bounds, on any string and array
    /// of bounded length: a leaf check that reads a text once at most, and an array's items
    /// only for their `type` (see [`mark_bounded`]).
    pub(crate) bounded: bool,
    /// Whether its verdict on a member or item is worth remembering: evaluation can come back to
    /// the node at one location once per way through a recursive schema (see
    /// [`recursion`]).
    pub(crate) remembers: bool,
    /// The position of its table among those of the [`plan`](super::plan), or [`NO_TABLE`]. Kept
    /// here as the evaluator has the node at hand where it asks, and it takes only padding.
    pub(crate) table: u32,
}

/// [`Node::table`] of a node without one.
pub(crate) const NO_TABLE: u32 = u32::MAX;

impl Node {
    /// Whether every keyword is an assertion on the instance alone (see [`Keyword::is_leaf`]):
    /// the node applies no subschema, so it is decided without the evaluator's bookkeeping. A
    /// node with a `pattern` that may exceed the memory limit (see [`Pattern::is_match`]) is
    /// not a leaf.
    #[inline]
    pub(crate) fn is_leaf(&self) -> bool {
        self.leaf_levels == 1
    }
}

/// Whether `types` is checked without reading a number's digits, of which `arbitrary-precision`
/// keeps as many as were written.
fn is_constant_time(types: TypeSet) -> bool {
    !cfg!(feature = "arbitrary-precision")
        || types.contains(JsonType::Number)
        || !types.contains(JsonType::Integer)
}

/// Marks each node that is decided in bounded time (see [`Node::bounded`]).
fn mark_bounded(nodes: &mut [Node], enums: &[EnumList], patterns: &[Pattern]) {
    let own: Vec<bool> = nodes
        .iter()
        .map(|node| {
            node.leaf_levels != 0
                && node.keywords.iter().all(|keyword| match keyword {
                    Keyword::False
                    | Keyword::MinLength(_)
                    | Keyword::MaxLength(_)
                    | Keyword::MinItems(_)
                    | Keyword::MaxItems(_)
                    // Decided below: the target of a reference leaf has no reference.
                    | Keyword::Ref { .. } => true,
                    Keyword::Type { types, .. } => is_constant_time(*types),
                    // One that amounts to a `type`; the others compare strings.
                    Keyword::AnyOf(_) | Keyword::OneOf(_) => node
                        .only_type
                        .is_some_and(|(types, _)| is_constant_time(types)),
                    Keyword::Items { node: items, .. } => nodes[items.index()]
                        .only_type
                        .is_some_and(|(types, _)| is_constant_time(types)),
                    // A list with other values may read the whole instance, as `const` may.
                    Keyword::Enum(id) => enums[id.0 as usize].only_strings,
                    Keyword::Const(expected) => expected.value.is_string(),
                    Keyword::Pattern(id) => patterns[id.0 as usize].is_simple(),
                    Keyword::Minimum(_)
                    | Keyword::Maximum(_)
                    | Keyword::ExclusiveMinimum(_)
                    | Keyword::ExclusiveMaximum(_)
                    | Keyword::MultipleOf(_) => !cfg!(feature = "arbitrary-precision"),
                    _ => false,
                })
        })
        .collect();
    for (index, node) in nodes.iter_mut().enumerate() {
        node.bounded = own[index]
            && node.keywords.iter().all(|keyword| match keyword {
                Keyword::Ref { target, .. } => own[target.index()],
                _ => true,
            });
    }
}

/// A numeric keyword under the name drafts 0 to 2 have for it: an exclusive bound
/// (`minimumCanEqual`, `maximumCanEqual`) or a multiple (`maxDecimal`).
#[derive(Debug, PartialEq)]
pub(crate) struct Renamed {
    pub(crate) check: Keyword,
    pub(crate) name: Kw,
}

/// What an object must satisfy when it has a member, by the `requires` of drafts 0 to 2
/// (draft-02 §5.6) in the member's schema.
#[derive(Debug, PartialEq)]
pub(crate) struct Requires {
    pub(crate) member: RequiringMember,
    /// What leads from the member's schema to the one with the `requires`, shared by the members
    /// it is the same for.
    pub(crate) path: Arc<[StandsFor]>,
    pub(crate) asks: Asked,
}

impl Requires {
    /// How many levels of the depth limit it takes before what it asks is looked at: one for each
    /// step on the way, as for the member's own value, and two for what a schema takes of the
    /// stack before it is entered.
    pub(crate) fn levels(&self) -> usize {
        self.path.len()
            + match self.asks {
                Asked::Property(_) => 0,
                Asked::Schema { .. } => 2,
            }
    }
}

/// A step from a member's schema to another that speaks for it in drafts 0 to 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StandsFor {
    /// To the schema its `$ref` names.
    Ref,
    /// To the schema at this index of its `extends`, whose attributes it inherits (draft-02
    /// §5.25).
    Base(u32),
}

/// The member whose presence makes a `requires` apply.
#[derive(Debug, PartialEq)]
pub(crate) enum RequiringMember {
    /// The one `properties` names.
    Named(Box<str>),
    /// Any that is not one of these: the `requires` is in `additionalProperties`.
    Additional(KnownProperties),
}

/// The value of a `requires`.
#[derive(Debug, PartialEq)]
pub(crate) enum Asked {
    /// A property the object must have.
    Property(Box<str>),
    /// A schema the object must match.
    Schema { node: NodeId, looping: Looping },
}

/// Whether the schema of a `requires` leads back to itself on the same object through a
/// `requires`, and what that means (see [`recursion::mark_requires_loops`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Looping {
    /// It does not.
    No,
    /// It does, and holds while it is being checked.
    Holds,
    /// It does, through a keyword that can fail because it holds.
    Undecided,
}

/// How a property or item applicator sees an object's members: the names `properties` lists
/// and the patterns `patternProperties` lists, which `additionalProperties` skips.
#[derive(Debug, PartialEq)]
pub(crate) struct KnownProperties {
    /// The node's `properties` list (sorted by name), when it has one.
    pub(crate) names: Option<PropertiesId>,
    pub(crate) patterns: Box<[RegexId]>,
}

/// A `dependentRequired` entry: a property and the names it requires when present.
pub(crate) type Dependency = (Box<str>, Box<[Box<str>]>);

/// The names `required` lists.
#[derive(Debug, PartialEq)]
pub(crate) struct Required {
    /// In schema order, duplicates kept: one error per name, in that order.
    pub(crate) names: Box<[Box<str>]>,
    /// Sorted and deduplicated, to check against an object's sorted keys in one pass.
    pub(crate) sorted: Box<[Box<str>]>,
    /// Whether the node's [`Keyword::Properties`] or [`Keyword::ClosedProperties`] comes next,
    /// lists every name and at most [`WALK_LIMIT`] in all, so its walk over the members counts
    /// the required ones (see [`CompiledSchema::required_in_walk`]).
    pub(crate) in_walk: bool,
}

/// A `$dynamicRef` whose initial target declares the matching `$dynamicAnchor`.
#[derive(Debug, PartialEq)]
pub(crate) struct DynamicRef {
    pub(crate) fallback: NodeId,
    pub(crate) anchor: Box<str>,
    pub(crate) ref_str: Box<str>,
}

/// Item schemas by position, then one for every later item.
#[derive(Debug, PartialEq)]
pub(crate) struct PrefixItems {
    pub(crate) prefix: Box<[NodeId]>,
    pub(crate) rest: Option<NodeId>,
    /// How the prefix and the rest are spelled: `prefixItems` / `items` (2020-12), or `items` /
    /// `additionalItems` (earlier drafts).
    pub(crate) prefix_keyword: Kw,
    pub(crate) rest_keyword: Kw,
}

/// `contains` with its bounds.
#[derive(Debug, PartialEq)]
pub(crate) struct Contains {
    pub(crate) node: NodeId,
    pub(crate) min: u64,
    pub(crate) max: Option<u64>,
    /// Whether matched items count as evaluated for `unevaluatedItems` (2020-12).
    pub(crate) annotates: bool,
    /// The keyword too few matches fail: `minContains` when the schema has it, else `contains`.
    pub(crate) min_keyword: Kw,
}

/// An `anyOf` / `oneOf`: its branches, and the property that tells them apart when there is one.
#[derive(Debug, PartialEq)]
pub(crate) struct Union {
    pub(crate) nodes: Box<[NodeId]>,
    pub(crate) discriminator: Option<Discriminator>,
}

/// A property every branch of a union that can accept an object pins to its own strings
/// (`const`, or an `enum` of strings), with no string shared by two branches. An object whose
/// value there is one of those strings can pass only the branch that pins it: every other branch
/// fails its `properties` or its `type` (a `{"type": "null"}` branch of a nullable union).
///
/// Without a property, every branch pins the instance itself to its own strings (a union of
/// `{"enum": ["always"]}`, `{"enum": ["avoid"]}`): a string instance can pass only the branch
/// that lists it, and any other instance passes none.
#[derive(Debug, PartialEq)]
pub(crate) struct Discriminator {
    /// The property that holds the tag; `None` when the tag is the instance itself.
    pub(crate) property: Option<Box<str>>,
    /// Each pinned string and its branch, sorted by string.
    pub(crate) values: Box<[(Box<str>, u32)]>,
}

impl Union {
    fn boxed(nodes: Box<[NodeId]>) -> Box<Union> {
        Box::new(Union {
            nodes,
            discriminator: None,
        })
    }
}

impl Discriminator {
    /// The branch `instance` can pass, by its value of the discriminator's property, or by its
    /// own value when the discriminator has no property.
    pub(crate) fn pick<I: Instance>(&self, instance: &I) -> Pick {
        let value: &str = match (&self.property, instance.view()) {
            (Some(property), InstanceRef::Object(object)) => {
                match object.get(property).map(Instance::view) {
                    Some(InstanceRef::String(value)) => value,
                    _ => return Pick::Undecided,
                }
            }
            (Some(_), _) => return Pick::Undecided,
            (None, InstanceRef::String(value)) => value,
            (None, _) => return Pick::NoBranch,
        };
        match self
            .values
            .binary_search_by(|(pinned, _)| (**pinned).cmp(value))
        {
            Ok(at) => Pick::Branch(self.values[at].1 as usize),
            Err(_) => Pick::NoBranch,
        }
    }
}

/// What a union's [`Discriminator`] says about an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    /// Only this branch can pass.
    Branch(usize),
    /// No branch can pass: the value is a string no branch pins, or the instance itself is the
    /// tag and is not a string.
    NoBranch,
    /// Every branch can: the instance is not an object, or the property is absent or not a
    /// string.
    Undecided,
}

/// The most values of other kinds than strings an `enum` list compares one by one instead of
/// indexing: a scan over a few values is cheaper than hashing the instance.
const LINEAR_ENUM_VALUES: usize = 8;

/// An `enum` list, with an index of its strings and one of its other values: an instance is
/// decided by one lookup.
#[derive(Debug, PartialEq)]
pub(crate) struct EnumList {
    /// The values as the schema wrote them, for error messages and comparisons.
    pub(crate) values: Box<[Value]>,
    /// An index of the values' strings, each at its value's position, when the list has at least
    /// two strings: one is compared directly, and an index for it would only cost an allocation
    /// at compile time.
    strings: Option<NameIndex>,
    /// The [`number::json_hash`] of each value that is not a string, with its position, sorted,
    /// when the list has more than [`LINEAR_ENUM_VALUES`] of them (empty otherwise): equal values
    /// hash alike (`1` and `1.0`, objects in any key order), so an instance is compared only with
    /// the values that share its hash.
    others: Box<[(u64, u32)]>,
    /// Whether every value is a string, so no other instance can match.
    only_strings: bool,
}

/// The hash [`EnumList`] indexes a value by. The values are the schema's, and an instance only
/// looks one up: a collision costs a comparison, never a wrong verdict, so the multiplicative
/// [`IntHasher`] serves.
fn enum_hash<I: Instance>(value: &I) -> u64 {
    let mut hasher: IntHasher = IntHasher::default();
    number::json_hash(value, &mut hasher);
    hasher.finish()
}

impl EnumList {
    fn new(values: Box<[Value]>) -> EnumList {
        let string_count: usize = values.iter().filter(|value| value.is_string()).count();
        // Positions are `u32`: a longer list (it could not fit in memory) is scanned.
        let indexable: bool = u32::try_from(values.len()).is_ok();
        let others: Box<[(u64, u32)]> =
            if indexable && values.len() - string_count > LINEAR_ENUM_VALUES {
                let mut others: Vec<(u64, u32)> = values
                    .iter()
                    .zip(0_u32..)
                    .filter(|(value, _)| !value.is_string())
                    .map(|(value, position)| (enum_hash(value), position))
                    .collect();
                others.sort_unstable();
                others.into_boxed_slice()
            } else {
                Box::new([])
            };
        EnumList {
            strings: (string_count > 1).then(|| NameIndex::new(values.iter().map(Value::as_str))),
            others,
            only_strings: string_count == values.len(),
            values,
        }
    }

    /// Whether `instance` equals one of the values (by JSON equality).
    #[inline]
    pub(crate) fn contains<I: Instance>(&self, instance: &I) -> bool {
        match instance.view() {
            InstanceRef::String(string) => self.contains_string(string),
            _ => !self.only_strings && self.contains_other(instance),
        }
    }

    /// The kinds of the values: a bit for each position in the order null, boolean, number, string,
    /// array, object.
    pub(crate) fn kinds(&self) -> u8 {
        self.values.iter().fold(0, |kinds, value| {
            kinds
                | match value {
                    Value::Null => 1,
                    Value::Bool(_) => 1 << 1,
                    Value::Number(_) => 1 << 2,
                    Value::String(_) => 1 << 3,
                    Value::Array(_) => 1 << 4,
                    Value::Object(_) => 1 << 5,
                }
        })
    }

    /// Whether `string` is one of the values.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "as `NameIndex::find`")]
    pub(crate) fn contains_string(&self, string: &str) -> bool {
        match &self.strings {
            Some(index) => index
                .find(string, |position| {
                    self.values[position].as_str().unwrap_or_default()
                })
                .is_some(),
            None => self
                .values
                .iter()
                .any(|value| value.as_str() == Some(string)),
        }
    }

    /// [`EnumList::contains`] for an instance that is not a string: a scan, or a lookup in
    /// `others`. Out of line, so `contains` stays small where the evaluator inlines it.
    #[inline(never)]
    fn contains_other<I: Instance>(&self, instance: &I) -> bool {
        if self.others.is_empty() {
            return self
                .values
                .iter()
                .any(|value| number::json_equal(value, instance));
        }
        let hash: u64 = enum_hash(instance);
        let start: usize = self.others.partition_point(|(other, _)| *other < hash);
        self.others[start..]
            .iter()
            .take_while(|(other, _)| *other == hash)
            .any(|(_, position)| number::json_equal(&self.values[*position as usize], instance))
    }
}

/// A `const` value and, once an error needs it, the value serialized for error messages.
#[derive(Debug)]
pub(crate) struct ConstValue {
    pub(crate) value: Value,
    /// Serialized at the first error that needs it (a failing combinator's causes can report
    /// one `const` many times), then shared by every `NotConst` error against it.
    display: OnceLock<Arc<str>>,
}

impl ConstValue {
    pub(crate) fn new(value: Value) -> ConstValue {
        ConstValue {
            value,
            display: OnceLock::new(),
        }
    }

    /// The value serialized for error messages. Shared, so each `NotConst` error holds a
    /// handle to it instead of serializing the value again.
    pub(crate) fn display(&self) -> &Arc<str> {
        self.display.get_or_init(|| {
            Arc::from(serde_json::to_string(&self.value).unwrap_or_else(|_| "?".to_string()))
        })
    }
}

impl PartialEq for ConstValue {
    /// Two `const` keywords with the same value validate alike, whether or not either has
    /// been serialized yet.
    fn eq(&self, other: &ConstValue) -> bool {
        self.value == other.value
    }
}

/// One keyword, compiled. Rare or large payloads are boxed (or kept in a side table of the
/// [`CompiledSchema`]), so the common keywords stay small.
#[derive(Debug, PartialEq)]
pub(crate) enum Keyword {
    /// The boolean schema `false`.
    False,
    Type {
        types: TypeSet,
        integer_semantics: IntegerSemantics,
    },
    Const(Box<ConstValue>),
    Enum(EnumId),
    Minimum(Number),
    Maximum(Number),
    ExclusiveMinimum(Number),
    ExclusiveMaximum(Number),
    MultipleOf(Number),
    MinLength(u64),
    MaxLength(u64),
    Pattern(RegexId),
    Format(Format),
    /// A format the user registered.
    UserFormat(UserFormatId),
    /// `contentEncoding` / `contentMediaType`, where the dialect asserts them.
    Content(Box<Content>),
    MinItems(u64),
    MaxItems(u64),
    UniqueItems,
    Required(Arc<Required>),
    MinProperties(u64),
    MaxProperties(u64),
    /// `dependentRequired` and the array form of `dependencies` (`keyword` says which):
    /// (property, names it requires).
    DependentRequired {
        dependencies: Box<[Dependency]>,
        keyword: Kw,
    },
    /// `additionalProperties: false`: every member outside `known` is an error of its own.
    NoAdditionalProperties(Box<KnownProperties>),
    /// `$ref` (or a `$dynamicRef` / `$recursiveRef` that resolves statically, `keyword` says
    /// which): evaluated in place, with the in-place loop guard.
    Ref {
        target: NodeId,
        keyword: Kw,
        ref_str: Box<str>,
    },
    /// `$dynamicRef` whose initial target declares the matching `$dynamicAnchor`: the outermost
    /// resource in the dynamic scope that declares `anchor` wins, else `fallback`.
    DynamicRef(Box<DynamicRef>),
    /// `$recursiveRef` whose initial target has `$recursiveAnchor: true`: the outermost resource
    /// in the dynamic scope whose root has it wins, else `fallback`.
    RecursiveRef {
        fallback: NodeId,
        ref_str: Box<str>,
    },
    /// The `properties` list, sorted by name.
    Properties(PropertiesId),
    /// `properties` with `additionalProperties: false` and no `patternProperties`: the list's
    /// names are the only members allowed, so one lookup per member decides both keywords.
    ClosedProperties(PropertiesId),
    PatternProperties(Box<[(RegexId, NodeId)]>),
    AdditionalProperties {
        node: NodeId,
        known: Box<KnownProperties>,
    },
    PropertyNames(NodeId),
    /// `dependentSchemas` and the schema form of `dependencies` (`keyword` says which).
    DependentSchemas {
        dependencies: Box<[(Box<str>, NodeId)]>,
        keyword: Kw,
    },
    /// One schema for every item: single-schema `items` (every draft), 2020-12 `items`
    /// without `prefixItems`, or `additionalItems` after an empty tuple (`keyword` says which).
    Items {
        node: NodeId,
        keyword: Kw,
    },
    /// `prefixItems` + `items` (2020-12), or array-form `items` + `additionalItems` (earlier
    /// drafts), normalised to one tuple.
    PrefixItems(Box<PrefixItems>),
    Contains(Box<Contains>),
    AllOf(Box<[NodeId]>),
    AnyOf(Box<Union>),
    OneOf(Box<Union>),
    Not(NodeId),
    IfThenElse {
        condition: NodeId,
        then: Option<NodeId>,
        otherwise: Option<NodeId>,
    },
    UnevaluatedProperties(NodeId),
    UnevaluatedItems(NodeId),
    /// A check whose errors name the keyword drafts 0 to 2 write it with.
    Renamed(Box<Renamed>),
    /// `requires` of drafts 0 to 2, of the property schemas that have one.
    Requires(Box<[Requires]>),
    /// A keyword the user defined. Last, so every built-in keyword keeps its discriminant and
    /// the evaluator's dispatch over them compiles as it would without this variant.
    Custom(CustomKeywordId),
}

impl Keyword {
    /// Whether the keyword asserts on the instance alone, without applying a subschema,
    /// collecting annotations or reading anything but the instance and its own payload.
    pub(super) fn is_leaf(&self) -> bool {
        match self {
            Keyword::False
            | Keyword::Type { .. }
            | Keyword::Const(_)
            | Keyword::Enum(_)
            | Keyword::Minimum(_)
            | Keyword::Maximum(_)
            | Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_)
            | Keyword::MinLength(_)
            | Keyword::MaxLength(_)
            | Keyword::Pattern(_)
            | Keyword::Format(_)
            | Keyword::UserFormat(_)
            | Keyword::Custom(_) => true,
            Keyword::Renamed(_)
            | Keyword::Requires(_)
            | Keyword::Content(_)
            | Keyword::MinItems(_)
            | Keyword::MaxItems(_)
            | Keyword::UniqueItems
            | Keyword::Required(_)
            | Keyword::MinProperties(_)
            | Keyword::MaxProperties(_)
            | Keyword::DependentRequired { .. }
            | Keyword::NoAdditionalProperties(_)
            | Keyword::Ref { .. }
            | Keyword::DynamicRef(_)
            | Keyword::RecursiveRef { .. }
            | Keyword::Properties(_)
            | Keyword::ClosedProperties(_)
            | Keyword::PatternProperties(_)
            | Keyword::AdditionalProperties { .. }
            | Keyword::PropertyNames(_)
            | Keyword::DependentSchemas { .. }
            | Keyword::Items { .. }
            | Keyword::PrefixItems(_)
            | Keyword::Contains(_)
            | Keyword::AllOf(_)
            | Keyword::AnyOf(_)
            | Keyword::OneOf(_)
            | Keyword::Not(_)
            | Keyword::IfThenElse { .. }
            | Keyword::UnevaluatedProperties(_)
            | Keyword::UnevaluatedItems(_) => false,
        }
    }

    /// Whether the keyword is about members by their names, so that one walk of the
    /// [`plan`](super::plan) checks all such keywords of a node.
    #[inline]
    pub(super) fn checks_members(&self) -> bool {
        match self {
            Keyword::NoAdditionalProperties(_)
            | Keyword::Properties(_)
            | Keyword::ClosedProperties(_)
            | Keyword::PatternProperties(_)
            | Keyword::AdditionalProperties { .. } => true,
            Keyword::False
            | Keyword::Type { .. }
            | Keyword::Const(_)
            | Keyword::Enum(_)
            | Keyword::Minimum(_)
            | Keyword::Maximum(_)
            | Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_)
            | Keyword::Renamed(_)
            | Keyword::Requires(_)
            | Keyword::MinLength(_)
            | Keyword::MaxLength(_)
            | Keyword::Pattern(_)
            | Keyword::Format(_)
            | Keyword::UserFormat(_)
            | Keyword::Content(_)
            | Keyword::MinItems(_)
            | Keyword::MaxItems(_)
            | Keyword::UniqueItems
            | Keyword::Required(_)
            | Keyword::MinProperties(_)
            | Keyword::MaxProperties(_)
            | Keyword::DependentRequired { .. }
            | Keyword::Ref { .. }
            | Keyword::DynamicRef(_)
            | Keyword::RecursiveRef { .. }
            | Keyword::PropertyNames(_)
            | Keyword::DependentSchemas { .. }
            | Keyword::Items { .. }
            | Keyword::PrefixItems(_)
            | Keyword::Contains(_)
            | Keyword::AllOf(_)
            | Keyword::AnyOf(_)
            | Keyword::OneOf(_)
            | Keyword::Not(_)
            | Keyword::IfThenElse { .. }
            | Keyword::UnevaluatedProperties(_)
            | Keyword::UnevaluatedItems(_)
            | Keyword::Custom(_) => false,
        }
    }
}

/// The most names a `properties` may list for its walk to check `required` too, so in the
/// verdict mode a missing name costs a bounded number of lookups and bounded leaf checks more
/// than `required` on its own.
const WALK_LIMIT: usize = 64;

/// Marks each node that is a leaf through an array of leaves (see [`Node::leaf_levels`]): its
/// keywords are leaf keywords, `minItems`, `maxItems` and an `items` whose schema is a plain or
/// a reference leaf, so a leaf check reads at most two levels of the instance.
fn mark_array_leaves(nodes: &mut [Node]) {
    let marked: Vec<usize> = (0..nodes.len())
        .filter(|&index| {
            let node: &Node = &nodes[index];
            let mut has_items: bool = false;
            let all: bool = node.leaf_levels == 0
                && !node.has_unevaluated
                && node.keywords.iter().all(|keyword| match keyword {
                    Keyword::MinItems(_) | Keyword::MaxItems(_) => true,
                    Keyword::Items { node: items, .. } => {
                        has_items = true;
                        // Only a node that is a lone `type` or a reference to one may have a
                        // choice to record, so the check for it stays with `only_type`.
                        let items: &Node = &nodes[items.index()];
                        items.leaf_levels != 0 && !items.chooses
                    }
                    // A `pattern` that may exceed the memory limit is no leaf keyword, and one
                    // on an array asserts nothing.
                    Keyword::Pattern(_) => false,
                    keyword => keyword.is_leaf(),
                });
            all && has_items
        })
        .collect();
    for index in marked {
        let items: u8 = nodes[index]
            .keywords
            .iter()
            .find_map(|keyword| match keyword {
                Keyword::Items { node: items, .. } => Some(nodes[items.index()].leaf_levels),
                _ => None,
            })
            .unwrap_or_default();
        nodes[index].leaf_levels = 1 + items;
    }
}

/// The most [`Node::leaf_levels`]: a reference to an array of references to a union of strings.
pub(crate) const MOST_LEAF_LEVELS: usize = 5;

/// The one `type` that `node` amounts to, when its only keyword is an `anyOf` or a `oneOf` of
/// branches that are a lone `type` each (`{"oneOf": [{"type": "null"}, {"type": "object"}]}`). The
/// branches of a `oneOf` must share no type: an instance of a shared one passes two branches.
fn union_of_types(node: &Node, nodes: &[Node]) -> Option<(TypeSet, IntegerSemantics)> {
    let (union, exclusive): (&Union, bool) = match &*node.keywords {
        [Keyword::AnyOf(union)] => (union, false),
        [Keyword::OneOf(union)] => (union, true),
        _ => return None,
    };
    let mut all: Option<(TypeSet, IntegerSemantics)> = None;
    for branch in &union.nodes {
        let branch: &Node = &nodes[branch.index()];
        let (types, semantics): (TypeSet, IntegerSemantics) =
            branch.only_type.filter(|_| branch.is_leaf())?;
        let (mut seen, first): (TypeSet, IntegerSemantics) =
            all.unwrap_or((TypeSet::empty(), semantics));
        if semantics != first {
            return None;
        }
        for ty in types.iter() {
            let shared: bool = seen.contains(ty)
                || (ty == JsonType::Integer && seen.contains(JsonType::Number))
                || (ty == JsonType::Number && seen.contains(JsonType::Integer));
            // Checked before the branch's own types are added: those may overlap.
            if exclusive && shared {
                return None;
            }
        }
        for ty in types.iter() {
            seen.insert(ty);
        }
        all = Some((seen, first));
    }
    all
}

/// Marks each node of `unions` that is a leaf through an `anyOf` / `oneOf` (see
/// [`Node::leaf_levels`]): its keywords are leaf keywords and unions of leaves told apart by the
/// instance itself, or its only keyword is a union that amounts to a `type`. Only a string passes
/// the first kind, so it never has a choice to record; the second may (see [`Node::chooses`]).
fn mark_union_leaves(nodes: &mut [Node], unions: &[NodeId]) {
    for id in unions {
        let node: &Node = &nodes[id.index()];
        if let Some((types, integer_semantics)) = union_of_types(node, nodes) {
            let node: &mut Node = &mut nodes[id.index()];
            node.leaf_levels = 2;
            node.only_type = Some((types, integer_semantics));
            node.chooses = types.contains(JsonType::Object) || types.contains(JsonType::Array);
            continue;
        }
        let marks: bool = node.keywords.iter().all(|keyword| match keyword {
            // Plain leaves have no property to be told apart by.
            Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                union.discriminator.is_some()
                    && union.nodes.iter().all(|node| nodes[node.index()].is_leaf())
            }
            // It may exceed the memory limit.
            Keyword::Pattern(_) => false,
            keyword => keyword.is_leaf(),
        });
        if marks {
            nodes[id.index()].leaf_levels = 2;
        }
    }
}

/// Marks each node that is a leaf through a reference (see [`Node::leaf_levels`]): its keywords
/// are leaf keywords and a `$ref` to a leaf without a reference of its own, so a leaf check
/// follows one. A leaf applies nothing in place, so the reference cannot close a loop. A second
/// reference beside it (a static `$dynamicRef` or `$recursiveRef`) may lead anywhere.
fn mark_reference_leaves(nodes: &mut [Node]) {
    let targets = |node: &Node| -> (usize, Option<NodeId>) {
        node.keywords
            .iter()
            .fold((0, None), |(count, to), keyword| match keyword {
                Keyword::Ref { target, .. } => (count + 1, Some(*target)),
                _ => (count, to),
            })
    };
    let marked: Vec<(usize, NodeId)> = (0..nodes.len())
        .filter_map(|index| {
            let node: &Node = &nodes[index];
            let (1, Some(to)) = targets(node) else {
                return None;
            };
            let marks: bool = node.leaf_levels == 0
                && nodes[to.index()].leaf_levels != 0
                && (node.keywords.len() == 1 || !nodes[to.index()].chooses)
                && targets(&nodes[to.index()]).0 == 0
                && node.keywords.iter().all(|keyword| match keyword {
                    Keyword::Ref { .. } => true,
                    // It may exceed the memory limit.
                    Keyword::Pattern(_) => false,
                    keyword => keyword.is_leaf(),
                });
            marks.then_some((index, to))
        })
        .collect();
    for (index, to) in marked {
        nodes[index].leaf_levels = 1 + nodes[to.index()].leaf_levels;
        nodes[index].chooses = nodes[to.index()].chooses;
        if nodes[index].keywords.len() == 1 {
            nodes[index].only_type = nodes[to.index()].only_type;
        }
    }
}

/// A schema compiled for validation. Build it once with [`CompiledSchema::new`] and validate
/// any number of instances with [`CompiledSchema::validate`] or [`CompiledSchema::is_valid`].
/// It owns everything it needs: the registry it was compiled from can be dropped.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact about the schema"
)]
pub struct CompiledSchema {
    pub(crate) nodes: Box<[Node]>,
    pub(crate) root: NodeId,
    pub(crate) patterns: Vec<Pattern>,
    /// Distinct `enum` lists.
    pub(crate) enums: Box<[EnumList]>,
    /// Each `enum` list's values as error messages show them, serialized at the first error
    /// that needs them (a failing combinator's causes can report one list many times).
    pub(crate) enum_display: Box<[OnceLock<Arc<[String]>>]>,
    /// `properties` lists, each sorted by name.
    pub(crate) properties: Box<[PropertyTable]>,
    /// `$dynamicAnchor` targets: resource → (anchor name, node) for every anchor name a dynamic
    /// `$dynamicRef` uses.
    pub(crate) dynamic_anchors: HashMap<Scope, Vec<(Box<str>, NodeId)>>,
    /// Resource roots with `$recursiveAnchor: true`: resource → node.
    pub(crate) recursive_anchors: HashMap<Scope, NodeId>,
    /// Whether any dynamic reference needs the dynamic scope tracked while evaluating.
    pub(crate) uses_dynamic_scope: bool,
    /// Whether an object's members iterate in key order (see [`maps_are_sorted`]), so the
    /// property keywords can walk them together with their sorted name lists.
    pub(crate) sorted_maps: bool,
    /// The canonical URI of every reference target that has one (see
    /// [`Registry::canonical_uri`]): where the absolute keyword locations of errors start. Cold:
    /// read only when an error is built.
    pub(crate) target_uris: IntMap<NodeId, Arc<str>>,
    /// The user-defined formats, by [`UserFormatId`].
    pub(crate) user_formats: Box<[UserFormat]>,
    /// The custom keywords, by [`CustomKeywordId`].
    pub(crate) custom_keywords: Box<[CompiledCustomKeyword]>,
    /// Whether any node has an `anyOf` / `oneOf`: without one there is no union choice to
    /// record.
    pub(crate) has_unions: bool,
    /// Whether any `requires` asks a schema.
    pub(crate) requires_schemas: bool,
    /// Whether any node [`remembers`](Node::remembers) its verdicts.
    pub(crate) remembers: bool,
    /// How deep evaluation may nest (see [`CompiledSchemaBuilder::max_depth`]).
    pub(crate) max_depth: usize,
    /// The most errors `validate` collects (see [`CompiledSchemaBuilder::max_errors`]).
    pub(crate) max_errors: Option<NonZeroUsize>,
    /// The most errors an evaluation records (see [`CompiledSchemaBuilder::error_limit`]).
    pub(crate) error_limit: usize,
    /// The annotations each node produces when it passes (see
    /// [`CompiledSchemaBuilder::annotations`]); empty unless they were asked for. Cold: read
    /// only by the trace.
    pub(crate) annotations: IntMap<NodeId, NodeAnnotations>,
    /// Each node's `default` value, when it has one (see
    /// [`CompiledSchemaBuilder::apply_defaults`]). Cold: read only when defaults are applied.
    pub(crate) defaults: IntMap<NodeId, Value>,
    /// The changes [`CompiledSchema::validate_mut`] makes. Cold: read only by it.
    pub(crate) mutations: Mutations,
    /// The verdict of each node, compiled further; `None` when only the evaluator can decide.
    pub(crate) plan: Option<Box<super::plan::Plan>>,
}

/// The annotations a schema object produces when it passes.
#[derive(Debug, PartialEq)]
pub(crate) struct NodeAnnotations {
    /// Its annotation keywords' values.
    pub(crate) keywords: Box<[NodeAnnotation]>,
    /// Whether its applicators annotate what they applied to (2019-09 core §7.7; the earlier
    /// drafts define no annotations of applicators).
    pub(crate) applicators: bool,
}

/// An annotation a schema object produces when it passes: its keyword and value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NodeAnnotation {
    pub(crate) keyword: Box<str>,
    pub(crate) value: Value,
    /// Whether it applies to string instances only (the `content*` keywords).
    pub(crate) strings_only: bool,
}

/// Whether [`serde_json::Map`] iterates its keys in sorted (byte) order: it does unless some
/// crate in the build enables `serde_json`'s `preserve_order` feature, which keeps insertion
/// order.
pub(crate) fn maps_are_sorted() -> bool {
    let mut map: Map<String, Value> = Map::new();
    map.insert("b".to_string(), Value::Null);
    map.insert("a".to_string(), Value::Null);
    map.keys().next().map(String::as_str) == Some("a")
}

/// Options for compiling a schema: [`CompiledSchema::builder`], then
/// [`CompiledSchemaBuilder::build`].
///
/// # Example
///
/// ```
/// use json_schema_rs::{CompiledSchema, FormatMode, JsonSchemaSettings, Registry, Schema};
/// use serde_json::json;
///
/// // Formats are asserted only when the schema is parsed with assertion on (2020-12 records
/// // them as annotations by default).
/// let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
///     .format_mode(FormatMode::Assertion)
///     .build();
/// let schema: Schema = Schema::new_from_str(r#"{"format":"even-length"}"#, &settings).unwrap();
/// let registry: Registry<'_> = Registry::new(&schema).unwrap();
/// let compiled: CompiledSchema = CompiledSchema::builder()
///     .format("even-length", |s: &str| s.chars().count().is_multiple_of(2))
///     .build(&registry)
///     .unwrap();
/// assert!(compiled.is_valid(&json!("ab")));
/// assert!(!compiled.is_valid(&json!("abc")));
/// ```
#[derive(Debug, Clone, Default)]
pub struct CompiledSchemaBuilder {
    formats: Vec<UserFormat>,
    keywords: Vec<CustomKeywordDefinition>,
    content: ContentCodecs,
    #[cfg(feature = "linear-regex")]
    regex_engine: RegexEngine,
    #[cfg(feature = "linear-regex")]
    regex_size_limit: Option<usize>,
    max_depth: Option<usize>,
    max_errors: Option<NonZeroUsize>,
    error_limit: ErrorLimit,
    annotations: bool,
    mutations: Mutations,
}

/// The most errors an evaluation records, `usize::MAX` for no limit.
#[derive(Debug, Clone, Copy)]
struct ErrorLimit(usize);

impl Default for ErrorLimit {
    fn default() -> Self {
        ErrorLimit(DEFAULT_ERROR_LIMIT)
    }
}

/// The default [`CompiledSchemaBuilder::error_limit`] (DESIGN.md, *Error limits*).
pub(crate) const DEFAULT_ERROR_LIMIT: usize = 1_000_000;

impl CompiledSchemaBuilder {
    /// Registers the format `name`, checked by `check` (which answers whether a string is a
    /// member of the format). Like the built-in formats it applies to strings only, and only
    /// where formats are asserted (`FormatMode::Assertion`, the default in drafts 4 to 7, or
    /// the `format-assertion` vocabulary); it is known in every draft, so the
    /// `format-assertion` vocabulary does not reject it. A user format replaces a built-in one
    /// of the same name, and registering a name twice keeps the last check.
    #[must_use]
    pub fn format(
        self,
        name: impl Into<String>,
        check: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.register(name.into(), FormatCheck::String(Arc::new(check)))
    }

    /// Registers the format `name`, checked by `check` on **every** instance type, not only
    /// strings: a format over numbers (`int32`, `float`) or any other JSON value. Otherwise
    /// like [`format`](Self::format): checked only where formats are asserted, known in every
    /// draft, replacing a built-in or earlier user format of the same name. The specification
    /// leaves which types a custom format applies to up to the implementation (validation
    /// §7.2.3).
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, FormatMode, JsonSchemaSettings, Registry, Schema};
    /// use serde_json::{Value, json};
    ///
    /// let settings = JsonSchemaSettings::builder().format_mode(FormatMode::Assertion).build();
    /// let schema = Schema::new_from_serde_value(&json!({"format": "int32"}), &settings).unwrap();
    /// let registry = Registry::new(&schema).unwrap();
    /// let compiled = CompiledSchema::builder()
    ///     .value_format("int32", |v: &Value| {
    ///         v.as_i64().is_some_and(|n| i32::try_from(n).is_ok())
    ///     })
    ///     .build(&registry)
    ///     .unwrap();
    /// assert!(compiled.is_valid(&json!(7)));
    /// assert!(!compiled.is_valid(&json!(4_294_967_296_i64)));
    /// assert!(!compiled.is_valid(&json!("7")));
    /// ```
    #[must_use]
    pub fn value_format(
        self,
        name: impl Into<String>,
        check: impl Fn(&Value) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.register(name.into(), FormatCheck::Value(Arc::new(check)))
    }

    /// Defines the keyword `name`: wherever a schema object has it, `factory` builds a
    /// [`CustomKeyword`] from its value once, at compile time, and that keyword then checks
    /// every instance the schema object applies to. A value `factory` refuses is a
    /// [`CompileError::InvalidCustomKeyword`]. The keyword runs in every draft and whatever
    /// vocabularies the metaschema lists, but not beside a `$ref` where the draft ignores
    /// `$ref`'s siblings (drafts 4 to 7). A metaschema that requires the vocabulary the keyword
    /// belongs to needs it declared with
    /// [`RegistryBuilder::vocabulary`](crate::RegistryBuilder::vocabulary).
    /// `name` cannot be a keyword of any JSON Schema draft
    /// ([`CompileError::StandardKeywordName`]), and defining a name twice keeps the last
    /// factory. Strict parsing rejects the keyword as unknown: parse such schemas with strict
    /// mode off.
    ///
    /// ```
    /// use json_schema_rs::{
    ///     CompiledSchema, CustomKeyword, JsonSchemaSettings, Registry, Schema,
    /// };
    /// use serde_json::{Value, json};
    ///
    /// /// `"maxDecimals": n`: a number has at most `n` digits after the decimal point.
    /// struct MaxDecimals(usize);
    ///
    /// impl CustomKeyword for MaxDecimals {
    ///     fn validate(&self, instance: &Value) -> Result<(), String> {
    ///         let Value::Number(n) = instance else { return Ok(()) };
    ///         let text: String = n.to_string();
    ///         let decimals: usize = text.split_once('.').map_or(0, |(_, d)| d.len());
    ///         if decimals <= self.0 {
    ///             Ok(())
    ///         } else {
    ///             Err(format!("{n} has more than {} decimals", self.0))
    ///         }
    ///     }
    /// }
    ///
    /// let settings = JsonSchemaSettings::default();
    /// let schema = Schema::new_from_serde_value(&json!({"maxDecimals": 2}), &settings).unwrap();
    /// let registry = Registry::new(&schema).unwrap();
    /// let compiled = CompiledSchema::builder()
    ///     .keyword("maxDecimals", |value: &Value| -> Result<Box<dyn CustomKeyword>, String> {
    ///         let n: u64 = value.as_u64().ok_or("expected a non-negative integer")?;
    ///         Ok(Box::new(MaxDecimals(usize::try_from(n).map_err(|e| e.to_string())?)))
    ///     })
    ///     .build(&registry)
    ///     .unwrap();
    /// assert!(compiled.is_valid(&json!(1.25)));
    /// assert!(!compiled.is_valid(&json!(1.125)));
    /// ```
    #[must_use]
    pub fn keyword(
        mut self,
        name: impl Into<String>,
        factory: impl Fn(&Value) -> Result<Box<dyn CustomKeyword>, String> + Send + Sync + 'static,
    ) -> Self {
        let name: Box<str> = name.into().into_boxed_str();
        self.keywords.retain(|keyword| keyword.name != name);
        self.keywords.push(CustomKeywordDefinition {
            name,
            factory: Arc::new(factory),
        });
        self
    }

    /// Registers the content encoding `name` (case-insensitive), decoded by `decode`, which
    /// returns the bytes a string encodes, or `None` when the string is not in the encoding.
    /// Like `base64` it is checked only where the content keywords are asserted
    /// (`ContentMode::Assertion`, the default in draft 7), on strings: a string `decode`
    /// refuses fails `contentEncoding`, and what it returns is what `contentMediaType` checks.
    /// It replaces the built-in encoding of the same name, and registering a name twice keeps
    /// the last decoder.
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, ContentMode, JsonSchemaSettings, Registry, Schema};
    /// use serde_json::json;
    ///
    /// let settings = JsonSchemaSettings::builder().content_mode(ContentMode::Assertion).build();
    /// let schema = Schema::new_from_serde_value(
    ///     &json!({"contentEncoding": "hex", "contentMediaType": "application/json"}),
    ///     &settings,
    /// )
    /// .unwrap();
    /// let registry = Registry::new(&schema).unwrap();
    ///
    /// /// Two hexadecimal digits per byte, or `None`.
    /// fn decode_hex(s: &str) -> Option<Vec<u8>> {
    ///     if s.len() % 2 != 0 {
    ///         return None;
    ///     }
    ///     (0..s.len())
    ///         .step_by(2)
    ///         .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
    ///         .collect()
    /// }
    ///
    /// let compiled = CompiledSchema::builder()
    ///     .content_encoding("hex", decode_hex)
    ///     .build(&registry)
    ///     .unwrap();
    /// assert!(compiled.is_valid(&json!("7b7d"))); // `{}`
    /// assert!(!compiled.is_valid(&json!("7b"))); // `{`: not JSON
    /// assert!(!compiled.is_valid(&json!("zz"))); // not hex
    /// ```
    #[must_use]
    pub fn content_encoding(
        mut self,
        name: impl AsRef<str>,
        decode: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        let decode: Decoder = Arc::new(decode);
        self.content.set_encoding(name.as_ref(), Some(decode));
        self
    }

    /// Stops checking the content encoding `name` (case-insensitive): `contentEncoding` naming
    /// it is an annotation, and so is a `contentMediaType` beside it (the content cannot be
    /// read). Removes a built-in encoding (`base64`) or one registered earlier.
    #[must_use]
    pub fn without_content_encoding(mut self, name: impl AsRef<str>) -> Self {
        self.content.set_encoding(name.as_ref(), None);
        self
    }

    /// Registers the content media type `name`, checked by `check`, which answers whether the
    /// content (the string's bytes, decoded first when `contentEncoding` names an encoding) is
    /// a document of the media type. Matched by type and subtype, case-insensitive and without
    /// parameters (`application/xml; charset=utf-8` is `application/xml`). Checked only where
    /// the content keywords are asserted (`ContentMode::Assertion`), on strings. It replaces
    /// the built-in check for that one media type (`application/json`, or a `+json` type
    /// named exactly), and registering a media type twice keeps the last check.
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, ContentMode, JsonSchemaSettings, Registry, Schema};
    /// use serde_json::json;
    ///
    /// let settings = JsonSchemaSettings::builder().content_mode(ContentMode::Assertion).build();
    /// let schema =
    ///     Schema::new_from_serde_value(&json!({"contentMediaType": "text/csv"}), &settings)
    ///         .unwrap();
    /// let registry = Registry::new(&schema).unwrap();
    /// let compiled = CompiledSchema::builder()
    ///     .content_media_type("text/csv", |content: &[u8]| {
    ///         std::str::from_utf8(content).is_ok_and(|text| !text.contains('"'))
    ///     })
    ///     .build(&registry)
    ///     .unwrap();
    /// assert!(compiled.is_valid(&json!("a,b\n1,2")));
    /// assert!(!compiled.is_valid(&json!("a,\"b")));
    /// ```
    #[must_use]
    pub fn content_media_type(
        mut self,
        name: impl AsRef<str>,
        check: impl Fn(&[u8]) -> bool + Send + Sync + 'static,
    ) -> Self {
        let check: MediaTypeCheck = Arc::new(check);
        self.content.set_media_type(name.as_ref(), Some(check));
        self
    }

    /// Stops checking the content media type `name` (matched as in
    /// [`content_media_type`](Self::content_media_type)): `contentMediaType` naming it is an
    /// annotation. Removes the built-in check of that one media type (`application/json`, or
    /// a `+json` type named exactly) or one registered earlier.
    #[must_use]
    pub fn without_content_media_type(mut self, name: impl AsRef<str>) -> Self {
        self.content.set_media_type(name.as_ref(), None);
        self
    }

    /// Runs `pattern` and `patternProperties` with `engine`: [`RegexEngine::Ecma`] (the
    /// default) as the specification requires, or [`RegexEngine::Linear`] for schemas from
    /// untrusted sources, which no pattern can make slow. The `regex` format always checks its
    /// strings as ECMA-262, whatever the engine: it only parses them.
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, RegexEngine, Registry, Schema};
    /// use serde_json::json;
    ///
    /// let schema: Schema = serde_json::from_value(json!({ "pattern": "^(a+)+$" })).unwrap();
    /// let registry: Registry<'_> = Registry::new(&schema).unwrap();
    /// let compiled: CompiledSchema = CompiledSchema::builder()
    ///     .regex_engine(RegexEngine::Linear)
    ///     .build(&registry)
    ///     .unwrap();
    /// assert!(!compiled.is_valid(&json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab")));
    /// ```
    #[cfg(feature = "linear-regex")]
    #[must_use]
    pub fn regex_engine(mut self, engine: RegexEngine) -> Self {
        self.regex_engine = engine;
        self
    }

    /// Caps the memory each pattern may compile to under [`RegexEngine::Linear`], in bytes
    /// (`None`, the default, keeps the built-in cap of 10 MiB, the `regex` crate's own default).
    /// A pattern over the cap is refused with [`CompileError::InvalidPattern`], so an untrusted
    /// schema cannot make compiling it use unbounded memory (`^(?:\p{L}{300}){300}$` asks for
    /// gigabytes). A limit raises the cap as well as lowers it; `Some(usize::MAX)` removes it.
    /// Matching keeps a bounded cache whatever the cap (2 MiB per pattern and thread), so a long
    /// string cannot grow it either. The cap does not apply to [`RegexEngine::Ecma`].
    #[cfg(feature = "linear-regex")]
    #[must_use]
    pub fn regex_size_limit(mut self, limit: Option<usize>) -> Self {
        self.regex_size_limit = limit;
        self
    }

    /// Caps how deeply evaluation may nest subschemas (`None`, the default, keeps the built-in
    /// guard). An instance that needs more depth fails with
    /// [`ValidationErrorKind::DepthLimitExceeded`] carrying the limit. The built-in guard,
    /// which keeps evaluation from overflowing the stack (512 levels in debug builds, 2048 in
    /// release builds), is also the most a limit can raise it to: a larger one is lowered to
    /// it.
    ///
    /// [`ValidationErrorKind::DepthLimitExceeded`]: crate::ValidationErrorKind::DepthLimitExceeded
    #[must_use]
    pub fn max_depth(mut self, limit: Option<usize>) -> Self {
        self.max_depth = limit;
        self
    }

    /// The most errors [`CompiledSchema::validate`] reports (`None`, the default: every error up
    /// to the [`error_limit`](Self::error_limit)), those nested as an `anyOf` / `oneOf` error's
    /// causes and a closing [`ValidationErrorKind::ErrorLimitReached`] not counted.
    /// Evaluation ends at the limit's error, so a large invalid instance costs about as much as
    /// finding that many errors, and the result is the first errors in `validate`'s order. For
    /// logs of untrusted input, where one error per payload is enough. [`CompiledSchema::is_valid`],
    /// every output format of [`CompiledSchema::evaluate`] and [`CompiledSchema::annotations`]
    /// are unaffected; only the error limit cuts their errors short.
    ///
    /// [`CompiledSchema::evaluate`]: crate::CompiledSchema::evaluate
    /// [`CompiledSchema::annotations`]: crate::CompiledSchema::annotations
    /// [`ValidationErrorKind::ErrorLimitReached`]: crate::ValidationErrorKind::ErrorLimitReached
    #[must_use]
    pub fn max_errors(mut self, limit: Option<NonZeroUsize>) -> Self {
        self.max_errors = limit;
        self
    }

    /// The most errors one validation records, those nested as an `anyOf` / `oneOf` error's
    /// causes included (default: 1,000,000; `None` removes the limit). A guard against running
    /// out of memory: some schemas give a small invalid instance a list of errors that doubles
    /// with each level of nesting. At the limit evaluation ends, and the list holds the errors
    /// found so far and, last, [`ValidationErrorKind::ErrorLimitReached`]; the verdict is not
    /// affected. It covers every way to get errors: `validate`, `validate_mut`, `iter_errors`,
    /// [`CompiledSchema::evaluate`], [`CompiledSchema::annotations`] and generated types, which
    /// use the default. See [`max_errors`](Self::max_errors) to ask for the first few errors.
    ///
    /// It limits the number of errors, not their size. A full default list takes about 150 MB to
    /// 700 MB, more where the errors quote long strings or the instance has very long member names,
    /// and the detailed and verbose outputs several GB: set a lower limit for those on untrusted
    /// input. Nor does it limit what an output says of a valid instance: where a schema evaluates
    /// one value by several passing branches at each level, the verbose output and the annotations
    /// grow exponentially with the instance's depth. [`max_depth`](Self::max_depth) bounds that.
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, JsonSchemaSettings, Registry, Schema, ValidationError};
    /// use serde_json::json;
    /// use std::num::NonZeroUsize;
    ///
    /// let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    /// let schema: Schema =
    ///     Schema::new_from_serde_value(&json!({"items": {"type": "string"}}), &settings).unwrap();
    /// let registry: Registry = Registry::new(&schema).unwrap();
    /// let compiled: CompiledSchema = CompiledSchema::builder()
    ///     .error_limit(NonZeroUsize::new(1))
    ///     .build(&registry)
    ///     .unwrap();
    /// let errors: Vec<String> = compiled
    ///     .validate(&json!([1, 2]))
    ///     .unwrap_err()
    ///     .iter()
    ///     .map(ValidationError::to_string)
    ///     .collect();
    /// assert_eq!(
    ///     vec![
    ///         "/0: expected string, got number",
    ///         "root: the error list is incomplete: more than 1 error(s) found",
    ///     ],
    ///     errors
    /// );
    /// ```
    ///
    /// [`CompiledSchema::evaluate`]: crate::CompiledSchema::evaluate
    /// [`CompiledSchema::annotations`]: crate::CompiledSchema::annotations
    /// [`ValidationErrorKind::ErrorLimitReached`]: crate::ValidationErrorKind::ErrorLimitReached
    #[must_use]
    pub fn error_limit(mut self, limit: Option<NonZeroUsize>) -> Self {
        self.error_limit = ErrorLimit(limit.map_or(usize::MAX, NonZeroUsize::get));
        self
    }

    /// Whether the compiled schema keeps the annotation keywords' values, for
    /// [`CompiledSchema::annotations`] and the annotations of [`CompiledSchema::evaluate`]'s
    /// output (off by default). The annotation keywords are the meta-data ones (`title`,
    /// `description`, `default`, `examples`, `deprecated`, `readOnly`, `writeOnly`), `format`,
    /// the content ones (`contentEncoding`, `contentMediaType`, `contentSchema`, from the drafts
    /// that define them, on strings only) and every keyword the dialect does not know.
    /// `is_valid` and `validate` cost the same either way.
    ///
    /// [`CompiledSchema::annotations`]: crate::CompiledSchema::annotations
    /// [`CompiledSchema::evaluate`]: crate::CompiledSchema::evaluate
    #[must_use]
    pub fn annotations(mut self, enabled: bool) -> Self {
        self.annotations = enabled;
        self
    }

    /// Whether [`CompiledSchema::validate_mut`] converts a value to a type its schema asks for
    /// before validating it, and how (`None`, the default, converts nothing): `"5"` becomes `5`
    /// where `type` is `integer`, `1` becomes `true` where it is `boolean`, and so on (see
    /// [`CoerceTypes`]). This diverges from the specification, which never changes the
    /// instance; [`CompiledSchema::validate`] and [`CompiledSchema::is_valid`] are unaffected.
    ///
    /// When `type` allows several types, the targets are tried in a **fixed order, whatever
    /// order the schema lists them in**: string, then number / integer, then boolean, then
    /// `null`; the first conversion that every applying `type` accepts wins. So
    /// `{"type":["integer","boolean"]}` turns `"1"` into `1`, and `true` under
    /// `{"type":["integer","string"]}` becomes `"true"`, not `1`. (A schema's `type` is kept
    /// as a set, so its written order is not available.)
    #[must_use]
    pub fn coerce_types(mut self, mode: Option<CoerceTypes>) -> Self {
        self.mutations.coerce_types = mode;
        self
    }

    /// Whether [`CompiledSchema::validate_mut`] removes members of an object its schema
    /// forbids (or does not declare) before validating it, and which (`None`, the default,
    /// removes nothing; see [`RemoveAdditional`]). This diverges from the specification, which
    /// never changes the instance; [`CompiledSchema::validate`] and
    /// [`CompiledSchema::is_valid`] are unaffected.
    #[must_use]
    pub fn remove_additional(mut self, mode: Option<RemoveAdditional>) -> Self {
        self.mutations.remove_additional = mode;
        self
    }

    /// Whether [`CompiledSchema::validate_mut`] inserts the `default` of each missing property
    /// before validating (off by default). The specification makes `default` an annotation
    /// only; [`CompiledSchema::validate`] and [`CompiledSchema::is_valid`] are unaffected.
    #[must_use]
    pub fn apply_defaults(mut self, enabled: bool) -> Self {
        self.mutations.apply_defaults = enabled;
        self
    }

    fn register(mut self, name: String, check: FormatCheck) -> Self {
        let name: Box<str> = name.into_boxed_str();
        self.formats.retain(|format| format.name != name);
        self.formats.push(UserFormat { name, check });
        self
    }

    /// Compiles the root schema of `registry` (and everything it references) with these
    /// options.
    ///
    /// # Errors
    ///
    /// Returns every [`CompileError`] found: those of [`CompiledSchema::new`], and a custom
    /// keyword whose factory refuses its value (see [`keyword`](Self::keyword)). A custom
    /// keyword whose name a draft defines is reported alone, before compiling.
    pub fn build(&self, registry: &Registry<'_>) -> Result<CompiledSchema, CompileErrors> {
        let mut compiler: Compiler<'_, '_> = Compiler::new(registry);
        compiler.user_formats.clone_from(&self.formats);
        compiler.content_codecs.clone_from(&self.content);
        #[cfg(feature = "linear-regex")]
        {
            compiler.regex_engine = self.regex_engine;
            compiler.regex_size_limit = self.regex_size_limit;
        }
        compiler.max_depth = self
            .max_depth
            .map_or(DEPTH_LIMIT, |limit| limit.min(DEPTH_LIMIT));
        compiler.collect_annotations = self.annotations;
        compiler.max_errors = self.max_errors;
        compiler.error_limit = self.error_limit.0;
        let standard: Vec<CompileError> = self
            .keywords
            .iter()
            .filter(|keyword| Dialect::is_standard_keyword(&keyword.name))
            .map(|keyword| CompileError::StandardKeywordName {
                keyword: keyword.name.to_string(),
            })
            .collect();
        if let Some(errors) = ErrorList::from_vec(standard) {
            return Err(errors);
        }
        compiler.custom_definitions.clone_from(&self.keywords);
        let mut schema: CompiledSchema = compiler.compile()?;
        schema.mutations = self.mutations;
        Ok(schema)
    }
}

/// A schema compiled for several entry points (see [`CompiledSchema::with_entries`]): the
/// compiled schema and, per entry, the nodes of its URIs, in order.
pub(crate) type CompiledEntries = (CompiledSchema, Vec<Box<[NodeId]>>);

/// How the compiler read a schema object.
#[cfg(feature = "codegen")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reading {
    /// The dialect of its resource.
    pub(crate) dialect: Dialect,
    /// Whether only its `$ref` was read: the dialect ignores what is beside one
    /// ([`RefSiblings::Ignored`]).
    pub(crate) ref_only: bool,
}

/// Where a compiled schema sits.
#[cfg(feature = "codegen")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Position {
    /// Its document's retrieval URI.
    pub(crate) uri: String,
    /// Its JSON Pointer segments, from its document's root.
    pub(crate) pointer: Vec<String>,
    /// How it was read; `None` for a boolean schema.
    pub(crate) reading: Option<Reading>,
}

/// A schema compiled for several entry points and the positions its nodes were built from (see
/// [`CompiledSchema::with_entries_located`]).
#[cfg(feature = "codegen")]
pub(crate) type LocatedEntries = (CompiledEntries, Vec<Position>);

impl CompiledSchema {
    /// Compiles the root schema of `registry` (and everything it references) with the default
    /// options.
    ///
    /// # Errors
    ///
    /// Returns every [`CompileError`] found: an invalid regular expression, a keyword the model
    /// keeps raw with a value of the wrong shape, an asserted `format` that is unknown where
    /// unknown formats are rejected, or a `$ref` the registry does not know.
    pub fn new(registry: &Registry<'_>) -> Result<CompiledSchema, CompileErrors> {
        Compiler::new(registry).compile()
    }

    /// Compiles, from one registry, the schemas each entry names, sharing the nodes they have in
    /// common. An entry is a conjunction of absolute URIs, each resolved as a `$ref` written in
    /// the registry's root resource ([`Registry::resolve`] in [`Registry::root_scope`]; build the
    /// registry with [`RegistryBuilder::entry`](crate::json_schema::RegistryBuilder::entry) for
    /// each). Validate at an entry with [`CompiledSchema::validate_at`]; the compiled root is the
    /// first entry's first schema (`true` when there is none).
    ///
    /// # Errors
    ///
    /// Every [`CompileError`] found; a URI the registry does not know is a
    /// [`CompileError::UnknownRef`] with an empty location.
    pub(crate) fn with_entries(
        registry: &Registry<'_>,
        entries: &[&[&str]],
    ) -> Result<CompiledEntries, CompileErrors> {
        Compiler::new(registry).compile_entries(entries)
    }

    /// Every error of the root and of its `$defs` and `definitions` entries, which codegen gives
    /// types whether or not a `$ref` leads to them.
    #[cfg(feature = "codegen")]
    pub(crate) fn definition_errors(registry: &Registry<'_>) -> Option<CompileErrors> {
        Compiler::new(registry).definition_errors()
    }

    /// [`CompiledSchema::with_entries`] for entries given as the schema objects themselves, each
    /// with the scope it is evaluated in (after [`Registry::enter`] on it), as a walk of
    /// `registry` found them: no URI to resolve. Error locations are not meaningful (each entry
    /// starts at the location of the first compiled entry); what codegen compares validation by
    /// (`validation_classes`) does not read them.
    ///
    /// # Errors
    ///
    /// Every [`CompileError`] found, including a `$ref` the registry does not know in its scope
    /// (a schema the registry was not built from).
    #[cfg(feature = "codegen")]
    pub(crate) fn with_schema_entries<'r>(
        registry: &'r Registry<'r>,
        entries: &[Vec<(&'r JsonSchema, Scope)>],
    ) -> Result<CompiledEntries, CompileErrors> {
        Compiler::new(registry).compile_schema_entries(entries)
    }

    /// [`CompiledSchema::with_entries`], also returning where every compiled schema sits: each
    /// schema position the compiled nodes were built from (a subschema, a `$ref` target, an
    /// entry), and how it was read, deduplicated and sorted by document and pointer. Positions in
    /// the embedded standard metaschemas are left out.
    ///
    /// # Errors
    ///
    /// See [`CompiledSchema::with_entries`].
    #[cfg(feature = "codegen")]
    pub(crate) fn with_entries_located(
        registry: &Registry<'_>,
        entries: &[&[&str]],
    ) -> Result<LocatedEntries, CompileErrors> {
        let mut compiler: Compiler<'_, '_> = Compiler::new(registry);
        compiler.located = Some(Vec::new());
        let mut positions: Vec<Position> = Vec::new();
        let entries: CompiledEntries = compiler.compile_entries_with(entries, |done| {
            for &(scope, entry, reading) in done.located.iter().flatten() {
                if let Some(uri) = done.registry.document_uri(scope) {
                    positions.push(Position {
                        uri: uri.to_string(),
                        pointer: done.location_segments(entry),
                        reading,
                    });
                }
            }
        })?;
        positions.sort_unstable_by(|a, b| (&a.uri, &a.pointer).cmp(&(&b.uri, &b.pointer)));
        positions.dedup();
        Ok((entries, positions))
    }

    /// Whether `self` and `other` validate every instance identically, with the same errors,
    /// judged by their compiled form: the same nodes in the same order (resources matched one
    /// to one), keywords, patterns, `enum` and `properties` lists, dynamic targets and user
    /// formats, custom keywords, and target URIs equal after `map_uri` maps each of `self`'s.
    /// Two compilations of one schema whose documents differ only in what no compiled node
    /// reads (and in URIs `map_uri` accounts for) compare equal.
    #[cfg(test)]
    pub(crate) fn same_validation(
        &self,
        other: &CompiledSchema,
        map_uri: impl Fn(&str) -> String,
    ) -> bool {
        if self.nodes.len() != other.nodes.len()
            || self.root != other.root
            || self.patterns != other.patterns
            || self.enums != other.enums
            || self.properties != other.properties
            || self.uses_dynamic_scope != other.uses_dynamic_scope
            || self.sorted_maps != other.sorted_maps
            || self.custom_keywords.len() != other.custom_keywords.len()
            || self
                .custom_keywords
                .iter()
                .zip(other.custom_keywords.iter())
                .any(|(a, b)| a.name != b.name || a.value != b.value)
            || self.user_formats.len() != other.user_formats.len()
            || self
                .user_formats
                .iter()
                .zip(other.user_formats.iter())
                .any(|(a, b)| a.name != b.name)
            || self.target_uris.len() != other.target_uris.len()
            || self
                .target_uris
                .iter()
                .any(|(id, uri)| other.target_uris.get(id).map(|u| &**u) != Some(&*map_uri(uri)))
        {
            return false;
        }
        // Scopes are registry indexes, which differ between registries: match them one to one.
        let mut forward: HashMap<Scope, Scope> = HashMap::new();
        let mut backward: HashMap<Scope, Scope> = HashMap::new();
        let mut matches = |a: Scope, b: Scope| -> bool {
            *forward.entry(a).or_insert(b) == b && *backward.entry(b).or_insert(a) == a
        };
        for (a, b) in self.nodes.iter().zip(other.nodes.iter()) {
            if a.keywords != b.keywords
                || a.has_unevaluated != b.has_unevaluated
                || !matches(a.scope, b.scope)
            {
                return false;
            }
        }
        self.dynamic_anchors.len() == other.dynamic_anchors.len()
            && self.dynamic_anchors.iter().all(|(scope, anchors)| {
                let mapped: Option<Scope> = forward.get(scope).copied();
                mapped.and_then(|b| other.dynamic_anchors.get(&b)) == Some(anchors)
            })
            && self.recursive_anchors.len() == other.recursive_anchors.len()
            && self.recursive_anchors.iter().all(|(scope, node)| {
                let mapped: Option<Scope> = forward.get(scope).copied();
                mapped.and_then(|b| other.recursive_anchors.get(&b)) == Some(node)
            })
    }

    /// Options for compiling a schema (see [`CompiledSchemaBuilder`]).
    #[must_use]
    pub fn builder() -> CompiledSchemaBuilder {
        CompiledSchemaBuilder::default()
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    pub(crate) fn pattern(&self, id: RegexId) -> &Pattern {
        &self.patterns[id.0 as usize]
    }

    pub(crate) fn enum_values(&self, id: EnumId) -> &[Value] {
        &self.enums[id.0 as usize].values
    }

    pub(crate) fn enum_list(&self, id: EnumId) -> &EnumList {
        &self.enums[id.0 as usize]
    }

    /// The `enum` list `id`, each value serialized for error messages. Shared, so each
    /// `NotInEnum` error holds a handle to it instead of a copy.
    pub(crate) fn enum_display(&self, id: EnumId) -> &Arc<[String]> {
        self.enum_display[id.0 as usize].get_or_init(|| {
            self.enum_values(id)
                .iter()
                .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "?".to_string()))
                .collect()
        })
    }

    pub(crate) fn property_table(&self, id: PropertiesId) -> &PropertyTable {
        &self.properties[id.0 as usize]
    }

    pub(crate) fn user_format(&self, id: UserFormatId) -> &UserFormat {
        &self.user_formats[id.0 as usize]
    }

    pub(crate) fn custom_keyword(&self, id: CustomKeywordId) -> &CompiledCustomKeyword {
        &self.custom_keywords[id.0 as usize]
    }

    /// Gives every `anyOf` / `oneOf` of the nodes `unions` whose branches are told apart by
    /// one property its [`Discriminator`].
    fn add_discriminators(&mut self, unions: &[NodeId]) {
        let mut found: Vec<(usize, usize, Discriminator)> = Vec::new();
        for node in unions {
            let node: usize = node.index();
            for (at, keyword) in self.nodes[node].keywords.iter().enumerate() {
                if let Keyword::AnyOf(union) | Keyword::OneOf(union) = keyword
                    && let Some(discriminator) = self.discriminator(&union.nodes)
                {
                    found.push((node, at, discriminator));
                }
            }
        }
        for (node, at, discriminator) in found {
            if let Keyword::AnyOf(union) | Keyword::OneOf(union) =
                &mut self.nodes[node].keywords[at]
            {
                union.discriminator = Some(discriminator);
            }
        }
    }

    /// The property that tells `branches` apart, if one does: the first by name that every
    /// branch pins to strings no other branch pins. Candidates come from the first branch; each
    /// is dropped at the first branch that does not pin it or pins a string an earlier branch
    /// pins, so a union no property tells apart is rejected after a few branches.
    fn discriminator(&self, branches: &[NodeId]) -> Option<Discriminator> {
        // Branches that reject every object need no pin: an object never passes them.
        let open: Vec<(usize, NodeId)> = branches
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, node)| !self.rejects_objects(*node))
            .collect();
        // With fewer than two branches open to objects, no property can tell them apart; the
        // instance itself still can (`{"type": "string", "enum": [...]}` branches).
        let [(_, first), _, ..] = open.as_slice() else {
            return self.own_discriminator(branches);
        };
        let mut candidates: Vec<&str> = Vec::new();
        self.in_place_closure(*first, |node| {
            for keyword in &self.node(node).keywords {
                if let Keyword::Properties(id) | Keyword::ClosedProperties(id) = keyword {
                    for (name, child) in self.property_table(*id).iter() {
                        if self.pinned_strings(child).is_some() {
                            candidates.push(name);
                        }
                    }
                }
            }
        });
        candidates.sort_unstable();
        candidates.dedup();
        'candidates: for property in candidates {
            let mut values: BTreeMap<&str, u32> = BTreeMap::new();
            for (branch, node) in &open {
                let Some(strings) = self.pinned_values(*node, property) else {
                    continue 'candidates;
                };
                let branch: u32 = u32::try_from(*branch).ok()?;
                for string in strings {
                    if values.insert(string, branch).is_some() {
                        continue 'candidates;
                    }
                }
            }
            let values: Box<[(Box<str>, u32)]> = values
                .into_iter()
                .map(|(string, branch)| (Box::from(string), branch))
                .collect();
            return Some(Discriminator {
                property: Some(property.into()),
                values,
            });
        }
        self.own_discriminator(branches)
    }

    /// The discriminator of `branches` when each pins the instance itself to its own strings,
    /// with no string pinned by two branches (see [`Discriminator`]).
    fn own_discriminator(&self, branches: &[NodeId]) -> Option<Discriminator> {
        if branches.len() < 2 {
            return None;
        }
        let mut values: BTreeMap<&str, u32> = BTreeMap::new();
        for (branch, node) in branches.iter().enumerate() {
            let branch: u32 = u32::try_from(branch).ok()?;
            for string in self.pinned_strings(*node)? {
                if values.insert(string, branch).is_some() {
                    return None;
                }
            }
        }
        Some(Discriminator {
            property: None,
            values: values
                .into_iter()
                .map(|(string, branch)| (Box::from(string), branch))
                .collect(),
        })
    }

    /// Whether `node` rejects every object by its own `type` (or is `false`).
    fn rejects_objects(&self, node: NodeId) -> bool {
        self.node(node)
            .keywords
            .iter()
            .any(|keyword| match keyword {
                Keyword::False => true,
                Keyword::Type { types, .. } => !types.contains(JsonType::Object),
                _ => false,
            })
    }

    /// Calls `visit` on `node` and every schema it applies in place to the same instance
    /// through `$ref` and `allOf`, each once.
    pub(crate) fn in_place_closure(&self, node: NodeId, mut visit: impl FnMut(NodeId)) {
        let applies_more =
            |keyword: &Keyword| matches!(keyword, Keyword::Ref { .. } | Keyword::AllOf(_));
        if !self.node(node).keywords.iter().any(applies_more) {
            visit(node);
            return;
        }
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut stack: Vec<NodeId> = vec![node];
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            visit(node);
            for keyword in &self.node(node).keywords {
                match keyword {
                    Keyword::Ref { target, .. } => stack.push(*target),
                    Keyword::AllOf(nodes) => stack.extend(nodes.iter().copied()),
                    _ => {}
                }
            }
        }
    }

    /// The schemas `node`'s `properties` (and those it applies in place) give `property`.
    fn property_schemas(&self, node: NodeId, property: &str) -> Vec<NodeId> {
        let mut found: Vec<NodeId> = Vec::new();
        self.in_place_closure(node, |node| {
            for keyword in &self.node(node).keywords {
                if let Keyword::Properties(id) | Keyword::ClosedProperties(id) = keyword {
                    found.extend(self.property_table(*id).get(property));
                }
            }
        });
        found
    }

    /// The strings an object's value of `property` must be one of for `node` to pass, when
    /// `node` pins it (every pin must hold, so they intersect).
    fn pinned_values(&self, node: NodeId, property: &str) -> Option<BTreeSet<&str>> {
        self.property_schemas(node, property)
            .into_iter()
            .filter_map(|child| self.pinned_strings(child))
            .reduce(|known, strings| known.intersection(&strings).copied().collect())
    }

    /// The strings `node` accepts when it accepts only strings it lists: a `const` string or an
    /// `enum` of strings, on the node itself.
    fn pinned_strings(&self, node: NodeId) -> Option<BTreeSet<&str>> {
        self.node(node)
            .keywords
            .iter()
            .find_map(|keyword| match keyword {
                Keyword::Const(value) => value.value.as_str().map(|s| BTreeSet::from([s])),
                Keyword::Enum(id) => self
                    .enum_values(*id)
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<BTreeSet<&str>>>(),
                _ => None,
            })
    }
}

/// A schema position seen while compiling: a boolean schema, a schema object of the typed model,
/// or a raw schema object the model keeps in `extensions` (under `not`, `if`, ...).
#[derive(Debug, Clone, Copy)]
pub(super) enum Source<'r> {
    Bool(bool),
    Typed(&'r JsonSchema),
    Raw(&'r Map<String, Value>),
}

/// The `default` of the schema object `source`, if it has one.
fn default_of(source: Source<'_>) -> Option<Value> {
    match source {
        Source::Bool(_) => None,
        Source::Typed(schema) => schema.default_value.clone(),
        Source::Raw(object) => object.get("default").cloned(),
    }
}

impl<'r> Source<'r> {
    pub(super) fn from_schema_ref(schema: SchemaRef<'r>) -> Source<'r> {
        match schema {
            SchemaRef::Bool(b) => Source::Bool(b),
            SchemaRef::Object(o) => Source::Typed(o),
        }
    }

    fn from_schema(schema: &'r Schema) -> Source<'r> {
        Source::from_schema_ref(schema.as_schema_ref())
    }

    fn from_value(value: &'r Value) -> Option<Source<'r>> {
        match value {
            Value::Bool(b) => Some(Source::Bool(*b)),
            Value::Object(o) => Some(Source::Raw(o)),
            _ => None,
        }
    }

    /// The key compiled nodes are shared by: the schema object's address (a boolean schema
    /// gets a fixed key).
    pub(super) fn key(self) -> usize {
        match self {
            Source::Bool(b) => usize::from(b),
            Source::Typed(s) => std::ptr::from_ref(s) as usize,
            Source::Raw(o) => std::ptr::from_ref(o) as usize,
        }
    }

    /// A keyword the typed model does not hold (or any keyword of a raw object).
    pub(super) fn raw(self, key: &str) -> Option<&'r Value> {
        match self {
            Source::Bool(_) => None,
            Source::Typed(s) => s.extensions.get(key),
            Source::Raw(o) => o.get(key),
        }
    }

    /// Its `$ref`.
    pub(super) fn reference(self) -> Option<&'r str> {
        match self {
            Source::Bool(_) => None,
            Source::Typed(s) => s.ref_.as_deref(),
            Source::Raw(o) => o.get("$ref").and_then(Value::as_str),
        }
    }

    /// The resource it is read in, met in the resource `scope`.
    pub(super) fn enter(self, registry: &Registry<'_>, scope: Scope) -> Scope {
        match self {
            Source::Bool(_) => scope,
            Source::Typed(s) => registry.enter(scope, s),
            Source::Raw(o) => registry.enter_raw(scope, o),
        }
    }

    /// The other schemas it stands for as a property schema read in `dialect`.
    pub(super) fn others(self, dialect: Dialect) -> draft3::Others {
        draft3::Others {
            named: self.reference().is_some(),
            extended: dialect.before_draft3() && !self.bases().is_empty(),
        }
    }

    /// The schemas it `extends`, read as one of drafts 0 to 2.
    pub(super) fn bases(self) -> Vec<Source<'r>> {
        match self {
            Source::Typed(s) if s.forms_of.is_some() => {
                s.all_of.iter().flatten().map(Source::from_schema).collect()
            }
            _ => self
                .raw("extends")
                .filter(|value| draft3::are_schemas(value))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Source::from_value)
                .collect(),
        }
    }
}

/// One step of a schema location, for error messages.
#[derive(Debug, Clone, Copy)]
enum Step<'r> {
    Key(&'r str),
    Index(usize),
}

/// A schema waiting to be compiled into the node `id`.
struct Pending<'r> {
    id: NodeId,
    source: Source<'r>,
    /// The scope the schema sits in, before entering its own `$id`.
    scope: Scope,
    /// Its location: an entry in `Compiler::locations`.
    location: usize,
}

/// A multiplicative hasher for the compiler's maps keyed by integers (schema addresses, scopes,
/// location entries, precomputed hashes). Their keys come from the process itself, never from
/// input an attacker chooses, so the flooding resistance of the default `SipHash` buys nothing and
/// its cost shows on large schemas.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IntHasher(u64);

impl Hasher for IntHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(u64::from(*byte));
        }
    }

    fn write_u64(&mut self, n: u64) {
        // FxHash's step: mix the word in, then multiply by a large odd constant.
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "the two halves of the word are hashed in turn"
    )]
    fn write_u128(&mut self, n: u128) {
        self.write_u64(n as u64);
        self.write_u64((n >> 64) as u64);
    }
}

/// A hash map keyed by integers, hashed with [`IntHasher`].
pub(crate) type IntMap<K, V> = HashMap<K, V, BuildHasherDefault<IntHasher>>;

/// A hash set of integers, hashed with [`IntHasher`].
type IntSet<K> = HashSet<K, BuildHasherDefault<IntHasher>>;

/// What compiling a node needs to know about its dialect, worked out once per dialect.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes/no facts, each read on its own"
)]
struct DialectFacts {
    applicators: bool,
    assertions: bool,
    unevaluated: bool,
    /// Whether `items` takes the tuple form (no `prefixItems`, drafts before 2020-12).
    tuple_items: bool,
}

impl DialectFacts {
    fn of(dialect: Dialect) -> DialectFacts {
        DialectFacts {
            applicators: dialect.vocabulary_active(VocabularyKind::Applicator),
            assertions: dialect.vocabulary_active(VocabularyKind::Validation),
            unevaluated: vocabulary_read(dialect, VocabularyKind::Unevaluated),
            tuple_items: dialect.keyword("prefixItems").is_none(),
        }
    }
}

/// Build-time state.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the schema and compile settings, not a state machine"
)]
struct Compiler<'r, 'a> {
    registry: &'r Registry<'a>,
    nodes: Vec<Option<Node>>,
    /// Nodes that may be reached more than once (boolean schemas and `$ref` targets), by
    /// source address and scope.
    by_source: IntMap<(usize, Scope), NodeId>,
    /// Every `$ref` target of the registry, by address and scope: the subschemas that can be
    /// reached other than from their parent.
    ref_targets: IntSet<(usize, Scope)>,
    queue: Vec<Pending<'r>>,
    /// Location arena: (parent entry, step); entry 0 is a document root.
    locations: Vec<(usize, Option<Step<'r>>)>,
    /// The pointer segments of `$ref` targets, by location entry, so their locations start at
    /// the target rather than at the referrer.
    location_bases: IntMap<usize, &'r [String]>,
    patterns: Vec<Pattern>,
    pattern_ids: HashMap<&'r str, RegexId>,
    enums: Vec<EnumList>,
    /// Interned `enum` lists by the hash of their values.
    enum_ids: IntMap<u64, Vec<EnumId>>,
    properties: Vec<PropertyTable>,
    /// What the member schemas of drafts 0 to 2 say of their object, each worked out once.
    member_summaries: MemberSummaries,
    /// Every `requires` that members share by naming one schema, found once.
    shared_requires: HashMap<ReferencedFrom, Vec<MemberRequires<'r>>>,
    /// [`DialectFacts`] of each dialect met so far.
    facts: Vec<(Dialect, DialectFacts)>,
    /// See [`maps_are_sorted`].
    sorted_maps: bool,
    dynamic_names: BTreeSet<&'r str>,
    uses_recursive_ref: bool,
    uses_dynamic_scope: bool,
    /// See [`CompiledSchema::target_uris`].
    target_uris: IntMap<NodeId, Arc<str>>,
    /// The user-defined formats (see [`CompiledSchemaBuilder::format`]).
    user_formats: Vec<UserFormat>,
    /// The content encodings and media types the user registered or removed (see
    /// [`CompiledSchemaBuilder::content_encoding`]).
    content_codecs: ContentCodecs,
    /// See [`CompiledSchemaBuilder::regex_engine`].
    #[cfg(feature = "linear-regex")]
    regex_engine: RegexEngine,
    /// See [`CompiledSchemaBuilder::regex_size_limit`].
    #[cfg(feature = "linear-regex")]
    regex_size_limit: Option<usize>,
    /// See [`CompiledSchemaBuilder::max_depth`].
    max_depth: usize,
    /// See [`CompiledSchemaBuilder::max_errors`].
    max_errors: Option<NonZeroUsize>,
    /// See [`CompiledSchemaBuilder::error_limit`].
    error_limit: usize,
    /// The custom keywords (see [`CompiledSchemaBuilder::keyword`]).
    custom_definitions: Vec<CustomKeywordDefinition>,
    /// Whether to keep each node's annotations (see [`CompiledSchemaBuilder::annotations`]).
    collect_annotations: bool,
    annotations: IntMap<NodeId, NodeAnnotations>,
    /// See [`CompiledSchema::defaults`].
    defaults: IntMap<NodeId, Value>,
    /// Whether generated types will ask for the union choices (see [`Plan::chooses`]).
    ///
    /// [`Plan::chooses`]: super::plan::Plan::chooses
    chooses: bool,
    /// The custom keywords compiled so far, by [`CustomKeywordId`].
    custom_keywords: Vec<CompiledCustomKeyword>,
    errors: Vec<CompileError>,
    /// When recording (see [`CompiledSchema::with_entries_located`]): the scope and location
    /// entry of every schema compiled, and how it was read.
    #[cfg(feature = "codegen")]
    located: Option<Vec<(Scope, usize, Option<Reading>)>>,
}

/// The schema object's keywords, read from the typed model and its `extensions` (or from a raw
/// object), each only when the dialect defines it.
#[derive(Default)]
struct Parts<'r> {
    ref_: Option<&'r str>,
    dynamic_ref: Option<&'r str>,
    recursive_ref: Option<&'r str>,
    types: Option<TypeSet>,
    const_value: Option<&'r Value>,
    enum_values: Option<&'r [Value]>,
    minimum: Option<&'r Number>,
    maximum: Option<&'r Number>,
    exclusive_minimum: Option<&'r Number>,
    exclusive_maximum: Option<&'r Number>,
    multiple_of: Option<Cow<'r, Number>>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    pattern: Option<&'r str>,
    format: Option<&'r str>,
    content_encoding: Option<&'r str>,
    content_media_type: Option<&'r str>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    unique_items: bool,
    required: Vec<&'r str>,
    min_properties: Option<u64>,
    max_properties: Option<u64>,
    dependent_required: DependencyNames<'r>,
    /// The array form of `dependencies` (kept apart: its errors name `dependencies`).
    dependencies_required: DependencyNames<'r>,
    properties: Vec<(&'r str, Source<'r>)>,
    pattern_properties: Vec<(&'r str, Source<'r>)>,
    additional_properties: Option<Source<'r>>,
    property_names: Option<Source<'r>>,
    dependent_schemas: Vec<(&'r str, Source<'r>)>,
    /// The schema form of `dependencies` (kept apart: its locations name `dependencies`).
    dependencies_schemas: Vec<(&'r str, Source<'r>)>,
    prefix_items: Vec<Source<'r>>,
    /// Whether `items` took the tuple form (an array, drafts before 2020-12), so the rest is
    /// `additionalItems`.
    tuple_form: bool,
    items: Option<Source<'r>>,
    contains: Option<Source<'r>>,
    min_contains: Option<u64>,
    max_contains: Option<u64>,
    all_of: Option<Vec<Source<'r>>>,
    any_of: Option<Vec<Source<'r>>>,
    one_of: Option<Vec<Source<'r>>>,
    not: Option<Source<'r>>,
    /// Draft 3's `disallow`: each of them must fail.
    disallow: Vec<Source<'r>>,
    /// The `disallow` of drafts 0 to 2, which holds type names.
    disallowed_types: Option<Disallowed>,
    /// The `requires` of each member schema in drafts 0 to 2.
    requires: Vec<RequiresPart<'r>>,
    /// The object's own `requires`, when it holds a schema. It asserts nothing here, but is
    /// compiled to report what is wrong in it.
    own_requires: Option<&'r Map<String, Value>>,
    /// Whether `all_of` and `any_of` were read from draft 3's `extends` and `type`.
    draft3_names: bool,
    if_: Option<Source<'r>>,
    then: Option<Source<'r>>,
    else_: Option<Source<'r>>,
    unevaluated_properties: Option<Source<'r>>,
    unevaluated_items: Option<Source<'r>>,
}

/// The type names a `disallow` of drafts 0 to 2 holds.
#[derive(Clone, Copy)]
enum Disallowed {
    /// `"any"` is one of them.
    Any,
    Types(TypeSet),
}

impl Disallowed {
    /// Reads `value`, a name or an array of them. A name the draft does not define disallows
    /// nothing; `None` when none is left.
    fn read(value: &Value) -> Option<Disallowed> {
        let items: &[Value] = match value {
            Value::Array(items) => items,
            single => std::slice::from_ref(single),
        };
        let mut types: TypeSet = TypeSet::empty();
        for name in items.iter().filter_map(Value::as_str) {
            if name == "any" {
                return Some(Disallowed::Any);
            }
            if let Ok(ty) = JsonType::from_str(name) {
                types.insert(ty);
            }
        }
        (!types.is_empty()).then_some(Disallowed::Types(types))
    }
}

/// A `requires` of drafts 0 to 2, as read.
struct RequiresPart<'r> {
    /// The property whose schema has it, or `None` for `additionalProperties`.
    property: Option<&'r str>,
    found: MemberRequires<'r>,
}

/// A `requires` that holds for a member, found in the schema of the member or in one that its
/// `$ref`s and `extends` lead to.
#[derive(Clone)]
struct MemberRequires<'r> {
    value: &'r Value,
    /// The resource the schema that holds it is read in.
    scope: Scope,
    /// What leads from the member's schema to that one.
    path: Arc<[StandsFor]>,
    /// Where the schema the last `$ref` of `path` names is in its document.
    target: &'r [String],
}

/// The steps from a member's schema to the target of its first `$ref`, and that target (its key
/// and the resource it was met in).
type ReferencedFrom = (Vec<StandsFor>, usize, Scope);

/// The draft-3 forms of a schema object that hold schemas, as [`draft3::normalize`] writes them.
struct Draft3Forms<'r> {
    extends: Option<Vec<Source<'r>>>,
    /// A `type` of schemas.
    union: Option<Vec<Source<'r>>>,
    disallow: Vec<Source<'r>>,
}

impl<'r> Draft3Forms<'r> {
    /// Reads them with `get`. A `type` of schemas is one only in a raw object (`is_raw`): a typed
    /// one holds it in its `any_of`.
    fn read(
        get: &impl Fn(&str) -> Option<&'r Value>,
        is_raw: bool,
        dialect: Dialect,
    ) -> Draft3Forms<'r> {
        let schemas = |value: &'r Value| -> Option<Vec<Source<'r>>> {
            draft3::are_schemas(value)
                .then(|| value.as_array())
                .flatten()
                .map(|items| items.iter().filter_map(Source::from_value).collect())
        };
        Draft3Forms {
            extends: get("extends").and_then(schemas),
            union: get("type")
                .filter(|types| is_raw && draft3::is_union(types, dialect))
                .and_then(schemas),
            disallow: get("disallow").and_then(schemas).unwrap_or_default(),
        }
    }
}

/// `dependentRequired` as read: each property and the names it requires.
type DependencyNames<'r> = Vec<(&'r str, Vec<&'r str>)>;

/// A numeric keyword's value, how to lower it, and its name in drafts 0 to 2 when it is another.
type NumericKeyword<'n> = (Option<&'n Number>, fn(Number) -> Keyword, Option<Kw>);

/// A schema-list keyword: its name, its subschemas, and how to lower it.
type ListKeyword<'p, 'r> = (
    &'static str,
    &'p Option<Vec<Source<'r>>>,
    fn(Box<[NodeId]>) -> Keyword,
);

/// Where a subschema found in [`Parts`] sits, for its location: the keyword and, for maps and
/// arrays, the key or index.
type Child<'r> = (Source<'r>, &'r str, Option<Step<'r>>);

/// A non-negative integer written as an integer or as a number with a zero fraction.
fn count(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => number::non_negative_integer(n),
        _ => None,
    }
}

/// The shape of `key`, a keyword nothing else type-checks (each draft's metaschema types it;
/// the anchor and URI patterns and formats on top are not checked), or `None` for any other
/// key. `meta_data` and `content` say whether their vocabularies' keywords are checked here,
/// and `content_strings` whether `contentEncoding` and `contentMediaType` are. Parsing checks
/// the same shapes (DESIGN.md, *Keyword values*).
fn metaschema_shape(
    key: &str,
    meta_data: bool,
    content: bool,
    content_strings: bool,
) -> Option<ValueShape> {
    match key {
        "$id" | "id" | "$schema" | "$anchor" | "$dynamicAnchor" | "$comment" => {
            Some(ValueShape::String)
        }
        "$recursiveAnchor" => Some(ValueShape::Boolean),
        "$vocabulary" => Some(ValueShape::BooleanMap),
        "$defs" | "definitions" => Some(ValueShape::SchemaMap),
        "title" | "description" if meta_data => Some(ValueShape::String),
        "deprecated" | "readOnly" | "writeOnly" if meta_data => Some(ValueShape::Boolean),
        "examples" if meta_data => Some(ValueShape::Array),
        "contentEncoding" | "contentMediaType" if content_strings => Some(ValueShape::String),
        "contentSchema" if content => Some(ValueShape::Schema),
        _ => None,
    }
}

/// Adds to `errors` each keyword of `source`, a schema object read in draft 3 (`dialect`), whose
/// value draft 3 refuses, with the words parsing has for it: they replace those of an error that
/// is there already. Parsing has checked every schema it knows to be one; a `$ref` may reach
/// another (under `definitions`, which draft 3 does not define).
fn check_draft3_values(
    source: Source<'_>,
    dialect: Dialect,
    errors: &mut Vec<(&'static str, &'static str)>,
) {
    let mut wrong = |keyword: &'static str, expected: &'static str| {
        let mut reported: bool = false;
        for (_, said) in errors.iter_mut().filter(|(name, _)| *name == keyword) {
            *said = expected;
            reported = true;
        }
        if !reported {
            errors.push((keyword, expected));
        }
    };
    let entries: Option<Box<dyn Iterator<Item = (&String, &Value)> + '_>> = match source {
        Source::Bool(_) => None,
        Source::Typed(s) => Some(Box::new(s.extensions.iter())),
        Source::Raw(o) => Some(Box::new(o.iter())),
    };
    for (key, value) in entries.into_iter().flatten() {
        if let Some(keyword) = dialect.keyword(key)
            && let Some(shape) = checked_shape(keyword, dialect, true)
        {
            let boolean_schemas: bool = takes_boolean_schemas(key, dialect);
            if !shape.fits_in(value, boolean_schemas) {
                wrong(keyword.name, shape.expected_in(boolean_schemas));
            }
        }
    }
    let are_boolean: bool = dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier;
    for (modifier, bound, expected) in boolean_bounds(dialect).into_iter().filter(|_| are_boolean) {
        let has_bound: bool = source.raw(bound).is_some()
            || matches!(source, Source::Typed(s) if match bound {
                "minimum" => s.minimum.is_some(),
                _ => s.maximum.is_some(),
            });
        if !has_bound && source.raw(modifier).is_some_and(Value::is_boolean) {
            wrong(modifier, expected);
        }
    }
    if let Source::Typed(s) = source {
        let boolean = |schema: &Schema| matches!(schema, Schema::Bool(_));
        if s.properties.values().any(boolean) {
            wrong("properties", ValueShape::SchemaMap.expected_in(false));
        }
        if s.items.as_ref().is_some_and(boolean) {
            wrong("items", ValueShape::SchemaOrSchemas.expected_in(false));
        }
        // Drafts 0 and 1 allow repeats.
        let distinct: bool = !dialect.before_draft2();
        if distinct && s.type_.is_some_and(TypeSet::repeats_a_name) {
            wrong("type", ValueShape::TypesOrSchemas { distinct }.expected());
        }
        if s.enum_values.as_ref().is_some_and(|values| {
            values.is_empty() || (distinct && number::first_duplicate(values).is_some())
        }) {
            wrong("enum", ValueShape::Values { distinct }.expected());
        }
    }
}

#[cfg(all(test, feature = "codegen"))]
thread_local! {
    /// How many schemas this thread has compiled: a test's measure of work that no other load on
    /// the machine changes.
    pub(crate) static COMPILED_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'r, 'a> Compiler<'r, 'a> {
    fn new(registry: &'r Registry<'a>) -> Self {
        let ref_targets: IntSet<(usize, Scope)> = registry
            .ref_targets()
            .map(|target| (Source::from_schema_ref(target.schema).key(), target.scope))
            .collect();
        Compiler {
            registry,
            nodes: Vec::new(),
            by_source: IntMap::default(),
            ref_targets,
            queue: Vec::new(),
            locations: vec![(usize::MAX, None)],
            location_bases: IntMap::default(),
            patterns: Vec::new(),
            pattern_ids: HashMap::new(),
            enums: Vec::new(),
            enum_ids: IntMap::default(),
            properties: Vec::new(),
            member_summaries: MemberSummaries::default(),
            shared_requires: HashMap::new(),
            facts: Vec::new(),
            sorted_maps: maps_are_sorted(),
            dynamic_names: BTreeSet::new(),
            uses_recursive_ref: false,
            uses_dynamic_scope: false,
            target_uris: IntMap::default(),
            user_formats: Vec::new(),
            content_codecs: ContentCodecs::default(),
            #[cfg(feature = "linear-regex")]
            regex_engine: RegexEngine::Ecma,
            #[cfg(feature = "linear-regex")]
            regex_size_limit: None,
            max_depth: DEPTH_LIMIT,
            max_errors: None,
            error_limit: DEFAULT_ERROR_LIMIT,
            custom_definitions: Vec::new(),
            custom_keywords: Vec::new(),
            errors: Vec::new(),
            #[cfg(feature = "codegen")]
            located: None,
            collect_annotations: false,
            annotations: IntMap::default(),
            defaults: IntMap::default(),
            chooses: false,
        }
    }

    fn compile(mut self) -> Result<CompiledSchema, CompileErrors> {
        let root_source: Source<'r> = Source::from_schema_ref(self.registry.root());
        let root: NodeId = self.node_for(root_source, self.registry.root_scope(), 0);
        self.finish(root)
    }

    /// See [`CompiledSchema::definition_errors`].
    #[cfg(feature = "codegen")]
    fn definition_errors(mut self) -> Option<CompileErrors> {
        let root: SchemaRef<'r> = self.registry.root();
        let scope: Scope = self.registry.root_scope();
        if let SchemaRef::Object(schema) = root {
            for (keyword, map) in [
                ("$defs", &schema.defs),
                ("definitions", &schema.definitions),
            ] {
                let holder: usize = self.child_location(0, Step::Key(keyword));
                for (key, definition) in map.iter().flatten() {
                    if let Schema::Object(definition) = definition {
                        let location: usize = self.child_location(holder, Step::Key(key));
                        let scope: Scope = self.registry.enter(scope, definition);
                        self.node_for(Source::Typed(definition), scope, location);
                    }
                }
            }
        }
        let root: NodeId = self.node_for(Source::from_schema_ref(root), scope, 0);
        self.finish(root).err()
    }

    /// See [`CompiledSchema::with_schema_entries`].
    #[cfg(feature = "codegen")]
    fn compile_schema_entries(
        mut self,
        entries: &[Vec<(&'r JsonSchema, Scope)>],
    ) -> Result<CompiledEntries, CompileErrors> {
        let nodes: Vec<Box<[NodeId]>> = entries
            .iter()
            .map(|entry| {
                entry
                    .iter()
                    .map(|&(schema, scope)| self.node_for(Source::Typed(schema), scope, 0))
                    .collect()
            })
            .collect();
        let root: NodeId = match nodes.iter().find_map(|ids| ids.first()) {
            Some(id) => *id,
            None => self.node_for(Source::Bool(true), self.registry.root_scope(), 0),
        };
        let compiled: CompiledSchema = self.finish(root)?;
        Ok((compiled, nodes))
    }

    /// See [`CompiledSchema::with_entries`].
    fn compile_entries(self, entries: &[&[&str]]) -> Result<CompiledEntries, CompileErrors> {
        self.compile_entries_with(entries, |_| {})
    }

    /// [`Compiler::compile_entries`], handing the compiler to `inspect` once every node is
    /// compiled.
    fn compile_entries_with(
        mut self,
        entries: &[&[&str]],
        inspect: impl FnOnce(&Compiler<'r, 'a>),
    ) -> Result<CompiledEntries, CompileErrors> {
        self.chooses = true;
        let scope: Scope = self.registry.root_scope();
        let mut nodes: Vec<Box<[NodeId]>> = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut ids: Vec<NodeId> = Vec::with_capacity(entry.len());
            for uri in *entry {
                match self.registry.resolve(scope, uri) {
                    Ok(resolved) => {
                        let location: usize = self.target_location(resolved.pointer);
                        let source: Source<'r> = Source::from_schema_ref(resolved.schema);
                        let id: NodeId = self.node_for(source, resolved.scope, location);
                        self.record_target_uri(id, source, resolved.scope, resolved.pointer);
                        ids.push(id);
                    }
                    Err(_) => self.errors.push(CompileError::UnknownRef {
                        location: String::new(),
                        ref_str: (*uri).to_string(),
                    }),
                }
            }
            nodes.push(ids.into_boxed_slice());
        }
        let root: NodeId = match nodes.iter().find_map(|ids| ids.first()) {
            Some(id) => *id,
            None => self.node_for(Source::Bool(true), scope, 0),
        };
        let compiled: CompiledSchema = self.finish_with(root, inspect)?;
        Ok((compiled, nodes))
    }

    /// Compiles every queued node (and the dynamic targets they need) into the schema rooted at
    /// `root`.
    fn finish(self, root: NodeId) -> Result<CompiledSchema, CompileErrors> {
        self.finish_with(root, |_| {})
    }

    /// [`Compiler::finish`], handing the compiler to `inspect` once every node is compiled.
    fn finish_with(
        mut self,
        root: NodeId,
        inspect: impl FnOnce(&Compiler<'r, 'a>),
    ) -> Result<CompiledSchema, CompileErrors> {
        let mut dynamic_anchors: HashMap<Scope, Vec<(Box<str>, NodeId)>> = HashMap::new();
        let mut recursive_anchors: HashMap<Scope, NodeId> = HashMap::new();
        // Nodes with an `anyOf` / `oneOf`, found while each is fresh, for the discriminators.
        let mut unions: Vec<NodeId> = Vec::new();
        loop {
            while let Some(pending) = self.queue.pop() {
                let node: Node = self.compile_node(&pending);
                if node
                    .keywords
                    .iter()
                    .any(|k| matches!(k, Keyword::AnyOf(_) | Keyword::OneOf(_)))
                {
                    unions.push(pending.id);
                }
                self.nodes[pending.id.index()] = Some(node);
            }
            // Dynamic targets in every resource the compiled nodes sit in; compiling them can
            // reach more resources, so repeat until nothing is added.
            let added: bool =
                self.add_dynamic_targets(&mut dynamic_anchors, &mut recursive_anchors);
            if !added {
                break;
            }
        }
        if let Some(errors) = ErrorList::from_vec(std::mem::take(&mut self.errors)) {
            return Err(errors);
        }
        inspect(&self);
        let nodes: Box<[Node]> = self.nodes.into_iter().flatten().collect();
        let mut compiled: CompiledSchema = CompiledSchema {
            nodes,
            root,
            patterns: self.patterns,
            enum_display: self.enums.iter().map(|_| OnceLock::new()).collect(),
            enums: self.enums.into_boxed_slice(),
            properties: self.properties.into_boxed_slice(),
            dynamic_anchors,
            recursive_anchors,
            uses_dynamic_scope: self.uses_dynamic_scope,
            sorted_maps: self.sorted_maps,
            target_uris: self.target_uris,
            user_formats: self.user_formats.into_boxed_slice(),
            custom_keywords: self.custom_keywords.into_boxed_slice(),
            has_unions: !unions.is_empty(),
            requires_schemas: false,
            remembers: false,
            max_depth: self.max_depth,
            max_errors: self.max_errors,
            error_limit: self.error_limit,
            annotations: self.annotations,
            defaults: self.defaults,
            mutations: Mutations::default(),
            plan: None,
        };
        compiled.add_discriminators(&unions);
        let nodes: &mut [Node] = &mut compiled.nodes;
        mark_union_leaves(nodes, &unions);
        // Again after the arrays, for the references to those.
        mark_reference_leaves(nodes);
        mark_array_leaves(nodes);
        mark_reference_leaves(nodes);
        mark_bounded(nodes, &compiled.enums, &compiled.patterns);
        compiled.requires_schemas = recursion::mark_requires_loops(&mut compiled);
        let shape: Option<recursion::Shape> = recursion::analyse(&mut compiled);
        compiled.plan =
            shape.and_then(|shape| super::plan::Plan::build(&compiled, shape, self.chooses));
        if let Some(plan) = &compiled.plan {
            plan.number_tables(&mut compiled.nodes);
        }
        Ok(compiled)
    }

    /// Queues the dynamic-anchor and recursive-anchor targets of every resource compiled so far
    /// that are not known yet. Returns whether any was queued.
    fn add_dynamic_targets(
        &mut self,
        dynamic_anchors: &mut HashMap<Scope, Vec<(Box<str>, NodeId)>>,
        recursive_anchors: &mut HashMap<Scope, NodeId>,
    ) -> bool {
        if !self.uses_dynamic_scope {
            return false;
        }
        let scopes: BTreeSet<Scope> = self.nodes.iter().flatten().map(|n| n.scope).collect();
        let names: Vec<&'r str> = self.dynamic_names.iter().copied().collect();
        let mut added: bool = false;
        for scope in scopes {
            for name in &names {
                let known: bool = dynamic_anchors
                    .get(&scope)
                    .is_some_and(|anchors| anchors.iter().any(|(n, _)| **n == **name));
                if known || !self.registry.has_dynamic_anchor(scope, name) {
                    continue;
                }
                if let Ok(resolved) = self.registry.resolve(scope, &format!("#{name}")) {
                    let location: usize = self.target_location(resolved.pointer);
                    let source: Source<'r> = Source::from_schema_ref(resolved.schema);
                    let id: NodeId = self.node_for(source, resolved.scope, location);
                    self.record_target_uri(id, source, resolved.scope, resolved.pointer);
                    dynamic_anchors
                        .entry(scope)
                        .or_default()
                        .push((Box::from(*name), id));
                    added = true;
                }
            }
            if self.uses_recursive_ref
                && !recursive_anchors.contains_key(&scope)
                && let Ok(resolved) = self.registry.resolve(scope, "#")
                && self.registry.has_recursive_anchor(&resolved)
                && let SchemaRef::Object(root) = resolved.schema
            {
                let location: usize = self.target_location(resolved.pointer);
                let id: NodeId = self.node_for(Source::Typed(root), resolved.scope, location);
                self.record_target_uri(id, Source::Typed(root), resolved.scope, resolved.pointer);
                recursive_anchors.insert(scope, id);
                added = true;
            }
        }
        added
    }

    /// A location entry for a `$ref` target at `pointer` in its document.
    fn target_location(&mut self, pointer: &'r [String]) -> usize {
        let entry: usize = self.locations.len();
        self.locations.push((usize::MAX, None));
        self.location_bases.insert(entry, pointer);
        entry
    }

    fn child_location(&mut self, parent: usize, step: Step<'r>) -> usize {
        self.locations.push((parent, Some(step)));
        self.locations.len() - 1
    }

    /// The JSON Pointer of a location entry.
    fn location_string(&self, entry: usize) -> String {
        JsonPointer::from(self.location_segments(entry)).to_string()
    }

    /// The JSON Pointer segments of a location entry, from its document's root.
    fn location_segments(&self, mut entry: usize) -> Vec<String> {
        let mut steps: Vec<String> = Vec::new();
        let mut base: &[String] = &[];
        while entry != usize::MAX {
            let (parent, step) = self.locations[entry];
            match step {
                Some(Step::Key(key)) => steps.push(key.to_string()),
                Some(Step::Index(index)) => steps.push(index.to_string()),
                None => {
                    if let Some(pointer) = self.location_bases.get(&entry) {
                        base = pointer;
                    }
                }
            }
            entry = parent;
        }
        let mut segments: Vec<String> = base.to_vec();
        segments.extend(steps.into_iter().rev());
        segments
    }

    /// When recording, records the boolean schema `source` at `location`. Its node serves every
    /// place it is written; a schema object has one place, recorded where its node is compiled.
    #[cfg(feature = "codegen")]
    fn locate(&mut self, source: Source<'r>, scope: Scope, location: usize) {
        if let (Source::Bool(_), Some(located)) = (source, &mut self.located) {
            located.push((scope, location, None));
        }
    }

    /// The node for `source` in `scope`, queueing it when it is new.
    fn node_for(&mut self, source: Source<'r>, scope: Scope, location: usize) -> NodeId {
        let key: (usize, Scope) = (source.key(), scope);
        if let Some(id) = self.by_source.get(&key) {
            let id: NodeId = *id;
            #[cfg(feature = "codegen")]
            self.locate(source, scope, location);
            return id;
        }
        let id: NodeId = self.new_node(source, scope, location);
        self.by_source.insert(key, id);
        id
    }

    /// Queues `source` in `scope` as a new node.
    fn new_node(&mut self, source: Source<'r>, scope: Scope, location: usize) -> NodeId {
        #[cfg(feature = "codegen")]
        self.locate(source, scope, location);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a schema with more than u32::MAX nodes cannot be held in memory"
        )]
        let id: NodeId = NodeId(self.nodes.len() as u32);
        self.nodes.push(None);
        self.queue.push(Pending {
            id,
            source,
            scope,
            location,
        });
        id
    }

    fn compile_node(&mut self, pending: &Pending<'r>) -> Node {
        #[cfg(all(test, feature = "codegen"))]
        COMPILED_NODES.with(|count| count.set(count.get() + 1));
        let scope: Scope = match pending.source {
            Source::Bool(_) => pending.scope,
            Source::Typed(s) => self.registry.enter(pending.scope, s),
            Source::Raw(o) => self.registry.enter_raw(pending.scope, o),
        };
        if let Source::Bool(b) = pending.source {
            let keywords: Box<[Keyword]> = if b {
                Box::new([])
            } else {
                Box::new([Keyword::False])
            };
            return Node {
                keywords,
                scope,
                has_unevaluated: false,
                leaf_levels: u8::from(!b),
                only_type: None,
                chooses: false,
                bounded: false,
                remembers: false,
                table: NO_TABLE,
            };
        }
        let dialect: Dialect = self.registry.dialect(scope);
        let mut parts: Parts<'r> =
            self.read_parts(pending.source, dialect, scope, pending.location);
        let siblings_ignored: bool =
            parts.ref_.is_some() && dialect.ref_siblings == RefSiblings::Ignored;
        if siblings_ignored {
            parts = Parts {
                ref_: parts.ref_,
                ..Parts::default()
            };
        }
        #[cfg(feature = "codegen")]
        if let Some(located) = &mut self.located {
            let reading: Reading = Reading {
                dialect,
                ref_only: siblings_ignored,
            };
            located.push((pending.scope, pending.location, Some(reading)));
        }
        let mut keywords: Vec<Keyword> = self.lower(&parts, dialect, scope, pending.location);
        if !self.custom_definitions.is_empty() && !siblings_ignored {
            self.lower_custom(pending.source, pending.location, &mut keywords);
        }
        if self.collect_annotations && !siblings_ignored {
            let keywords: Vec<NodeAnnotation> = self.node_annotations(pending.source, dialect);
            let applicators: bool = matches!(
                dialect.spec_version,
                SpecVersion::Draft201909 | SpecVersion::Draft202012
            );
            if applicators || !keywords.is_empty() {
                self.annotations.insert(
                    pending.id,
                    NodeAnnotations {
                        keywords: keywords.into_boxed_slice(),
                        applicators,
                    },
                );
            }
        }
        if !siblings_ignored && let Some(value) = default_of(pending.source) {
            self.defaults.insert(pending.id, value);
        }
        let has_unevaluated: bool = keywords.iter().any(|k| {
            matches!(
                k,
                Keyword::UnevaluatedProperties(_) | Keyword::UnevaluatedItems(_)
            )
        });
        // A `pattern` that may refuse a string as over the memory limit is evaluated where the
        // limit's error can be reported, so its node is not a leaf.
        let leaf: bool = !keywords.is_empty()
            && keywords.iter().all(|keyword| {
                keyword.is_leaf()
                    && !matches!(keyword, Keyword::Pattern(id)
                        if self.patterns[id.0 as usize].may_exceed_limit())
            });
        let only_type: Option<(TypeSet, IntegerSemantics)> = match keywords.as_slice() {
            [
                Keyword::Type {
                    types,
                    integer_semantics,
                },
            ] => Some((*types, *integer_semantics)),
            _ => None,
        };
        Node {
            keywords: keywords.into_boxed_slice(),
            scope,
            has_unevaluated,
            leaf_levels: u8::from(leaf),
            only_type,
            chooses: false,
            bounded: false,
            remembers: false,
            table: NO_TABLE,
        }
    }

    /// The annotations of the schema object `source` in `dialect`, in key order: the annotation
    /// keywords (see [`CompiledSchemaBuilder::annotations`]) and the keywords the dialect does
    /// not know (other than custom keywords, which assert).
    fn node_annotations(&self, source: Source<'r>, dialect: Dialect) -> Vec<NodeAnnotation> {
        let typed: Value;
        let object: &Map<String, Value> = match source {
            Source::Bool(_) => return Vec::new(),
            Source::Raw(object) => object,
            Source::Typed(schema) => {
                typed = serde_json::to_value(schema).unwrap_or(Value::Null);
                match &typed {
                    Value::Object(object) => object,
                    _ => return Vec::new(),
                }
            }
        };
        // Every keyword the dialect does not define is an annotation (2019-09 core §6.5; the
        // annotation suite applies the rule to every draft). Of the ones it defines, the
        // meta-data and content keywords annotate; the content keywords only strings, and
        // `contentSchema` only beside `contentMediaType` (2020-12 validation §8.5).
        let version: SpecVersion = dialect.spec_version;
        let content: bool = !matches!(
            version,
            SpecVersion::Draft03
                | SpecVersion::Draft04
                | SpecVersion::Draft05
                | SpecVersion::Draft06
        );
        let content_schema: bool =
            matches!(version, SpecVersion::Draft201909 | SpecVersion::Draft202012);
        let mut annotations: Vec<NodeAnnotation> = Vec::new();
        for (key, value) in object {
            let (annotates, strings_only): (bool, bool) = match key.as_str() {
                "title" | "description" | "default" | "format" | "examples" | "readOnly"
                | "writeOnly" | "deprecated" => (true, false),
                "contentEncoding" | "contentMediaType" if content => (true, true),
                "contentSchema" if content_schema => {
                    (object.contains_key("contentMediaType"), true)
                }
                name => (
                    dialect.keyword(name).is_none()
                        && !self.custom_definitions.iter().any(|c| &*c.name == name),
                    false,
                ),
            };
            if annotates {
                annotations.push(NodeAnnotation {
                    keyword: key.as_str().into(),
                    value: value.clone(),
                    strings_only,
                });
            }
        }
        annotations
    }

    fn facts(&mut self, dialect: Dialect) -> DialectFacts {
        if let Some((_, facts)) = self.facts.iter().find(|(known, _)| *known == dialect) {
            return *facts;
        }
        let facts: DialectFacts = DialectFacts::of(dialect);
        self.facts.push((dialect, facts));
        facts
    }

    fn invalid(&mut self, location: usize, keyword: &str, expected: &'static str) {
        let location: String = self.location_string(location);
        self.errors.push(CompileError::InvalidKeywordValue {
            location,
            keyword: keyword.to_string(),
            expected,
        });
    }

    /// Reads every keyword of `source`, a schema of the resource `scope`, that `dialect` defines.
    #[expect(
        clippy::too_many_lines,
        reason = "one statement per keyword; splitting would scatter the keyword list"
    )]
    fn read_parts(
        &mut self,
        source: Source<'r>,
        dialect: Dialect,
        scope: Scope,
        location: usize,
    ) -> Parts<'r> {
        let defined = |name: &str| -> Option<&'static DialectKeyword> { dialect.keyword(name) };
        let mut parts: Parts<'r> = Parts::default();
        let DialectFacts {
            applicators,
            assertions,
            unevaluated,
            tuple_items,
            ..
        } = self.facts(dialect);

        // Strict draft 3 has its own forms in place of `allOf`, `anyOf`, `oneOf`, `not` and
        // `multipleOf`, and the typed fields of those count when they hold the forms.
        let strict_draft3: bool = dialect.strict_draft3();
        let typed_forms: bool = matches!(source, Source::Typed(s) if s.forms_of.is_some());
        let typed_lists: bool = !strict_draft3 || typed_forms;
        parts.draft3_names = strict_draft3 || typed_forms;

        // Keywords the typed model holds.
        if let Source::Typed(s) = source {
            parts.ref_ = s.ref_.as_deref();
            if assertions {
                parts.types = s.type_.filter(|_| defined("type").is_some());
                parts.const_value = s
                    .const_value
                    .as_ref()
                    .filter(|_| defined("const").is_some());
                parts.enum_values = s
                    .enum_values
                    .as_deref()
                    .filter(|_| defined("enum").is_some());
                parts.minimum = s.minimum.as_ref();
                parts.maximum = s.maximum.as_ref();
                parts.exclusive_minimum = s.exclusive_minimum.as_ref();
                parts.exclusive_maximum = s.exclusive_maximum.as_ref();
                parts.multiple_of = s
                    .multiple_of
                    .as_ref()
                    .filter(|_| typed_lists)
                    .map(Cow::Borrowed);
                parts.min_length = s.min_length;
                parts.max_length = s.max_length;
                parts.pattern = s.pattern.as_deref();
                parts.min_items = s.min_items;
                parts.max_items = s.max_items;
                parts.unique_items =
                    s.unique_items == Some(true) && defined("uniqueItems").is_some();
                parts.required = s.required.iter().flatten().map(String::as_str).collect();
            }
            parts.format = s.format.as_deref();
            if applicators {
                parts.properties = s
                    .properties
                    .iter()
                    .map(|(k, v)| (k.as_str(), Source::from_schema(v)))
                    .collect();
                parts.additional_properties =
                    s.additional_properties.as_ref().map(Source::from_schema);
                parts.items = s.items.as_ref().map(Source::from_schema);
                let list = |l: &'r Option<Vec<Schema>>| {
                    l.as_ref()
                        .map(|l| l.iter().map(Source::from_schema).collect::<Vec<_>>())
                };
                if typed_lists {
                    parts.all_of = list(&s.all_of);
                    parts.any_of = list(&s.any_of);
                }
                if !strict_draft3 {
                    parts.one_of = list(&s.one_of);
                }
            }
        }

        // Keywords read raw: every keyword of a raw object, the rest of a typed one. A typed
        // object built in code or read straight through serde keeps a keyword the model holds
        // in its extensions when the value is not of the field's type, so with extensions the
        // model's keywords are read there too (and refused there, the value being wrong).
        let is_raw: bool = matches!(source, Source::Raw(_));
        let raw_fields: bool =
            is_raw || matches!(source, Source::Typed(s) if !s.extensions.is_empty());
        // The schema's own keys first: on a typed schema they are usually absent, which skips
        // the keyword-table lookup.
        let get = |name: &str| -> Option<&'r Value> {
            source.raw(name).filter(|_| defined(name).is_some())
        };
        let mut errors: Vec<(&'static str, &'static str)> = Vec::new();
        let schema_at = |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
            get(name).and_then(|v| {
                let s: Option<Source<'r>> = Source::from_value(v);
                if s.is_none() {
                    errors.push((name, "a schema (an object or a boolean)"));
                }
                s
            })
        };
        let count_at = |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
            get(name).and_then(|v| {
                let n: Option<u64> = count(v);
                if n.is_none() {
                    errors.push((name, "a non-negative integer"));
                }
                n
            })
        };
        let map_at = |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
            get(name).map_or_else(Vec::new, |v| {
                let Value::Object(map) = v else {
                    errors.push((name, "an object whose values are schemas"));
                    return Vec::new();
                };
                map.iter()
                    .filter_map(|(k, v)| {
                        let s: Option<Source<'r>> = Source::from_value(v);
                        if s.is_none() {
                            errors.push((name, "an object whose values are schemas"));
                        }
                        s.map(|s| (k.as_str(), s))
                    })
                    .collect()
            })
        };
        let list_at = |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
            get(name).map(|v| {
                let Value::Array(items) = v else {
                    errors.push((name, "an array of schemas"));
                    return Vec::new();
                };
                items
                    .iter()
                    .filter_map(|item| {
                        let s: Option<Source<'r>> = Source::from_value(item);
                        if s.is_none() {
                            errors.push((name, "an array of schemas"));
                        }
                        s
                    })
                    .collect()
            })
        };

        let string_at = |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
            get(name).and_then(|v| {
                let s: Option<&'r str> = v.as_str();
                if s.is_none() {
                    errors.push((name, "a string"));
                }
                s
            })
        };

        parts.dynamic_ref = string_at("$dynamicRef", &mut errors);
        parts.recursive_ref = string_at("$recursiveRef", &mut errors);
        if raw_fields {
            // The metaschemas of drafts 0 to 2 give `$ref` no type.
            parts.ref_ = if dialect.before_draft3() {
                get("$ref").and_then(Value::as_str)
            } else {
                string_at("$ref", &mut errors)
            }
            .or(parts.ref_);
            parts.format = string_at("format", &mut errors).or(parts.format);
        }
        if dialect.content_mode == ContentMode::Assertion {
            parts.content_encoding = string_at("contentEncoding", &mut errors);
            parts.content_media_type = string_at("contentMediaType", &mut errors);
        }
        // The keywords nothing above reads (identifiers, anchors and annotations) still have
        // the type their draft's metaschema gives them; the typed model checks the ones it
        // holds when it parses.
        let entries: Option<Box<dyn Iterator<Item = (&'r String, &'r Value)> + 'r>> = match source {
            Source::Bool(_) => None,
            Source::Typed(s) if s.extensions.is_empty() => None,
            Source::Typed(s) => Some(Box::new(s.extensions.iter())),
            Source::Raw(o) => Some(Box::new(o.iter())),
        };
        let meta_data: bool = dialect.vocabulary_active(VocabularyKind::MetaData);
        let content: bool = dialect.vocabulary_active(VocabularyKind::Content);
        // Asserted, the content strings are read (and checked) above.
        let content_strings: bool = content && dialect.content_mode != ContentMode::Assertion;
        for (key, value) in entries.into_iter().flatten() {
            let Some(shape) = metaschema_shape(key, meta_data, content, content_strings) else {
                continue;
            };
            // The metaschemas of drafts 0 to 2 give the identifiers no type.
            let untyped: bool = dialect.before_draft3() && matches!(key.as_str(), "id" | "$schema");
            if let Some(keyword) = defined(key)
                && !untyped
                && !shape.fits(value)
            {
                errors.push((keyword.name, shape.expected()));
            }
        }
        if assertions {
            parts.min_properties = count_at("minProperties", &mut errors);
            parts.max_properties = count_at("maxProperties", &mut errors);
            parts.min_contains = count_at("minContains", &mut errors);
            parts.max_contains = count_at("maxContains", &mut errors);
            if let Some(v) = get("dependentRequired") {
                match dependent_required(v) {
                    Some(list) => parts.dependent_required.extend(list),
                    None => errors.push((
                        "dependentRequired",
                        "an object whose values are arrays of strings",
                    )),
                }
            }
            if raw_fields {
                let type_names: Option<&'r Value> = get("type")
                    .filter(|types| !(is_raw && strict_draft3 && draft3::is_union(types, dialect)));
                match type_names.map(TypeSet::deserialize) {
                    Some(Ok(types)) => parts.types = Some(types),
                    // Draft 3's `type` has a check of its own ([`check_draft3_values`]).
                    Some(Err(_)) if dialect.draft3_forms() => {}
                    Some(Err(_)) => errors.push(("type", "a type name or an array of type names")),
                    None => {}
                }
                parts.const_value = get("const").or(parts.const_value);
                match get("enum") {
                    Some(Value::Array(values)) => parts.enum_values = Some(values),
                    Some(_) => errors.push(("enum", "an array")),
                    None => {}
                }
                let number =
                    |name: &'static str, errors: &mut Vec<(&'static str, &'static str)>| {
                        get(name).and_then(|v| {
                            let n: Option<&'r Number> = v.as_number();
                            if n.is_none() {
                                errors.push((name, "a number"));
                            }
                            n
                        })
                    };
                parts.minimum = number("minimum", &mut errors).or(parts.minimum);
                parts.maximum = number("maximum", &mut errors).or(parts.maximum);
                parts.multiple_of = number("multipleOf", &mut errors)
                    .map(Cow::Borrowed)
                    .or(parts.multiple_of);
                if strict_draft3 {
                    parts.multiple_of = get("divisibleBy")
                        .filter(|divisor| draft3::is_divisor(divisor))
                        .and_then(Value::as_number)
                        .map(Cow::Borrowed)
                        .or_else(|| {
                            get("maxDecimal")
                                .and_then(draft3::decimal_step)
                                .map(Cow::Owned)
                        })
                        .or(parts.multiple_of);
                }
                let boolean_bounds: bool =
                    dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier;
                for (modifier, bound, exclusive) in [
                    (
                        "exclusiveMinimum",
                        &mut parts.minimum,
                        &mut parts.exclusive_minimum,
                    ),
                    (
                        "exclusiveMaximum",
                        &mut parts.maximum,
                        &mut parts.exclusive_maximum,
                    ),
                ] {
                    match get(modifier) {
                        Some(Value::Number(n)) => *exclusive = Some(n),
                        // Draft 4: `true` makes its bound exclusive; `false`, or either alone,
                        // changes nothing (validation §5.1.2, §5.1.3).
                        Some(Value::Bool(true)) if boolean_bounds => {
                            if let Some(n) = bound.take() {
                                *exclusive = Some(n);
                            }
                        }
                        Some(Value::Bool(false)) if boolean_bounds => {}
                        Some(_) if boolean_bounds => errors.push((modifier, "a boolean")),
                        Some(_) => errors.push((modifier, "a number")),
                        None => {}
                    }
                }
                if get("minimumCanEqual") == Some(&Value::Bool(false)) {
                    parts.exclusive_minimum = parts.minimum.take().or(parts.exclusive_minimum);
                }
                if get("maximumCanEqual") == Some(&Value::Bool(false)) {
                    parts.exclusive_maximum = parts.maximum.take().or(parts.exclusive_maximum);
                }
                parts.min_length = count_at("minLength", &mut errors).or(parts.min_length);
                parts.max_length = count_at("maxLength", &mut errors).or(parts.max_length);
                parts.min_items = count_at("minItems", &mut errors).or(parts.min_items);
                parts.max_items = count_at("maxItems", &mut errors).or(parts.max_items);
                parts.pattern = string_at("pattern", &mut errors).or(parts.pattern);
                match get("uniqueItems") {
                    Some(Value::Bool(unique)) => parts.unique_items = *unique,
                    Some(_) => errors.push(("uniqueItems", "a boolean")),
                    None => {}
                }
                match get("required") {
                    // Strict draft 3's is read by the schema that holds this one as a property.
                    Some(_) if strict_draft3 => {}
                    Some(v) => match strings(v) {
                        Some(names) => parts.required = names,
                        None => errors.push(("required", "an array of strings")),
                    },
                    None => {}
                }
            }
        }
        if applicators {
            parts.pattern_properties = map_at("patternProperties", &mut errors);
            parts.property_names = schema_at("propertyNames", &mut errors);
            parts.dependent_schemas = map_at("dependentSchemas", &mut errors);
            let dependencies_shape: &'static str =
                "an object whose values are schemas or arrays of strings";
            match get("dependencies") {
                Some(Value::Object(map)) => {
                    for (name, value) in map {
                        if let Some(s) = Source::from_value(value) {
                            parts.dependencies_schemas.push((name.as_str(), s));
                        } else if let Some(names) = strings(value) {
                            if assertions {
                                parts.dependencies_required.push((name.as_str(), names));
                            }
                        } else {
                            errors.push(("dependencies", dependencies_shape));
                        }
                    }
                }
                Some(_) => errors.push(("dependencies", dependencies_shape)),
                None => {}
            }
            parts.contains = schema_at("contains", &mut errors);
            parts.not = schema_at("not", &mut errors);
            parts.if_ = schema_at("if", &mut errors);
            parts.then = schema_at("then", &mut errors);
            parts.else_ = schema_at("else", &mut errors);
            if raw_fields {
                if is_raw || get("properties").is_some() {
                    parts.properties = map_at("properties", &mut errors);
                }
                parts.additional_properties =
                    schema_at("additionalProperties", &mut errors).or(parts.additional_properties);
                parts.all_of = list_at("allOf", &mut errors).or(parts.all_of.take());
                parts.any_of = list_at("anyOf", &mut errors).or(parts.any_of.take());
                parts.one_of = list_at("oneOf", &mut errors).or(parts.one_of.take());
                if strict_draft3 {
                    let forms: Draft3Forms<'r> = Draft3Forms::read(&get, is_raw, dialect);
                    parts.all_of = forms.extends.or(parts.all_of.take());
                    parts.any_of = forms.union.or(parts.any_of.take());
                    parts.disallow = forms.disallow;
                }
                if dialect.before_draft3() {
                    parts.disallowed_types = get("disallow").and_then(Disallowed::read);
                    parts.own_requires = get("requires").and_then(Value::as_object);
                }
            }
            // `items`: 2020-12 splits the tuple form out as `prefixItems`; earlier drafts take
            // an array (with `additionalItems` for the rest) or one schema.
            let items_value: Option<&'r Value> = get("items");
            if tuple_items && let Some(Value::Array(_)) = items_value {
                parts.tuple_form = true;
                parts.prefix_items = list_at("items", &mut errors).unwrap_or_default();
                // Before draft 3, `additionalProperties` covers the items after the tuple too
                // (draft-02 §5.3).
                parts.items = if dialect.before_draft3() {
                    parts.additional_properties
                } else {
                    schema_at("additionalItems", &mut errors)
                };
            } else {
                if is_raw {
                    parts.items = schema_at("items", &mut errors);
                } else if items_value.is_some() {
                    // A 2020-12 `items` array: not a schema.
                    errors.push(("items", "a schema (an object or a boolean)"));
                }
                if !tuple_items {
                    parts.prefix_items = list_at("prefixItems", &mut errors).unwrap_or_default();
                }
            }
        }
        if unevaluated {
            parts.unevaluated_properties = schema_at("unevaluatedProperties", &mut errors);
            parts.unevaluated_items = schema_at("unevaluatedItems", &mut errors);
        }
        if dialect.draft3_forms() {
            self.read_member_forms(&mut parts, is_raw, dialect, scope);
            check_draft3_values(source, dialect, &mut errors);
        }
        for (keyword, expected) in errors {
            self.invalid(location, keyword, expected);
        }
        parts
    }

    /// Reads into `parts`, those of an object read in `dialect` (a draft from 0 to 3) in the
    /// resource `scope`, what its member schemas say of the object itself: which properties it
    /// must have, and the `requires` of drafts 0 to 2. A typed object lists its required
    /// properties already, but for those that leave it to another schema (see
    /// [`draft3::is_required_property`]).
    fn read_member_forms(
        &mut self,
        parts: &mut Parts<'r>,
        is_raw: bool,
        dialect: Dialect,
        scope: Scope,
    ) {
        let members = parts
            .properties
            .iter()
            .map(|(name, source)| (Some(*name), *source))
            .chain(parts.additional_properties.map(|source| (None, source)));
        for (property, source) in members {
            let scope: Scope = source.enter(self.registry, scope);
            let own: Dialect = self.registry.dialect(scope);
            let others: draft3::Others = source.others(own);
            let stated: Option<bool> =
                draft3::is_required_property(own, dialect, others, |keyword| source.raw(keyword));
            let mut required: bool = is_raw && dialect.strict_draft3() && stated == Some(true);
            if own.before_draft3() {
                let summary: MemberSummary = self.member_summaries.of(self.registry, source, scope);
                required |= stated.is_none() && summary.optional != Some(true);
                if summary.requires {
                    let found: Vec<MemberRequires<'r>> = self.member_requires(source, scope);
                    parts.requires.extend(
                        found
                            .into_iter()
                            .map(|found| RequiresPart { property, found }),
                    );
                }
            }
            if let Some(name) = property
                && required
            {
                parts.required.push(name);
            }
        }
    }

    /// Every `requires` that holds for the object whose member has the schema `source`, in the
    /// resource `scope`: its own and those of the schemas that speak for it (see
    /// [`MemberSummaries`]). What lies behind the first `$ref` is searched once for all the
    /// members that get there by the same steps.
    fn member_requires(&mut self, source: Source<'r>, scope: Scope) -> Vec<MemberRequires<'r>> {
        let mut own: Vec<MemberRequires<'r>> = Vec::new();
        let mut path: Vec<StandsFor> = Vec::new();
        let mut at: (Source<'r>, Scope) = (source, scope);
        loop {
            at.1 = at.0.enter(self.registry, at.1);
            if let Some(ref_str) = at.0.reference() {
                let Ok(resolved) = self.registry.resolve(at.1, ref_str) else {
                    return own;
                };
                path.push(StandsFor::Ref);
                let target: Source<'r> = Source::from_schema_ref(resolved.schema);
                let from: ReferencedFrom = (path, target.key(), resolved.scope);
                if !self.shared_requires.contains_key(&from) {
                    let found: Vec<MemberRequires<'r>> =
                        self.search_requires(target, resolved.scope, &from.0, resolved.pointer);
                    self.shared_requires.insert(from.clone(), found);
                }
                // A circle leads back to those the member has itself.
                let count: usize = own.len();
                for found in &self.shared_requires[&from] {
                    if !own[..count]
                        .iter()
                        .any(|own| std::ptr::eq(own.value, found.value) && own.scope == found.scope)
                    {
                        own.push(found.clone());
                    }
                }
                return own;
            }
            let mut bases = self.bases_with_requires(at.0, at.1).into_iter();
            let (Some((index, base)), None) = (bases.next(), bases.next()) else {
                return self.search_requires(source, scope, &[], &[]);
            };
            if let Some(value) = at.0.raw("requires") {
                own.push(MemberRequires {
                    value,
                    scope: at.1,
                    path: path.as_slice().into(),
                    target: &[],
                });
            }
            path.push(StandsFor::Base(index));
            at.0 = base;
        }
    }

    /// The schemas `source`, read in the resource `scope`, extends that have a `requires` or lead
    /// to one, each with its index.
    fn bases_with_requires(&self, source: Source<'r>, scope: Scope) -> Vec<(u32, Source<'r>)> {
        (0..)
            .zip(source.bases())
            .filter(|(_, base)| {
                self.member_summaries
                    .of(self.registry, *base, scope)
                    .requires
            })
            .collect()
    }

    /// Every `requires` of `source`, met in the resource `scope`, and of the schemas that speak
    /// for it. `before` leads to `source`, whose place is `target` when its last step is a `$ref`.
    /// A schema that several lead to is read once, so circles end; compiling or evaluating the
    /// schema reports them, and the `$ref`s that lead nowhere.
    fn search_requires(
        &self,
        source: Source<'r>,
        scope: Scope,
        before: &[StandsFor],
        target: &'r [String],
    ) -> Vec<MemberRequires<'r>> {
        let mut found: Vec<MemberRequires<'r>> = Vec::new();
        let mut seen: IntSet<(usize, Scope)> = IntSet::default();
        // Each step taken, with the position of the one before it.
        let mut steps: Vec<(Option<usize>, StandsFor)> = Vec::new();
        let mut stack: Vec<(Source<'r>, Scope, Option<usize>, &'r [String])> =
            vec![(source, scope, None, target)];
        while let Some((source, scope, last, target)) = stack.pop() {
            let scope: Scope = source.enter(self.registry, scope);
            if !seen.insert((source.key(), scope))
                || !self
                    .member_summaries
                    .of(self.registry, source, scope)
                    .requires
            {
                continue;
            }
            if let Some(ref_str) = source.reference() {
                if let Ok(resolved) = self.registry.resolve(scope, ref_str) {
                    steps.push((last, StandsFor::Ref));
                    stack.push((
                        Source::from_schema_ref(resolved.schema),
                        resolved.scope,
                        Some(steps.len() - 1),
                        resolved.pointer,
                    ));
                }
                continue;
            }
            if let Some(value) = source.raw("requires") {
                let mut path: Vec<StandsFor> =
                    std::iter::successors(last, |position: &usize| steps[*position].0)
                        .map(|position: usize| steps[position].1)
                        .collect();
                path.extend(before.iter().rev());
                path.reverse();
                found.push(MemberRequires {
                    value,
                    scope,
                    path: path.into(),
                    target,
                });
            }
            for (index, base) in self.bases_with_requires(source, scope).into_iter().rev() {
                steps.push((last, StandsFor::Base(index)));
                stack.push((base, scope, Some(steps.len() - 1), target));
            }
        }
        found
    }

    /// Compiles `pattern`, written under `keyword` of the schema at `location` (`pattern`, or
    /// `patternProperties` with the pattern as the key), interning it.
    fn intern_pattern(
        &mut self,
        pattern: &'r str,
        keyword: &'static str,
        location: usize,
    ) -> Option<RegexId> {
        if let Some(id) = self.pattern_ids.get(pattern) {
            return Some(*id);
        }
        let compiled: Result<Matcher, String> = match ecma_regex::compile(pattern) {
            #[cfg(feature = "linear-regex")]
            Ok(ecma) if self.regex_engine == RegexEngine::Linear => linear_regex::compile(
                pattern,
                self.regex_size_limit
                    .unwrap_or(linear_regex::DEFAULT_SIZE_LIMIT),
            )
            .map(|regex| Matcher::Linear {
                simple: ecma.into_simple(),
                regex,
            }),
            Ok(regex) => Ok(Matcher::Ecma(regex)),
            Err(error) => Err(error.to_string()),
        };
        match compiled {
            Ok(regex) => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "fewer than u32::MAX distinct patterns fit in memory"
                )]
                let id: RegexId = RegexId(self.patterns.len() as u32);
                self.patterns.push(Pattern {
                    source: Arc::from(pattern),
                    regex,
                });
                self.pattern_ids.insert(pattern, id);
                Some(id)
            }
            Err(error) => {
                let mut entry: usize = self.child_location(location, Step::Key(keyword));
                if keyword == "patternProperties" {
                    entry = self.child_location(entry, Step::Key(pattern));
                }
                let location: String = self.location_string(entry);
                self.errors.push(CompileError::InvalidPattern {
                    location,
                    pattern: pattern.to_string(),
                    reason: error,
                });
                None
            }
        }
    }

    /// The id of the `enum` list `values`, interning it: schemas often repeat one list (a
    /// shared vocabulary of names in every definition), and it is kept once. Lists are shared
    /// only when equal value for value as written (`1` and `1.0` are not), so error messages
    /// show each list exactly as its schema wrote it.
    fn intern_enum(&mut self, values: &[Value]) -> EnumId {
        let mut hasher: DefaultHasher = DefaultHasher::new();
        hasher.write_usize(values.len());
        for value in values {
            number::json_hash(value, &mut hasher);
        }
        let hash: u64 = hasher.finish();
        let candidates: &mut Vec<EnumId> = self.enum_ids.entry(hash).or_default();
        // Equal objects can be written in different key orders, which unsorted maps keep.
        let written = |list: &[Value]| serde_json::to_string(list).ok();
        if let Some(id) = candidates.iter().find(|id| {
            let interned: &[Value] = &self.enums[id.0 as usize].values;
            *interned == *values && (self.sorted_maps || written(interned) == written(values))
        }) {
            return *id;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fewer than u32::MAX distinct lists fit in memory"
        )]
        let id: EnumId = EnumId(self.enums.len() as u32);
        candidates.push(id);
        self.enums.push(EnumList::new(values.into()));
        id
    }

    /// Queues a subschema found under `keyword` (and `step`) of the schema at `location`.
    fn child(&mut self, child: Child<'r>, scope: Scope, location: usize) -> NodeId {
        let (source, keyword, step) = child;
        let mut entry: usize = self.child_location(location, Step::Key(keyword));
        if let Some(step) = step {
            entry = self.child_location(entry, step);
        }
        // A subschema no reference targets is reached only from its parent, which is compiled
        // once: it needs no entry in `by_source`.
        let key: (usize, Scope) = (source.key(), scope);
        if matches!(source, Source::Bool(_)) || self.ref_targets.contains(&key) {
            self.node_for(source, scope, entry)
        } else {
            self.new_node(source, scope, entry)
        }
    }

    /// Resolves a reference written in `scope` to its node.
    fn reference(&mut self, ref_str: &'r str, scope: Scope, location: usize) -> Option<NodeId> {
        let Ok(resolved) = self.registry.resolve(scope, ref_str) else {
            let location: String = self.location_string(location);
            self.errors.push(CompileError::UnknownRef {
                location,
                ref_str: ref_str.to_string(),
            });
            return None;
        };
        let entry: usize = self.target_location(resolved.pointer);
        let source: Source<'r> = Source::from_schema_ref(resolved.schema);
        // Drafts 0 to 3 have no boolean schemas. A document that is one is refused when it is read.
        if matches!(source, Source::Bool(_))
            && self.registry.dialect(resolved.scope).draft3_forms()
            && let Some((key, holder)) = resolved.pointer.split_last()
        {
            let error: CompileError = CompileError::InvalidKeywordValue {
                location: JsonPointer::from(holder.to_vec()).to_string(),
                keyword: key.clone(),
                // The keyword itself may take a boolean (`additionalProperties`).
                expected: match self.registry.dialect(resolved.scope).spec_version {
                    SpecVersion::Draft00 => {
                        "a schema (an object), since a \"$ref\" leads to it: a boolean is not a draft 0 schema"
                    }
                    SpecVersion::Draft01 => {
                        "a schema (an object), since a \"$ref\" leads to it: a boolean is not a draft 1 schema"
                    }
                    SpecVersion::Draft02 => {
                        "a schema (an object), since a \"$ref\" leads to it: a boolean is not a draft 2 schema"
                    }
                    _ => {
                        "a schema (an object), since a \"$ref\" leads to it: a boolean is not a draft 3 schema"
                    }
                },
            };
            // Several references may name it.
            if !self.errors.contains(&error) {
                self.errors.push(error);
            }
            return None;
        }
        let id: NodeId = self.node_for(source, resolved.scope, entry);
        self.record_target_uri(id, source, resolved.scope, resolved.pointer);
        Some(id)
    }

    /// Records the canonical URI of the reference target `id` (see
    /// [`CompiledSchema::target_uris`]), once per target.
    fn record_target_uri(
        &mut self,
        id: NodeId,
        source: Source<'r>,
        scope: Scope,
        pointer: &'r [String],
    ) {
        if self.target_uris.contains_key(&id) {
            return;
        }
        // The target's own `$id`, if it has one, makes it the root of its resource.
        let scope: Scope = match source {
            Source::Bool(_) => scope,
            Source::Typed(s) => self.registry.enter(scope, s),
            Source::Raw(o) => self.registry.enter_raw(scope, o),
        };
        if let Some(uri) = self.registry.canonical_uri(scope, pointer) {
            self.target_uris.insert(id, Arc::from(uri));
        }
    }

    /// Lowers `parts` to keywords: assertions first (cheapest first), then the applicators,
    /// then `unevaluated*`, which reads the others' annotations.
    #[expect(
        clippy::too_many_lines,
        reason = "one statement per keyword, in evaluation order"
    )]
    fn lower(
        &mut self,
        parts: &Parts<'r>,
        dialect: Dialect,
        scope: Scope,
        location: usize,
    ) -> Vec<Keyword> {
        let mut out: Vec<Keyword> = Vec::new();
        if let Some(types) = parts.types {
            out.push(Keyword::Type {
                types,
                integer_semantics: dialect.integer_semantics,
            });
        }
        if let Some(value) = parts.const_value {
            out.push(Keyword::Const(Box::new(ConstValue::new(value.clone()))));
        }
        if let Some(values) = parts.enum_values {
            out.push(Keyword::Enum(self.intern_enum(values)));
        }
        let old_names: bool = dialect.before_draft3();
        let numbers: [NumericKeyword<'_>; 5] = [
            (parts.minimum, Keyword::Minimum, None),
            (parts.maximum, Keyword::Maximum, None),
            (
                parts.exclusive_minimum,
                Keyword::ExclusiveMinimum,
                old_names.then_some(Kw::MinimumCanEqual),
            ),
            (
                parts.exclusive_maximum,
                Keyword::ExclusiveMaximum,
                old_names.then_some(Kw::MaximumCanEqual),
            ),
            (
                parts.multiple_of.as_deref(),
                Keyword::MultipleOf,
                dialect.before_draft2().then_some(Kw::MaxDecimal),
            ),
        ];
        for (number, keyword, old_name) in numbers {
            if let Some(n) = number {
                let check: Keyword = keyword(n.clone());
                out.push(match old_name {
                    None => check,
                    Some(name) => Keyword::Renamed(Box::new(Renamed { check, name })),
                });
            }
        }
        out.extend(parts.min_length.map(Keyword::MinLength));
        out.extend(parts.max_length.map(Keyword::MaxLength));
        if let Some(pattern) = parts.pattern
            && let Some(id) = self.intern_pattern(pattern, "pattern", location)
        {
            out.push(Keyword::Pattern(id));
        }
        if let Some(name) = parts.format {
            self.lower_format(name, dialect, location, &mut out);
        }
        if let Some(content) = Content::lower(
            parts.content_encoding,
            parts.content_media_type,
            &self.content_codecs,
        ) {
            out.push(Keyword::Content(Box::new(content)));
        }
        out.extend(parts.min_items.map(Keyword::MinItems));
        out.extend(parts.max_items.map(Keyword::MaxItems));
        if parts.unique_items {
            out.push(Keyword::UniqueItems);
        }
        if !parts.required.is_empty() {
            let mut sorted: Vec<&str> = parts.required.clone();
            sorted.sort_unstable();
            sorted.dedup();
            out.push(Keyword::Required(Arc::new(Required {
                names: parts.required.iter().map(|n| Box::from(*n)).collect(),
                sorted: sorted.into_iter().map(Box::from).collect(),
                in_walk: false,
            })));
        }
        out.extend(parts.min_properties.map(Keyword::MinProperties));
        out.extend(parts.max_properties.map(Keyword::MaxProperties));
        let facts: DialectFacts = self.facts(dialect);
        let required_lists: [(&DependencyNames<'r>, Kw); 2] = [
            (&parts.dependent_required, Kw::DependentRequired),
            (&parts.dependencies_required, Kw::Dependencies),
        ];
        for (list, keyword) in required_lists {
            if !list.is_empty() {
                out.push(Keyword::DependentRequired {
                    dependencies: list
                        .iter()
                        .map(|(name, required)| {
                            (
                                Box::from(*name),
                                required.iter().map(|n| Box::from(*n)).collect(),
                            )
                        })
                        .collect(),
                    keyword,
                });
            }
        }

        // References.
        if let Some(ref_str) = parts.ref_
            && let Some(target) = self.reference(ref_str, scope, location)
        {
            out.push(Keyword::Ref {
                target,
                keyword: Kw::Ref,
                ref_str: Box::from(ref_str),
            });
        }
        if let Some(ref_str) = parts.dynamic_ref {
            out.extend(self.dynamic_ref(ref_str, scope, location));
        }
        if let Some(ref_str) = parts.recursive_ref
            && let Some(fallback) = self.reference(ref_str, scope, location)
        {
            let bookended: bool = self
                .registry
                .resolve(scope, ref_str)
                .is_ok_and(|target| self.registry.has_recursive_anchor(&target));
            if bookended {
                self.uses_recursive_ref = true;
                self.uses_dynamic_scope = true;
                out.push(Keyword::RecursiveRef {
                    fallback,
                    ref_str: Box::from(ref_str),
                });
            } else {
                out.push(Keyword::Ref {
                    target: fallback,
                    keyword: Kw::RecursiveRef,
                    ref_str: Box::from(ref_str),
                });
            }
        }

        // Object applicators.
        let mut known_patterns: Vec<RegexId> = Vec::new();
        let mut pattern_properties: Vec<(RegexId, NodeId)> = Vec::new();
        for (pattern, source) in &parts.pattern_properties {
            let id: Option<RegexId> = self.intern_pattern(pattern, "patternProperties", location);
            let node: NodeId = self.child(
                (*source, "patternProperties", Some(Step::Key(pattern))),
                scope,
                location,
            );
            if let Some(id) = id {
                known_patterns.push(id);
                pattern_properties.push((id, node));
            }
        }
        let mut properties: Vec<(Box<str>, NodeId)> = Vec::new();
        for (name, source) in &parts.properties {
            let node: NodeId = self.child(
                (*source, "properties", Some(Step::Key(name))),
                scope,
                location,
            );
            properties.push((Box::from(*name), node));
        }
        // The list is kept once and shared with `additionalProperties`, which skips its names.
        let properties: Option<PropertiesId> = (!properties.is_empty()).then(|| {
            properties.sort_by(|a, b| a.0.cmp(&b.0));
            properties.dedup_by(|a, b| a.0 == b.0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "fewer than u32::MAX lists fit in memory"
            )]
            let id: PropertiesId = PropertiesId(self.properties.len() as u32);
            self.properties.push(PropertyTable::new(properties));
            id
        });
        let closed: bool = matches!(parts.additional_properties, Some(Source::Bool(false)));
        // With patterns, a closed object's `additionalProperties` comes between the two.
        if let Some(id) = properties
            && (!closed || known_patterns.is_empty())
            && let Some(Keyword::Required(required)) = out.last_mut()
        {
            let table: &mut PropertyTable = &mut self.properties[id.0 as usize];
            if table.len() <= WALK_LIMIT
                && required.sorted.iter().all(|name| table.contains(name))
                && let Some(list) = Arc::get_mut(required)
            {
                list.in_walk = true;
                table.require(Arc::clone(required));
            }
        }
        match (parts.additional_properties, properties) {
            (Some(Source::Bool(false)), Some(id)) if known_patterns.is_empty() => {
                out.push(Keyword::ClosedProperties(id));
            }
            (Some(Source::Bool(false)), _) => {
                out.push(Keyword::NoAdditionalProperties(Box::new(KnownProperties {
                    names: properties,
                    patterns: known_patterns.clone().into_boxed_slice(),
                })));
                out.extend(properties.map(Keyword::Properties));
            }
            _ => out.extend(properties.map(Keyword::Properties)),
        }
        if !pattern_properties.is_empty() {
            out.push(Keyword::PatternProperties(
                pattern_properties.into_boxed_slice(),
            ));
        }
        let mut additional: Option<NodeId> = None;
        match parts.additional_properties {
            None | Some(Source::Bool(false)) => {}
            Some(source) => {
                let node: NodeId =
                    self.child((source, "additionalProperties", None), scope, location);
                additional = Some(node);
                out.push(Keyword::AdditionalProperties {
                    node,
                    known: Box::new(KnownProperties {
                        names: properties,
                        patterns: known_patterns.clone().into_boxed_slice(),
                    }),
                });
            }
        }
        if let Some(schema) = parts.own_requires {
            self.required_schema(schema, scope, location);
        }
        if !parts.requires.is_empty() {
            // A name that a member asks for itself and through what it extends is asked once.
            let mut named: HashSet<(Option<&str>, &str)> = HashSet::new();
            let requires: Box<[Requires]> = parts
                .requires
                .iter()
                .filter(|part| {
                    part.found
                        .value
                        .as_str()
                        .is_none_or(|name: &str| named.insert((part.property, name)))
                })
                .filter_map(|part| {
                    let known = || KnownProperties {
                        names: properties,
                        patterns: known_patterns.clone().into_boxed_slice(),
                    };
                    self.lower_requires(part, known, location)
                })
                .collect();
            if !requires.is_empty() {
                out.push(Keyword::Requires(requires));
            }
        }
        if let Some(source) = parts.property_names {
            let node: NodeId = self.child((source, "propertyNames", None), scope, location);
            out.push(Keyword::PropertyNames(node));
        }
        let schema_lists: [(&Vec<(&'r str, Source<'r>)>, Kw); 2] = [
            (&parts.dependent_schemas, Kw::DependentSchemas),
            (&parts.dependencies_schemas, Kw::Dependencies),
        ];
        for (list, keyword) in schema_lists {
            if list.is_empty() {
                continue;
            }
            let mut dependent: Vec<(Box<str>, NodeId)> = Vec::new();
            for (name, source) in list {
                let node: NodeId = self.child(
                    (*source, keyword.as_str(), Some(Step::Key(name))),
                    scope,
                    location,
                );
                dependent.push((Box::from(*name), node));
            }
            out.push(Keyword::DependentSchemas {
                dependencies: dependent.into_boxed_slice(),
                keyword,
            });
        }

        // Array applicators.
        let tuple_items: bool = facts.tuple_items;
        let (prefix_keyword, rest_keyword): (Kw, Kw) = if parts.tuple_form && old_names {
            (Kw::Items, Kw::AdditionalProperties)
        } else if parts.tuple_form {
            (Kw::Items, Kw::AdditionalItems)
        } else {
            (Kw::PrefixItems, Kw::Items)
        };
        let prefix: Vec<NodeId> = parts
            .prefix_items
            .iter()
            .enumerate()
            .map(|(i, source)| {
                self.child(
                    (*source, prefix_keyword.as_str(), Some(Step::Index(i))),
                    scope,
                    location,
                )
            })
            .collect();
        let rest: Option<NodeId> = match additional {
            // The one schema of drafts 0 to 2 for the members and the items nothing else covers.
            Some(node) if rest_keyword == Kw::AdditionalProperties => Some(node),
            _ => parts
                .items
                .map(|source| self.child((source, rest_keyword.as_str(), None), scope, location)),
        };
        match (prefix.is_empty(), rest) {
            (true, None) => {}
            (true, Some(rest)) => out.push(Keyword::Items {
                node: rest,
                keyword: rest_keyword,
            }),
            (false, rest) => out.push(Keyword::PrefixItems(Box::new(PrefixItems {
                prefix: prefix.into_boxed_slice(),
                rest,
                prefix_keyword,
                rest_keyword,
            }))),
        }
        if let Some(source) = parts.contains {
            let node: NodeId = self.child((source, "contains", None), scope, location);
            out.push(Keyword::Contains(Box::new(Contains {
                node,
                min: parts.min_contains.unwrap_or(1),
                max: parts.max_contains,
                annotates: !tuple_items,
                min_keyword: if parts.min_contains.is_some() {
                    Kw::MinContains
                } else {
                    Kw::Contains
                },
            })));
        }

        // In-place applicators.
        let (all_of, any_of): (&'static str, &'static str) = if parts.draft3_names {
            ("extends", "type")
        } else {
            ("allOf", "anyOf")
        };
        let lists: [ListKeyword<'_, 'r>; 3] = [
            (all_of, &parts.all_of, Keyword::AllOf),
            (any_of, &parts.any_of, |nodes| {
                Keyword::AnyOf(Union::boxed(nodes))
            }),
            ("oneOf", &parts.one_of, |nodes| {
                Keyword::OneOf(Union::boxed(nodes))
            }),
        ];
        for (keyword, list, make) in lists {
            if let Some(list) = list {
                let nodes: Vec<NodeId> = list
                    .iter()
                    .enumerate()
                    .map(|(i, source)| {
                        self.child((*source, keyword, Some(Step::Index(i))), scope, location)
                    })
                    .collect();
                out.push(make(nodes.into_boxed_slice()));
            }
        }
        if let Some(source) = parts.not {
            let node: NodeId = self.child((source, "not", None), scope, location);
            out.push(Keyword::Not(node));
        }
        for (i, source) in parts.disallow.iter().enumerate() {
            let child: Child<'r> = (*source, "disallow", Some(Step::Index(i)));
            out.push(Keyword::Not(self.child(child, scope, location)));
        }
        if let Some(disallowed) = parts.disallowed_types {
            out.push(Keyword::Not(
                self.disallowed_node(disallowed, dialect, scope),
            ));
        }
        if let Some(source) = parts.if_ {
            let condition: NodeId = self.child((source, "if", None), scope, location);
            let then: Option<NodeId> = parts
                .then
                .map(|s| self.child((s, "then", None), scope, location));
            let otherwise: Option<NodeId> = parts
                .else_
                .map(|s| self.child((s, "else", None), scope, location));
            out.push(Keyword::IfThenElse {
                condition,
                then,
                otherwise,
            });
        }

        // Unevaluated, last: it reads the annotations of everything above.
        if let Some(source) = parts.unevaluated_properties {
            let node: NodeId = self.child((source, "unevaluatedProperties", None), scope, location);
            out.push(Keyword::UnevaluatedProperties(node));
        }
        if let Some(source) = parts.unevaluated_items {
            let node: NodeId = self.child((source, "unevaluatedItems", None), scope, location);
            out.push(Keyword::UnevaluatedItems(node));
        }
        out
    }

    /// The node of `schema`, the `requires` of the schema at `holder`. Not a [`Compiler::child`]:
    /// every object with a member `holder` describes reaches it, and it may lead to itself.
    fn required_schema(
        &mut self,
        schema: &'r Map<String, Value>,
        scope: Scope,
        holder: usize,
    ) -> NodeId {
        let entry: usize = self.child_location(holder, Step::Key("requires"));
        self.node_for(Source::Raw(schema), scope, entry)
    }

    /// Lowers one `requires` of the object at `location`, whose `properties` (and patterns) are
    /// `known`. `None` for a value that is none (the check of the schema that holds it reports
    /// it).
    fn lower_requires(
        &mut self,
        part: &RequiresPart<'r>,
        known: impl FnOnce() -> KnownProperties,
        location: usize,
    ) -> Option<Requires> {
        let MemberRequires {
            value,
            scope,
            path,
            target,
        } = &part.found;
        let asks: Asked = match value {
            Value::String(name) => Asked::Property(Box::from(name.as_str())),
            Value::Object(schema) => {
                let after_ref: usize = path
                    .iter()
                    .rposition(|step: &StandsFor| *step == StandsFor::Ref)
                    .map_or(0, |index: usize| index + 1);
                let mut holder: usize = if after_ref > 0 {
                    self.target_location(target)
                } else {
                    match part.property {
                        Some(name) => {
                            let entry: usize =
                                self.child_location(location, Step::Key("properties"));
                            self.child_location(entry, Step::Key(name))
                        }
                        None => self.child_location(location, Step::Key("additionalProperties")),
                    }
                };
                for step in &path[after_ref..] {
                    if let StandsFor::Base(index) = step {
                        let entry: usize = self.child_location(holder, Step::Key("extends"));
                        holder = self.child_location(entry, Step::Index(*index as usize));
                    }
                }
                Asked::Schema {
                    node: self.required_schema(schema, *scope, holder),
                    looping: Looping::No,
                }
            }
            _ => return None,
        };
        Some(Requires {
            member: match part.property {
                Some(name) => RequiringMember::Named(Box::from(name)),
                None => RequiringMember::Additional(known()),
            },
            path: Arc::clone(path),
            asks,
        })
    }

    /// The node that matches what the `disallow` of drafts 0 to 2 names.
    fn disallowed_node(
        &mut self,
        disallowed: Disallowed,
        dialect: Dialect,
        scope: Scope,
    ) -> NodeId {
        let only_type: Option<(TypeSet, IntegerSemantics)> = match disallowed {
            Disallowed::Any => None,
            Disallowed::Types(types) => Some((types, dialect.integer_semantics)),
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a schema with more than u32::MAX nodes cannot be held in memory"
        )]
        let id: NodeId = NodeId(self.nodes.len() as u32);
        self.nodes.push(Some(Node {
            keywords: only_type
                .iter()
                .map(|(types, integer_semantics)| Keyword::Type {
                    types: *types,
                    integer_semantics: *integer_semantics,
                })
                .collect(),
            scope,
            has_unevaluated: false,
            leaf_levels: u8::from(only_type.is_some()),
            only_type,
            chooses: false,
            bounded: false,
            remembers: false,
            table: NO_TABLE,
        }));
        id
    }

    /// Compiles `format`: a check when the dialect asserts formats and its draft says what this one
    /// checks (or a user registered it). A format the draft does not define is an error under the
    /// `format-assertion` vocabulary (2020-12 validation §7.2.3) and, where formats are asserted,
    /// under `UnknownFormats::Reject`; otherwise it is ignored.
    fn lower_format(
        &mut self,
        name: &str,
        dialect: Dialect,
        location: usize,
        out: &mut Vec<Keyword>,
    ) {
        if let Some(index) = self.user_formats.iter().position(|f| *f.name == *name) {
            if dialect.format_mode == FormatMode::Assertion {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "fewer than u32::MAX formats fit in memory"
                )]
                out.push(Keyword::UserFormat(UserFormatId(index as u32)));
            }
            return;
        }
        match Format::in_dialect(name, dialect) {
            Some(format) if dialect.format_mode == FormatMode::Assertion => {
                out.push(Keyword::Format(format));
            }
            None if (dialect.vocabulary_active(VocabularyKind::FormatAssertion)
                || (dialect.unknown_formats == UnknownFormats::Reject
                    && dialect.format_mode == FormatMode::Assertion))
                && !dialect.defines_format(name) =>
            {
                let location: String = self.location_string(location);
                self.errors.push(CompileError::UnknownFormat {
                    location,
                    format: name.to_string(),
                });
            }
            Some(_) | None => {}
        }
    }

    /// Compiles the custom keywords `source` has, before `unevaluated*` (which stays last).
    #[cold]
    #[inline(never)]
    fn lower_custom(&mut self, source: Source<'r>, location: usize, out: &mut Vec<Keyword>) {
        let at: usize = out
            .iter()
            .position(|k| {
                matches!(
                    k,
                    Keyword::UnevaluatedProperties(_) | Keyword::UnevaluatedItems(_)
                )
            })
            .unwrap_or(out.len());
        let mut compiled: Vec<Keyword> = Vec::new();
        for index in 0..self.custom_definitions.len() {
            let definition: &CustomKeywordDefinition = &self.custom_definitions[index];
            let Some(value) = source.raw(&definition.name) else {
                continue;
            };
            match (definition.factory)(value) {
                Ok(keyword) => {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "fewer than u32::MAX custom keywords fit in memory"
                    )]
                    let id: CustomKeywordId = CustomKeywordId(self.custom_keywords.len() as u32);
                    self.custom_keywords.push(CompiledCustomKeyword {
                        name: definition.name.clone(),
                        value: value.clone(),
                        keyword,
                    });
                    compiled.push(Keyword::Custom(id));
                }
                Err(reason) => {
                    let keyword: String = definition.name.to_string();
                    let location: String = self.location_string(location);
                    self.errors.push(CompileError::InvalidCustomKeyword {
                        location,
                        keyword,
                        reason,
                    });
                }
            }
        }
        out.splice(at..at, compiled);
    }

    /// Compiles a `$dynamicRef`: dynamic when its initial target declares the `$dynamicAnchor`
    /// its fragment names, otherwise an ordinary `$ref`.
    fn dynamic_ref(&mut self, ref_str: &'r str, scope: Scope, location: usize) -> Option<Keyword> {
        let fallback: NodeId = self.reference(ref_str, scope, location)?;
        let anchor: Option<&'r str> = ref_str
            .rsplit_once('#')
            .map(|(_, fragment)| fragment)
            .filter(|f| !f.is_empty() && !f.starts_with('/'));
        let bookended: bool = anchor.is_some_and(|anchor| {
            matches!(
                self.registry.resolve(scope, ref_str).map(|r| r.schema),
                Ok(SchemaRef::Object(target))
                    if target.extensions.get("$dynamicAnchor").and_then(Value::as_str)
                        == Some(anchor)
            )
        });
        match anchor {
            Some(anchor) if bookended => {
                self.dynamic_names.insert(anchor);
                self.uses_dynamic_scope = true;
                Some(Keyword::DynamicRef(Box::new(DynamicRef {
                    fallback,
                    anchor: Box::from(anchor),
                    ref_str: Box::from(ref_str),
                })))
            }
            _ => Some(Keyword::Ref {
                target: fallback,
                keyword: Kw::DynamicRef,
                ref_str: Box::from(ref_str),
            }),
        }
    }
}

/// An array of strings, or `None` when `value` is anything else.
fn strings(value: &Value) -> Option<Vec<&str>> {
    match value {
        Value::Array(items) => items.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

/// Reads `dependentRequired`: an object whose values are arrays of strings.
fn dependent_required(value: &Value) -> Option<Vec<(&str, Vec<&str>)>> {
    let Value::Object(map) = value else {
        return None;
    };
    map.iter()
        .map(|(name, required)| match required {
            Value::Array(names) => names
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<&str>>>()
                .map(|names| (name.as_str(), names)),
            _ => None,
        })
        .collect()
}

impl crate::diagnostics::HasDiagnostic for CompileError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            CompileError::InvalidPattern { .. } => crate::diagnostics::INVALID_PATTERN,
            CompileError::InvalidKeywordValue { .. } => crate::diagnostics::INVALID_KEYWORD_VALUE,
            CompileError::UnknownFormat { .. } => crate::diagnostics::UNKNOWN_FORMAT,
            CompileError::InvalidCustomKeyword { .. } => crate::diagnostics::INVALID_CUSTOM_KEYWORD,
            CompileError::StandardKeywordName { .. } => {
                crate::diagnostics::CUSTOM_KEYWORD_STANDARD_NAME
            }
            CompileError::UnknownRef { .. } => crate::diagnostics::UNRESOLVABLE_REF,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CompileError, CompiledSchema, Compiler, EnumId, Keyword, LocatedEntries, Node};
    use crate::json_schema::{JsonSchemaSettings, Registry, Schema, SpecVersion};
    use serde_json::{Value, json};

    fn compile(schema: &Value) -> CompiledSchema {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        CompiledSchema::new(&registry).expect("test schema compiles")
    }

    /// Compiles `schema` with the entries `entries`, recording where its nodes sit.
    fn located(schema: &Value, entries: &[&[&str]]) -> Vec<(String, Vec<String>)> {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let mut builder = Registry::builder();
        for uri in entries.iter().flat_map(|uris| uris.iter()) {
            builder = builder.entry(*uri);
        }
        let registry: Registry<'static> =
            builder.build_owned(schema).expect("test registry builds");
        CompiledSchema::with_entries_located(&registry, entries)
            .expect("test schema compiles")
            .1
            .into_iter()
            .map(|position| (position.uri, position.pointer))
            .collect()
    }

    fn position(pointer: &[&str]) -> (String, Vec<String>) {
        (
            "json-schema:///".to_string(),
            pointer.iter().map(|s| (*s).to_string()).collect(),
        )
    }

    #[test]
    fn located_entry_lists_its_subschemas_and_ref_targets() {
        let actual: Vec<(String, Vec<String>)> = located(
            &json!({
                "$defs": {
                    "A": {"properties": {"b": {"$ref": "#/$defs/B"}}},
                    "B": {"type": "string"},
                    "Unused": {"type": "integer"}
                }
            }),
            &[&["json-schema:///#/$defs/A"]],
        );
        let expected: Vec<(String, Vec<String>)> = vec![
            position(&["$defs", "A"]),
            position(&["$defs", "A", "properties", "b"]),
            position(&["$defs", "B"]),
        ];
        assert_eq!(expected, actual);
    }

    /// Whether the root `{"$ref": .., "minimum": 1}` of draft `spec_version` was read for its
    /// `$ref` only.
    fn root_ref_only(spec_version: SpecVersion) -> Option<bool> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(spec_version)
            .build();
        let schema: Schema = Schema::new_from_serde_value(
            &json!({"$ref": "#/definitions/A", "minimum": 1, "definitions": {"A": {}}}),
            &settings,
        )
        .expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .settings(settings)
            .entry("json-schema:///#")
            .build_owned(schema)
            .expect("test registry builds");
        let entries: [&[&str]; 1] = [&["json-schema:///#"]];
        let (_, positions): LocatedEntries =
            CompiledSchema::with_entries_located(&registry, &entries)
                .expect("test schema compiles");
        positions
            .iter()
            .find(|position| position.pointer.is_empty())?
            .reading
            .map(|reading| reading.ref_only)
    }

    #[test]
    fn located_ref_reports_whether_its_siblings_were_read() {
        let expected: (Option<bool>, Option<bool>) = (Some(true), Some(false));
        let actual: (Option<bool>, Option<bool>) = (
            root_ref_only(SpecVersion::Draft07),
            root_ref_only(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    /// The discriminator of the first `anyOf` / `oneOf` in `schema`'s root: its property and
    /// each pinned string with its branch.
    fn discriminator_of(schema: &Value) -> Option<(String, Vec<(String, u32)>)> {
        let compiled: CompiledSchema = compile(schema);
        compiled
            .node(compiled.root)
            .keywords
            .iter()
            .find_map(|keyword| match keyword {
                Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                    union.discriminator.as_ref().and_then(|d| {
                        Some((
                            d.property.as_deref()?.to_string(),
                            d.values.iter().map(|(s, b)| (s.to_string(), *b)).collect(),
                        ))
                    })
                }
                _ => None,
            })
    }

    #[test]
    fn union_of_const_tags_has_a_discriminator() {
        let expected: Option<(String, Vec<(String, u32)>)> = Some((
            "kind".to_string(),
            vec![("circle".to_string(), 1), ("square".to_string(), 0)],
        ));
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"properties": {"kind": {"const": "square"}, "side": {"type": "number"}}},
            {"properties": {"kind": {"const": "circle"}}}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_discriminator_reads_enums_refs_and_all_of() {
        let expected: Option<(String, Vec<(String, u32)>)> = Some((
            "kind".to_string(),
            vec![
                ("a1".to_string(), 0),
                ("a2".to_string(), 0),
                ("b".to_string(), 1),
            ],
        ));
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({
            "anyOf": [{"$ref": "#/$defs/A"}, {"allOf": [{"properties": {"kind": {"const": "b"}}}]}],
            "$defs": {"A": {"properties": {"kind": {"enum": ["a1", "a2"]}}}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_discriminator_skips_a_property_two_branches_share_a_value_of() {
        let expected: Option<(String, Vec<(String, u32)>)> = Some((
            "tag".to_string(),
            vec![("x".to_string(), 0), ("y".to_string(), 1)],
        ));
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"properties": {"kind": {"const": "a"}, "tag": {"const": "x"}}},
            {"properties": {"kind": {"const": "a"}, "tag": {"const": "y"}}}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_with_a_branch_that_pins_nothing_has_no_discriminator() {
        let expected: Option<(String, Vec<(String, u32)>)> = None;
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"properties": {"kind": {"const": "a"}}},
            {"type": "string"}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_discriminator_skips_branches_that_reject_objects() {
        let expected: Option<(String, Vec<(String, u32)>)> = Some((
            "type".to_string(),
            vec![("LineString".to_string(), 2), ("Point".to_string(), 1)],
        ));
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"type": "null"},
            {"type": "object", "properties": {"type": {"enum": ["Point"]}}},
            {"type": "object", "properties": {"type": {"enum": ["LineString"]}}}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_union_of_one_object_has_no_discriminator() {
        let expected: Option<(String, Vec<(String, u32)>)> = None;
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"type": "null"},
            {"properties": {"kind": {"const": "a"}}}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_of_non_string_tags_has_no_discriminator() {
        let expected: Option<(String, Vec<(String, u32)>)> = None;
        let actual: Option<(String, Vec<(String, u32)>)> = discriminator_of(&json!({"oneOf": [
            {"properties": {"kind": {"const": 1}}},
            {"properties": {"kind": {"const": 2}}}
        ]}));
        assert_eq!(expected, actual);
    }

    /// The pinned strings of the first `anyOf` / `oneOf` in `schema`'s root, when its branches
    /// pin the instance itself.
    fn own_discriminator_of(schema: &Value) -> Option<Vec<(String, u32)>> {
        let compiled: CompiledSchema = compile(schema);
        compiled
            .node(compiled.root)
            .keywords
            .iter()
            .find_map(|keyword| match keyword {
                Keyword::AnyOf(union) | Keyword::OneOf(union) => union
                    .discriminator
                    .as_ref()
                    .filter(|d| d.property.is_none())
                    .map(|d| d.values.iter().map(|(s, b)| (s.to_string(), *b)).collect()),
                _ => None,
            })
    }

    #[test]
    fn union_of_string_enums_is_discriminated_by_the_instance() {
        let expected: Option<Vec<(String, u32)>> = Some(vec![
            ("always".to_string(), 0),
            ("avoid".to_string(), 1),
            ("never".to_string(), 1),
        ]);
        let actual: Option<Vec<(String, u32)>> = own_discriminator_of(&json!({"oneOf": [
            {"enum": ["always"], "description": "a"},
            {"enum": ["avoid", "never"]}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_of_string_enums_sharing_a_string_has_no_discriminator() {
        let expected: Option<Vec<(String, u32)>> = None;
        let actual: Option<Vec<(String, u32)>> = own_discriminator_of(&json!({"anyOf": [
            {"enum": ["a", "b"]},
            {"const": "b"}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_with_an_unpinned_branch_is_not_discriminated_by_the_instance() {
        let expected: Option<Vec<(String, u32)>> = None;
        let actual: Option<Vec<(String, u32)>> = own_discriminator_of(&json!({"anyOf": [
            {"enum": ["a"]},
            {"type": "string"}
        ]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_validation_ignores_annotations() {
        let a: CompiledSchema = compile(&json!({"title": "A", "type": "string", "minLength": 1}));
        let b: CompiledSchema = compile(&json!({"type": "string", "minLength": 1}));
        let expected: bool = true;
        let actual: bool = a.same_validation(&b, str::to_string);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_validation_sees_a_different_keyword_value() {
        let a: CompiledSchema = compile(&json!({"type": "string", "minLength": 1}));
        let b: CompiledSchema = compile(&json!({"type": "string", "minLength": 2}));
        let expected: bool = false;
        let actual: bool = a.same_validation(&b, str::to_string);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_validation_sees_a_different_pattern() {
        let a: CompiledSchema = compile(&json!({"pattern": "^a"}));
        let b: CompiledSchema = compile(&json!({"pattern": "^b"}));
        let expected: bool = false;
        let actual: bool = a.same_validation(&b, str::to_string);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_validation_sees_a_different_target_uri() {
        let schema = |id: &str| -> Value {
            json!({"$id": id, "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}})
        };
        let a: CompiledSchema = compile(&schema("https://example.com/a.json"));
        let b: CompiledSchema = compile(&schema("https://example.com/b.json"));
        let expected: bool = false;
        let actual: bool = a.same_validation(&b, str::to_string);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_validation_maps_target_uris() {
        let schema = |id: &str| -> Value {
            json!({"$id": id, "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}})
        };
        let a: CompiledSchema = compile(&schema("https://example.com/a.json"));
        let b: CompiledSchema = compile(&schema("https://example.com/b.json"));
        let expected: bool = true;
        let actual: bool = a.same_validation(&b, |uri| uri.replace("/a.json", "/b.json"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn leaf_nodes_are_those_with_only_instance_assertions() {
        let compiled: CompiledSchema = compile(&json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "pattern": "^a"},
                "count": {"type": "integer", "minimum": 0, "multipleOf": 2},
                "kind": {"enum": ["a", "b"]},
                "never": false,
                "anything": true,
                "tags": {"type": "array", "items": {"type": "string"}},
                "named": {"$ref": "#/properties/name"},
            },
        }));
        let mut expected: Vec<(String, bool)> = vec![
            ("/".to_owned(), false),
            ("anything".to_owned(), false),
            ("count".to_owned(), true),
            ("kind".to_owned(), true),
            ("name".to_owned(), true),
            ("named".to_owned(), false),
            ("never".to_owned(), true),
            ("tags".to_owned(), false),
        ];
        expected.sort();
        let root: &Node = compiled.node(compiled.root);
        let mut actual: Vec<(String, bool)> = vec![("/".to_owned(), root.is_leaf())];
        for keyword in &root.keywords {
            if let Keyword::Properties(id) | Keyword::ClosedProperties(id) = keyword {
                for (name, node) in compiled.property_table(*id).iter() {
                    actual.push((name.to_owned(), compiled.node(node).is_leaf()));
                }
            }
        }
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn array_leaves_are_arrays_of_leaves_read_two_levels_deep() {
        let compiled: CompiledSchema = compile(&json!({
            "properties": {
                "name": {"type": "string"},
                "ints": {"type": "array", "items": {"type": "integer"}, "minItems": 1, "maxItems": 3},
                "bare": {"items": {"enum": ["a", "b"]}},
                "any": {"items": true},
                "nested": {"items": {"items": {"type": "integer"}}},
                "patterned": {"items": {"type": "string"}, "pattern": "^a"},
                "unique": {"items": {"type": "integer"}, "uniqueItems": true},
                "unevaluated": {"items": {"type": "integer"}, "unevaluatedItems": false},
                "tuple": {"prefixItems": [{"type": "integer"}], "items": {"type": "string"}},
                "sized": {"minItems": 1},
            },
        }));
        let mut expected: Vec<(String, u8)> = vec![
            ("any".to_owned(), 0),
            ("bare".to_owned(), 2),
            ("ints".to_owned(), 2),
            ("name".to_owned(), 1),
            ("nested".to_owned(), 0),
            ("patterned".to_owned(), 0),
            ("sized".to_owned(), 0),
            ("tuple".to_owned(), 0),
            ("unevaluated".to_owned(), 0),
            ("unique".to_owned(), 0),
        ];
        expected.sort();
        let root: &Node = compiled.node(compiled.root);
        let mut actual: Vec<(String, u8)> = Vec::new();
        for keyword in &root.keywords {
            if let Keyword::Properties(id) | Keyword::ClosedProperties(id) = keyword {
                for (name, node) in compiled.property_table(*id).iter() {
                    actual.push((name.to_owned(), compiled.node(node).leaf_levels));
                }
            }
        }
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unions_of_plain_types_amount_to_a_type() {
        let cases: Vec<(&str, u8, bool, bool)> = vec![
            (
                r#"{"oneOf":[{"type":"null"},{"type":"object"}]}"#,
                2,
                true,
                true,
            ),
            (
                r#"{"anyOf":[{"type":"null"},{"type":"string"}]}"#,
                2,
                true,
                false,
            ),
            (
                r#"{"anyOf":[{"type":"number"},{"type":"integer"}]}"#,
                2,
                true,
                false,
            ),
            (
                r#"{"oneOf":[{"type":["integer","number"]},{"type":"null"}]}"#,
                2,
                true,
                false,
            ),
            // An integer passes both branches.
            (
                r#"{"oneOf":[{"type":"number"},{"type":"integer"}]}"#,
                0,
                false,
                false,
            ),
            (
                r#"{"oneOf":[{"type":"null"},{"type":["null","array"]}]}"#,
                0,
                false,
                false,
            ),
            (
                r#"{"anyOf":[{"type":"null"},{"type":"string","minLength":1}]}"#,
                0,
                false,
                false,
            ),
            (
                r#"{"anyOf":[{"type":"null"}],"minLength":1}"#,
                0,
                false,
                false,
            ),
            (
                r#"{"anyOf":[{"type":"null"},{"anyOf":[{"type":"object"}]}]}"#,
                0,
                false,
                false,
            ),
        ];
        let expected: Vec<(&str, u8, bool, bool)> = cases.clone();
        let actual: Vec<(&str, u8, bool, bool)> = cases
            .iter()
            .map(|(schema, ..)| {
                let compiled: CompiledSchema =
                    compile(&serde_json::from_str(schema).expect("valid JSON"));
                let root: &Node = compiled.node(compiled.root);
                (
                    *schema,
                    root.leaf_levels,
                    root.only_type.is_some(),
                    root.chooses,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_leaves_follow_one_reference_to_a_leaf() {
        let compiled: CompiledSchema = compile(&json!({
            "$defs": {
                "word": {"type": "string", "minLength": 1},
                "integer": {"type": "integer"},
                "words": {"type": "array", "items": {"$ref": "#/$defs/word"}},
                "chain": {"$ref": "#/$defs/word"},
                "loop": {"$ref": "#/$defs/loop"},
                "object": {"properties": {"a": {}}},
                "anything": true,
                "rows": {"items": {"$ref": "#/$defs/words"}},
            },
            "properties": {
                "word": {"$ref": "#/$defs/word"},
                "integer": {"$ref": "#/$defs/integer"},
                "beside": {"$ref": "#/$defs/integer", "minimum": 1},
                "words": {"$ref": "#/$defs/words"},
                "items": {"items": {"$ref": "#/$defs/integer"}},
                "chain": {"$ref": "#/$defs/chain"},
                "loop": {"$ref": "#/$defs/loop"},
                "object": {"$ref": "#/$defs/object"},
                "anything": {"$ref": "#/$defs/anything"},
                "rows": {"$ref": "#/$defs/rows"},
                // Without a `$dynamicAnchor` there, a plain reference.
                "dynamic": {"$dynamicRef": "#/$defs/word"},
                "two": {"$ref": "#/$defs/word", "$dynamicRef": "#/$defs/object"},
                "two leaves": {"$ref": "#/$defs/word", "$dynamicRef": "#/$defs/integer"},
                "patterned": {"$ref": "#/$defs/word", "pattern": "^a"},
                "objects": {"$ref": "#/$defs/word", "properties": {"a": {}}},
                "unevaluated": {"$ref": "#/$defs/words", "unevaluatedItems": false},
            },
        }));
        let row = |name: &str, levels: u8, only_type: bool, bounded: bool| {
            (name.to_owned(), levels, only_type, bounded)
        };
        // An exact integer may have any number of digits.
        let exact: bool = cfg!(feature = "arbitrary-precision");
        let mut expected: Vec<(String, u8, bool, bool)> = vec![
            row("word", 2, false, true),
            row("integer", 2, true, !exact),
            row("beside", 2, false, !exact),
            row("words", 4, false, false),
            row("items", 3, false, !exact),
            row("chain", 0, false, false),
            row("loop", 0, false, false),
            row("object", 0, false, false),
            row("anything", 0, false, false),
            row("rows", 0, false, false),
            row("two", 0, false, false),
            row("two leaves", 0, false, false),
            row("dynamic", 2, false, true),
            row("patterned", 0, false, false),
            row("objects", 0, false, false),
            row("unevaluated", 0, false, false),
        ];
        expected.sort();
        let root: &Node = compiled.node(compiled.root);
        let mut actual: Vec<(String, u8, bool, bool)> = Vec::new();
        for keyword in &root.keywords {
            if let Keyword::Properties(id) = keyword {
                for (name, node) in compiled.property_table(*id).iter() {
                    let node: &Node = compiled.node(node);
                    actual.push(row(
                        name,
                        node.leaf_levels,
                        node.only_type.is_some(),
                        node.bounded,
                    ));
                }
            }
        }
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_leaves_pin_the_instance_to_strings_of_plain_leaves() {
        let compiled: CompiledSchema = compile(&json!({
            "$defs": {"on": {"const": "on"}, "mode": {"oneOf": [{"const": "on"}, {"const": "off"}]}},
            "properties": {
                "one": {"oneOf": [{"enum": ["on"]}, {"enum": ["off", "a"], "minLength": 2}]},
                "any": {"type": "string", "anyOf": [{"const": "on"}, {"const": "off"}]},
                "ref": {"$ref": "#/$defs/mode"},
                "list": {"items": {"$ref": "#/$defs/mode"}},
                "shared": {"oneOf": [{"enum": ["on"]}, {"enum": ["off", "on"]}]},
                "number": {"oneOf": [{"enum": ["on"]}, {"enum": [1]}]},
                "open": {"oneOf": [{"enum": ["on"]}, {"type": "string"}]},
                "tagged": {"oneOf": [
                    {"properties": {"a": {"const": "on"}}},
                    {"properties": {"a": {"const": "off"}}},
                ]},
                "inner": {"oneOf": [{"const": "off"}, {"const": "on", "items": {"type": "null"}}]},
                "patterned": {"pattern": "^o", "oneOf": [{"const": "on"}, {"const": "off"}]},
                "beside": {"properties": {"a": {}}, "oneOf": [{"const": "on"}, {"const": "off"}]},
            },
        }));
        let mut expected: Vec<(String, u8)> = [
            ("one", 2),
            ("any", 2),
            ("ref", 3),
            ("list", 4),
            ("shared", 0),
            ("number", 0),
            ("open", 0),
            ("tagged", 0),
            ("inner", 0),
            ("patterned", 0),
            ("beside", 0),
        ]
        .map(|(name, levels)| (name.to_owned(), levels))
        .to_vec();
        expected.sort();
        let root: &Node = compiled.node(compiled.root);
        let mut actual: Vec<(String, u8)> = Vec::new();
        for keyword in &root.keywords {
            if let Keyword::Properties(id) = keyword {
                for (name, node) in compiled.property_table(*id).iter() {
                    actual.push((name.to_owned(), compiled.node(node).leaf_levels));
                }
            }
        }
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn keyword_and_node_stay_small() {
        // A `serde_json::Number` is 16 bytes by default and a `String` (24) under
        // `arbitrary-precision`, which widens the numeric keywords.
        #[cfg(not(feature = "arbitrary-precision"))]
        let expected: (usize, usize) = (24, 32);
        #[cfg(feature = "arbitrary-precision")]
        let expected: (usize, usize) = (32, 32);
        let actual: (usize, usize) = (size_of::<Keyword>(), size_of::<Node>());
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_targets_compile_once() {
        let compiled: CompiledSchema = compile(&json!({
            "$defs": {"name": {"type": "string"}},
            "properties": {
                "a": {"$ref": "#/$defs/name"},
                "b": {"$ref": "#/$defs/name"},
                "c": {"minLength": 1},
                "d": {"$ref": "#/properties/c"}
            }
        }));
        // The root, `a` to `d`, and `name`: `c` is a child and a target, and is one node.
        let expected: usize = 6;
        let actual: usize = compiled.nodes.len();
        assert_eq!(expected, actual);
    }

    /// Every interned `enum` list, serialised and sorted.
    fn interned_enums(compiled: &CompiledSchema) -> Vec<Vec<String>> {
        let mut lists: Vec<Vec<String>> = compiled
            .enums
            .iter()
            .map(|list| list.values.iter().map(Value::to_string).collect())
            .collect();
        lists.sort();
        lists
    }

    #[test]
    fn equal_enum_lists_are_interned_once() {
        let compiled: CompiledSchema = compile(&json!({
            "properties": {
                "a": {"enum": ["x", {"k": [1, null]}]},
                "b": {"enum": ["x", {"k": [1, null]}]},
                "c": {"items": {"enum": ["x", {"k": [1, null]}]}}
            }
        }));
        let expected: Vec<Vec<String>> =
            vec![vec!["\"x\"".to_string(), "{\"k\":[1,null]}".to_string()]];
        let actual: Vec<Vec<String>> = interned_enums(&compiled);
        assert_eq!(expected, actual);
    }

    #[test]
    fn equal_enum_lists_are_interned_once_with_unsorted_maps() {
        let schema: Schema = serde_json::from_value(json!(true)).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        let mut compiler: Compiler<'_, '_> = Compiler::new(&registry);
        compiler.sorted_maps = false;
        let first: Vec<Value> = vec![json!({"b": 1, "a": [2]}), json!("x")];
        let second: Vec<Value> = vec![json!({"a": [2], "b": 1}), json!("x")];
        let expected: (EnumId, EnumId, EnumId) = (EnumId(0), EnumId(0), EnumId(1));
        let actual: (EnumId, EnumId, EnumId) = (
            compiler.intern_enum(&first),
            compiler.intern_enum(&second),
            compiler.intern_enum(&[json!("x")]),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_lists_differing_as_written_are_kept_apart() {
        let compiled: CompiledSchema = compile(&json!({
            "properties": {
                "a": {"enum": [1]},
                "b": {"enum": [1.0]},
                "c": {"enum": [1, 2]},
                "d": {"enum": [2, 1]}
            }
        }));
        let expected: Vec<Vec<String>> = vec![
            vec!["1".to_string()],
            vec!["1".to_string(), "2".to_string()],
            vec!["1.0".to_string()],
            vec!["2".to_string(), "1".to_string()],
        ];
        let actual: Vec<Vec<String>> = interned_enums(&compiled);
        assert_eq!(expected, actual);
    }

    /// The source of every compiled regular expression, in compilation order.
    fn compiled_patterns(compiled: &CompiledSchema) -> Vec<String> {
        compiled
            .patterns
            .iter()
            .map(|pattern| pattern.source.to_string())
            .collect()
    }

    #[test]
    fn equal_patterns_are_compiled_once() {
        let compiled: CompiledSchema = compile(&json!({
            "$defs": {"Code": {"type": "string", "pattern": "^[a-z]+$"}},
            "properties": {
                "a": {"pattern": "^[a-z]+$"},
                "b": {"pattern": "^[a-z]+$"},
                "c": {"$ref": "#/$defs/Code"},
                "d": {"items": {"pattern": "^[a-z]+$"}}
            },
            "patternProperties": {"^[a-z]+$": true}
        }));
        let expected: Vec<String> = vec!["^[a-z]+$".to_string()];
        let actual: Vec<String> = compiled_patterns(&compiled);
        assert_eq!(expected, actual);
    }

    #[test]
    fn patterns_differing_as_written_are_compiled_apart() {
        let compiled: CompiledSchema = compile(&json!({
            "properties": {
                "a": {"pattern": "^[a-z]+$"},
                "b": {"pattern": "^[a-z]+"},
                "c": {"pattern": "^[a-z]+$"}
            }
        }));
        let expected: Vec<String> = vec!["^[a-z]+$".to_string(), "^[a-z]+".to_string()];
        let actual: Vec<String> = compiled_patterns(&compiled);
        assert_eq!(expected, actual);
    }

    #[test]
    fn properties_list_is_shared_with_additional_properties() {
        let compiled: CompiledSchema = compile(&json!({
            "properties": {"b": true, "a": true},
            "additionalProperties": false
        }));
        let expected: Vec<Vec<String>> = vec![vec!["a".to_string(), "b".to_string()]];
        let actual: Vec<Vec<String>> = compiled
            .properties
            .iter()
            .map(|list| list.iter().map(|(name, _)| name.to_string()).collect())
            .collect();
        assert_eq!(expected, actual);
    }

    /// The node count and per-entry nodes of `schema` compiled for `entries`.
    fn compile_entries(schema: &Value, entries: &[&[&str]]) -> (usize, Vec<Vec<u32>>) {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let builder = entries
            .iter()
            .flat_map(|uris| uris.iter())
            .fold(Registry::builder(), |builder, uri| builder.entry(*uri));
        let registry: Registry<'static> = builder.build_owned(schema).expect("registry builds");
        let (compiled, nodes) =
            CompiledSchema::with_entries(&registry, entries).expect("test schema compiles");
        let nodes: Vec<Vec<u32>> = nodes
            .iter()
            .map(|ids| ids.iter().map(|id| id.0).collect())
            .collect();
        (compiled.nodes.len(), nodes)
    }

    #[test]
    fn entries_share_nodes_with_reference_targets() {
        let schema: Value = json!({
            "$defs": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/$defs/A"}}
        });
        // The root, `$defs/A` and the root's `properties/a` (whose `$ref` reaches the entry's
        // node), compiled once each.
        let expected: (usize, Vec<Vec<u32>>) = (3, vec![vec![0], vec![1], vec![0, 1]]);
        let actual: (usize, Vec<Vec<u32>>) = compile_entries(
            &schema,
            &[
                &["json-schema:///#"],
                &["json-schema:///#/$defs/A"],
                &["json-schema:///#", "json-schema:///#/$defs/A"],
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_entries_compile_to_a_true_root() {
        let expected: (usize, Vec<Vec<u32>>) = (1, Vec::new());
        let actual: (usize, Vec<Vec<u32>>) = compile_entries(&json!({"pattern": "("}), &[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_the_registry_does_not_know_is_a_compile_error() {
        let registry: Registry<'static> = Registry::builder()
            .build_owned(Schema::Bool(true))
            .expect("registry builds");
        let expected: Vec<CompileError> = vec![CompileError::UnknownRef {
            location: String::new(),
            ref_str: "json-schema:///#/$defs/A".to_string(),
        }];
        let actual: Vec<CompileError> =
            CompiledSchema::with_entries(&registry, &[&["json-schema:///#/$defs/A"]])
                .map(|_| ())
                .expect_err("unknown entry")
                .into_vec();
        assert_eq!(expected, actual);
    }
}
