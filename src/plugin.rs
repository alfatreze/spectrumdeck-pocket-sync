//! PocketSync / PocketSyncNEO WASI plugin entrypoint (`wasm32-wasip1`, Extism).
//! Matches Tau Alpha's plugin message protocol (`Choice`, `Text`, `Exit`, `print_msg`, `open_url`).

use crate::{
    ingest::{self, IgnoreEntry, SyncPlan},
    library,
};
use extism_pdk::*;
use serde::Serialize;
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Serialize, ToBytes)]
#[encoding(Json)]
pub enum PluginMessage {
    Choice {
        name: String,
        query: String,
        choices: Vec<String>,
    },
    Text {
        name: String,
        query: String,
    },
    Exit,
}

#[host_fn]
unsafe extern "ExtismHost" {
    fn print_msg(message: &str) -> ();
    fn open_url(url: &str) -> ();
}

fn say(message: &str) {
    unsafe {
        let _ = print_msg(&format!("{message}\n"));
    }
}

fn log_inline(message: &str) {
    unsafe {
        let _ = print_msg(message);
    }
}

fn open(url: &str) {
    unsafe {
        let _ = open_url(url);
    }
}

const CARD: &str = "pocket";
const HOST: &str = "host";
const RELEASES_URL: &str = "https://github.com/alfatreze/SpectrumDeck/releases/latest";

const CHECK: &str = "Check the card (read only)";
const SYNC: &str = "Sync card games (shows plan first)";
const IGNORE_MENU: &str = "Manage ignored titles";
const COVERS: &str = "Rebuild covers from card images";
const RESYNC_CONTROLS: &str = "Resync game controls (from ZXDB library)";
const ADVANCED: &str = "Advanced & help";

fn clear_vars() -> FnResult<()> {
    for k in [
        "sync-model",
        "sync-plan",
        "sync-ignores",
        "ignore-candidates",
        "unignore-list",
        "pending-bundle",
    ] {
        var::remove(k)?;
    }
    Ok(())
}

fn menu(query: &str) -> PluginMessage {
    PluginMessage::Choice {
        name: "menu".into(),
        query: query.into(),
        choices: vec![
            CHECK.into(),
            SYNC.into(),
            IGNORE_MENU.into(),
            COVERS.into(),
            RESYNC_CONTROLS.into(),
            ADVANCED.into(),
        ],
    }
}

#[plugin_fn]
pub fn start() -> FnResult<PluginMessage> {
    clear_vars()?;
    say(&format!(
        "SpectrumDeck Library {}. Scans Assets/spectrumdeck/common and never modifies ROMs, boot.rom, or controls.sav.",
        env!("CARGO_PKG_VERSION")
    ));
    Ok(menu("What do you want to do?"))
}

fn run_check() -> PluginMessage {
    say("Reading the card...");
    match ingest::inspect_card(Path::new(CARD), Path::new(HOST)) {
        Ok(r) => say(&ingest::render_card_report(&r)),
        Err(e) => say(&format!("Check failed: {e}")),
    }
    menu("Anything else?")
}

fn start_sync_flow() -> FnResult<PluginMessage> {
    clear_vars()?;
    say("Scanning Assets/spectrumdeck/common...");
    let pending = match ingest::discover_pending_candidates(Path::new(CARD), Path::new(HOST), |_| {})
    {
        Ok(list) => list,
        Err(e) => {
            say(&format!("Scan failed: {e}"));
            return Ok(menu("Anything else?"));
        }
    };

    if pending.is_empty() {
        return show_sync_plan("48k", false);
    }

    say(&format!(
        "Found {} new launchable file(s) (.tap/.tzx/.z80/.sna).",
        pending.len()
    ));
    Ok(PluginMessage::Choice {
        name: "sync-model".into(),
        query: "1 / Choose the Spectrum model for newly added games (existing games keep their own metadata & controls.sav).".into(),
        choices: vec![
            "48k".into(),
            "128k".into(),
            "pentagon".into(),
            "Cancel".into(),
        ],
    })
}

fn show_sync_plan(model: &str, refresh_covers: bool) -> FnResult<PluginMessage> {
    say("Building sync plan...");
    let plan = match ingest::plan_sync(
        Path::new(CARD),
        Path::new(HOST),
        model,
        None,
        refresh_covers,
        |_| {},
    ) {
        Ok(p) => p,
        Err(e) => {
            say(&format!("Plan failed: {e}"));
            return Ok(menu("Anything else?"));
        }
    };

    say(&ingest::render_sync_plan(&plan));
    if plan.nothing_to_do() {
        return Ok(menu("Anything else?"));
    }

    var::set("sync-plan", serde_json::to_string(&plan)?)?;
    var::set("sync-model", model)?;

    let mut choices = vec!["Sync & write now".to_string()];
    if !plan.added.is_empty() {
        choices.push("Ignore a new game before syncing".to_string());
    }
    choices.push("Cancel".to_string());

    Ok(PluginMessage::Choice {
        name: "sync-confirm".into(),
        query: if plan.added.is_empty() {
            "2 / Write updated index.bin / artwork.bin now?".into()
        } else {
            format!(
                "2 / Sync {} new game(s) and {} cover(s)?",
                plan.added.len(),
                plan.covers_to_convert.len()
            )
        },
        choices,
    })
}

fn pick_ignore_from_pending() -> FnResult<PluginMessage> {
    let Some(raw) = var::get::<String>("sync-plan")? else {
        return Ok(menu("What do you want to do?"));
    };
    let plan: SyncPlan = serde_json::from_str(&raw)?;
    if plan.added.is_empty() {
        return show_sync_plan(&plan.model, plan.refresh_covers);
    }

    let mut choices: Vec<String> = plan
        .added
        .iter()
        .take(25)
        .map(|m| m.path.clone())
        .collect();
    if plan.added.len() > 25 {
        say(&format!(
            "Showing first 25 of {} new paths. Use 'Manage ignored titles' to enter any path manually.",
            plan.added.len()
        ));
    }
    choices.push("Back to plan".into());
    var::set("sync-ignores", serde_json::to_string(&plan.added)?)?;

    Ok(PluginMessage::Choice {
        name: "sync-ignore-pick".into(),
        query: "Choose a discovered game to ignore (ROM stays untouched on the SD card):".into(),
        choices,
    })
}

fn run_sync_confirm(choice: &str) -> FnResult<PluginMessage> {
    if choice == "Cancel" {
        clear_vars()?;
        say("Nothing written.");
        return Ok(menu("Anything else?"));
    }
    if choice == "Ignore a new game before syncing" {
        return pick_ignore_from_pending();
    }
    if choice != "Sync & write now" {
        clear_vars()?;
        return Ok(menu("What do you want to do?"));
    }

    let Some(raw) = var::get::<String>("sync-plan")? else {
        say("No sync plan pending.");
        return Ok(menu("Anything else?"));
    };
    var::remove("sync-plan")?;
    let plan: SyncPlan = serde_json::from_str(&raw)?;

    say("Writing to SD card. Keep the card inserted...");
    match ingest::execute_sync(Path::new(CARD), Path::new(HOST), &plan, &mut |msg| {
        say(&format!("  {msg}"));
    }) {
        Ok(done) => {
            say(&ingest::render_header("DONE"));
            say(&format!(
                "  Index     SDEKIDX1 v1.{} gen {} ({} games, {} releases)",
                done.index_minor, done.generation, done.total_games, done.total_releases
            ));
            say(&format!(
                "  Synced    +{} added, {} hidden by ignore list",
                done.added_games, done.removed_ignored
            ));
            if done.added_games > 0 {
                say(&format!(
                    "  Controls  {} of {} new game(s) auto-mapped (controls.sav preserved)",
                    done.controls_matched, done.added_games
                ));
            }
            say(&format!(
                "  Artwork   {} cover(s) converted ({} total tiles in artwork.bin)",
                done.covers_written, done.covers_total
            ));
            for (title, err) in done.cover_failures.iter().take(5) {
                say(&format!("  ! Cover skipped for {title}: {err}"));
            }
            say("Eject the SD card safely before removing it.");
        }
        Err(e) => say(&format!("Sync failed: {e}")),
    }
    clear_vars()?;
    Ok(menu("Anything else?"))
}

fn manage_ignores_menu() -> FnResult<PluginMessage> {
    let list = ingest::load_ignore_list(Path::new(HOST)).unwrap_or_default();
    if list.entries.is_empty() {
        say("Ignore list is empty (0 ignored titles).");
    } else {
        say(&ingest::render_header("IGNORED TITLES"));
        for (i, e) in list.entries.iter().take(20).enumerate() {
            say(&format!("  {}. {} ({})", i + 1, e.title, e.path));
        }
        if list.entries.len() > 20 {
            say(&format!("  ... and {} more", list.entries.len() - 20));
        }
    }

    let mut choices = vec!["Ignore a card path".to_string()];
    if !list.entries.is_empty() {
        choices.push("Un-ignore a title".to_string());
        choices.push("Clear all ignored".to_string());
    }
    choices.push("Back".to_string());

    Ok(PluginMessage::Choice {
        name: "ignore-menu".into(),
        query: format!("Ignored titles ({} total). Ignored ROMs stay on your SD card.", list.entries.len()),
        choices,
    })
}

fn start_ignore_pick() -> FnResult<PluginMessage> {
    let mut paths = BTreeSet::new();
    if let Ok(pending) = ingest::discover_pending_candidates(Path::new(CARD), Path::new(HOST), |_| {})
    {
        for m in pending {
            paths.insert((m.path, m.title, Some(m.sha256)));
        }
    }
    if let Ok(idx_path) = library::safe(Path::new(CARD), library::INDEX_REL)
        && idx_path.is_file()
        && let Ok(bytes) = std::fs::read(idx_path)
        && let Ok(idx) = library::decode_index(&bytes)
    {
        for g in idx.games {
            for r in g.releases {
                let rel = library::common_relative_from_release(&r.path);
                paths.insert((rel, g.title.clone(), Some(r.sha256)));
            }
        }
    }

    let items: Vec<IgnoreEntry> = paths
        .into_iter()
        .map(|(path, title, sha256)| IgnoreEntry {
            path,
            title,
            sha256,
        })
        .collect();

    if items.is_empty() {
        return Ok(PluginMessage::Text {
            name: "ignore-manual".into(),
            query: "Enter a path relative to Assets/spectrumdeck/common (e.g. Games/Demo.tap):".into(),
        });
    }

    var::set("ignore-candidates", serde_json::to_string(&items)?)?;
    let mut choices: Vec<String> = items.iter().take(25).map(|e| e.path.clone()).collect();
    choices.push("Enter path manually".into());
    choices.push("Back".into());

    Ok(PluginMessage::Choice {
        name: "ignore-add-pick".into(),
        query: "Choose a ROM/tape path to ignore (file stays on SD card):".into(),
        choices,
    })
}

fn start_unignore_pick() -> FnResult<PluginMessage> {
    let list = ingest::load_ignore_list(Path::new(HOST)).unwrap_or_default();
    if list.entries.is_empty() {
        return manage_ignores_menu();
    }
    var::set("unignore-list", serde_json::to_string(&list.entries)?)?;
    let mut choices: Vec<String> = list
        .entries
        .iter()
        .take(25)
        .map(|e| e.path.clone())
        .collect();
    choices.push("Back".into());
    Ok(PluginMessage::Choice {
        name: "ignore-remove-pick".into(),
        query: "Choose a title to un-ignore (next sync will re-include it):".into(),
        choices,
    })
}

fn start_resync_controls_flow() -> FnResult<PluginMessage> {
    clear_vars()?;
    say("Scanning index.bin against built-in ZXDB & curated controls...");
    let plan = match ingest::plan_resync_controls(Path::new(CARD), Path::new(HOST)) {
        Ok(p) => p,
        Err(e) => {
            say(&format!("Cannot resync controls: {e}"));
            return Ok(menu("Anything else?"));
        }
    };

    say(&ingest::render_header("CONTROLS RESYNC"));
    say(&format!("  Total games      {}", plan.total_games));
    say(&format!(
        "  Matched in DB    {} ({} curated, {} ZXDB)",
        plan.matched_in_db, plan.curated_matches, plan.zxdb_matches
    ));
    say(&format!("  Missing controls {}", plan.missing_to_fill));
    say(&format!(
        "  Already mapped   {} (would be overwritten if overwrite chosen)",
        plan.existing_to_overwrite
    ));
    say(&format!("  Unmatched        {}", plan.unmatched));

    if plan.matched_in_db == 0 {
        say("No games in index.bin matched the built-in controls library.");
        return Ok(menu("Anything else?"));
    }

    Ok(PluginMessage::Choice {
        name: "resync-confirm".into(),
        query: "Choose how to update index.bin controls (controls.sav is never touched; press X Reset in Pocket Controls to revert per-game overrides):".into(),
        choices: vec![
            "Fill missing controls only (safe)".into(),
            "Overwrite ALL matched controls from DB (confirm)".into(),
            "Cancel".into(),
        ],
    })
}

fn run_resync_controls_confirm(choice: &str) -> FnResult<PluginMessage> {
    let overwrite = match choice {
        "Fill missing controls only (safe)" => false,
        "Overwrite ALL matched controls from DB (confirm)" => true,
        "Cancel" => {
            say("Nothing written.");
            return Ok(menu("Anything else?"));
        }
        _ => return Ok(menu("What do you want to do?")),
    };

    say("Updating index.bin controls...");
    match ingest::execute_resync_controls(Path::new(CARD), Path::new(HOST), overwrite) {
        Ok(done) => {
            say(&ingest::render_header("CONTROLS DONE"));
            say(&format!(
                "  Index     SDEKIDX1 v1.{} gen {} ({} games)",
                done.index_minor, done.generation, done.total_games
            ));
            say(&format!(
                "  Controls  {} filled, {} overwritten, {} preserved, {} unmatched",
                done.filled, done.overwritten, done.preserved, done.unmatched
            ));
            say("  Note      controls.sav untouched (press X Reset in Pocket Controls to revert).");
            say("Eject the SD card safely before removing it.");
        }
        Err(e) => say(&format!("Controls resync failed: {e}")),
    }
    Ok(menu("Anything else?"))
}

#[plugin_fn]
pub fn handle_response(Json(msg): Json<serde_json::Value>) -> FnResult<PluginMessage> {
    if msg.as_str() == Some("Kill") || msg.get("Kill").is_some() {
        clear_vars()?;
        say("Cancelled.");
        return Ok(PluginMessage::Exit);
    }

    let name = msg
        .pointer("/Answer/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let value = msg
        .pointer("/Answer/value")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    match (name, value) {
        ("menu", CHECK) => Ok(run_check()),
        ("menu", SYNC) => start_sync_flow(),
        ("menu", IGNORE_MENU) => manage_ignores_menu(),
        ("menu", COVERS) => show_sync_plan("48k", true),
        ("menu", RESYNC_CONTROLS) => start_resync_controls_flow(),
        ("menu", ADVANCED) => Ok(PluginMessage::Choice {
            name: "advanced".into(),
            query: "Advanced & help".into(),
            choices: vec![
                "Publish prepared legacy bundle".into(),
                "Open SpectrumDeck releases".into(),
                "Back".into(),
            ],
        }),
        ("advanced", "Publish prepared legacy bundle") => Ok(PluginMessage::Text {
            name: "bundle".into(),
            query: "Bundle folder name under host/bundles (letters, digits, - or _):".into(),
        }),
        ("advanced", "Open SpectrumDeck releases") => {
            open(RELEASES_URL);
            Ok(menu("Anything else?"))
        }
        ("advanced", "Back") => Ok(menu("What do you want to do?")),

        ("sync-model", "Cancel") => {
            clear_vars()?;
            Ok(menu("Anything else?"))
        }
        ("sync-model", model @ ("48k" | "128k" | "pentagon")) => show_sync_plan(model, false),
        ("sync-confirm", choice) => run_sync_confirm(choice),
        ("resync-confirm", choice) => run_resync_controls_confirm(choice),
        ("sync-ignore-pick", "Back to plan") => {
            let model = var::get::<String>("sync-model")?.unwrap_or_else(|| "48k".into());
            show_sync_plan(&model, false)
        }
        ("sync-ignore-pick", path) => {
            let candidates: Vec<ingest::DiscoveredMedia> = var::get::<String>("sync-ignores")?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let found = candidates.into_iter().find(|m| m.path == path);
            let title = found
                .as_ref()
                .map_or_else(|| ingest::clean_title_from_stem(path), |m| m.title.clone());
            let sha = found.map(|m| m.sha256);
            match ingest::add_ignores(
                Path::new(HOST),
                &[IgnoreEntry {
                    path: path.to_string(),
                    title,
                    sha256: sha,
                }],
            ) {
                Ok(_) => say(&format!("Ignored {path} (ROM untouched on card).")),
                Err(e) => say(&format!("Could not ignore {path}: {e}")),
            }
            let model = var::get::<String>("sync-model")?.unwrap_or_else(|| "48k".into());
            show_sync_plan(&model, false)
        }

        ("ignore-menu", "Ignore a card path") => start_ignore_pick(),
        ("ignore-menu", "Un-ignore a title") => start_unignore_pick(),
        ("ignore-menu", "Clear all ignored") => {
            match ingest::clear_ignores(Path::new(HOST)) {
                Ok(n) => say(&format!("Cleared {n} ignored title(s).")),
                Err(e) => say(&format!("Clear failed: {e}")),
            }
            manage_ignores_menu()
        }
        ("ignore-menu", "Back") => Ok(menu("What do you want to do?")),

        ("ignore-add-pick", "Back") => manage_ignores_menu(),
        ("ignore-add-pick", "Enter path manually") => Ok(PluginMessage::Text {
            name: "ignore-manual".into(),
            query: "Enter path relative to Assets/spectrumdeck/common (e.g. Games/Demo.tap):".into(),
        }),
        ("ignore-add-pick", path) => {
            let items: Vec<IgnoreEntry> = var::get::<String>("ignore-candidates")?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let entry = items
                .into_iter()
                .find(|e| e.path == path)
                .unwrap_or_else(|| IgnoreEntry {
                    path: path.to_string(),
                    title: ingest::clean_title_from_stem(path),
                    sha256: None,
                });
            match ingest::add_ignores(Path::new(HOST), &[entry]) {
                Ok(_) => say(&format!(
                    "Ignored {path}. Run 'Sync card games' if it is currently in index.bin."
                )),
                Err(e) => say(&format!("Could not ignore {path}: {e}")),
            }
            manage_ignores_menu()
        }
        ("ignore-manual", raw_path) => {
            let rel = library::common_relative_from_release(raw_path.trim());
            let stem = Path::new(&rel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&rel);
            match ingest::add_ignores(
                Path::new(HOST),
                &[IgnoreEntry {
                    path: rel.clone(),
                    title: ingest::clean_title_from_stem(stem),
                    sha256: None,
                }],
            ) {
                Ok(_) => say(&format!("Ignored {rel}.")),
                Err(e) => say(&format!("Invalid path: {e}")),
            }
            manage_ignores_menu()
        }
        ("ignore-remove-pick", "Back") => manage_ignores_menu(),
        ("ignore-remove-pick", path) => {
            match ingest::remove_ignores(Path::new(HOST), &[path.to_string()]) {
                Ok(n) => say(&format!("Removed {n} entry from ignore list.")),
                Err(e) => say(&format!("Failed: {e}")),
            }
            manage_ignores_menu()
        }

        ("bundle", bname) => match library::bundle(Path::new(HOST), bname) {
            Ok(b) => {
                var::set("pending-bundle", bname)?;
                Ok(PluginMessage::Choice {
                    name: "bundle-confirm".into(),
                    query: format!(
                        "Publish legacy bundle gen {}? {} added, {} retained.",
                        b.publication.sequence, b.summary.added, b.summary.retained
                    ),
                    choices: vec!["Cancel".into(), "Publish".into()],
                })
            }
            Err(e) => {
                say(&format!("Bundle rejected: {e}"));
                Ok(menu("Anything else?"))
            }
        },
        ("bundle-confirm", "Publish") => {
            if let Some(bname) = var::get::<String>("pending-bundle")? {
                var::remove("pending-bundle")?;
                match library::install(Path::new(HOST), Path::new(CARD), &bname, log_inline) {
                    Ok(r) => say(&format!("Generation {} ready.", r.sequence)),
                    Err(e) => say(&format!("Publication stopped: {e}")),
                }
            }
            Ok(menu("Anything else?"))
        }
        ("bundle-confirm", _) => {
            var::remove("pending-bundle")?;
            Ok(menu("Anything else?"))
        }

        _ => Ok(menu("What do you want to do?")),
    }
}
