//! 仅查询 macOS 已连接的蓝牙设备。不扫描广播，不打开外设连接。
use super::{
    device_kind, state::normalize_address, AirPodsBattery, BatteryReading, BatterySource, Device,
    DeviceKind,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use serde_json::Value;
use std::{
    io::Read,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc,
    },
    time::{Duration, Instant},
};

const REFRESH: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: u64 = 2 * 1024 * 1024;

pub(super) fn run(tx: SyncSender<Vec<Device>>, cancel: Receiver<()>, failed: Arc<AtomicBool>) {
    let mut monitor = Monitor::default();
    loop {
        let update = monitor.update(snapshot(&cancel));
        failed.store(monitor.failed(), Ordering::Relaxed);
        if let Some(devices) = update {
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(devices) {
                break;
            }
        }
        if cancel.recv_timeout(REFRESH) != Err(RecvTimeoutError::Timeout) {
            break;
        }
    }
}

#[derive(Default)]
struct Monitor {
    previous: Option<Vec<Device>>,
    failures: u8,
}

impl Monitor {
    fn update(&mut self, sample: Option<Vec<Device>>) -> Option<Vec<Device>> {
        // 一次暂时性失败保留原快照，不能当成全部断开。
        let Some(mut devices) = sample else {
            self.failures = self.failures.saturating_add(1);
            return None;
        };
        self.failures = 0;
        if let Some(old) = &self.previous {
            preserve_age(&mut devices, old);
        }
        self.previous = Some(devices.clone());
        Some(devices)
    }

    fn failed(&self) -> bool {
        self.failures >= 2 || (self.previous.is_none() && self.failures > 0)
    }
}

fn snapshot(cancel: &Receiver<()>) -> Option<Vec<Device>> {
    let json = capture(
        "/usr/sbin/system_profiler",
        &["SPBluetoothDataType", "-json", "-timeout", "6"],
        Duration::from_secs(8),
        cancel,
    )?;
    let now = Instant::now();
    let mut devices = parse_report(&json, now)?;
    // HID 电量在部分系统上只出现在 IORegistry。它不作为连接依据。
    if devices
        .iter()
        .any(|d| d.battery.is_none() && d.id.starts_with("bt:"))
    {
        if let Some(xml) = capture(
            "/usr/sbin/ioreg",
            &["-a", "-r", "-l", "-d", "1", "-k", "BatteryPercent"],
            Duration::from_secs(3),
            cancel,
        ) {
            supplement_batteries(&mut devices, &xml, now);
        }
    }
    Some(devices)
}

/// 读取和等待分开，避免输出塞满管道。超时或服务关闭时回收子进程。
fn capture(path: &str, args: &[&str], timeout: Duration, cancel: &Receiver<()>) -> Option<Vec<u8>> {
    if cancel.try_recv() != Err(mpsc::TryRecvError::Empty) {
        return None;
    }
    let mut child = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?.take(OUTPUT_LIMIT + 1);
    let (tx, rx) = mpsc::sync_channel(1);
    let started = Instant::now();
    let reader = std::thread::Builder::new()
        .name("bluetooth-output".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout
                .read_to_end(&mut bytes)
                .ok()
                .filter(|n| *n as u64 <= OUTPUT_LIMIT)
                .map(|_| bytes);
            let _ = tx.send(result);
        });
    while reader.is_ok() && started.elapsed() < timeout {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                return rx
                    .recv_timeout(timeout.saturating_sub(started.elapsed()))
                    .ok()?;
            }
            Ok(None) => (),
            Err(_) => break,
        }
        if cancel.recv_timeout(Duration::from_millis(50)) != Err(RecvTimeoutError::Timeout) {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[derive(Deserialize)]
struct Report {
    #[serde(rename = "SPBluetoothDataType")]
    controllers: Vec<Controller>,
}

#[derive(Deserialize)]
struct Controller {
    controller_properties: Option<Value>,
    device_connected: Option<Vec<Value>>,
    devices_list: Option<Vec<Value>>,
    // 仅判断此字段是否存在。跳过未连接设备的名称和属性。
    device_not_connected: Option<serde::de::IgnoredAny>,
}

fn parse_report(bytes: &[u8], now: Instant) -> Option<Vec<Device>> {
    let report: Report = serde_json::from_slice(bytes).ok()?;
    if report.controllers.is_empty() {
        return None;
    }
    let mut devices = Vec::new();
    for controller in report.controllers {
        let state = controller
            .controller_properties
            .as_ref()
            .and_then(|p| p["controller_state"].as_str());
        match state {
            Some("attrib_off" | "Off") => continue,
            Some("attrib_unauthorized" | "Unauthorized") => return None,
            _ => (),
        }
        let (entries, legacy) = match (controller.device_connected, controller.devices_list) {
            (Some(entries), _) => (entries, false),
            (_, Some(entries)) => (entries, true),
            _ if controller.device_not_connected.is_some()
                || matches!(state, Some("attrib_on" | "On")) =>
            {
                continue
            }
            _ => return None,
        };
        for entry in &entries {
            if let Some(name) = entry["device_name"].as_str() {
                add_device(&mut devices, name, entry, legacy, now);
            } else {
                for (name, info) in entry.as_object()? {
                    if info.is_object() {
                        add_device(&mut devices, name, info, legacy, now);
                    }
                }
            }
        }
    }
    Some(devices)
}

fn add_device(devices: &mut Vec<Device>, name: &str, info: &Value, legacy: bool, now: Instant) {
    let connected = &info["device_connected"];
    if (legacy || !connected.is_null())
        && connected.as_bool() != Some(true)
        && !matches!(connected.as_str(), Some("attrib_yes" | "Yes" | "true"))
    {
        return;
    }
    let address = info["device_address"].as_str().and_then(normalize_address);
    let id = if let Some(address) = address {
        let id = device_id("bt", &address);
        if devices.iter().any(|d| d.id == id) {
            return;
        }
        id
    } else {
        // 地址被系统隐去时仍显示设备，同名设备也不合并。
        let base = device_id("bt-name", name);
        let index = devices.iter().filter(|d| d.id.starts_with(&base)).count();
        format!("{base}:{index}")
    };
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let name = if name.is_empty() || normalize_address(&name).is_some() {
        crate::tr!("蓝牙设备", "Bluetooth device").to_owned()
    } else {
        name
    };
    let mut kind = device_kind(&name, true, None);
    let minor = info["device_minorType"].as_str().unwrap_or_default();
    if kind == DeviceKind::Other {
        kind = device_kind(minor, true, None);
    }
    if kind == DeviceKind::Phone || info["device_majorType"] == "Phone" {
        return;
    }
    let level = |key: &str| percent(&info[key]);
    let left = level("device_batteryLevelLeft");
    let right = level("device_batteryLevelRight");
    let case = level("device_batteryLevelCase");
    let split = left.is_some() || right.is_some() || case.is_some();
    if split && matches!(kind, DeviceKind::Other | DeviceKind::Headphones) {
        kind = DeviceKind::Earbuds;
    }
    // 无整机电量时展示较低的一侧。仅有充电盒电量不能代表耳机。
    let battery = level("device_batteryLevelMain").or_else(|| left.into_iter().chain(right).min());
    let reading = |n| BatteryReading::new(n, BatterySource::System, now, None);
    devices.push(Device {
        id,
        airpods_supported: split || name.to_ascii_lowercase().contains("airpods"),
        name,
        kind,
        battery,
        reading: battery.map(reading),
        airpods: split.then(|| AirPodsBattery {
            left: left.map(reading),
            right: right.map(reading),
            case: case.map(reading),
            headset: None,
        }),
        ..Device::default()
    });
}

// 常驻设置会保存 ID，不把原始地址或设备名写入设置。
fn device_id(prefix: &str, key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    format!(
        "{prefix}:{}",
        URL_SAFE_NO_PAD.encode(&digest.as_ref()[..16])
    )
}

fn percent(value: &Value) -> Option<u8> {
    let percent = match value {
        Value::Number(n) => u8::try_from(n.as_u64()?).ok()?,
        Value::String(s) => {
            // 部分版本在百分号后附上上次更新时间。
            let first = s.split_once(['%', '％']).map_or(s.as_str(), |(n, _)| n);
            first.trim().parse().ok()?
        }
        _ => return None,
    };
    (percent <= 100).then_some(percent)
}

fn supplement_batteries(devices: &mut [Device], bytes: &[u8], now: Instant) {
    let Ok(xml) = std::str::from_utf8(bytes) else {
        return;
    };
    let Some(start) = xml.find("<plist") else {
        return;
    };
    let Ok(doc) = roxmltree::Document::parse(&xml[start..]) else {
        return;
    };
    for dict in doc.descendants().filter(|n| n.has_tag_name("dict")) {
        let field = |name| {
            dict.children()
                .find(|k| k.has_tag_name("key") && k.text() == Some(name))?
                .next_sibling_element()?
                .text()
        };
        let Some(address) = field("DeviceAddress").and_then(normalize_address) else {
            continue;
        };
        let Some(level) = field("BatteryPercent")
            .and_then(|n| n.trim().parse::<u8>().ok())
            .filter(|n| *n <= 100)
        else {
            continue;
        };
        let id = device_id("bt", &address);
        if let Some(d) = devices
            .iter_mut()
            .find(|d| d.id == id && d.battery.is_none())
        {
            d.battery = Some(level);
            d.reading = Some(BatteryReading::new(level, BatterySource::System, now, None));
        }
    }
}

fn preserve_age(devices: &mut [Device], previous: &[Device]) {
    fn preserve(new: &mut Option<BatteryReading>, old: &Option<BatteryReading>) {
        if let (Some(new), Some(old)) = (new, old) {
            if new.percent == old.percent {
                new.value_since = old.value_since;
            }
        }
    }
    for device in devices {
        if let Some(old) = previous.iter().find(|d| d.id == device.id) {
            preserve(&mut device.reading, &old.reading);
            if let (Some(new), Some(old)) = (&mut device.airpods, &old.airpods) {
                preserve(&mut new.left, &old.left);
                preserve(&mut new.right, &old.right);
                preserve(&mut new.case, &old.case);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connected(entries: Value) -> Vec<Device> {
        let report = json!({"SPBluetoothDataType": [{
            "device_connected": entries,
            "device_not_connected": [{"Past Mouse":{"device_batteryLevelMain":"94%"}}]
        }]});
        parse_report(&serde_json::to_vec(&report).unwrap(), Instant::now()).unwrap()
    }

    #[test]
    fn only_connected_peripherals_with_stable_opaque_ids() {
        let devices = connected(json!([
            {"Desk Mouse": {"device_address":"02:00:00:00:00:01", "device_batteryLevelMain":"0%"}},
            {"duplicate": {"device_address":"02-00-00-00-00-01"}},
            {"Desk Mouse": {"device_address":"02:00:00:00:00:02", "device_batteryLevelMain":"255%"}},
            {"device_name":"K20", "device_minorType":"Keyboard"},
            {"device_name":"K20", "device_minorType":"Keyboard"},
            {"iPhone": {}}
        ]));
        assert_eq!(devices.len(), 4);
        assert_eq!(devices[0].battery, Some(0));
        assert_eq!(devices[1].battery, None);
        assert_ne!(devices[0].id, devices[1].id);
        assert_ne!(devices[2].id, devices[3].id);
        assert_eq!(devices[2].kind, DeviceKind::Keyboard);
        assert!(devices
            .iter()
            .all(|d| d.connected && !d.id.contains(&d.name)));
        assert!(!devices[0].id.contains("020000000001"));
        let renamed = connected(json!([{"renamed": {"device_address":"02-00-00-00-00-01"}}]));
        assert_eq!(devices[0].id, renamed[0].id);
    }

    #[test]
    fn earbud_levels_are_independent_and_case_is_never_overall() {
        let devices = connected(json!([
            {"AirPods Pro": {"device_batteryLevelLeft":"72%", "device_batteryLevelRight":42,
                "device_batteryLevelCase":"96%   Last Update: 01/02/2026 12:30PM"}},
            {"AirPods": {"device_batteryLevelCase":"12%", "device_batteryLevelLeft":"N/A"}},
            {"AirPods Max": {"device_batteryLevelMain":" 89 % "}},
            {"buds": {"device_batteryLevelLeft":"0%"}}
        ]));
        assert_eq!(devices[0].battery, Some(42));
        let parts = devices[0].airpods.as_ref().unwrap();
        assert_eq!(parts.left.as_ref().unwrap().percent, 72);
        assert_eq!(parts.right.as_ref().unwrap().percent, 42);
        assert_eq!(parts.case.as_ref().unwrap().percent, 96);
        assert_eq!(parts.case.as_ref().unwrap().source, BatterySource::System);
        assert_eq!(devices[1].battery, None);
        assert_eq!(devices[2].battery, Some(89));
        assert_eq!(devices[3].battery, Some(0));
    }

    #[test]
    fn registry_supplements_only_matching_connected_addresses_without_readings() {
        let mut devices = connected(json!([
            {"Keyboard": {"device_address":"02:00:00:00:00:01"}},
            {"Mouse": {"device_address":"02:00:00:00:00:02", "device_batteryLevelMain":"45%"}},
            {"Trackpad": {"device_address":"02:00:00:00:00:03"}}
        ]));
        let xml = br#"<?xml version="1.0"?><!DOCTYPE plist PUBLIC "" "">
        <plist version="1.0"><array>
          <dict><key>DeviceAddress</key><string>02-00-00-00-00-01</string>
                <key>BatteryPercent</key><integer>68</integer></dict>
          <dict><key>DeviceAddress</key><string>02-00-00-00-00-02</string>
                <key>BatteryPercent</key><integer>10</integer></dict>
          <dict><key>DeviceAddress</key><string>02-00-00-00-00-03</string>
                <key>BatteryPercent</key><integer>255</integer></dict>
          <dict><key>DeviceAddress</key><string>02-00-00-00-00-04</string>
                <key>BatteryPercent</key><integer>5</integer></dict>
        </array></plist>"#;
        supplement_batteries(&mut devices, xml, Instant::now());
        assert_eq!(
            devices.iter().map(|d| d.battery).collect::<Vec<_>>(),
            [Some(68), Some(45), None]
        );
        assert_eq!(devices[0].reading.as_ref().unwrap().percent, 68);
    }

    #[test]
    fn invalid_report_is_distinct_from_disconnection() {
        let now = Instant::now();
        for data in [
            "{}",
            r#"{"SPBluetoothDataType":[]}"#,
            r#"{"SPBluetoothDataType":[{}]}"#,
            "partial",
        ] {
            assert!(parse_report(data.as_bytes(), now).is_none());
        }
        let off = br#"{"SPBluetoothDataType":[{"controller_properties":{"controller_state":"attrib_off"}}]}"#;
        assert!(parse_report(off, now).unwrap().is_empty());
        assert!(connected(json!([])).is_empty());
        let old = br#"{"SPBluetoothDataType":[{"devices_list":[
            {"old":{"device_connected":"attrib_no"}},
            {"Mouse":{"device_connected":"attrib_yes"}}
        ]}]}"#;
        assert_eq!(parse_report(old, now).unwrap().len(), 1);
    }

    #[test]
    fn transient_failure_never_publishes_a_disconnect_and_recovery_clears_the_warning() {
        let mut monitor = Monitor::default();
        assert!(!monitor.failed());
        assert_eq!(monitor.update(None), None);
        assert!(monitor.failed());
        let devices = connected(json!([{"Keyboard": {}}]));
        assert_eq!(monitor.update(Some(devices.clone())), Some(devices.clone()));
        assert!(!monitor.failed());
        assert_eq!(monitor.update(None), None);
        assert!(!monitor.failed());
        assert_eq!(monitor.update(None), None);
        assert!(monitor.failed());
        assert_eq!(monitor.previous, Some(devices));
        assert_eq!(monitor.update(Some(vec![])), Some(vec![]));
        assert!(!monitor.failed());
    }

    #[test]
    fn only_unchanged_battery_values_retain_their_age() {
        let now = Instant::now();
        let report = br#"{"SPBluetoothDataType":[{"device_connected":[{"AirPods":{"device_batteryLevelLeft":"50%","device_batteryLevelRight":"85%"}}]}]}"#;
        let first = parse_report(report, now).unwrap();
        let mut next = parse_report(report, now + REFRESH).unwrap();
        next[0]
            .airpods
            .as_mut()
            .unwrap()
            .right
            .as_mut()
            .unwrap()
            .percent = 75;
        preserve_age(&mut next, &first);
        assert_eq!(next[0].reading.as_ref().unwrap().value_since, now);
        assert_eq!(next[0].reading.as_ref().unwrap().observed, now + REFRESH);
        let parts = next[0].airpods.as_ref().unwrap();
        assert_eq!(parts.left.as_ref().unwrap().value_since, now);
        assert_eq!(parts.right.as_ref().unwrap().value_since, now + REFRESH);
    }

    #[test]
    fn process_read_timeout_and_cancel_are_bounded() {
        let (stop, cancel) = mpsc::channel();
        let now = Instant::now();
        assert_eq!(
            capture("/bin/echo", &["ok"], Duration::from_secs(1), &cancel).as_deref(),
            Some(&b"ok\n"[..])
        );
        assert!(capture("/bin/sleep", &["5"], Duration::from_millis(100), &cancel).is_none());
        drop(stop);
        assert!(capture("/bin/sleep", &["5"], Duration::from_secs(5), &cancel).is_none());
        assert!(now.elapsed() < Duration::from_secs(4));
    }
}
