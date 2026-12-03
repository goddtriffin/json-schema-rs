use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use std::net::Ipv4Addr;

/// A sign-up form, its rules written beside each field.
#[derive(Deserialize, ToJsonSchema)]
pub struct SignUp {
    #[json_schema(min_length = 3, max_length = 20, pattern = "^[a-z0-9_]+$")]
    pub username: String,
    #[json_schema(minimum = 13, maximum = 130)]
    pub age: u8,
    #[json_schema(exclusive_minimum = 0, multiple_of = 0.01)]
    pub deposit: f64,
    #[json_schema(min_items = 1, max_items = 5, unique_items)]
    pub interests: Vec<String>,
    /// A type the library maps gives its `format`.
    pub signup_ip: Ipv4Addr,
    #[json_schema(deprecated)]
    pub referral_code: Option<String>,
}
