//! Keeps recursive schemas from taking exponential time.
//!
//! When several subschemas of one schema object lead back to the schema (the branches of a
//! recursive `anyOf`, two `allOf` branches that each look at the same member), each evaluates the
//! nested value again, so the evaluations double at every level of the instance. The evaluator
//! therefore remembers the verdict of a (node, instance location) pair and gives it again. Only
//! the nodes [`mark_remembered`] marks at compile time do so, so a schema that cannot repeat
//! itself this way only tests a flag per node.
//!
//! Why a remembered verdict is the one an evaluation would give:
//! - Only evaluations that enter a member or an item are remembered. The in-place loop guard looks
//!   no further up than that step, and annotations stop there, so neither reaches the verdict.
//! - The dynamic scope is part of the key, as the resources that decide where dynamic references
//!   resolve.
//! - The depth guard must still fire where it would have: an entry holds how deep its evaluation
//!   went, and is used only where that still fits below the limit (see [`Verdicts::recall`]).
//! - An evaluation a crash guard cut short is not remembered.

use super::compiled::{CompiledSchema, IntHasher, Keyword, Node, NodeId};
use super::eval::DEPTH_LIMIT;
use crate::json_schema::Scope;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// How many evaluations of marked nodes one validation makes before it remembers any. Real
/// recursive documents are mostly smaller and never repeat an evaluation, so they only count; a
/// validation that repeats itself passes the threshold in microseconds.
pub(crate) const REMEMBER_AFTER: u32 = 1024;

/// The most levels below the deepest node entered in full that a leaf check may still read (see
/// [`Node::leaf_levels`]): those are not in [`Verdict::levels`].
const LEAF_LEVELS: usize = 2;

/// Mixes the high bits, where a multiplicative hash is strongest, into the low ones that pick a
/// bucket: addresses are multiples of a power of two, which leaves the low bits of their product
/// nearly constant.
#[derive(Debug, Default)]
pub(crate) struct AddressHasher(IntHasher);

impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0.finish().rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.write(bytes);
    }

    fn write_u32(&mut self, n: u32) {
        self.0.write_u64(u64::from(n));
    }

    fn write_usize(&mut self, n: usize) {
        self.0.write_usize(n);
    }
}

/// What a verdict is remembered by: the instance's address (the instance is borrowed for the whole
/// validation), the node, and the dynamic scope as its position in [`Verdicts::scopes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    instance: usize,
    node: NodeId,
    scope: u32,
}

/// A remembered verdict.
#[derive(Debug, Clone, Copy)]
struct Verdict {
    valid: bool,
    /// The depth it was found at.
    depth: usize,
    /// How many levels deeper its evaluation entered a node.
    levels: usize,
}

/// The verdicts one validation remembers.
#[derive(Debug, Default)]
pub(crate) struct Verdicts {
    found: HashMap<Key, Verdict, BuildHasherDefault<AddressHasher>>,
    /// Each distinct sequence of anchor-declaring resources met in the dynamic scope, outermost
    /// first: what decides where a dynamic reference resolves.
    scopes: Vec<Vec<Scope>>,
}

impl Verdicts {
    /// The key of `node` at the instance of address `instance`, under the anchor-declaring
    /// resources `scope`.
    pub(crate) fn key(&mut self, node: NodeId, instance: usize, scope: Vec<Scope>) -> Key {
        let position: usize = self
            .scopes
            .iter()
            .position(|known| *known == scope)
            .unwrap_or_else(|| {
                self.scopes.push(scope);
                self.scopes.len() - 1
            });
        Key {
            instance,
            node,
            scope: u32::try_from(position).unwrap_or(u32::MAX),
        }
    }

    /// The verdict remembered for `key` and the levels its evaluation needs, when evaluating it
    /// at `depth` could not reach the depth guard: at no greater depth than it was found at, or
    /// with every level it reads below the limit. Otherwise it is evaluated again, and remembered
    /// at the greater depth; near the limit that happens a few times at most before the guard
    /// fires.
    pub(crate) fn recall(&self, key: Key, depth: usize) -> Option<(bool, usize)> {
        self.found
            .get(&key)
            .filter(|verdict| {
                depth <= verdict.depth || depth + verdict.levels + LEAF_LEVELS <= DEPTH_LIMIT
            })
            .map(|verdict| (verdict.valid, verdict.levels))
    }

    pub(crate) fn remember(&mut self, key: Key, valid: bool, depth: usize, levels: usize) {
        self.found.insert(
            key,
            Verdict {
                valid,
                depth,
                levels,
            },
        );
    }
}

/// A subschema a node applies.
#[derive(Debug, Clone, Copy)]
struct Edge {
    target: NodeId,
    /// Edges of one node in one group never apply to the same value twice: the names of a
    /// `properties` list, `items` and `additionalProperties`, `then` and `else`.
    group: u32,
    /// Whether it applies to a member or an item, not in place.
    child: bool,
}

/// The group of `properties`, `additionalProperties`, `items` and `prefixItems`: a value is an
/// object or an array, and each of its members or items goes to one of their subschemas.
const CHILDREN: u32 = 0;

/// Pushes every subschema `node` applies to `edges`. `propertyNames` is left out: it applies to
/// strings, where no recursion can go further into the instance.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per keyword, so a new applicator cannot be forgotten"
)]
fn push_edges(schema: &CompiledSchema, node: &Node, edges: &mut Vec<Edge>) {
    let mut group: u32 = CHILDREN;
    let mut push = |target: NodeId, group: u32, child: bool| {
        edges.push(Edge {
            target,
            group,
            child,
        });
    };
    for keyword in &node.keywords {
        group += 1;
        match keyword {
            Keyword::Ref { target, .. } => push(*target, group, false),
            Keyword::DynamicRef(reference) => {
                push(reference.fallback, group, false);
                for (name, target) in schema.dynamic_anchors.values().flatten() {
                    if *name == reference.anchor {
                        push(*target, group, false);
                    }
                }
            }
            Keyword::RecursiveRef { fallback, .. } => {
                push(*fallback, group, false);
                for target in schema.recursive_anchors.values() {
                    push(*target, group, false);
                }
            }
            Keyword::Properties(id) | Keyword::ClosedProperties(id) => {
                for (_, target) in schema.property_table(*id).iter() {
                    push(target, CHILDREN, true);
                }
            }
            Keyword::AdditionalProperties { node, .. } => push(*node, CHILDREN, true),
            Keyword::PatternProperties(patterns) => {
                for (_, target) in patterns {
                    group += 1;
                    push(*target, group, true);
                }
            }
            Keyword::Items { node, .. } => push(*node, CHILDREN, true),
            Keyword::PrefixItems(items) => {
                for target in items.prefix.iter().chain(&items.rest) {
                    push(*target, CHILDREN, true);
                }
            }
            Keyword::Contains(contains) => push(contains.node, group, true),
            Keyword::UnevaluatedProperties(node) | Keyword::UnevaluatedItems(node) => {
                push(*node, group, true);
            }
            Keyword::DependentSchemas { dependencies, .. } => {
                for (_, target) in dependencies {
                    group += 1;
                    push(*target, group, false);
                }
            }
            Keyword::AllOf(nodes) => {
                for target in nodes {
                    group += 1;
                    push(*target, group, false);
                }
            }
            Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                for target in &union.nodes {
                    group += 1;
                    push(*target, group, false);
                }
            }
            Keyword::Not(node) => push(*node, group, false),
            Keyword::IfThenElse {
                condition,
                then,
                otherwise,
            } => {
                push(*condition, group, false);
                group += 1;
                for target in then.iter().chain(otherwise) {
                    push(*target, group, false);
                }
            }
            Keyword::PropertyNames(_)
            | Keyword::False
            | Keyword::Type { .. }
            | Keyword::Const(_)
            | Keyword::Enum(_)
            | Keyword::Minimum(_)
            | Keyword::Maximum(_)
            | Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_)
            | Keyword::MinLength(_)
            | Keyword::MaxLength(_)
            | Keyword::Pattern(_)
            | Keyword::Format(_)
            | Keyword::UserFormat(_)
            | Keyword::Content(_)
            | Keyword::MinItems(_)
            | Keyword::MaxItems(_)
            | Keyword::UniqueItems
            | Keyword::Required(_)
            | Keyword::MinProperties(_)
            | Keyword::MaxProperties(_)
            | Keyword::DependentRequired { .. }
            | Keyword::NoAdditionalProperties(_)
            | Keyword::Custom(_) => {}
        }
    }
}

/// The edges of every node, end to end: node `i`'s are `edges[starts[i]..starts[i + 1]]`.
struct Graph {
    edges: Vec<Edge>,
    starts: Vec<usize>,
}

impl Graph {
    fn new(schema: &CompiledSchema) -> Graph {
        let mut edges: Vec<Edge> = Vec::with_capacity(schema.nodes.len());
        let mut starts: Vec<usize> = Vec::with_capacity(schema.nodes.len() + 1);
        for node in &schema.nodes {
            starts.push(edges.len());
            push_edges(schema, node, &mut edges);
        }
        starts.push(edges.len());
        Graph { edges, starts }
    }

    /// Whether some node may lead back to itself: every cycle has an edge to a node numbered no
    /// later than its source.
    fn may_have_cycles(&self) -> bool {
        (0..self.starts.len() - 1)
            .any(|node| self.of(node).iter().any(|edge| edge.target.index() <= node))
    }

    fn of(&self, node: usize) -> &[Edge] {
        &self.edges[self.starts[node]..self.starts[node + 1]]
    }

    /// The strongly connected component of each node (two nodes share one when each leads to the
    /// other): Tarjan's algorithm with an explicit stack.
    fn components(&self) -> Vec<usize> {
        const UNSEEN: usize = usize::MAX;
        let count: usize = self.starts.len() - 1;
        let mut order: Vec<usize> = vec![UNSEEN; count];
        let mut lowest: Vec<usize> = vec![0; count];
        let mut component: Vec<usize> = vec![UNSEEN; count];
        let mut open: Vec<usize> = Vec::new();
        // Each node being visited and its next edge.
        let mut path: Vec<(usize, usize)> = Vec::new();
        let mut visited: usize = 0;
        for root in 0..count {
            if order[root] != UNSEEN {
                continue;
            }
            path.push((root, self.starts[root]));
            while let Some((node, next)) = path.last_mut() {
                let node: usize = *node;
                if order[node] == UNSEEN {
                    order[node] = visited;
                    lowest[node] = visited;
                    visited += 1;
                    open.push(node);
                }
                if *next < self.starts[node + 1] {
                    let target: usize = self.edges[*next].target.index();
                    *next += 1;
                    if order[target] == UNSEEN {
                        path.push((target, self.starts[target]));
                    } else if component[target] == UNSEEN {
                        lowest[node] = lowest[node].min(order[target]);
                    }
                    continue;
                }
                path.pop();
                if let Some((parent, _)) = path.last() {
                    lowest[*parent] = lowest[*parent].min(lowest[node]);
                }
                if lowest[node] == order[node] {
                    while let Some(member) = open.pop() {
                        component[member] = node;
                        if member == node {
                            break;
                        }
                    }
                }
            }
        }
        component
    }
}

/// Marks the nodes that remember their verdicts (see [`Node::remembers`]) and returns whether
/// there is any.
///
/// A location is evaluated a number of times that grows with its depth only when some node of a
/// cycle has two edges that stay in the cycle and can apply to the same value: then there are two
/// ways round for each level. Such a cycle enters a member or an item at every turn that goes
/// deeper, so remembering the nodes entered there bounds the evaluations by nodes times locations.
/// A cycle with one way round (a linked list, a tree's `children`, a nullable reference)
/// evaluates each location once and is left alone.
pub(crate) fn mark_remembered(schema: &mut CompiledSchema) -> bool {
    // Only a reference can close a cycle.
    if !schema.nodes.iter().any(|node| {
        node.keywords.iter().any(|keyword| {
            matches!(
                keyword,
                Keyword::Ref { .. } | Keyword::DynamicRef(_) | Keyword::RecursiveRef { .. }
            )
        })
    }) {
        return false;
    }
    let graph: Graph = Graph::new(schema);
    if !graph.may_have_cycles() {
        return false;
    }
    let component: Vec<usize> = graph.components();
    let count: usize = component.len();
    let mut repeats: Vec<bool> = vec![false; count];
    for node in 0..count {
        let mut inside = graph
            .of(node)
            .iter()
            .filter(|edge| component[edge.target.index()] == component[node]);
        if let Some(first) = inside.next()
            && inside.any(|edge| edge.group != first.group)
        {
            repeats[component[node]] = true;
        }
    }
    let mut any: bool = false;
    for edge in graph.edges.iter().filter(|edge| edge.child) {
        let target: usize = edge.target.index();
        if repeats[component[target]] {
            schema.nodes[target].remembers = true;
            any = true;
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::super::ValidationError;
    use super::super::compiled::{CompiledSchema, Keyword};
    use super::super::eval::{NODES, choice_key};
    use crate::json_schema::{Registry, Schema};
    use serde_json::{Value, json};

    /// Levels no exponential evaluation ever finishes, below the debug depth limit.
    const DEEP: usize = 100;
    /// More full evaluations than any schema here needs at [`DEEP`] levels when each location is
    /// evaluated once, the ones before remembering starts included.
    const LINEAR: usize = 20_000;

    fn compile(schema: &Value) -> CompiledSchema {
        let schema: Schema =
            Schema::new_from_serde_value(schema, &crate::JsonSchemaSettings::default())
                .expect("a valid schema");
        let registry: Registry = Registry::new(&schema).expect("a registry");
        CompiledSchema::new(&registry).expect("compiles")
    }

    /// `levels` copies of the object `base`, each the `child` of the next.
    fn chain(base: &Value, levels: usize) -> Value {
        let mut value: Value = base.clone();
        for _ in 0..levels {
            let mut parent: Value = base.clone();
            parent["child"] = value;
            value = parent;
        }
        value
    }

    /// `schema` with `properties: {"child": {"$ref": "#"}}` added.
    fn with_child(schema: &Value) -> Value {
        let mut schema: Value = schema.clone();
        schema["properties"]["child"] = json!({"$ref": "#"});
        schema
    }

    /// Whether `check` stays within [`LINEAR`] full evaluations.
    fn is_linear(check: impl FnOnce()) -> bool {
        let before: usize = NODES.with(std::cell::Cell::get);
        check();
        NODES.with(std::cell::Cell::get) - before <= LINEAR
    }

    /// Asserts that `schema` finds [`DEEP`] levels of `base` valid in linear work, in the verdict,
    /// collect and limited modes.
    fn assert_linear(schema: &Value, base: &Value) {
        let compiled: CompiledSchema = compile(schema);
        let instance: Value = chain(base, DEEP);
        let expected: [(bool, bool); 3] = [(true, true); 3];
        let mut valid: [bool; 3] = [false; 3];
        let linear: [bool; 3] = [
            is_linear(|| valid[0] = compiled.is_valid(&instance)),
            is_linear(|| valid[1] = compiled.validate(&instance).is_ok()),
            is_linear(|| valid[2] = compiled.iter_errors(&instance).next().is_none()),
        ];
        let actual: [(bool, bool); 3] = std::array::from_fn(|i| (valid[i], linear[i]));
        assert_eq!(expected, actual, "(valid, linear) of {schema}");
    }

    /// `union` of two closed objects that differ in a second member's name.
    fn closed_objects(union: &str) -> Value {
        let branch = |name: &str| {
            let mut branch: Value = with_child(&json!({"additionalProperties": false}));
            branch["properties"][name] = json!({"type": "integer"});
            branch
        };
        json!({union: [branch("and"), branch("or")]})
    }

    /// An `anyOf` whose first branch adds `cheap`, which fails, to the recursive member.
    fn first_branch_fails(cheap: &Value) -> Value {
        json!({"anyOf": [with_child(cheap), with_child(&json!({}))]})
    }

    #[test]
    fn any_of_closed_objects_is_linear() {
        assert_linear(&closed_objects("anyOf"), &json!({"or": 1}));
    }

    #[test]
    fn one_of_closed_objects_is_linear() {
        assert_linear(&closed_objects("oneOf"), &json!({"or": 1}));
    }

    #[test]
    fn unions_failing_on_a_later_member_are_linear() {
        for later in [
            json!({"const": 1}),
            json!({"enum": [1, 3]}),
            json!({"type": "string"}),
        ] {
            assert_linear(
                &first_branch_fails(&json!({"properties": {"later": later}})),
                &json!({"later": 2}),
            );
        }
    }

    #[test]
    fn unions_failing_on_another_keyword_are_linear() {
        for cheap in [
            json!({"minProperties": 5}),
            json!({"maxProperties": 0}),
            json!({"dependentRequired": {"later": ["missing"]}}),
            json!({"propertyNames": {"maxLength": 1}}),
            json!({"not": {"required": ["later"]}}),
            json!({"unevaluatedProperties": false}),
        ] {
            assert_linear(&first_branch_fails(&cheap), &json!({"later": 2}));
        }
    }

    #[test]
    fn one_of_with_several_passing_branches_is_linear() {
        // The innermost object passes only the second branch; every other passes only the first.
        let schema: Value = json!({"oneOf": [
            {"properties": {"child": {"$ref": "#"}}, "required": ["child"]},
            {"properties": {"child": {"not": {"$ref": "#"}}}}
        ]});
        assert_linear(&schema, &json!({}));
    }

    #[test]
    fn all_of_and_not_are_linear() {
        let branch: Value = with_child(&json!({}));
        let negated: Value = json!({"not": {"properties": {"child": {"not": {"$ref": "#"}}}, "required": ["child"]}});
        assert_linear(&json!({"allOf": [branch, branch]}), &json!({}));
        assert_linear(
            &json!({"anyOf": [negated, with_child(&json!({}))]}),
            &json!({}),
        );
    }

    #[test]
    fn all_of_unions_is_linear() {
        let union: Value = first_branch_fails(&json!({"minProperties": 5}));
        assert_linear(&json!({"allOf": [union, union]}), &json!({"later": 2}));
    }

    #[test]
    fn if_then_else_is_linear() {
        let schema: Value = json!({
            "if": with_child(&json!({"required": ["missing"]})),
            "then": with_child(&json!({})),
            "else": with_child(&json!({}))
        });
        let holds: Value = json!({
            "if": with_child(&json!({})),
            "then": with_child(&json!({}))
        });
        assert_linear(&schema, &json!({}));
        assert_linear(&holds, &json!({}));
    }

    #[test]
    fn dependent_schemas_is_linear() {
        let branch: Value = with_child(&json!({}));
        assert_linear(
            &json!({"dependentSchemas": {"child": branch, "later": branch}}),
            &json!({"later": 2}),
        );
    }

    #[test]
    fn pattern_properties_beside_properties_is_linear() {
        assert_linear(
            &with_child(&json!({"patternProperties": {"^c": {"$ref": "#"}}})),
            &json!({}),
        );
    }

    #[test]
    fn dynamic_references_are_linear() {
        for (dialect, anchor, value, reference, target) in [
            (
                "https://json-schema.org/draft/2020-12/schema",
                "$dynamicAnchor",
                json!("node"),
                "$dynamicRef",
                "#node",
            ),
            (
                "https://json-schema.org/draft/2019-09/schema",
                "$recursiveAnchor",
                json!(true),
                "$recursiveRef",
                "#",
            ),
        ] {
            let schema: Value = json!({
                "$schema": dialect,
                "$id": "https://example.com/tree",
                anchor: value,
                "anyOf": [
                    {"properties": {"child": {reference: target}, "later": {"const": 1}}},
                    {"properties": {"child": {reference: target}, "later": {"const": 2}}}
                ]
            });
            assert_linear(&schema, &json!({"later": 2}));
        }
    }

    #[test]
    fn arrays_are_linear() {
        let compiled: CompiledSchema = compile(&json!({"anyOf": [
            {"prefixItems": [{"$ref": "#"}, {"const": 1}]},
            {"prefixItems": [{"$ref": "#"}, {"const": 2}]}
        ]}));
        let instance: Value = (0..DEEP).fold(json!([]), |inner, _| json!([inner, 2]));
        let expected: (bool, bool) = (true, true);
        let mut valid: bool = false;
        let linear: bool = is_linear(|| valid = compiled.validate(&instance).is_ok());
        let actual: (bool, bool) = (valid, linear);
        assert_eq!(expected, actual);
    }

    #[test]
    fn verdict_of_a_deep_invalid_instance_is_linear() {
        let compiled: CompiledSchema = compile(&closed_objects("anyOf"));
        let mut instance: Value = json!({"neither": 1});
        for _ in 0..DEEP {
            instance = json!({"or": 1, "child": instance});
        }
        let expected: (bool, bool) = (false, true);
        let mut valid: bool = true;
        let linear: bool = is_linear(|| valid = compiled.is_valid(&instance));
        let actual: (bool, bool) = (valid, linear);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_cycle_through_a_member_compiled_before_its_parent_is_found() {
        // `#/$defs/A/properties/child` is reached by reference first, so the cycle's only step
        // back to an earlier node is a `properties` one.
        let compiled: CompiledSchema = compile(&json!({
            "$ref": "#/$defs/A/properties/child",
            "$defs": {"A": {"properties": {"child": {"allOf": [
                {"$ref": "#/$defs/A"},
                {"$ref": "#/$defs/A"}
            ]}}}}
        }));
        assert!(compiled.remembers);
    }

    #[test]
    fn schemas_with_one_way_round_remember_nothing() {
        for schema in [
            json!({"properties": {"next": {"$ref": "#"}}}),
            json!({"properties": {"next": {"anyOf": [{"type": "null"}, {"$ref": "#"}]}}}),
            json!({"properties": {"left": {"$ref": "#"}, "right": {"$ref": "#"}}}),
            json!({"items": {"$ref": "#"}, "additionalProperties": {"$ref": "#"}}),
            json!({"properties": {"a": {"anyOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/A"}]}},
                "$defs": {"A": {"properties": {"b": {"type": "object"}}}}}),
        ] {
            assert!(!compile(&schema).remembers, "{schema}");
        }
    }

    /// Everything the evaluator says about `instance`, with the first error and the errors up to
    /// a few limits.
    fn results(compiled: &mut CompiledSchema, instance: &Value) -> Vec<Vec<ValidationError>> {
        let mut results: Vec<Vec<ValidationError>> = vec![
            compiled.validate(instance).err().unwrap_or_default(),
            compiled.iter_errors(instance).take(1).collect(),
        ];
        assert_eq!(results[0].is_empty(), compiled.is_valid(instance));
        for limit in [1, 2, 5] {
            compiled.max_errors = std::num::NonZeroUsize::new(limit);
            results.push(compiled.validate(instance).err().unwrap_or_default());
        }
        compiled.max_errors = None;
        results
    }

    /// Asserts that `compiled` says the same about `instance` when it remembers nothing, and
    /// that remembering saved some evaluations.
    fn assert_same_without_remembering(compiled: CompiledSchema, instance: &Value) {
        assert!(same_without_remembering(compiled, instance) > 0);
    }

    /// Asserts that `compiled` says the same about `instance` when it remembers nothing, and
    /// gives how many evaluations remembering saved.
    fn same_without_remembering(mut compiled: CompiledSchema, instance: &Value) -> usize {
        let count = || NODES.with(std::cell::Cell::get);
        let start: usize = count();
        let actual: Vec<Vec<ValidationError>> = results(&mut compiled, instance);
        let remembering: usize = count() - start;
        for node in &mut compiled.nodes {
            node.remembers = false;
        }
        compiled.remembers = false;
        let expected: Vec<Vec<ValidationError>> = results(&mut compiled, instance);
        assert_eq!(expected, actual);
        count() - start - 2 * remembering
    }

    #[test]
    fn depth_guard_fires_at_the_same_limits() {
        // The branch that evaluates `child` second needs more levels, then fewer: a verdict found
        // where it fits must not be used where it does not, nor a failure of the guard where it
        // does. The closed object undoes the guard its unknown member makes irrelevant.
        let deeper = |branch: Value| json!({"allOf": [{"allOf": [branch]}]});
        let unions: [Value; 2] = [
            json!({"anyOf": [
                with_child(&json!({"properties": {"later": {"const": 1}}})),
                deeper(with_child(&json!({})))
            ]}),
            json!({"anyOf": [
                deeper(with_child(&json!({
                    "properties": {"and": true},
                    "additionalProperties": false
                }))),
                with_child(&json!({}))
            ]}),
        ];
        let instance: Value = chain(&json!({"later": 2}), 11);
        for schema in unions {
            let saved: usize = (20..70)
                .map(|max_depth| {
                    let mut compiled: CompiledSchema = compile(&schema);
                    compiled.max_depth = max_depth;
                    same_without_remembering(compiled, &instance)
                })
                .sum();
            assert!(saved > 0);
        }
    }

    #[test]
    fn failures_after_remembering_starts_give_the_same_errors() {
        // The valid chain takes the evaluation past the threshold before the invalid one.
        let bad: Value = json!({"or": 1, "child": {"or": 1.5, "child": {"or": 0.5}}});
        for union in ["anyOf", "oneOf"] {
            let schema: Value = json!({
                "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {union: [
                    {"properties": {"child": {"$ref": "#/$defs/A"}, "or": {"minimum": 5}}},
                    {"properties": {"child": {"$ref": "#/$defs/A"}, "or": {"type": "integer"}}}
                ]}}
            });
            let instance: Value = json!({"a": chain(&json!({"or": 1}), 11), "b": bad});
            assert_same_without_remembering(compile(&schema), &instance);
        }
    }

    #[test]
    fn a_verdict_is_not_shared_between_dynamic_scopes() {
        // Both references evaluate the same items by the same nodes; only `strict` limits them.
        let entry = |name: &str, extra: Value| {
            json!({
                "$id": format!("https://example.com/{name}"),
                "$dynamicAnchor": "node",
                "$ref": "tree",
                "properties": extra
            })
        };
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "allOf": [{"$ref": "loose"}, {"$ref": "strict"}],
            "$defs": {
                "tree": {
                    "$id": "https://example.com/tree",
                    "$dynamicAnchor": "node",
                    "allOf": [
                        {"properties": {"children": {"$ref": "#/$defs/list"}}},
                        {"properties": {"children": {"$ref": "#/$defs/list"}}}
                    ],
                    "$defs": {"list": {"items": {"properties": {
                        "node": {"$dynamicRef": "#node"}
                    }}}}
                },
                "loose": entry("loose", json!({})),
                "strict": entry("strict", json!({"value": {"type": "integer"}}))
            }
        }));
        let mut children: Vec<Value> = vec![json!({"node": {"value": 1}}); 1500];
        children.push(json!({"node": {"value": "text"}}));
        assert_same_without_remembering(compiled, &json!({"children": children}));
    }

    #[test]
    fn a_remembered_member_still_counts_as_evaluated() {
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                with_child(&json!({"properties": {"or": {"const": 2}}})),
                with_child(&json!({"properties": {"or": true}}))
            ],
            "unevaluatedProperties": false
        }));
        assert_same_without_remembering(compiled, &chain(&json!({"or": 1}), 11));
    }

    #[test]
    fn an_in_place_verdict_is_not_taken_for_an_item_verdict() {
        // `item` refuses what it accepts itself. In place the loop guard cuts the inner reference,
        // so that evaluation passes where the item's own fails, and only the latter counts.
        let compiled: CompiledSchema = compile(&json!({
            "allOf": [{"$ref": "#/$defs/list"}, {"$ref": "#/$defs/list"}],
            "$defs": {"list": {"items": {
                "not": {"$ref": "#/$defs/list/items"},
                "properties": {"child": {"allOf": [
                    {"$ref": "#/$defs/list/items"},
                    {"$ref": "#/$defs/list/items"}
                ]}}
            }}}
        }));
        let instance: Value = Value::Array(vec![json!({}); 1500]);
        assert!(compiled.remembers);
        same_without_remembering(compiled, &instance);
    }

    #[test]
    fn a_remembered_value_keeps_its_union_choice() {
        let compiled: CompiledSchema = compile(&closed_objects("anyOf"));
        let instance: Value = chain(&json!({"or": 1}), DEEP);
        let Some(Keyword::AnyOf(union)) = compiled.node(compiled.root).keywords.first() else {
            panic!("the root is a union");
        };
        let (_, choices) = compiled.validate_recording_at(&[compiled.root], &instance);
        let mut value: Option<&Value> = Some(&instance);
        let expected: Vec<Option<u32>> = vec![Some(1); DEEP + 1];
        let mut actual: Vec<Option<u32>> = Vec::new();
        while let Some(at) = value {
            actual.push(choices.get(choice_key(at, union)));
            value = at.get("child");
        }
        assert_eq!(expected, actual);
    }
}
