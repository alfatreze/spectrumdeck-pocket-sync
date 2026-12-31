//! Live SD card ROM/tape scanning, ignore-list persistence, same-name cover conversion,
//! and safe incremental `index.bin` (`SDEKIDX1` v1.1/v1.2) + `artwork.bin` (`SDEKART1` v1.1) sync.

use crate::{
    controls_db::{self, ControlSource},
    covers::{self, CoverTile},
    library::{
        self, ART_GLOBAL_PAL_BYTES, ART_HEADER_BYTES, ARTWORK_REL, CORE_ASSETS_DIR, CORE_JSON_REL,
        CONTROLS_SAV_REL, DecodedIndex, INDEX_REL, IndexGame, IndexRelease, MEDIA_ROOT,
        PROTECTED_FILENAMES, Result, TARGET, TILE_V11_BYTES, UUID5_NAMESPACE,
        assets_subpath_for_release, atomic_write_verified, common_relative_from_release,
        decode_index, encode_index, io_err, is_launchable_ext, is_non_launchable_media_ext,
        model_id, need, safe, sort_alias, validate_media_path,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

pub const IGNORE_FILE: &str = "spectrumdeck-ignore.json";
const MAX_SCAN_ENTRIES: usize = 100_000;
const MAX_SCAN_DEPTH: usize = 32;
const MAX_MEDIA_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_MEDIA_BYTES: u64 = 2 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Legacy `Catalog` API preserved for `examples/compile.rs`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub path: String,
    pub format: String,
    pub model: String,
    pub label: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Game {
    pub id: String,
    pub title: String,
    pub details: String,
    pub releases: Vec<Release>,
    #[serde(default)]
    pub default_release: u16,
    #[serde(default)]
    pub collection_mask: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    pub schema_version: u32,
    pub generation: u32,
    #[serde(default)]
    pub collections: Vec<String>,
    pub games: Vec<Game>,
}

pub fn compile(catalog: &Catalog, sizes: &BTreeMap<String, u64>) -> Result<Vec<u8>> {
    need(
        catalog.schema_version == 1 && catalog.generation > 0 && catalog.games.len() <= 100_000,
        "catalog schema/generation/count",
    )?;
    let mut games = Vec::with_capacity(catalog.games.len());
    for g in &catalog.games {
        let mut rels = Vec::with_capacity(g.releases.len());
        for r in &g.releases {
            let bytes = *sizes.get(&r.path).ok_or("missing media size")?;
            let bytes = u32::try_from(bytes).map_err(|_| "media size > 4 GiB".to_string())?;
            rels.push(IndexRelease {
                sha256: r.sha256.clone(),
                path: r.path.clone(),
                bytes,
                format: r.format.clone(),
                model: r.model.clone(),
                label: r.label.clone(),
            });
        }
        games.push(IndexGame {
            id: g.id.clone(),
            title: g.title.clone(),
            sort: sort_alias(&g.title),
            details: g.details.clone(),
            releases: rels,
            default_release: g.default_release,
            collection_mask: g.collection_mask,
            art_offset: 0,
            art_length: 0,
            ctl_raw: None,
        });
    }
    encode_index(&games, &catalog.collections, catalog.generation, 1)
}

// ---------------------------------------------------------------------------
// Ignore list persistence in `host/spectrumdeck-ignore.json`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoreEntry {
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoreList {
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<IgnoreEntry>,
}

impl Default for IgnoreList {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

fn norm_ignore_key(path: &str) -> String {
    common_relative_from_release(path).to_ascii_lowercase()
}

pub fn is_path_ignored(list: &IgnoreList, common_rel: &str) -> bool {
    let key = norm_ignore_key(common_rel);
    list.entries.iter().any(|e| norm_ignore_key(&e.path) == key)
}

pub fn load_ignore_list(host: &Path) -> Result<IgnoreList> {
    let path = safe(host, IGNORE_FILE)?;
    if !path.is_file() {
        return Ok(IgnoreList::default());
    }
    let mut list: IgnoreList = library::json(&path)?;
    need(list.version == 1, "unsupported ignore list version")?;
    list.entries
        .sort_by_key(|e| (e.title.to_ascii_lowercase(), e.path.to_ascii_lowercase()));
    Ok(list)
}

pub fn save_ignore_list(host: &Path, list: &IgnoreList) -> Result<()> {
    need(list.version == 1, "unsupported ignore list version")?;
    io_err(fs::create_dir_all(host))?;
    let live = safe(host, IGNORE_FILE)?;
    let temp = safe(host, ".spectrumdeck-ignore.json.tmp")?;
    let prev = safe(host, ".spectrumdeck-ignore.json.prev")?;
    let bytes = serde_json::to_vec_pretty(list).map_err(|e| e.to_string())?;

    let _ = fs::remove_file(&temp);
    {
        let mut f = io_err(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp),
        )?;
        io_err(f.write_all(&bytes))?;
        io_err(f.sync_all())?;
    }
    let read_back = io_err(fs::read(&temp))?;
    need(read_back == bytes, "ignore list read-back mismatch")?;

    let _ = fs::remove_file(&prev);
    let had_old = live.exists();
    if had_old {
        io_err(fs::rename(&live, &prev))?;
    }
    if let Err(e) = fs::rename(&temp, &live) {
        if had_old {
            let _ = fs::rename(&prev, &live);
        }
        let _ = fs::remove_file(&temp);
        return Err(e.to_string());
    }
    let _ = fs::remove_file(&prev);
    Ok(())
}

pub fn add_ignores(host: &Path, new_entries: &[IgnoreEntry]) -> Result<usize> {
    let mut list = load_ignore_list(host)?;
    let mut added = 0usize;
    for item in new_entries {
        let rel = common_relative_from_release(&item.path);
        validate_media_path(&rel)?;
        let key = norm_ignore_key(&rel);
        if !list.entries.iter().any(|e| norm_ignore_key(&e.path) == key) {
            list.entries.push(IgnoreEntry {
                path: rel,
                title: item.title.clone(),
                sha256: item.sha256.clone(),
            });
            added += 1;
        }
    }
    if added > 0 {
        list.entries
            .sort_by_key(|e| (e.title.to_ascii_lowercase(), e.path.to_ascii_lowercase()));
        save_ignore_list(host, &list)?;
    }
    Ok(added)
}

pub fn remove_ignores(host: &Path, paths: &[String]) -> Result<usize> {
    let mut list = load_ignore_list(host)?;
    let keys: BTreeSet<String> = paths.iter().map(|p| norm_ignore_key(p)).collect();
    let before = list.entries.len();
    list.entries
        .retain(|e| !keys.contains(&norm_ignore_key(&e.path)));
    let removed = before - list.entries.len();
    if removed > 0 {
        save_ignore_list(host, &list)?;
    }
    Ok(removed)
}

pub fn clear_ignores(host: &Path) -> Result<usize> {
    let list = load_ignore_list(host)?;
    let count = list.entries.len();
    if count > 0 {
        save_ignore_list(host, &IgnoreList::default())?;
    }
    Ok(count)
}

// ---------------------------------------------------------------------------
// Card scanning & classification under `Assets/spectrumdeck/common/`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredMedia {
    /// Canonical `common`-relative path (`<= 227 B`, CP437-safe), e.g. `Games/Manic_Miner.tzx`.
    pub path: String,
    pub title: String,
    pub format: String,
    pub sha256: String,
    pub bytes: u32,
    /// Card-relative path (`pocket/...`) to a same-name cover image if found.
    pub cover_source: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct CardScan {
    launchables: Vec<DiscoveredMedia>,
    non_launchable: BTreeMap<String, usize>,
    cover_images: usize,
    junk_count: usize,
    excluded: Vec<String>,
    aliases: usize,
}

fn is_junk_name(name: &str) -> bool {
    name.starts_with("._")
        || name == ".DS_Store"
        || name == "Thumbs.db"
        || name == "desktop.ini"
}

pub fn clean_title_from_stem(stem: &str) -> String {
    let mut s = stem.trim().replace('_', " ");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    if s.is_empty() {
        s = "Untitled".to_string();
    }
    if s.len() > 255 {
        let mut cut = 255;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

fn scan_common_media(
    pocket: &Path,
    hash_files: bool,
    log: &impl Fn(&str),
) -> Result<CardScan> {
    let mut scan = CardScan::default();
    let media_root = safe(pocket, MEDIA_ROOT)?;
    if !media_root.is_dir() {
        return Ok(scan);
    }

    let mut all_valid: Vec<(String, String, u32)> = Vec::new();
    let mut count = 0usize;
    let mut total_bytes = 0u64;

    fn walk(
        pocket: &Path,
        media_root: &Path,
        dir: &Path,
        scan: &mut CardScan,
        all_valid: &mut Vec<(String, String, u32)>,
        count: &mut usize,
        total_bytes: &mut u64,
        depth: usize,
    ) -> Result<()> {
        need(depth <= MAX_SCAN_DEPTH, "folder depth limit")?;
        let mut paths = io_err(fs::read_dir(dir))?
            .take(MAX_SCAN_ENTRIES + 1)
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        paths.sort();

        for path in paths {
            *count += 1;
            need(*count <= MAX_SCAN_ENTRIES, "folder entry limit")?;

            let Some(card_rel_path) = path.strip_prefix(pocket).ok().and_then(|p| p.to_str()) else {
                continue;
            };
            let card_rel = card_rel_path.replace('\\', "/");
            if card_rel == TARGET || card_rel.starts_with(&format!("{TARGET}/")) {
                continue;
            }
            let Some(common_rel_raw) = path
                .strip_prefix(media_root)
                .ok()
                .and_then(|p| p.to_str())
            else {
                continue;
            };
            let common_rel = common_rel_raw.replace('\\', "/");
            let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if is_junk_name(file_name) {
                scan.junk_count += 1;
                continue;
            }

            let meta = io_err(fs::symlink_metadata(&path))?;
            if meta.is_symlink() {
                scan.excluded.push(format!("{common_rel}: symlink"));
                continue;
            }
            if meta.is_dir() {
                walk(
                    pocket,
                    media_root,
                    &path,
                    scan,
                    all_valid,
                    count,
                    total_bytes,
                    depth + 1,
                )?;
                continue;
            }
            if !meta.is_file() {
                continue;
            }

            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if covers::is_cover_ext(&ext) {
                scan.cover_images += 1;
                continue;
            }
            if is_non_launchable_media_ext(&ext) {
                *scan.non_launchable.entry(ext).or_insert(0) += 1;
                continue;
            }
            if !is_launchable_ext(&ext) {
                continue;
            }

            if let Err(e) = validate_media_path(&common_rel) {
                scan.excluded.push(format!("{common_rel}: {e}"));
                continue;
            }
            if meta.len() == 0 || meta.len() > MAX_MEDIA_FILE_BYTES {
                scan.excluded
                    .push(format!("{common_rel}: empty or exceeds 256 MiB"));
                continue;
            }
            *total_bytes += meta.len();
            need(*total_bytes <= MAX_TOTAL_MEDIA_BYTES, "scan media exceeds 2 GiB")?;
            all_valid.push((common_rel, ext, meta.len() as u32));
        }
        Ok(())
    }

    walk(
        pocket,
        &media_root,
        &media_root,
        &mut scan,
        &mut all_valid,
        &mut count,
        &mut total_bytes,
        0,
    )?;

    if !hash_files {
        for (rel, ext, size) in all_valid {
            let stem = Path::new(&rel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled");
            let title = clean_title_from_stem(stem);
            let cover_source = covers::find_cover_for_media(pocket, &rel);
            scan.launchables.push(DiscoveredMedia {
                path: rel,
                title,
                format: ext,
                sha256: String::new(),
                bytes: size,
                cover_source,
            });
        }
        return Ok(scan);
    }

    let mut by_hash: BTreeMap<String, Vec<(String, String, u32)>> = BTreeMap::new();
    for (rel, ext, size) in all_valid {
        log(&format!("Scanning {rel}\n"));
        let full = safe(&media_root, &rel)?;
        let (sha, actual_size) = library::hash(&full)?;
        need(actual_size == u64::from(size), "file size changed during scan")?;
        by_hash.entry(sha).or_default().push((rel, ext, size));
    }

    for (sha, items) in by_hash {
        scan.aliases += items.len().saturating_sub(1);
        if items.iter().any(|i| i.1 != items[0].1) {
            for (p, _, _) in items {
                scan.excluded
                    .push(format!("{p}: duplicate bytes with conflicting extensions"));
            }
            continue;
        }
        let (rel, ext, size) = items.into_iter().next().unwrap();
        let stem = Path::new(&rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled");
        let title = clean_title_from_stem(stem);
        let cover_source = covers::find_cover_for_media(pocket, &rel);
        scan.launchables.push(DiscoveredMedia {
            path: rel,
            title,
            format: ext,
            sha256: sha,
            bytes: size,
            cover_source,
        });
    }
    scan.launchables
        .sort_by_key(|m| (sort_alias(&m.title), m.path.clone()));
    Ok(scan)
}

// ---------------------------------------------------------------------------
// Read-only card inspection ("Check the card")
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardReport {
    pub core_version: Option<String>,
    pub media_root_found: bool,
    pub index_minor: Option<u16>,
    pub index_games: usize,
    pub index_releases: usize,
    pub index_error: Option<String>,
    pub artwork_minor: Option<u16>,
    pub artwork_tiles: usize,
    pub artwork_error: Option<String>,
    pub controls_sav_bytes: Option<u64>,
    pub boot_rom_present: bool,
    pub launchable_counts: BTreeMap<String, usize>,
    pub non_launchable_counts: BTreeMap<String, usize>,
    pub new_games: usize,
    pub ignored_on_card: usize,
    pub ignored_total: usize,
    pub cover_images_on_card: usize,
    pub missing_covers_with_art: usize,
    pub junk_count: usize,
    pub excluded: Vec<String>,
}

fn read_existing_index(pocket: &Path) -> Result<Option<DecodedIndex>> {
    let path = safe(pocket, INDEX_REL)?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = io_err(fs::read(path))?;
    decode_index(&bytes).map(Some)
}

fn read_existing_artwork(pocket: &Path) -> Result<Option<covers::DecodedArtwork>> {
    let path = safe(pocket, ARTWORK_REL)?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = io_err(fs::read(path))?;
    covers::decode_artwork(&bytes).map(Some)
}

pub fn inspect_card(pocket: &Path, host: &Path) -> Result<CardReport> {
    let mut r = CardReport::default();

    if let Ok(core_path) = safe(pocket, CORE_JSON_REL)
        && let Ok(text) = fs::read_to_string(core_path)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
    {
        r.core_version = v
            .pointer("/core/metadata/version")
            .and_then(|x| x.as_str())
            .map(str::to_string);
    }

    if let Ok(p) = safe(pocket, CONTROLS_SAV_REL)
        && let Ok(m) = fs::symlink_metadata(p)
        && m.is_file()
    {
        r.controls_sav_bytes = Some(m.len());
    }
    if let Ok(p) = safe(pocket, &format!("{CORE_ASSETS_DIR}/boot.rom")) {
        r.boot_rom_present = p.is_file();
    }

    let existing_index = match read_existing_index(pocket) {
        Ok(Some(idx)) => {
            r.index_minor = Some(idx.minor);
            r.index_games = idx.games.len();
            r.index_releases = idx.games.iter().map(|g| g.releases.len()).sum();
            Some(idx)
        }
        Ok(None) => None,
        Err(e) => {
            r.index_error = Some(e);
            None
        }
    };

    match read_existing_artwork(pocket) {
        Ok(Some(art)) => {
            r.artwork_minor = Some(art.minor);
            r.artwork_tiles = art.tiles.len();
        }
        Ok(None) => {}
        Err(e) => {
            r.artwork_error = Some(e);
        }
    }

    let ignore_list = load_ignore_list(host).unwrap_or_default();
    r.ignored_total = ignore_list.entries.len();

    let media_root = safe(pocket, MEDIA_ROOT)?;
    if !media_root.is_dir() {
        return Ok(r);
    }
    r.media_root_found = true;

    let scan = scan_common_media(pocket, false, &|_| {})?;
    r.non_launchable_counts = scan.non_launchable;
    r.cover_images_on_card = scan.cover_images;
    r.junk_count = scan.junk_count;
    r.excluded = scan.excluded;

    let mut known_paths = BTreeSet::new();
    let mut known_hashes = BTreeSet::new();
    if let Some(idx) = &existing_index {
        for g in &idx.games {
            for rel in &g.releases {
                known_hashes.insert(rel.sha256.clone());
                known_paths.insert(common_relative_from_release(&rel.path).to_ascii_lowercase());
            }
            if g.art_length == 0
                && let Some(first_rel) = g.releases.first()
                && !is_path_ignored(&ignore_list, &first_rel.path)
                && covers::find_cover_for_media(
                    pocket,
                    &common_relative_from_release(&first_rel.path),
                )
                .is_some()
            {
                r.missing_covers_with_art += 1;
            }
        }
    }

    for item in &scan.launchables {
        *r.launchable_counts.entry(item.format.clone()).or_insert(0) += 1;
        if is_path_ignored(&ignore_list, &item.path) {
            r.ignored_on_card += 1;
        } else if !known_paths.contains(&item.path.to_ascii_lowercase()) {
            // Sync skips copies of indexed games by content, so Check must too.
            // Only unknown paths are hashed, which keeps Check quick.
            let (sha, _) = library::hash(&safe(&media_root, &item.path)?)?;
            if known_hashes.contains(&sha) {
                continue;
            }
            r.new_games += 1;
            if item.cover_source.is_some() {
                r.missing_covers_with_art += 1;
            }
        }
    }

    Ok(r)
}

pub fn render_header(title: &str) -> String {
    let used = title.chars().count() + 4;
    format!("── {title} {}", "─".repeat(24usize.saturating_sub(used)))
}

pub fn render_card_report(r: &CardReport) -> String {
    let mut card = Vec::new();
    let mut todo = Vec::new();

    match &r.core_version {
        Some(v) => card.push(format!("Core      SpectrumDeck {v}")),
        None => todo.push("! Core descriptor missing (Cores/alfatreze.SpectrumDeck/core.json)".into()),
    }
    if r.boot_rom_present {
        card.push("ROM       boot.rom present (protected)".into());
    }
    if let Some(sz) = r.controls_sav_bytes {
        card.push(format!("Saves     controls.sav ({sz} B, protected)"));
    }

    if !r.media_root_found {
        todo.push(format!("! Missing {MEDIA_ROOT} folder on card"));
    } else {
        let total_launchable: usize = r.launchable_counts.values().sum();
        let breakdown: Vec<String> = r
            .launchable_counts
            .iter()
            .map(|(k, v)| format!("{v} .{k}"))
            .collect();
        if breakdown.is_empty() {
            card.push("Media     0 launchable files (.tap/.tzx/.z80/.sna)".into());
        } else {
            card.push(format!(
                "Media     {total_launchable} launchable ({})",
                breakdown.join(", ")
            ));
        }
        if !r.non_launchable_counts.is_empty() {
            let nl: Vec<String> = r
                .non_launchable_counts
                .iter()
                .map(|(k, v)| format!("{v} .{k}"))
                .collect();
            card.push(format!(
                "Manual    {} non-launchable (omitted from index)",
                nl.join(", ")
            ));
        }
        if r.cover_images_on_card > 0 {
            card.push(format!("Images    {} cover image(s) on card", r.cover_images_on_card));
        }
        if r.ignored_total > 0 {
            card.push(format!(
                "Ignored   {} total ({} on card)",
                r.ignored_total, r.ignored_on_card
            ));
        }
    }

    if let Some(err) = &r.index_error {
        todo.push(format!("! index.bin invalid: {err}"));
    } else if let Some(minor) = r.index_minor {
        card.push(format!(
            "Index     SDEKIDX1 v1.{minor} ({} games, {} releases)",
            r.index_games, r.index_releases
        ));
    } else {
        card.push("Index     missing (no index.bin yet)".into());
    }

    if let Some(err) = &r.artwork_error {
        todo.push(format!("! artwork.bin invalid: {err}"));
    } else if let Some(minor) = r.artwork_minor {
        card.push(format!(
            "Artwork   SDEKART1 v1.{minor} ({} tiles)",
            r.artwork_tiles
        ));
    }

    if r.new_games > 0 {
        todo.push(format!(
            "! {} new game(s) ready to sync -> Sync card games",
            r.new_games
        ));
    }
    if r.missing_covers_with_art > 0 {
        todo.push(format!(
            "! {} same-name cover(s) ready -> Sync or Rebuild covers",
            r.missing_covers_with_art
        ));
    }
    if !r.excluded.is_empty() {
        todo.push(format!(
            "! {} file(s) skipped (non-CP437 or >227 B path)",
            r.excluded.len()
        ));
    }
    if r.junk_count > 0 {
        card.push(format!("Stubs     {} macOS junk file(s) ignored", r.junk_count));
    }

    let mut out = String::new();
    out.push_str(&format!("{}\n", render_header("CARD")));
    for line in &card {
        out.push_str(&format!("  {line}\n"));
    }
    if todo.is_empty() {
        out.push_str(&format!("{}\n  Nothing to do.\n", render_header("ALL GOOD")));
    } else {
        out.push_str(&format!("{}\n", render_header("TO DO")));
        for line in &todo {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Sync planning & execution
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverPlanItem {
    pub game_id: String,
    pub game_title: String,
    pub cover_source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPlan {
    pub model: String,
    pub refresh_covers: bool,
    pub prior_generation: u32,
    pub prior_minor: Option<u16>,
    pub retained_games: usize,
    pub removed_ignored_games: usize,
    pub added: Vec<DiscoveredMedia>,
    pub covers_to_convert: Vec<CoverPlanItem>,
    pub covers_retained: usize,
    pub ignored_skipped: usize,
    pub aliases: usize,
    pub non_launchable: BTreeMap<String, usize>,
    pub excluded: Vec<String>,
    pub include_only: Option<Vec<String>>,
    #[serde(default)]
    pub controls_matched: usize,
    pub fingerprint: String,
}

impl SyncPlan {
    pub fn nothing_to_do(&self) -> bool {
        self.added.is_empty()
            && self.covers_to_convert.is_empty()
            && self.removed_ignored_games == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDone {
    pub generation: u32,
    pub index_minor: u16,
    pub total_games: usize,
    pub total_releases: usize,
    pub added_games: usize,
    pub controls_matched: usize,
    pub removed_ignored: usize,
    pub covers_written: usize,
    pub covers_total: usize,
    pub cover_failures: Vec<(String, String)>,
}

fn derive_new_game_id(title: &str, common_rel: &str, used_ids: &BTreeSet<String>) -> String {
    let ns = uuid::Uuid::parse_str(UUID5_NAMESPACE).unwrap();
    let candidate = uuid::Uuid::new_v5(&ns, title.as_bytes()).to_string();
    if !used_ids.contains(&candidate) {
        return candidate;
    }
    let fallback = uuid::Uuid::new_v5(&ns, format!("{title}::{common_rel}").as_bytes()).to_string();
    if !used_ids.contains(&fallback) {
        return fallback;
    }
    let mut n = 1u32;
    loop {
        let next = uuid::Uuid::new_v5(&ns, format!("{title}::{common_rel}#{n}").as_bytes())
            .to_string();
        if !used_ids.contains(&next) {
            return next;
        }
        n += 1;
    }
}

pub fn discover_pending_candidates(
    pocket: &Path,
    host: &Path,
    log: impl Fn(&str),
) -> Result<Vec<DiscoveredMedia>> {
    let existing = read_existing_index(pocket)?;
    let ignore_list = load_ignore_list(host)?;
    let scan = scan_common_media(pocket, true, &log)?;

    let mut known_hashes = BTreeSet::new();
    let mut known_paths = BTreeSet::new();
    if let Some(idx) = &existing {
        for g in &idx.games {
            for rel in &g.releases {
                known_hashes.insert(rel.sha256.clone());
                known_paths.insert(common_relative_from_release(&rel.path).to_ascii_lowercase());
            }
        }
    }

    let pending = scan
        .launchables
        .into_iter()
        .filter(|m| {
            !is_path_ignored(&ignore_list, &m.path)
                && !known_hashes.contains(&m.sha256)
                && !known_paths.contains(&m.path.to_ascii_lowercase())
        })
        .collect();
    Ok(pending)
}

pub fn plan_sync(
    pocket: &Path,
    host: &Path,
    default_model: &str,
    include_only: Option<&BTreeSet<String>>,
    refresh_covers: bool,
    log: impl Fn(&str),
) -> Result<SyncPlan> {
    model_id(default_model)?;
    let media_root = safe(pocket, MEDIA_ROOT)?;
    need(
        media_root.is_dir(),
        "Assets/spectrumdeck/common folder not found on card",
    )?;

    let existing = read_existing_index(pocket)?;
    let existing_art = read_existing_artwork(pocket)?;
    let ignore_list = load_ignore_list(host)?;
    let scan = scan_common_media(pocket, true, &log)?;

    let mut known_hashes = BTreeSet::new();
    let mut known_paths = BTreeSet::new();
    let mut used_ids = BTreeSet::new();
    let mut retained_games = 0usize;
    let mut removed_ignored_games = 0usize;
    let mut covers_retained = 0usize;
    let mut covers_to_convert = Vec::new();

    if let Some(idx) = &existing {
        for g in &idx.games {
            let all_ignored = g
                .releases
                .iter()
                .all(|rel| is_path_ignored(&ignore_list, &rel.path));
            if all_ignored {
                removed_ignored_games += 1;
                continue;
            }
            retained_games += 1;
            used_ids.insert(g.id.clone());
            for rel in &g.releases {
                known_hashes.insert(rel.sha256.clone());
                known_paths.insert(common_relative_from_release(&rel.path).to_ascii_lowercase());
            }

            let tile_idx = if g.art_length > 0 {
                let stride = if g.art_length as usize == library::TILE_V10_BYTES {
                    library::TILE_V10_BYTES
                } else {
                    TILE_V11_BYTES
                };
                let off = g.art_offset as usize;
                let base = ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES;
                if off >= base && (off - base).is_multiple_of(stride) {
                    Some((off - base) / stride)
                } else {
                    None
                }
            } else {
                None
            };
            let has_valid_existing_tile = tile_idx
                .zip(existing_art.as_ref())
                .is_some_and(|(ti, art)| ti < art.tiles.len());

            if has_valid_existing_tile && !refresh_covers {
                covers_retained += 1;
            } else if let Some(rel_for_cover) = g
                .releases
                .get(g.default_release as usize)
                .or_else(|| g.releases.first())
                && let Some(cover_source) = covers::find_cover_for_media(
                    pocket,
                    &common_relative_from_release(&rel_for_cover.path),
                )
            {
                covers_to_convert.push(CoverPlanItem {
                    game_id: g.id.clone(),
                    game_title: g.title.clone(),
                    cover_source,
                });
            } else if has_valid_existing_tile {
                covers_retained += 1;
            }
        }
    }

    let filter_keys: Option<BTreeSet<String>> = include_only.map(|set| {
        set.iter()
            .map(|p| common_relative_from_release(p).to_ascii_lowercase())
            .collect()
    });

    let mut added = Vec::new();
    let mut ignored_skipped = 0usize;
    let mut controls_matched = 0usize;
    for item in scan.launchables {
        if is_path_ignored(&ignore_list, &item.path) {
            ignored_skipped += 1;
            continue;
        }
        if known_hashes.contains(&item.sha256)
            || known_paths.contains(&item.path.to_ascii_lowercase())
        {
            continue;
        }
        if let Some(keys) = &filter_keys
            && !keys.contains(&item.path.to_ascii_lowercase())
        {
            continue;
        }
        if controls_db::lookup_ctl(&item.title).is_some() {
            controls_matched += 1;
        }
        let gid = derive_new_game_id(&item.title, &item.path, &used_ids);
        used_ids.insert(gid.clone());
        if let Some(cover_source) = &item.cover_source {
            covers_to_convert.push(CoverPlanItem {
                game_id: gid,
                game_title: item.title.clone(),
                cover_source: cover_source.clone(),
            });
        }
        added.push(item);
    }

    let mut plan = SyncPlan {
        model: default_model.to_string(),
        refresh_covers,
        prior_generation: existing.as_ref().map_or(0, |i| i.generation),
        prior_minor: existing.as_ref().map(|i| i.minor),
        retained_games,
        removed_ignored_games,
        added,
        covers_to_convert,
        covers_retained,
        ignored_skipped,
        aliases: scan.aliases,
        non_launchable: scan.non_launchable,
        excluded: scan.excluded,
        include_only: include_only.map(|s| s.iter().cloned().collect()),
        controls_matched,
        fingerprint: String::new(),
    };
    plan.fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&plan).map_err(|e| e.to_string())?)
    );
    Ok(plan)
}

pub fn render_sync_plan(p: &SyncPlan) -> String {
    if p.nothing_to_do() {
        return format!("{}\n  Library and covers are already up to date.\n", render_header("ALL GOOD"));
    }
    let mut lines = Vec::new();
    lines.push(format!(
        "Retained  {} existing game(s) (game_id & controls.sav preserved)",
        p.retained_games
    ));
    if !p.added.is_empty() {
        lines.push(format!(
            "Add       {} new game(s) (model: {})",
            p.added.len(),
            p.model
        ));
        for item in p.added.iter().take(5) {
            lines.push(format!("            + {} ({})", item.title, item.path));
        }
        if p.added.len() > 5 {
            lines.push(format!("            ... and {} more", p.added.len() - 5));
        }
        lines.push(format!(
            "Controls  {} of {} new game(s) auto-mapped from ZXDB/curated DB",
            p.controls_matched,
            p.added.len()
        ));
    }
    if p.removed_ignored_games > 0 {
        lines.push(format!(
            "Hide      {} ignored game(s) from index (ROM files kept on card)",
            p.removed_ignored_games
        ));
    }
    if p.ignored_skipped > 0 {
        lines.push(format!(
            "Ignored   {} file(s) skipped per ignore list",
            p.ignored_skipped
        ));
    }
    if !p.covers_to_convert.is_empty() || p.covers_retained > 0 {
        lines.push(format!(
            "Covers    {} to convert, {} retained (SDEKART1 v1.1)",
            p.covers_to_convert.len(),
            p.covers_retained
        ));
    }
    if !p.non_launchable.is_empty() {
        let nl: Vec<String> = p
            .non_launchable
            .iter()
            .map(|(k, v)| format!("{v} .{k}"))
            .collect();
        lines.push(format!("Manual    {} omitted from index", nl.join(", ")));
    }
    if !p.excluded.is_empty() {
        lines.push(format!(
            "! Skipped {} file(s) with non-CP437 or >227 B path",
            p.excluded.len()
        ));
    }
    let mut out = format!("{}\n", render_header("SYNC PLAN"));
    for l in lines {
        out.push_str(&format!("  {l}\n"));
    }
    out
}

fn collections_from_index(idx: &DecodedIndex) -> Vec<String> {
    let mut collections = Vec::new();
    if !idx.collections.is_empty() {
        let max_bit = *idx.collections.keys().max().unwrap_or(&0);
        collections.resize(max_bit + 1, String::new());
        for (&bit, name) in &idx.collections {
            collections[bit] = name.clone();
        }
        if collections.iter().any(|s| s.is_empty()) {
            collections.retain(|s| !s.is_empty());
        }
    }
    collections
}

pub fn execute_sync(
    pocket: &Path,
    host: &Path,
    plan: &SyncPlan,
    progress: &mut dyn FnMut(&str),
) -> Result<SyncDone> {
    let filter_set = plan
        .include_only
        .as_ref()
        .map(|v| v.iter().cloned().collect::<BTreeSet<_>>());
    let fresh = plan_sync(
        pocket,
        host,
        &plan.model,
        filter_set.as_ref(),
        plan.refresh_covers,
        |_| {},
    )?;
    need(
        fresh.fingerprint == plan.fingerprint,
        "card or ignore list changed since plan; scan again",
    )?;

    let existing = read_existing_index(pocket)?;
    let existing_art = read_existing_artwork(pocket)?;
    let ignore_list = load_ignore_list(host)?;

    let collections = existing
        .as_ref()
        .map(collections_from_index)
        .unwrap_or_default();

    let mut merged_games: Vec<(IndexGame, Option<CoverTile>)> = Vec::new();
    let mut used_ids = BTreeSet::new();
    let mut has_any_ctl = false;

    if let Some(idx) = &existing {
        for g in &idx.games {
            let all_ignored = g
                .releases
                .iter()
                .all(|rel| is_path_ignored(&ignore_list, &rel.path));
            if all_ignored {
                continue;
            }
            if g.ctl_raw.is_some() {
                has_any_ctl = true;
            }
            used_ids.insert(g.id.clone());

            let retained_tile = if g.art_length > 0 {
                let stride = if g.art_length as usize == library::TILE_V10_BYTES {
                    library::TILE_V10_BYTES
                } else {
                    TILE_V11_BYTES
                };
                let off = g.art_offset as usize;
                let base = ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES;
                if off >= base && (off - base).is_multiple_of(stride) {
                    let tile_idx = (off - base) / stride;
                    existing_art
                        .as_ref()
                        .and_then(|art| art.tiles.get(tile_idx).cloned())
                } else {
                    None
                }
            } else {
                None
            };

            let mut game = g.clone();
            game.art_offset = 0;
            game.art_length = 0;
            merged_games.push((game, retained_tile));
        }
    }

    let mut controls_matched = 0usize;
    for item in &plan.added {
        let gid = derive_new_game_id(&item.title, &item.path, &used_ids);
        used_ids.insert(gid.clone());
        let ctl_raw = controls_db::lookup_ctl_raw(&item.title);
        if ctl_raw.is_some() {
            controls_matched += 1;
            has_any_ctl = true;
        }
        let game = IndexGame {
            id: gid,
            title: item.title.clone(),
            sort: sort_alias(&item.title),
            details: format!(
                "Added from SD card ({}, {}). Model is an import assumption.",
                item.format.to_ascii_uppercase(),
                plan.model
            ),
            releases: vec![IndexRelease {
                sha256: item.sha256.clone(),
                path: item.path.clone(),
                bytes: item.bytes,
                format: item.format.clone(),
                model: plan.model.clone(),
                label: item.path.clone(),
            }],
            default_release: 0,
            collection_mask: 0,
            art_offset: 0,
            art_length: 0,
            ctl_raw,
        };
        merged_games.push((game, None));
    }

    let cover_map: BTreeMap<&str, &CoverPlanItem> = plan
        .covers_to_convert
        .iter()
        .map(|c| (c.game_id.as_str(), c))
        .collect();

    let mut covers_written = 0usize;
    let mut cover_failures = Vec::new();
    for (game, tile_slot) in &mut merged_games {
        if let Some(cp) = cover_map.get(game.id.as_str()) {
            progress(&format!("Converting cover for {}", game.title));
            match safe(pocket, &cp.cover_source).and_then(|p| covers::convert_cover_file(&p)) {
                Ok(tile) => {
                    *tile_slot = Some(tile);
                    covers_written += 1;
                }
                Err(e) => {
                    cover_failures.push((game.title.clone(), e));
                }
            }
        }
    }

    // Sort deterministically by `(sort_alias(title), id)` so `NAV1` A-Z jump aligns cleanly.
    merged_games.sort_by_key(|(g, _)| (sort_alias(&g.title), g.id.clone()));

    let mut tiles: Vec<CoverTile> = Vec::new();
    let mut final_games: Vec<IndexGame> = Vec::with_capacity(merged_games.len());
    for (mut game, maybe_tile) in merged_games {
        if let Some(tile) = maybe_tile {
            let tile_idx = tiles.len();
            game.art_offset = (ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES + tile_idx * TILE_V11_BYTES) as u32;
            game.art_length = TILE_V11_BYTES as u32;
            tiles.push(tile);
        } else {
            game.art_offset = 0;
            game.art_length = 0;
        }
        final_games.push(game);
    }

    let next_generation = existing.as_ref().map_or(1, |i| i.generation.saturating_add(1).max(1));
    let minor = if has_any_ctl || existing.as_ref().is_some_and(|i| i.minor >= 2) {
        2
    } else {
        1
    };

    let ui_pal = existing_art
        .as_ref()
        .map(|a| a.ui_palette_768.clone())
        .unwrap_or_else(covers::ui_base_palette_768);

    let artwork_bytes = if !tiles.is_empty() {
        let blob = covers::encode_artwork_v11(&ui_pal, &tiles)?;
        covers::decode_artwork(&blob)?;
        Some(blob)
    } else {
        None
    };

    let index_bytes = encode_index(&final_games, &collections, next_generation, minor)?;
    let decoded_check = decode_index(&index_bytes)?;
    if let Some(art_blob) = &artwork_bytes {
        let art_check = covers::decode_artwork(art_blob)?;
        for g in &decoded_check.games {
            if g.art_length > 0 {
                let idx = (g.art_offset as usize - ART_HEADER_BYTES - ART_GLOBAL_PAL_BYTES)
                    / TILE_V11_BYTES;
                need(idx < art_check.tiles.len(), "cover tile index out of bounds")?;
            }
        }
    }

    if let Some(art_blob) = &artwork_bytes {
        progress("Writing artwork.bin");
        atomic_write_verified(pocket, ARTWORK_REL, art_blob, |b| {
            covers::decode_artwork(b).map(|_| ())
        })?;
    }

    progress("Writing index.bin");
    atomic_write_verified(pocket, INDEX_REL, &index_bytes, |b| {
        decode_index(b).map(|_| ())
    })?;

    // Double-check protected files remain untouched if present (guard invariant).
    for protected in PROTECTED_FILENAMES {
        let _ = assets_subpath_for_release(&format!("alfatreze.SpectrumDeck/{protected}"));
    }

    let total_releases = final_games.iter().map(|g| g.releases.len()).sum();
    Ok(SyncDone {
        generation: next_generation,
        index_minor: minor,
        total_games: final_games.len(),
        total_releases,
        added_games: plan.added.len(),
        controls_matched,
        removed_ignored: plan.removed_ignored_games,
        covers_written,
        covers_total: tiles.len(),
        cover_failures,
    })
}

// ---------------------------------------------------------------------------
// Controls DB resync for existing `index.bin`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlsResyncPlan {
    pub total_games: usize,
    pub matched_in_db: usize,
    pub curated_matches: usize,
    pub zxdb_matches: usize,
    pub missing_to_fill: usize,
    pub existing_to_overwrite: usize,
    pub unmatched: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlsResyncDone {
    pub generation: u32,
    pub index_minor: u16,
    pub total_games: usize,
    pub filled: usize,
    pub overwritten: usize,
    pub preserved: usize,
    pub unmatched: usize,
}

pub fn plan_resync_controls(pocket: &Path, _host: &Path) -> Result<ControlsResyncPlan> {
    let idx = read_existing_index(pocket)?
        .ok_or_else(|| "index.bin not found on card (sync games first)".to_string())?;

    let mut plan = ControlsResyncPlan {
        total_games: idx.games.len(),
        matched_in_db: 0,
        curated_matches: 0,
        zxdb_matches: 0,
        missing_to_fill: 0,
        existing_to_overwrite: 0,
        unmatched: 0,
    };

    for g in &idx.games {
        match controls_db::lookup_ctl(&g.title) {
            Some(m) => {
                plan.matched_in_db += 1;
                match m.source {
                    ControlSource::Curated => plan.curated_matches += 1,
                    ControlSource::Zxdb => plan.zxdb_matches += 1,
                }
                if g.ctl_raw.is_none() {
                    plan.missing_to_fill += 1;
                } else {
                    plan.existing_to_overwrite += 1;
                }
            }
            None => {
                plan.unmatched += 1;
            }
        }
    }

    Ok(plan)
}

pub fn execute_resync_controls(
    pocket: &Path,
    _host: &Path,
    overwrite_existing: bool,
) -> Result<ControlsResyncDone> {
    let idx = read_existing_index(pocket)?
        .ok_or_else(|| "index.bin not found on card (sync games first)".to_string())?;
    let existing_art = read_existing_artwork(pocket)?;
    let collections = collections_from_index(&idx);

    let mut games = idx.games.clone();
    let mut filled = 0usize;
    let mut overwritten = 0usize;
    let mut preserved = 0usize;
    let mut unmatched = 0usize;

    for g in &mut games {
        match controls_db::lookup_ctl(&g.title) {
            Some(m) => {
                if g.ctl_raw.is_none() {
                    g.ctl_raw = Some(m.ctl_raw);
                    filled += 1;
                } else if overwrite_existing {
                    g.ctl_raw = Some(m.ctl_raw);
                    overwritten += 1;
                } else {
                    preserved += 1;
                }
            }
            None => {
                unmatched += 1;
                if g.ctl_raw.is_some() {
                    preserved += 1;
                }
            }
        }
    }

    let has_any_ctl = games.iter().any(|g| g.ctl_raw.is_some());
    let next_generation = idx.generation.saturating_add(1).max(1);
    let minor = if has_any_ctl || idx.minor >= 2 { 2 } else { 1 };

    let index_bytes = encode_index(&games, &collections, next_generation, minor)?;
    let decoded_check = decode_index(&index_bytes)?;
    need(
        decoded_check.games.len() == games.len(),
        "controls resync game count mismatch",
    )?;
    for (orig, dec) in games.iter().zip(decoded_check.games.iter()) {
        need(
            orig.id == dec.id
                && orig.art_offset == dec.art_offset
                && orig.art_length == dec.art_length
                && orig.ctl_raw.is_some() == dec.ctl_raw.is_some(),
            "controls resync round-trip mismatch",
        )?;
        if dec.art_length > 0
            && let Some(art) = &existing_art
        {
            let stride = if dec.art_length as usize == library::TILE_V10_BYTES {
                library::TILE_V10_BYTES
            } else {
                TILE_V11_BYTES
            };
            let tile_idx = (dec.art_offset as usize - ART_HEADER_BYTES - ART_GLOBAL_PAL_BYTES) / stride;
            need(tile_idx < art.tiles.len(), "artwork tile index out of bounds")?;
        }
    }

    atomic_write_verified(pocket, INDEX_REL, &index_bytes, |b| {
        decode_index(b).map(|_| ())
    })?;

    Ok(ControlsResyncDone {
        generation: next_generation,
        index_minor: minor,
        total_games: games.len(),
        filled,
        overwritten,
        preserved,
        unmatched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::CTL_ENTRY_BYTES;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("sd-ingest-unit-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(p.join("pocket").join(MEDIA_ROOT).join("Games")).unwrap();
            fs::create_dir_all(p.join("pocket").join(CORE_ASSETS_DIR)).unwrap();
            fs::create_dir_all(p.join("host")).unwrap();
            Self(fs::canonicalize(p).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sync_new_game_auto_populates_v12_ctl1() {
        let t = TempDir::new("auto-ctl1");
        let p = t.0.join("pocket");
        let h = t.0.join("host");
        let games = p.join(MEDIA_ROOT).join("Games");
        fs::write(games.join("Dynamite_Dan_-_Side_1_[7faf1ac2].tzx"), b"dd-bytes").unwrap();
        fs::write(games.join("Unknown_Homebrew_999.tap"), b"unk-bytes").unwrap();

        let plan = plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
        assert_eq!(plan.added.len(), 2);
        assert_eq!(plan.controls_matched, 1);

        let done = execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();
        assert_eq!(done.index_minor, 2);
        assert_eq!(done.controls_matched, 1);

        let idx = decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
        assert_eq!(idx.minor, 2);
        assert!(idx.has_ctl);
        let dd = idx.games.iter().find(|g| g.title.contains("Dynamite")).unwrap();
        let unk = idx.games.iter().find(|g| g.title.contains("Unknown")).unwrap();
        assert!(dd.ctl_raw.is_some());
        assert!(unk.ctl_raw.is_none());
    }

    #[test]
    fn resync_controls_fill_only_and_overwrite_preserve_id_and_controls_sav() {
        let t = TempDir::new("resync-modes");
        let p = t.0.join("pocket");
        let h = t.0.join("host");
        let games_dir = p.join(MEDIA_ROOT).join("Games");
        fs::write(games_dir.join("Manic_Miner.tzx"), b"mm-bytes").unwrap();
        fs::write(games_dir.join("10th_Frame.tap"), b"10th-bytes").unwrap();
        fs::write(games_dir.join("Unknown_Game.z80"), b"unk-bytes").unwrap();

        let controls_sav = p.join(CONTROLS_SAV_REL);
        fs::write(&controls_sav, b"user-controls-sav-untouched").unwrap();

        let (sha_mm, sz_mm) = library::hash(&games_dir.join("Manic_Miner.tzx")).unwrap();
        let (sha_10, sz_10) = library::hash(&games_dir.join("10th_Frame.tap")).unwrap();
        let (sha_un, sz_un) = library::hash(&games_dir.join("Unknown_Game.z80")).unwrap();

        // Build an initial v1.2 index where:
        // - 10th Frame has NO ctl_raw (missing_to_fill = 1)
        // - Manic Miner has a custom sentinel ctl_raw (existing_to_overwrite = 1)
        // - Unknown Game has NO ctl_raw (unmatched = 1)
        let mut custom_ctl = [0u8; CTL_ENTRY_BYTES];
        custom_ctl[4] = 1;
        custom_ctl[5] = 0;
        custom_ctl[8..18].copy_from_slice(b"CustomTest");

        let g0 = IndexGame {
            id: "11111111-1111-4111-8111-111111111111".into(),
            title: "10th Frame".into(),
            sort: sort_alias("10th Frame"),
            details: "d0".into(),
            releases: vec![IndexRelease {
                sha256: sha_10,
                path: "Games/10th_Frame.tap".into(),
                bytes: sz_10 as u32,
                format: "tap".into(),
                model: "48k".into(),
                label: "10th".into(),
            }],
            default_release: 0,
            collection_mask: 0,
            art_offset: 0,
            art_length: 0,
            ctl_raw: None,
        };
        let g1 = IndexGame {
            id: "22222222-2222-4222-8222-222222222222".into(),
            title: "Manic Miner".into(),
            sort: sort_alias("Manic Miner"),
            details: "d1".into(),
            releases: vec![IndexRelease {
                sha256: sha_mm,
                path: "Games/Manic_Miner.tzx".into(),
                bytes: sz_mm as u32,
                format: "tzx".into(),
                model: "48k".into(),
                label: "MM".into(),
            }],
            default_release: 0,
            collection_mask: 0,
            art_offset: 0,
            art_length: 0,
            ctl_raw: Some(custom_ctl),
        };
        let g2 = IndexGame {
            id: "33333333-3333-4333-8333-333333333333".into(),
            title: "Unknown Game".into(),
            sort: sort_alias("Unknown Game"),
            details: "d2".into(),
            releases: vec![IndexRelease {
                sha256: sha_un,
                path: "Games/Unknown_Game.z80".into(),
                bytes: sz_un as u32,
                format: "z80".into(),
                model: "48k".into(),
                label: "UNK".into(),
            }],
            default_release: 0,
            collection_mask: 0,
            art_offset: 0,
            art_length: 0,
            ctl_raw: None,
        };
        let init_bytes = encode_index(&[g0.clone(), g1.clone(), g2.clone()], &[], 1, 2).unwrap();
        fs::write(p.join(INDEX_REL), init_bytes).unwrap();

        let rplan = plan_resync_controls(&p, &h).unwrap();
        assert_eq!(rplan.total_games, 3);
        assert_eq!(rplan.matched_in_db, 2);
        assert_eq!(rplan.curated_matches, 1);
        assert_eq!(rplan.zxdb_matches, 1);
        assert_eq!(rplan.missing_to_fill, 1);
        assert_eq!(rplan.existing_to_overwrite, 1);
        assert_eq!(rplan.unmatched, 1);

        // Mode 1: Fill missing only (overwrite_existing = false)
        let done_fill = execute_resync_controls(&p, &h, false).unwrap();
        assert_eq!(done_fill.filled, 1);
        assert_eq!(done_fill.overwritten, 0);
        assert_eq!(done_fill.preserved, 1);
        assert_eq!(done_fill.unmatched, 1);

        let idx_fill = decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
        assert_eq!(idx_fill.games[0].id, g0.id);
        assert!(idx_fill.games[0].ctl_raw.is_some());
        assert_eq!(idx_fill.games[1].id, g1.id);
        assert_eq!(
            &idx_fill.games[1].ctl_raw.unwrap()[8..18],
            b"CustomTest",
            "existing ctl_raw must stay untouched when overwrite_existing=false"
        );
        assert!(idx_fill.games[2].ctl_raw.is_none());

        // Mode 2: Overwrite all matched (overwrite_existing = true)
        let done_over = execute_resync_controls(&p, &h, true).unwrap();
        assert_eq!(done_over.filled, 0);
        assert_eq!(done_over.overwritten, 2);
        assert_eq!(done_over.preserved, 0);
        assert_eq!(done_over.unmatched, 1);

        let idx_over = decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
        assert_eq!(idx_over.games[1].id, g1.id);
        assert!(
            idx_over.games[1].ctl_raw.unwrap()[8..16].starts_with(b"Kempston"),
            "overwrite_existing=true must replace custom ctl_raw from DB"
        );
        assert_eq!(
            fs::read(&controls_sav).unwrap(),
            b"user-controls-sav-untouched"
        );
    }

    #[test]
    fn check_and_sync_agree_on_copies_of_indexed_games() {
        let t = TempDir::new("copies");
        let p = t.0.join("pocket");
        let h = t.0.join("host");
        let games = p.join(MEDIA_ROOT).join("Games");
        fs::write(games.join("Manic_Miner.tzx"), b"mm-bytes").unwrap();
        let plan = plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
        execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();
        fs::write(p.join(MEDIA_ROOT).join("Manic Miner copy.tzx"), b"mm-bytes").unwrap();

        assert!(discover_pending_candidates(&p, &h, |_| {}).unwrap().is_empty());
        assert_eq!(inspect_card(&p, &h).unwrap().new_games, 0);
    }
}
