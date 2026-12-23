//! Global key events from `/dev/input`, which work on X11 and Wayland.
//! Reading them needs membership in the `input` group.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use crate::keys;

const EV_KEY: u16 = 1;
const EVENT_SIZE: usize = size_of::<libc::input_event>();

/// All readable keyboards.
pub struct Keyboards {
    devices: Vec<File>,
    polls: Vec<libc::pollfd>,
}

impl Keyboards {
    /// `None` when no keyboard can be read.
    pub fn open() -> Option<Self> {
        let entries = std::fs::read_dir("/dev/input").ok()?.flatten();
        let devices: Vec<File> = entries
            .filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b"event"))
            .filter_map(|entry| OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(entry.path()).ok())
            // Leaving out mice and sensors avoids a wake-up for each of their events.
            .filter(has_bindable_key)
            .collect();
        let polls = devices.iter().map(poll_entry).collect();
        (!devices.is_empty()).then_some(Self { devices, polls })
    }

    /// Waits up to `timeout_ms` (-1: forever) and reports key presses and releases
    /// as `(virtual key, down)`. Returns false once every keyboard is gone.
    pub fn wait(&mut self, timeout_ms: i32, mut on_key: impl FnMut(u32, bool)) -> bool {
        let ready = unsafe { libc::poll(self.polls.as_mut_ptr(), self.polls.len() as _, timeout_ms) };
        if ready <= 0 {
            return true;
        }
        let mut lost = false;
        for (device, poll) in self.devices.iter_mut().zip(&mut self.polls) {
            if poll.revents != 0 && !read_events(device, &mut on_key) {
                poll.fd = -1;
                lost = true;
            }
        }
        if lost {
            let mut keep = self.polls.iter().map(|poll| poll.fd >= 0);
            self.devices.retain(|_| keep.next().unwrap_or(false));
            self.polls.retain(|poll| poll.fd >= 0);
        }
        !self.devices.is_empty()
    }
}

fn poll_entry(device: &File) -> libc::pollfd {
    libc::pollfd { fd: device.as_raw_fd(), events: libc::POLLIN, revents: 0 }
}

/// Returns false if the device is gone.
fn read_events(device: &mut File, on_key: &mut impl FnMut(u32, bool)) -> bool {
    let mut buffer = [0u8; EVENT_SIZE * 64];
    loop {
        match device.read(&mut buffer) {
            Ok(0) => return false,
            Ok(n) => {
                for event in buffer[..n].chunks_exact(EVENT_SIZE) {
                    // type: u16, code: u16, value: i32 follow the timestamp.
                    let fields = &event[EVENT_SIZE - 8..];
                    let kind = u16::from_ne_bytes([fields[0], fields[1]]);
                    let code = u16::from_ne_bytes([fields[2], fields[3]]);
                    let value = i32::from_ne_bytes([fields[4], fields[5], fields[6], fields[7]]);
                    // Value 2 is auto-repeat.
                    if kind == EV_KEY
                        && value != 2
                        && let Some(vk) = keys::evdev_to_vk(code)
                    {
                        on_key(vk, value == 1);
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

fn has_bindable_key(device: &File) -> bool {
    let mut bits = [0u8; 96];
    // EVIOCGBIT(EV_KEY, sizeof bits)
    let request = (2 << 30) | ((bits.len() as libc::c_ulong) << 16) | (0x45 << 8) | (0x20 + EV_KEY as libc::c_ulong);
    let read = unsafe { libc::ioctl(device.as_raw_fd(), request as _, bits.as_mut_ptr()) };
    read > 0 && keys::KEYS.iter().any(|&(_, code, _)| bits[usize::from(code / 8)] & (1 << (code % 8)) != 0)
}
