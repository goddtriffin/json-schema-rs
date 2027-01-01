//! Changing an instance before validating it (see [`CompiledSchema::validate_mut`]): type
//! coercion, removing additional properties and inserting defaults.

use super::compiled::{Asked, CompiledSchema, Keyword, NodeId, PropertiesId, RegexId};
use super::error::ValidationResult;
use super::name_index::PropertyTable;
use crate::json_schema::{IntegerSemantics, JsonType, TypeSet};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;

/// How [`CompiledSchema::validate_mut`] converts a value to a type its schema asks for, like
/// ajv's `coerceTypes` (see [`CompiledSchemaBuilder::coerce_types`]).
///
/// Where `type` allows several types, the targets are tried in a fixed order, string, number /
/// integer, boolean, `null`, whatever order the schema lists them in (see
/// [`CompiledSchemaBuilder::coerce_types`]).
///
/// [`CompiledSchemaBuilder::coerce_types`]: super::CompiledSchemaBuilder::coerce_types
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoerceTypes {
    /// Between scalar types: a string that is a JSON number literal to a number, `"true"` /
    /// `"false"` to a boolean, `""` to `null`, a number, boolean or `null` to its string, and
    /// so on (ajv's `coerceTypes: true`).
    Scalars,
    /// [`Scalars`](Self::Scalars), and also a scalar to a one-item array where the schema asks
    /// for an array, and a one-item array to its item where it asks for a scalar (ajv's
    /// `coerceTypes: "array"`). A scalar is wrapped once for each nested array the schema asks
    /// for (`1` to `[[1]]`), and left as it is where a recursive schema asks for one without
    /// end, like `{"type": "array", "items": {"$ref": "#"}}`.
    Arrays,
}

/// Which members of an object [`CompiledSchema::validate_mut`] removes, like ajv's
/// `removeAdditional` (see [`CompiledSchemaBuilder::remove_additional`]).
///
/// [`CompiledSchemaBuilder::remove_additional`]: super::CompiledSchemaBuilder::remove_additional
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoveAdditional {
    /// The members the schema forbids: those `additionalProperties: false` rejects, and those
    /// `unevaluatedProperties: false` rejects whichever branches pass (ajv's
    /// `removeAdditional: true`).
    Disallowed,
    /// [`Disallowed`](Self::Disallowed), and also every member no schema declares: of an
    /// object whose schemas declare members (`properties`, `patternProperties`), those that
    /// none of them names or matches and that no `additionalProperties` or
    /// `unevaluatedProperties` schema covers, as if a missing `additionalProperties` were
    /// `false` (close to ajv's `removeAdditional: "all"`).
    Undeclared,
}

/// The changes [`CompiledSchema::validate_mut`] makes, from the
/// [`CompiledSchemaBuilder`](super::CompiledSchemaBuilder).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mutations {
    pub(crate) coerce_types: Option<CoerceTypes>,
    pub(crate) remove_additional: Option<RemoveAdditional>,
    pub(crate) apply_defaults: bool,
}

impl Mutations {
    /// Whether any change is asked for.
    pub(crate) const fn any(self) -> bool {
        self.coerce_types.is_some() || self.remove_additional.is_some() || self.apply_defaults
    }
}

/// The members a set of schemas may evaluate (or declare): those its `properties` name or its
/// `patternProperties` match, or every member when one of them has an `additionalProperties`
/// or `unevaluatedProperties` schema or a dynamic reference whose target is not known.
#[derive(Default)]
struct Declared<'s> {
    tables: Vec<PropertiesId>,
    patterns: Vec<RegexId>,
    every: bool,
    /// The names `required`, `dependentRequired` and array `dependencies` mention: not
    /// evaluated, but declared, since removing one would break the object.
    required: Vec<&'s str>,
}

/// The `type` keywords that apply to one value.
struct AppliedTypes(Vec<(TypeSet, IntegerSemantics)>);

impl AppliedTypes {
    /// Whether every one of them accepts `value`.
    fn accept(&self, value: &Value) -> bool {
        self.0
            .iter()
            .all(|(types, semantics)| types.matches(value, *semantics))
    }
}

/// The schemas applying to a scalar that arrays without end would wrap (see
/// [`CompiledSchema::wraps`]), in order, with the types the scalar has or converts to: all of the
/// scalar that decides where the wrapping ends.
type EndlessWrap = (Vec<NodeId>, [bool; 6]);

impl CompiledSchema {
    /// Changes `instance` as the builder's settings ask, then validates it like
    /// [`validate`](Self::validate). With none of them set, it is `validate`.
    ///
    /// The settings diverge from the specification, which never changes the instance:
    /// [`coerce_types`], [`remove_additional`] and [`apply_defaults`] of
    /// [`CompiledSchemaBuilder`]. [`validate`](Self::validate) and
    /// [`is_valid`](Self::is_valid) ignore them.
    ///
    /// - **Only schemas that apply whatever the value holds change it:** `$ref` and `allOf` in
    ///   place; `properties`, `patternProperties`, `additionalProperties`, `items` and
    ///   `prefixItems` (array-form `items` and `additionalItems` in earlier drafts) to members
    ///   and items. Inside `anyOf`, `oneOf`, `not`, `if` / `then` / `else`,
    ///   `dependentSchemas`, `contains`, the `unevaluated*` subschemas and dynamic references,
    ///   nothing changes: whether they apply depends on the instance.
    /// - **Each value is changed once, before its members and items:** it is coerced to a type
    ///   every `type` that applies to it accepts (with several types, tried in the fixed order
    ///   string, number / integer, boolean, `null`, not the schema's order: `"1"` under
    ///   `{"type":["integer","boolean"]}` becomes `1`); then, of an object, the forbidden members are
    ///   removed and the missing defaults inserted; then its members and items are changed in
    ///   turn. A removed member is not visited, and a default is inserted as written.
    /// - The changed instance is validated as usual, and stays changed whatever the verdict.
    ///
    /// ```
    /// use json_schema_rs::{
    ///     CoerceTypes, CompiledSchema, JsonSchemaSettings, Registry, RemoveAdditional, Schema,
    /// };
    /// use serde_json::{Value, json};
    ///
    /// let schema: Schema = Schema::new_from_serde_value(
    ///     &json!({
    ///         "properties": {"page": {"type": "integer"}, "size": {"default": 20}},
    ///         "additionalProperties": false,
    ///     }),
    ///     &JsonSchemaSettings::default(),
    /// )
    /// .unwrap();
    /// let registry: Registry<'_> = Registry::new(&schema).unwrap();
    /// let compiled: CompiledSchema = CompiledSchema::builder()
    ///     .coerce_types(Some(CoerceTypes::Scalars))
    ///     .remove_additional(Some(RemoveAdditional::Disallowed))
    ///     .apply_defaults(true)
    ///     .build(&registry)
    ///     .unwrap();
    /// let mut query: Value = json!({"page": "2", "utm_source": "mail"});
    /// compiled.validate_mut(&mut query).unwrap();
    /// assert_eq!(json!({"page": 2, "size": 20}), query);
    /// ```
    ///
    /// [`coerce_types`]: super::CompiledSchemaBuilder::coerce_types
    /// [`remove_additional`]: super::CompiledSchemaBuilder::remove_additional
    /// [`apply_defaults`]: super::CompiledSchemaBuilder::apply_defaults
    /// [`CompiledSchemaBuilder`]: super::CompiledSchemaBuilder
    ///
    /// # Errors
    ///
    /// Returns `Err(errors)` when the changed instance does not conform to the schema.
    pub fn validate_mut(&self, instance: &mut Value) -> ValidationResult {
        self.mutate_at(&[self.root], instance);
        self.validate(instance)
    }

    /// Makes the changes [`validate_mut`](Self::validate_mut) makes, to an instance `nodes`
    /// apply to: the root, or the schemas of a generated type.
    pub(crate) fn mutate_at(&self, nodes: &[NodeId], instance: &mut Value) {
        let mutations: Mutations = self.mutations;
        let defaults: bool = mutations.apply_defaults && !self.defaults.is_empty();
        if mutations.coerce_types.is_none() && mutations.remove_additional.is_none() && !defaults {
            return;
        }
        // Each value still to visit, with the schemas that apply to it. The stack holds
        // disjoint borrows of the values themselves, so reaching one costs nothing however deep
        // it sits.
        let mut stack: Vec<(&mut Value, Vec<NodeId>)> = vec![(instance, nodes.to_vec())];
        let mut endless: HashSet<EndlessWrap> = HashSet::new();
        while let Some((value, nodes)) = stack.pop() {
            let closure: Vec<NodeId> = self.in_place_closure_of(&nodes);
            if let Some(mode) = mutations.coerce_types {
                self.coerce(&closure, value, mode, &mut endless);
            }
            match value {
                Value::Object(object) => {
                    if let Some(mode) = mutations.remove_additional {
                        self.remove_additional(&closure, object, mode);
                    }
                    let inserted: Vec<Box<str>> = if defaults {
                        self.insert_defaults(&closure, object)
                    } else {
                        Vec::new()
                    };
                    for (key, member) in object.iter_mut() {
                        if inserted.iter().any(|name| **name == **key) {
                            continue;
                        }
                        let nodes: Vec<NodeId> = self.member_nodes(&closure, key);
                        if !nodes.is_empty() {
                            stack.push((member, nodes));
                        }
                    }
                }
                Value::Array(items) => {
                    for (index, item) in items.iter_mut().enumerate() {
                        let nodes: Vec<NodeId> = self.item_nodes(&closure, index);
                        if !nodes.is_empty() {
                            stack.push((item, nodes));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Every schema `nodes` apply in place through `$ref` and `allOf`, each once, in order.
    fn in_place_closure_of(&self, nodes: &[NodeId]) -> Vec<NodeId> {
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut closure: Vec<NodeId> = Vec::new();
        for node in nodes {
            self.in_place_closure(*node, |node| {
                if seen.insert(node) {
                    closure.push(node);
                }
            });
        }
        closure
    }

    /// The schemas `properties`, `patternProperties` and `additionalProperties` of `closure`
    /// apply to the member `key`.
    fn member_nodes(&self, closure: &[NodeId], key: &str) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = Vec::new();
        for node in closure {
            for keyword in &self.node(*node).keywords {
                match keyword {
                    Keyword::Properties(id) | Keyword::ClosedProperties(id) => {
                        nodes.extend(self.property_table(*id).get(key));
                    }
                    Keyword::PatternProperties(patterns) => {
                        for (regex, child) in patterns {
                            // A key too long to match within the memory limit is left alone;
                            // validating the instance reports the limit.
                            if self.pattern(*regex).is_match(key) == Some(true) {
                                nodes.push(*child);
                            }
                        }
                    }
                    Keyword::AdditionalProperties { node, known }
                        if self.is_known(known, key) == Ok(false) =>
                    {
                        nodes.push(*node);
                    }
                    _ => {}
                }
            }
        }
        nodes
    }

    /// The schemas `items` and `prefixItems` of `closure` apply to the item at `index`.
    fn item_nodes(&self, closure: &[NodeId], index: usize) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = Vec::new();
        for node in closure {
            for keyword in &self.node(*node).keywords {
                match keyword {
                    Keyword::Items { node, .. } => nodes.push(*node),
                    Keyword::PrefixItems(tuple) => {
                        nodes.extend(tuple.prefix.get(index).copied().or(tuple.rest));
                    }
                    _ => {}
                }
            }
        }
        nodes
    }

    // --- coercion ---

    /// Replaces `value` with a value of a type every `type` of `closure` accepts, when it has
    /// none and one converts (see [`CoerceTypes`]). `endless` holds the wraps found never to end, so
    /// that many scalars under one recursive schema follow it once.
    fn coerce(
        &self,
        closure: &[NodeId],
        value: &mut Value,
        mode: CoerceTypes,
        endless: &mut HashSet<EndlessWrap>,
    ) {
        let types: AppliedTypes = self.applied_types(closure);
        let accepts = |value: &Value| -> bool { types.accept(value) };
        if accepts(value) {
            return;
        }
        if mode == CoerceTypes::Arrays
            && let Value::Array(items) = value
            && let [item] = items.as_mut_slice()
        {
            let item: Value = item.take();
            *value = if accepts(&item) {
                item
            } else if let Some(coerced) = coerce_scalar(&item, &accepts) {
                coerced
            } else {
                Value::Array(vec![item])
            };
            return;
        }
        if let Some(coerced) = coerce_scalar(value, &accepts) {
            *value = coerced;
        } else if mode == CoerceTypes::Arrays && !value.is_object() && !value.is_array() {
            if !endless.is_empty() && endless.contains(&endless_wrap(closure, value)) {
                return;
            }
            let Some(wraps) = self.wraps(closure, value) else {
                endless.insert(endless_wrap(closure, value));
                return;
            };
            for _ in 0..wraps {
                *value = Value::Array(vec![value.take()]);
            }
        }
    }

    /// How many arrays to wrap `scalar`, which `closure` applies to, in: one for each level of
    /// items that asks for an array and neither accepts nor converts the scalar. `None` when that
    /// never ends, as under `{"type":"array","items":{"$ref":"#"}}`: no number of arrays
    /// satisfies such a schema.
    fn wraps(&self, closure: &[NodeId], scalar: &Value) -> Option<usize> {
        let array: Value = Value::Array(Vec::new());
        let mut closure: Vec<NodeId> = closure.to_vec();
        let mut seen: HashSet<Vec<NodeId>> = HashSet::new();
        let mut wraps: usize = 0;
        loop {
            let types: AppliedTypes = self.applied_types(&closure);
            let accepts = |value: &Value| -> bool { types.accept(value) };
            if accepts(scalar) || coerce_scalar(scalar, &accepts).is_some() || !accepts(&array) {
                return Some(wraps);
            }
            // The same schemas again ask for the same arrays again. The schemas that lead down k
            // levels of items are k + 1 different nodes unless one leads back to itself, so only a
            // recursive schema asks for as many arrays as there are nodes; stopping there bounds
            // cycles of different lengths, whose schemas coincide only after the lengths' common
            // multiple.
            closure.sort_unstable();
            if wraps == self.nodes.len() || seen.contains(&closure) {
                return None;
            }
            let nodes: Vec<NodeId> = self.item_nodes(&closure, 0);
            seen.insert(closure);
            closure = self.in_place_closure_of(&nodes);
            wraps += 1;
        }
    }

    /// Every `type` of `closure`.
    fn applied_types(&self, closure: &[NodeId]) -> AppliedTypes {
        AppliedTypes(
            closure
                .iter()
                .flat_map(|node| self.node(*node).keywords.iter())
                .filter_map(|keyword| match keyword {
                    Keyword::Type {
                        types,
                        integer_semantics,
                    } => Some((*types, *integer_semantics)),
                    _ => None,
                })
                .collect(),
        )
    }

    // --- removal ---

    /// Removes the members of `object` that `mode` removes under the schemas `closure`.
    fn remove_additional(
        &self,
        closure: &[NodeId],
        object: &mut Map<String, Value>,
        mode: RemoveAdditional,
    ) {
        // What each `unevaluatedProperties: false` may see evaluated, and, for `Undeclared`,
        // what any schema that may apply declares.
        let mut unevaluated: Vec<Declared<'_>> = Vec::new();
        for node in closure {
            for keyword in &self.node(*node).keywords {
                if let Keyword::UnevaluatedProperties(schema) = keyword
                    && self.is_false(*schema)
                {
                    unevaluated.push(self.declared(&[*node]));
                }
            }
        }
        let undeclared: Option<Declared<'_>> = (mode == RemoveAdditional::Undeclared)
            .then(|| self.declared(closure))
            .filter(|declared| {
                !declared.every && (!declared.tables.is_empty() || !declared.patterns.is_empty())
            });
        object.retain(|key, _| {
            let disallowed: bool = closure.iter().any(|node| {
                self.node(*node)
                    .keywords
                    .iter()
                    .any(|keyword| match keyword {
                        Keyword::ClosedProperties(id) => !self.property_table(*id).contains(key),
                        Keyword::NoAdditionalProperties(known) => {
                            self.is_known(known, key) == Ok(false)
                        }
                        _ => false,
                    })
            });
            let removed: bool = disallowed
                || unevaluated
                    .iter()
                    .any(|declared| !self.declares(declared, key))
                || undeclared.as_ref().is_some_and(|declared| {
                    !self.declares(declared, key) && !declared.required.contains(&key.as_str())
                });
            !removed
        });
    }

    /// What the schemas `start` may evaluate in place, whichever of their branches pass: their
    /// own keywords and those of every schema they apply to the same value, through `$ref`,
    /// `allOf`, `anyOf`, `oneOf`, `if` / `then` / `else` and `dependentSchemas` (`not`
    /// evaluates nothing it keeps).
    fn declared(&self, start: &[NodeId]) -> Declared<'_> {
        let mut declared: Declared<'_> = Declared::default();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut stack: Vec<NodeId> = start.to_vec();
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            for keyword in &self.node(node).keywords {
                match keyword {
                    Keyword::Properties(id) | Keyword::ClosedProperties(id) => {
                        declared.tables.push(*id);
                    }
                    Keyword::PatternProperties(patterns) => {
                        declared
                            .patterns
                            .extend(patterns.iter().map(|(regex, _)| *regex));
                    }
                    Keyword::AdditionalProperties { .. }
                    | Keyword::DynamicRef(_)
                    | Keyword::RecursiveRef { .. } => declared.every = true,
                    Keyword::UnevaluatedProperties(schema) if !self.is_false(*schema) => {
                        declared.every = true;
                    }
                    Keyword::Required(required) => {
                        declared
                            .required
                            .extend(required.names.iter().map(|name| &**name));
                    }
                    Keyword::DependentRequired { dependencies, .. } => {
                        for (name, names) in dependencies {
                            declared.required.push(name);
                            declared.required.extend(names.iter().map(|name| &**name));
                        }
                    }
                    Keyword::Ref { target, .. } => stack.push(*target),
                    Keyword::AllOf(nodes) => stack.extend(nodes.iter().copied()),
                    Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                        stack.extend(union.nodes.iter().copied());
                    }
                    Keyword::IfThenElse {
                        condition,
                        then,
                        otherwise,
                    } => {
                        stack.push(*condition);
                        stack.extend(*then);
                        stack.extend(*otherwise);
                    }
                    Keyword::DependentSchemas { dependencies, .. } => {
                        stack.extend(dependencies.iter().map(|(_, node)| *node));
                    }
                    Keyword::Requires(requires) => {
                        for entry in requires {
                            match &entry.asks {
                                Asked::Property(name) => declared.required.push(name),
                                Asked::Schema { node, .. } => stack.push(*node),
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        declared
    }

    /// Whether `declared` covers the member `key`. A pattern that cannot match `key` within
    /// the memory limit counts as covering it, so the member stays and validation reports it.
    fn declares(&self, declared: &Declared<'_>, key: &str) -> bool {
        declared.every
            || declared
                .tables
                .iter()
                .any(|table| self.property_table(*table).contains(key))
            || declared
                .patterns
                .iter()
                .any(|regex| self.pattern(*regex).is_match(key) != Some(false))
    }

    // --- defaults ---

    /// Inserts the `default` of every property `closure`'s `properties` list that `object`
    /// lacks; returns the names inserted.
    fn insert_defaults(
        &self,
        closure: &[NodeId],
        object: &mut Map<String, Value>,
    ) -> Vec<Box<str>> {
        let mut inserted: Vec<Box<str>> = Vec::new();
        for node in closure {
            for keyword in &self.node(*node).keywords {
                if let Keyword::Properties(id) | Keyword::ClosedProperties(id) = keyword {
                    let table: &PropertyTable = self.property_table(*id);
                    for (name, child) in table.iter() {
                        if !object.contains_key(name)
                            && let Some(default) = self.default_in_place(child)
                        {
                            object.insert(name.to_owned(), default.clone());
                            inserted.push(name.into());
                        }
                    }
                }
            }
        }
        inserted
    }

    /// The `default` of `node`, or else of the first schema it applies in place that has one.
    pub(super) fn default_in_place(&self, node: NodeId) -> Option<&Value> {
        if let Some(default) = self.defaults.get(&node) {
            return Some(default);
        }
        let mut found: Option<&Value> = None;
        self.in_place_closure(node, |node| {
            if found.is_none() {
                found = self.defaults.get(&node);
            }
        });
        found
    }
}

/// The key of `scalar` under `closure` in the set of wraps that never end. A `type` tells numbers
/// apart only by whether they are integers, which the drafts read in two ways, and a scalar has or
/// converts to at most one value of each type, so these six types decide every level alike.
fn endless_wrap(closure: &[NodeId], scalar: &Value) -> EndlessWrap {
    let mut nodes: Vec<NodeId> = closure.to_vec();
    nodes.sort_unstable();
    let kinds: [bool; 6] = [
        (JsonType::String, IntegerSemantics::Numeric),
        (JsonType::Number, IntegerSemantics::Numeric),
        (JsonType::Integer, IntegerSemantics::Numeric),
        (JsonType::Integer, IntegerSemantics::Lexical),
        (JsonType::Boolean, IntegerSemantics::Numeric),
        (JsonType::Null, IntegerSemantics::Numeric),
    ]
    .map(|(ty, semantics)| {
        let accepts = |value: &Value| -> bool { TypeSet::from(ty).matches(value, semantics) };
        accepts(scalar) || coerce_scalar(scalar, &accepts).is_some()
    });
    (nodes, kinds)
}

/// `value` converted to the first scalar type `accepts` takes, trying string, number (and
/// integer), boolean and `null` in that order, as ajv converts them.
fn coerce_scalar(value: &Value, accepts: &impl Fn(&Value) -> bool) -> Option<Value> {
    [
        to_string(value),
        to_number(value),
        to_boolean(value),
        to_null(value),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| accepts(candidate))
}

/// A number as its text (an integral one without a fraction: `2.0` as `"2"`, `-0.0` as `"0"`,
/// as JavaScript's `String` writes it), a boolean as `"true"` / `"false"`, `null` as `""`.
fn to_string(value: &Value) -> Option<Value> {
    match value {
        Value::Number(number) => Some(Value::String(number_text(number))),
        Value::Bool(boolean) => Some(Value::String(boolean.to_string())),
        Value::Null => Some(Value::String(String::new())),
        _ => None,
    }
}

/// A string that is a JSON number literal as that number (nothing around it: no whitespace, no
/// `+`; an integer literal as that integer, so `"-0"` is `0`), a boolean as `1` / `0`, `null`
/// as `0`.
fn to_number(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => {
            let bytes: &[u8] = text.as_bytes();
            let literal: bool = matches!(bytes.first(), Some(b'-' | b'0'..=b'9'))
                && bytes.last().is_some_and(u8::is_ascii_digit);
            if !literal {
                return None;
            }
            let number: Number = serde_json::from_str::<Number>(text).ok()?;
            // JSON grammar already checked: an integer literal that fits is stored as one.
            Some(if let Ok(integer) = text.parse::<i64>() {
                Value::from(integer)
            } else if let Ok(integer) = text.parse::<u64>() {
                Value::from(integer)
            } else {
                Value::Number(number)
            })
        }
        Value::Bool(boolean) => Some(Value::from(u8::from(*boolean))),
        Value::Null => Some(Value::from(0)),
        _ => None,
    }
}

/// `"true"` / `"false"`, the numbers `1` / `0` and `null` (false) as a boolean.
fn to_boolean(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => match text.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        Value::Number(number) => match number.as_f64() {
            Some(1.0) => Some(Value::Bool(true)),
            Some(0.0) => Some(Value::Bool(false)),
            _ => None,
        },
        Value::Null => Some(Value::Bool(false)),
        _ => None,
    }
}

/// `""`, the number `0` and `false` as `null`.
fn to_null(value: &Value) -> Option<Value> {
    let empty: bool = match value {
        Value::String(text) => text.is_empty(),
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::Bool(boolean) => !boolean,
        _ => false,
    };
    empty.then_some(Value::Null)
}

/// The text of `number`, an integral non-integer number (`2.0`, `-0.0`, `1e2`) without its
/// fraction or exponent when it fits an `i64`.
fn number_text(number: &Number) -> String {
    if !number.is_i64()
        && !number.is_u64()
        && let Some(float) = number.as_f64()
        && float.fract() == 0.0
        && float.abs() < 9_223_372_036_854_775_808.0
    {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "integral and inside the i64 range, checked above"
        )]
        let integer: i64 = float as i64;
        return integer.to_string();
    }
    number.to_string()
}
