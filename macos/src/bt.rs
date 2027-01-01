//! 蓝牙设备连接与多来源电量监控。
mod state;
pub use state::{AirPodsBattery,Device,DeviceKind,BatterySource,BatteryReading,FRESH_FOR};

mod bas;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(test)]
mod airpods;
pub mod compat;
pub(crate) use state::XboxBattery;

/// 识别顺序：具体型号词 → 通用名称词 → 蓝牙类别码 → 兜底名称词。
/// 短词（pen、mic、band…）按整词匹配，避免 OpenRun 里的 pen 被认成触控笔。
fn device_kind(name: &str, classic: bool, class: Option<u32>) -> DeviceKind {
    use DeviceKind::*;
    if class.is_some_and(|class| if classic { (class >> 8) & 0x1f == 2 } else { class >> 6 == 1 }) {
        return Phone;
    }
    let name = name.to_lowercase();
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let word = |w: &str| words.contains(&w);
    let any = |list: &[&str]| list.iter().any(|s| name.contains(s));
    if name.contains("airpods") { return if word("max") { Headphones } else if word("pro") { EarbudsStemTips } else { EarbudsStem }; }
    if name.contains("freebuds") && word("pro") { return EarbudsStemTips; }
    if any(&["joy-con", "joycon"]) { return JoyCon; }
    // Shokz 的开放式耳机不是骨传导，要先于骨传导规则。
    if any(&["openfit", "opendots", "freeclip", "ultra open", "耳夹"]) { return OpenEar; }
    if any(&["shokz", "aftershokz", "openmove", "openrun", "openswim", "骨传导"]) { return Bone; }
    if word("wf") || any(&["earbuds", "buds", "earphones", "入耳"]) { return Earbuds; }
    if word("wh") { return Headphones; }
    if any(&["hearing", "助听"]) { return HearingAid; }
    if any(&["trackpad", "touchpad", "触控板"]) { return Trackpad; }
    if any(&["keyboard", "键盘"]) { return Keyboard; }
    if any(&["mouse", "鼠标"]) { return Mouse; }
    if any(&["stylus", "手写笔", "触控笔"]) || word("pen") || word("pencil") { return Pen; }
    if any(&["presenter", "spotlight", "翻页"]) { return Presenter; }
    if any(&["gamepad", "controller", "dualsense", "dualshock", "手柄"]) { return Gamepad; }
    if any(&["speaker", "soundlink", "音箱", "音响"]) { return Speaker; }
    if any(&["microphone", "麦克风"]) || word("mic") { return Mic; }
    if any(&["遥控"]) || word("remote") { return Remote; }
    if any(&["ipad", "tablet", "matepad", "平板"]) { return Tablet; }
    if any(&["手表"]) || words.iter().any(|w| w.starts_with("watch")) { return Watch; }
    if any(&["手环"]) || word("band") { return Band; }
    if any(&["心率"]) || word("hrm") || word("heart") { return Health; }
    if let Some(class) = class {
        if classic {
            let minor = (class >> 2) & 0x3f;
            match (class >> 8) & 0x1f {
                1 if minor == 7 => return Tablet,
                4 => return match minor { 4 => Mic, 5 | 7 | 10 => Speaker, _ => Headphones },
                5 => return match ((class >> 6) & 3, (class >> 2) & 0xf) {
                    (1 | 3, _) => Keyboard, (2, _) => Mouse,
                    (_, 1 | 2) => Gamepad, (_, 3) => Remote, (_, 5 | 7) => Pen, _ => Other,
                },
                7 if minor == 1 => return Watch,
                9 => return Health,
                _ => {}
            }
        } else {
            // 低功耗蓝牙外观值：高 10 位是类别，低 6 位是子类别。
            match (class >> 6, class & 0x3f) {
                (15, 1) => return Keyboard,
                (15, 2) => return Mouse,
                (15, 3 | 4) => return Gamepad,
                (15, 5 | 7) => return Pen,
                (15, 9) => return Trackpad,
                (15, 10) => return Presenter,
                (2, 7) => return Tablet,
                (3, _) => return Watch,
                (6, _) => return Remote,
                (12 | 13 | 14 | 16 | 17 | 18 | 49 | 50, _) => return Health,
                (33, _) => return Speaker,
                (37, 1) => return Earbuds,
                (37, _) => return Headphones,
                (41, _) => return HearingAid,
                _ => {}
            }
        }
    }
    if any(&["headphone", "headset", "耳机"]) { return Headphones; }
    // 手机互联端点可能没有蓝牙类别，例如只上报「Xiaomi 15」或「一加 Ace 6T」。
    let xiaomi_phone = matches!(words.as_slice(),
        ["xiaomi" | "小米", model] | ["xiaomi" | "小米", model, "pro" | "ultra" | "lite"]
            if model.len() == 2 && model.bytes().all(|byte| byte.is_ascii_digit()));
    let oneplus_phone = name.strip_prefix("一加").or_else(|| name.strip_prefix("oneplus")).is_some_and(|tail| {
        // 互联端点可能省略品牌、Ace 和型号之间的空格。只接受完整机型，避免吞掉同品牌配件。
        let tail = tail.trim_start_matches([' ', '-', '_']);
        let model = tail.strip_prefix("ace").unwrap_or(tail);
        let mut parts = model.split([' ', '-', '_']).filter(|s| !s.is_empty());
        let Some(number) = parts.next() else { return false };
        let digits = number.strip_suffix(['t', 'r', 's', 'v']).unwrap_or(number);
        matches!(digits.len(), 1..=2) && digits.bytes().all(|byte| byte.is_ascii_digit())
            && matches!(parts.next(), None | Some("pro" | "ultra" | "turbo")) && parts.next().is_none()
    });
    if xiaomi_phone || oneplus_phone || name.contains("iphone") || name.contains("手机") || word("smartphone") {
        Phone
    } else {
        Other
    }
}

/// 释放最后一个发送端会唤醒后台线程并取消未完成的读取。
pub struct Service {
    pub rx: std::sync::mpsc::Receiver<Vec<Device>>,
    _stop: std::sync::mpsc::Sender<()>,
    failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Service {
    pub fn error(&self) -> Option<String> {
        self.failed.load(std::sync::atomic::Ordering::Relaxed).then(|| {
            crate::tr!("请检查系统设置中的蓝牙状态，岛仔会自动重试", "Check Bluetooth in System Settings. Daozai will retry.").to_owned()
        })
    }
}
pub fn spawn(_store: compat::Store) -> Service {
    use std::sync::{atomic::AtomicBool, mpsc, Arc};
    let (tx, rx) = mpsc::sync_channel(1);
    let (stop, cancel) = mpsc::channel();
    let failed = Arc::new(AtomicBool::new(false));
    #[cfg(target_os = "macos")]
    {
        let error = failed.clone();
        if std::thread::Builder::new().name("bluetooth".into())
            .spawn(move || macos::run(tx, cancel, error)).is_err()
        {
            failed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(target_os = "macos"))]
    drop((tx, cancel));
    Service { rx, _stop: stop, failed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "在本机读取已连接设备，仅输出设备数量和有电量读数的数量"]
    fn live_mac_connected_devices() {
        let service = spawn(Default::default());
        let devices = service.rx.recv_timeout(std::time::Duration::from_secs(18))
            .unwrap_or_else(|_| panic!("Bluetooth snapshot failed: {:?}", service.error()));
        assert!(service.error().is_none());
        assert!(devices.iter().all(|d| !d.id.is_empty() && !d.name.is_empty() && d.battery.is_none_or(|v| v <= 100)));
        println!("{} connected, {} reporting battery", devices.len(),
            devices.iter().filter(|d| d.battery.is_some()).count());
    }

    #[test]
    fn identifies_connected_audio_and_input_devices() {
        assert_eq!(device_kind("OpenMove by Shokz", true, Some(0x240418)), DeviceKind::Bone);
        assert_eq!(device_kind("QingLong 87 Ultra 8K", false, Some(961)), DeviceKind::Keyboard);
        assert_eq!(device_kind("MX Anywhere", false, Some(962)), DeviceKind::Mouse);
        assert_eq!(device_kind("耳机", true, Some(0x0404)), DeviceKind::Headphones);
        assert_eq!(device_kind("AirPods", true, None), DeviceKind::EarbudsStem);
        assert_eq!(device_kind("未知设备", false, None), DeviceKind::Other);
    }

    #[test]
    fn identifies_phones_without_misclassifying_peripherals_from_the_same_brand() {
        for name in [
            "Xiaomi 15", "Xiaomi 15 Ultra", "小米 15",
            "一加 Ace 6T", "一加Ace 6T", "一加 Ace6T", "一加Ace6T", "一加 Ace 5 Pro", "一加 13",
            "OnePlus Ace 6T", "OnePlus Ace6T", "OnePlusAce6T", "OnePlus 13R",
            "我的iPhone", "我的手机",
        ] {
            assert_eq!(device_kind(name, false, None), DeviceKind::Phone, "{name}");
        }
        assert_eq!(device_kind("Xiaomi Buds 5", false, None), DeviceKind::Earbuds);
        assert_eq!(device_kind("Xiaomi Wireless Mouse", false, None), DeviceKind::Mouse);
        assert_eq!(device_kind("OnePlus Buds Pro 3", false, None), DeviceKind::Earbuds);
        assert_eq!(device_kind("OnePlus Watch 2", false, None), DeviceKind::Watch);
        assert_eq!(device_kind("一加平板 Pro", false, None), DeviceKind::Tablet);
        assert_eq!(device_kind("OnePlus Pad 2", false, None), DeviceKind::Other);
        assert_eq!(device_kind("OnePlus Stylo 2", false, None), DeviceKind::Other);
        assert_eq!(device_kind("一加13 Pad", false, None), DeviceKind::Other);
        assert_eq!(device_kind("OnePlus Ace 6T Audio", false, None), DeviceKind::Other);
        assert_eq!(device_kind("已改名的鼠标", true, Some(2 << 8)), DeviceKind::Phone);
        assert_eq!(device_kind("已改名的键盘", false, Some(1 << 6)), DeviceKind::Phone);
    }

    #[test]
    fn recognizes_specific_models_before_generic_words() {
        use DeviceKind::*;
        for (name, kind) in [
            ("小明的 AirPods Pro", EarbudsStemTips), ("AirPods Max", Headphones), ("AirPods", EarbudsStem),
            ("HUAWEI FreeBuds Pro 3", EarbudsStemTips), ("Galaxy Buds2 Pro", Earbuds), ("WF-1000XM5", Earbuds),
            ("WH-1000XM5", Headphones), ("Shokz OpenFit", OpenEar), ("OpenRun Pro by Shokz", Bone),
            ("Joy-Con (L)", JoyCon), ("Xbox Wireless Controller", Gamepad), ("Magic Trackpad", Trackpad),
            ("Surface Slim Pen 2", Pen), ("HUAWEI M-Pencil", Pen), ("Logi Spotlight", Presenter),
            ("DJI Mic 2", Mic), ("Galaxy Watch6", Watch), ("HUAWEI WATCH GT 4", Watch), ("Mi Smart Band 8", Band),
            ("小米手环 8", Band), ("MatePad Pro", Tablet), ("JBL Flip 6 speaker", Speaker),
        ] { assert_eq!(device_kind(name, false, None), kind, "{name}"); }
    }

    #[test]
    fn recognizes_class_and_appearance_codes() {
        use DeviceKind::*;
        // 经典蓝牙：音频 · 麦克风、电脑 · 平板、外设 · 手柄 / 遥控 / 数字笔、可穿戴 · 手表。
        assert_eq!(device_kind("X", true, Some(0x0410)), Mic);
        assert_eq!(device_kind("X", true, Some(0x011C)), Tablet);
        assert_eq!(device_kind("X", true, Some(0x0508)), Gamepad);
        assert_eq!(device_kind("X", true, Some(0x050C)), Remote);
        assert_eq!(device_kind("X", true, Some(0x051C)), Pen);
        assert_eq!(device_kind("X", true, Some(0x0704)), Watch);
        // 低功耗外观值：触控板、演示遥控、数字笔、助听器、入耳耳机、心率。
        assert_eq!(device_kind("X", false, Some(15 << 6 | 9)), Trackpad);
        assert_eq!(device_kind("X", false, Some(15 << 6 | 10)), Presenter);
        assert_eq!(device_kind("X", false, Some(15 << 6 | 7)), Pen);
        assert_eq!(device_kind("X", false, Some(41 << 6)), HearingAid);
        assert_eq!(device_kind("X", false, Some(37 << 6 | 1)), Earbuds);
        assert_eq!(device_kind("X", false, Some(13 << 6)), Health);
    }

    #[test]
    fn summary_omits_missing_battery() {
        let d = Device { id: "1".into(), name: "Headset".into(), battery: None, kind: DeviceKind::Headphones, ..Default::default() };
        assert_eq!(d.summary(), "Headset");
        let d = Device { battery: Some(80), ..d };
        assert_eq!(d.summary(), "Headset · 电量 80%");
    }
}
