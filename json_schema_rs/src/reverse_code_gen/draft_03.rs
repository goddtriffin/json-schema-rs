//! The draft-03 target, and drafts 00 to 02: the finished draft-04 document, rewritten in the
//! older draft's keywords.
//!
//! Draft-03 (`draft-zyp-json-schema-03`) has no `allOf`, `anyOf`, `oneOf` or `not`, and spells
//! the rest of draft-04 differently. Each schema of the draft-04 document is rewritten in place:
//!
//! | draft-04 | draft-03 |
//! |---|---|
//! | `allOf` | `extends` (an array) |
//! | `anyOf` | `type` holding the schemas (draft-03 §5.1: an instance valid against one is valid) |
//! | `oneOf` whose branches no instance satisfies two of | `type` holding the schemas, as `anyOf` |
//! | `not` | `disallow` holding the schema (§5.25) |
//! | `required: ["a"]` | `"required": true` on `properties/a` (§5.7) |
//! | `multipleOf` | `divisibleBy` (§5.24) |
//! | `format` `ipv4`, `hostname` | `ip-address`, `host-name` (§5.23) |
//!
//! A schema that holds `type` and also `anyOf` or `oneOf` keeps one of them in `type` and moves
//! the others into `extends` entries (`{"type": [..]}`), as both must hold. A `$ref` draft-03
//! replaces its schema with (§5.28), so a required property whose schema is a `$ref` becomes
//! `{"extends": [{"$ref": ..}], "required": true}`. For the same reason a required property's
//! schema that a `$ref` names moves into `extends` too, and the ref to `extends/0`, so the ref
//! does not carry the mark along. A required name with no `properties` entry
//! gets one that allows what `additionalProperties` allows (a `$ref` to it), since a name in
//! `properties` is no longer checked by `additionalProperties`.
//!
//! Every same-document `$ref` whose JSON Pointer passes through a renamed position (`allOf/0`,
//! now `extends/0`) is rewritten to the new position.
//!
//! What draft-03 cannot express is reported as
//! [`ReverseCodeGenError::UnrepresentableKeyword`]: `minProperties` and `maxProperties`, a
//! `oneOf` whose branches may overlap (draft-03's exact form would copy every branch once per
//! other branch; a branch holding `$ref` proves no disjointness), a plain-name `id` (`#a`, which
//! draft-03 does not define), an embedded `$schema` (the root's own is dropped: the written
//! metaschema's URI replaces it), a required name with no `properties` entry beside both
//! `additionalProperties` and `patternProperties` (reported as `patternProperties`), the draft-03
//! keywords `extends`, `disallow` and `divisibleBy` held as unknown keywords (draft-03 would read
//! them), and a `$ref` to a location the rewrite does not hold a schema at.
//!
//! Drafts 00 to 02 (`draft-zyp-json-schema-00` to `-02`) are draft-03's predecessors. They are
//! written by the same rewrite, with these differences:
//!
//! | draft-04 | drafts 00 to 02 |
//! |---|---|
//! | a property `required` does not name | `"optional": true` on its schema (§5.4); a property is required by default |
//! | `dependencies: {"a": ["b"]}` | `"requires": "b"` on `properties/a` (§5.6) |
//! | `dependencies: {"a": ["b", "c"]}` | `"requires": {"properties": {"b": {}, "c": {}}}` on `properties/a` |
//! | `dependencies: {"a": S}` | `"requires": S` on `properties/a` |
//! | `exclusiveMinimum: true`, `exclusiveMaximum: true` | `minimumCanEqual: false`, `maximumCanEqual: false` (§5.9, §5.10) |
//! | `multipleOf: 10^-n` (`1`, `0.01`) | draft-00 and -01: `maxDecimal: n` (§5.22); draft-02: `divisibleBy` (§5.23) |
//! | `not: {}`, `not: {"type": ..}` | `disallow` naming the types (`any` for `{}`) |
//! | `format` `ipv4` | `ip-address` (`hostname` stays: these drafts define no host name format) |
//! | `additionalItems` beside an `items` array | `additionalProperties`, which checks a tuple's extra items too (§5.3) |
//! | `$ref: "#/definitions/A"` | `#definitions.A` (draft-00, -01: dot-delimited) or `#definitions/A` (draft-02: slash-delimited) |
//!
//! `additionalItems` becomes `additionalProperties` only where that changes nothing: both say
//! the same, or the schema admits only arrays (then `additionalProperties`, which checks no
//! array in draft-04, holds what `additionalItems` held), or only objects (then `additionalItems` is dropped). Drafts 00 to
//! 02 resolve a fragment one property name at a time, so a `$ref` to another document with a
//! fragment, a plain name (`#a`) or a pointer through an empty name has no exact form.
//!
//! Reported as well, as drafts 00 to 02 cannot express them: `patternProperties`, `minProperties`,
//! `maxProperties`, a `not` holding more than types (their `disallow` names only types), a
//! `multipleOf` that is no power of ten at most 1 (draft-00 and -01), `uniqueItems: true`
//! (draft-00 and -01), `additionalItems` and `additionalProperties` that differ on a schema that
//! may be an array or an object, and every keyword these drafts read held as an unknown keyword:
//! `extends`, `disallow`, `optional`, `requires`, `minimumCanEqual`, `maximumCanEqual`,
//! `maxDecimal` (draft-00, -01) or `divisibleBy` (draft-02), and the hyper-schema's `links`,
//! `fragmentResolution`, `root`, `readonly`, `pathStart`, `mediaType` and `alternate` (the
//! document's `$schema` names the hyper-schema, which defines `$ref`).

use super::error::ReverseCodeGenError;
use super::settings::TargetDialect;
use super::{escape_pointer_token, same_document_pointer};
use crate::json_pointer::{
    decode_token, fragment_to_pointer, pointer_to_fragment, push_fragment_char,
    push_percent_encoded,
};
use crate::json_schema::{Dialect, JsonSchemaSettings, SpecVersion, draft3};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Unknown keywords of a draft-04 document that draft-03 reads as keywords.
const DRAFT_03_KEYWORDS: [&str; 3] = ["extends", "disallow", "divisibleBy"];

/// Unknown keywords of a draft-04 document that draft-00 and draft-01 read as keywords.
const DRAFT_00_KEYWORDS: [&str; 14] = [
    "extends",
    "disallow",
    "optional",
    "requires",
    "minimumCanEqual",
    "maximumCanEqual",
    "maxDecimal",
    "links",
    "fragmentResolution",
    "root",
    "readonly",
    "pathStart",
    "mediaType",
    "alternate",
];

/// Unknown keywords of a draft-04 document that draft-02 reads as keywords.
const DRAFT_02_KEYWORDS: [&str; 14] = [
    "extends",
    "disallow",
    "optional",
    "requires",
    "minimumCanEqual",
    "maximumCanEqual",
    "divisibleBy",
    "links",
    "fragmentResolution",
    "root",
    "readonly",
    "pathStart",
    "mediaType",
    "alternate",
];

/// Draft-04 keywords draft-03 has no form for.
const UNREPRESENTABLE: [&str; 3] = ["minProperties", "maxProperties", "$schema"];

/// The annotation keywords, which assert nothing.
const ANNOTATIONS: [&str; 5] = ["title", "description", "default", "examples", "$comment"];

/// The keywords whose schemas move to another position.
const MOVED: [&str; 4] = ["allOf", "anyOf", "oneOf", "not"];

/// Rewrites the draft-04 document `body` and its `definitions` (placed later under `path`) in
/// the keywords of `dialect` (draft-00 to draft-03), reporting what it cannot express to
/// `errors`.
pub(super) fn rewrite(
    dialect: TargetDialect,
    body: &mut Value,
    definitions: &mut Map<String, Value>,
    path: &str,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let (targets, uri_refs): (Vec<String>, bool) = ref_targets(body, definitions);
    let mut pass: Pass = Pass {
        dialect,
        moved: HashMap::new(),
        schemas: HashSet::new(),
        resources: vec![Resource {
            old: String::new(),
            new: String::new(),
        }],
        refs: Vec::new(),
        targets,
        uri_refs,
        errors,
    };
    // The written metaschema's URI replaces the root's own after the rewrite; below the root a
    // `$schema` is embedded, which these drafts do not define.
    if let Value::Object(root) = body {
        root.remove("$schema");
    }
    pass.walk(body, None, "");
    for (name, schema) in definitions.iter_mut() {
        let at: String = format!("{path}/{}", escape_pointer_token(name));
        pass.walk(schema, Some(name), &at);
    }
    let refs: Vec<RefSite> = std::mem::take(&mut pass.refs);
    for site in refs {
        let holder: Option<&mut Value> = match &site.root {
            None => body.pointer_mut(&site.within),
            Some(name) => definitions
                .get_mut(name)
                .and_then(|schema: &mut Value| schema.pointer_mut(&site.within)),
        };
        if let Some(Value::Object(object)) = holder {
            pass.rewrite_ref(object, &site);
        }
    }
    if dialect == TargetDialect::Draft03 {
        // Its `type` refuses two equal schemas, which `anyOf` may hold.
        for schema in std::iter::once(body).chain(definitions.values_mut()) {
            draft3::keep_distinct(
                schema,
                Dialect::for_spec_version(SpecVersion::Draft03),
                &JsonSchemaSettings::default(),
            );
        }
    }
}

/// A schema resource of the document: where its root is, before and after the rewrite.
struct Resource {
    old: String,
    new: String,
}

/// What a property's schema `requires` in drafts 00 to 02, from the draft-04 `dependencies`.
struct Requires {
    /// A property name, or a schema in draft-04's keywords that the walk then rewrites.
    value: Value,
    /// The JSON Pointer of the schema in the document before the rewrite.
    old: String,
}

/// A schema to rewrite.
struct Item {
    /// Its JSON Pointer in the walked value (a definition, or the body), after the rewrite.
    within: String,
    /// Its JSON Pointer in the document before the rewrite.
    old: String,
    /// Its JSON Pointer in the document after the rewrite.
    new: String,
    /// Index into [`Pass::resources`] of the resource it is in.
    resource: usize,
    /// Whether it is the schema of a property that carries the dialect's mark: draft-03 marks
    /// each required property (`"required": true`), drafts 00 to 02 each one not required
    /// (`"optional": true`).
    marked: bool,
    /// What its property requires (drafts 00 to 02).
    requires: Option<Requires>,
}

impl Item {
    /// The item at `old_suffix` below this one before the rewrite, `new_suffix` after.
    fn child(&self, old_suffix: &str, new_suffix: &str, marked: bool) -> Item {
        Item {
            within: format!("{}{new_suffix}", self.within),
            old: format!("{}{old_suffix}", self.old),
            new: format!("{}{new_suffix}", self.new),
            resource: self.resource,
            marked,
            requires: None,
        }
    }
}

/// A schema holding a `$ref`, found by the walk.
struct RefSite {
    /// The definition it is in, or `None` for the body.
    root: Option<String>,
    within: String,
    /// Its JSON Pointer in the document, after the rewrite.
    new: String,
    resource: usize,
}

struct Pass<'e> {
    /// The draft written: draft-00 to draft-03.
    dialect: TargetDialect,
    /// The new JSON Pointer of each schema the rewrite moved, by its old one.
    moved: HashMap<String, String>,
    /// The JSON Pointer of every schema in the rewritten document.
    schemas: HashSet<String>,
    resources: Vec<Resource>,
    refs: Vec<RefSite>,
    /// The JSON Pointer of every fragment a `$ref` of the document names, relative to the
    /// resource it is read in (see [`ref_targets`]).
    targets: Vec<String>,
    /// Whether a `$ref` of the document names a URI, which may be a schema's `id`.
    uri_refs: bool,
    errors: &'e mut Vec<ReverseCodeGenError>,
}

impl Pass<'_> {
    fn report(&mut self, keyword: &str, pointer: &str) {
        self.errors
            .push(ReverseCodeGenError::UnrepresentableKeyword {
                dialect: self.dialect,
                keyword: keyword.to_string(),
                pointer: pointer.to_string(),
            });
    }

    /// Whether the draft written is one of drafts 00 to 02, which mark each property not
    /// required, and read no `patternProperties`, `additionalItems` or `dependencies`.
    fn before_03(&self) -> bool {
        matches!(
            self.dialect,
            TargetDialect::Draft00 | TargetDialect::Draft01 | TargetDialect::Draft02
        )
    }

    /// The keyword that marks a property's schema ([`Item::marked`]).
    fn mark(&self) -> &'static str {
        if self.before_03() {
            "optional"
        } else {
            "required"
        }
    }

    /// The unknown keywords of a draft-04 document that the draft written reads.
    fn keywords_read(&self) -> &'static [&'static str] {
        match self.dialect {
            TargetDialect::Draft00 | TargetDialect::Draft01 => &DRAFT_00_KEYWORDS,
            TargetDialect::Draft02 => &DRAFT_02_KEYWORDS,
            _ => &DRAFT_03_KEYWORDS,
        }
    }

    /// The character that delimits the property names of a fragment: `.` in draft-00 and -01,
    /// `/` in draft-02; `None` for draft-03, whose fragments are JSON Pointers.
    fn delimiter(&self) -> Option<char> {
        match self.dialect {
            TargetDialect::Draft00 | TargetDialect::Draft01 => Some('.'),
            TargetDialect::Draft02 => Some('/'),
            _ => None,
        }
    }

    /// Rewrites every schema of `root` (the definition `name`, or the body), which sits at `at`
    /// in the document. An explicit stack, so nesting depth costs no call stack.
    fn walk(&mut self, root: &mut Value, name: Option<&String>, at: &str) {
        let mut stack: Vec<Item> = vec![Item {
            within: String::new(),
            old: at.to_string(),
            new: at.to_string(),
            resource: 0,
            marked: false,
            requires: None,
        }];
        while let Some(mut item) = stack.pop() {
            let Some(node) = root.pointer_mut(&item.within) else {
                continue;
            };
            if item.old != item.new {
                self.moved.insert(item.old.clone(), item.new.clone());
            }
            self.schemas.insert(item.new.clone());
            let requires: Option<Requires> = item.requires.take();
            // A property's mark and `requires` sit on its own schema, which these drafts
            // substitute for a `$ref` to it: a ref to that schema would carry them along.
            let targeted: bool =
                (item.marked || requires.is_some()) && self.targeted(&item.old, node);
            let Value::Object(object) = node else {
                // Only a property's schema is pushed when it is not an object; these drafts
                // read a schema object there.
                *node = schema_object(node.clone());
                if let Value::Object(object) = node {
                    if targeted {
                        let inner: Map<String, Value> = std::mem::take(object);
                        object.insert("extends".to_string(), json!([inner]));
                        let inner_item: Item = item.child("", "/extends/0", false);
                        self.moved.insert(inner_item.old, inner_item.new.clone());
                        self.schemas.insert(inner_item.new);
                    }
                    self.finish_property(object, &item, requires, &mut stack);
                }
                continue;
            };
            if (item.marked || requires.is_some()) && (targeted || object.contains_key("$ref")) {
                // These drafts replace a schema holding `$ref` with its target, so the mark and
                // `requires` go beside it, and the `$ref` into `extends`. A schema a `$ref`
                // names goes there too, so that ref finds it without the mark.
                let inner: Map<String, Value> = std::mem::take(object);
                object.insert("extends".to_string(), json!([inner]));
                self.finish_property(object, &item, requires, &mut stack);
                let inner_item: Item = item.child("", "/extends/0", false);
                self.moved
                    .insert(inner_item.old.clone(), inner_item.new.clone());
                self.schemas.insert(inner_item.new.clone());
                let Some(Value::Object(inner)) = root.pointer_mut(&inner_item.within) else {
                    continue;
                };
                self.rewrite_object(inner, &inner_item, name, &mut stack);
                continue;
            }
            self.rewrite_object(object, &item, name, &mut stack);
            self.finish_property(object, &item, requires, &mut stack);
        }
    }

    /// Whether a `$ref` of the document may name `schema`, at `old` (its JSON Pointer before
    /// the rewrite): some ref's pointer ends `old`, or `schema` has a URI `id` and some ref
    /// names a URI. Refs are not resolved against their base URIs, so this may say yes for a
    /// schema no ref reaches; the form it then writes is exact all the same.
    fn targeted(&self, old: &str, schema: &Value) -> bool {
        let named: bool = self.uri_refs
            && schema
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id: &str| !id.starts_with('#'));
        named
            || self
                .targets
                .iter()
                .any(|pointer: &String| old.ends_with(pointer.as_str()))
    }

    /// Writes the mark and `requires` of the property whose schema `object` is (at `item`),
    /// pushing a `requires` schema to be rewritten.
    fn finish_property(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
        requires: Option<Requires>,
        stack: &mut Vec<Item>,
    ) {
        if item.marked {
            object.insert(self.mark().to_string(), Value::Bool(true));
        }
        let Some(requires) = requires else {
            return;
        };
        let schema: bool = requires.value.is_object();
        object.insert("requires".to_string(), requires.value);
        if schema {
            stack.push(Item {
                within: format!("{}/requires", item.within),
                old: requires.old,
                new: format!("{}/requires", item.new),
                resource: item.resource,
                marked: false,
                requires: None,
            });
        }
    }

    /// Rewrites the schema `object` at `item` in the written draft's keywords and pushes its
    /// subschemas.
    fn rewrite_object(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
        name: Option<&String>,
        stack: &mut Vec<Item>,
    ) {
        for keyword in self.keywords_read().iter().chain(&UNREPRESENTABLE) {
            if object.contains_key(*keyword) {
                self.report(keyword, &item.new);
            }
        }
        let mut item_resource: usize = item.resource;
        if let Some(Value::String(id)) = object.get("id") {
            if id.starts_with('#') {
                self.report("id", &item.new);
            } else {
                item_resource = self.resources.len();
                self.resources.push(Resource {
                    old: item.old.clone(),
                    new: item.new.clone(),
                });
            }
        }
        let item: Item = Item {
            within: item.within.clone(),
            old: item.old.clone(),
            new: item.new.clone(),
            resource: item_resource,
            marked: item.marked,
            requires: None,
        };
        if let Some(value) = object.remove("multipleOf") {
            if matches!(
                self.dialect,
                TargetDialect::Draft00 | TargetDialect::Draft01
            ) {
                match decimal_places(&value) {
                    Some(places) => {
                        object.insert("maxDecimal".to_string(), Value::from(places));
                    }
                    None => self.report("multipleOf", &item.new),
                }
            } else {
                object.insert("divisibleBy".to_string(), value);
            }
        }
        let before_03: bool = self.before_03();
        if let Some(Value::String(format)) = object.get_mut("format") {
            match format.as_str() {
                "ipv4" => *format = "ip-address".to_string(),
                // Drafts 00 to 02 define no host name format.
                "hostname" if !before_03 => *format = "host-name".to_string(),
                _ => {}
            }
        }
        if self.dialect == TargetDialect::Draft03 {
            // Its metaschema refuses an exclusive bound without its bound, which says nothing.
            for (exclusive, bound) in [
                ("exclusiveMinimum", "minimum"),
                ("exclusiveMaximum", "maximum"),
            ] {
                if !object.contains_key(bound)
                    && object.get(exclusive).is_some_and(Value::is_boolean)
                {
                    object.remove(exclusive);
                }
            }
        }
        let mut additional_old: &str = "/additionalProperties";
        let mut dependents: HashMap<String, Requires> = HashMap::new();
        let required: HashSet<String> = if before_03 {
            self.before_03_keywords(object, &item);
            if self.tuple_items(object, &item) {
                additional_old = "/additionalItems";
            }
            let held: HashSet<String> = self.required_properties(object, &item);
            dependents = self.dependencies(object, &item);
            held
        } else {
            self.required_properties(object, &item)
        };
        self.combinators(object, &item, stack);
        self.push_subschemas(object, &item, &required, dependents, additional_old, stack);
        if let Some(Value::String(_)) = object.get("$ref") {
            self.refs.push(RefSite {
                root: name.cloned(),
                within: item.within.clone(),
                new: item.new.clone(),
                resource: item.resource,
            });
        }
    }

    /// Rewrites, drops or reports the draft-04 keywords drafts 00 to 02 spell differently or
    /// lack: `patternProperties`, the exclusive bounds, and `uniqueItems` (draft-00 and -01).
    fn before_03_keywords(&mut self, object: &mut Map<String, Value>, item: &Item) {
        match object.get("patternProperties") {
            Some(Value::Object(patterns)) if patterns.is_empty() => {
                object.remove("patternProperties");
            }
            Some(_) => self.report("patternProperties", &item.new),
            None => {}
        }
        for (exclusive, bound, can_equal) in [
            ("exclusiveMinimum", "minimum", "minimumCanEqual"),
            ("exclusiveMaximum", "maximum", "maximumCanEqual"),
        ] {
            match object.remove(exclusive) {
                None | Some(Value::Bool(false)) => {}
                Some(Value::Bool(true)) => {
                    if object.contains_key(bound) {
                        object.insert(can_equal.to_string(), Value::Bool(false));
                    }
                }
                Some(_) => self.report(exclusive, &item.new),
            }
        }
        if matches!(
            self.dialect,
            TargetDialect::Draft00 | TargetDialect::Draft01
        ) && object.remove("uniqueItems") == Some(Value::Bool(true))
        {
            self.report("uniqueItems", &item.new);
        }
    }

    /// Takes `object`'s `additionalItems`, which drafts 00 to 02 lack: a tuple's extra items
    /// are checked by `additionalProperties` there. Returns whether `additionalProperties`
    /// now holds what `additionalItems` held.
    fn tuple_items(&mut self, object: &mut Map<String, Value>, item: &Item) -> bool {
        let additional_items: Option<Value> = object.remove("additionalItems");
        if !matches!(object.get("items"), Some(Value::Array(_))) {
            // Draft-04 reads `additionalItems` only beside an `items` array.
            return false;
        }
        let items_free: bool = allows_any(additional_items.as_ref());
        let properties_free: bool = allows_any(object.get("additionalProperties"));
        if items_free && properties_free {
            return false;
        }
        let old: String = format!("{}/additionalItems", item.old);
        let new: String = format!("{}/additionalProperties", item.new);
        if additional_items.as_ref() == object.get("additionalProperties") {
            self.moved.insert(old, new);
            return false;
        }
        let only = |name: &str| -> bool {
            types_of(object).is_some_and(|types: Vec<&str>| types == [name])
        };
        let (only_arrays, only_objects): (bool, bool) = (only("array"), only("object"));
        if only_arrays {
            // Every instance is an array: draft-04's `additionalProperties` checks nothing, and
            // here it would check only extra items.
            object.remove("additionalProperties");
            let Some(additional_items) = additional_items.filter(|_| !items_free) else {
                return false;
            };
            if !additional_items.is_object() {
                self.moved.insert(old, new);
            }
            object.insert("additionalProperties".to_string(), additional_items);
            return true;
        }
        if only_objects {
            // No instance is an array, so `additionalItems` checks nothing.
            return false;
        }
        let keyword: &str = if items_free {
            "additionalProperties"
        } else {
            "additionalItems"
        };
        self.report(keyword, &item.new);
        false
    }

    /// Takes `object`'s `dependencies` and returns what each property `requires` in drafts 00
    /// to 02; a name with no `properties` entry gets one here.
    fn dependencies(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
    ) -> HashMap<String, Requires> {
        let Some(dependencies) = object.remove("dependencies") else {
            return HashMap::new();
        };
        let Value::Object(dependencies) = dependencies else {
            self.report("dependencies", &item.new);
            return HashMap::new();
        };
        let mut requires: HashMap<String, Requires> = HashMap::new();
        for (name, dependency) in dependencies {
            let escaped: String = escape_pointer_token(&name);
            let (value, old): (Value, String) = match dependency {
                Value::Array(names) => match <[Value; 1]>::try_from(names) {
                    Ok([name @ Value::String(_)]) => (name, String::new()),
                    Ok(_) => {
                        self.report("dependencies", &item.new);
                        continue;
                    }
                    Err(names) if names.is_empty() => continue,
                    Err(names) if !names.iter().all(Value::is_string) => {
                        self.report("dependencies", &item.new);
                        continue;
                    }
                    // Each name is a property the schema requires. A schema written here has no
                    // position before the rewrite, so it is given its new one.
                    Err(names) => (
                        json!({"required": names}),
                        format!("{}/properties/{escaped}/requires", item.new),
                    ),
                },
                Value::Object(_) => (dependency, format!("{}/dependencies/{escaped}", item.old)),
                _ => {
                    self.report("dependencies", &item.new);
                    continue;
                }
            };
            requires.insert(name, Requires { value, old });
        }
        let held = |name: &String| -> bool {
            object
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties: &Map<String, Value>| properties.contains_key(name))
        };
        let unheld: Vec<String> = requires
            .keys()
            .filter(|name| !held(name))
            .cloned()
            .collect();
        if unheld.is_empty() {
            return requires;
        }
        if let Some(entry) = self.unheld_entry(object, item) {
            let properties: &mut Value = object
                .entry("properties")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(properties) = properties {
                for name in unheld {
                    properties.insert(name, entry.clone());
                }
            }
        }
        requires
    }

    /// Takes `object`'s `required` array and returns the names its `properties` hold; a name
    /// they do not hold gets an entry here.
    fn required_properties(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
    ) -> HashSet<String> {
        let Some(required) = object.remove("required") else {
            return HashSet::new();
        };
        let Value::Array(names) = required else {
            self.report("required", &item.new);
            return HashSet::new();
        };
        let mut held: HashSet<String> = HashSet::new();
        let mut unheld: Vec<String> = Vec::new();
        for name in names {
            let Value::String(name) = name else {
                continue;
            };
            let in_properties: bool = object
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties: &Map<String, Value>| properties.contains_key(&name));
            if in_properties {
                held.insert(name);
            } else {
                unheld.push(name);
            }
        }
        if unheld.is_empty() {
            return held;
        }
        let Some(entry) = self.unheld_entry(object, item) else {
            return held;
        };
        let properties: &mut Value = object
            .entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(properties) = properties {
            for name in unheld {
                properties.insert(name.clone(), entry.clone());
                held.insert(name);
            }
        }
        held
    }

    /// The `properties` entry of a name `object`'s `properties` do not hold: one that allows
    /// what `additionalProperties` allows (a `$ref` to it), since a name in `properties` is no
    /// longer checked by `additionalProperties`. `None`, reported, when `patternProperties`
    /// may read the name instead.
    fn unheld_entry(&mut self, object: &Map<String, Value>, item: &Item) -> Option<Value> {
        let additional: Option<&Value> = object.get("additionalProperties");
        let constrains: bool = !allows_any(additional);
        let patterns: bool = object
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|patterns: &Map<String, Value>| !patterns.is_empty());
        if constrains && patterns {
            // Which of `patternProperties` and `additionalProperties` reads the name depends on
            // the patterns; a `properties` entry would stop both. Drafts 00 to 02 report
            // `patternProperties` itself.
            if !self.before_03() {
                self.report("patternProperties", &item.new);
            }
            return None;
        }
        // Written at the old position, as every `$ref` is, so the ref pass moves it.
        let resource_root: &str = &self.resources[item.resource].old;
        let additional_ref: String = format!(
            "#{}",
            pointer_to_fragment(&format!(
                "{}/additionalProperties",
                item.old.strip_prefix(resource_root).unwrap_or(&item.old)
            ))
        );
        // The walk marks each entry, and rewrites `false` and the `$ref`.
        Some(match additional {
            Some(Value::Bool(false)) => Value::Bool(false),
            _ if constrains => json!({"$ref": additional_ref}),
            _ => json!({}),
        })
    }

    /// Rewrites `allOf`, `anyOf`, `oneOf` and `not` as `extends`, `type` and `disallow`, and
    /// pushes the schemas they hold at their new positions.
    fn combinators(&mut self, object: &mut Map<String, Value>, item: &Item, stack: &mut Vec<Item>) {
        let all_of: Option<Value> = object.remove("allOf");
        let any_of: Option<Value> = object.remove("anyOf");
        let one_of: Option<Value> = object.remove("oneOf");
        let not: Option<Value> = object.remove("not");
        if let Some(Value::Array(branches)) = &one_of
            && !pairwise_disjoint(branches)
        {
            self.report("oneOf", &item.new);
        }
        let mut extends: Vec<Value> = Vec::new();
        if let Some(Value::Array(schemas)) = all_of {
            for (index, schema) in schemas.into_iter().enumerate() {
                let child: Item = item.child(
                    &format!("/allOf/{index}"),
                    &format!("/extends/{index}"),
                    false,
                );
                self.place(&schema, child, stack);
                extends.push(schema_object(schema));
            }
        }
        // Each disjunction: the keyword it was (`None` for `type`) and its value.
        let mut disjunctions: Vec<(Option<&str>, Value)> = Vec::new();
        if (any_of.is_some() || one_of.is_some())
            && let Some(types) = object.remove("type")
        {
            disjunctions.push((None, types));
        }
        if let Some(any_of) = any_of {
            disjunctions.push((Some("anyOf"), any_of));
        }
        if let Some(one_of) = one_of {
            disjunctions.push((Some("oneOf"), one_of));
        }
        // The last stays in `type`; each other one goes into an `extends` entry.
        let last: Option<(Option<&str>, Value)> = disjunctions.pop();
        for (keyword, value) in disjunctions {
            let at: String = format!("/extends/{}", extends.len());
            let value: Value = self.disjunction(keyword, value, item, &at, stack);
            extends.push(json!({"type": value}));
        }
        if let Some((keyword, value)) = last {
            let value: Value = self.disjunction(keyword, value, item, "", stack);
            object.insert("type".to_string(), value);
        }
        if !extends.is_empty() {
            object.insert("extends".to_string(), Value::Array(extends));
        }
        if let Some(schema) = not {
            if self.before_03() {
                // These drafts' `disallow` holds only type names.
                match disallowed_types(&schema) {
                    Some(types) => {
                        object.insert("disallow".to_string(), types);
                    }
                    None => self.report("not", &item.new),
                }
            } else {
                self.place(&schema, item.child("/not", "/disallow/0", false), stack);
                object.insert(
                    "disallow".to_string(),
                    Value::Array(vec![schema_object(schema)]),
                );
            }
        }
    }

    /// Pushes `child`, the new position of `schema`, to be rewritten; a boolean `schema` is
    /// already rewritten by [`schema_object`], so only its position is recorded.
    fn place(&mut self, schema: &Value, child: Item, stack: &mut Vec<Item>) {
        if schema.is_object() {
            stack.push(child);
        } else {
            self.moved.insert(child.old, child.new.clone());
            self.schemas.insert(child.new);
        }
    }

    /// The `type` value of a disjunction placed at `at` below `item`: a `type` as written, or
    /// the schemas of `keyword`, each pushed at its new position.
    fn disjunction(
        &mut self,
        keyword: Option<&str>,
        value: Value,
        item: &Item,
        at: &str,
        stack: &mut Vec<Item>,
    ) -> Value {
        let (Some(keyword), Value::Array(schemas)) = (keyword, &value) else {
            return value;
        };
        let mut types: Vec<Value> = Vec::with_capacity(schemas.len());
        for (index, schema) in schemas.iter().enumerate() {
            let child: Item = item.child(
                &format!("/{keyword}/{index}"),
                &format!("{at}/type/{index}"),
                false,
            );
            self.place(schema, child, stack);
            types.push(schema_object(schema.clone()));
        }
        Value::Array(types)
    }

    /// Pushes the subschemas of `object` that stay where they are. `required` names the
    /// `properties` entries required, `dependents` what each property requires (drafts 00 to
    /// 02), and `additional_old` is where the `additionalProperties` schema was before the
    /// rewrite, below `item`.
    fn push_subschemas(
        &self,
        object: &Map<String, Value>,
        item: &Item,
        required: &HashSet<String>,
        mut dependents: HashMap<String, Requires>,
        additional_old: &str,
        stack: &mut Vec<Item>,
    ) {
        let before_03: bool = self.before_03();
        for keyword in [
            "properties",
            "patternProperties",
            "dependencies",
            "definitions",
        ] {
            if let Some(Value::Object(entries)) = object.get(keyword) {
                for (name, schema) in entries {
                    let property: bool = keyword == "properties";
                    // Draft-03 marks each required property, drafts 00 to 02 each other one.
                    let marked: bool = property && required.contains(name) != before_03;
                    let held: Option<Requires> = if property {
                        dependents.remove(name)
                    } else {
                        None
                    };
                    // Drafts 00 to 02 read every property's schema as an object.
                    if schema.is_object() || marked || held.is_some() || (property && before_03) {
                        let at: String = format!("/{keyword}/{}", escape_pointer_token(name));
                        let mut child: Item = item.child(&at, &at, marked);
                        child.requires = held;
                        stack.push(child);
                    }
                }
            }
        }
        if let Some(Value::Object(_)) = object.get("additionalProperties") {
            stack.push(item.child(additional_old, "/additionalProperties", false));
        }
        if let Some(Value::Object(_)) = object.get("additionalItems") {
            stack.push(item.child("/additionalItems", "/additionalItems", false));
        }
        match object.get("items") {
            Some(Value::Object(_)) => stack.push(item.child("/items", "/items", false)),
            Some(Value::Array(schemas)) => {
                for (index, schema) in schemas.iter().enumerate() {
                    if schema.is_object() {
                        let at: String = format!("/items/{index}");
                        stack.push(item.child(&at, &at, false));
                    }
                }
            }
            _ => {}
        }
    }

    /// Points the `$ref` of `object` (found at `site`) at the rewritten position of its
    /// target, in the written draft's fragment form, or reports it when the rewrite holds no
    /// schema there or the draft has no form for it.
    fn rewrite_ref(&mut self, object: &mut Map<String, Value>, site: &RefSite) {
        let Some(Value::String(reference)) = object.get("$ref") else {
            return;
        };
        let Some(pointer) = same_document_pointer(reference) else {
            let fragment: Option<&str> = reference
                .split_once('#')
                .map(|(_, fragment): (&str, &str)| fragment);
            let unrepresentable: bool = if self.before_03() {
                // Drafts 00 to 02 read a fragment one property name at a time, by the
                // fragment resolution of the document it points into.
                fragment.is_some_and(|fragment: &str| !fragment.is_empty())
            } else {
                // A ref to another resource: only its pointer could name a moved position.
                fragment
                    .and_then(fragment_to_pointer)
                    .is_some_and(|pointer| {
                        pointer.starts_with('/')
                            && pointer.split('/').any(|token: &str| MOVED.contains(&token))
                    })
            };
            if unrepresentable {
                self.report("$ref", &site.new);
            }
            return;
        };
        let resource: &Resource = &self.resources[site.resource];
        let old: String = format!("{}{pointer}", resource.old);
        let new: String = moved_to(&self.moved, &old);
        if !self.schemas.contains(&new) {
            self.report("$ref", &site.new);
            return;
        }
        let delimiter: Option<char> = self.delimiter();
        if new == old && delimiter.is_none() {
            return;
        }
        let Some(relative) = new.strip_prefix(resource.new.as_str()) else {
            self.report("$ref", &site.new);
            return;
        };
        let fragment: Option<String> = match delimiter {
            None => Some(pointer_to_fragment(relative).into_owned()),
            Some(delimiter) => delimited_fragment(relative, delimiter),
        };
        let Some(fragment) = fragment else {
            self.report("$ref", &site.new);
            return;
        };
        object.insert("$ref".to_string(), Value::String(format!("#{fragment}")));
    }
}

/// The `$ref` strings of `body` and `definitions`: the JSON Pointer of each fragment, except
/// the empty one and plain names (neither names a property's schema), and whether any names a
/// URI (text before its `#`), which may be a schema's `id`. An explicit stack.
fn ref_targets(body: &Value, definitions: &Map<String, Value>) -> (Vec<String>, bool) {
    let mut pointers: Vec<String> = Vec::new();
    let mut uris: bool = false;
    let mut stack: Vec<&Value> = vec![body];
    stack.extend(definitions.values());
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(reference)) = object.get("$ref") {
                    uris |= !reference.starts_with('#');
                }
                if let Some(Value::String(reference)) = object.get("$ref")
                    && let Some(pointer) = reference
                        .split_once('#')
                        .and_then(|(_, fragment): (&str, &str)| fragment_to_pointer(fragment))
                    && pointer.starts_with('/')
                {
                    pointers.push(pointer.into_owned());
                }
                stack.extend(object.values());
            }
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    (pointers, uris)
}

/// Where the rewrite moved the location `old`: below the deepest moved schema holding it, or
/// `old` itself when none did. Each prefix that ends at a token boundary is looked up,
/// deepest first.
fn moved_to(moved: &HashMap<String, String>, old: &str) -> String {
    std::iter::once(old.len())
        .chain(old.rmatch_indices('/').map(|(boundary, _)| boundary))
        .find_map(|boundary: usize| {
            moved
                .get(&old[..boundary])
                .map(|new: &String| format!("{new}{}", &old[boundary..]))
        })
        .unwrap_or_else(|| old.to_string())
}

/// The JSON Pointer `pointer` as a fragment of drafts 00 to 02: its property names, each
/// URI-encoded with `delimiter` percent-encoded, joined by `delimiter` (draft-02 §6.2.1, §6.2.2). The
/// root is the empty fragment. `None` for a pointer through an empty name, which these
/// fragments cannot spell.
fn delimited_fragment(pointer: &str, delimiter: char) -> Option<String> {
    let mut fragment: String = String::with_capacity(pointer.len());
    for (index, token) in pointer.split('/').skip(1).enumerate() {
        let name: String = decode_token(token).ok()?;
        if name.is_empty() {
            return None;
        }
        if index > 0 {
            fragment.push(delimiter);
        }
        for c in name.chars() {
            if c == delimiter {
                push_percent_encoded(c, &mut fragment);
            } else {
                push_fragment_char(c, &mut fragment);
            }
        }
    }
    Some(fragment)
}

/// The number of decimal places `n` of a `multipleOf` of exactly `10^-n` (`1`, `0.1`, `1e-7`),
/// which draft-00 and -01 write as `maxDecimal: n`; `None` for any other divisor. Read from the
/// number's decimal text by value, so `0.1` is one place (not the binary fraction nearest it) and
/// `10e-1` is `1`.
fn decimal_places(divisor: &Value) -> Option<u64> {
    let Value::Number(number) = divisor else {
        return None;
    };
    let text: String = number.to_string();
    let (mantissa, exponent): (&str, i64) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse().ok()?),
        None => (text.as_str(), 0),
    };
    let (whole, fraction): (&str, &str) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    // The value is `digits * 10^scale`; it is `10^-n` when its significant digits are `1`.
    let digits: String = format!("{whole}{fraction}");
    let digits: &str = digits.trim_start_matches('0');
    let significant: &str = digits.trim_end_matches('0');
    if significant != "1" {
        return None;
    }
    let trailing: i64 = i64::try_from(digits.len() - significant.len()).ok()?;
    let scale: i64 = exponent - i64::try_from(fraction.len()).ok()? + trailing;
    u64::try_from(-scale).ok()
}

/// Whether `schema` (absent, `true` or `{}`) allows every value.
fn allows_any(schema: Option<&Value>) -> bool {
    match schema {
        None | Some(Value::Bool(true)) => true,
        Some(Value::Object(object)) => object.is_empty(),
        Some(_) => false,
    }
}

/// The `disallow` of drafts 00 to 02 that rejects what `schema` accepts, when it names only
/// types: `{}` is `["any"]`, `{"type": "string"}` is `["string"]`. `None` for any other schema.
fn disallowed_types(schema: &Value) -> Option<Value> {
    let object: &Map<String, Value> = schema.as_object()?;
    let mut assertions = object
        .iter()
        .filter(|(keyword, _): &(&String, &Value)| !ANNOTATIONS.contains(&keyword.as_str()));
    let Some((keyword, types)) = assertions.next() else {
        return Some(json!(["any"]));
    };
    if keyword != "type" || assertions.next().is_some() {
        return None;
    }
    match types {
        Value::String(name) => Some(json!([name])),
        Value::Array(names) if !names.is_empty() && names.iter().all(Value::is_string) => {
            Some(Value::Array(names.clone()))
        }
        _ => None,
    }
}

/// `schema` as a schema object: `true` is `{}`, `false` a schema that disallows every type.
fn schema_object(schema: Value) -> Value {
    match schema {
        Value::Bool(true) => json!({}),
        Value::Bool(false) => json!({"disallow": ["any"]}),
        schema => schema,
    }
}

// --- whether no instance satisfies two branches of a `oneOf` ---

/// Whether no instance is valid against two of `branches`, as far as their types, enums and
/// required properties show; `false` when that is not certain.
fn pairwise_disjoint(branches: &[Value]) -> bool {
    branches
        .iter()
        .enumerate()
        .all(|(index, a)| branches[index + 1..].iter().all(|b: &Value| disjoint(a, b)))
}

/// A branch and the inline schemas of its `allOf`, every one of which an instance satisfies. A
/// schema holding `$ref` is left out: draft-04 and draft-03 replace it with the `$ref`'s target
/// (draft-04 core §7, draft-03 §5.28), so the keywords beside the `$ref` say nothing.
fn conjuncts(schema: &Value) -> Vec<&Map<String, Value>> {
    let Some(object) = schema.as_object().filter(|object| !holds_ref(object)) else {
        return Vec::new();
    };
    let mut conjuncts: Vec<&Map<String, Value>> = vec![object];
    if let Some(Value::Array(all_of)) = object.get("allOf") {
        conjuncts.extend(
            all_of
                .iter()
                .filter_map(Value::as_object)
                .filter(|object: &&Map<String, Value>| !holds_ref(object)),
        );
    }
    conjuncts
}

/// Whether `schema` holds `$ref`, which replaces it in draft-04 and draft-03.
fn holds_ref(schema: &Map<String, Value>) -> bool {
    schema.contains_key("$ref")
}

fn disjoint(a: &Value, b: &Value) -> bool {
    let a: Vec<&Map<String, Value>> = conjuncts(a);
    let b: Vec<&Map<String, Value>> = conjuncts(b);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let leaves: bool = a.iter().any(|x: &&Map<String, Value>| {
        b.iter()
            .any(|y: &&Map<String, Value>| leaves_disjoint(x, y))
    });
    leaves || keys_disjoint(&a, &b) || keys_disjoint(&b, &a)
}

/// Whether `a` admits only objects that hold a property `b` forbids, or one whose values no
/// instance satisfies both of.
fn keys_disjoint(a: &[&Map<String, Value>], b: &[&Map<String, Value>]) -> bool {
    if !only_objects(a) {
        return false;
    }
    required_names(a).into_iter().any(|name: &str| {
        forbids(b, name)
            || (only_objects(b)
                && required_names(b).contains(&name)
                && property_schemas(a, name).into_iter().any(|x| {
                    property_schemas(b, name)
                        .into_iter()
                        .any(|y| leaves_disjoint(x, y))
                }))
    })
}

fn only_objects(conjuncts: &[&Map<String, Value>]) -> bool {
    conjuncts.iter().any(|object: &&Map<String, Value>| {
        types_of(object).is_some_and(|types: Vec<&str>| types == ["object"])
    })
}

fn required_names<'a>(conjuncts: &[&'a Map<String, Value>]) -> Vec<&'a str> {
    conjuncts
        .iter()
        .filter_map(|object: &&Map<String, Value>| object.get("required"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn property_schemas<'a>(
    conjuncts: &[&'a Map<String, Value>],
    name: &str,
) -> Vec<&'a Map<String, Value>> {
    conjuncts
        .iter()
        .filter_map(|object: &&Map<String, Value>| object.get("properties"))
        .filter_map(|properties: &Value| properties.get(name))
        .filter_map(Value::as_object)
        .filter(|schema: &&Map<String, Value>| !holds_ref(schema))
        .collect()
}

/// Whether every object a conjunct admits lacks the property `name`.
fn forbids(conjuncts: &[&Map<String, Value>], name: &str) -> bool {
    conjuncts.iter().any(|object: &&Map<String, Value>| {
        let properties: Option<&Map<String, Value>> =
            object.get("properties").and_then(Value::as_object);
        if let Some(schema) = properties.and_then(|properties| properties.get(name)) {
            return never(schema);
        }
        let patterns: bool = object
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|patterns: &Map<String, Value>| !patterns.is_empty());
        !patterns && object.get("additionalProperties").is_some_and(never)
    })
}

/// Whether no instance is valid against `schema`: `false`, or `{"not": {}}`.
fn never(schema: &Value) -> bool {
    match schema {
        Value::Bool(value) => !value,
        Value::Object(object) => {
            object.len() == 1
                && object
                    .get("not")
                    .is_some_and(|not: &Value| not.as_object().is_some_and(Map::is_empty))
        }
        _ => false,
    }
}

/// The types `schema`'s `type` names, if it has one.
fn types_of(schema: &Map<String, Value>) -> Option<Vec<&str>> {
    match schema.get("type")? {
        Value::String(name) => Some(vec![name.as_str()]),
        Value::Array(names) => names.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

/// Whether two type names share an instance: `integer` is a `number`.
fn types_overlap(a: &str, b: &str) -> bool {
    a == b || matches!((a, b), ("integer", "number") | ("number", "integer"))
}

/// Whether the JSON type of `value` is one of `types`.
fn has_type(value: &Value, types: &[&str]) -> bool {
    types.iter().any(|name: &&str| match (*name, value) {
        ("null", Value::Null)
        | ("boolean", Value::Bool(_))
        | ("string", Value::String(_))
        | ("array", Value::Array(_))
        | ("object", Value::Object(_))
        | ("number", Value::Number(_)) => true,
        // An integral number is an integer in some drafts; counting it keeps this conservative.
        ("integer", Value::Number(number)) => {
            number.as_f64().is_some_and(|n: f64| n.fract() == 0.0)
        }
        _ => false,
    })
}

/// Whether `a` and `b` disagree on every instance by their `type` and `enum` alone.
fn leaves_disjoint(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let types: (Option<Vec<&str>>, Option<Vec<&str>>) = (types_of(a), types_of(b));
    if let (Some(x), Some(y)) = &types
        && !x
            .iter()
            .any(|t: &&str| y.iter().any(|u: &&str| types_overlap(t, u)))
    {
        return true;
    }
    let enums: (Option<&Vec<Value>>, Option<&Vec<Value>>) = (
        a.get("enum").and_then(Value::as_array),
        b.get("enum").and_then(Value::as_array),
    );
    if let (Some(x), Some(y)) = enums
        && !x
            .iter()
            .any(|v: &Value| y.iter().any(|w: &Value| same_instance(v, w)))
    {
        return true;
    }
    let enum_outside = |values: Option<&Vec<Value>>, types: &Option<Vec<&str>>| -> bool {
        match (values, types) {
            (Some(values), Some(types)) => {
                !values.iter().any(|value: &Value| has_type(value, types))
            }
            _ => false,
        }
    };
    enum_outside(enums.0, &types.1) || enum_outside(enums.1, &types.0)
}

/// Whether two JSON values are the same instance: numbers by value (`1` is `1.0`). An explicit
/// stack, so nesting depth costs no call stack.
fn same_instance(a: &Value, b: &Value) -> bool {
    let mut pairs: Vec<(&Value, &Value)> = vec![(a, b)];
    while let Some(pair) = pairs.pop() {
        match pair {
            (Value::Number(x), Value::Number(y)) => {
                if x != y && x.as_f64() != y.as_f64() {
                    return false;
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                pairs.extend(x.iter().zip(y));
            }
            (Value::Object(x), Value::Object(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (key, value) in x {
                    let Some(other) = y.get(key) else {
                        return false;
                    };
                    pairs.push((value, other));
                }
            }
            (x, y) => {
                if x != y {
                    return false;
                }
            }
        }
    }
    true
}

/// The draft-03 reader the tests check each rewritten document with.
#[cfg(test)]
#[path = "../../tests/draft_03/mod.rs"]
mod draft_03_reader;

/// The drafts 00 to 02 reader the tests check each rewritten document with.
#[cfg(test)]
#[path = "../../tests/draft_00_02/mod.rs"]
mod draft_00_02_reader;

#[cfg(test)]
#[path = "draft_00_02_tests.rs"]
mod draft_00_02_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_schema::Schema;
    use std::sync::OnceLock;

    /// `body` (a draft-04 document with no definitions) rewritten in draft-03, the errors, and
    /// whether the rewritten document conforms to the draft-03 metaschema.
    fn rewritten(mut body: Value) -> (Value, Vec<ReverseCodeGenError>, bool) {
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        rewrite(
            TargetDialect::Draft03,
            &mut body,
            &mut Map::new(),
            "/definitions",
            &mut errors,
        );
        let conforms: bool = conforms(&body);
        (body, errors, conforms)
    }

    /// Whether `document` conforms to the draft-03 metaschema.
    fn conforms(document: &Value) -> bool {
        static METASCHEMA: OnceLock<Schema> = OnceLock::new();
        let metaschema: &Schema = METASCHEMA.get_or_init(|| {
            Schema::try_from(draft_03_reader::metaschema().to_string()).expect("metaschema")
        });
        crate::validate(metaschema, document).is_ok()
    }

    fn unrepresentable(keyword: &str, pointer: &str) -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft03,
            keyword: keyword.to_string(),
            pointer: pointer.to_string(),
        }
    }

    #[test]
    fn all_of_becomes_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"extends": [{"type": "string"}, {"maxLength": 3}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"allOf": [{"type": "string"}, {"maxLength": 3}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_becomes_a_type_of_schemas() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"type": [{"type": "string"}, {"type": "null"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"anyOf": [{"type": "string"}, {"type": "null"}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn equal_any_of_branches_become_distinct_schemas() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"type": [{"type": "string"}, {"type": "string", "extends": [{}]}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"anyOf": [{"type": "string"}, {"type": "string"}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_exclusive_bound_without_its_bound_is_dropped() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"maximum": 3, "exclusiveMaximum": true}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"exclusiveMinimum": true, "maximum": 3, "exclusiveMaximum": true}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_beside_any_of_moves_into_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": "object"}],
                "type": [
                    {"properties": {"a": {"required": true}}},
                    {"properties": {"b": {"required": true}}}
                ]
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "type": "object",
            "anyOf": [{"required": ["a"]}, {"properties": {"b": {}}, "required": ["b"]}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_beside_one_of_moves_into_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": [{"type": "string"}, {"type": "number"}]}],
                "type": [{"type": "string"}, {"type": "number"}]
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "anyOf": [{"type": "string"}, {"type": "number"}],
            "oneOf": [{"type": "string"}, {"type": "number"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_disjoint_types_becomes_a_type_of_schemas() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"type": [{"type": "string", "enum": ["a"]}, {"type": "object"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "oneOf": [{"type": "string", "enum": ["a"]}, {"type": "object"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_tagged_objects_becomes_a_type_of_schemas() {
        let tagged = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"type": "string", "enum": [tag]}},
                "required": ["kind"]
            })
        };
        let marked = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"type": "string", "enum": [tag], "required": true}}
            })
        };
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": [marked("a"), marked("b")]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"oneOf": [tagged("a"), tagged("b")]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_closed_objects_with_different_keys_is_disjoint() {
        let closed = |key: &str| -> Value {
            json!({
                "type": "object",
                "properties": {key: {}},
                "required": [key],
                "additionalProperties": false
            })
        };
        let expected: bool = true;
        let actual: bool = pairwise_disjoint(&[closed("a"), closed("b")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_branch_forbids_the_other_branch_key_is_disjoint() {
        let expected: bool = true;
        let actual: bool = pairwise_disjoint(&[
            json!({"type": "object", "properties": {"b": {"not": {}}}, "required": ["a"]}),
            json!({"type": "object", "properties": {"a": {"not": {}}}, "required": ["b"]}),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_integer_and_a_number_overlap() {
        let expected: bool = false;
        let actual: bool =
            pairwise_disjoint(&[json!({"type": "integer"}), json!({"type": "number"})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enums_holding_the_same_number_overlap() {
        let expected: bool = false;
        let actual: bool = pairwise_disjoint(&[json!({"enum": [1]}), json!({"enum": [1.0]})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_branches_may_overlap_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"oneOf": [{"type": "string"}, {"maxLength": 3}]}));
        assert_eq!(expected, actual);
    }

    /// Draft-04 and draft-03 replace a schema holding `$ref` with its target, so what sits beside
    /// the `$ref` proves nothing.
    #[test]
    fn a_one_of_whose_branches_differ_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [
                {"$ref": "#/definitions/S", "type": "string"},
                {"$ref": "#/definitions/S", "type": "number"}
            ]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_all_of_entry_differs_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [
                {"allOf": [{"$ref": "#/definitions/S", "type": "string"}]},
                {"type": "number"}
            ]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_tags_differ_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let tagged = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"$ref": "#/definitions/S", "enum": [tag]}},
                "required": ["kind"]
            })
        };
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [tagged("a"), tagged("b")]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn not_becomes_disallow() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"disallow": [{"type": "string"}]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"not": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_false_branch_disallows_any_type() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"extends": [{"disallow": ["any"]}]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({"allOf": [false]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_becomes_a_boolean_on_each_property() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {"type": "string", "required": true}, "b": {}}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"type": "string"}, "b": {}},
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_ref_property_goes_into_extends_beside_required() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"extends": [{"$ref": "#/definitions/A"}], "required": true}},
                "definitions": {"A": {}}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"$ref": "#/definitions/A"}},
            "required": ["a"],
            "definitions": {"A": {}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_required_property_schema_points_past_the_mark() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {
                "a": {"extends": [{"type": "string"}], "required": true},
                "b": {"$ref": "#/properties/a/extends/0"}
            }}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_required_property_schema_accepts_what_draft_04_does() {
        let body: Value = json!({
            "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
            "required": ["a"]
        });
        let instances: Vec<Value> = vec![
            json!({}),
            json!({"a": "x"}),
            json!({"b": "x"}),
            json!({"a": "x", "b": 1}),
        ];
        let accepts = |mut document: Value, instance: &Value| -> bool {
            document["$schema"] = json!("http://json-schema.org/draft-04/schema#");
            let schema: Schema = Schema::try_from(document.to_string()).expect("schema");
            crate::validate(&schema, instance).is_ok()
        };
        let expected: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| accepts(body.clone(), instance))
            .collect();
        let (document, _, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(body);
        let read: Value = draft_03_reader::to_draft_04(document);
        let actual: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| accepts(read.clone(), instance))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_uri_ref_to_a_required_property_schema_points_past_the_mark() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {
                "a": {"extends": [{"id": "http://x.test/a", "type": "string"}], "required": true},
                "b": {"$ref": "http://x.test/a"}
            }}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {
                "a": {"id": "http://x.test/a", "type": "string"},
                "b": {"$ref": "http://x.test/a"}
            },
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_uri_ref_to_a_required_property_schema_accepts_what_draft_04_does() {
        let body: Value = json!({
            "properties": {
                "a": {"id": "http://x.test/a", "type": "string"},
                "b": {"$ref": "http://x.test/a"}
            },
            "required": ["a"]
        });
        let instances: Vec<Value> = vec![
            json!({}),
            json!({"a": "x"}),
            json!({"b": "x"}),
            json!({"a": "x", "b": 1}),
        ];
        let accepts = |mut document: Value, instance: &Value| -> bool {
            document["$schema"] = json!("http://json-schema.org/draft-04/schema#");
            let schema: Schema = Schema::try_from(document.to_string()).expect("schema");
            crate::validate(&schema, instance).is_ok()
        };
        let expected: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| accepts(body.clone(), instance))
            .collect();
        let (document, _, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(body);
        let read: Value = draft_03_reader::to_draft_04(document);
        let actual: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| accepts(read.clone(), instance))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_schema_with_its_own_required_keeps_both() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {
                "properties": {"b": {"required": true}},
                "required": true
            }}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"properties": {"b": {}}, "required": ["b"]}},
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_without_a_property_gets_one() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {"required": true}}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({"required": ["a"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_closed_off_by_additional_properties_disallows_any_type() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"required": true, "disallow": ["any"]}},
                "additionalProperties": false
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"required": ["a"], "additionalProperties": false}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_under_additional_properties_refers_to_them() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {
                    "required": true,
                    "extends": [{"$ref": "#/additionalProperties"}]
                }},
                "additionalProperties": {"type": "string"}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "required": ["a"],
            "additionalProperties": {"type": "string"}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_under_patterns_and_additional_properties_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("patternProperties", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "required": ["a"],
            "patternProperties": {"^a": {}},
            "additionalProperties": false
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_becomes_divisible_by() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": "number", "divisibleBy": 1}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"type": "number", "multipleOf": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_and_hostname_formats_take_their_draft_03_names() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"items": [{"format": "ip-address"}, {"format": "host-name"}, {"format": "uri"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "items": [{"format": "ipv4"}, {"format": "hostname"}, {"format": "uri"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn property_count_bounds_are_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![
            unrepresentable("minProperties", "/properties/a"),
            unrepresentable("maxProperties", "/properties/a"),
        ];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"minProperties": 1, "maxProperties": 2}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_03_keyword_held_as_an_unknown_keyword_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("extends", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"extends": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_plain_name_id_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("id", "/definitions/A")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"definitions": {"A": {"id": "#a"}}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_moved_schema_names_its_new_position() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": [{"type": "string"}, {"type": "null"}]}],
                "properties": {"a": {"$ref": "#/extends/0/type/1"}}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "allOf": [{"anyOf": [{"type": "string"}, {"type": "null"}]}],
            "properties": {"a": {"$ref": "#/allOf/0/anyOf/1"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_a_resource_names_its_new_position_in_that_resource() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"definitions": {"A": {
                "id": "https://example.com/a.json",
                "disallow": [{"type": "string"}],
                "properties": {"a": {"$ref": "#/disallow/0"}}
            }}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"definitions": {"A": {
                "id": "https://example.com/a.json",
                "not": {"type": "string"},
                "properties": {"a": {"$ref": "#/not"}}
            }}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_definition_is_kept() {
        let mut body: Value = json!({"properties": {"a": {"$ref": "#/definitions/A/allOf/0"}}});
        let mut definitions: Map<String, Value> =
            Map::from_iter([("A".to_string(), json!({"allOf": [{"type": "string"}]}))]);
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        rewrite(
            TargetDialect::Draft03,
            &mut body,
            &mut definitions,
            "/definitions",
            &mut errors,
        );
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"$ref": "#/definitions/A/extends/0"}},
                "definitions": {"A": {"extends": [{"type": "string"}]}}
            }),
            vec![],
            true,
        );
        if let Value::Object(root) = &mut body {
            root.insert("definitions".to_string(), Value::Object(definitions));
        }
        let conforms: bool = conforms(&body);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = (body, errors, conforms);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_location_holding_no_schema_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$ref", "/properties/a")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "x-schemas": {"s": {"type": "string"}},
            "properties": {"a": {"$ref": "#/x-schemas/s"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_another_resource_through_a_moved_keyword_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$ref", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"$ref": "https://example.com/a.json#/allOf/0"}));
        assert_eq!(expected, actual);
    }

    /// The written metaschema's URI replaces the root's own `$schema` after the rewrite.
    #[test]
    fn a_root_schema_uri_is_dropped() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": "string"}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string"
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_schema_uri_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$schema", "/properties/a")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"$schema": "http://json-schema.org/draft-04/schema#"}}
        }));
        assert_eq!(expected, actual);
    }
}
