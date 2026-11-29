//! Cloudy（第三方网易云音乐客户端）的本地自动化接口。
//! Cloudy 运行期间在临时目录监听 `cloudy-automation.sock`，只有本账号能打开；
//! 一行一个 JSON 请求，一行一个 JSON 响应。
//! 系统媒体会话已经给出歌名、歌手、封面，这里补上它给不出的歌曲 ID（按 ID 取歌词才准）
//! 和更准的进度，并把暂停、切歌、跳转直接交给 Cloudy 自己执行。
use super::Transport;
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

/// 一行响应的上限：`state` 里带最多 100 首队列，正常十几 KB。
const MAX_LINE: usize = 1024 * 1024;
/// 连不上时歇这么久再试，别每轮采样都去碰一次没开着的 Cloudy。
const RETRY: Duration = Duration::from_secs(3);
/// 单次读写的等待上限：Cloudy 卡住时不能把采样线程一起拖住。
const TIMEOUT: Duration = Duration::from_millis(600);
/// 跳转后回读确认的等待与容差。
const SEEK_WAIT: Duration = Duration::from_millis(800);
const SEEK_TOLERANCE: f64 = 2.0;

/// 系统媒体会话里的来源名就是 Cloudy 自己的可执行文件名。
pub(super) fn is_source(source: &str) -> bool {
    source.eq_ignore_ascii_case("Cloudy.exe")
}

/// Cloudy 当前这首歌与它的播放状态。
pub(super) struct State {
    pub song_id: Option<u64>,
    pub title: String,
    pub duration: f64,
    pub position: f64,
    /// 进度是否可用（`ready`）：换歌、缓冲中时不能拿它去对歌词。
    pub ready: bool,
    pub playing: bool,
}

impl State {
    /// 同一个标题换写法（带版本后缀、系统会话补了歌手）时仍算同一首；
    /// 但「红日」不能吃掉「红日之夜」，所以后缀必须紧跟分隔符。
    pub(super) fn is_track(&self, title: &str) -> bool {
        let ours = self.title.trim();
        let theirs = title.trim();
        if ours.is_empty() || theirs.is_empty() {
            return false;
        }
        if ours == theirs {
            return true;
        }
        theirs.strip_prefix(ours).is_some_and(|rest| rest.starts_with([' ', '-', '—', '(', '（', '[', '【', '/']))
    }
}

fn socket_path() -> Option<PathBuf> {
    let dir = std::env::var_os("TEMP").or_else(|| std::env::var_os("TMP"))?;
    Some(PathBuf::from(dir).join("cloudy-automation.sock"))
}

/// Unix 套接字在 Windows 上只能用 WinSock 打开：Rust 标准库这一项还没稳定。
#[cfg(windows)]
mod pipe {
    use super::{PathBuf, TIMEOUT};
    use std::sync::Once;
    use windows::Win32::Networking::WinSock as winsock;

    pub(super) struct Pipe {
        handle: winsock::SOCKET,
    }

    fn startup() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            let mut data = winsock::WSADATA::default();
            let _ = winsock::WSAStartup(0x0202, &mut data);
        });
    }

    impl Pipe {
        pub(super) fn connect(path: &PathBuf) -> Option<Self> {
            let address = path.to_str()?.as_bytes();
            // sun_path 定长 108 字节且要以 0 结尾。
            if address.is_empty() || address.len() >= 108 {
                return None;
            }
            startup();
            unsafe {
                let handle = winsock::socket(winsock::AF_UNIX as i32, winsock::SOCK_STREAM, 0).ok()?;
                let wait = winsock::TIMEVAL { tv_sec: 0, tv_usec: TIMEOUT.as_micros().min(1_000_000) as i32 };
                let bytes = std::slice::from_raw_parts(
                    (&wait as *const winsock::TIMEVAL).cast::<u8>(),
                    std::mem::size_of::<winsock::TIMEVAL>(),
                );
                let _ = winsock::setsockopt(handle, winsock::SOL_SOCKET, winsock::SO_RCVTIMEO, Some(bytes));
                let _ = winsock::setsockopt(handle, winsock::SOL_SOCKET, winsock::SO_SNDTIMEO, Some(bytes));
                let mut target = winsock::SOCKADDR_UN::default();
                target.sun_family = winsock::ADDRESS_FAMILY(winsock::AF_UNIX);
                for (index, byte) in address.iter().enumerate() {
                    target.sun_path[index] = *byte as i8;
                }
                let started = winsock::connect(
                    handle,
                    (&target as *const winsock::SOCKADDR_UN).cast::<winsock::SOCKADDR>(),
                    std::mem::size_of::<winsock::SOCKADDR_UN>() as i32,
                );
                if started != 0 {
                    let _ = winsock::closesocket(handle);
                    return None;
                }
                Some(Self { handle })
            }
        }

        pub(super) fn write(&self, bytes: &[u8]) -> bool {
            unsafe { winsock::send(self.handle, bytes, winsock::SEND_RECV_FLAGS(0)) == bytes.len() as i32 }
        }

        /// 读到多少算多少；超时或对端关闭时返回 `None`。
        pub(super) fn read(&self, buffer: &mut [u8]) -> Option<usize> {
            let got = unsafe { winsock::recv(self.handle, buffer, winsock::SEND_RECV_FLAGS(0)) };
            (got > 0).then_some(got as usize)
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                let _ = winsock::closesocket(self.handle);
            }
        }
    }
}

struct Link {
    pipe: pipe::Pipe,
    broken: bool,
}

static LINK: Mutex<Option<Link>> = Mutex::new(None);
static NEXT_TRY: Mutex<Option<Instant>> = Mutex::new(None);

fn settle_backoff() {
    *NEXT_TRY.lock().unwrap_or_else(|error| error.into_inner()) = Some(Instant::now() + RETRY);
}

fn cooling() -> bool {
    NEXT_TRY.lock().unwrap_or_else(|error| error.into_inner()).is_some_and(|at| Instant::now() < at)
}

/// 发一行请求、读一行响应；连接断了就重连一次。
fn request(body: &str) -> Option<String> {
    if cooling() {
        return None;
    }
    let mut link = LINK.lock().unwrap_or_else(|error| error.into_inner());
    let mut response = None;
    for _ in 0..2 {
        if link.as_ref().is_none_or(|held| held.broken) {
            *link = None;
            match pipe::Pipe::connect(&socket_path()?) {
                Some(pipe) => *link = Some(Link { pipe, broken: false }),
                None => break,
            }
        }
        let Some(held) = link.as_mut() else { break };
        match exchange(&held.pipe, body) {
            Some(line) => {
                response = Some(line);
                break;
            }
            None => held.broken = true,
        }
    }
    if response.is_none() {
        *link = None;
        settle_backoff();
    }
    response
}

fn exchange(pipe: &pipe::Pipe, body: &str) -> Option<String> {
    if !pipe.write(body.as_bytes()) || !pipe.write(b"\n") {
        return None;
    }
    let mut line = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = pipe.read(&mut chunk)?;
        for &byte in &chunk[..read] {
            if byte == b'\n' {
                return String::from_utf8(line).ok();
            }
            if line.len() >= MAX_LINE {
                return None;
            }
            line.push(byte);
        }
    }
}

fn number(value: Option<&serde_json::Value>) -> Option<f64> {
    let value = value?;
    value.as_f64().or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn text(value: Option<&serde_json::Value>) -> String {
    value.and_then(|value| value.as_str()).map(str::trim).filter(|text| text.len() <= 4096).unwrap_or_default().to_owned()
}

fn flag(value: Option<&serde_json::Value>) -> bool {
    value.and_then(|value| value.as_bool()).unwrap_or(false)
}

fn state_from(line: &str) -> Option<State> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let state = value.get("state")?;
    let mut out = State {
        song_id: None,
        title: String::new(),
        duration: number(state.get("duration_ms")).unwrap_or(0.0) / 1000.0,
        position: number(state.get("position_ms")).unwrap_or(0.0) / 1000.0,
        ready: flag(state.get("ready")),
        playing: flag(state.get("playing")),
    };
    if let Some(track) = state.get("track").filter(|track| !track.is_null()) {
        out.song_id = number(track.get("id")).filter(|id| *id > 0.0).map(|id| id as u64);
        out.title = text(track.get("name"));
        let duration = number(track.get("duration_ms")).unwrap_or(0.0) / 1000.0;
        if duration > 0.0 {
            out.duration = duration;
        }
    }
    if !out.duration.is_finite() || !(0.0..86_400.0).contains(&out.duration) {
        out.duration = 0.0;
    }
    if !out.position.is_finite() || !(0.0..86_400.0).contains(&out.position) {
        out.position = 0.0;
    }
    Some(out)
}

/// Cloudy 当前这首歌；没开着、刚退出或响应不完整时返回 `None`。
pub(super) fn state() -> Option<State> {
    state_from(&request(r#"{"action":"state"}"#)?)
}

fn accepted(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|value| value.get("error").is_none())
}

/// 把播放控制交给 Cloudy 自己：系统会话的跳转只回报成功，Cloudy 自己知道跳到哪。
pub(super) fn control(command: &Transport) -> bool {
    let body = match command {
        Transport::Next => r#"{"action":"next"}"#.to_owned(),
        Transport::Prev => r#"{"action":"previous"}"#.to_owned(),
        Transport::Toggle => match state() {
            // 播放与否以 Cloudy 自己报的为准，免得暂停中的歌被再「继续」一次。
            Some(current) if current.ready => {
                if current.playing {
                    r#"{"action":"pause"}"#.to_owned()
                } else {
                    r#"{"action":"resume"}"#.to_owned()
                }
            }
            _ => return false,
        },
        Transport::Seek(seconds) => {
            if !seconds.is_finite() || *seconds < 0.0 {
                return false;
            }
            format!(r#"{{"action":"seek","position_ms":{}}}"#, (*seconds * 1000.0).round() as i64)
        }
        Transport::SetVolume(_) | Transport::SetMute(_) => return false,
    };
    request(&body).is_some_and(|line| accepted(&line))
}

/// 跳转并回读确认：Cloudy 换歌、未就绪时会拒绝，不能当成成功。
pub(super) fn seek(seconds: f64) -> bool {
    if !control(&Transport::Seek(seconds)) {
        return false;
    }
    let start = Instant::now();
    while start.elapsed() < SEEK_WAIT {
        std::thread::sleep(Duration::from_millis(100));
        if state().is_some_and(|current| (current.position - seconds).abs() <= SEEK_TOLERANCE) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = r#"{"state":{"playing":true,"loading":false,"ready":true,"position_ms":6325,"duration_ms":284983,"volume":0.8,"track":{"id":"115502","name":"红日","artist":"李克勤","duration_ms":284983,"local":false},"queue":[]}}"#;

    #[test]
    fn state_carries_the_song_id_the_system_session_never_reports() {
        let state = state_from(RUNNING).expect("完整响应应能解析");
        assert_eq!(state.song_id, Some(115_502));
        assert_eq!(state.title, "红日");
        assert!((state.duration - 284.983).abs() < 0.01);
        assert!((state.position - 6.325).abs() < 0.01);
        assert!(state.ready);
        assert!(state.playing);
    }

    #[test]
    fn a_response_without_a_track_still_parses() {
        let state = state_from(r#"{"state":{"playing":false,"ready":false,"position_ms":0,"duration_ms":0}}"#).unwrap();
        assert_eq!(state.song_id, None);
        assert!(state.title.is_empty(), "没有当前曲目时不能凭空造出歌名");
        assert!(!state.playing);
    }

    #[test]
    fn broken_or_error_responses_are_not_states() {
        assert!(state_from("").is_none());
        assert!(state_from("{}").is_none());
        assert!(state_from(r#"{"error":"unknown Cloudy page"}"#).is_none());
        assert!(!accepted(r#"{"error":"seek requires a ready track"}"#));
        assert!(accepted(RUNNING));
    }

    #[test]
    fn absurd_numbers_do_not_reach_the_renderer() {
        let state = state_from(r#"{"state":{"ready":true,"position_ms":1e12,"duration_ms":-5,"track":{"id":"0","name":"歌"}}}"#).unwrap();
        assert_eq!(state.song_id, None, "0 不是有效歌曲 ID");
        assert_eq!(state.duration, 0.0);
        assert_eq!(state.position, 0.0);
    }

    #[test]
    fn a_title_that_merely_resembles_counts_as_the_same_track_only_when_one_contains_the_other() {
        let state = state_from(RUNNING).unwrap();
        assert!(state.is_track("红日"));
        assert!(state.is_track("红日 (Live)"));
        assert!(!state.is_track("红日之夜"));
        assert!(!state.is_track(""), "空标题不能匹配任何歌");
    }

    #[test]
    fn only_cloudy_is_recognised_by_the_system_session_name() {
        assert!(is_source("Cloudy.exe"));
        assert!(is_source("cloudy.EXE"));
        assert!(!is_source("cloudmusic.exe"));
        assert!(!is_source("Cloudy.exe.bak"));
    }

    #[test]
    #[ignore="本机实测：需要 Cloudy 正在运行，验证真的能从它的本地接口拿到歌曲 ID"]
    fn the_running_cloudy_reports_the_song_id_the_system_session_cannot() {
        let current = state().expect("需要 Cloudy 正在运行");
        println!(
            "曲目 {}{} 时长 {:.1}s 进度 {:.1}s ready={} playing={}",
            current.title,
            current.song_id.map(|id| format!(" ID={id}")).unwrap_or_default(),
            current.duration,
            current.position,
            current.ready,
            current.playing
        );
        assert!(current.song_id.is_some(), "Cloudy 应给出网易云歌曲 ID");
        assert!(!current.title.is_empty(), "应给出当前曲目");
    }
}
