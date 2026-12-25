//! `settings.json`, in the format the app has always used.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const STREAMING: &str = "deepgram-streaming";
pub const DEEPGRAM: &str = "deepgram";

const DEFAULT_PROMPT: &str = "Clean up the <TRANSCRIPT> text with minimal changes:
- Keep the exact words and phrasing - do not rephrase or rewrite
- Remove filler words (um, uh, like, you know, so, basically)
- Remove stutters and false starts
- Collapse repetitions (e.g., 'I I I think' → 'I think')
- Fix obvious transcription errors only
- Do not change sentence structure
- Do not improve word choice
- Use all lowercase letters, no capitalization at all
- Minimize punctuation, use commas sparingly, avoid periods unless absolutely necessary
- Keep it casual
- IMPORTANT: Always add a single trailing space at the end of your output
- Output only the cleaned text, nothing else";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub groq_api_key: Option<String>,
    pub deepgram_api_key: Option<String>,
    pub transcription_provider: String,
    pub groq_model: String,
    /// Index into the platform's list of input devices; -1 is the system default.
    pub input_device_number: i32,
    pub deepgram_model: String,
    /// API server. A nearby region, such as `api.eu.deepgram.com`, pastes sooner.
    pub deepgram_host: String,
    /// Names and terms that Deepgram should recognise.
    pub deepgram_keyterms: Vec<String>,
    pub linux_paste_shortcut: String,
    pub hotkey_mode: String,
    /// Windows virtual-key code, on every platform.
    pub hotkey_virtual_key: u32,
    /// Bits: 1 Ctrl, 2 Alt, 4 Shift, 8 Super.
    pub hotkey_modifiers: u32,
    pub language: String,
    pub play_sound_feedback: bool,
    pub show_recording_overlay: bool,
    pub overlay_position: String,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub ai_enhancement_enabled: bool,
    pub ai_enhancement_prompt: String,
    pub ai_enhancement_model: String,
    /// 0 disables the automatic stop.
    pub vad_streaming_silence_timeout_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            groq_api_key: None,
            deepgram_api_key: None,
            transcription_provider: STREAMING.into(),
            groq_model: "whisper-large-v3-turbo".into(),
            input_device_number: -1,
            deepgram_model: "flux-general-en".into(),
            deepgram_host: "api.deepgram.com".into(),
            deepgram_keyterms: Vec::new(),
            linux_paste_shortcut: "ctrl-shift-v".into(),
            hotkey_mode: "toggle".into(),
            hotkey_virtual_key: 165,
            hotkey_modifiers: 0,
            language: "multi".into(),
            play_sound_feedback: true,
            show_recording_overlay: true,
            overlay_position: "bottom".into(),
            start_with_windows: false,
            start_minimized: true,
            ai_enhancement_enabled: false,
            ai_enhancement_prompt: DEFAULT_PROMPT.into(),
            ai_enhancement_model: "moonshotai/kimi-k2-instruct-0905".into(),
            vad_streaming_silence_timeout_seconds: 15,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        Self::read(&path())
    }

    fn read(path: &Path) -> Self {
        let json = match std::fs::read(path) {
            Ok(json) => json,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                eprintln!("cannot read {}: {e}; using defaults", path.display());
                return Self::default();
            }
        };
        Self::parse(&json).unwrap_or_else(|e| {
            // The next save replaces the file, and with it the API keys.
            let backup = path.with_extension("json.bak");
            eprintln!("cannot parse {}: {e}; using defaults, see {}", path.display(), backup.display());
            if let Err(e) = std::fs::copy(path, &backup) {
                eprintln!("cannot write {}: {e}", backup.display());
            }
            Self::default()
        })
    }

    fn parse(json: &[u8]) -> serde_json::Result<Self> {
        let mut s: Self = match serde_json::from_slice(json) {
            Ok(settings) => settings,
            Err(_) => Self::parse_valid_fields(serde_json::from_slice(json)?)?,
        };
        if !matches!(s.deepgram_model.as_str(), "flux-general-multi" | "flux-general-en" | "nova-3") {
            s.deepgram_model = if s.transcription_provider == DEEPGRAM { "nova-3" } else { "flux-general-en" }.into();
        }
        // Flux has no batch endpoint.
        if s.transcription_provider == DEEPGRAM && s.deepgram_model.starts_with("flux-") {
            s.transcription_provider = STREAMING.into();
        }
        Ok(s)
    }

    /// Falls back to the default only for the fields that hold an invalid value.
    fn parse_valid_fields(mut fields: serde_json::Map<String, serde_json::Value>) -> serde_json::Result<Self> {
        fields.retain(|name, value| {
            let field = serde_json::Map::from_iter([(name.clone(), value.clone())]);
            let result = serde_json::from_value::<Self>(field.into());
            result.inspect_err(|e| eprintln!("invalid setting {name}: {e}; using the default")).is_ok()
        });
        serde_json::from_value(fields.into())
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
    }

    pub fn groq_key(&self) -> Option<&str> {
        self.groq_api_key.as_deref().filter(|k| !k.is_empty())
    }

    pub fn deepgram_key(&self) -> Option<&str> {
        self.deepgram_api_key.as_deref().filter(|k| !k.is_empty())
    }
}

fn path() -> PathBuf {
    crate::platform::config_dir().join("VoiceWin").join("settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn reads_files_written_by_the_dotnet_app() {
        let s = Settings::parse(
            br#"{"GroqApiKey":null,"DeepgramApiKey":"k","TranscriptionProvider":"deepgram",
                "DeepgramModel":"nova-2","HotkeyVirtualKey":163,"VadStreamingSilenceTimeoutSeconds":60,
                "AiEnhancementPrompt":"a \u2192 b","VadEnabled":true}"#,
        )
        .unwrap();
        assert_eq!(s.groq_key(), None);
        assert_eq!(s.deepgram_key(), Some("k"));
        assert_eq!(s.deepgram_model, "nova-3");
        assert_eq!(s.transcription_provider, "deepgram");
        assert_eq!(s.hotkey_virtual_key, 163);
        assert_eq!(s.vad_streaming_silence_timeout_seconds, 60);
        assert_eq!(s.ai_enhancement_prompt, "a → b");
        assert!(s.show_recording_overlay);
    }

    #[test]
    fn batch_provider_with_a_flux_model_becomes_streaming() {
        let s = Settings::parse(br#"{"TranscriptionProvider":"deepgram","DeepgramModel":"flux-general-en"}"#).unwrap();
        assert_eq!(s.transcription_provider, STREAMING);
    }

    #[test]
    fn an_unreadable_file_is_kept_as_a_backup() {
        let dir = std::env::temp_dir().join(format!("voicewin-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (path, broken) = (dir.join("settings.json"), r#"{"DeepgramApiKey":"d" "Language":"de"}"#);
        std::fs::write(&path, broken).unwrap();
        assert_eq!(Settings::read(&path), Settings::default());
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bak")).unwrap(), broken);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Every other setting survives a load, whatever one field holds.
    #[tear_pbt::test(runs = 500)]
    fn one_bad_field_does_not_lose_the_others() {
        let fields: Vec<String> = match serde_json::to_value(Settings::default()).unwrap() {
            serde_json::Value::Object(fields) => {
                fields.keys().filter(|k| !k.ends_with("ApiKey") && *k != "Language").cloned().collect()
            }
            _ => unreachable!(),
        };
        let value = gens::constant_from(["null", "-1", "0", "1.5", "true", "\"\"", "\"x\"", "[]"]);
        property((gens::constant_from(fields), value), |_, (field, value)| {
            let json = format!(r#"{{"GroqApiKey":"g","DeepgramApiKey":"d","{field}":{value},"Language":"de"}}"#);
            let settings = Settings::parse(json.as_bytes()).unwrap();
            prop_assert_eq!((settings.groq_key(), settings.deepgram_key()), (Some("g"), Some("d")));
            prop_assert_eq!(settings.language, "de");
        })
        .check();
    }

    #[tear_pbt::test]
    fn a_saved_file_loads_as_the_same_settings() {
        let provider = gens::constant_from(["groq", DEEPGRAM, STREAMING, "other"]);
        let model = gens::constant_from(["nova-3", "nova-2", "flux-general-en", "flux-general-multi"]);
        let text = || gens::string().max_len(8);
        property((provider, model, gens::vec(text(), 0..=3), text(), gens::i32_range(-1..=9)), |_, case| {
            let (provider, model, keyterms, prompt, device) = case;
            let written = Settings {
                transcription_provider: provider.into(),
                deepgram_model: model.into(),
                deepgram_keyterms: keyterms,
                ai_enhancement_prompt: prompt,
                input_device_number: device,
                ..Settings::default()
            };
            let loaded = Settings::parse(&serde_json::to_vec(&written).unwrap()).unwrap();
            let again = Settings::parse(&serde_json::to_vec(&loaded).unwrap()).unwrap();
            prop_assert_eq!(&again, &loaded);
            prop_assert_eq!(loaded.deepgram_keyterms, written.deepgram_keyterms);
            prop_assert!(loaded.transcription_provider != DEEPGRAM || loaded.deepgram_model == "nova-3");
        })
        .check();
    }
}
