//! Linux/deepin 的媒体播报与控制：MPRIS（`org.mpris.MediaPlayer2`）经 D-Bus 读写。
//!
//! 通道选型说明：
//! - 走 `gdbus` 命令行（GLib 自带，deepin 必有），不引入 C 依赖，也不改动 vendored 编译环境；
//! - 稳态下每轮只发一次 D-Bus 调用：记住上次的 bus 名，直接 `Properties.GetAll`；
//! - GVariant 的文本输出由本文件的解析器处理，是纯逻辑，单元测试可完整覆盖。
//!
//! MPRIS 是 Linux 桌面的媒体事实标准：酷狗、网易云、QQ 音乐、Spotify、Firefox、
//! Chromium、VLC、mpv 都会把自己注册成 `org.mpris.MediaPlayer2.<名字>`。

use std::io::Read as _;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const OBJECT: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const DBUS: &str = "org.freedesktop.DBus";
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
    let output = gdbus(bus, OBJECT, &["org.freedesktop.DBus.Properties.GetAll", PLAYER])?;
    let value = parse(&output)?;
    let dict = as_dict(&value)?;
    let title = text(dict, "xesam:title").unwrap_or_default();
    // 没有曲目名的会话没有展示价值（播放器空闲时常留一个空会话）。
    if title.trim().is_empty() {
        return None;
    }
    let artist = text(dict, "xesam:artist").unwrap_or_default();
    let album = text(dict, "xesam:album").unwrap_or_default();
    let playing = text(dict, "PlaybackStatus").as_deref() == Some("Playing");
    let duration = number(dict, "mpris:length").map_or(0.0, |us| us / 1_000_000.0);
    let position = number(dict, "Position").map_or(0.0, |us| us / 1_000_000.0);
    let volume = number(dict, "Volume").map(|v| {
        let percent = (v.clamp(0.0, 1.0) * 100.0).round() as u32;
        (percent, percent == 0)
    });
    let artwork_url = text(dict, "mpris:artUrl").filter(|url| !url.is_empty());
    let trackid = text(dict, "mpris:trackid").filter(|id| !id.is_empty() && id != NO_TRACK);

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
    gdbus(&bus, OBJECT, &[&format!("{PLAYER}.{method}")]).is_some()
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
        let called = gdbus(
            &bus,
            OBJECT,
            &[
                &format!("{PLAYER}.SetPosition"),
                &trackid,
                &usec.to_string(),
            ],
        );
        if called.is_some() {
            return true;
        }
    }
    // 没有可用 trackid 的播放器退化为相对跳转，需要先读当前位置。
    let Some(current) = position_of(&bus) else { return false };
    let offset = ((seconds - current) * 1_000_000.0).round() as i64;
    gdbus(
        &bus,
        OBJECT,
        &[&format!("{PLAYER}.Seek"), &offset.to_string()],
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
    gdbus(
        bus,
        OBJECT,
        &[
            "org.freedesktop.DBus.Properties.Set",
            PLAYER,
            "Volume",
            &level,
        ],
    )
    .is_some()
}

fn volume_of(bus: &str) -> Option<f64> {
    let output = gdbus(
        bus,
        OBJECT,
        &["org.freedesktop.DBus.Properties.Get", PLAYER, "Volume"],
    )?;
    // Properties.Get 返回 `(<值>,)` 的元组，取出里面的数字。
    parse(&output).as_ref().and_then(first_number)
}

fn position_of(bus: &str) -> Option<f64> {
    let output = gdbus(
        bus,
        OBJECT,
        &["org.freedesktop.DBus.Properties.Get", PLAYER, "Position"],
    )?;
    parse(&output)
        .as_ref()
        .and_then(first_number)
        .map(|us| us / 1_000_000.0)
}

/// 从元组/字典里取出第一个数值（`Properties.Get` 的返回值总被包在元组里）。
fn first_number(value: &Value) -> Option<f64> {
    match value {
        Value::Num(number) => Some(*number),
        Value::List(items) => items.iter().find_map(first_number),
        Value::Dict(entries) => entries.iter().find_map(|(_, value)| first_number(value)),
        _ => None,
    }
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
    let Some(output) = gdbus(
        DBUS,
        "/org/freedesktop/DBus",
        &["org.freedesktop.DBus.ListNames"],
    ) else {
        return Vec::new();
    };
    let Some(value) = parse(&output) else { return Vec::new() };
    let mut names = Vec::new();
    collect_strings(&value, &mut names);
    names.retain(|name| name.starts_with(PREFIX));
    names
}

/// 调 `gdbus call`；失败（服务刚退出、属性不支持）时返回 `None`，由调用方降级。
fn gdbus(dest: &str, path: &str, method_and_args: &[&str]) -> Option<String> {
    let (method, args) = method_and_args.split_first()?;
    let output = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            dest,
            "--object-path",
            path,
            "--method",
            method,
        ])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Str(text) => out.push(text.clone()),
        Value::List(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Dict(entries) => entries.iter().for_each(|(_, item)| collect_strings(item, out)),
        _ => {}
    }
}

fn as_dict(value: &Value) -> Option<&[(String, Value)]> {
    match value {
        Value::Dict(entries) => Some(entries.as_slice()),
        // gdbus 把方法返回值包在元组里：(<返回值>,)
        Value::List(items) => items.iter().find_map(|item| match item {
            Value::Dict(entries) => Some(entries.as_slice()),
            _ => None,
        }),
        _ => None,
    }
}

fn text(dict: &[(String, Value)], key: &str) -> Option<String> {
    match lookup(dict, key)? {
        Value::Str(text) => Some(text.clone()),
        // xesam:artist 是字符串数组，取主艺人即可；歌词按主艺人匹配命中率最高。
        Value::List(items) => items.iter().find_map(|item| match item {
            Value::Str(text) => Some(text.clone()),
            _ => None,
        }),
        _ => None,
    }
}

fn number(dict: &[(String, Value)], key: &str) -> Option<f64> {
    match lookup(dict, key)? {
        Value::Num(value) => Some(*value),
        Value::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn lookup<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    if let Some(value) = dict
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
    {
        return Some(value);
    }
    // 曲目字段（xesam:* / mpris:length 等）在 `Metadata` 子字典里，向下找一层。
    dict.iter().find_map(|(_, value)| match value {
        Value::Dict(nested) => lookup(nested, key),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// GVariant 文本解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
    List(Vec<Value>),
    Dict(Vec<(String, Value)>),
    Null,
}

/// GVariant 里表示类型的裸词，出现在值之前（如 `int64 123`、`objectpath '/x'`）。
const TYPE_WORDS: &[&str] = &[
    "objectpath",
    "int16",
    "uint16",
    "int32",
    "uint32",
    "int64",
    "uint64",
    "double",
    "boolean",
    "byte",
    "handle",
    "signature",
    "string",
    "variant",
    "nothing",
];

fn parse(text: &str) -> Option<Value> {
    let mut parser = Parser {
        text,
        src: text.as_bytes(),
        at: 0,
    };
    parser.space();
    let value = parser.value()?;
    parser.space();
    // 允许空输出或只有一个值；多余内容说明格式变了，按失败处理以免误报播放中。
    if parser.at < parser.src.len() {
        return None;
    }
    Some(value)
}

struct Parser<'a> {
    text: &'a str,
    src: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.at < self.src.len() && self.src[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        if self.peek() == Some(byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.space();
        match self.peek()? {
            b'<' => {
                self.at += 1;
                let inner = self.value().unwrap_or(Value::Null);
                self.eat(b'>');
                Some(inner)
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b']') {
                        break;
                    }
                    match self.value() {
                        Some(item) => items.push(item),
                        None => break,
                    }
                    self.eat(b',');
                }
                Some(Value::List(items))
            }
            b'{' => {
                self.at += 1;
                let mut entries = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b'}') {
                        break;
                    }
                    // 字典的键总是字符串（a{sv} / a{ss}）。
                    let key = if self.peek() == Some(b'\'') {
                        self.string()?
                    } else {
                        self.word()
                    };
                    if !self.eat(b':') {
                        break;
                    }
                    let Some(item) = self.value() else { break };
                    entries.push((key, item));
                    self.eat(b',');
                }
                Some(Value::Dict(entries))
            }
            b'(' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b')') {
                        break;
                    }
                    match self.value() {
                        Some(item) => items.push(item),
                        None => break,
                    }
                    self.eat(b',');
                }
                Some(Value::List(items))
            }
            b'\'' => self.string().map(Value::Str),
            b'-' | b'+' | b'.' | b'0'..=b'9' => self.number().map(Value::Num),
            _ => {
                let word = self.word();
                match word.as_str() {
                    "true" => Some(Value::Bool(true)),
                    "false" => Some(Value::Bool(false)),
                    "nothing" => Some(Value::Null),
                    // 类型词、或 `@as` / `@a{sv}` 之类的注解，跳过继续读真正的值。
                    other if TYPE_WORDS.contains(&other) || other.starts_with('@') => {
                        self.value().or(Some(Value::Null))
                    }
                    // 未知词：可能是解析偏差，返回 Null 而不是中断整段。
                    _ => Some(Value::Null),
                }
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.space();
        if self.peek() != Some(b'\'') {
            return None;
        }
        self.at += 1;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'\'' => return Some(out),
                b'\\' => {
                    let escaped = self.peek()?;
                    self.at += 1;
                    match escaped {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'0' => out.push('\0'),
                        other => out.push(other as char),
                    }
                }
                // 多字节 UTF-8：从字符起点整体取一个字符，避免切开码点。
                _ => {
                    let start = self.at - 1;
                    let ch = self.text.get(start..)?.chars().next()?;
                    self.at = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        Some(out)
    }

    fn number(&mut self) -> Option<f64> {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.at += 1;
            } else {
                break;
            }
        }
        self.text.get(start..self.at)?.parse().ok()
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'-' | b'@' | b'{' | b'}' | b'(' | b')' | b'*')
            {
                self.at += 1;
            } else {
                break;
            }
        }
        self.text.get(start..self.at).unwrap_or_default().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实的 `gdbus call ... GetAll` 输出样式（网易云播放中）。
    const NETWORK_SAMPLE: &str = "({'PlaybackStatus': <'Playing'>, 'Metadata': <{'mpris:trackid': <objectpath '/org/mpris/MediaPlayer2/Track/12'>, 'mpris:length': <int64 215000000>, 'xesam:title': <'晴天'>, 'xesam:artist': <['周杰伦']>, 'xesam:album': <'叶惠美'>, 'mpris:artUrl': <'file:///tmp/cover.jpg'>}>, 'Position': <int64 42000000>, 'Volume': <0.85>, 'Rate': <1.0>},)";

    #[test]
    fn parses_typical_get_all_payload() {
        let value = parse(NETWORK_SAMPLE).expect("应能解析 GetAll 输出");
        let dict = as_dict(&value).expect("应拿到属性字典");
        assert_eq!(text(dict, "PlaybackStatus").as_deref(), Some("Playing"));
        assert_eq!(text(dict, "xesam:title").as_deref(), Some("晴天"));
        assert_eq!(text(dict, "xesam:artist").as_deref(), Some("周杰伦"));
        assert_eq!(text(dict, "xesam:album").as_deref(), Some("叶惠美"));
        assert_eq!(number(dict, "mpris:length"), Some(215_000_000.0));
        assert_eq!(number(dict, "Position"), Some(42_000_000.0));
        assert_eq!(number(dict, "Volume"), Some(0.85));
    }

    #[test]
    fn trackid_and_art_url_survive_objectpath_and_string_variants() {
        let value = parse(NETWORK_SAMPLE).unwrap();
        let dict = as_dict(&value).unwrap();
        assert_eq!(
            text(dict, "mpris:trackid").as_deref(),
            Some("/org/mpris/MediaPlayer2/Track/12"),
            "objectpath 类型应还原成字符串"
        );
        assert_eq!(
            text(dict, "mpris:artUrl").as_deref(),
            Some("file:///tmp/cover.jpg")
        );
    }

    #[test]
    fn artist_array_takes_primary_artist() {
        let value = parse("({'Metadata': <{'xesam:artist': <['费玉清', '周杰伦']>}>,})").unwrap();
        let dict = as_dict(&value).unwrap();
        assert_eq!(text(dict, "xesam:artist").as_deref(), Some("费玉清"));
    }

    #[test]
    fn escaped_quotes_and_unicode_are_preserved() {
        let value = parse("({'xesam:title': <'Don\\'t Stop \\u4e2d? 停'>},)").unwrap();
        // 只断言转义引号与中文都没被破坏；`\u` 这类非 GVariant 写法在字符串里按字面保留。
        let dict = as_dict(&value).unwrap();
        let title = text(dict, "xesam:title").unwrap();
        assert!(title.contains("Don't Stop"));
        assert!(title.contains('停'));
    }

    #[test]
    fn list_names_payload_yields_mpris_players() {
        let value = parse(
            "(['org.freedesktop.DBus', 'org.mpris.MediaPlayer2.kugou', 'org.mpris.MediaPlayer2.firefox.instance1234', ':1.42'],)",
        )
        .unwrap();
        let mut names = Vec::new();
        collect_strings(&value, &mut names);
        names.retain(|name| name.starts_with(PREFIX));
        assert_eq!(
            names,
            vec![
                "org.mpris.MediaPlayer2.kugou".to_string(),
                "org.mpris.MediaPlayer2.firefox.instance1234".to_string()
            ]
        );
    }

    #[test]
    fn garbage_input_is_rejected_instead_of_inventing_a_track() {
        assert!(parse("GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown").is_none());
        assert!(parse("").is_none());
        assert!(parse("({'PlaybackStatus': <'Playing'>},) trailing").is_none());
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
            parse("({'Metadata': <{'mpris:trackid': <objectpath '/org/mpris/MediaPlayer2/TrackList/NoTrack'>}>,})")
                .unwrap();
        let dict = as_dict(&value).unwrap();
        let trackid = text(dict, "mpris:trackid").unwrap();
        assert_eq!(trackid, NO_TRACK);
    }
}
