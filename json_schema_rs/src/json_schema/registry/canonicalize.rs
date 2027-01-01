//! [`Registry::canonicalize`]: the root document in one normal form.

use super::bundle::{Moves, rewrite_refs};
use super::dereference::{at_mut, subschema_paths};
use super::{Registry, Scope};
use crate::json_schema::dialect::{Dialect, ExclusiveBounds, VocabularyKind};
use crate::json_schema::draft3;
use crate::number::{JsonEqKey, as_integer, cmp_num};
use serde_json::{Map, Number, Value};
use std::cmp::Ordering;
use std::collections::HashSet;

/// One step of the walk over the document's subschemas.
enum Step {
    /// Queue the schema at this path (in the document) and its subschemas, in scope.
    Enter(Vec<String>, Scope),
    /// Rewrite the schema at this path, whose subschemas are rewritten already.
    Leave(Vec<String>, Dialect),
}

/// `type` names in their canonical order.
const TYPE_ORDER: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// The validation keywords whose value is a number or holds instance values, where a number
/// counts by its value alone, not its spelling.
const NUMBER_KEYWORDS: [&str; 17] = [
    "const",
    "divisibleBy",
    "enum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "maxContains",
    "maxDecimal",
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
];

impl Registry<'_> {
    /// The root document rewritten into one normal form, so that schemas written differently
    /// but meaning the same compare equal more often, and tools read a simpler schema.
    ///
    /// Each rewrite keeps the verdict and the annotations of every instance, in every draft
    /// it applies to, and only where the keyword's vocabulary is active:
    ///
    /// - `type`: an array is deduplicated and sorted, `integer` beside `number` is dropped
    ///   (every integer is a number), and one type is written as a string.
    /// - A whole number in `const`, `enum` (nested values included), a bound, `multipleOf` or a
    ///   count keyword is written as an integer (`2.0` and `2e0` as `2`, `-0.0` as `0`). A
    ///   decimal is taken as `f64` reads it, so one that rounds to a whole number is written as
    ///   that number (`0.99999999999999999999` as `1`), and one that reads as 2^53 or more in magnitude is
    ///   kept, since it may be a rounded neighbour. With the `arbitrary-precision` feature every
    ///   digit counts, and only whole numbers beyond `i128` are kept.
    /// - `enum` is deduplicated by JSON Schema equality (`1` equals `1.0`; of equal values the
    ///   shortest spelling is kept) and sorted; an `enum` of one value becomes `const` (from
    ///   draft 6). `required` and the lists of `dependentRequired` and of the array form of
    ///   `dependencies` are deduplicated and sorted.
    /// - Assertions that accept everything are dropped: `minLength`, `minItems` and
    ///   `minProperties` of `0`, `minContains` of `1`, `uniqueItems: false`, `required: []`,
    ///   an empty list in `dependentRequired` or `dependencies`, and draft 4's
    ///   `exclusiveMinimum` / `exclusiveMaximum` of `false`.
    /// - Keywords left empty are dropped: `dependentRequired`, `dependencies`,
    ///   `patternProperties` and `dependentSchemas` of `{}`.
    /// - Of `minimum` and a numeric `exclusiveMinimum` (from draft 6), the looser bound is
    ///   dropped; likewise for `maximum` and `exclusiveMaximum`.
    /// - A schema left empty (`{}`) becomes `true` (from draft 6).
    /// - Keywords are in sorted order.
    ///
    /// No rewrite moves or removes a subschema, so every JSON Pointer into the document still
    /// reaches the same schema, and a `$ref` is kept as written, except that one read under
    /// [`JsonSchemaSettings::lenient_refs`](crate::JsonSchemaSettings::lenient_refs) is
    /// percent-encoded as it was read (`#/$defs/A<B>` as `#/$defs/A%3CB%3E`), so one meaning has
    /// one spelling and the output needs no setting. The value of `contentSchema` is itself an
    /// annotation, so no other rewrite touches it: only such a `$ref` in it changes.
    /// Canonicalizing the output returns it unchanged.
    ///
    /// ```
    /// use json_schema_rs::{JsonSchemaSettings, Registry, Schema};
    /// use serde_json::{Value, json};
    ///
    /// let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    /// let root: Schema = Schema::new_from_serde_value(
    ///     &json!({"type": ["number", "integer"], "enum": [3], "minimum": 1, "exclusiveMinimum": 2}),
    ///     &settings,
    /// )
    /// .unwrap();
    /// let registry: Registry<'_> = Registry::builder().build(&root).unwrap();
    /// let canonical: Value = registry.canonicalize().unwrap();
    /// assert_eq!(json!({"const": 3, "exclusiveMinimum": 2, "type": "number"}), canonical);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the [`serde_json::Error`] of a document that cannot be serialized to JSON.
    pub fn canonicalize(&self) -> Result<Value, serde_json::Error> {
        let mut documents: Vec<Option<Value>> = vec![None; self.documents.len()];
        let mut output: Value = self.document_value(&mut documents, 0)?.clone();
        if self.documents[0].lenient_refs {
            rewrite_refs(
                self,
                &mut output,
                self.root_scope(),
                Some(&Moves::default()),
                &self.reference_targets(),
            );
        }
        let mut stack: Vec<Step> = vec![Step::Enter(Vec::new(), self.root_scope())];
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(path, scope) => {
                    let Some(Value::Object(object)) = at_mut(&mut output, &path) else {
                        continue;
                    };
                    let scope: Scope = self.enter_raw(scope, object);
                    let dialect: Dialect = self.dialect(scope);
                    let mut children: Vec<Vec<String>> = subschema_paths(object, dialect);
                    // The value of `contentSchema` is the annotation it produces (2020-12
                    // validation §8.5), so no rewrite here enters it (`rewrite_refs` above encodes
                    // the lenient `$ref`s in it).
                    children.retain(|child| child.first().is_none_or(|k| k != "contentSchema"));
                    stack.push(Step::Leave(path.clone(), dialect));
                    for child in children {
                        let mut child_path: Vec<String> = path.clone();
                        child_path.extend(child);
                        stack.push(Step::Enter(child_path, scope));
                    }
                }
                Step::Leave(path, dialect) => {
                    let Some(slot) = at_mut(&mut output, &path) else {
                        continue;
                    };
                    if let Value::Object(object) = slot {
                        rewrite(object, dialect);
                        if dialect.strict_draft3() && !dialect.before_draft2() {
                            for keyword in ["type", "disallow"] {
                                if let Some(Value::Array(schemas)) = object.get_mut(keyword) {
                                    draft3::make_distinct(schemas);
                                }
                            }
                        }
                        if object.is_empty() && dialect.boolean_schemas() {
                            *slot = Value::Bool(true);
                        }
                    }
                }
            }
        }
        Ok(output)
    }
}

/// Applies every rewrite to one schema object, whose subschemas are canonical already.
fn rewrite(object: &mut Map<String, Value>, dialect: Dialect) {
    let validation: bool = dialect.vocabulary_active(VocabularyKind::Validation);
    if validation {
        rewrite_assertions(object, dialect);
    }
    if dialect.vocabulary_active(VocabularyKind::Applicator) {
        rewrite_applicators(object, dialect, validation);
    }
}

/// The rewrites of the validation vocabulary's keywords.
fn rewrite_assertions(object: &mut Map<String, Value>, dialect: Dialect) {
    let defines = |keyword: &str| dialect.keyword(keyword).is_some();
    if defines("type") {
        canonical_type(object);
    }
    for keyword in NUMBER_KEYWORDS {
        if defines(keyword)
            && let Some(value) = object.get_mut(keyword)
        {
            canonical_numbers(value);
        }
    }
    if defines("enum")
        && let Some(Value::Array(values)) = object.get_mut("enum")
    {
        canonical_enum(values);
        if values.len() == 1 && defines("const") && !object.contains_key("const") {
            let Some(Value::Array(mut values)) = object.remove("enum") else {
                unreachable!("matched an array above");
            };
            object.insert("const".to_string(), values.remove(0));
        }
    }
    if defines("required")
        && let Some(Value::Array(names)) = object.get_mut("required")
        && names.iter().all(Value::is_string)
    {
        sort_and_dedup_names(names);
        if names.is_empty() {
            object.remove("required");
        }
    }
    // Draft 3's own, in the schema of a property.
    if defines("required")
        && dialect.strict_draft3()
        && object.get("required") == Some(&Value::Bool(false))
    {
        object.remove("required");
    }
    if defines("dependentRequired")
        && let Some(Value::Object(map)) = object.get_mut("dependentRequired")
        && map.values().all(is_name_list)
    {
        canonical_name_lists(map);
        if map.is_empty() {
            object.remove("dependentRequired");
        }
    }
    for (keyword, accepts_all) in [
        ("minLength", 0),
        ("minItems", 0),
        ("minProperties", 0),
        ("minContains", 1),
    ] {
        if defines(keyword)
            && let Some(Value::Number(n)) = object.get(keyword)
            && compare(n, &Number::from(accepts_all)) == Some(Ordering::Equal)
        {
            object.remove(keyword);
        }
    }
    if defines("uniqueItems") && object.get("uniqueItems") == Some(&Value::Bool(false)) {
        object.remove("uniqueItems");
    }
    match dialect.exclusive_bounds {
        ExclusiveBounds::BooleanModifier => {
            for keyword in ["exclusiveMinimum", "exclusiveMaximum"] {
                if defines(keyword) && object.get(keyword) == Some(&Value::Bool(false)) {
                    object.remove(keyword);
                }
            }
        }
        ExclusiveBounds::Numeric => {
            drop_looser_bound(object, "minimum", "exclusiveMinimum", Ordering::Less);
            drop_looser_bound(object, "maximum", "exclusiveMaximum", Ordering::Greater);
        }
    }
}

/// The rewrites of the applicator vocabulary's keywords. None removes a subschema: an empty
/// map holds none, and the array form of `dependencies` is not one. An empty
/// `patternProperties` or `dependentSchemas` applies to no member, so it asserts nothing and
/// annotates no name. `validation` is whether the array form of `dependencies` asserts.
fn rewrite_applicators(object: &mut Map<String, Value>, dialect: Dialect, validation: bool) {
    let defines = |keyword: &str| dialect.keyword(keyword).is_some();
    if validation
        && defines("dependencies")
        && let Some(Value::Object(map)) = object.get_mut("dependencies")
    {
        canonical_name_lists(map);
    }
    for keyword in ["dependencies", "dependentSchemas", "patternProperties"] {
        if defines(keyword)
            && let Some(Value::Object(map)) = object.get(keyword)
            && map.is_empty()
        {
            object.remove(keyword);
        }
    }
}

/// `type` deduplicated and sorted, `integer` dropped beside `number`, one type as a string.
fn canonical_type(object: &mut Map<String, Value>) {
    let Some(Value::Array(types)) = object.get("type") else {
        return;
    };
    let mut names: Vec<&str> = Vec::with_capacity(types.len());
    for value in types {
        match value.as_str() {
            Some(name) if TYPE_ORDER.contains(&name) => names.push(name),
            // Not a type name: the schema is invalid against its metaschema, left alone.
            _ => return,
        }
    }
    if names.is_empty() {
        return;
    }
    let has_number: bool = names.contains(&"number");
    let canonical: Vec<Value> = TYPE_ORDER
        .iter()
        .filter(|name| names.contains(name) && !(**name == "integer" && has_number))
        .map(|name| Value::String((*name).to_string()))
        .collect();
    let value: Value = match <[Value; 1]>::try_from(canonical) {
        Ok([single]) => single,
        Err(canonical) => Value::Array(canonical),
    };
    object.insert("type".to_string(), value);
}

/// Every whole number in `value`, however deep, written as an integer where [`as_integer`] can.
fn canonical_numbers(value: &mut Value) {
    let mut stack: Vec<&mut Value> = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::Number(n) => {
                if let Some(integer) = as_integer(n) {
                    *n = integer;
                }
            }
            Value::Array(items) => stack.extend(items),
            Value::Object(map) => stack.extend(map.values_mut()),
            Value::Null | Value::Bool(_) | Value::String(_) => {}
        }
    }
}

/// `enum` values with each set of equal ones (JSON Schema equality, as the validator reads
/// `enum`: `1` equals `1.0`) kept once, in its shortest spelling (then the first by JSON text),
/// sorted by their JSON text. The kept spelling depends only on the set of spellings, not on
/// their order.
fn canonical_enum(values: &mut Vec<Value>) {
    let mut keyed: Vec<(String, Value)> = values
        .drain(..)
        .map(|value| (value.to_string(), value))
        .collect();
    keyed.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
    let mut seen: HashSet<JsonEqKey<'_, Value>> = HashSet::with_capacity(keyed.len());
    let first: Vec<bool> = keyed
        .iter()
        .map(|(_, value)| seen.insert(JsonEqKey(value)))
        .collect();
    drop(seen);
    let mut kept: Vec<(String, Value)> = keyed
        .into_iter()
        .zip(first)
        .filter_map(|(entry, first)| first.then_some(entry))
        .collect();
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    values.extend(kept.into_iter().map(|(_, value)| value));
}

/// Whether `value` is an array of strings (property names).
fn is_name_list(value: &Value) -> bool {
    matches!(value, Value::Array(names) if names.iter().all(Value::is_string))
}

/// Each array of property names in `map` (`dependentRequired`, the array form of
/// `dependencies`) deduplicated and sorted, and dropped when empty: it requires nothing. Other
/// values (subschemas of `dependencies`) are left alone.
fn canonical_name_lists(map: &mut Map<String, Value>) {
    map.retain(|_, value| {
        if !is_name_list(value) {
            return true;
        }
        let Value::Array(names) = value else {
            unreachable!("checked to be an array above");
        };
        sort_and_dedup_names(names);
        !names.is_empty()
    });
}

/// Property names sorted, with equal ones once.
fn sort_and_dedup_names(names: &mut Vec<Value>) {
    names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    names.dedup();
}

/// Of `inclusive` and the numeric `exclusive` bound, drops the one the other implies. `tighter`
/// is how a tighter bound compares: `Less` for lower bounds read as `exclusive >= inclusive`,
/// `Greater` for upper bounds read as `exclusive <= inclusive`.
fn drop_looser_bound(
    object: &mut Map<String, Value>,
    inclusive: &str,
    exclusive: &str,
    tighter: Ordering,
) {
    let (Some(Value::Number(inclusive_bound)), Some(Value::Number(exclusive_bound))) =
        (object.get(inclusive), object.get(exclusive))
    else {
        return;
    };
    match compare(exclusive_bound, inclusive_bound) {
        // The inclusive bound is strictly tighter: every instance it accepts passes the
        // exclusive one.
        Some(ordering) if ordering == tighter => {
            object.remove(exclusive);
        }
        // Equal or looser: the exclusive bound implies the inclusive one.
        Some(_) => {
            object.remove(inclusive);
        }
        None => {}
    }
}

/// The exact order of two JSON numbers as parsed, or `None` when it cannot be decided exactly:
/// an integer beyond `f64`'s exact range next to a decimal, or a decimal whose text `f64` does
/// not hold (see [`exact_f64`]). With `arbitrary-precision` it is always the order the
/// validator uses.
fn compare(a: &Number, b: &Number) -> Option<Ordering> {
    if cfg!(feature = "arbitrary-precision") {
        return Some(cmp_num(a, b));
    }
    match (integer(a), integer(b)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => exact_f64(a)?.partial_cmp(&exact_f64(b)?),
    }
}

/// `n` as an integer, when it is written as one.
fn integer(n: &Number) -> Option<i128> {
    n.as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
}

/// `n` as an `f64`, when the `f64` is exactly `n`.
fn exact_f64(n: &Number) -> Option<f64> {
    /// Integers up to this magnitude are exact in `f64`.
    const EXACT_INTEGERS: i128 = 1 << 53;
    if let Some(i) = integer(n) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "the magnitude is checked to be exact in f64"
        )]
        return (i.abs() <= EXACT_INTEGERS).then_some(i as f64);
    }
    let f: f64 = n.as_f64()?;
    // The parser has usually rounded a decimal to `f64` already, and this always holds. When
    // another crate turns on `serde_json/arbitrary_precision`, `n` is the text as written, and
    // only a decimal written the way `f64` displays it is compared.
    (Number::from_f64(f)?.to_string() == n.to_string()).then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledSchema, JsonSchemaSettings, Output, OutputFormat, Schema};
    use serde_json::json;

    /// The canonical form of `root`.
    fn canonicalize(root: &Value) -> Value {
        let schema: Schema = Schema::try_from(root).expect("parse root");
        let registry: Registry<'_> = Registry::builder().build(&schema).expect("build registry");
        registry.canonicalize().expect("canonicalize")
    }

    /// The verdict of each of `instances` against `root`, then against its canonical form.
    fn verdicts(root: &Value, instances: &[Value]) -> (Vec<bool>, Vec<bool>) {
        let compile = |value: &Value| -> Vec<bool> {
            let schema: Schema = Schema::try_from(value).expect("parse");
            let registry: Registry<'_> = Registry::builder().build(&schema).expect("build");
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile");
            instances.iter().map(|i| compiled.is_valid(i)).collect()
        };
        (compile(root), compile(&canonicalize(root)))
    }

    /// The `basic` output, annotations included, of each of `instances` against `root`, then
    /// against its canonical form.
    fn outputs(root: &Value, instances: &[Value]) -> (Vec<Value>, Vec<Value>) {
        let evaluate = |value: &Value| -> Vec<Value> {
            let schema: Schema = Schema::try_from(value).expect("parse");
            let registry: Registry<'_> = Registry::builder().build(&schema).expect("build");
            let compiled: CompiledSchema = CompiledSchema::builder()
                .annotations(true)
                .build(&registry)
                .expect("compile");
            instances
                .iter()
                .map(|i| {
                    let output: Output = compiled.evaluate(i, OutputFormat::Basic);
                    serde_json::to_value(&output).expect("output serializes")
                })
                .collect()
        };
        (evaluate(root), evaluate(&canonicalize(root)))
    }

    /// `root` canonicalized, and its canonical form canonicalized again.
    fn twice(root: &Value) -> (Value, Value) {
        let once: Value = canonicalize(root);
        let again: Value = canonicalize(&once);
        (once, again)
    }

    // --- type ---

    #[test]
    fn type_array_is_deduplicated_and_sorted() {
        let expected: Value = json!({"type": ["null", "object", "string"]});
        let actual: Value = canonicalize(&json!({"type": ["string", "null", "object", "null"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_beside_number_is_dropped() {
        let expected: Value = json!({"type": ["null", "number"]});
        let actual: Value = canonicalize(&json!({"type": ["integer", "null", "number"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_array_of_one_becomes_a_string() {
        let expected: Value = json!({"type": "number"});
        let actual: Value = canonicalize(&json!({"type": ["number", "integer"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_alone_is_kept() {
        let expected: Value = json!({"type": "integer"});
        let actual: Value = canonicalize(&json!({"type": ["integer"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_and_number_keep_their_verdicts() {
        let instances: Vec<Value> = vec![json!(1), json!(1.5), json!("1"), json!(null)];
        let (expected, actual): (Vec<bool>, Vec<bool>) =
            verdicts(&json!({"type": ["integer", "number"]}), &instances);
        assert_eq!(expected, actual);
    }

    // --- enum, const, required ---

    #[test]
    fn enum_is_deduplicated_and_sorted() {
        let expected: Value = json!({"enum": ["a", 1, 2]});
        let actual: Value = canonicalize(&json!({"enum": ["a", 2, 1, 2]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_default_is_kept() {
        let expected: Value =
            json!({"properties": {"z": {"default": null, "type": ["null", "string"]}}});
        let actual: Value = canonicalize(
            &json!({"properties": {"z": {"type": ["string", "null"], "default": null}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn absent_default_stays_absent() {
        let expected: Value = json!({"properties": {"z": {"type": ["null", "string"]}}});
        let actual: Value =
            canonicalize(&json!({"properties": {"z": {"type": ["string", "null"]}}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_const_enum_and_examples_are_kept() {
        let expected: Value = json!({"properties": {
            "c": {"const": null},
            "e": {"enum": [1, null]},
            "x": {"examples": [null]}
        }});
        let actual: Value = canonicalize(&json!({"properties": {
            "c": {"const": null},
            "e": {"enum": [1, null]},
            "x": {"examples": [null]}
        }}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_of_one_value_becomes_const() {
        let expected: Value = json!({"const": {"a": 1}});
        let actual: Value = canonicalize(&json!({"enum": [{"a": 1}, {"a": 1}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_of_one_value_beside_const_is_kept() {
        let expected: Value = json!({"const": 1, "enum": [2]});
        let actual: Value = canonicalize(&json!({"const": 1, "enum": [2]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_enum_of_one_value_stays_enum() {
        let expected: Value =
            json!({"$schema": "http://json-schema.org/draft-04/schema#", "enum": [1]});
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_equal_numbers_become_one_const() {
        let expected: Vec<Value> = vec![
            json!({"const": 1}),
            json!({"const": 1}),
            json!({"const": 0}),
            json!({"const": 100}),
            json!({"const": [1]}),
            json!({"const": {"a": 1}}),
            json!({"const": {"a": 1, "b": 2}}),
        ];
        let actual: Vec<Value> = [
            json!({"enum": [1, 1]}),
            json!({"enum": [1, 1.0]}),
            json!({"enum": [0, -0.0]}),
            json!({"enum": [1e2, 100, 100.0]}),
            json!({"enum": [[1], [1.0]]}),
            json!({"enum": [{"a": 1}, {"a": 1.0}]}),
            json!({"enum": [{"a": 1, "b": 2}, {"b": 2, "a": 1}]}),
        ]
        .iter()
        .map(canonicalize)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_keeps_the_shortest_spelling_whatever_the_order() {
        let expected: Vec<Value> = vec![json!({"enum": ["a", 1, 2.5]}); 3];
        let actual: Vec<Value> = [
            json!({"enum": [1.0, "a", 2.5, 1]}),
            json!({"enum": [1, 2.5, 1.0, "a"]}),
            json!({"enum": ["a", 1.0, 2.5, 1, 1.0]}),
        ]
        .iter()
        .map(canonicalize)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_whole_decimals_become_integers() {
        let expected: Value = json!({"enum": [1, 2.5]});
        let actual: Value = canonicalize(&json!({"enum": [1.0, 2.5]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_unequal_numbers_stay_apart() {
        let expected: Value = json!({"enum": [1, 1.5, [1, 2], [2, 1]]});
        let actual: Value = canonicalize(&json!({"enum": [[2, 1], 1.5, [1, 2.0], 1]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_enum_equal_numbers_are_deduplicated_and_stay_enum() {
        let expected: Value =
            json!({"$schema": "http://json-schema.org/draft-04/schema#", "enum": [1]});
        let actual: Value = canonicalize(
            &json!({"$schema": "http://json-schema.org/draft-04/schema#", "enum": [1.0, 1]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_equal_numbers_keep_their_verdicts() {
        let instances: Vec<Value> = vec![
            json!(0),
            json!(-0.0),
            json!(1),
            json!(1.0),
            json!(100),
            json!([1.0]),
            json!({"a": 1.0}),
            json!(2),
        ];
        let (expected, actual): (Vec<bool>, Vec<bool>) = verdicts(
            &json!({"anyOf": [
                {"enum": [1, 1.0]},
                {"enum": [0, -0.0]},
                {"enum": [1e2, 100, 100.0]},
                {"enum": [[1], [1.0]]},
                {"enum": [{"a": 1}, {"a": 1.0}]}
            ]}),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_canonical_form_is_idempotent() {
        let (expected, actual): (Value, Value) =
            twice(&json!({"enum": [1.0, [1.0], {"a": 1}, 1, [1], {"a": 1.0}, 2.5]}));
        assert_eq!(expected, actual);
    }

    // --- whole numbers ---

    /// `text` parsed, so that numbers keep the spelling `json!` would lose.
    fn parse(text: &str) -> Value {
        serde_json::from_str(text).expect("JSON")
    }

    /// The canonical form of each schema text, as text.
    fn canonical_texts(schemas: &[&str]) -> Vec<String> {
        schemas
            .iter()
            .map(|text| canonicalize(&parse(text)).to_string())
            .collect()
    }

    #[test]
    fn whole_decimals_in_const_become_integers() {
        let expected: Vec<&str> = vec![
            r#"{"const":2}"#,
            r#"{"const":-2}"#,
            r#"{"const":0}"#,
            r#"{"const":0}"#,
            r#"{"const":0}"#,
            r#"{"const":100}"#,
            r#"{"const":15}"#,
            r#"{"const":3}"#,
            r#"{"const":[1,{"a":[2,2.5]}]}"#,
            r#"{"const":9007199254740991}"#,
        ];
        let actual: Vec<String> = canonical_texts(&[
            r#"{"const":2.0}"#,
            r#"{"const":-2.0}"#,
            r#"{"const":0.0}"#,
            r#"{"const":-0.0}"#,
            r#"{"const":-0}"#,
            r#"{"const":1e2}"#,
            r#"{"const":1.5E+1}"#,
            r#"{"const":300e-2}"#,
            r#"{"const":[1.0,{"a":[2.0,2.5]}]}"#,
            r#"{"const":9007199254740991.0}"#,
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn whole_decimals_of_every_number_keyword_become_integers() {
        let expected: Vec<String> = NUMBER_KEYWORDS[3..]
            .iter()
            .filter(|keyword| **keyword != "maxDecimal")
            .map(|keyword| format!(r#"{{"not":{{"{keyword}":2}},"{keyword}":2}}"#))
            .map(|text| canonicalize(&parse(&text)).to_string())
            .collect();
        let actual: Vec<String> = NUMBER_KEYWORDS[3..]
            .iter()
            .filter(|keyword| **keyword != "maxDecimal")
            .map(|keyword| format!(r#"{{"not":{{"{keyword}":2.0}},"{keyword}":2.0}}"#))
            .map(|text| canonicalize(&parse(&text)).to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_whole_decimals_become_integers() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "enum": [1, 2],
            "exclusiveMinimum": true,
            "minimum": 1,
            "multipleOf": 1
        });
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "enum": [2.0, 1.0],
            "exclusiveMinimum": true,
            "minimum": 1.0,
            "multipleOf": 1.0
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn decimals_with_a_fraction_are_kept() {
        let expected: Value = json!({"const": [0.5, -1.5, 1e-7], "minimum": 2.5});
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn numbers_in_annotations_and_unknown_keywords_are_left_as_written() {
        let expected: &str = r#"{"contentSchema":{"const":2.0},"default":2.0,"examples":[2.0],"x-limit":{"minimum":2.0}}"#;
        let actual: String = canonicalize(&parse(expected)).to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn whole_decimals_in_a_deep_const_become_integers() {
        let nested = |number: Value| (0..100).fold(number, |value, _| json!([value]));
        let expected: Value = json!({"const": nested(json!(1))});
        let actual: Value = canonicalize(&json!({"const": nested(json!(1.0))}));
        assert_eq!(expected, actual);
    }

    /// From 2^53 a decimal may have been rounded when it was read, so it is not rewritten.
    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn whole_decimals_that_may_be_rounded_are_kept() {
        let expected: Vec<Value> = vec![
            json!({"const": 9_007_199_254_740_992.0}),
            json!({"const": 9_007_199_254_740_992.0}),
            json!({"minimum": -9_007_199_254_740_992.0}),
            json!({"const": 1e20}),
            json!({"const": 1e300}),
        ];
        let actual: Vec<Value> = [
            r#"{"const":9007199254740993.0}"#,
            r#"{"const":9007199254740992.0}"#,
            r#"{"minimum":-9007199254740993.0}"#,
            r#"{"const":100000000000000000000}"#,
            r#"{"const":1e300}"#,
        ]
        .iter()
        .map(|text| canonicalize(&parse(text)))
        .collect();
        assert_eq!(expected, actual);
    }

    /// Every number keeps its digits, so any whole number within `i128` becomes an integer.
    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn whole_decimals_within_i128_become_integers_with_arbitrary_precision() {
        let expected: Vec<&str> = vec![
            r#"{"const":9007199254740993}"#,
            r#"{"minimum":-9007199254740993}"#,
            r#"{"const":18446744073709551616}"#,
            r#"{"const":100000000000000000000}"#,
            r#"{"const":170141183460469231731687303715884105727}"#,
            r#"{"const":-170141183460469231731687303715884105728}"#,
        ];
        let actual: Vec<String> = canonical_texts(&[
            r#"{"const":9007199254740993.0}"#,
            r#"{"minimum":-9007199254740993.0}"#,
            r#"{"const":18446744073709551616.0}"#,
            r#"{"const":1e20}"#,
            r#"{"const":170141183460469231731687303715884105727.0}"#,
            r#"{"const":-170141183460469231731687303715884105728.0}"#,
        ]);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn whole_decimals_beyond_i128_are_kept_with_arbitrary_precision() {
        let expected: Vec<&str> = vec![
            r#"{"const":170141183460469231731687303715884105728.0}"#,
            r#"{"const":1e+100000000000}"#,
        ];
        let actual: Vec<String> = canonical_texts(&expected);
        assert_eq!(expected, actual);
    }

    /// Two numbers one apart that `f64` cannot tell apart are two `enum` values.
    #[test]
    fn enum_neighbours_beyond_exact_f64_range_stay_apart() {
        let expected: &str = if cfg!(feature = "arbitrary-precision") {
            r#"{"enum":[9007199254740992,9007199254740993]}"#
        } else {
            r#"{"enum":[9007199254740992.0,9007199254740993]}"#
        };
        let actual: String =
            canonicalize(&parse(r#"{"enum":[9007199254740993,9007199254740992.0]}"#)).to_string();
        assert_eq!(expected, actual);
    }

    /// Numbers around every limit of the rewrite, in several spellings.
    const NUMBERS: [&str; 18] = [
        "0",
        "-0.0",
        "1",
        "2.0",
        "2.5",
        "-2.0",
        "1e2",
        "100",
        "9007199254740991.0",
        "9007199254740992",
        "9007199254740992.0",
        "9007199254740993",
        "9007199254740993.0",
        "18446744073709551615",
        "18446744073709551615.0",
        "18446744073709551616.0",
        "1e20",
        "1e300",
    ];

    #[test]
    fn whole_numbers_keep_their_verdicts() {
        let instances: Vec<Value> = NUMBERS
            .iter()
            .flat_map(|n| [parse(n), parse(&format!("[{n}]"))])
            .collect();
        let schemas: Vec<Value> = NUMBERS
            .iter()
            .flat_map(|n| {
                let mut texts: Vec<String> = vec![
                    format!(r#"{{"const":{n}}}"#),
                    format!(r#"{{"const":[{n}]}}"#),
                    format!(r#"{{"enum":[{n},[{n}],1.0]}}"#),
                    format!(r#"{{"minimum":{n}}}"#),
                    format!(r#"{{"maximum":{n}}}"#),
                    format!(r#"{{"minimum":{n},"exclusiveMinimum":2.0}}"#),
                    format!(r#"{{"maximum":{n},"exclusiveMaximum":100.0}}"#),
                ];
                if !matches!(*n, "0" | "-0.0" | "-2.0") {
                    texts.push(format!(r#"{{"multipleOf":{n}}}"#));
                }
                texts
            })
            .map(|text| parse(&text))
            .collect();
        let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) = schemas
            .iter()
            .map(|schema| verdicts(schema, &instances))
            .unzip();
        assert_eq!(expected, actual);
    }

    #[test]
    fn whole_numbers_canonical_form_is_idempotent() {
        let (expected, actual): (Vec<Value>, Vec<Value>) = NUMBERS
            .iter()
            .map(|n| {
                twice(&parse(&format!(
                    r#"{{"enum":[{n},[{n}],1.0,"a"],"minimum":{n},"exclusiveMinimum":2.0}}"#
                )))
            })
            .unzip();
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_is_deduplicated_and_sorted() {
        let expected: Value = json!({"required": ["a", "b"]});
        let actual: Value = canonicalize(&json!({"required": ["b", "a", "b"]}));
        assert_eq!(expected, actual);
    }

    // --- dependentRequired, dependencies, empty maps ---

    #[test]
    fn dependent_required_lists_are_deduplicated_and_sorted() {
        let expected: Value = json!({"dependentRequired": {"c": ["a", "d"]}});
        let actual: Value = canonicalize(&json!({"dependentRequired": {"c": ["d", "d", "a"]}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_required_empty_list_is_dropped() {
        let expected: Value = json!({"dependentRequired": {"c": ["d"]}});
        let actual: Value = canonicalize(&json!({"dependentRequired": {"a": [], "c": ["d"]}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_required_left_empty_is_dropped() {
        let expected: Vec<Value> = vec![json!(true), json!(true)];
        let actual: Vec<Value> = [
            json!({"dependentRequired": {"a": []}}),
            json!({"dependentRequired": {}}),
        ]
        .iter()
        .map(canonicalize)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_dependent_required_is_not_a_keyword() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "dependentRequired": {"a": [], "c": ["d", "d"]},
            "dependentSchemas": {},
            "properties": {"x": {"dependentRequired": {}}}
        });
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_dependencies_name_lists_are_canonical_and_schemas_are_kept() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "dependencies": {"b": true, "c": ["a", "d"], "e": {"type": "string"}}
        });
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "dependencies": {"a": [], "b": {}, "c": ["d", "d", "a"], "e": {"type": ["string"]}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dependencies_left_empty_is_dropped_and_the_schema_stays_an_object() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-04/schema#"});
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "dependencies": {"a": []},
            "patternProperties": {}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_empty_dependencies_subschema_stays_an_object() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"x": {}}
        });
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"x": {"dependencies": {}}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependencies_in_2020_12_name_lists_are_canonical() {
        let expected: Value = json!({"dependencies": {"c": ["a", "d"]}});
        let actual: Value = canonicalize(&json!({"dependencies": {"a": [], "c": ["d", "a", "d"]}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_pattern_properties_and_dependent_schemas_are_dropped() {
        let expected: Vec<Value> = vec![
            json!(true),
            json!(true),
            json!(true),
            json!({"$schema": "https://json-schema.org/draft/2019-09/schema"}),
        ];
        let actual: Vec<Value> = [
            json!({"properties": {}}),
            json!({"patternProperties": {}}),
            json!({"dependentSchemas": {}}),
            json!({"$schema": "https://json-schema.org/draft/2019-09/schema",
                   "dependentSchemas": {}, "patternProperties": {}}),
        ]
        .iter()
        .map(canonicalize)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_empty_pattern_properties_and_dependent_schemas_are_kept() {
        let expected: Value = json!({
            "dependentSchemas": {"a": true},
            "patternProperties": {"^x": true}
        });
        let actual: Value = canonicalize(&json!({
            "dependentSchemas": {"a": {}},
            "patternProperties": {"^x": {}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_keep_their_verdicts() {
        let instances: Vec<Value> = vec![
            json!({}),
            json!({"c": 1}),
            json!({"c": 1, "d": 1}),
            json!({"c": 1, "a": 1, "d": 1}),
            json!({"a": 1, "x": 1}),
            json!("c"),
        ];
        let (expected, actual): (Vec<bool>, Vec<bool>) = verdicts(
            &json!({
                "dependentRequired": {"a": [], "c": ["d", "d", "a"]},
                "dependentSchemas": {},
                "patternProperties": {},
                "properties": {"x": {"dependencies": {"y": [], "z": ["y", "y"]}}},
                "unevaluatedProperties": false
            }),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_dependencies_keep_their_verdicts() {
        let instances: Vec<Value> = vec![
            json!({}),
            json!({"a": 1}),
            json!({"c": 1}),
            json!({"c": 1, "a": 1, "d": 1}),
            json!({"e": 1}),
            json!({"e": "x"}),
        ];
        let (expected, actual): (Vec<bool>, Vec<bool>) = verdicts(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "dependencies": {"a": [], "c": ["d", "d", "a"], "e": {"required": []}}
            }),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dropped_empty_maps_keep_their_annotations() {
        let instances: Vec<Value> = vec![json!({}), json!({"a": 1, "x": 2}), json!([1])];
        let (expected, actual): (Vec<Value>, Vec<Value>) = outputs(
            &json!({
                "dependentRequired": {"a": []},
                "dependentSchemas": {},
                "patternProperties": {},
                "properties": {"x": true},
                "title": "t",
                "unevaluatedProperties": {"title": "u"}
            }),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_canonical_form_is_idempotent() {
        let (expected, actual): (Value, Value) = twice(&json!({
            "dependentRequired": {"a": [], "c": ["d", "d", "a"], "b": ["b"]},
            "dependencies": {"x": [], "y": {}, "z": ["b", "a"]},
            "dependentSchemas": {"q": {"patternProperties": {}}},
            "patternProperties": {}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_of_an_inactive_applicator_vocabulary_are_left_alone() {
        let metaschema: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/meta/validation-only",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true
            }
        });
        let root: Value = json!({
            "$schema": "https://example.com/meta/validation-only",
            "dependencies": {"a": [], "c": ["d", "d"]},
            "dependentSchemas": {},
            "patternProperties": {}
        });
        let schema: Schema = Schema::try_from(&root).expect("parse root");
        let registry: Registry<'_> = Registry::builder()
            .document("https://example.com/meta/validation-only", metaschema)
            .build(&schema)
            .expect("build registry");
        let expected: Value = root.clone();
        let actual: Value = registry.canonicalize().expect("canonicalize");
        assert_eq!(expected, actual);
    }

    // --- contentSchema ---

    #[test]
    fn content_schema_is_left_as_written() {
        let expected: Value = json!({
            "contentMediaType": "application/json",
            "contentSchema": {"enum": [1, 1], "minLength": 0, "type": ["string", "string"]}
        });
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_content_schema_stays_empty() {
        let expected: Value = json!({
            "contentMediaType": "application/json",
            "contentSchema": {},
            "properties": {"a": {"contentSchema": {"properties": {}}}}
        });
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_schema_beside_rewrites_is_left_as_written() {
        let expected: Value = json!({
            "contentMediaType": "application/json",
            "contentSchema": {"type": ["string", "string"]},
            "type": "string"
        });
        let actual: Value = canonicalize(&json!({
            "contentMediaType": "application/json",
            "contentSchema": {"type": ["string", "string"]},
            "type": ["string"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_schema_keeps_its_annotation() {
        let instances: Vec<Value> = vec![json!("x"), json!("{}"), json!(1)];
        let (expected, actual): (Vec<Value>, Vec<Value>) = outputs(
            &json!({
                "contentMediaType": "application/json",
                "contentSchema": {"minLength": 0, "enum": [1, 1], "type": ["string", "string"]},
                "properties": {"a": {"contentMediaType": "text/plain", "contentSchema": {}}}
            }),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_schema_canonical_form_is_idempotent() {
        let (expected, actual): (Value, Value) = twice(&json!({
            "contentMediaType": "application/json",
            "contentSchema": {"enum": [1, 1.0], "properties": {}},
            "enum": ["a", "a"]
        }));
        assert_eq!(expected, actual);
    }

    // --- assertions that accept everything ---

    #[test]
    fn assertions_that_accept_everything_are_dropped() {
        let expected: Value = json!({"contains": {"type": "string"}, "type": "array"});
        let actual: Value = canonicalize(&json!({
            "type": "array",
            "contains": {"type": "string", "minLength": 0},
            "minContains": 1,
            "minItems": 0,
            "minProperties": 0.0,
            "uniqueItems": false,
            "required": []
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn assertions_that_reject_something_are_kept() {
        let expected: Value = json!({"minContains": 2, "minLength": 1, "uniqueItems": true});
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_false_exclusive_bound_is_dropped() {
        let expected: Value =
            json!({"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1});
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "minimum": 1,
            "exclusiveMinimum": false
        }));
        assert_eq!(expected, actual);
    }

    // --- bounds ---

    #[test]
    fn exclusive_minimum_at_or_above_minimum_drops_minimum() {
        let expected: Value = json!({"exclusiveMaximum": 5, "exclusiveMinimum": 2});
        let actual: Value = canonicalize(&json!({
            "minimum": 2,
            "exclusiveMinimum": 2,
            "maximum": 7.5,
            "exclusiveMaximum": 5
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn minimum_above_exclusive_minimum_drops_the_exclusive_bound() {
        let expected: Value = json!({"maximum": 1.5, "minimum": 3});
        let actual: Value = canonicalize(&json!({
            "minimum": 3,
            "exclusiveMinimum": 2.5,
            "maximum": 1.5,
            "exclusiveMaximum": 2
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn bounds_keep_their_verdicts() {
        let instances: Vec<Value> = vec![json!(2), json!(2.5), json!(3), json!(5), json!(6)];
        let (expected, actual): (Vec<bool>, Vec<bool>) = verdicts(
            &json!({"minimum": 2, "exclusiveMinimum": 2, "maximum": 5, "exclusiveMaximum": 6}),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    /// Every number keeps its digits, so one of two bounds is always dropped.
    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn looser_bound_of_any_size_is_dropped_with_arbitrary_precision() {
        let expected: Vec<&str> = vec![
            r#"{"minimum":100000000000000000000}"#,
            r#"{"exclusiveMinimum":100000000000000000000}"#,
            r#"{"exclusiveMaximum":2.5}"#,
            r#"{"exclusiveMinimum":0.10000000000000000001}"#,
            r#"{"minimum":1e+100000000000}"#,
        ];
        let actual: Vec<String> = canonical_texts(&[
            r#"{"minimum":1e20,"exclusiveMinimum":2}"#,
            r#"{"minimum":1e20,"exclusiveMinimum":1e20}"#,
            r#"{"maximum":1e16,"exclusiveMaximum":2.5}"#,
            r#"{"minimum":0.1,"exclusiveMinimum":0.10000000000000000001}"#,
            r#"{"minimum":1e+100000000000,"exclusiveMinimum":1e-100000000000}"#,
        ]);
        assert_eq!(expected, actual);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn integer_beyond_exact_f64_range_beside_a_decimal_keeps_both_bounds() {
        let expected: Value =
            json!({"exclusiveMinimum": 0.5, "minimum": 9_007_199_254_740_993_i64});
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn exact_numbers_compare_exactly() {
        let expected: Vec<Option<Ordering>> = vec![
            Some(Ordering::Less),
            Some(Ordering::Equal),
            Some(Ordering::Greater),
            cfg!(feature = "arbitrary-precision").then_some(Ordering::Greater),
        ];
        let actual: Vec<Option<Ordering>> = vec![
            compare(&Number::from(-1), &Number::from(u64::MAX)),
            compare(&Number::from(2), &Number::from_f64(2.0).expect("finite")),
            compare(&Number::from_f64(0.5).expect("finite"), &Number::from(0)),
            compare(
                &Number::from(9_007_199_254_740_993_i64),
                &Number::from_f64(0.5).expect("finite"),
            ),
        ];
        assert_eq!(expected, actual);
    }

    // --- boolean schemas ---

    #[test]
    fn schema_left_empty_becomes_true() {
        let expected: Value = json!({"not": true, "properties": {"a": true, "b": true}});
        let actual: Value = canonicalize(&json!({
            "properties": {"a": {}, "b": {"minLength": 0}},
            "not": {}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_root_becomes_true() {
        let expected: Value = json!(true);
        let actual: Value = canonicalize(&json!({"uniqueItems": false}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_empty_schema_stays_an_object() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"a": {}}
        });
        let actual: Value = canonicalize(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"a": {"minLength": 0}}
        }));
        assert_eq!(expected, actual);
    }

    // --- what is left alone ---

    #[test]
    fn non_schema_values_are_left_alone() {
        let expected: Value = json!({
            "const": {"minLength": 0, "type": ["string", "string"]},
            "default": {},
            "examples": [{}]
        });
        let actual: Value = canonicalize(&expected);
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_and_their_targets_are_kept_in_place() {
        let expected: Value = json!({
            "$defs": {"name": {"type": "string"}, "any": true},
            "properties": {"a": {"$ref": "#/$defs/name"}, "b": {"$ref": "#/$defs/any"}}
        });
        let actual: Value = canonicalize(&json!({
            "$defs": {"name": {"type": ["string"]}, "any": {}},
            "properties": {"a": {"$ref": "#/$defs/name"}, "b": {"$ref": "#/$defs/any"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_of_an_inactive_vocabulary_are_left_alone() {
        let metaschema: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/meta/applicator-only",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true
            }
        });
        let root: Value = json!({
            "$schema": "https://example.com/meta/applicator-only",
            "enum": ["b", "a"],
            "minLength": 0
        });
        let schema: Schema = Schema::try_from(&root).expect("parse root");
        let registry: Registry<'_> = Registry::builder()
            .document("https://example.com/meta/applicator-only", metaschema)
            .build(&schema)
            .expect("build registry");
        let expected: Value = root.clone();
        let actual: Value = registry.canonicalize().expect("canonicalize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn canonical_schema_canonicalizes_to_itself() {
        let canonical: Value = canonicalize(&json!({
            "type": ["integer", "number", "null"],
            "enum": [3, 1, 1],
            "minimum": 0,
            "exclusiveMinimum": 0,
            "items": {"minItems": 0},
            "required": ["b", "a"]
        }));
        let expected: Value = canonical.clone();
        let actual: Value = canonicalize(&canonical);
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_are_written_encoded() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let schema: Schema = Schema::new_from_serde_value(
            &json!({
                "$defs": {"A<B>": {"type": ["string"]}, "C": {"$ref": "#/$defs/A%3CB%3E"}},
                "properties": {"a": {"$ref": "#/$defs/A<B>"}, "c": {"$ref": "#/$defs/C"}},
                "contentSchema": {"$ref": "#/$defs/A<B>"}
            }),
            &settings,
        )
        .expect("parse root");
        let registry: Registry<'_> = Registry::builder().build(&schema).expect("build registry");
        let expected: Value = json!({
            "$defs": {"A<B>": {"type": "string"}, "C": {"$ref": "#/$defs/A%3CB%3E"}},
            "contentSchema": {"$ref": "#/$defs/A%3CB%3E"},
            "properties": {"a": {"$ref": "#/$defs/A%3CB%3E"}, "c": {"$ref": "#/$defs/C"}}
        });
        let once: Value = registry.canonicalize().expect("canonicalize");
        // Read back strictly, it is canonical already.
        let actual: [Value; 2] = [once.clone(), canonicalize(&once)];
        assert_eq!([expected.clone(), expected], actual);
    }

    #[test]
    fn data_spelled_like_a_lenient_reference_elsewhere_is_kept() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let schema: Schema = Schema::new_from_serde_value(
            &json!({
                "$defs": {"A<B>": {"type": "string"}},
                "$ref": "#/x-defs/C",
                "x-defs": {"C": {"$ref": "#/$defs/A<B>"}},
                "x-data": {"$ref": "#/$defs/A<B>"}
            }),
            &settings,
        )
        .expect("parse root");
        let registry: Registry<'_> = Registry::builder().build(&schema).expect("build registry");
        let expected: Value = json!({
            "$defs": {"A<B>": {"type": "string"}},
            "$ref": "#/x-defs/C",
            "x-defs": {"C": {"$ref": "#/$defs/A%3CB%3E"}},
            "x-data": {"$ref": "#/$defs/A<B>"}
        });
        let actual: Value = registry.canonicalize().expect("canonicalize");
        assert_eq!(expected, actual);
    }
}
