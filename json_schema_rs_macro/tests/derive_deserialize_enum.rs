//! Integration test: `#[derive(json_schema_rs_macro::Deserialize)]` on hand-written enums of unit
//! variants. Each variant reads from its serde name as a JSON string (`rename_all`, `rename`, a
//! raw identifier, a deprecated variant) and from nothing else: not the `{"Name": null}` serde's
//! derive also reads, directly, from a `serde_json::Value`, or from serde's buffered copy (an
//! internally tagged variant's field) and borrowed copy (an untagged variant). String errors are
//! serde's derive's, word for word.

#[derive(Debug, PartialEq, json_schema_rs_macro::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    ReadOnly,
    #[serde(rename = "rw")]
    ReadWrite,
    r#Type,
    #[deprecated]
    Old,
}

/// The same enum through serde's own derive, to compare string errors.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SerdeMode {
    ReadOnly,
    #[serde(rename = "rw")]
    ReadWrite,
    r#Type,
    Old,
}

#[derive(Debug, PartialEq, json_schema_rs_macro::Deserialize)]
enum Never {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, json_schema_rs_macro::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Key {
    Left,
    Right,
}

/// Reads its `mode` from serde's buffered copy.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "kind")]
enum Tagged {
    Job { mode: Mode },
}

/// Reads its `Mode` from serde's borrowed copy, after the number fails.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(untagged)]
enum Either {
    Number(u8),
    Mode(Mode),
}

/// The error of reading `json` into `T`, as text.
fn error<T: serde::de::DeserializeOwned + std::fmt::Debug>(json: &str) -> String {
    serde_json::from_str::<T>(json).unwrap_err().to_string()
}

#[test]
#[expect(deprecated)]
fn variants_read_from_their_serde_names() {
    let expected: Vec<Mode> = vec![Mode::ReadOnly, Mode::ReadWrite, Mode::r#Type, Mode::Old];
    let actual: Vec<Mode> = serde_json::from_str(r#"["read-only", "rw", "type", "old"]"#).unwrap();
    assert_eq!(expected, actual);
}

#[test]
fn rust_names_and_renamed_away_names_are_unknown_as_with_serde() {
    let inputs: [&str; 3] = [r#""ReadOnly""#, r#""read-write""#, r#""""#];
    let expected: Vec<String> = inputs
        .iter()
        .map(|json: &&str| error::<SerdeMode>(json))
        .collect();
    let actual: Vec<String> = inputs
        .iter()
        .map(|json: &&str| error::<Mode>(json))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn unknown_variant_message_lists_every_name() {
    let expected: &str =
        "unknown variant `x`, expected one of `read-only`, `rw`, `type`, `old` at line 1 column 3";
    let actual: String = error::<Mode>(r#""x""#);
    assert_eq!(expected, actual);
}

#[test]
fn unit_variant_map_is_rejected_where_serde_accepts_it() {
    let serde: SerdeMode = serde_json::from_str(r#"{"rw": null}"#).unwrap();
    let expected: (SerdeMode, Vec<String>) = (
        SerdeMode::ReadWrite,
        vec![
            "invalid type: map, expected enum Mode at line 1 column 0".to_string(),
            "invalid type: map, expected enum Mode at line 1 column 0".to_string(),
        ],
    );
    let actual: (SerdeMode, Vec<String>) = (
        serde,
        [r#"{"rw": null}"#, r#"{"rw": {}}"#]
            .iter()
            .map(|json: &&str| error::<Mode>(json))
            .collect(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn other_types_are_invalid_types() {
    let expected: Vec<String> = vec![
        "invalid type: null, expected enum Mode at line 1 column 4".to_string(),
        "invalid type: boolean `true`, expected enum Mode at line 1 column 4".to_string(),
        "invalid type: integer `0`, expected enum Mode at line 1 column 1".to_string(),
        "invalid type: sequence, expected enum Mode at line 1 column 0".to_string(),
    ];
    let actual: Vec<String> = ["null", "true", "0", r#"["rw"]"#]
        .iter()
        .map(|json: &&str| error::<Mode>(json))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn from_value_reads_string_and_rejects_map() {
    let read: Mode = serde_json::from_value(serde_json::json!("rw")).unwrap();
    let map: String = serde_json::from_value::<Mode>(serde_json::json!({"rw": null}))
        .unwrap_err()
        .to_string();
    let expected: (Mode, &str) = (Mode::ReadWrite, "invalid type: map, expected enum Mode");
    let actual: (Mode, &str) = (read, map.as_str());
    assert_eq!(expected, actual);
}

#[test]
fn buffered_copy_reads_string_and_rejects_map() {
    let read: Tagged = serde_json::from_str(r#"{"kind": "Job", "mode": "type"}"#).unwrap();
    let expected: (Tagged, bool, bool) = (Tagged::Job { mode: Mode::r#Type }, false, false);
    let actual: (Tagged, bool, bool) = (
        read,
        serde_json::from_str::<Tagged>(r#"{"kind": "Job", "mode": {"type": null}}"#).is_ok(),
        serde_json::from_str::<Tagged>(r#"{"kind": "Job", "mode": {"type": {}}}"#).is_ok(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn borrowed_copy_reads_string_and_rejects_map() {
    let expected: (Either, Either, bool) = (Either::Number(3), Either::Mode(Mode::ReadOnly), false);
    let actual: (Either, Either, bool) = (
        serde_json::from_str("3").unwrap(),
        serde_json::from_str(r#""read-only""#).unwrap(),
        serde_json::from_str::<Either>(r#"{"read-only": null}"#).is_ok(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn map_key_reads_its_name() {
    let read: std::collections::BTreeMap<Key, u8> =
        serde_json::from_str(r#"{"right": 1, "left": 2}"#).unwrap();
    let expected: (Vec<(Key, u8)>, bool) = (vec![(Key::Left, 2), (Key::Right, 1)], false);
    let actual: (Vec<(Key, u8)>, bool) = (
        read.into_iter().collect(),
        serde_json::from_str::<std::collections::BTreeMap<Key, u8>>(r#"{"up": 1}"#).is_ok(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn empty_enum_rejects_every_string_as_serde_does() {
    #[derive(Debug, serde::Deserialize)]
    enum SerdeNever {}
    let expected: String = error::<SerdeNever>(r#""a""#);
    let actual: String = error::<Never>(r#""a""#);
    assert_eq!(expected, actual);
}
