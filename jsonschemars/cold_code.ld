/* Places the code most commands never run away from the code they do (DESIGN.md, *CLI memory*). Each line of
   `.text.rare` is one group: backtraces, YAML, and schemas from Rust source and their generator. A pattern matches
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
  }
}
INSERT BEFORE .text;
