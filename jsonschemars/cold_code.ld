/* Groups the code by which commands run it (DESIGN.md, *CLI memory*). The lines of `.text.rare` are backtraces,
   YAML, schemas from Rust source and their generator, and the CLI's help, errors and reverse command. A pattern matches
   a v0-mangled name: the length and name of a crate or module. `?*` leaves out a name that ends in the crate, which
   only says the crate instantiated a shared function. A pattern that matches nothing is harmless. */
SECTIONS
{
  /* Helpers every command runs, which LLVM may merge under a rare caller's name: matched first, so kept out of it. */
  .text.shared : { *(.text.*5alloc7raw_vec* .text.*5alloc11collections5btree6remove*) }
  .text.rare :
  {
    *(.text.*_5gimli?* .text.*_9addr2line?* .text.*_14rustc_demangle?* .text.*_11miniz_oxide?*)
    *(.text.*_12serde_saphyr?* .text.*_13granit_parser?* .text.*_17annotate_snippets?*)
    *(.text.*_3syn?* .text.*_11proc_macro2?* .text.*_5quote?* .text.*27json_schema_rs_reverse_core?* .text.*16reverse_code_gen?*)
    *(.text.*_12clap_builder6output?* .text.*_12clap_builder5error?* .text.*_12jsonschemars3cli7reverse?*)
  }
  /* Code that one command runs and the others do not: schema to Rust, and checking an instance. */
  .text.codegen : { *(.text.*_14json_schema_rs8code_gen?*) }
  .text.evaluate :
  {
    *(.text.*_14json_schema_rs9validator4eval?* .text.*_14json_schema_rs9validator8instance?* .text.*_14json_schema_rs9validator5error?*)
    *(.text.*_14json_schema_rs9validator6output?* .text.*_14json_schema_rs9validator8messages?* .text.*_12jsonschemars3cli8validate?*)
  }
  /* Code few inputs reach: the paths for large maps and lists, OpenAPI documents, bundling, and long decimals. */
  .text.seldom :
  {
    *(.text.*5btree4node*16insert_recursing* .text.*4sort8unstable9quicksort* .text.*4sort6stable9quicksort*)
    *(.text.*11json_schema7openapi?* .text.*8registry6bundle?* .text.*7lexical6bhcomp*)
  }
}
INSERT BEFORE .text;
