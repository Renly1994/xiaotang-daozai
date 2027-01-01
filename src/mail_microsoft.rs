//! 微软桌面应用登录，浏览器回调仅监听本机临时端口。
use super::{Account, Provider};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
#[path = "mail_graph_http.rs"]
mod http;

const LOGIN_AGAIN: &str = "微软授权已失效，请在邮箱设置中重新授权";
const TOKEN_PATH: &str = "/common/oauth2/v2.0/token";

#[derive(serde::Serialize, serde::Deserialize)]
struct Grant {
    client: String,
    user: String,
    refresh: String,
    write: bool,
}
struct Access {
    token: String,
    expires: Instant,
    write: bool,
}
pub(crate) struct Authorized {
    pub email: String,
    grant: Grant,
    access: Access,
}
static CACHE: LazyLock<Mutex<HashMap<String, Access>>> = LazyLock::new(Default::default);
static REFRESH: Mutex<()> = Mutex::new(());

fn entry(key: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("Daozai.Mail.Microsoft", key).map_err(|_| "无法访问 Windows 凭据管理器".into())
}
fn load(key: &str) -> Result<Grant, String> {
    let bytes = entry(key)?.get_secret().map_err(|_| LOGIN_AGAIN)?;
    serde_json::from_slice(&bytes).map_err(|_| LOGIN_AGAIN.into())
}
fn save(key: &str, grant: &Grant) -> Result<(), String> {
    let bytes = serde_json::to_vec(grant).map_err(|_| "无法保存微软授权")?;
    entry(key)?.set_secret(&bytes).map_err(|_| "无法将微软授权保存到 Windows 凭据管理器".into())
}
pub(crate) fn forget(account: &Account) -> Result<(), String> {
    let key = account.credential_key();
    let mut cache = CACHE.lock().unwrap();
    match entry(&key)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {
            cache.remove(&key);
            Ok(())
        }
        Err(_) => Err("凭据删除失败，请检查 Windows 凭据管理器后重试".into()),
    }
}
pub(crate) fn client_id(account: &Account) -> String {
    load(&account.credential_key()).map(|g| g.client).unwrap_or_default()
}
impl Authorized {
    pub fn bind(self, accounts: &mut Vec<Account>) -> Result<String, String> {
        let account = Account {
            email: self.email.clone(),
            provider: Provider::Microsoft,
            custom: None,
            use_windows_proxy: false,
            enabled: true,
        };
        let key = account.credential_key();
        let existing = accounts.iter().find(|a| a.email.eq_ignore_ascii_case(&self.email));
        if existing.is_some_and(|a| a.provider != Provider::Microsoft) {
            return Err("此地址已绑定其他邮箱服务，请先移除原账号".into());
        }
        let mut cache = CACHE.lock().unwrap();
        if existing.is_some() && load(&key).is_ok_and(|g| g.user != self.grant.user) {
            return Err("登录身份与原账号不一致，请切换账号".into());
        }
        save(&key, &self.grant)?;
        cache.insert(key, self.access);
        if existing.is_none() {
            accounts.push(account);
        }
        Ok(self.email)
    }
}
fn scope(write: bool) -> &'static str {
    if write {
        "offline_access User.Read Mail.ReadWrite"
    } else {
        "offline_access User.Read Mail.Read"
    }
}
fn random() -> Result<String, String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| "无法初始化微软登录")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn exchange(grant: &mut Grant, extra: &[(&str, &str)]) -> Result<Access, String> {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("client_id", &grant.client).append_pair("scope", scope(grant.write));
    if extra.is_empty() {
        form.append_pair("grant_type", "refresh_token").append_pair("refresh_token", &grant.refresh);
    } else {
        form.extend_pairs(extra.iter().copied());
    }
    let (status, data) = http::send("POST", TOKEN_PATH, None, &form.finish())?;
    if status != 200 {
        return Err(match data["error"].as_str() {
            Some("invalid_client" | "unauthorized_client") => {
                "请核对微软应用 ID、桌面应用平台和 http://localhost 回调地址"
            }
            Some("invalid_grant" | "interaction_required" | "consent_required") => LOGIN_AGAIN,
            Some("access_denied") => "未获授权，请确认组织允许此应用访问邮箱",
            _ => "微软授权失败，请检查应用注册、网络和组织访问策略",
        }
        .into());
    }
    if let Some(refresh) = data["refresh_token"].as_str() {
        grant.refresh = refresh.into();
    }
    if grant.refresh.is_empty() {
        return Err("微软未授予离线访问权限，请重新授权".into());
    }
    let secs = data["expires_in"].as_u64().unwrap_or(3600).clamp(61, 86400) - 60;
    Ok(Access {
        token: data["access_token"].as_str().ok_or(LOGIN_AGAIN)?.into(),
        expires: Instant::now() + Duration::from_secs(secs),
        write: grant.write,
    })
}

fn access(key: &str, write: bool) -> Result<String, String> {
    let cached = || {
        CACHE
            .lock()
            .unwrap()
            .get(key)
            .filter(|a| a.expires > Instant::now() && (!write || a.write))
            .map(|a| a.token.clone())
    };
    if let Some(token) = cached() {
        return Ok(token);
    }
    let _guard = REFRESH.lock().unwrap();
    if let Some(token) = cached() {
        return Ok(token);
    }
    let mut grant = load(key)?;
    if write && !grant.write {
        return Err("当前为只读授权，请在邮箱设置中重新授权微软邮箱以同步整理".into());
    }
    let original = grant.refresh.clone();
    let access = exchange(&mut grant, &[])?;
    let mut cache = CACHE.lock().unwrap();
    // 刷新期间可能已解绑或重新授权，不得写回旧凭据。
    if load(key)?.refresh != original {
        return Err(LOGIN_AGAIN.into());
    }
    if grant.refresh != original {
        save(key, &grant)?;
    }
    let token = access.token.clone();
    cache.insert(key.into(), access);
    Ok(token)
}
fn response(status: u32, data: Value) -> Result<Value, String> {
    match status {
        200..=299 => Ok(data),
        401 => Err(LOGIN_AGAIN.into()),
        403 => Err("微软拒绝访问，请检查邮箱权限或组织策略".into()),
        404 => Err("未找到邮箱或邮件，请确认账号有云邮箱并刷新列表".into()),
        407 => Err("系统代理需要认证，请联系网络管理员".into()),
        429 => Err("微软服务暂时限流，请稍后重试".into()),
        _ => Err(format!("微软邮箱请求失败（HTTP {status}）")),
    }
}
pub(super) fn request(account: &Account, method: &str, path: &str, body: &str) -> Result<Value, String> {
    let key = account.credential_key();
    for attempt in 0..2 {
        let token = access(&key, method != "GET")?;
        let (status, data) = http::send(method, path, Some(&token), body)?;
        if status == 404 && method == "GET" && path.contains("/messages/") {
            return Ok(Value::Null);
        }
        if status != 401 {
            return response(status, data);
        }
        let mut cache = CACHE.lock().unwrap();
        if cache.get(&key).is_some_and(|a| a.token == token) {
            cache.remove(&key);
        }
        if attempt == 1 {
            break;
        }
    }
    Err(LOGIN_AGAIN.into())
}
fn callback(line: &str, state: &str) -> Option<Result<String, String>> {
    let target = line.strip_prefix("GET /?")?.split_once(' ')?.0;
    let query: HashMap<_, _> = url::form_urlencoded::parse(target.as_bytes()).collect();
    if query.get("state")? != state {
        return None;
    }
    Some(
        query
            .get("code")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| "授权未完成，请检查应用注册或组织权限后重试".into()),
    )
}
fn wait(listener: TcpListener, state: &str, stop: &AtomicBool) -> Result<String, String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(300) && !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new((&stream).take(16384)).read_line(&mut line).is_err() {
                    continue;
                }
                if let Some(result) = callback(&line, state) {
                    let _=stream.write_all("HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n请返回岛仔查看微软邮箱授权结果。可以关闭此页面。".as_bytes());
                    return result;
                }
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => return Err("无法接收微软登录回调".into()),
        }
    }
    Err("微软登录已取消或超时".into())
}
pub(crate) struct Login {
    pub rx: mpsc::Receiver<Result<Authorized, String>>,
    stop: Arc<AtomicBool>,
}
impl Drop for Login {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
impl Login {
    pub fn start(client: &str, write: bool, expected: Option<String>) -> Result<(Self, String), String> {
        let client = client.trim().to_owned();
        if ![8, 4, 4, 4, 12].into_iter().eq(client.split('-').map(str::len))
            || !client.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
        {
            return Err("请输入 Entra 应用的客户端 ID（GUID），请勿填写密钥".into());
        }
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|_| "无法启动本机登录回调")?;
        listener.set_nonblocking(true).map_err(|_| "无法设置本机登录回调")?;
        let redirect = format!("http://localhost:{}", listener.local_addr().map_err(|_| "无法读取回调地址")?.port());
        let state = random()?;
        let verifier = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        let mut url = url::Url::parse("https://login.microsoftonline.com/common/oauth2/v2.0/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", &client)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", scope(write))
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge)
            .append_pair("prompt", "select_account");
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        std::thread::Builder::new()
            .name("daozai-ms-login".into())
            .spawn(move || {
                let result = (|| {
                    let code = wait(listener, &state, &cancel)?;
                    let mut grant = Grant { client, user: String::new(), refresh: String::new(), write };
                    let access = exchange(
                        &mut grant,
                        &[
                            ("grant_type", "authorization_code"),
                            ("code", &code),
                            ("redirect_uri", &redirect),
                            ("code_verifier", &verifier),
                        ],
                    )?;
                    let (status, data) =
                        http::send("GET", "/v1.0/me?$select=id,mail,userPrincipalName", Some(&access.token), "")?;
                    let data = response(status, data)?;
                    grant.user = data["id"].as_str().ok_or("无法确认微软账号身份")?.into();
                    let email = ["mail", "userPrincipalName"]
                        .iter()
                        .find_map(|k| data[*k].as_str().filter(|s| s.contains('@')))
                        .ok_or("未找到微软邮箱地址")?
                        .to_ascii_lowercase();
                    if expected.is_some_and(|e| !email.eq_ignore_ascii_case(&e)) {
                        return Err("登录的微软账号与原邮箱不同，请切换账号".into());
                    }
                    let (status, data) = http::send("GET", super::graph::PROBE, Some(&access.token), "")?;
                    response(status, data)?;
                    Ok(Authorized { email, access, grant })
                })();
                let _ = tx.send(result);
            })
            .map_err(|_| "无法启动微软登录")?;
        Ok((Self { rx, stop }, url.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn microsoft_credentials_are_isolated_and_revoked_locally() {
        let email = format!("synthetic-{}-{}@example.invalid", std::process::id(), random().unwrap());
        let mut accounts = vec![];
        let grant = Grant {
            client: "client-id".into(),
            user: "test".into(),
            refresh: "synthetic-refresh".into(),
            write: false,
        };
        let access = Access {
            token: "synthetic-access".into(),
            expires: Instant::now() + Duration::from_secs(60),
            write: false,
        };
        Authorized { email, grant, access }.bind(&mut accounts).unwrap();
        let account = &accounts[0];
        let key = account.credential_key();
        let config = String::from_utf8(super::super::encode_accounts(&accounts)).unwrap();
        assert!(!config.contains("synthetic-refresh") && !config.contains("synthetic-access"));
        assert_eq!(client_id(account), "client-id");
        assert_eq!(self::access(&key, false).unwrap(), "synthetic-access");
        assert!(self::access(&key, true).unwrap_err().contains("只读"));
        forget(account).unwrap();
        assert!(load(&key).is_err() && !CACHE.lock().unwrap().contains_key(&key));
    }
    #[test]
    fn wrong_state_does_not_end_the_loopback_login() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || wait(listener, "expected", &AtomicBool::new(false)));
        for (state, status) in [("wrong", "400"), ("expected", "200")] {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(s, "GET /?code=mock&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            assert!(line.starts_with(&format!("HTTP/1.1 {status}")));
        }
        assert_eq!(handle.join().unwrap().unwrap(), "mock");
    }
    #[test]
    fn callback_requires_matching_state_and_pkce() {
        assert!(callback("GET /?state=fake&code=bad HTTP/1.1", "abc").is_none());
        assert!(callback("GET /?state=abc&error=denied HTTP/1.1", "abc").unwrap().is_err());
        assert_eq!(callback("GET /?state=abc&code=a%2Bb HTTP/1.1", "abc").unwrap().unwrap(), "a+b");
        assert!(Login::start("secret", false, None).is_err());
        let (_login, url) = Login::start("00000000-0000-0000-0000-000000000001", false, None).unwrap();
        assert!(
            url.contains("code_challenge_method=S256")
                && url.contains("Mail.Read")
                && !url.contains("Write")
                && !url.contains("code_verifier")
        );
        assert!(scope(true).contains("Mail.ReadWrite"));
    }
}
