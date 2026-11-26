//! FH-21 (Freehold Ani): plug-ins stay off until a person turns them on, and an agent's install
//! waits, off. Counts what happens: modules loaded (each load runs the module's code) and plug-in
//! runs, off and then on. Its own process, so the process-wide switch can move.
//! Written by brandkit.

use anicraft_engine::freehold;
use anicraft_engine::plugins::FREEHOLD_LOADS;
use anicraft_engine::{Session, doc::sample};
use serde_json::json;
use std::sync::atomic::Ordering;

/// A command plug-in that draws one rectangle.
fn module() -> Vec<u8> {
    let manifest = r#"{"id":"org.test.box","name":"Box","version":"1.0","kind":"command"}"#;
    let req = r#"{"op":"command","id":"draw.rect","params":{"x":10,"y":10,"w":20,"h":20}}"#;
    let text = format!(
        r#"(module
  (import "anicraft" "call" (func $call (param i32 i32) (result i32)))
  (memory (export "memory") 2)
  (data (i32.const 1024) "{m}")
  (data (i32.const 8192) "{r}")
  (func (export "ac_abi_version") (result i32) i32.const 1)
  (func (export "ac_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 1024)))
  (func (export "ac_alloc") (param i32) (result i32) i32.const 70000)
  (func (export "ac_run") (param i32 i32) (result i32) (drop (call $call (i32.const 8192) (i32.const {rl}))) i32.const 0))"#,
        m = manifest.replace('"', "\\22"),
        r = req.replace('"', "\\22"),
        ml = manifest.len(),
        rl = req.len()
    );
    wat::parse_str(&text).expect("test WAT")
}

fn shapes(s: &Session) -> usize {
    s.doc.timeline(s.scene).layers.iter().flat_map(|l| l.keyframes.iter()).map(|k| k.elements.len()).sum()
}

#[test]
fn plug_ins_load_and_run_only_once_a_person_turns_them_on() {
    let dir = std::env::temp_dir().join(format!("freehold-ani-plugins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let folder = dir.join("plugins");
    std::fs::create_dir_all(&dir).unwrap();
    let wasm = dir.join("box.wasm");
    std::fs::write(&wasm, module()).unwrap();
    let loads = || FREEHOLD_LOADS.load(Ordering::SeqCst);

    // How both programs start.
    freehold::start_with_plugins_off();
    let mut s = Session::new(sample::demo());
    s.plugins.set_folder(Some(folder.clone()));
    let before = shapes(&s);

    // Off: install copies the file and loads nothing; reload and run are refused.
    let v = s.execute("plugin.install", &json!({"path": wasm.display().to_string()})).unwrap();
    assert_eq!(v["loaded"], false, "{v}");
    assert!(folder.join("box.wasm").is_file(), "the file waits in the plug-ins folder");
    assert_eq!(loads(), 0, "nothing loaded while off");
    assert_eq!(s.plugins.len(), 0);
    assert!(s.execute("plugin.reload", &json!({})).unwrap_err().to_string().contains("plug-ins are off"));
    assert!(s.execute("plugin.reload", &json!({"folder": folder.display().to_string()})).is_err());
    assert!(s.execute("plugin.run", &json!({"id": "org.test.box"})).is_err());
    assert_eq!((loads(), shapes(&s)), (0, before));

    // From an agent channel, even with plug-ins on: install copies into quarantine only (release
    // audit A6; freehold_plugin_quarantine.rs follows it to approval), reload is refused.
    freehold::set_plugins_on(true);
    freehold::set_agent_channel(true);
    let v = s.execute("plugin.install", &json!({"path": wasm.display().to_string(), "confirm": true})).unwrap();
    assert_eq!(v["loaded"], false, "{v}");
    assert_eq!(v["quarantined"], true, "{v}");
    assert!(freehold::quarantine_dir(&folder).join("box.wasm.quarantined").is_file());
    assert!(s.execute("plugin.reload", &json!({})).unwrap_err().to_string().contains("agent"));
    assert_eq!(loads(), 0, "an agent loads nothing");
    freehold::set_agent_channel(false);

    // A person turns them on: the waiting plug-in loads and runs.
    let v = s.execute("plugin.reload", &json!({})).unwrap();
    assert_eq!(v["loaded"].as_array().map(Vec::len), Some(1), "{v}");
    assert!(loads() >= 1);
    s.execute("plugin.run", &json!({"id": "org.test.box"})).unwrap();
    assert_eq!(shapes(&s), before + 1, "the same file runs once turned on");

    // Turned off again: a loaded plug-in no longer runs.
    freehold::set_plugins_on(false);
    assert!(s.execute("plugin.run", &json!({"id": "org.test.box"})).is_err());
    assert_eq!(shapes(&s), before + 1);
    let _ = std::fs::remove_dir_all(&dir);
}
