// The control data lives at the repository root in SpectrumDeck and inside the
// crate in the standalone spectrumdeck-pocket-sync repository.
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let local = root.join("assets/controls");
    let dir = if local.is_dir() { local } else { root.join("../../assets/controls") };
    println!("cargo:rustc-env=CONTROLS_DIR={}", dir.display());
    println!("cargo:rerun-if-changed={}", dir.display());
}
