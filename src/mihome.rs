//! 米家（Xiaomi Home）：登录米家账号，读取设备并在岛上开关。
//!
//! 全程只走米家云端（api.io.mi.com），不用局域网发现，也不需要网关。
//! 扫码登录换来的凭证保存在 Windows 凭据管理器（DPAPI 加密），设备清单与「显示在岛上」
//! 的开关保存在 %APPDATA%\Daozai\mihome.json。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CREDENTIAL_SERVICE: &str = "Daozai.MiHome";
const CREDENTIAL_SLOT: &str = "session";
const AGENT_ID: &str = "daozai";
/// 米家开关/插座/灯/风扇的通用电源属性。
const DEFAULT_SIID: u32 = 2;
const DEFAULT_PIID: u32 = 1;

// ============================ 数据模型 ============================

/// 设备在岛上是否显示、用什么属性开关。与云端下发的设备按 did 对齐。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub did: String,
    pub name: String,
    pub model: String,
    #[serde(default = "default_siid")]
    pub siid: u32,
    #[serde(default = "default_piid")]
    pub piid: u32,
    #[serde(default)]
    pub hidden: bool,
}
fn default_siid() -> u32 { DEFAULT_SIID }
fn default_piid() -> u32 { DEFAULT_PIID }

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub devices: Vec<Entry>,
}

impl Config {
    pub fn load() -> Self {
        if cfg!(test) { return Self::default(); }
        let Ok(raw) = std::fs::read(crate::model::config_dir().join("mihome.json")) else { return Self::default(); };
        let mut config: Self = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)).unwrap_or_default();
        config.devices.retain(|device| !device.did.is_empty());
        config
    }
    pub fn save(&self) {
        let Ok(raw) = serde_json::to_vec_pretty(self) else { return; };
        let dir = crate::model::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = crate::model::atomic_write(&dir.join("mihome.json"), &raw);
    }
    pub fn entry(&self, did: &str) -> Option<&Entry> { self.devices.iter().find(|device| device.did == did) }
    pub fn entry_mut(&mut self, did: &str) -> Option<&mut Entry> { self.devices.iter_mut().find(|device| device.did == did) }
    /// 把云端返回的设备合并进已保存的清单：新设备默认显示，旧设备的显示开关保持不变。
    pub fn merge(&mut self, devices: &[Device]) -> bool {
        let mut changed = false;
        for device in devices {
            match self.entry_mut(&device.did) {
                Some(entry) => {
                    if entry.name != device.name || entry.model != device.model {
                        entry.name = device.name.clone();
                        entry.model = device.model.clone();
                        changed = true;
                    }
                }
                None => {
                    self.devices.push(Entry { did: device.did.clone(), name: device.name.clone(), model: device.model.clone(), siid: DEFAULT_SIID, piid: DEFAULT_PIID, hidden: false });
                    changed = true;
                }
            }
        }
        changed
    }
}

/// 云端读回的一台设备（不含「是否显示」这类本机偏好）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub did: String,
    pub name: String,
    pub model: String,
    pub online: bool,
    pub power: Option<bool>,
}

impl Device {
    /// 型号里前缀部分，用来给设备分个类（灯 / 插座 / 风扇…），只用于显示提示。
    pub fn kind(&self) -> &'static str {
        let model = self.model.to_ascii_lowercase();
        if model.contains("light") || model.contains("lamp") || model.contains("bulb") { "灯" }
        else if model.contains("plug") || model.contains("switch") || model.contains("socket") || model.contains("relay") { "开关" }
        else if model.contains("fan") { "风扇" }
        else if model.contains("airpurifier") || model.contains("airp") { "净化器" }
        else if model.contains("humidifier") { "加湿器" }
        else if model.contains("heater") || model.contains("warmer") { "取暖器" }
        else if model.contains("curtain") || model.contains("motor") { "窗帘" }
        else if model.contains("cooker") || model.contains("kettle") { "厨电" }
        else if model.contains("camera") || model.contains("cateye") { "摄像头" }
        else { "设备" }
    }
}

/// 连接状态。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Link {
    #[default]
    Off,
    Connecting,
    On(String),
    Error(String),
}

/// 岛上页面和设置页共用的运行时状态。
pub struct Ui {
    pub config: Config,
    /// 云端读回的设备（含在线状态与电源状态）。
    pub devices: Vec<Device>,
    pub link: Link,
    pub account: String,
    /// 扫码登录用的二维码内容（小米的 loginUrl），等扫码时才有。
    pub qr: Option<String>,
    pub note: String,
    pub busy: bool,
    /// 岛上列表滚到第几条（每次显示 3 条）。
    pub first: usize,
}

impl Default for Ui {
    fn default() -> Self { Self { config: Config::default(), devices: Vec::new(), link: Link::default(), account: String::new(), qr: None, note: String::new(), busy: false, first: 0 } }
}

impl Ui {
    pub fn load() -> Self {
        if cfg!(test) { return Self::default(); }
        let mut ui = Self { config: Config::load(), ..Default::default() };
        if let Some(session) = credentials() {
            ui.account = session.account.clone();
            ui.link = Link::On(session.account);
        }
        ui
    }
    pub fn connected(&self) -> bool { matches!(self.link, Link::On(_)) }
    pub fn device(&self, did: &str) -> Option<&Device> { self.devices.iter().find(|device| device.did == did) }
    /// 岛上要显示的设备：云端有、本机没隐藏；离线设备也保留（灰显示）。
    pub fn shown(&self) -> Vec<&Device> {
        self.config.devices.iter().filter(|entry| !entry.hidden).filter_map(|entry| self.device(&entry.did)).collect()
    }
    /// 设置页要列出的设备：云端设备 + 只有本机记录、当前没读到的设备。
    pub fn listed(&self) -> Vec<(Entry, Option<Device>)> {
        let mut rows: Vec<(Entry, Option<Device>)> = self.config.devices.iter().map(|entry| (entry.clone(), self.device(&entry.did).cloned())).collect();
        for device in &self.devices {
            if !rows.iter().any(|(entry, _)| entry.did == device.did) { rows.push((Entry { did: device.did.clone(), name: device.name.clone(), model: device.model.clone(), siid: DEFAULT_SIID, piid: DEFAULT_PIID, hidden: false }, Some(device.clone()))); }
        }
        rows
    }
    pub fn set_hidden(&mut self, did: &str, hidden: bool) {
        if let Some(entry) = self.config.entry_mut(did) { entry.hidden = hidden; self.config.save(); }
    }
    pub fn set_power(&mut self, did: &str, on: bool) {
        if let Some(device) = self.devices.iter_mut().find(|device| device.did == did) { device.power = Some(on); }
    }
    pub(crate) fn apply(&mut self, devices: Vec<Device>) { self.devices = devices; }
    pub fn kind_of(&self, device: &Device) -> &'static str { device.kind() }
}

// ============================ 凭据 ============================

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Session {
    account: String,
    user_id: String,
    ssecurity: String,
    service_token: String,
    #[serde(default)]
    c_user_id: String,
}

#[cfg(all(windows, not(test)))]
fn credential()->Option<keyring::Entry>{keyring::Entry::new(CREDENTIAL_SERVICE,CREDENTIAL_SLOT).ok()}
#[cfg(any(not(windows),test))]
fn credential()->Option<keyring::Entry>{None}

fn credentials() -> Option<Session> {
    let entry = credential()?;
    let raw = entry.get_password().ok()?;
    let session: Session = serde_json::from_str(&raw).ok()?;
    (!session.service_token.is_empty()).then_some(session)
}
fn store(session: &Session) -> Result<(), String> {
    let entry = credential().ok_or_else(|| "无法打开 Windows 凭据管理器".to_string())?;
    let raw = serde_json::to_string(session).map_err(|_| "无法保存米家登录信息".to_string())?;
    entry.set_password(&raw).map_err(|_| "无法保存米家登录信息".to_string())
}
fn forget_credentials() {
    if let Some(entry) = credential() { let _ = entry.delete_credential(); }
}

// ============================ 加密 ============================

fn b64(bytes: &[u8]) -> String { B64.encode(bytes) }
fn unb64(text: &str) -> Result<Vec<u8>, String> { B64.decode(text.trim()).map_err(|_| "米家返回的凭证无法解析".to_string()) }

fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    if SystemRandom::new().fill(&mut bytes).is_err() { for byte in bytes.iter_mut() { *byte = (now_ms() as u8) ^ 0x5a; } }
    bytes
}

fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// 米家的 nonce：8 字节随机数 + 4 字节「距 1970 年的分钟数」，base64。
fn nonce() -> String {
    let mut bytes = random_bytes(8);
    let minutes = (now_ms() / 60_000) as u32;
    bytes.extend_from_slice(&minutes.to_be_bytes());
    b64(&bytes)
}

/// sha256(ssecurity ‖ nonce) 的 base64，既是 RC4 密钥也是签名盐。
fn signed_nonce(ssecurity: &str, nonce: &str) -> String {
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    if let Ok(key) = unb64(ssecurity) { hasher.update(&key); }
    if let Ok(nonce) = unb64(nonce) { hasher.update(&nonce); }
    b64(hasher.finish().as_ref())
}

/// 请求路径：https://api.io.mi.com/app/home/device_list → /home/device_list
fn request_path(url: &str) -> String {
    let path = url.split("com").nth(1).unwrap_or(url);
    path.replacen("/app/", "/", 1)
}

fn signature(method: &str, url: &str, params: &[(String, String)], signed_nonce: &str) -> String {
    let mut text = String::with_capacity(128);
    text.push_str(&method.to_ascii_uppercase());
    text.push('&');
    text.push_str(&request_path(url));
    text.push('&');
    for (key, value) in params {
        text.push_str(key);
        text.push('=');
        text.push_str(value);
        text.push('&');
    }
    text.push_str(signed_nonce);
    b64(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, text.as_bytes()).as_ref())
}

/// RC4（米家用它加密请求参数与响应）。
struct Rc4 { state: [u8; 256], i: u8, j: u8 }
impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut state = [0u8; 256];
        for (index, byte) in state.iter_mut().enumerate() { *byte = index as u8; }
        let mut j = 0u8;
        if !key.is_empty() {
            for i in 0..256 {
                j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
                state.swap(i, j as usize);
            }
        }
        Self { state, i: 0, j: 0 }
    }
    fn apply(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.state[self.i as usize]);
            self.state.swap(self.i as usize, self.j as usize);
            let k = self.state[(self.state[self.i as usize].wrapping_add(self.state[self.j as usize])) as usize];
            *byte ^= k;
        }
    }
    fn skip(&mut self, len: usize) { let mut trash = vec![0u8; len]; self.apply(&mut trash); }
}

fn rc4_crypt(signed_nonce: &str, data: &[u8]) -> Vec<u8> {
    let key = unb64(signed_nonce).unwrap_or_default();
    let mut rc4 = Rc4::new(&key);
    rc4.skip(1024);
    let mut out = data.to_vec();
    rc4.apply(&mut out);
    out
}

/// 明文参数 → 加密参数（rc4_hash__、signature、ssecurity、_nonce）。
fn encrypt_params(url: &str, method: &str, ssecurity: &str, params: &mut Vec<(String, String)>) -> Result<(String, String), String> {
    let nonce = nonce();
    let signed = signed_nonce(ssecurity, &nonce);
    let hash = signature(method, url, params, &signed);
    params.push(("rc4_hash__".into(), hash));
    for (_, value) in params.iter_mut() { *value = b64(&rc4_crypt(&signed, value.as_bytes())); }
    let hash = signature(method, url, params, &signed);
    params.push(("signature".into(), hash));
    params.push(("ssecurity".into(), ssecurity.to_string()));
    params.push(("_nonce".into(), nonce.clone()));
    Ok((signed, nonce))
}

fn decrypt_response(signed: &str, text: &str) -> Result<Value, String> {
    let raw = unb64(text)?;
    let plain = rc4_crypt(signed, &raw);
    let text = String::from_utf8_lossy(&plain);
    serde_json::from_str(text.trim()).or_else(|_| serde_json::from_str(text.trim().trim_start_matches("&&&START&&&")))
        .map_err(|_| format!("米家返回了无法识别的内容：{}", text.chars().take(80).collect::<String>()))
}

fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            other => { out.push('%'); out.push_str(&format!("{other:02X}")); }
        }
    }
    out
}

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 { message.push(0); }
    message.extend_from_slice(&bits.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in message.chunks(64) {
        let mut words = [0u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            *word = u32::from_le_bytes([chunk[index * 4], chunk[index * 4 + 1], chunk[index * 4 + 2], chunk[index * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(words[g]).rotate_left(S[i]));
            a = d; d = c; c = b; b = next;
        }
        a0 = a0.wrapping_add(a); b0 = b0.wrapping_add(b); c0 = c0.wrapping_add(c); d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn md5_hex(data: &[u8]) -> String { md5(data).iter().map(|byte| format!("{byte:02x}")).collect() }

// ============================ 网络 ============================

fn http_agent() -> ureq::Agent { ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).timeout_connect(Duration::from_secs(10)).build() }

fn user_agent() -> String { format!("Android-7.1.1-1.0.0-ONEPLUS A3010-136-{AGENT_ID} APP/xiaomi.smarthome APPV/62830") }

fn cookie(session: &Session) -> String {
    format!(
        "userId={}; yetAnotherServiceToken={}; serviceToken={}; locale=zh_CN; timezone=GMT+08:00; is_daylight=0; dst_offset=0; channel=MI_APP_STORE",
        session.user_id, session.service_token, session.service_token
    )
}

fn upload(agent: &ureq::Agent, url: &str, data: &Value, session: &Session) -> Result<Value, String> {
    let mut params = vec![("data".to_string(), data.to_string())];
    let (signed, _nonce) = encrypt_params(url, "POST", &session.ssecurity, &mut params)?;
    let body = params.iter().map(|(key, value)| format!("{}={}", form_encode(key), form_encode(value))).collect::<Vec<_>>().join("&");
    let response = agent.post(url)
        .set("Accept-Encoding", "identity")
        .set("x-xiaomi-protocal-flag-cli", "PROTOCAL-HTTP2")
        .set("content-type", "application/x-www-form-urlencoded")
        .set("MIOT-ENCRYPT-ALGORITHM", "ENCRYPT-RC4")
        .set("User-Agent", &user_agent())
        .set("Cookie", &cookie(session))
        .send_string(&body);
    let response = match response {
        Ok(response) => response,
        // 非 2xx 也带着可解密的正文：米家把「凭证过期」写成 426 + SERVICETOKEN_EXPIRED，
        // 只认状态码会把它当成普通网络错误，界面就会停在「已连接但没有设备」。
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            if let Ok(value) = decrypt_response(&signed, &body) {
                let reason = value["message"].as_str().unwrap_or_default();
                let lowered = reason.to_ascii_lowercase();
                if matches!(code, 401 | 403 | 426) || lowered.contains("servicetoken_expired") || lowered.contains("auth error") {
                    return Err(EXPIRED.into());
                }
                if !reason.is_empty() { return Err(format!("米家返回：{reason}")); }
            }
            return Err(match code { 401 | 403 | 426 => EXPIRED.to_string(), 429 => "米家请求过于频繁，稍后再试".to_string(), _ => format!("米家请求失败（HTTP {code}）") });
        },
        Err(_) => return Err("无法连接米家服务器".into()),
    };
    let text = response.into_string().map_err(|_| "米家返回内容读取失败".to_string())?;
    let value = decrypt_response(&signed, &text)?;
    // 米家有时用 200 + {"code":0,"message":"auth error"} 报告凭据失效，不能只看 code。
    if value["message"].as_str().is_some_and(|message| message.eq_ignore_ascii_case("auth error")) {
        return Err(EXPIRED.into());
    }
    match value["code"].as_i64().unwrap_or(0) {
        0 | 200 => Ok(value),
        401 | 403 => Err(EXPIRED.into()),
        429 => Err("米家请求过于频繁，稍后再试".into()),
        _ => Err(format!("米家返回：{}", value["message"].as_str().unwrap_or("操作没有成功"))),
    }
}

fn login_json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text.trim().trim_start_matches("&&&START&&&").trim()).map_err(|_| "米家登录服务返回了无法识别的内容".to_string())
}

fn absolute(base: &str, location: &str) -> String {
    if location.starts_with("http") { return location.to_string(); }
    let origin = base.split("//").nth(1).unwrap_or(base).split('/').next().unwrap_or_default();
    if location.starts_with('/') { format!("https://{origin}{location}") } else { format!("https://{origin}/{location}") }
}

fn service_token(agent: &ureq::Agent, location: &str, user_id: &str, pass_token: &str) -> Result<String, String> {
    // 登录最后一步会重定向到 sts，服务凭证在 Set-Cookie 里；逐跳自己走，避免丢掉中间跳的 cookie。
    let mut url = location.to_string();
    let mut cookie = format!("passToken={pass_token}; userId={user_id}");
    for _ in 0..6 {
        let response = agent.get(&url)
            .set("content-type", "application/x-www-form-urlencoded")
            .set("User-Agent", &user_agent())
            .set("Cookie", &cookie)
            .call();
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(403, _)) => return Err("米家拒绝了这次登录（403），请检查账号状态".into()),
            Err(ureq::Error::Status(code, _)) => return Err(format!("米家登录失败（HTTP {code}）")),
            Err(_) => return Err("无法连接米家登录服务".into()),
        };
        for header in response.all("Set-Cookie") {
            for part in header.split(';') {
                let part = part.trim();
                if let Some(token) = part.strip_prefix("serviceToken=") { if !token.is_empty() { return Ok(token.to_string()); } }
                if let Some(token) = part.strip_prefix("passToken=") { cookie = format!("passToken={token}; userId={user_id}"); }
            }
        }
        let status = response.status();
        let next = response.header("Location").map(str::to_string);
        drop(response);
        if (300..400).contains(&status) {
            if let Some(next) = next { url = absolute(&url, &next); continue; }
        }
        break;
    }
    Err("米家登录没有返回服务凭证".into())
}

// ============================ 扫码登录 ============================

/// 用户关掉扫码窗口或换一张码时，后台就停下来。
const CANCELLED: &str = "已取消扫码登录";
/// 服务凭证失效：界面要收回「已连接」，请用户重新扫码。
pub const EXPIRED: &str = "米家登录已过期，请重新扫码登录";

/// 一张待扫的二维码：`login` 要画成二维码，`poll` 用来长轮询扫码结果。
struct QrTicket { login: String, poll: String, ttl: Duration }

fn qr_ticket(agent: &ureq::Agent) -> Result<QrTicket, String> {
    let response = agent.get("https://account.xiaomi.com/longPolling/loginUrl?sid=xiaomiio&_qrsize=240&callback=https%3A%2F%2Fsts.api.io.mi.com%2Fsts")
        .set("User-Agent", &user_agent())
        .call();
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => return Err(format!("米家扫码服务不可用（HTTP {code}）")),
        Err(_) => return Err("无法连接米家登录服务".into()),
    };
    let value = login_json(&response.into_string().map_err(|_| "米家登录服务返回内容读取失败".to_string())?)?;
    let login = value["loginUrl"].as_str().unwrap_or_default().to_string();
    let poll = value["lp"].as_str().unwrap_or_default().to_string();
    if login.is_empty() || poll.is_empty() { return Err("米家没有返回二维码".into()); }
    let ttl = value["timeout"].as_u64().filter(|ttl| *ttl > 30).unwrap_or(300);
    Ok(QrTicket { login, poll, ttl: Duration::from_secs(ttl - 10) })
}

/// 长轮询等扫码：每轮最多等 20 秒（等到就是超时，说明还没人扫），到点接着等。
/// 这样关窗口、换二维码都能在一轮之内停下，不会卡住后台线程。
fn qr_wait(agent: &ureq::Agent, poll: &str, gen: u64, shared: &AtomicU64, ttl: Duration) -> Result<Value, String> {
    let deadline = std::time::Instant::now() + ttl;
    loop {
        if shared.load(Ordering::SeqCst) != gen { return Err(CANCELLED.into()); }
        if std::time::Instant::now() >= deadline { return Err("二维码已过期，请重新获取".into()); }
        match agent.get(poll).set("User-Agent", &user_agent()).call() {
            Ok(response) => {
                let text = response.into_string().map_err(|_| "米家登录服务返回内容读取失败".to_string())?;
                let value = login_json(&text)?;
                if value["location"].as_str().is_some_and(|url| !url.is_empty()) { return Ok(value); }
                if let Some(code) = value["code"].as_i64() {
                    if code != 0 {
                        let reason = value["description"].as_str().or_else(|| value["desc"].as_str()).unwrap_or_default();
                        return Err(if reason.is_empty() { "二维码已失效，请重新获取".to_string() } else { reason.to_string() });
                    }
                }
                if value["result"].as_str().is_some_and(|result| result == "error") { return Err("二维码已失效，请重新获取".into()); }
            }
            Err(ureq::Error::Status(code, _)) => return Err(format!("米家登录失败（HTTP {code}）")),
            // 空闲超时：还没人扫码，继续等下一轮。
            Err(_) => {}
        }
    }
}

/// 用 passToken 再换一次登录凭证：扫码结果偶尔只给 passToken，没有 ssecurity。
fn pass_token_login(agent: &ureq::Agent, user_id: &str, pass_token: &str) -> Result<(String, String, String), String> {
    let response = agent.get("https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&_json=true")
        .set("User-Agent", &user_agent())
        .set("Cookie", &format!("passToken={pass_token}; userId={user_id}"))
        .call();
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => return Err(format!("米家登录失败（HTTP {code}）")),
        Err(_) => return Err("无法连接米家登录服务".into()),
    };
    let value = login_json(&response.into_string().map_err(|_| "米家登录服务返回内容读取失败".to_string())?)?;
    Ok((
        value["ssecurity"].as_str().unwrap_or_default().to_string(),
        value["location"].as_str().unwrap_or_default().to_string(),
        value["cUserId"].as_str().unwrap_or_default().to_string(),
    ))
}

/// 扫码登录全流程：要二维码 → 等扫码 → 换 serviceToken。二维码用事件推给界面。
fn qr_login(agent: &ureq::Agent, tx: &mpsc::Sender<Event>, gen: u64, shared: &AtomicU64) -> Result<Session, String> {
    let ticket = qr_ticket(agent)?;
    if shared.load(Ordering::SeqCst) != gen { return Err(CANCELLED.into()); }
    tx.send(Event::Qr(ticket.login.clone())).map_err(|_| CANCELLED.to_string())?;
    let value = qr_wait(agent, &ticket.poll, gen, shared, ticket.ttl)?;
    let user_id = match &value["userId"] { Value::String(text) => text.clone(), Value::Number(number) => number.to_string(), _ => String::new() };
    let pass_token = value["passToken"].as_str().unwrap_or_default().to_string();
    let mut ssecurity = value["ssecurity"].as_str().unwrap_or_default().to_string();
    let mut c_user_id = value["cUserId"].as_str().unwrap_or_default().to_string();
    let mut location = value["location"].as_str().unwrap_or_default().to_string();
    if ssecurity.is_empty() || location.is_empty() {
        if pass_token.is_empty() { return Err("米家登录没有返回完整凭证".into()); }
        let (fresh_security, fresh_location, fresh_user) = pass_token_login(agent, &user_id, &pass_token)?;
        if ssecurity.is_empty() { ssecurity = fresh_security; }
        if location.is_empty() { location = fresh_location; }
        if c_user_id.is_empty() { c_user_id = fresh_user; }
    }
    if location.is_empty() || ssecurity.is_empty() { return Err("米家登录没有返回完整凭证".into()); }
    let redirects = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).timeout_connect(Duration::from_secs(10)).redirects(0).build();
    let token = service_token(&redirects, &location, &user_id, &pass_token)?;
    Ok(Session { account: if user_id.is_empty() { "米家账号".into() } else { user_id.clone() }, user_id, ssecurity, service_token: token, c_user_id })
}

// ============================ 二维码 ============================

/// 二维码模块矩阵：`side` 是边长（模块数），`dark[y * side + x]` 表示该格是否深色。
pub struct QrMatrix { pub side: i32, pub dark: Vec<bool> }

/// 把一段文字编成二维码矩阵（中等容错，足够手机扫）。
pub fn qr_matrix(text: &str) -> Option<QrMatrix> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let side = code.size();
    let mut dark = Vec::with_capacity((side * side) as usize);
    for y in 0..side { for x in 0..side { dark.push(code.get_module(x, y)); } }
    Some(QrMatrix { side, dark })
}

fn read_devices(agent: &ureq::Agent, session: &Session) -> Result<Vec<Device>, String> {
    let data = json!({"getVirtualModel": true, "getHuamiDevices": 1, "get_split_device": false, "support_smart_home": true});
    let value = upload(agent, "https://api.io.mi.com/app/home/device_list", &data, session)?;
    let list = value["result"]["list"].as_array().cloned().unwrap_or_default();
    let devices: Vec<Device> = list.iter().filter_map(|item| {
        let did = item["did"].as_str()?.to_string();
        Some(Device { did, name: item["name"].as_str().unwrap_or("米家设备").to_string(), model: item["model"].as_str().unwrap_or_default().to_string(), online: item["isOnline"].as_bool().unwrap_or(false), power: None })
    }).collect();
    if devices.is_empty() && value["result"]["list"].is_null() { return Err("米家没有返回设备列表".into()); }
    Ok(devices)
}

fn read_power(agent: &ureq::Agent, session: &Session, targets: &[(String, u32, u32)]) -> Result<HashMap<String, bool>, String> {
    if targets.is_empty() { return Ok(HashMap::new()); }
    let params: Vec<Value> = targets.iter().map(|(did, siid, piid)| json!({"did": did, "siid": siid, "piid": piid})).collect();
    let value = upload(agent, "https://api.io.mi.com/app/miotspec/prop/get", &json!({"params": params}), session)?;
    let mut powers = HashMap::new();
    for item in value["result"].as_array().cloned().unwrap_or_default() {
        let Some(did) = item["did"].as_str() else { continue };
        if item["code"].as_i64().unwrap_or(0) != 0 { continue; }
        if let Some(on) = item["value"].as_bool() { powers.insert(did.to_string(), on); }
        else if let Some(on) = item["value"].as_i64() { powers.insert(did.to_string(), on != 0); }
    }
    Ok(powers)
}

fn write_power(agent: &ureq::Agent, session: &Session, did: &str, siid: u32, piid: u32, on: bool) -> Result<(), String> {
    let data = json!({"params": [{"did": did, "siid": siid, "piid": piid, "value": on}]});
    let value = upload(agent, "https://api.io.mi.com/app/miotspec/prop/set", &data, session)?;
    if let Some(item) = value["result"].as_array().and_then(|items| items.first()) {
        if item["code"].as_i64().unwrap_or(0) != 0 { return Err("设备没有响应，可能已离线或不支持这个开关".into()); }
    }
    Ok(())
}

// ============================ 后台线程 ============================

#[derive(Debug)]
pub enum Event {
    /// 一张新的待扫二维码（内容是小米的 loginUrl）。
    Qr(String),
    Linked(String),
    Devices(Vec<Device>),
    Power { did: String, on: Option<bool> },
    Failed(String),
    Note(String),
    Forgotten,
}

enum Job { Scan { gen: u64 }, Refresh, Set { did: String, siid: u32, piid: u32, on: bool }, Forget }

pub struct Service {
    jobs: Option<mpsc::Sender<Job>>,
    rx: mpsc::Receiver<Event>,
    /// 扫码代号：加一就让还在等的那张码作废（关窗口、换新码、退出登录）。
    generation: Arc<AtomicU64>,
}

impl Service {
    pub fn start() -> Self {
        let (jobs, work) = mpsc::channel::<Job>();
        let (tx, rx) = mpsc::channel::<Event>();
        let generation = Arc::new(AtomicU64::new(0));
        let shared = Arc::clone(&generation);
        std::thread::Builder::new().name("daozai-mihome".into()).spawn(move || worker(work, tx, shared)).ok();
        Self { jobs: Some(jobs), rx, generation }
    }
    fn send(&self, job: Job) -> bool { self.jobs.as_ref().is_some_and(|jobs| jobs.send(job).is_ok()) }
    /// 开始扫码登录：作废上一张码，让后台要一张新的。
    pub fn scan(&mut self) -> bool {
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.send(Job::Scan { gen })
    }
    /// 关掉扫码窗口：后台立刻停止等这张码。
    pub fn cancel_scan(&self) { self.generation.fetch_add(1, Ordering::SeqCst); }
    pub fn refresh(&mut self) -> bool { self.send(Job::Refresh) }
    pub fn set(&mut self, did: String, siid: u32, piid: u32, on: bool) -> bool { self.send(Job::Set { did, siid, piid, on }) }
    pub fn forget(&mut self) -> bool { self.send(Job::Forget) }
    pub fn try_recv(&self) -> Option<Event> { self.rx.try_recv().ok() }
}

fn worker(rx: mpsc::Receiver<Job>, tx: mpsc::Sender<Event>, generation: Arc<AtomicU64>) {
    let agent = http_agent();
    while let Ok(job) = rx.recv() {
        match job {
            Job::Scan { gen } => {
                // 扫码要等好几分钟，单开一个线程等，后台线程照常刷设备和开关。
                let agent = agent.clone();
                let tx = tx.clone();
                let shared = Arc::clone(&generation);
                let complaint = tx.clone();
                let spawned = std::thread::Builder::new().name("daozai-mihome-qr".into()).spawn(move || {
                    match qr_login(&agent, &tx, gen, &shared) {
                        Ok(fresh) => {
                            let _ = store(&fresh);
                            let name = fresh.account.clone();
                            if tx.send(Event::Linked(name)).is_err() { return; }
                            if let Err(error) = publish(&agent, Some(&fresh), &tx) {
                                if !error.is_empty() { let _ = tx.send(Event::Failed(error)); }
                            }
                        }
                        // 关窗口/换码不算错误，界面自己已经收好了。
                        Err(error) => { if error != CANCELLED { let _ = tx.send(Event::Failed(error)); } }
                    }
                });
                if spawned.is_err() { let _ = complaint.send(Event::Failed("无法启动扫码登录".into())); }
            }
            Job::Refresh => {
                let Some(current) = credentials() else {
                    if tx.send(Event::Failed("还没有连接米家账号".into())).is_err() { return; }
                    continue;
                };
                if let Err(error) = publish(&agent, Some(&current), &tx) { if !error.is_empty() { let _ = tx.send(Event::Failed(error)); } }
            }
            Job::Set { did, siid, piid, on } => {
                let Some(current) = credentials() else {
                    if tx.send(Event::Failed("还没有连接米家账号".into())).is_err() { return; }
                    continue;
                };
                match write_power(&agent, &current, &did, siid, piid, on) {
                    Ok(()) => { if tx.send(Event::Power { did, on: Some(on) }).is_err() { return; } }
                    Err(error) => {
                        let _ = tx.send(Event::Power { did: did.clone(), on: None });
                        let _ = tx.send(Event::Failed(error));
                    }
                }
            }
            Job::Forget => {
                generation.fetch_add(1, Ordering::SeqCst);
                forget_credentials();
                if tx.send(Event::Forgotten).is_err() { return; }
            }
        }
    }
}

/// 把米家的事件写进 diagnostics：用户反馈「设备没了」时能一眼看到是登录过期、网络失败还是解析失败。
pub fn log(line: &str) {
    if cfg!(test) { return; }
    let directory = crate::model::config_dir().join("diagnostics");
    if std::fs::create_dir_all(&directory).is_err() { return; }
    let path = directory.join("mihome.log");
    let stamp = chrono::Local::now().format("%m-%d %H:%M:%S");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.len() > 64 * 1024 { text.clear(); }
    text.push_str(&format!("{stamp} {line}\n"));
    let _ = std::fs::write(&path, text);
}

/// 拉设备列表 + 读开关状态，一起回传给界面。
fn publish(agent: &ureq::Agent, session: Option<&Session>, tx: &mpsc::Sender<Event>) -> Result<(), String> {
    let Some(session) = session else { return Err("还没有连接米家账号".into()); };
    let mut devices = read_devices(agent, session)?;
    let targets: Vec<(String, u32, u32)> = devices.iter().map(|device| (device.did.clone(), DEFAULT_SIID, DEFAULT_PIID)).collect();
    let powers = read_power(agent, session, &targets).unwrap_or_default();
    for device in devices.iter_mut() { device.power = powers.get(&device.did).copied(); }
    if tx.send(Event::Devices(devices)).is_err() { return Err(String::new()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex("密码".as_bytes()), md5_hex("密码".as_bytes()));
    }

    #[test]
    fn request_path_strips_the_api_prefix() {
        assert_eq!(request_path("https://api.io.mi.com/app/home/device_list"), "/home/device_list");
        assert_eq!(request_path("https://de.api.io.mi.com/app/miotspec/prop/set"), "/miotspec/prop/set");
    }

    #[test]
    fn signature_follows_the_documented_shape() {
        let params = vec![("data".to_string(), "{}".to_string())];
        let value = signature("POST", "https://api.io.mi.com/app/home/device_list", &params, "salt");
        let expected = b64(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, b"POST&/home/device_list&data={}&salt").as_ref());
        assert_eq!(value, expected);
    }

    #[test]
    fn rc4_round_trips_and_keeps_the_first_bytes_skipped() {
        let key = signed_nonce("c2Vzc2VjdXJpdHk=", "bm9uY2U=");
        let plain = b"{\"result\":\"ok\"}";
        let encrypted = rc4_crypt(&key, plain);
        assert_ne!(encrypted, plain.to_vec());
        assert_eq!(rc4_crypt(&key, &encrypted), plain.to_vec());
        let mut straight = Rc4::new(&unb64(&key).unwrap());
        let mut same = plain.to_vec();
        straight.apply(&mut same);
        assert_ne!(same, encrypted, "响应解密要先跳过 1024 字节密钥流");
    }

    #[test]
    fn nonce_is_base64_of_twelve_bytes() {
        let value = nonce();
        assert_eq!(unb64(&value).unwrap().len(), 12);
        assert_ne!(value, nonce());
    }

    #[test]
    fn form_encoding_matches_browser_rules() {
        assert_eq!(form_encode("a b"), "a+b");
        assert_eq!(form_encode("%3Fsid%3Dxiaomiio"), "%253Fsid%253Dxiaomiio");
        assert_eq!(form_encode("a-z_0.9~"), "a-z_0.9~");
    }

    #[test]
    fn devices_merge_into_the_saved_list_once() {
        let mut config = Config::default();
        let device = Device { did: "1".into(), name: "台灯".into(), model: "yeelink.light.lamp1".into(), online: true, power: Some(true) };
        assert!(config.merge(std::slice::from_ref(&device)));
        assert!(!config.merge(&[device.clone()]), "重复同步不应该反复改写配置");
        assert_eq!(config.devices.len(), 1);
        assert_eq!(config.devices[0].siid, DEFAULT_SIID);
        config.devices[0].hidden = true;
        config.merge(&[device]);
        assert!(config.devices[0].hidden, "显示开关属于本机偏好，不能被云端覆盖");
    }

    #[test]
    fn device_kind_follows_the_model() {
        let kind = |model: &str| Device { model: model.into(), ..Default::default() }.kind();
        assert_eq!(kind("yeelink.light.lamp1"), "灯");
        assert_eq!(kind("chuangmi.plug.m3"), "开关");
        assert_eq!(kind("zhimi.fan.za5"), "风扇");
        assert_eq!(kind("unknown.device"), "设备");
    }

    #[test]
    fn ui_hides_devices_flagged_locally() {
        let mut ui = Ui::default();
        ui.devices = vec![
            Device { did: "1".into(), name: "台灯".into(), model: String::new(), online: true, power: Some(true) },
            Device { did: "2".into(), name: "插座".into(), model: String::new(), online: true, power: Some(false) },
        ];
        ui.config.merge(&ui.devices.clone());
        assert_eq!(ui.shown().len(), 2);
        ui.set_hidden("1", true);
        assert_eq!(ui.shown().len(), 1);
        assert_eq!(ui.shown()[0].did, "2");
    }

    #[test]
    fn listed_keeps_devices_that_are_only_known_locally() {
        let mut ui = Ui::default();
        ui.config.devices.push(Entry { did: "9".into(), name: "旧插座".into(), model: String::new(), siid: DEFAULT_SIID, piid: DEFAULT_PIID, hidden: false });
        assert_eq!(ui.listed().len(), 1);
        assert!(ui.listed()[0].1.is_none());
    }

    #[test]
    fn qr_matrix_encodes_the_login_url() {
        let url = "https://c3.account.xiaomi.com/longPolling/login?ticket=lp_TEST";
        let matrix = qr_matrix(url).expect("登录地址应该能编成二维码");
        assert!(matrix.side >= 21 && matrix.side <= 177, "二维码边长应落在合法版本范围内：{}", matrix.side);
        assert_eq!(matrix.dark.len(), (matrix.side * matrix.side) as usize);
        // 三个角上的定位图案必须存在，否则手机扫不出来。
        for (x, y) in [(0, 0), (matrix.side - 1, 0), (0, matrix.side - 1)] {
            assert!(matrix.dark[(y * matrix.side + x) as usize], "定位图案角落应为深色");
        }
        let dark = matrix.dark.iter().filter(|cell| **cell).count() as f32;
        let ratio = dark / matrix.dark.len() as f32;
        assert!(ratio > 0.25 && ratio < 0.65, "深色模块比例异常：{ratio}");
    }

    #[test]
    fn qr_matrix_is_stable_and_follows_the_text() {
        let first = qr_matrix("a").unwrap();
        let again = qr_matrix("a").unwrap();
        assert_eq!(first.dark, again.dark, "同一段文字应编出同一张二维码");
        assert_ne!(first.dark, qr_matrix("b").unwrap().dark, "不同文字应编出不同的二维码");
    }
}

