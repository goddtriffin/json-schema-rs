//! Integration test: structs that flatten each other, as `Option<Box<_>>` fields. serde reads
//! each from what its ancestors leave of the map, so a struct nested below one that reads the
//! same key never sees it. The derived document holds a definition for each struct and the parts
//! they share, not a copy for each way through them, and the derive builds each once: the work
//! and the document grow linearly with the structs (issue 550, where they grew exponentially).
//! The agreement tests run each instance through serde (from its text, in every order of its
//! keys, accepted when every order reads) and through the derived schema, on every target the
//! validator reads, for the model (`schema()`) and the document (`to_value()`), with
//! `inline_subschemas` off and on, and in the `OpenAPI` 3.0 model, and check that every `$ref`
//! resolves.

use json_schema_rs::reverse_code_gen::derive_support::{FlattenedKeys, KeyWalk};
use json_schema_rs::{
    GeneratedSchema, JsonSchema, Registry, ReverseCodeGenResult, ReverseCodeGenSettings, Schema,
    SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::Cell;

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect, inline_subschemas: bool) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        inline_subschemas,
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Every order of `instance`'s keys, as JSON text (its values as `serde_json` writes them).
fn every_key_order(instance: &Value) -> Vec<String> {
    let Some(object) = instance.as_object() else {
        return vec![instance.to_string()];
    };
    let entries: Vec<(&String, &Value)> = object.iter().collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    let mut texts: Vec<String> = Vec::new();
    loop {
        let members: Vec<String> = order
            .iter()
            .map(|&index: &usize| {
                let (key, value): (&String, &Value) = entries[index];
                format!("{}:{value}", Value::String(key.clone()))
            })
            .collect();
        texts.push(format!("{{{}}}", members.join(",")));
        // The next permutation in lexicographic order, until the last.
        let Some(pivot) = (1..order.len())
            .rev()
            .find(|&at: &usize| order[at - 1] < order[at])
        else {
            return texts;
        };
        let swap: usize = (pivot..order.len())
            .rev()
            .find(|&at: &usize| order[at] > order[pivot - 1])
            .expect("a larger index after the pivot");
        order.swap(pivot - 1, swap);
        order[pivot..].reverse();
    }
}

/// Whether serde reads each instance into `T` in every order of its keys.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .all(|text: &String| serde_json::from_str::<T>(text).is_ok())
        })
        .collect()
}

/// For `inline_subschemas` off and on, each of `targets`' model and document: whether the
/// registry resolves every ref, then whether each instance is accepted.
fn schema_verdicts<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let mut verdicts: Vec<[Result<Vec<bool>, String>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for &target in targets {
            let generated: GeneratedSchema = generated::<T>(target, inline_subschemas);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            verdicts.push([&model, &document].map(|schema: &Schema| {
                Registry::new(schema).map_err(|errors| format!("{:?}", errors.into_vec()))?;
                Ok(instances
                    .iter()
                    .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                    .collect())
            }));
        }
    }
    verdicts
}

/// Whether the schema of `T` accepts exactly the instances serde reads in every key order, with
/// every ref resolved, on every target, model and document, `inline_subschemas` off and on, and
/// in the `OpenAPI` 3.0 model.
fn assert_agrees<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value]) {
    assert_schema_accepts::<T>(&serde_verdicts::<T>(instances), instances);
}

/// Whether the schema of `T` (as [`assert_agrees`] runs it) gives `verdicts` on `instances`.
fn assert_schema_accepts<T: ToJsonSchema>(verdicts: &[bool], instances: &[Value]) {
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(verdicts.to_vec()), Ok(verdicts.to_vec())]; 2 * EVERY_TARGET.len()];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> =
        schema_verdicts::<T>(&EVERY_TARGET, instances);
    assert_eq!(expected, actual);
    let openapi_30: Schema = Schema::from(
        generated::<T>(TargetDialect::OpenApi30, false)
            .schema()
            .clone(),
    );
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&openapi_30, instance).is_ok())
        .collect();
    assert_eq!(verdicts.to_vec(), actual);
}

/// Instances around the keys `a`, `b` and `c` and the `list` each struct reads: every set of
/// the three keys, with `list` absent, empty, holding a struct or something else, a key of the
/// wrong type and an unknown key.
fn instances() -> Vec<Value> {
    let mut instances: Vec<Value> = Vec::new();
    for keys in 0..8_u8 {
        for list in [
            None,
            Some(json!([])),
            Some(json!([{"b": 1, "list": []}])),
            Some(json!([{"a": 1}])),
            Some(json!("x")),
        ] {
            let mut instance: serde_json::Map<String, Value> = serde_json::Map::new();
            for (bit, key) in ["a", "b", "c"].into_iter().enumerate() {
                if keys & (1 << bit) != 0 {
                    instance.insert(key.to_string(), json!(1));
                }
            }
            if let Some(list) = list {
                instance.insert("list".to_string(), list);
            }
            instances.push(Value::Object(instance));
        }
    }
    instances.extend([
        json!({"a": "s", "b": 1, "list": []}),
        json!({"a": 1, "b": "s", "list": []}),
        json!({"a": 1, "list": [], "x": 1}),
        json!({"a": 1, "b": 1, "c": 1, "list": [], "x": 1}),
    ]);
    instances
}

/// The names of the 2020-12 document's definitions of `T`.
fn definitions<T: ToJsonSchema>() -> Vec<String> {
    generated::<T>(TargetDialect::Draft202012, false).to_value()["$defs"]
        .as_object()
        .map_or_else(Vec::new, |definitions: &serde_json::Map<String, Value>| {
            definitions.keys().cloned().collect()
        })
}

/// The length of the 2020-12 document of `T`, as text.
fn document_size<T: ToJsonSchema>() -> usize {
    generated::<T>(TargetDialect::Draft202012, false)
        .to_value()
        .to_string()
        .len()
}

thread_local! {
    /// The times the derive read [`Counted`]'s flattened schema and keys on this thread.
    static READS: Cell<usize> = const { Cell::new(0) };
}

/// A struct with no keys that counts the reads of it, flattened into each struct of a family so
/// a test can count the times the derive builds each.
#[derive(Deserialize)]
struct Counted {}

impl ToJsonSchema for Counted {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema::default())
    }

    fn json_schema_flattened(_generator: &mut SchemaGenerator) -> JsonSchema {
        READS.with(|reads: &Cell<usize>| reads.update(|reads: usize| reads + 1));
        JsonSchema {
            type_: Some(json_schema_rs::JsonType::Object.into()),
            ..JsonSchema::default()
        }
    }

    fn json_schema_flattened_keys(_visiting: &mut KeyWalk) -> FlattenedKeys {
        READS.with(|reads: &Cell<usize>| reads.update(|reads: usize| reads + 1));
        FlattenedKeys::NONE
    }
}

/// The reads of [`Counted`] the documents of `T` take, on every target, `inline_subschemas` off
/// and on.
fn reads<T: ToJsonSchema>() -> usize {
    READS.with(|reads: &Cell<usize>| reads.set(0));
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET {
            let _ = generated::<T>(target, inline_subschemas);
        }
    }
    READS.with(Cell::get)
}

/// Three structs that each flatten the other two and read a `list` of the next: the shape of issue 550.
mod three {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        list: Vec<Beta>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        list: Vec<Gamma>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        list: Vec<Alpha>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
    }
}

/// [`three`] without the `list`: no key they share keeps the nested structs from reading.
mod keys {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
    }
}

/// Eight structs that each flatten the other seven as `Option`s and share no key.
mod keys_8 {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S0 {
        k0: u8,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S1 {
        k1: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S2 {
        k2: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S3 {
        k3: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S4 {
        k4: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S5 {
        k5: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S6 {
        k6: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s7: Option<Box<S7>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct S7 {
        k7: u8,
        #[serde(flatten)]
        s0: Option<Box<S0>>,
        #[serde(flatten)]
        s1: Option<Box<S1>>,
        #[serde(flatten)]
        s2: Option<Box<S2>>,
        #[serde(flatten)]
        s3: Option<Box<S3>>,
        #[serde(flatten)]
        s4: Option<Box<S4>>,
        #[serde(flatten)]
        s5: Option<Box<S5>>,
        #[serde(flatten)]
        s6: Option<Box<S6>>,
    }
}

/// [`three`] where `Alpha` flattens `Beta` itself, not an `Option`: `Beta` nested in `Alpha` fails whenever it reads, as `Alpha` took `a`, so `Alpha` accepts nothing a nested `Beta` would read.
mod required {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        list: Vec<Beta>,
        #[serde(flatten)]
        beta: Box<Beta>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        list: Vec<Gamma>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        list: Vec<Alpha>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
    }
}

/// [`three`] where `Beta` denies unknown keys: it allows only its own and those the structs it flattens take.
mod denies {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        list: Vec<Beta>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        list: Vec<Gamma>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        list: Vec<Alpha>,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
    }
}

/// [`three`] with a [`Counted`] in each struct.
mod counted_3 {
    use super::{Counted, Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        list: Vec<Beta>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        list: Vec<Gamma>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        list: Vec<Alpha>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
    }
}

/// Six structs that each flatten the other five, with a [`Counted`] in each.
mod counted_6 {
    use super::{Counted, Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Alpha {
        a: u8,
        list: Vec<Beta>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
        #[serde(flatten)]
        delta: Option<Box<Delta>>,
        #[serde(flatten)]
        epsilon: Option<Box<Epsilon>>,
        #[serde(flatten)]
        zeta: Option<Box<Zeta>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Beta {
        b: u8,
        list: Vec<Gamma>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
        #[serde(flatten)]
        delta: Option<Box<Delta>>,
        #[serde(flatten)]
        epsilon: Option<Box<Epsilon>>,
        #[serde(flatten)]
        zeta: Option<Box<Zeta>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Gamma {
        c: u8,
        list: Vec<Delta>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        delta: Option<Box<Delta>>,
        #[serde(flatten)]
        epsilon: Option<Box<Epsilon>>,
        #[serde(flatten)]
        zeta: Option<Box<Zeta>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Delta {
        d: u8,
        list: Vec<Epsilon>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
        #[serde(flatten)]
        epsilon: Option<Box<Epsilon>>,
        #[serde(flatten)]
        zeta: Option<Box<Zeta>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Epsilon {
        e: u8,
        list: Vec<Zeta>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
        #[serde(flatten)]
        delta: Option<Box<Delta>>,
        #[serde(flatten)]
        zeta: Option<Box<Zeta>>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Zeta {
        f: u8,
        list: Vec<Alpha>,
        #[serde(flatten)]
        counted: Counted,
        #[serde(flatten)]
        alpha: Option<Box<Alpha>>,
        #[serde(flatten)]
        beta: Option<Box<Beta>>,
        #[serde(flatten)]
        gamma: Option<Box<Gamma>>,
        #[serde(flatten)]
        delta: Option<Box<Delta>>,
        #[serde(flatten)]
        epsilon: Option<Box<Epsilon>>,
    }
}

/// A struct and an enum that hold each other (`Cycle` and `Holder`), met twice in one walk of
/// keys: `Outer::First` holds `Cycle`, which holds `Holder`, which holds `Cycle` again; then
/// `Outer::Second` holds `Holder`, whose keys the walk read the first way. `Either` is an
/// externally tagged enum whose order of keys decides whether it reads.
mod met_again {
    use super::{Deserialize, ToJsonSchema};
    use serde_json::Value;
    use std::collections::BTreeMap;

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub enum Either {
        X(u8),
        Y(String),
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "k")]
    #[expect(dead_code)]
    pub enum Cycle {
        Again(Box<Holder>),
        Leaf {
            #[serde(flatten)]
            either: Either,
        },
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Holder {
        #[serde(flatten)]
        cycle: Box<Cycle>,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "outer")]
    #[expect(dead_code)]
    pub enum Outer {
        First {
            #[serde(rename = "X")]
            x: u8,
            #[serde(flatten)]
            cycle: Cycle,
        },
        Second {
            #[serde(flatten)]
            holder: Holder,
        },
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Root {
        #[serde(flatten)]
        outer: Outer,
        #[serde(flatten)]
        rest: BTreeMap<String, Value>,
    }
}

/// Four structs, each flattening the one before it and reading a `list` of it, with a [`Counted`] in each.
mod chain_4 {
    use super::{Counted, Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link0 {
        s0: u8,
        #[serde(flatten)]
        counted: Counted,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link1 {
        s1: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link0>,
        #[serde(flatten)]
        inner: Link0,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link2 {
        s2: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link1>,
        #[serde(flatten)]
        inner: Link1,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link3 {
        s3: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link2>,
        #[serde(flatten)]
        inner: Link2,
    }
}

/// [`chain_4`] with sixteen structs.
mod chain_16 {
    use super::{Counted, Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link0 {
        s0: u8,
        #[serde(flatten)]
        counted: Counted,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link1 {
        s1: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link0>,
        #[serde(flatten)]
        inner: Link0,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link2 {
        s2: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link1>,
        #[serde(flatten)]
        inner: Link1,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link3 {
        s3: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link2>,
        #[serde(flatten)]
        inner: Link2,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link4 {
        s4: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link3>,
        #[serde(flatten)]
        inner: Link3,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link5 {
        s5: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link4>,
        #[serde(flatten)]
        inner: Link4,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link6 {
        s6: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link5>,
        #[serde(flatten)]
        inner: Link5,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link7 {
        s7: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link6>,
        #[serde(flatten)]
        inner: Link6,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link8 {
        s8: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link7>,
        #[serde(flatten)]
        inner: Link7,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link9 {
        s9: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link8>,
        #[serde(flatten)]
        inner: Link8,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link10 {
        s10: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link9>,
        #[serde(flatten)]
        inner: Link9,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link11 {
        s11: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link10>,
        #[serde(flatten)]
        inner: Link10,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link12 {
        s12: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link11>,
        #[serde(flatten)]
        inner: Link11,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link13 {
        s13: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link12>,
        #[serde(flatten)]
        inner: Link12,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link14 {
        s14: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link13>,
        #[serde(flatten)]
        inner: Link13,
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Link15 {
        s15: u8,
        #[serde(flatten)]
        counted: Counted,
        list: Vec<Link14>,
        #[serde(flatten)]
        inner: Link14,
    }
}

#[test]
fn structs_that_flatten_each_other_agree_with_serde_with_a_definition_a_struct() {
    assert_agrees::<three::Alpha>(&instances());
    assert_eq!(
        ["Alpha", "Beta", "Gamma"].map(String::from).to_vec(),
        definitions::<three::Alpha>()
    );
}

#[test]
fn structs_that_flatten_each_other_with_no_key_they_share_agree_with_serde_with_no_definition() {
    assert_agrees::<keys::Alpha>(&instances());
    // Each `Option` part always holds, so the struct only lets the keys of the others through,
    // and refers to none of them.
    assert_eq!(Vec::<String>::new(), definitions::<keys::Alpha>());
}

#[test]
fn a_struct_that_flattens_another_itself_agrees_with_serde_with_a_definition_a_struct() {
    assert_agrees::<required::Alpha>(&instances());
    assert_agrees::<required::Beta>(&instances());
    let expected: Vec<String> = ["Alpha", "Beta", "Gamma"].map(String::from).to_vec();
    assert_eq!(
        [expected.clone(), expected],
        [
            definitions::<required::Alpha>(),
            definitions::<required::Beta>()
        ]
    );
}

#[test]
fn a_closed_struct_among_structs_that_flatten_each_other_agrees_with_serde() {
    assert_agrees::<denies::Alpha>(&instances());
    assert_agrees::<denies::Beta>(&instances());
    let expected: Vec<String> = ["Alpha", "Beta", "Gamma"].map(String::from).to_vec();
    assert_eq!(
        [expected.clone(), expected],
        [
            definitions::<denies::Alpha>(),
            definitions::<denies::Beta>()
        ]
    );
}

// The walk reuses `Holder`'s keys from the first way, where `Cycle` was on the way, so `Root`
// does not see `Either` the second way (reading `Holder` again would report it as a
// `FlattenKeyOrder`): `Leaf`'s own schema takes the first of `Either`'s keys, so the document
// still agrees with serde.
#[test]
fn a_type_whose_keys_a_walk_read_another_way_agrees_with_serde() {
    let mut instances: Vec<Value> = Vec::new();
    for outer in ["First", "Second"] {
        for k in [None, Some(json!("Leaf")), Some(json!("Again"))] {
            for x in [None, Some(json!(1)), Some(json!("s"))] {
                for y in [None, Some(json!(1)), Some(json!("s"))] {
                    let mut instance: serde_json::Map<String, Value> = serde_json::Map::new();
                    instance.insert("outer".to_string(), json!(outer));
                    for (key, value) in [("k", &k), ("X", &x), ("Y", &y)] {
                        if let Some(value) = value {
                            instance.insert(key.to_string(), value.clone());
                        }
                    }
                    instances.push(Value::Object(instance));
                }
            }
        }
    }
    assert_agrees::<met_again::Root>(&instances);
}

/// Each of `n` structs that flatten each other flattens the other `n - 1` and a [`Counted`].
const fn flattened_fields(n: usize) -> usize {
    n * n
}

#[test]
fn structs_that_flatten_each_other_take_linear_work() {
    let [small, large]: [usize; 2] = [reads::<counted_3::Alpha>(), reads::<counted_6::Alpha>()];
    assert!(
        large * flattened_fields(3) <= 2 * small * flattened_fields(6),
        "{small} reads for 3 structs, {large} for 6"
    );
}

#[test]
fn a_chain_of_structs_flattening_the_one_before_takes_linear_work() {
    let [small, large]: [usize; 2] = [reads::<chain_4::Link3>(), reads::<chain_16::Link15>()];
    assert!(
        large <= 5 * small,
        "{small} reads for 4 structs, {large} for 16"
    );
}

#[test]
fn structs_that_flatten_each_other_grow_the_document_linearly() {
    let [small, large]: [usize; 2] = [
        document_size::<counted_3::Alpha>(),
        document_size::<counted_6::Alpha>(),
    ];
    assert!(
        large * flattened_fields(3) <= 2 * small * flattened_fields(6),
        "{small} bytes for 3 structs, {large} for 6"
    );
}

#[test]
fn structs_that_flatten_each_other_as_options_with_no_key_they_share_grow_the_document_linearly() {
    let [small, large]: [usize; 2] = [
        document_size::<keys::Alpha>(),
        document_size::<keys_8::S0>(),
    ];
    assert!(
        large * 3 <= 2 * small * 8,
        "{small} bytes for 3 structs, {large} for 8"
    );
}

/// The schema of a `u8`.
fn byte() -> Value {
    json!({"maximum": 255, "minimum": 0, "type": "integer"})
}

/// The definition of a struct of [`three`] that reads `key`, a `list` of `next`, and lets the
/// keys `merged` of the structs it flattens through.
fn three_struct(key: &str, next: &str, merged: &[&str]) -> Value {
    let mut properties: serde_json::Map<String, Value> = serde_json::Map::new();
    properties.insert(key.to_string(), byte());
    properties.insert(
        "list".to_string(),
        json!({"items": {"$ref": format!("#/$defs/{next}")}, "type": "array"}),
    );
    for merged in merged {
        properties.insert((*merged).to_string(), json!(true));
    }
    json!({
        "properties": properties,
        "required": [key, "list"],
        "type": "object"
    })
}

// An `Option` part always holds, so each struct only lets through the keys of the structs it
// flattens; a nested struct never sees the `list` its parent took, so one nested in a struct that
// reads a `list` adds no key.
#[test]
fn structs_that_flatten_each_other_write_a_definition_a_struct_that_lets_their_keys_through() {
    let alpha: Value = three_struct("a", "Beta", &["b", "c"]);
    let mut expected: Value = alpha.clone();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    expected["$defs"] = json!({
        "Alpha": alpha,
        "Beta": three_struct("b", "Gamma", &["c"]),
        "Gamma": three_struct("c", "Alpha", &[]),
    });
    let actual: Value = generated::<three::Alpha>(TargetDialect::Draft202012, false).to_value();
    assert_eq!(expected, actual);
}

// Each struct merges the keys of the one it flattens; the `list` of the one nested in the outer
// struct is the outer struct's, so the nested one never reads.
#[test]
fn a_chain_of_structs_flattening_the_one_before_merges_each_into_the_next() {
    let link_0: Value = json!({
        "properties": {"s0": byte()},
        "required": ["s0"],
        "type": "object"
    });
    let link_1: Value = json!({
        "properties": {
            "list": {"items": {"$ref": "#/$defs/Link0"}, "type": "array"},
            "s0": byte(),
            "s1": byte()
        },
        "required": ["s1", "list", "s0"],
        "type": "object"
    });
    let expected: Value = json!({
        "$defs": {"Link0": link_0, "Link1": link_1},
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "allOf": [{"not": {}}],
        "properties": {
            "list": {"items": {"$ref": "#/$defs/Link1"}, "type": "array"},
            "s0": byte(),
            "s1": byte(),
            "s2": byte()
        },
        "required": ["s2", "list", "s1", "s0"],
        "type": "object"
    });
    let actual: Value = generated::<chain_4::Link2>(TargetDialect::Draft202012, false).to_value();
    assert_eq!(expected, actual);
}
