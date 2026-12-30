//! Trae CN 桌面客户端的积分额度：可以由「登录并连接」打开客户端等登录完成，
//! 也可以直接读取本机登录；本机登录只读解密，手工粘贴的凭据用 Windows 加密保存。
use super::{Account, Amount, Config, Provider, Snapshot, Window};
use base64::Engine;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use serde_json::Value;
use std::{fs, io::Read, path::{Path, PathBuf}, sync::{mpsc, atomic::{AtomicBool, Ordering}, Arc}, time::{Duration, Instant}};

const ENDPOINT: &str = "https://api.trae.cn/trae/api/v2/pay/ide_user_ent_usage";
/// 客户端登录信息保存在 globalStorage 的这个键下，值是下面信封的 base64。
const STORAGE_KEY: &str = "iCubeAuthInfo://icube.cloudide";
pub(crate) const LOGIN_ERROR: &str = "Trae CN 登录已失效，请重新登录 Trae CN 客户端";
const EXPIRED_ERROR: &str = "本机 Trae CN 登录已过期，请重新登录客户端后再试";
const SWITCHED_ERROR: &str = "Trae CN 客户端已切换到其他账号，请重新连接";
const NO_ROOT_ERROR: &str = "未找到本机 Trae CN 数据目录";
const NO_LOGIN_ERROR: &str = "未找到本机 Trae CN 登录，请先登录客户端";
const UNREADABLE_ERROR: &str = "无法读取本机 Trae CN 登录";
const SIGNED_OUT_ERROR: &str = "本机 Trae CN 客户端尚未登录";
const FORMAT_ERROR: &str = "Trae CN 登录格式已变化，暂不支持读取";
const PARSE_ERROR: &str = "Trae CN 额度接口已变化，暂时无法读取";
const DOLLAR_ERROR: &str = "此 Trae CN 账号按金额计费，暂不支持读取额度";
const MAX_BODY: u64 = 1024 * 1024;

/// 客户端登录信封的密钥混淆表，取自 Trae 自带的 byteCrypto 实现。
const SCRAMBLE: [u8; 64] = [82,9,106,213,48,54,165,56,191,64,163,158,129,243,215,251,124,227,57,130,155,47,255,135,52,142,67,68,196,222,233,203,84,123,148,50,166,194,35,61,238,76,149,11,66,250,195,78,8,46,161,102,40,217,36,178,118,91,162,73,109,139,209,37];
const MASK: [u8; 64] = [31,221,168,51,136,7,199,49,177,18,16,89,39,128,236,95,96,81,127,169,25,181,74,13,45,229,122,159,147,201,156,239,160,224,59,77,174,42,245,176,200,235,187,60,131,83,153,97,23,43,4,126,186,119,214,38,225,105,20,99,85,33,12,125];

fn digest(bytes: &[u8]) -> [u8; 64] {
    let mut tag = [0u8; 64];
    tag.copy_from_slice(ring::digest::digest(&ring::digest::SHA512, bytes).as_ref());
    tag
}

/// 信封格式：base64(header[6] + key[32] + AES-128-CBC-PKCS7(SHA512(正文) ‖ 正文))。
/// 密钥由 SHA512(key) 与固定表的异或结果再散列得出，并校验正文摘要，格式变化时不会解出错数据。
fn envelope(raw: &str) -> Result<Vec<u8>, String> {
    let blob = base64::engine::general_purpose::STANDARD.decode(raw.trim()).map_err(|_| FORMAT_ERROR.to_owned())?;
    if blob.len() < 38 + 16 || (blob.len() - 38) % 16 != 0 {
        return Err(FORMAT_ERROR.into());
    }
    let mut seed = [0u8; 128];
    seed[..64].copy_from_slice(&digest(&blob[6..38]));
    for (index, byte) in SCRAMBLE.iter().enumerate() {
        seed[64 + index] = byte ^ MASK[index];
    }
    let material = digest(&seed);
    let mut buffer = blob[38..].to_vec();
    let decrypted = cbc::Decryptor::<aes::Aes128>::new_from_slices(&material[..16], &material[16..32])
        .map_err(|_| FORMAT_ERROR.to_owned())?
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .map_err(|_| FORMAT_ERROR.to_owned())?;
    if decrypted.len() <= 64 {
        return Err(FORMAT_ERROR.into());
    }
    let (tag, payload) = decrypted.split_at(64);
    if tag != digest(payload).as_slice() {
        return Err(FORMAT_ERROR.into());
    }
    Ok(payload.to_vec())
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|number| number.is_finite())
}

fn slot(user: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, user.as_bytes()).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Login {
    token: String,
    /// 本机登录带用户标识；直接粘贴的令牌要等接口返回后再确认。
    user: Option<String>,
    name: Option<String>,
}

fn login(value: &Value) -> Result<Login, String> {
    let token = value["token"].as_str().map(str::trim).filter(|token| !token.is_empty()).ok_or(LOGIN_ERROR)?;
    if token.len() > 8192 || !token.is_ascii() || token.bytes().any(|byte| byte < 32 || byte == 127) {
        return Err(FORMAT_ERROR.into());
    }
    let expires = value["expiredAt"].as_i64().filter(|at| *at > 0);
    if expires.is_some_and(|at| at <= chrono::Utc::now().timestamp()) {
        return Err(EXPIRED_ERROR.into());
    }
    let user = text(&value["uidFusionInfo"]["newUid"]).or_else(|| text(&value["uidFusionInfo"]["businessUid"]))
        .or_else(|| text(&value["userId"]));
    let name = text(&value["account"]["username"]);
    Ok(Login { token: token.to_owned(), user, name })
}

/// 直接粘贴的登录令牌：只校验结构和有效期，账号身份由接口返回的用户标识确认。
fn jwt(raw: &str) -> Result<Login, String> {
    let mut parts = raw.split('.');
    let (Some(header), Some(claims), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("请粘贴 Trae CN 登录令牌，或 storage.json 中的加密登录值".into());
    };
    if header.is_empty() || signature.is_empty() || header.len() + signature.len() > 8192 {
        return Err("请粘贴 Trae CN 登录令牌，或 storage.json 中的加密登录值".into());
    }
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims).map_err(|_| "粘贴的内容不是有效的 Trae CN 登录令牌")?;
    let value: Value = serde_json::from_slice(&payload).map_err(|_| "粘贴的内容不是有效的 Trae CN 登录令牌")?;
    if let Some(expire) = value["exp"].as_i64() {
        if expire <= chrono::Utc::now().timestamp() {
            return Err(EXPIRED_ERROR.into());
        }
    }
    Ok(Login { token: raw.to_owned(), user: None, name: None })
}

fn pasted(raw: &str) -> Result<Login, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 65536 || !raw.is_ascii() || raw.bytes().any(|byte| byte < 32 || byte == 127) {
        return Err("请粘贴 Trae CN 登录令牌，或 storage.json 中的加密登录值".into());
    }
    if raw.starts_with('{') {
        let value: Value = serde_json::from_str(raw).map_err(|_| "粘贴的 JSON 不是 Trae CN 登录信息")?;
        return login(&value);
    }
    // 客户端保存的是加密信封，粘贴后按同样方式解密；普通令牌按 JWT 处理。
    if let Ok(body) = envelope(raw) {
        if let Ok(value) = serde_json::from_slice::<Value>(&body) {
            if value.get("token").is_some() {
                return login(&value);
            }
        }
    }
    jwt(raw)
}

pub(crate) fn storage_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("Trae CN").join("User").join("globalStorage").join("storage.json"))
}

/// 只读本机客户端登录，不改写客户端文件。
fn local() -> Result<(PathBuf, Login), String> {
    let path = storage_path().ok_or(NO_ROOT_ERROR)?;
    let raw = fs::read(&path).map_err(|_| NO_LOGIN_ERROR)?;
    let root: Value = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)).map_err(|_| UNREADABLE_ERROR)?;
    let sealed = root.get(STORAGE_KEY).and_then(Value::as_str).ok_or(SIGNED_OUT_ERROR)?;
    let value: Value = serde_json::from_slice(&envelope(sealed)?).map_err(|_| FORMAT_ERROR)?;
    Ok((path, login(&value)?))
}

fn credential_path(reference: &str) -> Result<PathBuf, String> {
    if reference.len() != 64 || !reference.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LOGIN_ERROR.into());
    }
    Ok(crate::model::config_dir().join("credentials").join(format!("trae-{reference}.bin")))
}

fn save_token(reference: &str, token: &str) -> Result<(), String> {
    let path = credential_path(reference)?;
    let raw = serde_json::json!({"slot": reference, "token": token}).to_string();
    let sealed = super::gemini::protect(raw.as_bytes(), true)?;
    fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(|_| "无法保存 Trae CN 登录")?;
    crate::model::atomic_write(&path, &sealed).map_err(|_| "无法保存 Trae CN 登录".into())
}

fn load_token(reference: &str) -> Result<String, String> {
    let sealed = fs::read(credential_path(reference)?).map_err(|_| LOGIN_ERROR)?;
    let raw = super::gemini::protect(&sealed, false)?;
    let value: Value = serde_json::from_slice(&raw).map_err(|_| LOGIN_ERROR)?;
    if value["slot"].as_str() != Some(reference) {
        return Err("Trae CN 账号不一致，请重新连接".into());
    }
    value["token"].as_str().filter(|token| !token.is_empty()).map(str::to_owned).ok_or_else(|| LOGIN_ERROR.to_owned())
}

fn delete_token(reference: &str) -> Result<(), String> {
    match fs::remove_file(credential_path(reference)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Trae CN 加密登录清理未完成，请检查数据目录权限".into()),
    }
}

/// 移除账号时清掉手工连接保存的令牌；本机账号不保存任何凭据，无需清理。
pub fn forget(account: &Account) {
    if account.source.as_os_str().is_empty() {
        if let Some(reference) = account.slot.as_deref() {
            let _ = delete_token(reference);
        }
    }
}

fn request(agent: &ureq::Agent, token: &str) -> Result<Value, (String, u64)> {
    let response = agent.post(ENDPOINT)
        .set("Authorization", &format!("Cloud-IDE-JWT {token}"))
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .set("User-Agent", concat!("Daozai/", env!("CARGO_PKG_VERSION")))
        .send_string(r#"{"require_usage":true,"req_source":1}"#)
        .map_err(|error| match error {
            ureq::Error::Status(401 | 403, _) => (LOGIN_ERROR.to_owned(), 0),
            ureq::Error::Status(429, response) => ("Trae CN 请求过于频繁，稍后自动重试".to_owned(),
                response.header("Retry-After").and_then(|value| value.parse().ok()).unwrap_or(180).clamp(30, 3600)),
            ureq::Error::Status(code, _) => (format!("Trae CN 额度服务暂不可用（{code}）"), 60),
            _ => ("无法连接 Trae CN 额度服务，请检查网络或代理".to_owned(), 30),
        })?;
    let mut body = Vec::new();
    response.into_reader().take(MAX_BODY + 1).read_to_end(&mut body).map_err(|_| ("读取 Trae CN 额度失败".to_owned(), 30))?;
    if body.len() as u64 > MAX_BODY {
        return Err((PARSE_ERROR.to_owned(), 60));
    }
    serde_json::from_slice(&body).map_err(|_| (PARSE_ERROR.to_owned(), 60))
}

fn user_id(value: &Value) -> Option<String> {
    value["user_entitlement_pack_list"].as_array()?.iter()
        .find_map(|pack| text(&pack["entitlement_base_info"]["user_id"]))
}

pub fn parse(value: &Value) -> Result<Snapshot, String> {
    if value["is_dollar_usage_billing"].as_bool() == Some(true) {
        return Err(DOLLAR_ERROR.into());
    }
    let balance = number(&value["total_balance"]).filter(|amount| *amount >= 0.0).ok_or(PARSE_ERROR)?;
    let quota = number(&value["total_quota"]).or_else(|| number(&value["usage_summary"]["total_amount"]))
        .filter(|amount| *amount > 0.0).ok_or(PARSE_ERROR)?;
    // 积分按批次到期，取最早到期的批次作为重置时间。
    let reset = value["credit_category_summaries"].as_array().into_iter().flatten()
        .filter_map(|row| row["earliest_expire_time_ms"].as_i64())
        .filter(|at| *at > 0).map(|at| at / 1000).min();
    let limit = quota.max(balance);
    let remaining = (balance / limit * 100.0).clamp(0.0, 100.0) as f32;
    Ok(Snapshot {
        plan: String::new(),
        windows: vec![Window { label: "积分".into(), seconds: None, remaining, reset, amount: Some(Amount::new(balance, limit)) }],
        extra: Vec::new(),
        at: chrono::Utc::now().timestamp(),
        ..Default::default()
    })
}

/// 本机登录已经不可用：客户端里退出登录、换了账号、登录过期，或者登录文件读不出来。
/// 这几种情况下卡片上的旧读数不再属于当前登录，必须换成提示，不能继续当本次读数展示。
pub(crate) fn logged_out(error: &str) -> bool {
    [LOGIN_ERROR, EXPIRED_ERROR, SWITCHED_ERROR, NO_ROOT_ERROR, NO_LOGIN_ERROR, UNREADABLE_ERROR, SIGNED_OUT_ERROR].contains(&error)
}

pub fn fetch(agent: &ureq::Agent, account: &Account) -> Result<Snapshot, (String, u64)> {
    let expected = account.slot.as_deref().ok_or((LOGIN_ERROR.to_owned(), 0))?;
    let (token, manual) = if account.source.as_os_str().is_empty() {
        (load_token(expected).map_err(|error| (error, 0))?, true)
    } else {
        let (_, login) = local().map_err(|error| (error, 0))?;
        let user = login.user.ok_or((FORMAT_ERROR.to_owned(), 0))?;
        if slot(&user) != expected {
            return Err((crate::tr!(SWITCHED_ERROR, "Trae CN is signed in with another account. Reconnect this one.").to_owned(), 0));
        }
        (login.token, false)
    };
    let value = request(agent, &token)?;
    let snapshot = parse(&value).map_err(|error| (error, 60))?;
    // 手工连接的令牌换号后不能读到别人的额度；本机登录已由客户端文件确认身份。
    if manual && user_id(&value).map(|user| slot(&user)).as_deref() != Some(expected) {
        return Err((crate::tr!("Trae CN 授权账号已变化，请重新连接", "This Trae CN sign-in now belongs to another account. Reconnect it.").to_owned(), 0));
    }
    Ok(snapshot)
}

/// 识别本机已登录的 Trae CN 账号；已存在时保持原有备注和偏好。
pub(crate) fn import_local(config: &mut Config, alias: &str) -> Result<bool, String> {
    let (path, login) = local()?;
    let user = login.user.ok_or(FORMAT_ERROR)?;
    let reference = slot(&user);
    if config.accounts.iter().any(|account| account.provider == Provider::TraeCn && account.slot.as_deref() == Some(reference.as_str())) {
        return Ok(false);
    }
    let label = if alias.trim().is_empty() {
        match login.name {
            Some(name) => crate::tr!("Trae CN · {}", "Trae CN · {}"; name),
            None => "Trae CN".to_owned(),
        }
    } else {
        alias.trim().to_owned()
    };
    let id = format!("TraeCn-{reference}");
    if config.accounts.iter().all(|account| !account.enabled) {
        config.selected = id.clone();
    }
    config.accounts.push(Account {
        id, provider: Provider::TraeCn, alias: label, source: path, slot: Some(reference), enabled: true, pinned: false,
    });
    Ok(true)
}

pub enum LoginSource {
    /// 本机已登录就直接用现成的登录态，不拉起客户端；没登录才打开客户端等用户在里面登录。
    /// 带上用户指定的客户端路径。
    Client(Option<String>),
    /// 粘贴 storage.json 的加密登录值、登录信息 JSON 或登录令牌。
    Pasted(String),
}

/// 验证结果不立即落盘；只有仍打开的连接窗口才提交保存。
pub struct Validated {
    alias: String,
    token: String,
    slot: String,
    source: PathBuf,
    snapshot: Snapshot,
    expected: Option<String>,
}

pub struct Connected {
    pub id: String,
    pub snapshot: Snapshot,
}

impl Validated {
    pub fn finish(self, config: &mut Config, target: Option<&str>) -> Result<Connected, String> {
        let existing = if let Some(id) = target {
            Some(config.accounts.iter().find(|account| account.id == id && account.provider == Provider::TraeCn
                && account.slot == self.expected).cloned().ok_or("原账号已变化，请重新连接")?)
        } else {
            if self.expected.is_some() {
                return Err("原连接窗口已变化，请重新连接".into());
            }
            config.accounts.iter().find(|account| account.provider == Provider::TraeCn
                && account.slot.as_deref() == Some(self.slot.as_str())).cloned()
        };
        let manual = self.source.as_os_str().is_empty();
        if manual {
            save_token(&self.slot, &self.token)?;
        }
        let mut candidate = config.clone();
        let label = if self.alias.trim().is_empty() {
            existing.as_ref().map(|account| account.alias.clone()).unwrap_or_else(|| "Trae CN".into())
        } else {
            self.alias.trim().to_owned()
        };
        let id = if let Some(existing) = &existing {
            let account = candidate.accounts.iter_mut().find(|account| account.id == existing.id).unwrap();
            account.slot = Some(self.slot.clone());
            account.source = self.source.clone();
            account.alias = label;
            account.enabled = true;
            existing.id.clone()
        } else {
            let id = format!("TraeCn-{}", self.slot);
            let pinned = candidate.pinned_indices().len() < 3;
            candidate.accounts.push(Account {
                id: id.clone(), provider: Provider::TraeCn, alias: label, source: self.source.clone(),
                slot: Some(self.slot.clone()), enabled: true, pinned,
            });
            id
        };
        candidate.selected = id.clone();
        if let Err(error) = candidate.save_checked() {
            if manual {
                let _ = delete_token(&self.slot);
            }
            return Err(error);
        }
        *config = candidate;
        if let Some(previous) = existing.as_ref().and_then(|account| account.slot.as_deref()) {
            if previous != self.slot {
                let _ = delete_token(previous);
            }
        }
        Ok(Connected { id, snapshot: self.snapshot })
    }
}

/// 协议处理器的命令形如 `"D:\Program Files\Trae CN\Trae CN.exe" "--open-url" "--" "%1"`，取出其中的主程序。
fn protocol_exe(command: &str) -> &str {
    let command = command.trim();
    command.strip_prefix('"').and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| command.split_whitespace().next().unwrap_or("")).trim()
}

/// 卸载表的 DisplayIcon 就是程序路径，可能带引号，也可能带图标序号 `,0`。
fn icon_exe(icon: &str) -> &str {
    let icon = icon.trim();
    let path = icon.rsplit_once(',').filter(|(_, index)| index.trim().parse::<i32>().is_ok()).map_or(icon, |(path, _)| path);
    path.trim().trim_matches('"').trim()
}

const CLIENT_EXE: &str = "Trae CN.exe";

fn is_client_exe(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(CLIENT_EXE)) && path.is_file()
}

/// 客户端可能的位置：手动指定、正在运行的进程、安装程序留在注册表里的记录、开始菜单快捷方式和常见目录。
#[cfg(windows)]
fn client_candidates(configured: Option<&str>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = configured.map(PathBuf::from).into_iter().collect();
    candidates.extend(crate::smtc::player_process::pids_named(CLIENT_EXE).into_iter()
        .filter_map(crate::smtc::player_process::image_path).map(PathBuf::from));
    candidates.extend(registry_candidates());
    candidates.extend(shortcut_candidates());
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(base).join("Programs").join("Trae CN").join(CLIENT_EXE));
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(key) {
            candidates.push(PathBuf::from(base).join("Trae CN").join(CLIENT_EXE));
        }
    }
    candidates
}

/// 安装程序留下的注册表记录：trae-cn 协议处理器直接指向主程序，卸载表的 DisplayIcon 和
/// InstallLocation 记着安装目录。装在系统盘之外时，这两处是唯一不靠猜的来源。
#[cfg(windows)]
fn registry_candidates() -> Vec<PathBuf> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let mut candidates = Vec::new();
    if let Some(command) = crate::messenger::windows::registry_string(HKEY_CLASSES_ROOT, w!("trae-cn\\shell\\open\\command"), PCWSTR::null()) {
        candidates.push(PathBuf::from(protocol_exe(&command)));
    }
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for key in uninstall_keys(root) {
            let path = wide(&key);
            if !crate::messenger::windows::registry_string(root, PCWSTR(path.as_ptr()), w!("DisplayName")).is_some_and(|name| name.to_ascii_uppercase().contains("TRAE")) {
                continue;
            }
            if let Some(icon) = crate::messenger::windows::registry_string(root, PCWSTR(path.as_ptr()), w!("DisplayIcon")) {
                candidates.push(PathBuf::from(icon_exe(&icon)));
            }
            if let Some(location) = crate::messenger::windows::registry_string(root, PCWSTR(path.as_ptr()), w!("InstallLocation")) {
                candidates.push(PathBuf::from(location.trim().trim_matches('"')).join(CLIENT_EXE));
            }
        }
    }
    candidates
}

/// 卸载表下的子键全路径（含 32 位视图），只列出名字，DisplayName 由调用方逐个读。
#[cfg(windows)]
fn uninstall_keys(root: windows::Win32::System::Registry::HKEY) -> Vec<String> {
    const BASES: [&str; 2] = [
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    ];
    BASES.iter().flat_map(|base| subkeys(root, base).into_iter().map(move |name| format!("{base}\\{name}"))).collect()
}

/// 枚举注册表子键名；打不开或读不下去就返回已经读到的部分。
#[cfg(windows)]
fn subkeys(root: windows::Win32::System::Registry::HKEY, base: &str) -> Vec<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
    use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, KEY_ENUMERATE_SUB_KEYS};
    let mut names = Vec::new();
    let base = wide(base);
    let mut key = HKEY(std::ptr::null_mut());
    if unsafe { RegOpenKeyExW(root, PCWSTR(base.as_ptr()), 0, KEY_ENUMERATE_SUB_KEYS, &mut key) }.ok().is_err() {
        return names;
    }
    for index in 0..4096 {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        let status = unsafe { RegEnumKeyExW(key, index, PWSTR(name.as_mut_ptr()), &mut length, None, PWSTR::null(), None, None) };
        if status.0 == ERROR_NO_MORE_ITEMS.0 || status.ok().is_err() {
            break;
        }
        names.push(String::from_utf16_lossy(&name[..length as usize]));
    }
    unsafe { let _ = RegCloseKey(key); }
    names
}

/// 开始菜单里的 Trae CN 快捷方式：绿色版或手工建的入口只有这里能查到，解析出目标程序再用。
#[cfg(windows)]
fn shortcut_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["ProgramData", "APPDATA"] {
        if let Some(base) = std::env::var_os(key) {
            roots.push(PathBuf::from(base).join("Microsoft").join("Windows").join("Start Menu").join("Programs"));
        }
    }
    let mut candidates = Vec::new();
    let initialized = unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
    };
    for root in roots {
        shortcuts_named_trae(&root, 3, &mut candidates);
    }
    if initialized {
        unsafe { windows::Win32::System::Com::CoUninitialize(); }
    }
    candidates
}

/// 目录不深，最多三层；只解析名字里带 TRAE 的快捷方式，避免碰其他应用的入口。
#[cfg(windows)]
fn shortcuts_named_trae(dir: &Path, depth: u8, found: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return; };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lnk")) {
            let name = path.file_stem().map(|name| name.to_string_lossy().to_ascii_uppercase()).unwrap_or_default();
            if name.contains("TRAE") {
                if let Ok(target) = crate::system::shortcut_target(&path) {
                    found.push(target);
                }
            }
        } else if path.is_dir() {
            shortcuts_named_trae(&path, depth - 1, found);
        }
    }
}

/// 注册表函数要的宽字符串，调用期间必须保活。
#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 打开 Trae CN 客户端，让用户在里面完成登录。
#[cfg(windows)]
fn open_client(configured: Option<&str>) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let path = client_candidates(configured).into_iter().find(|path| is_client_exe(path))
        .ok_or("未找到 Trae CN 客户端，请选择 Trae CN 程序或手动打开客户端登录")?;
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let result = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if result.0 as isize <= 32 {
        return Err("无法打开 Trae CN 客户端，请手动打开后重试".into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_client(_configured: Option<&str>) -> Result<(), String> {
    Err("Trae CN 登录暂仅支持 Windows".into())
}

/// 单一入口：本机 Trae CN 已登录就直接用现成的登录态，不拉起客户端；没登录才打开客户端等登录。
fn connect_client(alias: &str, expected: Option<&str>, cancel: &AtomicBool, client: Option<&str>) -> Result<Validated, String> {
    match local() {
        Ok((source, login)) => match login.user {
            Some(user) => {
                let reference = slot(&user);
                if expected.is_some_and(|slot| slot != reference) {
                    return Err("本机 Trae CN 已登录另一个账号，请切回原账号后重试".into());
                }
                // 登录态已经在手，验证不过就把原因报出来，不再去打开客户端。
                let value = request(&super::http_agent(), &login.token).map_err(|error| error.0)?;
                let snapshot = parse(&value)?;
                Ok(Validated {
                    alias: alias.to_owned(), token: login.token, slot: reference, source, snapshot,
                    expected: expected.map(str::to_owned),
                })
            }
            // 登录数据还没写全，按没登录处理，打开客户端让用户补上。
            None => wait_for_login(alias, expected, cancel, client),
        },
        // 没装或没登录：打开客户端，等里面登录完成。
        Err(_) => wait_for_login(alias, expected, cancel, client),
    }
}

/// 没登录时才走到这里：打开客户端后每秒读取一次本机登录，登录完成即验证并返回；取消或超时会结束等待。
fn wait_for_login(alias: &str, expected: Option<&str>, cancel: &AtomicBool, client: Option<&str>) -> Result<Validated, String> {
    // 还没登录过的客户端不会写 storage.json，先打开客户端；打不开就当场说明原因，不要空等。
    open_client(client)?;
    let started = Instant::now();
    let mut reason = String::new();
    while started.elapsed() < Duration::from_secs(600) {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消 Trae CN 登录".into());
        }
        std::thread::sleep(Duration::from_secs(1));
        let (source, login) = match local() {
            Ok(found) => found,
            Err(error) => { reason = error; continue; }
        };
        let Some(user) = login.user else { reason = FORMAT_ERROR.to_owned(); continue; };
        let reference = slot(&user);
        if expected.is_some_and(|slot| slot != reference) {
            reason = "Trae CN 客户端已登录另一个账号，请切换到原账号".into();
            continue;
        }
        // 刚登录时客户端可能还没写完凭据，验证不通过就继续等下一次。
        match request(&super::http_agent(), &login.token).map_err(|error| error.0).and_then(|value| parse(&value)) {
            Ok(snapshot) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err("已取消 Trae CN 登录".into());
                }
                return Ok(Validated {
                    alias: alias.to_owned(), token: login.token, slot: reference, source, snapshot,
                    expected: expected.map(str::to_owned),
                });
            }
            Err(error) => reason = error,
        }
    }
    Err(if reason.is_empty() {
        "等待 Trae CN 登录超时，请确认客户端已登录后重试".into()
    } else {
        format!("等待 Trae CN 登录超时：{reason}")
    })
}

pub struct Connect {
    rx: mpsc::Receiver<Result<Validated, String>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Connect {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Connect {
    pub fn start(alias: String, source: LoginSource, expected: Option<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = cancel.clone();
        std::thread::spawn(move || {
            let result = (|| match source {
                LoginSource::Client(client) => connect_client(&alias, expected.as_deref(), &worker, client.as_deref()),
                LoginSource::Pasted(raw) => {
                    let login = pasted(&raw)?;
                    let value = request(&super::http_agent(), &login.token).map_err(|error| error.0)?;
                    let snapshot = parse(&value)?;
                    let user = user_id(&value).ok_or(PARSE_ERROR)?;
                    let reference = slot(&user);
                    if expected.as_deref().is_some_and(|slot| slot != reference) {
                        return Err("粘贴的登录信息属于另一个 Trae CN 账号，请重新连接".into());
                    }
                    Ok(Validated { alias, token: login.token, slot: reference, source: PathBuf::new(), snapshot, expected })
                }
            })();
            let _ = tx.send(result);
        });
        Self { rx, cancel }
    }

    pub fn poll(&self) -> Option<Result<Validated, String>> {
        self.rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 由 Node 的 AES-128-CBC 实现生成，用来确认信封解析与官方客户端一致。
    const SEALED: &str = "dGMFEAAAXi/DQFdHLf6v2Ib2jd0sIwqseOGJ4mCFrp22gbZVe0+htXUa2aCqJLzc3PI7wa8VA612iq5lPKfCbRhepo9UB86pQ9Yisvdu4OFhqZIs6TYIRvkXE2J+GBXYqGt/vR/oa44WlcRixCrpqBMFYewuoHwbq8/qTs/P8dtkVwMlVU15f0KAqMqia43FbbNW8uofiFAWvMeZm9bg8yhh7jBab9z9+j7xJN0PK6r9db+1w2h1VU3gLvBPPRb2C6R/CB/ge6Enj45ac8+qXWMt4ZAyrA==";

    #[test]
    fn trae_envelope_matches_the_client_crypto() {
        let body = envelope(SEALED).unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["token"], "synthetic-token");
        assert_eq!(value["uidFusionInfo"]["newUid"], "1000000000000001");
    }

    #[test]
    fn trae_envelope_rejects_tampered_or_foreign_data() {
        let mut blob = base64::engine::general_purpose::STANDARD.decode(SEALED).unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        assert_eq!(envelope(&base64::engine::general_purpose::STANDARD.encode(&blob)).unwrap_err(), FORMAT_ERROR);
        let zeros = base64::engine::general_purpose::STANDARD.encode([0u8; 120]);
        for raw in ["", "not-base64!", "dGMFEAAA", zeros.as_str()] {
            assert!(envelope(raw).is_err());
        }
    }

    #[test]
    fn trae_login_requires_a_token_and_keeps_the_fused_user() {
        let value = json!({"token": "synthetic", "uidFusionInfo": {"businessUid": "b", "newUid": "n"}, "account": {"username": "本机"}});
        let login = login(&value).unwrap();
        assert_eq!(login.token, "synthetic");
        assert_eq!(login.user.as_deref(), Some("n"));
        assert_eq!(login.name.as_deref(), Some("本机"));
        assert!(self::login(&json!({"userId": 42})).is_err());
        assert_eq!(self::login(&json!({"token": "synthetic", "expiredAt": 1234})).err(), Some(EXPIRED_ERROR.to_owned()));
        assert_eq!(self::login(&json!({"token": "bad token\r\nX: 1"})).err(), Some(FORMAT_ERROR.to_owned()));
    }

    #[test]
    fn trae_pasted_credentials_accept_json_envelope_and_token() {
        let from_envelope = pasted(SEALED).unwrap();
        assert_eq!(from_envelope.token, "synthetic-token");
        assert_eq!(from_envelope.user.as_deref(), Some("1000000000000001"));
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"exp": 4_000_000_000i64}).to_string());
        let token = format!("header.{claims}.signature");
        assert_eq!(pasted(&token).unwrap().token, token);
        let expired = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"exp": 1_000i64}).to_string());
        assert_eq!(pasted(&format!("header.{expired}.signature")).err(), Some(EXPIRED_ERROR.to_owned()));
        for raw in ["", "a.b", "only-one-part", "header.@@@.signature"] {
            assert!(pasted(raw).is_err(), "{raw} 应被拒绝");
        }
    }

    #[test]
    fn trae_usage_becomes_one_credit_window() {
        let value = json!({
            "total_balance": 284.17,
            "total_quota": 1000,
            "is_credits_billing": true,
            "is_dollar_usage_billing": false,
            "credit_category_summaries": [
                {"category": 4, "earliest_expire_time_ms": 1_798_732_799_000i64, "earliest_expiring_credits": 84.17, "quota_credits": 1000, "remaining_credits": 284.17},
                {"category": 1, "earliest_expire_time_ms": 1_800_000_000_000i64, "remaining_credits": 10.0}
            ],
            "user_entitlement_pack_list": [{"entitlement_base_info": {"user_id": "1489205990273115"}}]
        });
        let snapshot = parse(&value).unwrap();
        assert!(snapshot.plan.is_empty());
        let windows = snapshot.rings();
        assert_eq!(windows.len(), 1);
        let window = windows[0];
        assert_eq!(window.label, "积分");
        assert!((window.remaining - 28.417).abs() < 0.001);
        assert_eq!(window.reset, Some(1_798_732_799));
        let amount = window.amount.as_ref().unwrap();
        assert_eq!((amount.remaining, amount.limit), (284.17, 1000.0));
        assert_eq!(user_id(&value).as_deref(), Some("1489205990273115"));
    }

    #[test]
    fn trae_quota_requires_a_pool_and_refuses_dollar_billing() {
        let dollar = json!({"total_balance": 8.0, "total_quota": 10, "is_dollar_usage_billing": true});
        assert_eq!(parse(&dollar).unwrap_err(), DOLLAR_ERROR);
        for value in [json!({}), json!({"total_balance": 1.0}), json!({"total_balance": "x", "total_quota": 10})] {
            assert_eq!(parse(&value).unwrap_err(), PARSE_ERROR);
        }
        // 赠送积分可以超过套餐额度，此时按实际剩余显示而不是截断。
        let bonus = parse(&json!({"total_balance": 1200, "total_quota": 1000})).unwrap();
        let window = &bonus.windows[0];
        assert_eq!(window.remaining, 100.0);
        assert_eq!(window.amount.as_ref().unwrap().remaining, 1200.0);
        assert_eq!(window.amount.as_ref().unwrap().limit, 1200.0);
    }

    #[test]
    fn trae_logged_out_covers_logout_and_switch_but_not_transient_failures() {
        for error in [LOGIN_ERROR, EXPIRED_ERROR, SWITCHED_ERROR, NO_ROOT_ERROR, NO_LOGIN_ERROR, UNREADABLE_ERROR, SIGNED_OUT_ERROR] {
            assert!(logged_out(error), "{error} 属于本机登录不可用");
        }
        assert!(!logged_out("网络不可用"));
        assert!(!logged_out(PARSE_ERROR));
    }

    #[test]
    fn trae_slot_is_stable_and_account_specific() {
        let first = slot("1489205990273115");
        assert_eq!(first, slot("1489205990273115"));
        assert_eq!(first.len(), 64);
        assert_ne!(first, slot("3798171703320828"));
        assert_eq!(credential_path(&first).unwrap().file_name().unwrap().to_string_lossy().to_string(), format!("trae-{first}.bin"));
        assert!(credential_path("../../other").is_err());
    }

    #[test]
    fn trae_registry_paths_keep_the_client_exe() {
        assert_eq!(protocol_exe(r#""D:\Program Files\Trae CN\Trae CN.exe" "--open-url" "--" "%1""#), r"D:\Program Files\Trae CN\Trae CN.exe");
        assert_eq!(protocol_exe(r#"  "C:\Trae CN\Trae CN.exe"  "#), r"C:\Trae CN\Trae CN.exe");
        assert_eq!(protocol_exe(r"C:\Trae\TraeCN.exe --open-url"), r"C:\Trae\TraeCN.exe");
        assert_eq!(protocol_exe("  "), "");
        // 卸载表的 DisplayIcon 不带参数，路径里的空格要保留。
        assert_eq!(icon_exe(r"D:\Program Files\Trae CN\Trae CN.exe"), r"D:\Program Files\Trae CN\Trae CN.exe");
        assert_eq!(icon_exe(r#""C:\Trae CN\Trae CN.exe",-12"#), r"C:\Trae CN\Trae CN.exe");
        assert_eq!(icon_exe(""), "");
    }

    #[test]
    #[ignore="只读验证本机 Trae CN 登录与积分，不保存配置或凭据"]
    fn trae_local_quota_read_only_probe() {
        let _guard = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (_, login) = local().expect("需要本机已登录 Trae CN");
        let value = request(&super::super::http_agent(), &login.token).expect("积分接口应可读取");
        let snapshot = parse(&value).expect("积分响应应可解析");
        let windows = snapshot.rings();
        let window = windows[0];
        println!("Trae CN 剩余 {:?}，比例 {}%", window.amount, window.remaining);
        assert!(window.amount.is_some());
    }

    #[test]
    #[ignore="只读验证单一入口：本机已登录时应直接用现成登录态，不打开客户端"]
    fn trae_connect_client_reuses_the_local_login() {
        let _guard = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let validated = connect_client("Trae CN", None, &cancel, None).expect("本机已登录时应直接连接");
        println!("{} 毫秒后接上本机登录", started.elapsed().as_millis());
        assert!(started.elapsed() < Duration::from_secs(5), "已登录时不应进入打开客户端的等待分支");
        assert!(validated.snapshot.windows[0].amount.is_some());
        assert_eq!(validated.slot.len(), 64);
        assert!(validated.source.is_file());
        cancel.store(true, Ordering::Relaxed);
    }
}
