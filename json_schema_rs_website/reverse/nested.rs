use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;

/// A folder tree: each named type becomes a definition, referenced where it is used.
#[derive(Deserialize, ToJsonSchema)]
pub struct Folder {
    pub name: String,
    pub owner: Person,
    pub files: Vec<File>,
    /// A folder holds folders: a type that holds itself keeps its definition.
    pub folders: Vec<Folder>,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub owner: Person,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Person {
    pub name: String,
    pub email: String,
}
