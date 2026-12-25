//! The settings window. It edits the settings file and tells the main process
//! to reload it.

use std::io::BufRead;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ComboBox, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea,
    Sense, Stroke, TextEdit, Ui, ViewportBuilder, ViewportCommand, Visuals, vec2,
};

use crate::deepgram::MAX_KEYTERMS;
use crate::keys::{self, Recorder};
use crate::platform::{self, Keyboards};
use crate::settings::{DEEPGRAM, Settings};

/// Internal: how the main process starts this window.
pub const FLAG: &str = "--settings-window";

const BACKGROUND: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x2E);
const SURFACE: Color32 = Color32::from_rgb(0x2A, 0x2A, 0x3E);
const BORDER: Color32 = Color32::from_rgb(0x3F, 0x3F, 0x5A);
const TEXT: Color32 = Color32::from_rgb(0xE4, 0xE4, 0xE7);
const MUTED: Color32 = Color32::from_rgb(0xA1, 0xA1, 0xAA);
const PRIMARY: Color32 = Color32::from_rgb(0x63, 0x66, 0xF1);
const GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const RED: Color32 = Color32::from_rgb(239, 68, 68);
const YELLOW: Color32 = Color32::from_rgb(234, 179, 8);

type Choices = &'static [(&'static str, &'static str)];

const PROVIDERS: Choices = &[
    ("groq", "Groq (whisper-large-v3-turbo)"),
    ("deepgram", "Deepgram (batch)"),
    ("deepgram-streaming", "Deepgram Streaming (live)"),
];
#[cfg(target_os = "linux")]
const SHORTCUTS: Choices = &[
    ("ctrl-shift-v", "Ctrl+Shift+V (terminal apps, default)"),
    ("shift-insert", "Shift+Insert (clipboard and primary selection)"),
    ("ctrl-v", "Ctrl+V (desktop apps)"),
];
const GROQ_MODELS: Choices = &[
    ("whisper-large-v3-turbo", "Whisper Large v3 Turbo (fast)"),
    ("whisper-large-v3", "Whisper Large v3 (accurate)"),
    ("distil-whisper-large-v3-en", "Distil Whisper Large v3 (English)"),
];
const DEEPGRAM_MODELS: Choices = &[
    ("flux-general-multi", "Flux General Multilingual (live)"),
    ("flux-general-en", "Flux General English (default, live)"),
    ("nova-3", "Nova-3 General (batch or live)"),
];
const HOTKEY_MODES: Choices =
    &[("hold", "Hold to Record"), ("toggle", "Tap to Toggle"), ("hybrid", "Hybrid (Hold or Tap)")];
const POSITIONS: Choices = &[("bottom", "Bottom of Screen"), ("top", "Top of Screen")];
const LANGUAGES: Choices = &[
    ("multi", "Multilingual (Auto-detect)"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("nl", "Dutch"),
    ("ru", "Russian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh", "Chinese"),
    ("hi", "Hindi"),
    ("ar", "Arabic"),
    ("tr", "Turkish"),
    ("pl", "Polish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
    ("id", "Indonesian"),
    ("th", "Thai"),
];
const ENHANCEMENT_MODELS: Choices = &[
    ("moonshotai/kimi-k2-instruct-0905", "Kimi K2 Instruct (0905)"),
    ("llama-3.3-70b-versatile", "Llama 3.3 70B Versatile"),
    ("llama-3.1-8b-instant", "Llama 3.1 8B Instant"),
    ("openai/gpt-oss-120b", "GPT-OSS 120B"),
    ("openai/gpt-oss-20b", "GPT-OSS 20B"),
    ("qwen/qwen3.6-27b", "Qwen3.6 27B"),
];

pub fn run() -> ExitCode {
    let logo = crate::logo();
    let icon = egui::IconData { width: logo.width(), height: logo.height(), rgba: logo.take_demultiplied() };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("VoiceWin")
            .with_app_id("voicewin")
            .with_inner_size([450.0, 600.0])
            .with_resizable(false)
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    match eframe::run_native("voicewin", options, Box::new(|cc| Ok(Box::new(Window::new(&cc.egui_ctx))))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("settings window: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Window {
    settings: Settings,
    groq_key: String,
    deepgram_key: String,
    /// One per line.
    keyterms: String,
    silence_timeout: String,
    devices: Vec<String>,
    /// Lines from the main process.
    input: Receiver<String>,
    status: (Color32, String),
    /// When to replace the status with the "ready" text.
    reset_status_at: Option<Instant>,
    recording: Option<(Keyboards, Recorder)>,
}

impl Window {
    fn new(ctx: &egui::Context) -> Self {
        style(ctx);
        let (lines, input) = channel();
        let context = ctx.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                _ = lines.send(line);
                context.request_repaint();
            }
            // The main process is gone.
            context.send_viewport_cmd(ViewportCommand::Close);
            context.request_repaint();
        });

        let settings = Settings::load();
        let hotkey = keys::hotkey_name(settings.hotkey_modifiers, settings.hotkey_virtual_key);
        let status = match Keyboards::open() {
            Some(_) => format!("Ready - Press {hotkey} to record"),
            None => platform::HOTKEY_HELP.into(),
        };
        Self {
            groq_key: settings.groq_api_key.clone().unwrap_or_default(),
            deepgram_key: settings.deepgram_api_key.clone().unwrap_or_default(),
            keyterms: settings.deepgram_keyterms.join("\n"),
            silence_timeout: settings.vad_streaming_silence_timeout_seconds.to_string(),
            settings,
            devices: platform::input_devices(),
            input,
            status: (GREEN, status),
            reset_status_at: None,
            recording: None,
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(line) = self.input.try_recv() {
            if line == "focus" {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            } else if let Some((phase, text)) = line.split_once(' ') {
                let color = match phase {
                    "1" => RED,
                    "2" => YELLOW,
                    _ => GREEN,
                };
                self.status = (color, text.into());
                self.reset_status_at = None;
            }
        }
        if let Some(at) = self.reset_status_at {
            match at.checked_duration_since(Instant::now()) {
                Some(wait) => ctx.request_repaint_after(wait),
                None => {
                    self.reset_status_at = None;
                    self.status.1 = "Ready - Press your hotkey to record".into();
                }
            }
        }
    }

    fn record_hotkey(&mut self, ctx: &egui::Context) {
        // Never read keys that are typed into another window.
        if !ctx.input(|i| i.viewport().focused.unwrap_or(true)) {
            self.recording = None;
        }
        let Some((keyboards, recorder)) = &mut self.recording else { return };
        let mut hotkey = None;
        keyboards.wait(0, |vk, down| hotkey = hotkey.or_else(|| recorder.key(vk, down)));
        if let Some((modifiers, vk)) = hotkey {
            (self.settings.hotkey_modifiers, self.settings.hotkey_virtual_key) = (modifiers, vk);
            self.recording = None;
        }
        ctx.request_repaint_after(Duration::from_millis(20));
    }

    fn save(&mut self) {
        self.status.1 = match self.try_save() {
            Ok(()) => {
                self.reset_status_at = Some(Instant::now() + Duration::from_secs(2));
                "Settings saved!".into()
            }
            Err(e) => e,
        };
    }

    fn try_save(&mut self) -> Result<(), String> {
        let s = &mut self.settings;
        s.vad_streaming_silence_timeout_seconds = self
            .silence_timeout
            .trim()
            .parse()
            .map_err(|_| "Invalid silence timeout (must be a non-negative number)")?;
        let keyterms = parse_keyterms(&self.keyterms);
        if keyterms.len() > MAX_KEYTERMS {
            return Err(format!("Too many custom words: {} (the limit is {MAX_KEYTERMS})", keyterms.len()));
        }
        if s.transcription_provider == DEEPGRAM && s.deepgram_model.starts_with("flux-") {
            return Err("Flux requires Deepgram Streaming. Select Streaming or choose Nova-3 for batch.".into());
        }
        s.groq_api_key = Some(self.groq_key.trim().into());
        s.deepgram_api_key = Some(self.deepgram_key.trim().into());
        s.deepgram_keyterms = keyterms;
        s.save().map_err(|e| format!("Error: cannot save the settings: {e}"))?;
        println!("reload");
        platform::set_autostart(s.start_with_windows)
            .map_err(|e| format!("Settings saved, but \"Start with system\" failed: {e}"))
    }

    fn form(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("VoiceWin").size(28.0).strong());
        ui.label(RichText::new("Speech-to-Text Transcription").color(MUTED));
        ui.add_space(16.0);
        self.status_card(ui);

        section(ui, "API Keys");
        ui.label("Groq API Key");
        text_field(ui, &mut self.groq_key);
        ui.add_space(6.0);
        ui.label("Deepgram API Key");
        text_field(ui, &mut self.deepgram_key);

        let s = &mut self.settings;
        section(ui, "Transcription Provider");
        choose(ui, "provider", &mut s.transcription_provider, PROVIDERS);

        #[cfg(target_os = "linux")]
        {
            section(ui, "Paste shortcut");
            choose(ui, "shortcut", &mut s.linux_paste_shortcut, SHORTCUTS);
        }
        ui.add_space(6.0);
        ui.label(
            "For live dictation, choose Deepgram Streaming and Tap to Toggle. Finalized phrases are pasted \
             as you speak. AI enhancement is skipped in streaming mode.",
        );

        section(ui, "Recording Device");
        let name = |index: i32| {
            let device = usize::try_from(index).ok().and_then(|i| self.devices.get(i));
            device.map_or("System Default", String::as_str)
        };
        combo(ui, "device", name(s.input_device_number)).show_ui(ui, |ui| {
            for index in -1..self.devices.len() as i32 {
                ui.selectable_value(&mut s.input_device_number, index, name(index));
            }
        });

        section(ui, "Groq Model");
        choose(ui, "groq-model", &mut s.groq_model, GROQ_MODELS);
        section(ui, "Deepgram Model");
        choose(ui, "deepgram-model", &mut s.deepgram_model, DEEPGRAM_MODELS);
        section(ui, "Custom Words");
        ui.label("Names and terms that Deepgram should recognise, one per line");
        ScrollArea::vertical().id_salt("keyterms").max_height(120.0).min_scrolled_height(120.0).show(ui, |ui| {
            ui.add(TextEdit::multiline(&mut self.keyterms).desired_width(f32::INFINITY).desired_rows(6));
        });

        section(ui, "Hotkey");
        self.hotkey_row(ui);

        let s = &mut self.settings;
        section(ui, "Hotkey Mode");
        choose(ui, "hotkey-mode", &mut s.hotkey_mode, HOTKEY_MODES);
        section(ui, "Overlay Position");
        choose(ui, "position", &mut s.overlay_position, POSITIONS);
        section(ui, "Language");
        choose(ui, "language", &mut s.language, LANGUAGES);

        section(ui, "AI Enhancement");
        ui.checkbox(&mut s.ai_enhancement_enabled, "Enable AI Enhancement");
        ui.add_space(6.0);
        ui.label("Enhancement Model");
        choose(ui, "enhancement-model", &mut s.ai_enhancement_model, ENHANCEMENT_MODELS);
        ui.add_space(6.0);
        ui.label("Enhancement Prompt");
        ScrollArea::vertical().id_salt("prompt").max_height(120.0).min_scrolled_height(120.0).show(ui, |ui| {
            ui.add(TextEdit::multiline(&mut s.ai_enhancement_prompt).desired_width(f32::INFINITY).desired_rows(6));
        });

        section(ui, "Streaming");
        ui.label("Auto-stop after silence (seconds, 0 = never)");
        text_field(ui, &mut self.silence_timeout);

        section(ui, "General");
        ui.checkbox(&mut s.play_sound_feedback, "Play start and stop sounds");
        ui.checkbox(&mut s.show_recording_overlay, "Show recording overlay");
        ui.checkbox(&mut s.start_with_windows, "Start with system");
        ui.checkbox(&mut s.start_minimized, "Start minimized to tray");
        ui.add_space(16.0);
        if primary_button(ui, "Save Settings", ui.available_width()).clicked() {
            self.save();
            ui.scroll_to_rect(egui::Rect::from_min_size(ui.min_rect().min, vec2(1.0, 1.0)), Some(Align::TOP));
        }
    }

    fn status_card(&self, ui: &mut Ui) {
        Frame::new().fill(SURFACE).corner_radius(8).inner_margin(16).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Status").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 5.0, self.status.0);
                });
            });
            ui.label(RichText::new(&self.status.1).color(MUTED));
        });
    }

    fn hotkey_row(&mut self, ui: &mut Ui) {
        let mut name = match &self.recording {
            Some((_, recorder)) => recorder.prompt(),
            None => keys::hotkey_name(self.settings.hotkey_modifiers, self.settings.hotkey_virtual_key),
        };
        ui.horizontal(|ui| {
            let width = ui.available_width() - 80.0 - ui.spacing().item_spacing.x;
            let field = TextEdit::singleline(&mut name).interactive(false).margin(Margin::symmetric(10, 8));
            ui.add_sized([width, 34.0], field);
            let label = if self.recording.is_some() { "Cancel" } else { "Record" };
            if primary_button(ui, label, 80.0).clicked() {
                self.recording = match self.recording.take() {
                    Some(_) => None,
                    None => {
                        let keyboards = Keyboards::open();
                        if keyboards.is_none() {
                            self.status.1 = platform::HOTKEY_HELP.into();
                        }
                        keyboards.map(|keyboards| (keyboards, Recorder::default()))
                    }
                };
                // Otherwise Space and Enter would press the button again.
                ui.memory_mut(|m| m.stop_text_input());
            }
        });
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.record_hotkey(&ctx);
        CentralPanel::default().frame(Frame::new().fill(BACKGROUND)).show(ui, |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                Frame::new().inner_margin(24).show(ui, |ui| self.form(ui));
            });
        });
    }
}

/// Also splits at commas: Deepgram would take "a, b" as one term and ignore it silently.
fn parse_keyterms(text: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for term in text.split(['\n', ',']).map(str::trim).filter(|term| !term.is_empty()) {
        if !terms.iter().any(|known| known == term) {
            terms.push(term.into());
        }
    }
    terms
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).size(16.0).strong());
    ui.add_space(2.0);
}

fn text_field(ui: &mut Ui, text: &mut String) {
    ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8)));
}

fn combo(ui: &Ui, id: &'static str, selected: &str) -> ComboBox<'static> {
    ComboBox::from_id_salt(id).width(ui.available_width()).height(320.0).selected_text(selected.to_owned())
}

fn choose(ui: &mut Ui, id: &'static str, value: &mut String, choices: Choices) {
    let selected = choices.iter().find(|(tag, _)| tag == value).map_or(value.as_str(), |(_, label)| label);
    combo(ui, id, selected).show_ui(ui, |ui| {
        for (tag, label) in choices {
            if ui.selectable_label(value == tag, *label).clicked() {
                *value = (*tag).into();
            }
        }
    });
}

fn primary_button(ui: &mut Ui, label: &str, width: f32) -> egui::Response {
    let label = RichText::new(label).strong().color(Color32::WHITE);
    ui.add_sized([width, 34.0], Button::new(label).fill(PRIMARY).corner_radius(6))
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.visuals = Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = BACKGROUND;
        v.window_fill = SURFACE;
        v.extreme_bg_color = SURFACE;
        v.text_edit_bg_color = Some(SURFACE);
        v.selection.bg_fill = PRIMARY;
        for widget in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            widget.fg_stroke = Stroke::new(1.0, TEXT);
            widget.bg_stroke = Stroke::new(1.0, BORDER);
            widget.bg_fill = SURFACE;
            widget.weak_bg_fill = SURFACE;
            widget.corner_radius = CornerRadius::same(4);
        }
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, PRIMARY);
        style.spacing.interact_size.y = 34.0;
        style.spacing.button_padding = vec2(10.0, 6.0);
        for font in style.text_styles.values_mut() {
            font.size = font.size.max(14.0);
        }
    });
}

#[cfg(test)]
mod tests {
    use tear_pbt::prelude::*;

    use super::parse_keyterms;

    #[tear_pbt::test(runs = 500)]
    fn custom_words_are_clean_and_survive_reopening_the_window() {
        let piece = gens::constant_from(["a", "B", " ", ",", "\n", "\r\n", "\t", "ü"]);
        property(gens::vec(piece, 0..=12).map(|pieces| pieces.concat()), |_, text| {
            let terms = parse_keyterms(&text);
            for (i, term) in terms.iter().enumerate() {
                prop_assert!(!term.is_empty() && term.trim() == term && !term.contains([',', '\n']));
                prop_assert!(!terms[..i].contains(term));
            }
            let letters = |s: &str| s.chars().filter(|c| c.is_alphabetic()).collect::<std::collections::BTreeSet<_>>();
            prop_assert_eq!(letters(&text), letters(&terms.concat()));
            prop_assert_eq!(parse_keyterms(&terms.join("\n")), terms);
        })
        .check();
    }
}
