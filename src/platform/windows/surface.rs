//! A transparent, click-through window above all others.

use std::error::Error;
use std::io;
use std::ptr::{null, null_mut};

use tiny_skia::{BlendMode, FilterQuality, Pixmap, PixmapPaint, Transform};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::wide;
use crate::platform::WorkArea;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn last_error() -> Box<dyn Error> {
    io::Error::last_os_error().into()
}

pub struct Surface {
    window: HWND,
    /// The whole window; layered windows are updated as one image.
    canvas: Option<Pixmap>,
}

impl Surface {
    pub fn open() -> Result<Self> {
        let class_name = wide("VoiceWinOverlay");
        let window = unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: instance,
                lpszClassName: class_name.as_ptr(),
                ..Default::default()
            };
            // Fails harmlessly if the class exists from an earlier window.
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if window.is_null() {
            return Err(last_error());
        }
        Ok(Self { window, canvas: None })
    }

    pub fn work_area(&self) -> Result<WorkArea> {
        let mut area = RECT::default();
        if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) } == 0 {
            return Err(last_error());
        }
        Ok(WorkArea {
            x: area.left,
            y: area.top,
            width: (area.right - area.left) as u32,
            height: (area.bottom - area.top) as u32,
            scale: unsafe { GetDpiForSystem() } as f32 / 96.0,
        })
    }

    pub fn show(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        self.canvas = Pixmap::new(width, height);
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        match unsafe { SetWindowPos(self.window, HWND_TOPMOST, x, y, width as i32, height as i32, flags) } {
            0 => Err(last_error()),
            _ => Ok(()),
        }
    }

    pub fn hide(&mut self) -> Result<()> {
        unsafe { ShowWindow(self.window, SW_HIDE) };
        self.canvas = None;
        Ok(())
    }

    /// Replaces the pixels under `image`, transparency included.
    pub fn put(&mut self, image: Pixmap, x: i32, y: i32) -> Result<()> {
        self.pump_messages();
        let Some(canvas) = &mut self.canvas else { return Ok(()) };
        let paint = PixmapPaint { opacity: 1.0, blend_mode: BlendMode::Source, quality: FilterQuality::Nearest };
        canvas.draw_pixmap(x, y, image.as_ref(), &paint, Transform::identity(), None);
        present(self.window, canvas)
    }

    fn pump_messages(&self) {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, self.window, 0, 0, PM_REMOVE) } != 0 {
            unsafe { DispatchMessageW(&message) };
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.window) };
    }
}

fn present(window: HWND, canvas: &Pixmap) -> Result<()> {
    let (width, height) = (canvas.width() as i32, canvas.height() as i32);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top row first.
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let screen = GetDC(null_mut());
        let memory = CreateCompatibleDC(screen);
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let result = if bitmap.is_null() {
            Err(last_error())
        } else {
            let target = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), (width * height) as usize);
            for (target, &[r, g, b, a]) in target.iter_mut().zip(canvas.data().as_chunks().0) {
                *target = [b, g, r, a];
            }
            let previous = SelectObject(memory, bitmap);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let (size, origin) = (SIZE { cx: width, cy: height }, POINT { x: 0, y: 0 });
            let updated = UpdateLayeredWindow(window, screen, null(), &size, memory, &origin, 0, &blend, ULW_ALPHA);
            let result = if updated == 0 { Err(last_error()) } else { Ok(()) };
            SelectObject(memory, previous);
            DeleteObject(bitmap);
            result
        };
        DeleteDC(memory);
        ReleaseDC(null_mut(), screen);
        result
    }
}
