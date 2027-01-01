//! macOS 的系统对话框与通知：文件选择和提示音。

use std::path::PathBuf;

use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
use objc2_foundation::{MainThreadMarker, NSString};

fn mtm() -> MainThreadMarker {
    // SAFETY: 对话框只在主线程（eframe 的 update）里打开。
    unsafe { MainThreadMarker::new_unchecked() }
}

/// 弹出系统文件选择框，返回选中的路径。
pub fn pick_files(multiple: bool) -> Result<Vec<PathBuf>, String> {
    let mtm = mtm();
    // SAFETY: 面板由 AppKit 管理；`runModal` 期间主线程被占用，返回后读取选中的 URL。
    let panel = unsafe { NSOpenPanel::openPanel(mtm) };
    unsafe {
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(true);
        panel.setAllowsMultipleSelection(multiple);
        panel.setResolvesAliases(true);
    }
    let response = unsafe { panel.runModal() };
    if response != NSModalResponseOK {
        return Ok(Vec::new());
    }
    let urls = unsafe { panel.URLs() };
    let mut out = Vec::new();
    for url in urls.iter() {
        if let Some(path) = unsafe { url.path() } {
            out.push(PathBuf::from(path.to_string()));
        }
    }
    Ok(out)
}

/// 弹出应用选择面板（将 `.app` 包视作可直接选择的应用条目）。
pub fn pick_app() -> Result<Option<PathBuf>, String> {
    let mtm = mtm();
    let panel = unsafe { NSOpenPanel::openPanel(mtm) };
    unsafe {
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setTreatsFilePackagesAsDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setResolvesAliases(true);
        let apps = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str("/Applications"));
        panel.setDirectoryURL(Some(&apps));
    }
    let response = unsafe { panel.runModal() };
    if response != NSModalResponseOK {
        return Ok(None);
    }
    let urls = unsafe { panel.URLs() };
    Ok(urls.iter().next().and_then(|url| unsafe { url.path() }.map(|p| PathBuf::from(p.to_string()))))
}

/// 把文字交给系统通知中心。
pub fn notify(title: &str, body: &str) {
    let script = format!(
        "display notification {} with title {}",
        applescript_string(body),
        applescript_string(title)
    );
    let _ = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .spawn();
}

/// 播放系统提示音。
pub fn play_sound(name: &str) {
    let path = format!("/System/Library/Sounds/{name}.aiff");
    if std::path::Path::new(&path).exists() {
        let _ = std::process::Command::new("/usr/bin/afplay").arg(path).spawn();
    }
}

/// 把文字转成 AppleScript 字符串字面量。
pub fn applescript_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 供 `NSURL` 使用的路径字符串。
#[allow(dead_code)]
pub fn path_string(path: &std::path::Path) -> objc2::rc::Retained<NSString> {
    NSString::from_str(&path.to_string_lossy())
}
