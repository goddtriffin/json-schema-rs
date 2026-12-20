//! Links the Linux release binary with `cold_code.ld`, which places the code most commands never run away
//! from the code they do (why: DESIGN.md, *CLI memory*).

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=cold_code.ld");
    if !links_with_script() {
        return;
    }
    let manifest_dir: PathBuf = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .expect("cargo sets CARGO_MANIFEST_DIR for a build script");
    let script: PathBuf = manifest_dir.join("cold_code.ld");
    println!("cargo:rustc-link-arg-bins=-T{}", script.display());
}

/// Whether this build gets the linker script: an optimized Linux binary, linked by GNU ld or lld. mold, gold and
/// wild reject or ignore such a script, so a build that picks its linker goes without it, unless it picks an lld.
fn links_with_script() -> bool {
    let is = |name: &str, value: &str| env::var(name).is_ok_and(|actual| actual == value);
    if !is("CARGO_CFG_TARGET_OS", "linux") || !is("PROFILE", "release") {
        return false;
    }
    let linker: String = env::var("RUSTC_LINKER").unwrap_or_default();
    let flags: String = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    !["mold", "gold", "wild"]
        .iter()
        .any(|name| linker.contains(name) || flags.contains(name))
}
