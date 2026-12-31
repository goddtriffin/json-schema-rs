//! Compares the plan with the evaluator: every result must be the one the evaluator gives when it
//! asks the plan nothing.

use super::compiled::{CompiledEntries, Keyword, NodeId, RegexId};
use super::eval::{EVALUATIONS, LOOKS, NODES, UnionChoice, UnionChoices, choice_key};
use super::plan::{MOST_LOOKED, MOST_NESTED, Plan};
use super::{
    CoerceTypes, CompiledSchema, CompiledSchemaBuilder, CustomKeyword, Instance, InstanceObject,
    InstanceRef, Output, OutputFormat, RemoveAdditional, ValidationError, ValidationResult,
};
use crate::json_schema::{
    FormatMode, JsonSchemaSettings, Registry, RegistryBuilder, Schema, Scope,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::HashSet;
use std::num::NonZeroUsize;

/// A deterministic xorshift generator, so a failure is reproducible.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from((self.0 >> 11) % n as u64).expect("less than n")
    }

    fn pick<T: Copy>(&mut self, options: &[T]) -> T {
        options[self.below(options.len())]
    }
}

const DRAFTS: [&str; 10] = [
    "http://json-schema.org/draft-00/hyper-schema#",
    "http://json-schema.org/draft-01/hyper-schema#",
    "http://json-schema.org/draft-02/hyper-schema#",
    "http://json-schema.org/draft-03/schema#",
    "http://json-schema.org/draft-04/schema#",
    "http://json-schema.org/draft-05/schema#",
    "http://json-schema.org/draft-06/schema#",
    "http://json-schema.org/draft-07/schema#",
    "https://json-schema.org/draft/2019-09/schema",
    "https://json-schema.org/draft/2020-12/schema",
];

const NAMES: [&str; 8] = [
    "a",
    "b",
    "kind",
    "name",
    "a_much_longer_member_name",
    "a_much_longer_member_nbme",
    "x-one",
    "\u{e9}",
];

const WORDS: [&str; 7] = [
    "a",
    "b",
    "red",
    "a_much_longer_member_name",
    "",
    "\u{e9}\u{e9}\u{e9}",
    "2020-01-31",
];

fn scalar(random: &mut Random) -> Value {
    match random.below(9) {
        0 => Value::Null,
        1 => json!(true),
        2 => json!(false),
        3 => json!(random.pick(&[-1, 0, 1, 2, 3, i64::MIN, i64::MAX, 9_007_199_254_740_993])),
        4 => match random.below(8) {
            0 => json!(u64::MAX),
            _ => json!(random.pick(&[1.5, 2.0, 1.0, -0.0, 1e30, -1e30, 9_007_199_254_740_992.0])),
        },
        _ => json!(random.pick(&WORDS)),
    }
}

fn value(random: &mut Random, depth: usize) -> Value {
    if depth == 0 || random.below(4) == 0 {
        return scalar(random);
    }
    if random.below(3) == 0 {
        return (0..random.below(4))
            .map(|_| value(random, depth - 1))
            .collect();
    }
    let members: Map<String, Value> = (0..random.below(6))
        .map(|_| (random.pick(&NAMES).to_owned(), value(random, depth - 1)))
        .collect();
    Value::Object(members)
}

fn a_type(random: &mut Random) -> Value {
    const TYPES: [&str; 8] = [
        "object", "object", "array", "string", "integer", "number", "boolean", "null",
    ];
    let (first, second): (&str, &str) = (random.pick(&TYPES), random.pick(&TYPES));
    if first != second && random.below(3) == 0 {
        return json!([first, second]);
    }
    json!(first)
}

fn bound(random: &mut Random) -> Value {
    random
        .pick(
            &[
                json!(1),
                json!(1.0),
                json!(1.5),
                json!(-2.0),
                json!(9_007_199_254_740_993_i64),
                json!(i64::MAX),
                json!(u64::MAX),
                json!(1e30),
            ]
            .each_ref(),
        )
        .clone()
}

/// Adds one keyword that applies no subschema.
fn assertion(random: &mut Random, schema: &mut Map<String, Value>) {
    let (keyword, value): (&str, Value) = match random.below(25) {
        0..=2 => ("type", a_type(random)),
        3 => ("enum", json!([value(random, 1), json!("other")])),
        4 => ("enum", json!(["a", "red", "a_much_longer_member_name"])),
        5 => ("const", value(random, 1)),
        6 => ("minimum", bound(random)),
        7 => ("maximum", bound(random)),
        8 => ("exclusiveMinimum", bound(random)),
        9 => (
            "multipleOf",
            random
                .pick(&[json!(2), json!(2.0), json!(0.5), json!(1e10)].each_ref())
                .clone(),
        ),
        10 => ("minLength", json!(random.below(5))),
        11 => ("maxLength", json!(random.below(5))),
        12 => (
            "pattern",
            json!(random.pick(&["^a", "^[a-z_]+$", "\u{e9}"])),
        ),
        13 => ("format", json!(random.pick(&["date", "short", "small"]))),
        14 => {
            schema.insert("contentMediaType".into(), json!("application/json"));
            ("contentEncoding", json!("base64"))
        }
        15 => ("minProperties", json!(random.below(4))),
        16 => ("maxProperties", json!(random.below(4))),
        17 => ("minItems", json!(random.below(3))),
        18 => ("maxItems", json!(random.below(3))),
        19 => ("uniqueItems", json!(true)),
        20 => ("disallow", a_type(random)),
        21 => ("atMost", json!(random.below(4))),
        22 => (
            "dependentRequired",
            json!({random.pick(&NAMES): [random.pick(&NAMES)]}),
        ),
        // Only `validate_mut` reads it.
        23 => ("default", value(random, 1)),
        _ => ("required", {
            let first: usize = random.below(4);
            let mut names: Vec<&str> = NAMES[first..=first + random.below(5)].to_vec();
            if random.below(8) == 0 {
                names.push(NAMES[first]);
            }
            json!(names)
        }),
    };
    schema.insert(keyword.into(), value);
}

fn named(random: &mut Random, depth: usize) -> Value {
    let members: Map<String, Value> = (0..=random.below(4))
        .map(|_| (random.pick(&NAMES).to_owned(), schema(random, depth)))
        .collect();
    Value::Object(members)
}

fn list(random: &mut Random, depth: usize) -> Value {
    (0..=random.below(3))
        .map(|_| schema(random, depth))
        .collect()
}

/// A union whose branches a member tells apart.
fn tagged(random: &mut Random, depth: usize) -> Value {
    (0..2 + random.below(2))
        .map(|branch| {
            let mut properties: Value = named(random, depth);
            properties["kind"] = json!({"const": WORDS[branch]});
            json!({"type": "object", "properties": properties, "required": ["kind"]})
        })
        .collect()
}

fn schema(random: &mut Random, depth: usize) -> Value {
    if random.below(14) == 0 {
        return json!(random.below(4) != 0);
    }
    let mut schema: Map<String, Value> = Map::new();
    for _ in 0..=random.below(4) {
        if depth == 0 {
            assertion(random, &mut schema);
            continue;
        }
        let below: usize = depth - 1;
        let (keyword, value): (&str, Value) = match random.below(29) {
            0..=3 => ("properties", named(random, below)),
            4 => ("additionalProperties", json!(false)),
            5 => ("additionalProperties", self::schema(random, below)),
            6 => {
                let patterns: Map<String, Value> = (0..=random.below(3))
                    .map(|_| {
                        let pattern: &str = random.pick(&["^a", "^x-", "e", "^.$"]);
                        (pattern.to_owned(), self::schema(random, below))
                    })
                    .collect();
                ("patternProperties", Value::Object(patterns))
            }
            7 => ("items", self::schema(random, below)),
            8 => (random.pick(&["prefixItems", "items"]), list(random, below)),
            9 | 10 => (
                random.pick(&["anyOf", "oneOf", "allOf"]),
                list(random, below),
            ),
            11 => (random.pick(&["anyOf", "oneOf"]), tagged(random, below)),
            12 => {
                for keyword in ["then", "else"] {
                    schema.insert(keyword.into(), self::schema(random, below));
                }
                ("if", self::schema(random, below))
            }
            13 => ("not", self::schema(random, below)),
            14 | 15 => {
                let target: &str = random.pick(&["#", "#/$defs/a", "#/$defs/b", RESOURCE]);
                ("$ref", json!(target))
            }
            16 => ("propertyNames", self::schema(random, 0)),
            17 => {
                if random.below(2) == 0 {
                    schema.insert("minContains".into(), json!(random.below(3)));
                }
                if random.below(3) == 0 {
                    schema.insert("maxContains".into(), json!(random.below(3)));
                }
                ("contains", self::schema(random, below))
            }
            18 => ("dependentSchemas", named(random, below)),
            19 => ("dependencies", named(random, below)),
            20 => ("unevaluatedProperties", self::schema(random, 0)),
            21 => ("unevaluatedItems", self::schema(random, 0)),
            22 => ("$dynamicRef", json!("#node")),
            23 => ("extends", self::schema(random, below)),
            24 => ("$recursiveRef", json!("#")),
            _ => {
                assertion(random, &mut schema);
                continue;
            }
        };
        schema.insert(keyword.into(), value);
    }
    Value::Object(schema)
}

/// The definition of a [`document`] that is a resource of its own.
const RESOURCE: &str = "http://example.test/resource";

/// A document of `draft` whose definitions recurse, one of them by a dynamic reference.
fn document(random: &mut Random, draft: &str) -> Value {
    let Value::Object(mut root) = schema(random, 2) else {
        return json!({"$schema": draft});
    };
    let mut a: Value = schema(random, 1);
    if let Value::Object(a) = &mut a
        && random.below(3) == 0
    {
        a.insert("$dynamicAnchor".into(), json!("node"));
    }
    // Its own `#` and definitions are others than the root's.
    let mut resource: Value = json!({
        "properties": {"a": schema(random, 1), "b": {"$ref": "#"}},
        "$defs": {"a": schema(random, 0), "b": schema(random, 0)}
    });
    if let Value::Object(more) = schema(random, 1) {
        for (keyword, value) in more {
            resource[keyword] = value;
        }
    }
    let id: &str = if DRAFTS[..6].contains(&draft) {
        "id"
    } else {
        "$id"
    };
    resource[id] = json!(RESOURCE);
    for anchored in [&mut root, resource.as_object_mut().expect("an object")] {
        if random.below(2) == 0 {
            anchored.insert("$recursiveAnchor".into(), json!(true));
        }
    }
    root.insert("$schema".into(), json!(draft));
    root.insert(
        "$defs".into(),
        json!({"a": a, "b": schema(random, 1), "resource": resource}),
    );
    Value::Object(root)
}

/// A value whose objects keep their members in any order, and may repeat a name unless `UNIQUE`.
#[derive(Debug)]
enum Loose<const UNIQUE: bool> {
    Scalar(Value),
    List(Vec<Self>),
    Record(Members<UNIQUE>),
}

#[derive(Debug)]
struct Members<const UNIQUE: bool>(Vec<(String, Loose<UNIQUE>)>);

impl<const UNIQUE: bool> Loose<UNIQUE> {
    /// `value` with the members of each object shuffled, and some repeated where they may be.
    fn shuffled(random: &mut Random, value: &Value) -> Self {
        match value {
            Value::Array(items) => Loose::List(
                items
                    .iter()
                    .map(|item| Self::shuffled(random, item))
                    .collect(),
            ),
            Value::Object(object) => {
                let mut members: Vec<(String, Self)> = object
                    .iter()
                    .map(|(name, value)| (name.clone(), Self::shuffled(random, value)))
                    .collect();
                if !UNIQUE && !members.is_empty() && random.below(2) == 0 {
                    let name: String = members[random.below(members.len())].0.clone();
                    members.push((name, Loose::Scalar(scalar(random))));
                }
                for last in (1..members.len()).rev() {
                    members.swap(last, random.below(last + 1));
                }
                Loose::Record(Members(members))
            }
            _ => Loose::Scalar(value.clone()),
        }
    }
}

impl<const UNIQUE: bool> Instance for Loose<UNIQUE> {
    type Object = Members<UNIQUE>;

    fn view(&self) -> InstanceRef<'_, Self> {
        match self {
            Loose::Scalar(Value::Bool(value)) => InstanceRef::Bool(*value),
            Loose::Scalar(Value::Number(n)) => InstanceRef::Number(Cow::Borrowed(n)),
            Loose::Scalar(Value::String(text)) => InstanceRef::String(text),
            Loose::Scalar(_) => InstanceRef::Null,
            Loose::List(items) => InstanceRef::Array(items),
            Loose::Record(members) => InstanceRef::Object(members),
        }
    }
}

impl<const UNIQUE: bool> InstanceObject<Loose<UNIQUE>> for Members<UNIQUE> {
    const UNIQUE_NAMES: bool = UNIQUE;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, name: &str) -> Option<&Loose<UNIQUE>> {
        let (_, value): &(String, Loose<UNIQUE>) = self.0.iter().rfind(|(key, _)| key == name)?;
        Some(value)
    }

    fn iter<'a>(&'a self) -> impl Iterator<Item = (&'a str, &'a Loose<UNIQUE>)>
    where
        Loose<UNIQUE>: 'a,
    {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }
}

/// Allows at most as many members, items or characters as its value.
struct AtMost(usize);

impl CustomKeyword for AtMost {
    fn validate(&self, instance: &Value) -> Result<(), String> {
        let size: usize = match instance {
            Value::String(text) => text.len(),
            Value::Array(items) => items.len(),
            Value::Object(object) => object.len(),
            _ => 0,
        };
        if size <= self.0 {
            Ok(())
        } else {
            Err(format!("{size} is more than {}", self.0))
        }
    }
}

fn builder() -> CompiledSchemaBuilder {
    CompiledSchema::builder()
        .format("short", |text: &str| text.len() < 3)
        .value_format("small", |value: &Value| {
            value.as_f64().is_none_or(|n| n < 2.0)
        })
        .keyword(
            "atMost",
            |value: &Value| -> Result<Box<dyn CustomKeyword>, String> {
                let most: u64 = value.as_u64().ok_or("expected a count")?;
                let most: usize = usize::try_from(most).map_err(|e| e.to_string())?;
                Ok(Box::new(AtMost(most)))
            },
        )
}

fn compile(schema: &Value, builder: &CompiledSchemaBuilder) -> Option<CompiledSchema> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: Schema = Schema::new_from_serde_value(schema, &settings).ok()?;
    let registry: Registry<'_> = Registry::new(&schema).ok()?;
    builder.build(&registry).ok()
}

/// What `schema` says about `instance`, in every way there is to ask.
#[derive(Debug, PartialEq)]
struct Answers {
    valid: bool,
    all: Vec<ValidationError>,
    /// Of two nodes, as the generated types ask.
    at: Vec<ValidationError>,
    first: Vec<ValidationError>,
    limited: Vec<ValidationError>,
    iterated: Vec<ValidationError>,
    outputs: [Output; 3],
}

fn answers<I: Instance>(schema: &mut CompiledSchema, instance: &I) -> Answers {
    let valid: bool = schema.is_valid(instance);
    let all: Vec<ValidationError> = schema.validate(instance).err().unwrap_or_default();
    let at: Vec<ValidationError> = schema
        .validate_at(&[schema.root, NodeId::from_index(0)], instance)
        .err()
        .unwrap_or_default();
    let mut limited = |limit: usize| {
        let before: Option<NonZeroUsize> =
            std::mem::replace(&mut schema.max_errors, NonZeroUsize::new(limit));
        let errors: Vec<ValidationError> = schema.validate(instance).err().unwrap_or_default();
        schema.max_errors = before;
        errors
    };
    let (first, limited): (Vec<ValidationError>, Vec<ValidationError>) = (limited(1), limited(3));
    Answers {
        valid,
        all,
        at,
        first,
        limited,
        iterated: schema.iter_errors(instance).collect(),
        outputs: [
            OutputFormat::Basic,
            OutputFormat::Detailed,
            OutputFormat::Verbose,
        ]
        .map(|format| schema.evaluate(instance, format)),
    }
}

/// What `validate_mut` makes of `instance`, and its errors.
fn changed(schema: &CompiledSchema, instance: &Value) -> (Value, Vec<ValidationError>) {
    let mut changed: Value = instance.clone();
    let errors: Vec<ValidationError> = schema.validate_mut(&mut changed).err().unwrap_or_default();
    (changed, errors)
}

/// `builder` with some of the changes `validate_mut` can make.
fn changing(random: &mut Random, builder: CompiledSchemaBuilder) -> CompiledSchemaBuilder {
    let coerce: Option<CoerceTypes> =
        random.pick(&[None, Some(CoerceTypes::Scalars), Some(CoerceTypes::Arrays)]);
    let remove: Option<RemoveAdditional> = random.pick(&[
        None,
        Some(RemoveAdditional::Disallowed),
        Some(RemoveAdditional::Undeclared),
    ]);
    builder
        .coerce_types(coerce)
        .remove_additional(remove)
        .apply_defaults(random.below(2) == 0)
}

/// How many schemas, those with a plan, instances, and valid ones a comparison covered.
#[derive(Debug, Default)]
struct Tally {
    schemas: usize,
    planned: usize,
    instances: usize,
    valid: usize,
}

/// Compares the answers of random schemas of every draft about random instances, with and without
/// the plan, for the seeds of `seeds`.
fn compare(seeds: std::ops::Range<u64>) -> Tally {
    let mut tally: Tally = Tally::default();
    for seed in seeds {
        let random: &mut Random = &mut Random((seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let draft: &str = random.pick(&DRAFTS);
        let document: Value = document(random, draft);
        let builder: CompiledSchemaBuilder = match random.below(6) {
            0 => builder().max_depth(Some(1 + random.below(24))),
            1 => builder().error_limit(NonZeroUsize::new(1 + random.below(5))),
            _ => builder(),
        };
        let builder: CompiledSchemaBuilder = changing(random, builder);
        let Some(mut with) = compile(&document, &builder) else {
            continue;
        };
        let mut without: CompiledSchema = compile(&document, &builder).expect("compiles again");
        without.plan = None;
        // As when `serde_json`'s `preserve_order` keeps maps in insertion order.
        let sorted: bool = random.below(4) != 0;
        for schema in [&mut with, &mut without] {
            schema.sorted_maps &= sorted;
        }
        tally.schemas += 1;
        tally.planned += usize::from(with.plan.is_some());
        for _ in 0..12 {
            let instance: Value = value(random, 4);
            let expected: Answers = answers(&mut without, &instance);
            let actual: Answers = answers(&mut with, &instance);
            assert_eq!(expected, actual, "seed {seed}: {document}\non {instance}");
            tally.instances += 1;
            tally.valid += usize::from(actual.valid);
            let [expected, actual]: [(Value, Vec<ValidationError>); 2] =
                [&without, &with].map(|schema| changed(schema, &instance));
            assert_eq!(expected, actual, "seed {seed}: {document}\non {instance}");
            let unsorted: Loose<true> = Loose::shuffled(random, &instance);
            // The plan leaves these to the evaluator, so this checks only that it does.
            let repeating: Loose<false> = Loose::shuffled(random, &instance);
            let expected: [Answers; 2] = [
                answers(&mut without, &unsorted),
                answers(&mut without, &repeating),
            ];
            let actual: [Answers; 2] = [
                answers(&mut with, &unsorted),
                answers(&mut with, &repeating),
            ];
            assert_eq!(
                expected, actual,
                "seed {seed}: {document}\non {unsorted:?}\nand {repeating:?}"
            );
        }
    }
    tally
}

#[test]
fn random_schemas_give_the_evaluators_answers() {
    let tally: Tally = compare(0..2000);
    // Most must reach the plan, and the instances must not all fail.
    let expected: [bool; 3] = [true; 3];
    let actual: [bool; 3] = [
        tally.schemas > 1000,
        tally.planned * 2 > tally.schemas,
        tally.valid * 10 > tally.instances,
    ];
    assert_eq!(expected, actual, "{tally:?}");
}

#[test]
#[ignore = "minutes: run it after a change to the plan"]
fn many_random_schemas_give_the_evaluators_answers() {
    println!("{:?}", compare(2000..400_000));
    println!("{:?}", compare_choices(4000..400_000));
}

/// The recorded branch of a union at a value and the dynamic scope it was chosen in, by the
/// addresses of the two (see [`UnionChoices`]).
type Read = ((usize, usize), Option<(u32, Vec<Scope>)>);

/// Reads a value as a generated type does: the choices it looks up.
struct Reader<'a> {
    schema: &'a CompiledSchema,
    choices: UnionChoices,
    seen: HashSet<(usize, usize)>,
    reads: Vec<Read>,
}

impl Reader<'_> {
    /// Takes the value through each subschema that applies to it: of a union, the chosen branch.
    fn read(&mut self, id: NodeId, value: &Value) {
        if !self
            .seen
            .insert((id.index(), std::ptr::from_ref(value).addr()))
        {
            return;
        }
        let schema: &CompiledSchema = self.schema;
        let matches =
            |pattern: RegexId, name: &str| schema.pattern(pattern).is_match(name) == Some(true);
        for keyword in &schema.node(id).keywords {
            match (keyword, value) {
                (Keyword::Ref { target, .. }, _) => self.read(*target, value),
                (Keyword::AllOf(nodes), _) => {
                    for node in nodes {
                        self.read(*node, value);
                    }
                }
                (
                    Keyword::AnyOf(union) | Keyword::OneOf(union),
                    Value::Object(_) | Value::Array(_),
                ) => {
                    let key: (usize, usize) = choice_key(value, union);
                    let choice: Option<UnionChoice> = self.choices.get(key);
                    let read: Option<(u32, Vec<Scope>)> =
                        choice.map(|choice| (choice.branch, self.choices.scope(choice)));
                    self.reads.push((key, read));
                    if let Some(choice) = choice {
                        self.read(union.nodes[choice.branch as usize], value);
                    }
                }
                (Keyword::Items { node, .. }, Value::Array(items)) => {
                    for item in items {
                        self.read(*node, item);
                    }
                }
                (Keyword::PrefixItems(prefix), Value::Array(items)) => {
                    let listed = prefix.prefix.iter().copied().map(Some);
                    for (node, item) in listed.chain(std::iter::repeat(prefix.rest)).zip(items) {
                        if let Some(node) = node {
                            self.read(node, item);
                        }
                    }
                }
                (
                    Keyword::Properties(table) | Keyword::ClosedProperties(table),
                    Value::Object(object),
                ) => {
                    for (name, node) in schema.property_table(*table).iter() {
                        if let Some(member) = object.get(name) {
                            self.read(node, member);
                        }
                    }
                }
                (Keyword::PatternProperties(patterns), Value::Object(object)) => {
                    for (pattern, node) in patterns {
                        for (_, member) in object.iter().filter(|(name, _)| matches(*pattern, name))
                        {
                            self.read(*node, member);
                        }
                    }
                }
                (Keyword::AdditionalProperties { node, known }, Value::Object(object)) => {
                    for (name, member) in object {
                        let listed: bool = known
                            .names
                            .is_some_and(|table| schema.property_table(table).contains(name));
                        if !listed && !known.patterns.iter().any(|id| matches(*id, name)) {
                            self.read(*node, member);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// What reading `instance` as the type of `nodes` asks of its validation: the errors, or the
/// choices. The entries themselves may differ: a branch that fails may record any of its own.
fn recorded(
    schema: &CompiledSchema,
    nodes: &[NodeId],
    instance: &Value,
) -> Result<Vec<Read>, Vec<ValidationError>> {
    let (result, choices): (ValidationResult, UnionChoices) =
        schema.validate_recording_at(nodes, instance);
    result?;
    let mut reader: Reader<'_> = Reader {
        schema,
        choices,
        seen: HashSet::new(),
        reads: Vec::new(),
    };
    for node in nodes {
        reader.read(*node, instance);
    }
    Ok(reader.reads)
}

/// `schema` compiled for generated types, each given by the URIs of its schemas.
fn compile_types(schema: &Schema, types: &[&[&str]]) -> Option<CompiledEntries> {
    let mut builder: RegistryBuilder<'_> = Registry::builder();
    for uri in types.iter().copied().flatten() {
        builder = builder.entry(*uri);
    }
    let registry: Registry<'_> = builder.build(schema).ok()?;
    CompiledSchema::with_entries(&registry, types).ok()
}

/// How many instances [`compare_choices`] covered, those with choices, and the ones of a schema
/// with a plan among these.
#[derive(Debug, Default)]
struct ChoiceTally {
    instances: usize,
    chosen: usize,
    planned: usize,
}

/// Compares what the types generated for random schemas record, with and without the plan, and the
/// errors of the root's type with the plain validator's.
fn compare_choices(seeds: std::ops::Range<u64>) -> ChoiceTally {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let mut tally: ChoiceTally = ChoiceTally::default();
    for seed in seeds {
        let random: &mut Random = &mut Random((seed + 1).wrapping_mul(0xD1B5_4A32_D192_ED03));
        let draft: &str = random.pick(&DRAFTS);
        let mut document: Value = document(random, draft);
        // Most random documents have no union: half get one for a member.
        let has_union: bool = random.below(2) == 0;
        if has_union {
            document["properties"] = json!({"a": {"$ref": "#/$defs/a"}, "b": {
                "anyOf": [schema(random, 1), {"$ref": "#/$defs/b"}, schema(random, 2)]
            }});
        }
        let Ok(schema) = Schema::new_from_serde_value(&document, &settings) else {
            continue;
        };
        let uris: [&[&str]; 3] = [&["#"], &["#", "#/$defs/a"], &["#/$defs/b"]];
        let Some((mut compiled, types)) = compile_types(&schema, &uris) else {
            continue;
        };
        let registry: Registry<'_> = Registry::new(&schema).expect("resolves");
        let plain: CompiledSchema = CompiledSchema::new(&registry).expect("compiles");
        for _ in 0..12 {
            let mut instance: Value = value(random, 4);
            if has_union && random.below(2) == 0 {
                instance = json!({"b": instance});
            }
            let expected: ValidationResult = plain.validate(&instance);
            let actual: [ValidationResult; 2] = [
                recorded(&compiled, &types[0], &instance).map(drop),
                compiled.validate_at(&types[0], &instance),
            ];
            // Where a loop of references is noticed depends on which nodes the types share.
            if !format!("{expected:?}").contains("RefCycle") {
                assert_eq!(
                    [expected.clone(), expected],
                    actual,
                    "seed {seed}: {document}\non {instance}"
                );
            }
            for nodes in &types {
                let actual: Result<Vec<Read>, Vec<ValidationError>> =
                    recorded(&compiled, nodes, &instance);
                let kept: Option<Box<Plan>> = compiled.plan.take();
                let expected: Result<Vec<Read>, Vec<ValidationError>> =
                    recorded(&compiled, nodes, &instance);
                compiled.plan = kept;
                assert_eq!(expected, actual, "seed {seed}: {document}\non {instance}");
                let chosen: bool = expected.is_ok_and(|choices| !choices.is_empty());
                tally.instances += 1;
                tally.chosen += usize::from(chosen);
                tally.planned += usize::from(chosen && compiled.plan.is_some());
            }
        }
    }
    tally
}

#[test]
fn generated_types_of_random_schemas_record_the_evaluators_choices() {
    let tally: ChoiceTally = compare_choices(0..4000);
    let expected: [bool; 2] = [true; 2];
    let actual: [bool; 2] = [
        tally.chosen * 20 > tally.instances,
        tally.planned * 2 > tally.chosen,
    ];
    assert_eq!(expected, actual, "{tally:?}");
}

/// The plan passes an object of any kind here without a look at which branch takes it.
#[test]
fn a_union_that_passes_every_object_records_its_choice() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let union: Value = json!({"anyOf": [{"type": "string"}, {}]});
    let instance: Value = json!({"union": {}, "list": [[], 1], "listed": {"red": 1}});
    let schema: Schema = Schema::new_from_serde_value(
        &json!({"properties": {
            "union": union,
            "list": {"type": "array", "items": union},
            "listed": {"enum": [{"red": 1}, 2], "anyOf": [{"type": "string"}, {}]}
        }}),
        &settings,
    )
    .expect("parses");
    let (compiled, types): CompiledEntries = compile_types(&schema, &[&["#"]]).expect("compiles");
    let expected: Vec<Option<u32>> = vec![Some(1); 3];
    let actual: Vec<Option<u32>> = recorded(&compiled, &types[0], &instance)
        .expect("valid")
        .into_iter()
        .map(|(_, choice)| choice.map(|(branch, _)| branch))
        .collect();
    assert_eq!(expected, actual);
}

/// The missing name comes last, and the member before it holds many objects.
#[test]
fn an_object_that_lacks_a_name_is_rejected_before_its_members_are_read() {
    let point: Value = json!({"type": "object", "properties": {"x": {"type": "integer"}}});
    let schema: CompiledSchema = compile(
        &json!({
            "required": ["points", "zone"],
            "properties": {"points": {"type": "array", "items": point}}
        }),
        &builder(),
    )
    .expect("compiles");
    let instance: Value = json!({"points": vec![json!({"x": 1}); 1000], "other": 1});
    let before: usize = NODES.with(std::cell::Cell::get);
    let valid: bool = schema.is_valid(&instance);
    let expected: (bool, usize) = (false, 1);
    let actual: (bool, usize) = (valid, NODES.with(std::cell::Cell::get) - before);
    assert_eq!(expected, actual);
}

/// Any of a recursive schema's values may nest too deep, which takes a look at all of them.
#[test]
fn a_recursive_schema_refuses_an_instance_without_reading_all_of_it() {
    let schema: Value = json!({
        "type": "object",
        "properties": {"a": {"$ref": "#"}},
        "required": ["a"],
        "additionalProperties": {"$ref": "#"}
    });
    let mut unevaluated: Value = schema.clone();
    unevaluated["unevaluatedProperties"] = json!(false);
    let items: Value = (0..20_000).map(|n| json!({"k": n, "v": [[n]]})).collect();
    let lacking: Value = json!({"b": items});
    let inside: Value = json!({"a": {"a": 1}, "b": items});
    for schema in [
        json!({"$ref": "#/$defs/node", "$defs": {"node": schema}}),
        json!({"allOf": [schema, {"required": ["c"]}]}),
        schema,
        unevaluated,
    ] {
        let schema: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        for instance in [&items, &lacking, &inside] {
            let before: usize = LOOKS.with(std::cell::Cell::get);
            let expected: ([bool; 3], bool) = ([false; 3], true);
            let actual: [bool; 3] = [
                schema.is_valid(instance),
                schema.validate(instance).is_ok(),
                schema.iter_errors(instance).next().is_none(),
            ];
            let looked: usize = LOOKS.with(std::cell::Cell::get) - before;
            assert_eq!(expected, (actual, looked < 100), "{looked} values");
        }
    }
}

/// A binary tree of `levels` objects under each other.
fn tree(levels: usize) -> Value {
    let mut tree: Value = json!({"n": 1});
    for _ in 1..levels {
        tree = json!({"a": tree, "b": tree});
    }
    tree
}

/// The values of a large instance do not stay in the processor's cache, so reading all of them
/// before the evaluation takes longer than the plan saves.
#[test]
fn a_large_instance_of_a_recursive_schema_is_not_read_twice() {
    let schema: Value = json!({
        "type": ["object", "integer"],
        "properties": {"a": {"$ref": "#"}},
        "additionalProperties": {"$ref": "#"}
    });
    let schema: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    let instance: Value = tree(15);
    let before: usize = LOOKS.with(std::cell::Cell::get);
    let valid: [bool; 2] = [
        schema.is_valid(&instance),
        schema.validate(&instance).is_ok(),
    ];
    let looked: usize = LOOKS.with(std::cell::Cell::get) - before;
    let expected: ([bool; 2], bool) = ([true; 2], true);
    assert_eq!(
        expected,
        (valid, looked <= 2 * MOST_LOOKED),
        "{looked} values"
    );
}

/// The plan drops what cannot change a verdict, but the evaluator goes there and reaches the depth
/// limit.
#[test]
fn a_branch_that_cannot_matter_still_reaches_the_depth_limit() {
    let node: Value = json!({"properties": {"a": {"$ref": "#/$defs/node"}}});
    let mut deep: Value = json!(1);
    for _ in 0..40 {
        deep = json!({"a": deep});
    }
    let instance: Value = json!({"a": deep, "b": 1});
    for beside in [
        json!({"anyOf": [{"$ref": "#/$defs/node"}, true]}),
        json!({"allOf": [{"anyOf": [{"$ref": "#/$defs/node"}, true]}]}),
        json!({"dependentSchemas": {"b": {"$ref": "#/$defs/node"}}}),
        json!({"allOf": [{"$dynamicRef": "#node"}]}),
        json!({"properties": {"a": {"$dynamicRef": "#node"}}}),
        json!({"patternProperties": {"^a": {"$ref": "#/$defs/node"}}}),
        json!({"additionalProperties": {"$ref": "#/$defs/node"}}),
    ] {
        let mut schema: Value = beside;
        schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
        schema["$defs"] = json!({"node": node, "anchor": {
            "$dynamicAnchor": "node", "$ref": "#/$defs/node"
        }});
        schema["type"] = json!("object");
        let limited: CompiledSchemaBuilder = builder().max_depth(Some(30));
        let mut with: CompiledSchema = compile(&schema, &limited).expect("compiles");
        let mut without: CompiledSchema = compile(&schema, &limited).expect("compiles");
        without.plan = None;
        let expected: Answers = answers(&mut without, &instance);
        let actual: Answers = answers(&mut with, &instance);
        assert_eq!(expected, actual, "{schema}");
        assert!(!actual.valid, "{schema}");
    }
}

/// The deepest instance that asks the plan, and the ones around it: the limit is met by values that
/// each take the longest way through the schema, and by the name in the last of them.
#[test]
fn an_instance_at_the_depth_limit_gives_the_evaluators_answers() {
    let in_object = |value: Value| json!({"a": value});
    let in_array = |value: Value| json!([value]);
    let in_both = |value: Value| json!({"a": [value]});
    let shapes: [(Value, &dyn Fn(Value) -> Value); 5] = [
        (
            json!({
                "propertyNames": {"allOf": [{"allOf": [{"maxLength": 9}]}]},
                "allOf": [{"properties": {"a": {"$ref": "#"}}}]
            }),
            &in_object,
        ),
        (json!({"additionalProperties": {"$ref": "#"}}), &in_object),
        (json!({"items": {"$ref": "#"}}), &in_array),
        (
            json!({
                "$ref": "#/$defs/x",
                "$defs": {
                    "x": {"$ref": "#/$defs/y"},
                    "y": {"allOf": [{"$ref": "#/$defs/z"}]},
                    "z": {"properties": {"a": {"$ref": "#"}}}
                }
            }),
            &in_object,
        ),
        (
            json!({
                "properties": {"a": {"$ref": "#/$defs/list"}},
                "$defs": {"list": {"items": {"anyOf": [{"type": "null"}, {"$ref": "#"}]}}}
            }),
            &in_both,
        ),
    ];
    for (schema, nest) in shapes {
        for depth in 1..40 {
            let limited: CompiledSchemaBuilder = builder().max_depth(Some(depth));
            let mut with: CompiledSchema = compile(&schema, &limited).expect("compiles");
            let mut without: CompiledSchema = compile(&schema, &limited).expect("compiles");
            without.plan = None;
            let mut instance: Value = json!(1);
            for _ in 0..=depth {
                instance = nest(instance);
                let expected: Answers = answers(&mut without, &instance);
                let actual: Answers = answers(&mut with, &instance);
                assert_eq!(expected, actual, "limit {depth} on {instance}");
            }
        }
    }
}

/// The instances around the greatest number of values, and of nested ones, that ask the plan.
#[test]
fn an_instance_around_the_size_the_plan_takes_gives_the_evaluators_answers() {
    let schema: Value = json!({
        "type": ["object", "array", "integer"],
        "properties": {"a": {"$ref": "#"}},
        "items": {"$ref": "#"}
    });
    let chain = |levels: usize| (0..levels).fold(json!(1), |value, _| json!({"a": value}));
    let bad = |levels: usize| (0..levels).fold(json!("x"), |value, _| json!({"a": value}));
    let instances: Vec<Value> = (MOST_NESTED - 2..MOST_NESTED + 3)
        .flat_map(|levels| [chain(levels), bad(levels)])
        .chain((MOST_LOOKED - 2..MOST_LOOKED + 3).flat_map(|n| {
            let mut last: Vec<Value> = vec![json!(1); n];
            last[n - 1] = json!("x");
            [vec![json!(1); n].into(), last.into()]
        }))
        .collect();
    let with: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    let mut without: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    without.plan = None;
    for instance in instances {
        let [expected, actual]: [(bool, ValidationResult); 2] = [&without, &with]
            .map(|schema| (schema.is_valid(&instance), schema.validate(&instance)));
        assert_eq!(expected, actual);
    }
}

/// The answers with the plan and without it on an object that fails in every way, at an error limit
/// that cuts its errors at each place in turn.
fn compare_limits_on_a_closed_object(required: &str) {
    let schema: Value = json!({
        "properties": {"a": {"type": "string"}, "b": {"type": "string"}, "c": {"type": "string"}},
        "required": [required],
        "additionalProperties": false
    });
    let instance: Value = json!({"0": 0, "a": 1, "a1": 1, "b": 2, "b1": 2});
    for limit in 1..8 {
        let limited: CompiledSchemaBuilder = builder().error_limit(NonZeroUsize::new(limit));
        let mut with: CompiledSchema = compile(&schema, &limited).expect("compiles");
        let mut without: CompiledSchema = compile(&schema, &limited).expect("compiles");
        without.plan = None;
        let expected: Answers = answers(&mut without, &instance);
        let actual: Answers = answers(&mut with, &instance);
        assert_eq!(expected, actual, "limit {limit}");
    }
}

/// The errors found when the limit ends the walk over a closed object are not the evaluator's first
/// ones.
#[test]
fn the_error_limit_gives_the_first_errors_of_a_closed_object() {
    compare_limits_on_a_closed_object("d");
}

/// The walk itself finds that a name in `properties` is missing, and reports it last.
#[test]
fn the_error_limit_gives_the_first_errors_of_a_closed_object_that_lacks_a_listed_name() {
    compare_limits_on_a_closed_object("c");
}

/// The evaluator walks a closed object in the order of its members, though it lists no more names
/// than the object has members, and an open one or one with patterns by the names.
#[test]
fn the_errors_of_unsorted_members_come_in_the_evaluators_order() {
    let instance: Loose<true> = Loose::Record(Members(
        ["b", "a", "d", "c"]
            .map(|name| (name.to_owned(), Loose::Scalar(Value::Null)))
            .into(),
    ));
    let names: Value = json!({"a": {"type": "string"}, "b": {"type": "string"}});
    for schema in [
        json!({"properties": names, "additionalProperties": false}),
        json!({"properties": names, "additionalProperties": false, "required": ["a", "e"]}),
        json!({"properties": names, "additionalProperties": {"type": "string"}}),
        json!({"properties": names, "patternProperties": {"d": {"type": "string"}},
               "additionalProperties": false}),
        json!({"properties": names, "patternProperties": {"d": {"type": "string"}}}),
        json!({"properties": names}),
    ] {
        for limit in 1..8 {
            let limited: CompiledSchemaBuilder = builder().error_limit(NonZeroUsize::new(limit));
            let mut with: CompiledSchema = compile(&schema, &limited).expect("compiles");
            let mut without: CompiledSchema = compile(&schema, &limited).expect("compiles");
            without.plan = None;
            let expected: Answers = answers(&mut without, &instance);
            let actual: Answers = answers(&mut with, &instance);
            assert_eq!(expected, actual, "limit {limit}: {schema}");
        }
    }
}

/// Every union could copy the strings that all of them refer to.
#[test]
fn unions_that_share_a_long_string_do_not_each_copy_it() {
    let long: String = "x".repeat(100_000);
    for shared in [json!({"const": long}), json!({"enum": [long, "y"]})] {
        let properties: Map<String, Value> = (0..50)
            .map(|n| {
                let union: Value =
                    json!({"anyOf": [{"$ref": "#/$defs/shared"}, {"const": format!("own {n}")}]});
                (format!("n{n}"), union)
            })
            .collect();
        let schema: Value = json!({"properties": properties, "$defs": {"shared": shared}});
        let compiled: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        let plan: &Plan = compiled.plan.as_ref().expect("has a plan");
        let copied: usize = plan.copied_bytes();
        assert!(copied < long.len(), "{copied} bytes");
    }
}

/// Repeating the evaluation without the plan doubles the time of an instance with many errors.
#[test]
fn the_error_limit_on_open_objects_does_not_repeat_the_evaluation() {
    let schema: Value = json!({"items": {
        "properties": {"a": {"type": "string"}, "b": {"type": "string"}}
    }});
    let limited: CompiledSchemaBuilder = builder().error_limit(NonZeroUsize::new(3));
    let schema: CompiledSchema = compile(&schema, &limited).expect("compiles");
    let instance: Value = json!([{"a": 1, "b": 2}, {"a": 1, "b": 2}, {"a": 1, "b": 2}]);
    let before: usize = EVALUATIONS.with(std::cell::Cell::get);
    let errors: usize = schema.validate(&instance).expect_err("invalid").len();
    let evaluations: usize = EVALUATIONS.with(std::cell::Cell::get) - before;
    let expected: (usize, usize) = (4, 1);
    let actual: (usize, usize) = (errors, evaluations);
    assert_eq!(expected, actual);
}

/// Large enough for verdicts to be remembered, which small instances never reach.
#[test]
fn large_instances_give_the_evaluators_answers() {
    let schemas: [Value; 4] = [
        json!({
            "type": ["object", "array", "string", "number", "boolean", "null"],
            "properties": {"a": {"$ref": "#"}, "b": {"$ref": "#"}, "kind": {"type": "string"}},
            "additionalProperties": {"$ref": "#"},
            "items": {"$ref": "#"}
        }),
        json!({
            "oneOf": [
                {"type": "object", "properties": {"kind": {"type": "integer"}},
                 "additionalProperties": {"$ref": "#"}},
                {"type": "object", "required": ["a", "kind"],
                 "additionalProperties": {"$ref": "#"}},
                {"type": "array", "items": {"$ref": "#"}},
                {"type": ["string", "number", "boolean", "null"]}
            ]
        }),
        json!({
            "propertyNames": {"maxLength": 24, "not": {"const": "x-one"}},
            "additionalProperties": {"anyOf": [
                {"type": "object", "$ref": "#"},
                {"type": "array", "items": {"$ref": "#"}},
                {"enum": ["a", "b", 1, 2, null, true]}
            ]}
        }),
        json!({
            "allOf": [{"type": ["object", "array", "string", "number", "null"]}],
            "properties": {"a": {"$ref": "#"}, "b": {"$ref": "#"}},
            "patternProperties": {"^k|^n": {"$ref": "#"}},
            "items": {"$ref": "#"}
        }),
    ];
    let random: &mut Random = &mut Random(0x9E37_79B9_7F4A_7C15);
    for schema in schemas {
        let with: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        let mut without: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        without.plan = None;
        for _ in 0..4 {
            let instance: Value = (0..150)
                .map(|n| (format!("n{n}"), value(random, 4)))
                .collect::<Map<String, Value>>()
                .into();
            // Not every way to ask: the output formats repeat the instance at each level.
            let [expected, actual]: [(bool, ValidationResult); 2] = [&without, &with]
                .map(|schema| (schema.is_valid(&instance), schema.validate(&instance)));
            assert_eq!(expected, actual, "{schema}\non {instance}");
        }
    }
}

/// One schema keeps its table and the other has too many pairs of a name and a pattern for one.
#[test]
fn many_names_under_many_patterns_give_the_evaluators_answers() {
    for names in [30, 60] {
        let properties: Map<String, Value> = (0..names)
            .map(|n| (format!("n{n}"), json!({"type": "integer"})))
            .collect();
        let patterns: Map<String, Value> = (0..30)
            .map(|n| (format!("{n}$"), json!({"minimum": n})))
            .collect();
        let schema: Value = json!({
            "properties": properties, "patternProperties": patterns,
            "additionalProperties": false, "required": ["n1"]
        });
        let mut with: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        let mut without: CompiledSchema = compile(&schema, &builder()).expect("compiles");
        without.plan = None;
        let valid: Map<String, Value> = (0..30).map(|n| (format!("n{n}"), json!(n))).collect();
        for instance in [
            Value::from(valid),
            json!({"n1": "one", "n2": 1, "n12": 3, "n": 0, "x5": 4}),
        ] {
            let expected: Answers = answers(&mut without, &instance);
            let actual: Answers = answers(&mut with, &instance);
            assert_eq!(expected, actual, "{schema}\non {instance}");
        }
    }
}
