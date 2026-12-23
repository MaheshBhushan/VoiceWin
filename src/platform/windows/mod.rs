mod audio;
mod input;
mod paste;
mod shell;
mod sound;
mod surface;

use std::io;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};

pub use audio::{Capture, input_devices};
pub use input::Keyboards;
pub use paste::Paster;
pub use shell::{Shell, already_running, toggle_running};
pub use sound::Sounds;
pub use surface::Surface;

pub const HOTKEY_HELP: &str = "Hotkey unavailable: Windows refused the keyboard hook.";

pub fn config_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default()
}

/// Adds or removes the entry that starts the program at login.
pub fn set_autostart(enabled: bool) -> io::Result<()> {
    let key = wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = wide("VoiceWin");
    let error = if enabled {
        let command = wide(&format!("\"{}\"", std::env::current_exe()?.display()));
        let bytes = size_of_val(&command[..]) as u32;
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, command.as_ptr().cast(), bytes)
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) }
    };
    match error {
        ERROR_SUCCESS => Ok(()),
        ERROR_FILE_NOT_FOUND if !enabled => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// A NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
