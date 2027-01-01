//! The dynamic scopes a generated type can be read in below another type: what its value is
//! judged by when a plain read reaches it without the resources around it (see
//! [`generated`](super::generated), *Dynamic scope*).
//!
//! A plain read starts at some type, and a type is only found below another where the schema of
//! that one applies its schema by a static keyword, since codegen reads nothing through a dynamic
//! reference. So a walk over the static edges from every type's entries, carrying the
//! anchor-declaring resources passed, finds every scope that the types of these validators give.
//! Types of other validators can give more: those of one input that hold a type of the module
//! several inputs share. Of the resources of a scope only the outermost that declares an anchor
//! matters (2020-12 core §8.2.3.2), so one that declares nothing new is left out.

use super::compiled::{CompiledSchema, Keyword, NodeId, PropertiesId};
use super::recursion::static_targets;
use crate::json_schema::Scope;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// The most scopes kept for one subschema. A schema can give a subschema more than exponentially
/// many (one per order of its resources), and a refused value is judged in each.
const MOST_SCOPES: usize = 32;

/// The dynamic scopes that entries of generated types can be reached in from other types' entries.
#[derive(Debug)]
pub(super) struct OuterScopes {
    /// Per entry an outer scope can change, its scopes, or `None` for too many to tell.
    scopes: HashMap<NodeId, Option<Vec<Box<[Scope]>>>>,
    /// Per node, whether an outer scope can change it.
    redirectable: Vec<bool>,
}

impl OuterScopes {
    pub(super) fn new(schema: &CompiledSchema, types: &[Box<[NodeId]>]) -> OuterScopes {
        let targets: Vec<Vec<usize>> = static_targets(schema);
        let redirectable: Vec<bool> = leading_to_dynamic_references(schema, &targets);
        let mut walk: Walk<'_> = Walk {
            schema,
            scopes: vec![Box::default()],
            numbers: HashMap::from([(Box::default(), 0)]),
            entered: HashMap::new(),
        };
        // Per node, the scopes its keywords are evaluated in, or `None` for too many to tell.
        let mut found: Vec<Option<Vec<usize>>> = vec![Some(Vec::new()); schema.nodes.len()];
        let mut stack: Vec<(usize, Option<usize>)> = types
            .iter()
            .flatten()
            .map(|entry: &NodeId| (entry.index(), Some(0)))
            .collect();
        while let Some((node, outside)) = stack.pop() {
            if !redirectable[node] {
                continue;
            }
            let Some(known) = &mut found[node] else {
                continue;
            };
            let mut inside: Option<usize> =
                outside.map(|outside: usize| walk.enter(outside, schema.nodes[node].scope));
            match inside {
                Some(scope) if known.contains(&scope) => continue,
                Some(scope) if known.len() < MOST_SCOPES => known.push(scope),
                _ => {
                    inside = None;
                    found[node] = None;
                }
            }
            stack.extend(targets[node].iter().map(|target: &usize| (*target, inside)));
        }
        let mut scopes: HashMap<NodeId, Option<Vec<Box<[Scope]>>>> = HashMap::new();
        for entry in types.iter().flatten() {
            let index: usize = entry.index();
            if !redirectable[index] {
                continue;
            }
            let own: usize = walk.enter(0, schema.nodes[index].scope);
            let outer = found[index].as_ref().map(|scopes: &Vec<usize>| {
                let outer = scopes.iter().filter(|scope: &&usize| **scope != own);
                outer.map(|scope| walk.scopes[*scope].clone()).collect()
            });
            scopes.insert(*entry, outer);
        }
        OuterScopes {
            scopes,
            redirectable,
        }
    }

    /// The scopes `entry`, an entry of a type, can be reached in besides its own, each as its
    /// anchor-declaring resources, outermost first: `None` when there are too many to tell.
    pub(super) fn of(&self, entry: NodeId) -> Option<&[Box<[Scope]>]> {
        self.scopes
            .get(&entry)
            .map_or(Some(&[]), |scopes| scopes.as_deref())
    }

    /// Whether some scope could accept `value` at `entry`, whatever its dynamic references lead
    /// to: what is asked of an entry whose scopes are too many to tell. `false` only when a check
    /// that no scope changes refuses the value.
    pub(super) fn may_accept(&self, schema: &CompiledSchema, entry: NodeId, value: &Value) -> bool {
        let mut possible: Possible<'_> = Possible {
            schema,
            redirectable: &self.redirectable,
            asked: HashMap::new(),
            depth: 0,
        };
        possible.node(entry, value)
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread compared a resource's anchors with a scope's.
    static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The scopes met so far, numbered.
struct Walk<'a> {
    schema: &'a CompiledSchema,
    scopes: Vec<Box<[Scope]>>,
    numbers: HashMap<Box<[Scope]>, usize>,
    /// [`Walk::enter`]'s answers: most nodes enter a resource that others entered from the same
    /// scope, and comparing the anchors of both takes as long as they are many.
    entered: HashMap<(usize, Scope), usize>,
}

impl Walk<'_> {
    /// The number of the scope inside `resource` entered from scope `outside`.
    fn enter(&mut self, outside: usize, resource: Scope) -> usize {
        if !self.schema.declares_anchor(resource) {
            return outside;
        }
        if let Some(number) = self.entered.get(&(outside, resource)) {
            return *number;
        }
        let number: usize = if self.adds(outside, resource) {
            let around: &[Scope] = &self.scopes[outside];
            let scope: Box<[Scope]> = around.iter().copied().chain([resource]).collect();
            let next: usize = self.scopes.len();
            let number: usize = *self.numbers.entry(scope.clone()).or_insert(next);
            if number == next {
                self.scopes.push(scope);
            }
            number
        } else {
            outside
        };
        self.entered.insert((outside, resource), number);
        number
    }

    /// Whether `resource` declares an anchor that no resource of scope `outside` does.
    fn adds(&self, outside: usize, resource: Scope) -> bool {
        #[cfg(test)]
        COMPARED.with(|count| count.set(count.get() + 1));
        let outside: &[Scope] = &self.scopes[outside];
        let declared = |resource: &Scope| {
            let anchors = self.schema.dynamic_anchors.get(resource);
            anchors.into_iter().flatten().map(|(name, _)| &**name)
        };
        let recursive = |resource: &Scope| self.schema.recursive_anchors.contains_key(resource);
        let known: HashSet<&str> = outside.iter().flat_map(declared).collect();
        declared(&resource).any(|name: &str| !known.contains(name))
            || recursive(&resource) && !outside.iter().any(recursive)
    }
}

/// An evaluation that asks only the checks no dynamic scope changes (see
/// [`OuterScopes::may_accept`]). Each keyword it cannot decide holds.
struct Possible<'a> {
    schema: &'a CompiledSchema,
    redirectable: &'a [bool],
    /// The answers by subschema and value address. One still being found counts as accepted, which
    /// ends an in-place loop.
    asked: HashMap<(NodeId, usize), bool>,
    /// How many subschemas are being asked, one inside another.
    depth: usize,
}

impl Possible<'_> {
    fn node(&mut self, node: NodeId, value: &Value) -> bool {
        if !self.redirectable[node.index()] {
            return self.schema.is_valid_at(&[node], value);
        }
        let key: (NodeId, usize) = (node, std::ptr::from_ref(value).addr());
        if let Some(answer) = self.asked.get(&key) {
            return *answer;
        }
        if self.depth == self.schema.max_depth {
            return true;
        }
        self.asked.insert(key, true);
        self.depth += 1;
        let schema: &CompiledSchema = self.schema;
        let accepted: bool = schema.nodes[node.index()]
            .keywords
            .iter()
            .all(|keyword: &Keyword| self.keyword(keyword, value));
        self.depth -= 1;
        self.asked.insert(key, accepted);
        accepted
    }

    fn keyword(&mut self, keyword: &Keyword, value: &Value) -> bool {
        match (keyword, value) {
            (Keyword::Ref { target, .. }, _) => self.node(*target, value),
            (Keyword::AllOf(nodes), _) => nodes.iter().all(|node| self.node(*node, value)),
            // More branches of a `oneOf` may seem to accept the value than do.
            (Keyword::AnyOf(union) | Keyword::OneOf(union), _) => {
                union.nodes.iter().any(|node| self.node(*node, value))
            }
            (
                Keyword::IfThenElse {
                    condition,
                    then,
                    otherwise,
                },
                _,
            ) => {
                if self.redirectable[condition.index()] {
                    return true;
                }
                let taken: &Option<NodeId> = if self.node(*condition, value) {
                    then
                } else {
                    otherwise
                };
                taken.is_none_or(|node: NodeId| self.node(node, value))
            }
            (Keyword::DependentSchemas { dependencies, .. }, Value::Object(object)) => dependencies
                .iter()
                .all(|(name, node)| !object.contains_key(&**name) || self.node(*node, value)),
            (Keyword::Properties(id), Value::Object(object)) => self.properties(*id, object),
            (Keyword::ClosedProperties(id), Value::Object(object)) => {
                let table = self.schema.property_table(*id);
                object.keys().all(|name: &String| table.contains(name))
                    && self.properties(*id, object)
            }
            (Keyword::PatternProperties(patterns), Value::Object(object)) => {
                patterns.iter().all(|(pattern, node)| {
                    object.iter().all(|(name, member)| {
                        self.schema.pattern(*pattern).is_match(name) != Some(true)
                            || self.node(*node, member)
                    })
                })
            }
            (Keyword::AdditionalProperties { node, known }, Value::Object(object)) => {
                object.iter().all(|(name, member)| {
                    self.schema.is_known(known, name) != Ok(false) || self.node(*node, member)
                })
            }
            (Keyword::Items { node, .. }, Value::Array(items)) => {
                items.iter().all(|item: &Value| self.node(*node, item))
            }
            (Keyword::PrefixItems(tuple), Value::Array(items)) => {
                items.iter().enumerate().all(|(index, item)| {
                    let node: Option<NodeId> = tuple.prefix.get(index).copied().or(tuple.rest);
                    node.is_none_or(|node: NodeId| self.node(node, item))
                })
            }
            (Keyword::Not(node) | Keyword::PropertyNames(node), _)
                if self.redirectable[node.index()] =>
            {
                true
            }
            (Keyword::Contains(contains), _) if self.redirectable[contains.node.index()] => true,
            // The last two depend on what the dynamic references beside them evaluate. What a
            // member `requires` may lead to one in a newer resource.
            (
                Keyword::Requires(_)
                | Keyword::DynamicRef(_)
                | Keyword::RecursiveRef { .. }
                | Keyword::UnevaluatedProperties(_)
                | Keyword::UnevaluatedItems(_),
                _,
            ) => true,
            _ => self.schema.holds(keyword, value),
        }
    }

    fn properties(&mut self, id: PropertiesId, object: &Map<String, Value>) -> bool {
        self.schema.property_table(id).iter().all(|(name, node)| {
            object
                .get(name)
                .is_none_or(|member: &Value| self.node(node, member))
        })
    }
}

/// Per node, whether it holds a dynamic reference or leads to one through `targets`: what an outer
/// scope can change. What a dynamic reference leads to needs no look, as the reference counts.
fn leading_to_dynamic_references(schema: &CompiledSchema, targets: &[Vec<usize>]) -> Vec<bool> {
    let mut sources: Vec<Vec<usize>> = vec![Vec::new(); targets.len()];
    for (node, targets) in targets.iter().enumerate() {
        for target in targets {
            sources[*target].push(node);
        }
    }
    let mut leading: Vec<bool> = vec![false; targets.len()];
    let mut stack: Vec<usize> = (0..targets.len())
        .filter(|node: &usize| {
            schema.nodes[*node]
                .keywords
                .iter()
                .any(|keyword: &Keyword| {
                    matches!(
                        keyword,
                        Keyword::DynamicRef(_) | Keyword::RecursiveRef { .. }
                    )
                })
        })
        .collect();
    while let Some(node) = stack.pop() {
        if !std::mem::replace(&mut leading[node], true) {
            stack.extend(&sources[node]);
        }
    }
    leading
}

#[cfg(test)]
mod tests {
    use super::{COMPARED, MOST_SCOPES, OuterScopes};
    use crate::json_schema::{JsonSchemaSettings, Registry, RegistryBuilder, Schema, Scope};
    use crate::validator::CompiledSchema;
    use crate::validator::compiled::{CompiledEntries, NodeId};
    use serde_json::{Value, json};

    /// The outer scopes of the last of `uris`, read below the others, as positions in `uris`.
    fn outer_scopes(schema: &Value, uris: &[&str]) -> Option<Vec<Vec<usize>>> {
        let schema: Schema = Schema::new_from_serde_value(schema, &JsonSchemaSettings::default())
            .expect("a valid schema");
        let registry: Registry = uris
            .iter()
            .fold(Registry::builder(), |builder, uri| builder.entry(*uri))
            .build(&schema)
            .expect("a registry");
        let types: Vec<[&str; 1]> = uris.iter().map(|uri: &&str| [*uri]).collect();
        let types: Vec<&[&str]> = types.iter().map(<[&str; 1]>::as_slice).collect();
        let (compiled, entries): CompiledEntries =
            CompiledSchema::with_entries(&registry, &types).expect("compiles");
        let position = |scope: &Scope| -> usize {
            entries
                .iter()
                .position(|entry| compiled.nodes[entry[0].index()].scope == *scope)
                .expect("a listed resource")
        };
        let mut scopes: Vec<Vec<usize>> = OuterScopes::new(&compiled, &entries)
            .of(entries[uris.len() - 1][0])?
            .iter()
            .map(|scope| scope.iter().map(position).collect())
            .collect();
        scopes.sort();
        Some(scopes)
    }

    /// Per schema, the scopes that `list` is found in below the root.
    #[test]
    fn outer_scopes_are_the_anchor_declaring_resources_around_a_dynamic_reference() {
        let list = |items: &Value, anchor: &Value| -> Value {
            json!({"$id": "list", "items": items, "$defs": {"T": anchor}})
        };
        let bundle = |list: Value, reference: Value, anchor: Value| -> Value {
            json!({
                "$id": "https://x.test/root",
                "properties": {"v": reference},
                "$defs": {"list": list, "T": anchor}
            })
        };
        let dynamic: Value = json!({"$dynamicRef": "#T"});
        let to_list: Value = json!({"$ref": "list"});
        let anchor: Value = json!({"$dynamicAnchor": "T"});
        let expected: Vec<(&str, Option<Vec<Vec<usize>>>)> = vec![
            ("redirected", Some(vec![vec![0]])),
            ("redirected below propertyNames", Some(vec![vec![0]])),
            ("reached through propertyNames", Some(vec![vec![0]])),
            ("no anchor outside", Some(vec![])),
            ("outer resource does not lead to it", Some(vec![])),
            ("no dynamic reference", Some(vec![])),
        ];
        let actual: Vec<(&str, Option<Vec<Vec<usize>>>)> = [
            (
                "redirected",
                bundle(list(&dynamic, &anchor), to_list.clone(), anchor.clone()),
            ),
            (
                "redirected below propertyNames",
                bundle(
                    list(&json!({"propertyNames": dynamic}), &anchor),
                    to_list.clone(),
                    anchor.clone(),
                ),
            ),
            (
                "reached through propertyNames",
                bundle(
                    list(&dynamic, &anchor),
                    json!({"propertyNames": to_list}),
                    anchor.clone(),
                ),
            ),
            (
                "no anchor outside",
                bundle(list(&dynamic, &anchor), to_list.clone(), json!({})),
            ),
            (
                "outer resource does not lead to it",
                bundle(list(&dynamic, &anchor), json!({}), anchor.clone()),
            ),
            (
                "no dynamic reference",
                bundle(list(&json!({}), &anchor), to_list.clone(), anchor),
            ),
        ]
        .into_iter()
        .map(|(name, schema): (&str, Value)| {
            let uris: [&str; 2] = ["https://x.test/root", "https://x.test/list"];
            (name, outer_scopes(&schema, &uris))
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// Enough [`connected`] resources for too many scopes to tell.
    const CONNECTED: usize = 8;

    /// `resources` schemas that each declare an anchor of their own and lead to one another and
    /// to a dynamic reference.
    fn connected(resources: usize) -> Value {
        let all: Vec<Value> = (0..resources)
            .map(|index: usize| json!({"$ref": format!("r{index}")}))
            .collect();
        let definitions: serde_json::Map<String, Value> = (0..resources)
            .map(|index: usize| {
                let definition: Value = json!({
                    "$id": format!("r{index}"),
                    "items": {"anyOf": all},
                    "contains": {"$dynamicRef": format!("#T{index}")},
                    "$defs": {"T": {"$dynamicAnchor": format!("T{index}")}}
                });
                (format!("r{index}"), definition)
            })
            .collect();
        json!({"$id": "https://x.test/root", "$ref": "r0", "$defs": definitions})
    }

    #[test]
    fn outer_scopes_past_the_limit_are_not_told() {
        let of = |resources: usize| -> Option<usize> {
            let uris: Vec<String> = (0..resources)
                .map(|index: usize| format!("https://x.test/r{index}"))
                .collect();
            let uris: Vec<&str> = uris.iter().map(String::as_str).collect();
            outer_scopes(&connected(resources), &uris).map(|scopes| scopes.len())
        };
        // Each sequence of distinct resources with the one asked for in it, but not alone.
        let expected: [Option<usize>; 3] = [Some(2), Some(10), None];
        let actual: [Option<usize>; 3] = [of(2), of(3), of(8)];
        assert_eq!(expected, actual, "at most {MOST_SCOPES}");
    }

    #[test]
    fn anchors_are_compared_once_per_resource_and_scope_however_many_references_there_are() {
        let compared = |anchors: usize| -> usize {
            let definitions = || -> serde_json::Map<String, Value> {
                (0..anchors)
                    .map(|index: usize| {
                        let name: String = format!("T{index}");
                        (name.clone(), json!({"$dynamicAnchor": name}))
                    })
                    .collect()
            };
            let references: Vec<Value> = (0..anchors)
                .map(|index: usize| json!({"$dynamicRef": format!("#T{index}")}))
                .collect();
            let mut outside: serde_json::Map<String, Value> = definitions();
            outside.insert(
                "inner".to_string(),
                json!({"$id": "inner", "allOf": references, "$defs": definitions()}),
            );
            let schema: Value = json!({
                "$id": "https://x.test/root",
                "properties": {"v": {"$ref": "inner"}},
                "$defs": outside
            });
            let before: usize = COMPARED.get();
            outer_scopes(&schema, &["https://x.test/root", "https://x.test/inner"]);
            COMPARED.get() - before
        };
        // The root and the inner resource from no scope, each of them from the root's, and the
        // inner one from its own.
        let expected: [usize; 2] = [5, 5];
        let actual: [usize; 2] = [compared(2), compared(50)];
        assert_eq!(expected, actual);
    }

    /// Which of `values` some scope may accept for a schema with `keywords`, an entry in too many
    /// scopes to tell.
    fn may_accept(keywords: &Value, values: &[Value]) -> Vec<bool> {
        let mut schema: Value = connected(CONNECTED);
        let last: &mut Value = &mut schema["$defs"][format!("r{}", CONNECTED - 1)];
        for (keyword, value) in keywords.as_object().expect("keywords") {
            last[keyword] = value.clone();
        }
        let schema: Schema = Schema::new_from_serde_value(&schema, &JsonSchemaSettings::default())
            .expect("a valid schema");
        let uris: Vec<String> = (0..CONNECTED)
            .map(|index: usize| format!("https://x.test/r{index}"))
            .collect();
        let registry: Registry = uris
            .iter()
            .fold(Registry::builder(), RegistryBuilder::entry)
            .build(&schema)
            .expect("a registry");
        let types: Vec<[&str; 1]> = uris.iter().map(|uri: &String| [uri.as_str()]).collect();
        let types: Vec<&[&str]> = types.iter().map(<[&str; 1]>::as_slice).collect();
        let (compiled, entries): CompiledEntries =
            CompiledSchema::with_entries(&registry, &types).expect("compiles");
        let entry: NodeId = entries[CONNECTED - 1][0];
        let outer: OuterScopes = OuterScopes::new(&compiled, &entries);
        assert_eq!(None, outer.of(entry), "too many scopes to tell");
        values
            .iter()
            .map(|value: &Value| outer.may_accept(&compiled, entry, value))
            .collect()
    }

    /// Per schema of an entry in too many scopes to tell: which of the values some scope may
    /// accept.
    #[test]
    fn checks_that_no_scope_changes_hold_past_the_limit() {
        let dynamic: Value = json!({"$dynamicRef": format!("#T{}", CONNECTED - 1), "minLength": 2});
        let expected: Vec<(&str, Vec<bool>)> = vec![
            ("beside", vec![true, false]),
            ("allOf", vec![true, false]),
            ("oneOf", vec![true, false]),
            ("then", vec![true, false, true]),
            ("properties", vec![true, false]),
            ("closed", vec![true, false, false]),
            ("required", vec![true, false]),
            ("closed required", vec![true, false]),
            ("patternProperties", vec![true, false, true]),
            ("additionalProperties", vec![true, false]),
            ("prefixItems", vec![true, false]),
            ("dependentSchemas", vec![true, false]),
            ("not", vec![true, true]),
            ("static not", vec![true, false]),
        ];
        let actual: Vec<(&str, Vec<bool>)> = [
            (
                "beside",
                json!({"minLength": 2}),
                vec![json!("ab"), json!("a")],
            ),
            (
                "allOf",
                json!({"allOf": [dynamic]}),
                vec![json!("ab"), json!("a")],
            ),
            (
                "oneOf",
                json!({"oneOf": [dynamic, dynamic]}),
                vec![json!("ab"), json!("a")],
            ),
            (
                "then",
                json!({"if": {"type": "string"}, "then": dynamic}),
                vec![json!("ab"), json!("a"), json!(1)],
            ),
            (
                "properties",
                json!({"properties": {"a": dynamic}}),
                vec![json!({"a": "ab"}), json!({"a": "a"})],
            ),
            (
                "closed",
                json!({"properties": {"a": dynamic}, "additionalProperties": false}),
                vec![json!({"a": "ab"}), json!({"a": "a"}), json!({"b": 1})],
            ),
            (
                "required",
                json!({"properties": {"a": dynamic, "b": true}, "required": ["b"]}),
                vec![json!({"a": "ab", "b": 1}), json!({"a": "ab"})],
            ),
            (
                "closed required",
                json!({
                    "properties": {"a": dynamic, "b": true},
                    "required": ["b"],
                    "additionalProperties": false
                }),
                vec![json!({"a": "ab", "b": 1}), json!({"a": "ab"})],
            ),
            (
                "patternProperties",
                json!({"patternProperties": {"^a": dynamic}}),
                vec![json!({"ab": "ab"}), json!({"ab": "a"}), json!({"b": "a"})],
            ),
            (
                "additionalProperties",
                json!({"additionalProperties": dynamic}),
                vec![json!({"a": "ab"}), json!({"a": "a"})],
            ),
            (
                "prefixItems",
                json!({"prefixItems": [dynamic], "items": true, "contains": true}),
                vec![json!(["ab"]), json!(["a"])],
            ),
            (
                "dependentSchemas",
                json!({"dependentSchemas": {"a": {"properties": {"a": dynamic}}}}),
                vec![json!({"a": "ab"}), json!({"a": "a"})],
            ),
            (
                "not",
                json!({"not": dynamic}),
                vec![json!("ab"), json!("a")],
            ),
            (
                "static not",
                json!({"not": {"minLength": 2}}),
                vec![json!("a"), json!("ab")],
            ),
        ]
        .into_iter()
        .map(|(name, keywords, values)| (name, may_accept(&keywords, &values)))
        .collect();
        assert_eq!(expected, actual);
    }
}
