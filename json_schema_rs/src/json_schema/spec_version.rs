//! JSON Schema specification version.

use std::fmt;

/// JSON Schema specification version. One variant per vendored spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecVersion {
    Draft00,
    Draft01,
    Draft02,
    Draft03,
    Draft04,
    Draft05,
    Draft06,
    Draft07,
    Draft201909,
    Draft202012,
}

impl SpecVersion {
    /// Returns the canonical meta-schema URI for this draft (e.g. for use in `$schema`).
    ///
    /// URIs match the local specs (draft-00 through 2020-12). Drafts 00–02 have hyper-schema
    /// URIs; draft-03 onward have `schema#` or `draft/YYYY-MM/schema`.
    #[must_use]
    pub fn schema_uri(self) -> &'static str {
        match self {
            SpecVersion::Draft00 => "http://json-schema.org/draft-00/hyper-schema#",
            SpecVersion::Draft01 => "http://json-schema.org/draft-01/hyper-schema#",
            SpecVersion::Draft02 => "http://json-schema.org/draft-02/hyper-schema#",
            SpecVersion::Draft03 => "http://json-schema.org/draft-03/schema#",
            SpecVersion::Draft04 => "http://json-schema.org/draft-04/schema#",
            SpecVersion::Draft05 => "http://json-schema.org/draft-05/schema#",
            SpecVersion::Draft06 => "http://json-schema.org/draft-06/schema#",
            SpecVersion::Draft07 => "http://json-schema.org/draft-07/schema#",
            SpecVersion::Draft201909 => "https://json-schema.org/draft/2019-09/schema",
            SpecVersion::Draft202012 => "https://json-schema.org/draft/2020-12/schema",
        }
    }

    /// The draft whose meta-schema `uri` names, if it names one: [`schema_uri`](Self::schema_uri)
    /// with or without a trailing empty fragment (`#`). Every reader of `$schema` (registry,
    /// validator, metaschema check, codegen, reverse codegen) decides the dialect here.
    ///
    /// The empty fragment is optional because `application/schema+json` defines a URI with an
    /// empty fragment as the same resource as the URI without it (2019-09 core §8.2.1 lets an
    /// implementation remove it; 2020-12 core §8.2.1 calls the URI without it canonical). So
    /// `http://json-schema.org/draft-07/schema` names draft 7 and
    /// `https://json-schema.org/draft/2020-12/schema#` names 2020-12. Nothing else is
    /// normalised: another scheme, a trailing slash, surrounding whitespace or a second `#` is a
    /// different URI, so it names no standard meta-schema (`None`). The legacy draft-04 URI
    /// `http://json-schema.org/schema#` names draft 4. Drafts 0 to 2 are named by their schema and
    /// by their hyper-schema, which extends it and alone defines `$ref`.
    #[must_use]
    pub fn from_schema_uri(uri: &str) -> Option<SpecVersion> {
        match uri.strip_suffix('#').unwrap_or(uri) {
            "http://json-schema.org/draft-00/schema"
            | "http://json-schema.org/draft-00/hyper-schema" => Some(SpecVersion::Draft00),
            "http://json-schema.org/draft-01/schema"
            | "http://json-schema.org/draft-01/hyper-schema" => Some(SpecVersion::Draft01),
            "http://json-schema.org/draft-02/schema"
            | "http://json-schema.org/draft-02/hyper-schema" => Some(SpecVersion::Draft02),
            "http://json-schema.org/draft-03/schema" => Some(SpecVersion::Draft03),
            "http://json-schema.org/draft-04/schema" | "http://json-schema.org/schema" => {
                Some(SpecVersion::Draft04)
            }
            "http://json-schema.org/draft-05/schema" => Some(SpecVersion::Draft05),
            "http://json-schema.org/draft-06/schema" => Some(SpecVersion::Draft06),
            "http://json-schema.org/draft-07/schema" => Some(SpecVersion::Draft07),
            "https://json-schema.org/draft/2019-09/schema" => Some(SpecVersion::Draft201909),
            "https://json-schema.org/draft/2020-12/schema" => Some(SpecVersion::Draft202012),
            _ => None,
        }
    }
}

impl fmt::Display for SpecVersion {
    /// The draft's name, e.g. `JSON Schema Draft 2020-12` or `JSON Schema Draft 4`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name: &str = match self {
            SpecVersion::Draft00 => "0",
            SpecVersion::Draft01 => "1",
            SpecVersion::Draft02 => "2",
            SpecVersion::Draft03 => "3",
            SpecVersion::Draft04 => "4",
            SpecVersion::Draft05 => "5",
            SpecVersion::Draft06 => "6",
            SpecVersion::Draft07 => "7",
            SpecVersion::Draft201909 => "2019-09",
            SpecVersion::Draft202012 => "2020-12",
        };
        write!(f, "JSON Schema Draft {name}")
    }
}

#[cfg(test)]
mod tests {
    use crate::json_schema::SpecVersion;
    use crate::json_schema::dialect::ResolvedDialect;
    use crate::json_schema::json_schema::JsonSchema;
    use crate::json_schema::settings::{JsonSchemaSettings, resolve_dialect};

    #[test]
    fn display_names_each_draft() {
        let expected: Vec<&str> = vec!["JSON Schema Draft 4", "JSON Schema Draft 2020-12"];
        let actual: Vec<String> = [SpecVersion::Draft04, SpecVersion::Draft202012]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    /// Without `$schema`, default settings resolve to the same dialect as pinning Draft 2020-12.
    #[test]
    fn default_settings_resolve_to_draft202012() {
        let schema: JsonSchema = JsonSchema::default();
        let expected: ResolvedDialect = resolve_dialect(
            &schema,
            &JsonSchemaSettings::builder()
                .forced_spec_version(SpecVersion::Draft202012)
                .build(),
        )
        .expect("resolve");
        let actual: ResolvedDialect =
            resolve_dialect(&schema, &JsonSchemaSettings::default()).expect("resolve");
        assert_eq!(expected, actual);
    }

    // --- schema_uri() exhaustive: one expected URI per variant ---

    #[test]
    fn schema_uri_draft00() {
        let expected: &str = "http://json-schema.org/draft-00/hyper-schema#";
        let actual: &str = SpecVersion::Draft00.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft01() {
        let expected: &str = "http://json-schema.org/draft-01/hyper-schema#";
        let actual: &str = SpecVersion::Draft01.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft02() {
        let expected: &str = "http://json-schema.org/draft-02/hyper-schema#";
        let actual: &str = SpecVersion::Draft02.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft03() {
        let expected: &str = "http://json-schema.org/draft-03/schema#";
        let actual: &str = SpecVersion::Draft03.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft04() {
        let expected: &str = "http://json-schema.org/draft-04/schema#";
        let actual: &str = SpecVersion::Draft04.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft05() {
        let expected: &str = "http://json-schema.org/draft-05/schema#";
        let actual: &str = SpecVersion::Draft05.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft06() {
        let expected: &str = "http://json-schema.org/draft-06/schema#";
        let actual: &str = SpecVersion::Draft06.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft07() {
        let expected: &str = "http://json-schema.org/draft-07/schema#";
        let actual: &str = SpecVersion::Draft07.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft201909() {
        let expected: &str = "https://json-schema.org/draft/2019-09/schema";
        let actual: &str = SpecVersion::Draft201909.schema_uri();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uri_draft202012() {
        let expected: &str = "https://json-schema.org/draft/2020-12/schema";
        let actual: &str = SpecVersion::Draft202012.schema_uri();
        assert_eq!(expected, actual);
    }

    // --- from_schema_uri() round-trip: every variant ---

    #[test]
    fn from_schema_uri_round_trip_draft00() {
        let v: SpecVersion = SpecVersion::Draft00;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft01() {
        let v: SpecVersion = SpecVersion::Draft01;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft02() {
        let v: SpecVersion = SpecVersion::Draft02;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft03() {
        let v: SpecVersion = SpecVersion::Draft03;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft04() {
        let v: SpecVersion = SpecVersion::Draft04;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft05() {
        let v: SpecVersion = SpecVersion::Draft05;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft06() {
        let v: SpecVersion = SpecVersion::Draft06;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft07() {
        let v: SpecVersion = SpecVersion::Draft07;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft201909() {
        let v: SpecVersion = SpecVersion::Draft201909;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_round_trip_draft202012() {
        let v: SpecVersion = SpecVersion::Draft202012;
        let expected: Option<SpecVersion> = Some(v);
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri(v.schema_uri());
        assert_eq!(expected, actual);
    }

    // --- from_schema_uri() from string: canonical URIs ---

    #[test]
    fn from_schema_uri_canonical_2020_12() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft202012);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("https://json-schema.org/draft/2020-12/schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_canonical_2019_09() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft201909);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("https://json-schema.org/draft/2019-09/schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_canonical_draft07() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft07);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("http://json-schema.org/draft-07/schema#");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_canonical_draft04() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft04);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("http://json-schema.org/draft-04/schema#");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_legacy_draft04_schema_hash() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft04);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("http://json-schema.org/schema#");
        assert_eq!(expected, actual);
    }

    // --- Unknown / invalid ---

    #[test]
    fn from_schema_uri_empty_returns_none() {
        let expected: Option<SpecVersion> = None;
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_whitespace_only_returns_none() {
        let expected: Option<SpecVersion> = None;
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri("   ");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_unknown_returns_none() {
        let expected: Option<SpecVersion> = None;
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("https://unknown.example.com/schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_malformed_returns_none() {
        let expected: Option<SpecVersion> = None;
        let actual: Option<SpecVersion> = SpecVersion::from_schema_uri("not-a-uri");
        assert_eq!(expected, actual);
    }

    // --- from_schema_uri() and the empty fragment ---

    const ALL: [SpecVersion; 10] = [
        SpecVersion::Draft00,
        SpecVersion::Draft01,
        SpecVersion::Draft02,
        SpecVersion::Draft03,
        SpecVersion::Draft04,
        SpecVersion::Draft05,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];

    #[test]
    fn from_schema_uri_accepts_every_meta_schema_uri_without_an_empty_fragment() {
        let expected: Vec<Option<SpecVersion>> = ALL.iter().copied().map(Some).collect();
        let actual: Vec<Option<SpecVersion>> = ALL
            .iter()
            .map(|v| {
                let uri: &str = v.schema_uri();
                SpecVersion::from_schema_uri(uri.strip_suffix('#').unwrap_or(uri))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_accepts_every_meta_schema_uri_with_an_empty_fragment() {
        let expected: Vec<Option<SpecVersion>> = ALL.iter().copied().map(Some).collect();
        let actual: Vec<Option<SpecVersion>> = ALL
            .iter()
            .map(|v| {
                let uri: &str = v.schema_uri();
                let with_fragment: String = format!("{}#", uri.strip_suffix('#').unwrap_or(uri));
                SpecVersion::from_schema_uri(&with_fragment)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_draft07_without_empty_fragment() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft07);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("http://json-schema.org/draft-07/schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_2020_12_with_empty_fragment() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft202012);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("https://json-schema.org/draft/2020-12/schema#");
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_schema_uri_legacy_draft04_without_empty_fragment() {
        let expected: Option<SpecVersion> = Some(SpecVersion::Draft04);
        let actual: Option<SpecVersion> =
            SpecVersion::from_schema_uri("http://json-schema.org/schema");
        assert_eq!(expected, actual);
    }

    /// Only an empty fragment is optional: every other spelling is a different URI.
    #[test]
    fn from_schema_uri_rejects_near_misses() {
        let uris: [&str; 14] = [
            "https://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft-07/schema",
            "http://json-schema.org/draft/2020-12/schema",
            "http://json-schema.org/draft-07/schema/",
            "http://json-schema.org/draft-07/schema/#",
            "https://json-schema.org/draft/2020-12/schema/",
            "http://json-schema.org/draft-07/schema##",
            "https://json-schema.org/draft/2020-12/schema##",
            "http://json-schema.org/draft-07/schema#/",
            "https://json-schema.org/draft/2020-12/schema#meta",
            " http://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft/2020-12/schema ",
            "https://json-schema.org/draft/2020-12/schema?",
            "#",
        ];
        let expected: Vec<Option<SpecVersion>> = vec![None; uris.len()];
        let actual: Vec<Option<SpecVersion>> = uris
            .iter()
            .map(|uri| SpecVersion::from_schema_uri(uri))
            .collect();
        assert_eq!(expected, actual);
    }
}
