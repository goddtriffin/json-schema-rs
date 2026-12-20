use super::{
    DiagnosticKind, ImplTrait, LineColumn, ScopeId, ScopeKind, SourceDiagnostic, SourceFile,
    SourceSpan, UseEntry, UseTarget, decode, scan,
};
use quote::ToTokens as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where `diagnostic` is.
fn place(diagnostic: &SourceDiagnostic) -> &SourceSpan {
    diagnostic.span.as_ref().expect("a place in the text")
}

/// The scope path of the item named `name`, joined with `::` ("" for the root).
fn path_of(file: &SourceFile, name: &str) -> String {
    let item = file
        .items
        .iter()
        .find(|item| item.input.ident == name)
        .unwrap_or_else(|| panic!("no item `{name}`"));
    file.scope_path(item.scope)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<String>>()
        .join("::")
}

/// `use` entries as `scope_path|prefix|name as rename` or `scope_path|prefix|*`.
fn uses(file: &SourceFile) -> Vec<String> {
    file.uses
        .iter()
        .map(|entry: &UseEntry| {
            let scope: String = file
                .scope_path(entry.scope)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<String>>()
                .join("::");
            let mut prefix: String = if entry.leading_colon {
                "::".to_owned()
            } else {
                String::new()
            };
            prefix.push_str(
                &entry
                    .prefix
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<String>>()
                    .join("::"),
            );
            let target: String = match &entry.target {
                UseTarget::Name { name, rename: None } => name.to_string(),
                UseTarget::Name {
                    name,
                    rename: Some(rename),
                } => format!("{name} as {rename}"),
                UseTarget::Glob { .. } => "*".to_owned(),
            };
            format!("{scope}|{prefix}|{target}")
        })
        .collect()
}

#[test]
fn items_in_modules_and_function_bodies_carry_their_scope() {
    let file: SourceFile = scan(
        "#[derive(ToJsonSchema)] pub struct Top;
         mod a {
             pub(crate) mod b { #[derive(json_schema_rs::ToJsonSchema)] struct Deep { x: u8 } }
             fn f() -> impl Iterator<Item = u8> + use<> {
                 let p: *const u8 = std::ptr::null();
                 #[derive(ToJsonSchema)] enum Local { A }
                 fn g<F: Fn() -> u8>(_: F) { struct Inner(u8); }
             }
         }
         mod elsewhere;
         struct NotDerived<'a, T: 'static>(&'a T);
         union U { a: u8 }",
    );
    assert_eq!(file.diagnostics, Vec::<SourceDiagnostic>::new());
    let names: Vec<String> = file
        .items
        .iter()
        .map(|item| item.input.ident.to_string())
        .collect();
    assert_eq!(names, ["Top", "Deep", "Local", "Inner", "NotDerived", "U"]);
    assert_eq!(path_of(&file, "Top"), "");
    assert_eq!(path_of(&file, "Deep"), "a::b");
    assert_eq!(path_of(&file, "Local"), "a::f");
    assert_eq!(path_of(&file, "Inner"), "a::f::g");
    let derives: Vec<bool> = file.items.iter().map(|item| item.derives).collect();
    assert_eq!(derives, [true, true, true, false, false, false]);
    let kinds: Vec<(String, ScopeKind)> = file
        .scopes
        .iter()
        .skip(1)
        .map(|scope| (scope.name.as_ref().expect("named").to_string(), scope.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("a".to_owned(), ScopeKind::Module { inline: true }),
            ("b".to_owned(), ScopeKind::Module { inline: true }),
            ("f".to_owned(), ScopeKind::Function),
            ("g".to_owned(), ScopeKind::Function),
            ("elsewhere".to_owned(), ScopeKind::Module { inline: false }),
        ]
    );
    // `g`'s body sees `f`'s and `a`'s items, not the root's; `b` sees only its own.
    let g: ScopeId = file.items[3].scope;
    let a: ScopeId = file.items[1].scope;
    assert!(file.is_visible_from(file.items[2].scope, g));
    assert!(
        file.is_visible_from(
            file.scope(file.scope(g).parent.expect("f"))
                .parent
                .expect("a"),
            g
        )
    );
    assert!(!file.is_visible_from(ScopeId::ROOT, g));
    assert!(!file.is_visible_from(ScopeId::ROOT, a));
}

#[test]
fn blocks_in_function_bodies_are_scopes_without_a_name() {
    let file: SourceFile = scan(
        "fn h() {
             struct Item;
             let x = { struct Item; if true { struct Deeper; } };
             let c = || { struct InClosure; };
             let d = async move { struct InAsync; };
         }
         const C: () = { struct InConst; };",
    );
    assert_eq!(file.diagnostics, Vec::<SourceDiagnostic>::new());
    let found: Vec<(String, ScopeKind, String)> = file
        .items
        .iter()
        .map(|item| {
            (
                item.input.ident.to_string(),
                file.scope(item.scope).kind,
                file.scope_path(item.scope)
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<String>>()
                    .join("::"),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("Item".to_owned(), ScopeKind::Function, "h".to_owned()),
            ("Item".to_owned(), ScopeKind::Block, "h".to_owned()),
            ("Deeper".to_owned(), ScopeKind::Block, "h".to_owned()),
        ]
    );
    // The block sees the function's items; the function does not see the block's.
    assert!(file.is_visible_from(file.items[0].scope, file.items[1].scope));
    assert!(!file.is_visible_from(file.items[1].scope, file.items[0].scope));
}

#[test]
fn use_renames_globs_self_and_groups() {
    let file: SourceFile = scan(
        "use std::collections::HashMap as Map;
         use ::serde::Deserialize;
         pub use crate::model::{self, inner::*, Page as P, nested::{A, B as _}};
         fn f() { use super::Thing; }",
    );
    assert_eq!(file.diagnostics, Vec::<SourceDiagnostic>::new());
    assert_eq!(
        uses(&file),
        [
            "|std::collections|HashMap as Map",
            "|::serde|Deserialize",
            "|crate|model",
            "|crate::model::inner|*",
            "|crate::model|Page as P",
            "|crate::model::nested|A",
            "|crate::model::nested|B as _",
            "f|super|Thing",
        ]
    );
}

#[test]
fn aliases_impls_and_consts() {
    let file: SourceFile = scan(
        "type Root = Page<User>;
         pub type Pair<T> = (T, T);
         impl ToJsonSchema for Hand { fn json_schema() {} }
         impl<T> json_schema_rs::ToJsonSchemaKey for Key<T> where T: Copy {}
         impl Plain { const C: u8 = 1; }
         impl<F: Fn() -> u8> Display for Wrap<F> {}
         const N: usize = 3;
         const M: usize = N * 2;
         pub const fn make() -> u8 { const INNER: u8 = 0x10; INNER }
         const _: () = ();
         const S: Point = Point { x: 1 };
         const L: usize = 7;",
    );
    assert_eq!(file.diagnostics, Vec::<SourceDiagnostic>::new());
    let aliases: Vec<String> = file
        .aliases
        .iter()
        .map(|alias| format!("{} = {}", alias.item.ident, alias.item.ty.to_token_stream()))
        .collect();
    assert_eq!(aliases, ["Root = Page < User >", "Pair = (T , T)"]);
    let impls: Vec<(ImplTrait, String)> = file
        .impls
        .iter()
        .map(|head| (head.trait_, head.item.self_ty.to_token_stream().to_string()))
        .collect();
    assert_eq!(
        impls,
        [
            (ImplTrait::ToJsonSchema, "Hand".to_owned()),
            (ImplTrait::ToJsonSchemaKey, "Key < T >".to_owned()),
        ]
    );
    let consts: Vec<(String, Option<u128>, Vec<String>)> = file
        .consts
        .iter()
        .map(|item| {
            (
                item.ident.to_string(),
                item.value,
                file.scope_path(item.scope)
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        consts,
        [
            ("N".to_owned(), Some(3), vec![]),
            ("M".to_owned(), None, vec![]),
            ("INNER".to_owned(), Some(16), vec!["make".to_owned()]),
            ("_".to_owned(), None, vec![]),
            ("S".to_owned(), None, vec![]),
            ("L".to_owned(), Some(7), vec![]),
        ]
    );
}

#[test]
fn a_syntax_error_in_one_item_keeps_the_others() {
    let file: SourceFile = scan(
        "#[derive(ToJsonSchema)]
struct Broken { a: }
#[derive(ToJsonSchema)]
struct Half
#[derive(ToJsonSchema)]
struct Fine { b: u8 }
",
    );
    let names: Vec<String> = file
        .items
        .iter()
        .map(|item| item.input.ident.to_string())
        .collect();
    assert_eq!(names, ["Fine"]);
    let problems: Vec<(DiagnosticKind, String, LineColumn)> = file
        .diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.kind,
                diagnostic.message.clone(),
                place(diagnostic).start,
            )
        })
        .collect();
    assert_eq!(
        problems,
        [
            (
                DiagnosticKind::Syntax,
                "struct `Broken` is not valid Rust syntax: unexpected end of input, expected one \
                 of: `for`, parentheses, `unsafe`, `fn`, `extern`, identifier, `::`, `<`, `dyn`, \
                 square brackets, `*`, `&`, `!`, `impl`, `_`, lifetime"
                    .to_owned(),
                LineColumn {
                    line: 2,
                    column: 20
                },
            ),
            (
                DiagnosticKind::Syntax,
                "struct `Half` is not valid Rust syntax: unexpected end of input, expected one \
                 of: `where`, parentheses, curly braces, `;`"
                    .to_owned(),
                LineColumn { line: 4, column: 8 },
            ),
        ]
    );
    assert!(
        file.diagnostics
            .iter()
            .all(|diagnostic| diagnostic.help.is_some())
    );
}

#[test]
fn positions_after_a_byte_order_mark_crlf_and_multi_byte_characters() {
    // Line 3 holds `é` (2 bytes) and `🎉` (4 bytes, one character) before the error.
    let text: &str =
        "\u{feff}// first\r\n/* é 🎉 */ struct Bad { a: u8 b: u8 }\r\nstruct Fine;\r\n";
    let file: SourceFile = scan(text);
    assert_eq!(file.items.len(), 1);
    assert_eq!(file.diagnostics.len(), 1);
    let diagnostic: &SourceDiagnostic = &file.diagnostics[0];
    // `b` is the 30th character of line 2 (the BOM is not counted).
    assert_eq!(
        place(diagnostic).start,
        LineColumn {
            line: 2,
            column: 30
        }
    );
    assert_eq!(
        place(diagnostic).end,
        LineColumn {
            line: 2,
            column: 31
        }
    );
    assert_eq!(&text[place(diagnostic).bytes.clone()], "b");
    // The same text without the BOM and with LF: the same lines and columns.
    let plain: &str = "// first\n/* é 🎉 */ struct Bad { a: u8 b: u8 }\nstruct Fine;\n";
    let file: SourceFile = scan(plain);
    assert_eq!(
        place(&file.diagnostics[0]).start,
        LineColumn {
            line: 2,
            column: 30
        }
    );
    assert_eq!(&plain[place(&file.diagnostics[0]).bytes.clone()], "b");
}

#[test]
fn diagnostics_from_spans_of_parsed_items() {
    let text: &str = "\u{feff}mod m {\n    struct Ünïcode { field: u8 }\n}\n";
    let file: SourceFile = scan(text);
    let item = &file.items[0];
    let diagnostic: SourceDiagnostic = file.diagnostic(
        DiagnosticKind::NoDerive,
        item.input.ident.span(),
        "`Ünïcode` does not derive `ToJsonSchema`".to_owned(),
        None,
    );
    assert_eq!(
        place(&diagnostic).start,
        LineColumn {
            line: 2,
            column: 12
        }
    );
    assert_eq!(
        place(&diagnostic).end,
        LineColumn {
            line: 2,
            column: 19
        }
    );
    assert_eq!(&text[place(&diagnostic).bytes.clone()], "Ünïcode");
}

#[test]
fn text_that_does_not_lex_points_at_the_cause() {
    let cases: [(&str, &str, LineColumn); 5] = [
        (
            "struct A { a: u8 }\nfn f() {\n    let c = '}';\n",
            "`{` is never closed",
            LineColumn { line: 2, column: 8 },
        ),
        (
            "struct A;\n}\n",
            "`}` closes nothing",
            LineColumn { line: 2, column: 1 },
        ),
        (
            "struct A(\n    u8,\n];",
            "`]` closes the `(` at line 1, column 9",
            LineColumn { line: 3, column: 1 },
        ),
        (
            "/// é\nconst S: &str = r#\"open \"# ; const T: &str = \"never",
            "this string literal is never closed",
            LineColumn {
                line: 2,
                column: 46,
            },
        ),
        (
            "struct A; /* /* */",
            "this block comment is never closed",
            LineColumn {
                line: 1,
                column: 11,
            },
        ),
    ];
    for (text, message, start) in cases {
        let file: SourceFile = scan(text);
        assert!(file.items.is_empty(), "{text}");
        assert_eq!(file.diagnostics.len(), 1, "{text}");
        let diagnostic: &SourceDiagnostic = &file.diagnostics[0];
        assert_eq!(diagnostic.kind, DiagnosticKind::Syntax);
        assert!(
            diagnostic.message.starts_with(message),
            "{text}: {}",
            diagnostic.message
        );
        assert_eq!(place(&diagnostic).start, start, "{text}");
        assert!(diagnostic.help.is_some());
    }
}

#[test]
fn bytes_that_are_not_utf8_are_a_diagnostic_at_the_first_one() {
    let expected: (DiagnosticKind, SourceSpan) = (
        DiagnosticKind::Encoding,
        SourceSpan {
            start: LineColumn { line: 2, column: 8 },
            end: LineColumn { line: 2, column: 9 },
            bytes: 20..21,
        },
    );
    let error: SourceDiagnostic =
        decode(b"\xef\xbb\xbfstruct A;\nstruct \xff;").expect_err("0xff is never UTF-8");
    let actual: (DiagnosticKind, SourceSpan) = (error.kind, place(&error).clone());
    assert_eq!(expected, actual);
}

#[test]
fn utf8_bytes_are_their_text() {
    let expected: Result<&str, SourceDiagnostic> = Ok("struct \u{c9};");
    let actual: Result<&str, SourceDiagnostic> = decode("struct \u{c9};".as_bytes());
    assert_eq!(expected, actual);
}

#[test]
fn repeated_scans_do_not_grow_the_span_map() {
    let text: &str = "#[derive(ToJsonSchema)] struct A { a: u8 }";
    let first: String = format!("{:?}", scan(text).items[0].input.ident.span());
    for _ in 0..1_000 {
        let _: SourceFile = scan(text);
    }
    // Spans index the thread's source map: a map that kept every text would place the 1,001st
    // copy far past the first.
    let last: String = format!("{:?}", scan(text).items[0].input.ident.span());
    assert_eq!(first, last);
}

#[test]
#[should_panic(expected = "after a later scan")]
fn positions_of_a_stale_file_are_refused() {
    let stale: SourceFile = scan("struct A;");
    let _: SourceFile = scan("struct B;");
    let _: SourceDiagnostic = stale.diagnostic(
        DiagnosticKind::NoDerive,
        stale.items[0].input.ident.span(),
        String::new(),
        None,
    );
}

/// The repository root (this crate's parent).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits in the repository")
        .to_path_buf()
}

/// The derive tests and the reverse page's examples scan with no diagnostic, and find as many
/// deriving items per file as the derive's expansion golden has rows.
#[test]
fn the_derive_corpus_scans_cleanly() {
    let root: PathBuf = repo_root();
    let golden: String = std::fs::read_to_string(
        root.join("json_schema_rs_macro/tests/fixtures/expansion_golden.tsv"),
    )
    .expect("the expansion golden");
    let mut expected: BTreeMap<String, usize> = BTreeMap::new();
    for line in golden.lines().skip(1) {
        let file: &str = line.split('\t').next().expect("a file column");
        *expected.entry(file.to_owned()).or_default() += 1;
    }
    let mut files: Vec<String> = Vec::new();
    for (directory, prefix) in [
        ("json_schema_rs_macro/tests", "derive_"),
        ("json_schema_rs_website/reverse", ""),
    ] {
        for entry in std::fs::read_dir(root.join(directory)).expect("corpus directory") {
            let name: String = entry
                .expect("corpus entry")
                .file_name()
                .into_string()
                .expect("UTF-8 name");
            if name.starts_with(prefix)
                && Path::new(&name)
                    .extension()
                    .is_some_and(|extension| extension == "rs")
            {
                files.push(format!("{directory}/{name}"));
            }
        }
    }
    files.sort();
    assert!(files.len() > 30, "{files:?}");
    for path in files {
        let text: String = std::fs::read_to_string(root.join(&path)).expect("corpus file");
        let file: SourceFile = scan(&text);
        assert_eq!(file.diagnostics, Vec::<SourceDiagnostic>::new(), "{path}");
        let derived: usize = file.items.iter().filter(|item| item.derives).count();
        assert_eq!(
            derived,
            expected.get(&path).copied().unwrap_or_default(),
            "{path}"
        );
    }
}
