//! Integration test: the `jsonschemars` binary.

use json_schema_rs::diagnostics::{Area, Diagnostic, Example, ExampleFile, Lifecycle};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;

fn jsonschemars_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jsonschemars"))
}

/// Runs `command` with `payload` as its stdin and returns its output.
///
/// The payload goes in a temp file that becomes the child's stdin, not a pipe. With a pipe,
/// a child that exits before reading (an argument or schema error) closes the read end, and
/// the test's write fails with `BrokenPipe` depending on timing. A file has no reader to lose.
fn output_with_stdin(command: &mut Command, payload: &str) -> std::process::Output {
    let mut stdin_file = tempfile::tempfile().expect("temp stdin");
    stdin_file
        .write_all(payload.as_bytes())
        .expect("write payload");
    std::io::Seek::rewind(&mut stdin_file).expect("rewind payload");
    command
        .stdin(Stdio::from(stdin_file))
        .output()
        .expect("run jsonschemars")
}

/// The arguments of a registry example's command line after `jsonschemars`: split at spaces, except inside
/// single quotes, as a shell does.
fn example_arguments(command: &str) -> Vec<String> {
    let line: &str = command
        .strip_prefix("jsonschemars ")
        .unwrap_or_else(|| panic!("an example runs jsonschemars: {command}"));
    let mut arguments: Vec<String> = vec![String::new()];
    let mut quoted: bool = false;
    for c in line.chars() {
        match (c, arguments.last_mut()) {
            ('\'', _) => quoted = !quoted,
            (' ', _) if !quoted => arguments.push(String::new()),
            (_, Some(argument)) => argument.push(c),
            (_, None) => unreachable!("the list starts with one argument"),
        }
    }
    arguments
}

/// Whether a command line succeeded, and the codes it reported.
type Outcome = (bool, Vec<String>);

/// Whether an example's command line succeeds among `files`, and the distinct codes it reports, in order, but
/// for a closing line's (`input-failed`, `schema-unusable`, `payloads-invalid`, `lint-findings`,
/// `generation-failed`), which only counts the errors above it.
fn example_outcome(command: &str, files: &[(&str, &str)]) -> Outcome {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    for (path, text) in files {
        let path: PathBuf = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a file's directory")).expect("create directory");
        fs::write(path, text).expect("write file");
    }
    let output: std::process::Output = Command::new(jsonschemars_bin())
        .args(example_arguments(command))
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .expect("run jsonschemars");
    let mut codes: Vec<String> = Vec::new();
    for line in String::from_utf8(output.stderr)
        .expect("utf-8 stderr")
        .lines()
    {
        let code: Option<&str> = line
            .strip_prefix("error[")
            .or_else(|| line.strip_prefix("warning["))
            .and_then(|rest: &str| rest.split_once(']'))
            .map(|(code, _): (&str, &str)| code);
        if let Some(code) = code
            && !matches!(
                code,
                "JSRS08006" | "JSRS08007" | "JSRS08008" | "JSRS08009" | "JSRS08010"
            )
            && !codes.iter().any(|seen: &String| seen == code)
        {
            codes.push(code.to_string());
        }
    }
    (output.status.success(), codes)
}

/// The registry's command line examples, and its Rust ones that `generate json-schema` reads (the macro
/// crate's tests run the others): the failing one reports its entry and nothing else, and the fixed
/// one succeeds and reports nothing. The pages on jsonschemars.com show these.
#[test]
fn cli_registry_examples_report_their_diagnostic_and_their_fix_does_not() {
    let mut expected: Vec<(&str, Vec<String>, Outcome)> = Vec::new();
    let mut actual: Vec<(&str, Vec<String>, Outcome)> = Vec::new();
    let mut rust_examples: usize = 0;
    let reported = json_schema_rs::diagnostics::ALL
        .iter()
        .filter(|diagnostic: &&&Diagnostic| diagnostic.lifecycle != Lifecycle::Removed);
    for diagnostic in reported {
        let (failing, fixed): (Outcome, Outcome) = match diagnostic.example() {
            Some(Example::Command {
                files,
                failing,
                fixed,
                ..
            }) => {
                let files: Vec<(&str, &str)> = files
                    .iter()
                    .map(|file: &ExampleFile| (file.path, file.text))
                    .collect();
                (
                    example_outcome(failing, &files),
                    example_outcome(fixed, &files),
                )
            }
            Some(Example::File {
                command,
                files,
                path,
                failing,
                fixed,
                ..
            }) => {
                let mut files: Vec<(&str, &str)> = files
                    .iter()
                    .map(|file: &ExampleFile| (file.path, file.text))
                    .collect();
                files.push((path, failing));
                let failing: Outcome = example_outcome(command, &files);
                files.pop();
                files.push((path, fixed));
                (failing, example_outcome(command, &files))
            }
            Some(Example::Rust { failing, fixed, .. })
                if diagnostic.area == Area::ReverseCodegen =>
            {
                rust_examples += 1;
                let command: &str = "jsonschemars generate json-schema types.rs";
                (
                    example_outcome(command, &[("types.rs", failing)]),
                    example_outcome(command, &[("types.rs", fixed)]),
                )
            }
            _ => continue,
        };
        expected.push((
            diagnostic.code,
            vec![diagnostic.code.to_string()],
            (true, Vec::new()),
        ));
        actual.push((diagnostic.code, failing.1, fixed));
    }
    assert!(
        !expected.is_empty(),
        "the registry has examples the CLI runs"
    );
    assert_ne!(rust_examples, 0, "no Rust example ran");
    assert_eq!(expected, actual);
}

/// `--version` and `-V` print the package version (installers and package managers check it).
#[test]
fn cli_version_flags_print_package_version() {
    for flag in ["--version", "-V"] {
        let output = Command::new(jsonschemars_bin())
            .arg(flag)
            .output()
            .expect("run jsonschemars");
        assert!(
            output.status.success(),
            "{flag}[JSRS08008] payloads-invalid: {output:?}\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
        );
        assert_eq!(
            String::from_utf8(output.stdout).expect("utf-8 stdout"),
            format!("jsonschemars {}\n", env!("CARGO_PKG_VERSION")),
            "{flag}"
        );
    }
}

/// A subcommand takes no `--version`: the version is the tool's, asked of the top-level command.
#[test]
fn cli_subcommand_rejects_version_flag() {
    let output = Command::new(jsonschemars_bin())
        .args(["validate", "--version"])
        .output()
        .expect("run jsonschemars");
    assert!(!output.status.success(), "{output:?}");
}

#[test]
fn cli_generate_rust_single_file_to_output_dir() {
    let schema_json =
        r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_defs_ref() {
    let schema_json = r##"{
  "$defs": {
    "Address": {
      "type": "object",
      "properties": { "city": { "type": "string" } },
      "required": ["city"]
    }
  },
  "type": "object",
  "properties": { "address": { "$ref": "#/$defs/Address" } },
  "required": ["address"]
}"##;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Address {
    pub city: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub address: Address,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_enum_property() {
    let schema_json = r#"{"type":"object","properties":{"status":{"enum":["open","closed"]}},"required":["status"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Closed,
    Open,
}

json_schema_rs::string_enum!(Status);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub status: Status,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_wide_integer_enum_emits_suffixed_literals() {
    let schema_json = r#"{"title":"Wide","enum":[1,-3000000000,18446744073709551615]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, ToJsonSchema)]
pub enum Wide {
    #[json_schema(value = -3_000_000_000_i64)]
    NMinus3000000000,
    #[json_schema(value = 1)]
    N1,
    #[json_schema(value = 18_446_744_073_709_551_615_u64)]
    N18446744073709551615,
}

impl Serialize for Wide {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value: serde_json::Value = match self {
            Self::NMinus3000000000 => serde_json::json!(-3_000_000_000_i64),
            Self::N1 => serde_json::json!(1),
            Self::N18446744073709551615 => serde_json::json!(18_446_744_073_709_551_615_u64),
        };
        value.serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Wide {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value: serde_json::Value = serde::Deserialize::deserialize(deserializer)?;
        if json_schema_rs::json_equal(&value, &serde_json::json!(-3_000_000_000_i64)) {
            return Ok(Self::NMinus3000000000);
        }
        if json_schema_rs::json_equal(&value, &serde_json::json!(1)) {
            return Ok(Self::N1);
        }
        if json_schema_rs::json_equal(&value, &serde_json::json!(18_446_744_073_709_551_615_u64)) {
            return Ok(Self::N18446744073709551615);
        }
        Err(serde::de::Error::custom(format!("value {value} not in enum (allowed: {})", "-3000000000, 1, 18446744073709551615")))
    }
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_enum_collision() {
    let schema_json = r#"{"type":"object","properties":{"t":{"enum":["a","A"]}},"required":["t"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum T {
    #[serde(rename = "A")]
    A0,
    #[serde(rename = "a")]
    A1,
}

json_schema_rs::string_enum!(T);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub t: T,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_enum_dedupe() {
    let schema_json = r#"{"type":"object","properties":{"a":{"enum":["x","y"]},"b":{"enum":["x","y"]}},"required":["a"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum A {
    X,
    Y,
}

json_schema_rs::string_enum!(A);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub a: A,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<A>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_enum_duplicate_values() {
    let schema_json = r#"{"type":"object","properties":{"t":{"enum":["A","A","A","a","a","a","a","a","a","a"]}},"required":["t"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum T {
    #[serde(rename = "A")]
    A0,
    #[serde(rename = "a")]
    A1,
}

json_schema_rs::string_enum!(T);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub t: T,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_enum_non_rust_compliant() {
    let schema_json = r#"{"type":"object","properties":{"id":{"enum":["/8633","todd.griffin"]}},"required":["id"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum Id {
    #[serde(rename = "/8633")]
    E8633,
    #[serde(rename = "todd.griffin")]
    ToddGriffin,
}

json_schema_rs::string_enum!(Id);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: Id,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_integer_property() {
    let schema_json =
        r#"{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub count: i64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_optional_integer() {
    let schema_json = r#"{"type":"object","properties":{"count":{"type":"integer"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_integer_with_min_max_emits_u8() {
    let schema_json = r#"{"type":"object","properties":{"byte":{"type":"integer","minimum":0,"maximum":255}},"required":["byte"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub byte: u8,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_integer_with_exclusive_bounds_emits_u8() {
    let schema_json = r#"{"type":"object","properties":{"byte":{"type":"integer","exclusiveMinimum":-1,"exclusiveMaximum":256}},"required":["byte"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub byte: u8,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_number_with_min_max_emits_f64() {
    let schema_json = r#"{"type":"object","properties":{"value":{"type":"number","minimum":0.5,"maximum":100.5}},"required":["value"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub value: f64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_float_property() {
    let schema_json =
        r#"{"type":"object","properties":{"value":{"type":"number"}},"required":["value"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub value: f64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_optional_float() {
    let schema_json = r#"{"type":"object","properties":{"value":{"type":"number"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_boolean_property() {
    let schema_json = r#"{"type":"object","properties":{"enabled":{"type":"boolean"},"flag":{"type":"boolean"}},"required":["enabled"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<bool>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_type_array_with_null() {
    let schema_json = r#"{"type":"object","properties":{"name":{"type":["string","null"]}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual: String = std::fs::read_to_string(&out_path).expect("read output");
    let expected: &str = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub name: json_schema_rs::Nullable<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_boolean_subschemas() {
    let schema_json = r#"{"type":"object","properties":{"anything":true,"never":false,"tags":{"type":"array","items":true}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual: String = std::fs::read_to_string(&out_path).expect("read output");
    let expected: &str = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, deserialize_with = "deserialize_some", skip_serializing_if = "Option::is_none")]
    pub anything: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<serde_json::Value>>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_array_required() {
    let schema_json = r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"}}},"required":["tags"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub tags: Vec<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_array_optional() {
    let schema_json =
        r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"}}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-flatten-single-entry-combinators` generates a one-entry `anyOf` of a `$ref` as the
/// referenced definition's type.
#[test]
fn cli_generate_rust_flatten_single_entry_combinators_flag() {
    let schema_json = r##"{"type":"object","properties":{"pet":{"anyOf":[{"$ref":"#/$defs/Cat"}]}},"$defs":{"Cat":{"type":"object","properties":{"meow":{"type":"boolean"}}}}}"##;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-flatten-single-entry-combinators"]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Cat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meow: Option<bool>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pet: Option<Cat>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-constrained-newtypes` generates a newtype for a constrained string, validated through
/// the embedded schema.
#[test]
fn cli_generate_rust_constrained_newtypes_flag() {
    let schema_json = r#"{"type":"object","properties":{"code":{"type":"string","maxLength":3}},"required":["code"],"additionalProperties":false}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-constrained-newtypes", "true"]);
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(max_length = 3)]
pub struct Code(String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub code: Code,
}

json_schema_rs::constrained_newtypes!(TYPE_VALIDATORS {
    0 => string Code(String),
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"properties":{"code":{"maxLength":3,"type":"string"}}}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#/properties/code"],
    ],
);

"##
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// By default each type gets `validate` and `TryFrom<serde_json::Value>`, a constrained string is
/// a newtype, and the schema file is embedded pruned to what validation reads, under a URI that
/// does not depend on where the file is (its path relative to the input files' common directory).
#[test]
fn cli_generate_rust_validating_types_by_default_with_machine_independent_uri() {
    let schema_json = r#"{"title":"Person","description":"A person","type":"object","properties":{"name":{"type":"string","minLength":2,"examples":["Ada"]}},"required":["name"],"additionalProperties":false,"$defs":{"Unused":{"type":"integer"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path: PathBuf = temp_dir.path().join("schema.json");
    fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args(["generate", "rust", "-o"])
        .arg(out_dir.path())
        .arg(&schema_path)
        .output()
        .expect("run jsonschemars");
    let actual: (bool, String) = (
        output.status.success(),
        fs::read_to_string(out_dir.path().join("schema.rs")).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

/// # Examples
///
/// ```json
/// "Ada"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(description = "", min_length = 2)]
pub struct Name(String);

/// A person
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Person")]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub name: Name,
}

json_schema_rs::self_validating_types!(TYPE_VALIDATORS {
    1 => Person,
});

json_schema_rs::constrained_newtypes!(TYPE_VALIDATORS {
    0 => string Name(String),
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"additionalProperties":false,"properties":{"name":{"minLength":2,"type":"string"}},"required":["name"],"type":"object"}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#/properties/name"],
        &["#"],
    ],
);

"##
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// The same schema files generate the same code wherever they are: in different directories,
/// named by different paths, from a different working directory.
#[test]
fn cli_generate_rust_output_does_not_depend_on_the_input_location() {
    let a_json =
        r#"{"type":"object","properties":{"pet":{"$ref":"sub/b.json"}},"required":["pet"]}"#;
    let b_json = r#"{"title":"Pet","type":"object","properties":{"kind":{"anyOf":[{"type":"string","maxLength":3},{"type":"string","pattern":"^long"}]}}}"#;
    let generate = |nesting: &str| -> (bool, Vec<(String, String)>) {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let root: PathBuf = temp_dir.path().join(nesting);
        fs::create_dir_all(root.join("sub")).expect("create dirs");
        fs::write(root.join("a.json"), a_json).expect("write a");
        fs::write(root.join("sub").join("b.json"), b_json).expect("write b");
        let out_dir = tempfile::tempdir().expect("temp out dir");
        let output = Command::new(jsonschemars_bin())
            .current_dir(temp_dir.path())
            .args(["generate", "rust", "-o"])
            .arg(out_dir.path())
            .arg(PathBuf::from(nesting).join("a.json"))
            .arg(root.join("sub").join("b.json"))
            .output()
            .expect("run jsonschemars");
        let mut files: Vec<(String, String)> = walkdir_files(out_dir.path());
        files.sort();
        (output.status.success(), files)
    };
    let expected: (bool, Vec<(String, String)>) = generate("x");
    let actual: (bool, Vec<(String, String)>) = generate("deeply/nested/elsewhere");
    assert_eq!(expected, actual);
}

/// Every file under `dir`, as (path relative to `dir`, content).
fn walkdir_files(dir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current).expect("read dir") {
            let path: PathBuf = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative: String = path
                    .strip_prefix(dir)
                    .expect("under dir")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((relative, fs::read_to_string(&path).expect("read file")));
            }
        }
    }
    out
}

/// Without `--cgs-flatten-single-entry-combinators`, a one-entry `anyOf` of a `$ref` is a
/// one-variant untagged union.
#[test]
fn cli_generate_rust_single_entry_any_of_without_flatten_flag_emits_union() {
    let schema_json = r##"{"type":"object","properties":{"pet":{"anyOf":[{"$ref":"#/$defs/Cat"}]}},"$defs":{"Cat":{"type":"object","properties":{"meow":{"type":"boolean"}}}}}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Cat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meow: Option<bool>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum PetAnyOf {
    Cat(Cat),
}

json_schema_rs::deserialize_untagged!(PetAnyOf { Cat(Cat) });

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pet: Option<PetAnyOf>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A map property and a struct's typed unknown keys, for `--cgs-map-type`.
const MAPS_SCHEMA: &str = r#"{"type":"object","properties":{"labels":{"type":"object","additionalProperties":{"type":"integer"}}},"additionalProperties":{"type":"string"}}"#;

/// typify's `--map-type ::std::collections::HashMap` is `--cgs-map-type hash-map`.
#[test]
fn cli_generate_rust_map_type_hash_map_flag() {
    let actual: (bool, String) = cli_generate_single(MAPS_SCHEMA, &["--cgs-map-type", "hash-map"]);
    let expected: (bool, String) = (true, "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, deserialize_with = \"json_schema_rs::integer::deserialize\", skip_serializing_if = \"Option::is_none\")]
    pub labels: Option<HashMap<String, i64>>,
    #[serde(flatten)]
    pub additional: HashMap<String, String>,
}

".to_string());
    assert_eq!(expected, actual);
}

/// typify's `-b` is `--cgs-builders`: every struct gets a builder in the `builder` module.
#[test]
fn cli_generate_rust_builders_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"type":"object","required":["name"],"properties":{"name":{"type":"string"},"weight":{"type":"integer","minimum":0,"maximum":255}},"additionalProperties":false}"#,
        &["--cgs-builders"],
    );
    let expected: (bool, String) = (true, "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub name: String,
    #[serde(default, deserialize_with = \"json_schema_rs::integer::deserialize\", skip_serializing_if = \"Option::is_none\")]
    pub weight: Option<u8>,
}

/// The builders of this module's structs (`Name::builder()`).
pub mod builder {
    json_schema_rs::builder!(Root {
        required name: String,
        optional weight: u8,
    });
}

".to_string());
    assert_eq!(expected, actual);
}

/// `--cgs-schema-defaults`: a default on a union whose variants are all the union itself ends the search
/// for a fitting variant, and gets no `Default`.
#[test]
fn cli_generate_rust_schema_defaults_of_a_union_of_itself() {
    let actual: (bool, String) = cli_generate_single(
        r##"{"default":1,"anyOf":[{"$ref":"#"},{"$ref":"#"}]}"##,
        &["--cgs-schema-defaults"],
    );
    let expected: (bool, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum Root {
    Root0(Box<Root>),
    Root1(Box<Root>),
}

json_schema_rs::deserialize_untagged!(Root { Root0(Box<Root>), Root1(Box<Root>) });

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// Keys one `allOf` branch types and another denies are denied: `deny_unknown_fields` and no map.
#[test]
fn cli_generate_rust_denied_keys_beside_typed_keys() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"allOf":[{"additionalProperties":{"type":"integer"}},{"additionalProperties":false}]}"#,
        &[],
    );
    let expected: (bool, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A root that redirects a `$dynamicRef` of the schema it names validates at the root (`#`).
#[test]
fn cli_generate_rust_root_redirecting_a_dynamic_reference() {
    let actual: (bool, String) = cli_generate_single(
        r##"{"$id":"https://x.test/root","$ref":"name","$defs":{"T":{"$dynamicAnchor":"T","minLength":2},"name":{"$id":"name","type":"string","$dynamicRef":"#T","$defs":{"T":{"$dynamicAnchor":"T"}}}}}"##,
        &["--cgs-constrained-newtypes", "true"],
    );
    let expected: (bool, String) = (true, r###"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(id = "https://x.test/root")]
pub struct Root(String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(min_length = 2)]
pub struct T(String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(id = "name")]
pub struct Name(String);

json_schema_rs::constrained_newtypes!(TYPE_VALIDATORS {
    0 => string Root(String),
    1 => string T(String),
    2 => string Name(String),
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r##"{"$defs":{"T":{"$dynamicAnchor":"T","minLength":2},"name":{"$defs":{"T":{"$dynamicAnchor":"T"}},"$dynamicRef":"#T","$id":"name","type":"string"}},"$id":"https://x.test/root","$ref":"name"}"##,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#"],
        &["#/$defs/T"],
        &["https://x.test/name#"],
    ],
);

"###.to_string());
    assert_eq!(expected, actual);
}

/// An `allOf` definition nothing refers to is named after its key.
#[test]
fn cli_generate_rust_unreferenced_all_of_definition() {
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct A {
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct B {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub b: i64,
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

pub type Root = serde_json::Value;

"#
        .to_string(),
    );
    let actual: (bool, String) = cli_generate_single(
        r##"{"$defs":{"A":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"B":{"allOf":[{"$ref":"#/$defs/A"},{"properties":{"b":{"type":"integer"}},"required":["b"]}]}}}"##,
        &[],
    );
    assert_eq!(expected, actual);
}

/// Draft 0: a member is a field the object must have unless its schema, or the one its `$ref`
/// names, is `optional`.
#[test]
fn cli_generate_rust_draft_0_optional_members() {
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub needed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spare: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    let actual: (bool, String) = cli_generate_single(
        r##"{"$schema":"http://json-schema.org/draft-00/schema#","type":"object","properties":{"needed":{"$ref":"#definitions.needed"},"spare":{"$ref":"#definitions.spare"}},"definitions":{"needed":{"type":"string"},"spare":{"type":"string","optional":true}}}"##,
        &[],
    );
    assert_eq!(expected, actual);
}

/// The root keeps its title over an unreferenced `allOf` definition keyed the same.
#[test]
fn cli_generate_rust_unreferenced_all_of_definition_keyed_like_the_root_title() {
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Doc")]
pub struct Doc {
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub d: Option<i64>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct A {
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Doc0 {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub c: i64,
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    let actual: (bool, String) = cli_generate_single(
        r##"{"title":"Doc","type":"object","properties":{"d":{"type":"integer"}},"$defs":{"A":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"Doc":{"allOf":[{"$ref":"#/$defs/A"},{"properties":{"c":{"type":"integer"}},"required":["c"]}]}}}"##,
        &[],
    );
    assert_eq!(expected, actual);
}

/// `--cgs-schema-defaults`: a struct whose properties have defaults implements `Default` with them.
#[test]
fn cli_generate_rust_schema_defaults_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"type":"object","properties":{"name":{"type":"string","default":"carrot"}},"additionalProperties":false}"#,
        &["--cgs-schema-defaults"],
    );
    let expected: (bool, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    #[serde(skip_serializing_if = \"Option::is_none\")]
    #[json_schema(default = \"carrot\")]
    pub name: Option<String>,
}

impl Root {
    /// The field's value, or its schema `default` when the key is absent.
    #[must_use]
    pub fn name_or_default(&self) -> &str {
        self.name.as_deref().unwrap_or(\"carrot\")
    }
}

json_schema_rs::schema_default!(Root, \"{\\\"name\\\":\\\"carrot\\\"}\");

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-string-enum-impls false`: a string enum gets no `Display` / `FromStr` impls.
#[test]
fn cli_generate_rust_string_enum_impls_off_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"enum":["pea","sweet potato"]}"#,
        &["--cgs-string-enum-impls", "false"],
    );
    let expected: (bool, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum Root {
    #[serde(rename = \"pea\")]
    Pea,
    #[serde(rename = \"sweet potato\")]
    SweetPotato,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "indexmap")]
#[test]
fn cli_generate_rust_map_type_index_map_flag() {
    let actual: (bool, String) = cli_generate_single(MAPS_SCHEMA, &["--cgs-map-type", "index-map"]);
    let expected: (bool, String) = (true, "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use indexmap::IndexMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, deserialize_with = \"json_schema_rs::integer::deserialize\", skip_serializing_if = \"Option::is_none\")]
    pub labels: Option<IndexMap<String, i64>>,
    #[serde(flatten)]
    pub additional: IndexMap<String, String>,
}

".to_string());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unique_items_hash_set_flag() {
    let schema_json = r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"},"uniqueItems":true}},"required":["tags"]}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-unique-items", "hash-set"]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;
use std::collections::HashSet;

/// Deserializes `uniqueItems` arrays into sets: a duplicate item is an error, never dropped.
mod unique_items {
    use serde::Deserialize;

    /// A set that reports whether an inserted item was new.
    pub(super) trait UniqueSet: Default {
        type Item;
        fn with_capacity(capacity: usize) -> Self;
        fn insert_new(&mut self, item: Self::Item) -> bool;
    }

    impl<T: std::hash::Hash + Eq> UniqueSet for std::collections::HashSet<T> {
        type Item = T;
        fn with_capacity(capacity: usize) -> Self {
            Self::with_capacity(capacity)
        }
        fn insert_new(&mut self, item: T) -> bool {
            self.insert(item)
        }
    }

    struct Visitor<S>(std::marker::PhantomData<S>);

    impl<'de, S> serde::de::Visitor<'de> for Visitor<S>
    where
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        type Value = S;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array with unique items")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<S, A::Error> {
            let mut set: S = S::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
            let mut index: usize = 0;
            while let Some(item) = seq.next_element()? {
                if !set.insert_new(item) {
                    return Err(serde::de::Error::custom(format_args!(
                        "duplicate item at index {index} of an array with uniqueItems"
                    )));
                }
                index += 1;
            }
            Ok(set)
        }
    }

    /// An array read into the set `S`.
    struct Unique<S>(S);

    impl<'de, S> Deserialize<'de> for Unique<S>
    where
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer
                .deserialize_seq(Visitor(std::marker::PhantomData))
                .map(Unique)
        }
    }

    pub(super) fn required<'de, D, S>(deserializer: D) -> Result<S, D::Error>
    where
        D: serde::Deserializer<'de>,
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        Unique::deserialize(deserializer).map(|unique: Unique<S>| unique.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "unique_items::required")]
    #[json_schema(unique_items)]
    pub tags: HashSet<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unique_items_btree_set_closed_struct_items() {
    let schema_json = r#"{"type":"object","properties":{"points":{"type":"array","items":{"type":"object","properties":{"x":{"type":"integer"}},"required":["x"],"additionalProperties":false},"uniqueItems":true}},"required":["points"]}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-unique-items", "btree-set"]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;
use std::collections::BTreeSet;

/// Deserializes `uniqueItems` arrays into sets: a duplicate item is an error, never dropped.
mod unique_items {
    use serde::Deserialize;

    /// A set that reports whether an inserted item was new.
    pub(super) trait UniqueSet: Default {
        type Item;
        fn with_capacity(capacity: usize) -> Self;
        fn insert_new(&mut self, item: Self::Item) -> bool;
    }

    impl<T: Ord> UniqueSet for std::collections::BTreeSet<T> {
        type Item = T;
        fn with_capacity(_capacity: usize) -> Self {
            Self::new()
        }
        fn insert_new(&mut self, item: T) -> bool {
            self.insert(item)
        }
    }

    struct Visitor<S>(std::marker::PhantomData<S>);

    impl<'de, S> serde::de::Visitor<'de> for Visitor<S>
    where
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        type Value = S;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array with unique items")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<S, A::Error> {
            let mut set: S = S::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
            let mut index: usize = 0;
            while let Some(item) = seq.next_element()? {
                if !set.insert_new(item) {
                    return Err(serde::de::Error::custom(format_args!(
                        "duplicate item at index {index} of an array with uniqueItems"
                    )));
                }
                index += 1;
            }
            Ok(set)
        }
    }

    /// An array read into the set `S`.
    struct Unique<S>(S);

    impl<'de, S> Deserialize<'de> for Unique<S>
    where
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer
                .deserialize_seq(Visitor(std::marker::PhantomData))
                .map(Unique)
        }
    }

    pub(super) fn required<'de, D, S>(deserializer: D) -> Result<S, D::Error>
    where
        D: serde::Deserializer<'de>,
        S: UniqueSet,
        S::Item: Deserialize<'de>,
    {
        Unique::deserialize(deserializer).map(|unique: Unique<S>| unique.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Point {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub x: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "unique_items::required")]
    #[json_schema(unique_items)]
    pub points: BTreeSet<Point>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "indexmap"))]
#[test]
fn cli_generate_rust_unique_items_index_set_needs_indexmap_feature() {
    let schema_json = r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"},"uniqueItems":true}}}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-unique-items", "index-set"]);
    let expected: (bool, String) = (false, String::new());
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "indexmap"))]
#[test]
fn cli_generate_rust_map_type_index_map_needs_indexmap_feature() {
    let actual: (bool, String) = cli_generate_single(MAPS_SCHEMA, &["--cgs-map-type", "index-map"]);
    let expected: (bool, String) = (false, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_array_unique_items_true() {
    let schema_json = r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"},"uniqueItems":true}},"required":["tags"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[json_schema(unique_items)]
    pub tags: Vec<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_array_min_items_max_items() {
    let schema_json = r#"{"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":5}},"required":["tags"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[json_schema(min_items = 2, max_items = 5)]
    pub tags: Vec<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_string_min_length_max_length() {
    let schema_json = r#"{"type":"object","properties":{"name":{"type":"string","minLength":2,"maxLength":50}},"required":["name"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[json_schema(min_length = 2, max_length = 50)]
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_string_pattern() {
    let schema_json = r#"{"type":"object","properties":{"name":{"type":"string","pattern":"^[a-z]+$"}},"required":["name"]}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let out_path = out_dir.path().join("schema.rs");
    let actual: (bool, String) = (
        output.status.success(),
        std::fs::read_to_string(&out_path).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        concat!(
            "//! Generated by json-schema-rs. Do not edit manually.\n\n",
            "use serde::Serialize;\n",
            "use json_schema_rs_macro::{Deserialize, ToJsonSchema};\n",
            "use std::collections::BTreeMap;\n\n",
            "#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]\n",
            "pub struct Root {\n",
            "    #[json_schema(pattern = \"^[a-z]+$\")]\n",
            "    pub name: String,\n",
            "    #[serde(flatten)]\n",
            "    pub additional: BTreeMap<String, serde_json::Value>,\n",
            "}\n\n"
        )
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_unsupported_language_exit_nonzero_and_stderr() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("x.json");
    std::fs::write(
        &schema_path,
        r#"{"type":"object","properties":{"x":{"type":"string"}}}"#,
    )
    .expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "python",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(!output.status.success(), "generate python should fail");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(
        stderr.contains("unsupported"),
        "stderr should mention unsupported language: {stderr}"
    );
    assert!(
        stderr.contains("supported: rust, json-schema"),
        "stderr should list the supported languages: {stderr}"
    );
}

#[test]
fn cli_generate_rust_multiple_files_mirror_paths() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let a_path = temp_dir.path().join("a.json");
    let b_path = temp_dir.path().join("b.json");
    std::fs::write(
        &a_path,
        r#"{"type":"object","properties":{"a":{"type":"string"}}}"#,
    )
    .expect("write a");
    std::fs::write(
        &b_path,
        r#"{"type":"object","properties":{"b":{"type":"string"}}}"#,
    )
    .expect("write b");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            a_path.to_str().unwrap(),
            b_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let a_rs = std::fs::read_to_string(out_dir.path().join("a.rs")).expect("read a.rs");
    let b_rs = std::fs::read_to_string(out_dir.path().join("b.rs")).expect("read b.rs");
    assert!(
        a_rs.contains("pub a: Option<String>"),
        "a.rs should have field a"
    );
    assert!(
        b_rs.contains("pub b: Option<String>"),
        "b.rs should have field b"
    );
}

/// Inputs whose output paths would be the same (`x/a.json` and `y/a.json` as files, and
/// `a.json` found under a directory input) each keep their own module: the first keeps `a`, the
/// others are numbered in input order, and nothing is overwritten.
#[test]
fn cli_generate_rust_inputs_with_one_output_path_get_distinct_modules() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let inputs: [(&str, &str); 3] = [("x", "Xa"), ("y", "Ya"), ("d", "Da")];
    for (dir, title) in inputs {
        let dir_path: PathBuf = temp_dir.path().join(dir);
        fs::create_dir_all(&dir_path).expect("create input dir");
        fs::write(
            dir_path.join("a.json"),
            format!(
                r#"{{"title":"{title}","type":"object","properties":{{"p":{{"type":"string"}}}}}}"#
            ),
        )
        .expect("write schema");
    }
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "-o",
            out_dir.path().to_str().expect("utf-8 path"),
            temp_dir
                .path()
                .join("x/a.json")
                .to_str()
                .expect("utf-8 path"),
            temp_dir
                .path()
                .join("y/a.json")
                .to_str()
                .expect("utf-8 path"),
            temp_dir.path().join("d").to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut files: Vec<String> = fs::read_dir(out_dir.path())
        .expect("read out dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    files.sort();
    let structs: Vec<bool> = [("a.rs", "Xa"), ("a_2.rs", "Ya"), ("a_3.rs", "Da")]
        .iter()
        .map(|(file, title)| {
            fs::read_to_string(out_dir.path().join(file))
                .expect("read module")
                .contains(&format!("pub struct {title} "))
        })
        .collect();
    let mod_rs: String = fs::read_to_string(out_dir.path().join("mod.rs")).expect("read mod.rs");
    assert_eq!(vec!["a.rs", "a_2.rs", "a_3.rs", "mod.rs"], files);
    assert_eq!(
        vec![true, true, true],
        structs,
        "a.rs, a_2.rs, a_3.rs hold Xa, Ya, Da"
    );
    assert!(
        mod_rs.ends_with("pub mod a;\npub mod a_2;\npub mod a_3;\n"),
        "mod.rs should declare a, a_2 and a_3: {mod_rs}"
    );
}

#[test]
fn cli_generate_rust_dir_recursive_mirrors_structure() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let nested = temp_dir.path().join("nested");
    std::fs::create_dir_all(&nested).expect("create nested");
    std::fs::write(
        temp_dir.path().join("root.json"),
        r#"{"type":"object","properties":{"x":{"type":"string"}}}"#,
    )
    .expect("write root");
    std::fs::write(
        nested.join("child.json"),
        r#"{"type":"object","properties":{"y":{"type":"string"}}}"#,
    )
    .expect("write child");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            temp_dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let root_rs = std::fs::read_to_string(out_dir.path().join("root.rs")).expect("read root.rs");
    let child_rs = std::fs::read_to_string(out_dir.path().join("nested").join("child.rs"))
        .expect("read nested/child.rs");
    assert!(
        root_rs.contains("pub x: Option<String>"),
        "root.rs should have field x"
    );
    assert!(
        child_rs.contains("pub y: Option<String>"),
        "nested/child.rs should have field y"
    );
    let root_mod = std::fs::read_to_string(out_dir.path().join("mod.rs")).expect("read mod.rs");
    let nested_mod = std::fs::read_to_string(out_dir.path().join("nested").join("mod.rs"))
        .expect("read nested/mod.rs");
    assert!(
        root_mod.contains("pub mod nested;") && root_mod.contains("pub mod root;"),
        "root mod.rs should re-export nested and root: {root_mod}"
    );
    assert!(
        nested_mod.contains("pub mod child;"),
        "nested/mod.rs should re-export child: {nested_mod}"
    );
}

#[test]
fn cli_generate_rust_ingestion_single_failure_logs_path_and_exits_nonzero() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let bad_path = temp_dir.path().join("bad.json");
    std::fs::write(&bad_path, r#"{"type":"object","properties":{}"#).expect("write invalid json");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            bad_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(!output.status.success(), "should exit non-zero");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("bad.json"),
        "stderr should contain failing file path: {stderr}"
    );
    assert!(
        stderr.contains("invalid JSON Schema") || stderr.contains("EOF"),
        "stderr should contain error reason: {stderr}"
    );
}

#[test]
fn cli_generate_rust_ingestion_multiple_failures_logs_all_and_exits_nonzero() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let bad1 = temp_dir.path().join("bad1.json");
    let bad2 = temp_dir.path().join("bad2.json");
    std::fs::write(&bad1, r#"{"type":"object"#).expect("write bad1");
    std::fs::write(&bad2, r"not json").expect("write bad2");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            bad1.to_str().unwrap(),
            bad2.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(!output.status.success(), "should exit non-zero");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected_bad1 = stderr.contains("bad1.json");
    let expected_bad2 = stderr.contains("bad2.json");
    assert!(
        expected_bad1 && expected_bad2,
        "stderr should contain both failing file paths; stderr: {stderr}"
    );
}

#[test]
fn cli_generate_rust_ingestion_partial_success_no_output_written() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let good_path = temp_dir.path().join("good.json");
    let bad_path = temp_dir.path().join("bad.json");
    std::fs::write(
        &good_path,
        r#"{"type":"object","properties":{"x":{"type":"string"}}}"#,
    )
    .expect("write good");
    std::fs::write(&bad_path, r#"{"type":"object"#).expect("write bad");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            good_path.to_str().unwrap(),
            bad_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(!output.status.success(), "should exit non-zero");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("bad.json"),
        "stderr should log failing file: {stderr}"
    );
    let good_rs = out_dir.path().join("good.rs");
    assert!(
        !good_rs.exists(),
        "no output should be written when any ingestion fails: {good_rs:?} should not exist"
    );
}

#[test]
fn cli_generate_rust_hyphenated_paths_sanitized_and_mod_rs_emitted() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let sub_dir = temp_dir.path().join("sub-dir");
    std::fs::create_dir_all(&sub_dir).expect("create sub-dir");
    std::fs::write(
        temp_dir.path().join("schema-1.json"),
        r#"{"type":"object","properties":{"a":{"type":"string"}}}"#,
    )
    .expect("write schema-1");
    std::fs::write(
        sub_dir.join("schema-2.json"),
        r#"{"type":"object","properties":{"b":{"type":"string"}}}"#,
    )
    .expect("write schema-2");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            temp_dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let schema_1_rs = out_dir.path().join("schema_1.rs");
    let sub_dir_schema_2 = out_dir.path().join("sub_dir").join("schema_2.rs");
    assert!(
        schema_1_rs.exists(),
        "schema_1.rs should exist (sanitized from schema-1.json)"
    );
    assert!(
        sub_dir_schema_2.exists(),
        "sub_dir/schema_2.rs should exist (sanitized path)"
    );
    let root_mod = std::fs::read_to_string(out_dir.path().join("mod.rs")).expect("read mod.rs");
    let expected_root =
        root_mod.contains("pub mod schema_1;") && root_mod.contains("pub mod sub_dir;");
    assert!(
        expected_root,
        "root mod.rs should declare schema_1 and sub_dir: {root_mod}"
    );
    let sub_dir_mod = std::fs::read_to_string(out_dir.path().join("sub_dir").join("mod.rs"))
        .expect("read sub_dir/mod.rs");
    assert!(
        sub_dir_mod.contains("pub mod schema_2;"),
        "sub_dir/mod.rs should declare schema_2: {sub_dir_mod}"
    );
}

#[test]
fn cli_generate_rust_optional_string() {
    let schema_json = r#"{"type":"object","properties":{"name":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_description() {
    let schema_json = r#"{"type":"object","description":"Root type","properties":{"name":{"type":"string","description":"User name"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

/// Root type
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    /// User name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_nested_object() {
    let schema_json = r#"{"type":"object","properties":{"address":{"type":"object","properties":{"city":{"type":"string"},"street_address":{"type":"string"}}}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Address {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub street_address: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_hyphenated_property_key() {
    let schema_json = r#"{"type":"object","properties":{"foo-bar":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out_path = out_dir.path().join("schema.rs");
    let actual = std::fs::read_to_string(&out_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(rename = "foo-bar", skip_serializing_if = "Option::is_none")]
    pub foo_bar: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_digit_led_and_punctuation_keys() {
    let schema_json: &str = r#"{"type":"object","properties":{"1 a":{"type":"string"},"1B":{"type":"string"},"2FaB":{"type":"string"},"2.b":{"type":"string"},"_1a":{"type":"string"},"__":{"type":"string"},"!!":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: String =
        std::fs::read_to_string(out_dir.path().join("schema.rs")).expect("read output");
    let expected: &str = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(rename = "!!", skip_serializing_if = "Option::is_none")]
    pub empty0: Option<String>,
    #[serde(rename = "1 a", skip_serializing_if = "Option::is_none")]
    pub field_1_a: Option<String>,
    #[serde(rename = "1B", skip_serializing_if = "Option::is_none")]
    pub field_1b: Option<String>,
    #[serde(rename = "2.b", skip_serializing_if = "Option::is_none")]
    pub field_2_b: Option<String>,
    #[serde(rename = "2FaB", skip_serializing_if = "Option::is_none")]
    pub field_2fa_b: Option<String>,
    #[serde(rename = "_1a", skip_serializing_if = "Option::is_none")]
    pub field_1a: Option<String>,
    #[serde(rename = "__", skip_serializing_if = "Option::is_none")]
    pub empty1: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_dedupe_two_identical_schemas() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let a_path = temp_dir.path().join("a.json");
    let b_path = temp_dir.path().join("b.json");
    std::fs::write(&a_path, schema_json).expect("write a");
    std::fs::write(&b_path, schema_json).expect("write b");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            a_path.to_str().unwrap(),
            b_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let a_rs_path = out_dir.path().join("a.rs");
    assert!(
        a_rs_path.exists(),
        "a.rs should exist when two identical schemas"
    );
    let actual: String = std::fs::read_to_string(&a_rs_path).expect("read a.rs");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

pub use super::shared::Root;

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_dedupe_self_validating_types_across_documents() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let order_path = temp_dir.path().join("order.json");
    let customer_path = temp_dir.path().join("customer.json");
    std::fs::write(&order_path, r#"{"title":"Order","type":"object","properties":{"id":{"type":"string"},"address":{"title":"Address","type":"object","properties":{"street":{"type":"string","minLength":1}}}}}"#).expect("write order");
    std::fs::write(&customer_path, r#"{"title":"Customer","type":"object","properties":{"name":{"type":"string"},"address":{"title":"Address","type":"object","properties":{"street":{"type":"string","minLength":1}}}}}"#).expect("write customer");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "-o",
            out_dir.path().to_str().unwrap(),
            order_path.to_str().unwrap(),
            customer_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: String =
        std::fs::read_to_string(out_dir.path().join("shared.rs")).expect("read shared.rs");
    let expected: &str = r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
#[json_schema(min_length = 1)]
pub struct Street(String);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Address")]
pub struct Address {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub street: Option<Street>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

json_schema_rs::self_validating_types!(TYPE_VALIDATORS {
    1 => Address,
});

json_schema_rs::constrained_newtypes!(TYPE_VALIDATORS {
    0 => string Street(String),
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///order.json",
            json: r#"{"properties":{"address":{"properties":{"street":{"minLength":1,"type":"string"}},"type":"object"}}}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#/properties/address/properties/street"],
        &["#/properties/address"],
    ],
);

"##;
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_dedupe_nested_output_imports_shared_through_parent() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let sub_dir = temp_dir.path().join("sub");
    std::fs::create_dir_all(&sub_dir).expect("create sub");
    let c_path = sub_dir.join("c.json");
    let d_path = sub_dir.join("d.json");
    std::fs::write(&c_path, schema_json).expect("write c");
    std::fs::write(&d_path, schema_json).expect("write d");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            temp_dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let c_rs_path = out_dir.path().join("sub").join("c.rs");
    assert!(
        c_rs_path.exists(),
        "sub/c.rs should exist when schemas are in subdir"
    );
    let actual: String = std::fs::read_to_string(&c_rs_path).expect("read sub/c.rs");
    let expected = r"//! Generated by json-schema-rs. Do not edit manually.

pub use super::shared::Root;

";
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_dedupe_nested_output_subdirectory_mod_rs_reexports_shared() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let sub_dir = temp_dir.path().join("sub");
    std::fs::create_dir_all(&sub_dir).expect("create sub");
    std::fs::write(sub_dir.join("c.json"), schema_json).expect("write c");
    std::fs::write(sub_dir.join("d.json"), schema_json).expect("write d");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            temp_dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let read = |rel: &str| -> String {
        std::fs::read_to_string(out_dir.path().join(rel)).unwrap_or_default()
    };
    let expected: (bool, String, String) = (
        true,
        "pub mod shared;\npub mod sub;\n".to_string(),
        "pub mod c;\npub mod d;\n\npub use super::shared;\n".to_string(),
    );
    let actual: (bool, String, String) =
        (output.status.success(), read("mod.rs"), read("sub/mod.rs"));
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_model_name_source_property_key() {
    let schema_json = r#"{"type":"object","properties":{"address":{"type":"object","title":"FooBar","properties":{"city":{"type":"string"}}}}}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-model-name-source", "property-key"]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "FooBar")]
pub struct Address {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_string_root_emits_type_alias() {
    let schema_json = r#"{"type":"string"}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let out_path = out_dir.path().join("schema.rs");
    let actual: (bool, String) = (
        output.status.success(),
        std::fs::read_to_string(&out_path).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

pub type Root = String;

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_nullable_struct_root_emits_option_alias() {
    let schema_json = r#"{"type":["object","null"],"properties":{"a":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let out_path = out_dir.path().join("schema.rs");
    let actual: (bool, String) = (
        output.status.success(),
        std::fs::read_to_string(&out_path).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct RootInner {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

pub type Root = Option<RootInner>;

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_nullable_union_branch_validates_its_inner_type() {
    let schema_json = r#"{"type":"object","properties":{"p":{"oneOf":[{"anyOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},{"type":"null"}]},{"type":"string"}]}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let out_path = out_dir.path().join("schema.rs");
    let actual: (bool, String) = (
        output.status.success(),
        std::fs::read_to_string(&out_path).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct PVariant0 {
    pub a: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
#[json_schema(one_of)]
pub enum POneOf {
    Variant0(Option<PVariant0>),
    String(String),
}

json_schema_rs::deserialize_validated!(POneOf, TYPE_VALIDATORS, OneOf, Some(1), [0, 2], nullable [0], {
    0 => Variant0(Option<PVariant0>),
    _ => String(String),
});

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, deserialize_with = "deserialize_some", skip_serializing_if = "Option::is_none")]
    pub p: Option<POneOf>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

json_schema_rs::self_validating_types!(TYPE_VALIDATORS {
    0 => PVariant0,
    1 => POneOf,
    3 => Root,
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"properties":{"p":{"oneOf":[{"anyOf":[{"properties":{"a":{"type":"string"}},"required":["a"],"type":"object"},{"type":"null"}]},{"type":"string"}]}},"type":"object"}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#/properties/p/oneOf/0/anyOf/0"],
        &["#/properties/p"],
        &["#/properties/p/oneOf/1"],
        &["#"],
    ],
);

"##
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_deep_schema_succeeds() {
    let mut inner: serde_json::Value = serde_json::json!({
        "type": "object",
        "properties": { "value": { "type": "string" } }
    });
    for _ in 0..20 {
        inner = serde_json::json!({
            "type": "object",
            "properties": { "child": inner }
        });
    }
    let schema_json = serde_json::to_string(&inner).expect("serialize schema");
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "deep schema should succeed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs `jsonschemars generate rust -o <dir> <extra_args> schema.json` on `schema_json`;
/// returns whether it exited successfully and the generated `schema.rs` (empty when missing).
fn cli_generate_single(schema_json: &str, extra_args: &[&str]) -> (bool, String) {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
        ])
        .args(if extra_args.contains(&"--cgs-constrained-newtypes") {
            &[][..]
        } else {
            &["--cgs-constrained-newtypes", "false"][..]
        })
        .args(extra_args)
        .arg(schema_path.to_str().unwrap())
        .output()
        .expect("run jsonschemars");
    let generated: String =
        std::fs::read_to_string(out_dir.path().join("schema.rs")).unwrap_or_default();
    (output.status.success(), generated)
}

#[test]
fn cli_generate_rust_self_reference_root() {
    let schema_json = r##"{"title":"Node","type":"object","properties":{"value":{"type":"integer"},"next":{"$ref":"#"},"children":{"type":"array","items":{"$ref":"#"}}},"required":["value"]}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Node")]
pub struct Node {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Node>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<Node>>,
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub value: i64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_self_reference_defs() {
    // The root is the `$defs` entry, so it takes that name.
    let schema_json = r##"{"$defs":{"Tree":{"type":"object","properties":{"name":{"type":"string"},"children":{"type":"array","items":{"$ref":"#/$defs/Tree"}}},"required":["name"]}},"$ref":"#/$defs/Tree"}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Tree {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Tree>>,
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A struct over 256 bytes by value is boxed where a field holds it; one at the limit is not.
#[test]
fn cli_generate_rust_large_value_boxed() {
    let schema_json = r##"{"type":"object","properties":{"big":{"$ref":"#/$defs/Big"},"fits":{"$ref":"#/$defs/Fits"},"maybe_big":{"$ref":"#/$defs/Big"}},"required":["big","fits"],"additionalProperties":false,"$defs":{"Big":{"type":"object","properties":{"f0":{},"f1":{},"f2":{},"f3":{},"f4":{},"f5":{},"f6":{},"f7":{},"f8":{}},"required":["f0","f1","f2","f3","f4","f5","f6","f7","f8"],"additionalProperties":false},"Fits":{"type":"object","properties":{"f0":{},"f1":{},"f2":{},"f3":{},"f4":{},"f5":{},"f6":{},"f7":{}},"required":["f0","f1","f2","f3","f4","f5","f6","f7"],"additionalProperties":false}}}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Big {
    pub f0: serde_json::Value,
    pub f1: serde_json::Value,
    pub f2: serde_json::Value,
    pub f3: serde_json::Value,
    pub f4: serde_json::Value,
    pub f5: serde_json::Value,
    pub f6: serde_json::Value,
    pub f7: serde_json::Value,
    pub f8: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fits {
    pub f0: serde_json::Value,
    pub f1: serde_json::Value,
    pub f2: serde_json::Value,
    pub f3: serde_json::Value,
    pub f4: serde_json::Value,
    pub f5: serde_json::Value,
    pub f6: serde_json::Value,
    pub f7: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub big: Box<Big>,
    pub fits: Fits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maybe_big: Option<Box<Big>>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_mutual_recursion_defs() {
    let schema_json = r##"{"$defs":{"Person":{"type":"object","properties":{"name":{"type":"string"},"employer":{"$ref":"#/$defs/Company"}},"required":["name"]},"Company":{"type":"object","properties":{"title":{"type":"string"},"ceo":{"$ref":"#/$defs/Person"}},"required":["title"]}},"type":"object","properties":{"person":{"$ref":"#/$defs/Person"}},"required":["person"]}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Company {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceo: Option<Box<Person>>,
    pub title: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Person {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub employer: Option<Company>,
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub person: Person,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_anyof_ref_and_string_union() {
    let schema_json = r##"{"$defs":{"Cat":{"type":"object","properties":{"meow":{"type":"boolean"}},"required":["meow"],"additionalProperties":false},"Dog":{"type":"object","properties":{"bark":{"type":"integer"}},"required":["bark"],"additionalProperties":false}},"type":"object","properties":{"pets":{"type":"array","items":{"anyOf":[{"$ref":"#/$defs/Cat"},{"$ref":"#/$defs/Dog"},{"type":"string"}]}}},"required":["pets"]}"##;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cat {
    pub meow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dog {
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub bark: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum PetAnyOf {
    Cat(Cat),
    Dog(Dog),
    String(String),
}

json_schema_rs::deserialize_untagged!(PetAnyOf { Cat(Cat), Dog(Dog), String(String) });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub pets: Vec<PetAnyOf>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_oneof_const_discriminated() {
    let schema_json = r#"{"type":"object","properties":{"shapes":{"type":"array","items":{"oneOf":[{"title":"Circle","type":"object","properties":{"kind":{"const":"circle"},"radius":{"type":"number"}},"required":["kind","radius"]},{"title":"Square","type":"object","properties":{"kind":{"const":"square"},"side":{"type":"number"}},"required":["kind","side"]}]}}},"required":["shapes"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum CircleKind {
    #[serde(rename = "circle")]
    Circle,
}

json_schema_rs::string_enum!(CircleKind);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Circle")]
pub struct Circle {
    pub kind: CircleKind,
    pub radius: f64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum SquareKind {
    #[serde(rename = "square")]
    Square,
}

json_schema_rs::string_enum!(SquareKind);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Square")]
pub struct Square {
    pub kind: SquareKind,
    pub side: f64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToJsonSchema)]
#[serde(untagged)]
#[json_schema(one_of)]
pub enum ShapeOneOf {
    Circle(Circle),
    Square(Square),
}

json_schema_rs::deserialize_untagged!(ShapeOneOf { Circle(Circle), Square(Square) });

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub shapes: Vec<ShapeOneOf>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_nullable_anyof_option() {
    let schema_json = r#"{"type":"object","properties":{"label":{"anyOf":[{"type":"string"},{"type":"null"}]}},"required":["label"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "Option::deserialize")]
    #[json_schema(required)]
    pub label: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_type_array_integer_number() {
    let schema_json = r#"{"type":"object","properties":{"amount":{"type":["integer","number"]}},"required":["amount"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum Amount {
    Integer(i64),
    Number(f64),
}

json_schema_rs::deserialize_untagged!(Amount { Integer(i64 = with(json_schema_rs::integer::deserialize)), Number(f64) });

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub amount: Amount,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_nullable_absent_vs_null() {
    let schema_json = r#"{"type":"object","properties":{"required_nullable":{"type":["string","null"]},"optional_nullable":{"type":["string","null"]}},"required":["required_nullable"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(default, skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub optional_nullable: json_schema_rs::Nullable<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[json_schema(required)]
    pub required_nullable: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_non_string_enum() {
    let schema_json = r#"{"type":"object","properties":{"level":{"enum":[1,2.5,true,null,"high"]}},"required":["level"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, ToJsonSchema)]
pub enum Level {
    #[json_schema(value = "high")]
    High,
    #[json_schema(value = 1)]
    N1,
    #[json_schema(value = 2.5)]
    N2Point5,
    #[json_schema(value = true)]
    True,
}

impl Serialize for Level {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value: serde_json::Value = match self {
            Self::High => serde_json::json!("high"),
            Self::N1 => serde_json::json!(1),
            Self::N2Point5 => serde_json::json!(2.5),
            Self::True => serde_json::json!(true),
        };
        value.serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Level {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value: serde_json::Value = serde::Deserialize::deserialize(deserializer)?;
        if json_schema_rs::json_equal(&value, &serde_json::json!("high")) {
            return Ok(Self::High);
        }
        if json_schema_rs::json_equal(&value, &serde_json::json!(1)) {
            return Ok(Self::N1);
        }
        if json_schema_rs::json_equal(&value, &serde_json::json!(2.5)) {
            return Ok(Self::N2Point5);
        }
        if json_schema_rs::json_equal(&value, &serde_json::json!(true)) {
            return Ok(Self::True);
        }
        Err(serde::de::Error::custom(format!("value {value} not in enum (allowed: {})", "\"high\", 1, 2.5, true")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(deserialize_with = "Option::deserialize")]
    #[json_schema(required)]
    pub level: Option<Level>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unknown_properties_drop_omits_additional_field() {
    let schema_json =
        r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-unknown-properties", "drop"]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: String,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unknown_properties_capture_overrides_additional_properties_false() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-unknown-properties", "capture"]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_valid_payload_exit_zero() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"object","properties":{"x":{"type":"string"}}}"#,
        r#"{"x":"ok"}"#,
        &[],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_invalid_payload_exits_one_with_every_error() {
    let (_, actual): (String, (i32, String)) =
        run_cli_validate(r#"{"type":"object","required":["id"]}"#, "{}", &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: missing required property \"id\"\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_unparseable_payload_exits_two() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(r#"{"type":"object"}"#, "{", &[]);
    let expected: (i32, String) = (
        2,
        "error[JSRS01001] invalid-json: invalid JSON payload: EOF while parsing an object at line 1 column 1\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "uuid")]
#[test]
fn cli_generate_rust_uuid_property() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string","format":"uuid"}},"required":["id"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: Uuid,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_integer_reads_zero_fraction_numbers() {
    let schema_json = r#"{"type":"object","properties":{"n":{"type":"integer"},"small":{"type":"integer","minimum":0,"maximum":255},"list":{"type":"array","items":{"type":"integer"}},"either":{"type":["integer","string"]}},"required":["n"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum Either {
    Integer(i64),
    String(String),
}

json_schema_rs::deserialize_untagged!(Either { Integer(i64 = with(json_schema_rs::integer::deserialize)), String(String) });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub either: Option<Either>,
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub list: Option<Vec<i64>>,
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub n: i64,
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub small: Option<u8>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_draft4_integer_stays_lexical() {
    let schema_json = r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","properties":{"n":{"type":"integer"},"small":{"type":"integer","minimum":0,"maximum":255},"list":{"type":"array","items":{"type":"integer"}},"either":{"type":["integer","string"]}},"required":["n"]}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum Either {
    Integer(i64),
    String(String),
}

json_schema_rs::deserialize_untagged!(Either { Integer(i64), String(String) });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub either: Option<Either>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list: Option<Vec<i64>>,
    pub n: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small: Option<u8>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "uuid")]
#[test]
fn cli_generate_rust_uuid_format_typed_by_default_in_annotation_dialect() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string","format":"uuid"}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_ip_formats_are_std_net_types() {
    let schema_json = r#"{"type":"object","properties":{"v4":{"type":"string","format":"ipv4"},"v6":{"type":"string","format":"ipv6"}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v4: Option<std::net::Ipv4Addr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v6: Option<std::net::Ipv6Addr>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "chrono")]
#[test]
fn cli_generate_rust_chrono_formats_are_chrono_types() {
    let schema_json = r#"{"type":"object","properties":{"at":{"type":"string","format":"date-time"},"on":{"type":"string","format":"date"}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<chrono::DateTime<chrono::FixedOffset>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<chrono::NaiveDate>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_format_types_follow_dialect_keeps_annotated_uuid_string() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string","format":"uuid"}}}"#;
    let actual: (bool, String) =
        cli_generate_single(schema_json, &["--cgs-format-types", "follow-dialect"]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// An `OpenAPI` 3.1 `Pet`: a `oneOf` of `Cat` and `Dog` tagged by `petType`.
const PETS_DISCRIMINATED: &str = r##"{"openapi":"3.1.0","components":{"schemas":{"Pet":{"oneOf":[{"$ref":"#/components/schemas/Cat"},{"$ref":"#/components/schemas/Dog"}],"discriminator":{"propertyName":"petType","mapping":{"dog":"#/components/schemas/Dog"}}},"Cat":{"type":"object","required":["petType"],"properties":{"petType":{"type":"string"}}},"Dog":{"type":"object","required":["petType"],"properties":{"petType":{"type":"string"},"bark":{"type":"boolean"}}}}}}"##;

/// The line of `PETS_DISCRIMINATED`'s generated code that implements `Pet`'s `Deserialize`.
fn cli_pet_reader(discriminators: &str) -> (bool, String) {
    let (success, generated): (bool, String) = cli_generate_single(
        PETS_DISCRIMINATED,
        &[
            "--jss-input-format",
            "openapi",
            "--cgs-discriminators",
            discriminators,
        ],
    );
    let line: String = generated
        .lines()
        .find(|line| line.contains("::deserialize_"))
        .unwrap_or_default()
        .to_string();
    (success, line)
}

#[test]
fn cli_generate_rust_discriminators_tagged_reads_the_tag() {
    let expected: (bool, String) = (
        true,
        r#"json_schema_rs::deserialize_tagged!(Pet, "petType", { "Cat" => Cat(Cat), "dog" => Dog(Dog) });"#
            .to_string(),
    );
    let actual: (bool, String) = cli_pet_reader("tagged");
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_discriminators_ignored_stays_untagged() {
    let expected: (bool, String) = (
        true,
        "json_schema_rs::deserialize_untagged!(Pet { Cat(Cat), Dog(Dog) });".to_string(),
    );
    let actual: (bool, String) = cli_pet_reader("ignored");
    assert_eq!(expected, actual);
}

/// The `id` field line of the code generated for a `Pet` with a required `readOnly` `id`.
fn cli_read_only_id(flags: &[&str]) -> (bool, String) {
    let schema_json = r#"{"type":"object","required":["id"],"properties":{"id":{"type":"string","readOnly":true}}}"#;
    let (success, generated): (bool, String) = cli_generate_single(schema_json, flags);
    let line: String = generated
        .lines()
        .find(|line| line.contains("pub id:"))
        .unwrap_or_default()
        .to_string();
    (success, line)
}

#[test]
fn cli_generate_rust_read_write_only_optional_makes_required_read_only_an_option() {
    let expected: (bool, String) = (true, "    pub id: Option<String>,".to_string());
    let actual: (bool, String) = cli_read_only_id(&["--cgs-read-write-only", "optional"]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_read_write_only_defaults_to_follow_required() {
    let expected: Vec<(bool, String)> = vec![(true, "    pub id: String,".to_string()); 2];
    let actual: Vec<(bool, String)> = vec![
        cli_read_only_id(&[]),
        cli_read_only_id(&["--cgs-read-write-only", "follow-required"]),
    ];
    assert_eq!(expected, actual);
}

/// What `generate rust` with `flags` gives for a `Page` counted from 1 and nothing else: whether
/// it succeeds, the static its types validate and change values through, and the error output.
fn cli_page_static(flags: &[&str]) -> (bool, String, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let schema: PathBuf = dir.path().join("page.json");
    std::fs::write(
        &schema,
        r#"{"title":"Page","type":"object","properties":{"page":{"type":"integer","default":1}},"additionalProperties":false}"#,
    )
    .expect("write schema");
    let out: PathBuf = dir.path().join("out");
    let output = Command::new(jsonschemars_bin())
        .args(["generate", "rust", "-o"])
        .arg(&out)
        .args(flags)
        .arg(&schema)
        .output()
        .expect("run jsonschemars");
    let generated: String = std::fs::read_to_string(out.join("page.rs")).unwrap_or_default();
    let at: usize = generated.find("static ").unwrap_or(generated.len());
    (
        output.status.success(),
        generated[at..].to_string(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn cli_generate_rust_change_flags_make_the_static_change_values() {
    let documents = |json: &str| -> String {
        format!(
            "static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {{
            uri: \"file:///page.json\",
            json: r#\"{json}\"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        }},
    ],
    &[
        &[\"#\"],
    ],
)"
        )
    };
    let plain: String = documents(
        r#"{"additionalProperties":false,"properties":{"page":{"type":"integer"}},"type":"object"}"#,
    );
    let with_default: String = documents(
        r#"{"additionalProperties":false,"properties":{"page":{"default":1,"type":"integer"}},"type":"object"}"#,
    );
    let changing = |arguments: &str| -> String { format!("\n.changing({arguments});\n\n") };
    let expected: Vec<(bool, String, String)> = [
        format!("{plain};\n\n"),
        plain.clone() + &changing("Some(json_schema_rs::CoerceTypes::Scalars), None, false"),
        plain + &changing("None, Some(json_schema_rs::RemoveAdditional::Disallowed), false"),
        with_default + &changing(
            "Some(json_schema_rs::CoerceTypes::Arrays), Some(json_schema_rs::RemoveAdditional::Undeclared), true",
        ),
    ]
    .into_iter()
    .map(|text| (true, text, String::new()))
    .collect();
    let actual: Vec<(bool, String, String)> = [
        &[][..],
        &["--cgs-coerce-types", "scalars"],
        &["--cgs-remove-additional", "disallowed"],
        &[
            "--cgs-coerce-types",
            "arrays",
            "--cgs-remove-additional",
            "undeclared",
            "--cgs-apply-defaults",
        ],
    ]
    .into_iter()
    .map(cli_page_static)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_change_flags_without_self_validation_are_reported() {
    let expected: (bool, String, String) = (
        false,
        String::new(),
        "error[JSRS03045] change-without-validation: the settings cannot be applied: `coerce_types` changes a value before validating it, so it needs `self_validating`\nerror[JSRS03045] change-without-validation: the settings cannot be applied: `apply_defaults` changes a value before validating it, so it needs `self_validating`\nFor more information about JSRS03045, see https://jsonschemars.com/diagnostics/jsrs03045-change-without-validation\n"
            .to_string(),
    );
    let actual: (bool, String, String) = cli_page_static(&[
        "--cgs-self-validating",
        "false",
        "--cgs-coerce-types",
        "scalars",
        "--cgs-apply-defaults",
    ]);
    assert_eq!(expected, actual);
}

#[cfg(feature = "uuid")]
#[test]
fn cli_generate_rust_format_types_follow_dialect_types_asserted_uuid() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string","format":"uuid"}}}"#;
    let actual: (bool, String) = cli_generate_single(
        schema_json,
        &[
            "--cgs-format-types",
            "follow-dialect",
            "--jss-format-mode",
            "assertion",
        ],
    );
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_additional_properties_false() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub id: String,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_additional_properties_schema() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":{"type":"string"}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    pub id: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, String>,
}

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// Without `if`, `then` and `else` are ignored, so they add no field.
#[test]
fn cli_generate_rust_then_else_without_if_add_no_field() {
    let schema_json = r#"{"title":"B","type":"object","then":{"properties":{"x":{"type":"string"}}},"else":{"properties":{"x":{"type":"string"}}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use std::collections::BTreeMap;

pub type B = BTreeMap<String, serde_json::Value>;

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_then_only_property_accepts_any_value() {
    let schema_json = r#"{"type":"object","properties":{"kind":{"type":"string"}},"if":{"properties":{"kind":{"const":"a"}}},"then":{"properties":{"x":{"type":"string","minLength":3}}}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some", skip_serializing_if = "Option::is_none")]
    pub x: Option<serde_json::Value>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A key both `then` and `else` define is the `anyOf` of the two, which sits at no location in
/// the schema: the self-validating parent validates it, and the union gets no target of its own.
#[test]
fn cli_generate_rust_then_else_shared_property_with_validating_types() {
    let schema_json = r#"{"type":"object","properties":{"kind":{"type":"string"}},"if":{"properties":{"kind":{"const":"a"}}},"then":{"properties":{"v":{"type":"integer","minimum":1}}},"else":{"properties":{"v":{"type":"integer","maximum":0}}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path: PathBuf = temp_dir.path().join("schema.json");
    fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args(["generate", "rust", "-o"])
        .arg(out_dir.path())
        .arg(&schema_path)
        .output()
        .expect("run jsonschemars");
    let actual: (bool, String) = (
        output.status.success(),
        fs::read_to_string(out_dir.path().join("schema.rs")).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum VAnyOf {
    Integer0(i64),
    Integer1(i64),
}

json_schema_rs::deserialize_untagged!(VAnyOf { Integer0(i64 = with(json_schema_rs::integer::deserialize)), Integer1(i64 = with(json_schema_rs::integer::deserialize)) });

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v: Option<VAnyOf>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

json_schema_rs::self_validating_types!(TYPE_VALIDATORS {
    0 => Root,
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"else":{"properties":{"v":{"maximum":0,"type":"integer"}}},"if":{"properties":{"kind":{"const":"a"}}},"properties":{"kind":{"type":"string"}},"then":{"properties":{"v":{"minimum":1,"type":"integer"}}},"type":"object"}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#"],
    ],
);

"##
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A root array is a newtype that validates itself: no parent checks its `maxItems`.
#[test]
fn cli_generate_rust_root_array_with_validating_types_is_newtype() {
    let schema_json = r#"{"type":"array","maxItems":2,"items":{"type":"string"}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path: PathBuf = temp_dir.path().join("schema.json");
    fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args(["generate", "rust", "-o"])
        .arg(out_dir.path())
        .arg(&schema_path)
        .output()
        .expect("run jsonschemars");
    let actual: (bool, String) = (
        output.status.success(),
        fs::read_to_string(out_dir.path().join("schema.rs")).unwrap_or_default(),
    );
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;

json_schema_rs::self_validating_types!(TYPE_VALIDATORS {
    0 => Root,
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"items":{"type":"string"},"maxItems":2,"type":"array"}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#"],
    ],
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize, ToJsonSchema)]
#[serde(transparent)]
pub struct Root(pub Vec<String>);

"##
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_pattern_properties_untype_additional_properties_map() {
    let schema_json = r#"{"type":"object","patternProperties":{"^x-":{}},"additionalProperties":{"type":"string"}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use std::collections::BTreeMap;

pub type Root = BTreeMap<String, serde_json::Value>;

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_pattern_properties_lift_additional_properties_false() {
    let schema_json = r#"{"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{"^x-":{}},"additionalProperties":false}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_pattern_properties_type_unnamed_keys() {
    let schema_json = r#"{"type":"object","properties":{"name":{"type":"string"}},"patternProperties":{"^x-":{"type":"integer"}},"additionalProperties":false}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten, deserialize_with = "json_schema_rs::integer::deserialize")]
    pub additional: BTreeMap<String, i64>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_pattern_properties_and_additional_properties_type_unnamed_keys_as_any_of() {
    let schema_json = r#"{"type":"object","patternProperties":{"^x-":{"type":"integer"},"^y-":false},"additionalProperties":{"type":"string"}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToJsonSchema)]
#[serde(untagged)]
pub enum RootValueAnyOf {
    Integer(i64),
    String(String),
}

json_schema_rs::deserialize_untagged!(RootValueAnyOf { Integer(i64 = with(json_schema_rs::integer::deserialize)), String(String) });

pub type Root = BTreeMap<String, RootValueAnyOf>;

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_prefix_items_untype_items() {
    let schema_json =
        r#"{"type":"array","prefixItems":[{"type":"integer"}],"items":{"type":"string"}}"#;
    let actual: (bool, String) = cli_generate_single(schema_json, &[]);
    let expected: (bool, String) = (
        true,
        r"//! Generated by json-schema-rs. Do not edit manually.

pub type Root = Vec<serde_json::Value>;

"
        .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_deprecated_property_emits_deprecated_attr() {
    let schema_json =
        r#"{"type":"object","properties":{"legacy":{"type":"string","deprecated":true}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "exit success: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual_path = out_dir.path().join("schema.rs");
    let actual: String = std::fs::read_to_string(&actual_path).expect("read output");
    let expected = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Root {
    #[deprecated]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#;
    assert_eq!(expected, actual);
}

// --- CLI: dialect settings (`--jss-forced-spec-version`, `--jss-default-spec-version`, `--jss-format-mode`, `--jss-unknown-schema-uri`) ---

/// Runs `jsonschemars validate` on `schema_json` with `payload_json` on stdin and `extra_args`;
/// returns the schema file's path, its exit code, and its stderr.
fn run_cli_validate(
    schema_json: &str,
    payload_json: &str,
    extra_args: &[&str],
) -> (String, (i32, String)) {
    let mut schema_file = tempfile::NamedTempFile::new().expect("temp schema");
    std::io::Write::write_all(&mut schema_file, schema_json.as_bytes()).expect("write schema");
    schema_file.flush().expect("flush schema");
    let schema_path: String = schema_file.path().to_str().unwrap().to_string();
    let mut args: Vec<&str> = vec!["validate", "-s", schema_path.as_str()];
    args.extend_from_slice(extra_args);
    let output = output_with_stdin(Command::new(jsonschemars_bin()).args(&args), payload_json);
    let stderr: String = String::from_utf8(output.stderr).expect("utf8 stderr");
    (
        schema_path,
        (output.status.code().expect("exit code"), stderr),
    )
}

#[test]
fn cli_validate_unknown_schema_uri_warns_and_falls_back() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"https://example.com/custom-meta","type":"string"}"#,
        r#""ok""#,
        &[],
    );
    let expected: (i32, String) = (
        0,
        format!(
            "warning[JSRS01006] unknown-schema-uri-fallback: {path}: unknown $schema \"https://example.com/custom-meta\"; using JSON Schema Draft 2020-12 rules\nFor more information about JSRS01006, see https://jsonschemars.com/diagnostics/jsrs01006-unknown-schema-uri-fallback\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_unknown_schema_uri_rejected_with_flag() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"https://example.com/custom-meta","type":"string"}"#,
        r#""ok""#,
        &["--jss-unknown-schema-uri", "reject"],
    );
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01005] unknown-schema-uri: {path}: unknown $schema \"https://example.com/custom-meta\"\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01005, see https://jsonschemars.com/diagnostics/jsrs01005-unknown-schema-uri\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_metaschema_check_rejects_a_nonconforming_schema() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"object","required":["a","a"]}"#,
        "{}",
        &["--jss-metaschema-check", "validate"],
    );
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01008] metaschema-violation: {path}: does not conform to its metaschema: /required: array has duplicate items (value: \"a\")\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01008, see https://jsonschemars.com/diagnostics/jsrs01008-metaschema-violation\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_metaschema_check_accepts_a_conforming_schema() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"object","required":["a"]}"#,
        r#"{"a":1}"#,
        &["--jss-metaschema-check", "validate"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_skips_the_metaschema_check_by_default() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"object","required":["a","a"]}"#,
        r#"{"a":1}"#,
        &[],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

// --- CLI: untrusted-schema limits (`--regex-engine`, `--regex-size-limit`, `--max-depth`) ---

#[test]
fn cli_validate_ecma_engine_runs_backreference_by_default() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(r#"{"pattern":"^(a)\\1$"}"#, r#""aa""#, &[]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn cli_validate_linear_engine_refuses_backreference() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"^(a)\\1$"}"#,
        r#""aa""#,
        &["--regex-engine", "linear"],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS04034] invalid-pattern: schema: /pattern: invalid regular expression \"^(a)\\1$\": backreferences are not supported by the linear engine\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS04034, see https://jsonschemars.com/diagnostics/jsrs04034-invalid-pattern\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn cli_validate_linear_engine_rejects_mismatch() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"^(a+)+$"}"#,
        r#""aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab""#,
        &["--regex-engine", "linear"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04017] pattern: root: string \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab\" does not match pattern \"^(a+)+$\"\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04017, see https://jsonschemars.com/diagnostics/jsrs04017-pattern\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn cli_validate_regex_size_limit_refuses_large_pattern() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"a{1000}"}"#,
        r#""a""#,
        &["--regex-engine", "linear", "--regex-size-limit", "100"],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS04034] invalid-pattern: schema: /pattern: invalid regular expression \"a{1000}\": the compiled pattern exceeds the size limit of 100 bytes\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS04034, see https://jsonschemars.com/diagnostics/jsrs04034-invalid-pattern\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn cli_validate_linear_engine_caps_pattern_size_by_default() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"(?:a{1000}){600}"}"#,
        r#""a""#,
        &["--regex-engine", "linear"],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS04034] invalid-pattern: schema: /pattern: invalid regular expression \"(?:a{1000}){600}\": the compiled pattern exceeds the size limit of 10485760 bytes\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS04034, see https://jsonschemars.com/diagnostics/jsrs04034-invalid-pattern\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn cli_validate_regex_size_limit_raises_default_cap() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"(?:a{1000}){600}"}"#,
        r#""a""#,
        &["--regex-engine", "linear", "--regex-size-limit", "40000000"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04017] pattern: root: string \"a\" does not match pattern \"(?:a{1000}){600}\"\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04017, see https://jsonschemars.com/diagnostics/jsrs04017-pattern\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "linear-regex"))]
#[test]
fn cli_validate_linear_engine_needs_linear_regex_feature() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"^a$"}"#,
        r#""a""#,
        &["--regex-engine", "linear"],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS08002] invalid-option-value: --regex-engine linear and --regex-size-limit need jsonschemars built with the `linear-regex` feature\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_max_depth_rejects_deep_instance() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"items":{"$ref":"#"}}"##,
        "[[[]]]",
        &["--max-depth", "4"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04032] instance-depth-limit: /0/0: evaluation nested deeper than 4 levels\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04032, see https://jsonschemars.com/diagnostics/jsrs04032-instance-depth-limit\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_max_depth_accepts_shallow_instance() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(r##"{"items":{"$ref":"#"}}"##, "[[]]", &["--max-depth", "4"]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_max_errors_reports_first_errors() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"items":{"type":"string"}}"#,
        "[1, 2, 3]",
        &["--max-errors", "2"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /0: expected string, got number\nerror[JSRS04001] type: /1: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_max_errors_rejects_zero() {
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"items":{"type":"string"}}"#,
        "[1]",
        &["--max-errors", "0"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_error_limit_ends_the_list() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"items":{"type":"string"}}"#,
        "[1, 2, 3]",
        &["--error-limit", "1"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /0: expected string, got number\nerror[JSRS04046] error-limit: root: the error list is incomplete: more than 1 error(s) found\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS04046, see https://jsonschemars.com/diagnostics/jsrs04046-error-limit\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_error_limit_zero_reports_every_error() {
    let (_path, (_code, stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"items":{"type":"string"}}"#,
        "[1, 2, 3]",
        &["--error-limit", "0"],
    );
    let expected: bool = true;
    let actual: bool = stderr.contains("/2: expected string, got number")
        && stderr.contains("validation failed with 3 error(s)");
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_error_limit_applies_to_output() {
    let (_code, stdout, _stderr): (i32, String, String) = run_cli_validate_streams(
        r#"{"items":{"type":"string"}}"#,
        "[1, 2, 3]",
        &["--error-limit", "1", "--output", "basic"],
    );
    let output: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
    let expected: serde_json::Value = serde_json::json!([
        "expected string, got number",
        "the error list is incomplete: more than 1 error(s) found"
    ]);
    let actual: serde_json::Value = output["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .map(|unit| unit["error"].clone())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_masked_leaves_out_payload_values() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"properties":{"age":{"maximum":10},"name":{"pattern":"^a"}}}"#,
        r#"{"age": 15, "name": "secret"}"#,
        &["--masked"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04011] maximum: /age: value is above maximum 10\nerror[JSRS04017] pattern: /name: string does not match pattern \"^a\"\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS04017, see https://jsonschemars.com/diagnostics/jsrs04017-pattern\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_reports_each_enum_miss_with_the_whole_list() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(r#"{"items":{"enum":["a",1]}}"#, r#"[2, "b"]"#, &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04008] enum: /0: value 2 not in enum (allowed: \"a\", 1)\nerror[JSRS04008] enum: /1: value \"b\" not in enum (allowed: \"a\", 1)\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04008, see https://jsonschemars.com/diagnostics/jsrs04008-enum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_masked_reports_each_enum_miss_without_the_value() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"items":{"enum":["a",1]}}"#,
        r#"[2, "b"]"#,
        &["--masked"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04008] enum: /0: value not in enum (allowed: \"a\", 1)\nerror[JSRS04008] enum: /1: value not in enum (allowed: \"a\", 1)\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04008, see https://jsonschemars.com/diagnostics/jsrs04008-enum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_masked_conflicts_with_output() {
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"maximum":10}"#,
        "15",
        &["--masked", "--output", "basic"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

/// A tagged union: a `cat` needs `lives` of at most 9, a `dog` a boolean `barks`.
const PETS: &str = r#"{"oneOf":[{"properties":{"kind":{"const":"cat"},"lives":{"maximum":9}},"required":["lives"]},{"properties":{"kind":{"const":"dog"},"barks":{"type":"boolean"}},"required":["barks"]}]}"#;

#[test]
fn cli_validate_reports_every_error_without_best_match() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"required":["id"],"properties":{"pet":{"$ref":"#/$defs/pet"}},"$defs":{"pet":{"oneOf":[{"type":"string"},{"type":"object","required":["name"]}]}}}"##,
        r#"{"pet":{}}"#,
        &[],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: missing required property \"id\"\nerror[JSRS04031] one-of: /pet: instance does not match any of the 2 subschema(s)\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS04031, see https://jsonschemars.com/diagnostics/jsrs04031-one-of\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_reports_one_error() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"required":["id"],"properties":{"pet":{"$ref":"#/$defs/pet"}},"$defs":{"pet":{"oneOf":[{"type":"string"},{"type":"object","required":["name"]}]}}}"##,
        r#"{"pet":{}}"#,
        &["--best-match"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: missing required property \"id\"\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_enters_the_branch_of_the_tag() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(PETS, r#"{"kind":"cat","lives":10}"#, &["--best-match"]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04011] maximum: /lives: value 10 is above maximum 9\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_masked_leaves_out_payload_values() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETS,
        r#"{"kind":"cat","lives":10}"#,
        &["--best-match", "--masked"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04011] maximum: /lives: value is above maximum 9\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_accepts_conforming_payload() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(PETS, r#"{"kind":"dog","barks":true}"#, &["--best-match"]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_conflicts_with_output() {
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"maximum":10}"#,
        "15",
        &["--best-match", "--output", "basic"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_conflicts_with_max_errors() {
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"maximum":10}"#,
        "15",
        &["--best-match", "--max-errors", "1"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

/// A `--messages` file holding `contents`, ending in `suffix` (`.json`, `.yaml`).
fn messages_file(contents: &str, suffix: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::Builder::new()
        .suffix(suffix)
        .tempfile()
        .expect("temp messages");
    std::io::Write::write_all(&mut file, contents.as_bytes()).expect("write messages");
    file.flush().expect("flush messages");
    file
}

/// A schema with a `maximum` and a `required` property, failed by `{"age":15}` twice.
const AGE: &str = r#"{"properties":{"age":{"maximum":10}},"required":["name"]}"#;

#[test]
fn cli_validate_messages_replace_their_kinds_messages() {
    let messages = messages_file(
        r#"{"AboveMaximum":"Wert {actual} ist größer als das Maximum {maximum}"}"#,
        ".json",
    );
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        AGE,
        r#"{"age":15}"#,
        &["--messages", messages.path().to_str().unwrap()],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: missing required property \"name\"\nerror[JSRS04011] maximum: /age: Wert 15 ist größer als das Maximum 10\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_read_yaml() {
    let messages = messages_file(
        "AboveMaximum: \"höchstens {maximum}\"\nMissingRequired: \"{property} fehlt\"\n",
        ".yaml",
    );
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        AGE,
        r#"{"age":15}"#,
        &["--messages", messages.path().to_str().unwrap()],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: name fehlt\nerror[JSRS04011] maximum: /age: höchstens 10\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_with_messages() {
    let messages = messages_file(r#"{"AboveMaximum":"höchstens {maximum}"}"#, ".json");
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETS,
        r#"{"kind":"cat","lives":10}"#,
        &[
            "--best-match",
            "--messages",
            messages.path().to_str().unwrap(),
        ],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04011] maximum: /lives: höchstens 9\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04011, see https://jsonschemars.com/diagnostics/jsrs04011-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_refuses_bad_templates() {
    let messages = messages_file(r#"{"AboveMaximum":"{max}","maximum":"x"}"#, ".json");
    let path: &str = messages.path().to_str().unwrap();
    let (_schema, actual): (String, (i32, String)) =
        run_cli_validate(AGE, r#"{"age":15}"#, &["--messages", path]);
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS04037] invalid-error-messages: {path}: the template for AboveMaximum has an unknown placeholder {{max}} (it has {{maximum}}, {{actual}})\nerror[JSRS04037] invalid-error-messages: {path}: unknown error kind \"maximum\" (did you mean AboveMaximum?)\nerror[JSRS04037] invalid-error-messages: --messages failed with 2 error(s)\nFor more information about JSRS04037, see https://jsonschemars.com/diagnostics/jsrs04037-invalid-error-messages\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_refuses_invalid_json() {
    let messages = messages_file("{", ".json");
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        AGE,
        r#"{"age":15}"#,
        &["--messages", messages.path().to_str().unwrap()],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_file_with_a_key_given_twice_is_an_error() {
    let messages = messages_file(
        "{\"AboveMaximum\":\"a\",\n\"AboveMaximum\" :\"b\"}",
        ".json",
    );
    let path: &str = messages.path().to_str().unwrap();
    let (_schema, actual): (String, (i32, String)) =
        run_cli_validate(AGE, r#"{"age":15}"#, &["--messages", path]);
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01001] invalid-json: {path}: invalid JSON messages: duplicate field `AboveMaximum` at line 2 column 14\nerror[JSRS04037] invalid-error-messages: --messages failed with 1 error(s)\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\nFor more information about JSRS04037, see https://jsonschemars.com/diagnostics/jsrs04037-invalid-error-messages\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_refuses_missing_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path: String = dir
        .path()
        .join("missing.json")
        .to_str()
        .unwrap()
        .to_string();
    let (_schema, (code, _stderr)): (String, (i32, String)) =
        run_cli_validate(AGE, r#"{"age":15}"#, &["--messages", &path]);
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_conflicts_with_masked() {
    let messages = messages_file(r#"{"AboveMaximum":"zu groß"}"#, ".json");
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        AGE,
        r#"{"age":15}"#,
        &["--messages", messages.path().to_str().unwrap(), "--masked"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_messages_conflicts_with_output() {
    let messages = messages_file(r#"{"AboveMaximum":"zu groß"}"#, ".json");
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        AGE,
        r#"{"age":15}"#,
        &[
            "--messages",
            messages.path().to_str().unwrap(),
            "--output",
            "basic",
        ],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_max_errors_conflicts_with_output() {
    let (_path, (code, _stderr)): (String, (i32, String)) = run_cli_validate(
        r#"{"maximum":10}"#,
        "15",
        &["--max-errors", "1", "--output", "basic"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_prints_payload_with_defaults() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"port":{"type":"integer","default":8080},"host":{"type":"string"}}}"#,
        r#"{"host": "a"}"#,
        &["--apply-defaults"],
    );
    let expected: (i32, String, String) = (
        0,
        "{\n  \"host\": \"a\",\n  \"port\": 8080\n}\n".to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_inserts_a_null_default() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"z":{"type":["string","null"],"default":null,"title":"t"}}}"#,
        "{}",
        &["--apply-defaults"],
    );
    let expected: (i32, String, String) = (0, "{\n  \"z\": null\n}\n".to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_reports_errors_without_payload() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"port":{"type":"string","default":8080}}}"#,
        "{}",
        &["--apply-defaults"],
    );
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: /port: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_apply_defaults_prints_nothing() {
    let actual: (i32, String, String) =
        run_cli_validate_streams(r#"{"properties":{"port":{"default":8080}}}"#, "{}", &[]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_conflicts_with_output() {
    let (code, _stdout, _stderr): (i32, String, String) = run_cli_validate_streams(
        r#"{"maximum":10}"#,
        "5",
        &["--apply-defaults", "--output", "basic"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_coerce_types_prints_coerced_payload() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"page":{"type":"integer"},"debug":{"type":"boolean"}}}"#,
        r#"{"page": "2", "debug": "false"}"#,
        &["--coerce-types", "scalars"],
    );
    let expected: (i32, String, String) = (
        0,
        "{\n  \"debug\": false,\n  \"page\": 2\n}\n".to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_coerce_types_arrays_wraps_scalar() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"tags":{"type":"array","items":{"type":"string"}}}}"#,
        r#"{"tags": "a"}"#,
        &["--coerce-types", "arrays"],
    );
    let expected: (i32, String, String) = (
        0,
        "{\n  \"tags\": [\n    \"a\"\n  ]\n}\n".to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_coerce_types_reports_errors_of_coerced_payload() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"type":"integer","minimum":10}"#,
        r#""5""#,
        &["--coerce-types", "scalars"],
    );
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04010] minimum: root: value 5 is below minimum 10\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04010, see https://jsonschemars.com/diagnostics/jsrs04010-minimum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_remove_additional_disallowed_prints_payload() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"a":{}},"additionalProperties":false}"#,
        r#"{"a": 1, "b": 2}"#,
        &["--remove-additional", "disallowed"],
    );
    let expected: (i32, String, String) = (0, "{\n  \"a\": 1\n}\n".to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_remove_additional_undeclared_prints_payload() {
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"properties":{"a":{}}}"#,
        r#"{"a": 1, "b": 2}"#,
        &["--remove-additional", "undeclared"],
    );
    let expected: (i32, String, String) = (0, "{\n  \"a\": 1\n}\n".to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_remove_additional_rejects_unknown_mode() {
    let (code, _stdout, _stderr): (i32, String, String) =
        run_cli_validate_streams("{}", "{}", &["--remove-additional", "all"]);
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_coerce_types_conflicts_with_output() {
    let (code, _stdout, _stderr): (i32, String, String) = run_cli_validate_streams(
        r#"{"maximum":10}"#,
        "5",
        &["--coerce-types", "scalars", "--output", "basic"],
    );
    let expected: i32 = 2;
    let actual: i32 = code;
    assert_eq!(expected, actual);
}

/// A payload larger than any OS pipe buffer, on an argument error the CLI reports before reading
/// stdin: writing it to a pipe always fails with `BrokenPipe` once the child exits. The run must
/// still report the conflict.
#[test]
fn cli_validate_argument_error_leaves_a_large_payload_unread() {
    let payload: String = format!("[{}0]", "0,".repeat(1 << 20));
    let actual: (i32, String, String) = run_cli_validate_streams(
        r#"{"maximum":10}"#,
        payload.as_str(),
        &["--apply-defaults", "--output", "basic"],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08001] usage: the argument '--apply-defaults' cannot be used with '--output <FORMAT>'\n\nUsage: jsonschemars validate --schema <FILE> --apply-defaults\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_metaschema_check_rejects_a_nonconforming_schema() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(
        &schema_path,
        r#"{"type":"object","properties":{"a":{"minLength":-1}}}"#,
    )
    .expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--jss-metaschema-check",
            "validate",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let expected: (Option<i32>, String) = (
        Some(1),
        format!(
            "error[JSRS01008] metaschema-violation: {}: does not conform to its metaschema: /properties/a/minLength: value -1 is below minimum 0\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s); no output written\nFor more information about JSRS01008, see https://jsonschemars.com/diagnostics/jsrs01008-metaschema-violation\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n",
            schema_path
                .canonicalize()
                .expect("canonical path")
                .display()
        ),
    );
    let actual: (Option<i32>, String) = (
        output.status.code(),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_reads_a_draft2_schema_by_its_own_rules() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"http://json-schema.org/draft-02/hyper-schema#","minimum":1,"minimumCanEqual":false}"#,
        "1",
        &[],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04012] exclusive-minimum: root: value 1 is not above exclusiveMinimum 1\n\
error[JSRS08008] payloads-invalid: validation failed with 1 error(s)\n\
For more information about JSRS04012, see https://jsonschemars.com/diagnostics/jsrs04012-exclusive-minimum\n\
For more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual, "{path}");
}

#[test]
fn cli_generate_unknown_schema_uri_warns() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(
        &schema_path,
        r#"{"$schema":"https://example.com/custom-meta","type":"object","properties":{"a":{"type":"string"}}}"#,
    )
    .expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let expected: (bool, String) = (
        true,
        format!(
            "warning[JSRS01006] unknown-schema-uri-fallback: {}: unknown $schema \"https://example.com/custom-meta\"; using JSON Schema Draft 2020-12 rules\nFor more information about JSRS01006, see https://jsonschemars.com/diagnostics/jsrs01006-unknown-schema-uri-fallback\n",
            schema_path
                .canonicalize()
                .expect("canonical path")
                .display()
        ),
    );
    let actual: (bool, String) = (
        output.status.success(),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "uuid")]
#[test]
fn cli_validate_uuid_format_is_annotation_by_default_in_2020_12() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"string","format":"uuid"}"#,
        r#""not-a-uuid""#,
        &[],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_format_mode_assertion_flag_checks_uuid() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"string","format":"uuid"}"#,
        r#""not-a-uuid""#,
        &["--jss-format-mode", "assertion"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS07001] format: root: string \"not-a-uuid\" is not a valid uuid\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS07001, see https://jsonschemars.com/diagnostics/jsrs07001-format\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_content_is_annotation_by_default_in_2020_12() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"string","contentEncoding":"base64"}"#,
        r#""%%%%""#,
        &[],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_content_mode_assertion_flag_checks_base64() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"string","contentEncoding":"base64"}"#,
        r#""%%%%""#,
        &["--jss-content-mode", "assertion"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04019] content-encoding: root: string \"%%%%\" is not valid base64\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04019, see https://jsonschemars.com/diagnostics/jsrs04019-content-encoding\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_content_mode_annotation_flag_ignores_draft7_content() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"string","contentMediaType":"application/json"}"#,
        r#""{:}""#,
        &["--jss-content-mode", "annotation"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

/// A draft-07 `$schema` without its empty fragment is draft 7, so `$ref`'s siblings are
/// ignored, and it is not rejected as unknown.
#[test]
fn cli_validate_reads_a_draft7_schema_uri_without_its_empty_fragment() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"$schema":"http://json-schema.org/draft-07/schema","definitions":{"int":{"type":"integer"}},"$ref":"#/definitions/int","minimum":10}"##,
        "5",
        &["--jss-unknown-schema-uri", "reject"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_unknown_format_is_ignored_by_default() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"format":"colour"}"#,
        r#""red""#,
        &["--jss-format-mode", "assertion"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_unknown_formats_reject_flag_fails_on_unknown_format() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"format":"colour"}"#,
        r#""red""#,
        &[
            "--jss-format-mode",
            "assertion",
            "--jss-unknown-formats",
            "reject",
        ],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS07002] unknown-format: schema: root: unknown format \"colour\"\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS07002, see https://jsonschemars.com/diagnostics/jsrs07002-unknown-format\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_forced_spec_version_flag_overrides_schema_keyword() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"string","format":"ipv4"}"#,
        r#""not-valid""#,
        &["--jss-forced-spec-version", "draft-07"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS07001] format: root: string \"not-valid\" is not a valid ipv4\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS07001, see https://jsonschemars.com/diagnostics/jsrs07001-format\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_default_spec_version_flag_applies_without_schema_keyword() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"integer"}"#,
        "1.0",
        &["--jss-default-spec-version", "draft-04"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: root: expected integer, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_default_spec_version_flag_yields_to_schema_keyword() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"integer"}"#,
        "1.0",
        &["--jss-default-spec-version", "draft-04"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_integer_semantics_flag_overrides_draft() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"integer"}"#,
        "1.0",
        &["--jss-integer-semantics", "lexical"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: root: expected integer, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_exclusive_bounds_flag_reads_boolean_modifier() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"maximum":3,"exclusiveMaximum":true}"#,
        "3",
        &["--jss-exclusive-bounds", "boolean-modifier"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04013] exclusive-maximum: root: value 3 is not below exclusiveMaximum 3\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04013, see https://jsonschemars.com/diagnostics/jsrs04013-exclusive-maximum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_siblings_flag_ignores_id_next_to_ref() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$id":"http://example.com/root.json","$defs":{"int":{"$id":"http://example.com/int.json","type":"integer"},"str":{"$id":"http://example.com/nested/int.json","type":"string"}},"properties":{"x":{"$id":"http://example.com/nested/","$ref":"int.json"}}}"#,
        r#"{"x":"a"}"#,
        &["--jss-ref-siblings", "ignored"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /x: expected integer, got string\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_siblings_flag_evaluates_id_next_to_ref() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"http://example.com/root.json","definitions":{"int":{"$id":"http://example.com/int.json","type":"integer"},"str":{"$id":"http://example.com/nested/int.json","type":"string"}},"properties":{"x":{"$id":"http://example.com/nested/","$ref":"int.json"}}}"#,
        r#"{"x":1}"#,
        &["--jss-ref-siblings", "evaluated"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /x: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_true_schema_accepts_payload() {
    let (_, actual): (String, (i32, String)) = run_cli_validate("true", r#"{"a":[1]}"#, &[]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_false_schema_rejects_payload() {
    let (_, actual): (String, (i32, String)) = run_cli_validate("false", "1", &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04002] false-schema: root: no value is allowed here (schema is false)\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04002, see https://jsonschemars.com/diagnostics/jsrs04002-false-schema\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_boolean_roots() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let anything_path: PathBuf = temp_dir.path().join("anything.json");
    let nothing_path: PathBuf = temp_dir.path().join("nothing.json");
    std::fs::write(&anything_path, "true").expect("write schema");
    std::fs::write(&nothing_path, "false").expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
            anything_path.to_str().unwrap(),
            nothing_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let expected: (bool, String, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.

pub type Root = serde_json::Value;

"
        .to_string(),
        "//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum Root {
}

"
        .to_string(),
    );
    let actual: (bool, String, String) = (
        output.status.success(),
        std::fs::read_to_string(out_dir.path().join("anything.rs")).unwrap_or_default(),
        std::fs::read_to_string(out_dir.path().join("nothing.rs")).unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_strict_lists_every_unknown_key() {
    let schema_json = r#"{"type":"object","bogus":1,"properties":{"a":{"type":"string","zzz":2}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, schema_json).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "--jss-disallow-unknown-fields",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    // The CLI names the file by its canonical path (macOS temp dirs sit behind a symlink).
    let path: String = std::fs::canonicalize(&schema_path)
        .expect("canonical schema path")
        .display()
        .to_string();
    let expected: String = format!(
        "error[JSRS01002] disallowed-unknown-keyword: {path}: unknown keyword \"bogus\" at root\nerror[JSRS01002] disallowed-unknown-keyword: {path}: unknown keyword \"zzz\" at /properties/a\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s); no output written\nFor more information about JSRS01002, see https://jsonschemars.com/diagnostics/jsrs01002-disallowed-unknown-keyword\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
    );
    let actual: String = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lists_every_registry_problem_as_schema_error() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"properties":{"a":{"$ref":"#/$defs/missing"},"b":{"$ref":"#/$defs/gone"}}}"##,
        "{}",
        &[],
    );
    // The schema is read from its file: URI, which is the base of its references. The temporary
    // file has been deleted, so canonicalize its directory.
    let schema_path: &Path = Path::new(&path);
    let file: String = schema_path
        .parent()
        .expect("temp dir")
        .canonicalize()
        .expect("canonical temp dir")
        .join(schema_path.file_name().expect("file name"))
        .display()
        .to_string();
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS06013] unresolvable-ref: schema: $ref \"#/$defs/missing\" at /properties/a (\"file://{file}#/$defs/missing\") does not resolve: no such location\nerror[JSRS06013] unresolvable-ref: schema: $ref \"#/$defs/gone\" at /properties/b (\"file://{file}#/$defs/gone\") does not resolve: no such location\nerror[JSRS08007] schema-unusable: the schema cannot be used: 2 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lists_every_compile_problem_as_schema_error() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"pattern":"(","properties":{"a":{"pattern":"["}}}"#,
        "{}",
        &[],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS04034] invalid-pattern: schema: /pattern: invalid regular expression \"(\": Unbalanced parenthesis\nerror[JSRS04034] invalid-pattern: schema: /properties/a/pattern: invalid regular expression \"[\": Unbalanced bracket\nerror[JSRS08007] schema-unusable: the schema cannot be used: 2 problem(s)\nFor more information about JSRS04034, see https://jsonschemars.com/diagnostics/jsrs04034-invalid-pattern\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

// --- CLI: cross-file `$ref` (sibling files, file root, remote retrieval) ---

/// A schema that refers to a sibling file's root.
const ORDER_REFS_CUSTOMER: &str = r#"{"title":"Order","type":"object","properties":{"customer":{"$ref":"customer.json"}},"required":["customer"]}"#;
/// The sibling file `customer.json`.
const CUSTOMER: &str = r#"{"title":"Customer","type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#;

/// Creates a fresh directory holding `files` (name, JSON); returns it and its canonical path
/// (the path the CLI reports, e.g. `/private/var/...` on macOS).
fn cross_file_dir(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, json) in files {
        let path: PathBuf = dir.path().join(name);
        fs::create_dir_all(path.parent().expect("a file has a parent")).expect("create parent dir");
        fs::write(path, json).expect("write schema file");
    }
    let canonical: PathBuf = dir.path().canonicalize().expect("canonical temp dir");
    (dir, canonical)
}

/// Runs `jsonschemars generate rust -o <out> <extra_args> <inputs>` from `cwd`; returns whether it
/// exited successfully, every output file (relative path → contents) and its stderr.
fn cli_generate_from(
    cwd: &Path,
    inputs: &[&str],
    extra_args: &[&str],
) -> (bool, BTreeMap<String, String>, String) {
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "false",
            "--cgs-constrained-newtypes",
            "false",
            "-o",
            out_dir.path().to_str().unwrap(),
        ])
        .args(extra_args)
        .args(inputs)
        .output()
        .expect("run jsonschemars");
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for entry in fs::read_dir(out_dir.path()).expect("read out dir") {
        let path: PathBuf = entry.expect("dir entry").path();
        let name: String = path.file_name().unwrap().to_string_lossy().to_string();
        files.insert(name, fs::read_to_string(&path).expect("read output file"));
    }
    (
        output.status.success(),
        files,
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

#[test]
fn cli_generate_rust_sibling_file_ref_with_both_inputs_shares_the_type() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json", "customer.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "customer.rs".to_string(),
                r"//! Generated by json-schema-rs. Do not edit manually.

pub use super::shared::Customer;

"
                .to_string(),
            ),
            (
                "mod.rs".to_string(),
                "pub mod customer;\npub mod order;\npub mod shared;\n".to_string(),
            ),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

pub use super::shared::Customer;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    pub customer: Customer,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            (
                "shared.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Customer")]
pub struct Customer {
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_sibling_file_fragment_ref_resolves_into_defs() {
    let order = r#"{"title":"Order","type":"object","properties":{"item":{"$ref":"catalog.json#/$defs/Thing"}},"required":["item"]}"#;
    let catalog = r##"{"$defs":{"Thing":{"type":"object","properties":{"sku":{"type":"string"}},"required":["sku"]}},"title":"Catalog","type":"object","properties":{"things":{"type":"array","items":{"$ref":"#/$defs/Thing"}}}}"##;
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", order), ("catalog.json", catalog)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json", "catalog.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "catalog.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

pub use super::shared::Thing;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Catalog")]
pub struct Catalog {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub things: Option<Vec<Thing>>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            (
                "mod.rs".to_string(),
                "pub mod catalog;\npub mod order;\npub mod shared;\n".to_string(),
            ),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

pub use super::shared::Thing;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    pub item: Thing,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            (
                "shared.rs".to_string(),
                r"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Thing {
    pub sku: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_files_referring_to_each_other_box_the_back_edge() {
    let tree = r#"{"title":"Tree","type":"object","properties":{"name":{"type":"string"},"parent":{"$ref":"parent.json"}},"required":["name"]}"#;
    let parent = r#"{"title":"Parent","type":"object","properties":{"label":{"type":"string"},"tree":{"$ref":"tree.json"}},"required":["label"]}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("tree.json", tree), ("parent.json", parent)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["tree.json", "parent.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "mod.rs".to_string(),
                "pub mod parent;\npub mod shared;\npub mod tree;\n".to_string(),
            ),
            (
                "parent.rs".to_string(),
                r"//! Generated by json-schema-rs. Do not edit manually.

pub use super::shared::Parent;

"
                .to_string(),
            ),
            (
                "shared.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Tree")]
pub struct Tree {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<Parent>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Parent")]
pub struct Parent {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<Box<Tree>>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            (
                "tree.rs".to_string(),
                r"//! Generated by json-schema-rs. Do not edit manually.

pub use super::shared::Tree;

"
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_sibling_file_not_an_input_is_read_from_the_file_root() {
    // Only `order.json` is an input; `customer.json` beside it is inside the default file root
    // (the current directory), so it is read and its type generated into `order.rs`.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            ("mod.rs".to_string(), "pub mod order;\n".to_string()),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Customer")]
pub struct Customer {
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    pub customer: Customer,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_sibling_file_outside_the_file_root_errors_naming_the_uri() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let root: PathBuf = path.join("elsewhere");
    fs::create_dir(&root).expect("create file root");
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["order.json"],
        &["--file-root", root.to_str().unwrap()],
    );
    let dir: String = path.display().to_string();
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        format!(
            "error[JSRS06013] unresolvable-ref: schema at index 0: $ref \"customer.json\" at /properties/customer (\"file://{dir}/customer.json\") does not resolve: could not retrieve \"file://{dir}/customer.json\": {dir}/customer.json is outside the file root {dir}/elsewhere (set it with --file-root)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
#[cfg(not(windows))]
fn cli_generate_rust_missing_ref_file_errors_naming_the_uri() {
    let order = r#"{"type":"object","properties":{"customer":{"$ref":"missing.json"}}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", order)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json"], &[]);
    let dir: String = path.display().to_string();
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        format!(
            "error[JSRS06013] unresolvable-ref: schema at index 0: $ref \"missing.json\" at /properties/customer (\"file://{dir}/missing.json\") does not resolve: could not retrieve \"file://{dir}/missing.json\": {dir}/missing.json cannot be read: No such file or directory (os error 2)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_remote_ref_without_allow_remote_refs_errors_naming_the_uri() {
    let order = r#"{"type":"object","properties":{"customer":{"$ref":"https://example.com/customer.json"}}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", order)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS06013] unresolvable-ref: schema at index 0: $ref \"https://example.com/customer.json\" at /properties/customer (\"https://example.com/customer.json\") does not resolve: could not retrieve \"https://example.com/customer.json\": remote retrieval is off (enable it with --allow-remote-refs)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "http"))]
#[test]
fn cli_generate_rust_allow_remote_refs_without_http_feature_errors() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("customer.json", CUSTOMER)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["customer.json"], &["--allow-remote-refs"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS08002] invalid-option-value: --allow-remote-refs needs jsonschemars built with the `http` feature\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// Serves `body` as `application/json` to every request on a loopback port (no outside
/// network); returns the server's base URL. The thread ends with the test process.
#[cfg(feature = "http")]
fn serve_json_on_loopback(body: &'static str) -> String {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address: std::net::SocketAddr = listener.local_addr().expect("local address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream: std::net::TcpStream = stream.expect("accept");
            let mut request: [u8; 8192] = [0; 8192];
            let _ = stream.read(&mut request).expect("read request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write response");
        }
    });
    format!("http://{address}")
}

#[cfg(feature = "http")]
#[test]
fn cli_generate_rust_allow_remote_refs_retrieves_http_document() {
    let base: String = serve_json_on_loopback(CUSTOMER);
    let order: String = format!(
        r#"{{"title":"Order","type":"object","properties":{{"customer":{{"$ref":"{base}/customer.json"}}}},"required":["customer"]}}"#
    );
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", &order)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json"], &["--allow-remote-refs"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            ("mod.rs".to_string(), "pub mod order;\n".to_string()),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Customer")]
pub struct Customer {
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    pub customer: Customer,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

// --- CLI validate: documents a `$ref` names (sibling files, resources, file root) ---

/// Runs `jsonschemars validate -s <schema> <extra_args>` from `cwd` with `payload` on stdin;
/// returns its exit code and stderr.
fn cli_validate_from(
    cwd: &Path,
    schema: &str,
    payload: &str,
    extra_args: &[&str],
) -> (i32, String) {
    let output = output_with_stdin(
        Command::new(jsonschemars_bin())
            .current_dir(cwd)
            .args(["validate", "-s", schema])
            .args(extra_args),
        payload,
    );
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

/// A schema whose root `$id` is a URL; resources reach it by that `$id`.
const CUSTOMER_WITH_ID: &str = r#"{"$id":"https://example.com/schemas/customer.json","type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#;
/// A schema whose `$id` makes `customer.json` resolve to [`CUSTOMER_WITH_ID`]'s `$id`.
const ORDER_WITH_ID: &str = r#"{"$id":"https://example.com/schemas/order.json","type":"object","properties":{"customer":{"$ref":"customer.json"}},"required":["customer"]}"#;

#[test]
fn cli_validate_sibling_file_ref_accepts_conforming_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (i32, String) =
        cli_validate_from(&path, "order.json", r#"{"customer":{"name":"Ada"}}"#, &[]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_sibling_file_ref_rejects_payload_the_sibling_rejects() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (i32, String) =
        cli_validate_from(&path, "order.json", r#"{"customer":{"name":7}}"#, &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_sibling_file_ref_from_another_directory_reads_the_schema_from_its_path() {
    // The schema's relative `$ref` resolves against the schema file, not the current directory,
    // which is the file root and holds both files beneath it.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[]);
    let sub: PathBuf = path.join("schemas");
    fs::create_dir(&sub).expect("create schemas dir");
    fs::write(sub.join("order.json"), ORDER_REFS_CUSTOMER).expect("write order");
    fs::write(sub.join("customer.json"), CUSTOMER).expect("write customer");
    let actual: (i32, String) = cli_validate_from(
        &path,
        "schemas/order.json",
        r#"{"customer":{"name":"Ada"}}"#,
        &[],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

/// A custom metaschema whose `$vocabulary` makes `format` assert.
const FORMAT_ASSERTION_META: &str = r#"{"$id":"https://example.com/meta","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/format-assertion":true},"$dynamicAnchor":"meta"}"#;

/// A schema whose `$schema` is [`FORMAT_ASSERTION_META`].
const IPV4_WITH_CUSTOM_META: &str =
    r#"{"$schema":"https://example.com/meta","type":"string","format":"ipv4"}"#;

#[test]
fn cli_validate_custom_metaschema_resource_sets_the_vocabularies() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("ip.json", IPV4_WITH_CUSTOM_META),
        ("meta.json", FORMAT_ASSERTION_META),
    ]);
    let actual: (i32, String) =
        cli_validate_from(&path, "ip.json", r#""boom""#, &["-r", "meta.json"]);
    let expected: (i32, String) = (
        1,
        "error[JSRS07001] format: root: string \"boom\" is not a valid ipv4\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS07001, see https://jsonschemars.com/diagnostics/jsrs07001-format\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// The generated code of [`IPV4_WITH_CUSTOM_META`] with its metaschema: the static embeds it.
const EMBEDDED_CUSTOM_META_GOLDEN: &str = r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::ToJsonSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToJsonSchema)]
#[serde(transparent)]
pub struct Root(std::net::Ipv4Addr);

json_schema_rs::constrained_newtypes!(TYPE_VALIDATORS {
    0 => parsed Root(std::net::Ipv4Addr),
});

static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(
    None,
    &[
        json_schema_rs::EmbeddedDocument {
            uri: "file:///ip.json",
            json: r#"{"$schema":"https://example.com/meta","format":"ipv4","type":"string"}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Parsed(None),
        },
        json_schema_rs::EmbeddedDocument {
            uri: "https://example.com/meta",
            json: r#"{"$id":"https://example.com/meta","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/format-assertion":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"#,
            kind: json_schema_rs::EmbeddedDocumentKind::Loaded,
        },
    ],
    &[
        &["#"],
    ],
);

"##;

#[test]
fn cli_generate_rust_embeds_a_custom_metaschema_given_as_an_input() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("ip.json", IPV4_WITH_CUSTOM_META),
        ("meta.json", FORMAT_ASSERTION_META),
    ]);
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .current_dir(&path)
        .args([
            "generate",
            "rust",
            "-o",
            out_dir.path().to_str().unwrap(),
            "ip.json",
            "meta.json",
        ])
        .output()
        .expect("run jsonschemars");
    let stderr: String = String::from_utf8_lossy(&output.stderr).into_owned();
    let code: String = std::fs::read_to_string(out_dir.path().join("ip.rs")).expect("read ip.rs");
    let actual: (Option<i32>, String, String) = (output.status.code(), stderr, code);
    let expected: (Option<i32>, String, String) = (
        Some(0),
        String::new(),
        EMBEDDED_CUSTOM_META_GOLDEN.to_string(),
    );
    assert_eq!(expected, actual);
}

/// The exit code and stderr (paths relative to the inputs' directory) of `jsonschemars generate
/// rust` on `s.json`, whose `$schema` is `https://example.com/meta`, beside `meta.json` (`meta`).
fn cli_generate_with_meta_input(meta: &str) -> (Option<i32>, String) {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"$schema":"https://example.com/meta","type":"string"}"#,
        ),
        ("meta.json", meta),
    ]);
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .current_dir(&path)
        .args([
            "generate",
            "rust",
            "-o",
            out_dir.path().to_str().unwrap(),
            "s.json",
            "meta.json",
        ])
        .output()
        .expect("run jsonschemars");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).replace(&format!("{}/", path.display()), ""),
    )
}

#[test]
fn cli_generate_draft_4_metaschema_named_by_id_is_no_unknown_schema() {
    let expected: (Option<i32>, String) = (Some(0), String::new());
    let actual: (Option<i32>, String) = cli_generate_with_meta_input(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/meta"}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_draft_4_dollar_id_names_no_metaschema() {
    let expected: (Option<i32>, String) = (
        Some(0),
        "warning[JSRS01006] unknown-schema-uri-fallback: s.json: unknown $schema \"https://example.com/meta\"; using JSON Schema Draft 2020-12 rules\nFor more information about JSRS01006, see https://jsonschemars.com/diagnostics/jsrs01006-unknown-schema-uri-fallback\n"
            .to_string(),
    );
    let actual: (Option<i32>, String) = cli_generate_with_meta_input(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://example.com/meta"}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_draft_7_metaschema_named_by_dollar_id_is_no_unknown_schema() {
    let expected: (Option<i32>, String) = (Some(0), String::new());
    let actual: (Option<i32>, String) = cli_generate_with_meta_input(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://example.com/meta"}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_draft_7_id_names_no_metaschema() {
    let expected: (Option<i32>, String) = (
        Some(0),
        "warning[JSRS01006] unknown-schema-uri-fallback: s.json: unknown $schema \"https://example.com/meta\"; using JSON Schema Draft 2020-12 rules\nFor more information about JSRS01006, see https://jsonschemars.com/diagnostics/jsrs01006-unknown-schema-uri-fallback\n"
            .to_string(),
    );
    let actual: (Option<i32>, String) = cli_generate_with_meta_input(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","id":"https://example.com/meta"}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_resource_is_reached_by_its_root_id() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_WITH_ID),
        ("vendored-customer.json", CUSTOMER_WITH_ID),
    ]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":7}}"#,
        &["-r", "vendored-customer.json"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A document that holds a customer schema under an absolute `$id`.
const SHAPES_WITH_CUSTOMER: &str = r#"{"title":"Shapes","type":"object","$defs":{"C":{"$id":"https://example.com/customer","title":"Customer","type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}}"#;

/// A schema whose `$ref` names the `$id` inside [`SHAPES_WITH_CUSTOMER`].
const ORDER_BY_CUSTOMER_ID: &str = r#"{"title":"Order","type":"object","properties":{"customer":{"$ref":"https://example.com/customer"}}}"#;

#[test]
fn cli_validate_resource_is_reached_by_an_id_embedded_in_it() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_BY_CUSTOMER_ID),
        ("shapes.json", SHAPES_WITH_CUSTOMER),
    ]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":7}}"#,
        &["-r", "shapes.json"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generates_a_ref_to_an_id_embedded_in_another_input() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_BY_CUSTOMER_ID),
        ("shapes.json", SHAPES_WITH_CUSTOMER),
    ]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json", "shapes.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "mod.rs".to_string(),
                r"pub mod order;
pub mod shapes;
pub mod shared;
"
                .to_string(),
            ),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

pub use super::shared::C;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customer: Option<C>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            (
                "shapes.rs".to_string(),
                r"//! Generated by json-schema-rs. Do not edit manually.

use std::collections::BTreeMap;

pub use super::shared::C;

pub type Shapes = BTreeMap<String, serde_json::Value>;

"
                .to_string(),
            ),
            (
                "shared.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Customer")]
#[json_schema(id = "https://example.com/customer")]
pub struct C {
    pub name: String,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_refuses_a_ref_to_differing_copies_in_two_inputs() {
    let other: String = SHAPES_WITH_CUSTOMER.replace(r#""string""#, r#""integer""#);
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_BY_CUSTOMER_ID),
        ("shapes.json", SHAPES_WITH_CUSTOMER),
        ("other.json", &other),
    ]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json", "shapes.json", "other.json"], &[]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        format!(
            "error[JSRS06021] differing-copies: schema at index 0: $ref \"https://example.com/customer\" at /properties/customer needs \"https://example.com/customer\", which the documents \"file://{dir}/shapes.json\" and \"file://{dir}/other.json\" both declare, and the two schemas are not the same (in their JSON, in the draft they are read in, or in the base URI their relative references resolve against)\nFor more information about JSRS06021, see https://jsonschemars.com/diagnostics/jsrs06021-differing-copies\n",
            dir = path.display()
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_resource_is_reached_by_its_file_uri() {
    // `customer.json` lives outside the file root, so only `--resource` makes it reachable.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let root: PathBuf = path.join("elsewhere");
    fs::create_dir(&root).expect("create file root");
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":"Ada"}}"#,
        &[
            "--resource",
            "customer.json",
            "--file-root",
            root.to_str().unwrap(),
        ],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_resource_reports_the_unresolved_id() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", ORDER_WITH_ID)]);
    let actual: (i32, String) =
        cli_validate_from(&path, "order.json", r#"{"customer":{"name":"Ada"}}"#, &[]);
    let expected: (i32, String) = (
        2,
        "error[JSRS06013] unresolvable-ref: schema: $ref \"customer.json\" at /properties/customer (\"https://example.com/schemas/customer.json\") does not resolve: could not retrieve \"https://example.com/schemas/customer.json\": remote retrieval is off (enable it with --allow-remote-refs)\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_sibling_file_outside_the_file_root_errors_naming_the_uri() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let root: PathBuf = path.join("elsewhere");
    fs::create_dir(&root).expect("create file root");
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":"Ada"}}"#,
        &["--file-root", root.to_str().unwrap()],
    );
    let dir: String = path.display().to_string();
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS06013] unresolvable-ref: schema: $ref \"customer.json\" at /properties/customer (\"file://{dir}/customer.json\") does not resolve: could not retrieve \"file://{dir}/customer.json\": {dir}/customer.json is outside the file root {dir}/elsewhere (set it with --file-root)\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
#[cfg(not(windows))]
fn cli_validate_missing_ref_file_errors_naming_the_uri() {
    let order = r#"{"type":"object","properties":{"customer":{"$ref":"missing.json"}}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", order)]);
    let actual: (i32, String) = cli_validate_from(&path, "order.json", "{}", &[]);
    let dir: String = path.display().to_string();
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS06013] unresolvable-ref: schema: $ref \"missing.json\" at /properties/customer (\"file://{dir}/missing.json\") does not resolve: could not retrieve \"file://{dir}/missing.json\": {dir}/missing.json cannot be read: No such file or directory (os error 2)\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lists_every_unreadable_document() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", "{"), ("customer.json", CUSTOMER)]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        "{}",
        &["-r", "customer.json", "-r", "absent.json", "-r", "-"],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS01001] invalid-json: order.json: invalid JSON Schema: EOF while parsing an object at line 1 column 1\nerror[JSRS01004] read-failed: absent.json: failed to open schema file: No such file or directory (os error 2)\nerror[JSRS08001] usage: stdin: a resource must be a file; stdin (\"-\") is not accepted\nerror[JSRS08006] input-failed: schema ingestion failed with 3 error(s)\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\nFor more information about JSRS01004, see https://jsonschemars.com/diagnostics/jsrs01004-read-failed\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "http"))]
#[test]
fn cli_validate_allow_remote_refs_without_http_feature_errors() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("customer.json", CUSTOMER)]);
    let actual: (i32, String) =
        cli_validate_from(&path, "customer.json", "{}", &["--allow-remote-refs"]);
    let expected: (i32, String) = (
        2,
        "error[JSRS08002] invalid-option-value: --allow-remote-refs needs jsonschemars built with the `http` feature\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "http")]
#[test]
fn cli_validate_allow_remote_refs_retrieves_http_document() {
    let base: String = serve_json_on_loopback(CUSTOMER);
    let order: String = format!(
        r#"{{"type":"object","properties":{{"customer":{{"$ref":"{base}/customer.json"}}}},"required":["customer"]}}"#
    );
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", &order)]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":7}}"#,
        &["--allow-remote-refs"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

// --- CLI: `--output` (standard output formats and annotations) ---

/// Runs `jsonschemars validate` on the payload with `--output <format>`: the exit code, stdout
/// and stderr.
fn run_cli_validate_output(
    schema_json: &str,
    payload_json: &str,
    format: &str,
) -> (i32, String, String) {
    run_cli_validate_streams(schema_json, payload_json, &["--output", format])
}

/// Runs `validate` with `extra_args`, the payload on stdin: the exit code, stdout and stderr.
fn run_cli_validate_streams(
    schema_json: &str,
    payload_json: &str,
    extra_args: &[&str],
) -> (i32, String, String) {
    let mut schema_file = tempfile::NamedTempFile::new().expect("temp schema");
    std::io::Write::write_all(&mut schema_file, schema_json.as_bytes()).expect("write schema");
    schema_file.flush().expect("flush schema");
    let schema_path: String = schema_file.path().to_str().unwrap().to_string();
    let output = output_with_stdin(
        Command::new(jsonschemars_bin())
            .args(["validate", "-s", schema_path.as_str()])
            .args(extra_args),
        payload_json,
    );
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stdout).expect("utf8 stdout"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

#[test]
fn cli_validate_output_flag_prints_the_verdict() {
    let actual: (i32, String, String) = run_cli_validate_output(r#"{"minimum":3}"#, "2", "flag");
    let expected: (i32, String, String) = (
        1,
        "{\n  \"valid\": false\n}\n".to_string(),
        "error[JSRS08008] payloads-invalid: validation failed\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_basic_prints_the_errors() {
    let actual: (i32, String, String) = run_cli_validate_output(r#"{"minimum":3}"#, "2", "basic");
    let expected: (i32, String, String) = (
        1,
        r#"{
  "valid": false,
  "errors": [
    {
      "valid": false,
      "keywordLocation": "/minimum",
      "instanceLocation": "",
      "error": "value 2 is below minimum 3",
      "code": "JSRS04010",
      "name": "minimum"
    }
  ]
}
"#
        .to_string(),
        "error[JSRS08008] payloads-invalid: validation failed\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_basic_prints_a_non_ascii_id_as_a_strict_uri() {
    let actual: (i32, String, String) = run_cli_validate_output(
        r##"{"$id":"https://example.com/é","$ref":"#/$defs/ü","$defs":{"ü":{"minimum":3}}}"##,
        "2",
        "basic",
    );
    let expected: (i32, String, String) = (
        1,
        r#"{
  "valid": false,
  "errors": [
    {
      "valid": false,
      "keywordLocation": "/$ref/minimum",
      "absoluteKeywordLocation": "https://example.com/%C3%A9#/$defs/%C3%BC/minimum",
      "instanceLocation": "",
      "error": "value 2 is below minimum 3",
      "code": "JSRS04010",
      "name": "minimum"
    }
  ]
}
"#
        .to_string(),
        "error[JSRS08008] payloads-invalid: validation failed\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_basic_prints_the_annotations_of_a_valid_payload() {
    let actual: (i32, String, String) = run_cli_validate_output(
        r#"{"properties":{"a":{"title":"A","readOnly":true}}}"#,
        r#"{"a":1}"#,
        "basic",
    );
    let expected: (i32, String, String) = (
        0,
        r#"{
  "valid": true,
  "annotations": [
    {
      "valid": true,
      "keywordLocation": "/properties/a/readOnly",
      "instanceLocation": "/a",
      "annotation": true
    },
    {
      "valid": true,
      "keywordLocation": "/properties/a/title",
      "instanceLocation": "/a",
      "annotation": "A"
    },
    {
      "valid": true,
      "keywordLocation": "/properties",
      "instanceLocation": "",
      "annotation": [
        "a"
      ]
    }
  ]
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_detailed_nests_the_annotations() {
    let actual: (i32, String, String) = run_cli_validate_output(
        r#"{"properties":{"a":{"title":"A","readOnly":true}}}"#,
        r#"{"a":1}"#,
        "detailed",
    );
    let expected: (i32, String, String) = (
        0,
        r#"{
  "valid": true,
  "keywordLocation": "",
  "instanceLocation": "",
  "annotations": [
    {
      "valid": true,
      "keywordLocation": "/properties/a",
      "instanceLocation": "/a",
      "annotations": [
        {
          "valid": true,
          "keywordLocation": "/properties/a/readOnly",
          "instanceLocation": "/a",
          "annotation": true
        },
        {
          "valid": true,
          "keywordLocation": "/properties/a/title",
          "instanceLocation": "/a",
          "annotation": "A"
        }
      ]
    },
    {
      "valid": true,
      "keywordLocation": "/properties",
      "instanceLocation": "",
      "annotation": [
        "a"
      ]
    }
  ]
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_verbose_reports_every_subschema() {
    let actual: (i32, String, String) = run_cli_validate_output(
        r#"{"anyOf":[{"type":"string"},{"title":"N","type":"number"}]}"#,
        "1",
        "verbose",
    );
    let expected: (i32, String, String) = (
        0,
        r#"{
  "valid": true,
  "keywordLocation": "",
  "instanceLocation": "",
  "annotations": [
    {
      "valid": false,
      "keywordLocation": "/anyOf/0",
      "instanceLocation": "",
      "errors": [
        {
          "valid": false,
          "keywordLocation": "/anyOf/0/type",
          "instanceLocation": "",
          "error": "expected string, got number",
          "code": "JSRS04001",
          "name": "type"
        }
      ]
    },
    {
      "valid": true,
      "keywordLocation": "/anyOf/1",
      "instanceLocation": "",
      "annotations": [
        {
          "valid": true,
          "keywordLocation": "/anyOf/1/title",
          "instanceLocation": "",
          "annotation": "N"
        },
        {
          "valid": true,
          "keywordLocation": "/anyOf/1/type",
          "instanceLocation": ""
        }
      ]
    }
  ]
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

// --- bundle ---

/// Runs `jsonschemars bundle <args>` from `cwd`; returns its exit code, stdout and stderr.
fn cli_bundle_from(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .arg("bundle")
        .args(args)
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// [`ORDER_REFS_CUSTOMER`] with `customer.json` embedded.
const ORDER_BUNDLE: &str = r#"{
  "$defs": {
    "customer.json": {
      "$id": "customer.json",
      "properties": {
        "name": {
          "type": "string"
        }
      },
      "required": [
        "name"
      ],
      "title": "Customer",
      "type": "object"
    }
  },
  "properties": {
    "customer": {
      "$ref": "customer.json"
    }
  },
  "required": [
    "customer"
  ],
  "title": "Order",
  "type": "object"
}
"#;

#[test]
fn cli_bundle_embeds_a_sibling_file_and_prints_to_stdout() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (i32, String, String) = cli_bundle_from(&path, &["-s", "order.json"]);
    let expected: (i32, String, String) = (0, ORDER_BUNDLE.to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_writes_the_output_file() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (code, stdout, stderr): (i32, String, String) =
        cli_bundle_from(&path, &["-s", "order.json", "-o", "bundle.json"]);
    let written: String = fs::read_to_string(path.join("bundle.json")).expect("read bundle");
    let actual: (i32, String, String, String) = (code, stdout, stderr, written);
    let expected: (i32, String, String, String) =
        (0, String::new(), String::new(), ORDER_BUNDLE.to_string());
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_embeds_a_resource_reached_by_its_root_id() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_WITH_ID),
        ("vendored-customer.json", CUSTOMER_WITH_ID),
    ]);
    let actual: (i32, String, String) =
        cli_bundle_from(&path, &["-s", "order.json", "-r", "vendored-customer.json"]);
    let expected: (i32, String, String) = (
        0,
        r#"{
  "$defs": {
    "customer.json": {
      "$id": "customer.json",
      "properties": {
        "name": {
          "type": "string"
        }
      },
      "required": [
        "name"
      ],
      "type": "object"
    }
  },
  "$id": "https://example.com/schemas/order.json",
  "properties": {
    "customer": {
      "$ref": "customer.json"
    }
  },
  "required": [
    "customer"
  ],
  "type": "object"
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_names_a_non_ascii_file_by_a_strict_id() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "order.json",
            r#"{"properties":{"customer":{"$ref":"m%C3%BCller.json"}}}"#,
        ),
        ("müller.json", r#"{"type":"string"}"#),
    ]);
    let actual: (i32, String, String) = cli_bundle_from(&path, &["-s", "order.json"]);
    let expected: (i32, String, String) = (
        0,
        r#"{
  "$defs": {
    "m%C3%BCller.json": {
      "$id": "m%C3%BCller.json",
      "type": "string"
    }
  },
  "properties": {
    "customer": {
      "$ref": "m%C3%BCller.json"
    }
  }
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_reports_an_unresolvable_ref_with_no_bundle() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", ORDER_WITH_ID)]);
    let actual: (i32, String, String) = cli_bundle_from(&path, &["-s", "order.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS06013] unresolvable-ref: schema: $ref \"customer.json\" at /properties/customer (\"https://example.com/schemas/customer.json\") does not resolve: could not retrieve \"https://example.com/schemas/customer.json\": remote retrieval is off (enable it with --allow-remote-refs)\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_reports_an_unreadable_schema_with_no_bundle() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[]);
    let actual: (i32, String, String) = cli_bundle_from(&path, &["-s", "missing.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS01004] read-failed: missing.json: failed to open schema file: No such file or directory (os error 2)\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01004, see https://jsonschemars.com/diagnostics/jsrs01004-read-failed\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_reports_an_unwritable_output_file() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (code, stdout, _stderr): (i32, String, String) = cli_bundle_from(
        &path,
        &["-s", "order.json", "-o", "no-such-dir/bundle.json"],
    );
    let actual: (i32, String) = (code, stdout);
    // The OS error text varies by platform; the exit code and the empty stdout do not.
    let expected: (i32, String) = (1, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_takes_the_schema_as_a_positional_argument() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (i32, String, String) = cli_bundle_from(&path, &["order.json"]);
    let expected: (i32, String, String) = (0, ORDER_BUNDLE.to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_rejects_both_schema_forms() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (code, stdout, _stderr): (i32, String, String) =
        cli_bundle_from(&path, &["-s", "order.json", "order.json"]);
    let actual: (i32, String) = (code, stdout);
    let expected: (i32, String) = (2, String::new());
    assert_eq!(expected, actual);
}

// --- dereference ---

/// A 3.1 document in a dialect of its own, whose two operations share a response, beside a
/// component that is not a schema. Read as draft 7, its definitions are not checked.
const SHARED_RESPONSE_OWN_DIALECT: &str = r##"{"openapi":"3.1.0","jsonSchemaDialect":"https://example.com/dialect","components":{"schemas":{"Bad":null},"responses":{"R":{"content":{"a/b":{"schema":{"type":"string"}}}}}},"paths":{"/a":{"get":{"operationId":"a","responses":{"200":{"$ref":"#/components/responses/R"}}}},"/b":{"get":{"operationId":"b","responses":{"200":{"$ref":"#/components/responses/R"}}}}}}"##;

#[test]
fn cli_transforms_keep_each_use_of_a_shared_response_beside_a_non_schema() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("api.json", SHARED_RESPONSE_OWN_DIALECT)]);
    let args: [&str; 7] = [
        "api.json",
        "--jss-input-format",
        "openapi",
        "--jss-openapi-operation-schemas",
        "included",
        "--jss-default-spec-version",
        "draft-07",
    ];
    let written: serde_json::Value = serde_json::json!({
        "$schema": "https://example.com/dialect",
        "definitions": {"AResponse200": {"type": "string"}, "BResponse200": {"type": "string"}, "Bad": null},
    });
    // Every reference is written out, so `dereference` keeps no definitions.
    let dereferenced: serde_json::Value =
        serde_json::json!({"$schema": "https://example.com/dialect"});
    let expected: [(i32, serde_json::Value); 3] =
        [(0, written.clone()), (0, written), (0, dereferenced)];
    let actual: [(i32, serde_json::Value); 3] = [
        cli_bundle_from(&path, &args),
        cli_canonicalize_from(&path, &args),
        cli_dereference_from(&path, &args),
    ]
    .map(|(code, stdout, _warning)| {
        let printed: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_default();
        (code, printed)
    });
    assert_eq!(expected, actual);
}

/// Runs `jsonschemars dereference <args>` from `cwd`; returns its exit code, stdout and stderr.
fn cli_dereference_from(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .arg("dereference")
        .args(args)
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// [`ORDER_REFS_CUSTOMER`] with `customer.json` in place of its reference.
const ORDER_DEREFERENCED: &str = r#"{
  "properties": {
    "customer": {
      "properties": {
        "name": {
          "type": "string"
        }
      },
      "required": [
        "name"
      ],
      "title": "Customer",
      "type": "object"
    }
  },
  "required": [
    "customer"
  ],
  "title": "Order",
  "type": "object"
}
"#;

#[test]
fn cli_dereference_inlines_a_sibling_file_and_prints_to_stdout() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let actual: (i32, String, String) = cli_dereference_from(&path, &["-s", "order.json"]);
    let expected: (i32, String, String) = (0, ORDER_DEREFERENCED.to_string(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_dereference_writes_the_output_file() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (code, stdout, stderr): (i32, String, String) =
        cli_dereference_from(&path, &["order.json", "-o", "out.json"]);
    let written: String = fs::read_to_string(path.join("out.json")).expect("read output");
    let actual: (i32, String, String, String) = (code, stdout, stderr, written);
    let expected: (i32, String, String, String) = (
        0,
        String::new(),
        String::new(),
        ORDER_DEREFERENCED.to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_dereference_inlines_a_resource_reached_by_its_root_id() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_WITH_ID),
        ("vendored-customer.json", CUSTOMER_WITH_ID),
    ]);
    let actual: (i32, String, String) =
        cli_dereference_from(&path, &["-s", "order.json", "-r", "vendored-customer.json"]);
    let expected: (i32, String, String) = (
        0,
        r#"{
  "$id": "https://example.com/schemas/order.json",
  "properties": {
    "customer": {
      "properties": {
        "name": {
          "type": "string"
        }
      },
      "required": [
        "name"
      ],
      "type": "object"
    }
  },
  "required": [
    "customer"
  ],
  "type": "object"
}
"#
        .to_string(),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_dereference_reports_a_reference_into_another_dialect_with_no_output() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "order.json",
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/schemas/order.json","properties":{"customer":{"$ref":"customer.json"}}}"#,
        ),
        (
            "vendored-customer.json",
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://example.com/schemas/customer.json","type":"object"}"#,
        ),
    ]);
    let actual: (i32, String, String) =
        cli_dereference_from(&path, &["-s", "order.json", "-r", "vendored-customer.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS06017] mixed-dialects: failed to build the dereferenced schema: https://example.com/schemas/customer.json#: this schema's dialect differs from the root's, so it cannot be inlined (bundle the schema instead)\nFor more information about JSRS06017, see https://jsonschemars.com/diagnostics/jsrs06017-mixed-dialects\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

// --- canonicalize ---

/// Runs `jsonschemars canonicalize <args>` from `cwd`; returns its exit code, stdout and stderr.
fn cli_canonicalize_from(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .arg("canonicalize")
        .args(args)
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A schema written loosely, with a reference to a sibling file.
const LOOSE_ORDER: &str = r#"{
  "type": ["object"],
  "required": ["id", "customer", "id"],
  "minProperties": 0,
  "properties": {
    "id": {"type": ["integer", "number"], "minimum": 1, "exclusiveMinimum": 0},
    "status": {"enum": ["open"]},
    "note": {"minLength": 0},
    "customer": {"$ref": "customer.json"}
  }
}"#;

/// [`LOOSE_ORDER`] canonicalized: its reference kept as written.
const LOOSE_ORDER_CANONICAL: &str = r#"{
  "properties": {
    "customer": {
      "$ref": "customer.json"
    },
    "id": {
      "minimum": 1,
      "type": "number"
    },
    "note": true,
    "status": {
      "const": "open"
    }
  },
  "required": [
    "customer",
    "id"
  ],
  "type": "object"
}
"#;

#[test]
fn cli_canonicalize_prints_the_canonical_schema_to_stdout() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", LOOSE_ORDER), ("customer.json", CUSTOMER)]);
    let actual: (i32, String, String) = cli_canonicalize_from(&path, &["-s", "order.json"]);
    let expected: (i32, String, String) = (0, LOOSE_ORDER_CANONICAL.to_string(), String::new());
    assert_eq!(expected, actual);
}

/// A schema whose property `z` has `"default": null`.
const NULL_DEFAULT: &str =
    r#"{"properties":{"z":{"type":["string","null"],"default":null,"title":"t"}}}"#;

#[test]
fn cli_bundle_dereference_and_canonicalize_keep_a_null_default() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("s.json", NULL_DEFAULT)]);
    for (command, run) in [
        (
            "bundle",
            cli_bundle_from as fn(&Path, &[&str]) -> (i32, String, String),
        ),
        ("dereference", cli_dereference_from),
        ("canonicalize", cli_canonicalize_from),
    ] {
        let (code, stdout, stderr): (i32, String, String) = run(&path, &["-s", "s.json"]);
        let expected: (i32, Option<serde_json::Value>, String) =
            (0, Some(serde_json::Value::Null), String::new());
        let output: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
        let actual: (i32, Option<serde_json::Value>, String) = (
            code,
            output["properties"]["z"].get("default").cloned(),
            stderr,
        );
        assert_eq!(expected, actual, "{command}");
    }
}

#[test]
fn cli_canonicalize_writes_the_output_file() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("order.json", LOOSE_ORDER), ("customer.json", CUSTOMER)]);
    let (code, stdout, stderr): (i32, String, String) =
        cli_canonicalize_from(&path, &["order.json", "-o", "out.json"]);
    let written: String = fs::read_to_string(path.join("out.json")).expect("read output");
    let actual: (i32, String, String, String) = (code, stdout, stderr, written);
    let expected: (i32, String, String, String) = (
        0,
        String::new(),
        String::new(),
        LOOSE_ORDER_CANONICAL.to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_canonicalize_of_a_missing_reference_target_reports_it_with_no_output() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", LOOSE_ORDER)]);
    let (code, stdout, _stderr): (i32, String, String) =
        cli_canonicalize_from(&path, &["order.json"]);
    let actual: (i32, String) = (code, stdout);
    let expected: (i32, String) = (2, String::new());
    assert_eq!(expected, actual);
}

// --- CLI validate: several payloads, `$schema` in the payload, YAML, `--errors-only` ---

/// Runs `jsonschemars validate <args>` from `cwd` with nothing on stdin: the exit code, stdout
/// and stderr.
fn cli_validate_args(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .arg("validate")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stdout).expect("utf8 stdout"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

/// A schema that requires `name` to be a string.
const NAMED: &str =
    r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#;

#[test]
fn cli_validate_several_payloads_prefix_each_error_with_the_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":1}"#),
        ("c.json", "{}"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s", "s.json", "-p", "a.json", "-p", "b.json", "-p", "c.json",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: b.json: /name: expected string, got number\nerror[JSRS04006] required: c.json: root: missing required property \"name\"\nerror[JSRS08008] payloads-invalid: 2 payload(s) failed validation with 2 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_best_match_reports_one_error_per_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":1,"extra":{}}"#),
        ("c.json", "[]"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "-p",
            "b.json",
            "-p",
            "c.json",
            "--best-match",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: b.json: /name: expected string, got number\nerror[JSRS04001] type: c.json: root: expected object, got array\nerror[JSRS08008] payloads-invalid: 2 payload(s) failed validation with 2 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_several_conforming_payloads_exit_zero() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":"b"}"#),
    ]);
    let actual: (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json", "-p", "b.json"]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_several_payloads_output_prints_an_array_of_records() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":1}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s", "s.json", "-p", "a.json", "-p", "b.json", "--output", "flag",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        r#"[
  {
    "instance": "a.json",
    "output": {
      "valid": true
    }
  },
  {
    "instance": "b.json",
    "output": {
      "valid": false
    }
  }
]
"#
        .to_string(),
        "error[JSRS08008] payloads-invalid: 1 payload(s) failed validation\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_errors_only_leaves_out_conforming_payloads() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":1}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "-p",
            "b.json",
            "--output",
            "flag",
            "--errors-only",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        r#"[
  {
    "instance": "b.json",
    "output": {
      "valid": false
    }
  }
]
"#
        .to_string(),
        "error[JSRS08008] payloads-invalid: 1 payload(s) failed validation\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_errors_only_prints_nothing_for_one_conforming_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "--output",
            "flag",
            "--errors-only",
        ],
    );
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_errors_only_needs_output() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json", "--errors-only"]);
    let actual: (i32, Option<String>) = (code, stderr.lines().next().map(str::to_string));
    let expected: (i32, Option<String>) = (
        2,
        Some(
            "error[JSRS08001] usage: the following required arguments were not provided:"
                .to_string(),
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_several_payloads_report_the_unreadable_one_and_exit_two() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":1}"#),
        ("b.json", "{"),
    ]);
    let actual: (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json", "-p", "b.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS04001] type: a.json: /name: expected string, got number\nerror[JSRS01001] invalid-json: b.json: invalid JSON payload: EOF while parsing an object at line 1 column 1\nerror[JSRS08006] input-failed: 1 payload(s) could not be validated\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_takes_one_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("b.json", r#"{"name":"b"}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "-p",
            "b.json",
            "--apply-defaults",
        ],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08001] usage: --coerce-types, --remove-additional and --apply-defaults validate one payload, and print it as they changed it\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_reads_the_schema_the_payload_names() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"$schema":"s.json","name":"a"}"#),
        ("b.json", r#"{"$schema":"./s.json","name":1}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-p", "a.json", "-p", "b.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: b.json: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: 1 payload(s) failed validation with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_resolves_the_payload_schema_against_the_payload_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::create_dir(dir.path().join("data")).expect("create data dir");
    fs::write(dir.path().join("s.json"), NAMED).expect("write schema");
    fs::write(dir.path().join("data/a.json"), r#"{"$schema":"../s.json"}"#).expect("write payload");
    let actual: (i32, String, String) = cli_validate_args(dir.path(), &["-p", "data/a.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04006] required: root: missing required property \"name\"\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_checks_a_schema_against_its_metaschema() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[(
        "a.json",
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","minLength":-1}"#,
    )]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-p", "a.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04010] minimum: /minLength: value -1 is below minimum 0\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04010, see https://jsonschemars.com/diagnostics/jsrs04010-minimum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_reports_a_payload_that_names_none() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("a.json", r#"{"name":"a"}"#)]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-p", "a.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08011] payload-without-schema: the payload has no `$schema` property naming its schema; pass one with --schema\nFor more information about JSRS08011, see https://jsonschemars.com/diagnostics/jsrs08011-payload-without-schema\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_reports_a_missing_schema_file() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("a.json", r#"{"$schema":"missing.json"}"#)]);
    let (code, _, stderr): (i32, String, String) = cli_validate_args(&path, &["-p", "a.json"]);
    let actual: (i32, Option<String>) = (code, stderr.lines().last().map(str::to_string));
    let expected: (i32, Option<String>) = (
        2,
        Some("For more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable".to_string()),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_reads_yaml_schema_and_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.yaml",
            "type: object\nproperties:\n  name:\n    type: string\nrequired: [name]\n",
        ),
        ("a.yml", "name: 7\n"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.yaml", "-p", "a.yml"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// YAML is read by the YAML 1.2 core schema: `NO` and `yes` are strings, not YAML 1.1 booleans.
#[test]
fn cli_validate_yaml_payload_reads_yes_and_no_as_strings() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"properties": {"country": {"enum": ["NO", "SE"]}, "answer": {"type": "string"}}}"#,
        ),
        ("a.yaml", "country: NO\nanswer: yes\n"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.yaml"]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_yaml_schema_reads_on_and_off_as_strings() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.yaml",
            "type: object\nproperties:\n  mode:\n    enum: [on, off]\n",
        ),
        ("a.json", r#"{"mode": "on"}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.yaml", "-p", "a.json"]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

/// A decimal with a leading zero is the integer it spells, so draft 4's lexical `integer`
/// accepts it.
#[test]
fn cli_validate_yaml_payload_reads_leading_zero_decimal_as_integer() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"zip": {"type": "integer"}}}"#,
        ),
        ("a.yml", "zip: 012\n"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.yml"]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_reports_invalid_yaml_payload() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.yaml", "name: [unclosed\n")]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.yaml"]);
    let actual: (i32, bool) = (
        code,
        stderr.starts_with("error[JSRS08004] invalid-yaml: invalid YAML payload: "),
    );
    let expected: (i32, bool) = (2, true);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_json_extension_is_not_read_as_yaml() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", "name: a\n")]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let actual: (i32, bool) = (
        code,
        stderr.starts_with("error[JSRS01001] invalid-json: invalid JSON payload: "),
    );
    let expected: (i32, bool) = (2, true);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_to_a_yaml_file_reads_it_as_yaml() {
    // From a JSON root and from a YAML root, to `.yaml` and `.yml`, with and without a fragment.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"properties": {"name": {"$ref": "name.yaml"}, "zip": {"$ref": "defs.yml#/$defs/zip"}}}"#,
        ),
        (
            "s.yaml",
            "properties:\n  name: {$ref: name.yaml}\n  zip: {$ref: 'defs.yml#/$defs/zip'}\n",
        ),
        ("name.yaml", "type: string\n"),
        ("defs.yml", "$defs:\n  zip:\n    type: integer\n"),
        ("a.json", r#"{"name": 7, "zip": "x"}"#),
    ]);
    let expected_stderr: &str = "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS04001] type: /zip: expected integer, got string\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n";
    let expected: Vec<(i32, String, String)> = vec![
        (1, String::new(), expected_stderr.to_string()),
        (1, String::new(), expected_stderr.to_string()),
    ];
    let actual: Vec<(i32, String, String)> = ["s.json", "s.yaml"]
        .into_iter()
        .map(|schema| cli_validate_args(&path, &["-s", schema, "-p", "a.json"]))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_to_an_invalid_yaml_file_says_it_is_not_yaml() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", r#"{"$ref": "bad.yaml"}"#),
        ("bad.yaml", "type: [unclosed\n"),
        ("a.json", "1"),
    ]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let actual: (i32, bool) = (code, stderr.contains("bad.yaml is not YAML: "));
    let expected: (i32, bool) = (2, true);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_to_a_json_file_holding_yaml_is_not_json() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", r#"{"$ref": "name.json"}"#),
        ("name.json", "type: string\n"),
        ("a.json", "1"),
    ]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let actual: (i32, bool) = (code, stderr.contains("name.json is not JSON: "));
    let expected: (i32, bool) = (2, true);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_ref_to_a_yaml_file_outside_the_file_root_is_refused() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    let root: PathBuf = dir.path().canonicalize().expect("canonical temp dir");
    fs::create_dir(root.join("inside")).expect("create dir");
    fs::write(root.join("inside/s.json"), r#"{"$ref": "../name.yaml"}"#).expect("write");
    fs::write(root.join("name.yaml"), "type: string\n").expect("write");
    fs::write(root.join("inside/a.json"), "1").expect("write");
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&root.join("inside"), &["-s", "s.json", "-p", "a.json"]);
    let actual: (i32, bool) = (code, stderr.contains("is outside the file root"));
    let expected: (i32, bool) = (2, true);
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_embeds_a_yaml_file_a_ref_names() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "name.yaml"}"#,
        ),
        ("name.yaml", "type: string\n"),
    ]);
    let output = Command::new(jsonschemars_bin())
        .current_dir(&path)
        .args(["bundle", "s.json"])
        .stdin(Stdio::null())
        .output()
        .expect("run jsonschemars");
    let stdout: String = String::from_utf8(output.stdout).expect("utf8 stdout");
    let actual: (bool, bool) = (
        output.status.success(),
        stdout.contains(r#""type": "string""#),
    );
    let expected: (bool, bool) = (true, true);
    assert_eq!(expected, actual, "{stdout}");
}

/// A YAML `OpenAPI` 3.0 root whose `Pet.owner` is `Owner` in `common.yaml`, which refers back to
/// the root's `Tag` through the root's file name.
const BACK_REF_API_YAML: &str = "openapi: 3.0.3\ninfo: {title: Pets, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Tag: {type: string}\n    Pet:\n      type: object\n      properties:\n        owner: {$ref: 'common.yaml#/components/schemas/Owner'}\n";

/// The `OpenAPI` 3.0 file `BACK_REF_API_YAML` loads.
const BACK_REF_COMMON_YAML: &str = "openapi: 3.0.3\ninfo: {title: Common, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Owner:\n      type: object\n      properties:\n        tag: {$ref: 'api.yaml#/components/schemas/Tag'}\n";

#[test]
fn cli_validate_openapi_loaded_file_ref_back_into_the_root_resolves() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("api.yaml", BACK_REF_API_YAML),
        ("common.yaml", BACK_REF_COMMON_YAML),
    ]);
    let args: [&str; 4] = [
        "--jss-input-format",
        "openapi",
        "--jss-openapi-schema",
        "Pet",
    ];
    let expected: Vec<(i32, String)> = vec![
        (0, String::new()),
        (
            1,
            "error[JSRS04001] type: /owner/tag: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
                .to_string(),
        ),
    ];
    let actual: Vec<(i32, String)> = [r#"{"owner":{"tag":"a"}}"#, r#"{"owner":{"tag":1}}"#]
        .into_iter()
        .map(|payload| cli_validate_from(&path, "api.yaml", payload, &args))
        .collect();
    assert_eq!(expected, actual);
}

/// An `OpenAPI` 3.0 root whose `Pet.a` is `A` in `common.yaml`.
const OTHER_BACK_REF_API_YAML: &str = "openapi: 3.0.3\ninfo: {title: Pets, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Tag: {type: string}\n    Pet:\n      type: object\n      properties:\n        a: {$ref: 'common.yaml#/components/schemas/A'}\n";

/// The file `OTHER_BACK_REF_API_YAML` loads: a parameter's schema, which nothing reaches, and the
/// schema `A` both refer back to the root's `Tag`.
const OTHER_BACK_REF_COMMON_YAML: &str = "openapi: 3.0.3\ninfo: {title: Common, version: '1'}\npaths: {}\ncomponents:\n  parameters:\n    P:\n      name: p\n      in: query\n      schema: {$ref: 'api.yaml#/components/schemas/Tag'}\n  schemas:\n    A: {$ref: 'api.yaml#/components/schemas/Tag'}\n";

#[test]
fn cli_validate_openapi_loaded_file_ref_back_into_the_root_outside_schemas_resolves() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("api.yaml", OTHER_BACK_REF_API_YAML),
        ("common.yaml", OTHER_BACK_REF_COMMON_YAML),
    ]);
    let args: [&str; 4] = [
        "--jss-input-format",
        "openapi",
        "--jss-openapi-schema",
        "Pet",
    ];
    let expected: Vec<(i32, String)> = vec![
        (0, String::new()),
        (
            1,
            "error[JSRS04001] type: /a: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
                .to_string(),
        ),
    ];
    let actual: Vec<(i32, String)> = [r#"{"a":"x"}"#, r#"{"a":1}"#]
        .into_iter()
        .map(|payload| cli_validate_from(&path, "api.yaml", payload, &args))
        .collect();
    assert_eq!(expected, actual);
}

/// The file `OTHER_BACK_REF_API_YAML` loads, whose parameter's schema has a property named
/// `type` (a data keyword's name) that refers back to the root's `Tag`.
const KEYWORD_NAMED_BACK_REF_COMMON_YAML: &str = "openapi: 3.0.3\ninfo: {title: Common, version: '1'}\npaths: {}\ncomponents:\n  parameters:\n    P:\n      name: p\n      in: query\n      schema:\n        properties:\n          type: {$ref: 'api.yaml#/components/schemas/Tag'}\n  schemas:\n    A: {$ref: 'api.yaml#/components/schemas/Tag'}\n";

#[test]
fn cli_validate_openapi_loaded_file_ref_back_into_the_root_under_a_keyword_named_property_resolves()
{
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("api.yaml", OTHER_BACK_REF_API_YAML),
        ("common.yaml", KEYWORD_NAMED_BACK_REF_COMMON_YAML),
    ]);
    let args: [&str; 4] = [
        "--jss-input-format",
        "openapi",
        "--jss-openapi-schema",
        "Pet",
    ];
    let expected: Vec<(i32, String)> = vec![
        (0, String::new()),
        (
            1,
            "error[JSRS04001] type: /a: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
                .to_string(),
        ),
    ];
    let actual: Vec<(i32, String)> = [r#"{"a":"x"}"#, r#"{"a":1}"#]
        .into_iter()
        .map(|payload| cli_validate_from(&path, "api.yaml", payload, &args))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_loaded_file_ref_back_into_the_root_compiles() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("api.yaml", BACK_REF_API_YAML),
        ("common.yaml", BACK_REF_COMMON_YAML),
    ]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["api.yaml"], &["--jss-input-format", "openapi"]);
    let rust: String = files.get("api.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, String) = (true, true, String::new());
    let actual: (bool, bool, String) = (success, rust.contains("pub struct Owner"), stderr);
    assert_eq!(expected, actual, "{rust}");
}

// --- CLI: HTTP client options ---

#[test]
fn cli_validate_timeout_needs_allow_remote_refs() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let (code, _, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json", "--timeout", "5"]);
    let actual: (i32, Option<String>) = (code, stderr.lines().next().map(str::to_string));
    let expected: (i32, Option<String>) = (
        2,
        Some(
            "error[JSRS08001] usage: the following required arguments were not provided:"
                .to_string(),
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_timeout_rejects_a_negative_number() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let (code, _, stderr): (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "--allow-remote-refs",
            "--timeout=-1",
        ],
    );
    let actual: (i32, Option<String>) = (code, stderr.lines().next().map(str::to_string));
    let expected: (i32, Option<String>) = (
        2,
        Some("error[JSRS08001] usage: invalid value '-1' for '--timeout <SECONDS>': \"-1\" is not a non-negative, finite number of seconds".to_string()),
    );
    assert_eq!(expected, actual);
}

#[cfg(not(feature = "http"))]
#[test]
fn cli_validate_http_options_without_http_feature_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "--allow-remote-refs",
            "-k",
            "--timeout",
            "5",
        ],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08002] invalid-option-value: --allow-remote-refs needs jsonschemars built with the `http` feature\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "http")]
#[test]
fn cli_validate_http_options_configure_the_retrieval() {
    let base: String = serve_json_on_loopback(CUSTOMER);
    let order: String = format!(
        r#"{{"type":"object","properties":{{"customer":{{"$ref":"{base}/customer.json"}}}},"required":["customer"]}}"#
    );
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", &order),
        ("a.json", r#"{"customer":{"name":7}}"#),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "order.json",
            "-p",
            "a.json",
            "--allow-remote-refs",
            "--insecure",
            "--connect-timeout",
            "5",
            "--timeout",
            "10.5",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "http")]
#[test]
fn cli_validate_cacert_that_is_not_pem_errors() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("ca.pem", "not a certificate"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &[
            "-s",
            "s.json",
            "-p",
            "a.json",
            "--allow-remote-refs",
            "--cacert",
            "ca.pem",
        ],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08002] invalid-option-value: --cacert ca.pem holds no certificate\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// A basket whose `veg` property refers to the `Veg` definition.
const BASKET: &str = r##"{"title":"Basket","type":"object","properties":{"veg":{"$ref":"#/$defs/Veg"}},"required":["veg"],"$defs":{"Veg":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}}}"##;

#[test]
fn cli_generate_rust_derives_attrs_and_patch_customize_the_types() {
    let patch_json: &str =
        r#"{"Veg":{"rename":"Vegetable","derives":["Hash"],"attrs":["non_exhaustive"]}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("basket.json", BASKET), ("patch.json", patch_json)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["basket.json"],
        &[
            "--cgs-derive",
            "schemars::JsonSchema",
            "--cgs-derive",
            "serde::Deserialize",
            "--cgs-attr",
            "must_use",
            "--cgs-patch",
            "patch.json",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "basket.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema, schemars::JsonSchema, Hash)]
#[must_use]
#[non_exhaustive]
#[serde(deny_unknown_fields)]
pub struct Vegetable {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema, schemars::JsonSchema)]
#[must_use]
#[json_schema(title = "Basket")]
pub struct Basket {
    pub veg: Vegetable,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            ("mod.rs".to_string(), "pub mod basket;\n".to_string()),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-attr serde(deny_unknown_fields)`: the closed struct keeps its one
/// `deny_unknown_fields` and the open one its map, so both compile and read what the schema
/// allows.
#[test]
fn cli_generate_rust_deny_unknown_fields_attr_is_left_off_structs() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("basket.json", BASKET)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["basket.json"],
        &["--cgs-attr", "serde(deny_unknown_fields)"],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "basket.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Veg {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Basket")]
pub struct Basket {
    pub veg: Veg,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            ("mod.rs".to_string(), "pub mod basket;\n".to_string()),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-attr serde(rename_all = "camelCase")` would read the `snake_case` keys into the
/// catch-all map instead of their fields, and `serde(default)` would let a required key be
/// absent: generating refuses both, naming each.
#[test]
fn cli_generate_rust_refused_serde_container_attrs_are_errors() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[(
        "basket.json",
        r#"{"title":"Basket","type":"object","properties":{"first_name":{"type":"string"}},"required":["first_name"]}"#,
    )]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["basket.json"],
        &[
            "--cgs-attr",
            r#"serde(rename_all = "camelCase")"#,
            "--cgs-attr",
            "serde(default)",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS03018] refused-serde-argument: the settings cannot be applied: attribute `serde(rename_all = \"camelCase\")`: serde `rename_all` is not supported: each generated field and variant reads the key or value its schema names, which another rule would change\nerror[JSRS03018] refused-serde-argument: the settings cannot be applied: attribute `serde(default)`: serde `default` is not supported: it would let a key the schema requires be absent\nFor more information about JSRS03018, see https://jsonschemars.com/diagnostics/jsrs03018-refused-serde-argument\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-attr serde(rename = "...")` is kept: it changes only the name serde's messages give
/// the type.
#[test]
fn cli_generate_rust_rename_attr_is_kept() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("basket.json", BASKET)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["basket.json"],
        &["--cgs-attr", r#"serde(rename = "Crate")"#],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "basket.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(rename = "Crate")]
#[serde(deny_unknown_fields)]
pub struct Veg {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[serde(rename = "Crate")]
#[json_schema(title = "Basket")]
pub struct Basket {
    pub veg: Veg,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
            ("mod.rs".to_string(), "pub mod basket;\n".to_string()),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_patch_file_with_an_unknown_field_is_an_error() {
    let patch_json: &str = r#"{"Veg":{"derive":["Hash"]}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("basket.json", BASKET), ("patch.json", patch_json)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["basket.json"], &["--cgs-patch", "patch.json"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS08002] invalid-option-value: --cgs-patch patch.json: unknown field `Veg.derive`; expected `rename`, `derives` or `attrs`\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_patch_for_a_type_that_is_not_generated_is_an_error() {
    let patch_json: &str = r#"{"Fruit":{"derives":["Hash"]}}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("basket.json", BASKET), ("patch.json", patch_json)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["basket.json"], &["--cgs-patch", "patch.json"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS03024] unknown-patch-target: the settings cannot be applied: patch for `Fruit`: no generated type has that name\nFor more information about JSRS03024, see https://jsonschemars.com/diagnostics/jsrs03024-unknown-patch-target\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_convert_and_replace_use_the_users_types() {
    let schema: &str = r##"{"title":"Order","type":"object","properties":{"total":{"type":"string","format":"decimal"},"veg":{"$ref":"#/$defs/Veg"}},"required":["total","veg"],"$defs":{"Veg":{"type":"object","properties":{"name":{"type":"string"}}}}}"##;
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", schema)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["order.json"],
        &[
            "--cgs-convert",
            r#"rust_decimal::Decimal={"type":"string","format":"decimal"}"#,
            "--cgs-replace",
            "Veg=my::Vegetable",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "order.rs".to_string(),
                r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

mod converted_schemas {
    json_schema_rs::schema_marker!(Decimal, r#"{"format":"decimal","type":"string"}"#);
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    #[json_schema(with = "converted_schemas::Decimal")]
    pub total: rust_decimal::Decimal,
    pub veg: my::Vegetable,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"##
                .to_string(),
            ),
            ("mod.rs".to_string(), "pub mod order;\n".to_string()),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_convert_with_a_schema_that_is_not_json_is_an_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("basket.json", BASKET)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["basket.json"],
        &["--cgs-convert", "my::Veg={type}"],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS08002] invalid-option-value: --cgs-convert my::Veg={type}: the schema is not JSON: key must be a string at line 1 column 2\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A schema whose `item` names `my_types::Item` (crate `my-types`, `^1.2`) and whose `extra`
/// names a type of the crate `other`.
const RUST_TYPES: &str = r#"{"title":"Order","type":"object","properties":{"item":{"type":"object","x-rust-type":{"crate":"my-types","version":"^1.2","path":"my_types::Item"}},"extra":{"type":"string","x-rust-type":{"crate":"other","version":"*","path":"other::Extra"}}},"required":["item"]}"#;

#[test]
fn cli_generate_rust_crate_uses_the_listed_crates_types() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", RUST_TYPES)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["order.json"], &["--cgs-crate", "my-types@1.2"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "mod.rs".to_string(),
                r"pub mod order;
"
                .to_string(),
            ),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
    pub item: ::my_types::Item,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unknown_crates_allow_uses_every_crates_types() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", RUST_TYPES)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["order.json"],
        &[
            "--cgs-crate",
            "types=my-types@1.2.5",
            "--cgs-unknown-crates",
            "allow",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "mod.rs".to_string(),
                r"pub mod order;
"
                .to_string(),
            ),
            (
                "order.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<::other::Extra>,
    pub item: ::types::Item,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_unknown_crates_deny_fails_on_an_unlisted_crate() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("order.json", RUST_TYPES)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["order.json"],
        &[
            "--cgs-crate",
            "my-types@1.2",
            "--cgs-unknown-crates",
            "deny",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS03030] unknown-rust-type-crate: the settings cannot be applied: `x-rust-type` at `#/properties/extra` names crate `other` (version `*`), which is not among the crates the output may use\nFor more information about JSRS03030, see https://jsonschemars.com/diagnostics/jsrs03030-unknown-rust-type-crate\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_typify_crate_migration_example_works_as_written() {
    let schema: &str = r#"{"title":"Order","type":"object","properties":{"item":{"type":"object","x-rust-type":{"crate":"my-types","version":"^1.2","path":"my_types::Item"}}},"required":["item"]}"#;
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("s.json", schema)]);
    let actual: (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["s.json"],
        &[
            "--cgs-crate",
            "my-types@1.2",
            "--cgs-unknown-crates",
            "deny",
        ],
    );
    let expected: (bool, BTreeMap<String, String>, String) = (
        true,
        BTreeMap::from([
            (
                "mod.rs".to_string(),
                r"pub mod s;
"
                .to_string(),
            ),
            (
                "s.rs".to_string(),
                r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Order")]
pub struct Order {
    pub item: ::my_types::Item,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
                .to_string(),
            ),
        ]),
        String::new(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_crate_that_does_not_parse_is_an_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("basket.json", BASKET)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["basket.json"], &["--cgs-crate", "my-types"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS08002] invalid-option-value: --cgs-crate: crate `my-types` is not of the form `[rename=]crate@version`\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_replace_without_a_type_is_an_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("basket.json", BASKET)]);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["basket.json"], &["--cgs-replace", "Veg"]);
    let expected: (bool, BTreeMap<String, String>, String) = (
        false,
        BTreeMap::new(),
        "error[JSRS08002] invalid-option-value: --cgs-replace Veg: expected NAME=TYPE\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-root-name`: the root type takes the given name, outranking its title.
#[test]
fn cli_generate_rust_root_name_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"title":"Veg","type":"object","properties":{"name":{"type":"string"}},"additionalProperties":false}"#,
        &["--cgs-root-name", "Config"],
    );
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Veg")]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-visibility crate`: every generated item and field is `pub(crate)`.
#[test]
fn cli_generate_rust_visibility_crate_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"title":"Veg","type":"object","properties":{"name":{"type":"string"}},"additionalProperties":false}"#,
        &["--cgs-visibility", "crate"],
    );
    let expected: (bool, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Veg")]
#[serde(deny_unknown_fields)]
pub(crate) struct Veg {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-header`: the text opens the generated file, one `//` comment per line.
#[test]
fn cli_generate_rust_header_flag() {
    let actual: (bool, String) = cli_generate_single(
        r#"{"title":"Veg","type":"object","properties":{"name":{"type":"string"}},"additionalProperties":false}"#,
        &[
            "--cgs-header",
            "Copyright Example.\n\nRegenerate with `make models`.",
        ],
    );
    let expected: (bool, String) = (
        true,
        r#"// Copyright Example.
//
// Regenerate with `make models`.
//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(title = "Veg")]
#[serde(deny_unknown_fields)]
pub struct Veg {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

"#
        .to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-header` also opens the `mod.rs` the CLI writes.
#[test]
fn cli_generate_rust_header_flag_opens_mod_rs() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, r#"{"type":"string"}"#).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let status = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-header",
            "Copyright Example.",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .status()
        .expect("run jsonschemars");
    let expected: (bool, String) = (
        true,
        "// Copyright Example.\n\npub mod schema;\n".to_string(),
    );
    let actual: (bool, String) = (
        status.success(),
        std::fs::read_to_string(out_dir.path().join("mod.rs")).unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-shared-path`: each schema's file re-exports deduplicated types from the given path.
#[test]
fn cli_generate_rust_shared_path_flag() {
    let schema_json = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let a_path = temp_dir.path().join("a.json");
    let b_path = temp_dir.path().join("b.json");
    std::fs::write(&a_path, schema_json).expect("write a");
    std::fs::write(&b_path, schema_json).expect("write b");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let status = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-shared-path",
            "crate::common",
            "-o",
            out_dir.path().to_str().unwrap(),
            a_path.to_str().unwrap(),
            b_path.to_str().unwrap(),
        ])
        .status()
        .expect("run jsonschemars");
    let expected: (bool, String) = (
        true,
        "//! Generated by json-schema-rs. Do not edit manually.\n\npub use crate::common::Root;\n\n"
            .to_string(),
    );
    let actual: (bool, String) = (
        status.success(),
        std::fs::read_to_string(out_dir.path().join("a.rs")).unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-crate-path` and `--cgs-macro-crate-path`: the derives, the
/// `#[json_schema(crate = ...)]` attribute and every library path go through them.
#[test]
fn cli_generate_rust_crate_path_flags() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(
        &schema_path,
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    )
    .expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let status = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-crate-path",
            "crate::facade::jsr",
            "--cgs-macro-crate-path",
            "crate::facade::jsr_macro",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .status()
        .expect("run jsonschemars");
    let expected: (bool, String) = (
        true,
        r##"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use crate::facade::jsr_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
#[json_schema(crate = "crate::facade::jsr")]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

crate::facade::jsr::self_validating_types!(TYPE_VALIDATORS {
    0 => Root,
});

static TYPE_VALIDATORS: crate::facade::jsr::TypeValidators<'static> = crate::facade::jsr::TypeValidators::new(
    None,
    &[
        crate::facade::jsr::EmbeddedDocument {
            uri: "file:///schema.json",
            json: r#"{"properties":{"id":{"type":"string"}},"type":"object"}"#,
            kind: crate::facade::jsr::EmbeddedDocumentKind::Parsed(None),
        },
    ],
    &[
        &["#"],
    ],
);

"##
            .to_string(),
    );
    let actual: (bool, String) = (
        status.success(),
        std::fs::read_to_string(out_dir.path().join("schema.rs")).unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}

/// A schema with several problems prints one line per problem, each with its own code.
#[test]
fn cli_generate_rust_labels_each_problem_with_its_own_code() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(
        &schema_path,
        r##"{"$defs":{"a":{"$id":"https://example.com/x"},"b":{"$id":"https://example.com/x"}},"$ref":"#/nope"}"##,
    )
    .expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let schema_uri: String = uri_of(&schema_path);
    let expected: (bool, String) = (
        false,
        format!(
            "error[JSRS06011] duplicate-id: schema at index 0: duplicate schema resource \"https://example.com/x\": declared at \"/$defs/a\" and at \"/$defs/b\"\nerror[JSRS06014] ref-target-not-schema: schema at index 0: $ref \"#/nope\" at root (\"{schema_uri}#/nope\") points at a value that is not a schema\nFor more information about JSRS06011, see https://jsonschemars.com/diagnostics/jsrs06011-duplicate-id\nFor more information about JSRS06014, see https://jsonschemars.com/diagnostics/jsrs06014-ref-target-not-schema\n"
        ),
    );
    let actual: (bool, String) = (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    );
    assert_eq!(expected, actual);
}

/// `--cgs-root-name` that is not a Rust identifier fails with the reason.
#[test]
fn cli_generate_rust_root_name_flag_rejects_non_identifier() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema_path = temp_dir.path().join("schema.json");
    std::fs::write(&schema_path, r#"{"type":"string"}"#).expect("write schema");
    let out_dir = tempfile::tempdir().expect("temp out dir");
    let output = Command::new(jsonschemars_bin())
        .args([
            "generate",
            "rust",
            "--cgs-root-name",
            "my config",
            "-o",
            out_dir.path().to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ])
        .output()
        .expect("run jsonschemars");
    let expected: (bool, String) = (
        false,
        "error[JSRS03019] invalid-root-name: the settings cannot be applied: root name `my config` is not a Rust identifier\nFor more information about JSRS03019, see https://jsonschemars.com/diagnostics/jsrs03019-invalid-root-name\n"
            .to_string(),
    );
    let actual: (bool, String) = (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    );
    assert_eq!(expected, actual);
}

// --- A reader of stdout that stops early (`jsonschemars ... | head`) ---

/// Bytes of output that overflow any pipe buffer (64 KiB on Linux and macOS, less on
/// Windows), so the writer is still writing when the reader goes away.
const MORE_THAN_A_PIPE_BUFFER: usize = 1 << 20;

/// Runs `command` with its stdout on a pipe whose reader reads `read` bytes and then closes
/// it, and returns the exit code and stderr.
fn exit_with_stdout_closed_after(command: &mut Command, read: usize) -> (Option<i32>, String) {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run jsonschemars");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut start: Vec<u8> = vec![0; read];
    std::io::Read::read_exact(&mut stdout, &mut start).expect("read the start of stdout");
    drop(stdout);
    let output = child.wait_with_output().expect("wait for jsonschemars");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Files for the closed-stdout tests: a schema with a `default`, a payload larger than a pipe
/// buffer for `--apply-defaults` and the transforms, and an array payload whose `--output
/// basic` (one annotation or one error per item) is larger than a pipe buffer.
struct ClosedStdoutFixture {
    dir: tempfile::TempDir,
}

impl ClosedStdoutFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let big: String = "x".repeat(MORE_THAN_A_PIPE_BUFFER);
        fs::write(
            dir.path().join("defaults.json"),
            format!(r#"{{"description":"{big}","properties":{{"a":{{"default":1}}}}}}"#),
        )
        .expect("write schema");
        fs::write(dir.path().join("big.json"), format!(r#"{{"b":"{big}"}}"#))
            .expect("write payload");
        fs::write(dir.path().join("titled.json"), r#"{"items":{"title":"t"}}"#)
            .expect("write schema");
        fs::write(
            dir.path().join("strings.json"),
            r#"{"items":{"type":"string"}}"#,
        )
        .expect("write schema");
        let items: Vec<u32> = vec![1; 20_000];
        fs::write(
            dir.path().join("items.json"),
            serde_json::to_string(&items).expect("serialize items"),
        )
        .expect("write payload");
        ClosedStdoutFixture { dir }
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_str().unwrap().to_string()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(jsonschemars_bin());
        command.args(args.iter().map(|arg| {
            if Path::new(arg).extension().is_some_and(|e| e == "json") {
                self.path(arg)
            } else {
                (*arg).to_string()
            }
        }));
        command
    }
}

const APPLY_DEFAULTS: [&str; 6] = [
    "validate",
    "-s",
    "defaults.json",
    "--apply-defaults",
    "-p",
    "big.json",
];
const OUTPUT_VALID: [&str; 7] = [
    "validate",
    "-s",
    "titled.json",
    "--output",
    "basic",
    "-p",
    "items.json",
];
const OUTPUT_INVALID: [&str; 7] = [
    "validate",
    "-s",
    "strings.json",
    "--output",
    "basic",
    "-p",
    "items.json",
];
const OUTPUT_SEVERAL: [&str; 9] = [
    "validate",
    "-s",
    "titled.json",
    "--output",
    "basic",
    "-p",
    "items.json",
    "-p",
    "items.json",
];

/// The exit code and stderr of `args` when the reader of stdout closes it after 10 bytes.
fn closed_after_ten_bytes(args: &[&str]) -> (Option<i32>, String) {
    let fixture: ClosedStdoutFixture = ClosedStdoutFixture::new();
    exit_with_stdout_closed_after(&mut fixture.command(args), 10)
}

#[test]
fn cli_validate_apply_defaults_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&APPLY_DEFAULTS).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_apply_defaults_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&APPLY_DEFAULTS).1;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_of_a_valid_payload_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&OUTPUT_VALID).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_of_a_valid_payload_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&OUTPUT_VALID).1;
    assert_eq!(expected, actual);
}

/// The verdict survives the closed pipe: a pipeline with `pipefail` still sees the failure.
#[test]
fn cli_validate_output_of_an_invalid_payload_to_a_closed_stdout_exits_one() {
    let expected: Option<i32> = Some(1);
    let actual: Option<i32> = closed_after_ten_bytes(&OUTPUT_INVALID).0;
    assert_eq!(expected, actual);
}

/// Only the verdict's own summary line, no panic and no write error.
#[test]
fn cli_validate_output_of_an_invalid_payload_to_a_closed_stdout_prints_only_the_verdict() {
    let expected: String = "error[JSRS08008] payloads-invalid: validation failed\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string();
    let actual: String = closed_after_ten_bytes(&OUTPUT_INVALID).1;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_of_several_payloads_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&OUTPUT_SEVERAL).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_output_of_several_payloads_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&OUTPUT_SEVERAL).1;
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&["bundle", "defaults.json"]).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&["bundle", "defaults.json"]).1;
    assert_eq!(expected, actual);
}

#[test]
fn cli_dereference_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&["dereference", "defaults.json"]).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_dereference_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&["dereference", "defaults.json"]).1;
    assert_eq!(expected, actual);
}

#[test]
fn cli_canonicalize_to_a_closed_stdout_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = closed_after_ten_bytes(&["canonicalize", "defaults.json"]).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_canonicalize_to_a_closed_stdout_prints_nothing_on_stderr() {
    let expected: String = String::new();
    let actual: String = closed_after_ten_bytes(&["canonicalize", "defaults.json"]).1;
    assert_eq!(expected, actual);
}

/// A reader that closes stdout before reading anything: the output is smaller than a pipe
/// buffer, so the write either fails at once or lands in the buffer; both end the same way.
#[test]
fn cli_validate_small_output_to_a_stdout_closed_before_reading_exits_quietly() {
    let fixture: ClosedStdoutFixture = ClosedStdoutFixture::new();
    let expected: (Option<i32>, String) = (Some(0), String::new());
    let actual: (Option<i32>, String) = exit_with_stdout_closed_after(
        &mut fixture.command(&[
            "validate",
            "-s",
            "titled.json",
            "--output",
            "flag",
            "-p",
            "titled.json",
        ]),
        0,
    );
    assert_eq!(expected, actual);
}

/// The transform counterpart of the small-output case above.
#[test]
fn cli_canonicalize_small_output_to_a_stdout_closed_before_reading_exits_quietly() {
    let fixture: ClosedStdoutFixture = ClosedStdoutFixture::new();
    let expected: (Option<i32>, String) = (Some(0), String::new());
    let actual: (Option<i32>, String) =
        exit_with_stdout_closed_after(&mut fixture.command(&["canonicalize", "titled.json"]), 0);
    assert_eq!(expected, actual);
}

/// Any other stdout error is still reported: `/dev/full` fails every write with `ENOSPC`.
#[cfg(target_os = "linux")]
#[test]
fn cli_canonicalize_to_a_full_stdout_reports_the_write_error() {
    let fixture: ClosedStdoutFixture = ClosedStdoutFixture::new();
    let full: fs::File = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let output = fixture
        .command(&["canonicalize", "titled.json"])
        .stdout(Stdio::from(full))
        .output()
        .expect("run jsonschemars");
    let expected: (Option<i32>, String) = (
        Some(1),
        "error[JSRS08003] write-failed: failed to write the canonical schema to stdout: No space left on device (os error 28)\nFor more information about JSRS08003, see https://jsonschemars.com/diagnostics/jsrs08003-write-failed\n"
            .to_string(),
    );
    let actual: (Option<i32>, String) = (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    assert_eq!(expected, actual);
}

/// The `validate` counterpart: a result that cannot be written is a no-verdict failure.
#[cfg(target_os = "linux")]
#[test]
fn cli_validate_output_to_a_full_stdout_reports_the_write_error() {
    let fixture: ClosedStdoutFixture = ClosedStdoutFixture::new();
    let full: fs::File = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let output = fixture
        .command(&[
            "validate",
            "-s",
            "titled.json",
            "--output",
            "flag",
            "-p",
            "titled.json",
        ])
        .stdout(Stdio::from(full))
        .output()
        .expect("run jsonschemars");
    let expected: (Option<i32>, String) = (
        Some(2),
        "error[JSRS08003] write-failed: failed to write the output to stdout: No space left on device (os error 28)\nFor more information about JSRS08003, see https://jsonschemars.com/diagnostics/jsrs08003-write-failed\n"
            .to_string(),
    );
    let actual: (Option<i32>, String) = (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    assert_eq!(expected, actual);
}

// --- A reader of stderr that stops early (`jsonschemars ... 2>&1 | head`) ---

/// Runs `command` with its stderr on a pipe whose reader reads `read` bytes and then closes
/// it, and returns the exit code and stdout.
fn exit_with_stderr_closed_after(command: &mut Command, read: usize) -> (Option<i32>, String) {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run jsonschemars");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut start: Vec<u8> = vec![0; read];
    std::io::Read::read_exact(&mut stderr, &mut start).expect("read the start of stderr");
    drop(stderr);
    let output = child.wait_with_output().expect("wait for jsonschemars");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Runs `command` with stdout and stderr on one pipe (`2>&1`) whose reader reads `read` bytes
/// and then closes it, and returns the exit code.
fn exit_with_both_closed_after(mut command: Command, read: usize) -> Option<i32> {
    let (mut reader, writer) = std::io::pipe().expect("create a pipe");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(writer.try_clone().expect("clone the pipe's writer"))
        .stderr(writer)
        .spawn()
        .expect("run jsonschemars");
    // The command holds the parent's copies of the writer; the reader only sees the end of
    // the output once they are closed.
    drop(command);
    let mut start: Vec<u8> = vec![0; read];
    std::io::Read::read_exact(&mut reader, &mut start).expect("read the start of the output");
    drop(reader);
    child.wait().expect("wait for jsonschemars").code()
}

/// Files for the closed-stderr tests, each making stderr larger than a pipe buffer: an array
/// payload with one error per item against `strings.json`, a `$schema` URI that is unknown and
/// longer than a pipe buffer (one `warning:` line, then a valid verdict), a schema whose
/// `type` is not a type name and is echoed in its load error, and a schema with one dangling
/// `$ref` per item of `anyOf` (one `schema error:` line each).
struct ClosedStderrFixture {
    dir: tempfile::TempDir,
}

impl ClosedStderrFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let big: String = "x".repeat(MORE_THAN_A_PIPE_BUFFER);
        fs::write(
            dir.path().join("strings.json"),
            r#"{"items":{"type":"string"}}"#,
        )
        .expect("write schema");
        fs::write(dir.path().join("titled.json"), r#"{"items":{"title":"t"}}"#)
            .expect("write schema");
        fs::write(
            dir.path().join("unknown.json"),
            format!(r#"{{"$schema":"https://example.com/{big}","items":{{"title":"t"}}}}"#),
        )
        .expect("write schema");
        fs::write(
            dir.path().join("badtype.json"),
            format!(r#"{{"type":"{big}"}}"#),
        )
        .expect("write schema");
        let refs: Vec<String> = (0..20_000)
            .map(|i| format!(r##"{{"$ref":"#/nope{i}"}}"##))
            .collect();
        fs::write(
            dir.path().join("dangling.json"),
            format!(r#"{{"anyOf":[{}]}}"#, refs.join(",")),
        )
        .expect("write schema");
        let items: Vec<u32> = vec![1; 20_000];
        fs::write(
            dir.path().join("items.json"),
            serde_json::to_string(&items).expect("serialize items"),
        )
        .expect("write payload");
        fs::write(dir.path().join("strs.json"), r#"["a"]"#).expect("write payload");
        ClosedStderrFixture { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(jsonschemars_bin());
        command.current_dir(self.dir.path()).args(args);
        command
    }
}

const INVALID_LINES: [&str; 5] = ["validate", "-s", "strings.json", "-p", "items.json"];
const VALID_WITH_WARNING: [&str; 5] = ["validate", "-s", "unknown.json", "-p", "items.json"];
const SEVERAL_INVALID: [&str; 7] = [
    "validate",
    "-s",
    "strings.json",
    "-p",
    "items.json",
    "-p",
    "items.json",
];
const SEVERAL_VALID_AND_INVALID: [&str; 7] = [
    "validate",
    "-s",
    "strings.json",
    "-p",
    "strs.json",
    "-p",
    "items.json",
];
const SEVERAL_WITH_NO_VERDICT: [&str; 7] = [
    "validate",
    "-s",
    "strings.json",
    "-p",
    "items.json",
    "-p",
    "missing.json",
];
const VALIDATE_SCHEMA_LOAD_ERROR: [&str; 5] =
    ["validate", "-s", "badtype.json", "-p", "items.json"];
const VALIDATE_RESOURCE_LOAD_ERROR: [&str; 7] = [
    "validate",
    "-s",
    "titled.json",
    "-r",
    "badtype.json",
    "-p",
    "items.json",
];
const GENERATE_LOAD_ERROR: [&str; 5] = ["generate", "rust", "-o", "out", "badtype.json"];
const BUNDLE_SCHEMA_PROBLEMS: [&str; 2] = ["bundle", "dangling.json"];
const BUNDLE_LOAD_ERROR: [&str; 2] = ["bundle", "badtype.json"];
const CANONICALIZE_RESOURCE_LOAD_ERROR: [&str; 4] =
    ["canonicalize", "titled.json", "-r", "badtype.json"];

/// The exit code and stdout of `args` when the reader of stderr closes it after 10 bytes.
fn stderr_closed_after_ten_bytes(args: &[&str]) -> (Option<i32>, String) {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    exit_with_stderr_closed_after(&mut fixture.command(args), 10)
}

/// The exit code of `args` when stdout and stderr share one pipe (`2>&1`) whose reader closes
/// it after 10 bytes.
fn both_closed_after_ten_bytes(args: &[&str]) -> Option<i32> {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    exit_with_both_closed_after(fixture.command(args), 10)
}

/// The verdict survives the closed pipe: one error line per item, then exit `1`.
#[test]
fn cli_validate_invalid_payload_to_a_closed_stderr_exits_one() {
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&INVALID_LINES);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_invalid_payload_to_a_closed_stdout_and_stderr_exits_one() {
    let expected: Option<i32> = Some(1);
    let actual: Option<i32> = both_closed_after_ten_bytes(&INVALID_LINES);
    assert_eq!(expected, actual);
}

/// A `warning:` line that cannot be written does not change the valid verdict.
#[test]
fn cli_validate_valid_payload_with_a_warning_to_a_closed_stderr_exits_zero() {
    let expected: (Option<i32>, String) = (Some(0), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&VALID_WITH_WARNING);
    assert_eq!(expected, actual);
}

/// The warning on stderr and the `--output` annotations on stdout both outgrow the pipe.
#[test]
fn cli_validate_valid_output_with_a_warning_to_a_closed_stdout_and_stderr_exits_zero() {
    let expected: Option<i32> = Some(0);
    let actual: Option<i32> = both_closed_after_ten_bytes(&[
        "validate",
        "-s",
        "unknown.json",
        "--output",
        "basic",
        "-p",
        "items.json",
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_several_invalid_payloads_to_a_closed_stderr_exits_one() {
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&SEVERAL_INVALID);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_several_invalid_payloads_to_a_closed_stdout_and_stderr_exits_one() {
    let expected: Option<i32> = Some(1);
    let actual: Option<i32> = both_closed_after_ten_bytes(&SEVERAL_INVALID);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_valid_and_invalid_payloads_to_a_closed_stderr_exits_one() {
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&SEVERAL_VALID_AND_INVALID);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_valid_and_invalid_payloads_to_a_closed_stdout_and_stderr_exits_one() {
    let expected: Option<i32> = Some(1);
    let actual: Option<i32> = both_closed_after_ten_bytes(&SEVERAL_VALID_AND_INVALID);
    assert_eq!(expected, actual);
}

/// The worst verdict still wins after stderr closes during the first payload's errors.
#[test]
fn cli_validate_payloads_with_no_verdict_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&SEVERAL_WITH_NO_VERDICT);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_payloads_with_no_verdict_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&SEVERAL_WITH_NO_VERDICT);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_schema_load_error_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&VALIDATE_SCHEMA_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_schema_load_error_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&VALIDATE_SCHEMA_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_resource_load_error_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) =
        stderr_closed_after_ten_bytes(&VALIDATE_RESOURCE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_resource_load_error_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&VALIDATE_RESOURCE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_load_error_to_a_closed_stderr_exits_one() {
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&GENERATE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_load_error_to_a_closed_stdout_and_stderr_exits_one() {
    let expected: Option<i32> = Some(1);
    let actual: Option<i32> = both_closed_after_ten_bytes(&GENERATE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_schema_problems_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&BUNDLE_SCHEMA_PROBLEMS);
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_schema_problems_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&BUNDLE_SCHEMA_PROBLEMS);
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_load_error_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) = stderr_closed_after_ten_bytes(&BUNDLE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_load_error_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&BUNDLE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_canonicalize_resource_load_error_to_a_closed_stderr_exits_two() {
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) =
        stderr_closed_after_ten_bytes(&CANONICALIZE_RESOURCE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

#[test]
fn cli_canonicalize_resource_load_error_to_a_closed_stdout_and_stderr_exits_two() {
    let expected: Option<i32> = Some(2);
    let actual: Option<i32> = both_closed_after_ten_bytes(&CANONICALIZE_RESOURCE_LOAD_ERROR);
    assert_eq!(expected, actual);
}

/// A transform's own failure (`1`, the result cannot be written to `-o`) keeps its exit code
/// when its one error line cannot be written. The line is smaller than a pipe buffer, so the
/// write either fails at once or lands in the buffer; both end the same way.
#[test]
fn cli_canonicalize_write_failure_to_a_stderr_closed_before_reading_exits_one() {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = exit_with_stderr_closed_after(
        &mut fixture.command(&["canonicalize", "titled.json", "-o", "no-such-dir/out.json"]),
        0,
    );
    assert_eq!(expected, actual);
}

/// A usage error (clap's message, exit `2`) keeps its exit code when stderr is closed.
#[test]
fn cli_usage_error_to_a_stderr_closed_before_reading_exits_two() {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) =
        exit_with_stderr_closed_after(&mut fixture.command(&["validate", "--no-such-flag"]), 0);
    assert_eq!(expected, actual);
}

/// Any other stderr error has nowhere to be reported, so it changes nothing: `/dev/full` fails
/// every write with `ENOSPC`, and the verdict is still `1`.
#[cfg(target_os = "linux")]
#[test]
fn cli_validate_invalid_payload_to_a_full_stderr_exits_one() {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    let full: fs::File = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let output = fixture
        .command(&INVALID_LINES)
        .stderr(Stdio::from(full))
        .output()
        .expect("run jsonschemars");
    let expected: (Option<i32>, String) = (Some(1), String::new());
    let actual: (Option<i32>, String) = (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    );
    assert_eq!(expected, actual);
}

/// The transform counterpart: schema problems on a full stderr still exit `2`.
#[cfg(target_os = "linux")]
#[test]
fn cli_bundle_schema_problems_to_a_full_stderr_exits_two() {
    let fixture: ClosedStderrFixture = ClosedStderrFixture::new();
    let full: fs::File = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let output = fixture
        .command(&BUNDLE_SCHEMA_PROBLEMS)
        .stderr(Stdio::from(full))
        .output()
        .expect("run jsonschemars");
    let expected: (Option<i32>, String) = (Some(2), String::new());
    let actual: (Option<i32>, String) = (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    );
    assert_eq!(expected, actual);
}

/// The module tree under `out_dir`, one line per `pub mod` its `mod.rs` files declare
/// (`a/mod.rs: item -> a/item.rs`), after parsing every `.rs` file with `syn` so a test fails on
/// output rustc would reject. A declared module whose file is missing, or has both `name.rs` and
/// `name/mod.rs`, shows as `MISSING` or `AMBIGUOUS`.
fn module_tree(out_dir: &Path) -> Vec<String> {
    let mut files: Vec<(String, String)> = walkdir_files(out_dir);
    files.sort();
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    let mut lines: Vec<String> = Vec::new();
    for (path, content) in &files {
        let file: syn::File = syn::parse_file(content)
            .unwrap_or_else(|error| panic!("{path} is not valid Rust ({error}):\n{content}"));
        let Some(dir) = path.strip_suffix("mod.rs") else {
            continue;
        };
        for item in &file.items {
            let syn::Item::Mod(module) = item else {
                continue;
            };
            let name: String = module.ident.to_string();
            let candidates: Vec<String> =
                vec![format!("{dir}{name}.rs"), format!("{dir}{name}/mod.rs")];
            let found: Vec<&String> = candidates
                .iter()
                .filter(|candidate: &&String| paths.contains(&candidate.as_str()))
                .collect();
            let target: String = match found.as_slice() {
                [one] => (*one).clone(),
                [] => "MISSING".to_string(),
                _ => "AMBIGUOUS".to_string(),
            };
            lines.push(format!("{path}: {name} -> {target}"));
        }
    }
    lines
}

/// Runs `jsonschemars generate rust -o <out_dir> <inputs>` and asserts it succeeds.
fn generate_into(out_dir: &Path, inputs: &[&Path]) {
    let output = Command::new(jsonschemars_bin())
        .args(["generate", "rust", "-o", out_dir.to_str().unwrap()])
        .args(inputs)
        .output()
        .expect("run jsonschemars");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_generate_rust_file_inputs_get_distinct_valid_modules() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema: &str = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    let inputs: Vec<PathBuf> = [
        "type.json",
        "type_mod.json",
        "_.json",
        "a/item.json",
        "b/item.json",
    ]
    .iter()
    .map(|name: &&str| {
        let path: PathBuf = temp_dir.path().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(&path, schema).expect("write schema");
        path
    })
    .collect();
    let out_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(
        out_dir.path(),
        &inputs.iter().map(PathBuf::as_path).collect::<Vec<&Path>>(),
    );
    let expected: Vec<&str> = vec![
        "mod.rs: __mod -> __mod.rs",
        "mod.rs: item -> item.rs",
        "mod.rs: item_2 -> item_2.rs",
        "mod.rs: shared -> shared.rs",
        "mod.rs: type_mod -> type_mod.rs",
        "mod.rs: type_mod_2 -> type_mod_2.rs",
    ];
    let actual: Vec<String> = module_tree(out_dir.path());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_directory_input_gets_distinct_valid_modules() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema: &str = r#"{"type":"object","properties":{"id":{"type":"string"}}}"#;
    for name in [
        "type.json",
        "type_mod.json",
        "_.json",
        "shared.json",
        "a/item.json",
        "b/item.json",
        "crate/enum.json",
        "sub.json",
        "sub/item.json",
        "x-y/item.json",
        "x_y/item.json",
    ] {
        let path: PathBuf = temp_dir.path().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(&path, schema).expect("write schema");
    }
    let out_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(out_dir.path(), &[temp_dir.path()]);
    let expected: Vec<&str> = vec![
        "a/mod.rs: item -> a/item.rs",
        "b/mod.rs: item -> b/item.rs",
        "crate_mod/mod.rs: enum_mod -> crate_mod/enum_mod.rs",
        "mod.rs: __mod -> __mod.rs",
        "mod.rs: a -> a/mod.rs",
        "mod.rs: b -> b/mod.rs",
        "mod.rs: crate_mod -> crate_mod/mod.rs",
        "mod.rs: shared -> shared.rs",
        "mod.rs: shared_2 -> shared_2.rs",
        "mod.rs: sub -> sub/mod.rs",
        "mod.rs: sub_2 -> sub_2.rs",
        "mod.rs: type_mod -> type_mod.rs",
        "mod.rs: type_mod_2 -> type_mod_2.rs",
        "mod.rs: x_y -> x_y/mod.rs",
        "mod.rs: x_y_2 -> x_y_2/mod.rs",
        "sub/mod.rs: item -> sub/item.rs",
        "x_y/mod.rs: item -> x_y/item.rs",
        "x_y_2/mod.rs: item -> x_y_2/item.rs",
    ];
    let actual: Vec<String> = module_tree(out_dir.path());
    assert_eq!(expected, actual);
}

/// Writes `schema` to each of `names` under `dir`, creating parent directories.
fn write_schemas(dir: &Path, names: &[&str], schema: &str) {
    for name in names {
        let path: PathBuf = dir.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(&path, schema).expect("write schema");
    }
}

#[test]
fn cli_generate_rust_file_and_directory_differing_in_case_get_distinct_modules() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    write_schemas(
        temp_dir.path(),
        &["Sub.json", "sub/x.json"],
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    );
    let out_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(out_dir.path(), &[temp_dir.path()]);
    let expected: Vec<&str> = vec![
        "mod.rs: Sub -> Sub.rs",
        "mod.rs: shared -> shared.rs",
        "mod.rs: sub_2 -> sub_2/mod.rs",
        "sub_2/mod.rs: x -> sub_2/x.rs",
    ];
    let actual: Vec<String> = module_tree(out_dir.path());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_files_differing_in_case_from_two_inputs_get_distinct_modules() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    write_schemas(
        temp_dir.path(),
        &["one/Foo.json", "two/foo.json"],
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    );
    let out_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(
        out_dir.path(),
        &[&temp_dir.path().join("one"), &temp_dir.path().join("two")],
    );
    let expected: Vec<&str> = vec![
        "mod.rs: Foo -> Foo.rs",
        "mod.rs: foo_2 -> foo_2.rs",
        "mod.rs: shared -> shared.rs",
    ];
    let actual: Vec<String> = module_tree(out_dir.path());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_non_ascii_file_name_gets_valid_module() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    write_schemas(
        temp_dir.path(),
        &["café.json", "caf_.json", "日本/item.json"],
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    );
    let out_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(out_dir.path(), &[temp_dir.path()]);
    let expected: Vec<&str> = vec![
        "__/mod.rs: item -> __/item.rs",
        "mod.rs: __ -> __/mod.rs",
        "mod.rs: caf_ -> caf_.rs",
        "mod.rs: caf__2 -> caf__2.rs",
        "mod.rs: shared -> shared.rs",
    ];
    let actual: Vec<String> = module_tree(out_dir.path());
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_adding_a_file_keeps_valid_module_names() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let schema = |property: &str| -> String {
        format!(r#"{{"type":"object","properties":{{"{property}":{{"type":"string"}}}}}}"#)
    };
    for (name, property) in [("type_mod.json", "kept_type"), ("a_b.json", "kept_ab")] {
        write_schemas(temp_dir.path(), &[name], &schema(property));
    }
    let before_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(before_dir.path(), &[temp_dir.path()]);
    for (name, property) in [("type.json", "added_type"), ("a-b.json", "added_ab")] {
        write_schemas(temp_dir.path(), &[name], &schema(property));
    }
    let after_dir = tempfile::tempdir().expect("temp out dir");
    generate_into(after_dir.path(), &[temp_dir.path()]);
    let read = |dir: &Path, name: &str| -> String {
        fs::read_to_string(dir.join(name)).expect("read generated file")
    };
    let expected: (String, String, Vec<String>) = (
        read(before_dir.path(), "type_mod.rs"),
        read(before_dir.path(), "a_b.rs"),
        vec![
            "mod.rs: a_b -> a_b.rs",
            "mod.rs: a_b_2 -> a_b_2.rs",
            "mod.rs: type_mod -> type_mod.rs",
            "mod.rs: type_mod_2 -> type_mod_2.rs",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
    );
    let actual: (String, String, Vec<String>) = (
        read(after_dir.path(), "type_mod.rs"),
        read(after_dir.path(), "a_b.rs"),
        module_tree(after_dir.path()),
    );
    assert_eq!(expected, actual);
}

/// `text` with a leading UTF-8 byte order mark, as Windows tools write JSON files.
fn with_bom(text: &str) -> String {
    format!("\u{FEFF}{text}")
}

#[test]
fn cli_validate_schema_and_payload_files_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", &with_bom(NAMED)),
        ("a.json", &with_bom(r#"{"name":"a"}"#)),
        ("b.json", &with_bom(r#"{"name":1}"#)),
    ]);
    let actual: (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json", "-p", "b.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: b.json: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: 1 payload(s) failed validation with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_payload_on_stdin_with_a_bom() {
    let (_, actual): (String, (i32, String)) =
        run_cli_validate(NAMED, &with_bom(r#"{"name":1}"#), &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_schema_on_stdin_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("a.json", r#"{"name":1}"#)]);
    let output = output_with_stdin(
        Command::new(jsonschemars_bin())
            .current_dir(&path)
            .args(["validate", "-s", "-", "-p", "a.json"]),
        &with_bom(NAMED),
    );
    let actual: (i32, String) = (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// The error points where it does without the BOM: an editor does not show one.
#[test]
fn cli_validate_unparseable_payload_with_a_bom_reports_the_same_position() {
    let (_, actual): (String, (i32, String)) =
        run_cli_validate(r#"{"type":"object"}"#, &with_bom("{"), &[]);
    let expected: (i32, String) = (
        2,
        "error[JSRS01001] invalid-json: invalid JSON payload: EOF while parsing an object at line 1 column 1\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_schema_with_a_bom_alone_is_not_json() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", "\u{FEFF}"), ("a.json", "{}")]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS01001] invalid-json: s.json: invalid JSON Schema: EOF while parsing a value at line 1 column 0\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// `null` is refused like `5`: it does not turn the keyword off.
#[test]
fn cli_validate_schema_with_a_keyword_set_to_null_is_refused() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"type": null, "enum": null, "required": null, "$ref": null}"#,
        ),
        ("five.json", r#"{"enum": 5}"#),
        ("a.json", "1"),
    ]);
    let actual: [(i32, String, String); 2] = [
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]),
        cli_validate_args(&path, &["-s", "five.json", "-p", "a.json"]),
    ];
    let expected: [(i32, String, String); 2] = [
        (
            2,
            String::new(),
            "error[JSRS01003] invalid-keyword-value: s.json: invalid \"$ref\" value null at root: expected a string\nerror[JSRS01003] invalid-keyword-value: s.json: invalid \"enum\" value null at root: expected an array\nerror[JSRS01003] invalid-keyword-value: s.json: invalid \"required\" value null at root: expected an array of strings\nerror[JSRS01003] invalid-keyword-value: s.json: invalid \"type\" value null at root: expected a type name or an array of type names\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01003, see https://jsonschemars.com/diagnostics/jsrs01003-invalid-keyword-value\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
        ),
        (
            2,
            String::new(),
            "error[JSRS01003] invalid-keyword-value: five.json: invalid \"enum\" value 5 at root: expected an array\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01003, see https://jsonschemars.com/diagnostics/jsrs01003-invalid-keyword-value\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
        ),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_schema_with_a_raw_annotation_of_the_wrong_type_is_refused() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"readOnly": null, "$anchor": 5, "not": {"description": null}}"#,
        ),
        ("a.json", "1"),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS01003] invalid-keyword-value: s.json: invalid \"$anchor\" value 5 at root: expected a string\nerror[JSRS01003] invalid-keyword-value: s.json: invalid \"readOnly\" value null at root: expected a boolean\nerror[JSRS01003] invalid-keyword-value: s.json: invalid \"description\" value null at /not: expected a string\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01003, see https://jsonschemars.com/diagnostics/jsrs01003-invalid-keyword-value\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// A failing `const` quotes at most 128 characters of the instance, so a value failing at
/// every level of a deep instance does not write the whole subtree at each level.
#[test]
fn cli_validate_const_error_quotes_a_long_value_cut() {
    let long: String = "x".repeat(200);
    let payload: String = format!(r#"{{"a": "{long}"}}"#);
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", r#"{"const": 0}"#), ("a.json", &payload)]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        format!(
            "error[JSRS04009] const: root: value {{\"a\":\"{}... does not match const (expected: 0)\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04009, see https://jsonschemars.com/diagnostics/jsrs04009-const\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n",
            "x".repeat(122)
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_payload_with_two_boms_is_not_json() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", &with_bom(&with_bom("{}")))]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS01001] invalid-json: invalid JSON payload: expected value at line 1 column 1\nFor more information about JSRS01001, see https://jsonschemars.com/diagnostics/jsrs01001-invalid-json\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_retrieves_a_ref_file_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", &with_bom(ORDER_REFS_CUSTOMER)),
        ("customer.json", &with_bom(CUSTOMER)),
    ]);
    let actual: (i32, String) =
        cli_validate_from(&path, "order.json", r#"{"customer":{"name":7}}"#, &[]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_resource_file_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_WITH_ID),
        ("vendored-customer.json", &with_bom(CUSTOMER_WITH_ID)),
    ]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "order.json",
        r#"{"customer":{"name":7}}"#,
        &["-r", "vendored-customer.json"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /customer/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_without_schema_reads_a_named_schema_file_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", &with_bom(NAMED)),
        ("a.json", &with_bom(r#"{"$schema":"s.json","name":1}"#)),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-p", "a.json"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_yaml_schema_and_payload_with_a_bom() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.yaml",
            &with_bom("type: object\nproperties:\n  name:\n    type: string\nrequired: [name]\n"),
        ),
        ("a.yml", &with_bom("name: 7\n")),
    ]);
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.yaml", "-p", "a.yml"]);
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS04001] type: /name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_bundle_schema_and_ref_file_with_a_bom_match_the_files_without_it() {
    let (_plain_dir, plain): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (_bom_dir, bom): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", &with_bom(ORDER_REFS_CUSTOMER)),
        ("customer.json", &with_bom(CUSTOMER)),
    ]);
    let expected: (i32, String, String) = cli_bundle_from(&plain, &["-s", "order.json"]);
    assert_eq!(0, expected.0, "{}", expected.2);
    let actual: (i32, String, String) = cli_bundle_from(&bom, &["-s", "order.json"]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_input_and_ref_file_with_a_bom_match_the_files_without_it() {
    let (_plain_dir, plain): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", ORDER_REFS_CUSTOMER),
        ("customer.json", CUSTOMER),
    ]);
    let (_bom_dir, bom): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("order.json", &with_bom(ORDER_REFS_CUSTOMER)),
        ("customer.json", &with_bom(CUSTOMER)),
    ]);
    let expected: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&plain, &["order.json"], &[]);
    assert!(expected.0, "{}", expected.2);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&bom, &["order.json"], &[]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_patch_file_with_a_bom() {
    let (_plain_dir, plain): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("basket.json", BASKET),
        ("patch.json", r#"{"Veg":{"rename":"Vegetable"}}"#),
    ]);
    let (_bom_dir, bom): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("basket.json", BASKET),
        ("patch.json", &with_bom(r#"{"Veg":{"rename":"Vegetable"}}"#)),
    ]);
    let args: [&str; 2] = ["--cgs-patch", "patch.json"];
    let expected: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&plain, &["basket.json"], &args);
    assert!(expected.0, "{}", expected.2);
    let actual: (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&bom, &["basket.json"], &args);
    assert_eq!(expected, actual);
}

// --- CLI: OpenAPI input (`--jss-input-format openapi`, `--jss-openapi-schema`) ---

const PETSTORE_30: &str = r##"{"openapi":"3.0.3","info":{"title":"Petstore","version":"1.0.0"},"paths":{},"components":{"schemas":{"Pet":{"type":"object","required":["name"],"properties":{"name":{"type":"string"},"tag":{"type":"string","nullable":true},"owner":{"$ref":"#/components/schemas/Owner"}}},"Owner":{"type":"object","properties":{"name":{"type":"string"}}}}}}"##;

const PETSTORE_YAML: &str = "openapi: 3.1.0\ninfo: {title: Petstore, version: 1.0.0}\ncomponents:\n  schemas:\n    Pet:\n      type: object\n      required: [age]\n      properties:\n        age: {type: integer, exclusiveMinimum: 0}\n";

#[test]
fn cli_validate_openapi_component_accepts_a_null_nullable_property() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETSTORE_30,
        r#"{"name":"Rex","tag":null,"owner":{"name":"Ann"}}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_component_rejects_an_invalid_instance() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETSTORE_30,
        r#"{"tag":5}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04006] required: root: missing required property \"name\"\nerror[JSRS04001] type: /tag: expected one of [null, string], got number\nerror[JSRS08008] payloads-invalid: validation failed with 2 error(s)\nFor more information about JSRS04006, see https://jsonschemars.com/diagnostics/jsrs04006-required\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_unknown_component_is_an_ingestion_error() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        PETSTORE_30,
        "{}",
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Cat",
        ],
    );
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01015] openapi-unknown-schema: {path}: no schema \"Cat\" in \"components/schemas\"\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01015, see https://jsonschemars.com/diagnostics/jsrs01015-openapi-unknown-schema\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_input_rejects_a_json_schema_document() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"type":"string"}"#,
        r#""ok""#,
        &["--jss-input-format", "openapi"],
    );
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01012] openapi-missing-version: {path}: not an OpenAPI 3.x document: no string \"openapi\" field\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01012, see https://jsonschemars.com/diagnostics/jsrs01012-openapi-missing-version\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
        ),
    );
    assert_eq!(expected, actual);
}

const PETSTORE_OPERATIONS: &str = r#"{"openapi":"3.0.3","components":{"schemas":{"Pet":{"type":"object","properties":{"id":{"type":"integer"}}}}},"paths":{"/pets":{"post":{"operationId":"createPet","requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{"name":{"type":"string"}}}}}}}}}}"#;

#[test]
fn cli_generate_openapi_operation_schemas_are_ignored_by_default() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.json", PETSTORE_OPERATIONS)]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["petstore.json"],
        &["--jss-input-format", "openapi"],
    );
    let rust: String = files.get("petstore.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, bool, String) = (true, true, false, String::new());
    let actual: (bool, bool, bool, String) = (
        success,
        rust.contains("pub struct Pet {"),
        rust.contains("pub struct CreatePetRequest {"),
        stderr,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_operation_schemas_included_emits_a_struct_per_body() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.json", PETSTORE_OPERATIONS)]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["petstore.json"],
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-operation-schemas",
            "included",
        ],
    );
    let rust: String = files.get("petstore.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, bool, String) = (true, true, true, String::new());
    let actual: (bool, bool, bool, String) = (
        success,
        rust.contains("pub struct Pet {"),
        rust.contains("pub struct CreatePetRequest {"),
        stderr,
    );
    assert_eq!(expected, actual);
}

const PETSTORE_OPERATION_REFERENCES: &str = r##"{"openapi":"3.1.0","components":{"requestBodies":{"NewPet":{"content":{"application/json":{"schema":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}}}}},"paths":{"/pets":{"post":{"operationId":"createPet","requestBody":{"$ref":"#/components/requestBodies/NewPet"},"responses":{"201":{"description":"created","headers":{"X-Rate-Limit":{"schema":{"type":"object","properties":{"remaining":{"type":"integer"}},"required":["remaining"]}}}}},"callbacks":{"onAdded":{"{$url}":{"post":{"operationId":"petAdded","requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}}}}}}}}}}},"webhooks":{"newPet":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{"tag":{"type":"string"}},"required":["tag"]}}}}}}}}"##;

#[test]
fn cli_generate_openapi_operation_schemas_read_references_headers_callbacks_and_webhooks() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.json", PETSTORE_OPERATION_REFERENCES)]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["petstore.json"],
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-operation-schemas",
            "included",
        ],
    );
    let rust: String = files.get("petstore.rs").cloned().unwrap_or_default();
    let expected: (bool, [bool; 4], String) = (true, [true; 4], String::new());
    let actual: (bool, [bool; 4], String) = (
        success,
        [
            "pub struct CreatePetRequest {",
            "pub struct CreatePetResponse201HeaderXRateLimit {",
            "pub struct PetAddedRequest {",
            "pub struct NewPetPostRequest {",
        ]
        .map(|item| rust.contains(item)),
        stderr,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_operation_schemas_requires_input_format() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETSTORE_OPERATIONS,
        "{}",
        &["--jss-openapi-operation-schemas", "included"],
    );
    let expected: i32 = 2;
    assert_eq!(expected, actual.0);
}

#[test]
fn cli_validate_openapi_operation_schema_rejects_an_invalid_body() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        PETSTORE_OPERATIONS,
        r#"{"name":5}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-operation-schemas",
            "included",
            "--jss-openapi-schema",
            "CreatePetRequest",
        ],
    );
    let expected: i32 = 1;
    assert_eq!(expected, actual.0);
}

/// A 3.0 YAML document with a nullable `tag`, for the README's commands.
const README_PETSTORE_YAML: &str = "openapi: 3.0.3\ninfo: {title: Petstore, version: 1.0.0}\npaths: {}\ncomponents:\n  schemas:\n    Pet:\n      type: object\n      properties:\n        tag: {type: string, nullable: true}\n";

#[test]
fn cli_readme_openapi_commands_run_as_written() {
    // The README's two commands (datamodel-code-generator's `--input-file-type openapi`).
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("petstore.yaml", README_PETSTORE_YAML),
        ("pet.json", r#"{"tag":null}"#),
    ]);
    let run = |args: &[&str]| -> bool {
        Command::new(jsonschemars_bin())
            .current_dir(&path)
            .args(args)
            .output()
            .expect("run jsonschemars")
            .status
            .success()
    };
    let expected: (bool, bool, bool) = (true, true, true);
    let generated: bool = run(&[
        "generate",
        "rust",
        "-o",
        "src/generated",
        "petstore.yaml",
        "--jss-input-format",
        "openapi",
    ]);
    let rust: String =
        fs::read_to_string(path.join("src/generated/petstore.rs")).unwrap_or_default();
    let validated: bool = run(&[
        "validate",
        "-s",
        "petstore.yaml",
        "-p",
        "pet.json",
        "--jss-input-format",
        "openapi",
        "--jss-openapi-schema",
        "Pet",
    ]);
    let actual: (bool, bool, bool) = (generated, rust.contains("pub struct Pet"), validated);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_schema_requires_input_format() {
    let (_path, actual): (String, (i32, String)) =
        run_cli_validate(PETSTORE_30, "{}", &["--jss-openapi-schema", "Pet"]);
    let expected: i32 = 2;
    assert_eq!(expected, actual.0);
}

#[test]
fn cli_validate_openapi_31_yaml_component_rejects_a_value_at_the_exclusive_minimum() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.yaml", PETSTORE_YAML)]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "petstore.yaml",
        r#"{"age":0}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04012] exclusive-minimum: /age: value 0 is not above exclusiveMinimum 0\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04012, see https://jsonschemars.com/diagnostics/jsrs04012-exclusive-minimum\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_emits_a_struct_per_component() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.json", PETSTORE_30)]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["petstore.json"],
        &["--jss-input-format", "openapi"],
    );
    let rust: String = files.get("petstore.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, bool, bool, String) = (true, true, true, true, String::new());
    let actual: (bool, bool, bool, bool, String) = (
        success,
        rust.contains("pub struct Pet {"),
        rust.contains("pub struct Owner {"),
        rust.contains("pub tag: json_schema_rs::Nullable<String>,"),
        stderr,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_30_nullable_root_properties_and_components() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[(
        "api.json",
        r##"{"openapi":"3.0.3","components":{"schemas":{"Pet":{"type":"object","nullable":true,"required":["name","kind"],"properties":{"name":{"type":"string","nullable":true},"age":{"type":"integer","nullable":true},"kind":{"type":"string","enum":["cat","dog"],"nullable":true},"color":{"type":"string","enum":["red",null],"nullable":true},"note":{"nullable":true},"owner":{"$ref":"#/components/schemas/Owner"},"nick":{"$ref":"#/components/schemas/Nick"},"loose":{"$ref":"#/components/schemas/Loose"}}},"Owner":{"type":"object","nullable":true,"properties":{"name":{"type":"string"}}},"Nick":{"type":"string","nullable":true},"Loose":{"nullable":true,"properties":{"id":{"type":"string"}}}}}}"##,
    )]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["api.json"],
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: (bool, String, String) = (
        true,
        r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use json_schema_rs_macro::{Deserialize, ToJsonSchema};
use std::collections::BTreeMap;

fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
pub enum Color {
    #[serde(rename = "red")]
    Red,
}

json_schema_rs::string_enum!(Color);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Cat,
    Dog,
}

json_schema_rs::string_enum!(Kind);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Loose {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Owner {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToJsonSchema)]
pub struct Pet {
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub age: json_schema_rs::Nullable<i64>,
    #[serde(default, skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub color: json_schema_rs::Nullable<Color>,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loose: Option<Loose>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[json_schema(required)]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub nick: json_schema_rs::Nullable<String>,
    #[serde(default, deserialize_with = "deserialize_some", skip_serializing_if = "Option::is_none")]
    pub note: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "json_schema_rs::Nullable::is_absent")]
    pub owner: json_schema_rs::Nullable<Owner>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

pub type Root = Option<Pet>;

"#
            .to_string(),
        String::new(),
    );
    let actual: (bool, String, String) = (
        success,
        files.get("api.rs").cloned().unwrap_or_default(),
        stderr,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_referenced_file_stays_json_schema() {
    // The referenced file has an `openapi` field but no components: read as OpenAPI it would
    // fail.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "api.json",
            r#"{"openapi":"3.1.0","components":{"schemas":{"Pet":{"type":"object","properties":{"owner":{"$ref":"owner.json"}}}}}}"#,
        ),
        (
            "owner.json",
            r#"{"openapi":"3.1.0","title":"Owner","type":"object","properties":{"name":{"type":"string"}}}"#,
        ),
    ]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["api.json"], &["--jss-input-format", "openapi"]);
    let rust: String = files.get("api.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, String) = (true, true, String::new());
    let actual: (bool, bool, String) = (success, rust.contains("pub struct Owner {"), stderr);
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_resource_stays_json_schema() {
    // The resource has an `openapi` field but no components: read as OpenAPI it would fail.
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "api.json",
            r#"{"openapi":"3.1.0","components":{"schemas":{"Pet":{"type":"object","properties":{"owner":{"$ref":"owner.json"}}}}}}"#,
        ),
        (
            "owner.json",
            r#"{"openapi":"3.1.0","type":"object","properties":{"name":{"type":"string"}}}"#,
        ),
    ]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "api.json",
        r#"{"owner":{"name":5}}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
            "--resource",
            "owner.json",
        ],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /owner/name: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_openapi_without_schema_is_an_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("petstore.json", PETSTORE_30),
        ("a.json", r#"{"$schema":"petstore.json"}"#),
    ]);
    let actual: (i32, String, String) =
        cli_validate_args(&path, &["-p", "a.json", "--jss-input-format", "openapi"]);
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08001] usage: --jss-input-format openapi needs --schema: the OpenAPI document to validate against\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

/// A YAML `OpenAPI` 3.0 document whose `Pet.owner` refers to `Owner` through its own file name.
const OWN_FILE_YAML: &str = "openapi: 3.0.3\ninfo: {title: Petstore, version: 1.0.0}\ncomponents:\n  schemas:\n    Owner: {type: string}\n    Pet:\n      type: object\n      properties:\n        owner: {$ref: 'petstore.yaml#/components/schemas/Owner'}\n";

#[test]
fn cli_validate_openapi_yaml_own_file_ref_is_local() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("petstore.yaml", OWN_FILE_YAML)]);
    let actual: (i32, String) = cli_validate_from(
        &path,
        "petstore.yaml",
        r#"{"owner":5}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: /owner: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n"
            .to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_openapi_json_own_file_ref_is_local() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[(
        "api.json",
        r#"{"openapi":"3.1.0","components":{"schemas":{"Owner":{"type":"object","properties":{"name":{"type":"string"}}},"Pet":{"type":"object","properties":{"owner":{"$ref":"api.json#/components/schemas/Owner"}}}}}}"#,
    )]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) =
        cli_generate_from(&path, &["api.json"], &["--jss-input-format", "openapi"]);
    let rust: String = files.get("api.rs").cloned().unwrap_or_default();
    let expected: (bool, bool, String) = (true, true, String::new());
    let actual: (bool, bool, String) =
        (success, rust.contains("pub owner: Option<Owner>,"), stderr);
    assert_eq!(expected, actual, "{rust}");
}

/// A 3.0 document whose `Pet.owner` is `nullable` beside a `$ref`.
const NULLABLE_REF_30: &str = r##"{"openapi":"3.0.3","components":{"schemas":{"Owner":{"type":"object"},"Pet":{"type":"object","properties":{"owner":{"$ref":"#/components/schemas/Owner","nullable":true}}}}}}"##;

#[test]
fn cli_validate_openapi_nullable_ref_rejects_null_by_default() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        NULLABLE_REF_30,
        r#"{"owner":null}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
        ],
    );
    let expected: i32 = 1;
    assert_eq!(expected, actual.0);
}

#[test]
fn cli_validate_openapi_nullable_ref_allows_null_with_the_flag() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        NULLABLE_REF_30,
        r#"{"owner":null}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
            "--jss-openapi-nullable-ref",
            "allows-null",
        ],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

/// A 3.0 document whose `Pet.name` is `nullable` beside a `$ref` to a component that is `nullable`
/// itself, but whose `allOf` rejects `null`.
const NULLABLE_REF_TO_ALL_OF_30: &str = r##"{"openapi":"3.0.3","components":{"schemas":{"Name":{"type":"string","nullable":true,"allOf":[{"type":"string"}]},"Pet":{"type":"object","properties":{"name":{"$ref":"#/components/schemas/Name","nullable":true}},"required":["name"]}}}}"##;

#[test]
fn cli_validate_openapi_nullable_ref_allows_null_where_the_component_does_not() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        NULLABLE_REF_TO_ALL_OF_30,
        r#"{"name":null}"#,
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
            "--jss-openapi-nullable-ref",
            "allows-null",
        ],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

/// A 3.0 document whose `Pet.home` and `Pet.work` are `nullable` beside a `$ref` to `Address`, which
/// allows `null` itself and whose `allOf` holds a `$ref` to [`NULLABLE_BASE_30`].
const NULLABLE_REF_ACROSS_FILES_30: &str = r##"{"openapi":"3.0.3","components":{"schemas":{"Address":{"type":"object","nullable":true,"allOf":[{"$ref":"common.json#/components/schemas/Base"},{"properties":{"zip":{"type":"string"}}}]},"Pet":{"type":"object","required":["home"],"properties":{"home":{"$ref":"#/components/schemas/Address","nullable":true},"work":{"$ref":"#/components/schemas/Address","nullable":true}}}}}}"##;

/// The `common.json` that [`NULLABLE_REF_ACROSS_FILES_30`] refers to.
const NULLABLE_BASE_30: &str = r#"{"openapi":"3.0.3","components":{"schemas":{"Base":{"type":"object","nullable":true,"properties":{"id":{"type":"string"}}}}}}"#;

#[test]
fn cli_generate_openapi_nullable_ref_to_a_nullable_component_across_files_is_one_option() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("api.json", NULLABLE_REF_ACROSS_FILES_30),
        ("common.json", NULLABLE_BASE_30),
    ]);
    let (success, files, stderr): (bool, BTreeMap<String, String>, String) = cli_generate_from(
        &path,
        &["api.json"],
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-nullable-ref",
            "allows-null",
        ],
    );
    let rust: String = files.get("api.rs").cloned().unwrap_or_default();
    let fields: Vec<&str> = rust
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("pub home:") || line.starts_with("pub work:"))
        .collect();
    let expected: (bool, Vec<&str>, &str) = (
        true,
        vec![
            "pub home: Option<Address>,",
            "pub work: json_schema_rs::Nullable<Address>,",
        ],
        "",
    );
    let actual: (bool, Vec<&str>, &str) = (success, fields, &stderr);
    assert_eq!(expected, actual, "{rust}");
}

#[test]
fn cli_validate_openapi_nullable_ref_requires_input_format() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        NULLABLE_REF_30,
        "{}",
        &["--jss-openapi-nullable-ref", "allows-null"],
    );
    let expected: i32 = 2;
    assert_eq!(expected, actual.0);
}

#[test]
fn cli_validate_strict_openapi_accepts_a_discriminator() {
    let (_path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"openapi":"3.0.3","components":{"schemas":{"Cat":{"type":"object"},"Pet":{"type":"object","discriminator":{"propertyName":"kind","mapping":{"cat":"Cat"}},"example":{"kind":"cat"},"x-internal":true}}}}"#,
        "{}",
        &[
            "--jss-input-format",
            "openapi",
            "--jss-openapi-schema",
            "Pet",
            "--jss-disallow-unknown-fields",
        ],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

/// The `file:` URI of `path` (absolute), as another tool would print it.
fn uri_of(path: &Path) -> String {
    json_schema_rs::file_uri(path).expect("an absolute UTF-8 path has a file: URI")
}

/// Runs `jsonschemars <args>` from `cwd` with no stdin; returns its exit code, stdout and stderr.
fn cli_run(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stdout).expect("utf8 stdout"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

/// An order whose `customer` is the sibling file `customer.json`, with a payload missing the
/// customer's name.
const ORDER_FILES: [(&str, &str); 3] = [
    (
        "order.json",
        r#"{"title":"Order","type":"object","properties":{"customer":{"$ref":"customer.json"}},"required":["customer"]}"#,
    ),
    (
        "customer.json",
        r#"{"title":"Customer","type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#,
    ),
    ("bad.json", r#"{"customer":{}}"#),
];

#[test]
fn cli_file_uri_schema_validates_like_its_path() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&ORDER_FILES);
    let schema: PathBuf = dir.join("order.json");
    let args = |schema: &str| -> (i32, String, String) {
        cli_run(
            &dir,
            &[
                "validate", "-s", schema, "-p", "bad.json", "--output", "verbose",
            ],
        )
    };
    let expected: (i32, String, String) = args(schema.to_str().unwrap());
    let actual: (i32, String, String) = args(&uri_of(&schema));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_schema_resolves_its_ids_like_its_path() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "root.json",
            r##"{"$id":"sub/root.json","type":"object","properties":{"a":{"$ref":"item.json"},"b":{"$ref":"#/$defs/inner"}},"$defs":{"inner":{"$id":"inner/x.json","$ref":"../item.json"}}}"##,
        ),
        ("item.json", r#"{"type":"string"}"#),
        ("sub/item.json", r#"{"type":"integer"}"#),
        ("payload.json", r#"{"a":"text","b":"text"}"#),
    ]);
    let schema: PathBuf = dir.join("root.json");
    let args = |schema: &str| -> (i32, String, String) {
        cli_run(
            &dir,
            &[
                "validate",
                "-s",
                schema,
                "-p",
                "payload.json",
                "--output",
                "verbose",
            ],
        )
    };
    let expected: (i32, String, String) = args(schema.to_str().unwrap());
    let actual: (i32, String, String) = args(&uri_of(&schema));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_schema_decodes_a_percent_encoded_space() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("my dir/s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let uri: String = uri_of(&dir.join("my dir").join("s.json"));
    let actual: (bool, (i32, String, String)) = (
        uri.contains("my%20dir"),
        cli_run(&dir, &["validate", "-s", &uri, "-p", "a.json"]),
    );
    let expected: (bool, (i32, String, String)) = (true, (0, String::new(), String::new()));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_schema_accepts_the_localhost_authority() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":1}"#)]);
    let uri: String = uri_of(&dir.join("s.json")).replacen("file://", "file://localhost", 1);
    let expected: (i32, String, String) =
        cli_run(&dir, &["validate", "-s", "s.json", "-p", "a.json"]);
    let actual: (i32, String, String) = cli_run(&dir, &["validate", "-s", &uri, "-p", "a.json"]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_yaml_schema_is_read_as_yaml() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.yaml", "type: object\nrequired: [name]\n"),
        ("a.json", "{}"),
    ]);
    let schema: PathBuf = dir.join("s.yaml");
    let expected: (i32, String, String) = cli_run(
        &dir,
        &["validate", "-s", schema.to_str().unwrap(), "-p", "a.json"],
    );
    let actual: (i32, String, String) =
        cli_run(&dir, &["validate", "-s", &uri_of(&schema), "-p", "a.json"]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_openapi_document_reaches_itself_by_file_name() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "api.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      type: object\n      properties:\n        tag:\n          $ref: 'api.yaml#/components/schemas/Tag'\n    Tag:\n      type: string\n",
        ),
        ("a.json", r#"{"tag":1}"#),
    ]);
    let schema: PathBuf = dir.join("api.yaml");
    let args = |schema: &str| -> (i32, String, String) {
        cli_run(
            &dir,
            &[
                "validate",
                "-s",
                schema,
                "-p",
                "a.json",
                "--jss-input-format",
                "openapi",
                "--jss-openapi-schema",
                "Pet",
            ],
        )
    };
    let expected: (i32, String, String) = args(schema.to_str().unwrap());
    let actual: (i32, String, String) = args(&uri_of(&schema));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_payload_is_read() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.yaml", "name: 1\n")]);
    let payload: PathBuf = dir.join("a.yaml");
    let expected: (i32, String, String) = cli_run(
        &dir,
        &["validate", "-s", "s.json", "-p", payload.to_str().unwrap()],
    );
    let actual: (i32, String, String) =
        cli_run(&dir, &["validate", "-s", "s.json", "-p", &uri_of(&payload)]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_payload_without_schema_resolves_its_schema_like_its_path() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"$schema":"s.json","name":1}"#),
    ]);
    let payload: PathBuf = dir.join("a.json");
    let expected: (i32, String, String) =
        cli_run(&dir, &["validate", "-p", payload.to_str().unwrap()]);
    let actual: (i32, String, String) = cli_run(&dir, &["validate", "-p", &uri_of(&payload)]);
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_resource_is_reached_by_its_id() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"properties":{"customer":{"$ref":"https://example.com/customer.json"}}}"#,
        ),
        (
            "customer.json",
            r#"{"$id":"https://example.com/customer.json","required":["name"]}"#,
        ),
        ("a.json", r#"{"customer":{"name":"a"}}"#),
    ]);
    let actual: (i32, String, String) = cli_run(
        &dir,
        &[
            "validate",
            "-s",
            "s.json",
            "-r",
            &uri_of(&dir.join("customer.json")),
            "-p",
            "a.json",
        ],
    );
    let expected: (i32, String, String) = (0, String::new(), String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_messages_file_is_read() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", AGE),
        ("a.json", r#"{"age":15}"#),
        ("messages.json", r#"{"AboveMaximum":"too old: {actual}"}"#),
    ]);
    let messages: PathBuf = dir.join("messages.json");
    let args = |messages: &str| -> (i32, String, String) {
        cli_run(
            &dir,
            &[
                "validate",
                "-s",
                "s.json",
                "-p",
                "a.json",
                "--messages",
                messages,
            ],
        )
    };
    let expected: (i32, String, String) = args(messages.to_str().unwrap());
    let actual: (i32, String, String) = args(&uri_of(&messages));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_file_root_lets_a_ref_read_files_under_it() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&ORDER_FILES);
    let elsewhere = tempfile::tempdir().expect("temp cwd");
    let actual: (i32, String, String) = cli_run(
        elsewhere.path(),
        &[
            "validate",
            "-s",
            dir.join("order.json").to_str().unwrap(),
            "-p",
            dir.join("bad.json").to_str().unwrap(),
            "--file-root",
            &uri_of(&dir),
            "--output",
            "flag",
        ],
    );
    let expected: (i32, String, String) = (
        1,
        "{\n  \"valid\": false\n}\n".to_string(),
        "error[JSRS08008] payloads-invalid: validation failed\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[cfg(feature = "http")]
#[test]
fn cli_file_uri_cacert_is_read() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", NAMED),
        ("a.json", r#"{"name":"a"}"#),
        ("ca.pem", "not a certificate"),
    ]);
    let actual: (i32, String, String) = cli_run(
        &dir,
        &[
            "validate",
            "-s",
            "s.json",
            "-p",
            "a.json",
            "--allow-remote-refs",
            "--cacert",
            &uri_of(&dir.join("ca.pem")),
        ],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        format!(
            "error[JSRS08002] invalid-option-value: --cacert {} holds no certificate\nFor more information about JSRS08002, see https://jsonschemars.com/diagnostics/jsrs08002-invalid-option-value\n",
            dir.join("ca.pem").display()
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_bundle_schema_resource_and_output() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"properties":{"customer":{"$ref":"https://example.com/customer.json"},"order":{"$ref":"order.json"}}}"#,
        ),
        (
            "customer.json",
            r#"{"$id":"https://example.com/customer.json","required":["name"]}"#,
        ),
        (ORDER_FILES[0].0, ORDER_FILES[0].1),
        (ORDER_FILES[1].0, ORDER_FILES[1].1),
    ]);
    let run = |schema: &str, resource: &str, output: &str| -> (i32, String, String, String) {
        let (code, stdout, stderr): (i32, String, String) = cli_run(
            &dir,
            &["bundle", "-s", schema, "-r", resource, "-o", output],
        );
        let written: String = fs::read_to_string(dir.join("out.json")).unwrap_or_default();
        let _ = fs::remove_file(dir.join("out.json"));
        (code, stdout, stderr, written)
    };
    let expected: (i32, String, String, String) = run(
        dir.join("s.json").to_str().unwrap(),
        dir.join("customer.json").to_str().unwrap(),
        dir.join("out.json").to_str().unwrap(),
    );
    let actual: (i32, String, String, String) = run(
        &uri_of(&dir.join("s.json")),
        &uri_of(&dir.join("customer.json")),
        &uri_of(&dir.join("out.json")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_transforms_take_the_schema_as_a_positional_argument() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&ORDER_FILES);
    let schema: PathBuf = dir.join("order.json");
    let run = |schema: &str| -> Vec<(i32, String, String)> {
        ["bundle", "dereference", "canonicalize"]
            .iter()
            .map(|command| cli_run(&dir, &[command, schema]))
            .collect()
    };
    let expected: Vec<(i32, String, String)> = run(schema.to_str().unwrap());
    let actual: Vec<(i32, String, String)> = run(&uri_of(&schema));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_dereference_and_canonicalize_read_the_schema_flag() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&ORDER_FILES);
    let schema: PathBuf = dir.join("order.json");
    let run = |schema: &str| -> Vec<(i32, String, String)> {
        ["dereference", "canonicalize"]
            .iter()
            .map(|command| cli_run(&dir, &[command, "-s", schema]))
            .collect()
    };
    let expected: Vec<(i32, String, String)> = run(schema.to_str().unwrap());
    let actual: Vec<(i32, String, String)> = run(&uri_of(&schema));
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_generate_inputs_output_and_patch() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("basket.json", BASKET),
        ("more/order.json", ORDER_FILES[0].1),
        ("more/customer.json", ORDER_FILES[1].1),
        ("patch.json", r#"{"Veg":{"rename":"Vegetable"}}"#),
    ]);
    let run = |path: &dyn Fn(&Path) -> String| -> (i32, String, String, Vec<(String, String)>) {
        let out = tempfile::tempdir().expect("temp out dir");
        let out_path: PathBuf = out.path().canonicalize().expect("canonical out dir");
        let (code, stdout, stderr): (i32, String, String) = cli_run(
            &dir,
            &[
                "generate",
                "rust",
                "-o",
                &path(&out_path),
                "--cgs-patch",
                &path(&dir.join("patch.json")),
                &path(&dir.join("basket.json")),
                &path(&dir.join("more")),
            ],
        );
        let mut files: Vec<(String, String)> = walkdir_files(&out_path);
        files.sort();
        (code, stdout, stderr, files)
    };
    let expected: (i32, String, String, Vec<(String, String)>) =
        run(&|path: &Path| path.to_str().unwrap().to_string());
    let actual: (i32, String, String, Vec<(String, String)>) = run(&|path: &Path| uri_of(path));
    assert_eq!(expected, actual);
}

/// Runs `validate -s <schema> -p a.json` in a directory holding `s.json` and `a.json`; returns
/// the exit code and stderr.
fn cli_validate_schema_arg(schema: &str) -> (i32, String) {
    let (_dir, dir): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", NAMED), ("a.json", r#"{"name":"a"}"#)]);
    let (code, _stdout, stderr): (i32, String, String) =
        cli_run(&dir, &["validate", "-s", schema, "-p", "a.json"]);
    (code, stderr)
}

#[test]
fn cli_file_uri_with_a_relative_path_is_refused() {
    let expected: (i32, String) = (
        2,
        "error[JSRS08001] usage: invalid value 'file:s.json' for '--schema <FILE>': the file: URI holds a relative path; write file:///absolute/path or a plain path\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n".to_string(),
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:s.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_naming_another_host_is_refused() {
    let expected: (i32, String) = (
        2,
        "error[JSRS08001] usage: invalid value 'file://example.com/s.json' for '--schema <FILE>': the file: URI names no local file: it names the host \"example.com\"; only local files are read\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n".to_string(),
    );
    let actual: (i32, String) = cli_validate_schema_arg("file://example.com/s.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_http_uri_argument_is_refused() {
    let expected: (i32, String) = (
        2,
        "error[JSRS08001] usage: invalid value 'https://example.com/s.json' for '--schema <FILE>': only local files are read here, not https: URIs; give a path or a file: URI\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n".to_string(),
    );
    let actual: (i32, String) = cli_validate_schema_arg("https://example.com/s.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_http_uri_payload_is_refused() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("s.json", NAMED)]);
    let actual: (i32, String, String) = cli_run(
        &dir,
        &[
            "validate",
            "-s",
            "s.json",
            "-p",
            "http://example.com/a.json",
        ],
    );
    let expected: (i32, String, String) = (
        2,
        String::new(),
        "error[JSRS08001] usage: invalid value 'http://example.com/a.json' for '--payload <FILE>': only local files are read here, not http: URIs; give a path or a file: URI\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n".to_string(),
    );
    assert_eq!(expected, actual);
}

/// `validate -s <schema>`'s stderr line for a refused `--schema` value.
fn refused_schema(schema: &str, reason: &str) -> (i32, String) {
    (
        2,
        format!(
            "error[JSRS08001] usage: invalid value '{schema}' for '--schema <FILE>': {reason}\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n"
        ),
    )
}

#[test]
fn cli_file_uri_with_an_encoded_slash_is_refused() {
    let expected: (i32, String) = refused_schema(
        "file:///d%2Fe/s.json",
        "the file: URI names no local file: its path encodes a path separator (%2F) inside a segment, which no file name holds",
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:///d%2Fe/s.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_with_a_query_is_refused() {
    let expected: (i32, String) = refused_schema(
        "file:///s.json?q=1",
        "the file: URI has a query or fragment, which no file has; percent-encode a ? or # in the file name (%3F, %23)",
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:///s.json?q=1");
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_with_a_fragment_is_refused() {
    let expected: (i32, String) = refused_schema(
        "file:///s.json#frag",
        "the file: URI has a query or fragment, which no file has; percent-encode a ? or # in the file name (%3F, %23)",
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:///s.json#frag");
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_with_a_path_that_is_not_utf8_is_refused() {
    let expected: (i32, String) = refused_schema(
        "file:///a%FF.json",
        "the file: URI names no local file: its decoded path is not UTF-8",
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:///a%FF.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_file_uri_with_a_bad_percent_escape_is_refused() {
    let expected: (i32, String) = refused_schema(
        "file:///a%ZZ.json",
        "the file: URI names no local file: it is not a URI: invalid percent-encoded octet at index 9",
    );
    let actual: (i32, String) = cli_validate_schema_arg("file:///a%ZZ.json");
    assert_eq!(expected, actual);
}

#[test]
fn cli_ref_to_a_file_uri_with_an_encoded_slash_is_refused() {
    let (_dir, dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("d/e.json", r#"{"type":"string"}"#),
        ("a.json", r#""text""#),
    ]);
    let schema: String = format!(r#"{{"$ref":"{}/d%2Fe.json"}}"#, uri_of(&dir));
    fs::write(dir.join("s.json"), schema).expect("write schema");
    let actual: (i32, String, String) =
        cli_run(&dir, &["validate", "-s", "s.json", "-p", "a.json"]);
    let uri: String = format!("{}/d%2Fe.json", uri_of(&dir));
    let expected: (i32, String, String) = (
        2,
        String::new(),
        format!(
            "error[JSRS06013] unresolvable-ref: schema: $ref \"{uri}\" at root (\"{uri}\") does not resolve: could not retrieve \"{uri}\": its path encodes a path separator (%2F) inside a segment, which no file name holds\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06013, see https://jsonschemars.com/diagnostics/jsrs06013-unresolvable-ref\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n"
        ),
    );
    assert_eq!(expected, actual);
}

// --- CLI: generate json-schema ---

/// The website's reverse examples, relative to the repository root.
const REVERSE_EXAMPLES: [&str; 6] = [
    "basic",
    "collections",
    "enums",
    "nested",
    "optional",
    "validation",
];

/// The repository root (this crate's parent).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits in the repository")
        .to_path_buf()
}

/// Runs `jsonschemars generate json-schema` with `args` in `dir`: exit code, stdout, stderr.
fn cli_reverse(dir: &Path, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut command: Command = Command::new(jsonschemars_bin());
    command
        .current_dir(dir)
        .args(["generate", "json-schema"])
        .args(args);
    let output: std::process::Output = match stdin {
        Some(text) => output_with_stdin(&mut command, text),
        None => command.output().expect("run jsonschemars"),
    };
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stdout).expect("utf-8 stdout"),
        String::from_utf8(output.stderr).expect("utf-8 stderr"),
    )
}

/// `--rcgs-dialect`'s name for a dialect key of the examples' schema files.
fn rcgs_dialect(key: &str) -> String {
    key.to_ascii_lowercase().replace(' ', "-")
}

/// Each example's committed schema or errors, in every dialect its file holds, is what the binary
/// prints for the example's Rust file.
#[test]
fn cli_generate_json_schema_prints_each_website_examples_committed_schema() {
    let root: PathBuf = repo_root();
    for example in REVERSE_EXAMPLES {
        let committed: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(
                root.join(format!("json_schema_rs_website/reverse/{example}.json")),
            )
            .expect("reads the schema file"),
        )
        .expect("parses the schema file");
        let dialects = committed["dialects"]
            .as_object()
            .expect("a dialects object");
        assert_eq!(12, dialects.len(), "{example}");
        let source: String = format!("json_schema_rs_website/reverse/{example}.rs");
        for (key, generated) in dialects {
            let dialect: String = rcgs_dialect(key);
            let actual: (i32, String, String) =
                cli_reverse(&root, &[&source, "--rcgs-dialect", &dialect], None);
            // A dialect that cannot write the example (drafts 0 and 1 have no `uniqueItems`) holds
            // its errors in place of the schema.
            let expected: (i32, String, String) = match generated["errors"].as_array() {
                Some(errors) => {
                    let reported: bool = errors.iter().all(|error: &serde_json::Value| {
                        actual.2.contains(error.as_str().expect("an error text"))
                    });
                    assert!(reported, "{example} {key}: {}", actual.2);
                    (1, String::new(), actual.2.clone())
                }
                None => (
                    0,
                    serde_json::to_string_pretty(&generated["schema"]).expect("serializes") + "\n",
                    String::new(),
                ),
            };
            assert_eq!(expected, actual, "{example} {key}");
        }
    }
}

/// With no `--rcgs-dialect`, the schema is the 2020-12 one (the plan's "done when").
#[test]
fn cli_generate_json_schema_defaults_to_2020_12() {
    let root: PathBuf = repo_root();
    let committed: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("json_schema_rs_website/reverse/enums.json"))
            .expect("reads the schema file"),
    )
    .expect("parses the schema file");
    let schema: String = serde_json::to_string_pretty(&committed["dialects"]["2020-12"]["schema"])
        .expect("serializes")
        + "\n";
    let expected: (i32, String, String) = (0, schema, String::new());
    let actual: (i32, String, String) =
        cli_reverse(&root, &["json_schema_rs_website/reverse/enums.rs"], None);
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_json_schema_reads_stdin() {
    let root: PathBuf = repo_root();
    let text: String = fs::read_to_string(root.join("json_schema_rs_website/reverse/basic.rs"))
        .expect("reads the example");
    let expected: (i32, String, String) =
        cli_reverse(&root, &["json_schema_rs_website/reverse/basic.rs"], None);
    let actual: (i32, String, String) = cli_reverse(&root, &["-"], Some(&text));
    assert_eq!(expected, actual);
    assert_eq!(0, actual.0, "{actual:?}");
}

/// Two derived types: the first is the root unless `--root` names another, generic ones too.
#[test]
fn cli_generate_json_schema_root_picks_the_type() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    let text: &str = "#[derive(ToJsonSchema)]\nstruct A(u8);\n\n\
                      #[derive(ToJsonSchema)]\nstruct B(bool);\n\n\
                      #[derive(ToJsonSchema)]\nstruct Page<T>(Vec<T>);\n";
    let schema = |body: &str| -> String {
        format!(
            "{{\n  \"$schema\": \"https://json-schema.org/draft/2020-12/schema\",\n{body}\n}}\n"
        )
    };
    let cases: [(&[&str], String); 3] = [
        (
            &["-"],
            schema("  \"maximum\": 255,\n  \"minimum\": 0,\n  \"type\": \"integer\""),
        ),
        (&["-", "--root", "B"], schema("  \"type\": \"boolean\"")),
        (
            &["-", "--root", "Page<bool>"],
            schema("  \"items\": {\n    \"type\": \"boolean\"\n  },\n  \"type\": \"array\""),
        ),
    ];
    for (args, stdout) in cases {
        let expected: (i32, String, String) = (0, stdout, String::new());
        let actual: (i32, String, String) = cli_reverse(dir.path(), args, Some(text));
        assert_eq!(expected, actual, "{args:?}");
    }
}

#[test]
fn cli_generate_json_schema_writes_output_file() {
    let root: PathBuf = repo_root();
    let out: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    let path: PathBuf = out.path().join("schema.json");
    let (_, schema, _): (i32, String, String) =
        cli_reverse(&root, &["json_schema_rs_website/reverse/nested.rs"], None);
    let actual: (i32, String, String) = cli_reverse(
        &root,
        &[
            "json_schema_rs_website/reverse/nested.rs",
            "-o",
            path.to_str().expect("utf-8 path"),
        ],
        None,
    );
    assert_eq!((0, String::new(), String::new()), actual);
    assert_eq!(schema, fs::read_to_string(&path).expect("reads the schema"));
}

/// Every `--rcgs-*` setting reaches the generator: the output equals the library's with the
/// same settings.
#[test]
#[expect(clippy::too_many_lines, reason = "one case per setting")]
fn cli_generate_json_schema_settings_match_the_library() {
    use json_schema_rs::transform::{RemoveRefSiblings, ReplaceBoolSchemas, ReplaceConstValue};
    use json_schema_rs::{
        AdditionalProperties, Contract, FromRustOptions, MetaSchema, NumberFormats,
        ReverseCodeGenSettings, RustSource, TargetDialect, ValidationAttributes,
        rust_to_json_schema,
    };
    let root: PathBuf = repo_root();
    let text: String = fs::read_to_string(root.join("json_schema_rs_website/reverse/nested.rs"))
        .expect("reads the example");
    let text: String = format!(
        "{text}\n#[derive(ToJsonSchema)]\n#[serde(untagged)]\nenum Either {{ Number(u8), Text(String) }}\n\
         #[derive(ToJsonSchema)]\nstruct Event {{ #[serde(default)] #[garde(range(min = 1))] id: u8 }}\n"
    );
    let cases: [(&[&str], ReverseCodeGenSettings); 10] = [
        (
            &["--root", "Event", "--rcgs-validation-attributes", "read"],
            ReverseCodeGenSettings::builder()
                .validation_attributes(ValidationAttributes::Read)
                .build(),
        ),
        (
            &["--root", "Event", "--rcgs-contract", "serialize"],
            ReverseCodeGenSettings::builder()
                .contract(Contract::Serialize)
                .build(),
        ),
        (
            &["--root", "Event", "--rcgs-contract", "deserialize"],
            ReverseCodeGenSettings::builder()
                .contract(Contract::Deserialize)
                .build(),
        ),
        (
            &["--rcgs-additional-properties", "deny"],
            ReverseCodeGenSettings::builder()
                .additional_properties(AdditionalProperties::Deny)
                .build(),
        ),
        (
            &["--root", "Either", "--rcgs-untagged-enum-variant-titles"],
            ReverseCodeGenSettings::builder()
                .untagged_enum_variant_titles(true)
                .build(),
        ),
        (
            &["--rcgs-inline-subschemas"],
            ReverseCodeGenSettings::builder()
                .inline_subschemas(true)
                .build(),
        ),
        (
            &["--rcgs-dialect", "openapi-3.0"],
            ReverseCodeGenSettings::builder()
                .dialect(TargetDialect::OpenApi30)
                .build(),
        ),
        (
            &[
                "--rcgs-meta-schema",
                "omit",
                "--rcgs-number-formats",
                "schemars",
            ],
            ReverseCodeGenSettings::builder()
                .meta_schema(MetaSchema::Omit)
                .number_formats(NumberFormats::Schemars)
                .build(),
        ),
        (
            &[
                "--rcgs-meta-schema",
                "https://example.com/meta",
                "--rcgs-number-formats",
                "openapi",
                "--rcgs-dialect",
                "draft-07",
                "--rcgs-definitions-path",
                "/definitions/models",
            ],
            ReverseCodeGenSettings::builder()
                .meta_schema(MetaSchema::Uri("https://example.com/meta".to_owned()))
                .number_formats(NumberFormats::OpenApi)
                .dialect(TargetDialect::Draft07)
                .definitions_path("/definitions/models")
                .build(),
        ),
        (
            &[
                "--rcgs-transform",
                "replace-bool-schemas",
                "--rcgs-transform",
                "remove-ref-siblings",
                "--rcgs-transform",
                "replace-const-value",
            ],
            ReverseCodeGenSettings::builder()
                .transform(ReplaceBoolSchemas::default())
                .transform(RemoveRefSiblings)
                .transform(ReplaceConstValue)
                .build(),
        ),
    ];
    for (args, settings) in cases {
        let options: FromRustOptions<'_> = FromRustOptions {
            root: args.strip_prefix(&["--root"]).map(|rest: &[&str]| rest[0]),
            settings,
        };
        let generated = rust_to_json_schema(&RustSource::new(&text), &options)
            .expect("the example reads")
            .result
            .expect("the example generates");
        let schema: String =
            serde_json::to_string_pretty(&generated.to_value()).expect("serializes") + "\n";
        let expected: (i32, String, String) = (0, schema, String::new());
        let mut all: Vec<&str> = vec!["-"];
        all.extend_from_slice(args);
        let actual: (i32, String, String) = cli_reverse(&root, &all, Some(&text));
        assert_eq!(expected, actual, "{args:?}");
    }
}

/// A construct only compiled code can run is an `error: path:line:col:` line, the source line
/// underlined, and the help; nothing is written to stdout.
#[test]
fn cli_generate_json_schema_reports_a_diagnostic_at_its_position() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    fs::write(
        dir.path().join("model.rs"),
        "#[derive(ToJsonSchema)]\nstruct Order {\n    #[json_schema(schema_with = \"price\")]\n    price: u64,\n}\n",
    )
    .expect("write source");
    let (code, stdout, stderr): (i32, String, String) =
        cli_reverse(dir.path(), &["model.rs"], None);
    assert_eq!((1, String::new()), (code, stdout), "{stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    assert!(
        lines[0].starts_with("error[JSRS05022] schema-function: model.rs:3:5: ")
            && lines[0].contains("schema_with"),
        "{stderr}"
    );
    let expected: Vec<&str> = vec![
        "  |",
        "3 |     #[json_schema(schema_with = \"price\")]",
        "  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^",
    ];
    assert_eq!(expected, lines[1..4].to_vec(), "{stderr}");
    assert!(lines[4].starts_with("  = help: "), "{stderr}");
    assert_eq!(
        Some(&"error[JSRS08010] generation-failed: no schema written: 1 error in model.rs"),
        lines.iter().rev().nth(2),
        "{stderr}"
    );
}

/// The generator's own errors (a setting that cannot apply) name the file and the root, in the
/// library's words, as the page shows them.
#[test]
fn cli_generate_json_schema_reports_generator_errors() {
    let root: PathBuf = repo_root();
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS05009] invalid-definitions-path: json_schema_rs_website/reverse/nested.rs: the schema of `Folder` cannot be written: definitions path \"/definitions\" is not usable: `definitions` is not a keyword of OpenAPI 3.0\n\nerror[JSRS08010] generation-failed: no schema written: 1 error in json_schema_rs_website/reverse/nested.rs\nFor more information about JSRS05009, see https://jsonschemars.com/diagnostics/jsrs05009-invalid-definitions-path\nFor more information about JSRS08010, see https://jsonschemars.com/diagnostics/jsrs08010-generation-failed\n"
            .to_owned(),
    );
    let actual: (i32, String, String) = cli_reverse(
        &root,
        &[
            "json_schema_rs_website/reverse/nested.rs",
            "--rcgs-dialect",
            "openapi-3.0",
            "--rcgs-definitions-path",
            "/definitions",
        ],
        None,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_json_schema_reports_bytes_that_are_not_utf8() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("model.rs"), b"struct A;\nstruct \xFF;\n").expect("write source");
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "error[JSRS05018] rust-encoding: model.rs:2:8: the text is not UTF-8: byte 0xff here is not part of a UTF-8 character, and Rust source must be UTF-8\nFor more information about JSRS05018, see https://jsonschemars.com/diagnostics/jsrs05018-rust-encoding\n"
            .to_owned(),
    );
    let actual: (i32, String, String) = cli_reverse(dir.path(), &["model.rs"], None);
    assert_eq!(expected, actual);
}

/// Each command refuses the other's arguments instead of ignoring them.
#[test]
fn cli_generate_refuses_the_other_languages_arguments() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("a.rs"), "").expect("write source");
    fs::write(dir.path().join("a.json"), "{}").expect("write schema");
    let cases: [(&[&str], &str); 5] = [
        (
            &["generate", "json-schema", "a.rs", "--cgs-builders"],
            "error[JSRS08001] usage: --cgs-builders applies to `generate rust` only; `generate json-schema` takes --root, --output and the --rcgs-* settings\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n",
        ),
        (
            &["generate", "json-schema", "a.rs", "a.rs"],
            "error[JSRS08001] usage: `generate json-schema` reads one Rust file (or \"-\" for stdin), not 2\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n",
        ),
        (
            &["generate", "rust", "-o", "out", "a.json", "--root", "A"],
            "error[JSRS08001] usage: --root applies to `generate json-schema` only\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n",
        ),
        (
            &[
                "generate",
                "rust",
                "-o",
                "out",
                "a.json",
                "--rcgs-inline-subschemas",
                "--rcgs-dialect",
                "draft-07",
            ],
            "error[JSRS08001] usage: --rcgs-dialect, --rcgs-inline-subschemas apply to `generate json-schema` only\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n",
        ),
        (
            &["generate", "rust", "a.json"],
            "error[JSRS08001] usage: the following required arguments were not provided:\n  --output <PATH>\n\nUsage: jsonschemars generate --output <PATH> <LANG> <INPUT>...\n\nFor more information, try '--help'.\nFor more information about JSRS08001, see https://jsonschemars.com/diagnostics/jsrs08001-usage\n",
        ),
    ];
    for (args, stderr) in cases {
        let output: std::process::Output = Command::new(jsonschemars_bin())
            .current_dir(dir.path())
            .args(args)
            .output()
            .expect("run jsonschemars");
        let expected: (Option<i32>, String) = (Some(2), stderr.to_owned());
        let actual: (Option<i32>, String) = (
            output.status.code(),
            String::from_utf8(output.stderr).expect("utf-8 stderr"),
        );
        assert_eq!(expected, actual, "{args:?}");
    }
    assert!(!dir.path().join("out").exists());
}

/// Runs `jsonschemars lint` in `cwd`, with `stdin` as its standard input: (exit code, stdout,
/// stderr).
fn cli_lint_from(cwd: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let output = output_with_stdin(
        Command::new(jsonschemars_bin())
            .current_dir(cwd)
            .arg("lint")
            .args(args),
        stdin,
    );
    (
        output.status.code().expect("exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A schema with one warning (a misspelt keyword) and one error (a required property that
/// `additionalProperties: false` forbids).
const LINT_FINDINGS: &str = r#"{
  "type": "object",
  "properties": {"name": {"type": "string", "minLenght": 1}},
  "required": ["name", "age"],
  "additionalProperties": false
}"#;

/// The value of each draft option for drafts 0 to 2, and what a `$ref` puts between the names of
/// its fragment there.
const DRAFTS_0_TO_2: [(&str, char); 3] = [("draft-00", '.'), ("draft-01", '.'), ("draft-02", '/')];

/// A document without `$schema`, which means what it says only in drafts 0 to 2: `p` is required,
/// `q` is not, and a sibling file holds the schema of `p`.
fn schema_of_drafts_0_to_2(delimiter: char) -> String {
    serde_json::json!({
        "type": "object",
        "properties": {
            "p": {"$ref": format!("other.json#definitions{delimiter}name")},
            "q": {"type": "integer", "minimum": 1, "minimumCanEqual": false, "optional": true}
        }
    })
    .to_string()
}

/// The exit code of `validate` with the draft forced and defaulted, on an instance the schema
/// accepts and two it refuses.
#[test]
fn cli_validate_takes_drafts_0_to_2_in_both_draft_options() {
    let expected: Vec<(&str, &str, [i32; 3])> = DRAFTS_0_TO_2
        .iter()
        .flat_map(|(draft, _): &(&str, char)| {
            ["--jss-forced-spec-version", "--jss-default-spec-version"]
                .map(|option: &str| (*draft, option, [0, 1, 1]))
        })
        .collect();
    let actual: Vec<(&str, &str, [i32; 3])> = expected
        .iter()
        .map(|(draft, option, _): &(&str, &str, [i32; 3])| {
            let codes: [i32; 3] = [r#"{"p": 1}"#, r#"{"q": 2}"#, r#"{"p": 1, "q": 1}"#].map(
                |instance: &str| {
                    let schema: &str = r#"{"properties":{"p":{},"q":{"minimum":1,"minimumCanEqual":false,"optional":true}}}"#;
                    run_cli_validate(schema, instance, &[option, draft]).1.0
                },
            );
            (*draft, *option, codes)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// `bundle`, `dereference` and `canonicalize` keep the draft's keywords and its fragments, and
/// `lint` has nothing to say.
#[test]
fn cli_schema_tools_take_drafts_0_to_2() {
    use serde_json::{Value, json};
    let q: Value =
        json!({"type": "integer", "minimum": 1, "minimumCanEqual": false, "optional": true});
    for (draft, delimiter) in DRAFTS_0_TO_2 {
        let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
        let other: &str = r#"{"definitions": {"name": {"type": "string"}}}"#;
        std::fs::write(dir.path().join("other.json"), other).expect("write");
        std::fs::write(
            dir.path().join("schema.json"),
            schema_of_drafts_0_to_2(delimiter),
        )
        .expect("write");
        let args: [&str; 3] = ["--jss-forced-spec-version", draft, "schema.json"];
        let output = |result: (i32, String, String)| -> (i32, Option<Value>, String) {
            (result.0, serde_json::from_str(&result.1).ok(), result.2)
        };
        let reference: Value = json!({"$ref": format!("other.json#definitions{delimiter}name")});
        let expected: [(i32, Option<Value>, String); 4] = [
            json!({
                "type": "object",
                "properties": {"p": reference, "q": q},
                "definitions": {
                    "other.json": {"id": "other.json", "definitions": {"name": {"type": "string"}}}
                }
            }),
            json!({"type": "object", "properties": {"p": {"type": "string"}, "q": q}}),
            json!({"type": "object", "properties": {"p": reference, "q": q}}),
            Value::Null,
        ]
        .map(|value: Value| (0, (!value.is_null()).then_some(value), String::new()));
        let actual: [(i32, Option<Value>, String); 4] = [
            output(cli_bundle_from(dir.path(), &args)),
            output(cli_dereference_from(dir.path(), &args)),
            output(cli_canonicalize_from(dir.path(), &args)),
            output(cli_lint_from(dir.path(), &args, "")),
        ];
        assert_eq!(expected, actual, "{draft}");
    }
}

#[test]
fn cli_lint_prints_each_finding_and_exits_1() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("schema.json"), LINT_FINDINGS).expect("write schema");
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "warning[JSRS02001] unknown-keyword: /properties/name/minLenght: \"minLenght\" is not a draft 2020-12 keyword, so it is ignored; did you mean \"minLength\"?\nerror[JSRS02004] required-undeclared: /required/1: \"age\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid\nerror[JSRS08009] lint-findings: lint found 2 findings\nFor more information about JSRS02001, see https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword\nFor more information about JSRS02004, see https://jsonschemars.com/diagnostics/jsrs02004-required-undeclared\nFor more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n"
            .to_string(),
    );
    let actual: (i32, String, String) = cli_lint_from(dir.path(), &["schema.json"], "");
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_clean_schema_exits_0_silently() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(
        dir.path().join("schema.yaml"),
        "type: object\nproperties:\n  name:\n    type: string\n",
    )
    .expect("write schema");
    let expected: (i32, String, String) = (0, String::new(), String::new());
    let actual: (i32, String, String) = cli_lint_from(dir.path(), &["schema.yaml"], "");
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_json_output_lists_rule_severity_location_and_message() {
    let dir = tempfile::tempdir().expect("temp dir");
    let expected: (i32, serde_json::Value, String) = (
        1,
        serde_json::json!([
            {
                "rule": "empty-combinator",
                "code": "JSRS02008",
                "name": "empty-combinator",
                "severity": "error",
                "location": "/anyOf",
                "message": "\"anyOf\" is empty, which no draft allows; it needs at least one subschema"
            }
        ]),
        "error[JSRS08009] lint-findings: lint found 1 finding\nFor more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n".to_string(),
    );
    let (code, stdout, stderr): (i32, String, String) =
        cli_lint_from(dir.path(), &["--output", "json", "-"], r#"{"anyOf": []}"#);
    let actual: (i32, serde_json::Value, String) = (
        code,
        serde_json::from_str(&stdout).expect("JSON output"),
        stderr,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_several_schemas_name_their_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("a.json"), r#"{"enum": [1], "const": 1}"#).expect("write a");
    fs::write(dir.path().join("b.json"), r#"{"type": "string"}"#).expect("write b");
    fs::write(dir.path().join("c.json"), r#"{"allOf": []}"#).expect("write c");
    let expected: (i32, String, String) = (
        1,
        String::new(),
        "warning[JSRS02007] enum-with-const: a.json: /enum: \"enum\" beside \"const\": \"const\" alone decides what is valid, so \"enum\" is redundant or contradicts it\nerror[JSRS02008] empty-combinator: c.json: /allOf: \"allOf\" is empty, which no draft allows; it needs at least one subschema\nerror[JSRS08009] lint-findings: 2 schemas have 2 lint findings\nFor more information about JSRS02007, see https://jsonschemars.com/diagnostics/jsrs02007-enum-with-const\nFor more information about JSRS02008, see https://jsonschemars.com/diagnostics/jsrs02008-empty-combinator\nFor more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n"
            .to_string(),
    );
    let actual: (i32, String, String) =
        cli_lint_from(dir.path(), &["a.json", "b.json", "c.json"], "");
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_several_schemas_as_json() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("a.json"), r#"{"oneOf": []}"#).expect("write a");
    fs::write(dir.path().join("b.json"), "true").expect("write b");
    let expected: (i32, serde_json::Value) = (
        1,
        serde_json::json!([
            {"schema": "a.json", "findings": [{
                "rule": "empty-combinator",
                "code": "JSRS02008",
                "name": "empty-combinator",
                "severity": "error",
                "location": "/oneOf",
                "message": "\"oneOf\" is empty, which no draft allows; it needs at least one subschema"
            }]},
            {"schema": "b.json", "findings": []}
        ]),
    );
    let (code, stdout, _): (i32, String, String) =
        cli_lint_from(dir.path(), &["--output", "json", "a.json", "b.json"], "");
    let actual: (i32, serde_json::Value) =
        (code, serde_json::from_str(&stdout).expect("JSON output"));
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_unreadable_schema_exits_2_after_linting_the_rest() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("bad.json"), "{").expect("write bad");
    fs::write(dir.path().join("ok.json"), r#"{"anyOf": []}"#).expect("write ok");
    let (code, stdout, stderr): (i32, String, String) =
        cli_lint_from(dir.path(), &["bad.json", "missing.json", "ok.json"], "");
    let expected: (i32, String, Vec<bool>) = (2, String::new(), vec![true, true, true, true]);
    let lines: Vec<&str> = stderr.lines().collect();
    let actual: (i32, String, Vec<bool>) = (
        code,
        stdout,
        vec![
            lines[0].starts_with("error[JSRS01001] invalid-json: bad.json: invalid JSON schema: "),
            lines[1].starts_with(
                "error[JSRS01004] read-failed: missing.json: failed to read the schema: ",
            ),
            lines[2].starts_with("error[JSRS02008] empty-combinator: ok.json: /anyOf: "),
            lines[3] == "error[JSRS08006] input-failed: 2 schemas could not be read",
        ],
    );
    assert_eq!(expected, actual, "{stderr}");
}

#[test]
fn cli_lint_spec_version_flags_pick_the_draft() {
    let dir = tempfile::tempdir().expect("temp dir");
    let schema: &str =
        r#"{"$schema": "http://json-schema.org/draft-07/schema#", "prefixItems": []}"#;
    let expected: Vec<i32> = vec![1, 0, 1, 0];
    let actual: Vec<i32> = vec![
        cli_lint_from(dir.path(), &["-"], schema).0,
        cli_lint_from(
            dir.path(),
            &["--jss-forced-spec-version", "2020-12", "-"],
            schema,
        )
        .0,
        cli_lint_from(
            dir.path(),
            &["--jss-default-spec-version", "draft-07", "-"],
            r#"{"prefixItems": []}"#,
        )
        .0,
        cli_lint_from(dir.path(), &["-"], r#"{"prefixItems": []}"#).0,
    ];
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_json_output_reports_unreadable_schemas() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("ok.json"), r#"{"anyOf": [{}]}"#).expect("write ok");
    let (code, stdout, _): (i32, String, String) = cli_lint_from(
        dir.path(),
        &["--output", "json", "missing.json", "ok.json"],
        "",
    );
    let records: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
    let expected: (i32, usize, Vec<(String, bool, bool)>) = (
        2,
        2,
        vec![
            ("missing.json".to_string(), true, false),
            ("ok.json".to_string(), false, true),
        ],
    );
    let actual: (i32, usize, Vec<(String, bool, bool)>) = (
        code,
        records.as_array().map_or(0, Vec::len),
        records
            .as_array()
            .expect("array")
            .iter()
            .map(|record: &serde_json::Value| {
                (
                    record["schema"].as_str().unwrap_or_default().to_string(),
                    record["error"]
                        .as_str()
                        .is_some_and(|e: &str| e.starts_with("failed to read the schema: ")),
                    record["findings"] == serde_json::json!([]),
                )
            })
            .collect(),
    );
    assert_eq!(expected, actual, "{stdout}");
}

#[test]
fn cli_lint_json_output_of_one_unreadable_schema_is_empty() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (code, stdout, stderr): (i32, String, String) =
        cli_lint_from(dir.path(), &["--output", "json", "missing.json"], "");
    let expected: (i32, String, bool) = (2, String::new(), true);
    let actual: (i32, String, bool) = (
        code,
        stdout,
        stderr
            .starts_with("error[JSRS01004] read-failed: missing.json: failed to read the schema: "),
    );
    assert_eq!(expected, actual, "{stderr}");
}

#[test]
fn cli_lint_allows_extension_keywords() {
    let dir = tempfile::tempdir().expect("temp dir");
    let expected: (i32, String, String) = (0, String::new(), String::new());
    let actual: (i32, String, String) = cli_lint_from(
        dir.path(),
        &["-"],
        r#"{"type":"object","nullable":true,"discriminator":{},"markdownDescription":"m","errorMessage":"e"}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_openapi_30_reads_schema_object_fields_as_keywords() {
    let dir = tempfile::tempdir().expect("temp dir");
    let document: &str = r#"{"openapi":"3.0.3","info":{"title":"t","version":"1"},"paths":{},"components":{"schemas":{"Pet":{"type":"object","example":{},"nullable":true,"properties":{"name":{"type":"string","minLenght":1}}}}}}"#;
    let expected: [(i32, String, String); 2] = [
        (0, String::new(), String::new()),
        (
            1,
            String::new(),
            "warning[JSRS02001] unknown-keyword: /components/schemas/Pet/properties/name/minLenght: \"minLenght\" is not a draft 4 keyword, so it is ignored; did you mean \"minLength\"?\n\
             error[JSRS08009] lint-findings: lint found 1 finding\n\
             For more information about JSRS02001, see https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword\n\
             For more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n"
                .to_string(),
        ),
    ];
    let actual: [(i32, String, String); 2] = [
        cli_lint_from(
            dir.path(),
            &["--jss-input-format", "openapi", "-"],
            &document.replace("minLenght", "minLength"),
        ),
        cli_lint_from(
            dir.path(),
            &["--jss-input-format", "openapi", "-"],
            document,
        ),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_allow_leaves_out_a_rule_by_name_or_code() {
    let dir = tempfile::tempdir().expect("temp dir");
    let one_left: &str = "error[JSRS02004] required-undeclared: /required/1: \"age\" is required, but \"additionalProperties\": false forbids it (no \"properties\" or \"patternProperties\" entry allows it), so no object is valid\nerror[JSRS08009] lint-findings: lint found 1 finding\nFor more information about JSRS02004, see https://jsonschemars.com/diagnostics/jsrs02004-required-undeclared\nFor more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n";
    let expected: [(i32, String, String); 3] = [
        (1, String::new(), one_left.to_string()),
        (1, String::new(), one_left.to_string()),
        (0, String::new(), String::new()),
    ];
    let actual: [(i32, String, String); 3] = [
        ["--allow", "unknown-keyword", "-"].as_slice(),
        ["--allow", "JSRS02001", "-"].as_slice(),
        [
            "--allow",
            "unknown-keyword",
            "--allow",
            "required-undeclared",
            "-",
        ]
        .as_slice(),
    ]
    .map(|args: &[&str]| cli_lint_from(dir.path(), args, LINT_FINDINGS));
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_allow_applies_to_json_output() {
    let dir = tempfile::tempdir().expect("temp dir");
    let expected: (i32, String, String) = (0, "[]\n".to_string(), String::new());
    let actual: (i32, String, String) = cli_lint_from(
        dir.path(),
        &["--output", "json", "--allow", "empty-combinator", "-"],
        r#"{"anyOf": []}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_allow_of_an_unknown_rule_exits_2_and_lists_the_rules() {
    // A diagnostic that is no lint rule, and a code joined to its name, are unknown too.
    let dir = tempfile::tempdir().expect("temp dir");
    let given: [&str; 3] = ["nope", "min-length", "JSRS02001-unknown-keyword"];
    let expected: [(i32, String, bool, bool); 3] =
        given.map(|_: &str| (2, String::new(), true, true));
    let actual: [(i32, String, bool, bool); 3] = given.map(|rule: &str| {
        let (code, stdout, stderr): (i32, String, String) =
            cli_lint_from(dir.path(), &["--allow", rule, "-"], "{}");
        (
            code,
            stdout,
            stderr.starts_with(&format!(
                "error[JSRS08001] usage: invalid value '{rule}' for '--allow <RULE>': no lint rule is named \"{rule}\""
            )),
            stderr.contains("unknown-keyword, ") && stderr.contains("inapplicable-format"),
        )
    });
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_ref_siblings_flag_decides_whether_they_are_ignored() {
    let dir = tempfile::tempdir().expect("temp dir");
    let schema: &str = r##"{"$schema":"http://json-schema.org/draft-07/schema#","properties":{"a":{"$ref":"#/definitions/a","minLength":1}},"definitions":{"a":{"type":"string"}}}"##;
    let expected: [(i32, bool); 3] = [(1, true), (0, false), (1, true)];
    let actual: [(i32, bool); 3] = [
        ["-"].as_slice(),
        ["--jss-ref-siblings", "evaluated", "-"].as_slice(),
        ["--jss-ref-siblings", "ignored", "-"].as_slice(),
    ]
    .map(|args: &[&str]| {
        let (code, _, stderr): (i32, String, String) = cli_lint_from(dir.path(), args, schema);
        (
            code,
            stderr.starts_with("warning[JSRS02009] ignored-ref-sibling: /properties/a/minLength: "),
        )
    });
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_document_that_is_not_openapi_3_exits_2_as_validate_does() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("swagger.json"), r#"{"swagger":"2.0"}"#).expect("write swagger");
    fs::write(dir.path().join("schema.json"), r#"{"type":"object"}"#).expect("write schema");
    fs::write(dir.path().join("four.yaml"), "openapi: 4.0.0\n").expect("write four");
    fs::write(dir.path().join("payload.json"), "{}").expect("write payload");
    let files: [&str; 3] = ["swagger.json", "schema.json", "four.yaml"];
    let first_line = |stderr: &str| -> String {
        stderr
            .lines()
            .next()
            .unwrap_or_default()
            .split(' ')
            .take(2)
            .collect::<Vec<&str>>()
            .join(" ")
    };
    let expected: [(i32, String, String); 3] = files.map(|file: &str| {
        let output = Command::new(jsonschemars_bin())
            .current_dir(dir.path())
            .args(["validate", "--jss-input-format", "openapi", "--schema"])
            .args([file, "--payload", "payload.json"])
            .output()
            .expect("run jsonschemars");
        (
            output.status.code().expect("exit code"),
            String::new(),
            first_line(&String::from_utf8_lossy(&output.stderr)),
        )
    });
    let actual: [(i32, String, String); 3] = files.map(|file: &str| {
        let (code, stdout, stderr): (i32, String, String) =
            cli_lint_from(dir.path(), &["--jss-input-format", "openapi", file], "");
        (code, stdout, first_line(&stderr))
    });
    assert_eq!(expected, actual);
    assert_eq!([2, 2, 2], actual.map(|(code, _, _)| code));
}

#[test]
fn cli_lint_json_output_records_a_document_that_is_not_openapi_3() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("swagger.json"), r#"{"swagger":"2.0"}"#).expect("write swagger");
    fs::write(
        dir.path().join("ok.json"),
        r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"paths":{}}"#,
    )
    .expect("write ok");
    let (code, stdout, _): (i32, String, String) = cli_lint_from(
        dir.path(),
        &[
            "--output",
            "json",
            "--jss-input-format",
            "openapi",
            "swagger.json",
            "ok.json",
        ],
        "",
    );
    let records: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
    let expected: (i32, bool, serde_json::Value) = (
        2,
        true,
        serde_json::json!({"schema": "ok.json", "findings": []}),
    );
    let actual: (i32, bool, serde_json::Value) =
        (code, records[0]["error"].is_string(), records[1].clone());
    assert_eq!(expected, actual, "{stdout}");
}

#[test]
fn cli_lint_openapi_reads_the_inline_schemas_of_paths_and_webhooks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let expected: (i32, Vec<String>) = (
        1,
        vec![
            "/paths/~1pets/get/parameters/0/schema/minLength".to_string(),
            "/paths/~1pets/get/responses/200/content/application~1json/schema/items/minLenght"
                .to_string(),
            "/webhooks/new/post/requestBody/content/application~1json/schema/required/0"
                .to_string(),
        ],
    );
    let (code, stdout, stderr): (i32, String, String) = cli_lint_from(
        dir.path(),
        &["--output", "json", "--jss-input-format", "openapi", "-"],
        r#"{
            "openapi": "3.1.0",
            "info": {"title": "t", "version": "1"},
            "paths": {"/pets": {"get": {
                "parameters": [{"name": "n", "in": "query", "schema": {"type": "integer", "minLength": 1}}],
                "responses": {"200": {"description": "d", "content": {"application/json": {
                    "schema": {"type": "array", "items": {"type": "string", "minLenght": 1}}
                }}}}
            }}},
            "webhooks": {"new": {"post": {"requestBody": {"content": {"application/json": {
                "schema": {"type": "object", "required": ["id"], "additionalProperties": false}
            }}}}}}
        }"#,
    );
    let findings: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
    let actual: (i32, Vec<String>) = (
        code,
        findings
            .as_array()
            .expect("array")
            .iter()
            .map(|finding: &serde_json::Value| {
                finding["location"].as_str().unwrap_or_default().to_string()
            })
            .collect(),
    );
    assert_eq!(expected, actual, "{stderr}");
}

#[test]
fn cli_validate_ref_with_angle_brackets_names_the_lenient_refs_flag() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"$defs":{"A<B>":{"type":"string"}},"$ref":"#/$defs/A<B>"}"##,
        r#""a""#,
        &[],
    );
    let expected: (i32, String) = (
        2,
        "error[JSRS06020] ref-needs-encoding: schema: $ref \"#/$defs/A<B>\" at root is not a valid URI reference (unexpected character at index 9): it holds characters a URI may not hold; rerun with --jss-lenient-refs to read it as \"#/$defs/A%3CB%3E\"\nerror[JSRS08007] schema-unusable: the schema cannot be used: 1 problem(s)\nFor more information about JSRS06020, see https://jsonschemars.com/diagnostics/jsrs06020-ref-needs-encoding\nFor more information about JSRS08007, see https://jsonschemars.com/diagnostics/jsrs08007-schema-unusable\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lenient_refs_flag_resolves_ref_with_angle_brackets() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r##"{"$defs":{"A<B>":{"type":"string"}},"$ref":"#/$defs/A<B>"}"##,
        r#""a""#,
        &["--jss-lenient-refs"],
    );
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_draft4_boolean_subschema_names_the_lenient_booleans_flag() {
    let (path, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":false}}"#,
        r#"{"a":1}"#,
        &[],
    );
    let expected: (i32, String) = (
        2,
        format!(
            "error[JSRS01026] boolean-subschema: {path}: invalid \"properties\" value {{\"a\":false}} at root: expected an object whose values are schemas (objects); boolean schemas came in draft 6: rerun with --jss-lenient-booleans to read true as {{}} and false as {{\"not\": {{}}}}\nerror[JSRS08006] input-failed: schema ingestion failed with 1 error(s)\nFor more information about JSRS01026, see https://jsonschemars.com/diagnostics/jsrs01026-boolean-subschema\nFor more information about JSRS08006, see https://jsonschemars.com/diagnostics/jsrs08006-input-failed\n"
        ),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lenient_booleans_flag_reads_false_as_a_schema() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":false}}"#,
        r#"{"a":1}"#,
        &["--jss-lenient-booleans"],
    );
    let expected: (i32, String) = (
        1,
        "error[JSRS04021] not: /a: instance matches the schema of not\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04021, see https://jsonschemars.com/diagnostics/jsrs04021-not\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

const DRAFT_3_ALL_OF: &str =
    r#"{"$schema":"http://json-schema.org/draft-03/schema#","allOf":[{"type":"string"}]}"#;

#[test]
fn cli_validate_ignores_a_draft_4_keyword_in_draft_3() {
    let (_, actual): (String, (i32, String)) = run_cli_validate(DRAFT_3_ALL_OF, "5", &[]);
    let expected: (i32, String) = (0, String::new());
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_lenient_draft3_keywords_flag_applies_a_draft_4_keyword() {
    let (_, actual): (String, (i32, String)) =
        run_cli_validate(DRAFT_3_ALL_OF, "5", &["--jss-lenient-draft3-keywords"]);
    let expected: (i32, String) = (
        1,
        "error[JSRS04001] type: root: expected string, got number\nerror[JSRS08008] payloads-invalid: validation failed with 1 error(s)\nFor more information about JSRS04001, see https://jsonschemars.com/diagnostics/jsrs04001-type\nFor more information about JSRS08008, see https://jsonschemars.com/diagnostics/jsrs08008-payloads-invalid\n".to_string(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_exclusive_bounds_flag_wins_over_draft_3() {
    let schema: &str =
        r#"{"$schema":"http://json-schema.org/draft-03/schema#","exclusiveMinimum":5}"#;
    let expected: [i32; 2] = [1, 0];
    let actual: [i32; 2] = ["5", "6"].map(|payload: &str| {
        run_cli_validate(schema, payload, &["--jss-exclusive-bounds", "numeric"])
            .1
            .0
    });
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_lenient_draft3_keywords_flag_accepts_a_draft_4_keyword() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(dir.path().join("schema.json"), DRAFT_3_ALL_OF).expect("write schema");
    let expected: Vec<i32> = vec![1, 0];
    let actual: Vec<i32> = [
        ["schema.json"].as_slice(),
        ["--jss-lenient-draft3-keywords", "schema.json"].as_slice(),
    ]
    .into_iter()
    .map(|args| cli_lint_from(dir.path(), args, "").0)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_lint_findings_are_the_same_with_each_lenient_flag() {
    // Lint reads references leniently and refuses no value, so it accepts both flags and finds the
    // same with either.
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(
        dir.path().join("schema.json"),
        r##"{"$schema":"http://json-schema.org/draft-04/schema#","definitions":{"A<B>":{"minLenght":1}},"properties":{"a":true,"b":{"$ref":"#/definitions/A<B>"}}}"##,
    )
    .expect("write schema");
    let expected: Vec<(i32, String, String)> = vec![
        (
            1,
            String::new(),
            "warning[JSRS02001] unknown-keyword: /definitions/A<B>/minLenght: \"minLenght\" is not a draft 4 keyword, so it is ignored; did you mean \"minLength\"?\nerror[JSRS08009] lint-findings: lint found 1 finding\nFor more information about JSRS02001, see https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword\nFor more information about JSRS08009, see https://jsonschemars.com/diagnostics/jsrs08009-lint-findings\n"
                .to_string(),
        );
        3
    ];
    let actual: Vec<(i32, String, String)> = [
        ["schema.json"].as_slice(),
        ["--jss-lenient-refs", "schema.json"].as_slice(),
        ["--jss-lenient-booleans", "schema.json"].as_slice(),
    ]
    .into_iter()
    .map(|args| cli_lint_from(dir.path(), args, ""))
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_self_validating_lenient_refs_embeds_no_absolute_path() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(
        dir.path().join("A.json"),
        r#"{"type":"object","properties":{"x":{"$ref":"my type.json#/$defs/A<B>"}}}"#,
    )
    .expect("write schema");
    fs::write(
        dir.path().join("my type.json"),
        r#"{"$defs":{"A<B>":{"type":"string","minLength":2}}}"#,
    )
    .expect("write schema");
    let output = Command::new(jsonschemars_bin())
        .current_dir(dir.path())
        .args([
            "generate",
            "rust",
            "--cgs-self-validating",
            "true",
            "--jss-lenient-refs",
            "-o",
            "out",
            "A.json",
        ])
        .output()
        .expect("run jsonschemars");
    let code: String = fs::read_to_string(dir.path().join("out/A.rs")).unwrap_or_default();
    let uris: Vec<&str> = code
        .lines()
        .filter_map(|line| line.trim().strip_prefix("uri: "))
        .collect();
    let expected: (Option<i32>, Vec<&str>) = (
        Some(0),
        vec!["\"file:///A.json\",", "\"file:///my%20type.json\","],
    );
    let actual: (Option<i32>, Vec<&str>) = (output.status.code(), uris);
    assert_eq!(expected, actual);
}

/// Schemas that repeat a key in one object, each with the key and the column its second
/// occurrence ends at: a keyword, a name in a map of schemas, a key inside an unknown keyword's
/// value and inside data, and two spellings of one key.
const REPEATED_KEYS: [(&str, &str, usize); 7] = [
    (r#"{"type":"string","type":"number"}"#, "type", 23),
    (r#"{"properties":{"a":{},"a":{}}}"#, "a", 25),
    (r#"{"definitions":{"a":{},"a":{}}}"#, "a", 26),
    (r#"{"x-a":{"k":1,"k":2}}"#, "k", 17),
    (r#"{"enum":[{"k":1,"k":2}]}"#, "k", 19),
    (r#"{"default":{"a":{"k":1,"k":2}}}"#, "k", 26),
    (r#"{"properties":{"a":{},"\u0061":{}}}"#, "a", 30),
];

/// Runs `jsonschemars` with `args` in `cwd`: its exit code and the first line of its stderr.
fn exit_and_first_error(cwd: &Path, args: &[&str]) -> (i32, String) {
    let output: std::process::Output = Command::new(jsonschemars_bin())
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run jsonschemars");
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stderr)
            .expect("utf8 stderr")
            .lines()
            .next()
            .unwrap_or_default()
            .to_string(),
    )
}

#[test]
fn cli_schema_with_a_key_given_twice_is_refused_by_every_command() {
    for (schema, key, column) in REPEATED_KEYS {
        let (_dir, path): (tempfile::TempDir, PathBuf) =
            cross_file_dir(&[("s.json", schema), ("a.json", "1")]);
        let problem: String = format!("duplicate field `{key}` at line 1 column {column}");
        let refused = |code: i32, file: &str, what: &str| -> (i32, String) {
            (
                code,
                format!("error[JSRS01001] invalid-json: {file}: invalid JSON {what}: {problem}"),
            )
        };
        let full_path: String = path.join("s.json").display().to_string();
        let expected: [(i32, String); 7] = [
            refused(2, "s.json", "Schema"),
            refused(2, "s.json", "Schema"),
            refused(1, &full_path, "Schema"),
            refused(2, "s.json", "Schema"),
            refused(2, "s.json", "Schema"),
            refused(2, "s.json", "Schema"),
            refused(2, "s.json", "schema"),
        ];
        let actual: [(i32, String); 7] = [
            exit_and_first_error(&path, &["validate", "-s", "s.json", "-p", "a.json"]),
            exit_and_first_error(
                &path,
                &[
                    "validate",
                    "--jss-disallow-unknown-fields",
                    "-s",
                    "s.json",
                    "-p",
                    "a.json",
                ],
            ),
            exit_and_first_error(&path, &["generate", "rust", "s.json", "-o", "out"]),
            exit_and_first_error(&path, &["bundle", "s.json"]),
            exit_and_first_error(&path, &["dereference", "s.json"]),
            exit_and_first_error(&path, &["canonicalize", "s.json"]),
            exit_and_first_error(&path, &["lint", "s.json"]),
        ];
        assert_eq!(expected, actual, "{schema}");
    }
}

#[test]
fn cli_referenced_document_with_a_key_given_twice_is_refused() {
    for (schema, key, column) in REPEATED_KEYS {
        let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
            ("root.json", r#"{"$ref":"s.json"}"#),
            ("s.json", schema),
            ("a.json", "1"),
        ]);
        let uri: String = json_schema_rs::file_uri(&path.join("s.json")).expect("file uri");
        let file: String = path.join("s.json").display().to_string();
        let expected: (i32, String) = (
            2,
            format!(
                "error[JSRS06013] unresolvable-ref: schema: $ref \"s.json\" at root (\"{uri}\") does not resolve: could not retrieve \"{uri}\": {file} is not JSON: duplicate field `{key}` at line 1 column {column}"
            ),
        );
        let actual: (i32, String) =
            exit_and_first_error(&path, &["validate", "-s", "root.json", "-p", "a.json"]);
        assert_eq!(expected, actual, "{schema}");
    }
}

#[test]
fn cli_generate_rust_convert_schema_with_a_key_given_twice_is_refused() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[("s.json", "{}")]);
    let convert: &str = r#"my::T={"const":{"k":1,"k":2}}"#;
    let expected: (i32, String) = (
        1,
        format!(
            "error[JSRS08002] invalid-option-value: --cgs-convert {convert}: the schema is not JSON: duplicate field `k` at line 1 column 19"
        ),
    );
    let actual: (i32, String) = exit_and_first_error(
        &path,
        &[
            "generate",
            "rust",
            "s.json",
            "-o",
            "out",
            "--cgs-convert",
            convert,
        ],
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_json_payload_with_a_key_given_twice_keeps_the_last_value() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", r#"{"properties":{"a":{"type":"string"}}}"#),
        ("a.json", r#"{"a":1,"a":"x"}"#),
    ]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    let actual: (i32, String, String) = cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    assert_eq!(expected, actual);
}

/// A schema that both values of a repeated `a` could fail or pass.
const INTEGER_A: (&str, &str) = ("s.json", r#"{"properties":{"a":{"type":"integer"}}}"#);

#[test]
fn cli_validate_reject_duplicate_keys_refuses_a_payload_that_repeats_a_key() {
    let cases: [(&str, &str, usize); 5] = [
        (r#"{"a":"x","a":5}"#, "a", 12),
        (r#"{"o":{"k":1,"k":2}}"#, "k", 15),
        (r#"[{"k":1},{"k":1,"k":2}]"#, "k", 19),
        (r#"{"a":1,"\u0061":2}"#, "a", 15),
        (r#"{"\u001b[2J":1,"\u001b[2J":2}"#, r"\u001b[2J", 26),
    ];
    for (payload, key, column) in cases {
        let (_dir, path): (tempfile::TempDir, PathBuf) =
            cross_file_dir(&[INTEGER_A, ("a.json", payload)]);
        let problem = || -> (i32, String, String) {
            (
                2,
                String::new(),
                format!(
                    "error[JSRS04045] duplicate-key: the payload repeats a key: duplicate field `{key}` at line 1 column {column}\nFor more information about JSRS04045, see https://jsonschemars.com/diagnostics/jsrs04045-duplicate-key\n"
                ),
            )
        };
        let expected: [(i32, String, String); 2] = [problem(), problem()];
        let mut from_stdin: Command = Command::new(jsonschemars_bin());
        from_stdin
            .current_dir(&path)
            .args(["validate", "--reject-duplicate-keys", "-s", "s.json"]);
        let output: std::process::Output = output_with_stdin(&mut from_stdin, payload);
        let actual: [(i32, String, String); 2] = [
            cli_validate_args(
                &path,
                &["--reject-duplicate-keys", "-s", "s.json", "-p", "a.json"],
            ),
            (
                output.status.code().expect("exit code"),
                String::from_utf8(output.stdout).expect("utf8 stdout"),
                String::from_utf8(output.stderr).expect("utf8 stderr"),
            ),
        ];
        assert_eq!(expected, actual, "{payload}");
    }
}

#[test]
fn cli_validate_reject_duplicate_keys_reads_one_key_in_sibling_objects() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        INTEGER_A,
        ("a.json", r#"{"a":1,"b":{"a":1},"c":[{"a":1},{"a":2}]}"#),
    ]);
    let expected: (i32, String, String) = (0, String::new(), String::new());
    let actual: (i32, String, String) = cli_validate_args(
        &path,
        &["--reject-duplicate-keys", "-s", "s.json", "-p", "a.json"],
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_yaml_payload_with_a_key_given_twice_is_refused_without_the_setting() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[INTEGER_A, ("a.yaml", "a: x\na: 5\n")]);
    let expected: i32 = 2;
    let actual: i32 = cli_validate_args(&path, &["-s", "s.json", "-p", "a.yaml"]).0;
    assert_eq!(expected, actual);
}

#[test]
fn cli_validate_yaml_payload_with_keys_equal_as_strings_is_refused() {
    let (_dir, path): (tempfile::TempDir, PathBuf) =
        cross_file_dir(&[("s.json", "{}"), ("a.yaml", "1: x\n\"1\": y\n")]);
    let expected: [(i32, bool); 2] = [(2, true); 2];
    let actual: [(i32, bool); 2] = [
        vec!["-s", "s.json", "-p", "a.yaml"],
        vec!["--reject-duplicate-keys", "-s", "s.json", "-p", "a.yaml"],
    ]
    .map(|args: Vec<&str>| {
        let (code, _, stderr): (i32, String, String) = cli_validate_args(&path, &args);
        (code, stderr.contains("duplicate mapping key: 1"))
    });
    assert_eq!(expected, actual);
}

#[test]
fn cli_generate_rust_patch_file_with_a_key_given_twice_is_an_error() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        ("s.json", "{}"),
        ("patch.json", r#"{"Veg":{"rename":"A","rename":"B"}}"#),
    ]);
    let expected: (i32, String) = (
        1,
        "error[JSRS08002] invalid-option-value: --cgs-patch patch.json: duplicate field `rename` at line 1 column 29".to_string(),
    );
    let actual: (i32, String) = exit_and_first_error(
        &path,
        &[
            "generate",
            "rust",
            "s.json",
            "-o",
            "out",
            "--cgs-patch",
            "patch.json",
        ],
    );
    assert_eq!(expected, actual);
}

#[test]
fn cli_errors_escape_control_characters_in_a_payloads_keys() {
    let (_dir, path): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"additionalProperties":{"type":"integer"},"propertyNames":{"maxLength":2}}"#,
        ),
        ("a.json", r#"{"\u001b[2J":"x"}"#),
    ]);
    let expected: bool = false;
    let (_, stdout, stderr): (i32, String, String) =
        cli_validate_args(&path, &["-s", "s.json", "-p", "a.json"]);
    let actual: bool = format!("{stdout}{stderr}").contains('\u{1b}');
    assert_eq!(expected, actual, "{stderr}");
}

#[test]
fn cli_errors_escape_control_characters_in_the_keys_of_schemas_and_option_files() {
    let validate: &str = "validate -s s.json -p p.json";
    let messages: &str = "validate -s s.json -p p.json --messages o.json";
    let crates: &str = "generate rust s.json -o out --cgs-crate c@1.0.0";
    let patch: &str = "generate rust s.json -o out --cgs-patch o.json";
    let cases: [(&str, &str, &str, &str); 15] = [
        (
            "JSRS06011",
            r#"{"properties":{"\u001b[31mK":{"$id":"http://x/a"},"q":{"$id":"http://x/a"}}}"#,
            "{}",
            validate,
        ),
        (
            "JSRS06012",
            r#"{"properties":{"\u001b[31mK":{"$anchor":"a"},"q":{"$anchor":"a"}}}"#,
            "{}",
            validate,
        ),
        (
            "JSRS04034",
            r#"{"patternProperties":{"\u001b[31mK(":{}}}"#,
            "{}",
            validate,
        ),
        ("JSRS04037", "{}", r#"{"\u001b[31mK":"x"}"#, messages),
        ("JSRS04037", "{}", r#"{"\u001b[31mK":1}"#, messages),
        (
            "JSRS04037",
            "{}",
            r#"{"AboveMaximum":"{\u001b[31mK}"}"#,
            messages,
        ),
        (
            "JSRS03024",
            "{}",
            r#"{"\u001b[31mK":{"derives":["Hash"]}}"#,
            patch,
        ),
        (
            "JSRS03025",
            "{}",
            r#"{"\u001b[31mK":{"rename":"9"}}"#,
            patch,
        ),
        ("JSRS08002", "{}", r#"{"\u001b[31mK":1}"#, patch),
        ("JSRS08002", "{}", r#"{"\u001b[31mK":{"rename":1}}"#, patch),
        ("JSRS08002", "{}", r#"{"\u001b[31mK":{"derives":1}}"#, patch),
        ("JSRS08002", "{}", r#"{"T":{"\u001b[31mK":1}}"#, patch),
        (
            "x-rust-type",
            r#"{"properties":{"\u001b[31mK":{"x-rust-type":1}}}"#,
            "{}",
            crates,
        ),
        (
            "x-rust-type",
            r#"{"properties":{"\u001b[31mK":{"x-rust-type":{"crate":"c","version":"?","path":"c::T"}}}}"#,
            "{}",
            crates,
        ),
        (
            "x-rust-type",
            r#"{"properties":{"\u001b[31mK":{"x-rust-type":{"crate":"c","version":"1","path":"c::T","parameters":1}}}}"#,
            "{}",
            crates,
        ),
    ];
    for (code, schema, option, args) in cases {
        let (_dir, work_dir): (tempfile::TempDir, PathBuf) =
            cross_file_dir(&[("s.json", schema), ("p.json", "{}"), ("o.json", option)]);
        let output: std::process::Output = Command::new(jsonschemars_bin())
            .current_dir(&work_dir)
            .args(args.split(' '))
            .output()
            .expect("run jsonschemars");
        let stderr: String = String::from_utf8(output.stderr).expect("utf8 stderr");
        let expected: (bool, bool, bool) = (true, true, false);
        let actual: (bool, bool, bool) = (
            stderr.contains(code),
            stderr.contains(r"\u001b[31mK"),
            stderr.contains('\u{1b}'),
        );
        assert_eq!(expected, actual, "{schema} {option}: {stderr}");
    }
}

#[test]
fn cli_lint_help_says_that_referenced_documents_are_not_loaded() {
    let output: std::process::Output = Command::new(jsonschemars_bin())
        .args(["lint", "--help"])
        .output()
        .expect("run jsonschemars");
    let expected: bool = true;
    let actual: bool = String::from_utf8(output.stdout)
        .expect("utf8 stdout")
        .contains("one that a `$ref` names is not loaded");
    assert_eq!(expected, actual);
}

#[test]
fn cli_component_with_a_wrong_value_is_refused_in_an_older_dialect() {
    let (_dir, work_dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "api.json",
            r#"{"openapi":"3.1.0","jsonSchemaDialect":"http://json-schema.org/draft-07/schema#","components":{"schemas":{"Pet":{"minLength":-1}}}}"#,
        ),
        ("p.json", "1"),
    ]);
    let refused: &str = "error[JSRS01003] invalid-keyword-value: api.json: invalid \"minLength\" value -1 at /components/schemas/Pet: expected a non-negative integer";
    let expected: Vec<(&str, i32, String)> = vec![
        ("validate -s api.json -p p.json", 2, refused.to_string()),
        ("generate rust -o out api.json", 1, refused.to_string()),
        ("bundle api.json", 2, refused.to_string()),
    ];
    let actual: Vec<(&str, i32, String)> = expected
        .iter()
        .map(|&(args, _, _)| {
            let (code, line): (i32, String) =
                first_error(&work_dir, &format!("{args} --jss-input-format openapi"));
            (args, code, line)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Draft 6 has no `extends`, so its value there is not checked by draft 3's rules.
#[test]
fn cli_generates_from_a_resource_of_another_draft_below_pattern_properties() {
    let (_dir, work_dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[(
        "s.json",
        r#"{"$schema":"http://json-schema.org/draft-03/schema#","type":"object","patternProperties":{"q":{"properties":{"z":{"$schema":"http://json-schema.org/draft-06/schema#","id":"http://example.com/a","extends":5}}}}}"#,
    )]);
    let expected: (i32, String) = (0, String::new());
    let actual: (i32, String) = first_error(&work_dir, "generate rust -o out s.json");
    assert_eq!(expected, actual);
}

/// Runs `jsonschemars <args>` from `work_dir`: its exit code and the first line it writes to
/// stderr, without the folder `generate` names files in.
fn first_error(work_dir: &Path, args: &str) -> (i32, String) {
    let output: std::process::Output = Command::new(jsonschemars_bin())
        .current_dir(work_dir)
        .args(args.split(' '))
        .output()
        .expect("run jsonschemars");
    let stderr: String = String::from_utf8(output.stderr).expect("utf8 stderr");
    (
        output.status.code().expect("exit code"),
        stderr
            .lines()
            .next()
            .unwrap_or_default()
            .replace(&format!("{}/", work_dir.display()), ""),
    )
}

/// Every command that loads a schema refuses one with the same diagnostic; `lint` reads the
/// document as written and refuses no keyword's value, in any draft.
#[test]
fn cli_draft3_keyword_with_a_wrong_value_is_refused_by_every_command_that_loads_it() {
    let (_dir, work_dir): (tempfile::TempDir, PathBuf) = cross_file_dir(&[
        (
            "s.json",
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","divisibleBy":-1}"#,
        ),
        ("p.json", "1"),
    ]);
    let refused: &str = "error[JSRS01003] invalid-keyword-value: s.json: invalid \"divisibleBy\" value -1 at root: expected a number strictly greater than 0";
    let expected: Vec<(&str, i32, String)> = vec![
        ("validate -s s.json -p p.json", 2, refused.to_string()),
        ("generate rust -o out s.json", 1, refused.to_string()),
        ("canonicalize s.json", 2, refused.to_string()),
        ("bundle s.json", 2, refused.to_string()),
        ("dereference s.json", 2, refused.to_string()),
        ("lint s.json", 0, String::new()),
    ];
    let actual: Vec<(&str, i32, String)> = expected
        .iter()
        .map(|&(args, _, _)| {
            let (code, line): (i32, String) = first_error(&work_dir, args);
            (args, code, line)
        })
        .collect();
    assert_eq!(expected, actual);
}
