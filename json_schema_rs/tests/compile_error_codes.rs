//! Every compile error of the macros and of the reader they share has a code of the registry
//! (DESIGN.md, *Diagnostics*). Neither crate can depend on this one without the macro's `codegen`
//! feature, so the checks are here: the reader's own table of codes against the registry, and the
//! two crates' sources for an error made without a label.

use json_schema_rs::diagnostics;
use json_schema_rs_reverse_core::codes::{self, Code};
use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use std::path::{Path, PathBuf};

/// The file whose helpers make the labels, so its own errors have none.
const LABELS: &str = "json_schema_rs_reverse_core/src/codes.rs";

/// What may stand without a label, by file: `check_text`'s error is only ever the end of
/// another, labelled message, and one function turns the errors into tokens, through `coded`.
const EXPECTED: [&str; 2] = [
    "json_schema_rs_macro/src/lib.rs: to_compile_error",
    "json_schema_rs_reverse_core/src/depth.rs: Error::new",
];

#[test]
fn the_reader_s_codes_are_the_registry_s() {
    let expected: Vec<(&str, Option<&str>)> = codes::ALL
        .iter()
        .map(|code: &Code| (code.code, Some(code.name)))
        .collect();
    let actual: Vec<(&str, Option<&str>)> = codes::ALL
        .iter()
        .map(|code: &Code| {
            let entry: Option<&str> = diagnostics::ALL
                .iter()
                .find(|entry| entry.code == code.code)
                .map(|entry| entry.name);
            (code.code, entry)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn every_compile_error_is_labelled() {
    let workspace: &Path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the workspace");
    let mut actual: Vec<String> = Vec::new();
    for source in [
        "json_schema_rs_macro/src",
        "json_schema_rs_reverse_core/src",
    ] {
        for path in rust_files(&workspace.join(source)) {
            let file: String = path
                .strip_prefix(workspace)
                .expect("a file of the workspace")
                .to_string_lossy()
                .replace('\\', "/");
            if file == LABELS || is_test_file(&path) {
                continue;
            }
            let text: String = std::fs::read_to_string(&path).expect("a source file");
            let found: Vec<String> = unlabelled(text.parse().expect("Rust"));
            actual.extend(found.iter().map(|what: &String| format!("{file}: {what}")));
        }
    }
    let expected: Vec<String> = EXPECTED.map(str::to_string).to_vec();
    assert_eq!(expected, actual);
}

#[test]
fn each_way_to_make_an_unlabelled_error_is_found() {
    let source: &str = r#"
        fn f() {
            Error::new(span, "a");
            syn::Error::new_spanned(&label, format!("b"));
            meta.error("c");
            Error::new(span, code.label("d"));
            meta.error(label(CODE, "e"));
            items.map(syn::Error::new_spanned);
            quote! { compile_error!("f") };
            parse_macro_input!(input as DeriveInput);
            error.into_compile_error();
        }
        #[cfg(test)]
        mod tests { fn g() { meta.error("h"); } }
    "#;
    let expected: Vec<&str> = vec![
        "Error::new",
        "Error::new_spanned",
        ".error",
        "Error::new_spanned",
        "compile_error!",
        "parse_macro_input!",
        "into_compile_error",
    ];
    let actual: Vec<String> = unlabelled(source.parse().expect("Rust"));
    assert_eq!(expected, actual);
}

/// The `.rs` files under `directory`, sorted.
fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<PathBuf> = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("a source directory") {
            let path: PathBuf = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether `path` is a module compiled only for tests, declared as one in its crate.
fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "expansion_golden.rs" || name == "source_tests.rs")
}

/// Every place in `tokens`, outside `#[cfg(test)]` modules, that makes an error without a label or
/// turns one into tokens, in source order.
fn unlabelled(tokens: TokenStream) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut pending: Vec<std::vec::IntoIter<TokenTree>> = vec![trees(tokens).into_iter()];
    while let Some(iter) = pending.last_mut() {
        let rest: &[TokenTree] = iter.as_slice();
        if is_test_module(rest) {
            // `#`, `[cfg(test)]`, `mod`, the name and the body.
            iter.nth(4);
            continue;
        }
        if let Some(what) = error_at(rest) {
            found.push(what);
        }
        match iter.next() {
            Some(TokenTree::Group(group)) => pending.push(trees(group.stream()).into_iter()),
            Some(_) => {}
            None => {
                pending.pop();
            }
        }
    }
    found
}

/// The way to make an error that `rest` starts with, if it has no label.
fn error_at(rest: &[TokenTree]) -> Option<String> {
    let ident = |index: usize| -> Option<String> {
        match rest.get(index) {
            Some(TokenTree::Ident(ident)) => Some(ident.to_string()),
            _ => None,
        }
    };
    let punct = |index: usize, wanted: char| -> bool {
        matches!(rest.get(index), Some(TokenTree::Punct(punct)) if punct.as_char() == wanted)
    };
    let arguments = |index: usize| -> Option<&Group> {
        match rest.get(index) {
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
                Some(group)
            }
            _ => None,
        }
    };
    let first: Option<String> = ident(0);
    match first.as_deref() {
        Some("Error") if punct(1, ':') && punct(2, ':') => {
            let method: String = ident(3).filter(|name: &String| name.starts_with("new"))?;
            // Passed as a function, it takes any message.
            let labelled: bool = arguments(4).is_some_and(has_label);
            (!labelled).then(|| format!("Error::{method}"))
        }
        Some("to_compile_error" | "into_compile_error") => first,
        Some("compile_error" | "parse_macro_input") if punct(1, '!') => {
            first.map(|name: String| format!("{name}!"))
        }
        None if punct(0, '.') && ident(1).as_deref() == Some("error") => {
            let labelled: bool = arguments(2).is_none_or(has_label);
            (!labelled).then(|| ".error".to_string())
        }
        _ => None,
    }
}

/// Whether the last of `arguments` is a call of `label`, or of a method `label`.
fn has_label(arguments: &Group) -> bool {
    let tokens: Vec<TokenTree> = trees(arguments.stream());
    let is_comma = |token: &TokenTree| -> bool {
        matches!(token, TokenTree::Punct(punct) if punct.as_char() == ',')
    };
    let last: &[TokenTree] = tokens
        .split(is_comma)
        .rfind(|argument: &&[TokenTree]| !argument.is_empty())
        .unwrap_or_default();
    matches!(
        last,
        [.., TokenTree::Ident(name), TokenTree::Group(group)]
            if name == "label" && group.delimiter() == Delimiter::Parenthesis
    )
}

/// Whether `rest` starts with `#[cfg(test)] mod name { … }`.
fn is_test_module(rest: &[TokenTree]) -> bool {
    matches!(
        rest,
        [
            TokenTree::Punct(hash),
            TokenTree::Group(attribute),
            TokenTree::Ident(keyword),
            TokenTree::Ident(_),
            TokenTree::Group(_),
            ..
        ] if hash.as_char() == '#'
            && attribute.stream().to_string().replace(' ', "") == "cfg(test)"
            && keyword == "mod"
    )
}

fn trees(tokens: TokenStream) -> Vec<TokenTree> {
    tokens.into_iter().collect()
}
