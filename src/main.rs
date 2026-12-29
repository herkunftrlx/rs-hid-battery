use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rs_hid_battery::{
    BurnRate, Command, DeviceReading, LowAlarm, Source, csv_row, format_eta, format_utc_timestamp,
    merge, normalize_name, parse_args, parse_level,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicUuids, GattCommunicationStatus, GattDeviceService, GattServiceUuids,
};
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Foundation::IPropertyValue;
use windows::Storage::Streams::DataReader;
use windows_collections::IIterable;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
    STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING;
use windows::core::{HSTRING, Interface};

const PNP_BATTERY_PROP: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, String> {
        // SAFETY: Called once per thread before any WinRT calls; balanced in Drop if initialized here.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(format!("CoInitializeEx failed: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn print_help() {
    println!(
        "hid-battery - Bluetooth peripheral battery HUD\n\
         \n\
         USAGE:\n\
           hid-battery list\n\
           hid-battery watch [--interval <secs>] [--low <pct>] [--log]\n\
           hid-battery help\n\
         \n\
         NOTE:\n\
           Reads BLE GATT Battery Service (0x180F) and Bluetooth PnP battery\n\
           properties. Proprietary 2.4 GHz dongles (HID++, Razer) are not supported."
    );
}

fn read_gatt_service_level(id: &HSTRING, fallback_name: &str) -> Result<(String, u8), String> {
    let svc = GattDeviceService::FromIdAsync(id)
        .map_err(|e| format!("FromIdAsync: {e}"))?
        .join()
        .map_err(|e| format!("FromIdAsync join: {e}"))?;
    let name = svc
        .Device()
        .ok()
        .and_then(|d| d.Name().ok())
        .map(|s| s.to_string_lossy())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_name.to_string());

    let level_uuid = GattCharacteristicUuids::BatteryLevel()
        .map_err(|e| format!("BatteryLevel uuid: {e}"))?;
    let chars_res = svc
        .GetCharacteristicsForUuidAsync(level_uuid)
        .map_err(|e| format!("GetCharacteristicsForUuidAsync: {e}"))?
        .join()
        .map_err(|e| format!("GetCharacteristicsForUuidAsync join: {e}"))?;

    let result = (|| -> Result<u8, String> {
        let status = chars_res
            .Status()
            .map_err(|e| format!("characteristics Status: {e}"))?;
        if status != GattCommunicationStatus::Success {
            return Err(format!("GATT status {status:?}"));
        }
        let chars = chars_res
            .Characteristics()
            .map_err(|e| format!("Characteristics: {e}"))?;
        if chars.Size().map_err(|e| format!("Size: {e}"))? == 0 {
            return Err("no BatteryLevel characteristic found".to_string());
        }
        let ch = chars.GetAt(0).map_err(|e| format!("GetAt(0): {e}"))?;
        let read_res = ch
            .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .map_err(|e| format!("ReadValueWithCacheModeAsync: {e}"))?
            .join()
            .map_err(|e| format!("ReadValue join: {e}"))?;
        let read_status = read_res
            .Status()
            .map_err(|e| format!("read Status: {e}"))?;
        if read_status != GattCommunicationStatus::Success {
            return Err(format!("read status {read_status:?}"));
        }
        let buf = read_res.Value().map_err(|e| format!("Value: {e}"))?;
        let reader = DataReader::FromBuffer(&buf).map_err(|e| format!("FromBuffer: {e}"))?;
        let len = reader
            .UnconsumedBufferLength()
            .map_err(|e| format!("UnconsumedBufferLength: {e}"))? as usize;
        if len == 0 {
            return Err("empty battery buffer".to_string());
        }
        let mut bytes = vec![0u8; len];
        reader
            .ReadBytes(&mut bytes)
            .map_err(|e| format!("ReadBytes: {e}"))?;
        parse_level(&bytes).ok_or_else(|| format!("invalid battery byte: {bytes:?}"))
    })();

    let _ = svc.Close();
    result.map(|level| (name, level))
}

fn query_gatt_batteries() -> Vec<DeviceReading> {
    let mut out = Vec::new();
    let uuid = match GattServiceUuids::Battery() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[warn] GATT Battery UUID failed: {e}");
            return out;
        }
    };
    let selector = match GattDeviceService::GetDeviceSelectorFromUuid(uuid) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[warn] GATT selector failed: {e}");
            return out;
        }
    };
    let infos = match DeviceInformation::FindAllAsyncAqsFilter(&selector).and_then(|op| op.join()) {
        Ok(list) => list,
        Err(e) => {
            eprintln!("[warn] GATT enumeration failed: {e}");
            return out;
        }
    };
    let count = infos.Size().unwrap_or(0);
    for i in 0..count {
        let info = match infos.GetAt(i) {
            Ok(info) => info,
            Err(e) => {
                eprintln!("[warn] GATT device index {i}: {e}");
                continue;
            }
        };
        let fallback_name = info
            .Name()
            .map(|s| s.to_string_lossy())
            .unwrap_or_else(|_| format!("BLE Device {i}"));
        let id = match info.Id() {
            Ok(id) => id,
            Err(e) => {
                eprintln!("[warn] {fallback_name}: missing device ID: {e}");
                continue;
            }
        };
        match read_gatt_service_level(&id, &fallback_name) {
            Ok((name, level)) => out.push(DeviceReading {
                name,
                source: Source::Gatt,
                level,
            }),
            Err(e) => eprintln!("[warn] {fallback_name} (GATT): {e}"),
        }
    }
    out
}

fn property_value_to_level(val: &IPropertyValue) -> Option<u8> {
    if let Ok(b) = val.GetUInt8() {
        return parse_level(&[b]);
    }
    if let Ok(u) = val.GetUInt32() {
        return u8::try_from(u).ok().and_then(|b| parse_level(&[b]));
    }
    if let Ok(i) = val.GetInt32() {
        return u8::try_from(i).ok().and_then(|b| parse_level(&[b]));
    }
    None
}

fn query_pnp_selector(selector: &HSTRING, label: &str, out: &mut Vec<DeviceReading>) {
    let prop_key = HSTRING::from(PNP_BATTERY_PROP);
    let props: IIterable<HSTRING> = IIterable::from(vec![prop_key.clone()]);
    let infos = match DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(selector, &props)
        .and_then(|op| op.join())
    {
        Ok(list) => list,
        Err(e) => {
            eprintln!("[warn] PnP ({label}) enumeration failed: {e}");
            return;
        }
    };
    let count = infos.Size().unwrap_or(0);
    for i in 0..count {
        let info = match infos.GetAt(i) {
            Ok(info) => info,
            Err(e) => {
                eprintln!("[warn] PnP ({label}) index {i}: {e}");
                continue;
            }
        };
        let name = info
            .Name()
            .map(|s| s.to_string_lossy())
            .unwrap_or_else(|_| format!("Bluetooth Device {i}"));
        let Ok(props_map) = info.Properties() else {
            continue;
        };
        if !props_map.HasKey(&prop_key).unwrap_or(false) {
            continue;
        }
        let raw = match props_map.Lookup(&prop_key) {
            Ok(v) => v,
            Err(e) if e.code().0 == 0 => {
                // WinRT returns S_OK with a null IInspectable when an additional property has no value.
                continue;
            }
            Err(e) => {
                eprintln!("[warn] {name} (PnP): property lookup failed: {e}");
                continue;
            }
        };
        let Ok(pval) = raw.cast::<IPropertyValue>() else {
            continue;
        };
        if let Some(level) = property_value_to_level(&pval) {
            out.push(DeviceReading {
                name,
                source: Source::Pnp,
                level,
            });
        }
    }
}

fn query_pnp_batteries() -> Vec<DeviceReading> {
    let mut out = Vec::new();
    match BluetoothDevice::GetDeviceSelectorFromPairingState(true) {
        Ok(sel) => query_pnp_selector(&sel, "classic BT", &mut out),
        Err(e) => eprintln!("[warn] classic BT selector failed: {e}"),
    }
    match BluetoothLEDevice::GetDeviceSelectorFromPairingState(true) {
        Ok(sel) => query_pnp_selector(&sel, "BLE", &mut out),
        Err(e) => eprintln!("[warn] BLE selector failed: {e}"),
    }
    out
}

fn collect_readings() -> Vec<DeviceReading> {
    let gatt = query_gatt_batteries();
    let pnp = query_pnp_batteries();
    merge(&gatt, &pnp)
}

fn print_list(readings: &[DeviceReading]) {
    if readings.is_empty() {
        println!("no battery-reporting Bluetooth devices found");
        return;
    }
    let name_w = readings
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(6)
        .max(6);
    println!("{:<name_w$}  {:<6}  {:>5}", "DEVICE", "SOURCE", "LEVEL");
    println!("{}  ------  -----", "-".repeat(name_w));
    for r in readings {
        println!("{:<name_w$}  {:<6}  {:>4}%", r.name, r.source.as_str(), r.level);
    }
}

fn log_path_next_to_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("hid-battery-log.csv")))
        .unwrap_or_else(|| PathBuf::from("hid-battery-log.csv"))
}

fn append_csv(readings: &[DeviceReading]) -> Result<(), String> {
    let path = log_path_next_to_exe();
    let needs_header = !path.exists() || path.metadata().map(|m| m.len() == 0).unwrap_or(true);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    if needs_header {
        writeln!(file, "timestamp,name,source,level")
            .map_err(|e| format!("Failed to write CSV header: {e}"))?;
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ts = format_utc_timestamp(secs);
    for r in readings {
        writeln!(file, "{}", csv_row(&ts, r))
            .map_err(|e| format!("Failed to write CSV row: {e}"))?;
    }
    Ok(())
}

fn enable_virtual_terminal() -> bool {
    // SAFETY: Queries the process stdout handle without taking ownership.
    let Ok(handle) = (unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }) else {
        return false;
    };
    if handle.is_invalid() {
        return false;
    }
    let mut mode = CONSOLE_MODE(0);
    // SAFETY: Reads console mode flags for the valid stdout handle.
    if unsafe { GetConsoleMode(handle, &mut mode) }.is_err() {
        return false;
    }
    if mode.0 & ENABLE_VIRTUAL_TERMINAL_PROCESSING.0 != 0 {
        return true;
    }
    // SAFETY: Enables ANSI VT processing on the stdout console handle.
    unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) }.is_ok()
}

fn run_watch(interval_secs: u64, low: u8, log: bool) -> ! {
    let vt_enabled = enable_virtual_terminal();
    let start = Instant::now();
    let mut trackers: HashMap<String, (BurnRate, LowAlarm)> = HashMap::new();

    loop {
        let elapsed = start.elapsed().as_secs_f64();
        let readings = collect_readings();

        if vt_enabled {
            print!("\x1b[2J\x1b[H");
        } else {
            println!("{}", "=".repeat(50));
        }
        println!(
            "hid-battery watch (interval: {interval_secs}s, low: {low}%, log: {}) — Ctrl+C to exit",
            if log { "on" } else { "off" }
        );

        let mut alarms = Vec::new();
        if readings.is_empty() {
            println!("no battery-reporting Bluetooth devices found");
        } else {
            let name_w = readings
                .iter()
                .map(|r| r.name.chars().count())
                .max()
                .unwrap_or(6)
                .max(6);
            println!("{:<name_w$}  {:<6}  {:>5}  {:<10}", "DEVICE", "SOURCE", "LEVEL", "ETA");
            println!("{}  ------  -----  ----------", "-".repeat(name_w));
            for r in &readings {
                let key = normalize_name(&r.name);
                let (burn, alarm) = trackers
                    .entry(key)
                    .or_insert_with(|| (BurnRate::new(), LowAlarm::new(low)));
                burn.record(elapsed, r.level);
                let eta = if burn.is_charging() {
                    "charging".to_string()
                } else if let Some(secs) = burn.remaining_secs() {
                    format_eta(secs)
                } else {
                    "—".to_string()
                };
                println!(
                    "{:<name_w$}  {:<6}  {:>4}%  {:<10}",
                    r.name,
                    r.source.as_str(),
                    r.level,
                    eta
                );
                if alarm.update(r.level) {
                    alarms.push((r.name.clone(), r.level));
                }
            }
        }

        if !alarms.is_empty() {
            // SAFETY: Plays the standard Windows warning beep sound.
            let _ = unsafe { MessageBeep(MB_ICONWARNING) };
            for (name, pct) in alarms {
                eprintln!("[LOW BATTERY] {name}: {pct}%");
            }
        }

        if log
            && !readings.is_empty()
            && let Err(e) = append_csv(&readings)
        {
            eprintln!("[warn] csv log: {e}");
        }

        std::thread::sleep(Duration::from_secs(interval_secs));
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::List => {
            let _com = ComGuard::init_mta()?;
            let readings = collect_readings();
            print_list(&readings);
            Ok(())
        }
        Command::Watch {
            interval_secs,
            low,
            log,
        } => {
            let _com = ComGuard::init_mta()?;
            run_watch(interval_secs, low, log);
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
