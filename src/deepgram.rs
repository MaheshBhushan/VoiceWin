//! Deepgram: live streaming over WebSocket, and batch transcription.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE: usize = 1024 * 1024;

/// Deepgram accepts at most 100 keyterms, and 500 tokens in total.
pub const MAX_KEYTERMS: usize = 100;

pub fn stream_path(model: &str, language: &str, keyterms: &[String]) -> String {
    let (model_q, language_q, keyterms_q) = (encode(model), encode(language), keyterm_query(keyterms));
    if model.starts_with("flux-") {
        let hint = if model == "flux-general-multi" && language != "multi" {
            format!("&language_hint={language_q}")
        } else {
            String::new()
        };
        return format!(
            "/v2/listen?model={model_q}&encoding=linear16&sample_rate=16000&eot_timeout_ms=1000{hint}{keyterms_q}"
        );
    }
    format!(
        "/v1/listen?model={model_q}&language={language_q}&encoding=linear16&sample_rate=16000&channels=1\
         &punctuate=true&smart_format=true&endpointing=300&interim_results=true&vad_events=true&utterance_end_ms=1000\
         {keyterms_q}"
    )
}

pub fn batch_path(model: &str, language: &str, keyterms: &[String]) -> String {
    let (model, language, keyterms) = (encode(model), encode(language), keyterm_query(keyterms));
    format!("/v1/listen?model={model}&language={language}&punctuate=true&smart_format=true{keyterms}")
}

fn keyterm_query(keyterms: &[String]) -> String {
    keyterms.iter().map(|term| format!("&keyterm={}", encode(term))).collect()
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// What one server message means for the session.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Confirmed words, ready to paste.
    pub commit: Option<String>,
    /// The whole session so far, including words that may still change.
    pub preview: Option<String>,
    pub speech: bool,
    pub error: Option<String>,
}

/// Accumulates server messages into confirmed text and a live preview.
#[derive(Default)]
pub struct Transcript {
    confirmed: String,
    /// The Flux turn in progress, and its text so far.
    turn: Option<i64>,
    pending: String,
    last_committed: Option<i64>,
}

#[derive(Deserialize)]
struct ServerMessage {
    #[serde(rename = "type")]
    kind: String,
    description: Option<String>,
    #[serde(default)]
    is_final: bool,
    channel: Option<Channel>,
    turn_index: Option<i64>,
    event: Option<String>,
    transcript: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Channel {
    Alternatives { alternatives: Vec<Alternative> },
    // Nova's SpeechStarted and UtteranceEnd carry channel indexes instead.
    Other(serde::de::IgnoredAny),
}

#[derive(Default, Deserialize)]
struct Alternative {
    #[serde(default)]
    transcript: String,
}

impl Transcript {
    pub fn apply(&mut self, json: &str) -> Update {
        let message: ServerMessage = match serde_json::from_str(json) {
            Ok(message) => message,
            Err(e) => return Update { error: Some(format!("Parse error: {e}")), ..Default::default() },
        };
        match message.kind.as_str() {
            "TurnInfo" => self.flux_turn(message),
            "Results" => {
                let Some(Channel::Alternatives { alternatives }) = message.channel else {
                    return Update::default();
                };
                let Some(Alternative { transcript }) = alternatives.into_iter().next() else {
                    return Update::default();
                };
                if message.is_final { self.commit(&transcript) } else { self.preview(&transcript) }
            }
            "SpeechStarted" | "UtteranceEnd" => Update { speech: true, ..Default::default() },
            "Error" => Update {
                error: Some(message.description.unwrap_or_else(|| "Deepgram stream error".into())),
                ..Default::default()
            },
            _ => Update::default(),
        }
    }

    /// Flux sends no EndOfTurn for the turn that is open when the stream closes.
    pub fn finish(&mut self) -> Update {
        if self.turn > self.last_committed { self.commit_turn() } else { Update::default() }
    }

    fn flux_turn(&mut self, message: ServerMessage) -> Update {
        let (Some(turn), Some(event)) = (message.turn_index, message.event) else {
            return Update::default();
        };
        if Some(turn) <= self.last_committed || Some(turn) < self.turn {
            return Update::default();
        }
        if self.turn != Some(turn) {
            self.turn = Some(turn);
            self.pending.clear();
        }
        if let Some(text) = message.transcript {
            self.pending = text;
        }
        // EagerEndOfTurn can still be revised, so only EndOfTurn commits.
        if event == "EndOfTurn" {
            return Update { speech: true, ..self.commit_turn() };
        }
        let speech = match event.as_str() {
            "StartOfTurn" | "TurnResumed" => true,
            "Update" => !self.pending.trim().is_empty(),
            _ => false,
        };
        Update { speech, ..self.preview(&self.pending) }
    }

    fn commit_turn(&mut self) -> Update {
        self.last_committed = self.turn;
        let text = std::mem::take(&mut self.pending);
        self.commit(&text)
    }

    fn commit(&mut self, text: &str) -> Update {
        let text = text.trim();
        if text.is_empty() {
            return self.preview("");
        }
        if !self.confirmed.is_empty() {
            self.confirmed.push(' ');
        }
        self.confirmed.push_str(text);
        Update { commit: Some(text.into()), preview: Some(self.confirmed.clone()), speech: true, error: None }
    }

    fn preview(&self, interim: &str) -> Update {
        let interim = interim.trim();
        let gap = if self.confirmed.is_empty() || interim.is_empty() { "" } else { " " };
        Update { preview: Some(format!("{}{gap}{interim}", self.confirmed)), ..Default::default() }
    }
}

/// An open streaming session.
pub struct Stream {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Stream {
    pub async fn connect(url: &str, api_key: &str) -> Result<Self, String> {
        let mut request = url.into_client_request().map_err(|e| format!("Connection failed: {e}"))?;
        let token = HeaderValue::from_str(&format!("Token {api_key}"))
            .map_err(|_| "Connection failed: the Deepgram API key contains invalid characters".to_string())?;
        request.headers_mut().insert("Authorization", token);

        let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
        let connector = Connector::Rustls(tls_config());
        let connecting = tokio_tungstenite::connect_async_tls_with_config(request, Some(config), true, Some(connector));
        match timeout(CONNECT_TIMEOUT, connecting).await {
            Ok(Ok((socket, _))) => Ok(Self { socket }),
            Ok(Err(tungstenite::Error::Http(response))) => {
                let reason = response.headers().get("dg-error").and_then(|reason| reason.to_str().ok());
                Err(match reason {
                    Some(reason) => format!("Connection failed: {reason}"),
                    None => format!("Connection failed: Deepgram answered {}", response.status()),
                })
            }
            Ok(Err(e)) => Err(format!("Connection failed: {e}")),
            Err(_) => Err("Connection timed out".into()),
        }
    }

    pub async fn send(&mut self, audio: Bytes) -> Result<(), String> {
        self.send_message(Message::Binary(audio)).await
    }

    /// Asks the server to send its remaining results and close.
    pub async fn finish(&mut self) -> Result<(), String> {
        self.send_message(Message::text(r#"{"type":"CloseStream"}"#)).await
    }

    async fn send_message(&mut self, message: Message) -> Result<(), String> {
        match timeout(SEND_TIMEOUT, self.socket.send(message)).await {
            Ok(result) => result.map_err(|e| format!("Send failed: {e}")),
            Err(_) => Err("Send failed: timed out".into()),
        }
    }

    /// The next text message; `None` once the stream is closed. Cancel-safe.
    pub async fn next(&mut self) -> Option<Result<String, String>> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Text(text)) => return Some(Ok(text.as_str().into())),
                Ok(Message::Close(_)) => return None,
                Ok(_) => {}
                // Flux may drop the connection without a closing handshake.
                Err(
                    tungstenite::Error::ConnectionClosed
                    | tungstenite::Error::Protocol(tungstenite::error::ProtocolError::ResetWithoutClosingHandshake),
                ) => return None,
                Err(e) => return Some(Err(format!("Stream disconnected: {e}"))),
            }
        }
    }
}

/// One shared configuration, so later connections resume the TLS session.
fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let provider = rustls::crypto::CryptoProvider::get_default().expect("installed at startup");
            let config = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .expect("the provider supports the default TLS versions");
            Arc::new(config.with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}

/// Transcribes a WAV recording. Blocks.
pub fn transcribe(
    base: &str,
    key: &str,
    model: &str,
    language: &str,
    keyterms: &[String],
    wav: &[u8],
) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Response {
        results: Results,
    }
    #[derive(Deserialize)]
    struct Results {
        channels: Vec<Alternatives>,
    }
    #[derive(Deserialize)]
    struct Alternatives {
        alternatives: Vec<Alternative>,
    }

    if model.starts_with("flux-") {
        return Err("Flux requires Deepgram Streaming; choose Nova-3 for batch.".into());
    }
    let request = crate::groq::post(&format!("{base}{}", batch_path(model, language, keyterms)))
        .header("Authorization", format!("Token {key}"))
        .header("Content-Type", "audio/wav");
    let response: Response = crate::groq::read(request.send(wav))?;
    let channel = response.results.channels.into_iter().next();
    let best = channel.and_then(|c| c.alternatives.into_iter().next()).unwrap_or_default();
    Ok(best.transcript.trim().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    fn play(messages: &[serde_json::Value]) -> (Vec<String>, Vec<String>, Transcript) {
        let mut t = Transcript::default();
        let (mut commits, mut previews) = (vec![], vec![]);
        for message in messages {
            let update = t.apply(&message.to_string());
            assert_eq!(update.error, None);
            commits.extend(update.commit);
            previews.extend(update.preview);
        }
        (commits, previews, t)
    }

    #[test]
    fn nova_commits_finals_and_previews_interims() {
        let messages: Vec<_> = [(false, "guess"), (true, "first"), (true, ""), (false, "revision"), (true, "second")]
            .iter()
            .map(|(is_final, text)| {
                serde_json::json!({"type": "Results", "is_final": is_final,
                    "channel": {"alternatives": [{"transcript": text}]}})
            })
            .collect();
        let (commits, previews, _) = play(&messages);
        assert_eq!(commits, ["first", "second"]);
        assert_eq!(previews, ["guess", "first", "first", "first revision", "first second"]);
    }

    #[test]
    fn flux_commits_each_confirmed_turn_once() {
        let messages: Vec<_> = [
            (0, "StartOfTurn", ""),
            (0, "Update", "guess"),
            (0, "EagerEndOfTurn", "guess"),
            (0, "TurnResumed", "revised"),
            (0, "EndOfTurn", "confirmed"),
            (0, "EndOfTurn", "confirmed"),
            (1, "Update", "next"),
            (1, "EndOfTurn", "next turn"),
        ]
        .iter()
        .map(|(turn, event, text)| {
            serde_json::json!({"type": "TurnInfo", "turn_index": turn, "event": event, "transcript": text})
        })
        .collect();
        let (commits, previews, mut t) = play(&messages);
        assert_eq!(commits, ["confirmed", "next turn"]);
        assert_eq!(previews, ["", "guess", "guess", "revised", "confirmed", "confirmed next", "confirmed next turn"]);
        assert_eq!(t.finish(), Update::default());
    }

    #[test]
    fn nova_speech_events_with_channel_indexes_parse() {
        let mut t = Transcript::default();
        let update = t.apply(r#"{"type":"SpeechStarted","channel":[0,1],"timestamp":9.54}"#);
        assert_eq!(update, Update { speech: true, ..Default::default() });
    }

    #[test]
    fn urls_match_the_model() {
        let flux = stream_path("flux-general-multi", "multi", &[]);
        assert!(flux.starts_with("/v2/listen?") && !flux.contains("language") && !flux.contains("smart_format"));
        assert!(stream_path("flux-general-multi", "de", &[]).contains("language_hint=de"));
        assert!(!stream_path("flux-general-en", "en", &[]).contains("language_hint"));
        assert!(stream_path("nova-3", "multi", &[]).starts_with("/v1/listen?"));
        assert!(batch_path("a&b", "en", &[]).contains("model=a%26b"));
    }

    #[test]
    fn every_url_repeats_the_keyterm_parameter() {
        let terms = ["Claude Code".to_string(), "C&A".into()];
        for path in [
            stream_path("flux-general-en", "en", &terms),
            stream_path("nova-3", "en", &terms),
            batch_path("nova-3", "en", &terms),
        ] {
            assert!(path.ends_with("&keyterm=Claude%20Code&keyterm=C%26A"), "{path}");
        }
    }

    fn words() -> Gen<String> {
        gens::vec(gens::constant_from(["a", "b", "ü", " ", ""]), 0..=4).map(|w| w.concat())
    }

    /// Every final reaches the target once, in order, whatever interims come between.
    #[tear_pbt::test(runs = 500)]
    fn nova_loses_and_repeats_nothing() {
        let message = gens::tuple((gens::bool(), words()));
        property(gens::vec(message, 0..=12), |_, messages| {
            let json: Vec<_> = messages
                .iter()
                .map(|(is_final, text)| {
                    serde_json::json!({"type": "Results", "is_final": is_final,
                        "channel": {"alternatives": [{"transcript": text}]}})
                })
                .collect();
            let (commits, previews, _) = play(&json);
            let finals = messages.iter().filter(|(is_final, _)| *is_final).map(|(_, text)| text.trim());
            let finals: Vec<_> = finals.filter(|text| !text.is_empty()).collect();
            prop_assert_eq!(&commits, &finals);
            if let Some((_, last)) = messages.last() {
                let mut shown = finals;
                if !messages.last().unwrap().0 && !last.trim().is_empty() {
                    shown.push(last.trim());
                }
                prop_assert_eq!(previews.last(), Some(&shown.join(" ")));
            }
        })
        .check();
    }

    /// Each turn commits its last text once, also with repeated and late messages
    /// and when the stream closes during a turn.
    #[tear_pbt::test(runs = 500)]
    fn flux_commits_the_last_text_of_every_turn() {
        let update = gens::tuple((gens::constant_from(["Update", "EagerEndOfTurn", "TurnResumed"]), words()));
        let turn = gens::tuple((gens::vec(update, 0..=3), words(), gens::bool()));
        property((gens::vec(turn, 0..=5), gens::bool()), |_, (turns, last_is_open)| {
            let (mut messages, mut expected) = (vec![], vec![]);
            let count = turns.len();
            let mut send = |turn: usize, event: &str, text: &str| {
                messages.push(serde_json::json!(
                    {"type": "TurnInfo", "turn_index": turn, "event": event, "transcript": text}));
            };
            for (i, (updates, end, repeat)) in turns.iter().enumerate() {
                send(i, "StartOfTurn", "");
                for (event, text) in updates {
                    send(i, event, text);
                }
                if i + 1 == count && last_is_open {
                    expected.push(updates.last().map_or("", |(_, text)| text.trim()));
                    break;
                }
                send(i, "EndOfTurn", end);
                if *repeat {
                    send(i, "EndOfTurn", "late");
                    send(i, "Update", "late");
                }
                expected.push(end.trim());
            }
            let (mut commits, _, mut transcript) = play(&messages);
            commits.extend(transcript.finish().commit);
            expected.retain(|text| !text.is_empty());
            prop_assert_eq!(commits, expected);
            prop_assert_eq!(transcript.finish(), Update::default(), "finished twice");
        })
        .check();
    }

    #[tear_pbt::test]
    fn keyterms_survive_url_encoding() {
        property(gens::string().max_len(12), |_, term| {
            let encoded = encode(&term);
            prop_assert!(encoded.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~%".contains(&b)));
            let mut bytes = encoded.bytes();
            let mut decoded = Vec::new();
            while let Some(b) = bytes.next() {
                decoded.push(if b == b'%' {
                    let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
                    u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap()
                } else {
                    b
                });
            }
            prop_assert_eq!(String::from_utf8(decoded).unwrap(), term);
        })
        .check();
    }
}
