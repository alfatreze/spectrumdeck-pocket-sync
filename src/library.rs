//! SpectrumDeck SD Catalog Contract v1 binary codecs, path guards, and atomic SD writes.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub type Result<T> = std::result::Result<T, String>;

/// Live core assets directory on the Pocket SD card.
pub const CORE_ASSETS_DIR: &str = "Assets/spectrumdeck/alfatreze.SpectrumDeck";
/// Live media root directory on the Pocket SD card.
pub const MEDIA_ROOT: &str = "Assets/spectrumdeck/common";
/// Recommended media subfolder under `Assets/spectrumdeck/common/`.
pub const RECOMMENDED_MEDIA_SUBDIR: &str = "Games";
/// Deprecated experimental staging directory (ignored during live scans).
pub const TARGET: &str = "Assets/spectrumdeck/common/library";
/// Live catalog index path relative to card root.
pub const INDEX_REL: &str = "Assets/spectrumdeck/alfatreze.SpectrumDeck/index.bin";
/// Live cover artwork container path relative to card root.
pub const ARTWORK_REL: &str = "Assets/spectrumdeck/alfatreze.SpectrumDeck/artwork.bin";
/// Protected nonvolatile user controls save store.
pub const CONTROLS_SAV_REL: &str = "Assets/spectrumdeck/alfatreze.SpectrumDeck/controls.sav";
/// Installed core descriptor path relative to card root.
pub const CORE_JSON_REL: &str = "Cores/alfatreze.SpectrumDeck/core.json";

/// SpectrumDeck UUIDv5 namespace from `sd-catalog-contract.v1.json`.
pub const UUID5_NAMESPACE: &str = "7f3b9a20-4c18-5d42-9c10-500000000001";

/// Protected filenames that must never be created, overwritten, or deleted by sync tools.
pub const PROTECTED_FILENAMES: &[&str] = &[
    "boot.rom",
    "controls.sav",
    "tamzen-12-regular.bin",
    "tamzen-12-bold.bin",
    "tamzen-14-bold.bin",
    "tamzen-20-bold.bin",
    "wordmark-sprite.bin",
    "spectrumdeck.json",
];

pub const FW_FULL_PATH_MAX: usize = 255;
pub const COMMON_REL_MAX_BYTES: usize = 227;
pub const ROOT_REL_MAX_BYTES: usize = 234;
pub const MAX_CATALOG_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_GAMES: usize = 100_000;
pub const MAX_RELEASES: usize = 1_600_000;
pub const MAX_TEXT_BYTES: usize = 4096;
pub const HEADER_BYTES: usize = 64;
pub const GAME_STRIDE: usize = 64;
pub const RELEASE_STRIDE: usize = 80;
pub const NAV_TRAILER_BYTES: usize = 248;
pub const CTL_HEADER_BYTES: usize = 16;
pub const CTL_ENTRY_BYTES: usize = 256;
pub const ART_HEADER_BYTES: usize = 40;
pub const ART_GLOBAL_PAL_BYTES: usize = 768;
pub const TILE_HEADER_BYTES: usize = 16;
pub const TILE_V10_BYTES: usize = TILE_HEADER_BYTES + 8320;
pub const TILE_V11_BYTES: usize = TILE_HEADER_BYTES + 672 + 8320;
pub const FLAG_V11_NAV: u32 = 1;
pub const FLAG_V12_CTL: u32 = 2;
pub const INVALID_U32: u32 = 0xFFFF_FFFF;

const MAX_JSON: u64 = 16 * 1024 * 1024;

/// Exact Unicode codepoints for IBM CP437 bytes `0x80..=0xFF`, matching Python `codecs.cp437`.
const CP437_HIGH: [u16; 128] = [
    199, 252, 233, 226, 228, 224, 229, 231, 234, 235, 232, 239, 238, 236, 196, 197,
    201, 230, 198, 244, 246, 242, 251, 249, 255, 214, 220, 162, 163, 165, 8359, 402,
    225, 237, 243, 250, 241, 209, 170, 186, 191, 8976, 172, 189, 188, 161, 171, 187,
    9617, 9618, 9619, 9474, 9508, 9569, 9570, 9558, 9557, 9571, 9553, 9559, 9565, 9564, 9563, 9488,
    9492, 9524, 9516, 9500, 9472, 9532, 9566, 9567, 9562, 9556, 9577, 9574, 9568, 9552, 9580, 9575,
    9576, 9572, 9573, 9561, 9560, 9554, 9555, 9579, 9578, 9496, 9484, 9608, 9604, 9612, 9616, 9600,
    945, 223, 915, 960, 931, 963, 181, 964, 934, 920, 937, 948, 8734, 966, 949, 8745,
    8801, 177, 8805, 8804, 8992, 8993, 247, 8776, 176, 8729, 183, 8730, 8319, 178, 9632, 160,
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub version: u32,
    pub sequence: u32,
    pub directory: String,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub added: u32,
    pub retained: u32,
    pub unidentified: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub version: u32,
    pub target: String,
    #[serde(rename = "expectedPrior")]
    pub expected_prior: serde_json::Value,
    pub publication: Record,
    pub summary: Summary,
}

pub fn need(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

pub fn io_err<T>(value: std::io::Result<T>) -> Result<T> {
    value.map_err(|e| e.to_string())
}

pub fn is_cp437_char(c: char) -> bool {
    let cp = c as u32;
    if cp < 0x80 {
        return true;
    }
    u16::try_from(cp).is_ok_and(|u| CP437_HIGH.contains(&u))
}

pub fn is_cp437_str(s: &str) -> bool {
    s.chars().all(is_cp437_char)
}

pub fn is_protected_path(rel: &str) -> bool {
    let file_name = rel.rsplit('/').next().unwrap_or(rel);
    PROTECTED_FILENAMES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(file_name))
}

/// Validates basic relative path safety (no traversal, backslashes, colons, control chars).
pub fn relative(name: &str) -> Result<()> {
    need(
        !name.is_empty()
            && name.len() <= 255
            && !name.contains(['\\', ':'])
            && !name.chars().any(|c| c < ' ' || c == '\u{7f}'),
        "unsafe path",
    )?;
    need(
        name.split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".."),
        "unsafe path",
    )
}

/// Validates a catalog release `rel_path` per `sd-catalog-contract.v1.json` (CP437 + 227/234 B limit).
pub fn validate_media_path(name: &str) -> Result<()> {
    relative(name)?;
    let max_len = if name.starts_with("common/") || name.starts_with("alfatreze.SpectrumDeck/") {
        ROOT_REL_MAX_BYTES
    } else {
        COMMON_REL_MAX_BYTES
    };
    need(name.len() <= max_len, "path exceeds firmware length limit")?;
    need(is_cp437_str(name), "non-CP437 path")?;
    Ok(())
}

/// Normalizes a catalog release `rel_path` to its location under `Assets/spectrumdeck/`.
pub fn assets_subpath_for_release(rel_path: &str) -> Result<String> {
    validate_media_path(rel_path)?;
    if rel_path.starts_with("common/") || rel_path.starts_with("alfatreze.SpectrumDeck/") {
        Ok(rel_path.to_string())
    } else {
        Ok(format!("common/{rel_path}"))
    }
}

/// Normalizes a catalog release `rel_path` to `common`-relative form if it lives under `common/`.
pub fn common_relative_from_release(rel_path: &str) -> String {
    rel_path
        .strip_prefix("common/")
        .unwrap_or(rel_path)
        .to_string()
}

pub fn safe(root: &Path, name: &str) -> Result<PathBuf> {
    relative(name)?;
    let mut path = root.to_owned();
    let mut probe = PathBuf::new();
    for component in root.components() {
        probe.push(component);
        if let Ok(m) = fs::symlink_metadata(&probe) {
            need(!m.is_symlink(), "symlink root")?;
        }
    }
    for part in name.split('/') {
        path.push(part);
        if let Ok(m) = fs::symlink_metadata(&path) {
            need(!m.is_symlink(), "symlink asset")?;
        }
    }
    Ok(path)
}

pub fn hash(path: &Path) -> Result<(String, u64)> {
    let mut f = io_err(File::open(path))?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut size = 0u64;
    loop {
        let n = io_err(f.read(&mut buf))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        need(size <= 256 * 1024 * 1024, "file size limit")?;
        digest.update(&buf[..n]);
    }
    Ok((format!("{:x}", digest.finalize()), size))
}

pub fn json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = io_err(File::open(path))?;
    need(io_err(file.metadata())?.len() <= MAX_JSON, "JSON size limit")?;
    serde_json::from_reader(file).map_err(|e| e.to_string())
}

pub fn sort_alias(title: &str) -> String {
    title
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .case_fold()
        .collect()
}

pub fn az_bucket(title: &str) -> usize {
    let alias = sort_alias(title);
    match alias.as_bytes().first().copied() {
        Some(b @ b'a'..=b'z') => (b - b'a' + 1) as usize,
        _ => 0,
    }
}

pub fn format_id(s: &str) -> Result<u16> {
    match s {
        "fixture" => Ok(0),
        "tap" => Ok(1),
        "tzx" => Ok(2),
        "z80" => Ok(3),
        "sna" => Ok(4),
        "dsk" => Ok(5),
        "trd" => Ok(6),
        "vhd" => Ok(7),
        "szx" => Ok(8),
        _ => Err(format!("unknown format: {s}")),
    }
}

pub fn format_name(id: u16) -> Result<&'static str> {
    match id {
        0 => Ok("fixture"),
        1 => Ok("tap"),
        2 => Ok("tzx"),
        3 => Ok("z80"),
        4 => Ok("sna"),
        5 => Ok("dsk"),
        6 => Ok("trd"),
        7 => Ok("vhd"),
        8 => Ok("szx"),
        _ => Err(format!("unknown formatId: {id}")),
    }
}

pub fn is_launchable_ext(ext: &str) -> bool {
    matches!(ext, "tap" | "tzx" | "z80" | "sna")
}

pub fn is_non_launchable_media_ext(ext: &str) -> bool {
    matches!(ext, "dsk" | "trd" | "vhd" | "szx")
}

pub fn model_id(s: &str) -> Result<u16> {
    match s {
        "48k" => Ok(1),
        "128k" => Ok(2),
        "pentagon" => Ok(3),
        _ => Err(format!("unknown model: {s}")),
    }
}

pub fn model_name(id: u16) -> Result<&'static str> {
    match id {
        1 => Ok("48k"),
        2 => Ok("128k"),
        3 => Ok("pentagon"),
        _ => Err(format!("unknown modelId: {id}")),
    }
}

fn u32at(data: &[u8], at: usize) -> usize {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
}

fn u16at(data: &[u8], at: usize) -> usize {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap()) as usize
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn read_str(data: &[u8], start: usize, offset: usize) -> Result<&str> {
    let at = start.checked_add(offset).ok_or("string overflow")?;
    need(
        at < data.len() && (offset == 0 || data[at - 1] == 0),
        "string boundary",
    )?;
    let tail = &data[at..];
    let end = tail
        .iter()
        .take(MAX_TEXT_BYTES + 1)
        .position(|b| *b == 0)
        .ok_or("unterminated string")?;
    std::str::from_utf8(&tail[..end]).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexRelease {
    pub sha256: String,
    pub path: String,
    pub bytes: u32,
    pub format: String,
    pub model: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexGame {
    pub id: String,
    pub title: String,
    pub sort: String,
    pub details: String,
    pub releases: Vec<IndexRelease>,
    pub default_release: u16,
    pub collection_mask: u32,
    pub art_offset: u32,
    pub art_length: u32,
    /// Optional preserved raw 256-byte `CTL1` record (with bytes `0..4` re-indexed on encode).
    pub ctl_raw: Option<[u8; CTL_ENTRY_BYTES]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedIndex {
    pub minor: u16,
    pub generation: u32,
    pub games: Vec<IndexGame>,
    pub collections: BTreeMap<usize, String>,
    pub az_jump: Option<[u32; 27]>,
    pub has_ctl: bool,
}

/// Decodes and validates a `SDEKIDX1` v1.0, v1.1, or v1.2 binary catalog.
pub fn decode_index(data: &[u8]) -> Result<DecodedIndex> {
    need(
        data.len() >= HEADER_BYTES && data.len() <= MAX_CATALOG_BYTES,
        "index length",
    )?;
    need(&data[..8] == b"SDEKIDX1", "bad index magic")?;
    let major = u16at(data, 8);
    let minor = u16at(data, 10) as u16;
    let hb = u32at(data, 12);
    let total = u32at(data, 16);
    let generation = u32at(data, 20) as u32;
    let ng = u32at(data, 24);
    let nr = u32at(data, 28);
    let go = u32at(data, 32);
    let ro = u32at(data, 36);
    let so = u32at(data, 40);
    let ns = u32at(data, 44);
    let gs = u16at(data, 48);
    let rs = u16at(data, 50);
    let payload_crc = u32at(data, 52) as u32;
    let header_crc = u32at(data, 56) as u32;
    let flags = u32at(data, 60) as u32;

    need(major == 1 && hb == HEADER_BYTES && total == data.len(), "index header")?;
    let valid_flags = flags == 0
        || (minor == 1 && flags == FLAG_V11_NAV)
        || (minor >= 2 && (flags & !(FLAG_V11_NAV | FLAG_V12_CTL)) == 0);
    need(valid_flags, "unknown index flags")?;

    let mut header = data[..HEADER_BYTES].to_vec();
    header[56..60].fill(0);
    need(
        crc32fast::hash(&header) == header_crc && crc32fast::hash(&data[HEADER_BYTES..]) == payload_crc,
        "index CRC mismatch",
    )?;

    need(
        ng <= MAX_GAMES
            && nr <= MAX_RELEASES
            && gs >= GAME_STRIDE
            && rs >= RELEASE_STRIDE
            && go == HEADER_BYTES
            && ro == go + ng * gs
            && so == ro + nr * rs,
        "index section layout",
    )?;
    let has_nav = (flags & FLAG_V11_NAV) != 0;
    let has_ctl = (flags & FLAG_V12_CTL) != 0;
    let nav_bytes = if has_nav { NAV_TRAILER_BYTES } else { 0 };
    let ctl_off = so
        .checked_add(ns)
        .and_then(|v| v.checked_add(nav_bytes))
        .ok_or("index offset overflow")?;
    if has_ctl {
        need(ctl_off + CTL_HEADER_BYTES <= total, "truncated CTL1 header")?;
    } else {
        need(ctl_off == total, "invalid trailing bytes")?;
    }

    let mut flat_releases = Vec::with_capacity(nr);
    let mut seen_hashes = BTreeSet::new();
    for i in 0..nr {
        let at = ro + i * rs;
        let sha = data[at..at + 32]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        need(seen_hashes.insert(sha.clone()), "duplicate release hash")?;
        let path = read_str(data, so, u32at(data, at + 32))?;
        validate_media_path(path)?;
        let size = u32at(data, at + 36) as u32;
        need(size > 0, "zero-byte release")?;
        let fmt = format_name(u16at(data, at + 40) as u16)?;
        let mdl = model_name(u16at(data, at + 42) as u16)?;
        need(
            data[at + 44..at + 68].iter().all(|b| *b == 0)
                && data[at + 72..at + 80].iter().all(|b| *b == 0),
            "unsupported release fields",
        )?;
        let label = read_str(data, so, u32at(data, at + 68))?;
        flat_releases.push(IndexRelease {
            sha256: sha,
            path: path.to_string(),
            bytes: size,
            format: fmt.to_string(),
            model: mdl.to_string(),
            label: label.to_string(),
        });
    }

    let mut games = Vec::with_capacity(ng);
    let mut seen_ids = BTreeSet::new();
    let mut next_release = 0usize;
    for i in 0..ng {
        let at = go + i * gs;
        let raw_id: [u8; 16] = data[at..at + 16].try_into().unwrap();
        let id = uuid::Uuid::from_bytes(raw_id).to_string();
        need(seen_ids.insert(raw_id), "duplicate game ID")?;
        let title = read_str(data, so, u32at(data, at + 16))?;
        need(!title.is_empty() && title.len() <= 255, "invalid title")?;
        let sort = read_str(data, so, u32at(data, at + 20))?;
        let details = read_str(data, so, u32at(data, at + 24))?;
        let first = u32at(data, at + 28);
        let count = u16at(data, at + 32);
        let gf = u16at(data, at + 34);
        let art_offset = u32at(data, at + 36) as u32;
        let art_length = u32at(data, at + 40) as u32;
        let default_release = u16at(data, at + 44) as u16;
        let reserved16 = u16at(data, at + 46);
        let collection_mask = u32at(data, at + 48) as u32;
        let details_len = u32at(data, at + 52);

        need(gf == 0 && reserved16 == 0 && data[at + 56..at + 64].iter().all(|b| *b == 0), "unsupported game reserved fields")?;
        need(
            first == next_release
                && count > 0
                && first + count <= nr
                && (default_release as usize) < count
                && details.len() == details_len,
            "invalid game ownership or details length",
        )?;
        next_release += count;

        let valid_art = (art_offset == 0 && art_length == 0)
            || (art_offset as usize >= ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES
                && (art_length as usize == TILE_V10_BYTES || art_length as usize == TILE_V11_BYTES)
                && (art_offset as usize - ART_HEADER_BYTES - ART_GLOBAL_PAL_BYTES)
                    % (art_length as usize)
                    == 0);
        need(valid_art, "invalid artwork reference")?;

        let rels = flat_releases[first..first + count].to_vec();
        games.push(IndexGame {
            id,
            title: title.to_string(),
            sort: sort.to_string(),
            details: details.to_string(),
            releases: rels,
            default_release,
            collection_mask,
            art_offset,
            art_length,
            ctl_raw: None,
        });
    }
    need(next_release == nr, "orphan releases")?;

    let mut az_jump_out = None;
    let mut collections = BTreeMap::new();
    if has_nav {
        let nav_at = so + ns;
        need(&data[nav_at..nav_at + 4] == b"NAV1", "invalid NAV1 magic")?;
        need(
            data[nav_at + 240..nav_at + 248].iter().all(|b| *b == 0),
            "non-zero NAV1 reserved bytes",
        )?;
        let mut az = [INVALID_U32; 27];
        for (i, slot) in az.iter_mut().enumerate() {
            let jmp = u32at(data, nav_at + 4 + i * 4) as u32;
            need(jmp == INVALID_U32 || (jmp as usize) < ng, "azJump out of bounds")?;
            *slot = jmp;
        }
        az_jump_out = Some(az);
        for bit in 0..32 {
            let off = u32at(data, nav_at + 112 + bit * 4) as u32;
            if off != INVALID_U32 {
                let cname = read_str(data, so, off as usize)?;
                collections.insert(bit, cname.to_string());
            }
        }
    }

    if has_ctl {
        need(&data[ctl_off..ctl_off + 4] == b"CTL1", "invalid CTL1 magic")?;
        let ccount = u32at(data, ctl_off + 4);
        let cstride = u16at(data, ctl_off + 8);
        let cver = u16at(data, ctl_off + 10);
        let cres = u32at(data, ctl_off + 12);
        need(
            cver == 1 && cres == 0 && cstride >= CTL_ENTRY_BYTES && ccount <= ng,
            "invalid CTL1 header",
        )?;
        need(
            total == ctl_off + CTL_HEADER_BYTES + ccount * cstride,
            "CTL1 length mismatch",
        )?;
        let mut prev_idx: isize = -1;
        for ci in 0..ccount {
            let eoff = ctl_off + CTL_HEADER_BYTES + ci * cstride;
            let gidx = u32at(data, eoff);
            need(gidx < ng && (gidx as isize) > prev_idx, "invalid or unsorted CTL1 gameIndex")?;
            prev_idx = gidx as isize;
            let sc_cnt = data[eoff + 4];
            let def_sc = data[eoff + 5];
            let rad_cnt = data[eoff + 6];
            let mac_len = data[eoff + 7];
            need(
                (1..=2).contains(&sc_cnt)
                    && def_sc < sc_cnt
                    && rad_cnt <= 8
                    && mac_len <= 4
                    && data[eoff + 240..eoff + 256].iter().all(|b| *b == 0),
                "invalid CTL1 entry",
            )?;
            let mut raw = [0u8; CTL_ENTRY_BYTES];
            raw.copy_from_slice(&data[eoff..eoff + CTL_ENTRY_BYTES]);
            games[gidx].ctl_raw = Some(raw);
        }
    }

    Ok(DecodedIndex {
        minor,
        generation,
        games,
        collections,
        az_jump: az_jump_out,
        has_ctl,
    })
}

/// Encodes a catalog into `SDEKIDX1` v1.1 (`NAV1`) or v1.2 (`NAV1` + `CTL1` when any game has `ctl_raw` or `minor >= 2`).
pub fn encode_index(
    games_in: &[IndexGame],
    collections: &[String],
    generation: u32,
    minor: u16,
) -> Result<Vec<u8>> {
    need(generation > 0 && games_in.len() <= MAX_GAMES, "catalog generation/count")?;
    need((0..=2).contains(&minor), "unsupported catalog minor")?;
    need(collections.len() <= 32, "too many collections")?;
    for col in collections {
        need(!col.is_empty() && col.len() <= 64 && !col.contains('\0'), "invalid collection name")?;
    }

    let mut strings = Vec::new();
    let mut interned = BTreeMap::<String, u32>::new();
    let mut intern = |s: &str| -> Result<u32> {
        need(!s.contains('\0') && s.len() <= MAX_TEXT_BYTES, "invalid text")?;
        if let Some(&off) = interned.get(s) {
            return Ok(off);
        }
        let off = u32::try_from(strings.len()).map_err(|_| "string table overflow".to_string())?;
        strings.extend_from_slice(s.as_bytes());
        strings.push(0);
        interned.insert(s.to_string(), off);
        Ok(off)
    };

    let mut game_records = Vec::with_capacity(games_in.len() * GAME_STRIDE);
    let mut release_records = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_hashes = BTreeSet::new();
    let mut az_jump = [INVALID_U32; 27];
    let mut ctl_entries: Vec<[u8; CTL_ENTRY_BYTES]> = Vec::new();
    let mut next_rel = 0usize;

    for (idx, game) in games_in.iter().enumerate() {
        let uid = uuid::Uuid::parse_str(&game.id).map_err(|e| e.to_string())?;
        need(seen_ids.insert(*uid.as_bytes()), "duplicate game ID")?;
        need(
            !game.title.is_empty()
                && game.title.len() <= 255
                && !game.releases.is_empty()
                && game.releases.len() <= 65535
                && (game.default_release as usize) < game.releases.len(),
            "invalid game fields",
        )?;

        if let Some(mut ctl) = game.ctl_raw {
            need(minor >= 2, "CTL1 controls metadata requires minor >= 2")?;
            put32(&mut ctl, 0, idx as u32);
            ctl_entries.push(ctl);
        }

        let bucket = az_bucket(&game.title);
        if az_jump[bucket] == INVALID_U32 {
            az_jump[bucket] = idx as u32;
        }

        for rel in &game.releases {
            validate_media_path(&rel.path)?;
            need(
                rel.sha256.len() == 64
                    && rel
                        .sha256
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    && seen_hashes.insert(rel.sha256.clone())
                    && rel.bytes > 0,
                "invalid or duplicate release",
            )?;
            let mut r = [0u8; RELEASE_STRIDE];
            for i in 0..32 {
                r[i] = u8::from_str_radix(&rel.sha256[2 * i..2 * i + 2], 16)
                    .map_err(|e| e.to_string())?;
            }
            put32(&mut r, 32, intern(&rel.path)?);
            put32(&mut r, 36, rel.bytes);
            put16(&mut r, 40, format_id(&rel.format)?);
            put16(&mut r, 42, model_id(&rel.model)?);
            put32(&mut r, 68, intern(&rel.label)?);
            release_records.extend_from_slice(&r);
        }

        let mut g = [0u8; GAME_STRIDE];
        g[..16].copy_from_slice(uid.as_bytes());
        put32(&mut g, 16, intern(&game.title)?);
        let sort_val = if game.sort.is_empty() {
            sort_alias(&game.title)
        } else {
            game.sort.clone()
        };
        put32(&mut g, 20, intern(&sort_val)?);
        put32(&mut g, 24, intern(&game.details)?);
        put32(&mut g, 28, next_rel as u32);
        put16(&mut g, 32, game.releases.len() as u16);
        put32(&mut g, 36, game.art_offset);
        put32(&mut g, 40, game.art_length);
        put16(&mut g, 44, game.default_release);
        put32(&mut g, 48, game.collection_mask);
        put32(&mut g, 52, game.details.len() as u32);
        game_records.extend_from_slice(&g);
        next_rel += game.releases.len();
    }

    let mut flags = 0u32;
    let mut nav_blob = Vec::new();
    if minor >= 1 {
        let mut col_offsets = [INVALID_U32; 32];
        for (bit, name) in collections.iter().enumerate() {
            col_offsets[bit] = intern(name)?;
        }
        drop(intern);
        nav_blob.resize(NAV_TRAILER_BYTES, 0);
        nav_blob[..4].copy_from_slice(b"NAV1");
        for (i, &jmp) in az_jump.iter().enumerate() {
            put32(&mut nav_blob, 4 + i * 4, jmp);
        }
        for (i, &off) in col_offsets.iter().enumerate() {
            put32(&mut nav_blob, 112 + i * 4, off);
        }
        flags |= FLAG_V11_NAV;
    } else {
        drop(intern);
    }

    let mut ctl_blob = Vec::new();
    if minor >= 2 {
        ctl_blob.resize(CTL_HEADER_BYTES, 0);
        ctl_blob[..4].copy_from_slice(b"CTL1");
        put32(&mut ctl_blob, 4, ctl_entries.len() as u32);
        put16(&mut ctl_blob, 8, CTL_ENTRY_BYTES as u16);
        put16(&mut ctl_blob, 10, 1);
        put32(&mut ctl_blob, 12, 0);
        for entry in &ctl_entries {
            ctl_blob.extend_from_slice(entry);
        }
        flags |= FLAG_V12_CTL;
    }

    let nr = next_rel;
    let go = HEADER_BYTES;
    let ro = go + game_records.len();
    let so = ro + release_records.len();
    let ns = strings.len();
    let total = HEADER_BYTES + game_records.len() + release_records.len() + ns + nav_blob.len() + ctl_blob.len();
    need(total <= MAX_CATALOG_BYTES, "catalog exceeds 64 MiB")?;

    let mut out = Vec::with_capacity(total);
    out.resize(HEADER_BYTES, 0);
    out[..8].copy_from_slice(b"SDEKIDX1");
    put16(&mut out, 8, 1);
    put16(&mut out, 10, minor);
    put32(&mut out, 12, HEADER_BYTES as u32);
    put32(&mut out, 16, total as u32);
    put32(&mut out, 20, generation);
    put32(&mut out, 24, games_in.len() as u32);
    put32(&mut out, 28, nr as u32);
    put32(&mut out, 32, go as u32);
    put32(&mut out, 36, ro as u32);
    put32(&mut out, 40, so as u32);
    put32(&mut out, 44, ns as u32);
    put16(&mut out, 48, GAME_STRIDE as u16);
    put16(&mut out, 50, RELEASE_STRIDE as u16);
    put32(&mut out, 60, flags);

    out.extend_from_slice(&game_records);
    out.extend_from_slice(&release_records);
    out.extend_from_slice(&strings);
    out.extend_from_slice(&nav_blob);
    out.extend_from_slice(&ctl_blob);

    let payload_crc = crc32fast::hash(&out[HEADER_BYTES..]);
    put32(&mut out, 52, payload_crc);
    let header_crc = crc32fast::hash(&out[..HEADER_BYTES]);
    put32(&mut out, 56, header_crc);

    decode_index(&out)?;
    Ok(out)
}

/// Writes a live SD artifact atomically (`temp -> readback & verify -> rename .prev -> rename temp -> remove .prev`),
/// refusing to ever touch protected core/user files.
pub fn atomic_write_verified<F>(
    pocket: &Path,
    rel_target: &str,
    bytes: &[u8],
    verify_fn: F,
) -> Result<()>
where
    F: FnOnce(&[u8]) -> Result<()>,
{
    relative(rel_target)?;
    need(!is_protected_path(rel_target), "refusing to modify protected file")?;
    need(
        rel_target == INDEX_REL || rel_target == ARTWORK_REL,
        "only live index.bin and artwork.bin may be written directly",
    )?;

    let live = safe(pocket, rel_target)?;
    let parent = live.parent().ok_or("missing parent directory")?;
    io_err(fs::create_dir_all(parent))?;

    let file_name = live
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid target filename")?;
    let temp = parent.join(format!(".{file_name}.tmp"));
    let prev = parent.join(format!(".{file_name}.prev"));

    let _ = fs::remove_file(&temp);
    {
        let mut f = io_err(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp),
        )?;
        io_err(f.write_all(bytes))?;
        io_err(f.sync_all())?;
    }

    let read_back = io_err(fs::read(&temp))?;
    if read_back != bytes {
        let _ = fs::remove_file(&temp);
        return Err(format!("read-back mismatch writing {rel_target}"));
    }
    if let Err(e) = verify_fn(&read_back) {
        let _ = fs::remove_file(&temp);
        return Err(format!("verification failed for {rel_target}: {e}"));
    }

    let _ = fs::remove_file(&prev);
    let had_old = live.exists();
    if had_old {
        if let Err(e) = fs::rename(&live, &prev) {
            let _ = fs::remove_file(&temp);
            return Err(format!("failed to stage backup for {rel_target}: {e}"));
        }
    }

    if let Err(e) = fs::rename(&temp, &live) {
        if had_old {
            let _ = fs::rename(&prev, &live);
        }
        let _ = fs::remove_file(&temp);
        return Err(format!("failed to commit {rel_target}: {e}"));
    }

    let _ = fs::remove_file(&prev);
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy prepared-bundle verification & installation (`Advanced options`)
// ---------------------------------------------------------------------------

fn legacy_index(data: &[u8], record: &Record, sizes: &BTreeMap<String, u64>) -> Result<()> {
    let decoded = decode_index(data)?;
    need(decoded.generation == record.sequence, "index generation mismatch")?;
    let media_count = record
        .files
        .keys()
        .filter(|p| p.starts_with("media/"))
        .count();
    let total_releases: usize = decoded.games.iter().map(|g| g.releases.len()).sum();
    need(media_count == total_releases, "unreferenced media inventory")?;
    for g in &decoded.games {
        for r in &g.releases {
            need(
                record.files.get(&r.path) == Some(&r.sha256)
                    && sizes.get(&r.path) == Some(&(r.bytes as u64)),
                "index media inventory",
            )?;
        }
    }
    Ok(())
}

pub fn verify(root: &Path, record: &Record) -> Result<()> {
    need(
        record.version == 1 && record.sequence > 0 && record.files.len() <= 100003,
        "record version/count",
    )?;
    relative(&record.directory)?;
    let parts = record.directory.split('/').collect::<Vec<_>>();
    need(
        parts.len() == 2
            && parts[0] == "generations"
            && parts[1].len() == 43
            && parts[1].as_bytes()[10] == b'-'
            && parts[1].as_bytes()[..10].iter().all(|b| b.is_ascii_digit())
            && parts[1].as_bytes()[11..]
                .iter()
                .all(|b| b.is_ascii_hexdigit()),
        "generation directory",
    )?;
    let base = safe(root, &record.directory)?;
    let mut sizes = BTreeMap::new();
    let mut total = 0u64;
    for (name, sha) in &record.files {
        relative(name)?;
        need(
            sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "digest",
        )?;
        need(
            ["index.bin", "catalog.json", "import-report.json"].contains(&name.as_str())
                || name.starts_with("media/"),
            "unexpected generated file",
        )?;
        let (actual, size) = hash(&safe(&base, name)?)?;
        need(&actual == sha, "digest mismatch")?;
        total += size;
        need(total <= 8 * 1024 * 1024 * 1024, "library size limit")?;
        sizes.insert(name.clone(), size);
    }
    for name in ["index.bin", "catalog.json", "import-report.json"] {
        need(
            record.files.contains_key(name),
            "missing required inventory",
        )?;
    }
    let path = safe(&base, "index.bin")?;
    need(
        io_err(fs::metadata(&path))?.len() <= 64 * 1024 * 1024,
        "index size",
    )?;
    legacy_index(&io_err(fs::read(path))?, record, &sizes)
}

pub fn latest(root: &Path) -> Result<Option<(String, Record)>> {
    let mut valid = vec![];
    let mut found = false;
    for slot in ["publication-a.json", "publication-b.json"] {
        let path = safe(root, slot)?;
        if path.exists() {
            found = true;
            if let Ok(record) = json::<Record>(&path)
                && verify(root, &record).is_ok()
            {
                valid.push((slot.to_string(), record));
            }
        }
    }
    valid.sort_by_key(|(_, r)| std::cmp::Reverse(r.sequence));
    need(
        !found || !valid.is_empty(),
        "no valid library generation; repair before import",
    )?;
    Ok(valid.into_iter().next())
}

pub fn bundle(host: &Path, name: &str) -> Result<Bundle> {
    need(
        !name.is_empty()
            && name.len() <= 80
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "bundle name: use letters, digits, hyphen or underscore",
    )?;
    let root = safe(host, &format!("bundles/{name}"))?;
    let b: Bundle = json(&safe(&root, "bundle.json")?)?;
    need(
        b.version == 1 && b.target == TARGET && b.summary.added > 0,
        "bundle version/target/summary",
    )?;
    verify(&root, &b.publication)?;
    Ok(b)
}

fn expected(b: &Bundle) -> Result<Option<Record>> {
    if b.expected_prior == serde_json::json!({}) {
        Ok(None)
    } else {
        serde_json::from_value(b.expected_prior.clone())
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn install(host: &Path, pocket: &Path, name: &str, log: impl Fn(&str)) -> Result<Record> {
    let b = bundle(host, name)?;
    let source = safe(host, &format!("bundles/{name}"))?;
    let root = safe(pocket, TARGET)?;
    io_err(fs::create_dir_all(&root))?;
    let lockpath = safe(&root, ".publish.lock")?;
    let mut lock = io_err(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lockpath),
    )?;
    io_err(lock.write_all(b"Pocket Sync SpectrumDeck\n"))?;
    io_err(lock.sync_all())?;
    let _guard = Lock(lockpath);
    let prior = latest(&root)?;
    if prior.as_ref().map(|(_, r)| r) == Some(&b.publication) {
        log("This exact bundle is already published.\n");
        return Ok(b.publication);
    }
    need(
        prior.as_ref().map(|(_, r)| r) == expected(&b)?.as_ref(),
        "library changed since bundle preparation; prepare again",
    )?;
    if let Some((_, old)) = &prior {
        for (path, sha) in &old.files {
            if path.starts_with("media/") {
                need(
                    b.publication.files.get(path) == Some(sha),
                    "bundle would remove an existing release",
                )?;
            }
        }
    }
    let sequence = prior
        .as_ref()
        .map_or(Some(1), |(_, r)| r.sequence.checked_add(1));
    need(sequence == Some(b.publication.sequence), "bundle sequence")?;
    let destination = safe(&root, &b.publication.directory)?;
    io_err(fs::create_dir_all(&destination))?;
    let sourcebase = safe(&source, &b.publication.directory)?;
    for (name, sha) in &b.publication.files {
        log(&format!("Copying {name}\n"));
        let dst = safe(&destination, name)?;
        if dst.exists() {
            need(
                hash(&dst)?.0 == *sha,
                "conflicting incomplete generation; inspect before retry",
            )?;
            continue;
        }
        io_err(fs::create_dir_all(dst.parent().unwrap()))?;
        let mut input = io_err(File::open(safe(&sourcebase, name)?))?;
        let mut output = io_err(OpenOptions::new().write(true).create_new(true).open(&dst))?;
        io_err(std::io::copy(&mut input, &mut output))?;
        io_err(output.sync_all())?;
    }
    log("Verifying copied generation before publication.\n");
    verify(&root, &b.publication)?;
    let slot = if prior.as_ref().map(|(s, _)| s.as_str()) == Some("publication-a.json") {
        "publication-b.json"
    } else {
        "publication-a.json"
    };
    let temporary = safe(&root, ".spectrumdeck-publication.tmp")?;
    let mut file = io_err(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary),
    )?;
    io_err(file.write_all(&serde_json::to_vec_pretty(&b.publication).map_err(|e| e.to_string())?))?;
    io_err(file.sync_all())?;
    drop(file);
    io_err(fs::rename(&temporary, safe(&root, slot)?))?;
    need(
        latest(&root)?.as_ref().map(|(_, r)| r) == Some(&b.publication),
        "commit readback failed; inspect publication",
    )?;
    log("Publication verified. Safely eject the Pocket card in the host OS.\n");
    Ok(b.publication)
}
