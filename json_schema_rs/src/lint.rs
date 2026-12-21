//! Schema lint: likely mistakes in a schema document that validation silently accepts.
//!
//! [`lint`] reads a document as written and returns one [`LintFinding`] per likely mistake,
//! each with a stable [`LintRule`], the JSON Pointer of the keyword at fault and a message. It
//! changes nothing: parsing, compiling and validating never run it, and a finding never changes
//! a verdict. Why the rules are what they are: DESIGN.md, *Schema lint*.
//!
//! | Rule | Severity | Example | Why it is likely a mistake |
//! |---|---|---|---|
//! | `unknown-keyword` | warning | `{"minLenght": 1}` | No draft defines it, and it is one or two edits from a keyword, so it is likely a typo. |
//! | `other-draft-keyword` | warning | `{"$schema": ".../draft-07/schema#", "$defs": {}}` | Another draft defines it; this one ignores it. |
//! | `inapplicable-keyword` | warning | `{"type": "integer", "minLength": 1}` | It constrains a type that `type` excludes, so it never applies. |
//! | `required-undeclared` | error | `{"required": ["b"], "additionalProperties": false}` | The property is required and forbidden: no object is valid. |
//! | `unreachable-definition` | warning | `{"type": "object", "$defs": {"a": {}}}` | No `$ref` from the root reaches it. |
//! | `items-array` | error | `{"items": [{}, {}]}` (2020-12) | 2020-12 writes a tuple as `prefixItems`. |
//! | `enum-with-const` | warning | `{"enum": [1, 2], "const": 1}` | `const` alone decides; `enum` is redundant or contradicts it. |
//! | `empty-combinator` | error | `{"anyOf": []}` | No draft allows an empty `allOf`, `anyOf` or `oneOf`. |
//!
//! # Example
//!
//! ```
//! use json_schema_rs::JsonSchemaSettings;
//! use json_schema_rs::lint::{LintFinding, LintRule, lint};
//! use serde_json::json;
//!
//! let schema = json!({"type": "string", "minLenght": 1});
//! let findings: Vec<LintFinding> = lint(&schema, &JsonSchemaSettings::default());
//! assert_eq!(LintRule::UnknownKeyword, findings[0].rule);
//! assert_eq!(
//!     "/minLenght: \"minLenght\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"minLength\"? [unknown-keyword]",
//!     findings[0].to_string()
//! );
//! ```

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Map, Value};

use crate::json_pointer::{JsonPointer, fragment_to_pointer};
use crate::json_schema::dialect::{Dialect, SubschemaPosition};
use crate::json_schema::json_schema::opens_embedded_resource;
use crate::json_schema::{
    InputFormat, JsonSchemaSettings, OpenApiKeywords, SpecVersion, schema_object_dialect,
};
use crate::validator::ecma_regex;

/// How sure a rule is that its finding is a mistake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    /// The schema cannot mean what it says: the metaschema rejects it, or no instance of the
    /// type it describes is valid.
    Error,
    /// The schema is valid, but part of it has no effect.
    Warning,
}

impl Severity {
    /// The severity's name: `"error"` or `"warning"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A lint rule. Each has a stable id ([`LintRule::id`]) and a fixed [`Severity`]; the module
/// docs list them with an example each.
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
    /// A root `$defs` or `definitions` entry that no `$ref` reachable from the root schema
    /// reaches.
    UnreachableDefinition,
    /// An array `items` in a draft where `items` is one schema (2020-12).
    ItemsArray,
    /// `enum` and `const` in one schema object.
    EnumWithConst,
    /// An empty `allOf`, `anyOf` or `oneOf`.
    EmptyCombinator,
}

impl LintRule {
    /// Every rule.
    pub const ALL: [LintRule; 8] = [
        LintRule::UnknownKeyword,
        LintRule::OtherDraftKeyword,
        LintRule::InapplicableKeyword,
        LintRule::RequiredUndeclared,
        LintRule::UnreachableDefinition,
        LintRule::ItemsArray,
        LintRule::EnumWithConst,
        LintRule::EmptyCombinator,
    ];

    /// The rule's stable id, in kebab case (`"unknown-keyword"`).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            LintRule::UnknownKeyword => "unknown-keyword",
            LintRule::OtherDraftKeyword => "other-draft-keyword",
            LintRule::InapplicableKeyword => "inapplicable-keyword",
            LintRule::RequiredUndeclared => "required-undeclared",
            LintRule::UnreachableDefinition => "unreachable-definition",
            LintRule::ItemsArray => "items-array",
            LintRule::EnumWithConst => "enum-with-const",
            LintRule::EmptyCombinator => "empty-combinator",
        }
    }

    /// The rule's severity.
    #[must_use]
    pub const fn severity(self) -> Severity {
        match self {
            LintRule::RequiredUndeclared | LintRule::ItemsArray | LintRule::EmptyCombinator => {
                Severity::Error
            }
            LintRule::UnknownKeyword
            | LintRule::OtherDraftKeyword
            | LintRule::InapplicableKeyword
            | LintRule::UnreachableDefinition
            | LintRule::EnumWithConst => Severity::Warning,
        }
    }
}

impl fmt::Display for LintRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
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

impl LintFinding {
    /// The finding's severity, its rule's.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        self.rule.severity()
    }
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

/// Lints `document`, a JSON Schema document as written, and returns every finding, sorted by
/// location (a schema before what it holds, keys in order), then by rule.
///
/// The document is read in the draft `settings` and its `$schema` pick, as parsing picks it
/// (`forced_spec_version`, then the root's `$schema`, then `default_spec_version`, then
/// 2020-12); an embedded resource with its own `$schema` is read in that draft. Where the
/// draft is not known (an unrecognised `$schema`, which may name a custom metaschema with
/// keywords of its own, or drafts 0 to 3), the keyword rules (`unknown-keyword`,
/// `other-draft-keyword`, `items-array`) and `unreachable-definition` do not run. Only the schema positions the draft
/// defines are walked: values of unknown keywords and data (`enum`, `const`, `default`) are not
/// schemas.
///
/// Under [`InputFormat::OpenApi`], `document` is an `OpenAPI` 3.x document and each
/// `components/schemas` entry is linted, at its location in that document, in the draft its
/// `OpenAPI` version reads it in (draft 4 for 3.0, Draft 2020-12 or the document's
/// `jsonSchemaDialect` for 3.1 and 3.2); the `OpenAPI` Schema Object's own fields (`nullable`,
/// `example`, `discriminator`...) are keywords there. Each component is an entry point, so
/// `unreachable-definition` does not run, and a document whose `openapi` version is not 3.0, 3.1
/// or 3.2 has no findings. Other settings do not apply.
#[must_use]
pub fn lint(document: &Value, settings: &JsonSchemaSettings) -> Vec<LintFinding> {
    let mut findings: Vec<LintFinding> = Vec::new();
    if settings.input_format == InputFormat::OpenApi {
        lint_openapi(document, settings, &mut findings);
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
            &[],
        );
        lint_nodes(&nodes, &mut findings);
        if let Value::Object(root) = document
            && known
        {
            unreachable_definitions(document, root, dialect, known, settings, &mut findings);
        }
    }
    findings.sort_by(|a: &LintFinding, b: &LintFinding| {
        a.location
            .segments()
            .cmp(b.location.segments())
            .then(a.rule.cmp(&b.rule))
    });
    findings
}

/// The rules that look at one schema object, for each of `nodes`.
fn lint_nodes(nodes: &[SchemaNode<'_>], findings: &mut Vec<LintFinding>) {
    let targets: Vec<JsonPointer> = references_of(nodes)
        .iter()
        .filter_map(|reference: &String| fragment_pointer(reference))
        .collect();
    for node in nodes {
        lint_node(node, &targets, findings);
    }
}

/// [`lint`] of an `OpenAPI` document: each `components/schemas` entry, in the draft and with the
/// `OpenAPI` keywords of the document's version. A reference into the document
/// (`#/components/schemas/Pet`) is a JSON Pointer into it as written, as [`lint`]'s are.
fn lint_openapi(document: &Value, settings: &JsonSchemaSettings, findings: &mut Vec<LintFinding>) {
    let Some((keywords, schema_uri)) = document.as_object().and_then(schema_object_dialect) else {
        return;
    };
    let Some(Value::Object(schemas)) = document.pointer("/components/schemas") else {
        return;
    };
    let (dialect, known): (Dialect, bool) = root_dialect(Some(&schema_uri), settings);
    let container: JsonPointer = JsonPointer::root().push("components").push("schemas");
    let mut nodes: Vec<SchemaNode<'_>> = Vec::new();
    for (name, schema) in schemas {
        nodes.extend(schema_nodes(
            schema,
            container.push(name),
            dialect,
            known,
            keywords,
            settings,
            &[],
        ));
    }
    lint_nodes(&nodes, findings);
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
}

/// Every schema object in the schema at `at` (`start`, read in `dialect`), the schema first,
/// then depth first in key order. Only the positions the draft gives subschemas are walked, and
/// at the start object, not the keys in `skip`. An embedded resource with its own `$schema`
/// switches the dialect. Iterative.
fn schema_nodes<'a>(
    start: &'a Value,
    at: JsonPointer,
    dialect: Dialect,
    known: bool,
    openapi: OpenApiKeywords,
    settings: &JsonSchemaSettings,
    skip: &[&str],
) -> Vec<SchemaNode<'a>> {
    let mut nodes: Vec<SchemaNode<'a>> = Vec::new();
    let mut stack: Vec<(JsonPointer, &'a Value, Dialect, bool, bool)> =
        vec![(at, start, dialect, known, true)];
    while let Some((at, value, parent, parent_known, is_start)) = stack.pop() {
        let Value::Object(map) = value else {
            continue;
        };
        let (dialect, known): (Dialect, bool) = if at.is_empty() {
            (parent, parent_known)
        } else {
            embedded(map, parent, parent_known, settings)
        };
        let mut children: Vec<(JsonPointer, &'a Value)> = Vec::new();
        for (key, child) in map {
            if is_start && skip.contains(&key.as_str()) {
                continue;
            }
            let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
                continue;
            };
            let keyword_at: JsonPointer = at.push(key);
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    for (index, item) in items.iter().enumerate() {
                        children.push((keyword_at.push(&index.to_string()), item));
                    }
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    for (name, entry) in entries {
                        children.push((keyword_at.push(name), entry));
                    }
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    children.push((keyword_at, child));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
        // Reversed so the stack visits subschemas in key order.
        stack.extend(
            children
                .into_iter()
                .rev()
                .map(|(at, child)| (at, child, dialect, known, false)),
        );
        nodes.push(SchemaNode {
            at,
            map,
            dialect,
            known,
            openapi,
        });
    }
    nodes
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
fn lint_node(node: &SchemaNode<'_>, targets: &[JsonPointer], findings: &mut Vec<LintFinding>) {
    // Drafts 0 to 3 have no `allOf`, `anyOf`, `oneOf` or `const`, though drafts 0 to 2 are read
    // with draft 4's keyword table.
    let defined = |key: &str| {
        judges_keywords(node.dialect.spec_version) && node.dialect.keyword(key).is_some()
    };
    if node.known {
        keyword_findings(node, targets, findings);
        if let Some(Value::Array(_)) = node.map.get("items")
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
    inapplicable_keywords(node, findings);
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
            if ANNOTATIONS.contains(&key.as_str())
                || targets
                    .iter()
                    .any(|target: &JsonPointer| target.segments().take(at.len()).eq(at.segments()))
            {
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

/// `required-undeclared` for `node`.
fn required_undeclared(node: &SchemaNode<'_>, findings: &mut Vec<LintFinding>) {
    let (Some(Value::Array(required)), Some(Value::Bool(false))) = (
        node.map.get("required"),
        node.map.get("additionalProperties"),
    ) else {
        return;
    };
    let properties: Option<&Map<String, Value>> =
        node.map.get("properties").and_then(Value::as_object);
    let patterns: Option<&Map<String, Value>> = node
        .map
        .get("patternProperties")
        .and_then(Value::as_object)
        .filter(|_| node.dialect.keyword("patternProperties").is_some());
    for (index, name) in required.iter().enumerate() {
        let Some(name) = name.as_str() else {
            continue;
        };
        if properties.is_some_and(|p| p.contains_key(name)) {
            continue;
        }
        // A pattern that does not compile, or that the matcher cannot decide, may allow it.
        if patterns.is_some_and(|patterns| {
            patterns.keys().any(|pattern: &String| {
                ecma_regex::compile(pattern)
                    .ok()
                    .and_then(|regex| regex.is_match(name))
                    .is_none_or(|matched: bool| matched)
            })
        }) {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::RequiredUndeclared,
            location: node.at.push("required").push(&index.to_string()),
            message: format!(
                "\"{name}\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid"
            ),
        });
    }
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

/// `inapplicable-keyword` for `node`: only when its `type` is a valid type name or a non-empty
/// array of them.
fn inapplicable_keywords(node: &SchemaNode<'_>, findings: &mut Vec<LintFinding>) {
    const TYPES: [&str; 7] = [
        "array", "boolean", "integer", "null", "number", "object", "string",
    ];
    let Some(type_value) = node.map.get("type") else {
        return;
    };
    let types: Vec<&str> = match type_value {
        Value::String(name) => vec![name.as_str()],
        Value::Array(names) if !names.is_empty() => {
            let Some(names) = names
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<&str>>>()
            else {
                return;
            };
            names
        }
        _ => return,
    };
    if !types.iter().all(|t| TYPES.contains(t)) {
        return;
    }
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
                "\"{key}\" applies only to {target}s, but \"type\": {type_value} excludes them, so it never applies"
            ),
        });
    }
}

/// The root keywords that make no assertion of their own: a root holding only these (and
/// unknown keys) is a container of definitions for other documents, so none of its definitions
/// is unreachable.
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

/// `unreachable-definition`: each root definition that no reference reachable from the root
/// schema reaches. A reference reaches a definition when its fragment is a JSON Pointer through
/// it (`#/$defs/a`, `#/$defs/a/properties/b`, whatever the part before `#`, so a reference to
/// another document never hides a finding it should not, only the reverse). A definition that
/// holds an id or an anchor may be reached by name, from this document or another, and counts
/// as reached.
fn unreachable_definitions(
    document: &Value,
    root: &Map<String, Value>,
    dialect: Dialect,
    known: bool,
    settings: &JsonSchemaSettings,
    findings: &mut Vec<LintFinding>,
) {
    let containers: Vec<(&str, &Map<String, Value>)> = DEFINITION_KEYS
        .into_iter()
        .filter(|key| dialect.keyword(key).is_some())
        .filter_map(|key| root.get(key).and_then(Value::as_object).map(|m| (key, m)))
        .filter(|(_, definitions)| !definitions.is_empty())
        .collect();
    let asserts: bool = root
        .keys()
        .any(|key| dialect.keyword(key).is_some() && !NON_ASSERTING.contains(&key.as_str()));
    if containers.is_empty() || !asserts {
        return;
    }
    let mut reached: BTreeSet<(&str, &str)> = BTreeSet::new();
    // The root without its definitions, then each definition reached, once.
    let mut to_walk: Vec<(JsonPointer, &Value)> = Vec::new();
    let root_nodes: Vec<SchemaNode<'_>> = schema_nodes(
        document,
        JsonPointer::root(),
        dialect,
        known,
        OpenApiKeywords::None,
        settings,
        &DEFINITION_KEYS,
    );
    for (key, definitions) in &containers {
        for (name, definition) in *definitions {
            let at: JsonPointer = JsonPointer::root().push(key).push(name);
            let named: bool = schema_nodes(
                definition,
                at.clone(),
                dialect,
                known,
                OpenApiKeywords::None,
                settings,
                &[],
            )
            .iter()
            .any(|node: &SchemaNode<'_>| {
                [
                    node.dialect.id_keyword(),
                    "$anchor",
                    "$dynamicAnchor",
                    "$recursiveAnchor",
                ]
                .iter()
                .any(|k| node.map.contains_key(*k))
            });
            if named && reached.insert((key, name.as_str())) {
                to_walk.push((at, definition));
            }
        }
    }
    let mut references: Vec<String> = references_of(&root_nodes);
    loop {
        for reference in references.drain(..) {
            let Some(target) = definition_of(&reference) else {
                continue;
            };
            for (key, definitions) in &containers {
                if *key != target.0 {
                    continue;
                }
                if let Some((name, definition)) = definitions.get_key_value(&target.1)
                    && reached.insert((key, name.as_str()))
                {
                    to_walk.push((JsonPointer::root().push(key).push(name), definition));
                }
            }
        }
        let Some((at, definition)) = to_walk.pop() else {
            break;
        };
        references = references_of(&schema_nodes(
            definition,
            at,
            dialect,
            known,
            OpenApiKeywords::None,
            settings,
            &[],
        ));
    }
    for (key, definitions) in &containers {
        for name in definitions.keys() {
            if !reached.contains(&(*key, name.as_str())) {
                findings.push(LintFinding {
                    rule: LintRule::UnreachableDefinition,
                    location: JsonPointer::root().push(key).push(name),
                    message:
                        "no \"$ref\" from the root schema reaches this definition, so it is unused"
                            .to_string(),
                });
            }
        }
    }
}

/// The references the schema objects in `nodes` make: `$ref`, and `$dynamicRef` and
/// `$recursiveRef` where their dialect defines them.
fn references_of(nodes: &[SchemaNode<'_>]) -> Vec<String> {
    let mut references: Vec<String> = Vec::new();
    for node in nodes {
        for key in ["$ref", "$dynamicRef", "$recursiveRef"] {
            if let Some(reference) = node.map.get(key).and_then(Value::as_str)
                && (key == "$ref" || node.dialect.keyword(key).is_some())
            {
                references.push(reference.to_string());
            }
        }
    }
    references
}

/// The JSON Pointer a reference's fragment holds, whatever the URI before `#`.
fn fragment_pointer(reference: &str) -> Option<JsonPointer> {
    let (_, fragment) = reference.split_once('#')?;
    JsonPointer::try_from(fragment_to_pointer(fragment)?.as_ref()).ok()
}

/// The definition a reference's fragment points through: its container key and its name.
fn definition_of(reference: &str) -> Option<(&'static str, String)> {
    let pointer: JsonPointer = fragment_pointer(reference)?;
    let mut segments = pointer.segments();
    let key: &str = segments.next()?;
    let container: &'static str = DEFINITION_KEYS.into_iter().find(|k| *k == key)?;
    Some((container, segments.next()?.to_string()))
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

    use super::{LintFinding, LintRule, Severity, lint};
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{InputFormat, JsonSchemaSettings, SpecVersion};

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
        lint(schema, settings)
            .into_iter()
            .map(|f: LintFinding| (f.location.as_str().to_string(), f.rule.id()))
            .collect()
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
                lint(schema, &JsonSchemaSettings::default())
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
    fn an_openapi_document_of_an_unsupported_version_has_no_findings() {
        let document = json!({
            "openapi": "2.0",
            "components": {"schemas": {"Pet": {"minLenght": 1}}}
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found_with(&document, &openapi());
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
                lint(
                    &json!({"$schema": uri, "items": [{}, {}]}),
                    &JsonSchemaSettings::default(),
                )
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
        let actual: Vec<String> = lint(&schema, &JsonSchemaSettings::default())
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
        ];
        let actual: Vec<(&str, Severity)> = LintRule::ALL
            .iter()
            .map(|rule: &LintRule| (rule.id(), rule.severity()))
            .collect();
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
