# ipad-hid

Use your Windows PC's keyboard and mouse to control an iPad (tested target: iPad Pro M4) over Bluetooth, with no extra hardware.

The app makes the PC pose as a standard **Bluetooth Low Energy keyboard + mouse**. The iPad pairs with it like any other Bluetooth keyboard, and iPadOS shows its normal pointer.

## Quick start

1. Build (or use the prebuilt exe): `cargo build --release` → `target\release\ipad-hid.exe`
2. Run the exe. It has no window; look for its icon in the taskbar tray (click **^** for hidden icons).
3. On the iPad: **Settings → Bluetooth**, tap this PC's name, and accept any pairing prompt.
4. Wait until the iPad is connected, then press **Right Ctrl + Right Alt** (or left-click the tray icon). Your keyboard and mouse now control the iPad; the PC stops reacting to them.
5. Press **Right Ctrl + Right Alt** again to take them back.

Ctrl+Alt+Del always works, even while forwarding.

### Tray icon

| Item | Meaning |
|---|---|
| Green / grey dot | Forwarding ON / OFF |
| Left-click | Toggle forwarding |
| Right-click → Forward input to iPad | Toggle forwarding |
| Right-click → Start with Windows | Add/remove a login startup entry (HKCU Run key) |
| Right-click → Quit | Release all keys, remove the icon, exit |

### Options

- `--swap-ctrl-cmd`: swap Ctrl and Win, so Ctrl+C / Ctrl+V act as ⌘C / ⌘V on the iPad. Not saved, so add it to a shortcut if you want it every time.

## Requirements

- Windows 10 or 11, 64-bit.
- A Bluetooth adapter that supports **Low Energy** and the **peripheral role**. If it doesn't, the app shows an error dialog at startup.
- The exe is a single portable file. It only uses Windows system DLLs. Building needs Rust (cargo).

## How it works

```
 keyboard / mouse
        │
        ▼
 ┌───────────────┐  events   ┌──────────────────┐  BLE notify   ┌────────┐
 │  capture.rs   │ ────────► │  main.rs loop    │ ────────────► │ ble.rs │ ──► iPad
 │ hooks + raw   │  (channel)│ merge + build    │  HID reports  │ GATT   │
 │ input + tray  │           │ reports          │               │ server │
 └───────────────┘           └──────────────────┘               └────────┘
```

### 1. Acting as a Bluetooth keyboard and mouse (`src/ble.rs`)

Windows can't normally pose as a Bluetooth keyboard, but its WinRT API `GattServiceProvider` lets an app host a BLE GATT server. The app hosts the standard **HID over GATT** service (UUID `0x1812`) and advertises it as connectable and discoverable. It exposes:

- HID Information, Report Map, Control Point and Protocol Mode characteristics
- two input **Report** characteristics (keyboard = report ID 1, mouse = report ID 2), each with a Report Reference descriptor
- a Battery service (`0x180F`), which iPadOS expects

Reads of the report map require encryption, which makes the iPad pair and bond. After pairing, the iPad subscribes to the report characteristics, and the app sends each input as a GATT notification.

### 2. HID reports (`src/reports.rs`)

One HID report descriptor describes both devices:

- **Keyboard (ID 1):** 8-byte report: modifier bits, a reserved byte, and 6 key slots. Pressing more than 6 keys sends the standard rollover-error report.
- **Mouse (ID 2):** 7-byte report: 5 buttons, 16-bit relative X and Y, a vertical wheel, and horizontal scroll (AC Pan).

### 3. Capturing input (`src/capture.rs`, `src/keymap.rs`)

A dedicated thread runs a hidden window and message loop with three parts:

- **Low-level keyboard hook (`WH_KEYBOARD_LL`):** while forwarding, key events are turned into HID usages (`keymap.rs` maps scan codes to HID keyboard usages) and swallowed, so the PC doesn't see them. Keys that were pressed before forwarding started still get their key-up delivered to the PC, so nothing sticks. The Right Ctrl + Right Alt hotkey is detected here.
- **Low-level mouse hook (`WH_MOUSE_LL`):** while forwarding, it swallows real mouse input so the PC pointer stays put.
- **Raw Input:** supplies the actual relative mouse movement, button and wheel data. It is unaffected by pointer acceleration, and works even when the PC pointer is stuck at a screen edge.

Hooks only push events into a channel, which keeps them fast, as Windows requires.

### 4. Keeping the pointer responsive (`src/main.rs`, `src/ble.rs`)

A BLE notification only goes out at a Bluetooth connection event, and the iPad picks how often those happen, so sending one report at a time makes the pointer choppy. To avoid that:

- Pending events are drained from the channel, and movement is added up into a single report.
- Up to `MAX_INFLIGHT` (8) mouse notifications can be queued in the Bluetooth stack at once, without waiting for each to finish. Several then go out per connection event.
- If the queue is full, movement keeps accumulating and goes out as one merged report when a slot frees up, so old positions never build up.
- Clicks and key presses skip the limit and keep their order. Pending movement is sent before a click so it lands in the right place.

`MAX_INFLIGHT` is the knob to tune: lower if the pointer trails your hand, higher if it is still choppy.

### 5. Tray and lifecycle (`src/tray.rs`)

The tray icon is a `Shell_NotifyIcon` icon owned by the capture window. It is drawn in code (a green or grey dot), so no image files are needed. A named mutex stops a second copy from starting. If Explorer restarts, the icon is added again. On quit or toggle-off, an all-released report is sent so nothing stays pressed on the iPad.

## Source layout

| File | Role |
|---|---|
| `src/main.rs` | Startup, single-instance check, error dialogs, event → report loop |
| `src/ble.rs` | BLE HID GATT server, advertising, non-blocking notify queue, timing stats |
| `src/reports.rs` | HID report descriptor and report encoders (with unit tests) |
| `src/keymap.rs` | Windows scan code → HID usage table (with unit tests) |
| `src/capture.rs` | Keyboard and mouse hooks, Raw Input, hidden window, hotkey |
| `src/tray.rs` | Tray icon, menu, autostart registry entry |

## Development

```powershell
cargo test                                   # unit tests: descriptor, encoders, keymap
$env:RUST_LOG = "debug"; cargo run           # console build with logs
cargo build --release                        # hidden-window release exe
```

In debug builds a console window is shown. With `RUST_LOG=debug` it prints one line per second with Bluetooth reports per second and how long each send takes (average and max). Use it to see whether lag comes from the iPad's connection interval. Release builds hide the console, so these logs are not visible there. Stop a running copy before rebuilding, because Windows can't replace a running exe.

## Limitations

- Windows names the device after the PC and picks the Bluetooth icon, so neither can be customised.
- The connection interval is chosen by the iPad. Windows doesn't let a peripheral app change it, so pointer smoothness has a ceiling.
- Not implemented: media keys, Caps Lock LED sync, absolute (touch-style) pointing.
- It only works with Windows Bluetooth adapters that support the BLE peripheral role.
