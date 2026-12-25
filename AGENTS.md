# VoiceWin

Speech-to-text dictation in the tray, for Linux and Windows.

## Commands

```bash
cargo test                    # local fakes only: no microphone, clipboard, keys or network
cargo clippy --all-targets
./install-linux.sh            # release build, installed to ~/.local
```

Property tests use `tear-pbt`. `PBT_MAX_RUNS=1000 cargo test NAME` searches longer, and a failure prints the `PBT_REPLAY` command that repeats it.

`cargo-zigbuild` with `--target x86_64-pc-windows-gnu` builds the Windows version on Linux.

## Layout

| Path | Contents |
|---|---|
| `src/main.rs` | Process setup; routes actions between tray, sessions, overlay and settings window |
| `src/orchestrator.rs` | One recording session from hotkey to paste, and its end-to-end tests |
| `src/deepgram.rs`, `src/groq.rs` | API clients |
| `src/hotkey.rs` | Hold, toggle and hybrid state machine |
| `src/overlay.rs` | Overlay thread and software rendering |
| `src/settings_window.rs` | Settings window (egui) |
| `src/platform/{linux,windows}/` | Capture, paste, sounds, tray, hotkey listener, overlay window |

Both platform modules export the same names. Code outside `src/platform` must not depend on the operating system.

## Design

- The main process runs one single-threaded tokio runtime. A session is one async function, so its state lives in local variables and needs no locks.
- Only blocking work gets its own thread: the key listener, the overlay, HTTP requests, and the Windows message loop, microphone and paste queue.
- The settings window is a child process (`--settings-window`), so the GUI toolkit uses no memory while the window is closed. Status lines go to its standard input; it prints `reload` after saving.
- A press during processing starts the microphone at once. The recording waits in `Orchestrator::waiting`, and `next_gesture` reads its audio until its session begins. Only the newest recording can be live.
- Futures in `select!` branches must be cancel-safe: `Capture::read`, `Stream::next` and `Orchestrator::next_gesture`.

## Rules that are easy to break

- Paste only confirmed text. Flux can revise `EagerEndOfTurn`, and sends no `EndOfTurn` for the turn that is open at `CloseStream`.
- Never type the paste shortcut before the clipboard is verified. It would paste old text.
- Keep the JSON names in `settings.json`; existing installations use them. Hotkeys are Windows virtual-key codes on every platform.
- `parecord` needs `--latency-msec`; its default delays the first audio by about 2 s.
- In hold mode a modifier used as the hotkey is still down while live phrases are pasted. Toggle mode avoids that.
