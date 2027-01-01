//! Comparing what the loader takes with what an official metaschema accepts, for the tests of each
//! draft whose metaschema the library does not embed.

use json_schema_rs::{
    CodeGenSettings, CompiledSchema, FormatMode, JsonSchemaSettings, Registry, Schema,
    generate_rust,
};
use serde_json::{Value, json};
use std::fmt;

/// An official metaschema.
pub struct Metaschema {
    schema: Schema,
}

impl Metaschema {
    /// Without its `format`s: a `$ref` such as `#`, which the metaschema itself writes, is no
    /// `uri`.
    pub fn new(text: &str) -> Metaschema {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .format_mode(FormatMode::Annotation)
            .build();
        let schema: Schema = Schema::new_from_str(text, &settings).expect("the metaschema loads");
        Metaschema { schema }
    }

    /// The documents it accepts, in order.
    pub fn accepted<'a>(&self, documents: &'a [Value]) -> Vec<&'a Value> {
        let registry: Registry<'_> = Registry::new(&self.schema).expect("registry");
        let compiled: CompiledSchema =
            CompiledSchema::new(&registry).expect("the metaschema compiles");
        documents
            .iter()
            .filter(|document: &&Value| compiled.is_valid(*document))
            .collect()
    }
}

/// Whether each way of reading a schema takes it.
#[derive(Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is the answer of one way of reading"
)]
pub struct Loads {
    pub parsed: bool,
    pub parsed_from_text: bool,
    pub serde_built: bool,
    pub serde_built_codegen: bool,
}

impl Loads {
    pub const fn all(loads: bool) -> Loads {
        Loads {
            parsed: loads,
            parsed_from_text: loads,
            serde_built: loads,
            serde_built_codegen: loads,
        }
    }

    pub fn of(document: &Value) -> Loads {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let unread: Option<Schema> = serde_json::from_value(document.clone()).ok();
        Loads {
            parsed: Schema::new_from_serde_value(document, &settings).is_ok(),
            parsed_from_text: Schema::new_from_str(&document.to_string(), &settings).is_ok(),
            serde_built: unread
                .as_ref()
                .is_some_and(|schema| Registry::new(schema).is_ok()),
            serde_built_codegen: unread.is_some_and(|schema| {
                generate_rust(&[schema][..], &CodeGenSettings::default()).is_ok()
            }),
        }
    }
}

impl fmt::Debug for Loads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parsed: {}, from text: {}, serde-built: {}, in codegen: {}",
            self.parsed, self.parsed_from_text, self.serde_built, self.serde_built_codegen
        )
    }
}

/// One value of every kind a keyword could be given: each JSON type, the edges of numbers, and
/// lists and objects of each, with and without repeats.
pub fn values() -> Vec<Value> {
    let huge: Value = serde_json::from_str("123456789012345678901234567890").expect("a number");
    vec![
        json!(null),
        json!(true),
        json!(false),
        json!(0),
        json!(1),
        json!(1.0),
        json!(2.5),
        json!(-1),
        json!(-1.0),
        json!(-0.5),
        json!(1e300),
        huge,
        json!("a"),
        json!(""),
        json!("any"),
        json!("string"),
        json!({}),
        json!({"type": "string"}),
        json!({"a": {}}),
        json!({"a": true}),
        json!({"a": false}),
        json!({"a": 1}),
        json!({"a": null}),
        json!({"a": "b"}),
        json!({"a": []}),
        json!({"a": ["b", "b"]}),
        json!({"a": ["b", 1]}),
        json!({"a": [{}]}),
        json!({"a": {"type": {}}}),
        json!({"a": {"type": ["any", "any"]}}),
        json!([]),
        json!([true]),
        json!([null]),
        json!([1]),
        json!([1, 1]),
        json!([1, 1.0]),
        json!([0, 0.0, 1]),
        json!([1, "1"]),
        json!([[1, {"a": 1}], [1.0, {"a": 1.0}]]),
        json!(["any"]),
        json!(["any", "any"]),
        json!(["string"]),
        json!(["string", "null"]),
        json!(["string", "string"]),
        json!(["string", "null", "string"]),
        json!(["custom", "custom"]),
        json!(["string", {}]),
        json!(["string", true]),
        json!(["string", 1]),
        json!(["string", null]),
        json!(["string", []]),
        json!([{}]),
        json!([{}, {}]),
        json!([{"minimum": 1}, {"minimum": 2}]),
        json!([{"minimum": 1}, {"minimum": 1.0}]),
        json!([{"type": "string"}, {"type": ["string"]}]),
        json!([{"type": {}}]),
        json!([{"disallow": {}}]),
        json!([{"required": ["a"]}]),
        json!(["any", {"enum": []}]),
        json!(["custom", {"exclusiveMinimum": true}]),
        json!([{"extends": true}]),
    ]
}

/// What each way of reading `documents` says, where it is not what `metaschema` says.
pub fn differences(metaschema: &Metaschema, documents: &[Value]) -> Vec<(Value, Loads)> {
    let mut accepted = metaschema.accepted(documents).into_iter().peekable();
    documents
        .iter()
        .filter_map(|document: &Value| {
            let takes: bool = accepted
                .next_if(|next| std::ptr::eq(*next, document))
                .is_some();
            let loads: Loads = Loads::of(document);
            (loads != Loads::all(takes)).then(|| (document.clone(), loads))
        })
        .collect()
}
