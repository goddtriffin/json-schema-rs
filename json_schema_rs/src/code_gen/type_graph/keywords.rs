//! The keywords of a schema object the validator evaluates: the only way the type-graph builder
//! reads one.
//!
//! The parsed model holds every keyword its fields know, whatever the dialect. Which of them
//! count is the dialect's to say: a custom metaschema's `$vocabulary` may leave out the
//! applicator or the validation vocabulary, a draft may not define `const` or `if`, and before
//! 2019-09 a `$ref` makes its siblings ignored. A type built from a keyword the validator ignores
//! rejects what the schema accepts, and a schema reached through one is not evaluated.
//! [`Keywords`] hides those keywords under the rules the validator reads a schema by, so no place
//! that shapes a type has to ask.

use crate::json_schema::{
    Dialect, FormatMode, JsonSchema, RefSiblings, Schema, TypeSet, VocabularyKind, vocabulary_read,
};
use serde_json::{Number, Value};
use std::collections::BTreeMap;

/// A schema object with no keyword.
static EMPTY: std::sync::OnceLock<JsonSchema> = std::sync::OnceLock::new();

/// An empty schema object, for a `true` branch.
pub(super) fn empty_schema() -> &'static JsonSchema {
    EMPTY.get_or_init(JsonSchema::default)
}

/// The evaluated keywords of a schema object. A keyword its dialect does not evaluate reads as
/// absent. Annotations, identifiers and `x-rust-type` decide no verdict and are read from the
/// schema itself.
#[derive(Clone, Copy)]
pub(super) struct Keywords<'r> {
    schema: &'r JsonSchema,
    dialect: Dialect,
    /// Whether anything but `$ref` counts.
    siblings: bool,
    /// The schema when the validation vocabulary is read, else an empty one.
    assertions: &'r JsonSchema,
    /// The schema when the applicator vocabulary is read, else an empty one.
    applicators: &'r JsonSchema,
}

impl<'r> Keywords<'r> {
    /// The keywords of `schema`, a schema object evaluated in `dialect`.
    pub(super) fn of(schema: &'r JsonSchema, dialect: Dialect) -> Keywords<'r> {
        let siblings: bool =
            schema.ref_.is_none() || dialect.ref_siblings == RefSiblings::Evaluated;
        let read = |vocabulary: VocabularyKind| -> &'r JsonSchema {
            if siblings && dialect.vocabulary_active(vocabulary) {
                schema
            } else {
                empty_schema()
            }
        };
        Keywords {
            schema,
            dialect,
            siblings,
            assertions: read(VocabularyKind::Validation),
            applicators: read(VocabularyKind::Applicator),
        }
    }

    pub(super) fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Whether the keywords beside a `$ref` count (always, without one).
    pub(super) fn siblings(&self) -> bool {
        self.siblings
    }

    pub(super) fn ref_(&self) -> Option<&'r str> {
        self.schema.ref_.as_deref()
    }

    pub(super) fn type_(&self) -> Option<TypeSet> {
        self.assertions.type_.filter(|_| self.defines("type"))
    }

    pub(super) fn enum_values(&self) -> Option<&'r Vec<Value>> {
        self.assertions
            .enum_values
            .as_ref()
            .filter(|_| self.defines("enum"))
    }

    /// `const`, from draft 6: before, it is an unknown keyword.
    pub(super) fn const_value(&self) -> Option<&'r Value> {
        self.assertions
            .const_value
            .as_ref()
            .filter(|_| self.defines("const"))
    }

    pub(super) fn minimum(&self) -> Option<&'r Number> {
        self.assertions.minimum.as_ref()
    }

    pub(super) fn maximum(&self) -> Option<&'r Number> {
        self.assertions.maximum.as_ref()
    }

    pub(super) fn exclusive_minimum(&self) -> Option<&'r Number> {
        self.assertions.exclusive_minimum.as_ref()
    }

    pub(super) fn exclusive_maximum(&self) -> Option<&'r Number> {
        self.assertions.exclusive_maximum.as_ref()
    }

    pub(super) fn multiple_of(&self) -> Option<&'r Number> {
        self.assertions
            .multiple_of
            .as_ref()
            .filter(|_| self.draft_forms())
    }

    pub(super) fn min_length(&self) -> Option<u64> {
        self.assertions.min_length
    }

    pub(super) fn max_length(&self) -> Option<u64> {
        self.assertions.max_length
    }

    pub(super) fn pattern(&self) -> Option<&'r String> {
        self.assertions.pattern.as_ref()
    }

    pub(super) fn min_items(&self) -> Option<u64> {
        self.assertions.min_items
    }

    pub(super) fn max_items(&self) -> Option<u64> {
        self.assertions.max_items
    }

    pub(super) fn unique_items(&self) -> Option<bool> {
        self.assertions.unique_items
    }

    pub(super) fn required(&self) -> Option<&'r [String]> {
        self.assertions.required.as_deref()
    }

    /// `format`, where the dialect asserts formats or has a vocabulary that names the keyword.
    pub(super) fn format(&self) -> Option<&'r String> {
        self.schema.format.as_ref().filter(|_| {
            self.siblings
                && (self.dialect.format_mode == FormatMode::Assertion
                    || self
                        .dialect
                        .vocabulary_active(VocabularyKind::FormatAnnotation)
                    || self
                        .dialect
                        .vocabulary_active(VocabularyKind::FormatAssertion))
        })
    }

    pub(super) fn properties(&self) -> &'r BTreeMap<String, Schema> {
        &self.applicators.properties
    }

    pub(super) fn additional_properties(&self) -> Option<&'r Schema> {
        self.applicators.additional_properties.as_ref()
    }

    pub(super) fn items(&self) -> Option<&'r Schema> {
        self.applicators.items.as_ref()
    }

    pub(super) fn all_of(&self) -> Option<&'r [Schema]> {
        self.applicators
            .all_of
            .as_deref()
            .filter(|_| self.draft_forms())
    }

    pub(super) fn any_of(&self) -> Option<&'r [Schema]> {
        self.applicators
            .any_of
            .as_deref()
            .filter(|_| self.draft_forms())
    }

    pub(super) fn one_of(&self) -> Option<&'r [Schema]> {
        self.applicators
            .one_of
            .as_deref()
            .filter(|_| !self.dialect.strict_draft3())
    }

    /// The value of `keyword`, one the model keeps raw (`if`, `patternProperties`, ...).
    pub(super) fn raw(&self, keyword: &str) -> Option<&'r Value> {
        // The schema's own keys first: they are usually absent.
        self.schema
            .extensions
            .get(keyword)
            .filter(|_| self.evaluates(keyword))
    }

    /// The names of the evaluated keywords the model keeps raw.
    pub(super) fn raw_names(&self) -> impl Iterator<Item = &'r str> {
        let keywords: Keywords<'r> = *self;
        self.schema
            .extensions
            .keys()
            .map(String::as_str)
            .filter(move |keyword| keywords.evaluates(keyword))
    }

    /// Whether `keyword` (kept raw) has at least one entry.
    pub(super) fn has_entries(&self, keyword: &str) -> bool {
        match self.raw(keyword) {
            Some(Value::Object(entries)) => !entries.is_empty(),
            Some(Value::Array(entries)) => !entries.is_empty(),
            _ => false,
        }
    }

    fn defines(&self, keyword: &str) -> bool {
        self.dialect.keyword(keyword).is_some()
    }

    /// Whether `allOf`, `anyOf` and `multipleOf` count. Strict draft 3 has `extends`, `type` and
    /// `divisibleBy` in their place, which the model holds in the same fields and marks.
    fn draft_forms(&self) -> bool {
        self.schema.draft3_forms || !self.dialect.strict_draft3()
    }

    /// Whether the dialect evaluates `keyword`, one the model keeps raw: it defines the keyword,
    /// and the vocabulary that holds it is read.
    fn evaluates(&self, keyword: &str) -> bool {
        if !self.siblings || !self.defines(keyword) {
            return false;
        }
        let vocabulary: VocabularyKind = match keyword {
            "minProperties" | "maxProperties" | "minContains" | "maxContains"
            | "dependentRequired" | "divisibleBy" => VocabularyKind::Validation,
            "patternProperties" | "propertyNames" | "dependentSchemas" | "dependencies"
            | "contains" | "not" | "disallow" | "if" | "then" | "else" | "prefixItems"
            | "additionalItems" | "items" => VocabularyKind::Applicator,
            "unevaluatedProperties" | "unevaluatedItems" => VocabularyKind::Unevaluated,
            _ => return true,
        };
        vocabulary_read(self.dialect, vocabulary)
    }
}
