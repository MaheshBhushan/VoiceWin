![Rust](https://img.shields.io/badge/Rust-000000?style=flat&logo=rust&logoColor=white)

<p align="center">
  <img src="assets/icon.png" alt="VoiceWin" width="128" height="128">
</p>

<h1 align="center">VoiceWin</h1>

<p align="center">
  <strong>Speech-to-text dictation for Linux and Windows, written in Rust</strong><br>
  Press a key, speak, release. The words are pasted into the focused window.
</p>

---

## Features

- **Global hotkey** (Right Alt by default) in hold, toggle or hybrid mode, with custom key combinations
- **Live streaming** through Deepgram: each confirmed phrase is pasted while you speak
- **Batch transcription** through Groq Whisper or Deepgram Nova-3
- **Recording overlay** with a level meter, a REC/LIVE indicator and the live transcript
- **AI enhancement** of batch transcripts through a Groq LLM, with your own prompt
- **20 languages** and automatic detection
- **Tray icon** that shows the state: ready (green), recording (red), processing (orange)

## Install on Linux

Building needs [Rust](https://rustup.rs) 1.88 or newer and a C compiler.

```bash
./install-linux.sh
```

This builds VoiceWin, installs it to `~/.local/bin` and adds it to the application launcher.

**Runtime dependencies** (Arch package names):

| Package | Purpose |
|---|---|
| `pipewire-pulse` | Microphone capture (`parecord`, `pactl`) |
| `wl-clipboard` | Clipboard |
| `ydotool` or `wtype` | Paste keystroke; `wtype` does not work on KDE |
| `mpv` or `ffmpeg` | Optional start and stop sounds |

**Hotkey access.** The hotkey is read from `/dev/input`, which works on X11 and Wayland and needs membership in the `input` group:

```bash
sudo usermod -aG input $USER   # then log out and back in
```

Without it, click the tray icon or bind a desktop shortcut to `voicewin --toggle`.

## Build on Windows

```powershell
cargo build --release
```

The program is `target\release\voicewin.exe`.

## Setup

1. Get an API key from [Deepgram](https://console.deepgram.com) or [Groq](https://console.groq.com).
2. Open **Show Settings** from the tray menu, enter the key and choose the provider.
3. Press the hotkey and speak.

### Hotkey modes

| Mode | Behaviour |
|---|---|
| Hold to Record | Records while the key is down |
| Tap to Toggle | One tap starts, the next tap stops |
| Hybrid | A press of 250 ms or longer acts as hold, a shorter one as toggle |

### Providers

| Provider | Models | Text appears |
|---|---|---|
| Deepgram Streaming | Flux English (default), Flux Multilingual, Nova-3 | While you speak |
| Deepgram | Nova-3 | After you stop |
| Groq | Whisper Large v3, v3 Turbo, Distil | After you stop |

Streaming starts recording at once and buffers audio until the connection is open, so the first words are kept. It stops by itself after a configurable time without speech. AI enhancement applies to batch transcripts only, because it would delay and reorder live phrases.

### Deepgram region

Text arrives sooner from a nearby server. In Europe, set `"DeepgramHost": "api.eu.deepgram.com"` in `settings.json` and restart VoiceWin. The default is `api.deepgram.com`. The API key and the price are the same for both.

### Custom words

List the names and terms that Deepgram gets wrong under **Custom Words**, one per line. VoiceWin sends them with every Deepgram request, for all models. Deepgram accepts up to 100 words or phrases with 500 tokens in total, and recommends the 20 to 50 most important ones. Leave out common words. Groq does not use the list.

### Paste shortcut (Linux)

Choose the shortcut that the target application accepts: **Ctrl+Shift+V** for terminals (default), **Ctrl+V** for desktop applications, or **Shift+Insert**. VoiceWin reads the clipboard back before it types the shortcut, and does not paste if the clipboard holds something else. The transcript then stays on the clipboard and the status shows the reason.

VoiceWin uses a running `ydotoold`, or starts a private one if `/dev/uinput` is writable.

## Files

- Settings: `~/.config/VoiceWin/settings.json`, or `%APPDATA%\VoiceWin\settings.json` on Windows. The API keys are stored in plain text.
- Log: standard error, which is the user journal for launcher starts (`journalctl --user`).

## Development

```bash
cargo test
cargo clippy --all-targets
```

The tests replace every helper program and API server with local fakes. They record no audio, type no keys and contact no service. See [AGENTS.md](AGENTS.md) for the code layout.

## License

MIT
