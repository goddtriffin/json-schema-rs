use chrono::{DateTime, NaiveDate, Utc};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// An order: maps, sets, and the `chrono` and `uuid` types (features of the same name).
#[derive(Deserialize, ToJsonSchema)]
pub struct Order {
    pub id: Uuid,
    pub placed_at: DateTime<Utc>,
    pub deliver_on: NaiveDate,
    /// Product code to quantity.
    pub items: HashMap<String, u32>,
    pub tags: BTreeSet<String>,
    /// Anything the client sends along.
    pub metadata: serde_json::Value,
}
