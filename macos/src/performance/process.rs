//! 同名进程只在排行榜中合计。确认面板持有打开时的快照，绝不按名称或当前名次发送信号。
use super::{Process, View};
use std::path::Path;
use std::sync::Arc;

pub(super) type StartTime = (u64, u64);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Instance {
    pub pid: i32,
    pub cpu: f32,
    pub memory: u64,
    started: Option<StartTime>,
    executable: Option<Arc<str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitError {
    Protected,
    Changed,
    Denied,
}

fn protected(name: &str, path: &Path) -> bool {
    !path.is_absolute()
        || ["/System/Library", "/usr/libexec", "/usr/lib", "/usr/sbin", "/sbin", "/Library/Apple"]
            .iter().any(|dir| path.starts_with(dir))
        || matches!(name, "kernel_task" | "launchd" | "WindowServer" | "loginwindow" | "Finder"
            | "Dock" | "SystemUIServer" | "ControlCenter" | "NotificationCenter" | "daozai")
}

fn start_time(pid: i32) -> Result<StartTime, ExitError> {
    if pid <= 1 || pid as u32 == std::process::id() {
        return Err(ExitError::Protected);
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: 内核按 PROC_PIDTBSDINFO 写入固定结构，仅在完整返回时读取。
    let info = unsafe {
        if libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), len) != len {
            return Err(ExitError::Changed);
        }
        info.assume_init()
    };
    if info.pbi_pid != pid as u32 || info.pbi_start_tvsec == 0 {
        return Err(ExitError::Changed);
    }
    // SAFETY: 只查询本进程的用户 ID。拒绝特权程序和用户身份不一致的进程。
    let uid = unsafe { libc::getuid() };
    if uid == 0 || uid != unsafe { libc::geteuid() }
        || [info.pbi_uid, info.pbi_ruid, info.pbi_svuid].iter().any(|&id| id != uid) {
        return Err(ExitError::Protected);
    }
    Ok((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

fn executable_path(pid: i32) -> Result<Arc<str>, ExitError> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: 缓冲区与传入的长度一致，不读取缓冲区以外的字节。
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 || n as usize >= path.len() {
        return Err(ExitError::Changed);
    }
    let path = std::str::from_utf8(&path[..n as usize]).map_err(|_| ExitError::Changed)?;
    let executable = Path::new(path);
    let name = executable.file_name().and_then(|v| v.to_str()).ok_or(ExitError::Changed)?;
    if protected(name, executable) {
        return Err(ExitError::Protected);
    }
    Ok(path.into())
}

impl Instance {
    pub(super) fn reading(pid: i32, cpu: f32, memory: u64) -> Self {
        Self { pid, cpu, memory, started: start_time(pid).ok(), executable: None }
    }

    /// 只有进入任一榜单的当前用户进程才读取路径，两张榜共享结果。
    pub(super) fn resolve(&mut self) {
        if self.started.is_some() {
            self.executable = executable_path(self.pid).ok();
        }
    }

    #[cfg(test)]
    pub(crate) fn sample(pid: i32, cpu: f32, memory: u64) -> Self {
        let mut instance = Self::reading(pid, cpu, memory);
        instance.resolve();
        instance
    }

    pub(crate) fn path(&self) -> Option<&str> {
        self.executable.as_deref()
    }

    /// ps 的显示名可能是别名。确认时显示内核返回的真实文件名与路径。
    pub(crate) fn executable_name(&self) -> Option<&str> {
        Path::new(self.path()?).file_name()?.to_str()
    }

    pub(super) fn started(&self) -> Option<StartTime> {
        self.started
    }

    fn recheck(&self) -> Result<(), ExitError> {
        let expected = self.path().ok_or(ExitError::Protected)?;
        if &*executable_path(self.pid)? != expected || Some(start_time(self.pid)?) != self.started {
            return Err(ExitError::Changed);
        }
        Ok(())
    }

    fn request_exit(&self) -> Result<(), ExitError> {
        use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};
        self.recheck()?;
        // SAFETY: 在界面确认后才按单个 PID 查找应用。应用可自行弹出保存提示或取消退出。
        let app = unsafe { NSRunningApplication::runningApplicationWithProcessIdentifier(self.pid) };
        if let Some(app) = app {
            if unsafe { app.activationPolicy() } != NSApplicationActivationPolicy::Prohibited {
                self.recheck()?;
                // SAFETY: 保留的对象对应已确认的应用，拒绝退出时不再追加信号。
                return if unsafe { app.processIdentifier() == self.pid && app.terminate() } {
                    Ok(())
                } else {
                    Err(ExitError::Denied)
                };
            }
        }
        // 后台工作进程没有应用退出菜单。查找应用期间可能退出，紧邻系统调用再核验一次。
        self.recheck()?;
        // SAFETY: recheck 仅接受本用户、非特权、非系统、PID > 1 的单个进程。
        if unsafe { libc::kill(self.pid, libc::SIGTERM) } == 0 {
            Ok(())
        } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            Err(ExitError::Changed)
        } else {
            Err(ExitError::Denied)
        }
    }
}

pub(crate) struct Prompt {
    pub name: String,
    instances: Vec<Instance>,
    index: usize,
}

impl Prompt {
    pub(crate) fn new(program: &Process, by: View) -> Option<Self> {
        let mut instances = program.instances.to_vec();
        if instances.is_empty() || instances.iter().all(|p| p.path().is_none()) {
            return None;
        }
        instances.sort_by(|a, b| {
            let order = if by == View::Cpu { b.cpu.total_cmp(&a.cpu) } else { b.memory.cmp(&a.memory) };
            order.then(a.pid.cmp(&b.pid))
        });
        Some(Self { name: program.name.clone(), instances, index: 0 })
    }

    pub(crate) fn position(&self) -> usize {
        self.index + 1
    }

    pub(crate) fn cycle(&mut self, forward: bool) {
        let count = self.count();
        self.index = (self.index + if forward { 1 } else { count - 1 }) % count;
    }

    pub(crate) fn selected(&self) -> &Instance {
        &self.instances[self.index]
    }

    pub(crate) fn count(&self) -> usize {
        self.instances.len()
    }

    pub(crate) fn confirm(self) -> Result<(), ExitError> {
        self.selected().request_exit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn system_and_invalid_targets_are_read_only() {
        for pid in [-1, 0, 1, std::process::id() as i32] {
            assert_eq!(start_time(pid), Err(ExitError::Protected));
        }
        assert!(protected("WindowServer", Path::new("/Applications/WindowServer")));
        assert!(protected("agent", Path::new("/System/Library/Services/agent")));
        assert!(protected("foo", Path::new("/usr/libexec/foo")));
        assert!(!protected("My App", Path::new("/Applications/My App.app/Contents/MacOS/My App")));
    }

    #[test]
    fn confirmation_terminates_only_the_selected_fixture_and_rejects_identity_changes() {
        // 两个短时子进程，测试绝不从真实排行榜选择目标。
        let mut one = Command::new("/bin/sleep").arg("6").spawn().unwrap();
        let mut two = Command::new("/bin/sleep").arg("6").spawn().unwrap();
        let first = Instance::sample(one.id() as i32, 90., 100);
        let second = Instance::sample(two.id() as i32, 3., 300);
        assert!(first.path().is_some() && second.path().is_some());
        let program = Process { name: "sleep".into(), instances: vec![first.clone(), second].into(), ..Default::default() };
        let cpu = Prompt::new(&program, View::Cpu).unwrap();
        let ram = Prompt::new(&program, View::Memory).unwrap();
        assert_eq!(cpu.selected().pid, one.id() as i32);
        assert_eq!(ram.selected().pid, two.id() as i32);
        let protected = Instance::sample(1, 100., 500);
        let mixed = Process { name: "sleep".into(), instances: vec![first.clone(), protected].into(), ..Default::default() };
        let mut prompt = Prompt::new(&mixed, View::Cpu).unwrap();
        assert!(prompt.selected().path().is_none());
        prompt.cycle(false);
        assert_eq!(prompt.selected().pid, one.id() as i32);
        prompt.cycle(true);
        assert_eq!(prompt.confirm(), Err(ExitError::Protected));
        let mut stale = first.clone();
        stale.started.as_mut().unwrap().1 += 1;
        assert_eq!(stale.request_exit(), Err(ExitError::Changed));
        stale.executable = Some("/changed".into());
        stale.started = first.started();
        assert_eq!(stale.request_exit(), Err(ExitError::Changed));
        assert!(one.try_wait().unwrap().is_none());
        ram.confirm().unwrap();
        assert_eq!(two.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(one.try_wait().unwrap().is_none());
        assert_eq!(Prompt::new(&program, View::Memory).unwrap().confirm(), Err(ExitError::Changed));
        cpu.confirm().unwrap();
        assert_eq!(one.wait().unwrap().signal(), Some(libc::SIGTERM));
    }
}
