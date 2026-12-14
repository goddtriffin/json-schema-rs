//! A test-only reader of drafts 00 to 02, by translation to draft-03 (then to draft-04 with the
//! draft-03 reader, `../draft_03/mod.rs`): the validator reads none of these drafts.
//!
//! Shared by the drafts 00 to 02 target's unit tests
//! (`json_schema_rs/src/reverse_code_gen/draft_00_02_tests.rs`) and its derive tests
//! (`json_schema_rs_macro/tests/derive_target_draft_00_02.rs`), each including this file with
//! `#[path]`. `schema-00.json`, `schema-01.json` and `schema-02.json` are the official
//! metaschemas, as published.

use serde_json::{Map, Value, json};

/// The official draft-00 metaschema.
pub const METASCHEMA_00: &str = include_str!("schema-00.json");
/// The official draft-01 metaschema.
pub const METASCHEMA_01: &str = include_str!("schema-01.json");
/// The official draft-02 metaschema.
pub const METASCHEMA_02: &str = include_str!("schema-02.json");

/// The official metaschema of draft `draft` (0, 1 or 2).
pub fn metaschema_text(draft: u8) -> &'static str {
    match draft {
        0 => METASCHEMA_00,
        1 => METASCHEMA_01,
        _ => METASCHEMA_02,
    }
}

/// `name` as a JSON Pointer token.
fn escaped(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// `text` with its percent-encoded octets decoded.
fn percent_decoded(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index: usize = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).expect("utf-8")
}

/// The fragment of a same-document `$ref` of draft `draft` as a draft-03 JSON Pointer
/// fragment: `definitions.A` (draft-00, -01) or `definitions/A` (draft-02) is `/definitions/A`.
/// A property's `requires` is read where draft-03 holds it: `dependencies`.
fn translated_fragment(fragment: &str, draft: u8) -> String {
    if fragment.is_empty() {
        return String::new();
    }
    let delimiter: char = if draft == 2 { '/' } else { '.' };
    let names: Vec<String> = fragment.split(delimiter).map(percent_decoded).collect();
    let mut tokens: Vec<String> = Vec::with_capacity(names.len());
    let mut index: usize = 0;
    while index < names.len() {
        if names[index] == "properties"
            && names
                .get(index + 2)
                .is_some_and(|name: &String| name == "requires")
        {
            tokens.push("dependencies".to_string());
            tokens.push(escaped(&names[index + 1]));
            index += 3;
        } else {
            tokens.push(escaped(&names[index]));
            index += 1;
        }
    }
    tokens
        .iter()
        .fold(String::new(), |pointer: String, token: &String| {
            format!("{pointer}/{token}")
        })
}

/// The keywords a draft-03 reader would read that draft `draft` does not define: dropped, as
/// draft `draft` ignores them.
fn unknown_keywords(draft: u8) -> Vec<&'static str> {
    let mut keywords: Vec<&'static str> = vec![
        "required",
        "patternProperties",
        "additionalItems",
        "dependencies",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "multipleOf",
        "minProperties",
        "maxProperties",
    ];
    if draft == 2 {
        keywords.push("maxDecimal");
    } else {
        keywords.extend(["uniqueItems", "divisibleBy"]);
    }
    keywords
}

/// The draft `draft` (0, 1 or 2) `document` read as draft-03, keyword by keyword. An explicit
/// stack of JSON Pointers into the translated document, each with whether it is a property's
/// schema.
pub fn to_draft_03(mut document: Value, draft: u8) -> Value {
    let unknown: Vec<&'static str> = unknown_keywords(draft);
    let mut stack: Vec<(String, bool)> = vec![(String::new(), false)];
    while let Some((at, property)) = stack.pop() {
        let Some(Value::Object(schema)) = document.pointer_mut(&at) else {
            continue;
        };
        for keyword in &unknown {
            schema.remove(*keyword);
        }
        if !at.is_empty() {
            schema.remove("$schema");
        }
        // A property is required unless it says `"optional": true`.
        let optional: bool = schema.remove("optional") == Some(Value::Bool(true));
        if property && !optional {
            schema.insert("required".to_string(), Value::Bool(true));
        }
        for (can_equal, exclusive, bound) in [
            ("minimumCanEqual", "exclusiveMinimum", "minimum"),
            ("maximumCanEqual", "exclusiveMaximum", "maximum"),
        ] {
            if schema.remove(can_equal) == Some(Value::Bool(false)) && schema.contains_key(bound) {
                schema.insert(exclusive.to_string(), Value::Bool(true));
            }
        }
        if let Some(places) = schema.remove("maxDecimal") {
            let places: i32 = i32::try_from(places.as_u64().expect("maxDecimal")).expect("places");
            schema.insert("divisibleBy".to_string(), json!(10_f64.powi(-places)));
        }
        let mut children: Vec<(String, bool)> = Vec::new();
        let mut dependencies: Map<String, Value> = Map::new();
        if let Some(Value::Object(properties)) = schema.get_mut("properties") {
            for (name, entry) in properties.iter_mut() {
                children.push((format!("/properties/{}", escaped(name)), true));
                if let Value::Object(entry) = entry
                    && let Some(requires) = entry.remove("requires")
                {
                    if requires.is_object() {
                        children.push((format!("/dependencies/{}", escaped(name)), false));
                    }
                    dependencies.insert(name.clone(), requires);
                }
            }
        }
        if !dependencies.is_empty() {
            schema.insert("dependencies".to_string(), Value::Object(dependencies));
        }
        // A tuple's extra items are checked by `additionalProperties`.
        if matches!(schema.get("items"), Some(Value::Array(_)))
            && let Some(additional) = schema.get("additionalProperties").cloned()
        {
            schema.insert("additionalItems".to_string(), additional);
        }
        if let Some(Value::String(reference)) = schema.get_mut("$ref")
            && let Some(fragment) = reference.strip_prefix('#')
        {
            *reference = format!("#{}", translated_fragment(fragment, draft));
        }
        if let Some(Value::Object(definitions)) = schema.get("definitions") {
            children.extend(
                definitions
                    .keys()
                    .map(|name: &String| (format!("/definitions/{}", escaped(name)), false)),
            );
        }
        for keyword in [
            "additionalProperties",
            "additionalItems",
            "items",
            "extends",
            "type",
        ] {
            match schema.get(keyword) {
                Some(Value::Object(_)) => children.push((format!("/{keyword}"), false)),
                Some(Value::Array(entries)) => children.extend(
                    entries
                        .iter()
                        .enumerate()
                        .filter(|(_, entry): &(usize, &Value)| entry.is_object())
                        .map(|(index, _): (usize, &Value)| (format!("/{keyword}/{index}"), false)),
                ),
                _ => {}
            }
        }
        stack.extend(
            children
                .into_iter()
                .map(|(child, property): (String, bool)| (format!("{at}{child}"), property)),
        );
    }
    document
}

/// The metaschema of draft `draft`, read as draft-03 (`to_draft_03`); the draft-03 reader reads
/// it on as draft-04.
pub fn metaschema(draft: u8) -> Value {
    to_draft_03(
        serde_json::from_str(metaschema_text(draft)).expect("metaschema"),
        draft,
    )
}
