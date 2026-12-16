//! Freehand Shell — a native Rust window (tao + wry/WebKitGTK) around Freehand's own web workbench.
//!
//! Starts (or reuses) `freehand web --background --json`, loads the tokenized URL it prints in the
//! system WebKitGTK webview, keeps a persistent web profile, opens external links in the browser,
//! and adds a terminal shortcut + window-geometry persistence + a clean fallback page.
//!
//! Build:  source ~/.cargo/env && cargo build --release
//! Run:    freehand-shell [--smoke]
//! Keys:   Ctrl+Shift+`  open kitty in the active project folder
//!         Ctrl+R reload · F12 devtools · Ctrl+Shift+Q quit

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::io::Write;
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::keyboard::{Key, ModifiersState};
use tao::window::WindowBuilder;

#[cfg(target_os = "linux")]
use tao::platform::unix::{WindowBuilderExtUnix, WindowExtUnix};
#[cfg(target_os = "linux")]
use tao::window::UserAttentionType;
#[cfg(target_os = "linux")]
use gtk::prelude::*;
#[cfg(target_os = "linux")]
use wry::{WebContext, WebViewBuilderExtUnix};
use wry::WebViewBuilder;

const TITLE: &str = "Freehand";
const MIN_W: f64 = 900.0;
const MIN_H: f64 = 600.0;
const START_TIMEOUT: Duration = Duration::from_secs(40);

fn log(msg: impl AsRef<str>) {
    eprintln!("[freehand-shell] {}", msg.as_ref());
}

/// URL safe for logs: drop the `?token=...` query (daemon tokens must never reach logs/screen shares).
fn redacted(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn freehand_bin() -> PathBuf {
    for c in [home().join(".local/bin/freehand"), PathBuf::from("/usr/local/bin/freehand")] {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from("freehand")
}

/// The daemon's address from ~/.freehand/web.json, if it is alive (GET /api/ping answers 200).
fn live_daemon_url() -> Option<String> {
    let text = std::fs::read_to_string(home().join(".freehand/web.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let url = v.get("url")?.as_str()?.to_string();
    let token = v.get("token")?.as_str()?.to_string();
    let base = url.split("/?").next()?.to_string();
    let out = Command::new("curl")
        .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-H",
               &format!("Authorization: Bearer {token}"), "-m", "2", &format!("{base}/api/ping")])
        .output()
        .ok()?;
    if String::from_utf8_lossy(&out.stdout).trim() == "200" { Some(url) } else { None }
}

/// Start `freehand web --background --json` and read its one JSON line {"url": ...}.
fn start_daemon() -> Result<String, String> {
    let bin = freehand_bin();
    log(format!("starting daemon: {}", bin.display()));
    let mut child: Child = Command::new(&bin)
        .args(["web", "--background", "--json"])
        .env("PATH", format!("{}/.local/bin:{}", home().display(),
                             std::env::var("PATH").unwrap_or_default()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", bin.display()))?;
    let stdout = child.stdout.take().ok_or("no stdout from freehand web")?;
    let started = Instant::now();
    let mut url = String::new();
    for line in BufReader::new(stdout).lines() {
        let line = match line { Ok(l) => l, Err(_) => break };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) {
            if let Some(u) = v.get("url").and_then(|u| u.as_str()) {
                url = u.to_string();
                break;
            }
        }
        if started.elapsed() > START_TIMEOUT {
            break;
        }
    }
    let _ = child.wait();
    if url.is_empty() { Err("freehand web printed no url".into()) } else { Ok(url) }
}

fn ensure_daemon() -> Result<String, String> {
    if let Some(url) = live_daemon_url() {
        log(format!("reusing daemon {}", redacted(&url)));
        return Ok(url);
    }
    start_daemon()
}

/// Remember window geometry in ~/.config/freehand-shell/state.json (best effort).
fn state_path() -> PathBuf {
    home().join(".config/freehand-shell/state.json")
}

fn load_size() -> (f64, f64) {
    let st = load_state();
    (st.width.max(MIN_W), st.height.max(MIN_H))
}

#[derive(Clone)]
struct ShellState {
    width: f64,
    height: f64,
    folder: Option<String>,
    shortcuts: serde_json::Map<String, serde_json::Value>,
    audio: bool,
    update_checks: bool,
    last_update_check: u64,
    menu_visible: bool,
}

impl Default for ShellState {
    fn default() -> Self {
        ShellState {
            width: 1400.0, height: 900.0, folder: None,
            shortcuts: serde_json::Map::new(), audio: true,
            update_checks: false, last_update_check: 0, menu_visible: true,
        }
    }
}

fn load_state() -> ShellState {
    let mut st = ShellState::default();
    let text = match std::fs::read_to_string(state_path()) { Ok(t) => t, Err(_) => return st };
    let v: serde_json::Value = match serde_json::from_str(&text) { Ok(v) => v, Err(_) => return st };
    st.width = v.get("width").and_then(|x| x.as_f64()).unwrap_or(st.width).max(MIN_W);
    st.height = v.get("height").and_then(|x| x.as_f64()).unwrap_or(st.height).max(MIN_H);
    st.folder = v.get("folder").and_then(|x| x.as_str()).map(|s| s.to_string());
    if let Some(m) = v.get("shortcuts").and_then(|x| x.as_object()) { st.shortcuts = m.clone(); }
    st.audio = v.get("audio").and_then(|x| x.as_bool()).unwrap_or(true);
    st.update_checks = v.get("update_checks").and_then(|x| x.as_bool()).unwrap_or(false);
    st.last_update_check = v.get("last_update_check").and_then(|x| x.as_u64()).unwrap_or(0);
    st.menu_visible = v.get("menu_visible").and_then(|x| x.as_bool()).unwrap_or(true);
    st
}

fn save_state(st: &ShellState) {
    let path = state_path();
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let body = serde_json::json!({
        "width": st.width.round(), "height": st.height.round(),
        "folder": st.folder, "shortcuts": st.shortcuts,
        "audio": st.audio, "update_checks": st.update_checks,
        "last_update_check": st.last_update_check, "menu_visible": st.menu_visible,
    }).to_string() + "\n";
    let tmp = path.with_extension("json.tmp");
    let write = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(body.as_bytes())?;
        }
        #[cfg(not(unix))]
        { std::fs::write(&tmp, &body)?; }
        Ok(())
    })();
    if write.is_ok() { let _ = std::fs::rename(&tmp, &path); }
}

/// Shared shell settings (state.json), read-modify-write so keys never clobber each other.
struct Shared { state: Mutex<ShellState> }

impl Shared {
    fn load() -> Arc<Self> { Arc::new(Shared { state: Mutex::new(load_state()) }) }
    fn lock(&self) -> std::sync::MutexGuard<'_, ShellState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn save(&self) { let st = self.lock(); save_state(&st); }
    fn size(&self) -> (f64, f64) { let st = self.lock(); (st.width, st.height) }
    fn set_size(&self, w: f64, h: f64) {
        { let mut st = self.lock(); st.width = w; st.height = h; }
        self.save();
    }
    fn folder_or_home(&self) -> String {
        let st = self.lock();
        match &st.folder {
            Some(f) if std::path::Path::new(f).is_dir() => f.clone(),
            _ => home().display().to_string(),
        }
    }
    fn set_folder(&self, f: Option<String>) {
        let f = f.filter(|x| x.is_empty() || std::path::Path::new(x).is_dir());
        { let mut st = self.lock(); st.folder = f; }
        self.save();
    }
    fn shortcuts(&self) -> serde_json::Map<String, serde_json::Value> { self.lock().shortcuts.clone() }
    fn set_shortcuts(&self, m: &serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
        validate_shortcuts(m)?;
        { let mut st = self.lock(); st.shortcuts = m.clone(); }
        self.save();
        Ok(())
    }
    fn audio(&self) -> bool { self.lock().audio }
    fn set_audio(&self, on: bool) { { self.lock().audio = on; } self.save(); }
    fn update_checks(&self) -> bool { self.lock().update_checks }
    fn set_update_checks(&self, on: bool) { { self.lock().update_checks = on; } self.save(); }
    fn last_update_check(&self) -> u64 { self.lock().last_update_check }
    fn set_last_update_check(&self, ts: u64) { { self.lock().last_update_check = ts; } self.save(); }
    fn menu_visible(&self) -> bool { self.lock().menu_visible }
    fn set_menu_visible(&self, v: bool) { { self.lock().menu_visible = v; } self.save(); }
}

const DEFAULT_SHORTCUTS: [(&str, &str); 10] = [
    ("new", "Mod+N"), ("switcher", "Mod+K"), ("settings", "Mod+,"), ("sidebar", "Mod+B"),
    ("files", "Alt+1"), ("git", "Alt+2"), ("terminal", "Mod+J"), ("tasks", "Alt+4"),
    ("health", "Alt+5"), ("panel", "Mod+Alt+B"),
];

fn validate_shortcuts(m: &serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
    let allowed: Vec<&str> = DEFAULT_SHORTCUTS.iter().map(|(k, _)| *k).collect();
    let mut seen: Vec<String> = Vec::new();
    for (k, v) in m {
        if !allowed.contains(&k.as_str()) { return Err(format!("unknown shortcut id {k}")); }
        let chord = v.as_str().ok_or_else(|| "shortcut must be a string".to_string())?;
        if !chord.contains('+') { return Err("shortcut needs a modifier".into()); }
        let parts: Vec<&str> = chord.split('+').collect();
        let (mods, key) = parts.split_at(parts.len() - 1);
        let key = key[0];
        let key_ok = key.len() == 1
            || (key.starts_with('F') && key.len() > 1 && key[1..].chars().all(|c| c.is_ascii_digit()));
        if !key_ok { return Err(format!("bad shortcut key {key}")); }
        for mo in mods {
            if !matches!(*mo, "Mod" | "Ctrl" | "Control" | "Cmd" | "CmdOrCtrl" | "Meta" | "Alt" | "Shift") {
                return Err(format!("bad modifier {mo}"));
            }
        }
        let norm = chord.to_uppercase();
        if seen.contains(&norm) { return Err("duplicate shortcut binding".into()); }
        seen.push(norm);
        let ku = key.to_uppercase();
        let has_mod = mods.iter().any(|x| matches!(*x, "Mod" | "Ctrl" | "Control" | "Cmd" | "CmdOrCtrl" | "Meta"));
        if has_mod && matches!(ku.as_str(), "Q" | "W" | "R" | "L" | "T" | "C" | "V" | "X" | "Z" | "A") {
            return Err("that shortcut is reserved by the shell".into());
        }
    }
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

fn token_of(url: &str) -> String {
    url.split('?').nth(1).unwrap_or("").split('&')
        .find_map(|kv| kv.strip_prefix("token=")).unwrap_or("").to_string()
}

/// UI-state WAL (~/.config/freehand-shell/ui-recovery.json): drafts/preferences the page has
/// saved locally but the daemon has not yet confirmed (ack). Mirrors the official desktop
/// recovery semantics exactly (merge per dictionary key, ack removes JSON-equal parts).
const DICT_KEYS: [&str; 4] = ["freehand.drafts", "freehand.draftImages", "freehand.draftFiles", "freehand.seen"];
const WAL_CAP: usize = 96_000_000;

struct Wal {
    path: PathBuf,
    map: Mutex<serde_json::Map<String, serde_json::Value>>,
}

impl Wal {
    fn load() -> Arc<Self> {
        let path = home().join(".config/freehand-shell/ui-recovery.json");
        let mut map = serde_json::Map::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(&text) {
                map = m;
            }
        }
        Arc::new(Wal { path, map: Mutex::new(map) })
    }
    fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Object(self.map.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
    fn is_empty(&self) -> bool { self.map.lock().map(|m| m.is_empty()).unwrap_or(true) }
    fn persist(&self) -> Result<(), String> {
        let body = {
            let m = self.map.lock().map_err(|_| "wal lock poisoned".to_string())?;
            serde_json::to_string(&serde_json::Value::Object(m.clone())).map_err(|e| e.to_string())?
        };
        if body.len() > WAL_CAP { return Err("ui state backup too large".into()); }
        if let Some(dir) = self.path.parent() { let _ = std::fs::create_dir_all(dir); }
        let tmp = self.path.with_extension("json.tmp");
        let write = (|| -> std::io::Result<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
                f.write_all(body.as_bytes())?;
            }
            #[cfg(not(unix))]
            { std::fs::write(&tmp, &body)?; }
            Ok(())
        })();
        write.map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
    fn save(&self, changes: &serde_json::Value) -> Result<(), String> {
        { let mut m = self.map.lock().map_err(|_| "wal lock poisoned".to_string())?; wal_apply(&mut m, changes, false); }
        self.persist()
    }
    fn ack(&self, changes: &serde_json::Value) {
        if let Ok(mut m) = self.map.lock() { wal_apply(&mut m, changes, true); }
    }
}

fn wal_apply(map: &mut serde_json::Map<String, serde_json::Value>, changes: &serde_json::Value, ack: bool) {
    let Some(obj) = changes.as_object() else { return };
    for (k, v) in obj {
        if DICT_KEYS.contains(&k.as_str()) {
            if v.is_null() {
                if ack { map.remove(k); }
                continue;
            }
            let Some(vobj) = v.as_object() else {
                if !ack { map.insert(k.clone(), v.clone()); }
                continue;
            };
            let mut cur = map.get(k).and_then(|c| c.as_object()).cloned().unwrap_or_default();
            if ack {
                for (pk, pv) in vobj {
                    if cur.get(pk) == Some(pv) { cur.remove(pk); }
                }
            } else {
                for (pk, pv) in vobj {
                    if pv.is_null() { cur.remove(pk); } else { cur.insert(pk.clone(), pv.clone()); }
                }
            }
            if cur.is_empty() { map.remove(k); } else { map.insert(k.clone(), serde_json::Value::Object(cur)); }
        } else if ack {
            if map.get(k) == Some(v) { map.remove(k); }
        } else if v.is_null() {
            map.remove(k);
        } else {
            map.insert(k.clone(), v.clone());
        }
    }
}

/// One curl round-trip to the daemon; returns (http_code, body). Body goes over stdin.
fn curl_request(url: &str, token: &str, method: &str, body: Option<&str>) -> Option<(u16, String)> {
    let mut cmd = Command::new("curl");
    cmd.args(["-s", "-m", "10", "-X", method, "-w", "\n%{http_code}"]);
    if !token.is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
    }
    if body.is_some() {
        cmd.arg("-H").arg("Content-Type: application/json").arg("--data-binary").arg("@-");
        cmd.stdin(Stdio::piped());
    }
    cmd.arg(url).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    if let Some(b) = body {
        if let Some(mut si) = child.stdin.take() { let _ = si.write_all(b.as_bytes()); }
    }
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body_text, code) = text.rsplit_once('\n')?;
    Some((code.trim().parse().unwrap_or(0), body_text.to_string()))
}

/// Replay un-acked UI state to the daemon (POST /api/workbench/state), then ack what landed.
fn replay_wal(wal: &Wal, base: &str, token: &str) -> usize {
    let snap = wal.snapshot();
    let n = snap.as_object().map(|o| o.len()).unwrap_or(0);
    if n == 0 || base.is_empty() { return 0; }
    let body = serde_json::json!({
        "changes": snap, "client": format!("freehand-desktop-{}", std::process::id()), "seq": 1,
    }).to_string();
    match curl_request(&format!("{base}/api/workbench/state"), token, "POST", Some(&body)) {
        Some((code, _)) if (200..300).contains(&code) => {
            wal.ack(&snap);
            let _ = wal.persist();
            n
        }
        _ => 0,
    }
}

struct DaemonInfo {
    url: String,
    token: String,
    version: String,
    pid: i64,
    build: String,
}

fn daemon_info() -> Option<DaemonInfo> {
    let text = std::fs::read_to_string(home().join(".freehand/web.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(DaemonInfo {
        url: v.get("url")?.as_str()?.to_string(),
        token: v.get("token").and_then(|t| t.as_str()).unwrap_or("").to_string(),
        version: v.get("version").and_then(|t| t.as_str()).unwrap_or("").to_string(),
        pid: v.get("pid").and_then(|t| t.as_i64()).unwrap_or(0),
        build: v.get("build").and_then(|t| t.as_str()).unwrap_or("").to_string(),
    })
}

/// Cached active-project dir (the /api/state call takes ~240ms; the terminal keypress must not pay it twice).
struct CwdCache {
    slot: Mutex<Option<(Instant, String)>>,
    refreshing: AtomicBool,
}

impl CwdCache {
    fn new() -> Arc<Self> {
        Arc::new(CwdCache { slot: Mutex::new(None), refreshing: AtomicBool::new(false) })
    }

    /// Non-blocking: return the cached dir even if stale (kicking a background
    /// refresh); the terminal keypress must never pay a blocking /api/state call
    /// (that call can take seconds under daemon load and froze the event loop).
    fn dir_or_home(self: &Arc<Self>) -> String {
        let cached = {
            let g = self.slot.lock().ok();
            g.and_then(|g| g.as_ref().map(|(_, d)| d.clone()))
        };
        let stale = {
            let g = self.slot.lock().ok();
            match g.and_then(|g| g.as_ref().map(|(t, _)| t.elapsed())) {
                Some(e) => e >= Duration::from_secs(20),
                None => true,
            }
        };
        if stale && !self.refreshing.swap(true, Ordering::SeqCst) {
            let me = self.clone();
            std::thread::spawn(move || {
                me.refresh();
                me.refreshing.store(false, Ordering::SeqCst);
            });
        }
        cached.unwrap_or_else(|| home().display().to_string())
    }
    fn get(&self) -> Option<String> {
        if let Ok(g) = self.slot.lock() {
            if let Some((t, d)) = &*g {
                if t.elapsed() < Duration::from_secs(20) { return Some(d.clone()); }
            }
        }
        let d = active_project_dir()?;
        if let Ok(mut g) = self.slot.lock() { *g = Some((Instant::now(), d.clone())); }
        Some(d)
    }
    fn refresh(&self) {
        if let Some(d) = active_project_dir() {
            if let Ok(mut g) = self.slot.lock() { *g = Some((Instant::now(), d)); }
        }
    }
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let t = s.strip_prefix('v').unwrap_or(s);
    let core = t.split('-').next().unwrap_or(t);
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next()?.parse().ok()?;
    if it.next().is_some() { return None; }
    Some((a, b, c))
}

fn update_check_allowed(shared: &Shared) -> bool {
    std::env::var_os("FREEHAND_SHELL_NO_UPDATE_CHECK").is_none() && shared.update_checks()
}

/// Latest stable-ish Freehand release from GitHub (list endpoint: /releases/latest is 404 when
/// every release is a prerelease). Returns (version "x.y.z", html url).
fn latest_freehand_release() -> Option<(String, String)> {
    let out = Command::new("curl")
        .args(["-s", "-m", "20",
               "-H", "Accept: application/vnd.github+json",
               "-H", "User-Agent: Freehand-desktop",
               "https://api.github.com/repos/microsoft/FreeHand/releases?per_page=100"])
        .output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let arr = v.as_array()?;
    let mut best: Option<((u64, u64, u64), String, String)> = None;
    for r in arr {
        if r.get("draft").and_then(|x| x.as_bool()).unwrap_or(false) { continue; }
        let tag = r.get("tag_name").and_then(|x| x.as_str()).unwrap_or("");
        let Some(ver) = parse_semver(tag) else { continue };
        let ver_str = tag.strip_prefix('v').unwrap_or(tag).to_string();
        let url = r.get("html_url").and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("https://github.com/microsoft/FreeHand/releases/tag/v{ver_str}"));
        if best.as_ref().map(|(bv, _, _)| ver > *bv).unwrap_or(true) {
            best = Some((ver, ver_str, url));
        }
    }
    best.map(|(_, v, u)| (v, u))
}

/// Always resolves to an object with `message` (the page toasts it verbatim).
/// Compares the *Freehand* version (web.json), not the shell's own version. Never auto-installs.
fn check_updates_value() -> (serde_json::Value, Option<(String, String)>) {
    let current = daemon_info().map(|i| i.version).unwrap_or_default();
    let cur = parse_semver(&current);
    match latest_freehand_release() {
        None => (serde_json::json!({
            "message": "Update check failed. Check your connection and try again; no update was installed.",
            "current": current, "latest": null, "url": null,
        }), None),
        Some((ver_str, url)) => {
            let latest = parse_semver(&ver_str);
            let newer = match (cur, latest) {
                (Some(c), Some(l)) => l > c,
                _ => false,
            };
            if newer {
                let msg = format!("Freehand v{ver_str} is available (you have v{current}). Open the release page to download it; this shell does not install updates itself.");
                (serde_json::json!({"message": msg, "current": current, "latest": ver_str, "url": url}),
                 Some((ver_str, url)))
            } else if current.is_empty() {
                let msg = format!("The latest Freehand release is v{ver_str}.");
                (serde_json::json!({"message": msg, "current": current, "latest": ver_str, "url": url}),
                 Some((ver_str, url)))
            } else {
                (serde_json::json!({
                    "message": format!("You're up to date (Freehand v{current})."),
                    "current": current, "latest": ver_str, "url": url,
                }), None)
            }
        }
    }
}

/// Restart the daemon in place: refuse while busy, shutdown, start fresh (new port/token),
/// replay the UI-state WAL to the new daemon. Returns the new URL. Never logs the token.
fn restart_daemon(wal: &Wal) -> Result<String, String> {
    let info = daemon_info().ok_or_else(|| "no running Freehand service to restart".to_string())?;
    let base = redacted(&info.url).to_string();
    let ping_body = curl_request(&format!("{base}/api/ping"), &info.token, "GET", None)
        .ok_or_else(|| "the Freehand service did not answer".to_string())?;
    let ping: serde_json::Value = serde_json::from_str(&ping_body.1).unwrap_or_default();
    if ping.get("busy").and_then(|b| b.as_bool()).unwrap_or(false) {
        return Err("Freehand is busy running tasks; service restart refused.".into());
    }
    let (code, _) = curl_request(&format!("{base}/api/shutdown"), &info.token, "POST", Some("{}"))
        .ok_or_else(|| "the Freehand service did not answer".to_string())?;
    if code != 200 && code != 204 {
        return Err(format!("service shutdown refused (HTTP {code})"));
    }
    std::thread::sleep(Duration::from_millis(900));
    let url = start_daemon()?;
    if let Some(n) = daemon_info() {
        let _ = replay_wal(wal, &redacted(&n.url), &n.token);
    }
    Ok(url)
}

/// keepServer-style watcher: every 60s, detect a replaced/restarted daemon (web.json pid/build
/// change => notify the loop to reload) or a dead one (2 missed pings => start it).
fn spawn_watcher(proxy: EventLoopProxy<ShellEvent>, cwd: Arc<CwdCache>, seen0: (String, String, String)) {
    std::thread::spawn(move || {
        let mut seen = seen0;
        let mut fails = 0u32;
        let key_of = |i: &DaemonInfo| (redacted(&i.url).to_string(), i.pid.to_string(), i.build.clone());
        loop {
            std::thread::sleep(Duration::from_secs(60));
            cwd.refresh();
            match daemon_info() {
                Some(info) => {
                    let key = key_of(&info);
                    if key != seen {
                        seen = key;
                        fails = 0;
                        let _ = proxy.send_event(ShellEvent::ServiceChanged(info.url));
                        continue;
                    }
                    match curl_request(&format!("{}/api/ping", redacted(&info.url)), &info.token, "GET", None) {
                        Some((200, _)) => fails = 0,
                        _ => {
                            fails += 1;
                            if fails >= 2 {
                                fails = 0;
                                if start_daemon().is_ok() {
                                    if let Some(n) = daemon_info() {
                                        seen = key_of(&n);
                                        let _ = proxy.send_event(ShellEvent::ServiceChanged(n.url));
                                    }
                                }
                            }
                        }
                    }
                }
                None => {
                    if start_daemon().is_ok() {
                        if let Some(n) = daemon_info() {
                            seen = key_of(&n);
                            let _ = proxy.send_event(ShellEvent::ServiceChanged(n.url));
                        }
                    }
                }
            }
        }
    });
}

fn desk_resolve(proxy: &EventLoopProxy<ShellEvent>, id: u64, result: Result<serde_json::Value, String>) {
    let _ = proxy.send_event(ShellEvent::Resolve { id, result });
}

#[derive(Clone, Debug)]
enum ShellEvent {
    Voice(VoiceEvent),
    Resolve { id: u64, result: Result<serde_json::Value, String> },
    Menu { cmd: String, value: Option<String> },
    AudioSet(bool),
    UpdateChecksSet(bool),
    RebuildAccels,
    Attention,
    FocusWindow,
    Notify { title: String, body: String, id: String },
    PickFolder { id: u64 },
    SaveAs { id: u64, name: String },
    LoadUrl { url: String, hash: String },
    ServiceChanged(String),
    PageReady,
    UpdateAvailable { version: String, url: String },
    UpdateChecked { message: String, latest: Option<(String, String)> },
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn eval_page_command(webview: &wry::WebView, name: &str, value: &Option<String>) {
    let js = format!("window.__fhCommand && window.__fhCommand({}, {});",
                    js_str(name),
                    value.as_ref().map(|v| js_str(v)).unwrap_or_else(|| "null".into()));
    let _ = webview.evaluate_script(&js);
}

fn open_external(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

fn about_text() -> String {
    let daemon = daemon_info().map(|i| redacted(&i.url).to_string()).unwrap_or_else(|| "not running".into());
    format!("Freehand Desktop {}\n\nNative Rust shell (tao + wry/WebKitGTK) around the Freehand web workbench.\nService: {}\n\nProject: https://github.com/PaoXi/freehand-desktop\nUpstream Freehand: https://github.com/microsoft/FreeHand",
            env!("CARGO_PKG_VERSION"), daemon)
}


fn fallback_html(err: &str) -> String {
    let safe = err.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(r#"<!doctype html><html><head><meta charset="utf-8"><title>Freehand</title>
<style>
html,body{{margin:0;height:100%;background:#0f1115;color:#e6e8ee;
font:15px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}}
.card{{max-width:520px;margin:14vh auto;padding:28px 30px;background:#171a21;border:1px solid #262b36;border-radius:14px}}
h1{{font-size:19px;margin:0 0 8px}}p{{color:#aab1c2;margin:0 0 14px}}
code{{display:block;padding:10px 12px;background:#0b0d12;border:1px solid #262b36;border-radius:8px;
color:#cfd6e6;font:12px/1.5 ui-monospace,monospace;white-space:pre-wrap;word-break:break-word}}
button{{margin-top:16px;padding:9px 16px;border:0;border-radius:8px;background:#3b6ef5;color:#fff;
font:inherit;cursor:pointer}}button:hover{{background:#4a7bff}}
</style></head><body><div class="card">
<h1>Freehand did not start</h1><p>The background server could not be reached.</p>
<code>{safe}</code><button id="retry">Retry</button>
</div><script>
document.getElementById('retry').onclick = () => window.ipc.postMessage('retry');
</script></body></html>"#)
}

/// The official-desktop bridge (`window.freehandDesktop`), protocol-compatible with the
/// Electron preload: promise-returning methods over IPC (`fhdesk:<id>:<method>:<json>`),
/// fire-and-forget with id 0, menu commands in through `__fhCommand`, replies via `__fhResolve`.
/// Plus a small in-page notice card (the role the official app's separate notice window plays).
const DESKTOP_JS: &str = r#"
(function () {
  if (window.freehandDesktop) return;
  var seq = 0, pending = {}, cb = null;
  function call(method, args) {
    var id = ++seq;
    return new Promise(function (res, rej) {
      pending[id] = { res: res, rej: rej };
      try { window.ipc.postMessage('fhdesk:' + id + ':' + method + ':' + JSON.stringify(args === undefined ? null : args)); }
      catch (e) { delete pending[id]; rej(e); }
    });
  }
  function fire(method, args) {
    try { window.ipc.postMessage('fhdesk:0:' + method + ':' + JSON.stringify(args === undefined ? null : args)); } catch (e) {}
  }
  window.__fhResolve = function (id, ok, payload) {
    var p = pending[id]; if (!p) return; delete pending[id];
    if (ok) { try { p.res(typeof payload === 'string' ? JSON.parse(payload) : payload); } catch (e) { p.res(payload); } }
    else p.rej(new Error(typeof payload === 'string' ? payload : 'desktop bridge error'));
  };
  window.__fhCommand = function (name, value) { if (cb) { try { cb(name, value); } catch (e) {} } };
  // Notice card (bottom-right, page-look): used for turn-done notifications, service changes, updates.
  var sheetDone = false;
  function ensureSheet() {
    if (sheetDone || !document.adoptedStyleSheets || !window.CSSStyleSheet) return;
    try {
      var sh = new CSSStyleSheet();
      sh.replaceSync('#fh-card{position:fixed;right:18px;bottom:18px;z-index:2147483000;max-width:360px;background:#171a21;color:#e6e8ee;border:1px solid #2b3242;border-radius:12px;padding:14px 16px;box-shadow:0 12px 40px rgba(0,0,0,.5);font:14px/1.45 system-ui,sans-serif}#fh-card .t{font-weight:600;margin:0 28px 4px 0}#fh-card .b{color:#aab1c2;margin:0 0 10px;white-space:pre-wrap}#fh-card button{background:#3b6ef5;color:#fff;border:0;border-radius:7px;padding:7px 12px;font:inherit;cursor:pointer;margin-right:8px}#fh-card button.ghost{background:transparent;color:#aab1c2}#fh-card .x{position:absolute;top:6px;right:10px;background:transparent;color:#aab1c2;padding:2px 6px;margin:0}');
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sh];
      sheetDone = true;
    } catch (e) {}
  }
  window.__fhNotice = function (title, body, actionLabel, cmd, value) {
    function show() {
      ensureSheet();
      var old = document.getElementById('fh-card'); if (old) old.remove();
      var c = document.createElement('div'); c.id = 'fh-card'; c.setAttribute('role', 'alert');
      var t = document.createElement('div'); t.className = 't'; t.textContent = title || 'Freehand';
      var b = document.createElement('div'); b.className = 'b'; b.textContent = body || '';
      var x = document.createElement('button'); x.className = 'x'; x.textContent = '\u00d7'; x.setAttribute('aria-label', 'Dismiss');
      x.onclick = function () { c.remove(); };
      c.append(t, b, x);
      if (actionLabel && cmd) {
        var a = document.createElement('button'); a.textContent = actionLabel;
        a.onclick = function () {
          try { window.ipc.postMessage('fhmenu:' + JSON.stringify({ cmd: cmd, value: value || null })); } catch (e) {}
          c.remove();
        };
        c.append(a);
      }
      var d = document.createElement('button'); d.className = 'ghost'; d.textContent = 'Dismiss';
      d.onclick = function () { c.remove(); };
      c.append(d);
      (document.body || document.documentElement).append(c);
      setTimeout(function () { if (c.parentNode) c.remove(); }, 20000);
    }
    if (document.body) show(); else document.addEventListener('DOMContentLoaded', show, { once: true });
  };
  // Menu "Restart Service…" goes through the page's own confirm when available, then the bridge.
  window.__fhMenuRestart = function () {
    var go = function () {
      window.freehandDesktop.restartService().catch(function (e) {
        if (typeof window.toast === 'function') window.toast((e && e.message) || String(e));
      });
    };
    try {
      if (typeof window.confirmDialog === 'function') {
        window.confirmDialog('Restart service?', 'Running agent tasks block restart. Local terminals will be closed. Conversations and saved drafts are kept.', 'Restart')
          .then(function (ok) { if (ok) go(); });
        return;
      }
    } catch (e) {}
    if (window.confirm('Restart the Freehand service? Running tasks will block it.')) go();
  };
  window.freehandDesktop = {
    platform: /mac|iphone|ipad/i.test(navigator.platform) ? 'darwin' : (/win/i.test(navigator.platform) ? 'win32' : 'linux'),
    pickFolder: function () { return call('pickFolder'); },
    saveAs: function (n) { return call('saveAs', String(n || '')); },
    restartService: function () { return call('restartService', { hash: window.location.hash || '' }); },
    checkUpdates: function () { return call('checkUpdates'); },
    lastFolder: function () { return call('lastFolder'); },
    rememberFolder: function (f) { fire('rememberFolder', f || null); },
    setShortcuts: function (k) { return call('setShortcuts', k); },
    saveUIState: function (c) { return call('saveUIState', c); },
    ackUIState: function (c) { return call('ackUIState', c); },
    attention: function () { fire('attention'); },
    focus: function () { fire('focus'); try { window.focus(); } catch (e) {} },
    notify: function (t, b, id, o) { fire('notify', { title: String(t || ''), body: String(b || ''), id: id || '', opts: o || {} }); },
    pathFor: function () { return ''; },
    thumbnailFor: function () { return Promise.resolve(''); },
    onCommand: function (f) { cb = f; }
  };
  document.addEventListener('DOMContentLoaded', function () { setTimeout(function () { fire('ready'); }, 0); });
})();
"#;

/// JS injected into every page: forwards our shortcuts to native and routes external links.
const INIT_JS: &str = r#"
(function () {
  if (window.__freehandShell) return;
  window.__freehandShell = true;
  window.addEventListener('keydown', function (e) {
    var k = (e.key || '').toLowerCase();
    if (e.ctrlKey && e.shiftKey && (k === '`' || k === '~')) {
      e.preventDefault(); window.ipc.postMessage('terminal');
    } else if (e.key === 'F12') {
      e.preventDefault(); window.ipc.postMessage('devtools');
    } else if (e.ctrlKey && !e.shiftKey && !e.altKey && k === 'r') {
      e.preventDefault(); window.ipc.postMessage('reload');
    } else if (e.ctrlKey && e.shiftKey && k === 'q') {
      e.preventDefault(); window.ipc.postMessage('quit');
    }
  }, true);
  document.addEventListener('click', function (e) {
    var a = e.target && e.target.closest && e.target.closest('a[href]');
    if (!a) return;
    var href = a.getAttribute('href') || '';
    if (/^https?:\/\//i.test(href) && href.indexOf(location.origin) !== 0) {
      e.preventDefault(); window.ipc.postMessage('open:' + href);
    }
  }, true);
})();
"#;

/// Pauses only the page's infinite CSS animations (the pulsing "working" dots, the flow shimmer,
/// the breathing badge) instead of killing all motion: finite animations and hover transitions stay.
/// CSP-safe: uses the Web Animations API, not an inline <style> (the page's CSP blocks those).
const CALM_JS: &str = r#"
(function () {
  function calmAll() {
    if (!document.getAnimations) return;
    var all = document.getAnimations();
    for (var i = 0; i < all.length; i++) {
      var a = all[i];
      try {
        var t = a.effect && a.effect.getTiming ? a.effect.getTiming() : null;
        if (t && t.iterations === Infinity && a.playState === 'running') a.pause();
      } catch (e) {}
    }
  }
  // catch animations that start later (a session going busy, a new dot appearing)
  document.addEventListener('animationstart', function () { setTimeout(calmAll, 0); }, true);
  document.addEventListener('visibilitychange', calmAll);
  window.addEventListener('focus', calmAll);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', calmAll);
  else calmAll();
  window.addEventListener('load', function () { calmAll(); setTimeout(calmAll, 500); });
})();
"#;

/// Idle-cost trims (measured by the swarm2 perf audit): stretch the page's 3 s overview poll to 6 s
/// (each /api/state costs the daemon ~1 s of scanning), run the 1 s tick only while a turn is live,
/// run short intervals at 1/4 rate while unfocused (the 5 s state sync is left alone so drafts keep
/// saving), and coalesce MutationObserver callbacks to at most one per 100 ms with records accumulated.
/// Opt out with FREEHAND_SHELL_PERF=0.
const PERF_JS: &str = r#"
(function () {
  if (window.__fhPerf) return; window.__fhPerf = true;
  var origSI = window.setInterval.bind(window);
  window.setInterval = function (cb, delay) {
    var args = Array.prototype.slice.call(arguments, 2);
    if (typeof cb !== 'function') return origSI.apply(null, arguments);
    var d = delay;
    if (d === 3000) d = 6000;
    var isTick = (delay === 1000);
    var n = 0;
    return origSI(function () {
      n++;
      if (isTick && !document.querySelector('.turn.live, .turn.stopping')) return;
      if (delay <= 3000 && !document.hasFocus() && n % 4 !== 0) return;
      cb.apply(null, args);
    }, d);
  };
  var OrigMO = window.MutationObserver;
  try {
    window.MutationObserver = class extends OrigMO {
      constructor(cb) {
        var st = { timer: null, pending: null };
        super(function (muts) {
          st.pending = st.pending ? st.pending.concat(muts) : muts.slice();
          if (st.timer) return;
          st.timer = setTimeout(function () {
            st.timer = null;
            var p = st.pending; st.pending = null;
            if (p && p.length) cb.call(this, p, this);
          }.bind(this), 100);
        });
        this.__fhSt = st;
      }
      disconnect() {
        if (this.__fhSt) {
          if (this.__fhSt.timer) clearTimeout(this.__fhSt.timer);
          this.__fhSt.timer = null; this.__fhSt.pending = null;
        }
        super.disconnect();
      }
    };
  } catch (e) { window.MutationObserver = OrigMO; }
})();
"#;

/// Diagnostic: after load, reports rAF rate, DOM mutations, animations and node count over IPC
/// (FREEHAND_SHELL_PROBE=1).
const PROBE_JS: &str = r#"
(function () {
  setTimeout(function () {
    try {
      var raf = 0, mut = 0;
      var origRaf = window.requestAnimationFrame.bind(window);
      window.requestAnimationFrame = function (cb) { raf++; return origRaf(cb); };
      var counts = {}, total = 0;
      var mo = new MutationObserver(function (list) {
        for (var i = 0; i < list.length; i++) {
          var m = list[i], t = m.target;
          var who = (t.id ? '#' + t.id : '') + '.' + (typeof t.className === 'string' ? t.className.split(' ').slice(0,2).join('.') : '') + '|' + m.type +
            (m.attributeName ? ':' + m.attributeName : '') + (m.addedNodes && m.addedNodes.length ? '+n' : '');
          counts[who] = (counts[who] || 0) + 1; total++;
        }
        mut = total;
      });
      mo.observe(document.documentElement, {subtree: true, childList: true, attributes: true, characterData: true});
      setTimeout(function () {
        var all = document.getAnimations ? document.getAnimations() : [];
        var running = all.filter(function (a) { return a.playState === 'running'; });
        window.ipc.postMessage('probe:' + JSON.stringify({
          raf3s: raf, mut3s: mut, top: Object.entries(counts).sort(function(a,b){return b[1]-a[1]}).slice(0,10), anims: all.length, running: running.length,
          nodes: document.querySelectorAll('*').length, calm: document.adoptedStyleSheets.length,
          canvases: document.querySelectorAll('canvas').length
        }));
      }, 3000);
    } catch (e) {
      window.ipc.postMessage('probe:error ' + e);
    }
  }, 6000);
})();
"#;

/// The cwd of the current session's project, from GET /api/state (Bearer token from web.json).
fn active_project_dir() -> Option<String> {
    let text = std::fs::read_to_string(home().join(".freehand/web.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let url = v.get("url")?.as_str()?;
    let token = v.get("token")?.as_str()?;
    let base = url.split("/?").next()?;
    let out = Command::new("curl")
        .args(["-s", "-m", "2", "-H", &format!("Authorization: Bearer {token}"), &format!("{base}/api/state")])
        .output()
        .ok()?;
    let state: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    state.get("cwd")?.as_str().map(|s| s.to_string())
}

static LAST_TERM_MS: AtomicU64 = AtomicU64::new(0);

/// The page IPC handler and the native key handler can both fire for one
/// keypress; collapse bursts so only one terminal window opens.
fn claim_terminal() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if now.saturating_sub(LAST_TERM_MS.load(Ordering::SeqCst)) < 600 {
        return false;
    }
    LAST_TERM_MS.store(now, Ordering::SeqCst);
    true
}

fn open_terminal_in(dir: String) {
    std::thread::spawn(move || {
        let mut tried: Vec<String> = Vec::new();
        if let Ok(term) = std::env::var("TERMINAL") {
            if !term.trim().is_empty() { tried.push(term); }
        }
        tried.extend(["kitty", "foot", "alacritty", "xterm"].iter().map(|x| x.to_string()));
        for term in tried {
            let mut parts = term.split_whitespace();
            let Some(prog) = parts.next() else { continue };
            let mut cmd = Command::new(prog);
            cmd.args(parts);
            match prog.rsplit('/').next().unwrap_or(prog) {
                "kitty" => { cmd.arg("--directory").arg(&dir); }
                "foot" => { cmd.arg(format!("--working-directory={dir}")); }
                "alacritty" => { cmd.arg("--working-directory").arg(&dir); }
                "xterm" => { cmd.args(["-e", "bash", "-c", "cd -- \"$1\" && exec \"${SHELL:-bash}\"", "_", &dir]); }
                _ => { cmd.arg(&dir); }
            }
            match cmd.spawn() {
                Ok(mut child) => {
                    std::thread::spawn(move || { let _ = child.wait(); });
                    return;
                }
                Err(_) => continue,
            }
        }
        let _ = Command::new("xdg-open").arg(&dir).spawn();
    });
}


// ---- voice (freehand-voice): one persistent bridge to shell_voice.py ----------------------------------------------- #
// The page has no microphone or speaker of its own: the shell asks shell_voice.py (beside client.py in
// ~/.local/share/freehand-voice) over stdin/stdout, and sends the answer back into the page as a UserEvent.
// Dictation records headless with pw-record (record.py), transcribes with the warm whisper engine; speech out
// is piper chunk by chunk, played by pw-play. Nothing here needs a server patch or a page CSP change.

const VOICE_ROOT: &str = ".local/share/freehand-voice";
const VOICE_SCRIPT: &str = "shell_voice.py";

#[derive(Clone, Debug)]
enum VoiceEvent {
    /// one reply line from shell_voice.py, already parsed
    Reply(serde_json::Value),
    /// the helper could not be started or died; the page is told
    Gone(String),
}

struct Voice {
    child: Mutex<Option<Child>>,
    ready: Arc<AtomicBool>,
}

impl Voice {
    fn new() -> Self {
        Voice { child: Mutex::new(None), ready: Arc::new(AtomicBool::new(false)) }
    }

    fn is_ready(&self) -> bool { self.ready.load(Ordering::SeqCst) }

    fn script() -> PathBuf { home().join(VOICE_ROOT).join(VOICE_SCRIPT) }
    fn root() -> PathBuf { home().join(VOICE_ROOT) }

    /// Start the helper once and keep it warm (whisper + piper stay loaded between requests).
    fn ensure(&self, proxy: tao::event_loop::EventLoopProxy<ShellEvent>) {
        if self.ready.load(Ordering::SeqCst) { return; }
        let mut slot = match self.child.lock() { Ok(g) => g, Err(p) => p.into_inner() };
        if slot.is_some() { return; }
        let script = Self::script();
        let py = Self::root().join(".venv/bin/python");
        let py = if py.is_file() { py } else { PathBuf::from("python3") };
        if !script.is_file() {
            let _ = proxy.send_event(ShellEvent::Voice(VoiceEvent::Gone("voice helper not found (optional feature)".into())));
            return;
        }
        match Command::new(&py).arg(&script).arg("serve")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
        {
            Ok(mut child) => {
                let stdout = child.stdout.take();
                let _ = child.stdin.as_mut().map(|si| { let _ = writeln!(si, "{{\"op\":\"warm\"}}"); let _ = si.flush(); });
                *slot = Some(child);
                self.ready.store(true, Ordering::SeqCst);
                let proxy2 = proxy.clone();
                std::thread::spawn(move || {
                    if let Some(out) = stdout {
                        for line in BufReader::new(out).lines() {
                            let line = match line { Ok(l) => l, Err(_) => break };
                            let line = line.trim();
                            if line.is_empty() { continue; }
                            match serde_json::from_str::<serde_json::Value>(line) {
                                Ok(v) => { let _ = proxy2.send_event(ShellEvent::Voice(VoiceEvent::Reply(v))); }
                                Err(_) => { let _ = proxy2.send_event(ShellEvent::Voice(VoiceEvent::Gone(format!("voice helper: {line}")))); }
                            }
                        }
                    }
                });
            }
            Err(e) => { let _ = proxy.send_event(ShellEvent::Voice(VoiceEvent::Gone("could not start voice helper".into()))); }
        }
    }

    /// Send one request line; start the helper when needed.
    fn ask(&self, proxy: tao::event_loop::EventLoopProxy<ShellEvent>, req: serde_json::Value) {
        self.ensure(proxy.clone());
        let mut slot = match self.child.lock() { Ok(g) => g, Err(p) => p.into_inner() };
        let ok = match slot.as_mut() {
            Some(child) => match child.stdin.as_mut() {
                Some(si) => {
                    let line = serde_json::to_string(&req).unwrap_or_default();
                    writeln!(si, "{line}").is_ok() && si.flush().is_ok()
                }
                None => false,
            },
            None => false,
        };
        if !ok {
            *slot = None;
            self.ready.store(false, Ordering::SeqCst);
            let _ = proxy.send_event(ShellEvent::Voice(VoiceEvent::Gone("voice helper stopped".into())));
        }
    }
}

/// The page side of voice: Ctrl+Space dictates (send already-recorded audio to the shell), Alt+S speaks the last
/// answer, Esc stops speech. The shell answers with `window.__fhVoiceReply(json)` and `window.__fhVoiceStatus(...)`.
const VOICE_JS: &str = r#"
(function () {
  if (window.__fhVoice) return;
  window.__fhVoice = true;
  var busy = false;
  var enabled = true;
  window.__fhVoiceSetEnabled = function (on) {
    enabled = !!on;
    if (!enabled) {
      try { if (rec && rec.state === 'recording') rec.stop(); } catch (e) {}
      try { window.ipc.postMessage('voice:stop'); } catch (e) {}
    }
    return enabled;
  };
  window.__fhAudioSetEnabled = window.__fhVoiceSetEnabled;
  function toast(text) {
    try { if (typeof window.toast === 'function') { window.toast(text); return; } } catch (e) {}
    var host = document.getElementById('toasts');
    if (!host) return;
    var n = document.createElement('div'); n.className = 'toast'; n.textContent = text; host.append(n);
    setTimeout(function () { n.remove(); }, 4000);
  }
  function setBusy(on, label) {
    busy = !!on;
    var b = document.getElementById('composer');
    if (b) b.classList.toggle('voice-busy', busy);
    if (label) toast(label);
  }
  function focusedInput() {
    var a = document.activeElement;
    if (a && (a.tagName === 'TEXTAREA' || a.tagName === 'INPUT')) return a;
    return document.getElementById('input');
  }
  function insertText(text) {
    if (!text) return;
    var a = focusedInput();
    if (!a) return;
    a.focus();
    var start = typeof a.selectionStart === 'number' ? a.selectionStart : a.value.length;
    var end = typeof a.selectionEnd === 'number' ? a.selectionEnd : a.value.length;
    var v = a.value;
    a.value = v.slice(0, start) + text + v.slice(end);
    var at = start + text.length;
    try { a.setSelectionRange(at, at); } catch (e) {}
    a.dispatchEvent(new Event('input', { bubbles: true }));
  }
  function lastAnswer() {
    var nodes = document.querySelectorAll('.say.final');
    if (nodes.length) return (nodes[nodes.length - 1].dataset.raw || nodes[nodes.length - 1].textContent || '').trim();
    var any = document.querySelectorAll('.say');
    if (any.length) return (any[any.length - 1].dataset.raw || any[any.length - 1].textContent || '').trim();
    return '';
  }
  window.__fhVoiceStatus = function (text) {
    setBusy(/listening|transcribing/i.test(text || ''), text || '');
  };
  window.__fhVoiceReply = function (data) {
    var d = data || {};
    if (d.op === 'dictate' || d.op === 'transcribe') {
      setBusy(false);
      if (d.ok && d.text && d.text.trim()) {
        insertText(d.text.trim() + ' ');
        toast('Dictated — edit, or Enter to send');
      } else if (d.note) toast(d.note);
      else if (d.error) toast('Voice: ' + d.error);
      return;
    }
    if (d.op === 'speak') {
      if (!d.ok && d.error && d.error !== 'nothing to say') toast('Voice: ' + d.error);
      return;
    }
    if (d.error && d.op !== 'stop') toast('Voice: ' + d.error);
  };

  // MediaRecorder dictation: the shell cannot hear the page's mic, but the page can record it itself.
  var rec = null, chunks = [], stopping = false, speaking = false;
  function recordViaPage() {
    if (busy) { toast('Still listening…'); return; }
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
      setBusy(true, 'Listening… speak, then pause');
      window.ipc.postMessage('voice:dictate-native');       // fallback: shell records with pw-record
      return;
    }
    navigator.mediaDevices.getUserMedia({ audio: true }).then(function (stream) {
      var mime = '';
      if (window.MediaRecorder) {
        ['audio/webm;codecs=opus', 'audio/webm', 'audio/ogg;codecs=opus'].some(function (m) {
          if (MediaRecorder.isTypeSupported(m)) { mime = m; return true; }
          return false;
        });
      }
      if (!window.MediaRecorder) { stream.getTracks().forEach(function (t) { t.stop(); }); window.ipc.postMessage('voice:dictate-native'); return; }
      chunks = []; stopping = false;
      rec = mime ? new MediaRecorder(stream, { mimeType: mime }) : new MediaRecorder(stream);
      rec.ondataavailable = function (e) { if (e.data && e.data.size) chunks.push(e.data); };
      rec.onstop = function () {
        stream.getTracks().forEach(function (t) { t.stop(); });
        var blob = new Blob(chunks, { type: mime || 'audio/webm' });
        if (!blob.size) { setBusy(false); return; }
        setBusy(true, 'Transcribing…');
        var fr = new FileReader();
        fr.onload = function () {
          var b64 = String(fr.result || '').split(',')[1] || '';
          var suffix = /ogg/.test(mime) ? '.ogg' : '.webm';
          if (b64) window.ipc.postMessage('voice:transcribe:' + JSON.stringify({ audio: b64, suffix: suffix }));
          else setBusy(false);
        };
        fr.readAsDataURL(blob);
      };
      rec.start();
      setBusy(true, 'Listening… speak, then press Ctrl+Space again');
      // hard cap: a forgotten recording stops itself
      setTimeout(function () { if (rec && rec.state === 'recording') rec.stop(); }, 60000);
    }).catch(function (err) {
      // no mic permission in the webview: fall back to the shell's pw-record path
      setBusy(true, 'Listening… speak, then pause');
      window.ipc.postMessage('voice:dictate-native');
    });
  }
  function toggleDictation() {
    if (!enabled) { toast('Voice is off'); return; }
    if (rec && rec.state === 'recording') { rec.stop(); return; }
    if (busy) { window.ipc.postMessage('voice:stop'); return; }
    recordViaPage();
  }

  window.addEventListener('keydown', function (e) {
    var k = (e.key || '').toLowerCase();
    if (e.ctrlKey && !e.shiftKey && !e.altKey && (e.code === 'Space' || k === ' ' || k === 'spacebar')) {
      e.preventDefault(); e.stopPropagation();
      toggleDictation();
    } else if (e.altKey && !e.ctrlKey && !e.metaKey && k === 's') {
      e.preventDefault(); e.stopPropagation();
      if (!enabled) { toast('Voice is off'); return; }
      var text = lastAnswer();
      if (!text) { toast('Nothing to speak'); return; }
      speaking = true;
      window.ipc.postMessage('voice:speak:' + JSON.stringify({ text: text }));
    } else if (e.key === 'Escape' && !e.ctrlKey && !e.altKey && speaking) {
      speaking = false;
      window.ipc.postMessage('voice:stop');
    }
  }, true);
})();
"#;


// ---- native GTK menu bar (Linux): File/Edit/View/Window/Help + right-side Audio toggle ----
// Accelerators are GTK-level (captured before the webview, like the official Electron menu).
// Page-bound items dispatch through window.__fhCommand; shell items become ShellEvent::Menu.

#[cfg(target_os = "linux")]
enum AccelSpec { Map(&'static str), Fixed(&'static str) }

#[cfg(target_os = "linux")]
struct Menubar {
    bar: gtk::Box,
    items: Vec<(AccelSpec, gtk::MenuItem, String, String)>,
    group: gtk::AccelGroup,
    audio_btn: gtk::ToggleButton,
    audio_check: gtk::CheckMenuItem,
    update_check: gtk::CheckMenuItem,
    update_btn: gtk::Button,
}

#[cfg(target_os = "linux")]
fn chord_to_accel(chord: &str) -> Option<(u32, gtk::gdk::ModifierType)> {
    use gtk::gdk::ModifierType;
    let parts: Vec<&str> = chord.split('+').collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) { return None; }
    let (mods, key) = parts.split_at(parts.len() - 1);
    let key = key[0];
    let mut m = ModifierType::empty();
    for mo in mods {
        match *mo {
            "Mod" | "Ctrl" | "Control" | "Cmd" | "CmdOrCtrl" | "Meta" => m |= ModifierType::CONTROL_MASK,
            "Alt" => m |= ModifierType::MOD1_MASK,
            "Shift" => m |= ModifierType::SHIFT_MASK,
            _ => return None,
        }
    }
    let kv = key_token_to_keyval(key);
    if kv == 0 { return None; }
    Some((kv, m))
}

#[cfg(target_os = "linux")]
fn key_token_to_keyval(key: &str) -> u32 {
    // GDK keysyms for printable ASCII are the ASCII codes themselves (letters lowercase).
    match key {
        "Equal" | "equal" => '=' as u32,
        "Minus" | "minus" => '-' as u32,
        "Space" | "space" => ' ' as u32,
        k if k.len() == 1 => {
            let b = k.as_bytes()[0];
            if b.is_ascii_uppercase() { (b + 32) as u32 } else { b as u32 }
        }
        k if k.starts_with('F') && k.len() > 1 && k[1..].chars().all(|c| c.is_ascii_digit()) => {
            k[1..].parse::<u32>().map(|n| 0xFFBE + n - 1).unwrap_or(0)
        }
        _ => 0,
    }
}

#[cfg(target_os = "linux")]
fn spec_chord(spec: &AccelSpec, shortcuts: &serde_json::Map<String, serde_json::Value>) -> String {
    match spec {
        AccelSpec::Fixed(c) => c.to_string(),
        AccelSpec::Map(id) => shortcuts.get(*id).and_then(|v| v.as_str()).map(|s| s.to_string())
            .or_else(|| DEFAULT_SHORTCUTS.iter().find(|(k, _)| k == id).map(|(_, v)| v.to_string()))
            .unwrap_or_default(),
    }
}

#[cfg(target_os = "linux")]
fn pretty_accel(chord: &str) -> String {
    if chord.is_empty() { return String::new(); }
    chord.split('+').map(|t| match t {
        "Mod" => "Ctrl".to_string(),
        "Equal" => "=".to_string(),
        "Minus" => "-".to_string(),
        other => other.to_string(),
    }).collect::<Vec<_>>().join("+")
}

fn set_accel_label_text(w: &gtk::Widget, accel: Option<(u32, gtk::gdk::ModifierType)>) {
    if let Ok(label) = w.clone().downcast::<gtk::AccelLabel>() {
        match accel {
            Some((kv, mods)) => label.set_accel(kv, mods),
            None => label.set_accel(0, gtk::gdk::ModifierType::empty()),
        }
    }
    if let Ok(cont) = w.clone().downcast::<gtk::Container>() {
        for child in cont.children() {
            set_accel_label_text(&child, accel);
        }
    }
}

fn apply_accels(mb: &Menubar, shortcuts: &serde_json::Map<String, serde_json::Value>) {
    for (spec, item, base, _path) in &mb.items {
        let chord = spec_chord(spec, shortcuts);
        item.set_label(base);
        let accel = chord_to_accel(&chord);
        if let Some((kv, mods)) = accel {
            item.add_accelerator("activate", &mb.group, kv, mods, gtk::AccelFlags::VISIBLE);
        }
        let _ = pretty_accel(&chord);
        set_accel_label_text(item.upcast_ref(), accel);
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn mk_item(parent: &gtk::Menu, label: &str, cmd: &'static str, value: Option<&'static str>,
           spec: AccelSpec, proxy: &EventLoopProxy<ShellEvent>,
           items: &mut Vec<(AccelSpec, gtk::MenuItem, String, String)>) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(label);
    let p = proxy.clone();
    item.connect_activate(move |_| {
        let _ = p.send_event(ShellEvent::Menu {
            cmd: cmd.to_string(),
            value: value.map(|s| s.to_string()),
        });
    });
    parent.append(&item);
    static ITEM_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = format!("<FreehandDesktop>/Item{}",
                       ITEM_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    items.push((spec, item.clone(), label.to_string(), path));
    item
}

#[cfg(target_os = "linux")]
fn mk_sep(parent: &gtk::Menu) {
    parent.append(&gtk::SeparatorMenuItem::new());
}

#[cfg(target_os = "linux")]
fn build_menubar(win: &tao::window::Window, proxy: EventLoopProxy<ShellEvent>, shared: &Arc<Shared>,
                 syncing: &Arc<AtomicBool>, update_url: &Arc<Mutex<String>>) -> Menubar {
    let _ = gtk::init();
    let vbox = win.default_vbox().expect("window must have a default vbox");
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let menubar = gtk::MenuBar::new();
    let mut items: Vec<(AccelSpec, gtk::MenuItem, String, String)> = Vec::new();

    // File
    let file_menu = gtk::Menu::new();
    let file = gtk::MenuItem::with_label("File");
    file.set_submenu(Some(&file_menu));
    menubar.append(&file);
    mk_item(&file_menu, "New Session", "new", None, AccelSpec::Map("new"), &proxy, &mut items);
    mk_item(&file_menu, "Open Folder\u{2026}", "open-folder", None, AccelSpec::Fixed("Ctrl+O"), &proxy, &mut items);
    mk_item(&file_menu, "Go Anywhere\u{2026}", "find", None, AccelSpec::Map("switcher"), &proxy, &mut items);
    mk_sep(&file_menu);
    mk_item(&file_menu, "Settings\u{2026}", "settings", None, AccelSpec::Map("settings"), &proxy, &mut items);
    mk_sep(&file_menu);
    mk_item(&file_menu, "Quit", "quit", None, AccelSpec::Fixed("Ctrl+Q"), &proxy, &mut items);

    // Edit
    let edit_menu = gtk::Menu::new();
    let edit = gtk::MenuItem::with_label("Edit");
    edit.set_submenu(Some(&edit_menu));
    menubar.append(&edit);
    mk_item(&edit_menu, "Undo", "edit-undo", None, AccelSpec::Fixed("Ctrl+Z"), &proxy, &mut items);
    mk_item(&edit_menu, "Redo", "edit-redo", None, AccelSpec::Fixed("Ctrl+Shift+Z"), &proxy, &mut items);
    mk_sep(&edit_menu);
    mk_item(&edit_menu, "Cut", "edit-cut", None, AccelSpec::Fixed("Ctrl+X"), &proxy, &mut items);
    mk_item(&edit_menu, "Copy", "edit-copy", None, AccelSpec::Fixed("Ctrl+C"), &proxy, &mut items);
    mk_item(&edit_menu, "Paste", "edit-paste", None, AccelSpec::Fixed("Ctrl+V"), &proxy, &mut items);
    mk_item(&edit_menu, "Select All", "edit-select-all", None, AccelSpec::Fixed("Ctrl+A"), &proxy, &mut items);
    mk_sep(&edit_menu);
    mk_item(&edit_menu, "Find\u{2026}", "findtext", None, AccelSpec::Fixed("Ctrl+F"), &proxy, &mut items);
    mk_item(&edit_menu, "Find Next", "findnext", None, AccelSpec::Fixed("Ctrl+G"), &proxy, &mut items);
    mk_item(&edit_menu, "Find Previous", "findprev", None, AccelSpec::Fixed("Ctrl+Shift+G"), &proxy, &mut items);

    // View
    let view_menu = gtk::Menu::new();
    let view = gtk::MenuItem::with_label("View");
    view.set_submenu(Some(&view_menu));
    menubar.append(&view);
    mk_item(&view_menu, "Files", "workbench", Some("files"), AccelSpec::Map("files"), &proxy, &mut items);
    mk_item(&view_menu, "Git", "workbench", Some("git"), AccelSpec::Map("git"), &proxy, &mut items);
    mk_item(&view_menu, "Terminal", "workbench", Some("terminal"), AccelSpec::Map("terminal"), &proxy, &mut items);
    mk_item(&view_menu, "Activity", "workbench", Some("tasks"), AccelSpec::Map("tasks"), &proxy, &mut items);
    mk_item(&view_menu, "About", "workbench", Some("health"), AccelSpec::Map("health"), &proxy, &mut items);
    mk_sep(&view_menu);
    mk_item(&view_menu, "Toggle Sidebar", "sidebar", None, AccelSpec::Map("sidebar"), &proxy, &mut items);
    let audio_check = gtk::CheckMenuItem::with_label("Voice & Audio");
    audio_check.set_active(shared.audio());
    {
        let p = proxy.clone(); let sy = syncing.clone();
        audio_check.connect_toggled(move |it| {
            if sy.load(Ordering::SeqCst) { return; }
            let _ = p.send_event(ShellEvent::AudioSet(it.is_active()));
        });
    }
    view_menu.append(&audio_check);
    mk_sep(&view_menu);
    mk_item(&view_menu, "Reload", "reload", None, AccelSpec::Fixed("Ctrl+R"), &proxy, &mut items);
    mk_item(&view_menu, "Toggle Developer Tools", "devtools", None, AccelSpec::Fixed("F12"), &proxy, &mut items);
    mk_sep(&view_menu);
    mk_item(&view_menu, "Zoom In", "zoom-in", None, AccelSpec::Fixed("Ctrl+Equal"), &proxy, &mut items);
    mk_item(&view_menu, "Actual Size", "zoom-reset", None, AccelSpec::Fixed("Ctrl+0"), &proxy, &mut items);
    mk_item(&view_menu, "Zoom Out", "zoom-out", None, AccelSpec::Fixed("Ctrl+Minus"), &proxy, &mut items);
    mk_sep(&view_menu);
    mk_item(&view_menu, "Toggle Menu Bar", "menu-toggle", None, AccelSpec::Fixed("Ctrl+Shift+M"), &proxy, &mut items);
    mk_item(&view_menu, "Toggle Fullscreen", "fullscreen", None, AccelSpec::Fixed("F11"), &proxy, &mut items);

    // Window
    let win_menu = gtk::Menu::new();
    let win_item = gtk::MenuItem::with_label("Window");
    win_item.set_submenu(Some(&win_menu));
    menubar.append(&win_item);
    mk_item(&win_menu, "Minimize", "minimize", None, AccelSpec::Fixed(""), &proxy, &mut items);
    mk_item(&win_menu, "Close Window", "close", None, AccelSpec::Fixed(""), &proxy, &mut items);

    // Help
    let help_menu = gtk::Menu::new();
    let help = gtk::MenuItem::with_label("Help");
    help.set_submenu(Some(&help_menu));
    menubar.append(&help);
    mk_item(&help_menu, "About & Service Health", "workbench", Some("health"), AccelSpec::Fixed(""), &proxy, &mut items);
    mk_item(&help_menu, "Restart Service\u{2026}", "restart-service", None, AccelSpec::Fixed(""), &proxy, &mut items);
    mk_sep(&help_menu);
    mk_item(&help_menu, "Check for Updates\u{2026}", "check-updates", None, AccelSpec::Fixed(""), &proxy, &mut items);
    let update_check = gtk::CheckMenuItem::with_label("Automatic Update Checks");
    update_check.set_active(shared.update_checks());
    {
        let p = proxy.clone(); let sy = syncing.clone();
        update_check.connect_toggled(move |it| {
            if sy.load(Ordering::SeqCst) { return; }
            let _ = p.send_event(ShellEvent::UpdateChecksSet(it.is_active()));
        });
    }
    help_menu.append(&update_check);
    mk_sep(&help_menu);
    mk_item(&help_menu, "About Freehand Desktop", "about", None, AccelSpec::Fixed(""), &proxy, &mut items);

    // Right side of the bar: update indicator + the Audio toggle (the prominent control).
    let audio_btn = gtk::ToggleButton::with_label(if shared.audio() { "Audio: On" } else { "Audio: Off" });
    audio_btn.set_active(shared.audio());
    audio_btn.set_tooltip_text(Some("Voice input (Ctrl+Space) and spoken replies (Alt+S)"));
    {
        let p = proxy.clone(); let sy = syncing.clone();
        audio_btn.connect_toggled(move |it| {
            if sy.load(Ordering::SeqCst) { return; }
            let _ = p.send_event(ShellEvent::AudioSet(it.is_active()));
        });
    }
    let update_btn = gtk::Button::with_label("Update available");
    update_btn.set_no_show_all(true);
    update_btn.set_tooltip_text(Some("Open the Freehand release page"));
    {
        let p = proxy.clone(); let u = update_url.clone();
        update_btn.connect_clicked(move |_| {
            let url = u.lock().map(|g| g.clone()).unwrap_or_default();
            if !url.is_empty() {
                let _ = p.send_event(ShellEvent::Menu { cmd: "open-url".into(), value: Some(url) });
            }
        });
    }
    bar.pack_end(&audio_btn, false, false, 4);
    bar.pack_end(&update_btn, false, false, 4);
    bar.pack_start(&menubar, true, true, 0);
    vbox.pack_start(&bar, false, false, 0);
    bar.show_all();
    update_btn.hide();
    if !shared.menu_visible() { bar.hide(); }

    let group = gtk::AccelGroup::new();
    win.gtk_window().upcast_ref::<gtk::Window>().add_accel_group(&group);
    let mb = Menubar { bar, items, group, audio_btn, audio_check, update_check, update_btn };
    apply_accels(&mb, &shared.shortcuts());
    mb
}

#[cfg(target_os = "linux")]
fn pick_folder_dialog(win: &tao::window::Window) -> Option<String> {
    let parent = win.gtk_window().upcast_ref::<gtk::Window>();
    let d = gtk::FileChooserNative::new(Some("Select Project Folder"), Some(parent),
        gtk::FileChooserAction::SelectFolder, Some("_Select"), Some("_Cancel"));
    if d.run() == gtk::ResponseType::Accept {
        d.filename().map(|p| p.to_string_lossy().into_owned())
    } else { None }
}

#[cfg(target_os = "linux")]
fn save_as_dialog(win: &tao::window::Window, name: &str) -> Option<String> {
    let parent = win.gtk_window().upcast_ref::<gtk::Window>();
    let d = gtk::FileChooserNative::new(Some("Save a Copy"), Some(parent),
        gtk::FileChooserAction::Save, Some("_Save"), Some("_Cancel"));
    d.set_current_name(name);
    d.set_do_overwrite_confirmation(true);
    if d.run() == gtk::ResponseType::Accept {
        d.filename().map(|p| p.to_string_lossy().into_owned())
    } else { None }
}

#[cfg(target_os = "linux")]
fn info_dialog(win: &tao::window::Window, text: &str) {
    let parent = win.gtk_window().upcast_ref::<gtk::Window>();
    let d = gtk::MessageDialog::new(Some(parent), gtk::DialogFlags::MODAL,
        gtk::MessageType::Info, gtk::ButtonsType::Ok, text);
    d.run();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let smoke = args.iter().any(|a| a == "--smoke");

    // WebKitGTK's dma-buf renderer spins the web process at ~50% of a core on plain X11 without
    // DRI3 (measured 91% -> 17% on the Freehand page). Default it off; FREEHAND_SHELL_DMABUF=1 re-enables.
    if std::env::var("FREEHAND_SHELL_DMABUF").map(|v| v != "1").unwrap_or(true)
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        // SAFETY: set before any thread (GTK/WebKit) is initialised in this process.
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1"); }
    }

    // Single instance: an flock on ~/.cache/freehand-shell.lock (or use the shell script to focus).
    let lock_path = home().join(".cache/freehand-shell.lock");
    if let Some(dir) = lock_path.parent() { let _ = std::fs::create_dir_all(dir); }
    let lock_file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path).ok();
    if let Some(f) = lock_file {
        use std::os::fd::AsRawFd;
        unsafe extern "C" { fn flock(fd: i32, op: i32) -> i32; }
        let rc = unsafe { flock(f.as_raw_fd(), 2 /* LOCK_EX | LOCK_NB */) };
        if rc != 0 {
            log("another instance is running");
            std::process::exit(0);
        }
        std::mem::forget(f); // hold the lock for the process lifetime
    }

    let url = if let Some(i) = args.iter().position(|a| a == "--url") {
        args.get(i + 1).cloned().unwrap_or_default()
    } else {
        match ensure_daemon() {
            Ok(u) => { log(format!("daemon url {}", redacted(&u))); u }
            Err(e) => { log(format!("daemon failed: {e}")); String::new() }
        }
    };

    // Replay any UI-state the page saved but the daemon never acked (crash/restart between saves).
    let wal = Wal::load();
    if !url.is_empty() && !wal.is_empty() {
        let n = replay_wal(&wal, &redacted(&url), &token_of(&url));
        if n > 0 { log(format!("replayed {n} saved ui-state entries to the service")); }
    }

    // Persistent web profile (~/.local/share/freehand-shell/webkit) so localStorage/theme survive restarts.
    let data_dir = home().join(".local/share/freehand-shell/webkit");
    let _ = std::fs::create_dir_all(&data_dir);

    let shared = Shared::load();
    if std::env::var("FREEHAND_SHELL_NO_UPDATE_CHECK").is_ok() && shared.update_checks() {
        shared.set_update_checks(false);
    }
    let event_loop = EventLoopBuilder::<ShellEvent>::with_user_event().build();
    let voice = Arc::new(Voice::new());
    let voice_proxy = event_loop.create_proxy();
    let event_loop_proxy = event_loop.create_proxy();
    let (w, h) = shared.size();
    let window = match WindowBuilder::new()
        .with_title(TITLE)
        .with_inner_size(LogicalSize::new(w, h))
        .with_min_inner_size(LogicalSize::new(MIN_W, MIN_H))
        .with_default_vbox(true)
        .build(&event_loop)
    {
        Ok(win) => win,
        Err(e) => { eprintln!("[freehand-shell] could not create window: {e}"); std::process::exit(1) }
    };

    let audio_syncing = Arc::new(AtomicBool::new(false));
    let update_url = Arc::new(Mutex::new(String::new()));
    #[cfg(target_os = "linux")]
    let mut menubar = Some(build_menubar(&window, event_loop_proxy.clone(), &shared, &audio_syncing, &update_url));
    #[cfg(not(target_os = "linux"))]
    let mut menubar: Option<()> = None;

    let retry_flag = Arc::new(AtomicBool::new(false));
    let retry_for_handler = retry_flag.clone();
    let quit_flag = Arc::new(AtomicBool::new(false));
    let quit_for_handler = quit_flag.clone();
    let term_flag = Arc::new(AtomicBool::new(false));
    let term_for_handler = term_flag.clone();
    let reload_flag = Arc::new(AtomicBool::new(false));
    let reload_for_handler = reload_flag.clone();
    let devtools_flag = Arc::new(AtomicBool::new(false));
    let devtools_for_handler = devtools_flag.clone();

    let mut context = WebContext::new(Some(data_dir));
    let calm = std::env::var("FREEHAND_SHELL_CALM").map(|v| v != "0").unwrap_or(true);
    let calm_js = if calm { CALM_JS } else { "" };
    let perf = std::env::var("FREEHAND_SHELL_PERF").map(|v| v != "0").unwrap_or(true);
    let perf_js = if perf { PERF_JS } else { "" };
    let probe = std::env::var("FREEHAND_SHELL_PROBE").map(|v| v != "0").unwrap_or(false);
    let probe_js = if probe { PROBE_JS } else { "" };
    let shared_for_handler = shared.clone();
    let wal_for_handler = wal.clone();
    let proxy_for_handler = event_loop_proxy.clone();
    let restarting_for_handler = Arc::new(AtomicBool::new(false));
    let voice_handler = voice.clone();
    let voice_handler_proxy = voice_proxy.clone();
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_initialization_script(DESKTOP_JS)
        .with_initialization_script(INIT_JS)
        .with_initialization_script(calm_js)
        .with_initialization_script(perf_js)
        .with_initialization_script(probe_js)
        .with_initialization_script(VOICE_JS)
        .with_devtools(true)
        .with_navigation_handler(|target: String| !target.starts_with("freehand://"))
        .with_ipc_handler(move |msg: wry::http::Request<String>| {
            let body = msg.body();
            if body == "retry" { retry_for_handler.store(true, Ordering::SeqCst); }
            else if body == "quit" { quit_for_handler.store(true, Ordering::SeqCst); }
            else if body == "terminal" { term_for_handler.store(true, Ordering::SeqCst); }
            else if body == "reload" { reload_for_handler.store(true, Ordering::SeqCst); }
            else if body == "devtools" { devtools_for_handler.store(true, Ordering::SeqCst); }
            else if let Some(rest) = body.strip_prefix("fhdesk:") {
                let mut it = rest.splitn(3, ':');
                let id: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let method = it.next().unwrap_or("").to_string();
                let args: serde_json::Value = it.next()
                    .and_then(|x| serde_json::from_str(x).ok())
                    .unwrap_or(serde_json::Value::Null);
                let proxy = proxy_for_handler.clone();
                match method.as_str() {
                    "ready" => { let _ = proxy.send_event(ShellEvent::PageReady); }
                    "lastFolder" => desk_resolve(&proxy, id, Ok(serde_json::json!(shared_for_handler.folder_or_home()))),
                    "rememberFolder" => {
                        shared_for_handler.set_folder(args.as_str().map(|x| x.to_string()));
                        desk_resolve(&proxy, id, Ok(serde_json::Value::Null));
                    }
                    "setShortcuts" => {
                        let res = args.as_object()
                            .map(|m| shared_for_handler.set_shortcuts(m))
                            .unwrap_or_else(|| Err("shortcuts must be an object".to_string()));
                        match res {
                            Ok(()) => {
                                let _ = proxy.send_event(ShellEvent::RebuildAccels);
                                desk_resolve(&proxy, id, Ok(serde_json::Value::Null));
                            }
                            Err(e) => desk_resolve(&proxy, id, Err(e)),
                        }
                    }
                    "saveUIState" => desk_resolve(&proxy, id, wal_for_handler.save(&args).map(|_| serde_json::json!({"ok": true}))),
                    "ackUIState" => {
                        wal_for_handler.ack(&args);
                        let _ = wal_for_handler.persist();
                        desk_resolve(&proxy, id, Ok(serde_json::Value::Null));
                    }
                    "attention" => { let _ = proxy.send_event(ShellEvent::Attention); }
                    "focus" => { let _ = proxy.send_event(ShellEvent::FocusWindow); }
                    "notify" => {
                        let _ = proxy.send_event(ShellEvent::Notify {
                            title: args.get("title").and_then(|v| v.as_str()).unwrap_or("Freehand").to_string(),
                            body: args.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        });
                    }
                    "pickFolder" => { let _ = proxy.send_event(ShellEvent::PickFolder { id }); }
                    "saveAs" => {
                        let _ = proxy.send_event(ShellEvent::SaveAs {
                            id, name: args.as_str().unwrap_or("").to_string(),
                        });
                    }
                    "restartService" => {
                        if restarting_for_handler.swap(true, Ordering::SeqCst) {
                            desk_resolve(&proxy, id, Err("service restart already in progress".into()));
                        } else {
                            let hash = args.get("hash").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let wal2 = wal_for_handler.clone();
                            let restarting2 = restarting_for_handler.clone();
                            std::thread::spawn(move || {
                                let res = restart_daemon(&wal2);
                                restarting2.store(false, Ordering::SeqCst);
                                match res {
                                    Ok(u) => {
                                        let _ = proxy.send_event(ShellEvent::LoadUrl { url: u, hash });
                                        desk_resolve(&proxy, id, Ok(serde_json::json!({"ok": true})));
                                    }
                                    Err(e) => desk_resolve(&proxy, id, Err(e)),
                                }
                            });
                        }
                    }
                    "checkUpdates" => {
                        let shared3 = shared_for_handler.clone();
                        std::thread::spawn(move || {
                            if !update_check_allowed(&shared3) {
                                desk_resolve(&proxy, id, Ok(serde_json::json!({
                                    "message": "Automatic update checks are off. Enable them in Help \u{2192} Automatic Update Checks.",
                                    "current": "", "latest": null, "url": null,
                                })));
                                return;
                            }
                            let (val, latest) = check_updates_value();
                            if let Some((ver, u)) = latest {
                                let _ = proxy.send_event(ShellEvent::UpdateAvailable { version: ver, url: u });
                            }
                            desk_resolve(&proxy, id, Ok(val));
                        });
                    }
                    _ => desk_resolve(&proxy, id, Err(format!("unknown desktop method {method}"))),
                }
            }
            else if let Some(rest) = body.strip_prefix("fhmenu:") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(rest) {
                    let _ = proxy_for_handler.send_event(ShellEvent::Menu {
                        cmd: v.get("cmd").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        value: v.get("value").and_then(|x| x.as_str()).map(|x| x.to_string()),
                    });
                }
            }
            else if let Some(info) = body.strip_prefix("probe:") {
                eprintln!("[freehand-shell] probe {info}");
            }
            else if let Some(rest) = body.strip_prefix("voice:") {
                let (op, payload) = match rest.split_once(':') {
                    Some((o, p)) => (o, p.trim()),
                    None => (rest.trim(), ""),
                };
                if op != "stop" && !shared_for_handler.audio() {
                    let resp = serde_json::json!({
                        "op": if op == "dictate-native" { "dictate" } else { op },
                        "ok": false,
                        "error": "Voice is off. Use the Audio toggle at the top right of the menu bar.",
                    });
                    let _ = voice_handler_proxy.send_event(ShellEvent::Voice(VoiceEvent::Reply(resp)));
                } else { match op {
                    "stop" => {
                        if voice_handler.is_ready() {
                            voice_handler.ask(voice_handler_proxy.clone(), serde_json::json!({"op": "stop"}));
                        }
                    }
                    "warm" => voice_handler.ask(voice_handler_proxy.clone(), serde_json::json!({"op": "warm"})),
                    "dictate-native" => {
                        voice_handler.ask(voice_handler_proxy.clone(), serde_json::json!({"op": "dictate"}));
                    }
                    "speak" => {
                        let v: serde_json::Value = serde_json::from_str(payload).unwrap_or_default();
                        let req = serde_json::json!({"op": "speak", "text": v.get("text").and_then(|x| x.as_str()).unwrap_or("")});
                        voice_handler.ask(voice_handler_proxy.clone(), req);
                    }
                    "transcribe" => {
                        let v: serde_json::Value = serde_json::from_str(payload).unwrap_or_default();
                        let req = serde_json::json!({"op": "transcribe", "audio": v.get("audio").and_then(|x| x.as_str()).unwrap_or(""),
                                                     "suffix": v.get("suffix").and_then(|x| x.as_str()).unwrap_or(".webm")});
                        voice_handler.ask(voice_handler_proxy.clone(), req);
                    }
                    "status" => voice_handler.ask(voice_handler_proxy.clone(), serde_json::json!({"op": "status"})),
                    _ => {}
                } }
            }
            else if let Some(href) = body.strip_prefix("open:") {
                let _ = Command::new("xdg-open").arg(href).spawn();
            }
        });

    #[cfg(target_os = "linux")]
    let webview = {
        let vbox = window.default_vbox().expect("window must have a default vbox");
        if url.is_empty() {
            builder.with_html(fallback_html("Could not start `freehand web`.")).build_gtk(vbox).unwrap()
        } else {
            builder.with_url(&url).build_gtk(vbox).unwrap()
        }
    };
    #[cfg(not(target_os = "linux"))]
    let webview = if url.is_empty() {
        builder.with_html(fallback_html("Could not start `freehand web`.")).build(&window).unwrap()
    } else {
        builder.with_url(&url).build(&window).unwrap()
    };

    window.set_visible(true);
    log(format!("window ready ({:.0}x{:.0})", w, h));
    if smoke {
        println!("SMOKE_OK url={}", if url.is_empty() { "<fallback>" } else { redacted(&url) });
    }
    // self-test: FREEHAND_SHELL_VOICE_TEST=status posts one voice request and prints the helper's reply
    let voice_test = std::env::var("FREEHAND_SHELL_VOICE_TEST").ok();
    if voice_test.is_some() {
        let req = serde_json::json!({"op": voice_test.as_deref().unwrap_or("status")});
        voice.ask(event_loop_proxy.clone(), req);
    }

    let win = window;
    let cwd_cache = CwdCache::new();
    let loop_proxy = event_loop_proxy.clone();
    if !url.is_empty() {
        cwd_cache.refresh();
        if let Some(info) = daemon_info() {
            let seen = (redacted(&info.url).to_string(), info.pid.to_string(), info.build.clone());
            spawn_watcher(loop_proxy.clone(), cwd_cache.clone(), seen);
        }
        if shared.update_checks() && unix_now().saturating_sub(shared.last_update_check()) > 86400 {
            let proxy = loop_proxy.clone();
            let shared2 = shared.clone();
            std::thread::spawn(move || {
                let (_, latest) = check_updates_value();
                shared2.set_last_update_check(unix_now());
                if let Some((ver, u)) = latest {
                    let _ = proxy.send_event(ShellEvent::UpdateAvailable { version: ver, url: u });
                }
            });
        }
    }
    let mut held_mods = ModifiersState::empty();
    let mut page_ready = false;
    let mut queued: Vec<(String, Option<String>)> = Vec::new();
    let mut zoom = 1.0f64;
    let mut devtools_open = false;
    let mut is_fullscreen = false;
    let mut focused = true;
    let mut first_frame = true;
    event_loop.run(move |event, _, control_flow| {
        let _keep = &webview;
        *control_flow = ControlFlow::Wait;
        if first_frame {
            first_frame = false;
            // tao shows the whole window hierarchy on map, overriding the button's initial hide.
            #[cfg(target_os = "linux")]
            if let Some(mb) = &menubar {
                if update_url.lock().map(|g| g.is_empty()).unwrap_or(true) { mb.update_btn.hide(); }
            }
        }

        if retry_flag.swap(false, Ordering::SeqCst) {
            if let Ok(u) = ensure_daemon() { page_ready = false; let _ = webview.load_url(&u); }
        }
        if term_flag.swap(false, Ordering::SeqCst) {
            if claim_terminal() { open_terminal_in(cwd_cache.dir_or_home()); }
        }
        if reload_flag.swap(false, Ordering::SeqCst) { let _ = webview.reload(); }
        if devtools_flag.swap(false, Ordering::SeqCst) {
            if devtools_open { webview.close_devtools(); } else { webview.open_devtools(); }
            devtools_open = !devtools_open;
        }
        if quit_flag.swap(false, Ordering::SeqCst) {
            let size = win.inner_size();
            let scale = win.scale_factor();
            shared.set_size(size.width as f64 / scale, size.height as f64 / scale);
            *control_flow = ControlFlow::Exit;
        }

        match event {
            Event::UserEvent(ShellEvent::Voice(VoiceEvent::Reply(v))) => {
                // dictate/transcribe/speak/stop carry "op" (shell_voice.py adds it); the page's JS decides what to do
                let json = serde_json::to_string(&v).unwrap_or_default();
                if std::env::var_os("FREEHAND_SHELL_VOICE_TEST").is_some()
                    && v.get("op").and_then(|x| x.as_str()) != Some("warm")
                {
                    println!("VOICE_OK {json}");
                    *control_flow = ControlFlow::Exit;
                }
                let js = format!("window.__fhVoiceReply && window.__fhVoiceReply({json});");
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(ShellEvent::Voice(VoiceEvent::Gone(msg))) => {
                eprintln!("[freehand-shell] voice: {msg}");
                let json = serde_json::to_string(&serde_json::json!({"op": "error", "error": msg})).unwrap_or_default();
                let js = format!("window.__fhVoiceStatus && window.__fhVoiceStatus(''); window.__fhVoiceReply && window.__fhVoiceReply({json});");
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(ShellEvent::Resolve { id, result }) => {
                let js = match result {
                    Ok(v) => format!("window.__fhResolve && window.__fhResolve({id}, true, {});",
                                     serde_json::to_string(&v).unwrap_or_else(|_| "null".into())),
                    Err(e) => format!("window.__fhResolve && window.__fhResolve({id}, false, {});",
                                      serde_json::to_string(&e).unwrap_or_else(|_| "\"desktop bridge error\"".into())),
                };
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(ShellEvent::PageReady) => {
                page_ready = true;
                for (n, v) in queued.drain(..) {
                    eval_page_command(&webview, &n, &v);
                }
            }
            Event::UserEvent(ShellEvent::Menu { cmd, value }) => {
                match cmd.as_str() {
                    "new" | "settings" | "find" | "findtext" | "findnext" | "findprev" | "sidebar" => {
                        if page_ready { eval_page_command(&webview, &cmd, &None); }
                        else { queued.push((cmd.clone(), None)); }
                    }
                    "workbench" | "folder" | "session" => {
                        if cmd == "session" {
                            win.set_focus();
                            win.set_minimized(false);
                        }
                        if page_ready { eval_page_command(&webview, &cmd, &value); }
                        else { queued.push((cmd.clone(), value.clone())); }
                    }
                    "open-folder" => {
                        #[cfg(target_os = "linux")]
                        if let Some(path) = pick_folder_dialog(&win) {
                            shared.set_folder(Some(path.clone()));
                            let v = Some(path);
                            if page_ready { eval_page_command(&webview, "folder", &v); }
                            else { queued.push(("folder".into(), v)); }
                        }
                        #[cfg(not(target_os = "linux"))]
                        { let _ = &value; }
                    }
                    "load-url" => {
                        if let Some(u) = value.clone() {
                            page_ready = false;
                            queued.clear();
                            let _ = webview.load_url(&u);
                        }
                    }
                    "open-url" => {
                        if let Some(u) = value.clone() { open_external(&u); }
                    }
                    "restart-service" => {
                        let _ = webview.evaluate_script("window.__fhMenuRestart && window.__fhMenuRestart();");
                    }
                    "check-updates" => {
                        let proxy = loop_proxy.clone();
                        let shared2 = shared.clone();
                        std::thread::spawn(move || {
                            if !update_check_allowed(&shared2) {
                                let _ = proxy.send_event(ShellEvent::UpdateChecked {
                                    message: "Automatic update checks are off. Enable them in Help \u{2192} Automatic Update Checks.".to_string(),
                                    latest: None,
                                });
                                return;
                            }
                            let (val, latest) = check_updates_value();
                            if let Some((ref ver, ref u)) = latest {
                                let _ = proxy.send_event(ShellEvent::UpdateAvailable { version: ver.clone(), url: u.clone() });
                            }
                            let _ = proxy.send_event(ShellEvent::UpdateChecked {
                                message: val.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                latest,
                            });
                        });
                    }
                    "quit" | "close" => {
                        let size = win.inner_size();
                        let scale = win.scale_factor();
                        shared.set_size(size.width as f64 / scale, size.height as f64 / scale);
                        *control_flow = ControlFlow::Exit;
                    }
                    "reload" => { let _ = webview.reload(); }
                    "devtools" => {
                        if devtools_open { webview.close_devtools(); } else { webview.open_devtools(); }
                        devtools_open = !devtools_open;
                    }
                    "zoom-in" => { zoom = (zoom * 1.1).min(3.0); let _ = webview.zoom(zoom); }
                    "zoom-out" => { zoom = (zoom / 1.1).max(0.5); let _ = webview.zoom(zoom); }
                    "zoom-reset" => { zoom = 1.0; let _ = webview.zoom(zoom); }
                    "fullscreen" => {
                        is_fullscreen = !is_fullscreen;
                        win.set_fullscreen(if is_fullscreen {
                            Some(tao::window::Fullscreen::Borderless(None))
                        } else { None });
                    }
                    "minimize" => win.set_minimized(true),
                    "menu-toggle" => {
                        #[cfg(target_os = "linux")]
                        if let Some(mb) = &menubar {
                            let vis = mb.bar.is_visible();
                            if vis { mb.bar.hide(); } else { mb.bar.show(); }
                            shared.set_menu_visible(!vis);
                        }
                    }
                    "about" => {
                        #[cfg(target_os = "linux")]
                        info_dialog(&win, &about_text());
                        #[cfg(not(target_os = "linux"))]
                        {
                            let js = format!("window.__fhNotice && window.__fhNotice('Freehand Desktop', {}, 'Open repository', 'open-url', 'https://github.com/PaoXi/freehand-desktop');",
                                             js_str(&about_text()));
                            let _ = webview.evaluate_script(&js);
                        }
                    }
                    "edit-undo" | "edit-redo" | "edit-cut" | "edit-copy" | "edit-paste" | "edit-select-all" => {
                        let ec = match cmd.as_str() {
                            "edit-undo" => "undo", "edit-redo" => "redo", "edit-cut" => "cut",
                            "edit-copy" => "copy", "edit-paste" => "paste", _ => "selectAll",
                        };
                        let js = format!("document.execCommand('{ec}');");
                        let _ = webview.evaluate_script(&js);
                    }
                    "open-terminal" => {
                        if claim_terminal() { open_terminal_in(cwd_cache.dir_or_home()); }
                    }
                    _ => {}
                }
            }
            Event::UserEvent(ShellEvent::AudioSet(on)) => {
                shared.set_audio(on);
                #[cfg(target_os = "linux")]
                if let Some(mb) = &menubar {
                    audio_syncing.store(true, Ordering::SeqCst);
                    mb.audio_btn.set_active(on);
                    mb.audio_btn.set_label(if on { "Audio: On" } else { "Audio: Off" });
                    mb.audio_check.set_active(on);
                    audio_syncing.store(false, Ordering::SeqCst);
                }
                let js = format!("window.__fhVoiceSetEnabled && window.__fhVoiceSetEnabled({});",
                                 if on { "true" } else { "false" });
                let _ = webview.evaluate_script(&js);
                if !on && voice.is_ready() {
                    voice.ask(loop_proxy.clone(), serde_json::json!({"op": "stop"}));
                }
            }
            Event::UserEvent(ShellEvent::UpdateChecksSet(on)) => {
                shared.set_update_checks(on);
                #[cfg(target_os = "linux")]
                if let Some(mb) = &menubar {
                    audio_syncing.store(true, Ordering::SeqCst);
                    mb.update_check.set_active(on);
                    audio_syncing.store(false, Ordering::SeqCst);
                }
            }
            Event::UserEvent(ShellEvent::RebuildAccels) => {
                #[cfg(target_os = "linux")]
                if let Some(mb) = &mut menubar {
                    let gwin = win.gtk_window().upcast_ref::<gtk::Window>();
                    gwin.remove_accel_group(&mb.group);
                    mb.group = gtk::AccelGroup::new();
                    gwin.add_accel_group(&mb.group);
                    let sc = shared.shortcuts();
                    apply_accels(mb, &sc);
                }
            }
            Event::UserEvent(ShellEvent::Attention) => {
                win.request_user_attention(Some(UserAttentionType::Critical));
                win.set_title("\u{2022} Freehand");
            }
            Event::UserEvent(ShellEvent::FocusWindow) => {
                win.set_focus();
                win.set_minimized(false);
            }
            Event::UserEvent(ShellEvent::Notify { title, body, id }) => {
                if !focused {
                    let js = format!("window.__fhNotice && window.__fhNotice({}, {}, 'Open', 'session', {});",
                                     js_str(&title), js_str(&body), js_str(&id));
                    let _ = webview.evaluate_script(&js);
                    win.request_user_attention(Some(UserAttentionType::Critical));
                    win.set_title("\u{2022} Freehand");
                    let _ = Command::new("notify-send").arg("-a").arg("Freehand").arg(&title).arg(&body).spawn();
                }
            }
            Event::UserEvent(ShellEvent::PickFolder { id }) => {
                #[cfg(target_os = "linux")]
                {
                    let picked = pick_folder_dialog(&win);
                    if let Some(p) = &picked { shared.set_folder(Some(p.clone())); }
                    desk_resolve(&loop_proxy, id, Ok(serde_json::json!(picked)));
                }
                #[cfg(not(target_os = "linux"))]
                desk_resolve(&loop_proxy, id, Ok(serde_json::Value::Null));
            }
            Event::UserEvent(ShellEvent::SaveAs { id, name }) => {
                #[cfg(target_os = "linux")]
                {
                    let picked = save_as_dialog(&win, &name);
                    desk_resolve(&loop_proxy, id, Ok(serde_json::json!(picked)));
                }
                #[cfg(not(target_os = "linux"))]
                desk_resolve(&loop_proxy, id, Ok(serde_json::Value::Null));
            }
            Event::UserEvent(ShellEvent::LoadUrl { url, hash }) => {
                log(format!("loading service at {}", redacted(&url)));
                page_ready = false;
                queued.clear();
                let full = if hash.is_empty() { url.clone() }
                    else if hash.starts_with('#') { format!("{url}{hash}") }
                    else { format!("{url}#{hash}") };
                let _ = webview.load_url(&full);
            }
            Event::UserEvent(ShellEvent::ServiceChanged(new_url)) => {
                log(format!("service changed: {}", redacted(&new_url)));
                let _ = webview.evaluate_script("window.freehandStorage && window.freehandStorage.flush(true);");
                page_ready = false;
                queued.clear();
                let _ = webview.load_url(&new_url);
            }
            Event::UserEvent(ShellEvent::UpdateAvailable { version, url }) => {
                log(format!("update available: Freehand v{version}"));
                if let Ok(mut g) = update_url.lock() { *g = url; }
                #[cfg(target_os = "linux")]
                if let Some(mb) = &menubar { mb.update_btn.show(); }
            }
            Event::UserEvent(ShellEvent::UpdateChecked { message, latest }) => {
                #[cfg(target_os = "linux")]
                info_dialog(&win, &message);
                #[cfg(not(target_os = "linux"))]
                {
                    let close = latest.is_none();
                    let _ = close;
                    let js = format!("window.__fhNotice && window.__fhNotice('Updates', {}, 'Open release page', 'open-url', {});",
                                     js_str(&message),
                                     latest.as_ref().map(|(_, u)| js_str(u)).unwrap_or_else(|| "''".into()));
                    let _ = webview.evaluate_script(&js);
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                let size = win.inner_size();
                let scale = win.scale_factor();
                shared.set_size(size.width as f64 / scale, size.height as f64 / scale);
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent { event: WindowEvent::Focused(f), .. } => {
                focused = f;
                if f {
                    win.request_user_attention(None);
                    win.set_title(TITLE);
                }
            }
            // Native fallback when the page doesn't have focus (Ctrl+Shift+`).
            Event::WindowEvent { event: WindowEvent::ModifiersChanged(mods), .. } => {
                held_mods = mods;
            }
            Event::WindowEvent { event: WindowEvent::KeyboardInput { event, .. }, .. } => {
                let is_grave = matches!(&event.logical_key, Key::Character(c) if *c == "`" || *c == "~");
                if held_mods.control_key() && held_mods.shift_key() && is_grave {
                    if claim_terminal() { open_terminal_in(cwd_cache.dir_or_home()); }
                }
            }
            _ => {}
        }
    });
}
