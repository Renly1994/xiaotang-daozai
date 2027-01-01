use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum Cmd {
    Sync(Vec<Account>, u32),
    Test(Account, String),
}

pub struct Service {
    cmd: Sender<Cmd>,
    ev: Receiver<Event>,
    manage: Sender<crate::mail_manage::Request>,
    done: Receiver<crate::mail_manage::Completed>,
}

impl Service {
    pub fn start() -> Self {
        let (ev_tx, ev_rx) = channel();
        let (cmd_tx, cmd_rx) = channel();
        let _ = std::thread::Builder::new()
            .name("daozai-mail".into())
            .spawn(move || supervisor(cmd_rx, ev_tx));
        let (manage, done) = crate::mail_manage::start();
        Self {
            cmd: cmd_tx,
            ev: ev_rx,
            manage,
            done,
        }
    }

    pub fn sync(&self, accounts: &[Account], interval_secs: u32) {
        let _ = self.cmd.send(Cmd::Sync(accounts.to_vec(), interval_secs));
    }

    pub fn test(&self, account: Account, password: String) {
        let _ = self.cmd.send(Cmd::Test(account, password));
    }

    pub fn manage(&self, request: crate::mail_manage::Request) {
        let _ = self.manage.send(request);
    }

    pub fn try_recv(&self) -> Option<Event> {
        self.done
            .try_recv()
            .ok()
            .map(Event::Managed)
            .or_else(|| self.ev.try_recv().ok())
    }
}

fn supervisor(cmd_rx: Receiver<Cmd>, ev: Sender<Event>) {
    struct Worker {
        account: Account,
        revision: u64,
        stop: Arc<AtomicBool>,
        handle: std::thread::JoinHandle<()>,
    }
    let mut workers: HashMap<String, Worker> = HashMap::new();
    let interval = Arc::new(AtomicU64::new(120));
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Sync(accounts, secs) => {
                interval.store(secs.clamp(30, 900) as u64, Ordering::Relaxed);
                let wanted: HashMap<String, Account> = accounts
                    .into_iter()
                    .filter(|a| a.enabled)
                    .map(|a| (key(&a), a))
                    .collect();
                workers.retain(|k, worker| {
                    let keep = wanted.get(k) == Some(&worker.account)
                        && !worker.handle.is_finished()
                        && worker.revision == secrets::revision(&worker.account.credential_key());
                    if !keep {
                        worker.stop.store(true, Ordering::Relaxed);
                    }
                    keep
                });
                for (k, account) in wanted {
                    if workers.contains_key(&k) {
                        continue;
                    }
                    let stop = Arc::new(AtomicBool::new(false));
                    let flag = stop.clone();
                    let ev = ev.clone();
                    let iv = interval.clone();
                    let name = "daozai-mail".to_string();
                    let running_account = account.clone();
                    let revision = secrets::revision(&account.credential_key());
                    if let Ok(handle) = std::thread::Builder::new()
                        .name(name)
                        .spawn(move || worker(account, flag, iv, ev))
                    {
                        workers.insert(
                            k,
                            Worker {
                                stop,
                                handle,
                                revision,
                                account: running_account,
                            },
                        );
                    }
                }
            }
            Cmd::Test(account, password) => {
                let worker = ev.clone();
                let fallback = ev.clone();
                let email = account.email.clone();
                let spawned = std::thread::Builder::new()
                    .name("daozai-mail-test".into())
                    .spawn(move || {
                        let result = net::probe(&account, &password);
                        let _ = worker.send(Event::Test {
                            account: account.email,
                            ok: result.is_ok(),
                            note: result.err().unwrap_or_else(|| {
                                crate::tr!("连接成功", "Connection successful").into()
                            }),
                        });
                    });
                // 线程起不来时仍要发结果事件：界面靠它解除「测试中」，
                // 不发的话按钮会永久停在禁用状态，只能重启应用。
                if spawned.is_err() {
                    let _ = fallback.send(Event::Test {
                        account: email,
                        ok: false,
                        note: crate::tr!(
                            "无法启动测试线程，请稍后重试",
                            "Could not start the test thread. Try again later."
                        )
                        .into(),
                    });
                }
            }
        }
    }
    for worker in workers.into_values() {
        worker.stop.store(true, Ordering::Relaxed);
    }
}

fn sleep_stop(stop: &AtomicBool, secs: u64) -> bool {
    sleep_until_stop(stop, Instant::now() + Duration::from_secs(secs))
}

fn sleep_until_stop(stop: &AtomicBool, deadline: Instant) -> bool {
    while !stop.load(Ordering::Relaxed) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(500)));
    }
    true
}

// 只在轮询分支保活。各类邮箱都在同一个检查截止点按 UID 查新邮件。
fn wait_for_poll<S: std::io::Read + std::io::Write>(
    session: &mut imap::Session<S>,
    start: Instant,
    secs: u64,
    allow_noop: &mut bool,
    mut wait_until: impl FnMut(Instant) -> bool,
) -> imap::Result<()> {
    const KEEPALIVE: Duration = Duration::from_secs(45);
    let deadline = start + Duration::from_secs(secs);
    let mut previous = start;
    loop {
        let wake = if *allow_noop {
            (previous + KEEPALIVE).min(deadline)
        } else {
            deadline
        };
        if wait_until(wake) || !*allow_noop {
            return Ok(());
        }
        // NOOP 可携带 EXISTS、EXPUNGE、FETCH 等通知；收信以随后的 UID 查询为准。
        match session.run_command_and_check_ok("NOOP") {
            Ok(()) => {}
            // 服务器明确拒绝保活时，保留当前连接，按原间隔用 UID 查询。
            Err(imap::Error::No(_) | imap::Error::Bad(_)) => *allow_noop = false,
            Err(error) => return Err(error),
        }
        let now = Instant::now();
        if wake == deadline || now >= deadline {
            return Ok(());
        }
        previous = wake.max(now);
    }
}

fn next_retry_delay(base: u64, failures: &mut u32) -> u64 {
    let multiplier = 2u64.pow((*failures).min(6));
    let delay = base.saturating_mul(multiplier).min(60);
    *failures = failures.saturating_add(1);
    delay
}

fn wait_for_change<T: std::io::Read + std::io::Write + imap::extensions::idle::SetReadTimeout>(
    session: &mut imap::Session<T>,
) -> imap::Result<()> {
    // 优先响应服务器推送；定期补查，避免服务端漏推送时长时间没有提醒。
    session
        .idle()?
        .wait_with_timeout(Duration::from_secs(10))
        .map(|_| ())
}

#[test]
fn idle_without_push_returns_for_a_fallback_check() {
    use std::io::{BufRead, Write};
    for push in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(14)))
                .unwrap();
            let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
            write!(socket, "* OK ready\r\n").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            write!(
                socket,
                "{} OK logged in\r\n",
                line.split_whitespace().next().unwrap()
            )
            .unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            let tag = line.split_whitespace().next().unwrap().to_string();
            assert!(line.contains("IDLE"));
            write!(socket, "+ idling\r\n").unwrap();
            if push {
                write!(socket, "* 1 EXISTS\r\n").unwrap();
            }
            line.clear();
            if reader.read_line(&mut line).is_err() {
                return false;
            }
            assert_eq!(line, "DONE\r\n");
            write!(socket, "{tag} OK idle ended\r\n").unwrap();
            true
        });
        let mut client = imap::Client::new(std::net::TcpStream::connect(address).unwrap());
        client.read_greeting().unwrap();
        let mut session = client.login("test", "test").unwrap();
        let start = std::time::Instant::now();
        let result = wait_for_change(&mut session);
        assert!(
            server.join().unwrap(),
            "服务端未推送时，必须在 14 秒内主动结束等待并补查"
        );
        result.unwrap();
        if push {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "有推送时必须立即处理，不能等待检查间隔"
            );
        }
    }
}

/// IDLE 握手期间，服务器可能不发续行而直接结束这条命令，或先发未标记的状态行。
/// 这两种情况都必须变成普通错误，不能让等待推送的路径 panic。
#[test]
fn idle_handshake_without_a_continuation_never_panics() {
    use std::io::{BufRead, Write};
    // tagged_ok：服务器直接回带标签的 OK（不接受 IDLE）；untagged_first：先发未标记行再回带标签的 OK。
    for (label, after_idle) in [
        ("tagged_ok", "a2 OK idle ended\r\n"),
        ("untagged_first", "* 1 EXISTS\r\na2 OK idle ended\r\n"),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
            write!(socket, "* OK ready\r\n").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let tag = line.split_whitespace().next().unwrap().to_string();
            write!(socket, "{tag} OK logged in\r\n").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("IDLE"));
            let tag = line.split_whitespace().next().unwrap().to_string();
            write!(socket, "{}", after_idle.replace("a2", &tag)).unwrap();
            // 客户端若仍发 DONE，回复后结束；不再发送任何数据。
            line.clear();
            let _ = reader.read_line(&mut line);
            true
        });
        let mut client = imap::Client::new(std::net::TcpStream::connect(address).unwrap());
        client.read_greeting().unwrap();
        let mut session = client.login("test", "test").unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wait_for_change(&mut session)
        }));
        let outcome = result.unwrap_or_else(|_| panic!("{label}：IDLE 握手不应 panic"));
        assert!(outcome.is_err(), "{label}：没有续行时必须返回错误");
        drop(session);
        let _ = server.join();
    }
}

/// 服务器在续行之前先发未标记行时，握手仍应识别出续行并进入推送等待。
/// 不能把续行当成普通响应一直读到超时，那样会反复重连且永远收不到推送。
#[test]
fn idle_handshake_accepts_a_continuation_after_untagged_lines() {
    use std::io::{BufRead, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
        write!(socket, "* OK ready\r\n").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let tag = line.split_whitespace().next().unwrap().to_string();
        write!(socket, "{tag} OK logged in\r\n").unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("IDLE"));
        let tag = line.split_whitespace().next().unwrap().to_string();
        // 配额告警与新邮件通知都可能在续行之前到达。
        write!(socket, "* NO [ALERT] Quota near limit\r\n* 1 EXISTS\r\n+ idling\r\n").unwrap();
        // 握手成功后推送才到达；客户端应立即返回，而不是等满等待窗口。
        std::thread::sleep(Duration::from_secs(1));
        write!(socket, "* 2 EXISTS\r\n").unwrap();
        line.clear();
        if reader.read_line(&mut line).is_err() {
            return false;
        }
        assert_eq!(line, "DONE\r\n");
        write!(socket, "{tag} OK idle ended\r\n").unwrap();
        true
    });
    let mut client = imap::Client::new(std::net::TcpStream::connect(address).unwrap());
    client.read_greeting().unwrap();
    let mut session = client.login("test", "test").unwrap();
    let start = std::time::Instant::now();
    let result = wait_for_change(&mut session);
    assert!(
        server.join().unwrap(),
        "握手必须识别出续行并进入推送等待，而不是读到超时"
    );
    result.unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "续行之后的推送应立即返回，不能等满等待窗口"
    );
}


fn worker(account: Account, stop: Arc<AtomicBool>, interval: Arc<AtomicU64>, ev: Sender<Event>) {
    if let Err(error) = account.endpoint() {
        let _ = ev.send(Event::Status {
            account: account.email,
            status: Status::Failed(error),
        });
        return;
    }
    let mut last_uid = None;
    let mut last_validity = None;
    let mut failures = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let _ = ev.send(Event::Status {
            account: account.email.clone(),
            status: Status::Connecting,
        });
        let password = match secrets::load(&account.credential_key()) {
            Ok(p) => p,
            Err(e) => {
                let _ = ev.send(Event::Status {
                    account: account.email.clone(),
                    status: Status::Auth(e),
                });
                if sleep_stop(&stop, next_retry_delay(60, &mut failures)) {
                    return;
                }
                continue;
            }
        };
        let connection = net::connect(&account, &password);
        drop(password);
        let mut session = match connection {
            Ok(s) => s,
            Err(e) => {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let _ = ev.send(Event::Status {
                    account: account.email.clone(),
                    status: Status::Failed(e),
                });
                if sleep_stop(&stop, next_retry_delay(30, &mut failures)) {
                    return;
                }
                continue;
            }
        };
        if stop.load(Ordering::Relaxed) {
            let _ = session.logout();
            return;
        }
        let Ok(mailbox) = session.examine("INBOX") else {
            let _ = ev.send(Event::Status {
                account: account.email.clone(),
                status: Status::Failed(
                    crate::tr!("无法打开收件箱", "Could not open the inbox").into(),
                ),
            });
            if sleep_stop(&stop, next_retry_delay(30, &mut failures)) {
                return;
            }
            continue;
        };
        if mailbox.uid_validity.is_none() || mailbox.uid_validity != last_validity {
            last_uid = None;
        }
        last_validity = mailbox.uid_validity;
        let connected_at = std::time::Instant::now();
        match monitor(&mut session, &account, &mut last_uid, &stop, &interval, &ev) {
            Ok(()) => return,
            Err(note) => {
                let _ = ev.send(Event::Status {
                    account: account.email.clone(),
                    status: Status::Failed(note),
                });
            }
        }
        if connected_at.elapsed() >= Duration::from_secs(60) {
            failures = 0;
        }
        if sleep_stop(&stop, next_retry_delay(10, &mut failures)) {
            return;
        }
    }
}

fn monitor<S: std::io::Read + std::io::Write + imap::extensions::idle::SetReadTimeout>(
    session: &mut imap::Session<S>,
    account: &Account,
    last_uid: &mut Option<u32>,
    stop: &AtomicBool,
    interval: &AtomicU64,
    ev: &Sender<Event>,
) -> Result<(), String> {
    match last_uid {
        Some(last) => fetch_new(session, account, last, ev).map_err(|_| {
            crate::tr!(
                "读取新邮件失败，正在重连",
                "Could not read new messages. Reconnecting…"
            )
        })?,
        None => {
            *last_uid = Some(recent(session, account, ev).map_err(|_| {
                crate::tr!(
                    "读取最近邮件失败，正在重连",
                    "Could not read recent messages. Reconnecting…"
                )
            })?);
        }
    }
    let mut allow_noop = true;
    let mut idle_supported = session
        .capabilities()
        .map_err(|_| {
            crate::tr!(
                "读取收信能力失败，正在重连",
                "Could not read mail server capabilities. Reconnecting…"
            )
        })?
        .has_str("IDLE");
    let _ = ev.send(Event::Status {
        account: account.email.clone(),
        status: Status::Ready,
    });
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = session.logout();
            return Ok(());
        }
        let previous = *last_uid;
        let cycle_started = std::time::Instant::now();
        if idle_supported {
            match wait_for_change(session) {
                Ok(()) => {}
                // 服务器明确拒绝推送时，本次连接改为轮询；重连后重新检查推送能力。
                Err(imap::Error::No(_) | imap::Error::Bad(_)) => idle_supported = false,
                Err(_) => {
                    return Err(crate::tr!(
                        "邮件推送连接中断，正在重连",
                        "The push connection dropped. Reconnecting…"
                    )
                    .into())
                }
            }
        } else {
            wait_for_poll(
                session,
                cycle_started,
                interval.load(Ordering::Relaxed),
                &mut allow_noop,
                |at| sleep_until_stop(stop, at),
            )
            .map_err(|_| {
                crate::tr!(
                    "邮件连接中断，正在重连",
                    "The mail connection dropped. Reconnecting…"
                )
            })?;
        }
        if stop.load(Ordering::Relaxed) {
            let _ = session.logout();
            return Ok(());
        }
        fetch_new(session, account, last_uid.as_mut().unwrap(), ev).map_err(|_| {
            crate::tr!(
                "读取新邮件失败，正在重连",
                "Could not read new messages. Reconnecting…"
            )
        })?;
        if idle_supported
            && *last_uid == previous
            && cycle_started.elapsed() < Duration::from_secs(5)
        {
            if sleep_stop(stop, 5) {
                let _ = session.logout();
                return Ok(());
            }
            // 冷却后补读新邮件，并消费等待期间到达的通知，再进入下一轮推送等待。
            fetch_new(session, account, last_uid.as_mut().unwrap(), ev).map_err(|_| {
                crate::tr!(
                    "读取新邮件失败，正在重连",
                    "Could not read new messages. Reconnecting…"
                )
            })?;
        }
    }
}

#[cfg(test)]
mod receiving_tests {
    use super::*;
    use std::{
        io::{BufRead, Write},
        net::{TcpListener, TcpStream},
    };

    #[derive(Clone, Copy)]
    enum Scenario {
        RejectedIdle,
        SupportedIdle,
        EmptyIdle,
        CooldownMail,
        InitialMailbox,
        DisconnectedIdle,
        BrokenHistory,
        Burst,
        PollKeepalive,
        BrokenNoop,
        RefusedNoop,
    }

    fn inbox(
        scenario: Scenario,
    ) -> (
        imap::Session<TcpStream>,
        Arc<AtomicBool>,
        std::thread::JoinHandle<Vec<String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let timeout = if matches!(scenario, Scenario::EmptyIdle | Scenario::CooldownMail) {
                8
            } else {
                2
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(timeout)))
                .unwrap();
            let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
            let mut commands = Vec::new();
            let mut idle_tag = String::new();
            let mut idle_started = false;
            let mut fetches = 0;
            let mut searches = 0;
            write!(socket, "* OK ready\r\n").unwrap();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(error) => panic!("模拟收信连接读取失败：{error}"),
                }
                let line = line.trim_end();
                commands.push(line.to_string());
                if line == "DONE" {
                    if matches!(
                        scenario,
                        Scenario::SupportedIdle | Scenario::EmptyIdle | Scenario::CooldownMail
                    ) {
                        write!(socket, "{idle_tag} OK idle ended\r\n").unwrap();
                    } else {
                        write!(socket, "{idle_tag} BAD not idling\r\n").unwrap();
                    }
                    continue;
                }
                let (tag, command) = line.split_once(' ').unwrap();
                if command.starts_with("LOGIN ") {
                    write!(socket, "{tag} OK login\r\n").unwrap();
                } else if command.starts_with("UID SEARCH ") {
                    searches += 1;
                    let uids = match scenario {
                        Scenario::EmptyIdle => "",
                        Scenario::CooldownMail if searches < 3 => "",
                        Scenario::RejectedIdle | Scenario::SupportedIdle if !idle_started => "",
                        Scenario::BrokenHistory | Scenario::InitialMailbox => "42",
                        Scenario::Burst => "1 2 3 4 5 6 7",
                        _ => "41",
                    };
                    if uids.is_empty() {
                        write!(socket, "* SEARCH\r\n{tag} OK search\r\n").unwrap();
                    } else {
                        write!(socket, "* SEARCH {uids}\r\n{tag} OK search\r\n").unwrap();
                    }
                } else if command.starts_with("UID FETCH ") {
                    if matches!(scenario, Scenario::BrokenHistory) {
                        write!(socket, "* BYE connection lost\r\n").unwrap();
                        break;
                    }
                    let uid = command.split_whitespace().nth(2).unwrap();
                    let header=format!("From: sender@example.com\r\nSubject: mail-{uid}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n");
                    let body = "ordinary message";
                    write!(socket,"* 1 FETCH (UID {uid} BODY[HEADER] {{{}}}\r\n{header} BODY[TEXT] {{{}}}\r\n{body})\r\n{tag} OK fetch\r\n",header.len(),body.len()).unwrap();
                    fetches += 1;
                    if matches!(scenario, Scenario::SupportedIdle | Scenario::CooldownMail)
                        && fetches == 2
                    {
                        server_stop.store(true, Ordering::Relaxed);
                    }
                } else if command == "CAPABILITY" {
                    let capabilities = if matches!(scenario, Scenario::InitialMailbox) {
                        "IMAP4rev1"
                    } else {
                        "IMAP4rev1 IDLE"
                    };
                    write!(
                        socket,
                        "* CAPABILITY {capabilities}\r\n{tag} OK capabilities\r\n"
                    )
                    .unwrap();
                } else if command == "IDLE" {
                    if matches!(scenario, Scenario::EmptyIdle) && idle_started {
                        server_stop.store(true, Ordering::Relaxed);
                    }
                    idle_started = true;
                    idle_tag = tag.to_string();
                    if matches!(scenario, Scenario::RejectedIdle) {
                        write!(socket, "{tag} NO IDLE unavailable\r\n").unwrap();
                    } else if matches!(
                        scenario,
                        Scenario::SupportedIdle | Scenario::EmptyIdle | Scenario::CooldownMail
                    ) {
                        write!(socket, "+ idling\r\n* 1 EXISTS\r\n").unwrap();
                    } else {
                        write!(socket, "* BYE connection lost\r\n").unwrap();
                        break;
                    }
                } else if command == "NOOP" {
                    if matches!(scenario, Scenario::RefusedNoop) {
                        write!(socket, "{tag} BAD unavailable\r\n").unwrap();
                        continue;
                    }
                    if matches!(scenario, Scenario::BrokenNoop) {
                        write!(socket, "* BYE closing\r\n").unwrap();
                        break;
                    }
                    if matches!(scenario, Scenario::PollKeepalive) {
                        write!(socket, "* 1 EXISTS\r\n* 1 FETCH (FLAGS (\\Seen))\r\n").unwrap();
                    } else {
                        server_stop.store(true, Ordering::Relaxed);
                    }
                    write!(socket, "{tag} OK noop\r\n").unwrap();
                } else if command == "LOGOUT" {
                    write!(socket, "* BYE logout\r\n{tag} OK logout\r\n").unwrap();
                    break;
                } else {
                    panic!("意外的收信命令：{command}");
                }
            }
            commands
        });
        let socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut client = imap::Client::new(socket);
        client.read_greeting().unwrap();
        (
            client.login("synthetic", "synthetic").unwrap(),
            stop,
            server,
        )
    }

    fn account() -> Account {
        Account {
            provider: Provider::Mail163,
            email: "test@163.com".into(),
            enabled: true,
            custom: None,
        }
    }

    #[test]
    fn updating_a_secret_restarts_only_its_own_worker() {
        let service = Service::start();
        let accounts = [
            "mail-worker-a@example.invalid",
            "mail-worker-b@example.invalid",
        ]
        .map(|email| Account {
            email: email.into(),
            ..account()
        });
        service.sync(&accounts, 120);
        let wait = || service.ev.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut missing = 0;
        while missing < 2 {
            match wait() {
                Event::Status {
                    status: Status::Connecting,
                    ..
                } => (),
                Event::Status {
                    status: Status::Auth(_),
                    ..
                } => missing += 1,
                _ => panic!("a missing password should require authorization"),
            }
        }
        let key = accounts[0].credential_key();
        secrets::save(&key, "synthetic").unwrap();
        service.sync(&accounts, 120);
        assert!(
            matches!(wait(), Event::Status { account, status:Status::Connecting } if account == accounts[0].email)
        );
        // 测试构建在 DNS 查询前拒绝外部地址。
        assert!(
            matches!(wait(), Event::Status { account, status:Status::Failed(_) } if account == accounts[0].email)
        );
        assert!(service.ev.recv_timeout(Duration::from_millis(150)).is_err());
        service.sync(&[], 120);
        secrets::delete(&key).unwrap();
    }

    #[test]
    fn polling_keepalives_do_not_fetch_until_the_configured_deadline() {
        for (secs, steps) in [
            (60, vec![45, 60]),
            (120, vec![45, 90, 120]),
            (300, vec![45, 90, 135, 180, 225, 270, 300]),
        ] {
            let (mut session, _, server) = inbox(Scenario::PollKeepalive);
            let start = Instant::now();
            let mut wakes = Vec::new();
            wait_for_poll(&mut session, start, secs, &mut true, |at| {
                wakes.push((at - start).as_secs());
                false
            })
            .unwrap();
            let (tx, _) = channel();
            let mut last = 40;
            fetch_new(&mut session, &account(), &mut last, &tx).unwrap();
            session.logout().unwrap();
            drop(session);
            let commands = server.join().unwrap();
            assert_eq!(wakes, steps);
            let before_search = commands
                .iter()
                .skip(1)
                .take_while(|s| !s.contains("UID SEARCH"))
                .collect::<Vec<_>>();
            assert_eq!(before_search.len(), steps.len());
            assert!(before_search.iter().all(|s| s.ends_with(" NOOP")));
            assert_eq!(
                commands.iter().filter(|s| s.contains("UID SEARCH")).count(),
                1
            );
            assert_eq!(last, 41);
        }
    }
    #[test]
    fn rejected_keepalive_keeps_polling_without_repeated_noops() {
        let (mut session, _, server) = inbox(Scenario::RefusedNoop);
        let mut allow_noop = true;
        let (tx, _) = channel();
        let mut last = 40;
        for steps in [vec![45, 120], vec![120]] {
            let start = Instant::now();
            let mut wakes = Vec::new();
            wait_for_poll(&mut session, start, 120, &mut allow_noop, |at| {
                wakes.push((at - start).as_secs());
                false
            })
            .unwrap();
            assert_eq!(wakes, steps);
            assert!(!allow_noop);
            fetch_new(&mut session, &account(), &mut last, &tx).unwrap();
        }
        session.logout().unwrap();
        drop(session);
        let commands = server.join().unwrap();
        assert_eq!(commands.iter().filter(|s| s.ends_with(" NOOP")).count(), 1);
        assert_eq!(
            commands.iter().filter(|s| s.contains("UID SEARCH")).count(),
            2
        );
        assert_eq!(last, 41);
    }

    #[test]
    fn polling_stops_before_sending_or_after_a_broken_keepalive() {
        for cancel in [true, false] {
            let (mut session, _, server) = inbox(Scenario::BrokenNoop);
            let result = wait_for_poll(&mut session, Instant::now(), 120, &mut true, |_| cancel);
            assert_eq!(result.is_ok(), cancel);
            drop(session);
            let commands = server.join().unwrap();
            assert_eq!(
                commands.iter().filter(|s| s.ends_with(" NOOP")).count(),
                usize::from(!cancel)
            );
            assert!(!commands.iter().any(|s| s.contains("UID SEARCH")));
        }
    }

    #[test]
    fn reconnect_backoff_is_bounded_and_can_reset() {
        let mut failures = 0;
        let delays: Vec<_> = (0..7)
            .map(|_| next_retry_delay(10, &mut failures))
            .collect();
        assert_eq!(delays, vec![10, 20, 40, 60, 60, 60, 60]);
        failures = 0;
        assert_eq!(next_retry_delay(30, &mut failures), 30);
        assert_eq!(next_retry_delay(30, &mut failures), 60);
        assert_eq!(next_retry_delay(60, &mut failures), 60);
    }

    #[test]
    fn cooldown_wait_can_be_cancelled() {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let started = std::time::Instant::now();
        let worker = std::thread::spawn(move || sleep_stop(&worker_stop, 30));
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        assert!(worker.join().unwrap());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "停止监听应打断后台等待"
        );
    }

    #[test]
    fn repeated_empty_pushes_are_throttled() {
        let (mut session, stop, server) = inbox(Scenario::EmptyIdle);
        let (ev, rx) = channel();
        let mut last = Some(40);
        let started = std::time::Instant::now();
        let result = monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(120),
            &ev,
        );
        let elapsed = started.elapsed();
        drop(session);
        let commands = server.join().unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(last, Some(40));
        assert!(
            elapsed >= Duration::from_secs(5),
            "两次空推送之间应降频，实际耗时 {elapsed:?}"
        );
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.ends_with(" IDLE"))
                .count(),
            2
        );
        assert!(!rx
            .try_iter()
            .any(|event| matches!(event, Event::Mail { .. })));
    }

    #[test]
    fn new_mail_arriving_during_cooldown_is_read_before_idling_again() {
        let (mut session, stop, server) = inbox(Scenario::CooldownMail);
        let (ev, rx) = channel();
        let mut last = Some(40);
        let result = monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(120),
            &ev,
        );
        drop(session);
        let commands = server.join().unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(last, Some(41));
        assert!(rx
            .try_iter()
            .any(|event| matches!(event,Event::Mail{item,new:true} if item.uid==41)));
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.ends_with(" IDLE"))
                .count(),
            1,
            "冷却结束后应先检查期间到达的新邮件"
        );
    }

    #[test]
    fn supported_idle_still_delivers_mail_without_polling() {
        let (mut session, stop, server) = inbox(Scenario::SupportedIdle);
        let (ev, rx) = channel();
        let mut last = Some(40);
        let result = monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(0),
            &ev,
        );
        drop(session);
        let commands = server.join().unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(last, Some(41));
        assert!(rx
            .try_iter()
            .any(|event| matches!(event,Event::Mail{item,new:true} if item.uid==41)));
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.as_str() == "DONE")
                .count(),
            1
        );
        assert!(!commands.iter().any(|command| command.ends_with(" NOOP")));
    }

    #[test]
    fn initial_mail_is_silent_and_ready_follows_successful_reading() {
        for provider in Provider::ALL {
            let (mut session, stop, server) = inbox(Scenario::InitialMailbox);
            let (ev, rx) = channel();
            let mut last = None;
            let account = Account {
                provider,
                ..account()
            };
            let result = monitor(
                &mut session,
                &account,
                &mut last,
                &stop,
                &AtomicU64::new(0),
                &ev,
            );
            drop(session);
            server.join().unwrap();
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(last, Some(42));
            let events: Vec<_> = rx.try_iter().collect();
            let mail = events
                .iter()
                .position(|event| matches!(event,Event::Mail{item,new:false} if item.uid==42))
                .unwrap();
            let ready = events
                .iter()
                .position(|event| {
                    matches!(
                        event,
                        Event::Status {
                            status: Status::Ready,
                            ..
                        }
                    )
                })
                .unwrap();
            assert!(mail < ready, "成功读取后再显示已连接");
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, Event::Mail { new: true, .. })),
                "首次加载应保持静默"
            );
        }
    }

    #[test]
    fn rejected_idle_still_receives_new_163_mail() {
        let (mut session, stop, server) = inbox(Scenario::RejectedIdle);
        let (ev, rx) = channel();
        let mut last = Some(40);
        let result = monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(0),
            &ev,
        );
        drop(session);
        let commands = server.join().unwrap();
        assert!(
            result.is_ok(),
            "推送被拒绝后应继续轮询收信：{result:?} commands={commands:?}"
        );
        assert_eq!(last, Some(41));
        assert!(rx
            .try_iter()
            .any(|event| matches!(event,Event::Mail{item,new:true} if item.uid==41)));
        assert!(
            !commands.iter().any(|command| command == "DONE"),
            "尚未进入推送状态时不能发送 DONE"
        );
        assert!(commands.iter().any(|command| command.ends_with(" NOOP")));
    }

    #[test]
    fn reconnect_checks_new_mail_before_waiting_for_push() {
        let (mut session, stop, server) = inbox(Scenario::DisconnectedIdle);
        let (ev, rx) = channel();
        let mut last = Some(40);
        assert!(monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(0),
            &ev
        )
        .is_err());
        drop(session);
        server.join().unwrap();
        assert_eq!(last, Some(41), "重连后应先补读断线期间到达的邮件");
        assert!(rx
            .try_iter()
            .any(|event| matches!(event,Event::Mail{item,new:true} if item.uid==41)));
    }

    #[test]
    fn interrupted_initial_fetch_keeps_history_retryable() {
        let (mut session, stop, server) = inbox(Scenario::BrokenHistory);
        let (ev, rx) = channel();
        let mut last = None;
        assert!(monitor(
            &mut session,
            &account(),
            &mut last,
            &stop,
            &AtomicU64::new(0),
            &ev
        )
        .is_err());
        drop(session);
        server.join().unwrap();
        assert_eq!(last, None, "最近邮件读取失败后不能提交最大 UID");
        assert!(!rx.try_iter().any(|event| matches!(
            event,
            Event::Status {
                status: Status::Ready,
                ..
            }
        )));
    }

    #[test]
    fn bursts_do_not_skip_messages_between_batches() {
        let (mut session, _, server) = inbox(Scenario::Burst);
        let (ev, rx) = channel();
        let mut last = 0;
        fetch_new(&mut session, &account(), &mut last, &ev).unwrap();
        fetch_new(&mut session, &account(), &mut last, &ev).unwrap();
        drop(session);
        server.join().unwrap();
        let uids: Vec<_> = rx
            .try_iter()
            .filter_map(|event| match event {
                Event::Mail { item, new: true } => Some(item.uid),
                _ => None,
            })
            .collect();
        assert_eq!(
            uids,
            vec![1, 2, 3, 4, 5, 6, 7],
            "批量读取不能跳过前面的新邮件"
        );
        assert_eq!(last, 7);
    }
}

/// 首次连接：把最近 20 封读进面板，但不当作新邮件提示。
fn recent<S: std::io::Read + std::io::Write>(
    session: &mut imap::Session<S>,
    account: &Account,
    ev: &Sender<Event>,
) -> Result<u32, ()> {
    let all = session.uid_search("ALL").map_err(|_| ())?;
    let mut uids: Vec<u32> = all.into_iter().collect();
    uids.sort_unstable();
    let max = uids.last().copied().unwrap_or(0);
    let tail: Vec<u32> = uids.iter().rev().take(20).rev().copied().collect();
    for uid in tail {
        match super::fetch::item(session, uid, account) {
            Ok(Some(item)) => {
                let _ = ev.send(Event::Mail { item, new: false });
            }
            Ok(None) => {}
            Err(()) => return Err(()),
        }
    }
    Ok(max)
}

#[test]
fn exmail_capability_trailing_spaces_preserve_following_response() {
    let response=b"* CAPABILITY IMAP4 IMAP4rev1 XLIST MOVE IDLE XAPPLEPUSHSERVICE NAMESPACE CHILDREN ID UIDPLUS \r\na2 OK capabilities\r\n";
    let (rest, parsed) = imap_proto::parse_response(response).unwrap();
    assert!(
        matches!(parsed,imap_proto::Response::Capabilities(caps) if caps.iter().any(|c|matches!(c,imap_proto::Capability::Atom("IDLE"))))
    );
    assert_eq!(rest, b"a2 OK capabilities\r\n");
    assert!(
        imap_proto::parse_response(b"* CAPABILITY IDLE \r\n").is_err(),
        "仍需校验 IMAP4rev1"
    );
}

fn fetch_new<S: std::io::Read + std::io::Write>(
    session: &mut imap::Session<S>,
    account: &Account,
    last: &mut u32,
    ev: &Sender<Event>,
) -> Result<(), ()> {
    let set = session
        .uid_search(format!("UID {}:*", last.saturating_add(1)))
        .map_err(|_| ())?;
    let mut uids: Vec<u32> = set.into_iter().filter(|u| *u > *last).collect();
    uids.sort_unstable();
    uids.truncate(5);
    for uid in uids {
        if let Some(item) = super::fetch::item(session, uid, account)? {
            let _ = ev.send(Event::Mail { item, new: true });
        }
        *last = (*last).max(uid);
    }
    Ok(())
}
