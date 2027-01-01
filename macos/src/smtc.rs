//! 系统媒体状态与播放进度。macOS 由 macos::media 提供播放信息。

use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    Music,
    Video,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub song_id: Option<u64>,
    pub playing: bool,
    pub position: f64,
    /// 播放位置的采样时刻，避免封面读取和线程交接消耗歌词提前量。
    pub sampled_at: Option<std::time::Instant>,
    pub duration: f64,
    pub artwork: Option<Arc<eframe::egui::ColorImage>>,
    pub playback_type: MediaKind,
    /// 当前播放器的音量与静音状态。
    pub volume: Option<(u32,bool)>,
}

pub(crate) fn browser_source(source:&str)->bool {
    let name=source.to_ascii_lowercase();
    ["chrome","chromium","msedge","edgemac","firefox","brave","opera","safari","webkit","vivaldi","thebrowser.browser"].iter().any(|key|name.contains(key))
}

impl NowPlaying {
    pub fn kind(&self)->MediaKind {
        if self.title.trim().is_empty(){return MediaKind::Unknown;}
        if self.playback_type==MediaKind::Video {return MediaKind::Video;}
        // 部分浏览器把所有媒体都上报为音乐，补充识别明确的视频页面标题。
        let title=self.title.trim().to_lowercase();
        if [" - 抖音"," - youtube","_哔哩哔哩_bilibili"," - 哔哩哔哩"].iter().any(|suffix|title.ends_with(suffix)) {
            return MediaKind::Video;
        }
        if browser_source(&self.source) {
            let album=self.album.trim().to_lowercase();
            if ["youtube","bilibili","抖音","哔哩哔哩"].contains(&album.as_str()){return MediaKind::Video;}
            // 视频作者也可能被放进 Artist；浏览器缺少专辑信息时不自动认作歌曲。
            if album.is_empty(){return MediaKind::Unknown;}
        }
        if (self.playback_type==MediaKind::Music && !self.source.trim().is_empty()) || !self.artist.trim().is_empty(){MediaKind::Music}else{MediaKind::Unknown}
    }

    pub fn is_music(&self)->bool {self.kind()==MediaKind::Music}

    /// 浏览器只提供标题时可单独显示播放控件，不把标题当成歌曲搜索。
    pub(crate) fn browser_audio(&self)->bool {
        if self.playback_type!=MediaKind::Music || self.title.trim().is_empty() || self.kind()==MediaKind::Video {
            return false;
        }
        let source=self.source.to_ascii_lowercase();
        !source.contains("webview") && browser_source(&source)
    }
}

type ArtworkRequest=(String,Box<dyn FnOnce()->Option<Vec<u8>>+Send>);
struct ArtworkWorker {
    requests:std::sync::mpsc::Sender<ArtworkRequest>,
    results:std::sync::mpsc::Receiver<(String,Option<Vec<u8>>)>,
}
impl ArtworkWorker {
    fn start()->Option<Self>{
        let (requests,rx)=std::sync::mpsc::channel::<ArtworkRequest>();
        let (tx,results)=std::sync::mpsc::channel();
        crate::resources::ARTWORK.spawn(move||{
            while let Ok((key,load))=rx.recv(){if tx.send((key,load())).is_err(){break;}}
        })?;
        Some(Self{requests,results})
    }
}

#[derive(Default)]
struct ArtworkCache {
    browser_audio: bool,
    key: String,
    bytes: Vec<u8>,
    image: Option<Arc<eframe::egui::ColorImage>>,
    worker: Option<ArtworkWorker>,
    pending: bool,
    next_poll: Option<std::time::Instant>,
    /// 连续读到同一张封面的次数；稳定后放慢复查，减少读取整张图片的开销。
    unchanged: u8,
    misses: u8,
}

impl ArtworkCache {
    fn clear(&mut self){
        let worker=self.worker.take();let pending=self.pending;
        *self=Self{worker,pending,..Default::default()};
    }
    fn poll(&mut self,key:String,load:impl FnOnce()->Option<Vec<u8>>+Send+'static)->Option<Arc<eframe::egui::ColorImage>> {
        self.poll_at(key,load,std::time::Instant::now())
    }
    fn poll_at(&mut self,key:String,load:impl FnOnce()->Option<Vec<u8>>+Send+'static,now:std::time::Instant)->Option<Arc<eframe::egui::ColorImage>> {
        self.get(key.clone(),||None);
        if let Some(worker)=&self.worker {
            match worker.results.try_recv() {
                Ok((loaded,bytes))=>{
                    self.pending=false;
                    if loaded==key {
                        self.get(key.clone(),||bytes);
                        if self.image.is_none() {
                            self.misses=self.misses.saturating_add(1);
                            let retry=match self.misses {1..=2=>500,3..=4=>1500,_=>8000};
                            self.next_poll=Some(now+Duration::from_millis(retry));
                        } else {self.misses=0;}
                    }
                },
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>{self.worker=None;self.pending=false;},
                Err(std::sync::mpsc::TryRecvError::Empty)=>{},
            }
        }
        // 最多一个封面读取任务；旧任务结束后只采纳当前歌曲的结果。
        if !self.pending && self.next_poll.is_none_or(|at|now>=at) {
            let interval=match (&self.image,self.unchanged) {(None,_)=>500,(Some(_),0..=2)=>2000,(Some(_),_)=>30_000};
            self.next_poll=Some(now+Duration::from_millis(interval));
            if self.worker.is_none(){self.worker=ArtworkWorker::start();}
            if let Some(worker)=&self.worker{self.pending=worker.requests.send((key,Box::new(load))).is_ok();}
        }
        self.image.clone()
    }
    fn get(&mut self, key:String, load:impl FnOnce()->Option<Vec<u8>>)->Option<Arc<eframe::egui::ColorImage>> {
        if self.key!=key {self.key=key;self.bytes.clear();self.image=None;self.next_poll=None;self.unchanged=0;self.misses=0;}
        // 封面可能晚于歌名更新；每次检查内容，只在图片变化时重新解码。
        if let Some(bytes)=load() {
            if bytes==self.bytes {self.unchanged=self.unchanged.saturating_add(1);}
            else {
                self.unchanged=0;
                if let Some(image)=decode_artwork(&bytes) {
                    if self.image.as_deref()!=Some(&image){self.image=Some(Arc::new(image));}
                }
                self.bytes=bytes;
            }
        }
        self.image.clone()
    }
}

fn decode_artwork(bytes:&[u8])->Option<eframe::egui::ColorImage> {
    let decoded=(||{
        if bytes.len()>8*1024*1024{return None;}
        let mut reader=image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
        let mut limits=image::Limits::default();limits.max_image_width=Some(4096);limits.max_image_height=Some(4096);limits.max_alloc=Some(64*1024*1024);
        reader.limits(limits);reader.decode().ok()
    })();
    let Some(decoded)=decoded else{crate::resources::REJECTED_DATA.fetch_add(1,std::sync::atomic::Ordering::Relaxed);return None;};
    let image=decoded.thumbnail(256,256).to_rgba8();
    Some(eframe::egui::ColorImage::from_rgba_unmultiplied([image.width() as usize,image.height() as usize],image.as_raw()))
}

pub type Shared = Arc<Mutex<NowPlaying>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(NowPlaying::default()))
}

#[cfg(not(target_os = "macos"))]
fn query(_artwork:&mut ArtworkCache) -> Option<NowPlaying> {
    None
}

/// macOS：所有播放器共用异步封面缓存，进度轮询不携带图片。
#[cfg(target_os = "macos")]
fn query(artwork:&mut ArtworkCache) -> Option<NowPlaying> {
    let raw=crate::macos::media::now_playing_with_browser(artwork.browser_audio)?;
    let sampled_at=Some(std::time::Instant::now());
    let key=format!("{:?}",(&raw.bundle,&raw.title,&raw.artist,&raw.album,raw.song_id));
    let track=raw.clone();
    let image=artwork.poll(key,move ||crate::macos::media::artwork_bytes(&track));
    Some(NowPlaying {
        title: raw.title,
        artist: raw.artist,
        album: raw.album,
        source: raw.source,
        song_id: raw.song_id,
        playing: raw.playing,
        position: raw.position,
        sampled_at,
        duration: raw.duration,
        artwork: image,
        playback_type: MediaKind::Music,
        volume: raw.volume,
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Transport {
    Toggle,
    Next,
    Prev,
    /// 跳到第几秒。
    Seek(f64),
    SetVolume(u32),
    SetMute(bool),
}

type ControlRequest=(Transport,String,std::time::Instant,Option<std::sync::mpsc::SyncSender<bool>>);
pub struct ControlWorker {requests:std::sync::mpsc::SyncSender<ControlRequest>}
impl ControlWorker {
    pub fn start(ctx:eframe::egui::Context)->Option<Self>{
        Self::start_with(ctx,control)
    }
    fn start_with(ctx:eframe::egui::Context,handle:impl Fn(Transport,&str)->bool+Send+'static)->Option<Self>{
        let (requests,rx)=std::sync::mpsc::sync_channel::<ControlRequest>(8);
        crate::resources::CONTROL.spawn(move||{
            while let Ok(first)=rx.recv(){
                // 拖动进度条会连续排入多次跳转；QQ 音乐的跳转要遍历播放器界面并等待回读，只执行同一播放器的最后一次。
                let mut batch=vec![first];
                while let Ok(next)=rx.try_recv(){batch.push(next);}
                let mut batch=batch.into_iter().peekable();
                while let Some((command,source,created,result))=batch.next(){
                    let superseded=batch.peek().is_some_and(|next|next.1==source && matches!((command,next.0),
                        (Transport::Seek(_),Transport::Seek(_)) | (Transport::SetVolume(_),Transport::SetVolume(_))));
                    let success=if superseded {false}
                        else if created.elapsed()>Duration::from_secs(5){crate::resources::CONTROL_DROPPED.fetch_add(1,std::sync::atomic::Ordering::Relaxed);false}
                        else{handle(command,&source)};
                    if let Some(tx)=result{let _=tx.try_send(success);ctx.request_repaint();}
                }
            }
        })?;
        Some(Self{requests})
    }
    pub fn submit(&self,command:Transport,source:String)->Result<Option<std::sync::mpsc::Receiver<bool>>,()>{
        let (result,receiver)=if matches!(command,Transport::Seek(_)|Transport::SetVolume(_)|Transport::SetMute(_)){let (tx,rx)=std::sync::mpsc::sync_channel(1);(Some(tx),Some(rx))}else{(None,None)};
        self.requests.try_send((command,source,std::time::Instant::now(),result)).map_err(|_|{crate::resources::CONTROL_DROPPED.fetch_add(1,std::sync::atomic::Ordering::Relaxed);})?;
        Ok(receiver)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn control(_cmd: Transport, _source: &str) -> bool { false }

#[cfg(target_os = "macos")]
pub fn control(cmd: Transport, source: &str) -> bool {
    use crate::macos::media;
    match cmd {
        Transport::Toggle => media::toggle(source),
        Transport::Next => media::next(source),
        Transport::Prev => media::previous(source),
        Transport::Seek(seconds) => seek(seconds,source),
        Transport::SetVolume(percent) => media::set_volume(source,percent),
        Transport::SetMute(muted) => media::set_mute(source,muted),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn seek(_seconds:f64,_source:&str)->bool {false}

/// macOS：跳转后回读播放位置，确认播放器确实跳过去了。
#[cfg(target_os = "macos")]
pub fn seek(seconds:f64,source:&str)->bool {
    if !seconds.is_finite() || seconds<0.0 {return false;}
    if !crate::macos::media::seek(source,seconds) {return false;}
    let started=std::time::Instant::now();
    while started.elapsed()<Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(150));
        if crate::macos::media::now_playing()
            .is_some_and(|raw|raw.source==source && seek_arrived(raw.position,seconds,started.elapsed().as_secs_f64()))
        {
            return true;
        }
    }
    false
}

fn seek_arrived(current:f64,target:f64,elapsed:f64)->bool {
    current.is_finite() && target.is_finite() && current>=target-3.0 && current<=target+elapsed+3.0
}

#[test]
fn seek_confirmation_rejects_unchanged_position_and_accepts_playback_advance(){
    assert!(!seek_arrived(14.0,27.0,2.0));
    assert!(!seek_arrived(180.0,60.0,2.0));
    assert!(seek_arrived(60.0,60.0,0.2));
    assert!(seek_arrived(62.0,60.0,2.0));
    assert!(!seek_arrived(f64::NAN,60.0,2.0));
}

// 音乐客户端可能重复上报同一播放位置，保留该位置首次采样的时间。
#[derive(Default)]
struct PlaybackClock { previous: Option<NowPlaying> }
impl PlaybackClock {
    fn update(&mut self, media: &mut NowPlaying) {
        if !media.is_music() || media.sampled_at.is_none() {
            self.previous=None;
            return;
        }
        if let Some(previous)=&self.previous {
            if media.playing && previous.playing && media.source==previous.source
                && media.title==previous.title && media.artist==previous.artist && media.album==previous.album
                && media.song_id==previous.song_id
                && media.position==previous.position && previous.sampled_at.is_some() {
                media.sampled_at=previous.sampled_at;
            }
        }
        self.previous=Some(media.clone());
    }
}

#[test]
fn spotify_repeated_samples_do_not_freeze_lyrics() {
    let mut clock=PlaybackClock::default();
    let start=std::time::Instant::now();
    let mut media=NowPlaying{source:"Spotify".into(),title:"歌曲".into(),artist:"歌手".into(),
        position:42.0,playing:true,sampled_at:Some(start),..Default::default()};
    clock.update(&mut media);
    let lyrics=crate::lyrics::parse_lrc("[00:42.00]第一句\n[00:45.00]第二句");
    for second in 1..=8 {
        let now=start+Duration::from_secs(second);
        media.sampled_at=Some(now);
        clock.update(&mut media);
        let position=media.position+now.duration_since(media.sampled_at.unwrap()).as_secs_f64();
        assert_eq!(position,42.0+second as f64,"重复采样不能把进度拉回原地");
        if second>=3 {assert_eq!(lyrics.index_at(position as f32),Some(1));}
    }
    // 新位置、暂停、恢复、切歌和切换播放器必须建立新的采样基准。
    for (position,playing,title,source) in [(12.0,true,"歌曲","Spotify"),(12.0,false,"歌曲","Spotify"),
        (12.0,true,"歌曲","Spotify"),(12.0,true,"新歌","Spotify"),(12.0,true,"新歌","com.apple.Music")] {
        let now=media.sampled_at.unwrap()+Duration::from_secs(1);
        media.position=position;media.playing=playing;media.title=title.into();media.source=source.into();media.sampled_at=Some(now);
        clock.update(&mut media);
        assert_eq!(media.sampled_at,Some(now));
        assert_eq!(media.position,position);
    }
}

#[test]
fn other_clients_repeated_samples_keep_the_clock_running() {
    for source in ["com.apple.Music","Spotify"] {
        let mut clock=PlaybackClock::default();
        let start=std::time::Instant::now();
        let mut media=NowPlaying{source:source.into(),title:"歌曲".into(),artist:"歌手".into(),album:"专辑".into(),
            position:10.0,duration:120.0,playing:true,sampled_at:Some(start),..Default::default()};
        clock.update(&mut media);
        for second in 1..=5 {
            media.sampled_at=Some(start+Duration::from_secs(second));
            clock.update(&mut media);
            assert_eq!(media.sampled_at,Some(start),"{source} 重复位置不能重置采样时刻");
        }
        for position in [16.0,17.0,4.0,90.0] {
            let now=start+Duration::from_secs(10);
            media.position=position;media.sampled_at=Some(now);
            clock.update(&mut media);
            assert_eq!(media.sampled_at,Some(now),"{source} 必须跟随新位置");
        }
        for change in 0..7 {
            let now=start+Duration::from_secs(20+change);
            match change {
                0=>media.playing=false,
                1=>media.playing=true,
                2=>media.title="新歌".into(),
                3=>media.artist="另一歌手".into(),
                4=>media.album="另一专辑".into(),
                5=>media.song_id=Some(123),
                _=>media.source="另一个播放器".into(),
            }
            media.sampled_at=Some(now);clock.update(&mut media);
            assert_eq!(media.sampled_at,Some(now),"{source} 状态变化必须重置时钟");
        }
        // 会话消失或缺少有效时间轴后，恢复时不能沿用旧计时。
        clock.update(&mut NowPlaying::default());
        let now=start+Duration::from_secs(30);
        media.sampled_at=Some(now);clock.update(&mut media);assert_eq!(media.sampled_at,Some(now));
        media.sampled_at=None;clock.update(&mut media);assert_eq!(media.sampled_at,None);
        media.sampled_at=Some(now);clock.update(&mut media);assert_eq!(media.sampled_at,Some(now));
    }
}

#[derive(Default)]
struct MediaMemory {last:Option<(NowPlaying,std::time::Instant)>}
impl MediaMemory {
    fn update(&mut self,media:&mut NowPlaying,now:std::time::Instant){
        if media.playback_type==MediaKind::Video{self.last=None;return;}
        if media.title.trim().is_empty(){
            // 会话重建时可短暂返回空值；保留窗口不刷新期限，真正退出最多延迟两秒收起。
            if let Some((old,at))=&self.last {
                if now.duration_since(*at)<=Duration::from_secs(2) && (media.source.is_empty() || media.source==old.source){
                    *media=old.clone();return;
                }
            }
            self.last=None;return;
        }
        let complete=!media.artist.trim().is_empty() && media.duration>0.0;
        if let Some((old,at))=&self.last {
            // 短暂缺少歌曲 ID 时沿用上次的元数据。
            let same=media.source==old.source && media.title==old.title
                && (media.song_id.is_none() || old.song_id.is_none() || media.song_id==old.song_id)
                && (media.artist.trim().is_empty() || crate::lyrics::artist_set(&media.artist)==crate::lyrics::artist_set(&old.artist));
            if same && now.duration_since(*at)<=Duration::from_secs(2) {
                if media.artist.trim().is_empty(){media.artist=old.artist.clone();}
                if media.song_id.is_none(){media.song_id=old.song_id;}
                if media.duration<=0.0{media.duration=old.duration;}
                // 同一歌曲的秒数舍入波动不代表换歌，避免重置歌词和重复请求。
                if (media.duration-old.duration).abs()<=1.0{media.duration=old.duration;}
            }else if !same {self.last=None;}
        }
        if complete{self.last=Some((media.clone(),now));}
    }
}

pub struct Poller {
    browser_audio:Arc<std::sync::atomic::AtomicBool>,
    enabled:Arc<std::sync::atomic::AtomicBool>,stop:Arc<std::sync::atomic::AtomicBool>,worker:Option<std::thread::JoinHandle<()>>,
    interval_ms:Arc<std::sync::atomic::AtomicU32>,
}
/// 看着音乐页或刚点过播放控制时的采样间隔，与改版前一致。
pub const POLL_FAST:Duration=Duration::from_millis(250);
/// 岛上收起显示歌词时：换歌、暂停最多晚半秒，歌词进度由本地时钟推算，不受影响。
pub const POLL_LYRICS:Duration=Duration::from_millis(500);
/// 其他时候只需跟上歌名和播放状态。
pub const POLL_BACKGROUND:Duration=Duration::from_millis(1000);
/// 没有任何播放器在放时，按请求间隔的 4 倍再放慢，限制在 1～2 秒。
fn idle_interval(requested:u32)->u32{requested.saturating_mul(4).clamp(1000,2000)}
impl Poller {
    pub fn set_browser_audio(&self,on:bool) {
        if self.browser_audio.swap(on,std::sync::atomic::Ordering::Relaxed)!=on {
            if let Some(worker)=&self.worker {worker.thread().unpark();}
        }
    }
    pub fn store(&self,enabled:bool,order:std::sync::atomic::Ordering){if self.enabled.swap(enabled,order)!=enabled { if let Some(worker)=&self.worker{worker.thread().unpark();} }}
    /// 调整采样间隔；变快时立即唤醒采样线程补查一次，展开音乐页或点控制按钮后马上看到最新状态。
    pub fn set_interval(&self,interval:Duration){
        let ms=interval.as_millis().clamp(50,10_000) as u32;
        let previous=self.interval_ms.swap(ms,std::sync::atomic::Ordering::Relaxed);
        if ms<previous {if let Some(worker)=&self.worker{worker.thread().unpark();}}
    }
}
impl Drop for Poller {
    fn drop(&mut self){
        self.stop.store(true,std::sync::atomic::Ordering::Release);
        if let Some(worker)=&self.worker{worker.thread().unpark();}
    }
}

/// 后台线程：刷新正在播放；持有者销毁后停止，不在界面线程等待播放器响应。
pub fn spawn_poller(state: Shared,ctx:eframe::egui::Context)->Poller {
    let browser_audio=Arc::new(std::sync::atomic::AtomicBool::new(false));
    let browser_pref=browser_audio.clone();
    let enabled=Arc::new(std::sync::atomic::AtomicBool::new(true));
    let active=enabled.clone();
    let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));let stopped=stop.clone();
    let interval_ms=Arc::new(std::sync::atomic::AtomicU32::new(POLL_FAST.as_millis() as u32));let requested=interval_ms.clone();
    let worker=crate::resources::POLLER.spawn(move || {
        let mut artwork=ArtworkCache::default();
        let mut playback_clock=PlaybackClock::default();
        let mut memory=MediaMemory::default();
        loop {
            if stopped.load(std::sync::atomic::Ordering::Acquire) || Arc::strong_count(&state)==1{break;}
            if !active.load(std::sync::atomic::Ordering::Relaxed){
                artwork.clear();playback_clock=PlaybackClock::default();memory=MediaMemory::default();
                if let Ok(mut current)=state.lock(){if !current.title.is_empty(){*current=NowPlaying::default();ctx.request_repaint();}}
                std::thread::park_timeout(Duration::from_millis(250));continue;
            }
            artwork.browser_audio=browser_pref.load(std::sync::atomic::Ordering::Relaxed);
            let mut np=query(&mut artwork).unwrap_or_default();
            memory.update(&mut np,std::time::Instant::now());
            playback_clock.update(&mut np);
            let idle=np.title.is_empty();
            if idle {
                artwork.clear();
            }
            if let Ok(mut cur) = state.lock() {
                let changed=cur.title!=np.title || cur.album!=np.album || cur.artist!=np.artist || cur.playing!=np.playing
                    || cur.source!=np.source || cur.song_id!=np.song_id || cur.duration!=np.duration || cur.volume!=np.volume
                    || cur.sampled_at.is_some()!=np.sampled_at.is_some()
                    || cur.artwork.as_ref().zip(np.artwork.as_ref()).map_or(cur.artwork.is_some()!=np.artwork.is_some(),|(old,new)|!Arc::ptr_eq(old,new));
                *cur = np;
                if changed{ctx.request_repaint();}
            }
            let wait=requested.load(std::sync::atomic::Ordering::Relaxed);
            let wait=if idle{idle_interval(wait)}else{wait};
            std::thread::park_timeout(Duration::from_millis(wait.into()));
        }
    });
    Poller{enabled,stop,worker,interval_ms,browser_audio}
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 控制线程全进程只允许一个，用到它的测试需要串行。
    static CONTROL_TESTS:Mutex<()>=Mutex::new(());
    /// 封面线程全进程最多两个，其中一项测试会故意把它们占满；用到封面线程的测试需要串行，否则并行时会互相抢名额而误报。
    static ARTWORK_TESTS:Mutex<()>=Mutex::new(());
    /// 上一个测试释放工作对象后，后台线程要稍后才退出并交还名额；开始前先等名额空出来。
    fn wait_lane_idle(lane:&'static crate::resources::Lane){
        let until=std::time::Instant::now()+Duration::from_secs(5);
        while lane.active()>0 && std::time::Instant::now()<until{std::thread::sleep(Duration::from_millis(5));}
        assert_eq!(lane.active(),0,"{} 名额被其他测试长期占用",lane.name);
    }

    #[test]
    fn queued_seeks_for_the_same_player_run_only_the_latest(){
        let _serial=CONTROL_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::CONTROL);
        let (entered,started)=std::sync::mpsc::channel();let (release,wait)=std::sync::mpsc::channel::<()>();
        let handled=Arc::new(Mutex::new(Vec::new()));let log=handled.clone();
        let worker=ControlWorker::start_with(eframe::egui::Context::default(),move|command,source|{
            if command==Transport::Toggle{let _=entered.send(());let _=wait.recv();}
            log.lock().unwrap().push((command,source.to_string()));true
        }).unwrap();
        worker.submit(Transport::Toggle,"com.apple.Music".into()).unwrap();started.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut results=Vec::new();
        for (seconds,source) in [(10.0,"com.apple.Music"),(20.0,"com.apple.Music"),(30.0,"com.apple.Music"),(40.0,"Spotify")] {
            results.push(worker.submit(Transport::Seek(seconds),source.into()).unwrap().unwrap());
        }
        worker.submit(Transport::Next,"com.apple.Music".into()).unwrap();
        drop(release);
        let outcomes:Vec<bool>=results.iter().map(|rx|rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
        assert_eq!(outcomes,[false,false,true,true],"被后续跳转覆盖的请求不执行");
        let until=std::time::Instant::now()+Duration::from_secs(2);
        while handled.lock().unwrap().len()<4 && std::time::Instant::now()<until{std::thread::sleep(Duration::from_millis(5));}
        assert_eq!(*handled.lock().unwrap(),vec![(Transport::Toggle,"com.apple.Music".into()),(Transport::Seek(30.0),"com.apple.Music".into()),(Transport::Seek(40.0),"Spotify".into()),(Transport::Next,"com.apple.Music".into())]);
        drop(worker);
    }

    #[test]
    fn music_volume_queue_coalesces_only_the_same_players_volume_changes(){
        let _serial=CONTROL_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::CONTROL);
        let (entered,started)=std::sync::mpsc::channel();let (release,wait)=std::sync::mpsc::channel::<()>();
        let handled=Arc::new(Mutex::new(Vec::new()));let log=handled.clone();
        let worker=ControlWorker::start_with(eframe::egui::Context::default(),move|command,source|{
            if command==Transport::Toggle{let _=entered.send(());let _=wait.recv();}
            log.lock().unwrap().push((command,source.to_string()));true
        }).unwrap();
        worker.submit(Transport::Toggle,"com.apple.Music".into()).unwrap();started.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut results=Vec::new();
        for (command,source) in [(Transport::SetVolume(10),"com.apple.Music"),(Transport::SetVolume(20),"com.apple.Music"),(Transport::SetVolume(30),"Spotify"),(Transport::SetMute(true),"com.apple.Music")]{
            results.push(worker.submit(command,source.into()).unwrap().unwrap());
        }
        drop(release);
        let outcomes:Vec<_>=results.iter().map(|rx|rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
        assert_eq!(outcomes,[false,true,true,true]);
        assert_eq!(*handled.lock().unwrap(),vec![(Transport::Toggle,"com.apple.Music".into()),(Transport::SetVolume(20),"com.apple.Music".into()),(Transport::SetVolume(30),"Spotify".into()),(Transport::SetMute(true),"com.apple.Music".into())]);
    }

    #[test]
    fn resource_control_queue_stays_bounded_when_the_player_is_stuck(){
        let _serial=CONTROL_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::CONTROL);
        let (entered,started)=std::sync::mpsc::channel();let (release,wait)=std::sync::mpsc::channel::<()>();
        let worker=ControlWorker::start_with(eframe::egui::Context::default(),move|_,_|{let _=entered.send(());let _=wait.recv();true}).unwrap();
        worker.submit(Transport::Next,"player".into()).unwrap();started.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut admitted=0;
        for _ in 0..10_000 {if worker.submit(Transport::Next,"player".into()).is_ok(){admitted+=1;}}
        drop(worker);drop(release);
        let until=std::time::Instant::now()+Duration::from_secs(2);
        while crate::resources::CONTROL.active()>0 && std::time::Instant::now()<until{std::thread::sleep(Duration::from_millis(5));}
        assert_eq!(admitted,8,"播放器卡住时只允许有限的排队操作");assert_eq!(crate::resources::CONTROL.active(),0);
    }
    #[test]
    fn resource_poller_stops_even_when_shared_state_is_still_owned(){
        // 采样线程会建自己的封面缓存并占用封面名额。
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        let state=shared();let poller=spawn_poller(state.clone(),eframe::egui::Context::default());
        poller.store(false,std::sync::atomic::Ordering::Relaxed);drop(poller);
        let until=std::time::Instant::now()+Duration::from_secs(5);
        while crate::resources::POLLER.active()>0 && std::time::Instant::now()<until{std::thread::sleep(Duration::from_millis(10));}
        assert_eq!(crate::resources::POLLER.active(),0);assert!(state.lock().is_ok());
    }
    #[test]
    fn resource_reconnections_cannot_accumulate_blocked_artwork_workers(){
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        use std::sync::{Condvar,atomic::{AtomicUsize,Ordering}};
        let gate=Arc::new((Mutex::new(false),Condvar::new()));
        let started=Arc::new(AtomicUsize::new(0));
        for _ in 0..30 {
            let mut cache=ArtworkCache::default();let gate=gate.clone();let started=started.clone();
            cache.poll("song".into(),move||{
                started.fetch_add(1,Ordering::SeqCst);
                let _released=gate.1.wait_while(gate.0.lock().unwrap(),|open|!*open).unwrap();None
            });
            std::thread::sleep(Duration::from_millis(5));
        }
        let count=started.load(Ordering::SeqCst);
        *gate.0.lock().unwrap()=true;gate.1.notify_all();
        assert!(count<=2,"反复断开和重连产生了 {count} 个阻塞封面线程");
    }
    #[test]
    fn resource_artwork_dimensions_are_checked_before_decoding(){
        let image=image::DynamicImage::new_rgba8(4097,1);
        let mut bytes=std::io::Cursor::new(Vec::new());image.write_to(&mut bytes,image::ImageFormat::Png).unwrap();
        assert!(decode_artwork(bytes.get_ref()).is_none(),"超大尺寸封面应在解码前拒绝");
    }

    #[test]
    fn unchanged_cover_does_not_start_a_worker_on_every_poll(){
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        let mut cache=ArtworkCache::default();
        let now=std::time::Instant::now();
        let calls=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..30 {
            let calls=calls.clone();
            cache.poll_at("same-song".into(),move ||{calls.fetch_add(1,std::sync::atomic::Ordering::SeqCst);Some(cover_bytes(eframe::egui::Color32::RED))},now);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(cache.image.is_some(),"首张封面仍应及时加载");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1,"同一封面不能每次刷新都创建线程和读取系统流");
    }

    #[test]
    fn stable_cover_is_rechecked_rarely_but_a_new_song_starts_fast(){
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        let mut cache=ArtworkCache::default();
        let now=std::time::Instant::now();
        for _ in 0..3 {cache.get("song".into(),||Some(cover_bytes(eframe::egui::Color32::RED)));}
        assert_eq!(cache.unchanged,2);
        cache.poll_at("song".into(),||None,now);
        assert_eq!(cache.next_poll,Some(now+Duration::from_millis(2000)),"刚拿到封面时仍短间隔复查，接住迟到的真实封面");
        cache.pending=false;cache.next_poll=None;cache.get("song".into(),||Some(cover_bytes(eframe::egui::Color32::RED)));
        cache.poll_at("song".into(),||None,now);
        assert_eq!(cache.next_poll,Some(now+Duration::from_secs(30)),"连续三次相同后放慢到 30 秒");
        cache.get("song".into(),||Some(cover_bytes(eframe::egui::Color32::BLUE)));assert_eq!(cache.unchanged,0,"封面变化后恢复快速复查");
        cache.get("next".into(),||None);assert_eq!(cache.unchanged,0);assert!(cache.next_poll.is_none(),"切歌立即读取新封面");
    }

    #[test]
    fn changing_tracks_reuses_the_cover_worker_without_waiting_for_old_backoff(){
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        let mut cache=ArtworkCache::default();let mut threads=std::collections::HashSet::new();
        for song in ["first","second","third"] {
            let (tx,rx)=std::sync::mpsc::channel();
            cache.poll(song.into(),move||{tx.send(std::thread::current().id()).unwrap();Some(cover_bytes(eframe::egui::Color32::BLUE))});
            threads.insert(rx.recv_timeout(Duration::from_secs(2)).expect("切歌后应立即读取新封面"));
            let start=std::time::Instant::now();
            while cache.image.is_none(){
                assert!(start.elapsed()<Duration::from_secs(2));
                std::thread::sleep(Duration::from_millis(5));cache.poll(song.into(),||None);
            }
        }
        assert_eq!(threads.len(),1,"连续切歌应复用同一个读取线程");
    }

    #[test]
    fn idle_sampling_slows_down_but_stays_within_two_seconds(){
        assert_eq!(idle_interval(POLL_FAST.as_millis() as u32),1000);
        assert_eq!(idle_interval(POLL_LYRICS.as_millis() as u32),2000);
        assert_eq!(idle_interval(POLL_BACKGROUND.as_millis() as u32),2000);
        assert_eq!(idle_interval(u32::MAX),2000);
    }

    #[test]
    #[ignore="需要本机存在媒体会话；只读验证关闭音乐页后停止采样、重新打开后恢复"]
    fn live_media_sampling_can_be_disabled_and_resumed(){
        let state=shared();let enabled=spawn_poller(state.clone(),eframe::egui::Context::default());
        let wait=|present:bool|{
            let start=std::time::Instant::now();
            while state.lock().unwrap().title.is_empty()==present {
                assert!(start.elapsed()<Duration::from_secs(10),"媒体采样开关没有生效");
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        wait(true);enabled.store(false,std::sync::atomic::Ordering::Relaxed);wait(false);
        std::thread::sleep(Duration::from_millis(500));assert!(state.lock().unwrap().title.is_empty());
        enabled.store(true,std::sync::atomic::Ordering::Relaxed);wait(true);
    }

    #[test]
    fn slow_cover_does_not_block_metadata_or_replace_a_new_song(){
        let _serial=ARTWORK_TESTS.lock().unwrap_or_else(|e|e.into_inner());wait_lane_idle(&crate::resources::ARTWORK);
        let mut cache=ArtworkCache::default();
        let (release,wait)=std::sync::mpsc::channel();
        let start=std::time::Instant::now();
        let unblock=std::thread::spawn(move ||{std::thread::sleep(Duration::from_millis(150));release.send(()).unwrap();});
        assert!(cache.poll("old".into(),move ||{wait.recv().unwrap();Some(cover_bytes(eframe::egui::Color32::RED))}).is_none());
        assert!(start.elapsed()<Duration::from_millis(100),"封面读取不能阻塞歌曲刷新");
        assert!(cache.poll("new".into(),||None).is_none());
        unblock.join().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(cache.poll("new".into(),||None).is_none(),"旧歌曲的迟到封面不能覆盖新歌曲");
    }

    fn cover_bytes(color:eframe::egui::Color32)->Vec<u8> {
        let image=image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2,2,image::Rgba(color.to_array())));
        let mut bytes=std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes,image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn music_clients_accept_missing_artist_but_not_video(){
        for source in ["org.example.unlisted-player","com.apple.Music","Spotify"] {
            let mut media=NowPlaying{source:source.into(),title:"歌曲".into(),playback_type:MediaKind::Music,..Default::default()};
            assert!(media.is_music(),"{source} 缺少歌手时仍应显示歌曲");
            media.playback_type=MediaKind::Video;assert!(!media.is_music());
        }
    }

    #[test]
    fn music_session_dropouts_and_duration_rounding_keep_one_track(){
        let start=std::time::Instant::now();let mut memory=MediaMemory::default();
        let song=NowPlaying{source:"com.apple.Music".into(),title:"灰色的夜".into(),artist:"歌手".into(),duration:240.4,playing:true,playback_type:MediaKind::Music,..Default::default()};
        for step in 0..1440 {
            let mut sample=match step%3 {
                0=>song.clone(),
                1=>NowPlaying::default(),
                _=>NowPlaying{duration:240.6,..song.clone()},
            };
            memory.update(&mut sample,start+Duration::from_millis(step*250));
            assert_eq!(sample.title,song.title,"短暂丢失会话不能让歌词条反复收起");
            assert_eq!(sample.duration,song.duration,"时长舍入抖动不能重新取词");
        }
        let mut paused=NowPlaying{playing:false,..song.clone()};
        memory.update(&mut paused,start+Duration::from_secs(360));assert!(!paused.playing);
        let mut gone=NowPlaying::default();
        memory.update(&mut gone,start+Duration::from_secs(363));assert!(gone.title.is_empty());
        let mut next=NowPlaying{title:"下一首".into(),..song};
        memory.update(&mut next,start+Duration::from_secs(364));assert_eq!(next.title,"下一首");
    }

    #[test]
    fn metadata_gap_does_not_clear_lyrics_or_hide_loop_reset(){
        let start=std::time::Instant::now();let mut memory=MediaMemory::default();
        let full=NowPlaying{source:"com.apple.Music".into(),title:"歌".into(),artist:"歌手".into(),duration:120.0,position:119.0,playing:true,playback_type:MediaKind::Music,..Default::default()};
        memory.update(&mut full.clone(),start);
        let mut gap=NowPlaying{artist:String::new(),duration:0.0,position:0.0,..full.clone()};
        memory.update(&mut gap,start+Duration::from_secs(1));assert_eq!(gap.artist,"歌手");assert_eq!(gap.duration,120.0);assert_eq!(gap.position,0.0);
        let mut expired=NowPlaying{artist:String::new(),duration:0.0,..full.clone()};
        memory.update(&mut expired,start+Duration::from_secs(3));assert!(expired.artist.is_empty());
        let mut other=NowPlaying{title:"另一首".into(),artist:String::new(),duration:0.0,..full};
        memory.update(&mut other,start+Duration::from_millis(1500));assert!(other.artist.is_empty());
        memory.update(&mut NowPlaying::default(),start+Duration::from_secs(4));assert!(memory.last.is_none());
    }

    #[test]
    fn media_kind_checks_video_type_before_song_metadata(){
        let mut np=NowPlaying{title:"Video title".into(),artist:"Video author".into(),playback_type:MediaKind::Video,..Default::default()};
        assert_eq!(np.kind(),MediaKind::Video);
        np.playback_type=MediaKind::Music;np.title="小唐的Token的抖音 - 抖音".into();
        assert_eq!(np.kind(),MediaKind::Video,"浏览器错误上报音乐类型时仍应识别明确的视频标题");
        np.title="Movie - YouTube".into();assert_eq!(np.kind(),MediaKind::Video);
        np.title="阿拉斯加海湾".into();np.artist="蓝心羽".into();assert!(np.is_music());
        np.artist.clear();assert_eq!(np.kind(),MediaKind::Unknown,"只有页面标题不能确认是歌曲");
    }

    #[test]
    fn browser_video_authors_are_not_enough_to_identify_a_song(){
        let mut np=NowPlaying{title:"A video".into(),artist:"Video creator".into(),source:"Chrome".into(),playback_type:MediaKind::Music,..Default::default()};
        assert_eq!(np.kind(),MediaKind::Unknown);
        np.album="YouTube".into();assert_eq!(np.kind(),MediaKind::Video);
        np.title="阿拉斯加海湾".into();np.artist="蓝心羽".into();np.album="阿拉斯加海湾".into();
        assert_eq!(np.kind(),MediaKind::Music,"网易云网页版的完整歌曲元数据仍应识别为音乐");
        np.source="Spotify".into();np.album.clear();assert_eq!(np.kind(),MediaKind::Music,"音乐客户端不强制要求专辑信息");
    }

    #[test]
    fn artwork_cache_retries_late_images_and_clears_on_song_change(){
        let mut cache=ArtworkCache::default();
        assert!(cache.get("first".into(),||None).is_none());
        let first=cache.get("first".into(),||Some(cover_bytes(eframe::egui::Color32::RED))).unwrap();
        let cached=cache.get("first".into(),||Some(cover_bytes(eframe::egui::Color32::RED))).unwrap();
        assert!(Arc::ptr_eq(&first,&cached));
        let missing=cache.get("first".into(),||None).unwrap();
        assert!(Arc::ptr_eq(&first,&missing),"短暂缺失时应保留当前歌曲封面");
        let invalid=cache.get("first".into(),||Some(b"invalid image".to_vec())).unwrap();
        assert!(Arc::ptr_eq(&first,&invalid),"损坏的缩略图不应清空当前有效封面");
        assert!(cache.get("second".into(),||None).is_none(),"切歌后不能保留上一首封面");
    }

    #[test]
    fn artwork_cache_replaces_a_temporary_cover_on_the_same_song(){
        let mut cache=ArtworkCache::default();
        let temporary=cache.get("song".into(),||Some(cover_bytes(eframe::egui::Color32::RED))).unwrap();
        // 网页可能先提供占位图，随后才发布真实封面。
        let actual=cache.get("song".into(),||Some(cover_bytes(eframe::egui::Color32::BLUE))).unwrap();
        assert!(!Arc::ptr_eq(&temporary,&actual),"同一首歌的真实封面到达后必须替换占位图");
        assert_eq!(actual.pixels[0],eframe::egui::Color32::BLUE);
    }

    #[test]
    fn artwork_decodes_png_jpeg_webp_and_rejects_invalid_bytes(){
        let original=image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(600,300,image::Rgb([24,120,210])));
        for format in [image::ImageFormat::Png,image::ImageFormat::Jpeg,image::ImageFormat::WebP] {
            let mut bytes=std::io::Cursor::new(Vec::new());
            original.write_to(&mut bytes,format).unwrap();
            let decoded=decode_artwork(bytes.get_ref()).unwrap();
            assert_eq!(decoded.size,[256,128]);
            assert!(decoded.pixels.iter().all(|p|p.a()==255));
        }
        assert!(decode_artwork(b"invalid image").is_none());
    }

}
