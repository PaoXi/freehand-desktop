# Privacy

`freehand-desktop` (Freehand Shell) has **no telemetry and no analytics**.
It contains no code that sends usage data, identifiers, or content anywhere.

- The shell's network traffic is to your local Freehand daemon on
  `127.0.0.1` (to load its web UI and to ask which project folder is active
  when you press the terminal shortcut) — plus, **only if you enable it**,
  an update check: at most once a day it queries the GitHub API
  (`api.github.com/repos/microsoft/FreeHand/releases`) to compare your
  Freehand version with the latest release. That request carries no
  identifiers from this app and installs nothing; disable it any time in
  Help → Automatic Update Checks, or permanently with
  `FREEHAND_SHELL_NO_UPDATE_CHECK=1`. It is off by default.
- The swarm dashboard and the >48h sidebar filter work with files under
  `~/.freehand/sessions/` on this machine and display results in the window
  only; they make no network requests:
  - the >48h filter uses file modification times only (stat);
  - the dashboard reads session metadata (`session.json`, `config.json`
    model/effort fields, `.state/meta.json` token/cost counters), the tail
    of each worker session's `task.md` (its brief text, used to label the
    worker and to find its parent), and `log/journal.jsonl` — but only
    `tool_call` records are searched for the brief probe, and the events
    panel shows tool names with clipped (at most 90 chars) tool-call argument
    text from live sessions.
  - `transcript.json` and `messages.json` are never opened by the shell.
- Your Freehand daemon token is read from `~/.freehand/web.json` locally and
  is never logged (log lines redact URLs) and never sent anywhere except
  back to that local daemon.
- State kept on disk, all deletable:
  - `~/.config/freehand-shell/state.json` — window size, audio toggle, shortcuts, update-check settings
  - `~/.config/freehand-shell/ui-recovery.json` — write-ahead log of page UI state (drafts), replayed to your local daemon and cleared on ack
  - `~/.local/share/freehand-shell/webkit/` — the web profile (cookies/local storage for the local UI)
  - `~/.cache/freehand-shell.lock` — single-instance lock
- The optional voice bridge talks only to a local helper under
  `~/.local/share/freehand-voice/` if you have that installed; the shell
  degrades gracefully when it is absent.

Builds are reproducible from source. If you fork and add telemetry yourself,
that is your fork's privacy policy to document.
