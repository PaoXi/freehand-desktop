# Freehand Desktop (`freehand-desktop`)

A small native desktop shell for Freehand — the whole
Freehand web workbench in a real window, powered by Rust + WebKitGTK
(via [`wry`](https://github.com/tauri-apps/wry) and
[`tao`](https://github.com/tauri-apps/tao)).

Start it, and it either reuses your running Freehand daemon or starts one
(`freehand web --background --json`), then loads the local UI. Closing the
window never kills the shared daemon.

- **No telemetry, no analytics, no tracking** — see [PRIVACY.md](PRIVACY.md)
- ~950 KB release binary · ~250–380 MB RAM (mostly the webview process)
- Optional voice bridge (dictate / speak) when the local `freehand-voice`
  helper is installed; degrades gracefully when it isn't
- Linux is the tested platform. macOS/Windows builds are experimental
  (see below).

> This is an independent desktop shell for the Freehand workbench.
> Freehand itself is a separate program and must be installed separately.

---

## Official desktop app

Freehand ships its own desktop app — an Electron shell in the
[`desktop/`](https://github.com/microsoft/FreeHand/tree/main/desktop)
folder of the main repo, distributed as AppImage/deb/RPM (Linux x64) and
DMG/ZIP (macOS) with the CLI bundled, auto-updates, turn-ended
notifications, and draft recovery. **If you want the complete, supported
desktop experience, use that one.**

This Rust shell is an independent, lightweight alternative for people who
already have `freehand` installed and prefer a single ~950 KB binary on the
system WebKitGTK (e.g. minimal X11/window-manager setups) over a bundled
Electron runtime — at the cost of no bundled CLI, no installers, and no
automatic installation of updates (it can *check* for them, opt-in), and its
notifications are in-window cards where no OS notification daemon exists.
Both talk to the same local daemon and the same
`~/.freehand` sessions.

---

## Features

| Feature | Detail |
|---|---|
| Daemon reuse | Reads `~/.freehand/web.json`, probes `/api/ping`; only starts `freehand web --background` when nothing is alive |
| Token-safe | The daemon token is used locally only and redacted from all log output |
| Persistent profile | WebKit profile in `~/.local/share/freehand-shell/webkit/` (theme/local storage survive restarts) |
| Window memory | Size and shell settings saved to `~/.config/freehand-shell/state.json` on close (min 900×600) |
| Native menu bar | File / Edit / View / Window / Help with real GTK accelerators; `Ctrl+Shift+M` toggles it |
| Audio toggle | Prominent **Audio: On/Off** switch at the top-right of the menu bar (also a View-menu check item). Persisted; when off, voice IPC is refused before anything reaches the helper |
| Voice buttons | Chat-style in-page controls: a mic button in the composer bar (click to dictate, click again to stop) and a speaker button on every assistant message (click to hear it read aloud). Greyed out entirely when the master Audio toggle is off. Opt out: `FREEHAND_SHELL_AUDIO_UI=0` |
| Swarm dashboard | `Ctrl+Alt+D` (or View menu) opens a local observability overlay: which orchestrator sessions spawned which workers (linked by matching worker briefs in parent journals), live/stale/error states via session-lock probing, per-session model/effort/turns/tokens/cost/tools, pooled live totals, and a merged recent-events stream. Data comes from `~/.freehand/sessions/` files only (mtime-cached; ~60 ms scans) — no daemon polling, no network. Opt out: `FREEHAND_SHELL_DASHBOARD=0` |
| Quiet sidebar | Project session rows older than 48 hours are hidden (project blocks with nothing fresh collapse to their header; search still finds everything, the open/busy/unread sessions are never hidden). Exact timestamps come from session file mtimes. Opt out: `FREEHAND_SHELL_HIDEOLD=0` |
| Desktop bridge | Implements the page's `window.freehandDesktop` API — native folder & save-as dialogs (XDG portal / GTK), remappable shortcuts with validation, folder memory, service restart through the page's own confirm, draft-state WAL, in-window notification cards |
| Draft recovery | UI-state write-ahead log in `~/.config/freehand-shell/ui-recovery.json`, replayed to the daemon after (re)connect; acked entries are dropped, matching the official app's semantics |
| Update check | Opt-in (off by default): checks microsoft/FreeHand GitHub releases at most once a day and tells you if a newer Freehand exists; never downloads or installs anything. Kill switch: `FREEHAND_SHELL_NO_UPDATE_CHECK=1` |
| Single instance | A second launch exits quietly via an `flock` |
| Idle-CPU fix | Pauses the page's infinite CSS animations and disables the dma-buf renderer by default (WebKitGTK spins ~90% of a core on plain X11 otherwise — measured) |
| Idle-cost trims | Coalesces MutationObserver callbacks, stretches the page's 3 s overview poll to 6 s, gates the 1 s tick to live turns, and runs short intervals at quarter rate while unfocused (opt out: `FREEHAND_SHELL_PERF=0`) |
| Fallback page | If the daemon can't start, an inline page explains it and offers Retry |
| External links | `http(s)` links open in your system browser |

### Keyboard shortcuts

| Key | Action |
|---|---|
| `Ctrl+Shift+`` ` | Open a terminal (kitty → xterm → foot → alacritty) in the active project folder |
| Menu accelerators | `Ctrl+O` open folder, `Ctrl+R` reload, `F11` fullscreen, `F12` devtools, `Ctrl+`/`-`/`0` zoom, plus the page's remappable workbench shortcuts (defaults `Ctrl+N/K/,/B/J`, `Alt+1/2/4/5`, `Ctrl+Alt+B`) — all shown in the menus |
| `Ctrl+Space` | Dictate a message (voice helper required; in-page recorder with `pw-record` fallback) |
| `Alt+S` | Speak the last answer (voice helper required) |
| `Ctrl+Alt+D` | Toggle the swarm dashboard overlay |
| `Esc` | Stop speech |
| `Ctrl+R` | Reload the page |
| `F12` | Open the web inspector (devtools) |
| `Ctrl+Shift+Q` | Quit (menu File → Quit also binds `Ctrl+Q`) |

Shortcuts are captured both natively and from inside the page, so they work
whether or not the web content has focus.

---

## Prerequisites

1. **Freehand** — install it first and run it (or let this shell start it):
   ```bash
   freehand web            # or: freehand web --background
   ```
2. **Rust** — via [rustup](https://rustup.rs) (recommended, edition 2024
   needs a recent toolchain):
   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   ```
3. **System WebKitGTK development files** — see your distro below.
4. `curl`, and optionally `kitty` (terminal shortcut) and a browser
   (`xdg-open` on Linux).

---

## Install — Linux

### Arch Linux (tested)

```bash
sudo pacman -S --needed base-devel pkgconf webkit2gtk-4.1 curl kitty
# kitty is optional — any of kitty/xterm/foot/alacritty works

git clone https://github.com/PaoXi/freehand-desktop.git
cd freehand-desktop
cargo build --release
sudo install -m755 target/release/freehand-shell /usr/local/bin/freehand-desktop
# or without sudo:
# install -m755 target/release/freehand-shell ~/.local/bin/freehand-desktop
```

Optional desktop entry (shows “Freehand” in your launcher/menu):

```bash
mkdir -p ~/.local/share/applications ~/.local/share/icons/hicolor/scalable/apps
cp packaging/freehand-desktop.desktop ~/.local/share/applications/
cp packaging/freehand-desktop.svg     ~/.local/share/icons/hicolor/scalable/apps/
update-desktop-database ~/.local/share/applications || true
```

### Ubuntu 24.04+ / Debian 13 “trixie”

Ubuntu 24.04 (noble) and newer, and Debian 13, ship WebKitGTK 4.1:

```bash
sudo apt update
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev \
                 libgtk-3-dev libsoup-3.0-dev curl kitty   # kitty optional

git clone https://github.com/PaoXi/freehand-desktop.git
cd freehand-desktop
cargo build --release
install -m755 target/release/freehand-shell ~/.local/bin/freehand-desktop
```

> **Debian 12 “bookworm”:** it only ships WebKitGTK 4.0 development files,
> which `wry` cannot use. Upgrade to Debian 13, or use a newer container/VM.
>
> If your distro's `cargo` package is too old (`edition 2024` errors),
> install Rust with rustup (see Prerequisites) instead of `apt install cargo`.

Desktop entry: same as Arch above.

### Fedora (bonus)

```bash
sudo dnf install gcc pkgconf-pkg-config webkit2gtk4.1-devel gtk3-devel \
                 libsoup3-devel curl kitty
```

---

## Install — macOS / Windows (experimental, untested)

The code has `wry` backends for both (WKWebView on macOS, WebView2 on
Windows), but **only Linux is tested**. Expect rough edges: the terminal
shortcut and external-link handling call Linux tools (`kitty`, `xdg-open`),
and the voice bridge is Linux/PipeWire-only.

### macOS

```bash
xcode-select --install          # provides the compiler toolchain
# install Rust via rustup (see Prerequisites)
git clone https://github.com/PaoXi/freehand-desktop.git
cd freehand-desktop
cargo build --release
cp target/release/freehand-shell /usr/local/bin/freehand-desktop
freehand-desktop
```

A `Freehand.app` bundle is not provided yet — contributions welcome.

### Windows

1. Install the **Microsoft Edge WebView2 Runtime** (included with Windows 11;
   [download](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)
   for older versions).
2. Install Rust via `rustup-init.exe` from <https://rustup.rs> (MSVC toolchain).
3. In a terminal:

   ```bat
   git clone https://github.com/PaoXi/freehand-desktop.git
   cd freehand-desktop
   cargo build --release
   copy target\release\freehand-shell.exe %USERPROFILE%\.cargo\bin\freehand-desktop.exe
   freehand-desktop
   ```

---

## Run

```bash
freehand-desktop            # start (or reuse) the daemon and open the window
freehand-desktop --smoke    # print SMOKE_OK + daemon URL (token redacted), then keep running
freehand-desktop --url http://127.0.0.1:PORT/?token=...   # explicit URL
```

On Linux you can also launch **“Freehand”** from rofi/dmenu/your app grid
after installing the desktop entry above.

### Environment variables

| Variable | Effect |
|---|---|
| `FREEHAND_SHELL_CALM=0` | Don't pause the page's infinite CSS animations |
| `FREEHAND_SHELL_DMABUF=1` | Re-enable WebKitGTK's dma-buf renderer (default off; spins on plain X11) |
| `FREEHAND_SHELL_PROBE=1` | Diagnostic: log rAF/mutation/animation counts over IPC |
| `FREEHAND_SHELL_NO_UPDATE_CHECK=1` | Permanently disable update checks (clears the persisted setting at startup; manual checks are refused too) |
| `FREEHAND_SHELL_PERF=0` | Disable the idle-cost trims (interval/observer wrappers) |
| `FREEHAND_SHELL_AUDIO_UI=0` | Hide the in-page mic/speaker buttons |
| `FREEHAND_SHELL_DASHBOARD=0` | Disable the swarm dashboard overlay and its file scanner |
| `FREEHAND_SHELL_HIDEOLD=0` | Don't hide >48h-old project session rows |
| `FREEHAND_SHELL_VOICE_TEST=status` | Self-test: send one voice-helper request and print the reply |
| `WEBKIT_DISABLE_DMABUF_RENDERER=1` | Same as the dmabuf default, settable externally |

### Files it uses

| Path | Purpose |
|---|---|
| `~/.freehand/web.json` | Read (daemon URL/token); never modified |
| `~/.config/freehand-shell/state.json` | Window size, audio toggle, shortcuts, update-check settings |
| `~/.config/freehand-shell/ui-recovery.json` | UI-state write-ahead log (drafts), replayed to the daemon and cleared on ack |
| `~/.local/share/freehand-shell/webkit/` | Persistent web profile |
| `~/.cache/freehand-shell.lock` | Single-instance lock |

Delete those directories to fully reset the shell.

---

## Build from source

```bash
git clone https://github.com/PaoXi/freehand-desktop.git
cd freehand-desktop
cargo build --release     # ~1–2 min cold, ~15 s incremental
./target/release/freehand-shell --smoke
```

Release profile is tuned small (`opt-level = "z"`, LTO, stripped,
`panic = "abort"`) — the binary is roughly 950 KB.

Common build failure: ``pkg-config`` can't find `webkit2gtk-4.1` /
`javascriptcoregtk-4.1`. That means the WebKitGTK *-dev* package for your
distro (see above) is missing — the runtime library alone is not enough.

A `MESA-EGL: warning: DRI3 error` line on X11 without DRI3 is harmless; it
is one reason the dma-buf renderer defaults to off.

---

## Voice (optional)

Dictation/speech uses a separate local helper,
`~/.local/share/freehand-voice/shell_voice.py`. Without it, the shortcuts
simply report “voice helper not found” and everything else works normally.

---

## Uninstall

```bash
rm -f ~/.local/bin/freehand-desktop /usr/local/bin/freehand-desktop
rm -rf ~/.config/freehand-shell ~/.local/share/freehand-shell ~/.cache/freehand-shell.lock
rm -f ~/.local/share/applications/freehand-desktop.desktop
rm -f ~/.local/share/icons/hicolor/scalable/apps/freehand-desktop.svg
```

Your Freehand daemon and sessions (`~/.freehand/`) are untouched.

---

## Troubleshooting

- **Window opens but page is blank / “did not start”** — the daemon could
  not start. Run `freehand web --background --json` manually and check it
  prints a URL, then press Retry.
- **“another instance is running”** — correct behaviour; focus the existing
  window. Delete `~/.cache/freehand-shell.lock` only if no window exists.
- **High CPU while idle** — update to a current build (calm mode + dmabuf
  off), or set `FREEHAND_SHELL_DMABUF=1`/`FREEHAND_SHELL_CALM=0` to compare.
- **`cargo build` fails on `webkit2gtk-4.1.pc`** — install the dev package
  listed for your distro above.

## Privacy

No telemetry and no analytics. Network traffic is limited to your local
Freehand daemon (`127.0.0.1`) plus an opt-in, off-by-default update check
against the GitHub releases API (see Privacy). Details: [PRIVACY.md](PRIVACY.md).

## License

MIT — see [LICENSE](LICENSE). This shell is not affiliated with the
Freehand project; Freehand is distributed separately under its own license.

## Acknowledgements

Built with [`tao`](https://github.com/tauri-apps/tao) and
[`wry`](https://github.com/tauri-apps/wry) (WebKitGTK on Linux, WKWebView on
macOS, WebView2 on Windows).
