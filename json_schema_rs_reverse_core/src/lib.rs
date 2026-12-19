//! The reader behind json-schema-rs's `#[derive(ToJsonSchema)]`: [`reader::read_model`] reads a type's
//! definition, with its `#[serde(...)]` and `#[json_schema(...)]` attributes, into a [`model::TypeModel`] of the
//! schema serde reads it as. The derive emits its impl from the model; the reader holds no code generation and
//! the emitter reads no attribute (DESIGN.md, *Crates*).
//!
//! It depends only on `syn` and `proc-macro2`, so the derive compiles alongside the library instead of after it.

pub mod model;
pub mod reader;
pub mod rename_rule;
