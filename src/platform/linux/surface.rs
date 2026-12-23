//! A transparent, click-through X11 window above all others. Wayland
//! compositors show it through XWayland, which also lets it choose its place.

use std::error::Error;

use tiny_skia::Pixmap;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::platform::WorkArea;

const DEPTH: u8 = 32;

pub struct Surface {
    connection: RustConnection,
    root: Window,
    window: Window,
    gc: Gcontext,
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

impl Surface {
    pub fn open() -> Result<Self> {
        let (connection, screen) = RustConnection::connect(None)?;
        let screen = &connection.setup().roots[screen];
        let root = screen.root;
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == DEPTH)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == VisualClass::TRUE_COLOR)
            .ok_or("the X server has no transparent windows")?
            .visual_id;
        let (window, gc, colormap) = (connection.generate_id()?, connection.generate_id()?, connection.generate_id()?);
        connection.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        let attributes = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colormap)
            // Unmanaged: no decorations, no focus, no taskbar entry, always on top.
            .override_redirect(1);
        connection.create_window(DEPTH, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, visual, &attributes)?;
        for (property, value) in
            [(AtomEnum::WM_NAME, &b"VoiceWin overlay"[..]), (AtomEnum::WM_CLASS, b"voicewin\0voicewin\0")]
        {
            connection.change_property8(PropMode::REPLACE, window, property, AtomEnum::STRING, value)?;
        }
        connection.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0))?;
        // An empty input shape lets clicks through.
        connection.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[])?;
        connection.flush()?;
        Ok(Self { connection, root, window, gc })
    }

    pub fn work_area(&self) -> Result<WorkArea> {
        let c = &self.connection;
        let monitors = c.randr_get_monitors(self.root, true)?.reply()?.monitors;
        let monitor = monitors.iter().find(|m| m.primary).or(monitors.first()).ok_or("no monitor")?;
        let (mut left, mut top) = (i32::from(monitor.x), i32::from(monitor.y));
        let (mut right, mut bottom) = (left + i32::from(monitor.width), top + i32::from(monitor.height));

        let property = c.intern_atom(false, b"_NET_WORKAREA")?.reply()?.atom;
        let area = c.get_property(false, self.root, property, AtomEnum::CARDINAL, 0, 4)?.reply()?;
        if let Some([x, y, w, h]) = area.value32().map(|v| v.map(|n| n as i32).collect::<Vec<_>>()).as_deref() {
            let clipped = (left.max(*x), top.max(*y), right.min(x + w), bottom.min(y + h));
            if clipped.0 < clipped.2 && clipped.1 < clipped.3 {
                (left, top, right, bottom) = clipped;
            }
        }

        let resources = x11rb::resource_manager::new_from_default(c)?;
        let dpi: f32 = resources.get_string("Xft.dpi", "").and_then(|dpi| dpi.parse().ok()).unwrap_or(96.0);
        Ok(WorkArea {
            x: left,
            y: top,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
            scale: (dpi / 96.0).clamp(0.5, 4.0),
        })
    }

    pub fn show(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        let place = ConfigureWindowAux::new().x(x).y(y).width(width).height(height).stack_mode(StackMode::ABOVE);
        self.connection.configure_window(self.window, &place)?;
        self.connection.map_window(self.window)?;
        Ok(self.connection.flush()?)
    }

    pub fn hide(&mut self) -> Result<()> {
        self.connection.unmap_window(self.window)?;
        Ok(self.connection.flush()?)
    }

    /// Replaces the pixels under `image`, transparency included.
    pub fn put(&mut self, image: Pixmap, x: i32, y: i32) -> Result<()> {
        while self.connection.poll_for_event()?.is_some() {}
        let (width, height) = (image.width(), image.height());
        let mut data = image.take();
        for pixel in data.chunks_exact_mut(4) {
            pixel.swap(0, 2); // RGBA to BGRA
        }
        let stride = width as usize * 4;
        let rows_per_request = ((self.connection.maximum_request_bytes() - 64) / stride).max(1);
        for (i, rows) in data.chunks(stride * rows_per_request).enumerate() {
            self.connection.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                width as u16,
                (rows.len() / stride) as u16,
                x as i16,
                (y as usize + i * rows_per_request) as i16,
                0,
                DEPTH,
                rows,
            )?;
        }
        debug_assert!(height > 0);
        Ok(self.connection.flush()?)
    }
}
