//! `from_rust`: the schema of Rust source text, as the derive describes it, and a diagnostic for
//! what only compiled code can see.
//!
//! The website's examples are compared with their committed schema files (which the website's
//! own test checks against the compiled derive) in every dialect the page offers.

#[path = "from_rust_support/mod.rs"]
#[macro_use]
mod support;

use json_schema_rs::reverse_code_gen::from_rust::{
    DiagnosticKind, FromRust, FromRustOptions, RustSource, SourceDiagnostic, SourceSpan,
    rust_to_json_schema,
};
use json_schema_rs::{GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, TargetDialect};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The dialects of the website's schema files.
const DIALECTS: [TargetDialect; 7] = [
    TargetDialect::Draft202012,
    TargetDialect::Draft201909,
    TargetDialect::Draft07,
    TargetDialect::Draft06,
    TargetDialect::Draft04,
    TargetDialect::OpenApi31,
    TargetDialect::OpenApi30,
];

/// The schema (or the generator's errors) of `text`'s root `root`, as a schema file writes it.
fn generated(text: &str, root: Option<&str>, settings: ReverseCodeGenSettings) -> Value {
    let options: FromRustOptions<'_> = FromRustOptions { root, settings };
    let from_rust: FromRust = rust_to_json_schema(&RustSource::new(text), &options)
        .unwrap_or_else(|diagnostics| panic!("diagnostics: {diagnostics:#?}"));
    match from_rust.result {
        Ok(schema) => json!({ "schema": GeneratedSchema::to_value(&schema) }),
        Err(errors) => json!({
            "errors": errors.iter().map(ReverseCodeGenError::to_string).collect::<Vec<_>>()
        }),
    }
}

/// The schema of `text`'s default root in the default dialect.
fn schema(text: &str) -> Value {
    schema_of(text, None)
}

/// The schema of `text`'s root `root` in the default dialect.
fn schema_of(text: &str, root: Option<&str>) -> Value {
    let generated: Value = generated(text, root, ReverseCodeGenSettings::default());
    generated["schema"].clone()
}

/// The diagnostics of `text` with the root `root`.
fn diagnostics_of(text: &str, root: Option<&str>) -> Vec<SourceDiagnostic> {
    let options: FromRustOptions<'_> = FromRustOptions {
        root,
        settings: ReverseCodeGenSettings::default(),
    };
    match rust_to_json_schema(&RustSource::new(text), &options) {
        Ok(from_rust) => panic!("expected diagnostics, got {:?}", from_rust.result),
        Err(error) => error.diagnostics,
    }
}

/// `(kind, the text at the diagnostic's bytes, start line, start column)` of each diagnostic.
fn located(text: &str, root: Option<&str>) -> Vec<(DiagnosticKind, String, usize, usize)> {
    diagnostics_of(text, root)
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| {
            let span: SourceSpan = diagnostic.span.expect("a place in the text");
            (
                diagnostic.kind,
                text[span.bytes].to_owned(),
                span.start.line,
                span.start.column,
            )
        })
        .collect()
}

// ------------------------------------------------------------------------- website examples

#[test]
fn website_examples_equal_their_committed_schemas_in_every_dialect() {
    let directory: PathBuf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../json_schema_rs_website/reverse");
    for slug in [
        "basic",
        "enums",
        "optional",
        "nested",
        "validation",
        "collections",
    ] {
        let text: String =
            std::fs::read_to_string(directory.join(format!("{slug}.rs"))).expect("reads");
        let committed: Value = serde_json::from_str(
            &std::fs::read_to_string(directory.join(format!("{slug}.json"))).expect("reads"),
        )
        .expect("parses");
        for dialect in DIALECTS {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                dialect: Some(dialect),
                ..Default::default()
            };
            let expected: &Value = &committed["dialects"][dialect.to_string()];
            let actual: Value = generated(&text, None, settings);
            assert_eq!(expected, &actual, "{slug} in {dialect}");
        }
    }
}

#[test]
fn roots_lists_every_derived_type_a_path_names() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct A { x: u8 }
        struct NotDerived;
        mod m {
            #[derive(ToJsonSchema)]
            pub struct B<T> { t: T }
        }
        fn f() {
            #[derive(ToJsonSchema)]
            struct Hidden;
        }
    ";
    let from_rust: FromRust =
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default()).expect("schema");
    let roots: Vec<(String, bool)> = from_rust
        .roots
        .iter()
        .map(|root| (root.name.clone(), root.generic))
        .collect();
    assert_eq!(
        roots,
        vec![("A".to_owned(), false), ("m::B".to_owned(), true)]
    );
    assert_eq!(from_rust.root, "A");
    let first = &from_rust.roots[0];
    assert_eq!(&text[first.span.bytes.clone()], "A");
    assert_eq!((first.span.start.line, first.span.start.column), (3, 16));
}

// ------------------------------------------------------------------------------- the root

#[test]
fn root_alias_is_the_root() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct First { x: u8 }
        #[derive(ToJsonSchema)]
        struct Page<T> { items: Vec<T> }
        type Root = Page<First>;
    ";
    let from_rust: FromRust =
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default()).expect("schema");
    assert_eq!(from_rust.root, "Page<First>");
    let schema: Value = GeneratedSchema::to_value(&from_rust.result.expect("schema"));
    assert_eq!(
        schema["properties"]["items"]["items"]["$ref"],
        "#/$defs/First"
    );
}

#[test]
fn root_option_that_is_not_a_type_is_a_syntax_diagnostic() {
    let diagnostics: Vec<SourceDiagnostic> =
        diagnostics_of("#[derive(ToJsonSchema)] struct A;", Some("Page<"));
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Syntax);
    assert_eq!(diagnostics[0].span, None);
}

#[test]
fn no_derived_type_is_a_diagnostic() {
    let diagnostics: Vec<SourceDiagnostic> = diagnostics_of("struct A;", None);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].kind, DiagnosticKind::NoDerive);
}

// ---------------------------------------------------------------------------- diagnostics

#[test]
fn syntax_diagnostic_is_at_the_error() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { x: u8, }\nstruct B { y: }\n";
    let located = located(text, None);
    assert_eq!(located.len(), 1, "{located:?}");
    assert_eq!(located[0].0, DiagnosticKind::Syntax);
    assert_eq!(located[0].2, 3);
}

// `DiagnosticKind::Encoding` comes only from bytes (`RustSource::from_utf8`, tested in the reverse core):
// `rust_to_json_schema` takes text, which is UTF-8 already.

#[test]
fn a_number_no_f64_holds_is_at_the_value() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A {\n    #[json_schema(maximum = 1e400)]\n    a: f64,\n}\n";
    let expected: Vec<(String, Option<usize>)> = vec![(
        "json_schema(maximum = ...) is out of an f64's range".to_string(),
        Some(3),
    )];
    let actual: Vec<(String, Option<usize>)> = diagnostics_of(text, None)
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| {
            let line: Option<usize> = diagnostic.span.map(|span| span.start.line);
            (diagnostic.message, line)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn unknown_type_is_at_its_path() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A {\n    price: other_crate::Money,\n}\n";
    assert_eq!(
        located(text, None),
        vec![(
            DiagnosticKind::UnknownType,
            "other_crate::Money".to_owned(),
            3,
            12
        )]
    );
    let message: String = diagnostics_of(text, None)[0].message.clone();
    assert_eq!(
        message,
        "cannot find `other_crate::Money`: the crate `other_crate` is not read here, and only this \
         file's types and the types json-schema-rs maps are known"
    );
}

#[test]
fn a_std_type_with_the_name_of_a_mapped_one_is_unknown() {
    let text: &str =
        "#[derive(ToJsonSchema)]\nstruct A {\n    at: std::os::unix::net::SocketAddr,\n}\n";
    let expected: Vec<(DiagnosticKind, String, usize, usize)> = vec![(
        DiagnosticKind::UnknownType,
        "std::os::unix::net::SocketAddr".to_owned(),
        3,
        9,
    )];
    let actual: Vec<(DiagnosticKind, String, usize, usize)> = located(text, None);
    assert_eq!(expected, actual);
}

#[test]
fn type_from_another_file_says_so() {
    let text: &str = "mod money;\n#[derive(ToJsonSchema)]\nstruct A { price: money::Money }\n";
    let diagnostics: Vec<SourceDiagnostic> = diagnostics_of(text, None);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].kind, DiagnosticKind::UnknownType);
    assert!(
        diagnostics[0].message.contains("in another file"),
        "{}",
        diagnostics[0].message
    );
}

#[test]
fn no_derive_is_at_the_use() {
    let text: &str = "struct B;\n#[derive(ToJsonSchema)]\nstruct A { b: B }\n";
    assert_eq!(
        located(text, None),
        vec![(DiagnosticKind::NoDerive, "B".to_owned(), 3, 15)]
    );
}

#[test]
fn hand_written_impl_is_at_the_use() {
    let text: &str =
        "struct B;\nimpl ToJsonSchema for B { }\n#[derive(ToJsonSchema)]\nstruct A { b: B }\n";
    assert_eq!(
        located(text, None),
        vec![(DiagnosticKind::HandWrittenImpl, "B".to_owned(), 4, 15)]
    );
}

#[test]
fn schema_with_is_at_the_attribute() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A {\n    #[json_schema(schema_with = \"f\")]\n    x: u8,\n}\n";
    let located = located(text, None);
    assert_eq!(located.len(), 1, "{located:?}");
    assert_eq!(located[0].0, DiagnosticKind::SchemaFunction);
    assert_eq!(located[0].2, 3);
}

#[test]
fn transform_is_at_its_expression() {
    let text: &str = "#[derive(ToJsonSchema)]\n#[json_schema(transform = add_x)]\nstruct A {\n    #[json_schema(transform = |s: &mut Value| ())]\n    x: u8,\n}\n";
    assert_eq!(
        located(text, None),
        vec![
            (DiagnosticKind::Transform, "add_x".to_owned(), 2, 27),
            (
                DiagnosticKind::Transform,
                "|s: &mut Value| ()".to_owned(),
                4,
                31
            ),
        ]
    );
}

#[test]
fn transform_on_a_flattened_field_is_an_attribute_error() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct B { y: u8 }\n#[derive(ToJsonSchema)]\nstruct A {\n    #[serde(flatten)]\n    #[json_schema(transform = add_x)]\n    b: B,\n}\n";
    assert_eq!(
        located(text, Some("A")),
        vec![(
            DiagnosticKind::Attribute { code: 5032 },
            "transform".to_owned(),
            6,
            19
        )]
    );
}

#[test]
fn macro_type_is_at_the_macro() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { x: my_type!() }\n";
    assert_eq!(
        located(text, None),
        vec![(DiagnosticKind::Macro, "my_type!()".to_owned(), 2, 15)]
    );
}

#[test]
fn doc_from_a_macro_is_a_macro_diagnostic() {
    let text: &str =
        "#[derive(ToJsonSchema)]\n#[doc = include_str!(\"a.md\")]\nstruct A { x: u8 }\n";
    let located = located(text, None);
    assert_eq!(located.len(), 1, "{located:?}");
    assert_eq!(located[0].0, DiagnosticKind::Macro);
    assert_eq!(located[0].2, 2);
}

#[test]
fn doc_from_concat_of_literals_is_evaluated() {
    let text: &str =
        "#[derive(ToJsonSchema)]\n#[doc = concat!(\"a\", 1, \"b\")]\nstruct A { x: u8 }\n";
    assert_eq!(schema(text)["description"], "a1b");
}

#[test]
fn trait_dependent_types_are_at_the_type() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A<T: Iterator> {\n    a: T::Item,\n    b: <T as Iterator>::Item,\n    c: Box<dyn Fn()>,\n    d: fn(u8),\n}\ntype Root = A<std::vec::IntoIter<u8>>;\n";
    let kinds: Vec<(DiagnosticKind, String)> = located(text, None)
        .into_iter()
        .map(|(kind, at, _, _)| (kind, at))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (DiagnosticKind::TraitDependent, "T::Item".to_owned()),
            (
                DiagnosticKind::TraitDependent,
                "<T as Iterator>::Item".to_owned()
            ),
            (DiagnosticKind::TraitDependent, "dyn Fn()".to_owned()),
            (DiagnosticKind::TraitDependent, "fn(u8)".to_owned()),
        ]
    );
}

#[test]
fn const_expr_array_length_is_at_the_length() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { x: [u8; N * 2] }\nconst N: usize = 3;\n";
    let located = located(text, None);
    assert_eq!(located.len(), 1, "{located:?}");
    assert_eq!(located[0].0, DiagnosticKind::ConstExpr);
    assert_eq!(located[0].1, "N * 2");
}

#[test]
fn literal_const_array_length_is_evaluated() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { x: [u8; N] }\nconst N: usize = 3;\n";
    let schema: Value = schema(text);
    assert_eq!(schema["properties"]["x"]["minItems"], 3);
    assert_eq!(schema["properties"]["x"]["maxItems"], 3);
}

#[test]
fn generic_root_is_at_the_item_name() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct Page<T> { items: Vec<T> }\n";
    let diagnostics: Vec<SourceDiagnostic> = diagnostics_of(text, Some("Page"));
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::GenericRoot);
    assert_eq!(
        diagnostics[0].help.as_deref(),
        Some(
            "pick a root with type arguments, e.g. `Page<User>`, or add `type Root = Page<User>;`"
        )
    );
}

#[test]
fn polymorphic_recursion_is_a_recursion_limit() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A<T> { next: Option<Box<A<Vec<T>>>>, t: T }\ntype Root = A<u8>;\n";
    let diagnostics: Vec<SourceDiagnostic> = diagnostics_of(text, None);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.kind == DiagnosticKind::RecursionLimit),
        "{diagnostics:?}"
    );
    let first: &SourceDiagnostic = diagnostics.first().expect("a diagnostic");
    let span: &SourceSpan = first.span.as_ref().expect("a place in the text");
    assert_eq!(&text[span.bytes.clone()], "A<Vec<T>>");
}

#[test]
fn deeply_nested_type_is_a_recursion_limit_not_a_stack_overflow() {
    let depth: usize = 300;
    let text: String = format!(
        "#[derive(ToJsonSchema)]\nstruct A {{ x: {}u8{} }}\n",
        "Vec<".repeat(depth),
        ">".repeat(depth)
    );
    let handle = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            diagnostics_of(&text, None)
                .iter()
                .map(|diagnostic| diagnostic.kind)
                .collect::<Vec<_>>()
        })
        .expect("spawns");
    let kinds: Vec<DiagnosticKind> = handle.join().expect("no panic");
    assert!(kinds.contains(&DiagnosticKind::RecursionLimit), "{kinds:?}");
}

#[test]
fn problems_in_types_the_root_does_not_reach_are_not_reported() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { x: u8 }\n#[derive(ToJsonSchema)]\nstruct B { y: Missing }\n";
    assert_eq!(schema(text)["properties"]["x"]["type"], "integer");
}

// --------------------------------------------- naming, recursion, Self and shadowing

/// Types compiled here and read as text, whose schemas must be equal.
mod compiled {
    #![expect(dead_code, reason = "the types are only described")]

    use crate::support::assert_parity;
    use json_schema_rs_macro::ToJsonSchema;

    #[expect(non_camel_case_types, reason = "raw identifiers are keywords")]
    mod raw_names {
        use super::{ToJsonSchema, assert_parity};
        use json_schema_rs::{GeneratedSchema, JsonSchema, ReverseCodeGenResult, SchemaGenerator};
        use serde_json::{Value, json};

        compiled_and_text! {
            SOURCE;
            #[derive(serde::Deserialize, ToJsonSchema)]
            pub struct r#type { a: u8 }
            #[derive(ToJsonSchema)]
            pub struct r#struct<T> { t: T }
            #[derive(ToJsonSchema)]
            pub enum r#enum { r#fn, r#loop { r#in: r#type }, r#match(r#mod::r#impl) }
            #[derive(serde::Deserialize, ToJsonSchema)]
            #[serde(from = "r#type")]
            pub struct Forwarded { b: u8 }
            impl From<r#type> for Forwarded {
                fn from(value: r#type) -> Self { Forwarded { b: value.a } }
            }
            pub mod r#mod {
                use super::ToJsonSchema;
                #[derive(ToJsonSchema)]
                pub struct r#impl { c: bool }
                #[derive(ToJsonSchema)]
                pub struct r#const { d: bool }
            }
            #[derive(ToJsonSchema)]
            pub struct r#const { e: bool }
            #[derive(ToJsonSchema)]
            pub struct Holder {
                a: r#struct<r#type>,
                b: r#type,
                c: r#enum,
                d: Forwarded,
                e: r#mod::r#const,
                f: r#const,
            }
        }

        #[test]
        fn raw_identifiers_are_named_as_the_derive_names_them() {
            assert_parity::<Holder>(SOURCE, module_path!(), Some("Holder"));
        }

        #[test]
        fn definitions_and_values_are_named_without_the_raw_prefix() {
            let object = |key: &str, value: Value| {
                json!({
                    "type": "object",
                    "properties": { key: value },
                    "required": [key],
                })
            };
            let variant = |name: &str, value: Value| {
                let mut schema: Value = object(name, value);
                schema["additionalProperties"] = json!(false);
                schema
            };
            let boolean: Value = json!({ "type": "boolean" });
            let expected: Value = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "a": { "$ref": "#/$defs/struct_for_type" },
                    "b": { "$ref": "#/$defs/type" },
                    "c": { "$ref": "#/$defs/enum" },
                    "d": { "$ref": "#/$defs/type" },
                    "e": { "$ref": "#/$defs/const1" },
                    "f": { "$ref": "#/$defs/const0" },
                },
                "required": ["a", "b", "c", "d", "e", "f"],
                "$defs": {
                    "const0": object("e", boolean.clone()),
                    "const1": object("d", boolean.clone()),
                    "enum": {
                        "oneOf": [
                            { "type": "string", "const": "fn" },
                            variant("loop", object("in", json!({ "$ref": "#/$defs/type" }))),
                            variant("match", json!({ "$ref": "#/$defs/impl" })),
                        ],
                    },
                    "impl": object("c", boolean),
                    "struct_for_type": object("t", json!({ "$ref": "#/$defs/type" })),
                    "type": object("a", json!({ "type": "integer", "minimum": 0, "maximum": 255 })),
                },
            });
            let written: GeneratedSchema = SchemaGenerator::default()
                .into_root_schema_for::<Holder>()
                .expect("schema");
            let actual: Value = written.to_value();
            assert_eq!(expected, actual);
        }

        compiled_and_text! {
            UNREAD;
            pub struct r#in;
            pub struct r#dyn;
            pub mod r#ref {
                pub struct r#dyn;
            }
            #[derive(ToJsonSchema)]
            pub struct Wrap<T> { t: T }
            #[derive(ToJsonSchema)]
            pub struct Marked<M> { m: std::marker::PhantomData<M> }
            #[derive(ToJsonSchema)]
            pub struct Unread {
                marker: Wrap<std::marker::PhantomData<r#in>>,
                marker_by_path: Wrap<std::marker::PhantomData<self::r#in>>,
                nested_marker: Wrap<std::marker::PhantomData<(u8, [r#in; 2])>>,
                set: Wrap<std::collections::HashSet<u8, r#dyn>>,
                set_by_path: Wrap<std::collections::HashSet<u8, self::r#dyn>>,
                other_set: Wrap<std::collections::HashSet<u8, r#ref::r#dyn>>,
                map: Wrap<std::collections::HashMap<String, u8, r#dyn>>,
                marked: Marked<r#dyn>,
            }
        }

        #[test]
        fn raw_identifiers_in_arguments_without_a_schema_are_named_as_the_derive_names_them() {
            assert_parity::<Unread>(UNREAD, module_path!(), Some("Unread"));
        }

        #[test]
        fn arguments_without_a_schema_are_named_without_the_raw_prefix() {
            let written: GeneratedSchema = SchemaGenerator::default()
                .into_root_schema_for::<Unread>()
                .expect("schema");
            let document: Value = written.to_value();
            let expected: Vec<&str> = vec![
                "Marked_for_dyn",
                "Wrap_for_HashMap_for_String_and_u8_and_dyn",
                "Wrap_for_HashSet_for_u8_and_dyn0",
                "Wrap_for_HashSet_for_u8_and_dyn1",
                "Wrap_for_PhantomData_for_Tuple_of_u8_and_Array_of_in_and_2",
                "Wrap_for_PhantomData_for_in",
            ];
            let mut actual: Vec<&str> = document["$defs"]
                .as_object()
                .expect("definitions")
                .keys()
                .map(String::as_str)
                .collect();
            actual.sort_unstable();
            assert_eq!(expected, actual);
        }

        /// Names its definition `type` itself, as a raw identifier's is named.
        struct NamedType;

        impl json_schema_rs::ToJsonSchema for NamedType {
            fn json_schema() -> ReverseCodeGenResult {
                Ok(JsonSchema::default())
            }

            fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
                generator.named_subschema("hand_written::type", "type", |_| JsonSchema::default())
            }
        }

        #[test]
        fn a_type_that_names_itself_as_a_raw_identifier_is_named_gets_its_own_definition() {
            #[derive(ToJsonSchema)]
            struct Both {
                raw: r#type,
                named: NamedType,
            }
            let written: GeneratedSchema = SchemaGenerator::default()
                .into_root_schema_for::<Both>()
                .expect("schema");
            let document: Value = written.to_value();
            let expected: Value = json!([
                { "raw": { "$ref": "#/$defs/type0" }, "named": { "$ref": "#/$defs/type1" } },
                {
                    "type0": {
                        "type": "object",
                        "properties": { "a": { "type": "integer", "minimum": 0, "maximum": 255 } },
                        "required": ["a"],
                    },
                    "type1": {},
                },
            ]);
            let actual: Value = json!([document["properties"], document["$defs"]]);
            assert_eq!(expected, actual);
        }
    }

    mod unread_arguments {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            pub struct Plain;
            pub mod inner {
                pub struct Plain;
            }
            #[derive(ToJsonSchema)]
            pub struct Wrap<T> { t: T }
            #[derive(ToJsonSchema)]
            pub struct Holder {
                name: Wrap<std::marker::PhantomData<Plain>>,
                path: Wrap<std::marker::PhantomData<self::Plain>>,
                other: Wrap<std::marker::PhantomData<inner::Plain>>,
                itself: Wrap<std::marker::PhantomData<Holder>>,
                itself_as_self: Wrap<std::marker::PhantomData<Self>>,
                std_name: Wrap<std::marker::PhantomData<String>>,
                std_path: Wrap<std::marker::PhantomData<std::string::String>>,
            }
        }

        #[test]
        fn a_marker_is_one_type_however_its_path_is_spelled() {
            assert_parity::<Holder>(SOURCE, module_path!(), Some("Holder"));
        }

        mod nested {
            use super::{ToJsonSchema, assert_parity};

            compiled_and_text! {
                SOURCE;
                use std::hash::DefaultHasher as Renamed;
                pub struct Plain;
                pub type Alias = Plain;
                pub const LENGTH: usize = 3;
                pub struct Fixed<const N: usize>;
                pub struct Borrowed<'a>(&'a u8);
                #[derive(ToJsonSchema)]
                pub struct Wrap<T> { t: T }
                #[derive(ToJsonSchema)]
                pub struct Paths {
                    name: Wrap<std::marker::PhantomData<Vec<Plain>>>,
                    path: Wrap<std::marker::PhantomData<Vec<self::Plain>>>,
                    pointer: Wrap<std::marker::PhantomData<*const Plain>>,
                    pointer_by_path: Wrap<std::marker::PhantomData<*const self::Plain>>,
                    function: Wrap<std::marker::PhantomData<fn(Plain)>>,
                    function_by_path: Wrap<std::marker::PhantomData<fn(self::Plain)>>,
                    borrowing: Wrap<std::marker::PhantomData<fn(&str)>>,
                    borrowing_by_name: Wrap<std::marker::PhantomData<for<'a> fn(&'a mut u8)>>,
                    not_borrowing: Wrap<std::marker::PhantomData<fn(&'static str)>>,
                    foreign_function: Wrap<std::marker::PhantomData<unsafe extern "C" fn()>>,
                    key: Wrap<std::marker::PhantomData<std::collections::HashMap<Plain, u8>>>,
                }
                #[derive(ToJsonSchema)]
                pub struct Aliases {
                    name: Wrap<std::marker::PhantomData<Plain>>,
                    alias: Wrap<std::marker::PhantomData<Alias>>,
                    alias_in_vec: Wrap<std::marker::PhantomData<Vec<Alias>>>,
                    renamed: Wrap<std::marker::PhantomData<Renamed>>,
                    not_renamed: Wrap<std::marker::PhantomData<std::hash::DefaultHasher>>,
                    by_module: Wrap<
                        std::marker::PhantomData<std::collections::hash_map::DefaultHasher>
                    >,
                }
                #[derive(ToJsonSchema)]
                pub struct Arguments {
                    text: Wrap<std::marker::PhantomData<&'static str>>,
                    lifetime: Wrap<std::marker::PhantomData<Borrowed<'static>>>,
                    named_length: Wrap<std::marker::PhantomData<Fixed<LENGTH>>>,
                    length: Wrap<std::marker::PhantomData<Fixed<3>>>,
                }
                #[derive(ToJsonSchema)]
                pub struct Marked<T> {
                    list: Wrap<std::marker::PhantomData<Vec<T>>>,
                    function: Wrap<std::marker::PhantomData<fn() -> T>>,
                    owner: std::marker::PhantomData<T>,
                }
                #[derive(ToJsonSchema)]
                pub struct Parameters {
                    byte: Marked<u8>,
                    text: Marked<String>,
                    plain: Marked<Plain>,
                }
            }

            #[test]
            fn a_marker_is_one_type_however_the_paths_in_it_are_spelled() {
                assert_parity::<Paths>(SOURCE, module_path!(), Some("Paths"));
            }

            #[test]
            fn an_alias_or_renamed_import_in_a_marker_is_the_type_it_means() {
                assert_parity::<Aliases>(SOURCE, module_path!(), Some("Aliases"));
            }

            #[test]
            fn lifetimes_and_constants_in_a_marker_are_printed_as_the_compiler_prints_them() {
                assert_parity::<Arguments>(SOURCE, module_path!(), Some("Arguments"));
            }

            #[test]
            fn a_type_parameter_inside_a_marker_is_the_type_it_is_bound_to() {
                assert_parity::<Parameters>(SOURCE, module_path!(), Some("Parameters"));
            }
        }

        #[expect(
            clippy::type_complexity,
            reason = "the types under test are written out, as an alias may be named differently"
        )]
        mod lifetimes {
            use super::{ToJsonSchema, assert_parity};

            compiled_and_text! {
                SOURCE;
                pub struct Borrowed<'a>(&'a u8);
                pub struct Defaulted<'a, T = &'a u8>(&'a u8, T);
                pub type X<'b> = &'b u8;
                pub type Chain<'c> = X<'c>;
                pub type Fixes<'b> = (X<'static>, &'b u8);
                pub type Swapped<'a, 'b> = (&'b u8, &'a u8);
                pub type Callback<'b> = fn(X<'b>, X, &u8) -> X<'b>;
                pub type Pair<'b, T> = (&'b u8, T);
                pub type DefaultedAlias<'b, T = X<'b>> = (&'b u8, T);
                #[derive(ToJsonSchema)]
                pub struct Wrap<T> { t: T }
                #[derive(ToJsonSchema)]
                pub struct Lifetimes {
                    bound: Wrap<std::marker::PhantomData<for<'a> fn(X<'a>)>>,
                    fixed: Wrap<std::marker::PhantomData<fn(X<'static>)>>,
                    left_out: Wrap<std::marker::PhantomData<fn(X)>>,
                    anonymous: Wrap<std::marker::PhantomData<fn(X<'_>)>>,
                    not_an_alias: Wrap<std::marker::PhantomData<fn(&u8)>>,
                    outside: Wrap<std::marker::PhantomData<X<'static>>>,
                    same_name_bound: Wrap<std::marker::PhantomData<for<'b> fn(X<'b>, &'b u8)>>,
                    same_name_fixed: Wrap<std::marker::PhantomData<for<'b> fn(X<'static>, &'b u8)>>,
                    chain_bound: Wrap<std::marker::PhantomData<for<'a> fn(Chain<'a>)>>,
                    chain_fixed: Wrap<std::marker::PhantomData<for<'b> fn(Chain<'static>, &'b u8)>>,
                    fixed_by_alias: Wrap<std::marker::PhantomData<for<'b> fn(Fixes<'b>)>>,
                    swapped: Wrap<std::marker::PhantomData<for<'a> fn(Swapped<'a, 'static>)>>,
                    not_swapped: Wrap<std::marker::PhantomData<for<'a> fn(Swapped<'static, 'a>)>>,
                    in_function: Wrap<std::marker::PhantomData<for<'a> fn(Callback<'a>)>>,
                    in_function_fixed: Wrap<std::marker::PhantomData<fn(Callback<'static>)>>,
                    callback: Wrap<std::marker::PhantomData<Callback<'static>>>,
                    nested: Wrap<std::marker::PhantomData<for<'a> fn(fn(X<'a>), for<'b> fn(X<'b>, X<'a>))>>,
                    nested_fixed: Wrap<std::marker::PhantomData<for<'a> fn(fn(X<'static>), for<'b> fn(X<'b>, X<'a>))>>,
                    nested_left_out: Wrap<std::marker::PhantomData<fn(fn(X), &'static u8)>>,
                    generic: Wrap<std::marker::PhantomData<for<'a> fn(Pair<'a, X<'static>>)>>,
                    generic_fixed: Wrap<std::marker::PhantomData<for<'a> fn(Pair<'static, X<'a>>)>>,
                    default_bound: Wrap<std::marker::PhantomData<for<'a> fn(Defaulted<'a>)>>,
                    default_written: Wrap<std::marker::PhantomData<for<'a> fn(Defaulted<'a, &'a u8>)>>,
                    default_other: Wrap<std::marker::PhantomData<for<'a> fn(Defaulted<'a, &'static u8>)>>,
                    alias_default: Wrap<std::marker::PhantomData<for<'a> fn(DefaultedAlias<'a>)>>,
                    alias_default_fixed: Wrap<std::marker::PhantomData<fn(DefaultedAlias<'static>)>>,
                    output: Wrap<std::marker::PhantomData<fn(&u8) -> &u8>>,
                    output_fixed: Wrap<std::marker::PhantomData<fn(&'static u8) -> &u8>>,
                    output_of_fixed_argument: Wrap<std::marker::PhantomData<fn(Borrowed<'static>) -> &u8>>,
                    output_of_argument: Wrap<std::marker::PhantomData<fn(Borrowed<'_>) -> &u8>>,
                    output_of_alias: Wrap<std::marker::PhantomData<fn(X<'static>) -> X>>,
                    output_of_bound_alias: Wrap<std::marker::PhantomData<fn(X) -> X>>,
                    output_past_function: Wrap<std::marker::PhantomData<fn(fn(&'static u8), &u8) -> &u8>>,
                    output_past_function_fixed: Wrap<std::marker::PhantomData<fn(fn(&'static u8), &u8) -> &'static u8>>,
                    output_function: Wrap<std::marker::PhantomData<fn(&'static u8) -> fn(&u8)>>,
                    rust_abi: Wrap<std::marker::PhantomData<extern "Rust" fn()>>,
                    no_abi: Wrap<std::marker::PhantomData<fn()>>,
                    never: Wrap<std::marker::PhantomData<fn(&u8) -> !>>,
                    never_again: Wrap<std::marker::PhantomData<fn(&u8) -> !>>,
                }
                #[derive(ToJsonSchema)]
                pub struct Owner<'a> {
                    own: Wrap<std::marker::PhantomData<for<'b> fn(X<'a>, X<'b>)>>,
                    fixed: Wrap<std::marker::PhantomData<for<'b> fn(X<'static>, X<'b>)>>,
                    bound: Wrap<std::marker::PhantomData<for<'b> fn(X<'b>, X<'b>)>>,
                    output: Wrap<std::marker::PhantomData<fn(&'a u8) -> &u8>>,
                }
            }

            #[test]
            fn a_lifetime_in_a_marker_is_printed_only_when_a_function_pointer_declares_it() {
                assert_parity::<Lifetimes>(SOURCE, module_path!(), Some("Lifetimes"));
            }

            #[test]
            fn a_lifetime_of_the_type_is_none_a_function_pointer_declares() {
                assert_parity::<Owner<'static>>(SOURCE, module_path!(), Some("Owner"));
            }
        }

        mod hashers {
            use super::{ToJsonSchema, assert_parity};

            compiled_and_text! {
                SOURCE;
                use std::collections::hash_map::RandomState as Renamed;
                pub type Alias = std::hash::RandomState;
                #[derive(ToJsonSchema)]
                pub struct Wrap<T> { t: T }
                #[derive(ToJsonSchema)]
                pub struct Defaults {
                    default: Wrap<std::collections::HashSet<u8>>,
                    renamed: Wrap<std::collections::HashSet<u8, Renamed>>,
                    alias: Wrap<std::collections::HashSet<u8, Alias>>,
                    map: Wrap<std::collections::HashMap<String, u8, Renamed>>,
                }
                pub struct NoSchema;
                #[derive(ToJsonSchema)]
                pub struct Hashed<T, S = std::hash::RandomState> {
                    t: T,
                    s: std::marker::PhantomData<S>,
                }
                #[derive(ToJsonSchema)]
                pub struct Hashers {
                    left_out: Hashed<u8>,
                    written: Hashed<u8, std::hash::RandomState>,
                    renamed: Hashed<u8, Renamed>,
                    alias: Hashed<u8, Alias>,
                    other: Hashed<u8, NoSchema>,
                }
                pub mod own {
                    use super::ToJsonSchema;
                    pub struct RandomState;
                    #[derive(ToJsonSchema)]
                    pub struct Own {
                        default: super::Wrap<std::collections::HashSet<u8>>,
                        own: super::Wrap<std::collections::HashSet<u8, RandomState>>,
                    }
                }
            }

            #[test]
            fn the_default_hasher_under_another_name_is_left_out() {
                assert_parity::<Defaults>(SOURCE, module_path!(), Some("Defaults"));
            }

            #[test]
            fn a_default_without_a_schema_is_left_out_when_written_too() {
                assert_parity::<Hashers>(SOURCE, module_path!(), Some("Hashers"));
            }

            #[test]
            fn a_type_of_the_file_named_as_the_default_hasher_is_a_hasher_of_its_own() {
                assert_parity::<own::Own>(SOURCE, module_path!(), Some("own::Own"));
            }
        }

        /// The names under `$defs` of the schema of `Holder`.
        fn definitions(text: &str) -> Vec<String> {
            super::super::schema_of(text, Some("Holder"))["$defs"]
                .as_object()
                .expect("definitions")
                .keys()
                .cloned()
                .collect()
        }

        /// The derive gives one definition for each trait: `dyn_Tr0` and `dyn_Tr1`.
        #[test]
        fn trait_objects_written_in_two_places_are_two_types() {
            let actual: Vec<String> = definitions(
                "mod m { pub trait Tr {} pub type Alias = dyn Tr; }
                 mod n { pub trait Tr {} pub type Alias = dyn Tr; }
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     a: Wrap<std::marker::PhantomData<dyn m::Tr>>,
                     b: Wrap<std::marker::PhantomData<m::Alias>>,
                     c: Wrap<std::marker::PhantomData<n::Alias>>,
                 }",
            );
            let expected: Vec<String> = vec![
                "Wrap_for_PhantomData_for_dyn_Tr0".to_owned(),
                "Wrap_for_PhantomData_for_dyn_Tr1".to_owned(),
                "Wrap_for_PhantomData_for_dyn_Tr2".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        /// The derive names what `T::Out` is: `Wrap_for_PhantomData_for_String` and `…_u8`.
        #[test]
        fn an_associated_type_of_two_types_is_two_types() {
            let actual: Vec<String> = definitions(
                "trait Tr { type Out; }
                 impl Tr for u8 { type Out = u8; }
                 impl Tr for String { type Out = String; }
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Marked<T: Tr> {
                     out: Wrap<std::marker::PhantomData<T::Out>>,
                 }
                 #[derive(ToJsonSchema)] struct Holder { a: Marked<u8>, b: Marked<String> }",
            );
            let expected: Vec<String> = vec![
                "Marked_for_String".to_owned(),
                "Marked_for_u8".to_owned(),
                "Wrap_for_PhantomData_for_Out0".to_owned(),
                "Wrap_for_PhantomData_for_Out1".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        /// The derive gives one definition for each value: -1, 3, 1 and `true`.
        #[test]
        fn a_const_argument_that_is_no_unsigned_literal_is_named_as_written() {
            let actual: Vec<String> = definitions(
                "struct I<const N: i32>;
                 struct B<const N: bool>;
                 const MINUS: i32 = -1;
                 const SUM: i32 = 1 + 2;
                 const THREE: i32 = 3;
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     a: Wrap<std::marker::PhantomData<I<{ -1 }>>>,
                     b: Wrap<std::marker::PhantomData<I<MINUS>>>,
                     c: Wrap<std::marker::PhantomData<I<{ 1 + 2 }>>>,
                     d: Wrap<std::marker::PhantomData<I<SUM>>>,
                     e: Wrap<std::marker::PhantomData<I<{ self::THREE }>>>,
                     f: Wrap<std::marker::PhantomData<I<THREE>>>,
                     g: Wrap<std::marker::PhantomData<I<3>>>,
                     h: Wrap<std::marker::PhantomData<I<1>>>,
                     i: Wrap<std::marker::PhantomData<B<true>>>,
                 }",
            );
            let expected: Vec<String> = [
                "B_for_true",
                "I_for_10",
                "I_for_11",
                "I_for_1_2",
                "I_for_3",
                "I_for_MINUS",
                "I_for_SUM",
                "I_for_THREE",
            ]
            .map(|name: &str| format!("Wrap_for_PhantomData_for_{name}"))
            .to_vec();
            assert_eq!(expected, actual);
        }

        /// The derive gives `dyn_Tr_for_u80` and `…1`, and `dyn_Two_for_u8_and_u80` and `…1`.
        #[test]
        fn a_trait_object_in_an_alias_is_apart_for_each_kind_of_lifetime() {
            let actual: Vec<String> = definitions(
                "trait Tr<T> {}
                 trait Two<A, B> {}
                 type Alias<'b> = Box<dyn Tr<&'b u8>>;
                 type Pair<'b, 'c> = Box<dyn Two<&'b u8, &'c u8>>;
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     bound: Wrap<std::marker::PhantomData<for<'b> fn(Alias<'b>)>>,
                     again: Wrap<std::marker::PhantomData<fn(Alias)>>,
                     fixed: Wrap<std::marker::PhantomData<fn(Alias<'static>)>>,
                     first: Wrap<std::marker::PhantomData<for<'a> fn(Pair<'a, 'static>)>>,
                     second: Wrap<std::marker::PhantomData<for<'a> fn(Pair<'static, 'a>)>>,
                 }",
            );
            assert_eq!(4, actual.len(), "{actual:?}");
        }

        /// The derive gives `Rf_for_dyn_Tr` and `Rf_for_Tuple_of_dyn_Tr` (`dyn Tr + '_`).
        #[test]
        fn a_trait_object_takes_the_lifetime_around_it_without_a_mention() {
            let actual: Vec<String> = definitions(
                "trait Tr {}
                 struct Rf<'b, T: ?Sized + 'b>(&'b T);
                 type Alias<'b> = Rf<'b, dyn Tr>;
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     bound: Wrap<std::marker::PhantomData<for<'b> fn(Alias<'b>)>>,
                     fixed: Wrap<std::marker::PhantomData<fn(Alias<'static>)>>,
                 }",
            );
            let expected: Vec<String> = vec![
                "Wrap_for_PhantomData_for_fnTuple_of_Rf_for_dyn_Tr0".to_owned(),
                "Wrap_for_PhantomData_for_fnTuple_of_Rf_for_dyn_Tr1".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        /// The derive gives two: only a reference written as one lends its lifetime to `dyn Tr`.
        #[test]
        fn one_text_in_two_places_of_a_scope_is_two_types() {
            let actual: Vec<String> = definitions(
                "trait Tr {}
                 type Alias<'b, T> = &'b T;
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     alias: Wrap<std::marker::PhantomData<for<'b> fn(Alias<'b, dyn Tr>)>>,
                     reference: Wrap<std::marker::PhantomData<for<'b> fn(&'b dyn Tr)>>,
                 }",
            );
            let expected: Vec<String> = vec![
                "Wrap_for_PhantomData_for_fnTuple_of_dyn_Tr0".to_owned(),
                "Wrap_for_PhantomData_for_fnTuple_of_dyn_Tr1".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        /// The derive names what the macro gives: `Wrap_for_PhantomData_for_String` and `…_u8`.
        #[test]
        fn a_macro_may_name_a_parameter_it_does_not_mention() {
            let actual: Vec<String> = definitions(
                "macro_rules! parameter { () => { T } }
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Marked<T> {
                     list: Wrap<std::marker::PhantomData<Vec<parameter!()>>>,
                     owner: std::marker::PhantomData<T>,
                 }
                 #[derive(ToJsonSchema)] struct Holder { a: Marked<u8>, b: Marked<String> }",
            );
            let expected: Vec<String> = vec![
                "Marked_for_String".to_owned(),
                "Marked_for_u8".to_owned(),
                "Wrap_for_PhantomData_for_Vec_for_parameter_unit0".to_owned(),
                "Wrap_for_PhantomData_for_Vec_for_parameter_unit1".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        /// The derive gives the same two: `Page_for_u8` holds the other, which holds itself.
        #[test]
        fn a_type_that_holds_itself_with_an_unnamed_argument_ends() {
            let actual: Vec<String> = definitions(
                "trait Tr {}
                 #[derive(ToJsonSchema)] struct Page<T> {
                     marker: std::marker::PhantomData<T>,
                     next: Option<Box<Page<std::marker::PhantomData<dyn Tr>>>>,
                 }
                 #[derive(ToJsonSchema)] struct Holder { page: Page<u8> }",
            );
            let expected: Vec<String> = vec![
                "Page_for_PhantomData_for_dyn_Tr".to_owned(),
                "Page_for_u8".to_owned(),
            ];
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_type_of_another_file_is_one_type_by_each_path_and_apart_from_its_namesakes() {
            let actual: Vec<String> = definitions(
                "mod ids;
                 mod keys;
                 use ids::Id;
                 #[derive(ToJsonSchema)] struct Wrap<T> { t: T }
                 #[derive(ToJsonSchema)] struct Holder {
                     name: Wrap<std::marker::PhantomData<Vec<Id>>>,
                     path: Wrap<std::marker::PhantomData<Vec<crate::ids::Id>>>,
                     other: Wrap<std::marker::PhantomData<Vec<keys::Id>>>,
                 }",
            );
            let expected: Vec<String> = vec![
                "Wrap_for_PhantomData_for_Vec_for_Id0".to_owned(),
                "Wrap_for_PhantomData_for_Vec_for_Id1".to_owned(),
            ];
            assert_eq!(expected, actual);
        }
    }

    mod std_types_by_path {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub struct StdPaths {
                text: Wrap<std::marker::PhantomData<String>>,
                text_in_std: Wrap<std::marker::PhantomData<std::string::String>>,
                text_in_prelude: Wrap<std::marker::PhantomData<std::prelude::v1::String>>,
                byte: Wrap<std::marker::PhantomData<u8>>,
                byte_in_core: Wrap<std::marker::PhantomData<core::primitive::u8>>,
                address: Wrap<std::marker::PhantomData<std::net::SocketAddr>>,
                address_in_core: Wrap<std::marker::PhantomData<core::net::SocketAddr>>,
                c_text: Wrap<std::marker::PhantomData<std::ffi::CStr>>,
                c_text_by_module: Wrap<std::marker::PhantomData<std::ffi::c_str::CStr>>,
                os_text: Wrap<std::marker::PhantomData<std::ffi::OsStr>>,
                os_text_by_module: Wrap<std::marker::PhantomData<std::ffi::os_str::OsStr>>,
            }
            #[derive(ToJsonSchema)]
            pub struct Wrap<T> { t: T }
        }

        #[test]
        fn a_std_type_is_one_type_by_each_path_std_exports_it_at() {
            assert_parity::<StdPaths>(SOURCE, module_path!(), Some("StdPaths"));
        }
    }

    #[cfg(unix)]
    mod std_types_of_one_name {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub struct Wrap<T> { t: T }
            #[derive(ToJsonSchema)]
            pub struct Marked<M> { m: std::marker::PhantomData<M> }
            #[derive(ToJsonSchema)]
            pub struct Markers {
                net: Wrap<std::marker::PhantomData<std::net::SocketAddr>>,
                unix: Wrap<std::marker::PhantomData<std::os::unix::net::SocketAddr>>,
            }
            #[derive(ToJsonSchema)]
            pub struct Arguments {
                net: Marked<std::net::SocketAddr>,
                unix: Marked<std::os::unix::net::SocketAddr>,
            }
            #[derive(ToJsonSchema)]
            pub struct Hashers {
                net: Wrap<std::collections::HashSet<u8, std::net::SocketAddr>>,
                unix: Wrap<std::collections::HashSet<u8, std::os::unix::net::SocketAddr>>,
            }
        }

        #[test]
        fn markers_of_two_std_types_of_one_name_are_two_types() {
            assert_parity::<Markers>(SOURCE, module_path!(), Some("Markers"));
        }

        #[test]
        fn arguments_that_are_two_std_types_of_one_name_are_two_types() {
            assert_parity::<Arguments>(SOURCE, module_path!(), Some("Arguments"));
        }

        #[test]
        fn hashers_that_are_two_std_types_of_one_name_are_two_types() {
            assert_parity::<Hashers>(SOURCE, module_path!(), Some("Hashers"));
        }
    }

    #[expect(
        deprecated,
        reason = "the items name deprecated types to describe them"
    )]
    mod schema_attributes {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            #[json_schema(example = 3, example = 4, extend("x-unit" = "cm", "title" = "Length"))]
            pub struct Length(u8);
            #[deprecated(note = "old")]
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(example = { "a": null }, extend("x-part" = [1, -2.5]))]
            pub struct Part { a: Option<bool> }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(deprecated, example = null, extend("x-marker" = true))]
            pub struct Marker;
            #[derive(ToJsonSchema)]
            #[json_schema(example = [true, false], extend("x-pair" = 1))]
            pub struct Pair(bool, bool);
            #[derive(ToJsonSchema)]
            #[json_schema(example = "A", extend("x-values" = 1))]
            pub enum Values { A, B }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(deprecated, example = { "t": "Marker" }, extend("x-tagged" = 1))]
            #[serde(tag = "t")]
            pub enum Tagged { Marker(Marker), Part(Part), Inline(Inline), Again(Inline) }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[serde(untagged)]
            pub enum Untagged { Number(u8), Inline(Inline), Unit }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(inline, deprecated, extend("x-inline" = 1))]
            pub struct Inline { b: bool }
            #[derive(ToJsonSchema)]
            #[json_schema(inline)]
            pub struct Node { next: Vec<Node> }
            #[derive(ToJsonSchema)]
            #[json_schema(rename = "a/b c~")]
            pub struct Renamed { c: bool }
            #[derive(ToJsonSchema)]
            #[json_schema(rename = "Paged")]
            pub struct Page<T> { items: Vec<T> }
            #[derive(ToJsonSchema)]
            #[json_schema(rename = "Life")]
            pub struct Borrowed<'a> { text: &'a str }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(repr, title = "Level", example = 7, extend("x-names" = ["Low"]))]
            #[repr(i64)]
            pub enum Level { Low = -9_223_372_036_854_775_808, Next, High = (0x10) }
            #[derive(ToJsonSchema)]
            #[json_schema(repr, deprecated = false)]
            #[deprecated]
            #[repr(u64)]
            pub enum One { Max = 18_446_744_073_709_551_615 }
            #[derive(ToJsonSchema, serde::Deserialize)]
            pub struct Flat {
                #[serde(flatten)]
                part: Part,
                #[serde(flatten)]
                tagged: Tagged,
                #[serde(flatten)]
                inline: Option<Inline>,
            }
            #[derive(ToJsonSchema)]
            pub struct Holder {
                #[json_schema(example = 1, extend("x-field" = {"k": []}, "deprecated" = false))]
                #[deprecated]
                length: Length,
                #[deprecated]
                #[json_schema(deprecated = false)]
                part: Part,
                marker: Marker,
                pair: Pair,
                values: Values,
                tagged: Tagged,
                untagged: Untagged,
                inline: Inline,
                node: Node,
                renamed: Renamed,
                page: Page<Renamed>,
                pages: Page<Page<Length>>,
                borrowed: Borrowed<'static>,
                level: Level,
                one: One,
                flat: Flat,
            }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[json_schema(repr, extend("x-old" = 1))]
            #[deprecated]
            #[repr(u8)]
            pub enum Old { A = 1, B }
            #[derive(ToJsonSchema, serde::Deserialize)]
            #[serde(tag = "t")]
            pub enum TaggedRepr { Level(Level), Old(Old) }
            #[derive(ToJsonSchema, serde::Deserialize)]
            pub struct FlatRepr {
                #[serde(flatten)]
                level: Level,
                #[serde(flatten)]
                old: Old,
            }
        }

        #[test]
        fn attributes_give_the_derive_s_schema() {
            assert_parity::<Holder>(SOURCE, module_path!(), Some("Holder"));
        }

        #[test]
        fn attributes_of_flattened_types_give_the_derive_s_schema() {
            assert_parity::<Flat>(SOURCE, module_path!(), Some("Flat"));
            assert_parity::<TaggedRepr>(SOURCE, module_path!(), Some("TaggedRepr"));
            assert_parity::<FlatRepr>(SOURCE, module_path!(), Some("FlatRepr"));
        }
    }

    mod repr_discriminants {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            pub const BASE: i16 = 300;
            pub const LETTER: u8 = b'x';
            #[derive(ToJsonSchema)]
            #[json_schema(repr)]
            #[repr(i16)]
            pub enum Named { Base = BASE, Next, Negative = -(BASE), After }
            #[derive(ToJsonSchema)]
            #[json_schema(repr)]
            #[repr(u8)]
            pub enum Letters { A = b'a', B, X = LETTER, Y }
        }

        #[test]
        fn byte_and_constant_discriminants_give_the_derive_s_schema() {
            assert_parity::<Named>(SOURCE, module_path!(), Some("Named"));
            assert_parity::<Letters>(SOURCE, module_path!(), Some("Letters"));
        }
    }

    mod float_values {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub enum Step {
                #[json_schema(value = 0.1f32)]
                Small,
                #[json_schema(value = 0.1f64)]
                Wide,
                #[json_schema(value = 0.25)]
                Plain,
            }
        }

        #[test]
        fn a_float_value_is_printed_at_its_own_width() {
            assert_parity::<Step>(SOURCE, module_path!(), Some("Step"));
        }
    }

    mod naming {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub struct User { name: String }
            #[derive(ToJsonSchema)]
            pub struct Wrap<T> { t: T }
            #[derive(ToJsonSchema)]
            pub struct Pair<A, B> { a: A, b: B }
            #[derive(ToJsonSchema)]
            pub struct Fixed<const N: usize> { items: [u8; N] }
            #[derive(ToJsonSchema)]
            pub struct Page<T> { items: Vec<T>, next: Option<Box<Page<T>>> }
            #[derive(ToJsonSchema)]
            pub struct Holder {
                a: Wrap<User>,
                b: Wrap<(u8, String)>,
                c: Wrap<[u8; 3]>,
                d: Wrap<Vec<Option<User>>>,
                e: Wrap<std::collections::HashMap<String, u8>>,
                f: Pair<Wrap<User>, Page<User>>,
                g: Fixed<4>,
                h: Wrap<()>,
                i: Wrap<&'static [u8]>,
            }
        }

        #[test]
        fn generic_instantiations_are_named_as_the_derive_names_them() {
            assert_parity::<Holder>(SOURCE, module_path!(), Some("Holder"));
        }

        #[test]
        fn root_option_takes_type_arguments() {
            assert_parity::<Page<User>>(SOURCE, module_path!(), Some("Page<User>"));
            assert_parity::<Pair<u8, Wrap<User>>>(
                SOURCE,
                module_path!(),
                Some("Pair<u8, Wrap<User>>"),
            );
        }
    }

    mod recursion {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub struct Tree { children: Vec<Tree>, forest: Option<Box<Forest>> }
            #[derive(ToJsonSchema)]
            pub struct Forest { trees: Vec<Tree>, first: Option<Box<Tree>> }
            #[derive(ToJsonSchema)]
            pub enum Expr {
                Leaf(u8),
                Neg(Box<Expr>),
                Add { left: Box<Self>, right: Box<Self> },
            }
            #[derive(ToJsonSchema)]
            pub struct Node { next: Option<Box<Self>>, value: u8 }
            #[derive(ToJsonSchema)]
            pub struct List<T> { head: T, tail: Option<Box<List<T>>> }
        }

        #[test]
        fn recursion_and_mutual_recursion_keep_their_definitions() {
            assert_parity::<Tree>(SOURCE, module_path!(), Some("Tree"));
            assert_parity::<Forest>(SOURCE, module_path!(), Some("Forest"));
            assert_parity::<Expr>(SOURCE, module_path!(), Some("Expr"));
            assert_parity::<List<Tree>>(SOURCE, module_path!(), Some("List<Tree>"));
        }

        #[test]
        fn self_names_the_type_being_defined() {
            assert_parity::<Node>(SOURCE, module_path!(), Some("Node"));
        }
    }

    mod attributes {
        use super::{ToJsonSchema, assert_parity};
        use serde::Deserialize;

        compiled_and_text! {
            SOURCE;
            /// Every attribute the derive reads, on the containers it fits.
            #[derive(Deserialize, ToJsonSchema)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            #[json_schema(title = "All", description = "Every attribute.", id = "https://example.com/all", comment = "A comment.")]
            pub struct All {
                /// A documented field
                /// over two lines.
                #[serde(rename = "renamed", alias = "other")]
                pub first_field: u8,
                #[serde(default)]
                #[json_schema(default = 5, minimum = 1, maximum = 9, multiple_of = 2)]
                pub with_default: i32,
                #[serde(skip)]
                pub skipped: u8,
                #[serde(skip_deserializing)]
                pub not_read: u8,
                #[serde(flatten)]
                pub flat: Flat,
                #[json_schema(required)]
                pub required_option: Option<u8>,
                #[json_schema(exclusive_minimum = 0.5, exclusive_maximum = 10)]
                pub bounded: f32,
                #[json_schema(min_length = 1, max_length = 8, pattern = "^a")]
                pub text: String,
                #[json_schema(min_items = 1, max_items = 3, unique_items)]
                pub list: Vec<u8>,
                #[json_schema(deprecated)]
                pub old: Option<bool>,
                #[json_schema(with = "String")]
                pub as_string: u64,
                pub nested: Tagged,
                pub adjacent: Adjacent,
                pub untagged: Untagged,
                pub newtype: Meters,
                pub transparent: Transparent,
                pub forwarded: Forwarded,
                pub tuple: Pair,
                pub unit: Unit,
                pub values: Values,
                pub with_other: WithOther,
                pub generic_flat: GenericFlat<u8>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct Flat {
                pub inner: String,
                #[serde(flatten)]
                pub extra: std::collections::BTreeMap<String, u8>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = "t", rename_all = "SCREAMING_SNAKE_CASE")]
            pub enum Tagged {
                Unit,
                #[serde(rename = "renamed")]
                Struct { a: u8, #[serde(default)] b: Option<u8> },
                Newtype(Flat),
                #[serde(skip)]
                Skipped,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = "t", content = "c", rename_all = "kebab-case")]
            pub enum Adjacent {
                UnitVariant,
                Tuple(u8, String),
                Newtype(u8),
                Struct { x: i64 },
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(untagged)]
            #[json_schema(one_of)]
            pub enum Untagged {
                Number(u8),
                Text(String),
                Both { n: u8, t: String },
                Nothing,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[json_schema(description = "Meters.", minimum = 0)]
            pub struct Meters(pub f64);

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(transparent)]
            pub struct Transparent {
                pub value: Option<String>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(from = "String")]
            pub struct Forwarded {
                pub text: String,
            }

            impl From<String> for Forwarded {
                fn from(text: String) -> Self {
                    Self { text }
                }
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct Pair(pub u8, pub String);

            #[derive(Deserialize, ToJsonSchema)]
            pub struct Unit;

            #[derive(Deserialize, ToJsonSchema)]
            pub enum Values {
                #[json_schema(value = "a")]
                A,
                B,
                #[serde(rename = "see")]
                C,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = "kind")]
            pub enum WithOther {
                Known { x: u8 },
                #[serde(other)]
                Unknown,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct GenericFlat<T> {
                pub t: T,
                #[serde(flatten)]
                pub flat: Flat,
            }
        }

        #[test]
        fn every_attribute_matches_the_derive() {
            assert_parity::<All>(SOURCE, module_path!(), Some("All"));
            assert_parity::<Tagged>(SOURCE, module_path!(), Some("Tagged"));
            assert_parity::<Untagged>(SOURCE, module_path!(), Some("Untagged"));
            assert_parity::<Forwarded>(SOURCE, module_path!(), Some("Forwarded"));
            assert_parity::<GenericFlat<Values>>(
                SOURCE,
                module_path!(),
                Some("GenericFlat<Values>"),
            );
        }
    }

    mod shadowing {
        use super::{ToJsonSchema, assert_parity};

        compiled_and_text! {
            SOURCE;
            #[derive(ToJsonSchema)]
            pub struct A { x: Option, y: Vec<Option>, z: inner::Thing, w: Box<String> }
            #[derive(ToJsonSchema)]
            pub struct Option { y: u8 }
            #[derive(ToJsonSchema)]
            pub struct String { s: bool }
            pub mod inner {
                use super::ToJsonSchema;
                #[derive(ToJsonSchema)]
                pub struct Thing { option: core::option::Option<super::Option>, s: std::string::String }
            }
        }

        #[test]
        fn a_local_type_shadows_the_prelude() {
            assert_parity::<A>(SOURCE, module_path!(), None);
        }
    }
}

// ------------------------------------------------------------------- scopes and shadowing

#[test]
fn modules_uses_and_function_scopes_resolve_as_rust_does() {
    let text: &str = "
        use self::inner::Item as Renamed;
        mod inner {
            use super::Outer;
            #[derive(ToJsonSchema)]
            pub struct Item { outer: Outer }
        }
        #[derive(ToJsonSchema)]
        struct Outer { x: u8 }
        #[derive(ToJsonSchema)]
        struct A { renamed: Renamed, path: crate::inner::Item, glob: globbed::Glob }
        mod globbed {
            pub use self::deep::*;
            mod deep {
                #[derive(ToJsonSchema)]
                pub struct Glob { g: bool }
            }
        }
        fn f() {
            #[derive(ToJsonSchema)]
            struct Outer { shadowed: bool }
        }
    ";
    let schema: Value = schema_of(text, Some("A"));
    assert_eq!(schema["properties"]["renamed"]["$ref"], "#/$defs/Item");
    assert_eq!(schema["properties"]["path"]["$ref"], "#/$defs/Item");
    assert_eq!(schema["properties"]["glob"]["$ref"], "#/$defs/Glob");
    assert_eq!(
        schema["$defs"]["Outer"]["properties"]["x"]["type"],
        "integer"
    );
}

#[test]
fn same_name_types_in_different_modules_are_different_definitions() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct A { one: a::Thing, two: b::Thing }
        mod a { #[derive(ToJsonSchema)] pub struct Thing { a: u8 } }
        mod b { #[derive(ToJsonSchema)] pub struct Thing { b: u8 } }
    ";
    let schema: Value = schema(text);
    let defs = schema["$defs"].as_object().expect("$defs");
    assert_eq!(defs.len(), 2, "{defs:?}");
}

#[test]
fn cfg_removes_items_fields_and_variants() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct A {
            #[cfg(feature = \"x\")]
            gone: Missing,
            #[cfg(not(feature = \"x\"))]
            kept: u8,
        }
    ";
    let schema: Value = schema(text);
    assert!(schema["properties"].get("gone").is_none());
    assert_eq!(schema["properties"]["kept"]["type"], "integer");
}

#[test]
fn cfg_predicates_hold_as_with_nothing_set() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct A {
            #[cfg(true)] a: u8,
            #[cfg(false)] b: u8,
            #[cfg(not(false))] c: u8,
            #[cfg(any(test, all(not(unix), true)))] d: u8,
            #[cfg(all(true, target_os = \"linux\"))] e: u8,
            #[cfg_attr(false, cfg(true))] f: u8,
            #[cfg_attr(true, cfg(false))] g: u8,
        }
    ";
    let expected: Value = json!(["a", "c", "d", "f"]);
    let actual: Value = schema(text)["required"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn cfg_on_modules_consts_uses_aliases_and_functions_picks_the_branch_with_nothing_set() {
    let text: &str = "
        #[derive(ToJsonSchema)] struct Root { t: m::T, n: [u8; N], u: U, v: V }
        #[cfg(feature = \"a\")] mod m { #[derive(ToJsonSchema)] pub struct T { pub a: u8 } }
        #[cfg(not(feature = \"a\"))] mod m { #[derive(ToJsonSchema)] pub struct T { pub b: String } }
        #[cfg(feature = \"a\")] const N: usize = 1;
        #[cfg(not(feature = \"a\"))] const N: usize = 2;
        #[cfg(feature = \"a\")] use a::X as U;
        #[cfg(not(feature = \"a\"))] use std::string::String as U;
        #[cfg(feature = \"a\")] type V = u8;
        #[cfg(not(feature = \"a\"))] type V = bool;
    ";
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "t": { "$ref": "#/$defs/T" },
            "n": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 255 },
                   "minItems": 2, "maxItems": 2 },
            "u": { "type": "string" },
            "v": { "type": "boolean" },
        },
        "required": ["t", "n", "u", "v"],
        "$defs": {
            "T": { "type": "object", "properties": { "b": { "type": "string" } },
                   "required": ["b"] }
        }
    });
    let actual: Value = schema(text);
    assert_eq!(expected, actual);
}

#[test]
fn a_module_or_function_a_cfg_removes_has_no_root() {
    let text: &str = "
        #[cfg(test)] mod tests { mod inner { #[derive(ToJsonSchema)] struct Fixture { a: u8 } } }
        #[cfg(test)] fn f() { #[derive(ToJsonSchema)] struct Local { a: u8 } }
        #[derive(ToJsonSchema)] struct Real { b: u8 }
    ";
    let from_rust: FromRust =
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default()).expect("reads");
    let roots: Vec<&str> = from_rust
        .roots
        .iter()
        .map(|root| root.name.as_str())
        .collect();
    assert_eq!((vec!["Real"], "Real"), (roots, from_rust.root.as_str()));
}

#[test]
fn attributes_behind_an_inactive_cfg_attr_are_warnings_at_the_cfg_attr() {
    let text: &str = "
        #[derive(ToJsonSchema)]
        struct A {
            #[cfg_attr(feature = \"serde\", serde(rename = \"userName\", default))]
            user_name: String,
            #[cfg_attr(feature = \"x\", doc = \"read by rustdoc only\")]
            b: u8,
        }
        struct Unreached { #[cfg_attr(test, serde(skip))] a: u8 }
    ";
    let from_rust: FromRust =
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default()).expect("reads");
    let expected: Vec<(DiagnosticKind, &str, &str, Option<&str>)> = vec![(
        DiagnosticKind::InactiveCfgAttr,
        "#[cfg_attr(feature = \"serde\", serde(rename = \"userName\", default))]",
        "this attribute applies only under `feature = \"serde\"`, and no `cfg` is set here, so \
         the schema does not follow it",
        Some("write what it holds without `cfg_attr` to see its effect"),
    )];
    let actual: Vec<(DiagnosticKind, &str, &str, Option<&str>)> = from_rust
        .warnings
        .iter()
        .map(|warning: &SourceDiagnostic| {
            let span: &SourceSpan = warning.span.as_ref().expect("a place in the text");
            (
                warning.kind,
                &text[span.bytes.clone()],
                warning.message.as_str(),
                warning.help.as_deref(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
    let schema: Value = from_rust.result.expect("generates").to_value();
    assert_eq!(json!(["user_name", "b"]), schema["required"]);
}

#[test]
fn a_derive_behind_an_inactive_cfg_attr_is_at_the_cfg_attr() {
    let hidden: &str = "#[cfg_attr(feature = \"schema\", derive(Debug, ToJsonSchema))]";
    let alone: String = format!("{hidden} struct A {{ a: u8 }}");
    let used: String = format!("#[derive(ToJsonSchema)] struct B {{ a: A }} {alone}");
    for text in [alone, used] {
        let diagnostics: Vec<SourceDiagnostic> = diagnostics_of(&text, None);
        let expected: Vec<(DiagnosticKind, &str, &str)> = vec![(
            DiagnosticKind::InactiveCfgAttr,
            hidden,
            "`A` derives `ToJsonSchema` only under `feature = \"schema\"`, and no `cfg` is set \
             here",
        )];
        let actual: Vec<(DiagnosticKind, &str, &str)> = diagnostics
            .iter()
            .map(|diagnostic: &SourceDiagnostic| {
                let span: &SourceSpan = diagnostic.span.as_ref().expect("a place in the text");
                (
                    diagnostic.kind,
                    &text[span.bytes.clone()],
                    diagnostic.message.as_str(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }
}

#[test]
fn a_macro_in_a_function_body_declares_nothing() {
    let text: &str = "
        fn helper() {
            make_types! { #[derive(ToJsonSchema)] struct Hidden { secret: u8 } }
            macro_rules! make { () => { #[derive(ToJsonSchema)] struct Made { secret: u8 } } }
        }
        #[derive(ToJsonSchema)] struct Real { b: u8 }
    ";
    assert_eq!(json!(["b"]), schema(text)["required"]);
}

#[test]
fn the_default_root_is_a_type_a_path_names() {
    let text: &str = "
        fn helper() { #[derive(ToJsonSchema)] struct Local { secret: u8 } }
        #[derive(ToJsonSchema)] struct Real { b: u8 }
    ";
    assert_eq!(json!(["b"]), schema(text)["required"]);
}

// ----------------------------------------------------------------------------------- names

/// `(the text at the diagnostic's bytes, message, help)` of each `kind` diagnostic, which all
/// must be; the text is empty for one without a place.
fn explained(text: &str, root: Option<&str>, kind: DiagnosticKind) -> Vec<[String; 3]> {
    diagnostics_of(text, root)
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| {
            assert_eq!(kind, diagnostic.kind, "{diagnostic:?}");
            [
                diagnostic
                    .span
                    .map_or_else(String::new, |span: SourceSpan| text[span.bytes].to_owned()),
                diagnostic.message,
                diagnostic.help.unwrap_or_default(),
            ]
        })
        .collect()
}

#[test]
fn names_resolve_through_any_number_of_globs() {
    let expected: Value = schema("#[derive(ToJsonSchema)] struct Job { id: u32 }");
    for imports in [
        "use std::collections::*; use chrono::*;",
        "use crate::models::*; use crate::types::*;",
        "use super::*; use crate::types::*; use other_crate::prelude::*;",
        "pub use m1::*; pub use m2::*; pub use m3::*; mod m1 { use super::*; } \
         mod m2 { use super::*; } mod m3 { use super::*; }",
    ] {
        let actual: Value = schema(&format!(
            "{imports} #[derive(ToJsonSchema)] struct Job {{ id: u32 }}"
        ));
        assert_eq!(expected, actual, "{imports}");
    }
}

#[test]
fn a_std_name_outside_the_prelude_needs_its_import() {
    for (ty, name, import) in [
        (
            "HashMap<String, u8>",
            "HashMap",
            "std::collections::HashMap",
        ),
        ("Duration", "Duration", "std::time::Duration"),
        ("Cell<u8>", "Cell", "std::cell::Cell"),
        ("Rc<u8>", "Rc", "std::rc::Rc"),
        ("PathBuf", "PathBuf", "std::path::PathBuf"),
    ] {
        let item: String = format!("#[derive(ToJsonSchema)] struct A {{ a: {ty} }}");
        let expected: Vec<[String; 3]> = vec![[
            ty.to_owned(),
            format!("cannot find `{name}`: nothing here declares or imports it"),
            format!("add `use {import};`"),
        ]];
        let actual: Vec<[String; 3]> = explained(&item, None, DiagnosticKind::UnknownType);
        assert_eq!(expected, actual);
        let module: &str = import.rsplit_once("::").expect("a module").0;
        let in_full: Value = schema(&item.replace(name, import));
        for imports in [format!("use {import};"), format!("use {module}::*;")] {
            let imported: Value = schema(&format!("{imports} {item}"));
            assert_eq!(in_full, imported, "{imports}");
        }
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one line per mapped type")]
fn a_glob_gives_every_mapped_type_its_module_exports() {
    // (the glob's module, the type as written through it, the type in full)
    for (module, ty, in_full) in [
        ("chrono", "DateTime<Utc>", "chrono::DateTime<chrono::Utc>"),
        ("chrono", "TimeDelta", "chrono::TimeDelta"),
        ("chrono", "Duration", "chrono::Duration"),
        ("chrono", "NaiveDate", "chrono::NaiveDate"),
        (
            "chrono::prelude",
            "DateTime<Utc>",
            "chrono::DateTime<chrono::Utc>",
        ),
        (
            "chrono::prelude",
            "DateTime<FixedOffset>",
            "chrono::DateTime<chrono::FixedOffset>",
        ),
        (
            "chrono::prelude",
            "DateTime<Local>",
            "chrono::DateTime<chrono::Local>",
        ),
        ("chrono::prelude", "NaiveDateTime", "chrono::NaiveDateTime"),
        ("chrono::prelude", "NaiveTime", "chrono::NaiveTime"),
        ("chrono::prelude", "Weekday", "chrono::Weekday"),
        ("chrono::prelude", "Month", "chrono::Month"),
        ("chrono::naive", "NaiveDate", "chrono::NaiveDate"),
        (
            "chrono::offset",
            "chrono::DateTime<Utc>",
            "chrono::DateTime<chrono::Utc>",
        ),
        (
            "std::hash",
            "std::collections::HashMap<String, u8, RandomState>",
            "std::collections::HashMap<String, u8, std::hash::RandomState>",
        ),
        (
            "std::collections::hash_map",
            "HashMap<String, u8, RandomState>",
            "std::collections::HashMap<String, u8, std::hash::RandomState>",
        ),
        (
            "std::collections::hash_set",
            "HashSet<u8>",
            "std::collections::HashSet<u8>",
        ),
        (
            "std::collections::btree_map",
            "BTreeMap<String, u8>",
            "std::collections::BTreeMap<String, u8>",
        ),
        (
            "std::collections::btree_set",
            "BTreeSet<u8>",
            "std::collections::BTreeSet<u8>",
        ),
        (
            "std::collections::vec_deque",
            "VecDeque<u8>",
            "std::collections::VecDeque<u8>",
        ),
        (
            "std::collections::linked_list",
            "LinkedList<u8>",
            "std::collections::LinkedList<u8>",
        ),
        (
            "std::collections::binary_heap",
            "BinaryHeap<u8>",
            "std::collections::BinaryHeap<u8>",
        ),
        ("std::collections", "Bound<u8>", "std::ops::Bound<u8>"),
        (
            "std::ops",
            "RangeInclusive<u8>",
            "std::ops::RangeInclusive<u8>",
        ),
        ("std::sync", "Weak<u8>", "std::sync::Weak<u8>"),
        ("std::rc", "Weak<u8>", "std::rc::Weak<u8>"),
        ("core::cell", "RefCell<u8>", "std::cell::RefCell<u8>"),
        (
            "alloc::borrow",
            "Cow<'static, str>",
            "std::borrow::Cow<'static, str>",
        ),
        (
            "std::sync::atomic",
            "AtomicU8",
            "std::sync::atomic::AtomicU8",
        ),
        ("std::num", "NonZeroU8", "std::num::NonZeroU8"),
        ("std::num", "NonZero<u8>", "std::num::NonZero<u8>"),
        ("std::num", "Wrapping<u8>", "std::num::Wrapping<u8>"),
        ("std::cmp", "Reverse<u8>", "std::cmp::Reverse<u8>"),
        (
            "std::marker",
            "PhantomData<u8>",
            "std::marker::PhantomData<u8>",
        ),
        ("std::net", "Ipv4Addr", "std::net::Ipv4Addr"),
        ("std::path", "PathBuf", "std::path::PathBuf"),
        ("std::ffi", "CString", "std::ffi::CString"),
        ("std::time", "SystemTime", "std::time::SystemTime"),
        (
            "json_schema_rs",
            "Nullable<u8>",
            "json_schema_rs::Nullable<u8>",
        ),
        ("serde_json", "Value", "serde_json::Value"),
        ("serde_json::value", "Value", "serde_json::Value"),
        (
            "serde_json::value",
            "Box<RawValue>",
            "Box<serde_json::value::RawValue>",
        ),
        ("semver", "VersionReq", "semver::VersionReq"),
        ("uuid", "Uuid", "uuid::Uuid"),
        ("jiff", "Timestamp", "jiff::Timestamp"),
        ("jiff::civil", "Date", "jiff::civil::Date"),
        ("jiff::civil", "DateTime", "jiff::civil::DateTime"),
        ("url", "Url", "url::Url"),
        ("smol_str", "SmolStr", "smol_str::SmolStr"),
        ("rust_decimal", "Decimal", "rust_decimal::Decimal"),
        ("rust_decimal::prelude", "Decimal", "rust_decimal::Decimal"),
        ("bigdecimal", "BigDecimal", "bigdecimal::BigDecimal"),
        ("bytes", "BytesMut", "bytes::BytesMut"),
        ("arrayvec", "ArrayVec<u8, 4>", "arrayvec::ArrayVec<u8, 4>"),
        ("arrayvec", "ArrayString<4>", "arrayvec::ArrayString<4>"),
        (
            "smallvec",
            "SmallVec<[u8; 4]>",
            "smallvec::SmallVec<[u8; 4]>",
        ),
        ("either", "Either<u8, String>", "either::Either<u8, String>"),
        (
            "indexmap",
            "IndexMap<String, u8>",
            "indexmap::IndexMap<String, u8>",
        ),
        (
            "indexmap::map",
            "IndexMap<String, u8>",
            "indexmap::IndexMap<String, u8>",
        ),
        ("indexmap::set", "IndexSet<u8>", "indexmap::IndexSet<u8>"),
    ] {
        let expected: Value = schema(&format!(
            "#[derive(ToJsonSchema)] struct A {{ a: {in_full} }}"
        ));
        let actual: Value = schema(&format!(
            "use {module}::*; #[derive(ToJsonSchema)] struct A {{ a: {ty} }}"
        ));
        assert_eq!(expected, actual, "use {module}::*; {ty}");
    }
}

#[test]
fn a_glob_does_not_give_a_mapped_type_its_module_lacks() {
    for (module, ty) in [
        ("chrono::prelude", "TimeDelta"),
        ("chrono::offset", "NaiveDate"),
        ("std::collections", "RandomState"),
        ("std::collections::hash_map", "HashSet<u8>"),
        ("serde_json", "Box<RawValue>"),
        ("indexmap::set", "IndexMap<String, u8>"),
        ("jiff", "Date"),
    ] {
        let text: String =
            format!("use {module}::*; #[derive(ToJsonSchema)] struct A {{ a: {ty} }}");
        let expected: Vec<DiagnosticKind> = vec![DiagnosticKind::UnknownType];
        let actual: Vec<DiagnosticKind> = diagnostics_of(&text, None)
            .into_iter()
            .map(|diagnostic: SourceDiagnostic| diagnostic.kind)
            .collect();
        assert_eq!(expected, actual, "{text}");
    }
}

#[test]
fn a_prelude_name_needs_no_import() {
    let expected: Value = schema(
        "#[derive(ToJsonSchema)] struct A { a: std::option::Option<std::vec::Vec<\
         std::boxed::Box<std::string::String>>>, b: std::result::Result<u8, u8> }",
    );
    let actual: Value = schema(
        "#[derive(ToJsonSchema)] struct A { a: Option<Vec<Box<String>>>, b: Result<u8, u8> }",
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_name_a_glob_of_another_file_may_give_is_not_taken_for_std() {
    let text: &str = "use crate::types::*; #[derive(ToJsonSchema)] struct A { timeout: Duration }";
    let expected: Vec<[String; 3]> = vec![[
        "Duration".to_owned(),
        "cannot find `Duration`: it may come from `use crate::types::*`, whose names are not in this \
         file, and only this file is read"
            .to_owned(),
        "add `use std::time::Duration;`".to_owned(),
    ]];
    let actual: Vec<[String; 3]> = explained(text, None, DiagnosticKind::UnknownType);
    assert_eq!(expected, actual);
}

#[test]
fn an_unknown_root_lists_the_types_that_can_be_it() {
    let text: &str = "#[derive(ToJsonSchema)] struct A; #[derive(ToJsonSchema)] struct B<T>(T); \
                      mod m { #[derive(ToJsonSchema)] pub struct C; }";
    let expected: Vec<[String; 3]> = vec![[
        String::new(),
        "cannot find `D`: only this file's types and the types json-schema-rs maps are known here"
            .to_owned(),
        "the root can be `A`, `B<..>`, `m::C`".to_owned(),
    ]];
    let actual: Vec<[String; 3]> = explained(text, Some("D"), DiagnosticKind::UnknownType);
    assert_eq!(expected, actual);
}

#[test]
fn the_result_aliases_of_std_modules_are_named_as_such() {
    for (ty, module) in [
        ("std::io::Result<u8>", "io"),
        ("std::fmt::Result", "fmt"),
        ("std::thread::Result<u8>", "thread"),
    ] {
        let text: String = format!("#[derive(ToJsonSchema)] struct A {{ a: {ty} }}");
        let actual: Vec<SourceDiagnostic> = diagnostics_of(&text, None);
        assert_eq!(1, actual.len(), "{actual:?}");
        assert_eq!(DiagnosticKind::UnknownType, actual[0].kind);
        assert!(
            actual[0].message.contains(&format!("{module}::Result"))
                && !actual[0].message.contains("generic argument")
                && actual[0].help.as_deref() != Some("rustc rejects this too"),
            "{actual:?}"
        );
    }
}

#[test]
fn a_unit_map_key_is_rejected_though_an_unknown_one_is_reported_once() {
    let text = |key: &str| {
        format!(
            "use std::collections::HashMap; #[derive(ToJsonSchema)] struct A {{ a: HashMap<{key}, u8> }}"
        )
    };
    let unit: Vec<SourceDiagnostic> = diagnostics_of(&text("()"), None);
    assert_eq!(1, unit.len(), "{unit:?}");
    assert!(unit[0].message.contains("key"), "{unit:?}");
    let expected: Vec<(DiagnosticKind, String, usize, usize)> =
        vec![(DiagnosticKind::UnknownType, "Nope".to_owned(), 1, 78)];
    let actual: Vec<(DiagnosticKind, String, usize, usize)> = located(&text("Nope"), None);
    assert_eq!(expected, actual);
}

// ---------------------------------------------------------------------------------- values

#[test]
fn line_breaks_in_docs_and_strings_are_read_as_rustc_reads_them() {
    let text: &str = "/** first line\n second line */\n#[derive(ToJsonSchema)]\n\
                      #[json_schema(title = r\"multi\nline\")]\nstruct A {\n  /// One\n  /// two\n  a: u8,\n}\n";
    let expected: Value = schema(text);
    assert_eq!("multi\nline", expected["title"]);
    let actual: Value = schema(&text.replace('\n', "\r\n"));
    assert_eq!(expected, actual);
}

#[test]
fn an_escaped_carriage_return_stays() {
    let actual: Value =
        schema("#[derive(ToJsonSchema)] #[json_schema(title = \"a\\r\\nb\")] struct A;");
    assert_eq!("a\r\nb", actual["title"]);
}

/// The README's `from-rust` example.
mod readme {
    include!("from_rust_support/readme_example.rs");

    #[test]
    fn the_readme_holds_the_example_compiled_here_and_it_runs() {
        let readme: &str = include_str!("../../README.md");
        let example: &str = include_str!("from_rust_support/readme_example.rs");
        assert!(readme.contains(&format!("```rust\n{example}```")));
        main().expect("a schema");
    }
}

/// The kinds of the diagnostics [`FromRustError::shown`] keeps, with all the kinds there are.
fn shown_kinds(text: &str) -> (Vec<DiagnosticKind>, Vec<DiagnosticKind>) {
    let options: FromRustOptions<'_> = FromRustOptions {
        root: None,
        settings: ReverseCodeGenSettings::default(),
    };
    match rust_to_json_schema(&RustSource::new(text), &options) {
        Ok(from_rust) => panic!("expected diagnostics, got {:?}", from_rust.result),
        Err(error) => (
            error
                .shown()
                .map(|diagnostic: &SourceDiagnostic| diagnostic.kind)
                .collect(),
            error
                .diagnostics
                .iter()
                .map(|diagnostic: &SourceDiagnostic| diagnostic.kind)
                .collect(),
        ),
    }
}

#[test]
fn after_a_syntax_error_a_name_that_may_follow_from_it_is_not_shown() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { a: Missing }\nstruct B { b: u8 = }\n";
    let expected: (Vec<DiagnosticKind>, Vec<DiagnosticKind>) = (
        vec![DiagnosticKind::Syntax],
        vec![DiagnosticKind::UnknownType, DiagnosticKind::Syntax],
    );
    let actual: (Vec<DiagnosticKind>, Vec<DiagnosticKind>) = shown_kinds(text);
    assert_eq!(expected, actual);
}

#[test]
fn without_a_syntax_error_every_diagnostic_is_shown() {
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A { a: Missing }\n";
    let expected: (Vec<DiagnosticKind>, Vec<DiagnosticKind>) = (
        vec![DiagnosticKind::UnknownType],
        vec![DiagnosticKind::UnknownType],
    );
    let actual: (Vec<DiagnosticKind>, Vec<DiagnosticKind>) = shown_kinds(text);
    assert_eq!(expected, actual);
}

#[test]
fn a_generator_error_names_the_root_and_how_to_go_on() {
    let from_rust: FromRust = FromRust {
        roots: Vec::new(),
        root: "A".to_owned(),
        result: Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft04,
            keyword: "$dynamicRef".to_owned(),
            pointer: "/properties/a".to_owned(),
        }]),
        warnings: Vec::new(),
    };
    let expected: Vec<SourceDiagnostic> = vec![SourceDiagnostic {
        kind: DiagnosticKind::Generator { code: 5005 },
        message: "the schema of `A` cannot be written: `$dynamicRef` at \"/properties/a\" \
                  cannot be written exactly in draft-04"
            .to_owned(),
        help: Some(
            "choose a newer target dialect, or change the type so it does not need `$dynamicRef`"
                .to_owned(),
        ),
        span: None,
    }];
    let actual: Vec<SourceDiagnostic> = match from_rust.into_schema() {
        Ok(_) => panic!("expected the generator's error"),
        Err(error) => error.diagnostics,
    };
    assert_eq!(expected, actual);
}

#[test]
fn a_generator_kind_reads_its_code_and_falls_back_for_a_number_that_names_none() {
    use json_schema_rs::diagnostics::HasDiagnostic as _;
    let expected: Vec<&str> = vec!["JSRS05005", "JSRS05004", "JSRS05004", "JSRS05004"];
    let actual: Vec<&str> = [5005_u16, 0, 4001, 5999]
        .into_iter()
        .map(|code: u16| DiagnosticKind::Generator { code }.diagnostic().code)
        .collect();
    assert_eq!(expected, actual);
}

// --- schema attributes only compiled code can evaluate ---

#[test]
fn an_attribute_value_that_is_a_rust_expression_is_reported_where_it_is() {
    let text: &str = "#[derive(ToJsonSchema)]
#[json_schema(example = first(), extend(\"x\" = SECOND))]
struct S { #[json_schema(example = third())] a: u8 }";
    let expected: Vec<(DiagnosticKind, String, usize, usize)> = vec![
        (DiagnosticKind::Macro, "first".to_owned(), 2, 25),
        (DiagnosticKind::Macro, "SECOND".to_owned(), 2, 47),
        (DiagnosticKind::Macro, "third".to_owned(), 3, 36),
    ];
    let mut actual: Vec<(DiagnosticKind, String, usize, usize)> = located(text, None);
    actual.sort_by_key(|&(_, _, line, column)| (line, column));
    assert_eq!(expected, actual);
}

#[test]
fn a_repr_discriminant_that_is_a_rust_expression_is_reported_with_those_that_follow_it() {
    let text: &str = "#[derive(ToJsonSchema)]
#[json_schema(repr)]
#[repr(u8)]
enum E { A = BASE + 1, B, C = 9, D }";
    let expected: Vec<(DiagnosticKind, String, usize, usize)> = vec![
        (DiagnosticKind::Macro, "BASE + 1".to_owned(), 4, 14),
        (DiagnosticKind::Macro, "B".to_owned(), 4, 24),
    ];
    let actual: Vec<(DiagnosticKind, String, usize, usize)> = located(text, None);
    assert_eq!(expected, actual);
}

#[test]
fn an_id_in_extend_is_reported_at_the_keyword() {
    let text: &str = r#"#[derive(ToJsonSchema)]
#[json_schema(extend("x" = 1, "$id" = "https://a.b/c"))]
struct S { a: u8 }"#;
    let expected: Vec<(DiagnosticKind, String, usize, usize)> = vec![(
        DiagnosticKind::Attribute { code: 5032 },
        "\"$id\"".to_owned(),
        2,
        31,
    )];
    let actual: Vec<(DiagnosticKind, String, usize, usize)> = located(text, None);
    assert_eq!(expected, actual);
}
