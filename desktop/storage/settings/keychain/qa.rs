//! This module and its environment variable do not exist in production.
//! Unit tests use an automatically cleaned per-process keychain. A UI test
//! may explicitly share a dedicated temporary directory across two launches.
use super::SecKeychain;
use core_foundation::base::{CFTypeRef, TCFType};
use security_framework::os::macos::keychain::CreateOptions;
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Mutex, OnceLock},
};
use tempfile::TempDir;

unsafe extern "C" {
    fn SecKeychainDelete(chain: CFTypeRef) -> i32;
    #[cfg(test)]
    fn SecKeychainLock(chain: CFTypeRef) -> i32;
}

static TEMP: Mutex<Option<(SecKeychain, TempDir)>> = Mutex::new(None);

extern "C" fn cleanup() {
    if let Ok(mut temp) = TEMP.lock()
        && let Some((chain, _dir)) = temp.take()
    {
        // SAFETY: the object is retained here, and was created by this process.
        unsafe {
            SecKeychainDelete(chain.as_CFTypeRef());
        }
    }
}

// Synthetic test credentials only.
const TEST_PASSWORD: &str = "search-agent-isolated-test";

fn init() -> Option<SecKeychain> {
    let root = env::temp_dir().canonicalize().ok()?;
    let mut owned = None;
    let dir = if let Some(path) = env::var_os("SEARCH_AGENT_QA_KEYCHAIN_DIR") {
        let path = PathBuf::from(path);
        let meta = fs::symlink_metadata(&path).ok()?;
        let path = path.canonicalize().ok()?;
        if !meta.is_dir() || meta.mode() & 0o077 != 0 || path == root || !path.starts_with(&root) {
            return None;
        }
        path
    } else {
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix("search-agent-keychain-")
            .tempdir_in(&root)
            .ok()?;
        let path = temp.path().to_owned();
        owned = Some(temp);
        path
    };
    let file = dir.join("search-agent.keychain");
    let mut chain = if owned.is_none()
        && (file.try_exists().ok()? || file.with_extension("keychain-db").try_exists().ok()?)
    {
        for candidate in [file.clone(), file.with_extension("keychain-db")] {
            crate::storage::files::safe(&candidate).ok()?;
        }
        SecKeychain::open(&file).ok()?
    } else {
        CreateOptions::new()
            .password(TEST_PASSWORD)
            .create(&file)
            .ok()?
    };
    if let Some(temp) = owned {
        *TEMP.lock().ok()? = Some((chain.clone(), temp));
        // SAFETY: the function accesses only static storage and never unwinds.
        if unsafe { libc::atexit(cleanup) } != 0 {
            cleanup();
            return None;
        }
    }
    chain.unlock(Some(TEST_PASSWORD)).ok()?;
    Some(chain)
}

pub(super) fn keychain() -> Option<SecKeychain> {
    static CHAIN: OnceLock<Option<SecKeychain>> = OnceLock::new();
    CHAIN.get_or_init(init).clone()
}

#[test]
fn locked_temporary_keychain_never_falls_back_to_plaintext() {
    use crate::storage::Store;
    use serde_json::json;
    let _quiet = SecKeychain::disable_user_interaction().unwrap();
    let mut chain = keychain().expect("temporary keychain creation failed");
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("data"), dir.path().join("backups"));
    let path = store.root().join("agent-settings.json");
    let secret = format!(
        "generated-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    );
    store.save_settings(&json!({"apiKey":secret})).unwrap();
    let original = fs::read(&path).unwrap();
    let file = dir.path().join("import.json");
    fs::write(
        &file,
        json!({"baseUrl":"https://example.invalid","model":"test","apiKey":secret}).to_string(),
    )
    .unwrap();
    let (_, apply) = Store::prepare_api_import(&file).unwrap();
    // SAFETY: this is the explicit, retained temporary keychain, never NULL.
    assert_eq!(unsafe { SecKeychainLock(chain.as_CFTypeRef()) }, 0);
    let denied = store
        .save_settings(&json!({"apiKey":format!("{secret}-new")}))
        .unwrap_err();
    assert!(denied.contains("钥匙串") && !denied.contains(&secret));
    assert!(apply(&store).is_err());
    assert!(store.settings().unwrap()["apiKey"] == "");
    assert!(
        store.public_settings().unwrap()["keyWarning"]
            .as_str()
            .unwrap()
            .contains("重新填写")
    );
    assert!(fs::read(path).unwrap() == original);
    let legacy = Store::new(dir.path().join("legacy"), dir.path().join("snapshots"));
    fs::create_dir(legacy.root()).unwrap();
    let legacy_file = legacy.root().join("agent-settings.json");
    let original = fs::read(file).unwrap();
    fs::write(&legacy_file, &original).unwrap();
    assert!(legacy.migrate().is_err());
    assert!(legacy.backup().is_err());
    assert!(!legacy.backups().exists());
    assert!(fs::read(legacy_file).unwrap() == original);
    chain.unlock(Some(TEST_PASSWORD)).unwrap();
    assert!(store.settings().unwrap()["apiKey"] == secret);
}
