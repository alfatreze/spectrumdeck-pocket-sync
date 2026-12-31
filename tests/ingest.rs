use image::{ImageBuffer, Rgb};
use spectrumdeck_pocket_plugin::{
    covers,
    ingest::{
        self, IgnoreEntry,
    },
    library::{
        self, ARTWORK_REL, CORE_ASSETS_DIR, CTL_ENTRY_BYTES, INDEX_REL, IndexGame, IndexRelease,
        MEDIA_ROOT, PROTECTED_FILENAMES, TILE_V11_BYTES,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("sd-pocketsync-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("pocket").join(MEDIA_ROOT).join("Games")).unwrap();
        fs::create_dir_all(p.join("pocket").join(CORE_ASSETS_DIR)).unwrap();
        fs::create_dir_all(p.join("host")).unwrap();
        Self(fs::canonicalize(p).unwrap())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_png_bytes(w: u32, h: u32) -> Vec<u8> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([
            ((x * 7 + y * 3) % 256) as u8,
            ((x * 11 + y * 5) % 256) as u8,
            ((x * 13 + y * 17) % 256) as u8,
        ])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn make_bmp_bytes(w: u32, h: u32) -> Vec<u8> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([(x * 20 % 256) as u8, (y * 15 % 256) as u8, 180])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Bmp)
        .unwrap();
    out.into_inner()
}

#[test]
fn scan_filters_formats_paths_and_protects_core_files() {
    let t = Temp::new("scan-filters");
    let p = t.0.join("pocket");
    let h = t.0.join("host");

    let core_dir = p.join(CORE_ASSETS_DIR);
    for prot in PROTECTED_FILENAMES {
        fs::write(core_dir.join(prot), format!("protected-{prot}")).unwrap();
    }

    let games = p.join(MEDIA_ROOT).join("Games");
    fs::write(games.join("Manic_Miner.tzx"), b"tzx-data").unwrap();
    fs::write(games.join("Jet_Set_Willy.tap"), b"tap-data").unwrap();
    fs::write(games.join("Space_Crusade.z80"), b"z80-data").unwrap();
    fs::write(games.join("Diag_48k.sna"), b"sna-data").unwrap();
    // Non-launchable disk image: must be omitted from index.bin
    fs::write(games.join("DiskOnly.dsk"), b"dsk-data").unwrap();
    // macOS stub & empty file & non-CP437 path & >227 B path
    fs::write(games.join("._Manic_Miner.tzx"), b"appledouble").unwrap();
    fs::write(games.join("Empty.tap"), b"").unwrap();
    fs::write(games.join("日本語.tap"), b"non-cp437").unwrap();
    let long_name = format!("{}.tap", "a".repeat(220));
    fs::write(games.join(&long_name), b"too-long").unwrap();

    // Deprecated staging directory must be ignored
    fs::create_dir_all(p.join(library::TARGET)).unwrap();
    fs::write(p.join(library::TARGET).join("Legacy.tap"), b"legacy").unwrap();

    let report = ingest::inspect_card(&p, &h).unwrap();
    assert_eq!(report.new_games, 4);
    assert_eq!(report.non_launchable_counts.get("dsk"), Some(&1));
    assert_eq!(report.excluded.len(), 3); // Empty, non-CP437, >227 B

    let plan = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    assert_eq!(plan.added.len(), 4);
    let done = ingest::execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();
    assert_eq!(done.index_minor, 2);
    assert_eq!(done.total_games, 4);

    let idx = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(idx.games.len(), 4);
    assert!(idx.az_jump.is_some());
    for g in &idx.games {
        assert!(!g.releases[0].path.starts_with("common/"));
        assert!(g.releases[0].path.len() <= 227);
        assert_ne!(g.releases[0].format, "dsk");
    }

    // Protected files must remain completely untouched
    for prot in PROTECTED_FILENAMES {
        assert_eq!(
            fs::read_to_string(core_dir.join(prot)).unwrap(),
            format!("protected-{prot}")
        );
    }
}

#[test]
fn ignore_persistence_hides_without_deleting_rom_and_unignore_restores() {
    let t = Temp::new("ignore");
    let p = t.0.join("pocket");
    let h = t.0.join("host");

    let games = p.join(MEDIA_ROOT).join("Games");
    fs::write(games.join("Alpha.tap"), b"alpha-bytes").unwrap();
    fs::write(games.join("Beta.tzx"), b"beta-bytes").unwrap();

    // Ignore Beta before first sync
    ingest::add_ignores(
        &h,
        &[IgnoreEntry {
            path: "Games/Beta.tzx".into(),
            title: "Beta".into(),
            sha256: None,
        }],
    )
    .unwrap();

    let plan1 = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    assert_eq!(plan1.added.len(), 1);
    assert_eq!(plan1.added[0].path, "Games/Alpha.tap");
    assert_eq!(plan1.ignored_skipped, 1);
    ingest::execute_sync(&p, &h, &plan1, &mut |_| {}).unwrap();
    assert!(games.join("Beta.tzx").is_file()); // ROM stays on card!

    let idx1 = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(idx1.games.len(), 1);
    let alpha_id = idx1.games[0].id.clone();

    // Now also ignore already-indexed Alpha -> re-sync removes it from index.bin, ROM stays on card
    ingest::add_ignores(
        &h,
        &[IgnoreEntry {
            path: "Games/Alpha.tap".into(),
            title: "Alpha".into(),
            sha256: None,
        }],
    )
    .unwrap();
    let plan2 = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    assert_eq!(plan2.removed_ignored_games, 1);
    ingest::execute_sync(&p, &h, &plan2, &mut |_| {}).unwrap();
    assert!(games.join("Alpha.tap").is_file());
    let idx2 = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(idx2.games.len(), 0);

    // Un-ignore both and re-sync -> both come back with deterministic UUIDv5
    ingest::remove_ignores(&h, &["Games/Alpha.tap".into(), "Games/Beta.tzx".into()]).unwrap();
    let plan3 = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    assert_eq!(plan3.added.len(), 2);
    ingest::execute_sync(&p, &h, &plan3, &mut |_| {}).unwrap();
    let idx3 = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(idx3.games.len(), 2);
    assert_eq!(idx3.games[0].id, alpha_id);
}

#[test]
fn same_name_covers_quantize_aspect_preserved_and_preserve_existing_ids_and_tiles() {
    let t = Temp::new("covers");
    let p = t.0.join("pocket");
    let h = t.0.join("host");

    let games = p.join(MEDIA_ROOT).join("Games");
    let covers_dir = games.join("covers");
    fs::create_dir_all(&covers_dir).unwrap();

    fs::write(games.join("Saboteur.tzx"), b"saboteur-rom").unwrap();
    // Wide aspect PNG alongside ROM (160x120 -> should fit inside 80x104 as 80x60)
    fs::write(games.join("Saboteur.png"), make_png_bytes(160, 120)).unwrap();

    fs::write(games.join("Exolon.tap"), b"exolon-rom").unwrap();
    // Tall aspect BMP inside Games/covers/ (144x208 -> 72x104)
    fs::write(covers_dir.join("Exolon.bmp"), make_bmp_bytes(144, 208)).unwrap();

    let plan = ingest::plan_sync(&p, &h, "128k", None, false, |_| {}).unwrap();
    assert_eq!(plan.added.len(), 2);
    assert_eq!(plan.covers_to_convert.len(), 2);

    let done = ingest::execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();
    assert_eq!(done.covers_written, 2);
    assert_eq!(done.covers_total, 2);
    assert!(done.cover_failures.is_empty());

    let idx1 = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    let art1 = covers::decode_artwork(&fs::read(p.join(ARTWORK_REL)).unwrap()).unwrap();
    assert_eq!(art1.minor, 1);
    assert_eq!(art1.tiles.len(), 2);
    // Alphabetical sort: Exolon (0), Saboteur (1)
    assert_eq!(idx1.games[0].title, "Exolon");
    assert_eq!(idx1.games[1].title, "Saboteur");
    assert_eq!((art1.tiles[0].width, art1.tiles[0].height), (72, 104));
    assert_eq!((art1.tiles[1].width, art1.tiles[1].height), (80, 60));
    for tile in &art1.tiles {
        assert!(tile.pixels.iter().all(|&px| px >= 32));
        assert_eq!(tile.pal672.len(), 672);
    }

    // Add a 3rd game and delete Saboteur.png to confirm existing artwork.bin tile is preserved!
    fs::remove_file(games.join("Saboteur.png")).unwrap();
    fs::write(games.join("Airwolf.sna"), b"airwolf-rom").unwrap();
    let plan2 = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    assert_eq!(plan2.retained_games, 2);
    assert_eq!(plan2.covers_retained, 2);
    assert_eq!(plan2.covers_to_convert.len(), 0);
    let done2 = ingest::execute_sync(&p, &h, &plan2, &mut |_| {}).unwrap();
    assert_eq!(done2.covers_total, 2);

    let idx2 = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    let art2 = covers::decode_artwork(&fs::read(p.join(ARTWORK_REL)).unwrap()).unwrap();
    assert_eq!(idx2.games.len(), 3);
    // Exolon and Saboteur keep exact original game_ids and tiles!
    assert_eq!(idx2.games[1].id, idx1.games[0].id);
    assert_eq!(idx2.games[2].id, idx1.games[1].id);
    assert_eq!(art2.tiles[0], art1.tiles[0]);
    assert_eq!(art2.tiles[1], art1.tiles[1]);
}

#[test]
fn preserves_existing_custom_game_id_collections_and_v12_ctl1_across_sync() {
    let t = Temp::new("preserve-v12");
    let p = t.0.join("pocket");
    let h = t.0.join("host");

    let games_dir = p.join(MEDIA_ROOT).join("Games");
    fs::write(games_dir.join("Custom.tzx"), b"custom-rom").unwrap();
    let (sha, size) = library::hash(&games_dir.join("Custom.tzx")).unwrap();

    let mut ctl = [0u8; CTL_ENTRY_BYTES];
    ctl[4] = 1; // 1 scheme
    ctl[5] = 0; // default scheme 0
    ctl[8..16].copy_from_slice(b"Kempston");

    let custom_id = "11111111-2222-4333-8444-555555555555".to_string();
    let pre_game = IndexGame {
        id: custom_id.clone(),
        title: "My Custom Title".into(),
        sort: library::sort_alias("My Custom Title"),
        details: "Hand-curated entry".into(),
        releases: vec![IndexRelease {
            sha256: sha,
            path: "Games/Custom.tzx".into(),
            bytes: size as u32,
            format: "tzx".into(),
            model: "128k".into(),
            label: "Tape A".into(),
        }],
        default_release: 0,
        collection_mask: 1,
        art_offset: 0,
        art_length: 0,
        ctl_raw: Some(ctl),
    };
    let pre_bytes = library::encode_index(&[pre_game], &["Favorites".into()], 1, 2).unwrap();
    fs::write(p.join(INDEX_REL), pre_bytes).unwrap();

    // Add a second game starting with 'A' so Custom shifts from gameIndex 0 -> 1
    fs::write(games_dir.join("Aaron.tap"), b"aaron-rom").unwrap();
    let plan = ingest::plan_sync(&p, &h, "48k", None, false, |_| {}).unwrap();
    let done = ingest::execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();
    assert_eq!(done.index_minor, 2);

    let decoded = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(decoded.minor, 2);
    assert!(decoded.has_ctl);
    assert_eq!(decoded.collections.get(&0).map(String::as_str), Some("Favorites"));
    assert_eq!(decoded.games[0].title, "Aaron");
    assert_eq!(decoded.games[1].id, custom_id);
    assert_eq!(decoded.games[1].title, "My Custom Title");
    assert_eq!(decoded.games[1].collection_mask, 1);
    assert!(decoded.games[1].ctl_raw.is_some());
    assert_eq!(
        u32::from_le_bytes(decoded.games[1].ctl_raw.unwrap()[0..4].try_into().unwrap()),
        1
    );
}

#[test]
fn select_subset_of_candidates_and_encode_legacy_compile() {
    let t = Temp::new("subset");
    let p = t.0.join("pocket");
    let h = t.0.join("host");
    let games = p.join(MEDIA_ROOT).join("Games");
    fs::write(games.join("One.tap"), b"one").unwrap();
    fs::write(games.join("Two.tap"), b"two").unwrap();

    let mut only = BTreeSet::new();
    only.insert("Games/One.tap".to_string());
    let plan = ingest::plan_sync(&p, &h, "48k", Some(&only), false, |_| {}).unwrap();
    assert_eq!(plan.added.len(), 1);
    ingest::execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();

    let idx = library::decode_index(&fs::read(p.join(INDEX_REL)).unwrap()).unwrap();
    assert_eq!(idx.games.len(), 1);
    assert_eq!(idx.games[0].title, "One");

    // Also test legacy `ingest::compile` for examples/compile.rs compatibility
    let mut sizes = BTreeMap::new();
    sizes.insert("Games/One.tap".to_string(), 3u64);
    let cat = ingest::Catalog {
        schema_version: 1,
        generation: 1,
        collections: vec!["Arcade".into()],
        games: vec![ingest::Game {
            id: idx.games[0].id.clone(),
            title: "One".into(),
            details: "Test".into(),
            releases: vec![ingest::Release {
                path: "Games/One.tap".into(),
                format: "tap".into(),
                model: "48k".into(),
                label: "One".into(),
                sha256: idx.games[0].releases[0].sha256.clone(),
            }],
            default_release: 0,
            collection_mask: 1,
        }],
    };
    let compiled = ingest::compile(&cat, &sizes).unwrap();
    assert_eq!(library::decode_index(&compiled).unwrap().minor, 1);
    let _ = TILE_V11_BYTES;
}

#[test]
fn cross_verify_rust_index_and_artwork_with_python_catalog_py() {
    let t = Temp::new("python-cross");
    let p = t.0.join("pocket");
    let h = t.0.join("host");
    let games = p.join(MEDIA_ROOT).join("Games");

    fs::write(games.join("Cybernoid.tzx"), b"cybernoid-tzx").unwrap();
    fs::write(games.join("Cybernoid.png"), make_png_bytes(160, 120)).unwrap();

    fs::write(games.join("Monty.tap"), b"monty-tap").unwrap();
    let mut jpg_out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::ImageBuffer::from_fn(144, 208, |x, y| {
        Rgb([(x * 5 % 256) as u8, (y * 3 % 256) as u8, 90])
    }))
    .write_to(&mut jpg_out, image::ImageFormat::Jpeg)
    .unwrap();
    fs::write(games.join("Monty.jpg"), jpg_out.into_inner()).unwrap();

    fs::write(games.join("Screen.sna"), b"screen-sna").unwrap();
    // Valid 6912-byte ZX Spectrum .scr file
    let mut scr = vec![0xAAu8; 6912];
    for attr in &mut scr[6144..6912] {
        *attr = 0x47;
    }
    fs::write(games.join("Screen.scr"), scr).unwrap();

    let plan = ingest::plan_sync(&p, &h, "128k", None, false, |_| {}).unwrap();
    assert_eq!(plan.added.len(), 3);
    assert_eq!(plan.covers_to_convert.len(), 3);
    ingest::execute_sync(&p, &h, &plan, &mut |_| {}).unwrap();

    // tools/ is inside the crate in the standalone repository, and at the root in SpectrumDeck.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let local = manifest.join("tools/catalog.py");
    let catalog_py = if local.is_file() { local } else { manifest.join("../../tools/catalog.py") };
    let out = std::process::Command::new("python3")
        .arg(catalog_py)
        .arg("inspect")
        .arg(p.join(INDEX_REL))
        .arg("--artwork")
        .arg(p.join(ARTWORK_REL))
        .output()
        .expect("run tools/catalog.py inspect");
    assert!(
        out.status.success(),
        "tools/catalog.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["version"], serde_json::json!([1, 2]));
    assert_eq!(parsed["games"].as_array().unwrap().len(), 3);
    assert_eq!(parsed["controls"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["artwork"]["version"], serde_json::json!([1, 1]));
    assert_eq!(parsed["artwork"]["tiles"], 3);
    assert_eq!(parsed["artwork"]["tileStride"], 9008);
    assert_eq!(parsed["artwork"]["tileMeta"][0]["width"], 80);
    assert_eq!(parsed["artwork"]["tileMeta"][0]["height"], 60);
    assert_eq!(parsed["artwork"]["tileMeta"][1]["width"], 72);
    assert_eq!(parsed["artwork"]["tileMeta"][1]["height"], 104);
    assert_eq!(parsed["artwork"]["tileMeta"][2]["width"], 80);
    assert_eq!(parsed["artwork"]["tileMeta"][2]["height"], 60);
}
