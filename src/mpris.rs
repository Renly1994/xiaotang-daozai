//! Linux/deepin 的媒体播报与控制：MPRIS（`org.mpris.MediaPlayer2`）经 D-Bus 读写。
//!
//! 通道选型说明：
//! - 调用与 GVariant 解析放在共用的 [`crate::dbus`]（`gdbus` 命令行），这里只管 MPRIS 语义；
//! - 稳态下每轮只发一次 D-Bus 调用：记住上次的 bus 名，直接 `Properties.GetAll`；
//!
//! MPRIS 是 Linux 桌面的媒体事实标准：酷狗、网易云、QQ 音乐、Spotify、Firefox、
//! Chromium、VLC、mpv 都会把自己注册成 `org.mpris.MediaPlayer2.<名字>`。

use crate::dbus::{self, Bus};
use std::io::Read as _;
use std::sync::Mutex;
use std::time::Duration;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const OBJECT: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// 没有曲目时 MPRIS 约定的占位 path，拿它调 SetPosition 不会生效。
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// 一轮采样得到的播放状态，由 `smtc` 组装成 `NowPlaying`。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Track {
    pub bus: String,
    /// 归一化后的播放器身份，与 Windows 版 `NowPlaying::source` 同语义（歌词按它分发）。
    pub source: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    /// 秒。
    pub position: f64,
    /// 秒。
    pub duration: f64,
    pub artwork_url: Option<String>,
    /// 0–100 与是否静音。
    pub volume: Option<(u32, bool)>,
    pub trackid: Option<String>,
}

#[derive(Default)]
struct State {
    /// 上次成功读到的播放器，稳态下省掉一次 `ListNames`。
    last_bus: Option<String>,
    /// 供 `SetPosition` 使用的曲目 path。
    trackid: Option<String>,
    /// 静音前记下的音量，供取消静音恢复。
    volume_before_mute: Option<f64>,
}

static STATE: Mutex<State> = Mutex::new(State {
    last_bus: None,
    trackid: None,
    volume_before_mute: None,
});

fn lock() -> std::sync::MutexGuard<'static, State> {
    // 状态只是缓存，被毒化时也不该让播放播报整体失效。
    STATE.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// 采样当前最值得展示的播放器；没有播放器时返回 `None`。
pub fn query() -> Option<Track> {
    // 稳态路径：上次的播放器还在就直接读它，一次调用即可。
    let cached = lock().last_bus.clone();
    if let Some(bus) = cached {
        if let Some(track) = read_player(&bus) {
            return Some(track);
        }
    }
    let mut best: Option<Track> = None;
    for bus in list_players() {
        let Some(track) = read_player(&bus) else { continue };
        // 正在播放的优先，其次是暂停但有曲目的。
        if best.as_ref().is_none_or(|current| rank(&track) < rank(current)) {
            best = Some(track);
        }
    }
    best
}

fn rank(track: &Track) -> u8 {
    match (track.playing, track.title.is_empty()) {
        (true, false) => 0,
        (false, false) => 1,
        _ => 2,
    }
}

fn read_player(bus: &str) -> Option<Track> {
    let value = dbus::get_all(Bus::Session, bus, OBJECT, PLAYER)?;
    let dict = dbus::as_dict(&value)?;
    let title = dbus::text(dict, "xesam:title").unwrap_or_default();
    // 没有曲目名的会话没有展示价值（播放器空闲时常留一个空会话）。
    if title.trim().is_empty() {
        return None;
    }
    let artist = dbus::text(dict, "xesam:artist").unwrap_or_default();
    let album = dbus::text(dict, "xesam:album").unwrap_or_default();
    let playing = dbus::text(dict, "PlaybackStatus").as_deref() == Some("Playing");
    let duration = dbus::number(dict, "mpris:length").map_or(0.0, |us| us / 1_000_000.0);
    let position = dbus::number(dict, "Position").map_or(0.0, |us| us / 1_000_000.0);
    let volume = dbus::number(dict, "Volume").map(|v| {
        let percent = (v.clamp(0.0, 1.0) * 100.0).round() as u32;
        (percent, percent == 0)
    });
    let artwork_url = dbus::text(dict, "mpris:artUrl").filter(|url| !url.is_empty());
    let trackid = dbus::text(dict, "mpris:trackid").filter(|id| !id.is_empty() && id != NO_TRACK);

    {
        let mut state = lock();
        state.last_bus = Some(bus.to_string());
        state.trackid = trackid.clone();
    }

    Some(Track {
        bus: bus.to_string(),
        source: source_of(bus),
        title,
        artist,
        album,
        playing,
        position: if position.is_finite() { position.max(0.0) } else { 0.0 },
        duration: if duration.is_finite() { duration.max(0.0) } else { 0.0 },
        artwork_url,
        volume,
        trackid,
    })
}

/// 播放器名字归一化成歌词与贴图逻辑认识的 `source`。
///
/// 歌词引擎按 `source` 分发到酷狗/QQ/网易云各自的接口（见 `lyrics::fetch_for_source`），
/// 所以这里必须映射成与 Windows 版一致的字符串，而不是直接透传 D-Bus 名字。
pub fn source_of(bus: &str) -> String {
    let tail = bus.strip_prefix(PREFIX).unwrap_or(bus).to_ascii_lowercase();
    // 浏览器会注册成 firefox.instance1234，实例编号对身份无意义。
    let tail = tail.split(".instance").next().unwrap_or(tail.as_str());
    match tail {
        "kugou" | "kugou-music" | "kugou_music" => "kugou",
        "netease-cloud-music" | "yesplaymusic" | "netease_cloud_music" => "cloudmusic.exe",
        "qqmusic" | "qq-music" | "qq_music" => "qqmusic",
        "spotify" => "spotify",
        "firefox" | "firefox-esr" => "firefox",
        "chromium" | "chrome" | "google-chrome" => "chrome",
        "brave" | "brave-browser" => "brave",
        "mpv" => "mpv",
        "vlc" => "vlc",
        "audacious" => "audacious",
        "rhythmbox" => "rhythmbox",
        "deepin-music" => "deepin-music",
        other => other,
    }
    .to_string()
}

/// 找到与 `source` 对应的播放器 bus 名。
fn bus_for(source: &str) -> Option<String> {
    if source.is_empty() {
        return lock().last_bus.clone();
    }
    let cached = lock().last_bus.clone();
    if let Some(bus) = &cached {
        if source_of(bus).eq_ignore_ascii_case(source) {
            return Some(bus.clone());
        }
    }
    list_players()
        .into_iter()
        .find(|bus| source_of(bus).eq_ignore_ascii_case(source))
}

/// 播放 / 暂停 / 上一首 / 下一首。
pub fn control(cmd: crate::smtc::Transport, source: &str) -> bool {
    use crate::smtc::Transport;
    let method = match cmd {
        Transport::Toggle => "PlayPause",
        Transport::Next => "Next",
        Transport::Prev => "Previous",
        // 音量与跳转有各自的属性/参数，不走这里。
        _ => return false,
    };
    let Some(bus) = bus_for(source) else { return false };
    dbus::call(Bus::Session, &bus, OBJECT, &format!("{PLAYER}.{method}"), &[]).is_some()
}

/// 跳到第 `seconds` 秒。
pub fn seek(seconds: f64, source: &str) -> bool {
    if !seconds.is_finite() || seconds < 0.0 {
        return false;
    }
    let Some(bus) = bus_for(source) else { return false };
    let usec = (seconds * 1_000_000.0).round() as i64;
    let trackid = lock().trackid.clone().filter(|id| id != NO_TRACK);
    if let Some(trackid) = trackid {
        // gdbus 按方法签名解析参数，裸值即可；带类型前缀时要写成单个带引号的参数。
        let called = dbus::call(
            Bus::Session,
            &bus,
            OBJECT,
            &format!("{PLAYER}.SetPosition"),
            &[&trackid, &usec.to_string()],
        );
        if called.is_some() {
            return true;
        }
    }
    // 没有可用 trackid 的播放器退化为相对跳转，需要先读当前位置。
    let Some(current) = position_of(&bus) else { return false };
    let offset = ((seconds - current) * 1_000_000.0).round() as i64;
    dbus::call(
        Bus::Session,
        &bus,
        OBJECT,
        &format!("{PLAYER}.Seek"),
        &[&offset.to_string()],
    )
    .is_some()
}

pub fn set_volume(source: &str, percent: u32) -> bool {
    let Some(bus) = bus_for(source) else { return false };
    set_volume_raw(&bus, percent.min(100) as f64 / 100.0)
}

pub fn set_mute(source: &str, muted: bool) -> bool {
    let Some(bus) = bus_for(source) else { return false };
    if muted {
        let current = volume_of(&bus).unwrap_or(1.0);
        if current > 0.0 {
            lock().volume_before_mute = Some(current);
        }
        set_volume_raw(&bus, 0.0)
    } else {
        let restore = lock().volume_before_mute.unwrap_or(1.0);
        set_volume_raw(&bus, if restore > 0.0 { restore } else { 1.0 })
    }
}

fn set_volume_raw(bus: &str, level: f64) -> bool {
    let level = format!("<{}>", level.clamp(0.0, 1.0));
    dbus::set_property(Bus::Session, bus, OBJECT, PLAYER, "Volume", &level)
}

fn volume_of(bus: &str) -> Option<f64> {
    // Properties.Get 返回 `(<值>,)` 的元组，取出里面的数字。
    let value = dbus::get_property(Bus::Session, bus, OBJECT, PLAYER, "Volume")?;
    dbus::first_number(&value)
}

fn position_of(bus: &str) -> Option<f64> {
    let value = dbus::get_property(Bus::Session, bus, OBJECT, PLAYER, "Position")?;
    dbus::first_number(&value).map(|us| us / 1_000_000.0)
}

/// 读出封面的原始字节：`file://` 直接读盘，`http(s)://` 下载。
pub fn load_artwork(url: &str) -> Option<Vec<u8>> {
    let parsed = url::Url::parse(url).ok()?;
    match parsed.scheme() {
        "file" => std::fs::read(parsed.to_file_path().ok()?).ok(),
        "http" | "https" => {
            let agent = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(5))
                .build();
            let response = agent.get(url).call().ok()?;
            let mut bytes = Vec::new();
            response
                .into_reader()
                .take(8 * 1024 * 1024)
                .read_to_end(&mut bytes)
                .ok()?;
            (!bytes.is_empty()).then_some(bytes)
        }
        _ => None,
    }
}

fn list_players() -> Vec<String> {
    dbus::names_with_prefix(Bus::Session, PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus;

    /// 真实的 `gdbus call ... GetAll` 输出样式（网易云播放中）。
    const NETWORK_SAMPLE: &str = "({'PlaybackStatus': <'Playing'>, 'Metadata': <{'mpris:trackid': <objectpath '/org/mpris/MediaPlayer2/Track/12'>, 'mpris:length': <int64 215000000>, 'xesam:title': <'晴天'>, 'xesam:artist': <['周杰伦']>, 'xesam:album': <'叶惠美'>, 'mpris:artUrl': <'file:///tmp/cover.jpg'>}>, 'Position': <int64 42000000>, 'Volume': <0.85>, 'Rate': <1.0>},)";

    fn sample_dict() -> Vec<(String, dbus::Value)> {
        let value = dbus::parse(NETWORK_SAMPLE).expect("应能解析 GetAll 输出");
        dbus::as_dict(&value).expect("应拿到属性字典").to_vec()
    }

    #[test]
    fn reads_track_fields_out_of_the_metadata_sub_dictionary() {
        let dict = sample_dict();
        assert_eq!(dbus::text(&dict, "PlaybackStatus").as_deref(), Some("Playing"));
        assert_eq!(dbus::text(&dict, "xesam:title").as_deref(), Some("晴天"));
        assert_eq!(dbus::text(&dict, "xesam:artist").as_deref(), Some("周杰伦"));
        assert_eq!(dbus::text(&dict, "xesam:album").as_deref(), Some("叶惠美"));
        assert_eq!(dbus::number(&dict, "mpris:length"), Some(215_000_000.0));
        assert_eq!(dbus::number(&dict, "Position"), Some(42_000_000.0));
        assert_eq!(dbus::number(&dict, "Volume"), Some(0.85));
    }

    #[test]
    fn trackid_and_art_url_survive_objectpath_and_string_variants() {
        let dict = sample_dict();
        assert_eq!(
            dbus::text(&dict, "mpris:trackid").as_deref(),
            Some("/org/mpris/MediaPlayer2/Track/12"),
            "objectpath 类型应还原成字符串"
        );
        assert_eq!(
            dbus::text(&dict, "mpris:artUrl").as_deref(),
            Some("file:///tmp/cover.jpg")
        );
    }

    #[test]
    fn artist_array_takes_primary_artist() {
        let value = dbus::parse("({'Metadata': <{'xesam:artist': <['费玉清', '周杰伦']>}>,})").unwrap();
        let dict = dbus::as_dict(&value).unwrap();
        assert_eq!(dbus::text(dict, "xesam:artist").as_deref(), Some("费玉清"));
    }

    #[test]
    fn player_names_map_to_the_identities_lyrics_engine_expects() {
        // 歌词按 source 分发（kugou / qqmusic / cloudmusic.exe），映射错就找不到歌词。
        for (bus, expected) in [
            ("org.mpris.MediaPlayer2.kugou", "kugou"),
            ("org.mpris.MediaPlayer2.netease-cloud-music", "cloudmusic.exe"),
            ("org.mpris.MediaPlayer2.qqmusic", "qqmusic"),
            ("org.mpris.MediaPlayer2.spotify", "spotify"),
            ("org.mpris.MediaPlayer2.firefox.instance42", "firefox"),
            ("org.mpris.MediaPlayer2.chromium.instance7", "chrome"),
            ("org.mpris.MediaPlayer2.vlc", "vlc"),
        ] {
            assert_eq!(source_of(bus), expected, "{bus} 应映射为 {expected}");
        }
        assert_eq!(
            source_of("org.mpris.MediaPlayer2.SomePlayer"),
            "someplayer",
            "未知播放器降级为小写名字，仍能靠歌手判断是否音乐"
        );
    }

    #[test]
    fn no_track_placeholder_is_not_usable_for_seeking() {
        let value =
            dbus::parse("({'Metadata': <{'mpris:trackid': <objectpath '/org/mpris/MediaPlayer2/TrackList/NoTrack'>}>,})")
                .unwrap();
        let dict = dbus::as_dict(&value).unwrap();
        let trackid = dbus::text(dict, "mpris:trackid").unwrap();
        assert_eq!(trackid, NO_TRACK);
    }

    #[test]
    fn list_names_payload_yields_only_mpris_players() {
        let value = dbus::parse(
            "(['org.freedesktop.DBus', 'org.mpris.MediaPlayer2.kugou', 'org.mpris.MediaPlayer2.firefox.instance1234', ':1.42'],)",
        )
        .unwrap();
        let mut names = Vec::new();
        dbus::collect_strings(&value, &mut names);
        names.retain(|name| name.starts_with(PREFIX));
        assert_eq!(
            names,
            vec![
                "org.mpris.MediaPlayer2.kugou".to_string(),
                "org.mpris.MediaPlayer2.firefox.instance1234".to_string()
            ]
        );
    }
}
