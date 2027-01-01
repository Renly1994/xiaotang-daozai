//! 媒体后台任务的进程级上限，以及有容量限制的本机资源记录。
use std::{path::{Path,PathBuf},sync::{atomic::{AtomicUsize,Ordering},Mutex},time::{Duration,Instant}};

pub struct Lane { pub name:&'static str, limit:usize, active:AtomicUsize, started:AtomicUsize, denied:AtomicUsize }
impl Lane {
    pub const fn new(name:&'static str,limit:usize)->Self{Self{name,limit,active:AtomicUsize::new(0),started:AtomicUsize::new(0),denied:AtomicUsize::new(0)}}
    pub fn acquire(&'static self)->Option<Lease>{
        if self.active.fetch_update(Ordering::AcqRel,Ordering::Relaxed,|n|(n<self.limit).then_some(n+1)).is_err(){self.denied.fetch_add(1,Ordering::Relaxed);return None;}
        self.started.fetch_add(1,Ordering::Relaxed);Some(Lease(self))
    }
    pub fn spawn(&'static self,run:impl FnOnce()+Send+'static)->Option<std::thread::JoinHandle<()>>{
        self.acquire()?.spawn(run)
    }
    pub fn active(&self)->usize{self.active.load(Ordering::Acquire)}
}
pub struct Lease(&'static Lane);
impl Lease {
    pub fn spawn(self,run:impl FnOnce()+Send+'static)->Option<std::thread::JoinHandle<()>>{
        std::thread::Builder::new().name(self.0.name.into()).spawn(move||{let _lease=self;run();}).ok()
    }
}
impl Drop for Lease {fn drop(&mut self){self.0.active.fetch_sub(1,Ordering::Release);}}

pub static POLLER:Lane=Lane::new("daozai-media",1);
// 允许旧实例正在退出与新实例短暂交接；阻塞任务跨缓存重建仍受此上限约束。
pub static ARTWORK:Lane=Lane::new("daozai-artwork",2);
pub static COVER:Lane=Lane::new("daozai-cover",2);
pub static LYRICS:Lane=Lane::new("daozai-lyrics",1);
pub static CONTROL:Lane=Lane::new("daozai-control",1);
static MONITOR:Lane=Lane::new("daozai-diagnostics",1);
pub static TIMEOUTS:AtomicUsize=AtomicUsize::new(0);
pub static REJECTED_DATA:AtomicUsize=AtomicUsize::new(0);
pub static CONTROL_DROPPED:AtomicUsize=AtomicUsize::new(0);
pub static TEXTURES:AtomicUsize=AtomicUsize::new(0);
pub static TEXTURE_BYTES:AtomicUsize=AtomicUsize::new(0);
pub static GALLEYS:AtomicUsize=AtomicUsize::new(0);
/// 主界面画了多少帧（每次采样后清零）：闲置时本应很低，持续接近 60 帧/秒说明有东西在空转重绘。
pub static FRAMES:AtomicUsize=AtomicUsize::new(0);
/// 本帧插件定时、结果回收和提醒的耗时（微秒），慢帧记录分段用。
pub static PLUGIN_FRAME_US:AtomicUsize=AtomicUsize::new(0);

#[derive(Clone,Copy,Debug,Default)]
pub struct Snapshot {pub private_bytes:usize,pub working_bytes:usize,pub handles:u32,pub threads:u32}
impl Snapshot {
    pub fn abnormal(&self)->bool{self.private_bytes>=512*1024*1024 || self.threads>=128 || self.handles>=4096}
    /// 远超正常范围（正常约 20–40 线程、500–600 句柄、几百 MB）：继续运行会拖慢用户电脑。
    pub fn severe(&self)->bool{self.private_bytes>=1536*1024*1024 || self.threads>=400 || self.handles>=16384}
}

/// 资源保护：连续两次采样都严重超标时「熔断」，由界面暂停音乐读取与歌词等后台任务。
/// 只能触发一次，重启岛仔后恢复；单次尖峰不会触发。
pub struct Guard {strikes:AtomicUsize,tripped:std::sync::atomic::AtomicBool}
impl Guard {
    pub const fn new()->Self{Self{strikes:AtomicUsize::new(0),tripped:std::sync::atomic::AtomicBool::new(false)}}
    /// 返回 true 表示这次采样刚好触发熔断。
    pub fn observe(&self,value:&Snapshot)->bool{
        if !value.severe(){self.strikes.store(0,Ordering::Relaxed);return false;}
        self.strikes.fetch_add(1,Ordering::Relaxed)+1>=2 && !self.tripped.swap(true,Ordering::AcqRel)
    }
    pub fn tripped(&self)->bool{self.tripped.load(Ordering::Acquire)}
}
pub static GUARD:Guard=Guard::new();

#[cfg(target_os = "macos")]
pub fn snapshot() -> Option<Snapshot> {
    use std::mem::{size_of, MaybeUninit};
    let pid = std::process::id() as libc::pid_t;
    let mut task = MaybeUninit::<libc::proc_taskallinfo>::zeroed();
    let mut usage = MaybeUninit::<libc::rusage_info_v2>::zeroed();
    let len = size_of::<libc::proc_taskallinfo>() as libc::c_int;
    // SAFETY: 只读本进程。缓冲区类型和大小对应各自的系统 API，成功后才取值。
    unsafe {
        if libc::proc_pidinfo(pid, libc::PROC_PIDTASKALLINFO, 0, task.as_mut_ptr().cast(), len) != len {
            return None;
        }
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, usage.as_mut_ptr().cast()) != 0 {
            return None;
        }
        let task = task.assume_init();
        Some(Snapshot {
            private_bytes: usage.assume_init().ri_phys_footprint as usize,
            working_bytes: task.ptinfo.pti_resident_size as usize,
            handles: task.pbsd.pbi_nfiles,
            threads: task.ptinfo.pti_threadnum.max(0) as u32,
        })
    }
}

#[cfg(not(target_os = "macos"))]
pub fn snapshot()->Option<Snapshot>{None}

#[test]
#[cfg(target_os = "macos")]
fn macos_reads_own_memory_and_threads() {
    let snapshot = snapshot().unwrap();
    assert!(snapshot.private_bytes > 0 && snapshot.working_bytes > 0 && snapshot.threads > 0);
}

const LOG_LIMIT:u64=512*1024;
fn append(directory:&Path,line:&str)->std::io::Result<()> {append_rotating(directory,"resources",LOG_LIMIT,line)}

/// 追加到 `<name>.log`，超过上限时整份滚动为 `<name>.previous.log`，两份合计不超过 2 倍上限。
fn append_rotating(directory:&Path,name:&str,limit:u64,line:&str)->std::io::Result<()> {
    use std::io::Write;
    if line.len()as u64>limit{return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,"resource record too large"));}
    std::fs::create_dir_all(directory)?;
    let path=directory.join(format!("{name}.log"));
    if std::fs::metadata(&path).map_or(0,|m|m.len())+line.len()as u64>limit {
        let previous=directory.join(format!("{name}.previous.log"));
        if previous.exists(){std::fs::remove_file(&previous)?;}
        std::fs::rename(&path,previous)?;
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(line.as_bytes())
}

/// 功能诊断日志（如歌词查找过程）：每份最多 256KB，写入失败不影响功能。
pub fn append_log(directory:&Path,file:&str,line:&str){
    let name=file.strip_suffix(".log").unwrap_or(file);
    let mut line:String=line.trim_end().chars().take(2048).collect();line.push('\n');
    let _=append_rotating(directory,name,256*1024,&line);
}

fn record(value:Snapshot)->String {
    use std::fmt::Write;
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut line=format!("time={now} build={} pid={} private={} working={} handles={} threads={} abnormal={} timeouts={} rejected_data={} control_dropped={} textures={} texture_bytes={} galleys={}",
        option_env!("DAOZAI_BUILD_LABEL").or(option_env!("CARGO_PKG_VERSION")).unwrap_or("test"),std::process::id(),value.private_bytes,value.working_bytes,value.handles,value.threads,value.abnormal(),
        TIMEOUTS.load(Ordering::Relaxed),REJECTED_DATA.load(Ordering::Relaxed),CONTROL_DROPPED.load(Ordering::Relaxed),TEXTURES.load(Ordering::Relaxed),TEXTURE_BYTES.load(Ordering::Relaxed),GALLEYS.load(Ordering::Relaxed));
    // 距上次采样的平均帧率（采样间隔 5～30 秒不等，按实际间隔换算）。
    static LAST:Mutex<Option<Instant>>=Mutex::new(None);
    let since=LAST.lock().unwrap_or_else(|e|e.into_inner()).replace(Instant::now()).map(|at|at.elapsed().as_secs_f64());
    let frames=FRAMES.swap(0,Ordering::Relaxed);
    let _=write!(line," fps={}",since.filter(|s|*s>0.5).map_or("-".into(),|s|format!("{:.1}",frames as f64/s)));
    let ([timeout,outdated,lost,oom,other],submitted)=eframe::egui_wgpu::winit::take_surface_failures();
    if timeout+outdated+lost+oom+other+submitted>0 {
        let _=write!(line," wgpu_skipped={} wgpu_surface_timeout={timeout} wgpu_surface_outdated={outdated} wgpu_surface_lost={lost} wgpu_surface_oom={oom} wgpu_surface_other={other} wgpu_skip_submit={submitted}",timeout+outdated+lost+oom+other);
    }
    for lane in [&POLLER,&ARTWORK,&COVER,&LYRICS,&CONTROL,&MONITOR] {
        let _=write!(line," {}={}/{}/{}/{}",lane.name,lane.active(),lane.limit,lane.started.load(Ordering::Relaxed),lane.denied.load(Ordering::Relaxed));
    }
    line.push('\n');line
}

/// 持有期间每 30 秒采样；销毁后唤醒退出，不让界面等待后台线程。
pub struct Monitor { _stop:std::sync::mpsc::Sender<()> }
impl Monitor {
    pub fn start(directory:PathBuf)->Option<Self>{
        let (stop,rx)=std::sync::mpsc::channel();
        MONITOR.spawn(move||{
            loop {
                // 正常时 30 秒采样一次；一旦异常改为 5 秒，尽早熔断，避免像线程每秒暴涨时那样拖到几十 GB。
                let mut interval=Duration::from_secs(30);
                if let Some(value)=snapshot(){
                    let line=record(value);
                    let _=append(&directory,&line);
                    if value.abnormal(){let _=std::fs::write(directory.join("last-resource-anomaly.log"),&line);interval=Duration::from_secs(5);}
                    if GUARD.observe(&value){let _=std::fs::write(directory.join("resource-guard.log"),format!("已自动暂停音乐信息、封面与歌词读取\n{line}"));}
                }
                if rx.recv_timeout(interval)!=Err(std::sync::mpsc::RecvTimeoutError::Timeout){break;}
            }
        })?;
        Some(Self{_stop:stop})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_jobs_have_a_process_wide_bound_and_release_their_slots(){
        static LANE:Lane=Lane::new("resource-test",2);
        let (tx,rx)=std::sync::mpsc::channel::<()>();let (tx2,rx2)=std::sync::mpsc::channel::<()>();
        let a=LANE.spawn(move||{let _=rx.recv();}).unwrap();let b=LANE.spawn(move||{let _=rx2.recv();}).unwrap();
        for _ in 0..10_000 {assert!(LANE.spawn(||panic!("不得启动额外任务")).is_none());}
        assert_eq!(LANE.active(),2);drop((tx,tx2));a.join().unwrap();b.join().unwrap();
        assert_eq!(LANE.active(),0);LANE.spawn(||{}).unwrap().join().unwrap();
    }
    #[test]
    fn diagnostic_history_rotates_and_rejects_oversized_records(){
        let root=std::env::temp_dir().join(format!("daozai-resource-log-{}",std::process::id()));
        let line="x".repeat(LOG_LIMIT as usize/3);
        for _ in 0..12{append(&root,&line).unwrap();}
        assert!(append(&root,&"x".repeat(LOG_LIMIT as usize+1)).is_err());
        for name in ["resources.log","resources.previous.log"] {let path=root.join(name);assert!(std::fs::metadata(&path).unwrap().len()<=LOG_LIMIT);std::fs::remove_file(path).unwrap();}
        std::fs::remove_dir(root).unwrap();
        let line=record(Snapshot::default());assert!(line.len()<4096);assert!(line.contains("daozai-cover="));
    }
    #[test]
    fn guard_trips_once_after_two_consecutive_severe_samples(){
        let guard=Guard::new();
        let normal=Snapshot{private_bytes:300*1024*1024,threads:30,handles:600,..Default::default()};
        let leaking=Snapshot{threads:9078,handles:58916,..normal};
        assert!(!guard.observe(&leaking),"单次尖峰不熔断");
        assert!(!guard.observe(&normal));assert!(!guard.observe(&leaking));
        assert!(guard.observe(&leaking),"连续两次严重超标才熔断");assert!(guard.tripped());
        assert!(!guard.observe(&leaking),"只通知一次");
        for value in [Snapshot{private_bytes:2*1024*1024*1024,..normal},Snapshot{handles:20000,..normal},Snapshot{threads:500,..normal}] {assert!(value.severe());}
        assert!(!normal.severe() && !Snapshot{private_bytes:900*1024*1024,threads:120,handles:4000,..normal}.severe(),"偏高但未失控时不打断用户");
    }
    #[test]
    fn feature_logs_rotate_and_cap_each_line(){
        let root=std::env::temp_dir().join(format!("daozai-feature-log-{}",std::process::id()));
        for _ in 0..400 {append_log(&root,"lyrics.log",&"字".repeat(5000));}
        for name in ["lyrics.log","lyrics.previous.log"] {
            let path=root.join(name);let text=std::fs::read_to_string(&path).unwrap();
            assert!(text.len()<=256*1024);assert!(text.lines().all(|line|line.chars().count()==2048));
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
}
