//! 滴答同步映射表与持久化（`%APPDATA%\Daozai\dida_sync.json`）。
//! 由同步工作线程独占读写；落盘沿用 `model::atomic_write` 原子替换。

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 一条「本地待办 ↔ 滴答任务」的映射。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Entry {
    /// 滴答任务 id；本地新建尚未上传成功时为空（pending 重试）。
    pub task_id: String,
    /// 所属滴答清单 projectId（跨清单移动时只更新它）。
    pub project_id: String,
    /// 最近一次成功同步进滴答的本地修改时间（Unix 秒，两侧修改时间之一）。
    pub local_modified: i64,
    /// 最近一次观察到的滴答侧 modifiedTime（Unix 秒）。
    pub remote_modified: i64,
    /// 最近一次成功同步时间（Unix 秒）。
    pub last_synced: i64,
    /// 新建 POST 未成功（限流/网络），下周期重试；成功才写入 taskId。
    #[serde(default)]
    pub pending: bool,
    /// 「待确认消失」已持续周期数；0 = 无待确认。持久化，重启后续算。
    #[serde(default)]
    pub disappear_cycle: u32,
    /// 用户删除后 DELETE 尚未被远端确认；每轮开头重发，成功后条目一并清除。
    #[serde(default)]
    pub pending_delete: bool,
    /// 仅内存态：本轮 pull 已用远端内容覆盖该条，但 UI 的 items 快照要到回合结束
    /// 才刷新。push 见到该标记必须跳过，否则会把上一版本地内容又推回远端。
    /// 不参与序列化，每轮开头统一清零。
    #[serde(skip)]
    pub pulled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Mapping {
    pub map: HashMap<u64, Entry>,
    pub projects: Vec<Project>,
    pub last_sync: String,
    /// 收件箱 projectId（形如 `inbox{userId}`）：GET /project 不返回收件箱，
    /// 当轮推导成功后持久化，后续轮次优先使用。
    #[serde(default)]
    pub inbox_id: String,
    /// 已拆线的滴答 taskId：重复任务与本地已勾选完成的任务。
    /// 持久化保存，永久跳过旧镜像回流。
    #[serde(default)]
    pub detached: HashSet<String>,
}

impl Mapping {
    pub fn load() -> Self {
        let path = crate::model::config_dir().join("dida_sync.json");
        std::fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    /// 落盘失败返回可提示的错误文本。
    pub fn save(&self) -> Result<(), String> {
        let path = crate::model::config_dir().join("dida_sync.json");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| crate::tr!("同步映射表写入失败", "Failed to save the sync mapping").to_string())?;
        }
        let raw = serde_json::to_vec(self).map_err(|_| crate::tr!("同步映射表写入失败", "Failed to save the sync mapping").to_string())?;
        crate::model::atomic_write(&path, &raw).map_err(|_| crate::tr!("同步映射表写入失败", "Failed to save the sync mapping").to_string())
    }
}