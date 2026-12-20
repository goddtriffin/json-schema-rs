//! Links the Linux release binary with `cold_code.ld`, which groups the code by
//! which commands run it (why: DESIGN.md, *CLI memory*).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Set (to anything but `0` or nothing), links the binary as any other.
const OPT_OUT: &str = "JSONSCHEMARS_NO_LINKER_SCRIPT";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=cold_code.ld");
    println!("cargo:rerun-if-env-changed={OPT_OUT}");
    let is = |name: &str, value: &str| env::var(name).is_ok_and(|actual: String| actual == value);
    let opted_out: bool =
        env::var(OPT_OUT).is_ok_and(|value: String| !value.is_empty() && value != "0");
    if opted_out || !is("CARGO_CFG_TARGET_OS", "linux") || !is("PROFILE", "release") {
        return;
    }
    let manifest_dir: PathBuf = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .expect("cargo sets CARGO_MANIFEST_DIR for a build script");
    let script: PathBuf = manifest_dir.join("cold_code.ld");
    if links_with(&script) {
        println!("cargo:rustc-link-arg-bins=-T{}", script.display());
    }
}

/// Whether this build's linker takes `script`: links an empty program as the binary will be linked (the same
/// compiler, target, linker and flags). Not every linker does (mold and gold do not), and the name of the one behind
/// `cc` is not known here, so it is tried.
fn links_with(script: &Path) -> bool {
    let (Some(rustc), Some(target), Some(out_dir)) = (
        env::var_os("RUSTC"),
        env::var_os("TARGET"),
        env::var_os("OUT_DIR").map(PathBuf::from),
    ) else {
        return false;
    };
    let source: PathBuf = out_dir.join("linker_probe.rs");
    if fs::write(&source, "fn main() {}\n").is_err() {
        return false;
    }
    let mut probe: Command = Command::new(rustc);
    probe.arg("--target").arg(target);
    if let Some(linker) = env::var_os("RUSTC_LINKER") {
        let mut flag: std::ffi::OsString = "linker=".into();
        flag.push(linker);
        probe.arg("-C").arg(flag);
    }
    let flags: String = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    probe
        .args(flags.split('\u{1f}').filter(|flag: &&str| !flag.is_empty()))
        .arg("-C")
        .arg(format!("link-arg=-T{}", script.display()))
        .arg("-o")
        .arg(out_dir.join("linker_probe"))
        .arg(&source)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status: std::process::ExitStatus| status.success())
}
