//! The tray icon and the global hotkey, on one thread with a message loop.

use std::io;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::input::is_down;
use crate::Action;
use crate::hotkey::Target;
use crate::keys;
use crate::orchestrator::{Command, Phase};

const UPDATE_TRAY: u32 = WM_APP + 1;

pub fn already_running() -> bool {
    false
}

pub fn toggle_running() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub struct Shell {
    status: Sender<(Phase, String)>,
    thread: u32,
}

impl Shell {
    pub fn start(target: Arc<Target>, commands: UnboundedSender<Command>, actions: UnboundedSender<Action>) -> Self {
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        _ = HOTKEY.set((target, commands));
        let (status, updates) = channel();
        let (ready, thread) = channel();
        let run = move || {
            let mut message = MSG::default();
            // Creates this thread's message queue, so that posts to it succeed.
            unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
            _ = ready.send(unsafe { GetCurrentThreadId() });
            if let Err(e) = message_loop(&updates, actions) {
                eprintln!("no tray icon: {e}");
            }
        };
        std::thread::Builder::new().name("shell".into()).spawn(run).expect("cannot start a thread");
        Self { status, thread: thread.recv().unwrap_or(0) }
    }

    pub fn set_status(&self, phase: Phase, text: &str) {
        _ = self.status.send((phase, text.into()));
        unsafe { PostThreadMessageW(self.thread, UPDATE_TRAY, 0, 0) };
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
    }
}

fn message_loop(
    updates: &Receiver<(Phase, String)>,
    actions: UnboundedSender<Action>,
) -> Result<(), Box<dyn std::error::Error>> {
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), GetModuleHandleW(std::ptr::null()), 0) };
    if hook.is_null() {
        eprintln!("{}", super::HOTKEY_HELP);
    }

    let show = MenuItem::new("Show Settings", true, None);
    let toggle = MenuItem::new("Start/Stop Recording", true, None);
    let exit = MenuItem::new("Exit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&show, &toggle, &PredefinedMenuItem::separator(), &exit])?;
    let (show, toggle) = (show.id().clone(), toggle.id().clone());
    let clicks = actions.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        _ = clicks.send(if event.id == show {
            Action::ShowSettings
        } else if event.id == toggle {
            Action::Toggle
        } else {
            Action::Quit
        });
    })));
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::DoubleClick { .. } = event {
            _ = actions.send(Action::ShowSettings);
        }
    }));
    let icons = [icon(Phase::Idle)?, icon(Phase::Recording)?, icon(Phase::Processing)?];
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_icon(icons[0].clone())
        .with_tooltip("VoiceWin - Ready")
        .build()?;

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        if message.hwnd.is_null() && message.message == UPDATE_TRAY {
            if let Some((phase, text)) = updates.try_iter().last() {
                _ = tray.set_icon(Some(icons[phase as usize].clone()));
                _ = tray.set_tooltip(Some(format!("VoiceWin - {text}")));
            }
            continue;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    unsafe { UnhookWindowsHookEx(hook) };
    Ok(())
}

fn icon(phase: Phase) -> Result<Icon, tray_icon::BadIcon> {
    let pixmap = crate::tray_icon(phase);
    let (width, height) = (pixmap.width(), pixmap.height());
    Icon::from_rgba(pixmap.take_demultiplied(), width, height)
}

static HOTKEY: OnceLock<(Arc<Target>, UnboundedSender<Command>)> = OnceLock::new();
/// The hotkey's press was kept from other programs, so its release must be too.
static SWALLOWED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && let Some((target, commands)) = HOTKEY.get()
    {
        // For low-level keyboard hooks `lparam` points to this structure.
        let vk = unsafe { (*(lparam as *const KBDLLHOOKSTRUCT)).vkCode };
        let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if vk == target.key() {
            let swallow = if down {
                let held = keys::KEYS.iter().map(|key| key.0).filter(|&vk| keys::modifier_bit(vk) != 0 && is_down(vk));
                target.modifiers_held(held.fold(0, |bits, vk| bits | keys::modifier_bit(vk)))
            } else {
                SWALLOWED.load(Relaxed)
            };
            if swallow {
                SWALLOWED.store(down, Relaxed);
                _ = commands.send(Command::Key { down, at: Instant::now() });
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}
