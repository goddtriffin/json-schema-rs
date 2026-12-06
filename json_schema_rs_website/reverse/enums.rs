use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;

/// A drawing: its shapes, in paint order.
#[derive(Deserialize, ToJsonSchema)]
pub struct Drawing {
    pub background: Color,
    pub shapes: Vec<Shape>,
    pub on_click: Action,
    pub on_key: Command,
}

/// A unit-only enum reads its names as strings, or as keys to `null`.
#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    Red,
    Green,
    Blue,
}

/// Internally tagged: the tag sits beside the variant's fields.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    Circle { radius: f64 },
    Rectangle { width: f64, height: f64 },
}

/// Adjacently tagged: the tag and the content are two keys.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "type", content = "value")]
pub enum Action {
    None,
    OpenUrl(String),
    Move { x: i32, y: i32 },
}

/// Externally tagged, serde's default: a unit variant is its name, any other variant an object
/// whose one key is its name.
#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Undo,
    Repeat(u32),
    Scale { factor: f64 },
}
