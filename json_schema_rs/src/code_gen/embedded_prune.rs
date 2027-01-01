//! Pruning an embedded schema document to what validation reads (see DESIGN.md,
//! *Self-validating types*).
//!
//! The compiler reports every position its nodes were built from (each subschema, `$ref` target
//! and entry). The pruned document keeps, at each such position, every keyword its dialect defines
//! that can decide validity, and on the path from the root to it only what scopes and dialects depend on:
//! `$schema`, `$vocabulary`, and `$id` / `id` where the registry found it opening a resource. It
//! drops annotations (`title`, `description`, `examples`, ...), unknown keywords and the `$defs`
//! no compiled schema reaches. Removing an object member never moves another position, so every
//! JSON Pointer (and with it every error location) stays the same; an array element is replaced
//! by `{}`, never removed. The pruned documents compile to the same validator as the documents
//! read, by construction. Types that insert defaults (`CodeGenSettings::apply_defaults`) read
//! `default` too, so it then stays at each compiled position. The suite-wide tests in
//! `embedding_check_tests` check it.

use crate::json_pointer::JsonPointer;
use crate::json_schema::registry::INSTANCE_KEYWORDS;
use crate::json_schema::{SubschemaPosition, draft3};
use crate::validator::Reading;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::LazyLock;

/// Keywords no draft's validation reads (annotations), and the definition containers, whose
/// entries the compiler reaches through `$ref` positions instead. `contentEncoding` and
/// `contentMediaType` are not among them: draft 7 asserts them, and any draft does under
/// `ContentMode::Assertion`.
const NEVER_ASSERTED: [&str; 11] = [
    "title",
    "description",
    "$comment",
    "examples",
    "default",
    "deprecated",
    "readOnly",
    "writeOnly",
    "contentSchema",
    "$defs",
    "definitions",
];

/// What dialects depend on: kept on every object on the path to a compiled position.
const DIALECT: [&str; 2] = ["$schema", "$vocabulary"];

/// What scopes depend on: kept on an object on the path to a compiled position only where it
/// opens a resource. Elsewhere the draft ignores it (beside a `$ref` in drafts 4 to 7, which the
/// path does not keep), does not define it, or reads it as an anchor no compiled `$ref` names;
/// kept there without its `$ref`, an ignored `$id` would open a resource and move every URI
/// under it.
const IDS: [&str; 2] = ["$id", "id"];

/// The other keywords the registry reads from any schema object: they stay at a position whose
/// `$ref` makes its dialect ignore every other keyword.
const ANCHORS: [&str; 3] = ["$anchor", "$dynamicAnchor", "$recursiveAnchor"];

/// How a value the walk visits is pruned. An object at a compiled position keeps what its node
/// was read from in any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Only the path to the compiled positions in it, and the identity keywords, stay.
    Path,
    /// The value of a compiled schema's keyword that holds schemas. The compiler reads a schema
    /// it holds by compiling it, so one with no node was not read (`then` without `if`), and is
    /// pruned like any other value on a path; what is no schema (the names in `dependencies`)
    /// stays.
    Schemas(SubschemaPosition),
}

/// The compiled positions of one document as a tree of JSON Pointer segments.
#[derive(Debug, Clone, Default)]
pub(crate) struct Kept<'k> {
    /// How the node compiled from this position read it: `None` for a boolean schema, or no node.
    reading: Option<Reading>,
    /// Whether an id opens a resource at this position.
    resource: bool,
    /// Whether this position or one below was read in draft 3, whose forms may be written
    /// elsewhere ([`Kept::add_written_places`]).
    draft3: bool,
    children: HashMap<Cow<'k, str>, Kept<'k>>,
}

/// What nothing compiled sits in.
static NOTHING: LazyLock<Kept<'static>> = LazyLock::new(Kept::default);

impl<'k> Kept<'k> {
    /// Adds a compiled position.
    pub(crate) fn insert(&mut self, pointer: &'k [String], reading: Option<Reading>) {
        let draft3: bool = reading.is_some_and(|r| r.dialect.draft3_forms());
        let mut node: &mut Kept<'k> = self;
        node.draft3 |= draft3;
        for segment in pointer {
            node = node
                .children
                .entry(Cow::Borrowed(segment.as_str()))
                .or_default();
            node.draft3 |= draft3;
        }
        node.read_as(reading);
    }

    /// Adds how one more node read this position.
    fn read_as(&mut self, reading: Option<Reading>) {
        self.reading = match (self.reading, reading) {
            (Some(a), Some(b)) => Some(Reading {
                dialect: b.dialect,
                ref_only: a.ref_only && b.ref_only,
            }),
            (a, b) => b.or(a),
        };
    }

    /// Adds the positions of `other`, a tree below the same place.
    fn merge(&mut self, other: Kept<'k>) {
        let mut stack: Vec<(&mut Kept<'k>, Kept<'k>)> = vec![(self, other)];
        while let Some((node, other)) = stack.pop() {
            node.read_as(other.reading);
            node.resource |= other.resource;
            node.draft3 |= other.draft3;
            let mut in_both: HashMap<Cow<'k, str>, Kept<'k>> = HashMap::new();
            for (segment, child) in other.children {
                match node.children.entry(segment) {
                    Entry::Vacant(entry) => {
                        entry.insert(child);
                    }
                    Entry::Occupied(entry) => {
                        in_both.insert(entry.key().clone(), child);
                    }
                }
            }
            for (segment, child) in &mut node.children {
                if let Some(other) = in_both.remove(segment) {
                    stack.push((child, other));
                }
            }
        }
    }

    /// Adds where `document` writes the schemas its compiled positions name elsewhere. Draft 3's
    /// own forms are read rewritten (DESIGN.md, *Draft 3*), so the compiler names a schema in one
    /// by where the rewriting puts it (`extends/0` for the one schema of `extends`), and a
    /// document keeps a form as written below a keyword its draft does not define.
    fn add_written_places(&mut self, document: &Value) {
        let mut stack: Vec<(&mut Kept<'k>, &Value)> = vec![(self, document)];
        while let Some((node, value)) = stack.pop() {
            if !node.draft3 {
                continue;
            }
            if let (Some(reading), Value::Object(map)) = (node.reading, value)
                && !reading.ref_only
                && reading.dialect.draft3_forms()
            {
                for (written, read) in draft3::rewritten_places(map, reading.dialect) {
                    if written == read {
                        continue;
                    }
                    let found: Option<Kept<'k>> = read
                        .iter()
                        .try_fold(&*node, |at, segment| at.children.get(segment.as_str()))
                        .cloned();
                    if let Some(found) = found {
                        written
                            .into_iter()
                            .fold(&mut *node, |at, segment| {
                                at.draft3 = true;
                                at.children.entry(Cow::Owned(segment)).or_default()
                            })
                            .merge(found);
                    }
                }
            }
            for (segment, child) in &mut node.children {
                let below: Option<&Value> = match value {
                    Value::Object(map) => map.get(segment.as_ref()),
                    Value::Array(items) => segment.parse().ok().and_then(|i: usize| items.get(i)),
                    _ => None,
                };
                if let Some(below) = below {
                    stack.push((child, below));
                }
            }
        }
    }

    /// Marks the positions on the tree where an id opens a resource, of `resources`.
    fn mark_resources(&mut self, resources: &[Vec<String>]) {
        for pointer in resources {
            let mut node: Option<&mut Kept<'k>> = Some(self);
            for segment in pointer {
                node = node.and_then(|n| n.children.get_mut(segment.as_str()));
            }
            if let Some(node) = node {
                node.resource = true;
            }
        }
    }

    /// Whether a compiled position lies inside a value validation reads whole: an `enum`, a
    /// `const`, or with `keep_defaults` a `default`, of a compiled schema. Such a value cannot be
    /// pruned, and the `$ref` that leads into it makes the registry resolve every reference
    /// under the schema it names, so nothing it may name can go either.
    pub(crate) fn enters_instances(&self, keep_defaults: bool) -> bool {
        let mut stack: Vec<&Kept<'k>> = vec![self];
        while let Some(node) = stack.pop() {
            for (key, child) in &node.children {
                if INSTANCE_KEYWORDS.contains(&key.as_ref()) && node.reads(key, keep_defaults) {
                    return true;
                }
                stack.push(child);
            }
        }
        false
    }

    /// Whether the node compiled from this position may have read `key`: its dialect defines it,
    /// and it is no annotation.
    fn reads(&self, key: &str, keep_defaults: bool) -> bool {
        self.reading.is_some_and(|Reading { dialect, ref_only }| {
            !ref_only
                && dialect.keyword(key).is_some()
                && (!NEVER_ASSERTED.contains(&key) || (keep_defaults && key == "default"))
        })
    }

    /// Whether `key`, holding `value`, stays in the object at this position, on the path or not.
    fn keeps(&self, key: &str, value: &Value, keep_defaults: bool) -> bool {
        // An id that opens a resource is one of the dialect around it, which this position's own
        // need not define.
        if DIALECT.contains(&key) || (self.resource && IDS.contains(&key)) {
            return true;
        }
        match self.reading {
            Some(Reading { dialect, ref_only }) if ref_only => {
                key == "$ref"
                    || (ANCHORS.contains(&key) && dialect.keyword(key).is_some())
                    // The schema that holds the property reads it, whatever is beside it.
                    || (key == "required" && *value == Value::Bool(true) && dialect.draft3_forms() && !dialect.before_draft3())
            }
            _ => self.reads(key, keep_defaults),
        }
    }
}

/// Prunes `document` to the compiled positions `kept`, in one walk of the document guided by
/// their tree. `resources`: where an id opens a resource
/// ([`Registry::resource_roots`](crate::json_schema::Registry)). `keep_defaults`: whether the
/// validator inserts defaults, so reads `default`. `kept` must not [enter instances](Kept::enters_instances).
pub(crate) fn prune(
    document: &mut Value,
    kept: &mut Kept<'_>,
    resources: &[Vec<String>],
    keep_defaults: bool,
) {
    kept.add_written_places(document);
    kept.mark_resources(resources);
    let mut stack: Vec<(&mut Value, &Kept<'_>, Mode)> = vec![(&mut *document, kept, Mode::Path)];
    while let Some((value, node, mode)) = stack.pop() {
        match (value, mode) {
            (Value::Object(map), Mode::Schemas(SubschemaPosition::Map)) => {
                for (key, child) in map.iter_mut() {
                    match node.children.get(key.as_str()) {
                        Some(next) => stack.push((child, next, Mode::Path)),
                        None if child.is_object() => *child = Value::Object(Map::new()),
                        None => {}
                    }
                }
            }
            (Value::Object(map), _) => {
                map.retain(|key, value| {
                    node.children.contains_key(key.as_str())
                        || node.keeps(key, value, keep_defaults)
                });
                for (key, child) in map.iter_mut() {
                    let next: Option<&Kept<'_>> = node.children.get(key.as_str());
                    let schemas: Option<SubschemaPosition> = node
                        .reading
                        .filter(|_| node.reads(key, keep_defaults))
                        .and_then(|reading| reading.dialect.keyword(key)?.subschemas);
                    match (schemas, next) {
                        (Some(position), next) => {
                            stack.push((child, next.unwrap_or(&NOTHING), Mode::Schemas(position)));
                        }
                        (None, Some(next)) => stack.push((child, next, Mode::Path)),
                        (None, None) => {}
                    }
                }
            }
            (Value::Array(items), mode) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let next: Option<&Kept<'_>> = node.children.get(index.to_string().as_str());
                    match (next, mode) {
                        (Some(next), _) => stack.push((item, next, Mode::Path)),
                        (None, Mode::Path) => *item = Value::Object(Map::new()),
                        (None, Mode::Schemas(_)) if item.is_object() => {
                            *item = Value::Object(Map::new());
                        }
                        (None, Mode::Schemas(_)) => {}
                    }
                }
            }
            _ => {}
        }
    }
    keep_distinct(document, kept);
}

/// Makes the schemas of the `type` and `disallow` arrays at the positions read in draft 2 or 3 distinct
/// again: without their annotations two may be equal, which those drafts refuse.
fn keep_distinct(document: &mut Value, kept: &Kept<'_>) {
    // Each list after the ones it is inside.
    let mut lists: Vec<JsonPointer> = Vec::new();
    let mut stack: Vec<(&Kept<'_>, JsonPointer)> = vec![(kept, JsonPointer::root())];
    while let Some((node, at)) = stack.pop() {
        if !node.draft3 {
            continue;
        }
        if node
            .reading
            .is_some_and(|r| r.dialect.draft3_forms() && !r.dialect.before_draft2())
        {
            lists.extend(["type", "disallow"].map(|key| at.push(key)));
        }
        let children = node.children.iter();
        stack.extend(children.map(|(segment, child)| (child, at.push(segment))));
    }
    for list in lists.iter().rev() {
        if let Some(Value::Array(items)) = document.pointer_mut(list.as_str()) {
            draft3::make_distinct(items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Kept, prune};
    use crate::json_schema::{Dialect, SpecVersion};
    use crate::validator::Reading;
    use serde_json::{Value, json};

    fn pointers(pointers: &[&[&str]]) -> Vec<Vec<String>> {
        pointers
            .iter()
            .map(|p| p.iter().map(|s| (*s).to_string()).collect())
            .collect()
    }

    /// Every keyword read in `spec_version`'s dialect.
    fn read_in(spec_version: SpecVersion) -> Reading {
        Reading {
            dialect: Dialect::for_spec_version(spec_version),
            ref_only: false,
        }
    }

    /// `document` pruned to `kept`, each position with how it was read.
    fn pruned_as_read(
        mut document: Value,
        kept: &[(&[&str], Reading)],
        resources: &[&[&str]],
        keep_defaults: bool,
    ) -> Value {
        let positions: Vec<Vec<String>> =
            pointers(&kept.iter().map(|(pointer, _)| *pointer).collect::<Vec<_>>());
        let mut tree: Kept<'_> = Kept::default();
        for (pointer, (_, reading)) in positions.iter().zip(kept) {
            tree.insert(pointer, Some(*reading));
        }
        prune(
            &mut document,
            &mut tree,
            &pointers(resources),
            keep_defaults,
        );
        document
    }

    fn pruned_with_resources(document: Value, kept: &[&[&str]], resources: &[&[&str]]) -> Value {
        let kept: Vec<(&[&str], Reading)> = kept
            .iter()
            .map(|pointer| (*pointer, read_in(SpecVersion::Draft202012)))
            .collect();
        pruned_as_read(document, &kept, resources, false)
    }

    fn pruned(document: Value, kept: &[&[&str]]) -> Value {
        pruned_with_resources(document, kept, &[])
    }

    #[test]
    fn compiled_root_drops_annotations_and_unused_defs() {
        let actual: Value = pruned(
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "title": "Root",
                "description": "A root",
                "type": "object",
                "required": ["a"],
                "properties": {"a": {"type": "string", "examples": ["x"]}},
                "$defs": {"Unused": {"type": "integer"}},
                "x-vendor": {"big": true}
            }),
            &[&[], &["properties", "a"]],
        );
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["a"],
            "properties": {"a": {"type": "string"}}
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn inserted_defaults_stay_whole_at_compiled_positions_only() {
        let reading: Reading = read_in(SpecVersion::Draft202012);
        let actual: Value = pruned_as_read(
            json!({
                "title": "Root",
                "properties": {"a": {"title": "A", "default": {"title": "kept"}}},
                "$defs": {"Unused": {"default": 1}}
            }),
            &[(&[], reading), (&["properties", "a"], reading)],
            &[],
            true,
        );
        let expected: Value = json!({"properties": {"a": {"default": {"title": "kept"}}}});
        assert_eq!(expected, actual);
    }

    #[test]
    fn uncompiled_root_keeps_only_identity_on_the_path_to_a_used_def() {
        let actual: Value = pruned_with_resources(
            json!({
                "$id": "https://example.com/s.json",
                "type": "object",
                "properties": {"big": {"type": "string"}},
                "$defs": {
                    "Pet": {"type": "object", "title": "Pet", "minProperties": 1},
                    "Other": {"type": "string"}
                }
            }),
            &[&["$defs", "Pet"]],
            &[&[]],
        );
        let expected: Value = json!({
            "$id": "https://example.com/s.json",
            "$defs": {"Pet": {"type": "object", "minProperties": 1}}
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_keeps_the_ids_that_open_resources() {
        let actual: Value = pruned_with_resources(
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {
                    "A": {
                        "$id": "a.json",
                        "type": "object",
                        "$defs": {"B": {"$id": "#b", "id": "x", "$defs": {"C": {"type": "string"}}}}
                    }
                }
            }),
            &[&["$defs", "A", "$defs", "B", "$defs", "C"]],
            &[&[], &["$defs", "A"], &["$defs", "Other"]],
        );
        let expected: Value = json!({
            "$id": "https://example.com/root.json",
            "$defs": {
                "A": {
                    "$id": "a.json",
                    "$defs": {"B": {"$defs": {"C": {"type": "string"}}}}
                }
            }
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_drops_an_id_its_ref_makes_the_draft_ignore() {
        // Draft 7 ignores `A`'s `$id` beside its `$ref`; the path does not keep the `$ref`, so
        // keeping the `$id` would open a resource and move `C`'s URI.
        let actual: Value = pruned_with_resources(
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/root.json",
                "definitions": {
                    "A": {
                        "$id": "https://example.com/a.json",
                        "$ref": "#/definitions/B",
                        "definitions": {"C": {"type": "string", "title": "C"}}
                    },
                    "B": {}
                }
            }),
            &[&["definitions", "A", "definitions", "C"]],
            &[&[]],
        );
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/root.json",
            "definitions": {"A": {"definitions": {"C": {"type": "string"}}}}
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn compiled_position_keeps_its_ids_and_ref() {
        let actual: Value = pruned(
            json!({"definitions": {"A": {"$id": "a.json", "$ref": "#/definitions/B", "title": "A"}}}),
            &[&["definitions", "A"]],
        );
        let expected: Value =
            json!({"definitions": {"A": {"$id": "a.json", "$ref": "#/definitions/B"}}});
        assert_eq!(expected, actual);
    }

    #[test]
    fn nothing_compiled_keeps_only_identity() {
        let actual: Value = pruned(
            json!({
                "$schema": "https://example.com/meta",
                "$vocabulary": {"https://json-schema.org/draft/2020-12/vocab/core": true},
                "title": "Meta",
                "type": "object"
            }),
            &[],
        );
        let expected: Value = json!({
            "$schema": "https://example.com/meta",
            "$vocabulary": {"https://json-schema.org/draft/2020-12/vocab/core": true}
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn keyword_containers_of_compiled_schemas_keep_every_member() {
        let actual: Value = pruned(
            json!({
                "dependencies": {"a": ["b"], "c": {"required": ["d"], "title": "C"}},
                "allOf": [{"minimum": 1}, {"maximum": 5, "description": "max"}]
            }),
            &[
                &[],
                &["dependencies", "c"],
                &["allOf", "0"],
                &["allOf", "1"],
            ],
        );
        let expected: Value = json!({
            "dependencies": {"a": ["b"], "c": {"required": ["d"]}},
            "allOf": [{"minimum": 1}, {"maximum": 5}]
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn array_elements_off_the_path_become_empty_schemas() {
        let actual: Value = pruned(
            json!({"x-list": [{"type": "string"}, {"type": "integer"}]}),
            &[&["x-list", "1"]],
        );
        let expected: Value = json!({"x-list": [{}, {"type": "integer"}]});
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_target_inside_an_annotation_keeps_its_path() {
        let actual: Value = pruned(
            json!({"$ref": "#/default/s", "default": {"s": {"type": "string"}, "t": 1}}),
            &[&[], &["default", "s"]],
        );
        let expected: Value = json!({"$ref": "#/default/s", "default": {"s": {"type": "string"}}});
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_schema_at_a_compiled_position_stays() {
        let actual: Value = pruned(
            json!({"properties": {"a": false}, "additionalProperties": true}),
            &[&[], &["properties", "a"], &["additionalProperties"]],
        );
        let expected: Value = json!({"properties": {"a": false}, "additionalProperties": true});
        assert_eq!(expected, actual);
    }

    /// Only the `$ref` read in `spec_version`'s dialect.
    fn ref_only_in(spec_version: SpecVersion) -> Reading {
        Reading {
            ref_only: true,
            ..read_in(spec_version)
        }
    }

    #[test]
    fn position_read_for_its_ref_only_drops_what_is_beside_it() {
        let actual: Value = pruned_as_read(
            json!({
                "$ref": "#/definitions/A",
                "$id": "https://example.com/ignored",
                "default": 1,
                "allOf": [{"$ref": "#/definitions/Unused"}],
                "minimum": 1,
                "definitions": {"A": {"type": "integer"}, "Unused": {}}
            }),
            &[
                (&[], ref_only_in(SpecVersion::Draft07)),
                (&["definitions", "A"], read_in(SpecVersion::Draft07)),
            ],
            &[],
            true,
        );
        let expected: Value = json!({
            "$ref": "#/definitions/A",
            "definitions": {"A": {"type": "integer"}}
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn position_read_for_its_ref_only_keeps_the_anchors_its_dialect_defines() {
        let actual: Value = pruned_as_read(
            json!({"$ref": "#/a", "$anchor": "x", "$dynamicAnchor": "y", "type": "string"}),
            &[(&[], ref_only_in(SpecVersion::Draft201909))],
            &[],
            false,
        );
        let expected: Value = json!({"$ref": "#/a", "$anchor": "x"});
        assert_eq!(expected, actual);
    }

    #[test]
    fn position_read_whole_and_for_its_ref_only_stays_whole() {
        let document: Value = json!({"$ref": "#/a", "type": "string"});
        let actual: Value = pruned_as_read(
            document.clone(),
            &[
                (&[], read_in(SpecVersion::Draft07)),
                (&[], ref_only_in(SpecVersion::Draft07)),
            ],
            &[],
            false,
        );
        let expected: Value = document;
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_into_an_ignored_keyword_keeps_the_path_only() {
        let actual: Value = pruned_as_read(
            json!({
                "$ref": "#/allOf/1",
                "allOf": [{"$ref": "#/definitions/Unused"}, {"type": "string"}],
                "definitions": {"Unused": {}}
            }),
            &[
                (&[], ref_only_in(SpecVersion::Draft07)),
                (&["allOf", "1"], read_in(SpecVersion::Draft07)),
            ],
            &[],
            false,
        );
        let expected: Value = json!({"$ref": "#/allOf/1", "allOf": [{}, {"type": "string"}]});
        assert_eq!(expected, actual);
    }

    #[test]
    fn schemas_the_compiler_did_not_read_become_empty() {
        let actual: Value = pruned(
            json!({
                "then": {"$ref": "#/$defs/Unused"},
                "dependencies": {"a": ["b"], "c": {"$ref": "#/$defs/Unused"}},
                "prefixItems": [{"$ref": "#/$defs/Unused"}, true],
                "$defs": {"Unused": {}}
            }),
            &[&[]],
        );
        let expected: Value = json!({
            "then": {},
            "dependencies": {"a": ["b"], "c": {}},
            "prefixItems": [{}, true]
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn compiled_position_drops_what_its_dialect_does_not_define() {
        let actual: Value = pruned_as_read(
            json!({"minimum": 1, "dependentSchemas": {"a": {"$ref": "#/definitions/Z"}}}),
            &[(&[], read_in(SpecVersion::Draft07))],
            &[],
            false,
        );
        let expected: Value = json!({"minimum": 1});
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft3_forms_as_written_keep_the_schemas_read_at_their_rewritten_places() {
        let draft3: Reading = read_in(SpecVersion::Draft03);
        let actual: Value = pruned_as_read(
            json!({
                "extends": {"title": "E", "disallow": [{"title": "D", "minimum": 1}]},
                "disallow": ["string", {"title": "X", "maximum": 5}]
            }),
            &[
                (&[], draft3),
                (&["extends", "0"], draft3),
                (&["extends", "0", "disallow", "0"], draft3),
                (&["disallow", "0"], draft3),
                (&["disallow", "1"], draft3),
            ],
            &[],
            false,
        );
        let expected: Value = json!({
            "extends": {"disallow": [{"minimum": 1}]},
            "disallow": ["string", {"maximum": 5}]
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_draft3_form_as_written_still_opens_its_resource() {
        let draft3: Reading = read_in(SpecVersion::Draft03);
        let actual: Value = pruned_as_read(
            json!({"extends": {"id": "https://example.com/e", "minimum": 1}}),
            &[(&[], draft3), (&["extends", "0"], draft3)],
            &[&["extends"]],
            false,
        );
        let expected: Value = json!({"extends": {"id": "https://example.com/e", "minimum": 1}});
        assert_eq!(expected, actual);
    }

    #[test]
    fn position_read_for_its_ref_only_keeps_a_draft3_required() {
        let actual: Value = pruned_as_read(
            json!({"$ref": "#/a", "required": true, "type": "string"}),
            &[(&[], ref_only_in(SpecVersion::Draft03))],
            &[],
            false,
        );
        let expected: Value = json!({"$ref": "#/a", "required": true});
        assert_eq!(expected, actual);
    }

    /// Whether a position at `pointer`, below a root read in draft 2020-12, lies in a value read
    /// whole.
    fn enters_instances(pointer: &[&str], keep_defaults: bool) -> bool {
        let pointers: Vec<Vec<String>> = pointers(&[&[], pointer]);
        let mut tree: Kept<'_> = Kept::default();
        for pointer in &pointers {
            tree.insert(pointer, Some(read_in(SpecVersion::Draft202012)));
        }
        tree.enters_instances(keep_defaults)
    }

    #[test]
    fn position_in_an_instance_validation_reads_enters_it() {
        let expected: [bool; 5] = [true, true, true, false, false];
        let actual: [bool; 5] = [
            enters_instances(&["enum", "0"], false),
            enters_instances(&["const"], false),
            enters_instances(&["default"], true),
            enters_instances(&["default"], false),
            enters_instances(&["properties", "enum"], false),
        ];
        assert_eq!(expected, actual);
    }
}
