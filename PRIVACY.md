# Privacy

`freehand-desktop` (Freehand Shell) has **no telemetry and no analytics**.
It contains no code that sends usage data, identifiers, or content anywhere.

- The only network traffic the shell itself makes is to your local Freehand
  daemon on `127.0.0.1` (to load its web UI and to ask which project folder
  is active when you press the terminal shortcut).
- Your Freehand daemon token is read from `~/.freehand/web.json` locally and
  is never logged (log lines redact URLs) and never sent anywhere except
  back to that local daemon.
- State kept on disk, all deletable:
  - `~/.config/freehand-shell/state.json` — window size
  - `~/.local/share/freehand-shell/webkit/` — the web profile (cookies/local storage for the local UI)
  - `~/.cache/freehand-shell.lock` — single-instance lock
- The optional voice bridge talks only to a local helper under
  `~/.local/share/freehand-voice/` if you have that installed; the shell
  degrades gracefully when it is absent.

Builds are reproducible from source. If you fork and add telemetry yourself,
that is your fork's privacy policy to document.
