use json_schema_rs::{FromRustOptions, GeneratedSchema, RustSource, rust_to_json_schema};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = "#[derive(ToJsonSchema)] struct Config { port: u16 }";
    let options = FromRustOptions::default();
    let schema: GeneratedSchema =
        rust_to_json_schema(&RustSource::new(text), &options)?.into_schema()?;
    println!("{:#}", schema.to_value());
    Ok(())
}
