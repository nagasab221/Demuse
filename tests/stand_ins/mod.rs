//! Programs that stand in for others in tests.

use std::path::{Path, PathBuf};

/// One of the Python scripts next to the tests, as something that can be run.
pub fn stand_in(name: &str) -> PathBuf {
    // The tests may have come here without the rest of the project.
    let here = std::env::current_exe().unwrap().with_file_name(name);
    let script = if here.is_file() { here } else { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name) };
    if cfg!(not(windows)) {
        return script;
    }
    // Windows only runs scripts of its own kind.
    let d = std::env::temp_dir().join(format!("demuse-stand-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join(name).with_extension("cmd");
    // Once: another test may be running it already.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    let text = format!("@python \"{}\" %*\r\n", script.display());
    if std::fs::read_to_string(&f).ok().as_ref() != Some(&text) {
        std::fs::write(&f, text).unwrap();
    }
    f
}
