//! Per-draft dialects: the keywords each JSON Schema draft defines and the behaviour that differs
//! between drafts.
//!
//! A [`Dialect`] is the effective rule set for one schema document: the base draft's defaults
//! (see [`Dialect::for_spec_version`]) with any overrides from
//! [`JsonSchemaSettings`](super::JsonSchemaSettings) applied. Draft-dependent code reads the
//! dialect instead of branching on [`SpecVersion`].

use super::spec_version::SpecVersion;
use crate::json_pointer::{JsonPointer, delimited_segments, fragment_to_pointer};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

/// How `$ref` treats the other keywords in the same schema object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefSiblings {
    /// Keywords next to `$ref` are ignored (drafts 0 to 7).
    Ignored,
    /// Keywords next to `$ref` are evaluated alongside it (2019-09 and 2020-12).
    Evaluated,
}

/// Which JSON numbers `"type": "integer"` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntegerSemantics {
    /// Only numbers written without a fraction or exponent part (draft 4): `1.0` is not an integer.
    Lexical,
    /// Any number with a zero fractional part (draft 6 and later): `1.0` is an integer.
    Numeric,
}

/// Whether the `format` keyword is checked or only recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FormatMode {
    /// `format` is an annotation and never fails validation (2019-09 and 2020-12 default).
    Annotation,
    /// Every format this library implements is checked (drafts 0 to 7 default).
    Assertion,
}

/// What an asserted `format` does when it names a format the draft does not define and no
/// user format is registered under that name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnknownFormats {
    /// The unknown format is ignored, as every draft allows (default). The 2020-12
    /// `format-assertion` vocabulary still rejects it, as that vocabulary requires.
    Ignore,
    /// The schema does not compile: a `CompileError::UnknownFormat` names each unknown format
    /// that would be asserted, so a misspelt or unsupported format is never silently skipped.
    /// A format that is only an annotation ([`FormatMode::Annotation`]) is never rejected.
    Reject,
}

/// Whether `contentEncoding` and `contentMediaType` are checked or only recorded.
///
/// Asserted, a string under `contentEncoding: "base64"` must be base64 (RFC 4648, section 4),
/// and one under `contentMediaType: "application/json"` (or any `+json` type) must be JSON
/// once decoded. Other encodings and media types, and `contentSchema`, are always annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentMode {
    /// The content keywords are annotations and never fail validation (drafts 2019-09 and
    /// 2020-12 default, which must not decode by default).
    Annotation,
    /// The content keywords this library implements are checked (draft 7 default, which allows
    /// it).
    Assertion,
}

/// The shape of `exclusiveMinimum` / `exclusiveMaximum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExclusiveBounds {
    /// A boolean that makes `minimum` / `maximum` exclusive (draft 4).
    BooleanModifier,
    /// A number that is itself the exclusive bound (draft 6 and later).
    Numeric,
}

/// Where a keyword's value holds subschemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubschemaPosition {
    /// The value is one schema (`not`, `additionalProperties`).
    Single,
    /// The value is an array of schemas (`allOf`, `prefixItems`).
    Array,
    /// The value is an object whose values are schemas (`properties`, `$defs`). Values that are
    /// not schemas (the string arrays of draft-4 `dependencies`) are skipped.
    Map,
    /// The value is one schema or an array of schemas (`items` before 2020-12).
    SingleOrArray,
}

/// A keyword a draft defines, according to that draft's metaschema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Keyword {
    /// The keyword as written in a schema (e.g. `"properties"`).
    pub name: &'static str,
    /// Where its value holds subschemas, or `None` when it holds none.
    pub subschemas: Option<SubschemaPosition>,
}

/// A vocabulary a draft's metaschema declares in `$vocabulary` (2019-09 and later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vocabulary {
    /// The vocabulary URI.
    pub uri: &'static str,
    /// `true` when the metaschema marks it required (an implementation that does not know it
    /// must refuse the schema); `false` when it is optional.
    pub required: bool,
}

/// A group of keywords a 2019-09 / 2020-12 vocabulary defines, as far as this library acts on
/// it. Drafts before 2019-09 have no vocabularies; every group is in force there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VocabularyKind {
    /// `$id`, `$ref`, `$defs`, anchors, `$schema`, `$vocabulary`, `$comment`.
    Core,
    /// `allOf`, `anyOf`, `oneOf`, `not`, conditionals, and the object and array applicators.
    Applicator,
    /// `unevaluatedItems` and `unevaluatedProperties` (part of the applicator in 2019-09).
    Unevaluated,
    /// `type`, `enum`, `const`, and the numeric, string, array and object assertions.
    Validation,
    /// `title`, `description`, `default`, `deprecated`, `readOnly`, `writeOnly`, `examples`.
    MetaData,
    /// `format` as an annotation (2019-09's `format` vocabulary, 2020-12's `format-annotation`).
    FormatAnnotation,
    /// `format` as an assertion (2020-12's `format-assertion`).
    FormatAssertion,
    /// `contentEncoding`, `contentMediaType`, `contentSchema`.
    Content,
}

impl VocabularyKind {
    const ALL: [VocabularyKind; 8] = [
        VocabularyKind::Core,
        VocabularyKind::Applicator,
        VocabularyKind::Unevaluated,
        VocabularyKind::Validation,
        VocabularyKind::MetaData,
        VocabularyKind::FormatAnnotation,
        VocabularyKind::FormatAssertion,
        VocabularyKind::Content,
    ];

    /// The vocabulary a 2019-09 or 2020-12 vocabulary URI names, or `None` for any other URI.
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<VocabularyKind> {
        if let Some(name) = uri.strip_prefix("https://json-schema.org/draft/2020-12/vocab/") {
            return match name {
                "core" => Some(VocabularyKind::Core),
                "applicator" => Some(VocabularyKind::Applicator),
                "unevaluated" => Some(VocabularyKind::Unevaluated),
                "validation" => Some(VocabularyKind::Validation),
                "meta-data" => Some(VocabularyKind::MetaData),
                "format-annotation" => Some(VocabularyKind::FormatAnnotation),
                "format-assertion" => Some(VocabularyKind::FormatAssertion),
                "content" => Some(VocabularyKind::Content),
                _ => None,
            };
        }
        match uri.strip_prefix("https://json-schema.org/draft/2019-09/vocab/")? {
            "core" => Some(VocabularyKind::Core),
            "applicator" => Some(VocabularyKind::Applicator),
            "validation" => Some(VocabularyKind::Validation),
            "meta-data" => Some(VocabularyKind::MetaData),
            "format" => Some(VocabularyKind::FormatAnnotation),
            "content" => Some(VocabularyKind::Content),
            _ => None,
        }
    }

    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// A set of [`VocabularyKind`]s: the vocabularies in force for a dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct VocabularySet(u8);

impl VocabularySet {
    /// No vocabulary.
    #[must_use]
    pub const fn empty() -> VocabularySet {
        VocabularySet(0)
    }

    /// Every vocabulary but [`VocabularyKind::FormatAssertion`]: what a draft before 2019-09
    /// (which has no vocabularies) and the standard 2019-09 / 2020-12 metaschemas put in force.
    #[must_use]
    pub fn standard() -> VocabularySet {
        VocabularyKind::ALL
            .into_iter()
            .filter(|kind| *kind != VocabularyKind::FormatAssertion)
            .collect()
    }

    /// Whether `kind` is in the set.
    #[must_use]
    pub const fn contains(self, kind: VocabularyKind) -> bool {
        self.0 & kind.bit() != 0
    }

    /// Adds `kind` to the set.
    pub const fn insert(&mut self, kind: VocabularyKind) {
        self.0 |= kind.bit();
    }
}

impl FromIterator<VocabularyKind> for VocabularySet {
    fn from_iter<I: IntoIterator<Item = VocabularyKind>>(iter: I) -> Self {
        let mut set: VocabularySet = VocabularySet::empty();
        for kind in iter {
            set.insert(kind);
        }
        set
    }
}

/// The effective JSON Schema rules for one schema document.
///
/// Built from a draft's defaults ([`Dialect::for_spec_version`]) with any overrides from
/// [`JsonSchemaSettings`](super::JsonSchemaSettings) applied. Read a parsed schema's dialect with
/// [`JsonSchema::dialect`](super::JsonSchema::dialect).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Dialect {
    /// The draft whose keyword table applies. Drafts 0 to 3 have draft 4's flags and their own
    /// keyword forms; draft 5 has draft 4's keywords.
    pub spec_version: SpecVersion,
    /// How `$ref` treats sibling keywords.
    pub ref_siblings: RefSiblings,
    /// Which numbers `"type": "integer"` accepts.
    pub integer_semantics: IntegerSemantics,
    /// Whether `format` is checked.
    pub format_mode: FormatMode,
    /// Whether `contentEncoding` and `contentMediaType` are checked.
    pub content_mode: ContentMode,
    /// What an asserted `format` naming an unknown format does.
    pub unknown_formats: UnknownFormats,
    /// The shape of `exclusiveMinimum` / `exclusiveMaximum`.
    pub exclusive_bounds: ExclusiveBounds,
    /// The vocabularies in force: [`VocabularySet::standard`] for every draft, or the ones a
    /// custom metaschema's `$vocabulary` declares (see [`Registry`](super::Registry)).
    pub active_vocabularies: VocabularySet,
    /// Whether draft 3 applies the draft 4 keywords it does not define (see
    /// [`JsonSchemaSettings::lenient_draft3_keywords`](super::JsonSchemaSettings::lenient_draft3_keywords)).
    /// Always `false` in the other drafts.
    pub lenient_draft3_keywords: bool,
}

/// The drafts that have their own keyword table, oldest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Draft {
    /// Drafts 0 and 1, whose keywords are the same.
    Draft0,
    Draft2,
    Draft3,
    Draft4,
    Draft6,
    Draft7,
    Draft201909,
    Draft202012,
}

impl Draft {
    fn of(spec_version: SpecVersion) -> Draft {
        match spec_version {
            SpecVersion::Draft00 | SpecVersion::Draft01 => Draft::Draft0,
            SpecVersion::Draft02 => Draft::Draft2,
            SpecVersion::Draft03 => Draft::Draft3,
            SpecVersion::Draft04 | SpecVersion::Draft05 => Draft::Draft4,
            SpecVersion::Draft06 => Draft::Draft6,
            SpecVersion::Draft07 => Draft::Draft7,
            SpecVersion::Draft201909 => Draft::Draft201909,
            SpecVersion::Draft202012 => Draft::Draft202012,
        }
    }
}

/// Draft 4's keywords: its metaschema's properties plus `$ref` (defined by JSON Reference).
const DRAFT4_KEYWORDS: &[Keyword] = &[
    kw("$ref"),
    kw("$schema"),
    sub("additionalItems", SubschemaPosition::Single),
    sub("additionalProperties", SubschemaPosition::Single),
    sub("allOf", SubschemaPosition::Array),
    sub("anyOf", SubschemaPosition::Array),
    kw("default"),
    sub("definitions", SubschemaPosition::Map),
    sub("dependencies", SubschemaPosition::Map),
    kw("description"),
    kw("enum"),
    kw("exclusiveMaximum"),
    kw("exclusiveMinimum"),
    kw("format"),
    kw("id"),
    sub("items", SubschemaPosition::SingleOrArray),
    kw("maxItems"),
    kw("maxLength"),
    kw("maxProperties"),
    kw("maximum"),
    kw("minItems"),
    kw("minLength"),
    kw("minProperties"),
    kw("minimum"),
    kw("multipleOf"),
    sub("not", SubschemaPosition::Single),
    sub("oneOf", SubschemaPosition::Array),
    kw("pattern"),
    sub("patternProperties", SubschemaPosition::Map),
    sub("properties", SubschemaPosition::Map),
    kw("required"),
    kw("title"),
    kw("type"),
    kw("uniqueItems"),
];

/// The draft 4 keywords draft 3 does not define. A draft-3 document applies them only with
/// [`Dialect::lenient_draft3_keywords`] (DESIGN.md, *Draft 3*).
const DRAFT3_REMOVED: &[&str] = &[
    "allOf",
    "anyOf",
    "definitions",
    "maxProperties",
    "minProperties",
    "multipleOf",
    "not",
    "oneOf",
];
/// Draft 3, from draft 4's table: adds its own `extends`, `disallow` (a type name, a schema, or
/// an array of them) and `divisibleBy`, and `type`, whose array may hold schemas.
const DRAFT3_ADDED: &[Keyword] = &[
    kw("divisibleBy"),
    sub("disallow", SubschemaPosition::SingleOrArray),
    sub("extends", SubschemaPosition::SingleOrArray),
    sub("type", SubschemaPosition::SingleOrArray),
];

/// The draft 3 keywords draft 2 does not define.
const DRAFT2_REMOVED: &[&str] = &[
    "additionalItems",
    "dependencies",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "patternProperties",
    "required",
];
/// Draft 2, from draft 3's table: `optional` (draft 3's `required`), `requires` (a property name
/// or a schema, draft 3's `dependencies`), `minimumCanEqual` and `maximumCanEqual` (draft 3's
/// `exclusiveMinimum` and `exclusiveMaximum`), `contentEncoding`, and a `disallow` of names only.
const DRAFT2_ADDED: &[Keyword] = &[
    kw("contentEncoding"),
    kw("disallow"),
    kw("maximumCanEqual"),
    kw("minimumCanEqual"),
    kw("optional"),
    sub("requires", SubschemaPosition::Single),
];

/// Drafts 0 and 1, from draft 2's table: `maxDecimal` in place of `divisibleBy`, and no
/// `uniqueItems`.
const DRAFT0_REMOVED: &[&str] = &["divisibleBy", "uniqueItems"];
const DRAFT0_ADDED: &[Keyword] = &[kw("maxDecimal")];

/// Draft 6: `id` becomes `$id`; adds `const`, `contains`, `examples`, `propertyNames`.
const DRAFT6_REMOVED: &[&str] = &["id"];
const DRAFT6_ADDED: &[Keyword] = &[
    kw("$id"),
    kw("const"),
    sub("contains", SubschemaPosition::Single),
    kw("examples"),
    sub("propertyNames", SubschemaPosition::Single),
];

/// Draft 7: adds `$comment`, `if` / `then` / `else`, `readOnly`, `writeOnly`, content keywords.
const DRAFT7_ADDED: &[Keyword] = &[
    kw("$comment"),
    kw("contentEncoding"),
    kw("contentMediaType"),
    sub("else", SubschemaPosition::Single),
    sub("if", SubschemaPosition::Single),
    kw("readOnly"),
    sub("then", SubschemaPosition::Single),
    kw("writeOnly"),
];

/// 2019-09: vocabularies, `$defs`, anchors, recursive references, `dependent*`, `unevaluated*`,
/// `min/maxContains`, `deprecated`, `contentSchema`. The metaschema keeps `definitions` and
/// `dependencies` for compatibility.
const DRAFT201909_ADDED: &[Keyword] = &[
    kw("$anchor"),
    sub("$defs", SubschemaPosition::Map),
    kw("$recursiveAnchor"),
    kw("$recursiveRef"),
    kw("$vocabulary"),
    sub("contentSchema", SubschemaPosition::Single),
    kw("dependentRequired"),
    sub("dependentSchemas", SubschemaPosition::Map),
    kw("deprecated"),
    kw("maxContains"),
    kw("minContains"),
    sub("unevaluatedItems", SubschemaPosition::Single),
    sub("unevaluatedProperties", SubschemaPosition::Single),
];

/// 2020-12: `prefixItems` replaces the array form of `items` and `additionalItems`; dynamic
/// references replace recursive ones. The metaschema still checks the syntax of
/// `$recursiveAnchor` / `$recursiveRef`, but no 2020-12 vocabulary defines them, so they are
/// unknown keywords (annotations) that never apply.
const DRAFT202012_REMOVED: &[&str] = &["$recursiveAnchor", "$recursiveRef", "additionalItems"];
const DRAFT202012_ADDED: &[Keyword] = &[
    kw("$dynamicAnchor"),
    kw("$dynamicRef"),
    sub("items", SubschemaPosition::Single),
    sub("prefixItems", SubschemaPosition::Array),
];

const DRAFT201909_VOCABULARIES: &[Vocabulary] = &[
    vocab("https://json-schema.org/draft/2019-09/vocab/core", true),
    vocab(
        "https://json-schema.org/draft/2019-09/vocab/applicator",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2019-09/vocab/validation",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2019-09/vocab/meta-data",
        true,
    ),
    vocab("https://json-schema.org/draft/2019-09/vocab/format", false),
    vocab("https://json-schema.org/draft/2019-09/vocab/content", true),
];

const DRAFT202012_VOCABULARIES: &[Vocabulary] = &[
    vocab("https://json-schema.org/draft/2020-12/vocab/core", true),
    vocab(
        "https://json-schema.org/draft/2020-12/vocab/applicator",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2020-12/vocab/unevaluated",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2020-12/vocab/validation",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2020-12/vocab/meta-data",
        true,
    ),
    vocab(
        "https://json-schema.org/draft/2020-12/vocab/format-annotation",
        true,
    ),
    vocab("https://json-schema.org/draft/2020-12/vocab/content", true),
];

const fn kw(name: &'static str) -> Keyword {
    Keyword {
        name,
        subschemas: None,
    }
}

const fn sub(name: &'static str, position: SubschemaPosition) -> Keyword {
    Keyword {
        name,
        subschemas: Some(position),
    }
}

const fn vocab(uri: &'static str, required: bool) -> Vocabulary {
    Vocabulary { uri, required }
}

/// Builds a draft's keyword table from the previous draft's: drops `removed`, then adds `added`
/// (an added keyword replaces a same-named one). The result is sorted by name.
fn derive_keywords(base: &[Keyword], removed: &[&'static str], added: &[Keyword]) -> Vec<Keyword> {
    let mut by_name: BTreeMap<&'static str, Keyword> = base.iter().map(|k| (k.name, *k)).collect();
    for name in removed {
        by_name.remove(name);
    }
    for keyword in added {
        by_name.insert(keyword.name, *keyword);
    }
    by_name.into_values().collect()
}

/// A draft's keywords, sorted by name.
struct Table {
    keywords: Vec<Keyword>,
    /// Where the names that start with each byte up to `z` begin, by that byte, then the end.
    /// Reading a schema looks up every key in it, and only a few names share a first letter.
    starts: [u8; FIRST_BYTES + 1],
}

/// No keyword starts with a byte past `z`.
const FIRST_BYTES: usize = b'z' as usize + 1;

impl Table {
    fn new(keywords: Vec<Keyword>) -> Table {
        let starts: [u8; FIRST_BYTES + 1] = std::array::from_fn(|first| {
            let before = |keyword: &Keyword| usize::from(keyword.name.as_bytes()[0]) < first;
            u8::try_from(keywords.partition_point(before)).expect("a draft has few keywords")
        });
        Table { keywords, starts }
    }

    fn find(&self, name: &str) -> Option<&Keyword> {
        let first: usize = usize::from(*name.as_bytes().first()?);
        let start: usize = usize::from(self.starts[first.min(FIRST_BYTES)]);
        let end: usize = usize::from(*self.starts.get(first + 1)?);
        self.keywords[start..end].iter().find(|k| k.name == name)
    }
}

static DRAFT4_TABLE: LazyLock<Table> =
    LazyLock::new(|| Table::new(derive_keywords(DRAFT4_KEYWORDS, &[], &[])));
static DRAFT3_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT4_TABLE.keywords,
        DRAFT3_REMOVED,
        DRAFT3_ADDED,
    ))
});
static DRAFT2_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT3_TABLE.keywords,
        DRAFT2_REMOVED,
        DRAFT2_ADDED,
    ))
});
static DRAFT0_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT2_TABLE.keywords,
        DRAFT0_REMOVED,
        DRAFT0_ADDED,
    ))
});
/// Draft 3 with [`Dialect::lenient_draft3_keywords`]: draft 4's other keywords stay.
static LENIENT_DRAFT3_TABLE: LazyLock<Table> =
    LazyLock::new(|| Table::new(derive_keywords(&DRAFT4_TABLE.keywords, &[], DRAFT3_ADDED)));
static DRAFT6_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT4_TABLE.keywords,
        DRAFT6_REMOVED,
        DRAFT6_ADDED,
    ))
});
static DRAFT7_TABLE: LazyLock<Table> =
    LazyLock::new(|| Table::new(derive_keywords(&DRAFT6_TABLE.keywords, &[], DRAFT7_ADDED)));
static DRAFT201909_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT7_TABLE.keywords,
        &[],
        DRAFT201909_ADDED,
    ))
});
static DRAFT202012_TABLE: LazyLock<Table> = LazyLock::new(|| {
    Table::new(derive_keywords(
        &DRAFT201909_TABLE.keywords,
        DRAFT202012_REMOVED,
        DRAFT202012_ADDED,
    ))
});
/// The name of every keyword some draft from 4 on defines, sorted: one lookup for
/// [`Dialect::is_standard_keyword`].
static STANDARD_KEYWORDS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let names: BTreeSet<&'static str> = [
        &DRAFT4_TABLE,
        &DRAFT6_TABLE,
        &DRAFT7_TABLE,
        &DRAFT201909_TABLE,
        &DRAFT202012_TABLE,
    ]
    .into_iter()
    .flat_map(|table| table.keywords.iter().map(|keyword| keyword.name))
    .collect();
    names.into_iter().collect()
});

impl Dialect {
    /// The default rules of `spec_version`, as its specification defines them.
    ///
    /// Drafts 0 to 3 have draft 4's flags and their own keywords; draft 5 is draft 4 but for
    /// `integer` and one more format.
    #[must_use]
    pub fn for_spec_version(spec_version: SpecVersion) -> Dialect {
        let (ref_siblings, integer_semantics, format_mode, exclusive_bounds) =
            match Draft::of(spec_version) {
                Draft::Draft0 | Draft::Draft2 | Draft::Draft3 | Draft::Draft4 => (
                    RefSiblings::Ignored,
                    IntegerSemantics::Lexical,
                    FormatMode::Assertion,
                    ExclusiveBounds::BooleanModifier,
                ),
                Draft::Draft6 | Draft::Draft7 => (
                    RefSiblings::Ignored,
                    IntegerSemantics::Numeric,
                    FormatMode::Assertion,
                    ExclusiveBounds::Numeric,
                ),
                Draft::Draft201909 | Draft::Draft202012 => (
                    RefSiblings::Evaluated,
                    IntegerSemantics::Numeric,
                    FormatMode::Annotation,
                    ExclusiveBounds::Numeric,
                ),
            };
        // Draft 5 (core §4.2, §4.3) drops draft 4's "without a fraction": a number is its value, and
        // trailing zeros are insignificant.
        let integer_semantics: IntegerSemantics = if spec_version == SpecVersion::Draft05 {
            IntegerSemantics::Numeric
        } else {
            integer_semantics
        };
        // Draft 7 lets an implementation assert the content keywords (validation 8.2), and its
        // optional suite expects it; 2019-09 and later must not decode by default. Drafts 0 to 2
        // (§5.21) name no encoding an implementation must know; drafts 3 to 6 have no content
        // keywords.
        let content_mode: ContentMode = match Draft::of(spec_version) {
            Draft::Draft7 => ContentMode::Assertion,
            Draft::Draft0
            | Draft::Draft2
            | Draft::Draft3
            | Draft::Draft4
            | Draft::Draft6
            | Draft::Draft201909
            | Draft::Draft202012 => ContentMode::Annotation,
        };
        Dialect {
            spec_version,
            ref_siblings,
            integer_semantics,
            format_mode,
            content_mode,
            unknown_formats: UnknownFormats::Ignore,
            exclusive_bounds,
            active_vocabularies: VocabularySet::standard(),
            lenient_draft3_keywords: false,
        }
    }

    /// Whether the keywords of `kind` apply under this dialect.
    #[must_use]
    pub const fn vocabulary_active(&self, kind: VocabularyKind) -> bool {
        self.active_vocabularies.contains(kind)
    }

    /// Whether `true` and `false` are schemas: from draft 6.
    #[must_use]
    pub fn boolean_schemas(&self) -> bool {
        Draft::of(self.spec_version) >= Draft::Draft6
    }

    /// The keyword that sets a schema resource's URI: `"id"` up to draft 4, `"$id"` from draft 6.
    #[must_use]
    pub fn id_keyword(&self) -> &'static str {
        match Draft::of(self.spec_version) {
            Draft::Draft0 | Draft::Draft2 | Draft::Draft3 | Draft::Draft4 => "id",
            Draft::Draft6 | Draft::Draft7 | Draft::Draft201909 | Draft::Draft202012 => "$id",
        }
    }

    /// Whether the keyword forms of drafts 0 to 3 are read: `"any"` and schemas in `type`,
    /// `extends`, `disallow`, and, by the draft, a boolean `required` on a property schema, a
    /// string `dependencies` value and `divisibleBy`, or the older keywords of
    /// [`before_draft3`](Dialect::before_draft3). Parsing rewrites them into the forms the model
    /// holds (DESIGN.md, *Draft 3* and *Drafts 0 to 2*).
    #[must_use]
    pub(crate) fn draft3_forms(self) -> bool {
        Draft::of(self.spec_version) <= Draft::Draft3
    }

    /// Whether this is draft 0, 1 or 2, which write `optional`, `requires`, `minimumCanEqual`,
    /// `maximumCanEqual` and `maxDecimal`, and a `$ref` fragment of property names.
    #[must_use]
    pub(crate) fn before_draft3(self) -> bool {
        Draft::of(self.spec_version) <= Draft::Draft2
    }

    /// What separates the property names of a `$ref` fragment in drafts 0 to 2, which have no JSON
    /// Pointer: `.` in drafts 0 and 1 (`#definitions.a`, draft-01 §6.2.1), `/` in draft 2
    /// (`#definitions/a`, draft-02 §6.2.2).
    #[must_use]
    pub(crate) fn fragment_delimiter(self) -> Option<char> {
        match Draft::of(self.spec_version) {
            Draft::Draft0 => Some('.'),
            Draft::Draft2 => Some('/'),
            _ => None,
        }
    }

    /// The JSON Pointer a `$ref` with `fragment` (what follows its `#`) names in a document of this
    /// draft, which decides how a fragment is written whatever the draft of the `$ref` itself:
    /// see [`Dialect::fragment_delimiter`]. `None` when it holds none: an anchor, or an escape
    /// that does not decode.
    #[must_use]
    pub(crate) fn fragment_pointer(self, fragment: &str) -> Option<JsonPointer> {
        if let Some(delimiter) = self.fragment_delimiter() {
            let names: Vec<String> = delimited_segments(fragment, delimiter)?;
            return Some(JsonPointer::from_segments(names.iter().map(String::as_str)));
        }
        JsonPointer::try_from(fragment_to_pointer(fragment)?.as_ref()).ok()
    }

    /// Whether this is draft 0 or 1, which do not ask the values of `type`, `disallow` and
    /// `enum` to be distinct.
    #[must_use]
    pub(crate) fn before_draft2(self) -> bool {
        Draft::of(self.spec_version) == Draft::Draft0
    }

    /// Whether this is a draft from 0 to 3 with only its own keywords, the default: its forms
    /// keep their names, and a draft 4 keyword it does not define is an unknown one.
    #[must_use]
    pub(crate) fn strict_draft3(self) -> bool {
        self.draft3_forms() && !self.lenient_draft3_keywords
    }

    /// The keyword whose array of subschemas all apply: `extends` in drafts 0 to 2 and
    /// strict draft 3, `allOf` elsewhere.
    #[must_use]
    pub(crate) fn all_of_keyword(self) -> &'static str {
        if self.strict_draft3() {
            "extends"
        } else {
            "allOf"
        }
    }

    /// The keyword whose array of subschemas are alternatives: `type` in drafts 0 to 2 and
    /// strict draft 3 (§5.1), `anyOf` elsewhere.
    #[must_use]
    pub(crate) fn any_of_keyword(self) -> &'static str {
        if self.strict_draft3() {
            "type"
        } else {
            "anyOf"
        }
    }

    /// Whether this dialect's specification defines the format `name`, whether or not its text says
    /// enough to check it (`phone` in drafts 0 to 3). A format a draft does not define is an
    /// unknown format there (drafts 4 to 7: ignored), even when a later draft defines it. Drafts
    /// 0 to 2 also define every media type without parameters (`image/png`) as a format.
    #[must_use]
    pub fn defines_format(&self, name: &str) -> bool {
        self.formats().any(|format| format == name) || (self.before_draft3() && is_media_type(name))
    }

    /// The names of the formats this dialect's specification lists.
    pub(crate) fn formats(self) -> impl Iterator<Item = &'static str> {
        // Draft 0 §5.19, draft 3 §5.23.
        const DRAFTS_0_TO_3: &[&str] = &[
            "color",
            "date",
            "date-time",
            "email",
            "ip-address",
            "ipv6",
            "phone",
            "regex",
            "style",
            "time",
            "uri",
            "utc-millisec",
        ];
        const DRAFTS_0_TO_2: &[&str] = &[
            "country",
            "locality",
            "postal-code",
            "region",
            "street-address",
        ];
        const DRAFT3: &[&str] = &["host-name"];
        const DRAFT4: &[&str] = &["date-time", "email", "hostname", "ipv4", "ipv6", "uri"];
        // Draft 6 renamed it `uri-reference`.
        const DRAFT5: &[&str] = &["uriref"];
        const DRAFT6: &[&str] = &["json-pointer", "uri-reference", "uri-template"];
        const DRAFT7: &[&str] = &[
            "date",
            "idn-email",
            "idn-hostname",
            "iri",
            "iri-reference",
            "regex",
            "relative-json-pointer",
            "time",
        ];
        const DRAFT2019: &[&str] = &["duration", "uuid"];
        let lists: &'static [&'static [&'static str]] = match self.spec_version {
            SpecVersion::Draft00 | SpecVersion::Draft01 | SpecVersion::Draft02 => {
                &[DRAFTS_0_TO_3, DRAFTS_0_TO_2]
            }
            SpecVersion::Draft03 => &[DRAFTS_0_TO_3, DRAFT3],
            SpecVersion::Draft04 => &[DRAFT4],
            SpecVersion::Draft05 => &[DRAFT4, DRAFT5],
            SpecVersion::Draft06 => &[DRAFT4, DRAFT6],
            SpecVersion::Draft07 => &[DRAFT4, DRAFT6, DRAFT7],
            SpecVersion::Draft201909 | SpecVersion::Draft202012 => {
                &[DRAFT4, DRAFT6, DRAFT7, DRAFT2019]
            }
        };
        lists.iter().copied().flatten().copied()
    }

    /// Every keyword this dialect's metaschema defines, sorted by name.
    #[must_use]
    pub fn keywords(&self) -> &'static [Keyword] {
        &self.table().keywords
    }

    fn table(&self) -> &'static Table {
        match Draft::of(self.spec_version) {
            Draft::Draft0 => &DRAFT0_TABLE,
            Draft::Draft2 => &DRAFT2_TABLE,
            Draft::Draft3 if self.lenient_draft3_keywords => &LENIENT_DRAFT3_TABLE,
            Draft::Draft3 => &DRAFT3_TABLE,
            Draft::Draft4 => &DRAFT4_TABLE,
            Draft::Draft6 => &DRAFT6_TABLE,
            Draft::Draft7 => &DRAFT7_TABLE,
            Draft::Draft201909 => &DRAFT201909_TABLE,
            Draft::Draft202012 => &DRAFT202012_TABLE,
        }
    }

    /// Whether some draft from 4 to 2020-12 defines the keyword `name` (the ones only drafts
    /// 0 to 3 define are not counted).
    #[must_use]
    pub(crate) fn is_standard_keyword(name: &str) -> bool {
        STANDARD_KEYWORDS.binary_search(&name).is_ok()
    }

    /// Whether only drafts from 0 to 3 define the keyword `name`: the ones
    /// [`is_standard_keyword`](Dialect::is_standard_keyword) does not count.
    #[must_use]
    pub(crate) fn is_draft3_only_keyword(name: &str) -> bool {
        matches!(
            name,
            "disallow"
                | "divisibleBy"
                | "extends"
                | "maxDecimal"
                | "maximumCanEqual"
                | "minimumCanEqual"
                | "optional"
                | "requires"
        )
    }

    /// The keyword named `name`, when this dialect defines it.
    #[must_use]
    pub fn keyword(&self, name: &str) -> Option<&'static Keyword> {
        self.table().find(name)
    }

    /// The vocabularies the draft's metaschema declares (empty before 2019-09).
    #[must_use]
    pub fn vocabularies(&self) -> &'static [Vocabulary] {
        match Draft::of(self.spec_version) {
            Draft::Draft0
            | Draft::Draft2
            | Draft::Draft3
            | Draft::Draft4
            | Draft::Draft6
            | Draft::Draft7 => &[],
            Draft::Draft201909 => DRAFT201909_VOCABULARIES,
            Draft::Draft202012 => DRAFT202012_VOCABULARIES,
        }
    }
}

impl Default for Dialect {
    /// Draft 2020-12, the latest supported draft.
    fn default() -> Self {
        Dialect::for_spec_version(SpecVersion::Draft202012)
    }
}

/// Something about a schema's dialect that the caller should know, even though parsing
/// succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialectWarning {
    /// `$schema` names a metaschema this library does not recognise; the schema uses the
    /// fallback draft instead
    /// ([`default_spec_version`](super::JsonSchemaSettings::default_spec_version), Draft 2020-12
    /// by default).
    UnknownSchemaUri {
        /// The unrecognised `$schema` value.
        uri: String,
        /// The draft used instead.
        fallback: SpecVersion,
    },
}

impl fmt::Display for DialectWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialectWarning::UnknownSchemaUri { uri, fallback } => {
                write!(f, "unknown $schema \"{uri}\"; using {fallback} rules")
            }
        }
    }
}

/// A schema's effective [`Dialect`] together with any [`DialectWarning`]s from choosing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDialect {
    /// The effective rules.
    pub dialect: Dialect,
    /// Warnings raised while choosing the rules, in the order they were found.
    pub warnings: Vec<DialectWarning>,
}

impl crate::diagnostics::HasDiagnostic for DialectWarning {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            DialectWarning::UnknownSchemaUri { .. } => {
                crate::diagnostics::UNKNOWN_SCHEMA_URI_FALLBACK
            }
        }
    }
}

/// Whether `name` is a media type without parameters: two RFC 2045 §5.1 tokens around a `/`.
fn is_media_type(name: &str) -> bool {
    let token = |text: &str| -> bool {
        !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&b))
    };
    name.split_once('/')
        .is_some_and(|(kind, subtype)| token(kind) && token(subtype))
}

#[cfg(test)]
mod tests {
    use super::{
        ContentMode, Dialect, ExclusiveBounds, FormatMode, IntegerSemantics, Keyword, RefSiblings,
        SubschemaPosition, Vocabulary,
    };
    use crate::json_schema::{JsonSchemaSettings, SpecVersion};
    use std::collections::BTreeSet;

    #[test]
    fn content_mode_asserts_only_in_draft7() {
        let expected: Vec<(SpecVersion, ContentMode)> = vec![
            (SpecVersion::Draft04, ContentMode::Annotation),
            (SpecVersion::Draft06, ContentMode::Annotation),
            (SpecVersion::Draft07, ContentMode::Assertion),
            (SpecVersion::Draft201909, ContentMode::Annotation),
            (SpecVersion::Draft202012, ContentMode::Annotation),
        ];
        let actual: Vec<(SpecVersion, ContentMode)> = expected
            .iter()
            .map(|(v, _)| (*v, Dialect::for_spec_version(*v).content_mode))
            .collect();
        assert_eq!(expected, actual);
    }

    fn names(dialect: Dialect) -> Vec<&'static str> {
        dialect.keywords().iter().map(|k| k.name).collect()
    }

    #[test]
    fn draft4_dialect_flags() {
        let expected: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            RefSiblings::Ignored,
            IntegerSemantics::Lexical,
            FormatMode::Assertion,
            ExclusiveBounds::BooleanModifier,
        );
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft04);
        let actual: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            d.ref_siblings,
            d.integer_semantics,
            d.format_mode,
            d.exclusive_bounds,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_dialect_flags() {
        let expected: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            RefSiblings::Ignored,
            IntegerSemantics::Numeric,
            FormatMode::Assertion,
            ExclusiveBounds::Numeric,
        );
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft06);
        let actual: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            d.ref_siblings,
            d.integer_semantics,
            d.format_mode,
            d.exclusive_bounds,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_dialect_flags() {
        let expected: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            RefSiblings::Ignored,
            IntegerSemantics::Numeric,
            FormatMode::Assertion,
            ExclusiveBounds::Numeric,
        );
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        let actual: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            d.ref_siblings,
            d.integer_semantics,
            d.format_mode,
            d.exclusive_bounds,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft201909_dialect_flags() {
        let expected: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            RefSiblings::Evaluated,
            IntegerSemantics::Numeric,
            FormatMode::Annotation,
            ExclusiveBounds::Numeric,
        );
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft201909);
        let actual: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            d.ref_siblings,
            d.integer_semantics,
            d.format_mode,
            d.exclusive_bounds,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft202012_dialect_flags() {
        let expected: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            RefSiblings::Evaluated,
            IntegerSemantics::Numeric,
            FormatMode::Annotation,
            ExclusiveBounds::Numeric,
        );
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        let actual: (RefSiblings, IntegerSemantics, FormatMode, ExclusiveBounds) = (
            d.ref_siblings,
            d.integer_semantics,
            d.format_mode,
            d.exclusive_bounds,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_dialect_is_draft202012() {
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        let actual: Dialect = Dialect::default();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft05_has_draft4s_keywords() {
        let expected: (Vec<&'static str>, &'static str) =
            (names(Dialect::for_spec_version(SpecVersion::Draft04)), "id");
        let d: Dialect = Dialect::for_spec_version(SpecVersion::Draft05);
        let actual: (Vec<&'static str>, &'static str) = (names(d), d.id_keyword());
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_0_to_2_have_their_own_keywords() {
        let shared: [&'static str; 26] = [
            "$ref",
            "$schema",
            "additionalProperties",
            "contentEncoding",
            "default",
            "description",
            "disallow",
            "enum",
            "extends",
            "format",
            "id",
            "items",
            "maxItems",
            "maxLength",
            "maximum",
            "maximumCanEqual",
            "minItems",
            "minLength",
            "minimum",
            "minimumCanEqual",
            "optional",
            "pattern",
            "properties",
            "requires",
            "title",
            "type",
        ];
        let with = |own: &[&'static str]| -> Vec<&'static str> {
            let mut names: Vec<&'static str> = [&shared, own].concat();
            names.sort_unstable();
            names
        };
        let expected: [Vec<&'static str>; 3] = [
            with(&["maxDecimal"]),
            with(&["maxDecimal"]),
            with(&["divisibleBy", "uniqueItems"]),
        ];
        let actual: [Vec<&'static str>; 3] = [
            SpecVersion::Draft00,
            SpecVersion::Draft01,
            SpecVersion::Draft02,
        ]
        .map(|draft| names(Dialect::for_spec_version(draft)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_only_drafts_0_to_3_define_are_not_standard() {
        let old: BTreeSet<&'static str> = [
            SpecVersion::Draft00,
            SpecVersion::Draft02,
            SpecVersion::Draft03,
        ]
        .into_iter()
        .flat_map(|draft| names(Dialect::for_spec_version(draft)))
        .collect();
        let expected: Vec<bool> = old
            .iter()
            .map(|name| !Dialect::is_standard_keyword(name))
            .collect();
        let actual: Vec<bool> = old
            .iter()
            .map(|name| Dialect::is_draft3_only_keyword(name))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 3 has draft 4's keywords plus its own `disallow`, `divisibleBy` and `extends`, and
    /// draft 4's flags (`id`, boolean bounds, lexical integers, no boolean schemas).
    #[test]
    fn draft03_lacks_the_keywords_draft4_added() {
        let mut expected: Vec<&'static str> =
            names(Dialect::for_spec_version(SpecVersion::Draft04));
        expected.retain(|keyword| {
            ![
                "allOf",
                "anyOf",
                "definitions",
                "maxProperties",
                "minProperties",
                "multipleOf",
                "not",
                "oneOf",
            ]
            .contains(keyword)
        });
        expected.extend(["disallow", "divisibleBy", "extends"]);
        expected.sort_unstable();
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft03));
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_draft03_adds_its_own_keywords_to_draft4s() {
        let draft4: Dialect = Dialect::for_spec_version(SpecVersion::Draft04);
        let draft3: Dialect = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(true)
            .build()
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(SpecVersion::Draft03));
        let mut keywords: Vec<&'static str> = names(draft4);
        keywords.extend(["disallow", "divisibleBy", "extends"]);
        keywords.sort_unstable();
        let expected = (
            keywords,
            Some(SubschemaPosition::SingleOrArray),
            "id",
            false,
            (
                draft4.ref_siblings,
                draft4.integer_semantics,
                draft4.format_mode,
                draft4.content_mode,
                draft4.exclusive_bounds,
            ),
            (true, false),
        );
        let actual = (
            names(draft3),
            draft3.keyword("type").and_then(|k| k.subschemas),
            draft3.id_keyword(),
            draft3.boolean_schemas(),
            (
                draft3.ref_siblings,
                draft3.integer_semantics,
                draft3.format_mode,
                draft3.content_mode,
                draft3.exclusive_bounds,
            ),
            (draft3.draft3_forms(), draft4.draft3_forms()),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_keyword_is_id() {
        let expected: &str = "id";
        let actual: &str = Dialect::for_spec_version(SpecVersion::Draft04).id_keyword();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_keyword_is_dollar_id() {
        let expected: &str = "$id";
        let actual: &str = Dialect::for_spec_version(SpecVersion::Draft06).id_keyword();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_keywords() {
        let expected: Vec<&'static str> = vec![
            "$ref",
            "$schema",
            "additionalItems",
            "additionalProperties",
            "allOf",
            "anyOf",
            "default",
            "definitions",
            "dependencies",
            "description",
            "enum",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "format",
            "id",
            "items",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "not",
            "oneOf",
            "pattern",
            "patternProperties",
            "properties",
            "required",
            "title",
            "type",
            "uniqueItems",
        ];
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft04));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_keywords() {
        let expected: Vec<&'static str> = vec![
            "$id",
            "$ref",
            "$schema",
            "additionalItems",
            "additionalProperties",
            "allOf",
            "anyOf",
            "const",
            "contains",
            "default",
            "definitions",
            "dependencies",
            "description",
            "enum",
            "examples",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "format",
            "items",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "not",
            "oneOf",
            "pattern",
            "patternProperties",
            "properties",
            "propertyNames",
            "required",
            "title",
            "type",
            "uniqueItems",
        ];
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft06));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_keywords() {
        let expected: Vec<&'static str> = vec![
            "$comment",
            "$id",
            "$ref",
            "$schema",
            "additionalItems",
            "additionalProperties",
            "allOf",
            "anyOf",
            "const",
            "contains",
            "contentEncoding",
            "contentMediaType",
            "default",
            "definitions",
            "dependencies",
            "description",
            "else",
            "enum",
            "examples",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "format",
            "if",
            "items",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "not",
            "oneOf",
            "pattern",
            "patternProperties",
            "properties",
            "propertyNames",
            "readOnly",
            "required",
            "then",
            "title",
            "type",
            "uniqueItems",
            "writeOnly",
        ];
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft07));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft201909_keywords() {
        let expected: Vec<&'static str> = vec![
            "$anchor",
            "$comment",
            "$defs",
            "$id",
            "$recursiveAnchor",
            "$recursiveRef",
            "$ref",
            "$schema",
            "$vocabulary",
            "additionalItems",
            "additionalProperties",
            "allOf",
            "anyOf",
            "const",
            "contains",
            "contentEncoding",
            "contentMediaType",
            "contentSchema",
            "default",
            "definitions",
            "dependencies",
            "dependentRequired",
            "dependentSchemas",
            "deprecated",
            "description",
            "else",
            "enum",
            "examples",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "format",
            "if",
            "items",
            "maxContains",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minContains",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "not",
            "oneOf",
            "pattern",
            "patternProperties",
            "properties",
            "propertyNames",
            "readOnly",
            "required",
            "then",
            "title",
            "type",
            "unevaluatedItems",
            "unevaluatedProperties",
            "uniqueItems",
            "writeOnly",
        ];
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft201909));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft202012_keywords() {
        let expected: Vec<&'static str> = vec![
            "$anchor",
            "$comment",
            "$defs",
            "$dynamicAnchor",
            "$dynamicRef",
            "$id",
            "$ref",
            "$schema",
            "$vocabulary",
            "additionalProperties",
            "allOf",
            "anyOf",
            "const",
            "contains",
            "contentEncoding",
            "contentMediaType",
            "contentSchema",
            "default",
            "definitions",
            "dependencies",
            "dependentRequired",
            "dependentSchemas",
            "deprecated",
            "description",
            "else",
            "enum",
            "examples",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "format",
            "if",
            "items",
            "maxContains",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minContains",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "not",
            "oneOf",
            "pattern",
            "patternProperties",
            "prefixItems",
            "properties",
            "propertyNames",
            "readOnly",
            "required",
            "then",
            "title",
            "type",
            "unevaluatedItems",
            "unevaluatedProperties",
            "uniqueItems",
            "writeOnly",
        ];
        let actual: Vec<&'static str> = names(Dialect::for_spec_version(SpecVersion::Draft202012));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft201909_items_holds_schema_or_array() {
        let expected: Option<&Keyword> = Some(&Keyword {
            name: "items",
            subschemas: Some(SubschemaPosition::SingleOrArray),
        });
        let actual: Option<&Keyword> =
            Dialect::for_spec_version(SpecVersion::Draft201909).keyword("items");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft202012_items_holds_one_schema() {
        let expected: Option<&Keyword> = Some(&Keyword {
            name: "items",
            subschemas: Some(SubschemaPosition::Single),
        });
        let actual: Option<&Keyword> =
            Dialect::for_spec_version(SpecVersion::Draft202012).keyword("items");
        assert_eq!(expected, actual);
    }

    #[test]
    fn keyword_lookup_finds_every_keyword_of_every_draft() {
        let lenient_draft3: Dialect = Dialect {
            lenient_draft3_keywords: true,
            ..Dialect::for_spec_version(SpecVersion::Draft03)
        };
        let dialects: Vec<Dialect> = [
            SpecVersion::Draft00,
            SpecVersion::Draft01,
            SpecVersion::Draft02,
            SpecVersion::Draft03,
            SpecVersion::Draft04,
            SpecVersion::Draft05,
            SpecVersion::Draft06,
            SpecVersion::Draft07,
            SpecVersion::Draft201909,
            SpecVersion::Draft202012,
        ]
        .into_iter()
        .map(Dialect::for_spec_version)
        .chain([lenient_draft3])
        .collect();
        let expected: Vec<Option<&Keyword>> = dialects
            .iter()
            .flat_map(|dialect| dialect.keywords().iter().map(Some))
            .collect();
        let actual: Vec<Option<&Keyword>> = dialects
            .iter()
            .flat_map(|dialect| dialect.keywords().iter().map(|k| dialect.keyword(k.name)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn keyword_lookup_misses_names_that_no_keyword_starts_like() {
        let expected: [Option<&Keyword>; 5] = [None; 5];
        let actual: [Option<&Keyword>; 5] =
            ["", "\0", "zzz", "{", "\u{ff}type"].map(|name| Dialect::default().keyword(name));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keyword_lookup_misses_unknown_keyword() {
        let expected: Option<&Keyword> = None;
        let actual: Option<&Keyword> = Dialect::default().keyword("notAKeyword");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_has_no_vocabularies() {
        let expected: &[Vocabulary] = &[];
        let actual: &[Vocabulary] = Dialect::for_spec_version(SpecVersion::Draft07).vocabularies();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft201909_vocabularies_match_metaschema() {
        let expected: Vec<(&str, bool)> = vec![
            ("https://json-schema.org/draft/2019-09/vocab/core", true),
            (
                "https://json-schema.org/draft/2019-09/vocab/applicator",
                true,
            ),
            (
                "https://json-schema.org/draft/2019-09/vocab/validation",
                true,
            ),
            (
                "https://json-schema.org/draft/2019-09/vocab/meta-data",
                true,
            ),
            ("https://json-schema.org/draft/2019-09/vocab/format", false),
            ("https://json-schema.org/draft/2019-09/vocab/content", true),
        ];
        let actual: Vec<(&str, bool)> = Dialect::for_spec_version(SpecVersion::Draft201909)
            .vocabularies()
            .iter()
            .map(|v| (v.uri, v.required))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft202012_vocabularies_match_metaschema() {
        let expected: Vec<(&str, bool)> = vec![
            ("https://json-schema.org/draft/2020-12/vocab/core", true),
            (
                "https://json-schema.org/draft/2020-12/vocab/applicator",
                true,
            ),
            (
                "https://json-schema.org/draft/2020-12/vocab/unevaluated",
                true,
            ),
            (
                "https://json-schema.org/draft/2020-12/vocab/validation",
                true,
            ),
            (
                "https://json-schema.org/draft/2020-12/vocab/meta-data",
                true,
            ),
            (
                "https://json-schema.org/draft/2020-12/vocab/format-annotation",
                true,
            ),
            ("https://json-schema.org/draft/2020-12/vocab/content", true),
        ];
        let actual: Vec<(&str, bool)> = Dialect::for_spec_version(SpecVersion::Draft202012)
            .vocabularies()
            .iter()
            .map(|v| (v.uri, v.required))
            .collect();
        assert_eq!(expected, actual);
    }
}
