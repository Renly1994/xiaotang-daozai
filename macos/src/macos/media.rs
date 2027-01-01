//! 音乐与 Spotify 使用原生脚本。网易云等客户端从系统正在播放会话获取时间轴。
mod remote;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSString;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone)]
pub struct Raw {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub bundle: String,
    pub playing: bool,
    pub song_id: Option<u64>,
    pub position: f64,
    pub duration: f64,
    pub volume: Option<(u32, bool)>,
}

const MUSIC: &str = "com.apple.Music";
const SPOTIFY: &str = "Spotify";
const PLAYERS: [&str; 2] = [MUSIC, SPOTIFY];

fn bundle_id(source: &str) -> Option<&'static str> {
    match source {
        MUSIC => Some(MUSIC),
        SPOTIFY => Some("com.spotify.client"),
        _ => None,
    }
}

fn running(source: &str) -> bool {
    let Some(id) = bundle_id(source) else { return false };
    running_id(id)
}

fn running_id(id: &str) -> bool {
    autoreleasepool(|_| {
        let id = NSString::from_str(id);
        // SAFETY: NSRunningApplication 的只读查询可在后台线程调用。
        unsafe { !NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).is_empty() }
    })
}

pub fn now_playing() -> Option<Raw> {
    now_playing_with_browser(false)
}

pub fn now_playing_with_browser(browser_audio: bool) -> Option<Raw> {
    // 先尊重控制中心正在播放的会话。原生脚本补充音量等字段。
    let active = remote::active_with_browser(browser_audio);
    if active.as_ref().is_some_and(|track|track.playing) {
        return active.map(|track| {
            let source = match track.source.as_str() { MUSIC=>MUSIC, SPOTIFY=>SPOTIFY, _=>return track };
            query_player(source).filter(|raw|raw.playing && raw.title==track.title).unwrap_or(track)
        });
    }
    let native = select_player(|source| running(source).then(|| query_player(source)).flatten());
    remote::fallback(active,native)
}

fn select_player(mut query: impl FnMut(&'static str) -> Option<Raw>) -> Option<Raw> {
    let mut paused = None;
    for source in PLAYERS {
        if let Some(raw) = query(source) {
            if raw.playing { return Some(raw); }
            paused.get_or_insert(raw);
        }
    }
    paused
}

fn query_script(source: &str) -> Option<String> {
    let id = bundle_id(source)?;
    let mute = if source == MUSIC { "if mute then set m to 1" } else { "" };
    // 标题中经常有竖线。用单元分隔符，缺失的可选字段单独处理。
    Some(format!(r#"set sep to ASCII character 31
with timeout of 3 seconds
    tell application id "{id}"
        if not running then return ""
        if player state is stopped then return ""
        set t to current track
        set p to name of t
        set a to ""
        set al to ""
        set pos to 0
        set d to 0
        set v to ""
        set m to 0
        set s to 0
        if player state is playing then set s to 1
        try
            if (artist of t) is not missing value then set a to artist of t
        end try
        try
            if (album of t) is not missing value then set al to album of t
        end try
        try
            set pos to player position
            set d to duration of t
        end try
        try
            set v to sound volume
            {mute}
        end try
        return p & sep & a & sep & al & sep & s & sep & pos & sep & d & sep & v & sep & m
    end tell
end timeout"#))
}

fn query_player(source: &'static str) -> Option<Raw> {
    parse_player(source, &run_script(&query_script(source)?)?)
}

fn parse_player(source: &'static str, text: &str) -> Option<Raw> {
    let mut fields = text.split('\u{1f}').map(str::trim);
    let title = fields.next()?;
    if title.is_empty() { return None; }
    let artist = fields.next()?;
    let album = fields.next()?;
    let playing = match fields.next()? { "1" => true, "0" => false, _ => return None };
    let seconds = |field: &str| field.replace(',', ".").parse::<f64>().ok()
        .filter(|n| n.is_finite() && *n >= 0.).unwrap_or_default();
    let position = seconds(fields.next()?);
    let duration = seconds(fields.next()?) / if source == SPOTIFY { 1000. } else { 1. };
    let level = fields.next()?.parse::<u32>().ok().filter(|n| *n <= 100);
    let muted = fields.next()? == "1";
    if fields.next().is_some() { return None; }
    let volume = level.map(|v| {
        if source == SPOTIFY {
            let previous = SPOTIFY_MUTED_LEVEL.load(Ordering::Relaxed);
            if v == 0 && previous > 0 { return (previous, true); }
            if v > 0 { SPOTIFY_MUTED_LEVEL.store(0, Ordering::Relaxed); }
        }
        (v, muted)
    });
    Some(Raw { title: title.into(), artist: artist.into(), album: album.into(),
        source:source.to_owned(), bundle:bundle_id(source)?.into(), playing, position, duration, volume, song_id:None })
}

/// 封面使用同一条播放会话的元数据核对，避免快速切歌时显示旧图。
pub fn artwork_bytes(track: &Raw) -> Option<Vec<u8>> {
    if track.source == MUSIC {
        if let Some(bytes)=music_artwork(track) { return Some(bytes); }
    }
    remote::artwork(track)
}

fn music_artwork(track:&Raw) -> Option<Vec<u8>> {
    if !running(MUSIC) { return None; }
    let path = std::env::temp_dir().join(format!("daozai-artwork-{}.img", std::process::id()));
    let script = r#"on run argv
    set outPath to POSIX file (item 1 of argv)
    with timeout of 3 seconds
        tell application id "com.apple.Music"
            if not running then return ""
            set t to current track
            if (name of t as text) is not (item 2 of argv) then return ""
            if (item 3 of argv) is not "" and (artist of t as text) is not (item 3 of argv) then return ""
            if (item 4 of argv) is not "" and (album of t as text) is not (item 4 of argv) then return ""
            if (count of artworks of t) is 0 then return ""
            set d to raw data of artwork 1 of t
        end tell
        set f to open for access outPath with write permission
        try
            set eof f to 0
            write d to f
        on error
            close access f
            return ""
        end try
        close access f
        return "ok"
    end timeout
end run"#;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
    let bytes = (|| {
        let output = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(script).arg(&path).args([&track.title,&track.artist,&track.album]).output().ok()?;
        if !output.status.success() || output.stdout != b"ok\n" { return None; }
        if !(1..=8 * 1024 * 1024).contains(&file.metadata().ok()?.len()) { return None; }
        std::fs::read(&path).ok()
    })();
    let _ = std::fs::remove_file(&path);
    bytes
}

pub fn toggle(source: &str) -> bool { player_script(source, "playpause").is_some() || remote::command(source,"send","2") }
pub fn next(source: &str) -> bool { player_script(source, "next track").is_some() || remote::command(source,"send","4") }
pub fn previous(source: &str) -> bool { player_script(source, "previous track").is_some() || remote::command(source,"send","5") }

pub fn seek(source: &str, seconds: f64) -> bool {
    seconds.is_finite() && seconds >= 0.0 &&
        (player_script(source, &format!("set player position to {seconds}")).is_some()
        || remote::command(source,"seek",&format!("{:.0}",seconds*1_000_000.)))
}

// Spotify 没有独立的静音属性。只恢复用户在岛仔内主动静音前的音量。
static SPOTIFY_MUTED_LEVEL: AtomicU32 = AtomicU32::new(0);

pub fn set_volume(source: &str, volume: u32) -> bool {
    let unmute = if source == MUSIC { "\nset mute to false" } else { "" };
    let ok = player_script(source, &format!("set sound volume to {}{unmute}", volume.min(100))).is_some();
    if ok && source == SPOTIFY { SPOTIFY_MUTED_LEVEL.store(0, Ordering::Relaxed); }
    ok
}

pub fn set_mute(source: &str, muted: bool) -> bool {
    if source == MUSIC { return player_script(source, &format!("set mute to {muted}")).is_some(); }
    if source != SPOTIFY { return false; }
    if muted {
        let Some(level) = player_script(source, "set oldLevel to sound volume\nset sound volume to 0\nreturn oldLevel")
            .and_then(|s| s.trim().parse::<u32>().ok()) else { return false };
        if level > 0 { SPOTIFY_MUTED_LEVEL.store(level.min(100), Ordering::Relaxed); }
        true
    } else {
        let previous = SPOTIFY_MUTED_LEVEL.load(Ordering::Relaxed);
        previous > 0 && set_volume(source, previous)
    }
}

fn player_script(source: &str, command: &str) -> Option<String> {
    let id = bundle_id(source)?;
    if !running(source) { return None; }
    run_script(&format!("with timeout of 3 seconds\ntell application id \"{id}\"\nif not running then error number -600\n{command}\nend tell\nend timeout"))
}

fn run_script(script: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(script).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(source: &'static str, playing: bool) -> Raw {
        let duration = if source == SPOTIFY { "186500" } else { "186.5" };
        let data = ["A | B", "", "Live | 2026", if playing { "1" } else { "0" }, "8,5", duration, "60", "0\n"].join("\u{1f}");
        parse_player(source, &data).unwrap()
    }

    #[test]
    fn track_duration_and_position_are_seconds_for_both_players() {
        for source in PLAYERS {
            let track = sample(source, true);
            assert_eq!((track.title.as_str(), track.artist.as_str(), track.album.as_str()), ("A | B", "", "Live | 2026"));
            assert_eq!((track.playing, track.position, track.duration, track.volume), (true, 8.5, 186.5, Some((60,false))));
            assert!(parse_player(source, "partial").is_none());
        }
        assert_eq!(bundle_id(""), None);
        assert_eq!(bundle_id("unknown"), None);
    }

    #[test]
    fn paused_music_never_hides_playing_spotify() {
        for (apple, spotify, selected) in [(false,true,SPOTIFY),(true,false,MUSIC),(false,false,MUSIC),(true,true,MUSIC)] {
            let raw = select_player(|s|Some(sample(s, if s == MUSIC { apple } else { spotify }))).unwrap();
            assert_eq!(raw.source, selected);
        }
        assert!(select_player(|_| None).is_none());
    }
}
