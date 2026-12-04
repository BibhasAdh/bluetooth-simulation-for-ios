//! BLE HID-over-GATT peripheral built on WinRT GattServiceProvider.

use anyhow::{Context, Result, bail};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use windows::{
    Devices::Bluetooth::{
        BluetoothAdapter, BluetoothError,
        GenericAttributeProfile::*,
    },
    Foundation::{AsyncOperationCompletedHandler, TypedEventHandler},
    Security::Cryptography::CryptographicBuffer,
    Storage::Streams::IBuffer,
    core::GUID,
};

use crate::reports::{self, REPORT_MAP};

/// Notification counters, summarised periodically by `main` into the log file.
pub mod stats {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    static START: OnceLock<Instant> = OnceLock::new();
    static SENT: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU64 = AtomicU64::new(0);
    static LAT_SUM_US: AtomicU64 = AtomicU64::new(0);
    static LAT_MAX_US: AtomicU64 = AtomicU64::new(0);
    static PROGRESS_MS: AtomicU64 = AtomicU64::new(0);

    fn now_ms() -> u64 {
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
    pub fn sent() { SENT.fetch_add(1, Relaxed); }
    pub fn progress() { PROGRESS_MS.store(now_ms(), Relaxed); }
    pub fn since_progress_ms() -> u64 { now_ms().saturating_sub(PROGRESS_MS.load(Relaxed)) }
    pub fn record(d: Duration) {
        let us = d.as_micros() as u64;
        DONE.fetch_add(1, Relaxed);
        LAT_SUM_US.fetch_add(us, Relaxed);
        LAT_MAX_US.fetch_max(us, Relaxed);
        progress();
    }
    /// (sent, completed, avg completion ms, max completion ms); resets counters.
    pub fn take() -> (u64, u64, f64, f64) {
        let (s, d) = (SENT.swap(0, Relaxed), DONE.swap(0, Relaxed));
        let (sum, max) = (LAT_SUM_US.swap(0, Relaxed), LAT_MAX_US.swap(0, Relaxed));
        let avg = if d > 0 { sum as f64 / d as f64 / 1000.0 } else { 0.0 };
        (s, d, avg, max as f64 / 1000.0)
    }
}
fn uuid(short: u16) -> GUID {
    GUID::from_u128(0x0000_0000_0000_1000_8000_0080_5f9b_34fb | ((short as u128) << 96))
}

fn buf(data: &[u8]) -> Result<IBuffer> {
    Ok(CryptographicBuffer::CreateFromByteArray(data)?)
}

struct ReportChar {
    ch: GattLocalCharacteristic,
    last: Arc<Mutex<Vec<u8>>>,
    subscribers: Arc<AtomicUsize>,
    inflight: Arc<AtomicUsize>,
}

/// Max notifications queued in the Bluetooth stack at once. Several can ride
/// in one connection event, so this sets how many reports/sec we can reach
/// even with a slow connection interval; keep it small to bound added latency.
const MAX_INFLIGHT: usize = 8;

pub struct HidPeripheral {
    // Providers must stay alive or advertising stops.
    _hid: GattServiceProvider,
    _battery: GattServiceProvider,
    kb: ReportChar,
    ms: ReportChar,
}

fn add_char(
    service: &GattLocalService,
    short: u16,
    props: GattCharacteristicProperties,
    static_value: Option<&[u8]>,
    encrypted: bool,
) -> Result<GattLocalCharacteristic> {
    let p = GattLocalCharacteristicParameters::new()?;
    p.SetCharacteristicProperties(props)?;
    if encrypted {
        p.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
    }
    if let Some(v) = static_value {
        p.SetStaticValue(&buf(v)?)?;
    }
    let r = service
        .CreateCharacteristicAsync(uuid(short), &p)?
        .join()?;
    if r.Error()? != BluetoothError::Success {
        bail!("creating characteristic 0x{short:04X} failed: {:?}", r.Error()?);
    }
    Ok(r.Characteristic()?)
}

fn add_report_ref(ch: &GattLocalCharacteristic, id: u8, kind: u8) -> Result<()> {
    let dp = GattLocalDescriptorParameters::new()?;
    dp.SetStaticValue(&buf(&[id, kind])?)?;
    dp.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
    let r = ch.CreateDescriptorAsync(uuid(0x2908), &dp)?.join()?;
    if r.Error()? != BluetoothError::Success {
        bail!("creating Report Reference descriptor failed: {:?}", r.Error()?);
    }
    Ok(())
}

fn add_input_report(service: &GattLocalService, id: u8, initial: &[u8]) -> Result<ReportChar> {
    let ch = add_char(
        service,
        0x2A4D,
        GattCharacteristicProperties::Read | GattCharacteristicProperties::Notify,
        None,
        true,
    )?;
    add_report_ref(&ch, id, 1)?;

    let last = Arc::new(Mutex::new(initial.to_vec()));
    let subscribers = Arc::new(AtomicUsize::new(0));

    let last_c = last.clone();
    ch.ReadRequested(&TypedEventHandler::new(move |_, args: windows::core::Ref<GattReadRequestedEventArgs>| {
        if let Some(args) = args.as_ref() {
            let deferral = args.GetDeferral()?;
            let req = args.GetRequestAsync()?.join()?;
            let data = last_c.lock().unwrap().clone();
            req.RespondWithValue(&CryptographicBuffer::CreateFromByteArray(&data)?)?;
            deferral.Complete()?;
        }
        Ok(())
    }))?;

    let subs = subscribers.clone();
    ch.SubscribedClientsChanged(&TypedEventHandler::new(
        move |sender: windows::core::Ref<GattLocalCharacteristic>, _| {
            if let Some(s) = sender.as_ref() {
                let n = s.SubscribedClients()?.Size()? as usize;
                subs.store(n, Ordering::SeqCst);
                log::info!("report subscribers: {n}");
            }
            Ok(())
        },
    ))?;

    Ok(ReportChar { ch, last, subscribers, inflight: Arc::new(AtomicUsize::new(0)) })
}

impl HidPeripheral {
    pub fn start() -> Result<Self> {
        let adapter = BluetoothAdapter::GetDefaultAsync()?
            .join()
            .context("no Bluetooth adapter")?;
        if !adapter.IsLowEnergySupported()? {
            bail!("Bluetooth adapter does not support Low Energy");
        }
        if !adapter.IsPeripheralRoleSupported()? {
            bail!("Bluetooth adapter does not support the BLE peripheral role (needed to act as a keyboard/mouse)");
        }

        // --- HID service (0x1812) ---
        let r = GattServiceProvider::CreateAsync(uuid(0x1812))?.join()?;
        if r.Error()? != BluetoothError::Success {
            bail!(
                "Windows refused to create the HID service (0x1812): {:?}",
                r.Error()?
            );
        }
        let hid = r.ServiceProvider()?;
        let svc = hid.Service()?;

        add_char(&svc, 0x2A4A, GattCharacteristicProperties::Read,
                 Some(&[0x11, 0x01, 0x00, 0x03]), false)?; // HID Information
        add_char(&svc, 0x2A4B, GattCharacteristicProperties::Read,
                 Some(REPORT_MAP), true)?; // Report Map
        add_char(&svc, 0x2A4C, GattCharacteristicProperties::WriteWithoutResponse,
                 None, false)?; // Control Point
        add_char(&svc, 0x2A4E,
                 GattCharacteristicProperties::Read | GattCharacteristicProperties::WriteWithoutResponse,
                 Some(&[0x01]), false)?; // Protocol Mode = Report

        let kb = add_input_report(&svc, reports::KEYBOARD_ID, &[0u8; reports::KEYBOARD_REPORT_LEN])?;
        let ms = add_input_report(&svc, reports::MOUSE_ID, &[0u8; reports::MOUSE_REPORT_LEN])?;

        // --- Battery service (0x180F) ---
        let br = GattServiceProvider::CreateAsync(uuid(0x180F))?.join()?;
        if br.Error()? != BluetoothError::Success {
            bail!("creating battery service failed: {:?}", br.Error()?);
        }
        let battery = br.ServiceProvider()?;
        add_char(&battery.Service()?, 0x2A19, GattCharacteristicProperties::Read,
                 Some(&[100]), false)?;

        // --- Advertise ---
        let ap = GattServiceProviderAdvertisingParameters::new()?;
        ap.SetIsConnectable(true)?;
        ap.SetIsDiscoverable(true)?;
        hid.StartAdvertisingWithParameters(&ap)?;
        battery.StartAdvertisingWithParameters(&ap)?;

        hid.AdvertisementStatusChanged(&TypedEventHandler::new(
            |_, args: windows::core::Ref<GattServiceProviderAdvertisementStatusChangedEventArgs>| {
                if let Some(a) = args.as_ref() {
                    log::info!("advertisement status: {:?}", a.Status()?);
                }
                Ok(())
            },
        ))?;

        Ok(Self { _hid: hid, _battery: battery, kb, ms })
    }

    pub fn mouse_inflight(&self) -> usize {
        self.ms.inflight.load(Ordering::SeqCst)
    }

    pub fn connected(&self) -> bool {
        self.kb.subscribers.load(Ordering::SeqCst) > 0
            || self.ms.subscribers.load(Ordering::SeqCst) > 0
    }

    /// Queue a notification without blocking. Returns false (nothing sent) if
    /// `force` is false and too many are already in flight; the caller should
    /// keep accumulating motion and retry, so reports stay fresh.
    fn notify(rc: &ReportChar, data: &[u8], force: bool) -> bool {
        *rc.last.lock().unwrap() = data.to_vec();
        if rc.subscribers.load(Ordering::SeqCst) == 0 {
            return true;
        }
        if !force && rc.inflight.load(Ordering::SeqCst) >= MAX_INFLIGHT {
            // Recovery: if nothing has completed for a while the counter is
            // stuck (e.g. a completion never fired); reset instead of freezing.
            if stats::since_progress_ms() > 1500 {
                log::warn!("notify queue made no progress for 1.5 s; resetting in-flight counter");
                rc.inflight.store(0, Ordering::SeqCst);
            } else {
                return false;
            }
        }
        let t0 = std::time::Instant::now();
        let inflight = rc.inflight.clone();
        let res = buf(data).and_then(|b| {
            let op = rc.ch.NotifyValueAsync(&b)?;
            if inflight.fetch_add(1, Ordering::SeqCst) == 0 {
                stats::progress();
            }
            stats::sent();
            let done = inflight.clone();
            let set = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
                let _ = done.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(v.saturating_sub(1)));
                stats::record(t0.elapsed());
                Ok(())
            }));
            if set.is_err() {
                inflight.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(set?)
        });
        if let Err(e) = res {
            log::debug!("notify failed: {e}");
        }
        true
    }

    pub fn send_keyboard(&self, report: &[u8; reports::KEYBOARD_REPORT_LEN]) {
        Self::notify(&self.kb, report, true);
    }

    /// `force` bypasses the in-flight cap (use for button changes).
    pub fn send_mouse(&self, report: &[u8; reports::MOUSE_REPORT_LEN], force: bool) -> bool {
        Self::notify(&self.ms, report, force)
    }
}




