//! Compares the plan with the evaluator: every result must be the one the evaluator gives when it
//! asks the plan nothing.

use super::compiled::{CompiledEntries, Keyword, NodeId, RegexId};
use super::eval::{EVALUATIONS, LOOKS, NODES, UnionChoice, UnionChoices, choice_key};
use super::plan::{MOST_LOOKED, MOST_NESTED, Plan};
use super::{
    CoerceTypes, CompiledSchema, CompiledSchemaBuilder, CustomKeyword, Instance, InstanceObject,
    InstanceRef, Output, OutputFormat, RemoveAdditional, ValidationError, ValidationErrorKind,
    ValidationResult,
};
use crate::json_schema::{
    FormatMode, JsonSchemaSettings, Registry, RegistryBuilder, Schema, Scope,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::HashSet;
use std::num::NonZeroUsize;

/// A deterministic xorshift generator, so a failure is reproducible, and the position in [`DRAFTS`]
/// of the draft it writes schemas in.
struct Random {
    state: u64,
    draft: usize,
}

impl Random {
    fn new(state: u64) -> Self {
        Random { state, draft: 0 }
    }

    fn below(&mut self, n: usize) -> usize {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        usize::try_from((self.state >> 11) % n as u64).expect("less than n")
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

/// Positions in [`DRAFTS`].
const DRAFT2: usize = 2;
const DRAFT3: usize = 3;
const DRAFT4: usize = 4;
const DRAFT5: usize = 5;
const DRAFT7: usize = 7;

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

const WORDS: [&str; 10] = [
    "a",
    "b",
    "red",
    "a_much_longer_member_name",
    "",
    "\u{e9}\u{e9}\u{e9}",
    "2020-01-31",
    "08:30:06",
    "127.0.0.1",
    "a b",
];

/// Formats of every draft, of a user, and of nobody: which of them check depends on the draft.
const FORMATS: [&str; 20] = [
    "date",
    "date",
    "short",
    "short",
    "small",
    "small",
    "time",
    "color",
    "regex",
    "phone",
    "utc-millisec",
    "image/png",
    "ip-address",
    "ipv4",
    "host-name",
    "hostname",
    "uri",
    "uriref",
    "uri-reference",
    "unknown",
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
        8 if random.draft <= DRAFT5 => {
            schema.insert("minimum".into(), bound(random));
            ("exclusiveMinimum", json!(random.below(4) != 0))
        }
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
        13 => ("format", json!(random.pick(&FORMATS))),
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

/// Adds one keyword of drafts 0 to 3 that applies no subschema.
fn early_assertion(random: &mut Random, schema: &mut Map<String, Value>) {
    let draft: usize = random.draft;
    let (keyword, value): (&str, Value) = match random.below(18) {
        0..=2 => ("type", a_type(random)),
        3 => ("type", json!("integer")),
        4 => ("enum", json!([value(random, 1), "a", 1])),
        5 | 6 => {
            let (keyword, old, new): (&str, &str, &str) = random.pick(&[
                ("minimum", "minimumCanEqual", "exclusiveMinimum"),
                ("maximum", "maximumCanEqual", "exclusiveMaximum"),
            ]);
            let excludes: bool = random.below(3) != 0;
            if draft <= DRAFT2 {
                schema.insert(old.into(), json!(!excludes));
            } else {
                schema.insert(new.into(), json!(excludes));
            }
            (keyword, bound(random))
        }
        // Only the lenient setting reads these in draft 3, and the strict one refuses the last two.
        7 if draft == DRAFT3 => match random.below(12) {
            0..=3 => ("minProperties", json!(random.below(4))),
            4..=6 => ("maxProperties", json!(random.below(4))),
            7..=9 => ("multipleOf", json!(random.pick(&[2.0, 0.5, 1e10]))),
            10 => ("exclusiveMinimum", bound(random)),
            _ => ("required", json!([random.pick(&NAMES)])),
        },
        7 => ("maxDecimal", json!(random.below(3))),
        8 => ("divisibleBy", json!(random.pick(&[2.0, 0.5, 1e10]))),
        9 => ("minLength", json!(random.below(5))),
        10 => ("maxLength", json!(random.below(5))),
        11 => ("pattern", json!(random.pick(&["^a", "^[a-z_]+$"]))),
        12 => ("format", json!(random.pick(&FORMATS))),
        13 => ("minItems", json!(random.below(3))),
        14 => ("maxItems", json!(random.below(3))),
        15 => ("uniqueItems", json!(true)),
        16 => ("disallow", a_type(random)),
        _ => ("atMost", json!(random.below(4))),
    };
    schema.insert(keyword.into(), value);
}

/// A schema of drafts 0 to 3.
fn early_schema(random: &mut Random, depth: usize) -> Value {
    let draft: usize = random.draft;
    let mut schema: Map<String, Value> = Map::new();
    for _ in 0..=random.below(4) {
        if depth == 0 {
            early_assertion(random, &mut schema);
            continue;
        }
        let below: usize = depth - 1;
        let (keyword, value): (&str, Value) = match random.below(20) {
            0..=4 => ("properties", named(random, below)),
            5 => ("additionalProperties", json!(false)),
            6 => ("additionalProperties", member(random, below)),
            7 => ("items", early_schema(random, below)),
            8 => {
                // What the items past the tuple follow.
                let rest: &str = if draft <= DRAFT2 {
                    "additionalProperties"
                } else {
                    "additionalItems"
                };
                schema.insert(rest.into(), early_schema(random, below));
                ("items", list(random, below))
            }
            9 | 10 => {
                let mut types: Value = list(random, below);
                if let (Value::Array(types), Value::String(name)) = (&mut types, a_type(random)) {
                    types.push(json!(name));
                }
                ("type", types)
            }
            11 => ("extends", early_schema(random, below)),
            12 => ("extends", list(random, below)),
            13 if draft == DRAFT3 => ("disallow", list(random, below)),
            14 if draft == DRAFT3 => ("dependencies", named(random, below)),
            15 if draft == DRAFT3 => (
                "patternProperties",
                json!({random.pick(&["^a", "^x-", "e"]): early_schema(random, below)}),
            ),
            16 => ("$ref", reference(random)),
            // Only the lenient setting reads these in draft 3.
            17 if draft == DRAFT3 => (
                random.pick(&["anyOf", "oneOf", "allOf"]),
                list(random, below),
            ),
            18 if draft == DRAFT3 => ("not", early_schema(random, below)),
            _ => {
                early_assertion(random, &mut schema);
                continue;
            }
        };
        schema.insert(keyword.into(), value);
    }
    Value::Object(schema)
}

/// The schema of a member, which in drafts 0 to 3 says whether the member is required and in drafts
/// 0 to 2 what else its object must then have.
fn member(random: &mut Random, depth: usize) -> Value {
    let mut member: Value = schema(random, depth);
    if random.draft == DRAFT3 {
        if random.below(4) == 0 {
            member["required"] = json!(true);
        }
    } else if random.draft <= DRAFT2 {
        if random.below(4) != 0 {
            member["optional"] = json!(true);
        }
        match random.below(12) {
            0..=2 => member["requires"] = json!(random.pick(&NAMES)),
            3 => member["requires"] = schema(random, depth),
            4 => member["requires"] = json!({"$ref": reference(random)}),
            _ => {}
        }
    }
    member
}

fn named(random: &mut Random, depth: usize) -> Value {
    let members: Map<String, Value> = (0..=random.below(4))
        .map(|_| (random.pick(&NAMES).to_owned(), member(random, depth)))
        .collect();
    Value::Object(members)
}

/// The keyword that holds the definitions of `draft`.
fn definitions(draft: usize) -> &'static str {
    if draft <= DRAFT7 {
        "definitions"
    } else {
        "$defs"
    }
}

/// The reference to the definition `name` in a document of `draft`.
fn definition(draft: usize, name: &str) -> String {
    let (start, delimiter): (&str, &str) = match draft {
        0 | 1 => ("#", "."),
        2 => ("#", "/"),
        _ => ("#/", "/"),
    };
    format!("{start}{}{delimiter}{name}", definitions(draft))
}

/// A reference to the document, one of its definitions, or [`RESOURCE`].
fn reference(random: &mut Random) -> Value {
    match random.below(4) {
        0 => json!("#"),
        1 => json!(definition(random.draft, "a")),
        2 => json!(definition(random.draft, "b")),
        _ => json!(RESOURCE),
    }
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
    if random.draft <= DRAFT3 {
        return early_schema(random, depth);
    }
    if random.below(14) == 0 {
        let passes: bool = random.below(4) != 0;
        // Draft 6 brought boolean schemas.
        return match (random.draft <= DRAFT5, passes) {
            (false, passes) => json!(passes),
            (true, true) => json!({}),
            (true, false) => json!({"not": {}}),
        };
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
            14 | 15 => ("$ref", reference(random)),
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

/// A document of the draft of `random` whose definitions recurse, one of them by a dynamic
/// reference. The one that is a resource may be of another draft.
fn document(random: &mut Random) -> Value {
    let draft: usize = random.draft;
    let Value::Object(mut root) = schema(random, 2) else {
        return json!({"$schema": DRAFTS[draft]});
    };
    let mut a: Value = schema(random, 1);
    if let Value::Object(a) = &mut a
        && random.below(3) == 0
    {
        a.insert("$dynamicAnchor".into(), json!("node"));
    }
    let b: Value = schema(random, 1);
    if random.below(3) == 0 {
        random.draft = random.below(DRAFTS.len());
    }
    let mut resource: Value = json!({"properties": {"a": schema(random, 1), "b": {"$ref": "#"}}});
    if let Value::Object(more) = schema(random, 1) {
        for (keyword, value) in more {
            resource[keyword] = value;
        }
    }
    // Its own `#` and definitions are others than the root's.
    resource[definitions(random.draft)] = json!({"a": schema(random, 0), "b": schema(random, 0)});
    let id: &str = if random.draft <= DRAFT5 { "id" } else { "$id" };
    resource[id] = json!(RESOURCE);
    if random.draft != draft {
        resource["$schema"] = json!(DRAFTS[random.draft]);
    }
    random.draft = draft;
    for anchored in [&mut root, resource.as_object_mut().expect("an object")] {
        if random.below(2) == 0 {
            anchored.insert("$recursiveAnchor".into(), json!(true));
        }
    }
    root.insert("$schema".into(), json!(DRAFTS[draft]));
    root.insert(
        definitions(draft).into(),
        json!({"a": a, "b": b, "resource": resource}),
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
    compile_as(schema, false, builder)
}

/// [`compile`], with or without the lenient draft 3 keywords.
fn compile_as(
    schema: &Value,
    lenient: bool,
    builder: &CompiledSchemaBuilder,
) -> Option<CompiledSchema> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .lenient_draft3_keywords(lenient)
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
    valid_at: bool,
    at: Vec<ValidationError>,
    first: Vec<ValidationError>,
    limited: Vec<ValidationError>,
    iterated: Vec<ValidationError>,
    /// Not for a schema with a `requires` that asks for a schema: an output names a wrong keyword
    /// location for what is under it (<https://github.com/goddtriffin/json-schema-rs/issues/918>),
    /// which the trace's own check in the tests refuses.
    outputs: Option<[Output; 3]>,
}

fn answers<I: Instance>(schema: &mut CompiledSchema, instance: &I) -> Answers {
    let valid: bool = schema.is_valid(instance);
    let all: Vec<ValidationError> = schema.validate(instance).err().unwrap_or_default();
    let nodes: [NodeId; 2] = [schema.root, NodeId::from_index(0)];
    let valid_at: bool = schema.is_valid_at(&nodes, instance);
    let at: Vec<ValidationError> = schema
        .validate_at(&nodes, instance)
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
        valid_at,
        at,
        first,
        limited,
        iterated: schema.iter_errors(instance).collect(),
        outputs: (!schema.requires_schemas).then(|| {
            [
                OutputFormat::Basic,
                OutputFormat::Detailed,
                OutputFormat::Verbose,
            ]
            .map(|format| schema.evaluate(instance, format))
        }),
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
    /// Those of each of the [`DRAFTS`].
    schemas: [usize; DRAFTS.len()],
    planned: [usize; DRAFTS.len()],
    /// The documents of draft 3 read with the lenient keywords, which are not in the counts above.
    lenient: usize,
    lenient_planned: usize,
    instances: usize,
    valid: usize,
}

/// Compares the answers of random schemas of every draft about random instances, with and without
/// the plan, for the seeds of `seeds`. Those of draft 3 are read leniently too.
fn compare(seeds: std::ops::Range<u64>) -> Tally {
    let mut tally: Tally = Tally::default();
    for seed in seeds {
        let random: &mut Random = &mut Random::new((seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        random.draft = random.below(DRAFTS.len());
        let document: Value = document(random);
        let builder: CompiledSchemaBuilder = match random.below(6) {
            0 => builder().max_depth(Some(1 + random.below(24))),
            1 => builder().error_limit(NonZeroUsize::new(1 + random.below(5))),
            _ => builder(),
        };
        let builder: CompiledSchemaBuilder = changing(random, builder);
        compare_document(random, seed, (&document, false), &builder, &mut tally);
        if random.draft == DRAFT3 {
            compare_document(random, seed, (&document, true), &builder, &mut tally);
        }
    }
    tally
}

/// [`compare`] for one document, read with or without the lenient draft 3 keywords.
fn compare_document(
    random: &mut Random,
    seed: u64,
    (document, lenient): (&Value, bool),
    builder: &CompiledSchemaBuilder,
    tally: &mut Tally,
) {
    let Some(mut with) = compile_as(document, lenient, builder) else {
        return;
    };
    let mut without: CompiledSchema =
        compile_as(document, lenient, builder).expect("compiles again");
    without.plan = None;
    // As when `serde_json`'s `preserve_order` keeps maps in insertion order.
    let sorted: bool = random.below(4) != 0;
    for schema in [&mut with, &mut without] {
        schema.sorted_maps &= sorted;
    }
    let (schemas, planned): (&mut usize, &mut usize) = if lenient {
        (&mut tally.lenient, &mut tally.lenient_planned)
    } else {
        (
            &mut tally.schemas[random.draft],
            &mut tally.planned[random.draft],
        )
    };
    *schemas += 1;
    *planned += usize::from(with.plan.is_some());
    for _ in 0..12 {
        let instance: Value = value(random, 4);
        let expected: Answers = answers(&mut without, &instance);
        let actual: Answers = answers(&mut with, &instance);
        assert_eq!(
            expected, actual,
            "seed {seed}, lenient {lenient}: {document}\non {instance}"
        );
        tally.instances += 1;
        tally.valid += usize::from(actual.valid);
        let [expected, actual]: [(Value, Vec<ValidationError>); 2] =
            [&without, &with].map(|schema| changed(schema, &instance));
        assert_eq!(
            expected, actual,
            "seed {seed}, lenient {lenient}: {document}\non {instance}"
        );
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
            "seed {seed}, lenient {lenient}: {document}\non {unsorted:?}\nand {repeating:?}"
        );
    }
}

#[test]
fn random_schemas_give_the_evaluators_answers() {
    let tally: Tally = compare(0..2000);
    // Most must reach the plan, and the instances must not all fail.
    let expected: [bool; 3] = [true; 3];
    let actual: [bool; 3] = [
        tally.schemas.iter().all(|schemas| *schemas > 60) && tally.lenient > 60,
        std::iter::zip(tally.planned, tally.schemas).all(|(planned, all)| planned * 2 > all)
            && tally.lenient_planned * 2 > tally.lenient,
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
    let mut tally: ChoiceTally = ChoiceTally::default();
    for seed in seeds {
        let random: &mut Random = &mut Random::new((seed + 1).wrapping_mul(0xD1B5_4A32_D192_ED03));
        random.draft = random.below(DRAFTS.len());
        let (a, b): (String, String) =
            (definition(random.draft, "a"), definition(random.draft, "b"));
        let mut document: Value = document(random);
        // Most random documents have no union: half get one for a member.
        let has_union: bool = random.below(2) == 0;
        if has_union {
            let union: &str = if random.draft <= DRAFT3 {
                "type"
            } else {
                "anyOf"
            };
            document["properties"] = json!({"a": {"$ref": a}, "b": {
                union: [schema(random, 1), {"$ref": b}, schema(random, 2)]
            }});
            if random.draft <= DRAFT2 {
                document["properties"]["b"]["optional"] = json!(true);
            }
        }
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(random.draft == DRAFT3 && random.below(2) == 0)
            .build();
        let Ok(schema) = Schema::new_from_serde_value(&document, &settings) else {
            continue;
        };
        let uris: [&[&str]; 3] = [&["#"], &["#", &a], &[&b]];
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

/// The schema of a `requires` is entered deeper than the one that holds it: each `$ref` and
/// `extends` on the way is a level, and so are two more. The plan must be refused where that
/// reaches the limit, in a schema with or without a loop.
#[test]
fn nested_requires_at_the_depth_limit_give_the_evaluators_answers() {
    /// Gives the schema of `a` with the `requires` in it, and what `definitions` holds of it.
    type Way<'a> = &'a dyn Fn(usize, Value) -> (Value, Option<Value>);
    let inline =
        |_: usize, requires: Value| (json!({"optional": true, "requires": requires}), None);
    let extended = |_: usize, requires: Value| {
        let base: Value = json!({"extends": {"requires": requires}});
        (json!({"optional": true, "extends": base}), None)
    };
    let referred = |level: usize, requires: Value| {
        (
            json!({"$ref": format!("#definitions/{level}")}),
            Some(json!({"optional": true, "extends": {"requires": requires}})),
        )
    };
    let ways: [Way<'_>; 3] = [&inline, &extended, &referred];
    for (way, member) in ways.into_iter().enumerate() {
        for recursive in [false, true] {
            let mut definitions: Map<String, Value> = Map::new();
            let mut schema: Value =
                json!({"properties": {"b": {"type": "string", "optional": true}}});
            for level in 0..3 {
                let (a, definition): (Value, Option<Value>) = member(level, schema);
                definitions.extend(definition.map(|definition| (level.to_string(), definition)));
                schema = json!({"properties": {"a": a}});
            }
            if recursive {
                schema["properties"]["next"] = json!({"optional": true, "extends": {"$ref": "#"}});
            }
            schema["$schema"] = json!("http://json-schema.org/draft-02/schema#");
            schema["definitions"] = Value::Object(definitions);
            let flat: Value = json!({"a": 1, "b": "x"});
            let nested: Value = json!({"a": 1, "b": "x", "next": {"a": 1, "b": 2, "next": flat}});
            let mut planned: usize = 0;
            let mut limited: usize = 0;
            for depth in 1..=80 {
                let builder: CompiledSchemaBuilder = builder().max_depth(Some(depth));
                let with: Option<CompiledSchema> = compile(&schema, &builder);
                let without: Option<CompiledSchema> = compile(&schema, &builder);
                assert_eq!(without.is_some(), with.is_some(), "limit {depth}: {schema}");
                let (Some(mut with), Some(mut without)) = (with, without) else {
                    continue;
                };
                planned += usize::from(with.plan.is_some());
                without.plan = None;
                for instance in [&flat, &nested] {
                    let expected: Answers = answers(&mut without, instance);
                    let actual: Answers = answers(&mut with, instance);
                    assert_eq!(expected, actual, "limit {depth}: {schema}\non {instance}");
                    limited += usize::from(expected.all.iter().any(|error| {
                        matches!(error.kind(), ValidationErrorKind::DepthLimitExceeded { .. })
                    }));
                }
            }
            let expected: [bool; 2] = [true; 2];
            let actual: [bool; 2] = [planned > 0, limited > 0];
            assert_eq!(
                expected, actual,
                "way {way}, recursive {recursive}: {schema}"
            );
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
    let random: &mut Random = &mut Random::new(0x9E37_79B9_7F4A_7C15);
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

/// What `schema`, of the draft at `draft` in [`DRAFTS`], says of each instance: with a plan, and as
/// the evaluator alone does in every way there is to ask.
fn planned_verdicts(draft: usize, schema: &Value, instances: &[Value]) -> Vec<bool> {
    let mut schema: Value = schema.clone();
    schema["$schema"] = json!(DRAFTS[draft]);
    let mut with: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    let mut without: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    assert!(with.plan.is_some(), "{schema}");
    without.plan = None;
    instances
        .iter()
        .map(|instance: &Value| {
            let expected: Answers = answers(&mut without, instance);
            let actual: Answers = answers(&mut with, instance);
            assert_eq!(expected, actual, "{schema}\n{instance}");
            actual.valid
        })
        .collect()
}

#[test]
fn a_float_without_a_fraction_is_an_integer_from_draft_5_on() {
    let schema: Value = json!({"properties": {"a": {"type": "integer"}}});
    let expected: Vec<Vec<bool>> = (0..DRAFTS.len())
        .map(|draft: usize| vec![true, draft >= DRAFT5, false])
        .collect();
    let actual: Vec<Vec<bool>> = (0..DRAFTS.len())
        .map(|draft: usize| {
            let instances: [Value; 3] = [json!({"a": 1}), json!({"a": 1.0}), json!({"a": 1.5})];
            planned_verdicts(draft, &schema, &instances)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_bounds_of_drafts_0_to_2_are_checked_with_a_plan() {
    let schema: Value = json!({"properties": {"a": {
        "type": "number", "minimum": 1, "minimumCanEqual": false, "maximum": 3,
        "maximumCanEqual": false
    }}});
    let instances: [Value; 4] = [
        json!({"a": 1}),
        json!({"a": 2}),
        json!({"a": 3}),
        json!({"a": 2.999}),
    ];
    let expected: [Vec<bool>; 3] = std::array::from_fn(|_| vec![false, true, false, true]);
    let actual: [Vec<bool>; 3] =
        std::array::from_fn(|draft: usize| planned_verdicts(draft, &schema, &instances));
    assert_eq!(expected, actual);
}

#[test]
fn a_member_that_requires_another_by_name_is_checked_with_a_plan() {
    let schema: Value = json!({"properties": {
        "a": {"optional": true, "requires": "b"}, "b": {"optional": true}
    }});
    let instances: [Value; 4] = [
        json!({}),
        json!({"a": 1}),
        json!({"b": 1}),
        json!({"a": 1, "b": 1}),
    ];
    let expected: [Vec<bool>; 3] = std::array::from_fn(|_| vec![true, false, true, true]);
    let actual: [Vec<bool>; 3] =
        std::array::from_fn(|draft: usize| planned_verdicts(draft, &schema, &instances));
    assert_eq!(expected, actual);
}

/// A check that waits for its own outcome is neither passed nor failed, so it is an error in every
/// way there is to ask. Such a loop stays at one object, so its schema has no plan, and the
/// evaluator alone must give the error.
#[test]
fn a_requires_without_an_answer_is_reported_in_every_way() {
    let root: &str = "http://example.test/root";
    let other: &str = "http://example.test/other";
    let schema: Value = json!({
        "$schema": DRAFTS[DRAFT2],
        "id": root,
        "properties": {
            "a": {"optional": true, "requires": {"$ref": other}},
            "b": {"optional": true, "type": "object", "properties": {"c": {"type": "string"}}}
        },
        "definitions": {"other": {
            "$schema": DRAFTS[DRAFT4], "id": other, "not": {"$ref": root}
        }}
    });
    let mut compiled: CompiledSchema = compile(&schema, &builder()).expect("compiles");
    assert!(compiled.plan.is_none(), "{schema}");
    for (instance, valid) in [
        (json!({"a": 1}), false),
        (json!({"a": 1, "b": {"c": "x"}}), false),
        (json!({"b": {"c": "x"}}), true),
    ] {
        let given: Answers = answers(&mut compiled, &instance);
        let undecidable = |errors: &[ValidationError]| {
            errors.iter().any(|error| {
                matches!(
                    error.kind(),
                    ValidationErrorKind::UndecidableRequires { .. }
                )
            })
        };
        let expected: ([bool; 2], [bool; 5]) = ([valid; 2], [!valid; 5]);
        let actual: ([bool; 2], [bool; 5]) = (
            [given.valid, given.valid_at],
            [
                &given.all,
                &given.at,
                &given.first,
                &given.limited,
                &given.iterated,
            ]
            .map(|errors| undecidable(errors)),
        );
        assert_eq!(expected, actual, "{instance}");
    }
}

/// The evaluator decides what leads to a `requires` with a schema, and the plan the members beside
/// it.
#[test]
fn a_requires_without_a_loop_is_checked_beside_members_with_a_plan() {
    let holder: &str = "http://example.test/holder";
    let union: &str = "http://example.test/union";
    let planned: Value = json!({
        "type": "object", "properties": {"d": {"type": "string", "optional": true}}
    });
    let schema: Value = json!({
        "properties": {
            "ref": {"$ref": holder},
            "not": {"not": {"$ref": holder}},
            "union": {"$ref": union},
            "planned": planned
        },
        "definitions": {
            "holder": {
                "$schema": DRAFTS[DRAFT2],
                "id": holder,
                "properties": {
                    "a": {"optional": true, "requires": {"properties": {"b": {"type": "string"}}}},
                    "b": {"optional": true},
                    "c": {"optional": true, "extends": planned}
                }
            },
            "union": {
                "$schema": DRAFTS[DRAFT2], "id": union, "type": ["string", {"$ref": holder}]
            }
        }
    });
    let met: Value = json!({"a": 1, "b": "x", "c": {"d": "x"}});
    let cases: [(Value, bool); 14] = [
        (json!({"ref": met}), true),
        (json!({"ref": {"a": 1}}), false),
        (json!({"ref": {"a": 1, "b": 1}}), false),
        (json!({"ref": {"a": 1, "b": "x", "c": {"d": 1}}}), false),
        (json!({"not": met}), false),
        (json!({"not": {"a": 1}}), true),
        (json!({"not": {"c": {"d": 1}}}), true),
        (json!({"union": met}), true),
        (json!({"union": "x"}), true),
        (json!({"union": {"a": 1}}), false),
        // An object's keywords say nothing of other values.
        (json!({"union": 1}), true),
        (json!({"planned": {"d": 1}}), false),
        (
            json!({"ref": met, "not": {"a": 1}, "union": met, "planned": {"d": "x"}}),
            true,
        ),
        (
            json!({"ref": met, "not": met, "union": {"a": 1}, "planned": {"d": 1}}),
            false,
        ),
    ];
    let (instances, expected): (Vec<Value>, Vec<bool>) = cases.into_iter().unzip();
    let actual: Vec<bool> = planned_verdicts(DRAFT4, &schema, &instances);
    assert_eq!(expected, actual);
}
