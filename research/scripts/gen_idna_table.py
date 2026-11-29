"""Generate the Unicode tables of the `hostname` / `idn-hostname` formats from the Unicode Character
Database and the UTS 46 IDNA mapping table (Unicode 17.0):

- json_schema_rs/src/validator/format/idna_table.rs: the IDNA2008 (RFC 5892) code point table,
  with the properties the contextual rules (RFC 5892 Appendix A) and the Bidi rule (RFC 5893)
  read;
- json_schema_rs/src/validator/format/uts46_table.rs: the UTS 46 section 5 mapping step;
- json_schema_rs/src/validator/format/nfc_table.rs: Normalization Form C (UAX 15).

Usage: python3 research/scripts/gen_idna_table.py <UCD directory> <IdnaMappingTable.txt> <output directory>

The UCD directory holds UnicodeData.txt, DerivedNormalizationProps.txt, DerivedCoreProperties.txt,
Scripts.txt and extracted/{DerivedJoiningType,DerivedBidiClass}.txt from
https://www.unicode.org/Public/17.0.0/ucd/; IdnaMappingTable.txt is
https://www.unicode.org/Public/17.0.0/idna/IdnaMappingTable.txt. The three files are written whole
into the output directory (json_schema_rs/src/validator/format/).
"""
import os
import sys

UCD, IDNA_MAPPING_TABLE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
UNICODE_VERSION = "17.0"
MAX_CP = 0x110000


def parse_prop_file(path, wanted=None):
    out = {}
    for line in open(path, encoding="utf-8"):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        fields = [f.strip() for f in line.split(";")]
        rng, val = fields[0], fields[1]
        if wanted and val not in wanted:
            continue
        if ".." in rng:
            a, b = rng.split("..")
            a, b = int(a, 16), int(b, 16)
        else:
            a = b = int(rng, 16)
        for cp in range(a, b + 1):
            out[cp] = val
    return out


def parse_qc(path, prop):
    """Code points whose `prop` (e.g. NFC_QC) is N or M."""
    out = {}
    for line in open(path, encoding="utf-8"):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        fields = [f.strip() for f in line.split(";")]
        if len(fields) < 3 or fields[1] != prop:
            continue
        rng = fields[0]
        a, b = (rng.split("..") + [rng])[:2] if ".." in rng else (rng, rng)
        for cp in range(int(a, 16), int(b, 16) + 1):
            out[cp] = fields[2]
    return out


gc = {}
ccc = {}
decomposition = {}
first = None
for line in open(f"{UCD}/UnicodeData.txt", encoding="utf-8"):
    f = line.split(";")
    cp = int(f[0], 16)
    name = f[1]
    if name.endswith(", First>"):
        first = cp
        continue
    if name.endswith(", Last>"):
        for c in range(first, cp + 1):
            gc[c] = f[2]
            ccc[c] = int(f[3])
        continue
    gc[cp] = f[2]
    ccc[cp] = int(f[3])
    # Canonical decompositions only: compatibility ones start with a `<tag>`.
    if f[5] and not f[5].startswith("<"):
        decomposition[cp] = [int(x, 16) for x in f[5].split()]

cwkcf = parse_prop_file(f"{UCD}/DerivedNormalizationProps.txt", {"Changes_When_NFKC_Casefolded"})
full_composition_exclusion = parse_prop_file(
    f"{UCD}/DerivedNormalizationProps.txt", {"Full_Composition_Exclusion"}
)
nfc_qc = parse_qc(f"{UCD}/DerivedNormalizationProps.txt", "NFC_QC")
di = parse_prop_file(f"{UCD}/DerivedCoreProperties.txt", {"Default_Ignorable_Code_Point"})
scripts = parse_prop_file(f"{UCD}/Scripts.txt", {"Greek", "Hebrew", "Hiragana", "Katakana", "Han"})
jt = parse_prop_file(f"{UCD}/extracted/DerivedJoiningType.txt", {"L", "D", "R", "T"})
bidi = parse_prop_file(f"{UCD}/extracted/DerivedBidiClass.txt")

# --- IDNA2008 (RFC 5892 section 3) -----------------------------------------------------------

EXC_PVALID = {0x00DF, 0x03C2, 0x06FD, 0x06FE, 0x0F0B, 0x3007}
EXC_CONTEXTO = {0x00B7, 0x0375, 0x05F3, 0x05F4, 0x30FB} | set(range(0x0660, 0x066A)) | set(range(0x06F0, 0x06FA))
EXC_DISALLOWED = {0x0640, 0x07FA, 0x302E, 0x302F, 0x3031, 0x3032, 0x3033, 0x3034, 0x3035, 0x303B}
OLD_HANGUL = [(0x1100, 0x115F), (0xA960, 0xA97C), (0x1160, 0x11A7), (0xD7B0, 0xD7C6), (0x11A8, 0x11FF), (0xD7CB, 0xD7FB)]
IGNORABLE_BLOCKS = [(0x20D0, 0x20FF), (0x1D100, 0x1D1FF), (0x1D200, 0x1D24F)]
WHITE_SPACE = {0x9, 0xA, 0xB, 0xC, 0xD, 0x20, 0x85, 0xA0, 0x1680, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000} | set(range(0x2000, 0x200B))
LETTER_DIGITS = {"Ll", "Lu", "Lo", "Nd", "Lm", "Mn", "Mc"}


def in_ranges(cp, ranges):
    return any(a <= cp <= b for a, b in ranges)


def derived(cp):
    if cp in EXC_PVALID:
        return "PVALID"
    if cp in EXC_CONTEXTO:
        return "CONTEXTO"
    if cp in EXC_DISALLOWED:
        return "DISALLOWED"
    g = gc.get(cp, "Cn")
    nonchar = (0xFDD0 <= cp <= 0xFDEF) or (cp & 0xFFFE) == 0xFFFE
    if g == "Cn" and not nonchar:
        return "UNASSIGNED"
    if cp == 0x2D or 0x30 <= cp <= 0x39 or 0x61 <= cp <= 0x7A:
        return "PVALID"
    if cp in (0x200C, 0x200D):
        return "CONTEXTJ"
    if cp in cwkcf:
        return "DISALLOWED"
    if cp in di or cp in WHITE_SPACE or nonchar:
        return "DISALLOWED"
    if in_ranges(cp, IGNORABLE_BLOCKS) or in_ranges(cp, OLD_HANGUL):
        return "DISALLOWED"
    if g in LETTER_DIGITS:
        return "PVALID"
    return "DISALLOWED"


JT_BITS = {"L": "JOIN_LEFT", "D": "JOIN_DUAL", "R": "JOIN_RIGHT", "T": "JOIN_TRANSPARENT"}
SCRIPT_BITS = {"Greek": "GREEK", "Hebrew": "HEBREW", "Hiragana": "KANA_HAN", "Katakana": "KANA_HAN", "Han": "KANA_HAN"}
# RFC 5893 section 2 treats R and AL alike, and ES, CS, ET, ON and BN alike (allowed in either
# direction, never first or last); every other class is never valid in a label.
BIDI_BITS = {
    "L": "BIDI_L",
    "R": "BIDI_RTL",
    "AL": "BIDI_RTL",
    "AN": "BIDI_AN",
    "EN": "BIDI_EN",
    "NSM": "BIDI_NSM",
    "ES": "BIDI_NEUTRAL",
    "CS": "BIDI_NEUTRAL",
    "ET": "BIDI_NEUTRAL",
    "ON": "BIDI_NEUTRAL",
    "BN": "BIDI_NEUTRAL",
}


def flags(cp):
    fl = []
    if gc.get(cp, "Cn") in ("Mn", "Mc", "Me"):
        fl.append("MARK")
    if ccc.get(cp, 0) == 9:
        fl.append("VIRAMA")
    if cp in jt:
        fl.append(JT_BITS[jt[cp]])
    if cp in scripts:
        fl.append(SCRIPT_BITS[scripts[cp]])
    bidi_class = bidi.get(cp, "L")
    assert bidi_class in BIDI_BITS, f"valid U+{cp:04X} has Bidi class {bidi_class}"
    if BIDI_BITS[bidi_class] != "BIDI_L":
        fl.append(BIDI_BITS[bidi_class])
    return tuple(fl)


idna_valid = set()
idna_rows = []
for cp in range(0x80, MAX_CP):
    if derived(cp) not in ("PVALID", "CONTEXTO", "CONTEXTJ"):
        continue
    idna_valid.add(cp)
    fl = flags(cp)
    if idna_rows and idna_rows[-1][1] == cp - 1 and idna_rows[-1][2] == fl:
        idna_rows[-1][1] = cp
    else:
        idna_rows.append([cp, cp, fl])

# --- UTS 46 mapping (section 5) ----------------------------------------------------------------

uts46 = {}
for line in open(IDNA_MAPPING_TABLE, encoding="utf-8"):
    line = line.split("#", 1)[0].strip()
    if not line:
        continue
    fields = [f.strip() for f in line.split(";")]
    rng, status = fields[0], fields[1]
    mapping = [int(x, 16) for x in fields[2].split()] if len(fields) > 2 and fields[2] else []
    a, b = rng.split("..") if ".." in rng else (rng, rng)
    for cp in range(int(a, 16), int(b, 16) + 1):
        uts46[cp] = (status, mapping)

for cp in range(0x80):
    status, mapping = uts46[cp]
    if 0x41 <= cp <= 0x5A:
        assert status == "mapped" and mapping == [cp + 0x20], f"U+{cp:04X}"
    else:
        assert status == "valid", f"U+{cp:04X} is {status}"
for cp in idna_valid:
    status, _ = uts46[cp]
    assert status in ("valid", "deviation"), f"IDNA2008-valid U+{cp:04X} is UTS 46 {status}"

# A row maps `first..=last`: `Offset(delta)` maps each code point to itself plus `delta`;
# `Alternate(delta)` does that to `first`, `first + 2`, ... and leaves the code points between
# them unmapped (upper / lower case pairs); `Pool(start, len)` maps the one code point to
# `MAPPING_POOL[start..start + len]` (`len` 0: ignored).
uts46_rows = []
pool = []
pool_index = {}
for cp in range(0x80, MAX_CP):
    status, mapping = uts46[cp]
    if status == "ignored":
        mapping = []
    elif status != "mapped":
        continue
    if len(mapping) == 1:
        delta = mapping[0] - cp
        last = uts46_rows[-1] if uts46_rows else None
        if last and last[2] == ("Offset", delta) and last[1] == cp - 1:
            last[1] = cp
            continue
        if last and last[2] == ("Alternate", delta) and last[1] == cp - 2:
            last[1] = cp
            continue
        if last and last[2] == ("Offset", delta) and last[0] == last[1] and last[1] == cp - 2:
            last[1] = cp
            last[2] = ("Alternate", delta)
            continue
        uts46_rows.append([cp, cp, ("Offset", delta)])
        continue
    key = tuple(mapping)
    if key not in pool_index:
        pool_index[key] = len(pool)
        pool.extend(mapping)
    uts46_rows.append([cp, cp, ("Pool", pool_index[key], len(mapping))])

# Every code point an `Alternate` row skips must be one UTS 46 leaves unmapped.
for a, b, kind in uts46_rows:
    if kind[0] == "Alternate":
        for cp in range(a + 1, b, 2):
            assert uts46[cp][0] not in ("mapped", "ignored"), f"U+{cp:04X}"
assert len(pool) < 0x10000

# --- NFC (UAX 15) ------------------------------------------------------------------------------

S_BASE, L_BASE, V_BASE, T_BASE = 0xAC00, 0x1100, 0x1161, 0x11A7
L_COUNT, V_COUNT, T_COUNT = 19, 21, 28
S_COUNT = L_COUNT * V_COUNT * T_COUNT


def full_decomposition(cp):
    if cp in decomposition:
        return [c for part in decomposition[cp] for c in full_decomposition(part)]
    return [cp]


def hangul_decomposition_len(cp):
    return 3 if (cp - S_BASE) % T_COUNT else 2


ccc_rows = []
for cp in range(MAX_CP):
    value = ccc.get(cp, 0)
    if value == 0:
        continue
    if ccc_rows and ccc_rows[-1][1] == cp - 1 and ccc_rows[-1][2] == value:
        ccc_rows[-1][1] = cp
    else:
        ccc_rows.append([cp, cp, value])

quick_check_rows = []
for cp in range(MAX_CP):
    if cp not in nfc_qc:
        continue
    if quick_check_rows and quick_check_rows[-1][1] == cp - 1:
        quick_check_rows[-1][1] = cp
    else:
        quick_check_rows.append([cp, cp])

decomposition_rows = []
decomposition_pool = []
max_decomposition = max(hangul_decomposition_len(cp) for cp in range(S_BASE, S_BASE + S_COUNT))
for cp in sorted(decomposition):
    full = full_decomposition(cp)
    max_decomposition = max(max_decomposition, len(full))
    decomposition_rows.append((cp, len(decomposition_pool), len(full)))
    decomposition_pool.extend(full)
assert len(decomposition_pool) < 0x10000

composition_rows = []
for cp, parts in decomposition.items():
    if len(parts) == 2 and cp not in full_composition_exclusion:
        composition_rows.append((parts[0], parts[1], cp))
composition_rows.sort()

# --- Output ------------------------------------------------------------------------------------



def write(name, text):
    with open(os.path.join(OUT, name), "w", encoding="utf-8") as out:
        out.write(text)


def hexes(values):
    return ", ".join(f"'\\u{{{v:X}}}'" for v in values)


idna_out = [
    f"""//! IDNA2008 code point table (RFC 5892) for the `hostname` and `idn-hostname` formats.
//!
//! Every non-ASCII code point whose IDNA2008 derived property is `PVALID`, `CONTEXTJ` or
//! `CONTEXTO` appears in exactly one range; every other non-ASCII code point (`DISALLOWED`,
//! `UNASSIGNED`) is absent. Ranges are sorted, disjoint, and merged when adjacent code points
//! share the same flags. ASCII is handled by the caller.
//!
//! Derived from the Unicode {UNICODE_VERSION} Character Database by the RFC 5892 section 3 algorithm:
//! the section 2.6 exceptions first, then `Unassigned` (general category `Cn`, excluding
//! noncharacters), `LDH`, `JoinControl` (`CONTEXTJ`), `Unstable` (`Changes_When_NFKC_Casefolded`),
//! `IgnorableProperties` (`Default_Ignorable_Code_Point`, `White_Space`,
//! `Noncharacter_Code_Point`), `IgnorableBlocks`, `OldHangulJamo` (`Hangul_Syllable_Type` L, V,
//! T), and finally `LetterDigits` (general category Ll, Lu, Lo, Nd, Lm, Mn, Mc) as `PVALID`.
//!
//! Flags carry the properties the RFC 5891 / RFC 5892 contextual rules and the RFC 5893 Bidi
//! rule read: the general category `M` (a label must not begin with a combining mark),
//! `Canonical_Combining_Class` Virama (ZERO WIDTH JOINER / NON-JOINER), `Joining_Type` (ZERO
//! WIDTH NON-JOINER), the scripts Greek, Hebrew, and Hiragana / Katakana / Han, and the
//! `Bidi_Class` in the [`BIDI_MASK`] bits (`L` when none is set; every valid code point has one
//! of the classes below).
//!
//! Generated by `research/scripts/gen_idna_table.py`; do not edit by hand.

/// General category `Mn`, `Mc` or `Me`.
pub(super) const MARK: u16 = 1 << 0;
/// `Canonical_Combining_Class` = Virama (9).
pub(super) const VIRAMA: u16 = 1 << 1;
/// `Joining_Type` = `Left_Joining` (`L`).
pub(super) const JOIN_LEFT: u16 = 1 << 2;
/// `Joining_Type` = `Dual_Joining` (`D`).
pub(super) const JOIN_DUAL: u16 = 1 << 3;
/// `Joining_Type` = `Right_Joining` (`R`).
pub(super) const JOIN_RIGHT: u16 = 1 << 4;
/// `Joining_Type` = Transparent (`T`).
pub(super) const JOIN_TRANSPARENT: u16 = 1 << 5;
/// `Script` = Greek.
pub(super) const GREEK: u16 = 1 << 6;
/// `Script` = Hebrew.
pub(super) const HEBREW: u16 = 1 << 7;
/// `Script` = Hiragana, Katakana or Han.
pub(super) const KANA_HAN: u16 = 1 << 8;
/// The bits holding the `Bidi_Class`.
pub(super) const BIDI_MASK: u16 = 0b111 << 9;
/// `Bidi_Class` = `L` (no bit set).
pub(super) const BIDI_L: u16 = 0;
/// `Bidi_Class` = `R` or `AL`.
pub(super) const BIDI_RTL: u16 = 1 << 9;
/// `Bidi_Class` = `AN`.
pub(super) const BIDI_AN: u16 = 2 << 9;
/// `Bidi_Class` = `EN`.
pub(super) const BIDI_EN: u16 = 3 << 9;
/// `Bidi_Class` = `NSM`.
pub(super) const BIDI_NSM: u16 = 4 << 9;
/// `Bidi_Class` = `ES`, `CS`, `ET`, `ON` or `BN`.
pub(super) const BIDI_NEUTRAL: u16 = 5 << 9;

/// `(first, last, flags)` for every valid non-ASCII range, sorted by `first`.
pub(super) const IDNA_VALID: &[(u32, u32, u16)] = &[
"""
]
for a, b, fl in idna_rows:
    f = " | ".join(fl) if fl else "0"
    idna_out.append(f"    (0x{a:05X}, 0x{b:05X}, {f}),\n")
idna_out.append("];\n")
write("idna_table.rs", "".join(idna_out))

uts46_out = [
    f"""//! The UTS 46 section 5 IDNA mapping table (Unicode {UNICODE_VERSION}) for the `idn-hostname` format.
//!
//! Every non-ASCII code point whose status is `mapped` or `ignored` is covered by one row; every
//! other one (`valid`, `deviation`, `disallowed`) is left unchanged by the mapping step and is
//! absent. ASCII is handled by the caller (UTS 46 maps only `A`-`Z`, to lowercase).
//!
//! Generated by `research/scripts/gen_idna_table.py`; do not edit by hand.

/// How the code points of one [`UTS46_MAPPING`] row map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Uts46 {{
    /// Each code point maps to itself plus the offset.
    Offset(i32),
    /// The first code point of the row and every second one after it map to themselves plus the
    /// offset; the code points between them are not mapped.
    Alternate(i32),
    /// The row's one code point maps to `MAPPING_POOL[start..start + len]`; `len` 0 is
    /// `ignored`.
    Pool(u16, u8),
}}

/// `(first, last, mapping)`, sorted by `first`.
pub(super) const UTS46_MAPPING: &[(u32, u32, Uts46)] = &[
"""
]
for a, b, kind in uts46_rows:
    if kind[0] == "Pool":
        value = f"Uts46::Pool({kind[1]}, {kind[2]})"
    else:
        sign = "-" if kind[1] < 0 else ""
        value = f"Uts46::{kind[0]}({sign}0x{abs(kind[1]):X})"
    uts46_out.append(f"    (0x{a:05X}, 0x{b:05X}, {value}),\n")
uts46_out.append("];\n\n/// The multi-code-point (and ignored) mappings [`Uts46::Pool`] points into.\n")
uts46_out.append("pub(super) const MAPPING_POOL: &[char] = &[\n")
for i in range(0, len(pool), 8):
    uts46_out.append(f"    {hexes(pool[i:i + 8])},\n")
uts46_out.append("];\n")
write("uts46_table.rs", "".join(uts46_out))

nfc_out = [
    f"""//! Normalization Form C data (UAX 15, Unicode {UNICODE_VERSION}) for the `idn-hostname` format.
//!
//! Hangul syllables decompose and compose algorithmically and are absent.
//!
//! Generated by `research/scripts/gen_idna_table.py`; do not edit by hand.

/// The longest full canonical decomposition of any code point, Hangul syllables included.
pub(super) const MAX_DECOMPOSITION: usize = {max_decomposition};

/// `(first, last, class)` for every code point with a nonzero `Canonical_Combining_Class`,
/// sorted by `first`.
pub(super) const COMBINING_CLASS: &[(u32, u32, u8)] = &[
"""
]
for a, b, value in ccc_rows:
    nfc_out.append(f"    (0x{a:05X}, 0x{b:05X}, {value}),\n")
nfc_out.append(
    "];\n\n/// `(first, last)` for every code point whose `NFC_Quick_Check` is `No` or `Maybe`, sorted.\n"
)
nfc_out.append("pub(super) const NFC_QUICK_CHECK_NOT_YES: &[(u32, u32)] = &[\n")
for a, b in quick_check_rows:
    nfc_out.append(f"    (0x{a:05X}, 0x{b:05X}),\n")
nfc_out.append(
    "];\n\n/// `(code point, start, len)`: the full canonical decomposition is\n"
    "/// `DECOMPOSITION_POOL[start..start + len]`. Sorted by code point.\n"
)
nfc_out.append("pub(super) const DECOMPOSITION: &[(u32, u16, u8)] = &[\n")
for cp, start, length in decomposition_rows:
    nfc_out.append(f"    (0x{cp:05X}, {start}, {length}),\n")
nfc_out.append("];\n\n/// The decompositions [`DECOMPOSITION`] points into.\n")
nfc_out.append("pub(super) const DECOMPOSITION_POOL: &[char] = &[\n")
for i in range(0, len(decomposition_pool), 8):
    nfc_out.append(f"    {hexes(decomposition_pool[i:i + 8])},\n")
nfc_out.append(
    "];\n\n/// `(first, second, composite)` for every primary composite, sorted by `(first, second)`.\n"
)
nfc_out.append("pub(super) const COMPOSITION: &[(u32, u32, u32)] = &[\n")
for a, b, c in composition_rows:
    nfc_out.append(f"    (0x{a:05X}, 0x{b:05X}, 0x{c:05X}),\n")
nfc_out.append("];\n")
write("nfc_table.rs", "".join(nfc_out))

print(
    f"idna {len(idna_rows)} rows; uts46 {len(uts46_rows)} rows, pool {len(pool)}; "
    f"ccc {len(ccc_rows)}; qc {len(quick_check_rows)}; decomposition {len(decomposition_rows)} "
    f"(pool {len(decomposition_pool)}, max {max_decomposition}); composition {len(composition_rows)}",
    file=sys.stderr,
)
