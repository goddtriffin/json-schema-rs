//! `#[cfg]` and `#[cfg_attr]` as a build with no cfg set sees them: an item, field or variant
//! whose `cfg` is false is left out, a `cfg_attr` whose predicate holds is replaced by its
//! attributes and one whose predicate fails is dropped, and returned when it held something the
//! derive reads.
//!
//! A predicate is `true`, `false`, a name (`test`, `unix`) or a name with a value (`feature =
//! "x"`), the last two false since nothing is set, combined by `not`, `all` and `any`. A
//! predicate this cannot read is taken as true, so the item stays and any problem in it is still
//! reported.

use json_schema_rs_reverse_core::source::{
    ConstItem, ImplHead, Scope, ScopeId, SourceFile, SourceItem, TypeAlias, UseEntry,
};
use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use std::collections::HashMap;
use syn::parse::Parser as _;
use syn::punctuated::{Pair, Punctuated};
use syn::spanned::Spanned as _;
use syn::{Attribute, Data, DeriveInput, Field, Fields, Meta, Path, Token, Variant};

/// The most levels of `not`, `all` and `any` read in a predicate.
const PREDICATE_LIMIT: usize = 64;

/// A `cfg_attr` whose predicate fails, holding attributes the derive would read.
pub(super) struct Inactive {
    /// The attribute.
    pub(super) span: Span,
    /// The predicate, as written.
    pub(super) condition: String,
    /// Whether it holds a `derive(ToJsonSchema)`.
    pub(super) derives: bool,
    /// Whether it holds a `serde` or `json_schema` attribute.
    pub(super) describes: bool,
}

/// The dropped `cfg_attr`s the derive would have read, by the index of the item they are on (or
/// in).
pub(super) type Dropped = HashMap<usize, Vec<Inactive>>;

/// Applies `cfg` and `cfg_attr` to the file, and gives what it dropped.
pub(super) fn apply(file: &mut SourceFile) -> Dropped {
    // A scope comes after the one it is in.
    let mut unread: Vec<Inactive> = Vec::new();
    let mut removed: bool = false;
    for index in 0..file.scopes.len() {
        let outer: bool = file.scopes[index]
            .parent
            .is_some_and(|parent: ScopeId| file.scopes[parent.index()].removed);
        let scope: &mut Scope = &mut file.scopes[index];
        scope.removed = outer || !expand(&mut scope.cfgs, &mut unread);
        removed |= scope.removed;
    }
    if removed {
        let scopes: &[Scope] = &file.scopes;
        let stays = |scope: ScopeId| !scopes[scope.index()].removed;
        file.items.retain(|item: &SourceItem| stays(item.scope));
        file.aliases.retain(|alias: &TypeAlias| stays(alias.scope));
        file.uses.retain(|entry: &UseEntry| stays(entry.scope));
        file.impls.retain(|head: &ImplHead| stays(head.scope));
        file.consts.retain(|item: &ConstItem| stays(item.scope));
    }
    file.uses
        .retain_mut(|entry: &mut UseEntry| expand(&mut entry.cfgs, &mut unread));
    file.consts
        .retain_mut(|item: &mut ConstItem| expand(&mut item.cfgs, &mut unread));
    file.aliases
        .retain_mut(|alias: &mut TypeAlias| expand(&mut alias.item.attrs, &mut unread));
    file.impls
        .retain_mut(|head: &mut ImplHead| expand(&mut head.item.attrs, &mut unread));
    let mut inactive: Dropped = HashMap::new();
    let mut index: usize = 0;
    file.items.retain_mut(|item: &mut SourceItem| {
        let mut dropped: Vec<Inactive> = Vec::new();
        let conditional: bool = item.input.attrs.iter().any(is_cfg);
        if !expand(&mut item.input.attrs, &mut dropped) {
            return false;
        }
        strip_members(&mut item.input, &mut dropped);
        if conditional {
            item.derives = derives_to_json_schema(&item.input.attrs);
        }
        if !dropped.is_empty() {
            inactive.insert(index, dropped);
        }
        index += 1;
        true
    });
    inactive
}

/// Leaves out the fields and variants whose `cfg` is false, and expands their `cfg_attr`s.
fn strip_members(input: &mut DeriveInput, dropped: &mut Vec<Inactive>) {
    match &mut input.data {
        Data::Struct(data) => strip_fields(&mut data.fields, dropped),
        Data::Enum(data) => {
            strip(
                &mut data.variants,
                |variant: &mut Variant| &mut variant.attrs,
                dropped,
            );
            for variant in &mut data.variants {
                strip_fields(&mut variant.fields, dropped);
            }
        }
        Data::Union(data) => strip(
            &mut data.fields.named,
            |field: &mut Field| &mut field.attrs,
            dropped,
        ),
    }
}

/// Leaves out the fields whose `cfg` is false.
fn strip_fields(fields: &mut Fields, dropped: &mut Vec<Inactive>) {
    let list: &mut Punctuated<Field, Token![,]> = match fields {
        Fields::Named(named) => &mut named.named,
        Fields::Unnamed(unnamed) => &mut unnamed.unnamed,
        Fields::Unit => return,
    };
    strip(list, |field: &mut Field| &mut field.attrs, dropped);
}

/// Leaves out the members of `list` whose `cfg` is false.
fn strip<T>(
    list: &mut Punctuated<T, Token![,]>,
    attributes: impl Fn(&mut T) -> &mut Vec<Attribute>,
    dropped: &mut Vec<Inactive>,
) {
    if !list
        .iter_mut()
        .any(|member: &mut T| attributes(member).iter().any(is_cfg))
    {
        return;
    }
    *list = std::mem::take(list)
        .into_pairs()
        .filter_map(|pair: Pair<T, Token![,]>| {
            let (mut member, comma): (T, Option<Token![,]>) = pair.into_tuple();
            expand(attributes(&mut member), dropped).then(|| Pair::new(member, comma))
        })
        .collect();
}

/// Whether `attr` is a `cfg` or `cfg_attr`.
fn is_cfg(attr: &Attribute) -> bool {
    attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr")
}

/// Expands the `cfg_attr`s of `attrs` (nested ones included) and drops the `cfg`s that hold;
/// false when a `cfg` fails, so the owner is left out. A `cfg_attr` that fails goes to `dropped`
/// when the derive would have read what it holds.
fn expand(attrs: &mut Vec<Attribute>, dropped: &mut Vec<Inactive>) -> bool {
    if !attrs.iter().any(is_cfg) {
        return true;
    }
    let mark: usize = dropped.len();
    let mut out: Vec<Attribute> = Vec::with_capacity(attrs.len());
    // Each `cfg_attr` adds the attributes it holds in its place, which may be `cfg_attr`s
    // again; the stack keeps their order.
    let mut stack: Vec<Attribute> = std::mem::take(attrs);
    stack.reverse();
    while let Some(attr) = stack.pop() {
        if attr.path().is_ident("cfg") {
            if let Meta::List(list) = &attr.meta
                && !holds(list.tokens.clone())
            {
                dropped.truncate(mark);
                return false;
            }
        } else if attr.path().is_ident("cfg_attr") {
            let Some((predicate, metas)) = cfg_attr_parts(&attr.meta) else {
                out.push(attr);
                continue;
            };
            if holds(predicate.clone()) {
                for meta in metas.into_iter().rev() {
                    stack.push(Attribute {
                        pound_token: attr.pound_token,
                        style: attr.style,
                        bracket_token: attr.bracket_token,
                        meta,
                    });
                }
            } else {
                dropped.extend(inactive(attr.span(), &predicate, metas));
            }
        } else {
            out.push(attr);
        }
    }
    *attrs = out;
    true
}

/// The predicate and attributes of `cfg_attr(predicate, attr, ...)`.
fn cfg_attr_parts(meta: &Meta) -> Option<(TokenStream, Vec<Meta>)> {
    let Meta::List(list) = meta else {
        return None;
    };
    let mut tokens = list.tokens.clone().into_iter();
    let predicate: TokenStream = tokens
        .by_ref()
        .take_while(|token: &TokenTree| !is_comma(token))
        .collect();
    let metas: Punctuated<Meta, Token![,]> =
        Punctuated::parse_terminated.parse2(tokens.collect()).ok()?;
    Some((predicate, metas.into_iter().collect()))
}

/// The record of a `cfg_attr` at `span` that fails on `predicate`, if the derive reads any of
/// `metas`.
fn inactive(span: Span, predicate: &TokenStream, metas: Vec<Meta>) -> Option<Inactive> {
    let mut derives: bool = false;
    let mut describes: bool = false;
    let mut rest: Vec<Meta> = metas;
    while let Some(meta) = rest.pop() {
        let path: &Path = meta.path();
        describes |= path.is_ident("serde") || path.is_ident("json_schema");
        derives |= derive_holds_to_json_schema(&meta);
        if path.is_ident("cfg_attr")
            && let Some((_, metas)) = cfg_attr_parts(&meta)
        {
            rest.extend(metas);
        }
    }
    (derives || describes).then(|| Inactive {
        span,
        condition: predicate
            .span()
            .source_text()
            .unwrap_or_else(|| predicate.to_string()),
        derives,
        describes,
    })
}

/// Whether `token` is a `,`.
fn is_comma(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == ',')
}

/// Whether a `cfg` predicate holds with nothing set.
fn holds(predicate: TokenStream) -> bool {
    value_of(predicate, PREDICATE_LIMIT).unwrap_or(true)
}

/// Whether `predicate` holds, reading at most `depth` levels; `None` when this cannot tell.
fn value_of(predicate: TokenStream, depth: usize) -> Option<bool> {
    let tokens: Vec<TokenTree> = predicate.into_iter().collect();
    match tokens.as_slice() {
        [TokenTree::Ident(name)] => Some(name == "true"),
        [
            TokenTree::Ident(_),
            TokenTree::Punct(equals),
            TokenTree::Literal(_),
        ] if equals.as_char() == '=' => Some(false),
        [TokenTree::Ident(name), TokenTree::Group(group)]
            if group.delimiter() == Delimiter::Parenthesis =>
        {
            let depth: usize = depth.checked_sub(1)?;
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let mut values = inner
                .split(is_comma)
                .filter(|part: &&[TokenTree]| !part.is_empty())
                .map(|part: &[TokenTree]| value_of(part.iter().cloned().collect(), depth));
            if name == "not" {
                let value: Option<bool> = values.next()?;
                values.next().is_none().then_some(!value?)
            } else if name == "all" || name == "any" {
                // One `false` settles `all`, one `true` settles `any`, whatever the others are.
                let settles: bool = name == "any";
                let mut result: Option<bool> = Some(!settles);
                for value in values {
                    if value == Some(settles) {
                        return value;
                    }
                    result = result.and(value);
                }
                result
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether `meta` is a `derive` that lists `ToJsonSchema` (any path ending in it).
fn derive_holds_to_json_schema(meta: &Meta) -> bool {
    meta.path().is_ident("derive")
        && matches!(meta, Meta::List(list) if list
        .parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
        .is_ok_and(|paths: Punctuated<Path, Token![,]>| {
            paths.iter().any(|path: &Path| {
                path.segments
                    .last()
                    .is_some_and(|segment: &syn::PathSegment| segment.ident == "ToJsonSchema")
            })
        }))
}

/// Whether `attrs` derive `ToJsonSchema`.
fn derives_to_json_schema(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr: &Attribute| derive_holds_to_json_schema(&attr.meta))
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
