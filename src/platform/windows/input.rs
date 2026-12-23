//! Key states for recording a new hotkey.

use std::time::Duration;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::keys::KEYS;

pub(super) fn is_down(vk: u32) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

pub struct Keyboards {
    down: Vec<bool>,
}

impl Keyboards {
    pub fn open() -> Option<Self> {
        Some(Self { down: KEYS.iter().map(|key| is_down(key.0)).collect() })
    }

    /// Waits `timeout_ms` and reports keys pressed or released since the last call.
    pub fn wait(&mut self, timeout_ms: i32, mut on_key: impl FnMut(u32, bool)) -> bool {
        std::thread::sleep(Duration::from_millis(timeout_ms.max(0) as u64));
        for (key, was_down) in KEYS.iter().zip(&mut self.down) {
            let now = is_down(key.0);
            if std::mem::replace(was_down, now) != now {
                on_key(key.0, now);
            }
        }
        true
    }
}
