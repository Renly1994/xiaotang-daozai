//! Mac 版只在用户点击时检查仓库正式发布的版本。只安装经过签名校验的安装包。
#[cfg(target_os = "macos")]
mod install;
use eframe::egui;
use std::{io::Read, sync::mpsc, time::Duration};

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MIRROR_SOURCE: &str = "daozai-mirror";
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_METADATA: usize = 256 * 1024;

fn repo_slug() -> &'static str {
    REPOSITORY.strip_prefix("https://github.com/").expect("GitHub repository URL")
}

fn latest_api() -> String {
    format!("https://api.github.com/repos/{}/releases/latest", repo_slug())
}

// 默认只走 GitHub。打包者可通过 DAOZAI_UPDATE_MIRROR 在编译期指定自建镜像根地址作为回退源。
fn mirror_root() -> Option<&'static str> {
    option_env!("DAOZAI_UPDATE_MIRROR").map(str::trim).filter(|s| !s.is_empty()).map(|s| s.trim_end_matches('/'))
}

fn mirror_latest_url(root: &str) -> String {
    format!("{root}/{}/latest.json", repo_slug())
}

fn mirror_asset_url(root: &str, tag: &str, name: &str) -> String {
    format!("{root}/{}/releases/{tag}/{name}", repo_slug())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    GitHub,
    Mirror,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::GitHub => crate::tr!("GitHub", "GitHub"),
            Self::Mirror => crate::tr!("国内镜像站", "Mirror"),
        }
    }
}

#[derive(Debug, PartialEq)]
struct Release {
    tag: String,
    source: Source,
    dmg: Option<String>,
    #[cfg(target_os = "macos")]
    package: Option<install::Package>,
}

#[derive(Debug, PartialEq)]
struct CheckOutcome {
    source: Source,
    release: Option<Release>,
}

type Check = Result<CheckOutcome, String>;

#[derive(Default)]
pub(crate) struct State {
    pending: Option<mpsc::Receiver<Check>>,
    result: Option<Check>,
    #[cfg(target_os = "macos")]
    task: Option<install::Task>,
    install_error: Option<String>,
}

impl State {
    fn start(&mut self, ctx: &egui::Context) {
        if self.pending.is_some() { return; }
        let (tx, rx) = mpsc::channel();
        let viewport = ctx.viewport_id();
        let ctx = ctx.clone();
        self.result = None;
        self.install_error = None;
        self.pending = Some(rx);
        let work = std::thread::Builder::new().name("daozai-update".into()).spawn(move || {
            let _ = tx.send(check(CURRENT));
            ctx.request_repaint_of(viewport);
        });
        if work.is_err() {
            self.pending = None;
            self.result = Some(Err(crate::tr!("无法启动更新检查，请重试。", "Unable to start the update check. Try again.").into()));
        }
    }

    fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(crate::tr!(
                "更新检查中断，请重试。", "Update check interrupted. Try again."
            ).into()),
        };
        self.result = Some(result);
        self.pending = None;
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn finish_install(&mut self) -> bool {
        let Some(result) = self.task.as_ref().and_then(install::Task::poll) else { return false };
        self.task = None;
        self.install_error = result.err();
        self.install_error.is_none()
    }

    pub(crate) fn ui(&mut self, ui: &mut egui::Ui) {
        self.poll();
        #[cfg(target_os = "macos")]
        if let Some(task) = &self.task {
            let progress = task.progress();
            ui.label(if progress >= 1. {
                crate::tr!("正在校验签名并准备重启…", "Verifying the signature and preparing to restart…")
            } else if task.switching_to_mirror() {
                crate::tr!("正在切换至国内镜像站下载…", "Switching to mirror download…")
            } else {
                crate::tr!("正在下载更新…", "Downloading update…")
            });
            ui.add(egui::ProgressBar::new(progress).show_percentage());
            ui.ctx().request_repaint_after(Duration::from_millis(150));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(crate::tr!("版本 {}", "Version {}"; CURRENT)).size(13.));
            ui.label(egui::RichText::new(crate::tr!("macOS 版", "macOS Edition")).size(12.).weak());
            if self.pending.is_some() {
                ui.spinner();
                ui.label(crate::tr!("正在检查更新…", "Checking for updates…"));
            } else if ui.button(crate::tr!("检查更新", "Check for updates")).clicked() {
                self.start(ui.ctx());
            }
            if let Some(Ok(CheckOutcome { source, release: None })) = &self.result {
                ui.label(egui::RichText::new(crate::tr!("已是最新版本（来源：{}）", "Up to date (source: {})"; source.label())).weak());
            }
        });
        match &self.result {
            Some(Ok(CheckOutcome { release: Some(release), .. })) => {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(crate::tr!("发现新版本 {}", "New version {}"; release.tag));
                    ui.label(egui::RichText::new(crate::tr!("来源：{}", "Source: {}"; release.source.label())).small().weak());
                    #[cfg(target_os = "macos")]
                    if let Some(pkg) = &release.package {
                        if ui.button(crate::tr!("更新并重启", "Update and restart")).clicked() {
                            self.install_error = None;
                            match install::Task::start(ui.ctx(), pkg.clone()) {
                                Ok(task) => self.task = Some(task),
                                Err(error) => self.install_error = Some(error),
                            }
                        }
                    }
                    ui.hyperlink_to(crate::tr!("查看发布页", "View release"), format!("{REPOSITORY}/releases/tag/{}", release.tag));
                });
                #[cfg(target_os = "macos")]
                let automatic = release.package.is_some();
                #[cfg(not(target_os = "macos"))]
                let automatic = false;
                if let Some(error) = &self.install_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if automatic && self.install_error.is_none() {
                    ui.small(crate::tr!("下载并验证通过后，岛仔会在原位置安装并重启，保留本机数据。", "After verification, Daozai will update in place and restart. Your data is preserved."));
                } else if let Some(url) = &release.dmg {
                    if !automatic {
                        ui.small(crate::tr!("此版本缺少有效的更新签名，无法在应用内安装。", "This release has no valid update signature. In-app installation is unavailable."));
                    }
                    ui.hyperlink_to(crate::tr!("手动下载 Mac 版 DMG", "Download DMG manually"), url);
                } else {
                    ui.small(crate::tr!("该版本尚无适用的 Mac 安装包，请查看发布页。", "No compatible Mac installer was found. Check the release page."));
                }
            }
            Some(Err(error)) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(error).small());
                    ui.hyperlink_to(crate::tr!("查看发布页", "View releases"), format!("{REPOSITORY}/releases"));
                    if let Some(root) = mirror_root() {
                        ui.hyperlink_to(crate::tr!("镜像站下载", "Download from mirror"), format!("{root}/"));
                    }
                });
            }
            _ => {}
        }
    }
}

fn check(current: &str) -> Check {
    check_with_sources(
        current,
        &latest_api(),
        mirror_root(),
        CHECK_TIMEOUT,
        || http_agent_builder_with_timeout(CHECK_TIMEOUT),
        || update_agent_builder(None, CHECK_TIMEOUT),
    )
}

fn check_with_sources(
    current: &str,
    github_url: &str,
    mirror_root: Option<&str>,
    timeout: Duration,
    github_agent: impl FnOnce() -> Result<ureq::AgentBuilder, String>,
    mirror_agent: impl FnOnce() -> Result<ureq::AgentBuilder, String>,
) -> Check {
    let github_result = fetch_release(current, github_url, None, timeout, github_agent, Source::GitHub);
    let github_error = match github_result {
        Ok(outcome) => return Ok(outcome),
        Err(error) => error,
    };
    let Some(root) = mirror_root.filter(|s| !s.trim().is_empty()) else {
        return Err(github_error);
    };
    let root = root.trim_end_matches('/');
    match fetch_release(current, &mirror_latest_url(root), Some(root), timeout, mirror_agent, Source::Mirror) {
        Ok(outcome) => Ok(outcome),
        Err(mirror_error) => Err(crate::tr!(
            "GitHub：{}；国内镜像站：{}",
            "GitHub: {}; Mirror: {}";
            github_error,
            mirror_error
        )),
    }
}

fn fetch_release(
    current: &str,
    url: &str,
    mirror_root: Option<&str>,
    timeout: Duration,
    make_agent: impl FnOnce() -> Result<ureq::AgentBuilder, String>,
    source: Source,
) -> Check {
    let response = make_agent()?.timeout(timeout).redirects(0).build()
        .get(url)
        .set("User-Agent", concat!("Daozai-macOS/", env!("CARGO_PKG_VERSION")))
        .set("Accept", match source {
            Source::GitHub => "application/vnd.github+json",
            Source::Mirror => "application/json",
        })
        .set("Cache-Control", "no-cache")
        .call().map_err(check_error)?;
    if response.status() != 200 {
        return Err(match source {
            Source::GitHub => crate::tr!("GitHub 返回异常，请稍后重试。", "Unexpected GitHub response. Try again later."),
            Source::Mirror => crate::tr!("镜像站返回异常，请稍后重试。", "Unexpected mirror response. Try again later."),
        }.into());
    }
    let release = release_info_from(&metadata(response.into_reader())?, current, source, mirror_root)?;
    Ok(CheckOutcome { source, release })
}

fn metadata(reader: impl Read) -> Result<serde_json::Value, String> {
    let invalid = || crate::tr!("更新信息格式异常，请稍后重试。", "Invalid update data. Try again later.").to_owned();
    let mut bytes = Vec::new();
    reader.take((MAX_METADATA + 1) as u64).read_to_end(&mut bytes).map_err(|_| invalid())?;
    if bytes.len() > MAX_METADATA { return Err(invalid()); }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

#[cfg(test)]
fn release_info(value: &serde_json::Value, current: &str) -> Result<Option<Release>, String> {
    release_info_from(value, current, Source::GitHub, mirror_root())
}

fn release_info_from(value: &serde_json::Value, current: &str, source: Source, mirror_root: Option<&str>) -> Result<Option<Release>, String> {
    let Some(tag) = parse_release_from(value, current, source)? else { return Ok(None) };
    let version = tag.trim_start_matches('v');
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    };
    // 只提供本仓库或指定镜像路径下、同一标签适配本机的 DMG。绝不直接打开响应中的任意链接。
    let selected = [arch, "universal"].into_iter().find_map(|cpu| {
        let name = format!("Daozai-{version}-macos-{cpu}.dmg");
        let github_url = format!("{REPOSITORY}/releases/download/{tag}/{name}");
        let mirror_url = mirror_root.map(|root| mirror_asset_url(root, &tag, &name));
        let expected_url = match source {
            Source::GitHub => &github_url,
            Source::Mirror => mirror_url.as_ref()?,
        };
        value["assets"].as_array()?.iter().find(|asset| {
            let state_ok = match source {
                Source::GitHub => asset["state"] == "uploaded",
                Source::Mirror => true,
            };
            asset["name"] == name && state_ok
                && asset["size"].as_u64().is_some_and(|n| n > 0)
                && asset["browser_download_url"] == *expected_url
        }).map(|asset| (asset, name, github_url, mirror_url))
    });
    #[cfg(target_os = "macos")]
    let package = selected.as_ref().and_then(|(asset, name, github_url, mirror_url)| {
        let (primary, fallback) = match (source, mirror_url.as_deref()) {
            (Source::GitHub, fallback) => (github_url.as_str(), fallback),
            (Source::Mirror, Some(mirror)) => (mirror, None),
            (Source::Mirror, None) => return None,
        };
        install::Package::verified(name, version, primary, fallback, asset, value["body"].as_str()?, source)
    });
    let dmg = selected.map(|(_, _, github_url, mirror_url)| match source {
        Source::GitHub => github_url,
        Source::Mirror => mirror_url.unwrap_or_default(),
    });
    Ok(Some(Release { tag, source, dmg, #[cfg(target_os = "macos")] package }))
}

fn version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.strip_prefix('v').unwrap_or(value).split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) { return None; }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

#[cfg(test)]
fn parse_release(value: &serde_json::Value, current: &str) -> Result<Option<String>, String> {
    parse_release_from(value, current, Source::GitHub)
}

fn parse_release_from(value: &serde_json::Value, current: &str, source: Source) -> Result<Option<String>, String> {
    let invalid = || crate::tr!("更新信息格式异常，请稍后重试", "Invalid update data. Try again later.").to_owned();
    match source {
        Source::GitHub => {
            if value["draft"].as_bool() != Some(false) || value["prerelease"].as_bool() != Some(false) {
                return Err(invalid());
            }
        }
        Source::Mirror => {
            if value["draft"].as_bool() == Some(true) || value["prerelease"].as_bool() == Some(true) {
                return Err(invalid());
            }
            if value.get("mirror_source").is_some_and(|s| s != MIRROR_SOURCE) {
                return Err(invalid());
            }
        }
    }
    let tag = value["tag_name"].as_str().ok_or_else(invalid)?;
    let latest = version(tag).ok_or_else(invalid)?;
    let current = version(current).ok_or_else(invalid)?;
    Ok((latest > current).then(|| tag.to_owned()))
}

fn update_agent_builder(proxy: Option<&str>, timeout: Duration) -> Result<ureq::AgentBuilder, String> {
    // 整体 timeout 会覆盖读取超时，分别限制连接和无数据等待。
    let mut builder = ureq::AgentBuilder::new().try_proxy_from_env(false)
        .timeout_connect(timeout).timeout_read(timeout).timeout_write(timeout);
    if let Some(proxy) = proxy {
        builder = builder.proxy(ureq::Proxy::new(proxy).map_err(|_| crate::tr!("代理地址无效，请检查代理设置后重试", "Invalid proxy address. Check your proxy settings and try again."))?);
    }
    Ok(builder)
}

// 从访达启动的应用通常不会继承终端代理。GitHub 使用 HTTPS，只读取已启用的静态 HTTPS 代理。
fn https_proxy(settings: &str) -> Option<String> {
    let value = |name: &str| settings.lines().filter_map(|line| line.split_once(':'))
        .find_map(|(key, val)| (key.trim() == name).then(|| val.trim()));
    if value("HTTPSEnable")? != "1" { return None; }
    let host = value("HTTPSProxy")?;
    let port = value("HTTPSPort")?.parse::<std::num::NonZeroU16>().ok()?;
    let host = if let Ok(addr) = host.parse::<std::net::Ipv6Addr>() {
        format!("[{addr}]")
    } else if !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)) {
        host.to_string()
    } else {
        return None;
    };
    Some(format!("http://{host}:{port}"))
}

pub(crate) fn macos_proxy() -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/scutil").arg("--proxy").output().ok()?;
    if !output.status.success() { return None; }
    https_proxy(std::str::from_utf8(&output.stdout).ok()?)
}

fn http_agent_builder_with_timeout(timeout: Duration) -> Result<ureq::AgentBuilder, String> {
    let proxy = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
        .iter().find_map(|key| std::env::var(key).ok().filter(|value| !value.trim().is_empty()))
        .or_else(macos_proxy);
    update_agent_builder(proxy.as_deref(), timeout)
}

fn check_error(error: ureq::Error) -> String {
    let limited_message = crate::tr!("更新服务暂时限流，请稍后再试。", "The update service is rate-limited. Try again later.");
    match error {
        ureq::Error::Status(429, _) => limited_message,
        ureq::Error::Status(403, response) => {
            let limited = response.header("X-RateLimit-Remaining") == Some("0") || response.has("Retry-After")
                || serde_json::from_reader::<_, serde_json::Value>(response.into_reader().take(8192))
                    .is_ok_and(|body| body["message"].as_str().is_some_and(|s| s.to_ascii_lowercase().contains("rate limit")));
            if limited { limited_message } else { crate::tr!("更新服务拒绝访问（403），可打开发布页查看版本。", "The update service denied access (403). See the releases page.") }
        }
        ureq::Error::Status(404, _) => crate::tr!("暂未找到正式版本，请查看发布页", "No release found. See the releases page."),
        _ => crate::tr!("无法连接更新服务，请检查网络或代理后重试", "Could not reach the update service. Check your connection or proxy and try again."),
    }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn finder_launch_uses_only_an_enabled_https_proxy() {
        let config = "HTTPEnable : 1\n  HTTPSEnable : 1\n  HTTPSProxy : 127.0.0.1\n  HTTPSPort : 7897";
        assert_eq!(https_proxy(config).as_deref(), Some("http://127.0.0.1:7897"));
        assert_eq!(https_proxy(&config.replace("127.0.0.1", "::1")).as_deref(), Some("http://[::1]:7897"));
        assert_eq!(https_proxy(&config.replace("HTTPSEnable : 1", "HTTPSEnable : 0")), None);
        assert_eq!(https_proxy(&config.replace("7897", "0")), None);
        assert_eq!(https_proxy(&config.replace("127.0.0.1", "example.com/a")), None);
    }

    #[test]
    fn update_service_distinguishes_rate_limits_from_access_denied() {
        for (code, headers, body, limited) in [
            (429, "", "", true),
            (403, "X-RateLimit-Remaining: 0\r\n", "", true),
            (403, "Retry-After: 60\r\n", "", true),
            (403, "", r#"{"message":"You have exceeded a secondary rate limit."}"#, true),
            (403, "X-RateLimit-Remaining: 59\r\n", r#"{"message":"Forbidden"}"#, false),
        ] {
            let response = format!("HTTP/1.1 {code} Error\r\n{headers}\r\n{body}").parse().unwrap();
            let message = check_error(ureq::Error::Status(code, response));
            assert!(message.contains(if limited { "暂时限流" } else { "拒绝访问" }), "{message}");
        }
    }

    #[test]
    fn update_requests_use_configured_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            loop {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                    let mut request = [0; 4096];
                    let n = stream.read(&mut request).unwrap();
                    assert!(String::from_utf8_lossy(&request[..n]).starts_with("GET http://127.0.0.1:1/update.dmg"));
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
                    return;
                }
                if start.elapsed() > Duration::from_secs(3) { return; }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let result = update_agent_builder(Some(&proxy), Duration::from_millis(200)).unwrap().build()
            .get("http://127.0.0.1:1/update.dmg").call();
        worker.join().unwrap();
        assert_eq!(result.unwrap().into_string().unwrap(), "ok");
    }

    #[test]
    fn stalled_update_response_times_out() {
        for (scheme, body) in [("http", false), ("https", false), ("http", true)] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{scheme}://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            if body {
                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                stream.read(&mut [0; 4096]).unwrap();
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n").unwrap();
            }
            std::thread::sleep(Duration::from_millis(1200));
        });
        let start = std::time::Instant::now();
        let result = update_agent_builder(None, Duration::from_millis(100)).unwrap().build().get(&url).call();
        if body { assert!(result.unwrap().into_string().is_err()); }
        else { assert!(result.is_err()); }
        let elapsed = start.elapsed();
        worker.join().unwrap();
        assert!(elapsed < Duration::from_secs(1), "等待响应超时未生效：{elapsed:?}");
        }
    }
    fn release(tag: &str) -> serde_json::Value {
        serde_json::json!({"tag_name":tag,"draft":false,"prerelease":false})
    }
    #[test]
    fn compares_versions_numerically_and_never_downgrades() {
        for tag in ["v0.6.40", "0.10.0", "v1.0.0"] {
            assert_eq!(parse_release(&release(tag), "0.6.39"), Ok(Some(tag.into())));
        }
        for tag in ["v0.6.39", "v0.6.9", "v0.5.99"] {
            assert_eq!(parse_release(&release(tag), "0.6.39"), Ok(None));
        }
    }
    #[test]
    fn rejects_invalid_and_unpublished_releases() {
        for tag in ["", "latest", "v1.0", "v1.0.0.1", "v1.0.0-beta", "v+1.0.0"] {
            assert!(parse_release(&release(tag), "0.6.39").is_err());
        }
        for field in ["draft", "prerelease"] {
            let mut value = release("v1.0.0"); value[field] = true.into();
            assert!(parse_release(&value, "0.6.39").is_err());
        }
        assert!(parse_release(&serde_json::json!({}), "0.6.39").is_err());
    }

    #[test]
    fn checks_only_this_repository_and_its_matching_dmg() {
        assert_eq!(latest_api(), "https://api.github.com/repos/Renly1994/xiaotang-daozai/releases/latest");
        let mut value = release("v0.6.78");
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
        let name = format!("Daozai-0.6.78-macos-{arch}.dmg");
        let direct = format!("{REPOSITORY}/releases/download/v0.6.78/{name}");
        value["assets"] = serde_json::json!([
            {"name":"Daozai-0.6.78-windows-x64.zip","state":"uploaded","size":100,"browser_download_url":direct},
            {"name":name, "state":"uploaded","size":100,"browser_download_url":"https://example.invalid/file.dmg"},
            {"name":name,"state":"new","size":0,"browser_download_url":direct}
        ]);
        assert_eq!(release_info(&value, "0.6.77").unwrap().unwrap().dmg, None);
        value["assets"][1]["browser_download_url"] = direct.clone().into();
        assert_eq!(release_info(&value, "0.6.77").unwrap(), Some(Release {tag:"v0.6.78".into(),source:Source::GitHub,dmg:Some(direct), #[cfg(target_os = "macos")] package:None}));
        assert_eq!(release_info(&value, "0.6.78").unwrap(), None);
        assert_eq!(release_info(&value, "0.6.79").unwrap(), None);
        value["tag_name"] = "v0.6.79".into();
        assert_eq!(release_info(&value, "0.6.78").unwrap().unwrap().dmg, None);
    }

    fn serve_on(listener: std::net::TcpListener, status: &str, body: &str, delay: Duration) -> std::thread::JoinHandle<()> {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0; 2048];
                let _ = stream.read(&mut buf);
                if !delay.is_zero() { std::thread::sleep(delay); }
                let _ = stream.write_all(response.as_bytes());
            }
        })
    }

    fn serve_once(status: &str, body: &str, delay: Duration) -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        (url, serve_on(listener, status, body, delay))
    }

    #[test]
    fn check_without_mirror_does_not_fall_back() {
        let (gh_url, gh_t) = serve_once("429 Too Many Requests", "{}", Duration::ZERO);
        let err = check_with_sources(
            "0.6.77", &gh_url, None, Duration::from_millis(200),
            || update_agent_builder(None, Duration::from_millis(200)),
            || update_agent_builder(None, Duration::from_millis(200)),
        ).unwrap_err();
        gh_t.join().unwrap();
        assert!(err.contains("限流") && !err.contains("镜像"), "{err}");
    }

    #[test]
    fn check_falls_back_to_mirror_on_github_timeout_or_error() {
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
        let name = format!("Daozai-0.6.78-macos-{arch}.dmg");

        for (status, delay) in [("500 Server Error", Duration::ZERO), ("200 OK", Duration::from_millis(250))] {
            let (gh_url, gh_t) = serve_once(status, "{}", delay);
            let m_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let m_root = format!("http://{}/mirror", m_listener.local_addr().unwrap());
            let mirror_dmg = mirror_asset_url(&m_root, "v0.6.78", &name);
            let mirror_json = serde_json::json!({
                "tag_name": "v0.6.78",
                "mirror_source": MIRROR_SOURCE,
                "body": "release notes",
                "assets": [{
                    "name": name,
                    "size": 100,
                    "browser_download_url": mirror_dmg,
                    "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                }]
            }).to_string();
            let m_t = serve_on(m_listener, "200 OK", &mirror_json, Duration::ZERO);
            let outcome = check_with_sources(
                "0.6.77", &gh_url, Some(&m_root), Duration::from_millis(120),
                || update_agent_builder(None, Duration::from_millis(120)),
                || update_agent_builder(None, Duration::from_millis(120)),
            ).unwrap();
            gh_t.join().unwrap();
            m_t.join().unwrap();
            assert_eq!(outcome.source, Source::Mirror);
            let rel = outcome.release.unwrap();
            assert_eq!(rel.tag, "v0.6.78");
            assert_eq!(rel.dmg.as_deref(), Some(mirror_dmg.as_str()));
        }
    }

    #[test]
    fn check_reports_both_sources_when_all_fail() {
        let (gh_url, gh_t) = serve_once("429 Too Many Requests", "{}", Duration::ZERO);
        let (m_url, m_t) = serve_once("502 Bad Gateway", "{}", Duration::ZERO);
        let err = check_with_sources(
            "0.6.77", &gh_url, Some(&m_url), Duration::from_millis(200),
            || update_agent_builder(None, Duration::from_millis(200)),
            || update_agent_builder(None, Duration::from_millis(200)),
        ).unwrap_err();
        gh_t.join().unwrap();
        m_t.join().unwrap();
        assert!(err.contains("GitHub") && err.contains("镜像"), "{err}");
    }

    #[test]
    fn mirror_release_requires_valid_source_and_matching_mirror_url() {
        let root = "http://127.0.0.1:18888/mirror";
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
        let name = format!("Daozai-0.6.78-macos-{arch}.dmg");
        let expected = mirror_asset_url(root, "v0.6.78", &name);
        let mut value = serde_json::json!({
            "tag_name": "v0.6.78",
            "mirror_source": MIRROR_SOURCE,
            "body": "notes",
            "assets": [{
                "name": name,
                "size": 123,
                "browser_download_url": expected,
                "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            }]
        });
        assert_eq!(release_info_from(&value, "0.6.77", Source::Mirror, Some(root)).unwrap().unwrap().dmg, Some(expected));
        assert_eq!(release_info_from(&value, "0.6.77", Source::Mirror, None).unwrap().unwrap().dmg, None);
        value["mirror_source"] = "evil".into();
        assert!(release_info_from(&value, "0.6.77", Source::Mirror, Some(root)).is_err());
        value["mirror_source"] = MIRROR_SOURCE.into();
        value["assets"][0]["browser_download_url"] = "http://evil.invalid/app.dmg".into();
        assert_eq!(release_info_from(&value, "0.6.77", Source::Mirror, Some(root)).unwrap().unwrap().dmg, None);
    }

    #[test]
    fn malformed_or_oversized_release_fails_without_other_sources() {
        assert!(metadata(&b"not json"[..]).is_err());
        let mut too_big = vec![b' '; MAX_METADATA];
        too_big.extend_from_slice(b"{}");
        assert!(metadata(&too_big[..]).is_err());
    }

    #[test]
    fn queued_result_survives_closing_settings_and_disconnect_allows_retry() {
        let mut state = State::default();
        let (tx, rx) = mpsc::channel();
        state.pending = Some(rx);
        state.poll();
        assert!(state.pending.is_some());
        drop(tx);
        state.poll();
        assert!(state.pending.is_none() && matches!(state.result, Some(Err(_))));
        let (tx, rx) = mpsc::channel();
        state.pending = Some(rx);
        tx.send(Ok(CheckOutcome { source: Source::GitHub, release: None })).unwrap();
        state.poll();
        assert_eq!(state.result, Some(Ok(CheckOutcome { source: Source::GitHub, release: None })));
    }

    #[test]
    #[ignore = "发布后通过公开 GitHub API 验证本仓库最新版与 Mac 安装包"]
    fn live_update_check() {
        let outcome = check("1.3.1").unwrap();
        let release = outcome.release.expect("missing stable upgrade for v1.3.1");
        assert!(release.dmg.is_some(), "missing DMG for {}", release.tag);
        assert!(version(&release.tag) >= version(CURRENT));
        #[cfg(target_os = "macos")]
        assert!(release.package.is_some(), "no valid update signature");
        println!("{:?} {} {}", outcome.source, release.tag, release.dmg.unwrap());
    }
}
