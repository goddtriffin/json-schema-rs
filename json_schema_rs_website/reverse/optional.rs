use json_schema_rs::Nullable;
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;

/// A partial update to a user: what each field may hold, and whether it is required.
#[derive(Deserialize, ToJsonSchema)]
pub struct UserPatch {
    /// Required, never null.
    pub id: u64,
    /// Optional: absent means "leave it".
    pub name: Option<String>,
    /// Optional, and null clears it.
    #[serde(default)]
    pub nickname: Nullable<String>,
    /// Optional: absent means the default, which the schema states.
    #[serde(default = "default_page_size")]
    #[json_schema(default = 20)]
    pub page_size: u8,
}

fn default_page_size() -> u8 {
    20
}
