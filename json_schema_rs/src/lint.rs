//! Schema lint: likely mistakes in a schema document that validation silently accepts.
//!
//! [`lint`] reads a document as written and returns one [`LintFinding`] per likely mistake,
//! each with a stable [`LintRule`], the JSON Pointer of the keyword at fault and a message. It
//! changes nothing: parsing, compiling and validating never run it, and a finding never changes
//! a verdict. Why the rules are what they are: DESIGN.md, *Schema lint*.
//!
//! | Code | Rule | Severity | Example | Why it is likely a mistake |
//! |---|---|---|---|---|
//! | `JSRS02001` | `unknown-keyword` | warning | `{"minLenght": 1}` | No draft defines it, and it is one or two edits from a keyword, so it is likely a typo. |
//! | `JSRS02002` | `other-draft-keyword` | warning | `{"$schema": ".../draft-07/schema#", "$defs": {}}` | Another draft defines it; this one ignores it. |
//! | `JSRS02003` | `inapplicable-keyword` | warning | `{"type": "integer", "minLength": 1}` | It constrains a type that `type` excludes, so it never applies. |
//! | `JSRS02004` | `required-undeclared` | error | `{"required": ["b"], "additionalProperties": false}` | The property is required and forbidden: no object is valid. |
//! | `JSRS02005` | `unreachable-definition` | warning | `{"type": "object", "$defs": {"a": {}}}` | No `$ref` the schema uses reaches it. |
//! | `JSRS02006` | `items-array` | error | `{"items": [{}, {}]}` (2020-12) | 2020-12 writes a tuple as `prefixItems`. |
//! | `JSRS02007` | `enum-with-const` | warning | `{"enum": [1, 2], "const": 1}` | `const` alone decides; `enum` is redundant or contradicts it. |
//! | `JSRS02008` | `empty-combinator` | error | `{"anyOf": []}` | No draft allows an empty `allOf`, `anyOf` or `oneOf`. |
//! | `JSRS02009` | `ignored-ref-sibling` | warning | `{"$ref": "#/definitions/a", "minLength": 1}` (draft 7) | Drafts 4 to 7 ignore the keywords beside a `$ref`. |
//! | `JSRS02010` | `dependent-required-undeclared` | warning | `{"dependentRequired": {"a": ["b"]}, "properties": {"a": {}}, "additionalProperties": false}` | An object with `a` needs `b`, which is forbidden. |
//! | `JSRS02011` | `required-unevaluated` | error | `{"required": ["b"], "unevaluatedProperties": false}` | The property is required, and nothing evaluates it, so it is forbidden: no object is valid. |
//! | `JSRS02012` | `inapplicable-format` | warning | `{"type": "integer", "format": "email"}` | The format describes a type that `type` excludes, so it never applies. |
//!
//! A rule that does not suit a schema is left out by naming it in [`lint`]'s `allow` list; a
//! [`LintRule`] parses from its name (`"unknown-keyword".parse()`).
//!
//! # Example
//!
//! ```
//! use json_schema_rs::JsonSchemaSettings;
//! use json_schema_rs::lint::{LintFinding, LintRule, lint};
//! use serde_json::json;
//!
//! let schema = json!({"type": "string", "minLenght": 1});
//! let findings: Vec<LintFinding> = lint(&schema, &JsonSchemaSettings::default(), &[])?;
//! assert_eq!(LintRule::UnknownKeyword, findings[0].rule);
//! assert_eq!(
//!     "/minLenght: \"minLenght\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"minLength\"? [unknown-keyword]",
//!     findings[0].to_string()
//! );
//!
//! let allowed: Vec<LintFinding> =
//!     lint(&schema, &JsonSchemaSettings::default(), &[LintRule::UnknownKeyword])?;
//! assert!(allowed.is_empty());
//! # Ok::<(), json_schema_rs::OpenApiError>(())
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::str::FromStr;

use serde_json::{Map, Value};

use crate::diagnostics::{self, Diagnostic, HasDiagnostic};
use crate::json_pointer::{JsonPointer, fragment_to_pointer};
use crate::json_schema::dialect::{Dialect, RefSiblings, SubschemaPosition};
use crate::json_schema::json_schema::opens_embedded_resource;
use crate::json_schema::{
    InputFormat, JsonSchemaSettings, OpenApiError, OpenApiKeywords, SchemaObjects, SpecVersion,
    schema_objects,
};
use crate::validator::ecma_regex;

/// A lint rule. Each has a stable id and a fixed [`Severity`](diagnostics::Severity), both in its [`LintRule::diagnostic`];
/// the module docs list them with an example each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum LintRule {
    /// A key no draft (4 to 2020-12) defines as a keyword, within one edit (two for keys longer
    /// than seven characters) of a keyword of the schema's draft: a likely typo. Any other
    /// unknown key is an extension (`nullable`, `errorMessage`, `x-*`) and is not reported.
    UnknownKeyword,
    /// A keyword another draft defines, but not the schema's own. Annotations (`examples`,
    /// `readOnly`, `$comment`...) and a keyword a reference points into (`#/$defs/a` in draft 7)
    /// are not reported.
    OtherDraftKeyword,
    /// A keyword that constrains only one type (`minLength` strings, `minimum` numbers,
    /// `items` arrays, `properties` objects), beside a `type` that excludes that type.
    InapplicableKeyword,
    /// A `required` property that `additionalProperties: false` forbids: neither `properties`
    /// nor a `patternProperties` pattern allows it.
    RequiredUndeclared,
    /// A `$defs` or `definitions` entry, at any depth, that no `$ref` reachable from the root
    /// schema reaches.
    UnreachableDefinition,
    /// An array `items` in a draft where `items` is one schema (2020-12).
    ItemsArray,
    /// `enum` and `const` in one schema object.
    EnumWithConst,
    /// An empty `allOf`, `anyOf` or `oneOf`.
    EmptyCombinator,
    /// A keyword beside a `$ref` whose siblings are ignored: drafts 4 to 7, unless
    /// [`JsonSchemaSettings::ref_siblings`] evaluates them. Annotations, identifiers, definitions,
    /// a keyword a reference points into and one that only restates the target's are not reported.
    IgnoredRefSibling,
    /// A property `dependentRequired` (or an array in `dependencies`) names that
    /// `additionalProperties: false` forbids, as in [`LintRule::RequiredUndeclared`].
    DependentRequiredUndeclared,
    /// A `required` property that `unevaluatedProperties: false` forbids: no keyword beside it, in
    /// a subschema applied in place or behind a `$ref` can evaluate it.
    RequiredUnevaluated,
    /// A `format` that describes only strings, or only numbers, beside a `type` that excludes
    /// them.
    InapplicableFormat,
}

impl LintRule {
    /// Every rule.
    pub const ALL: [LintRule; 12] = [
        LintRule::UnknownKeyword,
        LintRule::OtherDraftKeyword,
        LintRule::InapplicableKeyword,
        LintRule::RequiredUndeclared,
        LintRule::UnreachableDefinition,
        LintRule::ItemsArray,
        LintRule::EnumWithConst,
        LintRule::EmptyCombinator,
        LintRule::IgnoredRefSibling,
        LintRule::DependentRequiredUndeclared,
        LintRule::RequiredUnevaluated,
        LintRule::InapplicableFormat,
    ];

    /// The rule's registry entry: its permanent code (`JSRS02001`), its name and its severity.
    #[must_use]
    pub const fn diagnostic(self) -> &'static Diagnostic {
        match self {
            LintRule::UnknownKeyword => diagnostics::UNKNOWN_KEYWORD,
            LintRule::OtherDraftKeyword => diagnostics::OTHER_DRAFT_KEYWORD,
            LintRule::InapplicableKeyword => diagnostics::INAPPLICABLE_KEYWORD,
            LintRule::RequiredUndeclared => diagnostics::REQUIRED_UNDECLARED,
            LintRule::UnreachableDefinition => diagnostics::UNREACHABLE_DEFINITION,
            LintRule::ItemsArray => diagnostics::ITEMS_ARRAY,
            LintRule::EnumWithConst => diagnostics::ENUM_WITH_CONST,
            LintRule::EmptyCombinator => diagnostics::EMPTY_COMBINATOR,
            LintRule::IgnoredRefSibling => diagnostics::IGNORED_REF_SIBLING,
            LintRule::DependentRequiredUndeclared => diagnostics::DEPENDENT_REQUIRED_UNDECLARED,
            LintRule::RequiredUnevaluated => diagnostics::REQUIRED_UNEVALUATED,
            LintRule::InapplicableFormat => diagnostics::INAPPLICABLE_FORMAT,
        }
    }
}

impl FromStr for LintRule {
    type Err = UnknownLintRule;

    /// The rule with this name (`unknown-keyword`) or code (`JSRS02001`, in any case).
    fn from_str(name_or_code: &str) -> Result<LintRule, UnknownLintRule> {
        diagnostics::find(name_or_code)
            .and_then(|found: &Diagnostic| {
                LintRule::ALL
                    .into_iter()
                    .find(|rule: &LintRule| rule.diagnostic() == found)
            })
            .ok_or_else(|| UnknownLintRule {
                given: name_or_code.to_string(),
            })
    }
}

/// A string that names no [`LintRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownLintRule {
    /// The string.
    pub given: String,
}

impl fmt::Display for UnknownLintRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = LintRule::ALL
            .iter()
            .map(|rule: &LintRule| rule.diagnostic().name)
            .collect();
        write!(
            f,
            "no lint rule is named \"{}\"; the rules are {}",
            self.given,
            join_and(&names)
        )
    }
}

impl std::error::Error for UnknownLintRule {}

impl HasDiagnostic for UnknownLintRule {
    fn diagnostic(&self) -> &'static Diagnostic {
        diagnostics::INVALID_OPTION_VALUE
    }
}

impl HasDiagnostic for LintRule {
    fn diagnostic(&self) -> &'static Diagnostic {
        LintRule::diagnostic(*self)
    }
}

impl HasDiagnostic for LintFinding {
    fn diagnostic(&self) -> &'static Diagnostic {
        self.rule.diagnostic()
    }
}

impl fmt::Display for LintRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.diagnostic().name)
    }
}

/// One likely mistake in a schema document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintFinding {
    /// The rule that found it.
    pub rule: LintRule,
    /// Where it is in the document: the keyword at fault (`/properties/a/minLenght`), or the
    /// entry of it (`/required/1`, `/$defs/unused`).
    pub location: JsonPointer,
    /// What is wrong, in one sentence.
    pub message: String,
}

impl fmt::Display for LintFinding {
    /// `<location>: <message> [<rule id>]`, the location `root` for the document itself.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} [{}]",
            self.location.display_root_or_path(),
            self.message,
            self.rule
        )
    }
}

/// Lints `document`, a JSON Schema document as written, and returns every finding but those of
/// the rules in `allow`, sorted by location (a schema before what it holds, keys in order), then
/// by rule.
///
/// The document is read in the draft `settings` and its `$schema` pick, as parsing picks it
/// (`forced_spec_version`, then the root's `$schema`, then `default_spec_version`, then
/// 2020-12); an embedded resource with its own `$schema` is read in that draft. Where the
/// draft is not known (an unrecognised `$schema`, which may name a custom metaschema with
/// keywords of its own, or drafts 0 to 3), the rules that depend on it (`unknown-keyword`,
/// `other-draft-keyword`, `items-array`, `ignored-ref-sibling`, `required-unevaluated` and
/// `unreachable-definition`) do not run. Only the schema positions the draft defines are walked:
/// values of unknown keywords and data (`enum`, `const`, `default`) are not schemas. Where a
/// `$ref`'s siblings are ignored ([`JsonSchemaSettings::ref_siblings`]), the rules about what
/// those siblings mean do not run on them: `ignored-ref-sibling` reports them.
///
/// Under [`InputFormat::OpenApi`], `document` is an `OpenAPI` 3.x document. Its
/// `components/schemas` entries and the inline schemas of its operations (under `paths`,
/// callbacks included, and `webhooks`; the ones
/// [`OperationSchemas::Included`](crate::OperationSchemas::Included) reads, whatever
/// [`JsonSchemaSettings::openapi_operation_schemas`] says) are linted, each once, at its location
/// in that document, in the draft its `OpenAPI` version reads it in (draft 4 for 3.0, Draft
/// 2020-12 or the document's `jsonSchemaDialect` for 3.1 and 3.2); the `OpenAPI` Schema Object's
/// own fields (`nullable`, `example`, `discriminator`...) are keywords there. Each is an entry
/// point, so `unreachable-definition` does not run. Other settings do not apply.
///
/// # Errors
///
/// Only under [`InputFormat::OpenApi`], the [`OpenApiError`] parsing gives with
/// [`OperationSchemas::Included`](crate::OperationSchemas::Included): the document is not
/// `OpenAPI` 3.0, 3.1 or 3.2, its `components`, `paths` or `webhooks` is not an object, or a
/// Reference Object in its operations names nothing.
pub fn lint(
    document: &Value,
    settings: &JsonSchemaSettings,
    allow: &[LintRule],
) -> Result<Vec<LintFinding>, OpenApiError> {
    let mut findings: Vec<LintFinding> = Vec::new();
    if settings.input_format == InputFormat::OpenApi {
        lint_openapi(document, settings, &mut findings)?;
    } else {
        let schema_uri: Option<&str> = document.get("$schema").and_then(Value::as_str);
        let (dialect, known): (Dialect, bool) = root_dialect(schema_uri, settings);
        let nodes: Vec<SchemaNode<'_>> = schema_nodes(
            document,
            JsonPointer::root(),
            dialect,
            known,
            OpenApiKeywords::None,
            settings,
        );
        lint_nodes(document, &nodes, &mut findings);
        if known {
            unreachable_definitions(document, &nodes, &mut findings);
        }
    }
    findings.retain(|finding: &LintFinding| !allow.contains(&finding.rule));
    findings.sort_by(|a: &LintFinding, b: &LintFinding| {
        a.location
            .segments()
            .cmp(b.location.segments())
            .then(a.rule.cmp(&b.rule))
    });
    Ok(findings)
}

/// What the rules read of the document around a schema object.
struct Surroundings<'a> {
    document: &'a Value,
    /// What the document's references point at.
    targets: Vec<JsonPointer>,
    /// Whether a schema below the document's root holds an id, so a reference may resolve
    /// against another base than the document's.
    embeds_resources: bool,
}

impl<'a> Surroundings<'a> {
    /// What the `$ref` of `map` names, when that is sure: a JSON Pointer into the document, which
    /// embeds no resource it might be relative to.
    fn ref_target(&self, map: &Map<String, Value>) -> Option<&'a Value> {
        let reference: &str = map.get("$ref")?.as_str()?;
        if self.embeds_resources || !reference.starts_with('#') {
            return None;
        }
        self.document.pointer(fragment_pointer(reference)?.as_str())
    }
}

/// The rules that look at one schema object, for each of `nodes`, the schema objects of
/// `document`.
fn lint_nodes(document: &Value, nodes: &[SchemaNode<'_>], findings: &mut Vec<LintFinding>) {
    let surroundings: Surroundings<'_> = Surroundings {
        document,
        targets: nodes
            .iter()
            .flat_map(references_of)
            .filter_map(fragment_pointer)
            .collect(),
        embeds_resources: nodes.iter().any(|node: &SchemaNode<'_>| {
            !node.at.is_empty() && node.map.contains_key(node.dialect.id_keyword())
        }),
    };
    for node in nodes {
        lint_node(node, &surroundings, findings);
    }
}

/// [`lint`] of an `OpenAPI` document: each `components/schemas` entry and each inline schema of an
/// operation, in the draft and with the `OpenAPI` keywords of the document's version. A reference
/// into the document (`#/components/schemas/Pet`) is a JSON Pointer into it as written, as
/// [`lint`]'s are.
fn lint_openapi(
    document: &Value,
    settings: &JsonSchemaSettings,
    findings: &mut Vec<LintFinding>,
) -> Result<(), OpenApiError> {
    let SchemaObjects {
        keywords,
        schema_uri,
        locations,
    } = schema_objects(document, settings)?;
    let (dialect, known): (Dialect, bool) = root_dialect(Some(&schema_uri), settings);
    let mut nodes: Vec<SchemaNode<'_>> = Vec::new();
    for at in locations {
        if let Some(schema) = document.pointer(at.as_str()) {
            nodes.extend(schema_nodes(schema, at, dialect, known, keywords, settings));
        }
    }
    lint_nodes(document, &nodes, findings);
    Ok(())
}

/// The root's dialect, from `settings` and the root's `$schema`, and whether its draft is known
/// well enough to judge keywords.
fn root_dialect(schema_uri: Option<&str>, settings: &JsonSchemaSettings) -> (Dialect, bool) {
    let fallback: SpecVersion = settings
        .default_spec_version
        .unwrap_or(SpecVersion::Draft202012);
    let (version, known): (SpecVersion, bool) = match (settings.forced_spec_version, schema_uri) {
        (Some(version), _) => (version, judges_keywords(version)),
        (None, Some(uri)) => {
            SpecVersion::from_schema_uri(uri).map_or((fallback, false), |v| (v, judges_keywords(v)))
        }
        (None, None) => (fallback, judges_keywords(fallback)),
    };
    (
        settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(version)),
        known,
    )
}

/// Whether the keyword rules judge `version`: drafts 4 to 2020-12. Drafts 0 to 2 are read with
/// draft 4's keyword table, which does not describe them, and `other-draft-keyword` names only
/// drafts 4 to 2020-12, so draft 3's own keywords (`extends`, `disallow`, `divisibleBy`) would
/// read as unknown or as another draft's.
const fn judges_keywords(version: SpecVersion) -> bool {
    !matches!(
        version,
        SpecVersion::Draft00 | SpecVersion::Draft01 | SpecVersion::Draft02 | SpecVersion::Draft03
    )
}

/// One schema object the walk reached.
struct SchemaNode<'a> {
    at: JsonPointer,
    map: &'a Map<String, Value>,
    dialect: Dialect,
    /// Whether the keyword rules judge this object (its draft is known).
    known: bool,
    /// The `OpenAPI` Schema Object fields that are keywords here.
    openapi: OpenApiKeywords,
    /// Where the schema resource it belongs to starts: itself or its nearest ancestor that opens
    /// an embedded resource, else the document's root.
    resource: JsonPointer,
}

impl SchemaNode<'_> {
    /// Whether this object holds a `$ref` that makes its other keywords ignored.
    fn ignores_ref_siblings(&self) -> bool {
        self.dialect.ref_siblings == RefSiblings::Ignored
            && self.map.get("$ref").is_some_and(Value::is_string)
    }
}

/// Every schema object in the schema at `at` (`start`, read in `dialect`), the schema first,
/// then depth first in key order. Only the positions the draft gives subschemas are walked. An
/// embedded resource with its own `$schema` switches the dialect. Iterative.
fn schema_nodes<'a>(
    start: &'a Value,
    at: JsonPointer,
    dialect: Dialect,
    known: bool,
    openapi: OpenApiKeywords,
    settings: &JsonSchemaSettings,
) -> Vec<SchemaNode<'a>> {
    let mut nodes: Vec<SchemaNode<'a>> = Vec::new();
    let mut stack: Vec<(JsonPointer, &'a Value, Dialect, bool, JsonPointer)> =
        vec![(at, start, dialect, known, JsonPointer::root())];
    while let Some((at, value, parent, parent_known, parent_resource)) = stack.pop() {
        let Value::Object(map) = value else {
            continue;
        };
        let (dialect, known): (Dialect, bool) = if at.is_empty() {
            (parent, parent_known)
        } else {
            embedded(map, parent, parent_known, settings)
        };
        let resource: JsonPointer =
            if opens_embedded_resource(parent, map.contains_key("$ref"), |key: &str| {
                map.get(key).and_then(Value::as_str)
            }) {
                at.clone()
            } else {
                parent_resource
            };
        // Reversed so the stack visits subschemas in key order.
        stack.extend(
            subschemas(map, &at, dialect)
                .into_iter()
                .rev()
                .map(|(_, at, child)| (at, child, dialect, known, resource.clone())),
        );
        nodes.push(SchemaNode {
            at,
            map,
            dialect,
            known,
            openapi,
            resource,
        });
    }
    nodes
}

/// The subschemas of `map`, the schema object at `at`, in key order: each one's keyword, location
/// and value.
fn subschemas<'a>(
    map: &'a Map<String, Value>,
    at: &JsonPointer,
    dialect: Dialect,
) -> Vec<(&'a str, JsonPointer, &'a Value)> {
    let mut children: Vec<(&'a str, JsonPointer, &'a Value)> = Vec::new();
    for (key, child) in map {
        let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
            continue;
        };
        let keyword_at: JsonPointer = at.push(key);
        match (position, child) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    children.push((key, keyword_at.push(&index.to_string()), item));
                }
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                for (name, entry) in entries {
                    children.push((key, keyword_at.push(name), entry));
                }
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                children.push((key, keyword_at, child));
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
    children
}

/// The dialect of `map`, a schema object below the document's root read in `parent`: its own
/// `$schema`'s draft when it opens an embedded resource (2020-12 core §8.1.1), else `parent`'s.
/// An embedded resource whose `$schema` names no known draft is not judged.
fn embedded(
    map: &Map<String, Value>,
    parent: Dialect,
    parent_known: bool,
    settings: &JsonSchemaSettings,
) -> (Dialect, bool) {
    if settings.forced_spec_version.is_some() {
        return (parent, parent_known);
    }
    let Some(uri) = map.get("$schema").and_then(Value::as_str) else {
        return (parent, parent_known);
    };
    if !opens_embedded_resource(parent, map.contains_key("$ref"), |key: &str| {
        map.get(key).and_then(Value::as_str)
    }) {
        return (parent, parent_known);
    }
    SpecVersion::from_schema_uri(uri).map_or((parent, false), |version: SpecVersion| {
        (
            settings
                .dialect_settings()
                .apply_overrides(Dialect::for_spec_version(version)),
            judges_keywords(version),
        )
    })
}

/// The rules that look at one schema object.
fn lint_node(
    node: &SchemaNode<'_>,
    surroundings: &Surroundings<'_>,
    findings: &mut Vec<LintFinding>,
) {
    if node.known {
        keyword_findings(node, &surroundings.targets, findings);
    }
    if node.ignores_ref_siblings() {
        ignored_ref_siblings(node, surroundings, findings);
        return;
    }
    // Drafts 0 to 3 have no `allOf`, `anyOf`, `oneOf` or `const`, though drafts 0 to 2 are read
    // with draft 4's keyword table.
    let defined = |key: &str| {
        judges_keywords(node.dialect.spec_version) && node.dialect.keyword(key).is_some()
    };
    if node.known
        && let Some(Value::Array(_)) = node.map.get("items")
        && node.dialect.keyword("items").and_then(|k| k.subschemas)
            == Some(SubschemaPosition::Single)
    {
        findings.push(LintFinding {
            rule: LintRule::ItemsArray,
            location: node.at.push("items"),
            message: format!(
                "\"items\" holds an array, which draft {} does not allow; write the tuple as \"prefixItems\"",
                draft_name(node.dialect.spec_version)
            ),
        });
    }
    if defined("const") && node.map.contains_key("const") && node.map.contains_key("enum") {
        findings.push(LintFinding {
            rule: LintRule::EnumWithConst,
            location: node.at.push("enum"),
            message: "\"enum\" beside \"const\": \"const\" alone decides what is valid, so \"enum\" is redundant or contradicts it".to_string(),
        });
    }
    for combinator in ["allOf", "anyOf", "oneOf"] {
        if let Some(Value::Array(items)) = node.map.get(combinator)
            && items.is_empty()
            && defined(combinator)
        {
            findings.push(LintFinding {
                rule: LintRule::EmptyCombinator,
                location: node.at.push(combinator),
                message: format!(
                    "\"{combinator}\" is empty, which no draft allows; it needs at least one subschema"
                ),
            });
        }
    }
    required_undeclared(node, findings);
    dependent_required_undeclared(node, findings);
    required_unevaluated(node, surroundings, findings);
    if let Some(types) = declared_types(node.map) {
        inapplicable_keywords(node, &types, findings);
        inapplicable_format(node, &types, findings);
    }
}

/// Keywords that only annotate: in a draft that does not define one, it changes no verdict, and
/// tools read it anyway, so `other-draft-keyword` does not report it.
const ANNOTATIONS: [&str; 11] = [
    "$comment",
    "contentEncoding",
    "contentMediaType",
    "contentSchema",
    "default",
    "deprecated",
    "description",
    "examples",
    "readOnly",
    "title",
    "writeOnly",
];

/// `unknown-keyword` and `other-draft-keyword` for each key of `node`. A key no draft defines is
/// reported only when it is a likely typo of one of this draft's keywords: any other key is an
/// extension (`nullable`, `discriminator`, `errorMessage`), which every draft allows. Another
/// draft's keyword is not reported when it only annotates, or when a reference points into it
/// (`#/$defs/a` in draft 7 resolves as a plain JSON Pointer).
fn keyword_findings(
    node: &SchemaNode<'_>,
    targets: &[JsonPointer],
    findings: &mut Vec<LintFinding>,
) {
    for key in node.map.keys() {
        if node.dialect.keyword(key).is_some() || key.starts_with("x-") || node.openapi.allows(key)
        {
            continue;
        }
        let draft: &str = draft_name(node.dialect.spec_version);
        if Dialect::is_standard_keyword(key) {
            let at: JsonPointer = node.at.push(key);
            if ANNOTATIONS.contains(&key.as_str()) || is_pointed_into(&at, targets) {
                continue;
            }
            let others: Vec<&str> = [
                SpecVersion::Draft04,
                SpecVersion::Draft06,
                SpecVersion::Draft07,
                SpecVersion::Draft201909,
                SpecVersion::Draft202012,
            ]
            .into_iter()
            .filter(|v| Dialect::for_spec_version(*v).keyword(key).is_some())
            .map(draft_name)
            .collect();
            let (noun, verb): (&str, &str) = if others.len() == 1 {
                ("draft", "defines")
            } else {
                ("drafts", "define")
            };
            let mut message: String = format!(
                "\"{key}\" is not a draft {draft} keyword, so it is ignored ({noun} {} {verb} it)",
                join_and(&others)
            );
            if let Some(instead) = replacement(key, node.dialect) {
                message.push_str("; use ");
                message.push_str(instead);
            }
            findings.push(LintFinding {
                rule: LintRule::OtherDraftKeyword,
                location: at,
                message,
            });
        } else if let Some(near) = nearest_keyword(key, node.dialect) {
            findings.push(LintFinding {
                rule: LintRule::UnknownKeyword,
                location: node.at.push(key),
                message: format!(
                    "\"{key}\" is not a draft {draft} keyword, so it is ignored; did you mean \"{near}\"?"
                ),
            });
        }
    }
}

/// Whether one of `targets` is the value at `at` or in it.
fn is_pointed_into(at: &JsonPointer, targets: &[JsonPointer]) -> bool {
    targets
        .iter()
        .any(|target: &JsonPointer| target.segments().take(at.len()).eq(at.segments()))
}

/// `ignored-ref-sibling` for `node`, whose `$ref` makes its siblings ignored: each other keyword
/// of its draft. Not reported: what only annotates or identifies (tools read a `description`
/// beside a `$ref`, and a root names itself with `$schema` and `$id`), definitions, and a keyword
/// a reference points into, which all do their work whatever the validator ignores. Nor is a
/// keyword that only restates what the `$ref`'s target says (`"type": "object"` beside a `$ref`
/// to an object), as nothing is lost.
fn ignored_ref_siblings(
    node: &SchemaNode<'_>,
    surroundings: &Surroundings<'_>,
    findings: &mut Vec<LintFinding>,
) {
    if !node.known {
        return;
    }
    let target: Option<&Value> = surroundings.ref_target(node.map);
    for key in node.map.keys() {
        let at: JsonPointer = node.at.push(key);
        if key == "$ref"
            || node.dialect.keyword(key).is_none()
            || NON_ASSERTING.contains(&key.as_str())
            || ANNOTATIONS.contains(&key.as_str())
            || is_pointed_into(&at, &surroundings.targets)
            || target.is_some_and(|target: &Value| target.get(key) == node.map.get(key))
        {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::IgnoredRefSibling,
            location: at,
            message: format!(
                "\"{key}\" beside \"$ref\" is ignored; to apply both, put the \"$ref\" in an \"allOf\""
            ),
        });
    }
}

/// What `dialect` writes in place of `key`, another draft's keyword, when it has one.
fn replacement(key: &str, dialect: Dialect) -> Option<&'static str> {
    let defines = |name: &str| dialect.keyword(name).is_some();
    let instead: &'static str = match key {
        "$defs" => "\"definitions\"",
        "id" => "\"$id\"",
        "$id" => "\"id\"",
        "additionalItems" => "\"items\" after \"prefixItems\"",
        "prefixItems" => "an array \"items\"",
        "$recursiveRef" => "\"$dynamicRef\"",
        "$recursiveAnchor" => "\"$dynamicAnchor\"",
        "$dynamicRef" => "\"$recursiveRef\"",
        "$dynamicAnchor" => "\"$recursiveAnchor\"",
        "dependentRequired" | "dependentSchemas" => "\"dependencies\"",
        "const" => "a one-value \"enum\"",
        _ => return None,
    };
    // Only a replacement this draft has: `$dynamicRef` in draft 7 has none.
    let replacement_keyword: &str = match key {
        "$defs" => "definitions",
        "id" => "$id",
        "$id" => "id",
        "additionalItems" => "prefixItems",
        "prefixItems" => "items",
        "const" => "enum",
        "$recursiveRef" => "$dynamicRef",
        "$recursiveAnchor" => "$dynamicAnchor",
        "$dynamicRef" => "$recursiveRef",
        "$dynamicAnchor" => "$recursiveAnchor",
        _ => "dependencies",
    };
    defines(replacement_keyword).then_some(instead)
}

/// The keyword of `dialect` closest to `key` (case ignored), when it is close enough to be a
/// typo: within one edit for keys of up to seven characters, two for longer ones, a swap of two
/// adjacent letters counting as one. The first in name order wins a tie. A keyword whose length
/// differs by more than the limit cannot match and is not compared, so a long key costs no more
/// than its length.
fn nearest_keyword(key: &str, dialect: Dialect) -> Option<&'static str> {
    let key: Vec<char> = key.to_lowercase().chars().collect();
    let limit: usize = if key.len() <= 7 { 1 } else { 2 };
    let mut best: Option<(usize, &'static str)> = None;
    for keyword in dialect.keywords() {
        let name: Vec<char> = keyword.name.to_lowercase().chars().collect();
        if name.len().abs_diff(key.len()) > limit {
            continue;
        }
        let distance: usize = edit_distance(&key, &name);
        if distance <= limit && best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, keyword.name));
        }
    }
    best.map(|(_, name)| name)
}

/// The optimal string alignment distance between `a` and `b`: Levenshtein, plus a swap of two
/// adjacent characters as one edit (`tpye` is one edit from `type`).
fn edit_distance(a: &[char], b: &[char]) -> usize {
    // Rows i - 2, i - 1 and i of the distance table.
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current: Vec<usize> = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution: usize = previous[j] + usize::from(ca != cb);
            let mut distance: usize = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
            if i > 0 && j > 0 && *ca == b[j - 1] && a[i - 1] == *cb {
                distance = distance.min(before[j - 1] + 1);
            }
            current[j + 1] = distance;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// Whether `node` has `additionalProperties: false` and no `properties` or `patternProperties`
/// entry that allows `name`.
fn is_forbidden(node: &SchemaNode<'_>, name: &str) -> bool {
    node.map.get("additionalProperties") == Some(&Value::Bool(false))
        && !is_declared(node.map, node.dialect, name)
}

/// Whether a `properties` or `patternProperties` entry of `map` applies to `name`. A pattern that
/// does not compile, or that the matcher cannot decide, may apply, so it counts.
fn is_declared(map: &Map<String, Value>, dialect: Dialect, name: &str) -> bool {
    let entries = |key: &str| {
        map.get(key)
            .and_then(Value::as_object)
            .filter(|_| dialect.keyword(key).is_some())
    };
    entries("properties").is_some_and(|properties| properties.contains_key(name))
        || entries("patternProperties").is_some_and(|patterns| {
            patterns.keys().any(|pattern: &String| {
                ecma_regex::compile(pattern)
                    .ok()
                    .and_then(|regex| regex.is_match(name))
                    .is_none_or(|matched: bool| matched)
            })
        })
}

/// The strings in the array `value`, each with its index.
fn names_in(value: Option<&Value>) -> Vec<(usize, &str)> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, name)| name.as_str().map(|name: &str| (index, name)))
        .collect()
}

/// `required-undeclared` for `node`.
fn required_undeclared(node: &SchemaNode<'_>, findings: &mut Vec<LintFinding>) {
    for (index, name) in names_in(node.map.get("required")) {
        if is_forbidden(node, name) {
            findings.push(LintFinding {
                rule: LintRule::RequiredUndeclared,
                location: node.at.push("required").push(&index.to_string()),
                message: format!(
                    "\"{name}\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid"
                ),
            });
        }
    }
}

/// `dependent-required-undeclared` for `node`: in `dependentRequired` and the arrays of
/// `dependencies`, an entry whose own property is forbidden (it never applies), else each
/// forbidden property the entry requires.
fn dependent_required_undeclared(node: &SchemaNode<'_>, findings: &mut Vec<LintFinding>) {
    for key in ["dependentRequired", "dependencies"] {
        let Some(Value::Object(entries)) = node.map.get(key) else {
            continue;
        };
        if node.dialect.keyword(key).is_none() {
            continue;
        }
        for (property, required) in entries {
            let required: Vec<(usize, &str)> = names_in(Some(required));
            if required.is_empty() {
                continue;
            }
            let at: JsonPointer = node.at.push(key).push(property);
            if is_forbidden(node, property) {
                findings.push(LintFinding {
                    rule: LintRule::DependentRequiredUndeclared,
                    location: at,
                    message: format!(
                        "\"additionalProperties\": false forbids \"{property}\" (no \"properties\" or \"patternProperties\" entry allows it), so this \"{key}\" entry never applies"
                    ),
                });
                continue;
            }
            for (index, name) in required {
                if is_forbidden(node, name) {
                    findings.push(LintFinding {
                        rule: LintRule::DependentRequiredUndeclared,
                        location: at.push(&index.to_string()),
                        message: format!(
                            "\"{property}\" requires \"{name}\", but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object with \"{property}\" is valid"
                        ),
                    });
                }
            }
        }
    }
}

/// `required-unevaluated` for `node`.
fn required_unevaluated(
    node: &SchemaNode<'_>,
    surroundings: &Surroundings<'_>,
    findings: &mut Vec<LintFinding>,
) {
    if !node.known
        || node.dialect.keyword("unevaluatedProperties").is_none()
        || node.map.get("unevaluatedProperties") != Some(&Value::Bool(false))
    {
        return;
    }
    let required: Vec<(usize, &str)> = names_in(node.map.get("required"));
    for (index, name) in never_evaluated(node, surroundings, required) {
        findings.push(LintFinding {
            rule: LintRule::RequiredUnevaluated,
            location: node.at.push("required").push(&index.to_string()),
            message: format!(
                "\"{name}\" is required, but \"unevaluatedProperties\": false forbids it (nothing in this schema evaluates it), so no object is valid"
            ),
        });
    }
}

/// Those of `names` that no keyword of `node`, or of a schema it applies to the same object, can
/// evaluate, whatever the object. Any branch (`anyOf`, `if`, `dependentSchemas`...) counts as
/// taken. `not` passes on no evaluated properties, so it is not read. Empty when in doubt: a
/// dynamic reference, one that is not a JSON Pointer into this document, one that names nothing,
/// or any reference in a document that embeds resources. Iterative; each schema is read once.
fn never_evaluated<'a>(
    node: &SchemaNode<'a>,
    surroundings: &Surroundings<'a>,
    mut names: Vec<(usize, &'a str)>,
) -> Vec<(usize, &'a str)> {
    let mut read: HashSet<*const Map<String, Value>> = HashSet::new();
    let mut stack: Vec<&'a Map<String, Value>> = vec![node.map];
    while let Some(map) = stack.pop() {
        if names.is_empty() || !read.insert(std::ptr::from_ref(map)) {
            continue;
        }
        let is_start: bool = std::ptr::eq(map, node.map);
        // These two evaluate every property that is left.
        if map.contains_key("additionalProperties")
            || (!is_start && map.contains_key("unevaluatedProperties"))
            || map.contains_key("$dynamicRef")
            || map.contains_key("$recursiveRef")
        {
            return Vec::new();
        }
        names.retain(|(_, name)| !is_declared(map, node.dialect, name));
        if map.contains_key("$ref") {
            match surroundings.ref_target(map) {
                Some(Value::Object(target)) => stack.push(target),
                Some(Value::Bool(_)) => {}
                _ => return Vec::new(),
            }
        }
        for key in ["allOf", "anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = map.get(key) {
                stack.extend(branches.iter().filter_map(Value::as_object));
            }
        }
        for key in ["if", "then", "else"] {
            stack.extend(map.get(key).and_then(Value::as_object));
        }
        for key in ["dependentSchemas", "dependencies"] {
            if let Some(Value::Object(entries)) = map.get(key) {
                stack.extend(entries.values().filter_map(Value::as_object));
            }
        }
    }
    names
}

/// The instance type a keyword constrains, for keywords that constrain only one.
fn constrained_type(keyword: &str) -> Option<&'static str> {
    Some(match keyword {
        "minLength" | "maxLength" | "pattern" | "contentEncoding" | "contentMediaType"
        | "contentSchema" => "string",
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" => "number",
        "items" | "prefixItems" | "additionalItems" | "contains" | "minItems" | "maxItems"
        | "uniqueItems" | "minContains" | "maxContains" | "unevaluatedItems" => "array",
        "properties"
        | "patternProperties"
        | "additionalProperties"
        | "required"
        | "minProperties"
        | "maxProperties"
        | "propertyNames"
        | "dependencies"
        | "dependentRequired"
        | "dependentSchemas"
        | "unevaluatedProperties" => "object",
        _ => return None,
    })
}

/// The type names in `map`'s `type`: `None` unless it is a type name of drafts 4 and later or a
/// non-empty array of them.
fn declared_types(map: &Map<String, Value>) -> Option<Vec<&str>> {
    const TYPES: [&str; 7] = [
        "array", "boolean", "integer", "null", "number", "object", "string",
    ];
    let types: Vec<&str> = match map.get("type")? {
        Value::String(name) => vec![name.as_str()],
        Value::Array(names) => names
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<&str>>>()?,
        _ => return None,
    };
    (!types.is_empty() && types.iter().all(|t| TYPES.contains(t))).then_some(types)
}

/// `inapplicable-keyword` for `node`, whose `type` holds `types`.
fn inapplicable_keywords(node: &SchemaNode<'_>, types: &[&str], findings: &mut Vec<LintFinding>) {
    for key in node.map.keys() {
        let Some(target) = constrained_type(key) else {
            continue;
        };
        let allowed: bool =
            types.contains(&target) || (target == "number" && types.contains(&"integer"));
        if allowed || node.dialect.keyword(key).is_none() {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::InapplicableKeyword,
            location: node.at.push(key),
            message: format!(
                "\"{key}\" applies only to {target}s, but \"type\": {} excludes them, so it never applies",
                node.map["type"]
            ),
        });
    }
}

/// The types `format` describes: the formats of JSON Schema and of the `OpenAPI` Format Registry
/// (<https://spec.openapis.org/registry/format/>), whose numeric ones are common in plain JSON
/// Schema too. `None` for any other name, which may mean anything.
fn format_types(format: &str) -> Option<&'static [&'static str]> {
    Some(match format {
        "date-time"
        | "date"
        | "time"
        | "duration"
        | "email"
        | "idn-email"
        | "hostname"
        | "idn-hostname"
        | "ipv4"
        | "ipv6"
        | "uri"
        | "uri-reference"
        | "iri"
        | "iri-reference"
        | "uri-template"
        | "uuid"
        | "json-pointer"
        | "relative-json-pointer"
        | "regex"
        | "base64url"
        | "binary"
        | "char"
        | "commonmark"
        | "date-time-local"
        | "html"
        | "http-date"
        | "ipv4-cidr"
        | "ipv6-cidr"
        | "language"
        | "media-range"
        | "password"
        | "sf-binary"
        | "sf-boolean"
        | "sf-string"
        | "sf-token"
        | "time-local" => &["string"],
        "int8" | "int16" | "int32" | "uint8" | "uint16" | "uint32" | "float" | "double"
        | "double-int" | "sf-decimal" | "sf-integer" => &["number"],
        // `byte` is base64 text in `OpenAPI`, an unsigned 8-bit number to some other tools.
        "byte" | "int64" | "uint64" | "decimal" | "decimal128" | "unixtime" => {
            &["number", "string"]
        }
        _ => return None,
    })
}

/// `inapplicable-format` for `node`, whose `type` holds `types`.
fn inapplicable_format(node: &SchemaNode<'_>, types: &[&str], findings: &mut Vec<LintFinding>) {
    let Some(format) = node.map.get("format").and_then(Value::as_str) else {
        return;
    };
    let Some(described) = format_types(format) else {
        return;
    };
    let applies: bool = types.iter().any(|name: &&str| {
        described.contains(name) || (*name == "integer" && described.contains(&"number"))
    });
    if applies {
        return;
    }
    let plurals: Vec<String> = described.iter().map(|t: &&str| format!("{t}s")).collect();
    findings.push(LintFinding {
        rule: LintRule::InapplicableFormat,
        location: node.at.push("format"),
        message: format!(
            "format \"{format}\" describes only {}, but \"type\": {} excludes them, so it never applies",
            plurals.join(" and "),
            node.map["type"]
        ),
    });
}

/// The keywords that make no assertion of their own: a schema object holding only these (and
/// unknown keys) is a container of definitions for others to use, so none of the definitions it
/// holds is unreachable.
const NON_ASSERTING: [&str; 17] = [
    "$anchor",
    "$comment",
    "$defs",
    "$dynamicAnchor",
    "$id",
    "$recursiveAnchor",
    "$schema",
    "$vocabulary",
    "default",
    "definitions",
    "deprecated",
    "description",
    "examples",
    "id",
    "readOnly",
    "title",
    "writeOnly",
];

/// The keys under which an object holds definitions.
const DEFINITION_KEYS: [&str; 2] = ["$defs", "definitions"];

/// A `$defs` or `definitions` entry `unreachable-definition` may report.
struct Definition<'a> {
    at: JsonPointer,
    value: &'a Value,
    /// The object that holds it.
    holder: &'a SchemaNode<'a>,
}

/// `unreachable-definition`: each definition of `document` (its schema objects are `nodes`) that
/// no reference reachable from the root schema reaches; of nested ones, only the outermost.
///
/// A reference reaches a definition when its fragment is a JSON Pointer to it or through it
/// (`#/$defs/a`, `#/$defs/a/properties/b`): from its own resource and from the document's root,
/// and with a URI before `#` from every resource in the document, so the base URIs need no
/// resolving and a doubt only ever hides a finding. A definition that holds an id or an anchor
/// may be reached by name, from this document or another, and counts as reached. So does one held
/// by a reached object that asserts nothing itself.
fn unreachable_definitions(
    document: &Value,
    nodes: &[SchemaNode<'_>],
    findings: &mut Vec<LintFinding>,
) {
    let mut reach: Reach<'_> = Reach::new(document, nodes);
    if reach.definitions.is_empty() {
        return;
    }
    reach.walk();
    for definition in reach.definitions.values() {
        let is_reached = |at: &JsonPointer| reach.reached.contains(at.as_str());
        if is_reached(&definition.at)
            || (1..definition.at.len()).any(|len: usize| {
                let outer: JsonPointer = definition.at.truncate(len);
                reach.definitions.contains_key(outer.as_str()) && !is_reached(&outer)
            })
        {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::UnreachableDefinition,
            location: definition.at.clone(),
            message: "no \"$ref\" from the root schema reaches this definition, so it is unused"
                .to_string(),
        });
    }
}

/// The walk of [`unreachable_definitions`] from the root schema through every reference, entering
/// a definition only once something reaches it.
struct Reach<'a> {
    document: &'a Value,
    nodes: &'a [SchemaNode<'a>],
    /// Index in `nodes` by location.
    by_location: HashMap<&'a str, usize>,
    /// The definitions, by location.
    definitions: BTreeMap<String, Definition<'a>>,
    /// The locations of the definitions reached.
    reached: HashSet<String>,
    /// Where each schema resource starts, the document's root first.
    resources: Vec<JsonPointer>,
    /// The values still to read, and the node whose draft and resource apply there when the value
    /// is no node itself (a reference may point under an unknown keyword).
    to_read: Vec<(JsonPointer, &'a Value, usize)>,
}

impl<'a> Reach<'a> {
    fn new(document: &'a Value, nodes: &'a [SchemaNode<'a>]) -> Reach<'a> {
        let mut definitions: BTreeMap<String, Definition<'a>> = BTreeMap::new();
        let mut resources: Vec<JsonPointer> = vec![JsonPointer::root()];
        for node in nodes {
            if node.resource == node.at && !node.at.is_empty() {
                resources.push(node.at.clone());
            }
            if !node.known {
                continue;
            }
            for (key, at, value) in subschemas(node.map, &node.at, node.dialect) {
                if DEFINITION_KEYS.contains(&key) {
                    definitions.insert(
                        at.as_str().to_string(),
                        Definition {
                            at,
                            value,
                            holder: node,
                        },
                    );
                }
            }
        }
        Reach {
            document,
            nodes,
            by_location: nodes
                .iter()
                .enumerate()
                .map(|(index, node)| (node.at.as_str(), index))
                .collect(),
            definitions,
            reached: HashSet::new(),
            resources,
            to_read: Vec::new(),
        }
    }

    fn walk(&mut self) {
        let nodes: &'a [SchemaNode<'a>] = self.nodes;
        for node in nodes {
            let named: bool = [
                node.dialect.id_keyword(),
                "$anchor",
                "$dynamicAnchor",
                "$recursiveAnchor",
            ]
            .iter()
            .any(|key: &&str| node.map.contains_key(*key));
            if named {
                self.follow(&JsonPointer::root(), &node.at);
            }
        }
        self.to_read.push((JsonPointer::root(), self.document, 0));
        let mut read: HashSet<String> = HashSet::new();
        // The references followed, each as the resource it is relative to (`None` for any) and
        // its fragment.
        let mut followed: HashSet<(Option<&'a str>, &'a str)> = HashSet::new();
        while let Some((at, value, context)) = self.to_read.pop() {
            let Value::Object(map) = value else {
                continue;
            };
            if !read.insert(at.as_str().to_string()) {
                continue;
            }
            let context: usize = self
                .by_location
                .get(at.as_str())
                .copied()
                .unwrap_or(context);
            let node: &'a SchemaNode<'a> = &nodes[context];
            // A holder of definitions that asserts nothing itself offers all of them.
            let asserts: bool = map.keys().any(|key: &String| {
                node.dialect.keyword(key).is_some() && !NON_ASSERTING.contains(&key.as_str())
            });
            for (key, at, child) in subschemas(map, &at, node.dialect) {
                if !DEFINITION_KEYS.contains(&key) || !self.definitions.contains_key(at.as_str()) {
                    self.to_read.push((at, child, context));
                } else if !asserts {
                    self.reach(&at);
                }
            }
            for reference in references_in(map, node.dialect) {
                let Some((uri, fragment)) = reference.split_once('#') else {
                    continue;
                };
                let base: Option<&'a str> = uri.is_empty().then_some(node.resource.as_str());
                if !followed.insert((base, fragment)) {
                    continue;
                }
                let Some(pointer) = fragment_pointer(reference) else {
                    continue;
                };
                if uri.is_empty() {
                    self.follow(&JsonPointer::root(), &pointer);
                    self.follow(&node.resource, &pointer);
                } else {
                    for base in self.resources.clone() {
                        self.follow(&base, &pointer);
                    }
                }
            }
        }
    }

    /// Reaches every definition on the way from `base` along `pointer`, and reads what `pointer`
    /// ends at.
    fn follow(&mut self, base: &JsonPointer, pointer: &JsonPointer) {
        let Some(mut value) = self.document.pointer(base.as_str()) else {
            return;
        };
        let mut at: JsonPointer = base.clone();
        let mut context: usize = self.by_location.get(at.as_str()).copied().unwrap_or(0);
        for segment in pointer.segments() {
            let child: Option<&'a Value> = match value {
                Value::Object(map) => map.get(segment),
                Value::Array(items) => segment
                    .parse::<usize>()
                    .ok()
                    .and_then(|index: usize| items.get(index)),
                _ => None,
            };
            let Some(child) = child else {
                return;
            };
            value = child;
            at = at.push(segment);
            context = self
                .by_location
                .get(at.as_str())
                .copied()
                .unwrap_or(context);
            self.reach(&at);
        }
        self.to_read.push((at, value, context));
    }

    /// Marks the definition at `at`, if there is one, as reached, to be read once.
    fn reach(&mut self, at: &JsonPointer) {
        if let Some(definition) = self.definitions.get(at.as_str())
            && self.reached.insert(at.as_str().to_string())
        {
            let holder: usize = self
                .by_location
                .get(definition.holder.at.as_str())
                .copied()
                .unwrap_or(0);
            self.to_read
                .push((definition.at.clone(), definition.value, holder));
        }
    }
}

/// The references the schema object `map`, read in `dialect`, makes: `$ref`, and `$dynamicRef`
/// and `$recursiveRef` where the dialect defines them.
fn references_in(map: &Map<String, Value>, dialect: Dialect) -> impl Iterator<Item = &str> {
    ["$ref", "$dynamicRef", "$recursiveRef"]
        .into_iter()
        .filter(move |key: &&str| *key == "$ref" || dialect.keyword(key).is_some())
        .filter_map(|key: &str| map.get(key).and_then(Value::as_str))
}

/// [`references_in`] `node`.
fn references_of<'a>(node: &SchemaNode<'a>) -> impl Iterator<Item = &'a str> {
    references_in(node.map, node.dialect)
}

/// The JSON Pointer a reference's fragment holds, whatever the URI before `#`.
fn fragment_pointer(reference: &str) -> Option<JsonPointer> {
    let (_, fragment) = reference.split_once('#')?;
    JsonPointer::try_from(fragment_to_pointer(fragment)?.as_ref()).ok()
}

/// A draft's short name in messages: `4`, `6`, `7`, `2019-09`, `2020-12` (drafts 0 to 3 and 5
/// as themselves).
const fn draft_name(version: SpecVersion) -> &'static str {
    match version {
        SpecVersion::Draft00 => "0",
        SpecVersion::Draft01 => "1",
        SpecVersion::Draft02 => "2",
        SpecVersion::Draft03 => "3",
        SpecVersion::Draft04 => "4",
        SpecVersion::Draft05 => "5",
        SpecVersion::Draft06 => "6",
        SpecVersion::Draft07 => "7",
        SpecVersion::Draft201909 => "2019-09",
        SpecVersion::Draft202012 => "2020-12",
    }
}

/// `a`, `a and b`, `a, b and c`.
fn join_and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LintFinding, LintRule, UnknownLintRule, lint};
    use crate::diagnostics::Severity;
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{
        InputFormat, JsonSchemaSettings, OpenApiError, RefSiblings, SpecVersion,
    };

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT2019: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT2020: &str = "https://json-schema.org/draft/2020-12/schema";

    /// Findings as `(location, rule id)` pairs.
    type Found = Vec<(String, &'static str)>;

    /// Each finding as `(location, rule id)`, with default settings.
    fn found(schema: &serde_json::Value) -> Vec<(String, &'static str)> {
        found_with(schema, &JsonSchemaSettings::default())
    }

    fn found_with(
        schema: &serde_json::Value,
        settings: &JsonSchemaSettings,
    ) -> Vec<(String, &'static str)> {
        lint(schema, settings, &[])
            .expect("a JSON Schema or OpenAPI 3.x document")
            .into_iter()
            .map(|f: LintFinding| (f.location.as_str().to_string(), f.rule.diagnostic().name))
            .collect()
    }

    /// The findings with default settings.
    fn found_by_default(schema: &serde_json::Value) -> Vec<LintFinding> {
        lint(schema, &JsonSchemaSettings::default(), &[]).expect("a JSON Schema document")
    }

    /// Settings with `siblings` as the `ref_siblings` override.
    fn ref_siblings(siblings: RefSiblings) -> JsonSchemaSettings {
        JsonSchemaSettings::builder().ref_siblings(siblings).build()
    }

    fn pairs(items: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
        items
            .iter()
            .map(|(at, id)| ((*at).to_string(), *id))
            .collect()
    }

    #[test]
    fn a_clean_schema_has_no_findings() {
        let schema = json!({
            "$schema": DRAFT2020,
            "type": "object",
            "properties": {"a": {"$ref": "#/$defs/a"}, "b": {"type": "string", "minLength": 1}},
            "required": ["a"],
            "additionalProperties": false,
            "$defs": {"a": {"type": "integer", "minimum": 0}},
            "x-extension": {"anything": true}
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_keyword_suggests_the_nearest_keyword() {
        let schema = json!({"type": "string", "minLenght": 1});
        let expected: Vec<String> = vec![
            "/minLenght: \"minLenght\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"minLength\"? [unknown-keyword]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_key_that_is_no_typo_is_an_extension() {
        let schema = json!({
            "type": "object",
            "nullable": true,
            "discriminator": {},
            "markdownDescription": "m",
            "errorMessage": "e",
            "properties": {"a": {"frobnicate": true}}
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_swap_of_two_adjacent_letters_is_one_edit() {
        let schema = json!({"tpye": "string", "reqiured": [], "porperties": {}});
        let expected: Vec<String> = vec![
            "\"porperties\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"properties\"?".to_string(),
            "\"reqiured\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"required\"?".to_string(),
            "\"tpye\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"type\"?".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .into_iter()
            .map(|f: LintFinding| f.message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_long_key_is_no_typo() {
        let mut map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        map.insert("t".repeat(200_000), json!(1));
        map.insert("typee".to_string(), json!(1));
        let expected: Vec<(String, &str)> = pairs(&[("/typee", "unknown-keyword")]);
        let actual: Vec<(String, &str)> = found(&serde_json::Value::Object(map));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_keyword_suggestion_ignores_case() {
        let schema = json!({"additionalproperties": false});
        let expected: Vec<String> = vec![
            "\"additionalproperties\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"additionalProperties\"?".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .into_iter()
            .map(|f: LintFinding| f.message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn extension_keys_are_not_unknown_keywords() {
        let schema = json!({"x-internal": true, "properties": {"a": {"x-order": 1}}});
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn values_that_are_not_schemas_are_not_walked() {
        let schema = json!({
            "enum": [{"minLenght": 1}],
            "default": {"minLenght": 1},
            "examples": [{"minLenght": 1}],
            "properties": {"minLenght": {}},
            "maxLenght": {"minLenght": 1}
        });
        let expected: Vec<(String, &str)> = pairs(&[("/maxLenght", "unknown-keyword")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn other_draft_keyword_names_the_drafts_and_the_replacement() {
        let schema = json!({"$schema": DRAFT7, "$defs": {}});
        let expected: Vec<String> = vec![
            "\"$defs\" is not a draft 7 keyword, so it is ignored (drafts 2019-09 and 2020-12 define it); use \"definitions\"".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .into_iter()
            .map(|f: LintFinding| f.message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn other_draft_keyword_is_not_reported_where_a_reference_points_into_it() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {
                "a": {"$ref": "#/$defs/x"},
                "b": {"$ref": "#/properties/c/prefixItems/0"},
                "c": {"prefixItems": [{}]}
            },
            "$defs": {"x": {}},
            "dependentSchemas": {}
        });
        let expected: Vec<(String, &str)> = pairs(&[("/dependentSchemas", "other-draft-keyword")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn other_draft_annotations_are_not_reported() {
        let schema = json!({
            "$schema": DRAFT4,
            "$comment": "c",
            "examples": [1],
            "readOnly": true,
            "writeOnly": false,
            "deprecated": true,
            "contentMediaType": "application/json",
            "contentEncoding": "base64"
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn other_draft_keyword_in_each_draft() {
        let schemas: Vec<serde_json::Value> = vec![
            json!({"$schema": DRAFT4, "const": 1, "$id": "x", "propertyNames": {}}),
            json!({"$schema": DRAFT6, "id": "x", "if": {}}),
            json!({"$schema": DRAFT7, "dependentRequired": {}, "prefixItems": []}),
            json!({"$schema": DRAFT2019, "$dynamicRef": "#a", "prefixItems": []}),
            json!({"$schema": DRAFT2020, "$recursiveRef": "#", "additionalItems": false, "definitions": {}}),
        ];
        let expected: Vec<Vec<String>> = vec![
            vec![
                "\"$id\" is not a draft 4 keyword, so it is ignored (drafts 6, 7, 2019-09 and 2020-12 define it); use \"id\"".to_string(),
                "\"const\" is not a draft 4 keyword, so it is ignored (drafts 6, 7, 2019-09 and 2020-12 define it); use a one-value \"enum\"".to_string(),
                "\"propertyNames\" is not a draft 4 keyword, so it is ignored (drafts 6, 7, 2019-09 and 2020-12 define it)".to_string(),
            ],
            vec![
                "\"id\" is not a draft 6 keyword, so it is ignored (draft 4 defines it); use \"$id\"".to_string(),
                "\"if\" is not a draft 6 keyword, so it is ignored (drafts 7, 2019-09 and 2020-12 define it)".to_string(),
            ],
            vec![
                "\"dependentRequired\" is not a draft 7 keyword, so it is ignored (drafts 2019-09 and 2020-12 define it); use \"dependencies\"".to_string(),
                "\"prefixItems\" is not a draft 7 keyword, so it is ignored (draft 2020-12 defines it); use an array \"items\"".to_string(),
            ],
            vec![
                "\"$dynamicRef\" is not a draft 2019-09 keyword, so it is ignored (draft 2020-12 defines it); use \"$recursiveRef\"".to_string(),
                "\"prefixItems\" is not a draft 2019-09 keyword, so it is ignored (draft 2020-12 defines it); use an array \"items\"".to_string(),
            ],
            vec![
                "\"$recursiveRef\" is not a draft 2020-12 keyword, so it is ignored (draft 2019-09 defines it); use \"$dynamicRef\"".to_string(),
                "\"additionalItems\" is not a draft 2020-12 keyword, so it is ignored (drafts 4, 6, 7 and 2019-09 define it); use \"items\" after \"prefixItems\"".to_string(),
            ],
        ];
        let actual: Vec<Vec<String>> = schemas
            .iter()
            .map(|schema: &serde_json::Value| {
                found_by_default(schema)
                    .into_iter()
                    .map(|f: LintFinding| f.message)
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_schema_uri_turns_off_the_keyword_and_definition_rules_but_not_the_others() {
        let schema = json!({
            "$schema": "https://example.com/my-meta",
            "type": "array",
            "$defs": {"unused": {}},
            "minLenght": 1,
            "items": [{}],
            "anyOf": []
        });
        let expected: Vec<(String, &str)> = pairs(&[("/anyOf", "empty-combinator")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_3_is_not_judged_for_keywords() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "extends": {},
            "required": true,
            "anyOf": [],
            "allOf": [],
            "enum": [1],
            "const": 1
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_3_keywords_have_no_findings() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "type": "object",
            "additionalProperties": false,
            "required": true,
            "properties": {
                "a": {"type": "any", "minLength": 1, "required": true},
                "b": {"type": ["string", {"type": "integer"}], "minimum": 1},
                "c": {"disallow": ["null"], "extends": {"type": "number"}, "divisibleBy": 2},
                "d": {"type": "number", "exclusiveMinimum": true, "minimum": 0},
                "e": {"dependencies": {"f": "a"}}
            }
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    /// Settings that read the document as `OpenAPI`.
    fn openapi() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .build()
    }

    #[test]
    fn openapi_30_schema_object_fields_are_keywords() {
        let schema_object = json!({
            "type": "object",
            "nullable": true,
            "example": {"name": "Rex"},
            "discriminator": {"propertyName": "kind"},
            "xml": {"name": "pet"},
            "externalDocs": {"url": "https://example.com"},
            "deprecated": true,
            "properties": {
                "id": {"type": "integer", "readOnly": true, "example": 1},
                "secret": {"type": "string", "writeOnly": true}
            }
        });
        let document = json!({
            "openapi": "3.0.3",
            "info": {"title": "Pets", "version": "1"},
            "paths": {},
            "components": {"schemas": {"Pet": schema_object.clone()}}
        });
        let expected: (Found, Found) = (
            Vec::new(),
            pairs(&[
                ("/example", "unknown-keyword"),
                ("/properties/id/example", "unknown-keyword"),
            ]),
        );
        let actual: (Found, Found) = (found_with(&document, &openapi()), found(&schema_object));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_components_are_linted_where_they_are_written() {
        let document = json!({
            "openapi": "3.0.3",
            "info": {"title": "Pets", "version": "1"},
            "paths": {},
            "components": {"schemas": {
                "Pet": {"type": "string", "minLenght": 1, "items": {"$ref": "#/components/schemas/Tag"}},
                "Tag": {"type": "object", "required": ["name"], "additionalProperties": false}
            }}
        });
        let expected: Vec<(String, &str)> = pairs(&[
            ("/components/schemas/Pet/items", "inapplicable-keyword"),
            ("/components/schemas/Pet/minLenght", "unknown-keyword"),
            ("/components/schemas/Tag/required/0", "required-undeclared"),
        ]);
        let actual: Vec<(String, &str)> = found_with(&document, &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_reads_components_as_2020_12_with_its_vocabulary() {
        let document = json!({
            "openapi": "3.1.0",
            "info": {"title": "Pets", "version": "1"},
            "components": {"schemas": {"Pet": {
                "type": ["array", "null"],
                "example": {},
                "discriminator": {"propertyName": "kind"},
                "nullable": true,
                "items": [{}]
            }}}
        });
        let expected: Vec<(String, &str)> =
            pairs(&[("/components/schemas/Pet/items", "items-array")]);
        let actual: Vec<(String, &str)> = found_with(&document, &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_document_that_is_not_openapi_3_is_the_error_parsing_gives() {
        let documents: Vec<serde_json::Value> = vec![
            json!({"openapi": "2.0", "components": {"schemas": {"Pet": {"minLenght": 1}}}}),
            json!({"swagger": "2.0", "definitions": {"Pet": {"minLenght": 1}}}),
            json!({"type": "string", "minLenght": 1}),
            json!([1]),
            json!({"openapi": "3.0.3", "components": {"schemas": []}}),
            json!({"openapi": "3.0.3", "paths": []}),
            json!({"openapi": "3.1.0", "webhooks": 1}),
            json!({"openapi": "3.1.0", "paths": {"/a": {"$ref": "#/components/pathItems/None"}}}),
        ];
        let expected: Vec<Result<usize, OpenApiError>> = vec![
            Err(OpenApiError::UnsupportedVersion {
                version: "2.0".to_string(),
            }),
            Err(OpenApiError::MissingVersion),
            Err(OpenApiError::MissingVersion),
            Err(OpenApiError::MissingVersion),
            Err(OpenApiError::InvalidComponents),
            Err(OpenApiError::InvalidPaths),
            Err(OpenApiError::InvalidWebhooks),
            Err(OpenApiError::UnresolvedReference {
                reference: "#/components/pathItems/None".to_string(),
            }),
        ];
        let actual: Vec<Result<usize, OpenApiError>> = documents
            .iter()
            .map(|document: &serde_json::Value| {
                lint(document, &openapi(), &[]).map(|findings: Vec<LintFinding>| findings.len())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_inline_schemas_of_operations_are_linted_once_each() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {"/pets": {
                "parameters": [{"name": "q", "in": "query", "schema": {"type": "string", "minimum": 1}}],
                "get": {
                    "parameters": [{"$ref": "#/components/parameters/Limit"}],
                    "responses": {"200": {"content": {"application/json": {
                        "schema": {"type": "array", "items": {"$ref": "#/components/schemas/Pet"}, "maxLength": 1}
                    }}}}
                },
                "post": {
                    "parameters": [{"$ref": "#/components/parameters/Limit"}],
                    "requestBody": {"content": {"application/json": {
                        "schema": {"properties": {"a": {"minLenght": 1}}}
                    }}}
                }
            }},
            "webhooks": {"new": {"post": {"requestBody": {"content": {"application/json": {
                "schema": {"enum": [1], "const": 1}
            }}}}}},
            "components": {
                "parameters": {"Limit": {"name": "limit", "in": "query", "schema": {"type": "integer", "format": "email"}}},
                "schemas": {"Pet": {"type": "string", "properties": {}}}
            }
        });
        let expected: Vec<(String, &str)> = pairs(&[
            (
                "/components/parameters/Limit/schema/format",
                "inapplicable-format",
            ),
            ("/components/schemas/Pet/properties", "inapplicable-keyword"),
            (
                "/paths/~1pets/get/responses/200/content/application~1json/schema/maxLength",
                "inapplicable-keyword",
            ),
            (
                "/paths/~1pets/parameters/0/schema/minimum",
                "inapplicable-keyword",
            ),
            (
                "/paths/~1pets/post/requestBody/content/application~1json/schema/properties/a/minLenght",
                "unknown-keyword",
            ),
            (
                "/webhooks/new/post/requestBody/content/application~1json/schema/enum",
                "enum-with-const",
            ),
        ]);
        let actual: Vec<(String, &str)> = found_with(&document, &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_ignores_ref_siblings_and_31_does_not() {
        let document = |version: &str| {
            json!({
                "openapi": version,
                "paths": {},
                "components": {"schemas": {
                    "Name": {"type": "string"},
                    "Pet": {"properties": {"name": {
                        "$ref": "#/components/schemas/Name", "minLength": 1, "description": "d", "nullable": true
                    }}}
                }}
            })
        };
        let expected: Vec<Found> = vec![
            pairs(&[(
                "/components/schemas/Pet/properties/name/minLength",
                "ignored-ref-sibling",
            )]),
            Vec::new(),
        ];
        let actual: Vec<Found> = vec![
            found_with(&document("3.0.3"), &openapi()),
            found_with(&document("3.1.0"), &openapi()),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn forced_version_wins_over_schema_and_embedded_schema() {
        let schema = json!({
            "$schema": DRAFT7,
            "$defs": {"a": {"$id": "http://example.com/a", "$schema": DRAFT7, "$defs": {}}},
            "$ref": "#/$defs/a"
        });
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft202012)
            .build();
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found_with(&schema, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_version_applies_only_without_schema() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft07)
            .build();
        let expected: Vec<Vec<(String, &str)>> = vec![
            pairs(&[("/prefixItems", "other-draft-keyword")]),
            Vec::new(),
        ];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found_with(&json!({"prefixItems": []}), &settings),
            found_with(&json!({"$schema": DRAFT2020, "prefixItems": []}), &settings),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_is_read_in_its_own_draft() {
        let schema = json!({
            "$schema": DRAFT2020,
            "properties": {
                "old": {
                    "$id": "http://example.com/old",
                    "$schema": DRAFT7,
                    "items": [{}],
                    "$defs": {}
                },
                "new": {"items": [{}]}
            }
        });
        let expected: Vec<(String, &str)> = pairs(&[
            ("/properties/new/items", "items-array"),
            ("/properties/old/$defs", "other-draft-keyword"),
        ]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_without_an_id_does_not_switch_draft() {
        let schema = json!({
            "$schema": DRAFT2020,
            "properties": {"a": {"$schema": DRAFT7, "items": [{}]}}
        });
        let expected: Vec<(String, &str)> = pairs(&[("/properties/a/items", "items-array")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_an_unknown_schema_is_not_judged_for_keywords() {
        let schema = json!({
            "properties": {
                "a": {"$id": "http://example.com/a", "$schema": "https://example.com/meta", "custom": 1}
            }
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn items_array_is_an_error_only_in_2020_12() {
        let message: &str = "\"items\" holds an array, which draft 2020-12 does not allow; write the tuple as \"prefixItems\"";
        let expected: Vec<Vec<(String, &str)>> = vec![
            Vec::new(),
            Vec::new(),
            vec![("/items".to_string(), message)],
        ];
        let actual: Vec<Vec<(String, &str)>> = [DRAFT7, DRAFT2019, DRAFT2020]
            .iter()
            .map(|uri: &&str| {
                found_by_default(&json!({"$schema": uri, "items": [{}, {}]}))
                    .into_iter()
                    .map(|f: LintFinding| {
                        (
                            f.location.as_str().to_string(),
                            if f.message == message {
                                message
                            } else {
                                "other"
                            },
                        )
                    })
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_with_const_is_reported_where_const_exists() {
        let expected: Vec<Vec<(String, &str)>> = vec![
            pairs(&[("/enum", "enum-with-const")]),
            pairs(&[("/const", "other-draft-keyword")]),
            Vec::new(),
        ];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&json!({"enum": [1, 2], "const": 1})),
            found(&json!({"$schema": DRAFT4, "enum": [1, 2], "const": 1})),
            found(&json!({"enum": [1, 2]})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_combinators_are_errors_and_non_empty_ones_are_not() {
        let schema = json!({
            "allOf": [],
            "anyOf": [{}],
            "properties": {"a": {"oneOf": []}, "b": {"anyOf": []}}
        });
        let expected: Vec<(String, &str)> = pairs(&[
            ("/allOf", "empty-combinator"),
            ("/properties/a/oneOf", "empty-combinator"),
            ("/properties/b/anyOf", "empty-combinator"),
        ]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_undeclared_points_at_each_forbidden_name() {
        let schema = json!({
            "type": "object",
            "properties": {"a": {}},
            "patternProperties": {"^x_": {}},
            "required": ["a", "b", "x_c", "d"],
            "additionalProperties": false
        });
        let expected: Vec<String> = vec![
            "/required/1: \"b\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid [required-undeclared]".to_string(),
            "/required/3: \"d\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid [required-undeclared]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_undeclared_needs_additional_properties_false() {
        let expected: Vec<Vec<(String, &str)>> = vec![Vec::new(), Vec::new(), Vec::new()];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&json!({"required": ["b"]})),
            found(&json!({"required": ["b"], "additionalProperties": {"type": "string"}})),
            found(&json!({"required": ["b"], "additionalProperties": true})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_undeclared_skips_a_pattern_that_does_not_compile() {
        let schema = json!({
            "required": ["b"],
            "patternProperties": {"(": {}},
            "additionalProperties": false
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inapplicable_keyword_message_quotes_the_type() {
        let schema = json!({"type": "integer", "minLength": 1});
        let expected: Vec<String> = vec![
            "\"minLength\" applies only to strings, but \"type\": \"integer\" excludes them, so it never applies".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .into_iter()
            .map(|f: LintFinding| f.message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inapplicable_keyword_per_type() {
        let expected: Vec<Vec<(String, &str)>> = vec![
            pairs(&[
                ("/minimum", "inapplicable-keyword"),
                ("/properties", "inapplicable-keyword"),
            ]),
            pairs(&[
                ("/items", "inapplicable-keyword"),
                ("/pattern", "inapplicable-keyword"),
            ]),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&json!({"type": "string", "minimum": 1, "properties": {}})),
            found(&json!({"type": ["object", "null"], "items": {}, "pattern": "a"})),
            // `integer` is a number.
            found(&json!({"type": "integer", "minimum": 1, "multipleOf": 2})),
            // Any listed type makes the keyword apply.
            found(&json!({"type": ["string", "array"], "minLength": 1, "minItems": 1})),
            // No `type`, an empty or unknown one: nothing to judge.
            found(&json!({"minLength": 1, "minimum": 1})),
            found(&json!({"type": [], "minLength": 1})),
            found(&json!({"type": "strnig", "minLength": 1})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn unreachable_definition_in_defs_and_definitions() {
        let expected: Vec<Vec<(String, &str)>> = vec![
            pairs(&[("/$defs/unused", "unreachable-definition")]),
            pairs(&[("/definitions/unused", "unreachable-definition")]),
        ];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&json!({
                "$ref": "#/$defs/used",
                "$defs": {"used": {}, "unused": {}}
            })),
            found(&json!({
                "$schema": DRAFT7,
                "properties": {"a": {"$ref": "#/definitions/used"}},
                "definitions": {"used": {}, "unused": {}}
            })),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn unreachable_definition_follows_references_between_definitions() {
        let schema = json!({
            "type": "object",
            "properties": {"a": {"$ref": "#/$defs/a"}},
            "$defs": {
                "a": {"items": {"$ref": "#/$defs/b/properties/c"}},
                "b": {"properties": {"c": {"$ref": "#/$defs/c"}}},
                "c": {},
                "loop": {"$ref": "#/$defs/loop"},
                "my%2Fdef": {},
                "a~b": {}
            },
            "anyOf": [{"$ref": "#/$defs/my%252Fdef"}, {"$ref": "other.json#/$defs/a~0b"}]
        });
        let expected: Vec<(String, &str)> = pairs(&[("/$defs/loop", "unreachable-definition")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definition_with_an_id_or_anchor_counts_as_reached() {
        let schema = json!({
            "type": "object",
            "$defs": {
                "named": {"$id": "http://example.com/named"},
                "anchored": {"properties": {"a": {"$anchor": "a"}}},
                "dynamic": {"$dynamicAnchor": "node"},
                "plain": {}
            }
        });
        let expected: Vec<(String, &str)> = pairs(&[("/$defs/plain", "unreachable-definition")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_only_document_has_no_unreachable_definitions() {
        let schema = json!({
            "$schema": DRAFT2020,
            "$id": "http://example.com/defs",
            "title": "Shared definitions",
            "$defs": {"a": {}, "b": {}}
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn findings_are_sorted_by_location_then_rule() {
        let schema = json!({
            "type": "string",
            "properties": {"b": {"anyOf": []}, "a": {"minLenght": 1}},
            "$defs": {"z": {}},
            "minLenght": 1
        });
        let expected: Vec<(String, &str)> = pairs(&[
            ("/$defs/z", "unreachable-definition"),
            ("/minLenght", "unknown-keyword"),
            ("/properties", "inapplicable-keyword"),
            ("/properties/a/minLenght", "unknown-keyword"),
            ("/properties/b/anyOf", "empty-combinator"),
        ]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn rule_ids_and_severities_are_stable() {
        let expected: Vec<(&str, Severity)> = vec![
            ("unknown-keyword", Severity::Warning),
            ("other-draft-keyword", Severity::Warning),
            ("inapplicable-keyword", Severity::Warning),
            ("required-undeclared", Severity::Error),
            ("unreachable-definition", Severity::Warning),
            ("items-array", Severity::Error),
            ("enum-with-const", Severity::Warning),
            ("empty-combinator", Severity::Error),
            ("ignored-ref-sibling", Severity::Warning),
            ("dependent-required-undeclared", Severity::Warning),
            ("required-unevaluated", Severity::Error),
            ("inapplicable-format", Severity::Warning),
        ];
        let actual: Vec<(&str, Severity)> = LintRule::ALL
            .iter()
            .map(|rule: &LintRule| (rule.diagnostic().name, rule.diagnostic().severity))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_rule_parses_from_its_name_or_code_and_nothing_else() {
        let unknown = |given: &str| {
            Err(UnknownLintRule {
                given: given.to_string(),
            })
        };
        let expected: Vec<Result<LintRule, UnknownLintRule>> = vec![
            Ok(LintRule::UnknownKeyword),
            Ok(LintRule::UnknownKeyword),
            Ok(LintRule::InapplicableFormat),
            unknown("unknown_keyword"),
            unknown("JSRS02001-unknown-keyword"),
            // Another area's diagnostic.
            unknown("invalid-json"),
            unknown(""),
        ];
        let actual: Vec<Result<LintRule, UnknownLintRule>> = [
            "unknown-keyword",
            "JSRS02001",
            "jsrs02012",
            "unknown_keyword",
            "JSRS02001-unknown-keyword",
            "invalid-json",
            "",
        ]
        .into_iter()
        .map(str::parse)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_rule_names_the_rules_there_are() {
        let expected: String = "no lint rule is named \"typo\"; the rules are unknown-keyword, other-draft-keyword, inapplicable-keyword, required-undeclared, unreachable-definition, items-array, enum-with-const, empty-combinator, ignored-ref-sibling, dependent-required-undeclared, required-unevaluated and inapplicable-format".to_string();
        let actual: String = "typo"
            .parse::<LintRule>()
            .expect_err("no such rule")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn allowed_rules_are_left_out() {
        let schema = json!({"minLenght": 1, "anyOf": [], "enum": [1], "const": 1});
        let allow: [&[LintRule]; 3] = [
            &[LintRule::EmptyCombinator],
            &[LintRule::UnknownKeyword, LintRule::EnumWithConst],
            &LintRule::ALL,
        ];
        let expected: Vec<Vec<LintRule>> = vec![
            vec![LintRule::EnumWithConst, LintRule::UnknownKeyword],
            vec![LintRule::EmptyCombinator],
            Vec::new(),
        ];
        let actual: Vec<Vec<LintRule>> = allow
            .into_iter()
            .map(|allow: &[LintRule]| {
                lint(&schema, &JsonSchemaSettings::default(), allow)
                    .expect("a JSON Schema document")
                    .into_iter()
                    .map(|f: LintFinding| f.rule)
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_beside_a_ref_are_ignored_in_drafts_4_to_7_only() {
        let schema = |draft: &str| json!({"$schema": draft, "properties": {"a": {"$ref": "#", "minLength": 1}}});
        let finding: Found = pairs(&[("/properties/a/minLength", "ignored-ref-sibling")]);
        let expected: Vec<Found> = vec![
            finding.clone(),
            finding.clone(),
            finding,
            Vec::new(),
            Vec::new(),
        ];
        let actual: Vec<Found> = [DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020]
            .iter()
            .map(|draft: &&str| found(&schema(draft)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_ref_siblings_setting_decides_whether_siblings_are_ignored() {
        let schema = |draft: &str| json!({"$schema": draft, "properties": {"a": {"$ref": "#", "minLength": 1}}});
        let expected: Vec<Found> = vec![
            Vec::new(),
            pairs(&[("/properties/a/minLength", "ignored-ref-sibling")]),
        ];
        let actual: Vec<Found> = vec![
            found_with(&schema(DRAFT7), &ref_siblings(RefSiblings::Evaluated)),
            found_with(&schema(DRAFT2020), &ref_siblings(RefSiblings::Ignored)),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_definitions_and_pointed_at_keywords_beside_a_ref_are_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "$id": "http://example.com/root",
            "$comment": "c",
            "title": "t",
            "description": "d",
            "default": {},
            "examples": [],
            "$ref": "#/definitions/a",
            "definitions": {"a": {"properties": {"b": {"$ref": "#/properties/c"}}}},
            "properties": {"c": {}},
            "x-extension": 1
        });
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_ignored_sibling_is_reported_once_and_not_for_what_it_means() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"a": {
                "$ref": "#",
                "type": "string",
                "minimum": 1,
                "required": ["b"],
                "additionalProperties": false,
                "anyOf": [],
                "minLenght": 1
            }}
        });
        let expected: Found = pairs(&[
            ("/properties/a/additionalProperties", "ignored-ref-sibling"),
            ("/properties/a/anyOf", "ignored-ref-sibling"),
            ("/properties/a/minLenght", "unknown-keyword"),
            ("/properties/a/minimum", "ignored-ref-sibling"),
            ("/properties/a/required", "ignored-ref-sibling"),
            ("/properties/a/type", "ignored-ref-sibling"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_that_restates_the_refs_target_is_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {
                "a": {"$ref": "#/definitions/a", "type": "object", "required": ["c"]},
                "b": {"$ref": "other.json#/definitions/a", "type": "object"}
            },
            "definitions": {"a": {"type": "object", "required": ["b"]}}
        });
        let expected: Found = pairs(&[
            ("/properties/a/required", "ignored-ref-sibling"),
            ("/properties/b/type", "ignored-ref-sibling"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_named_ref_makes_nothing_ignored() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"$ref": {"type": "string"}, "minLength": {"type": "integer"}}
        });
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_ignored_ref_sibling_says_how_to_apply_both() {
        let schema = json!({"$schema": DRAFT7, "allOf": [{"$ref": "#/x", "type": "object"}]});
        let expected: Vec<String> = vec![
            "/allOf/0/type: \"type\" beside \"$ref\" is ignored; to apply both, put the \"$ref\" in an \"allOf\" [ignored-ref-sibling]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_required_names_a_forbidden_property() {
        let schema = json!({
            "properties": {"a": {}, "b": {}},
            "patternProperties": {"^x-": {}},
            "dependentRequired": {"a": ["b", "x-c", "d"], "e": ["a"], "f": []},
            "additionalProperties": false
        });
        let expected: Vec<String> = vec![
            "/dependentRequired/a/2: \"a\" requires \"d\", but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object with \"a\" is valid [dependent-required-undeclared]".to_string(),
            "/dependentRequired/e: \"additionalProperties\": false forbids \"e\" (no \"properties\" or \"patternProperties\" entry allows it), so this \"dependentRequired\" entry never applies [dependent-required-undeclared]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_required_without_a_false_additional_properties_is_no_finding() {
        let schemas: [serde_json::Value; 3] = [
            json!({"properties": {"a": {}}, "dependentRequired": {"a": ["b"]}}),
            json!({"properties": {"a": {}}, "dependentRequired": {"a": ["b"]}, "additionalProperties": {}}),
            // A pattern that does not compile may allow the name.
            json!({"properties": {"a": {}}, "patternProperties": {"(": {}}, "dependentRequired": {"a": ["b"]}, "additionalProperties": false}),
        ];
        let expected: Vec<Found> = vec![Vec::new(), Vec::new(), Vec::new()];
        let actual: Vec<Found> = schemas.iter().map(found).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_array_in_dependencies_is_read_in_the_drafts_that_define_it() {
        let schema = |draft: &str| {
            json!({
                "$schema": draft,
                "properties": {"a": {}, "c": {}},
                "dependencies": {"a": ["b"], "c": {"required": ["a"]}},
                "additionalProperties": false
            })
        };
        let finding: Found = pairs(&[("/dependencies/a/0", "dependent-required-undeclared")]);
        let actual: Vec<Found> = [DRAFT4, DRAFT6, DRAFT7]
            .iter()
            .map(|draft: &&str| found(&schema(draft)))
            .collect();
        let expected: Vec<Found> = vec![finding.clone(), finding.clone(), finding];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_required_is_no_keyword_before_2019() {
        let schema = |draft: &str| {
            json!({
                "$schema": draft,
                "properties": {"a": {}},
                "dependentRequired": {"a": ["b"]},
                "additionalProperties": false
            })
        };
        let expected: Vec<Found> = vec![
            pairs(&[("/dependentRequired", "other-draft-keyword")]),
            pairs(&[("/dependentRequired/a/0", "dependent-required-undeclared")]),
        ];
        let actual: Vec<Found> = vec![found(&schema(DRAFT7)), found(&schema(DRAFT2019))];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_property_nothing_evaluates_is_an_error() {
        let schema = json!({
            "properties": {"a": {}},
            "patternProperties": {"^x-": {}},
            "allOf": [{"$ref": "#/$defs/b"}, {"not": {"properties": {"d": {}}}}],
            "required": ["a", "x-1", "b", "c", "d"],
            "unevaluatedProperties": false,
            "$defs": {"b": {"properties": {"b": {}}}}
        });
        let expected: Vec<String> = vec![
            "/required/3: \"c\" is required, but \"unevaluatedProperties\": false forbids it (nothing in this schema evaluates it), so no object is valid [required-unevaluated]".to_string(),
            "/required/4: \"d\" is required, but \"unevaluatedProperties\": false forbids it (nothing in this schema evaluates it), so no object is valid [required-unevaluated]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_applicator_in_place_can_evaluate_a_required_property() {
        let a = json!({"properties": {"a": {}}});
        let applicators: Vec<serde_json::Value> = vec![
            json!({"allOf": [a]}),
            json!({"anyOf": [{}, a]}),
            json!({"oneOf": [{}, a]}),
            json!({"if": a}),
            json!({"if": {}, "then": a}),
            json!({"if": {}, "else": a}),
            json!({"dependentSchemas": {"b": a}}),
            json!({"allOf": [{"anyOf": [{"$ref": "#/$defs/a"}]}], "$defs": {"a": a}}),
            json!({"allOf": [{"additionalProperties": {}}]}),
            json!({"allOf": [{"unevaluatedProperties": true}]}),
            json!({"additionalProperties": {"type": "string"}}),
            json!({"patternProperties": {"(": {}}}),
        ];
        let expected: Vec<Found> = vec![Vec::new(); applicators.len()];
        let actual: Vec<Found> = applicators
            .into_iter()
            .map(|mut schema: serde_json::Value| {
                schema["required"] = json!(["a"]);
                schema["unevaluatedProperties"] = json!(false);
                found(&schema)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_reference_that_cannot_be_followed_for_sure_hides_the_required_property() {
        let references: Vec<serde_json::Value> = vec![
            json!({"$ref": "other.json"}),
            json!({"$ref": "other.json#/$defs/a"}),
            json!({"$ref": "#anchor"}),
            json!({"$ref": "#/$defs/none"}),
            json!({"$dynamicRef": "#node"}),
            // The nested id may be what the pointer is relative to.
            json!({"$ref": "#/$defs/b", "$defs": {"b": {"$id": "http://example.com/b"}}}),
        ];
        let expected: Vec<Found> = vec![Vec::new(); references.len()];
        let actual: Vec<Found> = references
            .into_iter()
            .map(|mut schema: serde_json::Value| {
                schema["required"] = json!(["a"]);
                schema["unevaluatedProperties"] = json!(false);
                found(&schema)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_recursive_reference_is_followed_once() {
        let schema = json!({
            "$ref": "#/$defs/a",
            "required": ["x"],
            "unevaluatedProperties": false,
            "$defs": {"a": {"properties": {"b": {}}, "allOf": [{"$ref": "#/$defs/a"}]}}
        });
        let expected: Found = pairs(&[("/required/0", "required-unevaluated")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_properties_is_no_keyword_before_2019() {
        let schema = |draft: &str| json!({"$schema": draft, "required": ["a"], "unevaluatedProperties": false});
        let expected: Vec<Found> = vec![
            pairs(&[("/unevaluatedProperties", "other-draft-keyword")]),
            pairs(&[("/required/0", "required-unevaluated")]),
            pairs(&[("/required/0", "required-unevaluated")]),
        ];
        let actual: Vec<Found> = [DRAFT7, DRAFT2019, DRAFT2020]
            .iter()
            .map(|draft: &&str| found(&schema(draft)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_format_the_type_excludes_never_applies() {
        let schema = json!({"properties": {
            "a": {"type": "integer", "format": "email"},
            "b": {"type": "string", "format": "int32"},
            "c": {"type": ["boolean", "null"], "format": "int64"}
        }});
        let expected: Vec<String> = vec![
            "/properties/a/format: format \"email\" describes only strings, but \"type\": \"integer\" excludes them, so it never applies [inapplicable-format]".to_string(),
            "/properties/b/format: format \"int32\" describes only numbers, but \"type\": \"string\" excludes them, so it never applies [inapplicable-format]".to_string(),
            "/properties/c/format: format \"int64\" describes only numbers and strings, but \"type\": [\"boolean\",\"null\"] excludes them, so it never applies [inapplicable-format]".to_string(),
        ];
        let actual: Vec<String> = found_by_default(&schema)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_format_one_of_the_types_takes_applies() {
        let schema = json!({"properties": {
            "a": {"type": ["integer", "string"], "format": "email"},
            "b": {"type": "integer", "format": "int32"},
            "c": {"type": "number", "format": "double"},
            "d": {"type": "string", "format": "int64"},
            "e": {"type": "integer", "format": "int64"},
            "f": {"format": "email"},
            "g": {"type": "integer", "format": "made-up"},
            "h": {"type": "integer", "format": 1},
            "i": {"type": "strin", "format": "int32"},
            "j": {"type": [], "format": "int32"},
            "k": {"type": "string", "format": "binary"},
            "l": {"type": "string", "format": "byte"},
            "m": {"type": "integer", "format": "byte"}
        }});
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unused_nested_definition_is_reported() {
        let schema = |draft: &str, key: &str| {
            json!({
                "$schema": draft,
                "type": "object",
                "properties": {"a": {
                    "type": "object",
                    "properties": {"b": {"$ref": format!("#/properties/a/{key}/used")}},
                    key: {"used": {}, "unused": {}}
                }}
            })
        };
        let expected: Vec<Found> = vec![
            pairs(&[("/properties/a/definitions/unused", "unreachable-definition")]),
            pairs(&[("/properties/a/$defs/unused", "unreachable-definition")]),
        ];
        let actual: Vec<Found> = vec![
            found(&schema(DRAFT4, "definitions")),
            found(&schema(DRAFT2020, "$defs")),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn of_nested_unused_definitions_only_the_outermost_is_reported() {
        let schema = json!({
            "type": "object",
            "$defs": {"a": {"type": "object", "$defs": {"b": {"type": "object", "$defs": {"c": {}}}}}}
        });
        let expected: Found = pairs(&[("/$defs/a", "unreachable-definition")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definition_unused_inside_a_used_one_is_reported() {
        let schema = json!({
            "$ref": "#/$defs/a",
            "$defs": {"a": {"type": "object", "$defs": {"b": {}}}}
        });
        let expected: Found = pairs(&[("/$defs/a/$defs/b", "unreachable-definition")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_definition_reached_from_its_own_resource_is_used() {
        let schema = json!({
            "type": "object",
            "properties": {"a": {
                "$id": "http://example.com/a",
                "type": "object",
                "properties": {"b": {"$ref": "#/$defs/used"}},
                "$defs": {"used": {}, "unused": {}}
            }}
        });
        let expected: Found = pairs(&[("/properties/a/$defs/unused", "unreachable-definition")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_definition_that_may_be_named_another_way_is_not_reported() {
        let schemas: Vec<serde_json::Value> = vec![
            // By an anchor, a dynamic anchor or an id in it.
            json!({"type": "object", "not": {"type": "object", "$defs": {"a": {"$anchor": "a"}}}}),
            json!({"type": "object", "not": {"type": "object", "$defs": {"a": {"$dynamicAnchor": "a"}}}}),
            json!({"type": "object", "not": {"type": "object", "$defs": {"a": {"items": {"$id": "http://example.com/a"}}}}}),
            // Through another resource's URI.
            json!({
                "$ref": "http://example.com/b#/$defs/a",
                "not": {"$id": "http://example.com/b", "type": "object", "$defs": {"a": {}}}
            }),
            // By a dynamic reference that is a JSON Pointer.
            json!({"$dynamicRef": "#/not/$defs/a", "not": {"type": "object", "$defs": {"a": {}}}}),
            // The object that holds them asserts nothing, so it is a library.
            json!({"type": "object", "not": {"$defs": {"a": {}}}}),
        ];
        let expected: Vec<Found> = vec![Vec::new(); schemas.len()];
        let actual: Vec<Found> = schemas.iter().map(found).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_reference_through_an_unknown_keyword_reaches_definitions() {
        let schema = json!({
            "properties": {"a": {"$ref": "#/shared/a"}, "b": {"$ref": "#/$defs/group/b"}},
            "shared": {"a": {"$ref": "#/$defs/c"}},
            "$defs": {"group": {"b": {"$ref": "#/$defs/d"}}, "c": {}, "d": {}, "e": {}}
        });
        let expected: Found = pairs(&[("/$defs/e", "unreachable-definition")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_boolean_or_non_object_document_has_no_findings() {
        let expected: Vec<Vec<(String, &str)>> = vec![Vec::new(), Vec::new(), Vec::new()];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&json!(true)),
            found(&json!(false)),
            found(&json!([1, 2])),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_root_finding_displays_its_location_as_root() {
        let finding: LintFinding = LintFinding {
            rule: LintRule::EmptyCombinator,
            location: JsonPointer::root(),
            message: "m".to_string(),
        };
        let expected: &str = "root: m [empty-combinator]";
        let actual: String = finding.to_string();
        assert_eq!(expected, actual);
    }
}
