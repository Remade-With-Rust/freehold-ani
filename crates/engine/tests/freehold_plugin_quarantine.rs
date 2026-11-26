//! Release audit A6 (Freehold Ani): a plug-in an agent installs goes into quarantine and never loads,
//! at the next start either, even with plug-ins on, until the person approves it in the Plug-ins
//! window. Counts module loads (each load runs the module's code) through every step. Its own
//! process, so the process-wide switches can move. Written by brandkit.

use anicraft_engine::freehold;
use anicraft_engine::plugins::FREEHOLD_LOADS;
use anicraft_engine::{Session, doc::sample};
use serde_json::json;
use std::sync::atomic::Ordering;

/// A command plug-in that draws one rectangle.
fn module(id: &str) -> Vec<u8> {
    let manifest = format!(r#"{{"id":"{id}","name":"Box","version":"1.0","kind":"command"}}"#);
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

/// A start of the desktop app with plug-ins allowed: a new session on the plug-ins folder, loaded.
fn start(folder: &std::path::Path) -> Session {
    freehold::set_agent_channel(false);
    freehold::set_plugins_on(true);
    let mut s = Session::new(sample::demo());
    s.plugins.set_folder(Some(folder.to_path_buf()));
    s.execute("plugin.reload", &json!({})).expect("a person's start loads the folder");
    s
}

#[test]
fn an_agent_install_waits_in_quarantine_until_a_person_approves_it() {
    let dir = std::env::temp_dir().join(format!("freehold-ani-quarantine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let folder = dir.join("plugins");
    std::fs::create_dir_all(&dir).unwrap();
    let agent_wasm = dir.join("agent.wasm");
    std::fs::write(&agent_wasm, module("org.test.agent")).unwrap();
    let loads = || FREEHOLD_LOADS.load(Ordering::SeqCst);
    freehold::start_with_plugins_off();

    // The person allowed plug-ins earlier; an agent (MCP, serve) installs one.
    freehold::set_plugins_on(true);
    freehold::set_agent_channel(true);
    let mut s = Session::new(sample::demo());
    s.plugins.set_folder(Some(folder.clone()));
    let v = s.execute("plugin.install", &json!({"path": agent_wasm.display().to_string(), "confirm": true})).unwrap();
    assert_eq!((v["loaded"].clone(), v["quarantined"].clone()), (json!(false), json!(true)), "{v}");
    let waiting = freehold::quarantine_dir(&folder).join("agent.wasm.quarantined");
    assert!(waiting.is_file(), "the agent's copy waits in quarantine");
    assert!(!folder.join("agent.wasm").exists(), "nothing lands where plug-ins load from");
    assert_eq!(loads(), 0, "nothing loaded");
    assert!(s.execute("plugin.run", &json!({"id": "org.test.agent"})).is_err());

    // The next start, plug-ins on: the folder loads, the quarantined module doesn't.
    let s2 = start(&folder);
    assert_eq!((s2.plugins.len(), loads()), (0, 0), "a quarantined module never loads at the next start");
    // Not even a loader pointed straight at the quarantine folder takes it (`*.wasm` only).
    let mut s3 = Session::new(sample::demo());
    let r = s3.plugins.load_folder(&freehold::quarantine_dir(&folder)).unwrap();
    assert!(r.loaded.is_empty() && r.failed.is_empty(), "{r:?}");
    assert_eq!(loads(), 0, "a quarantined module is never instantiated");

    // The Plug-ins window lists it without reading the module.
    let module_len = std::fs::metadata(&waiting).unwrap().len();
    assert_eq!(freehold::quarantined(&folder), vec![freehold::Waiting { name: "agent".into(), bytes: module_len }]);
    assert_eq!(loads(), 0);

    // No command approves or discards: only the Plug-ins window calls those functions.
    for c in anicraft_engine::commands() {
        assert!(!c.id.contains("approve") && !c.id.contains("quarantine"), "{} reaches the quarantine", c.id);
    }

    // The person approves it in the Plug-ins window: it loads at the next start and runs.
    let moved = freehold::approve(&folder, "agent").unwrap();
    assert_eq!(moved, folder.join("agent.wasm"));
    assert!(freehold::quarantined(&folder).is_empty());
    let mut s4 = start(&folder);
    assert_eq!(s4.plugins.len(), 1);
    assert!(loads() >= 1, "approved, it loads");
    let before = shapes(&s4);
    s4.execute("plugin.run", &json!({"id": "org.test.agent"})).unwrap();
    assert_eq!(shapes(&s4), before + 1, "and runs");

    // Another agent install, deleted by the person: gone, never loaded.
    let other = dir.join("other.wasm");
    std::fs::write(&other, module("org.test.other")).unwrap();
    freehold::set_agent_channel(true);
    let at = loads();
    s4.execute("plugin.install", &json!({"path": other.display().to_string()})).unwrap();
    assert_eq!(freehold::quarantined(&folder).len(), 1);
    freehold::discard(&folder, "other").unwrap();
    assert!(freehold::quarantined(&folder).is_empty());
    assert!(freehold::approve(&folder, "other").is_err(), "nothing left to approve");
    assert!(freehold::approve(&folder, "../agent").is_err(), "only a waiting plug-in's plain name");
    assert_eq!(loads(), at, "the deleted one never loaded");

    // A person's own install (plug-ins off, not an agent) goes to the folder as before.
    freehold::set_agent_channel(false);
    freehold::set_plugins_on(false);
    let mine = dir.join("mine.wasm");
    std::fs::write(&mine, module("org.test.mine")).unwrap();
    let v = s4.execute("plugin.install", &json!({"path": mine.display().to_string()})).unwrap();
    assert_eq!(v["quarantined"], false, "{v}");
    assert!(folder.join("mine.wasm").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}
