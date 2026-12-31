//! Embedded ZXDB + curated per-game controls database and `CTL1` v1.2 binary packer.
//!
//! Matches `tools/catalog.py` (`normalize_title`, `PRESET_SCHEMES`, `_pack_ctl_entry`)
//! and `src/companion/catalog_reader.h` (`sd_ctl_entry`, 256 bytes per game).

use crate::library::{CTL_ENTRY_BYTES, Result, need};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const ZXDB_CONTROLS_TSV: &str = include_str!(concat!(env!("CONTROLS_DIR"), "/zxdb-controls.v1.tsv"));
const CURATED_OVERRIDES_JSON: &str =
    include_str!(concat!(env!("CONTROLS_DIR"), "/curated-overrides.json"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlSource {
    Curated,
    Zxdb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlMatch {
    pub source: ControlSource,
    pub ctl_raw: [u8; CTL_ENTRY_BYTES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bind(u8, u8, u8, u8);

const PRESET_NAMES: [&str; 5] = [
    "Kempston",
    "Sinclair 1",
    "Sinclair 2",
    "Cursor",
    "QAOP+Space",
];

// Exact 10-slot gamepad bindings from `tools/catalog.py` (`PRESET_SCHEMES`).
// Slot order: Up, Down, Left, Right, Fire/A, B, X, Y, L1(Radial), R1.
const PRESET_BINDS: [[Bind; 10]; 5] = [
    // 0: Kempston
    [
        Bind(2, 0, 3, 0),
        Bind(2, 0, 2, 0),
        Bind(2, 0, 1, 0),
        Bind(2, 0, 0, 0),
        Bind(2, 0, 4, 0),
        Bind(2, 0, 5, 0),
        Bind(1, 0, 20, 0),
        Bind(1, 0, 36, 0),
        Bind(4, 0, 0, 0),
        Bind(1, 0, 35, 0),
    ],
    // 1: Sinclair 1
    [
        Bind(1, 0, 21, 0),
        Bind(1, 0, 22, 0),
        Bind(1, 0, 24, 0),
        Bind(1, 0, 23, 0),
        Bind(1, 0, 20, 0),
        Bind(1, 0, 30, 0),
        Bind(1, 0, 15, 0),
        Bind(1, 0, 16, 0),
        Bind(4, 0, 0, 0),
        Bind(1, 0, 35, 0),
    ],
    // 2: Sinclair 2
    [
        Bind(1, 0, 18, 0),
        Bind(1, 0, 17, 0),
        Bind(1, 0, 15, 0),
        Bind(1, 0, 16, 0),
        Bind(1, 0, 19, 0),
        Bind(1, 0, 30, 0),
        Bind(1, 0, 24, 0),
        Bind(1, 0, 23, 0),
        Bind(4, 0, 0, 0),
        Bind(1, 0, 35, 0),
    ],
    // 3: Cursor
    [
        Bind(1, 0, 23, 0),
        Bind(1, 0, 24, 0),
        Bind(1, 0, 19, 0),
        Bind(1, 0, 22, 0),
        Bind(1, 0, 20, 0),
        Bind(1, 0, 30, 0),
        Bind(1, 0, 15, 0),
        Bind(1, 0, 16, 0),
        Bind(4, 0, 0, 0),
        Bind(1, 0, 35, 0),
    ],
    // 4: QAOP+Space
    [
        Bind(1, 0, 10, 0),
        Bind(1, 0, 5, 0),
        Bind(1, 0, 26, 0),
        Bind(1, 0, 25, 0),
        Bind(1, 0, 35, 0),
        Bind(1, 0, 30, 0),
        Bind(1, 0, 20, 0),
        Bind(1, 0, 37, 0),
        Bind(4, 0, 0, 0),
        Bind(1, 0, 35, 0),
    ],
];

const DEFAULT_PRESET_RADIAL: [(&str, Bind); 4] = [
    ("KEY 1", Bind(1, 1, 15, 0)),
    ("KEY 2", Bind(1, 1, 16, 0)),
    ("SPACE", Bind(1, 1, 35, 0)),
    ("ENTER", Bind(1, 1, 30, 0)),
];

fn is_python_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn strip_suffix_parens(s: &str) -> &str {
    // Matches `(?:\s*[\(\[][^\)\]]*[\)\]])+\s*$`
    let mut cur = s.trim_end();
    let mut matched = false;
    loop {
        let bytes = cur.as_bytes();
        let Some(&last) = bytes.last() else {
            break;
        };
        if last != b')' && last != b']' {
            break;
        }
        let mut opener: Option<usize> = None;
        let mut i = bytes.len() - 1;
        while i > 0 {
            i -= 1;
            let b = bytes[i];
            if b == b')' || b == b']' {
                break;
            }
            if b == b'(' || b == b'[' {
                opener = Some(i);
            }
        }
        let Some(open_idx) = opener else {
            break;
        };
        cur = cur[..open_idx].trim_end();
        matched = true;
    }
    if matched { cur } else { s }
}

fn strip_suffix_side_part(s: &str) -> &str {
    // Matches `\s*[-–:]?\s*\b(?:side\s+[a-z0-9]+|part\s+\d+)\s*$` (lowercased input)
    let trimmed = s.trim_end();
    let mut tok_start = trimmed.len();
    let mut all_digits = true;
    let mut all_ascii_alnum = true;
    for (idx, c) in trimmed.char_indices().rev() {
        if c.is_whitespace() {
            break;
        }
        tok_start = idx;
        if !c.is_ascii_digit() {
            all_digits = false;
        }
        if !(c.is_ascii_lowercase() || c.is_ascii_digit()) {
            all_ascii_alnum = false;
        }
    }
    let tok = &trimmed[tok_start..];
    if tok.is_empty() {
        return s;
    }

    let before_tok = &trimmed[..tok_start];
    let before_ws = before_tok.trim_end();
    if before_ws.len() == before_tok.len() {
        return s;
    }

    let kw_len = if all_ascii_alnum && before_ws.ends_with("side") {
        4
    } else if all_digits && before_ws.ends_with("part") {
        4
    } else {
        return s;
    };
    let kw_start = before_ws.len() - kw_len;

    if let Some(prev_char) = before_ws[..kw_start].chars().next_back()
        && is_python_word_char(prev_char)
    {
        return s;
    }

    let mut cut = before_ws[..kw_start].trim_end();
    if let Some(last_char) = cut.chars().next_back()
        && matches!(last_char, '-' | '\u{2013}' | ':')
    {
        cut = cut[..cut.len() - last_char.len_utf8()].trim_end();
    }
    cut
}

/// Deterministic title normalization matching `tools/catalog.py::normalize_title` identically.
pub fn normalize_title(title: &str) -> String {
    let mut s: String = title
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase();
    s = s.trim().to_string();

    loop {
        let prev = s.clone();
        s = strip_suffix_parens(&s).trim().to_string();
        s = strip_suffix_side_part(&s).trim().to_string();
        if s == prev {
            break;
        }
    }

    let mut rest = s.as_str();
    if let Some(after) = rest.strip_prefix("the ") {
        rest = after.trim();
    } else if let Some(after) = rest.strip_prefix("a ") {
        rest = after.trim();
    }

    rest.chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

fn write_fixed_ascii(dst: &mut [u8], s: &str, field: &str) -> Result<()> {
    need(!s.contains('\0'), "embedded NUL in CTL1 string")?;
    let raw = s.as_bytes();
    need(raw.len() < dst.len(), &format!("{field}: text too long"))?;
    dst.fill(0);
    dst[..raw.len()].copy_from_slice(raw);
    Ok(())
}

fn put_bind(dst: &mut [u8], b: Bind) {
    dst[0] = b.0;
    dst[1] = b.1;
    dst[2] = b.2;
    dst[3] = b.3;
}

/// Packs a standard ZXDB preset pair (`0..=4`, optional `secondary_preset != 255`) into 256-byte `CTL1`.
pub fn pack_preset_ctl_entry(
    primary_preset: u8,
    secondary_preset: u8,
) -> Result<[u8; CTL_ENTRY_BYTES]> {
    let p1 = usize::from(primary_preset);
    need(p1 < PRESET_BINDS.len(), "invalid primary preset")?;

    let mut schemes: Vec<(&str, &[Bind; 10])> = vec![(PRESET_NAMES[p1], &PRESET_BINDS[p1])];
    if secondary_preset != 255 && secondary_preset != primary_preset {
        let p2 = usize::from(secondary_preset);
        if p2 < PRESET_BINDS.len() {
            schemes.push((PRESET_NAMES[p2], &PRESET_BINDS[p2]));
        }
    }

    let mut out = [0u8; CTL_ENTRY_BYTES];
    out[4] = schemes.len() as u8;
    out[5] = 0; // default_scheme
    out[6] = DEFAULT_PRESET_RADIAL.len() as u8;
    out[7] = 0; // macro_len

    for (si, (name, binds)) in schemes.iter().enumerate() {
        let base = 8 + si * 52;
        write_fixed_ascii(&mut out[base..base + 12], name, "scheme.name")?;
        for (bi, &bind) in binds.iter().enumerate() {
            let boff = base + 12 + bi * 4;
            put_bind(&mut out[boff..boff + 4], bind);
        }
    }

    for (ri, (label, bind)) in DEFAULT_PRESET_RADIAL.iter().enumerate() {
        let roff = 144 + ri * 12;
        put_bind(&mut out[roff..roff + 4], *bind);
        write_fixed_ascii(&mut out[roff + 4..roff + 12], label, "radial.label")?;
    }

    Ok(out)
}

#[derive(Deserialize)]
struct CuratedFile {
    games: BTreeMap<String, CuratedGame>,
}

#[derive(Deserialize)]
struct CuratedGame {
    #[serde(default)]
    title: String,
    #[serde(default)]
    aliases: Vec<String>,
    controls: Option<CuratedControls>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CuratedControls {
    #[serde(default)]
    default_scheme: u8,
    schemes: Vec<CuratedScheme>,
    #[serde(default)]
    layer_binds: Vec<CuratedBind>,
    #[serde(default, rename = "macro")]
    macro_steps: Vec<CuratedMacroStep>,
    #[serde(default)]
    radial: Vec<CuratedRadialSlot>,
}

#[derive(Deserialize)]
struct CuratedScheme {
    name: String,
    bindings: Vec<CuratedBind>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StringOrU8 {
    Str(String),
    Num(u8),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CuratedBind {
    Obj {
        kind: StringOrU8,
        #[serde(default)]
        behavior: Option<StringOrU8>,
        #[serde(default)]
        code: u8,
        #[serde(default)]
        flags: u8,
    },
    Tuple([u8; 4]),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CuratedMacroStep {
    code: u8,
    #[serde(default)]
    flags: u8,
    #[serde(default = "default_hold_ms")]
    hold_ms: u16,
    #[serde(default = "default_gap_ms")]
    gap_ms: u16,
}

fn default_hold_ms() -> u16 {
    100
}

fn default_gap_ms() -> u16 {
    80
}

#[derive(Deserialize)]
struct CuratedRadialSlot {
    label: String,
    bind: CuratedBind,
}

fn resolve_bind(raw: &CuratedBind) -> Result<Bind> {
    match raw {
        CuratedBind::Tuple([k, bv, code, fl]) => Ok(Bind(*k, *bv, *code, *fl)),
        CuratedBind::Obj {
            kind,
            behavior,
            code,
            flags,
        } => {
            let k = match kind {
                StringOrU8::Str(s) => match s.as_str() {
                    "none" => 0,
                    "zx" => 1,
                    "kempston" => 2,
                    "layer" => 3,
                    "radial" => 4,
                    "macro" => 5,
                    _ => return Err(format!("unknown bind.kind: {s}")),
                },
                StringOrU8::Num(n) => {
                    need(*n <= 5, "bind.kind out of range")?;
                    *n
                }
            };
            let bv = match behavior {
                None => 0,
                Some(StringOrU8::Str(s)) => match s.as_str() {
                    "hold" => 0,
                    "pulse" => 1,
                    "toggle" => 2,
                    _ => return Err(format!("unknown bind.behavior: {s}")),
                },
                Some(StringOrU8::Num(n)) => {
                    need(*n <= 2, "bind.behavior out of range")?;
                    *n
                }
            };
            need(*flags <= 3, "bind.flags out of range")?;
            if k == 1 {
                need(*code < 40, "bind.code: ZX key >= 40")?;
            } else if k == 2 {
                need(*code < 6, "bind.code: Kempston >= 6")?;
            }
            Ok(Bind(k, bv, *code, *flags))
        }
    }
}

fn pack_curated_ctl(ctl: &CuratedControls) -> Result<[u8; CTL_ENTRY_BYTES]> {
    need(
        (1..=2).contains(&ctl.schemes.len()),
        "ctl.schemes must have 1..2 items",
    )?;
    need(
        usize::from(ctl.default_scheme) < ctl.schemes.len(),
        "ctl.defaultScheme out of bounds",
    )?;
    need(ctl.radial.len() <= 8, "ctl.radial must have 0..8 items")?;
    need(ctl.macro_steps.len() <= 4, "ctl.macro must have 0..4 steps")?;
    need(ctl.layer_binds.len() <= 4, "ctl.layerBinds must have 0..4 items")?;

    let mut out = [0u8; CTL_ENTRY_BYTES];
    out[4] = ctl.schemes.len() as u8;
    out[5] = ctl.default_scheme;
    out[6] = ctl.radial.len() as u8;
    out[7] = ctl.macro_steps.len() as u8;

    for (si, sc) in ctl.schemes.iter().enumerate() {
        need(sc.bindings.len() == 10, "scheme.bindings must have 10 items")?;
        let base = 8 + si * 52;
        write_fixed_ascii(&mut out[base..base + 12], &sc.name, "scheme.name")?;
        for (bi, raw_b) in sc.bindings.iter().enumerate() {
            let bind = resolve_bind(raw_b)?;
            let boff = base + 12 + bi * 4;
            put_bind(&mut out[boff..boff + 4], bind);
        }
    }

    for (li, raw_lb) in ctl.layer_binds.iter().enumerate() {
        let bind = resolve_bind(raw_lb)?;
        let loff = 112 + li * 4;
        put_bind(&mut out[loff..loff + 4], bind);
    }

    for (mi, st) in ctl.macro_steps.iter().enumerate() {
        need(st.code < 40 && st.flags <= 3, "invalid macro step")?;
        need(st.hold_ms <= 2550 && st.gap_ms <= 2550, "macro timing out of range")?;
        let hold = ((st.hold_ms / 10).clamp(1, 255)) as u8;
        let gap = ((st.gap_ms / 10).min(255)) as u8;
        let moff = 128 + mi * 4;
        out[moff] = st.code;
        out[moff + 1] = st.flags;
        out[moff + 2] = hold;
        out[moff + 3] = gap;
    }

    for (ri, sl) in ctl.radial.iter().enumerate() {
        let bind = resolve_bind(&sl.bind)?;
        let roff = 144 + ri * 12;
        put_bind(&mut out[roff..roff + 4], bind);
        write_fixed_ascii(&mut out[roff + 4..roff + 12], &sl.label, "radial.label")?;
    }

    Ok(out)
}

struct ControlsDb {
    curated: BTreeMap<String, [u8; CTL_ENTRY_BYTES]>,
    zxdb: BTreeMap<&'static str, (u8, u8)>,
}

static DB: OnceLock<ControlsDb> = OnceLock::new();

fn get_db() -> &'static ControlsDb {
    DB.get_or_init(|| {
        let parsed: CuratedFile = serde_json::from_str(CURATED_OVERRIDES_JSON)
            .expect("embedded curated-overrides.json must parse");
        let mut curated = BTreeMap::new();
        for (key, entry) in parsed.games {
            let Some(ctl) = &entry.controls else {
                continue;
            };
            let packed = pack_curated_ctl(ctl).expect("embedded curated entry must pack");
            let mut candidates = Vec::with_capacity(2 + entry.aliases.len());
            candidates.push(key);
            if !entry.title.is_empty() {
                candidates.push(entry.title);
            }
            candidates.extend(entry.aliases);
            for candidate in candidates {
                let norm = normalize_title(&candidate);
                if !norm.is_empty() {
                    curated.entry(norm).or_insert(packed);
                }
            }
        }

        let mut zxdb = BTreeMap::new();
        for raw in ZXDB_CONTROLS_TSV.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("norm_title\t") {
                continue;
            }
            let mut parts = line.split('\t');
            let (Some(norm), Some(p1_s), Some(p2_s)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if norm.is_empty() {
                continue;
            }
            if let (Ok(p1), Ok(p2)) = (p1_s.parse::<u8>(), p2_s.parse::<u8>()) {
                zxdb.entry(norm).or_insert((p1, p2));
            }
        }

        ControlsDb { curated, zxdb }
    })
}

/// Resolves control metadata for a game title (`curated-overrides.json` first, then `zxdb-controls.v1.tsv`).
pub fn lookup_ctl(title: &str) -> Option<ControlMatch> {
    let norm = normalize_title(title);
    if norm.is_empty() {
        return None;
    }
    let db = get_db();
    if let Some(&ctl_raw) = db.curated.get(&norm) {
        return Some(ControlMatch {
            source: ControlSource::Curated,
            ctl_raw,
        });
    }
    if let Some(&(p1, p2)) = db.zxdb.get(norm.as_str())
        && let Ok(ctl_raw) = pack_preset_ctl_entry(p1, p2)
    {
        return Some(ControlMatch {
            source: ControlSource::Zxdb,
            ctl_raw,
        });
    }
    None
}

/// Resolves the 256-byte `CTL1` record for a game title, if matched.
pub fn lookup_ctl_raw(title: &str) -> Option<[u8; CTL_ENTRY_BYTES]> {
    lookup_ctl(title).map(|m| m.ctl_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_title_matches_python_rules() {
        assert_eq!(
            normalize_title("Dynamite Dan - Side 1 [7faf1ac2]"),
            "dynamitedan"
        );
        assert_eq!(normalize_title("The Hobbit (1982)(Melbourne House)"), "hobbit");
        assert_eq!(normalize_title("A View to a Kill - Part 2"), "viewtoakill");
        assert_eq!(normalize_title("Café (1985) - Side A"), "cafe");
        assert_eq!(normalize_title("MySide 1"), "myside1");
    }

    #[test]
    fn curated_match_resolves_256_byte_ctl1() {
        let m = lookup_ctl("Dynamite Dan - Side 1 [7faf1ac2]").expect("should match curated");
        assert_eq!(m.source, ControlSource::Curated);
        assert_eq!(m.ctl_raw.len(), CTL_ENTRY_BYTES);
        assert_eq!(m.ctl_raw[4], 2); // 2 schemes (Kempston + Sinclair 1)
        assert_eq!(m.ctl_raw[5], 0);
        assert_eq!(m.ctl_raw[6], 5); // 5 radial slots
        assert!(m.ctl_raw[8..16].starts_with(b"Kempston"));
        assert!(m.ctl_raw[240..256].iter().all(|&b| b == 0));
    }

    #[test]
    fn zxdb_only_title_resolves_preset_256_byte_ctl1() {
        // `10thframe` is in zxdb-controls.v1.tsv (primary=0 Kempston, secondary=1 Sinclair 1)
        let m = lookup_ctl("10th Frame (1986)").expect("should match ZXDB");
        assert_eq!(m.source, ControlSource::Zxdb);
        assert_eq!(m.ctl_raw.len(), CTL_ENTRY_BYTES);
        assert_eq!(m.ctl_raw[4], 2); // primary=0, secondary=1
        assert_eq!(m.ctl_raw[5], 0);
        assert_eq!(m.ctl_raw[6], 4); // DEFAULT_PRESET_RADIAL has 4 items
        assert!(m.ctl_raw[8..16].starts_with(b"Kempston"));
        assert!(m.ctl_raw[60..70].starts_with(b"Sinclair 1"));
        assert!(m.ctl_raw[240..256].iter().all(|&b| b == 0));

        // Single-preset ZXDB-only title (`12mysteriousbooks`, primary=1 Sinclair 1, secondary=255)
        let s = lookup_ctl("12 Mysterious Books").expect("should match single-preset ZXDB");
        assert_eq!(s.source, ControlSource::Zxdb);
        assert_eq!(s.ctl_raw[4], 1);
        assert!(s.ctl_raw[8..18].starts_with(b"Sinclair 1"));
    }

    #[test]
    fn unknown_garbage_title_returns_none() {
        assert!(lookup_ctl("ZzzNonExistentGameXyz99999").is_none());
        assert!(lookup_ctl_raw("   ---   ").is_none());
    }
}
