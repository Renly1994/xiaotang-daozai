//! 独立于 USB 枚举查询电量。每个查询的回包只归入发起查询时的设备记录。
use super::compat::{builtin_receivers, BatteryProtocol, Package};
use super::{usb_battery_protocols, BatteryReading, BatterySource, Device, DeviceKind, FRESH_FOR};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_READS: usize = 4;
const POLL_INTERVAL: Duration = Duration::from_secs(60);
// CompX 的 0x4A 会重置键盘的休眠计时。即使鼠标一直在动，也留足两分钟休眠的余量。
const COMPX_KEYBOARD_INTERVAL: Duration = Duration::from_secs(150);
const RETRY_INTERVAL: Duration = Duration::from_secs(20);

type Read = fn(&str, BatteryProtocol, bool) -> usb_battery_protocols::NativeRead;

#[derive(Default)]
struct TargetUpdate {
    reading: Option<BatteryReading>,
    paired_keyboard: Option<BatteryReading>,
    device_name: Option<&'static str>,
    ambiguous: bool,
}

// 页面启停也不能让同一个物理实例同时收发两组请求。
static ACTIVE_READS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub(super) fn is_reading(id: &str) -> bool {
    ACTIVE_READS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(id)
}

struct ReadSlot(String);

impl ReadSlot {
    fn acquire(id: &str) -> Option<Self> {
        let mut active = ACTIVE_READS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active.len() >= MAX_READS || active.contains(id) {
            return None;
        }
        active.insert(id.to_owned());
        Some(Self(id.to_owned()))
    }
}

impl Drop for ReadSlot {
    fn drop(&mut self) {
        ACTIVE_READS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.0);
    }
}

/// 只有能确认设备类型的协议才提供图标。
fn native_icon_kind(protocol: BatteryProtocol, id: &str) -> Option<DeviceKind> {
    use BatteryProtocol::*;
    match protocol {
        CompXKeyboard | VgnV98Pro | Fa70Windows | MchoseK87V3 => Some(DeviceKind::Keyboard),
        Haute4ds | BeitongKp40e => Some(DeviceKind::Gamepad),
        InphicIn10 | InphicOm6239 | EndgameXm2we | MouseFeature83 | Vaxee4k | MchoseM7Ultra | MchoseA5ProMax
        | AlienwareAw610m | RapooVt9MaxV2 | AulaSc580 | AulaL9 | MachenikeM721 | AresonFa7c => {
            Some(DeviceKind::Mouse)
        }
        HyperXCloudIiCore | HyperXCloudIiiS | HyperXCloudAlpha2 | SteelSeriesNova7 | SteelSeriesNovaElite | IkfV11 | ZhuAudioZg4 => {
            Some(DeviceKind::Headphones)
        }
        CompX => match id.strip_prefix("usb:USB\\")?.split_once('\\')?.0 {
            "VID_373B&PID_11D9" | "VID_373B&PID_1278" | "VID_373B&PID_1067" => Some(DeviceKind::Mouse),
            _ => None,
        },
        LogitechHidpp20 | RogOmni => None,
    }
}

// C53F 也被航世键盘使用。罗技的完整厂商接口组合来自 #267 的 G304 反馈。
fn lightspeed_c53f(name: &str, usages: &[(Option<u8>, u16, u16)]) -> bool {
    !name.contains("HW098SC-2") && usages.contains(&(Some(1), 0xffbc, 0x88))
        && [1, 2, 4].iter().all(|&u| usages.contains(&(Some(2), 0xff00, u)))
}

pub(super) fn fa7c_supported(product: &str, usages: &[(Option<u8>, u16, u16)], enhanced: bool) -> bool {
    // FA7C 多型号共用。未标出型号的设备优先保留已启用的增强组件。
    (super::receivers::aj199_product(product) || (!enhanced && product == "2.4g wireless receiver"))
        && [(0xff01, 0), (0xff02, 2), (0xff03, 0), (0xff04, 2)].iter()
            .all(|&(page, usage)| usages.contains(&(Some(1), page, usage)))
}

fn sc580_interface(usages: &[(Option<u8>, u16, u16)]) -> bool {
    usages.contains(&(Some(2), 0xff02, 0)) && !usages.iter().any(|&(_, p, u)| (p, u) == (0xff01, 0x10))
}

struct Target {
    protocol: BatteryProtocol,
    next_read: Instant,
    match_started: Option<Instant>,
    task: Option<Receiver<TargetUpdate>>,
    reading: Option<BatteryReading>,
    paired_keyboard: Option<BatteryReading>,
    device_name: Option<&'static str>,
    receiver_label: Option<(String, Option<DeviceKind>)>,
}

impl Target {
    fn new(protocol: BatteryProtocol, now: Instant) -> Self {
        Self {
            protocol,
            next_read: now,
            match_started: None,
            task: None,
            reading: None,
            paired_keyboard: None,
            device_name: None,
            receiver_label: None,
        }
    }

    fn retry(&mut self, now: Instant) {
        self.next_read = self.match_started.and_then(|start| super::match_retry(start, now))
            .unwrap_or_else(|| {
                self.match_started = None;
                now + RETRY_INTERVAL
            });
    }

    fn defer_idle_keyboard(&mut self, now: Instant, idle_seconds: fn() -> f64) -> bool {
        if !matches!(self.protocol, BatteryProtocol::CompXKeyboard | BatteryProtocol::MchoseK87V3) || self.match_started.is_some() || idle_seconds() < 30.0 {
            return false;
        }
        self.next_read = now + RETRY_INTERVAL;
        true
    }

    fn collect(&mut self, now: Instant) {
        let Some(task) = &self.task else { return };
        let result = match task.try_recv() {
            Ok(update) => update,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => TargetUpdate::default(),
        };
        self.task = None;
        let fresh = result.reading.iter().chain(&result.paired_keyboard).any(|r| {
            self.match_started.is_none_or(|start| r.observed >= start)
        });
        if result.paired_keyboard.is_some() {
            self.paired_keyboard = result.paired_keyboard;
        }
        // 系统属性可能一直不存在，仅在用户主动适配时短暂重试。
        let windows_level = self.protocol == BatteryProtocol::Fa70Windows;
        if fresh || windows_level && self.match_started.is_none() {
            self.match_started = None;
            self.next_read = now + if matches!(self.protocol, BatteryProtocol::CompXKeyboard | BatteryProtocol::MchoseK87V3) {
                COMPX_KEYBOARD_INTERVAL
            } else {
                POLL_INTERVAL
            };
        } else {
            self.retry(now);
        }
        // 普通漏读按 FRESH_FOR 过期，系统属性消失、冲突或换设备时立即清除。
        if windows_level || result.ambiguous || result.reading.is_some()
            || result.device_name.is_some() && result.device_name != self.device_name
        {
            self.reading = result.reading;
        }
        if result.ambiguous || result.device_name.is_some() {
            self.device_name = result.device_name;
        }
    }
}

pub(super) struct Poller {
    targets: BTreeMap<String, Target>,
    read: Read,
}

impl Poller {
    pub(super) fn new() -> Self {
        Self {
            targets: BTreeMap::new(),
            read: usb_battery_protocols::read,
        }
    }

    pub(super) fn sync(
        &mut self,
        devices: &[Device],
        pack: Option<&Package>,
        now: Instant,
        enhancement_available: bool,
    ) {
        let mut previous = std::mem::take(&mut self.targets);
        for device in devices {
            let Some(hardware) = device
                .id
                .strip_prefix("usb:USB\\")
                .and_then(|instance| instance.split_once('\\'))
                .map(|(hardware, _)| hardware)
            else {
                continue;
            };
            let protocol = if hardware == "VID_0B05&PID_1ACE" {
                // 已启用的增强组件能识别配对型号，保留既有设备标识和常驻选择。
                (!enhancement_available).then_some(BatteryProtocol::RogOmni)
            } else if hardware == "VID_054C&PID_0CE6" {
                // 枚举已校验过该物理实例是 Haute 4DS，原装有线手柄不会进入此处。
                Some(BatteryProtocol::Haute4ds)
            } else if hardware == "VID_20BC&PID_5195" {
                Some(BatteryProtocol::BeitongKp40e)
            } else if hardware == "VID_24AE&PID_1473" {
                Some(BatteryProtocol::RapooVt9MaxV2)
            } else if hardware == "VID_38A6&PID_28FD" {
                Some(BatteryProtocol::AulaL9)
            } else if hardware == "VID_25A7&PID_FA7C" {
                let product = device.id.strip_prefix("usb:").and_then(super::receivers::usb_product_name);
                product.filter(|p| fa7c_supported(&p.trim().to_ascii_lowercase(),
                    &super::usb_hid::interface_usages(&device.id), enhancement_available))
                    .map(|_| BatteryProtocol::AresonFa7c)
            } else if hardware == "VID_1A2C&PID_8FFF" {
                (device.name == super::receivers::M721_RECEIVER).then_some(BatteryProtocol::MachenikeM721)
            } else if hardware == "VID_38B1&PID_3419" {
                Some(BatteryProtocol::IkfV11)
            } else if hardware == "VID_3654&PID_5055" {
                (device.name == super::receivers::ZG4_RECEIVER).then_some(BatteryProtocol::ZhuAudioZg4)
            } else if hardware == "VID_3837&PID_1015" {
                (device.name == super::receivers::K87_RECEIVER).then_some(BatteryProtocol::MchoseK87V3)
            } else if hardware == "VID_089D&PID_062F" {
                sc580_interface(&super::usb_hid::interface_usages(&device.id)).then_some(BatteryProtocol::AulaSc580)
            } else if hardware == "VID_046D&PID_C53F" {
                lightspeed_c53f(&device.name, &super::usb_hid::interface_usages(&device.id)).then_some(BatteryProtocol::LogitechHidpp20)
            } else if hardware == "VID_320F&PID_5088" && device.name == super::receivers::V98_PRO_RECEIVER {
                Some(BatteryProtocol::VgnV98Pro)
            } else if hardware == "VID_25A7&PID_FA70" && device.receiver_icon_kind == Some(DeviceKind::Keyboard) {
                Some(BatteryProtocol::Fa70Windows)
            } else {
                builtin_receivers()
                    .battery_protocol(hardware)
                    .or_else(|| pack?.battery_protocol(hardware))
            };
            let Some(protocol) = protocol else { continue };
            // FA65 是共用接收器。增强组件已经按本体报告区分了其他型号，优先让它采集。
            if enhancement_available && protocol == BatteryProtocol::InphicIn10 {
                continue;
            }
            let mut target = previous
                .remove(&device.id)
                .filter(|old| old.protocol == protocol)
                .unwrap_or_else(|| Target::new(protocol, now));
            // 新枚举的名称和图标优先于上次扫描的快照。
            target.receiver_label = None;
            self.targets.insert(device.id.clone(), target);
        }
    }

    pub(super) fn refresh(&mut self, now: Instant) {
        for target in self.targets.values_mut() {
            target.match_started = Some(now);
            target.next_read = now;
        }
    }

    pub(super) fn protocol(&self, id: &str) -> Option<BatteryProtocol> {
        self.targets.get(id).map(|target| target.protocol)
    }

    pub(super) fn target_ids(&self) -> impl Iterator<Item = &str> {
        self.targets.keys().map(String::as_str)
    }

    pub(super) fn invalidate(&mut self, id: &str) {
        if let Some(target) = self.targets.get_mut(id) {
            let now = Instant::now();
            let match_started = target.match_started.filter(|start| now < *start + super::MATCH_WINDOW);
            *target = Target { match_started, ..Target::new(target.protocol, now) };
        }
    }

    // 查询、重插检测和增强组件仍按物理设备协调，最后才拆成两个独立的显示身份。
    pub(super) fn expand_pairs(&self, devices: &[Device], now: Instant) -> Option<Vec<Device>> {
        if !self.targets.values().any(|t| t.protocol == BatteryProtocol::RogOmni) {
            return None;
        }
        let mut rows = Vec::with_capacity(devices.len() + 1);
        for device in devices {
            let Some(target) = self.targets.get(&device.id).filter(|t| t.protocol == BatteryProtocol::RogOmni) else {
                rows.push(device.clone());
                continue;
            };
            let keyboard = target.paired_keyboard.as_ref()
                .filter(|r| now.saturating_duration_since(r.observed) <= FRESH_FOR);
            if device.reading.is_some() {
                rows.push(Device {
                    name: crate::tr!("ROG Omni 鼠标", "ROG Omni mouse").into(),
                    receiver_icon_kind: Some(DeviceKind::Mouse),
                    ..device.clone()
                });
            } else if keyboard.is_none() {
                rows.push(device.clone());
            }
            if let Some(reading) = keyboard {
                rows.push(Device {
                    id: format!("{}#keyboard", device.id),
                    name: crate::tr!("ROG Omni 键盘", "ROG Omni keyboard").into(),
                    receiver_icon_kind: Some(DeviceKind::Keyboard),
                    battery: Some(reading.percent),
                    reading: Some(reading.clone()),
                    ..device.clone()
                });
            }
        }
        Some(rows)
    }

    pub(super) fn poll(
        &mut self,
        devices: &mut [Device],
        now: Instant,
        blocked: impl Fn(&str) -> bool,
    ) {
        for device in devices {
            if let Some(target) = self.targets.get_mut(&device.id) {
                target.collect(now);
                if let Some(name) = target.device_name {
                    if device.name != name {
                        let previous = std::mem::replace(&mut device.name, name.into());
                        target.receiver_label.get_or_insert((previous, device.receiver_icon_kind));
                        device.receiver_icon_kind = super::receivers::named_device_kind(name).or(device.receiver_icon_kind);
                    }
                } else if let Some((name, kind)) = target.receiver_label.take() {
                    device.name = name;
                    device.receiver_icon_kind = kind;
                }
                device.reading = target
                    .reading
                    .as_ref()
                    .filter(|reading| now.saturating_duration_since(reading.observed) <= FRESH_FOR)
                    .cloned();
                device.battery = device.reading.as_ref().map(|reading| reading.percent);
                device.receiver_icon_kind = device
                    .receiver_icon_kind
                    .or_else(|| native_icon_kind(target.protocol, &device.id));
                if target.task.is_none() && now >= target.next_read && !blocked(&device.id) {
                    if target.defer_idle_keyboard(now, crate::system::idle_seconds) {
                        continue;
                    }
                    let Some(slot) = ReadSlot::acquire(&device.id) else {
                        continue;
                    };
                    let (tx, rx) = mpsc::channel();
                    let (protocol, read) = (target.protocol, self.read);
                    let identify = device.reading.is_none() && protocol == BatteryProtocol::LogitechHidpp20
                        && matches!(device.id.split('\\').nth(1), Some("VID_046D&PID_C54D" | "VID_046D&PID_C539" | "VID_046D&PID_C53F"));
                    let worker = thread::Builder::new()
                        .name("daozai-usb-battery".into())
                        .spawn(move || {
                            let result = read(&slot.0, protocol, identify);
                            let observed = Instant::now();
                            let reading = |(percent, charging)| (percent <= 100).then(|| {
                                let mut sample = BatteryReading::new(percent, BatterySource::UsbReceiver, observed, charging);
                                sample.approximate = result.approximate;
                                sample
                            });
                            let _ = tx.send(TargetUpdate {
                                reading: result.battery.and_then(reading),
                                paired_keyboard: result.paired_keyboard.and_then(reading),
                                device_name: result.device_name,
                                ambiguous: result.ambiguous,
                            });
                            drop(slot);
                        });
                    if worker.is_ok() {
                        target.task = Some(rx);
                    } else {
                        target.retry(now);
                    }
                }
            } else {
                device.battery = None;
                device.reading = None;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn native_receiver_fixture(hardware: &str, level: u8) -> Device {
    let now = Instant::now();
    let id = format!(r"usb:USB\{hardware}\FIXTURE");
    let mut device = Device {
        name: builtin_receivers().receiver_name(hardware).unwrap().into(),
        id: id.clone(),
        kind: DeviceKind::Receiver24G,
        ..Device::default()
    };
    let mut battery = Poller::new();
    battery.sync(std::slice::from_ref(&device), None, now, false);
    let (tx, rx) = mpsc::channel();
    battery.targets.get_mut(&id).unwrap().task = Some(rx);
    tx.send(TargetUpdate {
        reading: Some(BatteryReading::new(
            level, BatterySource::UsbReceiver, now, Some(false),
        )),
        ..Default::default()
    }).unwrap();
    battery.poll(std::slice::from_mut(&mut device), now, |_| true);
    device
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fa70_uses_only_its_own_windows_reading_and_clears_missing_levels() {
        let now = Instant::now();
        let mut devices = [("FA70", DeviceKind::Keyboard), ("FA70&MI_00", DeviceKind::Keyboard),
            ("FA70", DeviceKind::Mouse), ("FA71", DeviceKind::Keyboard)]
            .map(|(pid, kind)| Device {
                id: format!(r"usb:USB\VID_25A7&PID_{pid}\{kind:?}"),
                kind: DeviceKind::Receiver24G,
                receiver_icon_kind: Some(kind),
                ..Default::default()
            });
        let mut poller = Poller::new();
        poller.sync(&devices, None, now, true);
        assert_eq!(poller.target_ids().count(), 1);
        assert_eq!(poller.protocol(&devices[0].id), Some(BatteryProtocol::Fa70Windows));
        for level in [Some(0), Some(85), None] {
            let (tx, rx) = mpsc::channel();
            poller.targets.get_mut(&devices[0].id).unwrap().task = Some(rx);
            let reading = level.map(|v| BatteryReading::new(v, BatterySource::UsbReceiver, now, None));
            tx.send(TargetUpdate { reading, ..Default::default() }).unwrap();
            poller.poll(&mut devices, now, |_| true);
            assert_eq!(devices[0].battery, level);
            assert_eq!(poller.targets[&devices[0].id].next_read, now + POLL_INTERVAL);
            assert!(devices[1..].iter().all(|device| device.reading.is_none()));
        }
    }

    #[test]
    fn rog_omni_pair_expires_independently_and_is_cleared_on_replug() {
        let id = r"usb:USB\VID_0B05&PID_1ACE\TEST";
        let mut devices = vec![Device { id: id.into(), kind: DeviceKind::Receiver24G, ..Default::default() }];
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut poller = Poller::new();
        poller.sync(&devices, None, now, true);
        assert_eq!(poller.protocol(id), None);
        poller.sync(&devices, None, now, false);
        assert_eq!(poller.protocol(id), Some(BatteryProtocol::RogOmni));
        let (tx, rx) = mpsc::channel();
        poller.targets.get_mut(id).unwrap().task = Some(rx);
        tx.send(TargetUpdate {
            reading: Some(BatteryReading::new(77, BatterySource::UsbReceiver, now, Some(false))),
            paired_keyboard: Some(BatteryReading::new(78, BatterySource::UsbReceiver, later, Some(true))),
            ..Default::default()
        }).unwrap();
        poller.poll(&mut devices, later, |_| true);
        let pair = poller.expand_pairs(&devices, later).unwrap();
        assert_eq!(pair.len(), 2);
        assert_eq!((pair[0].icon_kind(), pair[0].battery), (DeviceKind::Mouse, Some(77)));
        assert_eq!((pair[1].icon_kind(), pair[1].battery), (DeviceKind::Keyboard, Some(78)));
        assert_ne!(pair[0].id, pair[1].id);
        poller.poll(&mut devices, later + FRESH_FOR, |_| true);
        assert_eq!(poller.expand_pairs(&devices, later + FRESH_FOR).unwrap(), pair[1..]);
        poller.invalidate(id);
        poller.poll(&mut devices, later, |_| true);
        assert_eq!(poller.expand_pairs(&devices, later).unwrap(), devices);
        assert_eq!(devices[0].battery, None);
    }

    #[test]
    fn lightspeed_only_queries_listed_receivers_with_unambiguous_ids() {
        let mut poller = Poller::new();
        let devices: Vec<_> = ["C539", "C53D", "C541", "C545", "C547", "C54D", "C53F", "C543", "C548"]
            .into_iter().map(|pid| Device {
                id: format!(r"usb:USB\VID_046D&PID_{pid}\FIXTURE"),
                kind: DeviceKind::Receiver24G,
                ..Default::default()
            }).collect();
        poller.sync(&devices, None, Instant::now(), false);
        for device in &devices[..6] {
            assert_eq!(poller.protocol(&device.id), Some(BatteryProtocol::LogitechHidpp20), "{}", device.id);
        }
        for device in &devices[6..] {
            assert_eq!(poller.protocol(&device.id), None, "{}", device.id);
        }
    }

    #[test]
    fn fa7c_requires_a_known_product_and_all_four_vendor_collections() {
        let signature = [(Some(1), 0xff01, 0), (Some(1), 0xff02, 2),
                         (Some(1), 0xff03, 0), (Some(1), 0xff04, 2)];
        assert!(fa7c_supported("ajazz aj199", &signature, true));
        assert!(fa7c_supported("aj199", &signature, false));
        assert!(fa7c_supported("2.4g wireless receiver", &signature, false));
        assert!(!fa7c_supported("2.4g wireless receiver", &signature, true));
        assert!(!fa7c_supported("vgn f1", &signature, false));
        assert!(!fa7c_supported("aj199 pro", &signature, false));
        assert!(!fa7c_supported("", &signature, false));
        for i in 0..4 {
            let mut wrong = signature;
            wrong[i].0 = Some(0);
            assert!(!fa7c_supported("aj199", &wrong, false));
        }
    }

    #[test]
    fn c53f_and_sc580_require_their_own_vendor_collections() {
        let signature = [(Some(1), 0xffbc, 0x88), (Some(2), 0xff00, 1),
            (Some(2), 0xff00, 2), (Some(2), 0xff00, 4)];
        assert!(lightspeed_c53f("USB Receiver", &signature));
        assert!(!lightspeed_c53f("航世 HW098SC-2 2.4G 接收器", &signature));
        assert!(!lightspeed_c53f("USB Receiver", &signature[1..]));
        assert!(!lightspeed_c53f("USB Receiver", &[(Some(0), 1, 6)]));
        assert!(sc580_interface(&[(Some(2), 0xff02, 0)]));
        assert!(!sc580_interface(&[(Some(1), 0xff01, 0x10)]));
    }

    #[test]
    fn hidpp_paired_mouse_uses_verified_model_and_clears_it_on_unplug() {
        let now = Instant::now();
        let id = r"usb:USB\VID_046D&PID_C54D\MODEL";
        let device = Device { id: id.into(), kind: DeviceKind::Receiver24G, ..Default::default() };
        let mut devices = [device.clone()];
        let mut poller = Poller::new();
        poller.sync(&devices, None, now, false);
        let (tx, rx) = mpsc::channel();
        poller.targets.get_mut(id).unwrap().task = Some(rx);
        tx.send(TargetUpdate {
            reading: Some(BatteryReading::new(63, BatterySource::UsbReceiver, now, Some(false))),
            device_name: Some("罗技 G PRO X SUPERLIGHT 2"),
            ..Default::default()
        }).unwrap();
        poller.poll(&mut devices, now, |_| true);
        assert_eq!(devices[0].name, "罗技 G PRO X SUPERLIGHT 2");
        assert_eq!(devices[0].icon_kind(), DeviceKind::Mouse);
        assert_eq!(devices[0].battery, Some(63));
        poller.invalidate(id);
        devices[0] = device;
        poller.poll(&mut devices, now, |_| true);
        assert_eq!(devices[0].icon_kind(), DeviceKind::Receiver24G);
        assert!(devices[0].battery.is_none());
        assert!(devices[0].name.is_empty());
    }

    #[test]
    fn hidpp_multiple_slots_clear_previous_single_device_sample() {
        let now = Instant::now();
        let id = r"usb:USB\VID_046D&PID_C54D\MULTI";
        let mut devices = [Device {
            id: id.into(), name: "罗技 LIGHTSPEED 接收器".into(),
            kind: DeviceKind::Receiver24G, ..Default::default()
        }];
        let mut poller = Poller::new();
        poller.sync(&devices, None, now, false);
        let target = poller.targets.get_mut(id).unwrap();
        target.reading = Some(BatteryReading::new(79, BatterySource::UsbReceiver, now, None));
        target.device_name = Some("罗技 G PRO X SUPERLIGHT 2");
        poller.poll(&mut devices, now, |_| true);
        assert_eq!(devices[0].icon_kind(), DeviceKind::Mouse);
        let (tx, rx) = mpsc::channel();
        poller.targets.get_mut(id).unwrap().task = Some(rx);
        tx.send(TargetUpdate { ambiguous: true, ..Default::default() }).unwrap();
        poller.poll(&mut devices, now + POLL_INTERVAL, |_| true);
        assert_eq!(devices[0].name, "罗技 LIGHTSPEED 接收器");
        assert_eq!(devices[0].icon_kind(), DeviceKind::Receiver24G);
        assert!(devices[0].reading.is_none() && devices[0].battery.is_none());
    }

    #[test]
    fn missed_native_poll_keeps_the_sample_only_until_its_original_expiry() {
        let start = Instant::now();
        let id = r"usb:USB\VID_046D&PID_C54D\TEST";
        let mut devices = [Device { id:id.into(), kind:DeviceKind::Receiver24G, ..Default::default() }];
        let mut poller = Poller::new();
        poller.sync(&devices, None, start, false);
        let target = poller.targets.get_mut(id).unwrap();
        target.reading = Some(BatteryReading::new(0, BatterySource::UsbReceiver, start, Some(false)));
        let (tx, rx) = mpsc::channel();
        target.task = Some(rx);
        tx.send(TargetUpdate::default()).unwrap();
        let missed = start + POLL_INTERVAL;
        poller.poll(&mut devices, missed, |_| true);
        assert_eq!(devices[0].battery, Some(0));
        assert_eq!(devices[0].reading.as_ref().unwrap().observed, start);
        assert_eq!(poller.targets[id].next_read, missed + RETRY_INTERVAL);
        poller.poll(&mut devices, start + FRESH_FOR + Duration::from_millis(1), |_| true);
        assert!(devices[0].reading.is_none() && devices[0].battery.is_none());
    }

    #[test]
    fn compx_keyboard_poll_leaves_room_for_sleep_even_with_mouse_activity() {
        let now = Instant::now();
        let mut target = Target::new(BatteryProtocol::CompXKeyboard, now);
        let (tx, rx) = mpsc::channel();
        target.task = Some(rx);
        tx.send(TargetUpdate {
            reading: Some(BatteryReading::new(68, BatterySource::UsbReceiver, now, Some(false))),
            ..Default::default()
        }).unwrap();
        target.collect(now);
        assert!(target.next_read > now + Duration::from_secs(130));
        assert!(target.next_read < now + FRESH_FOR);
        let due = target.next_read;
        assert!(target.defer_idle_keyboard(due, || 30.0));
        assert_eq!(target.next_read, due + RETRY_INTERVAL);
        assert!(!target.defer_idle_keyboard(target.next_read, || 0.5));
        target.match_started = Some(due);
        assert!(!target.defer_idle_keyboard(due, || 45.0));
        assert!(!Target::new(BatteryProtocol::CompX, now).defer_idle_keyboard(due, || 60.0));
        assert_eq!(target.reading.unwrap().observed, now);
    }

    #[test]
    fn kp40e_only_routes_the_confirmed_receiver_to_native_battery() {
        let devices = ["5195", "5194", "5195&MI_01"].map(|pid| Device {
            id: format!(r"usb:USB\VID_20BC&PID_{pid}\TEST"), ..Default::default()
        });
        let mut poller = Poller::new();
        poller.sync(&devices, None, Instant::now(), true);
        assert_eq!(poller.target_ids().collect::<Vec<_>>(), [devices[0].id.as_str()]);
        let protocol = poller.protocol(&devices[0].id).unwrap();
        assert_eq!(native_icon_kind(protocol, &devices[0].id), Some(DeviceKind::Gamepad));
        assert!(builtin_receivers().receiver_name("VID_20BC&PID_5195").is_some());
    }

    #[test]
    fn smart_match_retries_every_native_protocol_until_a_fresh_level() {
        use BatteryProtocol::*;
        let start = Instant::now();
        let retry = start + Duration::from_secs(3);
        let end = start + super::super::MATCH_WINDOW;
        let mut poller = Poller::new();
        for protocol in [CompX, CompXKeyboard, VgnV98Pro, Fa70Windows, InphicIn10, InphicOm6239,
            LogitechHidpp20, EndgameXm2we, HyperXCloudIiCore, HyperXCloudIiiS,
            HyperXCloudAlpha2, SteelSeriesNova7, SteelSeriesNovaElite, MouseFeature83,
            Vaxee4k, MchoseM7Ultra, MchoseA5ProMax, Haute4ds, BeitongKp40e, AlienwareAw610m,
            RapooVt9MaxV2, AulaSc580, AulaL9, MachenikeM721, IkfV11, ZhuAudioZg4, MchoseK87V3, RogOmni] {
            poller.targets.insert(format!("{protocol:?}"), Target::new(protocol, start));
        }
        let complete = |target: &mut Target, now, reading| {
            let (tx, rx) = mpsc::channel();
            target.task = Some(rx);
            tx.send(TargetUpdate { reading, ..Default::default() }).unwrap();
            target.collect(now);
        };
        poller.refresh(start);
        for target in poller.targets.values_mut() {
            complete(target, start, None);
            assert_eq!(target.next_read, retry, "{:?}", target.protocol);
            let old = BatteryReading::new(83, BatterySource::UsbReceiver, start - Duration::from_secs(1), None);
            complete(target, retry, Some(old));
            assert!(target.next_read < end);
            let fresh = BatteryReading::new(0, BatterySource::UsbReceiver, retry, None);
            complete(target, retry, Some(fresh));
            let interval = if matches!(target.protocol, CompXKeyboard | MchoseK87V3) { COMPX_KEYBOARD_INTERVAL } else { POLL_INTERVAL };
            assert_eq!(target.next_read, retry + interval);
            if target.protocol == MchoseK87V3 {
                assert!(target.defer_idle_keyboard(retry + interval, || 30.0));
                target.match_started = Some(retry + interval);
                assert!(!target.defer_idle_keyboard(retry + interval, || 30.0));
            }
        }
        poller.refresh(retry);
        poller.invalidate("CompXKeyboard");
        let other = poller.targets.get_mut("CompX").unwrap();
        complete(other, retry, Some(BatteryReading::new(90, BatterySource::UsbReceiver, retry, None)));
        let target = poller.targets.get_mut("CompXKeyboard").unwrap();
        assert_eq!(target.match_started, Some(retry));
        assert!(target.reading.is_none());
        complete(target, end - Duration::from_secs(1), None);
        assert!(target.next_read <= retry + super::super::MATCH_WINDOW);
        target.reading = Some(BatteryReading::new(45, BatterySource::UsbReceiver, start, None));
        complete(target, end + Duration::from_millis(2500), None);
        assert_eq!(target.reading.as_ref().unwrap().observed, start);
        assert!(target.next_read > retry + super::super::MATCH_WINDOW);
        assert_eq!(poller.targets["CompX"].next_read, retry + POLL_INTERVAL);
        let target = poller.targets.get_mut("CompXKeyboard").unwrap();
        complete(target, end + Duration::from_secs(3), None);
        assert_eq!(target.next_read, end + Duration::from_secs(3) + RETRY_INTERVAL);
        let mut idle = Target::new(CompX, start);
        complete(&mut idle, start, None);
        assert_eq!(idle.next_read, start + RETRY_INTERVAL);
    }

    #[test]
    fn plugin_mapping_enables_battery_and_unplug_discards_previous_read() {
        let mut devices = vec![Device {
            id: r"usb:USB\VID_3554&PID_F58A\RECEIVER".into(),
            ..Default::default()
        }];
        let package = Package::parse(
            br#"{
            "id":"daozai.wireless-receivers","api_version":2,"version":"1.1.0",
            "receivers":[{"vid":"3554","pid":"F58A","name":"VXE R1","battery_protocol":"compx"}]
        }"#,
        )
        .unwrap();
        let id = devices[0].id.clone();
        let now = Instant::now();
        let mut battery = Poller::new();
        battery.read = |_, _, _| usb_battery_protocols::NativeRead::default();
        battery.sync(&devices, None, now, false);
        assert!(battery.targets.is_empty());
        battery.sync(&devices, Some(&package), now, false);
        let (tx, rx) = mpsc::channel();
        battery.targets.get_mut(&id).unwrap().task = Some(rx);
        tx.send(TargetUpdate {
            reading: Some(BatteryReading::new(
                0,
                BatterySource::UsbReceiver,
                now,
                Some(false),
            )),
            ..Default::default()
        })
        .unwrap();
        battery.poll(&mut devices, now, |_| false);
        assert_eq!(devices[0].battery, Some(0));
        let (late_tx, late_rx) = mpsc::channel();
        battery.targets.get_mut(&id).unwrap().task = Some(late_rx);
        battery.sync(&[], Some(&package), now, false);
        battery.sync(&devices, Some(&package), now, false);
        assert!(late_tx.send(TargetUpdate::default()).is_err());
        battery.poll(&mut devices, now, |_| false);
        assert_eq!(devices[0].battery, None);
        battery.sync(&devices, None, now, false);
        assert!(battery.targets.is_empty());
    }

    #[test]
    fn native_receiver_icons_survive_without_fresh_battery() {
        use DeviceKind::{Headphones, Keyboard, Mouse, Receiver24G};
        let now = Instant::now();
        let mut battery = Poller::new();
        let mut devices: Vec<_> = [
            "VID_258A&PID_01BB",
            "VID_373B&PID_11D9",
            "VID_373B&PID_1278",
            "VID_046D&PID_C547",
            "VID_046D&PID_C548",
        ].iter().map(|id| Device {
            id: format!(r"usb:USB\{id}\FIXTURE"),
            kind: Receiver24G,
            ..Default::default()
        }).collect();
        // Resolve the real host catalog, then pass results through Poller::poll,
        // the same dispatch that feeds list, detail, and resident rendering.
        battery.sync(&devices, None, now, false);
        for (device, level) in devices.iter().zip([Some(50), Some(95), Some(0), Some(63), None]) {
            if let Some(level) = level {
                let (tx, rx) = mpsc::channel();
                battery.targets.get_mut(&device.id).unwrap().task = Some(rx);
                tx.send(TargetUpdate {
                    reading: Some(BatteryReading::new(
                        level,
                        BatterySource::UsbReceiver,
                        now,
                        Some(level == 50),
                    )),
                    ..Default::default()
                })
                .unwrap();
            } else {
                assert!(!battery.targets.contains_key(&device.id));
            }
        }
        battery.poll(&mut devices, now, |_| true);
        for (device, (level, icon)) in devices.iter().zip([
            (Some(50), Keyboard),
            (Some(95), Mouse),
            (Some(0), Mouse),
            (Some(63), Receiver24G),
            (None, Receiver24G),
        ]) {
            assert_eq!(device.kind, Receiver24G);
            assert_eq!(device.battery, level);
            assert_eq!(device.icon_kind(), icon, "{}", device.id);
        }
        assert_eq!(devices[0].reading.as_ref().unwrap().charging, Some(true));

        battery.poll(&mut devices, now + FRESH_FOR + Duration::from_secs(1), |_| true);
        assert!(devices.iter().all(|device| device.battery.is_none()));
        assert_eq!(
            devices.iter().map(Device::icon_kind).collect::<Vec<_>>(),
            [Keyboard, Mouse, Mouse, Receiver24G, Receiver24G],
        );

        assert_eq!(native_icon_kind(BatteryProtocol::HyperXCloudIiiS, ""), Some(Headphones));
        assert_eq!(native_icon_kind(BatteryProtocol::CompX, r"usb:USB\VID_FFFF&PID_0001\FIXTURE"), None);
    }

    #[test]
    fn aw610m_uses_its_own_protocol_even_with_legacy_compatibility_entries() {
        let device = Device {
            id: r"usb:USB\VID_0461&PID_4EC0\FIXTURE".into(),
            kind: DeviceKind::Receiver24G,
            ..Default::default()
        };
        let expected = builtin_receivers().battery_protocol("VID_0461&PID_4EC0")
            .expect("AW610M 应有内置电量协议");
        assert_eq!(expected, BatteryProtocol::AlienwareAw610m);
        let mut poller = Poller::new();
        let now = Instant::now();
        poller.sync(std::slice::from_ref(&device), None, now, false);
        assert_eq!(poller.targets[&device.id].protocol, expected);
        for old_protocol in ["compx", "mouse-feature-83"] {
            let manifest = format!(r#"{{
                "id":"daozai.wireless-receivers","api_version":2,"version":"1.5.14",
                "receivers":[{{"vid":"0461","pid":"4EC0","name":"Alienware AW610M","battery_protocol":"{old_protocol}"}}]
            }}"#);
            let pack = Package::parse(manifest.as_bytes()).unwrap();
            poller.sync(std::slice::from_ref(&device), Some(&pack), now, true);
            assert_eq!(poller.targets[&device.id].protocol, expected);
        }
    }

    #[test]
    fn usb_battery_keeps_shared_fa65_with_its_existing_enhanced_reader() {
        let devices = [Device {
            id: r"usb:USB\VID_1D57&PID_FA65\RECEIVER".into(),
            ..Device::default()
        }];
        let mut battery = Poller::new();
        let now = Instant::now();
        battery.sync(&devices, None, now, false);
        assert_eq!(battery.target_ids().count(), 1);
        battery.sync(&devices, None, now, true);
        assert_eq!(battery.target_ids().count(), 0);
        battery.sync(&devices, None, now, false);
        assert_eq!(battery.target_ids().count(), 1);
    }

    #[test]
    fn om6239_poller_updates_model_name_mouse_icon_and_battery() {
        let now = Instant::now();
        let id = r"usb:USB\VID_32C2&PID_0027\FIXTURE";
        let mut devices = vec![Device {
            id: id.into(),
            name: "英菲克 2.4G 键鼠接收器".into(),
            kind: DeviceKind::Receiver24G,
            ..Default::default()
        }];
        let mut battery = Poller::new();
        battery.sync(&devices, None, now, false);
        assert_eq!(battery.target_ids().count(), 1);
        let (tx, rx) = mpsc::channel();
        battery.targets.get_mut(id).unwrap().task = Some(rx);
        tx.send(TargetUpdate {
            reading: Some(BatteryReading::new(
                50,
                BatterySource::UsbReceiver,
                now,
                Some(false),
            )),
            device_name: Some("英菲克 INX SE"),
            ..Default::default()
        })
        .unwrap();
        battery.poll(&mut devices, now, |_| true);
        assert_eq!(devices[0].name, "英菲克 INX SE");
        assert_eq!(devices[0].battery, Some(50));
        assert_eq!(devices[0].icon_kind(), DeviceKind::Mouse);

        battery.poll(&mut devices, now + FRESH_FOR + Duration::from_secs(1), |_| true);
        assert_eq!(devices[0].name, "英菲克 INX SE");
        assert_eq!(devices[0].battery, None);
        // 过期只隐藏电量，识别到的鼠标仍保留型号和图标。
        assert_eq!(devices[0].icon_kind(), DeviceKind::Mouse);
    }

    #[test]
    fn usb_battery_slot_stays_reserved_until_the_old_query_exits() {
        let id = r"usb:USB\VID_3554&PID_F58A\SLOT";
        let previous = ReadSlot::acquire(id).unwrap();
        assert!(ReadSlot::acquire(id).is_none());
        assert!(ReadSlot::acquire(r"usb:USB\VID_3554&PID_F58A\OTHER").is_some());
        drop(previous);
        assert!(ReadSlot::acquire(id).is_some());
    }
}
