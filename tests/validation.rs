use spectrumdeck_pocket_plugin::library::{
    Record, is_cp437_str, is_protected_path, relative, validate_media_path, verify,
};
use std::{collections::BTreeMap, path::Path};

#[test]
fn paths_and_unicode_never_panic() {
    for value in ["../bad", "/root", "a//b", "a\\b", "c:foo", "a\0b"] {
        assert!(relative(value).is_err());
        assert!(validate_media_path(value).is_err());
    }
    assert!(relative("media/good.tap").is_ok());
    assert!(validate_media_path("Games/Café_1984.tap").is_ok());
    assert!(validate_media_path("Games/日本語.tap").is_err());
    assert!(!is_cp437_str("Games/🎮.tap"));

    let ok_227 = format!("Games/{}.tzx", "a".repeat(227 - "Games/".len() - 4));
    assert_eq!(ok_227.len(), 227);
    assert!(validate_media_path(&ok_227).is_ok());
    assert!(validate_media_path(&format!("{ok_227}x")).is_err());

    let ok_234 = format!(
        "common/Games/{}.tzx",
        "a".repeat(234 - "common/Games/".len() - 4)
    );
    assert_eq!(ok_234.len(), 234);
    assert!(validate_media_path(&ok_234).is_ok());
    assert!(validate_media_path(&format!("{ok_234}x")).is_err());

    for name in [
        "éééééééééééééééééééééx",
        "0123456789-00000000000000000000000000000000",
    ] {
        let r = Record {
            version: 1,
            sequence: 1,
            directory: format!("generations/{name}"),
            files: BTreeMap::new(),
        };
        assert!(verify(Path::new("missing"), &r).is_err());
    }
}

#[test]
fn protected_files_detected() {
    for p in [
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/boot.rom",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/controls.sav",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/tamzen-12-regular.bin",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/tamzen-12-bold.bin",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/tamzen-14-bold.bin",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/tamzen-20-bold.bin",
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/wordmark-sprite.bin",
        "Platforms/spectrumdeck.json",
    ] {
        assert!(is_protected_path(p), "expected protected: {p}");
    }
    assert!(!is_protected_path(
        "Assets/spectrumdeck/alfatreze.SpectrumDeck/index.bin"
    ));
}

#[test]
fn wire_record_rejects_extra_fields() {
    assert!(
        serde_json::from_str::<Record>(
            r#"{"version":1,"sequence":1,"directory":"generations/x","files":{},"unexpected":true}"#
        )
        .is_err()
    );
}
