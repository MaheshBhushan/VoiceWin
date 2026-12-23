//! Start and stop sounds, played by the first command-line player found.

use std::path::PathBuf;
use std::process::Stdio;

use super::command;

const PLAYERS: [(&str, &[&str]); 3] = [
    ("mpv", &["--no-video", "--really-quiet"]),
    ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet"]),
    ("pw-play", &[]),
];

pub struct Sounds {
    player: Option<(&'static str, &'static [&'static str])>,
    dir: PathBuf,
}

impl Sounds {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join("voicewin-sounds");
        let files: [(&str, &[u8]); 2] = [
            ("start.mp3", include_bytes!("../../../assets/sound_start.mp3")),
            ("end.mp3", include_bytes!("../../../assets/sound_end.mp3")),
        ];
        _ = std::fs::create_dir_all(&dir);
        for (name, data) in files {
            if let Err(e) = std::fs::write(dir.join(name), data) {
                eprintln!("cannot store {name}: {e}");
            }
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let installed = |name: &str| std::env::split_paths(&path).any(|dir| dir.join(name).is_file());
        Self { player: PLAYERS.into_iter().find(|(name, _)| installed(name)), dir }
    }

    pub fn start(&self) {
        self.play("start.mp3");
    }

    pub fn stop(&self) {
        self.play("end.mp3");
    }

    fn play(&self, file: &str) {
        let Some((player, args)) = self.player else { return };
        // The runtime reaps the player when it exits.
        _ = command(player)
            .args(args)
            .arg(self.dir.join(file))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}
