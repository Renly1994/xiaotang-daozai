//! TLS 连接 + 163/126 的 pre-login `ID` 握手。
//!
//! `imap` 2.4 只在已登录的 `Session` 上暴露 `run_command_and_check_ok`，
//! 而网易要求 greeting → ID → LOGIN 的顺序，所以这里手工读问候、发 ID，
//! 再把「已经读掉的开头字节」原样交回给 imap。

use super::Account;
use imap::extensions::idle::SetReadTimeout;
use native_tls::{TlsConnector, TlsStream};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub type Stream = TlsStream<TcpStream>;

/// 先吐出预先读到的问候字节，再透传给底层流。
pub struct Prefixed<S> {
    head: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> Prefixed<S> {
    fn new(head: Vec<u8>, inner: S) -> Self {
        Self {
            head,
            pos: 0,
            inner,
        }
    }
}

impl<S: Read> Read for Prefixed<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos < self.head.len() {
            let n = (self.head.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.head[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        } else {
            self.inner.read(buf)
        }
    }
}

impl<S: Write> Write for Prefixed<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl SetReadTimeout for Prefixed<Stream> {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> imap::Result<()> {
        self.inner
            .get_ref()
            // imap 结束 IDLE 时传入 None；恢复普通命令的超时，避免无限阻塞。
            .set_read_timeout(timeout.or(Some(Duration::from_secs(20))))
            .map_err(imap::Error::Io)
    }
}

fn read_line(stream: &mut impl Read, buf: &mut Vec<u8>) -> Result<(), String> {
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(
                    crate::tr!("服务器关闭了连接", "The server closed the connection").into(),
                )
            }
            Ok(_) => {
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n") {
                    return Ok(());
                }
                if buf.len() > 8192 {
                    return Err(
                        crate::tr!("服务器响应过长", "The server response is too long").into(),
                    );
                }
            }
            Err(e) => return Err(crate::tr!("读取失败：{e}", "Read failed: {e}";)),
        }
    }
}

pub fn connect_saved(account: &Account) -> Result<imap::Session<Prefixed<Stream>>, String> {
    account.endpoint()?;
    let password = super::secrets::load(&account.credential_key())?;
    connect(account, &password)
}

pub fn connect(
    account: &Account,
    password: &str,
) -> Result<imap::Session<Prefixed<Stream>>, String> {
    let (host, port, username) = account.endpoint()?;
    super::secrets::validate(password)?;
    #[cfg(test)]
    if host != "127.0.0.1" {
        return Err("测试环境仅允许本机模拟 IMAP 连接".into());
    }
    let tls = TlsConnector::builder()
        .min_protocol_version(Some(native_tls::Protocol::Tlsv12))
        .build()
        .map_err(|e| crate::tr!("TLS 初始化失败：{e}", "Could not initialize TLS: {e}";))?;
    let addresses = (host.as_str(), port).to_socket_addrs().map_err(
        |_| crate::tr!("无法解析邮箱服务器 {host}", "Cannot resolve mail server {host}";),
    )?;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let tcp = addresses.take(8).find_map(|address| {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        TcpStream::connect_timeout(&address, remaining.min(Duration::from_secs(5))).ok()
    }).ok_or_else(|| crate::tr!("无法连接 {host}，请检查网络和端口", "Could not connect to {host}. Check the network and port.";))?;
    let timeout = Some(Duration::from_secs(20));
    tcp.set_read_timeout(timeout)
        .and_then(|_| tcp.set_write_timeout(timeout))
        .map_err(|_| crate::tr!("无法配置连接超时", "Cannot set connection timeout."))?;
    // 由 macOS 验证证书链和主机名。握手成功前不发送任何 IMAP 数据。
    let stream = tls
        .connect(&host, tcp)
        .map_err(|e| crate::tr!("TLS 握手失败：{e}", "TLS handshake failed: {e}";))?;
    authenticate(stream, account.provider, &username, password)
}

fn authenticate<S: Read + Write>(
    mut stream: S,
    provider: super::Provider,
    username: &str,
    password: &str,
) -> Result<imap::Session<Prefixed<S>>, String> {
    let mut greeting = Vec::new();
    read_line(&mut stream, &mut greeting)?;
    let greeting_text = String::from_utf8_lossy(&greeting);
    let mut words = greeting_text.split_ascii_whitespace();
    if words.next() != Some("*")
        || !words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("OK"))
    {
        return Err(crate::tr!(
            "服务器拒绝连接或问候异常",
            "The server refused the connection or sent an invalid greeting."
        )
        .into());
    }

    // 2) 网易系：LOGIN 之前先发 ID（RFC 2971）
    if provider.needs_id() {
        stream
            .write_all(
                concat!(
                    "A0001 ID (\"name\" \"daozai\" \"version\" \"",
                    env!("CARGO_PKG_VERSION"),
                    "\" \"vendor\" \"daozai\")\r\n"
                )
                .as_bytes(),
            )
            .and_then(|_| stream.flush())
            .map_err(|e| crate::tr!("发送 ID 失败：{e}", "Could not send the ID command: {e}";))?;
        let mut ok = false;
        for _ in 0..20 {
            let mut line = Vec::new();
            read_line(&mut stream, &mut line)?;
            let text = String::from_utf8_lossy(&line).to_string();
            if text.starts_with("A0001 ") {
                ok = text
                    .split_ascii_whitespace()
                    .nth(1)
                    .is_some_and(|v| v.eq_ignore_ascii_case("OK"));
                break;
            }
        }
        if !ok {
            return Err(
                crate::tr!("服务器不接受 ID 命令", "The server rejected the ID command").into(),
            );
        }
    }

    // 3) 把问候交回 imap，再正常登录
    let mut client = imap::Client::new(Prefixed::new(greeting, stream));
    client.read_greeting().map_err(
        |e| crate::tr!("服务器问候异常：{e}", "Unexpected greeting from the server: {e}";),
    )?;
    // Google 复制出来的应用专用密码可能带分组空格；自定义 IMAP 密码必须原样传递。
    if provider == super::Provider::Gmail {
        let compact: String = password.chars().filter(|c| !c.is_whitespace()).collect();
        login_session(client, username, &compact)
    } else {
        login_session(client, username, password)
    }
}

fn login_session<S: Read + Write>(
    client: imap::Client<S>,
    username: &str,
    password: &str,
) -> Result<imap::Session<S>, String> {
    let mut session = client
        .login(username, password)
        .map_err(|(e, _)| login_error(e))?;
    // 收信以 UID 查询结果为准，IDLE 仅唤醒检查，无需保留命令附带的服务器通知。
    session.ignore_unsolicited_responses();
    Ok(session)
}

pub fn login_error(e: imap::Error) -> String {
    match e {
        imap::Error::No(_) | imap::Error::Bad(_) => crate::tr!("登录被拒绝，请检查用户名、授权码和管理员的 IMAP/认证策略（不支持 OAuth-only）", "Login was rejected. Check your username, app password, and your administrator's IMAP and authentication policy. OAuth-only accounts are unsupported.").into(),
        imap::Error::Io(_) => crate::tr!("登录时网络连接中断，请重试", "The network connection dropped during login. Try again.").into(),
        _ => crate::tr!("IMAP 登录失败，请核对服务器及认证方式", "IMAP login failed. Check the server and authentication method.").into(),
    }
}

/// 测试连接：连上、登录、选 INBOX，然后退出。
pub fn probe(account: &Account, password: &str) -> Result<(), String> {
    let mut session = if password.is_empty() {
        connect_saved(account)?
    } else {
        connect(account, password)?
    };
    session
        .examine("INBOX")
        .map_err(|_| crate::tr!("无法打开收件箱", "Could not open the inbox."))?;
    let _ = session.logout();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    struct Wire(Cursor<Vec<u8>>, Vec<u8>);

    impl Read for Wire {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            self.0.read(output)
        }
    }

    impl Write for Wire {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            self.1.extend_from_slice(input);
            Ok(input.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn provider_login_sends_id_first_and_preserves_custom_secrets() {
        use super::super::Provider;
        for provider in [
            Provider::Mail163,
            Provider::Mail126,
            Provider::Gmail,
            Provider::Custom,
        ] {
            let mut replies = "* OK ready\r\n".to_string();
            if provider.needs_id() {
                replies.push_str("* ID NIL\r\nA0001 OK accepted\r\n");
            }
            replies.push_str("a1 OK login\r\n");
            let mut wire = Wire(Cursor::new(replies.into_bytes()), Vec::new());
            authenticate(&mut wire, provider, "test", "abcd efgh ijkl mnop").unwrap();
            let commands = String::from_utf8(wire.1).unwrap();
            assert_eq!(commands.starts_with("A0001 ID ("), provider.needs_id());
            let expected = if provider == Provider::Gmail {
                "abcdefghijklmnop"
            } else {
                "abcd efgh ijkl mnop"
            };
            assert!(commands.ends_with(&format!("a1 LOGIN \"test\" \"{expected}\"\r\n")));
        }
    }

    #[test]
    fn login_failure_does_not_echo_the_server_response_or_retry_without_id() {
        use super::super::Provider;
        let mut wire = Wire(
            Cursor::new(b"* OK ready\r\nA0001 NO not OK\r\n".to_vec()),
            Vec::new(),
        );
        assert!(authenticate(&mut wire, Provider::Mail163, "test", "test-secret").is_err());
        assert!(!String::from_utf8(wire.1).unwrap().contains("LOGIN"));
        let wire = Wire(
            Cursor::new(b"* OK ready\r\na1 NO denied test-secret\r\n".to_vec()),
            Vec::new(),
        );
        let failure = authenticate(wire, Provider::Qq, "test", "test-secret")
            .err()
            .unwrap();
        assert!(!failure.contains("test-secret"));
    }

    #[test]
    fn plaintext_server_never_receives_login_or_password() {
        use super::super::{CustomImap, Provider};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut first_packet = [0; 4096];
            let n = socket.read(&mut first_packet).unwrap();
            assert!(
                n > 0 && first_packet[0] == 0x16,
                "first record must be TLS handshake"
            );
            socket.write_all(b"* OK plaintext IMAP server\r\n").unwrap();
            let mut input = first_packet[..n].to_vec();
            let _ = socket.read_to_end(&mut input);
            let text = String::from_utf8_lossy(&input);
            assert!(!text.contains("LOGIN") && !text.contains("test-secret"));
        });
        let account = Account {
            email: "test@example.invalid".into(),
            provider: Provider::Custom,
            custom: Some(CustomImap {
                host: "127.0.0.1".into(),
                port,
                username: String::new(),
            }),
            enabled: true,
        };
        let error = probe(&account, "test-secret").unwrap_err();
        assert!(error.contains("TLS") && !error.contains("test-secret"));
        server.join().unwrap();
    }

    #[test]
    fn repeated_imap_commands_do_not_queue_unused_server_updates() {
        let rounds = 512;
        let mut replies = b"a1 OK login\r\n".to_vec();
        for round in 0..rounds {
            let tag = 2 + round * 2;
            write!(replies, "* 7 EXISTS\r\n* SEARCH 42\r\na{tag} OK search\r\n").unwrap();
            let tag = tag + 1;
            write!(
                replies,
                "* 8 EXISTS\r\n* 1 FETCH (UID 42 FLAGS (\\Seen))\r\na{tag} OK fetch\r\n"
            )
            .unwrap();
        }

        let client = || imap::Client::new(Wire(Cursor::new(replies.clone()), Vec::new()));
        let mut mail = login_session(client(), "test", "test").unwrap();
        let mut ordinary = client().login("test", "test").ok().unwrap();
        for session in [&mut mail, &mut ordinary] {
            for _ in 0..rounds {
                assert!(session.uid_search("ALL").unwrap().contains(&42));
                assert_eq!(
                    session.uid_fetch("42", "(UID FLAGS)").unwrap()[0].uid,
                    Some(42)
                );
            }
        }

        assert_eq!(
            ordinary.unsolicited_responses.try_iter().count(),
            2 * rounds
        );
        assert_eq!(mail.unsolicited_responses.try_iter().count(), 0);
    }
}
