//! 剪贴板记录：最近复制或手动拖入的文字，在置物架页的「剪贴板」里查看、再次复制、固定和置顶。
//!
//! - 只记文字；图片和文件不记录。
//! - 最近记录与固定条目都保存在本机 `clipboard.json`。
//! - 密码管理器、临时数据和从历史再次复制的文字均跳过。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 未固定条目的上限；固定的不占这个名额。
pub const MAX_RECENT: usize = 30;
/// 单条最长字符数，超过的不记录（大段日志、整份文件内容）。
pub const MAX_CHARS: usize = 20_000;
pub const MAX_PINNED: usize = 20;
pub(crate) const DRAG_TEXT_MIME: &str = "text/plain";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TextError { Empty, TooLong, Secret, Save }

fn validate(text: &str) -> Result<(), TextError> {
    if text.chars().nth(MAX_CHARS).is_some() { return Err(TextError::TooLong); }
    if text.trim().is_empty() { return Err(TextError::Empty); }
    if text.trim().strip_prefix("sk-").is_some_and(|key| {
        key.len() >= 24 && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }) { return Err(TextError::Secret); }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub text: String,
    /// 本地时间 `HH:MM`。
    pub at: String,
    pub pinned: bool,
    /// 关闭自动记录时只展示用户主动投放过的文字。
    pub(crate) dropped: bool,
    /// 置顶条目按此值升序显示，0 表示最近置顶。
    pub(crate) top_order: Option<u64>,
}

#[derive(Debug, Default)]
pub struct History {
    pub items: Vec<Clip>,
    /// 每次变化 +1，界面据此判断是否需要重绘。
    pub version: u64,
    path: Option<std::path::PathBuf>,
}

impl History {
    /// 新内容放到最近复制的第一条，同样的文字保留原有固定和置顶状态。
    pub fn push(&mut self, text: &str, at: &str) -> bool {
        validate(text).is_ok() && self.insert(text, at, false)
    }

    /// 手动拖入不依赖监听开关，也不向系统剪贴板写入内容。
    pub(crate) fn drop_text(&mut self, text: &str, at: &str) -> Result<(), TextError> {
        validate(text)?;
        if self.items.first().is_some_and(|c| c.text == text && c.dropped) {
            return Ok(());
        }
        // 如果保存失败，恢复原列表，避免挤走旧记录或显示保存成功。
        let original = self.items.clone();
        let version = self.version;
        if !self.insert(text, at, true) {
            self.items = original;
            self.version = version;
            return Err(TextError::Save);
        }
        Ok(())
    }

    fn insert(&mut self, text: &str, at: &str, dropped: bool) -> bool {
        let item = match self.position(text) {
            Some(0) if !dropped => return false,
            Some(i) => {
                let mut item = self.items.remove(i);
                item.at = at.to_string();
                item.dropped |= dropped;
                item
            }
            None => Clip { text: text.to_string(), at: at.to_string(), pinned: false, dropped, top_order: None },
        };
        self.items.insert(0, item);
        let mut recent = 0;
        self.items.retain(|c| c.pinned || { recent += 1; recent <= MAX_RECENT });
        self.changed()
    }

    /// 完整文字是去重键。界面在持锁时按此键定位要操作的记录。
    pub(crate) fn position(&self, text: &str) -> Option<usize> {
        self.items.iter().position(|clip| clip.text == text)
    }

    pub(crate) fn visible_count(&self, include_copied: bool) -> usize {
        self.items.iter().filter(|item| include_copied || item.dropped).count()
    }

    pub(crate) fn display_items(&self, include_copied: bool) -> Vec<Clip> {
        let mut items: Vec<_> = self.items.iter().filter(|item| include_copied || item.dropped).cloned().collect();
        // 稳定排序，保留所有未置顶条目的最近复制顺序。
        items.sort_by_key(|clip| (clip.top_order.is_none(), clip.top_order));
        items
    }

    /// 显示顺序下的条目索引，不克隆文本。
    /// 界面每帧只需要渲染窗口内的几行，先取索引再按需克隆，避免每帧拷贝全部历史。
    pub(crate) fn display_order(&self, include_copied: bool) -> Vec<usize> {
        let mut order: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| include_copied || item.dropped)
            .map(|(index, _)| index)
            .collect();
        // 稳定排序，保留所有未置顶条目的最近复制顺序。
        order.sort_by_key(|&index| (self.items[index].top_order.is_none(), self.items[index].top_order));
        order
    }

    /// 显示顺序下第 `first` 行起的 `rows` 行，只克隆这一小段。
    pub(crate) fn display_window(&self, include_copied: bool, first: usize, rows: usize) -> Vec<Clip> {
        self.display_order(include_copied)
            .into_iter()
            .skip(first)
            .take(rows)
            .map(|index| self.items[index].clone())
            .collect()
    }

    pub(crate) fn toggle_top(&mut self, text: &str) -> Option<bool> {
        let index = self.position(text)?;
        let topped = self.items[index].top_order.take().is_none();
        if topped {
            for order in self.items.iter_mut().filter_map(|clip| clip.top_order.as_mut()) {
                *order = order.saturating_add(1);
            }
            self.items[index].top_order = Some(0);
        }
        self.changed();
        Some(topped)
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
            self.changed();
        }
    }

    /// 清空未固定的条目，固定的保留。
    pub fn clear_recent(&mut self) {
        self.clear_visible_recent(true);
    }

    pub(crate) fn clear_visible_recent(&mut self, include_copied: bool) {
        self.items.retain(|c| c.pinned || (!include_copied && !c.dropped));
        self.changed();
    }

    pub fn toggle_pin(&mut self, index: usize) -> bool {
        let pinned_count = self.items.iter().filter(|c| c.pinned).count();
        let Some(item) = self.items.get_mut(index) else { return false; };
        if !item.pinned && pinned_count >= MAX_PINNED { return false; }
        item.pinned = !item.pinned;
        self.changed();
        true
    }

    fn to_json(&self) -> Vec<u8> {
        let rows: Vec<_> = self.items.iter().map(|c| serde_json::json!({
            "pinned": c.pinned, "text": c.text, "at": c.at, "top_order": c.top_order, "dropped": c.dropped,
        })).collect();
        serde_json::to_vec(&rows).unwrap_or_default()
    }

    pub fn from_json(raw: &[u8]) -> Self {
        let rows: Vec<serde_json::Value> = serde_json::from_slice(raw).unwrap_or_default();
        let items = rows.iter().filter_map(|row| Some(Clip {
            text: row.get("text")?.as_str()?.to_string(),
            at: row.get("at").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            pinned: row.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true),
            dropped: row.get("dropped").and_then(|v| v.as_bool()).unwrap_or(false),
            top_order: row.get("top_order").and_then(|v| v.as_u64()),
        })).filter(|c| !c.text.is_empty()).take(MAX_PINNED + MAX_RECENT).collect();
        Self { items, ..Self::default() }
    }

    fn path() -> std::path::PathBuf { crate::model::config_dir().join("clipboard.json") }

    pub fn load() -> Self {
        Self::load_from(Self::path())
    }

    fn load_from(path: std::path::PathBuf) -> Self {
        let mut history = std::fs::read(&path).map(|raw| Self::from_json(&raw)).unwrap_or_default();
        history.path = Some(path);
        history
    }

    fn changed(&mut self) -> bool {
        self.version += 1;
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            return crate::model::atomic_write(path, &self.to_json()).is_ok();
        }
        true
    }
}

/// 界面与监听线程共用。
#[derive(Clone)]
pub struct Shared {
    pub history: Arc<Mutex<History>>,
    pub enabled: Arc<AtomicBool>,
}

impl Shared {
    pub fn new(enabled: bool) -> Self {
        Self { history: Arc::new(Mutex::new(History::load())), enabled: Arc::new(AtomicBool::new(enabled)) }
    }
    pub fn set_enabled(&self, on: bool) { self.enabled.store(on, Ordering::Relaxed); }
    pub fn is_enabled(&self) -> bool { self.enabled.load(Ordering::Relaxed) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, History> {
        self.history.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn record(&self, text: &str) -> bool {
        if !self.is_enabled() { return false; }
        let at = chrono::Local::now().format("%H:%M").to_string();
        self.lock().push(text, &at)
    }
}

impl Default for Shared {
    fn default() -> Self { Self::new(true) }
}

/// 列表里的一行预览：换行与连续空白压成一个空格。
pub fn preview(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(target_os = "macos")]
pub use crate::macos::clipboard::{copy_code, copy_history, watch, Watcher};

#[cfg(not(target_os = "macos"))]
pub struct Watcher;

#[cfg(not(target_os = "macos"))]
pub fn watch(_shared: Shared, _repaint: impl Fn() + Send + 'static) -> Option<Watcher> { None }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_text_is_explicit_private_and_preserves_existing_history() {
        let mut h = History::from_json(br#"[{"text":"old","pinned":false}]"#);
        assert_eq!(h.visible_count(false), 0);
        for (value, error) in [
            ("   ".to_owned(), TextError::Empty),
            ("界".repeat(MAX_CHARS + 1), TextError::TooLong),
            (format!("sk-{}", "a".repeat(28)), TextError::Secret),
        ] {
            assert_eq!(h.drop_text(&value, "12:55"), Err(error));
        }
        assert_eq!(h.items.len(), 1);
        h.drop_text("one", "12:56").unwrap();
        assert!(h.toggle_pin(0));
        h.drop_text("two", "12:57").unwrap();
        h.drop_text("one", "12:58").unwrap();
        let mut reopened = History::from_json(&h.to_json());
        assert_eq!(reopened.visible_count(false), 2);
        assert!(reopened.display_items(false)[0].pinned);
        reopened.clear_visible_recent(false);
        assert_eq!(reopened.visible_count(false), 1);
        assert_eq!(reopened.visible_count(true), 2);
        assert!(reopened.position("old").is_some());
    }

    #[test]
    fn dropped_text_save_failure_does_not_replace_history() {
        let mut h = History::default();
        h.push("keep", "12:00");
        h.path = Some(std::env::temp_dir().join("not-a-file\0"));
        assert_eq!(h.drop_text("unsaved", "12:03"), Err(TextError::Save));
        assert_eq!(h.items.len(), 1);
        assert_eq!(h.items[0].text, "keep");
    }

    #[test]
    fn clipboard_skips_likely_api_keys_without_losing_normal_text() {
        let mut h = History::default();
        let key = format!("sk-{}", "a1".repeat(16));
        assert!(!h.push(&format!(" {key}\n"), "10:00"));
        assert!(!h.push(&format!("sk-proj-{}", "Ab_c-d".repeat(16)), "10:00"));
        assert!(h.items.is_empty() && h.version==0);
        assert!(h.push("sk-123", "10:00"));
        assert!(h.push("sk-开头的文本不会被忽略", "10:01"));
    }

    #[test]
    fn history_dedupes_caps_and_keeps_pins() {
        let mut h = History::default();
        assert!(!h.push("   \n", "09:00"), "空白不记录");
        assert!(h.push("a", "09:00") && h.push("b", "09:01"));
        assert!(!h.push("b", "09:02"), "与最新一条相同不重复记录");
        assert!(h.push("a", "09:03"));
        assert_eq!(h.items.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(h.items[0].at, "09:03");
        h.items[1].pinned = true; // b
        assert_eq!(h.toggle_top("a"), Some(true));
        assert_eq!(h.toggle_top("b"), Some(true));
        for i in 0..(MAX_RECENT + 5) { h.push(&format!("n{i}"), "10:00"); }
        assert_eq!(h.items.iter().filter(|c| !c.pinned).count(), MAX_RECENT);
        assert_eq!(h.toggle_top("a"), None, "仅置顶的仍受最近历史上限约束");
        let first = &h.display_items(true)[0];
        assert!(first.text == "b" && first.pinned && first.top_order.is_some(), "固定的不会被挤掉");
        h.clear_recent();
        assert_eq!(h.items.len(), 1);
        assert!(!h.push(&"x".repeat(MAX_CHARS + 1), "10:00"), "超长内容不记录");
    }

    #[test]
    fn reopening_restores_history_and_respects_manual_cleanup() {
        let path = std::env::temp_dir().join(format!("daozai-clip-{}.json", std::process::id()));
        std::fs::write(&path, br#"[{"text":"old","at":"08:00"}]"#).unwrap();
        let mut history = History::load_from(path.clone());
        assert!(history.items[0].pinned);
        assert_eq!(history.items[0].top_order, None, "旧固定记录升级后默认不置顶");
        history.push("临时置顶", "09:00");
        history.push("删除", "09:01");
        assert_eq!(history.toggle_top("old"), Some(true));
        assert_eq!(history.toggle_top("临时置顶"), Some(true));
        history.remove(0);
        let mut reopened = History::load_from(path.clone());
        assert_eq!(reopened.items, history.items);
        assert_eq!(reopened.display_items(true)[0].text, "临时置顶");
        assert_eq!(reopened.display_items(true)[1].text, "old");
        reopened.clear_recent();
        let final_history = History::load_from(path.clone());
        assert_eq!(final_history.items.len(), 1);
        assert_eq!(final_history.items[0].text, "old");
        assert!(final_history.items[0].top_order.is_some());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn clipboard_top_uses_record_identity_and_preserves_copy_order() {
        let mut history = History::default();
        for text in ["a", "b", "c"] {
            history.push(text, "09:00");
        }
        let selected = history.display_items(true)[1].text.clone();
        history.push("d", "09:00");
        assert_eq!(history.toggle_top(&selected), Some(true));
        assert_eq!(history.toggle_top("a"), Some(true));
        let visible = |history: &History| {
            history.display_items(true).into_iter().map(|clip| clip.text).collect::<Vec<_>>()
        };
        assert_eq!(visible(&history), ["a", "b", "d", "c"]);
        assert!(history.push("b", "09:01"));
        assert_eq!(history.items[0].text, "b");
        assert_eq!(history.items[0].at, "09:01");
        assert_eq!(visible(&history), ["a", "b", "d", "c"]);
        assert_eq!(history.toggle_top("a"), Some(false));
        assert_eq!(visible(&history), ["b", "d", "c", "a"]);
        assert_eq!(history.toggle_top("b"), Some(false));
        assert_eq!(visible(&history), ["b", "d", "c", "a"]);
    }

    #[test]
    fn pinned_round_trip_and_preview() {
        let mut h = History::default();
        h.push("第一行\n第二行  末尾", "08:00");
        h.push("临时", "08:01");
        h.items[1].pinned = true;
        let back = History::from_json(&h.to_json());
        assert_eq!(back.items, h.items);
        assert_eq!(preview(&back.items[1].text), "第一行 第二行 末尾");
        assert!(History::from_json(b"not json").items.is_empty());
    }
}
