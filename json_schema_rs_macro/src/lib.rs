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
//! `JsonSchemaSettings` field except `shared_path` and `header`, named like the builder methods
//! (`crates` for `external_crate`). A flag takes `true` / `false`, an enum its variant name and
//! `root_name`, `crate_path` and `macro_crate_path` a string. The others take:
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
//! definition of its own, named schemars-style, using Rust type names (`Page_for_User`). A key the
//! derive does not take where it is written (on the container, a field or a variant), a key given
//! twice, or a value of the wrong type is a compile error at that key or value, which lists the
//! keys that position takes and suggests the nearest.

mod derive;
mod deserialize;
mod rename_rule;
mod settings;

use derive::expand_to_json_schema;
use deserialize::expand_deserialize;
use json_schema_rs::sanitizers::{path_stem, unique_module_names};
use json_schema_rs::{
    CodeGenBackend, CodeGenInput, FileRetriever, JsonSchemaSettings, Retrieve, RetrieveError,
    Schema, file_path, file_uri,
};
use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use serde_json::Value;
use settings::{MacroSettings, SettingArg};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use syn::parse::{Parse, ParseStream};
use syn::{DeriveInput, LitStr, Result as SynResult, Token};

/// The macro's arguments: one or more string literals (paths or inline JSON), then any settings
/// (`name = value`, see [`settings`]), separated by commas, with an optional trailing comma.
struct MacroInput {
    literals: Vec<LitStr>,
    settings: Vec<SettingArg>,
}

impl Parse for MacroInput {
    fn parse(input: ParseStream<'_>) -> SynResult<Self> {
        let mut literals: Vec<LitStr> = vec![input.parse()?];
        let mut settings: Vec<SettingArg> = Vec::new();
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            if input.peek(LitStr) {
                let literal: LitStr = input.parse()?;
                if !settings.is_empty() {
                    return Err(syn::Error::new(
                        literal.span(),
                        "schema literals come before the settings",
                    ));
                }
                literals.push(literal);
            } else {
                settings.push(input.parse()?);
            }
        }
        Ok(MacroInput { literals, settings })
    }
}

/// A [`FileRetriever`] that records the `file:` URI of every document it returns, so the macro
/// can tell Cargo which files the expansion depends on.
struct TrackingRetriever {
    inner: FileRetriever,
    retrieved: RefCell<Vec<String>>,
}

impl Retrieve for TrackingRetriever {
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
        let document: Value = self.inner.retrieve(uri)?;
        self.retrieved.borrow_mut().push(uri.to_string());
        Ok(document)
    }
}

/// The argument of `include_bytes!` for a file at `relative` (`/`-separated) inside the crate's
/// directory: `concat!(env!("CARGO_MANIFEST_DIR"), "/relative")`, so the expansion names no
/// absolute path of this machine.
fn manifest_relative(relative: &str) -> proc_macro2::TokenStream {
    let suffix: String = format!("/{relative}");
    quote! { concat!(env!("CARGO_MANIFEST_DIR"), #suffix) }
}

/// The argument of `include_bytes!` for a retrieved file (canonical `path`): relative to the
/// crate's canonical directory `manifest_root`, which the [`FileRetriever`] keeps it inside; the
/// absolute path only if it is somehow outside or not UTF-8.
fn retrieved_path(manifest_root: &Path, path: &Path) -> proc_macro2::TokenStream {
    let relative: Option<String> = path.strip_prefix(manifest_root).ok().and_then(|relative| {
        relative
            .components()
            .map(|component| component.as_os_str().to_str())
            .collect::<Option<Vec<&str>>>()
            .map(|parts| parts.join("/"))
    });
    if let Some(relative) = relative {
        manifest_relative(&relative)
    } else {
        let absolute: String = path.to_string_lossy().into_owned();
        quote! { #absolute }
    }
}

/// Add `error` to `errors`, the errors found so far (each becomes its own compile error).
fn push_error(errors: &mut Option<syn::Error>, error: syn::Error) {
    match errors {
        Some(all) => all.combine(error),
        None => *errors = Some(error),
    }
}

/// The parsed input schemas, each with its retrieval URI, the module name and span for each,
/// and the `include_bytes!` argument for each path input.
struct LoadedSchemas {
    schemas: Vec<(Schema, Option<String>)>,
    mod_names: Vec<(String, Span)>,
    tracked: Vec<proc_macro2::TokenStream>,
}

/// Read and parse every schema literal (inline JSON or a path relative to `manifest_dir`).
fn load_schemas(
    literals: &[LitStr],
    manifest_dir: &str,
    json_schema_settings: &JsonSchemaSettings,
) -> SynResult<LoadedSchemas> {
    let mut tracked: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut schemas: Vec<(Schema, Option<String>)> = Vec::with_capacity(literals.len());
    // Each schema's unsanitized module name (its file stem) and literal span; named together at
    // the end, so adding a literal never renames another's module.
    let mut stems: Vec<(String, proc_macro2::Span)> = Vec::with_capacity(literals.len());

    // Every literal is read and parsed, so one build reports every problem (DESIGN.md, *Entry
    // points*).
    let mut errors: Option<syn::Error> = None;
    for (index, lit) in literals.iter().enumerate() {
        let s = lit.value();
        let s = s.trim();
        let inline: bool = s.starts_with('{') || s == "true" || s == "false";
        let (json_str, stem, uri): (String, String, Option<String>) = if inline {
            (s.to_string(), format!("schema_{index}"), None)
        } else {
            let path = std::path::Path::new(manifest_dir).join(s);
            let contents: String = match std::fs::read_to_string(&path) {
                Ok(contents) => contents,
                Err(e) => {
                    push_error(
                        &mut errors,
                        syn::Error::new(lit.span(), format!("failed to read schema file {s}: {e}")),
                    );
                    continue;
                }
            };
            // The file's own URI is the base for its relative `$ref`s to sibling files.
            let uri: Option<String> = path.canonicalize().ok().as_deref().and_then(file_uri);
            tracked.push(if Path::new(s).is_absolute() {
                quote! { #s }
            } else {
                manifest_relative(s)
            });
            (contents, path_stem(s).to_string(), uri)
        };

        // One error per problem, at the literal and with no prefix (DESIGN.md, *Entry points*).
        match Schema::new_from_str(&json_str, json_schema_settings) {
            Ok(schema) => {
                schemas.push((schema, uri));
                stems.push((stem, lit.span()));
            }
            Err(parse_errors) => {
                for parse_error in parse_errors {
                    push_error(
                        &mut errors,
                        syn::Error::new(lit.span(), parse_error.to_string()),
                    );
                }
            }
        }
    }
    if let Some(errors) = errors {
        return Err(errors);
    }
    let names: Vec<&str> = stems.iter().map(|(stem, _)| stem.as_str()).collect();
    let mod_names: Vec<(String, Span)> = unique_module_names(&names)
        .into_iter()
        .zip(stems.iter().map(|(_, span)| *span))
        .collect();
    Ok(LoadedSchemas {
        schemas,
        mod_names,
        tracked,
    })
}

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
#[proc_macro_derive(ToJsonSchema, attributes(json_schema))]
pub fn derive_to_json_schema(input: TokenStream) -> TokenStream {
    let input: DeriveInput = syn::parse_macro_input!(input as DeriveInput);
    match expand_to_json_schema(input) {
        Ok(stream) => stream.into(),
        Err(e) => e.to_compile_error().into(),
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
    let input: DeriveInput = syn::parse_macro_input!(input as DeriveInput);
    match expand_deserialize(&input) {
        Ok(stream) => stream.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Generates Rust types from JSON Schema literals and settings: see the [crate docs](crate).
#[proc_macro]
pub fn json_schema_to_rust(input: TokenStream) -> TokenStream {
    let result = json_schema_to_rust_impl(input.into());
    match result {
        Ok(stream) => proc_macro::TokenStream::from(stream),
        Err(e) => syn::Error::to_compile_error(&e).into(),
    }
}

fn json_schema_to_rust_impl(
    input: proc_macro2::TokenStream,
) -> SynResult<proc_macro2::TokenStream> {
    let schema_inputs: MacroInput = syn::parse2(input)?;
    let settings: MacroSettings = settings::resolve(&schema_inputs.settings)?;
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map_err(|_| syn::Error::new(Span::call_site(), "CARGO_MANIFEST_DIR not set"))?;

    // Every file read here is also `include_bytes!`ed into an unused constant, so Cargo rebuilds
    // the crate when it changes (DESIGN.md, *Entry points*).
    let mut tracked: Vec<proc_macro2::TokenStream> = Vec::new();

    let LoadedSchemas {
        schemas,
        mod_names,
        tracked: input_files,
    } = load_schemas(
        &schema_inputs.literals,
        &manifest_dir,
        &settings.json_schema,
    )?;
    tracked.extend(input_files);

    // `$ref`s to files that are not macro inputs are read from inside the crate's directory.
    let retriever: TrackingRetriever = TrackingRetriever {
        inner: FileRetriever::new(&manifest_dir),
        retrieved: RefCell::new(Vec::new()),
    };
    let mut input: CodeGenInput<'_> = CodeGenInput::new()
        .retriever(&retriever)
        .settings(settings.json_schema.clone());
    for (schema, uri) in &schemas {
        input = match uri {
            Some(uri) => input.schema_at(uri.clone(), schema),
            None => input.schema(schema),
        };
    }
    let backend = json_schema_rs::RustBackend;
    let output: json_schema_rs::GenerateRustOutput =
        backend
            .generate(&input, &settings.code_gen)
            .map_err(|e| syn::Error::new(Span::call_site(), format!("codegen failed: {e}")))?;

    drop(input);
    let manifest_root: PathBuf = Path::new(&manifest_dir)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&manifest_dir));
    let retrieved_files: BTreeSet<PathBuf> = retriever
        .retrieved
        .into_inner()
        .iter()
        .filter_map(|uri| file_path(uri))
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    tracked.extend(
        retrieved_files
            .iter()
            .map(|path| retrieved_path(&manifest_root, path)),
    );

    let mut modules = Vec::new();
    if let Some(shared_bytes) = &output.shared {
        let rust_str = String::from_utf8(shared_bytes.clone()).map_err(|e| {
            syn::Error::new(Span::call_site(), format!("shared code was not UTF-8: {e}"))
        })?;
        let file: syn::File = syn::parse_str(&rust_str).map_err(|e| {
            syn::Error::new(Span::call_site(), format!("shared Rust did not parse: {e}"))
        })?;
        let items = &file.items;
        modules.push(quote! {
            pub mod shared {
                #(#items)*
            }
        });
    }
    for ((mod_name, span), bytes) in mod_names.into_iter().zip(output.per_schema) {
        let rust_str = String::from_utf8(bytes)
            .map_err(|e| syn::Error::new(span, format!("generated code was not UTF-8: {e}")))?;

        let file: syn::File = syn::parse_str(&rust_str)
            .map_err(|e| syn::Error::new(span, format!("generated Rust did not parse: {e}")))?;

        let items = &file.items;
        let mod_ident = syn::Ident::new(&mod_name, span);
        modules.push(quote! {
            pub mod #mod_ident {
                #(#items)*
            }
        });
    }

    Ok(quote! {
        #(const _: &[u8] = include_bytes!(#tracked);)*
        #(#modules)*
    })
}

#[cfg(test)]
mod tests {
    use super::{json_schema_to_rust_impl, manifest_relative, retrieved_path};
    use proc_macro2::TokenStream;
    use std::path::Path;
    use std::str::FromStr;

    /// The messages of the errors the macro reports for arguments `source`, each with its line
    /// (1-based) and column (0-based); empty when it expands.
    fn expansion_errors(source: &str) -> Vec<(String, usize, usize)> {
        let tokens: TokenStream = TokenStream::from_str(source).expect("tokenize");
        match json_schema_to_rust_impl(tokens) {
            Ok(_) => Vec::new(),
            Err(errors) => errors
                .into_iter()
                .map(|error| {
                    let start = error.span().start();
                    (error.to_string(), start.line, start.column)
                })
                .collect(),
        }
    }

    #[test]
    fn settings_after_literals_with_trailing_comma_expand() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"string"}"#, r#"{"type":"integer"}"#, dedupe_mode = Disabled, self_validating = false,"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn literal_after_setting_is_an_error_at_the_literal() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "schema literals come before the settings".to_string(),
            1,
            48,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"string"}"#, dedupe_mode = Disabled, r#"{"type":"integer"}"#"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn setting_without_value_is_an_error() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "expected a setting value: `true`, `false`, a variant name, a string, `[..]` or `{..}`"
                .to_string(),
            1,
            38,
        )];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string"}"#, dedupe_mode = 3"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn disallow_unknown_fields_rejects_unknown_key() {
        let expected: Vec<(String, usize, usize)> =
            vec![(r#"unknown keyword "colour" at root"#.to_string(), 1, 0)];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"string","colour":"blue"}"#, disallow_unknown_fields = true"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_unknown_key_is_its_own_error() {
        let expected: Vec<(String, usize, usize)> = vec![
            (r#"unknown keyword "colour" at root"#.to_string(), 1, 0),
            (
                r#"unknown keyword "size" at /properties/a"#.to_string(),
                1,
                0,
            ),
        ];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"colour":"blue","properties":{"a":{"size":1}}}"#, disallow_unknown_fields = true"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_failing_literal_is_reported() {
        let expected: Vec<(String, usize, usize)> = vec![
            (
                "invalid JSON Schema: invalid type: string \"x\", expected a JSON number at line 1 \
                 column 14"
                    .to_string(),
                1,
                0,
            ),
            (
                "failed to read schema file missing.json: No such file or directory (os error 2)"
                    .to_string(),
                1,
                22,
            ),
            (
                "invalid JSON Schema: invalid type: string \"y\", expected a JSON number at line 1 \
                 column 14"
                    .to_string(),
                1,
                38,
            ),
        ];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"minimum":"x"}"#, "missing.json", r#"{"maximum":"y"}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_key_is_ignored_by_default() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string","colour":"blue"}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_schema_uri_reject_rejects_unrecognised_schema() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"unknown $schema "https://example.com/meta""#.to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"$schema":"https://example.com/meta","type":"string"}"#, unknown_schema_uri = Reject"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn metaschema_check_validate_rejects_a_nonconforming_schema() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"object","required":["a","a"]}"#, metaschema_check = Validate"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nonconforming_schema_expands_without_metaschema_check() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"object","required":["a","a"]}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_bounds_boolean_modifier_accepts_boolean_exclusive_minimum() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"integer","minimum":5,"exclusiveMinimum":true}"#, exclusive_bounds = BooleanModifier"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_exclusive_minimum_is_an_error_by_default() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "invalid JSON Schema: invalid type: boolean `true`, expected a \
             JSON number at line 1 column 53"
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"integer","minimum":5,"exclusiveMinimum":true}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unrecognised_schema_falls_back_by_default() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"$schema":"https://example.com/meta","type":"string"}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn settings_errors_are_reported_together() {
        let expected: Vec<(String, usize, usize)> = vec![
            (
                "unknown setting `dedupe`; expected `model_name_source`, `dedupe_mode`, \
                 `unknown_properties`, `unique_items`, `map_type`, `flatten_single_entry_combinators`, \
                 `self_validating`, `constrained_newtypes`, `builders`, `string_enum_impls`, `schema_defaults`, `format_types`, `extra_derives`, `extra_attrs`, \
                 `patch`, `convert`, `replace`, `crates`, `unknown_crates`, `root_name`, `visibility`, `crate_path`, `macro_crate_path`, `disallow_unknown_fields`, \
                 `forced_spec_version`, `default_spec_version`, `format_mode`, `content_mode`, `unknown_formats`, \
                 `integer_semantics`, `exclusive_bounds`, `ref_siblings`, `unknown_schema_uri` or `metaschema_check`"
                    .to_string(),
                1,
                24,
            ),
            (
                "unknown value `List` for `unique_items`; expected `Vec`, `HashSet`, `BTreeSet` \
                 or `IndexSet`"
                    .to_string(),
                1,
                54,
            ),
        ];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string"}"#, dedupe = Full, unique_items = List"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn manifest_relative_joins_manifest_dir_env() {
        let expected: String =
            r#"concat ! (env ! ("CARGO_MANIFEST_DIR") , "/schemas/a.json")"#.to_string();
        let actual: String = manifest_relative("schemas/a.json").to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    #[cfg(not(windows))]
    fn retrieved_path_inside_crate_is_manifest_relative() {
        let expected: String =
            r#"concat ! (env ! ("CARGO_MANIFEST_DIR") , "/schemas/sub/b.json")"#.to_string();
        let actual: String = retrieved_path(
            Path::new("/work/crate"),
            Path::new("/work/crate/schemas/sub/b.json"),
        )
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    #[cfg(not(windows))]
    fn retrieved_path_outside_crate_is_absolute() {
        let expected: String = r#""/elsewhere/b.json""#.to_string();
        let actual: String =
            retrieved_path(Path::new("/work/crate"), Path::new("/elsewhere/b.json")).to_string();
        assert_eq!(expected, actual);
    }
}
