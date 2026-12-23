//! Start and stop sounds, played by the Windows media control interface.

use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Media::Multimedia::mciSendStringW;

use super::wide;

pub struct Sounds {
    dir: PathBuf,
}

impl Sounds {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join("voicewin-sounds");
        _ = std::fs::create_dir_all(&dir);
        _ = std::fs::write(dir.join("start.mp3"), include_bytes!("../../../assets/sound_start.mp3"));
        _ = std::fs::write(dir.join("end.mp3"), include_bytes!("../../../assets/sound_end.mp3"));
        Self { dir }
    }

    pub fn start(&self) {
        self.play("start");
    }

    pub fn stop(&self) {
        self.play("end");
    }

    fn play(&self, name: &'static str) {
        let file = self.dir.join(name).with_extension("mp3");
        std::thread::spawn(move || {
            for command in [
                format!("open \"{}\" type mpegvideo alias voicewin-{name}", file.display()),
                format!("play voicewin-{name} wait"),
                format!("close voicewin-{name}"),
            ] {
                unsafe { mciSendStringW(wide(&command).as_ptr(), null_mut(), 0, null_mut()) };
            }
        });
    }
}
