//! Procedural macro `json_schema_to_rust!` and derives `ToJsonSchema` and `Deserialize` for
//! [json-schema-rs](https://docs.rs/json-schema-rs). Try it in the browser:
//! [jsonschemars.com](https://www.jsonschemars.com).
//!
//! `json_schema_to_rust!` generates self-validating Rust types from a schema:
//!
//! ```
//! use json_schema_rs_macro::json_schema_to_rust;
//!
//! json_schema_to_rust!(
//!     r#"{
//!         "type": "object",
//!         "properties": { "name": { "type": "string", "minLength": 1 } },
//!         "required": ["name"]
//!     }"#
//! );
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let root: schema_0::Root = serde_json::from_str(r#"{"name": "Ada"}"#)?;
//! assert_eq!("Ada", root.name.as_str());
//! assert!(serde_json::from_str::<schema_0::Root>(r#"{"name": ""}"#).is_err());
//! # Ok(())
//! # }
//! ```
//!
//! `#[derive(ToJsonSchema)]` emits a schema from a Rust type:
//!
//! ```
//! use json_schema_rs::ToJsonSchema;
//! use json_schema_rs_macro::ToJsonSchema;
//!
//! #[derive(serde::Deserialize, ToJsonSchema)]
//! struct Config {
//!     /// The server's host name.
//!     host: String,
//!     port: u16,
//! }
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let schema = Config::json_schema().expect("a schema");
//! let text: String = String::try_from(&schema)?;
//! let value: serde_json::Value = serde_json::from_str(&text)?;
//! assert_eq!("The server's host name.", value["properties"]["host"]["description"]);
//! # Ok(())
//! # }
//! ```
//!
//! # Usage
//!
//! `json_schema_to_rust!` needs the `codegen` feature, on by default. The derives do not: a crate
//! that only compiles generated code can depend on both crates with `default-features = false`,
//! and this crate then does not depend on the library, so the two compile in parallel. Pin both to
//! the same exact version with `=` (each derive checks it at compile time).
//!
//! Add `json-schema-rs` and `json-schema-rs-macro`, then invoke
//! `json_schema_to_rust!("path/to/schema.json")` or
//! `json_schema_to_rust!(r#"{"type":"object", ...}"#)`. A literal that starts with `{`, or is
//! `true` or `false` (a boolean schema), is inline JSON; any other literal is a path, relative to
//! `CARGO_MANIFEST_DIR` unless it is absolute. Each schema's types go in a module of their own
//! (`schema_<index>` for inline JSON, the sanitized file stem for a path, with `_2`, `_3`, ...
//! when another literal has the name, by `json_schema_rs::sanitizers::unique_module_names`), and
//! types several schemas share go in a module `shared`.
//!
//! Settings follow the schema literals as `name = value`, one per `CodeGenSettings` and
//! `JsonSchemaSettings` field except `shared_path`, `header` and `openapi_document_uri`, named like the builder methods
//! (`crates` for `external_crate`). A flag takes `true` / `false`, an enum its variant name and
//! `root_name`, `crate_path`, `macro_crate_path` and `openapi_schema` a string. The others take:
//!
//! - `extra_derives`: a list of derive paths, `[Hash, schemars::JsonSchema]`;
//! - `extra_attrs`: a list of attributes, each the text inside `#[...]`, `[non_exhaustive]`;
//! - `patch`: a map of type names, `{ Name = { rename = "New", derives = [..], attrs = [..] } }`;
//! - `convert`: `{ schema => path, .. }`, each schema JSON or a string of JSON;
//! - `replace`: `{ Name = path, .. }`;
//! - `crates`: `["[rename=]crate@version", ..]`.
//!
//! ```ignore
//! json_schema_to_rust!(
//!     "schemas/a.json",
//!     dedupe_mode = Disabled,
//!     unique_items = BTreeSet,
//!     forced_spec_version = Draft07,
//! );
//! ```
//!
//! `input_format = OpenApi` reads an `OpenAPI` 3.x document (`openapi_schema` names the root
//! component; a path input is the document's own URI, `openapi_document_uri`, which is no
//! setting). `openapi_operation_schemas = Included` also makes the inline schemas under `paths`
//! (callbacks included) and `webhooks` types (`CreatePetRequest`, `GetPetResponse200`). The macro reads JSON only: a YAML document (`petstore.yaml`) must be converted to
//! JSON first.
//!
//! A setting left out keeps the builder's default. An unknown setting, an unknown or ill-typed
//! value, a repeated setting, and `unique_items = IndexSet` or `map_type = IndexMap` without this
//! crate's `indexmap` feature are compile errors at their span.
//!
//! Cargo rebuilds the invoking crate when any schema file the macro read changes: every path
//! input and every file a schema `$ref`s.
//!
//! Generated structs and string enums derive this crate's `Deserialize`, which reads wide structs
//! in code that grows linearly with their fields and string enums from their strings only (see
//! [`macro@Deserialize`]).
//!
//! For reverse codegen (Rust → JSON Schema), use `#[derive(ToJsonSchema)]` on a struct or enum.
//! It describes the type as serde deserializes it, naming properties and enum values as serde
//! does (`#[serde(rename = "...")]` on a field or variant, else its name under the container's
//! `#[serde(rename_all = "...")]`). `#[json_schema(...)]` on the container sets its `title`,
//! `description` (else the doc comments), `comment` and `id`, `crate`, the library's path
//! (default `::json_schema_rs`), and `bound`, where predicates that replace the inferred `T:
//! ToJsonSchema` bounds of a generic type (each type parameter the schema reads; a skipped field, a
//! `schema_with` field or `PhantomData<T>` reads none). Each instantiation of a generic type is a
//! definition of its own, named schemars-style, using Rust type names (`Page_for_User`). `rename`
//! sets a type's name in `$defs` and `inline` writes it in place at each use; `example`, `extend` and
//! `deprecated` (also Rust's `#[deprecated]`) add keywords to a type or a named field; `repr`
//! describes an enum that `serde_repr` reads as its integers. `#[validate(...)]` and `#[garde(...)]`
//! rules become constraints with the setting `ReverseCodeGenSettings::validation_attributes`, and
//! are never an error. A key the
//! derive does not take where it is written (on the container, a field or a variant), a key given
//! twice, or a value of the wrong type is a compile error at that key or value, which lists the
//! keys that position takes and suggests the nearest.

#[cfg(feature = "codegen")]
mod codegen;
mod derive;
mod deserialize;
#[cfg(test)]
mod expansion_golden;
mod rename_rule;
#[cfg(feature = "codegen")]
mod settings;

#[cfg(feature = "codegen")]
use codegen::json_schema_to_rust_impl;
use derive::expand_to_json_schema;
use deserialize::expand_deserialize;
use json_schema_rs_reverse_core::codes::{self, Code};
use json_schema_rs_reverse_core::reader::crate_path;
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{DeriveInput, Result as SynResult};

/// A `transparent` type that holds only itself has no value, and does not compile:
///
/// ```compile_fail,E0391
/// #[derive(serde::Deserialize, json_schema_rs_macro::ToJsonSchema)]
/// #[serde(transparent)]
/// struct Endless(Box<Endless>);
/// ```
///
/// One that can end does:
///
/// ```
/// #[derive(serde::Deserialize, json_schema_rs_macro::ToJsonSchema)]
/// #[serde(transparent)]
/// struct Nested(Vec<Nested>);
/// ```
#[cfg(doctest)]
struct TransparentTypeThatHoldsItself;

/// Implements `json_schema_rs::ToJsonSchema` for a struct or enum: see the [crate docs](crate).
#[proc_macro_derive(ToJsonSchema, attributes(json_schema, validate, garde))]
pub fn derive_to_json_schema(input: TokenStream) -> TokenStream {
    let input: DeriveInput = match syn::parse(input) {
        Ok(input) => input,
        Err(e) => return compile_error(e, codes::RUST_SYNTAX),
    };
    let check: SynResult<TokenStream2> = version_check(&input);
    match expand_to_json_schema(&input).and_then(|stream| {
        let check: TokenStream2 = check?;
        Ok(quote! { #stream #check })
    }) {
        Ok(stream) => stream.into(),
        Err(e) => compile_error(e, codes::INVALID_ATTRIBUTE),
    }
}

/// `serde::Deserialize` for a struct with named fields or a string enum, as generated code
/// derives it. Each field reads through one call to a shared generic reader, so an optimized
/// build of a wide struct stays fast where serde's derive takes time superlinear in the field
/// count.
///
/// It reads a JSON object (a map, expecting `struct Name`) with serde's derive semantics and
/// error messages for the serde attributes codegen emits:
///
/// - container: `deny_unknown_fields`, `rename_all`, and `rename` (it names the type in
///   `expecting`, as in serde);
/// - field: `rename`, bare `default`, `deserialize_with`, `skip_serializing_if` (ignored), and
///   `flatten` for the map of additional properties (at most one field, with no `rename` or
///   `default`, not beside `deny_unknown_fields`; its `deserialize_with` reads each value).
///
/// On an enum of unit variants (a generated string enum) it reads each variant from its serde
/// name (variant `rename`, else its name under the container's `rename_all`) as a JSON string,
/// expecting `enum Name`, and from nothing else: serde's derive also reads `{"Name": null}`,
/// which the enum's schema rejects. Unknown strings get serde's `unknown variant` message. Its
/// serde attributes:
///
/// - container: `rename_all`, `rename` (it names the type in `expecting`), and
///   `deny_unknown_fields` (ignored: no variant has fields, and `extra_attrs` may put it on every
///   generated type);
/// - variant: `rename`.
///
/// Any other serde attribute, a generic type, an enum with a payload variant, a tuple or unit
/// struct, or two fields with one key (two variants with one name) is a compile error.
/// `#[json_schema(crate = "path")]` names the library's path (default `::json_schema_rs`).
#[proc_macro_derive(Deserialize, attributes(serde, json_schema))]
pub fn derive_deserialize(input: TokenStream) -> TokenStream {
    let input: DeriveInput = match syn::parse(input) {
        Ok(input) => input,
        Err(e) => return compile_error(e, codes::RUST_SYNTAX),
    };
    match expand_deserialize(&input).and_then(|stream| {
        let check: TokenStream2 = version_check(&input)?;
        Ok(quote! { #stream #check })
    }) {
        Ok(stream) => stream.into(),
        Err(e) => compile_error(e, codes::INVALID_ATTRIBUTE),
    }
}

/// `error` as `compile_error!`s. Those syn raised itself have no code: they get `fallback`'s.
fn compile_error(error: syn::Error, fallback: Code) -> TokenStream {
    codes::coded(error, fallback).to_compile_error().into()
}

/// The compile-time check that the library (at its `#[json_schema(crate = "...")]` path) is this crate's release
/// (see `json_schema_rs::__check_macro_version`); each derive appends it to its expansion.
fn version_check(input: &DeriveInput) -> SynResult<TokenStream2> {
    let krate: syn::Path = crate_path(&input.attrs)?;
    let version: &str = env!("CARGO_PKG_VERSION");
    let mismatch: String = version_mismatch_message(version);
    Ok(quote! { const _: () = #krate::__check_macro_version(#version, #mismatch); })
}

/// The error a derive gives when the library is not `version`, this crate's own: the library cannot name the
/// macro's version itself, so the macro builds the message.
fn version_mismatch_message(version: &str) -> String {
    codes::MACRO_VERSION_MISMATCH.label(format!(
        "json-schema-rs-macro {version} needs json-schema-rs {version} exactly, but this build has another \
         json-schema-rs version. Pin both to the same exact version with `=`: json-schema-rs = \"={version}\" \
         and json-schema-rs-macro = \"={version}\" in Cargo.toml"
    ))
}

/// Generates Rust types from JSON Schema literals and settings: see the [crate docs](crate). Needs
/// the `codegen` feature (on by default).
#[cfg(feature = "codegen")]
#[proc_macro]
pub fn json_schema_to_rust(input: TokenStream) -> TokenStream {
    let result = json_schema_to_rust_impl(input.into());
    match result {
        Ok(stream) => proc_macro::TokenStream::from(stream),
        Err(e) => compile_error(
            e,
            codegen::code(json_schema_rs::diagnostics::INVALID_MACRO_INPUT),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::version_mismatch_message;

    #[test]
    fn version_mismatch_message_names_the_version_and_the_fix() {
        assert_eq!(
            version_mismatch_message("1.2.3"),
            "[JSRS05040] macro-version-mismatch: json-schema-rs-macro 1.2.3 needs json-schema-rs 1.2.3 exactly, but this build has another \
             json-schema-rs version. Pin both to the same exact version with `=`: json-schema-rs = \"=1.2.3\" \
             and json-schema-rs-macro = \"=1.2.3\" in Cargo.toml"
        );
    }
}
