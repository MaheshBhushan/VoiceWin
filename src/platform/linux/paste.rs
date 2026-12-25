//! Pastes text through the Wayland clipboard and a synthetic paste shortcut.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use super::command;
use crate::orchestrator::{Event, Events};

const TOOL_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(2);
/// The receiving application reads the clipboard after the keystroke.
const PASTE_SETTLE: Duration = Duration::from_millis(200);
const TEXT: [&str; 2] = ["--type", "text/plain;charset=utf-8"];

enum Job {
    Paste { text: String, shortcut: String },
    Flush(oneshot::Sender<Option<String>>),
}

/// Queues pastes, which happen one at a time and in order.
#[derive(Clone)]
pub struct Paster {
    jobs: mpsc::UnboundedSender<Job>,
    shortcut: Arc<Mutex<String>>,
}

impl Paster {
    pub fn new(shortcut: &str, events: Events) -> Self {
        let (jobs, mut queue) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut keyboard = Keyboard::default();
            // Starting the daemon takes over half a second; do not leave that to the first paste.
            keyboard.socket().await;
            let mut failure = None;
            while let Some(job) = queue.recv().await {
                match job {
                    Job::Paste { text, shortcut } => {
                        if let Err(e) = paste(&mut keyboard, &text, &shortcut).await {
                            let error = format!("Paste error: {e}");
                            eprintln!("{error}");
                            events(Event::Note(error.clone()));
                            failure = Some(error);
                        }
                    }
                    Job::Flush(done) => _ = done.send(failure.take()),
                }
            }
        });
        Self { jobs, shortcut: Arc::new(Mutex::new(shortcut.into())) }
    }

    pub fn set_shortcut(&self, shortcut: &str) {
        *self.shortcut.lock().unwrap() = shortcut.into();
    }

    pub fn paste(&self, text: String) {
        if !text.trim().is_empty() {
            _ = self.jobs.send(Job::Paste { text, shortcut: self.shortcut.lock().unwrap().clone() });
        }
    }

    /// Waits for queued pastes; returns the last error since the previous flush.
    pub async fn flush(&self) -> Option<String> {
        let (done, wait) = oneshot::channel();
        _ = self.jobs.send(Job::Flush(done));
        wait.await.ok().flatten()
    }
}

/// `ydotool` and `wtype` arguments for a shortcut. Evdev codes: 29 Ctrl, 42 Shift, 47 V, 110 Insert.
fn keystrokes(shortcut: &str) -> Option<(&'static str, &'static str)> {
    Some(match shortcut {
        "ctrl-v" => ("29:1 47:1 47:0 29:0", "-M ctrl -P v -p v -m ctrl"),
        "ctrl-shift-v" => ("29:1 42:1 47:1 47:0 42:0 29:0", "-M ctrl -M shift -P v -p v -m shift -m ctrl"),
        "shift-insert" => ("42:1 110:1 110:0 42:0", "-M shift -P Insert -p Insert -m shift"),
        _ => return None,
    })
}

async fn paste(keyboard: &mut Keyboard, text: &str, shortcut: &str) -> Result<(), String> {
    let (ydotool, wtype) = keystrokes(shortcut).ok_or("Unknown paste shortcut; choose a shortcut in Settings.")?;
    if !copy(text, false).await {
        return Err("Could not copy transcript: check wl-copy and the Wayland session.".into());
    }
    // Shift+Insert reads PRIMARY in some terminals and CLIPBOARD in other applications.
    let primary = shortcut == "shift-insert";
    if primary && !copy(text, true).await {
        return Err("Could not update the primary selection. Choose Ctrl+Shift+V or Ctrl+V instead.".into());
    }
    let ready = async {
        while !(clipboard_is(text, false).await && (!primary || clipboard_is(text, true).await)) {
            sleep(Duration::from_millis(5)).await;
        }
    };
    if timeout(VERIFY_TIMEOUT, ready).await.is_err() {
        return Err("Clipboard verification failed; automatic paste cancelled to avoid inserting old text. \
             Check wl-paste and your clipboard manager."
            .into());
    }
    if !keyboard.ydotool(ydotool).await && !succeeds(command("wtype").args(wtype.split(' '))).await {
        return Err("Automatic paste failed. Text is on the clipboard; check ydotool/uinput permissions \
             or paste manually."
            .into());
    }
    sleep(PASTE_SETTLE).await;
    Ok(())
}

async fn copy(text: &str, primary: bool) -> bool {
    let mut wl_copy = command("wl-copy");
    wl_copy.args(TEXT).args(primary.then_some("--primary"));
    let run = async {
        let mut child = wl_copy.stdin(Stdio::piped()).kill_on_drop(true).spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        stdin.write_all(text.as_bytes()).await.ok()?;
        drop(stdin);
        child.wait().await.ok()
    };
    matches!(timeout(TOOL_TIMEOUT, run).await, Ok(Some(status)) if status.success())
}

async fn clipboard_is(text: &str, primary: bool) -> bool {
    let mut wl_paste = command("wl-paste");
    wl_paste.arg("--no-newline").args(TEXT).args(primary.then_some("--primary"));
    match wl_paste.stdin(Stdio::null()).kill_on_drop(true).output().await {
        Ok(output) => output.status.success() && output.stdout == text.as_bytes(),
        Err(_) => false,
    }
}

async fn succeeds(command: &mut Command) -> bool {
    let Ok(mut child) = command.stdin(Stdio::null()).kill_on_drop(true).spawn() else { return false };
    matches!(timeout(TOOL_TIMEOUT, child.wait()).await, Ok(Ok(status)) if status.success())
}

/// Types through `ydotool`, starting a private `ydotoold` when none runs.
#[derive(Default)]
struct Keyboard {
    daemon: Option<(Child, PathBuf)>,
}

impl Keyboard {
    async fn socket(&mut self) -> Option<PathBuf> {
        match self.running_socket() {
            Some(socket) => Some(socket),
            None => self.start_daemon().await,
        }
    }

    async fn ydotool(&mut self, keys: &str) -> bool {
        let Some(socket) = self.socket().await else { return false };
        // The default delay of 12 ms after every event would hold back the paste.
        let mut ydotool = command("ydotool");
        ydotool.args(["key", "--key-delay=1"]).args(keys.split(' ')).env("YDOTOOL_SOCKET", socket);
        succeeds(&mut ydotool).await
    }

    fn running_socket(&mut self) -> Option<PathBuf> {
        #[cfg(test)]
        return Some("/unused".into());
        #[allow(unreachable_code)]
        let from_env = std::env::var_os("YDOTOOL_SOCKET").map(PathBuf::from);
        let own = match &mut self.daemon {
            Some((child, socket)) => matches!(child.try_wait(), Ok(None)).then(|| socket.clone()),
            None => None,
        };
        [
            from_env,
            own,
            std::env::var_os("XDG_RUNTIME_DIR").map(|dir| Path::new(&dir).join(".ydotool_socket")),
            Some("/tmp/ydotoold.sock".into()),
            Some("/tmp/.ydotool_socket".into()),
        ]
        .into_iter()
        .flatten()
        .find(|socket| socket.exists())
    }

    async fn start_daemon(&mut self) -> Option<PathBuf> {
        let socket = super::shell::runtime_dir().join(format!(".voicewin-ydotool-{}.sock", std::process::id()));
        _ = std::fs::remove_file(&socket);
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let mut ydotoold = command("ydotoold");
        ydotoold
            .arg(format!("--socket-path={}", socket.display()))
            .arg(format!("--socket-own={uid}:{gid}"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // Do not leave a virtual keyboard behind if this process is killed.
        unsafe {
            ydotoold.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = ydotoold.spawn().ok()?;
        for _ in 0..25 {
            if socket.exists() {
                // The compositor needs a moment to pick up the new keyboard.
                sleep(Duration::from_millis(500)).await;
                self.daemon = Some((child, socket.clone()));
                return Some(socket);
            }
            // It exits at once when /dev/uinput is not writable.
            if !matches!(child.try_wait(), Ok(None)) {
                return None;
            }
            sleep(Duration::from_millis(100)).await;
        }
        None
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        if let Some((_, socket)) = &self.daemon {
            _ = std::fs::remove_file(socket);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake_tools::FakeTools;
    use super::*;
    use tear_pbt::prelude::*;

    fn paster(shortcut: &str) -> Paster {
        Paster::new(shortcut, Arc::new(|_| ()))
    }

    #[tokio::test]
    async fn pastes_in_order_with_the_shortcut_chosen_at_the_time() {
        let tools = FakeTools::new("order");
        tools.clipboard();
        std::fs::write(tools.path().join("primary"), "previously selected text").unwrap();
        let paster = paster("shift-insert");
        paster.paste("first ü ".into());
        paster.set_shortcut("ctrl-shift-v");
        paster.paste("second ".into());
        paster.set_shortcut("ctrl-v");
        paster.paste("  ".into());
        paster.paste("third".into());
        assert_eq!(paster.flush().await, None);
        assert_eq!(tools.read("output"), "first ü second third");
        assert_eq!(
            tools.read("keys"),
            "key --key-delay=1 42:1 110:1 110:0 42:0\nkey --key-delay=1 29:1 42:1 47:1 47:0 42:0 29:0\n\
             key --key-delay=1 29:1 47:1 47:0 29:0\n"
        );
    }

    #[tokio::test]
    async fn never_types_when_the_clipboard_holds_something_else() {
        let tools = FakeTools::new("stale");
        tools.clipboard();
        let paster = paster("ctrl-v");

        tools.tool("wl-copy", "exit 1");
        paster.paste("copy fails".into());
        assert!(paster.flush().await.unwrap().contains("Could not copy"));

        tools.tool("wl-copy", "/bin/cat > /dev/null");
        paster.paste("copy is lost".into());
        assert!(paster.flush().await.unwrap().contains("verification failed"));
        assert_eq!(tools.read("keys"), "");
        assert_eq!(paster.flush().await, None, "an error is reported once");
    }

    #[tokio::test]
    async fn waits_until_the_clipboard_is_ready() {
        let tools = FakeTools::new("delayed");
        tools.clipboard();
        tools.tool("wl-paste", "if [ -f ready ]; then /bin/cat clipboard; else : > ready; printf stale; fi");
        let paster = paster("ctrl-v");
        paster.paste("eventually".into());
        assert_eq!(paster.flush().await, None);
        assert_eq!(tools.read("output"), "eventually");
    }

    #[tokio::test]
    async fn leaves_the_text_on_the_clipboard_when_typing_fails() {
        let tools = FakeTools::new("manual");
        tools.clipboard();
        tools.tool("ydotool", "exit 1");
        let paster = paster("ctrl-v");
        paster.paste("manual fallback".into());
        assert!(paster.flush().await.unwrap().contains("Text is on the clipboard"));
        assert_eq!(tools.read("clipboard"), "manual fallback");
    }

    #[tear_pbt::test(runs = 8)]
    fn every_text_is_pasted_unchanged_and_in_order() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        property(
            gens::vec(gens::string_of(gens::constant_from([' ', '\n', 'a', '\'', '%', 'ü', '🙂']), 0..=8), 1..=3),
            move |_, texts| {
                runtime.block_on(async {
                    let tools = FakeTools::new("any-text");
                    tools.clipboard();
                    let paster = paster("ctrl-v");
                    for text in &texts {
                        paster.paste(text.clone());
                    }
                    prop_assert_eq!(paster.flush().await, None);
                    let expected: String = texts.into_iter().filter(|text| !text.trim().is_empty()).collect();
                    prop_assert_eq!(tools.read("output"), expected);
                });
            },
        )
        .check();
    }
}
