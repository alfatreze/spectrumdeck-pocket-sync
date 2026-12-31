# SpectrumDeck Pocket Sync plugin

![SpectrumDeck plugin cover](assets/plugin-icon.png)

The plugin keeps the SpectrumDeck library on your Pocket SD card up to date. Copy games
(`.tap`, `.tzx`, `.z80`, `.sna`) to `Assets/spectrumdeck/common`, then run it. It shows a plan
and writes only after you confirm. ROMs, `boot.rom` and `controls.sav` are never modified.

## Install in Pocket Sync

Open Plugins → Add plugin via URL and enter:

```text
https://github.com/alfatreze/spectrumdeck-pocket-sync
```

Pocket Sync fetches `plugin.wasm` and `plugin.json` from the latest release. The plugin uses
no network hosts.

## What it does

- **Check the card** (read only): games, index, artwork and anything waiting to be synced.
- **Sync card games**: adds new games to `index.bin` and `artwork.bin`, after showing the plan.
- **Manage ignored titles**: leaves a file on the card but out of the library.
- **Rebuild covers**: converts images with the same name as a game.
- **Resync game controls**: fills controls from the built-in ZXDB and curated table.

## Build and test

```sh
rustup target add wasm32-wasip1
cargo build --release --target wasm32-wasip1 --locked
cargo test --locked
cargo build --example compile --locked
python3 tools/test_catalog_parity.py
python3 -m unittest discover -s tests -p 'test_*.py'
```

The WASM is `target/wasm32-wasip1/release/spectrumdeck_pocket_plugin.wasm`. Release it as `plugin.wasm` alongside the root `plugin.json`. CI builds, runs the native and Python tests and uploads those two assets as an artifact; release
publication is explicit.

Control data is from [ZXDB](https://github.com/zxdb/ZXDB) (ODbL 1.0); see [NOTICE](NOTICE.md).
