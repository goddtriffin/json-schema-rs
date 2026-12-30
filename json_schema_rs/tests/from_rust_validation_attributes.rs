//! `ReverseCodeGenSettings::validation_attributes`: the rules of the `validator` and `garde` crates
//! as constraints, from the compiled derive and from source text alike, in every dialect.
//!
//! No type here derives those crates' own macros, so the attributes also compile without them.

#[path = "from_rust_support/mod.rs"]
mod support;

use json_schema_rs::reverse_code_gen::from_rust::{
    FromRust, FromRustOptions, RustSource, rust_to_json_schema,
};
#[cfg(feature = "linear-regex")]
use json_schema_rs::{
    CompiledSchema, InputFormat, JsonSchemaSettings, RegexEngine, Registry, Schema,
};
use json_schema_rs::{
    Contract, ReverseCodeGenSettings, SchemaGenerator, TargetDialect, ToJsonSchema,
    ValidationAttributes,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use support::{as_value, assert_parity, from_text};

/// A bound the reader cannot evaluate.
pub const LIMIT: u64 = 5;

compiled_and_text! {
    TYPES;

    use std::borrow::Cow;
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

    #[derive(ToJsonSchema)]
    pub struct Signup {
        #[validate(length(min = 1), email)]
        pub email: String,
    }

    #[derive(ToJsonSchema)]
    pub struct ValidatorStrings {
        #[validate(length(min = 2, max = 5))]
        pub between: String,
        #[validate(length(equal = 3))]
        pub exactly: Cow<'static, str>,
        #[validate(ip)]
        pub ip: String,
        #[validate(ip(v4))]
        pub v4: String,
        #[validate(ip(v4 = false, v6 = true))]
        pub v6: String,
        #[validate(ip(v4 = "false", v6 = "true"))]
        pub quoted: String,
        #[validate(contains(pattern = "a.b"))]
        pub contains: String,
        #[validate(does_not_contain(pattern = "$", message = "no"))]
        pub lacks: String,
        #[validate(non_control_character)]
        pub printable: String,
        #[validate(contains(pattern = "a"), contains(pattern = "b"))]
        #[garde(contains("a"))]
        #[validate(does_not_contain(pattern = "c"))]
        pub several: String,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Excluding {
        #[validate(does_not_contain(pattern = "a.b"))]
        pub one: Option<String>,
        #[validate(does_not_contain(pattern = "|"), does_not_contain(pattern = "b"))]
        pub two: String,
        #[validate(does_not_contain(pattern = "a"))]
        #[json_schema(pattern = "^c")]
        pub own_pattern: String,
        #[validate(does_not_contain(pattern = "a"))]
        #[json_schema(extend("not" = {"enum": ["b"]}))]
        pub own_not: String,
    }

    #[derive(ToJsonSchema)]
    pub struct GardeStrings {
        #[garde(length(min = 5, max = 9))]
        pub bytes: String,
        #[garde(length(bytes, equal = 8))]
        pub equal_bytes: String,
        #[garde(length(chars, min = 5, max = 9))]
        pub chars: String,
        #[garde(length(utf16, min = 5, max = 9))]
        pub utf16: String,
        #[garde(length(graphemes, min = 5, max = 9))]
        pub graphemes: String,
        #[garde(length(bytes, max = 9), length(chars, min = 3))]
        pub two_modes: String,
        #[garde(email)]
        pub email: String,
        #[garde(ip)]
        pub ip: String,
        #[garde(ipv4)]
        pub v4: String,
        #[garde(ipv6)]
        pub v6: String,
        #[garde(ascii)]
        pub ascii: String,
        #[garde(contains("(x)"))]
        pub contains: String,
        #[garde(prefix("^a"))]
        pub prefix: String,
        #[garde(suffix("b$"))]
        pub suffix: String,
        #[garde(pattern("^[a-z][a-z0-9_-]*(?:/v[0-9]{1,3})?$"))]
        pub pattern: String,
        #[garde(pattern(r"a.b\-c"))]
        pub rewritten: String,
    }

    #[derive(ToJsonSchema)]
    pub struct Numbers {
        #[validate(range(min = 1, max = 10))]
        pub integer: u8,
        #[validate(range(exclusive_min = -1, exclusive_max = 7))]
        pub exclusive: i64,
        #[validate(range(min = 0.5, exclusive_max = 2.5))]
        pub double: f64,
        #[validate(range(min = 0.1, max = 1.0, exclusive_min = 0.1))]
        pub single: f32,
        #[garde(range(min = -5, max = 5))]
        pub garde: i32,
        #[garde(range(equal = 3))]
        pub equal: u16,
        #[validate(range(min = 1, max = 100))]
        #[garde(range(min = 5, max = 200))]
        pub both: u32,
        #[validate(range(min = 0, max = 18446744073709551615))]
        pub largest: u128,
        #[validate(range(min = -1e400, max = 1e400, exclusive_min = 0.5))]
        pub infinite: f64,
        #[garde(range(min = 0.5, max = 1e400))]
        pub infinite_single: f32,
    }

    #[derive(ToJsonSchema)]
    pub struct Collections {
        #[validate(length(min = 1, max = 4))]
        pub list: Vec<String>,
        #[garde(length(min = 1, max = 4), inner(length(chars, min = 2), ascii))]
        pub items: Vec<String>,
        #[garde(inner(length(min = 1), inner(range(max = 3))))]
        pub nested: VecDeque<Vec<u8>>,
        #[garde(length(min = 9), inner(range(min = 1)))]
        pub fixed: [u8; 2],
        #[validate(length(min = 1, max = 4))]
        pub set: BTreeSet<u32>,
        #[validate(length(min = 1, max = 4))]
        pub float_set: HashSet<Option<String>>,
        #[validate(length(min = 1, max = 4))]
        pub map: HashMap<String, u8>,
    }

    #[derive(ToJsonSchema)]
    pub struct NumberMap {
        #[validate(length(min = 1, max = 4))]
        pub by_number: BTreeMap<u32, u8>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Options {
        #[validate(length(min = 1), contains(pattern = "x"))]
        pub optional: Option<String>,
        #[validate(required, range(min = 1))]
        pub required: Option<u8>,
        #[garde(required, ip)]
        pub garde_required: Option<String>,
        #[validate(required)]
        #[serde(default)]
        pub defaulted: Option<u8>,
        #[garde(inner(length(min = 1)))]
        pub inner: Option<Vec<u8>>,
        #[garde(inner(inner(range(min = 1))))]
        pub inner_items: Option<Vec<u8>>,
        #[validate(range(max = 9))]
        pub boxed: Box<Option<u8>>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct NotRequired {
        #[validate(required, range(min = 1))]
        #[json_schema(required = false)]
        pub validator: Option<u8>,
        #[garde(required)]
        #[json_schema(required = false)]
        #[serde(alias = "other")]
        pub garde: Option<u8>,
        #[validate(required)]
        #[json_schema(required = true)]
        pub nullable: Option<u8>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Aliased {
        #[validate(required)]
        #[serde(alias = "other")]
        pub name: Option<u8>,
    }

    #[derive(ToJsonSchema)]
    #[validate(schema(function = "check", skip_on_field_errors = false))]
    #[garde(context(Limits as ctx))]
    pub struct LeftOut {
        #[validate(url, credit_card, must_match(other = "path"), custom(function = "check"))]
        pub validator: String,
        #[garde(url, credit_card, phone_number, alphanumeric, matches(path), custom(check))]
        pub garde: String,
        #[validate(regex(path = *RE))]
        #[garde(pattern(RE))]
        pub path: String,
        #[garde(pattern(r"^\d+$"))]
        pub digits: String,
        #[garde(if(cond = true, length(min = 3)))]
        pub conditional: String,
        #[garde(skip, length(min = 3))]
        #[validate(skip, length(min = 3))]
        pub skipped: String,
        #[garde(adapt(times), range(min = 3))]
        pub adapted: u8,
        #[validate(length(min = LIMIT, max = 9))]
        pub constant: String,
        #[validate(length(equal = LIMIT, max = 9))]
        pub equal_constant: String,
        #[garde(range(min = 1 + 1, max = self.adapted))]
        pub expression: u8,
        #[validate(length(min = 1), range(min = 1), email)]
        pub other_type: bool,
        #[validate = 3]
        #[garde]
        pub unread: u8,
        #[validate(length(min = "3"), length(min), length = 3, 7, , a::b(c), range(min = -"x"))]
        pub nonsense: String,
        #[validate(length(min = 1))]
        #[json_schema(with = "u8")]
        pub described: String,
    }

    #[derive(ToJsonSchema)]
    pub struct Overridden {
        #[validate(length(min = 1, max = 9), contains(pattern = "a"), contains(pattern = "b"))]
        #[json_schema(min_length = 3, pattern = "^c")]
        pub text: String,
        #[garde(range(min = 1, max = 9))]
        #[json_schema(maximum = 20)]
        pub number: u8,
    }

    #[derive(ToJsonSchema)]
    pub struct Name(#[garde(length(chars, min = 1, max = 20))] pub String);

    #[derive(ToJsonSchema, Serialize)]
    #[serde(transparent)]
    pub struct Percent {
        #[validate(range(max = 100))]
        pub value: u8,
    }

    #[derive(ToJsonSchema)]
    pub struct Named {
        #[garde(dive)]
        pub name: Name,
        #[validate(nested)]
        pub percent: Percent,
    }

    #[derive(ToJsonSchema)]
    pub enum Shape {
        Circle {
            #[garde(range(min = 1))]
            radius: u32,
        },
        Label(#[garde(ascii)] String),
    }
}

/// The settings with the rules read, in `dialect`.
fn reading(dialect: TargetDialect) -> ReverseCodeGenSettings {
    ReverseCodeGenSettings::builder()
        .dialect(dialect)
        .validation_attributes(ValidationAttributes::Read)
        .build()
}

/// The schema of `T`, which both front ends agree on, as `root` in the text.
fn schema_of<T: ToJsonSchema>(root: &str, settings: &ReverseCodeGenSettings) -> Value {
    let compiled: Value =
        as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
    let read: Value = from_text(TYPES, module_path!(), Some(root), settings.clone());
    assert_eq!(compiled, read, "{root} with {settings:?}");
    assert_eq!(None, compiled.get("errors"), "{root} with {settings:?}");
    compiled["schema"].clone()
}

/// The `properties` of `T` with the rules read, in 2020-12.
fn properties_of<T: ToJsonSchema>(root: &str) -> Value {
    schema_of::<T>(root, &reading(TargetDialect::Draft202012))["properties"].clone()
}

#[test]
fn both_front_ends_agree_in_every_setting() {
    let module: &str = module_path!();
    assert_parity::<Signup>(TYPES, module, Some("Signup"));
    assert_parity::<ValidatorStrings>(TYPES, module, Some("ValidatorStrings"));
    assert_parity::<GardeStrings>(TYPES, module, Some("GardeStrings"));
    assert_parity::<Numbers>(TYPES, module, Some("Numbers"));
    assert_parity::<Collections>(TYPES, module, Some("Collections"));
    assert_parity::<Options>(TYPES, module, Some("Options"));
    assert_parity::<NumberMap>(TYPES, module, Some("NumberMap"));
    assert_parity::<Aliased>(TYPES, module, Some("Aliased"));
    assert_parity::<Excluding>(TYPES, module, Some("Excluding"));
    assert_parity::<NotRequired>(TYPES, module, Some("NotRequired"));
    assert_parity::<LeftOut>(TYPES, module, Some("LeftOut"));
    assert_parity::<Overridden>(TYPES, module, Some("Overridden"));
    assert_parity::<Named>(TYPES, module, Some("Named"));
    assert_parity::<Shape>(TYPES, module, Some("Shape"));
}

#[test]
fn a_field_has_the_constraints_of_its_rules() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"email": {"type": "string", "minLength": 1, "format": "email"}},
        "required": ["email"]
    });
    let actual: Value = schema_of::<Signup>("Signup", &reading(TargetDialect::Draft202012));
    assert_eq!(expected, actual);
}

#[test]
fn the_rules_are_ignored_by_default() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"email": {"type": "string"}},
        "required": ["email"]
    });
    let actual: Value = schema_of::<Signup>("Signup", &ReverseCodeGenSettings::default());
    assert_eq!(expected, actual);
}

#[test]
fn validator_rules_on_strings() {
    let expected: Value = json!({
        "between": {"type": "string", "minLength": 2, "maxLength": 5},
        "exactly": {"type": "string", "minLength": 3, "maxLength": 3},
        "ip": {"type": "string", "anyOf": [{"format": "ipv4"}, {"format": "ipv6"}]},
        "v4": {"type": "string", "format": "ipv4"},
        "v6": {"type": "string", "format": "ipv6"},
        "quoted": {"type": "string", "format": "ipv6"},
        "contains": {"type": "string", "pattern": r"a\.b"},
        "lacks": {"type": "string", "not": {"type": "string", "pattern": r"\$"}},
        "printable": {"type": "string", "pattern": r"^[^\x00-\x1F\x7F-\x9F]*$"},
        "several": {
            "type": "string",
            "pattern": "a",
            "allOf": [{"pattern": "b"}],
            "not": {"type": "string", "pattern": "c"}
        }
    });
    let actual: Value = properties_of::<ValidatorStrings>("ValidatorStrings");
    assert_eq!(expected, actual);
}

#[test]
fn garde_rules_on_strings() {
    let expected: Value = json!({
        "bytes": {"type": "string", "minLength": 2, "maxLength": 9},
        "equal_bytes": {"type": "string", "minLength": 2, "maxLength": 8},
        "chars": {"type": "string", "minLength": 5, "maxLength": 9},
        "utf16": {"type": "string", "minLength": 3, "maxLength": 9},
        "graphemes": {"type": "string", "minLength": 5},
        "two_modes": {"type": "string", "minLength": 3, "maxLength": 9},
        "email": {"type": "string", "format": "email"},
        "ip": {"type": "string", "anyOf": [{"format": "ipv4"}, {"format": "ipv6"}]},
        "v4": {"type": "string", "format": "ipv4"},
        "v6": {"type": "string", "format": "ipv6"},
        "ascii": {"type": "string", "pattern": r"^[\x00-\x7F]*$"},
        "contains": {"type": "string", "pattern": r"\(x\)"},
        "prefix": {"type": "string", "pattern": r"^\^a"},
        "suffix": {"type": "string", "pattern": r"b\$$"},
        "pattern": {"type": "string", "pattern": "^[a-z][a-z0-9_-]*(?:/v[0-9]{1,3})?$"},
        "rewritten": {"type": "string", "pattern": r"a[^\n]b-c"}
    });
    let actual: Value = properties_of::<GardeStrings>("GardeStrings");
    assert_eq!(expected, actual);
}

#[test]
fn ranges() {
    let expected: Value = json!({
        "integer": {"type": "integer", "minimum": 1, "maximum": 10},
        "exclusive": {
            "type": "integer",
            "minimum": i64::MIN,
            "maximum": i64::MAX,
            "exclusiveMinimum": -1,
            "exclusiveMaximum": 7
        },
        "double": {
            "type": "number",
            "minimum": 0.5,
            "maximum": f64::MAX,
            "exclusiveMaximum": 2.5
        },
        // What rounds to the `f32` bound passes.
        "single": {
            "type": "number",
            "minimum": 0.099_999_997_764_825_82,
            "maximum": 1.000_000_059_604_644_8,
            "exclusiveMinimum": 0.1
        },
        "garde": {"type": "integer", "minimum": -5, "maximum": 5},
        "equal": {"type": "integer", "minimum": 3, "maximum": 3},
        "both": {"type": "integer", "minimum": 5, "maximum": 100},
        "largest": {"type": "integer", "minimum": 0, "maximum": u64::MAX},
        "infinite": {
            "type": "number",
            "minimum": f64::MIN,
            "maximum": f64::MAX,
            "exclusiveMinimum": 0.5
        },
        "infinite_single": {
            "type": "number",
            "minimum": 0.499_999_985_098_838_8,
            "maximum": f64::from(f32::MAX)
        }
    });
    let actual: Value = properties_of::<Numbers>("Numbers");
    assert_eq!(expected, actual);
}

#[test]
fn rules_on_collections_and_their_items() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Value = json!({
        "list": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 4},
        "items": {
            "type": "array",
            "items": {"type": "string", "minLength": 2, "pattern": r"^[\x00-\x7F]*$"},
            "minItems": 1,
            "maxItems": 4
        },
        "nested": {
            "type": "array",
            "items": {
                "type": "array",
                "items": {"type": "integer", "minimum": 0, "maximum": 3},
                "minItems": 1
            }
        },
        "fixed": {
            "type": "array",
            "items": {"type": "integer", "minimum": 1, "maximum": 255},
            "minItems": 2,
            "maxItems": 2
        },
        "set": {
            "type": "array",
            "items": {"type": "integer", "minimum": 0, "maximum": u32::MAX},
            "uniqueItems": true,
            "minItems": 1,
            "maxItems": 4
        },
        "float_set": {
            "type": "array",
            "items": {"type": ["null", "string"]},
            "uniqueItems": true,
            "minItems": 1
        },
        "map": {
            "type": "object",
            "additionalProperties": byte,
            "minProperties": 1,
            "maxProperties": 4
        }
    });
    let actual: Value = properties_of::<Collections>("Collections");
    assert_eq!(expected, actual);
}

#[test]
fn rules_on_an_option_apply_to_its_value() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "optional": {"type": "string", "minLength": 1, "pattern": "x"},
            "required": {"type": "integer", "minimum": 1, "maximum": 255},
            "garde_required": {
                "type": "string",
                "anyOf": [{"format": "ipv4"}, {"format": "ipv6"}]
            },
            "defaulted": byte,
            "inner": {"type": "array", "items": byte, "minItems": 1},
            "inner_items": {
                "type": "array",
                "items": {"type": "integer", "minimum": 1, "maximum": 255}
            },
            "boxed": {"type": ["integer", "null"], "minimum": 0, "maximum": 9}
        },
        "required": ["required", "garde_required"]
    });
    let actual: Value = schema_of::<Options>("Options", &reading(TargetDialect::Draft202012));
    assert_eq!(expected, actual);
}

/// Every dialect.
const DIALECTS: [TargetDialect; 12] = [
    TargetDialect::Draft00,
    TargetDialect::Draft01,
    TargetDialect::Draft02,
    TargetDialect::Draft03,
    TargetDialect::Draft04,
    TargetDialect::Draft05,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi30,
    TargetDialect::OpenApi31,
];

#[test]
fn excluded_text_is_a_not_that_a_value_of_another_type_passes() {
    let read: Value = json!({
        "one": {"type": "string", "not": {"type": "string", "pattern": r"a\.b"}},
        "two": {"type": "string", "not": {"type": "string", "pattern": r"\||b"}},
        "own_pattern": {
            "type": "string",
            "pattern": "^c",
            "not": {"type": "string", "pattern": "a"}
        },
        "own_not": {"type": "string", "not": {"enum": ["b"]}}
    });
    let mut written: Value = read.clone();
    written["one"]["type"] = json!(["null", "string"]);
    let writing: ReverseCodeGenSettings = ReverseCodeGenSettings {
        contract: Some(Contract::Serialize),
        ..reading(TargetDialect::Draft202012)
    };
    let expected: (Value, Value) = (read, written);
    let actual: (Value, Value) = (
        properties_of::<Excluding>("Excluding"),
        schema_of::<Excluding>("Excluding", &writing)["properties"].clone(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn excluded_text_in_each_dialect() {
    let actual: Vec<Value> = DIALECTS
        .into_iter()
        .map(|dialect: TargetDialect| {
            schema_of::<ValidatorStrings>("ValidatorStrings", &reading(dialect))["properties"]
                ["lacks"]
                .clone()
        })
        .collect();
    let nothing: Value = json!({"type": "string"});
    let disallow: Value = json!({
        "type": "string",
        "disallow": [{"type": "string", "pattern": r"\$"}],
        "required": true
    });
    let not: Value = json!({"type": "string", "not": {"type": "string", "pattern": r"\$"}});
    let mut expected: Vec<Value> = vec![nothing; 3];
    expected.push(disallow);
    expected.resize(DIALECTS.len(), not);
    assert_eq!(expected, actual);
}

/// `schema`, written in `dialect`, compiled with the linear engine.
#[cfg(feature = "linear-regex")]
fn compiled_linear(schema: &Value, dialect: TargetDialect) -> CompiledSchema {
    let schema: Schema = if dialect == TargetDialect::OpenApi30 {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Root")
            .build();
        let document: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Root": schema}}
        });
        Schema::new_from_str(&document.to_string(), &settings).expect("a schema")
    } else {
        serde_json::from_value(schema.clone()).expect("a schema")
    };
    let registry: Registry<'_> = Registry::new(&schema).expect("a registry");
    CompiledSchema::builder()
        .regex_engine(RegexEngine::Linear)
        .build(&registry)
        .unwrap_or_else(|errors| panic!("{dialect:?}: {errors:?}"))
}

#[cfg(feature = "linear-regex")]
#[test]
fn the_linear_engine_compiles_every_schema() {
    for contract in [None, Some(Contract::Serialize)] {
        // The validator does not know drafts 0 to 2, whose patterns are draft 3's.
        for dialect in &DIALECTS[3..] {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                contract,
                ..reading(*dialect)
            };
            for schema in [
                schema_of::<ValidatorStrings>("ValidatorStrings", &settings),
                schema_of::<Excluding>("Excluding", &settings),
                schema_of::<GardeStrings>("GardeStrings", &settings),
                schema_of::<Numbers>("Numbers", &settings),
                schema_of::<Collections>("Collections", &settings),
                schema_of::<Options>("Options", &settings),
                schema_of::<LeftOut>("LeftOut", &settings),
                schema_of::<Overridden>("Overridden", &settings),
            ] {
                compiled_linear(&schema, *dialect);
            }
        }
    }
}

#[cfg(feature = "linear-regex")]
#[test]
fn only_a_string_with_the_excluded_text_fails() {
    for dialect in DIALECTS[3..].iter().copied() {
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
            contract: Some(Contract::Serialize),
            ..reading(dialect)
        };
        let schema: CompiledSchema =
            compiled_linear(&schema_of::<Excluding>("Excluding", &settings), dialect);
        let expected: [bool; 6] = [true, true, true, false, false, false];
        let actual: [bool; 6] = [
            (None, "a"),
            (Some("axb"), "a\nc"),
            (Some(""), ""),
            (Some("\na.b"), "a"),
            (None, "|"),
            (None, "\nab"),
        ]
        .map(|(one, two): (Option<&str>, &str)| {
            schema.is_valid(&json!({"one": one, "two": two, "own_pattern": "c", "own_not": "a"}))
        });
        assert_eq!(expected, actual, "{dialect:?}");
    }
}

#[test]
fn required_false_wins_over_the_rule() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let nullable: Value = json!({"type": ["integer", "null"], "minimum": 0, "maximum": 255});
    let writing: ReverseCodeGenSettings = ReverseCodeGenSettings {
        contract: Some(Contract::Serialize),
        ..reading(TargetDialect::Draft202012)
    };
    let read: Value = schema_of::<NotRequired>("NotRequired", &reading(TargetDialect::Draft202012));
    let written: Value = schema_of::<NotRequired>("NotRequired", &writing);
    let expected: Value = json!([
        {
            "validator": {"type": "integer", "minimum": 1, "maximum": 255},
            "garde": byte,
            "other": byte,
            "nullable": nullable
        },
        ["nullable"],
        // As without the rule: `None` is written as `null`.
        {
            "validator": {"type": ["integer", "null"], "minimum": 1, "maximum": 255},
            "garde": nullable,
            "nullable": nullable
        },
        ["validator", "garde", "nullable"]
    ]);
    let actual: Value = json!([
        read["properties"],
        read["required"],
        written["properties"],
        written["required"]
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn several_names_of_a_map_may_be_one_key() {
    let expected: (Value, Value) = (json!(1), Value::Null);
    let map: Value = properties_of::<NumberMap>("NumberMap")["by_number"].clone();
    let actual: (Value, Value) = (map["minProperties"].clone(), map["maxProperties"].clone());
    assert_eq!(expected, actual);
}

#[test]
fn a_required_option_is_read_under_any_of_its_names() {
    let expected: Value = json!([{"oneOf": [{"required": ["name"]}, {"required": ["other"]}]}]);
    let actual: Value =
        schema_of::<Aliased>("Aliased", &reading(TargetDialect::Draft202012))["allOf"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_rule_without_a_constraint_is_left_out() {
    let text: Value = json!({"type": "string"});
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Value = json!({
        "validator": text,
        "garde": text,
        "path": text,
        "digits": text,
        "conditional": text,
        "skipped": text,
        "adapted": byte,
        "constant": {"type": "string", "maxLength": 9},
        "equal_constant": text,
        "expression": byte,
        "other_type": {"type": "boolean"},
        "unread": byte,
        "nonsense": text,
        "described": byte
    });
    let actual: Value = properties_of::<LeftOut>("LeftOut");
    assert_eq!(expected, actual);
}

#[test]
fn a_json_schema_key_replaces_the_rules_value() {
    let expected: Value = json!({
        "text": {"type": "string", "minLength": 3, "maxLength": 9, "pattern": "^c"},
        "number": {"type": "integer", "minimum": 1, "maximum": 20}
    });
    let actual: Value = properties_of::<Overridden>("Overridden");
    assert_eq!(expected, actual);
}

#[test]
fn a_newtypes_rules_are_in_its_definition() {
    let expected: Value = json!({
        "Name": {"type": "string", "minLength": 1, "maxLength": 20},
        "Percent": {"type": "integer", "minimum": 0, "maximum": 100}
    });
    let actual: Value =
        schema_of::<Named>("Named", &reading(TargetDialect::Draft202012))["$defs"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn rules_in_a_struct_variant_are_read_and_on_an_unnamed_field_are_not() {
    let expected: Value = json!([
        {
            "type": "object",
            "properties": {
                "Circle": {
                    "type": "object",
                    "properties": {
                        "radius": {"type": "integer", "minimum": 1, "maximum": u32::MAX}
                    },
                    "required": ["radius"]
                }
            },
            "required": ["Circle"],
            "additionalProperties": false
        },
        {
            "type": "object",
            "properties": {"Label": {"type": "string"}},
            "required": ["Label"],
            "additionalProperties": false
        }
    ]);
    let actual: Value =
        schema_of::<Shape>("Shape", &reading(TargetDialect::Draft202012))["oneOf"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn written_values_have_the_constraints_too() {
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
        contract: Some(Contract::Serialize),
        ..reading(TargetDialect::Draft202012)
    };
    let expected: Value = json!({
        "optional": {"type": ["null", "string"], "minLength": 1, "pattern": "x"},
        "required": {"type": "integer", "minimum": 1, "maximum": 255},
        "defaulted": {"type": "integer", "minimum": 0, "maximum": 255}
    });
    let properties: Value = schema_of::<Options>("Options", &settings)["properties"].clone();
    let actual: Value = json!({
        "optional": properties["optional"],
        "required": properties["required"],
        "defaulted": properties["defaulted"]
    });
    assert_eq!(expected, actual);
}

#[test]
fn each_dialect_writes_the_constraints_its_way() {
    let exclusive = |dialect: TargetDialect| -> Value {
        schema_of::<Numbers>("Numbers", &reading(dialect))["properties"]["exclusive"].clone()
    };
    let map = |dialect: TargetDialect| -> Value {
        schema_of::<Collections>("Collections", &reading(dialect))["properties"]["map"].clone()
    };
    let ip = |dialect: TargetDialect| -> Value {
        schema_of::<Options>("Options", &reading(dialect))["properties"]["garde_required"].clone()
    };
    let actual: Vec<Value> = [
        TargetDialect::Draft03,
        TargetDialect::Draft04,
        TargetDialect::Draft07,
        TargetDialect::OpenApi30,
        TargetDialect::OpenApi31,
    ]
    .into_iter()
    .map(|dialect: TargetDialect| json!([exclusive(dialect), map(dialect), ip(dialect)]))
    .collect();
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let flags: Value = json!({
        "type": "integer",
        "minimum": -1,
        "exclusiveMinimum": true,
        "maximum": 7,
        "exclusiveMaximum": true
    });
    let numbers: Value = json!({
        "type": "integer",
        "minimum": i64::MIN,
        "maximum": i64::MAX,
        "exclusiveMinimum": -1,
        "exclusiveMaximum": 7
    });
    let counted: Value = json!({
        "type": "object",
        "additionalProperties": byte,
        "minProperties": 1,
        "maxProperties": 4
    });
    let either: Value =
        json!({"type": "string", "anyOf": [{"format": "ipv4"}, {"format": "ipv6"}]});
    let expected: Vec<Value> = vec![
        // Draft 3 has no keyword for the number of keys.
        json!([
            {
                "type": "number",
                "divisibleBy": 1,
                "minimum": -1,
                "exclusiveMinimum": true,
                "maximum": 7,
                "exclusiveMaximum": true,
                "required": true
            },
            {
                "type": "object",
                "additionalProperties": {
                    "type": "number",
                    "divisibleBy": 1,
                    "minimum": 0,
                    "maximum": 255
                },
                "required": true
            },
            {
                "type": [{"format": "ip-address"}, {"format": "ipv6"}],
                "extends": [{"type": "string"}],
                "required": true
            }
        ]),
        json!([
            {
                "type": "number",
                "multipleOf": 1,
                "minimum": -1,
                "exclusiveMinimum": true,
                "maximum": 7,
                "exclusiveMaximum": true
            },
            {
                "type": "object",
                "additionalProperties": {
                    "type": "number",
                    "multipleOf": 1,
                    "minimum": 0,
                    "maximum": 255
                },
                "minProperties": 1,
                "maxProperties": 4
            },
            either
        ]),
        json!([numbers, counted, either]),
        json!([flags, counted, either]),
        json!([numbers, counted, either]),
    ];
    assert_eq!(expected, actual);
}

/// The errors of `T` in `settings`, which both front ends agree on, as `root` in the text.
fn errors_of<T: ToJsonSchema>(root: &str, settings: &ReverseCodeGenSettings) -> Value {
    let compiled: Value =
        as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
    let read: Value = from_text(TYPES, module_path!(), Some(root), settings.clone());
    assert_eq!(compiled, read, "{root} with {settings:?}");
    compiled["errors"].clone()
}

#[test]
fn a_rule_is_never_an_error_in_a_dialect_that_cannot_say_it() {
    for dialect in DIALECTS {
        let of_every_type = |settings: &ReverseCodeGenSettings| -> Vec<Value> {
            vec![
                errors_of::<ValidatorStrings>("ValidatorStrings", settings),
                errors_of::<GardeStrings>("GardeStrings", settings),
                errors_of::<Numbers>("Numbers", settings),
                errors_of::<Collections>("Collections", settings),
                errors_of::<NumberMap>("NumberMap", settings),
                errors_of::<Options>("Options", settings),
                errors_of::<NotRequired>("NotRequired", settings),
            ]
        };
        let without_rules: ReverseCodeGenSettings =
            ReverseCodeGenSettings::builder().dialect(dialect).build();
        let expected: Vec<Value> = of_every_type(&without_rules);
        let actual: Vec<Value> = of_every_type(&reading(dialect));
        assert_eq!(expected, actual, "{dialect:?}");
    }
}

#[test]
fn a_rule_under_a_cfg_attr_that_does_not_apply_is_a_warning_when_the_rules_are_read() {
    let text: &str = r#"
        #[derive(ToJsonSchema)]
        struct Root {
            #[cfg_attr(feature = "server", validate(length(min = 1)))]
            name: String,
        }
    "#;
    let warnings = |settings: ReverseCodeGenSettings| -> usize {
        let source: RustSource<'_> = RustSource {
            text,
            module_path: "root",
        };
        let options: FromRustOptions<'_> = FromRustOptions {
            root: None,
            settings,
        };
        let read: FromRust = rust_to_json_schema(&source, &options).expect("a schema");
        read.warnings.len()
    };
    let expected: (usize, usize) = (0, 1);
    let actual: (usize, usize) = (
        warnings(ReverseCodeGenSettings::default()),
        warnings(reading(TargetDialect::Draft202012)),
    );
    assert_eq!(expected, actual);
}
