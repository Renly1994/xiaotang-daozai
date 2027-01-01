//! 优先使用系统「正在播放」会话。已知客户端的短名称仅用于兼容歌词源和按应用回读。
use super::{Raw, MUSIC, SPOTIFY};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

const ALIASES: &[(&str, &str)] = &[
    ("com.netease.163music", "cloudmusic"),
    ("com.tencent.QQMusicMac", "QQMusic"),
    ("com.kugou.KuGouMusic", "KuGouMusic"),
    ("com.kugou.mac", "KuGouMusic"),
    ("com.tidal.desktop", "TIDAL"),
    ("com.foobar2000.mac", "foobar2000"),
    ("com.apple.Music", MUSIC),
    ("com.spotify.client", SPOTIFY),
];

const METADATA_LIMIT: usize = 256 * 1024;
const ARTWORK_LIMIT: usize = 8 * 1024 * 1024;
const BASE64_LIMIT: usize = ARTWORK_LIMIT.div_ceil(3) * 4;

fn adapter(contents: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let script = contents.join("Resources/mediaremote-adapter.pl");
    let framework = contents.join("Frameworks/MediaRemoteAdapter.framework");
    if !script.is_file() || !framework.join("MediaRemoteAdapter").is_file() {
        return None;
    }
    let limit = if args.first() == Some(&"get") && !args.contains(&"--no-artwork") {
        METADATA_LIMIT + BASE64_LIMIT
    } else {
        METADATA_LIMIT
    };
    let mut child = Command::new("/usr/bin/perl")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg(script)
        .arg(framework)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > limit {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(bytes)
}

fn invoke(args: &[&str]) -> Option<Vec<u8>> {
    let path = std::env::current_exe().ok()?;
    let contents = path.parent()?.parent()?;
    if !path.ends_with("Contents/MacOS/daozai") {
        return None;
    }
    adapter(contents, args)
}

fn parse(value: &serde_json::Value) -> Option<Raw> {
    parse_with_browser(value, false)
}

fn parse_with_browser(value: &serde_json::Value, browser_audio: bool) -> Option<Raw> {
    let text = |field: &str| value[field].as_str().unwrap_or_default().trim();
    let parent = text("parentApplicationBundleIdentifier");
    let client = text("bundleIdentifier");
    let bundle = if parent.is_empty() { client } else { parent };
    if bundle.is_empty()
        || bundle.len() > 512
        || bundle
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '/')
    {
        return None;
    }
    let alias = ALIASES
        .iter()
        .find(|(id, _)| *id == bundle || *id == client);
    let source = alias.map(|p| p.1).unwrap_or(bundle);
    let kind = text("mediaType").to_ascii_lowercase();
    if value["isAdvertisement"] == true
        || ["video", "podcast", "audiobook", "movie"]
            .iter()
            .any(|k| kind.contains(k))
    {
        return None;
    }
    // 网页可将视频作者放入 artist。没有歌曲标识或专辑时不将网页标题送往查词服务。
    let browser = crate::smtc::browser_source(bundle);
    if browser && text("album").is_empty() && !browser_audio {
        return None;
    }
    let mut title = text("title");
    let mut artist = text("artist");
    if artist.is_empty() && !browser {
        if let Some((song, singer)) = title.rsplit_once(" - ") {
            title = song.trim();
            artist = singer.trim();
        }
    }
    let audio = kind.contains("music") || kind.contains("audio") || value["isMusicApp"] == true;
    if !audio && artist.is_empty() && text("album").is_empty() && alias.is_none() {
        return None;
    }
    if title.is_empty() || title.len() > 2048 || artist.len() > 2048 || text("album").len() > 2048 {
        return None;
    }
    let seconds = |name: &str| {
        value[name]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0 && *v < 86400.)
    };
    let duration = seconds("duration").unwrap_or_default();
    let playing = value["playing"].as_bool()?;
    let reported = seconds("elapsedTime");
    let estimated = seconds("elapsedTimeNow");
    let mut position = if playing {
        estimated.or(reported)
    } else {
        reported.or(estimated)
    }
    .unwrap_or_default();
    if duration > 0. {
        position = position.min(duration);
    }
    // 系统的 uniqueIdentifier 和普通 UUID 并非网易云曲目编号。
    let song_id = (source == "cloudmusic")
        .then(|| {
            let id = text("contentItemIdentifier");
            let id = id
                .strip_prefix("orpheus://song/")
                .or_else(|| id.strip_prefix("https://music.163.com/song?id="))?;
            id.parse::<u64>().ok().filter(|n| *n > 0)
        })
        .flatten();
    Some(Raw {
        title: title.into(),
        artist: artist.into(),
        album: text("album").into(),
        source: source.to_owned(),
        bundle: bundle.to_owned(),
        playing,
        position,
        duration,
        volume: None,
        song_id,
    })
}

pub(super) fn active_with_browser(browser_audio: bool) -> Option<Raw> {
    parse_with_browser(&serde_json::from_slice(&invoke(&["get", "--now", "--no-artwork"])?).ok()?, browser_audio)
}

fn by_id(id: &str) -> Option<Raw> {
    let bytes = invoke(&["get", "--now", "--no-artwork", &format!("--bundle-id={id}")])?;
    let list: Vec<serde_json::Value> = serde_json::from_slice(&bytes).ok()?;
    list.iter().filter_map(parse).max_by_key(|r| r.playing)
}

pub(super) fn fallback(active: Option<Raw>, native: Option<Raw>) -> Option<Raw> {
    if native.as_ref().is_some_and(|n| n.playing) {
        return native;
    }
    let mut fallback = active.or(native);
    // 某些播放器会话仍然存在，但系统选中的会话已暂停。
    for &(id, source) in ALIASES {
        if fallback.as_ref().is_some_and(|n| n.source == source) || !super::running_id(id) {
            continue;
        }
        if let Some(track) = by_id(id) {
            if track.playing {
                return Some(track);
            }
            fallback.get_or_insert(track);
        }
    }
    fallback
}

fn image_for(track: &Raw, value: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let other = parse(value)?;
    if other.bundle != track.bundle
        || other.source != track.source
        || !((other.title == track.title && other.artist == track.artist)
            || crate::lyrics::same_song(&track.title, &track.artist, &other.title, &other.artist))
        || (!track.album.is_empty() && !other.album.is_empty() && track.album != other.album)
        || matches!((track.song_id,other.song_id),(Some(a),Some(b)) if a!=b)
        || (track.duration > 0.
            && other.duration > 0.
            && (track.duration - other.duration).abs() > 3.)
    {
        return None;
    }
    let encoded = value["artworkData"].as_str()?;
    if encoded.is_empty() || encoded.len() > BASE64_LIMIT {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() <= ARTWORK_LIMIT && image::guess_format(&bytes).is_ok()).then_some(bytes)
}

// 通常系统当前会话就有封面。后台会话或全局封面缺失时，按实际 bundle ID 回读。
fn read_artwork(track: &Raw, mut read: impl FnMut(&[&str]) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if let Some(value) = read(&["get"]).and_then(|b| serde_json::from_slice(&b).ok()) {
        if let Some(data) = image_for(track, &value) {
            return Some(data);
        }
    }
    let bytes = read(&["get", &format!("--bundle-id={}", track.bundle)])?;
    let list: Vec<serde_json::Value> = serde_json::from_slice(&bytes).ok()?;
    list.iter().find_map(|v| image_for(track, v))
}

pub(super) fn artwork(track: &Raw) -> Option<Vec<u8>> {
    read_artwork(track, invoke)
}

pub(super) fn command(source: &str, action: &str, value: &str) -> bool {
    // 只向当前目标发送指令，防止切到其他播放器后操作到无关媒体。
    !source.is_empty()
        && active_with_browser(true).is_some_and(|track| track.source == source)
        && invoke(&[action, value]).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn music_metadata_keeps_seconds_and_ignores_unrelated_sessions() {
        let mut v = json!({"bundleIdentifier":"com.netease.163music","title":"Test","artist":"Artist",
            "playing":true,"duration":235.9,"elapsedTime":21.5,"elapsedTimeNow":46.3,
            "contentItemIdentifier":"c18729d7-ad56-4c12-8384-c0f6c0c61144"});
        for (id, source) in ALIASES {
            v["bundleIdentifier"] = json!(id);
            let raw = parse(&v).unwrap();
            assert_eq!(
                (raw.source.as_str(), raw.position, raw.duration, raw.song_id),
                (*source, 46.3, 235.9, None)
            );
        }
        v["bundleIdentifier"] = json!("com.apple.Safari");
        assert!(parse(&v).is_none());
        v["parentApplicationBundleIdentifier"] = json!("com.netease.163music");
        v["playing"] = false.into();
        v["contentItemIdentifier"] = json!("orpheus://song/4321");
        let raw = parse(&v).unwrap();
        assert_eq!(
            (raw.source.as_str(), raw.position, raw.song_id),
            ("cloudmusic", 21.5, Some(4321))
        );
        v["isAdvertisement"] = true.into();
        assert!(parse(&v).is_none());
    }

    fn metadata_with_art() -> (serde_json::Value, Vec<u8>) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            12,
            12,
            image::Rgba([110, 68, 230, 255]),
        ))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
        let bytes = bytes.into_inner();
        (
            json!({"bundleIdentifier":"org.example.UnlistedPlayer","title":"Night","artist":"Band","album":"Live",
            "duration":123.4,"playing":true,"artworkData":STANDARD.encode(&bytes)}),
            bytes,
        )
    }

    #[test]
    fn any_music_player_can_supply_a_cover_without_registration() {
        let (mut item, image) = metadata_with_art();
        for id in [
            "org.example.UnlistedPlayer",
            "io.other.custom-player",
            "com.netease.163music",
            "com.tencent.QQMusicMac",
            "com.spotify.client",
            "com.apple.Music",
            "com.apple.Safari",
        ] {
            item["bundleIdentifier"] = id.into();
            let track = parse(&item).unwrap();
            assert_eq!(track.bundle, id);
            let fetched = read_artwork(&track, |args| {
                assert_eq!(args, ["get"]);
                serde_json::to_vec(&item).ok()
            });
            assert_eq!(fetched.as_deref(), Some(image.as_slice()));
        }
        item["mediaType"] = "Video".into();
        assert!(parse(&item).is_none());
        item["mediaType"] = "Podcast".into();
        assert!(parse(&item).is_none());
    }

    #[test]
    fn different_songs_and_different_players_do_not_share_covers() {
        let (item, image) = metadata_with_art();
        let track = parse(&item).unwrap();
        for (key, value) in [
            ("bundleIdentifier", json!("org.other.App")),
            ("title", json!("Day")),
            ("artist", json!("Other Band")),
            ("album", json!("Studio")),
            ("duration", json!(400)),
            ("artworkData", json!("broken")),
            ("artworkData", serde_json::Value::Null),
        ] {
            let mut other = item.clone();
            other[key] = value;
            assert!(image_for(&track, &other).is_none(), "{key}");
            let mut calls = 0;
            let data = read_artwork(&track, |args| {
                calls += 1;
                if calls == 1 {
                    return serde_json::to_vec(&other).ok();
                }
                assert_eq!(args, ["get", "--bundle-id=org.example.UnlistedPlayer"]);
                serde_json::to_vec(&json!([other, item])).ok()
            });
            assert_eq!(data.as_deref(), Some(image.as_slice()));
        }
    }

    #[test]
    fn large_covers_do_not_use_the_metadata_limit() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let (mut item, mut bytes) = metadata_with_art();
        let track = parse(&item).unwrap();
        bytes.resize(METADATA_LIMIT + 100, 0);
        item["artworkData"] = STANDARD.encode(&bytes).into();
        assert_eq!(image_for(&track, &item).unwrap().len(), bytes.len());
        item["artworkData"] = "a".repeat(BASE64_LIMIT + 4).into();
        assert!(image_for(&track, &item).is_none());
    }

    #[test]
    fn qq_music_reports_combined_titles_and_late_artist() {
        let v = json!({"bundleIdentifier":"com.tencent.QQMusicMac","title":"Test - Artist","playing":true,"elapsedTime":-1});
        let raw = parse(&v).unwrap();
        assert_eq!(
            ("QQMusic", "Test", "Artist", 0.),
            (
                raw.source.as_str(),
                raw.title.as_str(),
                raw.artist.as_str(),
                raw.position
            )
        );
    }

    #[test]
    #[ignore = "使用本机已运行的网易云播放器检查打包的读取组件，不输出曲目内容"]
    fn live_netease_metadata() {
        let dir = std::env::var_os("DAOZAI_TEST_CONTENTS").unwrap();
        let read = || {
            let bytes = adapter(
                Path::new(&dir),
                &[
                    "get",
                    "--now",
                    "--no-artwork",
                    "--bundle-id=com.netease.163music",
                ],
            )
            .unwrap();
            let list: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
            list.iter()
                .filter_map(parse)
                .max_by_key(|r| r.playing)
                .unwrap()
        };
        let a = read();
        assert_eq!(a.source, "cloudmusic");
        assert!(!a.artist.is_empty() && a.duration > 0.);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let b = read();
        if a.playing && b.playing && a.title == b.title {
            assert!(b.position > a.position);
            println!("NetEase playback clock advanced");
        } else {
            println!("NetEase metadata available, no continuous playback");
        }
    }
}
