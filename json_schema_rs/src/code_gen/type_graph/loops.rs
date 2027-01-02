//! Loops of schemas that apply to one value: a schema that leads back to itself through `$ref`,
//! `allOf`, `anyOf` and `oneOf`, without going into a property or an item.
//!
//! A union's variants also hold the schemas around the union, so on a loop they gather the
//! schemas passed on the way. [`Loops`] tells the builder which branches stay on their union's
//! loop, and which of those a value can still leave it through.

use super::keywords::Keywords;
use crate::json_schema::{JsonSchema, Registry, Schema, SchemaRef, Scope};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A schema object and the scope it is evaluated in (inside its own `$id`).
type Located<'r> = (&'r JsonSchema, Scope);

/// The loops found so far. Every schema is on exactly one: most on one of their own.
#[derive(Default)]
pub(super) struct Loops {
    /// Schema address → index in `members`.
    of: HashMap<usize, usize>,
    /// The schemas of each loop.
    members: Vec<Vec<Member>>,
    /// Loop and the schemas of it that are held → [`Loops::ways_out`].
    ways_out: HashMap<(usize, Vec<usize>), Rc<HashSet<usize>>>,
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

    /// The loop `schema` is on.
    pub(super) fn of<'r>(
        &mut self,
        schema: Located<'r>,
        registry: &'r Registry<'r>,
    ) -> Option<usize> {
        let key: usize = address(schema.0);
        if !self.of.contains_key(&key) {
            self.explore(schema, registry);
        }
        self.of.get(&key).copied()
    }

    /// The schemas on `owner`'s loop that can accept a value without the schemas `held`.
    /// Evaluation that returns to a schema at the same value never ends, so a schema without a
    /// way out accepts nothing there. Linear in the size of the loop, once per set of its schemas
    /// that are held.
    pub(super) fn ways_out<'r>(
        &mut self,
        owner: Located<'r>,
        held: &HashSet<usize>,
        registry: &'r Registry<'r>,
    ) -> Rc<HashSet<usize>> {
        let Some(index) = self.of(owner, registry) else {
            return Rc::default();
        };
        let mut held: Vec<usize> = held
            .iter()
            .copied()
            .filter(|schema| self.of.get(schema) == Some(&index))
            .collect();
        held.sort_unstable();
        let members: &[Member] = &self.members[index];
        Rc::clone(
            self.ways_out
                .entry((index, held))
                .or_insert_with_key(|(_, held)| Rc::new(find_ways_out(members, held))),
        )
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
        let index: usize = self.members.len();
        self.of
            .extend(members.iter().map(|(member, _)| (address(member), index)));
        // A schema on a loop of its own is never asked for its ways out.
        if members.len() == 1 {
            self.members.push(Vec::new());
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
        self.members.push(loop_members);
    }
}

/// [`Loops::ways_out`] of a loop, with `held` in order.
fn find_ways_out(members: &[Member], held: &[usize]) -> HashSet<usize> {
    let is_held = |schema: usize| held.binary_search(&schema).is_ok();
    let mut out: HashSet<usize> = HashSet::new();
    // Schema → the needs it answers, each as (member, need).
    let mut answers: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    let mut open: Vec<Vec<bool>> = Vec::with_capacity(members.len());
    let mut left: Vec<usize> = Vec::with_capacity(members.len());
    let mut found: Vec<usize> = Vec::new();
    for (m, member) in members.iter().enumerate() {
        for (n, need) in member.needs.iter().enumerate() {
            for schema in need {
                answers.entry(*schema).or_default().push((m, n));
            }
        }
        open.push(vec![true; member.needs.len()]);
        left.push(member.needs.len());
        if member.needs.is_empty() && !is_held(member.address) {
            found.push(member.address);
        }
    }
    while let Some(schema) = found.pop() {
        out.insert(schema);
        for &(m, n) in answers.get(&schema).into_iter().flatten() {
            if std::mem::replace(&mut open[m][n], false) {
                left[m] -= 1;
                if left[m] == 0 && !is_held(members[m].address) {
                    found.push(members[m].address);
                }
            }
        }
    }
    out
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
            vec![(3, 18, 15), (4, 32, 26), (8, 128, 100), (16, 512, 392)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| mutual_unions(n, "anyOf", 0, std::slice::from_ref(&leaf)));
        assert_eq!(expected, actual);
    }

    /// `n` objects whose `anyOf` names every other one through `wrap(i, j)`; the root is a `$ref`
    /// to the first.
    fn wrapped_unions(n: usize, wrap: impl Fn(usize, usize) -> Vec<Value>) -> Value {
        let mut root: Value = mutual_unions(n, "anyOf", 0, &[]);
        for i in 0..n {
            let branches: Vec<Value> = (0..n)
                .filter(|j: &usize| *j != i)
                .map(|j: usize| {
                    let mut inner: Vec<Value> = vec![json!({"$ref": format!("#/$defs/D{j}")})];
                    inner.extend(wrap(i, j));
                    json!({"anyOf": inner})
                })
                .collect();
            root["$defs"][format!("D{i}")]["anyOf"] = Value::Array(branches);
        }
        root["$defs"]["Leaf"] = json!({
            "type": "object",
            "properties": {"leaf": {"type": "integer"}},
            "required": ["leaf"]
        });
        root
    }

    #[test]
    fn mutual_unions_through_an_inline_union_with_an_object_stay_quadratic() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 19, 16), (4, 33, 27), (8, 129, 101), (16, 513, 393)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| wrapped_unions(n, |_, _| vec![json!({"$ref": "#/$defs/Leaf"})]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_through_a_nullable_wrapper_generate_a_type_per_pair_of_definitions() {
        // One more than without the wrappers: `Leaf`, which nothing names.
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 10, 7), (4, 17, 11), (8, 65, 37), (16, 257, 137)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| wrapped_unions(n, |_, _| vec![json!({"type": "null"})]));
        assert_eq!(expected, actual);
    }

    /// [`wrapped_unions`] through `{"anyOf": [X, {"type": "null"}]}`, with `validation` beside
    /// each wrapper's `anyOf` and `keyword` in place of each object's.
    fn validating_wrappers(n: usize, keyword: &str, validation: &Value) -> Value {
        let mut root: Value = wrapped_unions(n, |_, _| vec![json!({"type": "null"})]);
        for i in 0..n {
            let definition: &mut Map<String, Value> = root["$defs"][format!("D{i}")]
                .as_object_mut()
                .expect("definition");
            let mut branches: Value = definition.remove("anyOf").expect("branches");
            for wrapper in branches.as_array_mut().expect("array") {
                let wrapper: &mut Map<String, Value> = wrapper.as_object_mut().expect("wrapper");
                wrapper.extend(validation.as_object().expect("keywords").clone());
            }
            definition.insert(keyword.to_string(), branches);
        }
        root
    }

    #[test]
    fn mutual_any_ofs_through_a_wrapper_with_required_stay_quadratic() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 10, 7), (4, 17, 11), (8, 65, 37), (16, 257, 137)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| validating_wrappers(n, "anyOf", &json!({"required": ["q"]})));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_one_ofs_through_a_wrapper_with_required_stay_quadratic() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 10, 7), (4, 17, 11), (8, 65, 37), (16, 257, 137)];
        let actual: Vec<(usize, usize, usize)> =
            type_counts(|n: usize| validating_wrappers(n, "oneOf", &json!({"required": ["q"]})));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_grow_alike_whichever_validation_keyword_their_wrappers_have() {
        let count = |validation: Value| -> usize {
            type_count(&validating_wrappers(8, "anyOf", &validation), true)
        };
        let expected: Vec<usize> = vec![count(json!({"required": ["q"]})); 5];
        let actual: Vec<usize> = vec![
            count(json!({"const": {"q": 1}})),
            count(json!({"enum": [{"q": 1}, {"q": 2}]})),
            count(json!({"minimum": 1, "maxLength": 2})),
            count(json!({"items": {"type": "string"}})),
            count(json!({"required": ["q"], "minItems": 1, "pattern": "a"})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_through_wrappers_with_required_and_an_exit_each_stay_polynomial() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 58, 16), (4, 185, 27), (5, 466, 41), (6, 997, 58)];
        let actual: Vec<(usize, usize, usize)> = [3, 4, 5, 6]
            .into_iter()
            .map(|n: usize| {
                let mut root: Value = wrapped_unions(n, |i: usize, j: usize| {
                    vec![json!({"type": "object", "required": [format!("x{i}{j}")]})]
                });
                for i in 0..n {
                    for wrapper in root["$defs"][format!("D{i}")]["anyOf"]
                        .as_array_mut()
                        .expect("branches")
                    {
                        wrapper["required"] = json!(["q"]);
                    }
                }
                (n, type_count(&root, true), type_count(&root, false))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_through_inline_unions_with_an_exit_each_stay_polynomial() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 37, 16), (4, 107, 27), (5, 256, 41), (6, 532, 58)];
        let actual: Vec<(usize, usize, usize)> = [3, 4, 5, 6]
            .into_iter()
            .map(|n: usize| {
                let root: Value = wrapped_unions(n, |i: usize, j: usize| {
                    vec![json!({"type": "object", "required": [format!("x{i}{j}")]})]
                });
                (n, type_count(&root, true), type_count(&root, false))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_whose_one_of_wraps_each_child_generates_types_in_proportion_to_the_children() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 15, 12), (4, 19, 15), (8, 35, 27), (16, 67, 51)];
        let actual: Vec<(usize, usize, usize)> = type_counts(|n: usize| {
            let mut root: Value = base_and_children(n, "oneOf", "Base");
            let children: Vec<Value> = (0..n)
                .map(|i: usize| {
                    json!({"anyOf": [
                        {"$ref": format!("#/$defs/C{i}")},
                        {"$ref": "#/$defs/Leaf"}
                    ]})
                })
                .collect();
            root["$defs"]["Base"]["oneOf"] = Value::Array(children);
            root["$defs"]["Leaf"] = json!({
                "type": "object",
                "properties": {"leaf": {"type": "integer"}},
                "required": ["leaf"]
            });
            root
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_unions_through_a_named_union_stay_quadratic() {
        let expected: Vec<(usize, usize, usize)> =
            vec![(3, 22, 19), (4, 37, 31), (8, 137, 109), (16, 529, 409)];
        let actual: Vec<(usize, usize, usize)> = type_counts(|n: usize| {
            let mut root: Value = wrapped_unions(n, |_, _| vec![json!({"$ref": "#/$defs/Leaf"})]);
            for i in 0..n {
                for branch in 0..n - 1 {
                    let name: String = format!("W{i}_{branch}");
                    let reference: Value = json!({"$ref": format!("#/$defs/{name}")});
                    let union: &mut Value = &mut root["$defs"][format!("D{i}")]["anyOf"][branch];
                    let wrapper: Value = std::mem::replace(union, reference);
                    root["$defs"][name] = wrapper;
                }
            }
            root
        });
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
