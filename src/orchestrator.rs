//! Runs dictation sessions: hotkey, microphone, transcription, paste.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

use crate::audio;
use crate::deepgram::{self, Stream, Transcript, Update};
use crate::groq;
use crate::hotkey::{Gesture, Machine, Target};
use crate::platform::{Capture, Paster, Sounds};
use crate::settings::{DEEPGRAM, STREAMING, Settings};

const CLOSE_TIMEOUT: Duration = Duration::from_secs(8);
/// Idle microphone noise peaks near 60; speech peaks in the thousands.
const SILENT_PEAK: u16 = 300;
const SPEECH_LEVEL: f32 = 0.05;
const NO_AUDIO: &str = "No audio captured - check your microphone input device";

#[derive(Debug)]
pub enum Command {
    /// The hotkey went down or up.
    Key {
        down: bool,
        at: Instant,
    },
    /// Tray click or `voicewin --toggle`.
    Toggle,
    /// The settings file changed.
    Reload,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Recording,
    Processing,
}

/// Progress for the overlay, the tray icon and the settings window.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A recording begins; `live` marks a streaming session.
    Started {
        live: bool,
    },
    Status(Phase, String),
    /// A message that does not change the phase.
    Note(String),
    Transcript(String),
    Level(f32),
    /// Batch recordings only: whether the user is speaking right now.
    Speaking(bool),
}

pub type Events = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Endpoints {
    pub deepgram_ws: String,
    pub deepgram: String,
    pub groq: String,
}

impl Endpoints {
    pub fn new(deepgram_host: &str) -> Self {
        Self {
            deepgram_ws: format!("wss://{deepgram_host}"),
            deepgram: format!("https://{deepgram_host}"),
            groq: "https://api.groq.com".into(),
        }
    }
}

struct Recording {
    capture: Capture,
    /// Audio that no session has taken yet.
    audio: Vec<Bytes>,
    live: bool,
}

impl Recording {
    /// Collects audio until the capture ends. Cancel-safe.
    async fn fill(&mut self) {
        while let Some(chunk) = self.capture.read().await {
            self.audio.push(chunk);
        }
        self.live = false;
    }
}

pub struct Orchestrator {
    settings: Settings,
    load_settings: fn() -> Settings,
    target: Arc<Target>,
    machine: Machine,
    /// Recordings that began while an earlier one was processed. Only the last can be live.
    waiting: VecDeque<Recording>,
    commands: UnboundedReceiver<Command>,
    events: Events,
    paster: Paster,
    sounds: Sounds,
    endpoints: Arc<Endpoints>,
    quit: bool,
}

impl Orchestrator {
    pub fn new(
        settings: Settings,
        load_settings: fn() -> Settings,
        target: Arc<Target>,
        commands: UnboundedReceiver<Command>,
        events: Events,
        paster: Paster,
        endpoints: Endpoints,
    ) -> Self {
        target.set(settings.hotkey_virtual_key, settings.hotkey_modifiers);
        Self {
            machine: Machine::new(&settings.hotkey_mode),
            waiting: VecDeque::new(),
            settings,
            load_settings,
            target,
            commands,
            events,
            paster,
            sounds: Sounds::new(),
            endpoints: Arc::new(endpoints),
            quit: false,
        }
    }

    /// Runs until `Command::Quit`, then finishes any paste in progress.
    pub async fn run(mut self) {
        while !self.quit {
            let recording = match self.waiting.pop_front() {
                Some(recording) => Ok(recording),
                None if self.next_gesture().await == Some(Gesture::Start) => self.record().await,
                None => continue,
            };
            let outcome = match recording {
                Ok(recording) => self.session(recording).await,
                Err(error) => Err(error),
            };
            let text = outcome.unwrap_or_else(|error| {
                eprintln!("session failed: {error}");
                error
            });
            self.status(Phase::Idle, text);
        }
        self.paster.flush().await;
    }

    /// Handles one recording and returns the closing status, `Err` for failures.
    async fn session(&mut self, recording: Recording) -> Result<String, String> {
        let s = &self.settings;
        match s.deepgram_key() {
            Some(key) if s.transcription_provider == STREAMING => {
                let key = key.to_owned();
                self.streaming_session(recording, key).await
            }
            _ => self.batch_session(recording).await,
        }
    }

    async fn streaming_session(&mut self, mut recording: Recording, key: String) -> Result<String, String> {
        let started = Instant::now();
        self.status(Phase::Recording, "Recording (connecting)...");
        (self.events)(Event::Started { live: true });

        // Record while the socket opens, so the first words are kept.
        let s = &self.settings;
        let path = deepgram::stream_path(&s.deepgram_model, &s.language, &s.deepgram_keyterms);
        let url = self.endpoints.deepgram_ws.clone() + &path;
        let connecting = Stream::connect(&url, &key);
        tokio::pin!(connecting);
        let connected = loop {
            if !recording.live {
                break self.while_busy(&mut connecting).await;
            }
            tokio::select! {
                result = &mut connecting => break result,
                chunk = recording.capture.read() => match chunk {
                    Some(chunk) => {
                        self.emit_level(&chunk);
                        recording.audio.push(chunk);
                    }
                    None => self.stop(&mut recording).await,
                },
                gesture = self.next_gesture() => if gesture == Some(Gesture::Stop) || self.quit {
                    self.stop(&mut recording).await;
                },
            }
        };
        let mut stream = match connected {
            Ok(stream) => stream,
            Err(e) => {
                if recording.live {
                    self.stop(&mut recording).await;
                }
                return Err(e);
            }
        };
        let buffered = std::mem::take(&mut recording.audio);
        let buffered_ms = buffered.iter().map(Bytes::len).sum::<usize>() / audio::BYTES_PER_MS;
        eprintln!("connected in {}ms, sending {buffered_ms}ms of buffered audio", started.elapsed().as_millis());
        let mut heard_audio = !buffered.is_empty();
        let mut transcript = Transcript::default();
        let mut failure = send_all(&mut stream, buffered).await.err();
        let mut silent = false;
        if recording.live {
            self.status(Phase::Recording, "Recording (streaming)...");
            let silence_limit = match self.settings.vad_streaming_silence_timeout_seconds {
                0 => None,
                seconds => Some(Duration::from_secs(seconds)),
            };
            let mut last_speech = started;
            while failure.is_none() {
                tokio::select! {
                    chunk = recording.capture.read() => {
                        let Some(chunk) = chunk else { break };
                        heard_audio = true;
                        self.emit_level(&chunk);
                        failure = stream.send(chunk).await.err();
                        silent = silence_limit.is_some_and(|limit| last_speech.elapsed() >= limit);
                        if silent {
                            break;
                        }
                    }
                    message = stream.next() => match message {
                        Some(Ok(json)) => if self.apply(transcript.apply(&json)) {
                            last_speech = Instant::now();
                        },
                        Some(Err(e)) => failure = Some(e),
                        None => failure = Some("Deepgram closed the connection".into()),
                    },
                    gesture = self.next_gesture() => if gesture == Some(Gesture::Stop) || self.quit { break },
                }
            }
            self.stop(&mut recording).await;
            if failure.is_none() {
                failure = send_all(&mut stream, recording.audio).await.err();
            }
        }

        self.status(Phase::Processing, "Finalizing...");
        if failure.is_none() {
            let events = self.events.clone();
            let paster = self.paster.clone();
            let finishing = async {
                stream.finish().await?;
                while let Some(message) = stream.next().await {
                    apply(&events, &paster, transcript.apply(&message?));
                }
                Ok(())
            };
            failure = match self.while_busy(timeout(CLOSE_TIMEOUT, finishing)).await {
                Ok(result) => result.err(),
                Err(_) => Some("Close failed: timed out".into()),
            };
        }
        self.apply(transcript.finish());
        let paster = self.paster.clone();
        let paste_error = self.while_busy(async move { paster.flush().await }).await;
        match failure.or(paste_error) {
            Some(error) => Err(error),
            None if !heard_audio => Err(NO_AUDIO.into()),
            None if silent => Ok("Auto-stopped (silence timeout)".into()),
            None => Ok(format!("Streamed in {}ms", started.elapsed().as_millis())),
        }
    }

    async fn batch_session(&mut self, mut recording: Recording) -> Result<String, String> {
        self.status(Phase::Recording, "Recording...");
        (self.events)(Event::Started { live: false });
        let mut speaking = None;
        while recording.live {
            tokio::select! {
                chunk = recording.capture.read() => match chunk {
                    Some(chunk) => {
                        let now = self.emit_level(&chunk) > SPEECH_LEVEL;
                        if speaking.replace(now) != Some(now) {
                            (self.events)(Event::Speaking(now));
                        }
                        recording.audio.push(chunk);
                    }
                    None => self.stop(&mut recording).await,
                },
                gesture = self.next_gesture() => if gesture == Some(Gesture::Stop) || self.quit {
                    self.stop(&mut recording).await;
                },
            }
        }
        self.status(Phase::Processing, "Processing...");
        let mut wav = vec![0; audio::WAV_HEADER];
        for chunk in std::mem::take(&mut recording.audio) {
            wav.extend_from_slice(&chunk);
        }
        audio::write_wav_header(&mut wav);

        if wav.len() < 1000 {
            return Ok("Recording too short".into());
        }
        let peak = audio::peak(&wav[audio::WAV_HEADER..]);
        eprintln!("transcribing {} bytes, peak amplitude {peak}", wav.len());
        if peak < SILENT_PEAK {
            return Err(NO_AUDIO.into());
        }

        let started = Instant::now();
        let (settings, endpoints) = (self.settings.clone(), self.endpoints.clone());
        let mut text = self
            .blocking(move || {
                let (s, e) = (&settings, &endpoints);
                match (s.transcription_provider.as_str(), s.deepgram_key(), s.groq_key()) {
                    (DEEPGRAM, Some(key), _) => {
                        let (model, keyterms) = (&s.deepgram_model, &s.deepgram_keyterms);
                        deepgram::transcribe(&e.deepgram, key, model, &s.language, keyterms, &wav)
                    }
                    (_, _, Some(key)) => groq::transcribe(&e.groq, key, &s.groq_model, &s.language, &wav),
                    _ => Err("No valid API key for selected provider".into()),
                }
            })
            .await?;
        (self.events)(Event::Transcript(text.clone()));
        if text.is_empty() {
            return Ok("No speech detected".into());
        }

        if self.settings.ai_enhancement_enabled
            && let Some(key) = self.settings.groq_key().map(str::to_owned)
        {
            self.status(Phase::Processing, "Enhancing...");
            let (s, endpoints, original) = (self.settings.clone(), self.endpoints.clone(), text.clone());
            let enhanced = self
                .blocking(move || {
                    groq::enhance(&endpoints.groq, &key, &s.ai_enhancement_model, &s.ai_enhancement_prompt, &original)
                })
                .await;
            match enhanced {
                Ok(enhanced) if !enhanced.is_empty() => text = enhanced + " ",
                Ok(_) => {}
                Err(e) => eprintln!("enhancement failed, pasting the original transcript: {e}"),
            }
        }
        let elapsed = started.elapsed().as_millis();
        self.paster.paste(text);
        let paster = self.paster.clone();
        match self.while_busy(async move { paster.flush().await }).await {
            Some(error) => Err(error),
            None => Ok(format!("Transcribed in {elapsed}ms")),
        }
    }

    /// Turns the microphone on.
    async fn record(&mut self) -> Result<Recording, String> {
        let s = &self.settings;
        let capture = if s.deepgram_key().or(s.groq_key()).is_none() {
            Err("No API key configured".into())
        } else {
            let capture = Capture::start(s.input_device_number).await;
            capture.map_err(|e| format!("Error: cannot record from the microphone: {e}"))
        };
        let capture = capture.inspect_err(|_| self.machine.reset())?;
        if self.settings.play_sound_feedback {
            self.sounds.start();
        }
        Ok(Recording { capture, audio: Vec::new(), live: true })
    }

    /// Ends the live recording and collects the audio still in the pipe.
    async fn stop(&mut self, recording: &mut Recording) {
        self.machine.reset();
        recording.capture.stop();
        recording.fill().await;
        if self.settings.play_sound_feedback {
            self.sounds.stop();
        }
    }

    /// Waits for the next command and applies it. Meanwhile, reads the audio of
    /// a live recording that waits for its session. Cancel-safe.
    async fn next_gesture(&mut self) -> Option<Gesture> {
        let command = match self.waiting.back_mut().filter(|recording| recording.live) {
            Some(recording) => tokio::select! {
                command = self.commands.recv() => command,
                () = recording.fill() => {
                    self.machine.reset();
                    return None;
                }
            },
            None => self.commands.recv().await,
        };
        match command {
            Some(Command::Key { down, at }) => self.machine.key(down, at),
            Some(Command::Toggle) => self.machine.toggle(),
            Some(Command::Reload) => {
                self.settings = (self.load_settings)();
                self.target.set(self.settings.hotkey_virtual_key, self.settings.hotkey_modifiers);
                self.machine.set_mode(&self.settings.hotkey_mode);
                self.paster.set_shortcut(&self.settings.linux_paste_shortcut);
                None
            }
            Some(Command::Quit) | None => {
                self.quit = true;
                None
            }
        }
    }

    /// Drives `work` to completion. A recording that starts meanwhile waits for its session.
    async fn while_busy<T>(&mut self, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        loop {
            tokio::select! {
                result = &mut work => return result,
                gesture = self.next_gesture(), if !self.quit => match gesture {
                    Some(Gesture::Start) => {
                        let note = match self.record().await {
                            Ok(recording) => {
                                self.waiting.push_back(recording);
                                "Recording (finishing the previous one)...".into()
                            }
                            Err(error) => error,
                        };
                        (self.events)(Event::Note(note));
                    }
                    Some(Gesture::Stop) => if let Some(mut recording) = self.waiting.pop_back() {
                        self.stop(&mut recording).await;
                        self.waiting.push_back(recording);
                    },
                    None => {}
                },
            }
        }
    }

    async fn blocking<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let task = tokio::task::spawn_blocking(work);
        self.while_busy(task).await.unwrap_or_else(|e| Err(format!("Error: {e}")))
    }

    fn apply(&self, update: Update) -> bool {
        apply(&self.events, &self.paster, update)
    }

    fn emit_level(&self, chunk: &[u8]) -> f32 {
        let level = audio::level(chunk);
        (self.events)(Event::Level(level));
        level
    }

    fn status(&self, phase: Phase, text: impl Into<String>) {
        (self.events)(Event::Status(phase, text.into()));
    }
}

async fn send_all(stream: &mut Stream, chunks: Vec<Bytes>) -> Result<(), String> {
    for chunk in chunks {
        stream.send(chunk).await?;
    }
    Ok(())
}

/// Pastes and shows what a server message brought; returns whether it was speech.
fn apply(events: &Events, paster: &Paster, update: Update) -> bool {
    if let Some(text) = update.commit {
        paster.paste(text + " ");
    }
    if let Some(preview) = update.preview {
        events(Event::Transcript(preview));
    }
    if let Some(error) = update.error {
        eprintln!("streaming error: {error}");
        events(Event::Note(error));
    }
    update.speech
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Mutex;
    use tear_pbt::prelude::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::platform::fake_tools::FakeTools;

    /// Speech-like PCM, 640 bytes every 20 ms, until killed.
    const MICROPHONE: &str = "s=speech01; s=$s$s$s$s; s=$s$s$s$s$s; s=$s$s$s$s\n\
         while :; do printf %s $s; /bin/sleep 0.02; done";

    fn settings() -> Settings {
        Settings {
            deepgram_api_key: Some("key".into()),
            play_sound_feedback: false,
            hotkey_mode: "hold".into(),
            ..Settings::default()
        }
    }

    struct Session {
        commands: UnboundedSender<Command>,
        events: Arc<Mutex<Vec<Event>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Session {
        fn start(settings: Settings, address: &str) -> Self {
            crate::install_crypto_provider();
            let (commands, queue) = unbounded_channel();
            let events = Arc::new(Mutex::new(Vec::new()));
            let log = events.clone();
            let sink: Events = Arc::new(move |event| {
                if !matches!(event, Event::Level(_)) {
                    log.lock().unwrap().push(event);
                }
            });
            let paster = Paster::new("ctrl-v", sink.clone());
            let endpoints = Endpoints {
                deepgram_ws: format!("ws://{address}"),
                deepgram: format!("http://{address}"),
                groq: format!("http://{address}"),
            };
            let orchestrator =
                Orchestrator::new(settings, Settings::default, Arc::default(), queue, sink, paster, endpoints);
            Self { commands, events, task: tokio::spawn(orchestrator.run()) }
        }

        fn key(&self, down: bool) {
            self.commands.send(Command::Key { down, at: Instant::now() }).unwrap();
        }

        async fn until(&self, found: impl Fn(&Event) -> bool) {
            let wait = async {
                while !self.events.lock().unwrap().iter().any(&found) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            if timeout(Duration::from_secs(10), wait).await.is_err() {
                panic!("event missing from {:?}", self.events.lock().unwrap());
            }
        }

        async fn until_idle(&self) -> String {
            self.until(|e| matches!(e, Event::Status(Phase::Idle, _))).await;
            match self.events.lock().unwrap().iter().find(|e| matches!(e, Event::Status(Phase::Idle, _))) {
                Some(Event::Status(_, text)) => text.clone(),
                _ => unreachable!(),
            }
        }

        /// Waits until nothing happens any more.
        async fn settle(&self) {
            let count = || self.events.lock().unwrap().len();
            loop {
                let before = count();
                tokio::time::sleep(Duration::from_millis(600)).await;
                if count() == before {
                    return;
                }
            }
        }

        async fn quit(self) {
            self.commands.send(Command::Quit).unwrap();
            timeout(Duration::from_secs(5), self.task).await.expect("quits").unwrap();
        }
    }

    fn turn(index: i64, event: &str, text: &str) -> Message {
        let json = serde_json::json!({"type": "TurnInfo", "turn_index": index, "event": event, "transcript": text});
        Message::text(json.to_string())
    }

    /// Accepts one stream after `delay`, sends `replies` after the first audio,
    /// and `last` after CloseStream. Returns the audio.
    async fn deepgram(listener: TcpListener, delay: u64, replies: Vec<Message>, last: Option<Message>) -> Vec<u8> {
        let (tcp, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut audio = Vec::new();
        let mut replies = Some(replies);
        while let Some(Ok(message)) = socket.next().await {
            match message {
                Message::Binary(chunk) => {
                    audio.extend_from_slice(&chunk);
                    for reply in replies.take().into_iter().flatten() {
                        socket.send(reply).await.unwrap();
                    }
                }
                Message::Text(text) => {
                    assert_eq!(text.as_str(), r#"{"type":"CloseStream"}"#);
                    if let Some(message) = last {
                        socket.send(message).await.unwrap();
                    }
                    _ = socket.close(None).await;
                    break;
                }
                _ => {}
            }
        }
        audio
    }

    async fn listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        (listener, address)
    }

    #[tokio::test]
    async fn streams_audio_and_pastes_every_turn() {
        let tools = FakeTools::new("stream");
        tools.clipboard();
        tools.tool("parecord", MICROPHONE);
        let (listener, address) = listener().await;
        let replies = vec![turn(0, "Update", "hel"), turn(0, "EndOfTurn", "hello"), turn(1, "Update", "last caf")];
        let server = tokio::spawn(deepgram(listener, 0, replies, Some(turn(1, "Update", "last café"))));

        let session = Session::start(settings(), &address);
        session.key(true);
        session.until(|e| *e == Event::Transcript("hello last caf".into())).await;
        session.key(false);
        assert!(session.until_idle().await.starts_with("Streamed in"));
        assert_eq!(tools.read("output"), "hello last café ");
        let audio = server.await.unwrap();
        assert!(!audio.is_empty() && b"speech01".repeat(audio.len() / 8 + 1).starts_with(&audio), "audio reordered");
        session.quit().await;
    }

    #[tokio::test]
    async fn a_release_before_the_socket_opens_ends_the_recording_then() {
        let tools = FakeTools::new("early-release");
        tools.clipboard();
        tools.tool("parecord", MICROPHONE);
        let (listener, address) = listener().await;
        let server = tokio::spawn(deepgram(listener, 1000, vec![], Some(turn(0, "Update", "quick"))));

        let session = Session::start(settings(), &address);
        session.key(true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        session.key(false);
        assert!(session.until_idle().await.starts_with("Streamed in"));
        assert_eq!(tools.read("output"), "quick ");
        let recorded_ms = server.await.unwrap().len() / audio::BYTES_PER_MS;
        assert!((1..=400).contains(&recorded_ms), "recorded {recorded_ms}ms");
        session.quit().await;
    }

    #[tokio::test]
    async fn a_dropped_connection_ends_the_session_and_allows_another() {
        let tools = FakeTools::new("dropped");
        tools.clipboard();
        tools.tool("parecord", MICROPHONE);
        let (listener, address) = listener().await;
        let session = Session::start(settings(), &address);
        session.key(true);
        let (tcp, _) = listener.accept().await.unwrap();
        drop(tokio_tungstenite::accept_async(tcp).await.unwrap());
        let status = session.until_idle().await;
        assert!(!status.starts_with("Streamed"), "{status}");
        session.key(false);

        session.events.lock().unwrap().clear();
        let server = tokio::spawn(deepgram(listener, 0, vec![turn(0, "EndOfTurn", "again")], None));
        session.key(true);
        session.until(|e| *e == Event::Transcript("again".into())).await;
        session.key(false);
        session.until_idle().await;
        assert_eq!(tools.read("output"), "again ");
        server.await.unwrap();
        session.quit().await;
    }

    #[tokio::test]
    async fn silence_stops_the_stream() {
        let tools = FakeTools::new("silence");
        tools.clipboard();
        tools.tool("parecord", MICROPHONE);
        let (listener, address) = listener().await;
        let server = tokio::spawn(deepgram(listener, 0, vec![], None));
        let session = Session::start(Settings { vad_streaming_silence_timeout_seconds: 1, ..settings() }, &address);
        session.key(true);
        assert_eq!(session.until_idle().await, "Auto-stopped (silence timeout)");
        server.await.unwrap();
        session.quit().await;
    }

    /// Answers one HTTP request after `delay` and returns it.
    async fn http(listener: &TcpListener, delay: u64, status: &str, body: &str) -> Vec<u8> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        loop {
            tcp.read_buf(&mut request).await.unwrap();
            let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
            let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).unwrap().trim();
            if request.len() >= end + 4 + length.parse::<usize>().unwrap() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let response =
            format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        tcp.write_all(response.as_bytes()).await.unwrap();
        request
    }

    fn batch(provider: &str) -> Settings {
        Settings {
            groq_api_key: Some("groq".into()),
            transcription_provider: provider.into(),
            deepgram_model: "nova-3".into(),
            language: "en".into(),
            ..settings()
        }
    }

    #[tokio::test]
    async fn batch_recordings_are_sent_as_wav_to_either_provider() {
        let deepgram_reply = r#"{"results":{"channels":[{"alternatives":[{"transcript":" batch text "}]}]}}"#;
        for (provider, reply, path) in [
            ("deepgram", deepgram_reply, "POST /v1/listen?model=nova-3&language=en"),
            ("groq", r#"{"text":" batch text "}"#, "POST /openai/v1/audio/transcriptions"),
        ] {
            let tools = FakeTools::new(provider);
            tools.clipboard();
            tools.tool("parecord", MICROPHONE);
            let (listener, address) = listener().await;
            let server = tokio::spawn(async move {
                [http(&listener, 400, "200 OK", reply).await, http(&listener, 0, "200 OK", reply).await]
            });
            let session = Session::start(batch(provider), &address);
            session.key(true);
            tokio::time::sleep(Duration::from_millis(300)).await;
            session.key(false);
            // A dictation during processing is recorded at once and sent next.
            session.until(|e| matches!(e, Event::Status(Phase::Processing, _))).await;
            session.key(true);
            tokio::time::sleep(Duration::from_millis(200)).await;
            session.key(false);
            assert!(session.until_idle().await.starts_with("Transcribed in"));
            session.settle().await;
            assert_eq!(tools.read("output"), "batch textbatch text");
            for request in server.await.unwrap() {
                assert!(request.starts_with(path.as_bytes()));
                let wav = request.windows(4).position(|w| w == b"RIFF").expect("a WAV file");
                assert_eq!(&request[wav + 8..wav + 16], b"WAVEfmt ");
                assert_eq!(&request[wav + 44..wav + 52], b"speech01");
                assert!(request.len() - wav > 100 * audio::BYTES_PER_MS, "audio is missing");
            }
            session.quit().await;
        }
    }

    #[tokio::test]
    async fn failures_name_their_cause() {
        let tools = FakeTools::new("failures");
        tools.clipboard();

        tools.tool("parecord", "while :; do /usr/bin/head -c 640 /dev/zero; /bin/sleep 0.02; done");
        let session = Session::start(batch("groq"), "127.0.0.1:1");
        session.key(true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        session.key(false);
        assert_eq!(session.until_idle().await, NO_AUDIO);
        session.quit().await;

        tools.tool("parecord", MICROPHONE);
        let (listener, address) = listener().await;
        tokio::spawn(async move { http(&listener, 0, "401 Unauthorized", "bad key").await });
        let session = Session::start(batch("groq"), &address);
        session.key(true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        session.key(false);
        assert_eq!(session.until_idle().await, "API Error (401): bad key");
        session.quit().await;

        let session = Session::start(Settings { deepgram_api_key: None, ..settings() }, "127.0.0.1:1");
        session.key(true);
        assert_eq!(session.until_idle().await, "No API key configured");
        session.quit().await;
        assert_eq!(tools.read("output"), "");
    }

    /// Serves any number of streams. Stream `i` opens after `delays[i]` ms and
    /// says "w<i>" once the client asks it to close.
    async fn deepgram_server(listener: TcpListener, delays: Vec<u64>) {
        for i in 0.. {
            let (tcp, _) = listener.accept().await.unwrap();
            let delay = delays.get(i).copied().unwrap_or(0);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let Ok(mut socket) = tokio_tungstenite::accept_async(tcp).await else { return };
                while let Some(Ok(message)) = socket.next().await {
                    if message.is_text() {
                        _ = socket.send(turn(0, "EndOfTurn", &format!("w{i}"))).await;
                        _ = socket.close(None).await;
                        return;
                    }
                }
            });
        }
    }

    /// Whatever the timing of the key, every recording ends, pastes its words once
    /// and in order, and leaves an app that records again.
    #[tear_pbt::test(runs = 4)]
    fn any_key_timing_pastes_every_recording_once() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mode = gens::constant_from(["hold", "toggle", "hybrid"]);
        let waits = gens::vec(gens::constant_from([0u64, 5, 60, 150, 300]), 0..=8);
        let delays = gens::vec(gens::constant_from([0u64, 40, 120]), 0..=4);
        property((mode, waits, delays), move |cx, (mode, waits, delays)| {
            let (started, idle, output) = runtime.block_on(async {
                let tools = FakeTools::new("any-timing");
                tools.clipboard();
                tools.tool("parecord", MICROPHONE);
                let (listener, address) = listener().await;
                let server = tokio::spawn(deepgram_server(listener, delays));
                let session = Session::start(Settings { hotkey_mode: mode.into(), ..settings() }, &address);
                let count = |found: fn(&Event) -> bool| {
                    session.events.lock().unwrap().iter().filter(|event| found(event)).count()
                };
                let started = || count(|e| matches!(e, Event::Started { .. }));
                let idle = || count(|e| matches!(e, Event::Status(Phase::Idle, _)));
                let mut down = false;
                for wait in waits {
                    down = !down;
                    session.key(down);
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                if down {
                    session.key(false);
                }
                // A latched recording needs one more tap.
                session.settle().await;
                if started() > idle() {
                    session.key(true);
                    session.key(false);
                    session.settle().await;
                }
                prop_assert_eq!(started(), idle(), "a recording did not end");
                let before = started();
                session.key(true);
                tokio::time::sleep(Duration::from_millis(300)).await;
                session.key(false);
                if mode == "toggle" {
                    session.commands.send(Command::Toggle).unwrap();
                }
                session.settle().await;
                prop_assert!(started() > before, "the app stopped recording");
                let counts = (started(), idle());
                session.quit().await;
                server.abort();
                (counts.0, counts.1, tools.read("output"))
            });
            cx.collect(format!("{started} recordings"));
            prop_assert_eq!(started, idle);
            let expected: String = (0..started).map(|i| format!("w{i} ")).collect();
            prop_assert_eq!(output, expected);
        })
        // Every press falls into the processing of the first recording.
        .example(("toggle", vec![0; 5], vec![]))
        .slow_case_ms(None)
        .check();
    }

    /// The second press can come while the first text is transcribed or pasted.
    #[tear_pbt::test(runs = 8)]
    fn a_quick_second_dictation_is_recorded() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        property(gens::constant_from([500u64, 400, 300, 200, 100, 50, 0]), move |_, pause| {
            let output = runtime.block_on(async {
                let tools = FakeTools::new("quick-second");
                tools.clipboard();
                tools.tool("parecord", MICROPHONE);
                let (listener, address) = listener().await;
                let server = tokio::spawn(deepgram_server(listener, vec![]));
                let session = Session::start(settings(), &address);
                for _ in 0..2 {
                    session.key(true);
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    session.key(false);
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                }
                session.settle().await;
                session.quit().await;
                server.abort();
                tools.read("output")
            });
            prop_assert_eq!(output, "w0 w1 ", "second press {pause} ms after the first release");
        })
        .slow_case_ms(None)
        .check();
    }
}
