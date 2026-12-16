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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::io::Write;
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::keyboard::{Key, ModifiersState};
use tao::window::WindowBuilder;

#[cfg(target_os = "linux")]
use tao::platform::unix::{WindowBuilderExtUnix, WindowExtUnix};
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
    let fallback = (1400.0, 900.0);
    let text = match std::fs::read_to_string(state_path()) { Ok(t) => t, Err(_) => return fallback };
    let v: serde_json::Value = match serde_json::from_str(&text) { Ok(v) => v, Err(_) => return fallback };
    let w = v.get("width").and_then(|x| x.as_f64()).unwrap_or(fallback.0);
    let h = v.get("height").and_then(|x| x.as_f64()).unwrap_or(fallback.1);
    (w.max(MIN_W), h.max(MIN_H))
}

fn save_size(w: f64, h: f64) {
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = format!("{{\"width\":{},\"height\":{}}}\n", w.round(), h.round());
    let _ = std::fs::write(path, body);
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
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', calmAll);
  else calmAll();
  window.addEventListener('load', function () { calmAll(); setTimeout(calmAll, 500); });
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

fn open_terminal_in(dir: String) {
    for term in ["kitty", "xterm", "foot", "alacritty"] {
        if Command::new(term).arg("--directory").arg(&dir).spawn().is_ok() {
            return;
        }
    }
    let _ = Command::new("xdg-open").arg(&dir).spawn();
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

    fn script() -> PathBuf { home().join(VOICE_ROOT).join(VOICE_SCRIPT) }
    fn root() -> PathBuf { home().join(VOICE_ROOT) }

    /// Start the helper once and keep it warm (whisper + piper stay loaded between requests).
    fn ensure(&self, proxy: tao::event_loop::EventLoopProxy<VoiceEvent>) {
        if self.ready.load(Ordering::SeqCst) { return; }
        let mut slot = match self.child.lock() { Ok(g) => g, Err(p) => p.into_inner() };
        if slot.is_some() { return; }
        let script = Self::script();
        let py = Self::root().join(".venv/bin/python");
        let py = if py.is_file() { py } else { PathBuf::from("python3") };
        if !script.is_file() {
            let _ = proxy.send_event(VoiceEvent::Gone("voice helper not found (optional feature)".into()));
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
                                Ok(v) => { let _ = proxy2.send_event(VoiceEvent::Reply(v)); }
                                Err(_) => { let _ = proxy2.send_event(VoiceEvent::Gone(format!("voice helper: {line}"))); }
                            }
                        }
                    }
                });
            }
            Err(e) => { let _ = proxy.send_event(VoiceEvent::Gone("could not start voice helper".into())); }
        }
    }

    /// Send one request line; start the helper when needed.
    fn ask(&self, proxy: tao::event_loop::EventLoopProxy<VoiceEvent>, req: serde_json::Value) {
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
            let _ = proxy.send_event(VoiceEvent::Gone("voice helper stopped".into()));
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

    // Persistent web profile (~/.local/share/freehand-shell/webkit) so localStorage/theme survive restarts.
    let data_dir = home().join(".local/share/freehand-shell/webkit");
    let _ = std::fs::create_dir_all(&data_dir);

    let event_loop = EventLoopBuilder::<VoiceEvent>::with_user_event().build();
    let voice = Arc::new(Voice::new());
    let voice_proxy = event_loop.create_proxy();
    let event_loop_proxy = event_loop.create_proxy();
    let (w, h) = load_size();
    let window = match WindowBuilder::new()
        .with_title(TITLE)
        .with_inner_size(LogicalSize::new(w, h))
        .with_min_inner_size(LogicalSize::new(MIN_W, MIN_H))
        .with_default_vbox(false)
        .build(&event_loop)
    {
        Ok(win) => win,
        Err(e) => { eprintln!("[freehand-shell] could not create window: {e}"); std::process::exit(1) }
    };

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
    let probe = std::env::var("FREEHAND_SHELL_PROBE").map(|v| v != "0").unwrap_or(false);
    let probe_js = if probe { PROBE_JS } else { "" };
    let voice_handler = voice.clone();
    let voice_handler_proxy = voice_proxy.clone();
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_initialization_script(INIT_JS)
        .with_initialization_script(calm_js)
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
            else if let Some(info) = body.strip_prefix("probe:") {
                eprintln!("[freehand-shell] probe {info}");
            }
            else if let Some(rest) = body.strip_prefix("voice:") {
                let (op, payload) = match rest.split_once(':') {
                    Some((o, p)) => (o, p.trim()),
                    None => (rest.trim(), ""),
                };
                match op {
                    "stop" => voice_handler.ask(voice_handler_proxy.clone(), serde_json::json!({"op": "stop"})),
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
                }
            }
            else if let Some(href) = body.strip_prefix("open:") {
                let _ = Command::new("xdg-open").arg(href).spawn();
            }
        });

    #[cfg(target_os = "linux")]
    let webview = if url.is_empty() {
        builder.with_html(fallback_html("Could not start `freehand web`.")).build_gtk(window.gtk_window()).unwrap()
    } else {
        builder.with_url(&url).build_gtk(window.gtk_window()).unwrap()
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
    let mut held_mods = ModifiersState::empty();
    event_loop.run(move |event, _, control_flow| {
        let _keep = &webview;
        *control_flow = ControlFlow::Wait;

        if retry_flag.swap(false, Ordering::SeqCst) {
            if let Ok(u) = ensure_daemon() { let _ = webview.load_url(&u); }
        }
        if term_flag.swap(false, Ordering::SeqCst) {
            open_terminal_in(active_project_dir().unwrap_or_else(|| home().display().to_string()));
        }
        if reload_flag.swap(false, Ordering::SeqCst) { let _ = webview.reload(); }
        if devtools_flag.swap(false, Ordering::SeqCst) { webview.open_devtools(); }
        if quit_flag.swap(false, Ordering::SeqCst) {
            let size = win.inner_size();
            let scale = win.scale_factor();
            save_size(size.width as f64 / scale, size.height as f64 / scale);
            *control_flow = ControlFlow::Exit;
        }

        match event {
            Event::UserEvent(VoiceEvent::Reply(v)) => {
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
            Event::UserEvent(VoiceEvent::Gone(msg)) => {
                eprintln!("[freehand-shell] voice: {msg}");
                let json = serde_json::to_string(&serde_json::json!({"op": "error", "error": msg})).unwrap_or_default();
                let js = format!("window.__fhVoiceStatus && window.__fhVoiceStatus(''); window.__fhVoiceReply && window.__fhVoiceReply({json});");
                let _ = webview.evaluate_script(&js);
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                let size = win.inner_size();
                let scale = win.scale_factor();
                save_size(size.width as f64 / scale, size.height as f64 / scale);
                *control_flow = ControlFlow::Exit;
            }
            // Native fallback when the page doesn't have focus (Ctrl+Shift+`).
            Event::WindowEvent { event: WindowEvent::ModifiersChanged(mods), .. } => {
                held_mods = mods;
            }
            Event::WindowEvent { event: WindowEvent::KeyboardInput { event, .. }, .. } => {
                let is_grave = matches!(&event.logical_key, Key::Character(c) if *c == "`" || *c == "~");
                if held_mods.control_key() && held_mods.shift_key() && is_grave {
                    open_terminal_in(active_project_dir().unwrap_or_else(|| home().display().to_string()));
                }
            }
            _ => {}
        }
    });
}
