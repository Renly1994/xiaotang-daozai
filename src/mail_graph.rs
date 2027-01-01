//! 微软云邮箱。岛内使用短编号，所有服务器写操作都绑定原始不可变邮件 ID。
use super::{microsoft::request, Account, Event, Item, Parsed, Status};
use crate::mail_manage::{Action, Folder, Request, Snapshot};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Sender,
    },
};

pub(super) const PROBE: &str = "/v1.0/me/mailFolders/inbox/messages?$select=id&$top=1";
const FIELDS: &str = "id,isRead,receivedDateTime,subject,from,body";
const INVALID: &str = "微软邮件列表异常，请刷新后重试";
const STALE: &str = "邮件列表已变化，请刷新后重试";
type Api<'a> = dyn FnMut(&str, &str, &str) -> Result<Value, String> + 'a;

fn folder_name(folder: Folder) -> &'static str {
    match folder {
        Folder::Inbox => "inbox",
        Folder::Trash => "deleteditems",
    }
}
fn short_id(raw: &str) -> u32 {
    let digest = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    u32::from_be_bytes(digest.as_ref()[..4].try_into().unwrap()).max(1)
}
fn id(message: &Value) -> Result<&str, String> {
    message["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| INVALID.into())
}
fn path(folder: Folder, id: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
    format!("/v1.0/me/mailFolders/{}/messages/{encoded}", folder_name(folder))
}
fn received(message: &Value) -> Result<chrono::DateTime<chrono::FixedOffset>, String> {
    chrono::DateTime::parse_from_rfc3339(message["receivedDateTime"].as_str().ok_or(INVALID)?)
        .map_err(|_| INVALID.into())
}
fn item(account: &Account, message: &Value) -> Result<Item, String> {
    let uid = short_id(id(message)?);
    let date = received(message)?;
    let sender = &message["from"]["emailAddress"];
    let from =
        ["name", "address"].iter().find_map(|k| sender[*k].as_str().filter(|s| !s.is_empty())).unwrap_or("未知发件人");
    let subject = message["subject"].as_str().filter(|s| !s.is_empty()).unwrap_or("（无主题）");
    let body = &message["body"];
    let content = body["content"].as_str().unwrap_or_default();
    let html = body["contentType"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("html"));
    let parsed = Parsed {
        from: from.into(),
        subject: subject.into(),
        calendar: String::new(),
        html: if html { content.into() } else { String::new() },
        text: if html { String::new() } else { content.into() },
        emphasized: if html { crate::otp::emphasized(content) } else { vec![] },
    };
    Ok(Item {
        account: account.email.clone(),
        uid,
        received_unix: Some(date.timestamp()),
        time: date.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string(),
        code: super::code_of(&parsed),
        summary: super::body_of(&parsed).into(),
        links: super::links_of(&parsed),
        html: parsed.html.into(),
        subject: parsed.subject,
        from: parsed.from,
        meeting: None,
    })
}
fn page(api: &mut Api, folder: Folder, query: &str, limit: usize) -> Result<Vec<Value>, String> {
    let root = format!("/v1.0/me/mailFolders/{}/messages", folder_name(folder));
    let mut next = format!("{root}?{query}");
    let mut rows = Vec::new();
    let mut visited = std::collections::HashSet::new();
    loop {
        let mut data = api("GET", &next, "")?;
        let values = data["value"].as_array_mut().ok_or(INVALID)?;
        // 过滤后的空页也可能带有下一页，须以服务端的分页链接为准。
        rows.append(values);
        if rows.len() >= limit {
            rows.truncate(limit);
            break;
        }
        let Some(link) = data["@odata.nextLink"].as_str() else {
            break;
        };
        let dest = link.strip_prefix("https://graph.microsoft.com").ok_or(INVALID)?;
        visited.insert(next);
        if visited.contains(dest) || !dest.starts_with(&format!("{root}?")) {
            return Err(INVALID.into());
        }
        next = dest.into();
    }
    Ok(rows)
}
fn list(api: &mut Api, folder: Folder, limit: usize, body: bool) -> Result<Vec<Value>, String> {
    let select = if body { FIELDS } else { "id,isRead,receivedDateTime" };
    page(api, folder, &format!("$select={select}&$orderby=receivedDateTime%20desc&$top={limit}"), limit)
}
fn detail(api: &mut Api, folder: Folder, row: Value) -> Result<Value, String> {
    if row["body"].is_object() {
        return Ok(row);
    }
    let expected = id(&row)?;
    let full = api("GET", &format!("{}?$select={FIELDS}", path(folder, expected)), "")?;
    if id(&full)? != expected {
        return Err(STALE.into());
    }
    Ok(full)
}

#[derive(Default)]
pub(super) struct Inbox {
    newest: Option<i64>,
    seen: std::collections::VecDeque<String>,
}
impl Inbox {
    fn poll(&mut self, account: &Account, api: &mut Api) -> Result<Vec<(Item, bool)>, String> {
        let initial = self.newest.is_none();
        let rows = list(api, Folder::Inbox, if initial { 20 } else { 60 }, initial)?;
        let mut newest = self.newest.unwrap_or(0);
        let mut items = Vec::new();
        let mut added = Vec::new();
        for row in rows.into_iter().rev() {
            let key = id(&row)?.to_owned();
            let timestamp = received(&row)?.timestamp_millis();
            if self.seen.contains(&key) || self.newest.is_some_and(|last| timestamp < last) {
                continue;
            }
            newest = newest.max(timestamp);
            items.push((item(account, &detail(api, Folder::Inbox, row)?)?, !initial));
            added.push(key);
        }
        self.newest = Some(newest);
        self.seen.extend(added);
        while self.seen.len() > 120 {
            self.seen.pop_front();
        }
        Ok(items)
    }
}
pub(super) fn monitor(account: &Account, stop: &AtomicBool, interval: &AtomicU64, ev: &Sender<Event>) {
    let mut inbox = Inbox::default();
    let mut ready = false;
    let status = |status| {
        let _ = ev.send(Event::Status { account: account.email.clone(), status });
    };
    status(Status::Connecting);
    while !stop.load(Ordering::Relaxed) {
        let result = inbox.poll(account, &mut |method, path, body| {
            if stop.load(Ordering::Relaxed) {
                return Err("已停止收信".into());
            }
            request(account, method, path, body)
        });
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let secs = match result {
            Ok(items) => {
                for (item, new) in items {
                    let _ = ev.send(Event::Mail { item, new });
                }
                if !ready {
                    status(Status::Ready);
                    ready = true;
                }
                interval.load(Ordering::Relaxed)
            }
            Err(e) => {
                ready = false;
                status(Status::Failed(e));
                60
            }
        };
        if super::service::sleep_stop(stop, secs) {
            break;
        }
    }
}

fn change(req: &Request, api: &mut Api) -> Result<(), String> {
    let folder = req.folder;
    if req.action == Action::Load {
        return Ok(());
    }
    if req.validity != Some(short_id(&req.account.credential_key())) {
        return Err(STALE.into());
    }
    match req.action {
        Action::ReadAll => {
            let rows = page(api, folder, "$select=id&$filter=isRead%20eq%20false&$top=100", usize::MAX)?;
            for batch in rows.chunks(20) {
                let mut requests = Vec::new();
                for (i, row) in batch.iter().enumerate() {
                    let target = path(folder, id(row)?);
                    requests.push(json!({"id":i.to_string(),"method":"PATCH","url":&target["/v1.0".len()..],
                        "headers":{"Content-Type":"application/json","Prefer":"IdType=\"ImmutableId\""},"body":{"isRead":true}}));
                }
                let data = api("POST", "/v1.0/$batch", &json!({"requests":requests}).to_string())?;
                let replies = data["responses"].as_array().ok_or(INVALID)?;
                if replies.len() != batch.len()
                    || replies.iter().any(|r| !matches!(r["status"].as_u64(), Some(200..=299)))
                {
                    return Err("部分邮件未能标为已读，请刷新后重试".into());
                }
            }
        }
        Action::Read { uid, .. } | Action::Move { uid } => {
            let original = req
                .graph_ids
                .get(&uid)
                .map(String::as_str)
                .filter(|s| !s.is_empty() && short_id(s) == uid)
                .ok_or(STALE)?;
            let target = path(folder, original);
            if let Action::Read { seen, .. } = req.action {
                api("PATCH", &target, &json!({"isRead":seen}).to_string())?;
            } else {
                let dest = if folder == Folder::Inbox { "deleteditems" } else { "inbox" };
                api("POST", &format!("{target}/move"), &json!({"destinationId":dest}).to_string())?;
            }
        }
        Action::Load => {}
    }
    Ok(())
}
fn snapshot(req: &Request, api: &mut Api) -> Result<Snapshot, String> {
    change(req, api)?;
    let validity = short_id(&req.account.credential_key());
    let mut graph_ids = HashMap::new();
    let mut entries = Vec::new();
    let mut items = Vec::new();
    let rows = list(api, req.folder, req.known.len().clamp(20, 60), req.known.is_empty())?;
    for row in rows {
        let original = id(&row)?;
        let uid = short_id(original);
        if graph_ids.insert(uid, original.to_owned()).is_some() {
            return Err(INVALID.into());
        }
        entries.push((uid, row["isRead"].as_bool().ok_or(INVALID)?));
        if req.validity != Some(validity) || !req.known.contains(&uid) {
            items.push(item(&req.account, &detail(api, req.folder, row)?)?);
        }
    }
    // 本机回收站里的邮件可能已经不在最近一页，按原始 ID 单独补读。
    for &(v, uid) in &req.extra {
        if v != validity || graph_ids.contains_key(&uid) {
            continue;
        }
        let Some(original) = req.graph_ids.get(&uid).filter(|id| short_id(id) == uid) else {
            continue;
        };
        let row = api("GET", &format!("{}?$select={FIELDS}", path(req.folder, original)), "")?;
        if row.is_null() {
            continue;
        }
        if id(&row)? != original {
            return Err(STALE.into());
        }
        graph_ids.insert(uid, original.clone());
        entries.push((uid, row["isRead"].as_bool().ok_or(INVALID)?));
        if !req.known.contains(&uid) {
            items.push(item(&req.account, &row)?);
        }
    }
    Ok(Snapshot { validity, entries, items, graph_ids })
}
pub(crate) fn manage(req: &Request) -> Result<Snapshot, String> {
    snapshot(req, &mut |method, path, body| request(&req.account, method, path, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn account() -> Account {
        Account {
            email: "test@outlook.com".into(),
            provider: super::super::Provider::Microsoft,
            enabled: true,
            use_windows_proxy: false,
            custom: None,
        }
    }
    fn msg(id: &str) -> Value {
        json!({"id":id,"receivedDateTime":"2026-12-01T09:01:02Z","isRead":false,"subject":"登录验证","from":{"emailAddress":{"name":"测试"}},"body":{"contentType":"html","content":"<p>验证码：<b>906213</b></p>"}})
    }
    #[test]
    fn first_sync_is_silent_and_only_unseen_ids_notify() {
        let mut inbox = Inbox::default();
        let first = inbox.poll(&account(), &mut |_, _, _| Ok(json!({"value":[msg("1")]}))).unwrap();
        assert_eq!(first.len(), 1);
        assert!(!first[0].1);
        assert_eq!(first[0].0.code.as_deref(), Some("906213"));
        let mut api = |_: &str, _: &str, _: &str| Ok(json!({"value":[msg("2"),msg("1")]}));
        let next = inbox.poll(&account(), &mut api).unwrap();
        assert_eq!(next.len(), 1);
        assert!(next[0].1);
        assert!(inbox.poll(&account(), &mut api).unwrap().is_empty());
    }
    #[test]
    fn local_trash_recovers_older_graph_messages_without_writing() {
        let a = account();
        let v = short_id(&a.credential_key());
        let uid = short_id("old");
        let req = Request {
            account: a,
            folder: Folder::Inbox,
            validity: Some(v),
            action: Action::Load,
            extra: vec![(v, uid)],
            known: vec![],
            graph_ids: HashMap::from([(uid, "old".into())]),
        };
        let snapshot = snapshot(&req, &mut |method, path, _| {
            assert_eq!(method, "GET");
            if path.contains("/messages/old?") {
                Ok(msg("old"))
            } else {
                Ok(json!({"value":[]}))
            }
        })
        .unwrap();
        assert_eq!(snapshot.items[0].uid, uid);
        assert_eq!(snapshot.graph_ids.get(&uid).unwrap(), "old");
    }
    #[test]
    fn graph_paging_continues_after_an_empty_page_and_rejects_cycles() {
        let root = "https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages";
        let rows = page(&mut |_, url, _| {
            if url.ends_with("?first") {
                Ok(json!({"value":[], "@odata.nextLink": format!("{root}?second")}))
            } else {
                assert!(url.ends_with("?second"));
                Ok(json!({"value":[{"id":"last"}]}))
            }
        }, Folder::Inbox, "first", 20).unwrap();
        assert_eq!(rows, [json!({"id":"last"})]);

        let mut calls = 0;
        let result = page(&mut |_, _, _| {
            calls += 1;
            let next = if calls == 1 { "second" } else { "first" };
            Ok(json!({"value":[{"id":calls}], "@odata.nextLink": format!("{root}?{next}")}))
        }, Folder::Inbox, "first", 3);
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }
    #[test]
    fn graph_read_all_checks_each_batch_result() {
        let a = account();
        let req = Request {
            validity: Some(short_id(&a.credential_key())),
            account: a,
            folder: Folder::Inbox,
            action: Action::ReadAll,
            known: vec![],
            extra: vec![],
            graph_ids: Default::default(),
        };
        let mut sizes = vec![];
        let failed = change(&req, &mut |verb, path, body| {
            if verb == "GET" {
                return Ok(json!({"value":(0..21).map(|n|json!({"id":n.to_string()})).collect::<Vec<_>>()}));
            }
            assert_eq!(path, "/v1.0/$batch");
            let data: Value = serde_json::from_str(body).unwrap();
            let rows = data["requests"].as_array().unwrap();
            sizes.push(rows.len());
            Ok(
                json!({"responses":rows.iter().map(|_|json!({"status":if rows.len()==1{403}else{200}})).collect::<Vec<_>>()}),
            )
        });
        assert!(failed.is_err());
        assert_eq!(sizes, [20, 1]);
    }
    #[test]
    fn graph_reads_and_moves_are_bound_to_the_snapshot() {
        let mut req = Request {
            account: account(),
            folder: Folder::Inbox,
            action: Action::Load,
            validity: None,
            known: vec![],
            extra: vec![],
            graph_ids: Default::default(),
        };
        let snap = snapshot(&req, &mut |method, _, _| {
            assert_eq!(method, "GET");
            Ok(json!({"value":[msg("ab/c+=")]}))
        })
        .unwrap();
        let uid = snap.entries[0].0;
        req.action = Action::Move { uid };
        assert!(change(&req, &mut |_, _, _| panic!()).is_err());
        req.validity = Some(snap.validity);
        req.graph_ids = snap.graph_ids;
        for (folder, action, method, payload) in [
            (Folder::Inbox, Action::Move { uid }, "POST", json!({"destinationId":"deleteditems"})),
            (Folder::Trash, Action::Move { uid }, "POST", json!({"destinationId":"inbox"})),
            (Folder::Inbox, Action::Read { uid, seen: true }, "PATCH", json!({"isRead":true})),
        ] {
            req.action = action;
            req.folder = folder;
            let mut count = 0;
            change(&req, &mut |verb, path, body| {
                count += 1;
                assert_eq!(verb, method);
                assert!(path.contains("ab%2Fc%2B%3D"));
                assert_eq!(serde_json::from_str::<Value>(body).unwrap(), payload);
                Ok(Value::Null)
            })
            .unwrap();
            assert_eq!(count, 1);
        }
    }
}
