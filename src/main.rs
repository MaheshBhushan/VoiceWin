//! VoiceWin: press a key, speak, and the words are pasted into the focused window.
//!
//! The main process is a small tray program. The settings window runs as a
//! child process, so its GUI toolkit occupies no memory while it is closed.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod audio;
mod deepgram;
mod groq;
mod hotkey;
mod keys;
mod orchestrator;
mod overlay;
mod platform;
mod settings;
mod settings_window;

use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use orchestrator::{Command, Endpoints, Event, Events, Orchestrator, Phase};
use overlay::Overlay;
use platform::{Paster, Shell};
use settings::Settings;

/// Requests from the tray, the control socket and the settings window.
#[derive(Debug)]
pub enum Action {
    Toggle,
    ShowSettings,
    Reload,
    Quit,
    Status(Option<Phase>, String),
}

fn main() -> ExitCode {
    install_crypto_provider();

    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--toggle") => {
            return match platform::toggle_running() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => {
                    eprintln!("voicewin is not running.");
                    ExitCode::FAILURE
                }
            };
        }
        Some(settings_window::FLAG) => return settings_window::run(),
        Some("--version") => {
            println!("voicewin {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("unknown argument: {other}\nusage: voicewin [--toggle | --version]");
            return ExitCode::FAILURE;
        }
    }
    if platform::already_running() {
        eprintln!("voicewin is already running.");
        return ExitCode::FAILURE;
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    match runtime {
        Ok(runtime) => {
            runtime.block_on(run());
            // An unanswered HTTP request must not delay the exit.
            runtime.shutdown_background();
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("cannot start: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Both the WebSocket and the HTTP client use the process-wide provider.
#[allow(deprecated)] // rustls prefers aws-lc for post-quantum keys; ring is smaller and simpler to build.
fn install_crypto_provider() {
    _ = rustls::crypto::ring::default_provider().install_default();
}

async fn run() {
    let settings = Settings::load();
    let (commands, command_queue) = unbounded_channel();
    let (actions, mut action_queue) = unbounded_channel();
    let target = Arc::new(hotkey::Target::default());
    let overlay = Arc::new(Overlay::start(&settings));

    let events: Events = {
        let (overlay, actions) = (overlay.clone(), actions.clone());
        Arc::new(move |event| {
            overlay.event(&event);
            match event {
                Event::Status(phase, text) => _ = actions.send(Action::Status(Some(phase), text)),
                Event::Note(text) => _ = actions.send(Action::Status(None, text)),
                _ => {}
            }
        })
    };
    let paster = Paster::new(&settings.linux_paste_shortcut, events.clone());
    let start_minimized = settings.start_minimized;
    let orchestrator = Orchestrator::new(
        settings,
        Settings::load,
        target.clone(),
        command_queue,
        events,
        paster,
        Endpoints::default(),
    );
    let mut sessions = tokio::spawn(orchestrator.run());
    let shell = Shell::start(target, commands.clone(), actions.clone());

    let mut window: Option<SettingsWindow> = None;
    if !start_minimized {
        _ = actions.send(Action::ShowSettings);
    }
    let mut phase = Phase::Idle;
    let terminated = terminated();
    tokio::pin!(terminated);
    loop {
        let action = tokio::select! {
            action = action_queue.recv() => action.unwrap_or(Action::Quit),
            () = &mut terminated => Action::Quit,
            _ = &mut sessions => return,
        };
        match action {
            Action::Toggle => _ = commands.send(Command::Toggle),
            Action::Reload => {
                overlay.configure(&Settings::load());
                _ = commands.send(Command::Reload);
            }
            Action::ShowSettings => {
                let shown = match &mut window {
                    Some(window) => window.send("focus").await,
                    None => false,
                };
                if !shown {
                    window = SettingsWindow::open(actions.clone())
                        .inspect_err(|e| eprintln!("cannot open the settings window: {e}"))
                        .ok();
                }
            }
            Action::Status(new_phase, text) => {
                phase = new_phase.unwrap_or(phase);
                shell.set_status(phase, &text);
                if let Some(open) = &mut window {
                    let text = text.replace(['\n', '\r'], " ");
                    if !open.send(&format!("{} {text}", phase as u8)).await {
                        window = None;
                    }
                }
            }
            Action::Quit => {
                _ = commands.send(Command::Quit);
                // Gives a paste in progress time to finish.
                _ = tokio::time::timeout(Duration::from_secs(3), &mut sessions).await;
                return;
            }
        }
    }
}

/// The settings window's process. Lines on its input carry the status; it
/// writes `reload` after saving, and exits when its input closes.
struct SettingsWindow {
    _process: Child,
    input: ChildStdin,
}

impl SettingsWindow {
    fn open(actions: UnboundedSender<Action>) -> std::io::Result<Self> {
        let mut process = tokio::process::Command::new(std::env::current_exe()?)
            .arg(settings_window::FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let (Some(input), Some(output)) = (process.stdin.take(), process.stdout.take()) else {
            return Err(std::io::Error::other("no pipe to the settings window"));
        };
        tokio::spawn(async move {
            let mut lines = BufReader::new(output).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line == "reload" {
                    _ = actions.send(Action::Reload);
                }
            }
        });
        Ok(Self { _process: process, input })
    }

    /// Returns false if the window is closed.
    async fn send(&mut self, line: &str) -> bool {
        self.input.write_all(format!("{line}\n").as_bytes()).await.is_ok()
    }
}

#[cfg(unix)]
async fn terminated() {
    use tokio::signal::unix::{SignalKind, signal};
    match (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
        (Ok(mut terminate), Ok(mut interrupt)) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        }
        _ => std::future::pending().await,
    }
}

#[cfg(windows)]
async fn terminated() {
    std::future::pending().await
}

/// The application logo with a status dot in the bottom-right corner.
pub fn tray_icon(phase: Phase) -> tiny_skia::Pixmap {
    use tiny_skia::{Color, FillRule, Paint, PathBuilder, Transform};
    let mut icon = logo();
    let size = icon.width() as f32 / 256.0;
    let center = (256.0 - 72.0 / 2.0 - 8.0) * size;
    let dot = match phase {
        Phase::Idle => Color::from_rgba8(50, 205, 50, 255),
        Phase::Recording => Color::from_rgba8(255, 0, 0, 255),
        Phase::Processing => Color::from_rgba8(255, 165, 0, 255),
    };
    for (radius, color) in [(42.0, Color::from_rgba8(0, 0, 0, 200)), (36.0, dot)] {
        if let Some(circle) = PathBuilder::from_circle(center, center, radius * size) {
            let mut paint = Paint::default();
            paint.set_color(color);
            icon.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
    icon
}

pub fn logo() -> tiny_skia::Pixmap {
    tiny_skia::Pixmap::decode_png(include_bytes!("../assets/tray.png")).expect("the bundled logo is a valid PNG")
}
