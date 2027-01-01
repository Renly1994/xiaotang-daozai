//! 通过已连接的官方 CLI 获取额度，复用岛仔的 AI 额度面板。
use std::path::{Path, PathBuf};

#[cfg(test)]
mod parse;

pub(crate) const INSTALL_URL: &str = "https://antigravity.google/docs/getting-started?tab=cli";
pub(crate) const CLI_MISSING: &str = "请先安装 Antigravity CLI";
pub(crate) const CLI_OLD: &str = "请更新 Antigravity CLI 后再连接";
pub(crate) const CLI_UNTRUSTED: &str = "无法验证 Antigravity CLI 的 Google 签名，请从官网重新安装";
pub(crate) const LOGIN_REQUIRED: &str = "请在 Antigravity CLI 中登录";
pub(crate) const SLASH_DISABLED: &str = "请在 Antigravity CLI 启用斜杠命令后刷新";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    Workspace,
    WorkspaceDenied,
    Enterprise,
    Cloud,
    ApiKey,
}

impl Mode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace 暂无可读取额度",
            Self::WorkspaceDenied => "组织未开放访问",
            Self::Enterprise => crate::tr!("企业共享额度", "Shared enterprise quota"),
            Self::Cloud => "Google Cloud 按量计费",
            Self::ApiKey => "API Key 模式",
        }
    }

    pub(crate) fn url(self) -> Option<&'static str> {
        match self {
            Self::Workspace | Self::WorkspaceDenied => {
                Some("https://antigravity.google/docs/workspace")
            }
            Self::Enterprise => Some("https://console.cloud.google.com/gemini-enterprise"),
            Self::Cloud => Some("https://console.cloud.google.com/billing"),
            Self::ApiKey => Some("https://aistudio.google.com/usage"),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UsageGroup {
    pub id: Option<String>,
    pub name: Option<String>,
    pub windows: Vec<UsageWindow>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    pub seconds: Option<i64>,
    pub reset: Option<i64>,
    pub remaining_pct: Option<f32>,
    pub remaining_amount: Option<f64>,
    pub disabled: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Details {
    pub credits: Option<f64>,
    #[serde(default)]
    pub credits_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<UsageGroup>,
    pub mode: Option<Mode>,
}

pub(super) fn discover() -> Option<PathBuf> {
    None
}

pub(super) fn fetch(source: &Path) -> Result<super::Snapshot, (String, u64)> {
    {
        let _ = source;
        Err((CLI_MISSING.into(), 0))
    }
}
