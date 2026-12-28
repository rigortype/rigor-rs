use super::*;

/// rigor-rs#854: load a project `sig/` holding several named files.
fn load(tag: &str, files: &[(&str, &str)]) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_class_alias_cycle_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, src) in files {
        std::fs::write(dir.join(name), src).unwrap();
    }
    (CoreData::load_for_project(&[], std::slice::from_ref(&dir)), dir)
}

fn load_one(tag: &str, src: &str) -> (CoreData, std::path::PathBuf) {
    load(tag, &[("a.rbs", src)])
}

#[test]
fn placeholder_before_fix() {}
