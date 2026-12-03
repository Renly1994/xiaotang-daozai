//! Linux 凭据存储：用本用户专属目录（0600）保存，替代 Windows 凭据管理器。
//!
//! Windows 下各模块直接用 `keyring`，本模块只在 `not(windows)` 下编译。
//! 威胁模型：单用户桌面，防止同机其他用户读取；不做加密，与配置文件同信任级别。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn store_dir() -> PathBuf {
    crate::model::config_dir().join("credentials")
}

/// 用 service 与 key 拼出安全的文件名（十六进制，避免路径穿越和特殊字符）。
fn entry_path(service: &str, key: &str) -> PathBuf {
    let mut raw = Vec::new();
    raw.extend_from_slice(service.as_bytes());
    raw.push(0);
    raw.extend_from_slice(key.to_ascii_lowercase().as_bytes());
    let mut name = String::with_capacity(raw.len() * 2);
    for b in raw {
        name.push_str(&format!("{b:02x}"));
    }
    store_dir().join(name)
}

fn ensure_dir() -> io::Result<()> {
    let dir = store_dir();
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// 写凭据：文件权限 0600，仅当前用户可读写。
pub fn save(service: &str, key: &str, value: &str) -> Result<(), String> {
    ensure_dir().map_err(|e| format!("无法创建凭据目录：{e}"))?;
    let path = entry_path(service, key);
    fs::write(&path, value.as_bytes()).map_err(|e| format!("保存凭据失败：{e}"))?;
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| format!("设置凭据权限失败：{e}"))?;
    Ok(())
}

pub fn load(service: &str, key: &str) -> Result<String, String> {
    let path = entry_path(service, key);
    let bytes = fs::read(&path).map_err(|_| "没有保存的凭据".to_string())?;
    String::from_utf8(bytes).map_err(|_| "凭据内容损坏".to_string())
}

pub fn delete(service: &str, key: &str) {
    let _ = fs::remove_file(entry_path(service, key));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_path_is_safe_and_case_insensitive() {
        let a = entry_path("Svc", "User@Example.com");
        let b = entry_path("Svc", "user@example.com");
        assert_eq!(a, b, "键应小写归一");
        assert!(a.file_name().unwrap().to_string_lossy().chars().all(|c| c.is_ascii_hexdigit()));
        assert!(a.starts_with(store_dir()));
    }
}
