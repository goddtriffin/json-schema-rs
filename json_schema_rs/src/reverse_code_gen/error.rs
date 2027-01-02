//! Errors from building a JSON Schema from Rust types.

use super::settings::TargetDialect;
use std::fmt;

/// Result of [`super::ToJsonSchema::json_schema`]: the schema, or every problem found while
/// building it.
pub type ReverseCodeGenResult = Result<crate::json_schema::JsonSchema, Vec<ReverseCodeGenError>>;

/// A problem that keeps a set of Rust types from producing a valid JSON Schema document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReverseCodeGenError {
    /// The `$id`s of two different schemas resolve to the same URI. A document may not hold two
    /// resources with one URI (2020-12 core §8.2.1). Equal copies of one resource are written
    /// once instead.
    DuplicateResourceId {
        /// [`super::ToJsonSchema::schema_id`] of the type embedded first, or the JSON Pointer
        /// (`#/properties/a`) of a hand-written schema in the document.
        first: String,
        /// Its `$id` as written.
        first_id: String,
        /// [`super::ToJsonSchema::schema_id`] of the type that collides with it, or the JSON
        /// Pointer of a hand-written schema in the document.
        second: String,
        /// Its `$id` as written.
        second_id: String,
    },
    /// Two schemas in one schema resource declare the same plain-name anchor: with a
    /// fragment-only `$id` (`#a`) in draft 4-7, with `$anchor` (which such an `$id` is written
    /// as) from 2019-09, or with `$dynamicAnchor` in 2020-12. A resource may not hold one anchor
    /// at two locations (the registry's `DuplicateAnchor`); equal entries of one name are merged
    /// instead.
    DuplicateAnchor {
        /// Where it is declared first: a JSON Pointer in the generated document, as a `#`
        /// fragment (`#/$defs/A`).
        first: String,
        /// Where it is declared again: a JSON Pointer like `first`.
        second: String,
        /// The anchor name, without `#`.
        anchor: String,
    },
    /// A type's `#[json_schema(id = "...")]` is not a URI reference (RFC 3986 / RFC 3987).
    InvalidResourceId {
        /// [`super::ToJsonSchema::schema_id`] of the type.
        schema_id: String,
        /// The `$id` as written.
        id: String,
        /// Why it is not a URI reference.
        reason: String,
    },
    /// A schema written out as JSON ([`super::schema_from_json`]) is not a JSON Schema object,
    /// or a standalone schema that
    /// [`SchemaGenerator::inline_subschema`](super::SchemaGenerator::inline_subschema) upgrades
    /// from the draft its `$schema` names does not convert into the 2020-12 model, or a schema
    /// the generator rewrites as JSON (settling `$recursiveRef`s and `$dynamicAnchor`s) does not
    /// read back because it nests arrays and objects deeper than
    /// [`SCHEMA_NESTING_LIMIT`](crate::SCHEMA_NESTING_LIMIT); that schema then stays unrewritten.
    /// Also a standalone that holds the key `json-schema-rs:inert:<keyword>` on a draft 4 to
    /// 2019-09 target whose draft ignores that keyword: the model holds the keyword there
    /// ([`GeneratedSchema::schema`](super::GeneratedSchema::schema)).
    /// Also a `$ref` that names nothing, where the document would lose it (it is in a keyword the
    /// draft ignores) or give it a target (`#/definitions/a` in drafts 0 to 2): the schema rejects
    /// every value, and the document would not.
    /// Also a schema whose `$schema` names an older draft, which ignores a keyword of a schema the
    /// generator made in it, such as the `prefixItems` of a tuple.
    InvalidSchema {
        /// The JSON: as written, or the standalone or rewritten schema's.
        json: String,
        /// Why it is not a schema object.
        reason: String,
    },
    /// The target dialect cannot express a keyword of the schema exactly, and no equivalent
    /// schema exists, so the generator refuses instead of approximating.
    UnrepresentableKeyword {
        /// The dialect being written.
        dialect: TargetDialect,
        /// The keyword (or, for a `null` type no keyword spells, `type`).
        keyword: String,
        /// JSON Pointer of the schema object holding it, in the generated document; relative to
        /// the standalone schema for what [`super::SchemaGenerator::inline_subschema`] refuses
        /// itself (a ref to a location the standalone's own draft drops that holds no schema,
        /// and a 2019-09 `$recursiveRef` or root `$recursiveAnchor` whose target the inlined
        /// body cannot keep). When the standalone's `$schema` names its draft, the pointer
        /// names the upgraded 2020-12 form the generator holds, not the form as written (a
        /// 2019-09 `items: [..]` entry is `/prefixItems/..`).
        pointer: String,
    },
    /// The schema of a `#[serde(flatten)]` field holds a reference whose target may reject keys it
    /// does not name. serde never hands the field the parent's own keys, so the schema must accept
    /// them there, but no copy that accepts them can stand in for the target: the schema a dynamic
    /// reference resolves to depends on where evaluation starts, a schema resource still being
    /// built cannot be read, and a copy of a schema inside a resource cannot carry what resolves
    /// against the resource's base URI (an anchor, a relative URI, an `$id`).
    UnflattenableReference {
        /// `$ref`, `$dynamicRef` or `$recursiveRef`.
        keyword: String,
        /// The reference as the generator holds it, a ref into a definition naming that
        /// definition by its preferred `$defs` key (the final key is chosen later), a ref into a
        /// resource naming it by its `$id`.
        reference: String,
    },
    /// The schema of a `#[serde(flatten)]` field holds a keyword whose verdict depends on keys
    /// serde never hands the field (the parent's own), and no rewrite of it leaves them out
    /// exactly: `minProperties` or `maxProperties` beside a hidden key an object may lack (an
    /// optional or aliased field), whose count is then unknown, or a `const` or `enum` with an
    /// object value, which compares the whole object.
    UnflattenableKeyword {
        /// `minProperties`, `maxProperties`, `const` or `enum`.
        keyword: String,
        /// The hidden keys it would see: for a count, the ones an object may lack.
        keys: Vec<String>,
    },
    /// A `#[serde(flatten)]` externally tagged enum may see two or more of its variants' keys
    /// (names and aliases) and another flattened field of the same parent, or the parent's
    /// unknown keys, may read some of them. serde gives the enum the first of its keys it finds
    /// and leaves the rest to the other field, so whether it accepts an object holding two of
    /// them depends on the order of the object's keys, which no schema can see.
    FlattenKeyOrder {
        /// The Rust name of the parent (`Name`, or `Enum::Variant` for a struct variant).
        parent: String,
        /// The parent's flattened field that is the enum, or the path of flattened fields down
        /// to it through structs that flatten (`p.e`) and the variants of internally tagged or
        /// untagged enums (`t.V.e`, with the variant's Rust name).
        field: String,
        /// The enum's keys the other field may read.
        keys: Vec<String>,
    },
    /// [`ReverseCodeGenSettings::definitions_path`](super::ReverseCodeGenSettings::definitions_path)
    /// is not a usable JSON Pointer for the target dialect.
    InvalidDefinitionsPath {
        /// The path as written.
        path: String,
        /// Why it cannot hold definitions.
        reason: String,
    },
    /// A non-object already sits where the definitions go (or on the way there), or a name the
    /// generator could not avoid is taken, so writing them there would overwrite it.
    DefinitionsPathOccupied {
        /// The normalized path.
        path: String,
    },
    /// A type with `$id` is a schema resource that must sit in its dialect's own definitions
    /// container to be found, and a custom
    /// [`definitions_path`](super::ReverseCodeGenSettings::definitions_path) puts it elsewhere.
    ResourceOutsideDefinitions {
        /// The normalized path.
        path: String,
        /// [`super::ToJsonSchema::schema_id`] of a type with `$id`.
        schema_id: String,
    },
    /// [`MetaSchema::Uri`](super::MetaSchema::Uri) is not an absolute URI.
    InvalidMetaSchemaUri {
        /// The URI as written.
        uri: String,
        /// Why it is not an absolute URI.
        reason: String,
    },
    /// A standalone schema passed to
    /// [`SchemaGenerator::inline_subschema`](super::SchemaGenerator::inline_subschema) keeps a
    /// `$dynamicAnchor` its own references may resolve through dynamically (a nested resource of it
    /// resolves a `$dynamicRef` through that name, or it refers outside the document), and a
    /// reference elsewhere in the document would resolve to it too: a `$dynamicRef` of another
    /// resource whose dynamic scope the anchor's resource can be in, or a reference outside the
    /// document, which may lead to one. A `$dynamicRef` resolves to the outermost resource in the
    /// dynamic scope that declares its anchor (2020-12 core §8.2.3.2), so the anchor must stay
    /// dynamic for the one and must not for the other.
    DynamicAnchorClash {
        /// The anchor name, without `#`.
        anchor: String,
        /// JSON Pointer of the schema in the generated document that keeps it for the inlined
        /// schema.
        kept: String,
        /// JSON Pointer of the schema whose reference it would capture.
        other: String,
    },
    /// A type holds itself through a hand-written type that implements only
    /// [`ToJsonSchema::json_schema`](super::ToJsonSchema::json_schema), which would never end. See
    /// [`ToJsonSchema::json_schema_with`](super::ToJsonSchema::json_schema_with) for what to
    /// implement instead.
    RecursiveJsonSchema {
        /// The hand-written type ([`std::any::type_name`]).
        type_name: String,
    },
    /// A hand-written schema on a draft 4 to 7 target holds a `$id` (draft-04 `id`) beside a
    /// `$ref` that names another resource than the one around it. Those drafts ignore every
    /// sibling of `$ref` (draft-07 core §8.3), so the generator drops it, and a `$ref` elsewhere
    /// names the resource it would declare, which then does not exist. A fragment-only `$id`
    /// (`#a`) names no other resource and is kept.
    RefToIgnoredId {
        /// The dialect being written.
        dialect: TargetDialect,
        /// The dropped identifier, as written.
        id: String,
        /// The `$ref` that names it, as written.
        reference: String,
    },
    /// A hand-written schema read in a draft 4 to 7 target's draft (no `$schema` of its own)
    /// declares a plain-name anchor with a keyword that draft does not read as one: `$anchor`,
    /// which only 2019-09 on defines, or, on draft 4, a fragment-only `$id`, where `id` names
    /// anchors. The model does not declare it, and a `$ref` that only it would satisfy names nothing
    /// there, so the target cannot resolve it.
    RefToInertAnchor {
        /// The dialect being written.
        dialect: TargetDialect,
        /// The keyword that declares it there: `$anchor` or `$id`.
        keyword: String,
        /// The anchor name, without `#`.
        anchor: String,
        /// The `$ref` that names it, as written.
        reference: String,
    },
    /// A derived type has an attribute that is wrong only for what serde writes, for example on a
    /// field with `#[serde(skip_deserializing)]`, and the schema is one of
    /// [`Contract::Serialize`](super::Contract::Serialize). The derive accepts the type, as its
    /// schema of what serde reads does not use the attribute.
    InvalidWrittenType {
        /// The type ([`std::any::type_name`]).
        type_name: String,
        /// The code of the attribute error's diagnostic (`JSRS05036`).
        code: &'static str,
        /// The attribute error.
        message: String,
    },
}

impl fmt::Display for ReverseCodeGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReverseCodeGenError::DuplicateResourceId {
                first,
                first_id,
                second,
                second_id,
            } => write!(
                f,
                "`{second}` ($id {second_id:?}) resolves to the same URI as `{first}` ($id \
                 {first_id:?})"
            ),
            ReverseCodeGenError::DuplicateAnchor {
                first,
                second,
                anchor,
            } => write!(
                f,
                "`{second}` declares the anchor {anchor:?}, which `{first}` already declares in \
                 the same schema resource"
            ),
            ReverseCodeGenError::InvalidResourceId {
                schema_id,
                id,
                reason,
            } => write!(
                f,
                "`{schema_id}` has $id {id:?}, which is not a URI reference: {reason}"
            ),
            ReverseCodeGenError::InvalidSchema { json, reason } => {
                write!(f, "{json} is not a JSON Schema object: {reason}")
            }
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect,
                keyword,
                pointer,
            } => write!(
                f,
                "`{keyword}` at {pointer:?} cannot be written exactly in {dialect}"
            ),
            ReverseCodeGenError::UnflattenableReference { keyword, reference } => write!(
                f,
                "`{keyword}` {reference:?} under #[serde(flatten)] may reject the parent's keys, \
                 and no copy of its target can be made to accept them"
            ),
            ReverseCodeGenError::UnflattenableKeyword { keyword, keys } => write!(
                f,
                "`{keyword}` under #[serde(flatten)] sees the parent's keys {keys:?}, which serde \
                 never hands the flattened field, and cannot be written without them"
            ),
            ReverseCodeGenError::FlattenKeyOrder {
                parent,
                field,
                keys,
            } => write_flatten_key_order(f, parent, field, keys),
            ReverseCodeGenError::InvalidDefinitionsPath { path, reason } => {
                write!(f, "definitions path {path:?} is not usable: {reason}")
            }
            ReverseCodeGenError::DefinitionsPathOccupied { path } => {
                write!(f, "definitions path {path:?} already holds a value")
            }
            ReverseCodeGenError::ResourceOutsideDefinitions { path, schema_id } => write!(
                f,
                "`{schema_id}` has an $id, so it cannot be placed under definitions path {path:?}"
            ),
            ReverseCodeGenError::InvalidMetaSchemaUri { uri, reason } => {
                write!(f, "meta schema {uri:?} is not an absolute URI: {reason}")
            }
            ReverseCodeGenError::DynamicAnchorClash {
                anchor,
                kept,
                other,
            } => write!(
                f,
                "the $dynamicAnchor {anchor:?} at {kept:?} must stay dynamic for the schema \
                 inlined there, but the reference at {other:?} would then resolve to it"
            ),
            ReverseCodeGenError::RecursiveJsonSchema { type_name } => write!(
                f,
                "`{type_name}` holds itself, and its `json_schema` cannot refer back to it; \
                 implement `json_schema_with` for it, and build `json_schema` from that with \
                 `SchemaGenerator::into_root_schema_for`"
            ),
            ReverseCodeGenError::RefToIgnoredId {
                dialect,
                id,
                reference,
            } => write_ref_to_ignored_id(f, *dialect, id, reference),
            ReverseCodeGenError::RefToInertAnchor {
                dialect,
                keyword,
                anchor,
                reference,
            } => write_ref_to_inert_anchor(f, *dialect, keyword, anchor, reference),
            ReverseCodeGenError::InvalidWrittenType {
                type_name, message, ..
            } => write!(
                f,
                "`{type_name}` has no schema of what serde writes: {message}"
            ),
        }
    }
}

fn write_flatten_key_order(
    f: &mut fmt::Formatter<'_>,
    parent: &str,
    field: &str,
    keys: &[String],
) -> fmt::Result {
    write!(
        f,
        "`{parent}.{field}` is a #[serde(flatten)] externally tagged enum, which takes the first \
         of its variant keys serde finds, and another flattened field of `{parent}` may read \
         {keys:?}, so what serde accepts depends on the order of the object's keys, which a \
         schema cannot see; rename the variant or field, or use an internally or adjacently \
         tagged enum"
    )
}

fn write_ref_to_ignored_id(
    f: &mut fmt::Formatter<'_>,
    dialect: TargetDialect,
    id: &str,
    reference: &str,
) -> fmt::Result {
    write!(
        f,
        "`$ref` {reference:?} names the $id {id:?}, which sits beside a `$ref`, where {dialect} \
         ignores it; move the $id off the schema with the `$ref` (wrap the `$ref` in an `allOf`)"
    )
}

fn write_ref_to_inert_anchor(
    f: &mut fmt::Formatter<'_>,
    dialect: TargetDialect,
    keyword: &str,
    anchor: &str,
    reference: &str,
) -> fmt::Result {
    write!(
        f,
        "`$ref` {reference:?} names the anchor {anchor:?}, which only `{keyword}` declares, and \
         {dialect} reads no anchor from `{keyword}`; declare it with the target's identifier \
         keyword (a fragment `$id`, or `id` on draft 4), or give the schema a `$schema` that \
         defines `{keyword}`"
    )
}

impl std::error::Error for ReverseCodeGenError {}

impl ReverseCodeGenError {
    /// Names `written` as the dialect of each of `errors` the generator reported while
    /// converting for `converted_as`, the target `written` is converted through
    /// ([`TargetDialect::converted_as`]): the error is about the dialect asked for.
    pub(super) fn name_written_dialect(
        errors: &mut [ReverseCodeGenError],
        converted_as: TargetDialect,
        written: TargetDialect,
    ) {
        for error in errors {
            match error {
                ReverseCodeGenError::UnrepresentableKeyword { dialect, .. }
                | ReverseCodeGenError::RefToIgnoredId { dialect, .. }
                | ReverseCodeGenError::RefToInertAnchor { dialect, .. }
                    if *dialect == converted_as =>
                {
                    *dialect = written;
                }
                _ => {}
            }
        }
    }
}

impl crate::diagnostics::HasDiagnostic for ReverseCodeGenError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            ReverseCodeGenError::DuplicateResourceId { .. } => {
                crate::diagnostics::DUPLICATE_SCHEMA_ID
            }
            ReverseCodeGenError::DuplicateAnchor { .. } => {
                crate::diagnostics::DUPLICATE_SCHEMA_ANCHOR
            }
            ReverseCodeGenError::InvalidResourceId { .. } => crate::diagnostics::INVALID_SCHEMA_ID,
            ReverseCodeGenError::InvalidSchema { .. } => {
                crate::diagnostics::INVALID_GENERATED_SCHEMA
            }
            ReverseCodeGenError::UnrepresentableKeyword { .. } => {
                crate::diagnostics::UNREPRESENTABLE_KEYWORD
            }
            ReverseCodeGenError::UnflattenableReference { .. } => {
                crate::diagnostics::UNFLATTENABLE_REFERENCE
            }
            ReverseCodeGenError::UnflattenableKeyword { .. } => {
                crate::diagnostics::UNFLATTENABLE_KEYWORD
            }
            ReverseCodeGenError::FlattenKeyOrder { .. } => crate::diagnostics::FLATTEN_KEY_ORDER,
            ReverseCodeGenError::InvalidDefinitionsPath { .. } => {
                crate::diagnostics::INVALID_DEFINITIONS_PATH
            }
            ReverseCodeGenError::DefinitionsPathOccupied { .. } => {
                crate::diagnostics::DEFINITIONS_PATH_OCCUPIED
            }
            ReverseCodeGenError::ResourceOutsideDefinitions { .. } => {
                crate::diagnostics::RESOURCE_OUTSIDE_DEFINITIONS
            }
            ReverseCodeGenError::InvalidMetaSchemaUri { .. } => {
                crate::diagnostics::INVALID_META_SCHEMA_URI
            }
            ReverseCodeGenError::DynamicAnchorClash { .. } => {
                crate::diagnostics::DYNAMIC_ANCHOR_CLASH
            }
            ReverseCodeGenError::RecursiveJsonSchema { .. } => {
                crate::diagnostics::RECURSIVE_JSON_SCHEMA
            }
            ReverseCodeGenError::RefToIgnoredId { .. } => crate::diagnostics::REF_TO_IGNORED_ID,
            ReverseCodeGenError::RefToInertAnchor { .. } => crate::diagnostics::REF_TO_INERT_ANCHOR,
            ReverseCodeGenError::InvalidWrittenType { code, .. } => {
                crate::diagnostics::find(code).unwrap_or(crate::diagnostics::INVALID_ATTRIBUTE)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_resource_id_display_names_both_types_and_ids() {
        let expected: String = "`b::Node` ($id \"./node.json\") resolves to the same URI as \
                                `a::Node` ($id \"node.json\")"
            .to_string();
        let actual: String = ReverseCodeGenError::DuplicateResourceId {
            first: "a::Node".to_string(),
            first_id: "node.json".to_string(),
            second: "b::Node".to_string(),
            second_id: "./node.json".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_anchor_display_names_both_declarations_and_the_anchor() {
        let expected: String = "`a::A` declares the anchor \"a\", which `#/definitions/H` already \
                                declares in the same schema resource"
            .to_string();
        let actual: String = ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/H".to_string(),
            second: "a::A".to_string(),
            anchor: "a".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_resource_id_display_names_the_type_and_reason() {
        let expected: String =
            "`a::Node` has $id \"a b\", which is not a URI reference: bad".to_string();
        let actual: String = ReverseCodeGenError::InvalidResourceId {
            schema_id: "a::Node".to_string(),
            id: "a b".to_string(),
            reason: "bad".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_schema_display_names_the_json_and_reason() {
        let expected: String = "[1] is not a JSON Schema object: bad".to_string();
        let actual: String = ReverseCodeGenError::InvalidSchema {
            json: "[1]".to_string(),
            reason: "bad".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unrepresentable_keyword_display_names_keyword_pointer_and_dialect() {
        let expected: String =
            "`unevaluatedProperties` at \"/allOf/0\" cannot be written exactly in draft-07"
                .to_string();
        let actual: String = ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft07,
            keyword: "unevaluatedProperties".to_string(),
            pointer: "/allOf/0".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn recursive_json_schema_display_names_the_type_and_a_next_step() {
        let expected: String = "`a::My<a::Node>` holds itself, and its `json_schema` cannot refer \
                                back to it; implement `json_schema_with` for it, and build \
                                `json_schema` from that with \
                                `SchemaGenerator::into_root_schema_for`"
            .to_string();
        let actual: String = ReverseCodeGenError::RecursiveJsonSchema {
            type_name: "a::My<a::Node>".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_ignored_id_display_names_the_ref_the_id_and_a_next_step() {
        let expected: String = "`$ref` \"h.json\" names the $id \"h.json\", which sits beside a \
                                `$ref`, where draft-07 ignores it; move the $id off the schema \
                                with the `$ref` (wrap the `$ref` in an `allOf`)"
            .to_string();
        let actual: String = ReverseCodeGenError::RefToIgnoredId {
            dialect: TargetDialect::Draft07,
            id: "h.json".to_string(),
            reference: "h.json".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_inert_anchor_display_names_the_ref_the_anchor_and_a_next_step() {
        let expected: String = "`$ref` \"#foo\" names the anchor \"foo\", which only `$anchor` \
                                declares, and draft-07 reads no anchor from `$anchor`; declare it \
                                with the target's identifier keyword (a fragment `$id`, or `id` on \
                                draft 4), or give the schema a `$schema` that defines `$anchor`"
            .to_string();
        let actual: String = ReverseCodeGenError::RefToInertAnchor {
            dialect: TargetDialect::Draft07,
            keyword: "$anchor".to_string(),
            anchor: "foo".to_string(),
            reference: "#foo".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_written_type_display_names_the_type_and_the_attribute_error() {
        let expected: String = "`shop::Order` has no schema of what serde writes: \
                                json_schema(with = \"Vec<u8\"): expected `,`"
            .to_string();
        let actual: String = ReverseCodeGenError::InvalidWrittenType {
            type_name: "shop::Order".to_string(),
            code: "JSRS05036",
            message: "json_schema(with = \"Vec<u8\"): expected `,`".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unflattenable_reference_display_names_the_keyword_and_reference() {
        let expected: String = "`$dynamicRef` \"#meta\" under #[serde(flatten)] may reject the \
                                parent's keys, and no copy of its target can be made to accept them"
            .to_string();
        let actual: String = ReverseCodeGenError::UnflattenableReference {
            keyword: "$dynamicRef".to_string(),
            reference: "#meta".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unflattenable_keyword_display_names_the_keyword_and_keys() {
        let expected: String = "`maxProperties` under #[serde(flatten)] sees the parent's keys \
                                [\"name\"], which serde never hands the flattened field, and \
                                cannot be written without them"
            .to_string();
        let actual: String = ReverseCodeGenError::UnflattenableKeyword {
            keyword: "maxProperties".to_string(),
            keys: vec!["name".to_string()],
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn flatten_key_order_display_names_the_parent_field_keys_and_a_next_step() {
        let expected: String = "`Outer.p.e` is a #[serde(flatten)] externally tagged enum, which \
                                takes the first of its variant keys serde finds, and another \
                                flattened field of `Outer` may read [\"k\"], so what serde \
                                accepts depends on the order of the object's keys, which a \
                                schema cannot see; rename the variant or field, or use an \
                                internally or adjacently tagged enum"
            .to_string();
        let actual: String = ReverseCodeGenError::FlattenKeyOrder {
            parent: "Outer".to_string(),
            field: "p.e".to_string(),
            keys: vec!["k".to_string()],
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_definitions_path_display_names_the_path_and_reason() {
        let expected: String = "definitions path \"\" is not usable: it is empty".to_string();
        let actual: String = ReverseCodeGenError::InvalidDefinitionsPath {
            path: String::new(),
            reason: "it is empty".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn definitions_path_occupied_display_names_the_path() {
        let expected: String = "definitions path \"/title\" already holds a value".to_string();
        let actual: String = ReverseCodeGenError::DefinitionsPathOccupied {
            path: "/title".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_outside_definitions_display_names_the_type_and_path() {
        let expected: String =
            "`a::Node` has an $id, so it cannot be placed under definitions path \"/x\""
                .to_string();
        let actual: String = ReverseCodeGenError::ResourceOutsideDefinitions {
            path: "/x".to_string(),
            schema_id: "a::Node".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_meta_schema_uri_display_names_the_uri_and_reason() {
        let expected: String = "meta schema \"x\" is not an absolute URI: no scheme".to_string();
        let actual: String = ReverseCodeGenError::InvalidMetaSchemaUri {
            uri: "x".to_string(),
            reason: "no scheme".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn dynamic_anchor_clash_display_names_the_anchor_and_the_capturing_reference() {
        let expected: String = "the $dynamicAnchor \"node\" at \"/$defs/Inlined\" must stay \
                                dynamic for the schema inlined there, but the reference at \
                                \"/$defs/E/properties/next\" would then resolve to it"
            .to_string();
        let actual: String = ReverseCodeGenError::DynamicAnchorClash {
            anchor: "node".to_string(),
            kept: "/$defs/Inlined".to_string(),
            other: "/$defs/E/properties/next".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }
}
