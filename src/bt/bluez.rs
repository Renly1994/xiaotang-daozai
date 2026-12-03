//! Linux/deepin 的蓝牙设备与电量：读 BlueZ（`org.bluez`）的系统 D-Bus 对象表。
//!
//! 与 Windows 那份 WMI / WinRT 采集保持同一套语义：
//! - 身份用 `mac:AA..` 作 id，岛上「常驻显示」的勾选（`settings.bluetooth_pinned`）跨平台通用；
//! - 名称、蓝牙类别（Class / LE Appearance）、BlueZ 给的功能图标都参与识别；
//! - 电量取 `org.bluez.Battery1.Percentage`（内核 HID/音频电池上报，BlueZ 转成 D-Bus 属性）；
//! - 断开后保留 10 分钟并置为未连接，和 Windows 的 `State` 一样，拔掉耳机不会让岛上突然空掉。
//!
//! 轮询而不是订阅信号：BlueZ 的属性变化要用 `PropertiesChanged` 订阅，那需要长连接；
//! 4 秒一次 `GetManagedObjects` 在空闲机器上只是一次几十毫秒的 fork，够用且没有常驻连接。
//!
//! 调试：`DAOZAI_BLUEZ_BUS=session` 让采集改走会话总线，用来对着假的 `org.bluez` 联调。

use super::{BatteryReading, BatterySource, Device, DeviceKind};
use crate::dbus::{self, Bus, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BLUEZ: &str = "org.bluez";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
/// BlueZ 的属性变化不会主动告诉我们，靠轮询取整份对象表。
const POLL: Duration = Duration::from_secs(4);
/// 断连设备的保留时长，与 Windows 的 `State` 一致。
const LINGER: Duration = Duration::from_secs(600);

fn bus() -> Bus {
    std::env::var("DAOZAI_BLUEZ_BUS")
        .ok()
        .and_then(|name| Bus::named(&name))
        .unwrap_or(Bus::System)
}

/// 两次采样之间的记忆：断连设备与“当前电量从什么时候开始”。
#[derive(Default)]
pub(super) struct Memory {
    live: HashMap<String, (Device, Instant)>,
    since: HashMap<String, (u8, Instant)>,
}

pub(super) fn run(tx: SyncSender<Vec<Device>>, stop: Arc<AtomicBool>, wake: impl Fn()) {
    let mut memory = Memory::default();
    let mut last: Option<Vec<Device>> = None;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if let Some(devices) = snapshot(&mut memory, now) {
            if last.as_ref() != Some(&devices) {
                // 界面线程只要最新一帧，塞不下就丢，下一轮还会再发。
                let _ = tx.try_send(devices.clone());
                wake();
                last = Some(devices);
            }
        }
        // 分片睡眠：退出时不必干等满一个轮询周期。
        let deadline = Instant::now() + POLL;
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// `None` 表示这一轮没读到（服务在但调用失败），保留上一份快照；
/// 机器上根本没有 BlueZ 时返回空列表，界面才会从「正在读取」变成「还没有连接的设备」。
fn snapshot(memory: &mut Memory, now: Instant) -> Option<Vec<Device>> {
    let Some(value) = dbus::call(
        bus(),
        BLUEZ,
        "/",
        "org.freedesktop.DBus.ObjectManager.GetManagedObjects",
        &[],
    ) else {
        let installed = dbus::list_names(bus())
            .iter()
            .any(|name| name == BLUEZ);
        return (!installed).then(Vec::new);
    };
    Some(devices_from(&value, memory, now))
}

/// 把对象表里所有 `org.bluez.Device1` 拼成界面用的设备列表。
fn devices_from(value: &Value, memory: &mut Memory, now: Instant) -> Vec<Device> {
    let Some(objects) = dbus::as_dict(value) else {
        return Vec::new();
    };
    let mut connected = Vec::new();
    let mut present = BTreeSet::new();
    for (path, interfaces) in objects {
        let Some(interfaces) = interfaces.as_dict() else { continue };
        let Some(device) = dbus::lookup(interfaces, DEVICE).and_then(Value::as_dict) else {
            continue;
        };
        let Some(address) = address_of(device, path) else { continue };
        let id = format!("mac:{address}");
        if !dbus::flag(device, "Connected").unwrap_or(false) {
            continue;
        }
        present.insert(id.clone());
        let name = name_of(device, &address);
        let reading = battery_of(interfaces).map(|percent| {
            let since = match memory.since.get(&id) {
                Some(&(value, since)) if value == percent => since,
                _ => now,
            };
            memory.since.insert(id.clone(), (percent, since));
            let mut reading = BatteryReading::new(percent, BatterySource::Gatt, now, None);
            // 值没变就一直沿用首次读到的时间，界面据此显示「已保持多久」。
            reading.value_since = since;
            reading
        });
        let device = Device {
            id: id.clone(),
            name,
            battery: reading.as_ref().map(|reading| reading.percent),
            kind: kind_of(device),
            reading,
            connected: true,
            ..Device::default()
        };
        memory.live.insert(id.clone(), (device.clone(), now));
        connected.push(device);
    }
    // 刚断开的设备继续留着（置为未连接），超过 LINGER 才彻底移除。
    let Memory { live, since } = memory;
    live.retain(|id, (_, seen)| present.contains(id) || now.saturating_duration_since(*seen) < LINGER);
    since.retain(|id, _| live.contains_key(id));
    let mut devices: Vec<Device> = connected;
    devices.extend(
        live.values()
            .filter(|(device, _)| !present.contains(&device.id))
            .map(|(device, _)| Device {
                connected: false,
                ..device.clone()
            }),
    );
    devices.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| a.id.cmp(&b.id)));
    devices
}

fn address_of(device: &[(String, Value)], path: &str) -> Option<String> {
    let raw = dbus::text(device, "Address")
        .filter(|value| !value.is_empty())
        .or_else(|| {
            // 没有 Address 属性时从对象路径还原：/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF
            let tail = path.rsplit('/').next()?.strip_prefix("dev_")?;
            Some(tail.replace('_', ":"))
        })?;
    super::state::normalize_address(&raw)
}

fn name_of(device: &[(String, Value)], address: &str) -> String {
    dbus::text(device, "Alias")
        .or_else(|| dbus::text(device, "Name"))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| address.to_string())
}

fn battery_of(interfaces: &[(String, Value)]) -> Option<u8> {
    let props = dbus::lookup(interfaces, BATTERY)?.as_dict()?;
    let percent = dbus::number(props, "Percentage")?;
    (0.0..=100.0).contains(&percent).then_some(percent.round() as u8)
}

fn kind_of(device: &[(String, Value)]) -> DeviceKind {
    let class = dbus::number(device, "Class").map(|value| value as u32);
    // 经典蓝牙用 Class，低功耗设备用 16 位 Appearance；两者编码规则与 Windows 那份一致。
    let appearance = dbus::number(device, "Appearance").map(|value| value as u32);
    let kind = super::device_kind(
        &dbus::text(device, "Alias")
            .or_else(|| dbus::text(device, "Name"))
            .unwrap_or_default(),
        class.is_some(),
        class.or(appearance),
    );
    if kind != DeviceKind::Other {
        return kind;
    }
    // 名字认不出来时用 BlueZ 给的功能图标兜底。
    icon_kind(dbus::text(device, "Icon").as_deref())
}

fn icon_kind(icon: Option<&str>) -> DeviceKind {
    use DeviceKind::*;
    match icon.unwrap_or_default() {
        "audio-headset" | "audio-headphones" => Headphones,
        "audio-card" | "audio-speakers" => Speaker,
        "input-keyboard" | "input-keyboard-virtual" => Keyboard,
        "input-mouse" | "input-mouse-virtual" => Mouse,
        "input-tablet" => Tablet,
        "input-gaming" | "input-joystick" => Gamepad,
        "phone" => Phone,
        _ => Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实 BlueZ 的对象表结构：适配器 + 一台耳机（带 Battery1）+ 一台没上报电量的键盘。
    fn managed_objects() -> Value {
        dbus::parse(
            "({objectpath '/org/bluez/hci0': {'org.bluez.Adapter1': {'Address': <'C4:3D:1A:08:2E:FA'>}}, \
            objectpath '/org/bluez/hci0/dev_14_3A_EA_1B_2C_3D': {'org.bluez.Device1': {'Address': <'14:3A:EA:1B:2C:3D'>, 'Alias': <'小明的 AirPods Pro'>, 'Class': <uint32 2360324>, 'Icon': <'audio-headset'>, 'Connected': <true>, 'Paired': <true>}, 'org.bluez.Battery1': {'Percentage': <byte 0x52>}}, \
            objectpath '/org/bluez/hci0/dev_A4_C1_38_9E_77_10': {'org.bluez.Device1': {'Address': <'A4:C1:38:9E:77:10'>, 'Name': <'MX Keys'>, 'Appearance': <uint16 961>, 'Connected': <true>}}, \
            objectpath '/org/bluez/hci0/dev_90_9C_4A_11_22_33': {'org.bluez.Device1': {'Address': <'90:9C:4A:11:22:33'>, 'Alias': <'Xiaomi 15'>, 'Connected': <false>, 'Paired': <true>}}})",
        )
        .expect("示例对象表应能解析")
    }

    #[test]
    fn maps_bluetooth_devices_with_battery_and_kind() {
        let mut memory = Memory::default();
        let devices = devices_from(&managed_objects(), &mut memory, Instant::now());
        assert_eq!(devices.len(), 2, "只列已连接的设备：{devices:#?}");
        let airpods = &devices[0];
        assert_eq!(airpods.id, "mac:143AEA1B2C3D");
        assert_eq!(airpods.name, "小明的 AirPods Pro");
        assert_eq!(airpods.kind, DeviceKind::EarbudsStemTips);
        assert_eq!(airpods.battery, Some(82), "0x52 应读成 82");
        assert!(airpods.reading.as_ref().is_some_and(|reading| {
            reading.source == BatterySource::Gatt && reading.charging.is_none()
        }));
        let keyboard = &devices[1];
        assert_eq!(keyboard.name, "MX Keys");
        assert_eq!(keyboard.kind, DeviceKind::Keyboard, "Appearance 961 是键盘");
        assert_eq!(keyboard.battery, None);
        assert!(keyboard.connected);
    }

    #[test]
    fn disconnected_devices_linger_then_disappear() {
        let mut memory = Memory::default();
        let now = Instant::now();
        let first = devices_from(&managed_objects(), &mut memory, now);
        assert!(first.iter().all(|device| device.connected));

        // 下一轮耳机断开了：仍出现在列表里，但标记为未连接、保留电量。
        let unplugged = dbus::parse(
            "({objectpath '/org/bluez/hci0/dev_14_3A_EA_1B_2C_3D': {'org.bluez.Device1': {'Address': <'14:3A:EA:1B:2C:3D'>, 'Alias': <'小明的 AirPods Pro'>, 'Connected': <false>}}})",
        )
        .unwrap();
        let devices = devices_from(&unplugged, &mut memory, now + Duration::from_secs(30));
        assert_eq!(devices.len(), 2);
        assert!(!devices[0].connected);
        assert_eq!(devices[0].battery, Some(82));

        // 超过保留时长后彻底消失。
        let devices = devices_from(&unplugged, &mut memory, now + LINGER + Duration::from_secs(1));
        assert!(devices.is_empty(), "超过 {LINGER:?} 应移除：{devices:#?}");
    }

    #[test]
    fn battery_value_since_survives_unchanged_reads() {
        let mut memory = Memory::default();
        let now = Instant::now();
        devices_from(&managed_objects(), &mut memory, now);
        let devices = devices_from(&managed_objects(), &mut memory, now + Duration::from_secs(8));
        let reading = devices[0].reading.as_ref().unwrap();
        assert_eq!(reading.value_since, now, "电量没变时应沿用首次读到的时间");
        assert!(
            reading.observed > now,
            "每次成功读取都要刷新读取时间，界面的「几秒前读取」才不会停在过去"
        );
    }

    #[test]
    fn icon_guesses_kind_when_the_name_tells_nothing() {
        assert_eq!(icon_kind(Some("audio-headset")), DeviceKind::Headphones);
        assert_eq!(icon_kind(Some("input-mouse")), DeviceKind::Mouse);
        assert_eq!(icon_kind(Some("input-tablet")), DeviceKind::Tablet);
        assert_eq!(icon_kind(Some("phone")), DeviceKind::Phone);
        assert_eq!(icon_kind(None), DeviceKind::Other);
    }

    /// 端到端：对着会话总线上假的 org.bluez 走一遍 `gdbus` → 解析 → `Device`。
    /// 手动运行：`python3 /tmp/fake_bluez.py &`，再
    /// `DAOZAI_BLUEZ_BUS=session cargo test --lib bluez::tests::reads_a_live_bluez_service -- --ignored`
    #[test]
    #[ignore = "需要先起假的 org.bluez 并设置 DAOZAI_BLUEZ_BUS=session"]
    fn reads_a_live_bluez_service() {
        let mut memory = Memory::default();
        let devices = snapshot(&mut memory, Instant::now()).expect("应能读到对象表");
        assert!(
            devices.iter().any(|device| device.name == "小明的 AirPods Pro" && device.battery == Some(82)),
            "应读到耳机与 82% 电量：{devices:#?}"
        );
        assert!(devices
            .iter()
            .any(|device| device.name == "MX Keys" && device.kind == DeviceKind::Keyboard));
    }

    #[test]
    fn missing_address_falls_back_to_the_object_path() {
        let device = dbus::parse("({'Alias': <'Buds'>, 'Connected': <true>})").unwrap();
        let props = device.as_dict().unwrap();
        assert_eq!(
            address_of(props, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").as_deref(),
            Some("AABBCCDDEEFF")
        );
        assert_eq!(address_of(props, "/org/bluez/hci0"), None);
    }
}
