//! macOS 平台层：窗口、菜单栏、系统数据、媒体、剪贴板与对话框。
//!
//! 与 Windows 的 `native` / `tray` / `system` / `smtc` 对应，供外壳 `main.rs` 调用。

pub mod clipboard;
pub mod dialog;
pub mod drag;
pub mod drop_target;
pub mod media;
pub mod system;
pub mod tray;
pub mod window;
