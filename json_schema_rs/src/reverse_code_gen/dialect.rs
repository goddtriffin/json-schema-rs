//! Converting a schema built as 2020-12 into the target dialect.
//!
//! The generator builds every document as 2020-12. For any other target one pass walks the
//! document (an explicit stack, so depth cannot overflow) and rewrites each schema object in
//! place. Every rewrite is exact: a construct the target cannot express is reported as a
//! [`ReverseCodeGenError::UnrepresentableKeyword`] and left as it was, never approximated.
//! An embedded resource whose `$schema` names another draft is read, and converted, in that
//! draft ([`Source`]). Subschemas are found through the source draft's keyword table and the
//! target's own (draft 4 to 2019-09 keep `additionalItems`, `dependencies` and `definitions`
//! there), so hand-written schemas that reach the generator are converted too. The result is JSON: the typed model holds the
//! 2020-12 form, and the converted document is kept beside it (see `GeneratedSchema`).

use super::error::ReverseCodeGenError;
use super::settings::TargetDialect;
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::{Dialect, ExclusiveBounds, RefSiblings, SpecVersion, SubschemaPosition};
use crate::number::{cmp_num, json_equal};
use serde_json::{Map, Number, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// The keywords of an `OpenAPI` 3.0 Schema Object that this converter writes or keeps: draft-04's
/// subset plus `nullable`, `readOnly`, `writeOnly`, `example`, `deprecated`, `discriminator`,
/// `xml` and `externalDocs`. `OpenAPI` 3.0 forbids any other key but `x-` extensions.
const OPENAPI_30_KEYWORDS: &[&str] = &[
    "$ref",
    "additionalProperties",
    "allOf",
    "anyOf",
    "default",
    "deprecated",
    "description",
    "discriminator",
    "enum",
    "example",
    "exclusiveMaximum",
    "externalDocs",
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
    "nullable",
    "oneOf",
    "pattern",
    "properties",
    "readOnly",
    "required",
    "title",
    "type",
    "uniqueItems",
    "writeOnly",
    "xml",
];

/// Keywords that only annotate: a draft that does not define them ignores them without losing
/// any assertion, so drafts 4 to 7 keep them as unknown keywords.
const ANNOTATIONS: &[&str] = &[
    "$comment",
    "contentEncoding",
    "contentMediaType",
    "deprecated",
    "examples",
    "readOnly",
    "writeOnly",
];

/// Whether `target` defines `keyword`: it is in the target draft's keyword table, or in the
/// `OpenAPI` 3.0 Schema Object's.
pub(super) fn defines(target: TargetDialect, keyword: &str) -> bool {
    match target.spec_version() {
        Some(version) => Dialect::for_spec_version(version)
            .keyword(keyword)
            .is_some(),
        None => OPENAPI_30_KEYWORDS.contains(&keyword),
    }
}

/// The dialect a schema's keywords are written in, before the conversion: the 2020-12 model, or
/// the draft that the `$schema` of an embedded resource names (for every draft the converter
/// writes, read the same way by [`super::ref_tails`]).
#[derive(Clone, Copy)]
pub(super) struct Source {
    pub(super) dialect: Dialect,
    /// Whether it is the model itself, not an embedded `$schema` (2020-12 included).
    model: bool,
}

impl Source {
    /// The model's source: 2020-12, the dialect the generator builds in.
    pub(super) fn model() -> Self {
        Source {
            dialect: Dialect::default(),
            model: true,
        }
    }

    /// The source of `map`, a schema below the document root, when its own `$schema` switches
    /// it: one that names draft 4, 6, 7, 2019-09 or 2020-12, for a draft-4-to-2019-09 target
    /// (`OpenAPI` 3.0 reports the `$schema` instead). None when `map` is read in the enclosing
    /// dialect: no `$schema`, or one that names no draft the converter reads, which a 2019-09
    /// target keeps and an older one reports.
    pub(super) fn of(target: TargetDialect, map: &Map<String, Value>) -> Option<Self> {
        if !matches!(
            target,
            TargetDialect::Draft04
                | TargetDialect::Draft06
                | TargetDialect::Draft07
                | TargetDialect::Draft201909
        ) {
            return None;
        }
        let version: SpecVersion = map
            .get("$schema")
            .and_then(Value::as_str)
            .and_then(SpecVersion::from_schema_uri)
            .filter(|version: &SpecVersion| {
                matches!(
                    version,
                    SpecVersion::Draft04
                        | SpecVersion::Draft06
                        | SpecVersion::Draft07
                        | SpecVersion::Draft201909
                        | SpecVersion::Draft202012
                )
            })?;
        Some(Source {
            dialect: Dialect::for_spec_version(version),
            model: false,
        })
    }

    /// Whether `target` reads a schema of this source as written, so it is kept: a 2019-09
    /// document reads an embedded resource by its own `$schema`, and any target reads its own
    /// draft. Every other source is converted from its draft to the target's.
    pub(super) fn as_written(self, target: TargetDialect) -> bool {
        match target {
            TargetDialect::Draft201909 => !self.model,
            TargetDialect::Draft04 | TargetDialect::Draft06 | TargetDialect::Draft07 => {
                target.spec_version() == Some(self.dialect.spec_version)
            }
            TargetDialect::Draft202012 | TargetDialect::OpenApi30 | TargetDialect::OpenApi31 => {
                false
            }
        }
    }
}

/// A schema the walk still has to convert.
struct Work<'a> {
    node: &'a mut Value,
    /// Index of the node's JSON Pointer in [`Converter::pointers`].
    at: usize,
    /// Whether the position accepts a boolean schema in every dialect
    /// (`additionalProperties`, `additionalItems`).
    boolean_ok: bool,
    /// Whether this node's own keywords were converted already (a branch split off a multi-type
    /// schema), so only its subschemas remain.
    converted: bool,
    /// Whether this is the document root, whose `$schema` the generator sets itself.
    root: bool,
    /// The dialect of the schema the node sits in: its own `$schema` may switch it.
    source: Source,
}

/// The schema object [`Converter::convert_keywords`] converts: its entry in
/// [`Converter::pointers`], whether it is the document root, its source dialect, and the
/// dialect of the schema it sits in when its own `$schema` switched it (that schema reads its
/// identifier).
#[derive(Clone, Copy)]
struct Place {
    at: usize,
    root: bool,
    source: Source,
    enclosing: Option<Dialect>,
}

/// Converts schemas built as 2020-12 into `target`, collecting every keyword it cannot express.
pub(super) struct Converter<'a> {
    target: TargetDialect,
    /// The JSON Pointer of every schema reached, as its parent's index and its last token (the
    /// first entry holds the whole pointer of the schema the walk started at). A pointer is
    /// built only when an error names it, so the walk costs no string per level of nesting.
    pointers: Vec<(usize, String)>,
    errors: &'a mut Vec<ReverseCodeGenError>,
    /// The target's own keyword table, for the keywords 2020-12 lacks (`additionalItems`,
    /// `dependencies`, `definitions`); none for `OpenAPI` 3.0, whose Schema Object has none of
    /// them.
    target_table: Option<Dialect>,
    /// Whether the document root gets keywords beside it after the conversion (`$schema`,
    /// definitions), which a root `$ref` must not sit next to before 2019-09.
    root_siblings: bool,
}

impl<'a> Converter<'a> {
    pub(super) fn new(target: TargetDialect, errors: &'a mut Vec<ReverseCodeGenError>) -> Self {
        Converter {
            target,
            pointers: Vec::new(),
            errors,
            target_table: target.spec_version().map(Dialect::for_spec_version),
            root_siblings: false,
        }
    }

    /// Marks that the document root gets keywords beside it after the conversion.
    pub(super) fn with_root_siblings(mut self, root_siblings: bool) -> Self {
        self.root_siblings = root_siblings;
        self
    }

    /// Converts one schema, located at `pointer` in the generated document, to the target
    /// dialect. `root` marks the document root. Its refs are already written as they read after
    /// the conversion (see [`super::ref_tails`]).
    pub(super) fn convert(&mut self, mut value: Value, pointer: &str, root: bool) -> Value {
        self.convert_value(&mut value, pointer, root);
        value
    }

    /// [`Converter::convert`] in place.
    fn convert_value(&mut self, value: &mut Value, pointer: &str, root: bool) {
        self.pointers.clear();
        self.pointers.push((0, pointer.to_string()));
        let mut stack: Vec<Work<'_>> = vec![Work {
            node: value,
            at: 0,
            boolean_ok: false,
            converted: false,
            root,
            source: Source::model(),
        }];
        while let Some(work) = stack.pop() {
            let Work {
                node,
                at,
                boolean_ok,
                converted,
                root,
                source,
            } = work;
            if let Value::Bool(value) = node {
                // Draft 4 and OpenAPI 3.0 have no boolean schemas, except where a keyword takes
                // a boolean in place of a schema.
                if !boolean_ok && self.no_boolean_schemas() {
                    *node = if *value {
                        Value::Object(Map::new())
                    } else {
                        let mut not: Map<String, Value> = Map::new();
                        not.insert("not".to_string(), Value::Object(Map::new()));
                        Value::Object(not)
                    };
                }
                continue;
            }
            let Value::Object(map) = node else {
                continue;
            };
            // An embedded resource reads its keywords by its own `$schema`; its identifier is
            // still read by the schema it sits in.
            let (source, enclosing): (Source, Option<Dialect>) = match (!root && !converted)
                .then(|| Source::of(self.target, map))
                .flatten()
            {
                Some(own) => (own, Some(source.dialect)),
                None => (source, None),
            };
            let split: bool = !converted
                && self.convert_keywords(
                    map,
                    Place {
                        at,
                        root,
                        source,
                        enclosing,
                    },
                );
            if split {
                if let Some(Value::Array(branches)) = map.get_mut("anyOf") {
                    let any_of: usize = self.child(at, "anyOf");
                    for (index, branch) in branches.iter_mut().enumerate() {
                        stack.push(Work {
                            node: branch,
                            at: self.child(any_of, &index.to_string()),
                            boolean_ok: false,
                            converted: true,
                            root: false,
                            source,
                        });
                    }
                }
            } else {
                let parent: Parent = Parent {
                    at,
                    target_table: self.target_table,
                    source,
                };
                push_subschemas(map, parent, &mut self.pointers, &mut stack);
            }
        }
    }

    fn no_boolean_schemas(&self) -> bool {
        matches!(
            self.target,
            TargetDialect::Draft04 | TargetDialect::OpenApi30
        )
    }

    /// The pointer entry of the child of `parent` at `token` (unescaped).
    fn child(&mut self, parent: usize, token: &str) -> usize {
        self.pointers.push((parent, escape(token)));
        self.pointers.len() - 1
    }

    /// The JSON Pointer of the entry `at`.
    fn pointer(&self, at: usize) -> String {
        let mut tokens: Vec<&str> = Vec::new();
        let mut current: usize = at;
        while current != 0 {
            let (parent, token): &(usize, String) = &self.pointers[current];
            tokens.push(token);
            current = *parent;
        }
        let mut pointer: String = self.pointers[0].1.clone();
        for token in tokens.into_iter().rev() {
            pointer.push('/');
            pointer.push_str(token);
        }
        pointer
    }

    fn report(&mut self, keyword: &str, at: usize) {
        let pointer: String = self.pointer(at);
        self.errors
            .push(ReverseCodeGenError::UnrepresentableKeyword {
                dialect: self.target,
                keyword: keyword.to_string(),
                pointer,
            });
    }

    /// Renames the identifier `keywords` of one schema object to the target's spelling: draft
    /// 4 spells `$id` as `id`, and later drafts spell its `id` as `$id`. One that would collide
    /// with an identifier already there is reported and kept.
    fn rename_ids(
        &mut self,
        map: &mut Map<String, Value>,
        keywords: &[Option<&'static str>],
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        let target_id: &str = match self.target {
            TargetDialect::Draft04 => "id",
            TargetDialect::Draft06 | TargetDialect::Draft07 => "$id",
            _ => return,
        };
        for keyword in keywords.iter().copied().flatten() {
            if keyword == target_id || reported.contains(keyword) {
                continue;
            }
            let Some(id) = map.remove(keyword) else {
                continue;
            };
            if map.contains_key(target_id) {
                map.insert(keyword.to_string(), id);
                self.report(keyword, at);
                reported.insert(keyword.to_string());
            } else {
                map.insert(target_id.to_string(), id);
            }
        }
    }

    /// Whether the target defines `keyword`.
    fn target_defines(&self, keyword: &str) -> bool {
        defines(self.target, keyword)
    }

    /// Rewrites the keywords of one schema object, read in `place.source`, into the target.
    /// Returns whether it was split into an `anyOf` of single-type branches (`OpenAPI` 3.0).
    #[expect(
        clippy::too_many_lines,
        reason = "one block per construct, in the order the table in design.md lists them"
    )]
    fn convert_keywords(&mut self, map: &mut Map<String, Value>, place: Place) -> bool {
        let Place {
            at,
            root,
            source,
            enclosing,
        } = place;
        let target: TargetDialect = self.target;
        let mut reported: BTreeSet<String> = BTreeSet::new();
        let is_draft_4_to_7: bool = matches!(
            target,
            TargetDialect::Draft04 | TargetDialect::Draft06 | TargetDialect::Draft07
        );
        let is_openapi_30: bool = target == TargetDialect::OpenApi30;
        let ignores_ref_siblings: bool = is_draft_4_to_7 || is_openapi_30;
        let as_written: bool = source.as_written(target);
        let dialect: Dialect = source.dialect;
        let defines = |keyword: &str| -> bool { dialect.keyword(keyword).is_some() };

        // `$schema` below the root names the dialect of an embedded resource. 2019-09 reads
        // it, and any target reads its own draft; a resource converted from another draft
        // reads as the target's, so it drops its `$schema` (drafts 6 and 7 forbid one in a
        // subschema). One that names no draft the converter reads is kept by 2019-09 alone.
        if !root && map.contains_key("$schema") {
            if enclosing.is_some() && !as_written {
                map.remove("$schema");
            } else if enclosing.is_none() && target != TargetDialect::Draft201909 {
                self.report("$schema", at);
            }
            reported.insert("$schema".to_string());
        }

        // The identifier of the resource: its draft's keyword, and at an embedded resource's
        // root the one the schema it sits in reads too. A resource kept as written still sits
        // in a schema of the target, which reads its identifier in the target's spelling.
        let ids: [Option<&'static str>; 2] = [
            Some(dialect.id_keyword()),
            enclosing.map(|enclosing: Dialect| enclosing.id_keyword()),
        ];
        // A keyword the source draft does not define, which it ignores, would assert in the
        // target. The model keeps its existing reading (`additionalItems` and `dependencies`
        // read as hand-written there), so only an embedded resource is checked. It is
        // taken before the identifier renames below.
        let undefined: Vec<String> = if source.model || as_written {
            Vec::new()
        } else {
            map.keys()
                .filter(|key| {
                    !defines(key)
                        && self.target_defines(key)
                        && !ANNOTATIONS.contains(&key.as_str())
                        && !ids.contains(&Some(key.as_str()))
                        // 2020-12's array form is `prefixItems`, whose rename handles it.
                        && (key.as_str() != "additionalItems" || !defines("prefixItems"))
                })
                .cloned()
                .collect()
        };
        if as_written {
            self.rename_ids(map, &ids[1..], at, &mut reported);
            return false;
        }

        // Definitions live in `definitions` before 2019-09 (refs to them were rewritten before
        // the walk, see `super::ref_tails`).
        if is_draft_4_to_7
            && defines("$defs")
            && let Some(defs) = map.remove("$defs")
        {
            match (map.get_mut("definitions"), defs) {
                (None, defs) => {
                    map.insert("definitions".to_string(), defs);
                }
                (Some(Value::Object(existing)), Value::Object(defs))
                    if defs.keys().all(|key| !existing.contains_key(key)) =>
                {
                    existing.extend(defs);
                }
                (Some(_), defs) => {
                    map.insert("$defs".to_string(), defs);
                    self.report("$defs", at);
                    reported.insert("$defs".to_string());
                }
            }
        } else if is_openapi_30 && map.contains_key("$defs") {
            self.report("$defs", at);
            reported.insert("$defs".to_string());
        }

        // `$ref` siblings are ignored before 2019-09: the reference goes into an `allOf`. A
        // source that ignores them too keeps them as they are.
        if ignores_ref_siblings
            && dialect.ref_siblings == RefSiblings::Evaluated
            && (map.len() > 1 || (root && self.root_siblings))
            && let Some(reference) = map.remove("$ref")
        {
            let mut wrapped: Map<String, Value> = Map::new();
            wrapped.insert("$ref".to_string(), reference);
            match map.get_mut("allOf") {
                Some(Value::Array(items)) => items.push(Value::Object(wrapped)),
                Some(_) => {
                    // A malformed `allOf` has no place for the reference.
                    map.insert(
                        "$ref".to_string(),
                        wrapped.remove("$ref").unwrap_or_default(),
                    );
                    self.report("allOf", at);
                    reported.insert("allOf".to_string());
                }
                None => {
                    map.insert(
                        "allOf".to_string(),
                        Value::Array(vec![Value::Object(wrapped)]),
                    );
                }
            }
        }

        // Before 2019-09 a plain-name anchor is the fragment of `$id` (`super::anchors`).
        if is_draft_4_to_7
            && defines("$anchor")
            && let Some(anchor) = map.remove("$anchor")
        {
            if let Some(id) = id_with_anchor(map.get("$id"), &anchor) {
                map.insert("$id".to_string(), Value::String(id));
            } else {
                map.insert("$anchor".to_string(), anchor);
                self.report("$anchor", at);
                reported.insert("$anchor".to_string());
            }
        }
        self.rename_ids(map, &ids, at, &mut reported);

        // 2020-12's `prefixItems` is the array form of `items` before it, and its `items`
        // is `additionalItems`. An `additionalItems` beside it (no keyword in 2020-12) has no
        // place left.
        if target != TargetDialect::Draft202012
            && target != TargetDialect::OpenApi31
            && defines("prefixItems")
            && let Some(prefix) = map.remove("prefixItems")
        {
            if is_openapi_30 || map.contains_key("additionalItems") {
                map.insert("prefixItems".to_string(), prefix);
                self.report("prefixItems", at);
                reported.insert("prefixItems".to_string());
            } else {
                let rest: Option<Value> = map.remove("items");
                map.insert("items".to_string(), prefix);
                if let Some(rest) = rest {
                    map.insert("additionalItems".to_string(), rest);
                }
            }
        }
        if is_openapi_30 && matches!(map.get("items"), Some(Value::Array(_))) {
            self.report("items", at);
            reported.insert("items".to_string());
        }

        if target == TargetDialect::Draft04 || is_openapi_30 {
            Self::convert_const(map);
            convert_bound(map, "minimum", "exclusiveMinimum", Ordering::Greater);
            convert_bound(map, "maximum", "exclusiveMaximum", Ordering::Less);
        } else if is_draft_4_to_7 && dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier {
            for (inclusive, exclusive) in [
                ("minimum", "exclusiveMinimum"),
                ("maximum", "exclusiveMaximum"),
            ] {
                if !numeric_bound(map, inclusive, exclusive) {
                    self.report(exclusive, at);
                    reported.insert(exclusive.to_string());
                }
            }
        }

        if is_draft_4_to_7 && defines("dependentSchemas") {
            self.convert_dependent(map, at, &mut reported);
        }

        if is_openapi_30 && let Some(Value::Array(examples)) = map.get("examples") {
            if examples.len() == 1 && !map.contains_key("example") {
                if let Some(Value::Array(mut examples)) = map.remove("examples") {
                    let example: Value = examples.remove(0);
                    map.insert("example".to_string(), example);
                }
            } else {
                self.report("examples", at);
            }
            reported.insert("examples".to_string());
        }

        // Every other keyword the source defines must exist in the target, or only annotate
        // (and `OpenAPI` 3.0 has no unknown keywords at all).
        let missing: Vec<String> = map
            .keys()
            .filter(|key| {
                let annotation: bool = is_draft_4_to_7 && ANNOTATIONS.contains(&key.as_str());
                // `OpenAPI` 3.0 forbids every key but its own and `x-` extensions; the drafts
                // ignore a keyword they do not define, so only the ones the source defines can
                // change a verdict.
                let known: bool = if is_openapi_30 {
                    !key.starts_with("x-")
                } else {
                    defines(key)
                };
                !reported.contains(key.as_str())
                    && known
                    && !self.target_defines(key)
                    && !annotation
            })
            .cloned()
            .collect();
        for keyword in missing {
            self.report(&keyword, at);
        }
        for keyword in undefined {
            if !reported.contains(&keyword) {
                self.report(&keyword, at);
            }
        }

        if is_openapi_30 {
            return self.convert_type(map, at);
        }
        false
    }

    /// `const` is a one-value `enum` in a dialect without it. With an `enum` too, the value
    /// must be one of its members and the `enum` shrinks to it; when it is not, nothing
    /// satisfies the schema, which is `{"not": {}}` (an empty `enum` is invalid in draft 4).
    fn convert_const(map: &mut Map<String, Value>) {
        let Some(value) = map.remove("const") else {
            return;
        };
        match map.get("enum") {
            Some(Value::Array(members))
                if !members.iter().any(|member| json_equal(member, &value)) =>
            {
                map.remove("enum");
                map.insert("not".to_string(), Value::Object(Map::new()));
            }
            _ => {
                map.insert("enum".to_string(), Value::Array(vec![value]));
            }
        }
    }

    /// `OpenAPI` 3.0 has no `null` type: `null` among the types becomes `nullable: true`, and
    /// several types become an `anyOf` of one single-type schema each. Returns whether the
    /// schema was split.
    fn convert_type(&mut self, map: &mut Map<String, Value>, at: usize) -> bool {
        let types: Vec<String> = match map.get("type") {
            Some(Value::Array(types)) => types
                .iter()
                .filter_map(|ty| ty.as_str().map(str::to_string))
                .collect(),
            Some(Value::String(ty)) => vec![ty.clone()],
            _ => return false,
        };
        let nullable: bool = types.iter().any(|ty| ty == "null");
        let others: Vec<&String> = types.iter().filter(|ty| *ty != "null").collect();
        match others.as_slice() {
            [] if nullable && matches!(map.get("enum"), None | Some(Value::Array(_))) => {
                // The `OpenAPI` 3.0.3 idiom: `null` is the only member of the `enum`. Only
                // `null` satisfies `type: null`, so an `enum` keeps just its null members; with
                // none, nothing satisfies the schema, which is `{"not": {}}`.
                map.remove("type");
                let has_null: bool = match map.get("enum") {
                    Some(Value::Array(members)) => members.iter().any(Value::is_null),
                    _ => true,
                };
                if has_null {
                    map.insert("nullable".to_string(), Value::Bool(true));
                    map.insert("enum".to_string(), Value::Array(vec![Value::Null]));
                } else {
                    map.remove("enum");
                    map.insert("not".to_string(), Value::Object(Map::new()));
                }
                false
            }
            [] => {
                self.report("type", at);
                false
            }
            [single] => {
                map.insert("type".to_string(), Value::String((*single).clone()));
                if nullable {
                    map.insert("nullable".to_string(), Value::Bool(true));
                }
                false
            }
            several => {
                let branches: Vec<Value> = several
                    .iter()
                    .map(|ty| {
                        let mut branch: Map<String, Value> = map.clone();
                        branch.insert("type".to_string(), Value::String((*ty).clone()));
                        if nullable {
                            branch.insert("nullable".to_string(), Value::Bool(true));
                        }
                        Value::Object(branch)
                    })
                    .collect();
                map.clear();
                map.insert("anyOf".to_string(), Value::Array(branches));
                true
            }
        }
    }
}

/// Draft 4's boolean `exclusive` bound (`exclusiveMinimum` / `exclusiveMaximum`) as the number
/// later drafts write: `true` makes the `inclusive` bound beside it exclusive, and `false`
/// asserts nothing. Returns false, leaving `map` as it was, for any other value: `true` with no
/// numeric bound beside it (which draft 4's metaschema forbids), or a value that is no boolean.
fn numeric_bound(map: &mut Map<String, Value>, inclusive: &str, exclusive: &str) -> bool {
    match (map.get(exclusive), map.get(inclusive)) {
        (None, _) => true,
        (Some(Value::Bool(false)), _) => {
            map.remove(exclusive);
            true
        }
        (Some(Value::Bool(true)), Some(Value::Number(_))) => {
            if let Some(bound) = map.remove(inclusive) {
                map.insert(exclusive.to_string(), bound);
            }
            true
        }
        _ => false,
    }
}

/// Draft 4's `exclusiveMinimum` / `exclusiveMaximum` is a boolean that makes `minimum` /
/// `maximum` exclusive. A numeric exclusive bound `e` and an inclusive bound `b` together keep
/// the tighter: `b` alone when it is `tighter` than `e` (strictly), else `e` exclusive.
fn convert_bound(
    map: &mut Map<String, Value>,
    inclusive: &str,
    exclusive: &str,
    tighter: Ordering,
) {
    let Some(Value::Number(bound)) = map.get(exclusive) else {
        return;
    };
    let bound: Number = bound.clone();
    map.remove(exclusive);
    if let Some(Value::Number(existing)) = map.get(inclusive)
        && cmp_num(existing, &bound) == tighter
    {
        return;
    }
    map.insert(inclusive.to_string(), Value::Number(bound));
    map.insert(exclusive.to_string(), Value::Bool(true));
}

impl Converter<'_> {
    /// `dependentRequired` and `dependentSchemas` are `dependencies` before 2019-09. A property
    /// that both name (or that `dependencies` already names) needs both: its entries become one
    /// `allOf` of schemas. A keyword that is not an object has no entries to move: it is
    /// reported and the schema is left as it was.
    fn convert_dependent(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        if !map.contains_key("dependentRequired") && !map.contains_key("dependentSchemas") {
            return;
        }
        let mut malformed: bool = false;
        for keyword in ["dependentRequired", "dependentSchemas", "dependencies"] {
            if matches!(map.get(keyword), Some(value) if !value.is_object()) {
                self.report(keyword, at);
                reported.insert(keyword.to_string());
                malformed = true;
            }
        }
        if malformed {
            return;
        }
        let required: Option<Value> = map.remove("dependentRequired");
        let schemas: Option<Value> = map.remove("dependentSchemas");
        let mut dependencies: Map<String, Value> = match map.remove("dependencies") {
            Some(Value::Object(existing)) => existing,
            _ => Map::new(),
        };
        let mut parts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for entries in [required, schemas].into_iter().flatten() {
            if let Value::Object(entries) = entries {
                for (property, entry) in entries {
                    parts.entry(property).or_default().push(entry);
                }
            }
        }
        for (property, mut entries) in parts {
            if let Some(existing) = dependencies.remove(&property) {
                entries.insert(0, existing);
            }
            let merged: Value = if entries.len() == 1 {
                entries.remove(0)
            } else {
                let all_of: Vec<Value> = entries.into_iter().map(as_schema).collect();
                let mut merged: Map<String, Value> = Map::new();
                merged.insert("allOf".to_string(), Value::Array(all_of));
                Value::Object(merged)
            };
            dependencies.insert(property, merged);
        }
        map.insert("dependencies".to_string(), Value::Object(dependencies));
    }
}

/// A `dependencies` entry as a schema: a list of property names is `{"required": [...]}`.
fn as_schema(entry: Value) -> Value {
    if let Value::Array(_) = entry {
        let mut schema: Map<String, Value> = Map::new();
        schema.insert("required".to_string(), entry);
        Value::Object(schema)
    } else {
        entry
    }
}

/// The schema whose subschemas [`push_subschemas`] pushes: its own entry in `pointers`, the
/// target's keyword table, and its source dialect ([`Work::source`]).
#[derive(Clone, Copy)]
struct Parent {
    at: usize,
    target_table: Option<Dialect>,
    source: Source,
}

/// Pushes the schemas `map`'s keywords hold, per the source's keyword table, then the target's
/// (the conversion writes `additionalItems`, which 2020-12 lacks). Each pushed schema gets an
/// entry of its own in `pointers`, below `parent`'s.
fn push_subschemas<'a>(
    map: &'a mut Map<String, Value>,
    parent: Parent,
    pointers: &mut Vec<(usize, String)>,
    stack: &mut Vec<Work<'a>>,
) {
    let Parent {
        at,
        target_table,
        source,
    } = parent;
    let table: Dialect = source.dialect;
    let mut child = |parent: usize, token: &str| -> usize {
        pointers.push((parent, escape(token)));
        pointers.len() - 1
    };
    for (key, value) in map.iter_mut() {
        let Some(position) = table
            .keyword(key)
            .and_then(|keyword| keyword.subschemas)
            .or_else(|| {
                target_table?
                    .keyword(key)
                    .and_then(|keyword| keyword.subschemas)
            })
        else {
            continue;
        };
        let boolean_ok: bool = key == "additionalProperties" || key == "additionalItems";
        let holds_list: bool = matches!(
            position,
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray
        ) || key == "items";
        let single: bool = matches!(
            position,
            SubschemaPosition::Single | SubschemaPosition::SingleOrArray
        );
        let is_list: bool = holds_list && matches!(value, Value::Array(_));
        let is_map: bool = position == SubschemaPosition::Map && matches!(value, Value::Object(_));
        if is_list {
            if let Value::Array(items) = value {
                let here: usize = child(at, key);
                for (index, item) in items.iter_mut().enumerate() {
                    stack.push(Work {
                        node: item,
                        at: child(here, &index.to_string()),
                        boolean_ok: false,
                        converted: false,
                        root: false,
                        source,
                    });
                }
            }
        } else if is_map {
            if let Value::Object(entries) = value {
                let here: usize = child(at, key);
                for (name, entry) in entries.iter_mut() {
                    if matches!(entry, Value::Object(_) | Value::Bool(_)) {
                        stack.push(Work {
                            node: entry,
                            at: child(here, name),
                            boolean_ok: false,
                            converted: false,
                            root: false,
                            source,
                        });
                    }
                }
            }
        } else if single && matches!(value, Value::Object(_) | Value::Bool(_)) {
            stack.push(Work {
                node: value,
                at: child(at, key),
                boolean_ok,
                converted: false,
                root: false,
                source,
            });
        }
    }
}

/// The `$id` that declares the plain-name anchor `anchor` before 2019-09, written beside the
/// `$id` `id`: `#a` alone, `https://x/y#a` with a `$id` without a fragment (or an empty one), and
/// `id` itself when its fragment already names the anchor. The name is percent-encoded where a
/// URI fragment needs it (`ä` is `#%C3%A4`), which the registry decodes back. None when there is
/// no such `$id`: `anchor` is no name (not a string, empty, or a JSON Pointer such as `/a`), or
/// `id` is not a string or has a fragment that names something else.
fn id_with_anchor(id: Option<&Value>, anchor: &Value) -> Option<String> {
    let name: &str = anchor
        .as_str()
        .filter(|name| !name.is_empty() && !name.starts_with('/'))?;
    let resource: &str = match id {
        None => "",
        Some(Value::String(id)) => match id.split_once('#') {
            None => id,
            Some((resource, "")) => resource,
            Some((_, fragment)) => {
                return (fragment_to_pointer(fragment).as_deref() == Some(name))
                    .then(|| id.clone());
            }
        },
        Some(_) => return None,
    };
    Some(format!("{resource}#{}", pointer_to_fragment(name)))
}

/// A JSON Pointer reference token (RFC 6901 §3).
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `input` converted to `target` (its refs first, as the generator does), or the keywords
    /// it could not express.
    fn converted(target: TargetDialect, input: Value) -> Result<Value, Vec<ReverseCodeGenError>> {
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        let mut value: Value = input;
        super::super::ref_tails::convert_ref_tails(
            target,
            target.default_definitions_path(),
            &mut value,
            &mut [],
        );
        Converter::new(target, &mut errors).convert_value(&mut value, "", false);
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(errors)
        }
    }

    fn unrepresentable(
        dialect: TargetDialect,
        keyword: &str,
        pointer: &str,
    ) -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect,
            keyword: keyword.to_string(),
            pointer: pointer.to_string(),
        }
    }

    #[test]
    fn defs_become_definitions_with_their_refs_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {"$ref": "#/definitions/A"}},
            "definitions": {"A": {"type": "string"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "properties": {"a": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {"type": "string"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_refs_keep_their_percent_encoding_and_read_an_encoded_container_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {
                "a": {"$ref": "#/definitions/A%20B"},
                "b": {"$ref": "#/definitions/A%20B/properties/x%20y"},
                "c": {"$ref": "#/definitions/A%20B"}
            },
            "definitions": {"A B": {"properties": {"x y": {"type": "string"}}}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "properties": {
                    "a": {"$ref": "#/$defs/A%20B"},
                    "b": {"$ref": "#/$defs/A%20B/properties/x%20y"},
                    "c": {"$ref": "#/%24defs/A B"}
                },
                "$defs": {"A B": {"properties": {"x y": {"type": "string"}}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {"$ref": "#/$defs/A"}},
            "$defs": {"A": {"type": "string"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "properties": {"a": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {"type": "string"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_colliding_with_definitions_are_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::Draft07, "$defs", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"A": true}, "definitions": {"A": false}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_move_beside_an_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"$ref": "#/definitions/A"}],
            "deprecated": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$ref": "#/$defs/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_join_an_existing_all_of() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"minimum": 1}, {"$ref": "#/definitions/A"}],
            "title": "T"
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$ref": "#/$defs/A", "allOf": [{"minimum": 1}], "title": "T"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_lone_ref_stays_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"$ref": "#/definitions/A"}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"$ref": "#/$defs/A"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"$ref": "#/$defs/A", "deprecated": true}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"$ref": "#/$defs/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_are_wrapped_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"$ref": "#/components/schemas/A"}],
            "deprecated": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"$ref": "#/components/schemas/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_is_id_in_draft_04_and_dollar_id_in_draft_06() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"id": "http://x/a.json"})),
            Ok(json!({"$id": "http://x/a.json"})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft04, json!({"$id": "http://x/a.json"})),
            converted(TargetDialect::Draft06, json!({"$id": "http://x/a.json"})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::OpenApi30, "$id", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"$id": "http://x/a.json"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_and_items_become_items_and_additional_items_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}, {"type": "integer"}],
            "additionalItems": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "prefixItems": [{"type": "string"}, {"type": "integer"}],
                "items": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_items_subschemas_are_converted_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}],
            "additionalItems": {"allOf": [{"$ref": "#/definitions/A"}], "enum": [1]}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "prefixItems": [{"type": "string"}],
                "items": {"$ref": "#/$defs/A", "const": 1}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_items_subschemas_are_converted_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}],
            "additionalItems": {"$ref": "#/$defs/A", "items": [{"type": "integer"}]}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "prefixItems": [{"type": "string"}],
                "items": {"$ref": "#/$defs/A", "prefixItems": [{"type": "integer"}]}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_alone_become_items_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"items": [{"type": "string"}]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"prefixItems": [{"type": "string"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_single_schema_items_stays_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"items": {"type": "string"}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"items": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "prefixItems",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"prefixItems": [{"type": "string"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_properties_are_unrepresentable_before_2019_09() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "unevaluatedProperties",
                "",
            )]),
            Err(vec![unrepresentable(
                TargetDialect::OpenApi30,
                "unevaluatedProperties",
                "",
            )]),
            Ok(json!({"unevaluatedProperties": false})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft07,
                json!({"unevaluatedProperties": false}),
            ),
            converted(
                TargetDialect::OpenApi30,
                json!({"unevaluatedProperties": false}),
            ),
            converted(
                TargetDialect::Draft201909,
                json!({"unevaluatedProperties": false}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_is_enum_in_draft_04_and_openapi_30_only() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"enum": [1]})),
            Ok(json!({"enum": [1]})),
            Ok(json!({"const": 1})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft04, json!({"const": 1})),
            converted(TargetDialect::OpenApi30, json!({"const": 1})),
            converted(TargetDialect::Draft06, json!({"const": 1})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_inside_the_enum_narrows_it_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"enum": [2]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"const": 2, "enum": [1, 2, 3]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_outside_the_enum_leaves_no_value_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"not": {}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"const": 4, "enum": [1, 2, 3]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_outside_the_enum_conforms_to_the_draft_04_metaschema() {
        let mut schema: Value = converted(
            TargetDialect::Draft04,
            json!({"const": 4, "enum": [1, 2, 3]}),
        )
        .unwrap_or_default();
        schema["$schema"] = json!("http://json-schema.org/draft-04/schema#");
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_exclusive_bounds_become_boolean_modifiers_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "minimum": 0, "exclusiveMinimum": true,
            "maximum": 10, "exclusiveMaximum": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"exclusiveMinimum": 0, "exclusiveMaximum": 10}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tighter_inclusive_bound_wins_over_the_exclusive_one_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"minimum": 5, "maximum": 5}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"minimum": 5, "exclusiveMinimum": 1, "maximum": 5, "exclusiveMaximum": 9}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tighter_or_equal_exclusive_bound_wins_over_the_inclusive_one_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "minimum": 5, "exclusiveMinimum": true,
            "maximum": 5, "exclusiveMaximum": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"minimum": 5, "exclusiveMinimum": 5, "maximum": 5, "exclusiveMaximum": 5}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_exclusive_bounds_stay_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"exclusiveMinimum": 0}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft06, json!({"exclusiveMinimum": 0}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_subschemas_become_objects_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {}, "b": {"not": {}}},
            "additionalProperties": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "properties": {"a": true, "b": false},
                "additionalProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_subschemas_stay_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"properties": {"a": true, "b": false}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft06,
            json!({"properties": {"a": true, "b": false}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_in_a_type_becomes_nullable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": "string", "nullable": true}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["null", "string"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_types_become_an_any_of_of_single_types_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"type": "integer", "minimum": 1, "nullable": true},
                {"type": "string", "minimum": 1, "nullable": true}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["integer", "string", "null"], "minimum": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_types_without_null_are_not_nullable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [{"type": "integer"}, {"type": "string"}]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["integer", "string"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn subschemas_of_split_branches_are_converted_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"type": "array", "items": {"type": "string", "nullable": true}},
                {"type": "object", "items": {"type": "string", "nullable": true}}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({
                "type": ["array", "object"],
                "items": {"type": ["string", "null"]}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"$ref": "#/components/schemas/A"},
                {"nullable": true, "enum": [null]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"anyOf": [{"$ref": "#/components/schemas/A"}, {"type": "null"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_a_null_enum_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"nullable": true, "enum": [null]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "enum": [null]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_a_null_const_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"nullable": true, "enum": [null]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "const": null}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_a_mixed_enum_keeps_only_the_null_member_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"nullable": true, "enum": [null]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "enum": [1, null, "a"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_an_enum_without_null_matches_nothing_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"not": {}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "enum": [1, "a"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_types_stay_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": ["null", "string"]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, json!({"type": ["null", "string"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_become_dependencies_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "dependencies": {"a": ["b"], "c": {"required": ["d"]}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"c": {"required": ["d"]}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_with_both_dependent_keywords_gets_an_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "dependencies": {"a": {"allOf": [{"required": ["b"]}, {"minProperties": 2}]}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"a": {"minProperties": 2}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_keyword_that_is_not_an_object_is_unrepresentable_in_draft_07() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "dependentRequired",
                "",
            )]),
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "dependentSchemas",
                "",
            )]),
            Err(vec![
                unrepresentable(TargetDialect::Draft07, "dependencies", ""),
                unrepresentable(TargetDialect::Draft07, "dependentRequired", ""),
            ]),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft07, json!({"dependentRequired": 5})),
            converted(TargetDialect::Draft07, json!({"dependentSchemas": []})),
            converted(
                TargetDialect::Draft07,
                json!({"dependentRequired": {"a": ["b"]}, "dependencies": "x"}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"dependentRequired": {"a": ["b"]}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"dependentRequired": {"a": ["b"]}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "dependentRequired",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"dependentRequired": {"a": ["b"]}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_are_kept_in_draft_07_and_deprecated_is_kept_in_openapi_30() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"deprecated": true, "$comment": "c", "examples": [1, 2]})),
            Ok(json!({"deprecated": true})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft04,
                json!({"deprecated": true, "$comment": "c", "examples": [1, 2]}),
            ),
            converted(TargetDialect::OpenApi30, json!({"deprecated": true})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_example_becomes_example_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"example": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"examples": [1]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_examples_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "examples",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"examples": [1, 2]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn comment_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "$comment",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"$comment": "c"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_the_target_lacks_are_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            unrepresentable(TargetDialect::Draft04, "contains", ""),
            unrepresentable(TargetDialect::Draft04, "if", ""),
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"contains": true, "if": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dynamic_references_are_unrepresentable_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft201909,
            "$dynamicRef",
            "/properties/a",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"properties": {"a": {"$dynamicRef": "#node"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn extensions_and_openapi_keywords_pass_through_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"x-note": 1, "discriminator": {"propertyName": "t"}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"x-note": 1, "discriminator": {"propertyName": "t"}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "custom",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"custom": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_passes_through_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"custom": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"custom": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_its_own_schema_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "r.json"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "r.json"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// A resource converted from another draft reads as the target's, so its `$schema` goes.
    #[test]
    fn an_embedded_resource_with_another_schema_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"definitions": {"R": {}}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "$defs": {"R": {"$schema": "https://json-schema.org/draft/2020-12/schema"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_the_target_schema_is_kept_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "definitions": {"R": {"$schema": "http://json-schema.org/draft-07/schema#"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// The embedded `$schema` names the target's draft without its empty fragment, on each of
    /// draft 4, 6 and 7, and is written back as the input spells it.
    #[test]
    fn an_embedded_resource_with_the_target_schema_without_empty_fragment_is_kept_in_drafts_4_to_7()
    {
        let cases: [(TargetDialect, &str); 3] = [
            (
                TargetDialect::Draft04,
                "http://json-schema.org/draft-04/schema",
            ),
            (
                TargetDialect::Draft06,
                "http://json-schema.org/draft-06/schema",
            ),
            (
                TargetDialect::Draft07,
                "http://json-schema.org/draft-07/schema",
            ),
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = cases
            .iter()
            .map(|(_, uri)| Ok(json!({"definitions": {"R": {"$schema": uri}}})))
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = cases
            .iter()
            .map(|(target, uri)| converted(*target, json!({"$defs": {"R": {"$schema": uri}}})))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `https` is not the draft-07 meta-schema's scheme, so it names another dialect.
    #[test]
    fn an_embedded_resource_with_an_https_draft_07_schema_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "$schema",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "https://json-schema.org/draft-07/schema#"}}}),
        );
        assert_eq!(expected, actual);
    }

    // --- an embedded resource converts by its own `$schema` ---

    const DRAFTS: [SpecVersion; 5] = [
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];

    /// The JSON Schema targets. 2020-12 writes the model as it is, so it shows the input.
    const TARGETS: [TargetDialect; 5] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
    ];

    /// The document the generator writes for `target` from the model `body`.
    fn generated(
        target: TargetDialect,
        body: &Value,
    ) -> Result<super::super::GeneratedSchema, Vec<ReverseCodeGenError>> {
        let body: crate::json_schema::JsonSchema =
            serde_json::from_value(body.clone()).expect("a schema");
        super::super::SchemaGenerator::new(super::super::ReverseCodeGenSettings {
            dialect: Some(target),
            ..super::super::ReverseCodeGenSettings::default()
        })
        .into_root_schema(body)
    }

    /// The document the generator writes for `target` from the model `body`, as JSON.
    fn document(target: TargetDialect, body: &Value) -> Result<Value, Vec<ReverseCodeGenError>> {
        generated(target, body).map(|generated: super::super::GeneratedSchema| generated.to_value())
    }

    /// An embedded resource `https://example.com/r.json` written in `draft`: a definition `D`
    /// that its `p` names, an item list, and a plain-name anchor `a`, each in that draft's
    /// spelling. Its identifier is `$id`, which the 2020-12 model around it reads.
    fn resource_in(draft: SpecVersion) -> Value {
        let mut resource: Value = match draft {
            SpecVersion::Draft04 => json!({
                "definitions": {"D": {"type": "integer"}, "A": {"id": "#a", "type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            SpecVersion::Draft06 | SpecVersion::Draft07 => json!({
                "definitions": {"D": {"type": "integer"}, "A": {"$id": "#a", "type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            SpecVersion::Draft201909 => json!({
                "$defs": {"D": {"type": "integer"}, "A": {"$anchor": "a", "type": "string"}},
                "properties": {"p": {"$ref": "#/$defs/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            _ => json!({
                "$defs": {"D": {"type": "integer"}, "A": {"$anchor": "a", "type": "string"}},
                "properties": {"p": {"$ref": "#/$defs/D"}},
                "prefixItems": [{"type": "boolean"}],
                "items": {"type": "null"}
            }),
        };
        if let Value::Object(map) = &mut resource {
            map.insert("$schema".to_string(), json!(draft.schema_uri()));
            map.insert("$id".to_string(), json!("https://example.com/r.json"));
        }
        resource
    }

    /// A model whose `$defs/R` is [`resource_in`] `draft`, named from outside by a pointer
    /// that crosses into it, by its URI and a pointer, and by its URI and anchor.
    fn model_embedding(draft: SpecVersion) -> Value {
        let (defs, first_item): (&str, &str) = match draft {
            SpecVersion::Draft201909 => ("$defs", "items"),
            SpecVersion::Draft202012 => ("$defs", "prefixItems"),
            _ => ("definitions", "items"),
        };
        json!({
            "$defs": {"R": resource_in(draft)},
            "properties": {
                "crossing": {"$ref": format!("#/$defs/R/{defs}/D")},
                "by_uri": {"$ref": format!("https://example.com/r.json#/{first_item}/0")},
                "by_anchor": {"$ref": "https://example.com/r.json#a"}
            }
        })
    }

    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "additionalItems": {
                        "type": "null"
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "additionalItems": {
                        "type": "null"
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "items": {
                        "type": "null"
                    },
                    "prefixItems": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/prefixItems/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "items": {
                        "type": "null"
                    },
                    "prefixItems": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/prefixItems/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    /// Every ref of [`model_embedding`] resolves in the document written for each target, read
    /// as `schema()` gives it and as `to_value()` writes it.
    #[test]
    fn every_ref_into_an_embedded_resource_resolves_in_every_document() {
        let expected: Vec<(Vec<String>, Vec<String>)> =
            vec![(Vec::new(), Vec::new()); DRAFTS.len() * TARGETS.len()];
        let actual: Vec<(Vec<String>, Vec<String>)> = DRAFTS
            .iter()
            .flat_map(|draft: &SpecVersion| {
                let body: Value = model_embedding(*draft);
                TARGETS.iter().map(move |target: &TargetDialect| {
                    let generated: super::super::GeneratedSchema =
                        generated(*target, &body).expect("a document");
                    let schema: Value =
                        serde_json::to_value(generated.schema()).expect("a schema value");
                    (
                        super::super::tests::dangling_refs(&schema),
                        super::super::tests::dangling_refs(&generated.to_value()),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_keeps_its_item_list_and_unknown_prefix_items_in_2019_09() {
        let resource: Value = json!({
            "$id": "https://example.com/a.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "prefixItems": [{"$id": "#p"}],
            "items": [{"$id": "#b"}]
        });
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"$defs": {"A": resource.clone()}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"$defs": {"A": resource}}),
        );
        assert_eq!(expected, actual);
    }

    /// 2020-12's `prefixItems` and `items` become `items` and `additionalItems`, and an
    /// `additionalItems` beside them (no keyword in 2020-12) has no place left.
    #[test]
    fn prefix_items_beside_additional_items_is_unrepresentable_before_2020_12() {
        let schema: Value = json!({
            "prefixItems": [{"type": "string"}],
            "items": {"type": "integer"},
            "additionalItems": {"$id": "#c"}
        });
        let targets: [TargetDialect; 4] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| {
                Err(vec![unrepresentable(
                    *target,
                    "prefixItems",
                    "/properties/a",
                )])
            })
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| {
                converted(*target, json!({"properties": {"a": schema.clone()}}))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_beside_additional_items_in_an_embedded_2020_12_resource_is_unrepresentable_in_draft_07()
     {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "prefixItems",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "prefixItems": [{"type": "string"}],
                "items": {"type": "integer"},
                "additionalItems": {"$id": "#c"}
            }}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_exclusive_minimum_true_becomes_a_numeric_exclusive_minimum_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"definitions": {"R": {"exclusiveMinimum": 1}}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": true}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_exclusive_maximum_true_becomes_a_numeric_exclusive_maximum_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"definitions": {"R": {"exclusiveMaximum": 9}}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft06,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "maximum": 9, "exclusiveMaximum": true}}}),
        );
        assert_eq!(expected, actual);
    }

    /// `false` is draft 4's default: the bound stays inclusive.
    #[test]
    fn a_draft_04_exclusive_minimum_false_is_dropped_beside_its_inclusive_minimum_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"definitions": {"R": {"minimum": 1}}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": false}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Without `maximum`, draft 4's `exclusiveMaximum: true` modifies nothing, and later drafts
    /// would read the boolean as an invalid bound.
    #[test]
    fn a_draft_04_exclusive_maximum_without_maximum_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "exclusiveMaximum",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMaximum": true}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 6 ignores `if`, which draft 7 would evaluate.
    #[test]
    fn a_keyword_draft_06_ignores_and_draft_07_evaluates_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "if",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-06/schema#", "if": {"type": "string"}}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4 ignores `const`, which draft 6 would evaluate.
    #[test]
    fn a_keyword_draft_04_ignores_and_draft_06_evaluates_is_unrepresentable_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft06,
            "const",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft06,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "const": 1}}}),
        );
        assert_eq!(expected, actual);
    }

    /// An annotation asserts nothing in either draft, so it carries over.
    #[test]
    fn an_annotation_draft_06_lacks_passes_through_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"definitions": {"R": {"$comment": "note"}}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-06/schema#", "$comment": "note"}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 7 ignores a `$ref`'s siblings, and so does draft 6.
    #[test]
    fn ref_siblings_of_an_embedded_draft_07_resource_stay_ignored_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"definitions": {"R": {
            "$ref": "#/definitions/R",
            "type": "string"
        }}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft06,
            json!({"$defs": {"R": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$ref": "#/definitions/R",
                "type": "string"
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// 2019-09 evaluates a `$ref`'s siblings, which draft 7 reaches through `allOf`.
    #[test]
    fn ref_siblings_of_an_embedded_2019_09_resource_are_wrapped_in_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"definitions": {"R": {
            "allOf": [{"$ref": "#/definitions/R"}],
            "type": "string"
        }}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$ref": "#/$defs/R",
                "type": "string"
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// The model holds a 2019-09 resource that holds a draft-04 one: each converts by its own
    /// draft, so the inner `id` and boolean bound and the outer `$defs` all reach draft 7.
    #[test]
    fn a_nested_resource_with_another_schema_than_its_parent_converts_by_its_own_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"definitions": {"R": {
            "$id": "https://example.com/r.json",
            "definitions": {"S": {
                "$id": "https://example.com/s.json",
                "definitions": {"T": {"$id": "#t", "exclusiveMinimum": 0}}
            }}
        }}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/r.json",
                "$defs": {"S": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "id": "https://example.com/s.json",
                    "definitions": {"T": {"id": "#t", "minimum": 0, "exclusiveMinimum": true}}
                }}
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// The model names the resource with `$id`; kept as written in draft 4, it sits in a draft-04
    /// document, which reads its identifier as `id`.
    #[test]
    fn a_draft_04_resource_kept_in_draft_04_spells_its_identifier_id() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"definitions": {"R": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "id": "https://example.com/r.json"
        }}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-04/schema#", "$id": "https://example.com/r.json"}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4's `id` cannot become `$id` beside one, and that `$id`, which draft 4 ignores,
    /// would identify the schema in draft 7.
    #[test]
    fn a_draft_04_schema_with_both_identifiers_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            unrepresentable(TargetDialect::Draft07, "id", "/definitions/R/definitions/S"),
            unrepresentable(
                TargetDialect::Draft07,
                "$id",
                "/definitions/R/definitions/S",
            ),
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "definitions": {"S": {"id": "#s", "$id": "#t"}}
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 3 is no dialect the converter reads.
    #[test]
    fn an_embedded_resource_with_an_unknown_schema_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "$schema",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "http://json-schema.org/draft-03/schema#"}}}),
        );
        assert_eq!(expected, actual);
    }

    /// 2019-09 reads an embedded `$schema` itself, so it keeps one it cannot convert.
    #[test]
    fn an_embedded_resource_with_an_unknown_schema_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"$defs": {"R": {
            "$schema": "http://json-schema.org/draft-03/schema#",
            "$defs": {"D": {}}
        }}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"$defs": {"R": {
                "$schema": "http://json-schema.org/draft-03/schema#",
                "$defs": {"D": {}}
            }}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_its_own_schema_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "$schema",
            "/properties/r",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"properties": {"r": {"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"}}}),
        );
        assert_eq!(expected, actual);
    }

    /// A ref to an anchor inside the item list of an embedded 2019-09 resource resolves in the
    /// 2019-09 document, read as `schema()` gives it and as `to_value()` writes it.
    #[test]
    fn a_ref_into_an_embedded_2019_09_item_list_resolves_in_2019_09() {
        let body: Value = json!({
            "$defs": {"A": {
                "$id": "https://example.com/a.json",
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "prefixItems": [{"$id": "#p"}],
                "items": [{"$anchor": "b", "type": "string"}]
            }},
            "properties": {"b": {"$ref": "https://example.com/a.json#b"}}
        });
        let generated: super::super::GeneratedSchema =
            generated(TargetDialect::Draft201909, &body).expect("a document");
        let schema: Value = serde_json::to_value(generated.schema()).expect("a schema value");
        let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let actual: (Vec<String>, Vec<String>) = (
            super::super::tests::dangling_refs(&schema),
            super::super::tests::dangling_refs(&generated.to_value()),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let mut value: Value = json!({"type": "string"});
        for _ in 0..50_000 {
            let mut parent: Map<String, Value> = Map::new();
            parent.insert("items".to_string(), value);
            value = Value::Object(parent);
        }
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        let mut converted: Value = value;
        Converter::new(TargetDialect::Draft07, &mut errors).convert_value(
            &mut converted,
            "",
            false,
        );
        let expected: Vec<ReverseCodeGenError> = Vec::new();
        let actual: Vec<ReverseCodeGenError> = errors;
        // Tear the chain down iteratively: `Value`'s own drop would recurse 50 000 levels.
        let mut current: Value = converted;
        while let Value::Object(mut map) = current {
            current = map.remove("items").unwrap_or(Value::Null);
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_without_an_id_is_written_as_a_fragment_id() {
        let expected: Option<String> = Some("#a".to_string());
        let actual: Option<String> = id_with_anchor(None, &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_resource_id_is_written_as_its_fragment() {
        let expected: Option<String> = Some("https://example.com/r.json#a".to_string());
        let actual: Option<String> =
            id_with_anchor(Some(&json!("https://example.com/r.json")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_an_id_with_an_empty_fragment_replaces_the_fragment() {
        let expected: Option<String> = Some("x.json#a".to_string());
        let actual: Option<String> = id_with_anchor(Some(&json!("x.json#")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_is_percent_encoded_in_the_fragment() {
        let expected: Option<String> = Some("#%C3%A4".to_string());
        let actual: Option<String> = id_with_anchor(None, &json!("ä"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_fragment_id_of_its_name_keeps_the_id() {
        let expected: Option<String> = Some("#a".to_string());
        let actual: Option<String> = id_with_anchor(Some(&json!("#a")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_fragment_id_of_another_name_has_no_id() {
        let expected: Option<String> = None;
        let actual: Option<String> = id_with_anchor(Some(&json!("#b")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_that_a_draft_reads_as_a_pointer_or_nothing_has_no_id() {
        let expected: [Option<String>; 3] = [None, None, None];
        let actual: [Option<String>; 3] =
            [json!(""), json!("/a"), json!(1)].map(|anchor: Value| id_with_anchor(None, &anchor));
        assert_eq!(expected, actual);
    }
}
