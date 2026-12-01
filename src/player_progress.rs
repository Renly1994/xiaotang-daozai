//! 基于 Windows UI Automation 的通用播放进度读取与跳转回退，不绑定任何播放器名称或私有数据目录。
use super::NowPlaying;
use std::{sync::Mutex,time::{Duration,Instant}};
use windows::{core::{Interface,VARIANT},Win32::{
    Foundation::*,
    Graphics::{Dwm::{DwmSetWindowAttribute,DWMWA_TRANSITIONS_FORCEDISABLED},Gdi::ScreenToClient},
    System::Com::{CoInitializeEx,CoUninitialize,COINIT_MULTITHREADED},
    UI::{Accessibility::*,WindowsAndMessaging::*},
}};

struct Apartment(bool);
impl Drop for Apartment {fn drop(&mut self){if self.0{unsafe{CoUninitialize();}}}}

struct Observed {
    media:NowPlaying,
    at:Instant,
    utc_ms:u64,
    controlled:bool,
    seek_at:Option<Instant>,
}
static OBSERVED:Mutex<Option<Observed>>=Mutex::new(None);

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) enum ReadError {
    WindowHiddenOrMinimized,
    NoControl,
}

fn same_track(a:&NowPlaying,b:&NowPlaying)->bool {
    a.source.eq_ignore_ascii_case(&b.source)
        && crate::lyrics::same_song(&a.title,&a.artist,&b.title,&b.artist)
        && (a.album.trim().is_empty() || b.album.trim().is_empty() || a.album.trim().eq_ignore_ascii_case(b.album.trim()))
        && (a.duration<=0.0 || b.duration<=0.0 || (a.duration-b.duration).abs()<2.0)
        && !matches!((a.song_id,b.song_id),(Some(old),Some(new)) if old!=new)
}

fn now_utc_ms()->u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|d|d.as_millis() as u64)
}

fn record_observed(media:&NowPlaying,position:f64,duration:f64,controlled:bool) {
    if let Ok(mut guard)=OBSERVED.lock() {
        let prev_controlled=guard.as_ref().filter(|old|same_track(&old.media,media));
        let keep_controlled=controlled || prev_controlled.is_some_and(|old|old.controlled);
        let seek_at=if controlled {Some(Instant::now())} else {prev_controlled.and_then(|old|old.seek_at)};
        *guard=Some(Observed{
            media:NowPlaying{position,duration,artwork:None,..media.clone()},
            at:Instant::now(),
            utc_ms:now_utc_ms(),
            controlled:keep_controlled,
            seek_at,
        });
    }
}

fn settle_after_seek(media:&NowPlaying,sampled_pos:f64,sampled_dur:f64)->Option<(f64,f64)> {
    let guard=OBSERVED.lock().ok()?;
    let track=guard.as_ref().filter(|t|t.controlled && same_track(&t.media,media))?;
    let seek_at=track.seek_at.filter(|t|t.elapsed()<Duration::from_millis(800))?;
    let elapsed=if media.playing {seek_at.elapsed().as_secs_f64()} else {0.0};
    let duration=if sampled_dur>0.0 {sampled_dur} else {track.media.duration};
    let expected=if duration>0.0 {(track.media.position+elapsed).min(duration)} else {track.media.position+elapsed};
    ((sampled_pos-expected).abs()>3.0).then_some((expected,duration))
}

pub(super) fn preferred(media:&NowPlaying)->bool {
    OBSERVED.lock().ok().is_some_and(|track|track.as_ref().is_some_and(|track|track.controlled && same_track(&track.media,media)))
}

pub(super) fn remembered(media:&NowPlaying)->Option<(f64,f64)> {
    let mut guard=OBSERVED.lock().ok()?;
    let track=guard.as_mut().filter(|track|same_track(&track.media,media))?;
    let elapsed=if track.media.playing {track.at.elapsed().as_secs_f64()} else {0.0};
    let duration=if media.duration>0.0 {media.duration} else {track.media.duration};
    let position=if duration>0.0 {(track.media.position+elapsed).min(duration)} else {track.media.position+elapsed};
    if media.sampled_at.is_some() && ((position-media.position).abs()<3.0
        || media.event_time_ms.is_some_and(|updated|updated>track.utc_ms)) {
        return None;
    }
    track.media.position=position;
    track.media.playing=media.playing;
    track.at=Instant::now();
    Some((position,duration))
}

fn has_remembered_duration(media:&NowPlaying)->bool {
    OBSERVED.lock().ok().is_some_and(|guard|guard.as_ref().is_some_and(|t|same_track(&t.media,media) && t.media.duration>0.0))
}

static REVEAL_LOCK:Mutex<()>=Mutex::new(());

struct HiddenTrackProbe {
    source:String,
    title:String,
    artist:String,
    first_seen:Instant,
    last_attempt:Option<Instant>,
    attempts:u8,
}
static HIDDEN_PROBE:Mutex<Option<HiddenTrackProbe>>=Mutex::new(None);

/// 对最小化或托盘隐藏且停用后台渲染的自绘播放器，在禁用 DWM 动画且完全透明（alpha=0、不抢焦点）的前提下短暂恢复布局，
/// 读取或点击进度滑块后立即还原隐藏/最小化状态与原始扩展样式，屏幕上零闪烁、零弹窗。
struct StealthReveal {
    _lock:std::sync::MutexGuard<'static,()>,
    window:HWND,
    previous_fg:HWND,
    hidden:bool,
    minimized:bool,
    old_ex:isize,
    had_layered:bool,
    old_key:COLORREF,
    old_alpha:u8,
    old_flags:LAYERED_WINDOW_ATTRIBUTES_FLAGS,
}

impl StealthReveal {
    unsafe fn enter(source:&str,blocking:bool)->Option<Self> {
        let lock=if blocking {REVEAL_LOCK.lock().ok()?} else {REVEAL_LOCK.try_lock().ok()?};
        let window=super::player_identity::windows_for_source(source).into_iter().map(|w|w.hwnd)
            .filter(|w|!IsWindowVisible(*w).as_bool() || IsIconic(*w).as_bool())
            .max_by_key(|w|{
                let mut placement=WINDOWPLACEMENT{length:std::mem::size_of::<WINDOWPLACEMENT>() as u32,..Default::default()};
                if GetWindowPlacement(*w,&mut placement).is_err(){return 0;}
                let r=placement.rcNormalPosition;
                i64::from((r.right-r.left).max(0))*i64::from((r.bottom-r.top).max(0))
            })?;
        if SendMessageTimeoutW(window,WM_NULL,WPARAM(0),LPARAM(0),SMTO_ABORTIFHUNG|SMTO_BLOCK,150,None).0==0 {
            return None;
        }
        let previous_fg=GetForegroundWindow();
        let hidden=!IsWindowVisible(window).as_bool();
        let minimized=IsIconic(window).as_bool();
        let old_ex=GetWindowLongPtrW(window,GWL_EXSTYLE);
        let had_layered=(old_ex & WS_EX_LAYERED.0 as isize)!=0;
        let (mut old_key,mut old_alpha,mut old_flags)=(COLORREF(0),255u8,LWA_ALPHA);
        if had_layered && GetLayeredWindowAttributes(window,Some(&mut old_key),Some(&mut old_alpha),Some(&mut old_flags)).is_err() {
            // UpdateLayeredWindow 位图窗口不支持 SetLayeredWindowAttributes，避免破坏其表面状态。
            return None;
        }
        let disable=BOOL(1);
        let _=DwmSetWindowAttribute(window,DWMWA_TRANSITIONS_FORCEDISABLED,(&disable as *const BOOL).cast(),std::mem::size_of::<BOOL>() as u32);
        SetWindowLongPtrW(window,GWL_EXSTYLE,old_ex | (WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0) as isize);
        if SetLayeredWindowAttributes(window,COLORREF(0),0,LWA_ALPHA).is_err() {
            SetWindowLongPtrW(window,GWL_EXSTYLE,old_ex);
            let enable=BOOL(0);
            let _=DwmSetWindowAttribute(window,DWMWA_TRANSITIONS_FORCEDISABLED,(&enable as *const BOOL).cast(),std::mem::size_of::<BOOL>() as u32);
            return None;
        }
        let _=ShowWindow(window,if minimized {SW_SHOWNOACTIVATE} else {SW_SHOWNA});
        Some(Self{_lock:lock,window,previous_fg,hidden,minimized,old_ex,had_layered,old_key,old_alpha,old_flags})
    }
}

impl Drop for StealthReveal {
    fn drop(&mut self) {
        unsafe {
            let stole_fg=!self.previous_fg.0.is_null() && self.previous_fg!=self.window
                && GetAncestor(GetForegroundWindow(),GA_ROOT)==self.window && IsWindow(self.previous_fg).as_bool();
            if self.hidden {
                let _=ShowWindow(self.window,SW_HIDE);
            } else if self.minimized {
                let _=ShowWindow(self.window,SW_SHOWMINNOACTIVE);
            }
            if self.had_layered {
                let _=SetLayeredWindowAttributes(self.window,self.old_key,self.old_alpha,self.old_flags);
            } else {
                let _=SetLayeredWindowAttributes(self.window,COLORREF(0),255,LWA_ALPHA);
            }
            SetWindowLongPtrW(self.window,GWL_EXSTYLE,self.old_ex);
            let enable=BOOL(0);
            let _=DwmSetWindowAttribute(self.window,DWMWA_TRANSITIONS_FORCEDISABLED,(&enable as *const BOOL).cast(),std::mem::size_of::<BOOL>() as u32);
            if stole_fg && !SetForegroundWindow(self.previous_fg).as_bool() {
                use windows::Win32::System::Threading::{AttachThreadInput,GetCurrentThreadId};
                let current=GetCurrentThreadId();
                let fg=GetWindowThreadProcessId(GetForegroundWindow(),None);
                if fg!=0 && current!=fg && AttachThreadInput(current,fg,true).as_bool() {
                    let _=SetForegroundWindow(self.previous_fg);
                    let _=AttachThreadInput(current,fg,false);
                }
            }
        }
    }
}

fn should_stealth_probe_track(media:&NowPlaying)->bool {
    if media.duration>0.0 || has_remembered_duration(media) {return false;}
    let Ok(mut guard)=HIDDEN_PROBE.lock() else {return false;};
    let now=Instant::now();
    let same=guard.as_ref().is_some_and(|p|{
        p.source.eq_ignore_ascii_case(&media.source)
            && crate::lyrics::same_song(&p.title,&p.artist,&media.title,&media.artist)
    });
    if !same {
        *guard=Some(HiddenTrackProbe{
            source:media.source.clone(),title:media.title.clone(),artist:media.artist.clone(),
            first_seen:now,last_attempt:None,attempts:0,
        });
        return false;
    }
    let probe=guard.as_mut().unwrap();
    if probe.attempts>=2 || now.saturating_duration_since(probe.first_seen)<Duration::from_millis(350) {
        return false;
    }
    if probe.last_attempt.is_some_and(|last|now.saturating_duration_since(last)<Duration::from_millis(900)) {
        return false;
    }
    probe.attempts+=1;
    probe.last_attempt=Some(now);
    true
}

fn non_progress_label(label:&str)->bool {
    let lower=label.to_lowercase();
    ["音量","volume","speed","速度","倍速","pitch","升降调","balance","声道","equalizer","均衡器","下载","缓存"]
        .iter().any(|word|lower.contains(word))
}

fn playback_label(label:&str)->bool {
    if non_progress_label(label) {return false;}
    let compact=label.to_lowercase().chars().filter(|c|c.is_alphanumeric()).collect::<String>();
    ["播放进度","歌曲进度","音乐进度","音频进度","播放位置","进度条","seek","scrubber","playbackposition",
     "playbackprogress","trackposition","trackprogress","songposition","songprogress","audioprogress","timeline"]
        .iter().any(|word|compact.contains(word))
}

fn parse_time_pair(left_text:&str,right_text:&str)->Option<(f64,f64)> {
    let position=super::player_seek::seconds(left_text)?;
    let right_trimmed=right_text.trim();
    let duration=if let Some(rem)=right_trimmed.strip_prefix('-').or_else(||right_trimmed.strip_prefix('−')) {
        position+super::player_seek::seconds(rem)?
    } else {
        super::player_seek::seconds(right_trimmed)?
    };
    (duration>0.0 && duration<86400.0 && position<=duration+0.5).then_some((position.min(duration),duration))
}

fn status_bar_time(text:&str)->Option<(f64,f64)> {
    let mut found=None;
    for segment in text.split(['|','｜','•','·','\t','\n']) {
        let Some((left,right))=segment.split_once('/') else {continue;};
        let left_token=left.split_whitespace().next_back().unwrap_or(left);
        let right_token=right.split_whitespace().next().unwrap_or(right);
        if let Some(pair)=parse_time_pair(left_token,right_token) {
            if found.is_some() {return None;}
            found=Some(pair);
        }
    }
    found
}

unsafe fn walker_adjacent_times(walker:&IUIAutomationTreeWalker,element:&IUIAutomationElement)->Option<(f64,f64)> {
    let previous=walker.GetPreviousSiblingElement(element).ok()?.CurrentName().ok()?.to_string();
    let next=walker.GetNextSiblingElement(element).ok()?.CurrentName().ok()?.to_string();
    parse_time_pair(&previous,&next)
}

unsafe fn nearby_times(ui:&IUIAutomation,element:&IUIAutomationElement)->Option<(f64,f64)> {
    if let Ok(walker)=ui.ControlViewWalker() {
        if let Some(pair)=walker_adjacent_times(&walker,element) {return Some(pair);}
    }
    if let Ok(raw)=ui.RawViewWalker() {
        if let Some(pair)=walker_adjacent_times(&raw,element) {return Some(pair);}
    }
    let walker=ui.ControlViewWalker().ok()?;
    let parent=walker.GetParentElement(element).ok()?;
    let bar_rect=element.CurrentBoundingRectangle().ok()?;
    if bar_rect.right<=bar_rect.left {return None;}
    let text_cond=ui.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(UIA_TextControlTypeId.0)).ok()?;
    let texts=parent.FindAll(TreeScope_Descendants,&text_cond).ok()?;
    let count=texts.Length().ok()?;
    if !(2..=16).contains(&count) {return None;}
    let (mut left_cand,mut right_cand)=(None,None);
    for i in 0..count {
        let item=texts.GetElement(i).ok()?;
        let name=item.CurrentName().ok()?.to_string();
        let trimmed=name.trim();
        let is_time=super::player_seek::seconds(trimmed).is_some()
            || trimmed.strip_prefix('-').or_else(||trimmed.strip_prefix('−')).and_then(super::player_seek::seconds).is_some();
        if !is_time {continue;}
        let r=item.CurrentBoundingRectangle().ok()?;
        if r.right<=r.left {continue;}
        if r.right<=bar_rect.left+12 {
            left_cand=Some(name);
        } else if r.left>=bar_rect.right-12 && right_cand.is_none() {
            right_cand=Some(name);
        }
    }
    parse_time_pair(&left_cand?,&right_cand?)
}

unsafe fn native_window_text(element:&IUIAutomationElement)->String {
    let Some(hwnd)=element.CurrentNativeWindowHandle().ok().filter(|h|!h.0.is_null()) else {return String::new();};
    let mut buf=[0u16;128];
    let len=GetWindowTextW(hwnd,&mut buf);
    if len<=0 {String::new()} else {String::from_utf16_lossy(&buf[..len as usize])}
}

unsafe fn explicit_progress_label(ui:&IUIAutomation,element:&IUIAutomationElement)->bool {
    let name=element.CurrentName().ok().map(|n|n.to_string()).unwrap_or_default();
    let win_text=native_window_text(element);
    if non_progress_label(&name) || non_progress_label(&win_text) {return false;}
    if playback_label(&name) || playback_label(&win_text) {return true;}
    if element.CurrentLabeledBy().ok().and_then(|label|label.CurrentName().ok())
        .is_some_and(|label|playback_label(&label.to_string())) {
        return true;
    }
    let Ok(walker)=ui.ControlViewWalker() else {return false;};
    let previous=walker.GetPreviousSiblingElement(element).ok().and_then(|el|el.CurrentName().ok()).map(|n|n.to_string()).unwrap_or_default();
    playback_label(&previous)
}

fn infer_unlabeled_duration(min:f64,max:f64)->Option<f64> {
    if min!=0.0 || !max.is_finite() {return None;}
    if (1.5..7200.0).contains(&max) && (max-100.0).abs()>1e-6 {
        Some(max)
    } else if (30_000.0..7_200_000.0).contains(&max) && max.fract()==0.0 {
        Some(max/1000.0)
    } else {
        None
    }
}

fn resolve_range_duration(media_duration:f64,has_label:bool,enabled:bool,pair:Option<(f64,f64)>,min:f64,max:f64)->Option<f64> {
    if media_duration>0.0 {
        (has_label || pair.is_some_and(|(_,total)|(total-media_duration).abs()<2.0)).then_some(media_duration)
    } else if let Some((_,total))=pair {
        Some(total)
    } else if has_label && enabled {
        infer_unlabeled_duration(min,max)
    } else {
        None
    }
}

fn range_scale(min:f64,max:f64,current:f64,duration:f64)->Option<f64> {
    if !min.is_finite() || !max.is_finite() || !current.is_finite() || !duration.is_finite()
        || max<=min || !(min..=max).contains(&current) || duration<=0.0 {return None;}
    Some(duration/(max-min))
}

struct Progress {
    window:super::player_identity::PlayerWindow,
    element:IUIAutomationElement,
    range:IUIAutomationRangeValuePattern,
    scale:f64,
    min:f64,
    duration:f64,
}
impl Progress {
    unsafe fn position(&self)->Option<f64> {
        let position=(self.range.CurrentValue().ok()?-self.min)*self.scale;
        (position.is_finite() && (0.0..=self.duration+0.5).contains(&position)).then(||position.min(self.duration))
    }
}

unsafe fn find_range_progress(ui:&IUIAutomation,windows:&[super::player_identity::PlayerWindow],media:&NowPlaying,control_type:i32,require_enabled:bool)->Option<Progress> {
    let cond=ui.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(control_type)).ok()?;
    let mut found=None;
    for &window in windows {
        let mut bounds=RECT::default();
        if !IsIconic(window.hwnd).as_bool() && (GetClientRect(window.hwnd,&mut bounds).is_err() || bounds.right<=0 || bounds.bottom<=0) {continue;}
        let Ok(root)=ui.ElementFromHandle(window.hwnd) else {continue;};
        let Ok(elements)=root.FindAll(TreeScope_Descendants,&cond) else {continue;};
        let count=elements.Length().ok()?;
        if count>64 {return None;}
        for index in 0..count {
            let element=elements.GetElement(index).ok()?;
            let name=element.CurrentName().ok().map(|n|n.to_string()).unwrap_or_default();
            if non_progress_label(&name) || non_progress_label(&native_window_text(&element)) {continue;}
            let enabled=element.CurrentIsEnabled().ok().is_some_and(|e|e.as_bool());
            if require_enabled && !enabled {continue;}
            let Some(range)=element.GetCurrentPattern(UIA_RangeValuePatternId).ok()
                .and_then(|p|p.cast::<IUIAutomationRangeValuePattern>().ok()) else {continue;};
            let (Ok(min),Ok(max),Ok(val))=(range.CurrentMinimum(),range.CurrentMaximum(),range.CurrentValue()) else {continue;};
            let has_label=explicit_progress_label(ui,&element);
            let pair=nearby_times(ui,&element);
            let Some(duration)=resolve_range_duration(media.duration,has_label,enabled,pair,min,max) else {continue;};
            let Some(scale)=range_scale(min,max,val,duration) else {continue;};
            if found.is_some() {return None;}
            found=Some(Progress{window,element,range,scale,min,duration});
        }
    }
    found
}

unsafe fn find_status_bar_progress(ui:&IUIAutomation,windows:&[super::player_identity::PlayerWindow],media:&NowPlaying)->Option<(f64,f64)> {
    let cond=ui.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(UIA_StatusBarControlTypeId.0)).ok()?;
    let text_cond=ui.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(UIA_TextControlTypeId.0)).ok()?;
    let mut found=None;
    for &window in windows {
        let mut bounds=RECT::default();
        if !IsIconic(window.hwnd).as_bool() && (GetClientRect(window.hwnd,&mut bounds).is_err() || bounds.right<=0 || bounds.bottom<=0) {continue;}
        let Ok(root)=ui.ElementFromHandle(window.hwnd) else {continue;};
        let Ok(bars)=root.FindAll(TreeScope_Descendants,&cond) else {continue;};
        let count=bars.Length().ok()?;
        if count>16 {return None;}
        for index in 0..count {
            let bar=bars.GetElement(index).ok()?;
            let mut candidate=bar.CurrentName().ok().and_then(|n|status_bar_time(&n.to_string()));
            if candidate.is_none() {
                if let Ok(parts)=bar.FindAll(TreeScope_Descendants,&text_cond) {
                    let part_count=parts.Length().unwrap_or(0);
                    if part_count<=32 {
                        let mut joined=String::new();
                        for p in 0..part_count {
                            if let Some(name)=parts.GetElement(p).ok().and_then(|el|el.CurrentName().ok()) {
                                if !joined.is_empty() {joined.push_str(" | ");}
                                joined.push_str(&name.to_string());
                            }
                        }
                        candidate=status_bar_time(&joined);
                    }
                }
            }
            if let Some((pos,dur))=candidate {
                if media.duration>0.0 && (dur-media.duration).abs()>2.0 {continue;}
                if found.is_some() {return None;}
                found=Some((pos,dur));
            }
        }
    }
    found
}

unsafe fn interactive_slider(media:&NowPlaying)->Option<Progress> {
    if media.title.trim().is_empty() {return None;}
    let ui=super::player_seek::automation()?;
    let windows=super::player_identity::windows_for_source(&media.source);
    if windows.is_empty() {return None;}
    find_range_progress(&ui,&windows,media,UIA_SliderControlTypeId.0,true)
}

unsafe fn native_host(progress:&Progress)->Option<HWND> {
    if let Some(ui)=super::player_seek::automation() {
        if let Ok(walker)=ui.ControlViewWalker() {
            let mut element=progress.element.clone();
            for _ in 0..32 {
                if let Some(handle)=element.CurrentNativeWindowHandle().ok().filter(|handle|!handle.0.is_null()) {
                    return progress.window.owns(handle).then_some(handle);
                }
                let Ok(parent)=walker.GetParentElement(&element) else {break;};
                element=parent;
            }
        }
    }
    IsWindow(progress.window.hwnd).as_bool().then_some(progress.window.hwnd)
}

#[cfg(test)]
pub(super) fn read(media:&NowPlaying)->Option<(f64,f64)> {read_detail(media).ok()}

pub(super) fn read_detail(media:&NowPlaying)->Result<(f64,f64),ReadError> {
    if media.title.trim().is_empty() {return Err(ReadError::NoControl);}
    unsafe {
        let _apartment=Apartment(CoInitializeEx(None,COINIT_MULTITHREADED).is_ok());
        let ui=super::player_seek::automation().ok_or(ReadError::NoControl)?;
        let windows=super::player_identity::windows_for_source(&media.source);
        if windows.is_empty() {return Err(ReadError::NoControl);}
        let any_open=windows.iter().any(|w|IsWindowVisible(w.hwnd).as_bool() && !IsIconic(w.hwnd).as_bool());
        let result=if let Some(slider)=find_range_progress(&ui,&windows,media,UIA_SliderControlTypeId.0,false) {
            slider.position().map(|pos|(pos,slider.duration))
        } else if let Some(bar)=find_range_progress(&ui,&windows,media,UIA_ProgressBarControlTypeId.0,false) {
            bar.position().map(|pos|(pos,bar.duration))
        } else {
            find_status_bar_progress(&ui,&windows,media)
        };
        if let Some((position,duration))=result {
            if let Some(settled)=settle_after_seek(media,position,duration) {
                return Ok(settled);
            }
            record_observed(media,position,duration,false);
            return Ok((position,duration));
        }
        if !any_open && should_stealth_probe_track(media) {
            if let Some(_stealth)=StealthReveal::enter(&media.source,false) {
                for _ in 0..4 {
                    std::thread::sleep(Duration::from_millis(25));
                    let fresh_windows=super::player_identity::windows_for_source(&media.source);
                    if let Some(slider)=find_range_progress(&ui,&fresh_windows,media,UIA_SliderControlTypeId.0,false) {
                        if let Some(pos)=slider.position() {
                            record_observed(media,pos,slider.duration,false);
                            return Ok((pos,slider.duration));
                        }
                    }
                }
            }
        }
        Err(if any_open {ReadError::NoControl} else {ReadError::WindowHiddenOrMinimized})
    }
}

fn log_seek(source:&str,state:&str) {
    if !cfg!(test) && !source.trim().is_empty() {
        super::music_log::state(&format!("无障碍跳转 · {source}"),state);
    }
}

pub(super) fn seek(media:&NowPlaying,target:f64)->bool {
    if !target.is_finite() || media.duration<=0.0 || !(0.0..=media.duration).contains(&target) {
        log_seek(&media.source,"缺少有效时长，无法跳转");
        return false;
    }
    unsafe { (||->Option<()> {
        let _apartment=Apartment(CoInitializeEx(None,COINIT_MULTITHREADED).is_ok());
        let mut _stealth=None;
        let Some(progress)=interactive_slider(media).or_else(||{
            _stealth=StealthReveal::enter(&media.source,true);
            _stealth.as_ref()?;
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(25));
                if let Some(control)=interactive_slider(media) {return Some(control);}
            }
            None
        }) else {
            let windows=super::player_identity::windows_for_source(&media.source);
            let any_open=windows.iter().any(|w|IsWindowVisible(w.hwnd).as_bool() && !IsIconic(w.hwnd).as_bool());
            log_seek(&media.source,if any_open {"未找到可交互进度滑块"} else {"静默恢复后仍未暴露进度滑块"});
            return None;
        };
        if !progress.window.is_current(&media.source) {return None;}
        if !progress.element.CurrentIsEnabled().ok().is_some_and(|e|e.as_bool()) {
            log_seek(&media.source,"进度滑块当前不可用");
            return None;
        }
        let started=Instant::now();
        let read_live=||{
            progress.position().or_else(||interactive_slider(media).and_then(|fresh|fresh.position()))
        };
        let arrived=||read_live().is_some_and(|position|super::seek_arrived(position,target,started.elapsed().as_secs_f64()));
        let set=progress.range.CurrentIsReadOnly().ok().is_some_and(|ro|!ro.as_bool())
            && progress.range.SetValue(progress.min+target/progress.scale).is_ok();
        if set && !arrived() {
            for _ in 0..2 {
                std::thread::sleep(Duration::from_millis(25));
                if arrived() {break;}
            }
        }
        if !set || !arrived() {
            let _dpi=super::player_seek::DpiContext(windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            ));
            let Some(handle)=native_host(&progress) else {
                log_seek(&media.source,"未找到宿主窗口句柄");
                return None;
            };
            if !progress.window.is_current(&media.source) {return None;}
            let Some(mut point)=super::player_seek::point(progress.element.CurrentBoundingRectangle().ok()?,target,progress.duration,1.0) else {
                log_seek(&media.source,"滑块矩形无效");
                return None;
            };
            if !ScreenToClient(handle,&mut point).as_bool() {return None;}
            let mut bounds=RECT::default();GetClientRect(handle,&mut bounds).ok()?;
            if point.x<0 || point.y<0 || (!IsIconic(handle).as_bool() && (point.x>=bounds.right || point.y>=bounds.bottom)) {
                log_seek(&media.source,"点击坐标超出客户区");
                return None;
            }
            let position=LPARAM(((point.y as u32&0xffff)<<16 | (point.x as u32&0xffff)) as isize);
            let send=|message,buttons|SendMessageTimeoutW(handle,message,WPARAM(buttons),position,SMTO_ABORTIFHUNG|SMTO_ERRORONEXIT,300,None).0!=0;
            if !send(WM_MOUSEMOVE,0) {
                log_seek(&media.source,"发送鼠标移动消息失败");
                return None;
            }
            let down=send(WM_LBUTTONDOWN,1);let up=send(WM_LBUTTONUP,0);
            if !down || !up {
                log_seek(&media.source,"发送点击消息失败");
                return None;
            }
            // 部分自绘播放器在点击滑块后有约 80ms 防抖定时器才真正执行解码跳转；避开防抖前的瞬时回跳后再确认到达。
            if !cfg!(test) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        while started.elapsed()<Duration::from_secs(2) {
            if let Some(position)=read_live().filter(|&p|super::seek_arrived(p,target,started.elapsed().as_secs_f64())) {
                record_observed(media,position,progress.duration,true);
                log_seek(&media.source,"已确认跳转成功");
                return Some(());
            }
            std::thread::sleep(Duration::from_millis(35));
        }
        log_seek(&media.source,"等待回读确认超时");
        None
    })().is_some() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_ranges_time_pairs_and_status_bars_cover_common_player_formats() {
        for (max,value,duration,position) in [(240.0,60.0,240.0,60.0),(240_000.0,60_000.0,240.0,60.0),(100.0,25.0,240.0,60.0),(1.0,0.25,240.0,60.0)] {
            assert!((range_scale(0.0,max,value,duration).unwrap()*value-position).abs()<0.001);
        }
        assert_eq!(range_scale(50.0,150.0,75.0,240.0),Some(2.4));
        for (min,max,value,duration) in [(1.0,1.0,1.0,240.0),(0.0,100.0,101.0,240.0),(0.0,100.0,50.0,0.0),(0.0,f64::NAN,1.0,240.0)] {
            assert!(range_scale(min,max,value,duration).is_none());
        }
        for label in ["播放进度","歌曲进度","Playback position","Track Position","Seek","进度条"] {
            assert!(playback_label(label),"{label}");
        }
        for label in ["音量","Volume","播放速度","下载进度","均衡器"] {
            assert!(!playback_label(label),"{label}");
        }
        assert_eq!(parse_time_pair("01:05","04:15"),Some((65.0,255.0)));
        assert_eq!(parse_time_pair("01:05","-03:10"),Some((65.0,255.0)));
        assert_eq!(status_bar_time("FLAC | 960 kbps | 44100 Hz | stereo | 1:23 / 4:15"),Some((83.0,255.0)));
        assert_eq!(infer_unlabeled_duration(0.0,255.4),Some(255.4));
        assert_eq!(infer_unlabeled_duration(0.0,240_000.0),Some(240.0));
        assert_eq!(infer_unlabeled_duration(0.0,100.0),None);
        assert_eq!(infer_unlabeled_duration(0.0,1.0),None);
        assert_eq!(resolve_range_duration(0.0,true,true,None,0.0,255.4),Some(255.4));
        assert_eq!(resolve_range_duration(0.0,true,true,None,0.0,100.0),None);
        assert_eq!(resolve_range_duration(0.0,false,true,Some((60.0,240.0)),0.0,100.0),Some(240.0));
    }

    #[test]
    fn observed_progress_survives_minimizing_or_hiding_to_tray_and_resets_on_track_change() {
        let media=NowPlaying{
            source:"UnlistedPlayer.exe".into(),title:"Track".into(),artist:"Artist".into(),
            position:90.0,duration:240.0,playing:false,..Default::default()
        };
        record_observed(&media,90.0,240.0,true);
        assert!(preferred(&media));
        let missing=NowPlaying{position:0.0,duration:0.0,..media.clone()};
        assert_eq!(remembered(&missing),Some((90.0,240.0)));
        assert!(remembered(&NowPlaying{title:"Other".into(),..missing.clone()}).is_none());
        assert!(remembered(&NowPlaying{position:12.0,duration:240.0,event_time_ms:Some(now_utc_ms()+10),sampled_at:Some(Instant::now()),..missing}).is_none());
        *OBSERVED.lock().unwrap()=None;
    }

    #[test]
    fn generic_progress_reads_and_seeks_an_unlisted_player_window_with_or_without_sibling_times() {
        use windows::core::w;
        #[link(name="comctl32")]
        unsafe extern "system" {fn InitCommonControls();}
        let (ready,started)=std::sync::mpsc::sync_channel(1);
        let (stop,finished)=std::sync::mpsc::sync_channel(1);
        let worker=std::thread::spawn(move||unsafe{
            InitCommonControls();
            let window=CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,w!("STATIC"),w!("Generic seek fixture"),WS_POPUP|WS_VISIBLE,
                -20000,-20000,360,100,None,None,None,None).unwrap();
            let _label=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("1:00"),WS_CHILD|WS_VISIBLE,
                10,55,300,20,window,None,None,None).unwrap();
            let bar=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("msctls_trackbar32"),w!("播放进度"),WS_CHILD|WS_VISIBLE,
                10,10,300,40,window,None,None,None).unwrap();
            let _total=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("4:00"),WS_CHILD|WS_VISIBLE,
                10,75,300,20,window,None,None,None).unwrap();
            SendMessageW(bar,WM_USER+7,WPARAM(0),LPARAM(0));
            SendMessageW(bar,WM_USER+8,WPARAM(0),LPARAM(240));
            SendMessageW(bar,WM_USER+5,WPARAM(1),LPARAM(60));
            ready.send(()).unwrap();
            while matches!(finished.try_recv(),Err(std::sync::mpsc::TryRecvError::Empty)) {
                let mut message=MSG::default();
                while PeekMessageW(&mut message,None,0,0,PM_REMOVE).as_bool(){
                    let _=TranslateMessage(&message);DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _=DestroyWindow(window);
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let _apartment=Apartment(unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.is_ok());
        let source=std::env::current_exe().unwrap().file_name().unwrap().to_str().unwrap().to_owned();
        let untimed=NowPlaying{source:source.clone(),title:"Generic seek fixture".into(),..Default::default()};
        let timed=NowPlaying{duration:240.0,..untimed.clone()};
        let result=(||->Option<()> {
            let (pos,dur)=read(&untimed)?;
            if (pos-60.0).abs()>1.0 || (dur-240.0).abs()>0.1 {return None;}
            for target in [180.0,12.0,0.0] {
                if !seek(&timed,target) || (read(&untimed)?.0-target).abs()>1.0 {return None;}
            }
            Some(())
        })();
        *OBSERVED.lock().unwrap()=None;
        let _=stop.send(());worker.join().unwrap();
        assert!(result.is_some(),"无相邻时间标签但具备播放进度语义与秒级范围的滑块也应支持读取与跳转");
    }

    #[test]
    fn stealth_reveal_controls_a_hidden_player_at_zero_opacity_and_restores_exact_styles() {
        use windows::core::w;
        #[link(name="comctl32")]
        unsafe extern "system" {fn InitCommonControls();}
        let (ready,started)=std::sync::mpsc::sync_channel(1);
        let (stop,finished)=std::sync::mpsc::sync_channel(1);
        let worker=std::thread::spawn(move||unsafe{
            InitCommonControls();
            let window=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("Hidden seek fixture"),WS_OVERLAPPEDWINDOW,
                120,120,360,120,None,None,None,None).unwrap();
            let _label=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("1:00"),WS_CHILD|WS_VISIBLE,
                10,55,300,20,window,None,None,None).unwrap();
            let bar=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("msctls_trackbar32"),w!("播放进度"),WS_CHILD|WS_VISIBLE,
                10,10,300,40,window,None,None,None).unwrap();
            let _total=CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("4:00"),WS_CHILD|WS_VISIBLE,
                10,75,300,20,window,None,None,None).unwrap();
            SendMessageW(bar,WM_USER+7,WPARAM(0),LPARAM(0));
            SendMessageW(bar,WM_USER+8,WPARAM(0),LPARAM(240));
            SendMessageW(bar,WM_USER+5,WPARAM(1),LPARAM(60));
            let _=ShowWindow(window,SW_HIDE);
            ready.send(window.0 as isize).unwrap();
            while matches!(finished.try_recv(),Err(std::sync::mpsc::TryRecvError::Empty)) {
                let mut message=MSG::default();
                while PeekMessageW(&mut message,None,0,0,PM_REMOVE).as_bool(){
                    let _=TranslateMessage(&message);DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _=DestroyWindow(window);
        });
        let raw_hwnd=started.recv_timeout(Duration::from_secs(5)).unwrap();
        let hwnd=HWND(raw_hwnd as *mut _);
        let _apartment=Apartment(unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.is_ok());
        let source=std::env::current_exe().unwrap().file_name().unwrap().to_str().unwrap().to_owned();
        let old_ex=unsafe{GetWindowLongPtrW(hwnd,GWL_EXSTYLE)};
        assert!(!unsafe{IsWindowVisible(hwnd)}.as_bool());
        unsafe {
            let stealth=StealthReveal::enter(&source,true).expect("隐藏窗口应支持零透明度静默恢复");
            let mut alpha=255u8;
            GetLayeredWindowAttributes(hwnd,None,Some(&mut alpha),None).unwrap();
            assert_eq!(alpha,0,"静默恢复期间窗口透明度必须为 0");
            drop(stealth);
        }
        assert!(!unsafe{IsWindowVisible(hwnd)}.as_bool(),"退出后必须恢复隐藏状态");
        assert_eq!(unsafe{GetWindowLongPtrW(hwnd,GWL_EXSTYLE)},old_ex,"退出后必须精确还原原始扩展样式");
        let timed=NowPlaying{source:source.clone(),title:"Hidden seek fixture".into(),duration:240.0,..Default::default()};
        let sought=seek(&timed,180.0);
        assert!(!unsafe{IsWindowVisible(hwnd)}.as_bool());
        assert_eq!(unsafe{GetWindowLongPtrW(hwnd,GWL_EXSTYLE)},old_ex);
        *OBSERVED.lock().unwrap()=None;
        *HIDDEN_PROBE.lock().unwrap()=None;
        let _=stop.send(());worker.join().unwrap();
        assert!(sought,"隐藏到托盘的播放器也应支持无弹窗无闪烁跳转");
    }
}
