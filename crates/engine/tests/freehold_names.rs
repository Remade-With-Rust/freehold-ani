//! Freehold: Ani's own file type carries Freehold's names (the `.free-ani` extension, the format name
//! `freehold-ani` inside) and the old app's files (`.anicraft`, format `anicraft`) still open. A file takes the
//! new name only when a person saves it; the old file is left as it was.

use anicraft_engine::Session;
use serde_json::{Value, json};

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("freehold-ani-names-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn saved(v: &Value) -> std::path::PathBuf {
    std::path::PathBuf::from(v["saved"].as_str().unwrap())
}

#[test]
fn an_old_document_dropped_on_the_window_opens() {
    use anicraft_engine::cmds_drop::{DropKind, kind_of};
    assert_eq!(kind_of(std::path::Path::new("Walk.free-ani")), DropKind::Document);
    assert_eq!(kind_of(std::path::Path::new("Old Walk.anicraft")), DropKind::Document, "the old app's extension still opens");
    assert_eq!(kind_of(std::path::Path::new("OLD.ANICRAFT")), DropKind::Document);
}

#[test]
fn a_saved_document_carries_the_freehold_format_name() {
    let d = dir("new");
    let mut s = Session::new(anicraft_engine::doc::sample::demo());
    let path = saved(&s.execute("file.save", &json!({"path": d.join("Walk.free-ani").to_str().unwrap()})).unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"freehold-ani\""), "the format name is Freehold's");
    assert!(!text.contains("\"anicraft\""), "the old format name is not written");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_old_document_opens_and_saving_it_again_writes_the_new_name_beside_it() {
    let d = dir("old");
    // A document as the old app wrote it: its extension and its format name.
    let mut s = Session::new(anicraft_engine::doc::sample::demo());
    let tmp = saved(&s.execute("file.save", &json!({"path": d.join("tmp.free-ani").to_str().unwrap()})).unwrap());
    let old_text = std::fs::read_to_string(&tmp).unwrap().replace("\"freehold-ani\"", "\"anicraft\"");
    let old = d.join("Old Walk.anicraft");
    std::fs::write(&old, &old_text).unwrap();

    let mut s = Session::default();
    s.execute("file.open", &json!({"path": old.to_str().unwrap()})).unwrap();
    assert!(s.frame_count() > 1, "the old document opened");

    // Save (no name given) writes the new name beside it and leaves the old file as it was.
    let path = saved(&s.execute("file.save", &json!({})).unwrap());
    let new = d.join("Old Walk.free-ani");
    assert_eq!(path, new);
    assert!(new.is_file());
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_text, "the old file is untouched");
    assert!(std::fs::read_to_string(&new).unwrap().contains("\"freehold-ani\""));

    let mut t = Session::default();
    t.execute("file.open", &json!({"path": new.to_str().unwrap()})).unwrap();
    assert_eq!(t.frame_count(), s.frame_count());
    let _ = std::fs::remove_dir_all(&d);
}
