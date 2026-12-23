//! Pastes text through the clipboard and Ctrl+V.

use std::io;
use std::ptr::null_mut;
use std::sync::mpsc::{Sender, channel};
use std::thread::sleep;
use std::time::Duration;

use tokio::sync::oneshot;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

use super::wide;
use crate::orchestrator::{Event, Events};

const CF_UNICODETEXT: u32 = 13;

enum Job {
    Paste(String),
    Flush(oneshot::Sender<Option<String>>),
}

/// Queues pastes, which happen one at a time and in order.
#[derive(Clone)]
pub struct Paster {
    jobs: Sender<Job>,
}

impl Paster {
    pub fn new(_shortcut: &str, events: Events) -> Self {
        let (jobs, queue) = channel();
        let work = move || {
            let mut failure = None;
            for job in queue {
                match job {
                    Job::Paste(text) => {
                        if let Err(e) = paste(&text) {
                            let error = format!("Paste error: {e}");
                            events(Event::Note(error.clone()));
                            failure = Some(error);
                        }
                    }
                    Job::Flush(done) => _ = done.send(failure.take()),
                }
            }
        };
        std::thread::Builder::new().name("paste".into()).spawn(work).expect("cannot start a thread");
        Self { jobs }
    }

    /// Windows always pastes with Ctrl+V.
    pub fn set_shortcut(&self, _shortcut: &str) {}

    pub fn paste(&self, mut text: String) {
        if text.trim().is_empty() {
            return;
        }
        if !text.ends_with(' ') {
            text.push(' ');
        }
        _ = self.jobs.send(Job::Paste(text));
    }

    /// Waits for queued pastes; returns the last error since the previous flush.
    pub async fn flush(&self) -> Option<String> {
        let (done, wait) = oneshot::channel();
        _ = self.jobs.send(Job::Flush(done));
        wait.await.ok().flatten()
    }
}

fn paste(text: &str) -> io::Result<()> {
    set_clipboard(text)?;
    sleep(Duration::from_millis(50));
    let key = |vk, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } },
    };
    let inputs = [key(VK_CONTROL, 0), key(VK_V, 0), key(VK_V, KEYEVENTF_KEYUP), key(VK_CONTROL, KEYEVENTF_KEYUP)];
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(io::Error::last_os_error());
    }
    // The receiving application reads the clipboard after the keystroke.
    sleep(Duration::from_millis(150));
    Ok(())
}

fn set_clipboard(text: &str) -> io::Result<()> {
    // Another program may hold the clipboard for a moment.
    let mut attempts = 0;
    while unsafe { OpenClipboard(null_mut()) } == 0 {
        attempts += 1;
        if attempts == 10 {
            return Err(io::Error::last_os_error());
        }
        sleep(Duration::from_millis(30));
    }
    let text = wide(text);
    let stored = unsafe {
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]));
        let target = if memory.is_null() { null_mut() } else { GlobalLock(memory) };
        if target.is_null() {
            false
        } else {
            std::ptr::copy_nonoverlapping(text.as_ptr(), target.cast(), text.len());
            GlobalUnlock(memory);
            // The clipboard owns the memory from here on.
            !SetClipboardData(CF_UNICODETEXT, memory).is_null()
        }
    };
    let result = if stored { Ok(()) } else { Err(io::Error::last_os_error()) };
    unsafe { CloseClipboard() };
    result
}
