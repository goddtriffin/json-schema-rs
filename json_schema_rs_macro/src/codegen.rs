//! `json_schema_to_rust!`: codegen at compile time (the `codegen` feature, which the derives do not
//! need).

use crate::settings::{self, MacroSettings, SettingArg};
use json_schema_rs::diagnostics::{self, Diagnostic, HasDiagnostic};
use json_schema_rs::sanitizers::{path_stem, unique_module_names};
use json_schema_rs::{
    CodeGenBackend, CodeGenInput, FileRetriever, InputFormat, JsonSchemaSettings, Retrieve,
    RetrieveError, Schema, file_path, file_uri,
};
use json_schema_rs_reverse_core::codes::Code;
use proc_macro2::Span;
use quote::quote;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use syn::parse::{Parse, ParseStream};
use syn::{LitStr, Result as SynResult, Token};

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
                        label(
                            diagnostics::INVALID_MACRO_INPUT,
                            "schema literals come before the settings",
                        ),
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
pub(crate) fn push_error(errors: &mut Option<syn::Error>, error: syn::Error) {
    match errors {
        Some(all) => all.combine(error),
        None => *errors = Some(error),
    }
}

/// `message` after `diagnostic`'s code and name (see [`Code::label`]).
pub(crate) fn label(diagnostic: &'static Diagnostic, message: impl std::fmt::Display) -> String {
    code(diagnostic).label(message)
}

/// The code and name of a registry entry.
pub(crate) const fn code(diagnostic: &'static Diagnostic) -> Code {
    Code {
        code: diagnostic.code,
        name: diagnostic.name,
    }
}

/// Add each problem `error` reports to `errors`, at `span`, with its own code and `prefix` before its message.
fn push_problems<E: HasDiagnostic + std::fmt::Display>(
    errors: &mut Option<syn::Error>,
    span: Span,
    error: &E,
    prefix: &str,
) {
    for (diagnostic, problem) in error.problems() {
        push_error(
            errors,
            syn::Error::new(
                span,
                label(diagnostic, format!("{prefix}{}", message(&problem))),
            ),
        );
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
                        syn::Error::new(
                            lit.span(),
                            label(
                                diagnostics::READ_FAILED,
                                format!("failed to read schema file {s}: {e}"),
                            ),
                        ),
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

        // An OpenAPI document's own file URI, so a `$ref` that spells out its file name is local.
        let document_settings: JsonSchemaSettings;
        let parse_settings: &JsonSchemaSettings = match &uri {
            Some(uri) if json_schema_settings.input_format == InputFormat::OpenApi => {
                document_settings = JsonSchemaSettings {
                    openapi_document_uri: Some(uri.clone()),
                    ..json_schema_settings.clone()
                };
                &document_settings
            }
            _ => json_schema_settings,
        };
        // One error per problem, at the literal and with no prefix (DESIGN.md, *Entry points*).
        match Schema::new_from_str(&json_str, parse_settings) {
            Ok(schema) => {
                schemas.push((schema, uri));
                stems.push((stem, lit.span()));
            }
            Err(parse_errors) => {
                for parse_error in parse_errors {
                    push_problems(&mut errors, lit.span(), &parse_error, "");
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

/// The items of `code`, the `what` code codegen wrote. An error here is a bug in codegen.
fn parse_generated(code: Vec<u8>, span: Span, what: &str) -> SynResult<Vec<syn::Item>> {
    let unparsable = |problem: String| {
        syn::Error::new(span, label(diagnostics::UNPARSABLE_GENERATED_CODE, problem))
    };
    let text: String = String::from_utf8(code)
        .map_err(|e| unparsable(format!("{what} code was not UTF-8: {e}")))?;
    let file: syn::File =
        syn::parse_str(&text).map_err(|e| unparsable(format!("{what} Rust did not parse: {e}")))?;
    Ok(file.items)
}

pub(crate) fn json_schema_to_rust_impl(
    input: proc_macro2::TokenStream,
) -> SynResult<proc_macro2::TokenStream> {
    let schema_inputs: MacroInput = syn::parse2(input)?;
    let settings: MacroSettings = settings::resolve(&schema_inputs.settings)?;
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| {
        syn::Error::new(
            Span::call_site(),
            label(
                diagnostics::MISSING_MANIFEST_DIR,
                "CARGO_MANIFEST_DIR not set",
            ),
        )
    })?;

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
        match backend.generate(&input, &settings.code_gen) {
            Ok(output) => output,
            Err(error) => {
                let mut errors: Option<syn::Error> = None;
                push_problems(&mut errors, Span::call_site(), &error, "codegen failed: ");
                // A single error reports itself, and a list of them is an `ErrorList`.
                return Err(errors.expect("a problem: an `ErrorList` is never empty"));
            }
        };

    drop(input);
    let manifest_root: PathBuf = Path::new(&manifest_dir)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&manifest_dir));
    let retrieved_files: BTreeSet<PathBuf> = retriever
        .retrieved
        .into_inner()
        .iter()
        .filter_map(|uri| file_path(uri).ok())
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    tracked.extend(
        retrieved_files
            .iter()
            .map(|path| retrieved_path(&manifest_root, path)),
    );

    let mut modules = Vec::new();
    if let Some(shared) = output.shared {
        let items: Vec<syn::Item> = parse_generated(shared, Span::call_site(), "shared")?;
        modules.push(quote! {
            pub mod shared {
                #(#items)*
            }
        });
    }
    for ((mod_name, span), code) in mod_names.into_iter().zip(output.per_schema) {
        let items: Vec<syn::Item> = parse_generated(code, span, "generated")?;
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

/// `error`'s message, a lenient setting's fix in the macro's words (the setting to add) in place
/// of the library's (DESIGN.md, *Lenient `$ref` spelling*).
fn message(error: &str) -> String {
    diagnostics::spell_fixes(
        error,
        "add `lenient_refs = true`",
        "add `lenient_booleans = true`",
    )
}

#[cfg(test)]
mod tests {
    use super::{code, json_schema_to_rust_impl, manifest_relative, retrieved_path};
    use crate::deserialize::expand_deserialize;
    use json_schema_rs::diagnostics;
    use json_schema_rs_reverse_core::codes;
    use proc_macro2::TokenStream;
    use quote::ToTokens as _;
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

    /// The codes, each once in a row, of the errors this crate's `Deserialize` and `json_schema_to_rust!` report for the Rust file
    /// `source`.
    fn source_codes(source: &str) -> Vec<String> {
        let file: syn::File = syn::parse_file(source).expect("an example is Rust");
        let mut found: Vec<String> = Vec::new();
        for item in file.items {
            let expanded: syn::Result<TokenStream> = match item {
                syn::Item::Macro(item) if item.mac.path.is_ident("json_schema_to_rust") => {
                    json_schema_to_rust_impl(item.mac.tokens).map_err(|error| {
                        codes::coded(error, code(diagnostics::INVALID_MACRO_INPUT))
                    })
                }
                item => syn::parse2::<syn::DeriveInput>(item.into_token_stream())
                    .and_then(|input: syn::DeriveInput| {
                        let derives: bool = input.attrs.iter().any(|attr: &syn::Attribute| {
                            attr.path().is_ident("derive")
                                && attr
                                    .parse_args::<syn::Path>()
                                    .is_ok_and(|path: syn::Path| path.is_ident("Deserialize"))
                        });
                        if derives {
                            expand_deserialize(&input)
                        } else {
                            Ok(TokenStream::new())
                        }
                    })
                    .map_err(|error| codes::coded(error, codes::INVALID_ATTRIBUTE)),
            };
            if let Err(errors) = expanded {
                found.extend(errors.into_iter().map(|error: syn::Error| {
                    codes::split(&error.to_string()).map_or_else(
                        || format!("no code: {error}"),
                        |(number, _): (u16, &str)| format!("JSRS{number:05}"),
                    )
                }));
            }
        }
        found.dedup();
        found
    }

    /// The registry's Rust examples of this crate's compile errors: the CLI's tests run the others
    /// (reverse codegen's).
    #[test]
    fn registry_examples_report_their_diagnostic_and_their_fix_does_not() {
        let mut expected: Vec<(&str, Vec<String>, Vec<String>)> = Vec::new();
        let mut actual: Vec<(&str, Vec<String>, Vec<String>)> = Vec::new();
        for diagnostic in diagnostics::ALL {
            if diagnostic.area == diagnostics::Area::ReverseCodegen {
                continue;
            }
            if let Some(diagnostics::Example::Rust { failing, fixed, .. }) = diagnostic.example() {
                expected.push((
                    diagnostic.code,
                    vec![diagnostic.code.to_string()],
                    Vec::new(),
                ));
                actual.push((diagnostic.code, source_codes(failing), source_codes(fixed)));
            }
        }
        assert!(
            !expected.is_empty(),
            "the registry has examples of this crate's errors"
        );
        assert_eq!(expected, actual);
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
            "[JSRS03038] invalid-macro-input: schema literals come before the settings".to_string(),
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
            "[JSRS03041] invalid-macro-setting: expected a setting value: `true`, `false`, a variant name, a string, `[..]` or `{..}`"
                .to_string(),
            1,
            38,
        )];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string"}"#, dedupe_mode = 3"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_kind_inside_a_setting_s_value_is_an_error_at_it() {
        let error = |message: &str, column: usize| -> Vec<(String, usize, usize)> {
            vec![(message.to_string(), 1, column)]
        };
        let expected: Vec<Vec<(String, usize, usize)>> = vec![
            error(
                "[JSRS03041] invalid-macro-setting: expected string literal",
                16,
            ),
            error(
                "[JSRS03041] invalid-macro-setting: expected one of: `for`, parentheses, `unsafe`, `fn`, `extern`, identifier, `::`, `<`, `dyn`, square brackets, `*`, `&`, `!`, `impl`, `_`, lifetime",
                25,
            ),
            error("[JSRS03041] invalid-macro-setting: expected `=>`", 21),
            error("[JSRS03041] invalid-macro-setting: expected identifier", 23),
        ];
        let actual: Vec<Vec<(String, usize, usize)>> = [
            r#""{}", crates = [1]"#,
            r#""{}", replace = { Root = 1 }"#,
            r#""{}", convert = { {} 1 }"#,
            r#""{}", extra_derives = [1]"#,
        ]
        .iter()
        .map(|source: &&str| expansion_errors(source))
        .collect();
        assert_eq!(expected, actual);
    }

    /// The value's own code stays, at any depth; outside a value there is none here, so the entry point
    /// gives `invalid-macro-input`.
    #[test]
    fn only_errors_without_a_code_inside_a_value_become_invalid_macro_setting() {
        let expected: Vec<String> = vec![
            "[JSRS03041] invalid-macro-setting: expected a setting value: `true`, `false`, a variant name, a string, `[..]` or `{..}`".to_string(),
            "[JSRS03012] invalid-conversion-schema: conversion schema is not JSON: expected ident at line 1 column 2".to_string(),
            "expected `=`".to_string(),
            "expected `,`".to_string(),
        ];
        let actual: Vec<String> = [
            r#""{}", patch = { Root = { rename = 1 } }"#,
            r#""{}", convert = { nope => u8 }"#,
            r#""{}", dedupe_mode Full"#,
            r#""{}", dedupe_mode = Full 1"#,
        ]
        .iter()
        .flat_map(|source: &&str| expansion_errors(source))
        .map(|(message, _, _): (String, usize, usize)| message)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_with_a_key_given_twice_is_an_error() {
        let error = |key: &str, column: usize| -> Vec<(String, usize, usize)> {
            vec![(
                format!(
                    "[JSRS01001] invalid-json: invalid JSON Schema: duplicate field `{key}` at line 1 column {column}"
                ),
                1,
                0,
            )]
        };
        let expected: [Vec<(String, usize, usize)>; 4] = [
            error("type", 23),
            error("a", 25),
            error("k", 17),
            error("a", 30),
        ];
        let actual: [Vec<(String, usize, usize)>; 4] = [
            r##"r#"{"type":"string","type":"number"}"#"##,
            r##"r#"{"properties":{"a":{},"a":{}}}"#"##,
            r##"r#"{"x-a":{"k":1,"k":2}}"#"##,
            r##"r#"{"properties":{"a":{},"\u0061":{}}}"#"##,
        ]
        .map(expansion_errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn disallow_unknown_fields_rejects_unknown_key() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"[JSRS01002] disallowed-unknown-keyword: unknown keyword "colour" at root"#
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"type":"string","colour":"blue"}"#, disallow_unknown_fields = true"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_with_angle_brackets_names_the_lenient_refs_setting() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "[JSRS06020] ref-needs-encoding: codegen failed: schema at index 0: $ref \"#/$defs/A<B>\" at root is not a valid URI reference (unexpected character at index 9): it holds characters a URI may not hold; add `lenient_refs = true` to read it as \"#/$defs/A%3CB%3E\""
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r###"r##"{"$defs":{"A<B>":{"type":"string"}},"$ref":"#/$defs/A<B>"}"##"###,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_expands_ref_with_angle_brackets() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r###"r##"{"$defs":{"A<B>":{"type":"string"}},"$ref":"#/$defs/A<B>"}"##, lenient_refs = true"###,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_subschema_names_the_lenient_booleans_setting() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "[JSRS01026] boolean-subschema: invalid \"properties\" value {\"a\":true} at root: expected an object whose values are schemas (objects); boolean schemas came in draft 6: add `lenient_booleans = true` to read true as {} and false as {\"not\": {}}"
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":true}}"#"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_booleans_expands_draft4_boolean_subschema() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":true}}"#, lenient_booleans = true"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_draft3_keywords_reads_a_draft4_keyword_in_draft3() {
        let expected: [Vec<(String, usize, usize)>; 2] = [
            Vec::new(),
            vec![(
                "[JSRS01003] invalid-keyword-value: invalid \"multipleOf\" value 0 at root: expected a number strictly greater than 0".to_string(),
                1,
                0,
            )],
        ];
        let actual: [Vec<(String, usize, usize)>; 2] = ["", ", lenient_draft3_keywords = true"]
            .map(|setting: &str| {
                expansion_errors(&format!(
                    r##"r#"{{"$schema":"http://json-schema.org/draft-03/schema#","type":"object","multipleOf":0}}"#{setting}"##
                ))
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_unknown_key_is_its_own_error() {
        let expected: Vec<(String, usize, usize)> = vec![
            (r#"[JSRS01002] disallowed-unknown-keyword: unknown keyword "colour" at root"#.to_string(), 1, 0),
            (
                r#"[JSRS01002] disallowed-unknown-keyword: unknown keyword "size" at /properties/a"#.to_string(),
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
                "[JSRS01003] invalid-keyword-value: invalid \"minimum\" value \"x\" at root: expected a number".to_string(),
                1,
                0,
            ),
            (
                "[JSRS01004] read-failed: failed to read schema file missing.json: No such file or directory (os error 2)"
                    .to_string(),
                1,
                22,
            ),
            (
                "[JSRS01003] invalid-keyword-value: invalid \"maximum\" value \"y\" at root: expected a number".to_string(),
                1,
                38,
            ),
        ];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"minimum":"x"}"#, "missing.json", r#"{"maximum":"y"}"#"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft3_keyword_with_a_wrong_value_is_an_error() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "[JSRS01003] invalid-keyword-value: invalid \"divisibleBy\" value -1 at root: expected a number strictly greater than 0".to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"$schema":"http://json-schema.org/draft-03/schema#","divisibleBy":-1}"#"##,
        );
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
            r#"[JSRS01005] unknown-schema-uri: unknown $schema "https://example.com/meta""#
                .to_string(),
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
            r#"[JSRS01008] metaschema-violation: does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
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
    fn input_format_openapi_rejects_a_document_without_openapi_field() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"[JSRS01012] openapi-missing-version: not an OpenAPI 3.x document: no string "openapi" field"#.to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string"}"#, input_format = OpenApi"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn input_format_openapi_expands_an_openapi_document() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"openapi":"3.0.3","components":{"schemas":{"Pet":{"type":"string"}}}}"#, input_format = OpenApi"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_component_with_a_wrong_keyword_value_is_an_error_in_an_older_dialect() {
        let expected: Vec<(String, usize, usize)> = vec![(
            "[JSRS01003] invalid-keyword-value: invalid \"minLength\" value -1 at /components/schemas/Pet: expected a non-negative integer".to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"openapi":"3.1.0","jsonSchemaDialect":"http://json-schema.org/draft-07/schema#","components":{"schemas":{"Pet":{"minLength":-1}}}}"#, input_format = OpenApi"##,
        );
        assert_eq!(expected, actual);
    }

    /// Draft 6 has no `extends`, so its value there is not checked by draft 3's rules.
    #[test]
    fn a_resource_of_another_draft_below_pattern_properties_is_read_in_its_own() {
        let expected: Vec<(String, usize, usize)> = Vec::new();
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"$schema":"http://json-schema.org/draft-03/schema#","type":"object","patternProperties":{"q":{"properties":{"z":{"$schema":"http://json-schema.org/draft-06/schema#","id":"http://example.com/a","extends":5}}}}}"#"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_naming_no_component_is_an_error() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"[JSRS01015] openapi-unknown-schema: no schema "Cat" in "components/schemas""#
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> = expansion_errors(
            r##"r#"{"openapi":"3.0.3","components":{"schemas":{"Pet":{}}}}"#, input_format = OpenApi, openapi_schema = "Cat""##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_without_openapi_input_is_an_error() {
        let expected: Vec<(String, usize, usize)> = vec![(
            r#"[JSRS01017] openapi-schema-without-openapi: an OpenAPI schema ("Pet") is named, but the input is read as JSON Schema"#
                .to_string(),
            1,
            0,
        )];
        let actual: Vec<(String, usize, usize)> =
            expansion_errors(r##"r#"{"type":"string"}"#, openapi_schema = "Pet""##);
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
            "[JSRS01003] invalid-keyword-value: invalid \"exclusiveMinimum\" value true at root: expected a number".to_string(),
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
                "[JSRS03039] unknown-macro-setting: unknown setting `dedupe`; expected `model_name_source`, `dedupe_mode`, \
                 `unknown_properties`, `unique_items`, `map_type`, `flatten_single_entry_combinators`, \
                 `self_validating`, `constrained_newtypes`, `builders`, `string_enum_impls`, `schema_defaults`, `format_types`, `discriminators`, `read_write_only`, `coerce_types`, `remove_additional`, `apply_defaults`, `extra_derives`, `extra_attrs`, \
                 `patch`, `convert`, `replace`, `crates`, `unknown_crates`, `root_name`, `visibility`, `crate_path`, `macro_crate_path`, `disallow_unknown_fields`, \
                 `lenient_refs`, `lenient_booleans`, `lenient_draft3_keywords`, `forced_spec_version`, `default_spec_version`, `format_mode`, `content_mode`, `unknown_formats`, \
                 `integer_semantics`, `exclusive_bounds`, `ref_siblings`, `unknown_schema_uri`, `metaschema_check`, `input_format`, `openapi_schema`, `openapi_nullable_ref` or `openapi_operation_schemas`"
                    .to_string(),
                1,
                24,
            ),
            (
                "[JSRS03041] invalid-macro-setting: unknown value `List` for `unique_items`; expected `Vec`, `HashSet`, `BTreeSet` \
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
