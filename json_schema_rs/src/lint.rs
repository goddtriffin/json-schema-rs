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
//! | `JSRS02009` | `ignored-ref-sibling` | warning | `{"$ref": "#/definitions/a", "minLength": 1}` (draft 7) | Drafts 0 to 7 ignore the keywords beside a `$ref`, and `OpenAPI` 3.0 a `nullable`. |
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

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::str::FromStr;

use serde_json::{Map, Value};

use crate::diagnostics::{self, Diagnostic, HasDiagnostic};
use crate::json_pointer::JsonPointer;
use crate::json_schema::dialect::{Dialect, RefSiblings, SubschemaPosition};
use crate::json_schema::json_schema::opens_embedded_resource;
use crate::json_schema::registry::{Uri, parse_uri, resolve_ref, resolve_uri};
use crate::json_schema::{
    DEFAULT_BASE_URI, InputFormat, JsonSchemaSettings, NullableRef, OpenApiError, OpenApiKeywords,
    SchemaObjects, SpecVersion, enum_allows_null, schema_objects,
};
use crate::number::json_equal;
use crate::shown::shown_key;
use crate::validator::ecma_regex::{self, EcmaRegex};

/// A lint rule. Each has a stable id and a fixed [`Severity`](diagnostics::Severity), both in its [`LintRule::diagnostic`];
/// the module docs list them with an example each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum LintRule {
    /// A key that no draft from 4 to 2020-12 defines as a keyword, nor for a schema of drafts 0 to
    /// 2 any draft, within one edit (two for keys longer than seven characters) of a keyword of
    /// the schema's draft: a likely typo. Any other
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
    /// A keyword beside a `$ref` whose siblings are ignored: drafts 0 to 7, unless
    /// [`JsonSchemaSettings::ref_siblings`] evaluates them. Annotations, identifiers, definitions,
    /// a keyword a reference points into and one that only restates the target's are not reported.
    /// In `OpenAPI` 3.0, `nullable: true` beside a `$ref` whose target, in the same document, surely
    /// rejects `null` is reported too, unless [`JsonSchemaSettings::openapi_nullable_ref`] applies it.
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
/// keywords of its own, or draft 3 with
/// [`JsonSchemaSettings::lenient_draft3_keywords`]), the rules that depend on it (`unknown-keyword`,
/// `other-draft-keyword`, `items-array`, `ignored-ref-sibling`, `required-unevaluated` and
/// `unreachable-definition`) do not run. Only the schema positions the draft defines are walked:
/// values of unknown keywords and data (`enum`, `const`, `default`) are not schemas. Where a
/// `$ref`'s siblings are ignored ([`JsonSchemaSettings::ref_siblings`]), the rules about what
/// those siblings mean do not run on them: `ignored-ref-sibling` reports them.
///
/// Under [`InputFormat::OpenApi`], `document` is an `OpenAPI` 3.x document. Its
/// `components/schemas` entries and the schemas of its operations (under `paths`, callbacks
/// included, and `webhooks`; the ones
/// [`OperationSchemas::Included`](crate::OperationSchemas::Included) reads and those that are only
/// a `$ref`, whatever [`JsonSchemaSettings::openapi_operation_schemas`] says) are linted, each
/// once, at its location in that document, in the draft its `OpenAPI` version reads it in (draft
/// 4 for 3.0, Draft 2020-12 or the document's `jsonSchemaDialect` for 3.1 and 3.2); the `OpenAPI`
/// Schema Object's own fields (`nullable`, `example`, `discriminator`...) are keywords there. Each
/// is an entry point, so `unreachable-definition` does not run. In 3.0, `ignored-ref-sibling`
/// reports `nullable: true` beside a `$ref` to a schema of `document` that surely rejects `null`,
/// unless [`JsonSchemaSettings::openapi_nullable_ref`] applies it. Other settings do not apply.
///
/// Only `document` is read: the documents its `$ref`s name are neither loaded nor linted, so
/// lint each of them, too.
///
/// A [`Value`] cannot show a key its text repeated in one object: read text with
/// [`schema_value_from_str`](crate::schema_value_from_str), which refuses one.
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
            &Resource::document(document, DEFAULT_BASE_URI),
            settings,
        );
        let schemas: Schemas<'_> = Schemas::new(document, nodes);
        lint_nodes(&schemas, &mut findings);
        if known {
            unreachable_definitions(&schemas, &mut findings);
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

/// A schema resource: the document, or a schema in it that opens an embedded resource.
struct Resource<'a> {
    /// The value its JSON Pointers start at.
    start: &'a Value,
    /// Its absolute URI; `None` when its id is not a URI reference.
    uri: Option<Uri>,
}

impl<'a> Resource<'a> {
    /// The whole `document`, whose URI is `uri` unless its root's id gives another.
    fn document(document: &'a Value, uri: &str) -> Rc<Resource<'a>> {
        Rc::new(Resource {
            start: document,
            uri: parse_uri(uri).ok(),
        })
    }
}

/// The schema objects of a document.
struct Schemas<'a> {
    document: &'a Value,
    nodes: Vec<SchemaNode<'a>>,
    /// Index in `nodes` by the object's address.
    by_map: HashMap<*const Map<String, Value>, usize>,
    /// Index in `nodes` of the first schema object of the document's own resource: the document
    /// itself, unless that is an `OpenAPI` one.
    of_document: Option<usize>,
}

impl<'a> Schemas<'a> {
    fn new(document: &'a Value, nodes: Vec<SchemaNode<'a>>) -> Schemas<'a> {
        Schemas {
            document,
            by_map: nodes
                .iter()
                .enumerate()
                .map(|(index, node)| (std::ptr::from_ref(node.map), index))
                .collect(),
            of_document: nodes
                .iter()
                .position(|node: &SchemaNode<'a>| std::ptr::eq(node.resource.start, document)),
            nodes,
        }
    }

    /// The schema object `value` is, if it is one.
    fn node(&self, value: &Value) -> Option<&SchemaNode<'a>> {
        let map: &Map<String, Value> = value.as_object()?;
        let index: usize = *self.by_map.get(&std::ptr::from_ref(map))?;
        self.nodes.get(index)
    }

    /// A schema object whose draft and resource apply at `start`, a resource's start, and below it
    /// down to the next schema object.
    fn node_of_resource(&self, start: &Value) -> Option<&SchemaNode<'a>> {
        if std::ptr::eq(start, self.document) {
            self.nodes.get(self.of_document?)
        } else {
            self.node(start)
        }
    }

    /// The JSON Pointer the fragment of `reference` holds, written as the draft of the resource at
    /// `start`, which it points into, writes one. `None` without a `#` too.
    fn fragment_pointer(&self, start: &Value, reference: &str) -> Option<JsonPointer> {
        let (_, fragment) = reference.split_once('#')?;
        self.node_of_resource(start)
            .map_or_else(Dialect::default, |node: &SchemaNode<'a>| node.dialect)
            .fragment_pointer(fragment)
    }
}

/// What the rules read of the document around a schema object.
struct Surroundings<'a> {
    schemas: &'a Schemas<'a>,
    /// The values a reference points at or into, by address.
    pointed_into: HashSet<*const Value>,
    /// Whether a schema below the document's root holds an id, so a reference may resolve
    /// against another base than the document's.
    embeds_resources: bool,
    /// What each absolute URI names in the document: a resource's start, or with a fragment an
    /// anchor's schema. `None` for a URI that two schemas claim.
    named: HashMap<String, Option<&'a Value>>,
    /// [`Surroundings::end_of_ref`] of each schema object it went through, by address.
    ends: HashMap<*const Map<String, Value>, RefEnd<'a>>,
    /// What [`Surroundings::rejects_null`] went through.
    null_gates: Vec<NullGate>,
    /// Index in `null_gates` by the schema object's address.
    null_gate_of: HashMap<*const Map<String, Value>, usize>,
    patterns: Patterns<'a>,
}

/// Where a `$ref` leads.
#[derive(Clone, Copy)]
enum RefEnd<'a> {
    Schema(&'a Value),
    /// To another document, to nothing, or round in a circle.
    Nowhere,
    Unsure,
}

/// What [`Surroundings::rejects_null`] still has to look at.
enum NullStep<'a> {
    /// A schema, and the nearest known schema object it is in or was named from.
    Schema(&'a Value, &'a SchemaNode<'a>),
    /// The branches of an `anyOf` or `oneOf`, which rejects `null` when each of them does.
    Branches(&'a [Value], &'a SchemaNode<'a>),
}

/// A schema object or list of branches [`Surroundings::rejects_null`] went through.
struct NullGate {
    /// How many more parts must surely reject `null` before this does: at first one for a schema
    /// object, every branch for a list of branches.
    waits_for: usize,
    /// The gates this is a part of, as indexes.
    part_of: Vec<usize>,
}

impl<'a> Surroundings<'a> {
    fn new(schemas: &'a Schemas<'a>) -> Surroundings<'a> {
        let mut walk: Walk<'a> = Walk::new(schemas, HashMap::new());
        walk.to_read.extend(
            schemas
                .nodes
                .iter()
                .map(|node: &SchemaNode<'a>| (node.map, node)),
        );
        walk.run();
        Surroundings {
            schemas,
            pointed_into: walk.passed,
            embeds_resources: schemas.nodes.iter().any(|node: &SchemaNode<'_>| {
                !node.at.is_empty() && node.map.contains_key(node.dialect.id_keyword())
            }),
            named: named_schemas(schemas),
            ends: HashMap::new(),
            null_gates: Vec::new(),
            null_gate_of: HashMap::new(),
            patterns: Patterns(HashMap::new()),
        }
    }

    /// Whether a reference points at `value` or into it.
    fn is_pointed_into(&self, value: &Value) -> bool {
        self.pointed_into.contains(&std::ptr::from_ref(value))
    }

    /// What the `$ref` of `map` names, when that is sure: a JSON Pointer into the document, which
    /// embeds no resource it might be relative to.
    fn ref_target(&self, map: &Map<String, Value>) -> Option<&'a Value> {
        let reference: &str = map.get("$ref")?.as_str()?;
        if self.embeds_resources || !reference.starts_with('#') {
            return None;
        }
        let document: &'a Value = self.schemas.document;
        let pointer: JsonPointer = self.schemas.fragment_pointer(document, reference)?;
        document.pointer(pointer.as_str())
    }

    /// What `reference`, written in `resource`, names, and the nearest schema object on the way to
    /// it, itself included, whose draft and resource apply there. That depends only on where the
    /// value is, never on which schema refers to it.
    fn resolve(
        &self,
        reference: &str,
        resource: &Resource<'a>,
    ) -> (RefEnd<'a>, Option<&'a SchemaNode<'a>>) {
        let found = |start: &'a Value, pointer: &JsonPointer| {
            let mut value: &'a Value = start;
            let mut near: Option<&'a SchemaNode<'a>> = self.schemas.node_of_resource(start);
            for segment in pointer.segments() {
                let Some(child) = child_at(value, segment) else {
                    return (RefEnd::Nowhere, None);
                };
                value = child;
                near = self.schemas.node(value).or(near);
            }
            (RefEnd::Schema(value), near)
        };
        if reference.starts_with('#')
            && let Some(pointer) = self.schemas.fragment_pointer(resource.start, reference)
        {
            return found(resource.start, &pointer);
        }
        let Some(base) = &resource.uri else {
            return (RefEnd::Unsure, None);
        };
        let Ok(uri) = resolve_ref(base, reference, true) else {
            return (RefEnd::Nowhere, None);
        };
        let document: &str = without_fragment(uri.as_str());
        // The draft of what the URI names says how the fragment is written. It is read as written,
        // as resolving decodes the `.` of a name.
        let start: &'a Value = self
            .named
            .get(document)
            .copied()
            .flatten()
            .unwrap_or(&Value::Null);
        let pointer: Option<JsonPointer> = self.schemas.fragment_pointer(start, reference);
        let name: &str = if pointer.is_some() {
            document
        } else {
            uri.as_str()
        };
        match self.named.get(name) {
            None => (RefEnd::Nowhere, None),
            Some(None) => (RefEnd::Unsure, None),
            Some(Some(value)) => found(value, &pointer.unwrap_or_else(JsonPointer::root)),
        }
    }

    /// The schema the `$ref` of `node`, which makes its siblings ignored, ends at: while that
    /// schema is itself such a `$ref`, what it names. Iterative; each `$ref` is followed once.
    fn end_of_ref(&mut self, node: &'a SchemaNode<'a>) -> RefEnd<'a> {
        let mut passed: Vec<*const Map<String, Value>> = Vec::new();
        let mut map: &'a Map<String, Value> = node.map;
        let mut context: &'a SchemaNode<'a> = node;
        let end: RefEnd<'a> = loop {
            if let Some(end) = self.ends.get(&std::ptr::from_ref(map)) {
                break *end;
            }
            let Some(reference) = map.get("$ref").and_then(Value::as_str) else {
                break RefEnd::Nowhere;
            };
            // Until the end is known, so a circle ends here.
            self.ends.insert(map, RefEnd::Nowhere);
            passed.push(map);
            let (end, near) = self.resolve(reference, &context.resource);
            let RefEnd::Schema(Value::Object(target)) = end else {
                break end;
            };
            if !target.get("$ref").is_some_and(Value::is_string) {
                break end;
            }
            let Some(near) = near else {
                break RefEnd::Unsure;
            };
            context = near;
            if context.dialect.ref_siblings != RefSiblings::Ignored {
                // Both its own keywords and those behind its `$ref` apply.
                break RefEnd::Unsure;
            }
            map = target;
        };
        for map in passed {
            self.ends.insert(map, end);
        }
        end
    }

    /// Whether `schema`, which `named_from` leads to in an `OpenAPI` 3.0 document, surely rejects
    /// `null`: by its `type` or `enum`, or by an `allOf` branch or every `anyOf` or `oneOf` branch
    /// that does. Each may be behind `$ref`s. `false` when unsure: another keyword may reject
    /// `null`, too.
    ///
    /// Schemas may lead back to themselves, so this is the least fixed point: a gate rejects only
    /// once enough of its parts do, whatever the order they are read in. Everything `schema` leads
    /// to is read before answering, so a gate from an earlier call has its final answer.
    /// Iterative; each schema object is read once.
    fn rejects_null(&mut self, schema: &'a Value, named_from: &'a SchemaNode<'a>) -> bool {
        // Each with the gate it is a part of.
        let mut to_read: Vec<(NullStep<'a>, Option<usize>)> =
            vec![(NullStep::Schema(schema, named_from), None)];
        while let Some((step, whole)) = to_read.pop() {
            let gate: usize = match step {
                NullStep::Branches(branches, node) => {
                    let gate: usize = self.new_null_gate(branches.len());
                    to_read.extend(
                        branches
                            .iter()
                            .map(|branch: &'a Value| (NullStep::Schema(branch, node), Some(gate))),
                    );
                    gate
                }
                NullStep::Schema(value @ Value::Object(map), near) => {
                    let address: *const Map<String, Value> = std::ptr::from_ref(map);
                    if let Some(known) = self.null_gate_of.get(&address) {
                        *known
                    } else {
                        let rejects: bool =
                            !map.contains_key("$ref") && type_or_enum_rejects_null(map);
                        let gate: usize = self.new_null_gate(usize::from(!rejects));
                        self.null_gate_of.insert(address, gate);
                        if !rejects {
                            let node: &'a SchemaNode<'a> = self.schemas.node(value).unwrap_or(near);
                            let parts: Vec<NullStep<'a>> = self.null_steps(map, node);
                            to_read.extend(parts.into_iter().map(|part| (part, Some(gate))));
                        }
                        gate
                    }
                }
                NullStep::Schema(..) => continue,
            };
            if let Some(whole) = whole {
                if self.null_gates[gate].waits_for == 0 {
                    self.null_part_rejects(whole);
                } else {
                    self.null_gates[gate].part_of.push(whole);
                }
            }
        }
        schema
            .as_object()
            .and_then(|map| self.null_gate_of.get(&std::ptr::from_ref(map)))
            .is_some_and(|gate: &usize| self.null_gates[*gate].waits_for == 0)
    }

    /// Adds a gate that waits for `waits_for` parts, and returns its index.
    fn new_null_gate(&mut self, waits_for: usize) -> usize {
        self.null_gates.push(NullGate {
            waits_for,
            part_of: Vec::new(),
        });
        self.null_gates.len() - 1
    }

    /// Counts one more part of `gate` that rejects `null`. When that makes the gate reject it, so
    /// does this for the gates it is a part of.
    fn null_part_rejects(&mut self, gate: usize) {
        let mut wholes: Vec<usize> = vec![gate];
        while let Some(whole) = wholes.pop() {
            let whole: &mut NullGate = &mut self.null_gates[whole];
            if whole.waits_for > 0 {
                whole.waits_for -= 1;
                if whole.waits_for == 0 {
                    wholes.append(&mut whole.part_of);
                }
            }
        }
    }

    /// The parts of the schema object `map` that each reject `null` for the whole of it: what its
    /// `$ref`, which makes the rest ignored, ends at, or its `allOf` branches, `anyOf` and `oneOf`.
    /// `node` is `map`'s own, or the nearest known one.
    fn null_steps(
        &mut self,
        map: &'a Map<String, Value>,
        node: &'a SchemaNode<'a>,
    ) -> Vec<NullStep<'a>> {
        if map.contains_key("$ref") {
            if !std::ptr::eq(map, node.map) || !node.ignores_ref_siblings() {
                return Vec::new();
            }
            return match self.end_of_ref(node) {
                RefEnd::Schema(end) => vec![NullStep::Schema(end, node)],
                RefEnd::Nowhere | RefEnd::Unsure => Vec::new(),
            };
        }
        let list = |key: &str| {
            map.get(key)
                .and_then(Value::as_array)
                .filter(|branches: &&'a Vec<Value>| !branches.is_empty())
        };
        let mut steps: Vec<NullStep<'a>> = Vec::new();
        for branch in list("allOf").into_iter().flatten() {
            steps.push(NullStep::Schema(branch, node));
        }
        for branches in ["anyOf", "oneOf"].into_iter().filter_map(list) {
            steps.push(NullStep::Branches(branches, node));
        }
        steps
    }
}

/// Whether the `type` or `enum` of the `OpenAPI` 3.0 schema object `map` surely rejects `null`:
/// `nullable: true` adds it to a `type` beside it, never to an `enum`.
fn type_or_enum_rejects_null(map: &Map<String, Value>) -> bool {
    let excludes_null = |name: &Value| {
        matches!(
            name.as_str(),
            Some("array" | "boolean" | "integer" | "number" | "object" | "string")
        )
    };
    let nullable: bool = map.get("nullable") == Some(&Value::Bool(true));
    let type_rejects: bool = match map.get("type") {
        Some(Value::Array(names)) => !names.is_empty() && names.iter().all(excludes_null),
        Some(name) => excludes_null(name),
        None => false,
    };
    (type_rejects && !nullable) || !enum_allows_null(map)
}

/// [`Surroundings::named`] of `schemas`: the resources by URI, and the anchors (`$anchor` and
/// `$dynamicAnchor`, or an id with a fragment in drafts 4 to 7) in them.
fn named_schemas<'a>(schemas: &'a Schemas<'a>) -> HashMap<String, Option<&'a Value>> {
    let mut named: HashMap<String, Option<&'a Value>> = HashMap::new();
    let mut name = |uri: &str, value: &'a Value| {
        named
            .entry(uri.to_string())
            .and_modify(|claimed: &mut Option<&'a Value>| {
                *claimed = claimed.filter(|first: &&'a Value| std::ptr::eq(*first, value));
            })
            .or_insert(Some(value));
    };
    let mut document_is_named: bool = false;
    for node in &schemas.nodes {
        let Some(uri) = &node.resource.uri else {
            continue;
        };
        if std::ptr::eq(node.resource.start, node.value) {
            name(without_fragment(uri.as_str()), node.value);
        } else if std::ptr::eq(node.resource.start, schemas.document) && !document_is_named {
            // An `OpenAPI` document is no schema object itself.
            document_is_named = true;
            name(without_fragment(uri.as_str()), schemas.document);
        }
        if node.ignores_ref_siblings() {
            continue;
        }
        let text = |key: &str| node.map.get(key).and_then(Value::as_str);
        let anchors: [Option<&str>; 2] = if node.dialect.keyword("$anchor").is_some() {
            let dynamic: Option<&str> =
                text("$dynamicAnchor").filter(|_| node.dialect.keyword("$dynamicAnchor").is_some());
            [text("$anchor"), dynamic]
        } else {
            let fragment: Option<&str> = text(node.dialect.id_keyword())
                .and_then(|id: &str| id.split_once('#'))
                .map(|(_, fragment)| fragment)
                .filter(|fragment: &&str| !fragment.is_empty() && !fragment.starts_with('/'));
            [fragment, None]
        };
        for anchor in anchors.into_iter().flatten() {
            if let Ok(uri) = resolve_uri(uri, &format!("#{anchor}")) {
                name(uri.as_str(), node.value);
            }
        }
    }
    named
}

/// The rules that look at one schema object and what is around it, for each of `schemas`.
fn lint_nodes(schemas: &Schemas<'_>, findings: &mut Vec<LintFinding>) {
    let mut surroundings: Surroundings<'_> = Surroundings::new(schemas);
    for node in &schemas.nodes {
        lint_node(node, &mut surroundings, findings);
    }
    required_unevaluated(&mut surroundings, findings);
}

/// [`lint`] of an `OpenAPI` document: each `components/schemas` entry and each schema of an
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
    let resource: Rc<Resource<'_>> = Resource::document(
        document,
        settings
            .openapi_document_uri
            .as_deref()
            .unwrap_or(DEFAULT_BASE_URI),
    );
    let mut nodes: Vec<SchemaNode<'_>> = Vec::new();
    for at in locations {
        if let Some(schema) = document.pointer(at.as_str()) {
            nodes.extend(schema_nodes(
                schema, at, dialect, known, keywords, &resource, settings,
            ));
        }
    }
    lint_nodes(&Schemas::new(document, nodes), findings);
    Ok(())
}

/// The root's dialect, from `settings` and the root's `$schema`, and whether its draft is known
/// well enough to judge keywords.
fn root_dialect(schema_uri: Option<&str>, settings: &JsonSchemaSettings) -> (Dialect, bool) {
    let fallback: SpecVersion = settings
        .default_spec_version
        .unwrap_or(SpecVersion::Draft202012);
    let (version, known): (SpecVersion, bool) = match (settings.forced_spec_version, schema_uri) {
        (Some(version), _) => (version, true),
        (None, Some(uri)) => {
            SpecVersion::from_schema_uri(uri).map_or((fallback, false), |v| (v, true))
        }
        (None, None) => (fallback, true),
    };
    let dialect: Dialect = settings
        .dialect_settings()
        .apply_overrides(Dialect::for_spec_version(version));
    (dialect, known && judges_keywords(dialect))
}

/// Whether the keyword rules judge a schema read in `dialect`: every draft, but not draft 3 with
/// [`JsonSchemaSettings::lenient_draft3_keywords`], whose keyword table no draft describes.
fn judges_keywords(dialect: Dialect) -> bool {
    !dialect.draft3_forms() || dialect.strict_draft3()
}

/// One schema object the walk reached.
struct SchemaNode<'a> {
    at: JsonPointer,
    value: &'a Value,
    /// `value`'s entries.
    map: &'a Map<String, Value>,
    dialect: Dialect,
    /// Whether the keyword rules judge this object (its draft is known).
    known: bool,
    /// The `OpenAPI` Schema Object fields that are keywords here.
    openapi: OpenApiKeywords,
    /// Whether `nullable: true` beside a `$ref` is ignored: in `OpenAPI` 3.0, unless
    /// [`JsonSchemaSettings::openapi_nullable_ref`] applies it.
    ignores_nullable_ref: bool,
    /// The schema resource it belongs to: the one it or its nearest ancestor opens, else the
    /// document.
    resource: Rc<Resource<'a>>,
    /// Whether it is an entry of the `properties` of a schema read with draft 3's forms.
    is_draft3_property: bool,
}

impl SchemaNode<'_> {
    /// Whether this object holds a `$ref` that makes its other keywords ignored.
    fn ignores_ref_siblings(&self) -> bool {
        self.dialect.ref_siblings == RefSiblings::Ignored
            && self.map.get("$ref").is_some_and(Value::is_string)
    }

    /// Whether the value of `key` is draft 3's boolean `required`, which drafts 0 to 2 lack.
    fn is_draft3_required(&self, key: &str) -> bool {
        key == "required"
            && self.dialect.draft3_forms()
            && !self.dialect.before_draft3()
            && self.map.get(key).is_some_and(Value::is_boolean)
    }

    /// Whether the value of `key` is draft 3's boolean `required` of a property, which the schema
    /// that holds `properties` reads, whatever this one's `type` and beside a `$ref` too. Nothing
    /// reads it elsewhere, `patternProperties` included.
    fn is_read_by_parent(&self, key: &str) -> bool {
        self.is_draft3_property && self.is_draft3_required(key)
    }
}

/// A value [`schema_nodes`] has still to visit: its location, the value, then its parent's dialect,
/// whether that is known, its parent's resource, and [`SchemaNode::is_draft3_property`].
type Pending<'a> = (
    JsonPointer,
    &'a Value,
    Dialect,
    bool,
    Rc<Resource<'a>>,
    bool,
);

/// Every schema object in the schema at `at` (`start`, read in `dialect`), the schema first,
/// then depth first in key order. Only the positions the draft gives subschemas are walked. An
/// embedded resource with its own `$schema` switches the dialect. `resource` is the one `start`
/// is in. Iterative.
fn schema_nodes<'a>(
    start: &'a Value,
    at: JsonPointer,
    dialect: Dialect,
    known: bool,
    openapi: OpenApiKeywords,
    resource: &Rc<Resource<'a>>,
    settings: &JsonSchemaSettings,
) -> Vec<SchemaNode<'a>> {
    let ignores_nullable_ref: bool =
        openapi == OpenApiKeywords::Oas30 && settings.openapi_nullable_ref == NullableRef::Ignored;
    let mut nodes: Vec<SchemaNode<'a>> = Vec::new();
    let mut stack: Vec<Pending<'a>> = vec![(at, start, dialect, known, Rc::clone(resource), false)];
    while let Some((at, value, parent, parent_known, parent_resource, is_draft3_property)) =
        stack.pop()
    {
        let Value::Object(map) = value else {
            continue;
        };
        let (dialect, known): (Dialect, bool) = if at.is_empty() {
            (parent, parent_known)
        } else {
            embedded(map, parent, parent_known, settings)
        };
        let id_of = |key: &str| map.get(key).and_then(Value::as_str);
        let resource: Rc<Resource<'a>> =
            if opens_embedded_resource(parent, map.contains_key("$ref"), id_of) {
                Rc::new(Resource {
                    start: value,
                    uri: parent_resource
                        .uri
                        .as_ref()
                        .zip(id_of(parent.id_keyword()))
                        .and_then(|(base, id)| resolve_uri(base, id).ok()),
                })
            } else {
                parent_resource
            };
        // Reversed so the stack visits subschemas in key order.
        stack.extend(
            subschemas(map, &at, dialect)
                .into_iter()
                .rev()
                .map(|(key, at, child)| {
                    let is_draft3_property: bool = key == "properties" && dialect.draft3_forms();
                    let resource: Rc<Resource<'a>> = Rc::clone(&resource);
                    (at, child, dialect, known, resource, is_draft3_property)
                }),
        );
        nodes.push(SchemaNode {
            at,
            value,
            map,
            dialect,
            known,
            openapi,
            ignores_nullable_ref,
            resource,
            is_draft3_property,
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
        let dialect: Dialect = settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(version));
        (dialect, judges_keywords(dialect))
    })
}

/// The rules that look at one schema object.
fn lint_node<'a>(
    node: &'a SchemaNode<'a>,
    surroundings: &mut Surroundings<'a>,
    findings: &mut Vec<LintFinding>,
) {
    if node.known {
        keyword_findings(node, surroundings, findings);
    }
    if node.ignores_ref_siblings() {
        ignored_ref_siblings(node, surroundings, findings);
        return;
    }
    // Draft 3 has no `allOf`, `anyOf` or `oneOf`, though it may be read with draft 4's keyword
    // table.
    let defined = |key: &str| judges_keywords(node.dialect) && node.dialect.keyword(key).is_some();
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
    required_undeclared(node, &mut surroundings.patterns, findings);
    dependent_required_undeclared(node, &mut surroundings.patterns, findings);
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
    surroundings: &Surroundings<'_>,
    findings: &mut Vec<LintFinding>,
) {
    for (key, value) in node.map {
        if node.dialect.keyword(key).is_some() || key.starts_with("x-") || node.openapi.allows(key)
        {
            continue;
        }
        let draft: &str = draft_name(node.dialect.spec_version);
        // A keyword only drafts 0 to 3 define is another draft's for drafts 0 to 2, an extension
        // for the later ones, but for the two that say which members an object must have: a
        // schema that still has one accepts objects its author means to refuse.
        let old: bool =
            node.dialect.before_draft3() || matches!(key.as_str(), "optional" | "requires");
        if Dialect::is_standard_keyword(key) || (old && Dialect::is_draft3_only_keyword(key)) {
            if ANNOTATIONS.contains(&key.as_str()) || surroundings.is_pointed_into(value) {
                continue;
            }
            let others: Vec<&str> = [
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
            .filter(|other| old || !other.draft3_forms())
            .filter(|other| other.keyword(key).is_some())
            .map(|other| draft_name(other.spec_version))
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
                location: node.at.push(key),
                message,
            });
        } else if let Some(near) = nearest_keyword(key, node.dialect) {
            let shown: Cow<'_, str> = shown_key(key);
            findings.push(LintFinding {
                rule: LintRule::UnknownKeyword,
                location: node.at.push(key),
                message: format!(
                    "\"{shown}\" is not a draft {draft} keyword, so it is ignored; did you mean \"{near}\"?"
                ),
            });
        }
    }
}

/// `ignored-ref-sibling` for `node`, whose `$ref` makes its siblings ignored: each other keyword
/// of its draft, and `OpenAPI` 3.0's `nullable: true` ([`SchemaNode::ignores_nullable_ref`]).
/// Not reported: what only annotates or identifies (tools read a `description` beside a `$ref`,
/// and a root names itself with `$schema` and `$id`), definitions, and a keyword a reference
/// points into, which all do their work whatever the validator ignores. Nor is a keyword that
/// only restates what the schema the `$ref` ends at says (`"type": "object"` beside a `$ref` to
/// an object), as nothing is lost, or one that might ([`RefEnd::Unsure`]). `nullable` is reported
/// only where that schema surely rejects `null` ([`Surroundings::rejects_null`]), so not where the
/// `$ref` ends nowhere in the document ([`RefEnd::Nowhere`]).
fn ignored_ref_siblings<'a>(
    node: &'a SchemaNode<'a>,
    surroundings: &mut Surroundings<'a>,
    findings: &mut Vec<LintFinding>,
) {
    if !node.known {
        return;
    }
    let end: RefEnd<'a> = surroundings.end_of_ref(node);
    for (key, value) in node.map {
        let is_nullable: bool =
            node.ignores_nullable_ref && key == "nullable" && *value == Value::Bool(true);
        let loses_nothing: bool = match end {
            RefEnd::Schema(schema) if is_nullable => !surroundings.rejects_null(schema, node),
            RefEnd::Schema(schema) => schema
                .get(key)
                .is_some_and(|stated: &Value| json_equal(stated, value)),
            // What the validator reads there, if anything, is not known here.
            RefEnd::Nowhere => is_nullable,
            RefEnd::Unsure => true,
        };
        if loses_nothing
            || key == "$ref"
            || (node.dialect.keyword(key).is_none() && !is_nullable)
            || node.is_read_by_parent(key)
            || NON_ASSERTING.contains(&key.as_str())
            || ANNOTATIONS.contains(&key.as_str())
            || surroundings.is_pointed_into(value)
        {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::IgnoredRefSibling,
            location: node.at.push(key),
            message: if is_nullable {
                IGNORED_NULLABLE_MESSAGE.to_string()
            } else if node.is_draft3_required(key) {
                UNREAD_DRAFT3_REQUIRED_MESSAGE.to_string()
            } else {
                format!(
                    "\"{key}\" beside \"$ref\" is ignored; to apply both, put the \"$ref\" in an \"{}\"",
                    node.dialect.all_of_keyword()
                )
            },
        });
    }
}

/// The message for draft 3's boolean `required` where no schema reads it
/// ([`SchemaNode::is_read_by_parent`]).
const UNREAD_DRAFT3_REQUIRED_MESSAGE: &str =
    "a boolean \"required\" is read only in an entry of \"properties\", so it never applies here";

/// The message for a `nullable` beside a `$ref`. Both ways it gives allow `null` whatever the
/// `$ref` names. `nullable` on that schema would not: it needs a `type` beside it, and leaves
/// `enum`, `allOf`, `anyOf` and `oneOf` as they are.
const IGNORED_NULLABLE_MESSAGE: &str = "\"nullable\" beside \"$ref\" is ignored; to allow null, put the \"$ref\" in an \"anyOf\" with {\"enum\": [null]}, or read the document with \"openapi_nullable_ref\" as \"AllowsNull\"";

/// What `dialect` writes in place of `key`, another draft's keyword, when it has one.
fn replacement(key: &str, dialect: Dialect) -> Option<&'static str> {
    if dialect.before_draft3() {
        let instead: Option<&'static str> = match key {
            "required" => Some(
                "\"optional\": true in the schema of each property that may be missing (the others are required)",
            ),
            "dependencies" | "dependentRequired" | "dependentSchemas" => {
                Some("\"requires\" in the property's schema")
            }
            "exclusiveMinimum" => Some("\"minimumCanEqual\": false beside \"minimum\""),
            "exclusiveMaximum" => Some("\"maximumCanEqual\": false beside \"maximum\""),
            "additionalItems" => Some(
                "\"additionalProperties\", which holds for the items after an array \"items\" too",
            ),
            "not" => Some("\"disallow\", which takes only type names"),
            _ => None,
        };
        if instead.is_some() {
            return instead;
        }
    }
    let defines = |name: &str| dialect.keyword(name).is_some();
    match key {
        "optional" if dialect.draft3_forms() => {
            return Some("\"required\": true in the schema of each property that must be there");
        }
        "optional" => {
            return Some(
                "\"required\" beside \"properties\", which lists the properties that must be there",
            );
        }
        "requires" if defines("dependentRequired") => {
            return Some(
                "\"dependentRequired\" (for a name) or \"dependentSchemas\" (for a schema) beside \"properties\"",
            );
        }
        "requires" => return Some("\"dependencies\" beside \"properties\""),
        _ => {}
    }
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
        "allOf" => "\"extends\"",
        "anyOf" => "an array \"type\" of schemas",
        "not" => "\"disallow\"",
        "multipleOf" => "\"divisibleBy\"",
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
        "allOf" | "anyOf" => "extends",
        "not" => "disallow",
        "multipleOf" => "divisibleBy",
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

/// The patterns the rules matched names with, each compiled once; `None` for one that does not
/// compile.
struct Patterns<'a>(HashMap<&'a str, Option<EcmaRegex>>);

impl<'a> Patterns<'a> {
    /// Whether `pattern` may match `name`. One that does not compile, or that the matcher cannot
    /// decide, may.
    fn may_match(&mut self, pattern: &'a str, name: &str) -> bool {
        self.0
            .entry(pattern)
            .or_insert_with(|| ecma_regex::compile(pattern).ok())
            .as_ref()
            .and_then(|regex: &EcmaRegex| regex.is_match(name))
            .unwrap_or(true)
    }
}

/// Whether `node` has `additionalProperties: false` and no `properties` or `patternProperties`
/// entry that may apply to `name`.
fn is_forbidden<'a>(node: &SchemaNode<'a>, name: &str, patterns: &mut Patterns<'a>) -> bool {
    let entries = |key: &str| -> Option<&'a Map<String, Value>> {
        node.map
            .get(key)
            .and_then(Value::as_object)
            .filter(|_| node.dialect.keyword(key).is_some())
    };
    node.map.get("additionalProperties") == Some(&Value::Bool(false))
        && !entries("properties").is_some_and(|properties| properties.contains_key(name))
        && !entries("patternProperties").is_some_and(|entries| {
            entries
                .keys()
                .any(|pattern: &String| patterns.may_match(pattern, name))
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
fn required_undeclared<'a>(
    node: &SchemaNode<'a>,
    patterns: &mut Patterns<'a>,
    findings: &mut Vec<LintFinding>,
) {
    if node.dialect.keyword("required").is_none() {
        return;
    }
    for (index, name) in names_in(node.map.get("required")) {
        if is_forbidden(node, name, patterns) {
            let shown: Cow<'_, str> = shown_key(name);
            findings.push(LintFinding {
                rule: LintRule::RequiredUndeclared,
                location: node.at.push("required").push(&index.to_string()),
                message: format!(
                    "\"{shown}\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid"
                ),
            });
        }
    }
}

/// `dependent-required-undeclared` for `node`: in `dependentRequired` and the arrays of
/// `dependencies`, an entry whose own property is forbidden (it never applies), else each
/// forbidden property the entry requires.
fn dependent_required_undeclared<'a>(
    node: &SchemaNode<'a>,
    patterns: &mut Patterns<'a>,
    findings: &mut Vec<LintFinding>,
) {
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
            let shown: Cow<'_, str> = shown_key(property);
            if is_forbidden(node, property, patterns) {
                findings.push(LintFinding {
                    rule: LintRule::DependentRequiredUndeclared,
                    location: at,
                    message: format!(
                        "\"additionalProperties\": false forbids \"{shown}\" (no \"properties\" or \"patternProperties\" entry allows it), so this \"{key}\" entry never applies"
                    ),
                });
                continue;
            }
            for (index, name) in required {
                if is_forbidden(node, name, patterns) {
                    let required: Cow<'_, str> = shown_key(name);
                    findings.push(LintFinding {
                        rule: LintRule::DependentRequiredUndeclared,
                        location: at.push(&index.to_string()),
                        message: format!(
                            "\"{shown}\" requires \"{required}\", but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object with \"{shown}\" is valid"
                        ),
                    });
                }
            }
        }
    }
}

/// `required-unevaluated` for each schema object: the `required` names beside
/// `unevaluatedProperties: false` that no keyword of it, or of a schema it applies to the same
/// object, can evaluate, whatever the object ([`in_place`]).
///
/// What the `$ref`s name is read in a second pass, in the sets [`asked_together`] makes.
fn required_unevaluated<'a>(surroundings: &mut Surroundings<'a>, findings: &mut Vec<LintFinding>) {
    let schemas: &'a Schemas<'a> = surroundings.schemas;
    // Each schema object with the names not evaluated so far.
    let mut open: Vec<(&'a SchemaNode<'a>, Vec<(usize, &'a str)>)> = Vec::new();
    // What the `$ref`s of each of `open` name.
    let mut references: Vec<Vec<&'a Map<String, Value>>> = Vec::new();
    for node in &schemas.nodes {
        if !node.known
            || node.ignores_ref_siblings()
            || node.dialect.keyword("unevaluatedProperties").is_none()
            || node.map.get("unevaluatedProperties") != Some(&Value::Bool(false))
        {
            continue;
        }
        let mut names: Vec<(usize, &'a str)> = names_in(node.map.get("required"));
        let asks: HashSet<&'a str> = names.iter().map(|(_, name)| *name).collect();
        let Some(own) = in_place(vec![node.map], asks, false, surroundings) else {
            continue;
        };
        own.retain_unevaluated(node, &mut names);
        if names.is_empty() {
            continue;
        }
        references.push(own.references);
        open.push((node, names));
    }
    for Asked { targets, askers } in asked_together(references) {
        let names: HashSet<&'a str> = askers
            .iter()
            .flat_map(|asker: &usize| open[*asker].1.iter().map(|(_, name)| *name))
            .collect();
        let read: Option<InPlace<'a>> = in_place(targets, names, true, surroundings);
        for asker in askers {
            let (node, names) = &mut open[asker];
            match &read {
                Some(read) => read.retain_unevaluated(node, names),
                None => names.clear(),
            }
        }
    }
    for (node, names) in open {
        for (index, name) in names {
            let shown: Cow<'_, str> = shown_key(name);
            findings.push(LintFinding {
                rule: LintRule::RequiredUnevaluated,
                location: node.at.push("required").push(&index.to_string()),
                message: format!(
                    "\"{shown}\" is required, but \"unevaluatedProperties\": false forbids it (nothing in this schema evaluates it), so no object is valid"
                ),
            });
        }
    }
}

/// Targets of `$ref`s that [`required_unevaluated`] reads together.
struct Asked<'a> {
    targets: Vec<&'a Map<String, Value>>,
    /// The schemas that refer to all of them, by index.
    askers: Vec<usize>,
}

/// The targets in `references`, which holds those of each schema, in sets to read together: the
/// ones only that schema refers to, and the ones it shares with others, which are read once for
/// all the schemas that share the same ones. So a base that many schemas extend costs its size
/// once, each schema is in at most two sets (memory is linear in the document), and none costs
/// more than twice what following its `$ref`s on its own does.
fn asked_together<'a>(mut references: Vec<Vec<&'a Map<String, Value>>>) -> Vec<Asked<'a>> {
    let mut counts: HashMap<*const Map<String, Value>, usize> = HashMap::new();
    for targets in &mut references {
        targets.sort_unstable_by_key(|target| std::ptr::from_ref(*target));
        targets.dedup_by_key(|target| std::ptr::from_ref(*target));
        for target in targets {
            *counts.entry(*target).or_default() += 1;
        }
    }
    let mut asked: HashMap<Vec<*const Map<String, Value>>, Asked<'a>> = HashMap::new();
    for (asker, targets) in references.into_iter().enumerate() {
        let (alone, shared): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|target| counts[&std::ptr::from_ref(*target)] == 1);
        for targets in [alone, shared] {
            if targets.is_empty() {
                continue;
            }
            let key: Vec<*const Map<String, Value>> = targets
                .iter()
                .map(|target| std::ptr::from_ref(*target))
                .collect();
            asked
                .entry(key)
                .or_insert_with(|| Asked {
                    targets,
                    askers: Vec::new(),
                })
                .askers
                .push(asker);
        }
    }
    asked.into_values().collect()
}

/// What [`in_place`] read.
struct InPlace<'a> {
    /// The names nothing evaluates.
    unevaluated: HashSet<&'a str>,
    /// What the `$ref`s it did not follow name.
    references: Vec<&'a Map<String, Value>>,
    /// The schema that holds `unevaluatedProperties`, which evaluates every name for any schema
    /// but itself.
    evaluates_rest: Option<*const Map<String, Value>>,
}

impl<'a> InPlace<'a> {
    /// Leaves in `names` those that nothing read here evaluates for `node`.
    fn retain_unevaluated(&self, node: &SchemaNode<'a>, names: &mut Vec<(usize, &'a str)>) {
        if self
            .evaluates_rest
            .is_some_and(|map| !std::ptr::eq(map, node.map))
        {
            names.clear();
        }
        names.retain(|(_, name)| self.unevaluated.contains(name));
    }
}

/// Which of `names` no keyword of the `start` schemas, or of a schema they apply to the same
/// object, can evaluate, going through `$ref`s when `follow` is set. Any branch (`anyOf`, `if`,
/// `dependentSchemas`...) counts as taken. `not` passes on no evaluated properties, so it is not
/// read. `None` when in doubt: a dynamic reference, one that is not a JSON Pointer into this
/// document, one that names nothing, or any reference in a document that embeds resources; and
/// when every name is evaluated for any schema. Iterative; each schema is read once.
fn in_place<'a>(
    start: Vec<&'a Map<String, Value>>,
    names: HashSet<&'a str>,
    follow: bool,
    surroundings: &mut Surroundings<'a>,
) -> Option<InPlace<'a>> {
    let mut found: InPlace<'a> = InPlace {
        unevaluated: names,
        references: Vec::new(),
        evaluates_rest: None,
    };
    let mut read: HashSet<*const Map<String, Value>> = HashSet::new();
    let mut stack: Vec<&'a Map<String, Value>> = start;
    while let Some(map) = stack.pop() {
        if !read.insert(map) {
            continue;
        }
        if map.contains_key("additionalProperties")
            || map.contains_key("$dynamicRef")
            || map.contains_key("$recursiveRef")
            || (map.contains_key("unevaluatedProperties")
                && found.evaluates_rest.replace(map).is_some())
        {
            return None;
        }
        if let Some(Value::Object(properties)) = map.get("properties") {
            if properties.len() < found.unevaluated.len() {
                for name in properties.keys() {
                    found.unevaluated.remove(name.as_str());
                }
            } else {
                found
                    .unevaluated
                    .retain(|name: &&str| !properties.contains_key(*name));
            }
        }
        if let Some(Value::Object(entries)) = map.get("patternProperties") {
            for pattern in entries.keys() {
                found
                    .unevaluated
                    .retain(|name: &&str| !surroundings.patterns.may_match(pattern, name));
            }
        }
        if found.unevaluated.is_empty() {
            return None;
        }
        if map.contains_key("$ref") {
            match surroundings.ref_target(map) {
                Some(Value::Object(target)) if follow => stack.push(target),
                Some(Value::Object(target)) => found.references.push(target),
                Some(Value::Bool(_)) => {}
                _ => return None,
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
    Some(found)
}

/// The instance type a keyword constrains, for keywords that constrain only one.
fn constrained_type(keyword: &str) -> Option<&'static str> {
    Some(match keyword {
        "minLength" | "maxLength" | "pattern" | "contentEncoding" | "contentMediaType"
        | "contentSchema" => "string",
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf"
        | "minimumCanEqual" | "maximumCanEqual" | "divisibleBy" | "maxDecimal" => "number",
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
        // Drafts 0 to 2 have no `additionalItems`: this holds for the rest of a tuple too.
        let checks_items: bool = key == "additionalProperties" && node.dialect.before_draft3();
        let is_tuple: bool =
            types.contains(&"array") && node.map.get("items").is_some_and(Value::is_array);
        if allowed
            || (checks_items && is_tuple)
            || node.dialect.keyword(key).is_none()
            || node.is_read_by_parent(key)
        {
            continue;
        }
        findings.push(LintFinding {
            rule: LintRule::InapplicableKeyword,
            location: node.at.push(key),
            message: if node.is_draft3_required(key) {
                UNREAD_DRAFT3_REQUIRED_MESSAGE.to_string()
            } else if checks_items && types.contains(&"array") {
                "\"additionalProperties\" applies to an array only beside an array \"items\", so it never applies"
                    .to_string()
            } else {
                format!(
                    "\"{key}\" applies only to {target}s, but \"type\": {} excludes them, so it never applies",
                    node.map["type"]
                )
            },
        });
    }
}

/// The types `format` describes: the formats of JSON Schema and of the `OpenAPI` Format Registry
/// (<https://spec.openapis.org/registry/format/>), whose numeric ones are common in plain JSON
/// Schema too. `None` for any other name, which may mean anything, such as another draft's name
/// for a format.
fn format_types(format: &str, dialect: Dialect) -> Option<&'static [&'static str]> {
    Some(match format {
        "color" | "host-name" | "ip-address" | "uriref" if dialect.defines_format(format) => {
            &["string"]
        }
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
    let Some(described) = format_types(format, node.dialect) else {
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
}

/// `unreachable-definition`: each definition of the document that no reference reachable from the root schema reaches; of nested ones, only the outermost.
///
/// A reference reaches a definition when its fragment is a JSON Pointer to it or through it
/// (`#/$defs/a`, `#/$defs/a/properties/b`): from its own resource and from the document's root,
/// and with a URI before `#` from every resource in the document, so the base URIs need no
/// resolving and a doubt only ever hides a finding. A definition that holds an id or an anchor
/// may be reached by name, from this document or another, and counts as reached. So does one held
/// by a reached object that asserts nothing itself.
fn unreachable_definitions(schemas: &Schemas<'_>, findings: &mut Vec<LintFinding>) {
    let mut definitions: BTreeMap<String, Definition<'_>> = BTreeMap::new();
    let mut holders: HashMap<*const Value, &SchemaNode<'_>> = HashMap::new();
    for node in schemas.nodes.iter().filter(|node| node.known) {
        for (key, at, value) in subschemas(node.map, &node.at, node.dialect) {
            if DEFINITION_KEYS.contains(&key) {
                holders.insert(value, node);
                definitions.insert(at.as_str().to_string(), Definition { at, value });
            }
        }
    }
    if definitions.is_empty() {
        return;
    }
    let mut walk: Walk<'_> = Walk::new(schemas, holders);
    for node in &schemas.nodes {
        let named: bool = [
            node.dialect.id_keyword(),
            "$anchor",
            "$dynamicAnchor",
            "$recursiveAnchor",
        ]
        .iter()
        .any(|key: &&str| node.map.contains_key(*key));
        if named {
            walk.follow_from(schemas.document, &node.at, node);
        }
        if node.at.is_empty() {
            walk.to_read.push((node.map, node));
        }
    }
    walk.run();
    let is_reached = |definition: &Definition<'_>| {
        walk.passed
            .contains(&std::ptr::from_ref::<Value>(definition.value))
    };
    for definition in definitions.values() {
        if is_reached(definition)
            || (definition.at.as_str().match_indices('/').skip(1)).any(|(end, _)| {
                definitions
                    .get(&definition.at.as_str()[..end])
                    .is_some_and(|outer: &Definition<'_>| !is_reached(outer))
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

/// A walk through every reference of the schema objects it is given to read, of their subschemas
/// and of what the references lead to, a schema object or not (a reference may point under an
/// unknown keyword).
struct Walk<'a> {
    schemas: &'a Schemas<'a>,
    /// The definitions to enter only once a reference leads to them or into them, by address,
    /// each with the object that holds it.
    definitions: HashMap<*const Value, &'a SchemaNode<'a>>,
    /// The values the references lead to or through, by address, and the definitions of an
    /// object that offers all of its own.
    passed: HashSet<*const Value>,
    /// The references followed, each as the start of the resource it is relative to (`None` for
    /// any) and its JSON Pointer.
    followed: HashSet<(Option<*const Value>, String)>,
    /// For each way the resources write a fragment ([`Dialect::fragment_pointer`]), a draft that
    /// does.
    syntaxes: Vec<Dialect>,
    /// Where references relative to any resource lead, the resources themselves first.
    places: Vec<Place<'a>>,
    /// The objects still to read, each with the schema object whose draft and resource apply
    /// there when it is none itself.
    to_read: Vec<(&'a Map<String, Value>, &'a SchemaNode<'a>)>,
}

/// The values one JSON Pointer names, relative to each schema resource of the document.
struct Place<'a> {
    /// Each with the nearest schema object on the way to it, itself included.
    values: Vec<(&'a Value, Option<&'a SchemaNode<'a>>)>,
    /// Whether [`Walk::passed`] holds `values`.
    passed: bool,
    /// The places one segment further, as indexes in [`Walk::places`]; `None` until asked for.
    next: Option<HashMap<Cow<'a, str>, usize>>,
}

impl<'a> Place<'a> {
    fn new(values: Vec<(&'a Value, Option<&'a SchemaNode<'a>>)>) -> Place<'a> {
        Place {
            values,
            passed: false,
            next: None,
        }
    }
}

impl<'a> Walk<'a> {
    fn new(
        schemas: &'a Schemas<'a>,
        definitions: HashMap<*const Value, &'a SchemaNode<'a>>,
    ) -> Walk<'a> {
        let embedded = schemas
            .nodes
            .iter()
            .filter(|node: &&SchemaNode<'a>| {
                std::ptr::eq(node.resource.start, node.value) && !node.at.is_empty()
            })
            .map(|node: &SchemaNode<'a>| (node.value, Some(node)));
        let resources: Vec<(&'a Value, Option<&'a SchemaNode<'a>>)> =
            std::iter::once((schemas.document, schemas.node_of_resource(schemas.document)))
                .chain(embedded)
                .collect();
        let mut syntaxes: Vec<Dialect> = Vec::new();
        for (_, node) in &resources {
            let dialect: Dialect =
                node.map_or_else(Dialect::default, |node: &SchemaNode<'a>| node.dialect);
            let is_new: bool = !syntaxes
                .iter()
                .any(|known| known.fragment_delimiter() == dialect.fragment_delimiter());
            if is_new {
                syntaxes.push(dialect);
            }
        }
        Walk {
            schemas,
            definitions,
            syntaxes,
            passed: HashSet::new(),
            followed: HashSet::new(),
            places: vec![Place::new(resources)],
            to_read: Vec::new(),
        }
    }

    /// Reads all there is to read.
    fn run(&mut self) {
        let mut read: HashSet<*const Map<String, Value>> = HashSet::new();
        while let Some((map, context)) = self.to_read.pop() {
            if !read.insert(map) {
                continue;
            }
            let node: &'a SchemaNode<'a> = self
                .schemas
                .by_map
                .get(&std::ptr::from_ref(map))
                .map_or(context, |index: &usize| &self.schemas.nodes[*index]);
            // A holder of definitions that asserts nothing itself offers all of them.
            let asserts: bool = map.keys().any(|key: &String| {
                node.dialect.keyword(key).is_some() && !NON_ASSERTING.contains(&key.as_str())
            });
            for (_, _, child) in subschemas(map, &JsonPointer::root(), node.dialect) {
                if !self.definitions.contains_key(&std::ptr::from_ref(child)) {
                    self.read_later(child, node);
                } else if !asserts {
                    self.pass(child);
                }
            }
            for reference in references_in(map, node.dialect) {
                self.follow(reference, node);
            }
        }
    }

    /// Follows `reference`, written in `node` or in what `node` is the context of: from its own
    /// resource and from the document's root, and with a URI before `#` from every resource.
    fn follow(&mut self, reference: &str, node: &'a SchemaNode<'a>) {
        let Some((uri, fragment)) = reference.split_once('#') else {
            return;
        };
        if uri.is_empty() {
            self.follow_in(self.schemas.document, reference, node);
            self.follow_in(node.resource.start, reference, node);
            return;
        }
        for dialect in self.syntaxes.clone() {
            if let Some(pointer) = dialect.fragment_pointer(fragment)
                && self.followed.insert((None, pointer.as_str().to_string()))
            {
                self.follow_from_every_resource(&pointer, node);
            }
        }
    }

    /// Follows `reference`, a fragment alone, from `base`, a resource, written as its draft does.
    fn follow_in(&mut self, base: &'a Value, reference: &str, node: &'a SchemaNode<'a>) {
        if let Some(pointer) = self.schemas.fragment_pointer(base, reference)
            && self
                .followed
                .insert((Some(std::ptr::from_ref(base)), pointer.as_str().to_string()))
        {
            self.follow_from(base, &pointer, node);
        }
    }

    /// Passes every value on the way from `base` along `pointer`, and reads what `pointer` ends
    /// at. `context` applies when no schema object is on the way and the document has none of its
    /// own.
    fn follow_from(
        &mut self,
        base: &'a Value,
        pointer: &JsonPointer,
        mut context: &'a SchemaNode<'a>,
    ) {
        let mut value: &'a Value = base;
        context = self.schemas.node_of_resource(base).unwrap_or(context);
        for segment in pointer.segments() {
            context = self.schemas.node(value).unwrap_or(context);
            let Some(child) = child_at(value, segment) else {
                return;
            };
            value = child;
            self.pass(value);
        }
        self.read_later(value, context);
    }

    /// [`Walk::follow_from`] each resource. The values the pointers name are grouped by pointer
    /// ([`Place`]), so many references cost their own length and what they lead to, not the
    /// number of resources each.
    fn follow_from_every_resource(&mut self, pointer: &JsonPointer, context: &'a SchemaNode<'a>) {
        let mut at: usize = 0;
        for segment in pointer.segments() {
            if self.places[at].next.is_none() {
                self.find_next_places(at);
            }
            let next: Option<usize> = self.places[at]
                .next
                .as_ref()
                .and_then(|next| next.get(segment).copied());
            let Some(next) = next else {
                return;
            };
            at = next;
            if !std::mem::replace(&mut self.places[at].passed, true) {
                for (value, _) in self.places[at].values.clone() {
                    self.pass(value);
                }
            }
        }
        for (value, node) in self.places[at].values.clone() {
            self.read_later(value, node.unwrap_or(context));
        }
    }

    /// Fills in [`Place::next`] of the place at index `at`.
    fn find_next_places(&mut self, at: usize) {
        let mut next: HashMap<Cow<'a, str>, usize> = HashMap::new();
        for (value, context) in self.places[at].values.clone() {
            let children: Vec<(Cow<'a, str>, &'a Value)> = match value {
                Value::Object(map) => map
                    .iter()
                    .map(|(key, child)| (Cow::Borrowed(key.as_str()), child))
                    .collect(),
                Value::Array(items) => items
                    .iter()
                    .enumerate()
                    .map(|(index, child)| (Cow::Owned(index.to_string()), child))
                    .collect(),
                _ => Vec::new(),
            };
            for (segment, child) in children {
                let place: usize = *next.entry(segment).or_insert_with(|| {
                    self.places.push(Place::new(Vec::new()));
                    self.places.len() - 1
                });
                self.places[place]
                    .values
                    .push((child, self.schemas.node(child).or(context)));
            }
        }
        self.places[at].next = Some(next);
    }

    /// Marks `value` as passed, and a definition as one to read.
    fn pass(&mut self, value: &'a Value) {
        if self.passed.insert(value)
            && let Some(holder) = self.definitions.get(&std::ptr::from_ref(value))
        {
            self.read_later(value, holder);
        }
    }

    fn read_later(&mut self, value: &'a Value, context: &'a SchemaNode<'a>) {
        if let Value::Object(map) = value {
            self.to_read.push((map, context));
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

/// The entry of `value`, an object or array, a JSON Pointer's `segment` names.
fn child_at<'a>(value: &'a Value, segment: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(segment),
        Value::Array(items) => items.get(segment.parse::<usize>().ok()?),
        _ => None,
    }
}

/// `uri` up to its `#`.
fn without_fragment(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(uri, _)| uri)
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
    use serde_json::{Map, Value, json};

    use super::{Asked, LintFinding, LintRule, UnknownLintRule, asked_together, lint};
    use crate::diagnostics::Severity;
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{
        InputFormat, JsonSchemaSettings, NullableRef, OpenApiError, RefSiblings, Schema,
        SpecVersion,
    };
    use crate::validator::validate;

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
    fn openapi_keyword_an_operation_schema_points_into_is_not_reported() {
        let operation = |reference: &str| json!({"get": {"responses": {"200": {"content": {"a/b": {"schema": {"$ref": reference}}}}}}});
        let schema = json!({
            "openapi": "3.0.3",
            "paths": {
                "/a": operation("#/components/schemas/A/properties/x"),
                "/d": operation("#/components/schemas/D/$defs/x")
            },
            "components": {"schemas": {
                "A": {"$ref": "#/components/schemas/B", "properties": {"x": {}}},
                "B": {},
                "C": {"$ref": "#/components/schemas/B", "properties": {"x": {}}},
                "D": {"type": "object", "$defs": {"x": {}}}
            }}
        });
        let expected: Found = pairs(&[("/components/schemas/C/properties", "ignored-ref-sibling")]);
        let actual: Found = found_with(&schema, &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_pointed_into_from_under_an_unknown_keyword_is_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "type": "object",
            "shared": {
                "used": {"$ref": "#/definitions/a/items"},
                "unused": {"$ref": "#/definitions/a/contains"}
            },
            "properties": {"q": {"$ref": "#/shared/used"}},
            "definitions": {"a": {"$ref": "#/definitions/b", "items": {}, "contains": {}}, "b": {}}
        });
        let expected: Found = pairs(&[("/definitions/a/contains", "ignored-ref-sibling")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_pointed_into_through_another_resource_is_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {
                "a": {"$ref": "http://e/c#/$defs/x"},
                "b": {"$ref": "http://unknown/#/$defs/y/anyOf/0"}
            },
            "definitions": {
                "c": {"$id": "http://e/c", "$defs": {"x": {}}},
                "d": {"$id": "http://e/d", "$defs": {"y": {"anyOf": [{}]}}},
                "e": {"$id": "http://e/e", "dependentSchemas": {"z": {}}}
            }
        });
        let expected: Found = pairs(&[("/definitions/e/dependentSchemas", "other-draft-keyword")]);
        let actual: Found = found(&schema);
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
                "\"id\" is not a draft 6 keyword, so it is ignored (drafts 4 and 5 define it); use \"$id\"".to_string(),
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
                "\"additionalItems\" is not a draft 2020-12 keyword, so it is ignored (drafts 4, 5, 6, 7 and 2019-09 define it); use \"items\" after \"prefixItems\"".to_string(),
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
    fn draft_3_reports_the_keywords_it_does_not_define() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "extends": {},
            "required": true,
            "allOf": [],
            "anyOf": [],
            "oneOf": [],
            "not": {},
            "multipleOf": 2,
            "minProperties": 1,
            "maxProperties": 2,
            "definitions": {},
            "const": 1
        });
        let expected: Vec<(String, &str)> = [
            "/allOf",
            "/anyOf",
            "/const",
            "/definitions",
            "/maxProperties",
            "/minProperties",
            "/multipleOf",
            "/not",
            "/oneOf",
        ]
        .into_iter()
        .map(|path: &str| (path.to_string(), "other-draft-keyword"))
        .collect();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    /// From draft 3 on, `optional` and `requires` are keywords of drafts 0 to 2, not typos.
    #[test]
    fn optional_and_requires_name_what_replaced_them() {
        let messages = |draft: &str, optional: &str, requires: &str| -> Vec<String> {
            [("optional", optional), ("requires", requires)]
                .map(|(key, instead): (&str, &str)| {
                    format!("\"{key}\" is not a draft {draft} keyword, so it is ignored (drafts 0, 1 and 2 define it); use {instead}")
                })
                .to_vec()
        };
        let listed: &str =
            "\"required\" beside \"properties\", which lists the properties that must be there";
        let dependencies: &str = "\"dependencies\" beside \"properties\"";
        let dependent: &str = "\"dependentRequired\" (for a name) or \"dependentSchemas\" (for a schema) beside \"properties\"";
        let expected: Vec<Vec<String>> = vec![
            messages(
                "3",
                "\"required\": true in the schema of each property that must be there",
                dependencies,
            ),
            messages("4", listed, dependencies),
            messages("6", listed, dependencies),
            messages("7", listed, dependencies),
            messages("2019-09", listed, dependent),
            messages("2020-12", listed, dependent),
        ];
        let draft3: &str = "http://json-schema.org/draft-03/schema#";
        let actual: Vec<Vec<String>> = [draft3, DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020]
            .iter()
            .map(|uri: &&str| {
                let schema = json!({
                    "$schema": uri,
                    "properties": {"a": {"type": "string", "optional": true, "requires": "b"}},
                });
                found_by_default(&schema)
                    .into_iter()
                    .map(|finding: LintFinding| finding.message)
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The parent reads a property's boolean `required`: it says nothing of the property's type,
    /// and a `$ref` beside it does not hide it.
    #[test]
    fn a_boolean_required_of_a_draft_3_property_has_no_finding() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "definitions": {"a": {"type": "string"}},
            "properties": {
                "a": {"type": "string", "required": true},
                "b": {"$ref": "#/definitions/a", "required": true}
            }
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    /// Only a property's boolean `required` is read: elsewhere it says nothing.
    #[test]
    fn a_boolean_required_outside_draft_3_properties_is_reported() {
        let required = json!({"type": "string", "required": true});
        let cases: [(serde_json::Value, &str, &str); 7] = [
            (required.clone(), "/required", "inapplicable-keyword"),
            (
                json!({"type": "array", "items": required}),
                "/items/required",
                "inapplicable-keyword",
            ),
            (
                json!({"additionalProperties": required}),
                "/additionalProperties/required",
                "inapplicable-keyword",
            ),
            (
                json!({"patternProperties": {"^a": required}}),
                "/patternProperties/^a/required",
                "inapplicable-keyword",
            ),
            (
                json!({"extends": required}),
                "/extends/required",
                "inapplicable-keyword",
            ),
            // A property that is named `properties`.
            (
                json!({"properties": {"properties": {"additionalProperties": required}}}),
                "/properties/properties/additionalProperties/required",
                "inapplicable-keyword",
            ),
            (
                json!({"$ref": "#/definitions/a", "required": true, "definitions": {"a": {}}}),
                "/required",
                "ignored-ref-sibling",
            ),
        ];
        let expected: Vec<Vec<(String, &str, String)>> = cases
            .iter()
            .map(|(_, location, rule)| {
                vec![(
                    (*location).to_string(),
                    *rule,
                    "a boolean \"required\" is read only in an entry of \"properties\", so it never applies here".to_string(),
                )]
            })
            .collect();
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft03)
            .build();
        let actual: Vec<Vec<(String, &str, String)>> = cases
            .iter()
            .map(|(schema, _, _)| {
                lint(schema, &settings, &[])
                    .expect("a JSON Schema")
                    .into_iter()
                    .map(|f: LintFinding| {
                        (
                            f.location.as_str().to_string(),
                            f.rule.diagnostic().name,
                            f.message,
                        )
                    })
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Each finding of `schema` read in draft 0, 1 and 2, as its location, rule and message.
    fn found_before_draft_3(
        schema: &serde_json::Value,
    ) -> [Vec<(String, &'static str, String)>; 3] {
        [
            SpecVersion::Draft00,
            SpecVersion::Draft01,
            SpecVersion::Draft02,
        ]
        .map(|draft| {
            let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
                .forced_spec_version(draft)
                .build();
            lint(schema, &settings, &[])
                .expect("a JSON Schema")
                .into_iter()
                .map(|f: LintFinding| {
                    let location: String = f.location.as_str().to_string();
                    (location, f.rule.diagnostic().name, f.message)
                })
                .collect()
        })
    }

    /// The same findings for drafts 0, 1 and 2: `{draft}` in a message is the draft's number.
    fn in_each_old_draft(
        findings: &[(&str, &'static str, &str)],
    ) -> [Vec<(String, &'static str, String)>; 3] {
        ["0", "1", "2"].map(|draft| {
            findings
                .iter()
                .map(|(at, rule, message)| {
                    ((*at).to_string(), *rule, message.replace("{draft}", draft))
                })
                .collect()
        })
    }

    #[test]
    fn drafts_0_to_2_report_later_keywords_with_what_they_write_instead() {
        let schema = json!({
            "additionalItems": false,
            "allOf": [],
            "anyOf": [],
            "const": 1,
            "dependencies": {"a": ["b"]},
            "exclusiveMaximum": true,
            "exclusiveMinimum": true,
            "not": {},
            "patternProperties": {},
            "required": ["a"]
        });
        let expected = in_each_old_draft(&[
            (
                "/additionalItems",
                "other-draft-keyword",
                "\"additionalItems\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7 and 2019-09 define it); use \"additionalProperties\", which holds for the items after an array \"items\" too",
            ),
            (
                "/allOf",
                "other-draft-keyword",
                "\"allOf\" is not a draft {draft} keyword, so it is ignored (drafts 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"extends\"",
            ),
            (
                "/anyOf",
                "other-draft-keyword",
                "\"anyOf\" is not a draft {draft} keyword, so it is ignored (drafts 4, 5, 6, 7, 2019-09 and 2020-12 define it); use an array \"type\" of schemas",
            ),
            (
                "/const",
                "other-draft-keyword",
                "\"const\" is not a draft {draft} keyword, so it is ignored (drafts 6, 7, 2019-09 and 2020-12 define it); use a one-value \"enum\"",
            ),
            (
                "/dependencies",
                "other-draft-keyword",
                "\"dependencies\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"requires\" in the property's schema",
            ),
            (
                "/exclusiveMaximum",
                "other-draft-keyword",
                "\"exclusiveMaximum\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"maximumCanEqual\": false beside \"maximum\"",
            ),
            (
                "/exclusiveMinimum",
                "other-draft-keyword",
                "\"exclusiveMinimum\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"minimumCanEqual\": false beside \"minimum\"",
            ),
            (
                "/not",
                "other-draft-keyword",
                "\"not\" is not a draft {draft} keyword, so it is ignored (drafts 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"disallow\", which takes only type names",
            ),
            (
                "/patternProperties",
                "other-draft-keyword",
                "\"patternProperties\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it)",
            ),
            (
                "/required",
                "other-draft-keyword",
                "\"required\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"optional\": true in the schema of each property that may be missing (the others are required)",
            ),
        ]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_0_to_2_report_each_others_keywords() {
        let schema = json!({"divisibleBy": 2, "maxDecimal": 2, "uniqueItems": true});
        let before_draft_2 = |draft: u8| {
            vec![
                (
                    "/divisibleBy".to_string(),
                    "other-draft-keyword",
                    format!(
                        "\"divisibleBy\" is not a draft {draft} keyword, so it is ignored (drafts 2 and 3 define it)"
                    ),
                ),
                (
                    "/uniqueItems".to_string(),
                    "other-draft-keyword",
                    format!(
                        "\"uniqueItems\" is not a draft {draft} keyword, so it is ignored (drafts 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it)"
                    ),
                ),
            ]
        };
        let expected: [Vec<(String, &str, String)>; 3] = [
            before_draft_2(0),
            before_draft_2(1),
            vec![("/maxDecimal".to_string(), "other-draft-keyword", "\"maxDecimal\" is not a draft 2 keyword, so it is ignored (drafts 0 and 1 define it)".to_string())],
        ];
        let actual: [Vec<(String, &str, String)>; 3] = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_0_to_2_report_a_likely_typo_of_their_own_keywords() {
        let schema = json!({"properties": {"a": {"optionl": true, "nullable": true}}});
        let expected = in_each_old_draft(&[(
            "/properties/a/optionl",
            "unknown-keyword",
            "\"optionl\" is not a draft {draft} keyword, so it is ignored; did you mean \"optional\"?",
        )]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_0_to_2_report_their_keywords_beside_a_type_they_say_nothing_of() {
        let schema = json!({
            "properties": {
                "a": {"type": "string", "minimum": 1, "minimumCanEqual": false},
                "b": {"type": "array", "items": {}, "additionalProperties": false},
                "c": {"type": "string", "additionalProperties": false}
            }
        });
        let expected = in_each_old_draft(&[
            (
                "/properties/a/minimum",
                "inapplicable-keyword",
                "\"minimum\" applies only to numbers, but \"type\": \"string\" excludes them, so it never applies",
            ),
            (
                "/properties/a/minimumCanEqual",
                "inapplicable-keyword",
                "\"minimumCanEqual\" applies only to numbers, but \"type\": \"string\" excludes them, so it never applies",
            ),
            (
                "/properties/b/additionalProperties",
                "inapplicable-keyword",
                "\"additionalProperties\" applies to an array only beside an array \"items\", so it never applies",
            ),
            (
                "/properties/c/additionalProperties",
                "inapplicable-keyword",
                "\"additionalProperties\" applies only to objects, but \"type\": \"string\" excludes them, so it never applies",
            ),
        ]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    /// `required` is no keyword there, whatever it holds.
    #[test]
    fn drafts_0_to_2_read_no_required() {
        let schema = json!({
            "additionalProperties": false,
            "required": ["a"],
            "properties": {"b": {"type": "string", "required": true}}
        });
        let message: &str = "\"required\" is not a draft {draft} keyword, so it is ignored (drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12 define it); use \"optional\": true in the schema of each property that may be missing (the others are required)";
        let expected = in_each_old_draft(&[
            ("/properties/b/required", "other-draft-keyword", message),
            ("/required", "other-draft-keyword", message),
        ]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_0_to_2_report_an_optional_beside_a_ref() {
        let schema = json!({
            "properties": {"a": {"$ref": "#", "optional": true, "title": "A"}}
        });
        let expected = in_each_old_draft(&[(
            "/properties/a/optional",
            "ignored-ref-sibling",
            "\"optional\" beside \"$ref\" is ignored; to apply both, put the \"$ref\" in an \"extends\"",
        )]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_of_drafts_0_to_2_that_uses_their_keywords_has_no_finding() {
        let schema = json!({
            "type": "object",
            "extends": {"description": "base"},
            "properties": {
                "a": {"type": "integer", "minimum": 0, "minimumCanEqual": false, "optional": true, "requires": "b"},
                "b": {"type": "string", "contentEncoding": "base64", "optional": true},
                "c": {"type": ["array", "null"], "items": [{}], "additionalProperties": false},
                "d": {"disallow": "null"}
            },
            "additionalProperties": {"type": "string"}
        });
        let expected = in_each_old_draft(&[]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    /// The fragment of a `$ref` is read as the draft of the document it points into writes it, so
    /// the `definitions` it uses are not reported, and a keyword that restates the target's is not
    /// either.
    #[test]
    fn a_delimited_fragment_of_drafts_0_to_2_reaches_what_it_names() {
        let schema = |draft: u8, fragment: &str| {
            json!({
                "$schema": format!("http://json-schema.org/draft-0{draft}/schema#"),
                "id": "http://example.com/a",
                "definitions": {"x.y/z": {"type": "string"}},
                "properties": {
                    "a": {"$ref": format!("#{fragment}"), "type": "string"},
                    "b": {"$ref": format!("http://example.com/a#{fragment}"), "type": "string"}
                }
            })
        };
        let expected: Vec<Vec<(String, &str)>> = vec![Vec::new(); 3];
        let actual: Vec<Vec<(String, &str)>> = vec![
            found(&schema(0, "definitions.x%2Ey/z")),
            found(&schema(1, "definitions.x%2Ey/z")),
            found(&schema(2, "definitions/x.y%2Fz")),
        ];
        assert_eq!(expected, actual);
    }

    /// A JSON Pointer names nothing in these drafts.
    #[test]
    fn a_json_pointer_in_drafts_0_to_2_reaches_no_definition() {
        let schema = json!({
            "definitions": {"a": {"type": "string"}},
            "properties": {"b": {"$ref": "#/definitions/a"}}
        });
        let expected = in_each_old_draft(&[(
            "/definitions",
            "other-draft-keyword",
            "\"definitions\" is not a draft {draft} keyword, so it is ignored (drafts 4, 5, 6, 7, 2019-09 and 2020-12 define it)",
        )]);
        let actual = found_before_draft_3(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_is_read_in_the_draft_of_the_resource_it_points_into() {
        let schema = json!({
            "$schema": DRAFT7,
            "$id": "http://example.com/new",
            "definitions": {"a": {"type": "string"}},
            "properties": {
                "old": {
                    "$schema": "http://json-schema.org/draft-02/schema#",
                    "$id": "http://example.com/old",
                    "definitions": {"b": {"type": "string"}},
                    "properties": {"c": {"$ref": "http://example.com/new#/definitions/a"}}
                },
                "new": {"$ref": "http://example.com/old#definitions/b"}
            }
        });
        // Draft 7 opens the embedded resource with its own id keyword, which draft 2 lacks.
        let expected: Vec<(String, &str)> =
            pairs(&[("/properties/old/$id", "other-draft-keyword")]);
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    /// `definitions` a `$ref` points into is where the schema keeps its shared parts.
    #[test]
    fn draft_3_definitions_in_use_have_no_finding() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "definitions": {"a": {"type": "string"}},
            "properties": {"b": {"$ref": "#/definitions/a"}}
        });
        let expected: Vec<(String, &str)> = Vec::new();
        let actual: Vec<(String, &str)> = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_draft_3_is_not_judged_for_keywords() {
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
        let actual: Vec<(String, &str)> = found_with(
            &schema,
            &JsonSchemaSettings::builder()
                .lenient_draft3_keywords(true)
                .build(),
        );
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
            pairs(&[
                (
                    "/components/schemas/Pet/properties/name/minLength",
                    "ignored-ref-sibling",
                ),
                (
                    "/components/schemas/Pet/properties/name/nullable",
                    "ignored-ref-sibling",
                ),
            ]),
            Vec::new(),
        ];
        let actual: Vec<Found> = vec![
            found_with(&document("3.0.3"), &openapi()),
            found_with(&document("3.1.0"), &openapi()),
        ];
        assert_eq!(expected, actual);
    }

    /// An `OpenAPI` 3.0 document whose `Pet` is a `$ref` to `Name` (`name`) with `nullable`.
    fn nullable_ref_document(name: &serde_json::Value, nullable: bool) -> serde_json::Value {
        json!({
            "openapi": "3.0.3",
            "paths": {},
            "components": {"schemas": {
                "Name": name,
                "Pet": {"$ref": "#/components/schemas/Name", "nullable": nullable}
            }}
        })
    }

    /// The messages `lint` gives for `document`, read as `OpenAPI`.
    fn openapi_messages(document: &serde_json::Value) -> Vec<String> {
        lint(document, &openapi(), &[])
            .expect("an OpenAPI 3.0 document")
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn an_ignored_nullable_ref_says_how_to_allow_null() {
        let expected: Vec<String> = vec![
            "/components/schemas/Pet/nullable: \"nullable\" beside \"$ref\" is ignored; to allow null, put the \"$ref\" in an \"anyOf\" with {\"enum\": [null]}, or read the document with \"openapi_nullable_ref\" as \"AllowsNull\" [ignored-ref-sibling]".to_string(),
        ];
        let actual: Vec<String> =
            openapi_messages(&nullable_ref_document(&json!({"type": "string"}), true));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_false_nullable_beside_a_ref_is_not_reported() {
        let expected: Found = Vec::new();
        let actual: Found = found_with(
            &nullable_ref_document(&json!({"type": "string"}), false),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    /// Schemas a `nullable` `$ref` may name, each with whether the lint reports the `nullable`.
    fn nullable_ref_targets() -> Vec<(serde_json::Value, bool)> {
        let text: &str = "#/components/schemas/Text";
        let nullable_text: &str = "#/components/schemas/NullableText";
        vec![
            (json!({"type": "string"}), true),
            (json!({"type": "string", "nullable": false}), true),
            (json!({"type": "string", "enum": ["a"]}), true),
            (
                json!({"type": "string", "enum": ["a"], "nullable": true}),
                true,
            ),
            (json!({"type": "string", "enum": ["a", null]}), true),
            (json!({"enum": ["a"]}), true),
            (json!({"enum": ["a"], "nullable": true}), true),
            (json!({"allOf": [{"type": "string"}]}), true),
            (
                json!({"allOf": [{"type": "string"}], "nullable": true}),
                true,
            ),
            (json!({"allOf": [{}, {"$ref": text}]}), true),
            (json!({"allOf": [{"$ref": text}], "nullable": true}), true),
            (json!({"allOf": [{"$ref": text, "nullable": true}]}), true),
            (
                json!({"type": "string", "nullable": true, "allOf": [{"type": "string"}]}),
                true,
            ),
            (
                json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}),
                true,
            ),
            (
                json!({"oneOf": [{"type": "string"}, {"$ref": text}], "nullable": true}),
                true,
            ),
            (
                json!({"oneOf": [{"allOf": [{"anyOf": [{"type": "object"}]}]}]}),
                true,
            ),
            (json!({"$ref": text}), true),
            (json!({"$ref": text, "nullable": true}), true),
            (json!({}), false),
            (json!({"nullable": true}), false),
            (json!({"properties": {"a": {"type": "string"}}}), false),
            (json!({"enum": ["a", null]}), false),
            (json!({"type": "string", "nullable": true}), false),
            (
                json!({"type": "string", "enum": ["a", null], "nullable": true}),
                false,
            ),
            (
                json!({"allOf": [{"type": "string", "nullable": true}, {}]}),
                false,
            ),
            (json!({"allOf": [{"$ref": nullable_text}]}), false),
            (
                json!({"anyOf": [{"type": "string"}, {"enum": [null]}]}),
                false,
            ),
            (
                json!({"oneOf": [{"type": "string"}, {"$ref": nullable_text}]}),
                false,
            ),
            (json!({"$ref": nullable_text}), false),
            (json!({"$ref": nullable_text, "nullable": true}), false),
            // Rejects null, but in a way the lint does not look for.
            (json!({"not": {"enum": [null]}}), false),
            (json!({"oneOf": [{}, {}]}), false),
        ]
    }

    /// A document whose `Pet` is `pet`, with `target` as `Name`.
    fn target_document(target: &serde_json::Value, pet: &serde_json::Value) -> serde_json::Value {
        json!({
            "openapi": "3.0.3",
            "paths": {},
            "components": {"schemas": {
                "Text": {"type": "string"},
                "NullableText": {"type": "string", "nullable": true},
                "Name": target,
                "Pet": pet
            }}
        })
    }

    /// Whether the component `name` of `document` accepts `null`.
    fn accepts_null(document: &serde_json::Value, name: &str, nullable_ref: NullableRef) -> bool {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema(name)
            .openapi_nullable_ref(nullable_ref)
            .build();
        let schema: Schema =
            Schema::new_from_str(&document.to_string(), &settings).expect("a readable document");
        validate(&schema, &Value::Null).is_ok()
    }

    /// The message about `Pet`'s `nullable` when it names `target`.
    fn nullable_message(target: &serde_json::Value) -> Option<String> {
        let pet = json!({"$ref": "#/components/schemas/Name", "nullable": true});
        openapi_messages(&target_document(target, &pet))
            .into_iter()
            .find(|message: &String| message.starts_with("/components/schemas/Pet/nullable:"))
    }

    #[test]
    fn a_nullable_ref_is_reported_where_the_target_surely_rejects_null() {
        let expected: Vec<(serde_json::Value, bool)> = nullable_ref_targets();
        let actual: Vec<(serde_json::Value, bool)> = nullable_ref_targets()
            .into_iter()
            .map(|(target, _)| {
                let is_reported: bool = nullable_message(&target).is_some();
                (target, is_reported)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_reported_nullable_ref_rejects_null() {
        let pet = json!({"$ref": "#/components/schemas/Name", "nullable": true});
        let expected: Vec<serde_json::Value> = Vec::new();
        let actual: Vec<serde_json::Value> = nullable_ref_targets()
            .into_iter()
            .map(|(target, _)| target)
            .filter(|target: &serde_json::Value| {
                nullable_message(target).is_some()
                    && accepts_null(&target_document(target, &pet), "Pet", NullableRef::Ignored)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_rewrite_for_a_nullable_ref_allows_null() {
        let pet = json!({"anyOf": [{"$ref": "#/components/schemas/Name"}, {"enum": [null]}]});
        let expected: Vec<serde_json::Value> = Vec::new();
        let actual: Vec<serde_json::Value> = nullable_ref_targets()
            .into_iter()
            .map(|(target, _)| target)
            .filter(|target: &serde_json::Value| {
                !accepts_null(&target_document(target, &pet), "Pet", NullableRef::Ignored)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_setting_for_a_nullable_ref_allows_null() {
        let pet = json!({"$ref": "#/components/schemas/Name", "nullable": true});
        let expected: Vec<serde_json::Value> = Vec::new();
        let actual: Vec<serde_json::Value> = nullable_ref_targets()
            .into_iter()
            .map(|(target, _)| target)
            .filter(|target: &serde_json::Value| {
                !accepts_null(
                    &target_document(target, &pet),
                    "Pet",
                    NullableRef::AllowsNull,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nullable_ref_to_a_schema_in_a_circle_is_not_reported() {
        let name: &str = "#/components/schemas/Name";
        let expected: [Option<String>; 2] = [None, None];
        let actual: [Option<String>; 2] = [
            nullable_message(&json!({"allOf": [{"$ref": name}]})),
            nullable_message(&json!({"anyOf": [{"type": "string"}, {"oneOf": [{"$ref": name}]}]})),
        ];
        assert_eq!(expected, actual);
    }

    /// An `OpenAPI` 3.0 document with `schemas` as its components.
    fn components(schemas: &serde_json::Value) -> serde_json::Value {
        json!({"openapi": "3.0.3", "paths": {}, "components": {"schemas": schemas}})
    }

    #[test]
    fn a_nullable_ref_that_ends_nowhere_is_not_reported() {
        let a: &str = "#/components/schemas/A";
        let b: &str = "#/components/schemas/B";
        let documents: [serde_json::Value; 5] = [
            json!({"Pet": {"$ref": "#/components/schemas/Missing", "nullable": true}}),
            json!({"Pet": {"$ref": "common.json#/components/schemas/Name", "nullable": true}}),
            json!({"A": {"$ref": "common.json#/components/schemas/Name"}, "Pet": {"$ref": a, "nullable": true}}),
            json!({"A": {"$ref": a}, "Pet": {"$ref": a, "nullable": true}}),
            json!({"A": {"$ref": b}, "B": {"$ref": a, "nullable": true}, "Pet": {"$ref": a, "nullable": true}}),
        ];
        let expected: [Found; 5] = std::array::from_fn(|_| Vec::new());
        let actual: [Found; 5] =
            documents.map(|schemas| found_with(&components(&schemas), &openapi()));
        assert_eq!(expected, actual);
    }

    #[test]
    fn another_keyword_beside_a_ref_that_ends_nowhere_is_reported() {
        let document: serde_json::Value = components(&json!({
            "Pet": {"$ref": "common.json#/components/schemas/Name", "minLength": 1, "nullable": true}
        }));
        let expected: Found =
            pairs(&[("/components/schemas/Pet/minLength", "ignored-ref-sibling")]);
        let actual: Found = found_with(&document, &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn schemas_in_a_circle_are_reported_whichever_is_asked_first() {
        let schemas = |first: &str, second: &str| {
            components(&json!({
                "A": {"allOf": [{"type": "string"}, {"$ref": "#/components/schemas/B"}]},
                "B": {"allOf": [{"$ref": "#/components/schemas/A"}]},
                "P1": {"$ref": format!("#/components/schemas/{first}"), "nullable": true},
                "P2": {"$ref": format!("#/components/schemas/{second}"), "nullable": true}
            }))
        };
        let both: Found = pairs(&[
            ("/components/schemas/P1/nullable", "ignored-ref-sibling"),
            ("/components/schemas/P2/nullable", "ignored-ref-sibling"),
        ]);
        let expected: [Found; 2] = [both.clone(), both];
        let actual: [Found; 2] =
            [schemas("A", "B"), schemas("B", "A")].map(|d| found_with(&d, &openapi()));
        assert_eq!(expected, actual);
    }

    /// A deterministic xorshift generator, so the property test is reproducible.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % n as u64).expect("less than n")
        }
    }

    /// A schema that names the schemas `S0` to `S3` by `names`, with combinators nested up to
    /// `depth` deep.
    fn random_schema(random: &mut Random, names: [usize; 4], depth: usize) -> serde_json::Value {
        match random.below(if depth == 0 { 7 } else { 13 }) {
            0 => json!({"type": "string"}),
            1 => json!({"type": "string", "nullable": true}),
            2 => json!({"enum": ["a"]}),
            3 => json!({}),
            4..=6 => {
                let name: usize = names[random.below(4)];
                let target: String = format!("#/components/schemas/S{name}");
                match random.below(4) {
                    0 => json!({"$ref": target, "nullable": true}),
                    _ => json!({"$ref": target}),
                }
            }
            kind => {
                let parts: Vec<serde_json::Value> = (0..=random.below(3))
                    .map(|_| random_schema(random, names, depth - 1))
                    .collect();
                let key: &str = ["allOf", "allOf", "anyOf", "oneOf"][kind % 4];
                match random.below(4) {
                    0 => json!({"type": "string", "nullable": true, key: parts}),
                    1 => json!({"nullable": true, key: parts}),
                    _ => json!({key: parts}),
                }
            }
        }
    }

    /// A document of four random schemas, and a `nullable` `$ref` to each: the one made `i`th is
    /// `S` and `P` with `names[i]`, so that `names` changes only their order.
    fn random_document(seed: u64, names: [usize; 4]) -> serde_json::Value {
        // Spreads consecutive seeds over all 64 bits.
        let mut random: Random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut schemas: Map<String, Value> = Map::new();
        for name in names {
            let target: String = format!("#/components/schemas/S{name}");
            schemas.insert(format!("S{name}"), random_schema(&mut random, names, 2));
            schemas.insert(
                format!("P{name}"),
                json!({"$ref": target, "nullable": true}),
            );
        }
        components(&Value::Object(schemas))
    }

    /// Whether the lint reports each `P` of [`random_document`], in the order they are made.
    fn random_reports(document: &serde_json::Value, names: [usize; 4]) -> [bool; 4] {
        let found: Found = found_with(document, &openapi());
        names.map(|name: usize| {
            let at: String = format!("/components/schemas/P{name}/nullable");
            found.iter().any(|(location, _)| *location == at)
        })
    }

    #[test]
    fn reports_on_circular_schemas_do_not_depend_on_their_order() {
        let orders: [[usize; 4]; 5] = [
            [3, 2, 1, 0],
            [1, 2, 3, 0],
            [2, 3, 0, 1],
            [1, 0, 3, 2],
            [0, 3, 1, 2],
        ];
        let expected: Vec<u64> = Vec::new();
        let actual: Vec<u64> = (1..=2000)
            .filter(|seed: &u64| {
                let first: [usize; 4] = [0, 1, 2, 3];
                let reports: [bool; 4] = random_reports(&random_document(*seed, first), first);
                orders.into_iter().any(|names: [usize; 4]| {
                    random_reports(&random_document(*seed, names), names) != reports
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_report_on_circular_schemas_means_null_is_rejected() {
        let names: [usize; 4] = [0, 1, 2, 3];
        let expected: Vec<(u64, usize)> = Vec::new();
        let mut actual: Vec<(u64, usize)> = Vec::new();
        for seed in 1..=2000 {
            let document: serde_json::Value = random_document(seed, names);
            let reports: [bool; 4] = random_reports(&document, names);
            actual.extend(
                names
                    .into_iter()
                    .filter(|name: &usize| {
                        reports[*name]
                            && accepts_null(&document, &format!("P{name}"), NullableRef::Ignored)
                    })
                    .map(|name: usize| (seed, name)),
            );
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_setting_allows_null_beside_every_ref_on_circular_schemas_too() {
        let names: [usize; 4] = [0, 1, 2, 3];
        let expected: Vec<(u64, usize)> = Vec::new();
        let mut actual: Vec<(u64, usize)> = Vec::new();
        for seed in 1..=2000 {
            let document: serde_json::Value = random_document(seed, names);
            actual.extend(
                names
                    .into_iter()
                    .filter(|name: &usize| {
                        !accepts_null(&document, &format!("P{name}"), NullableRef::AllowsNull)
                    })
                    .map(|name: usize| (seed, name)),
            );
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_deep_chain_to_a_schema_that_rejects_null_is_reported() {
        let depth: usize = 20_000;
        let mut schemas: Map<String, Value> = Map::new();
        for i in 0..depth {
            let next: String = format!("#/components/schemas/S{}", i + 1);
            let key: &str = ["allOf", "anyOf"][i % 2];
            schemas.insert(format!("S{i}"), json!({key: [{"$ref": next}]}));
        }
        schemas.insert(format!("S{depth}"), json!({"type": "string"}));
        schemas.insert(
            "Pet".to_string(),
            json!({"$ref": "#/components/schemas/S0", "nullable": true}),
        );
        let expected: Found = pairs(&[("/components/schemas/Pet/nullable", "ignored-ref-sibling")]);
        let actual: Found = found_with(&components(&Value::Object(schemas)), &openapi());
        assert_eq!(expected, actual);
    }

    /// Evaluated siblings include `nullable`, though without a `type` it still adds nothing.
    #[test]
    fn a_nullable_ref_is_not_reported_under_a_setting_for_it_or_for_siblings() {
        let document: serde_json::Value = nullable_ref_document(&json!({"type": "string"}), true);
        let settings: [JsonSchemaSettings; 2] = [
            JsonSchemaSettings::builder()
                .input_format(InputFormat::OpenApi)
                .openapi_nullable_ref(NullableRef::AllowsNull)
                .build(),
            JsonSchemaSettings::builder()
                .input_format(InputFormat::OpenApi)
                .ref_siblings(RefSiblings::Evaluated)
                .build(),
        ];
        let expected: [Found; 2] = [Vec::new(), Vec::new()];
        let actual: [Found; 2] = settings.map(|settings| found_with(&document, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_beside_a_ref_is_an_extension_in_json_schema() {
        let schema = json!({
            "$schema": DRAFT7,
            "definitions": {"a": {"type": "string"}},
            "properties": {"b": {"$ref": "#/definitions/a", "nullable": true}}
        });
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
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
    fn a_restating_sibling_is_recognised_in_a_document_with_embedded_resources() {
        let schema = json!({
            "$schema": DRAFT7,
            "$id": "http://e/root",
            "properties": {
                "pointer": {"$ref": "#/definitions/a", "type": "string"},
                "uri": {"$ref": "http://e/c", "type": "object"},
                "relative": {"$ref": "c#/definitions/a", "type": "number"},
                "anchor": {"$ref": "c#named", "type": "number"},
                "root": {"$ref": "root#/definitions/a", "type": "string"},
                "different": {"$ref": "c#/definitions/a", "type": "string"}
            },
            "definitions": {
                "a": {"type": "string"},
                "c": {
                    "$id": "http://e/c",
                    "type": "object",
                    "properties": {"x": {"$ref": "#/definitions/a", "type": "number"}},
                    "definitions": {"a": {"$id": "#named", "type": "number"}}
                }
            }
        });
        let expected: Found = pairs(&[("/properties/different/type", "ignored-ref-sibling")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_restating_sibling_is_recognised_through_a_dynamic_anchor() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {
                "same": {"$ref": "http://e/c#dyn", "type": "string"},
                "both": {"$ref": "http://e/c#one", "type": "string"},
                "different": {"$ref": "http://e/c#dyn", "type": "number"}
            },
            "definitions": {"c": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "http://e/c",
                "$defs": {
                    "a": {"$dynamicAnchor": "dyn", "type": "string"},
                    "b": {"$anchor": "one", "$dynamicAnchor": "one", "type": "string"}
                }
            }}
        });
        let expected: Found = pairs(&[("/properties/different/type", "ignored-ref-sibling")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_is_no_anchor_in_2019_09() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"a": {"$ref": "http://e/c#dyn", "type": "string"}},
            "definitions": {"c": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "http://e/c",
                "$defs": {"a": {"$dynamicAnchor": "dyn", "type": "string"}}
            }}
        });
        let expected: Found = pairs(&[
            (
                "/definitions/c/$defs/a/$dynamicAnchor",
                "other-draft-keyword",
            ),
            ("/properties/a/type", "ignored-ref-sibling"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pointer_in_an_embedded_resource_does_not_name_a_schema_of_the_document() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"c": {
                "$id": "http://e/c",
                "properties": {"x": {"$ref": "#/definitions/a", "type": "string"}}
            }},
            "definitions": {"a": {"type": "string"}}
        });
        let expected: Found = pairs(&[("/properties/c/properties/x/type", "ignored-ref-sibling")]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_of_a_ref_to_an_id_two_schemas_claim_is_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"x": {"$ref": "http://e/c", "type": "string"}},
            "definitions": {
                "a": {"$id": "http://e/c", "type": "string"},
                "b": {"$id": "http://e/c", "type": "null"}
            }
        });
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_is_compared_with_the_schema_its_chain_of_refs_ends_at() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {
                "x": {"$ref": "#/definitions/a", "type": "object", "minProperties": 1}
            },
            "definitions": {
                "a": {"$ref": "#/definitions/b", "minProperties": 1},
                "b": {"$ref": "#/definitions/c"},
                "c": {"type": "object"}
            }
        });
        let expected: Found = pairs(&[
            ("/definitions/a/minProperties", "ignored-ref-sibling"),
            ("/properties/x/minProperties", "ignored-ref-sibling"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    /// `x-s/n`, which is no schema of the draft, names `#/definitions/t` of the document, whichever
    /// schema refers to it first. The embedded resource's own `t` is another schema, which nothing
    /// refers to.
    #[test]
    fn a_ref_outside_the_schemas_leads_to_the_same_place_from_every_resource() {
        let reference = json!({"$ref": "http://example.com/root#/x-s/n", "minLength": 1});
        let embedded = json!({
            "$id": "http://example.com/embedded",
            "definitions": {"t": {"minLength": 2}},
            "properties": {"r": reference}
        });
        let schema = |first: &serde_json::Value, last: &serde_json::Value| {
            json!({
                "$schema": DRAFT7,
                "$id": "http://example.com/root",
                "definitions": {"t": {"minLength": 1}},
                "properties": {"a": first, "b": last},
                "x-s": {"n": {"$ref": "#/definitions/t"}}
            })
        };
        let expected: [Found; 2] = [
            pairs(&[("/properties/a/definitions/t", "unreachable-definition")]),
            pairs(&[("/properties/b/definitions/t", "unreachable-definition")]),
        ];
        let actual: [Found; 2] = [
            found(&schema(&embedded, &reference)),
            found(&schema(&reference, &embedded)),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_outside_the_schemas_of_an_openapi_document_leads_to_the_same_place_from_every_resource()
     {
        let reference =
            json!({"$ref": "http://example.com/api#/components/x-s/n", "nullable": true});
        let embedded = json!({
            "id": "http://example.com/embedded",
            "components": {"schemas": {"T": {"enum": [null]}}},
            "properties": {"r": reference}
        });
        let document = |first: &serde_json::Value, last: &serde_json::Value| {
            json!({
                "openapi": "3.0.3",
                "paths": {},
                "components": {
                    "schemas": {"A": first, "B": last, "T": {"type": "string"}},
                    "x-s": {"n": {"$ref": "#/components/schemas/T"}}
                }
            })
        };
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_document_uri("http://example.com/api".to_string())
            .build();
        let expected: [Found; 2] = [
            pairs(&[
                (
                    "/components/schemas/A/properties/r/nullable",
                    "ignored-ref-sibling",
                ),
                ("/components/schemas/B/nullable", "ignored-ref-sibling"),
            ]),
            pairs(&[
                ("/components/schemas/A/nullable", "ignored-ref-sibling"),
                (
                    "/components/schemas/B/properties/r/nullable",
                    "ignored-ref-sibling",
                ),
            ]),
        ];
        let actual: [Found; 2] = [
            found_with(&document(&embedded, &reference), &settings),
            found_with(&document(&reference, &embedded), &settings),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_of_a_circular_ref_is_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "$ref": "#/definitions/a",
            "definitions": {
                "a": {"$ref": "#/definitions/b", "type": "string"},
                "b": {"$ref": "#/definitions/a", "type": "string"}
            }
        });
        let expected: Found = pairs(&[
            ("/definitions/a/type", "ignored-ref-sibling"),
            ("/definitions/b/type", "ignored-ref-sibling"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_of_a_ref_that_leads_to_evaluated_siblings_is_not_reported() {
        let schema = json!({
            "$schema": DRAFT7,
            "properties": {"x": {"$ref": "http://e/c#/$defs/b", "type": "string"}},
            "definitions": {
                "c": {
                    "$schema": DRAFT2020,
                    "$id": "http://e/c",
                    "$defs": {"a": {"type": "string"}, "b": {"$ref": "#/$defs/a"}}
                }
            }
        });
        let expected: Found = Vec::new();
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_restates_a_number_written_another_way() {
        let schema: serde_json::Value = serde_json::from_str(
            r##"{
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {
                    "same": {"$ref": "#/definitions/a", "minimum": 1.0, "enum": [2, {"b": 3.0}]},
                    "different": {"$ref": "#/definitions/a", "minimum": 1.5}
                },
                "definitions": {"a": {"minimum": 1, "enum": [2.0, {"b": 3}]}}
            }"##,
        )
        .expect("JSON");
        let expected: Found = pairs(&[("/properties/different/minimum", "ignored-ref-sibling")]);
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
    fn schemas_that_extend_one_base_are_each_left_with_their_own_names() {
        let schema = json!({
            "properties": {
                "a": {
                    "$ref": "#/$defs/base",
                    "required": ["id", "x", "y"],
                    "unevaluatedProperties": false
                },
                "b": {
                    "$ref": "#/$defs/base",
                    "properties": {"x": {}},
                    "required": ["x", "z", "p-1"],
                    "unevaluatedProperties": false
                }
            },
            "$defs": {
                "base": {
                    "allOf": [{"$ref": "#/$defs/id"}],
                    "properties": {"y": {}},
                    "patternProperties": {"^p-": {}}
                },
                "id": {"properties": {"id": {}}, "anyOf": [{"$ref": "#/$defs/base"}]}
            }
        });
        let expected: Found = pairs(&[
            ("/properties/a/required/1", "required-unevaluated"),
            ("/properties/b/required/1", "required-unevaluated"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_is_left_with_what_neither_its_own_nor_its_shared_targets_evaluate() {
        let schema = json!({
            "properties": {
                "a": {
                    "allOf": [{"$ref": "#/$defs/base"}, {"$ref": "#/$defs/onlyA"}],
                    "required": ["id", "a", "b", "z"],
                    "unevaluatedProperties": false
                },
                "b": {
                    "allOf": [{"$ref": "#/$defs/onlyB"}, {"$ref": "#/$defs/base"}],
                    "required": ["id", "a", "b", "z"],
                    "unevaluatedProperties": false
                },
                "unsure": {
                    "allOf": [{"$ref": "#/$defs/base"}, {"$ref": "other.json"}],
                    "required": ["z"],
                    "unevaluatedProperties": false
                },
                "unsureBehindARef": {
                    "allOf": [{"$ref": "#/$defs/base"}, {"$ref": "#/$defs/unsure"}],
                    "required": ["z"],
                    "unevaluatedProperties": false
                }
            },
            "$defs": {
                "base": {"properties": {"id": {}}},
                "onlyA": {"properties": {"a": {}}},
                "onlyB": {"properties": {"b": {}}},
                "unsure": {"$ref": "other.json"}
            }
        });
        let expected: Found = pairs(&[
            ("/properties/a/required/2", "required-unevaluated"),
            ("/properties/a/required/3", "required-unevaluated"),
            ("/properties/b/required/1", "required-unevaluated"),
            ("/properties/b/required/3", "required-unevaluated"),
        ]);
        let actual: Found = found(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn targets_schemas_share_are_read_once_and_the_others_with_one_another() {
        let targets: Vec<Map<String, Value>> = vec![Map::new(); 4];
        let [base, a, a2, b] = targets.as_slice() else {
            panic!("four targets");
        };
        let index_of = |target: &Map<String, Value>| {
            targets.iter().position(|other| std::ptr::eq(other, target))
        };
        let expected: Vec<(Vec<Option<usize>>, Vec<usize>)> = vec![
            (vec![Some(0)], vec![0, 1, 2]),
            (vec![Some(1), Some(2)], vec![0]),
            (vec![Some(3)], vec![1]),
        ];
        let mut actual: Vec<(Vec<Option<usize>>, Vec<usize>)> = asked_together(vec![
            vec![a2, base, a, a],
            vec![b, base],
            vec![base],
            vec![],
        ])
        .into_iter()
        .map(|asked: Asked<'_>| {
            (
                asked.targets.into_iter().map(index_of).collect(),
                asked.askers,
            )
        })
        .collect();
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_base_that_evaluates_the_rest_hides_the_required_property_except_from_itself() {
        let schema = json!({
            "allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}],
            "$defs": {
                "a": {
                    "anyOf": [{"$ref": "#/$defs/a"}, {}],
                    "required": ["x"],
                    "unevaluatedProperties": false
                },
                "b": {
                    "$ref": "#/$defs/a",
                    "required": ["y"],
                    "unevaluatedProperties": false
                }
            }
        });
        let expected: Found = pairs(&[("/$defs/a/required/0", "required-unevaluated")]);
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

    /// Names only some drafts give a format, for a string where the draft has them.
    #[test]
    fn a_format_only_some_drafts_name_never_applies_to_an_integer_there() {
        let names: [&str; 4] = ["color", "host-name", "ip-address", "uriref"];
        let early: Vec<&str> = vec!["color", "ip-address"];
        let expected: Vec<(&str, Vec<&str>)> = vec![
            ("draft-00", early.clone()),
            ("draft-01", early.clone()),
            ("draft-02", early),
            ("draft-03", vec!["color", "host-name", "ip-address"]),
            ("draft-04", Vec::new()),
            ("draft-05", vec!["uriref"]),
            ("draft-06", Vec::new()),
        ];
        let actual: Vec<(&str, Vec<&str>)> = expected
            .iter()
            .map(|(draft, _)| {
                let reported: Vec<&str> = names
                    .into_iter()
                    .filter(|name| {
                        let schema: Value = json!({
                            "$schema": format!("http://json-schema.org/{draft}/schema#"),
                            "type": "integer",
                            "format": name
                        });
                        found(&schema)
                            .iter()
                            .any(|(_, rule)| *rule == "inapplicable-format")
                    })
                    .collect();
                (*draft, reported)
            })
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
