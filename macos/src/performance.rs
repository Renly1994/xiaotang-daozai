//! 模块开启时独立保留最近一分钟的采样，界面可见时才请求重绘。
use eframe::egui;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) mod process;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Metric {
    // 保持旧设置中的位号，移除传感器后不重新编号。
    Cpu = 0, Ram = 2, Download = 5, Upload = 6, Read = 7, Write = 8,
}

impl Metric {
    pub(crate) const ALL: [Self; 6] = [
        Self::Cpu, Self::Ram, Self::Upload, Self::Download, Self::Read, Self::Write,
    ];
    pub(crate) const DEFAULT_MASK: u16 = Self::Cpu.bit() | Self::Ram.bit();
    pub(crate) fn supported_mask() -> u16 {
        Self::ALL.into_iter().fold(0, |bits, metric| bits | metric.bit())
    }
    pub(crate) const RATE_PAIRS: [[Self; 2]; 2] = [
        [Self::Upload, Self::Download],
        [Self::Read, Self::Write],
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU", Self::Ram => crate::tr!("内存", "RAM"),
            Self::Download => crate::tr!("下载", "Download"), Self::Upload => crate::tr!("上传", "Upload"),
            Self::Read => crate::tr!("磁盘读", "Disk read"), Self::Write => crate::tr!("磁盘写", "Disk write"),
        }
    }
    pub(crate) const fn bit(self) -> u16 { 1 << self as u16 }
    pub(crate) fn ordered(order: &[Self]) -> impl Iterator<Item = Self> + '_ {
        order.iter().copied().chain(Self::ALL.into_iter().filter(move |m| !order.contains(m)))
    }
    pub(crate) fn rate_label(self) -> Option<&'static str> {
        match self {
            Self::Download => Some("↓"),
            Self::Upload => Some("↑"),
            Self::Read => Some(crate::tr!("读", "R")),
            Self::Write => Some(crate::tr!("写", "W")),
            _ => None,
        }
    }
    fn width(self) -> f32 {
        match self {
            Self::Cpu | Self::Ram => 52.,
            _ => BarStyle::RATE_WIDTH,
        }
    }
}

pub(crate) struct CustomColumn(pub Metric, pub Option<Metric>);

impl CustomColumn {
    pub(crate) fn width(&self) -> f32 {
        let first = self.0.width();
        self.1.map_or(first, |m| first.max(m.width()))
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarStyle {
    #[default]
    Gauges,
    Pulse,
    Network,
    Dashboard,
    Custom,
    Cores,
}
impl BarStyle {
    pub(crate) const RATE_WIDTH: f32 = 66.;
    pub(crate) fn custom_columns(mask: u16, order: &[Metric]) -> impl Iterator<Item = CustomColumn> + '_ {
        Self::group_custom_metrics(mask, order, mask.count_ones() > 3)
    }
    pub(crate) fn custom_side_rows(mask: u16, order: &[Metric]) -> impl Iterator<Item = CustomColumn> + '_ {
        Self::group_custom_metrics(mask, order, false)
    }
    fn group_custom_metrics(mask: u16, order: &[Metric], pair_all: bool) -> impl Iterator<Item = CustomColumn> + '_ {
        let mut metrics = Metric::ordered(order).filter(move |m| mask & m.bit() != 0).peekable();
        std::iter::from_fn(move || {
            let first = metrics.next()?;
            let second = if pair_all {
                metrics.next()
            } else {
                metrics.next_if(|m| Metric::RATE_PAIRS.iter().any(|pair| pair.contains(&first) && pair.contains(m)))
            };
            Some(CustomColumn(first, second))
        })
    }
    /// 侧边停靠时，同组且相邻的速率合用一格，其余指标各占一格。
    pub(crate) fn side_height(self, mask: u16, order: &[Metric]) -> f32 {
        match self {
            Self::Custom => Self::custom_side_rows(mask, order).count() as f32 * 23.,
            Self::Gauges => 60.,
            Self::Dashboard => 128.,
            Self::Cores | Self::Pulse => 46.,
            Self::Network => 34.,
        }
    }
    pub(crate) const ALL: [Self; 6] = [Self::Custom, Self::Gauges, Self::Cores, Self::Pulse, Self::Network, Self::Dashboard];
    pub(crate) fn width(self, mask: u16, order: &[Metric]) -> f32 {
        match self {
            Self::Custom => Self::custom_columns(mask, order).map(|column| column.width()).sum(),
            Self::Gauges => 97.,
            Self::Pulse => 78.,
            Self::Cores => 104.,
            Self::Network => 88.,
            Self::Dashboard => 259.,
        }
    }
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Gauges => "gauges",
            Self::Pulse => "pulse",
            Self::Network => "network",
            Self::Dashboard => "dashboard",
            Self::Custom => "custom",
            Self::Cores => "cores",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Gauges => crate::tr!("双联环", "Usage rings"),
            Self::Pulse => crate::tr!("CPU 脉冲", "CPU history"),
            Self::Network => crate::tr!("上下行", "Network rates"),
            Self::Dashboard => crate::tr!("综合监测", "Dashboard"),
            Self::Custom => crate::tr!("自由搭配", "Custom"),
            Self::Cores => crate::tr!("核心点阵", "CPU cores"),
        }
    }
    /// 设置里样式卡片上的一句话概括。
    pub(crate) fn summary(self) -> &'static str {
        match self {
            Self::Gauges => crate::tr!("CPU、内存", "CPU and RAM"),
            Self::Pulse => crate::tr!("占用率与负载曲线", "Usage and load history"),
            Self::Network => crate::tr!("上传与下载速度", "Upload and download"),
            Self::Dashboard => crate::tr!("负载、网速与磁盘", "CPU, network, and disk"),
            Self::Custom => crate::tr!("自选指标和顺序", "Choose and order metrics"),
            Self::Cores => crate::tr!("每个逻辑处理器一列灯", "A bar per logical CPU"),
        }
    }
    pub(crate) fn parse(key: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.key() == key).unwrap_or_default()
    }
}
/// 展开页：总览，以及四类硬件各自的详情页。
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    #[default]
    Overview,
    Cpu,
    Memory,
    Disk,
    Network,
}
impl View {
    pub(crate) const ALL: [Self; 5] = [Self::Overview, Self::Cpu, Self::Memory, Self::Disk, Self::Network];
    /// 详情页（页签条里的四项）。
    pub(crate) const DETAILS: [Self; 4] = [Self::Cpu, Self::Memory, Self::Disk, Self::Network];
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Network => "network",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Overview => crate::tr!("总览", "Overview"),
            Self::Cpu => "CPU",
            Self::Memory => crate::tr!("内存", "RAM"),
            Self::Disk => crate::tr!("磁盘", "Disk"),
            Self::Network => crate::tr!("网络", "Network"),
        }
    }
    /// 旧版的「趋势 / 明细」等未知取值都回到总览。
    pub(crate) fn parse(key: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.key() == key).unwrap_or_default()
    }
}

/// 排行榜按名称合计，结束进程时必须再定位到具体实例。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Process {
    /// 系统采样的原始映像名，保留扩展名及其大小写。
    pub name: String,
    pub system_title: Option<&'static str>,
    pub cpu: f32,
    pub memory: u64,
    #[cfg(target_os = "macos")]
    pub instances: std::sync::Arc<[process::Instance]>,
    pub presentation: ProcessPresentation,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ProcessPresentation {
    pub description: Option<std::sync::Arc<str>>,
    pub path: Option<std::sync::Arc<str>>,
    /// 程序图标（32 px），取不到时为空，界面画首字母。
    pub icon: Option<std::sync::Arc<eframe::egui::ColorImage>>,
}

impl Process {
    pub(crate) fn display_name(&self) -> &str {
        self.system_title.or(self.presentation.description.as_deref()).unwrap_or_else(|| self.executable_name())
    }

    pub(crate) fn executable_name(&self) -> &str {
        &self.name
    }
}
#[cfg(test)]
#[test]
fn performance_program_name_preserves_sampled_filename_without_metadata() {
    for (image, title) in [("Mixed.CaSe", "Mixed.CaSe"), ("System", "System"), ("Memory Compression", "Memory Compression"), ("工具", "工具")] {
        let program = Process { name: image.into(), ..Default::default() };
        assert_eq!(program.display_name(), title);
        assert_eq!(program.executable_name(), image);
    }
}

/// 一个本地固定磁盘分区的容量。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Volume {
    pub name: String,
    pub used: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Reading {
    pub cpu: Option<f32>,
    pub memory: Option<(u64, u64)>,
    pub network: [Option<f32>; 2],
    pub disk: [Option<f32>; 2],
    /// 处理器时间里内核态所占的百分比（相对全部逻辑处理器）。
    pub cpu_kernel: Option<f32>,
    /// 每个逻辑处理器的占用率。
    pub cores: Vec<f32>,
    /// 内存构成：系统缓存与内核常驻（非分页池）字节数。
    pub memory_cache: Option<u64>,
    pub memory_kernel: Option<u64>,
    /// 真正空着的内存（空闲 + 已清零页）。可用 = 备用缓存 + 它。
    pub memory_free: Option<u64>,
    /// 网卡启用以来的累计收发字节。
    pub net_total: Option<[u64; 2]>,
    /// 展开页打开时才统计的程序排行。
    pub by_cpu: Vec<Process>,
    pub by_memory: Vec<Process>,
    pub volumes: Vec<Volume>,
}
/// 详情列表最多列几名程序：总览只看前四，CPU、内存详情可以滚动看完这些。
pub(crate) const LIST_LEN: usize = 10;

impl Reading {
    /// 程序排行、内存构成和分区只在展开页显示时才统计。岛收起后、或刚展开还没算出新一轮时，
    /// 沿用上一次的结果，展开时列表直接就在，下一秒再换成新的，不会每次从空白加载。
    pub fn keep_lists(&mut self, previous: Reading) {
        if self.by_memory.is_empty() {
            self.by_memory = previous.by_memory;
            self.by_cpu = previous.by_cpu;
            self.memory_cache = self.memory_cache.or(previous.memory_cache);
            self.memory_kernel = self.memory_kernel.or(previous.memory_kernel);
            if self.volumes.is_empty() {
                self.volumes = previous.volumes;
            }
        } else if self.by_cpu.is_empty() {
            // 刚开始统计的第一秒只有内存，CPU要两次采样才算得出。
            self.by_cpu = previous.by_cpu;
        }
    }

    pub fn ram(&self) -> Option<f32> {
        self.memory
            .filter(|&(_, total)| total > 0)
            .map(|(used, total)| 100. * used as f32 / total as f32)
    }
}

/// 一次「释放内存」的结果：岛仔分配器归还的字节数、整机可用内存的变化、以及各应用释放的量。
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MemoryReleaseReport {
    pub(crate) allocator_bytes: usize,
    pub(crate) system_freed: u64,
    pub(crate) apps: Vec<(String, u64)>,
}

#[cfg(target_os = "macos")]
pub(crate) struct MemoryRelease {
    pub(crate) result: std::sync::mpsc::Receiver<MemoryReleaseReport>,
    pub(crate) before: Option<usize>,
    pub(crate) cleared: usize,
}

#[derive(Default)]
pub(crate) struct Monitor {
    /// 交互测试使用自己的进程表，不连接本机实时排行榜。
    #[cfg(test)]
    pub(crate) fixed_readings: bool,
    pub latest: Reading,
    pub history: VecDeque<(Instant, Reading)>,
    /// 岛内正在看的页面；切到别的页面或点常驻指标时清空，下次展开回到设置里选的页面。
    pub view: Option<View>,
    /// 最近看过的详情页，退回总览的过渡里继续画它。
    pub last_detail: View,
    /// CPU、内存详情的程序列表滚过了几名；`list_view` 记着是哪一页的，换页时回到顶部。
    pub list_first: usize,
    pub list_view: View,
    #[cfg(target_os = "macos")]
    worker: Option<MacWorker>,
    #[cfg(target_os = "macos")]
    pub(crate) release: Option<MemoryRelease>,
    #[cfg(target_os = "macos")]
    pub(crate) process_prompt: Option<process::Prompt>,
}

/// macOS 的后台采样线程：每秒采一轮，界面可见时才请求重绘。
#[cfg(target_os = "macos")]
struct MacWorker {
    stop: std::sync::mpsc::Sender<()>,
    visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
    detail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    samples: std::sync::Arc<std::sync::Mutex<VecDeque<(Instant, Reading)>>>,
}

#[cfg(target_os = "macos")]
impl MacWorker {
    fn start(ctx: egui::Context, visible: bool, initial_detail: bool) -> Self {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc, Mutex,
        };
        let (stop, stopped) = mpsc::channel();
        let samples = Arc::new(Mutex::new(VecDeque::with_capacity(60)));
        let output = Arc::clone(&samples);
        let visible = Arc::new(AtomicBool::new(visible));
        let repaint = Arc::clone(&visible);
        let detail = Arc::new(AtomicBool::new(initial_detail));
        let wants_detail = Arc::clone(&detail);
        std::thread::Builder::new()
            .name("daozai-performance".into())
            .spawn(move || {
                let mut sampler = macos::Sampler::default();
                loop {
                    let at = Instant::now();
                    let reading = sampler.read_requested(
                        at,
                        wants_detail.load(Ordering::Relaxed),
                    );
                    {
                        let mut queue = output.lock().unwrap();
                        if queue.len() == 60 {
                            queue.pop_front();
                        }
                        queue.push_back((at, reading));
                    }
                    if repaint.load(Ordering::Relaxed) {
                        ctx.request_repaint();
                    }
                    let wait = Duration::from_secs(1).saturating_sub(at.elapsed());
                    if !matches!(stopped.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Timeout)) {
                        break;
                    }
                }
            })
            .ok();
        Self { stop, visible, detail, samples }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacWorker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

impl Monitor {
    #[cfg(target_os = "macos")]
    pub(crate) fn release_memory(&mut self, ctx: &egui::Context, before: Option<usize>, cleared: usize) -> std::io::Result<()> {
        if self.release.is_some() { return Ok(()); }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new().name("daozai-memory".into()).spawn(move || {
            // 等待当前帧提交，避免在旧纹理仍被绘制时统计。主线程照常响应。
            std::thread::sleep(Duration::from_millis(250));
            let _ = tx.send(macos::release_memory());
            ctx.request_repaint();
        })?;
        self.release = Some(MemoryRelease { result: rx, before, cleared });
        Ok(())
    }

    pub fn tick(&mut self, enabled: bool, visible: bool, detail: bool, ctx: &egui::Context) {
        #[cfg(test)]
        if self.fixed_readings { return; }
        #[cfg(target_os = "macos")]
        {
            if !enabled {
                self.worker = None;
                self.latest = Reading::default();
                self.history.clear();
                return;
            }
            let worker = self.worker.get_or_insert_with(|| MacWorker::start(ctx.clone(), visible, detail));
            worker.visible.store(visible, std::sync::atomic::Ordering::Relaxed);
            worker.detail.store(detail, std::sync::atomic::Ordering::Relaxed);
            // 点击期间保留按下时显示的排行。后台仍持续采样，下一帧再消费排队的读数。
            if detail && ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                return;
            }
            let now = Instant::now();
            let mut queue = worker.samples.lock().unwrap();
            let Some((_, last)) = queue.back().cloned() else {
                return;
            };
            let previous = std::mem::replace(&mut self.latest, last);
            self.latest.keep_lists(previous);
            // 趋势只用数字，避免为每秒的历史曲线留存整份进程排行、图标和磁盘列表。
            self.history.extend(queue.drain(..).map(|(at, mut sample)| {
                sample.by_cpu = Vec::new();
                sample.by_memory = Vec::new();
                sample.volumes = Vec::new();
                (at, sample)
            }));
            drop(queue);
            while self
                .history
                .front()
                .is_some_and(|(at, _)| self.history.len() > 60 || now.duration_since(*at) >= Duration::from_secs(60))
            {
                self.history.pop_front();
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (enabled, visible, detail, ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_readings_keep_the_last_program_lists() {
        let program = |name: &str| Process { name: name.into(), cpu: 1., memory: 1, ..Default::default() };
        let open = Reading { by_cpu: vec![program("a")], by_memory: vec![program("b")], memory_cache: Some(5), ..Default::default() };
        let mut collapsed = Reading::default();
        collapsed.keep_lists(open.clone());
        assert_eq!((collapsed.by_cpu.clone(), collapsed.by_memory.clone(), collapsed.memory_cache), (open.by_cpu.clone(), open.by_memory.clone(), Some(5)));
        let mut warming = Reading { by_memory: vec![program("c")], ..Default::default() };
        warming.keep_lists(open.clone());
        assert_eq!((warming.by_memory[0].name.as_str(), warming.by_cpu.clone()), ("c", open.by_cpu.clone()));
        let mut fresh = Reading { by_memory: vec![program("c")], by_cpu: vec![program("d")], ..Default::default() };
        fresh.keep_lists(open);
        assert_eq!(fresh.by_cpu[0].name, "d");
    }
}
