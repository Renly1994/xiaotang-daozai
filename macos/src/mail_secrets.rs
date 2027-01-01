//! macOS 钥匙串是唯一的持久凭据存储。版本号只在本进程内用于重连变更的账号。
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

static REVISIONS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);

pub(super) fn revision(key: &str) -> u64 {
    REVISIONS
        .lock()
        .unwrap()
        .get(key)
        .copied()
        .unwrap_or_default()
}

fn changed(key: &str) {
    *REVISIONS.lock().unwrap().entry(key.into()).or_default() += 1;
}

pub(super) fn validate(password: &str) -> Result<(), String> {
    if password.trim().is_empty() || password.chars().any(char::is_control) {
        return Err(crate::tr!(
            "请输入有效的邮箱授权码或 App 专用密码",
            "Enter a valid app password or authorization code."
        )
        .into());
    }
    Ok(())
}

pub fn save(key: &str, password: &str) -> Result<(), String> {
    validate(password)?;
    backend::save(key, password)?;
    changed(key);
    Ok(())
}

pub fn load(key: &str) -> Result<String, String> {
    backend::load(key)
}

pub fn delete(key: &str) -> Result<(), String> {
    backend::delete(key)?;
    changed(key);
    Ok(())
}

fn missing() -> String {
    crate::tr!(
        "钥匙串中没有此邮箱的授权码，请重新添加",
        "No app password in Keychain. Add this account again."
    )
    .into()
}

#[cfg(not(test))]
mod backend {
    use super::super::SERVICE;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    const ITEM_NOT_FOUND: i32 = -25300; // errSecItemNotFound

    fn failure(error: security_framework::base::Error) -> String {
        let code = error.code();
        crate::tr!("无法访问 macOS 钥匙串，请检查访问权限（{code}）", "Cannot access macOS Keychain. Check access permissions ({code}).";)
    }

    pub(super) fn save(key: &str, password: &str) -> Result<(), String> {
        set_generic_password(SERVICE, key, password.as_bytes()).map_err(failure)
    }

    pub(super) fn load(key: &str) -> Result<String, String> {
        match get_generic_password(SERVICE, key) {
            Ok(data) => String::from_utf8(data).map_err(|_| super::missing()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Err(super::missing()),
            Err(e) => Err(failure(e)),
        }
    }

    pub(super) fn delete(key: &str) -> Result<(), String> {
        match delete_generic_password(SERVICE, key) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(failure(e)),
        }
    }
}

#[cfg(test)]
mod backend {
    use super::*;
    static MOCK: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

    pub(super) fn save(key: &str, password: &str) -> Result<(), String> {
        MOCK.lock().unwrap().insert(key.into(), password.into());
        Ok(())
    }
    pub(super) fn load(key: &str) -> Result<String, String> {
        MOCK.lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(super::missing)
    }
    pub(super) fn delete(key: &str) -> Result<(), String> {
        MOCK.lock().unwrap().remove(key);
        Ok(())
    }

    #[test]
    fn updates_only_restart_the_changed_mailbox() {
        let first = "test-revision@example.invalid";
        let second = "test-other@example.invalid";
        let unchanged = revision(second);
        assert!(super::load(first).is_err());
        super::save(first, "test-original").unwrap();
        let previous = revision(first);
        assert!(super::save(first, "bad\r\ninput").is_err());
        assert_eq!(super::load(first).unwrap(), "test-original");
        assert_eq!(revision(first), previous);
        super::save(first, "test-updated").unwrap();
        assert_ne!(revision(first), previous);
        assert_eq!(super::load(first).unwrap(), "test-updated");
        super::delete(first).unwrap();
        super::delete(first).unwrap();
        assert!(super::load(first).is_err());
        assert_eq!(revision(second), unchanged);
    }
}
