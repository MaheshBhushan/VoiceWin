//! The recording overlay: a status pill with level bars, and the live
//! transcript below it. It runs on its own thread and draws in software.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Rect, Stroke, Transform};

use crate::orchestrator::{Event, Phase};
use crate::platform::{Surface, WorkArea};
use crate::settings::Settings;

const TICK: Duration = Duration::from_millis(50);
/// How long the result stays readable after a session.
const LINGER: Duration = Duration::from_millis(1500);

// Layout, in logical pixels.
const PILL_HEIGHT: f32 = 42.0;
const PILL_PADDING: f32 = 17.0;
const GAP: f32 = 12.0;
const BARS_WIDTH: f32 = 32.0;
const PANEL_GAP: f32 = 8.0;
const PANEL_PADDING: (f32, f32) = (17.0, 13.0);
const PANEL_WIDTH: f32 = 440.0;
const TRANSCRIPT_LINE: f32 = 20.0;
const TRANSCRIPT_LINES: f32 = 8.0;
const WINDOW_WIDTH: f32 = 900.0;
const WINDOW_HEIGHT: f32 = PILL_HEIGHT + PANEL_GAP + 2.0 * PANEL_PADDING.1 + TRANSCRIPT_LINES * TRANSCRIPT_LINE;
const EDGE_MARGIN: f32 = 20.0;
const MAX_LABEL: usize = 100;

const BAR_MIN: f32 = 4.0;
const BAR_MAX: f32 = 24.0;

type Rgba = [u8; 4];
const PILL_FILL: Rgba = [0x1E, 0x1E, 0x2E, 0xCC];
const PANEL_FILL: Rgba = [0x1E, 0x1E, 0x2E, 0xED];
const BORDER: Rgba = [0x3F, 0x3F, 0x5A, 0xFF];
const ACCENT: Rgba = [0x63, 0x66, 0xF1, 0xFF];
const LABEL: Rgba = [0xE4, 0xE4, 0xE7, 0xFF];
const TRANSCRIPT: Rgba = [0xF4, 0xF4, 0xF5, 0xFF];
const REC: Rgba = [0xEF, 0x44, 0x44, 0xFF];
const LIVE: Rgba = [0x22, 0xC5, 0x5E, 0xFF];

enum Message {
    Event(Event),
    Configure { enabled: bool, top: bool },
}

pub struct Overlay {
    messages: Sender<Message>,
    level: Arc<AtomicU32>,
}

impl Overlay {
    pub fn start(settings: &Settings) -> Self {
        let (messages, inbox) = channel();
        let level = Arc::new(AtomicU32::new(0));
        let shared_level = level.clone();
        std::thread::Builder::new()
            .name("overlay".into())
            .spawn(move || State::new(shared_level).run(&inbox))
            .expect("cannot start a thread");
        let overlay = Self { messages, level };
        overlay.configure(settings);
        overlay
    }

    pub fn configure(&self, settings: &Settings) {
        let top = settings.overlay_position == "top";
        _ = self.messages.send(Message::Configure { enabled: settings.show_recording_overlay, top });
    }

    pub fn event(&self, event: &Event) {
        match event {
            // Sampled by the animation, so it need not wake the thread.
            Event::Level(level) => self.level.store(level.to_bits(), Relaxed),
            _ => _ = self.messages.send(Message::Event(event.clone())),
        }
    }
}

struct State {
    enabled: bool,
    top: bool,
    level: Arc<AtomicU32>,
    renderer: Renderer,
    surface: Option<Surface>,
    /// Set while the overlay is on screen.
    shown: Option<WorkArea>,
    hide_at: Option<Instant>,
    recording: bool,
    view: View,
    pill_width: u32,
    noise: u32,
    fading: bool,
}

impl State {
    fn new(level: Arc<AtomicU32>) -> Self {
        Self {
            enabled: true,
            top: false,
            level,
            renderer: Renderer::new(),
            surface: None,
            shown: None,
            hide_at: None,
            recording: false,
            view: View::default(),
            pill_width: 0,
            noise: 0x9E37_79B9,
            fading: true,
        }
    }

    fn run(mut self, inbox: &Receiver<Message>) {
        loop {
            let message = if self.shown.is_some() {
                match inbox.recv_timeout(TICK) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match inbox.recv() {
                    Ok(message) => Some(message),
                    Err(_) => return,
                }
            };
            let result = match message {
                Some(message) => self.handle(message),
                None => self.tick(),
            };
            if let Err(e) = result {
                // Reconnects at the next recording, for example after XWayland restarted.
                eprintln!("overlay unavailable: {e}");
                (self.surface, self.shown) = (None, None);
            }
        }
    }

    fn handle(&mut self, message: Message) -> Result<(), Box<dyn Error>> {
        let event = match message {
            Message::Configure { enabled, top } => {
                (self.enabled, self.top) = (enabled, top);
                return Ok(());
            }
            Message::Event(event) => event,
        };
        match event {
            Event::Started { live } => {
                self.view = View { label: "Recording".into(), live, ..View::default() };
                self.hide_at = None;
                self.recording = true;
                return if self.enabled { self.show() } else { Ok(()) };
            }
            Event::Status(phase, text) => {
                self.recording = phase == Phase::Recording;
                if phase == Phase::Idle {
                    self.hide_at = Some(Instant::now() + LINGER);
                }
                self.view.label = shorten(&text);
            }
            Event::Note(text) => self.view.label = shorten(&text),
            Event::Speaking(speaking) => {
                self.view.label = if speaking { "Recording" } else { "Listening" }.into();
            }
            Event::Transcript(text) => {
                if text != self.view.transcript {
                    self.view.transcript = text;
                    return self.draw();
                }
                return Ok(());
            }
            Event::Level(_) => {}
        }
        self.draw_pill()
    }

    fn show(&mut self) -> Result<(), Box<dyn Error>> {
        let surface = match &mut self.surface {
            Some(surface) => surface,
            None => self.surface.insert(Surface::open()?),
        };
        let area = surface.work_area()?;
        let (width, height) = window_size(area);
        let margin = (EDGE_MARGIN * area.scale) as i32;
        let x = area.x + (area.width.saturating_sub(width) / 2) as i32;
        let y = if self.top { area.y + margin } else { area.y + area.height as i32 - height as i32 - margin };
        surface.show(x, y, width, height)?;
        self.shown = Some(area);
        self.draw()
    }

    fn tick(&mut self) -> Result<(), Box<dyn Error>> {
        if self.hide_at.is_some_and(|at| at <= Instant::now()) {
            self.hide_at = None;
            self.shown = None;
            return self.surface.as_mut().map_or(Ok(()), Surface::hide);
        }
        let level = f32::from_bits(self.level.load(Relaxed));
        for bar in &mut self.view.bars {
            let target = if self.recording {
                // xorshift32: cheap jitter so that the bars differ.
                self.noise ^= self.noise << 13;
                self.noise ^= self.noise >> 17;
                self.noise ^= self.noise << 5;
                let jitter = (self.noise % 1000) as f32 / 125.0 - 4.0;
                (BAR_MIN + level * 16.0 + jitter).clamp(BAR_MIN, BAR_MAX)
            } else {
                BAR_MIN
            };
            *bar += (target - *bar) * 0.3;
        }
        let step = if self.fading { -0.02 } else { 0.02 };
        self.view.mode_opacity = (self.view.mode_opacity + step).clamp(0.3, 1.0);
        if self.view.mode_opacity <= 0.3 || self.view.mode_opacity >= 1.0 {
            self.fading = !self.fading;
        }
        self.draw_pill()
    }

    /// Redraws everything, for a new layout or transcript.
    fn draw(&mut self) -> Result<(), Box<dyn Error>> {
        let (Some(area), Some(surface)) = (self.shown, &mut self.surface) else { return Ok(()) };
        let frame = self.renderer.frame(&self.view, area, self.top);
        self.pill_width = self.renderer.pill_width(&self.view, area);
        surface.put(frame, 0, 0)
    }

    /// Redraws only the pill, which changes with every animation step.
    fn draw_pill(&mut self) -> Result<(), Box<dyn Error>> {
        let (Some(area), Some(surface)) = (self.shown, &mut self.surface) else { return Ok(()) };
        let width = self.renderer.pill_width(&self.view, area);
        // Wide enough to erase the previous pill as well.
        let strip = width.max(self.pill_width);
        self.pill_width = width;
        let mut image = pixmap(strip, scaled(PILL_HEIGHT, area.scale));
        self.renderer.pill(&mut image, &self.view, area.scale, ((strip - width) / 2) as f32, 0.0, width as f32);
        let (window_width, window_height) = window_size(area);
        let y = self.renderer.pill_y(&self.view, area, self.top, window_height);
        surface.put(image, ((window_width - strip) / 2) as i32, y as i32)
    }
}

/// Everything the overlay displays.
#[derive(Clone)]
struct View {
    label: String,
    live: bool,
    transcript: String,
    bars: [f32; 5],
    mode_opacity: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { label: String::new(), live: false, transcript: String::new(), bars: [BAR_MIN; 5], mode_opacity: 1.0 }
    }
}

struct Renderer {
    fonts: FontSystem,
    glyphs: SwashCache,
    transcript: Option<(String, Buffer)>,
}

impl Renderer {
    fn new() -> Self {
        Self { fonts: FontSystem::new(), glyphs: SwashCache::new(), transcript: None }
    }

    fn frame(&mut self, view: &View, area: WorkArea, top: bool) -> Pixmap {
        let scale = area.scale;
        let (width, height) = window_size(area);
        let mut image = pixmap(width, height);
        let pill_width = self.pill_width(view, area);
        let pill_y = self.pill_y(view, area, top, height);
        self.pill(&mut image, view, scale, ((width - pill_width) / 2) as f32, pill_y as f32, pill_width as f32);

        let panel_height = self.panel_height(view, area);
        if panel_height > 0 {
            let panel_width = panel_width(area);
            let x = ((width - panel_width) / 2) as f32;
            let y = (pill_y + scaled(PILL_HEIGHT + PANEL_GAP, scale)) as f32;
            rounded_box(&mut image, x, y, panel_width as f32, panel_height as f32, 14.0 * scale, PANEL_FILL, scale);
            let clip_top = y + PANEL_PADDING.1 * scale;
            let clip_bottom = y + panel_height as f32 - PANEL_PADDING.1 * scale;
            if let Some((_, buffer)) = &mut self.transcript {
                // Keep the newest line in sight.
                let offset = clip_bottom - text_height(buffer);
                let origin = (x + PANEL_PADDING.0 * scale, offset);
                draw_text(
                    &mut image,
                    buffer,
                    &mut self.fonts,
                    &mut self.glyphs,
                    origin,
                    TRANSCRIPT,
                    (clip_top, clip_bottom),
                );
            }
        }
        image
    }

    fn pill(&mut self, image: &mut Pixmap, view: &View, scale: f32, x: f32, y: f32, width: f32) {
        let height = (PILL_HEIGHT * scale).round();
        rounded_box(image, x, y, width, height, height / 2.0, PILL_FILL, scale);
        let mut cursor = x + PILL_PADDING * scale;
        for (i, bar) in view.bars.iter().enumerate() {
            let left = cursor + i as f32 * 7.0 * scale;
            let bottom = y + (PILL_HEIGHT / 2.0 + 12.0) * scale;
            fill_rounded(image, left, bottom - bar * scale, 4.0 * scale, bar * scale, 2.0 * scale, ACCENT);
        }
        cursor += (BARS_WIDTH + GAP) * scale;
        let (label, mode) = self.pill_texts(view, scale);
        let clip = (y, y + height);
        for (mut buffer, color) in [label, mode] {
            let origin = (cursor, y + (height - text_height(&buffer)) / 2.0);
            cursor += text_width(&buffer) + GAP * scale;
            draw_text(image, &mut buffer, &mut self.fonts, &mut self.glyphs, origin, color, clip);
        }
    }

    fn pill_texts(&mut self, view: &View, scale: f32) -> ((Buffer, Rgba), (Buffer, Rgba)) {
        let (mode, mut color) = if view.live { ("LIVE", LIVE) } else { ("REC", REC) };
        color[3] = (view.mode_opacity * 255.0) as u8;
        let label = self.text(&view.label, 13.0 * scale, 18.0 * scale, Weight::MEDIUM, None);
        let mode = self.text(mode, 10.0 * scale, 14.0 * scale, Weight::BOLD, None);
        ((label, LABEL), (mode, color))
    }

    fn pill_width(&mut self, view: &View, area: WorkArea) -> u32 {
        let ((label, _), (mode, _)) = self.pill_texts(view, area.scale);
        let fixed = (2.0 * PILL_PADDING + BARS_WIDTH + 2.0 * GAP) * area.scale;
        ((fixed + text_width(&label) + text_width(&mode)).ceil() as u32).min(window_size(area).0)
    }

    fn pill_y(&mut self, view: &View, area: WorkArea, top: bool, window_height: u32) -> u32 {
        if top {
            return 0;
        }
        let below = match self.panel_height(view, area) {
            0 => 0,
            panel => panel + scaled(PANEL_GAP, area.scale),
        };
        window_height.saturating_sub(below + scaled(PILL_HEIGHT, area.scale))
    }

    /// 0 while there is no transcript.
    fn panel_height(&mut self, view: &View, area: WorkArea) -> u32 {
        if view.transcript.trim().is_empty() {
            return 0;
        }
        let scale = area.scale;
        if self.transcript.as_ref().is_none_or(|(text, _)| *text != view.transcript) {
            let wrap = panel_width(area) as f32 - 2.0 * PANEL_PADDING.0 * scale;
            let buffer = self.text(&view.transcript, 15.0 * scale, TRANSCRIPT_LINE * scale, Weight::NORMAL, Some(wrap));
            self.transcript = Some((view.transcript.clone(), buffer));
        }
        let text = self.transcript.as_ref().map_or(0.0, |(_, buffer)| text_height(buffer));
        let visible = text.min(TRANSCRIPT_LINES * TRANSCRIPT_LINE * scale);
        (visible + 2.0 * PANEL_PADDING.1 * scale).floor() as u32
    }

    fn text(&mut self, text: &str, size: f32, line: f32, weight: Weight, wrap: Option<f32>) -> Buffer {
        let mut buffer = Buffer::new_empty(Metrics::new(size, line));
        buffer.set_wrap(if wrap.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(wrap, None);
        let attributes = Attrs::new().family(Family::SansSerif).weight(weight);
        buffer.set_text(text, &attributes, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer
    }
}

fn shorten(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(MAX_LABEL) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.into(),
    }
}

fn scaled(length: f32, scale: f32) -> u32 {
    (length * scale).round() as u32
}

fn window_size(area: WorkArea) -> (u32, u32) {
    (scaled(WINDOW_WIDTH, area.scale).min(area.width), scaled(WINDOW_HEIGHT, area.scale))
}

fn panel_width(area: WorkArea) -> u32 {
    scaled(PANEL_WIDTH, area.scale).min(area.width.saturating_sub(scaled(40.0, area.scale)).max(1))
}

fn pixmap(width: u32, height: u32) -> Pixmap {
    Pixmap::new(width.max(1), height.max(1)).expect("overlay sizes are small and positive")
}

fn text_width(buffer: &Buffer) -> f32 {
    buffer.layout_runs().map(|run| run.line_w).fold(0.0, f32::max)
}

fn text_height(buffer: &Buffer) -> f32 {
    buffer.layout_runs().count() as f32 * buffer.metrics().line_height
}

fn color([r, g, b, a]: Rgba) -> Color {
    Color::from_rgba8(r, g, b, a)
}

#[allow(clippy::too_many_arguments)]
fn rounded_box(image: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba, border: f32) {
    let half = border / 2.0;
    fill_rounded(image, x, y, w, h, radius, fill);
    if let Some(path) = rounded_path(x + half, y + half, w - border, h - border, radius - half) {
        let mut paint = Paint::default();
        paint.set_color(color(BORDER));
        let stroke = Stroke { width: border, ..Stroke::default() };
        image.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn fill_rounded(image: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba) {
    if let Some(path) = rounded_path(x, y, w, h, radius) {
        let mut paint = Paint::default();
        paint.set_color(color(fill));
        image.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn rounded_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<tiny_skia::Path> {
    let rect = Rect::from_xywh(x, y, w, h)?;
    let (l, t, r, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let radius = radius.min(w / 2.0).min(h / 2.0);
    // Distance of the control points that makes a cubic curve match a quarter circle.
    let k = radius * (1.0 - 0.552_285);
    let mut path = PathBuilder::new();
    path.move_to(l + radius, t);
    path.line_to(r - radius, t);
    path.cubic_to(r - k, t, r, t + k, r, t + radius);
    path.line_to(r, b - radius);
    path.cubic_to(r, b - k, r - k, b, r - radius, b);
    path.line_to(l + radius, b);
    path.cubic_to(l + k, b, l, b - k, l, b - radius);
    path.line_to(l, t + radius);
    path.cubic_to(l, t + k, l + k, t, l + radius, t);
    path.close();
    path.finish()
}

/// Draws text at `origin`, limited to the rows between `clip.0` and `clip.1`.
fn draw_text(
    image: &mut Pixmap,
    buffer: &mut Buffer,
    fonts: &mut FontSystem,
    glyphs: &mut SwashCache,
    origin: (f32, f32),
    [r, g, b, a]: Rgba,
    clip: (f32, f32),
) {
    let (width, height) = (image.width() as i32, image.height() as i32);
    let (left, top) = (origin.0.round() as i32, origin.1.round() as i32);
    let (clip_top, clip_bottom) = ((clip.0 as i32).max(0), (clip.1.ceil() as i32).min(height));
    let pixels = image.pixels_mut();
    buffer.draw(fonts, glyphs, cosmic_text::Color::rgba(r, g, b, a), |x, y, w, h, color| {
        let source = color.as_rgba();
        for py in (top + y).max(clip_top)..(top + y + h as i32).min(clip_bottom) {
            for px in (left + x).max(0)..(left + x + w as i32).min(width) {
                let pixel = &mut pixels[(py * width + px) as usize];
                *pixel = blend(*pixel, source);
            }
        }
    });
}

/// Source-over on a premultiplied pixel.
fn blend(under: PremultipliedColorU8, [r, g, b, a]: Rgba) -> PremultipliedColorU8 {
    let alpha = u32::from(a);
    let mix = |over: u8, under: u8| ((u32::from(over) * alpha + u32::from(under) * (255 - alpha) + 127) / 255) as u8;
    let result_alpha = mix(255, under.alpha());
    let channel = |over, under| mix(over, under).min(result_alpha);
    PremultipliedColorU8::from_rgba(
        channel(r, under.red()),
        channel(g, under.green()),
        channel(b, under.blue()),
        result_alpha,
    )
    .unwrap_or(under)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn long_messages_are_cut_at_a_character_boundary() {
        assert_eq!(shorten("short\nsecond line"), "short");
        let long = "ü".repeat(MAX_LABEL + 1);
        assert_eq!(shorten(&long).chars().count(), MAX_LABEL + 1);
    }

    #[test]
    fn layout_fits_every_position_and_small_screens() {
        let mut renderer = Renderer::new();
        let view = View { label: "x".repeat(300), transcript: "word ".repeat(400), ..View::default() };
        for (width, scale) in [(1920, 1.0), (1280, 2.5), (200, 1.0)] {
            let area = WorkArea { x: 0, y: 0, width, height: 720, scale };
            for top in [true, false] {
                let frame = renderer.frame(&view, area, top);
                let bottom = renderer.pill_y(&view, area, top, frame.height())
                    + scaled(PILL_HEIGHT + PANEL_GAP, scale)
                    + renderer.panel_height(&view, area);
                assert!(bottom <= frame.height() + 1, "{bottom} > {}", frame.height());
                assert!(renderer.pill_width(&view, area) <= frame.width());
            }
        }
    }

    #[tear_pbt::test(runs = 60)]
    fn any_text_draws_inside_the_window() {
        let text =
            |len| gens::string_of(gens::constant_from(['a', 'W', ' ', '\n', '\t', 'ü', '語', '🙂', 'ع']), 0..=len);
        let scale = gens::constant_from([1.0f32, 1.25, 1.5, 2.0, 3.0]);
        let mut renderer = Renderer::new();
        property((text(150), text(400), gens::u32_range(1..=2000), scale, gens::bool()), move |_, case| {
            let (label, transcript, width, scale, top) = case;
            let view = View { label: shorten(&label), transcript, ..View::default() };
            let area = WorkArea { x: 0, y: 0, width, height: 1080, scale };
            let frame = renderer.frame(&view, area, top);
            let bottom = renderer.pill_y(&view, area, top, frame.height())
                + scaled(PILL_HEIGHT, scale)
                + match renderer.panel_height(&view, area) {
                    0 => 0,
                    panel => panel + scaled(PANEL_GAP, scale),
                };
            prop_assert!(bottom <= frame.height() + 1, "{bottom} > {}", frame.height());
            prop_assert!(renderer.pill_width(&view, area) <= frame.width());
        })
        .slow_case_ms(None)
        .check();
    }
}
