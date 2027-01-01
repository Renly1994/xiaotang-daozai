//! 只在发布机器上使用。公钥随程序分发，私钥在仓库以外且永不覆盖。
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    digest,
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let argument = env::args_os().nth(1).ok_or("请指定 --init 或 DMG 路径")?;
    let dir = PathBuf::from(env::var_os("HOME").ok_or("没有 HOME")?).join(".config/daozai-release");
    let private = dir.join("update.pk8");
    let public = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/macos-update.pub");
    if argument == "--init" {
        if public.exists() || private.exists() {
            return Err("已有发布密钥，拒绝覆盖".into());
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        if fs::symlink_metadata(&dir)?.permissions().mode() & 0o077 != 0 {
            return Err("请先将发布目录权限设为 0700".into());
        }
        let bytes =
            Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "密钥生成失败")?;
        let pair = Ed25519KeyPair::from_pkcs8(bytes.as_ref()).map_err(|_| "密钥无效")?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(private)?;
        file.write_all(bytes.as_ref())?;
        file.sync_all()?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(public)?;
        writeln!(output, "{}", STANDARD.encode(pair.public_key()))?;
        return Ok(());
    }
    let key = Ed25519KeyPair::from_pkcs8(&fs::read(private)?).map_err(|_| "密钥无效")?;
    if STANDARD.encode(key.public_key()) != fs::read_to_string(public)?.trim() {
        return Err("发布私钥与本仓库公钥不匹配".into());
    }
    let path = PathBuf::from(argument);
    let name = format!(
        "Daozai-{}-macos-universal.dmg",
        env!("CARGO_PKG_VERSION")
    );
    if path.file_name().and_then(|s| s.to_str()) != Some(&name) {
        return Err("请核对版本号和架构".into());
    }
    let mut input = fs::File::open(path)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let size = std::io::copy(&mut input, &mut HashWriter(&mut hash))?;
    let digest: String = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let message = format!("Daozai macOS\n{name}\n{size}\nsha256:{digest}");
    let sig = STANDARD.encode(key.sign(message.as_bytes()));
    println!("<!-- daozai-ed25519 {name} {sig} -->");
    Ok(())
}

struct HashWriter<'a>(&'a mut digest::Context);
impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
