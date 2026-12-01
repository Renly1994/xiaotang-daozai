//! 滴答清单 Open API 双向同步（接在待办模块，不是新的日历来源）。
//!
//! - 网络请求全部在后台工作线程（不进 UI `update()`），经 `std::sync::mpsc` 回传；
//! - 工作线程独占映射表 `Mapping`（dida_sync.json），UI 线程独占 `TodoList`；
//! - 双方通过 `Msg`（本地快照 / 用户删除 / API 口令）与 `Event`（状态 / 本地增删改指令）交换；
//! - 周期计数由工作线程维护，每个周期由 UI 在 20–30 秒节奏下发起 `Msg::Round`。

mod mapping;

pub use mapping::{Entry, Mapping, Project};

use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 国内版 Base；不要用 api.ticktick.com（数据不互通）。
const BASE: &str = "https://api.dida365.com/open/v1";
/// 凭据走 Windows 凭据管理器（复用 keyring crate）。
const SERVICE: &str = "Daozai.Dida";
/// 固定时区：不带 `timeZone:"Asia/Shanghai"` 会差 8 小时。
const OFFSET_SECONDS: i32 = 8 * 3600;
/// 限流：约 100 req/min/token（滚动 60 秒窗口）；留余量，接近上限时等窗口滑出。
const RATE_WINDOW: Duration = Duration::from_secs(60);
const RATE_SOFT_LIMIT: usize = 90;
/// 界面内刷新周期（每 20–30 秒一轮）。
pub const ROUND_INTERVAL: f64 = 25.0;
/// 本地变更后的立即同步防抖（秒）。
pub const DIRTY_DEBOUNCE: f64 = 5.0;

fn now_epoch() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn now_text() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------
// 凭据（keyring，Windows 凭据管理器）
// ---------------------------------------------------------------

fn token_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, "token").map_err(|_| crate::tr!("无法打开 Windows 凭据管理器", "Cannot open Windows Credential Manager").into())
}

pub fn load_token() -> Option<String> {
    token_entry().ok().and_then(|entry| entry.get_password().ok()).filter(|token| !token.trim().is_empty())
}

/// API 口令仅写入系统凭据管理器；不建 .env、不写明文。
fn save_token(token: &str) -> Result<(), String> {
    token_entry()?.set_password(token.trim()).map_err(|_| crate::tr!("无法保存 API 口令到凭据管理器", "Cannot save the API token to Credential Manager").into())
}

/// 断开时删除凭据；不存在视为已删除（幂等）。
fn delete_token() -> Result<(), String> {
    match token_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(crate::tr!("无法从凭据管理器删除 API 口令", "Cannot delete the API token from Credential Manager").into()),
    }
}

// ---------------------------------------------------------------
// 时间格式（2.3：`yyyy-MM-dd'T'HH:mm:ssZ`，固定 Asia/Shanghai）
// ---------------------------------------------------------------

pub(crate) fn due_from_remote(text: &str) -> Option<String> {
    use chrono::TimeZone;
    let parsed = chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%z").ok()
        .or_else(|| chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z").ok())?;
    let offset = chrono::FixedOffset::east_opt(OFFSET_SECONDS)?;
    Some(parsed.with_timezone(&offset).format("%Y-%m-%d %H:%M").to_string())
}

pub(crate) fn due_to_remote(text: &str) -> Option<String> {
    use chrono::TimeZone;
    let local = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").ok()?;
    let offset = chrono::FixedOffset::east_opt(OFFSET_SECONDS)?;
    offset.from_local_datetime(&local).single().map(|time| time.format("%Y-%m-%dT%H:%M:%S%z").to_string())
}

fn epoch_from_remote(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%z")
        .ok()
        .or_else(|| chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z").ok())
        .map(|time| time.timestamp())
}

/// 字段级合并（6.3）：只覆盖白名单 {text↔title, due↔dueDate}；
/// repeat / reminded / reminded_on / done_on 滴答不承载 → 本地保留、永不清空。
pub fn apply_remote_to_local(local: &mut crate::model::TodoItem, title: &str, due: &Option<String>) {
    local.text = title.to_string();
    local.due = due.clone();
}

// ---------------------------------------------------------------
// HTTP 客户端（复用 ureq + 直连优先代理回退，与 weather.rs 同款链路）
// ---------------------------------------------------------------

fn network_proxy() -> Option<String> {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
        .or_else(crate::quota::system_proxy)
}

fn agent_for(proxy: Option<&str>) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .timeout(Duration::from_secs(15))
        .timeout_connect(Duration::from_secs(10))
        .redirects(0);
    if let Some(proxy) = proxy.and_then(|value| ureq::Proxy::new(value).ok()) {
        builder = builder.proxy(proxy);
    }
    builder.build()
}

#[derive(Debug)]
enum ApiError {
    /// 401：整轮中止，不重试，提示重新生成口令。
    Unauthorized,
    /// 500 + exceed_query_limit：等满 60 秒再重试，不当成功空列表。
    RateLimit,
    /// 404：重新 GET /project 取 ID。
    NotFound,
    Status(u16),
    Network(String),
    Body(String),
}

fn read_json(response: ureq::Response) -> Result<Value, String> {
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut buf)
        .map_err(|_| crate::tr!("响应读取失败", "Failed to read the response").to_string())?;
    // complete / delete 等端点成功时可能返回 200 空 body（无 JSON 载荷），
    // 或纯空白 body（`\n`/空格）。统一视为 null 而非解析失败——
    // 否则勾选与删除会被误判失败。空白 body 若不判空，
    // from_slice 会报 "EOF while parsing"，原 bug 以低概率复活。
    if buf.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&buf).map_err(|_| crate::tr!("响应 JSON 无效", "Invalid JSON response").into())
}

fn map_error(error: ureq::Error) -> ApiError {
    match error {
        ureq::Error::Status(401, _) => ApiError::Unauthorized,
        ureq::Error::Status(500, response) => {
            // 限流返回 HTTP 500 且正文含 exceed_query_limit，不是 429。
            let mut body = String::new();
            let _ = response.into_reader().take(64 * 1024).read_to_string(&mut body);
            if body.contains("exceed_query_limit") { ApiError::RateLimit } else { ApiError::Status(500) }
        }
        ureq::Error::Status(404, _) => ApiError::NotFound,
        ureq::Error::Status(code, _) => ApiError::Status(code),
        ureq::Error::Transport(error) => ApiError::Network(match error.kind() {
            ureq::ErrorKind::Dns => crate::tr!("域名解析失败", "DNS lookup failed").into(),
            ureq::ErrorKind::ConnectionFailed => crate::tr!("网络连接失败，请检查网络或代理", "Network connection failed. Check your network or proxy.").into(),
            _ => crate::tr!("网络连接失败，请检查网络或代理", "Network connection failed. Check your network or proxy.").into(),
        }),
    }
}

fn request_with(agent: &ureq::Agent, token: &str, url: &str, method: &str, body: Option<&Value>) -> Result<Value, ApiError> {
    let request = agent
        .request(method, url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json");
    // 本仓库 vendored ureq 未启用 json feature：手动序列化后 send_string。
    let result = match body {
        Some(body) => {
            let text = serde_json::to_string(body).map_err(|_| ApiError::Body(crate::tr!("请求 JSON 序列化失败", "Failed to serialize the request JSON").into()))?;
            request.set("Content-Type", "application/json").send_string(&text)
        }
        None => request.call(),
    };
    match result {
        Ok(response) => read_json(response).map_err(|message| ApiError::Body(message)),
        Err(error) => Err(map_error(error)),
    }
}

struct RemoteTask {
    id: String,
    project_id: String,
    title: String,
    /// 本地格式 `YYYY-MM-DD HH:MM`；无日期为 None。
    due: Option<String>,
    modified: i64,
    completed: bool,
    etag: Option<String>,
}

impl RemoteTask {
    fn parse(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_string();
        let project_id = value["projectId"].as_str().unwrap_or_default().to_string();
        let title = value["title"].as_str().unwrap_or_default().to_string();
        let due = value["dueDate"].as_str().and_then(due_from_remote);
        let modified = value["modifiedTime"].as_str().and_then(epoch_from_remote).unwrap_or_else(now_epoch);
        let completed = value["completedTime"].as_str().is_some();
        let etag = value["etag"].as_str().map(str::to_string);
        Some(Self { id, project_id, title, due, modified, completed, etag })
    }
}

struct Client {
    token: String,
    requests: Vec<Instant>,
}

impl Client {
    fn new(token: String) -> Self {
        Self { token, requests: Vec::new() }
    }

    /// 滚动 60 秒窗口软限流：接近 100 req/min 上限时等窗口滑出，避免触发 exceed_query_limit。
    fn rate_gate(&mut self) {
        let now = Instant::now();
        self.requests.retain(|at| now.duration_since(*at) <= RATE_WINDOW);
        if self.requests.len() >= RATE_SOFT_LIMIT {
            if let Some(oldest) = self.requests.first() {
                let remaining = RATE_WINDOW.saturating_sub(now.duration_since(*oldest)) + Duration::from_millis(50);
                std::thread::sleep(remaining);
                // B3：只清掉已经滑出窗口的记录，仍在窗口内的请求继续计数。
                let after = Instant::now();
                self.requests.retain(|at| after.duration_since(*at) <= RATE_WINDOW);
            }
        }
        self.requests.push(Instant::now());
    }

    /// 一次请求：直连优先；传输层失败且配置了代理时回退代理一次（复用现有代理链路）。
    fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> Result<Value, ApiError> {
        self.rate_gate();
        let url = format!("{BASE}{path}");
        let direct = agent_for(None);
        match request_with(&direct, &self.token, &url, method, body.as_ref()) {
            Ok(value) => Ok(value),
            Err(error @ ApiError::Network(_)) => {
                let Some(proxy) = network_proxy() else { return Err(error); };
                let agent = agent_for(Some(&proxy));
                request_with(&agent, &self.token, &url, method, body.as_ref())
            }
            Err(error) => Err(error),
        }
    }

    fn get_projects(&mut self) -> Result<Vec<Project>, ApiError> {
        let value = self.call("GET", "/project", None)?;
        let list = value.as_array().ok_or(ApiError::Body(crate::tr!("清单列表不是数组", "The list response is not an array").into()))?;
        let mut projects = Vec::new();
        for item in list {
            if item["closed"].as_bool().unwrap_or(false) {
                continue;
            }
            let Some(id) = item["id"].as_str() else { continue };
            let name = item["name"].as_str().unwrap_or(id).to_string();
            projects.push(Project { id: id.to_string(), name });
        }
        // A2：空列表不在此报错——收件箱可能仍是可用清单，由本轮统一判定。
        Ok(projects)
    }

    /// 逐清单拉取未完成任务：响应根是对象 `{ project?, tasks, columns }`，
    /// 任务在 `tasks` 数组（收件箱 `/project/inbox/data` 无 `project` 字段，同样只取 `tasks`）。
    fn get_tasks(&mut self, path: &str) -> Result<Vec<RemoteTask>, ApiError> {
        let value = self.call("GET", path, None)?;
        let list = value["tasks"].as_array().ok_or(ApiError::Body(crate::tr!("清单数据缺少 tasks 数组", "The list data is missing the tasks array").into()))?;
        let mut tasks = Vec::new();
        for item in list {
            if let Some(task) = RemoteTask::parse(item) {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }

    fn create_task(&mut self, project_id: &str, title: &str, due: Option<&str>) -> Result<RemoteTask, ApiError> {
        // 到期日字段用 dueDate（实测 dueDate 为主字段），形如 2026-11-25T19:00:00+0800 且带 timeZone。
        let mut body = serde_json::json!({ "title": title, "projectId": project_id, "timeZone": "Asia/Shanghai" });
        match due.and_then(due_to_remote) {
            Some(due) => { body["dueDate"] = Value::String(due); }
            None => { body["dueDate"] = Value::Null; }
        }
        let value = self.call("POST", "/task", Some(body))?;
        RemoteTask::parse(&value).ok_or(ApiError::Body(crate::tr!("新建任务响应缺少 id", "The create-task response is missing an id").into()))
    }

    /// 更新 body 必须带 projectId。
    fn update_task(&mut self, task_id: &str, project_id: &str, title: &str, due: Option<&str>) -> Result<(), ApiError> {
        let mut body = serde_json::json!({ "title": title, "projectId": project_id, "timeZone": "Asia/Shanghai" });
        match due.and_then(due_to_remote) {
            Some(due) => { body["dueDate"] = Value::String(due); }
            None => { body["dueDate"] = Value::Null; }
        }
        self.call("POST", &format!("/task/{task_id}"), Some(body)).map(|_| ())
    }

    fn complete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError> {
        self.call("POST", &format!("/project/{project_id}/task/{task_id}/complete"), None).map(|_| ())
    }

    fn delete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError> {
        self.call("DELETE", &format!("/project/{project_id}/task/{task_id}"), None).map(|_| ())
    }
}

// ---------------------------------------------------------------
// UI ↔ 工作线程消息
// ---------------------------------------------------------------

/// UI 下发的一轮本地快照（复制出来，不共享内存）。
#[derive(Clone, Debug)]
pub struct ItemView {
    pub id: u64,
    pub text: String,
    pub due: Option<String>,
    pub repeat: u8,
    /// 今天是否已完成（`done_for(today)`；重复任务第二天自动回到未完成）。
    pub done_for: bool,
    /// 所属滴答清单；未绑定为 None（落 Inbox）。
    pub project_id: Option<String>,
}

pub enum Msg {
    /// 触发一轮同步；`dirty` 为本地修改时间（Unix 秒，本地后写覆盖依据）。
    Round { items: Vec<ItemView>, dirty: HashMap<u64, i64> },
    /// 用户在界面主动删除（用户的主动删除入口）。
    UserDeleted { local_id: u64 },
    /// 用户在设置页填入口令。
    SetToken { token: String },
    /// 用户主动断开：删除系统凭据并清空当前连接。
    Disconnect,
    /// UI 确认已物理删除本地条目：收到后映射才允许落盘。
    ApplyDone { local_id: u64 },
}

/// 工作线程回传：「本地增删改」指令由 UI 线程执行。
#[derive(Clone, Debug)]
pub enum ApplyOp {
    /// 滴答侧新增或更新 → 字段级合并（白名单）；`local_id` 不存在时由 UI 新建本地项。
    /// `create_if_missing` 仅「滴答侧新建」为 true；更新分支在途期间用户已删的项不得重建。
    Upsert { local_id: u64, title: String, due: Option<String>, project_id: String, remote_modified: i64, create_if_missing: bool },
    /// 滴答侧消失（被勾选或被删）→ UI 物理删除本地任务，不进已完成区。
    Remove { local_id: u64 },
    /// 本地新建 POST 成功后回写所属清单 projectId（清单模式据此可见）。
    Bound { local_id: u64, project_id: String },
}

pub enum Event {
    Apply(ApplyOp),
    State(SyncStatus),
    Notice(String),
    /// 轮次失败：把未消费的本地修改时间戳发回 UI 侧重新并入，下轮重发。
    DirtyBack(std::collections::HashMap<u64, i64>),
}

#[derive(Clone, Debug, Default)]
pub struct SyncStatus {
    /// GET /project 的清单缓存（供「其他清单」按钮展示）。
    pub projects: Vec<Project>,
    pub last_sync: String,
    pub error: Option<String>,
    pub connected: bool,
    /// 待上传/待删除确认的映射条目数。
    pub pending: usize,
    pub syncing: bool,
    pub token_set: bool,
}

// ---------------------------------------------------------------
// 同步判定（纯逻辑，便于单测）
// ---------------------------------------------------------------

/// 由「滴答查不到该任务」触发的移除，只清本地映射。
/// 函数体内不出现任何 HTTP 写方法、不接收 client 参数；映射条目与
/// 待确认标记在同一 value 里，删条目 = 两者原子地同时消失。
fn remove_by_sync(map: &mut Mapping, local_id: u64) -> ApplyOp {
    map.map.remove(&local_id);
    ApplyOp::Remove { local_id }
}

/// 已被判定移除的本地条目（本轮消失判定或等待 UI 确认删除）不得再走上行新建：
/// 它们的映射已经拆掉，若还被当作「本地新建」POST，滴答端会出现同标题副本。
fn skip_push(local_id: u64, removed: &std::collections::HashSet<u64>, pending_remove: &std::collections::HashSet<u64>) -> bool {
    removed.contains(&local_id) || pending_remove.contains(&local_id)
}

/// 全量消失判定（仅当本轮全部清单都 200 后调用）。
/// `remote` 为全账号 taskId → projectId 集合。
/// 判定移除的 local_id 记入 `removed`（由调用方在 UI 确认删除后统一落盘）。
fn disappear_verdict(
    map: &mut Mapping,
    remote: &HashMap<String, String>,
    removed: &mut std::collections::HashSet<u64>,
) -> Vec<ApplyOp> {
    let mut ops = Vec::new();
    let mut remove: Vec<u64> = Vec::new();
    for (local_id, entry) in map.map.iter_mut() {
        if entry.pending_delete {
            continue; // 用户删除的远端确认由删除路径重试，不走消失判定。
        }
        if entry.task_id.is_empty() {
            continue; // pending 新建不因「滴答没有」被移除。
        }
        // 重复任务不参与同步——其映射已在同步环开头拆除，这里不会出现；
        // 其余（普通任务）统一按「消失即物理删除」处理，无重复任务例外。
        match remote.get(&entry.task_id) {
            Some(project_id) => {
                // 第一周期缺失后重现：清除待确认标记。
                if entry.disappear_cycle != 0 {
                    entry.disappear_cycle = 0;
                }
                // 跨清单移动只更新 projectId，不删不建。
                if entry.project_id != *project_id {
                    entry.project_id = project_id.clone();
                }
            }
            None => {
                if entry.disappear_cycle == 0 {
                    // 第一周期：标记「待确认消失」并记周期序号（持久化进映射表）。
                    entry.disappear_cycle = 1;
                } else {
                    // 连续两周期未出现 → 物理移除。
                    remove.push(*local_id);
                }
            }
        }
    }
    for local_id in remove {
        removed.insert(local_id);
        ops.push(remove_by_sync(map, local_id));
    }
    ops
}

/// 滴答 → 本地：后写覆盖。远端比「上次同步的远端时间」新、
/// 且本地没有更新的未同步修改时，才下发 Upsert（字段级合并）。
/// 映射查不到的远端任务是滴答侧新建：分配本地 id 入映射，不靠标题去重。
/// `map.detached`：已拆线（重复任务 / 已完成）的 taskId，永久不得当「滴答新建」回流成副本。
fn pull_remote(map: &mut Mapping, remote_tasks: &[RemoteTask], dirty: &HashMap<u64, i64>) -> Vec<ApplyOp> {
    let mut ops = Vec::new();
    let by_task: HashMap<&str, &RemoteTask> = remote_tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    for (local_id, entry) in map.map.iter_mut() {
        if entry.task_id.is_empty() || entry.pending_delete {
            continue;
        }
        let Some(task) = by_task.get(entry.task_id.as_str()) else { continue };
        // 脏位是内存态（重启即丢）。缺失时退回「本地上次同步时间」当基线，
        // 否则重启后 local_dirty=0 会让任意一次远端改动无条件压掉本地内容。
        let local_dirty = dirty.get(local_id).copied().unwrap_or(entry.local_modified);
        if remote_wins(entry, task, local_dirty) {
            entry.remote_modified = task.modified;
            // 标记「本轮已被远端覆盖」：push 用的是回合开始时的 items 快照，
            // 不跳过会把刚被覆盖掉的旧内容又推回去。
            entry.pulled = true;
            ops.push(ApplyOp::Upsert {
                local_id: *local_id,
                title: task.title.clone(),
                due: task.due.clone(),
                project_id: task.project_id.clone(),
                remote_modified: task.modified,
                create_if_missing: false, // D4：更新分支在途删除的本地项不得重建。
            });
        }
    }
    let known: std::collections::HashSet<String> = map.map.values().filter(|e| !e.task_id.is_empty()).map(|e| e.task_id.clone()).collect();
    for task in remote_tasks {
        if known.contains(&task.id) || map.detached.contains(&task.id) {
            continue;
        }
        let local_id = crate::model::next_todo_id();
        map.map.insert(local_id, Entry {
            task_id: task.id.clone(),
            project_id: task.project_id.clone(),
            local_modified: task.modified,
            remote_modified: task.modified,
            last_synced: now_epoch(),
            ..Default::default()
        });
        ops.push(ApplyOp::Upsert {
            local_id,
            title: task.title.clone(),
            due: task.due.clone(),
            project_id: task.project_id.clone(),
            remote_modified: task.modified,
            create_if_missing: true,
        });
    }
    ops
}

/// 用户主动删除：持有 HTTP client，发 DELETE。
fn delete_by_user(client: &mut Client, project_id: &str, task_id: &str) -> Result<(), ApiError> {
    client.delete_task(project_id, task_id)
}

/// 用户删除的完整路径：有 taskId 发 DELETE（远端确认后清映射）；
/// 本地新建（无 taskId）被删只清映射，对外 API 调用数为 0。
fn handle_user_deleted(client: Option<&mut Client>, map: &mut Mapping, local_id: u64) {
    let Some(entry) = map.map.get_mut(&local_id) else { return };
    if entry.pending_delete {
        return;
    }
    if entry.task_id.is_empty() {
        // 本地新建尚未上传（或已拆线实例）：只清映射，对外 API 调用数为 0。
        map.map.remove(&local_id);
        return;
    }
    let Some(client) = client else {
        entry.pending_delete = true; // 无口令时先记录，口令补上后重试。
        return;
    };
    let project_id = entry.project_id.clone();
    let task_id = entry.task_id.clone();
    match delete_by_user(client, &project_id, &task_id) {
        Ok(()) => { map.map.remove(&local_id); }
        // B5：远端已不存在（404）即视为删除完成，不再滞留待处理计数。
        Err(ApiError::NotFound) => { map.map.remove(&local_id); }
        Err(_) => { entry.pending_delete = true; }
    }
}

// ---------------------------------------------------------------
// 同步环（工作线程）
// ---------------------------------------------------------------

enum RoundError {
    Unauthorized,
    RateLimit,
    Aborted(String),
}

/// 一轮同步：待确认删除重发 → 全量清单（含收件箱）→ 全量成功门 →
/// 重复任务拆映射 → 消失判定 → 双向增改。落盘时机由调用方控制。
/// A5：整轮在映射副本上操作，成功才写回真身；失败时映射与已发指令保持一致。
fn sync_once(
    client: &mut Client,
    map: &mut Mapping,
    items: &[ItemView],
    dirty: &HashMap<u64, i64>,
    pending_remove: &std::collections::HashSet<u64>,
    removed: &mut std::collections::HashSet<u64>,
    ops: &mut Vec<ApplyOp>,
) -> Result<(), RoundError> {
    let mut work = map.clone();
    let mut round_removed = std::collections::HashSet::new();
    let mut round_ops = Vec::new();
    sync_pass(client, &mut work, items, dirty, pending_remove, &mut round_removed, &mut round_ops)?;
    *map = work;
    removed.extend(round_removed);
    ops.extend(round_ops);
    Ok(())
}

fn sync_pass(
    client: &mut Client,
    map: &mut Mapping,
    items: &[ItemView],
    dirty: &HashMap<u64, i64>,
    pending_remove: &std::collections::HashSet<u64>,
    removed: &mut std::collections::HashSet<u64>,
    ops: &mut Vec<ApplyOp>,
) -> Result<(), RoundError> {
    // 新一轮：清掉上一轮遗留的「刚被远端覆盖」标记。该标记只在本轮内有效，
    // 否则上一轮 pull 赢过的条目会一直挡住后续推送。
    for entry in map.map.values_mut() {
        entry.pulled = false;
    }
    // 0) 重发待确认删除；成功或 404（远端已不存在）即清条目。
    let mut cleared: Vec<u64> = Vec::new();
    for (local_id, entry) in &map.map {
        if !entry.pending_delete {
            continue;
        }
        if entry.task_id.is_empty() {
            cleared.push(*local_id);
            continue;
        }
        match client.delete_task(&entry.project_id, &entry.task_id) {
            Ok(()) => cleared.push(*local_id),
            Err(ApiError::NotFound) => cleared.push(*local_id),
            Err(ApiError::Unauthorized) => return Err(RoundError::Unauthorized),
            Err(ApiError::RateLimit) => return Err(RoundError::RateLimit),
            Err(_) => {}
        }
    }
    for local_id in cleared {
        map.map.remove(&local_id);
    }

    // 1) GET /project 全量清单（401 整轮中止）。
    let mut projects = client.get_projects().map_err(|error| classify(&error))?;

    // 2) 收件箱（实测不在 GET /project 列表）：走 /project/inbox/data，从任务 projectId
    //    推导 inbox{userId} 形式的 id；推导成功后持久化。
    let mut remote_tasks: Vec<RemoteTask> = Vec::new();
    let mut all_ok = true;
    let mut inbox_fetched = false;
    let inbox_id = match client.get_tasks("/project/inbox/data") {
        Ok(tasks) => {
            inbox_fetched = true;
            let id = tasks.first().map(|task| task.project_id.clone()).filter(|id| !id.is_empty());
            remote_tasks.extend(tasks);
            id
        }
        Err(error) => match classify(&error) {
            RoundError::Unauthorized => return Err(RoundError::Unauthorized),
            RoundError::RateLimit => return Err(RoundError::RateLimit),
            // 收件箱 404 等失败一律计入全量成功门，整轮跳过消失判定（增改照常）。
            _ => { all_ok = false; None }
        },
    };
    if let Some(id) = &inbox_id {
        map.inbox_id = id.clone();
    }
    // A2：GET /project 返回空但收件箱拉取成功时，以收件箱为唯一清单继续。
    if projects.is_empty() && !inbox_fetched {
        return Err(RoundError::Aborted(crate::tr!("账号下没有清单", "No lists found in this account").into()));
    }
    if let Some(id) = inbox_id.clone() {
        let listed = projects.iter().any(|p| p.id == id || p.name.eq_ignore_ascii_case("inbox") || p.name == "收件箱");
        if !listed {
            projects.insert(0, Project { id, name: "收件箱".into() });
        }
    }
    map.projects = projects.clone();
    // A2：优先当轮推导值 → 持久化值 → 清单名；不存在的收件箱不再回退第一个清单。
    let inbox = inbox_id
        .clone()
        .or_else(|| Some(map.inbox_id.clone()).filter(|id| !id.is_empty()))
        .or_else(|| projects.iter().find(|project| project.name.eq_ignore_ascii_case("inbox") || project.name == "收件箱").map(|project| project.id.clone()));

    // 3) 逐清单 GET data（全部 200 才做消失判定）；收件箱已拉过，跳过。
    for project in &projects {
        // 只有本轮确实拉过收件箱时才跳过（拉取失败则照常按清单取数，避免静默丢数据）。
        if inbox_fetched && Some(&project.id) == inbox.as_ref() {
            continue;
        }
        match client.get_tasks(&format!("/project/{}/data", project.id)) {
            Ok(tasks) => remote_tasks.extend(tasks),
            Err(error) => match classify(&error) {
                RoundError::Unauthorized => return Err(RoundError::Unauthorized),
                RoundError::RateLimit => return Err(RoundError::RateLimit),
                _ => { all_ok = false; } // 任一清单失败：整轮跳过消失判定（增改照常）。
            },
        }
    }

    // 4) 重复任务不参与同步——拆掉其映射（不删本地、不发任何 API），
    //    taskId 持久化进映射表，pull_remote 永久跳过旧镜像。
    detach_repeating(map, items);

    // 5) 全账号 taskId 全集统一判定。
    if all_ok {
        let remote_set: HashMap<String, String> = remote_tasks.iter().map(|task| (task.id.clone(), task.project_id.clone())).collect();
        ops.extend(disappear_verdict(map, &remote_set, removed));
    }

    // 6) 滴答 → 本地（后写覆盖；成功清单的数据照常合并）。
    ops.extend(pull_remote(map, &remote_tasks, dirty));

    // 7) 本地 → 滴答：新建（含 pending 重试）、更新、勾选。
    let remote_by_task: HashMap<&str, &RemoteTask> = remote_tasks.iter().map(|task| (task.id.as_str(), task)).collect();

    // 7a) 先把本地修改时间戳并进映射（拉取判定用当前值，推送判定用更新后的值）。
    for (local_id, stamp) in dirty {
        if let Some(entry) = map.map.get_mut(local_id) {
            entry.local_modified = (*stamp).max(entry.local_modified);
        }
    }

    for view in items {
        // 本轮消失判定移除、或上一轮已判定移除但等 UI 确认的条目：
        // 本地快照里可能还在，绝不能当成本地新建再 POST 一次（否则滴答端重建同名任务）。
        if skip_push(view.id, removed, pending_remove) {
            continue;
        }
        push_item(client, map, view, inbox.as_deref(), &remote_by_task, dirty, ops)
            .map_err(|error| classify(&error))?;
    }

    map.last_sync = now_text();
    Ok(())
}

/// 拆掉重复任务（repeat != 0）的映射条目——不删本地、不发任何 API。
/// 被拆的 taskId 持久化进 `Mapping.detached`，后续轮次永久跳过。
fn detach_repeating(map: &mut Mapping, items: &[ItemView]) {
    let repeating: std::collections::HashSet<u64> = items.iter().filter(|view| view.repeat != 0).map(|view| view.id).collect();
    let detach: Vec<u64> = map.map.keys().filter(|local_id| repeating.contains(local_id)).copied().collect();
    for local_id in detach {
        if let Some(entry) = map.map.remove(&local_id) {
            if !entry.task_id.is_empty() {
                map.detached.insert(entry.task_id);
            }
        }
    }
}

fn classify(error: &ApiError) -> RoundError {
    match error {
        ApiError::Unauthorized => RoundError::Unauthorized,
        ApiError::RateLimit => RoundError::RateLimit,
        other => RoundError::Aborted(format!("{other:?}")),
    }
}

/// 冲突仲裁：远端是否应当覆盖本地。
///
/// 两个条件同时成立才算远端后写赢：① 远端自上次同步后确实变过
/// （`modified > entry.remote_modified`）；② 那次更新晚于本地本次改动
/// （`modified > local_stamp`）。
///
/// `local_stamp` 的取法两侧不同：pull 用脏位、缺失时退回上次同步时间；
/// push 用脏位、缺失时取当前时间（视为本地刚改过）。push **不能**用
/// `entry.local_modified` 当门禁——它记的是上次推送时刻，而服务端 modified
/// 通常更晚（POST 在本地改动之后才落库），拿它比较会把合法更新永久挡死。
fn remote_wins(entry: &Entry, remote: &RemoteTask, local_stamp: i64) -> bool {
    remote.modified > entry.remote_modified && remote.modified > local_stamp
}

fn new_entry(task: &RemoteTask, local_modified: i64) -> Entry {
    Entry {
        task_id: task.id.clone(),
        project_id: task.project_id.clone(),
        local_modified,
        remote_modified: task.modified,
        last_synced: now_epoch(),
        ..Default::default()
    }
}

/// 单条本地任务的上行：本地新建 POST（失败标 pending）、
/// pending 重试、更新（后写覆盖）、勾选（complete + 拆映射）。
/// 重复任务不同步、不映射、不上行（本地保留）。
/// D1：写调用返回 Unauthorized 时向上传播，整轮中止；其余失败保留现场下轮重试。
fn push_item(
    client: &mut Client,
    map: &mut Mapping,
    view: &ItemView,
    inbox: Option<&str>,
    remote_by_task: &HashMap<&str, &RemoteTask>,
    dirty: &HashMap<u64, i64>,
    ops: &mut Vec<ApplyOp>,
) -> Result<(), ApiError> {
    if view.repeat != 0 {
        return Ok(()); // 重复任务不参与同步，本地保留。
    }
    let stamp = dirty.get(&view.id).copied().unwrap_or_else(now_epoch);
    if !map.map.contains_key(&view.id) {
        // 已完成且无映射（历史已完成的首次上传 / 勾选完成后的已拆线条目）
        // 绝不重新 POST，防止复活。
        if view.done_for {
            return Ok(());
        }
        // 本地新建：POST；失败保留本地 + 标 pending，成功才写映射。
        let Some(target) = create_target(view, inbox) else {
            // A2：收件箱 id 未知时不回退第一个清单，标 pending 等下一轮拿到 id 再发。
            map.map.insert(view.id, Entry { pending: true, project_id: String::new(), local_modified: stamp, ..Default::default() });
            return Ok(());
        };
        match client.create_task(&target, &view.text, view.due.as_deref()) {
            Ok(task) => {
                map.map.insert(view.id, new_entry(&task, stamp));
                // §5.3-4：回写所属清单，清单模式可见。
                ops.push(ApplyOp::Bound { local_id: view.id, project_id: task.project_id.clone() });
            }
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(_) => {
                map.map.insert(view.id, Entry { pending: true, project_id: target, local_modified: stamp, ..Default::default() });
            }
        }
        return Ok(());
    }
    let entry = map.map.get_mut(&view.id).expect("entry exists");
    if entry.pending_delete {
        return Ok(()); // 等待 DELETE 被远端确认（sync_once 开头重发）。
    }
    if entry.pending || entry.task_id.is_empty() {
        // POST 失败/限流 → 保留本地 + pending，下周期重试。
        let Some(target) = create_target(view, inbox) else {
            entry.local_modified = entry.local_modified.max(stamp);
            return Ok(());
        };
        match client.create_task(&target, &view.text, view.due.as_deref()) {
            Ok(task) => {
                *entry = new_entry(&task, stamp);
                let (task_id, project_id) = (task.id.clone(), task.project_id.clone());
                let mut completed = false;
                if view.done_for {
                    // A6：新建后立即勾选——complete 失败（含非 401）保留现场，下轮补发。
                    match client.complete_task(&project_id, &task_id) {
                        Ok(()) => completed = true,
                        Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
                        Err(_) => {}
                    }
                }
                if completed {
                    // 完成后拆映射，消失判定不得二次删除本地这条。
                    map.map.remove(&view.id);
                    map.detached.insert(task_id);
                } else if !view.done_for {
                    ops.push(ApplyOp::Bound { local_id: view.id, project_id });
                }
                // 已完成但 complete 失败（非 401）：保留映射现场、不发 Bound、不视为完成，下轮补发。
            }
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(_) => { entry.local_modified = entry.local_modified.max(stamp); }
        }
        return Ok(());
    }
    let remote = remote_by_task.get(entry.task_id.as_str()).copied();
    // 本地已勾选（done_on 非空）的已绑定任务先补发 complete，
    // 不受下面「后写覆盖」的提前返回影响；失败保留现场，下轮重试。
    if view.done_for {
        let Some(remote) = remote else { return Ok(()) };
        if !remote.completed {
            match client.complete_task(&entry.project_id, &entry.task_id) {
                Ok(()) => {}
                Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
                Err(_) => return Ok(()),
            }
        }
        // 勾选路径与移除路径分离：只标完成 + 拆映射，不删本地、不发 DELETE。
        let task_id = entry.task_id.clone();
        map.map.remove(&view.id);
        map.detached.insert(task_id);
        return Ok(());
    }
    // 已绑定 taskId：后写覆盖，但只让给「本轮确实更晚的远端更新」。
    // 不能用 entry.local_modified 当门禁：它记的是上次推送时刻，而服务端 modified
    // 往往晚于本地 mark_dirty（POST 在本地改动之后才落库）。旧写法在「新建后立刻
    // 设时间」时会把本地更新永久挡死（滴答侧一直无时间），且脏位是内存态，
    // 重启后更无翻身机会。这里改为内容差异驱动：只有远端有更晚的独立改动才让路，
    // 其余情况本地即 SSOT，差异必须上行。
    let Some(remote) = remote else { return Ok(()) };
    if entry.pulled {
        // 本轮 pull 刚用远端内容覆盖过这条：items 快照要到回合结束才刷新，
        // 此刻推送等于把刚被覆盖掉的上一版内容写回远端。
        entry.pulled = false;
        return Ok(());
    }
    if remote_wins(entry, remote, stamp) {
        return Ok(()); // 远端更新更晚 → 拉取路径处理，这里不覆盖。
    }
    if view.text != remote.title || view.due != remote.due {
        match client.update_task(&entry.task_id, &entry.project_id, &view.text, view.due.as_deref()) {
            Ok(()) => {
                let now = now_epoch();
                entry.remote_modified = now;
                entry.local_modified = now;
            }
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(_) => {} // 其它失败：保留 local_modified，下轮重试。
        }
    }
    entry.last_synced = now_epoch();
    Ok(())
}

/// 新建任务的落点清单：本地已有清单优先，否则收件箱；收件箱未知返回 None。
fn create_target(view: &ItemView, inbox: Option<&str>) -> Option<String> {
    view.project_id.clone().filter(|id| !id.trim().is_empty()).or_else(|| inbox.map(str::to_string))
}

fn status_of(map: &Mapping, connected: bool, syncing: bool, error: Option<String>) -> SyncStatus {
    SyncStatus {
        projects: map.projects.clone(),
        last_sync: map.last_sync.clone(),
        error,
        connected,
        pending: map.map.values().filter(|entry| entry.pending || entry.pending_delete).count(),
        syncing,
        token_set: connected,
    }
}

/// B4：映射表落盘失败时在状态栏提示，不再静默丢弃。
fn save_map(map: &Mapping, tx: &mpsc::Sender<Event>) {
    if let Err(error) = map.save() {
        let _ = tx.send(Event::Notice(error));
    }
}

/// 成功一轮的收尾：发指令 → 登记待 UI 确认项 → 全部确认后才落盘（D2/B1）。
fn publish(
    ops: Vec<ApplyOp>,
    removed: std::collections::HashSet<u64>,
    map: &Mapping,
    pending_remove: &mut std::collections::HashSet<u64>,
    pending_apply: &mut std::collections::HashSet<u64>,
    tx: &mpsc::Sender<Event>,
) {
    pending_remove.extend(removed);
    for op in ops {
        if let ApplyOp::Upsert { local_id, create_if_missing: true, .. } = &op {
            pending_apply.insert(*local_id);
        }
        let _ = tx.send(Event::Apply(op));
    }
    if pending_remove.is_empty() && pending_apply.is_empty() {
        save_map(map, tx);
    }
    let _ = tx.send(Event::State(status_of(map, true, false, None)));
}

fn worker(rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Event>) {
    let mut map = Mapping::load();
    let mut client: Option<Client> = load_token().map(Client::new);
    // D2：消失判定已删除映射、但本地 todo.txt 尚未确认删除的 id；全部确认后才落盘映射。
    let mut pending_remove: std::collections::HashSet<u64> = std::collections::HashSet::new();
    // B1：滴答侧新建（create_if_missing）已写映射、但 UI 尚未落本地 todo.txt 的 id。
    let mut pending_apply: std::collections::HashSet<u64> = std::collections::HashSet::new();
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::SetToken { token } => {
                match save_token(&token) {
                    Ok(()) => {
                        client = Some(Client::new(token));
                        let _ = tx.send(Event::State(status_of(&map, true, false, None)));
                    }
                    Err(error) => {
                        let _ = tx.send(Event::Notice(error));
                    }
                }
            }
            Msg::Disconnect => {
                // 必须真删凭据：Round 在 client 为空时会 load_token() 自动重连，只清内存等于没断开。
                if let Err(error) = delete_token() {
                    let _ = tx.send(Event::Notice(error));
                }
                client = None;
                let _ = tx.send(Event::State(status_of(&map, false, false, None)));
            }
            Msg::UserDeleted { local_id } => {
                handle_user_deleted(client.as_mut(), &mut map, local_id);
                // B1：还有等 UI 确认的移除/新建时先不落盘，避免写出「映射已删、本地还在」。
                if pending_remove.is_empty() && pending_apply.is_empty() {
                    save_map(&map, &tx);
                }
                let _ = tx.send(Event::State(status_of(&map, client.is_some(), false, None)));
            }
            Msg::ApplyDone { local_id } => {
                pending_remove.remove(&local_id);
                pending_apply.remove(&local_id);
                if pending_remove.is_empty() && pending_apply.is_empty() {
                    save_map(&map, &tx);
                }
            }
            Msg::Round { items, dirty } => {
                if client.is_none() {
                    client = load_token().map(Client::new);
                }
                let Some(client) = client.as_mut() else {
                    // 无口令时本轮修改不消费，发回 UI 侧下轮重发。
                    let _ = tx.send(Event::DirtyBack(dirty));
                    let _ = tx.send(Event::State(status_of(&map, false, false, Some(crate::tr!("未设置滴答 API 口令", "No Dida API token configured").into()))));
                    continue;
                };
                let mut removed = std::collections::HashSet::new();
                let mut ops = Vec::new();
                match sync_once(client, &mut map, &items, &dirty, &pending_remove, &mut removed, &mut ops) {
                    Ok(()) => publish(ops, removed, &map, &mut pending_remove, &mut pending_apply, &tx),
                    Err(RoundError::RateLimit) => {
                        // 500 + exceed_query_limit → 等满 60 秒再重试，不立刻重试、不当成功空列表。
                        let _ = tx.send(Event::State(status_of(&map, true, true, Some(crate::tr!("请求过于频繁，稍候自动重试", "Too many requests. Retrying automatically shortly.").into()))));
                        std::thread::sleep(Duration::from_secs(60));
                        let mut removed = std::collections::HashSet::new();
                        let mut retry_ops = Vec::new();
                        match sync_once(client, &mut map, &items, &dirty, &pending_remove, &mut removed, &mut retry_ops) {
                            Ok(()) => publish(retry_ops, removed, &map, &mut pending_remove, &mut pending_apply, &tx),
                            Err(RoundError::Unauthorized) => {
                                let _ = tx.send(Event::DirtyBack(dirty));
                                let _ = tx.send(Event::Notice(crate::tr!("滴答 API 口令已失效，请到 账户与安全 → API 口令 重新生成后填入", "The Dida API token is invalid. Regenerate it in Account & Security → API token and paste it again.").into()));
                                let _ = tx.send(Event::State(status_of(&map, false, false, Some(crate::tr!("API 口令已失效，请重新生成", "The API token is invalid. Please regenerate it.").into()))));
                            }
                            Err(_) => {
                                let _ = tx.send(Event::DirtyBack(dirty));
                                let _ = tx.send(Event::State(status_of(&map, true, false, Some(crate::tr!("请求过于频繁，稍候自动重试", "Too many requests. Retrying automatically shortly.").into()))));
                            }
                        }
                    }
                    Err(RoundError::Unauthorized) => {
                        // 401 整轮中止、不重试（口令约 180 天有效、无 refresh）。
                        let _ = tx.send(Event::DirtyBack(dirty));
                        let _ = tx.send(Event::Notice(crate::tr!("滴答 API 口令已失效，请到 账户与安全 → API 口令 重新生成后填入", "The Dida API token is invalid. Regenerate it in Account & Security → API token and paste it again.").into()));
                        let _ = tx.send(Event::State(status_of(&map, false, false, Some(crate::tr!("API 口令已失效，请重新生成", "The API token is invalid. Please regenerate it.").into()))));
                    }
                    Err(RoundError::Aborted(error)) => {
                        let _ = tx.send(Event::DirtyBack(dirty));
                        let _ = tx.send(Event::State(status_of(&map, true, false, Some(error))));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------
// UI 侧句柄（App 持有；只发消息、收事件，不碰网络）
// ---------------------------------------------------------------

pub struct Service {
    pub status: SyncStatus,
    tx: Option<mpsc::Sender<Msg>>,
    rx: mpsc::Receiver<Event>,
    /// 尚未启动的工作线程部件；`spawn()` 后由 main.rs 启动。
    parts: Option<(mpsc::Receiver<Msg>, mpsc::Sender<Event>)>,
    /// 本地未同步修改：local_id → 修改时刻（Unix 秒）。随 Round 快照下发后清空。
    dirty: HashMap<u64, i64>,
    epoch0: i64,
    round_at: f64,
    want_round: bool,
}

impl Service {
    /// 创建句柄；不启动线程（7.3 句柄 / 7.5 由 main.rs 启动后台同步线程）。
    pub fn load() -> Self {
        let (msg_tx, msg_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            status: SyncStatus::default(),
            tx: Some(msg_tx),
            rx: event_rx,
            parts: Some((msg_rx, event_tx)),
            dirty: HashMap::new(),
            epoch0: now_epoch(),
            round_at: -ROUND_INTERVAL,
            want_round: true,
        }
    }

    /// 启动后台同步线程（std::thread + mpsc，无 tokio/async）；只启动一次。
    pub fn spawn(&mut self) {
        if let Some((msg_rx, event_tx)) = self.parts.take() {
            let _ = std::thread::Builder::new()
                .name("dida-sync".into())
                .spawn(move || worker(msg_rx, event_tx));
        }
    }

    /// 本地待办发生变化：记录修改时间，并请求尽快发一轮同步。
    pub fn mark_dirty(&mut self, local_id: u64, t: f64) {
        self.dirty.insert(local_id, self.epoch0 + t as i64);
        self.want_round = true;
    }

    /// 用户删除后通知工作线程。
    pub fn user_deleted(&mut self, local_id: u64) {
        self.dirty.remove(&local_id);
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::UserDeleted { local_id });
        }
    }

    pub fn set_token(&mut self, token: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::SetToken { token: token.trim().to_string() });
        }
        self.want_round = true;
    }

    /// 断开滴答账号：工作线程删除系统凭据并清空连接（结果经 Event::State 回传）。
    pub fn disconnect(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Disconnect);
        }
    }

    /// 立即请求一轮（窗口打开/待办页打开时调用）。
    pub fn request_round(&mut self) {
        self.want_round = true;
    }

    /// 每帧轮询工作线程事件；调用方收到事件后自行 request_repaint。
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            match &event {
                Event::State(status) => self.status = status.clone(),
                // 轮次失败时工作线程把未消费的修改时间戳发回，重新并入下轮重发。
                Event::DirtyBack(dirty) => {
                    for (id, stamp) in dirty {
                        self.dirty.entry(*id).and_modify(|s| *s = (*s).max(*stamp)).or_insert(*stamp);
                    }
                    continue;
                }
                _ => {}
            }
            events.push(event);
        }
        events
    }

    /// 20–30 秒/轮的周期驱动 + 启动/打开/本地变更后的及时同步。
    pub fn maybe_round(&mut self, todos: &crate::model::TodoList, today: &str, t: f64) {
        if self.tx.is_none() {
            return;
        }
        let immediate = self.want_round && t - self.round_at >= DIRTY_DEBOUNCE;
        let periodic = t - self.round_at >= ROUND_INTERVAL;
        if !immediate && !periodic {
            return;
        }
        self.send_round(todos, today);
        self.round_at = t;
        self.want_round = false;
    }

    fn send_round(&mut self, todos: &crate::model::TodoList, today: &str) {
        let items: Vec<ItemView> = todos
            .items
            .iter()
            .map(|item| ItemView {
                id: item.id,
                text: item.text.clone(),
                due: item.due.clone(),
                repeat: item.repeat,
                done_for: item.done_for(today),
                project_id: item.project_id.clone(),
            })
            .collect();
        let dirty = std::mem::take(&mut self.dirty);
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Round { items, dirty });
        }
    }

    /// UI 确认已物理删除本地条目：工作线程收到后才会落盘映射。
    pub fn apply_done(&mut self, local_id: u64) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::ApplyDone { local_id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(task_id: &str, project_id: &str) -> Entry {
        Entry { task_id: task_id.into(), project_id: project_id.into(), disappear_cycle: 0, ..Default::default() }
    }

    fn view(id: u64, repeat: u8) -> ItemView {
        ItemView { id, text: format!("任务{id}"), due: None, repeat, done_for: false, project_id: None }
    }

    fn remote_task(id: &str, project_id: &str, title: &str, modified: i64) -> RemoteTask {
        RemoteTask { id: id.into(), project_id: project_id.into(), title: title.into(), due: None, modified, completed: false, etag: None }
    }

    #[test]
    fn due_formats_round_trip_with_shanghai_offset() {
        assert_eq!(due_to_remote("2026-11-25 19:00").as_deref(), Some("2026-11-25T19:00:00+0800"));
        assert_eq!(due_from_remote("2026-11-25T19:00:00+0800").as_deref(), Some("2026-11-25 19:00"));
        assert_eq!(due_from_remote("2026-11-25T19:00:00.000+0800").as_deref(), Some("2026-11-25 19:00"));
        assert!(due_to_remote("").is_none());
        assert!(due_from_remote("not-a-date").is_none());
    }

    #[test]
    fn apply_remote_to_local_only_overwrites_whitelisted_fields() {
        let mut item = crate::model::TodoItem {
            id: 7,
            text: "旧标题".into(),
            due: Some("2026-11-20 08:00".into()),
            repeat: crate::model::REPEAT_WORKDAYS,
            reminded: true,
            reminded_on: Some("2026-11-20".into()),
            done_on: Some("2026-11-19".into()),
            project_id: None,
        };
        apply_remote_to_local(&mut item, "新标题", &Some("2026-11-25 19:00".into()));
        assert_eq!(item.text, "新标题");
        assert_eq!(item.due.as_deref(), Some("2026-11-25 19:00"));
        // 滴答不承载的字段：本地保留、不清空。
        assert_eq!(item.repeat, crate::model::REPEAT_WORKDAYS);
        assert!(item.reminded && item.reminded_on.as_deref() == Some("2026-11-20"));
        assert_eq!(item.done_on.as_deref(), Some("2026-11-19"));
    }

    #[test]
    fn mapping_round_trip_persists_cycle_and_pending() {
        let mut map = Mapping::default();
        map.map.insert(1, Entry { task_id: "t1".into(), project_id: "p1".into(), disappear_cycle: 1, pending: false, pending_delete: true, local_modified: 5, remote_modified: 4, last_synced: 3, pulled: false });
        map.map.insert(2, Entry { task_id: String::new(), project_id: "p2".into(), pending: true, ..Default::default() });
        let path = std::env::temp_dir().join(format!("daozai-dida-sync-{}.json", std::process::id()));
        let raw = serde_json::to_vec(&map).unwrap();
        std::fs::write(&path, &raw).unwrap();
        // 直接反序列化验证「待确认消失」「待删除」等状态持久化。
        let loaded: Mapping = serde_json::from_slice(&raw).unwrap();
        assert_eq!(loaded.map[&1].disappear_cycle, 1);
        assert!(loaded.map[&1].pending_delete);
        assert!(loaded.map[&2].pending);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn disappearance_needs_two_consecutive_missing_cycles() {
        let mut map = Mapping::default();
        map.map.insert(1, entry("t1", "p1"));
        // 第一周期未出现 → 标记待确认，本地仍在（不发 Remove）。
        let mut removed = std::collections::HashSet::new();
        let ops = disappear_verdict(&mut map, &HashMap::new(), &mut removed);
        assert!(ops.is_empty());
        assert_eq!(map.map[&1].disappear_cycle, 1);
        assert!(map.map.contains_key(&1));
        // 第二周期仍未出现 → 映射条目 + 待确认标记同时消失，本地事务移除。
        let ops = disappear_verdict(&mut map, &HashMap::new(), &mut removed);
        assert_eq!(ops.len(), 1);
        assert!(matches!(ops[0], ApplyOp::Remove { local_id: 1 }));
        assert!(!map.map.contains_key(&1), "映射条目应被 remove_by_sync 清掉");
        assert!(removed.contains(&1), "被移除的 id 应记入待确认集合");
    }

    #[test]
    fn removed_items_are_not_pushed_as_new() {
        let mut map = Mapping::default();
        map.map.insert(1, entry("t1", "p1"));
        let mut removed = std::collections::HashSet::new();
        // 第一周期只标记；第二周期才移除并记入待确认集合。
        let _ = disappear_verdict(&mut map, &HashMap::new(), &mut removed);
        let ops = disappear_verdict(&mut map, &HashMap::new(), &mut removed);
        assert!(ops.iter().any(|op| matches!(op, ApplyOp::Remove { local_id: 1 })));
        assert!(skip_push(1, &removed, &std::collections::HashSet::new()), "本轮移除的条目不得再上行新建");
        // 上一轮已判定移除、等待 UI 落盘删除的条目同样跳过。
        let pending: std::collections::HashSet<u64> = [2].into_iter().collect();
        assert!(skip_push(2, &std::collections::HashSet::new(), &pending));
        assert!(!skip_push(3, &removed, &pending));
    }

    #[test]
    fn reappearing_task_clears_the_pending_mark() {
        let mut map = Mapping::default();
        map.map.insert(1, entry("t1", "p1"));
        map.map.get_mut(&1).unwrap().disappear_cycle = 1;
        let remote = HashMap::from([("t1".to_string(), "p1".to_string())]);
        // 第二周期重现 → 标记清除、任务保留、不重复。
        let mut removed = std::collections::HashSet::new();
        let ops = disappear_verdict(&mut map, &remote, &mut removed);
        assert!(ops.is_empty());
        assert_eq!(map.map[&1].disappear_cycle, 0);
        assert_eq!(map.map[&1].task_id, "t1");
    }

    #[test]
    fn cross_list_move_only_updates_project_id() {
        let mut map = Mapping::default();
        map.map.insert(1, entry("t1", "pA"));
        let remote = HashMap::from([("t1".to_string(), "pB".to_string())]);
        let mut removed = std::collections::HashSet::new();
        let ops = disappear_verdict(&mut map, &remote, &mut removed);
        assert!(ops.is_empty());
        assert_eq!(map.map[&1].task_id, "t1", "不删不建");
        assert_eq!(map.map[&1].project_id, "pB", "projectId 更新为 B");
    }

    #[test]
    fn unsynced_entries_are_exempt_from_disappearance() {
        let mut map = Mapping::default();
        map.map.insert(1, Entry { pending: true, project_id: "p1".into(), ..Default::default() });
        let mut removed = std::collections::HashSet::new();
        let ops = disappear_verdict(&mut map, &HashMap::new(), &mut removed);
        assert!(ops.is_empty());
        assert!(map.map.contains_key(&1), "无 taskId 的本地新建永不因「滴答没有」被移除");
    }

    #[test]
    fn repeating_tasks_are_detached_from_sync_without_api_calls() {
        // 重复任务不参与同步——拆映射不删本地、不发任何 API。
        let mut map = Mapping::default();
        map.map.insert(3, Entry { task_id: "t3".into(), project_id: "p1".into(), disappear_cycle: 1, ..Default::default() });
        let items = vec![view(3, crate::model::REPEAT_ALL)];
        detach_repeating(&mut map, &items);
        assert!(!map.map.contains_key(&3), "重复任务的映射应整体拆除");
        assert!(map.detached.contains("t3"), "被拆 taskId 持久化进防回流集合");
        assert!(map.map.is_empty(), "普通任务的映射不受影响");
    }

    #[test]
    fn pull_remote_wins_by_modification_time() {
        let mut map = Mapping::default();
        map.map.insert(1, Entry { task_id: "t1".into(), project_id: "p1".into(), remote_modified: 100, local_modified: 90, ..Default::default() });
        let remote = vec![remote_task("t1", "p1", "远端新", 200)];
        // 远端更新（modified 200 > 100）且本地没有未同步修改（dirty 空）→ 拉取。
        let ops = pull_remote(&mut map, &remote, &HashMap::new());
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], ApplyOp::Upsert { local_id: 1, title, create_if_missing: false, .. } if title == "远端新"));
        // 本地有更新的未同步修改（dirty 300 > 200）→ 远端不覆盖（后写覆盖，本地赢）。
        let ops = pull_remote(&mut map, &remote, &HashMap::from([(1u64, 300)]));
        assert!(ops.is_empty());
    }

    #[test]
    fn push_lets_local_edit_through_when_server_timestamp_is_later() {
        // 实测场景（2026-11-30 的 sjdb）：新建 POST 因重试直到 12:31:55 才落库
        // （remote_modified=1_796_013_115），而用户 12:30:52 就在时间轮上设了
        // 14:45（stamp=1_796_013_052）。旧实现拿 entry.local_modified 当门禁，
        // 判定「本地不比远端新」直接返回，滴答侧就永远停在无时间。
        let entry = Entry { remote_modified: 1_796_013_115, local_modified: 1_796_013_052, ..Default::default() };
        let remote = remote_task("t1", "p1", "sjdb", 1_796_013_115);
        assert!(!remote_wins(&entry, &remote, 1_796_013_052), "远端本轮没有新版本，不得挡住本地更新");
    }

    #[test]
    fn remote_wins_only_when_its_update_is_later_than_the_local_edit() {
        let entry = Entry { remote_modified: 100, ..Default::default() };
        let remote = remote_task("t1", "p1", "远端新", 200);
        assert!(remote_wins(&entry, &remote, 90), "远端既有新改动又更晚 → 让路");
        assert!(!remote_wins(&entry, &remote, 300), "本地改动更晚 → 本地赢");
        let unchanged = Entry { remote_modified: 200, ..Default::default() };
        assert!(!remote_wins(&unchanged, &remote, 50), "远端自上次同步后没变 → 不得覆盖本地");
    }

    #[test]
    fn pull_falls_back_to_last_sync_time_when_dirty_entry_is_gone() {
        // 脏位是内存态，重启即丢。若此时按 local_dirty=0 判定，任何一次远端改动
        // 都会无条件压掉本地；缺失时应退回「本地上次同步时间」当基线。
        let mut map = Mapping::default();
        map.map.insert(1, Entry { task_id: "t1".into(), project_id: "p1".into(), remote_modified: 100, local_modified: 150, ..Default::default() });
        let stale = vec![remote_task("t1", "p1", "更早的远端", 120)];
        assert!(pull_remote(&mut map, &stale, &HashMap::new()).is_empty(), "远端 120 早于本地上次同步 150，不应覆盖");
        let newer = vec![remote_task("t1", "p1", "更晚的远端", 200)];
        assert_eq!(pull_remote(&mut map, &newer, &HashMap::new()).len(), 1, "远端 200 晚于本地 150，应当覆盖");
        assert!(map.map[&1].pulled, "被远端覆盖的条目要打回合标记，防止 push 把旧快照推回去");
    }

    #[test]
    fn remote_new_task_gets_a_local_id_without_title_dedup() {
        let mut map = Mapping::default();
        map.map.insert(1, Entry { task_id: "t1".into(), project_id: "p1".into(), remote_modified: 1, local_modified: 1, ..Default::default() });
        let remote = vec![remote_task("t-new", "p2", "新任务", 2)];
        let ops = pull_remote(&mut map, &remote, &HashMap::new());
        assert_eq!(ops.len(), 1);
        let ApplyOp::Upsert { local_id, project_id, create_if_missing, .. } = &ops[0] else { panic!() };
        assert!(*create_if_missing, "滴答侧新建才允许在本地建项");
        assert_eq!(map.map[local_id].task_id, "t-new", "新建以映射表的 taskId 锚定，不靠标题去重");
        assert_eq!(project_id, "p2");
    }

    #[test]
    fn detached_task_ids_do_not_flow_back_as_new_remote_tasks() {
        // 刚拆掉的重复任务镜像（仍在滴答）不得被当「滴答新建」回流成副本。
        let mut map = Mapping::default();
        map.detached = std::collections::HashSet::from(["t-detached".to_string()]);
        let remote = vec![remote_task("t-detached", "p1", "重复镜像", 2)];
        let ops = pull_remote(&mut map, &remote, &HashMap::new());
        assert!(ops.is_empty());
        assert!(map.map.is_empty(), "拆线镜像不得回流成副本");
    }

    #[test]
    fn rate_gate_keeps_in_window_requests() {
        // 睡醒后 retain 只清滑出窗口的请求，不清窗口内（旧实现 clear 全清会误清新请求）。
        let mut client = Client::new("test-token".into());
        let now = Instant::now();
        for _ in 0..5 {
            client.requests.push(now - Duration::from_secs(61)); // 窗口外
        }
        for _ in 0..3 {
            client.requests.push(now - Duration::from_secs(10)); // 窗口内
        }
        client.rate_gate();
        // retain 清掉 5 个窗口外，保留 3 个窗口内 + 本轮 push 1 个 = 4；若 clear 全清则只剩 1。
        assert_eq!(client.requests.len(), 4, "窗口内请求不应被 clear 全清（B3 retain 语义）");
    }

    #[test]
    fn deleting_unsynced_local_task_clears_mapping_without_api() {
        // 本地新建（无 taskId）被删只清映射，对外 API 调用数为 0。
        // 传 None（无 client），函数签名层面即保证不产生任何 HTTP 调用。
        let mut map = Mapping::default();
        map.map.insert(1, Entry { pending: true, project_id: "p1".into(), ..Default::default() });
        handle_user_deleted(None, &mut map, 1);
        assert!(!map.map.contains_key(&1), "无 taskId 的本地新建被删应直接清映射，不产生 API 调用");
    }
}

// ===============================================================
// 端到端集成测试（连真实滴答 OpenAPI，默认 `#[ignore]` 不随单测跑）
//
// 运行方式（串行 + 显式注入测试口令；口令不硬编码、不进日志）：
//   DAOZAI_DIDA_TEST_TOKEN=<测试账号口令> \
//   cargo test --lib dida_sync::e2e -- --ignored --test-threads=1 --nocapture
//
// 说明：
//   - 依赖真实网络与测试账号，每个用例在结尾 best-effort 清理自己创建的任务；
//   - ⚠️ 必须使用【专用测试账号】运行：测试会向真实清单写入/删除任务，
//     切勿用个人日常账号的 DAOZAI_DIDA_TEST_TOKEN，否则会污染真实清单并残留已完成记录；
//   - 全部用例操作同一个测试账号，务必 `--test-threads=1` 串行，避免互相干扰；
//   - 数据目录无关：本模块直接构造内存 `Mapping`，不读写磁盘 dida_sync.json。
// ===============================================================
#[cfg(test)]
mod e2e {
    use super::*;
    use std::collections::HashSet;

    /// 读取测试口令（环境变量注入，不硬编码）。未设置时直接失败并提示。
    fn token() -> Result<String, String> {
        std::env::var("DAOZAI_DIDA_TEST_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "需设置 DAOZAI_DIDA_TEST_TOKEN（测试账号 API 口令，不硬编码）".to_string())
    }

    /// 生成唯一标题，避免与账号里既有任务撞名。
    fn unique(prefix: &str) -> String {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{prefix}-{ns}")
    }

    /// 跑一轮同步，把 RoundError（无 Debug）转成可读错误。
    fn run_round(
        client: &mut Client,
        map: &mut Mapping,
        items: &[ItemView],
        dirty: &HashMap<u64, i64>,
    ) -> Result<(Vec<ApplyOp>, HashSet<u64>), String> {
        let mut removed = HashSet::new();
        let mut ops = Vec::new();
        sync_once(client, map, items, dirty, &HashSet::new(), &mut removed, &mut ops).map_err(|e| match e {
            RoundError::Unauthorized => "口令无效（401）".to_string(),
            RoundError::RateLimit => "触发限流".to_string(),
            RoundError::Aborted(s) => format!("同步中止：{s}"),
        })?;
        Ok((ops, removed))
    }

    /// 取第一个清单 id 作为测试落点（`GET /project` 不返回收件箱，此处只会是普通清单）。
    fn first_project(client: &mut Client) -> Result<String, String> {
        let projects = client.get_projects().map_err(|e| format!("获取清单失败：{e:?}"))?;
        projects.first().map(|p| p.id.clone()).ok_or_else(|| "测试账号下没有清单".to_string())
    }

    /// 测试清单：优先 `DAOZAI_DIDA_TEST_PROJECT` 指定的清单名，未设置时取第一个清单。
    fn test_project(client: &mut Client) -> Result<String, String> {
        let projects = client.get_projects().map_err(|e| format!("获取清单失败：{e:?}"))?;
        let Some(name) = std::env::var("DAOZAI_DIDA_TEST_PROJECT").ok().map(|value| value.trim().to_string()).filter(|name| !name.is_empty()) else {
            return projects.first().map(|p| p.id.clone()).ok_or_else(|| "测试账号下没有清单".to_string());
        };
        projects.iter().find(|project| project.name == name).map(|project| project.id.clone())
            .ok_or_else(|| format!("测试账号下找不到清单「{name}」"))
    }

    /// best-effort 清理：删除测试期间创建的任务，失败不中断。
    fn cleanup(client: &mut Client, tasks: &[(String, String)]) {
        for (project_id, task_id) in tasks {
            if let Err(e) = client.delete_task(project_id, task_id) {
                // 清理失败（含限流 500）不中断，但打印残留供人工清理。
                eprintln!("[e2e cleanup] 残留待清理 project={project_id} task={task_id} err={e:?}");
            }
        }
    }

    /// 向收件箱 POST 一条种子任务，从响应推导 inbox id（`GET /project` 不返回收件箱）。
    /// 返回 `(inbox_id, seed_task_id)`。
    fn inbox_id_via_seed(client: &mut Client) -> Result<(String, String), String> {
        let body = serde_json::json!({ "title": unique("e2e-收件箱种子") });
        let value = client.call("POST", "/task", Some(body)).map_err(|e| format!("种子任务 POST 失败：{e:?}"))?;
        let task = RemoteTask::parse(&value).ok_or("种子任务响应缺少 id")?;
        if task.project_id.is_empty() {
            return Err("种子任务未落到收件箱（projectId 为空）".to_string());
        }
        Ok((task.project_id.clone(), task.id.clone()))
    }

    /// 测试 1（滴答 → 本地）：滴答端新建 → 回流为本地 Upsert（create_if_missing=true）。
    #[test]
    #[ignore]
    fn remote_new_task_flows_to_local_upsert() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let title = unique("e2e-远端新建");
        let created = client.create_task(&project_id, &title, None).map_err(|e| format!("创建远端任务失败：{e:?}"))?;
        let task_id = created.id.clone();

        let mut map = Mapping::default();
        let (ops, _) = run_round(&mut client, &mut map, &[], &HashMap::new())?;

        let found = ops.iter().any(|op| {
            matches!(op, ApplyOp::Upsert { title: t, create_if_missing: true, .. } if t == &title)
        });
        cleanup(&mut client, &[(project_id, task_id)]);
        assert!(found, "滴答新建任务应回流为本地 Upsert，实际 ops 不含该标题");
        Ok(())
    }

    /// 测试 2（本地 → 滴答）：本地新建 → POST 到指定清单 + 回写 Bound。
    #[test]
    #[ignore]
    fn local_new_task_posts_and_binds() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let local_id = 900_000_u64;
        let items = vec![ItemView {
            id: local_id,
            text: unique("e2e-本地上传"),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: Some(project_id.clone()),
        }];

        let mut map = Mapping::default();
        let (ops, _) = run_round(&mut client, &mut map, &items, &HashMap::new())?;

        let entry = map.map.get(&local_id).ok_or("本地新建应写入映射表")?;
        let bound = ops.iter().any(|op| {
            matches!(op, ApplyOp::Bound { local_id: id, project_id: p } if *id == local_id && p == &project_id)
        });
        cleanup(&mut client, &[(entry.project_id.clone(), entry.task_id.clone())]);
        assert!(!entry.task_id.is_empty(), "本地新建应 POST 成功拿到 taskId");
        assert!(bound, "本地新建成功应回写 Bound 清单绑定");
        Ok(())
    }

    /// 测试 9（2026-11-30 线上回归）：新建后立刻设时间——服务端 POST 落库时间
    /// 晚于本地 dirty stamp 时，本地 due 仍必须上行。
    /// 旧实现用 `entry.local_modified` 当门禁，判定「本地不比远端新」直接返回，
    /// 滴答侧就永远停在无时间（线上 sjdb 就是此现场）。
    #[test]
    #[ignore]
    fn due_set_right_after_create_still_uploads() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let local_id = 900_007_u64;
        // 模拟「本地改动发生在 10 分钟前、POST 刚重试成功」：stamp 早于服务端 modified。
        let stale_stamp = now_epoch() - 600;
        let mut item = ItemView {
            id: local_id,
            text: unique("e2e-建后立刻设时间"),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: Some(project_id.clone()),
        };

        let mut map = Mapping::default();
        let dirty = HashMap::from([(local_id, stale_stamp)]);
        run_round(&mut client, &mut map, &[item.clone()], &dirty)?;
        let (task_id, bound_project) = {
            let entry = map.map.get(&local_id).ok_or("首次 POST 应写入映射表")?;
            (entry.task_id.clone(), entry.project_id.clone())
        };
        if task_id.is_empty() {
            return Err("首次 POST 未拿到 taskId".into());
        }
        let remote_after_create = map.map[&local_id].remote_modified;
        assert!(remote_after_create > stale_stamp, "前置条件：服务端落库时间应晚于本地 stamp");

        // 用户立刻在时间轮上按「完成」：只改 due，dirty 仍是那个更早的 stamp。
        item.due = Some("2026-12-05 15:00".into());
        run_round(&mut client, &mut map, &[item.clone()], &dirty)?;

        let tasks = client
            .get_tasks(&format!("/project/{bound_project}/data"))
            .map_err(|e| format!("读取清单任务失败：{e:?}"))?;
        let due = tasks.iter().find(|t| t.id == task_id).and_then(|t| t.due.clone());
        cleanup(&mut client, &[(bound_project, task_id)]);
        assert_eq!(
            due.as_deref(),
            Some("2026-12-05 15:00"),
            "本地设的时间必须上行，不能被「本地不比远端新」挡死"
        );
        Ok(())
    }

    /// 测试 3：本地勾选 → complete + 拆映射，滴答端进已完成列表、不再回流。
    #[test]
    #[ignore]
    fn local_complete_detaches_mapping_without_delete() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let local_id = 900_001_u64;
        let title = unique("e2e-勾选");
        let items = vec![ItemView {
            id: local_id,
            text: title.clone(),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: Some(project_id.clone()),
        }];

        let mut map = Mapping::default();
        let _ = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        let task_id = map.map.get(&local_id).map(|e| e.task_id.clone()).ok_or("上传后应拿到 taskId")?;

        // 勾选：done_for=true，模拟本地 toggle 后的下一轮。
        let done_items = vec![ItemView {
            id: local_id,
            text: title,
            due: None,
            repeat: 0,
            done_for: true,
            project_id: Some(project_id.clone()),
        }];
        let _ = run_round(&mut client, &mut map, &done_items, &HashMap::new())?;

        let detached = map.detached.contains(&task_id);
        let still_mapped = map.map.contains_key(&local_id);
        let remaining = client.get_tasks(&format!("/project/{project_id}/data")).map_err(|e| format!("拉取任务失败：{e:?}"))?;
        let in_data = remaining.iter().any(|t| t.id.as_str() == task_id.as_str());

        cleanup(&mut client, &[(project_id, task_id)]);
        assert!(detached, "勾选完成后 taskId 应进防回流集合");
        assert!(!still_mapped, "勾选完成后映射应拆除");
        assert!(!in_data, "勾选完成后滴答端任务应进入已完成列表（data 里消失）");
        Ok(())
    }

    /// 测试 4：滴答端删除 → 连续两周期缺失后本地物理移除。
    #[test]
    #[ignore]
    fn remote_delete_removes_local_after_two_cycles() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let local_id = 900_002_u64;
        let items = vec![ItemView {
            id: local_id,
            text: unique("e2e-远端删"),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: Some(project_id.clone()),
        }];

        let mut map = Mapping::default();
        let _ = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        let task_id = map.map.get(&local_id).map(|e| e.task_id.clone()).ok_or("上传后应拿到 taskId")?;

        // 滴答端删除该任务。
        client.delete_task(&project_id, &task_id).map_err(|e| format!("删除远端任务失败：{e:?}"))?;

        // 第一轮：仅标记待确认消失，不立即移除。
        let (ops1, _) = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        assert!(ops1.iter().all(|op| !matches!(op, ApplyOp::Remove { .. })), "第一轮不应立即移除");
        assert!(map.map.contains_key(&local_id), "第一轮本地任务仍应在映射中");

        // 第二轮：UI 已物理删除（items 不再含该 id），连续缺失 → 下发 Remove。
        let (ops2, _) = run_round(&mut client, &mut map, &[], &HashMap::new())?;
        let removed = ops2.iter().any(|op| matches!(op, ApplyOp::Remove { local_id: id } if *id == local_id));
        assert!(removed, "连续两周期缺失应移除本地任务");
        Ok(())
    }

    /// 测试 7（回归）：滴答端勾选完成后，本地快照仍含该条目时不得再 POST 出副本。
    #[test]
    #[ignore]
    fn remote_complete_does_not_recreate_task() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = test_project(&mut client)?;
        let local_id = 900_005_u64;
        let title = unique("e2e-勾选不重建");
        let items = vec![ItemView {
            id: local_id,
            text: title.clone(),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: Some(project_id.clone()),
        }];
        let mut map = Mapping::default();
        let _ = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        let task_id = map.map.get(&local_id).map(|entry| entry.task_id.clone()).ok_or("上传后应拿到 taskId")?;

        // 模拟用户在滴答端勾选：完成后 data 不再返回该任务。
        client.complete_task(&project_id, &task_id).map_err(|e| format!("勾选远端任务失败：{e:?}"))?;

        // 第一轮：只标记待确认消失；本地快照仍含该条目。
        let _ = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        assert!(map.map.contains_key(&local_id), "第一轮不应移除映射");

        // 第二轮：映射移除并下发 Remove；快照仍含该条目，绝不能因此再 POST 一条。
        let (ops, removed) = run_round(&mut client, &mut map, &items, &HashMap::new())?;
        let remaining = client.get_tasks(&format!("/project/{project_id}/data")).map_err(|e| format!("拉取任务失败：{e:?}"))?;
        let duplicates: Vec<String> = remaining.iter().filter(|task| task.title == title).map(|task| task.id.clone()).collect();
        // 修复前会残留副本；先清理再断言，避免污染测试清单。
        for id in &duplicates {
            let _ = client.delete_task(&project_id, id);
        }
        cleanup(&mut client, &[(project_id, task_id)]);
        assert!(removed.contains(&local_id), "第二轮应判定本地任务移除");
        assert!(ops.iter().any(|op| matches!(op, ApplyOp::Remove { local_id: id } if *id == local_id)), "第二轮应下发 Remove");
        assert!(duplicates.is_empty(), "滴答端不得出现同标题副本：{duplicates:?}");
        Ok(())
    }

    /// 测试 5：本地新建无 projectId → 落到收件箱，而非第一个清单。
    #[test]
    #[ignore]
    fn local_new_task_lands_in_inbox_when_no_project_id() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let (inbox_id, seed_task_id) = inbox_id_via_seed(&mut client)?;

        let local_id = 900_003_u64;
        let items = vec![ItemView {
            id: local_id,
            text: unique("e2e-收件箱落点"),
            due: None,
            repeat: 0,
            done_for: false,
            project_id: None,
        }];

        let mut map = Mapping::default();
        let (ops, _) = run_round(&mut client, &mut map, &items, &HashMap::new())?;

        let entry = map.map.get(&local_id).ok_or("本地新建应写入映射表")?;
        let bound_inbox = ops.iter().any(|op| {
            matches!(op, ApplyOp::Bound { local_id: id, project_id: p } if *id == local_id && p == &inbox_id)
        });
        // 先清理再断言：断言失败 panic 时 seed 与上传任务也会被清理，不残留。
        cleanup(&mut client, &[(inbox_id.clone(), entry.task_id.clone()), (inbox_id.clone(), seed_task_id)]);
        assert_eq!(entry.project_id, inbox_id, "无 projectId 的本地新建应落到收件箱");
        assert!(bound_inbox, "Bound 应回写收件箱清单 id");
        Ok(())
    }

    /// 测试 6：历史已完成（无映射 + done_for）不 POST、不写映射、不回写 Bound。
    #[test]
    #[ignore]
    fn historical_completed_task_is_not_uploaded() -> Result<(), String> {
        let mut client = Client::new(token()?);
        let project_id = first_project(&mut client)?;
        let local_id = 900_004_u64;
        let items = vec![ItemView {
            id: local_id,
            text: unique("e2e-历史已完成"),
            due: None,
            repeat: 0,
            done_for: true,
            project_id: Some(project_id.clone()),
        }];

        let mut map = Mapping::default();
        let (ops, _) = run_round(&mut client, &mut map, &items, &HashMap::new())?;

        // 若有残留（bug 导致误 POST），best-effort 清理。
        if let Some(entry) = map.map.get(&local_id) {
            cleanup(&mut client, &[(entry.project_id.clone(), entry.task_id.clone())]);
        }

        assert!(map.map.get(&local_id).is_none(), "历史已完成任务不应 POST 也不应写映射");
        assert!(ops.iter().all(|op| !matches!(op, ApplyOp::Bound { local_id: id, .. } if *id == local_id)), "不应回写 Bound");
        Ok(())
    }
}