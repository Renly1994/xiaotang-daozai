//! 岛仔 macOS 桌面伙伴。
//!
//! - `app` / `pages`：与平台无关的界面与动效（外壳与录制器共用）
//! - `anim` / `paint` / `shape` / `theme`：弹簧、矢量绘制、面板轮廓、配色字体
//! - `model` / `lyrics` / `smtc` / `icons`：数据、歌词、系统媒体、文件图标
//! - `macos`：窗口、命中穿透、菜单栏与原生拖放

#[cfg(any(feature="sdk-js",feature="sdk-wasm"))]
#[path="../spike/mod.rs"]
pub mod sdk_spike;
pub mod display_layout;
pub mod rtl_text;
mod mail_privacy;
pub mod poll_clock;
pub mod clock_zone;
mod timezones;
pub mod follow_display;
pub mod resources;
pub mod anim;
pub mod oled_shift;
mod message_light;
mod settings_search_focus;
pub mod app;
pub mod messenger;
pub mod child_process;
mod settings_window;
pub mod bt;
mod bluetooth_ui;
pub mod calendar;
mod calendar_ui;
mod local_calendar;
mod lunar_calendar;
mod calendar_editor;
pub mod glass;
mod animated_skin;
pub mod skin_paint;
pub mod icons;
pub mod input;
pub mod lyrics;
#[cfg(feature="sdk-js")]
mod lyrics_style;
#[cfg(feature="sdk-js")]
pub(crate) mod music_bar;
pub mod mail;
pub mod mail_format;
mod mail_reader;
pub mod mail_manage;
mod mail_manage_ui;
pub mod clipboard;
pub mod side_dock;
mod task_picker;
pub mod model;
pub mod locale;
pub mod otp;
pub mod quota;
#[cfg(feature = "sdk-js")]
mod quota_plugin;
#[cfg(feature = "sdk-js")]
mod plugin_canvas;
#[cfg(feature = "sdk-js")]
mod plugin_canvas_ui;
#[cfg(feature = "sdk-js")]
mod plugin_setting_catalog;
#[cfg(feature = "sdk-js")]
mod plugin_status;
#[cfg(feature = "sdk-js")]
mod plugin_status_ui;
mod quota_ui;
pub mod weather;
mod weather_ui;
mod time_island;
mod weather_source_ui;
mod qweather;
mod pages;
mod shelf_tools;
mod music_launcher;
mod extras;
mod pet;
mod pet_expressions;
mod bar_layout;
pub mod performance;
mod performance_ui;
mod resident_settings;
mod resident_date;
mod focus_bar;
pub mod paint;
pub mod shape;
mod fluid;
pub mod smtc;
pub mod theme;
pub mod settings_theme;
mod updates;
mod supporters;

/// macOS 的平台层：窗口、菜单栏、系统数据、媒体、剪贴板与对话框。
#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(test)]
mod ui_tests;
#[cfg(test)]
#[path = "bin/daozai-record/raster.rs"]
mod preview_raster;
