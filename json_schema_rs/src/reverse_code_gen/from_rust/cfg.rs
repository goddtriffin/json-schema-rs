//! `#[cfg]` and `#[cfg_attr]` as a build with no cfg set sees them: an item, field or variant
//! whose `cfg` is false is left out, a `cfg_attr` whose predicate holds is replaced by its
//! attributes and one whose predicate fails is dropped.
//!
//! A predicate is a name (`test`, `unix`) or a name with a value (`feature = "x"`), false since
//! nothing is set, combined by `not`, `all` and `any`. A predicate this cannot read is taken as
//! true, so the item stays and any problem in it is still reported.

use json_schema_rs_reverse_core::source::SourceFile;
use syn::punctuated::Punctuated;
use syn::{Attribute, Data, DeriveInput, Fields, Meta, Path, Token};

/// Applies `cfg` and `cfg_attr` to the file's items, aliases and impls.
pub(super) fn apply(file: &mut SourceFile) {
    file.items.retain_mut(|item| {
        if !expand(&mut item.input.attrs) {
            return false;
        }
        strip_members(&mut item.input);
        item.derives = derives_to_json_schema(&item.input.attrs);
        true
    });
    file.aliases
        .retain_mut(|alias| expand(&mut alias.item.attrs));
    file.impls.retain_mut(|head| expand(&mut head.item.attrs));
}

/// Leaves out the fields and variants whose `cfg` is false, and expands their `cfg_attr`s.
fn strip_members(input: &mut DeriveInput) {
    match &mut input.data {
        Data::Struct(data) => strip_fields(&mut data.fields),
        Data::Enum(data) => {
            data.variants = std::mem::take(&mut data.variants)
                .into_pairs()
                .filter_map(|pair| {
                    let (mut variant, comma) = pair.into_tuple();
                    if !expand(&mut variant.attrs) {
                        return None;
                    }
                    strip_fields(&mut variant.fields);
                    Some(syn::punctuated::Pair::new(variant, comma))
                })
                .collect();
        }
        Data::Union(data) => {
            data.fields.named = std::mem::take(&mut data.fields.named)
                .into_pairs()
                .filter_map(|pair| {
                    let (mut field, comma) = pair.into_tuple();
                    expand(&mut field.attrs).then(|| syn::punctuated::Pair::new(field, comma))
                })
                .collect();
        }
    }
}

/// Leaves out the fields whose `cfg` is false.
fn strip_fields(fields: &mut Fields) {
    let list: &mut Punctuated<syn::Field, Token![,]> = match fields {
        Fields::Named(named) => &mut named.named,
        Fields::Unnamed(unnamed) => &mut unnamed.unnamed,
        Fields::Unit => return,
    };
    *list = std::mem::take(list)
        .into_pairs()
        .filter_map(|pair| {
            let (mut field, comma) = pair.into_tuple();
            expand(&mut field.attrs).then(|| syn::punctuated::Pair::new(field, comma))
        })
        .collect();
}

/// Expands the `cfg_attr`s of `attrs` (nested ones included) and drops the `cfg`s that hold;
/// false when a `cfg` fails, so the owner is left out.
fn expand(attrs: &mut Vec<Attribute>) -> bool {
    if !attrs
        .iter()
        .any(|attr: &Attribute| attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr"))
    {
        return true;
    }
    let mut out: Vec<Attribute> = Vec::with_capacity(attrs.len());
    // Each `cfg_attr` adds the attributes it holds in its place, which may be `cfg_attr`s
    // again; the stack keeps their order.
    let mut stack: Vec<Attribute> = std::mem::take(attrs);
    stack.reverse();
    while let Some(attr) = stack.pop() {
        if attr.path().is_ident("cfg") {
            match attr.parse_args::<Meta>() {
                Ok(predicate) if !holds(&predicate) => return false,
                _ => {}
            }
        } else if attr.path().is_ident("cfg_attr") {
            let Ok((predicate, metas)) = attr.parse_args_with(cfg_attr_args) else {
                out.push(attr);
                continue;
            };
            if holds(&predicate) {
                for meta in metas.into_iter().rev() {
                    stack.push(Attribute {
                        pound_token: attr.pound_token,
                        style: attr.style,
                        bracket_token: attr.bracket_token,
                        meta,
                    });
                }
            }
        } else {
            out.push(attr);
        }
    }
    *attrs = out;
    true
}

/// The predicate and attributes of `cfg_attr(predicate, attr, ...)`.
fn cfg_attr_args(input: syn::parse::ParseStream<'_>) -> syn::Result<(Meta, Vec<Meta>)> {
    let predicate: Meta = input.parse()?;
    input.parse::<Token![,]>()?;
    let metas: Punctuated<Meta, Token![,]> = Punctuated::parse_terminated(input)?;
    Ok((predicate, metas.into_iter().collect()))
}

/// Whether a `cfg` predicate holds with nothing set.
fn holds(predicate: &Meta) -> bool {
    // A predicate nests as deep as it is written: the file's own text bounds it, and a
    // predicate deeper than this is taken as true, like one this cannot read.
    holds_within(predicate, 64)
}

/// [`holds`], reading at most `depth` levels of `not`, `all` and `any`.
fn holds_within(predicate: &Meta, depth: usize) -> bool {
    let Meta::List(list) = predicate else {
        return false;
    };
    let Some(depth) = depth.checked_sub(1) else {
        return true;
    };
    let Ok(args) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated) else {
        return true;
    };
    if list.path.is_ident("not") {
        args.len() != 1 || !holds_within(&args[0], depth)
    } else if list.path.is_ident("all") {
        args.iter().all(|arg: &Meta| holds_within(arg, depth))
    } else if list.path.is_ident("any") {
        args.iter().any(|arg: &Meta| holds_within(arg, depth))
    } else {
        true
    }
}

/// Whether `attrs` derive `ToJsonSchema` (any path ending in it).
pub(super) fn derives_to_json_schema(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr: &&Attribute| attr.path().is_ident("derive"))
        .any(|attr: &Attribute| {
            attr.parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
                .is_ok_and(|paths| {
                    paths.iter().any(|path: &Path| {
                        path.segments
                            .last()
                            .is_some_and(|segment| segment.ident == "ToJsonSchema")
                    })
                })
        })
}

#[cfg(test)]
mod tests {
    use super::apply;
    use json_schema_rs_reverse_core::source::{SourceFile, scan};

    fn kept(text: &str) -> Vec<(String, bool)> {
        let mut file: SourceFile = scan(text);
        apply(&mut file);
        file.items
            .iter()
            .map(|item| (item.input.ident.to_string(), item.derives))
            .collect()
    }

    #[test]
    fn false_cfg_leaves_the_item_out() {
        let actual = kept(
            "#[cfg(test)] struct A; #[cfg(not(test))] struct B; \
             #[cfg(any(unix, feature = \"x\"))] struct C; #[cfg(all())] struct D;",
        );
        assert_eq!(
            vec![("B".to_owned(), false), ("D".to_owned(), false)],
            actual
        );
    }

    #[test]
    fn cfg_attr_expands_when_it_holds() {
        let actual = kept(
            "#[cfg_attr(not(test), derive(ToJsonSchema))] struct A; \
             #[cfg_attr(feature = \"schema\", derive(ToJsonSchema))] struct B;",
        );
        assert_eq!(
            vec![("A".to_owned(), true), ("B".to_owned(), false)],
            actual
        );
    }

    #[test]
    fn false_cfg_leaves_fields_and_variants_out() {
        let mut file: SourceFile =
            scan("struct S { a: u8, #[cfg(test)] b: u8 } enum E { A, #[cfg(test)] B, C }");
        apply(&mut file);
        let counts: Vec<usize> = file
            .items
            .iter()
            .map(|item| match &item.input.data {
                syn::Data::Struct(data) => data.fields.len(),
                syn::Data::Enum(data) => data.variants.len(),
                syn::Data::Union(_) => 0,
            })
            .collect();
        assert_eq!(vec![1, 2], counts);
    }
}
