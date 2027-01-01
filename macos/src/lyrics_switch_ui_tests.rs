//! 换歌与歌曲信息补全时的歌词状态：不串歌、不闪烁、不叠加网络线程。
use super::*;
use crate::smtc::NowPlaying;

fn song(source:&str,title:&str,artist:&str,duration:f64)->NowPlaying{
    // 播放器上报为音乐：歌手暂时为空时仍按歌曲处理（与真实客户端一致）。
    NowPlaying{source:source.into(),title:title.into(),artist:artist.into(),duration,playing:true,position:7.0,
        playback_type:crate::smtc::MediaKind::Music,..Default::default()}
}

fn lyrics_on(h:&mut H){h.app.opts.fetch_lyrics=true;h.app.settings.island_lyrics=true;h.app.show_lyrics=true;}

/// 用一个阻塞中的假线程占住网络名额：排队的查询不会真的联网。
fn busy(h:&mut H)->(std::sync::mpsc::Sender<()>,std::thread::ThreadId){
    let (release,wait)=std::sync::mpsc::channel::<()>();
    let worker=std::thread::spawn(move||{let _=wait.recv();});
    let id=worker.thread().id();h.app.ly_worker=Some(worker);(release,id)
}

fn finish(h:&mut H,release:std::sync::mpsc::Sender<()>){
    release.send(()).unwrap();h.app.ly_worker.take().unwrap().join().unwrap();
}

/// 模拟当前歌曲已查到同步歌词。
fn showing(h:&mut H,media:&NowPlaying,lrc:&str){
    h.media=media.clone();h.frame(vec![]);
    h.app.ly=crate::app::LyricsState{
        key:format!("{}|{}|{:.0}",media.title,media.artist,media.duration),
        song:Some(crate::app::LyricSong{source:media.source.clone(),title:media.title.clone(),artist:media.artist.clone(),duration:media.duration,song_id:media.song_id}),
        lyrics:Some(crate::lyrics::parse_lrc(lrc)),..Default::default()
    };
    h.frame(vec![]);
}

#[cfg(feature="sdk-js")]
#[test]
fn music_page_applies_only_the_selected_lyrics_palette() {
    use crate::sdk_spike::local::appearance_assets::Kind;
    use eframe::egui::Color32;
    use std::fs;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let mut h = H::new();
    let dir = crate::model::config_dir().join("test-lyrics-palette");
    let manifest = dir.join("plugin.json");
    let id = "test.music-palette";
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("cover.png"), include_bytes!("../spike/examples/celadon-skin/cover.png")).unwrap();
    fs::write(dir.join("lyrics.json"), r##"{"active":"#FFC069","inactive":"#9EA8B5"}"##).unwrap();
    fs::write(&manifest, serde_json::json!({
        "id": id, "name": "示例歌词配色", "author": "验收", "version": "1.0.0", "api": 1,
        "runtime": "assets", "owner": "appearance", "entry": "lyrics.json", "cover": "cover.png",
        "capabilities": ["appearance.lyrics"], "dataVersion": 1, "permissions": {}, "settings": [],
    }).to_string()).unwrap();
    h.app.plugins.install(&manifest).unwrap();
    h.app.plugins.enable(id, true).unwrap();
    h.app.show_page(crate::app::MUSIC_PAGE);
    showing(
        &mut h, &song("com.apple.Music", "试听", "验收", 180.0),
        "[00:05]当前歌词\n[00:09]下一句歌词",
    );
    h.hover(H::local(250.0, 65.0), 0.65);
    let color = |h: &H, line: &str| -> Color32 {
        h.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == line => {
                Some(text.override_text_color.unwrap_or(text.fallback_color))
            }
            _ => None,
        }).unwrap_or_else(|| panic!("未绘制歌词 {line}"))
    };
    assert_eq!(color(&h, "当前歌词"), crate::theme::WHITE);
    h.app.plugins.select_appearance(Kind::Lyrics, Some(id)).unwrap();
    h.frame(vec![]);
    assert_eq!(color(&h, "当前歌词"), Color32::from_rgb(255, 192, 105));
    assert_eq!(color(&h, "下一句歌词"), Color32::from_rgb(158, 168, 181).gamma_multiply(0.65));
    h.app.plugins.select_appearance(Kind::Lyrics, None).unwrap();
    h.frame(vec![]);
    assert_eq!(color(&h, "当前歌词"), crate::theme::WHITE);
}

#[test]
fn switching_songs_clears_old_lyrics_immediately_even_while_a_request_is_running(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();lyrics_on(&mut h);
    let (release,id)=busy(&mut h);
    showing(&mut h,&song("com.apple.Music","旧歌","歌手",200.0),"[00:01]旧歌词\n[00:05]第二句");
    assert_eq!(h.app.island_lyric().map(|(_,line)|line),Some("第二句"));
    let (late,rx)=std::sync::mpsc::channel();h.app.ly.rx=Some(rx);
    h.media=song("com.apple.Music","新歌","歌手",180.0);h.frame(vec![]);
    assert!(h.app.ly.lyrics.is_none(),"换歌后不能继续显示上一首的歌词");
    assert!(h.app.island_lyric().is_none());
    assert!(h.app.ly.loading,"新歌应立即显示查找状态，不等旧请求结束");
    assert!(h.app.ly.key.starts_with("新歌|"));
    assert!(late.send(Ok(crate::lyrics::parse_lrc("[00:01]迟到的旧歌词"))).is_err(),"上一首迟到的结果必须丢弃");
    assert!(h.app.ly.pending.is_some() && h.app.ly.rx.is_none(),"在线查询排队，等旧请求结束");
    assert_eq!(h.app.ly_worker.as_ref().unwrap().thread().id(),id,"旧请求未结束时不得另开取词线程");
    finish(&mut h,release);
}

#[test]
fn filled_in_duration_keeps_synced_lyrics_without_a_new_lookup(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();lyrics_on(&mut h);
    let (release,_)=busy(&mut h);
    let mut media=song("com.apple.Music","晴天","周杰伦",0.0);
    showing(&mut h,&media,"[00:01]故事的小黄花\n[00:05]从出生那年就飘着");
    media.duration=269.0;h.media=media.clone();h.frame(vec![]);
    assert_eq!(h.app.ly.key,"晴天|周杰伦|269");
    assert_eq!(h.app.ly.lyrics.as_ref().unwrap().lines[1].text,"从出生那年就飘着","补全时长不能清空歌词");
    assert!(!h.app.ly.loading && h.app.ly.pending.is_none(),"已有同步歌词时补全时长不再查询");
    assert_eq!(h.app.island_lyric().map(|(_,line)|line),Some("从出生那年就飘着"));
    // 歌手从空补全、写法变化同样视为同一首。
    let mut blank=song("com.apple.Music","晴天","",269.0);showing(&mut h,&blank,"[00:05]从出生那年就飘着");
    blank.artist="周杰伦".into();h.media=blank;h.frame(vec![]);
    assert!(h.app.ly.lyrics.is_some() && h.app.ly.pending.is_none());
    finish(&mut h,release);
}

#[test]
fn completed_artist_credits_requery_but_keep_showing_current_lyrics(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();lyrics_on(&mut h);
    let (release,_)=busy(&mut h);
    let mut media=song("com.apple.Music","有点甜","汪苏泷",230.0);
    showing(&mut h,&media,"[00:01]第一句\n[00:05]我的心");
    media.artist="汪苏泷、BY2".into();h.media=media;h.frame(vec![]);
    assert_eq!(h.app.ly.lyrics.as_ref().unwrap().lines[1].text,"我的心","查询期间继续显示已有歌词");
    assert!(!h.app.ly.loading,"已有歌词时不闪查找状态");
    assert!(h.app.ly.pending.is_some(),"署名补全后按完整署名重新查询");
    assert_eq!(h.app.island_lyric().map(|(_,line)|line),Some("我的心"));
    finish(&mut h,release);
}

#[test]
fn same_title_with_other_version_or_artist_is_a_different_song(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    for next in [song("com.apple.Music","Track","甲",300.0),song("com.apple.Music","Track","丙",240.0),song("com.apple.Music","Track (Live)","甲",240.0)] {
        let mut h=H::new();lyrics_on(&mut h);let (release,_)=busy(&mut h);
        showing(&mut h,&song("com.apple.Music","Track","甲",240.0),"[00:01]原版歌词");
        h.media=next.clone();h.frame(vec![]);
        assert!(h.app.ly.lyrics.is_none(),"{} - {}（{} 秒）不能沿用原版歌词",next.title,next.artist,next.duration);
        finish(&mut h,release);
    }
}

#[test]
fn artist_filled_in_later_requeries_lyrics_with_the_full_credit(){
    // 换歌后先收到歌名，随后补上歌手和歌曲 ID。
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();lyrics_on(&mut h);
    let (release,_)=busy(&mut h);
    let bare=song("com.apple.Music","微风细雨","",229.3);
    h.media=bare.clone();h.frame(vec![]);
    let first=h.app.ly.pending.is_some().then(||h.app.ly.song.as_ref().map(|song|(song.title.clone(),song.artist.clone()))).flatten();
    println!("只有歌名时排队的查询：{first:?}，key={}",h.app.ly.key);
    let mut full=bare.clone();full.artist="邓丽君".into();full.song_id=Some(27148558);
    h.media=full;h.frame(vec![]);
    let second=h.app.ly.pending.is_some().then(||h.app.ly.song.as_ref().map(|song|(song.title.clone(),song.artist.clone()))).flatten();
    println!("补上歌手后排队的查询：{second:?}，key={}",h.app.ly.key);
    assert_eq!(second,Some(("微风细雨".into(),"邓丽君".into())),"补上歌手后要按完整署名重新查询");
    finish(&mut h,release);
}

#[cfg(feature="sdk-js")]
#[test]
fn composable_lyrics_style_draws_timed_segments_and_independent_static_surface() {
    use crate::sdk_spike::local::appearance_assets::Kind;
    use eframe::egui::Color32;
    use std::fs;
    let _guard=ENV_LOCK.lock().unwrap_or_else(|error|error.into_inner());
    let mut h=H::new();
    lyrics_on(&mut h);
    let dir=crate::model::config_dir().join("test-composable-lyrics-style");
    let manifest=dir.join("plugin.json");
    let id="test.composable-music-style";
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("cover.png"),include_bytes!("../spike/examples/celadon-skin/cover.png")).unwrap();
    fs::write(dir.join("lyrics.json"),include_str!("../docs/plugins/examples/lyrics-style-composable.json")).unwrap();
    fs::write(&manifest,serde_json::json!({
        "id":id,"name":"Composable lyrics","author":"Test","version":"1.0.0","api":1,
        "runtime":"assets","owner":"appearance","entry":"lyrics.json","cover":"cover.png",
        "capabilities":["appearance.lyrics"],"dataVersion":1,"permissions":{},"settings":[],
    }).to_string()).unwrap();
    h.app.plugins.install(&manifest).unwrap();
    h.app.plugins.enable(id,true).unwrap();
    h.app.plugins.select_appearance(Kind::Lyrics,Some(id)).unwrap();
    let media=song("com.apple.Music","Test Title","Test Artist",180.0);
    showing(&mut h,&media,"[00:05]A你\n[00:09]Next");
    h.app.ly.lyrics.as_mut().unwrap().lines[0].spans=vec![
        crate::lyrics::TimedSpan{from:0,to:1,start_ms:5000,end_ms:6000},
        crate::lyrics::TimedSpan{from:1,to:4,start_ms:8000,end_ms:9000},
    ];
    let colors=|h:&H| h.shapes.iter().filter_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text()=="A你" => Some(text.galley.rows.iter()
            .flat_map(|row|row.visuals.mesh.vertices.iter()).map(|v|v.color).collect::<Vec<_>>()),
        _=>None,
    }).flatten().collect::<Vec<_>>();
    h.frame(vec![]);
    assert!(colors(&h).iter().any(|c|c.b()>0xE0 && c.r()<0x80),"completed measured segment");
    assert!(colors(&h).contains(&Color32::from_rgb(0xD1,0xD5,0xDB)),"unstarted measured segment");
    h.app.settings.island_lyric_style=false;
    h.frame(vec![]);
    assert!(!colors(&h).iter().any(|c|c.b()>0xE0 && c.r()<0x80));
    h.app.show_page(crate::app::MUSIC_PAGE);
    h.hover(H::local(250.0,65.0),0.65);
    let static_appearance=|h:&H| h.shapes.iter().any(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text()=="A你" =>
            text.override_text_color.is_some_and(|c| c==Color32::from_rgb(0x11,0x18,0x27)),
        _=>false,
    });
    assert!(static_appearance(&h),"expanded profile must apply with island styling off");
    h.app.settings.expanded_lyric_style=false;
    h.frame(vec![]);
    assert!(!static_appearance(&h));
}

#[test]
fn island_lyrics_follow_remote_players_pause_seek_and_switch() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = H::new();
    lyrics_on(&mut h);
    let (release, _) = busy(&mut h);
    for source in ["org.example.UnlistedPlayer", "cloudmusic", "QQMusic", "com.apple.Music", "Spotify", "KuGouMusic", "TIDAL", "foobar2000"] {
        let track = song(source,source,"测试歌手",130.);
        showing(&mut h,&track,"[00:02.00]第一句\n[00:12.00]第二句\n[00:20.00]第三句");
        let current = |h:&H| h.app.island_lyric().map(|x|x.0);
        assert_eq!(current(&h),Some(0),"{source}");
        h.media.position=13.;
        h.frame(vec![]);
        assert_eq!(current(&h),Some(1),"{source}");
        h.media.playing=false;
        h.frame(vec![]);
        assert_eq!(current(&h),None,"{source}");
        h.media.playing=true;
        h.media.position=25.;
        h.frame(vec![]);
        assert_eq!(current(&h),Some(2),"{source}");
        h.media.title="下一首歌".into();
        h.frame(vec![]);
        assert_eq!(current(&h),None,"{source}");
    }
    finish(&mut h,release);
}

#[test]
fn island_lyrics_show_current_artwork_and_replace_it_when_the_next_cover_arrives() {
    use std::sync::Arc;

    fn drawn(h: &H, texture: egui::TextureId) -> bool {
        h.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
            if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == texture)
                && h.region.contains_rect(r.rect) && shape.clip_rect.contains_rect(r.rect)))
    }

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for source in ["org.example.UnlistedPlayer", "cloudmusic", "QQMusic", "Spotify", "com.apple.Music"] {
        let mut h = H::new();
        lyrics_on(&mut h);
        let (release, _) = busy(&mut h);
        let mut track = song(source, "第一首", "示例歌手", 130.);
        track.artwork = Some(Arc::new(egui::ColorImage::new([48, 32], egui::Color32::BLUE)));
        showing(&mut h, &track, "[00:02]第一句\n[00:12]第二句");
        for _ in 0..60 { h.frame(vec![]); }
        let first = h.app.music_artwork.as_ref().unwrap().1.id();
        assert!(!h.app.open && h.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
            if t.galley.text() == "第一句" && h.region.contains_rect(t.visual_bounding_rect()))));
        assert!(drawn(&h, first), "{source} 岛上歌词应同时绘制封面");
        h.media.position = 13.;
        h.frame(vec![]);
        assert_eq!(h.app.island_lyric().map(|x| x.1), Some("第二句"));
        assert!(drawn(&h, first), "{source} 歌词换行应复用原封面");

        let next = song(source, "第二首", "示例歌手", 180.);
        h.media = next.clone();
        h.frame(vec![]);
        assert!(h.app.music_artwork.is_none() && !drawn(&h, first), "{source} 切歌应立即移除旧图");
        showing(&mut h, &next, "[00:02]新歌歌词");
        assert!(h.app.music_artwork.is_none());
        let cover = Arc::new(egui::ColorImage::new([32, 48], egui::Color32::RED));
        h.media.artwork = Some(cover.clone());
        h.frame(vec![]);
        let (image, texture) = h.app.music_artwork.as_ref().unwrap();
        let second = texture.id();
        assert!(Arc::ptr_eq(image, &cover) && drawn(&h, second), "{source} 晚到的封面应立即显示");
        assert_eq!(h.app.island_lyric().map(|x| x.1), Some("新歌歌词"));

        h.app.show_page(crate::app::MUSIC_PAGE);
        h.hover(H::local(250., 65.), 0.65);
        assert!(h.app.open && h.app.page == crate::app::MUSIC_PAGE);
        assert!(drawn(&h, second), "{source} 展开的音乐页应复用岛上的封面");
        finish(&mut h, release);
    }
}
