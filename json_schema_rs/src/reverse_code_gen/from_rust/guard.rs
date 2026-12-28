//! Keeps building a schema within the stack and within memory.
//!
//! A definition's body is built inside the one that first uses it, as in the compiled derive, so
//! a chain of types takes a stack frame group per type; and a body written in place at every use
//! can double at each step. The derive's input is a program's author's own; a source file is
//! anyone's, so here both end in a diagnostic.

use super::generate::{Graph, NodeId};
use crate::json_schema::{JsonSchema, content_size, schema_count};
use crate::reverse_code_gen::{
    GeneratedSchemaResult, Reader, ReverseCodeGenSettings, SchemaGenerator,
};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The nesting the caller's stack is trusted with. A level takes up to about 17 KB in an
/// optimized build and 40 KB in a debug one, and a main thread can have 1 MB (Windows).
const ON_THIS_STACK: usize = 32;

/// The deepest nesting built at all.
const NESTING_LIMIT: usize = 256;

/// The stack a level is given where there is no thread to move to.
const WASM_LEVEL: usize = 20 * 1024;

/// The stack for [`NESTING_LIMIT`] levels, reserved only once a schema nests more than
/// [`ON_THIS_STACK`].
const DEEP_STACK: usize = NESTING_LIMIT * 64 * 1024;

/// The memory, in MiB, that copies of schemas written elsewhere (a type written in place again)
/// may take. Real schemas take a few MiB; a schema that doubles at each type reaches it after a
/// few dozen types.
pub(super) const COPIES_MIB: usize = 512;

/// [`COPIES_MIB`] in bytes.
const COPIES_LIMIT: usize = COPIES_MIB << 20;

/// The bytes of a schema, without what it holds.
const SCHEMA: usize = size_of::<JsonSchema>();

/// Why a schema was not built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exceeded {
    /// Reaching a node takes more than this many levels: the node is the innermost type of the
    /// file the levels are in.
    Nesting(NodeId, usize),
    /// With this node, the copies take more than [`COPIES_MIB`].
    Copies(NodeId),
}

/// How a node's schema is written, which its size depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// Where the node is used, or as a `$ref`.
    Used = 0,
    /// Merged into its parent (`json_schema_flattened`).
    Flattened = 1,
}

/// How far the schema being built has come. A [`super::generate::Ty`] is shared as the derive's
/// specs are (they can be statics), so this is behind a lock, which only one thread ever takes.
#[derive(Debug, Default)]
pub(super) struct Guard(Mutex<Progress>);

/// What a [`Guard`] counts. Once `exceeded` is set, the rest is not built.
#[derive(Debug, Default)]
struct Progress {
    /// The levels the schema being built is in.
    depth: usize,
    /// The nodes of the file's types among those levels, with the depth each is at.
    types: Vec<(NodeId, usize)>,
    /// The deepest it may be.
    limit: usize,
    /// The bytes of the schemas written, copies included.
    written: usize,
    /// How many of `written` are of copies.
    copies: usize,
    /// The generator's `twin_schemas` when it was last read.
    twins: usize,
    /// Whether each node's schema was built before, by node and [`Place`].
    seen: Vec<bool>,
    /// The [`content_size`] of a copy of each node's schema, once there is one, by node and
    /// [`content_slot`]. Every copy holds the same, so it is counted once.
    contents: Vec<Option<usize>>,
    /// Why the schema is not built to its end.
    exceeded: Option<Exceeded>,
}

impl Guard {
    /// A guard that stops at `limit` levels.
    fn new(limit: usize) -> Self {
        Self(Mutex::new(Progress {
            limit,
            ..Progress::default()
        }))
    }

    /// What is counted so far.
    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Enters one level, for node `id` (`of_file` when it is a type of the file), and gives the
    /// count for [`Guard::built`]. `None` when it must not be built; otherwise the caller calls
    /// [`Guard::leave`] afterwards.
    pub(super) fn enter(&self, id: NodeId, of_file: bool) -> Option<usize> {
        let mut progress: MutexGuard<'_, Progress> = self.progress();
        if progress.exceeded.is_some() {
            return None;
        }
        if progress.depth >= progress.limit {
            let at: NodeId = progress.types.last().map_or(id, |&(node, _)| node);
            progress.exceeded = Some(Exceeded::Nesting(at, progress.limit));
            return None;
        }
        progress.depth += 1;
        if of_file {
            let depth: usize = progress.depth;
            progress.types.push((id, depth));
        }
        progress.written += SCHEMA;
        Some(progress.written)
    }

    /// Leaves a level, and says whether what it built is still wanted: not once something is
    /// exceeded, when every level above would copy it for nothing.
    pub(super) fn leave(&self) -> bool {
        let mut progress: MutexGuard<'_, Progress> = self.progress();
        if progress
            .types
            .last()
            .is_some_and(|&(_, depth)| depth == progress.depth)
        {
            progress.types.pop();
        }
        progress.depth -= 1;
        progress.exceeded.is_none()
    }

    /// Counts `schema` of node `id`, written at `place`, which [`Guard::enter`] gave `entered`.
    ///
    /// What a copy holds is counted in `schema` itself: a type below that several others hold is a
    /// definition by then, so however much it took to build, its copies are `$ref`s. The twins
    /// `generator` made of such definitions while it built `schema` are copies too.
    pub(super) fn built(
        &self,
        id: NodeId,
        place: Place,
        entered: usize,
        schema: &JsonSchema,
        generator: &SchemaGenerator,
    ) {
        let mut progress: MutexGuard<'_, Progress> = self.progress();
        let twins: usize = generator.twin_schemas - progress.twins;
        progress.twins = generator.twin_schemas;
        progress.copy(id, twins * SCHEMA);
        if schema.ref_.is_some() {
            // A `$ref` has a size only with something beside it, such as `examples`.
            let content: usize = progress.content(id, place, schema, generator);
            progress.written += content;
            progress.copy(id, content);
            return;
        }
        let at: usize = id * 2 + place as usize;
        if progress.seen.len() <= at {
            progress.seen.resize(at + 1, false);
        }
        if !std::mem::replace(&mut progress.seen[at], true) {
            return;
        }
        // The generator keeps a body that is the same everywhere, and copies it: one level was
        // entered, whatever the copy holds.
        let now: usize = progress.written - entered + SCHEMA;
        let size: usize =
            schema_count(schema) * SCHEMA + progress.content(id, place, schema, generator);
        let more: usize = size.saturating_sub(now);
        progress.written += more;
        progress.copy(id, more + SCHEMA);
    }

    /// Counts the keys of node `id`, which every use walks again.
    pub(super) fn walked(&self, id: NodeId) {
        self.progress().copy(id, SCHEMA);
    }
}

impl Progress {
    /// The [`content_size`] of `schema`, a copy of node `id`'s at `place`.
    fn content(
        &mut self,
        id: NodeId,
        place: Place,
        schema: &JsonSchema,
        generator: &SchemaGenerator,
    ) -> usize {
        let at: usize = content_slot(id, place, schema, generator);
        if self.contents.len() <= at {
            self.contents.resize(at + 1, None);
        }
        *self.contents[at].get_or_insert_with(|| content_size(schema))
    }

    /// Counts `bytes` more of copies, at node `id`.
    fn copy(&mut self, id: NodeId, bytes: usize) {
        self.copies += bytes;
        if self.copies > COPIES_LIMIT && self.exceeded.is_none() {
            self.exceeded = Some(Exceeded::Copies(id));
        }
    }
}

/// What the content of node `id`'s schema depends on, as one index: where it is written, whether
/// it is read from a buffered copy, and whether it is a `$ref`.
fn content_slot(
    id: NodeId,
    place: Place,
    schema: &JsonSchema,
    generator: &SchemaGenerator,
) -> usize {
    let buffered: bool = generator.reader == Reader::Buffered;
    id * 8 + place as usize * 4 + usize::from(buffered) * 2 + usize::from(schema.ref_.is_some())
}

/// The nesting the caller's stack holds.
fn on_this_stack() -> usize {
    if cfg!(target_family = "wasm") {
        // rustc puts the stack at the bottom of the memory (`--stack-first`) and it grows down, so
        // an address on it is what is left of it, whatever size the module was linked with.
        let here: u8 = 0;
        ((&raw const here).addr() / WASM_LEVEL).min(NESTING_LIMIT)
    } else {
        ON_THIS_STACK
    }
}

/// The root document of node `root`, as `json_schema_root` builds it.
///
/// # Errors
///
/// What it exceeds, when it is not built to its end.
pub(super) fn root_document(
    graph: &mut Graph,
    root: NodeId,
    settings: &ReverseCodeGenSettings,
) -> Result<GeneratedSchemaResult, Exceeded> {
    let mut document = |limit: usize| -> Result<GeneratedSchemaResult, Exceeded> {
        graph.guard = Guard::new(limit);
        let result: GeneratedSchemaResult =
            graph.root(root, SchemaGenerator::new(settings.clone()));
        let exceeded: Option<Exceeded> = graph.guard.progress().exceeded;
        exceeded.map_or(Ok(result), Err)
    };
    match document(on_this_stack()) {
        Err(nested @ Exceeded::Nesting(..)) if !cfg!(target_family = "wasm") => {
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(DEEP_STACK)
                    .spawn_scoped(scope, || document(NESTING_LIMIT))
                    .map_or(Err(nested), |thread| {
                        thread
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
            })
        }
        built => built,
    }
}
