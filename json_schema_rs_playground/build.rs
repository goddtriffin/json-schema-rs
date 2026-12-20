//! Links the worker's wasm with a bigger stack than the 1 MB default, so the reverse playground
//! takes types nested as deep as the native build does.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_FAMILY").is_ok_and(|family| family == "wasm") {
        println!("cargo::rustc-link-arg-cdylib=-zstack-size=6291456");
    }
}
