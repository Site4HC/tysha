use std::path::Path;

use tysha::audio::wav::read_mono_48k;

/// Loads a recording from `tests/fixtures`.
pub fn fixture(name: &str) -> Vec<f32> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    read_mono_48k(&dir.join(name)).unwrap()
}
