//! `from_rust` on text no build would accept: it always returns, with a diagnostic that says what
//! is wrong, however deep, odd or broken the text is.

use json_schema_rs::reverse_code_gen::from_rust::{
    DiagnosticKind, FromRust, FromRustError, FromRustOptions, RustSource, SourceDiagnostic,
    rust_to_json_schema,
};

/// The kinds and the spanned text (cut to 20 characters) of `text`'s diagnostics.
fn problems(text: &str) -> Vec<(DiagnosticKind, String)> {
    let result: Result<FromRust, FromRustError> =
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default());
    result
        .err()
        .map_or_default(|error: FromRustError| error.diagnostics)
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| {
            let at: String = diagnostic.span.map_or_else(String::new, |span| {
                text[span.bytes].chars().take(20).collect()
            });
            (diagnostic.kind, at)
        })
        .collect()
}

/// `open` `levels` times, `middle`, then `close` as often.
fn nested(levels: usize, open: &str, middle: &str, close: &str) -> String {
    format!("{}{middle}{}", open.repeat(levels), close.repeat(levels))
}

/// Every construct that nests, `levels` deep, in a file with the root `R`.
#[expect(clippy::too_many_lines, reason = "one line per construct")]
fn constructs(levels: usize) -> Vec<(&'static str, String)> {
    let n = |open: &str, middle: &str, close: &str| nested(levels, open, middle, close);
    let field = |ty: &str| format!("#[derive(ToJsonSchema)] struct R {{ a: {ty} }}");
    vec![
        ("generic arguments", field(&n("Vec<", "u8", ">"))),
        ("parentheses in a type", field(&n("(", "u8", ")"))),
        ("slices", field(&n("[", "u8", "]"))),
        ("tuples", field(&n("(", "u8", ",)"))),
        ("references", field(&n("&", "u8", ""))),
        ("references with lifetimes", field(&n("&'a ", "u8", ""))),
        ("raw pointers", field(&n("*const ", "u8", ""))),
        ("function pointers", field(&n("fn() -> ", "u8", ""))),
        ("function arguments", field(&n("fn(", "u8", ")"))),
        (
            "array length blocks",
            field(&format!("[u8; {}]", n("{", "3", "}"))),
        ),
        (
            "array length parentheses",
            field(&format!("[u8; {}]", n("(", "3", ")"))),
        ),
        ("array length arrays", field(&n("[u8; ", "3", "]"))),
        ("unary minus", field(&format!("[u8; {}]", n("-", "3", "")))),
        ("not", field(&format!("[u8; {}]", n("!", "3", "")))),
        ("sums", field(&format!("[u8; {}]", n("1 + ", "3", "")))),
        (
            "casts",
            field(&format!("[u8; {}]", n("", "3", " as usize"))),
        ),
        (
            "assignments",
            field(&format!("[u8; {}]", n("a = ", "3", ""))),
        ),
        ("ranges", field(&format!("[u8; {}]", n("..", "3", "")))),
        ("closures", field(&format!("[u8; {}]", n("|| ", "3", "")))),
        (
            "returns",
            field(&format!("[u8; {}]", n("return ", "3", ""))),
        ),
        (
            "method calls",
            field(&format!("[u8; {}]", n("", "a", ".b()"))),
        ),
        ("calls", field(&format!("[u8; {}]", n("", "a", "()")))),
        ("fields", field(&format!("[u8; {}]", n("", "a", ".b")))),
        ("questions", field(&format!("[u8; {}]", n("", "a", "?")))),
        (
            "else ifs",
            field(&format!("[u8; {}]", n("if a {} else ", "{}", ""))),
        ),
        (
            "discriminants",
            format!(
                "#[derive(ToJsonSchema)] enum R {{ A = {} }}",
                n("(", "3", ")")
            ),
        ),
        (
            "doc values",
            format!(
                "#[doc = {}] #[derive(ToJsonSchema)] struct R {{ a: u8 }}",
                n("(", "\"x\"", ")")
            ),
        ),
        (
            "json values",
            format!(
                "#[derive(ToJsonSchema)] enum R {{ #[json_schema(value = {})] A }}",
                n("[", "1", "]")
            ),
        ),
        (
            "use groups",
            format!("use {}; {}", n("a::{", "b", "}"), field("b")),
        ),
        (
            "use paths",
            format!("use {}; {}", n("a::", "b", ""), field("b")),
        ),
        (
            "cfg predicates",
            format!(
                "#[cfg({})] #[derive(ToJsonSchema)] struct R {{ a: u8 }}",
                n("not(", "a", ")")
            ),
        ),
        (
            "cfg attributes",
            format!(
                "#[{}] #[derive(ToJsonSchema)] struct R {{ a: u8 }}",
                n("cfg_attr(all(), ", "doc = \"x\"", ")")
            ),
        ),
        (
            "bounds",
            format!(
                "#[derive(ToJsonSchema)] struct R<T> where T: {} {{ a: T }}",
                n("Fn(", "u8", ")")
            ),
        ),
        (
            "visibility",
            format!(
                "#[derive(ToJsonSchema)] struct R {{ pub(in {}) a: u8 }}",
                n("a::", "b", "")
            ),
        ),
        (
            "from",
            format!(
                "#[derive(ToJsonSchema)] #[serde(from = \"{}\")] struct R {{ a: u8 }}",
                n("Vec<", "u8", ">")
            ),
        ),
        (
            "bound strings",
            format!(
                "#[derive(ToJsonSchema)] #[serde(bound = \"T: {}\")] struct R<T> {{ a: T }}",
                n("Fn(", "u8", ")")
            ),
        ),
        (
            "with",
            format!(
                "#[derive(ToJsonSchema)] struct R {{ #[serde(with = \"{}\")] a: u8 }}",
                n("a::<", "b", ">")
            ),
        ),
        ("modules", {
            let inner: &str = "#[derive(ToJsonSchema)] struct R { a: u8 }";
            n("mod m { ", inner, "}")
        }),
        ("function bodies", {
            let body: String = n("{ ", "struct A;", "}");
            format!("fn f() {body} {}", field("u8"))
        }),
        ("impl types", {
            format!("impl A for {} {{}} {}", n("Vec<", "u8", ">"), field("u8"))
        }),
        ("unreached types", {
            format!("struct A {{ a: {} }} {}", n("Vec<", "u8", ">"), field("u8"))
        }),
        ("type aliases", {
            format!("type A = {}; {}", n("Vec<", "u8", ">"), field("A"))
        }),
    ]
}

/// The smallest main thread of a platform the CLI and the page run on (Windows, wasm). syn's
/// frames are about ten times larger without optimization, so a debug build gets Linux's.
const STACK: usize = if cfg!(debug_assertions) {
    8 * 1024 * 1024
} else {
    1024 * 1024
};

#[test]
fn nesting_never_overflows_the_stack() {
    let run = || {
        for levels in [60, 120, 127, 128, 129, 200, 1_000, 100_000] {
            for (name, text) in constructs(levels) {
                // The last line before an overflow, which no panic message would name.
                eprintln!("{name}, {levels} levels");
                let _ = rust_to_json_schema(&RustSource::new(&text), &FromRustOptions::default());
            }
        }
    };
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(run)
        .expect("spawns")
        .join()
        .expect("no panic");
}

#[test]
fn nesting_past_the_limit_is_a_diagnostic_at_the_level_that_crosses_it() {
    let text: String = format!(
        "#[derive(ToJsonSchema)] struct R {{ a: {} }}",
        nested(1_000, "Vec<", "u8", ">")
    );
    let expected: Vec<(DiagnosticKind, String)> =
        vec![(DiagnosticKind::RecursionLimit, "<".to_owned())];
    let actual: Vec<(DiagnosticKind, String)> = problems(&text);
    assert_eq!(expected, actual);
}

#[test]
fn a_character_that_is_no_rust_token_is_a_syntax_diagnostic_at_it() {
    let cases: [(&str, &str); 5] = [
        ("struct A { a: u8\u{ff0c} b: u8 }", "\u{ff0c}"),
        ("struct A { a: \u{201c}x\u{201d} }", "\u{201c}"),
        ("struct A { a: u8 } \u{2192}", "\u{2192}"),
        ("struct A { a: u8 } \u{1f600} struct B;", "\u{1f600}"),
        ("\u{a0}\u{feff}struct A;", "\u{feff}"),
    ];
    for (text, at) in cases {
        let expected: Vec<(DiagnosticKind, String)> = vec![(DiagnosticKind::Syntax, at.to_owned())];
        let actual: Vec<(DiagnosticKind, String)> = problems(text);
        assert_eq!(expected, actual, "{text}");
    }
}
