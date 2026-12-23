mod audio;
mod input;
mod paste;
mod shell;
mod sound;
mod surface;

use std::path::PathBuf;

pub use audio::{Capture, input_devices};
pub use input::Keyboards;
pub use paste::Paster;
pub use shell::{Shell, already_running, toggle_running};
pub use sound::Sounds;
pub use surface::Surface;

pub const HOTKEY_HELP: &str = "Hotkey unavailable: add yourself to the 'input' group \
    (sudo usermod -aG input $USER, then re-login), or bind a global shortcut to 'voicewin --toggle'. \
    A tray click also toggles recording.";

pub fn config_dir() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    }
}

/// Adds or removes the freedesktop autostart entry.
pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
    let dir = config_dir().join("autostart");
    let file = dir.join("voicewin.desktop");
    if !enabled {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(dir)?;
    let exe = std::env::current_exe()?;
    std::fs::write(
        file,
        format!(
            "[Desktop Entry]\nType=Application\nName=VoiceWin\nComment=Speech-to-Text Transcription\n\
             Exec=\"{}\"\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        ),
    )
}

/// A helper program such as `wl-copy`.
fn command(program: &str) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut command = tokio::process::Command::new(program);
    #[cfg(test)]
    fake_tools::apply(&mut command);
    command
}

/// Lets a test replace every helper program, so that no test records audio,
/// touches the clipboard or types keys.
#[cfg(test)]
pub mod fake_tools {
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    thread_local!(static DIR: RefCell<PathBuf> = RefCell::new("/nonexistent".into()));

    pub struct FakeTools(PathBuf);

    impl FakeTools {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("voicewin-test-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            DIR.set(dir.clone());
            Self(dir)
        }

        pub fn tool(&self, name: &str, script: &str) {
            let path = self.0.join(name);
            std::fs::write(&path, format!("#!/bin/sh\ncd {}\n{script}\n", self.0.display())).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A working clipboard and a `ydotool` that appends what it would paste to `output`.
        pub fn clipboard(&self) {
            const SELECTION: &str = "s=clipboard; for a in \"$@\"; do [ \"$a\" = --primary ] && s=primary; done";
            self.tool("wl-copy", &format!("{SELECTION}\n/bin/cat > $s"));
            self.tool("wl-paste", &format!("{SELECTION}\n/bin/cat $s"));
            self.tool(
                "ydotool",
                "s=clipboard; case \"$*\" in *110:1*) s=primary ;; esac\n\
                 /bin/sleep 0.05; /bin/cat $s >> output; echo \"$*\" >> keys",
            );
            self.tool("wtype", "exit 1");
        }

        pub fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for FakeTools {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn apply(command: &mut tokio::process::Command) {
        command.env("PATH", DIR.with_borrow(Clone::clone));
    }
}
