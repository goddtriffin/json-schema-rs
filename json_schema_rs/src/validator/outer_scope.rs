//! The dynamic scopes a generated type can be read in below another type: what its value is
//! judged by when a plain read reaches it without the resources around it (see
//! [`generated`](super::generated), *Dynamic scope*).
//!
//! A plain read starts at some type, and a type is only found below another where the schema of
//! that one applies its schema by a static keyword, since codegen reads nothing through a dynamic
//! reference. So a walk over the static edges from every type's entries, carrying the
//! anchor-declaring resources passed, finds every scope. Of those resources only the outermost
//! that declares an anchor matters (2020-12 core §8.2.3.2), so one that declares nothing new is
//! left out.

use super::compiled::{CompiledSchema, Keyword, NodeId};
use super::recursion::static_targets;
use crate::json_schema::Scope;
use std::collections::HashMap;

/// The most scopes kept for one subschema. A schema can give a subschema more than exponentially
/// many (one per order of its resources), and a refused value is judged in each.
const MOST_SCOPES: usize = 32;

/// The dynamic scopes that entries of generated types can be reached in from other types' entries.
#[derive(Debug)]
pub(super) struct OuterScopes(HashMap<NodeId, Option<Vec<Box<[Scope]>>>>);

impl OuterScopes {
    pub(super) fn new(schema: &CompiledSchema, types: &[Box<[NodeId]>]) -> OuterScopes {
        let targets: Vec<Vec<usize>> = static_targets(schema);
        let redirectable: Vec<bool> = leading_to_dynamic_references(schema, &targets);
        let mut walk: Walk<'_> = Walk {
            schema,
            scopes: vec![Box::default()],
            numbers: HashMap::from([(Box::default(), 0)]),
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
        let outer = |entry: &NodeId| -> Option<Vec<Box<[Scope]>>> {
            let scopes: &Vec<usize> = found[entry.index()].as_ref()?;
            let own: usize = walk.numbers[&walk.entered(0, schema.nodes[entry.index()].scope)];
            let outer = scopes.iter().filter(|scope: &&usize| **scope != own);
            Some(outer.map(|scope| walk.scopes[*scope].clone()).collect())
        };
        OuterScopes(
            types
                .iter()
                .flatten()
                .filter(|entry: &&NodeId| redirectable[entry.index()])
                .map(|entry: &NodeId| (*entry, outer(entry)))
                .collect(),
        )
    }

    /// The scopes `entry`, an entry of a type, can be reached in besides its own, each as its
    /// anchor-declaring resources, outermost first: `None` when there are too many to tell.
    pub(super) fn of(&self, entry: NodeId) -> Option<&[Box<[Scope]>]> {
        self.0
            .get(&entry)
            .map_or(Some(&[]), |scopes| scopes.as_deref())
    }
}

/// The scopes met so far, numbered.
struct Walk<'a> {
    schema: &'a CompiledSchema,
    scopes: Vec<Box<[Scope]>>,
    numbers: HashMap<Box<[Scope]>, usize>,
}

impl Walk<'_> {
    /// The scope inside `resource` entered from scope `outside`.
    fn entered(&self, outside: usize, resource: Scope) -> Box<[Scope]> {
        let outside: &[Scope] = &self.scopes[outside];
        let declared = |resource: &Scope| {
            let anchors = self.schema.dynamic_anchors.get(resource);
            anchors.into_iter().flatten().map(|(name, _)| &**name)
        };
        let recursive = |resource: &Scope| self.schema.recursive_anchors.contains_key(resource);
        let adds: bool = declared(&resource)
            .any(|name: &str| !outside.iter().flat_map(declared).any(|known| known == name))
            || recursive(&resource) && !outside.iter().any(recursive);
        let added: Option<Scope> = adds.then_some(resource);
        outside.iter().copied().chain(added).collect()
    }

    /// The number of [`Walk::entered`].
    fn enter(&mut self, outside: usize, resource: Scope) -> usize {
        if !self.schema.declares_anchor(resource) {
            return outside;
        }
        let scope: Box<[Scope]> = self.entered(outside, resource);
        if let Some(number) = self.numbers.get(&scope) {
            return *number;
        }
        let number: usize = self.scopes.len();
        self.scopes.push(scope.clone());
        self.numbers.insert(scope, number);
        number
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
    use super::{MOST_SCOPES, OuterScopes};
    use crate::json_schema::{JsonSchemaSettings, Registry, Schema, Scope};
    use crate::validator::CompiledSchema;
    use crate::validator::compiled::CompiledEntries;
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
}
