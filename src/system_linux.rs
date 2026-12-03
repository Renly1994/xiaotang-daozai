//! Linux 的系统状态采样：主音量、网络连接、键盘锁定键。
//!
//! 与 Windows 版 `Snapshot` 同形（字段名与 `changes()` 文案一致），这样 `main.rs` 里
//! 消费快照的代码两平台可以共用一份，不给界面加平台分支。
//!
//! 数据来源刻意选「一定有、且不需要守护进程授权」的通道：
//! - 音量：`wpctl`（PipeWire），缺失时退回 `pactl`（PulseAudio）；
//! - 网络：`/proc/net/route` 的默认路由 + `/sys/class/net/<if>/operstate`；
//! - 锁定键：X11 `GetKeyboardControl` 的 LED 位（见 `x11_surface`）。

use std::path::Path;

use crate::x11_surface;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkKind {
    Wifi,
    Ethernet,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub volume: Option<(u32, bool)>,
    pub audio_endpoint: Option<String>,
    pub caps: bool,
    pub num: bool,
    pub scroll: bool,
    pub network: bool,
    pub network_kind: NetworkKind,
}

impl Snapshot {
    pub fn read() -> Self {
        let (volume, audio_endpoint) = audio();
        let (network, network_kind) = network_state(Path::new("/sys/class/net"), &route_table());
        // 键盘 LED 需要一条 X 连接：每 5 秒查一次，不必常驻。
        let (caps, num, scroll) = x11_surface::X11::connect()
            .and_then(|x| x.locks())
            .unwrap_or((false, false, false));
        Self { volume, audio_endpoint, caps, num, scroll, network, network_kind }
    }

    /// 与上一份快照比较，产出可以播报的变化；文案与 Windows 版逐字一致。
    pub fn changes(&self, old: &Self) -> Vec<(String, String)> {
        let mut out = vec![];
        if self.audio_endpoint == old.audio_endpoint && self.volume != old.volume {
            if let Some((v, mute)) = self.volume {
                out.push((
                    "系统音量".into(),
                    if mute { "已静音".into() } else { format!("音量 {v}%") },
                ));
            }
        }
        if self.caps != old.caps {
            out.push(("大写锁定".into(), if self.caps { "已开启" } else { "已关闭" }.into()));
        }
        if self.network != old.network || self.network && self.network_kind != old.network_kind {
            let kind = if self.network { self.network_kind } else { old.network_kind };
            let status = if self.network { "网络已连接" } else { "网络已断开" };
            out.push((
                "网络连接".into(),
                match kind {
                    NetworkKind::Wifi => format!("Wi-Fi · {status}"),
                    NetworkKind::Ethernet => format!("以太网 · {status}"),
                    NetworkKind::Other => status.into(),
                },
            ));
        }
        out
    }
}

/// 命令行工具的输出；不存在或非零退出都当作「读不到」。
fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn audio() -> (Option<(u32, bool)>, Option<String>) {
    if let Some(text) = run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        let volume = parse_wpctl_volume(&text);
        let endpoint = run("wpctl", &["inspect", "@DEFAULT_AUDIO_SINK@"])
            .as_deref()
            .and_then(parse_node_name);
        return (volume, endpoint);
    }
    let volume = run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"])
        .as_deref()
        .and_then(parse_pactl_volume)
        .map(|percent| {
            let muted = run("pactl", &["get-sink-mute", "@DEFAULT_SINK@"])
                .as_deref()
                .is_some_and(parse_pactl_mute);
            (percent, muted)
        });
    let endpoint = run("pactl", &["get-default-sink"]).map(|name| name.trim().to_string());
    (volume, endpoint.filter(|name| !name.is_empty()))
}

/// `Volume: 0.16` → `(16, false)`；带 `[MUTED]` 时静音。
fn parse_wpctl_volume(text: &str) -> Option<(u32, bool)> {
    let line = text.lines().find(|line| line.trim_start().starts_with("Volume:"))?;
    let level = line.split(':').nth(1)?.split_whitespace().next()?.parse::<f64>().ok()?;
    Some(((level.clamp(0.0, 1.0) * 100.0).round() as u32, text.contains("[MUTED]")))
}

/// `wpctl inspect` 输出里的 `node.name = "..."`；用来判断输出设备有没有被换掉。
fn parse_node_name(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (_, rest) = line.split_once("node.name")?;
        let value = rest.trim_start().strip_prefix('=')?.trim().trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// `Volume: front-left: 45875 /  70% / -9.29 dB, ...` → `70`。
fn parse_pactl_volume(text: &str) -> Option<u32> {
    let before = text.split('%').next()?;
    let digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse::<u32>().ok().map(|v| v.min(100))
}

fn parse_pactl_mute(text: &str) -> bool {
    text.split(':').nth(1).is_some_and(|value| value.trim() == "yes")
}

fn route_table() -> String {
    std::fs::read_to_string("/proc/net/route").unwrap_or_default()
}

/// `/proc/net/route` 里目的地址为 `00000000` 的那条就是默认路由，返回它的接口名。
fn parse_default_route(text: &str) -> Option<String> {
    text.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace();
        let iface = fields.next()?;
        let destination = fields.next()?;
        (destination == "00000000").then(|| iface.to_string())
    })
}

/// 一张网卡的可判定属性。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Link {
    name: String,
    up: bool,
    wireless: bool,
}

impl Link {
    fn kind(&self) -> NetworkKind {
        if self.wireless { NetworkKind::Wifi } else { NetworkKind::Ethernet }
    }
}

fn read_links(root: &Path) -> Vec<Link> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return vec![];
    };
    let mut links = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "lo" {
            continue;
        }
        let dir = root.join(&name);
        let up = std::fs::read_to_string(dir.join("operstate"))
            .is_ok_and(|state| state.trim() == "up");
        // 无线网卡一定带 `wireless` 或 `phy80211` 节点，有线网卡没有。
        let wireless = dir.join("wireless").exists() || dir.join("phy80211").exists();
        links.push(Link { name, up, wireless });
    }
    links
}

/// 默认路由所在网卡在线即为联网；找不到默认路由时退回「任意网卡在线」。
fn network_state(root: &Path, route: &str) -> (bool, NetworkKind) {
    let links = read_links(root);
    let default = parse_default_route(route);
    let chosen = default
        .as_deref()
        .and_then(|name| links.iter().find(|link| link.name == name))
        .or_else(|| links.iter().find(|link| link.up));
    match chosen {
        Some(link) if link.up => (true, link.kind()),
        Some(link) => (false, link.kind()),
        None => (false, NetworkKind::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpctl_volume_and_mute_are_read_from_one_line() {
        assert_eq!(parse_wpctl_volume("Volume: 0.16\n"), Some((16, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.65 [MUTED]\n"), Some((65, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.00\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("no sink\n"), None);
    }

    #[test]
    fn node_name_identifies_the_output_device() {
        let text = "id 51, type PipeWire:Interface:Node\n  * media.class = \"Audio/Sink\"\n  * node.name = \"alsa_output.pci-0000_00_1f.3.analog-stereo\"\n";
        assert_eq!(
            parse_node_name(text).as_deref(),
            Some("alsa_output.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(parse_node_name("id 51\n"), None);
    }

    #[test]
    fn pactl_fallback_reads_percent_and_mute() {
        let text = "Volume: front-left: 45875 /  70% / -9.29 dB,   front-right: 45875 /  70% / -9.29 dB\n        balance 0.00\n";
        assert_eq!(parse_pactl_volume(text), Some(70));
        assert!(parse_pactl_mute("Mute: yes\n"));
        assert!(!parse_pactl_mute("Mute: no\n"));
    }

    #[test]
    fn default_route_is_the_zero_destination_entry() {
        let text = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                    enp3s0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                    enp3s0\t0000A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(parse_default_route(text).as_deref(), Some("enp3s0"));
        assert_eq!(parse_default_route("Iface\tDestination\n"), None);
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn sysfs(name: &str, wifi: bool, up: bool) -> std::path::PathBuf {
        // 每个用例独占一份目录：同名网卡（wlp2s0）的用例并行跑时否则会互相删目录。
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir()
            .join(format!("daozai-net-{}-{seq}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir.join("operstate"), if up { "up\n" } else { "down\n" });
        if wifi {
            std::fs::create_dir_all(dir.join("wireless")).unwrap();
        }
        root
    }

    #[test]
    fn wifi_link_with_default_route_reports_wireless() {
        let root = sysfs("wlp2s0", true, true);
        let route = "Iface\tDestination\tGateway\nwlp2s0\t00000000\t0100A8C0\n";
        assert_eq!(network_state(&root, route), (true, NetworkKind::Wifi), "links={:?}", read_links(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wired_link_reports_ethernet() {
        let root = sysfs("enp3s0", false, true);
        let route = "Iface\tDestination\nenp3s0\t00000000\n";
        assert_eq!(network_state(&root, route), (true, NetworkKind::Ethernet));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn downed_default_route_counts_as_disconnected_but_keeps_the_kind() {
        let root = sysfs("wlp2s0", true, false);
        let route = "Iface\tDestination\nwlp2s0\t00000000\n";
        assert_eq!(network_state(&root, route), (false, NetworkKind::Wifi));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_sysfs_never_panics() {
        assert_eq!(network_state(Path::new("/nonexistent-daozai"), ""), (false, NetworkKind::Other));
    }

    /// 真机取证：`cargo test -- --ignored --nocapture` 时打印当前快照。
    #[test]
    #[ignore]
    fn prints_the_live_snapshot() {
        let snapshot = Snapshot::read();
        println!(
            "volume={:?} endpoint={:?} caps={} num={} scroll={} network={} kind={:?}",
            snapshot.volume,
            snapshot.audio_endpoint,
            snapshot.caps,
            snapshot.num,
            snapshot.scroll,
            snapshot.network,
            snapshot.network_kind
        );
        assert!(snapshot.volume.is_some(), "本机应有默认输出设备：{snapshot:?}");
    }

    #[test]
    fn changes_match_the_windows_wording() {
        let old = Snapshot {
            volume: Some((40, false)),
            audio_endpoint: Some("sink".into()),
            network: true,
            network_kind: NetworkKind::Wifi,
            ..Default::default()
        };
        let mut new = old.clone();
        new.volume = Some((55, false));
        new.caps = true;
        assert_eq!(
            new.changes(&old),
            vec![
                ("系统音量".to_string(), "音量 55%".to_string()),
                ("大写锁定".to_string(), "已开启".to_string()),
            ]
        );
        // 换输出设备时系统会恢复该设备的音量，不弹音量提示。
        let mut switched = new.clone();
        switched.audio_endpoint = Some("hdmi".into());
        assert_eq!(switched.changes(&old), vec![("大写锁定".to_string(), "已开启".to_string())]);
        // 断网时用旧类型描述（"Wi-Fi · 网络已断开"），避免丢失信息。
        let mut offline = old.clone();
        offline.network = false;
        assert_eq!(
            old.changes(&offline),
            vec![("网络连接".to_string(), "Wi-Fi · 网络已连接".to_string())]
        );
    }
}
