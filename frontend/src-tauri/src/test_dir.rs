//! Temp folders for tests. The app keeps the last database it opened open (`app_db::get_or_init_engine`), and
//! Windows cannot delete an open file, so a plain `TempDir` holding that database was left behind on every run.

use std::{ops::Deref, path::Path};

/// A `tempfile::TempDir` that closes the cached database inside it before it is deleted.
pub struct TestDir(tempfile::TempDir);

/// Like `tempfile::tempdir()`.
pub fn tempdir() -> std::io::Result<TestDir> {
    tempfile::tempdir().map(TestDir)
}

impl TestDir {
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Deref for TestDir {
    type Target = tempfile::TempDir;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TestDir {
    // Runs before the field is dropped, so the folder is deleted with its database already closed.
    fn drop(&mut self) {
        crate::app_db::release_engine_under(self.0.path());
    }
}

/// Cancels every transfer of `state` and waits (at most 60 s) until the threads that hold it are gone (transfer
/// threads, which open the database until they end): `Arc::strong_count(state)` back to `own_refs`, the references
/// the test itself holds. Call it before the folder holding the database is deleted. The cancel is repeated: a
/// transfer still connecting writes its own status over a cancel (and may then retry).
pub fn stop_transfers(state: &std::sync::Arc<crate::state::AppState>, own_refs: usize) {
    let observer: std::sync::Arc<dyn crate::transfer::TransferObserver> =
        std::sync::Arc::new(crate::transfer::MockTransferObserver::new());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        crate::transfer::bulk_action(std::sync::Arc::clone(&observer), std::sync::Arc::clone(state), "cancelAll", None);
        for _ in 0..10 {
            if std::sync::Arc::strong_count(state) <= own_refs {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Removes a test's connections when it ends: each login saves a password in the system's store, and Windows takes no
/// more once a few hundred are in it, from any program. Declare it after the folder that holds the database.
pub struct ForgetProfiles(pub std::path::PathBuf);

impl Drop for ForgetProfiles {
    fn drop(&mut self) {
        for profile in crate::app_db::list_profiles(&self.0).unwrap_or_default() {
            crate::ssh::delete_profile(&self.0, &profile.id);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_temp_dir_holding_the_cached_database_is_deleted() {
        let dir = super::tempdir().unwrap();
        crate::app_db::init(&dir.path().join("t.sqlite")).unwrap();
        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists(), "{} is left behind", path.display());
    }

    #[test]
    fn a_test_s_connections_take_their_passwords_with_them() {
        let dir = super::tempdir().unwrap();
        let db = dir.path().join("t.sqlite");
        crate::app_db::init(&db).unwrap();
        let input: crate::models::ProfileInput = serde_json::from_value(serde_json::json!({
            "name": "n", "host": "127.0.0.1", "port": 22, "username": "user", "authKind": "password", "defaultRemotePath": "/",
        }))
        .unwrap();
        let saved = crate::ssh::save_profile(&db, &input, Some(secrecy::SecretString::from("pass".to_string())), None, None);
        let id = saved.data.expect("saved").id;
        assert!(crate::ssh::load_profile_secret(&id).unwrap().0.is_some());
        drop(super::ForgetProfiles(db));
        assert!(crate::ssh::load_profile_secret(&id).unwrap().0.is_none());
    }
}
