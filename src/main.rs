#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ble;
mod capture;
mod keymap;
mod reports;
mod tray;

use anyhow::Result;
use capture::Event;
use crossbeam_channel::{RecvTimeoutError, bounded};
use std::time::Duration;

/// `--swap-ctrl-cmd`: Ctrl acts as Command on the iPad (Ctrl+C -> Cmd+C).
fn remap(usage: u8, swap: bool) -> u8 {
    if !swap {
        return usage;
    }
    match usage {
        0xE0 => 0xE3, // L-Ctrl -> L-GUI
        0xE4 => 0xE7, // R-Ctrl -> R-GUI
        0xE3 => 0xE0, // L-Win  -> L-Ctrl
        0xE7 => 0xE4,
        u => u,
    }
}

/// Maximum mouse report rate. Motion arriving faster is added up and sent in
/// the next report, so the Bluetooth queue cannot grow without bound.
const MOUSE_MAX_HZ: u64 = 120;
const MOUSE_INTERVAL: Duration = Duration::from_micros(1_000_000 / MOUSE_MAX_HZ);

#[derive(Default)]
struct State {
    last_mouse: Option<std::time::Instant>,
    mods: u8,
    keys: Vec<u8>,
    buttons: u8,
    dx: i32,
    dy: i32,
    wheel: i32,
    pan: i32,
}

impl State {
    fn mouse_dirty(&self) -> bool {
        self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0
    }

    /// Time until the next motion report is allowed (zero if due now).
    fn mouse_wait(&self) -> Duration {
        self.last_mouse
            .map_or(Duration::ZERO, |t| MOUSE_INTERVAL.saturating_sub(t.elapsed()))
    }

    /// Motion flushes (`force` = false) are limited to MOUSE_MAX_HZ and by the
    /// BLE queue: if not due or the queue is full, the deltas stay accumulated
    /// and go out merged later. Forced flushes (clicks) are never delayed.
    fn flush_mouse(&mut self, p: &ble::HidPeripheral, force: bool) {
        if !force && !self.mouse_wait().is_zero() {
            return;
        }
        if p.send_mouse(&reports::mouse(self.buttons, self.dx, self.dy, self.wheel, self.pan), force) {
            (self.dx, self.dy, self.wheel, self.pan) = (0, 0, 0, 0);
            self.last_mouse = Some(std::time::Instant::now());
        }
    }
}

fn msgbox(text: &str, icon: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) {
    use windows::{Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW}, core::HSTRING};
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("iPad HID"), MB_OK | icon) };
}

fn main() {
    use windows::Win32::{Foundation::{ERROR_ALREADY_EXISTS, GetLastError}, System::Threading::CreateMutexW,
        UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION}};
    let _single = unsafe { CreateMutexW(None, true, windows::core::w!("Local\\IpadHidSingleton")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        msgbox("iPad HID is already running. Look for its icon in the taskbar tray (click ^ for hidden icons).", MB_ICONINFORMATION);
        return;
    }
    if let Err(e) = run() {
        msgbox(&format!("{e:#}"), MB_ICONERROR);
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Release builds have no console: log to %LOCALAPPDATA%\ipad-hid\ipad-hid.log.
    let mut lb = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if !cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("ipad-hid")) {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(file) = std::fs::File::create(dir.join("ipad-hid.log")) {
                lb.target(env_logger::Target::Pipe(Box::new(file)));
            }
        }
    }
    lb.init();
    // Default Windows timer ticks are ~15.6 ms, which would coarsen our 1 ms waits.
    unsafe { windows::Win32::Media::timeBeginPeriod(1) };
    let swap = std::env::args().any(|a| a == "--swap-ctrl-cmd");

    let periph = ble::HidPeripheral::start()?;
    log::info!("advertising as a BLE keyboard+mouse. On the iPad: Settings > Bluetooth > pick this PC.");
    log::info!("Press Right Ctrl + Right Alt to start/stop forwarding input to the iPad.");

    let (tx, rx) = bounded::<Event>(65536);
    std::thread::spawn(move || {
        if let Err(e) = capture::run(tx.clone()) {
            msgbox(&format!("Input capture failed: {e:#}"), windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR);
            std::process::exit(1);
        }
        // Tray "Quit": let the release-all report go out, then exit.
        let _ = tx.send(Event::ReleaseAll);
        std::thread::sleep(Duration::from_millis(200));
        std::process::exit(0);
    });

    let mut s = State::default();
    let mut was_connected = false;
    let mut last_stats = std::time::Instant::now();

    loop {
        // Block for the first event, then drain everything already queued.
        // Sending a BLE notify blocks until the next connection event, so
        // events pile up meanwhile; draining merges them into ONE report and
        // keeps latency at roughly a single connection interval.
        let first = match rx.recv_timeout(if s.mouse_dirty() { s.mouse_wait().max(Duration::from_millis(1)) } else { Duration::from_millis(250) }) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        for ev in first.into_iter().chain(rx.try_iter()) {
            match ev {
                Event::Key { usage, down } => {
                    let usage = remap(usage, swap);
                    if let Some(bit) = keymap::modifier_bit(usage) {
                        if down { s.mods |= bit } else { s.mods &= !bit }
                    } else if down {
                        if !s.keys.contains(&usage) {
                            s.keys.push(usage);
                        }
                    } else {
                        s.keys.retain(|k| *k != usage);
                    }
                    periph.send_keyboard(&reports::keyboard(s.mods, &s.keys));
                }
                Event::Move { dx, dy } => {
                    s.dx += dx;
                    s.dy += dy;
                }
                Event::Wheel { v, h } => {
                    s.wheel += v;
                    s.pan += h;
                }
                Event::Button { bit, down } => {
                    // Flush pending motion first so click order/position is preserved.
                    if s.mouse_dirty() {
                        s.flush_mouse(&periph, true);
                    }
                    if down { s.buttons |= bit } else { s.buttons &= !bit }
                    s.flush_mouse(&periph, true);
                }
                Event::ReleaseAll => {
                    s = State::default();
                    periph.send_keyboard(&reports::keyboard(0, &[]));
                    periph.send_mouse(&reports::mouse(0, 0, 0, 0, 0), true);
                }
            }
        }
        if s.mouse_dirty() {
            s.flush_mouse(&periph, false);
        }

        if last_stats.elapsed() >= Duration::from_secs(5) {
            last_stats = std::time::Instant::now();
            let (sent, done, avg, max) = ble::stats::take();
            if sent > 0 || done > 0 {
                log::info!(
                    "5s stats: sent={sent} completed={done} avg_completion={avg:.1}ms max_completion={max:.1}ms inflight={} channel_backlog={}",
                    periph.mouse_inflight(),
                    rx.len()
                );
            }
        }

        let c = periph.connected();
        if c != was_connected {
            was_connected = c;
            log::info!("iPad {}", if c { "connected and subscribed" } else { "disconnected" });
        }
    }
    Ok(())
}





