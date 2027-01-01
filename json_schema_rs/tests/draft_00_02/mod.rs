//! The official metaschemas of drafts 0 to 2, as published at `http://json-schema.org/draft-0N/`:
//! `schema`, `hyper-schema` and `links`.

/// Each draft's number, which the functions below take.
pub const DRAFTS: [u8; 3] = [0, 1, 2];

/// The official `schema` of draft `draft`.
pub fn schema_text(draft: u8) -> &'static str {
    match draft {
        0 => include_str!("schema-00.json"),
        1 => include_str!("schema-01.json"),
        _ => include_str!("schema-02.json"),
    }
}

/// The official `hyper-schema` of draft `draft`.
pub fn hyper_schema_text(draft: u8) -> &'static str {
    match draft {
        0 => include_str!("hyper-schema-00.json"),
        1 => include_str!("hyper-schema-01.json"),
        _ => include_str!("hyper-schema-02.json"),
    }
}

/// The official `links` of draft `draft`, which its `hyper-schema` refers to.
pub fn links_text(draft: u8) -> &'static str {
    match draft {
        0 => include_str!("links-00.json"),
        1 => include_str!("links-01.json"),
        _ => include_str!("links-02.json"),
    }
}
