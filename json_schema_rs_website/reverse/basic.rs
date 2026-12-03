use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;

/// How the server listens.
#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// The host name to bind.
    pub host_name: String,
    /// The TCP port.
    pub port: u16,
    /// Requests served at once; the server picks when absent.
    pub max_connections: Option<u32>,
    /// Log every request.
    #[serde(default)]
    pub verbose: bool,
}
