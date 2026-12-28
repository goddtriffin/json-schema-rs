//! Pruning an embedded schema document to what validation reads (see DESIGN.md,
//! *Self-validating types*).
//!
//! The compiler reports every position its nodes were built from (each subschema, `$ref` target
//! and entry). The pruned document keeps, at each such position, every keyword that can decide
//! validity, and on the path from the root to it only what scopes and dialects depend on:
//! `$schema`, `$vocabulary`, and `$id` / `id` where the registry found it opening a resource. It
//! drops annotations (`title`, `description`, `examples`, ...), unknown keywords and the `$defs`
//! no compiled schema reaches. Removing an object member never moves another position, so every
//! JSON Pointer (and with it every error location) stays the same; an array element is replaced
//! by `{}`, never removed. The pruned documents compile to the same validator as the documents
//! read, by construction. Types that insert defaults (`CodeGenSettings::apply_defaults`) read
//! `default` too, so it then stays at each compiled position. The suite-wide tests in
//! `embedding_check_tests` check it.

use crate::json_schema::{Dialect, SpecVersion};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Every draft whose keywords a compiled schema object may hold.
const DRAFTS: [SpecVersion; 10] = [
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
];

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

/// How a value on the path to a compiled position is pruned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A container a compiled schema's keyword holds (`properties`, `allOf`, ...): every
    /// member stays.
    Keep,
    /// Anything else (`$defs`, an unknown keyword's value, a schema no node was built from):
    /// only the path and the identity keywords stay.
    Prune,
}

/// Whether `key` may decide validity in a schema object of some draft of `dialects`.
fn may_assert(dialects: &[Dialect], key: &str) -> bool {
    !NEVER_ASSERTED.contains(&key) && dialects.iter().any(|d| d.keyword(key).is_some())
}

/// The compiled positions as a tree of JSON Pointer segments.
#[derive(Debug, Default)]
struct Trie<'k> {
    /// Whether a compiled node was built from this position.
    kept: bool,
    /// Whether an id opens a resource at this position.
    resource: bool,
    children: HashMap<&'k str, Trie<'k>>,
}

impl<'k> Trie<'k> {
    /// The tree of `kept`, each of `resources` on it marked.
    fn new(kept: &[&'k [String]], resources: &[&[String]]) -> Trie<'k> {
        let mut root: Trie<'k> = Trie::default();
        for pointer in kept {
            let mut node: &mut Trie<'k> = &mut root;
            for segment in *pointer {
                node = node.children.entry(segment.as_str()).or_default();
            }
            node.kept = true;
        }
        for pointer in resources {
            let mut node: Option<&mut Trie<'k>> = Some(&mut root);
            for segment in *pointer {
                node = node.and_then(|n| n.children.get_mut(segment.as_str()));
            }
            if let Some(node) = node {
                node.resource = true;
            }
        }
        root
    }
}

/// Prunes `document` to the compiled positions `kept` (JSON Pointer segments from its root), in
/// one walk of the document guided by the positions' tree. `resources`: the positions where an
/// id opens a resource ([`Registry::resource_roots`](crate::json_schema::Registry)).
/// `keep_defaults`: whether the validator inserts defaults, so reads `default`.
pub(crate) fn prune(
    document: &mut Value,
    kept: &[&[String]],
    resources: &[&[String]],
    keep_defaults: bool,
) {
    let dialects: Vec<Dialect> = DRAFTS.into_iter().map(Dialect::for_spec_version).collect();
    let may_assert = |key: &str| -> bool { may_assert(&dialects, key) };
    let trie: Trie<'_> = Trie::new(kept, resources);
    let mut stack: Vec<(&mut Value, &Trie<'_>, Mode)> = vec![(document, &trie, Mode::Prune)];
    while let Some((value, node, mode)) = stack.pop() {
        match value {
            Value::Object(map) => {
                map.retain(|key, _| {
                    node.children.contains_key(key.as_str())
                        || if node.kept {
                            may_assert(key) || (keep_defaults && key == "default")
                        } else {
                            mode == Mode::Keep
                                || DIALECT.contains(&key.as_str())
                                || (node.resource && IDS.contains(&key.as_str()))
                        }
                });
                for (key, child) in map.iter_mut() {
                    if keep_defaults && node.kept && key == "default" {
                        continue;
                    }
                    let Some(next) = node.children.get(key.as_str()) else {
                        continue;
                    };
                    let next_mode: Mode =
                        if (node.kept && may_assert(key)) || (!node.kept && mode == Mode::Keep) {
                            Mode::Keep
                        } else {
                            Mode::Prune
                        };
                    stack.push((child, next, next_mode));
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    match node.children.get(index.to_string().as_str()) {
                        Some(next) => stack.push((item, next, mode)),
                        None if mode == Mode::Prune => *item = Value::Object(Map::new()),
                        None => {}
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::prune;
    use serde_json::{Value, json};

    fn pointers(pointers: &[&[&str]]) -> Vec<Vec<String>> {
        pointers
            .iter()
            .map(|p| p.iter().map(|s| (*s).to_string()).collect())
            .collect()
    }

    fn pruned_with_resources(
        mut document: Value,
        kept: &[&[&str]],
        resources: &[&[&str]],
    ) -> Value {
        let kept: Vec<Vec<String>> = pointers(kept);
        let kept: Vec<&[String]> = kept.iter().map(Vec::as_slice).collect();
        let resources: Vec<Vec<String>> = pointers(resources);
        let resources: Vec<&[String]> = resources.iter().map(Vec::as_slice).collect();
        prune(&mut document, &kept, &resources, false);
        document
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
        let mut actual: Value = json!({
            "title": "Root",
            "properties": {"a": {"title": "A", "default": {"title": "kept"}}},
            "$defs": {"Unused": {"default": 1}}
        });
        let kept: Vec<Vec<String>> = pointers(&[&[], &["properties", "a"]]);
        let kept: Vec<&[String]> = kept.iter().map(Vec::as_slice).collect();
        prune(&mut actual, &kept, &[], true);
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
}
