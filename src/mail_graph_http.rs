//! 微软登录和 Graph 共用系统 HTTPS 代理策略。只向固定主机发送凭据，不跟随重定向。
use serde_json::Value;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::Win32::Networking::WinHttp::*;

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn network_error() -> String {
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or_default();
    match code {
        12002 => "微软服务连接超时，请检查网络和系统代理".into(),
        12007 => "无法解析微软服务地址，请检查 DNS 和系统代理".into(),
        12175 => "微软服务证书验证失败，请检查系统时间或联系网络管理员".into(),
        _ => format!("无法连接微软服务，请检查网络和系统代理（{code}）"),
    }
}
fn handle(p: *mut c_void) -> Result<Handle, String> {
    if p.is_null() {
        Err(network_error())
    } else {
        Ok(Handle(p))
    }
}
fn check(ok: i32) -> Result<(), String> {
    if ok == 0 {
        Err(network_error())
    } else {
        Ok(())
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(super) fn send(method: &str, path: &str, token: Option<&str>, body: &str) -> Result<(u32, Value), String> {
    let (host,headers)=match token {
        Some(token) if !token.is_empty() && !token.chars().any(char::is_control) && (path.starts_with("/v1.0/me/")||path.starts_with("/v1.0/me?")||path=="/v1.0/$batch") =>
            ("graph.microsoft.com",format!("Authorization: Bearer {token}\r\nPrefer: IdType=\"ImmutableId\"\r\nContent-Type: application/json\r\n")),
        None if path=="/common/oauth2/v2.0/token" =>
            ("login.microsoftonline.com","Content-Type: application/x-www-form-urlencoded\r\n".into()),
        _=>return Err("微软请求地址或凭据无效".into()),
    };
    let mut status = 0u32;
    let mut bytes = Vec::new();
    // 同步调用仅在后台线程中进行，句柄按请求、连接、会话的顺序释放。
    unsafe {
        let session =
            handle(WinHttpOpen(wide("Daozai").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        check(WinHttpSetTimeouts(session.0, 10000, 10000, 15000, 20000))?;
        let connection = handle(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
        let request = handle(WinHttpOpenRequest(
            connection.0,
            wide(method).as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let disable = WINHTTP_DISABLE_REDIRECTS;
        check(WinHttpSetOption(request.0, WINHTTP_OPTION_DISABLE_FEATURE, (&disable as *const u32).cast(), 4))?;
        let len = body.len() as u32;
        check(WinHttpSendRequest(
            request.0,
            wide(&headers).as_ptr(),
            u32::MAX,
            if len == 0 { null() } else { body.as_ptr().cast() },
            len,
            len,
            0,
        ))?;
        check(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut size = 4;
        check(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut size,
            null_mut(),
        ))?;
        let mut buf = [0u8; 16384];
        loop {
            let mut read = 0;
            check(WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read))?;
            if read == 0 {
                break;
            }
            if bytes.len() + read as usize > 16 * 1024 * 1024 {
                return Err("邮件响应过大，请在 Outlook 中查看".into());
            }
            bytes.extend_from_slice(&buf[..read as usize]);
        }
    }
    let data = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status == 200 && data.is_null() {
        return Err("微软服务返回内容异常，请检查系统代理".into());
    }
    Ok((status, data))
}
