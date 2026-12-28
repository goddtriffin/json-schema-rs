//! A JSON Schema from Rust source text, through the same specs the derive emits.
//!
//! [`rust_to_json_schema`] scans the text once, reads every type that derives `ToJsonSchema`
//! with the derive's own reader, resolves each type the root reaches (the file's items, `use`s,
//! aliases and generic parameters, then a table of std and third-party types), and builds the
//! schema with the library's `derive_support` functions, so the schema is the one the compiled
//! derive gives for the same source, in every dialect and setting.
//!
//! What only compiled code can see (a hand-written impl, a `schema_with` function, a type from
//! another file or crate, a macro) is a [`SourceDiagnostic`] at the span that names it.

mod cfg;
mod generate;
mod guard;
mod intern;
mod names;
mod resolve;
mod table;

use crate::diagnostics::{Area, Diagnostic};
use crate::reverse_code_gen::{
    Contract, GeneratedSchema, GeneratedSchemaResult, ReverseCodeGenError, ReverseCodeGenSettings,
};
use cfg::Dropped;
use generate::Graph;
use guard::Exceeded;
use json_schema_rs_reverse_core::depth::parse_text;
use json_schema_rs_reverse_core::model::TypeModel;
pub use json_schema_rs_reverse_core::source::{
    DiagnosticKind, LineColumn, SourceDiagnostic, SourceSpan,
};
use json_schema_rs_reverse_core::source::{ScopeKind, SourceFile, decode, scan};
use resolve::{Lowered, Lowerer};
use std::cell::OnceCell;
use std::fmt;

/// Rust source text and the module it is.
#[derive(Debug, Clone, Copy)]
pub struct RustSource<'a> {
    /// The text of one file.
    pub text: &'a str,
    /// The module path `module_path!()` gives at the file's top level (`crate` for a crate
    /// root): it starts every type's `type_name`, which names a generic type's `$defs` entry.
    pub module_path: &'a str,
}

impl<'a> RustSource<'a> {
    /// The crate root `text`.
    #[must_use]
    pub const fn new(text: &'a str) -> Self {
        Self {
            text,
            module_path: "crate",
        }
    }

    /// The crate root `bytes`, a file's contents.
    ///
    /// # Errors
    ///
    /// The [`DiagnosticKind::Encoding`] diagnostic at the first byte that is not UTF-8.
    pub fn from_utf8(bytes: &'a [u8]) -> Result<Self, SourceDiagnostic> {
        decode(bytes).map(Self::new)
    }
}

/// How [`rust_to_json_schema`] picks the root and builds the schema.
#[derive(Debug, Clone, Default)]
pub struct FromRustOptions<'a> {
    /// The root type, as Rust writes it in the file's top level (`Page<User>`). `None` takes
    /// `type Root = ...;` when the file has one, else its first derived type without generic
    /// parameters, in source order.
    pub root: Option<&'a str>,
    /// The generator's settings.
    pub settings: ReverseCodeGenSettings,
}

/// A type the file derives `ToJsonSchema` for, which can be the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootCandidate {
    /// Its path from the file's top level (`Shape`, `shapes::Circle`).
    pub name: String,
    /// Whether it has type or const parameters (it is then a root only with arguments).
    pub generic: bool,
    /// Where its name is.
    pub span: SourceSpan,
}

/// The schema of a Rust file's root type.
#[derive(Debug, Clone, PartialEq)]
pub struct FromRust {
    /// Every derived type that can be the root, in source order.
    pub roots: Vec<RootCandidate>,
    /// The root, as written (the option, the `Root` alias's type, or a candidate's name).
    pub root: String,
    /// The schema, or the generator's errors, exactly as the derive's `json_schema_root`
    /// gives them.
    pub result: GeneratedSchemaResult,
    /// What the schema may lack although it was generated, sorted by position.
    pub warnings: Vec<SourceDiagnostic>,
}

impl FromRust {
    /// The schema alone, for `?`.
    ///
    /// # Errors
    ///
    /// The generator's errors, each as a [`DiagnosticKind::Generator`] diagnostic.
    pub fn into_schema(self) -> Result<GeneratedSchema, FromRustError> {
        self.result
            .map_err(|errors: Vec<ReverseCodeGenError>| FromRustError {
                diagnostics: errors
                    .iter()
                    .map(|error: &ReverseCodeGenError| SourceDiagnostic {
                        kind: DiagnosticKind::Generator {
                            // The code's five digits (`JSRS05005` is 5005).
                            code: crate::diagnostics::code_number(
                                crate::diagnostics::HasDiagnostic::diagnostic(error).code,
                            ),
                        },
                        message: format!(
                            "the schema of `{}` cannot be written: {error}",
                            self.root
                        ),
                        help: match error {
                            ReverseCodeGenError::UnrepresentableKeyword { keyword, .. } => {
                                Some(format!(
                                    "choose a newer target dialect, or change the type so it \
                                     does not need `{keyword}`"
                                ))
                            }
                            _ => None,
                        },
                        span: None,
                    })
                    .collect(),
                warnings: self.warnings,
                roots: self.roots,
            })
    }
}

/// Why a Rust file has no schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromRustError {
    /// Every problem, at least one: those without a place in the text first, then by position.
    pub diagnostics: Vec<SourceDiagnostic>,
    /// What is no error by itself but may explain one, sorted by position.
    pub warnings: Vec<SourceDiagnostic>,
    /// Every derived type that can be the root, in source order.
    pub roots: Vec<RootCandidate>,
}

impl FromRustError {
    /// The problems to show: after a syntax error, not those that may only follow from it. A
    /// syntax error hides the item it is in, so a name that names nothing, a type that does not
    /// derive or a constant that is not known may be that item's.
    pub fn shown(&self) -> impl Iterator<Item = &SourceDiagnostic> {
        let syntax: bool = self
            .diagnostics
            .iter()
            .any(|diagnostic: &SourceDiagnostic| diagnostic.kind == DiagnosticKind::Syntax);
        self.diagnostics
            .iter()
            .filter(move |diagnostic: &&SourceDiagnostic| {
                !syntax
                    || !matches!(
                        diagnostic.kind,
                        DiagnosticKind::UnknownType
                            | DiagnosticKind::NoDerive
                            | DiagnosticKind::ConstExpr
                    )
            })
    }
}

/// Each problem [`FromRustError::shown`] on its own line.
impl fmt::Display for FromRustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, diagnostic) in self.shown().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{diagnostic}")?;
        }
        Ok(())
    }
}

impl std::error::Error for FromRustError {}

/// The reverse codegen entry number `code` names, else `fallback`.
fn reverse_diagnostic(code: u16, fallback: &'static Diagnostic) -> &'static Diagnostic {
    crate::diagnostics::find_number(code)
        .filter(|diagnostic: &&Diagnostic| diagnostic.area == Area::ReverseCodegen)
        .unwrap_or(fallback)
}

impl crate::diagnostics::HasDiagnostic for DiagnosticKind {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            DiagnosticKind::Syntax => crate::diagnostics::RUST_SYNTAX,
            DiagnosticKind::Encoding => crate::diagnostics::RUST_ENCODING,
            DiagnosticKind::UnknownType => crate::diagnostics::UNKNOWN_RUST_TYPE,
            DiagnosticKind::NoDerive => crate::diagnostics::MISSING_DERIVE,
            DiagnosticKind::HandWrittenImpl => crate::diagnostics::HAND_WRITTEN_IMPL,
            DiagnosticKind::SchemaFunction => crate::diagnostics::SCHEMA_FUNCTION,
            DiagnosticKind::Transform => crate::diagnostics::SCHEMA_TRANSFORM,
            DiagnosticKind::Macro => crate::diagnostics::UNEXPANDED_MACRO,
            DiagnosticKind::TraitDependent => crate::diagnostics::TRAIT_DEPENDENT_TYPE,
            DiagnosticKind::ConstExpr => crate::diagnostics::CONST_EXPRESSION,
            DiagnosticKind::GenericRoot => crate::diagnostics::GENERIC_ROOT,
            DiagnosticKind::RecursionLimit => crate::diagnostics::RUST_RECURSION_LIMIT,
            DiagnosticKind::Attribute { code } => {
                reverse_diagnostic(*code, crate::diagnostics::INVALID_ATTRIBUTE)
            }
            DiagnosticKind::InactiveCfgAttr => crate::diagnostics::INACTIVE_CFG_ATTR,
            // A number that is not a generator code (only a hand-built kind has one) falls back
            // to the generator's generic code.
            DiagnosticKind::Generator { code } => {
                reverse_diagnostic(*code, crate::diagnostics::INVALID_GENERATED_SCHEMA)
            }
        }
    }
}

impl crate::diagnostics::HasDiagnostic for SourceDiagnostic {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        self.kind.diagnostic()
    }
}

/// The first problem [`FromRustError::shown`].
impl crate::diagnostics::HasDiagnostic for FromRustError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        self.shown().next().map_or(
            crate::diagnostics::RUST_SYNTAX,
            SourceDiagnostic::diagnostic,
        )
    }
}

/// Sorts `diagnostics`: those without a place in the text first, then by position.
fn sort_by_position(diagnostics: &mut [SourceDiagnostic]) {
    diagnostics.sort_by_key(|diagnostic: &SourceDiagnostic| {
        diagnostic
            .span
            .as_ref()
            .map(|span: &SourceSpan| (span.bytes.start, span.bytes.end))
    });
}

/// The JSON Schema of the root type of the Rust file `source`, as the derive describes it.
///
/// It returns for every text: what would take too much stack, time or memory is a
/// [`DiagnosticKind::RecursionLimit`]. A schema that nests types deeply is built on a thread
/// of its own.
///
/// # Side effects
///
/// - Every `proc_macro2::Span` the calling thread holds loses its position (the positions of
///   the text are kept in a thread-local map that is emptied first). A caller with its own `syn`
///   values and `span-locations` calls this on another thread.
/// - Each distinct key, tag, alias and type name read is kept for the life of the process. A
///   process that reads unlimited text from others grows with it.
///
/// # Panics
///
/// Inside a procedural macro, where `proc_macro2` cannot empty that map.
///
/// # Errors
///
/// Every problem in the file the root reaches: a syntax error, a type that
/// is neither in the file nor in the table, a construct only compiled code can run (see
/// [`DiagnosticKind`]), or no type to be the root. A problem in a type the root does not reach
/// is not reported.
pub fn rust_to_json_schema(
    source: &RustSource<'_>,
    options: &FromRustOptions<'_>,
) -> Result<FromRust, FromRustError> {
    let mut file: SourceFile = scan(source.text);
    let dropped: Dropped = cfg::apply(&mut file);
    let roots: Vec<RootCandidate> = root_candidates(&file);
    let models: Vec<OnceCell<Option<TypeModel<'_>>>> =
        (0..file.items.len()).map(|_| OnceCell::new()).collect();
    let root_option: Option<(&str, syn::Result<syn::Type>)> =
        options.root.map(|root: &str| (root, parse_text(root)));
    let mut lowerer: Lowerer<'_, '_> = Lowerer::new(
        &file,
        source.module_path,
        &models,
        &dropped,
        &roots,
        options.settings.contract == Some(Contract::Serialize),
    );
    let (root, text): (Option<_>, String) = if let Some((root, ty)) = &root_option {
        match ty {
            Ok(ty) => (Some(lowerer.lower_option(ty)), root.trim().to_owned()),
            Err(error) => {
                lowerer.report_without_place(
                    DiagnosticKind::Syntax,
                    format!("the root `{root}` is not a Rust type: {error}"),
                    Some("write a type, such as `Page<User>`".to_owned()),
                );
                (None, root.trim().to_owned())
            }
        }
    } else if let Some(alias) = file.aliases.iter().find(|alias| {
        alias.scope == json_schema_rs_reverse_core::source::ScopeId::ROOT
            && alias.item.ident == "Root"
            && alias.item.generics.params.is_empty()
    }) {
        let text: String = resolve::token_text(&*alias.item.ty);
        (Some(lowerer.lower_root(&alias.item.ty)), text)
    } else if let Some(item) = file.items.iter().position(|item| {
        item.derives && !is_generic(&item.input.generics) && nameable(&file, item.scope)
    }) {
        (
            Some(lowerer.lower_item(item)),
            file.items[item].input.ident.to_string(),
        )
    } else {
        lowerer.report_no_root();
        (None, String::new())
    };
    let Lowered {
        mut graph,
        mut diagnostics,
        warnings,
    } = lowerer.finish();
    if !file.diagnostics.is_empty() {
        diagnostics.extend(file.diagnostics.iter().cloned());
        sort_by_position(&mut diagnostics);
    }
    let Some(root) = root.filter(|_| diagnostics.is_empty()) else {
        return Err(FromRustError {
            diagnostics,
            warnings,
            roots,
        });
    };
    graph.settle_reads_absent();
    let result: GeneratedSchemaResult =
        match guard::root_document(&mut graph, root, &options.settings) {
            Ok(result) => result,
            Err(exceeded) => {
                return Err(FromRustError {
                    diagnostics: vec![limit_diagnostic(&graph, &text, exceeded)],
                    warnings,
                    roots,
                });
            }
        };
    Ok(FromRust {
        roots,
        root: text,
        result,
        warnings,
    })
}

/// Why the schema of `root` is not built, as a problem of the whole file: a chain of types is in
/// no one place.
fn limit_diagnostic(graph: &Graph, root: &str, exceeded: Exceeded) -> SourceDiagnostic {
    let (message, help): (String, &str) = match exceeded {
        Exceeded::Nesting(id, limit) => (
            format!(
                "the schema of `{root}` nests types more than {limit} deep, at `{}`",
                graph.nodes[id].type_name
            ),
            "take a root further down the chain, or generate this schema from compiled code",
        ),
        Exceeded::Copies(id) => (
            format!(
                "the schema of `{root}` writes the same types in place so often that the copies \
                 take more than {} MiB, at `{}`",
                guard::COPIES_MIB,
                graph.nodes[id].type_name
            ),
            "turn `inline_subschemas` off, remove `#[json_schema(inline)]`, or use a field in \
             place of a `#[serde(flatten)]`",
        ),
    };
    SourceDiagnostic {
        kind: DiagnosticKind::RecursionLimit,
        message,
        help: Some(help.to_owned()),
        span: None,
    }
}

/// The derived types of `file` that a path from its top level names, in source order.
fn root_candidates(file: &SourceFile) -> Vec<RootCandidate> {
    file.items
        .iter()
        .filter(|item| item.derives && nameable(file, item.scope))
        .filter_map(|item| {
            let mut name: String = String::new();
            for segment in file.scope_path(item.scope) {
                name.push_str(&segment.to_string());
                name.push_str("::");
            }
            name.push_str(&item.input.ident.to_string());
            Some(RootCandidate {
                name,
                generic: is_generic(&item.input.generics),
                span: file.position(item.input.ident.span())?,
            })
        })
        .collect()
}

/// Whether `generics` has a type or const parameter.
fn is_generic(generics: &syn::Generics) -> bool {
    generics.type_params().next().is_some() || generics.const_params().next().is_some()
}

/// Whether a path from the file's top level reaches the items of `scope`: it is the root or a
/// module in modules (an item in a function body has no path).
fn nameable(file: &SourceFile, scope: json_schema_rs_reverse_core::source::ScopeId) -> bool {
    let mut at = Some(scope);
    while let Some(id) = at {
        let current = file.scope(id);
        if matches!(current.kind, ScopeKind::Function | ScopeKind::Block) {
            return false;
        }
        at = current.parent;
    }
    true
}

/// Why [`item_root`] has no schema for an item.
#[cfg(feature = "source-equivalence")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemSkip {
    /// A [`DiagnosticKind`]'s name, `MacroWritten` for an item a macro writes that could
    /// not be put back in the text or `TypeName` for a `type_name` that does not parse.
    pub(crate) kind: String,
    /// The first diagnostic's message.
    pub(crate) message: String,
}

/// The root document of the derived item whose name starts in `name` (a byte range) of the
/// file `text`, with the generic arguments of `type_name` (the item's
/// `type_name::<Self>()`), as the derive's `json_schema_root` builds it from a generator with
/// `settings`. `module_path` is `module_path!()` at the item. Also gives the root's
/// `type_name`, as the source path prints it.
///
/// # Errors
///
/// Why the source path cannot build it: the first diagnostic, or an item not in the scan.
#[cfg(feature = "source-equivalence")]
pub(crate) fn item_root(
    text: &str,
    module_path: &str,
    name: &std::ops::Range<usize>,
    type_name: &str,
    settings: &ReverseCodeGenSettings,
) -> Result<(GeneratedSchemaResult, String), ItemSkip> {
    let mut file: SourceFile = scan(text);
    let at = |file: &SourceFile| {
        file.items.iter().position(|item| {
            file.position(item.input.ident.span())
                .is_some_and(|span: SourceSpan| name.contains(&span.bytes.start))
        })
    };
    let Some(found) = at(&file) else {
        return Err(ItemSkip {
            kind: "MacroWritten".to_owned(),
            message: "a macro writes this item, and the scan cannot read it from the macro's call"
                .to_owned(),
        });
    };
    // The build compiled the item, so its own `cfg`s and those of what it is in held (a
    // `feature` the no-cfg reading takes as false), wherever else the same ones are written;
    // the others are read as `from_rust` reads them.
    let cfgs_of = |attributes: &[syn::Attribute]| -> Vec<String> {
        attributes
            .iter()
            .filter(|attribute: &&syn::Attribute| attribute.path().is_ident("cfg"))
            .map(resolve::token_text)
            .collect()
    };
    let mut held: Vec<String> = cfgs_of(&file.items[found].input.attrs);
    let mut around = Some(file.items[found].scope);
    while let Some(id) = around {
        let scope = file.scope(id);
        held.extend(cfgs_of(&scope.cfgs));
        around = scope.parent;
    }
    if !held.is_empty() {
        let others = file.items.iter_mut().map(|item| &mut item.input.attrs);
        for attributes in others.chain(file.scopes.iter_mut().map(|scope| &mut scope.cfgs)) {
            attributes.retain(|attribute: &syn::Attribute| {
                !held.contains(&resolve::token_text(attribute))
            });
        }
    }
    let dropped: Dropped = cfg::apply(&mut file);
    let item: usize = at(&file).expect("an item without a `cfg` stays");
    // `module_path!()` at the item, less the modules the file declares around it.
    let modules: usize = {
        let mut count: usize = 0;
        let mut at = Some(file.items[item].scope);
        while let Some(id) = at {
            let scope = file.scope(id);
            if matches!(scope.kind, ScopeKind::Module { .. }) {
                count += 1;
            }
            at = scope.parent;
        }
        count
    };
    let mut segments: Vec<&str> = module_path.split("::").collect();
    segments.truncate(segments.len().saturating_sub(modules).max(1));
    let file_module: String = segments.join("::");
    let arguments: syn::PathArguments = match parse_type_name(type_name) {
        Ok(syn::Type::Path(path)) => path
            .path
            .segments
            .last()
            .map_or(syn::PathArguments::None, |last| last.arguments.clone()),
        _ => {
            return Err(ItemSkip {
                kind: "TypeName".to_owned(),
                message: format!("`{type_name}` does not parse as a path type"),
            });
        }
    };
    let models: Vec<OnceCell<Option<TypeModel<'_>>>> =
        (0..file.items.len()).map(|_| OnceCell::new()).collect();
    let mut lowerer: Lowerer<'_, '_> = Lowerer::new(
        &file,
        &file_module,
        &models,
        &dropped,
        &[],
        settings.contract == Some(Contract::Serialize),
    );
    let root = lowerer.lower_item_as(item, &arguments);
    let root_name: String = lowerer.type_name_of(root).to_owned();
    let Lowered {
        mut graph,
        mut diagnostics,
        ..
    } = lowerer.finish();
    diagnostics.extend(file.diagnostics.iter().cloned());
    sort_by_position(&mut diagnostics);
    if let Some(first) = diagnostics.first() {
        return Err(ItemSkip {
            kind: format!("{:?}", first.kind),
            message: first.message.clone(),
        });
    }
    graph.settle_reads_absent();
    let result: GeneratedSchemaResult =
        guard::root_document(&mut graph, root, settings).map_err(|exceeded: Exceeded| {
            ItemSkip {
                kind: format!("{:?}", DiagnosticKind::RecursionLimit),
                message: limit_diagnostic(&graph, &root_name, exceeded).message,
            }
        })?;
    Ok((result, root_name))
}

/// `text`, as `type_name` prints a type, as syn reads it: `type_name` leaves out the `r#` of a
/// raw identifier (`module::type`).
#[cfg(feature = "source-equivalence")]
fn parse_type_name(text: &str) -> syn::Result<syn::Type> {
    let mut source: String = String::with_capacity(text.len());
    let mut rest: &str = text;
    while let Some(at) = rest.find("::") {
        let (before, after) = rest.split_at(at + 2);
        source.push_str(before);
        let end: usize = after
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(after.len());
        if end > 0 && syn::parse_str::<syn::Ident>(&after[..end]).is_err() {
            source.push_str("r#");
        }
        rest = after;
    }
    source.push_str(rest);
    parse_text(&source)
}
