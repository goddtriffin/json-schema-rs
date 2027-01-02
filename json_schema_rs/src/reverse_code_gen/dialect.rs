//! Converting a schema built as 2020-12 into the target dialect.
//!
//! The generator builds every document as 2020-12. For any other target one pass walks the
//! document (an explicit stack, so depth cannot overflow) and rewrites each schema object in
//! place. Every rewrite is exact (`OpenAPI` 3.0's kept `integer`, before 3.0.4, is the one divergence: DESIGN.md,
//! *Conversions*): a construct the target cannot express is reported as a
//! [`ReverseCodeGenError::UnrepresentableKeyword`] and left as it was, never approximated.
//! An embedded resource whose `$schema` names another draft is read, and converted, in that
//! draft ([`Source`]). Subschemas are found through the source draft's keyword table and the
//! target's own (draft 4 to 2019-09 keep `additionalItems`, `dependencies` and `definitions`
//! there), so hand-written schemas that reach the generator are converted too. The result is
//! JSON: the typed model holds the 2020-12 form, and the converted document is kept beside it
//! (see `GeneratedSchema`).

use super::REFERENCE_KEYWORDS;
use super::error::ReverseCodeGenError;
use super::ref_tails::{is_kept, resource_id};
use super::resource_uri::depth_within;
use super::settings::TargetDialect;
use super::unknown_keywords::{RefPointers, data_schema_depth, is_opaque, tokens_of};
use super::upgrade::{inert_original, is_inert_keyword, is_model_schema_content};
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::draft3;
use crate::json_schema::registry::has_id_in_effect;
use crate::json_schema::{
    ContentMode, Dialect, ExclusiveBounds, IntegerSemantics, JsonSchema, RefSiblings, SpecVersion,
    SubschemaPosition, embedded_spec_version, normalize_raw_bounds,
};
use crate::number::{cmp_num, least_common_multiple};
use serde_json::{Map, Number, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// The keywords of an `OpenAPI` 3.0 Schema Object that this converter writes or keeps: draft-04's
/// subset plus `nullable`, `readOnly`, `writeOnly`, `example`, `deprecated`, `discriminator`,
/// `xml` and `externalDocs`. `OpenAPI` 3.0 forbids any other key but `x-` extensions.
const OPENAPI_30_KEYWORDS: &[&str] = &[
    "$ref",
    "additionalProperties",
    "allOf",
    "anyOf",
    "default",
    "deprecated",
    "description",
    "discriminator",
    "enum",
    "example",
    "exclusiveMaximum",
    "externalDocs",
    "exclusiveMinimum",
    "format",
    "items",
    "maxItems",
    "maxLength",
    "maxProperties",
    "maximum",
    "minItems",
    "minLength",
    "minProperties",
    "minimum",
    "multipleOf",
    "not",
    "nullable",
    "oneOf",
    "pattern",
    "properties",
    "readOnly",
    "required",
    "title",
    "type",
    "uniqueItems",
    "writeOnly",
    "xml",
];

/// Keywords that only annotate: a draft that does not define them ignores them without losing
/// any assertion, so drafts 4 to 7 keep them as unknown keywords.
pub(super) const ANNOTATIONS: &[&str] = &[
    "$comment",
    "contentEncoding",
    "contentMediaType",
    "deprecated",
    "examples",
    "readOnly",
    "writeOnly",
];

/// The content keywords among [`ANNOTATIONS`], which draft 7 asserts in this library
/// ([`ContentMode::Assertion`]).
const CONTENT: &[&str] = &["contentEncoding", "contentMediaType"];

/// The keywords beside a `$ref` that assert nothing (with the identifier), so a draft that
/// ignores them reads the same when they apply.
const ASSERT_NOTHING: &[&str] = &[
    "$comment",
    "$defs",
    "$schema",
    "default",
    "definitions",
    "deprecated",
    "description",
    "examples",
    "readOnly",
    "title",
    "writeOnly",
];

/// Whether `keyword` asserts nothing in any draft ([`ASSERT_NOTHING`]).
pub(super) fn asserts_nothing(keyword: &str) -> bool {
    ASSERT_NOTHING.contains(&keyword)
}

/// Whether `keyword`, set by a field or variant beside a `$ref` to a resource used once, may be
/// set on the resource written in place ([`super::written_in_place`]): it asserts nothing
/// ([`ASSERT_NOTHING`]) and is no `$schema` (which would change the resource's dialect) or
/// definitions container (whose refs would resolve against the resource).
pub(super) fn annotates_resource(keyword: &str) -> bool {
    asserts_nothing(keyword) && !matches!(keyword, "$schema" | "$defs" | "definitions")
}

/// Whether `target` defines `keyword`: it is in the target draft's keyword table, or in the
/// `OpenAPI` 3.0 Schema Object's.
pub(super) fn defines(target: TargetDialect, keyword: &str) -> bool {
    table_defines(target.spec_version(), keyword)
}

/// [`defines`] for the target whose keyword table is `version`'s (none: `OpenAPI` 3.0's).
pub(super) fn table_defines(version: Option<SpecVersion>, keyword: &str) -> bool {
    match version {
        Some(version) => Dialect::for_spec_version(version)
            .keyword(keyword)
            .is_some(),
        None => OPENAPI_30_KEYWORDS.contains(&keyword),
    }
}

/// The keyword the conversion writes `key`, of a schema converted from `source`, as in the
/// target whose keyword table is `version`'s (none: `OpenAPI` 3.0's): `const` is an `enum` on
/// draft 4 and `OpenAPI` 3.0, `examples` an `example` on `OpenAPI` 3.0, `dependentRequired`
/// (from a draft with `dependentSchemas`) part of `dependencies` on drafts 4 to 7, and
/// `prefixItems` an `items` on drafts 4 to 2019-09. Any other keyword keeps its name.
pub(super) fn written_as(key: &str, source: Dialect, version: Option<SpecVersion>) -> &str {
    match key {
        "prefixItems"
            if version.is_some_and(|version: SpecVersion| !table_defines(Some(version), key))
                && source.keyword(key).is_some() =>
        {
            "items"
        }
        "const" if matches!(version, None | Some(SpecVersion::Draft04)) => "enum",
        "examples" if version.is_none() => "example",
        "dependentRequired"
            if matches!(
                version,
                Some(SpecVersion::Draft04 | SpecVersion::Draft06 | SpecVersion::Draft07)
            ) && source.keyword("dependentSchemas").is_some() =>
        {
            "dependencies"
        }
        _ => key,
    }
}

/// Whether the document written for `target` reads `key`, a keyword that holds no subschemas,
/// as holding data in a schema of `source` inside an entered unknown keyword: the dialect the
/// registry reads that schema in (the source's when the target keeps it as written, else the
/// target's) defines it, under the name the conversion writes it as ([`written_as`]: `const`
/// is an `enum` on draft 4, data there). Any other key is unknown there, and the registry reads
/// its value by content, so a `{"$ref": ...}` in `examples` on draft 4 is a schema.
pub(super) fn entered_data(target: TargetDialect, source: Source, key: &str) -> bool {
    if source.as_written(target) {
        source.dialect.keyword(key).is_some()
    } else {
        defines(
            target,
            written_as(key, source.dialect, target.spec_version()),
        )
    }
}

/// Whether the document written for `target` reads `key`, a keyword that holds no subschemas,
/// as holding data in a schema of `source` outside every entered unknown keyword. A keyword
/// `source` defines is data where the registry reads it as data ([`entered_data`]): one the
/// target lacks (`examples` on draft 4) is an unknown keyword there, whose value a ref may enter.
/// A keyword `source` lacks is data where the target's keyword table `target_table` defines it.
pub(super) fn document_data(
    target: TargetDialect,
    target_table: Option<Dialect>,
    source: Source,
    key: &str,
) -> bool {
    if source.dialect.keyword(key).is_some() {
        entered_data(target, source, key)
    } else {
        target_table.is_some_and(|table: Dialect| table.keyword(key).is_some())
    }
}

/// Where `key` holds subschemas for either reader of a schema written in `source`: `source`
/// itself, and the target's keyword table `target_table`, which reads it under the name the
/// conversion writes it as ([`written_as`]). The target reads 2020-12's `prefixItems` as an
/// `items`, a schema or a list, whatever its shape, and it defines `additionalItems`, which
/// 2020-12 lacks. Where both hold subschemas at different positions, a value either one reads
/// as schemas is read as schemas: one schema or a list.
pub(super) fn subschema_position(
    key: &str,
    source: Dialect,
    target_table: Option<Dialect>,
) -> Option<SubschemaPosition> {
    let position = |table: Dialect, key: &str| -> Option<SubschemaPosition> {
        table.keyword(key).and_then(|keyword| keyword.subschemas)
    };
    let read: Option<SubschemaPosition> = position(source, key);
    let written: Option<SubschemaPosition> = target_table.and_then(|table: Dialect| {
        position(table, written_as(key, source, Some(table.spec_version)))
    });
    match (read, written) {
        (Some(read), Some(written))
            if read != written
                && read != SubschemaPosition::Map
                && written != SubschemaPosition::Map =>
        {
            Some(SubschemaPosition::SingleOrArray)
        }
        (Some(read), _) => Some(read),
        (None, written) => written,
    }
}

/// Whether `key`, holding subschemas at `position`, holds a list of them when its value is an
/// array: `items` does in every draft before 2020-12, which the target may be.
pub(super) fn holds_list(key: &str, position: SubschemaPosition) -> bool {
    matches!(
        position,
        SubschemaPosition::Array | SubschemaPosition::SingleOrArray
    ) || key == "items"
}

/// The dialect a schema's keywords are written in, before the conversion: the 2020-12 model, or
/// the draft that the `$schema` of an embedded resource names (for every draft the converter
/// writes, read the same way by [`super::ref_tails`]).
#[derive(Clone, Copy)]
pub(super) struct Source {
    pub(super) dialect: Dialect,
    /// Whether it is the model itself, not an embedded `$schema` (2020-12 included).
    model: bool,
}

impl Source {
    /// The model's source: 2020-12, the dialect the generator builds in.
    pub(super) fn model() -> Self {
        Source {
            dialect: Dialect::default(),
            model: true,
        }
    }

    /// The dialect that reads the identifiers of a value of this source inside a data keyword a
    /// ref enters: the conversion leaves data as written, so in the model it is the `target`'s.
    pub(super) fn in_data(self, target: TargetDialect) -> Dialect {
        target
            .spec_version()
            .filter(|_| self.model)
            .map_or(self.dialect, Dialect::for_spec_version)
    }

    /// The dialect that reads the identifiers of a value of this source, `in_data`
    /// ([`Source::in_data`]) or not.
    pub(super) fn identifiers(self, in_data: bool, target: TargetDialect) -> Dialect {
        if in_data {
            self.in_data(target)
        } else {
            self.dialect
        }
    }

    /// The source of `map`, a schema of `parent` below the document root, when its own
    /// `$schema` switches it, exactly where the parser and the registry do: the `$schema` names a
    /// draft and `map` opens an embedded resource ([`embedded_spec_version`]). Only a
    /// draft-4-to-2019-09 target switches (`OpenAPI` 3.0 reports the `$schema` instead). None
    /// when `map` is read in `parent`, as a `$schema` with no identifier (or a fragment-only
    /// one) is: 2019-09 keeps that `$schema`, and an older target keeps one naming its own draft
    /// and reports any other.
    pub(super) fn of(
        target: TargetDialect,
        map: &Map<String, Value>,
        parent: Dialect,
    ) -> Option<Self> {
        if !matches!(
            target,
            TargetDialect::Draft04
                | TargetDialect::Draft06
                | TargetDialect::Draft07
                | TargetDialect::Draft201909
        ) {
            return None;
        }
        let version: SpecVersion = embedded_spec_version(map, parent)?;
        Some(Source {
            dialect: Dialect::for_spec_version(version),
            model: false,
        })
    }

    /// The identifier keywords of a schema of this source that is no resource root: its own
    /// draft's id keyword (draft 4's `id`; a draft-4 `$id` names nothing, and is any other
    /// keyword draft 4 does not define).
    fn ids(self) -> &'static [&'static str] {
        if self.dialect.id_keyword() == "id" {
            &["id"]
        } else {
            &["$id"]
        }
    }

    /// How a document written for `target` spells the identifier of a schema of this source:
    /// in its own draft when it is kept as written, else in the target's. None for a target
    /// that spells it as the model does or has none (2019-09 and later, `OpenAPI`).
    fn written_id(self, target: TargetDialect) -> Option<&'static str> {
        if self.as_written(target) {
            Some(self.dialect.id_keyword())
        } else {
            match target {
                TargetDialect::Draft00
                | TargetDialect::Draft01
                | TargetDialect::Draft02
                | TargetDialect::Draft03
                | TargetDialect::Draft04
                | TargetDialect::Draft05 => Some("id"),
                TargetDialect::Draft06 | TargetDialect::Draft07 => Some("$id"),
                TargetDialect::Draft201909
                | TargetDialect::Draft202012
                | TargetDialect::OpenApi30
                | TargetDialect::OpenApi31 => None,
            }
        }
    }

    /// Whether it is the model itself, not an embedded `$schema`.
    pub(super) fn is_model(self) -> bool {
        self.model
    }

    /// Whether `target` reads a schema of this source as written, so it is kept: a 2019-09
    /// document reads an embedded resource by its own `$schema`, and any target reads its own
    /// draft. Every other source is converted from its draft to the target's.
    pub(super) fn as_written(self, target: TargetDialect) -> bool {
        match target {
            TargetDialect::Draft201909 => !self.model,
            TargetDialect::Draft00
            | TargetDialect::Draft01
            | TargetDialect::Draft02
            | TargetDialect::Draft03
            | TargetDialect::Draft04
            | TargetDialect::Draft05
            | TargetDialect::Draft06
            | TargetDialect::Draft07 => target.spec_version() == Some(self.dialect.spec_version),
            TargetDialect::Draft202012 | TargetDialect::OpenApi30 | TargetDialect::OpenApi31 => {
                false
            }
        }
    }
}

/// A schema the walk still has to convert.
struct Work<'a> {
    node: &'a mut Value,
    /// Index of the node's JSON Pointer in [`Converter::pointers`].
    at: usize,
    /// Whether the position accepts a boolean schema in every dialect
    /// (`additionalProperties`, `additionalItems`).
    boolean_ok: bool,
    /// Whether this node's own keywords were converted already (a branch split off a multi-type
    /// schema), so only its subschemas remain.
    converted: bool,
    /// Whether this is the document root, whose `$schema` the generator sets itself.
    root: bool,
    /// The dialect of the schema the node sits in: its own `$schema` may switch it.
    source: Source,
    /// Where the node lies: outside unknown keywords or inside an entered one, and there
    /// whether it is still to be classified.
    region: Region,
    /// The resource the node lies in ([`Converter::resources`]), read outside entered unknown
    /// keywords only.
    resource: usize,
}

/// Where a [`Work`] node lies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Region {
    /// Outside every entered unknown keyword.
    Document,
    /// A schema inside an entered unknown keyword, where the values of every unknown keyword
    /// are classified as the registry reads them (see [`super::unknown_keywords`]).
    Entered,
    /// A value inside an entered unknown keyword, not yet known to be a schema: it is one when
    /// its content says so ([`is_model_schema_content`]) or a ref names it, else its values are
    /// classified the same way.
    Unclassified,
}

impl Region {
    /// The place of a schema, inside an entered unknown keyword or not.
    fn of_schema(in_unknown: bool) -> Self {
        if in_unknown {
            Region::Entered
        } else {
            Region::Document
        }
    }
}

/// An unknown keyword the walk left, to enter once the document's refs are known, or a data
/// keyword, a value inside which a ref may name (see [`Converter::enter_unknown_keywords`]).
struct Deferred {
    /// The definition the keyword sits in, none for the document body.
    piece: Option<String>,
    /// The JSON Pointer of the keyword's value within its piece.
    inner: String,
    /// The JSON Pointer of the keyword's value in the document.
    absolute: String,
    /// The JSON Pointer of the schema that holds the keyword, in the document.
    location: String,
    keyword: String,
    /// The source dialect of the schema that holds the keyword.
    source: Source,
    /// The resource that schema lies in, as [`RefPointers`] numbers it.
    resource: usize,
}

/// The schema object [`Converter::convert_keywords`] converts: its entry in
/// [`Converter::pointers`], whether it is the document root, its source dialect, and the
/// source of the schema it sits in when its own `$schema` switched it (that schema reads its
/// identifier).
#[derive(Clone, Copy)]
struct Place {
    at: usize,
    root: bool,
    source: Source,
    enclosing: Option<Source>,
}

/// Converts schemas built as 2020-12 into `target`, collecting every keyword it cannot express.
pub(super) struct Converter<'a> {
    target: TargetDialect,
    /// The JSON Pointer of every schema reached, as its parent's index and its last token (the
    /// first entry holds the whole pointer of the schema the walk started at). A pointer is
    /// built only when an error names it, so the walk costs no string per level of nesting.
    pointers: Vec<(usize, String)>,
    errors: &'a mut Vec<ReverseCodeGenError>,
    /// The target's own keyword table, for the keywords 2020-12 lacks (`additionalItems`,
    /// `dependencies`, `definitions`); none for `OpenAPI` 3.0, whose Schema Object has none of
    /// them.
    target_table: Option<Dialect>,
    /// Whether the document root gets keywords beside it after the conversion (`$schema`,
    /// definitions), which a root `$ref` must not sit next to before 2019-09.
    root_siblings: bool,
    /// The definition the walk converts, none for the document body.
    piece: Option<String>,
    /// The unknown keywords of schemas the walk left, to enter once every ref is known.
    deferred: Vec<Deferred>,
    /// The data keywords the walk found whose value may hold a schema a ref names.
    data: Vec<Deferred>,
    /// The opaque keywords the walk found ([`is_opaque`]): the JSON Pointer, in the document, of
    /// the schema that holds each, and its name.
    opaque: Vec<(String, String)>,
    /// The document's id, if its root has one.
    document_id: Option<String>,
    /// The resources embedded in the document outside unknown keywords, numbered from 1 (0 is the
    /// document): the resource each lies in, its id, and the JSON Pointer of its root in the
    /// document.
    resources: Vec<(usize, String, String)>,
    /// The refs of the schemas walked outside unknown keywords, each with its resource.
    references: Vec<(String, usize)>,
    /// Those refs, the ones inside the unknown keywords entered, and the ones in the values refs
    /// name inside data keywords. None until [`Converter::enter_unknown_keywords`] has every one,
    /// so it is there while the walk is inside entered keywords.
    refs: Option<RefPointers>,
}

impl<'a> Converter<'a> {
    pub(super) fn new(target: TargetDialect, errors: &'a mut Vec<ReverseCodeGenError>) -> Self {
        Converter {
            target,
            pointers: Vec::new(),
            errors,
            target_table: target.spec_version().map(Dialect::for_spec_version),
            root_siblings: false,
            piece: None,
            deferred: Vec::new(),
            data: Vec::new(),
            opaque: Vec::new(),
            document_id: None,
            resources: Vec::new(),
            references: Vec::new(),
            refs: None,
        }
    }

    /// Marks that the document root gets keywords beside it after the conversion.
    pub(super) fn with_root_siblings(mut self, root_siblings: bool) -> Self {
        self.root_siblings = root_siblings;
        self
    }

    /// Converts one schema, the definition `piece` (none: the document body) located at `pointer`
    /// in the generated document, to the target dialect. `root` marks the document root. Its refs
    /// are already written as they read after the conversion (see [`super::ref_tails`]). The
    /// unknown keywords it holds wait for [`Converter::enter_unknown_keywords`].
    pub(super) fn convert(
        &mut self,
        mut value: Value,
        piece: Option<&str>,
        pointer: &str,
        root: bool,
    ) -> Value {
        self.piece = piece.map(str::to_string);
        self.convert_value(&mut value, pointer, root);
        value
    }

    /// [`Converter::convert`] in place.
    fn convert_value(&mut self, value: &mut Value, pointer: &str, root: bool) {
        let start: Work<'_> = Work {
            node: value,
            at: 0,
            boolean_ok: false,
            converted: false,
            root,
            source: Source::model(),
            region: Region::Document,
            resource: 0,
        };
        self.walk(start, pointer);
    }

    /// Converts the schemas in the unknown keywords [`Converter::convert`] left in `body` and
    /// `definitions` (the converted pieces) that a ref may reach (see [`super::unknown_keywords`]),
    /// as the registry reads them: every object with a keyword of the source dialect, and every
    /// value a ref names, is a schema.
    pub(super) fn enter_unknown_keywords(
        &mut self,
        body: &mut Value,
        definitions: &mut Map<String, Value>,
    ) {
        if self.deferred.is_empty() {
            return;
        }
        let deferred: Vec<Deferred> = std::mem::take(&mut self.deferred);
        let depth: usize = depth_within(std::iter::once(&*body).chain(definitions.values()));
        let mut refs: RefPointers = RefPointers::new(depth, self.document_id.as_deref());
        for (parent, id, location) in std::mem::take(&mut self.resources) {
            refs.add_resource(parent, &id, tokens_of(&location));
        }
        for (reference, resource) in std::mem::take(&mut self.references) {
            refs.add(&reference, resource);
        }
        for (location, keyword) in std::mem::take(&mut self.opaque) {
            refs.add_opaque(tokens_of(&location), keyword);
        }
        for keyword in &deferred {
            refs.add_keyword(tokens_of(&keyword.location), keyword.keyword.clone());
        }
        let mut data: Vec<Deferred> = std::mem::take(&mut self.data);
        for keyword in &data {
            refs.add_data_keyword(tokens_of(&keyword.location), keyword.keyword.clone());
        }
        // The refs inside an entered keyword, or in a value a ref names inside a data keyword, may
        // enter more: read each such value for its refs first, so each value a ref names is known
        // before any is converted. Data itself is never converted.
        loop {
            let (keyword, rest, schema): (&Deferred, String, bool) =
                if let Some(id) = refs.next_entered() {
                    (&deferred[id], String::new(), false)
                } else if let Some((id, rest)) =
                    refs.next_data_target(|id: usize, tokens: &[String]| {
                        let keyword: &Deferred = &data[id];
                        let value: Option<&Value> = match &keyword.piece {
                            None => Some(&*body),
                            Some(name) => definitions.get(name),
                        }
                        .and_then(|piece: &Value| piece.pointer(&keyword.inner));
                        value.map_or(tokens.len(), |value: &Value| {
                            data_schema_depth(&keyword.keyword, value, tokens, |object| {
                                has_id_in_effect(object, keyword.source.in_data(self.target))
                            })
                        })
                    })
                {
                    let mut below: String = String::new();
                    for token in &rest {
                        below.push('/');
                        below.push_str(&escape(token));
                    }
                    (&data[id], below, true)
                } else {
                    break;
                };
            let piece: Option<&Value> = match &keyword.piece {
                None => Some(&*body),
                Some(name) => definitions.get(name),
            };
            let found: Vec<Deferred> = piece
                .and_then(|piece: &Value| piece.pointer(&format!("{}{rest}", keyword.inner)))
                .map_or_else(Vec::new, |value: &Value| {
                    entered_refs(
                        value,
                        (keyword, &rest, schema),
                        (self.target, self.target_table),
                        &mut refs,
                    )
                });
            for keyword in &found {
                refs.add_data_keyword(tokens_of(&keyword.location), keyword.keyword.clone());
            }
            data.extend(found);
        }
        let entered: Vec<Deferred> = deferred
            .into_iter()
            .enumerate()
            .filter(|(id, _)| refs.is_entered(*id))
            .map(|(_, keyword): (usize, Deferred)| keyword)
            .collect();
        self.refs = Some(refs);
        for deferred in entered {
            let piece: Option<&mut Value> = match &deferred.piece {
                None => Some(&mut *body),
                Some(name) => definitions.get_mut(name),
            };
            let Some(value) =
                piece.and_then(|piece: &mut Value| piece.pointer_mut(&deferred.inner))
            else {
                continue;
            };
            let start: Work<'_> = Work {
                node: value,
                at: 0,
                boolean_ok: false,
                converted: false,
                root: false,
                source: deferred.source,
                region: Region::Unclassified,
                resource: deferred.resource,
            };
            self.walk(start, &deferred.absolute);
        }
    }

    /// Whether a ref names the value at the pointer entry `at` (see [`RefPointers::names`]).
    fn named(&self, at: usize) -> bool {
        self.refs
            .as_ref()
            .is_some_and(|refs: &RefPointers| refs.names(&tokens_of(&self.pointer(at))))
    }

    /// Converts `start`, located at `pointer` in the generated document, and everything below it.
    fn walk(&mut self, start: Work<'_>, pointer: &str) {
        self.pointers.clear();
        self.pointers.push((0, pointer.to_string()));
        let mut stack: Vec<Work<'_>> = vec![start];
        while let Some(work) = stack.pop() {
            let Work {
                node,
                at,
                boolean_ok,
                converted,
                root,
                source,
                region,
                resource,
            } = work;
            let in_unknown: bool = region != Region::Document;
            // Whether only a ref makes `node` a schema: none of its keywords is one of the source's,
            // so each value is read by content, as `super::upgrade` reads it.
            let mut only_named: bool = false;
            if region == Region::Unclassified {
                let by_content: bool = matches!(&*node, Value::Object(map)
                    if is_model_schema_content(self.target, map, source.dialect));
                only_named =
                    !by_content && (node.is_object() || node.is_boolean()) && self.named(at);
                if !by_content && !only_named {
                    self.push_classified(node, at, (source, resource), &mut stack);
                    continue;
                }
            }
            if let Value::Bool(value) = node {
                // Draft 4 and OpenAPI 3.0 have no boolean schemas, except where a keyword takes
                // a boolean in place of a schema.
                if !boolean_ok && self.no_boolean_schemas() {
                    *node = boolean_as_object(*value);
                }
                continue;
            }
            let Value::Object(map) = node else {
                continue;
            };
            // An embedded resource reads its keywords by its own `$schema`; its identifier is
            // still read by the schema it sits in.
            let (source, enclosing): (Source, Option<Source>) = match (!root && !converted)
                .then(|| Source::of(self.target, map, source.dialect))
                .flatten()
            {
                Some(own) => (own, Some(source)),
                None => (source, None),
            };
            let resource: usize = if self.refs.is_none() && !converted {
                self.record_resource(map, at, root, resource, (source, enclosing))
            } else {
                resource
            };
            let split: bool = !converted
                && self.convert_keywords(
                    map,
                    Place {
                        at,
                        root,
                        source,
                        enclosing,
                    },
                );
            if split {
                if let Some(Value::Array(branches)) = map.get_mut("anyOf") {
                    let any_of: usize = self.child(at, "anyOf");
                    for (index, branch) in branches.iter_mut().enumerate() {
                        stack.push(Work {
                            node: branch,
                            at: self.child(any_of, &index.to_string()),
                            boolean_ok: false,
                            converted: true,
                            root: false,
                            source,
                            region: Region::of_schema(in_unknown),
                            resource,
                        });
                    }
                }
            } else {
                let parent: Parent = Parent {
                    at,
                    target: self.target,
                    target_table: self.target_table,
                    source,
                    in_unknown,
                    only_named,
                    resource,
                };
                let mut left: Vec<(usize, bool)> = Vec::new();
                // The array `items` beside an `additionalItems` comes from the model's `prefixItems`,
                // which makes it the model's `items`.
                if !in_unknown
                    && map.contains_key("additionalItems")
                    && is_opaque("additionalItems", source.dialect)
                    && !map.get("items").is_some_and(Value::is_array)
                {
                    self.opaque
                        .push((self.pointer(at), "additionalItems".to_string()));
                }
                push_subschemas(map, parent, &mut self.pointers, &mut stack, &mut left);
                for (child, data) in left {
                    self.defer(at, child, (source, resource), data);
                }
            }
        }
    }

    /// Records, for [`Converter::enter_unknown_keywords`], the refs of the schema `map` at the
    /// pointer entry `at` (the document root when `root`), and the resource it starts, if any.
    /// It lies in `resource`, and is read as `sources` say: in its own source, and its identifier
    /// in the one around it when its `$schema` switched it. Returns the resource it is in.
    fn record_resource(
        &mut self,
        map: &Map<String, Value>,
        at: usize,
        root: bool,
        resource: usize,
        sources: (Source, Option<Source>),
    ) -> usize {
        let resource: usize = match resource_id(self.target, map, sources, false) {
            Some(id) if root => {
                self.document_id = Some(id.to_string());
                0
            }
            Some(id) => {
                let location: String = self.pointer(at);
                self.resources.push((resource, id.to_string(), location));
                self.resources.len()
            }
            None => resource,
        };
        self.references
            .extend(references(map).map(|reference: &str| (reference.to_string(), resource)));
        resource
    }

    /// Records the unknown keyword (or, when `data`, the data keyword) at the pointer entry
    /// `child`, of the schema at `at` that lies `within` a source and a resource, for
    /// [`Converter::enter_unknown_keywords`].
    fn defer(&mut self, at: usize, child: usize, within: (Source, usize), data: bool) {
        let (source, resource): (Source, usize) = within;
        let prefix: usize = self.pointers[0].1.len();
        let absolute: String = self.pointer(child);
        let keyword: String = tokens_of(&format!("/{}", self.pointers[child].1))
            .pop()
            .unwrap_or_default();
        let deferred: Deferred = Deferred {
            piece: self.piece.clone(),
            inner: absolute[prefix..].to_string(),
            location: self.pointer(at),
            absolute,
            keyword,
            source,
            resource,
        };
        if data {
            self.data.push(deferred);
        } else {
            self.deferred.push(deferred);
        }
    }

    /// Pushes the values of the container `node` (no schema, inside an entered unknown keyword,
    /// at the pointer entry `at`) to be classified, in the source and the resource `within`.
    fn push_classified<'v>(
        &mut self,
        node: &'v mut Value,
        at: usize,
        within: (Source, usize),
        stack: &mut Vec<Work<'v>>,
    ) {
        let (source, resource): (Source, usize) = within;
        let children: Vec<(String, &'v mut Value)> = match node {
            Value::Object(map) => map
                .iter_mut()
                .map(|(key, value)| (key.clone(), value))
                .collect(),
            Value::Array(items) => items
                .iter_mut()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value))
                .collect(),
            _ => return,
        };
        for (token, value) in children {
            if !matches!(value, Value::Object(_) | Value::Array(_) | Value::Bool(_)) {
                continue;
            }
            let child: usize = self.child(at, &token);
            stack.push(Work {
                node: value,
                at: child,
                boolean_ok: false,
                converted: false,
                root: false,
                source,
                region: Region::Unclassified,
                resource,
            });
        }
    }

    fn no_boolean_schemas(&self) -> bool {
        matches!(
            self.target,
            TargetDialect::Draft04 | TargetDialect::OpenApi30
        )
    }

    /// The pointer entry of the child of `parent` at `token` (unescaped).
    fn child(&mut self, parent: usize, token: &str) -> usize {
        self.pointers.push((parent, escape(token)));
        self.pointers.len() - 1
    }

    /// The JSON Pointer of the entry `at`.
    fn pointer(&self, at: usize) -> String {
        let mut tokens: Vec<&str> = Vec::new();
        let mut current: usize = at;
        while current != 0 {
            let (parent, token): &(usize, String) = &self.pointers[current];
            tokens.push(token);
            current = *parent;
        }
        let mut pointer: String = self.pointers[0].1.clone();
        for token in tokens.into_iter().rev() {
            pointer.push('/');
            pointer.push_str(token);
        }
        pointer
    }

    /// Writes back each keyword `map` (a schema of the model, or the root of a resource in one)
    /// holds inert under its inert key, as the unknown keyword it was. Beside a keyword of that
    /// name the model asserts (which the target lacks, so it is reported), the inert key stays,
    /// and the keyword is reported.
    fn restore_inert_keywords(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        // Empty, and so no allocation, for the schemas that hold none.
        let keys: Vec<String> = map
            .keys()
            .filter(|key: &&String| inert_original(self.target, key).is_some())
            .cloned()
            .collect();
        for key in keys {
            let Some(keyword) = inert_original(self.target, &key).map(str::to_string) else {
                continue;
            };
            if map.contains_key(&keyword) {
                self.report(&keyword, at);
            } else if let Some(value) = map.remove(&key) {
                // Unknown in the target, so not one it lacks: no report below.
                map.insert(keyword.clone(), value);
            }
            reported.insert(keyword);
        }
    }

    fn report(&mut self, keyword: &str, at: usize) {
        let pointer: String = self.pointer(at);
        self.errors
            .push(ReverseCodeGenError::UnrepresentableKeyword {
                dialect: self.target,
                keyword: keyword.to_string(),
                pointer,
            });
    }

    /// Renames the identifier keywords `ids` of one schema object to `spelled`, the keyword
    /// the document reads it by (none: as the model spells it). One that would collide with an
    /// identifier already there is reported and kept.
    fn rename_ids(
        &mut self,
        map: &mut Map<String, Value>,
        ids: &[&'static str],
        spelled: Option<&'static str>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        let Some(spelled) = spelled else {
            return;
        };
        for keyword in ids.iter().copied() {
            if keyword == spelled || reported.contains(keyword) {
                continue;
            }
            let Some(id) = map.remove(keyword) else {
                continue;
            };
            if map.contains_key(spelled) {
                map.insert(keyword.to_string(), id);
                self.report(keyword, at);
                reported.insert(keyword.to_string());
            } else {
                map.insert(spelled.to_string(), id);
            }
        }
    }

    /// Moves the `$ref` of `map` into its `allOf`, so the keywords beside it apply in a draft
    /// that ignores `$ref` siblings. A malformed `allOf` has no place for it: it is reported.
    fn wrap_ref(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        let Some(reference) = map.remove("$ref") else {
            return;
        };
        let mut wrapped: Map<String, Value> = Map::new();
        wrapped.insert("$ref".to_string(), reference);
        match map.get_mut("allOf") {
            Some(Value::Array(items)) => items.push(Value::Object(wrapped)),
            Some(_) => {
                map.insert(
                    "$ref".to_string(),
                    wrapped.remove("$ref").unwrap_or_default(),
                );
                self.report("allOf", at);
                reported.insert("allOf".to_string());
            }
            None => {
                map.insert(
                    "allOf".to_string(),
                    Value::Array(vec![Value::Object(wrapped)]),
                );
            }
        }
    }

    /// Whether the target defines `keyword`.
    fn target_defines(&self, keyword: &str) -> bool {
        defines(self.target, keyword)
    }

    /// Rewrites the keywords of one schema object, read in `place.source`, into the target.
    /// Returns whether it was split into an `anyOf` of single-type branches (`OpenAPI` 3.0).
    #[expect(
        clippy::too_many_lines,
        reason = "one block per construct, in the order the table in DESIGN.md lists them"
    )]
    fn convert_keywords(&mut self, map: &mut Map<String, Value>, place: Place) -> bool {
        let Place {
            at,
            root,
            source,
            enclosing,
        } = place;
        let target: TargetDialect = self.target;
        let mut reported: BTreeSet<String> = BTreeSet::new();
        let is_draft_4_to_7: bool = matches!(
            target,
            TargetDialect::Draft04 | TargetDialect::Draft06 | TargetDialect::Draft07
        );
        let is_openapi_30: bool = target == TargetDialect::OpenApi30;
        let ignores_ref_siblings: bool = is_draft_4_to_7 || is_openapi_30;
        let as_written: bool = source.as_written(target);
        let dialect: Dialect = source.dialect;
        let defines = |keyword: &str| -> bool { dialect.keyword(keyword).is_some() };
        // Whether `map` may hold inert keywords: a schema of the model, or the root of a resource
        // in one, whose identifier the model reads (a draft-4 `$id` beside it is held).
        let in_model: bool = enclosing.unwrap_or(source).model;

        // `$schema` below the root names the dialect of an embedded resource. 2019-09 reads
        // it, and any target reads its own draft; a resource converted from another draft
        // reads as the target's, so it drops its `$schema`. A `$schema` that opens no resource
        // is read in the enclosing dialect: 2019-09 keeps it, and an older target keeps one
        // naming its own draft and reports any other (drafts 6 and 7 forbid it in a subschema).
        if !root && let Some(value) = map.get("$schema") {
            let allowed: bool = enclosing.is_some()
                || match target {
                    TargetDialect::Draft201909 => true,
                    TargetDialect::Draft00
                    | TargetDialect::Draft01
                    | TargetDialect::Draft02
                    | TargetDialect::Draft03
                    | TargetDialect::Draft04
                    | TargetDialect::Draft05
                    | TargetDialect::Draft06
                    | TargetDialect::Draft07 => {
                        value.as_str().and_then(SpecVersion::from_schema_uri)
                            == target.spec_version()
                    }
                    TargetDialect::Draft202012
                    | TargetDialect::OpenApi30
                    | TargetDialect::OpenApi31 => false,
                };
            if enclosing.is_some() && !as_written {
                map.remove("$schema");
            } else if !allowed {
                self.report("$schema", at);
            }
            reported.insert("$schema".to_string());
        }

        // The identifier keywords, and how the document spells them: the schema an embedded
        // resource sits in reads its root's identifier, its own draft every other.
        let (ids, spelled): (Vec<&'static str>, Option<&'static str>) = match enclosing {
            Some(enclosing) => {
                let mut ids: Vec<&'static str> = vec!["$id"];
                if enclosing.dialect.id_keyword() != "$id" {
                    ids.push(enclosing.dialect.id_keyword());
                }
                (ids, enclosing.written_id(target))
            }
            None => (source.ids().to_vec(), source.written_id(target)),
        };
        // A keyword the source draft does not define, which it ignores, would assert in the
        // target. The model keeps its existing reading (`additionalItems` and `dependencies`
        // read as hand-written there), so only an embedded resource is checked. The content
        // keywords only annotate where the target does not assert them. It is taken before the
        // identifier renames below.
        let asserts_content: bool = self
            .target_table
            .is_some_and(|table: Dialect| table.content_mode == ContentMode::Assertion);
        let undefined: Vec<String> = if source.model || as_written {
            Vec::new()
        } else {
            map.keys()
                .filter(|key| {
                    let annotation: bool = ANNOTATIONS.contains(&key.as_str())
                        && !(asserts_content && CONTENT.contains(&key.as_str()));
                    !defines(key)
                        && self.target_defines(key)
                        && !annotation
                        && !ids.contains(&key.as_str())
                        // Draft 3 does not define it, but refs name schemas in it there too.
                        && key.as_str() != "definitions"
                        // 2020-12's array form is `prefixItems`, whose rename handles it.
                        && (key.as_str() != "additionalItems" || !defines("prefixItems"))
                })
                .cloned()
                .collect()
        };

        // The model and the target have draft 4's keywords, not draft 3's own forms. A form that
        // is not as a draft-3 schema is loaded was read in another draft, as an unknown keyword.
        if dialect.strict_draft3()
            && !as_written
            && !map
                .iter()
                .any(|(key, value)| draft3::is_form(key, value, dialect))
        {
            draft3::spell_as_draft4(map);
        }
        // Parsing makes draft 4's boolean bounds numbers. A schema read with serde still has them.
        if dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier && !as_written {
            normalize_raw_bounds(map);
        }

        // The identifier of an embedded resource is hidden by a `$ref` beside it before
        // 2019-09, so the refs inside would resolve against the enclosing resource. A source
        // that evaluates `$ref` siblings has its `$ref` wrapped below. One that ignores them,
        // like the target, has it wrapped only when nothing else beside it asserts (which
        // would start to); else it cannot be written.
        if enclosing.is_some()
            && ignores_ref_siblings
            && dialect.ref_siblings == RefSiblings::Ignored
            && map.contains_key("$ref")
        {
            if map.keys().all(|key: &String| {
                key == "$ref" || asserts_nothing(key) || ids.contains(&key.as_str())
            }) {
                self.wrap_ref(map, at, &mut reported);
            } else {
                self.report("$ref", at);
                reported.insert("$ref".to_string());
            }
        }

        if as_written {
            // The model holds draft 4's boolean bounds as numbers (the parser rewrites them).
            if dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier {
                convert_bound(map, "minimum", "exclusiveMinimum", Ordering::Greater);
                convert_bound(map, "maximum", "exclusiveMaximum", Ordering::Less);
            }
            self.rename_ids(map, &ids, spelled, at, &mut reported);
            if in_model {
                self.restore_inert_keywords(map, at, &mut reported);
            }
            return false;
        }

        // Draft 4's `integer` is lexical: it rejects `1.0`, which a numeric `integer` (drafts 6
        // and 7) accepts, and no keyword there tells the two apart.
        if dialect.integer_semantics == IntegerSemantics::Lexical
            && self
                .target_table
                .is_some_and(|table: Dialect| table.integer_semantics == IntegerSemantics::Numeric)
            && lexical_integer_only(map.get("type"))
        {
            self.report("type", at);
            reported.insert("type".to_string());
        }

        // Definitions live in `definitions` before 2019-09 (refs to them were rewritten before
        // the walk, see `super::ref_tails`).
        if is_draft_4_to_7
            && defines("$defs")
            && let Some(defs) = map.remove("$defs")
        {
            match (map.get_mut("definitions"), defs) {
                (None, defs) => {
                    map.insert("definitions".to_string(), defs);
                }
                (Some(Value::Object(existing)), Value::Object(defs))
                    if defs.keys().all(|key| !existing.contains_key(key)) =>
                {
                    existing.extend(defs);
                }
                (Some(_), defs) => {
                    map.insert("$defs".to_string(), defs);
                    self.report("$defs", at);
                    reported.insert("$defs".to_string());
                }
            }
        } else if is_openapi_30 && map.contains_key("$defs") {
            self.report("$defs", at);
            reported.insert("$defs".to_string());
        }

        // Drafts 4 to 7 and `OpenAPI` 3.0 want at least one `enum` member. An empty one matches
        // nothing: so does `{"not": {}}`. Before `const`, which then has no `enum` beside it.
        if (is_draft_4_to_7 || is_openapi_30)
            && defines("enum")
            && map.get("enum").is_some_and(is_empty_array)
        {
            self.convert_empty_enum(map, at, &mut reported);
        }

        // Before the `$ref` below joins the `allOf`, so a `const` written there keeps the index
        // `super::ref_tails` gives it.
        if written_as("const", dialect, target.spec_version()) == "enum" {
            self.convert_const(map, at, &mut reported);
        }

        // `$ref` siblings are ignored before 2019-09: the reference goes into an `allOf`. A
        // source that ignores them too keeps them as they are.
        if ignores_ref_siblings
            && dialect.ref_siblings == RefSiblings::Evaluated
            && (map.len() > 1 || (root && self.root_siblings))
        {
            self.wrap_ref(map, at, &mut reported);
        }

        // Before 2019-09 a plain-name anchor is the fragment of `$id` (`super::anchors`).
        if is_draft_4_to_7
            && defines("$anchor")
            && let Some(anchor) = map.remove("$anchor")
        {
            if let Some(id) = id_with_anchor(map.get("$id"), &anchor) {
                map.insert("$id".to_string(), Value::String(id));
            } else {
                map.insert("$anchor".to_string(), anchor);
                self.report("$anchor", at);
                reported.insert("$anchor".to_string());
            }
        }
        self.rename_ids(map, &ids, spelled, at, &mut reported);

        // 2020-12's `prefixItems` is the array form of `items` before it, and its `items`
        // is `additionalItems`. An `additionalItems` beside it (no keyword in 2020-12) has no
        // place left.
        if target != TargetDialect::Draft202012
            && target != TargetDialect::OpenApi31
            && defines("prefixItems")
            && let Some(prefix) = map.remove("prefixItems")
        {
            if is_openapi_30 || map.contains_key("additionalItems") {
                map.insert("prefixItems".to_string(), prefix);
                self.report("prefixItems", at);
                reported.insert("prefixItems".to_string());
            } else {
                let rest: Option<Value> = map.remove("items");
                map.insert("items".to_string(), prefix);
                if let Some(rest) = rest {
                    map.insert("additionalItems".to_string(), rest);
                }
            }
        }
        if is_openapi_30 && matches!(map.get("items"), Some(Value::Array(_))) {
            self.report("items", at);
            reported.insert("items".to_string());
        }

        if target == TargetDialect::Draft04 || is_openapi_30 {
            convert_bound(map, "minimum", "exclusiveMinimum", Ordering::Greater);
            convert_bound(map, "maximum", "exclusiveMaximum", Ordering::Less);
        }
        // `OpenAPI` 3.0 has no table, so it keeps `integer`, though lexical before 3.0.4: client
        // generators would emit floats for the rewrite (DESIGN.md, *Conversions*).
        if dialect.integer_semantics == IntegerSemantics::Numeric
            && self
                .target_table
                .is_some_and(|table: Dialect| table.integer_semantics == IntegerSemantics::Lexical)
        {
            self.convert_integer(map, at, &mut reported);
        }

        if written_as("dependentRequired", dialect, target.spec_version()) == "dependencies" {
            self.convert_dependent(map, at, &mut reported);
        }
        // A keyword the target's draft does not define, of a standalone read in that draft, is
        // an unknown keyword there, which the model holds inert (`super::upgrade`): it is
        // written back as written, once no conversion above can take it for the model's.
        if in_model {
            self.restore_inert_keywords(map, at, &mut reported);
        }

        if written_as("examples", dialect, target.spec_version()) == "example"
            && let Some(Value::Array(examples)) = map.get("examples")
        {
            if examples.len() == 1 && !map.contains_key("example") {
                if let Some(Value::Array(mut examples)) = map.remove("examples") {
                    let example: Value = examples.remove(0);
                    map.insert("example".to_string(), example);
                }
            } else {
                self.report("examples", at);
            }
            reported.insert("examples".to_string());
        }

        // Every other keyword the source defines must exist in the target, or only annotate
        // (and `OpenAPI` 3.0 has no unknown keywords at all). The content keywords of an
        // embedded resource whose draft asserts them (draft 7) are no annotation there, so a
        // target that ignores them would accept more; the model keeps its reading.
        let source_asserts_content: bool =
            !source.model && dialect.content_mode == ContentMode::Assertion;
        let missing: Vec<String> = map
            .keys()
            .filter(|key| {
                let annotation: bool = is_draft_4_to_7
                    && ANNOTATIONS.contains(&key.as_str())
                    && !(source_asserts_content && CONTENT.contains(&key.as_str()));
                // `OpenAPI` 3.0 forbids every key but its own and `x-` extensions; the drafts
                // ignore a keyword they do not define, so only the ones the source defines can
                // change a verdict.
                let known: bool = if is_openapi_30 {
                    !key.starts_with("x-")
                } else {
                    defines(key)
                };
                !reported.contains(key.as_str())
                    && known
                    && !self.target_defines(key)
                    && !annotation
            })
            .cloned()
            .collect();
        for keyword in missing {
            self.report(&keyword, at);
        }
        for keyword in undefined {
            if !reported.contains(&keyword) {
                self.report(&keyword, at);
            }
        }

        if is_openapi_30 {
            return self.convert_type(map, at);
        }
        false
    }

    /// `const` is a one-value `enum` in a dialect without it, so a ref to `const` names
    /// `enum/0` (see [`super::ref_tails`]). An `enum` already there keeps its members, which a
    /// ref may name, so the one-value `enum` goes last in the `allOf` instead (both must hold,
    /// as `const` and `enum` must); a malformed `allOf` leaves no place, so `const` is
    /// reported.
    fn convert_const(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        if !map.contains_key("const") {
            return;
        }
        let beside_enum: bool = const_joins_all_of(map);
        if beside_enum && map.get("allOf").is_some_and(|all_of| !all_of.is_array()) {
            self.report("const", at);
            reported.insert("const".to_string());
            return;
        }
        let Some(value) = map.remove("const") else {
            return;
        };
        let one: Value = Value::Array(vec![value]);
        if !beside_enum {
            map.insert("enum".to_string(), one);
            return;
        }
        let mut entry: Map<String, Value> = Map::new();
        entry.insert("enum".to_string(), one);
        if let Value::Array(items) = map
            .entry("allOf")
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            items.push(Value::Object(entry));
        }
    }

    /// An empty `enum`, which matches nothing, becomes `"not": {}`, or `{"not": {}}` last in
    /// the `allOf` beside a `not` already there; a malformed `allOf` leaves no place, so `enum`
    /// is reported.
    fn convert_empty_enum(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        if !map.contains_key("not") {
            map.remove("enum");
            map.insert("not".to_string(), Value::Object(Map::new()));
            return;
        }
        let mut nothing: Map<String, Value> = Map::new();
        nothing.insert("not".to_string(), Value::Object(Map::new()));
        if let Value::Array(items) = map
            .entry("allOf")
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            items.push(Value::Object(nothing));
            map.remove("enum");
        } else {
            self.report("enum", at);
            reported.insert("enum".to_string());
        }
    }

    /// Draft 4's `integer` is lexical: a number written with a fraction or exponent (`1.0`) is
    /// none, where the source's takes any number with a zero fraction. So the type is written
    /// `number` (dropped when `number` is a type too), and a `multipleOf` keeps it to whole
    /// numbers: `1`, or the least common multiple of `1` and the one already there (which only
    /// applies to numbers, like `integer`); a whole one with no exact least common multiple stays. One that has none (not a positive number) gets
    /// `{"multipleOf": 1}` in its `allOf`; a malformed `allOf` leaves no place, so `type` is
    /// reported.
    fn convert_integer(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        let is_integer = |ty: &Value| -> bool { ty.as_str() == Some("integer") };
        let with_number: bool = match map.get("type") {
            Some(Value::String(ty)) if ty == "integer" => false,
            Some(Value::Array(types)) if types.iter().any(is_integer) => {
                types.iter().any(|ty: &Value| ty.as_str() == Some("number"))
            }
            _ => return,
        };
        if with_number {
            if let Some(Value::Array(types)) = map.get_mut("type") {
                types.retain(|ty: &Value| !is_integer(ty));
            }
            return;
        }
        let one: Number = Number::from(1_u8);
        let multiple: Option<Number> = match map.get("multipleOf") {
            None => Some(one.clone()),
            Some(Value::Number(existing)) => least_common_multiple(&[existing, &one]),
            Some(_) => None,
        };
        let whole_already: bool = matches!(
            map.get("multipleOf"),
            Some(Value::Number(existing))
                if existing.is_u64() || existing.as_f64().is_some_and(|f: f64| f > 0.0 && f.is_finite() && f.fract() == 0.0)
        );
        if let Some(multiple) = multiple {
            map.insert("multipleOf".to_string(), Value::Number(multiple));
        } else if !whole_already {
            let mut whole: Map<String, Value> = Map::new();
            whole.insert("multipleOf".to_string(), Value::Number(one));
            let whole: Value = Value::Object(whole);
            match map.get_mut("allOf") {
                Some(Value::Array(items)) => items.push(whole),
                Some(_) => {
                    self.report("type", at);
                    reported.insert("type".to_string());
                    return;
                }
                None => {
                    map.insert("allOf".to_string(), Value::Array(vec![whole]));
                }
            }
        }
        match map.get_mut("type") {
            Some(Value::Array(types)) => {
                for ty in types.iter_mut().filter(|ty: &&mut Value| is_integer(ty)) {
                    *ty = Value::String("number".to_string());
                }
            }
            Some(ty) => *ty = Value::String("number".to_string()),
            None => {}
        }
    }

    /// `OpenAPI` 3.0 has no `null` type: `null` among the types becomes `nullable: true`, and
    /// several types become an `anyOf` of one single-type schema each. Returns whether the
    /// schema was split.
    fn convert_type(&mut self, map: &mut Map<String, Value>, at: usize) -> bool {
        let types: Vec<String> = match map.get("type") {
            Some(Value::Array(types)) => types
                .iter()
                .filter_map(|ty| ty.as_str().map(str::to_string))
                .collect(),
            Some(Value::String(ty)) => vec![ty.clone()],
            _ => return false,
        };
        let nullable: bool = types.iter().any(|ty| ty == "null");
        let others: Vec<&String> = types.iter().filter(|ty| *ty != "null").collect();
        match others.as_slice() {
            [] if nullable && matches!(map.get("enum"), None | Some(Value::Array(_))) => {
                // The `OpenAPI` 3.0.3 idiom: `null` is the only member of the `enum`. An `enum`
                // already there keeps its members, which a ref may name; one with a member
                // other than `null` gets the idiom last in the `allOf` (both must hold, as
                // `type` and `enum` must). A malformed `allOf` leaves no place, so `type` is
                // reported.
                let null_only: Value = Value::Array(vec![Value::Null]);
                let only_null: bool = match map.get("enum") {
                    Some(Value::Array(members)) => members.iter().all(Value::is_null),
                    _ => true,
                };
                if !only_null {
                    let mut idiom: Map<String, Value> = Map::new();
                    idiom.insert("nullable".to_string(), Value::Bool(true));
                    idiom.insert("enum".to_string(), null_only.clone());
                    if let Value::Array(items) = map
                        .entry("allOf")
                        .or_insert_with(|| Value::Array(Vec::new()))
                    {
                        items.push(Value::Object(idiom));
                    } else {
                        self.report("type", at);
                        return false;
                    }
                }
                map.remove("type");
                map.insert("nullable".to_string(), Value::Bool(true));
                map.entry("enum").or_insert(null_only);
                false
            }
            [] => {
                self.report("type", at);
                false
            }
            [single] => {
                map.insert("type".to_string(), Value::String((*single).clone()));
                if nullable {
                    map.insert("nullable".to_string(), Value::Bool(true));
                }
                false
            }
            several => {
                debug_assert!(
                    splits_types(map),
                    "`super::ref_tails` maps refs into the split"
                );
                let branches: Vec<Value> = several
                    .iter()
                    .map(|ty| {
                        let mut branch: Map<String, Value> = map.clone();
                        branch.insert("type".to_string(), Value::String((*ty).clone()));
                        if nullable {
                            branch.insert("nullable".to_string(), Value::Bool(true));
                        }
                        Value::Object(branch)
                    })
                    .collect();
                map.clear();
                map.insert("anyOf".to_string(), Value::Array(branches));
                true
            }
        }
    }
}

/// Whether `value` is an empty array (an `enum` with no member).
fn is_empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

/// Whether `OpenAPI` 3.0 splits `map` into an `anyOf` of one branch per type (see
/// [`Converter::convert_type`]): its `type` array names two or more types besides `null`.
/// Each branch is a copy of the other keywords, so a ref into `map` names branch 0 (see
/// [`super::ref_tails`]).
pub(super) fn splits_types(map: &Map<String, Value>) -> bool {
    let Some(Value::Array(types)) = map.get("type") else {
        return false;
    };
    types
        .iter()
        .filter(|ty: &&Value| ty.as_str().is_some_and(|ty: &str| ty != "null"))
        .nth(1)
        .is_some()
}

/// Whether a `const` in `map` goes into its `allOf` on draft 4 and `OpenAPI` 3.0: beside an
/// `enum` that keeps its members. An empty `enum` becomes `{"not": {}}` first (see
/// [`Converter::convert_empty_enum`]), so `const` there is the `enum`.
pub(super) fn const_joins_all_of(map: &Map<String, Value>) -> bool {
    map.get("enum")
        .is_some_and(|members: &Value| !is_empty_array(members))
}

/// Draft 4's `exclusiveMinimum` / `exclusiveMaximum` is a boolean that makes `minimum` /
/// `maximum` exclusive. A numeric exclusive bound `e` and an inclusive bound `b` together keep
/// the tighter: `b` alone when it is `tighter` than `e` (strictly), else `e` exclusive.
fn convert_bound(
    map: &mut Map<String, Value>,
    inclusive: &str,
    exclusive: &str,
    tighter: Ordering,
) {
    let Some(Value::Number(bound)) = map.get(exclusive) else {
        return;
    };
    let bound: Number = bound.clone();
    map.remove(exclusive);
    if let Some(Value::Number(existing)) = map.get(inclusive)
        && cmp_num(existing, &bound) == tighter
    {
        return;
    }
    map.insert(inclusive.to_string(), Value::Number(bound));
    map.insert(exclusive.to_string(), Value::Bool(true));
}

/// Whether `uri`, a `$schema`, names a draft whose exclusive bounds are draft 4's booleans.
fn names_boolean_bounds(uri: &str) -> bool {
    SpecVersion::from_schema_uri(uri).is_some_and(|version: SpecVersion| {
        Dialect::for_spec_version(version).exclusive_bounds == ExclusiveBounds::BooleanModifier
    })
}

/// Whether a schema below the root of `document`, or a value in its raw keywords, has a
/// `$schema` naming a draft with boolean exclusive bounds: only then can it embed a resource
/// whose bounds [`write_boolean_bounds`] has to write back. Iterative.
pub(super) fn may_embed_boolean_bounds(document: &JsonSchema) -> bool {
    let mut schemas: Vec<&JsonSchema> = Vec::new();
    let mut raw: Vec<&Value> = Vec::new();
    let (children, extensions) = document.subschemas();
    schemas.extend(children);
    raw.extend(extensions.values());
    while let Some(schema) = schemas.pop() {
        if schema.schema.as_deref().is_some_and(names_boolean_bounds) {
            return true;
        }
        let (children, extensions) = schema.subschemas();
        schemas.extend(children);
        raw.extend(extensions.values());
    }
    while let Some(value) = raw.pop() {
        match value {
            Value::Object(map) => {
                if map
                    .get("$schema")
                    .and_then(Value::as_str)
                    .is_some_and(names_boolean_bounds)
                {
                    return true;
                }
                raw.extend(map.values());
            }
            Value::Array(items) => raw.extend(items),
            _ => {}
        }
    }
    false
}

/// Writes the numeric exclusive bounds of every embedded resource of draft 4 in `schema` back
/// as draft 4's booleans beside `minimum` / `maximum`, for a target that reads the model as
/// written (2020-12, `OpenAPI` 3.1). The parser rewrote them into the numeric shape the model
/// holds; left so, they would sit under a draft-4 `$schema` that reads them as invalid. The
/// walk switches dialects where the parser does ([`embedded_spec_version`]) and follows each
/// dialect's keyword table, so it reaches exactly the schemas the parser normalised. `root`
/// marks the document root, whose `$schema` names the document's dialect. Iterative.
pub(super) fn write_boolean_bounds(schema: &mut Value, root: bool) {
    let mut stack: Vec<(&mut Value, Dialect, bool)> = vec![(schema, Dialect::default(), root)];
    while let Some((node, parent, root)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if root {
            parent
        } else {
            embedded_spec_version(map, parent).map_or(parent, Dialect::for_spec_version)
        };
        if dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier {
            convert_bound(map, "minimum", "exclusiveMinimum", Ordering::Greater);
            convert_bound(map, "maximum", "exclusiveMaximum", Ordering::Less);
        }
        for (key, child) in map.iter_mut() {
            let Some(position) = dialect.keyword(key).and_then(|keyword| keyword.subschemas) else {
                continue;
            };
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => stack.extend(items.iter_mut().map(|item| (item, dialect, false))),
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.values_mut().map(|entry| (entry, dialect, false)));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, dialect, false));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
}

impl Converter<'_> {
    /// `dependentRequired` and `dependentSchemas` are `dependencies` before 2019-09. A property
    /// that both name (or that `dependencies` already names) needs both: its entries become one
    /// `allOf` of schemas. A keyword that is not an object has no entries to move: it is
    /// reported and the schema is left as it was.
    fn convert_dependent(
        &mut self,
        map: &mut Map<String, Value>,
        at: usize,
        reported: &mut BTreeSet<String>,
    ) {
        if !map.contains_key("dependentRequired") && !map.contains_key("dependentSchemas") {
            return;
        }
        let mut malformed: bool = false;
        for keyword in ["dependentRequired", "dependentSchemas", "dependencies"] {
            if matches!(map.get(keyword), Some(value) if !value.is_object()) {
                self.report(keyword, at);
                reported.insert(keyword.to_string());
                malformed = true;
            }
        }
        if malformed {
            return;
        }
        let required: Option<Value> = map.remove("dependentRequired");
        let schemas: Option<Value> = map.remove("dependentSchemas");
        let mut dependencies: Map<String, Value> = match map.remove("dependencies") {
            Some(Value::Object(existing)) => existing,
            _ => Map::new(),
        };
        let mut parts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for entries in [required, schemas].into_iter().flatten() {
            if let Value::Object(entries) = entries {
                for (property, entry) in entries {
                    parts.entry(property).or_default().push(entry);
                }
            }
        }
        for (property, mut entries) in parts {
            if let Some(existing) = dependencies.remove(&property) {
                entries.insert(0, existing);
            }
            let merged: Value = if entries.len() == 1 {
                entries.remove(0)
            } else {
                let all_of: Vec<Value> = entries.into_iter().map(as_schema).collect();
                let mut merged: Map<String, Value> = Map::new();
                merged.insert("allOf".to_string(), Value::Array(all_of));
                Value::Object(merged)
            };
            dependencies.insert(property, merged);
        }
        map.insert("dependencies".to_string(), Value::Object(dependencies));
    }
}

/// A `dependencies` entry as a schema: a list of property names is `{"required": [...]}`.
fn as_schema(entry: Value) -> Value {
    if let Value::Array(_) = entry {
        let mut schema: Map<String, Value> = Map::new();
        schema.insert("required".to_string(), entry);
        Value::Object(schema)
    } else {
        entry
    }
}

/// The schema whose subschemas [`push_subschemas`] pushes: its own entry in `pointers`, the
/// target's keyword table, and its source dialect ([`Work::source`]).
#[derive(Clone, Copy)]
struct Parent {
    at: usize,
    target: TargetDialect,
    target_table: Option<Dialect>,
    source: Source,
    /// Whether the schema lies inside an entered unknown keyword ([`Region::Entered`]).
    in_unknown: bool,
    /// Whether it is a schema there only because a ref names it: its keywords are all unknown.
    only_named: bool,
    resource: usize,
}

/// The schema object that stands for the boolean schema `value` where there are none: `{}`, or
/// `{"not": {}}`.
fn boolean_as_object(value: bool) -> Value {
    let mut map: Map<String, Value> = Map::new();
    if !value {
        map.insert("not".to_string(), Value::Object(Map::new()));
    }
    Value::Object(map)
}

/// Pushes the schemas `map`'s keywords hold, per the source's keyword table, then the target's
/// (the conversion writes `additionalItems`, which 2020-12 lacks). Each pushed schema gets an
/// entry of its own in `pointers`, below `parent`'s. The value of a keyword the document reads
/// as unknown ([`document_data`]) goes to `left` (an object, an array, or a boolean a ref may
/// name: nothing else is a schema), and so does that of a data keyword a ref may name a schema
/// inside ([`is_kept`]), marked `true`. Inside an entered unknown keyword, where every ref is known,
/// the value of every keyword the registry reads as unknown there ([`entered_data`]) is pushed to
/// be classified instead.
fn push_subschemas<'a>(
    map: &'a mut Map<String, Value>,
    parent: Parent,
    pointers: &mut Vec<(usize, String)>,
    stack: &mut Vec<Work<'a>>,
    left: &mut Vec<(usize, bool)>,
) {
    let Parent {
        at,
        target,
        target_table,
        source,
        in_unknown,
        only_named,
        resource,
    } = parent;
    let mut child = |parent: usize, token: &str| -> usize {
        pointers.push((parent, escape(token)));
        pointers.len() - 1
    };
    for (key, value) in map.iter_mut() {
        // What is left of a model keyword a target that holds inert keywords lacks is the
        // unknown keyword written back from its inert key (`super::upgrade`): the model's own
        // was converted (`prefixItems` became `items`), or reported.
        let unknown: bool = only_named || (source.model && is_inert_keyword(target, key));
        let Some(position) = (!unknown)
            .then(|| subschema_position(key, source.dialect, target_table))
            .flatten()
        else {
            let defined: bool = !unknown
                && if in_unknown {
                    entered_data(target, source, key)
                } else {
                    document_data(target, target_table, source, key)
                };
            if !defined && matches!(value, Value::Object(_) | Value::Array(_) | Value::Bool(_)) {
                let here: usize = child(at, key);
                if in_unknown {
                    stack.push(Work {
                        node: value,
                        at: here,
                        boolean_ok: false,
                        converted: false,
                        root: false,
                        source,
                        region: Region::Unclassified,
                        resource,
                    });
                } else {
                    left.push((here, false));
                }
            } else if defined && !in_unknown && is_kept(true, value) {
                left.push((child(at, key), true));
            }
            continue;
        };
        let boolean_ok: bool = key == "additionalProperties" || key == "additionalItems";
        let single: bool = matches!(
            position,
            SubschemaPosition::Single | SubschemaPosition::SingleOrArray
        );
        let is_list: bool = holds_list(key, position) && value.is_array();
        let is_map: bool = position == SubschemaPosition::Map && value.is_object();
        if is_list {
            if let Value::Array(items) = value {
                let here: usize = child(at, key);
                for (index, item) in items.iter_mut().enumerate() {
                    stack.push(Work {
                        node: item,
                        at: child(here, &index.to_string()),
                        boolean_ok: false,
                        converted: false,
                        root: false,
                        source,
                        region: Region::of_schema(in_unknown),
                        resource,
                    });
                }
            }
        } else if is_map {
            if let Value::Object(entries) = value {
                let here: usize = child(at, key);
                for (name, entry) in entries.iter_mut() {
                    if matches!(entry, Value::Object(_) | Value::Bool(_)) {
                        stack.push(Work {
                            node: entry,
                            at: child(here, name),
                            boolean_ok: false,
                            converted: false,
                            root: false,
                            source,
                            region: Region::of_schema(in_unknown),
                            resource,
                        });
                    }
                }
            }
        } else if single && matches!(value, Value::Object(_) | Value::Bool(_)) {
            stack.push(Work {
                node: value,
                at: child(at, key),
                boolean_ok,
                converted: false,
                root: false,
                source,
                region: Region::of_schema(in_unknown),
                resource,
            });
        }
    }
}

/// Whether the `type` value `ty` holds `integer` and not `number`, so that a lexical `integer`
/// rejects a number such as `1.0` that a numeric one accepts.
fn lexical_integer_only(ty: Option<&Value>) -> bool {
    let named = |ty: &Value, name: &str| -> bool { ty.as_str() == Some(name) };
    match ty {
        Some(Value::String(ty)) => ty == "integer",
        Some(Value::Array(types)) => {
            types.iter().any(|ty: &Value| named(ty, "integer"))
                && !types.iter().any(|ty: &Value| named(ty, "number"))
        }
        _ => false,
    }
}

/// The refs ([`REFERENCE_KEYWORDS`]) of the schema `map`.
fn references(map: &Map<String, Value>) -> impl Iterator<Item = &str> {
    REFERENCE_KEYWORDS
        .into_iter()
        .filter_map(|keyword: &str| map.get(keyword)?.as_str())
}

/// The keyword the conversion writes the keyword `key` of the schema `map`, written in `source`, as,
/// where it only renames it (the model's `prefixItems`, `items`, `$defs` and inert keywords).
fn document_key<'k>(
    target: TargetDialect,
    map: &Map<String, Value>,
    source: Source,
    key: &'k str,
) -> &'k str {
    if source.as_written(target) {
        return key;
    }
    let version: Option<SpecVersion> = target.spec_version();
    let moves = |keyword: &str| -> bool {
        source.dialect.keyword(keyword).is_some() && !table_defines(version, keyword)
    };
    match key {
        "$defs" if moves("$defs") => "definitions",
        "items" if moves("prefixItems") && map.contains_key("prefixItems") => "additionalItems",
        _ => inert_original(target, key)
            .filter(|_: &&str| source.model)
            .unwrap_or_else(|| written_as(key, source.dialect, version)),
    }
}

/// A value [`entered_refs`] reads.
struct Entered<'v> {
    value: &'v Value,
    /// Its JSON Pointer below the deferred keyword's value.
    inner: String,
    /// The same as the document writes it, which is how refs name it.
    written: String,
    source: Source,
    /// The resource it lies in.
    resource: usize,
    /// Whether it is a schema position (else to classify by its content).
    schema: bool,
}

impl<'v> Entered<'v> {
    /// The value `child` at `token`, which the document writes as `written`.
    fn child(&self, child: &'v Value, token: &str, written: &str, schema: bool) -> Self {
        Entered {
            value: child,
            inner: format!("{}/{}", self.inner, escape(token)),
            written: format!("{}/{}", self.written, escape(written)),
            source: self.source,
            resource: self.resource,
            schema,
        }
    }

    /// The entries of an object, or the items of an array.
    fn children(&self, schema: bool) -> Vec<Self> {
        match self.value {
            Value::Object(map) => map
                .iter()
                .map(|(key, child)| self.child(child, key, key, schema))
                .collect(),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let index: String = index.to_string();
                    self.child(item, &index, &index, schema)
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Adds to `refs` the refs and the resources of the schemas in `value`, found as
/// [`Converter::walk`] finds them there (for the target and its keyword table, `target`), and
/// returns the data keywords there whose value may hold a schema a ref names. `at` is where `value`
/// lies: a deferred keyword, the JSON Pointer below its value, and whether `value` is a schema a
/// ref names inside a data keyword, where the conversion renames nothing, or to classify (the value
/// of an entered unknown keyword).
/// A value to classify is read as a schema by its content alone: one that only a ref names is read
/// as a container, which reaches every ref its reading as a schema would (its keywords are all
/// unknown, or `$ref` would make it content), and the refs are known only once every one is read.
fn entered_refs(
    value: &Value,
    at: (&Deferred, &str, bool),
    target: (TargetDialect, Option<Dialect>),
    refs: &mut RefPointers,
) -> Vec<Deferred> {
    let (target, target_table): (TargetDialect, Option<Dialect>) = target;
    let (keyword, rest, in_data): (&Deferred, &str, bool) = at;
    let mut data: Vec<Deferred> = Vec::new();
    let mut stack: Vec<Entered<'_>> = vec![Entered {
        value,
        inner: rest.to_string(),
        written: rest.to_string(),
        source: keyword.source,
        resource: keyword.resource,
        schema: in_data,
    }];
    while let Some(mut here) = stack.pop() {
        let map: &Map<String, Value> = match here.value {
            Value::Object(map)
                if here.schema || is_model_schema_content(target, map, here.source.dialect) =>
            {
                map
            }
            _ if !here.schema => {
                stack.extend(here.children(false));
                continue;
            }
            _ => continue,
        };
        let enclosing: Source = here.source;
        let parent: Dialect = enclosing.identifiers(in_data, target);
        let own: Option<Source> = Source::of(target, map, parent);
        let source: Source = own.unwrap_or(enclosing);
        here.source = source;
        let sources: (Source, Option<Source>) = (source, own.map(|_| enclosing));
        if let Some(id) = resource_id(target, map, sources, in_data) {
            let location: Vec<String> = tokens_of(&format!("{}{}", keyword.absolute, here.written));
            here.resource = refs.add_resource(here.resource, id, location);
        }
        for reference in references(map) {
            refs.add(reference, here.resource);
        }
        for (key, value) in map {
            let written: &str = if in_data {
                key
            } else {
                document_key(target, map, source, key)
            };
            let child: Entered<'_> = here.child(value, key, written, true);
            let Some(position) = subschema_position(key, source.dialect, target_table) else {
                if !entered_data(target, source, key) {
                    stack.push(Entered {
                        schema: false,
                        ..child
                    });
                } else if is_kept(true, value) {
                    data.push(Deferred {
                        piece: keyword.piece.clone(),
                        inner: format!("{}{}", keyword.inner, child.inner),
                        absolute: format!("{}{}", keyword.absolute, child.written),
                        location: format!("{}{}", keyword.absolute, here.written),
                        keyword: written.to_string(),
                        source,
                        resource: here.resource,
                    });
                }
                continue;
            };
            match value {
                Value::Array(_) if holds_list(key, position) => stack.extend(child.children(true)),
                Value::Object(_) if position == SubschemaPosition::Map => {
                    stack.extend(child.children(true));
                }
                Value::Object(_)
                    if matches!(
                        position,
                        SubschemaPosition::Single | SubschemaPosition::SingleOrArray
                    ) =>
                {
                    stack.push(child);
                }
                _ => {}
            }
        }
    }
    data
}

/// The `$id` that declares the plain-name anchor `anchor` before 2019-09, written beside the
/// `$id` `id`: `#a` alone, `https://x/y#a` with a `$id` without a fragment (or an empty one), and
/// `id` itself when its fragment already names the anchor. The name is percent-encoded where a
/// URI fragment needs it (`ä` is `#%C3%A4`), which the registry decodes back. None when there is
/// no such `$id`: `anchor` is no name (not a string, empty, or a JSON Pointer such as `/a`), or
/// `id` is not a string or has a fragment that names something else.
fn id_with_anchor(id: Option<&Value>, anchor: &Value) -> Option<String> {
    let name: &str = anchor
        .as_str()
        .filter(|name| !name.is_empty() && !name.starts_with('/'))?;
    let resource: &str = match id {
        None => "",
        Some(Value::String(id)) => match id.split_once('#') {
            None => id,
            Some((resource, "")) => resource,
            Some((_, fragment)) => {
                return (fragment_to_pointer(fragment).as_deref() == Some(name))
                    .then(|| id.clone());
            }
        },
        Some(_) => return None,
    };
    Some(format!("{resource}#{}", pointer_to_fragment(name)))
}

/// A JSON Pointer reference token (RFC 6901 §3).
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `input` converted to `target` (its refs first, as the generator does), or the keywords
    /// it could not express.
    fn converted(target: TargetDialect, input: Value) -> Result<Value, Vec<ReverseCodeGenError>> {
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        let mut value: Value = input;
        super::super::ref_tails::convert_ref_tails(
            target,
            target.default_definitions_path(),
            &mut value,
            &mut [],
        );
        let mut converter: Converter<'_> = Converter::new(target, &mut errors);
        converter.convert_value(&mut value, "", false);
        converter.enter_unknown_keywords(&mut value, &mut Map::new());
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(errors)
        }
    }

    fn unrepresentable(
        dialect: TargetDialect,
        keyword: &str,
        pointer: &str,
    ) -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect,
            keyword: keyword.to_string(),
            pointer: pointer.to_string(),
        }
    }

    #[test]
    fn defs_become_definitions_with_their_refs_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {"$ref": "#/definitions/A"}},
            "definitions": {"A": {"type": "string"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "properties": {"a": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {"type": "string"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_refs_keep_their_percent_encoding_and_read_an_encoded_container_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {
                "a": {"$ref": "#/definitions/A%20B"},
                "b": {"$ref": "#/definitions/A%20B/properties/x%20y"},
                "c": {"$ref": "#/definitions/A%20B"}
            },
            "definitions": {"A B": {"properties": {"x y": {"type": "string"}}}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "properties": {
                    "a": {"$ref": "#/$defs/A%20B"},
                    "b": {"$ref": "#/$defs/A%20B/properties/x%20y"},
                    "c": {"$ref": "#/%24defs/A B"}
                },
                "$defs": {"A B": {"properties": {"x y": {"type": "string"}}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {"$ref": "#/$defs/A"}},
            "$defs": {"A": {"type": "string"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "properties": {"a": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {"type": "string"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_colliding_with_definitions_are_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::Draft07, "$defs", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"A": true}, "definitions": {"A": false}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_move_beside_an_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"$ref": "#/definitions/A"}],
            "deprecated": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$ref": "#/$defs/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_join_an_existing_all_of() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"minimum": 1}, {"$ref": "#/definitions/A"}],
            "title": "T"
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$ref": "#/$defs/A", "allOf": [{"minimum": 1}], "title": "T"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_lone_ref_stays_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"$ref": "#/definitions/A"}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"$ref": "#/$defs/A"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"$ref": "#/$defs/A", "deprecated": true}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"$ref": "#/$defs/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_siblings_are_wrapped_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"$ref": "#/components/schemas/A"}],
            "deprecated": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"$ref": "#/components/schemas/A", "deprecated": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_is_id_in_draft_04_and_dollar_id_in_draft_06() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"id": "http://x/a.json"})),
            Ok(json!({"$id": "http://x/a.json"})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft04, json!({"$id": "http://x/a.json"})),
            converted(TargetDialect::Draft06, json!({"$id": "http://x/a.json"})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::OpenApi30, "$id", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"$id": "http://x/a.json"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_and_items_become_items_and_additional_items_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}, {"type": "integer"}],
            "additionalItems": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "prefixItems": [{"type": "string"}, {"type": "integer"}],
                "items": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_items_subschemas_are_converted_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}],
            "additionalItems": {"allOf": [{"$ref": "#/definitions/A"}], "enum": [1]}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "prefixItems": [{"type": "string"}],
                "items": {"$ref": "#/$defs/A", "const": 1}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_items_subschemas_are_converted_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "items": [{"type": "string"}],
            "additionalItems": {"$ref": "#/$defs/A", "items": [{"type": "integer"}]}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "prefixItems": [{"type": "string"}],
                "items": {"$ref": "#/$defs/A", "prefixItems": [{"type": "integer"}]}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_alone_become_items_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"items": [{"type": "string"}]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"prefixItems": [{"type": "string"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_single_schema_items_stays_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"items": {"type": "string"}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"items": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_items_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "prefixItems",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"prefixItems": [{"type": "string"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unevaluated_properties_are_unrepresentable_before_2019_09() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "unevaluatedProperties",
                "",
            )]),
            Err(vec![unrepresentable(
                TargetDialect::OpenApi30,
                "unevaluatedProperties",
                "",
            )]),
            Ok(json!({"unevaluatedProperties": false})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft07,
                json!({"unevaluatedProperties": false}),
            ),
            converted(
                TargetDialect::OpenApi30,
                json!({"unevaluatedProperties": false}),
            ),
            converted(
                TargetDialect::Draft201909,
                json!({"unevaluatedProperties": false}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_is_enum_in_draft_04_and_openapi_30_only() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"enum": [1]})),
            Ok(json!({"enum": [1]})),
            Ok(json!({"const": 1})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft04, json!({"const": 1})),
            converted(TargetDialect::OpenApi30, json!({"const": 1})),
            converted(TargetDialect::Draft06, json!({"const": 1})),
        ];
        assert_eq!(expected, actual);
    }

    /// Beside an `enum`, which keeps its members for a ref that names one, `const` is a
    /// one-value `enum` in the `allOf`, on draft 4 and `OpenAPI` 3.0: inside the `enum` or not,
    /// after an `allOf` entry already there, and beside a `not`, which stays.
    #[test]
    fn const_beside_an_enum_goes_last_in_the_all_of_in_draft_04_and_openapi_30() {
        let inputs: [Value; 4] = [
            json!({"const": 2, "enum": [1, 2, 3]}),
            json!({"const": 4, "enum": [1, 2, 3]}),
            json!({"const": 2, "enum": [1, 2], "allOf": [{"minimum": 0}]}),
            json!({"const": 4, "enum": [1, 2], "not": {"type": "string"}}),
        ];
        let outputs: [Value; 4] = [
            json!({"enum": [1, 2, 3], "allOf": [{"enum": [2]}]}),
            json!({"enum": [1, 2, 3], "allOf": [{"enum": [4]}]}),
            json!({"enum": [1, 2], "allOf": [{"minimum": 0}, {"enum": [2]}]}),
            json!({"enum": [1, 2], "not": {"type": "string"}, "allOf": [{"enum": [4]}]}),
        ];
        let targets: [TargetDialect; 2] = [TargetDialect::Draft04, TargetDialect::OpenApi30];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .flat_map(|_| outputs.iter().cloned().map(Ok))
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                inputs
                    .iter()
                    .map(|input: &Value| converted(*target, input.clone()))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A `$ref` beside `const` and `enum` joins the `allOf` after the `const`, so the index a
    /// ref to `const` is given holds.
    #[test]
    fn const_beside_an_enum_goes_into_the_all_of_before_a_ref_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "definitions": {"A": {"type": "number"}},
            "properties": {
                "p": {
                    "enum": [1, 2],
                    "allOf": [{"minimum": 0}, {"enum": [2]}, {"$ref": "#/definitions/A"}]
                },
                "q": {"$ref": "#/properties/p/allOf/1/enum/0"}
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "$defs": {"A": {"type": "number"}},
                "properties": {
                    "p": {
                        "$ref": "#/$defs/A",
                        "const": 2,
                        "enum": [1, 2],
                        "allOf": [{"minimum": 0}]
                    },
                    "q": {"$ref": "#/properties/p/const"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// A malformed `allOf` leaves no place for `const` beside an `enum`: it is reported.
    #[test]
    fn const_beside_an_enum_and_a_malformed_all_of_is_unrepresentable_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::Draft04, "const", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"const": 2, "enum": [1, 2], "allOf": {}}),
        );
        assert_eq!(expected, actual);
    }

    /// Without `const`, a malformed `allOf` beside an `enum` needs no place: nothing is reported.
    #[test]
    fn an_enum_beside_a_malformed_all_of_without_const_is_kept_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"enum": [1], "allOf": {}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, json!({"enum": [1], "allOf": {}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_outside_the_enum_conforms_to_the_draft_04_metaschema() {
        let mut schema: Value = converted(
            TargetDialect::Draft04,
            json!({"const": 4, "enum": [1, 2, 3]}),
        )
        .unwrap_or_default();
        schema["$schema"] = json!("http://json-schema.org/draft-04/schema#");
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_exclusive_bounds_become_boolean_modifiers_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "minimum": 0, "exclusiveMinimum": true,
            "maximum": 10, "exclusiveMaximum": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"exclusiveMinimum": 0, "exclusiveMaximum": 10}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tighter_inclusive_bound_wins_over_the_exclusive_one_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"minimum": 5, "maximum": 5}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"minimum": 5, "exclusiveMinimum": 1, "maximum": 5, "exclusiveMaximum": 9}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tighter_or_equal_exclusive_bound_wins_over_the_inclusive_one_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "minimum": 5, "exclusiveMinimum": true,
            "maximum": 5, "exclusiveMaximum": true
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"minimum": 5, "exclusiveMinimum": 5, "maximum": 5, "exclusiveMaximum": 5}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_exclusive_bounds_stay_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"exclusiveMinimum": 0}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft06, json!({"exclusiveMinimum": 0}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_subschemas_become_objects_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"a": {}, "b": {"not": {}}},
            "additionalProperties": false
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "properties": {"a": true, "b": false},
                "additionalProperties": false
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_subschemas_stay_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"properties": {"a": true, "b": false}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft06,
            json!({"properties": {"a": true, "b": false}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_in_a_type_becomes_nullable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": "string", "nullable": true}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["null", "string"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_types_become_an_any_of_of_single_types_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"type": "integer", "minimum": 1, "nullable": true},
                {"type": "string", "minimum": 1, "nullable": true}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["integer", "string", "null"], "minimum": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_types_without_null_are_not_nullable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [{"type": "integer"}, {"type": "string"}]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": ["integer", "string"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn subschemas_of_split_branches_are_converted_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"type": "array", "items": {"type": "string", "nullable": true}},
                {"type": "object", "items": {"type": "string", "nullable": true}}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({
                "type": ["array", "object"],
                "items": {"type": ["string", "null"]}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "anyOf": [
                {"$ref": "#/components/schemas/A"},
                {"nullable": true, "enum": [null]}
            ]
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"anyOf": [{"$ref": "#/components/schemas/A"}, {"type": "null"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_a_null_enum_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"nullable": true, "enum": [null]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "enum": [null]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_of_only_null_beside_a_null_const_is_a_nullable_null_enum_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"nullable": true, "enum": [null]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "const": null}),
        );
        assert_eq!(expected, actual);
    }

    /// `type: null` beside an `enum` with another member keeps the `enum`'s members (a ref may
    /// name one) and a `not` already there: the null-only idiom goes last in the `allOf`, with
    /// or without `null` in the `enum`, and after an `allOf` entry already there.
    #[test]
    fn a_type_of_only_null_beside_a_mixed_enum_keeps_it_and_adds_the_idiom_to_the_all_of_in_openapi_30()
     {
        let inputs: [Value; 4] = [
            json!({"type": "null", "enum": [1, null, "a"]}),
            json!({"type": "null", "enum": [1, "a"]}),
            json!({"type": "null", "enum": [1, "a"], "not": {"type": "string"}}),
            json!({"type": ["null"], "enum": [1, null], "allOf": [{"minimum": 0}]}),
        ];
        let idiom: Value = json!({"nullable": true, "enum": [null]});
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"nullable": true, "enum": [1, null, "a"], "allOf": [idiom]})),
            Ok(json!({"nullable": true, "enum": [1, "a"], "allOf": [idiom]})),
            Ok(json!({
                "nullable": true,
                "enum": [1, "a"],
                "not": {"type": "string"},
                "allOf": [idiom]
            })),
            Ok(json!({"nullable": true, "enum": [1, null], "allOf": [{"minimum": 0}, idiom]})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = inputs
            .iter()
            .map(|input: &Value| converted(TargetDialect::OpenApi30, input.clone()))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A malformed `allOf` leaves no place for the null-only idiom: `type` is reported.
    #[test]
    fn a_type_of_only_null_beside_a_mixed_enum_and_a_malformed_all_of_is_unrepresentable_in_openapi_30()
     {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::OpenApi30, "type", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"type": "null", "enum": [1, null], "allOf": {}}),
        );
        assert_eq!(expected, actual);
    }

    /// An `enum` of only `null` (or none) is the idiom itself, with no `allOf` entry.
    #[test]
    fn a_type_of_only_null_beside_only_null_members_is_the_idiom_in_openapi_30() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"nullable": true, "enum": [null, null]})),
            Ok(json!({"nullable": true, "enum": [null], "not": {"type": "string"}})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::OpenApi30,
                json!({"type": "null", "enum": [null, null]}),
            ),
            converted(
                TargetDialect::OpenApi30,
                json!({"type": "null", "not": {"type": "string"}}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    /// An empty `enum` matches nothing; drafts 4 to 7 and `OpenAPI` 3.0 want a member, so it is
    /// `"not": {}`, or `{"not": {}}` last in the `allOf` beside a `not`. A `const` beside it is
    /// then the `enum` on draft 4 and `OpenAPI` 3.0. 2019-09 and 2020-12 keep it.
    #[test]
    fn an_empty_enum_is_not_anything_on_drafts_04_to_07_and_openapi_30() {
        let inputs: [Value; 4] = [
            json!({"enum": []}),
            json!({"const": 1, "enum": []}),
            json!({"enum": [], "not": {"type": "string"}}),
            json!({"const": 1, "enum": [], "not": {"type": "string"}, "allOf": [{"minimum": 0}]}),
        ];
        let with_enum_const: [Value; 4] = [
            json!({"not": {}}),
            json!({"not": {}, "enum": [1]}),
            json!({"not": {"type": "string"}, "allOf": [{"not": {}}]}),
            json!({
                "not": {"type": "string"},
                "allOf": [{"minimum": 0}, {"not": {}}],
                "enum": [1]
            }),
        ];
        let with_const: [Value; 4] = [
            json!({"not": {}}),
            json!({"not": {}, "const": 1}),
            json!({"not": {"type": "string"}, "allOf": [{"not": {}}]}),
            json!({
                "const": 1,
                "not": {"type": "string"},
                "allOf": [{"minimum": 0}, {"not": {}}]
            }),
        ];
        let targets: [TargetDialect; 6] = [
            TargetDialect::Draft04,
            TargetDialect::OpenApi30,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .flat_map(|target: &TargetDialect| match target {
                TargetDialect::Draft04 | TargetDialect::OpenApi30 => with_enum_const.to_vec(),
                TargetDialect::Draft06 | TargetDialect::Draft07 => with_const.to_vec(),
                _ => inputs.to_vec(),
            })
            .map(Ok)
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                inputs
                    .iter()
                    .map(|input: &Value| converted(*target, input.clone()))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A malformed `allOf` beside an empty `enum` and a `not` leaves no place: `enum` is
    /// reported.
    #[test]
    fn an_empty_enum_beside_a_not_and_a_malformed_all_of_is_unrepresentable_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::Draft04, "enum", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"enum": [], "not": {"type": "string"}, "allOf": {}}),
        );
        assert_eq!(expected, actual);
    }

    /// A ref to `const` beside an empty `enum` names `enum/0` on draft 4 and `OpenAPI` 3.0.
    #[test]
    fn a_ref_to_const_beside_an_empty_enum_names_the_enum_on_draft_04_and_openapi_30() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"properties": {
                "p": {"not": {}, "enum": [{"type": "string"}]},
                "q": {"$ref": "#/properties/p/enum/0"}
            }}));
            2
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> =
            [TargetDialect::Draft04, TargetDialect::OpenApi30]
                .iter()
                .map(|target: &TargetDialect| {
                    converted(
                        *target,
                        json!({"properties": {
                            "p": {"const": {"type": "string"}, "enum": []},
                            "q": {"$ref": "#/properties/p/const"}
                        }}),
                    )
                })
                .collect();
        assert_eq!(expected, actual);
    }

    /// A ref to `const` beside an `enum` names its `allOf` entry on `OpenAPI` 3.0 too.
    #[test]
    fn a_ref_to_const_beside_an_enum_names_the_all_of_entry_on_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"properties": {
            "p": {"enum": [1], "allOf": [{"minimum": 0}, {"enum": [{"type": "string"}]}]},
            "q": {"$ref": "#/properties/p/allOf/1/enum/0"}
        }}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"properties": {
                "p": {"const": {"type": "string"}, "enum": [1], "allOf": [{"minimum": 0}]},
                "q": {"$ref": "#/properties/p/const"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_types_stay_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": ["null", "string"]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, json!({"type": ["null", "string"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_become_dependencies_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "dependencies": {"a": ["b"], "c": {"required": ["d"]}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"c": {"required": ["d"]}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_with_both_dependent_keywords_gets_an_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "dependencies": {"a": {"allOf": [{"required": ["b"]}, {"minProperties": 2}]}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"a": {"minProperties": 2}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_keyword_that_is_not_an_object_is_unrepresentable_in_draft_07() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "dependentRequired",
                "",
            )]),
            Err(vec![unrepresentable(
                TargetDialect::Draft07,
                "dependentSchemas",
                "",
            )]),
            Err(vec![
                unrepresentable(TargetDialect::Draft07, "dependencies", ""),
                unrepresentable(TargetDialect::Draft07, "dependentRequired", ""),
            ]),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(TargetDialect::Draft07, json!({"dependentRequired": 5})),
            converted(TargetDialect::Draft07, json!({"dependentSchemas": []})),
            converted(
                TargetDialect::Draft07,
                json!({"dependentRequired": {"a": ["b"]}, "dependencies": "x"}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_stay_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"dependentRequired": {"a": ["b"]}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"dependentRequired": {"a": ["b"]}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "dependentRequired",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"dependentRequired": {"a": ["b"]}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn annotations_are_kept_in_draft_07_and_deprecated_is_kept_in_openapi_30() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"deprecated": true, "$comment": "c", "examples": [1, 2]})),
            Ok(json!({"deprecated": true})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft04,
                json!({"deprecated": true, "$comment": "c", "examples": [1, 2]}),
            ),
            converted(TargetDialect::OpenApi30, json!({"deprecated": true})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_example_becomes_example_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"example": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"examples": [1]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_examples_are_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "examples",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"examples": [1, 2]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn comment_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "$comment",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"$comment": "c"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_the_target_lacks_are_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            unrepresentable(TargetDialect::Draft04, "contains", ""),
            unrepresentable(TargetDialect::Draft04, "if", ""),
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"contains": true, "if": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dynamic_references_are_unrepresentable_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft201909,
            "$dynamicRef",
            "/properties/a",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({"properties": {"a": {"$dynamicRef": "#node"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn extensions_and_openapi_keywords_pass_through_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"x-note": 1, "discriminator": {"propertyName": "t"}}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::OpenApi30,
            json!({"x-note": 1, "discriminator": {"propertyName": "t"}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "custom",
            "",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, json!({"custom": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_passes_through_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({"custom": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft07, json!({"custom": 1}));
        assert_eq!(expected, actual);
    }

    /// A schema under `x-defs` (an unknown keyword) with a draft-4 `id` and a `const`, beside
    /// the property `a`, whose ref names it when `reached`.
    fn under_unknown_keyword(reached: bool) -> Value {
        let mut schema: Value = json!({
            "x-defs": {"R": {"$id": "https://example.com/r", "const": 1}},
            "properties": {"a": {"type": "string"}}
        });
        if reached {
            schema["properties"]["a"] = json!({"$ref": "#/x-defs/R"});
        }
        schema
    }

    #[test]
    fn a_schema_under_an_unknown_keyword_a_ref_enters_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "x-defs": {"R": {"id": "https://example.com/r", "enum": [1]}},
            "properties": {"a": {"$ref": "#/x-defs/R"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, under_unknown_keyword(true));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_under_an_unknown_keyword_no_ref_enters_is_kept_on_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(under_unknown_keyword(false));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, under_unknown_keyword(false));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_under_an_unknown_keyword_a_ref_enters_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::OpenApi30,
            "$id",
            "/x-defs/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::OpenApi30, under_unknown_keyword(true));
        assert_eq!(expected, actual);
    }

    /// A ref from a nested schema enters the unknown keyword of the schema its pointer passes
    /// through: the tokens before the keyword end that schema's location.
    #[test]
    fn a_ref_enters_an_unknown_keyword_of_the_schema_its_pointer_ends_at() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {
                "p": {"x-defs": {"R": {"enum": [1]}}},
                "q": {"x-defs": {"R": {"const": 1}}},
                "r": {"$ref": "#/properties/p/x-defs/R"}
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "properties": {
                    "p": {"x-defs": {"R": {"const": 1}}},
                    "q": {"x-defs": {"R": {"const": 1}}},
                    "r": {"$ref": "#/properties/p/x-defs/R"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// Inside an entered unknown keyword, an object with no keyword of the dialect is a
    /// container whose values are read the same way, data keywords are never entered, and a
    /// value a ref names is a schema whatever it holds (`false` becomes `{"not": {}}`).
    #[test]
    fn an_entered_unknown_keyword_converts_only_its_schemas_on_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "x-defs": {
                "list": [{"enum": [{"const": 1}]}, {"name": {"x-more": {"enum": [2]}}}],
                "F": {"not": {}}
            },
            "properties": {
                "a": {"$ref": "#/x-defs/list/0"},
                "b": {"$ref": "#/x-defs/F"}
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "x-defs": {
                    "list": [{"const": {"const": 1}}, {"name": {"x-more": {"const": 2}}}],
                    "F": false
                },
                "properties": {
                    "a": {"$ref": "#/x-defs/list/0"},
                    "b": {"$ref": "#/x-defs/F"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_its_own_schema_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "r.json"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft201909,
            json!({
                "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "r.json"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_another_schema_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "$schema",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "$defs": {"R": {"$schema": "https://json-schema.org/draft/2020-12/schema"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_the_target_schema_is_kept_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "definitions": {"R": {"$schema": "http://json-schema.org/draft-07/schema#"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({
                "$defs": {"R": {"$schema": "http://json-schema.org/draft-07/schema#"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// The embedded `$schema` names the target's draft without its empty fragment, on each of
    /// draft 4, 6 and 7, and is written back as the input spells it.
    #[test]
    fn an_embedded_resource_with_the_target_schema_without_empty_fragment_is_kept_in_drafts_4_to_7()
    {
        let cases: [(TargetDialect, &str); 3] = [
            (
                TargetDialect::Draft04,
                "http://json-schema.org/draft-04/schema",
            ),
            (
                TargetDialect::Draft06,
                "http://json-schema.org/draft-06/schema",
            ),
            (
                TargetDialect::Draft07,
                "http://json-schema.org/draft-07/schema",
            ),
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = cases
            .iter()
            .map(|(_, uri)| Ok(json!({"definitions": {"R": {"$schema": uri}}})))
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = cases
            .iter()
            .map(|(target, uri)| converted(*target, json!({"$defs": {"R": {"$schema": uri}}})))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `https` is not the draft-07 meta-schema's scheme, so it names another dialect.
    #[test]
    fn an_embedded_resource_with_an_https_draft_07_schema_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "$schema",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft07,
            json!({"$defs": {"R": {"$schema": "https://json-schema.org/draft-07/schema#"}}}),
        );
        assert_eq!(expected, actual);
    }

    // --- an embedded resource converts by its own `$schema` ---

    const DRAFTS: [SpecVersion; 5] = [
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];

    /// The JSON Schema targets. 2020-12 writes the model as it is, so it shows the input.
    const TARGETS: [TargetDialect; 5] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
    ];

    /// The document the generator writes for `target` from `body`, parsed as a 2020-12
    /// document into the model.
    fn generated(
        target: TargetDialect,
        body: &Value,
    ) -> Result<super::super::GeneratedSchema, Vec<ReverseCodeGenError>> {
        let parsed: crate::json_schema::Schema =
            crate::json_schema::Schema::try_from(body.to_string().as_str()).expect("a schema");
        let Some(body) = parsed.as_object() else {
            unreachable!("an object schema");
        };
        let body: crate::json_schema::JsonSchema = body.clone();
        super::super::SchemaGenerator::new(super::super::ReverseCodeGenSettings {
            dialect: Some(target),
            ..super::super::ReverseCodeGenSettings::default()
        })
        .into_root_schema(body)
    }

    /// The document the generator writes for `target` from the model `body`, as JSON.
    fn document(target: TargetDialect, body: &Value) -> Result<Value, Vec<ReverseCodeGenError>> {
        generated(target, body).map(|generated: super::super::GeneratedSchema| generated.to_value())
    }

    /// The model's and the document's verdicts, and whether the document passes its metaschema.
    type Verdicts = Result<([Vec<bool>; 2], bool), Vec<ReverseCodeGenError>>;

    /// Whether each instance is valid against the model of `body` and against the document
    /// written for `target`, in that order, and whether that document conforms to its
    /// metaschema; or the keywords the document could not express.
    fn verdicts(target: TargetDialect, body: &Value, instances: &[Value]) -> Verdicts {
        let generated: super::super::GeneratedSchema = generated(target, body)?;
        let model: Value = serde_json::to_value(generated.schema()).expect("json");
        let document: Value = generated.to_value();
        let verdicts: [Vec<bool>; 2] = [&model, &document].map(|schema: &Value| {
            let schema: crate::json_schema::Schema =
                crate::json_schema::Schema::try_from(schema.to_string().as_str())
                    .expect("a schema");
            instances
                .iter()
                .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
                .collect()
        });
        Ok((verdicts, crate::meta::is_valid(&document)))
    }

    /// An embedded resource `https://example.com/r.json` written in `draft`: a definition `D`
    /// that its `p` names, an item list, and a plain-name anchor `a`, each in that draft's
    /// spelling. Its identifier is `$id`, which the 2020-12 model around it reads.
    fn resource_in(draft: SpecVersion) -> Value {
        let mut resource: Value = match draft {
            SpecVersion::Draft04 => json!({
                "definitions": {"D": {"type": "number"}, "A": {"id": "#a", "type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            SpecVersion::Draft06 | SpecVersion::Draft07 => json!({
                "definitions": {"D": {"type": "integer"}, "A": {"$id": "#a", "type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            SpecVersion::Draft201909 => json!({
                "$defs": {"D": {"type": "integer"}, "A": {"$anchor": "a", "type": "string"}},
                "properties": {"p": {"$ref": "#/$defs/D"}},
                "items": [{"type": "boolean"}],
                "additionalItems": {"type": "null"}
            }),
            _ => json!({
                "$defs": {"D": {"type": "integer"}, "A": {"$anchor": "a", "type": "string"}},
                "properties": {"p": {"$ref": "#/$defs/D"}},
                "prefixItems": [{"type": "boolean"}],
                "items": {"type": "null"}
            }),
        };
        if let Value::Object(map) = &mut resource {
            map.insert("$schema".to_string(), json!(draft.schema_uri()));
            map.insert("$id".to_string(), json!("https://example.com/r.json"));
        }
        resource
    }

    /// A model whose `$defs/R` is [`resource_in`] `draft`, named from outside by a pointer
    /// that crosses into it, by its URI and a pointer, and by its URI and anchor.
    fn model_embedding(draft: SpecVersion) -> Value {
        let (defs, first_item): (&str, &str) = match draft {
            SpecVersion::Draft201909 => ("$defs", "items"),
            SpecVersion::Draft202012 => ("$defs", "prefixItems"),
            _ => ("definitions", "items"),
        };
        json!({
            "$defs": {"R": resource_in(draft)},
            "properties": {
                "crossing": {"$ref": format!("#/$defs/R/{defs}/D")},
                "by_uri": {"$ref": format!("https://example.com/r.json#/{first_item}/0")},
                "by_anchor": {"$ref": "https://example.com/r.json#a"}
            }
        })
    }

    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "number"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "number"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "number"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "number"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    /// 2020-12 writes the model as it is, in its shape: the resource is named by the model's
    /// `$id`, and a draft-4 `id` inside it stays `id`.
    #[test]
    fn an_embedded_draft_04_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "number"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft04),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "multipleOf": 1,
                            "type": "number"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_06_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-06/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft06),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "multipleOf": 1,
                            "type": "number"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft_07_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft07),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "multipleOf": 1,
                            "type": "number"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "additionalItems": {
                        "type": "null"
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "additionalItems": {
                        "type": "null"
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft201909),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "R": {
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "multipleOf": 1,
                            "type": "number"
                        }
                    },
                    "id": "https://example.com/r.json",
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_converted_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "additionalItems": {
                        "type": "null"
                    },
                    "definitions": {
                        "A": {
                            "$id": "#a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "items": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/definitions/D"
                        }
                    }
                }
            },
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/items/0"
                },
                "crossing": {
                    "$ref": "#/definitions/R/definitions/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "items": {
                        "type": "null"
                    },
                    "prefixItems": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/prefixItems/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2020_12_resource_is_kept_in_2020_12() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$defs": {
                "R": {
                    "$defs": {
                        "A": {
                            "$anchor": "a",
                            "type": "string"
                        },
                        "D": {
                            "type": "integer"
                        }
                    },
                    "$id": "https://example.com/r.json",
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "items": {
                        "type": "null"
                    },
                    "prefixItems": [
                        {
                            "type": "boolean"
                        }
                    ],
                    "properties": {
                        "p": {
                            "$ref": "#/$defs/D"
                        }
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "by_anchor": {
                    "$ref": "https://example.com/r.json#a"
                },
                "by_uri": {
                    "$ref": "https://example.com/r.json#/prefixItems/0"
                },
                "crossing": {
                    "$ref": "#/$defs/R/$defs/D"
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &model_embedding(SpecVersion::Draft202012),
        );
        assert_eq!(expected, actual);
    }

    /// Every ref of [`model_embedding`] resolves in the document written for each target, read
    /// as `schema()` gives it and as `to_value()` writes it.
    #[test]
    fn every_ref_into_an_embedded_resource_resolves_in_every_document() {
        let expected: Vec<(Vec<String>, Vec<String>)> =
            vec![(Vec::new(), Vec::new()); DRAFTS.len() * TARGETS.len()];
        let actual: Vec<(Vec<String>, Vec<String>)> = DRAFTS
            .iter()
            .flat_map(|draft: &SpecVersion| {
                let body: Value = model_embedding(*draft);
                TARGETS.iter().map(move |target: &TargetDialect| {
                    let generated: super::super::GeneratedSchema =
                        generated(*target, &body).expect("a document");
                    let schema: Value =
                        serde_json::to_value(generated.schema()).expect("a schema value");
                    (
                        super::super::tests::dangling_refs(&schema),
                        super::super::tests::dangling_refs(&generated.to_value()),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_2019_09_resource_keeps_its_item_list_and_unknown_prefix_items_in_2019_09() {
        let resource: Value = json!({
            "$id": "https://example.com/a.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "prefixItems": [{"type": "string"}],
            "items": [{"type": "integer"}]
        });
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft201909.schema_uri(),
            "$defs": {"A": resource.clone()}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &json!({"$defs": {"A": resource}}),
        );
        assert_eq!(expected, actual);
    }

    /// 2020-12's `prefixItems` and `items` become `items` and `additionalItems`, and an
    /// `additionalItems` beside them (no keyword in 2020-12) has no place left.
    #[test]
    fn prefix_items_beside_additional_items_is_unrepresentable_before_2020_12() {
        let schema: Value = json!({
            "prefixItems": [{"type": "string"}],
            "items": {"type": "integer"},
            "additionalItems": {"$id": "#c"}
        });
        let targets: [TargetDialect; 4] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| {
                Err(vec![unrepresentable(
                    *target,
                    "prefixItems",
                    "/properties/a",
                )])
            })
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| {
                document(*target, &json!({"properties": {"a": schema.clone()}}))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `$schema` and `$id` together open an embedded resource of that draft.
    fn embedded(draft: SpecVersion, keywords: &Value) -> Value {
        let mut resource: Value = json!({
            "$schema": draft.schema_uri(),
            "$id": "https://example.com/r.json"
        });
        if let (Value::Object(resource), Value::Object(keywords)) = (&mut resource, keywords) {
            resource.extend(keywords.clone());
        }
        json!({"$defs": {"R": resource}})
    }

    /// The document for `target` with the definition `R` holding `keywords` beside `$id`.
    fn with_r(target: TargetDialect, keywords: &Value) -> Value {
        let mut resource: Value = json!({"$id": "https://example.com/r.json"});
        if let (Value::Object(resource), Value::Object(keywords)) = (&mut resource, keywords) {
            resource.extend(keywords.clone());
        }
        json!({
            "$schema": target.schema_uri(),
            "definitions": {"R": resource}
        })
    }

    #[test]
    fn prefix_items_beside_additional_items_in_an_embedded_2020_12_resource_is_unrepresentable_in_draft_07()
     {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "prefixItems",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft202012,
                &json!({
                    "prefixItems": [{"type": "string"}],
                    "items": {"type": "integer"},
                    "additionalItems": {"$id": "#c"}
                }),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// The parser reads draft 4's boolean bound as the number later drafts write.
    #[test]
    fn a_draft_04_exclusive_minimum_true_becomes_a_numeric_exclusive_minimum_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(with_r(
            TargetDialect::Draft07,
            &json!({"exclusiveMinimum": 1}),
        ));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft04,
                &json!({"minimum": 1, "exclusiveMinimum": true}),
            ),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_exclusive_maximum_true_becomes_a_numeric_exclusive_maximum_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(with_r(
            TargetDialect::Draft06,
            &json!({"exclusiveMaximum": 9}),
        ));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &embedded(
                SpecVersion::Draft04,
                &json!({"maximum": 9, "exclusiveMaximum": true}),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// `false` is draft 4's default: the bound stays inclusive.
    #[test]
    fn a_draft_04_exclusive_minimum_false_is_dropped_beside_its_inclusive_minimum_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(with_r(TargetDialect::Draft07, &json!({"minimum": 1})));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft04,
                &json!({"minimum": 1, "exclusiveMinimum": false}),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// Without `maximum`, draft 4's `exclusiveMaximum: true` modifies nothing.
    #[test]
    fn a_draft_04_exclusive_maximum_without_maximum_is_dropped_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(with_r(TargetDialect::Draft07, &json!({})));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(SpecVersion::Draft04, &json!({"exclusiveMaximum": true})),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 6 ignores `if`, which draft 7 would evaluate.
    #[test]
    fn a_keyword_draft_06_ignores_and_draft_07_evaluates_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "if",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(SpecVersion::Draft06, &json!({"if": {"type": "string"}})),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4 ignores `const`, which draft 6 would evaluate.
    #[test]
    fn a_keyword_draft_04_ignores_and_draft_06_evaluates_is_unrepresentable_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft06,
            "const",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft06,
            &embedded(SpecVersion::Draft04, &json!({"const": 1})),
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4's lexical `integer` rejects `1.0`, which the numeric `integer` of drafts 6 and 7
    /// accepts, so an embedded draft-04 resource's `integer` cannot be written there, nested in a
    /// `not` or among other types alike.
    #[test]
    fn a_lexical_integer_of_an_embedded_draft_04_resource_is_unrepresentable_in_drafts_6_and_7() {
        let cases: [(Value, &str); 3] = [
            (json!({"type": "integer"}), "/definitions/R"),
            (json!({"not": {"type": "integer"}}), "/definitions/R/not"),
            (json!({"type": ["integer", "string"]}), "/definitions/R"),
        ];
        let mut expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = Vec::new();
        let mut actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = Vec::new();
        for target in [TargetDialect::Draft06, TargetDialect::Draft07] {
            for (keywords, pointer) in &cases {
                expected.push(Err(vec![unrepresentable(target, "type", pointer)]));
                actual.push(document(target, &embedded(SpecVersion::Draft04, keywords)));
            }
        }
        assert_eq!(expected, actual);
    }

    /// The model reads the embedded draft-04 resource's `integer` lexically: it rejects `1.0`,
    /// which is why drafts 6 and 7 cannot write it.
    #[test]
    fn the_model_of_an_embedded_draft_04_integer_rejects_one_point_zero() {
        let expected: Vec<bool> = vec![true, false, false];
        let generated: super::super::GeneratedSchema = generated(
            TargetDialect::Draft202012,
            &json!({
                "$defs": {"R": {
                    "$schema": SpecVersion::Draft04.schema_uri(),
                    "$id": "https://example.com/r.json",
                    "type": "integer"
                }},
                "properties": {"p": {"$ref": "https://example.com/r.json"}}
            }),
        )
        .expect("generated");
        let model: crate::json_schema::Schema = crate::json_schema::Schema::try_from(
            serde_json::to_value(generated.schema())
                .expect("json")
                .to_string()
                .as_str(),
        )
        .expect("a schema");
        let actual: Vec<bool> = [json!({"p": 1}), json!({"p": 1.0}), json!({"p": "s"})]
            .iter()
            .map(|instance: &Value| crate::validate(&model, instance).is_ok())
            .collect();
        assert_eq!(expected, actual);
    }

    /// `number` beside the lexical `integer` accepts `1.0` in every draft, so the types carry
    /// over as written; 2019-09 keeps the draft-04 resource as written.
    #[test]
    fn an_embedded_draft_04_integer_beside_number_or_kept_as_written_is_representable() {
        let expected: Vec<bool> = vec![true; 3];
        let actual: Vec<bool> = [
            (
                TargetDialect::Draft06,
                json!({"type": ["integer", "number"]}),
            ),
            (
                TargetDialect::Draft07,
                json!({"type": ["integer", "number"]}),
            ),
            (TargetDialect::Draft201909, json!({"type": "integer"})),
        ]
        .iter()
        .map(|(target, keywords): &(TargetDialect, Value)| {
            document(*target, &embedded(SpecVersion::Draft04, keywords)).is_ok()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// An annotation asserts nothing in either draft, so it carries over.
    #[test]
    fn an_annotation_draft_06_lacks_passes_through_to_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(with_r(TargetDialect::Draft07, &json!({"$comment": "note"})));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(SpecVersion::Draft06, &json!({"$comment": "note"})),
        );
        assert_eq!(expected, actual);
    }

    /// 2019-09 evaluates a `$ref`'s siblings, which draft 7 reaches through `allOf`.
    #[test]
    fn ref_siblings_of_an_embedded_2019_09_resource_are_wrapped_in_all_of_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(with_r(
            TargetDialect::Draft07,
            &json!({
                "definitions": {"S": {"type": "string"}},
                "allOf": [{"$ref": "#/definitions/S"}],
                "minLength": 1
            }),
        ));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft201909,
                &json!({
                    "$defs": {"S": {"type": "string"}},
                    "$ref": "#/$defs/S",
                    "minLength": 1
                }),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// The model holds a 2019-09 resource that holds a draft-04 one: each converts by its own
    /// draft, so the inner identifiers and boolean bound and the outer `$defs` all reach draft
    /// 7.
    #[test]
    fn a_nested_resource_with_another_schema_than_its_parent_converts_by_its_own_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(with_r(
            TargetDialect::Draft07,
            &json!({
                "definitions": {"S": {
                    "$id": "https://example.com/s.json",
                    "definitions": {"T": {"$id": "#t", "exclusiveMinimum": 0}}
                }}
            }),
        ));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft201909,
                &json!({
                    "$defs": {"S": {
                        "$schema": SpecVersion::Draft04.schema_uri(),
                        "$id": "https://example.com/s.json",
                        "definitions": {"T": {"id": "#t", "minimum": 0, "exclusiveMinimum": true}}
                    }}
                }),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// The model names the resource with `$id`; kept as written in draft 4, it sits in a draft-04
    /// document, which reads its identifier as `id`.
    #[test]
    fn a_draft_04_resource_kept_in_draft_04_spells_its_identifier_id() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft04.schema_uri(),
            "definitions": {"R": {
                "$schema": SpecVersion::Draft04.schema_uri(),
                "id": "https://example.com/r.json"
            }}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &embedded(SpecVersion::Draft04, &json!({})),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-4 `$id` names nothing, but draft 7 would read it as the identifier, so it has
    /// no place there; and the `id` beside it cannot become a `$id` that is already there.
    #[test]
    fn a_draft_04_schema_with_both_identifiers_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            unrepresentable(TargetDialect::Draft07, "id", "/definitions/R/definitions/S"),
            unrepresentable(
                TargetDialect::Draft07,
                "$id",
                "/definitions/R/definitions/S",
            ),
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &embedded(
                SpecVersion::Draft04,
                &json!({"definitions": {"S": {"id": "#s", "$id": "#t"}}}),
            ),
        );
        assert_eq!(expected, actual);
    }

    /// A `$schema` that names no draft opens no resource of another dialect: the schema reads
    /// in the enclosing one, and a subschema of draft 7 cannot name another metaschema.
    #[test]
    fn an_embedded_resource_with_an_unknown_schema_is_unrepresentable_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![unrepresentable(
            TargetDialect::Draft07,
            "$schema",
            "/definitions/R",
        )]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"$defs": {"R": {
                "$schema": "https://example.com/meta",
                "$id": "https://example.com/r.json"
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// 2019-09 reads an embedded `$schema` itself, so it keeps one that names no draft, beside
    /// keywords converted as the model's.
    #[test]
    fn an_embedded_resource_with_an_unknown_schema_is_kept_in_2019_09() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft201909.schema_uri(),
            "$defs": {"R": {
                "$schema": "https://example.com/meta",
                "$id": "https://example.com/r.json",
                "items": [{"type": "string"}]
            }}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft201909,
            &json!({"$defs": {"R": {
                "$schema": "https://example.com/meta",
                "$id": "https://example.com/r.json",
                "prefixItems": [{"type": "string"}]
            }}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_resource_with_its_own_schema_is_unrepresentable_in_openapi_30() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Err(vec![
            unrepresentable(TargetDialect::OpenApi30, "$schema", "/properties/r"),
            unrepresentable(TargetDialect::OpenApi30, "$id", "/properties/r"),
        ]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::OpenApi30,
            &json!({"properties": {"r": {
                "$schema": SpecVersion::Draft07.schema_uri(),
                "$id": "https://example.com/r.json",
                "type": "string"
            }}}),
        );
        assert_eq!(expected, actual);
    }

    /// A ref to an anchor inside the item list of an embedded 2019-09 resource resolves in the
    /// 2019-09 document, read as `schema()` gives it and as `to_value()` writes it.
    #[test]
    fn a_ref_into_an_embedded_2019_09_item_list_resolves_in_2019_09() {
        let body: Value = json!({
            "$defs": {"A": {
                "$id": "https://example.com/a.json",
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "prefixItems": [{"$id": "#p"}],
                "items": [{"$anchor": "b", "type": "string"}]
            }},
            "properties": {"b": {"$ref": "https://example.com/a.json#b"}}
        });
        let generated: super::super::GeneratedSchema =
            generated(TargetDialect::Draft201909, &body).expect("a document");
        let schema: Value = serde_json::to_value(generated.schema()).expect("a schema value");
        let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let actual: (Vec<String>, Vec<String>) = (
            super::super::tests::dangling_refs(&schema),
            super::super::tests::dangling_refs(&generated.to_value()),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let mut value: Value = json!({"type": "string"});
        for _ in 0..50_000 {
            let mut parent: Map<String, Value> = Map::new();
            parent.insert("items".to_string(), value);
            value = Value::Object(parent);
        }
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        let mut converted: Value = value;
        Converter::new(TargetDialect::Draft07, &mut errors).convert_value(
            &mut converted,
            "",
            false,
        );
        let expected: Vec<ReverseCodeGenError> = Vec::new();
        let actual: Vec<ReverseCodeGenError> = errors;
        // Tear the chain down iteratively: `Value`'s own drop would recurse 50 000 levels.
        let mut current: Value = converted;
        while let Value::Object(mut map) = current {
            current = map.remove("items").unwrap_or(Value::Null);
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_without_an_id_is_written_as_a_fragment_id() {
        let expected: Option<String> = Some("#a".to_string());
        let actual: Option<String> = id_with_anchor(None, &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_resource_id_is_written_as_its_fragment() {
        let expected: Option<String> = Some("https://example.com/r.json#a".to_string());
        let actual: Option<String> =
            id_with_anchor(Some(&json!("https://example.com/r.json")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_an_id_with_an_empty_fragment_replaces_the_fragment() {
        let expected: Option<String> = Some("x.json#a".to_string());
        let actual: Option<String> = id_with_anchor(Some(&json!("x.json#")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_is_percent_encoded_in_the_fragment() {
        let expected: Option<String> = Some("#%C3%A4".to_string());
        let actual: Option<String> = id_with_anchor(None, &json!("ä"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_fragment_id_of_its_name_keeps_the_id() {
        let expected: Option<String> = Some("#a".to_string());
        let actual: Option<String> = id_with_anchor(Some(&json!("#a")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_beside_a_fragment_id_of_another_name_has_no_id() {
        let expected: Option<String> = None;
        let actual: Option<String> = id_with_anchor(Some(&json!("#b")), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_that_a_draft_reads_as_a_pointer_or_nothing_has_no_id() {
        let expected: [Option<String>; 3] = [None, None, None];
        let actual: [Option<String>; 3] =
            [json!(""), json!("/a"), json!(1)].map(|anchor: Value| id_with_anchor(None, &anchor));
        assert_eq!(expected, actual);
    }

    // --- end to end: parsed, generated, then the model's and the document's verdicts ---

    /// The targets that convert an embedded resource (2020-12 writes the model as it is).
    const CONVERTING: [TargetDialect; 4] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
    ];

    /// A `$schema` with no identifier opens no resource, so the parser reads the schema in the
    /// model's dialect; 2019-09 converts it as such and keeps the `$schema`.
    #[test]
    fn a_schema_without_an_identifier_reads_as_the_model_in_2019_09() {
        let body: Value = json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft202012.schema_uri(),
                    "prefixItems": [{"type": "string"}],
                    "items": false
                }
            }
        });
        let instances: [Value; 3] = [
            json!({"p": ["a"]}),
            json!({"p": ["a", "b"]}),
            json!({"p": [1]}),
        ];
        let expected: Verdicts = Ok(([vec![true, false, false], vec![true, false, false]], true));
        let actual: Verdicts = verdicts(TargetDialect::Draft201909, &body, &instances);
        assert_eq!(expected, actual);
    }

    /// A `$schema` with no identifier, naming the target's draft: the schema reads as the
    /// model, whose `$ref` siblings apply, so the `$ref` is wrapped.
    #[test]
    fn a_ref_beside_a_schema_without_an_identifier_is_wrapped_in_draft_07() {
        let body: Value = json!({
            "$defs": {"S": {"type": "integer"}},
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft07.schema_uri(),
                    "$ref": "#/$defs/S",
                    "maximum": 3
                }
            }
        });
        let instances: [Value; 3] = [json!({"p": 5}), json!({"p": 2}), json!({"p": "x"})];
        let expected: Verdicts = Ok(([vec![false, true, false], vec![false, true, false]], true));
        let actual: Verdicts = verdicts(TargetDialect::Draft07, &body, &instances);
        assert_eq!(expected, actual);
    }

    /// The same schema in draft 6: its `$schema` names another draft, which a subschema of
    /// draft 6 cannot.
    #[test]
    fn a_schema_without_an_identifier_naming_another_draft_is_unrepresentable_in_draft_06() {
        let body: Value = json!({
            "$defs": {"S": {"type": "integer"}},
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft07.schema_uri(),
                    "$ref": "#/$defs/S",
                    "maximum": 3
                }
            }
        });
        let expected: Verdicts = Err(vec![unrepresentable(
            TargetDialect::Draft06,
            "$schema",
            "/properties/p",
        )]);
        let actual: Verdicts = verdicts(TargetDialect::Draft06, &body, &[]);
        assert_eq!(expected, actual);
    }

    /// An embedded draft-4 resource with a boolean exclusive bound and a fragment `id`, which
    /// the parser rewrites to the model's shape (a numeric bound, `$id`).
    fn embedded_draft_04() -> Value {
        json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft04.schema_uri(),
                    "$id": "https://example.com/d.json",
                    "definitions": {"X": {"id": "#x", "minimum": 5, "exclusiveMinimum": true, "maximum": 9}},
                    "properties": {"q": {"$ref": "#x"}}
                }
            }
        })
    }

    /// Every target that converts it reads it as the model does, in a document that conforms
    /// to its metaschema, the embedded resource to draft 4's.
    #[test]
    fn an_embedded_draft_04_resource_reads_the_same_in_every_target() {
        let instances: [Value; 5] = [5, 6, 9, 10]
            .map(|number: i32| json!({"p": {"q": number}}))
            .into_iter()
            .chain([json!({"p": {"q": "a"}})])
            .collect::<Vec<Value>>()
            .try_into()
            .expect("five instances");
        let expected: Vec<Verdicts> = CONVERTING
            .iter()
            .map(|_: &TargetDialect| {
                let verdicts: Vec<bool> = vec![false, true, true, false, true];
                Ok(([verdicts.clone(), verdicts], true))
            })
            .collect();
        let actual: Vec<Verdicts> = CONVERTING
            .iter()
            .map(|target: &TargetDialect| verdicts(*target, &embedded_draft_04(), &instances))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Kept as written in draft 4, it reads `id` and the boolean bound again.
    #[test]
    fn an_embedded_draft_04_resource_is_written_in_draft_04s_shape_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft04.schema_uri(),
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft04.schema_uri(),
                    "id": "https://example.com/d.json",
                    "definitions": {
                        "X": {"id": "#x", "minimum": 5, "exclusiveMinimum": true, "maximum": 9}
                    },
                    "properties": {"q": {"$ref": "#x"}}
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft04, &embedded_draft_04());
        assert_eq!(expected, actual);
    }

    /// Converted to draft 7, it keeps the numeric bound and spells its identifiers `$id`.
    #[test]
    fn an_embedded_draft_04_resource_is_written_in_draft_07s_shape_in_draft_07() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft07.schema_uri(),
            "properties": {
                "p": {
                    "$id": "https://example.com/d.json",
                    "definitions": {
                        "X": {"$id": "#x", "exclusiveMinimum": 5, "maximum": 9}
                    },
                    "properties": {"q": {"$ref": "#x"}}
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft07, &embedded_draft_04());
        assert_eq!(expected, actual);
    }

    /// Draft 7 asserts the content keywords, which a draft-6 resource ignores.
    #[test]
    fn content_keywords_of_an_embedded_draft_06_resource_are_unrepresentable_in_draft_07() {
        let body: Value = json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft06.schema_uri(),
                    "$id": "https://example.com/c.json",
                    "type": "string",
                    "contentEncoding": "base64",
                    "contentMediaType": "application/json"
                }
            }
        });
        let expected: Verdicts = Err(vec![
            unrepresentable(TargetDialect::Draft07, "contentEncoding", "/properties/p"),
            unrepresentable(TargetDialect::Draft07, "contentMediaType", "/properties/p"),
        ]);
        let actual: Verdicts = verdicts(TargetDialect::Draft07, &body, &[json!({"p": "!!!"})]);
        assert_eq!(expected, actual);
    }

    fn embedded_draft_07_content() -> Value {
        json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft07.schema_uri(),
                    "$id": "https://example.com/c.json",
                    "type": "string",
                    "contentEncoding": "base64"
                }
            }
        })
    }

    /// Draft 7 asserts them in this library, so drafts 4 and 6, which ignore them, would accept
    /// `"!!!"`.
    #[test]
    fn content_keywords_of_an_embedded_draft_07_resource_are_unrepresentable_in_drafts_4_and_6() {
        let targets: [TargetDialect; 2] = [TargetDialect::Draft04, TargetDialect::Draft06];
        let expected: Vec<Verdicts> = targets
            .iter()
            .map(|target: &TargetDialect| {
                Err(vec![unrepresentable(
                    *target,
                    "contentEncoding",
                    "/properties/p",
                )])
            })
            .collect();
        let actual: Vec<Verdicts> = targets
            .iter()
            .map(|target: &TargetDialect| {
                verdicts(
                    *target,
                    &embedded_draft_07_content(),
                    &[json!({"p": "!!!"})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_keywords_of_an_embedded_draft_07_resource_read_the_same_in_draft_07() {
        let expected: Verdicts = Ok(([vec![false, true], vec![false, true]], true));
        let actual: Verdicts = verdicts(
            TargetDialect::Draft07,
            &embedded_draft_07_content(),
            &[json!({"p": "!!!"}), json!({"p": "YQ=="})],
        );
        assert_eq!(expected, actual);
    }

    /// The model only annotates them, so they pass through (see DESIGN.md *Errors, never
    /// approximations*).
    #[test]
    fn content_keywords_of_the_model_pass_through_in_draft_06() {
        let expected: Verdicts = Ok(([vec![true, true], vec![true, true]], true));
        let actual: Verdicts = verdicts(
            TargetDialect::Draft06,
            &json!({"properties": {"p": {"type": "string", "contentEncoding": "base64"}}}),
            &[json!({"p": "!!!"}), json!({"p": "YQ=="})],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-4 schema `p` holding a resource `N` (named by `id`), and in it a 2020-12 schema `z`
    /// whose identifier is spelled `z_id_keyword`.
    fn nested_draft_04_resource_body(z_id_keyword: &str) -> Value {
        json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft04.schema_uri(),
                    "$id": "https://example.com/d.json",
                    "properties": {
                        "z": {"type": "object"},
                        "n": {"$ref": "#/definitions/N"}
                    },
                    "definitions": {
                        "N": {
                            "id": "https://example.com/n.json",
                            "properties": {
                                "z": {
                                    "$schema": SpecVersion::Draft202012.schema_uri(),
                                    z_id_keyword: "https://example.com/z.json",
                                    "$defs": {"Y": {"type": "integer"}}
                                },
                                "r": {"$ref": "#/properties/z/$defs/Y"}
                            }
                        }
                    }
                }
            }
        })
    }

    /// The ref inside `N` resolves from `N`'s root, and its `$defs` token is renamed with the
    /// 2020-12 resource `z` it crosses, which the enclosing draft 4 names by `id`.
    #[test]
    fn a_ref_inside_a_nested_draft_04_resource_follows_the_conversion_in_drafts_6_and_7() {
        let body: Value = nested_draft_04_resource_body("id");
        let targets: [TargetDialect; 2] = [TargetDialect::Draft06, TargetDialect::Draft07];
        let instances: [Value; 2] = [
            json!({"p": {"n": {"r": 1}}}),
            json!({"p": {"n": {"r": "a"}}}),
        ];
        let expected: Vec<Verdicts> = targets
            .iter()
            .map(|_: &TargetDialect| Ok(([vec![true, false], vec![true, false]], true)))
            .collect();
        let actual: Vec<Verdicts> = targets
            .iter()
            .map(|target: &TargetDialect| verdicts(*target, &body, &instances))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A `$id` in draft 4 names nothing, so `z` opens no resource: its `$schema` is read in draft
    /// 4, and drafts 6 and 7 can write neither it nor the `$id`, which they would read, nor the
    /// lexical `integer` of `Y`, read in draft 4 too.
    #[test]
    fn a_dollar_id_inside_a_nested_draft_04_resource_opens_no_resource_in_drafts_6_and_7() {
        let body: Value = nested_draft_04_resource_body("$id");
        let targets: [TargetDialect; 2] = [TargetDialect::Draft06, TargetDialect::Draft07];
        let pointer: &str = "/properties/p/definitions/N/properties/z";
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| {
                Err(vec![
                    unrepresentable(*target, "$schema", pointer),
                    unrepresentable(*target, "$id", pointer),
                    unrepresentable(*target, "type", &format!("{pointer}/$defs/Y")),
                ])
            })
            .collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = targets
            .iter()
            .map(|target: &TargetDialect| document(*target, &body))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 2019-09 only annotates them, as draft 6 ignores them.
    #[test]
    fn content_keywords_of_an_embedded_draft_06_resource_read_the_same_in_2019_09() {
        let body: Value = json!({
            "properties": {
                "p": {
                    "$schema": SpecVersion::Draft06.schema_uri(),
                    "$id": "https://example.com/c.json",
                    "type": "string",
                    "contentEncoding": "base64",
                    "contentMediaType": "application/json"
                }
            }
        });
        let expected: Verdicts = Ok(([vec![true, false], vec![true, false]], true));
        let actual: Verdicts = verdicts(
            TargetDialect::Draft201909,
            &body,
            &[json!({"p": "!!!"}), json!({"p": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// An embedded draft-7 resource whose root is a `$ref` beside its `$id` and definitions,
    /// and `extra` beside them.
    fn embedded_ref_root(extra: &Value) -> Value {
        let mut resource: Value = json!({
            "$schema": SpecVersion::Draft07.schema_uri(),
            "$id": "https://example.com/b.json",
            "definitions": {"S": {"type": "integer"}},
            "$ref": "#/definitions/S"
        });
        if let (Value::Object(resource), Value::Object(extra)) = (&mut resource, extra) {
            resource.extend(extra.clone());
        }
        json!({"properties": {"p": resource}})
    }

    /// Before 2019-09 the `$ref` hides the `$id` beside it, so the ref would resolve against
    /// the document; it is wrapped, and every target reads it as the model does.
    #[test]
    fn a_ref_beside_the_identifier_of_an_embedded_resource_resolves_in_every_target() {
        let instances: [Value; 2] = [json!({"p": 5}), json!({"p": "x"})];
        let expected: Vec<Verdicts> = CONVERTING
            .iter()
            .map(|_| Ok(([vec![true, false], vec![true, false]], true)))
            .collect();
        let actual: Vec<Verdicts> = CONVERTING
            .iter()
            .map(|target: &TargetDialect| {
                verdicts(
                    *target,
                    &embedded_ref_root(&json!({"title": "b"})),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_beside_the_identifier_of_an_embedded_resource_is_wrapped_in_draft_06() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": SpecVersion::Draft06.schema_uri(),
            "properties": {
                "p": {
                    "$id": "https://example.com/b.json",
                    "definitions": {"S": {"type": "integer"}},
                    "allOf": [{"$ref": "#/definitions/S"}]
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft06, &embedded_ref_root(&json!({})));
        assert_eq!(expected, actual);
    }

    /// A keyword the draft-7 resource ignores beside its `$ref` would apply once the `$ref`
    /// is wrapped.
    #[test]
    fn a_ref_beside_the_identifier_and_an_assertion_is_unrepresentable_in_drafts_6_and_7() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> =
            [TargetDialect::Draft06, TargetDialect::Draft07]
                .map(|target: TargetDialect| {
                    Err(vec![unrepresentable(target, "$ref", "/properties/p")])
                })
                .to_vec();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> =
            [TargetDialect::Draft06, TargetDialect::Draft07]
                .map(|target: TargetDialect| {
                    document(target, &embedded_ref_root(&json!({"maximum": 3})))
                })
                .to_vec();
        assert_eq!(expected, actual);
    }

    // A `$schema` names a subschema's dialect only at the root of an embedded resource (2020-12
    // core §8.1.1), the one place the parser and the registry switch; elsewhere the subschema
    // is read as the schema around it, so its anchors are the model's.

    /// The metaschema URI of each draft the converter reads, and one this crate does not know.
    const SCHEMA_URIS: [&str; 5] = [
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-07/schema#",
        "https://json-schema.org/draft/2019-09/schema",
        "https://example.com/custom-metaschema",
    ];

    /// A ref to the plain-name anchor `a`, which a subschema `x` that names its dialect by
    /// `schema_uri` alone (no identifier) declares: by `$anchor`, or by a fragment `$id` on its
    /// subschema `y`.
    fn anchors_under_schema_only(schema_uri: &str) -> [Value; 2] {
        [
            json!({"properties": {
                "p": {"$ref": "#a"},
                "x": {"$schema": schema_uri, "$anchor": "a", "type": "integer"}
            }}),
            json!({"properties": {
                "p": {"$ref": "#a"},
                "x": {"$schema": schema_uri, "properties": {"y": {"$id": "#a", "type": "integer"}}}
            }}),
        ]
    }

    #[test]
    fn anchor_under_a_schema_only_subschema_of_the_targets_draft_keeps_its_verdicts() {
        let instances: [Value; 2] = [json!({"p": 1}), json!({"p": "s"})];
        let targets: [TargetDialect; 5] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
        ];
        let expected: Vec<Verdicts> =
            vec![Ok(([vec![true, false], vec![true, false]], true)); 2 * targets.len()];
        let actual: Vec<Verdicts> = targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                let uri: &str = target.schema_uri().expect("a JSON Schema draft");
                anchors_under_schema_only(uri)
                    .map(|body: Value| verdicts(*target, &body, &instances))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_under_a_schema_only_subschema_of_any_draft_keeps_its_verdicts_on_2019_09_and_2020_12()
    {
        let instances: [Value; 2] = [json!({"p": 1}), json!({"p": "s"})];
        let targets: [TargetDialect; 2] = [TargetDialect::Draft201909, TargetDialect::Draft202012];
        let expected: Vec<Verdicts> = vec![
            Ok(([vec![true, false], vec![true, false]], true));
            2 * targets.len() * SCHEMA_URIS.len()
        ];
        let actual: Vec<Verdicts> = targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                SCHEMA_URIS.iter().flat_map(|uri: &&str| {
                    anchors_under_schema_only(uri)
                        .map(|body: Value| verdicts(*target, &body, &instances))
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_id_under_a_schema_only_draft_07_subschema_becomes_an_anchor_in_2020_12() {
        let [_, body] = anchors_under_schema_only("http://json-schema.org/draft-07/schema#");
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "p": {"$ref": "#a"},
                "x": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "properties": {"y": {"$anchor": "a", "type": "integer"}}
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft202012, &body);
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_id_in_an_embedded_draft_07_resource_stays_as_written_in_2020_12() {
        let body: Value = json!({"properties": {
            "p": {"$ref": "https://example.com/r.json#a"},
            "x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/r.json",
                "properties": {"y": {"$id": "#a", "type": "integer"}}
            }
        }});
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "p": {"$ref": "https://example.com/r.json#a"},
                "x": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "https://example.com/r.json",
                    "properties": {"y": {"$id": "#a", "type": "integer"}}
                }
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft202012, &body);
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_id_in_an_embedded_draft_07_resource_keeps_its_verdicts_in_2020_12() {
        let body: Value = json!({"properties": {
            "p": {"$ref": "https://example.com/r.json#a"},
            "x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/r.json",
                "properties": {"y": {"$id": "#a", "type": "integer"}}
            }
        }});
        let instances: [Value; 2] = [json!({"p": 1}), json!({"p": "s"})];
        let expected: Result<[Vec<bool>; 2], Vec<ReverseCodeGenError>> =
            Ok([vec![true, false], vec![true, false]]);
        let actual: Result<[Vec<bool>; 2], Vec<ReverseCodeGenError>> =
            verdicts(TargetDialect::Draft202012, &body, &instances)
                .map(|(verdicts, _): ([Vec<bool>; 2], bool)| verdicts);
        assert_eq!(expected, actual);
    }

    /// `value` as a schema model.
    fn model(value: Value) -> JsonSchema {
        serde_json::from_value(value).expect("a schema")
    }

    #[test]
    fn may_embed_boolean_bounds_finds_a_draft_04_schema_below_the_root() {
        let expected: [bool; 2] = [true, true];
        let actual: [bool; 2] = [
            may_embed_boolean_bounds(&model(json!({
                "properties": {"p": {"$schema": "http://json-schema.org/draft-04/schema#"}}
            }))),
            may_embed_boolean_bounds(&model(json!({
                "prefixItems": [{"$schema": "http://json-schema.org/draft-04/schema#"}]
            }))),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn may_embed_boolean_bounds_ignores_the_root_and_other_drafts() {
        let expected: [bool; 2] = [false, false];
        let actual: [bool; 2] = [
            may_embed_boolean_bounds(&model(json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "exclusiveMinimum": 1
            }))),
            may_embed_boolean_bounds(&model(json!({
                "properties": {"p": {"$schema": "http://json-schema.org/draft-07/schema#"}},
                "prefixItems": [{"$schema": "https://json-schema.org/draft/2019-09/schema"}]
            }))),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_is_a_whole_number_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": "number", "multipleOf": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            converted(TargetDialect::Draft04, json!({"type": "integer"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_stays_integer_from_draft_06() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> =
            vec![Ok(json!({"type": "integer"})); 4];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = [
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
        ]
        .map(|target: TargetDialect| converted(target, json!({"type": "integer"})))
        .to_vec();
        assert_eq!(expected, actual);
    }

    /// Deliberate, though before 3.0.4 `OpenAPI`'s `integer` rejects `1.0` as draft 4's does:
    /// DESIGN.md, *Conversions*, "`OpenAPI` 3.0 keeps `integer`".
    #[test]
    fn integer_stays_integer_in_openapi_30() {
        let schemas: [Value; 2] = [
            json!({"type": "integer"}),
            json!({"not": {"type": "integer"}}),
        ];
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> =
            schemas.iter().cloned().map(Ok).collect();
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = schemas
            .into_iter()
            .map(|schema: Value| converted(TargetDialect::OpenApi30, schema))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_without_integer_is_unchanged_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": ["number", "string"], "multipleOf": 0.5}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"type": ["number", "string"], "multipleOf": 0.5}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_among_types_is_number_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": ["string", "number", "null"], "multipleOf": 1}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"type": ["string", "integer", "null"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_beside_number_is_dropped_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Ok(json!({"type": ["number", "string"]}));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"type": ["integer", "number", "string"]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_keeps_a_whole_multiple_of_in_draft_04() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"type": "number", "multipleOf": 3})),
            Ok(json!({"type": "number", "multipleOf": 2.0})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft04,
                json!({"type": "integer", "multipleOf": 3}),
            ),
            converted(
                TargetDialect::Draft04,
                json!({"type": "integer", "multipleOf": 2.0}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_with_a_fractional_multiple_of_takes_the_least_common_multiple_in_draft_04() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"type": "number", "multipleOf": 1})),
            Ok(json!({"type": "number", "multipleOf": 3})),
            Ok(json!({"type": "number", "multipleOf": 3})),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = [0.5, 1.5, 0.3]
            .map(|multiple: f64| {
                converted(
                    TargetDialect::Draft04,
                    json!({"type": "integer", "multipleOf": multiple}),
                )
            })
            .to_vec();
        assert_eq!(expected, actual);
    }

    /// A `multipleOf` that is already a whole number rules out non-integers, so it stays as is
    /// when the least common multiple has no exact number.
    #[test]
    fn integer_with_a_whole_multiple_of_beyond_exact_digits_keeps_it_in_draft_04() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({"type": "number", "multipleOf": 1e300})),
            Ok(json!({
                "type": "number",
                "multipleOf": 1e300,
                "allOf": [{"minimum": 0}]
            })),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            converted(
                TargetDialect::Draft04,
                json!({"type": "integer", "multipleOf": 1e300}),
            ),
            converted(
                TargetDialect::Draft04,
                json!({"type": "integer", "multipleOf": 1e300, "allOf": [{"minimum": 0}]}),
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_with_no_place_for_whole_numbers_is_unrepresentable_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable(TargetDialect::Draft04, "type", "")]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"type": "integer", "multipleOf": "x", "allOf": {}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_in_subschemas_is_a_whole_number_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "properties": {"n": {"type": "number", "multipleOf": 1, "minimum": 0}},
            "not": {"type": "number", "multipleOf": 1},
            "definitions": {"I": {"type": "number", "multipleOf": 1}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "properties": {"n": {"type": "integer", "minimum": 0}},
                "not": {"type": "integer"},
                "$defs": {"I": {"type": "integer"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// A `$ref` sibling joins the `allOf` the `$ref` moved into.
    #[test]
    fn integer_beside_a_ref_is_a_whole_number_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "allOf": [{"$ref": "#/definitions/A"}],
            "type": "number",
            "multipleOf": 1,
            "definitions": {"A": {"minimum": 1}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({"$ref": "#/$defs/A", "type": "integer", "$defs": {"A": {"minimum": 1}}}),
        );
        assert_eq!(expected, actual);
    }

    /// An embedded draft-04 resource reads `integer` as draft 4 does, so it stays; one of
    /// draft 6 or later reads it as the model does.
    #[test]
    fn integer_in_an_embedded_resource_follows_its_draft_in_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "definitions": {
                "Four": {"$schema": SpecVersion::Draft04.schema_uri(), "id": "https://e.com/4", "type": "integer"},
                "Seven": {"id": "https://e.com/7", "type": "number", "multipleOf": 1}
            }
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = converted(
            TargetDialect::Draft04,
            json!({
                "$defs": {
                    "Four": {"$schema": SpecVersion::Draft04.schema_uri(), "$id": "https://e.com/4", "type": "integer"},
                    "Seven": {"$schema": SpecVersion::Draft07.schema_uri(), "$id": "https://e.com/7", "type": "integer"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// The rows of the issue: the model (2020-12) and the draft-04 document agree on every
    /// instance, `1.0` included, and the document passes its metaschema.
    #[test]
    fn integer_keeps_its_verdicts_in_draft_04() {
        let instances: [Value; 7] = [
            json!(1),
            json!(1.0),
            json!(1.5),
            json!("a"),
            json!(null),
            json!(1e2),
            json!(-0.0),
        ];
        let bodies: [Value; 5] = [
            json!({"type": "integer"}),
            json!({"type": ["integer", "string"]}),
            json!({"not": {"type": "integer"}}),
            json!({"type": "integer", "multipleOf": 0.5}),
            json!({"type": ["integer", "number"]}),
        ];
        let expected: Vec<Verdicts> = [
            vec![true, true, false, false, false, true, true],
            vec![true, true, false, true, false, true, true],
            vec![false, false, true, true, true, false, false],
            vec![true, true, false, false, false, true, true],
            vec![true, true, true, false, false, true, true],
        ]
        .map(|verdicts: Vec<bool>| Ok(([verdicts.clone(), verdicts], true)))
        .to_vec();
        let actual: Vec<Verdicts> = bodies
            .iter()
            .map(|body: &Value| verdicts(TargetDialect::Draft04, body, &instances))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_property_keeps_its_verdicts_in_draft_04() {
        let body: Value =
            json!({"type": "object", "properties": {"n": {"type": "integer", "minimum": 0}}});
        let instances: [Value; 4] = [
            json!({"n": 2}),
            json!({"n": 2.0}),
            json!({"n": 2.5}),
            json!({"n": -1.0}),
        ];
        let expected: Verdicts = Ok((
            [
                vec![true, true, false, false],
                vec![true, true, false, false],
            ],
            true,
        ));
        let actual: Verdicts = verdicts(TargetDialect::Draft04, &body, &instances);
        assert_eq!(expected, actual);
    }
}
