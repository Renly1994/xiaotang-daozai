//! macOS 的系统数据：电量、网络、音量、屏幕与闲置时间。
//!
//! 与 Windows 的 `system.rs` 提供同样的快照形状，界面层不需要区分平台。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

/// 与 Windows 外壳相同的系统快照字段（只保留界面实际读取的部分）。
#[derive(Clone, Default, PartialEq)]
pub struct Snapshot {
    pub network: bool,
    /// 系统主音量（0..100）与静音状态。
    pub volume: Option<(u32, bool)>,
    /// 输出设备标识，切换设备时用来延迟音量提示。
    pub audio_endpoint: String,
}

impl Snapshot {
    /// 相对上一份快照的变化，交给界面弹提示。
    pub fn changes(&self, previous: &Self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        // 提示类型由共享界面按中文键识别并翻译。切设备、采样失败或恢复时都不是调音量。
        if self.audio_endpoint == previous.audio_endpoint && self.volume != previous.volume {
            if let (Some(_), Some((level, muted))) = (previous.volume, self.volume) {
                let body = if muted { "已静音".into() } else { format!("音量 {level}%") };
                out.push(("系统音量".into(), body));
            }
        }
        if self.network != previous.network {
            let body = if self.network { "网络已连接" } else { "网络已断开" };
            out.push(("网络连接".into(), body.into()));
        }
        out
    }
}

/// 后台观察线程推给主线程的更新。
pub struct Observation {
    pub system: Snapshot,
    /// macOS 没有 Windows 的输入法布局概念，恒为 None。
    pub input: Option<crate::input::State>,
}

struct Shared {
    snapshot: Mutex<Snapshot>,
    stop: AtomicBool,
}

impl Shared {
    fn update(&self, next: Snapshot, first: bool) -> Option<Observation> {
        let mut last = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if !first && *last == next {
            return None;
        }
        *last = next.clone();
        Some(Observation { system: next, input: None })
    }
}

static SHARED: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

/// 启动后台采样线程；返回给主线程接收更新的通道。
pub fn observe(ctx: egui::Context, initial: Snapshot) -> mpsc::Receiver<Observation> {
    let shared = SHARED
        .get_or_init(|| {
            Arc::new(Shared {
                snapshot: Mutex::new(initial),
                stop: AtomicBool::new(false),
            })
        })
        .clone();
    shared.stop.store(false, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("daozai-system".into())
        .spawn(move || {
            // 首次采样必须送达，否则稳定的网络和音量会一直显示为启动时的默认值。
            let mut first = true;
            while !shared.stop.load(Ordering::Relaxed) {
                if let Some(observation) = shared.update(read_snapshot(), first) {
                    if tx.send(observation).is_err() {
                        break;
                    }
                    first = false;
                    ctx.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(600));
            }
        });
    rx
}

/// 当前缓存的系统快照。
pub fn snapshot() -> Snapshot {
    SHARED
        .get()
        .map(|shared| shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

fn read_snapshot() -> Snapshot {
    let device = audio_property(1, *b"dOut", *b"glob").filter(|&id| id != 0);
    Snapshot {
        network: network_online(),
        volume: device.and_then(device_volume).or_else(read_volume),
        audio_endpoint: device.map(|id| id.to_string()).unwrap_or_default(),
    }
}

// ---------------------------------------------------------------- 电池

/// 电池电量（0..100）与是否在充电。台式机没有电池时返回 None。
pub fn read_power() -> (Option<u8>, bool) {
    let output = std::process::Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output();
    let Ok(output) = output else { return (None, true) };
    if !output.status.success() {
        return (None, true);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // 没有电池时 pmset 输出 "InternalBattery-0 …" 之外只有 AC Power 描述。
    if !text.contains("InternalBattery") {
        return (None, true);
    }
    let mut level = None;
    for token in text.split_whitespace() {
        if let Some(percent) = token.strip_suffix("%;") {
            level = percent.parse::<u8>().ok();
        } else if token.ends_with("%;") {
            level = token.trim_end_matches("%;").parse::<u8>().ok();
        }
    }
    let charging = text.contains("charging") && !text.contains("discharging");
    (level, charging)
}

// ---------------------------------------------------------------- 网络

fn network_online() -> bool {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::{CFString, CFStringRef};

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyValue(store: *const std::ffi::c_void, key: CFStringRef) -> CFTypeRef;
    }

    // 即使离线，scutil --nwi 也会打印 IPv4、IPv6 标题。只看系统是否选定主接口。
    let primary = CFString::new("PrimaryInterface");
    ["State:/Network/Global/IPv4", "State:/Network/Global/IPv6"].iter().any(|key| {
        let key = CFString::new(key);
        // SAFETY: 空会话表示一次性查询。Copy 返回持有的对象，按实际类型检查后再读字典。
        let raw = unsafe { SCDynamicStoreCopyValue(std::ptr::null(), key.as_concrete_TypeRef()) };
        if raw.is_null() {
            return false;
        }
        let value = unsafe { CFType::wrap_under_create_rule(raw) };
        value.downcast_into::<CFDictionary>()
            .is_some_and(|dict| dict.contains_key(&primary.as_CFTypeRef()))
    })
}

// ---------------------------------------------------------------- 音量

/// 读取 Core Audio 的 32 位主通道属性。系统对象 1 的 dOut 是当前默认输出设备 ID。
fn audio_property(object: u32, selector: [u8; 4], scope: [u8; 4]) -> Option<u32> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void,
            size: *mut u32, data: *mut c_void,
        ) -> i32;
    }
    let address = Address {
        selector: u32::from_be_bytes(selector),
        scope: u32::from_be_bytes(scope),
        element: 0,
    };
    let mut value = 0u32;
    let mut size = std::mem::size_of_val(&value) as u32;
    // SAFETY: Address 对应 AudioObjectPropertyAddress，无附加参数。缓冲区长度按字节传入。
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut value as *mut u32).cast())
    };
    (status == 0 && size == 4).then_some(value)
}

fn device_volume(device: u32) -> Option<(u32, bool)> {
    let level = f32::from_bits(audio_property(device, *b"volm", *b"outp")?);
    let muted = audio_property(device, *b"mute", *b"outp")? != 0;
    (0.0..=1.0).contains(&level).then(|| ((level * 100.0).round() as u32, muted))
}

/// 部分设备只有分声道音量，没有主通道，交给系统合并读数。
fn read_volume() -> Option<(u32, bool)> {
    let script = "set s to (get volume settings)\n\
                  return (output volume of s as text) & \"|\" & (output muted of s as text)";
    let output = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let (level, muted) = text.trim().split_once('|')?;
    let level = level.trim().parse::<u32>().ok()?.min(100);
    Some((level, muted.trim() == "true"))
}

/// 把系统主音量设为 0..100。
pub fn set_volume(level: u32) {
    let level = level.min(100);
    let _ = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(format!("set volume output volume {level} without output muted"))
        .spawn();
}

/// 切换系统静音。
pub fn toggle_mute() {
    // get volume settings 是只读快照，必须用 set volume 把变化写回系统。
    let script = "if output muted of (get volume settings) then\n\
                      set volume without output muted\n\
                  else\n\
                      set volume with output muted\n\
                  end if";
    let _ = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .spawn();
}

// ---------------------------------------------------------------- 闲置与锁屏

/// 距离上一次用户输入过了多少秒。
pub fn idle_seconds() -> Option<f64> {
    use core_graphics::event_source::CGEventSourceStateID;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: CGEventSourceStateID, event: u32) -> f64;
    }
    // SAFETY: 查询当前会话的任意输入事件（kCGAnyInputEventType），不安装监听器。
    let seconds = unsafe {
        CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::CombinedSessionState, u32::MAX)
    };
    (seconds.is_finite() && seconds >= 0.0).then_some(seconds)
}

/// 屏幕是否已锁定（登录界面）。
///
/// 用 `ioreg` 读控制台的锁定标志；读不到时按未锁屏处理。
pub fn screen_locked() -> bool {
    let output = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-n", "Root", "-d", "1", "-a"])
        .output();
    let Ok(output) = output else { return false };
    if !output.status.success() {
        return false;
    }
    String::from_utf8_lossy(&output.stdout).contains("<key>IOConsoleLocked</key>\n\t<true/>")
}

// ---------------------------------------------------------------- 打开与定位

/// 用默认应用打开文件、目录或网址。
pub fn open_path(path: &std::path::Path) -> Result<(), String> {
    let output = std::process::Command::new("/usr/bin/open")
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(crate::tr!("无法打开，请检查文件位置和默认应用", "Could not open. Check the file location and default apps.").into())
    }
}

/// 在访达中定位文件。
pub fn reveal(path: &std::path::Path) -> Result<(), String> {
    let output = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(crate::tr!("无法定位文件", "Could not reveal the file").into())
    }
}

/// 用系统文件选择框挑文件；`multiple` 允许一次选多个。
pub fn pick_files(_title: &str, multiple: bool) -> Result<Vec<std::path::PathBuf>, String> {
    crate::macos::dialog::pick_files(multiple)
}

/// 播放提示音。
pub fn play_sound(name: &str) {
    let path = format!("/System/Library/Sounds/{name}.aiff");
    if std::path::Path::new(&path).exists() {
        let _ = std::process::Command::new("/usr/bin/afplay").arg(path).spawn();
    }
}

/// 记录采样时刻，供界面计算进度外推。
pub fn now() -> Instant {
    Instant::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_is_delivered_even_when_it_matches_the_default() {
        let shared = Shared {
            snapshot: Mutex::new(Snapshot::default()),
            stop: AtomicBool::new(false),
        };
        assert!(shared.update(Snapshot::default(), true).is_some());
        assert!(shared.update(Snapshot::default(), false).is_none());
        let online = Snapshot { network: true, ..Default::default() };
        let event = shared.update(online.clone(), false).unwrap();
        assert!(event.system.network);
        assert!(shared.update(online, false).is_none());
        assert_eq!(Snapshot::default().changes(&event.system), vec![("网络连接".into(), "网络已断开".into())]);
    }

    #[test]
    fn volume_hud_ignores_missing_samples_and_device_switches() {
        let mut current = Snapshot {
            audio_endpoint: "1".into(),
            volume: Some((38, false)),
            ..Default::default()
        };
        let start = current.clone();
        current.volume = None;
        assert!(current.changes(&start).is_empty());
        assert!(start.changes(&current).is_empty());
        current.volume = Some((38, true));
        assert_eq!(current.changes(&start), vec![("系统音量".into(), "已静音".into())]);
        current.audio_endpoint = "2".into();
        assert!(current.changes(&start).is_empty());
    }
}
