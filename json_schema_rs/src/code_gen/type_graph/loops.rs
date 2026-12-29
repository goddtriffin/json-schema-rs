//! Loops of schemas that apply to one value: a schema that leads back to itself through `$ref`,
//! `allOf`, `anyOf` and `oneOf`, without going into a property or an item.
//!
//! A union's variants also hold the schemas around the union, so on a loop they gather the
//! schemas passed on the way. [`Loops`] tells the builder which branches stay on their union's
//! loop, and which of those a value can still leave it through.

use super::keywords::Keywords;
use crate::json_schema::{JsonSchema, Registry, Schema, SchemaRef, Scope};
use std::collections::{HashMap, HashSet};

/// A schema object and the scope it is evaluated in (inside its own `$id`).
type Located<'r> = (&'r JsonSchema, Scope);

/// The loops found so far. Every schema is on exactly one: most on one of their own.
#[derive(Default)]
pub(super) struct Loops {
    /// Schema address → index in `loops`.
    of: HashMap<usize, usize>,
    loops: Vec<Vec<Member>>,
}

/// A schema on a loop, and what it needs of the loop's other schemas to accept a value.
struct Member {
    address: usize,
    /// One entry per need: a `$ref` target or `allOf` entry (that schema), or a union without a
    /// branch off the loop (any of its branches).
    needs: Vec<Vec<usize>>,
}

/// A schema being visited by [`Loops::explore`].
struct Visit<'r> {
    address: usize,
    /// The schemas it applies in place, and the next one to examine.
    successors: Vec<Located<'r>>,
    next: usize,
    /// The place in discovery order, and the earliest open schema it leads to.
    order: usize,
    lowest: usize,
}

/// The schemas one schema applies to the same value.
struct Applied<'r> {
    /// All of them must hold: the `$ref` target and the `allOf` entries.
    all: Vec<Located<'r>>,
    /// Per `anyOf` / `oneOf`: its object branches, and whether a `true` branch is beside them.
    unions: Vec<(Vec<Located<'r>>, bool)>,
}

pub(super) fn address(schema: &JsonSchema) -> usize {
    std::ptr::from_ref(schema) as usize
}

impl Loops {
    /// Whether `branch`, applied by `owner`, leads back to `owner`.
    pub(super) fn leads_back<'r>(
        &mut self,
        owner: Located<'r>,
        branch: Located<'r>,
        registry: &'r Registry<'r>,
    ) -> bool {
        self.of(owner, registry) == self.of(branch, registry)
    }

    fn of<'r>(&mut self, schema: Located<'r>, registry: &'r Registry<'r>) -> Option<usize> {
        let key: usize = address(schema.0);
        if !self.of.contains_key(&key) {
            self.explore(schema, registry);
        }
        self.of.get(&key).copied()
    }

    /// The schemas on `owner`'s loop that can accept a value without the schemas `held`, each
    /// with the number of steps its shortest way off the loop takes. Evaluation that returns to
    /// a schema at the same value never ends, so a schema without a way accepts nothing there.
    /// Linear in the size of the loop.
    pub(super) fn ways_out<'r>(
        &mut self,
        owner: Located<'r>,
        held: &HashSet<usize>,
        registry: &'r Registry<'r>,
    ) -> HashMap<usize, usize> {
        let mut steps: HashMap<usize, usize> = HashMap::new();
        let Some(index) = self.of(owner, registry) else {
            return steps;
        };
        let members: &[Member] = &self.loops[index];
        // Schema → the needs it answers, each as (member, need).
        let mut answers: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        let mut open: Vec<Vec<bool>> = Vec::with_capacity(members.len());
        let mut left: Vec<usize> = Vec::with_capacity(members.len());
        let mut round: Vec<usize> = Vec::new();
        for (m, member) in members.iter().enumerate() {
            for (n, need) in member.needs.iter().enumerate() {
                for schema in need {
                    answers.entry(*schema).or_default().push((m, n));
                }
            }
            open.push(vec![true; member.needs.len()]);
            left.push(member.needs.len());
            if member.needs.is_empty() && !held.contains(&member.address) {
                round.push(member.address);
            }
        }
        let mut step: usize = 0;
        while !round.is_empty() {
            let mut next: Vec<usize> = Vec::new();
            for schema in round {
                steps.insert(schema, step);
                for &(m, n) in answers.get(&schema).into_iter().flatten() {
                    if !std::mem::replace(&mut open[m][n], false) {
                        continue;
                    }
                    left[m] -= 1;
                    if left[m] == 0 && !held.contains(&members[m].address) {
                        next.push(members[m].address);
                    }
                }
            }
            round = next;
            step += 1;
        }
        steps
    }

    /// Finds the loop of every schema `start` leads to in place that is not known yet: Tarjan's
    /// strongly connected components, with an explicit stack.
    fn explore<'r>(&mut self, start: Located<'r>, registry: &'r Registry<'r>) {
        // Schemas of no finished component.
        let mut open: Vec<Located<'r>> = Vec::new();
        let mut orders: HashMap<usize, usize> = HashMap::new();
        let mut path: Vec<Visit<'r>> = Vec::new();
        let mut entering: Option<Located<'r>> = Some(start);
        loop {
            if let Some(schema) = entering.take() {
                let order: usize = orders.len();
                let key: usize = address(schema.0);
                orders.insert(key, order);
                open.push(schema);
                path.push(Visit {
                    address: key,
                    successors: Applied::by(schema, registry).into_list(),
                    next: 0,
                    order,
                    lowest: order,
                });
            }
            let Some(visit) = path.last_mut() else {
                return;
            };
            if let Some(&successor) = visit.successors.get(visit.next) {
                visit.next += 1;
                let key: usize = address(successor.0);
                if !self.of.contains_key(&key) {
                    match orders.get(&key) {
                        Some(&order) => visit.lowest = visit.lowest.min(order),
                        None => entering = Some(successor),
                    }
                }
                continue;
            }
            let (key, order, lowest): (usize, usize, usize) =
                (visit.address, visit.order, visit.lowest);
            path.pop();
            if let Some(parent) = path.last_mut() {
                parent.lowest = parent.lowest.min(lowest);
            }
            if lowest == order {
                // `key` and every schema opened after it are one component.
                let first: usize = open
                    .iter()
                    .rposition(|(member, _)| address(member) == key)
                    .unwrap_or_default();
                self.close(&open.split_off(first), registry);
            }
        }
    }

    /// Records the members of a strongly connected component.
    fn close<'r>(&mut self, members: &[Located<'r>], registry: &'r Registry<'r>) {
        let index: usize = self.loops.len();
        self.of
            .extend(members.iter().map(|(member, _)| (address(member), index)));
        // A schema on a loop of its own is never asked for its ways out.
        if members.len() == 1 {
            self.loops.push(Vec::new());
            return;
        }
        let inside = |(schema, _): &Located<'r>| self.of.get(&address(schema)) == Some(&index);
        let loop_members: Vec<Member> = members
            .iter()
            .map(|&member| {
                let applied: Applied<'r> = Applied::by(member, registry);
                let mut needs: Vec<Vec<usize>> = applied
                    .all
                    .iter()
                    .filter(|schema| inside(schema))
                    .map(|(schema, _)| vec![address(schema)])
                    .collect();
                needs.extend(
                    applied
                        .unions
                        .iter()
                        .filter(|(branches, any_value)| !any_value && branches.iter().all(inside))
                        .map(|(branches, _)| branches.iter().map(|(b, _)| address(b)).collect()),
                );
                Member {
                    address: address(member.0),
                    needs,
                }
            })
            .collect();
        self.loops.push(loop_members);
    }
}

impl<'r> Applied<'r> {
    /// What `schema` applies in place. A `$ref` that does not resolve applies nothing;
    /// flattening reports it.
    fn by((schema, scope): Located<'r>, registry: &'r Registry<'r>) -> Self {
        let keywords: Keywords<'r> = Keywords::of(schema, registry.dialect(scope));
        let objects = |list: &'r [Schema]| -> Vec<Located<'r>> {
            list.iter()
                .filter_map(Schema::as_object)
                .map(|entry| (entry, registry.enter(scope, entry)))
                .collect()
        };
        let mut all: Vec<Located<'r>> = keywords.all_of().map_or_else(Vec::new, objects);
        if let Some(resolved) = keywords
            .ref_()
            .and_then(|reference| registry.resolve(scope, reference).ok())
            && let SchemaRef::Object(target) = resolved.schema
        {
            all.push((target, registry.enter(resolved.scope, target)));
        }
        let unions: Vec<(Vec<Located<'r>>, bool)> = [keywords.any_of(), keywords.one_of()]
            .into_iter()
            .flatten()
            .map(|list| {
                let any_value: bool = list.iter().any(|b| matches!(b, Schema::Bool(true)));
                (objects(list), any_value)
            })
            .collect();
        Self { all, unions }
    }

    fn into_list(self) -> Vec<Located<'r>> {
        let mut out: Vec<Located<'r>> = self.all;
        out.extend(self.unions.into_iter().flat_map(|(branches, _)| branches));
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::code_gen::{CodeGenSettings, generate_rust};
    use crate::json_schema::Schema;
    use serde_json::{Map, Value, json};

    /// How many structs and enums `root` generates.
    fn type_count(root: &Value, self_validating: bool) -> usize {
        let settings: CodeGenSettings = CodeGenSettings::builder()
            .self_validating(self_validating)
            .discriminators(crate::code_gen::Discriminators::Tagged)
            .build();
        let schema: Schema = Schema::try_from(root).expect("parse schema");
        let code: Vec<u8> = generate_rust(&[schema], &settings)
            .expect("generate")
            .per_schema
            .remove(0);
        String::from_utf8(code)
            .expect("UTF-8")
            .lines()
            .filter(|line: &&str| line.starts_with("pub struct") || line.starts_with("pub enum"))
            .count()
    }

    /// [`type_count`] for each size, with and without self-validation.
    fn type_counts(build: impl Fn(usize) -> Value) -> Vec<(usize, usize, usize)> {
        [3, 4, 8, 16]
            .into_iter()
            .map(|n: usize| {
                let root: Value = build(n);
                (n, type_count(&root, true), type_count(&root, false))
            })
            .collect()
    }

    /// `n` objects whose `keyword` names every other one, then `exits`; the root is a `$ref` to
    /// the one at `entry`.
    fn mutual_unions(n: usize, keyword: &str, entry: usize, exits: &[Value]) -> Value {
        let definitions: Map<String, Value> = (0..n)
            .map(|i: usize| {
                let branches: Vec<Value> = (0..n)
                    .filter(|other: &usize| *other != i)
                    .map(|other: usize| json!({"$ref": format!("#/$defs/D{other}")}))
                    .chain(exits.iter().cloned())
                    .collect();
                let definition: Value = json!({
                    "type": "object",
                    "properties": {format!("p{i}"): {"type": "string"}},
                    keyword: branches
                });
                (format!("D{i}"), definition)
            })
            .collect();
        json!({"$ref": format!("#/$defs/D{entry}"), "$defs": definitions})
    }

    /// A base object whose `keyword` names `n` children, each an `allOf` of the base and its own
    /// properties; the root is a `$ref` to the definition `entry`.
    fn base_and_children(n: usize, keyword: &str, entry: &str) -> Value {
        let branches: Vec<Value> = (0..n)
            .map(|i: usize| json!({"$ref": format!("#/$defs/C{i}")}))
            .collect();
        let mut definitions: Map<String, Value> = (0..n)
            .map(|i: usize| {
                let child: Value = json!({"allOf": [
                    {"$ref": "#/$defs/Base"},
                    {"type": "object", "properties": {format!("c{i}"): {"type": "integer"}}}
                ]});
                (format!("C{i}"), child)
            })
            .collect();
        definitions.insert(
            "Base".to_string(),
            json!({
                "type": "object",
                "properties": {"kind": {"type": "string"}},
                "required": ["kind"],
                keyword: branches
            }),
        );
        json!({"$ref": format!("#/$defs/{entry}"), "$defs": definitions})
    }

    #[test]
    fn mutual_any_ofs_generate_a_type_per_pair_of_definitions() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 9, 6), (4, 16, 10), (8, 64, 36), (16, 256, 136)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| mutual_unions(n, "anyOf", 0, &[]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_one_ofs_generate_a_type_per_pair_of_definitions() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 9, 6), (4, 16, 10), (8, 64, 36), (16, 256, 136)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| mutual_unions(n, "oneOf", 0, &[]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_with_a_branch_off_the_loop_stay_quadratic() {
        let leaf: Value = json!({
            "type": "object",
            "properties": {"leaf": {"type": "integer"}},
            "required": ["leaf"]
        });
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 21, 15), (4, 38, 26), (8, 156, 100), (16, 632, 392)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| mutual_unions(n, "anyOf", 0, std::slice::from_ref(&leaf)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_generate_as_many_types_from_every_entry() {
        let expected: Vec<usize> = vec![36; 6];
        let actual: Vec<usize> = (0..6)
            .map(|entry: usize| type_count(&mutual_unions(6, "anyOf", entry, &[]), true))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_and_children_in_any_of_generate_a_type_per_child() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 7, 4), (4, 9, 5), (8, 17, 9), (16, 33, 17)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| base_and_children(n, "anyOf", "Base"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_and_children_in_one_of_generate_a_type_per_child() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 7, 4), (4, 9, 5), (8, 17, 9), (16, 33, 17)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| base_and_children(n, "oneOf", "Base"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_with_a_discriminator_and_children_generate_a_type_per_child() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 7, 4), (4, 9, 5), (8, 17, 9), (16, 33, 17)];
        let actual: Vec<(usize, usize, usize)> = type_counts(|n: usize| {
            let mut root: Value = base_and_children(n, "oneOf", "Base");
            root["$defs"]["Base"]["discriminator"] = json!({"propertyName": "kind"});
            root
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_and_children_generate_as_many_types_from_a_child() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 7, 4), (4, 9, 5), (8, 17, 9), (16, 33, 17)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| base_and_children(n, "oneOf", "C1"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn order_of_the_branches_does_not_change_how_many_types_a_loop_generates() {
        let mut root: Value = mutual_unions(5, "anyOf", 0, &[json!({"type": "integer"})]);
        let expected: usize = type_count(&root, true);
        for (_, definition) in root["$defs"].as_object_mut().expect("definitions") {
            definition["anyOf"]
                .as_array_mut()
                .expect("branches")
                .reverse();
        }
        let actual: usize = type_count(&root, true);
        assert_eq!(expected, actual);
    }
}
