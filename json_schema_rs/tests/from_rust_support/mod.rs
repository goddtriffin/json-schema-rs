//! Comparing `from_rust` with the compiled derive: the same items, compiled and as text.

use json_schema_rs::reverse_code_gen::from_rust::{
    FromRust, FromRustOptions, RustSource, rust_to_json_schema,
};
use json_schema_rs::{
    AdditionalProperties, Contract, GeneratedSchema, GeneratedSchemaResult, ReverseCodeGenError,
    ReverseCodeGenSettings, SchemaGenerator, TargetDialect, ToJsonSchema, ValidationAttributes,
};
use serde_json::{Value, json};

/// Every dialect, each with and without `inline_subschemas`, the latter with
/// `untagged_enum_variant_titles`, and once more with `additional_properties` and
/// `validation_attributes`; all of it in both contracts.
pub fn every_setting() -> Vec<ReverseCodeGenSettings> {
    let dialects: [TargetDialect; 7] = [
        TargetDialect::Draft202012,
        TargetDialect::Draft201909,
        TargetDialect::Draft07,
        TargetDialect::Draft06,
        TargetDialect::Draft04,
        TargetDialect::OpenApi31,
        TargetDialect::OpenApi30,
    ];
    let contracts: [Option<Contract>; 2] = [None, Some(Contract::Serialize)];
    contracts
        .into_iter()
        .flat_map(|contract: Option<Contract>| dialects.map(|dialect| (contract, dialect)))
        .flat_map(|(contract, dialect)| {
            [
                (false, None),
                (true, None),
                (false, Some(AdditionalProperties::Deny)),
            ]
            .map(
                |(inline_subschemas, additional_properties)| ReverseCodeGenSettings {
                    dialect: Some(dialect),
                    contract,
                    inline_subschemas,
                    untagged_enum_variant_titles: !inline_subschemas,
                    additional_properties,
                    validation_attributes: additional_properties
                        .map(|_: AdditionalProperties| ValidationAttributes::Read),
                    ..Default::default()
                },
            )
        })
        .collect()
}

/// A schema or the generator's errors, as JSON.
pub fn as_value(result: &GeneratedSchemaResult) -> Value {
    match result {
        Ok(schema) => json!({ "schema": GeneratedSchema::to_value(schema) }),
        Err(errors) => json!({
            "errors": errors.iter().map(ReverseCodeGenError::to_string).collect::<Vec<_>>()
        }),
    }
}

/// `from_rust`'s schema of `root` in `text` (the module `module_path`).
pub fn from_text(
    text: &str,
    module_path: &str,
    root: Option<&str>,
    settings: ReverseCodeGenSettings,
) -> Value {
    let source: RustSource<'_> = RustSource { text, module_path };
    let options: FromRustOptions<'_> = FromRustOptions { root, settings };
    let from_rust: FromRust = rust_to_json_schema(&source, &options)
        .unwrap_or_else(|diagnostics| panic!("diagnostics for {root:?}: {diagnostics:#?}"));
    as_value(&from_rust.result)
}

/// Asserts `from_rust` gives `T`'s compiled schema for `root` in `text`, in every setting.
pub fn assert_parity<T: ToJsonSchema + ?Sized>(text: &str, module_path: &str, root: Option<&str>) {
    for settings in every_setting() {
        let compiled: Value =
            as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
        let described: String = format!("{root:?} with {settings:?}");
        let actual: Value = from_text(text, module_path, root, settings);
        assert_eq!(compiled, actual, "{described}");
    }
}

/// Items compiled here and kept as text in `$source`, for `from_rust` to read.
#[macro_export]
macro_rules! compiled_and_text {
    ($source:ident; $($items:item)*) => {
        $($items)*
        #[doc = "The items above, as text."]
        const $source: &str = stringify!($($items)*);
    };
}
