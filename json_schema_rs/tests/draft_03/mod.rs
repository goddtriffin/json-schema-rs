//! A test-only reader of draft-03, by translation to draft-04: the validator reads no draft-03.
//!
//! Shared by the draft-03 target's unit tests (`json_schema_rs/src/reverse_code_gen/draft_03.rs`)
//! and its derive tests (`json_schema_rs_macro/tests/derive_target_draft_03.rs`), each including
//! this file with `#[path]`. `schema.json` is the official draft-03 metaschema.

use serde_json::{Value, json};

/// The official draft-03 metaschema, as published.
pub const METASCHEMA: &str = include_str!("schema.json");

/// `pointer`, a JSON Pointer into a draft-03 document, pointing at the same schema once the
/// document is translated by [`to_draft_04`].
fn translated_pointer(pointer: &str) -> String {
    let tokens: Vec<&str> = pointer.split('/').skip(1).collect();
    let mut out: Vec<&str> = Vec::new();
    let mut index: usize = 0;
    while index < tokens.len() {
        let token: &str = tokens[index];
        let next: Option<&str> = tokens.get(index + 1).copied();
        match token {
            "properties" | "patternProperties" | "definitions" | "dependencies" => {
                out.push(token);
                out.extend(next);
                index += 2;
            }
            "extends" => {
                out.push("allOf");
                index += 1;
            }
            "type" => {
                out.push("anyOf");
                index += 1;
            }
            "disallow" => {
                out.extend(["not", "anyOf"]);
                index += 1;
            }
            _ => {
                out.push(token);
                index += 1;
            }
        }
        // The index of `extends`, `type`, `disallow` or `items` that follows is kept.
        if matches!(token, "extends" | "type" | "disallow" | "items")
            && let Some(position) = tokens.get(index)
            && position.parse::<usize>().is_ok()
        {
            out.push(position);
            index += 1;
        }
    }
    out.iter()
        .fold(String::new(), |pointer: String, token: &&str| {
            format!("{pointer}/{token}")
        })
}

/// The branches of a draft-03 `type` or `disallow` value, as draft-04 schemas.
fn branches(value: Value) -> Vec<Value> {
    let entries: Vec<Value> = match value {
        Value::Array(entries) => entries,
        entry => vec![entry],
    };
    entries
        .into_iter()
        .map(|entry: Value| match entry {
            Value::String(name) if name == "any" => json!({}),
            Value::String(name) => json!({"type": name}),
            schema => schema,
        })
        .collect()
}

/// Whether the draft-03 `type` value needs `anyOf` in draft-04: it holds a schema or `any`.
fn needs_any_of(value: &Value) -> bool {
    match value {
        Value::String(name) => name == "any",
        Value::Array(entries) => entries
            .iter()
            .any(|entry: &Value| entry.is_object() || entry == "any"),
        _ => false,
    }
}

/// The draft-03 `document` read as draft-04, keyword by keyword. An explicit stack of JSON
/// Pointers into the translated document.
pub fn to_draft_04(mut document: Value) -> Value {
    let mut stack: Vec<String> = vec![String::new()];
    while let Some(at) = stack.pop() {
        let Some(Value::Object(schema)) = document.pointer_mut(&at) else {
            continue;
        };
        let mut children: Vec<String> = Vec::new();
        if let Some(extends) = schema.remove("extends") {
            let all_of: Vec<Value> = match extends {
                Value::Array(schemas) => schemas,
                schema => vec![schema],
            };
            children.extend((0..all_of.len()).map(|index: usize| format!("/allOf/{index}")));
            schema.insert("allOf".to_string(), Value::Array(all_of));
        }
        if schema.get("type").is_some_and(needs_any_of) {
            let any_of: Vec<Value> = branches(schema.remove("type").expect("type"));
            children.extend((0..any_of.len()).map(|index: usize| format!("/anyOf/{index}")));
            schema.insert("anyOf".to_string(), Value::Array(any_of));
        }
        if let Some(disallow) = schema.remove("disallow") {
            let any_of: Vec<Value> = branches(disallow);
            children.extend((0..any_of.len()).map(|index: usize| format!("/not/anyOf/{index}")));
            schema.insert("not".to_string(), json!({"anyOf": any_of}));
        }
        if let Some(divisor) = schema.remove("divisibleBy") {
            schema.insert("multipleOf".to_string(), divisor);
        }
        if let Some(Value::String(format)) = schema.get_mut("format") {
            match format.as_str() {
                "ip-address" => *format = "ipv4".to_string(),
                "host-name" => *format = "hostname".to_string(),
                _ => {}
            }
        }
        if let Some(Value::String(reference)) = schema.get_mut("$ref")
            && let Some(pointer) = reference.strip_prefix('#')
        {
            *reference = format!("#{}", translated_pointer(pointer));
        }
        if let Some(Value::Object(dependencies)) = schema.get_mut("dependencies") {
            for (name, dependency) in dependencies.iter_mut() {
                if let Value::String(property) = dependency {
                    *dependency = json!([property]);
                } else if dependency.is_object() {
                    children.push(format!("/dependencies/{name}"));
                }
            }
        }
        if !matches!(schema.get("required"), Some(Value::Array(_))) {
            schema.remove("required");
        }
        let mut required: Vec<Value> = Vec::new();
        if let Some(Value::Object(properties)) = schema.get_mut("properties") {
            for (name, property) in properties.iter_mut() {
                if let Value::Object(property) = property
                    && property.remove("required") == Some(Value::Bool(true))
                {
                    required.push(Value::String(name.clone()));
                }
            }
        }
        if !required.is_empty() {
            schema.insert("required".to_string(), Value::Array(required));
        }
        for keyword in ["properties", "patternProperties", "definitions"] {
            if let Some(Value::Object(entries)) = schema.get(keyword) {
                children.extend(
                    entries
                        .keys()
                        .map(|name: &String| format!("/{keyword}/{name}")),
                );
            }
        }
        for keyword in ["additionalProperties", "additionalItems", "items"] {
            match schema.get(keyword) {
                Some(Value::Object(_)) => children.push(format!("/{keyword}")),
                Some(Value::Array(items)) => children
                    .extend((0..items.len()).map(|index: usize| format!("/{keyword}/{index}"))),
                _ => {}
            }
        }
        stack.extend(
            children
                .into_iter()
                .map(|child: String| format!("{at}{child}")),
        );
    }
    if let Value::Object(root) = &mut document {
        root.insert(
            "$schema".to_string(),
            json!("http://json-schema.org/draft-04/schema#"),
        );
    }
    document
}

/// The draft-03 metaschema, read as draft-04. Draft-03's `uri` format admits a relative
/// reference (a `$ref` of `#/definitions/A`), which draft-04 names `uri-reference`.
pub fn metaschema() -> Value {
    let mut metaschema: Value = to_draft_04(serde_json::from_str(METASCHEMA).expect("metaschema"));
    for keyword in ["$ref", "id", "$schema"] {
        metaschema["properties"][keyword]["format"] = json!("uri-reference");
    }
    metaschema
}
