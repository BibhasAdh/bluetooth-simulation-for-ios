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

/// Notify timing stats, logged once a second at debug level (RUST_LOG=debug).
mod stats {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    struct S { start: Instant, n: u32, total: Duration, max: Duration }
    static STATS: Mutex<Option<S>> = Mutex::new(None);

    pub fn record(d: Duration) {
        let mut g = STATS.lock().unwrap();
        let s = g.get_or_insert_with(|| S { start: Instant::now(), n: 0, total: Duration::ZERO, max: Duration::ZERO });
        s.n += 1;
        s.total += d;
        s.max = s.max.max(d);
        if s.start.elapsed() >= Duration::from_secs(1) {
            log::debug!(
                "notify: {} reports/s, avg {:.1} ms, max {:.1} ms per send",
                s.n,
                s.total.as_secs_f64() * 1000.0 / s.n as f64,
                s.max.as_secs_f64() * 1000.0
            );
            *g = None;
        }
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
            return false;
        }
        let t0 = std::time::Instant::now();
        let inflight = rc.inflight.clone();
        let res = buf(data).and_then(|b| {
            let op = rc.ch.NotifyValueAsync(&b)?;
            inflight.fetch_add(1, Ordering::SeqCst);
            let done = inflight.clone();
            let set = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
                done.fetch_sub(1, Ordering::SeqCst);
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


