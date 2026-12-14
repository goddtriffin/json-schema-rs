//! Writing `unevaluatedProperties` for drafts 4 to 7, which lack it, in the exact form those
//! drafts can express, before the dialect conversion (see [`super::dialect`]) reads the
//! document. A schema it cannot write exactly keeps the keyword, which the conversion then
//! reports as [`super::ReverseCodeGenError::UnrepresentableKeyword`].
//!
//! The document is still the 2020-12 one the generator built: the root body and the definitions
//! placed under the model's definitions path, sorted by name. Refs the rewrite adds are written
//! in that form, so [`super::ref_tails`] maps them with the rest.

use super::unknown_keywords::{tokens_of, value_in};
use super::{REFERENCE_KEYWORDS, escape_pointer_token};
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::{Dialect, SpecVersion, SubschemaPosition};
use crate::validator::ecma_regex;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

const KEYWORD: &str = "unevaluatedProperties";

/// Rewrites each `unevaluatedProperties` in `body` and `definitions` (placed under the JSON
/// Pointer `model_path`, as `(name, schema)`, sorted by name) that has an exact draft 4-7 form
/// into it, and keeps every other one as written.
pub(super) fn distribute(model_path: &str, body: &mut Value, definitions: &mut [(String, Value)]) {
    let plans: Vec<Plan> = {
        let document: Document<'_> = Document {
            model_path: tokens_of(model_path),
            body,
            definitions,
        };
        if document.refs_into_keyword() {
            return;
        }
        document
            .schemas_with_keyword()
            .into_iter()
            .filter_map(|location: Location| document.plan(location))
            .collect()
    };
    for plan in plans {
        plan.apply(body, definitions);
    }
}

/// Where a schema is: the definition numbered `definition` (or the body for `None`), then the
/// decoded tokens of the JSON Pointer inside it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Location {
    definition: Option<usize>,
    tokens: Vec<String>,
}

impl Location {
    fn child(&self, tokens: &[&str]) -> Location {
        let mut child: Location = self.clone();
        child
            .tokens
            .extend(tokens.iter().map(|token: &&str| (*token).to_string()));
        child
    }
}

/// The 2020-12 document being rewritten.
struct Document<'d> {
    model_path: Vec<String>,
    body: &'d Value,
    definitions: &'d [(String, Value)],
}

/// What the schemas that apply in place to an object evaluate of it (2020-12 §11.2-11.3): the
/// property names `properties` names, the `patternProperties` patterns, and whether a keyword
/// evaluates every property (`additionalProperties`, `unevaluatedProperties`).
#[derive(Debug, Default, Clone)]
struct Evaluated {
    names: BTreeSet<String>,
    patterns: BTreeSet<String>,
    all: bool,
}

/// The conditions under which a set of schemas evaluates properties: each a schema the
/// instance must pass, keyed by its JSON text so equal conditions merge.
type Conditions = BTreeMap<String, Value>;

/// What a schema's in-place subschemas evaluate, by the JSON texts of the conditions under which
/// they do: the conditions themselves, and what is evaluated under them.
type Terms = BTreeMap<Vec<String>, (Vec<Value>, Evaluated)>;

/// What a schema `S` with `unevaluatedProperties: U` becomes.
struct Plan {
    location: Location,
    /// How the properties no schema evaluates are checked against `U`; `None` when every
    /// property is evaluated or `U` accepts anything, so the keyword is only removed.
    closure: Option<Closure>,
    /// Properties only some subschemas evaluate, grouped by the conditions under which one of
    /// them does: when none holds, each property present must match `U`.
    conditional: Vec<(Vec<Value>, Vec<String>)>,
}

/// The `additionalProperties: U` check of the properties no subschema evaluates.
struct Closure {
    /// The property names evaluated under some condition, which the check leaves to
    /// [`Plan::conditional`] or which `S` evaluates always.
    names: BTreeSet<String>,
    /// The patterns `S` evaluates always.
    patterns: BTreeSet<String>,
    /// The conditions under which some subschema evaluates every property: the check applies
    /// only when none holds. Empty: it applies always, and is written into `S` itself.
    unless: Vec<Value>,
}

impl Document<'_> {
    fn value(&self, location: &Location) -> Option<&Value> {
        let root: &Value = match location.definition {
            None => self.body,
            Some(index) => &self.definitions.get(index)?.1,
        };
        value_in(root, &location.tokens)
    }

    /// The fragment-only ref to `location`.
    fn reference(&self, location: &Location) -> String {
        let mut pointer: String = String::new();
        if let Some(index) = location.definition {
            for token in &self.model_path {
                pointer.push('/');
                pointer.push_str(&escape_pointer_token(token));
            }
            pointer.push('/');
            pointer.push_str(&escape_pointer_token(&self.definitions[index].0));
        }
        for token in &location.tokens {
            pointer.push('/');
            pointer.push_str(&escape_pointer_token(token));
        }
        format!("#{}", pointer_to_fragment(&pointer))
    }

    /// Where the fragment-only JSON Pointer ref `reference` points in this document: `None`
    /// for any other ref (an anchor, one with a URI part) or one that resolves to nothing.
    fn resolve(&self, reference: &str) -> Option<Location> {
        let pointer: Cow<'_, str> = fragment_to_pointer(reference.strip_prefix('#')?)?;
        if !pointer.is_empty() && !pointer.starts_with('/') {
            return None;
        }
        let tokens: Vec<String> = tokens_of(&pointer);
        let in_definition: Option<(usize, usize)> = tokens
            .get(self.model_path.len())
            .filter(|_| tokens.starts_with(&self.model_path))
            .and_then(|name: &String| {
                self.definitions
                    .binary_search_by(|(entry, _)| entry.as_str().cmp(name))
                    .ok()
            })
            .map(|index: usize| (index, self.model_path.len() + 1));
        let location: Location = match in_definition {
            Some((index, skip)) => Location {
                definition: Some(index),
                tokens: tokens[skip..].to_vec(),
            },
            None => Location {
                definition: None,
                tokens,
            },
        };
        self.value(&location)?;
        Some(location)
    }

    /// Whether the schema at `location`, or a schema around it, starts its own resource: an
    /// `$id` (any but the body root's) or a `$schema`. Its refs then resolve against another
    /// base, or it is read in another draft.
    fn in_nested_resource(&self, location: &Location) -> bool {
        let root: &Value = match location.definition {
            None => self.body,
            Some(index) => &self.definitions[index].1,
        };
        let starts: fn(&Value, bool) -> bool = |value: &Value, body_root: bool| {
            value
                .as_object()
                .is_some_and(|object: &Map<String, Value>| {
                    object.contains_key("$schema") || (!body_root && object.contains_key("$id"))
                })
        };
        let mut at: &Value = root;
        if starts(at, location.definition.is_none()) {
            return true;
        }
        for token in &location.tokens {
            let next: Option<&Value> = match at {
                Value::Object(map) => map.get(token.as_str()),
                Value::Array(items) => token.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            };
            let Some(next) = next else {
                return false;
            };
            at = next;
            if starts(at, false) {
                return true;
            }
        }
        false
    }

    /// Whether some ref of the document (or a JSON value that looks like one) points into or
    /// through an `unevaluatedProperties`, which the rewrite removes.
    fn refs_into_keyword(&self) -> bool {
        let mut stack: Vec<&Value> = vec![self.body];
        stack.extend(self.definitions.iter().map(|(_, schema)| schema));
        while let Some(value) = stack.pop() {
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        if let Value::String(reference) = child
                            && REFERENCE_KEYWORDS.contains(&key.as_str())
                        {
                            let through: bool = reference
                                .split_once('#')
                                .and_then(|(_, fragment)| fragment_to_pointer(fragment))
                                .is_some_and(|pointer| {
                                    tokens_of(&pointer).iter().any(|token| token == KEYWORD)
                                });
                            if through {
                                return true;
                            }
                        }
                        stack.push(child);
                    }
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        false
    }

    /// Every schema object that holds `unevaluatedProperties`, outside nested resources and
    /// outside the value of another `unevaluatedProperties`.
    fn schemas_with_keyword(&self) -> Vec<Location> {
        let table: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        let mut found: Vec<Location> = Vec::new();
        let mut stack: Vec<(Location, &Value)> = vec![(
            Location {
                definition: None,
                tokens: Vec::new(),
            },
            self.body,
        )];
        for (index, (_, schema)) in self.definitions.iter().enumerate() {
            stack.push((
                Location {
                    definition: Some(index),
                    tokens: Vec::new(),
                },
                schema,
            ));
        }
        while let Some((location, value)) = stack.pop() {
            let Value::Object(object) = value else {
                continue;
            };
            let root: bool = location.definition.is_none() && location.tokens.is_empty();
            if object.contains_key("$schema") || (!root && object.contains_key("$id")) {
                continue;
            }
            if object.contains_key(KEYWORD) {
                found.push(location.clone());
            }
            for (key, child) in object {
                if key == KEYWORD {
                    continue;
                }
                let Some(position) = table.keyword(key).and_then(|keyword| keyword.subschemas)
                else {
                    continue;
                };
                match (position, child) {
                    (SubschemaPosition::Map, Value::Object(entries)) => {
                        for (name, entry) in entries {
                            stack.push((location.child(&[key, name]), entry));
                        }
                    }
                    (
                        SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                        Value::Array(items),
                    ) => {
                        for (index, item) in items.iter().enumerate() {
                            stack.push((location.child(&[key, &index.to_string()]), item));
                        }
                    }
                    (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, _) => {
                        stack.push((location.child(&[key]), child));
                    }
                    _ => {}
                }
            }
        }
        found
    }

    /// The condition that the subschema `value` at `location` passes: `None` when it always
    /// does. A subschema that is only a `$ref` is named by that ref, any other by its pointer.
    fn passes(&self, location: &Location, value: &Value) -> Option<Value> {
        match value {
            Value::Bool(true) => None,
            Value::Object(object) if object.is_empty() => None,
            Value::Object(object)
                if object.len() == 1 && object.get("$ref").is_some_and(Value::is_string) =>
            {
                Some(value.clone())
            }
            _ => Some(json!({"$ref": self.reference(location)})),
        }
    }

    /// The subschemas the object schema `object` at `at` applies in place, each with the
    /// condition under which its annotations count (`None`: always), or `None` when a keyword
    /// has an unexpected shape or a ref is not a same-resource JSON Pointer.
    fn in_place(
        &self,
        at: &Location,
        object: &Map<String, Value>,
    ) -> Option<Vec<(Location, Option<Value>)>> {
        let mut children: Vec<(Location, Option<Value>)> = Vec::new();
        if let Some(entries) = object.get("allOf") {
            for (index, _) in entries.as_array()?.iter().enumerate() {
                children.push((at.child(&["allOf", &index.to_string()]), None));
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(branches) = object.get(keyword) {
                for (index, branch) in branches.as_array()?.iter().enumerate() {
                    if branch == &Value::Bool(false) {
                        continue;
                    }
                    let child: Location = at.child(&[keyword, &index.to_string()]);
                    let condition: Option<Value> = self.passes(&child, branch);
                    children.push((child, condition));
                }
            }
        }
        if let Some(condition) = object.get("if") {
            let child: Location = at.child(&["if"]);
            let passes: Option<Value> = self.passes(&child, condition);
            children.push((child, passes.clone()));
            if object.contains_key("then") {
                children.push((at.child(&["then"]), passes.clone()));
            }
            // An `if` every instance passes never applies its `else`.
            if let (true, Some(passes)) = (object.contains_key("else"), passes) {
                children.push((at.child(&["else"]), Some(json!({"not": passes}))));
            }
        }
        if let Some(dependents) = object.get("dependentSchemas") {
            for name in dependents.as_object()?.keys() {
                let present: Value = json!({"required": [name]});
                children.push((at.child(&["dependentSchemas", name]), Some(present)));
            }
        }
        if let Some(reference) = object.get("$ref") {
            children.push((self.resolve(reference.as_str()?)?, None));
        }
        Some(children)
    }

    /// The schemas the schema at `at` applies in place, for [`Document::cycles`].
    fn in_place_locations(&self, at: &Location) -> Option<Vec<Location>> {
        #[cfg(test)]
        super::WORK.with(|work| work.unevaluated_visits.update(|visits| visits + 1));
        match self.value(at)? {
            Value::Object(object) => Some(
                self.in_place(at, object)?
                    .into_iter()
                    .map(|(child, _)| child)
                    .collect(),
            ),
            _ => Some(Vec::new()),
        }
    }

    /// Whether the schemas applied in place from `location` reach one of themselves again (a
    /// `$ref` back to a schema on the way), or `None` when one cannot be read. Each schema is
    /// read once (a depth-first walk that marks the schemas on its path and those done).
    fn cycles(&self, location: &Location) -> Option<bool> {
        // Each schema seen: `false` while on the walk's path, `true` once done.
        let mut done: BTreeMap<Location, bool> = BTreeMap::new();
        let mut stack: Vec<(Location, Vec<Location>)> = Vec::new();
        let mut children: Vec<Location> = self.in_place_locations(location)?;
        children.reverse();
        done.insert(location.clone(), false);
        stack.push((location.clone(), children));
        while let Some((at, children)) = stack.last_mut() {
            let Some(child) = children.pop() else {
                done.insert(at.clone(), true);
                stack.pop();
                continue;
            };
            match done.get(&child) {
                Some(false) => return Some(true),
                Some(true) => {}
                None => {
                    let mut grandchildren: Vec<Location> = self.in_place_locations(&child)?;
                    grandchildren.reverse();
                    done.insert(child.clone(), false);
                    stack.push((child, grandchildren));
                }
            }
        }
        Some(false)
    }

    /// What the schema at `location` evaluates, by the conditions under which each part of it
    /// does, or `None` when the exact form cannot be found: a ref that is not a same-resource
    /// JSON Pointer, a dynamic ref, a nested resource, an in-place ref cycle, or a keyword of
    /// an unexpected shape. Each schema is visited once per set of conditions it is reached
    /// under, as what it evaluates there is the same on every path.
    fn evaluated(&self, location: &Location) -> Option<Terms> {
        if self.cycles(location)? {
            return None;
        }
        let mut terms: Terms = BTreeMap::new();
        let mut visited: BTreeSet<(Location, Vec<String>)> = BTreeSet::new();
        let mut stack: Vec<(Location, Conditions)> = vec![(location.clone(), Conditions::new())];
        while let Some((at, conditions)) = stack.pop() {
            let key: Vec<String> = conditions.keys().cloned().collect();
            if !visited.insert((at.clone(), key.clone())) {
                continue;
            }
            #[cfg(test)]
            super::WORK.with(|work| work.unevaluated_visits.update(|visits| visits + 1));
            if self.in_nested_resource(&at) {
                return None;
            }
            let object: &Map<String, Value> = match self.value(&at)? {
                Value::Object(object) => object,
                Value::Bool(_) => continue,
                _ => return None,
            };
            let term: &mut (Vec<Value>, Evaluated) = terms
                .entry(key)
                .or_insert_with(|| (conditions.values().cloned().collect(), Evaluated::default()));
            let root: bool = at == *location;
            for (keyword, value) in object {
                match keyword.as_str() {
                    "properties" => term.1.names.extend(value.as_object()?.keys().cloned()),
                    "patternProperties" => {
                        term.1.patterns.extend(value.as_object()?.keys().cloned());
                    }
                    "additionalProperties" => term.1.all = true,
                    KEYWORD if !root => term.1.all = true,
                    "$dynamicRef" | "$recursiveRef" => return None,
                    _ => {}
                }
            }
            for (child, condition) in self.in_place(&at, object)? {
                let mut conditions: Conditions = conditions.clone();
                if let Some(condition) = condition {
                    conditions.insert(condition.to_string(), condition);
                }
                stack.push((child, conditions));
            }
        }
        Some(terms)
    }

    /// The exact draft 4-7 form of the `unevaluatedProperties` of the schema at `location`, or
    /// `None` when there is none this rewrite finds.
    fn plan(&self, location: Location) -> Option<Plan> {
        let object: &Map<String, Value> = self.value(&location)?.as_object()?;
        let unevaluated: &Value = object.get(KEYWORD)?;
        if !object.get("allOf").is_none_or(Value::is_array)
            || !object.get("properties").is_none_or(Value::is_object)
            || !object.get("patternProperties").is_none_or(Value::is_object)
            || declares_resource(unevaluated)
        {
            return None;
        }
        let terms: Terms = self.evaluated(&location)?;
        let always: Evaluated = terms
            .get(&Vec::new())
            .map_or_default(|(_, evaluated)| evaluated.clone());
        if always.all || accepts_anything(unevaluated) {
            return Some(Plan {
                location,
                closure: None,
                conditional: Vec::new(),
            });
        }
        let compiled: Vec<ecma_regex::EcmaRegex> = always
            .patterns
            .iter()
            .map(|pattern: &String| ecma_regex::compile(pattern).ok())
            .collect::<Option<Vec<ecma_regex::EcmaRegex>>>()?;
        let mut unless: Vec<Value> = Vec::new();
        // Each conditional name, by the JSON text of the conditions under which it is evaluated.
        let mut by_name: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        for (key, (conditions, evaluated)) in &terms {
            if key.is_empty() {
                continue;
            }
            if !evaluated.patterns.is_empty() {
                return None;
            }
            let condition: Value = all_of(conditions);
            if evaluated.all {
                unless.push(condition);
                continue;
            }
            for name in &evaluated.names {
                let verdicts: Vec<Option<bool>> = compiled
                    .iter()
                    .map(|regex: &ecma_regex::EcmaRegex| regex.is_match(name))
                    .collect();
                let matched: bool = always.names.contains(name) || verdicts.contains(&Some(true));
                // A name the engine cannot decide leaves no exact form: either check could be
                // wrong.
                if !matched && verdicts.contains(&None) {
                    return None;
                }
                if !matched {
                    by_name
                        .entry(name.clone())
                        .or_default()
                        .insert(condition.to_string(), condition.clone());
                }
            }
        }
        let mut groups: BTreeMap<Vec<String>, (Vec<Value>, Vec<String>)> = BTreeMap::new();
        for (name, conditions) in &by_name {
            let group: &mut (Vec<Value>, Vec<String>) = groups
                .entry(conditions.keys().cloned().collect())
                .or_insert_with(|| {
                    let mut any: Vec<Value> = conditions.values().cloned().collect();
                    any.extend(unless.iter().cloned());
                    (any, Vec::new())
                });
            group.1.push(name.clone());
        }
        let mut names: BTreeSet<String> = always.names;
        names.extend(by_name.into_keys());
        Some(Plan {
            location,
            closure: Some(Closure {
                names,
                patterns: always.patterns,
                unless,
            }),
            conditional: groups.into_values().collect(),
        })
    }
}

/// `conditions` as one schema: the only one, or their `allOf`.
fn all_of(conditions: &[Value]) -> Value {
    match conditions {
        [only] => only.clone(),
        _ => json!({"allOf": conditions}),
    }
}

/// Whether the schema `value` accepts every instance as written: `true` or `{}`.
fn accepts_anything(value: &Value) -> bool {
    match value {
        Value::Bool(accepts) => *accepts,
        Value::Object(object) => object.is_empty(),
        _ => false,
    }
}

/// Whether `value` declares an identifier or an anchor anywhere, or holds another
/// `unevaluatedProperties`: copied, it would declare it twice or keep the keyword.
fn declares_resource(value: &Value) -> bool {
    let mut stack: Vec<&Value> = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                if ["$id", "$anchor", "$dynamicAnchor", "$schema", KEYWORD]
                    .iter()
                    .any(|key: &&str| map.contains_key(*key))
                {
                    return true;
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    false
}

impl Plan {
    fn apply(self, body: &mut Value, definitions: &mut [(String, Value)]) {
        let root: &mut Value = match self.location.definition {
            None => body,
            Some(index) => &mut definitions[index].1,
        };
        let mut at: &mut Value = root;
        for token in &self.location.tokens {
            let next: Option<&mut Value> = match at {
                Value::Object(map) => map.get_mut(token.as_str()),
                Value::Array(items) => token.parse::<usize>().ok().and_then(|i| items.get_mut(i)),
                _ => None,
            };
            let Some(next) = next else {
                return;
            };
            at = next;
        }
        let Value::Object(schema) = at else {
            return;
        };
        let Some(unevaluated) = schema.remove(KEYWORD) else {
            return;
        };
        let Some(closure) = self.closure else {
            return;
        };
        let mut appended: Vec<Value> = Vec::new();
        if closure.unless.is_empty() {
            insert_accepting(schema, "properties", &closure.names);
            insert_accepting(schema, "patternProperties", &closure.patterns);
            schema.insert("additionalProperties".to_string(), unevaluated.clone());
        } else {
            let mut check: Map<String, Value> = Map::new();
            insert_accepting(&mut check, "properties", &closure.names);
            insert_accepting(&mut check, "patternProperties", &closure.patterns);
            check.insert("additionalProperties".to_string(), unevaluated.clone());
            let mut any: Vec<Value> = closure.unless;
            any.push(Value::Object(check));
            appended.push(json!({"anyOf": any}));
        }
        for (mut any, names) in self.conditional {
            let properties: Map<String, Value> = names
                .into_iter()
                .map(|name: String| (name, unevaluated.clone()))
                .collect();
            any.push(json!({"properties": properties}));
            appended.push(json!({"anyOf": any}));
        }
        if appended.is_empty() {
            return;
        }
        if let Value::Array(entries) = schema
            .entry("allOf")
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            entries.extend(appended);
        }
    }
}

/// Adds `name: true` to the object `schema[keyword]` (created if absent) for each of `names`
/// it does not hold.
fn insert_accepting(schema: &mut Map<String, Value>, keyword: &str, names: &BTreeSet<String>) {
    if names.is_empty() {
        return;
    }
    if let Value::Object(entries) = schema
        .entry(keyword)
        .or_insert_with(|| Value::Object(Map::new()))
    {
        for name in names {
            entries.entry(name.clone()).or_insert(Value::Bool(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator,
        TargetDialect,
    };
    use crate::json_schema::{JsonSchema, Schema};
    use serde_json::{Value, json};

    const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";

    const DRAFTS_4_TO_7: [TargetDialect; 3] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
    ];

    fn generated(
        target: TargetDialect,
        body: &Value,
    ) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
        let parsed: Schema = Schema::try_from(body.to_string().as_str()).expect("a schema");
        let Some(body) = parsed.as_object() else {
            unreachable!("an object schema");
        };
        let body: JsonSchema = body.clone();
        SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema(body)
    }

    /// The document written for `target` from the 2020-12 model `body`.
    fn document(target: TargetDialect, body: &Value) -> Result<Value, Vec<ReverseCodeGenError>> {
        generated(target, body).map(|generated: GeneratedSchema| generated.to_value())
    }

    fn unrepresentable(pointer: &str) -> Result<Value, Vec<ReverseCodeGenError>> {
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft07,
            keyword: "unevaluatedProperties".to_string(),
            pointer: pointer.to_string(),
        }])
    }

    /// Per target: the verdicts on each instance, and whether the document conforms to its
    /// metaschema.
    type Verdicts = Vec<(TargetDialect, Vec<bool>, bool)>;

    fn accepts(schema: &Value, instances: &[Value]) -> Vec<bool> {
        let schema: Schema = Schema::try_from(schema.to_string().as_str()).expect("a schema");
        instances
            .iter()
            .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
            .collect()
    }

    /// For each of `targets`: the model's verdicts on `instances`, the document's, and whether
    /// the document conforms to its metaschema, as `(expected, actual)` pairs where the model
    /// and a conforming document give `expected`.
    fn verdicts(
        targets: &[TargetDialect],
        body: &Value,
        instances: &[Value],
    ) -> (Verdicts, Verdicts) {
        let mut expected: Verdicts = Vec::new();
        let mut actual: Verdicts = Vec::new();
        for &target in targets {
            let generated: GeneratedSchema = generated(target, body).expect("a document");
            let model: Value = serde_json::to_value(generated.schema()).expect("json");
            let document: Value = generated.to_value();
            expected.push((target, accepts(&model, instances), true));
            actual.push((
                target,
                accepts(&document, instances),
                crate::meta::is_valid(&document),
            ));
        }
        (expected, actual)
    }

    /// A parent with its own `a`, closed over the properties of exactly one of two branches.
    fn one_of_branches() -> Value {
        json!({
            "type": "object",
            "properties": {"a": {"type": "integer"}},
            "oneOf": [
                {"properties": {"b": {"type": "integer"}}, "required": ["b"]},
                {"properties": {"c": {"type": "string"}}, "required": ["c"]}
            ],
            "unevaluatedProperties": false
        })
    }

    #[test]
    fn a_schema_without_in_place_applicators_closes_with_additional_properties() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"a": {}},
            "additionalProperties": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"type": "object", "properties": {"a": {}}, "unevaluatedProperties": false}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_properties_of_all_of_parts_are_exempt_from_the_closure() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"a": {}, "b": true, "p": true},
            "patternProperties": {"^x-": true},
            "allOf": [
                {"properties": {"b": {"type": "string"}}},
                {"allOf": [{"properties": {"p": {}}, "patternProperties": {"^x-": {}}}]}
            ],
            "additionalProperties": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "properties": {"a": {}},
                "allOf": [
                    {"properties": {"b": {"type": "string"}}},
                    {"allOf": [{"properties": {"p": {}}, "patternProperties": {"^x-": {}}}]}
                ],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_only_a_branch_evaluates_is_closed_unless_that_branch_passes() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"a": {"type": "integer"}, "b": true, "c": true},
            "oneOf": [
                {"properties": {"b": {"type": "integer"}}, "required": ["b"]},
                {"properties": {"c": {"type": "string"}}, "required": ["c"]}
            ],
            "additionalProperties": false,
            "allOf": [
                {"anyOf": [{"$ref": "#/oneOf/0"}, {"properties": {"b": false}}]},
                {"anyOf": [{"$ref": "#/oneOf/1"}, {"properties": {"c": false}}]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft07, &one_of_branches());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_04_writes_the_accepting_entries_as_empty_schemas() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "properties": {"a": {"type": "number", "multipleOf": 1}, "b": {}, "c": {}},
            "oneOf": [
                {"properties": {"b": {"type": "number", "multipleOf": 1}}, "required": ["b"]},
                {"properties": {"c": {"type": "string"}}, "required": ["c"]}
            ],
            "additionalProperties": false,
            "allOf": [
                {"anyOf": [{"$ref": "#/oneOf/0"}, {"properties": {"b": {"not": {}}}}]},
                {"anyOf": [{"$ref": "#/oneOf/1"}, {"properties": {"c": {"not": {}}}}]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft04, &one_of_branches());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_branch_that_is_only_a_ref_to_a_definition_is_named_by_that_ref() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"k": true},
            "anyOf": [{"$ref": "#/definitions/K"}, true],
            "additionalProperties": false,
            "allOf": [{"anyOf": [{"$ref": "#/definitions/K"}, {"properties": {"k": false}}]}],
            "definitions": {"K": {"properties": {"k": {"type": "integer"}}, "required": ["k"]}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "anyOf": [{"$ref": "#/$defs/K"}, true],
                "unevaluatedProperties": false,
                "$defs": {"K": {"properties": {"k": {"type": "integer"}}, "required": ["k"]}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_branch_inside_a_definition_is_named_by_its_pointer_there() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"k": true, "j": true},
            "allOf": [
                {"$ref": "#/definitions/KOrJ"},
                {"anyOf": [{"$ref": "#/definitions/KOrJ/oneOf/0"}, {"properties": {"k": false}}]},
                {"anyOf": [{"$ref": "#/definitions/KOrJ/oneOf/1"}, {"properties": {"j": false}}]}
            ],
            "additionalProperties": false,
            "definitions": {
                "KOrJ": {
                    "oneOf": [
                        {"properties": {"k": {}}, "required": ["k"]},
                        {"properties": {"j": {}}, "required": ["j"]}
                    ]
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "allOf": [{"$ref": "#/$defs/KOrJ"}],
                "unevaluatedProperties": false,
                "$defs": {
                    "KOrJ": {
                        "oneOf": [
                            {"properties": {"k": {}}, "required": ["k"]},
                            {"properties": {"j": {}}, "required": ["j"]}
                        ]
                    }
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_branch_that_evaluates_every_property_lifts_the_closure_when_it_passes() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "anyOf": [
                {"required": ["m"], "additionalProperties": {"type": "string"}},
                {"properties": {"b": {}}}
            ],
            "allOf": [
                {
                    "anyOf": [
                        {"$ref": "#/anyOf/0"},
                        {"properties": {"b": true}, "additionalProperties": false}
                    ]
                },
                {"anyOf": [{"$ref": "#/anyOf/1"}, {"$ref": "#/anyOf/0"}, {"properties": {"b": false}}]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "anyOf": [
                    {"required": ["m"], "additionalProperties": {"type": "string"}},
                    {"properties": {"b": {}}}
                ],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_value_checks_each_unevaluated_property() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"a": {}},
            "additionalProperties": {"type": "integer"}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"properties": {"a": {}}, "unevaluatedProperties": {"type": "integer"}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_value_that_accepts_anything_is_dropped() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"a": {}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"properties": {"a": {}}, "unevaluatedProperties": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_beside_it_leaves_nothing_unevaluated() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "additionalProperties": {"type": "string"}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"additionalProperties": {"type": "string"}, "unevaluatedProperties": false}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn then_evaluates_when_if_passes_and_else_when_it_fails() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"kind": true, "t": true, "e": true},
            "if": {"properties": {"kind": {"const": "t"}}, "required": ["kind"]},
            "then": {"properties": {"t": {}}},
            "else": {"properties": {"e": {}}},
            "additionalProperties": false,
            "allOf": [
                {"anyOf": [{"$ref": "#/if"}, {"properties": {"kind": false, "t": false}}]},
                {"anyOf": [{"not": {"$ref": "#/if"}}, {"properties": {"e": false}}]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "if": {"properties": {"kind": {"const": "t"}}, "required": ["kind"]},
                "then": {"properties": {"t": {}}},
                "else": {"properties": {"e": {}}},
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_schema_evaluates_when_its_property_is_present() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {"card": {}, "billing": true},
            "dependencies": {"card": {"properties": {"billing": {}}}},
            "additionalProperties": false,
            "allOf": [{"anyOf": [{"required": ["card"]}, {"properties": {"billing": false}}]}]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "properties": {"card": {}},
                "dependentSchemas": {"card": {"properties": {"billing": {}}}},
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_schema_is_rewritten_where_it_is() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "properties": {
                "inner": {"properties": {"x": {}}, "additionalProperties": false}
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "properties": {
                    "inner": {"properties": {"x": {}}, "unevaluatedProperties": false}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// A root closed over a chain of `n + 1` definitions, each but the last applying the next
    /// twice in place: `2^n` paths, `n + 1` schemas.
    fn doubling_chain(n: usize) -> Value {
        let mut definitions: serde_json::Map<String, Value> = serde_json::Map::new();
        for i in 0..n {
            let next: Value = json!({"$ref": format!("#/$defs/D{}", i + 1)});
            definitions.insert(
                format!("D{i}"),
                json!({"properties": {format!("p{i}"): {}}, "allOf": [next.clone(), next]}),
            );
        }
        definitions.insert(
            format!("D{n}"),
            json!({"properties": {format!("p{n}"): {}}}),
        );
        json!({
            "$defs": definitions,
            "allOf": [{"$ref": "#/$defs/D0"}],
            "unevaluatedProperties": false
        })
    }

    #[test]
    fn schemas_shared_along_many_paths_are_visited_once_each() {
        let expected: Vec<usize> = vec![6 * 20 + 6, 6 * 40 + 6];
        let actual: Vec<usize> = [20, 40]
            .into_iter()
            .map(|n: usize| {
                super::super::WORK.with(|work| work.unevaluated_visits.set(0));
                document(TargetDialect::Draft07, &doubling_chain(n)).expect("a document");
                super::super::WORK.with(|work| work.unevaluated_visits.get())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The pattern has a loop inside a loop and about 4,000 units, so the engine refuses any
    /// name over about 520 bytes (see `ecma_regex::PIKEVM_MEMORY_LIMIT`).
    #[test]
    fn a_name_the_pattern_engine_cannot_decide_keeps_the_error() {
        let long: String = "a".repeat(1024);
        let pattern: String = format!("^((a)+)+{}$", "b?".repeat(4000));
        let expected: Result<Value, Vec<ReverseCodeGenError>> = unrepresentable("");
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "patternProperties": {pattern: {}},
                "oneOf": [{"properties": {long.clone(): {}}, "required": [long]}],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    /// An ambiguous loop (`(a+)+`) against a long name ending in a non-ASCII character: the old
    /// engine tried every way to split the a's and never finished; the automaton decides the name
    /// does not match, so the closure keeps it.
    #[test]
    fn an_ambiguous_pattern_decides_a_long_non_ascii_name() {
        let long: String = format!("{}é", "a".repeat(64));
        let body: Value = json!({
            "type": "object",
            "patternProperties": {"^(a+)+b$": {}},
            "oneOf": [{"properties": {long.clone(): {}}, "required": [long.clone()]}],
            "unevaluatedProperties": false
        });
        let instances: Vec<Value> = vec![
            json!({long.clone(): 1}),
            json!({long.clone(): 1, "aab": 1}),
            json!({long: 1, "x": 1}),
            json!({"aab": 1}),
        ];
        let (expected, actual) = verdicts(&[TargetDialect::Draft07], &body, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_anchor_keeps_the_error() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            ReverseCodeGenError::RefToInertAnchor {
                dialect: TargetDialect::Draft07,
                keyword: "$anchor".to_string(),
                anchor: "k".to_string(),
                reference: "#k".to_string(),
            },
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "unevaluatedProperties".to_string(),
                pointer: String::new(),
            },
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "allOf": [{"$ref": "#k"}],
                "unevaluatedProperties": false,
                "$defs": {"K": {"$anchor": "k", "properties": {"k": {}}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_the_keyword_keeps_the_error() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = unrepresentable("");
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "properties": {"a": {"$ref": "#/unevaluatedProperties"}},
                "unevaluatedProperties": {"type": "integer"}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_in_place_ref_cycle_keeps_the_error() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = unrepresentable("");
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "properties": {"a": {}},
                "anyOf": [{"$ref": "#"}, {"type": "object"}],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pattern_only_a_branch_evaluates_keeps_the_error() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = unrepresentable("");
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "anyOf": [{"patternProperties": {"^x-": {}}}, {"type": "object"}],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_part_in_a_nested_resource_keeps_the_error() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = unrepresentable("");
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "allOf": [{"$id": "https://example.com/part", "properties": {"p": {}}}],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_conditional_name_a_static_pattern_matches_is_left_to_that_pattern() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "patternProperties": {"^x-": {}},
            "anyOf": [{"properties": {"x-b": {}}}, {"type": "object"}],
            "additionalProperties": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "patternProperties": {"^x-": {}},
                "anyOf": [{"properties": {"x-b": {}}}, {"type": "object"}],
                "unevaluatedProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_and_the_document_agree_on_a_closure_over_one_of_branches() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &DRAFTS_4_TO_7,
            &one_of_branches(),
            &[
                json!({"a": 1, "b": 2}),
                json!({"c": "x"}),
                json!({"a": 1, "b": 2, "c": "x"}),
                json!({"b": 2, "c": 3}),
                json!({"c": "x", "d": 1}),
                json!({"a": 1}),
                json!({"b": "no"}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_and_the_document_agree_when_a_branch_evaluates_every_property() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &DRAFTS_4_TO_7,
            &json!({
                "anyOf": [
                    {"required": ["m"], "additionalProperties": {"type": "string"}},
                    {"properties": {"b": {}}}
                ],
                "unevaluatedProperties": {"type": "integer"}
            }),
            &[
                json!({"m": "x", "z": "y"}),
                json!({"m": "x", "z": 1}),
                json!({"b": true, "z": 1}),
                json!({"b": true, "z": "y"}),
                json!({"m": 1, "b": "x"}),
                json!({}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_and_the_document_agree_on_if_then_else() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &[TargetDialect::Draft07],
            &json!({
                "if": {"properties": {"kind": {"const": "t"}}, "required": ["kind"]},
                "then": {"properties": {"t": {}}},
                "else": {"properties": {"e": {}}},
                "unevaluatedProperties": false
            }),
            &[
                json!({"kind": "t", "t": 1}),
                json!({"kind": "t", "e": 1}),
                json!({"kind": "u", "e": 1}),
                json!({"kind": "u"}),
                json!({"e": 1}),
                json!({"t": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_and_the_document_agree_on_nested_branches_and_dependent_schemas() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &DRAFTS_4_TO_7,
            &json!({
                "properties": {"card": {}},
                "allOf": [{"$ref": "#/$defs/Outer"}],
                "dependentSchemas": {"card": {"properties": {"billing": {}}}},
                "unevaluatedProperties": false,
                "$defs": {
                    "Outer": {
                        "anyOf": [
                            {
                                "properties": {"o": {}},
                                "required": ["o"],
                                "oneOf": [
                                    {"properties": {"p": {"type": "integer"}}, "required": ["p"]},
                                    {"properties": {"q": {}}, "required": ["q"]}
                                ]
                            },
                            {"properties": {"r": {}}, "required": ["r"]}
                        ]
                    }
                }
            }),
            &[
                json!({"o": 1, "p": 1}),
                json!({"o": 1, "q": 1}),
                json!({"o": 1, "p": 1, "q": 1}),
                json!({"o": 1, "p": "x", "q": 1}),
                json!({"r": 1}),
                json!({"r": 1, "p": 1}),
                json!({"r": 1, "o": 1}),
                json!({"r": 1, "card": 1, "billing": 1}),
                json!({"r": 1, "billing": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }
}
