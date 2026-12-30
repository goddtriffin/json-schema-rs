//! The reader behind json-schema-rs's `#[derive(ToJsonSchema)]`: [`reader::read_model`] reads a type's
//! definition, with its `#[serde(...)]` and `#[json_schema(...)]` attributes, into a [`model::TypeModel`] of the
//! schema serde reads it as. The derive emits its impl from the model; the reader holds no code generation and
//! the emitter reads no attribute (DESIGN.md, *Crates*).
//!
//! With the `source` feature, `source::scan` splits Rust source text into the items the run-time path reads, with
//! their scopes, imports and positions.
//!
//! It depends only on `syn` and `proc-macro2`, so the derive compiles alongside the library instead of after it.
//!
//! **Internal:** only json-schema-rs's own crates use it, each at this exact version. It has no stable API: any
//! release may change or remove any item.

pub mod codes;
pub mod depth;
pub mod model;
pub mod reader;
pub mod rename_rule;
#[cfg(feature = "source")]
pub mod source;
mod validation;
