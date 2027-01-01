//! 只接受随当前应用固定的公钥签发的安装包。GitHub 优先，失败自动回退镜像站。
use super::{http_agent_builder_with_timeout, update_agent_builder, Source, CURRENT};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use std::{
    ffi::CString,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

const PUBLIC_KEY: &str = include_str!("../../assets/macos-update.pub");
const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
const EXECUTABLE: &str = "Contents/MacOS/daozai";
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Package {
    urls: Vec<String>,
    source: Source,
    version: String,
    size: u64,
    digest: String,
}

impl Package {
    // name / url 由上层根据本仓库、版本与本机架构构造，不从发布说明读取。
    pub(super) fn verified(
        name: &str,
        version: &str,
        primary_url: &str,
        fallback_url: Option<&str>,
        asset: &serde_json::Value,
        body: &str,
        source: Source,
    ) -> Option<Self> {
        let key = STANDARD.decode(PUBLIC_KEY.trim()).ok()?;
        Self::verified_with_key(name, version, primary_url, fallback_url, asset, body, source, &key)
    }

    fn verified_with_key(
        name: &str,
        version: &str,
        primary_url: &str,
        fallback_url: Option<&str>,
        asset: &serde_json::Value,
        body: &str,
        source: Source,
        key: &[u8],
    ) -> Option<Self> {
        let size = asset["size"]
            .as_u64()
            .filter(|s| (1..=MAX_PACKAGE).contains(s))?;
        let (digest, hex) = match asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:").map(|h| (d.to_owned(), h))) {
            Some(pair) => pair,
            None if source == Source::Mirror => {
                let h = asset["sha256"].as_str()?;
                (format!("sha256:{h}"), h)
            }
            None => return None,
        };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let prefix = format!("<!-- daozai-ed25519 {name} ");
        let encoded = body
            .lines()
            .find_map(|line| line.trim().strip_prefix(&prefix)?.strip_suffix(" -->"))?;
        let sig = STANDARD.decode(encoded).ok()?;
        if !valid_signature(key, &sig, name, size, &digest) {
            return None;
        }
        let mut urls = vec![primary_url.to_owned()];
        if let Some(fallback) = fallback_url {
            urls.push(fallback.to_owned());
        }
        Some(Self {
            urls,
            source,
            version: version.to_owned(),
            size,
            digest: hex.to_owned(),
        })
    }
}

fn valid_signature(key: &[u8], sig: &[u8], name: &str, size: u64, digest: &str) -> bool {
    let message = format!("Daozai macOS\n{name}\n{size}\n{digest}");
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(message.as_bytes(), sig)
        .is_ok()
}

pub(super) struct Task {
    rx: mpsc::Receiver<Result<Prepared, String>>,
    received: Arc<AtomicU64>,
    switching: Arc<AtomicBool>,
    size: u64,
}

impl Task {
    pub(super) fn start(ctx: &eframe::egui::Context, pkg: Package) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let task = Self {
            rx,
            received: Arc::default(),
            switching: Arc::default(),
            size: pkg.size,
        };
        let received = task.received.clone();
        let switching = task.switching.clone();
        let ctx = ctx.clone();
        let viewport = ctx.viewport_id();
        std::thread::Builder::new()
            .name("daozai-install".into())
            .spawn(move || {
                let result = prepare(&pkg, &received, &switching);
                let _ = tx.send(result);
                ctx.request_repaint_of(viewport);
                ctx.request_repaint_of(eframe::egui::ViewportId::ROOT);
            })
            .map_err(|_| {
                crate::tr!(
                    "无法启动更新，请重试。",
                    "Unable to start the update. Try again."
                )
            })?;
        Ok(task)
    }

    pub(super) fn progress(&self) -> f32 {
        self.received.load(Ordering::Relaxed) as f32 / self.size as f32
    }

    pub(super) fn switching_to_mirror(&self) -> bool {
        self.switching.load(Ordering::Relaxed)
    }

    pub(super) fn poll(&self) -> Option<Result<(), String>> {
        match self.rx.try_recv() {
            Ok(ready) => Some(ready.and_then(|staged| staged.install(launch))),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(crate::tr!(
                "更新中断，请重试。",
                "Update interrupted. Try again."
            )
            .into())),
        }
    }
}

fn download_error() -> String {
    crate::tr!(
        "下载未完成，请检查网络或代理后重试。",
        "Download interrupted. Check your connection or proxy and try again."
    )
    .into()
}
fn invalid() -> String {
    crate::tr!(
        "更新包校验失败，已停止安装。请重新检查更新。",
        "The update failed verification. Installation stopped. Check for updates again."
    )
    .into()
}
fn unwritable() -> String {
    crate::tr!(
        "无法替换当前应用。请确认已从「应用程序」启动岛仔，并有写入权限。",
        "Cannot replace this app. Launch Daozai from Applications and check write access."
    )
    .into()
}
fn allowed_redirect(location: &str) -> bool {
    url::Url::parse(location).is_ok_and(|u| {
        u.scheme() == "https"
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
            && matches!(
                u.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            )
    })
}

enum FetchError {
    Network(String),
    Invalid(String),
    Write(String),
}

impl FetchError {
    fn into_message(self) -> String {
        match self {
            Self::Network(s) | Self::Invalid(s) | Self::Write(s) => s,
        }
    }
}

fn download(
    pkg: &Package,
    file: &mut fs::File,
    progress: &AtomicU64,
    switching: &AtomicBool,
) -> Result<(), String> {
    download_with(pkg, file, progress, switching, |is_mirror| {
        if is_mirror {
            update_agent_builder(None, DOWNLOAD_TIMEOUT)
        } else {
            http_agent_builder_with_timeout(DOWNLOAD_TIMEOUT)
        }
    })
}

fn download_with(
    pkg: &Package,
    file: &mut fs::File,
    progress: &AtomicU64,
    switching: &AtomicBool,
    make_agent: impl Fn(bool) -> Result<ureq::AgentBuilder, String>,
) -> Result<(), String> {
    if pkg.urls.is_empty() {
        return Err(download_error());
    }
    let mut last_err = None;
    for (index, url) in pkg.urls.iter().enumerate() {
        let is_mirror = pkg.source == Source::Mirror || index > 0;
        if index > 0 {
            switching.store(true, Ordering::Relaxed);
            progress.store(0, Ordering::Relaxed);
            file.set_len(0).map_err(|_| unwritable())?;
            file.seek(SeekFrom::Start(0)).map_err(|_| unwritable())?;
        }
        match download_one(pkg, url, is_mirror, file, progress, &make_agent) {
            Ok(()) => return Ok(()),
            Err(FetchError::Network(err)) if index + 1 < pkg.urls.len() => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err.into_message()),
        }
    }
    Err(last_err.unwrap_or_else(download_error))
}

fn download_one(
    pkg: &Package,
    url: &str,
    is_mirror: bool,
    file: &mut fs::File,
    progress: &AtomicU64,
    make_agent: impl Fn(bool) -> Result<ureq::AgentBuilder, String>,
) -> Result<(), FetchError> {
    let agent = make_agent(is_mirror)
        .map_err(FetchError::Network)?
        .redirects(0)
        .build();
    let get = |target: &str| {
        agent
            .get(target)
            .set(
                "User-Agent",
                concat!("Daozai-macOS/", env!("CARGO_PKG_VERSION")),
            )
            .set("Accept-Encoding", "identity")
            .call()
            .map_err(|_| FetchError::Network(download_error()))
    };
    let mut response = get(url)?;
    if !is_mirror && matches!(response.status(), 301 | 302 | 303 | 307 | 308) {
        let location = response
            .header("Location")
            .filter(|s| allowed_redirect(s))
            .ok_or_else(|| FetchError::Invalid(invalid()))?;
        response = get(location)?;
    }
    if response.status() != 200 {
        return Err(FetchError::Network(download_error()));
    }
    if response
        .header("Content-Length")
        .is_some_and(|s| s.parse().ok() != Some(pkg.size))
    {
        return Err(FetchError::Invalid(invalid()));
    }
    copy_verified_typed(pkg, response.into_reader(), file, progress)
}

#[cfg(test)]
fn copy_verified(
    pkg: &Package,
    reader: impl Read,
    file: impl Write,
    progress: &AtomicU64,
) -> Result<(), String> {
    copy_verified_typed(pkg, reader, file, progress).map_err(FetchError::into_message)
}

fn copy_verified_typed(
    pkg: &Package,
    mut reader: impl Read,
    mut file: impl Write,
    progress: &AtomicU64,
) -> Result<(), FetchError> {
    let mut buf = [0; 64 * 1024];
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut total = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|_| FetchError::Network(download_error()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > pkg.size {
            return Err(FetchError::Invalid(invalid()));
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|_| FetchError::Write(unwritable()))?;
        progress.store(total, Ordering::Relaxed);
    }
    let hex: String = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if total != pkg.size || hex != pkg.digest {
        return Err(FetchError::Invalid(invalid()));
    }
    file.flush().map_err(|_| FetchError::Write(unwritable()))
}

// 目录名不可预测，只删除本进程以 0700 创建的目录。挂载点未卸载时保留整个目录。
struct Scratch(PathBuf);
impl Scratch {
    fn create(base: &Path) -> Result<Self, String> {
        let mut id = [0u8; 16];
        SystemRandom::new()
            .fill(&mut id)
            .map_err(|_| unwritable())?;
        let dir = base.join(format!(".daozai-update-{:032x}", u128::from_be_bytes(id)));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|_| unwritable())?;
        Ok(Self(dir))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn field(bundle: &Path, key: &str) -> Result<String, String> {
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()
        .map_err(|_| invalid())?;
    if !out.status.success() {
        return Err(invalid());
    }
    Ok(String::from_utf8(out.stdout)
        .map_err(|_| invalid())?
        .trim_end()
        .to_owned())
}

fn validate_bundle(bundle: &Path, version: &str, requirement: Option<&str>) -> Result<(), String> {
    if !fs::symlink_metadata(bundle).is_ok_and(|m| m.is_dir())
        || !fs::symlink_metadata(bundle.join(EXECUTABLE)).is_ok_and(|m| m.is_file())
        || field(bundle, "CFBundleIdentifier")? != "com.renly.daozai"
        || field(bundle, "CFBundleExecutable")? != "daozai"
        || field(bundle, "CFBundleShortVersionString")? != version
        || field(bundle, "CFBundleVersion")? != version
    {
        return Err(invalid());
    }
    let mut codesign = Command::new("/usr/bin/codesign");
    codesign.args(["--verify", "--deep", "--strict"]);
    if let Some(dr) = requirement {
        codesign.arg(format!("-R={dr}"));
    }
    if !run(codesign.arg(bundle)) {
        return Err(invalid());
    }
    Ok(())
}

fn signing_requirement(installed: &Path) -> Result<String, String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["-d", "-r-"])
        .arg(installed)
        .output()
        .map_err(|_| invalid())?;
    if !out.status.success() {
        return Err(invalid());
    }
    for data in [out.stdout, out.stderr] {
        for line in String::from_utf8_lossy(&data).lines() {
            if let Some(dr) = line.strip_prefix("designated => ") {
                if !dr.is_empty() {
                    return Ok(dr.to_owned());
                }
            }
        }
    }
    // 临时签名只绑定当前构建的哈希，不能充当长期身份。
    Err(crate::tr!(
        "当前应用没有可用于升级的固定签名，请先安装正式版。",
        "Install a release build with a stable signing identity first."
    )
    .into())
}

fn extract(scratch: Scratch, dest: &Path) -> Result<(), String> {
    let mount = scratch.0.join("volume");
    if !run(Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(scratch.0.join("update.dmg")))
    {
        return Err(invalid());
    }
    let source = mount.join("岛仔.app");
    let copied = fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir())
        && run(Command::new("/usr/bin/ditto").arg(source).arg(dest));
    if !run(Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount)) {
        std::mem::forget(scratch);
        return Err(crate::tr!(
            "无法卸载更新镜像，请在访达中推出后重试。",
            "Eject the update disk in Finder and try again."
        )
        .into());
    }
    if !copied {
        return Err(unwritable());
    }
    Ok(())
}

struct Prepared {
    staging: Scratch,
    installed: PathBuf,
    inode: (u64, u64),
}

fn identity(bundle: &Path) -> Result<(u64, u64), String> {
    let m = fs::symlink_metadata(bundle).map_err(|_| unwritable())?;
    if !m.is_dir() {
        return Err(unwritable());
    }
    Ok((m.dev(), m.ino()))
}

fn prepare(pkg: &Package, received: &AtomicU64, switching: &AtomicBool) -> Result<Prepared, String> {
    let exe = std::env::current_exe().map_err(|_| unwritable())?;
    let installed = exe.ancestors().nth(3).ok_or_else(unwritable)?;
    if !exe.ends_with(EXECUTABLE)
        || installed.extension().is_none_or(|s| s != "app")
        || installed.starts_with("/Volumes")
        || installed.iter().any(|s| s == "AppTranslocation")
    {
        return Err(unwritable());
    }
    prepare_at(pkg, received, switching, installed, CURRENT)
}

fn prepare_at(
    pkg: &Package,
    received: &AtomicU64,
    switching: &AtomicBool,
    installed: &Path,
    current: &str,
) -> Result<Prepared, String> {
    stage_update(pkg, installed, current, |mut file| {
        download(pkg, &mut file, received, switching)
    })
}

fn stage_update(
    pkg: &Package,
    installed: &Path,
    current: &str,
    fetch: impl FnOnce(fs::File) -> Result<(), String>,
) -> Result<Prepared, String> {
    if super::version(&pkg.version)
        .zip(super::version(current))
        .is_none_or(|(new, old)| new <= old)
    {
        return Err(invalid());
    }
    let inode = identity(installed)?;
    validate_bundle(installed, current, None)?;
    let dr = signing_requirement(installed)?;
    let scratch = Scratch::create(&std::env::temp_dir())?;
    let file = fs::File::create_new(scratch.0.join("update.dmg")).map_err(|_| unwritable())?;
    fetch(file)?;
    // 同一文件系统中交换两个完整的 .app，不递归覆盖正在运行的安装目录。
    let staging = Scratch::create(installed.parent().ok_or_else(unwritable)?)?;
    let candidate = staging.0.join("岛仔.app");
    extract(scratch, &candidate)?;
    validate_bundle(&candidate, &pkg.version, Some(&dr))?;
    Ok(Prepared {
        staging,
        installed: installed.to_owned(),
        inode,
    })
}

fn swap(a: &Path, b: &Path) -> Result<(), String> {
    let a = CString::new(a.as_os_str().as_bytes()).map_err(|_| unwritable())?;
    let b = CString::new(b.as_os_str().as_bytes()).map_err(|_| unwritable())?;
    // SAFETY: two distinct, NUL-terminated paths held alive through the atomic exchange.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(unwritable());
    }
    Ok(())
}

fn launch(exe: &Path) -> std::io::Result<()> {
    let mut child = crate::child_process::spawn(
        Command::new(exe)
            .arg("--restart-after")
            .arg(std::process::id().to_string())
            .env_remove("DAOZAI_TEST_CRASH")
            .current_dir(exe.parent().unwrap()),
    )?;
    // 新进程要等当前 PID 退出才会获取单实例锁。提前结束表示系统没有成功加载它。
    std::thread::sleep(Duration::from_millis(200));
    if child.try_wait()?.is_some() {
        return Err(std::io::Error::other("launch failed"));
    }
    Ok(())
}

impl Prepared {
    fn install(self, restart: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<(), String> {
        let candidate = self.staging.0.join("岛仔.app");
        if identity(&self.installed)? != self.inode {
            return Err(unwritable());
        }
        swap(&candidate, &self.installed)?;
        if restart(&self.installed.join(EXECUTABLE)).is_err() {
            if swap(&candidate, &self.installed).is_err() {
                let backup = candidate.display().to_string();
                std::mem::forget(self.staging);
                return Err(
                    crate::tr!("无法自动恢复，已保留原应用于 {}", "Could not restore automatically. Previous app retained at {}";backup),
                );
            }
            return Err(crate::tr!(
                "无法启动新版，已恢复原应用。",
                "Could not start the update. Restored the previous app."
            )
            .into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use signature::KeyPair;
    #[test]
    fn manifest_binds_the_digest_length_version_and_architecture() {
        let bytes = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = signature::Ed25519KeyPair::from_pkcs8(bytes.as_ref()).unwrap();
        let public = key.public_key().as_ref();
        let sig = key.sign(b"Daozai macOS\nname.dmg\n123\nsha256:123");
        assert!(valid_signature(
            public,
            sig.as_ref(),
            "name.dmg",
            123,
            "sha256:123"
        ));
        for (name, size, hash) in [
            ("other.dmg", 123, "sha256:123"),
            ("name.dmg", 1, "sha256:123"),
            ("name.dmg", 123, "sha256:321"),
        ] {
            assert!(!valid_signature(public, sig.as_ref(), name, size, hash));
        }
        assert!(!valid_signature(
            &[0; 32],
            sig.as_ref(),
            "name.dmg",
            123,
            "sha256:123"
        ));
        assert_eq!(STANDARD.decode(PUBLIC_KEY.trim()).unwrap().len(), 32);
    }

    #[test]
    fn corrupt_or_partial_payload_never_reaches_the_installer() {
        let pkg = Package {
            urls: vec![],
            source: Source::Mirror,
            version: "0.7.0".into(),
            size: 3,
            digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        };
        for value in ["abc", "ab", "abcd", "acb", ""] {
            let mut output = vec![];
            assert_eq!(
                copy_verified(&pkg, value.as_bytes(), &mut output, &AtomicU64::default()).is_ok(),
                value == "abc"
            );
        }
        assert!(allowed_redirect(
            "https://release-assets.githubusercontent.com/asset?signature=abc"
        ));
        for url in [
            "http://objects.githubusercontent.com/asset",
            "https://release-assets.githubusercontent.com.example.org/",
            "https://user@objects.githubusercontent.com/",
            "file:///Volumes/Update",
            "https://objects.githubusercontent.com:9999/",
        ] {
            assert!(!allowed_redirect(url));
        }
    }

    #[test]
    fn download_falls_back_to_mirror_and_rejects_bad_mirror_digest() {
        let serve = |status: &'static str, body: &'static [u8]| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let handle = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0; 2048];
                    let _ = stream.read(&mut buf);
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                }
            });
            (url, handle)
        };
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        // GitHub 502 -> mirror 200 valid sha256
        let (gh_url, gh_t) = serve("502 Bad Gateway", b"");
        let (m_url, m_t) = serve("200 OK", b"abc");
        let pkg = Package {
            urls: vec![gh_url, m_url],
            source: Source::GitHub,
            version: "0.7.0".into(),
            size: 3,
            digest: digest.into(),
        };
        let tmp = Scratch::create(&std::env::temp_dir()).unwrap();
        let mut file = fs::File::create_new(tmp.0.join("ok.dmg")).unwrap();
        let progress = AtomicU64::default();
        let switching = AtomicBool::default();
        download_with(&pkg, &mut file, &progress, &switching, |_| {
            update_agent_builder(None, Duration::from_millis(500))
        })
        .unwrap();
        gh_t.join().unwrap();
        m_t.join().unwrap();
        assert!(switching.load(Ordering::Relaxed));
        assert_eq!(progress.load(Ordering::Relaxed), 3);
        assert_eq!(fs::read(tmp.0.join("ok.dmg")).unwrap(), b"abc");

        // Mirror with wrong digest -> rejected
        let (m_bad_url, m_bad_t) = serve("200 OK", b"xyz");
        let mirror_pkg = Package {
            urls: vec![m_bad_url],
            source: Source::Mirror,
            version: "0.7.0".into(),
            size: 3,
            digest: digest.into(),
        };
        let mut bad_file = fs::File::create_new(tmp.0.join("bad.dmg")).unwrap();
        let err = download_with(
            &mirror_pkg,
            &mut bad_file,
            &AtomicU64::default(),
            &AtomicBool::default(),
            |_| update_agent_builder(None, Duration::from_millis(500)),
        )
        .unwrap_err();
        m_bad_t.join().unwrap();
        assert!(err.contains("校验失败"), "{err}");
    }

    #[test]
    fn mirror_check_source_uses_only_mirror_url_and_requires_sha256_and_ed25519() {
        let bytes = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = signature::Ed25519KeyPair::from_pkcs8(bytes.as_ref()).unwrap();
        let public = key.public_key().as_ref();
        let name = "Daozai-0.7.0-macos-universal.dmg";
        let digest_hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sig = STANDARD.encode(key.sign(format!("Daozai macOS\n{name}\n3\nsha256:{digest_hex}").as_bytes()));
        let body = format!("notes\n<!-- daozai-ed25519 {name} {sig} -->");
        let mirror_url = format!("http://mirror.example.invalid:18888/mirror/Renly1994/xiaotang-daozai/releases/v0.7.0/{name}");
        let github_url = format!("https://github.com/Renly1994/xiaotang-daozai/releases/download/v0.7.0/{name}");

        // Mirror asset missing sha256 must be rejected even with a valid signature.
        let no_sha = serde_json::json!({ "size": 3, "browser_download_url": mirror_url });
        assert!(Package::verified_with_key(name, "0.7.0", &mirror_url, None, &no_sha, &body, Source::Mirror, public).is_none());

        // Mirror asset with bad sha256 must be rejected.
        let bad_sha = serde_json::json!({ "size": 3, "browser_download_url": mirror_url, "sha256": "00".repeat(32) });
        assert!(Package::verified_with_key(name, "0.7.0", &mirror_url, None, &bad_sha, &body, Source::Mirror, public).is_none());

        // Mirror asset with valid sha256 and signature keeps ONLY mirror URL.
        let mirror_asset = serde_json::json!({ "size": 3, "browser_download_url": mirror_url, "sha256": digest_hex });
        let mirror_pkg = Package::verified_with_key(name, "0.7.0", &mirror_url, None, &mirror_asset, &body, Source::Mirror, public).unwrap();
        assert_eq!(mirror_pkg.urls, vec![mirror_url.clone()]);
        assert_eq!(mirror_pkg.source, Source::Mirror);

        // GitHub asset keeps GitHub primary and mirror fallback URLs.
        let gh_asset = serde_json::json!({ "size": 3, "browser_download_url": github_url, "digest": format!("sha256:{digest_hex}") });
        let gh_pkg = Package::verified_with_key(name, "0.7.0", &github_url, Some(&mirror_url), &gh_asset, &body, Source::GitHub, public).unwrap();
        assert_eq!(gh_pkg.urls, vec![github_url, mirror_url]);
        assert_eq!(gh_pkg.source, Source::GitHub);
    }

    #[test]
    fn failed_launch_restores_original_and_concurrent_replacement_is_untouched() {
        let tmp = Scratch::create(&std::env::temp_dir()).unwrap();
        let installed = tmp.0.join("Daozai.app");
        fs::create_dir(&installed).unwrap();
        let inode = identity(&installed).unwrap();
        for action in ["launch-failed", "changed", "ok"] {
            let staging = Scratch::create(&tmp.0).unwrap();
            let candidate = staging.0.join("岛仔.app");
            fs::create_dir(&candidate).unwrap();
            let fresh = identity(&candidate).unwrap();
            let mut prepared = Prepared {
                staging,
                installed: installed.clone(),
                inode,
            };
            if action == "changed" {
                prepared.inode.1 = 0;
            }
            let result = prepared.install(|file| {
                assert_eq!(file, installed.join(EXECUTABLE));
                assert_ne!(action, "changed");
                assert_eq!(identity(&installed).unwrap(), fresh);
                if action == "launch-failed" {
                    return Err(std::io::Error::other("failure"));
                }
                Ok(())
            });
            assert_eq!(result.is_ok(), action == "ok");
            assert_eq!(
                identity(&installed).unwrap(),
                if action == "ok" { fresh } else { inode }
            );
            assert!(!candidate.exists());
        }
    }

    #[test]
    #[ignore = "使用本次构建的 DMG 和隔离的旧版本样例验证完整安装及启动"]
    fn verified_dmg_replaces_only_an_isolated_app() {
        let home = std::env::var_os("DAOZAI_UPDATE_FIXTURE").expect("fixture directory");
        let home = Path::new(&home);
        let tmp = Scratch::create(home).unwrap();
        let installed = tmp.0.join("岛仔.app");
        assert!(run(Command::new("/usr/bin/ditto")
            .arg(home.join("fixture.app"))
            .arg(&installed)));
        let previous = field(&installed, "CFBundleVersion").unwrap();
        let stage = if std::env::var_os("DAOZAI_USE_PUBLIC_RELEASE").is_some() {
            let pkg = super::super::check(&previous)
                .unwrap()
                .release
                .unwrap()
                .package
                .unwrap();
            assert_eq!(pkg.version, CURRENT);
            prepare_at(&pkg, &AtomicU64::default(), &AtomicBool::default(), &installed, &previous).unwrap()
        } else {
            let metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(home.join("metadata.json")).unwrap()).unwrap();
            let pkg = super::super::release_info(&metadata, &previous)
                .unwrap()
                .unwrap()
                .package
                .unwrap();
            assert_eq!(pkg.version, CURRENT);
            stage_update(&pkg, &installed, &previous, |file| {
                copy_verified(
                    &pkg,
                    fs::File::open(home.join("release.dmg")).unwrap(),
                    file,
                    &AtomicU64::default(),
                )
            })
            .unwrap()
        };
        stage
            .install(|exe| {
                if Command::new("/usr/bin/python3")
                    .arg(home.join("run-smoke.py"))
                    .arg(exe)
                    .status()?
                    .success()
                {
                    Ok(())
                } else {
                    Err(std::io::Error::other("smoke failed"))
                }
            })
            .unwrap();
        assert_eq!(field(&installed, "CFBundleVersion").unwrap(), CURRENT);
    }
}
