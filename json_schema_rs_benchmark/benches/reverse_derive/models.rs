//! Stress models for the reverse-codegen bench (`benches/reverse_derive/main.rs`): a wide struct, a
//! flatten chain, wide tagged enums and generic instantiations. Each is one bench model, whose root
//! type is named in the bench. Edit by hand; the expansion golden
//! (`json_schema_rs_macro/tests/fixtures/expansion_golden.tsv`) lists these types too.

use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Two hundred fields of every common shape: plain, constrained, optional, renamed, defaulted.
#[derive(Deserialize, ToJsonSchema)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a stress model: every common field shape"
)]
pub struct Wide {
    /// Field 0.
    pub f0: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f1: u32,
    pub f2: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f3: Vec<String>,
    #[serde(rename = "field-4")]
    pub f4: bool,
    #[serde(default)]
    pub f5: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f6: String,
    pub f7: BTreeMap<String, u16>,
    /// Field 8.
    pub f8: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f9: u32,
    pub f10: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f11: Vec<String>,
    #[serde(rename = "field-12")]
    pub f12: bool,
    #[serde(default)]
    pub f13: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f14: String,
    pub f15: BTreeMap<String, u16>,
    /// Field 16.
    pub f16: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f17: u32,
    pub f18: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f19: Vec<String>,
    #[serde(rename = "field-20")]
    pub f20: bool,
    #[serde(default)]
    pub f21: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f22: String,
    pub f23: BTreeMap<String, u16>,
    /// Field 24.
    pub f24: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f25: u32,
    pub f26: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f27: Vec<String>,
    #[serde(rename = "field-28")]
    pub f28: bool,
    #[serde(default)]
    pub f29: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f30: String,
    pub f31: BTreeMap<String, u16>,
    /// Field 32.
    pub f32: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f33: u32,
    pub f34: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f35: Vec<String>,
    #[serde(rename = "field-36")]
    pub f36: bool,
    #[serde(default)]
    pub f37: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f38: String,
    pub f39: BTreeMap<String, u16>,
    /// Field 40.
    pub f40: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f41: u32,
    pub f42: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f43: Vec<String>,
    #[serde(rename = "field-44")]
    pub f44: bool,
    #[serde(default)]
    pub f45: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f46: String,
    pub f47: BTreeMap<String, u16>,
    /// Field 48.
    pub f48: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f49: u32,
    pub f50: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f51: Vec<String>,
    #[serde(rename = "field-52")]
    pub f52: bool,
    #[serde(default)]
    pub f53: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f54: String,
    pub f55: BTreeMap<String, u16>,
    /// Field 56.
    pub f56: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f57: u32,
    pub f58: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f59: Vec<String>,
    #[serde(rename = "field-60")]
    pub f60: bool,
    #[serde(default)]
    pub f61: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f62: String,
    pub f63: BTreeMap<String, u16>,
    /// Field 64.
    pub f64: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f65: u32,
    pub f66: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f67: Vec<String>,
    #[serde(rename = "field-68")]
    pub f68: bool,
    #[serde(default)]
    pub f69: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f70: String,
    pub f71: BTreeMap<String, u16>,
    /// Field 72.
    pub f72: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f73: u32,
    pub f74: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f75: Vec<String>,
    #[serde(rename = "field-76")]
    pub f76: bool,
    #[serde(default)]
    pub f77: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f78: String,
    pub f79: BTreeMap<String, u16>,
    /// Field 80.
    pub f80: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f81: u32,
    pub f82: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f83: Vec<String>,
    #[serde(rename = "field-84")]
    pub f84: bool,
    #[serde(default)]
    pub f85: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f86: String,
    pub f87: BTreeMap<String, u16>,
    /// Field 88.
    pub f88: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f89: u32,
    pub f90: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f91: Vec<String>,
    #[serde(rename = "field-92")]
    pub f92: bool,
    #[serde(default)]
    pub f93: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f94: String,
    pub f95: BTreeMap<String, u16>,
    /// Field 96.
    pub f96: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f97: u32,
    pub f98: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f99: Vec<String>,
    #[serde(rename = "field-100")]
    pub f100: bool,
    #[serde(default)]
    pub f101: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f102: String,
    pub f103: BTreeMap<String, u16>,
    /// Field 104.
    pub f104: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f105: u32,
    pub f106: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f107: Vec<String>,
    #[serde(rename = "field-108")]
    pub f108: bool,
    #[serde(default)]
    pub f109: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f110: String,
    pub f111: BTreeMap<String, u16>,
    /// Field 112.
    pub f112: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f113: u32,
    pub f114: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f115: Vec<String>,
    #[serde(rename = "field-116")]
    pub f116: bool,
    #[serde(default)]
    pub f117: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f118: String,
    pub f119: BTreeMap<String, u16>,
    /// Field 120.
    pub f120: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f121: u32,
    pub f122: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f123: Vec<String>,
    #[serde(rename = "field-124")]
    pub f124: bool,
    #[serde(default)]
    pub f125: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f126: String,
    pub f127: BTreeMap<String, u16>,
    /// Field 128.
    pub f128: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f129: u32,
    pub f130: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f131: Vec<String>,
    #[serde(rename = "field-132")]
    pub f132: bool,
    #[serde(default)]
    pub f133: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f134: String,
    pub f135: BTreeMap<String, u16>,
    /// Field 136.
    pub f136: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f137: u32,
    pub f138: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f139: Vec<String>,
    #[serde(rename = "field-140")]
    pub f140: bool,
    #[serde(default)]
    pub f141: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f142: String,
    pub f143: BTreeMap<String, u16>,
    /// Field 144.
    pub f144: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f145: u32,
    pub f146: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f147: Vec<String>,
    #[serde(rename = "field-148")]
    pub f148: bool,
    #[serde(default)]
    pub f149: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f150: String,
    pub f151: BTreeMap<String, u16>,
    /// Field 152.
    pub f152: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f153: u32,
    pub f154: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f155: Vec<String>,
    #[serde(rename = "field-156")]
    pub f156: bool,
    #[serde(default)]
    pub f157: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f158: String,
    pub f159: BTreeMap<String, u16>,
    /// Field 160.
    pub f160: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f161: u32,
    pub f162: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f163: Vec<String>,
    #[serde(rename = "field-164")]
    pub f164: bool,
    #[serde(default)]
    pub f165: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f166: String,
    pub f167: BTreeMap<String, u16>,
    /// Field 168.
    pub f168: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f169: u32,
    pub f170: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f171: Vec<String>,
    #[serde(rename = "field-172")]
    pub f172: bool,
    #[serde(default)]
    pub f173: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f174: String,
    pub f175: BTreeMap<String, u16>,
    /// Field 176.
    pub f176: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f177: u32,
    pub f178: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f179: Vec<String>,
    #[serde(rename = "field-180")]
    pub f180: bool,
    #[serde(default)]
    pub f181: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f182: String,
    pub f183: BTreeMap<String, u16>,
    /// Field 184.
    pub f184: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f185: u32,
    pub f186: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f187: Vec<String>,
    #[serde(rename = "field-188")]
    pub f188: bool,
    #[serde(default)]
    pub f189: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f190: String,
    pub f191: BTreeMap<String, u16>,
    /// Field 192.
    pub f192: String,
    #[json_schema(minimum = 0, maximum = 1000)]
    pub f193: u32,
    pub f194: Option<i64>,
    #[json_schema(min_items = 1, unique_items)]
    pub f195: Vec<String>,
    #[serde(rename = "field-196")]
    pub f196: bool,
    #[serde(default)]
    pub f197: f64,
    #[json_schema(min_length = 1, max_length = 64, pattern = "^[a-z]+$")]
    pub f198: String,
    pub f199: BTreeMap<String, u16>,
}

/// Eight structs, each flattening the next, and a map of the keys none of them reads.
#[derive(Deserialize, ToJsonSchema)]
pub struct FlattenChain {
    pub id: String,
    #[serde(flatten)]
    pub level: Level1,
    #[serde(flatten)]
    pub rest: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level1 {
    pub name_1: String,
    pub count_1: Option<u32>,
    #[serde(flatten)]
    pub level: Level2,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level2 {
    pub name_2: String,
    pub count_2: Option<u32>,
    #[serde(flatten)]
    pub level: Level3,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level3 {
    pub name_3: String,
    pub count_3: Option<u32>,
    #[serde(flatten)]
    pub level: Level4,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level4 {
    pub name_4: String,
    pub count_4: Option<u32>,
    #[serde(flatten)]
    pub level: Level5,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level5 {
    pub name_5: String,
    pub count_5: Option<u32>,
    #[serde(flatten)]
    pub level: Level6,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level6 {
    pub name_6: String,
    pub count_6: Option<u32>,
    #[serde(flatten)]
    pub level: Level7,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level7 {
    pub name_7: String,
    pub count_7: Option<u32>,
    #[serde(flatten)]
    pub level: Level8,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Level8 {
    pub name_8: String,
    pub count_8: Option<u32>,
}

/// Fifty variants under each tagging: internal, adjacent and external.
#[derive(Deserialize, ToJsonSchema)]
pub struct TaggedEnums {
    pub internal: Internal,
    pub adjacent: Adjacent,
    pub external: External,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Internal {
    Variant0,
    Variant1 { a: u32, b: String },
    Variant2 { a: u32, b: String },
    Variant3,
    Variant4 { a: u32, b: String },
    Variant5 { a: u32, b: String },
    Variant6,
    Variant7 { a: u32, b: String },
    Variant8 { a: u32, b: String },
    Variant9,
    Variant10 { a: u32, b: String },
    Variant11 { a: u32, b: String },
    Variant12,
    Variant13 { a: u32, b: String },
    Variant14 { a: u32, b: String },
    Variant15,
    Variant16 { a: u32, b: String },
    Variant17 { a: u32, b: String },
    Variant18,
    Variant19 { a: u32, b: String },
    Variant20 { a: u32, b: String },
    Variant21,
    Variant22 { a: u32, b: String },
    Variant23 { a: u32, b: String },
    Variant24,
    Variant25 { a: u32, b: String },
    Variant26 { a: u32, b: String },
    Variant27,
    Variant28 { a: u32, b: String },
    Variant29 { a: u32, b: String },
    Variant30,
    Variant31 { a: u32, b: String },
    Variant32 { a: u32, b: String },
    Variant33,
    Variant34 { a: u32, b: String },
    Variant35 { a: u32, b: String },
    Variant36,
    Variant37 { a: u32, b: String },
    Variant38 { a: u32, b: String },
    Variant39,
    Variant40 { a: u32, b: String },
    Variant41 { a: u32, b: String },
    Variant42,
    Variant43 { a: u32, b: String },
    Variant44 { a: u32, b: String },
    Variant45,
    Variant46 { a: u32, b: String },
    Variant47 { a: u32, b: String },
    Variant48,
    Variant49 { a: u32, b: String },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
pub enum Adjacent {
    Variant0,
    Variant1(u32),
    Variant2 { x: f64, y: Option<String> },
    Variant3,
    Variant4(u32),
    Variant5 { x: f64, y: Option<String> },
    Variant6,
    Variant7(u32),
    Variant8 { x: f64, y: Option<String> },
    Variant9,
    Variant10(u32),
    Variant11 { x: f64, y: Option<String> },
    Variant12,
    Variant13(u32),
    Variant14 { x: f64, y: Option<String> },
    Variant15,
    Variant16(u32),
    Variant17 { x: f64, y: Option<String> },
    Variant18,
    Variant19(u32),
    Variant20 { x: f64, y: Option<String> },
    Variant21,
    Variant22(u32),
    Variant23 { x: f64, y: Option<String> },
    Variant24,
    Variant25(u32),
    Variant26 { x: f64, y: Option<String> },
    Variant27,
    Variant28(u32),
    Variant29 { x: f64, y: Option<String> },
    Variant30,
    Variant31(u32),
    Variant32 { x: f64, y: Option<String> },
    Variant33,
    Variant34(u32),
    Variant35 { x: f64, y: Option<String> },
    Variant36,
    Variant37(u32),
    Variant38 { x: f64, y: Option<String> },
    Variant39,
    Variant40(u32),
    Variant41 { x: f64, y: Option<String> },
    Variant42,
    Variant43(u32),
    Variant44 { x: f64, y: Option<String> },
    Variant45,
    Variant46(u32),
    Variant47 { x: f64, y: Option<String> },
    Variant48,
    Variant49(u32),
}

#[derive(Deserialize, ToJsonSchema)]
pub enum External {
    Variant0,
    Variant1(String),
    Variant2 { n: i32 },
    Variant3,
    Variant4(String),
    Variant5 { n: i32 },
    Variant6,
    Variant7(String),
    Variant8 { n: i32 },
    Variant9,
    Variant10(String),
    Variant11 { n: i32 },
    Variant12,
    Variant13(String),
    Variant14 { n: i32 },
    Variant15,
    Variant16(String),
    Variant17 { n: i32 },
    Variant18,
    Variant19(String),
    Variant20 { n: i32 },
    Variant21,
    Variant22(String),
    Variant23 { n: i32 },
    Variant24,
    Variant25(String),
    Variant26 { n: i32 },
    Variant27,
    Variant28(String),
    Variant29 { n: i32 },
    Variant30,
    Variant31(String),
    Variant32 { n: i32 },
    Variant33,
    Variant34(String),
    Variant35 { n: i32 },
    Variant36,
    Variant37(String),
    Variant38 { n: i32 },
    Variant39,
    Variant40(String),
    Variant41 { n: i32 },
    Variant42,
    Variant43(String),
    Variant44 { n: i32 },
    Variant45,
    Variant46(String),
    Variant47 { n: i32 },
    Variant48,
    Variant49(String),
}

/// Generic types instantiated with several arguments, nested and recursive.
#[derive(Deserialize, ToJsonSchema)]
pub struct Catalog {
    pub users: Page<User>,
    pub orders: Page<Order>,
    pub pages: Page<Page<Order>>,
    pub pairs: Vec<Pair<User, Order>>,
    pub tree: Tree<User>,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
    pub total: u64,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Pair<A, B> {
    pub left: A,
    pub right: B,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Tree<T> {
    pub value: T,
    pub children: Vec<Tree<T>>,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct User {
    pub id: u64,
    pub name: String,
}

#[derive(Deserialize, ToJsonSchema)]
pub struct Order {
    pub id: u64,
    pub user: User,
    pub amount: f64,
}
