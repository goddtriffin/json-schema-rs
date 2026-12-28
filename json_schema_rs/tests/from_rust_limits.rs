//! `from_rust` on text no build would accept: it always returns, with a diagnostic that says what
//! is wrong, however deep, odd or broken the text is.

use json_schema_rs::ReverseCodeGenSettings;
use json_schema_rs::reverse_code_gen::from_rust::{
    DiagnosticKind, FromRust, FromRustError, FromRustOptions, RustSource, SourceDiagnostic,
    rust_to_json_schema,
};
use std::path::PathBuf;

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

// ------------------------------------------------------------------------------ many types

/// `count` types `S0`, `S1`, ... of the form `item` (`$i` its number, `$n` the next one's), and
/// the last, which holds a `u8`.
fn chain(count: usize, item: &str) -> String {
    let text: String = (0..count)
        .map(|at: usize| {
            let next: String = (at + 1).to_string();
            item.replace("$i", &at.to_string()).replace("$n", &next) + "\n"
        })
        .collect();
    text + &format!("#[derive(ToJsonSchema)] struct S{count} {{ a: u8 }}")
}

/// Every way a type holds the next one of a [`chain`].
const LINKS: [&str; 9] = [
    "#[derive(ToJsonSchema)] struct S$i { a: S$n }",
    "#[derive(ToJsonSchema)] struct S$i { a: Vec<Option<S$n>> }",
    "#[derive(ToJsonSchema)] struct S$i(u8, S$n);",
    "#[derive(ToJsonSchema)] struct S$i(S$n);",
    "#[derive(ToJsonSchema)] #[serde(transparent)] struct S$i { a: S$n }",
    "#[derive(ToJsonSchema)] struct S$i { b$i: u8, #[serde(flatten)] a: S$n }",
    "#[derive(ToJsonSchema)] enum S$i { A(S$n), B }",
    "#[derive(ToJsonSchema)] #[serde(tag = \"t\")] enum S$i { A(S$n), B }",
    "#[derive(ToJsonSchema)] #[serde(from = \"S$n\")] struct S$i { a: u8 }",
];

/// The kinds and messages of the problems of `text` with `inline_subschemas` as given.
fn messages(text: &str, inline_subschemas: bool) -> Vec<(DiagnosticKind, String)> {
    let options: FromRustOptions<'_> = FromRustOptions {
        root: None,
        settings: ReverseCodeGenSettings {
            inline_subschemas,
            ..Default::default()
        },
    };
    rust_to_json_schema(&RustSource::new(text), &options)
        .err()
        .map_or_default(|error: FromRustError| error.diagnostics)
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| (diagnostic.kind, diagnostic.message))
        .collect()
}

#[test]
fn a_chain_of_types_is_generated_or_a_diagnostic_on_a_small_stack() {
    let run = || {
        for link in LINKS {
            for inline_subschemas in [false, true] {
                eprintln!("{link}, inline {inline_subschemas}");
                let actual: Vec<(DiagnosticKind, String)> =
                    messages(&chain(80, link), inline_subschemas);
                assert_eq!(Vec::<(DiagnosticKind, String)>::new(), actual);
                let long: Vec<(DiagnosticKind, String)> =
                    messages(&chain(2_000, link), inline_subschemas);
                assert!(
                    long.iter()
                        .all(|(kind, message): &(DiagnosticKind, String)| {
                            *kind == DiagnosticKind::RecursionLimit
                                && message.contains("nests types more than 256 deep")
                        })
                        && long.len() <= 1,
                    "{long:?}"
                );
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
fn a_chain_of_200_structs_is_generated() {
    let actual: Vec<(DiagnosticKind, String)> = messages(&chain(200, LINKS[0]), false);
    assert_eq!(Vec::<(DiagnosticKind, String)>::new(), actual);
}

#[test]
fn a_schema_that_doubles_at_each_type_is_a_diagnostic() {
    for link in [
        "#[derive(ToJsonSchema)] struct S$i { a: S$n, b: S$n }",
        "#[derive(ToJsonSchema)] enum S$i { A(S$n), B { a: S$n } }",
    ] {
        let actual: Vec<(DiagnosticKind, String)> = messages(&chain(40, link), true);
        assert_eq!(1, actual.len(), "{link}");
        assert_eq!(DiagnosticKind::RecursionLimit, actual[0].0);
        assert!(
            actual[0].1.contains("writes the same types in place"),
            "{actual:?}"
        );
    }
}

/// The error of a schema whose types are written in place too often, for the root of `text`.
fn copies_error(text: &str, inline_subschemas: bool) -> (DiagnosticKind, bool, String) {
    let options: FromRustOptions<'_> = FromRustOptions {
        root: None,
        settings: ReverseCodeGenSettings {
            inline_subschemas,
            ..Default::default()
        },
    };
    let error: FromRustError =
        rust_to_json_schema(&RustSource::new(text), &options).expect_err("too many copies");
    let [diagnostic]: [SourceDiagnostic; 1] = error.diagnostics.try_into().expect("one diagnostic");
    (
        diagnostic.kind,
        diagnostic
            .message
            .contains("writes the same types in place"),
        diagnostic.help.expect("a help"),
    )
}

/// Few schemas, with much in each: the size of a copy counts, not only how many schemas it holds.
#[test]
fn copies_of_a_type_with_large_values_are_a_diagnostic() {
    const LINK: &str =
        "#[derive(ToJsonSchema)] #[json_schema(inline)] struct S$i { a: S$n, b: S$n }";
    const LAST: &str = "#[derive(ToJsonSchema)] struct S13 { a: u8 }";
    let numbers: String = "1,".repeat(20_000);
    let text: String = "x".repeat(100_000);
    let variants: String = joined(20_000, |n: usize| format!("V{n},"));
    let leaves: [String; 5] = [
        format!("#[json_schema(inline, example = [{numbers}])] struct S13 {{ a: u8 }}"),
        format!("#[json_schema(inline)] enum S13 {{ {variants} }}"),
        format!(
            "#[json_schema(inline)] struct S13 {{ #[json_schema(default = \"{text}\")] a: String }}"
        ),
        format!("#[json_schema(inline, description = \"{text}\")] struct S13 {{ a: u8 }}"),
        // A newtype of a definition: a `$ref` with the examples beside it.
        format!(
            "#[json_schema(inline, example = [{numbers}])] struct S13(D); \
             #[derive(ToJsonSchema)] struct D {{ a: u8 }}"
        ),
    ];
    let expected: (DiagnosticKind, bool, String) = (
        DiagnosticKind::RecursionLimit,
        true,
        "turn `inline_subschemas` off, remove `#[json_schema(inline)]`, or use a field in place \
         of a `#[serde(flatten)]`"
            .to_owned(),
    );
    for leaf in leaves {
        let source: String =
            chain(13, LINK).replace(LAST, &format!("#[derive(ToJsonSchema)] {leaf}"));
        let actual: (DiagnosticKind, bool, String) = copies_error(&source, false);
        assert_eq!(expected, actual, "{}", &leaf[..60]);
    }
    let link: &str = "#[derive(ToJsonSchema)] struct S$i { a: S$n, b: S$n }";
    let source: String = chain(13, link).replace(
        LAST,
        &format!("#[derive(ToJsonSchema)] enum S13 {{ {variants} }}"),
    );
    let actual: (DiagnosticKind, bool, String) = copies_error(&source, true);
    assert_eq!(expected, actual);
}

/// A large value held once, or a few times, is no reason to refuse a schema.
#[test]
fn a_few_copies_of_a_large_value_are_generated() {
    let numbers: String = "1,".repeat(20_000);
    let text: String = format!(
        "#[derive(ToJsonSchema)] struct R {{ a: A, b: Vec<A>, c: Option<A> }}
        #[derive(ToJsonSchema)] #[json_schema(inline, example = [{numbers}])] struct A {{ a: u8 }}"
    );
    let actual: Vec<(DiagnosticKind, String)> = messages(&text, false);
    assert_eq!(Vec::<(DiagnosticKind, String)>::new(), actual);
}

#[test]
fn a_chain_too_deep_names_the_type_where_it_crosses_the_limit() {
    let run = || -> Vec<(DiagnosticKind, String)> {
        messages(
            &chain(1_000, "#[derive(ToJsonSchema)] struct S$i(u8, S$n);"),
            false,
        )
    };
    let actual: Vec<(DiagnosticKind, String)> = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(run)
        .expect("spawns")
        .join()
        .expect("no panic");
    let expected: Vec<(DiagnosticKind, String)> = vec![(
        DiagnosticKind::RecursionLimit,
        "the schema of `S0` nests types more than 256 deep, at `crate::S256`".to_owned(),
    )];
    assert_eq!(expected, actual);
}

/// `line` of each of `0..count`, one after another.
fn joined(count: usize, line: impl Fn(usize) -> String) -> String {
    let mut out: String = String::new();
    for n in 0..count {
        out.push_str(&line(n));
    }
    out
}

/// `count` types that each hold a type of 30 fields of 10 optional strings, and a root that
/// holds all of them: written in place, about 330 schemas per type.
fn shared_meta(count: usize) -> String {
    let strings: String = joined(10, |n: usize| format!("s{n}: Option<String>, "));
    let leaves: String = joined(30, |n: usize| format!("m{n}: Leaf, "));
    let types: String = joined(count, |n: usize| {
        format!("#[derive(ToJsonSchema)] struct T{n} {{ meta: Meta, x{n}: u8 }}\n")
    });
    let fields: String = joined(count, |n: usize| format!("t{n}: T{n}, "));
    format!(
        "#[derive(ToJsonSchema)] struct Root {{ {fields} }}\n{types}\
         #[derive(ToJsonSchema)] struct Meta {{ {leaves} }}\n\
         #[derive(ToJsonSchema)] struct Leaf {{ {strings} }}"
    )
}

#[test]
fn a_type_many_types_hold_is_written_in_place_in_each() {
    let actual: Vec<(DiagnosticKind, String)> = messages(&shared_meta(300), true);
    assert_eq!(Vec::<(DiagnosticKind, String)>::new(), actual);
}

/// The compiled derive builds the same enums (`derive_shared_payloads.rs`): a payload two variants
/// hold is one definition, so each type adds as much as the one before.
#[test]
fn nested_enums_that_share_payloads_are_generated() {
    for link in [
        "#[derive(ToJsonSchema)] #[serde(tag = \"t$i\")] enum S$i { A(Box<S$n>), B(Box<S$n>), C { c: Vec<S$i> } }",
        "#[derive(ToJsonSchema)] #[serde(tag = \"t$i\", deny_unknown_fields)] enum S$i { A(S$n), B(S$n) }",
        "#[derive(ToJsonSchema)] #[serde(tag = \"t\")] enum S$i { A(S$n), B(S$n) }",
        "#[derive(ToJsonSchema)] #[serde(untagged)] enum S$i { A { #[serde(flatten)] a: S$n }, B { #[serde(flatten)] a: S$n } }",
    ] {
        let actual: Vec<(DiagnosticKind, String)> = messages(&chain(24, link), false);
        assert_eq!(Vec::<(DiagnosticKind, String)>::new(), actual, "{link}");
    }
}

/// Each type has a copy for every type above it, with a property for each tag those hide.
#[test]
fn a_long_chain_of_closed_flattened_enums_is_a_diagnostic() {
    let link: &str = "#[derive(ToJsonSchema)] #[serde(tag = \"t$i\", deny_unknown_fields)] enum S$i { A(S$n), B(S$n), C { c: u8 } }";
    let expected: Vec<DiagnosticKind> = vec![DiagnosticKind::RecursionLimit];
    let actual: Vec<DiagnosticKind> = messages(&chain(240, link), false)
        .into_iter()
        .map(|(kind, _): (DiagnosticKind, String)| kind)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn types_that_grow_without_end_are_a_diagnostic() {
    let doubling_alias: String = (0..100)
        .map(|at: usize| format!("type T{at} = (T{0}, T{0});\n", at + 1))
        .collect::<Vec<String>>()
        .concat()
        + "type T100 = u8; #[derive(ToJsonSchema)] struct R { a: T0 }";
    for text in [
        doubling_alias.as_str(),
        "#[derive(ToJsonSchema)] struct A<T> { a: Option<Box<A<(T, T)>>>, t: T } type Root = A<u8>;",
        "#[derive(ToJsonSchema)] struct A<T, U> { a: Option<Box<A<U, (T, U)>>>, b: Option<Box<A<(U, T), T>>>, t: T, u: U } type Root = A<u8, u16>;",
        "type T = Vec<T>; #[derive(ToJsonSchema)] struct R { a: T }",
    ] {
        let actual: Vec<(DiagnosticKind, String)> = messages(text, false);
        assert!(
            !actual.is_empty()
                && actual.len() <= 200
                && actual
                    .iter()
                    .all(|(kind, _): &(DiagnosticKind, String)| *kind
                        == DiagnosticKind::RecursionLimit),
            "{actual:?}"
        );
    }
}

#[test]
fn every_unknown_type_is_reported_however_many() {
    let count: usize = 20_000;
    let fields: String = (0..count)
        .map(|at: usize| format!("f{at}: Nope{at}, g{at}: Nope{at},\n"))
        .collect::<Vec<String>>()
        .concat();
    let text: String = format!("#[derive(ToJsonSchema)] struct A {{ {fields} }}");
    let actual: Vec<(DiagnosticKind, String)> = problems(&text);
    assert_eq!(count * 2, actual.len());
    let expected: (DiagnosticKind, String) = (DiagnosticKind::UnknownType, "Nope1".to_owned());
    assert_eq!(expected, actual[3]);
}

// ------------------------------------------------------------------------------ broken text

/// A small generator of repeatable pseudo-random numbers (xorshift).
struct Random(u64);

impl Random {
    /// A number below `bound`.
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % bound as u64).expect("below a usize")
    }

    /// A char boundary of `text`.
    fn boundary(&mut self, text: &str) -> usize {
        text.floor_char_boundary(self.below(text.len() + 1))
    }

    /// `text` with one thing broken.
    fn broken(&mut self, text: &str) -> String {
        const ODD: [&str; 30] = [
            "\u{ff0c}",
            "\u{201c}",
            "\u{1f600}",
            "\u{0}",
            "\u{feff}",
            "\r",
            "\"",
            "'",
            "/*",
            "*/",
            "r#\"",
            "r#",
            "\\",
            "{",
            "}",
            "(",
            ")",
            "[",
            "]",
            "<",
            ">",
            "&",
            "-",
            "#",
            "#![",
            "!",
            "::",
            "$",
            "'a",
            "0x",
        ];
        const OPEN: [&str; 8] = ["Vec<", "(", "[", "{", "&", "-", "mod m {", "Option<Box<"];
        let at: usize = self.boundary(text);
        let (before, after): (&str, &str) = text.split_at(at);
        match self.below(5) {
            0 => before.to_owned(),
            1 => format!("{before}{}{after}", ODD[self.below(ODD.len())]),
            2 => {
                let end: usize = self.boundary(after);
                format!("{before}{}", &after[end..])
            }
            3 => {
                let end: usize = after.floor_char_boundary(self.below(60));
                let times: usize = 1 + self.below(300);
                format!("{before}{}{after}", after[..end].repeat(times))
            }
            _ => {
                let open: &str = OPEN[self.below(OPEN.len())];
                format!("{before}{}{after}", open.repeat(1 + self.below(300)))
            }
        }
    }
}

#[test]
fn broken_examples_always_return_with_diagnostics_in_the_text() {
    let directory: PathBuf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../json_schema_rs_website/reverse");
    let run = move || {
        let mut random: Random = Random(0x5eed_1234_5678_9abc);
        for slug in [
            "basic",
            "enums",
            "optional",
            "nested",
            "validation",
            "collections",
        ] {
            let example: String =
                std::fs::read_to_string(directory.join(format!("{slug}.rs"))).expect("reads");
            for round in 0..150 {
                let mut text: String = example.clone();
                for _ in 0..=random.below(3) {
                    text = random.broken(&text);
                }
                let result: std::thread::Result<Result<FromRust, FromRustError>> =
                    std::panic::catch_unwind(|| {
                        rust_to_json_schema(&RustSource::new(&text), &FromRustOptions::default())
                    });
                let Ok(result) = result else {
                    panic!("{slug}, round {round}, panics on:\n{text}");
                };
                let Err(error) = result else { continue };
                assert!(!error.diagnostics.is_empty(), "{slug}, round {round}");
                for diagnostic in error.diagnostics.iter().chain(&error.warnings) {
                    let Some(span) = &diagnostic.span else {
                        continue;
                    };
                    assert!(
                        text.get(span.bytes.clone()).is_some(),
                        "{slug}, round {round}: {diagnostic:?} is not in:\n{text}"
                    );
                }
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
fn a_deep_type_that_does_not_derive_is_read_by_its_name_alone() {
    let deep: String = format!("struct Deep {{ a: {} }}\n", nested(200, "Vec<", "u8", ">"));
    let cases: [(String, Vec<(DiagnosticKind, String)>); 2] = [
        (
            format!("{deep}#[derive(ToJsonSchema)] struct A {{ a: u8 }}"),
            Vec::new(),
        ),
        (
            format!("{deep}#[derive(ToJsonSchema)] struct B {{ d: Deep }}"),
            vec![(DiagnosticKind::NoDerive, "Deep".to_owned())],
        ),
    ];
    for (text, expected) in cases {
        let actual: Vec<(DiagnosticKind, String)> = problems(&text);
        assert_eq!(expected, actual, "{text}");
    }
}

#[test]
fn a_long_sum_is_not_deep_but_a_long_run_of_unary_operators_is() {
    let sum: String = format!(
        "#[derive(ToJsonSchema)] enum E {{ A = {}1, B }}",
        "1 + ".repeat(140)
    );
    let unary: String = format!(
        "#[derive(ToJsonSchema)] enum E {{ A = {}1, B }}",
        "- ".repeat(200)
    );
    let expected: (Vec<(DiagnosticKind, String)>, bool) = (Vec::new(), true);
    let actual: (Vec<(DiagnosticKind, String)>, bool) = (
        problems(&sum),
        problems(&unary)
            .iter()
            .any(|(kind, _): &(DiagnosticKind, String)| *kind == DiagnosticKind::RecursionLimit),
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_long_chain_of_aliases_is_generated_and_an_alias_cycle_is_a_diagnostic() {
    let run = || -> (Vec<(DiagnosticKind, String)>, bool) {
        let chain: String = joined(1_000, |at: usize| format!("type A{at} = A{};\n", at + 1))
            + "type A1000 = u8; #[derive(ToJsonSchema)] struct R { a: A0 }";
        let cycle: &str = "type A = B; type B = A; #[derive(ToJsonSchema)] struct R { a: A }";
        (
            messages(&chain, false),
            messages(cycle, false)
                .iter()
                .any(|(kind, _): &(DiagnosticKind, String)| {
                    *kind == DiagnosticKind::RecursionLimit
                }),
        )
    };
    let expected: (Vec<(DiagnosticKind, String)>, bool) = (Vec::new(), true);
    let actual: (Vec<(DiagnosticKind, String)>, bool) = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(run)
        .expect("spawns")
        .join()
        .expect("no panic");
    assert_eq!(expected, actual);
}
