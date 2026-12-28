//! Derive macro for `ToJsonSchema`: the JSON Schema of a struct or enum as serde deserializes
//! it, from its shape and its `serde` and `json_schema` attributes.
//!
//! `json-schema-rs-reverse-core` reads the type and its attributes into a `TypeModel`; this
//! module emits the impls from the model and reads no attribute itself.

use json_schema_rs_reverse_core::codes;
use json_schema_rs_reverse_core::model::{
    Body, Bound, Constraints, Container, DefaultValue, Description, Doc, EnumKeys, EnumModel,
    EnumValue, ExtraKeywords, FieldModel, NewtypeModel, NumericLiteral, ObjectModel, Omitted,
    Positional, ReadsAbsent, Required, SchemaOf, StructTag, Tagging, TakenKeys, TypeModel, TypeRef,
    Validation, VariantClosure, VariantKeys, VariantModel, VariantReads, VariantShape, WrittenOnly,
};
use json_schema_rs_reverse_core::reader::read_model;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::ext::IdentExt;
use syn::visit::Visit;
use syn::{
    DeriveInput, Generics, Ident, LitStr, Result as SynResult, Type, Variant, WherePredicate,
};

/// Path of the library's run-time support for this derive (`FieldSpec`, the builders): an
/// import of `derive_support` at the top of the expansion, so each use is short.
fn support() -> TokenStream2 {
    quote! { __jsrs_support }
}

/// The generics of the impls: `generics` with the container's `#[json_schema(bound = "...")]`
/// predicates added, else the inferred ones (see [`inferred_bounds`]) of every model's `bounds`.
fn bounded_generics(generics: &Generics, bounds: &[&Bound]) -> Generics {
    let mut types: Vec<&TypeRef> = Vec::new();
    let mut explicit: Option<&Vec<WherePredicate>> = None;
    for bound in bounds {
        match bound {
            Bound::Explicit(predicates) => explicit = Some(predicates),
            Bound::Inferred(inferred) => types.extend(inferred),
        }
    }
    let predicates: Vec<WherePredicate> =
        explicit.map_or_else(|| inferred_bounds(generics, &types), Clone::clone);
    let mut generics: Generics = generics.clone();
    if !predicates.is_empty() {
        generics.make_where_clause().predicates.extend(predicates);
    }
    generics
}

/// `T: ToJsonSchema` for each type parameter of `generics` that `types` use, as `serde_derive`
/// bounds `T: Deserialize` (and schemars `T: JsonSchema`): a parameter only inside a
/// `PhantomData` is not bounded, and a path from a parameter (`T::Item`, `<T as Tr>::Item`) is
/// bounded whole, since its parameter need not implement the trait itself.
fn inferred_bounds(generics: &Generics, types: &[&TypeRef]) -> Vec<WherePredicate> {
    /// The bounded types found so far, in order and without repeats.
    struct Uses<'a> {
        params: Vec<&'a Ident>,
        bounded: Vec<Type>,
    }
    impl Uses<'_> {
        fn bound(&mut self, ty: Type) {
            let tokens: String = quote!(#ty).to_string();
            if !self
                .bounded
                .iter()
                .any(|bounded: &Type| quote!(#bounded).to_string() == tokens)
            {
                self.bounded.push(ty);
            }
        }

        /// Whether `ty` uses a type parameter at all.
        fn mentions_param(&self, ty: &Type) -> bool {
            let mut inner: Uses<'_> = Uses {
                params: self.params.clone(),
                bounded: Vec::new(),
            };
            inner.visit_type(ty);
            !inner.bounded.is_empty()
        }
    }
    impl<'ast> Visit<'ast> for Uses<'_> {
        fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
            if let Some(qself) = &ty.qself {
                if self.mentions_param(&qself.ty) {
                    self.bound(Type::Path(ty.clone()));
                }
                return;
            }
            let path: &syn::Path = &ty.path;
            if path.leading_colon.is_none()
                && let Some(first) = path.segments.first()
                && self.params.contains(&&first.ident)
            {
                self.bound(Type::Path(ty.clone()));
                return;
            }
            // `PhantomData<T>` is the same whatever `T` is, as serde_derive hardcodes it.
            if path
                .segments
                .last()
                .is_some_and(|segment: &syn::PathSegment| segment.ident == "PhantomData")
            {
                return;
            }
            syn::visit::visit_type_path(self, ty);
        }
    }
    let mut uses: Uses<'_> = Uses {
        params: generics
            .type_params()
            .map(|param: &syn::TypeParam| &param.ident)
            .collect(),
        bounded: Vec::new(),
    };
    if uses.params.is_empty() {
        return Vec::new();
    }
    for ty in types {
        uses.visit_type(ty);
    }
    uses.bounded
        .into_iter()
        .map(|ty: Type| syn::parse_quote!(#ty: __json_schema_rs::ToJsonSchema))
        .collect()
}

/// The `#[derive(ToJsonSchema)]` expansion, inside `const _: () = { ... };` with the library
/// imported as `__json_schema_rs` from its `#[json_schema(crate = "...")]` path (default
/// `::json_schema_rs`), as serde does for its own `crate` attribute: every path in the
/// expansion goes through that one import.
pub fn expand_to_json_schema(input: &DeriveInput) -> SynResult<TokenStream2> {
    #[cfg(feature = "source-equivalence")]
    ITEM_TEXT.set(quote! { #input }.to_string());
    let model: TypeModel = read_model(input)?;
    let krate: &syn::Path = &model.crate_path;
    let body: TokenStream2 = expand_body(&model);
    Ok(quote! {
        const _: () = {
            use #krate as __json_schema_rs;
            use #krate::reverse_code_gen::derive_support as __jsrs_support;
            #body
        };
    })
}

/// The impls of `model`'s type. When serde writes it in another shape than it reads
/// ([`TypeModel::written`]), each method has both and picks by the generator's contract.
fn expand_body(model: &TypeModel) -> TokenStream2 {
    let name: &Ident = model.ident;
    let (written, invalid): (Option<&TypeModel>, Option<&syn::Error>) = match &model.written {
        Some(Ok(written)) => (Some(written), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let generics: Generics = bounded_generics(
        model.generics,
        &[Some(&model.bound), written.map(|model| &model.bound)]
            .into_iter()
            .flatten()
            .collect::<Vec<&Bound>>(),
    );
    let read: Shape = type_shape(name, &model.body);
    if let Some(error) = invalid {
        return type_impl(
            name,
            &generics,
            invalid_written(name, &generics, read, error),
        );
    }
    match (read, written.map(|model| type_shape(name, &model.body))) {
        (Shape::Forwarded(ty), None) => {
            type_impl(name, &generics, forwarded_methods(name, &generics, ty))
        }
        (Shape::Named(read), None) => {
            type_impl(name, &generics, named_methods(name, &generics, read, false))
        }
        (Shape::Named(read), Some(Shape::Named(written))) => {
            let shape: NamedShape = by_contract(read, &written);
            type_impl(
                name,
                &generics,
                named_methods(name, &generics, shape, false),
            )
        }
        (read, Some(written)) => {
            let reads_as_other: bool = matches!(read, Shape::Forwarded(_));
            let methods = |shape: Shape| match shape {
                Shape::Forwarded(ty) => forwarded_methods(name, &generics, ty),
                Shape::Named(shape) => named_methods(name, &generics, shape, reads_as_other),
            };
            type_impl(
                name,
                &generics,
                methods_by_contract(methods(read), methods(written)),
            )
        }
    }
}

/// How a type's schema is made.
enum Shape<'a> {
    /// It is another type's.
    Forwarded(&'a Type),
    /// It has its own.
    Named(NamedShape<'a>),
}

/// The parts of a named type's impl that depend on its shape.
struct NamedShape<'a> {
    /// The container's annotations.
    container: &'a Container<'a>,
    /// Statements ending in the type's `JsonSchema`, which may use the generator `generator`.
    body: TokenStream2,
    /// The same under `#[serde(flatten)]`, when the type reads differently there (an externally
    /// tagged enum's unit variants, a newtype's field).
    flattened_body: Option<TokenStream2>,
    /// The `json_schema_flattened_keys` expression (the trait's default takes none).
    flattened_keys: Option<TokenStream2>,
    /// The `READS_ABSENT` item (the trait's default is `false`).
    reads_absent: Option<TokenStream2>,
}

/// The items of a type's `ToJsonSchema` impl.
struct Methods {
    /// The hidden inherent fns of a named type.
    inherent: TokenStream2,
    /// The `READS_ABSENT` item, if any.
    reads_absent: Option<TokenStream2>,
    /// The body of `json_schema`.
    schema: TokenStream2,
    /// The expression of `json_schema_root`.
    root: TokenStream2,
    /// The expression of `json_schema_with`.
    with: TokenStream2,
    /// The expression of `json_schema_flattened`.
    flattened: TokenStream2,
    /// The `json_schema_flattened_keys` method, if any.
    keys: TokenStream2,
    /// The expression of `schema_id`.
    schema_id: TokenStream2,
}

/// `written` under the serialize contract, else `read`: one expression when they are the same.
fn picked(read: TokenStream2, written: &TokenStream2, generator: &TokenStream2) -> TokenStream2 {
    if read.to_string() == written.to_string() {
        return read;
    }
    let support: TokenStream2 = support();
    quote! {
        if #support::writes(#generator) { #written } else { #read }
    }
}

/// The methods of a type of the shape `read` whose attributes have `error` only as serde writes
/// it: they report it under the serialize contract.
fn invalid_written(name: &Ident, generics: &Generics, read: Shape, error: &syn::Error) -> Methods {
    let support: TokenStream2 = support();
    let errors: Vec<TokenStream2> = error
        .clone()
        .into_iter()
        .map(|error: syn::Error| {
            let text: String = error.to_string();
            // Every error of the reader has a code.
            let (code, message): (u16, &str) = codes::split(&text).unwrap_or((0, &text));
            let code: String = format!("JSRS{code:05}");
            quote! { (#code, #message) }
        })
        .collect();
    let schema: TokenStream2 =
        quote! { #support::invalid_written::<Self>(generator, &[#(#errors),*]) };
    let generator: TokenStream2 = quote! { generator };
    match read {
        Shape::Named(read) => {
            let shape: NamedShape = NamedShape {
                body: picked(read.body, &schema, &generator),
                flattened_body: read
                    .flattened_body
                    .map(|body: TokenStream2| picked(body, &schema, &generator)),
                ..read
            };
            named_methods(name, generics, shape, false)
        }
        Shape::Forwarded(ty) => {
            let read: Methods = forwarded_methods(name, generics, ty);
            let root: TokenStream2 =
                quote! { #support::invalid_written_root::<Self>(generator, &[#(#errors),*]) };
            Methods {
                root: picked(read.root, &root, &quote! { &generator }),
                with: picked(read.with, &schema, &generator),
                flattened: picked(read.flattened, &schema, &generator),
                ..read
            }
        }
    }
}

/// One shape for a type that has a named one in both contracts. serde's keys and absent values
/// matter only when it reads.
fn by_contract<'a>(read: NamedShape<'a>, written: &NamedShape<'a>) -> NamedShape<'a> {
    let generator: TokenStream2 = quote! { generator };
    let body: TokenStream2 = as_written(read.container, read.body.clone());
    let flattened_body: Option<TokenStream2> =
        (read.flattened_body.is_some() || written.flattened_body.is_some()).then(|| {
            let flattened: &TokenStream2 = read.flattened_body.as_ref().unwrap_or(&read.body);
            picked(
                as_written(read.container, flattened.clone()),
                written.flattened_body.as_ref().unwrap_or(&written.body),
                &generator,
            )
        });
    NamedShape {
        // Its `written_as_other` is `false`: `body` has done its part.
        container: written.container,
        body: picked(body, &written.body, &generator),
        flattened_body,
        ..read
    }
}

/// The methods of a type that is another one in at least one contract.
fn methods_by_contract(read: Methods, written: Methods) -> Methods {
    let generator: TokenStream2 = quote! { generator };
    let (read_inherent, written_inherent) = (read.inherent, written.inherent);
    Methods {
        // At most one of them is a named type's.
        inherent: quote! { #read_inherent #written_inherent },
        root: picked(read.root, &written.root, &quote! { &generator }),
        with: picked(read.with, &written.with, &generator),
        flattened: picked(read.flattened, &written.flattened, &generator),
        ..read
    }
}

/// The shape of the type `name` with the model `body`.
fn type_shape<'a>(name: &Ident, body: &'a Body<'a>) -> Shape<'a> {
    Shape::Named(match body {
        Body::Forwarded(ty) => return Shape::Forwarded(ty),
        Body::Newtype(newtype) => newtype_shape(name, newtype),
        Body::ValueEnum {
            container,
            values,
            spec,
            tagged_when_buffered,
            keys,
        } => {
            let buffered: Option<&EnumModel> = tagged_when_buffered.then_some(spec);
            value_enum_shape(container, values, (spec, buffered), keys)
        }
        Body::Enum {
            container,
            spec,
            keys,
        } => enum_shape(container, spec, keys),
        Body::Repr {
            container,
            variants,
        } => repr_shape(container, variants),
        Body::Object {
            container,
            spec,
            keys,
        } => object_shape(container, spec, keys.as_ref()),
        Body::Tuple {
            container,
            items,
            required,
            omitted,
        } => tuple_shape(container, items, *required, omitted),
        // A unit struct deserializes from `null` (and, from a buffered copy, from an empty
        // object or array).
        Body::Unit { container } => {
            let support: TokenStream2 = support();
            let schema: TokenStream2 = quote! {
                #support::unit_struct_schema(generator)
            };
            plain_shape(container, &schema, None)
        }
    })
}

/// The shape of a type whose schema `schema` is the same under `#[serde(flatten)]`, but for its
/// annotations.
fn plain_shape<'a>(
    container: &'a Container<'a>,
    schema: &TokenStream2,
    flattened_keys: Option<TokenStream2>,
) -> NamedShape<'a> {
    NamedShape {
        container,
        body: with_container(container, schema, Use::Value),
        flattened_body: (!container.extras.flattens_alike())
            .then(|| with_container(container, schema, Use::Flattened)),
        flattened_keys,
        reads_absent: None,
    }
}

/// The shape of a struct with named fields.
fn object_shape<'a>(
    container: &'a Container<'a>,
    spec: &ObjectModel,
    keys: Option<&TakenKeys>,
) -> NamedShape<'a> {
    let support: TokenStream2 = support();
    let spec: TokenStream2 = object_spec(spec);
    let flattened_keys: TokenStream2 = keys.map_or_else(
        || {
            quote! {
                #support::object_flattened_keys(
                    visiting,
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    const { &#spec },
                )
            }
        },
        flattened_keys_literal,
    );
    let schema: TokenStream2 = quote! {
        #support::object_schema(generator, const { &#spec })
    };
    plain_shape(container, &schema, Some(flattened_keys))
}

/// The shape of a tuple struct.
fn tuple_shape<'a>(
    container: &'a Container<'a>,
    items: &[&Type],
    required: usize,
    omitted: &[bool],
) -> NamedShape<'a> {
    let support: TokenStream2 = support();
    let items: TokenStream2 = quote! {
        const { &[#(#support::SchemaRef::Static(<#items as __json_schema_rs::ToJsonSchema>::json_schema_with)),*] }
    };
    let schema: TokenStream2 = if omitted.is_empty() {
        quote! {
            #support::tuple_schema(
                generator,
                #items,
                #required,
            )
        }
    } else {
        quote! {
            #support::omitting_tuple_schema(generator, #items, &[#(#omitted),*])
        }
    };
    plain_shape(container, &schema, None)
}

/// The shape of an enum with `#[json_schema(repr)]`.
fn repr_shape<'a>(container: &'a Container<'a>, variants: &[&Variant]) -> NamedShape<'a> {
    let support: TokenStream2 = support();
    let spec: TokenStream2 =
        container_spec(container).unwrap_or_else(|| quote! { #support::ContainerSpec::NONE });
    let names = variants.iter().map(|variant: &&Variant| &variant.ident);
    let schema_expr: TokenStream2 = quote! {
        #support::repr_enum_schema(
            const { &#spec },
            const { &[#(Self::#names as i128),*] },
        )
    };
    let body: TokenStream2 = with_transform(container, schema_expr.clone(), Use::Value);
    let flattened_body: Option<TokenStream2> = (!container.extras.flattens_alike())
        .then(|| with_transform(container, schema_expr, Use::Flattened));
    NamedShape {
        container,
        body,
        flattened_body,
        flattened_keys: None,
        reads_absent: None,
    }
}

/// The constant `ContainerSpec` expression of `container`'s annotations, or `None` when it has
/// none.
fn container_spec(container: &Container) -> Option<TokenStream2> {
    let support: TokenStream2 = support();
    let optional_str = |value: Option<&String>| -> Option<TokenStream2> {
        value.map(|v| {
            let lit = LitStr::new(v, proc_macro2::Span::call_site());
            quote! { Some(#lit) }
        })
    };
    let title: Option<TokenStream2> = optional_str(container.title.as_ref());
    let comment: Option<TokenStream2> = optional_str(container.comment.as_ref());
    let id: Option<TokenStream2> = optional_str(container.id.as_ref());
    let description: Option<TokenStream2> = match &container.description {
        Description::Attribute(lit) => Some(quote! { &[#lit] }),
        Description::Docs(exprs) if exprs.is_empty() => None,
        Description::Docs(exprs) => Some(quote! { &[#(#exprs),*] }),
    };
    if title.is_none() && comment.is_none() && id.is_none() && description.is_none() {
        return None;
    }
    let fields: Vec<TokenStream2> = set_fields(vec![
        ("title", title),
        ("description", description),
        ("comment", comment),
        ("id", id),
    ]);
    // With every field set, `..NONE` would be a needless struct update in the user's crate.
    let rest: Option<TokenStream2> =
        (fields.len() < 4).then(|| quote! { ..#support::ContainerSpec::NONE });
    Some(quote! {
        #support::ContainerSpec { #(#fields)* #rest }
    })
}

/// A constant `FlattenedKeys` of the keys a type takes out of its parent's map (see
/// [`TakenKeys`]), with no nested enum.
fn flattened_keys_literal(taken: &TakenKeys) -> TokenStream2 {
    let support: TokenStream2 = support();
    let TakenKeys {
        keys,
        alias_groups,
        first_only,
        adjacent,
        denies,
    } = taken;
    let content: TokenStream2 = adjacent.as_ref().map_or_else(
        || quote! { ::core::option::Option::None },
        |adjacent| {
            let (tag, content, tags, any_tag) = (
                &adjacent.tag,
                &adjacent.content,
                &adjacent.tags,
                adjacent.any_tag,
            );
            quote! {
                ::core::option::Option::Some(#support::AdjacentContent {
                    key: #content,
                    tag: #tag,
                    tags: &[#(#tags),*],
                    any_tag: #any_tag,
                })
            }
        },
    );
    let alias_groups: Vec<TokenStream2> = alias_groups
        .iter()
        .map(|names: &Vec<LitStr>| quote! { &[#(#names),*] })
        .collect();
    quote! {
        #support::FlattenedKeys {
            keys: &[#(#keys),*],
            alias_groups: &[#(#alias_groups),*],
            first_only: #first_only,
            content: #content,
            nested: ::std::vec::Vec::new(),
            denies: #denies,
            closed: false,
            reads_unnamed: false,
            lenient: false,
            strict: ::std::collections::BTreeSet::new(),
            optional: false,
            endless: false,
        }
    }
}

/// A constant expression of the library's `NumberLiteral` for `literal`, which converts to a
/// `serde_json::Number` at run time (`None` for a float that is not finite).
fn number_literal_tokens(literal: NumericLiteral) -> TokenStream2 {
    let support: TokenStream2 = support();
    match literal {
        NumericLiteral::Unsigned(n) => {
            let lit = proc_macro2::Literal::u64_suffixed(n);
            quote! { #support::NumberLiteral::Unsigned(#lit) }
        }
        NumericLiteral::Signed(i64::MIN) => {
            quote! { #support::NumberLiteral::Signed(i64::MIN) }
        }
        NumericLiteral::Signed(n) => {
            let lit = proc_macro2::Literal::i64_suffixed(n.abs());
            if n < 0 {
                quote! { #support::NumberLiteral::Signed(-#lit) }
            } else {
                quote! { #support::NumberLiteral::Signed(#lit) }
            }
        }
        NumericLiteral::Float(f) => {
            let lit = proc_macro2::Literal::f64_suffixed(f.abs());
            if f.is_sign_negative() {
                quote! { #support::NumberLiteral::Float(-#lit) }
            } else {
                quote! { #support::NumberLiteral::Float(#lit) }
            }
        }
    }
}

/// A constant `u64` expression.
fn u64_tokens(value: u64) -> TokenStream2 {
    let lit = proc_macro2::Literal::u64_unsuffixed(value);
    quote! { #lit }
}

/// The `Validation` of what `validator` and `garde` rules say of a field.
fn validation_tokens(validation: &Validation) -> TokenStream2 {
    let support: TokenStream2 = support();
    let some = |value: Option<TokenStream2>| value.map(|value| quote! { Some(#value) });
    let levels = validation.levels.iter().map(|level: &Constraints| {
        let (patterns, formats): (&[String], &[&str]) = (&level.patterns, level.formats);
        let set: Vec<TokenStream2> = set_fields(vec![
            ("minimum", some(level.minimum.map(number_literal_tokens))),
            ("maximum", some(level.maximum.map(number_literal_tokens))),
            (
                "exclusive_minimum",
                some(level.exclusive_minimum.map(number_literal_tokens)),
            ),
            (
                "exclusive_maximum",
                some(level.exclusive_maximum.map(number_literal_tokens)),
            ),
            ("min_length", some(level.min_length.map(u64_tokens))),
            ("max_length", some(level.max_length.map(u64_tokens))),
            ("min_items", some(level.min_items.map(u64_tokens))),
            ("max_items", some(level.max_items.map(u64_tokens))),
            ("min_properties", some(level.min_properties.map(u64_tokens))),
            ("max_properties", some(level.max_properties.map(u64_tokens))),
            (
                "patterns",
                (!patterns.is_empty()).then(|| quote! { &[#(#patterns),*] }),
            ),
            (
                "excluded",
                some(level.excluded.as_ref().map(|pattern| quote! { #pattern })),
            ),
            (
                "formats",
                (!formats.is_empty()).then(|| quote! { &[#(#formats),*] }),
            ),
        ]);
        quote! { #support::Constraints { #(#set)* ..#support::Constraints::NONE } }
    });
    let required: bool = validation.required;
    quote! {
        #support::Validation { required: #required, levels: &[#(#levels),*] }
    }
}

/// The `key: value,` field initializers of the `(key, value)` pairs that have a value, for a
/// struct expression that takes the rest from a base.
fn set_fields(fields: Vec<(&str, Option<TokenStream2>)>) -> Vec<TokenStream2> {
    fields
        .into_iter()
        .filter_map(|(key, value)| {
            value.map(|value: TokenStream2| {
                let key: Ident = Ident::new(key, proc_macro2::Span::call_site());
                quote! { #key: #value, }
            })
        })
        .collect()
}

/// A constant expression of the library's `DefaultLiteral`.
fn default_literal(default: &DefaultValue) -> TokenStream2 {
    let support: TokenStream2 = support();
    match default {
        DefaultValue::String(lit) => quote! { #support::DefaultLiteral::String(#lit) },
        DefaultValue::Bool(lit) => quote! { #support::DefaultLiteral::Bool(#lit) },
        DefaultValue::Number(number) => {
            let number: TokenStream2 = number_literal_tokens(*number);
            quote! { #support::DefaultLiteral::Number(#number) }
        }
    }
}

/// The constant `ObjectSpec` expression of the named fields of a struct or struct variant.
fn object_spec(object: &ObjectModel) -> TokenStream2 {
    let support: TokenStream2 = support();
    let label: &str = &object.label;
    let written = object.written.iter().map(|written: &WrittenOnly| {
        let (key, kind): (LitStr, TokenStream2) = match written {
            WrittenOnly::Key(key) => (key.clone(), quote! { Key }),
            WrittenOnly::Unknown => (
                LitStr::new("", proc_macro2::Span::call_site()),
                quote! { Unknown },
            ),
        };
        quote! {
            #support::FieldSpec {
                key: #key,
                written_only: ::core::option::Option::Some(#support::WrittenOnly::#kind),
                ..#support::FieldSpec::BLANK
            }
        }
    });
    let tag = object.tag.iter().map(|tag: &StructTag| {
        let (key, name): (&LitStr, &LitStr) = (&tag.key, &tag.name);
        quote! {
            #support::FieldSpec {
                key: #key,
                constant: ::core::option::Option::Some(#name),
                ..#support::FieldSpec::BLANK
            }
        }
    });
    let field_specs: Vec<TokenStream2> = tag
        .chain(object.fields.iter().map(field_spec))
        .chain(written)
        .collect();
    let flattens: Vec<TokenStream2> = object
        .flattens
        .iter()
        .map(|flatten| {
            let (field_name, ty): (&str, &Type) = (&flatten.field, &flatten.ty);
            let schema: TokenStream2 = if flatten.omitted {
                quote! { #support::omitted_flattened::<#ty> }
            } else {
                quote! { <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened }
            };
            quote! {
                #support::FlattenSpec {
                    field: #field_name,
                    schema: #support::SchemaRef::Static(#schema),
                    keys: #support::KeysRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys),
                }
            }
        })
        .collect();
    let denies: bool = object.denies;
    quote! {
        #support::ObjectSpec {
            name: #label,
            fields: &[#(#field_specs),*],
            flattens: &[#(#flattens),*],
            denies: #denies,
        }
    }
}

/// The `TransformFn` of a field's `#[json_schema(transform = expr)]`.
fn transform_fn(expr: &syn::Expr) -> TokenStream2 {
    let support: TokenStream2 = support();
    quote! {
        (|
            __json_schema_rs_generator: &mut __json_schema_rs::SchemaGenerator,
            __json_schema_rs_schema: __json_schema_rs::JsonSchema,
        | -> __json_schema_rs::JsonSchema {
            #support::transformed(
                __json_schema_rs_generator,
                __json_schema_rs_schema,
                &mut (#expr),
            )
        }) as #support::TransformFn
    }
}

/// The constant `FieldSpec` expression of one (non-flattened) named field.
fn field_spec(field: &FieldModel) -> TokenStream2 {
    let support: TokenStream2 = support();
    let key_lit: &LitStr = &field.key;
    let aliases: &[LitStr] = &field.aliases;
    let schema_fn: TokenStream2 = match &field.schema {
        SchemaOf::Function(path) => quote! { #path },
        SchemaOf::Type(schema_ty) => {
            let schema_ty: &Type = schema_ty;
            quote! { <#schema_ty as __json_schema_rs::ToJsonSchema>::json_schema_with }
        }
    };
    let required: TokenStream2 = match &field.required {
        Required::Const(required) => quote! { #required },
        Required::UnlessReadsAbsent(ty) => {
            quote! { !<#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT }
        }
    };
    let Positional {
        stripped_option,
        serde_default,
    } = field.positional;
    let positional: TokenStream2 = quote! {
        #support::Positional {
            stripped_option: #stripped_option,
            serde_default: #serde_default,
        }
    };
    let doc: Vec<TokenStream2> = field
        .doc
        .iter()
        .map(|doc: &Doc| match doc {
            Doc::Lit(lit) => quote! { #lit },
            Doc::Expr(expr) => quote! { #expr },
        })
        .collect();
    let some = |value: Option<TokenStream2>| value.map(|value| quote! { Some(#value) });
    let set: Vec<TokenStream2> = set_fields(vec![
        (
            "aliases",
            (!aliases.is_empty()).then(|| quote! { &[#(#aliases),*] }),
        ),
        (
            "omitted",
            match field.omitted {
                Omitted::Never => None,
                Omitted::Sometimes => Some(quote! { #support::Omitted::Sometimes }),
                Omitted::WhenNone => Some(quote! { #support::Omitted::WhenNone }),
            },
        ),
        (
            "explicit_option",
            field.explicit_option.then(|| quote! { true }),
        ),
        ("doc", (!doc.is_empty()).then(|| quote! { &[#(#doc),*] })),
        ("minimum", some(field.minimum.map(number_literal_tokens))),
        ("maximum", some(field.maximum.map(number_literal_tokens))),
        (
            "exclusive_minimum",
            some(field.exclusive_minimum.map(number_literal_tokens)),
        ),
        (
            "exclusive_maximum",
            some(field.exclusive_maximum.map(number_literal_tokens)),
        ),
        (
            "multiple_of",
            some(field.multiple_of.map(number_literal_tokens)),
        ),
        ("min_items", some(field.min_items.map(u64_tokens))),
        ("max_items", some(field.max_items.map(u64_tokens))),
        ("unique_items", field.unique_items.then(|| quote! { true })),
        ("min_length", some(field.min_length.map(u64_tokens))),
        ("max_length", some(field.max_length.map(u64_tokens))),
        (
            "pattern",
            some(field.pattern.as_ref().map(|lit: &LitStr| quote! { #lit })),
        ),
        ("deprecated", field.deprecated.then(|| quote! { true })),
        ("default", some(field.default.as_ref().map(default_literal))),
        ("extras", some(extras(&field.extras, Use::Value))),
        (
            "transform",
            some(field.transform.as_ref().map(transform_fn)),
        ),
        (
            "validation",
            some(field.validation.as_ref().map(validation_tokens)),
        ),
    ]);
    quote! {
        #support::FieldSpec {
            key: #key_lit,
            schema: #support::SchemaRef::Static(#schema_fn),
            required: #required,
            positional: #positional,
            #(#set)*
            ..#support::FieldSpec::BLANK
        }
    }
}

/// The shape of a newtype (`struct Name(T);`) or a `transparent` struct: `T`'s
/// schema with the container's constraint keywords and annotations. The newtype is a named
/// type, in `$defs` like a struct. serde reads an absent key as the field's type does only for
/// a `transparent` struct: a newtype struct is an error there.
fn newtype_shape<'a>(name: &Ident, newtype: &'a NewtypeModel<'a>) -> NamedShape<'a> {
    let ty: &Type = newtype.ty;
    let support: TokenStream2 = support();
    let some = |value: Option<TokenStream2>| value.map(|value| quote! { Some(#value) });
    let set: Vec<TokenStream2> = set_fields(vec![
        ("container", container_spec(&newtype.container)),
        ("minimum", some(newtype.minimum.map(number_literal_tokens))),
        ("maximum", some(newtype.maximum.map(number_literal_tokens))),
        (
            "exclusive_minimum",
            some(newtype.exclusive_minimum.map(number_literal_tokens)),
        ),
        (
            "exclusive_maximum",
            some(newtype.exclusive_maximum.map(number_literal_tokens)),
        ),
        (
            "multiple_of",
            some(newtype.multiple_of.map(number_literal_tokens)),
        ),
        ("min_length", some(newtype.min_length.map(u64_tokens))),
        ("max_length", some(newtype.max_length.map(u64_tokens))),
        (
            "pattern",
            some(newtype.pattern.as_ref().map(|p: &String| {
                let lit = LitStr::new(p, name.span());
                quote! { #lit }
            })),
        ),
        (
            "validation",
            some(newtype.validation.as_ref().map(validation_tokens)),
        ),
    ]);
    let spec: TokenStream2 = quote! {
        const { &#support::NewtypeSpec { #(#set)* ..#support::NewtypeSpec::NONE } }
    };
    let body: TokenStream2 = with_transform(
        &newtype.container,
        quote! {
            #support::newtype_schema(
                generator,
                #spec,
                #support::SchemaRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_with),
            )
        },
        Use::Value,
    );
    // serde reads a newtype (or a transparent struct) under `#[serde(flatten)]` as its field, so
    // it has the field's flattened schema, with the annotations only.
    let flattened_body: TokenStream2 = with_transform(
        &newtype.container,
        quote! {
            #support::newtype_flattened(
                generator,
                #spec,
                #support::SchemaRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened),
            )
        },
        Use::Flattened,
    );
    // A newtype that holds itself ends the walk there.
    let flattened_keys: TokenStream2 = quote! {
        #support::newtype_flattened_keys(
            visiting,
            <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
            #support::KeysRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys),
        )
    };
    NamedShape {
        container: &newtype.container,
        body,
        flattened_body: Some(flattened_body),
        flattened_keys: Some(flattened_keys),
        reads_absent: newtype.transparent.then(|| reads_absent_const(ty)),
    }
}

/// `schema_expr` (a `JsonSchema` expression) with the container's `$id`, `title`,
/// `description` (or doc comments) and `comment` on top: each one set replaces what the schema
/// has. The rest of its attributes follow (see [`with_transform`]).
fn with_container(container: &Container, schema_expr: &TokenStream2, used: Use) -> TokenStream2 {
    let annotated: TokenStream2 = match container_spec(container) {
        None => schema_expr.clone(),
        Some(spec) => {
            let support: TokenStream2 = support();
            quote! {
                #support::ContainerSpec::apply(const { &#spec }, #schema_expr)
            }
        }
    };
    with_transform(container, annotated, used)
}

/// Where a type's schema is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// As a value of its own.
    Value,
    /// Under `#[serde(flatten)]`, or as the payload of an internally tagged variant: a part of
    /// an object, which the type's `deprecated` and `examples` do not describe.
    Flattened,
}

/// The `Extras` expression of `extras` for the use `used`, or `None` when they set nothing there.
fn extras(extras: &ExtraKeywords, used: Use) -> Option<TokenStream2> {
    let whole: bool = used == Use::Value;
    let deprecated: bool = extras.deprecated && whole;
    let examples: &[TokenStream2] = if whole { &extras.examples } else { &[] };
    if !deprecated && examples.is_empty() && extras.extend.is_empty() {
        return None;
    }
    let support: TokenStream2 = support();
    let extend = extras.extend.iter().map(|(key, value)| {
        quote! { (::std::string::String::from(#key), ::serde_json::json!(#value)) }
    });
    Some(quote! {
        #support::Extras::Built(|| #support::ExtraKeywords {
            deprecated: #deprecated,
            examples: ::std::vec![#(::serde_json::json!(#examples)),*],
            extend: ::std::vec![#(#extend),*],
        })
    })
}

/// `schema_expr` (a `JsonSchema` expression, `generator` in scope) with the container's
/// `deprecated`, `example` and `extend` on top, then rewritten by its
/// `#[json_schema(transform = expr)]`; unchanged without them.
fn with_transform(container: &Container, schema_expr: TokenStream2, used: Use) -> TokenStream2 {
    let schema_expr: TokenStream2 = match extras(&container.extras, used) {
        None => schema_expr,
        Some(extras) => {
            let support: TokenStream2 = support();
            quote! {
                {
                    let __json_schema_rs_schema: __json_schema_rs::JsonSchema = #schema_expr;
                    #support::annotated(generator, __json_schema_rs_schema, #extras)
                }
            }
        }
    };
    match &container.transform {
        None => schema_expr,
        Some(expr) => {
            let support: TokenStream2 = support();
            quote! {
                {
                    let __json_schema_rs_schema: __json_schema_rs::JsonSchema = #schema_expr;
                    #support::transformed(generator, __json_schema_rs_schema, &mut (#expr))
                }
            }
        }
    }
}

/// The `READS_ABSENT` of a type serde reads as `ty`.
fn reads_absent_const(ty: &Type) -> TokenStream2 {
    quote! {
        const READS_ABSENT: bool = <#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT;
    }
}

/// The methods of a type serde reads (or writes) as another type `ty`: every item is `ty`'s, so the type
/// has exactly `ty`'s schema and shares its `$defs` entry. Only a type that holds itself with no
/// named type on the way has an entry of its own (`derive_support::forwarded_schema`).
fn forwarded_methods(name: &Ident, generics: &Generics, ty: &Type) -> Methods {
    let support: TokenStream2 = support();
    let name_expr: TokenStream2 = preferred_name(name, generics, None);
    Methods {
        inherent: TokenStream2::new(),
        reads_absent: Some(reads_absent_const(ty)),
        schema: quote! { #support::standalone_schema::<#ty>() },
        root: quote! { <#ty as __json_schema_rs::ToJsonSchema>::json_schema_root(generator) },
        with: quote! { #support::forwarded_schema::<Self, #ty>(generator, #name_expr) },
        flattened: quote! { #support::forwarded_flattened::<Self, #ty>(generator) },
        keys: quote! {
            fn json_schema_flattened_keys(
                visiting: &mut #support::KeyWalk,
            ) -> #support::FlattenedKeys {
                #support::forwarded_flattened_keys::<Self, #ty>(visiting)
            }
        },
        schema_id: quote! { <#ty as __json_schema_rs::ToJsonSchema>::schema_id() },
    }
}

/// `root`, the body of `json_schema_root` (an expression of its `generator`), as is: the
/// source-equivalence check is off.
#[cfg(not(feature = "source-equivalence"))]
fn checked_root(_name: &Ident, root: TokenStream2) -> TokenStream2 {
    root
}

/// `root`, the body of `json_schema_root` (an expression of its `generator`), checked against
/// the document `from_rust` builds from the text of the file that declares `name`
/// (`derive_support::equivalence`). Outside a compiler run (the macro's unit tests) it is
/// `root` as is.
#[cfg(feature = "source-equivalence")]
fn checked_root(name: &Ident, root: TokenStream2) -> TokenStream2 {
    let Some(site) = equivalence_site(name) else {
        return root;
    };
    let support: TokenStream2 = support();
    quote! {
        #support::equivalence::checked_root(
            generator,
            #site,
            ::core::any::type_name::<Self>(),
            |generator: __json_schema_rs::SchemaGenerator| #root,
        )
    }
}

/// Nothing: the source-equivalence check is off.
#[cfg(not(feature = "source-equivalence"))]
fn declare_site(_name: &Ident) -> TokenStream2 {
    TokenStream2::new()
}

/// The statement that tells the source-equivalence check where the type `name` is declared, so
/// the roots that reach it can read it when a macro writes it.
#[cfg(feature = "source-equivalence")]
fn declare_site(name: &Ident) -> TokenStream2 {
    equivalence_site(name).map_or_else(TokenStream2::new, |site: TokenStream2| {
        let support: TokenStream2 = support();
        quote! {
            #support::equivalence::declare(#site, ::core::any::type_name::<Self>());
        }
    })
}

#[cfg(feature = "source-equivalence")]
thread_local! {
    /// The text of the item being expanded ([`expand_to_json_schema`] sets it): the check needs the whole
    /// item where the emitter has only its model.
    static ITEM_TEXT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The `equivalence::Site` of the type `name`, an expression; `None` outside a compiler run.
#[cfg(feature = "source-equivalence")]
fn equivalence_site(name: &Ident) -> Option<TokenStream2> {
    if !proc_macro::is_available() {
        return None;
    }
    let support: TokenStream2 = support();
    let span: proc_macro::Span = name.span().unwrap();
    let text: TokenStream2 = span
        .local_file()
        .and_then(|path: std::path::PathBuf| std::path::absolute(path).ok())
        .filter(|path: &std::path::PathBuf| path.is_file())
        .map_or_else(
            || quote! { "" },
            |path: std::path::PathBuf| {
                let path: LitStr = LitStr::new(&path.to_string_lossy(), name.span());
                quote! { ::core::include_str!(#path) }
            },
        );
    let file: LitStr = LitStr::new(&span.file(), name.span());
    let line: usize = span.line();
    let column: usize = span.column();
    let item: LitStr = ITEM_TEXT.with_borrow(|text: &String| LitStr::new(text, name.span()));
    // `line!()` and `column!()` give the outermost macro call the item comes from.
    Some(quote! {
        &#support::equivalence::Site {
            file: #file,
            text: #text,
            line: #line,
            column: #column,
            module_path: ::core::module_path!(),
            item: #item,
            call: (::core::line!(), ::core::column!()),
        }
    })
}

/// Whether each instantiation of a type with `generics` is a type of its own to the generator:
/// it has a type or const parameter. Lifetimes do not count, since serde reads every lifetime
/// alike.
fn per_instantiation(generics: &Generics) -> bool {
    generics.type_params().next().is_some() || generics.const_params().next().is_some()
}

/// The preferred `$defs` key of the type `name` with `generics`, as a `DefinitionName`
/// expression: its name without `r#`, or for each instantiation of a generic one its name with
/// its arguments (`derive_support::generic_name`), so `Page<u8>` and `Page<String>` get keys of
/// their own. The generic name is built only when a definition is first added. `rename` (the
/// container's `#[json_schema(rename = "...")]`) replaces the type's own name.
fn preferred_name(name: &Ident, generics: &Generics, rename: Option<&str>) -> TokenStream2 {
    if per_instantiation(generics) {
        let support: TokenStream2 = support();
        let generic_name: TokenStream2 = rename.map_or_else(
            || quote! { #support::generic_name(::core::any::type_name::<Self>()) },
            |rename: &str| {
                quote! {
                    #support::renamed_generic_name(#rename, ::core::any::type_name::<Self>())
                }
            },
        );
        quote! { #support::LazyName(|| #generic_name) }
    } else {
        let own: String = name.unraw().to_string();
        let name_lit: LitStr = LitStr::new(rename.unwrap_or(&own), name.span());
        quote! { #name_lit }
    }
}

/// `body`, whose schema stays open when serde writes the type as another one.
fn as_written(container: &Container, body: TokenStream2) -> TokenStream2 {
    if !container.written_as_other {
        return body;
    }
    let support: TokenStream2 = support();
    quote! {
        #support::left_open(generator, |generator: &mut __json_schema_rs::SchemaGenerator| {
            #body
        })
    }
}

/// The methods of a named type (derived struct or enum) of the shape `shape`.
///
/// The body lives in a hidden inherent fn so it is written once: `json_schema_with` registers
/// it in the generator's `$defs` and returns a `$ref`; `json_schema` builds it as the root
/// through `json_schema_root` (the generator adds `$schema`); `json_schema_flattened` inlines it
/// (without `$id`) for `#[serde(flatten)]`, or inlines the shape's flattened body. The type's
/// identity in the generator is its full path (`module_path!()` expands where the type is
/// defined), so same-name types from different modules get separate `$defs` entries.
///
/// A type with `id` is its own schema resource, built through the generator's resource
/// methods so it carries the `$defs` its refs need and refers to itself as `#`. One with
/// `inline` is written where it is used, with no `$defs` entry.
fn named_methods(
    name: &Ident,
    generics: &Generics,
    shape: NamedShape,
    reads_as_other: bool,
) -> Methods {
    let support: TokenStream2 = support();
    let NamedShape {
        container,
        body,
        flattened_body,
        flattened_keys,
        reads_absent,
    } = shape;
    let body: TokenStream2 = as_written(container, body);
    let flattened_body: Option<TokenStream2> =
        flattened_body.map(|body: TokenStream2| as_written(container, body));
    let name_expr: TokenStream2 = preferred_name(name, generics, container.rename.as_deref());
    let resource_id: TokenStream2 = container.id.as_deref().map_or_else(
        || quote! { None },
        |id: &str| {
            let id_lit: LitStr = LitStr::new(id, name.span());
            quote! { Some(#id_lit) }
        },
    );
    let (flattened_fn, flattened_path): (TokenStream2, TokenStream2) = match flattened_body {
        Some(flattened_body) => (
            quote! {
                #[doc(hidden)]
                fn __json_schema_rs_flattened_body(
                    generator: &mut __json_schema_rs::SchemaGenerator,
                ) -> __json_schema_rs::JsonSchema {
                    #flattened_body
                }
            },
            quote! { Self::__json_schema_rs_flattened_body },
        ),
        None => (quote! {}, quote! { Self::__json_schema_rs_body }),
    };
    let schema_id: TokenStream2 = if per_instantiation(generics) {
        quote! { ::core::any::type_name::<Self>() }
    } else {
        let name_lit: LitStr = LitStr::new(&name.to_string(), name.span());
        quote! { ::core::concat!(::core::module_path!(), "::", #name_lit) }
    };
    let id: TokenStream2 = if reads_as_other {
        schema_id.clone()
    } else {
        quote! { <Self as __json_schema_rs::ToJsonSchema>::schema_id() }
    };
    let (with, flattened): (TokenStream2, TokenStream2) =
        use_calls(container.inline, &id, &name_expr, &resource_id);
    Methods {
        inherent: quote! {
            #[doc(hidden)]
            fn __json_schema_rs_body(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #body
            }

            #flattened_fn
        },
        reads_absent,
        schema: quote! { #support::root_json_schema::<Self>() },
        root: quote! {
            #support::named_root(
                generator,
                #id,
                #name_expr,
                #resource_id,
                Self::__json_schema_rs_body,
            )
        },
        with,
        flattened: quote! {
            #flattened(
                generator,
                #id,
                #name_expr,
                #flattened_path,
                <Self as __json_schema_rs::ToJsonSchema>::json_schema_with,
            )
        },
        keys: flattened_keys_fn(flattened_keys.as_ref()),
        schema_id,
    }
}

/// The impls of the type `name` with the items `methods`.
fn type_impl(name: &Ident, generics: &Generics, methods: Methods) -> TokenStream2 {
    let Methods {
        inherent,
        reads_absent,
        schema,
        root,
        with,
        flattened,
        keys,
        schema_id,
    } = methods;
    let declare: TokenStream2 = declare_site(name);
    let root: TokenStream2 = checked_root(name, root);
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let inherent: Option<TokenStream2> = (!inherent.is_empty()).then(|| {
        // A deprecated type is still described, as serde's derive reads and writes it.
        quote! {
            #[allow(deprecated)]
            impl #impl_generics #name #ty_generics #where_clause {
                #inherent
            }
        }
    });
    quote! {
        #inherent

        #[allow(deprecated)]
        impl #impl_generics __json_schema_rs::ToJsonSchema for #name #ty_generics #where_clause {
            #reads_absent

            fn json_schema() -> __json_schema_rs::ReverseCodeGenResult {
                #schema
            }

            fn json_schema_root(
                generator: __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::GeneratedSchemaResult {
                #root
            }

            fn json_schema_with(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #declare
                #with
            }

            fn json_schema_flattened(
                generator: &mut __json_schema_rs::SchemaGenerator,
            ) -> __json_schema_rs::JsonSchema {
                #declare
                #flattened
            }

            #keys

            fn schema_id() -> &'static str {
                #schema_id
            }
        }
    }
}

/// How a use of a named type gets its schema: the `json_schema_with` expression, and the function
/// `json_schema_flattened` calls. Written in place when `inline`, else a `$defs` entry.
fn use_calls(
    inline: bool,
    id: &TokenStream2,
    name_expr: &TokenStream2,
    resource_id: &TokenStream2,
) -> (TokenStream2, TokenStream2) {
    let support: TokenStream2 = support();
    if inline {
        (
            quote! {
                #support::inlined_schema(
                    generator,
                    #id,
                    #name_expr,
                    Self::__json_schema_rs_body,
                )
            },
            quote! { #support::inlined_flattened },
        )
    } else {
        (
            quote! {
                #support::named_schema(
                    generator,
                    #id,
                    #name_expr,
                    #resource_id,
                    Self::__json_schema_rs_body,
                )
            },
            quote! { #support::named_flattened },
        )
    }
}

/// The `json_schema_flattened_keys` method returning `flattened_keys` (statements ending in the
/// keys, which may use `visiting`), or nothing, leaving the trait's default, for `None`.
fn flattened_keys_fn(flattened_keys: Option<&TokenStream2>) -> TokenStream2 {
    let support: TokenStream2 = support();
    flattened_keys.map_or_else(TokenStream2::new, |keys| {
        quote! {
            fn json_schema_flattened_keys(
                visiting: &mut #support::KeyWalk,
            ) -> #support::FlattenedKeys {
                let _ = &visiting;
                #keys
            }
        }
    })
}

/// The shape of an enum that is not a value enum: described variant by variant by
/// the library's `enum_schema`, under serde's representation: external, internal (`tag`),
/// adjacent (`tag` and `content`) or untagged, with `#[serde(untagged)]` variants after the
/// tagged ones.
fn enum_shape<'a>(
    container: &'a Container<'a>,
    spec: &EnumModel,
    keys: &EnumKeys,
) -> NamedShape<'a> {
    let flattened_keys: TokenStream2 = enum_flattened_keys_expr(keys);
    let body: TokenStream2 = enum_spec_body(spec, false);
    // Under `#[serde(flatten)]` an externally tagged unit variant is its key with a `null`
    // value.
    let flattened: TokenStream2 =
        with_container(container, &enum_spec_body(spec, true), Use::Flattened);
    NamedShape {
        container,
        body: with_container(container, &body, Use::Value),
        flattened_body: Some(flattened),
        flattened_keys: Some(flattened_keys),
        reads_absent: None,
    }
}

/// The shape of a value enum (all unit, externally tagged): its values
/// (`value_enum_schema`), and read from a buffered copy the tagged form `buffered`, if any.
fn value_enum_shape<'a>(
    container: &'a Container<'a>,
    values: &[EnumValue],
    (spec, buffered): (&EnumModel, Option<&EnumModel>),
    keys: &EnumKeys,
) -> NamedShape<'a> {
    let support: TokenStream2 = support();
    let flattened_keys: TokenStream2 = enum_flattened_keys_expr(keys);
    let container_expr: TokenStream2 = container_spec(container).map_or_else(
        || quote! { #support::ContainerSpec::NONE },
        |spec| quote! { #spec },
    );
    let value_exprs: Vec<TokenStream2> = values
        .iter()
        .map(|value: &EnumValue| match value {
            EnumValue::Json(tokens) => {
                quote! { #support::EnumValue::Json(|| ::serde_json::json!(#tokens)) }
            }
            EnumValue::Name(lit) => quote! { #support::EnumValue::Name(#lit) },
        })
        .collect();
    let buffered: TokenStream2 = buffered.map_or_else(
        || quote! { None },
        |spec: &EnumModel| {
            let spec: TokenStream2 = enum_spec_expr(spec, false);
            quote! { Some(#spec) }
        },
    );
    let body: TokenStream2 = with_transform(
        container,
        quote! {
            #support::value_enum_schema(
                generator,
                const { &#container_expr },
                const { &[#(#value_exprs),*] },
                #buffered,
            )
        },
        Use::Value,
    );
    // Under `#[serde(flatten)]` serde reads a unit variant as its key with a `null` value.
    let flattened: TokenStream2 = enum_spec_body(spec, true);
    NamedShape {
        container,
        body,
        flattened_body: Some(with_container(container, &flattened, Use::Flattened)),
        flattened_keys: Some(flattened_keys),
        reads_absent: None,
    }
}

/// The `json_schema_flattened_keys` expression of an enum: the constant keys it takes, or,
/// when variants read a buffered copy of the map, the library's `enum_flattened_keys` over the
/// variants that may hold a flattened enum and whether each rejects the keys it does not read.
fn enum_flattened_keys_expr(keys: &EnumKeys) -> TokenStream2 {
    let support: TokenStream2 = support();
    match keys {
        EnumKeys::Taken(taken) => flattened_keys_literal(taken),
        EnumKeys::Buffered { variants, closures } => {
            let buffered: Vec<TokenStream2> = variants.iter().map(variant_keys).collect();
            let closures: Vec<TokenStream2> = closures.iter().map(variant_closure).collect();
            quote! {
                #support::enum_flattened_keys(
                    visiting,
                    <Self as __json_schema_rs::ToJsonSchema>::schema_id(),
                    const { &[#(#buffered),*] },
                    const { &[#(#closures),*] },
                )
            }
        }
    }
}

/// The constant `VariantKeys` of a variant read from a buffered copy of the map.
fn variant_keys(keys: &VariantKeys) -> TokenStream2 {
    let support: TokenStream2 = support();
    let tag: TokenStream2 = keys.tag.as_ref().map_or_else(
        || quote! { ::core::option::Option::None },
        |tag: &String| quote! { ::core::option::Option::Some(#tag) },
    );
    let reads: TokenStream2 = match &keys.reads {
        VariantReads::Struct(object) => {
            let spec: TokenStream2 = object_spec(object);
            quote! { #support::VariantReads::Struct(#spec) }
        }
        VariantReads::Newtype(ty) => {
            let ty: &Type = ty;
            quote! {
            #support::VariantReads::Newtype(#support::KeysRef::Static(
                <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
            ))
            }
        }
    };
    let variant_name: &str = &keys.variant;
    quote! {
        #support::VariantKeys {
            variant: #variant_name,
            tag: #tag,
            reads: #reads,
        }
    }
}

/// The constant `VariantClosure` of a variant.
fn variant_closure(closure: &VariantClosure) -> TokenStream2 {
    let support: TokenStream2 = support();
    match closure {
        VariantClosure::Fixed(denies) => quote! { #support::VariantClosure::Fixed(#denies) },
        VariantClosure::Newtype(ty) => {
            let ty: &Type = ty;
            quote! {
            #support::VariantClosure::Newtype(#support::KeysRef::Static(
                <#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened_keys,
            ))
            }
        }
    }
}

/// A `READS_ABSENT` expression.
fn reads_absent_expr(reads_absent: &ReadsAbsent) -> TokenStream2 {
    match reads_absent {
        ReadsAbsent::Const(reads_absent) => quote! { #reads_absent },
        ReadsAbsent::OfType(ty) => quote! { <#ty as __json_schema_rs::ToJsonSchema>::READS_ABSENT },
    }
}

/// The enum's schema through the library's `enum_schema` from a static `EnumSpec`;
/// `flattened` selects the shape serde reads under `#[serde(flatten)]`.
fn enum_spec_body(spec: &EnumModel, flattened: bool) -> TokenStream2 {
    let support: TokenStream2 = support();
    let spec: TokenStream2 = enum_spec_expr(spec, flattened);
    quote! { #support::enum_schema(generator, #spec) }
}

/// The constant `&EnumSpec` expression of the enum (see [`enum_spec_body`]).
fn enum_spec_expr(spec: &EnumModel, flattened: bool) -> TokenStream2 {
    let support: TokenStream2 = support();
    let tagging: TokenStream2 = match &spec.tagging {
        Tagging::Untagged {
            one_of,
            flatten_single_entry,
        } => quote! {
            #support::Tagging::Untagged {
                one_of: #one_of,
                flatten_single_entry: #flatten_single_entry,
            }
        },
        Tagging::Adjacent { tag, content } => {
            quote! { #support::Tagging::Adjacent { tag: #tag, content: #content } }
        }
        Tagging::Internal { tag } => quote! { #support::Tagging::Internal { tag: #tag } },
        Tagging::External => quote! { #support::Tagging::External },
    };
    let specs: Vec<TokenStream2> = spec.variants.iter().map(variant_spec).collect();
    let denies: bool = spec.denies;
    quote! {
        const {
            &#support::EnumSpec {
                tagging: #tagging,
                variants: &[#(#specs),*],
                denies: #denies,
                flattened: #flattened,
            }
        }
    }
}

/// The constant `VariantSpec` of a variant.
fn variant_spec(variant: &VariantModel) -> TokenStream2 {
    let support: TokenStream2 = support();
    let shape: TokenStream2 = match &variant.shape {
        VariantShape::Unit => quote! { #support::VariantShape::Unit },
        VariantShape::SkippedNewtype { reads_absent } => {
            let reads_absent: TokenStream2 = reads_absent_expr(reads_absent);
            quote! { #support::VariantShape::SkippedNewtype { reads_absent: #reads_absent } }
        }
        VariantShape::Newtype { ty, reads_absent } => {
            let ty: &Type = ty;
            let reads_absent: TokenStream2 = reads_absent_expr(reads_absent);
            quote! {
                #support::VariantShape::Newtype {
                    schema: #support::SchemaRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_with),
                    flattened: #support::SchemaRef::Static(<#ty as __json_schema_rs::ToJsonSchema>::json_schema_flattened),
                    reads_absent: #reads_absent,
                }
            }
        }
        VariantShape::Tuple {
            items,
            required,
            omitted,
        } => {
            let items = items.iter().map(|ty: &TypeRef| -> &Type { ty });
            let items: TokenStream2 = quote! {
                &[#(#support::SchemaRef::Static(<#items as __json_schema_rs::ToJsonSchema>::json_schema_with)),*]
            };
            if omitted.is_empty() {
                quote! {
                    #support::VariantShape::Tuple {
                        items: #items,
                        required: #required,
                    }
                }
            } else {
                quote! {
                    #support::VariantShape::OmittingTuple {
                        items: #items,
                        omitted: &[#(#omitted),*],
                    }
                }
            }
        }
        VariantShape::Struct(object) => {
            let spec: TokenStream2 = object_spec(object);
            quote! { #support::VariantShape::Struct(#spec) }
        }
    };
    let VariantModel {
        name: name_lit,
        aliases,
        doc,
        untagged,
        other,
        ..
    } = variant;
    quote! {
        #support::VariantSpec {
            name: #name_lit,
            aliases: &[#(#aliases),*],
            doc: &[#(#doc),*],
            shape: #shape,
            untagged: #untagged,
            other: #other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::expand_to_json_schema;
    use syn::DeriveInput;

    /// An error's message and the column its span starts at (every source is one line).
    type Located = (String, usize);

    /// Every error `expand_to_json_schema` gives for `source`, each with where it points.
    fn expansion_errors(source: &str) -> Vec<Located> {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        expand_to_json_schema(&input)
            .err()
            .map_or_else(Vec::new, |errors: syn::Error| {
                errors
                    .into_iter()
                    .map(|error: syn::Error| (error.to_string(), error.span().start().column))
                    .collect()
            })
    }

    /// The column of the first `needle` in `source`.
    fn column(source: &str, needle: &str) -> usize {
        source.find(needle).expect("needle in source")
    }

    const STRUCT_KEYS: &str = "`crate`, `bound`, `id`, `title`, `description`, `comment`, `rename`, `inline`, \
        `deprecated`, `example`, `extend` or `transform`";
    const ENUM_KEYS: &str = "`crate`, `bound`, `id`, `title`, `description`, `comment`, `rename`, `inline`, \
        `deprecated`, `example`, `extend`, `repr` or `transform`";
    const FIELD_KEYS: &str = "`required`, `with`, `schema_with`, `description`, `default`, \
        `deprecated`, `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, \
        `multiple_of`, `min_length`, `max_length`, `pattern`, `min_items`, `max_items`, \
        `unique_items`, `example`, `extend` or `transform`";

    /// The error message `expand_to_json_schema` gives for `source`, or `None` when it expands.
    fn expansion_error(source: &str) -> Option<String> {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        expand_to_json_schema(&input)
            .err()
            .map(|error: syn::Error| error.to_string())
    }

    #[test]
    fn crate_that_is_not_a_path_is_an_error() {
        let expected: Option<String> = Some(
            "[JSRS05036] malformed-attribute-string: `not a path` is not a Rust path".to_string(),
        );
        let actual: Option<String> =
            expansion_error(r#"#[json_schema(crate = "not a path")] struct S { a: i32 }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn crate_beside_other_container_keys_expands() {
        let expected: Option<String> = None;
        let actual: Option<String> = expansion_error(
            r#"#[json_schema(title = "T", crate = "crate::facade::jsr", id = "urn:t")] struct S { a: i32 }"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn internally_tagged_tuple_variant_is_an_error() {
        let expected: Option<String> = Some(
            "[JSRS05039] internally-tagged-tuple: serde cannot deserialize a tuple variant of an internally tagged enum".to_string(),
        );
        let actual: Option<String> =
            expansion_error(r#"#[serde(tag = "t")] enum E { A(i32, i32) }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn internally_tagged_untagged_tuple_variant_expands() {
        let expected: Option<String> = None;
        let actual: Option<String> = expansion_error(
            r#"#[serde(tag = "t")] enum E { A { x: i32 }, #[serde(untagged)] B(i32, i32) }"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_on_a_variant_of_a_non_unit_enum_is_an_error() {
        let expected: Option<String> = Some(
            "[JSRS05032] misplaced-attribute-key: json_schema(value = ...) applies to the variants of an enum of unit variants only"
                .to_string(),
        );
        let actual: Option<String> =
            expansion_error("enum E { #[json_schema(value = 1)] A, B(i32) }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_without_a_field_that_is_not_skipped_is_an_error() {
        let no_field: String =
            "[JSRS05038] invalid-transparent: #[serde(transparent)] needs one field that is not skipped".to_string();
        let expected: Vec<Option<String>> = vec![Some(no_field); 5];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(skip)] a: i32 }",
            "#[serde(transparent)] struct S { #[serde(skip_deserializing)] a: i32 }",
            "#[serde(transparent)] struct S {}",
            "#[serde(transparent)] struct S();",
            "#[serde(transparent)] struct S;",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_enum_is_an_error() {
        let expected: Option<String> = Some(
            "[JSRS05038] invalid-transparent: #[serde(transparent)] applies to structs only"
                .to_string(),
        );
        let actual: Option<String> = expansion_error("#[serde(transparent)] enum E { A }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_with_one_field_that_serde_reads_expands() {
        let expected: Vec<Option<String>> = vec![None; 5];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(default)] a: i32, b: i32 }",
            "#[serde(transparent)] struct S { #[serde(skip)] a: i32, b: i32 }",
            "#[serde(transparent)] struct S(PhantomData<i32>, i32);",
            "#[serde(transparent)] struct S { a: core::marker::PhantomData<i32>, b: i32 }",
            "#[serde(transparent, default)] struct S { a: i32 }",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    /// serde's `Deserialize` derive rejects these, but a type that derives only `Serialize` (or
    /// no serde trait) is valid, so the derive expands them, reading the first kept field.
    #[test]
    fn transparent_without_exactly_one_field_that_serde_reads_expands() {
        let expected: Vec<Option<String>> = vec![None; 7];
        let actual: Vec<Option<String>> = [
            "#[serde(transparent)] struct S { #[serde(default)] a: i32 }",
            r#"#[serde(transparent)] struct S { #[serde(default = "f")] a: i32 }"#,
            "#[serde(transparent)] struct S { a: PhantomData<i32> }",
            "#[serde(transparent, default)] struct S(#[serde(default)] i32, std::marker::PhantomData<u8>);",
            "#[serde(transparent)] struct S { a: i32, b: i32 }",
            "#[serde(transparent)] struct S(i32, #[serde(skip_serializing)] i32);",
            "#[serde(transparent, default)] struct S { #[serde(default)] a: i32, b: i32, c: i32 }",
        ]
        .into_iter()
        .map(expansion_error)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attributes_accept_the_bare_flag_and_boolean_literals() {
        let expected: Vec<Option<String>> = vec![None; 9];
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .flat_map(|flag: &&str| {
                [String::new(), " = true".to_string(), " = false".to_string()].map(
                    |rest: String| {
                        expansion_error(&format!(
                            "struct S {{ #[json_schema({flag}{rest})] a: Vec<i32> }}"
                        ))
                    },
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attribute_with_a_non_boolean_value_is_an_error() {
        let expected: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                Some(format!(
                    "[JSRS05034] invalid-attribute-value: json_schema({flag} = ...) requires a boolean literal (true or false)"
                ))
            })
            .collect();
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                expansion_error(&format!(
                    "struct S {{ #[json_schema({flag} = \"yes\")] a: Vec<i32> }}"
                ))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_field_attribute_with_arguments_is_an_error() {
        let expected: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                Some(format!(
                    "[JSRS05034] invalid-attribute-value: json_schema({flag}) takes no arguments; write `{flag}` or `{flag} = true`"
                ))
            })
            .collect();
        let actual: Vec<Option<String>> = ["deprecated", "unique_items", "required"]
            .iter()
            .map(|flag: &&str| {
                expansion_error(&format!(
                    "struct S {{ #[json_schema({flag}(true))] a: Vec<i32> }}"
                ))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_container_attributes_reject_other_forms() {
        let expected: Vec<Option<String>> = vec![
            None,
            None,
            Some(
                "[JSRS05034] invalid-attribute-value: json_schema(one_of = ...) requires a boolean literal (true or false)".to_string(),
            ),
            Some(
                "[JSRS05034] invalid-attribute-value: json_schema(flatten_single_entry) takes no arguments; write \
                 `flatten_single_entry` or `flatten_single_entry = true`"
                    .to_string(),
            ),
        ];
        let actual: Vec<Option<String>> = [
            "one_of = true",
            "flatten_single_entry = false",
            "one_of = 1",
            "flatten_single_entry(x)",
        ]
        .iter()
        .map(|arg: &&str| {
            expansion_error(&format!(
                "#[serde(untagged)] #[json_schema({arg})] enum E {{ A(i32), B(String) }}"
            ))
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unparsable_from_type_is_an_error() {
        let expected: bool = true;
        let actual: bool = expansion_error(r#"#[serde(from = "not a type")] struct S;"#)
            .is_some_and(|message: String| {
                message.starts_with(
                    "[JSRS05036] malformed-attribute-string: serde(from = \"not a type\"): ",
                )
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_values_that_are_not_strings_are_errors_at_the_value() {
        let keys: [&str; 6] = ["rename", "alias", "tag", "content", "from", "try_from"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("#[serde({key} = 1)] enum E {{ A {{ v: u8 }} }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("[JSRS05034] invalid-attribute-value: serde({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_rename_list_value_that_is_not_a_string_is_an_error_at_the_value() {
        let source: &str = "struct S { #[serde(rename(deserialize = 1))] a: i32 }";
        let expected: Vec<Located> = vec![(
            "[JSRS05034] invalid-attribute-value: serde(rename = ...) requires a string literal"
                .to_string(),
            column(source, "1)"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_string_argument_without_a_value_is_an_error() {
        let expected: Option<String> =
            Some("[JSRS05029] invalid-attribute: expected `=`".to_string());
        let actual: Option<String> = expansion_error("#[serde(tag)] enum E { A { v: u8 } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_tag_in_the_list_form_is_an_error() {
        let expected: Option<String> =
            Some("[JSRS05029] invalid-attribute: expected `=`".to_string());
        let actual: Option<String> =
            expansion_error(r#"#[serde(tag(deserialize = "t"))] enum E { A { v: u8 } }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_flag_with_a_value_is_an_error() {
        let expected: Option<String> =
            Some("[JSRS05029] invalid-attribute: expected `,`".to_string());
        let actual: Option<String> =
            expansion_error("#[serde(untagged = true)] enum E { A { v: u8 } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_struct_key_is_an_error_at_the_key() {
        let source: &str = r#"#[json_schema(colour = "red")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `colour` on a struct; expected {STRUCT_KEYS}"
            ),
            column(source, "colour"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_struct_key_suggests_the_closest() {
        let source: &str = r#"#[json_schema(titel = "x")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `titel` on a struct (did you mean `title`?); expected \
                 {STRUCT_KEYS}"
            ),
            column(source, "titel"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_container_string_keys_are_errors_at_the_value() {
        let keys: [&str; 5] = ["crate", "id", "title", "description", "comment"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("#[json_schema({key} = 1)] struct S {{ a: i32 }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("[JSRS05034] invalid-attribute-value: json_schema({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn string_key_without_a_value_is_an_error() {
        let source: &str = "#[json_schema(title)] struct S { a: i32 }";
        let expected: Vec<Located> = vec![(
            "[JSRS05034] invalid-attribute-value: json_schema(title = ...) requires a string literal".to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_only_key_on_a_struct_is_an_error() {
        let source: &str = "#[json_schema(one_of)] struct S { a: i32 }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05032] misplaced-attribute-key: json_schema key `one_of` does not apply to a struct; it applies to untagged \
                 enums; expected {STRUCT_KEYS}"
            ),
            column(source, "one_of"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newtype_constraint_on_a_plain_struct_is_an_error() {
        let source: &str = "#[json_schema(min_length = 1)] struct S { a: String }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05032] misplaced-attribute-key: json_schema key `min_length` does not apply to a struct; it applies to newtype \
                 structs and named fields; expected {STRUCT_KEYS}"
            ),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_newtype_key_suggests_the_closest() {
        let source: &str = "#[json_schema(min_lenght = 1)] struct N(String);";
        let expected: Vec<Located> = vec![(
            "[JSRS05031] unknown-attribute-key: unknown json_schema key `min_lenght` on a newtype struct (did you mean \
             `min_length`?); expected `crate`, `bound`, `id`, `title`, `description`, \
             `comment`, `rename`, `inline`, `deprecated`, `example`, `extend`, \
             `minimum`, `maximum`, `exclusive_minimum`, `exclusive_maximum`, `multiple_of`, \
             `min_length`, `max_length`, `pattern` or `transform`"
                .to_string(),
            column(source, "min_lenght"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_newtype_keys_are_errors_at_the_value() {
        let source: &str =
            r#"#[json_schema(pattern = 1, min_length = "1", minimum = "0")] struct N(String);"#;
        let expected: Vec<Located> = vec![
            (
                "[JSRS05034] invalid-attribute-value: json_schema(pattern = ...) requires a string literal".to_string(),
                column(source, "1,"),
            ),
            (
                "[JSRS05034] invalid-attribute-value: json_schema(min_length = ...) requires a non-negative integer literal".to_string(),
                column(source, r#""1""#),
            ),
            (
                "[JSRS05034] invalid-attribute-value: json_schema(minimum = ...) requires an integer or float literal".to_string(),
                column(source, r#""0""#),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_number_no_f64_holds_is_an_error_at_the_value() {
        let source: &str = "struct S { #[json_schema(maximum = 1e400, default = 1e999)] a: f64 }";
        let expected: Vec<Located> = vec![
            (
                "[JSRS05034] invalid-attribute-value: json_schema(maximum = ...) is out of an f64's range".to_string(),
                column(source, "1e400"),
            ),
            (
                "[JSRS05034] invalid-attribute-value: json_schema(default = ...) requires a string, integer, float, or bool literal".to_string(),
                column(source, "1e999"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_struct_takes_newtype_keys() {
        let expected: Vec<Located> = Vec::new();
        let actual: Vec<Located> = expansion_errors(
            "#[serde(transparent)] #[json_schema(min_length = 1, maximum = 2)] struct T { a: String }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn transform_takes_an_expression_on_containers_and_named_fields() {
        let expected: Vec<Located> = Vec::new();
        let actual: Vec<Located> = [
            "#[json_schema(transform = add_x)] struct S { #[json_schema(transform = |s: &mut V| ())] a: i32 }",
            "#[json_schema(transform = add_x)] struct N(String);",
            "#[json_schema(transform = transform::RemoveRefSiblings)] enum E { A, B }",
            "#[serde(untagged)] #[json_schema(transform = make())] enum U { A(i32), B(String) }",
            "enum V { A { #[json_schema(transform = add_x)] a: i32 } }",
        ]
        .into_iter()
        .flat_map(expansion_errors)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn transform_as_a_string_is_an_error_naming_the_expression() {
        let source: &str = r#"#[json_schema(transform = "add_x")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            "[JSRS05034] invalid-attribute-value: json_schema(transform = ...) takes an expression, not a string: did you mean \
             `transform = add_x`?"
                .to_string(),
            column(source, r#""add_x""#),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    /// Every wrong use of a schema attribute, with the text its error points at and the message.
    #[test]
    fn wrong_schema_attributes_are_errors_at_the_attribute() {
        const EXTEND: &str = "[JSRS05034] invalid-attribute-value: json_schema(extend(...)) takes \
            keywords as `\"name\" = <JSON literal>`, separated by commas";
        const NO_SERDE: &str = "[JSRS05041] invalid-repr: json_schema(repr) takes no \
            `#[serde(...)]` attribute: `serde_repr` ignores it, and serde's own derive reads \
            names, not integers";
        const NO_REPR: &str = "[JSRS05041] invalid-repr: json_schema(repr) requires \
            `#[repr(...)]` with an integer type of at most 64 bits: `u8`, `u16`, `u32`, `u64`, \
            `usize`, `i8`, `i16`, `i32`, `i64` or `isize`";
        let cases: [(&str, &str, &str); 18] = [
            (
                "#[json_schema(example = )] struct S;",
                "example",
                "[JSRS05034] invalid-attribute-value: json_schema(example = ...) requires a JSON literal",
            ),
            (
                "#[json_schema(example)] struct S;",
                "example",
                "[JSRS05034] invalid-attribute-value: json_schema(example = ...) requires a JSON literal",
            ),
            ("#[json_schema(extend)] struct S;", "extend", EXTEND),
            ("#[json_schema(extend())] struct S;", "extend", EXTEND),
            ("#[json_schema(extend(x = 1))] struct S;", "x = 1", EXTEND),
            ("#[json_schema(extend(\"x\"))] struct S;", "))]", EXTEND),
            (
                "#[json_schema(extend(\"x\" = ))] struct S;",
                "\"x\"",
                EXTEND,
            ),
            (
                "#[json_schema(extend(\"x\" = 1, \"x\" = 2))] struct S;",
                "\"x\" = 2",
                "[JSRS05033] duplicate-attribute-key: json_schema(extend(...)) sets `x` twice",
            ),
            (
                "#[json_schema(rename = \"\")] struct S;",
                "\"\"",
                "[JSRS05034] invalid-attribute-value: json_schema(rename = \"...\") requires a name \
              that is not empty",
            ),
            (
                "#[json_schema(inline, id = \"https://a.b/c\")] struct S;",
                "inline",
                "[JSRS05032] misplaced-attribute-key: json_schema key `inline` does not apply to a \
              type with an `id`: its schema is a resource of its own, always referred to; remove \
              one of the two",
            ),
            ("#[json_schema(repr)] enum Level { A }", "Level", NO_REPR),
            (
                "#[json_schema(repr)] #[repr(u128)] enum Level { A }",
                "Level",
                NO_REPR,
            ),
            (
                "#[json_schema(repr)] #[repr(u8)] enum Level {}",
                "Level",
                "[JSRS05041] invalid-repr: json_schema(repr) requires at least one variant",
            ),
            (
                "#[json_schema(repr)] #[repr(u8)] enum E { A, B(u8) }",
                "B(u8)",
                "[JSRS05041] invalid-repr: json_schema(repr) applies to an enum of unit variants only",
            ),
            (
                "#[json_schema(repr)] #[serde(tag = \"t\")] #[repr(u8)] enum E { A }",
                "#[serde",
                NO_SERDE,
            ),
            (
                "#[json_schema(repr)] #[repr(u8)] enum E { #[serde(rename = \"a\")] A }",
                "#[serde",
                NO_SERDE,
            ),
            (
                "#[json_schema(repr)] #[repr(u8)] enum E { A, #[serde(other)] B }",
                "#[serde",
                "[JSRS05041] invalid-repr: json_schema(repr) does not support `#[serde(other)]`, \
              which makes every integer valid; use `schema_with` where the enum is used, or \
              implement `ToJsonSchema`",
            ),
            (
                "#[json_schema(repr)] #[repr(u8)] enum E { #[json_schema(value = 1)] A }",
                "value",
                "[JSRS05041] invalid-repr: json_schema(repr) takes each value from the variant's \
              discriminant, so `value` does not apply",
            ),
        ];
        let expected: Vec<Vec<Located>> = cases
            .iter()
            .map(|&(source, at, message)| vec![(message.to_owned(), column(source, at))])
            .collect();
        let actual: Vec<Vec<Located>> = cases
            .iter()
            .map(|&(source, _, _)| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_in_extend_is_an_error_naming_the_id_key() {
        let sources: [&str; 2] = [
            r#"#[json_schema(extend("x" = 1, "$id" = "https://a.b/c"))] struct S;"#,
            r#"struct S { #[json_schema(extend("$id" = "https://a.b/c"))] a: u8 }"#,
        ];
        let message: &str = "[JSRS05032] misplaced-attribute-key: json_schema(extend(...)) does \
            not take `$id`: the type's `$ref`s would no longer resolve; use \
            `#[json_schema(id = \"...\")]` on the type";
        let expected: [Vec<Located>; 2] =
            sources.map(|source: &str| vec![(message.to_owned(), column(source, "\"$id\""))]);
        let actual: [Vec<Located>; 2] = sources.map(expansion_errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn example_and_extend_on_a_flattened_field_are_errors_naming_where_they_go() {
        let message = |key: &str, place: &str| -> String {
            format!(
                "[JSRS05032] misplaced-attribute-key: json_schema key `{key}` does not apply to a \
                 `#[serde(flatten)]` field: its keys merge into the enclosing object, which has no \
                 schema of the field's own; put `{key}` on {place}"
            )
        };
        let expected: Vec<Vec<Located>> = vec![
            vec![(message("example", "this struct"), 43)],
            vec![(
                message("extend", "the flattened type or on this struct"),
                43,
            )],
        ];
        let actual: Vec<Vec<Located>> = [
            "struct S { #[serde(flatten)] #[json_schema(example = 1)] a: A }",
            r#"struct S { #[serde(flatten)] #[json_schema(extend("x" = 1))] a: A }"#,
        ]
        .into_iter()
        .map(expansion_errors)
        .collect();
        assert_eq!(expected, actual);
    }

    /// An attribute that sets nothing new leaves the expansion as it is without it.
    #[test]
    fn schema_attributes_set_to_false_expand_to_nothing() {
        let expand = |source: &str| -> String {
            let input: DeriveInput = syn::parse_str(source).expect("derive input");
            expand_to_json_schema(&input).expect("expands").to_string()
        };
        let expected: String = expand("struct S { a: u8 }");
        let actual: String = expand(
            "#[json_schema(inline = false, deprecated = false)] #[deprecated] \
             struct S { #[json_schema(deprecated = false)] a: u8 }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn bare_transform_is_an_error() {
        let source: &str = "struct S { #[json_schema(transform)] a: i32 }";
        let expected: Vec<Located> = vec![(
            "[JSRS05034] invalid-attribute-value: json_schema(transform = ...) requires an expression, such as a function path"
                .to_string(),
            column(source, "transform)"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transform_on_a_flattened_field_is_an_error() {
        let source: &str =
            "struct S { #[serde(flatten)] #[json_schema(transform = f)] inner: Inner }";
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `transform` does not apply to a `#[serde(flatten)]` field: its keys \
             merge into the enclosing object, which has no schema of the field's own; put \
             `transform` on the flattened type or on this struct"
                .to_string(),
            column(source, "transform = f"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transform_on_a_tuple_field_or_variant_does_not_apply() {
        let source: &str =
            "enum E { #[json_schema(transform = f)] A(#[json_schema(transform = f)] i32) }";
        let expected: Vec<Located> = vec![
            (
                "[JSRS05032] misplaced-attribute-key: json_schema key `transform` does not apply to an enum variant; it applies to \
                 structs, enums and named fields; expected `value`"
                    .to_string(),
                column(source, "transform = f)] A"),
            ),
            (
                "[JSRS05032] misplaced-attribute-key: json_schema key `transform` does not apply to a tuple variant's field; it \
                 applies to structs, enums and named fields; expected `with`"
                    .to_string(),
                column(source, "transform = f)] i32"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_enum_key_suggests_the_closest() {
        let source: &str = "#[serde(untagged)] #[json_schema(oneof)] enum E { A(i32), B(String) }";
        let expected: Vec<Located> = vec![(
            "[JSRS05031] unknown-attribute-key: unknown json_schema key `oneof` on an untagged enum (did you mean `one_of`?); expected \
             `crate`, `bound`, `id`, `title`, `description`, `comment`, `rename`, `inline`, \
             `deprecated`, `example`, `extend`, `one_of`, \
             `flatten_single_entry` or `transform`"
                .to_string(),
            column(source, "oneof"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_enum_string_key_is_an_error_at_the_value() {
        let source: &str = "#[json_schema(title = 1)] enum E { A, B }";
        let expected: Vec<Located> = vec![(
            "[JSRS05034] invalid-attribute-value: json_schema(title = ...) requires a string literal".to_string(),
            column(source, "1)"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn forwarded_type_takes_only_crate_and_bound() {
        let source: &str =
            r#"#[serde(from = "u8")] #[json_schema(crate = "jsr", title = "T")] struct S(u8);"#;
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `title` does not apply to a type with `#[serde(from)]` or \
             `#[serde(try_from)]`; it applies to structs and enums; expected `crate` or `bound`"
                .to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_field_key_is_an_error_at_the_key() {
        let source: &str = "struct S { #[json_schema(format = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `format` on a field; expected {FIELD_KEYS}"
            ),
            column(source, "format"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_field_key_suggests_the_closest() {
        let source: &str = "struct S { #[json_schema(minLength = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `minLength` on a field (did you mean `min_length`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "minLength"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ill_typed_field_string_keys_are_errors_at_the_value() {
        let keys: [&str; 4] = ["description", "pattern", "with", "schema_with"];
        let sources: Vec<String> = keys
            .iter()
            .map(|key: &&str| format!("struct S {{ #[json_schema({key} = 1)] a: String }}"))
            .collect();
        let expected: Vec<Vec<Located>> = keys
            .iter()
            .zip(&sources)
            .map(|(key, source): (&&str, &String)| {
                vec![(
                    format!("[JSRS05034] invalid-attribute-value: json_schema({key} = ...) requires a string literal"),
                    column(source, "1)"),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = sources
            .iter()
            .map(|source: &String| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn skipped_field_keys_are_checked() {
        let source: &str = "struct S { #[serde(skip)] #[json_schema(maximun = 1)] a: i32 }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `maximun` on a field (did you mean `maximum`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "maximun"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_struct_variant_field_key_suggests_the_closest() {
        let source: &str = "enum E { A { #[json_schema(requird)] a: Option<i32> } }";
        let expected: Vec<Located> = vec![(
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `requird` on a field (did you mean `required`?); \
                 expected {FIELD_KEYS}"
            ),
            column(source, "requird"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_variant_field_takes_only_with() {
        let source: &str = r#"enum E { A(#[json_schema(wiht = "u8")] i32), B(#[json_schema(with = 1)] i32, i32) }"#;
        let expected: Vec<Located> = vec![
            (
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `wiht` on a tuple variant's field (did you mean \
                 `with`?); expected `with`"
                    .to_string(),
                column(source, "wiht"),
            ),
            (
                "[JSRS05034] invalid-attribute-value: json_schema(with = ...) requires a string literal".to_string(),
                column(source, "1)"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newtype_struct_field_takes_no_keys() {
        let source: &str = "struct N(#[json_schema(min_length = 1)] String);";
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `min_length` does not apply to the field of a newtype or \
             transparent struct, which takes no keys; it applies to newtype structs and named \
             fields"
                .to_string(),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn transparent_struct_field_takes_no_keys() {
        let source: &str =
            "#[serde(transparent)] struct T { #[json_schema(min_length = 1)] a: String }";
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `min_length` does not apply to the field of a newtype or \
             transparent struct, which takes no keys; it applies to newtype structs and named \
             fields"
                .to_string(),
            column(source, "min_length"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_struct_field_takes_no_keys() {
        let source: &str = "struct P(#[json_schema(minimum = 0)] i32, i32);";
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `minimum` does not apply to a tuple struct field, which takes no \
             keys; it applies to newtype structs and named fields"
                .to_string(),
            column(source, "minimum"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_variant_key_is_an_error_at_the_key() {
        let source: &str = "enum E { #[json_schema(title = 1)] A }";
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `title` does not apply to an enum variant; it applies to structs \
             and enums; expected `value`"
                .to_string(),
            column(source, "title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misspelled_variant_key_suggests_the_closest() {
        let source: &str = "enum E { #[json_schema(valeu = 1)] A }";
        let expected: Vec<Located> = vec![(
            "[JSRS05031] unknown-attribute-key: unknown json_schema key `valeu` on an enum variant (did you mean `value`?); \
             expected `value`"
                .to_string(),
            column(source, "valeu"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_key_is_an_error_at_the_repeat() {
        let source: &str = r#"#[json_schema(title = "a")] #[json_schema(title = "b")] enum E { #[json_schema(value = 1, value = 2)] A }"#;
        let expected: Vec<Located> = vec![
            (
                "[JSRS05033] duplicate-attribute-key: json_schema key `title` given twice"
                    .to_string(),
                column(source, r#"title = "b""#),
            ),
            (
                "[JSRS05033] duplicate-attribute-key: json_schema key `value` given twice"
                    .to_string(),
                column(source, "value = 2"),
            ),
        ];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_key_is_an_error() {
        let source: &str = r#"#[json_schema(a::title = "x")] struct S { a: i32 }"#;
        let expected: Vec<Located> = vec![(
            "[JSRS05031] unknown-attribute-key: expected a json_schema key, not a path".to_string(),
            column(source, "a::title"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_bad_key_is_reported_at_once() {
        let source: &str = r#"#[json_schema(titel = "x")] struct S { #[json_schema(min_lenght = 1)] a: String, #[json_schema(pattern = 1)] b: String }"#;
        let expected: Vec<String> = vec![
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `titel` on a struct (did you mean `title`?); expected \
                 {STRUCT_KEYS}"
            ),
            format!(
                "[JSRS05031] unknown-attribute-key: unknown json_schema key `min_lenght` on a field (did you mean `min_length`?); \
                 expected {FIELD_KEYS}"
            ),
            "[JSRS05034] invalid-attribute-value: json_schema(pattern = ...) requires a string literal".to_string(),
        ];
        let actual: Vec<String> = expansion_errors(source)
            .into_iter()
            .map(|(message, _)| message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_valid_key_expands_in_its_position() {
        let expected: Vec<Vec<Located>> = vec![Vec::new(); 5];
        let actual: Vec<Vec<Located>> = [
            r#"#[json_schema(crate = "jsr", id = "urn:s", title = "S", description = "d", comment = "c")]
               struct S {
                   #[json_schema(required, description = "a", deprecated = false, minimum = -1,
                       maximum = 2.5, exclusive_minimum = 0, exclusive_maximum = 3,
                       multiple_of = 0.5, default = 1)]
                   a: Option<f64>,
                   #[json_schema(min_length = 1, max_length = 2, pattern = "^a", default = "a")]
                   b: String,
                   #[json_schema(min_items = 0, max_items = 3, unique_items = true, with = "Vec<u8>")]
                   c: Vec<u8>,
                   #[json_schema(schema_with = "f", default = true)]
                   d: bool,
               }"#,
            r#"#[json_schema(id = "urn:n", title = "N", description = "d", comment = "c",
                   minimum = 0, maximum = 9, exclusive_minimum = -1, exclusive_maximum = 10,
                   multiple_of = 1, min_length = 1, max_length = 2, pattern = "^a")]
               struct N(String);"#,
            r#"#[serde(untagged)]
               #[json_schema(id = "urn:e", title = "E", description = "d", comment = "c", one_of,
                   flatten_single_entry = false)]
               enum E { A(#[json_schema(with = "u8")] i32), B { #[json_schema(minimum = 0)] b: i32 } }"#,
            r#"enum V { #[json_schema(value = {"a": [1, null]})] A, #[json_schema(value = -3)] B }"#,
            r#"#[serde(try_from = "u8")] #[json_schema(crate = "jsr")] struct F(u8);"#,
        ]
        .iter()
        .map(|source: &&str| expansion_errors(source))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn untagged_enum_keys_on_a_tagged_or_value_enum_are_errors() {
        let enums: [&str; 4] = [
            "enum E { A(i32), B(String) }",
            r#"#[serde(tag = "t")] enum E { A { a: i32 }, B { b: String } }"#,
            r#"#[serde(tag = "t", content = "c")] enum E { A(i32), B(String) }"#,
            "enum E { A, B }",
        ];
        let cases: Vec<(&str, String)> = ["one_of", "flatten_single_entry"]
            .iter()
            .flat_map(|key: &&str| {
                enums
                    .iter()
                    .map(move |item: &&str| (*key, format!("#[json_schema({key})] {item}")))
            })
            .collect();
        let expected: Vec<Vec<Located>> = cases
            .iter()
            .map(|(key, source): &(&str, String)| {
                vec![(
                    format!(
                        "[JSRS05032] misplaced-attribute-key: json_schema key `{key}` does not apply to a tagged enum; it applies to \
                         untagged enums; expected {ENUM_KEYS}"
                    ),
                    column(source, key),
                )]
            })
            .collect();
        let actual: Vec<Vec<Located>> = cases
            .iter()
            .map(|(_, source): &(&str, String)| expansion_errors(source))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn untagged_enum_takes_one_of_and_flatten_single_entry() {
        let expected: Vec<Located> = Vec::new();
        let actual: Vec<Located> = expansion_errors(
            "#[serde(untagged)] #[json_schema(one_of, flatten_single_entry)] enum E { A(i32), B(String) }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn forwarded_newtype_field_takes_no_keys() {
        let source: &str = r#"#[serde(from = "u8")] struct S(#[json_schema(minimum = 0)] u8);"#;
        let expected: Vec<Located> = vec![(
            "[JSRS05032] misplaced-attribute-key: json_schema key `minimum` does not apply to the field of a type with \
             `#[serde(from)]` or `#[serde(try_from)]`, which takes no keys (its schema is the \
             source type's); it applies to newtype structs and named fields"
                .to_string(),
            column(source, "minimum"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn misplaced_keys_say_where_they_apply() {
        let sources: [&str; 4] = [
            r#"struct S { #[json_schema(title = "t")] a: i32 }"#,
            "enum E { A(#[json_schema(value = 1)] i32) }",
            "struct S { #[json_schema(one_of)] a: i32 }",
            r#"enum E { A(#[json_schema(description = "d")] i32) }"#,
        ];
        let expected: Vec<String> = vec![
            format!(
                "[JSRS05032] misplaced-attribute-key: json_schema key `title` does not apply to a field; it applies to structs and \
                 enums; expected {FIELD_KEYS}"
            ),
            "[JSRS05032] misplaced-attribute-key: json_schema key `value` does not apply to a tuple variant's field; it applies to \
             enum variants; expected `with`"
                .to_string(),
            format!(
                "[JSRS05032] misplaced-attribute-key: json_schema key `one_of` does not apply to a field; it applies to untagged \
                 enums; expected {FIELD_KEYS}"
            ),
            "[JSRS05032] misplaced-attribute-key: json_schema key `description` does not apply to a tuple variant's field; it \
             applies to structs, enums and named fields; expected `with`"
                .to_string(),
        ];
        let actual: Vec<String> = sources
            .iter()
            .flat_map(|source: &&str| expansion_errors(source))
            .map(|(message, _)| message)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_field_key_across_attributes_is_an_error_at_the_repeat() {
        let source: &str =
            "struct S { #[json_schema(required)] #[json_schema(required = true)] a: Option<i32> }";
        let expected: Vec<Located> = vec![(
            "[JSRS05033] duplicate-attribute-key: json_schema key `required` given twice"
                .to_string(),
            column(source, "required = true"),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    /// The where clause of the impls the derive emits for `source`.
    fn derived_where_clause(source: &str) -> String {
        let input: DeriveInput = syn::parse_str(source).expect("derive input");
        let model: json_schema_rs_reverse_core::model::TypeModel =
            json_schema_rs_reverse_core::reader::read_model(&input).expect("bounds");
        let generics: syn::Generics = super::bounded_generics(model.generics, &[&model.bound]);
        generics
            .where_clause
            .map_or_else(String::new, |clause: syn::WhereClause| {
                quote::quote!(#clause).to_string()
            })
    }

    #[test]
    fn a_type_without_parameters_has_no_where_clause() {
        let expected: &str = "";
        let actual: String = derived_where_clause("struct S { a: u8 }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn each_read_type_parameter_is_bounded_once() {
        let expected: &str =
            "where A : __json_schema_rs :: ToJsonSchema , B : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("struct S<A, B> { a: Vec<A>, b: Option<B>, c: A }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_lifetime_and_a_const_parameter_are_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause("struct S<'a, const N: usize> { a: &'a [u8; N] }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_only_in_phantom_data_is_not_bounded() {
        let expected: &str = "";
        let actual: String = derived_where_clause("struct S<T> { a: std::marker::PhantomData<T> }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_beside_phantom_data_is_bounded() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T> { a: PhantomData<T>, b: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause("struct S<T> { #[serde(skip_deserializing)] a: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_schema_with_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause(r#"struct S<T> { #[json_schema(schema_with = "f")] a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_with_type_is_bounded_instead_of_the_field_type() {
        let expected: &str = "where U : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause(r#"struct S<T, U> { #[json_schema(with = "Vec<U>")] a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_variant_is_not_bounded() {
        let expected: &str = "where B : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("enum E<A, B> { #[serde(skip)] A(A), B { b: B } }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parameter_of_a_skipped_newtype_variant_field_is_not_bounded() {
        let expected: &str = "";
        let actual: String = derived_where_clause("enum E<A> { A(#[serde(skip)] A), B }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_newtype_field_is_bounded_even_when_skipped() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T>(#[serde(skip)] T);");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_forwarded_type_bounds_the_source_type_parameters() {
        let expected: &str = "where U : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause(r#"#[serde(from = "Vec<U>")] struct S<T, U> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_transparent_struct_bounds_only_its_read_field() {
        let expected: &str = "where T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause(
            "#[serde(transparent)] struct S<T, U> { a: T, #[serde(skip)] b: U }",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_associated_type_path_is_bounded_whole() {
        let expected: &str = "where T :: Item : __json_schema_rs :: ToJsonSchema , < U as Tr > :: Out : __json_schema_rs :: ToJsonSchema";
        let actual: String =
            derived_where_clause("struct S<T, U> { a: Vec<T::Item>, b: <U as Tr>::Out }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_existing_where_clause_keeps_its_predicates_first() {
        let expected: &str = "where T : Copy , T : __json_schema_rs :: ToJsonSchema";
        let actual: String = derived_where_clause("struct S<T> where T: Copy { a: T }");
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_bound_attribute_replaces_the_inferred_predicates() {
        let expected: &str = "where T : Clone";
        let actual: String =
            derived_where_clause(r#"#[json_schema(bound = "T: Clone")] struct S<T> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_empty_bound_attribute_leaves_no_where_clause() {
        let expected: &str = "";
        let actual: String =
            derived_where_clause(r#"#[json_schema(bound = "")] struct S<T> { a: T }"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_bound_that_is_not_where_predicates_is_an_error_at_the_value() {
        let source: &str = r#"#[json_schema(bound = "T Clone")] struct S<T> { a: T }"#;
        let expected: Vec<Located> = vec![(
            "[JSRS05036] malformed-attribute-string: json_schema(bound = \"T Clone\"): expected `:`".to_string(),
            column(source, r#""T Clone""#),
        )];
        let actual: Vec<Located> = expansion_errors(source);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_bound_on_a_field_is_an_error() {
        let expected: Option<String> = Some(
            "[JSRS05032] misplaced-attribute-key: json_schema key `bound` does not apply to a field; it applies to structs and enums; \
             expected "
                .to_string()
                + FIELD_KEYS,
        );
        let actual: Option<String> =
            expansion_error(r#"struct S<T> { #[json_schema(bound = "T: Clone")] a: T }"#);
        assert_eq!(expected, actual);
    }
}
