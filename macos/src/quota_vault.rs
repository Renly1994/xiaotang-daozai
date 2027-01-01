//! AI 额度凭据。钥匙串内同时保存服务与已验证的目标，配置文件只持有随机引用。
use super::{Account, Provider};

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry<T> {
    provider: T,
    source: T,
    key: T,
}

pub(super) fn valid_slot(slot: &str) -> bool {
    let id = slot.strip_prefix("script-").unwrap_or(slot);
    id.len() == 48 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn reconnect() -> String {
    crate::tr!(
        "找不到匹配此服务和地址的 API 凭据，请重新连接",
        "No API credential matches this service and address. Reconnect the account."
    )
    .into()
}

pub(super) fn save(slot: &str, provider: Provider, source: &str, key: &str) -> Result<(), String> {
    if !valid_slot(slot) || !provider.api_key() || key.trim().is_empty() {
        return Err(reconnect());
    }
    let entry = Entry {
        provider: provider.name(),
        source,
        key,
    };
    let bytes = serde_json::to_vec(&entry).map_err(|_| reconnect())?;
    backend::save(slot, &bytes)
}

pub(super) fn load(account: &Account) -> Result<String, String> {
    let slot = account
        .slot
        .as_deref()
        .filter(|id| valid_slot(id))
        .ok_or_else(reconnect)?;
    let bytes = backend::load(slot)?;
    let entry: Entry<String> = serde_json::from_slice(&bytes).map_err(|_| reconnect())?;
    // 比对原始字符串，避免 Path 对连续斜杠的归一化合并不同 URL 路径。
    if entry.provider != account.provider.name()
        || account.source.to_str() != Some(entry.source.as_str())
    {
        return Err(reconnect());
    }
    Ok(entry.key)
}

pub(super) fn delete(slot: &str) -> Result<(), String> {
    // 旧版本的其他引用没有对应的 macOS 钥匙串条目。
    if valid_slot(slot) {
        backend::delete(slot)
    } else {
        Ok(())
    }
}

#[cfg(all(target_os = "macos", not(test)))]
mod backend {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    const SERVICE: &str = "Daozai.AIQuota";
    const ITEM_NOT_FOUND: i32 = -25300; // errSecItemNotFound

    fn failure(error: security_framework::base::Error) -> String {
        let code = error.code();
        crate::tr!(
            "无法访问 macOS 钥匙串，请检查访问权限（{code}）",
            "Cannot access macOS Keychain. Check access permissions ({code}).";
        )
    }

    pub(super) fn save(slot: &str, bytes: &[u8]) -> Result<(), String> {
        set_generic_password(SERVICE, slot, bytes).map_err(failure)
    }

    pub(super) fn load(slot: &str) -> Result<Vec<u8>, String> {
        match get_generic_password(SERVICE, slot) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.code() == ITEM_NOT_FOUND => Err(super::reconnect()),
            Err(e) => Err(failure(e)),
        }
    }

    pub(super) fn delete(slot: &str) -> Result<(), String> {
        match delete_generic_password(SERVICE, slot) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(failure(e)),
        }
    }
}

#[cfg(all(not(target_os = "macos"), not(test)))]
mod backend {
    pub(super) fn save(_: &str, _: &[u8]) -> Result<(), String> {
        Err(super::reconnect())
    }
    pub(super) fn load(_: &str) -> Result<Vec<u8>, String> {
        Err(super::reconnect())
    }
    pub(super) fn delete(_: &str) -> Result<(), String> {
        Err(super::reconnect())
    }
}

#[cfg(test)]
mod backend {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
    };

    static ITEMS: LazyLock<Mutex<HashMap<String, Vec<u8>>>> = LazyLock::new(Default::default);

    pub(super) fn save(slot: &str, bytes: &[u8]) -> Result<(), String> {
        ITEMS.lock().unwrap().insert(slot.into(), bytes.to_vec());
        Ok(())
    }
    pub(super) fn load(slot: &str) -> Result<Vec<u8>, String> {
        ITEMS
            .lock()
            .unwrap()
            .get(slot)
            .cloned()
            .ok_or_else(super::reconnect)
    }
    pub(super) fn delete(slot: &str) -> Result<(), String> {
        ITEMS.lock().unwrap().remove(slot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        cleanup_pending, custom_credentials, fetch, journal_read, queue_cleanup, Config, Snapshot,
        Validated,
    };
    use super::*;

    #[test]
    fn changed_address_or_provider_never_sends_a_saved_key() {
        let slot = "a".repeat(48);
        let mut account = Account {
            id: "sample".into(),
            provider: Provider::NewApi,
            source: "https://relay.example/tenant/account".into(),
            alias: "测试".into(),
            slot: Some(slot.clone()),
            enabled: true,
            pinned: false,
        };
        save(
            &slot,
            account.provider,
            account.source.to_str().unwrap(),
            "fixture-secret",
        )
        .unwrap();
        assert_eq!(load(&account).unwrap(), "fixture-secret");
        let agent = ureq::AgentBuilder::new()
            .middleware(|_: ureq::Request, _: ureq::MiddlewareNext| {
                panic!("凭据不匹配时不应发送请求")
            })
            .build();
        account.provider = Provider::OneApi;
        assert!(fetch(&agent, &account).is_err());
        account.provider = Provider::NewApi;
        for url in [
            "https://other.example/tenant/account",
            "https://relay.example/tenant//account",
        ] {
            account.source = url.into();
            assert!(fetch(&agent, &account).is_err());
        }
        delete(&slot).unwrap();
        delete(&slot).unwrap();
    }

    #[test]
    fn rotation_and_removal_keep_only_the_committed_key_and_never_write_it_to_disk() {
        let _lock = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct Sandbox(std::path::PathBuf, Option<std::ffi::OsString>);
        impl Drop for Sandbox {
            fn drop(&mut self) {
                match &self.1 {
                    Some(path) => std::env::set_var("DAOZAI_DATA_DIR", path),
                    None => std::env::remove_var("DAOZAI_DATA_DIR"),
                }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("daozai-quota-vault-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let sandbox = Sandbox(dir, std::env::var_os("DAOZAI_DATA_DIR"));
        std::env::set_var("DAOZAI_DATA_DIR", &sandbox.0);
        let validate = |key: &str| {
            Validated {
            provider: Provider::RelayCustom,
            source: "https://relay.example".into(),
            alias: "模拟账号".into(),
            key: serde_json::json!({
                "script":"fixture-script", "api_key":key, "access_token":"fixture-token", "user_id":"42"
            }).to_string(),
            snapshot: Snapshot::default(),
        }.finish().unwrap()
        };

        let mut config = Config::default();
        let first = validate("fixture-key");
        let id = config.connect_api(&first, None).unwrap();
        config.save_checked().unwrap();
        cleanup_pending(&config).unwrap();
        let original = Config::load().accounts.remove(0);
        let form = custom_credentials(&original).unwrap();
        assert_eq!(form.user_id, "42");
        assert_eq!(form.script, "fixture-script");
        assert!(form.api_key.is_empty() && form.access_token.is_empty());

        // 模拟重连后未保存配置就退出。重启只应清理未提交的凭据。
        let abandoned = validate("fixture-key");
        assert_ne!(first.slot, abandoned.slot);
        config.connect_api(&abandoned, Some(&id)).unwrap();
        config = Config::load();
        cleanup_pending(&config).unwrap();
        assert!(backend::load(&abandoned.slot).is_err());
        assert!(load(&original).unwrap().contains("fixture-key"));

        let replacement = validate("fixture-new-key");
        config.connect_api(&replacement, Some(&id)).unwrap();
        config.save_checked().unwrap();
        for entry in std::fs::read_dir(&sandbox.0).unwrap() {
            let contents = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!contents.contains("fixture-"));
        }
        cleanup_pending(&config).unwrap();
        assert!(load(&original).is_err());
        let saved = config.accounts.remove(0);
        assert!(load(&saved).unwrap().contains("fixture-new-key"));
        queue_cleanup(&replacement.slot).unwrap();
        config.save_checked().unwrap();
        cleanup_pending(&config).unwrap();
        assert!(load(&saved).is_err());
        assert!(journal_read().unwrap().is_empty());
    }
}
