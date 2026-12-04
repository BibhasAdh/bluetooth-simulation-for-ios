//! Windows input capture: low-level hooks (to swallow input while forwarding)
//! plus Raw Input (for true relative mouse deltas, buttons and wheels).

use crossbeam_channel::Sender;
use std::collections::HashSet;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::{
                GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
                RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

use crate::{keymap, tray};

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Key { usage: u8, down: bool },
    Move { dx: i32, dy: i32 },
    Button { bit: u8, down: bool },
    Wheel { v: i32, h: i32 },
    /// Forwarding state changed or app exiting: release everything.
    ReleaseAll,
}

static FORWARDING: AtomicBool = AtomicBool::new(false);
static TX: OnceLock<Sender<Event>> = OnceLock::new();
/// Keys (scan, extended) whose key-down went to the PC, so their key-up must too.
static PC_DOWN: Mutex<Option<HashSet<(u32, bool)>>> = Mutex::new(None);
static HOTKEY_LATCH: AtomicBool = AtomicBool::new(false);
static RCTRL: AtomicBool = AtomicBool::new(false);
static RALT: AtomicBool = AtomicBool::new(false);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn forwarding() -> bool {
    FORWARDING.load(Ordering::SeqCst)
}

fn send(e: Event) {
    if let Some(tx) = TX.get() {
        // Never block inside a low-level hook (that would stall PC input).
        if matches!(e, Event::ReleaseAll) {
            let _ = tx.send_timeout(e, std::time::Duration::from_millis(50));
        } else {
            let _ = tx.try_send(e);
        }
    }
}

pub fn set_forwarding(on: bool) {
    FORWARDING.store(on, Ordering::SeqCst);
    send(Event::ReleaseAll);
    let h = TRAY_HWND.load(Ordering::SeqCst);
    if h != 0 {
        tray::update(HWND(h as _), on);
    }
    log::info!(
        "forwarding {}",
        if on { "ON  (input goes to iPad; RCtrl+RAlt to return)" } else { "OFF (input goes to PC)" }
    );
}

unsafe extern "system" fn kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let extended = k.flags.0 & 0x01 != 0;
        let injected = k.flags.0 & 0x10 != 0;
        if !injected {
            let usage = keymap::usage(k.scanCode, extended);

            // Hotkey tracking (Right Ctrl + Right Alt).
            match usage {
                Some(0xE4) => RCTRL.store(down, Ordering::SeqCst),
                Some(0xE6) => RALT.store(down, Ordering::SeqCst),
                _ => {}
            }
            let both = RCTRL.load(Ordering::SeqCst) && RALT.load(Ordering::SeqCst);
            if !both {
                HOTKEY_LATCH.store(false, Ordering::SeqCst);
            } else if down && !HOTKEY_LATCH.swap(true, Ordering::SeqCst) {
                set_forwarding(!forwarding());
                return LRESULT(1);
            }
            if both && HOTKEY_LATCH.load(Ordering::SeqCst) && matches!(usage, Some(0xE4 | 0xE6)) {
                return LRESULT(1); // swallow hotkey repeats
            }

            let id = (k.scanCode, extended);
            let mut guard = PC_DOWN.lock().unwrap();
            let pc_down = guard.get_or_insert_with(HashSet::new);
            if forwarding() {
                if !down && pc_down.remove(&id) {
                    return unsafe { CallNextHookEx(None, code, wparam, lparam) };
                }
                if let Some(u) = usage {
                    send(Event::Key { usage: u, down });
                }
                return LRESULT(1);
            } else if down {
                pc_down.insert(id);
            } else {
                pc_down.remove(&id);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && forwarding() {
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if m.flags & 0x01 == 0 {
            // not injected: swallow so the PC pointer stays put
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        handle_raw_input(HRAWINPUT(lparam.0 as _));
    } else if msg == tray::WM_TRAY {
        match (lparam.0 as u32) & 0xFFFF {
            WM_LBUTTONUP => set_forwarding(!forwarding()),
            WM_RBUTTONUP | WM_CONTEXTMENU => match tray::show_menu(hwnd, forwarding()) {
                tray::ID_TOGGLE => set_forwarding(!forwarding()),
                tray::ID_AUTOSTART => tray::set_autostart(!tray::autostart_enabled()),
                tray::ID_QUIT => unsafe { PostQuitMessage(0) },
                _ => {}
            },
            _ => {}
        }
    } else if msg == TASKBAR_CREATED.load(Ordering::SeqCst) && msg != 0 {
        tray::add(hwnd, forwarding()); // Explorer restarted
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn handle_raw_input(h: HRAWINPUT) {
    if !forwarding() {
        return;
    }
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
    let n = unsafe {
        GetRawInputData(
            h,
            RID_INPUT,
            Some(&mut raw as *mut _ as *mut _),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    let m = unsafe { raw.data.mouse };
    // MOUSE_MOVE_RELATIVE == 0
    if m.usFlags.0 & 0x01 == 0 && (m.lLastX != 0 || m.lLastY != 0) {
        send(Event::Move { dx: m.lLastX, dy: m.lLastY });
    }
    let bf = unsafe { m.Anonymous.Anonymous.usButtonFlags } as u32;
    let data = unsafe { m.Anonymous.Anonymous.usButtonData } as i16 as i32;
    const BTNS: [(u32, u32, u8); 5] = [
        (0x0001, 0x0002, 0x01), // left
        (0x0004, 0x0008, 0x02), // right
        (0x0010, 0x0020, 0x04), // middle
        (0x0040, 0x0080, 0x08), // back
        (0x0100, 0x0200, 0x10), // forward
    ];
    for (dn, up, bit) in BTNS {
        if bf & dn != 0 {
            send(Event::Button { bit, down: true });
        }
        if bf & up != 0 {
            send(Event::Button { bit, down: false });
        }
    }
    let step = |d: i32| if d == 0 { 0 } else { (d / 120).clamp(-127, 127).max(if d > 0 { 1 } else { -127 }).min(if d > 0 { 127 } else { -1 }) };
    if bf & 0x0400 != 0 {
        send(Event::Wheel { v: step(data), h: 0 });
    }
    if bf & 0x0800 != 0 {
        send(Event::Wheel { v: 0, h: step(data) });
    }
}

/// Runs the hook/message loop on the current thread. Never returns until WM_QUIT.
pub fn run(tx: Sender<Event>) -> anyhow::Result<()> {
    let _ = TX.set(tx);
    unsafe {
        let hmod = GetModuleHandleW(None)?;
        let hinst = HINSTANCE(hmod.0);

        let class = w!("IpadHidCapture");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            anyhow::bail!("RegisterClassW failed");
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, w!("ipad-hid"), WINDOW_STYLE(0),
            0, 0, 0, 0, None, None, Some(hinst), None,
        )?;
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
        TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        tray::add(hwnd, false);

        let rid = [RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        }];
        RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32)?;

        let _kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), Some(hinst), 0)?;
        let _ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(hinst), 0)?;

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        FORWARDING.store(false, Ordering::SeqCst);
        TRAY_HWND.store(0, Ordering::SeqCst);
        tray::remove(hwnd);
        let _ = UnhookWindowsHookEx(_kb);
        let _ = UnhookWindowsHookEx(_ms);
    }
    Ok(())
}



