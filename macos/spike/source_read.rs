//! 用户授权的单一数据源。路径、地址和 I/O 始终由宿主管理。
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use url::{Host, Url};

const MAX_BYTES: u64 = 128 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const FILE_ERROR: &str = "请选择普通的本地文件。网络路径和重解析点不受支持";
const URL_ERROR: &str = "请输入 http://127.0.0.1、http://[::1] 或 http://localhost 的完整接口地址";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceKind {
    File,
    Loopback,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum SourceGrant {
    File(PathBuf),
    Loopback(String),
}

impl SourceGrant {
    pub(super) fn kind(&self) -> SourceKind {
        match self {
            Self::File(_) => SourceKind::File,
            Self::Loopback(_) => SourceKind::Loopback,
        }
    }

    pub(super) fn read(&self, cancelled: &AtomicBool) -> io::Result<String> {
        check_cancelled(cancelled)?;
        match self {
            Self::File(path) => read_file(path, cancelled),
            Self::Loopback(address) => read_http(address, None, cancelled),
        }
    }
}

pub(super) fn grant_file(path: &Path) -> Result<SourceGrant, String> {
    is_file_path(path)
        .then(|| SourceGrant::File(path.to_path_buf()))
        .ok_or_else(|| FILE_ERROR.into())
}

pub(super) fn grant_url(raw: &str) -> Result<SourceGrant, String> {
    let (url, _) = loopback_url(raw.trim()).ok_or_else(|| URL_ERROR.to_owned())?;
    Ok(SourceGrant::Loopback(url.into()))
}

pub(super) fn loopback_url(raw: &str) -> Option<(Url, Vec<SocketAddr>)> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let addresses: &[IpAddr] = match url.host()? {
        Host::Domain("localhost") => &[V4, V6],
        Host::Ipv4(Ipv4Addr::LOCALHOST) => &[V4],
        Host::Ipv6(Ipv6Addr::LOCALHOST) => &[V6],
        _ => return None,
    };
    let port = url.port_or_known_default()?;
    if port == 0 {
        return None;
    }
    Some((
        url,
        addresses
            .iter()
            .map(|ip| SocketAddr::new(*ip, port))
            .collect(),
    ))
}

pub(super) fn read_http(raw: &str, token: Option<&str>, cancelled: &AtomicBool) -> io::Result<String> {
    let (url, addresses) = loopback_url(raw).ok_or_else(|| io::Error::other(URL_ERROR))?;
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .resolver(move |_: &str| Ok(addresses.clone()))
        .build();
    check_cancelled(cancelled)?;
    let mut request = agent
        .get(url.as_str())
        .timeout(HTTP_TIMEOUT)
        .set("Accept", "application/json, text/plain")
        .set("Accept-Encoding", "identity");
    let authorization = token.map(|value| format!("Bearer {value}"));
    if let Some(value) = &authorization { request = request.set_sensitive("Authorization", value); }
    let response = request.call()
        .map_err(|_| io::Error::other("本机数据源无法读取"))?;
    if !(200..300).contains(&response.status()) {
        return Err(io::Error::other("本机数据源没有直接返回数据"));
    }
    let text = read_text(response.into_reader(), cancelled, MAX_BYTES)?;
    Ok(text)
}

pub(super) fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "读取已取消"));
    }
    Ok(())
}

pub(super) fn read_text(reader: impl Read, cancelled: &AtomicBool, limit: u64) -> io::Result<String> {
    let bytes = read_bytes(reader, cancelled, limit)?;
    let mut text =
        String::from_utf8(bytes).map_err(|_| io::Error::other("数据源必须使用 UTF-8"))?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    check_cancelled(cancelled)?;
    Ok(text)
}

fn read_bytes(reader: impl Read, cancelled: &AtomicBool, limit: u64) -> io::Result<Vec<u8>> {
    let mut reader = reader.take(limit + 1);
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    loop {
        check_cancelled(cancelled)?;
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..count]);
    }
    if bytes.len() as u64 > limit {
        return Err(io::Error::other(format!("数据源超过 {} KiB", limit / 1024)));
    }
    check_cancelled(cancelled)?;
    Ok(bytes)
}

fn is_file_path(_: &Path) -> bool {
    false
}

fn read_file(_: &Path, _: &AtomicBool) -> io::Result<String> {
    Err(io::Error::other(FILE_ERROR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_explicit_loopback_addresses_and_bounded_utf8() {
        for addr in [
            "http://127.0.0.1:8080/status?item=2",
            "http://localhost/status",
            "http://[::1]/status",
        ] {
            assert!(grant_url(addr).is_ok());
        }
        for addr in [
            "https://127.0.0.1/status",
            "http://192.168.1.2/",
            "http://localhost.evil.test/",
            "http://user:pass@127.0.0.1/",
            "http://127.0.0.1/#fragment",
            "http://127.0.0.1:0/",
        ] {
            assert!(grant_url(addr).is_err(), "{addr}");
        }
        let cancelled = AtomicBool::new(false);
        assert!(read_text(io::repeat(b'x'), &cancelled, MAX_BYTES).is_err());
        assert!(read_text(&[0xff][..], &cancelled, MAX_BYTES).is_err());
        cancelled.store(true, Ordering::Release);
        assert_eq!(
            read_text(&b"ignored"[..], &cancelled, MAX_BYTES).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn reads_only_the_approved_endpoint_without_following_redirects() {
        use std::{io::Write, net::TcpListener, thread};
        let chosen = TcpListener::bind("127.0.0.1:0").unwrap();
        let redirected = TcpListener::bind("127.0.0.1:0").unwrap();
        chosen.set_nonblocking(true).unwrap();
        redirected.set_nonblocking(true).unwrap();
        let location = redirected.local_addr().unwrap();
        let grant = grant_url(&format!("http://{}/status", chosen.local_addr().unwrap())).unwrap();
        let responder = thread::spawn(move || {
            let timeout = std::time::Instant::now() + HTTP_TIMEOUT;
            let mut stream = loop {
                match chosen.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < timeout);
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(HTTP_TIMEOUT)).unwrap();
            let mut lines = io::BufRead::lines(io::BufReader::new(&mut stream));
            assert_eq!(lines.next().unwrap().unwrap(), "GET /status HTTP/1.1");
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: http://{location}/other\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let result = grant.read(&AtomicBool::new(false));
        responder.join().unwrap();
        assert_eq!(result.unwrap_err().to_string(), "本机数据源没有直接返回数据");
        assert!(
            matches!(redirected.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

}
