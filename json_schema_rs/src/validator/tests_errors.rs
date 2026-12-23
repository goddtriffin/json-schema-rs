//! What an error built on demand must keep: the details an eager build gives, nothing kept until
//! one is read, and the same behaviour however an error was made.

use super::instance::display_value;
use super::packed::{Details, Packed, PackedKind, Packer, SchemaPath};
use super::{
    CompiledSchema, TypeValidationError, ValidationError, ValidationErrorKind,
    ValidationErrorParts, best_match,
};
use crate::diagnostics::HasDiagnostic;
use crate::json_pointer::JsonPointer;
use crate::json_schema::{Registry, Schema};
use crate::validator::compiled::Kw;
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn compile(schema: &Value) -> CompiledSchema {
    let schema: Schema = Schema::try_from(schema).expect("valid schema");
    let registry: Registry = Registry::new(&schema).expect("registry");
    CompiledSchema::new(&registry).expect("schema compiles")
}

fn errors(schema: &Value, instance: &Value) -> Vec<ValidationError> {
    compile(schema)
        .validate(instance)
        .expect_err("the instance is invalid")
}

fn pointer(segments: &[&str]) -> JsonPointer {
    JsonPointer::from_segments(segments.iter().copied())
}

/// An error whose details are built when read.
fn pattern_error(value: &str) -> ValidationError {
    let schema: Value = json!({"properties": {"a/b": {"pattern": "^x$"}}});
    let mut found: Vec<ValidationError> = errors(&schema, &json!({"a/b": value}));
    found.pop().expect("one error")
}

fn pattern_parts(value: &str) -> ValidationErrorParts {
    ValidationErrorParts {
        instance_location: pointer(&["a/b"]),
        keyword_location: pointer(&["properties", "a/b", "pattern"]),
        absolute_keyword_location: None,
        kind: ValidationErrorKind::PatternMismatch {
            pattern: Arc::from("^x$"),
            value: value.to_string(),
        },
    }
}

/// The instance location, the keyword location and the absolute location of what `write` wrote.
fn written(
    base: Option<&str>,
    write: impl FnOnce(&mut Packer),
) -> (JsonPointer, JsonPointer, Option<String>) {
    let mut steps: Packer = Packer::with_capacity(0);
    write(&mut steps);
    let (packed, _): (Packed, Details) = steps.finish(base.map(Arc::from), |_| {
        Details::from(PackedKind::FalseSchema)
    });
    let locations = packed.locations();
    (
        locations.instance_location,
        locations.keyword_location,
        locations.absolute_keyword_location,
    )
}

#[test]
fn every_kind_of_step_reads_back() {
    let long: String = "é".repeat(5000);
    let expected: (JsonPointer, JsonPointer, Option<String>) = (
        pointer(&[&long, "18446744073709551615", "", "~/\u{1}"]),
        pointer(&[
            "$ref",
            "patternProperties",
            "^é/~",
            "prefixItems",
            "4294967295",
            "$dynamicRef",
            "properties",
            "",
            "propertyNames",
            "allOf",
            "0",
            "even/odd",
        ]),
        Some("https://example.com/a#/properties//propertyNames/allOf/0/even~1odd".to_string()),
    );
    let actual: (JsonPointer, JsonPointer, Option<String>) =
        written(Some("https://example.com/a#"), |steps| {
            steps.custom("even/odd");
            steps.in_place(SchemaPath::Index(Kw::AllOf, 0));
            steps.member("~/\u{1}", SchemaPath::Keyword(Kw::PropertyNames));
            steps.member("", SchemaPath::Member(Kw::Properties));
            steps.reference(Kw::DynamicRef);
            steps.item(usize::MAX, SchemaPath::Index(Kw::PrefixItems, u32::MAX));
            steps.member(&long, SchemaPath::Name(Kw::PatternProperties, "^é/~"));
            steps.in_place(SchemaPath::None);
            steps.reference(Kw::Ref);
        });
    assert_eq!(expected, actual);
}

#[test]
fn numbers_read_back_at_every_width() {
    let indexes: Vec<usize> = (0..usize::BITS)
        .flat_map(|bit| [(1_usize << bit) - 1, 1_usize << bit])
        .chain([9, 10, 99, 100])
        .collect();
    let names: Vec<String> = indexes.iter().map(ToString::to_string).collect();
    let expected: JsonPointer = JsonPointer::from_segments(names.iter().map(String::as_str));
    let actual: JsonPointer = written(None, |steps| {
        for index in indexes.iter().rev() {
            steps.item(*index, SchemaPath::None);
        }
    })
    .0;
    assert_eq!(expected, actual);
}

#[test]
fn every_keyword_reads_back() {
    let expected: Vec<JsonPointer> = Kw::ALL
        .iter()
        .map(|keyword| pointer(&[keyword.as_str()]))
        .collect();
    let actual: Vec<JsonPointer> = Kw::ALL
        .iter()
        .map(|keyword| written(None, |steps| steps.in_place(SchemaPath::Keyword(*keyword))).1)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_new_error_holds_no_built_details() {
    let actual: bool = pattern_error("y").is_read();
    assert!(!actual);
}

#[test]
fn printing_an_error_keeps_nothing() {
    let error: ValidationError = pattern_error("y");
    let printed: [String; 2] = [error.to_string(), error.masked().to_string()];
    let expected: ([String; 2], bool) = (
        [
            r#"/a~1b: string "y" does not match pattern "^x$""#.to_string(),
            r#"/a~1b: string does not match pattern "^x$""#.to_string(),
        ],
        false,
    );
    let actual: ([String; 2], bool) = (printed, error.is_read());
    assert_eq!(expected, actual);
}

#[test]
fn printing_a_type_validation_error_keeps_nothing() {
    let error: TypeValidationError =
        TypeValidationError::Invalid(vec![pattern_error("y"), pattern_error("z")]);
    let printed: String = error.to_string();
    let expected: (String, Vec<bool>) = (
        [
            r#"/a~1b: string "y" does not match pattern "^x$""#,
            r#"/a~1b: string "z" does not match pattern "^x$""#,
        ]
        .join("\n"),
        vec![false; 2],
    );
    let actual: (String, Vec<bool>) = (printed, read_errors(&error));
    assert_eq!(expected, actual);
}

#[test]
fn listing_the_problems_of_a_type_validation_error_keeps_nothing() {
    let error: TypeValidationError = TypeValidationError::Invalid(vec![pattern_error("y")]);
    let problems: Vec<(&'static str, String)> = error
        .problems()
        .into_iter()
        .map(|(diagnostic, message)| (diagnostic.code, message))
        .collect();
    let expected: (Vec<(&'static str, String)>, Vec<bool>) = (
        vec![(
            crate::diagnostics::PATTERN.code,
            r#"/a~1b: string "y" does not match pattern "^x$""#.to_string(),
        )],
        vec![false],
    );
    let actual: (Vec<(&'static str, String)>, Vec<bool>) = (problems, read_errors(&error));
    assert_eq!(expected, actual);
}

/// Which errors of `error` keep built locations.
fn read_errors(error: &TypeValidationError) -> Vec<bool> {
    let TypeValidationError::Invalid(errors) = error else {
        panic!("the instance is invalid");
    };
    errors.iter().map(ValidationError::is_read).collect()
}

/// A `false` schema's diagnostic depends on its keyword location.
#[test]
fn a_diagnostic_keeps_nothing() {
    let schema: Value = json!({"properties": {"a": false}});
    let found: Vec<ValidationError> = errors(&schema, &json!({"a": 1}));
    let codes: Vec<&'static str> = found.iter().map(|error| error.diagnostic().code).collect();
    let expected: (Vec<&'static str>, bool) = (vec![crate::diagnostics::PROPERTIES.code], false);
    let actual: (Vec<&'static str>, bool) = (codes, found[0].is_read());
    assert_eq!(expected, actual);
}

#[test]
fn picking_the_best_match_keeps_nothing() {
    let schema: Value = json!({"anyOf": [{"type": "string"}, {"properties": {"a": {"const": 1}}}]});
    let found: Vec<ValidationError> = errors(&schema, &json!({"a": {}}));
    let best: &ValidationError = best_match(&found).expect("a best match");
    let expected: (bool, bool, String) = (
        false,
        false,
        "/a: value {} does not match const (expected: 1)".to_string(),
    );
    let actual: (bool, bool, String) = (found[0].is_read(), best.is_read(), best.to_string());
    assert_eq!(expected, actual);
}

/// The kind of a numeric keyword's error is made with the error.
#[test]
fn reading_a_kind_made_with_the_error_builds_no_locations() {
    let found: Vec<ValidationError> = errors(&json!({"minimum": 5}), &json!(1));
    let kind: &ValidationErrorKind = found[0].kind();
    let numeric: bool = matches!(kind, ValidationErrorKind::BelowMinimum { .. });
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (numeric, found[0].is_read());
    assert_eq!(expected, actual);
}

#[test]
fn only_the_crash_guards_errors_are_guard_errors() {
    let schema: Schema = Schema::try_from(&json!({"items": {"$ref": "#"}})).expect("valid schema");
    let registry: Registry = Registry::new(&schema).expect("registry");
    let depth: Vec<ValidationError> = CompiledSchema::builder()
        .max_depth(Some(4))
        .build(&registry)
        .expect("schema compiles")
        .validate(&json!([[[[]]]]))
        .expect_err("nested too deep");
    let pattern: ValidationError = ValidationError::new(
        ValidationErrorKind::PatternMemoryLimitExceeded {
            pattern: Arc::from("^x$"),
            length: 9,
            limit: 8,
        },
        JsonPointer::root(),
        pointer(&["pattern"]),
    );
    let number: Vec<ValidationError> = errors(&json!({"minimum": 5}), &json!(1));
    let expected: [bool; 4] = [true, true, false, false];
    let actual: [bool; 4] =
        [&depth[0], &pattern, &number[0], &pattern_error("y")].map(ValidationError::is_guard);
    assert_eq!(expected, actual);
}

/// The absolute location of the one error of `schema`, wrapped so that `/a` leads to it.
fn absolute_location(schema: &Value) -> Option<String> {
    let mut found: Vec<ValidationError> = errors(schema, &json!({"a": 1}));
    found
        .pop()
        .expect("one error")
        .into_parts()
        .absolute_keyword_location
}

#[test]
fn the_absolute_location_starts_at_the_nearest_reference() {
    let schema: Value = json!({
        "$id": "https://example.com/root",
        "properties": {"a": {"$ref": "outer"}},
        "$defs": {
            "outer": {"$id": "outer", "allOf": [{"$ref": "inner"}]},
            "inner": {"$id": "inner", "allOf": [{"type": "string"}]}
        }
    });
    let expected: Option<String> = Some("https://example.com/inner#/allOf/0/type".to_string());
    let actual: Option<String> = absolute_location(&schema);
    assert_eq!(expected, actual);
}

#[test]
fn an_error_no_reference_leads_to_has_no_absolute_location() {
    let schema: Value =
        json!({"$id": "https://example.com/root", "properties": {"a": {"type": "string"}}});
    let expected: Option<String> = None;
    let actual: Option<String> = absolute_location(&schema);
    assert_eq!(expected, actual);
}

#[test]
fn a_reference_target_without_a_base_uri_gives_no_absolute_location() {
    let schema: Value = json!({
        "properties": {"a": {"$ref": "#/$defs/text"}},
        "$defs": {"text": {"type": "string"}}
    });
    let expected: Option<String> = None;
    let actual: Option<String> = absolute_location(&schema);
    assert_eq!(expected, actual);
}

#[test]
fn a_detail_is_built_once() {
    let error: ValidationError = pattern_error("y");
    let expected: *const ValidationErrorKind = error.kind();
    let actual: *const ValidationErrorKind = error.kind();
    assert_eq!(expected, actual);
}

/// A copy in the buffer next to the built one would double what a long text takes.
#[test]
fn a_long_text_is_held_once() {
    let limit: String = "y".repeat(1024);
    let over: String = "y".repeat(1025);
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        pattern_error(&limit).quotes_from_buffer(),
        pattern_error(&over).quotes_from_buffer(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_long_text_reads_the_same() {
    let texts: [String; 3] = ["é".repeat(512), "é".repeat(513), "é".repeat(100_000)];
    let expected: Vec<ValidationErrorParts> = texts.iter().map(|t| pattern_parts(t)).collect();
    let actual: Vec<ValidationErrorParts> = texts
        .iter()
        .map(|text| pattern_error(text).into_parts())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn threads_reading_one_error_get_the_same_details() {
    let error: ValidationError = pattern_error("y");
    let start: std::sync::Barrier = std::sync::Barrier::new(8);
    let expected: Vec<(usize, ValidationErrorKind)> = vec![
        (
            std::ptr::from_ref(error.kind()).addr(),
            pattern_parts("y").kind
        );
        8
    ];
    let shared: ValidationError = pattern_error("y");
    let read: Vec<(usize, ValidationErrorKind)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    let kind: &ValidationErrorKind = shared.kind();
                    (std::ptr::from_ref(kind).addr(), kind.clone())
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().expect("the thread reads the error"))
            .collect()
    });
    // Every thread sees the one copy that was kept.
    let kept: usize = std::ptr::from_ref(shared.kind()).addr();
    let actual: Vec<(usize, ValidationErrorKind)> = read
        .into_iter()
        .map(|(address, kind)| (address - kept + expected[0].0, kind))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn read_unread_cloned_and_rebuilt_errors_are_equal() {
    let unread: ValidationError = pattern_error("y");
    let read: ValidationError = pattern_error("y");
    let _: &ValidationErrorKind = read.kind();
    let ValidationErrorParts {
        instance_location,
        keyword_location,
        kind,
        ..
    } = pattern_parts("y");
    let rebuilt: ValidationError = ValidationError::new(kind, instance_location, keyword_location);
    let expected: Vec<ValidationError> = vec![unread; 4];
    let actual: Vec<ValidationError> = vec![pattern_error("y"), read.clone(), read, rebuilt];
    assert_eq!(expected, actual);
}

#[test]
fn errors_differing_in_one_part_are_not_equal() {
    let base: ValidationError = pattern_error("y");
    let others: [ValidationError; 4] = [
        pattern_error("z"),
        base.clone().with_instance_location(pointer(&["c"])),
        base.clone()
            .with_absolute_keyword_location("https://example.com/#/pattern"),
        ValidationError::new(
            base.kind().clone(),
            base.instance_location().clone(),
            pointer(&["pattern"]),
        ),
    ];
    let actual: bool = others.contains(&base);
    assert!(!actual);
}

#[test]
fn a_changed_location_leaves_the_other_parts() {
    let expected: ValidationErrorParts = ValidationErrorParts {
        instance_location: pointer(&["c"]),
        absolute_keyword_location: Some("https://example.com/#/pattern".to_string()),
        ..pattern_parts("y")
    };
    let actual: ValidationErrorParts = pattern_error("y")
        .with_absolute_keyword_location("https://example.com/#/pattern")
        .with_instance_location(pointer(&["c"]))
        .into_parts();
    assert_eq!(expected, actual);
}

#[test]
fn debug_shows_the_four_parts() {
    let expected: String =
        format!("{:?}", pattern_parts("y")).replace("ValidationErrorParts", "ValidationError");
    let actual: String = format!("{:?}", pattern_error("y"));
    assert_eq!(expected, actual);
}

/// A deterministic xorshift generator, so the property test is reproducible.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(bound).expect("small bound")).expect("below a usize")
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

const NAMES: [&str; 8] = ["a", "a/b", "~", "", "0", "é ü", "\u{1}\"", "$ref"];

fn random_text(random: &mut Random) -> String {
    let unit: &str = random.pick(&["x", "é", "/~", "\"\n", "😀"]);
    let times: usize = *random.pick(&[0, 1, 3, 130, 511, 512, 513, 1024, 1025]);
    unit.repeat(times)
}

fn random_instance(random: &mut Random, depth: usize) -> Value {
    match random.below(if depth == 0 { 5 } else { 9 }) {
        0 => Value::Null,
        1 => json!(random.below(2) == 0),
        2 => json!(random.below(1000)),
        3 => json!(1.5),
        4 => json!(random_text(random)),
        5 | 6 => {
            let mut items: Vec<Value> = (0..random.below(4))
                .map(|_| random_instance(random, depth - 1))
                .collect();
            items.extend(items.first().cloned());
            Value::Array(items)
        }
        _ => Value::Object(
            (0..random.below(5))
                .map(|_| {
                    let name: String = (*random.pick(&NAMES)).to_string();
                    (name, random_instance(random, depth - 1))
                })
                .collect(),
        ),
    }
}

fn random_schema(random: &mut Random, depth: usize) -> Value {
    if random.below(12) == 0 {
        return Value::Bool(false);
    }
    let mut schema: Map<String, Value> = Map::new();
    for _ in 0..=random.below(3) {
        let name: &str = random.pick(&NAMES);
        let (keyword, value): (&str, Value) = match random.below(if depth == 0 { 6 } else { 11 }) {
            0 => {
                let types: [&str; 7] = [
                    "null", "boolean", "integer", "number", "string", "array", "object",
                ];
                ("type", json!(random.pick(&types)))
            }
            1 => ("required", json!([name])),
            2 => ("pattern", json!("^x$")),
            3 => ("enum", json!([1, "é", {"a": [null]}])),
            4 => ("const", json!({"~": random.below(3)})),
            5 => ("uniqueItems", json!(true)),
            6 => ("additionalProperties", json!(false)),
            7 => (
                "properties",
                json!({name: random_schema(random, depth - 1)}),
            ),
            8 => ("items", random_schema(random, depth - 1)),
            9 => (
                "allOf",
                json!([
                    random_schema(random, depth - 1),
                    random_schema(random, depth - 1)
                ]),
            ),
            _ => ("$ref", json!("#/$defs/a~1b%20%C3%A9")),
        };
        schema.insert(keyword.to_string(), value);
    }
    Value::Object(schema)
}

/// The schema a keyword location leads to, `$ref`s followed: the value of its last keyword and
/// that keyword (`None` when it ends at a `false` schema).
fn follow<'s>(root: &'s Value, location: &JsonPointer) -> (&'s Value, Option<String>) {
    let mut schema: &Value = root;
    let mut last: Option<String> = None;
    for segment in location.segments() {
        // A member of `properties` may be called like a keyword.
        let in_schema: bool = !matches!(last.as_deref(), Some("properties" | "allOf"));
        schema = if in_schema && segment == "$ref" {
            &root["$defs"]["a/b é"]
        } else if let Value::Array(items) = schema {
            &items[segment.parse::<usize>().expect("an index")]
        } else {
            &schema[segment]
        };
        last = in_schema.then(|| segment.to_string());
    }
    let keyword: Option<String> = last.filter(|_| *schema != Value::Bool(false));
    (schema, keyword)
}

/// The kind of the error at `error`'s locations, built from the schema and the instance alone.
fn eager_kind(root: &Value, instance: &Value, error: &ValidationError) -> ValidationErrorKind {
    let at: &str = &error.instance_location().to_string();
    let value: &Value = instance.pointer(at).expect("the location exists");
    let member: Option<&str> = error.instance_location().last_segment();
    if error.keyword_location().last_segment() == Some("additionalProperties") {
        return ValidationErrorKind::DisallowedAdditionalProperty {
            property: member.expect("a member").to_string(),
        };
    }
    let (argument, keyword): (&Value, Option<String>) = follow(root, error.keyword_location());
    let text = |value: &Value| value.as_str().expect("a string").to_string();
    match keyword.as_deref() {
        None => ValidationErrorKind::FalseSchema,
        Some("type") => {
            let got: String = match value {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            }
            .to_string();
            match text(argument).as_str() {
                "null" => ValidationErrorKind::ExpectedNull { got },
                "boolean" => ValidationErrorKind::ExpectedBoolean { got },
                "integer" => ValidationErrorKind::ExpectedInteger { got },
                "number" => ValidationErrorKind::ExpectedNumber { got },
                "string" => ValidationErrorKind::ExpectedString { got },
                "array" => ValidationErrorKind::ExpectedArray { got },
                _ => ValidationErrorKind::ExpectedObject { got },
            }
        }
        Some("required") => ValidationErrorKind::MissingRequired {
            property: text(&argument[0]),
        },
        Some("pattern") => ValidationErrorKind::PatternMismatch {
            pattern: Arc::from(text(argument)),
            value: text(value),
        },
        Some("enum") => ValidationErrorKind::NotInEnum {
            invalid_value: display_value(value),
            allowed: argument
                .as_array()
                .expect("a list")
                .iter()
                .map(ToString::to_string)
                .collect(),
        },
        Some("const") => ValidationErrorKind::NotConst {
            expected: Arc::from(argument.to_string()),
            actual: display_value(value),
        },
        Some("uniqueItems") => {
            let items: &[Value] = value.as_array().expect("an array");
            let repeated: &Value = items
                .iter()
                .enumerate()
                .find_map(|(index, item)| items[..index].contains(item).then_some(item))
                .expect("a repeated item");
            ValidationErrorKind::DuplicateArrayItems {
                duplicate_value: display_value(repeated),
            }
        }
        Some(other) => panic!("no error comes from {other}"),
    }
}

/// The locations are checked against an eager build where every test makes its errors (the
/// evaluator's `pack`); here the kinds are, and that they belong to those locations.
#[test]
fn details_equal_an_eager_build_on_random_schemas() {
    let mut random: Random = Random(0x1234_5678_9abc_def0);
    let mut seen: usize = 0;
    let mut wrong: Vec<(Value, Value, ValidationError, ValidationErrorKind)> = Vec::new();
    for _ in 0..3_000 {
        let mut schema: Value = json!({"allOf": [random_schema(&mut random, 3)]});
        schema["$defs"] = json!({"a/b é": random_schema(&mut random, 0)});
        let compiled: CompiledSchema = compile(&schema);
        for _ in 0..5 {
            let instance: Value = random_instance(&mut random, 3);
            for error in compiled.validate(&instance).err().unwrap_or_default() {
                let kind: ValidationErrorKind = eager_kind(&schema, &instance, &error);
                seen += 1;
                if *error.kind() != kind {
                    wrong.push((schema.clone(), instance.clone(), error, kind));
                }
            }
        }
    }
    let expected: (
        bool,
        Vec<(Value, Value, ValidationError, ValidationErrorKind)>,
    ) = (true, Vec::new());
    let actual: (
        bool,
        Vec<(Value, Value, ValidationError, ValidationErrorKind)>,
    ) = (seen > 5_000, wrong);
    assert_eq!(expected, actual);
}
