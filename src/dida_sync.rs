//! Dida365 Open API v1. Only the worker owns the sync file. The UI owns native
//! todos and calendar entries and applies a delta against its snapshot revision.
use crate::model::{self, TodoItem, REPEAT_ALL};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use chrono_tz::Tz;
use ring::digest;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVICE_NAME: &str = "Daozai.Dida365";
pub const ACCOUNT_NAME: &str = "api_token";
pub const DEFAULT_BASE_URL: &str = "https://api.dida365.com/open/v1";

#[cfg(windows)]
pub mod secrets {
    use super::{ACCOUNT_NAME, SERVICE_NAME};

    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE_NAME, ACCOUNT_NAME)
            .map_err(|_| crate::tr!("Windows 凭据管理器不可用", "Windows Credential Manager is unavailable").into())
    }

    pub fn save(token: &str) -> Result<(), String> {
        entry()?.set_password(token)
            .map_err(|_| crate::tr!("无法保存滴答清单密钥", "Could not save the Dida365 token").into())
    }

    pub fn load() -> Result<String, String> {
        entry()?.get_password()
            .map_err(|_| crate::tr!("请重新连接滴答清单", "Please reconnect to Dida365").into())
    }

    pub fn delete() {
        if let Ok(entry) = entry() {
            let _ = entry.delete_credential();
        }
    }

    pub fn has_token() -> bool {
        load().is_ok_and(|value| !value.is_empty())
    }
}

#[cfg(not(windows))]
pub mod secrets {
    fn unsupported() -> String {
        crate::tr!("仅可在 Windows 上保存密钥", "Tokens can only be saved on Windows").into()
    }
    pub fn save(_token: &str) -> Result<(), String> { Err(unsupported()) }
    pub fn load() -> Result<String, String> { Err(unsupported()) }
    pub fn delete() {}
    pub fn has_token() -> bool { false }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidaProject {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEvent {
    pub uid: String,
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub reminder: Option<u32>,
    pub join: Option<String>,
}

impl LocalEvent {
    pub(crate) fn from_entry(entry: &crate::local_calendar::Entry) -> Self {
        let event = &entry.event;
        Self {
            uid: event.uid.clone(),
            title: event.title.clone(),
            start: event.start,
            end: event.end.unwrap_or(event.start + 3600),
            all_day: event.all_day,
            reminder: entry.reminder,
            join: event.join.clone(),
        }
    }

    pub(crate) fn to_entry(&self) -> crate::local_calendar::Entry {
        let at = DateTime::from_timestamp(self.start, 0)
            .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
            .unwrap_or_default();
        crate::local_calendar::Entry {
            event: crate::mail::Meeting {
                uid: self.uid.clone(),
                title: self.title.clone(),
                start: self.start,
                end: Some(self.end),
                all_day: self.all_day,
                join: self.join.clone(),
                at,
            },
            reminder: self.reminder,
        }
    }
}

impl From<&crate::local_calendar::Entry> for LocalEvent {
    fn from(entry: &crate::local_calendar::Entry) -> Self { Self::from_entry(entry) }
}

impl From<&LocalEvent> for crate::local_calendar::Entry {
    fn from(event: &LocalEvent) -> Self { event.to_entry() }
}

#[derive(Clone, Debug)]
pub struct LocalSnapshot {
    pub rev: u64,
    /// Assign and persist a unique sync_id on each eligible todo before enqueueing.
    /// A worker receiving a copy cannot safely identify two identical unkeyed rows.
    pub todos: Vec<TodoItem>,
    pub events: Vec<LocalEvent>,
    pub today: String,
}

#[derive(Clone, Debug, Default)]
pub struct LocalDelta {
    pub todo_upserts: Vec<TodoItem>,
    pub todo_deletes: Vec<String>,
    pub event_upserts: Vec<LocalEvent>,
    pub event_deletes: Vec<String>,
}

impl LocalDelta {
    pub fn is_empty(&self) -> bool {
        self.todo_upserts.is_empty() && self.todo_deletes.is_empty()
            && self.event_upserts.is_empty() && self.event_deletes.is_empty()
    }
}

// TodoItem also carries local-only provenance and reminder state. Compare the
// entire delivered value, even though those fields do not participate in sync.
impl PartialEq for LocalDelta {
    fn eq(&self, other: &Self) -> bool {
        self.todo_deletes == other.todo_deletes && self.event_deletes == other.event_deletes
            && self.event_upserts == other.event_upserts
            && self.todo_upserts.len() == other.todo_upserts.len()
            && self.todo_upserts.iter().zip(&other.todo_upserts).all(|(a, b)| {
                a.sync_id == b.sync_id && a.text == b.text && a.done_on == b.done_on
                    && a.due == b.due && a.repeat == b.repeat && a.reminded == b.reminded
                    && a.reminded_on == b.reminded_on && a.request_id == b.request_id
                    && a.message_id == b.message_id && a.source_image == b.source_image
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncConfig {
    pub default_project: String,
    pub timezone: String,
}

pub fn default_timezone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "Asia/Shanghai".to_string())
}

pub enum Event {
    TokenTested { ok: bool, message: String, projects: Vec<DidaProject> },
    Synced { base_rev: u64, delta: LocalDelta, projects: Vec<DidaProject>, status: String, at: String },
    Failed { message: String, auth_failed: bool },
    Disconnected,
}

#[derive(Default)]
pub struct UiState {
    pub connected: bool,
    pub token_input: String,
    pub show_token: bool,
    pub editing_token: bool,
    pub testing: bool,
    pub syncing: bool,
    pub projects: Vec<DidaProject>,
    pub last_sync: String,
    pub status: String,
    pub error: String,
}

impl UiState {
    pub fn load() -> Self {
        #[derive(Deserialize)]
        struct Cache { projects: Vec<DidaProject> }
        let projects = fs::read(state_path()).ok()
            .and_then(|bytes| serde_json::from_slice::<Cache>(&bytes).ok())
            .map(|cache| cache.projects).unwrap_or_default();
        Self {
            connected: secrets::has_token(),
            projects,
            ..Self::default()
        }
    }
}

pub fn generate_local_todo_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("td-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn is_completed_one_off(todo: &TodoItem) -> bool {
    !todo.is_repeating() && todo.done_on.is_some()
}

pub fn local_fingerprint(todos: &[TodoItem], events: &[LocalEvent]) -> u64 {
    // Length prefixes distinguish adjacent fields, None and an empty string.
    let mut hash = 0xcbf29ce484222325_u64;
    let mut feed = |bytes: &[u8]| {
        for byte in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
    };
    for todo in todos {
        feed(&[b'T', todo.repeat, todo.sync_id.is_some() as u8, todo.done_on.is_some() as u8,
            todo.due.is_some() as u8]);
        feed(todo.sync_id.as_deref().unwrap_or_default().as_bytes());
        feed(todo.text.as_bytes());
        feed(todo.done_on.as_deref().unwrap_or_default().as_bytes());
        feed(todo.due.as_deref().unwrap_or_default().as_bytes());
    }
    for event in events {
        feed(&[b'E', event.all_day as u8, event.reminder.is_some() as u8, event.join.is_some() as u8]);
        feed(event.uid.as_bytes());
        feed(event.title.as_bytes());
        feed(&event.start.to_le_bytes());
        feed(&event.end.to_le_bytes());
        feed(&event.reminder.unwrap_or_default().to_le_bytes());
        feed(event.join.as_deref().unwrap_or_default().as_bytes());
    }
    hash
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidaTask {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub status: i32,
    pub start_date: Option<String>,
    pub due_date: Option<String>,
    pub is_all_day: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<serde_json::Value>>,
    pub repeat_flag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_from: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminders: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i64>,
    #[serde(skip_serializing)]
    pub etag: Option<String>,
    #[serde(skip_serializing)]
    pub modified_time: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct DidaProjectData {
    pub project: Option<DidaProject>,
    #[serde(default)]
    pub tasks: Vec<DidaTask>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    Auth(String),
    RateLimited,
    Offline(String),
    Other(String),
}

impl ApiError {
    fn offline() -> Self {
        Self::Offline(crate::tr!("无法连接滴答清单，请检查网络", "Could not reach Dida365. Check your connection").into())
    }

    fn invalid_response() -> Self {
        Self::Other(crate::tr!("无法识别滴答清单返回的数据", "Could not read the response from Dida365").into())
    }

    fn message(&self) -> String {
        match self {
            Self::Auth(s) | Self::Offline(s) | Self::Other(s) => s.clone(),
            Self::RateLimited => crate::tr!("滴答清单请求过于频繁，请稍后重试", "Too many requests to Dida365. Try again later").into(),
        }
    }
}

pub trait DidaApi {
    fn list_projects(&mut self) -> Result<Vec<DidaProject>, ApiError>;
    fn get_project_data(&mut self, project_id: &str) -> Result<DidaProjectData, ApiError>;
    fn get_task(&mut self, project_id: &str, task_id: &str) -> Result<Option<DidaTask>, ApiError>;
    /// An empty successful response is acknowledged, but has no task ID yet.
    fn create_task(&mut self, task: &DidaTask) -> Result<Option<DidaTask>, ApiError>;
    fn update_task(&mut self, task_id: &str, task: &DidaTask) -> Result<(), ApiError>;
    fn complete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError>;
    fn delete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError>;
}

// Deliberately no Debug or Serialize on any type holding the bearer token.
pub struct HttpDidaApi {
    agent: ureq::Agent,
    token: String,
}

impl HttpDidaApi {
    pub fn new(token: impl Into<String>) -> Self {
        let agent = crate::updates::http_agent_builder()
            .unwrap_or_else(|_| ureq::AgentBuilder::new())
            .timeout(Duration::from_secs(15)).redirects(0).build();
        Self { agent, token: token.into() }
    }

    fn request(&self, method: &str, path: &str, body: Option<&DidaTask>, allow_missing: bool)
        -> Result<Option<ureq::Response>, ApiError>
    {
        if self.token.is_empty() || !self.token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ApiError::Auth(crate::tr!("请检查滴答清单密钥", "Check your Dida365 token").into()));
        }
        let request = self.agent.request(method, &format!("{DEFAULT_BASE_URL}{path}"))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Accept", "application/json");
        let result = match body {
            Some(task) => {
                let bytes = serde_json::to_vec(task).map_err(|_| ApiError::invalid_response())?;
                request.set("Content-Type", "application/json").send_bytes(&bytes)
            }
            None => request.call(),
        };
        let response = match result {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(_)) => return Err(ApiError::offline()),
        };
        match response.status() {
            200..=299 => Ok(Some(response)),
            404 if allow_missing => Ok(None),
            401 | 403 => Err(ApiError::Auth(crate::tr!("滴答清单密钥无效，请重新连接", "Dida365 rejected the token. Please reconnect").into())),
            429 => Err(ApiError::RateLimited),
            code => {
                if code == 500 {
                    let mut bytes = Vec::new();
                    response.into_reader().take(65536).read_to_end(&mut bytes).map_err(|_| ApiError::offline())?;
                    if String::from_utf8_lossy(&bytes).contains("exceed_query_limit") {
                        return Err(ApiError::RateLimited);
                    }
                }
                Err(ApiError::Other(crate::tr!("滴答清单请求失败（{code}）", "Dida365 request failed ({code})";)))
            }
        }
    }

    fn json<T: serde::de::DeserializeOwned>(&self, path: &str, allow_missing: bool) -> Result<Option<T>, ApiError> {
        self.request("GET", path, None, allow_missing)?.map(|r| {
            serde_json::from_reader(r.into_reader()).map_err(|e| {
                if e.is_io() { ApiError::offline() } else { ApiError::invalid_response() }
            })
        }).transpose()
    }
}

fn segment(id: &str) -> Result<&str, ApiError> {
    if !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
        Ok(id)
    } else {
        Err(ApiError::invalid_response())
    }
}

fn task_path(project: &str, id: &str) -> Result<String, ApiError> {
    Ok(format!("/project/{}/task/{}", segment(project)?, segment(id)?))
}

impl DidaApi for HttpDidaApi {
    fn list_projects(&mut self) -> Result<Vec<DidaProject>, ApiError> {
        self.json("/project", false)?.ok_or_else(ApiError::invalid_response)
    }

    fn get_project_data(&mut self, project_id: &str) -> Result<DidaProjectData, ApiError> {
        self.json(&format!("/project/{}/data", segment(project_id)?), false)?
            .ok_or_else(ApiError::invalid_response)
    }

    fn get_task(&mut self, project_id: &str, task_id: &str) -> Result<Option<DidaTask>, ApiError> {
        self.json(&task_path(project_id, task_id)?, true)
    }

    fn create_task(&mut self, task: &DidaTask) -> Result<Option<DidaTask>, ApiError> {
        let mut payload = task.clone();
        payload.id.clear();
        if payload.project_id == "inbox" { payload.project_id.clear(); }
        normalize_dates(&mut payload)?;
        let response = self.request("POST", "/task", Some(&payload), false)?
            .ok_or_else(ApiError::invalid_response)?;
        let location = response.header("Location").and_then(|s| s.rsplit_once("/task/").map(|(_, id)| id))
            .and_then(|id| segment(id).ok()).map(str::to_owned);
        let mut bytes = Vec::new();
        response.into_reader().read_to_end(&mut bytes).map_err(|_| ApiError::offline())?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(location.map(|id| DidaTask { id, ..payload }));
        }
        let task: DidaTask = serde_json::from_slice(&bytes).map_err(|_| ApiError::invalid_response())?;
        segment(&task.id)?;
        Ok(Some(task))
    }

    fn update_task(&mut self, task_id: &str, task: &DidaTask) -> Result<(), ApiError> {
        let mut payload = task.clone();
        payload.id = segment(task_id)?.to_owned();
        segment(&payload.project_id)?;
        normalize_dates(&mut payload)?;
        let _ = self.request("POST", &format!("/task/{task_id}"), Some(&payload), false)?;
        Ok(())
    }

    fn complete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError> {
        let _ = self.request("POST", &format!("{}/complete", task_path(project_id, task_id)?), None, false)?;
        Ok(())
    }

    fn delete_task(&mut self, project_id: &str, task_id: &str) -> Result<(), ApiError> {
        let _ = self.request("DELETE", &task_path(project_id, task_id)?, None, true)?;
        Ok(())
    }
}

const WIRE_DATE: &str = "%Y-%m-%dT%H:%M:%S%z";
const LOCAL_DATE: &str = "%Y-%m-%d %H:%M";
const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

fn parse_date(raw: &str) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f%z")
        .or_else(|_| DateTime::parse_from_rfc3339(raw)).ok()
}

fn normalize_dates(task: &mut DidaTask) -> Result<(), ApiError> {
    // An untouched remote date may have fractions or a colon in its offset.
    for raw in [&mut task.start_date, &mut task.due_date].into_iter().flatten() {
        *raw = parse_date(raw).ok_or_else(invalid_date)?.format(WIRE_DATE).to_string();
    }
    Ok(())
}

fn timestamp(date: Option<&str>) -> Option<i64> {
    date.and_then(parse_date).map(|dt| dt.timestamp())
}

fn invalid_date() -> ApiError {
    ApiError::Other(crate::tr!("请检查待办或日程的日期和时区", "Check the date and time zone for this task or event").into())
}

fn wire_time(seconds: i64, tz: Tz) -> Result<String, ApiError> {
    let dt = DateTime::from_timestamp(seconds, 0).ok_or_else(invalid_date)?;
    Ok(dt.with_timezone(&tz).format(WIRE_DATE).to_string())
}

fn wire_due(due: &str, tz: Tz) -> Result<String, ApiError> {
    let dt = NaiveDateTime::parse_from_str(due, LOCAL_DATE).map_err(|_| invalid_date())?;
    Ok(dt.and_local_timezone(tz).earliest().ok_or_else(invalid_date)?.format(WIRE_DATE).to_string())
}

fn repeat_mask(raw: Option<&str>) -> u8 {
    let Some(rule) = raw else { return 0 };
    let mut freq = "";
    let mut mask = 0;
    for field in rule.strip_prefix("RRULE:").unwrap_or(rule).split(';') {
        match field.split_once('=') {
            Some(("FREQ", value)) => freq = value,
            Some(("BYDAY", days)) => {
                for day in days.split(',') {
                    let Some(i) = WEEKDAYS.iter().position(|&d| d == day) else { return 0 };
                    mask |= 1 << i;
                }
            }
            _ => {}
        }
    }
    match freq {
        "DAILY" => REPEAT_ALL,
        "WEEKLY" => mask,
        _ => 0,
    }
}

fn repeat_flag(mask: u8) -> Option<String> {
    match mask & REPEAT_ALL {
        0 => None,
        REPEAT_ALL => Some("RRULE:FREQ=DAILY;INTERVAL=1".into()),
        bits => {
            let days: Vec<_> = WEEKDAYS.iter().enumerate()
                .filter_map(|(i, &day)| (bits & (1 << i) != 0).then_some(day)).collect();
            Some(format!("RRULE:FREQ=WEEKLY;BYDAY={}", days.join(",")))
        }
    }
}

fn reminder_minutes(raw: &str) -> Option<u32> {
    match raw {
        "TRIGGER:PT0S" | "TRIGGER:PT0M" => Some(0),
        _ => raw.strip_prefix("TRIGGER:-PT")?.strip_suffix('M')?.parse().ok(),
    }
}

fn trigger(minutes: u32) -> String {
    if minutes == 0 { "TRIGGER:PT0S".into() } else { format!("TRIGGER:-PT{minutes}M") }
}

// Dida's all-day due date includes the last day. Either date can stand alone.
fn block_bounds(task: &DidaTask) -> Option<(i64, i64)> {
    let start = timestamp(task.start_date.as_deref());
    let due = timestamp(task.due_date.as_deref());
    if task.is_all_day == Some(true) {
        let start = start.or(due)?;
        return Some((start, due.unwrap_or(start)));
    }
    let (start, end) = (start?, due?);
    (start < end).then_some((start, end))
}

pub fn is_time_block(task: &DidaTask) -> bool {
    block_bounds(task).is_some()
}

fn all_day_dates(start: i64, last: i64, tz: Tz) -> Option<(NaiveDate, NaiveDate)> {
    let first = DateTime::from_timestamp(start, 0)?.with_timezone(&tz).date_naive();
    let last = DateTime::from_timestamp(last, 0)?.with_timezone(&tz).date_naive();
    Some((first, last.max(first)))
}

fn midnight(day: NaiveDate, tz: Tz) -> Option<DateTime<Tz>> {
    day.and_hms_opt(0, 0, 0)?.and_local_timezone(tz).earliest()
}

fn block_times(task: &DidaTask, tz: Tz) -> Option<(i64, i64)> {
    let (start, due) = block_bounds(task)?;
    if task.is_all_day != Some(true) { return Some((start, due)); }
    let (first, last) = all_day_dates(start, due, tz)?;
    // Advance the calendar date, since a local day need not last 24 hours.
    let start = midnight(first, tz)?.timestamp();
    let end = midnight(last.succ_opt()?, tz)?.timestamp();
    (start < end).then_some((start, end))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LocalKind { Todo, Event }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingOp { Create, Update, Complete, Delete }

// This projection is common to both sides. Keep the actual ancestor as well as
// its digest: a hash alone cannot tell which side edited an individual field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Schedule {
    Todo { due: Option<String>, repeat: u8 },
    Event { start: i64, end: i64, all_day: bool, reminder: Option<u32> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Shared {
    title: String,
    schedule: Schedule,
    done: bool,
}

impl Shared {
    fn kind(&self) -> LocalKind {
        match self.schedule {
            Schedule::Todo { .. } => LocalKind::Todo,
            Schedule::Event { .. } => LocalKind::Event,
        }
    }

    fn remote(task: &DidaTask, tz: Tz) -> Self {
        let all_day = task.is_all_day.unwrap_or(false);
        let schedule = if let Some((start, end)) = block_times(task, tz) {
            Schedule::Event {
                start, end, all_day,
                reminder: task.reminders.iter().flatten().find_map(|r| reminder_minutes(r)),
            }
        } else {
            let due = if all_day { None } else {
                task.due_date.as_deref().and_then(parse_date)
                    .or_else(|| task.start_date.as_deref().and_then(parse_date))
                    .map(|dt| dt.with_timezone(&tz).format(LOCAL_DATE).to_string())
            };
            Schedule::Todo { due, repeat: repeat_mask(task.repeat_flag.as_deref()) }
        };
        Self { title: task.title.clone(), schedule, done: task.status == 2 }
    }

    fn hash(&self) -> String {
        // Struct field order is fixed. No maps, local IDs, firing flags or
        // server metadata participate in this canonical representation.
        use std::fmt::Write;
        let bytes = serde_json::to_vec(self).expect("serializable sync fields");
        let mut hex = String::with_capacity(64);
        for byte in digest::digest(&digest::SHA256, &bytes).as_ref() {
            write!(&mut hex, "{byte:02x}").expect("writing to String");
        }
        hex
    }

    fn merge(base: &Self, local: &Self, remote: &Self) -> Self {
        fn pick<T: Clone + PartialEq>(base: &T, local: &T, remote: &T) -> T {
            if local == base { remote.clone() } else { local.clone() }
        }
        let schedule = match (&base.schedule, &local.schedule, &remote.schedule) {
            (Schedule::Todo { due: bd, repeat: br }, Schedule::Todo { due: ld, repeat: lr },
                Schedule::Todo { due: rd, repeat: rr }) => Schedule::Todo {
                    due: pick(bd, ld, rd), repeat: pick(br, lr, rr),
                },
            (Schedule::Event { start: bs, end: be, all_day: ba, reminder: br },
                Schedule::Event { start: ls, end: le, all_day: la, reminder: lr },
                Schedule::Event { start: rs, end: re, all_day: ra, reminder: rr }) => {
                let (start, end) = (pick(bs, ls, rs), pick(be, le, re));
                // Two valid independent moves can otherwise produce an inverted event.
                let (start, end) = if start < end { (start, end) } else { (*ls, *le) };
                Schedule::Event { start, end, all_day: pick(ba, la, ra), reminder: pick(br, lr, rr) }
            }
            _ => pick(&base.schedule, &local.schedule, &remote.schedule),
        };
        Self {
            title: pick(&base.title, &local.title, &remote.title),
            schedule,
            done: pick(&base.done, &local.done, &remote.done),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CreateReceipt {
    sent: Shared,
    previous_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncMapping {
    pub local_kind: LocalKind,
    pub local_id: String,
    pub dida_task_id: Option<String>,
    pub project_id: String,
    pub base_hash: String,
    pub remote_etag: Option<String>,
    pub remote_modified: Option<String>,
    pub remote_content: Option<String>,
    pub remote_desc: Option<String>,
    pub remote_priority: Option<i32>,
    pub remote_tags: Option<Vec<String>>,
    pub remote_items: Option<Vec<serde_json::Value>>,
    pub remote_repeat_flag: Option<String>,
    pub remote_repeat_from: Option<serde_json::Value>,
    pub remote_reminders: Option<Vec<String>>,
    pub remote_sort_order: Option<i64>,
    pub remote_start_raw: Option<String>,
    pub remote_due_raw: Option<String>,
    pub remote_is_all_day: Option<bool>,
    pub last_known_done: bool,
    pub last_remote_due: Option<i64>,
    pub pending_op: Option<PendingOp>,
    pub tombstone: bool,
    pub tombstone_at: Option<i64>,
    base: Option<Shared>,
    // Dida can reuse the same open ID immediately after /complete.
    advanced_on: Option<String>,
    pending_done_on: Option<String>,
    // Acknowledged writes must not be replayed if the following GET fails.
    completion_pending_read: Option<String>,
    create_receipt: Option<CreateReceipt>,
}

impl SyncMapping {
    fn new(kind: LocalKind, id: String, project: String) -> Self {
        Self {
            local_kind: kind, local_id: id, project_id: project, dida_task_id: None,
            base_hash: String::new(), base: None, pending_op: Some(PendingOp::Create),
            remote_etag: None, remote_modified: None, remote_content: None, remote_desc: None,
            remote_priority: None, remote_tags: None, remote_items: None, remote_repeat_flag: None,
            remote_repeat_from: None, remote_reminders: None, remote_sort_order: None,
            remote_start_raw: None, remote_due_raw: None, remote_is_all_day: None,
            last_known_done: false, last_remote_due: None, tombstone: false, tombstone_at: None,
            advanced_on: None, pending_done_on: None, completion_pending_read: None, create_receipt: None,
        }
    }

    fn remember(&mut self, task: &DidaTask, base: Shared) {
        self.dida_task_id = Some(task.id.clone());
        if !task.project_id.is_empty() { self.project_id.clone_from(&task.project_id); }
        self.base_hash = base.hash();
        self.last_known_done = base.done;
        self.base = Some(base);
        self.remote_etag.clone_from(&task.etag);
        self.remote_modified.clone_from(&task.modified_time);
        self.remote_content.clone_from(&task.content);
        self.remote_desc.clone_from(&task.desc);
        self.remote_priority = task.priority;
        self.remote_tags.clone_from(&task.tags);
        self.remote_items.clone_from(&task.items);
        self.remote_repeat_flag.clone_from(&task.repeat_flag);
        self.remote_repeat_from.clone_from(&task.repeat_from);
        self.remote_reminders.clone_from(&task.reminders);
        self.remote_sort_order = task.sort_order;
        self.remote_start_raw.clone_from(&task.start_date);
        self.remote_due_raw.clone_from(&task.due_date);
        self.remote_is_all_day = task.is_all_day;
        self.last_remote_due = timestamp(task.due_date.as_deref());
        self.pending_op = None;
        self.pending_done_on = None;
        self.create_receipt = None;
        self.completion_pending_read = None;
    }

    fn preserved_task(&self) -> DidaTask {
        DidaTask {
            project_id: self.project_id.clone(),
            content: self.remote_content.clone(), desc: self.remote_desc.clone(),
            priority: self.remote_priority, tags: self.remote_tags.clone(), items: self.remote_items.clone(),
            repeat_flag: self.remote_repeat_flag.clone(), repeat_from: self.remote_repeat_from.clone(),
            reminders: self.remote_reminders.clone(), sort_order: self.remote_sort_order,
            start_date: self.remote_start_raw.clone(), due_date: self.remote_due_raw.clone(),
            is_all_day: self.remote_is_all_day,
            ..DidaTask::default()
        }
    }

    fn fill_metadata(&self, task: &mut DidaTask) {
        // Some project listings omit detail fields. Explicit values (including
        // empty strings/arrays) from the latest response always take priority.
        if task.content.is_none() { task.content.clone_from(&self.remote_content); }
        if task.desc.is_none() { task.desc.clone_from(&self.remote_desc); }
        if task.priority.is_none() { task.priority = self.remote_priority; }
        if task.tags.is_none() { task.tags.clone_from(&self.remote_tags); }
        if task.items.is_none() { task.items.clone_from(&self.remote_items); }
        if task.sort_order.is_none() { task.sort_order = self.remote_sort_order; }
        if task.repeat_flag.is_none() && repeat_mask(self.remote_repeat_flag.as_deref()) == 0 {
            task.repeat_flag.clone_from(&self.remote_repeat_flag);
        }
        if task.repeat_flag.is_some() && task.repeat_from.is_none() {
            task.repeat_from.clone_from(&self.remote_repeat_from);
        }
        if task.reminders.is_none() && self.local_kind == LocalKind::Todo {
            task.reminders.clone_from(&self.remote_reminders);
        }
    }

    fn remote_changed(&self, task: &DidaTask, shared: &Shared) -> bool {
        // A note-only edit must also win over a concurrent local deletion.
        self.base_hash != shared.hash() || self.remote_content != task.content
            || self.remote_desc != task.desc || self.remote_priority != task.priority
            || self.remote_tags != task.tags || self.remote_items != task.items
            || self.remote_repeat_flag != task.repeat_flag || self.remote_repeat_from != task.repeat_from
            || self.remote_reminders != task.reminders || self.remote_sort_order != task.sort_order
            || self.remote_is_all_day.unwrap_or(false) != task.is_all_day.unwrap_or(false)
            || timestamp(self.remote_start_raw.as_deref()) != timestamp(task.start_date.as_deref())
            || self.last_remote_due != timestamp(task.due_date.as_deref())
    }

    fn retire(&mut self) {
        self.tombstone = true;
        self.tombstone_at = Some(chrono::Utc::now().timestamp());
        self.pending_op = None;
        self.pending_done_on = None;
        self.completion_pending_read = None;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncStateFile {
    pub version: u32,
    pub inbox_project_id: Option<String>,
    #[serde(default)]
    pub projects: Vec<DidaProject>,
    #[serde(default)]
    pub mappings: Vec<SyncMapping>,
}

impl Default for SyncStateFile {
    fn default() -> Self {
        Self { version: 1, inbox_project_id: None, projects: Vec::new(), mappings: Vec::new() }
    }
}

fn state_path() -> PathBuf {
    model::config_dir().join("dida_sync.json")
}

impl SyncStateFile {
    fn read(path: &Path) -> Result<Self, ApiError> {
        let error = || ApiError::Other(crate::tr!("无法读取滴答清单同步记录", "Could not read the Dida365 sync history").into());
        match fs::read(path) {
            Ok(bytes) => {
                let state: Self = serde_json::from_slice(&bytes).map_err(|_| error())?;
                if state.version != 1 { return Err(error()); }
                Ok(state)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(error()),
        }
    }

    fn save(&self, path: &Path) -> Result<(), ApiError> {
        let error = || ApiError::Other(crate::tr!("无法保存滴答清单同步记录，请检查磁盘空间和权限", "Could not save the Dida365 sync history. Check disk space and permissions").into());
        let body = serde_json::to_vec(self).map_err(|_| error())?;
        if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(|_| error())?; }
        model::atomic_write(path, &body).map_err(|_| error())
    }
}

fn payload(mut task: DidaTask, desired: &Shared, tz: Tz) -> Result<DidaTask, ApiError> {
    let previous = Shared::remote(&task, tz);
    task.title.clone_from(&desired.title);
    // Completion is a separate operation. A deliberate reopen uses status 0.
    if !desired.done { task.status = 0; }
    match &desired.schedule {
        Schedule::Todo { due, repeat } => {
            if !matches!(&previous.schedule, Schedule::Todo { due: old, .. } if old == due) {
                task.start_date = None;
                task.due_date = due.as_deref().map(|d| wire_due(d, tz)).transpose()?;
                task.is_all_day = Some(false);
                task.time_zone = Some(tz.to_string());
            }
            if repeat_mask(task.repeat_flag.as_deref()) != *repeat {
                task.repeat_flag = repeat_flag(*repeat);
                if task.repeat_flag.is_none() { task.repeat_from = None; }
            }
        }
        Schedule::Event { start, end, all_day, reminder } => {
            if start >= end { return Err(invalid_date()); }
            if *all_day {
                // The last second before the exclusive end belongs to the final included day.
                let (first, last) = all_day_dates(*start, *end - 1, tz).ok_or_else(invalid_date)?;
                let wire_day = |day| midnight(day, tz).ok_or_else(invalid_date)
                    .map(|dt| dt.format(WIRE_DATE).to_string());
                task.start_date = Some(wire_day(first)?);
                task.due_date = Some(wire_day(last)?);
            } else {
                task.start_date = Some(wire_time(*start, tz)?);
                task.due_date = Some(wire_time(*end, tz)?);
            }
            task.time_zone = Some(tz.to_string());
            task.is_all_day = Some(*all_day);
            let current = task.reminders.iter().flatten().find_map(|s| reminder_minutes(s));
            if current != *reminder {
                let mut reminders = task.reminders.take().unwrap_or_default();
                if let Some(i) = reminders.iter().position(|s| reminder_minutes(s).is_some()) {
                    reminders.remove(i);
                }
                if let Some(minutes) = reminder { reminders.insert(0, trigger(*minutes)); }
                task.reminders = Some(reminders);
            }
        }
    }
    Ok(task)
}

#[derive(Clone, Copy)]
enum Native<'a> {
    Todo(&'a TodoItem),
    Event(&'a LocalEvent),
}

impl Native<'_> {
    fn shared(self, mapping: &SyncMapping, today: &str) -> Shared {
        match self {
            Self::Todo(todo) => {
                let done = todo.done_for(today) || (todo.done_on.is_some()
                    && (mapping.last_known_done || mapping.pending_done_on == todo.done_on));
                Shared {
                    title: todo.text.clone(),
                    schedule: Schedule::Todo { due: todo.due.clone(), repeat: todo.repeat & REPEAT_ALL },
                    done: done && (todo.done_on != mapping.advanced_on || mapping.last_known_done),
                }
            }
            Self::Event(event) => Shared {
                title: event.title.clone(),
                schedule: Schedule::Event {
                    start: event.start, end: event.end, all_day: event.all_day, reminder: event.reminder,
                },
                // A native event has no checkbox and cannot reopen a completed task.
                done: mapping.last_known_done,
            },
        }
    }
}

type LocalIndex<'a> = HashMap<(LocalKind, String), Native<'a>>;

fn scan<'a>(state: &mut SyncStateFile, cfg: &SyncConfig, snapshot: &'a LocalSnapshot)
    -> Result<LocalIndex<'a>, ApiError>
{
    let mut index = HashMap::new();
    let known: HashMap<_, _> = state.mappings.iter()
        .map(|m| ((m.local_kind, m.local_id.as_str()), m)).collect();
    let mut new_keys = Vec::new();
    let mut insert = |kind: LocalKind, id: &str, item: Native<'a>| {
        let mapping = known.get(&(kind, id));
        // Keep history local. Active mappings still need to send completions.
        if mapping.is_none_or(|m| m.tombstone)
            && matches!(item, Native::Todo(todo) if is_completed_one_off(todo))
        {
            return Ok(());
        }
        if id.is_empty() || index.insert((kind, id.to_owned()), item).is_some() {
            return Err(ApiError::Other(crate::tr!("无法识别本地待办或日程", "Could not identify a local task or event").into()));
        }
        if mapping.is_none() { new_keys.push((kind, id.to_owned())); }
        Ok(())
    };
    // The UI assigns and saves stable IDs before submitting its snapshot.
    for todo in &snapshot.todos {
        insert(LocalKind::Todo, todo.sync_id.as_deref().unwrap_or_default(), Native::Todo(todo))?;
    }
    for event in &snapshot.events {
        insert(LocalKind::Event, &event.uid, Native::Event(event))?;
    }
    state.mappings.retain_mut(|m| {
        if m.tombstone { return true; }
        let Some(&native) = index.get(&(m.local_kind, m.local_id.clone())) else {
            if m.dida_task_id.is_none() { return false; }
            m.pending_op = Some(PendingOp::Delete);
            return true;
        };
        let local = native.shared(m, &snapshot.today);
        if let Native::Todo(todo) = native {
            m.pending_done_on = if local.done && !m.last_known_done { todo.done_on.clone() } else { None };
        }
        m.pending_op = if m.dida_task_id.is_none() {
            Some(PendingOp::Create)
        } else if local.hash() == m.base_hash {
            None
        } else if local.done && !m.last_known_done && m.base.as_ref()
            .is_some_and(|base| base.title == local.title && base.schedule == local.schedule)
        {
            Some(PendingOp::Complete)
        } else {
            Some(PendingOp::Update)
        };
        true
    });
    for key in new_keys {
        let native = index[&key];
        let (kind, id) = key;
        let mut m = SyncMapping::new(kind, id, cfg.default_project.clone());
        if let Native::Todo(todo) = native {
            if todo.done_for(&snapshot.today) { m.pending_done_on.clone_from(&todo.done_on); }
        }
        state.mappings.push(m);
    }
    Ok(index)
}

fn queue_local<'a>(cfg: &SyncConfig, snapshot: &'a LocalSnapshot, path: &Path)
    -> Result<(SyncStateFile, LocalIndex<'a>), ApiError>
{
    let mut state = SyncStateFile::read(path)?;
    let index = scan(&mut state, cfg, snapshot)?;
    state.save(path)?; // Commit local intent before the first network call.
    Ok((state, index))
}

impl LocalDelta {
    fn remove(&mut self, m: &SyncMapping) {
        match m.local_kind {
            LocalKind::Todo => self.todo_deletes.push(m.local_id.clone()),
            LocalKind::Event => self.event_deletes.push(m.local_id.clone()),
        }
    }

    fn materialize(&mut self, m: &mut SyncMapping, native: Option<Native<'_>>, shared: &Shared,
        today: &str, task_id: &str)
    {
        if m.local_kind != shared.kind() {
            if native.is_some() { self.remove(m); }
            m.local_kind = shared.kind();
            m.local_id = new_id(m.local_kind, task_id);
        }
        match &shared.schedule {
            Schedule::Todo { due, repeat } => {
                let old = match native { Some(Native::Todo(t)) => Some(t), _ => None };
                let done_on = if shared.done {
                    old.filter(|t| m.last_known_done || t.done_for(today))
                        .and_then(|t| t.done_on.clone()).or_else(|| Some(today.to_owned()))
                } else {
                    m.advanced_on.clone()
                };
                if old.is_some_and(|t| t.text == shared.title && t.due == *due && t.repeat == *repeat
                    && t.done_on == done_on)
                {
                    return;
                }
                let mut todo = old.cloned().unwrap_or_default();
                if todo.due != *due || todo.repeat != *repeat {
                    todo.reminded = false;
                    todo.reminded_on = None;
                }
                todo.sync_id = Some(m.local_id.clone());
                todo.text.clone_from(&shared.title);
                todo.due.clone_from(due);
                todo.repeat = *repeat;
                todo.done_on = done_on;
                self.todo_upserts.push(todo);
            }
            Schedule::Event { start, end, all_day, reminder } => {
                let old = match native { Some(Native::Event(e)) => Some(e), _ => None };
                let event = LocalEvent {
                    uid: m.local_id.clone(), title: shared.title.clone(), start: *start, end: *end,
                    all_day: *all_day, reminder: *reminder, join: old.and_then(|e| e.join.clone()),
                };
                if old != Some(&event) { self.event_upserts.push(event); }
            }
        }
    }
}

fn new_id(kind: LocalKind, task_id: &str) -> String {
    match kind {
        LocalKind::Todo => generate_local_todo_id(),
        LocalKind::Event => format!("dida-{task_id}"),
    }
}

fn fetch_remote(api: &mut dyn DidaApi, state: &mut SyncStateFile) -> Result<HashMap<String, DidaTask>, ApiError> {
    state.projects = api.list_projects()?;
    let inbox = api.get_project_data("inbox")?;
    if let Some(id) = inbox.project.as_ref().map(|p| &p.id).filter(|id| !id.is_empty() && *id != "inbox")
        .or_else(|| inbox.tasks.iter().map(|t| &t.project_id).find(|id| !id.is_empty() && *id != "inbox"))
    {
        state.inbox_project_id = Some(id.clone());
    }
    let mut remote = HashMap::new();
    let mut collect = |data: DidaProjectData, fallback: &str| -> Result<(), ApiError> {
        for mut task in data.tasks {
            if task.status != 0 { continue; }
            segment(&task.id)?;
            if task.project_id.is_empty() { task.project_id = fallback.to_owned(); }
            remote.insert(task.id.clone(), task);
        }
        Ok(())
    };
    collect(inbox, state.inbox_project_id.as_deref().unwrap_or("inbox"))?;
    for project in state.projects.iter().filter(|p| !p.closed && p.kind != "NOTE"
        && p.id != "inbox" && Some(&p.id) != state.inbox_project_id.as_ref()).take(20)
    {
        collect(api.get_project_data(&project.id)?, &project.id)?;
    }
    // Absence from /data alone is never proof of deletion. Completed tasks
    // disappear from it, and tasks may have moved to a different list.
    for m in &state.mappings {
        if m.tombstone || m.pending_op == Some(PendingOp::Delete) { continue; }
        let Some(id) = &m.dida_task_id else { continue };
        if remote.contains_key(id) { continue; }
        if let Some(mut task) = api.get_task(&m.project_id, id)? {
            if task.id != *id { return Err(ApiError::invalid_response()); }
            if task.project_id.is_empty() { task.project_id.clone_from(&m.project_id); }
            remote.insert(id.clone(), task);
        }
    }
    Ok(remote)
}

#[derive(Clone, Debug)]
pub struct ReconcileReport {
    pub delta: LocalDelta,
    pub projects: Vec<DidaProject>,
    pub synced_todos: usize,
    pub synced_events: usize,
}

pub fn reconcile_with_api(api: &mut dyn DidaApi, cfg: &SyncConfig, snapshot: &LocalSnapshot)
    -> Result<ReconcileReport, ApiError>
{
    reconcile_at(api, cfg, snapshot, &state_path())
}

// Checkpoint only acknowledged, non-idempotent writes during a pass. All
// remote-to-local changes are staged until the *whole* delta can be returned.
// Otherwise a failure on a later task could turn an undelivered import into
// a local deletion on the next pass.
struct Pass<'a> {
    api: &'a mut dyn DidaApi,
    durable: &'a mut SyncStateFile,
    path: &'a Path,
    today: &'a str,
    tz: Tz,
    remote: HashMap<String, DidaTask>,
    claimed: HashSet<String>,
    delta: LocalDelta,
}

impl Pass<'_> {
    fn create(&mut self, i: usize, m: &mut SyncMapping, local: &Shared) -> Result<DidaTask, ApiError> {
        let inbox = m.project_id.is_empty() || m.project_id == "inbox"
            || Some(&m.project_id) == self.durable.inbox_project_id.as_ref();
        if inbox {
            m.project_id = self.durable.inbox_project_id.clone().unwrap_or_else(|| "inbox".into());
        }
        let mut created = None;
        if m.create_receipt.is_none() {
            let mut sent = local.clone();
            sent.done = false;
            let mut task = payload(m.preserved_task(), &sent, self.tz)?;
            if task.project_id == "inbox" { task.project_id.clear(); }
            created = self.api.create_task(&task)?;
            if created.is_none() {
                // A 201 with no Location is a successful write. Exclude all
                // pre-existing lookalikes and never blindly POST it again.
                let previous_ids = self.remote.values().filter(|t| Shared::remote(t, self.tz) == sent)
                    .map(|t| t.id.clone()).collect();
                m.create_receipt = Some(CreateReceipt { sent, previous_ids });
                self.durable.mappings[i] = m.clone();
                self.durable.save(self.path)?;
            }
        }
        let mut sent = local.clone();
        sent.done = false;
        let mut task = if let Some(task) = created {
            task
        } else {
            let receipt = m.create_receipt.as_ref().ok_or_else(ApiError::invalid_response)?;
            sent.clone_from(&receipt.sent);
            let project = if inbox { "inbox" } else { &m.project_id };
            let data = self.api.get_project_data(project)?;
            let mut candidates = data.tasks.into_iter().filter(|t| {
                !self.claimed.contains(&t.id) && !receipt.previous_ids.contains(&t.id)
                    && Shared::remote(t, self.tz) == receipt.sent
            });
            let error = || ApiError::Other(crate::tr!("已发送到滴答清单，等待确认", "Sent to Dida365, waiting for confirmation").into());
            let task = candidates.next().ok_or_else(error)?;
            if candidates.next().is_some() { return Err(error()); }
            task
        };
        segment(&task.id)?;
        if !self.claimed.insert(task.id.clone()) { return Err(ApiError::invalid_response()); }
        if task.project_id.is_empty() { task.project_id.clone_from(&m.project_id); }
        if inbox && task.project_id != "inbox" {
            self.durable.inbox_project_id = Some(task.project_id.clone());
        }
        m.remember(&task, sent);
        self.durable.mappings[i] = m.clone();
        self.durable.save(self.path)?;
        Ok(task)
    }

    fn reconcile_mapping(&mut self, i: usize, m: &mut SyncMapping, native: Option<Native<'_>>)
        -> Result<(), ApiError>
    {
        if m.tombstone {
            if native.is_some() { self.delta.remove(m); }
            return Ok(());
        }
        let mut remote = m.dida_task_id.as_ref().and_then(|id| self.remote.get(id)).cloned();
        if let Some(task) = &mut remote { m.fill_metadata(task); }
        if m.pending_op == Some(PendingOp::Delete) {
            if let Some(task) = &remote {
                let shared = Shared::remote(task, self.tz);
                if m.remote_changed(task, &shared) {
                    self.delta.materialize(m, None, &shared, self.today, &task.id);
                    m.remember(task, shared);
                    return Ok(());
                }
            }
            if let Some(id) = &m.dida_task_id {
                let pid = remote.as_ref().map_or(m.project_id.as_str(), |t| t.project_id.as_str());
                self.api.delete_task(pid, id)?;
            }
            m.retire();
            return Ok(());
        }

        let native = native.ok_or_else(ApiError::invalid_response)?;
        let local = native.shared(m, self.today);
        let mut task = match remote {
            Some(t) if t.status == -1 => {
                self.delta.remove(m);
                m.retire();
                return Ok(());
            }
            Some(t) => t,
            // A verified 404 wins over an unchanged item or a completion alone.
            // A simultaneous local edit survives as a new task with a new ID.
            None if matches!(m.pending_op, Some(PendingOp::Update | PendingOp::Create)) => {
                self.create(i, m, &local)?
            }
            None => {
                self.delta.remove(m);
                m.retire();
                return Ok(());
            }
        };
        let current = Shared::remote(&task, self.tz);
        let base = m.base.as_ref().ok_or_else(ApiError::invalid_response)?;
        let mut merged = Shared::merge(base, &local, &current);
        let mut completed_on = m.completion_pending_read.take();
        if completed_on.is_some() { merged.done = current.done; }
        let complete = merged.done && !current.done;
        if merged.title != current.title || merged.schedule != current.schedule
            || (!merged.done && current.done)
        {
            // Overlay edits onto the latest full remote object. Preserve even
            // unsupported recurrence rules, unrecognized reminders and subtasks.
            task = payload(task, &merged, self.tz)?;
            self.api.update_task(&task.id, &task)?;
        }

        if complete {
            self.api.complete_task(&task.project_id, &task.id)?;
            let repeating = matches!(native, Native::Todo(t) if t.is_repeating())
                || task.repeat_flag.is_some() || m.remote_repeat_flag.is_some();
            if repeating {
                completed_on = Some(self.today.to_owned());
                // If the following GET fails, compare the retry against what
                // the UI submitted, so only edits made *after* /complete can
                // override the next occurrence returned by the server.
                let mut submitted = local.clone();
                submitted.done = false;
                let checkpoint = &mut self.durable.mappings[i];
                checkpoint.base_hash = submitted.hash();
                checkpoint.base = Some(submitted);
                checkpoint.completion_pending_read.clone_from(&completed_on);
                self.durable.save(self.path)?;
                match self.api.get_task(&task.project_id, &task.id)? {
                    Some(next) if next.id != task.id => return Err(ApiError::invalid_response()),
                    Some(next) if next.status != -1 => {
                        let project = task.project_id;
                        task = next;
                        if task.project_id.is_empty() { task.project_id = project; }
                        merged = Shared::remote(&task, self.tz);
                    }
                    _ => {
                        self.delta.remove(m);
                        m.retire();
                        return Ok(());
                    }
                }
            } else {
                task.status = 2;
            }
        }
        if merged.done {
            m.advanced_on = None;
        } else if completed_on.is_some() {
            // The server advanced this ID. Keep today's check mark locally,
            // but the common ancestor for the next occurrence is open.
            m.advanced_on = completed_on;
        } else if let Native::Todo(todo) = native {
            if todo.done_on.is_none() || (todo.repeat == 0 && m.advanced_on.as_deref() != Some(self.today)) {
                m.advanced_on = None;
            }
        }
        self.delta.materialize(m, Some(native), &merged, self.today, &task.id);
        m.remember(&task, merged);
        Ok(())
    }
}

fn reconcile_at(api: &mut dyn DidaApi, cfg: &SyncConfig, snapshot: &LocalSnapshot, path: &Path)
    -> Result<ReconcileReport, ApiError>
{
    let (mut state, index) = queue_local(cfg, snapshot, path)?;
    let tz = cfg.timezone.parse::<Tz>().map_err(|_| invalid_date())?;
    let remote = fetch_remote(api, &mut state)?;
    let claimed = state.mappings.iter().filter_map(|m| m.dida_task_id.clone()).collect();
    let mut mappings = state.mappings.clone();
    let mut pass = Pass {
        api, durable: &mut state, path, today: &snapshot.today, tz, remote, claimed,
        delta: LocalDelta::default(),
    };
    for (i, m) in mappings.iter_mut().enumerate() {
        let native = index.get(&(m.local_kind, m.local_id.clone())).copied();
        pass.reconcile_mapping(i, m, native)?;
    }
    // Stable import order, independent of HashMap iteration and project order.
    let mut incoming: Vec<_> = pass.remote.values()
        .filter(|task| task.status == 0 && !pass.claimed.contains(&task.id)).collect();
    incoming.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    for task in incoming {
        let shared = Shared::remote(task, tz);
        let kind = shared.kind();
        let mut m = SyncMapping::new(kind, new_id(kind, &task.id), task.project_id.clone());
        pass.delta.materialize(&mut m, None, &shared, &snapshot.today, &task.id);
        m.remember(task, shared);
        mappings.push(m);
    }
    let delta = pass.delta;
    let cutoff = chrono::Utc::now().timestamp() - 30 * 86400;
    mappings.retain(|m| !m.tombstone || !m.tombstone_at.is_some_and(|at| at < cutoff));
    state.mappings = mappings;
    state.save(path)?;
    let count = |kind| state.mappings.iter().filter(|m| !m.tombstone && m.local_kind == kind).count();
    Ok(ReconcileReport {
        delta, synced_todos: count(LocalKind::Todo), synced_events: count(LocalKind::Event),
        projects: state.projects,
    })
}

pub enum Cmd {
    Sync(SyncConfig, LocalSnapshot),
    TestAndSaveToken(String, SyncConfig, LocalSnapshot),
    Disconnect,
}

pub struct Service {
    cmd: Sender<Cmd>,
    ev: Receiver<Event>,
}

impl Service {
    pub fn start() -> Self {
        let (cmd, rx) = mpsc::channel();
        let (tx, ev) = mpsc::channel();
        let errors = tx.clone();
        if std::thread::Builder::new().name("daozai-dida".into()).spawn(move || run(rx, tx)).is_err() {
            let _ = errors.send(Event::Failed {
                message: crate::tr!("无法启动滴答清单同步", "Could not start syncing with Dida365").into(),
                auth_failed: false,
            });
        }
        Self { cmd, ev }
    }

    pub fn sync(&self, cfg: SyncConfig, snapshot: LocalSnapshot) {
        let _ = self.cmd.send(Cmd::Sync(cfg, snapshot));
    }

    pub fn test_and_save_token(&self, token: String, cfg: SyncConfig, snapshot: LocalSnapshot) {
        let _ = self.cmd.send(Cmd::TestAndSaveToken(token, cfg, snapshot));
    }

    pub fn disconnect(&self) {
        let _ = self.cmd.send(Cmd::Disconnect);
    }

    pub fn try_recv(&self) -> Option<Event> {
        self.ev.try_recv().ok()
    }
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>) {
    let mut rate_limit_until: Option<Instant> = None;
    for cmd in rx {
        if matches!(cmd, Cmd::Disconnect) {
            secrets::delete();
            let removed = match fs::remove_file(state_path()) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if secrets::has_token() || !removed {
                let _ = tx.send(Event::Failed {
                    message: crate::tr!("无法清除滴答清单的连接信息", "Could not clear the Dida365 connection details").into(),
                    auth_failed: false,
                });
            } else {
                let _ = tx.send(Event::Disconnected);
            }
            continue;
        }
        if rate_limit_until.is_some_and(|until| Instant::now() < until) {
            let mut message = ApiError::RateLimited.message();
            if let Cmd::Sync(cfg, snapshot) = &cmd {
                if let Err(e) = queue_local(cfg, snapshot, &state_path()) { message = e.message(); }
            } else {
                let _ = tx.send(Event::TokenTested { ok: false, message: message.clone(), projects: Vec::new() });
            }
            let _ = tx.send(Event::Failed { message, auth_failed: false });
            continue;
        }
        let (mut api, cfg, snapshot) = match cmd {
            Cmd::Disconnect => unreachable!(),
            Cmd::Sync(cfg, snapshot) => match secrets::load() {
                Ok(token) => (HttpDidaApi::new(token), cfg, snapshot),
                Err(message) => {
                    let _ = tx.send(Event::Failed { message, auth_failed: true });
                    continue;
                }
            },
            Cmd::TestAndSaveToken(token, cfg, snapshot) => {
                let token = token.trim();
                let mut api = HttpDidaApi::new(token);
                let result = api.get_project_data("inbox").and_then(|_| api.list_projects())
                    .and_then(|projects| secrets::save(token).map(|()| projects).map_err(ApiError::Other));
                match result {
                    Ok(projects) => {
                        let message = crate::tr!("已连接滴答清单", "Connected to Dida365").into();
                        let _ = tx.send(Event::TokenTested { ok: true, message, projects });
                        (api, cfg, snapshot)
                    }
                    Err(e) => {
                        if e == ApiError::RateLimited {
                            rate_limit_until = Some(Instant::now() + Duration::from_secs(60));
                            let _ = tx.send(Event::Failed { message: e.message(), auth_failed: false });
                        }
                        let _ = tx.send(Event::TokenTested { ok: false, message: e.message(), projects: Vec::new() });
                        continue;
                    }
                }
            }
        };
        let event = match reconcile_with_api(&mut api, &cfg, &snapshot) {
            Ok(report) => Event::Synced {
                base_rev: snapshot.rev, delta: report.delta, projects: report.projects,
                status: crate::tr!("已同步 {} 条待办、{} 个日程", "Synced {} tasks and {} events"; report.synced_todos, report.synced_events),
                at: Local::now().format("%m-%d %H:%M").to_string(),
            },
            Err(e) => {
                if e == ApiError::RateLimited {
                    rate_limit_until = Some(Instant::now() + Duration::from_secs(60));
                }
                Event::Failed { message: e.message(), auth_failed: matches!(e, ApiError::Auth(_)) }
            }
        };
        if tx.send(event).is_err() { break; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: &str = "2026-12-30";
    const DAY: &str = "2026-12-30T00:00:00+0800";
    const NEXT_DAY: &str = "2026-12-31T00:00:00+0800";
    const NEW_YEAR: &str = "2027-01-01T00:00:00+0800";
    const DATE: &str = "2026-12-30T09:00:00+0800";
    const NEXT: &str = "2026-12-31T09:00:00+0800";
    const WEEK: &str = "2027-01-06T09:00:00+0800";
    const INBOX: &str = "inbox12345";

    fn task(id: &str) -> DidaTask {
        DidaTask {
            id: id.into(), project_id: INBOX.into(), title: format!("Task {id}"),
            ..DidaTask::default()
        }
    }

    fn snapshot() -> LocalSnapshot {
        LocalSnapshot { rev: 1, today: TODAY.into(), todos: Vec::new(), events: Vec::new() }
    }

    fn config() -> SyncConfig {
        SyncConfig { default_project: "inbox".into(), timezone: "Asia/Shanghai".into() }
    }

    // No global DAOZAI_DATA_DIR mutation, real credentials or shared test files.
    struct Store(PathBuf);

    impl Store {
        fn new() -> Self {
            Self(std::env::temp_dir().join(generate_local_todo_id()).join("dida_sync.json"))
        }

        fn sync(&self, api: &mut MockDidaApi, local: &LocalSnapshot) -> Result<ReconcileReport, ApiError> {
            reconcile_at(api, &config(), local, &self.0)
        }

        fn state(&self) -> SyncStateFile {
            SyncStateFile::read(&self.0).unwrap()
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_dir(self.0.parent().unwrap());
        }
    }

    #[derive(Default)]
    struct MockDidaApi {
        tasks: HashMap<String, DidaTask>,
        offline: bool,
        empty_create: bool,
        fail_read_once: bool,
        next_due: Option<String>,
        creates: usize,
        updates: Vec<DidaTask>,
        completes: Vec<String>,
        deletes: Vec<String>,
        reads: Vec<String>,
    }

    impl MockDidaApi {
        fn with(tasks: Vec<DidaTask>) -> Self {
            Self { tasks: tasks.into_iter().map(|t| (t.id.clone(), t)).collect(), ..Self::default() }
        }

        fn online(&self) -> Result<(), ApiError> {
            if self.offline { Err(ApiError::offline()) } else { Ok(()) }
        }
    }

    impl DidaApi for MockDidaApi {
        fn list_projects(&mut self) -> Result<Vec<DidaProject>, ApiError> {
            self.online()?;
            Ok(vec![
                DidaProject { id: "notes".into(), name: "Notes".into(), closed: false, kind: "NOTE".into() },
                DidaProject { id: "closed".into(), name: "Old".into(), closed: true, kind: "TASK".into() },
            ])
        }

        fn get_project_data(&mut self, id: &str) -> Result<DidaProjectData, ApiError> {
            self.online()?;
            assert_eq!(id, "inbox");
            Ok(DidaProjectData {
                project: Some(DidaProject {
                    id: INBOX.into(), name: "Inbox".into(), closed: false, kind: "TASK".into(),
                }),
                tasks: self.tasks.values().filter(|t| t.status == 0 && t.project_id == INBOX).cloned().collect(),
            })
        }

        fn get_task(&mut self, _project: &str, id: &str) -> Result<Option<DidaTask>, ApiError> {
            self.online()?;
            self.reads.push(id.into());
            if std::mem::take(&mut self.fail_read_once) { return Err(ApiError::offline()); }
            Ok(self.tasks.get(id).cloned())
        }

        fn create_task(&mut self, task: &DidaTask) -> Result<Option<DidaTask>, ApiError> {
            self.online()?;
            assert!(task.id.is_empty());
            assert_eq!(task.project_id, INBOX);
            assert_eq!(task.status, 0);
            self.creates += 1;
            let mut created = task.clone();
            created.id = format!("new{}", self.creates);
            self.tasks.insert(created.id.clone(), created.clone());
            Ok((!self.empty_create).then_some(created))
        }

        fn update_task(&mut self, id: &str, task: &DidaTask) -> Result<(), ApiError> {
            self.online()?;
            assert_eq!(task.id, id);
            assert_eq!(task.project_id, self.tasks[id].project_id);
            self.updates.push(task.clone());
            self.tasks.insert(id.into(), task.clone());
            Ok(())
        }

        fn complete_task(&mut self, project: &str, id: &str) -> Result<(), ApiError> {
            self.online()?;
            self.completes.push(id.into());
            let task = self.tasks.get_mut(id).unwrap();
            assert_eq!(project, task.project_id);
            if let Some(next) = self.next_due.take() {
                task.due_date = Some(next);
                task.status = 0;
            } else {
                task.status = 2;
            }
            Ok(())
        }

        fn delete_task(&mut self, project: &str, id: &str) -> Result<(), ApiError> {
            self.online()?;
            assert_eq!(project, INBOX);
            self.deletes.push(id.into());
            self.tasks.remove(id);
            Ok(())
        }
    }

    fn import(store: &Store, api: &mut MockDidaApi) -> LocalSnapshot {
        let mut local = snapshot();
        let delta = store.sync(api, &local).unwrap().delta;
        local.todos = delta.todo_upserts;
        local.events = delta.event_upserts;
        local
    }

    #[test]
    fn completed_one_offs_stay_local_until_reopened() {
        let store = Store::new();
        let mut api = MockDidaApi::default();
        let mut local = snapshot();
        local.todos.push(TodoItem {
            sync_id: Some(generate_local_todo_id()), done_on: Some("2026-12-29".into()),
            ..TodoItem::new("yesterday")
        });
        local.todos.push(TodoItem { done_on: Some(TODAY.into()), ..TodoItem::new("today") });
        let report = store.sync(&mut api, &local).unwrap();
        assert!(report.delta.is_empty());
        assert_eq!(report.synced_todos, 0);
        assert!(store.state().mappings.is_empty());
        assert_eq!((api.creates, api.completes.len()), (0, 0));

        local.todos[0].done_on = None;
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.creates, 1);
        assert_eq!(store.state().mappings.len(), 1);
        local.todos[0].done_on = Some(TODAY.into());
        let (queued, _) = queue_local(&config(), &local, &store.0).unwrap();
        assert_eq!(queued.mappings[0].pending_op, Some(PendingOp::Complete));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.completes, ["new1"]);
        assert_eq!(api.creates, 1);
        assert_eq!(api.tasks["new1"].status, 2);
    }

    #[test]
    fn completed_recurring_todo_still_syncs_on_first_connect() {
        let store = Store::new();
        let mut api = MockDidaApi { next_due: Some(NEXT.into()), ..MockDidaApi::default() };
        let mut local = snapshot();
        local.todos.push(TodoItem {
            sync_id: Some(generate_local_todo_id()), done_on: Some(TODAY.into()),
            repeat: REPEAT_ALL, due: Some("2026-12-30 09:00".into()), ..TodoItem::new("daily")
        });
        let report = store.sync(&mut api, &local).unwrap();
        assert_eq!((report.synced_todos, api.creates), (1, 1));
        assert_eq!(api.completes, ["new1"]);
        assert_eq!(report.delta.todo_upserts.len(), 1);
        let next = &report.delta.todo_upserts[0];
        assert_eq!(next.sync_id, local.todos[0].sync_id);
        assert_eq!(next.done_on.as_deref(), Some(TODAY));
        assert_eq!(next.due.as_deref(), Some("2026-12-31 09:00"));
    }

    #[test]
    fn offline_queue_reconnects_once() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![task("edit"), task("finish")]);
        let mut local = import(&store, &mut api);
        let mut new = TodoItem::new("offline");
        new.sync_id = Some(generate_local_todo_id());
        local.todos.push(new);
        api.offline = true;
        assert!(matches!(store.sync(&mut api, &local), Err(ApiError::Offline(_))));
        local.todos[0].text = "edited".into();
        local.todos[1].done_on = Some(TODAY.into());
        local.todos[2].text = "edited offline".into();
        local.todos[2].done_on = Some(TODAY.into());
        assert!(matches!(store.sync(&mut api, &local), Err(ApiError::Offline(_))));
        let queued = store.state();
        assert_eq!(queued.mappings[0].pending_op, Some(PendingOp::Update));
        assert_eq!(queued.mappings[1].pending_op, Some(PendingOp::Complete));
        assert_eq!(queued.mappings[2].pending_op, Some(PendingOp::Create));
        assert!(queued.mappings[2].dida_task_id.is_none());
        api.offline = false;
        api.empty_create = true;
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.tasks["edit"].title, "edited");
        assert_eq!(api.tasks["new1"].title, "edited offline");
        assert_eq!(api.tasks["new1"].status, 2);
        assert_eq!(api.tasks["finish"].status, 2);
        let saved = store.state();
        assert_eq!(saved.inbox_project_id.as_deref(), Some(INBOX));
        assert!(saved.mappings.iter().all(|m| m.pending_op.is_none() && m.dida_task_id.is_some()));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!((api.creates, api.updates.len(), api.completes.len(), api.tasks.len()), (1, 1, 2, 3));
    }

    #[test]
    fn concurrent_edits_merge_by_field() {
        let store = Store::new();
        let mut server = task("merge");
        server.due_date = Some(DATE.into());
        server.repeat_flag = Some("RRULE:FREQ=MONTHLY;BYMONTHDAY=30".into());
        server.repeat_from = Some(serde_json::json!(2));
        server.sort_order = Some(-9_223_372_036_854_000_000);
        server.items = Some(vec![serde_json::json!({"id":"sub","status":1})]);
        server.reminders = Some(vec!["TRIGGER:-PT20M".into()]);
        let mut api = MockDidaApi::with(vec![server]);
        let mut local = import(&store, &mut api);
        local.todos[0].text = "local title".into();
        local.todos[0].request_id = Some("keep-local".into());
        let remote = api.tasks.get_mut("merge").unwrap();
        remote.title = "other title".into();
        remote.content = Some("remote notes".into());
        remote.desc = Some("description".into());
        remote.priority = Some(5);
        remote.tags = Some(vec!["work".into()]);
        remote.due_date = Some(NEXT.into());
        let mut expected = remote.clone();
        expected.title = local.todos[0].text.clone();
        let delta = store.sync(&mut api, &local).unwrap().delta;
        assert_eq!(delta.todo_upserts.len(), 1);
        assert_eq!(delta.todo_upserts[0].due.as_deref(), Some("2026-12-31 09:00"));
        assert_eq!(delta.todo_upserts[0].request_id.as_deref(), Some("keep-local"));
        assert_eq!(delta.todo_upserts[0].sync_id, local.todos[0].sync_id);
        assert_eq!(api.updates, vec![expected]);
        let json = serde_json::to_value(&api.updates[0]).unwrap();
        assert_eq!(json["id"], "merge");
        assert_eq!(json["projectId"], INBOX);
        assert_eq!(json["sortOrder"].as_i64(), Some(-9_223_372_036_854_000_000));
        local.todos = delta.todo_upserts;
        let saved = store.state();
        let hash = Shared::remote(&api.tasks["merge"], chrono_tz::Asia::Shanghai).hash();
        assert_eq!(saved.mappings[0].base_hash, hash);
        assert_eq!(hash.len(), 64);
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!((api.updates.len(), api.creates, api.tasks.len()), (1, 0, 1));
    }

    fn recurring() -> DidaTask {
        DidaTask { due_date: Some(DATE.into()), repeat_flag: repeat_flag(REPEAT_ALL), ..task("repeat") }
    }

    #[test]
    fn recurring_completion_advances_in_place() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![recurring()]);
        let mut local = import(&store, &mut api);
        let id = local.todos[0].sync_id.clone();
        local.todos[0].done_on = Some(TODAY.into());
        api.next_due = Some(NEXT.into());
        let report = store.sync(&mut api, &local).unwrap();
        assert_eq!(report.synced_todos, 1);
        assert_eq!(api.reads, ["repeat"]);
        local.todos = report.delta.todo_upserts;
        assert_eq!(local.todos.len(), 1);
        assert_eq!(local.todos[0].sync_id, id);
        assert_eq!(local.todos[0].done_on.as_deref(), Some(TODAY));
        assert_eq!(local.todos[0].due.as_deref(), Some("2026-12-31 09:00"));
        assert_eq!(store.state().mappings[0].last_remote_due, timestamp(Some(NEXT)));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        local.today = "2026-12-31".into();
        assert!(!local.todos[0].done_for(&local.today));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.completes, ["repeat"]);
        assert_eq!((api.creates, api.tasks.len(), store.state().mappings.len()), (0, 1, 1));
    }

    #[test]
    fn remote_recurrence_keeps_identity() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![DidaTask { repeat_flag: repeat_flag(4), ..recurring() }]);
        let local = import(&store, &mut api);
        api.tasks.get_mut("repeat").unwrap().due_date = Some(WEEK.into());
        let report = store.sync(&mut api, &local).unwrap();
        assert_eq!(report.synced_todos, 1);
        assert_eq!(report.delta.todo_upserts.len(), 1);
        let updated = &report.delta.todo_upserts[0];
        assert_eq!(updated.sync_id, local.todos[0].sync_id);
        assert_eq!(updated.due.as_deref(), Some("2027-01-06 09:00"));
        assert_eq!(updated.repeat, 4);
        assert_eq!(store.state().mappings.len(), 1);
        assert!(api.updates.is_empty() && api.completes.is_empty() && api.creates == 0);
    }

    #[test]
    fn interrupted_completion_is_not_replayed() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![recurring()]);
        let mut local = import(&store, &mut api);
        local.todos[0].text = "changed and done".into();
        local.todos[0].due = Some("2026-12-30 10:00".into());
        local.todos[0].done_on = Some(TODAY.into());
        api.next_due = Some(NEXT.into());
        api.fail_read_once = true;
        assert!(matches!(store.sync(&mut api, &local), Err(ApiError::Offline(_))));
        let delta = store.sync(&mut api, &local).unwrap().delta;
        assert_eq!(api.completes, ["repeat"]);
        assert_eq!(api.updates.len(), 1);
        assert_eq!(delta.todo_upserts[0].due.as_deref(), Some("2026-12-31 09:00"));
        assert_eq!(delta.todo_upserts[0].done_on.as_deref(), Some(TODAY));
    }

    #[test]
    fn missing_tasks_are_verified() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![task("a"), task("b"), task("c"), task("d")]);
        let mut local = import(&store, &mut api);
        api.tasks.remove("a");
        api.tasks.get_mut("b").unwrap().status = 2;
        api.tasks.get_mut("c").unwrap().status = -1;
        api.tasks.get_mut("d").unwrap().project_id = "moved".into();
        let delta = store.sync(&mut api, &local).unwrap().delta;
        assert_eq!(api.reads, ["a", "b", "c", "d"]);
        assert_eq!(delta.todo_deletes, vec![local.todos[0].sync_id.clone().unwrap(),
            local.todos[2].sync_id.clone().unwrap()]);
        assert_eq!(delta.todo_upserts.len(), 1);
        assert_eq!(delta.todo_upserts[0].sync_id, local.todos[1].sync_id);
        assert_eq!(delta.todo_upserts[0].done_on.as_deref(), Some(TODAY));
        let state = store.state();
        assert!(state.mappings[0].tombstone && state.mappings[2].tombstone);
        assert!(!state.mappings[1].tombstone && state.mappings[1].last_known_done);
        assert_eq!(state.mappings[3].project_id, "moved");
        local.todos = vec![delta.todo_upserts[0].clone(), local.todos[3].clone()];
        api.tasks.insert("a".into(), task("a")); // stale listing after deletion
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.creates, 0);
        assert!(api.deletes.is_empty());
    }

    #[test]
    fn delete_conflicts_preserve_edits() {
        let store = Store::new();
        let mut api = MockDidaApi::with(vec![task("a"), task("b"), task("c"), task("d")]);
        let mut local = import(&store, &mut api);
        let b = local.todos[1].sync_id.clone();
        let c = local.todos[2].sync_id.clone();
        local.todos.drain(..3);
        api.tasks.get_mut("b").unwrap().title = "remote edited".into();
        api.tasks.get_mut("c").unwrap().content = Some("a new note".into());
        api.tasks.remove("d");
        local.todos[0].text = "keep my change".into();
        let delta = store.sync(&mut api, &local).unwrap().delta;
        assert_eq!(api.deletes, ["a"]);
        assert!(store.state().mappings[0].tombstone);
        assert_eq!(delta.todo_upserts.len(), 2);
        assert_eq!(delta.todo_upserts[0].text, "remote edited");
        assert_eq!(delta.todo_upserts[0].sync_id, b);
        assert_eq!(delta.todo_upserts[1].sync_id, c);
        assert_eq!(api.tasks["new1"].title, "keep my change");
        assert_eq!(store.state().mappings[3].dida_task_id.as_deref(), Some("new1"));
        local.todos.extend(delta.todo_upserts);
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!((api.creates, api.deletes.len(), api.tasks.len()), (1, 1, 3));
    }

    #[test]
    fn offline_create_then_delete_is_dropped() {
        let store = Store::new();
        let mut api = MockDidaApi { offline: true, ..MockDidaApi::default() };
        let mut local = snapshot();
        local.todos.push(TodoItem { sync_id: Some(generate_local_todo_id()), ..TodoItem::new("temporary") });
        assert!(matches!(store.sync(&mut api, &local), Err(ApiError::Offline(_))));
        assert!(store.state().mappings[0].dida_task_id.is_none());
        local.todos.clear();
        assert!(matches!(store.sync(&mut api, &local), Err(ApiError::Offline(_))));
        assert!(store.state().mappings.is_empty());
        api.offline = false;
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert!(api.deletes.is_empty() && api.creates == 0);
    }

    #[test]
    fn single_day_task_round_trips_with_equal_inclusive_dates() {
        let store = Store::new();
        let single = DidaTask {
            start_date: Some(DAY.into()), due_date: Some(DAY.into()), is_all_day: Some(true),
            reminders: Some(vec![trigger(0)]), ..task("single")
        };
        assert!(is_time_block(&single));
        let mut api = MockDidaApi::with(vec![single]);
        let mut local = import(&store, &mut api);
        assert!(local.todos.is_empty());
        assert_eq!(local.events, vec![LocalEvent {
            uid: "dida-single".into(), title: "Task single".into(),
            start: timestamp(Some(DAY)).unwrap(), end: timestamp(Some(NEXT_DAY)).unwrap(),
            all_day: true, reminder: Some(0), join: None,
        }]);

        // Force a real update so the wire assertions cannot pass on the original response.
        local.events[0].title = "renamed".into();
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.updates.len(), 1);
        let sent = &api.updates[0];
        assert_eq!(sent.start_date.as_deref(), Some(DAY));
        assert_eq!(sent.due_date.as_deref(), Some(DAY));
        assert_eq!(sent.is_all_day, Some(true));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!((api.creates, api.updates.len()), (0, 1));
    }

    #[test]
    fn two_day_local_event_round_trips_across_new_year() {
        let store = Store::new();
        let mut api = MockDidaApi::default();
        let mut local = snapshot();
        let event = LocalEvent {
            uid: "local".into(), title: "holiday".into(),
            start: timestamp(Some(DAY)).unwrap(), end: timestamp(Some(NEW_YEAR)).unwrap(),
            all_day: true, reminder: Some(15), join: None,
        };
        local.events.push(event.clone());
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.creates, 1);
        let sent = &api.tasks["new1"];
        assert_eq!(sent.start_date.as_deref(), Some(DAY));
        assert_eq!(sent.due_date.as_deref(), Some(NEXT_DAY));
        assert_eq!(sent.is_all_day, Some(true));
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert!(api.updates.is_empty());

        // A fresh import has its own UID and cannot reuse the local mapping's dates.
        let imported = import(&Store::new(), &mut api);
        assert!(imported.todos.is_empty());
        assert_eq!(imported.events, vec![LocalEvent { uid: "dida-new1".into(), ..event }]);
    }

    #[test]
    fn all_day_dates_use_the_sync_zone_and_fall_back_to_either_endpoint() {
        let tz = chrono_tz::Asia::Shanghai;
        let utc = "2026-12-29T16:00:00Z";
        for (start, due) in [
            (Some(utc), None), (None, Some(utc)), (Some("bad"), Some(utc)),
            (Some(utc), Some("bad")), (Some(DATE), Some("2026-12-29T00:00:00+0800")),
        ] {
            let task = DidaTask {
                start_date: start.map(str::to_owned), due_date: due.map(str::to_owned),
                is_all_day: Some(true), ..task("fallback")
            };
            assert!(is_time_block(&task));
            assert_eq!(Shared::remote(&task, tz).schedule, Schedule::Event {
                start: timestamp(Some(DAY)).unwrap(), end: timestamp(Some(NEXT_DAY)).unwrap(),
                all_day: true, reminder: None,
            });
        }
        let undated = DidaTask { is_all_day: Some(true), repeat_flag: repeat_flag(4), ..task("undated") };
        assert!(!is_time_block(&undated));
        assert_eq!(Shared::remote(&undated, tz).schedule, Schedule::Todo { due: None, repeat: 4 });
    }

    #[test]
    fn all_day_midnights_follow_daylight_saving_time() {
        let tz = chrono_tz::America::New_York;
        let day = "2026-03-08T00:00:00-0500";
        let task = DidaTask { due_date: Some(day.into()), is_all_day: Some(true), ..task("dst") };
        let shared = Shared::remote(&task, tz);
        assert_eq!(shared.schedule, Schedule::Event {
            start: timestamp(Some(day)).unwrap(),
            end: timestamp(Some("2026-03-09T00:00:00-0400")).unwrap(),
            all_day: true, reminder: None,
        });
        let sent = payload(task, &shared, tz).unwrap();
        assert_eq!(sent.start_date.as_deref(), Some(day));
        assert_eq!(sent.due_date.as_deref(), Some(day));
    }

    #[test]
    fn timed_blocks_all_day_events_and_point_todos_round_trip() {
        let store = Store::new();
        let single = DidaTask {
            start_date: Some(DATE.into()), due_date: Some(DATE.into()), is_all_day: Some(false),
            ..task("single")
        };
        let block = DidaTask {
            start_date: Some(DATE.into()), due_date: Some("2026-12-30T10:00:00+0800".into()),
            is_all_day: Some(false), reminders: Some(vec![trigger(15)]), ..task("block")
        };
        let all_day = DidaTask {
            start_date: Some(DAY.into()), due_date: Some(NEXT_DAY.into()), is_all_day: Some(true),
            reminders: Some(vec![trigger(0)]), ..task("day")
        };
        let point = DidaTask { due_date: Some(DATE.into()), ..task("point") };
        assert!(is_time_block(&block) && is_time_block(&all_day));
        assert!(!is_time_block(&single) && !is_time_block(&point) && !is_time_block(&task("none")));
        let mut api = MockDidaApi::with(vec![single, block, all_day, point, task("none")]);
        let mut local = import(&store, &mut api);
        assert_eq!((local.todos.len(), local.events.len()), (3, 2));
        assert!(local.todos[0].due.is_none());
        assert_eq!(local.todos[1].due.as_deref(), Some("2026-12-30 09:00"));
        assert_eq!(local.todos[2].due.as_deref(), Some("2026-12-30 09:00"));
        assert_eq!(local.events[0].uid, "dida-block");
        assert_eq!(local.events[0].reminder, Some(15));
        assert_eq!(local.events[1].reminder, Some(0));
        assert_eq!(local.events[1].end, timestamp(Some(NEW_YEAR)).unwrap());
        local.events[0].join = Some("https://example.org/meeting".into());
        for event in &local.events {
            assert_eq!(LocalEvent::from_entry(&event.to_entry()), *event);
        }
        local.todos[2].text = "still a todo".into();
        local.events[0].reminder = Some(0);
        local.events[1].title = "exclusive end".into();
        assert!(store.sync(&mut api, &local).unwrap().delta.is_empty());
        assert_eq!(api.tasks["single"].start_date.as_deref(), Some(DATE));
        assert_eq!(api.tasks["single"].due_date.as_deref(), Some(DATE));
        assert_eq!(api.tasks["single"].is_all_day, Some(false));
        assert_eq!(api.tasks["block"].start_date.as_deref(), Some(DATE));
        assert_eq!(api.tasks["block"].due_date.as_deref(), Some("2026-12-30T10:00:00+0800"));
        assert_eq!(api.tasks["block"].is_all_day, Some(false));
        assert_eq!(api.tasks["block"].reminders.as_ref().unwrap()[0], "TRIGGER:PT0S");
        assert_eq!(api.tasks["day"].due_date.as_deref(), Some(NEXT_DAY));
        assert_eq!(api.tasks["day"].is_all_day, Some(true));
        api.tasks.get_mut("block").unwrap().title = "moved title".into();
        let delta = store.sync(&mut api, &local).unwrap().delta;
        assert_eq!(delta.event_upserts[0].join, local.events[0].join);
        assert!(delta.todo_upserts.is_empty());
    }

    #[test]
    fn fingerprint_and_repeat_masks() {
        let id = generate_local_todo_id();
        assert!(id.starts_with("td-") && id.is_ascii() && !id.contains([':', '|', ' ']));
        assert_ne!(id, generate_local_todo_id());
        let mut todos = vec![TodoItem { sync_id: Some(id), ..TodoItem::new("task") }];
        let before = local_fingerprint(&todos, &[]);
        todos[0].reminded = true;
        todos[0].reminded_on = Some(TODAY.into());
        assert_eq!(local_fingerprint(&todos, &[]), before);
        todos[0].done_on = Some(TODAY.into());
        assert_ne!(local_fingerprint(&todos, &[]), before);
        for mask in 0..=REPEAT_ALL {
            assert_eq!(repeat_mask(repeat_flag(mask).as_deref()), mask);
        }
        assert_eq!(repeat_flag(5).as_deref(), Some("RRULE:FREQ=WEEKLY;BYDAY=MO,WE"));
        assert_eq!(repeat_flag(REPEAT_ALL).as_deref(), Some("RRULE:FREQ=DAILY;INTERVAL=1"));
    }

    fn http(method: &'static str, path: &'static str, code: u16, body: &'static str) -> HttpDidaApi {
        let agent = ureq::AgentBuilder::new().redirects(0)
            .middleware(move |r: ureq::Request, _: ureq::MiddlewareNext| {
                assert_eq!(r.method(), method);
                assert_eq!(r.url(), format!("{DEFAULT_BASE_URL}{path}"));
                assert_eq!(r.header("Authorization"), Some("Bearer synthetic"));
                ureq::Response::new(code, "Mock", body)
            }).build();
        HttpDidaApi { agent, token: "synthetic".into() }
    }

    #[test]
    fn http_status_and_wire_dates() {
        let tz = chrono_tz::Asia::Shanghai;
        assert_eq!(wire_due("2026-12-30 09:00", tz).unwrap(), DATE);
        for raw in [DATE, "2026-12-30T01:00:00.000+0000", "2026-12-30T09:00:00+08:00",
            "2026-12-30T01:00:00Z"]
        {
            assert_eq!(wire_time(timestamp(Some(raw)).unwrap(), tz).unwrap(), DATE);
        }
        for code in [401, 403, 429, 500, 502] {
            let err = http("GET", "/project", code, "synthetic exceed_query_limit").list_projects().unwrap_err();
            assert!(!err.message().contains("synthetic"));
            match code {
                401 | 403 => assert!(matches!(err, ApiError::Auth(_))),
                429 | 500 => assert_eq!(err, ApiError::RateLimited),
                _ => assert!(matches!(err, ApiError::Other(_))),
            }
        }
        for code in [200, 201] {
            http("POST", "/project/p/task/t/complete", code, "").complete_task("p", "t").unwrap();
            http("DELETE", "/project/p/task/t", code, "").delete_task("p", "t").unwrap();
        }
        http("DELETE", "/project/p/task/t", 404, "").delete_task("p", "t").unwrap();
        assert!(http("GET", "/project/p/task/t", 404, "").get_task("p", "t").unwrap().is_none());
        assert!(http("POST", "/task", 201, "").create_task(&task("t")).unwrap().is_none());
        let body = r#"{"id":"t","title":"title","projectId":"inbox12345","sortOrder":-5000000001}"#;
        let created = http("POST", "/task", 200, body).create_task(&task("t")).unwrap().unwrap();
        assert_eq!(created.sort_order, Some(-5_000_000_001));
        assert_eq!(created.project_id, INBOX);
        http("POST", "/task/t", 200, "").update_task("t", &created).unwrap();
        let fetched = http("GET", "/project/p/task/t", 200, body).get_task("p", "t").unwrap().unwrap();
        assert_eq!(fetched, created);
    }
}
