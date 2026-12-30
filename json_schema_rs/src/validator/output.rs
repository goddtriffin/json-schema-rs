//! The standard output formats of JSON Schema 2020-12 (core §12): `flag`, `basic`, `detailed`
//! and `verbose`, and the annotations of a valid instance.
//!
//! The errors of `basic` and `detailed` are rendered from the error list: every error already
//! carries what an output unit needs (its keyword locations and instance location). `basic`
//! lists every error and, after each `anyOf` / `oneOf` failure, its causes. `detailed` nests the
//! errors by where the schema applied a subschema: each applicator a path goes through
//! (`properties/<name>`, `items`, `allOf/<i>`, `$ref`, ...) is a node at its keyword location and
//! the instance location it applied to, a node with a single child is replaced by that child
//! (§12.4.3), and the causes of an `anyOf` / `oneOf` failure nest under its own unit. Rendering
//! is iterative, so no depth of errors or causes can overflow the stack.
//!
//! Annotations and `verbose` come from the evaluator's trace (see
//! [`CompiledSchema::trace_annotations`] and [`CompiledSchema::trace_verbose`]),
//! which records every subschema evaluated, with its errors and annotations, as a tree in
//! evaluation order. An annotation is kept when its subschema and every subschema above it
//! passed (2020-12 core §7.7.1.2); `verbose` renders the whole tree.

use super::compiled::CompiledSchema;
use super::error::{ValidationError, ValidationErrorKind, ValidationErrorParts, ValidationResult};
use super::eval::{Locator, TraceKind, TraceRecord, TraceUnit, UnitLocations};
use super::instance::Instance;
use crate::diagnostics::{Diagnostic, HasDiagnostic};
use crate::json_pointer::{self, JsonPointer};
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;

/// Which output format to render (2020-12 core §12.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputFormat {
    /// The verdict alone: `{"valid": false}`.
    Flag,
    /// A flat list of output units, one per error, or one per annotation of a valid instance
    /// (§12.4.2).
    Basic,
    /// Output units nested by the schema's structure, condensed (§12.4.3).
    Detailed,
    /// Every subschema evaluated, passing or failing, with its errors and annotations: the
    /// uncondensed hierarchy (§12.4.4).
    Verbose,
}

/// A validation result in one of the standard output formats. Serializes to the JSON the
/// specification shows.
///
/// # Example
///
/// ```
/// use json_schema_rs::{CompiledSchema, Output, OutputFormat, Registry, Schema};
/// use serde_json::json;
///
/// let schema: Schema = serde_json::from_value(json!({"minimum": 3})).unwrap();
/// let registry: Registry<'_> = Registry::new(&schema).unwrap();
/// let compiled: CompiledSchema = CompiledSchema::new(&registry).unwrap();
/// let output: Output = compiled.evaluate(&json!(2), OutputFormat::Basic);
/// assert_eq!(
///     json!({"valid": false, "errors": [{
///         "valid": false,
///         "keywordLocation": "/minimum",
///         "instanceLocation": "",
///         "error": "value 2 is below minimum 3",
///         "code": "JSRS04010",
///         "name": "minimum"
///     }]}),
///     serde_json::to_value(&output).unwrap()
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Output {
    /// `flag` (§12.4.1).
    Flag(FlagOutput),
    /// `basic` (§12.4.2).
    Basic(BasicOutput),
    /// `detailed` (§12.4.3): the root output unit.
    Detailed(OutputUnit),
    /// `verbose` (§12.4.4): the root output unit.
    Verbose(OutputUnit),
}

/// The `flag` output: the verdict alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlagOutput {
    /// Whether the instance is valid.
    pub valid: bool,
}

/// The `basic` output: the verdict and a flat list of output units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasicOutput {
    /// Whether the instance is valid.
    pub valid: bool,
    /// One unit per error, in the order of the error list; the causes of an `anyOf` / `oneOf`
    /// failure follow its own unit. Empty (and not serialized) when the instance is valid.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<OutputUnit>,
    /// One unit per annotation of a valid instance, in evaluation order. Empty (and not
    /// serialized) when the instance is invalid or the schema was compiled without annotations
    /// (see [`CompiledSchemaBuilder::annotations`](crate::CompiledSchemaBuilder::annotations)).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<OutputUnit>,
}

/// One output unit (2020-12 core §12.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputUnit {
    /// Whether this part of the evaluation passed (`false` for every error, `true` for every
    /// annotation).
    pub valid: bool,
    /// The keyword's location through the schema as evaluated, a JSON Pointer (§12.3.1).
    pub keyword_location: String,
    /// The keyword's absolute location, when known (§12.3.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absolute_keyword_location: Option<String>,
    /// The instance location, a JSON Pointer (§12.3.3).
    pub instance_location: String,
    /// The error message, for a unit that is an error (a branch unit has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The error's diagnostic code (`JSRS04015`), beside [`error`](Self::error); see
    /// [`crate::diagnostics`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    /// The error's diagnostic name (`min-length`), beside [`error`](Self::error).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'static str>,
    /// The annotation's value, for a unit that is an annotation (§12.3.4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotation: Option<Value>,
    /// Nested units of a failing unit (`detailed` and `verbose`; §12.3.5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<OutputUnit>,
    /// Nested units of a passing unit (`detailed` and `verbose`; §12.3.5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<OutputUnit>,
}

/// An annotation a valid instance collected: the value of an annotation keyword (`title`,
/// `default`, `readOnly`, an unknown keyword, ...) of a subschema that passed at
/// `instance_location`, from [`CompiledSchema::annotations`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    /// The keyword.
    pub keyword: String,
    /// The keyword's location through the schema as evaluated.
    pub keyword_location: JsonPointer,
    /// The keyword's absolute location, when a reference was followed to reach it.
    pub absolute_keyword_location: Option<String>,
    /// The instance location the annotation applies to.
    pub instance_location: JsonPointer,
    /// The annotation's value: the keyword's value.
    pub value: Value,
}

impl Output {
    /// Whether the instance is valid.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        match self {
            Output::Flag(FlagOutput { valid }) | Output::Basic(BasicOutput { valid, .. }) => *valid,
            Output::Detailed(unit) | Output::Verbose(unit) => unit.valid,
        }
    }
}

impl CompiledSchema {
    /// Validates `instance` and renders the result in `format` (2020-12 core §12). `flag`
    /// stops at the first failure, like [`CompiledSchema::is_valid`]; `basic` and `detailed`
    /// collect every error, like [`CompiledSchema::validate`] without
    /// [`CompiledSchemaBuilder::max_errors`](crate::CompiledSchemaBuilder::max_errors), and for
    /// a valid instance list its annotations when the schema keeps them (see
    /// [`CompiledSchemaBuilder::annotations`](crate::CompiledSchemaBuilder::annotations));
    /// `verbose` evaluates every subschema and reports each one. No format is cut short by
    /// `max_errors`. Past
    /// [`CompiledSchemaBuilder::error_limit`](crate::CompiledSchemaBuilder::error_limit) every
    /// format but `flag` ends its top-level list with a unit that says it is incomplete; for a
    /// valid instance only `verbose` does (in `annotations`), as it alone reports errors of one.
    #[must_use]
    pub fn evaluate<I: Instance>(&self, instance: &I, format: OutputFormat) -> Output {
        match format {
            OutputFormat::Flag => Output::Flag(FlagOutput {
                valid: self.is_valid(instance),
            }),
            OutputFormat::Basic => match self.errors_and_trace(instance) {
                (Err(errors), _) => Output::Basic(BasicOutput {
                    valid: false,
                    errors: basic(errors),
                    annotations: Vec::new(),
                }),
                (Ok(()), trace) => Output::Basic(BasicOutput {
                    valid: true,
                    errors: Vec::new(),
                    annotations: trace.map_or_else(Vec::new, |trace| {
                        let locator: Locator<'_> = Locator::new(self, &trace);
                        kept_annotations(&trace)
                            .into_iter()
                            .map(|unit| annotation_unit(&locator, unit))
                            .collect()
                    }),
                }),
            },
            OutputFormat::Detailed => match self.errors_and_trace(instance) {
                (Err(errors), _) => Output::Detailed(detailed(errors)),
                (Ok(()), trace) => Output::Detailed(trace.map_or_else(
                    || OutputUnit {
                        valid: true,
                        ..branch_unit()
                    },
                    |trace| detailed_annotations(&Locator::new(self, &trace)),
                )),
            },
            OutputFormat::Verbose => {
                let (_, trace, depth_exceeded): (bool, TraceRecord, Option<ValidationError>) =
                    self.trace_verbose(instance);
                // Cut short, the trace says nothing reliable: the guard's error alone.
                if let Some(error) = depth_exceeded {
                    return Output::Verbose(detailed(vec![error]));
                }
                // A failing subschema's annotations are dropped (§7.7.1.2): every subschema
                // and error is reported, annotations only where they are kept.
                let kept: Vec<bool> = kept(&trace);
                let mut root: OutputUnit = tree(
                    &Locator::new(self, &trace),
                    |i| kept[i] || !matches!(trace.units[i].kind, TraceKind::Annotation(_)),
                    false,
                );
                if trace.full {
                    let nested: &mut Vec<OutputUnit> = if root.valid {
                        &mut root.annotations
                    } else {
                        &mut root.errors
                    };
                    nested.push(error_unit(&self.error_limit_reached()));
                }
                Output::Verbose(root)
            }
        }
    }

    /// The annotations `instance` collects (2020-12 core §7.7), in evaluation order: the
    /// annotation keywords of every subschema that passed and that only passing subschemas led
    /// to. Empty unless the schema was compiled with
    /// [`CompiledSchemaBuilder::annotations`](crate::CompiledSchemaBuilder::annotations).
    ///
    /// # Errors
    ///
    /// Returns the errors of the instance when it is invalid (those of
    /// [`CompiledSchema::validate`], cut short by
    /// [`CompiledSchemaBuilder::error_limit`](crate::CompiledSchemaBuilder::error_limit) but not by
    /// [`CompiledSchemaBuilder::max_errors`](crate::CompiledSchemaBuilder::max_errors)): an
    /// invalid instance has no annotations.
    pub fn annotations<I: Instance>(
        &self,
        instance: &I,
    ) -> Result<Vec<Annotation>, Vec<ValidationError>> {
        if self.annotations.is_empty() {
            return self.validate_unlimited(instance).map(|()| Vec::new());
        }
        // The guard fired in the trace: the annotations are unknown, so its error is the result.
        let (result, trace): (ValidationResult, TraceRecord) = self.trace_annotations(instance)?;
        result?;
        let locator: Locator<'_> = Locator::new(self, &trace);
        Ok(kept_annotations(&trace)
            .into_iter()
            .filter_map(|unit| annotation(&locator, unit))
            .collect())
    }

    /// Every error of `instance` (those of [`CompiledSchema::validate`] without `max_errors`)
    /// and, when the schema keeps annotations, the trace of the same evaluation: one pass
    /// unless the trace's depth guard fires. Without annotations the trace would hold nothing
    /// to report, so the collect mode runs instead.
    fn errors_and_trace<I: Instance>(
        &self,
        instance: &I,
    ) -> (ValidationResult, Option<TraceRecord>) {
        if self.annotations.is_empty() {
            return (self.validate_unlimited(instance), None);
        }
        match self.trace_annotations(instance) {
            Ok((result, trace)) => (result, Some(trace)),
            // Error recovery, not a re-check: the trace runs every branch to the end, so its
            // depth guard can fire where the collect mode's verdict stops first. The trace then
            // says nothing, and the collect mode gives the verdict and errors, with no
            // annotations.
            Err(_) => (self.validate_unlimited(instance), None),
        }
    }
}

/// Which units of `trace` are kept: a subschema that passed, annotates, and sits under kept
/// subschemas only; an annotation under a kept subschema. Parents come before their children,
/// so one pass in order decides every unit.
fn kept(trace: &TraceRecord) -> Vec<bool> {
    let mut kept: Vec<bool> = Vec::with_capacity(trace.units.len());
    for unit in &trace.units {
        let parent: bool = unit.parent.is_none_or(|parent| kept[parent]);
        let keep: bool = parent
            && match &unit.kind {
                TraceKind::Subschema {
                    valid, annotates, ..
                } => *valid && *annotates,
                TraceKind::Annotation(_) => true,
                TraceKind::Error(_) | TraceKind::Pass(_) => false,
            };
        kept.push(keep);
    }
    kept
}

/// The indexes of the kept annotation units of `trace`, in evaluation order.
fn kept_annotations(trace: &TraceRecord) -> Vec<usize> {
    let kept: Vec<bool> = kept(trace);
    trace
        .units
        .iter()
        .enumerate()
        .filter(|(i, unit)| kept[*i] && matches!(unit.kind, TraceKind::Annotation(_)))
        .map(|(i, _)| i)
        .collect()
}

/// The annotation of unit `unit` of `trace`, when it is an annotation unit.
fn annotation(locator: &Locator<'_>, unit: usize) -> Option<Annotation> {
    let TraceKind::Annotation(source) = &locator.trace.units[unit].kind else {
        return None;
    };
    let (keyword, value): (&str, &Value) = locator.annotation(source);
    let UnitLocations {
        instance_location,
        keyword_location,
        absolute_keyword_location,
    } = locator.locations(unit);
    Some(Annotation {
        keyword: keyword.to_string(),
        keyword_location,
        absolute_keyword_location,
        instance_location,
        value: value.clone(),
    })
}

/// A unit at `locations`.
fn located(valid: bool, locations: &UnitLocations) -> OutputUnit {
    OutputUnit {
        valid,
        keyword_location: locations.keyword_location.to_string(),
        absolute_keyword_location: locations.absolute_keyword_location.clone(),
        instance_location: locations.instance_location.to_string(),
        error: None,
        code: None,
        name: None,
        annotation: None,
        errors: Vec::new(),
        annotations: Vec::new(),
    }
}

/// The output unit of unit `unit` of `trace`, without its children.
fn annotation_unit(locator: &Locator<'_>, unit: usize) -> OutputUnit {
    match &locator.trace.units[unit].kind {
        TraceKind::Subschema { valid, .. } => located(*valid, &locator.locations(unit)),
        TraceKind::Error(error) => error_unit(error),
        TraceKind::Pass(_) => located(true, &locator.locations(unit)),
        TraceKind::Annotation(source) => OutputUnit {
            annotation: Some(locator.annotation(source).1.clone()),
            ..located(true, &locator.locations(unit))
        },
    }
}

/// The `detailed` output of a valid instance: the kept annotations, nested under the
/// subschemas that led to them, each subschema with a single child replaced by it.
fn detailed_annotations(locator: &Locator<'_>) -> OutputUnit {
    let trace: &TraceRecord = locator.trace;
    let mut needed: Vec<bool> = vec![false; trace.units.len()];
    for index in kept_annotations(trace) {
        let mut cursor: Option<usize> = Some(index);
        while let Some(i) = cursor {
            if needed[i] {
                break;
            }
            needed[i] = true;
            cursor = trace.units[i].parent;
        }
    }
    if let Some(root) = needed.first_mut() {
        *root = true;
    }
    tree(locator, |i| needed[i], true)
}

/// The units of `trace` that `include` accepts, nested as evaluated; with `condense`, every
/// subschema but the root that has a single child is replaced by it. Built from the last unit
/// to the first (children always follow their parent), without recursion.
fn tree(locator: &Locator<'_>, include: impl Fn(usize) -> bool, condense: bool) -> OutputUnit {
    let units: &[TraceUnit] = &locator.trace.units;
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); units.len()];
    for (index, unit) in units.iter().enumerate() {
        if let Some(parent) = unit.parent
            && include(index)
        {
            children[parent].push(index);
        }
    }
    let mut built: Vec<Option<OutputUnit>> = Vec::with_capacity(units.len());
    built.resize_with(units.len(), || None);
    for index in (0..units.len()).rev() {
        if !include(index) {
            continue;
        }
        let mut unit: OutputUnit = annotation_unit(locator, index);
        let nested: Vec<OutputUnit> = std::mem::take(&mut children[index])
            .into_iter()
            .filter_map(|child| built[child].take())
            .collect();
        let subschema: bool = matches!(units[index].kind, TraceKind::Subschema { .. });
        if condense && index != 0 && subschema && nested.len() == 1 {
            built[index] = nested.into_iter().next();
            continue;
        }
        if unit.valid {
            unit.annotations = nested;
        } else {
            unit.errors = nested;
        }
        built[index] = Some(unit);
    }
    built
        .into_iter()
        .next()
        .flatten()
        .unwrap_or_else(|| OutputUnit {
            valid: true,
            ..branch_unit()
        })
}

/// The unit of one error, without its causes.
fn error_unit(error: &ValidationError) -> OutputUnit {
    let diagnostic: &Diagnostic = error.diagnostic();
    OutputUnit {
        error: Some(error.kind().to_string()),
        code: Some(diagnostic.code),
        name: Some(diagnostic.name),
        ..located(false, error.locations())
    }
}

/// The unit of one error, its locations moved into it, and the error's causes.
fn into_error_unit(error: ValidationError) -> (OutputUnit, Vec<ValidationError>) {
    let ValidationErrorParts {
        instance_location,
        keyword_location,
        absolute_keyword_location,
        kind,
    } = error.into_parts();
    let diagnostic: &Diagnostic = kind.diagnostic(|| Cow::Borrowed(&keyword_location));
    let unit: OutputUnit = OutputUnit {
        valid: false,
        keyword_location: keyword_location.into(),
        absolute_keyword_location,
        instance_location: instance_location.into(),
        error: Some(kind.to_string()),
        code: Some(diagnostic.code),
        name: Some(diagnostic.name),
        annotation: None,
        errors: Vec::new(),
        annotations: Vec::new(),
    };
    let causes: Vec<ValidationError> = match kind {
        ValidationErrorKind::NoSubschemaMatched { causes, .. } => causes,
        _ => Vec::new(),
    };
    (unit, causes)
}

/// Every error, each followed by its causes (depth first, in order).
fn basic(errors: Vec<ValidationError>) -> Vec<OutputUnit> {
    let mut units: Vec<OutputUnit> = Vec::with_capacity(errors.len());
    let mut stack: Vec<ValidationError> = errors;
    stack.reverse();
    while let Some(error) = stack.pop() {
        let (unit, causes): (OutputUnit, Vec<ValidationError>) = into_error_unit(error);
        units.push(unit);
        stack.extend(causes.into_iter().rev());
    }
    units
}

/// What one keyword does to the path, for nesting `detailed` output.
enum Applies {
    /// Applies a subschema to the same instance location (`$ref`, `not`); `named`: the
    /// keyword is followed by a name or an index (`allOf/<i>`, `dependentSchemas/<name>`).
    InPlace { named: bool },
    /// Applies a subschema to a member or an item, the instance's next segment; `named`: the
    /// keyword is followed by the property name, the pattern or the index (`properties/<name>`).
    Child { named: bool },
    /// An assertion: no subschema.
    Nothing,
}

/// What the keyword `keyword`, followed by `next` in a keyword location, applies.
fn applies(keyword: &str, next: Option<&str>) -> Applies {
    match keyword {
        "$ref" | "$dynamicRef" | "$recursiveRef" | "not" | "if" | "then" | "else" => {
            Applies::InPlace { named: false }
        }
        "allOf" | "anyOf" | "oneOf" | "dependentSchemas" | "dependencies" => {
            Applies::InPlace { named: true }
        }
        "properties" | "patternProperties" | "prefixItems" => Applies::Child { named: true },
        // `items` with an index is the tuple form of drafts before 2020-12: a keyword never
        // follows a subschema location as a number.
        "items" => Applies::Child {
            named: next.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        },
        "additionalProperties"
        | "unevaluatedProperties"
        | "additionalItems"
        | "unevaluatedItems"
        | "contains"
        | "propertyNames" => Applies::Child { named: false },
        _ => Applies::Nothing,
    }
}

/// The subschemas an error's path enters before its own keyword: for each, how many segments
/// of the keyword location and of the instance location lead to it.
fn subschemas(error: &ValidationError) -> Vec<(usize, usize)> {
    let keyword: Vec<&str> = error.keyword_location().segments().collect();
    let instance_len: usize = error.instance_location().len();
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i: usize = 0;
    let mut instance: usize = 0;
    while i < keyword.len() {
        let (step, consumed): (usize, usize) =
            match applies(keyword[i], keyword.get(i + 1).copied()) {
                Applies::InPlace { named } => (1 + usize::from(named), 0),
                Applies::Child { named } => (1 + usize::from(named), 1),
                Applies::Nothing => break,
            };
        i += step;
        instance = (instance + consumed).min(instance_len);
        // A path that ends at the subschema (a `false` schema, or the applicator's own failure)
        // is the error itself, not a node above it.
        if i >= keyword.len() {
            break;
        }
        out.push((i, instance));
    }
    out
}

/// The absolute location of the subschema `keyword_len` segments into `error`'s keyword
/// location: known when the error's absolute location is and no reference lies between that
/// subschema and the error's keyword.
fn branch_absolute(error: &ValidationError, keyword_len: usize) -> Option<String> {
    let absolute: &str = error.absolute_keyword_location()?;
    let segments: Vec<&str> = error.keyword_location().segments().collect();
    let last_ref: usize = segments
        .iter()
        .rposition(|s| matches!(*s, "$ref" | "$dynamicRef" | "$recursiveRef"))?;
    if keyword_len <= last_ref {
        return None;
    }
    // The absolute location is the target's URI followed by the segments after the reference.
    let mut tail: String = String::new();
    json_pointer::push_uri_fragment(segments[last_ref + 1..].iter().copied(), &mut tail);
    let base: &str = absolute.strip_suffix(tail.as_str())?;
    let mut uri: String = base.to_string();
    json_pointer::push_uri_fragment(
        segments[last_ref + 1..keyword_len].iter().copied(),
        &mut uri,
    );
    Some(uri)
}

/// A node of the `detailed` tree while it is built: a unit and its children's indexes.
struct TreeNode {
    unit: OutputUnit,
    children: Vec<usize>,
}

/// The `detailed` tree of `errors` under a root unit.
fn detailed(errors: Vec<ValidationError>) -> OutputUnit {
    let mut nodes: Vec<TreeNode> = vec![TreeNode {
        unit: branch_unit(),
        children: Vec::new(),
    }];
    // Each branch node by its parent and its keyword and instance locations, so finding it costs
    // the same however many siblings it has.
    let mut branches: HashMap<(usize, String, String), usize> = HashMap::new();
    // (parent node, error, how many of its subschemas the parent already stands for)
    let mut pending: Vec<(usize, ValidationError, usize)> = errors
        .into_iter()
        .rev()
        .map(|error| (0, error, 0))
        .collect();
    while let Some((parent, error, skip)) = pending.pop() {
        let mut current: usize = parent;
        let subschemas: Vec<(usize, usize)> = subschemas(&error);
        // Causes nest under the failure's own unit; the subschemas above it are already there.
        let depth: usize = subschemas.len();
        for (keyword_len, instance_len) in subschemas.into_iter().skip(skip) {
            let keyword_location: String = error.keyword_location().prefix(keyword_len).to_string();
            let instance_location: String =
                error.instance_location().prefix(instance_len).to_string();
            let key: (usize, String, String) = (current, keyword_location, instance_location);
            current = if let Some(child) = branches.get(&key) {
                *child
            } else {
                nodes.push(TreeNode {
                    unit: OutputUnit {
                        valid: false,
                        keyword_location: key.1.clone(),
                        absolute_keyword_location: branch_absolute(&error, keyword_len),
                        instance_location: key.2.clone(),
                        error: None,
                        code: None,
                        name: None,
                        annotation: None,
                        errors: Vec::new(),
                        annotations: Vec::new(),
                    },
                    children: Vec::new(),
                });
                let child: usize = nodes.len() - 1;
                nodes[current].children.push(child);
                branches.insert(key, child);
                child
            };
        }
        let (unit, causes): (OutputUnit, Vec<ValidationError>) = into_error_unit(error);
        nodes.push(TreeNode {
            unit,
            children: Vec::new(),
        });
        let leaf: usize = nodes.len() - 1;
        nodes[current].children.push(leaf);
        pending.extend(causes.into_iter().rev().map(|cause| (leaf, cause, depth)));
    }
    assemble(nodes)
}

/// Turns the arena into nested units, children first, replacing every branch node that has a
/// single child by that child.
fn assemble(nodes: Vec<TreeNode>) -> OutputUnit {
    // Children always come after their parent in the arena, so building from the last node to
    // the first finishes every child before its parent.
    let mut built: Vec<Option<OutputUnit>> = Vec::with_capacity(nodes.len());
    built.resize_with(nodes.len(), || None);
    let mut nodes: Vec<TreeNode> = nodes;
    for index in (0..nodes.len()).rev() {
        let children: Vec<usize> = std::mem::take(&mut nodes[index].children);
        let mut units: Vec<OutputUnit> = children
            .into_iter()
            .filter_map(|child| built[child].take())
            .collect();
        let mut unit: OutputUnit = std::mem::replace(&mut nodes[index].unit, branch_unit());
        let is_branch: bool = unit.error.is_none();
        if index != 0 && is_branch && units.len() == 1 {
            built[index] = units.pop();
            continue;
        }
        unit.errors = units;
        built[index] = Some(unit);
    }
    built
        .into_iter()
        .next()
        .flatten()
        .unwrap_or_else(branch_unit)
}

/// A failing unit at the roots of the schema and the instance, without a message.
fn branch_unit() -> OutputUnit {
    OutputUnit {
        valid: false,
        keyword_location: String::new(),
        absolute_keyword_location: None,
        instance_location: String::new(),
        error: None,
        code: None,
        name: None,
        annotation: None,
        errors: Vec::new(),
        annotations: Vec::new(),
    }
}

#[cfg(test)]
mod tests_one_pass;

#[cfg(test)]
mod tests {
    use super::Annotation;
    use super::{Output, OutputFormat};
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{Registry, Schema};
    use crate::validator::{
        CompiledSchema, ValidationError, ValidationErrorKind, ValidationResult,
    };
    use serde_json::{Value, json};

    fn compile(schema: &Value) -> CompiledSchema {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        CompiledSchema::new(&registry).expect("test schema compiles")
    }

    fn compile_annotating(schema: &Value) -> CompiledSchema {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        CompiledSchema::builder()
            .annotations(true)
            .build(&registry)
            .expect("test schema compiles")
    }

    fn render_annotating(schema: &Value, instance: &Value, format: OutputFormat) -> Value {
        let output: Output = compile_annotating(schema).evaluate(instance, format);
        serde_json::to_value(&output).expect("output serializes")
    }

    fn render(schema: &Value, instance: &Value, format: OutputFormat) -> Value {
        let output: Output = compile(schema).evaluate(instance, format);
        serde_json::to_value(&output).expect("output serializes")
    }

    fn ptr(pointer: &str) -> JsonPointer {
        JsonPointer::try_from(pointer).expect("valid JSON Pointer")
    }

    /// The schema of the specification's output examples (2020-12 core §12.4).
    fn polygon() -> Value {
        json!({
            "$id": "https://example.com/polygon",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "point": {
                    "type": "object",
                    "properties": {
                        "x": {"type": "number"},
                        "y": {"type": "number"}
                    },
                    "additionalProperties": false,
                    "required": ["x", "y"]
                }
            },
            "type": "array",
            "items": {"$ref": "#/$defs/point"},
            "minItems": 3
        })
    }

    /// The instance of the specification's output examples.
    fn polygon_instance() -> Value {
        json!([{"x": 2.5, "y": 1.3}, {"x": 1, "z": 6.7}])
    }

    #[test]
    fn flag_reports_invalid() {
        let expected: Value = json!({"valid": false});
        let actual: Value = render(&polygon(), &polygon_instance(), OutputFormat::Flag);
        assert_eq!(expected, actual);
    }

    #[test]
    fn flag_reports_valid() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render(&json!({"minItems": 1}), &json!([1]), OutputFormat::Flag);
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_lists_every_error_of_the_specification_example() {
        let expected: Value = json!({
            "valid": false,
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/minItems",
                    "instanceLocation": "",
                    "error": "array has 2 item(s), minimum is 3",
                    "code": "JSRS04004",
                    "name": "min-items"
                },
                {
                    "valid": false,
                    "keywordLocation": "/items/$ref/required",
                    "absoluteKeywordLocation": "https://example.com/polygon#/$defs/point/required",
                    "instanceLocation": "/1",
                    "error": "missing required property \"y\"",
                    "code": "JSRS04006",
                    "name": "required"
                },
                {
                    "valid": false,
                    "keywordLocation": "/items/$ref/additionalProperties",
                    "absoluteKeywordLocation":
                        "https://example.com/polygon#/$defs/point/additionalProperties",
                    "instanceLocation": "/1/z",
                    "error": "additional property \"z\" not allowed",
                    "code": "JSRS04007",
                    "name": "additional-properties"
                }
            ]
        });
        let actual: Value = render(&polygon(), &polygon_instance(), OutputFormat::Basic);
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_reports_valid_without_errors() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render(&json!({"minItems": 1}), &json!([1]), OutputFormat::Basic);
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_nests_the_specification_example_by_schema_structure() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/minItems",
                    "instanceLocation": "",
                    "error": "array has 2 item(s), minimum is 3",
                    "code": "JSRS04004",
                    "name": "min-items"
                },
                {
                    "valid": false,
                    "keywordLocation": "/items/$ref",
                    "absoluteKeywordLocation": "https://example.com/polygon#/$defs/point",
                    "instanceLocation": "/1",
                    "errors": [
                        {
                            "valid": false,
                            "keywordLocation": "/items/$ref/required",
                            "absoluteKeywordLocation":
                                "https://example.com/polygon#/$defs/point/required",
                            "instanceLocation": "/1",
                            "error": "missing required property \"y\"",
                            "code": "JSRS04006",
                            "name": "required"
                        },
                        {
                            "valid": false,
                            "keywordLocation": "/items/$ref/additionalProperties",
                            "absoluteKeywordLocation":
                                "https://example.com/polygon#/$defs/point/additionalProperties",
                            "instanceLocation": "/1/z",
                            "error": "additional property \"z\" not allowed",
                            "code": "JSRS04007",
                            "name": "additional-properties"
                        }
                    ]
                }
            ]
        });
        let actual: Value = render(&polygon(), &polygon_instance(), OutputFormat::Detailed);
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_reports_valid_root_unit() {
        let expected: Value = json!({"valid": true, "keywordLocation": "", "instanceLocation": ""});
        let actual: Value = render(&json!({"minItems": 1}), &json!([1]), OutputFormat::Detailed);
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_keeps_root_around_single_error() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/properties/a/minimum",
                "instanceLocation": "/a",
                "error": "value 1 is below minimum 2",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({"properties": {"a": {"minimum": 2}}}),
            &json!({"a": 1}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_groups_errors_of_one_member() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/properties/a",
                "instanceLocation": "/a",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/properties/a/minimum",
                        "instanceLocation": "/a",
                        "error": "value 1 is below minimum 2",
                        "code": "JSRS04010",
                        "name": "minimum"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/properties/a/multipleOf",
                        "instanceLocation": "/a",
                        "error": "value 1 is not a multiple of 3",
                        "code": "JSRS04014",
                        "name": "multiple-of"
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({"properties": {"a": {"minimum": 2, "multipleOf": 3}}}),
            &json!({"a": 1}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the expected output is one serialized text"
    )]
    fn detailed_groups_many_siblings_each_under_its_own_branch() {
        // The serialized text, so a change of order or of field order shows too.
        let expected: &str = r#"{
  "valid": false,
  "keywordLocation": "",
  "instanceLocation": "",
  "errors": [
    {
      "valid": false,
      "keywordLocation": "/minItems",
      "instanceLocation": "",
      "error": "array has 3 item(s), minimum is 4",
      "code": "JSRS04004",
      "name": "min-items"
    },
    {
      "valid": false,
      "keywordLocation": "/items",
      "instanceLocation": "/0",
      "errors": [
        {
          "valid": false,
          "keywordLocation": "/items/minProperties",
          "instanceLocation": "/0",
          "error": "object has 1 propert(ies), minimum is 2",
          "code": "JSRS04022",
          "name": "min-properties"
        },
        {
          "valid": false,
          "keywordLocation": "/items/properties/a",
          "instanceLocation": "/0/a",
          "errors": [
            {
              "valid": false,
              "keywordLocation": "/items/properties/a/minimum",
              "instanceLocation": "/0/a",
              "error": "value 3 is below minimum 5",
              "code": "JSRS04010",
              "name": "minimum"
            },
            {
              "valid": false,
              "keywordLocation": "/items/properties/a/multipleOf",
              "instanceLocation": "/0/a",
              "error": "value 3 is not a multiple of 2",
              "code": "JSRS04014",
              "name": "multiple-of"
            }
          ]
        }
      ]
    },
    {
      "valid": false,
      "keywordLocation": "/items",
      "instanceLocation": "/1",
      "errors": [
        {
          "valid": false,
          "keywordLocation": "/items/minProperties",
          "instanceLocation": "/1",
          "error": "object has 1 propert(ies), minimum is 2",
          "code": "JSRS04022",
          "name": "min-properties"
        },
        {
          "valid": false,
          "keywordLocation": "/items/properties/a",
          "instanceLocation": "/1/a",
          "errors": [
            {
              "valid": false,
              "keywordLocation": "/items/properties/a/minimum",
              "instanceLocation": "/1/a",
              "error": "value 3 is below minimum 5",
              "code": "JSRS04010",
              "name": "minimum"
            },
            {
              "valid": false,
              "keywordLocation": "/items/properties/a/multipleOf",
              "instanceLocation": "/1/a",
              "error": "value 3 is not a multiple of 2",
              "code": "JSRS04014",
              "name": "multiple-of"
            }
          ]
        }
      ]
    },
    {
      "valid": false,
      "keywordLocation": "/items/minProperties",
      "instanceLocation": "/2",
      "error": "object has 1 propert(ies), minimum is 2",
      "code": "JSRS04022",
      "name": "min-properties"
    }
  ]
}"#;
        let output: Output = compile(&json!({
            "items": {
                "properties": {"a": {"minimum": 5, "multipleOf": 2}},
                "minProperties": 2
            },
            "minItems": 4
        }))
        .evaluate(
            &json!([{"a": 3}, {"a": 3}, {"a": 6}]),
            OutputFormat::Detailed,
        );
        let actual: String = serde_json::to_string_pretty(&output).expect("output serializes");
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_nests_causes_under_their_combinator() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/anyOf",
                "instanceLocation": "",
                "error": "instance does not match any of the 2 subschema(s)",
                "code": "JSRS04030",
                "name": "any-of",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/anyOf/0/type",
                        "instanceLocation": "",
                        "error": "expected string, got number",
                        "code": "JSRS04001",
                        "name": "type"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/anyOf/1/minimum",
                        "instanceLocation": "",
                        "error": "value 1 is below minimum 5",
                        "code": "JSRS04010",
                        "name": "minimum"
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({"anyOf": [{"type": "string"}, {"minimum": 5}]}),
            &json!(1),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_lists_causes_after_their_combinator() {
        let expected: Value = json!({
            "valid": false,
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/oneOf",
                    "instanceLocation": "",
                    "error": "instance does not match any of the 2 subschema(s)",
                    "code": "JSRS04031",
                    "name": "one-of"
                },
                {
                    "valid": false,
                    "keywordLocation": "/oneOf/0/type",
                    "instanceLocation": "",
                    "error": "expected string, got number",
                    "code": "JSRS04001",
                    "name": "type"
                },
                {
                    "valid": false,
                    "keywordLocation": "/oneOf/1/minimum",
                    "instanceLocation": "",
                    "error": "value 1 is below minimum 5",
                    "code": "JSRS04010",
                    "name": "minimum"
                }
            ]
        });
        let actual: Value = render(
            &json!({"oneOf": [{"type": "string"}, {"minimum": 5}]}),
            &json!(1),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_branch_inside_a_cause_nests_under_it() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/anyOf",
                "instanceLocation": "",
                "error": "instance does not match any of the 2 subschema(s)",
                "code": "JSRS04030",
                "name": "any-of",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/anyOf/0/type",
                        "instanceLocation": "",
                        "error": "expected string, got object",
                        "code": "JSRS04001",
                        "name": "type"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/anyOf/1/properties/a",
                        "instanceLocation": "/a",
                        "errors": [
                            {
                                "valid": false,
                                "keywordLocation": "/anyOf/1/properties/a/minimum",
                                "instanceLocation": "/a",
                                "error": "value 1 is below minimum 2",
                                "code": "JSRS04010",
                                "name": "minimum"
                            },
                            {
                                "valid": false,
                                "keywordLocation": "/anyOf/1/properties/a/maximum",
                                "instanceLocation": "/a",
                                "error": "value 1 is above maximum 0",
                                "code": "JSRS04011",
                                "name": "maximum"
                            }
                        ]
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({"anyOf": [{"type": "string"}, {"properties": {"a": {"minimum": 2, "maximum": 0}}}]}),
            &json!({"a": 1}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_tuple_items_consume_the_index() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/items/1",
                "instanceLocation": "/1",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/items/1/minimum",
                        "instanceLocation": "/1",
                        "error": "value 1 is below minimum 2",
                        "code": "JSRS04010",
                        "name": "minimum"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/items/1/maximum",
                        "instanceLocation": "/1",
                        "error": "value 1 is above maximum 0",
                        "code": "JSRS04011",
                        "name": "maximum"
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "items": [true, {"minimum": 2, "maximum": 0}]
            }),
            &json!([0, 1]),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    /// A schema with annotations in a property, behind a reference, in a passing and a
    /// failing `anyOf` branch, and under `not`.
    fn annotated() -> Value {
        json!({
            "$id": "https://example.com/annotated",
            "title": "Root",
            "properties": {
                "a": {"title": "A", "x-widget": "slider", "minimum": 0},
                "b": {"$ref": "#/$defs/b"}
            },
            "$defs": {"b": {"description": "B"}},
            "anyOf": [{"title": "Yes"}, {"title": "No", "type": "string"}],
            "not": {"title": "Hidden", "type": "string"}
        })
    }

    #[test]
    fn basic_lists_the_annotations_of_a_valid_instance() {
        let expected: Value = json!({
            "valid": true,
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/title",
                    "instanceLocation": "",
                    "annotation": "Root"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/a/title",
                    "instanceLocation": "/a",
                    "annotation": "A"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/a/x-widget",
                    "instanceLocation": "/a",
                    "annotation": "slider"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/b/$ref/description",
                    "absoluteKeywordLocation": "https://example.com/annotated#/$defs/b/description",
                    "instanceLocation": "/b",
                    "annotation": "B"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties",
                    "instanceLocation": "",
                    "annotation": ["a", "b"]
                },
                {
                    "valid": true,
                    "keywordLocation": "/anyOf/0/title",
                    "instanceLocation": "",
                    "annotation": "Yes"
                }
            ]
        });
        let actual: Value = render_annotating(
            &annotated(),
            &json!({"a": 2, "b": true}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_lists_no_annotations_without_the_setting() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render(
            &annotated(),
            &json!({"a": 2, "b": true}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_lists_only_errors_of_an_invalid_instance() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/properties/a/minimum",
                "instanceLocation": "/a",
                "error": "value -1 is below minimum 0",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render_annotating(&annotated(), &json!({"a": -1}), OutputFormat::Basic);
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_nests_the_annotations_of_a_valid_instance() {
        let expected: Value = json!({
            "valid": true,
            "keywordLocation": "",
            "instanceLocation": "",
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/title",
                    "instanceLocation": "",
                    "annotation": "Root"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/a",
                    "instanceLocation": "/a",
                    "annotations": [
                        {
                            "valid": true,
                            "keywordLocation": "/properties/a/title",
                            "instanceLocation": "/a",
                            "annotation": "A"
                        },
                        {
                            "valid": true,
                            "keywordLocation": "/properties/a/x-widget",
                            "instanceLocation": "/a",
                            "annotation": "slider"
                        }
                    ]
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/b/$ref/description",
                    "absoluteKeywordLocation": "https://example.com/annotated#/$defs/b/description",
                    "instanceLocation": "/b",
                    "annotation": "B"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties",
                    "instanceLocation": "",
                    "annotation": ["a", "b"]
                },
                {
                    "valid": true,
                    "keywordLocation": "/anyOf/0/title",
                    "instanceLocation": "",
                    "annotation": "Yes"
                }
            ]
        });
        let actual: Value = render_annotating(
            &annotated(),
            &json!({"a": 2, "b": true}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_without_the_setting_reports_the_valid_root_alone() {
        let expected: Value = json!({"valid": true, "keywordLocation": "", "instanceLocation": ""});
        let actual: Value = render(
            &annotated(),
            &json!({"a": 2, "b": true}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_reports_every_subschema_and_drops_failed_annotations() {
        let expected: Value = json!({
            "valid": true,
            "keywordLocation": "",
            "instanceLocation": "",
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/title",
                    "instanceLocation": "",
                    "annotation": "Root"
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/a",
                    "instanceLocation": "/a",
                    "annotations": [
                        {
                            "valid": true,
                            "keywordLocation": "/properties/a/title",
                            "instanceLocation": "/a",
                            "annotation": "A"
                        },
                        {
                            "valid": true,
                            "keywordLocation": "/properties/a/x-widget",
                            "instanceLocation": "/a",
                            "annotation": "slider"
                        },
                        {
                            "valid": true,
                            "keywordLocation": "/properties/a/minimum",
                            "instanceLocation": "/a"
                        }
                    ]
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/b",
                    "instanceLocation": "/b",
                    "annotations": [{
                        "valid": true,
                        "keywordLocation": "/properties/b/$ref",
                        "absoluteKeywordLocation": "https://example.com/annotated#/$defs/b",
                        "instanceLocation": "/b",
                        "annotations": [{
                            "valid": true,
                            "keywordLocation": "/properties/b/$ref/description",
                            "absoluteKeywordLocation":
                                "https://example.com/annotated#/$defs/b/description",
                            "instanceLocation": "/b",
                            "annotation": "B"
                        }]
                    }]
                },
                note("/properties", "", &json!(["a", "b"])),
                {
                    "valid": true,
                    "keywordLocation": "/anyOf/0",
                    "instanceLocation": "",
                    "annotations": [{
                        "valid": true,
                        "keywordLocation": "/anyOf/0/title",
                        "instanceLocation": "",
                        "annotation": "Yes"
                    }]
                },
                {
                    "valid": false,
                    "keywordLocation": "/anyOf/1",
                    "instanceLocation": "",
                    "errors": [{
                        "valid": false,
                        "keywordLocation": "/anyOf/1/type",
                        "instanceLocation": "",
                        "error": "expected string, got object",
                        "code": "JSRS04001",
                        "name": "type"
                    }]
                },
                {
                    "valid": false,
                    "keywordLocation": "/not",
                    "instanceLocation": "",
                    "errors": [{
                        "valid": false,
                        "keywordLocation": "/not/type",
                        "instanceLocation": "",
                        "error": "expected string, got object",
                        "code": "JSRS04001",
                        "name": "type"
                    }]
                }
            ]
        });
        let actual: Value = render_annotating(
            &annotated(),
            &json!({"a": 2, "b": true}),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_reports_the_failing_path_of_an_invalid_instance() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/properties/a",
                    "instanceLocation": "/a",
                    "errors": [{
                        "valid": false,
                        "keywordLocation": "/properties/a/minimum",
                        "instanceLocation": "/a",
                        "error": "value 1 is below minimum 3",
                        "code": "JSRS04010",
                        "name": "minimum"
                    }]
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/b",
                    "instanceLocation": "/b"
                }
            ]
        });
        let actual: Value = render(
            &json!({"title": "T", "properties": {"a": {"minimum": 3}, "b": {}}}),
            &json!({"a": 1, "b": 2}),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_past_the_depth_limit_reports_the_guard_error() {
        let schema: Schema = serde_json::from_value(json!({"items": {"items": {"items": {}}}}))
            .expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        let compiled: CompiledSchema = CompiledSchema::builder()
            .max_depth(Some(2))
            .build(&registry)
            .expect("test schema compiles");
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/items/items",
                "instanceLocation": "/0/0",
                "error": "evaluation nested deeper than 2 levels",
                "code": "JSRS04032",
                "name": "instance-depth-limit"
            }]
        });
        let actual: Value =
            serde_json::to_value(compiled.evaluate(&json!([[[1]]]), OutputFormat::Verbose))
                .expect("output serializes");
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_lists_every_kept_annotation() {
        let expected: Vec<Annotation> = vec![
            Annotation {
                keyword: "title".to_string(),
                keyword_location: ptr("/title"),
                absolute_keyword_location: None,
                instance_location: ptr(""),
                value: json!("Root"),
            },
            Annotation {
                keyword: "title".to_string(),
                keyword_location: ptr("/properties/a/title"),
                absolute_keyword_location: None,
                instance_location: ptr("/a"),
                value: json!("A"),
            },
            Annotation {
                keyword: "x-widget".to_string(),
                keyword_location: ptr("/properties/a/x-widget"),
                absolute_keyword_location: None,
                instance_location: ptr("/a"),
                value: json!("slider"),
            },
            Annotation {
                keyword: "description".to_string(),
                keyword_location: ptr("/properties/b/$ref/description"),
                absolute_keyword_location: Some(
                    "https://example.com/annotated#/$defs/b/description".to_string(),
                ),
                instance_location: ptr("/b"),
                value: json!("B"),
            },
            Annotation {
                keyword: "properties".to_string(),
                keyword_location: ptr("/properties"),
                absolute_keyword_location: None,
                instance_location: ptr(""),
                value: json!(["a", "b"]),
            },
            Annotation {
                keyword: "title".to_string(),
                keyword_location: ptr("/anyOf/0/title"),
                absolute_keyword_location: None,
                instance_location: ptr(""),
                value: json!("Yes"),
            },
        ];
        let actual: Vec<Annotation> = compile_annotating(&annotated())
            .annotations(&json!({"a": 2, "b": true}))
            .expect("instance is valid");
        assert_eq!(expected, actual);
    }

    /// In 2020-12 `$recursiveRef` and `$recursiveAnchor` are unknown keywords, so they annotate
    /// like any other.
    #[test]
    fn recursive_keywords_annotate_in_2020_12() {
        let expected: Vec<Annotation> = vec![
            Annotation {
                keyword: "$recursiveAnchor".to_string(),
                keyword_location: ptr("/properties/x/$recursiveAnchor"),
                absolute_keyword_location: None,
                instance_location: ptr("/x"),
                value: json!("node"),
            },
            Annotation {
                keyword: "$recursiveRef".to_string(),
                keyword_location: ptr("/properties/x/$recursiveRef"),
                absolute_keyword_location: None,
                instance_location: ptr("/x"),
                value: json!("#/$defs/A"),
            },
            Annotation {
                keyword: "properties".to_string(),
                keyword_location: ptr("/properties"),
                absolute_keyword_location: None,
                instance_location: ptr(""),
                value: json!(["x"]),
            },
        ];
        let actual: Vec<Annotation> = compile_annotating(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"A": {"type": "string"}},
            "properties": {"x": {"$recursiveAnchor": "node", "$recursiveRef": "#/$defs/A"}}
        }))
        .annotations(&json!({"x": 1}))
        .expect("instance is valid");
        assert_eq!(expected, actual);
    }

    /// In 2019-09 `$recursiveRef` and `$recursiveAnchor` are keywords, never annotations.
    #[test]
    fn recursive_keywords_do_not_annotate_in_2019_09() {
        let expected: Vec<Annotation> = vec![Annotation {
            keyword: "properties".to_string(),
            keyword_location: ptr("/properties"),
            absolute_keyword_location: None,
            instance_location: ptr(""),
            value: json!(["x"]),
        }];
        let actual: Vec<Annotation> = compile_annotating(&json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {"A": {"type": "string"}},
            "properties": {"x": {"$recursiveAnchor": true, "$recursiveRef": "#/$defs/A"}}
        }))
        .annotations(&json!({"x": "a"}))
        .expect("instance is valid");
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_of_an_invalid_instance_are_its_errors() {
        let expected: Result<Vec<Annotation>, Vec<ValidationError>> =
            Err(vec![ValidationError::new(
                ValidationErrorKind::BelowMinimum {
                    minimum: json!(0).as_number().cloned().expect("a number"),
                    actual: json!(-1).as_number().cloned().expect("a number"),
                },
                ptr("/a"),
                ptr("/properties/a/minimum"),
            )]);
        let actual: Result<Vec<Annotation>, Vec<ValidationError>> =
            compile_annotating(&annotated()).annotations(&json!({"a": -1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_without_the_setting_are_empty() {
        let expected: Result<Vec<Annotation>, Vec<ValidationError>> = Ok(Vec::new());
        let actual: Result<Vec<Annotation>, Vec<ValidationError>> =
            compile(&annotated()).annotations(&json!({"a": 2, "b": true}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_only_annotate_strings_with_content_keywords() {
        let expected: Vec<Annotation> = Vec::new();
        let actual: Vec<Annotation> =
            compile_annotating(&json!({"contentMediaType": "application/json"}))
                .annotations(&json!(42))
                .expect("instance is valid");
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_is_valid_reads_the_verdict() {
        let expected: (bool, bool) = (true, false);
        let compiled: CompiledSchema = compile(&json!({"minimum": 1}));
        let actual: (bool, bool) = (
            compiled
                .evaluate(&json!(1), OutputFormat::Detailed)
                .is_valid(),
            compiled
                .evaluate(&json!(0), OutputFormat::Detailed)
                .is_valid(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn absolute_location_is_percent_encoded() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref/properties/a b/minimum",
                "absoluteKeywordLocation": "https://example.com/s#/$defs/d%25/properties/a%20b/minimum",
                "instanceLocation": "/a b",
                "error": "value 1 is below minimum 2",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/s",
                "$ref": "#/$defs/d%25",
                "$defs": {"d%": {"properties": {"a b": {"minimum": 2}}}}
            }),
            &json!({"a b": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_absolute_location_is_percent_encoded_and_pointers_stay_raw() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref/properties/ü b/minimum",
                "absoluteKeywordLocation": "https://example.com/s#/$defs/%C3%A9/properties/%C3%BC%20b/minimum",
                "instanceLocation": "/ü b",
                "error": "value 1 is below minimum 2",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/s",
                "$ref": "#/$defs/%C3%A9",
                "$defs": {"é": {"properties": {"ü b": {"minimum": 2}}}}
            }),
            &json!({"ü b": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_non_ascii_absolute_location_is_percent_encoded() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/properties/日/$ref/minimum",
                "absoluteKeywordLocation": "https://example.com/s#/definitions/%C3%A9/minimum",
                "instanceLocation": "/日",
                "error": "value 1 is below minimum 2",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/s",
                "properties": {"日": {"$ref": "#/definitions/é"}},
                "definitions": {"é": {"minimum": 2}}
            }),
            &json!({"日": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_non_ascii_absolute_locations_are_percent_encoded() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref/properties/ü",
                "absoluteKeywordLocation": "https://example.com/s#/$defs/%C3%A9/properties/%C3%BC",
                "instanceLocation": "/ü",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/$ref/properties/ü/minimum",
                        "absoluteKeywordLocation": "https://example.com/s#/$defs/%C3%A9/properties/%C3%BC/minimum",
                        "instanceLocation": "/ü",
                        "error": "value 1 is below minimum 2",
                        "code": "JSRS04010",
                        "name": "minimum"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/$ref/properties/ü/maximum",
                        "absoluteKeywordLocation": "https://example.com/s#/$defs/%C3%A9/properties/%C3%BC/maximum",
                        "instanceLocation": "/ü",
                        "error": "value 1 is above maximum 0",
                        "code": "JSRS04011",
                        "name": "maximum"
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/s",
                "$ref": "#/$defs/é",
                "$defs": {"é": {"properties": {"ü": {"minimum": 2, "maximum": 0}}}}
            }),
            &json!({"ü": 1}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_absolute_location_resolves_back_to_its_schema() {
        let schema: Value = json!({
            "$id": "https://example.com/s",
            "$ref": "#/$defs/é",
            "$defs": {"é": {"properties": {"ü b": {"minimum": 2}}}}
        });
        let output: Value = render(&schema, &json!({"ü b": 1}), OutputFormat::Basic);
        let absolute: &str = output
            .pointer("/errors/0/absoluteKeywordLocation")
            .and_then(Value::as_str)
            .expect("absolute location");
        let subschema: &str = absolute.strip_suffix("/minimum").expect("keyword last");
        let referring: Value = json!({
            "$id": "https://example.com/t",
            "$defs": {"s": schema},
            "properties": {"x": {"$ref": subschema}}
        });
        let expected: Vec<bool> = vec![false, true];
        let compiled: CompiledSchema = compile(&referring);
        let actual: Vec<bool> = vec![
            compiled.is_valid(&json!({"x": 1})),
            compiled.is_valid(&json!({"x": 2})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn percent_encoded_non_ascii_id_gives_a_strict_absolute_location() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref/minimum",
                "absoluteKeywordLocation": "https://example.com/%C3%A9#/$defs/%C3%A9/minimum",
                "instanceLocation": "",
                "error": "value 1 is below minimum 5",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/%C3%A9",
                "$ref": "#/$defs/%C3%A9",
                "$defs": {"é": {"minimum": 5}}
            }),
            &json!(1),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn raw_non_ascii_id_gives_the_same_strict_absolute_location() {
        let expected: Value = json!({
            "valid": false,
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref/minimum",
                "absoluteKeywordLocation": "https://example.com/%C3%A9#/$defs/%C3%A9/minimum",
                "instanceLocation": "",
                "error": "value 1 is below minimum 5",
                "code": "JSRS04010",
                "name": "minimum"
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/é",
                "$ref": "#/$defs/é",
                "$defs": {"é": {"minimum": 5}}
            }),
            &json!(1),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_absolute_locations_in_a_nested_non_ascii_id_are_strict() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/properties/a/$ref/properties/x",
                "absoluteKeywordLocation": "https://example.com/%C3%BC.json#/properties/x",
                "instanceLocation": "/a/x",
                "errors": [
                    {
                        "valid": false,
                        "keywordLocation": "/properties/a/$ref/properties/x/minimum",
                        "absoluteKeywordLocation": "https://example.com/%C3%BC.json#/properties/x/minimum",
                        "instanceLocation": "/a/x",
                        "error": "value 1 is below minimum 2",
                        "code": "JSRS04010",
                        "name": "minimum"
                    },
                    {
                        "valid": false,
                        "keywordLocation": "/properties/a/$ref/properties/x/maximum",
                        "absoluteKeywordLocation": "https://example.com/%C3%BC.json#/properties/x/maximum",
                        "instanceLocation": "/a/x",
                        "error": "value 1 is above maximum 0",
                        "code": "JSRS04011",
                        "name": "maximum"
                    }
                ]
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://example.com/root.json",
                "properties": {"a": {"$ref": "ü.json"}},
                "$defs": {"B": {"$id": "ü.json", "properties": {"x": {"minimum": 2, "maximum": 0}}}}
            }),
            &json!({"a": {"x": 1}}),
            OutputFormat::Detailed,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_absolute_locations_under_a_non_ascii_host_and_query_are_strict() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [{
                "valid": false,
                "keywordLocation": "/$ref",
                "absoluteKeywordLocation": "https://ex%C3%A4mple.com/s?%C3%A9#/$defs/d",
                "instanceLocation": "",
                "errors": [{
                    "valid": false,
                    "keywordLocation": "/$ref/minimum",
                    "absoluteKeywordLocation": "https://ex%C3%A4mple.com/s?%C3%A9#/$defs/d/minimum",
                    "instanceLocation": "",
                    "error": "value 1 is below minimum 2",
                    "code": "JSRS04010",
                    "name": "minimum"
                }]
            }]
        });
        let actual: Value = render(
            &json!({
                "$id": "https://exämple.com/s?é",
                "$ref": "#/$defs/d",
                "$defs": {"d": {"minimum": 2}}
            }),
            &json!(1),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotation_absolute_location_under_a_non_ascii_id_is_strict() {
        let expected: Value = json!({
            "valid": true,
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/properties/b/$ref/description",
                    "absoluteKeywordLocation": "https://example.com/%C3%A9#/$defs/b/description",
                    "instanceLocation": "/b",
                    "annotation": "B"
                },
                note("/properties", "", &json!(["b"]))
            ]
        });
        let actual: Value = render_annotating(
            &json!({
                "$id": "https://example.com/é",
                "properties": {"b": {"$ref": "#/$defs/b"}},
                "$defs": {"b": {"description": "B"}}
            }),
            &json!({"b": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_draft_writes_a_non_ascii_id_as_a_strict_absolute_location() {
        let absolute = |schema_uri: &str, id_keyword: &str| -> Option<String> {
            let output: Value = render(
                &json!({
                    "$schema": schema_uri,
                    id_keyword: "https://example.com/é/s.json",
                    "properties": {"a": {"$ref": "#/definitions/ü"}},
                    "definitions": {"ü": {"minimum": 2}}
                }),
                &json!({"a": 1}),
                OutputFormat::Basic,
            );
            output
                .pointer("/errors/0/absoluteKeywordLocation")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let uri: Option<String> =
            Some("https://example.com/%C3%A9/s.json#/definitions/%C3%BC/minimum".to_string());
        let expected: Vec<Option<String>> = vec![uri; 5];
        let actual: Vec<Option<String>> = vec![
            absolute("http://json-schema.org/draft-04/schema#", "id"),
            absolute("http://json-schema.org/draft-06/schema#", "$id"),
            absolute("http://json-schema.org/draft-07/schema#", "$id"),
            absolute("https://json-schema.org/draft/2019-09/schema", "$id"),
            absolute("https://json-schema.org/draft/2020-12/schema", "$id"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_absolute_location_under_a_non_ascii_id_resolves_back_to_its_schema() {
        let schema: Value = json!({
            "$id": "https://example.com/é/s.json",
            "$ref": "#/$defs/ü",
            "$defs": {"ü": {"minimum": 2}}
        });
        let output: Value = render(&schema, &json!(1), OutputFormat::Basic);
        let absolute: &str = output
            .pointer("/errors/0/absoluteKeywordLocation")
            .and_then(Value::as_str)
            .expect("absolute location");
        let subschema: &str = absolute.strip_suffix("/minimum").expect("keyword last");
        let referring: Value = json!({
            "$id": "https://example.com/t",
            "$defs": {"s": schema},
            "properties": {
                "strict": {"$ref": subschema},
                "raw": {"$ref": "https://example.com/é/s.json#/$defs/ü"}
            }
        });
        let compiled: CompiledSchema = compile(&referring);
        let expected: Vec<bool> = vec![false, true, false, true];
        let actual: Vec<bool> = vec![
            compiled.is_valid(&json!({"strict": 1})),
            compiled.is_valid(&json!({"strict": 2})),
            compiled.is_valid(&json!({"raw": 1})),
            compiled.is_valid(&json!({"raw": 2})),
        ];
        assert_eq!(expected, actual);
    }

    /// An annotation unit of the `basic` output.
    fn note(keyword_location: &str, instance_location: &str, annotation: &Value) -> Value {
        json!({
            "valid": true,
            "keywordLocation": keyword_location,
            "instanceLocation": instance_location,
            "annotation": annotation
        })
    }

    /// The `basic` output of a valid instance with `annotations`.
    fn noted(annotations: &[Value]) -> Value {
        json!({"valid": true, "annotations": annotations})
    }

    #[test]
    fn properties_annotates_the_names_it_evaluated() {
        let expected: Value = noted(&[note("/properties", "", &json!(["a"]))]);
        let actual: Value = render_annotating(
            &json!({"properties": {"a": {"minimum": 0}, "z": {}}}),
            &json!({"a": 1, "b": 2}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn locations_escape_member_names_through_a_reference() {
        let expected: Value = noted(&[
            json!({
                "valid": true,
                "keywordLocation": "/properties/a~1b~0c/$ref/title",
                "absoluteKeywordLocation": "https://example.com/escaped#/$defs/d~1e/title",
                "instanceLocation": "/a~1b~0c",
                "annotation": "t"
            }),
            note("/properties", "", &json!(["a/b~c"])),
        ]);
        let actual: Value = render_annotating(
            &json!({
                "$id": "https://example.com/escaped",
                "properties": {"a/b~c": {"$ref": "#/$defs/d~1e"}},
                "$defs": {"d/e": {"title": "t"}}
            }),
            &json!({"a/b~c": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn pattern_properties_annotates_the_names_it_matched() {
        let expected: Value = noted(&[note("/patternProperties", "", &json!(["x1", "x2"]))]);
        let actual: Value = render_annotating(
            &json!({"patternProperties": {"^x": {"type": "integer"}}}),
            &json!({"x1": 1, "y": 2, "x2": 3}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_annotates_the_names_left_over() {
        let expected: Value = noted(&[
            note("/properties", "", &json!(["a"])),
            note("/additionalProperties", "", &json!(["b", "c"])),
        ]);
        let actual: Value = render_annotating(
            &json!({"properties": {"a": {}}, "additionalProperties": {"type": "integer"}}),
            &json!({"a": "s", "b": 2, "c": 3}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_false_annotates_no_names() {
        let expected: Value = noted(&[
            note("/properties", "", &json!(["a"])),
            note("/additionalProperties", "", &json!([])),
        ]);
        let actual: Value = render_annotating(
            &json!({"properties": {"a": {}}, "additionalProperties": false}),
            &json!({"a": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_covering_every_item_annotates_true() {
        let expected: Value = noted(&[note("/prefixItems", "", &json!(true))]);
        let actual: Value = render_annotating(
            &json!({"prefixItems": [{}, {}, {}]}),
            &json!([1, 2]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_annotates_its_largest_index_and_items_true() {
        let expected: Value = noted(&[
            note("/prefixItems", "", &json!(1)),
            note("/items", "", &json!(true)),
        ]);
        let actual: Value = render_annotating(
            &json!({"prefixItems": [{}, {}], "items": {"type": "integer"}}),
            &json!(["a", "b", 3]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn items_annotates_true() {
        let expected: Value = noted(&[note("/items", "", &json!(true))]);
        let actual: Value = render_annotating(
            &json!({"items": {"type": "integer"}}),
            &json!([1, 2]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn items_on_an_empty_array_annotates_nothing() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render_annotating(
            &json!({"items": {"type": "integer"}}),
            &json!([]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn items_array_in_draft_2019_09_annotates_its_largest_index_and_additional_items() {
        let expected: Value = noted(&[
            note("/items", "", &json!(0)),
            note("/additionalItems", "", &json!(true)),
        ]);
        let actual: Value = render_annotating(
            &json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "items": [{}],
                "additionalItems": {"type": "integer"}
            }),
            &json!(["a", 2]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn contains_annotates_the_indexes_it_matched() {
        let expected: Value = noted(&[note("/contains", "", &json!([0, 2]))]);
        let actual: Value = render_annotating(
            &json!({"contains": {"type": "integer"}}),
            &json!([1, "b", 3]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn contains_in_draft_2019_09_annotates_nothing() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render_annotating(
            &json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "contains": {"type": "integer"}
            }),
            &json!([1, "b", 3]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_properties_annotates_the_names_no_sibling_evaluated() {
        let expected: Value = noted(&[
            note("/allOf/0/properties", "", &json!(["a"])),
            note("/unevaluatedProperties", "", &json!(["b"])),
        ]);
        let actual: Value = render_annotating(
            &json!({
                "allOf": [{"properties": {"a": {}}}],
                "unevaluatedProperties": {"type": "integer"}
            }),
            &json!({"a": "s", "b": 2}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_items_annotates_true() {
        let expected: Value = noted(&[
            note("/prefixItems", "", &json!(0)),
            note("/unevaluatedItems", "", &json!(true)),
        ]);
        let actual: Value = render_annotating(
            &json!({"prefixItems": [{}], "unevaluatedItems": {"type": "integer"}}),
            &json!(["a", 2]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_items_with_every_item_evaluated_annotates_nothing() {
        let expected: Value = noted(&[note("/prefixItems", "", &json!(true))]);
        let actual: Value = render_annotating(
            &json!({"prefixItems": [{}], "unevaluatedItems": false}),
            &json!(["a"]),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn applicators_in_draft_7_annotate_nothing() {
        let expected: Value = json!({"valid": true});
        let actual: Value = render_annotating(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {"a": {}},
                "items": {}
            }),
            &json!({"a": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn applicator_annotations_of_a_failed_branch_are_dropped() {
        let expected: Value = noted(&[note("/anyOf/1/properties", "", &json!(["a"]))]);
        let actual: Value = render_annotating(
            &json!({"anyOf": [
                {"properties": {"a": {"type": "string"}}},
                {"properties": {"a": {"type": "integer"}}}
            ]}),
            &json!({"a": 1}),
            OutputFormat::Basic,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_reports_passing_assertions_and_applicator_annotations() {
        let expected: Value = json!({
            "valid": true,
            "keywordLocation": "",
            "instanceLocation": "",
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/type",
                    "instanceLocation": ""
                },
                {
                    "valid": true,
                    "keywordLocation": "/required",
                    "instanceLocation": ""
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties/a",
                    "instanceLocation": "/a",
                    "annotations": [{
                        "valid": true,
                        "keywordLocation": "/properties/a/minimum",
                        "instanceLocation": "/a"
                    }]
                },
                {
                    "valid": true,
                    "keywordLocation": "/properties",
                    "instanceLocation": "",
                    "annotation": ["a"]
                }
            ]
        });
        let actual: Value = render_annotating(
            &json!({"type": "object", "properties": {"a": {"minimum": 0}}, "required": ["a"]}),
            &json!({"a": 1}),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_without_the_setting_reports_passing_assertions_only() {
        let expected: Value = json!({
            "valid": true,
            "keywordLocation": "",
            "instanceLocation": "",
            "annotations": [{
                "valid": true,
                "keywordLocation": "/properties/a",
                "instanceLocation": "/a",
                "annotations": [{
                    "valid": true,
                    "keywordLocation": "/properties/a/minimum",
                    "instanceLocation": "/a"
                }]
            }]
        });
        let actual: Value = render(
            &json!({"properties": {"a": {"minimum": 0}}}),
            &json!({"a": 1}),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_reports_both_content_keywords_passing() {
        let expected: Value = json!({
            "valid": true,
            "keywordLocation": "",
            "instanceLocation": "",
            "annotations": [
                {
                    "valid": true,
                    "keywordLocation": "/contentEncoding",
                    "instanceLocation": ""
                },
                {
                    "valid": true,
                    "keywordLocation": "/contentMediaType",
                    "instanceLocation": ""
                }
            ]
        });
        let actual: Value = render(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "contentEncoding": "base64",
                "contentMediaType": "application/json"
            }),
            &json!("e30="),
            OutputFormat::Verbose,
        );
        assert_eq!(expected, actual);
    }

    // --- `max_errors` leaves the outputs whole ---

    /// Errors nested under `allOf`, `properties`, `items` and both reference forms, with
    /// annotations for the annotating variants.
    fn nested_errors() -> Value {
        json!({
            "$id": "https://example.com/order",
            "title": "Order",
            "allOf": [
                {"properties": {"id": {"type": "integer"}}},
                {"$ref": "#/$defs/named"}
            ],
            "properties": {"items": {"items": {"$ref": "#/definitions/item"}}},
            "$defs": {
                "named": {"properties": {"name": {"type": "string"}}, "required": ["name"]}
            },
            "definitions": {
                "item": {"title": "Item", "properties": {"qty": {"minimum": 1}}, "required": ["qty"]}
            }
        })
    }

    /// An instance with four errors against [`nested_errors`].
    fn nested_errors_instance() -> Value {
        json!({"id": "x", "name": 5, "items": [{"qty": 0}, {}]})
    }

    /// An instance valid against [`nested_errors`].
    fn nested_errors_valid_instance() -> Value {
        json!({"id": 1, "name": "n", "items": [{"qty": 1}]})
    }

    /// `schema` compiled with `max_errors` set to `limit`, keeping annotations when `annotating`.
    fn compile_limited(schema: &Value, limit: Option<usize>, annotating: bool) -> CompiledSchema {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(schema)
            .expect("test registry builds");
        CompiledSchema::builder()
            .max_errors(limit.and_then(std::num::NonZeroUsize::new))
            .annotations(annotating)
            .build(&registry)
            .expect("test schema compiles")
    }

    /// `instance`'s output in `format` under `max_errors(Some(1))` and without a limit.
    fn limited_and_unlimited(
        instance: &Value,
        format: OutputFormat,
        annotating: bool,
    ) -> (Value, Value) {
        let render = |limit: Option<usize>| -> Value {
            let output: Output =
                compile_limited(&nested_errors(), limit, annotating).evaluate(instance, format);
            serde_json::to_value(&output).expect("output serializes")
        };
        (render(Some(1)), render(None))
    }

    /// `instance`'s errors from `validate` under `max_errors` set to `limit`.
    fn validate_limited(instance: &Value, limit: Option<usize>) -> ValidationResult {
        compile_limited(&nested_errors(), limit, false).validate(instance)
    }

    #[test]
    fn max_errors_leaves_basic_whole() {
        let expected: Value = json!({
            "valid": false,
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/properties/items/items/$ref/properties/qty/minimum",
                    "absoluteKeywordLocation":
                        "https://example.com/order#/definitions/item/properties/qty/minimum",
                    "instanceLocation": "/items/0/qty",
                    "error": "value 0 is below minimum 1",
                    "code": "JSRS04010",
                    "name": "minimum"
                },
                {
                    "valid": false,
                    "keywordLocation": "/properties/items/items/$ref/required",
                    "absoluteKeywordLocation": "https://example.com/order#/definitions/item/required",
                    "instanceLocation": "/items/1",
                    "error": "missing required property \"qty\"",
                    "code": "JSRS04006",
                    "name": "required"
                },
                {
                    "valid": false,
                    "keywordLocation": "/allOf/0/properties/id/type",
                    "instanceLocation": "/id",
                    "error": "expected integer, got string",
                    "code": "JSRS04001",
                    "name": "type"
                },
                {
                    "valid": false,
                    "keywordLocation": "/allOf/1/$ref/properties/name/type",
                    "absoluteKeywordLocation":
                        "https://example.com/order#/$defs/named/properties/name/type",
                    "instanceLocation": "/name",
                    "error": "expected string, got number",
                    "code": "JSRS04001",
                    "name": "type"
                }
            ]
        });
        let (actual, _): (Value, Value) =
            limited_and_unlimited(&nested_errors_instance(), OutputFormat::Basic, false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_errors_leaves_detailed_whole() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/properties/items",
                    "instanceLocation": "/items",
                    "errors": [
                        {
                            "valid": false,
                            "keywordLocation": "/properties/items/items/$ref/properties/qty/minimum",
                            "absoluteKeywordLocation":
                                "https://example.com/order#/definitions/item/properties/qty/minimum",
                            "instanceLocation": "/items/0/qty",
                            "error": "value 0 is below minimum 1",
                            "code": "JSRS04010",
                            "name": "minimum"
                        },
                        {
                            "valid": false,
                            "keywordLocation": "/properties/items/items/$ref/required",
                            "absoluteKeywordLocation": "https://example.com/order#/definitions/item/required",
                            "instanceLocation": "/items/1",
                            "error": "missing required property \"qty\"",
                            "code": "JSRS04006",
                            "name": "required"
                        }
                    ]
                },
                {
                    "valid": false,
                    "keywordLocation": "/allOf/0/properties/id/type",
                    "instanceLocation": "/id",
                    "error": "expected integer, got string",
                    "code": "JSRS04001",
                    "name": "type"
                },
                {
                    "valid": false,
                    "keywordLocation": "/allOf/1/$ref/properties/name/type",
                    "absoluteKeywordLocation":
                        "https://example.com/order#/$defs/named/properties/name/type",
                    "instanceLocation": "/name",
                    "error": "expected string, got number",
                    "code": "JSRS04001",
                    "name": "type"
                }
            ]
        });
        let (actual, _): (Value, Value) =
            limited_and_unlimited(&nested_errors_instance(), OutputFormat::Detailed, false);
        assert_eq!(expected, actual);
    }

    /// Each format, with and without kept annotations, on an invalid and a valid instance.
    fn assert_limit_leaves_output_unchanged(format: OutputFormat) {
        let instances: [Value; 2] = [nested_errors_instance(), nested_errors_valid_instance()];
        for annotating in [false, true] {
            for instance in &instances {
                let (actual, expected): (Value, Value) =
                    limited_and_unlimited(instance, format, annotating);
                assert_eq!(
                    expected, actual,
                    "{format:?}, annotating {annotating}, {instance}"
                );
            }
        }
    }

    #[test]
    fn max_errors_leaves_flag_unchanged() {
        assert_limit_leaves_output_unchanged(OutputFormat::Flag);
    }

    #[test]
    fn max_errors_leaves_basic_unchanged() {
        assert_limit_leaves_output_unchanged(OutputFormat::Basic);
    }

    #[test]
    fn max_errors_leaves_detailed_unchanged() {
        assert_limit_leaves_output_unchanged(OutputFormat::Detailed);
    }

    #[test]
    fn max_errors_leaves_verbose_unchanged() {
        assert_limit_leaves_output_unchanged(OutputFormat::Verbose);
    }

    /// `instance`'s annotations under `max_errors(Some(1))` and without a limit.
    fn annotations_limited_and_unlimited(
        instance: &Value,
        annotating: bool,
    ) -> (AnnotationsResult, AnnotationsResult) {
        let annotations = |limit: Option<usize>| -> AnnotationsResult {
            compile_limited(&nested_errors(), limit, annotating).annotations(instance)
        };
        (annotations(Some(1)), annotations(None))
    }

    type AnnotationsResult = Result<Vec<Annotation>, Vec<ValidationError>>;

    #[test]
    fn max_errors_leaves_annotation_errors_whole() {
        let expected: AnnotationsResult =
            validate_limited(&nested_errors_instance(), None).map(|()| Vec::new());
        let (actual, _): (AnnotationsResult, AnnotationsResult) =
            annotations_limited_and_unlimited(&nested_errors_instance(), true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_errors_leaves_annotation_errors_whole_without_the_setting() {
        let expected: AnnotationsResult =
            validate_limited(&nested_errors_instance(), None).map(|()| Vec::new());
        let (actual, _): (AnnotationsResult, AnnotationsResult) =
            annotations_limited_and_unlimited(&nested_errors_instance(), false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_errors_leaves_annotations_of_a_valid_instance_unchanged() {
        let (actual, expected): (AnnotationsResult, AnnotationsResult) =
            annotations_limited_and_unlimited(&nested_errors_valid_instance(), true);
        assert_eq!(expected, actual);
    }

    /// The opposite of the outputs: `validate` stops at the limit.
    #[test]
    fn max_errors_still_truncates_validate() {
        let mut errors: Vec<ValidationError> =
            validate_limited(&nested_errors_instance(), None).expect_err("instance is invalid");
        errors.truncate(1);
        let expected: ValidationResult = Err(errors);
        let actual: ValidationResult = validate_limited(&nested_errors_instance(), Some(1));
        assert_eq!(expected, actual);
    }

    /// Two misses against one shared `enum` list, as each format renders them.
    fn enum_misses(format: OutputFormat) -> Value {
        render(
            &json!({"items": {"enum": ["a", 1]}}),
            &json!([2, "b"]),
            format,
        )
    }

    #[test]
    fn flag_reports_enum_misses() {
        let expected: Value = json!({"valid": false});
        let actual: Value = enum_misses(OutputFormat::Flag);
        assert_eq!(expected, actual);
    }

    #[test]
    fn basic_reports_each_enum_miss_with_the_whole_list() {
        let expected: Value = json!({
            "valid": false,
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/items/enum",
                    "instanceLocation": "/0",
                    "error": "value 2 not in enum (allowed: \"a\", 1)",
                    "code": "JSRS04008",
                    "name": "enum"
                },
                {
                    "valid": false,
                    "keywordLocation": "/items/enum",
                    "instanceLocation": "/1",
                    "error": "value \"b\" not in enum (allowed: \"a\", 1)",
                    "code": "JSRS04008",
                    "name": "enum"
                }
            ]
        });
        let actual: Value = enum_misses(OutputFormat::Basic);
        assert_eq!(expected, actual);
    }

    #[test]
    fn detailed_reports_each_enum_miss_with_the_whole_list() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/items/enum",
                    "instanceLocation": "/0",
                    "error": "value 2 not in enum (allowed: \"a\", 1)",
                    "code": "JSRS04008",
                    "name": "enum"
                },
                {
                    "valid": false,
                    "keywordLocation": "/items/enum",
                    "instanceLocation": "/1",
                    "error": "value \"b\" not in enum (allowed: \"a\", 1)",
                    "code": "JSRS04008",
                    "name": "enum"
                }
            ]
        });
        let actual: Value = enum_misses(OutputFormat::Detailed);
        assert_eq!(expected, actual);
    }

    #[test]
    fn verbose_reports_each_enum_miss_with_the_whole_list() {
        let expected: Value = json!({
            "valid": false,
            "keywordLocation": "",
            "instanceLocation": "",
            "errors": [
                {
                    "valid": false,
                    "keywordLocation": "/items",
                    "instanceLocation": "/0",
                    "errors": [{
                        "valid": false,
                        "keywordLocation": "/items/enum",
                        "instanceLocation": "/0",
                        "error": "value 2 not in enum (allowed: \"a\", 1)",
                        "code": "JSRS04008",
                        "name": "enum"
                    }]
                },
                {
                    "valid": false,
                    "keywordLocation": "/items",
                    "instanceLocation": "/1",
                    "errors": [{
                        "valid": false,
                        "keywordLocation": "/items/enum",
                        "instanceLocation": "/1",
                        "error": "value \"b\" not in enum (allowed: \"a\", 1)",
                        "code": "JSRS04008",
                        "name": "enum"
                    }]
                }
            ]
        });
        let actual: Value = enum_misses(OutputFormat::Verbose);
        assert_eq!(expected, actual);
    }
}
