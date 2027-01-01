//! What the schema of a member says of the object that holds the member, in drafts 0 to 2: whether
//! the object must have it (`optional`), and whether it asks for others (`requires`). The
//! validator and the code generator both read it here, so they agree.

use super::compiled::{IntMap, Source};
use crate::json_schema::{Dialect, Registry, Scope};
#[cfg(feature = "codegen")]
use crate::json_schema::{JsonSchema, SchemaRef, draft3};
use serde_json::{Map, Value};
use std::cell::RefCell;

/// What a member schema says of its object, itself or through the schemas that speak for it: a
/// `$ref` stands for the schema it names, and a schema inherits from those it `extends`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MemberSummary {
    /// The value of the nearest `optional` on each way, a false one over a true one.
    pub(crate) optional: Option<bool>,
    /// Whether any of the schemas has a `requires`: all of them hold.
    pub(crate) requires: bool,
}

impl MemberSummary {
    /// Takes in what `base`, a schema this one stands for or extends, says. `states` is whether
    /// this one has its own `optional`.
    fn inherit(&mut self, base: MemberSummary, states: bool) {
        if !states {
            self.optional = match (self.optional, base.optional) {
                (Some(own), Some(other)) => Some(own && other),
                (own, other) => own.or(other),
            };
        }
        self.requires |= base.requires;
    }
}

/// A schema met on a walk of [`MemberSummaries::of`].
struct Met {
    key: (usize, Scope),
    summary: MemberSummary,
    /// Whether it has its own `optional`.
    states: bool,
    /// The schemas met that stand for it or extend it, as positions in the walk.
    heirs: Vec<usize>,
}

/// The [`MemberSummary`] of each member schema asked for and of every schema on the way, each
/// worked out once per registry.
#[derive(Default)]
pub(crate) struct MemberSummaries {
    known: RefCell<IntMap<(usize, Scope), MemberSummary>>,
}

impl MemberSummaries {
    /// The summary of `source`, met in the resource `scope`. A circle of schemas adds nothing and
    /// a `$ref` that leads nowhere says nothing.
    pub(super) fn of<'r>(
        &self,
        registry: &'r Registry<'_>,
        source: Source<'r>,
        scope: Scope,
    ) -> MemberSummary {
        let start: (usize, Scope) = (source.key(), source.enter(registry, scope));
        if let Some(summary) = self.known.borrow().get(&start) {
            return *summary;
        }
        let mut known = self.known.borrow_mut();
        let mut met: Vec<Met> = Vec::new();
        let mut positions: IntMap<(usize, Scope), usize> = IntMap::default();
        // Each schema to read, with the position of the one that led to it.
        let mut stack: Vec<(Source<'r>, Scope, Option<usize>)> = vec![(source, scope, None)];
        while let Some((source, scope, heir)) = stack.pop() {
            let scope: Scope = source.enter(registry, scope);
            let dialect: Dialect = registry.dialect(scope);
            if !dialect.before_draft3() {
                continue;
            }
            let key: (usize, Scope) = (source.key(), scope);
            if let Some(summary) = known.get(&key) {
                if let Some(heir) = heir {
                    let states: bool = met[heir].states;
                    met[heir].summary.inherit(*summary, states);
                }
                continue;
            }
            if let Some(&position) = positions.get(&key) {
                met[position].heirs.extend(heir);
                continue;
            }
            let position: usize = met.len();
            positions.insert(key, position);
            let mut summary: MemberSummary = MemberSummary::default();
            if let Some(ref_str) = source.reference() {
                // Nothing counts beside a `$ref`.
                if let Ok(resolved) = registry.resolve(scope, ref_str) {
                    stack.push((
                        Source::from_schema_ref(resolved.schema),
                        resolved.scope,
                        Some(position),
                    ));
                }
            } else {
                summary.optional = source.raw("optional").and_then(Value::as_bool);
                summary.requires = source.raw("requires").is_some();
                let bases: Vec<Source<'r>> = source.bases();
                stack.extend(bases.into_iter().map(|base| (base, scope, Some(position))));
            }
            met.push(Met {
                key,
                summary,
                states: summary.optional.is_some(),
                heirs: heir.into_iter().collect(),
            });
        }
        // Each schema hands what it says to its heirs until nothing changes. A summary changes
        // three times at most, so the work is linear whatever the circles.
        let mut changed: Vec<usize> = (0..met.len()).collect();
        while let Some(position) = changed.pop() {
            let summary: MemberSummary = met[position].summary;
            for index in 0..met[position].heirs.len() {
                let heir: usize = met[position].heirs[index];
                let before: MemberSummary = met[heir].summary;
                let states: bool = met[heir].states;
                met[heir].summary.inherit(summary, states);
                if met[heir].summary != before {
                    changed.push(heir);
                }
            }
        }
        known.extend(met.iter().map(|met| (met.key, met.summary)));
        known.get(&start).copied().unwrap_or_default()
    }

    /// [`MemberSummaries::of`] for a schema as written.
    pub(crate) fn of_raw(
        &self,
        registry: &Registry<'_>,
        member: &Map<String, Value>,
        scope: Scope,
    ) -> MemberSummary {
        self.of(registry, Source::Raw(member), scope)
    }

    /// Whether an object read in `parent` must have the property with the schema `property`, met
    /// in the resource `scope`, because of what other schemas say: one the typed `required` does
    /// not list (see [`draft3::is_required_property`]).
    #[cfg(feature = "codegen")]
    pub(crate) fn requires_property(
        &self,
        registry: &Registry<'_>,
        parent: Dialect,
        property: &JsonSchema,
        scope: Scope,
    ) -> bool {
        if !parent.draft3_forms() {
            return false;
        }
        let source: Source<'_> = Source::from_schema_ref(SchemaRef::Object(property));
        let scope: Scope = source.enter(registry, scope);
        let own: Dialect = registry.dialect(scope);
        own.before_draft3()
            && draft3::is_required_property(own, parent, source.others(own), |keyword| {
                source.raw(keyword)
            })
            .is_none()
            && self.of(registry, source, scope).optional != Some(true)
    }

    /// Whether the schema `member` of a member of an object read in `parent`, met in the resource
    /// `scope`, has a `requires` or stands for a schema that has one.
    #[cfg(feature = "codegen")]
    pub(crate) fn asks_for_others(
        &self,
        registry: &Registry<'_>,
        parent: Dialect,
        member: &JsonSchema,
        scope: Scope,
    ) -> bool {
        parent.draft3_forms()
            && self
                .of(
                    registry,
                    Source::from_schema_ref(SchemaRef::Object(member)),
                    scope,
                )
                .requires
    }
}
