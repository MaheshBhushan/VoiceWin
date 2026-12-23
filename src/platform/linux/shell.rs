//! The tray icon, the global hotkey and the control socket.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ksni::TrayMethods;
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::Keyboards;
use crate::Action;
use crate::hotkey::Target;
use crate::keys;
use crate::orchestrator::{Command, Phase};

pub(super) fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| "/tmp".into(), PathBuf::from)
}

fn control_socket() -> PathBuf {
    runtime_dir().join("voicewin.sock")
}

pub fn already_running() -> bool {
    UnixStream::connect(control_socket()).is_ok()
}

/// Starts or stops a recording in the running instance.
pub fn toggle_running() -> std::io::Result<()> {
    UnixStream::connect(control_socket())?.write_all(b"toggle")
}

pub struct Shell {
    status: UnboundedSender<(Phase, String)>,
}

impl Shell {
    pub fn start(target: Arc<Target>, commands: UnboundedSender<Command>, actions: UnboundedSender<Action>) -> Self {
        listen_for_hotkey(target, commands);
        if let Err(e) = serve_control_socket(actions.clone()) {
            eprintln!("cannot open {}: {e}; `voicewin --toggle` will not work", control_socket().display());
        }

        let (status, mut updates) = unbounded_channel::<(Phase, String)>();
        tokio::spawn(async move {
            let tray = Tray {
                icons: [Phase::Idle, Phase::Recording, Phase::Processing].map(icon),
                phase: Phase::Idle,
                text: "Ready".into(),
                actions,
            };
            // The panel may start after this program.
            let tray = match tray.assume_sni_available(true).spawn().await {
                Ok(tray) => tray,
                Err(e) => return eprintln!("no tray icon: {e}"),
            };
            while let Some((phase, text)) = updates.recv().await {
                tray.update(|tray| (tray.phase, tray.text) = (phase, text)).await;
            }
        });
        Self { status }
    }

    pub fn set_status(&self, phase: Phase, text: &str) {
        _ = self.status.send((phase, text.into()));
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        _ = std::fs::remove_file(control_socket());
    }
}

fn listen_for_hotkey(target: Arc<Target>, commands: UnboundedSender<Command>) {
    let Some(mut keyboards) = Keyboards::open() else {
        return eprintln!("{}", super::HOTKEY_HELP);
    };
    let listen = move || {
        let mut held: Vec<u32> = Vec::new();
        while keyboards.wait(-1, |vk, down| {
            let at = Instant::now();
            if keys::modifier_bit(vk) != 0 {
                held.retain(|&k| k != vk);
                if down {
                    held.push(vk);
                }
            }
            let modifiers = held.iter().fold(0, |bits, &vk| bits | keys::modifier_bit(vk));
            // A release always counts, so that letting go of the modifier first cannot get stuck.
            if vk == target.key() && (!down || target.modifiers_held(modifiers)) {
                _ = commands.send(Command::Key { down, at });
            }
        }) {}
        eprintln!("all keyboards are gone; restart voicewin to use the hotkey again");
    };
    std::thread::Builder::new().name("hotkey".into()).spawn(listen).expect("cannot start a thread");
}

fn serve_control_socket(actions: UnboundedSender<Action>) -> std::io::Result<()> {
    let path = control_socket();
    _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(path)?;
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let actions = actions.clone();
            tokio::spawn(async move {
                let mut message = [0; 64];
                if let Ok(n) = client.read(&mut message).await
                    && message[..n].trim_ascii() == b"toggle"
                {
                    _ = actions.send(Action::Toggle);
                }
            });
        }
    });
    Ok(())
}

struct Tray {
    icons: [ksni::Icon; 3],
    phase: Phase,
    text: String,
    actions: UnboundedSender<Action>,
}

fn icon(phase: Phase) -> ksni::Icon {
    let pixmap = crate::tray_icon(phase);
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    let mut data = pixmap.take_demultiplied();
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1); // RGBA to ARGB
    }
    ksni::Icon { width, height, data }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "voicewin".into()
    }

    fn title(&self) -> String {
        "VoiceWin".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icons[self.phase as usize].clone()]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: format!("VoiceWin - {}", self.text), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        _ = self.actions.send(Action::Toggle);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let item = |label: &str, action: fn() -> Action| {
            ksni::menu::StandardItem {
                label: label.into(),
                activate: Box::new(move |tray: &mut Self| _ = tray.actions.send(action())),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Show Settings", || Action::ShowSettings),
            item("Start/Stop Recording", || Action::Toggle),
            ksni::MenuItem::Separator,
            item("Exit", || Action::Quit),
        ]
    }
}
