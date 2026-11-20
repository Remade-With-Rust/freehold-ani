//! Freehold (FH-21): plug-ins run code (WebAssembly in wasmi; loading one already runs its
//! `ac_abi_version` and `ac_manifest`), so Freehold Ani starts with them off until a person turns them
//! on. One switch for the process:
//!
//! * the desktop app sets it from the Plug-ins window's choice (`plug-ins-allowed.txt`, written only
//!   by that window) or from `ANICRAFT_PLUGINS`, set by whoever starts the program;
//! * the command line turns it on only when the person starting it names a folder (`--plugins`,
//!   or `ANICRAFT_PLUGINS`), as upstream loaded plug-ins only then.
//!
//! While it is off, nothing loads or runs: `plugin.run` and `plugin.reload` are refused, frame-script
//! plug-ins don't run in Test Movie, and `plugin.install` only checks the file and copies it into the
//! plug-ins folder, where it waits, off. Commands that come from an agent channel (MCP, the JSON-lines
//! `serve` loop) never load a plug-in either way: an agent may install one (that is how the MCP
//! connector installs plug-ins), and it goes into quarantine.
//!
//! Quarantine (release audit A6): an agent's install is copied to `<plug-ins folder>/quarantine/`
//! as `<name>.wasm.quarantined`, which no folder load picks up (it reads only `*.wasm` directly in
//! the folder), so it never loads, at this start or the next, whether plug-ins are on or off. The
//! person approves it in the Plug-ins window ([`approve`] moves it into the folder) or deletes it
//! ([`discard`]). Neither is a command, so no agent channel can reach them. A person's own install
//! (the Plug-ins window, or the command line run by hand) goes straight to the folder, as before.
//!
//! The library starts with the switch on, so upstream's own plug-in tests run unchanged; both
//! programs call [`start_with_plugins_off`] first thing.
//! Written by brandkit.

use crate::params::{opt_bool, str_req};
use crate::{EngineError, Result, Session};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static PLUGINS_ON: AtomicBool = AtomicBool::new(true);
static AGENT_CHANNEL: AtomicBool = AtomicBool::new(false);

/// Why a plug-in didn't load or run.
pub const OFF: &str = "plug-ins are off: they run code, so they stay off until a person turns them on (in the Plug-ins window, or with --plugins <folder> when starting the command line)";
/// Why an agent can't load plug-ins.
pub const NOT_FROM_AN_AGENT: &str = "plug-ins load only when a person starts the program or turns them on: an agent can install a plug-in, and it waits, off, until then";

/// Both programs call this first: no plug-in loads or runs until a person says so.
pub fn start_with_plugins_off() {
    PLUGINS_ON.store(false, Ordering::SeqCst);
}

/// A person's choice (the Plug-ins window, or a folder named when starting the command line).
pub fn set_plugins_on(on: bool) {
    PLUGINS_ON.store(on, Ordering::SeqCst);
}

pub fn plugins_on() -> bool {
    PLUGINS_ON.load(Ordering::SeqCst)
}

/// Set by the command line for its agent channels (MCP and `serve`).
pub fn set_agent_channel(on: bool) {
    AGENT_CHANNEL.store(on, Ordering::SeqCst);
}

pub fn agent_channel() -> bool {
    AGENT_CHANNEL.load(Ordering::SeqCst)
}

/// May plug-ins load now (`plugin.reload`, and `plugin.install` loading what it installs)?
pub fn loading_allowed() -> Result<()> {
    if !plugins_on() {
        return Err(EngineError::State(OFF.into()));
    }
    if agent_channel() {
        return Err(EngineError::State(NOT_FROM_AN_AGENT.into()));
    }
    Ok(())
}

/// `plugin.install` while plug-ins may not load: the file is checked without running it (size, the
/// WebAssembly signature) and copied into the plug-ins folder under its own file name. Nothing
/// loads; it does once a person turns plug-ins on.
pub fn install_without_loading(s: &mut Session, p: &Value) -> Result<Value> {
    let path = PathBuf::from(str_req(p, "path")?);
    let max = anicraft_plugins::Limits::default().max_module_bytes;
    let len = std::fs::metadata(&path).map_err(|e| EngineError::State(format!("{}: {e}", path.display())))?.len();
    if len > max as u64 {
        return Err(EngineError::State(format!("the module is {len} bytes (limit {max})")));
    }
    let bytes = std::fs::read(&path).map_err(|e| EngineError::State(format!("{}: {e}", path.display())))?;
    if !bytes.starts_with(b"\0asm") {
        return Err(EngineError::State("not a WebAssembly binary (it doesn't start with \\0asm)".into()));
    }
    let Some(folder) = s.plugins.folder().map(Path::to_path_buf) else {
        return Err(EngineError::State(format!("{OFF}; and there is no plug-ins folder to install it into")));
    };
    let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.trim().is_empty()).ok_or_else(|| EngineError::Param("the plug-in file has no name".into()))?;
    // An agent's install goes into quarantine, never into the folder plug-ins load from.
    let agent = agent_channel();
    let (dir, dest) = if agent { (quarantine_dir(&folder), quarantined_file(&folder, &name)) } else { (folder.clone(), folder.join(format!("{name}.wasm"))) };
    if dest.exists() && !opt_bool(p, "confirm")?.unwrap_or(false) {
        let what = if agent { "already waiting for approval" } else { "already installed" };
        return Err(EngineError::State(format!("{} is {what}: pass {{\"confirm\": true}} to replace it", dest.display())));
    }
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::State(format!("{}: {e}", dir.display())))?;
    let tmp = dir.join(format!(".{name}.wasm.part"));
    std::fs::write(&tmp, &bytes).map_err(|e| EngineError::State(format!("{}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, &dest).map_err(|e| EngineError::State(format!("{}: {e}", dest.display())))?;
    let why = if agent { AWAITS_APPROVAL } else { OFF };
    Ok(json!({"installed": Value::Null, "loaded": false, "quarantined": agent, "copied_to": dest.display().to_string(), "note": format!("installed, not loaded: {why}")}))
}

/// Why an agent's install doesn't load.
pub const AWAITS_APPROVAL: &str = "an agent installed it, so it waits in quarantine and never loads until a person approves it in the Plug-ins window";

/// Where an agent's installs wait: `<plug-ins folder>/quarantine`.
pub fn quarantine_dir(folder: &Path) -> PathBuf {
    folder.join("quarantine")
}

/// The quarantined copy of the plug-in `name` (no folder load reads this extension).
fn quarantined_file(folder: &Path, name: &str) -> PathBuf {
    quarantine_dir(folder).join(format!("{name}.wasm.quarantined"))
}

/// A plug-in an agent installed, waiting for a person's approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub name: String,
    pub bytes: u64,
}

/// The plug-ins waiting in quarantine, by name. Only the folder is listed: no module is read.
pub fn quarantined(folder: &Path) -> Vec<Waiting> {
    let Ok(rd) = std::fs::read_dir(quarantine_dir(folder)) else { return Vec::new() };
    let mut out: Vec<Waiting> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let name = file.strip_suffix(".wasm.quarantined")?.to_string();
            let meta = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            (!name.is_empty() && !name.starts_with('.')).then_some(Waiting { name, bytes: meta.len() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A name from [`quarantined`]: one plain file name.
fn waiting_name(folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    let plain = !name.is_empty() && !name.contains(['/', '\\', ':', '\0']) && name != "." && name != "..";
    let src = quarantined_file(folder, name);
    if !plain || !src.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("no plug-in named {name} is waiting for approval")));
    }
    Ok(src)
}

/// A person approved the waiting plug-in `name` in the Plug-ins window: it moves into the plug-ins
/// folder as `<name>.wasm` (replacing a file of that name), where it loads like any installed
/// plug-in once plug-ins are on. Called only by that window; no command reaches it.
pub fn approve(folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    let src = waiting_name(folder, name)?;
    let dest = folder.join(format!("{name}.wasm"));
    std::fs::rename(&src, &dest)?;
    Ok(dest)
}

/// A person deleted the waiting plug-in `name` in the Plug-ins window.
pub fn discard(folder: &Path, name: &str) -> std::io::Result<()> {
    std::fs::remove_file(waiting_name(folder, name)?)
}

/// Whether this build still reads the old app's `name` (the format name `anicraft`, the extension
/// `.anicraft`). Always true in a release build. In a debug build `FH_PROOF_OFF=<name>` turns that one
/// read off, so the tests that cover it can be shown to fail without it (the read-old proofs).
pub fn reads_old(name: &str) -> bool {
    if cfg!(debug_assertions) { std::env::var("FH_PROOF_OFF").map_or(true, |off| off != name) } else { true }
}

/// The plug-ins folder of the desktop app, for the command line's installs: an agent installing a
/// plug-in puts it where the app finds it, off until a person turns plug-ins on there.
pub fn app_plugins_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let config = if cfg!(target_os = "windows") {
        env("APPDATA").map(|p| p.join("Freehold Ani"))
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|p| p.join("Library").join("Application Support").join("Freehold Ani"))
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config"))).map(|p| p.join("freehold-ani"))
    };
    config.map(|d| d.join("plugins"))
}
