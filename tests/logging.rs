//! A test of its own program, because the log can be started only once.

use std::fs;
use std::path::Path;

use tysha::logging;

#[test]
fn log_goes_to_a_new_folder() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logging");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    // A file is in the way of the folder: an error, not a crash.
    let blocked = root.join("blocked");
    fs::write(&blocked, "").unwrap();
    assert!(logging::init(&blocked).is_err());

    let dir = root.join("Tysha").join("logs");
    let guard = logging::init(&dir).unwrap();
    tracing::info!("the first line");
    drop(guard);

    let files: Vec<_> = fs::read_dir(&dir).unwrap().map(Result::unwrap).collect();
    assert_eq!(files.len(), 1);
    let name = files[0].file_name().into_string().unwrap();
    assert!(
        name.starts_with("tysha.") && name.ends_with(".log"),
        "{name}"
    );
    let text = fs::read_to_string(files[0].path()).unwrap();
    assert!(text.contains("INFO"), "{text}");
    assert!(text.trim_end().ends_with("the first line"), "{text}");
    assert_eq!(text.lines().count(), 1);
}
