use std::{
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use crossbeam_channel::{bounded, Receiver, Sender};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use uuid::Uuid;

use crate::models::{
    DeleteJobStatus, DesktopSettings, ProfileInput, ProfileRecord, TransferListItem,
    TransferSettings,
};

pub(crate) const DESKTOP_SETTINGS_KEY: &str = "desktop_settings";

pub struct DbEngine {
    pub db_path: PathBuf,
    pub writer: Mutex<Connection>,
    pub read_tx: Sender<Connection>,
    pub read_rx: Receiver<Connection>,
}

impl DbEngine {
    pub fn new(db_path: &Path) -> Result<Self, String> {
        let writer = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| e.to_string())?;

        writer
            .execute_batch(
                r#"
                PRAGMA journal_mode = WAL;
                PRAGMA synchronous = NORMAL;
                PRAGMA foreign_keys = ON;
                PRAGMA temp_store = MEMORY;
                PRAGMA mmap_size = 268435456;
                PRAGMA cache_size = -16384;
                PRAGMA busy_timeout = 5000;
                "#,
            )
            .map_err(|e| e.to_string())?;

        let (read_tx, read_rx) = bounded::<Connection>(4);
        for _ in 0..4 {
            let read_conn = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI,
            )
            .map_err(|e| e.to_string())?;

            read_conn
                .execute_batch(
                    r#"
                    PRAGMA query_only = ON;
                    PRAGMA temp_store = MEMORY;
                    PRAGMA mmap_size = 268435456;
                    PRAGMA cache_size = -8192;
                    PRAGMA busy_timeout = 3000;
                    "#,
                )
                .map_err(|e| e.to_string())?;
            let _ = read_tx.send(read_conn);
        }

        Ok(Self {
            db_path: db_path.to_path_buf(),
            writer: Mutex::new(writer),
            read_tx,
            read_rx,
        })
    }
}

pub struct ReadConnGuard {
    conn: Option<Connection>,
    read_tx: Sender<Connection>,
}

impl Deref for ReadConnGuard {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("Connection must be present")
    }
}

impl Drop for ReadConnGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = self.read_tx.send(conn);
        }
    }
}

static DB_ENGINE: Mutex<Option<Arc<DbEngine>>> = Mutex::new(None);

pub fn get_or_init_engine(db_path: &Path) -> Result<Arc<DbEngine>, String> {
    let mut guard = DB_ENGINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(ref engine) = *guard {
        if engine.db_path == db_path {
            return Ok(Arc::clone(engine));
        }
    }

    let engine = DbEngine::new(db_path)?;
    let arc = Arc::new(engine);
    *guard = Some(Arc::clone(&arc));
    Ok(arc)
}

/// Drops the cached engine when its database is under `dir`; its connections close once no call holds them.
/// For tests (`test_dir`): Windows cannot delete a temp folder whose database is still open.
#[allow(dead_code)] // the binary compiles this outside its tests too
pub fn release_engine_under(dir: &Path) {
    let mut guard = DB_ENGINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.as_ref().is_some_and(|engine| engine.db_path.starts_with(dir)) {
        *guard = None;
    }
}

pub struct DbGuard {
    guard: MutexGuard<'static, Connection>,
    _engine: Arc<DbEngine>,
}

impl Deref for DbGuard {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for DbGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

pub fn open_conn(db_path: &Path) -> Result<DbGuard, String> {
    let engine = get_or_init_engine(db_path)?;
    let guard = engine.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: `_engine` is stored in `DbGuard` and dropped AFTER `guard`, guaranteeing
    // the referenced `Connection` in `Mutex<Connection>` remains pinned and valid.
    let static_guard: MutexGuard<'static, Connection> = unsafe { std::mem::transmute(guard) };
    Ok(DbGuard {
        guard: static_guard,
        _engine: engine,
    })
}

pub fn with_conn<F, R>(db_path: &Path, f: F) -> Result<R, String>
where
    F: FnOnce(&mut Connection) -> Result<R, String>,
{
    with_write_conn(db_path, f)
}

pub fn with_write_conn<F, R>(db_path: &Path, f: F) -> Result<R, String>
where
    F: FnOnce(&mut Connection) -> Result<R, String>,
{
    let engine = get_or_init_engine(db_path)?;
    let mut guard = engine.writer.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

pub fn with_read_conn<F, R>(db_path: &Path, f: F) -> Result<R, String>
where
    F: FnOnce(&Connection) -> Result<R, String>,
{
    let engine = get_or_init_engine(db_path)?;
    match engine.read_rx.recv_timeout(Duration::from_millis(50)) {
        Ok(conn) => {
            let guard = ReadConnGuard {
                conn: Some(conn),
                read_tx: engine.read_tx.clone(),
            };
            f(&guard)
        }
        Err(_) => {
            let transient = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI,
            )
            .map_err(|e| e.to_string())?;

            transient
                .execute_batch(
                    r#"
                    PRAGMA query_only = ON;
                    PRAGMA temp_store = MEMORY;
                    PRAGMA mmap_size = 268435456;
                    PRAGMA cache_size = -8192;
                    PRAGMA busy_timeout = 3000;
                    "#,
                )
                .map_err(|e| e.to_string())?;
            f(&transient)
        }
    }
}

pub fn ensure_optional_column(conn: &Connection, table: &str, column_sql: &str) -> Result<(), String> {
    let statement = format!("ALTER TABLE {table} ADD COLUMN {column_sql}");
    match conn.execute(&statement, []) {
        Ok(_) => Ok(()),
        Err(err) => {
            let message = err.to_string();
            if message.contains("duplicate column name") {
                Ok(())
            } else {
                Err(message)
            }
        }
    }
}

/// The database the app uses, for the command line and the MCP server when the app is not running (`main.rs`
/// `app_data_dir` decides for the app): the folder of `FIRESEND_DATA_DIR`, a portable copy's `data` next to the program,
/// else the app data folder. `old_cli`: where the command line kept its own up to 0.3.1, used while the app has none.
pub fn app_db_path(custom_dir: Option<&str>, exe_dir: Option<&Path>, app_data: &Path, old_cli: &Path) -> PathBuf {
    let in_app_data = app_data.join(DB_FILE);
    if let Some(dir) = custom_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
        Path::new(dir).join(DB_FILE)
    } else if let Some(portable) = exe_dir.map(|dir| dir.join("data")).filter(|data| data.is_dir()) {
        portable.join(DB_FILE)
    } else if !in_app_data.exists() && old_cli.join(DB_FILE).exists() {
        old_cli.join(DB_FILE)
    } else {
        in_app_data
    }
}

pub const DB_FILE: &str = "firesend-desktop.sqlite";
/// `identifier` in tauri.conf.json, the name of the app data folder.
pub const APP_ID: &str = "com.firesend.desktop";

/// The app data folder (profiles, host and user names, paths, logs). Linux: created 0700, or an existing folder we
/// own tightened to 0700; a folder owned by another user is never changed: a warning is printed and the app goes
/// on (it may then fail to open the database, with SQLite's own error). Elsewhere: `create_dir_all` as before.
pub fn ensure_private_data_dir(dir: &Path) {
    #[cfg(target_os = "linux")]
    {
        if let Err(warning) = tighten_data_dir(dir) {
            eprintln!("[DATA_DIR] {warning}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = std::fs::create_dir_all(dir);
}

#[cfg(target_os = "linux")]
fn tighten_data_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if let Some(parent) = dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(format!("Cannot create the app data folder '{}': {e}", dir.display()));
        }
        _ => {}
    }
    let meta = std::fs::metadata(dir).map_err(|e| format!("Cannot read the app data folder '{}': {e}", dir.display()))?;
    let euid = current_euid();
    if meta.uid() != euid {
        return Err(format!(
            "The app data folder '{}' is owned by uid {}, not by this user (uid {euid}); its permissions are left as they are",
            dir.display(),
            meta.uid()
        ));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Cannot make the app data folder '{}' private: {e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn current_euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Linux: a file we own (a database, its -wal/-shm, a log) is tightened to 0600. Links and files of other users are
/// left alone. No-op elsewhere.
pub fn make_private_file(path: &Path) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.is_file() && meta.uid() == current_euid() && meta.mode() & 0o077 != 0 {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
}

/// Linux: a new database file is created 0600 before SQLite opens it (SQLite gives -wal, -shm and -journal the
/// main file's mode), and existing ones we own are tightened. No-op elsewhere.
fn make_db_files_private(db_path: &Path) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(db_path);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = db_path.as_os_str().to_os_string();
            name.push(suffix);
            make_private_file(Path::new(&name));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = db_path;
}

pub fn init(db_path: &Path) -> Result<(), String> {
    make_db_files_private(db_path);
    let conn = open_conn(db_path)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS profiles (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          host TEXT NOT NULL,
          port INTEGER NOT NULL,
          username TEXT NOT NULL,
          auth_kind TEXT NOT NULL,
          default_remote_path TEXT NOT NULL,
          allow_remote_exec INTEGER NOT NULL DEFAULT 0,
          compression TEXT,
          transfer_settings_json TEXT NOT NULL DEFAULT '{}',
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          protocol TEXT,
          proxy_jump TEXT,
          identity_file TEXT,
          folder_id TEXT
        );

        CREATE TABLE IF NOT EXISTS bookmarks (
          id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          name TEXT NOT NULL,
          remote_path TEXT NOT NULL,
          created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS host_keys (
          host TEXT NOT NULL,
          key_type TEXT NOT NULL DEFAULT '',
          fingerprint TEXT NOT NULL,
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (host, key_type)
        );

        CREATE TABLE IF NOT EXISTS settings (
          key TEXT PRIMARY KEY,
          value_json TEXT NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS transfer_queue (
          id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          direction TEXT NOT NULL,
          name TEXT NOT NULL,
          local_path TEXT,
          remote_path TEXT NOT NULL,
          remote_source_path TEXT,
          source_profile_id TEXT,
          batch_id TEXT,
          batch_name TEXT,
          batch_kind TEXT,
          relative_path TEXT,
          status TEXT NOT NULL,
          size INTEGER NOT NULL DEFAULT 0,
          done INTEGER NOT NULL DEFAULT 0,
          speed INTEGER NOT NULL DEFAULT 0,
          eta_secs INTEGER,
          completed_at INTEGER,
          duration_ms INTEGER,
          indeterminate INTEGER NOT NULL DEFAULT 0,
          session_label TEXT,
          resume_capable INTEGER NOT NULL DEFAULT 1,
          error TEXT,
          attempts INTEGER NOT NULL DEFAULT 0,
          started_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS transfer_attempts (
          id TEXT PRIMARY KEY,
          transfer_id TEXT NOT NULL,
          attempt_number INTEGER NOT NULL,
          state TEXT NOT NULL,
          error TEXT,
          created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS transfer_resume (
          transfer_id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          direction TEXT NOT NULL,
          final_local_path TEXT,
          final_remote_path TEXT NOT NULL,
          local_temp_path TEXT,
          remote_temp_path TEXT,
          bytes_completed INTEGER NOT NULL DEFAULT 0,
          total_size INTEGER NOT NULL DEFAULT 0,
          last_verified_remote_size INTEGER NOT NULL DEFAULT 0,
          hash_mode TEXT,
          attempt_count INTEGER NOT NULL DEFAULT 0,
          last_error TEXT,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS history (
          id TEXT PRIMARY KEY,
          profile_id TEXT,
          action TEXT NOT NULL,
          subject TEXT NOT NULL,
          created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS snapshots (
          id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          name TEXT NOT NULL,
          items_json TEXT NOT NULL,
          created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sent_files (
          server TEXT NOT NULL,
          path TEXT NOT NULL,
          size INTEGER NOT NULL,
          tag TEXT,
          server_time INTEGER,
          local_time INTEGER NOT NULL,
          PRIMARY KEY (server, path)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS auto_sync (
          id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          local_path TEXT NOT NULL,
          remote_path TEXT NOT NULL,
          mirror_deletions INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS no_commands (server TEXT PRIMARY KEY);

        CREATE TABLE IF NOT EXISTS delete_jobs (
          id TEXT PRIMARY KEY,
          profile_id TEXT NOT NULL,
          status TEXT NOT NULL,
          root_paths_json TEXT NOT NULL,
          total_items INTEGER NOT NULL DEFAULT 0,
          discovered_files INTEGER NOT NULL DEFAULT 0,
          discovered_dirs INTEGER NOT NULL DEFAULT 0,
          deleted_files INTEGER NOT NULL DEFAULT 0,
          deleted_dirs INTEGER NOT NULL DEFAULT 0,
          failed_items INTEGER NOT NULL DEFAULT 0,
          started_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          completed_at INTEGER,
          error TEXT,
          errors_json TEXT NOT NULL DEFAULT '[]'
        );

        CREATE TABLE IF NOT EXISTS activity_log (
          id TEXT PRIMARY KEY,
          category TEXT NOT NULL,
          action TEXT NOT NULL,
          subject TEXT NOT NULL,
          details TEXT,
          profile_id TEXT,
          status TEXT NOT NULL DEFAULT 'info',
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_activity_log_created_at ON activity_log(created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_activity_log_category ON activity_log(category);
        CREATE INDEX IF NOT EXISTS idx_activity_log_profile ON activity_log(profile_id);
        "#,
    )
    .map_err(|e| e.to_string())?;

    ensure_optional_column(&conn, "transfer_queue", "batch_id TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "batch_name TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "batch_kind TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "relative_path TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "eta_secs INTEGER")?;
    ensure_optional_column(&conn, "transfer_queue", "completed_at INTEGER")?;
    ensure_optional_column(&conn, "transfer_queue", "duration_ms INTEGER")?;
    ensure_optional_column(&conn, "transfer_queue", "indeterminate INTEGER NOT NULL DEFAULT 0")?;
    ensure_optional_column(&conn, "transfer_queue", "session_label TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "resume_capable INTEGER NOT NULL DEFAULT 1")?;
    ensure_optional_column(&conn, "transfer_queue", "remote_source_path TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "source_profile_id TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "mcp_local_roots TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "upload_conflict_policy TEXT")?;
    ensure_optional_column(&conn, "transfer_queue", "keep_mtime INTEGER NOT NULL DEFAULT 0")?;
    // When work on it began; `started_at` is the time it was put into the queue, which also gives the order.
    ensure_optional_column(&conn, "transfer_queue", "run_started_at INTEGER")?;
    ensure_optional_column(&conn, "delete_jobs", "errors_json TEXT NOT NULL DEFAULT '[]'")?;
    ensure_optional_column(&conn, "transfer_resume", "source_size INTEGER")?;
    ensure_optional_column(&conn, "transfer_resume", "source_mtime_ms INTEGER")?;
    ensure_optional_column(&conn, "profiles", "compression TEXT")?;
    ensure_optional_column(&conn, "profiles", "protocol TEXT")?;
    ensure_optional_column(&conn, "profiles", "proxy_jump TEXT")?;
    ensure_optional_column(&conn, "profiles", "identity_file TEXT")?;
    ensure_optional_column(&conn, "profiles", "folder_id TEXT REFERENCES profile_folders(id) ON DELETE SET NULL")?;

    // Replaces the index on status alone, which made every claim read and sort the whole queue.
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_transfer_queue_status_started ON transfer_queue(status, started_at)", []);
    // Every status change rewrites every index, so the ones no query needs go: `updated` is the start of the pagination index.
    let _ = conn.execute_batch(
        "DROP INDEX IF EXISTS idx_transfer_queue_status;
         DROP INDEX IF EXISTS idx_transfer_queue_updated;
         DROP INDEX IF EXISTS idx_transfer_queue_status_updated;",
    );
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_transfer_queue_profile ON transfer_queue(profile_id)", []);
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_transfer_queue_batch ON transfer_queue(batch_id)", []);
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_transfers_pagination ON transfer_queue(updated_at DESC, started_at DESC, id DESC)", []);
    // The finished ones by time, without the waiting ones between them. The queries name it: SQLite does not choose it by itself.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_transfer_queue_finished ON transfer_queue(updated_at DESC, started_at DESC, id DESC)
         WHERE status IN ('completed', 'skipped')",
        [],
    )
    .map_err(|e| e.to_string())?;
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_transfer_resume_prof ON transfer_resume(profile_id)", []);

    migrate_host_keys_key_type(&conn)?;
    migrate_host_key_dates_and_history(&conn)?;
    migrate_legacy_plaintext_secrets(&conn)?;
    migrate_legacy_ssh2_profiles(&conn)?;
    crate::profile_tree::migrate_profile_folders_and_tags(&conn)?;
    migrate_sha256_off_to_app_setting(&conn)?;

    Ok(())
}

// Only the single-instance GUI owns recovery; the CLI and MCP open the same database.
pub fn recover_interrupted_transfers(db_path: &Path) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    // Up to round 52 a folder scan on Windows stored "/folder\file"; since round 53 such a path is refused as a name.
    #[cfg(windows)]
    conn.execute(
        "UPDATE transfer_queue SET remote_path = replace(remote_path, '\\', '/')
         WHERE direction = 'down' AND instr(remote_path, '\\') > 0
           AND status IN ('queued', 'paused', 'running', 'connecting', 'finalizing', 'retry_wait')",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE transfer_queue
         SET status = CASE WHEN profile_id GLOB 'adhoc_*' THEN 'cancelled' ELSE 'paused' END,
             error = CASE WHEN profile_id GLOB 'adhoc_*' THEN 'Cancelled due to application restart'
                          ELSE COALESCE(error, 'Recovered after app restart. Resume to continue.') END,
             speed = 0, eta_secs = NULL, updated_at = ?1
         WHERE status IN ('running', 'connecting', 'finalizing', 'retry_wait')
            OR (status = 'queued' AND profile_id GLOB 'adhoc_*')",
        params![chrono::Utc::now().timestamp_millis()],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn migrate_legacy_plaintext_secrets(conn: &Connection) -> Result<(), String> {
    migrate_legacy_plaintext_secrets_inner(conn, |id, pwd, pk, pp| {
        crate::ssh::save_and_verify_profile_secret(id, pwd, pk, pp)
    })
}

pub fn migrate_legacy_plaintext_secrets_inner<F>(
    conn: &Connection,
    mut store_and_verify_fn: F,
) -> Result<(), String>
where
    F: FnMut(&str, Option<&secrecy::SecretString>, Option<&secrecy::SecretString>, Option<&secrecy::SecretString>) -> Result<(), String>,
{
    let mut stmt = conn
        .prepare("PRAGMA table_info(profiles)")
        .map_err(|e| e.to_string())?;

    let column_names: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();

    let has_password = column_names.iter().any(|c| c == "password");
    let has_private_key = column_names.iter().any(|c| c == "private_key");
    let has_passphrase = column_names.iter().any(|c| c == "passphrase");
    let secret_columns: Vec<&str> = ["secret", "secret_json"].into_iter().filter(|name| column_names.iter().any(|c| c == name)).collect();
    let has_secret = !secret_columns.is_empty();

    if !has_password && !has_private_key && !has_passphrase && !has_secret {
        return Ok(());
    }

    let mut select_cols = vec!["id".to_string()];
    if has_password { select_cols.push("password".to_string()); } else { select_cols.push("NULL as password".to_string()); }
    if has_private_key { select_cols.push("private_key".to_string()); } else { select_cols.push("NULL as private_key".to_string()); }
    if has_passphrase { select_cols.push("passphrase".to_string()); } else { select_cols.push("NULL as passphrase".to_string()); }
    select_cols.extend(secret_columns.iter().map(ToString::to_string));

    let query = format!("SELECT {} FROM profiles", select_cols.join(", "));
    let mut query_stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

    struct LegacyRow {
        id: String,
        password: Option<String>,
        private_key: Option<String>,
        passphrase: Option<String>,
        secrets: Vec<String>,
    }

    let rows: Vec<LegacyRow> = query_stmt
        .query_map([], |row| {
            Ok(LegacyRow {
                id: row.get(0)?,
                password: row.get(1)?,
                private_key: row.get(2)?,
                passphrase: row.get(3)?,
                secrets: (0..secret_columns.len()).filter_map(|n| row.get::<_, Option<String>>(4 + n).transpose()).collect::<Result<_, _>>()?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();

    let mut migrated_any = false;

    for row in rows {
        let mut password = row.password.filter(|s| !s.trim().is_empty());
        let mut private_key = row.private_key.filter(|s| !s.trim().is_empty());
        let mut passphrase = row.passphrase.filter(|s| !s.trim().is_empty());

        for secret_raw in row.secrets.into_iter().filter(|s| !s.trim().is_empty()) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&secret_raw) {
                if let Some(p) = val.get("password").and_then(|v| v.as_str()) {
                    if password.is_none() && !p.trim().is_empty() {
                        password = Some(p.to_string());
                    }
                }
                if let Some(k) = val.get("private_key").and_then(|v| v.as_str()) {
                    if private_key.is_none() && !k.trim().is_empty() {
                        private_key = Some(k.to_string());
                    }
                }
                if let Some(pp) = val.get("passphrase").and_then(|v| v.as_str()) {
                    if passphrase.is_none() && !pp.trim().is_empty() {
                        passphrase = Some(pp.to_string());
                    }
                }
            } else if password.is_none() && private_key.is_none() {
                if secret_raw.contains("BEGIN ") && secret_raw.contains("PRIVATE KEY") {
                    private_key = Some(secret_raw);
                } else {
                    password = Some(secret_raw);
                }
            }
        }

        if password.is_some() || private_key.is_some() || passphrase.is_some() {
            let sec_pwd = password.map(secrecy::SecretString::from);
            let sec_pk = private_key.map(secrecy::SecretString::from);
            let sec_pp = passphrase.map(secrecy::SecretString::from);
            // ORDERING & INTEGRITY SAFETY: Save to OS Keyring -> Read back -> Verify match.
            // ONLY IF verification succeeds without error or mismatch, clear SQLite columns!
            match store_and_verify_fn(
                &row.id,
                sec_pwd.as_ref(),
                sec_pk.as_ref(),
                sec_pp.as_ref(),
            ) {
                Ok(()) => {
                    let mut update_parts = Vec::new();
                    if has_password { update_parts.push("password = NULL"); }
                    if has_private_key { update_parts.push("private_key = NULL"); }
                    if has_passphrase { update_parts.push("passphrase = NULL"); }
                    let cleared: Vec<String> = secret_columns.iter().map(|name| format!("{name} = NULL")).collect();
                    update_parts.extend(cleared.iter().map(String::as_str));
                    if !update_parts.is_empty() {
                        let update_sql = format!(
                            "UPDATE profiles SET {} WHERE id = ?1",
                            update_parts.join(", ")
                        );
                        let _ = conn.execute(&update_sql, rusqlite::params![row.id]);
                    }
                    migrated_any = true;
                }
                Err(err) => {
                    eprintln!(
                        "Warning: Failed to migrate and verify secrets for profile {} to OS keyring: {}. Retaining SQLite copy intact.",
                        row.id, err
                    );
                }
            }
        }
    }

    if migrated_any {
        // Force WAL checkpoint and VACUUM so no plaintext bytes linger in WAL or freed DB pages
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
    }

    Ok(())
}

/// `PRAGMA user_version` from which a saved SHA-256 choice is the user's (spec 189: "Use the app setting / Always /
/// Never"). Every build before round 41 left 2 (or 0 on a database `profile_tree` never ran on).
pub(crate) const SCHEMA_SHA256_CHOICE: i64 = 3;

/// d13: before spec 189 the connection form could only save SHA-256 on or off, and off was what an untouched form
/// saved; after it, off means "Never". The two are told apart by the schema version only: once, on a database below
/// `SCHEMA_SHA256_CHOICE`, every profile whose `integrityVerifySha256` is false loses the key (= follow the app
/// setting), in the same transaction that sets the version, so a profile saved afterwards is never touched.
fn migrate_sha256_off_to_app_setting(conn: &Connection) -> Result<(), String> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if version >= SCHEMA_SHA256_CHOICE {
        return Ok(());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let rows: Vec<(String, String)> = {
        let mut stmt = tx.prepare("SELECT id, transfer_settings_json FROM profiles").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    let mut changed = 0;
    for (id, json) in rows {
        let Ok(serde_json::Value::Object(mut settings)) = serde_json::from_str::<serde_json::Value>(&json) else {
            continue;
        };
        if settings.get("integrityVerifySha256") == Some(&serde_json::Value::Bool(false)) {
            settings.remove("integrityVerifySha256");
            let json = serde_json::Value::Object(settings).to_string();
            tx.execute("UPDATE profiles SET transfer_settings_json = ?1 WHERE id = ?2", params![json, id])
                .map_err(|e| e.to_string())?;
            changed += 1;
        }
    }
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_SHA256_CHOICE};")).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    if changed > 0 {
        eprintln!("[MIGRATION] {changed} profile(s) saved before spec 189 with SHA-256 off now follow the app setting");
    }
    Ok(())
}

fn migrate_legacy_ssh2_profiles(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(profiles)")
        .map_err(|e| e.to_string())?;
    let has_protocol: bool = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .any(|c| c == "protocol");

    if !has_protocol {
        return Ok(());
    }

    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM profiles WHERE LOWER(protocol) IN ('ssh2', 'sftp-legacy')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    if count > 0 {
        eprintln!(
            "[MIGRATION] Found {} profile(s) with legacy protocol override ('ssh2'/'sftp-legacy'); auto-migrating to 'sftp'",
            count
        );
        conn.execute(
            "UPDATE profiles SET protocol = 'sftp' WHERE LOWER(protocol) IN ('ssh2', 'sftp-legacy')",
            [],
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(())
}

pub fn upsert_delete_job(db_path: &Path, job: &DeleteJobStatus) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    let root_paths_json = serde_json::to_string(&job.root_paths).map_err(|e| e.to_string())?;
    let errors_json = serde_json::to_string(&job.errors).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO delete_jobs (
            id, profile_id, status, root_paths_json, total_items, discovered_files, discovered_dirs,
            deleted_files, deleted_dirs, failed_items, started_at, updated_at, completed_at, error, errors_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(id) DO UPDATE SET
            status = excluded.status,
            root_paths_json = excluded.root_paths_json,
            total_items = excluded.total_items,
            discovered_files = excluded.discovered_files,
            discovered_dirs = excluded.discovered_dirs,
            deleted_files = excluded.deleted_files,
            deleted_dirs = excluded.deleted_dirs,
            failed_items = excluded.failed_items,
            updated_at = excluded.updated_at,
            completed_at = excluded.completed_at,
            error = excluded.error,
            errors_json = excluded.errors_json",
        params![
            job.id,
            job.profile_id,
            job.status,
            root_paths_json,
            job.total_items as i64,
            job.discovered_files as i64,
            job.discovered_dirs as i64,
            job.deleted_files as i64,
            job.deleted_dirs as i64,
            job.failed_items as i64,
            job.started_at,
            job.updated_at,
            job.completed_at,
            job.error,
            errors_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_delete_job(db_path: &Path, job_id: &str) -> Result<Option<DeleteJobStatus>, String> {
    let conn = open_conn(db_path)?;
    conn.query_row(
        "SELECT id, profile_id, status, root_paths_json, total_items, discovered_files,
                discovered_dirs, deleted_files, deleted_dirs, failed_items, started_at,
                updated_at, completed_at, error, errors_json
         FROM delete_jobs
         WHERE id = ?1",
        params![job_id],
        |row| {
            let root_paths_json: String = row.get(3)?;
            let root_paths = serde_json::from_str::<Vec<String>>(&root_paths_json)
                .unwrap_or_default();
            let errors_json: String = row.get(14)?;
            let errors = serde_json::from_str(&errors_json).unwrap_or_default();
            Ok(DeleteJobStatus {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                status: row.get(2)?,
                root_count: root_paths.len() as u64,
                root_paths,
                total_items: row.get::<_, i64>(4)? as u64,
                discovered_files: row.get::<_, i64>(5)? as u64,
                discovered_dirs: row.get::<_, i64>(6)? as u64,
                deleted_files: row.get::<_, i64>(7)? as u64,
                deleted_dirs: row.get::<_, i64>(8)? as u64,
                failed_items: row.get::<_, i64>(9)? as u64,
                started_at: row.get(10)?,
                updated_at: row.get(11)?,
                completed_at: row.get(12)?,
                error: row.get(13)?,
                errors,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn history_list(
    db_path: &Path,
    profile_id: &Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    action_filter: Option<&str>,
) -> Result<Vec<crate::models::HistoryRecord>, String> {
    let conn = open_conn(db_path)?;
    let limit = limit.unwrap_or(200).clamp(1, 1000);
    let offset = offset.unwrap_or(0).max(0);
    let profile = profile_id.as_deref();
    let action = action_filter.map(|v| v.to_string());

    let mut stmt = conn
        .prepare(
            "SELECT id, profile_id, action, subject, created_at
             FROM history
             WHERE (?1 IS NULL OR profile_id = ?1)
               AND (?2 IS NULL OR action = ?2)
             ORDER BY created_at DESC
             LIMIT ?3 OFFSET ?4",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(
            rusqlite::params![profile, action.as_deref(), limit, offset],
            |row| {
                Ok(crate::models::HistoryRecord {
                    id: row.get(0)?,
                    profile_id: row.get(1)?,
                    action: row.get(2)?,
                    subject: row.get(3)?,
                    created_at: row.get(4)?,
                })
            },
        )
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

const HISTORY_KEPT: i64 = 5000;

fn trim_history(conn: &Connection) -> Result<usize, String> {
    conn
        .execute(
            "DELETE FROM history
             WHERE id IN (
               SELECT id FROM history
               ORDER BY created_at DESC
               LIMIT -1 OFFSET ?1
             )",
            rusqlite::params![HISTORY_KEPT],
        )
        .map_err(|e| e.to_string())
}

pub fn prune_history_operations(db_path: &Path) -> Result<usize, String> {
    let conn = open_conn(db_path)?;
    let deleted = trim_history(&conn)?;
    // Up to test release 10 every finished transfer kept one. A long list goes in steps: nothing else can write meanwhile.
    conn.execute(
        "DELETE FROM transfer_resume WHERE transfer_id IN (SELECT transfer_id FROM transfer_resume part WHERE NOT EXISTS (
             SELECT 1 FROM transfer_queue row WHERE row.id = part.transfer_id AND row.status NOT IN ('completed', 'skipped')) LIMIT 10000)",
        [],
    )
    .map_err(|e| e.to_string())?;
    // Each holds every path that was chosen, and nothing asks for an old one. One without an end may still run in the app.
    conn.execute(
        "DELETE FROM delete_jobs WHERE (completed_at IS NOT NULL OR started_at < ?1)
         AND id IN (SELECT id FROM delete_jobs ORDER BY started_at DESC LIMIT -1 OFFSET 100)",
        [chrono::Utc::now().timestamp_millis() - 7 * 24 * 3_600_000],
    )
    .map_err(|e| e.to_string())?;
    Ok(deleted)
}

#[cfg(test)]
mod prune_tests {
    #[test]
    fn what_stays_in_the_queue_keeps_its_partial_file() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("remove.sqlite");
        super::init(&db).unwrap();
        for (id, status) in [("a", "completed"), ("b", "paused"), ("c", "skipped"), ("d", "completed")] {
            let conn = super::open_conn(&db).unwrap();
            conn.execute(
                "INSERT INTO transfer_queue (id, profile_id, direction, name, remote_path, status, started_at, updated_at) VALUES (?1, 'p', 'down', ?1, '/x', ?2, 1, 1)",
                [id, status],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO transfer_resume (transfer_id, profile_id, direction, final_remote_path, local_temp_path, updated_at) VALUES (?1, 'p', 'down', '/x', 'part', 1)",
                [id],
            )
            .unwrap();
        }
        let left = || {
            let mut left: Vec<_> = super::list_transfers_with_temps(&db).unwrap().into_iter().map(|item| item.id).collect();
            left.sort();
            left
        };
        let ids = ["a".to_string(), "b".to_string()];
        assert_eq!(super::bulk_remove_transfers(&db, Some(&ids), &["completed"]).unwrap(), 1);
        assert_eq!(left(), ["b", "c", "d"]);
        assert_eq!(super::clear_completed_transfers(&db).unwrap(), 2);
        assert_eq!(left(), ["b"]);
    }

    /// Trying everything again began at zero, and queued finished transfers once more.
    #[test]
    fn trying_again_keeps_what_has_arrived_and_leaves_finished_ones_alone() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("retry.sqlite");
        super::init(&db).unwrap();
        for (id, status) in [("part", "permanently_failed"), ("nothing", "permanently_failed"), ("done", "completed")] {
            let conn = super::open_conn(&db).unwrap();
            let sql = "INSERT INTO transfer_queue (id, profile_id, direction, name, remote_path, status, size, done, started_at, updated_at) VALUES (?1, 'p', 'down', ?1, '/x', ?2, 9, 5, 1, 1)";
            conn.execute(sql, [id, status]).unwrap();
        }
        let sql = "INSERT INTO transfer_resume (transfer_id, profile_id, direction, final_remote_path, local_temp_path, updated_at) VALUES ('part', 'p', 'down', '/x', 'part', 1)";
        super::open_conn(&db).unwrap().execute(sql, []).unwrap();
        let ids = ["part", "nothing", "done"].map(String::from);
        assert_eq!(super::bulk_retry_transfers(&db, Some(&ids)).unwrap(), 2);
        let row = |id: &str| super::get_transfer(&db, id).unwrap().map(|r| (r.status, r.done)).unwrap();
        assert_eq!([row("part"), row("nothing"), row("done")], [("queued".into(), 5), ("queued".into(), 0), ("completed".to_string(), 5)]);
    }

    /// The note about a partial file lives as long as the partial file may be needed.
    #[test]
    fn a_finished_transfer_leaves_no_note_about_its_partial_file() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("notes.sqlite");
        super::init(&db).unwrap();
        let mut item = crate::transfer::queue::queue_item(
            "a".into(), "p".into(), "a".into(), "up", Some("/l/a".into()), "/a".into(), None, None, None, None, None, None, 5, 0, "queued",
        );
        let notes = || super::open_conn(&db).unwrap().query_row("SELECT COUNT(*) FROM transfer_resume", [], |row| row.get::<_, i64>(0)).unwrap();
        super::upsert_queued_transfers(&db, "p", std::slice::from_ref(&item), None, None, false).unwrap();
        assert_eq!(notes(), 0, "nothing has begun");
        super::set_upload_source_stamp(&db, "a", (5, 7)).unwrap();
        item.status = "running".into();
        super::upsert_transfer(&db, "p", &item, None, Some("/a.part")).unwrap();
        assert_eq!((super::upload_source_stamp(&db, "a"), super::get_transfer(&db, "a").unwrap().unwrap().remote_temp_path.as_deref()), (Some((5, 7)), Some("/a.part")));
        item.status = "cancelled".into();
        super::upsert_transfer(&db, "p", &item, None, None).unwrap();
        assert_eq!(super::get_transfer(&db, "a").unwrap().unwrap().remote_temp_path, None);
        super::upsert_transfer(&db, "p", &crate::models::TransferListItem { status: "running".into(), ..item.clone() }, None, Some("/a.part")).unwrap();
        super::upsert_transfer(&db, "p", &crate::models::TransferListItem { status: "completed".into(), ..item.clone() }, None, None).unwrap();
        assert_eq!(notes(), 0);
        // One from an older version.
        super::set_upload_source_stamp(&db, "a", (5, 7)).unwrap();
        super::prune_history_operations(&db).unwrap();
        assert_eq!(notes(), 0);
        super::upsert_transfer(&db, "p", &crate::models::TransferListItem { id: "b".into(), status: "paused".into(), ..item }, None, Some("/b.part")).unwrap();
        super::prune_history_operations(&db).unwrap();
        assert_eq!(notes(), 1, "a paused one keeps it");
    }

    #[test]
    fn old_delete_jobs_do_not_pile_up() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("prune.sqlite");
        super::init(&db).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        for n in 0..130 {
            let conn = super::open_conn(&db).unwrap();
            conn.execute(
                "INSERT INTO delete_jobs (id, profile_id, status, root_paths_json, started_at, updated_at) VALUES (?1, 'p', 'completed', '[]', ?2, ?2)",
                rusqlite::params![format!("job-{n}"), if n == 1 || n > 29 { now + n } else { n }],
            )
            .unwrap();
        }
        super::prune_history_operations(&db).unwrap();
        assert!(super::get_delete_job(&db, "job-1").unwrap().is_some(), "it may still run");
        assert!(super::get_delete_job(&db, "job-29").unwrap().is_none());
        assert!(super::get_delete_job(&db, "job-30").unwrap().is_some() && super::get_delete_job(&db, "job-129").unwrap().is_some());
    }
}

/// The entries in one commit, then one trim: it walks the 5,000 kept rows, so never once per entry.
pub fn activity_log_record(db_path: &Path, entries: &[crate::models::ActivityLogEntry]) -> Result<(), String> {
    let db = open_conn(db_path)?;
    let conn = db.unchecked_transaction().map_err(|e| e.to_string())?;
    for entry in entries {
        conn.prepare_cached(
            "INSERT OR REPLACE INTO activity_log (id, category, action, subject, details, profile_id, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .and_then(|mut add| {
            add.execute(rusqlite::params![
                entry.id,
                entry.category,
                entry.action,
                entry.subject,
                entry.details,
                entry.profile_id,
                entry.status,
                entry.created_at
            ])
        })
        .map_err(|e| e.to_string())?;
    }

    // Anti-bloat: Keep SQLite storage strictly capped at 5000 most recent records
    let _ = conn.execute(
        "DELETE FROM activity_log
         WHERE id IN (
           SELECT id FROM activity_log
           ORDER BY created_at DESC
           LIMIT -1 OFFSET 5000
         )",
        [],
    );
    conn.commit().map_err(|e| e.to_string())
}

pub fn activity_log_list(
    db_path: &Path,
    request: &crate::models::ActivityLogListRequest,
) -> Result<Vec<crate::models::ActivityLogEntry>, String> {
    with_read_conn(db_path, |conn| {
        let limit = request.limit.unwrap_or(200).clamp(1, 5000);
        let offset = request.offset.unwrap_or(0).max(0);
        let profile = request.profile_id.as_deref();
        let category = request.category.as_deref();
        let search_pattern = request.search.as_ref().filter(|s| !s.trim().is_empty()).map(|s| {
            // Typed as they are: "50%" and "my_file" are no patterns.
            format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
        });

        let mut stmt = conn
            .prepare_cached(
                "SELECT id, category, action, subject, details, profile_id, status, created_at
                 FROM activity_log
                 WHERE (?1 IS NULL OR profile_id = ?1)
                   AND (?2 IS NULL OR category = ?2)
                   AND (?3 IS NULL OR (subject LIKE ?3 ESCAPE '\\' OR action LIKE ?3 ESCAPE '\\' OR details LIKE ?3 ESCAPE '\\'))
                 ORDER BY created_at DESC
                 LIMIT ?4 OFFSET ?5",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(
                rusqlite::params![profile, category, search_pattern.as_deref(), limit, offset],
                |row| {
                    Ok(crate::models::ActivityLogEntry {
                        id: row.get(0)?,
                        category: row.get(1)?,
                        action: row.get(2)?,
                        subject: row.get(3)?,
                        details: row.get(4)?,
                        profile_id: row.get(5)?,
                        status: row.get(6)?,
                        created_at: row.get(7)?,
                    })
                },
            )
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    })
}

pub fn list_activity_logs(
    db_path: &Path,
    request: &crate::models::ActivityLogListRequest,
) -> Result<Vec<crate::models::ActivityLogEntry>, String> {
    activity_log_list(db_path, request)
}

pub fn activity_log_clear(
    db_path: &Path,
    profile_id: Option<&str>,
    category: Option<&str>,
) -> Result<usize, String> {
    let conn = open_conn(db_path)?;
    let deleted = conn
        .execute(
            "DELETE FROM activity_log
             WHERE (?1 IS NULL OR profile_id = ?1)
               AND (?2 IS NULL OR category = ?2)",
            rusqlite::params![profile_id, category],
        )
        .map_err(|e| e.to_string())?;
    Ok(deleted)
}

pub fn activity_log_export(
    db_path: &Path,
    profile_id: Option<&str>,
) -> Result<String, String> {
    let entries = activity_log_list(
        db_path,
        &crate::models::ActivityLogListRequest {
            profile_id: profile_id.map(|s| s.to_string()),
            category: None,
            search: None,
            limit: Some(5000), // all of them: the log keeps no more
            offset: Some(0),
        },
    )?;
    serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())
}

pub fn save_snapshot(db_path: &Path, snapshot: &crate::models::TransferSnapshot) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    conn.execute(
        "INSERT INTO snapshots (id, profile_id, name, items_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
           profile_id = excluded.profile_id,
           name = excluded.name,
           items_json = excluded.items_json,
           created_at = excluded.created_at",
        rusqlite::params![
            snapshot.id,
            snapshot.profile_id,
            snapshot.name,
            snapshot.items_json,
            snapshot.created_at
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// A queued transfer in a snapshot, with the rules the queue keeps beside the list row.
#[derive(serde::Serialize, serde::Deserialize)]
struct SnapshotItem {
    #[serde(flatten)]
    item: TransferListItem,
    /// Conflict policy, "keep the server's file time", MCP folder limits (JSON).
    #[serde(default)]
    rules: (Option<String>, bool, Option<String>),
}

/// The unfinished transfers of one server, for a snapshot.
pub fn snapshot_items_json(db_path: &Path, profile_id: &str) -> Result<String, String> {
    // The rows first: files a folder scan adds meanwhile have rules, but are not in `items`.
    let items = list_unfinished_transfers(db_path)?.into_iter().filter(|item| item.profile_id == profile_id);
    let mut rules: std::collections::HashMap<String, _> = query_rows(
        db_path,
        "SELECT id, upload_conflict_policy, keep_mtime, mcp_local_roots FROM transfer_queue",
        |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?))),
    )?
    .into_iter()
    .collect();
    let items: Vec<_> = items.filter_map(|item| Some(SnapshotItem { rules: rules.remove(&item.id)?, item })).collect();
    serde_json::to_string(&items).map_err(|e| e.to_string())
}

/// What `restore_snapshot` queued and what it left out.
#[derive(Debug, Default, PartialEq)]
pub struct RestoredSnapshot {
    pub restored: usize,
    /// Uploads whose local file or folder is gone.
    pub missing_sources: Vec<String>,
    pub already_queued: usize,
}

/// Queues the transfers of a snapshot again, from the start, all in one step per rule set.
pub fn restore_snapshot(db_path: &Path, snapshot: &crate::models::TransferSnapshot) -> Result<RestoredSnapshot, String> {
    let items: Vec<SnapshotItem> = serde_json::from_str(&snapshot.items_json).map_err(|e| format!("Failed to parse snapshot: {e}"))?;
    let key = |item: &TransferListItem| {
        (item.direction.clone(), item.local_path.clone(), item.remote_path.clone(), item.remote_source_path.clone())
    };
    let queued = list_unfinished_transfers(db_path)?;
    let mut queued: std::collections::HashSet<_> = queued.iter().filter(|item| item.profile_id == snapshot.profile_id).map(key).collect();
    let mut result = RestoredSnapshot::default();
    let mut groups: std::collections::BTreeMap<_, Vec<TransferListItem>> = Default::default();
    let now = chrono::Utc::now().timestamp_millis();
    for SnapshotItem { mut item, rules } in items {
        // Only an upload reads its local path; a download writes it, so it is not there yet.
        if let Some(source) = item.local_path.as_ref().filter(|path| item.direction == "up" && !Path::new(path).exists()) {
            result.missing_sources.push(source.clone());
            continue;
        }
        if !queued.insert(key(&item)) {
            result.already_queued += 1;
            continue;
        }
        item.id = Uuid::new_v4().to_string();
        item.status = "queued".into();
        (item.done, item.speed, item.attempts) = (0, 0, 0);
        (item.eta_secs, item.error, item.local_temp_path, item.remote_temp_path) = (None, None, None, None);
        (item.started_at, item.updated_at) = (now, now);
        result.restored += 1;
        groups.entry(rules).or_default().push(item);
    }
    for ((policy, keep_mtime, roots), items) in groups {
        let roots: Option<crate::mcp::security::McpLocalRoots> =
            roots.map(|json| serde_json::from_str(&json)).transpose().map_err(|e| format!("Failed to parse snapshot: {e}"))?;
        upsert_queued_transfers(db_path, &snapshot.profile_id, &items, roots.as_ref(), policy.as_deref(), keep_mtime)?;
    }
    Ok(result)
}

pub fn list_snapshots(db_path: &Path, profile_id: &str) -> Result<Vec<crate::models::TransferSnapshot>, String> {
    let conn = open_conn(db_path)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, profile_id, name, items_json, created_at
             FROM snapshots
             WHERE profile_id = ?1
             ORDER BY created_at DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![profile_id], |row| {
            Ok(crate::models::TransferSnapshot {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                name: row.get(2)?,
                items_json: row.get(3)?,
                created_at: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

pub fn get_snapshot(db_path: &Path, id: &str) -> Result<Option<crate::models::TransferSnapshot>, String> {
    let conn = open_conn(db_path)?;
    conn.query_row(
        "SELECT id, profile_id, name, items_json, created_at FROM snapshots WHERE id = ?1",
        rusqlite::params![id],
        |row| {
            Ok(crate::models::TransferSnapshot {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                name: row.get(2)?,
                items_json: row.get(3)?,
                created_at: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn delete_snapshot(db_path: &Path, id: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    conn.execute("DELETE FROM snapshots WHERE id = ?1", rusqlite::params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn prune_snapshots(db_path: &Path, profile_id: &str, max_keep: usize) -> Result<usize, String> {
    let conn = open_conn(db_path)?;
    let deleted = conn
        .execute(
            "DELETE FROM snapshots
             WHERE id IN (
               SELECT id FROM snapshots
               WHERE profile_id = ?1
               ORDER BY created_at DESC
               LIMIT -1 OFFSET ?2
             )",
            rusqlite::params![profile_id, max_keep as i64],
        )
        .map_err(|e| e.to_string())?;
    Ok(deleted)
}

pub fn save_auto_sync(db_path: &Path, record: &crate::models::SyncWatcherState) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    ensure_optional_column(&conn, "auto_sync", "debounce_ms INTEGER")?;
    conn.prepare_cached(
        "INSERT INTO auto_sync (id, profile_id, local_path, remote_path, mirror_deletions, created_at, debounce_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
            profile_id = excluded.profile_id,
            local_path = excluded.local_path,
            remote_path = excluded.remote_path,
            mirror_deletions = excluded.mirror_deletions,
            created_at = excluded.created_at,
            debounce_ms = excluded.debounce_ms",
    )
    .map_err(|e| e.to_string())?
    .execute(
        rusqlite::params![
            record.id,
            record.profile_id,
            record.local_path,
            record.remote_path,
            if record.mirror_deletions { 1 } else { 0 },
            record.created_at,
            record.debounce_ms.map(|d| d as i64)
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn delete_auto_sync(db_path: &Path, id: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    conn.prepare_cached("DELETE FROM auto_sync WHERE id = ?1")
        .map_err(|e| e.to_string())?
        .execute(rusqlite::params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn list_auto_sync(db_path: &Path) -> Result<Vec<crate::models::SyncWatcherState>, String> {
    let conn = open_conn(db_path)?;
    ensure_optional_column(&conn, "auto_sync", "debounce_ms INTEGER")?;
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, profile_id, local_path, remote_path, mirror_deletions, created_at, debounce_ms
             FROM auto_sync
             ORDER BY created_at DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(crate::models::SyncWatcherState {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                local_path: row.get(2)?,
                remote_path: row.get(3)?,
                mirror_deletions: row.get::<_, i64>(4)? != 0,
                active: false,
                created_at: row.get(5)?,
                debounce_ms: row.get::<_, Option<i64>>(6)?.map(|d| d as u64),
            })
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

pub fn open(db_path: &Path) -> Result<DbGuard, String> {
    open_conn(db_path)
}

pub fn list_profiles(db_path: &Path) -> Result<Vec<ProfileRecord>, String> {
    with_read_conn(db_path, |conn| {
        let mut col_stmt = conn.prepare("PRAGMA table_info(profiles)").map_err(|e| e.to_string())?;
        let existing_cols: Vec<String> = col_stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        let has_compression = existing_cols.iter().any(|c| c == "compression");
        let has_protocol = existing_cols.iter().any(|c| c == "protocol");
        let has_proxy_jump = existing_cols.iter().any(|c| c == "proxy_jump");
        let has_identity_file = existing_cols.iter().any(|c| c == "identity_file");
        let has_folder_id = existing_cols.iter().any(|c| c == "folder_id");

        let compression_sql = if has_compression { "compression" } else { "NULL as compression" };
        let protocol_sql = if has_protocol { "protocol" } else { "NULL as protocol" };
        let proxy_jump_sql = if has_proxy_jump { "proxy_jump" } else { "NULL as proxy_jump" };
        let identity_file_sql = if has_identity_file { "identity_file" } else { "NULL as identity_file" };
        let folder_id_sql = if has_folder_id { "folder_id" } else { "NULL as folder_id" };

        let query = format!(
            "SELECT id, name, host, port, username, auth_kind, default_remote_path, allow_remote_exec,
                    {compression_sql}, transfer_settings_json, created_at, updated_at,
                    {protocol_sql}, {proxy_jump_sql}, {identity_file_sql}, {folder_id_sql}
             FROM profiles
             ORDER BY updated_at DESC, name COLLATE NOCASE ASC"
        );

        let mut tags_by_profile: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        if let Ok(mut tag_stmt) = conn.prepare_cached("SELECT profile_id, tag FROM profile_tags ORDER BY tag ASC") {
            if let Ok(rows) = tag_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for item in rows.flatten() {
                    tags_by_profile.entry(item.0).or_default().push(item.1);
                }
            }
        }

        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let transfer_settings_json: String = row.get(9)?;
                let transfer_settings =
                    serde_json::from_str::<TransferSettings>(&transfer_settings_json).unwrap_or_default();
                let tags = tags_by_profile.get(&id).cloned();
                Ok(ProfileRecord {
                    id,
                    name: row.get(1)?,
                    host: row.get(2)?,
                    port: row.get(3)?,
                    username: row.get(4)?,
                    auth_kind: row.get(5)?,
                    default_remote_path: row.get(6)?,
                    allow_remote_exec: row.get::<_, i64>(7)? != 0,
                    compression: row.get(8)?,
                    transfer_settings,
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                    protocol: row.get::<_, Option<String>>(12)?.map(|p| {
                        if p.eq_ignore_ascii_case("ssh2") || p.eq_ignore_ascii_case("sftp-legacy") {
                            "sftp".to_string()
                        } else {
                            p
                        }
                    }),
                    proxy_jump: row.get(13)?,
                    identity_file: row.get(14)?,
                    folder_id: row.get(15)?,
                    tags,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    })
}

pub fn get_profile(db_path: &Path, id: &str) -> Result<Option<ProfileRecord>, String> {
    with_read_conn(db_path, |conn| read_profile(conn, id))
}

fn read_profile(conn: &Connection, id: &str) -> Result<Option<ProfileRecord>, String> {
    let mut col_stmt = conn.prepare("PRAGMA table_info(profiles)").map_err(|e| e.to_string())?;
    let existing_cols: Vec<String> = col_stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    let has_compression = existing_cols.iter().any(|c| c == "compression");
    let has_protocol = existing_cols.iter().any(|c| c == "protocol");
    let has_proxy_jump = existing_cols.iter().any(|c| c == "proxy_jump");
    let has_identity_file = existing_cols.iter().any(|c| c == "identity_file");
    let has_folder_id = existing_cols.iter().any(|c| c == "folder_id");

    let compression_sql = if has_compression { "compression" } else { "NULL as compression" };
    let protocol_sql = if has_protocol { "protocol" } else { "NULL as protocol" };
    let proxy_jump_sql = if has_proxy_jump { "proxy_jump" } else { "NULL as proxy_jump" };
    let identity_file_sql = if has_identity_file { "identity_file" } else { "NULL as identity_file" };
    let folder_id_sql = if has_folder_id { "folder_id" } else { "NULL as folder_id" };

    let query = format!(
        "SELECT id, name, host, port, username, auth_kind, default_remote_path, allow_remote_exec,
                {compression_sql}, transfer_settings_json, created_at, updated_at,
                {protocol_sql}, {proxy_jump_sql}, {identity_file_sql}, {folder_id_sql}
         FROM profiles
         WHERE id = ?1"
    );

    let mut tags = Vec::new();
    if let Ok(mut tag_stmt) = conn.prepare_cached("SELECT tag FROM profile_tags WHERE profile_id = ?1 ORDER BY tag ASC") {
        if let Ok(rows) = tag_stmt.query_map(params![id], |r| r.get::<_, String>(0)) {
            for t in rows.flatten() {
                tags.push(t);
            }
        }
    }
    let tags_opt = if tags.is_empty() { None } else { Some(tags) };

    let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

    stmt.query_row(params![id], |row| {
        let transfer_settings_json: String = row.get(9)?;
        let transfer_settings =
            serde_json::from_str::<TransferSettings>(&transfer_settings_json).unwrap_or_default();
        Ok(ProfileRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            host: row.get(2)?,
            port: row.get(3)?,
            username: row.get(4)?,
            auth_kind: row.get(5)?,
            default_remote_path: row.get(6)?,
            allow_remote_exec: row.get::<_, i64>(7)? != 0,
            compression: row.get(8)?,
            transfer_settings,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
            protocol: row.get::<_, Option<String>>(12)?.map(|p| {
                if p.eq_ignore_ascii_case("ssh2") || p.eq_ignore_ascii_case("sftp-legacy") {
                    "sftp".to_string()
                } else {
                    p
                }
            }),
            proxy_jump: row.get(13)?,
            identity_file: row.get(14)?,
            folder_id: row.get(15)?,
            tags: tags_opt,
        })
    })
    .optional()
    .map_err(|e| e.to_string())
}

/// The connection as `save_profile` would store it; nothing is stored.
pub fn profile_with(db_path: &Path, input: &ProfileInput) -> Result<ProfileRecord, String> {
    let mut conn = open_conn(db_path)?;
    // Dropped without a commit: rolled back.
    let trial = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let id = write_profile(&trial, input)?;
    read_profile(&trial, &id)?.ok_or_else(|| format!("Profile {id} was not found after saving it"))
}

pub fn save_profile(db_path: &Path, input: &ProfileInput) -> Result<ProfileRecord, String> {
    let id = write_profile(&*open_conn(db_path)?, input)?;
    // D2: what is stored now (a field left out was kept), not what was sent.
    let stored = get_profile(db_path, &id)?.ok_or_else(|| format!("Profile {id} was not found after saving it"))?;
    if !stored.allow_remote_exec {
        crate::server_commands::forget(db_path, &stored)?;
    }
    Ok(stored)
}

/// The id it is stored under.
fn write_profile(conn: &Connection, input: &ProfileInput) -> Result<String, String> {
    ensure_optional_column(conn, "profiles", "compression TEXT")?;
    ensure_optional_column(conn, "profiles", "protocol TEXT")?;
    ensure_optional_column(conn, "profiles", "proxy_jump TEXT")?;
    ensure_optional_column(conn, "profiles", "identity_file TEXT")?;
    ensure_optional_column(conn, "profiles", "folder_id TEXT REFERENCES profile_folders(id) ON DELETE SET NULL")?;
    let now = chrono::Utc::now().timestamp_millis();
    let id = input.id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
    let transfer_settings_json = match &input.transfer_settings.sent_keys {
        None => serde_json::to_string(&input.transfer_settings).map_err(|e| e.to_string())?,
        // Only the keys the save sent change; every other key keeps its stored value (a new profile: unset).
        Some(sent) => {
            let stored: Option<String> = conn
                .query_row("SELECT transfer_settings_json FROM profiles WHERE id = ?1", params![id], |row| row.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            let mut merged = stored
                .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}));
            let sent_values = serde_json::to_value(&input.transfer_settings).map_err(|e| e.to_string())?;
            for key in sent {
                if let Some(value) = sent_values.get(key) {
                    merged[key] = value.clone();
                }
            }
            merged.to_string()
        }
    };
    // D2: (keep the stored value, value written otherwise); "" clears like null.
    let field = |value: &Option<Option<String>>| match value {
        None => (true, None),
        Some(value) => (false, value.clone().filter(|v| !v.trim().is_empty())),
    };
    let (keep_compression, compression) = field(&input.compression);
    let (keep_protocol, protocol) = field(&input.protocol);
    let protocol = protocol.map(|p| {
        if p.eq_ignore_ascii_case("ssh2") || p.eq_ignore_ascii_case("sftp-legacy") {
            "sftp".to_string()
        } else {
            p
        }
    });
    let (keep_proxy_jump, proxy_jump) = field(&input.proxy_jump);
    let (keep_identity_file, identity_file) = field(&input.identity_file);
    let (keep_folder_id, folder_id) = field(&input.folder_id);

    let existing_created_at: Option<i64> = conn
        .query_row(
            "SELECT created_at FROM profiles WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let created_at = existing_created_at.unwrap_or(now);

    conn.execute(
        "INSERT INTO profiles (
            id, name, host, port, username, auth_kind, default_remote_path, allow_remote_exec, compression, transfer_settings_json, created_at, updated_at, protocol, proxy_jump, identity_file, folder_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            host = excluded.host,
            port = excluded.port,
            username = excluded.username,
            auth_kind = excluded.auth_kind,
            default_remote_path = excluded.default_remote_path,
            allow_remote_exec = excluded.allow_remote_exec,
            compression = CASE WHEN ?17 THEN profiles.compression ELSE excluded.compression END,
            transfer_settings_json = excluded.transfer_settings_json,
            protocol = CASE WHEN ?18 THEN profiles.protocol ELSE excluded.protocol END,
            proxy_jump = CASE WHEN ?19 THEN profiles.proxy_jump ELSE excluded.proxy_jump END,
            identity_file = CASE WHEN ?20 THEN profiles.identity_file ELSE excluded.identity_file END,
            folder_id = CASE WHEN ?21 THEN profiles.folder_id ELSE excluded.folder_id END,
            updated_at = excluded.updated_at",
        params![
            id,
            input.name,
            input.host,
            input.port,
            input.username,
            input.auth_kind,
            input.default_remote_path,
            if input.allow_remote_exec { 1 } else { 0 },
            compression,
            transfer_settings_json,
            created_at,
            now,
            protocol,
            proxy_jump,
            identity_file,
            folder_id,
            keep_compression,
            keep_protocol,
            keep_proxy_jump,
            keep_identity_file,
            keep_folder_id,
        ],
    )
    .map_err(|e| e.to_string())?;

    if let Some(tags) = &input.tags {
        let tags = tags.as_deref().unwrap_or_default();
        let _ = conn.execute("DELETE FROM profile_tags WHERE profile_id = ?1", params![id]);
        if let Ok(mut stmt) = conn.prepare("INSERT OR IGNORE INTO profile_tags (profile_id, tag) VALUES (?1, ?2)") {
            for raw_tag in tags {
                let t = raw_tag.trim().to_lowercase();
                if !t.is_empty() {
                    let _ = stmt.execute(params![id, t]);
                }
            }
        }
    }

    Ok(id)
}

/// Whether this server (`server_commands::server_of`) answered that it runs no commands (`server_commands`).
pub fn runs_no_commands(db_path: &Path, server: &str) -> bool {
    with_read_conn(db_path, |conn| {
        conn.query_row("SELECT 1 FROM no_commands WHERE server = ?1", params![server], |_| Ok(())).optional().map_err(|e| e.to_string())
    })
    .is_ok_and(|row| row.is_some())
}

pub fn set_runs_no_commands(db_path: &Path, server: &str, none: bool) -> Result<(), String> {
    let sql = if none { "INSERT OR IGNORE INTO no_commands (server) VALUES (?1)" } else { "DELETE FROM no_commands WHERE server = ?1" };
    with_write_conn(db_path, |conn| conn.execute(sql, params![server]).map(|_| ()).map_err(|e| e.to_string()))
}

pub fn delete_profile(db_path: &Path, id: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    // What only makes sense with it goes too; a watched folder would start again at every launch.
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for table in ["auto_sync", "bookmarks", "snapshots"] {
        tx.execute(&format!("DELETE FROM {table} WHERE profile_id = ?1"), params![id]).map_err(|e| e.to_string())?;
    }
    // Not after a one-off connection, and not while another one goes to the same server.
    tx.execute(
        "DELETE FROM sent_files WHERE ?1 NOT LIKE 'adhoc%' AND server IN
         (SELECT host || ':' || port || '/' || username FROM profiles GROUP BY 1 HAVING count(*) = 1 AND min(id) = ?1)",
        params![id],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM profiles WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

/// Round 39 item 5: the id of a one-off (CLI `--host`) profile names the process that saved it, so a run that was
/// killed before it could remove its profile is found at the next start: `adhoc_<pid>_<process start secs>_<uuid>`.
pub fn one_off_profile_id() -> String {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    format!("adhoc_{}_{}_{}", pid.as_u32(), process_start_secs(pid).unwrap_or(0), Uuid::new_v4().simple())
}

fn process_start_secs(pid: sysinfo::Pid) -> Option<u64> {
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        false,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    system.process(pid).map(sysinfo::Process::start_time)
}

/// Removes the one-off profiles whose run has ended (killed, crashed): an `adhoc_<pid>_<start>_<uuid>` whose process
/// is gone or is another one (same pid, other start time), and an `adhoc_<uuid>` from before Round 39 saved more than
/// a day ago. No other profile is touched. Returns the ids removed.
pub fn remove_stale_one_off_profiles(db_path: &Path) -> Result<Vec<String>, String> {
    let conn = open_conn(db_path)?;
    let mut stmt = conn
        .prepare("SELECT id, created_at FROM profiles WHERE id LIKE 'adhoc\\_%' ESCAPE '\\'")
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, i64)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let day_ago = chrono::Utc::now().timestamp_millis() - 24 * 3600 * 1000;
    let mut removed = Vec::new();
    for (id, created_at) in rows {
        let parts: Vec<&str> = id.trim_start_matches("adhoc_").split('_').collect();
        let stale = match parts.as_slice() {
            [pid, start, _uuid] => match (pid.parse::<u32>(), start.parse::<u64>()) {
                (Ok(pid), Ok(start)) => process_start_secs(sysinfo::Pid::from_u32(pid)) != Some(start),
                _ => false,
            },
            [uuid] => uuid.len() == 32 && uuid.chars().all(|c| c.is_ascii_hexdigit()) && created_at < day_ago,
            _ => false,
        };
        if stale {
            conn.execute("DELETE FROM profiles WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
            removed.push(id);
        }
    }
    Ok(removed)
}

/// The id every host key row is stored and looked up under: the host lowercased, IDN names in punycode, no
/// trailing dot, IPv6 without brackets and in its canonical text form; port 22 (or 0) bare, any other port as
/// `[host]:port`.
pub fn canonical_host_key_id(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(trimmed);
    let undotted = unbracketed.strip_suffix('.').filter(|rest| !rest.is_empty()).unwrap_or(unbracketed);
    let normalized = if let Ok(v6) = undotted.parse::<std::net::Ipv6Addr>() {
        v6.to_string()
    } else {
        match url::Host::parse(undotted) {
            Ok(url::Host::Domain(domain)) => domain,
            Ok(url::Host::Ipv4(v4)) => v4.to_string(),
            Ok(url::Host::Ipv6(v6)) => v6.to_string(),
            Err(_) => undotted.to_ascii_lowercase(),
        }
    };
    if port == 22 || port == 0 {
        normalized
    } else {
        format!("[{normalized}]:{port}")
    }
}

/// Splits a stored host id back into (host, port): `[host]:port` or a bare host (port 22).
fn split_host_key_id(id: &str) -> (String, u16) {
    if let Some(rest) = id.strip_prefix('[') {
        if let Some((host, port)) = rest.rsplit_once("]:") {
            if let Ok(port) = port.parse() {
                return (host.to_string(), port);
            }
        }
    }
    (id.to_string(), 22)
}

/// Round 17 (F1a): host_keys gets a `key_type` column and the key (host, key_type); rows from before are kept as
/// legacy rows (`key_type` ''), each under its id normalised by `canonical_host_key_id`. Nothing is dropped: a row
/// whose normalised id is taken keeps its old id, and the copy is checked row for row before the old table goes.
fn migrate_host_keys_key_type(conn: &Connection) -> Result<(), String> {
    let has_key_type = conn
        .prepare("PRAGMA table_info(host_keys)")
        .and_then(|mut stmt| {
            let names = stmt.query_map([], |row| row.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
            Ok(names.iter().any(|name| name == "key_type"))
        })
        .map_err(|e| e.to_string())?;
    if has_key_type {
        return Ok(());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut rows: Vec<(String, String, i64)> = tx
        .prepare("SELECT host, fingerprint, updated_at FROM host_keys")
        .and_then(|mut stmt| stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
        .map_err(|e| e.to_string())?;
    // Ids already canonical first: they keep their id, so a later row whose id only normalises to one of them can
    // always fall back to its own (unique) old id.
    rows.sort_by_key(|(host, _, _)| {
        let (bare, port) = split_host_key_id(host);
        canonical_host_key_id(&bare, port) != *host
    });
    tx.execute_batch(
        "CREATE TABLE host_keys_v2 (
           host TEXT NOT NULL,
           key_type TEXT NOT NULL DEFAULT '',
           fingerprint TEXT NOT NULL,
           updated_at INTEGER NOT NULL,
           PRIMARY KEY (host, key_type)
         );",
    )
    .map_err(|e| e.to_string())?;
    for (host, fingerprint, updated_at) in &rows {
        let (bare, port) = split_host_key_id(host);
        let normalized = canonical_host_key_id(&bare, port);
        let moved = tx
            .execute(
                "INSERT OR IGNORE INTO host_keys_v2 (host, key_type, fingerprint, updated_at) VALUES (?1, '', ?2, ?3)",
                params![normalized, fingerprint, updated_at],
            )
            .map_err(|e| e.to_string())?;
        if moved == 0 {
            tx.execute(
                "INSERT INTO host_keys_v2 (host, key_type, fingerprint, updated_at) VALUES (?1, '', ?2, ?3)",
                params![host, fingerprint, updated_at],
            )
            .map_err(|e| format!("host key migration would lose the key of {host}: {e}"))?;
        }
    }
    let copied: i64 = tx.query_row("SELECT COUNT(*) FROM host_keys_v2", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if copied as usize != rows.len() {
        return Err(format!("host key migration copied {copied} of {} keys; nothing was changed", rows.len()));
    }
    tx.execute_batch("DROP TABLE host_keys; ALTER TABLE host_keys_v2 RENAME TO host_keys;").map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

/// One stored host key: `key_type` empty for a legacy row (stored before key types were recorded); `fingerprint`
/// lower-case hex without colons (SHA-256, or MD5 in rows from old builds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyPin {
    pub key_type: Option<String>,
    pub fingerprint: String,
}

/// Every key stored for a host id: typed rows first (newest first), legacy rows last.
pub fn list_host_keys(db_path: &Path, host: &str) -> Result<Vec<HostKeyPin>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT key_type, fingerprint FROM host_keys WHERE host = ?1
                 ORDER BY key_type = '' ASC, updated_at DESC, key_type ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![host], |row| {
                let key_type: String = row.get(0)?;
                Ok(HostKeyPin { key_type: Some(key_type).filter(|t| !t.is_empty()), fingerprint: row.get(1)? })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })
}

/// Round 21: host_keys gets `first_trusted_at` and `last_seen_at` (rows from before: first trusted = their last
/// write), and the append-only `host_key_history` (UPDATE and DELETE abort). The history is written in the same
/// transaction as every pin change and is never read by a trust decision.
fn migrate_host_key_dates_and_history(conn: &Connection) -> Result<(), String> {
    ensure_optional_column(conn, "host_keys", "first_trusted_at INTEGER")?;
    ensure_optional_column(conn, "host_keys", "last_seen_at INTEGER")?;
    conn.execute_batch(
        "UPDATE host_keys SET first_trusted_at = updated_at WHERE first_trusted_at IS NULL;
         CREATE TABLE IF NOT EXISTS host_key_history (
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           host TEXT NOT NULL,
           key_type TEXT NOT NULL DEFAULT '',
           fingerprint TEXT NOT NULL,
           event TEXT NOT NULL,
           source TEXT NOT NULL,
           at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_host_key_history_host ON host_key_history(host, id);
         CREATE TRIGGER IF NOT EXISTS host_key_history_no_update BEFORE UPDATE ON host_key_history
         BEGIN SELECT RAISE(ABORT, 'host_key_history is append-only'); END;
         CREATE TRIGGER IF NOT EXISTS host_key_history_no_delete BEFORE DELETE ON host_key_history
         BEGIN SELECT RAISE(ABORT, 'host_key_history is append-only'); END;",
    )
    .map_err(|e| e.to_string())
}

/// History events: `trusted` (a key became a pin), `removed` (a pin was removed: Known Hosts, factory reset),
/// `typed` (a legacy row got its key type and SHA-256 fingerprint), `learned` (a key the server proved, round 36). `replaced` rows are from rounds 21-22, when the
/// Trust step still replaced pins.
fn append_host_key_history(conn: &Connection, host: &str, key_type: &str, fingerprint: &str, event: &str, source: &str, at: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO host_key_history (host, key_type, fingerprint, event, source, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![host, key_type, fingerprint, event, source, at],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// (key type, fingerprint, first trusted, last seen) of one stored key.
pub type HostKeyRow = (Option<String>, String, Option<i64>, Option<i64>);

/// The stored keys of a host with their dates (mismatch screen), in `list_host_keys` order.
pub fn list_host_key_rows(db_path: &Path, host: &str) -> Result<Vec<HostKeyRow>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT key_type, fingerprint, first_trusted_at, last_seen_at FROM host_keys WHERE host = ?1
                 ORDER BY key_type = '' ASC, updated_at DESC, key_type ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![host], |row| {
                let key_type: String = row.get(0)?;
                Ok((Some(key_type).filter(|t| !t.is_empty()), row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })
}

/// Add-only pin write, in one transaction with its `trusted` history row; returns false (nothing written) when
/// the insert would sit next to a conflicting pin. `unpinned_only` (CLI `--accept-new`): any stored key blocks it.
/// Otherwise (app Trust step) a key of the same type or a legacy row blocks it, and an untyped key (`key_type` "")
/// needs a host with no key at all. Callers: `host_key_policy::trust` and `add_new`.
pub fn add_host_key(db_path: &Path, host: &str, key_type: &str, fingerprint: &str, source: &str, unpinned_only: bool) -> Result<bool, String> {
    with_write_conn(db_path, |conn| {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        let added = tx
            .execute(
                "INSERT INTO host_keys (host, key_type, fingerprint, updated_at, first_trusted_at)
                 SELECT ?1, ?2, ?3, ?4, ?4 WHERE NOT EXISTS (
                   SELECT 1 FROM host_keys WHERE host = ?1 AND (?5 OR ?2 = '' OR key_type = ?2 OR key_type = ''))",
                params![host, key_type, fingerprint, now, unpinned_only],
            )
            .map_err(|e| e.to_string())?;
        if added == 1 {
            append_host_key_history(&tx, host, key_type, fingerprint, "trusted", source, now)?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(added == 1)
    })
}

/// Round 36: a key the server proved, added in one transaction with its `learned` history row, only while the pin
/// `anchor_type` / `anchor_fingerprint` the connection matched is still stored and the host has no key of this type
/// and no untyped row; ranked just below that pin, so its type is still offered first. Returns false (nothing
/// written) otherwise. Only `host_key_policy::learn` calls it.
pub(crate) fn learn_host_key(
    db_path: &Path,
    host: &str,
    key_type: &str,
    fingerprint: &str,
    anchor_type: &str,
    anchor_fingerprint: &str,
    source: &str,
) -> Result<bool, String> {
    with_write_conn(db_path, |conn| {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        let added = tx
            .execute(
                "INSERT INTO host_keys (host, key_type, fingerprint, updated_at, first_trusted_at)
                 SELECT ?1, ?2, ?3, anchor.updated_at - 1, ?4 FROM host_keys AS anchor
                 WHERE anchor.host = ?1 AND anchor.key_type = ?5 AND anchor.key_type <> '' AND ?2 <> ''
                   AND lower(anchor.fingerprint) = lower(?6)
                   AND NOT EXISTS (SELECT 1 FROM host_keys WHERE host = ?1 AND (key_type = ?2 OR key_type = ''))",
                params![host, key_type, fingerprint, now, anchor_type, anchor_fingerprint],
            )
            .map_err(|e| e.to_string())?;
        if added == 1 {
            append_host_key_history(&tx, host, key_type, fingerprint, "learned", source, now)?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(added == 1)
    })
}

/// Removes exactly the pin (host, key type, stored fingerprint), in one transaction with its `removed` history row.
/// Returns false (nothing written) when no such row exists. Only `host_key_policy::remove` (Known Hosts) calls it.
pub fn remove_host_key(db_path: &Path, host: &str, key_type: &str, fingerprint: &str, source: &str) -> Result<bool, String> {
    with_write_conn(db_path, |conn| {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        let removed = tx
            .execute(
                "DELETE FROM host_keys WHERE host = ?1 AND key_type = ?2 AND fingerprint = ?3",
                params![host, key_type, fingerprint],
            )
            .map_err(|e| e.to_string())?;
        if removed == 1 {
            append_host_key_history(&tx, host, key_type, fingerprint, "removed", source, now)?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed == 1)
    })
}

/// Every stored key with its host id and dates (Known Hosts list): hosts in id order, each in `list_host_keys` order.
pub fn list_all_host_key_rows(db_path: &Path) -> Result<Vec<(String, HostKeyRow)>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT host, key_type, fingerprint, first_trusted_at, last_seen_at FROM host_keys
                 ORDER BY host ASC, key_type = '' ASC, updated_at DESC, key_type ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let key_type: String = row.get(1)?;
                Ok((row.get(0)?, (Some(key_type).filter(|t| !t.is_empty()), row.get(2)?, row.get(3)?, row.get(4)?)))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })
}

/// e2: (host, key type, fingerprint as stored) of every key whose last add (`trusted`, `learned`, `typed`,
/// `replaced`) in the history was `learned` by the server's proof (`source`). `host` None: every host.
pub fn learned_host_keys(db_path: &Path, host: Option<&str>, source: &str) -> Result<Vec<(String, String, String)>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT h.host, h.key_type, h.fingerprint FROM host_key_history AS h
                 WHERE h.event = 'learned' AND h.source = ?2 AND (?1 IS NULL OR h.host = ?1)
                   AND h.id = (SELECT MAX(id) FROM host_key_history
                               WHERE host = h.host AND key_type = h.key_type
                                 AND event IN ('trusted', 'learned', 'typed', 'replaced'))",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![host, source], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })
}

/// A legacy row whose fingerprint the server just proved: records its key type and stores the SHA-256 fingerprint
/// in the same row, with a `typed` history row, in one transaction. The row stays if a typed row for that key type
/// already exists.
pub fn upgrade_legacy_host_key(db_path: &Path, host: &str, legacy_fingerprint: &str, key_type: &str, sha256: &str) -> Result<(), String> {
    with_write_conn(db_path, |conn| {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        let changed = tx
            .execute(
                "UPDATE OR IGNORE host_keys SET key_type = ?1, fingerprint = ?2, updated_at = ?3, last_seen_at = ?3
                 WHERE host = ?4 AND key_type = '' AND lower(fingerprint) = lower(?5)",
                params![key_type, sha256, now, host, legacy_fingerprint],
            )
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            append_host_key_history(&tx, host, key_type, sha256, "typed", "connect", now)?;
        }
        tx.commit().map_err(|e| e.to_string())
    })
}

/// Records that a pinned key was just seen (mismatch screen "last seen"); at most one write a minute per key.
pub fn touch_host_key_seen(db_path: &Path, host: &str, key_type: &str, fingerprint: &str) -> Result<(), String> {
    with_write_conn(db_path, |conn| {
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "UPDATE host_keys SET last_seen_at = ?1
             WHERE host = ?2 AND key_type = ?3 AND lower(fingerprint) = lower(?4)
               AND (last_seen_at IS NULL OR last_seen_at < ?1 - 60000)",
            params![now, host, key_type, fingerprint],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
}

/// Test and legacy helper: stores `fingerprint` as the host's legacy row (no key type), replacing an older legacy
/// row. The app's trust step is `host_key_policy::trust`.
pub fn save_host_key(db_path: &Path, host: &str, fingerprint: &str) -> Result<(), String> {
    with_write_conn(db_path, |conn| {
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "INSERT INTO host_keys (host, key_type, fingerprint, updated_at)
             VALUES (?1, '', ?2, ?3)
             ON CONFLICT(host, key_type) DO UPDATE SET
                fingerprint = excluded.fingerprint,
                updated_at = excluded.updated_at",
            params![host, fingerprint, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
}

pub fn save_host_key_port(db_path: &Path, host: &str, port: u16, fingerprint: &str) -> Result<(), String> {
    let canonical = canonical_host_key_id(host, port);
    save_host_key(db_path, &canonical, fingerprint)
}

/// The host's preferred stored fingerprint (a typed row first), for callers that show or pass one key.
pub fn get_host_key(db_path: &Path, host: &str) -> Result<Option<String>, String> {
    Ok(list_host_keys(db_path, host)?.into_iter().next().map(|pin| pin.fingerprint))
}

pub fn get_host_key_port(db_path: &Path, host: &str, port: u16) -> Result<Option<String>, String> {
    let canonical = canonical_host_key_id(host, port);
    get_host_key(db_path, &canonical)
}

pub fn check_host_key(db_path: &Path, host: &str, fingerprint: &str) -> Result<bool, String> {
    Ok(list_host_keys(db_path, host)?.iter().any(|pin| pin.fingerprint.trim().eq_ignore_ascii_case(fingerprint.trim())))
}

pub fn check_host_key_port(db_path: &Path, host: &str, port: u16, fingerprint: &str) -> Result<bool, String> {
    let canonical = canonical_host_key_id(host, port);
    check_host_key(db_path, &canonical, fingerprint)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BookmarkRecord {
    pub id: String,
    pub profile_id: String,
    pub name: String,
    pub remote_path: String,
    pub created_at: i64,
}

pub fn list_bookmarks(db_path: &Path, profile_id: Option<&str>) -> Result<Vec<BookmarkRecord>, String> {
    with_read_conn(db_path, |conn| {
        let mut out = Vec::new();
        if let Some(pid) = profile_id {
            let mut stmt = conn
                .prepare_cached("SELECT id, profile_id, name, remote_path, created_at FROM bookmarks WHERE profile_id = ?1 ORDER BY name ASC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![pid], |row| {
                    Ok(BookmarkRecord {
                        id: row.get(0)?,
                        profile_id: row.get(1)?,
                        name: row.get(2)?,
                        remote_path: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                out.push(r.map_err(|e| e.to_string())?);
            }
        } else {
            let mut stmt = conn
                .prepare_cached("SELECT id, profile_id, name, remote_path, created_at FROM bookmarks ORDER BY name ASC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(BookmarkRecord {
                        id: row.get(0)?,
                        profile_id: row.get(1)?,
                        name: row.get(2)?,
                        remote_path: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                out.push(r.map_err(|e| e.to_string())?);
            }
        }
        Ok(out)
    })
}

pub fn set_setting_json(db_path: &Path, key: &str, value_json: &str) -> Result<(), String> {
    set_setting_on(&*open_conn(db_path)?, key, value_json)
}

fn set_setting_on(conn: &Connection, key: &str, value_json: &str) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp_millis();
    conn.prepare_cached(
        "INSERT INTO settings (key, value_json, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    )
    .map_err(|e| e.to_string())?
    .execute(params![key, value_json, now])
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_setting_json(db_path: &Path, key: &str) -> Result<Option<String>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached("SELECT value_json FROM settings WHERE key = ?1")
            .map_err(|e| e.to_string())?;
        stmt.query_row(
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    })
}

/// The proxy password lives in the OS keyring (`ssh::set_proxy_password`); it is never returned from here.
pub fn get_desktop_settings(db_path: &Path) -> Result<DesktopSettings, String> {
    let mut settings = stored_desktop_settings(db_path)?;
    settings.proxy_password = None;
    Ok(settings)
}

/// The stored row as is, including a proxy password written before it moved to the keyring.
pub(crate) fn stored_desktop_settings(db_path: &Path) -> Result<DesktopSettings, String> {
    let raw = get_setting_json(db_path, DESKTOP_SETTINGS_KEY)?;
    match raw {
        Some(value) => serde_json::from_str::<DesktopSettings>(&value)
            .map_err(|e| e.to_string()),
        None => Ok(DesktopSettings::app_defaults()),
    }
}

/// Never writes the proxy password to SQLite.
pub fn set_desktop_settings(db_path: &Path, settings: &DesktopSettings) -> Result<(), String> {
    set_setting_json(db_path, DESKTOP_SETTINGS_KEY, &desktop_settings_json(settings)?)
}

fn desktop_settings_json(settings: &DesktopSettings) -> Result<String, String> {
    serde_json::to_string(&DesktopSettings { proxy_password: None, ..settings.clone() }).map_err(|e| e.to_string())
}

const TASKBAR_PROGRESS_MIGRATED_KEY: &str = "migrated_taskbar_progress_v1";

/// Runs once (marker in `settings`). Before `taskbarProgressEnabled` was read the taskbar bar always showed, and every
/// desktop-settings save stored the old default `false`; a stored `false` is turned on once so existing users keep the
/// bar. A choice made after this runs is kept.
pub fn migrate_taskbar_progress_once(db_path: &Path) -> Result<(), String> {
    if get_setting_json(db_path, TASKBAR_PROGRESS_MIGRATED_KEY)?.is_some() {
        return Ok(());
    }
    let mut stored = stored_desktop_settings(db_path)?;
    if !stored.taskbar_progress_enabled {
        stored.taskbar_progress_enabled = true;
        // Raw write: keeps a proxy password the keyring migration could not move yet.
        let value_json = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
        set_setting_json(db_path, DESKTOP_SETTINGS_KEY, &value_json)?;
    }
    set_setting_json(db_path, TASKBAR_PROGRESS_MIGRATED_KEY, "true")
}

const TRANSFER_SETTINGS_KEY: &str = "transfer_settings";

/// The app-wide transfer settings saved by `transfer_settings_set`; None until the user first saves them.
/// The transfer settings every program with this database starts with: the saved ones, else the app's defaults.
pub fn saved_transfer_settings(db_path: &Path) -> crate::models::TransferSettings {
    get_transfer_settings(db_path).ok().flatten().unwrap_or_else(crate::models::TransferSettings::app_defaults)
}

pub fn get_transfer_settings(db_path: &Path) -> Result<Option<crate::models::TransferSettings>, String> {
    get_setting_json(db_path, TRANSFER_SETTINGS_KEY)?
        .map(|value| serde_json::from_str(&value).map_err(|e| e.to_string()))
        .transpose()
}

pub fn set_transfer_settings(db_path: &Path, settings: &crate::models::TransferSettings) -> Result<(), String> {
    let value_json = serde_json::to_string(settings).map_err(|e| e.to_string())?;
    set_setting_json(db_path, TRANSFER_SETTINGS_KEY, &value_json)
}

pub const WINDOW_STATE_KEY: &str = "window_state";

pub fn get_window_state(db_path: &Path) -> Result<crate::models::WindowState, String> {
    let raw = get_setting_json(db_path, WINDOW_STATE_KEY)?;
    match raw {
        Some(value) => serde_json::from_str::<crate::models::WindowState>(&value)
            .map_err(|e| e.to_string()),
        None => Ok(crate::models::WindowState::default()),
    }
}

pub fn save_window_state(db_path: &Path, state: &crate::models::WindowState) -> Result<(), String> {
    let value_json = serde_json::to_string(state).map_err(|e| e.to_string())?;
    set_setting_json(db_path, WINDOW_STATE_KEY, &value_json)
}

pub const BACKUP_SCHEMA_VERSION: u32 = 1;

pub fn migrate_backup_payload(payload: &mut crate::models::DesktopBackupPayload) {
    if payload.version == 0 {
        payload.version = 1;
    }
}

pub fn export_backup(db_path: &Path) -> Result<crate::models::DesktopBackupPayload, String> {
    let profiles = list_profiles(db_path)?;
    let mut settings = get_desktop_settings(db_path)?;
    let window_state = get_window_state(db_path).ok();
    let custom_themes_json = get_setting_json(db_path, "custom_themes")
        .ok()
        .flatten()
        .or_else(|| settings.custom_themes_json.clone());
    let hidden_themes_json = get_setting_json(db_path, "hidden_themes")
        .ok()
        .flatten()
        .or_else(|| settings.hidden_themes_json.clone());
    let bookmarks_json = get_setting_json(db_path, "bookmarks")
        .ok()
        .flatten()
        .or_else(|| settings.bookmarks_json.clone());

    if settings.custom_themes_json.is_none() {
        settings.custom_themes_json = custom_themes_json.clone();
    }
    if settings.hidden_themes_json.is_none() {
        settings.hidden_themes_json = hidden_themes_json.clone();
    }
    if settings.bookmarks_json.is_none() {
        settings.bookmarks_json = bookmarks_json.clone();
    }
    let folders = crate::profile_tree::folders_list(db_path).ok();

    Ok(crate::models::DesktopBackupPayload {
        version: BACKUP_SCHEMA_VERSION,
        exported_at: chrono::Utc::now().timestamp_millis(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        profiles,
        settings,
        window_state,
        custom_themes_json,
        hidden_themes_json,
        bookmarks_json,
        folders,
        transfer_settings: get_transfer_settings(db_path)?,
    })
}

/// Two JSON lists of things with an `id`, or two JSON objects: what is only in `here` stays, the backup's wins.
fn merged_json(here: Option<&str>, backup: Option<&str>) -> Option<String> {
    use serde_json::Value;
    let parse = |text: Option<&str>| text.and_then(|text| serde_json::from_str::<Value>(text).ok());
    match (parse(here), parse(backup)) {
        (Some(Value::Array(here)), Some(Value::Array(mut all))) => {
            let restored: Vec<Value> = all.iter().map(|item| item["id"].clone()).collect();
            all.extend(here.into_iter().filter(|item| !restored.contains(&item["id"])));
            Some(Value::Array(all).to_string())
        }
        (Some(Value::Object(mut here)), Some(Value::Object(backup))) => {
            here.extend(backup);
            Some(Value::Object(here).to_string())
        }
        (here, backup) => backup.or(here).map(|value| value.to_string()),
    }
}

/// Loads a backup, all or nothing. "Replace" removes every connection first. "Merge" brings the connections of the file
/// back to how they were saved and leaves the others alone; one that leads to another server here is added next to it
/// with a new id, so that a saved password never goes to a server the user did not give it to.
pub fn import_backup(
    db_path: &Path,
    payload: &crate::models::DesktopBackupPayload,
    strategy: crate::models::ImportStrategy,
) -> Result<crate::models::ImportSummary, String> {
    if payload.version > BACKUP_SCHEMA_VERSION {
        return Err("This backup was made by a newer version of FireSend. Update FireSend, then load it again.".into());
    }
    let mut clean_payload = payload.clone();
    migrate_backup_payload(&mut clean_payload);

    let mut profiles_needing_credentials = Vec::new();
    let mut imported_count = 0;

    let merge = strategy == crate::models::ImportStrategy::Merge;
    let existing_profiles = if merge { list_profiles(db_path)? } else { Vec::new() };

    // Unconditionally force onboarding_completed = true on every import
    let mut imported_settings = clean_payload.settings.clone();
    imported_settings.onboarding_completed = true;
    let here = if merge { get_desktop_settings(db_path)? } else { DesktopSettings::default() };
    let restored = |here: &Option<String>, backup: &Option<String>, in_settings: &Option<String>| {
        merged_json(here.as_deref(), backup.as_ref().or(in_settings.as_ref()).map(String::as_str))
    };
    imported_settings.custom_themes_json =
        restored(&here.custom_themes_json, &clean_payload.custom_themes_json, &clean_payload.settings.custom_themes_json);
    imported_settings.hidden_themes_json = clean_payload.hidden_themes_json.clone().or(imported_settings.hidden_themes_json);
    imported_settings.bookmarks_json = restored(&here.bookmarks_json, &clean_payload.bookmarks_json, &clean_payload.settings.bookmarks_json);

    {
        let db = open_conn(db_path)?;
        ensure_optional_column(&db, "profiles", "protocol TEXT")?;
        ensure_optional_column(&db, "profiles", "proxy_jump TEXT")?;
        ensure_optional_column(&db, "profiles", "identity_file TEXT")?;
        ensure_optional_column(&db, "profiles", "folder_id TEXT REFERENCES profile_folders(id) ON DELETE SET NULL")?;
        crate::profile_tree::migrate_profile_folders_and_tags(&db)?;
        // A folder may come before its parent.
        let conn = db.unchecked_transaction().map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA defer_foreign_keys = ON").map_err(|e| e.to_string())?;

        if !merge {
            conn.execute_batch("DELETE FROM profiles; DELETE FROM profile_folders; DELETE FROM profile_tags;").map_err(|e| e.to_string())?;
        }
        for f in clean_payload.folders.iter().flatten() {
            conn.execute(
                "INSERT OR IGNORE INTO profile_folders (id, name, parent_id, sort_order, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![f.id, f.name, f.parent_id, f.sort_order, f.created_at],
            )
            .map_err(|e| e.to_string())?;
        }

        for p in &clean_payload.profiles {
            let same_id = existing_profiles.iter().find(|known| known.id == p.id);
            // With the kind of server: a saved password must not go out unencrypted because of a file.
            let kind = |p: &ProfileRecord| p.protocol.clone().filter(|p| crate::remote::PROTOCOLS.contains(&p.as_str()));
            let way = |p: &ProfileRecord| (p.host.to_lowercase(), p.port, p.username.clone(), p.proxy_jump.clone(), kind(p));
            let restored = same_id.is_some_and(|known| way(known) == way(p));
            let id = if restored || same_id.is_none() { p.id.clone() } else { Uuid::new_v4().to_string() };
            let name = if !restored && existing_profiles.iter().any(|known| known.id != id && known.name.eq_ignore_ascii_case(&p.name)) {
                format!("{} (Imported)", p.name)
            } else {
                p.name.clone()
            };

            let transfer_settings_json = serde_json::to_string(&p.transfer_settings).unwrap_or_else(|_| "{}".to_string());
            // Only a connection brought back in place may meet its own row; twice in the file is a damaged file.
            let in_place = "ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name, auth_kind = excluded.auth_kind, default_remote_path = excluded.default_remote_path,
                    allow_remote_exec = excluded.allow_remote_exec, compression = excluded.compression,
                    transfer_settings_json = excluded.transfer_settings_json, updated_at = excluded.updated_at,
                    protocol = excluded.protocol, identity_file = excluded.identity_file, folder_id = excluded.folder_id";
            let insert = "INSERT INTO profiles (
                    id, name, host, port, username, auth_kind, default_remote_path, allow_remote_exec,
                    compression, transfer_settings_json, created_at, updated_at, protocol, proxy_jump,
                    identity_file, folder_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)";
            conn.execute(
                &if restored { format!("{insert} {in_place}") } else { insert.to_string() },
                params![
                    id,
                    name,
                    p.host,
                    p.port,
                    p.username,
                    p.auth_kind,
                    p.default_remote_path,
                    if p.allow_remote_exec { 1 } else { 0 },
                    p.compression,
                    transfer_settings_json,
                    p.created_at,
                    p.updated_at,
                    p.protocol.as_deref().unwrap_or("sftp"),
                    p.proxy_jump,
                    p.identity_file,
                    p.folder_id,
                ],
            ).map_err(|e| e.to_string())?;

            conn.execute("DELETE FROM profile_tags WHERE profile_id = ?1", params![id]).map_err(|e| e.to_string())?;
            for tag in p.tags.iter().flatten() {
                conn.execute("INSERT OR IGNORE INTO profile_tags (profile_id, tag) VALUES (?1, ?2)", params![id, tag])
                    .map_err(|e| e.to_string())?;
            }

            imported_count += 1;
            let has_key_file = p.auth_kind == "key" && p.identity_file.is_some();
            if !restored && !has_key_file && !p.auth_kind.is_empty() && p.auth_kind != "none" {
                profiles_needing_credentials.push(name);
            }
        }
        // A folder that is not in the file: its connections and subfolders go to the top level.
        conn.execute_batch(
            "UPDATE profile_folders SET parent_id = NULL WHERE parent_id NOT IN (SELECT id FROM profile_folders);
             UPDATE profiles SET folder_id = NULL WHERE folder_id NOT IN (SELECT id FROM profile_folders);",
        )
        .map_err(|e| e.to_string())?;
        set_setting_on(&conn, DESKTOP_SETTINGS_KEY, &desktop_settings_json(&imported_settings)?)?;
        if let Some(window) = &clean_payload.window_state {
            set_setting_on(&conn, WINDOW_STATE_KEY, &serde_json::to_string(window).map_err(|e| e.to_string())?)?;
        }
        conn.commit().map_err(|e| e.to_string())?;
    }

    let custom_themes_count = clean_payload.custom_themes_json.as_ref().map(|raw| {
        serde_json::from_str::<Vec<serde_json::Value>>(raw).map(|v| v.len()).unwrap_or(0)
    }).unwrap_or(0);

    Ok(crate::models::ImportSummary {
        profiles_imported: imported_count,
        settings_restored: true,
        custom_themes_count,
        profiles_needing_credentials,
    })
}

pub fn factory_reset(db_path: &Path) -> Result<(), String> {
    {
        let conn = open_conn(db_path)?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        // Every removed pin gets its `removed` history row in the same transaction (round 21b rule 4).
        tx.execute(
            "INSERT INTO host_key_history (host, key_type, fingerprint, event, source, at)
             SELECT host, key_type, fingerprint, 'removed', 'factory-reset', ?1 FROM host_keys ORDER BY host, key_type",
            params![chrono::Utc::now().timestamp_millis()],
        )
        .map_err(|e| e.to_string())?;
        // All other tables, so a new one is never forgotten.
        let tables = {
            let mut stmt = tx
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> 'host_key_history'")
                .map_err(|e| e.to_string())?;
            let names = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
            names.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        for table in tables {
            tx.execute(&format!("DELETE FROM \"{table}\""), []).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
    }

    let default_settings = crate::models::DesktopSettings::app_defaults();
    set_desktop_settings(db_path, &default_settings)?;
    // The fresh defaults are already current; a later "off" must survive the next start.
    set_setting_json(db_path, TASKBAR_PROGRESS_MIGRATED_KEY, "true")?;
    Ok(())
}

struct QueuedProgressUpdate {
    db_path: std::path::PathBuf,
    profile_id: String,
    item: TransferListItem,
    local_temp: Option<String>,
    remote_temp: Option<String>,
}

/// The newest progress of each transfer that is not in the database yet. The writer takes it only while it has the
/// database, and `upsert_transfer` throws its own away before it asks for the database: so progress never lands after
/// the row that ends a transfer. It would say "running" forever.
static QUEUED_PROGRESS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, QueuedProgressUpdate>>> =
    std::sync::LazyLock::new(Default::default);

fn queued_progress() -> MutexGuard<'static, std::collections::HashMap<String, QueuedProgressUpdate>> {
    QUEUED_PROGRESS.lock().unwrap_or_else(|e| e.into_inner())
}

fn write_queued_progress() {
    loop {
        let Some(db_path) = queued_progress().values().next().map(|update| update.db_path.clone()) else { return };
        let conn = open_conn(&db_path);
        let updates: Vec<_> = queued_progress().extract_if(|_, update| update.db_path == db_path).map(|(_, update)| update).collect();
        if let Ok(mut conn) = conn {
            let _ = execute_upsert_batch_raw(&mut conn, &updates);
        }
    }
}

/// Where the unfinished file of a transfer lies, and what it was started from. One that is done, or has not begun,
/// needs no such row.
fn note_partial_file(conn: &rusqlite::Connection, profile_id: &str, item: &TransferListItem, local_temp_path: Option<&str>, remote_temp_path: Option<&str>) -> Result<(), String> {
    if matches!(item.status.as_str(), "completed" | "skipped") || (local_temp_path, remote_temp_path) == (None, None) {
        let sql = if matches!(item.status.as_str(), "completed" | "skipped") {
            "DELETE FROM transfer_resume WHERE transfer_id = ?1"
        } else {
            "UPDATE transfer_resume SET local_temp_path = NULL, remote_temp_path = NULL WHERE transfer_id = ?1"
        };
        return conn.prepare_cached(sql).and_then(|mut stmt| stmt.execute([&item.id])).map(drop).map_err(|e| e.to_string());
    }
    conn.prepare_cached(
        "INSERT INTO transfer_resume (
            transfer_id, profile_id, direction, final_local_path, final_remote_path, local_temp_path, remote_temp_path,
            bytes_completed, total_size, last_verified_remote_size, hash_mode, attempt_count, last_error, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(transfer_id) DO UPDATE SET
            final_local_path = excluded.final_local_path,
            final_remote_path = excluded.final_remote_path,
            local_temp_path = excluded.local_temp_path,
            remote_temp_path = excluded.remote_temp_path,
            bytes_completed = excluded.bytes_completed,
            total_size = excluded.total_size,
            last_verified_remote_size = excluded.last_verified_remote_size,
            attempt_count = excluded.attempt_count,
            last_error = excluded.last_error,
            updated_at = excluded.updated_at",
    )
    .map_err(|e| e.to_string())?
    .execute(
        params![
            item.id,
            profile_id,
            item.direction,
            item.local_path,
            item.remote_path,
            local_temp_path,
            remote_temp_path,
            item.done as i64,
            item.size as i64,
            item.size as i64,
            "size",
            item.attempts,
            item.error,
            item.updated_at
        ],
    )
    .map_err(|e| e.to_string())
    .map(drop)
}

/// Wakes the thread that writes the progress.
static PROGRESS_WRITER: std::sync::LazyLock<flume::Sender<()>> = std::sync::LazyLock::new(|| {
    let (tx, rx) = flume::bounded(1);
    let _ = std::thread::Builder::new().name("firesend-sqlite-writer".to_string()).spawn(move || {
        while rx.recv().is_ok() {
            write_queued_progress();
        }
    });
    tx
});

fn execute_upsert_transfer_raw(
    conn: &rusqlite::Connection,
    profile_id: &str,
    item: &TransferListItem,
    local_temp_path: Option<&str>,
    remote_temp_path: Option<&str>,
) -> Result<(), String> {
    let indeterminate = item.indeterminate
        || (item.size == 0
            && !matches!(
                item.status.as_str(),
                "completed" | "skipped" | "cancelled" | "permanently_failed"
            ));
    let eta_secs = if item.speed > 0
        && item.size > item.done
        && !indeterminate
        && matches!(item.status.as_str(), "running" | "connecting" | "retry_wait")
    {
        Some(((item.size - item.done) as f64 / item.speed as f64).ceil() as i64)
    } else {
        item.eta_secs
    };
    let completed_at = if matches!(item.status.as_str(), "completed" | "skipped") {
        Some(item.completed_at.unwrap_or(item.updated_at.max(item.started_at)))
    } else {
        item.completed_at
    };
    let duration_ms = if matches!(item.status.as_str(), "completed" | "skipped") {
        completed_at.map(|value| item.duration_ms.unwrap_or((value - item.started_at).max(0)))
    } else {
        item.duration_ms
    };
    let session_label = item
        .session_label
        .clone()
        .or_else(|| item.batch_name.clone())
        .or_else(|| Some(profile_id.to_string()));
    let resume_capable = if item.direction == "down_zip" {
        false
    } else {
        item.resume_capable
    };
    let changed = conn.prepare_cached(
        "INSERT INTO transfer_queue (id, profile_id, direction, name, local_path, remote_path, remote_source_path, source_profile_id, batch_id, batch_name, batch_kind, relative_path, status, size, done, speed, eta_secs, completed_at, duration_ms, indeterminate, session_label, resume_capable, error, attempts, started_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
         ON CONFLICT(id) DO UPDATE SET
            local_path = excluded.local_path,
            remote_path = excluded.remote_path,
            remote_source_path = excluded.remote_source_path,
            source_profile_id = excluded.source_profile_id,
            batch_id = excluded.batch_id,
            batch_name = excluded.batch_name,
            batch_kind = excluded.batch_kind,
            relative_path = excluded.relative_path,
            status = excluded.status,
            size = excluded.size,
            done = excluded.done,
            speed = excluded.speed,
            eta_secs = excluded.eta_secs,
            completed_at = excluded.completed_at,
            duration_ms = CASE WHEN excluded.status IN ('completed', 'skipped') AND transfer_queue.run_started_at IS NOT NULL
                THEN MAX(0, excluded.completed_at - transfer_queue.run_started_at) ELSE excluded.duration_ms END,
            indeterminate = excluded.indeterminate,
            session_label = excluded.session_label,
            resume_capable = excluded.resume_capable,
            error = excluded.error,
            attempts = excluded.attempts,
            updated_at = excluded.updated_at
         WHERE excluded.direction != 'down_zip'
            OR transfer_queue.status NOT IN ('paused', 'cancelled')
            OR excluded.status IN ('queued', 'cancelled', transfer_queue.status)",
    )
    .map_err(|e| e.to_string())?
    .execute(
        params![
            item.id,
            profile_id,
            item.direction,
            item.name,
            item.local_path,
            item.remote_path,
            item.remote_source_path,
            item.source_profile_id,
            item.batch_id,
            item.batch_name,
            item.batch_kind,
            item.relative_path,
            item.status,
            item.size as i64,
            item.done as i64,
            item.speed as i64,
            eta_secs,
            completed_at,
            duration_ms,
            if indeterminate { 1 } else { 0 },
            session_label,
            if resume_capable { 1 } else { 0 },
            item.error,
            item.attempts,
            item.started_at,
            item.updated_at
        ],
    )
    .map_err(|e| e.to_string())?;

    if changed == 0 {
        return Err("__INTERRUPTED__".into());
    }

    note_partial_file(conn, profile_id, item, local_temp_path, remote_temp_path)?;

    if matches!(item.status.as_str(), "completed" | "skipped" | "permanently_failed") {
        let action = match item.status.as_str() {
            "completed" => "transfer_completed",
            "skipped" => "transfer_skipped",
            _ => "transfer_failed",
        };
        let subject = serde_json::json!({
            "transfer_id": item.id,
            "name": item.name,
            "direction": item.direction,
            "local_path": item.local_path,
            "remote_path": item.remote_path,
            "remote_source_path": item.remote_source_path,
            "source_profile_id": item.source_profile_id,
            "size": item.size,
            "done": item.done,
            "error": item.error,
            "batch_kind": item.batch_kind,
        })
        .to_string();
        let history_id = format!("{action}:{}", item.id);
        let created_at = item.completed_at.unwrap_or(item.updated_at.max(item.started_at));
        let added = conn
            .prepare_cached(
                "INSERT OR IGNORE INTO history (id, profile_id, action, subject, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .and_then(|mut add| add.execute(params![history_id, profile_id, action, subject, created_at]));
        // Not at the start only: an app that ran for two hours held 385,000 of them (round 105).
        if added == Ok(1) && conn.last_insert_rowid() % HISTORY_KEPT == 0 {
            let _ = trim_history(conn);
        }
    }

    Ok(())
}

fn execute_upsert_batch_raw(
    conn: &mut rusqlite::Connection,
    updates: &[QueuedProgressUpdate],
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for update in updates {
        let _ = execute_upsert_transfer_raw(
            &tx,
            &update.profile_id,
            &update.item,
            update.local_temp.as_deref(),
            update.remote_temp.as_deref(),
        );
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn enqueue_transfer_progress_upsert(
    db_path: &Path,
    profile_id: &str,
    item: &TransferListItem,
    local_temp: Option<&str>,
    remote_temp: Option<&str>,
) {
    let update = QueuedProgressUpdate {
        db_path: db_path.to_path_buf(),
        profile_id: profile_id.to_string(),
        item: item.clone(),
        local_temp: local_temp.map(|s| s.to_string()),
        remote_temp: remote_temp.map(|s| s.to_string()),
    };
    queued_progress().insert(item.id.clone(), update);
    let _ = PROGRESS_WRITER.try_send(()); // full: it is about to look anyway
}

pub fn upsert_transfer(
    db_path: &Path,
    profile_id: &str,
    item: &TransferListItem,
    local_temp_path: Option<&str>,
    remote_temp_path: Option<&str>,
) -> Result<(), String> {
    queued_progress().remove(&item.id);
    let (tx, rx) = flume::bounded(1);
    ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner()).push(RowWrite {
        db_path: db_path.to_path_buf(),
        profile_id: profile_id.to_string(),
        item: item.clone(),
        local_temp: local_temp_path.map(str::to_string),
        remote_temp: remote_temp_path.map(str::to_string),
        done: tx.clone(),
    });
    let conn = open_conn(db_path).inspect_err(|_| {
        ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner()).retain(|write| !write.done.same_channel(&tx));
    })?;
    if let Ok(result) = rx.try_recv() {
        return result; // the thread that had the database before wrote this row with its own
    }
    let writes: Vec<RowWrite> = {
        let mut waiting = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        waiting.extract_if(.., |write| write.db_path == db_path).collect()
    };
    write_rows(&conn, &writes);
    drop(conn);
    rx.recv().map_err(|e| e.to_string())?
}

/// A row that waits for the database. Whoever gets the database next writes all that wait in one commit: with many
/// small files at a time, a commit per row kept the transfers waiting for each other.
struct RowWrite {
    db_path: std::path::PathBuf,
    profile_id: String,
    item: TransferListItem,
    local_temp: Option<String>,
    remote_temp: Option<String>,
    done: flume::Sender<Result<(), String>>,
}

static ROW_WRITES: Mutex<Vec<RowWrite>> = Mutex::new(Vec::new());

fn write_rows(conn: &Connection, writes: &[RowWrite]) {
    let run = |tx: &Connection, write: &RowWrite| {
        execute_upsert_transfer_raw(tx, &write.profile_id, &write.item, write.local_temp.as_deref(), write.remote_temp.as_deref())
    };
    // Queue row, resume row and history entry of a transfer: never half of them.
    let together = || -> Result<(), String> {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for write in writes {
            run(&tx, write)?;
        }
        tx.commit().map_err(|e| e.to_string())
    };
    if writes.len() > 1 && together().is_ok() {
        for write in writes {
            let _ = write.done.send(Ok(()));
        }
        return;
    }
    // Alone, or one of them failed: each in a commit of its own, so it fails alone.
    for write in writes {
        let alone = || -> Result<(), String> {
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            run(&tx, write)?;
            tx.commit().map_err(|e| e.to_string())
        };
        let _ = write.done.send(alone());
    }
}

/// `upsert_transfer` for new rows, all in one transaction (a folder scan queues up to 128 at a time).
pub fn upsert_new_transfers(db_path: &Path, profile_id: &str, items: &[TransferListItem]) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for item in items {
        execute_upsert_transfer_raw(&tx, profile_id, item, item.local_temp_path.as_deref(), item.remote_temp_path.as_deref())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn upsert_transfers_batch(
    db_path: &Path,
    profile_id: &str,
    items: &[TransferListItem],
) -> Result<(), String> {
    upsert_transfers_batch_with_mcp_roots(db_path, profile_id, items, None)
}

/// `upsert_transfers_batch`; with `mcp_roots` (items queued by an MCP tool) the roots are stored in the same
/// transaction, so the engine never sees such an item queued without them.
pub fn upsert_transfers_batch_with_mcp_roots(
    db_path: &Path,
    profile_id: &str,
    items: &[TransferListItem],
    mcp_roots: Option<&crate::mcp::security::McpLocalRoots>,
) -> Result<(), String> {
    upsert_queued_transfers(db_path, profile_id, items, mcp_roots, None, false)
}

/// The direction tells whether upload_conflict_policy protects the local download or the remote upload.
/// `keep_mtime`: a download that takes the server's file time (sync, see `transfer::download::kept_mtime`).
pub fn upsert_queued_transfers(
    db_path: &Path,
    profile_id: &str,
    items: &[TransferListItem],
    mcp_roots: Option<&crate::mcp::security::McpLocalRoots>,
    upload_conflict_policy: Option<&str>,
    keep_mtime: bool,
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let roots_json = mcp_roots.map(serde_json::to_string).transpose().map_err(|e| e.to_string())?;
    let mut conn = open_conn(db_path)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    {
        let mut queue_stmt = tx
            .prepare_cached(
                "INSERT INTO transfer_queue (id, profile_id, direction, name, local_path, remote_path, remote_source_path, source_profile_id, batch_id, batch_name, batch_kind, relative_path, status, size, done, speed, eta_secs, completed_at, duration_ms, indeterminate, session_label, resume_capable, error, attempts, started_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
                 ON CONFLICT(id) DO UPDATE SET
                    local_path = excluded.local_path,
                    remote_path = excluded.remote_path,
                    remote_source_path = excluded.remote_source_path,
                    source_profile_id = excluded.source_profile_id,
                    batch_id = excluded.batch_id,
                    batch_name = excluded.batch_name,
                    batch_kind = excluded.batch_kind,
                    relative_path = excluded.relative_path,
                    status = excluded.status,
                    size = excluded.size,
                    done = excluded.done,
                    speed = excluded.speed,
                    eta_secs = excluded.eta_secs,
                    completed_at = excluded.completed_at,
                    duration_ms = CASE WHEN excluded.status IN ('completed', 'skipped') AND transfer_queue.run_started_at IS NOT NULL
                THEN MAX(0, excluded.completed_at - transfer_queue.run_started_at) ELSE excluded.duration_ms END,
                    indeterminate = excluded.indeterminate,
                    session_label = excluded.session_label,
                    resume_capable = excluded.resume_capable,
                    error = excluded.error,
                    attempts = excluded.attempts,
                    updated_at = excluded.updated_at",
            )
            .map_err(|e| e.to_string())?;

        for item in items {
            let indeterminate = item.indeterminate
                || (item.size == 0
                    && !matches!(
                        item.status.as_str(),
                        "completed" | "cancelled" | "permanently_failed"
                    ));
            let eta_secs = if item.speed > 0
                && item.size > item.done
                && !indeterminate
                && matches!(item.status.as_str(), "running" | "connecting" | "retry_wait")
            {
                Some(((item.size - item.done) as f64 / item.speed as f64).ceil() as i64)
            } else {
                item.eta_secs
            };
            let completed_at = if matches!(item.status.as_str(), "completed" | "skipped") {
                Some(item.completed_at.unwrap_or(item.updated_at.max(item.started_at)))
            } else {
                item.completed_at
            };
            let duration_ms = if matches!(item.status.as_str(), "completed" | "skipped") {
                completed_at.map(|value| item.duration_ms.unwrap_or((value - item.started_at).max(0)))
            } else {
                item.duration_ms
            };
            let session_label = item
                .session_label
                .clone()
                .or_else(|| item.batch_name.clone())
                .or_else(|| Some(profile_id.to_string()));
            let resume_capable = if item.direction == "down_zip" {
                false
            } else {
                item.resume_capable
            };

            queue_stmt
                .execute(params![
                    item.id,
                    profile_id,
                    item.direction,
                    item.name,
                    item.local_path,
                    item.remote_path,
                    item.remote_source_path,
                    item.source_profile_id,
                    item.batch_id,
                    item.batch_name,
                    item.batch_kind,
                    item.relative_path,
                    item.status,
                    item.size as i64,
                    item.done as i64,
                    item.speed as i64,
                    eta_secs,
                    completed_at,
                    duration_ms,
                    if indeterminate { 1 } else { 0 },
                    session_label,
                    if resume_capable { 1 } else { 0 },
                    item.error,
                    item.attempts,
                    item.started_at,
                    item.updated_at
                ])
                .map_err(|e| e.to_string())?;

            note_partial_file(&tx, profile_id, item, item.local_temp_path.as_deref(), item.remote_temp_path.as_deref())?;
        }
        if let Some(roots) = &roots_json {
            let mut roots_stmt = tx
                .prepare_cached("UPDATE transfer_queue SET mcp_local_roots = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for item in items {
                roots_stmt.execute(params![roots, item.id]).map_err(|e| e.to_string())?;
            }
        }
        if let Some(policy) = upload_conflict_policy {
            let mut policy_stmt = tx
                .prepare_cached("UPDATE transfer_queue SET upload_conflict_policy = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for item in items {
                policy_stmt.execute(params![policy, item.id]).map_err(|e| e.to_string())?;
            }
        }
        if keep_mtime {
            let mut keep_stmt = tx
                .prepare_cached("UPDATE transfer_queue SET keep_mtime = 1 WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for item in items {
                keep_stmt.execute(params![item.id]).map_err(|e| e.to_string())?;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_transfer_upload_conflict_policy(db_path: &Path, transfer_id: &str) -> Result<Option<String>, String> {
    with_read_conn(db_path, |conn| {
        conn.query_row("SELECT upload_conflict_policy FROM transfer_queue WHERE id = ?1", params![transfer_id], |row| row.get(0))
            .optional()
            .map(Option::flatten)
            .map_err(|e| e.to_string())
    })
}

/// Whether a download was queued to take the server's file time.
pub fn transfer_keeps_mtime(db_path: &Path, transfer_id: &str) -> bool {
    with_read_conn(db_path, |conn| {
        conn.query_row("SELECT keep_mtime FROM transfer_queue WHERE id = ?1", params![transfer_id], |row| row.get(0))
            .map_err(|e| e.to_string())
    })
    .unwrap_or(false)
}

/// The MCP folder limits a transfer was queued under; `None` for GUI transfers and unknown ids. A stored value
/// that cannot be read is an error, so the engine refuses rather than running unchecked.
pub fn get_transfer_mcp_roots(
    db_path: &Path,
    transfer_id: &str,
) -> Result<Option<crate::mcp::security::McpLocalRoots>, String> {
    let raw: Option<String> = with_read_conn(db_path, |conn| {
        conn.query_row("SELECT mcp_local_roots FROM transfer_queue WHERE id = ?1", params![transfer_id], |row| row.get(0))
            .optional()
            .map(Option::flatten)
            .map_err(|e| e.to_string())
    })?;
    raw.map(|json| serde_json::from_str(&json).map_err(|e| format!("Stored MCP folder limits cannot be read: {e}")))
        .transpose()
}

fn map_transfer_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TransferListItem> {
    Ok(TransferListItem {
        id: row.get(0)?,
        profile_id: row.get(1)?,
        name: row.get(2)?,
        direction: row.get(3)?,
        status: row.get(4)?,
        local_path: row.get(5)?,
        remote_path: row.get(6)?,
        remote_source_path: row.get(7)?,
        source_profile_id: row.get(8)?,
        batch_id: row.get(9)?,
        batch_name: row.get(10)?,
        batch_kind: row.get(11)?,
        relative_path: row.get(12)?,
        local_temp_path: row.get(13)?,
        remote_temp_path: row.get(14)?,
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: None,
        scheduler_lane: None,
        size: row.get::<_, i64>(15)? as u64,
        done: row.get::<_, i64>(16)? as u64,
        speed: row.get::<_, i64>(17)? as u64,
        eta_secs: row.get(18)?,
        completed_at: row.get(19)?,
        duration_ms: row.get(20)?,
        indeterminate: row.get::<_, i64>(21)? != 0,
        session_label: row.get(22)?,
        resume_capable: row.get::<_, i64>(23)? != 0,
        error: row.get(24)?,
        attempts: row.get(25)?,
        started_at: row.get(26)?,
        updated_at: row.get(27)?,
    })
}

/// The 200 newest rows, for display. Commands that act on the queue use `list_unfinished_transfers` or `get_transfer`.
pub fn list_transfers(db_path: &Path) -> Result<Vec<TransferListItem>, String> {
    select_transfers(db_path, "ORDER BY q.updated_at DESC, q.started_at DESC, q.id DESC LIMIT 200")
}

/// Copies between two servers that run now.
pub fn count_active_relays(db_path: &Path) -> Result<usize, String> {
    let sql = "SELECT COUNT(*) FROM transfer_queue WHERE status IN ('running', 'connecting', 'finalizing') AND direction = 'remote_relay'";
    with_read_conn(db_path, |conn| conn.prepare_cached(sql).and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i64>(0))).map(|n| n as usize).map_err(|e| e.to_string()))
}

// The queries of the page's lists and of each start of a batch. They name the statuses they want: with NOT IN, SQLite reads
// every transfer there ever was (415,000 finished ones: 0.2 to 1.5 s for each).
const UNFINISHED: &str = "WHERE q.status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused') ORDER BY q.started_at, q.rowid";
const TO_START: &str = "SELECT EXISTS (SELECT 1 FROM transfer_queue
     WHERE status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused', 'permanently_failed', 'cancelled') AND ?1 IN (profile_id, source_profile_id))";
const ANY_UNFINISHED: &str = "SELECT 1 FROM transfer_queue WHERE status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused') LIMIT 1";
// "+profile_id": among what waits, not among all this server ever had.
const NEXT_SMALL: &str = "SELECT remote_path, size FROM transfer_queue
     WHERE +profile_id = ?1 AND direction = 'down' AND size BETWEEN 1 AND ?2 AND done = 0
       AND status IN ('queued', CASE WHEN ?3 THEN 'connecting' END)
     ORDER BY started_at ASC, rowid ASC LIMIT 1000";
const FINISHED_SINCE: &str = "SELECT TOTAL(size) FROM transfer_queue INDEXED BY idx_transfer_queue_finished
     WHERE updated_at >= ?1 AND status IN ('completed', 'skipped') AND COALESCE(batch_kind, '') NOT IN ('folder_upload_lazy', 'folder_download_lazy')";
const FINISHED_STAMP: &str = "SELECT (SELECT COUNT(*) FROM transfer_queue WHERE status IN ('completed', 'skipped')) || ' ' ||
     COALESCE((SELECT updated_at || ' ' || id FROM transfer_queue INDEXED BY idx_transfer_queue_finished WHERE status IN ('completed', 'skipped')
               ORDER BY updated_at DESC, started_at DESC, id DESC LIMIT 1), '')";

/// Every row that has not ended, oldest first.
pub fn list_unfinished_transfers(db_path: &Path) -> Result<Vec<TransferListItem>, String> {
    select_transfers(db_path, UNFINISHED)
}

/// Whether a transfer that can still be started, or started again, goes to or from this saved server.
pub fn has_transfers_to_start(db_path: &Path, profile_id: &str) -> Result<bool, String> {
    with_read_conn(db_path, |conn| conn.query_row(TO_START, [profile_id], |row| row.get(0)).map_err(|e| e.to_string()))
}

/// Every row that left a partial file, whatever its status.
pub fn list_transfers_with_temps(db_path: &Path) -> Result<Vec<TransferListItem>, String> {
    select_transfers(db_path, "WHERE r.local_temp_path IS NOT NULL OR r.remote_temp_path IS NOT NULL")
}

/// The queue in numbers, all rows: how many of each status and direction, and their size, done and speed.
pub struct TransferTotals {
    pub profile_id: String,
    pub status: String,
    pub direction: String,
    pub count: u64,
    pub size: u64,
    pub done: u64,
    pub speed: u64,
}

/// Every transfer that is not finished well (finished ones are many, and their bytes are in the history).
pub fn unfinished_transfer_totals(db_path: &Path) -> Result<Vec<TransferTotals>, String> {
    query_rows(
        db_path,
        "SELECT status, direction, COUNT(*), TOTAL(size), TOTAL(done), TOTAL(speed), profile_id FROM transfer_queue
         WHERE status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused', 'permanently_failed')
         GROUP BY status, direction, profile_id",
        |row| {
            let number = |i: usize| row.get::<_, f64>(i).map(|value| value.max(0.0) as u64);
            Ok(TransferTotals {
                status: row.get(0)?,
                direction: row.get(1)?,
                count: row.get::<_, i64>(2)? as u64,
                size: number(3)?,
                done: number(4)?,
                speed: number(5)?,
                profile_id: row.get(6)?,
            })
        },
    )
}

/// Bytes of the transfers that finished since `since` (ms).
pub fn finished_bytes_since(db_path: &Path, since: i64) -> u64 {
    with_read_conn(db_path, |conn| conn.query_row(FINISHED_SINCE, [since], |row| row.get::<_, f64>(0)).map_err(|err| err.to_string()))
        .map_or(0, |bytes| bytes.max(0.0) as u64)
}

/// How many transfers have each status, all rows.
pub fn transfer_status_counts(db_path: &Path) -> Result<Vec<(String, u64)>, String> {
    query_rows(db_path, "SELECT status, COUNT(*) FROM transfer_queue GROUP BY status", |row| {
        Ok((row.get(0)?, row.get::<_, i64>(1)? as u64))
    })
}

/// `sql`: fixed text only. Read connection.
pub(crate) fn query_rows<T>(
    db_path: &Path,
    sql: &str,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn.prepare_cached(sql).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], map).map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    })
}

/// `tail`: the WHERE / ORDER BY / LIMIT part, fixed text only.
fn select_transfers(db_path: &Path, tail: &str) -> Result<Vec<TransferListItem>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                &format!("SELECT
                  q.id,
                  q.profile_id,
                  q.name,
                  q.direction,
                  q.status,
                  q.local_path,
                  q.remote_path,
                  q.remote_source_path,
                  q.source_profile_id,
                  q.batch_id,
                  q.batch_name,
                  q.batch_kind,
                  q.relative_path,
                  r.local_temp_path,
                  r.remote_temp_path,
                  q.size,
                  q.done,
                  q.speed,
                  q.eta_secs,
                  q.completed_at,
                  q.duration_ms,
                  q.indeterminate,
                  q.session_label,
                  q.resume_capable,
                  q.error,
                  q.attempts,
                  q.started_at,
                  q.updated_at
                 FROM transfer_queue q
                 LEFT JOIN transfer_resume r ON r.transfer_id = q.id
                 {tail}"),
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt.query_map([], map_transfer_row).map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    })
}

pub fn get_transfer(db_path: &Path, id: &str) -> Result<Option<TransferListItem>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT
                  q.id, q.profile_id, q.name, q.direction, q.status,
                  q.local_path, q.remote_path, q.remote_source_path, q.source_profile_id,
                  q.batch_id, q.batch_name, q.batch_kind, q.relative_path,
                  r.local_temp_path, r.remote_temp_path,
                  q.size, q.done, q.speed, q.eta_secs, q.completed_at,
                  q.duration_ms, q.indeterminate, q.session_label,
                  q.resume_capable, q.error, q.attempts, q.started_at, q.updated_at
                 FROM transfer_queue q
                 LEFT JOIN transfer_resume r ON r.transfer_id = q.id
                 WHERE q.id = ?1",
            )
            .map_err(|e| e.to_string())?;

        stmt.query_row(params![id], map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())
    })
}

pub fn list_transfers_paginated(
    db_path: &Path,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<(Vec<TransferListItem>, Option<String>), String> {
    with_read_conn(db_path, |conn| {
        let limit_val = limit.unwrap_or(200).clamp(1, 1000);
        let parsed_cursor: Option<(i64, String)> = cursor.and_then(|c| {
            let mut parts = c.splitn(2, ':');
            let updated_at = parts.next()?.parse::<i64>().ok()?;
            let id = parts.next()?.to_string();
            Some((updated_at, id))
        });

        let mut out = Vec::new();
        if let Some((cur_updated_at, cur_id)) = parsed_cursor {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT
                      q.id, q.profile_id, q.name, q.direction, q.status,
                      q.local_path, q.remote_path, q.remote_source_path, q.source_profile_id,
                      q.batch_id, q.batch_name, q.batch_kind, q.relative_path,
                      r.local_temp_path, r.remote_temp_path,
                      q.size, q.done, q.speed, q.eta_secs, q.completed_at,
                      q.duration_ms, q.indeterminate, q.session_label,
                      q.resume_capable, q.error, q.attempts, q.started_at, q.updated_at
                     FROM transfer_queue q
                     LEFT JOIN transfer_resume r ON r.transfer_id = q.id
                     WHERE (q.updated_at < ?1) OR (q.updated_at = ?1 AND q.id < ?2)
                     ORDER BY q.updated_at DESC, q.id DESC
                     LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cur_updated_at, cur_id, limit_val as i64], map_transfer_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
        } else {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT
                      q.id, q.profile_id, q.name, q.direction, q.status,
                      q.local_path, q.remote_path, q.remote_source_path, q.source_profile_id,
                      q.batch_id, q.batch_name, q.batch_kind, q.relative_path,
                      r.local_temp_path, r.remote_temp_path,
                      q.size, q.done, q.speed, q.eta_secs, q.completed_at,
                      q.duration_ms, q.indeterminate, q.session_label,
                      q.resume_capable, q.error, q.attempts, q.started_at, q.updated_at
                     FROM transfer_queue q
                     LEFT JOIN transfer_resume r ON r.transfer_id = q.id
                     ORDER BY q.updated_at DESC, q.id DESC
                     LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![limit_val as i64], map_transfer_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
        }

        let next_cursor = if out.len() == limit_val {
            out.last().map(|item| format!("{}:{}", item.updated_at, item.id))
        } else {
            None
        };

        Ok((out, next_cursor))
    })
}

/// Rows with work left that `list_active_transfers` returns at most; `transfer_queue_summary` counts all of them.
pub const ACTIVE_LIST_LIMIT: usize = 1000;

/// The transfers at work, stopped or next in the queue (`ACTIVE_LIST_LIMIT` at most) and the newest failed ones. The
/// page polls it, so it reads on a read connection (never waits for the engine's writes) and not the whole queue: a
/// folder of 10,000 files was 7 MB a poll.
pub fn list_active_transfers(db_path: &Path) -> Result<Vec<TransferListItem>, String> {
    select_transfers(db_path, &active_tail())
}

fn active_tail() -> String {
    format!(
        "WHERE q.id IN (SELECT id FROM (
                SELECT id FROM transfer_queue
                WHERE status IN ('connecting', 'running', 'retry_wait', 'finalizing', 'paused')
                ORDER BY updated_at DESC LIMIT {ACTIVE_LIST_LIMIT})
            UNION ALL SELECT id FROM (
                SELECT id FROM transfer_queue WHERE status = 'queued' ORDER BY started_at, rowid LIMIT {ACTIVE_LIST_LIMIT})
            LIMIT {ACTIVE_LIST_LIMIT})
            OR q.id IN (SELECT id FROM transfer_queue WHERE status = 'permanently_failed'
                        ORDER BY updated_at DESC, started_at DESC, id DESC LIMIT 2500)
         ORDER BY q.updated_at DESC, q.started_at DESC, q.id DESC"
    )
}

/// How many transfers have work left or failed, and the totals of every folder with work left.
pub fn transfer_queue_summary(db_path: &Path) -> Result<crate::models::TransferQueueSummary, String> {
    let mut summary = crate::models::TransferQueueSummary::default();
    for row in unfinished_transfer_totals(db_path)? {
        if row.status == "permanently_failed" {
            summary.failed += row.count;
        } else {
            summary.live += row.count;
            summary.live_bytes_left += row.size.saturating_sub(row.done);
        }
    }
    // The row that stands for a folder still being read is no file.
    summary.folders = query_rows(
        db_path,
        "SELECT batch_id, COUNT(*), SUM(status IN ('completed', 'skipped')), SUM(status = 'permanently_failed'), TOTAL(size),
                TOTAL(CASE WHEN status IN ('completed', 'skipped') THEN size ELSE done END)
         FROM transfer_queue
         WHERE batch_id IN (SELECT batch_id FROM transfer_queue
                            WHERE status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused'))
           AND status <> 'cancelled' AND COALESCE(batch_kind, '') NOT IN ('folder_upload_lazy', 'folder_download_lazy')
         GROUP BY batch_id",
        |row| {
            let bytes = |i: usize| row.get::<_, f64>(i).map(|value| value.max(0.0) as u64);
            Ok(crate::models::TransferFolderTotals {
                batch_id: row.get(0)?,
                files: row.get::<_, i64>(1)? as u64,
                done_files: row.get::<_, i64>(2)? as u64,
                failed_files: row.get::<_, i64>(3)? as u64,
                size: bytes(4)?,
                done_bytes: bytes(5)?,
            })
        },
    )?;
    summary.finished = with_read_conn(db_path, |conn| {
        conn.prepare_cached(FINISHED_STAMP).and_then(|mut stmt| stmt.query_row([], |row| row.get(0))).map_err(|e| e.to_string())
    })?;
    // A folder joins the finished ones when its last file ends in any way, also cancelled, and leaves them on a retry.
    for folder in &summary.folders {
        summary.finished.push(' ');
        summary.finished.push_str(&folder.batch_id);
    }
    Ok(summary)
}

/// Whether another folder is being read for the queue right now.
pub fn other_folder_scans(db_path: &Path, own: &str) -> Result<bool, String> {
    with_read_conn(db_path, |conn| {
        let sql = "SELECT EXISTS(SELECT 1 FROM transfer_queue WHERE status IN ('connecting', 'running') AND id <> ?1
                   AND batch_kind IN ('folder_upload_lazy', 'folder_download_lazy'))";
        conn.prepare_cached(sql).and_then(|mut stmt| stmt.query_row([own], |row| row.get(0))).map_err(|e| e.to_string())
    })
}

/// The ids of every transfer in these folder rows, listed or not.
pub fn transfer_ids_in_status(db_path: &Path, statuses: &[&str]) -> Result<Vec<String>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn.prepare_cached("SELECT id FROM transfer_queue WHERE status = ?1").map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        for status in statuses {
            for id in stmt.query_map([status], |row| row.get(0)).map_err(|e| e.to_string())? {
                ids.push(id.map_err(|e| e.to_string())?);
            }
        }
        Ok(ids)
    })
}

pub fn transfer_ids_in_folders(db_path: &Path, folders: &[crate::models::TransferFolderRef]) -> Result<Vec<String>, String> {
    with_read_conn(db_path, |conn| {
        let mut stmt = conn
            .prepare_cached("SELECT id, COALESCE(batch_name, ''), COALESCE(relative_path, '') FROM transfer_queue WHERE batch_id = ?1")
            .map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        for folder in folders {
            let below = folder.path.trim_matches('/');
            let rows = stmt
                .query_map([&folder.batch_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, name, relative) = row.map_err(|e| e.to_string())?;
                // Some rows keep the folder's own name in front, as the page's tree also allows.
                let relative = relative.strip_prefix(&format!("{}/", name.trim_matches('/'))).unwrap_or(&relative);
                if below.is_empty() || relative.strip_prefix(below).is_some_and(|rest| rest.starts_with('/')) {
                    ids.push(id);
                }
            }
        }
        Ok(ids)
    })
}

/// The page keeps the newest `MAX_COMPLETED_TRANSFERS` (App.jsx) finished rows by update time; keep both at 2,500.
pub const COMPLETED_LIST_LIMIT: usize = 2500;

/// The newest `COMPLETED_LIST_LIMIT` finished rows by update time, shown in completion order. The page polls it every
/// 1.8 s: with 20,000 finished rows the whole list was 10-16 MB a poll, read while holding the write lock.
pub fn list_completed_transfers(db_path: &Path) -> Result<Vec<TransferListItem>, String> {
    let mut rows = select_transfers(db_path, &completed_tail())?;
    // The row of a folder is finished once the folder has been read. It is shown when its files are, with their size
    // and the time up to the last of them.
    let mut open = std::collections::HashSet::new();
    for row in rows.iter_mut().filter(|row| crate::transfer::queue::is_lazy_marker(row)) {
        let (live, size, last, files) = with_read_conn(db_path, |conn| {
            conn.prepare_cached(
                "SELECT COALESCE(SUM(status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused')), 0),
                        TOTAL(CASE WHEN status = 'completed' THEN size END), COALESCE(MAX(completed_at), 0),
                        COALESCE(SUM(status IN ('completed', 'skipped')), 0)
                 FROM transfer_queue WHERE batch_id = ?1 AND id <> ?2",
            )
            .and_then(|mut files| {
                files.query_row(params![row.batch_id, row.id], |found| Ok((found.get::<_, i64>(0)?, found.get::<_, f64>(1)?, found.get::<_, i64>(2)?, found.get::<_, i64>(3)?)))
            })
            .map_err(|e| e.to_string())
        })?;
        if live > 0 {
            open.insert(row.id.clone());
            continue;
        }
        let read_at = row.completed_at.unwrap_or(row.updated_at);
        let end = last.max(read_at);
        (row.size, row.done) = (size as u64, size as u64);
        row.folder_files = Some(files as u64);
        row.duration_ms = Some(end - read_at + row.duration_ms.unwrap_or(0));
        row.completed_at = Some(end);
        row.updated_at = row.updated_at.max(end); // the page keeps the newest by this
    }
    rows.retain(|row| !open.contains(&row.id));
    Ok(rows)
}

/// A folder that was read long before its last files are through still belongs to them. "+status": look the folders' rows up
/// by their batch, not among everything that ever finished.
fn completed_tail() -> String {
    let newest = format!(
        "FROM transfer_queue INDEXED BY idx_transfer_queue_finished WHERE status IN ('completed', 'skipped')
         ORDER BY updated_at DESC, started_at DESC LIMIT {COMPLETED_LIST_LIMIT}"
    );
    format!(
        "WHERE q.id IN (SELECT id {newest})
            OR q.id IN (SELECT id FROM transfer_queue
                        WHERE batch_id IN (SELECT batch_id {newest})
                          AND batch_kind IN ('folder_upload_lazy', 'folder_download_lazy') AND +status IN ('completed', 'skipped'))
         ORDER BY COALESCE(q.completed_at, q.updated_at) DESC, q.started_at DESC"
    )
}

/// Takes the oldest queued transfer the caps allow. Runs once per file, so it must not read the whole queue: the
/// `(status, started_at)` index gives the rows in this order.
const CLAIM_SQL: &str = "UPDATE transfer_queue SET status = 'connecting', updated_at = ?1,
       run_started_at = CASE WHEN done > 0 OR attempts > 0 THEN COALESCE(run_started_at, ?1) ELSE ?1 END
     WHERE id = (
       SELECT q.id FROM transfer_queue q
       WHERE q.status = 'queued'
         AND NOT (?2 > 0 AND q.direction IN ('down', 'down_zip') AND (
           SELECT COUNT(*) FROM transfer_queue a
           WHERE a.status IN ('connecting', 'running', 'finalizing') AND a.direction IN ('down', 'down_zip')
         ) >= ?2)
         AND NOT (?3 > 0 AND q.direction = 'up' AND (
           SELECT COUNT(*) FROM transfer_queue a
           WHERE a.status IN ('connecting', 'running', 'finalizing') AND a.direction = 'up'
         ) >= ?3)
       ORDER BY q.started_at ASC, q.rowid ASC LIMIT 1)
       AND status = 'queued'
     RETURNING id";

/// The oldest transfers that wait, in the order of `CLAIM_SQL`.
pub fn waiting_transfers(db_path: &Path, most: usize) -> Result<Vec<TransferListItem>, String> {
    select_transfers(db_path, &format!("WHERE q.status = 'queued' ORDER BY q.started_at ASC, q.rowid ASC LIMIT {most}"))
}

/// Claims these waiting transfers in one step. Gives those that still waited: another process may have taken one.
pub fn claim_transfers(db_path: &Path, waiting: Vec<TransferListItem>) -> Result<Vec<TransferListItem>, String> {
    if waiting.is_empty() {
        return Ok(waiting);
    }
    let now = chrono::Utc::now().timestamp_millis();
    let conn = open_conn(db_path)?;
    let step = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut claimed = Vec::with_capacity(waiting.len());
    for mut item in waiting {
        let claim = step.prepare_cached(
            "UPDATE transfer_queue SET status = 'connecting', updated_at = ?1,
               run_started_at = CASE WHEN done > 0 OR attempts > 0 THEN COALESCE(run_started_at, ?1) ELSE ?1 END
             WHERE id = ?2 AND status = 'queued'",
        );
        if claim.and_then(|mut claim| claim.execute(params![now, item.id])).map_err(|e| e.to_string())? == 1 {
            (item.status, item.updated_at) = ("connecting".into(), now);
            claimed.push(item);
        }
    }
    step.commit().map_err(|e| e.to_string())?;
    Ok(claimed)
}

/// Claims the oldest queued transfer (FIFO by enqueue time). One UPDATE on the writer flips it to
/// 'connecting', so two callers (or two processes) can never start the same row.
/// Claims the oldest queued transfer whose direction is under its cap (`maxParallelDownloads` for down/down_zip,
/// `maxParallelUploads` for up; 0 = no cap), in one statement so two callers never get the same row.
pub fn claim_next_queued_transfer(
    db_path: &Path,
    max_downloads: usize,
    max_uploads: usize,
) -> Result<Option<TransferListItem>, String> {
    let conn = open_conn(db_path)?;
    let claimed: Option<String> = conn
        .prepare_cached(CLAIM_SQL)
        .and_then(|mut claim| {
            claim.query_row(
                params![chrono::Utc::now().timestamp_millis(), max_downloads as i64, max_uploads as i64],
                |row| row.get(0),
            )
        })
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(id) = claimed else {
        return Ok(None);
    };
    conn.prepare_cached(
        "SELECT
          q.id,
          q.profile_id,
          q.name,
          q.direction,
          q.status,
          q.local_path,
          q.remote_path,
          q.remote_source_path,
          q.source_profile_id,
          q.batch_id,
          q.batch_name,
          q.batch_kind,
          q.relative_path,
          r.local_temp_path,
          r.remote_temp_path,
          q.size,
          q.done,
          q.speed,
          q.eta_secs,
          q.completed_at,
          q.duration_ms,
          q.indeterminate,
          q.session_label,
          q.resume_capable,
          q.error,
          q.attempts,
          q.started_at,
          q.updated_at
         FROM transfer_queue q
         LEFT JOIN transfer_resume r ON r.transfer_id = q.id
         WHERE q.id = ?1",
    )
    .and_then(|mut read| read.query_row(params![id], map_transfer_row))
    .optional()
    .map_err(|e| e.to_string())
}

/// Server path and size of the small downloads that start next, in the order of `CLAIM_SQL`; `started`: also those that
/// have just begun.
pub(crate) fn next_small_downloads(db_path: &Path, profile_id: &str, max_size: u64, started: bool) -> Result<Vec<(String, u64)>, String> {
    with_read_conn(db_path, |conn| {
        let mut read = conn.prepare_cached(NEXT_SMALL).map_err(|e| e.to_string())?;
        let rows = read
            .query_map(params![profile_id, max_size as i64, started], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    })
}

/// Records the source (size, mtime in ms) a remote temp is being written from.
/// The upsert never touches these columns, so the stamp lives as long as the resume row.
pub fn set_upload_source_stamp(db_path: &Path, transfer_id: &str, stamp: (u64, i64)) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    conn.execute(
        "INSERT INTO transfer_resume (transfer_id, profile_id, direction, final_remote_path, updated_at, source_size, source_mtime_ms)
         SELECT id, profile_id, direction, remote_path, updated_at, ?2, ?3 FROM transfer_queue WHERE id = ?1
         ON CONFLICT(transfer_id) DO UPDATE SET source_size = excluded.source_size, source_mtime_ms = excluded.source_mtime_ms",
        params![transfer_id, stamp.0 as i64, stamp.1],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn upload_source_stamp(db_path: &Path, transfer_id: &str) -> Option<(u64, i64)> {
    let conn = open_conn(db_path).ok()?;
    let (size, mtime): (Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT source_size, source_mtime_ms FROM transfer_resume WHERE transfer_id = ?1",
            params![transfer_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    Some((size? as u64, mtime?))
}

pub fn has_active_transfers(db_path: &Path) -> Result<bool, String> {
    with_read_conn(db_path, |conn| {
        conn.prepare_cached(ANY_UNFINISHED).and_then(|mut stmt| stmt.exists([])).map_err(|e| e.to_string())
    })
}

/// How many transfers wait in the queue, counted up to `most`.
pub fn queued_transfers(db_path: &Path, most: usize) -> Result<usize, String> {
    with_read_conn(db_path, |conn| {
        conn.prepare_cached("SELECT COUNT(*) FROM (SELECT 1 FROM transfer_queue WHERE status = 'queued' LIMIT ?1)")
            .and_then(|mut stmt| stmt.query_row([most as i64], |row| row.get::<_, i64>(0)))
            .map(|n| n as usize)
            .map_err(|e| e.to_string())
    })
}

pub fn active_transfer_metrics(db_path: &Path) -> Result<(u64, u64), String> {
    let conn = open_conn(db_path)?;
    let mut stmt = conn
        .prepare_cached(
            "SELECT COALESCE(SUM(speed), 0),
                    COALESCE(SUM(CASE WHEN status = 'retry_wait' THEN 1 ELSE 0 END + attempts), 0)
             FROM transfer_queue
             WHERE status IN ('connecting', 'running', 'finalizing', 'retry_wait')",
        )
        .map_err(|e| e.to_string())?;
    let (speed, retry_pressure): (i64, i64) = stmt
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?;
    Ok((speed.max(0) as u64, retry_pressure.max(0) as u64))
}

#[derive(Debug, Clone, Default)]
pub struct TransferProgressSummary {
    pub total_count: u64,
    pub completed_count: u64,
    pub running_count: u64,
    /// Still to run; a paused, failed or cancelled transfer does not go on by itself.
    pub waiting_count: u64,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub current_speed: u64,
}

/// The newest row of the transfer list; a command counts only what it queued after this.
pub fn last_transfer_row(db_path: &Path) -> Result<i64, String> {
    open_conn(db_path)?
        .query_row("SELECT COALESCE(MAX(rowid), 0) FROM transfer_queue", [], |row| row.get(0))
        .map_err(|e| e.to_string())
}

/// "path: reason" of every transfer of the profile queued after row `after` that did not end well.
pub fn unfinished_transfer_errors(db_path: &Path, profile_id: &str, after: i64) -> Result<Vec<String>, String> {
    let conn = open_conn(db_path)?;
    let mut stmt = conn
        .prepare(
            "SELECT COALESCE(relative_path, name) || ': ' || COALESCE(error, status) FROM transfer_queue
             WHERE profile_id = ?1 AND rowid > ?2 AND status NOT IN ('completed', 'skipped') ORDER BY rowid",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![profile_id, after], |row| row.get(0)).map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// Totals of the profile's transfers queued after row `after`.
pub fn transfer_progress_summary(db_path: &Path, profile_id: &str, after: i64) -> Result<TransferProgressSummary, String> {
    let conn = open_conn(db_path)?;
    let mut stmt = conn
        .prepare_cached(
            "SELECT 
                COUNT(*),
                COALESCE(SUM(CASE WHEN status IN ('completed', 'skipped') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status IN ('connecting', 'running', 'finalizing') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status IN ('completed', 'skipped', 'permanently_failed', 'cancelled', 'paused') THEN 0 ELSE 1 END), 0),
                COALESCE(SUM(done), 0),
                COALESCE(SUM(size), 0),
                COALESCE(SUM(CASE WHEN status IN ('connecting', 'running', 'finalizing') THEN speed ELSE 0 END), 0)
             FROM transfer_queue
             WHERE profile_id = ?1 AND rowid > ?2",
        )
        .map_err(|e| e.to_string())?;
    let summary = stmt
        .query_row(params![profile_id, after], |row| {
            let total: i64 = row.get(0)?;
            let completed: i64 = row.get(1)?;
            let running: i64 = row.get(2)?;
            let waiting: i64 = row.get(3)?;
            let done_bytes: i64 = row.get(4)?;
            let total_bytes: i64 = row.get(5)?;
            let speed: i64 = row.get(6)?;
            Ok(TransferProgressSummary {
                total_count: total.max(0) as u64,
                completed_count: completed.max(0) as u64,
                running_count: running.max(0) as u64,
                waiting_count: waiting.max(0) as u64,
                done_bytes: done_bytes.max(0) as u64,
                total_bytes: total_bytes.max(0) as u64,
                current_speed: speed.max(0) as u64,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(summary)
}

pub fn delete_transfer(db_path: &Path, id: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    conn.execute("DELETE FROM transfer_queue WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM transfer_resume WHERE transfer_id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn clear_completed_transfers(db_path: &Path) -> Result<u64, String> {
    bulk_remove_transfers(db_path, None, &["completed", "skipped"]).map(|count| count as u64)
}

pub fn bulk_set_transfer_status(
    db_path: &Path,
    item_ids: Option<&[String]>,
    from_statuses: &[&str],
    to_status: &str,
) -> Result<usize, String> {
    // What went wrong the last time says nothing about a transfer that waits for its turn.
    const SET: &str = "status = ?1, updated_at = ?2, error = CASE WHEN ?1 = 'queued' THEN NULL ELSE error END";
    let mut conn = open_conn(db_path)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let now = chrono::Utc::now().timestamp_millis();
    let mut affected = 0;

    let from_list = from_statuses
        .iter()
        .map(|s| format!("'{}'", s.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");

    if let Some(ids) = item_ids {
        if ids.is_empty() {
            return Ok(0);
        }
        for chunk in ids.chunks(500) {
            let id_list = chunk
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("UPDATE transfer_queue SET {SET} WHERE id IN ({id_list}) AND status IN ({from_list})");
            affected += tx.execute(&sql, rusqlite::params![to_status, now]).map_err(|e| e.to_string())?;
        }
    } else {
        let sql = format!("UPDATE transfer_queue SET {SET} WHERE status IN ({from_list})");
        affected += tx.execute(&sql, rusqlite::params![to_status, now]).map_err(|e| e.to_string())?;
    }

    tx.commit().map_err(|e| e.to_string())?;
    Ok(affected)
}

/// Queues the transfers again that failed or were cancelled (`None`: all that failed).
// What has arrived stays: an upload goes on only up to the bytes that count as sent.
const AGAIN: &str = "status = ?1, error = NULL, attempts = 0, speed = 0, updated_at = ?2, done = CASE WHEN EXISTS (
    SELECT 1 FROM transfer_resume part WHERE part.transfer_id = transfer_queue.id AND COALESCE(part.local_temp_path, part.remote_temp_path) IS NOT NULL
) THEN done ELSE 0 END";

/// Retries one transfer if it is still in the state `from`: in one step, because another program may have it by now.
pub fn retry_transfer_from(db_path: &Path, id: &str, from: &str) -> Result<bool, String> {
    let now = chrono::Utc::now().timestamp_millis();
    let sql = format!("UPDATE transfer_queue SET {AGAIN} WHERE id = ?3 AND status = ?4");
    open_conn(db_path)?.execute(&sql, params!["queued", now, id, from]).map(|rows| rows == 1).map_err(|e| e.to_string())
}

pub fn bulk_retry_transfers(
    db_path: &Path,
    item_ids: Option<&[String]>,
) -> Result<usize, String> {
    let mut conn = open_conn(db_path)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let now = chrono::Utc::now().timestamp_millis();
    let mut affected = 0;

    if let Some(ids) = item_ids {
        if ids.is_empty() {
            return Ok(0);
        }
        for chunk in ids.chunks(500) {
            let id_list = chunk
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "UPDATE transfer_queue SET {AGAIN} WHERE id IN ({id_list}) AND status NOT IN ('connecting', 'running', 'finalizing', 'queued', 'completed', 'skipped')",
            );
            affected += tx.execute(&sql, rusqlite::params!["queued", now]).map_err(|e| e.to_string())?;
        }
    } else {
        let sql = format!("UPDATE transfer_queue SET {AGAIN} WHERE status = ?3");
        affected += tx.execute(&sql, rusqlite::params!["queued", now, "permanently_failed"]).map_err(|e| e.to_string())?;
    }

    tx.commit().map_err(|e| e.to_string())?;
    Ok(affected)
}

pub fn bulk_remove_transfers(
    db_path: &Path,
    item_ids: Option<&[String]>,
    statuses: &[&str],
) -> Result<usize, String> {
    let mut conn = open_conn(db_path)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let mut affected = 0;

    let status_list = statuses
        .iter()
        .map(|s| format!("'{}'", s.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");

    if let Some(ids) = item_ids {
        if ids.is_empty() {
            return Ok(0);
        }
        for chunk in ids.chunks(500) {
            let id_list = chunk
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "DELETE FROM transfer_queue WHERE id IN ({}) AND status IN ({})",
                id_list, status_list
            );
            affected += tx.execute(&sql, []).map_err(|e| e.to_string())?;
            let resume_sql = format!(
                // One that stays (paused, running) keeps its partial file.
                "DELETE FROM transfer_resume WHERE transfer_id IN ({id_list}) AND transfer_id NOT IN (SELECT id FROM transfer_queue)"
            );
            let _ = tx.execute(&resume_sql, []);
        }
    } else {
        let sql = format!(
            "DELETE FROM transfer_queue WHERE status IN ({})",
            status_list
        );
        affected += tx.execute(&sql, []).map_err(|e| e.to_string())?;
        let _ = tx.execute("DELETE FROM transfer_resume WHERE transfer_id NOT IN (SELECT id FROM transfer_queue)", []);
    }

    tx.commit().map_err(|e| e.to_string())?;
    Ok(affected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::tempdir;
    use rusqlite::Connection;



    fn setup_legacy_profile_table(conn: &Connection, id: &str, pwd: &str, pk: &str, pp: &str) {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                username TEXT NOT NULL,
                auth_kind TEXT NOT NULL,
                default_remote_path TEXT NOT NULL,
                allow_remote_exec INTEGER NOT NULL DEFAULT 0,
                compression TEXT,
                transfer_settings_json TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                password TEXT,
                private_key TEXT,
                passphrase TEXT
            );
            "#,
        )
        .expect("setup legacy table");

        conn.execute(
            "INSERT INTO profiles (
                id, name, host, port, username, auth_kind, default_remote_path,
                allow_remote_exec, created_at, updated_at, password, private_key, passphrase
            ) VALUES (?1, 'Host', '127.0.0.1', 22, 'user', 'password', '/', 0, 1000, 1000, ?2, ?3, ?4)",
            rusqlite::params![id, pwd, pk, pp],
        )
        .expect("insert legacy profile");
    }

    /// Without a column "secret" next to it, `secret_json` made the app fail at every start.
    #[test]
    fn an_old_database_with_only_secret_json_opens_and_is_moved() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE profiles (id TEXT, secret_json TEXT); INSERT INTO profiles VALUES ('p', '{\"password\":\"old\"}')").unwrap();
        let mut seen = None;
        migrate_legacy_plaintext_secrets_inner(&conn, |_, password, _, _| {
            seen = password.map(|p| secrecy::ExposeSecret::expose_secret(p).to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.as_deref(), Some("old"));
        assert_eq!(conn.query_row("SELECT secret_json FROM profiles", [], |row| row.get::<_, Option<String>>(0)).unwrap(), None);
    }

    #[test]
    fn test_keyring_mock_case5_batch_failure() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("test_mock_case5.sqlite");
        let conn = Connection::open(&db_path).expect("open db");
        setup_legacy_profile_table(&conn, "prof-1", "pwd1", "key1", "pass1");
        setup_legacy_profile_table(&conn, "prof-2", "pwd2", "key2", "pass2");
        setup_legacy_profile_table(&conn, "prof-3", "pwd3", "key3", "pass3");

        // Profile 1 and 2 succeed, profile 3 fails
        let fail_on_id = "prof-3";
        let store_fn = move |id: &str, _pwd: Option<&secrecy::SecretString>, _pk: Option<&secrecy::SecretString>, _pp: Option<&secrecy::SecretString>| {
            if id == fail_on_id {
                Err("Mock write failed on prof-3".into())
            } else {
                Ok(())
            }
        };

        let res = migrate_legacy_plaintext_secrets_inner(&conn, store_fn);
        assert!(res.is_ok());

        // prof-1 and prof-2 secrets are nulled in DB
        let (pwd1, _, _): (Option<String>, Option<String>, Option<String>) = conn
            .query_row("SELECT password, private_key, passphrase FROM profiles WHERE id = 'prof-1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query row 1");
        assert!(pwd1.is_none());

        let (pwd2, _, _): (Option<String>, Option<String>, Option<String>) = conn
            .query_row("SELECT password, private_key, passphrase FROM profiles WHERE id = 'prof-2'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query row 2");
        assert!(pwd2.is_none());

        // prof-3 secrets MUST still be in DB (not wiped!)
        let (pwd3, pk3, pass3): (Option<String>, Option<String>, Option<String>) = conn
            .query_row("SELECT password, private_key, passphrase FROM profiles WHERE id = 'prof-3'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query row 3");
        assert_eq!(pwd3, Some("pwd3".into()));
        assert_eq!(pk3, Some("key3".into()));
        assert_eq!(pass3, Some("pass3".into()));
    }

    #[test]
    fn test_migrate_legacy_plaintext_secrets_read_back_failure_preserves_sqlite() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("test_legacy_fail.sqlite");

        // 1. Create a legacy table with plaintext secrets
        let conn = Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            CREATE TABLE profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                username TEXT NOT NULL,
                auth_kind TEXT NOT NULL,
                default_remote_path TEXT NOT NULL,
                allow_remote_exec INTEGER NOT NULL DEFAULT 0,
                compression TEXT,
                transfer_settings_json TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                password TEXT,
                private_key TEXT,
                passphrase TEXT
            );
            INSERT INTO profiles (
                id, name, host, port, username, auth_kind, default_remote_path,
                allow_remote_exec, created_at, updated_at, password, private_key, passphrase
            ) VALUES (
                'test-legacy-prof-fail', 'Legacy Host', '127.0.0.1', 22, 'testuser', 'key',
                '/home/testuser', 1, 1000, 1000, 'preserve_password_unaltered',
                'preserve_key_unaltered',
                'preserve_passphrase_unaltered'
            );
            "#,
        )
        .expect("setup legacy table");

        // 2. Run migration with a simulated keyring verification failure (e.g. read back mismatch or error)
        let sim_result = migrate_legacy_plaintext_secrets_inner(&conn, |_id, _pwd, _pk, _pp| {
            Err("Simulated keyring verification mismatch: read-back secret corrupted".to_string())
        });
        assert!(sim_result.is_ok(), "migration function itself handles error gracefully and logs warning");

        // 3. Verify SQLite columns are RETAINED INTACT with original values
        let (pwd, pk, pass): (Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT password, private_key, passphrase FROM profiles WHERE id = 'test-legacy-prof-fail'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("query row");

        assert_eq!(pwd, Some("preserve_password_unaltered".to_string()), "password MUST NOT be cleared when verification fails");
        assert_eq!(pk, Some("preserve_key_unaltered".to_string()), "private_key MUST NOT be cleared when verification fails");
        assert_eq!(pass, Some("preserve_passphrase_unaltered".to_string()), "passphrase MUST NOT be cleared when verification fails");
    }

    /// The connect form never sends proxy_jump, identity_file or folder_id; a Save must not clear them.
    /// (Moving to the root goes through profile_tree::profile_set_folder, not save_profile.)
    #[test]
    fn test_save_profile_keeps_fields_the_form_does_not_send() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("test_save_keeps.sqlite");
        init(&db_path).unwrap();
        let folder = crate::profile_tree::folder_create(&db_path, "Servers", None).unwrap();
        let mut input = ProfileInput {
            id: Some("keep-1".into()),
            name: "Keep".into(),
            host: "10.0.0.1".into(),
            port: 22,
            username: "root".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            proxy_jump: Some(Some("jump@bastion:2222".into())),
            identity_file: Some(Some("C:/keys/id_ed25519".into())),
            folder_id: Some(Some(folder.id.clone())),
            ..Default::default()
        };
        save_profile(&db_path, &input).unwrap();

        input.name = "Keep renamed".into();
        input.proxy_jump = None;
        input.identity_file = None;
        input.folder_id = None;
        save_profile(&db_path, &input).unwrap();

        let saved = get_profile(&db_path, "keep-1").unwrap().unwrap();
        assert_eq!(saved.name, "Keep renamed");
        assert_eq!(saved.proxy_jump.as_deref(), Some("jump@bastion:2222"));
        assert_eq!(saved.identity_file.as_deref(), Some("C:/keys/id_ed25519"));
        assert_eq!(saved.folder_id, Some(folder.id));
    }

    /// Round 34 (D2): each nullable profile field from a JSON body: a value sets it, a body without it keeps it,
    /// `null` clears it, "" (an empty list for tags) clears it too; the other five fields are never touched.
    #[test]
    fn each_nullable_field_is_set_kept_when_left_out_and_cleared_by_null() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("nullable.sqlite");
        init(&db_path).unwrap();
        let folder = crate::profile_tree::folder_create(&db_path, "Servers", None).unwrap().id;
        let other = crate::profile_tree::folder_create(&db_path, "Other", None).unwrap().id;
        let stored = |field: &str| -> serde_json::Value {
            let record = get_profile(&db_path, "n1").unwrap().unwrap();
            let value = serde_json::to_value(&record).unwrap();
            match field {
                "tags" => record.tags.filter(|t| !t.is_empty()).map(|t| serde_json::json!(t)).unwrap_or_default(),
                _ => value[field].clone(),
            }
        };
        let full = serde_json::json!({
            "protocol": "sftp", "compression": "zlib", "proxyJump": "jump@bastion:2222",
            "identityFile": "C:/keys/id_ed25519", "folderId": folder, "tags": ["eu", "prod"],
        });
        let cases: [(&str, serde_json::Value, serde_json::Value); 6] = [
            ("protocol", serde_json::json!("scp"), serde_json::json!("")),
            ("compression", serde_json::json!("none"), serde_json::json!("")),
            ("proxyJump", serde_json::json!("hop@gw:22"), serde_json::json!("")),
            ("identityFile", serde_json::json!("C:/keys/other"), serde_json::json!(" ")),
            ("folderId", serde_json::json!(other), serde_json::json!("")),
            ("tags", serde_json::json!(["web"]), serde_json::json!([])),
        ];
        let save = |extra: serde_json::Value| {
            let mut body = serde_json::json!({
                "id": "n1", "name": "N", "host": "10.0.0.1", "port": 22, "username": "root",
                "authKind": "password", "defaultRemotePath": "/",
            });
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let input: ProfileInput = serde_json::from_value(body).unwrap();
            save_profile(&db_path, &input).unwrap()
        };
        for (field, value, empty) in cases.clone() {
            let others = |want: &serde_json::Value| {
                for (name, _, _) in &cases {
                    if *name != field {
                        assert_eq!(stored(name), want[*name], "{field}: {name} untouched");
                    }
                }
            };
            save(full.clone());
            save(serde_json::json!({ field: value.clone() }));
            assert_eq!(stored(field), value, "{field}: set");
            others(&full);
            let returned = serde_json::to_value(save(serde_json::json!({}))).unwrap();
            assert_eq!(stored(field), value, "{field}: left out, kept");
            if field != "tags" {
                assert_eq!(returned[field], value, "{field}: the returned record is the stored one");
            }
            others(&full);
            save(serde_json::json!({ field: null }));
            assert_eq!(stored(field), serde_json::Value::Null, "{field}: null clears");
            others(&full);
            save(serde_json::json!({ field: value.clone() }));
            save(serde_json::json!({ field: empty }));
            assert_eq!(stored(field), serde_json::Value::Null, "{field}: empty clears");
            others(&full);
        }
        // A new profile with the fields left out stores none of them.
        let fresh: ProfileInput = serde_json::from_value(serde_json::json!({
            "id": "n2", "name": "N2", "host": "10.0.0.2", "port": 22, "username": "root",
        }))
        .unwrap();
        let record = save_profile(&db_path, &fresh).unwrap();
        assert_eq!((record.protocol, record.compression, record.proxy_jump, record.folder_id), (None, None, None, None));
        assert!(record.tags.unwrap_or_default().is_empty());
    }

    /// Round 34 (D2): absent -> None (keep), null -> Some(None) (clear), value -> Some(Some(v)); serialized back the
    /// same way.
    #[test]
    fn profile_input_nullable_fields_parse_absent_null_and_value() {
        let parse = |body: serde_json::Value| serde_json::from_value::<ProfileInput>(body).unwrap();
        let base = serde_json::json!({"name": "N", "host": "h", "port": 22, "username": "u"});
        let absent = parse(base.clone());
        assert_eq!((absent.protocol.clone(), absent.proxy_jump.clone(), absent.tags.clone()), (None, None, None));
        let mut with = base.clone();
        with.as_object_mut().unwrap().extend(
            serde_json::json!({"protocol": null, "proxyJump": "j@h", "tags": null, "folderId": ""}).as_object().unwrap().clone(),
        );
        let input = parse(with);
        assert_eq!(input.protocol, Some(None));
        assert_eq!(input.proxy_jump, Some(Some("j@h".to_string())));
        assert_eq!(input.tags, Some(None));
        assert_eq!(input.folder_id, Some(Some(String::new())));
        let json = serde_json::to_value(&input).unwrap();
        assert_eq!((json["protocol"].clone(), json["proxyJump"].clone()), (serde_json::Value::Null, serde_json::json!("j@h")));
        assert!(json.get("compression").is_none(), "left out stays left out");
        assert_eq!(parse(json).proxy_jump, Some(Some("j@h".to_string())));
    }

    #[test]
    fn test_migrate_legacy_ssh2_profiles() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("test_proto_migrate.sqlite");

        let conn = Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            r#"
            CREATE TABLE profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                username TEXT NOT NULL,
                auth_kind TEXT NOT NULL,
                default_remote_path TEXT NOT NULL,
                allow_remote_exec INTEGER NOT NULL DEFAULT 0,
                compression TEXT,
                transfer_settings_json TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                protocol TEXT
            );
            INSERT INTO profiles (
                id, name, host, port, username, auth_kind, default_remote_path,
                created_at, updated_at, protocol
            ) VALUES (
                'prof-ssh2-1', 'Legacy 1', '1.1.1.1', 22, 'root', 'pwd', '/',
                100, 100, 'ssh2'
            ), (
                'prof-sftp-legacy-2', 'Legacy 2', '2.2.2.2', 22, 'root', 'pwd', '/',
                100, 100, 'sftp-legacy'
            ), (
                'prof-sftp-3', 'Normal', '3.3.3.3', 22, 'root', 'pwd', '/',
                100, 100, 'sftp'
            );
            "#,
        )
        .expect("setup table");

        migrate_legacy_ssh2_profiles(&conn).expect("migration succeeds");

        let p1: String = conn.query_row("SELECT protocol FROM profiles WHERE id = 'prof-ssh2-1'", [], |r| r.get(0)).unwrap();
        let p2: String = conn.query_row("SELECT protocol FROM profiles WHERE id = 'prof-sftp-legacy-2'", [], |r| r.get(0)).unwrap();
        let p3: String = conn.query_row("SELECT protocol FROM profiles WHERE id = 'prof-sftp-3'", [], |r| r.get(0)).unwrap();

        assert_eq!(p1, "sftp");
        assert_eq!(p2, "sftp");
        assert_eq!(p3, "sftp");
    }

    #[test]
    fn a_restored_snapshot_brings_back_downloads_and_the_rules_of_each_transfer() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("snapshot.sqlite");
        init(&db).unwrap();
        let source = dir.path().join("here.txt");
        std::fs::write(&source, "x").unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().to_string();
        let row = |id: &str, direction: &str, local: String| crate::transfer::queue::queue_item(
            id.into(), "p1".into(), id.into(), direction, Some(local), format!("/srv/{id}"), None, None, None, None, None, None, 5, 3, "paused",
        );
        let roots = crate::mcp::security::McpLocalRoots { app_root: Some(path("")), ..Default::default() };
        upsert_queued_transfers(&db, "p1", &[row("get", "down", path("not-there-yet.txt"))], Some(&roots), Some("skip"), true).unwrap();
        upsert_queued_transfers(&db, "p1", &[row("put", "up", path("here.txt")), row("gone", "up", path("gone.txt"))], None, None, false).unwrap();
        let snapshot = crate::models::TransferSnapshot {
            id: "s".into(), profile_id: "p1".into(), name: "s".into(), created_at: 1, items_json: snapshot_items_json(&db, "p1").unwrap(),
        };

        // Everything is still queued: nothing is queued twice.
        let again = restore_snapshot(&db, &snapshot).unwrap();
        assert_eq!((again.restored, again.already_queued, again.missing_sources.len()), (0, 2, 1));
        bulk_remove_transfers(&db, None, &["paused"]).unwrap();
        let result = restore_snapshot(&db, &snapshot).unwrap();
        assert_eq!(result, RestoredSnapshot { restored: 2, missing_sources: vec![path("gone.txt")], already_queued: 0 });
        let rows = list_unfinished_transfers(&db).unwrap();
        let get = rows.iter().find(|row| row.direction == "down").expect("the download is back");
        assert_eq!((get.status.as_str(), get.done, get.local_path.clone()), ("queued", 0, Some(path("not-there-yet.txt"))));
        assert_eq!(get_transfer_upload_conflict_policy(&db, &get.id).unwrap().as_deref(), Some("skip"));
        assert_eq!(get_transfer_mcp_roots(&db, &get.id).unwrap(), Some(roots));
        let put = rows.iter().find(|row| row.direction == "up").unwrap();
        assert_eq!(get_transfer_mcp_roots(&db, &put.id).unwrap(), None);

        // A snapshot saved by an older version has no rules.
        let old = serde_json::to_string(&[row("old", "down", path("old.txt"))]).unwrap();
        assert_eq!(restore_snapshot(&db, &crate::models::TransferSnapshot { items_json: old, ..snapshot }).unwrap().restored, 1);
    }

    #[test]
    fn a_failed_import_keeps_every_connection_and_folders_come_in_any_order() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("import.sqlite");
        init(&db).unwrap();
        save_profile(&db, &crate::models::ProfileInput { name: "mine".into(), host: "h".into(), port: 22, username: "u".into(), auth_kind: "password".into(), default_remote_path: "/".into(), ..Default::default() }).unwrap();
        let mut backup = export_backup(&db).unwrap();
        let folder = |id: &str, parent: Option<&str>| crate::profile_tree::ProfileFolder {
            id: id.into(), name: id.into(), parent_id: parent.map(Into::into), sort_order: 0, created_at: 1,
        };
        // The child comes before its parent, and "lost" is in no folder list.
        backup.folders = Some(vec![folder("child", Some("parent")), folder("parent", None)]);
        let mut second = backup.profiles[0].clone();
        (second.id, second.name, second.folder_id) = ("p2".into(), "second".into(), Some("lost".into()));
        backup.profiles[0].folder_id = Some("child".into());
        backup.profiles.push(second);
        import_backup(&db, &backup, crate::models::ImportStrategy::Replace).unwrap();
        let folders = crate::profile_tree::folders_list(&db).unwrap();
        assert_eq!(folders.iter().find(|f| f.id == "child").unwrap().parent_id.as_deref(), Some("parent"));
        let profiles = list_profiles(&db).unwrap();
        assert_eq!(profiles.iter().find(|p| p.name == "mine").unwrap().folder_id.as_deref(), Some("child"));
        assert_eq!(profiles.iter().find(|p| p.name == "second").unwrap().folder_id, None);

        // The same connection twice: the import fails in the middle.
        backup.profiles.insert(1, backup.profiles[0].clone());
        assert!(import_backup(&db, &backup, crate::models::ImportStrategy::Replace).is_err());
        assert_eq!(list_profiles(&db).unwrap().len(), 2, "the connections from before must still be there");
    }

    #[test]
    fn a_factory_reset_leaves_no_folder_and_no_activity_behind() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("reset.sqlite");
        init(&db).unwrap();
        let conn = open_conn(&db).unwrap();
        conn.execute("INSERT INTO profile_folders (id, name, sort_order, created_at) VALUES ('f', 'Customers', 0, 1)", []).unwrap();
        conn.execute("INSERT INTO activity_log (id, category, action, subject, created_at) VALUES ('a', 'c', 'x', 'secret.txt', 1)", []).unwrap();
        drop(conn);
        factory_reset(&db).unwrap();
        for table in ["profile_folders", "activity_log"] {
            let left: Vec<i64> = query_rows(&db, &format!("SELECT COUNT(*) FROM {table}"), |row| row.get(0)).unwrap();
            assert_eq!(left, [0], "{table}");
        }
    }

    #[test]
    fn test_backup_export_import_roundtrip() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_backup.sqlite");
        init(&db_path).unwrap();

        // 1. Create a profile and custom settings
        let profile_input = crate::models::ProfileInput {
            id: Some("prof-123".to_string()),
            name: "Server Alpha".to_string(),
            host: "10.0.0.1".to_string(),
            port: 2222,
            username: "root".to_string(),
            auth_kind: "password".to_string(),
            default_remote_path: "/var/log".to_string(),
            allow_remote_exec: true,
            transfer_settings: crate::models::TransferSettings::default(),
            protocol: Some(Some("sftp".to_string())),
            compression: None,
            proxy_jump: None,
            identity_file: None,
            folder_id: None,
            tags: None,
        };
        save_profile(&db_path, &profile_input).unwrap();

        let mut settings = get_desktop_settings(&db_path).unwrap();
        settings.theme_mode = Some("cyberpunk".to_string());
        settings.custom_themes_json = Some("[{\"id\":\"theme-alpha\",\"name\":\"Alpha\"}]".to_string());
        settings.onboarding_completed = false; // Legacy / uncompleted flag in DB
        set_desktop_settings(&db_path, &settings).unwrap();

        // 2. Export backup
        let backup = export_backup(&db_path).unwrap();
        assert_eq!(backup.profiles.len(), 1);
        assert_eq!(backup.profiles[0].name, "Server Alpha");
        assert_eq!(backup.settings.theme_mode.as_deref(), Some("cyberpunk"));

        // 3. Test Factory Reset (it also clears the app-wide MCP policy, so the Recycle Bin switch is off again)
        let mcp_on = crate::mcp::security::McpGlobalPolicy { allow_local_delete: true, ..Default::default() };
        crate::mcp::security::set_global_policy(&db_path, &mcp_on).unwrap();
        factory_reset(&db_path).unwrap();
        let reset_profiles = list_profiles(&db_path).unwrap();
        assert_eq!(reset_profiles.len(), 0);
        assert_eq!(crate::mcp::security::get_global_policy(&db_path).unwrap(), Default::default());

        // 4. Import Backup with Replace strategy
        let summary = import_backup(&db_path, &backup, crate::models::ImportStrategy::Replace).unwrap();
        assert_eq!(summary.profiles_imported, 1);
        assert_eq!(summary.profiles_needing_credentials, vec!["Server Alpha".to_string()]);
        assert_eq!(summary.custom_themes_count, 1);

        // Verify that onboarding_completed was forced to true
        let restored_settings = get_desktop_settings(&db_path).unwrap();
        assert_eq!(restored_settings.onboarding_completed, true);
        assert_eq!(restored_settings.theme_mode.as_deref(), Some("cyberpunk"));

        // 5. Import Backup with Merge strategy: the same connection is brought back, one that leads elsewhere by now
        // stays, with the backup's next to it (new id, no saved password).
        save_profile(&db_path, &crate::models::ProfileInput { name: "Renamed since".to_string(), ..profile_input.clone() }).unwrap();
        let merge_summary = import_backup(&db_path, &backup, crate::models::ImportStrategy::Merge).unwrap();
        assert_eq!(merge_summary.profiles_imported, 1);
        assert!(merge_summary.profiles_needing_credentials.is_empty(), "its saved password still fits");
        let all_profiles = list_profiles(&db_path).unwrap();
        assert_eq!(all_profiles.len(), 1);
        assert_eq!(all_profiles[0].name, "Server Alpha");
        save_profile(&db_path, &crate::models::ProfileInput { host: "10.0.0.2".to_string(), ..profile_input }).unwrap();
        let merge_summary = import_backup(&db_path, &backup, crate::models::ImportStrategy::Merge).unwrap();
        assert_eq!(merge_summary.profiles_needing_credentials, vec!["Server Alpha (Imported)".to_string()]);
        let all_profiles = list_profiles(&db_path).unwrap();
        assert_eq!(all_profiles.len(), 2);
        assert!(all_profiles.iter().any(|p| p.name == "Server Alpha (Imported)" && p.host == "10.0.0.1" && p.id != "prof-123"));
        assert!(all_profiles.iter().any(|p| p.id == "prof-123" && p.host == "10.0.0.2"));
    }

    /// The same address with another kind of server is another connection: it gets no saved password.
    #[test]
    fn a_backup_cannot_turn_a_saved_connection_into_an_unencrypted_one() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("kind.sqlite");
        init(&db).unwrap();
        let mine = crate::models::ProfileInput { id: Some("p1".into()), name: "Mine".into(), host: "h".into(), port: 21, username: "u".into(), auth_kind: "password".into(), default_remote_path: "/".into(), protocol: Some(Some("ftps".into())), ..Default::default() };
        save_profile(&db, &mine).unwrap();
        let mut file = export_backup(&db).unwrap();
        file.profiles[0].protocol = Some("ftp".into());
        import_backup(&db, &file, crate::models::ImportStrategy::Merge).unwrap();
        let all = list_profiles(&db).unwrap();
        assert_eq!((all.len(), all.iter().find(|p| p.id == "p1").unwrap().protocol.as_deref()), (2, Some("ftps")));
    }

    /// Round 70: themes and pinned folders made since the backup stay, the transfer settings are in the file, and a
    /// file of a newer version changes nothing.
    #[test]
    fn loading_a_backup_keeps_what_was_made_since() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("since.sqlite");
        init(&db_path).unwrap();
        let store = |themes: &str, pins: &str| {
            let settings = DesktopSettings {
                custom_themes_json: Some(themes.into()),
                bookmarks_json: Some(pins.into()),
                ..get_desktop_settings(&db_path).unwrap()
            };
            set_desktop_settings(&db_path, &settings).unwrap();
        };
        store(r#"[{"id":"a","name":"saved"}]"#, r#"{"one":[1]}"#);
        // Connections saved without a name carry their address, so two of them can be called the same.
        for username in ["ann", "bob"] {
            save_profile(&db_path, &crate::models::ProfileInput { name: "box".into(), host: "box".into(), port: 22, username: username.into(), auth_kind: "password".into(), default_remote_path: "/".into(), ..Default::default() }).unwrap();
        }
        let limits = crate::models::TransferSettings { upload_bandwidth_limit_kbps: Some(77), ..Default::default() };
        set_transfer_settings(&db_path, &limits).unwrap();
        let mut backup = export_backup(&db_path).unwrap();
        assert_eq!(backup.transfer_settings.as_ref().unwrap().upload_bandwidth_limit_kbps, Some(77));

        store(r#"[{"id":"a","name":"changed"},{"id":"b","name":"new"}]"#, r#"{"one":[2],"two":[3]}"#);
        import_backup(&db_path, &backup, crate::models::ImportStrategy::Merge).unwrap();
        let settings = get_desktop_settings(&db_path).unwrap();
        let json = |text: Option<String>| serde_json::from_str::<serde_json::Value>(&text.unwrap()).unwrap();
        assert_eq!(json(settings.custom_themes_json.clone()), serde_json::json!([{ "id": "a", "name": "saved" }, { "id": "b", "name": "new" }]));
        assert_eq!(json(settings.bookmarks_json.clone()), serde_json::json!({ "one": [1], "two": [3] }));
        assert_eq!(list_profiles(&db_path).unwrap().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["box", "box"]);

        backup.version = BACKUP_SCHEMA_VERSION + 1;
        backup.settings.theme_mode = Some("from-the-future".into());
        assert!(import_backup(&db_path, &backup, crate::models::ImportStrategy::Merge).unwrap_err().contains("newer version"));
        assert_ne!(get_desktop_settings(&db_path).unwrap().theme_mode.as_deref(), Some("from-the-future"));
    }

    #[test]
    fn test_backup_export_import_with_folders_tags_and_legacy_v0() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_backup_folders.sqlite");
        init(&db_path).unwrap();

        // 1. Create a folder
        let folder = crate::profile_tree::folder_create(&db_path, "Cloud Infra", None).unwrap();

        // 2. Create a profile linked to this folder and with tags
        let profile_input = crate::models::ProfileInput {
            id: Some("prof-cloud-1".to_string()),
            name: "Cloud Bastion".to_string(),
            host: "192.168.1.50".to_string(),
            port: 22,
            username: "ubuntu".to_string(),
            auth_kind: "key".to_string(),
            default_remote_path: "/home/ubuntu".to_string(),
            allow_remote_exec: true,
            transfer_settings: Default::default(),
            protocol: Some(Some("sftp".to_string())),
            compression: None,
            proxy_jump: Some(Some("bastion.prod.internal:2222".to_string())),
            identity_file: Some(Some("/home/user/.ssh/id_ed25519".to_string())),
            folder_id: Some(Some(folder.id.clone())),
            tags: Some(Some(vec!["cloud".into(), "bastion".into()])),
        };
        save_profile(&db_path, &profile_input).unwrap();
        crate::profile_tree::profile_set_tags(&db_path, "prof-cloud-1", &["cloud".into(), "bastion".into()]).unwrap();

        // 3. Export backup and verify folders, tags, proxy_jump, and identity_file are captured
        let backup = export_backup(&db_path).unwrap();
        assert_eq!(backup.profiles.len(), 1);
        let exported_prof = &backup.profiles[0];
        assert_eq!(exported_prof.folder_id, Some(folder.id.clone()));
        assert_eq!(exported_prof.proxy_jump.as_deref(), Some("bastion.prod.internal:2222"));
        assert_eq!(exported_prof.identity_file.as_deref(), Some("/home/user/.ssh/id_ed25519"));
        assert_eq!(exported_prof.tags, Some(vec!["bastion".into(), "cloud".into()]));
        assert!(backup.folders.is_some());
        assert_eq!(backup.folders.as_ref().unwrap().len(), 1);
        assert_eq!(backup.folders.as_ref().unwrap()[0].name, "Cloud Infra");

        // 4. Test Replace strategy on clean DB restores folders, tags, and profiles exactly
        let db_path_restored = temp_dir.path().join("test_restored.sqlite");
        init(&db_path_restored).unwrap();
        let summary = import_backup(&db_path_restored, &backup, crate::models::ImportStrategy::Replace).unwrap();
        assert_eq!(summary.profiles_imported, 1);

        let restored_profiles = list_profiles(&db_path_restored).unwrap();
        assert_eq!(restored_profiles.len(), 1);
        let rp = &restored_profiles[0];
        assert_eq!(rp.name, "Cloud Bastion");
        assert_eq!(rp.folder_id, Some(folder.id.clone()));
        assert_eq!(rp.proxy_jump.as_deref(), Some("bastion.prod.internal:2222"));
        assert_eq!(rp.identity_file.as_deref(), Some("/home/user/.ssh/id_ed25519"));
        assert_eq!(rp.tags, Some(vec!["bastion".into(), "cloud".into()]));

        let restored_folders = crate::profile_tree::folders_list(&db_path_restored).unwrap();
        assert_eq!(restored_folders.len(), 1);
        assert_eq!(restored_folders[0].name, "Cloud Infra");

        // 5. Test importing legacy version 0 backup (no folders field, no tags, no folder_id)
        let legacy_v0_backup = crate::models::DesktopBackupPayload {
            version: 0,
            exported_at: 1600000000,
            app_version: "0.1.0".into(),
            profiles: vec![
                ProfileRecord {
                    id: "legacy-v0-p1".into(),
                    name: "Old Server".into(),
                    host: "old.server.com".into(),
                    port: 22,
                    username: "root".into(),
                    auth_kind: "password".into(),
                    default_remote_path: "/root".into(),
                    allow_remote_exec: false,
                    compression: None,
                    transfer_settings: Default::default(),
                    created_at: 100,
                    updated_at: 100,
                    protocol: None,
                    proxy_jump: None,
                    identity_file: None,
                    folder_id: None,
                    tags: None,
                }
            ],
            settings: Default::default(),
            window_state: None,
            custom_themes_json: None,
            hidden_themes_json: None,
            bookmarks_json: None,
            folders: None,
            transfer_settings: None,
        };

        let db_path_v0 = temp_dir.path().join("test_legacy_v0.sqlite");
        init(&db_path_v0).unwrap();
        let summary_v0 = import_backup(&db_path_v0, &legacy_v0_backup, crate::models::ImportStrategy::Replace).unwrap();
        assert_eq!(summary_v0.profiles_imported, 1);
        let v0_profiles = list_profiles(&db_path_v0).unwrap();
        assert_eq!(v0_profiles.len(), 1);
        assert_eq!(v0_profiles[0].name, "Old Server");
        assert_eq!(v0_profiles[0].folder_id, None);
        assert_eq!(v0_profiles[0].tags, None);
    }

    #[test]
    fn test_migration_from_main_schema_without_folders_and_tags() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_main_schema.sqlite");

        // 1. Manually build the exact schema from main branch (no folders table, no tags table, no folder_id/proxy_jump/identity_file columns)
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                PRAGMA journal_mode=WAL;
                CREATE TABLE profiles (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    host TEXT NOT NULL,
                    port INTEGER NOT NULL,
                    username TEXT NOT NULL,
                    auth_kind TEXT NOT NULL,
                    default_remote_path TEXT NOT NULL,
                    allow_remote_exec INTEGER NOT NULL DEFAULT 0,
                    compression TEXT,
                    transfer_settings_json TEXT NOT NULL DEFAULT '{}',
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                INSERT INTO profiles (
                    id, name, host, port, username, auth_kind, default_remote_path,
                    allow_remote_exec, created_at, updated_at
                ) VALUES (
                    'main-prof-01', 'Main Branch Server', '10.1.1.1', 22, 'admin', 'password', '/home',
                    1, 1000, 1000
                );
                CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                "#
            ).unwrap();
        }

        // 2. Run init(&db_path) to apply all migrations
        init(&db_path).unwrap();

        // 3. Verify all tables and columns were added and old profiles preserved
        let conn = Connection::open(&db_path).unwrap();
        let table_count: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('profile_folders', 'profile_tags')",
            [],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(table_count, 2, "profile_folders and profile_tags tables must be created");

        let profiles = list_profiles(&db_path).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "Main Branch Server");
        assert_eq!(profiles[0].folder_id, None);
        assert_eq!(profiles[0].tags, None);

        // 4. Verify we can create folders and assign the migrated profile
        let f = crate::profile_tree::folder_create(&db_path, "Migrated Folder", None).unwrap();
        crate::profile_tree::profile_set_folder(&db_path, "main-prof-01", Some(&f.id)).unwrap();
        crate::profile_tree::profile_set_tags(&db_path, "main-prof-01", &["migrated".into()]).unwrap();

        let updated = list_profiles(&db_path).unwrap();
        assert_eq!(updated[0].folder_id, Some(f.id));
        assert_eq!(updated[0].tags, Some(vec!["migrated".into()]));
    }

    #[test]
    fn the_activity_export_has_every_kept_entry() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("export.sqlite");
        init(&db_path).unwrap();
        open_conn(&db_path)
            .unwrap()
            .execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500)
                 INSERT INTO activity_log (id, category, action, subject, status, created_at)
                 SELECT 'a' || i, 'transfer', 'done', 'f' || i, 'ok', i FROM n",
            )
            .unwrap();
        let exported: Vec<serde_json::Value> = serde_json::from_str(&activity_log_export(&db_path, None).unwrap()).unwrap();
        assert_eq!(exported.len(), 1500);
    }

    /// Round 66: each finished file wrote its entry in a commit of its own and walked the 5,000 kept rows for it.
    #[test]
    fn many_activity_entries_are_written_at_once_and_the_newest_5000_stay() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("many.sqlite");
        init(&db_path).unwrap();
        let entries: Vec<_> = (0..5_010)
            .map(|i| crate::models::ActivityLogEntry {
                id: format!("a{i}"),
                category: "transfer".into(),
                action: "done".into(),
                subject: format!("f{i}"),
                details: None,
                profile_id: None,
                status: "ok".into(),
                created_at: i,
            })
            .collect();
        activity_log_record(&db_path, &entries).unwrap();
        let (count, oldest): (i64, i64) = open_conn(&db_path)
            .unwrap()
            .query_row("SELECT COUNT(*), MIN(created_at) FROM activity_log", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!((count, oldest), (5_000, 10));
    }

    /// Round 93: with the database busy for more than half a second, "running" was written over "completed". The row
    /// stood at 100 % forever and the command line never ended.
    #[test]
    fn progress_is_never_written_over_the_row_that_ends_a_transfer() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("order.sqlite");
        init(&db_path).unwrap();
        let item = |id: &str, status: &str| {
            crate::transfer::queue::queue_item(
                id.into(), "p".into(), id.into(), "down", None, format!("/{id}"), None, None, None, None, None, None, 9, 9, status,
            )
        };
        let progress = |id: &str| enqueue_transfer_progress_upsert(&db_path, "p", &item(id, "running"), None, None);
        let waiting = || ROW_WRITES.lock().unwrap().iter().filter(|write| write.db_path == db_path).count();
        let count = |sql: &str| open_conn(&db_path).unwrap().query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();

        let busy = DB_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        progress("first"); // the writer stands and waits with this one
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::thread::scope(|scope| {
            for n in 0..20 {
                progress(&format!("f{n}"));
                let (db_path, row) = (&db_path, item(&format!("f{n}"), "completed"));
                scope.spawn(move || upsert_transfer(db_path, "p", &row, None, None).unwrap());
            }
            while waiting() < 20 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(busy);
        });
        progress("last");
        let start = std::time::Instant::now();
        while count("SELECT COUNT(*) FROM transfer_queue WHERE id IN ('first', 'last')") < 2 {
            assert!(start.elapsed().as_secs() < 20, "progress was not written");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(count("SELECT COUNT(*) FROM transfer_queue WHERE status = 'completed'"), 20);
    }

    /// Round 66: rows that wait for the database go into one commit; one that is refused fails alone.
    #[test]
    fn rows_that_wait_are_written_together_and_a_refused_one_fails_alone() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("together.sqlite");
        init(&db_path).unwrap();
        let item = |id: &str, direction: &'static str, status: &str| {
            crate::transfer::queue::queue_item(
                id.into(), "p".into(), id.into(), direction, None, format!("/{id}"), None, None, None, None, None, None, 0, 0, status,
            )
        };
        upsert_transfer(&db_path, "p", &item("zip", "down_zip", "paused"), None, None).unwrap();
        // Not a connection: a test beside this one that opens its own database would let the writers past it.
        let busy = DB_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = || ROW_WRITES.lock().unwrap().iter().filter(|write| write.db_path == db_path).count();
        std::thread::scope(|scope| {
            for n in 0..20 {
                let (db_path, row) = (&db_path, item(&format!("f{n}"), "down", "completed"));
                scope.spawn(move || upsert_transfer(db_path, "p", &row, None, None).unwrap());
            }
            let refused = scope.spawn(|| upsert_transfer(&db_path, "p", &item("zip", "down_zip", "running"), None, None));
            while waiting() < 21 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(busy);
            assert_eq!(refused.join().unwrap(), Err("__INTERRUPTED__".into()));
        });
        assert_eq!(waiting(), 0);
        let conn = open_conn(&db_path).unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM transfer_queue WHERE status = 'completed'"), 20);
        assert_eq!(count("SELECT COUNT(*) FROM history WHERE action = 'transfer_completed'"), 20);
        assert_eq!(count("SELECT COUNT(*) FROM transfer_queue WHERE id = 'zip' AND status = 'paused'"), 1);
    }

    #[test]
    fn the_history_stays_short_while_the_app_runs() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("history.sqlite");
        init(&db).unwrap();
        let mut conn = open_conn(&db).unwrap();
        let tx = conn.transaction().unwrap();
        for n in 0..12_000 {
            let mut item = crate::transfer::queue::queue_item(
                format!("f{n}"), "p".into(), "f".into(), "down", None, "/f".into(), None, None, None, None, None, None, 0, 0, "completed",
            );
            item.completed_at = Some(n);
            super::execute_upsert_transfer_raw(&tx, "p", &item, None, None).unwrap();
        }
        tx.commit().unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM history"), 7_000);
        assert_eq!(count("SELECT MIN(created_at) FROM history"), 5_000, "the oldest go first");
        assert_eq!(count("SELECT COUNT(*) FROM transfer_queue"), 12_000, "the list itself is the user's");
    }

    #[test]
    fn test_activity_log_lifecycle_and_pruning() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_activity.sqlite");
        init(&db_path).unwrap();

        // 1. Record events
        for i in 0..10 {
            activity_log_record(
                &db_path,
                &[crate::models::ActivityLogEntry {
                    id: format!("act-{i}"),
                    category: if i % 2 == 0 { "file_system".into() } else { "editor_viewer".into() },
                    action: format!("action_{i}"),
                    subject: format!("file_{i}.txt"),
                    details: Some(format!("details for {i}")),
                    profile_id: Some("prof-test".into()),
                    status: if i == 5 { "error".into() } else { "ok".into() },
                    created_at: 1000 + i,
                }],
            ).unwrap();
        }

        // 2. Query all
        let all = activity_log_list(
            &db_path,
            &crate::models::ActivityLogListRequest {
                profile_id: None,
                category: None,
                search: None,
                limit: Some(100),
                offset: None,
            },
        ).unwrap();
        assert_eq!(all.len(), 10);
        assert_eq!(all[0].id, "act-9"); // Sorted by created_at DESC

        // 3. Category filter
        let files_only = activity_log_list(
            &db_path,
            &crate::models::ActivityLogListRequest {
                profile_id: None,
                category: Some("file_system".into()),
                search: None,
                limit: Some(100),
                offset: None,
            },
        ).unwrap();
        assert_eq!(files_only.len(), 5);

        // 4. Search query
        let search_res = activity_log_list(
            &db_path,
            &crate::models::ActivityLogListRequest {
                profile_id: None,
                category: None,
                search: Some("file_5".into()),
                limit: Some(100),
                offset: None,
            },
        ).unwrap();
        assert_eq!(search_res.len(), 1);
        assert_eq!(search_res[0].id, "act-5");
        // Typed characters stand for themselves, not for "anything".
        for (typed, found) in [("%", 0), ("file%5", 0), ("\\", 0), ("e_5", 1)] {
            let request = crate::models::ActivityLogListRequest { profile_id: None, category: None, search: Some(typed.into()), limit: Some(100), offset: None };
            assert_eq!(activity_log_list(&db_path, &request).unwrap().len(), found, "{typed}");
        }

        // 5. Clear logs
        let deleted = activity_log_clear(&db_path, None, Some("file_system")).unwrap();
        assert_eq!(deleted, 5);
        let remaining = activity_log_list(
            &db_path,
            &crate::models::ActivityLogListRequest {
                profile_id: None,
                category: None,
                search: None,
                limit: Some(100),
                offset: None,
            },
        ).unwrap();
        assert_eq!(remaining.len(), 5);
    }

    #[test]
    fn test_canonical_host_key_id_normalization() {
        assert_eq!(canonical_host_key_id("127.0.0.1", 22), "127.0.0.1");
        assert_eq!(canonical_host_key_id("127.0.0.1", 0), "127.0.0.1");
        assert_eq!(canonical_host_key_id(" 127.0.0.1 ", 22), "127.0.0.1");
        assert_eq!(canonical_host_key_id("127.0.0.1", 2222), "[127.0.0.1]:2222");
        assert_eq!(canonical_host_key_id("127.0.0.1", 22225), "[127.0.0.1]:22225");
        assert_eq!(canonical_host_key_id("[127.0.0.1]", 2222), "[127.0.0.1]:2222");
        assert_eq!(canonical_host_key_id("[::1]", 2222), "[::1]:2222");
        assert_eq!(canonical_host_key_id("EXAMPLE.COM", 22), "example.com");
        assert_eq!(canonical_host_key_id("EXAMPLE.COM", 2222), "[example.com]:2222");
        assert_eq!(canonical_host_key_id("example.com.", 22), "example.com", "trailing dot");
        assert_eq!(canonical_host_key_id("Bücher.Example", 22), "xn--bcher-kva.example", "IDN in punycode");
        assert_eq!(canonical_host_key_id("xn--bcher-kva.example", 2222), "[xn--bcher-kva.example]:2222");
        assert_eq!(canonical_host_key_id("[0:0:0:0:0:0:0:1]", 22), "::1", "IPv6 canonical form");
        assert_eq!(canonical_host_key_id("FE80::A", 2200), "[fe80::a]:2200");
    }

    /// F1a migration: every pin of the old one-key-per-host table survives, as a legacy row under its normalised id.
    #[test]
    fn host_key_migration_keeps_every_existing_pin() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("old_host_keys.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE host_keys (host TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO host_keys VALUES ('example.com', 'aaaa', 1);
                 INSERT INTO host_keys VALUES ('[127.0.0.1]:2222', 'bbbb', 2);
                 INSERT INTO host_keys VALUES ('Example.ORG.', 'cccc', 3);
                 INSERT INTO host_keys VALUES ('example.org', 'dddd', 4);",
            )
            .unwrap();
        }
        init(&db_path).unwrap();
        init(&db_path).unwrap();
        let pin = |fp: &str| vec![HostKeyPin { key_type: None, fingerprint: fp.into() }];
        assert_eq!(list_host_keys(&db_path, "example.com").unwrap(), pin("aaaa"));
        assert_eq!(list_host_keys(&db_path, "[127.0.0.1]:2222").unwrap(), pin("bbbb"));
        assert_eq!(list_host_keys(&db_path, "example.org").unwrap().len(), 1);
        let conn = Connection::open(&db_path).unwrap();
        let mut stmt = conn.prepare("SELECT fingerprint FROM host_keys ORDER BY fingerprint").unwrap();
        let all: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(all, ["aaaa", "bbbb", "cccc", "dddd"], "no pin dropped, even when two ids normalise alike");
    }

    #[test]
    fn test_host_key_port_isolation_and_no_collision() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_host_keys.sqlite");
        init(&db_path).unwrap();

        save_host_key_port(&db_path, "127.0.0.1", 2222, "fp_2222").unwrap();
        save_host_key_port(&db_path, "127.0.0.1", 22225, "fp_22225").unwrap();
        save_host_key_port(&db_path, "127.0.0.1", 22, "fp_22").unwrap();

        assert_eq!(get_host_key_port(&db_path, "127.0.0.1", 2222).unwrap(), Some("fp_2222".into()));
        assert_eq!(get_host_key_port(&db_path, "127.0.0.1", 22225).unwrap(), Some("fp_22225".into()));
        assert_eq!(get_host_key_port(&db_path, "127.0.0.1", 22).unwrap(), Some("fp_22".into()));

        assert!(check_host_key_port(&db_path, "127.0.0.1", 2222, "fp_2222").unwrap());
        assert!(!check_host_key_port(&db_path, "127.0.0.1", 2222, "fp_22225").unwrap());
    }

    #[test]
    fn test_concurrent_read_write_pool_stress() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_concurrent.sqlite");
        init(&db_path).unwrap();

        let db_path_arc = std::sync::Arc::new(db_path);
        let mut handles = Vec::new();

        // 8 reader threads concurrently hitting the 4-way pool
        for r_id in 0..8 {
            let path_clone = std::sync::Arc::clone(&db_path_arc);
            handles.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    let settings = get_desktop_settings(&path_clone);
                    assert!(settings.is_ok());
                    let profiles = list_profiles(&path_clone);
                    assert!(profiles.is_ok());
                }
            }));
        }

        // 2 writer threads concurrently writing
        for w_id in 0..2 {
            let path_clone = std::sync::Arc::clone(&db_path_arc);
            handles.push(std::thread::spawn(move || {
                for i in 0..20 {
                    let key = format!("setting_{w_id}_{i}");
                    set_setting_json(&path_clone, &key, "{\"ok\":true}").unwrap();
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
    }

    fn queued(id: &str, started_at: i64) -> TransferListItem {
        TransferListItem {
            id: id.into(),
            profile_id: "prof-1".into(),
            name: format!("{id}.dat"),
            direction: "down".into(),
            status: "queued".into(),
            local_path: None,
            remote_path: format!("/remote/{id}.dat"),
            remote_source_path: None,
            source_profile_id: None,
            batch_id: None,
            batch_name: None,
            batch_kind: None,
            relative_path: None,
            local_temp_path: None,
            remote_temp_path: None,
            transport_mode: None,
            stream_count: None,
            folder_files: None,
            block_size: None,
            scheduler_lane: None,
            size: 100,
            done: 0,
            speed: 0,
            eta_secs: None,
            completed_at: None,
            duration_ms: None,
            indeterminate: false,
            session_label: None,
            resume_capable: true,
            error: None,
            attempts: 0,
            started_at,
            updated_at: 5000 - started_at,
        }
    }

    /// "4.06 GB, 1 s": a file's time had its wait in the queue in it, a folder's was the time to read the folder.
    #[test]
    fn finished_rows_tell_the_time_the_work_took() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("durations.sqlite");
        init(&db_path).unwrap();
        let batch = |mut item: TransferListItem, kind: &str| {
            (item.batch_id, item.batch_kind) = (Some("b".into()), Some(kind.into()));
            item
        };
        let now = chrono::Utc::now().timestamp_millis();
        let finish = |mut item: TransferListItem, after: i64| {
            (item.status, item.completed_at, item.duration_ms) = ("completed".into(), Some(chrono::Utc::now().timestamp_millis() + after), None);
            upsert_transfer(&db_path, "prof-1", &item, None, None).unwrap();
        };
        // Queued an hour ago; the folder is read in one second.
        upsert_transfer(&db_path, "prof-1", &batch(queued("folder", now - 3_600_000), "folder_upload_lazy"), None, None).unwrap();
        let marker = claim_next_queued_transfer(&db_path, 0, 0).unwrap().unwrap();
        for id in ["one", "two"] {
            upsert_transfer(&db_path, "prof-1", &batch(queued(id, now - 1_800_000), "folder_upload"), None, None).unwrap();
        }
        finish(marker, 1_000);
        assert!(list_completed_transfers(&db_path).unwrap().is_empty(), "its files are still to come");

        let one = claim_next_queued_transfer(&db_path, 0, 0).unwrap().unwrap();
        let two = claim_next_queued_transfer(&db_path, 0, 0).unwrap().unwrap();
        finish(one, 5_000);
        finish(two, 60_000);
        let rows = list_completed_transfers(&db_path).unwrap();
        let row = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
        let spent = chrono::Utc::now().timestamp_millis() - now; // a busy PC may be slow with the lines above
        let near = |ms: Option<i64>, want: i64| (want..=want + spent).contains(&ms.unwrap());
        assert!(near(row("one").duration_ms, 5_000), "{:?}", row("one").duration_ms);
        assert!(near(row("folder").duration_ms, 60_000), "{:?}", row("folder").duration_ms);
        assert_eq!((row("folder").size, rows.len()), (200, 3));
    }

    #[test]
    fn test_claim_next_queued_transfer_is_fifo_and_marks_connecting() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_claim_fifo.sqlite");
        init(&db_path).unwrap();
        // Inserted out of order; updated_at runs opposite to started_at (the old query took newest updated_at).
        for (id, started) in [("b", 2000), ("c", 3000), ("a", 1000)] {
            upsert_transfer(&db_path, "prof-1", &queued(id, started), None, None).unwrap();
        }
        let order: Vec<String> = std::iter::from_fn(|| claim_next_queued_transfer(&db_path, 0, 0).unwrap())
            .map(|item| {
                assert_eq!(item.status, "connecting");
                item.id
            })
            .collect();
        assert_eq!(order, ["a", "b", "c"]);
        assert!(list_transfers(&db_path).unwrap().iter().all(|t| t.status == "connecting"));
    }

    #[test]
    fn several_are_claimed_in_one_step_in_order_and_each_once() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("claim_several.sqlite");
        init(&db_path).unwrap();
        for i in 0..200 {
            upsert_transfer(&db_path, "prof-1", &queued(&format!("t-{i:03}"), 1000 + i), None, None).unwrap();
        }
        let first = claim_transfers(&db_path, waiting_transfers(&db_path, 2).unwrap()).unwrap();
        assert_eq!(first.iter().map(|t| (t.id.as_str(), t.status.as_str())).collect::<Vec<_>>(), [("t-000", "connecting"), ("t-001", "connecting")]);
        assert_eq!(get_transfer(&db_path, "t-001").unwrap().unwrap(), first[1], "what is stored is what is handed out");
        let all = std::sync::Mutex::new(first);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| loop {
                    let waiting = waiting_transfers(&db_path, 7).unwrap();
                    if waiting.is_empty() {
                        break;
                    }
                    let some = claim_transfers(&db_path, waiting).unwrap();
                    all.lock().unwrap().extend(some);
                });
            }
        });
        let mut all: Vec<_> = all.into_inner().unwrap().into_iter().map(|t| t.id).collect();
        all.sort();
        assert_eq!(all, (0..200).map(|i| format!("t-{i:03}")).collect::<Vec<_>>());
    }

    #[test]
    fn a_folder_of_more_files_than_the_list_holds_keeps_its_row() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("folder.sqlite");
        init(&db_path).unwrap();
        let row = |id: &str, kind: &str, at: i64| {
            let mut item = queued(id, at);
            (item.batch_id, item.batch_kind) = (Some("b".into()), Some(kind.into()));
            (item.status, item.size, item.updated_at, item.completed_at) = ("completed".into(), 10, at, Some(at));
            item
        };
        let files = COMPLETED_LIST_LIMIT as i64 + 100;
        let rows: Vec<_> = (0..files).map(|n| row(&format!("f{n}"), "folder_download", 10_000 + n)).chain([row("folder", "folder_download_lazy", 1)]).collect();
        upsert_transfers_batch(&db_path, "p", &rows).unwrap();
        let listed = list_completed_transfers(&db_path).unwrap();
        let folder = listed.iter().find(|item| item.id == "folder").expect("the folder's row");
        assert_eq!((folder.size, folder.completed_at, folder.updated_at), (files as u64 * 10, Some(9_999 + files), 9_999 + files));
        assert_eq!(folder.folder_files, Some(files as u64), "all of them, not only the listed ones");

        // The last file is tried again, then given up: the page must read the list again both times.
        let stamp = || transfer_queue_summary(&db_path).unwrap().finished;
        let before = stamp();
        let mut last = row("last", "folder_download", 5);
        last.status = "queued".into();
        upsert_transfers_batch(&db_path, "p", &[last.clone()]).unwrap();
        let open = stamp();
        last.status = "cancelled".into();
        upsert_transfers_batch(&db_path, "p", &[last]).unwrap();
        assert!(before != open && open != stamp());
    }

    /// The completed list is the newest 2,500 by update time, in completion order, and neither list waits for the
    /// write lock (the page polls both every 1.8 s while transfers write).
    #[test]
    fn transfer_lists_are_capped_and_never_wait_for_the_writer() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("lists.sqlite");
        init(&db_path).unwrap();
        let total = COMPLETED_LIST_LIMIT as i64 + 100;
        let rows: Vec<TransferListItem> = (0..total)
            .map(|n| {
                let mut item = queued(&format!("c{n:05}"), n);
                item.status = "completed".into();
                item.updated_at = 10_000 + n;
                item.completed_at = Some(1_000_000 - n); // completion order runs opposite to update order
                item
            })
            .chain([queued("q1", 1)])
            .collect();
        upsert_transfers_batch(&db_path, "prof-1", &rows).unwrap();

        let completed = list_completed_transfers(&db_path).unwrap();
        assert_eq!(completed.len(), COMPLETED_LIST_LIMIT);
        let ids: Vec<&str> = completed.iter().map(|t| t.id.as_str()).collect();
        let expected: Vec<String> = (total - COMPLETED_LIST_LIMIT as i64..total).map(|n| format!("c{n:05}")).collect();
        assert_eq!(ids, expected, "newest by update time, ordered by completion time");
        assert_eq!(list_active_transfers(&db_path).unwrap().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["q1"]);

        let writer = open_conn(&db_path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let path = db_path.clone();
        let reader = std::thread::spawn(move || {
            let _ = tx.send((list_active_transfers(&path).map(|l| l.len()), list_completed_transfers(&path).map(|l| l.len())));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(writer);
        reader.join().unwrap();
        assert_eq!(got.ok(), Some((Ok(1), Ok(COMPLETED_LIST_LIMIT))), "a list waited for the write lock");
    }

    /// Round 57: every poll sent the whole queue, and a folder's row could count only the files in the list.
    #[test]
    fn a_long_queue_is_listed_in_part_and_counted_in_full() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("summary.sqlite");
        init(&db_path).unwrap();
        let total = ACTIVE_LIST_LIMIT as i64 + 500;
        let rows: Vec<TransferListItem> = (0..total)
            .map(|n| {
                let mut item = queued(&format!("t{n:05}"), n);
                item.batch_id = Some("b1".into());
                item.batch_name = Some("photos".into());
                item.relative_path = Some(format!("{}/{n}.jpg", if n % 2 == 0 { "even" } else { "photos/odd" }));
                (item.size, item.done) = (10, 0);
                match n {
                    0..=99 => item.status = "completed".into(),
                    100 => item.status = "permanently_failed".into(),
                    101 => item.status = "cancelled".into(),
                    1400 => (item.status, item.done) = ("running".into(), 4),
                    _ => {}
                }
                item
            })
            .collect();
        upsert_transfers_batch(&db_path, "prof-1", &rows).unwrap();

        let listed: std::collections::HashSet<String> = list_active_transfers(&db_path).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(listed.len(), ACTIVE_LIST_LIMIT + 1, "the limit and the failed one");
        for id in ["t00100", "t01400", "t00102", "t01100"] {
            assert!(listed.contains(id), "{id}: failed, running and the next ones are listed");
        }
        assert!(!listed.contains("t01499"), "the end of the queue is not listed");

        let summary = transfer_queue_summary(&db_path).unwrap();
        let live = total as u64 - 102;
        assert_eq!((summary.live, summary.live_bytes_left, summary.failed), (live, live * 10 - 4, 1));
        assert_eq!(summary.folders, [crate::models::TransferFolderTotals {
            batch_id: "b1".into(), files: live + 101, done_files: 100, failed_files: 1, size: (live + 101) * 10, done_bytes: 1004,
        }]);

        let finished = || transfer_queue_summary(&db_path).unwrap().finished;
        let mut row = rows[200].clone();
        row.done = 5;
        upsert_transfer(&db_path, "prof-1", &row, None, None).unwrap();
        assert_eq!(finished(), summary.finished, "progress does not make the finished list new");
        row.status = "completed".into();
        upsert_transfer(&db_path, "prof-1", &row, None, None).unwrap();
        let after_one_more = finished();
        assert_ne!(after_one_more, summary.finished);
        delete_transfer(&db_path, "t00000").unwrap();
        assert_ne!(finished(), after_one_more, "a removed row");

        let ids = |path: &str| {
            let folder = crate::models::TransferFolderRef { batch_id: "b1".into(), path: path.into() };
            transfer_ids_in_folders(&db_path, &[folder]).unwrap().len()
        };
        assert_eq!((ids(""), ids("even"), ids("odd"), ids("od")), (total as usize - 1, 749, 750, 0));
    }

    /// What the page asks every second or two, and what starts a batch, never reads all that ever finished.
    #[test]
    fn a_long_history_is_not_read_again_and_again() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("history_plan.sqlite");
        init(&db_path).unwrap();
        let conn = open_conn(&db_path).unwrap();
        let list = |tail: &str| format!("SELECT q.id FROM transfer_queue q LEFT JOIN transfer_resume r ON r.transfer_id = q.id {tail}");
        let finished = [FINISHED_SINCE.to_string(), list(&completed_tail()), FINISHED_STAMP.to_string()];
        let others = [list(UNFINISHED), TO_START.to_string(), list(&active_tail()), ANY_UNFINISHED.to_string(), NEXT_SMALL.to_string()];
        for (sql, of_finished) in finished.iter().map(|sql| (sql, true)).chain(others.iter().map(|sql| (sql, false))) {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let marks = vec![0; stmt.parameter_count()];
            let steps: Vec<String> =
                stmt.query_map(rusqlite::params_from_iter(marks), |row| row.get(3)).unwrap().map(|row| row.unwrap()).collect();
            // The count in the stamp needs the index alone.
            let reads_all = |step: &&String| {
                (step.starts_with("SCAN q") || step.starts_with("SCAN transfer_queue")) && !step.contains("idx_transfer_queue_finished")
                    || of_finished && step.contains("USING INDEX idx_transfer_queue_status_started")
                    || step.contains("USING INDEX idx_transfer_queue_profile")
            };
            assert_eq!(steps.iter().find(reads_all), None, "{sql}\n{steps:#?}");
        }
    }

    /// Starting one file must not read and sort the whole queue (10,000 queued files: 200,000 steps each before).
    /// The plan is checked, not the time; an old database gets the new index when it is opened.
    #[test]
    fn claiming_a_transfer_never_sorts_the_queue() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("claim_plan.sqlite");
        init(&db_path).unwrap();
        for id in 0..50 {
            upsert_transfer(&db_path, "prof-1", &queued(&format!("t{id}"), id), None, None).unwrap();
        }
        let plan = || -> Vec<String> {
            let conn = open_conn(&db_path).unwrap();
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {CLAIM_SQL}")).unwrap();
            let rows = stmt.query_map(params![0, 4, 4], |row| row.get(3)).unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        assert!(!plan().iter().any(|step| step.contains("TEMP B-TREE")), "{:#?}", plan());

        open_conn(&db_path)
            .unwrap()
            .execute_batch(
                "DROP INDEX IF EXISTS idx_transfer_queue_status_started;
                 CREATE INDEX idx_transfer_queue_status ON transfer_queue(status);
                 CREATE INDEX idx_transfer_queue_updated ON transfer_queue(updated_at DESC);
                 CREATE INDEX idx_transfer_queue_status_updated ON transfer_queue(status, updated_at DESC, started_at DESC);",
            )
            .unwrap();
        init(&db_path).unwrap();
        assert!(!plan().iter().any(|step| step.contains("TEMP B-TREE")), "{:#?}", plan());
        let conn = open_conn(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'transfer_queue' AND sql IS NOT NULL ORDER BY name")
            .unwrap();
        let left: Vec<String> = stmt.query_map([], |row| row.get(0)).unwrap().map(|row| row.unwrap()).collect();
        assert_eq!(
            left,
            [
                "idx_transfer_queue_batch",
                "idx_transfer_queue_finished",
                "idx_transfer_queue_profile",
                "idx_transfer_queue_status_started",
                "idx_transfers_pagination"
            ]
        );
    }

    /// A queue table from before `mcp_local_roots` gets the column on open; its rows read as GUI items (no roots).
    /// Roots stored with a batch survive later status upserts; an unreadable stored value is an error.
    #[test]
    fn mcp_local_roots_column_migrates_an_old_db_and_round_trips() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("old.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE transfer_queue (
                  id TEXT PRIMARY KEY, profile_id TEXT NOT NULL, direction TEXT NOT NULL, name TEXT NOT NULL,
                  local_path TEXT, remote_path TEXT NOT NULL, status TEXT NOT NULL,
                  size INTEGER NOT NULL DEFAULT 0, done INTEGER NOT NULL DEFAULT 0, speed INTEGER NOT NULL DEFAULT 0,
                  error TEXT, attempts INTEGER NOT NULL DEFAULT 0, started_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO transfer_queue (id, profile_id, direction, name, remote_path, status, started_at, updated_at)
                   VALUES ('old', 'prof-1', 'down', 'old.dat', '/remote/old.dat', 'completed', 1, 1);",
            )
            .unwrap();
        }
        init(&db_path).unwrap();
        assert_eq!(get_transfer_mcp_roots(&db_path, "old").unwrap(), None);
        assert_eq!(get_transfer(&db_path, "old").unwrap().unwrap().status, "completed");
        assert_eq!(get_transfer_mcp_roots(&db_path, "missing").unwrap(), None);

        let roots = crate::mcp::security::McpLocalRoots { profile_root: Some(r"C:\p".into()), app_root: Some(r"C:\a".into()) };
        let mut mcp = queued("mcp", 10);
        upsert_transfers_batch_with_mcp_roots(&db_path, "prof-1", &[mcp.clone(), queued("mcp-2", 11)], Some(&roots))
            .unwrap();
        upsert_transfers_batch(&db_path, "prof-1", &[queued("gui", 12)]).unwrap();
        mcp.status = "running".into();
        upsert_transfer(&db_path, "prof-1", &mcp, None, None).unwrap();
        upsert_transfers_batch(&db_path, "prof-1", &[mcp]).unwrap();
        assert_eq!(get_transfer_mcp_roots(&db_path, "mcp").unwrap(), Some(roots.clone()), "kept across upserts");
        assert_eq!(get_transfer_mcp_roots(&db_path, "mcp-2").unwrap(), Some(roots));
        assert_eq!(get_transfer_mcp_roots(&db_path, "gui").unwrap(), None);

        open_conn(&db_path).unwrap().execute("UPDATE transfer_queue SET mcp_local_roots = 'nope' WHERE id = 'gui'", []).unwrap();
        assert!(get_transfer_mcp_roots(&db_path, "gui").is_err(), "fails closed");
    }

    /// maxParallelDownloads / maxParallelUploads: with caps 1/1 and 3 downloads + 1 upload queued, one of each runs;
    /// each direction stays FIFO, and a full direction does not block the other.
    #[test]
    fn test_claim_respects_per_direction_caps_and_stays_fifo() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_claim_caps.sqlite");
        init(&db_path).unwrap();
        let up = TransferListItem { direction: "up".into(), ..queued("u1", 4000) };
        for item in [queued("d1", 1000), queued("d2", 2000), queued("d3", 3000), up] {
            upsert_transfer(&db_path, "prof-1", &item, None, None).unwrap();
        }
        let claim = || claim_next_queued_transfer(&db_path, 1, 1).unwrap().map(|t| t.id);
        assert_eq!(claim().as_deref(), Some("d1"));
        assert_eq!(claim().as_deref(), Some("u1"), "the upload is not blocked by queued downloads");
        assert_eq!(claim(), None, "both directions are at their cap");

        let mut done = get_transfer(&db_path, "d1").unwrap().unwrap();
        done.status = "completed".into();
        upsert_transfer(&db_path, "prof-1", &done, None, None).unwrap();
        assert_eq!(claim().as_deref(), Some("d2"));
        assert_eq!(claim(), None);
        assert_eq!(claim_next_queued_transfer(&db_path, 0, 0).unwrap().map(|t| t.id).as_deref(), Some("d3"), "0 = no cap");
    }

    #[test]
    fn test_concurrent_capped_claims_never_exceed_the_cap_or_repeat() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_claim_caps_race.sqlite");
        init(&db_path).unwrap();
        for i in 0..50 {
            upsert_transfer(&db_path, "prof-1", &queued(&format!("t-{i:03}"), 1000 + i), None, None).unwrap();
        }
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (db_path, barrier) = (db_path.clone(), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    std::iter::from_fn(|| claim_next_queued_transfer(&db_path, 3, 1).unwrap()).map(|t| t.id).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<String> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
        all.sort();
        assert_eq!(all, ["t-000", "t-001", "t-002"], "exactly the 3 oldest, each once");
    }

    #[test]
    fn test_concurrent_claims_never_return_the_same_transfer() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_claim_race.sqlite");
        init(&db_path).unwrap();
        for i in 0..200 {
            upsert_transfer(&db_path, "prof-1", &queued(&format!("t-{i:03}"), 1000 + i), None, None).unwrap();
        }
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (db_path, barrier) = (db_path.clone(), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    std::iter::from_fn(|| claim_next_queued_transfer(&db_path, 0, 0).unwrap()).map(|t| t.id).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<String> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 200);
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 200, "a transfer was claimed twice");
    }

    #[test]
    fn test_list_transfers_pagination_and_bounds() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_pagination.sqlite");
        init(&db_path).unwrap();

        // Insert 220 dummy transfers
        for i in 0..220 {
            let item = TransferListItem {
                id: format!("t-{i:04}"),
                profile_id: "prof-1".into(),
                name: format!("file_{i}.dat"),
                direction: "download".into(),
                status: "queued".into(),
                local_path: None,
                remote_path: format!("/remote/{i}.dat"),
                remote_source_path: None,
                source_profile_id: None,
                batch_id: None,
                batch_name: None,
                batch_kind: None,
                relative_path: None,
                local_temp_path: None,
                remote_temp_path: None,
                transport_mode: None,
                stream_count: None,
                folder_files: None,
                block_size: None,
                scheduler_lane: None,
                size: 100,
                done: 0,
                speed: 0,
                eta_secs: None,
                completed_at: None,
                duration_ms: None,
                indeterminate: false,
                session_label: None,
                resume_capable: true,
                error: None,
                attempts: 0,
                started_at: 1000 + i,
                updated_at: 1000 + i,
            };
            upsert_transfer(&db_path, "prof-1", &item, None, None).unwrap();
        }

        // Unbounded query capped at 200
        let list = list_transfers(&db_path).unwrap();
        assert_eq!(list.len(), 200);

        // Paginated queries with limit 50
        let (page1, cursor1) = list_transfers_paginated(&db_path, Some(50), None).unwrap();
        assert_eq!(page1.len(), 50);
        assert!(cursor1.is_some());

        let (page2, cursor2) = list_transfers_paginated(&db_path, Some(50), cursor1.as_deref()).unwrap();
        assert_eq!(page2.len(), 50);
        assert!(cursor2.is_some());
        assert_ne!(page1[0].id, page2[0].id);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod private_data_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn data_dir_database_wal_and_log_files_are_private() {
        let base = crate::test_dir::tempdir().unwrap();
        let fresh = base.path().join("share").join("FireSendDesktop");
        ensure_private_data_dir(&fresh);
        assert_eq!(mode(&fresh), 0o700, "a new data folder");
        let loose = base.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        set_mode(&loose, 0o755);
        ensure_private_data_dir(&loose);
        assert_eq!(mode(&loose), 0o700, "an existing folder of ours is tightened");

        // A new database: the file and the -wal/-shm SQLite makes next to it (kept open by the engine) are 0600.
        let db = fresh.join("firesend-desktop.sqlite");
        init(&db).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let path = PathBuf::from(format!("{}{suffix}", db.display()));
            assert_eq!(mode(&path), 0o600, "{}", path.display());
        }
        // An existing database of ours is tightened.
        let old = loose.join("old.sqlite");
        std::fs::write(&old, b"").unwrap();
        set_mode(&old, 0o644);
        init(&old).unwrap();
        assert_eq!(mode(&old), 0o600);

        // Logs: tightened; a link is left alone and its target untouched.
        let log = loose.join("startup-crash.log");
        std::fs::write(&log, b"x").unwrap();
        set_mode(&log, 0o644);
        make_private_file(&log);
        assert_eq!(mode(&log), 0o600);
        let target = base.path().join("target.txt");
        std::fs::write(&target, b"x").unwrap();
        set_mode(&target, 0o644);
        std::os::unix::fs::symlink(&target, loose.join("link.log")).unwrap();
        make_private_file(&loose.join("link.log"));
        assert_eq!(mode(&target), 0o644);
    }

    /// A data folder owned by another user is never chmodded (a warning is printed instead). Needs root to hand
    /// the folder to another uid; skipped otherwise.
    #[test]
    fn a_data_dir_of_another_user_is_left_alone() {
        if current_euid() != 0 {
            return;
        }
        let base = crate::test_dir::tempdir().unwrap();
        let theirs = base.path().join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        set_mode(&theirs, 0o755);
        std::os::unix::fs::chown(&theirs, Some(4242), Some(4242)).unwrap();
        let warning = tighten_data_dir(&theirs).unwrap_err();
        assert!(warning.contains("owned by uid 4242"), "{warning}");
        ensure_private_data_dir(&theirs);
        assert_eq!(mode(&theirs), 0o755);
    }
}

#[cfg(test)]
mod sha256_choice_migration_tests {
    use super::*;
    use crate::models::TransferSettings;

    fn save(db: &Path, id: &str, sha256: Option<bool>) {
        let input = ProfileInput {
            id: Some(id.into()),
            name: id.into(),
            host: "d13.example".into(),
            port: 22,
            username: "u".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            transfer_settings: TransferSettings { integrity_verify_sha256: sha256, retry_cap: Some(4), ..Default::default() },
            ..Default::default()
        };
        save_profile(db, &input).unwrap();
    }

    /// The stored `integrityVerifySha256` (Null when absent) and `retryCap` of a profile, as JSON.
    fn stored(db: &Path, id: &str) -> (serde_json::Value, serde_json::Value) {
        let raw: String = open_conn(db)
            .unwrap()
            .query_row("SELECT transfer_settings_json FROM profiles WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        (v["integrityVerifySha256"].clone(), v["retryCap"].clone())
    }

    fn user_version(db: &Path) -> i64 {
        open_conn(db).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
    }

    /// d13: profiles of a database from before spec 189 with SHA-256 off follow the app setting; a profile saved
    /// "Never" under the new schema stays "Never"; a second run changes nothing.
    #[test]
    fn profiles_saved_before_spec_189_with_sha256_off_follow_the_app_setting() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("d13.sqlite");
        init(&db).unwrap();
        save(&db, "old-off", Some(false));
        save(&db, "old-on", Some(true));
        save(&db, "old-unset", None);
        // What every build before round 41 left: schema version 2.
        open_conn(&db).unwrap().execute_batch("PRAGMA user_version = 2;").unwrap();

        init(&db).unwrap();
        assert_eq!(stored(&db, "old-off"), (serde_json::Value::Null, serde_json::json!(4)), "off -> app setting, rest kept");
        assert_eq!(stored(&db, "old-on").0, serde_json::json!(true));
        assert_eq!(stored(&db, "old-unset").0, serde_json::Value::Null);
        assert_eq!(user_version(&db), SCHEMA_SHA256_CHOICE);
        let merged = get_profile(&db, "old-off").unwrap().unwrap().transfer_settings;
        assert_eq!(merged.integrity_verify_sha256, None, "read back: follows the app setting");

        save(&db, "new-never", Some(false));
        init(&db).unwrap();
        assert_eq!(stored(&db, "new-never").0, serde_json::json!(false), "saved after the migration: stays Never");
        assert_eq!(stored(&db, "old-off").0, serde_json::Value::Null);
        assert_eq!(stored(&db, "old-on").0, serde_json::json!(true));
        assert_eq!(user_version(&db), SCHEMA_SHA256_CHOICE);

        // A new database starts at the new schema: its first "Never" is kept.
        let fresh = dir.path().join("fresh.sqlite");
        init(&fresh).unwrap();
        assert_eq!(user_version(&fresh), SCHEMA_SHA256_CHOICE);
        save(&fresh, "never", Some(false));
        init(&fresh).unwrap();
        assert_eq!(stored(&fresh, "never").0, serde_json::json!(false));
    }
}

#[cfg(test)]
mod proxy_password_storage_tests {
    use super::*;

    /// Spec f8: the display formats survive a save (serde used to drop them); an unknown value is stored as None.
    #[test]
    fn display_formats_round_trip_and_unknown_values_are_stored_as_none() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("formats.sqlite");
        init(&db).unwrap();
        let formats = |db: &Path| {
            let v = serde_json::to_value(get_desktop_settings(db).unwrap()).unwrap();
            (v["filesizeDisplayFormat"].clone(), v["datetimeDisplayFormat"].clone())
        };
        // As the frontend sends them (JSON over IPC), next to an ordinary setting.
        for (size, date) in [
            ("binary_iec", "iso"), ("decimal_si", "locale"), ("bytes", "relative"),
            ("auto", "iso"), ("french", "locale"), ("cyrillic", "relative"),
        ] {
            let sent = serde_json::json!({ "theme": "dark", "filesizeDisplayFormat": size, "datetimeDisplayFormat": date });
            set_desktop_settings(&db, &serde_json::from_value(sent).unwrap()).unwrap();
            assert_eq!(formats(&db), (serde_json::json!(size), serde_json::json!(date)));
            assert_eq!(get_desktop_settings(&db).unwrap().theme.as_deref(), Some("dark"));
        }
        let unknown = serde_json::json!({ "filesizeDisplayFormat": "furlongs", "datetimeDisplayFormat": 7 });
        set_desktop_settings(&db, &serde_json::from_value(unknown).unwrap()).unwrap();
        assert_eq!(formats(&db), (serde_json::Value::Null, serde_json::Value::Null));
        // A stored row written with an unknown value (an older or newer build) reads as None too.
        set_setting_json(&db, DESKTOP_SETTINGS_KEY, r#"{"filesizeDisplayFormat":"BYTES","datetimeDisplayFormat":"iso"}"#).unwrap();
        assert_eq!(formats(&db), (serde_json::Value::Null, serde_json::json!("iso")));
    }

    #[test]
    fn desktop_settings_never_store_or_return_the_proxy_password() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("proxy.sqlite");
        init(&db).unwrap();
        let settings = DesktopSettings {
            proxy_host: Some("proxy.example".into()),
            proxy_password: Some("hunter2-proxy".into()),
            ..DesktopSettings::default()
        };
        set_desktop_settings(&db, &settings).unwrap();
        let raw = get_setting_json(&db, DESKTOP_SETTINGS_KEY).unwrap().unwrap();
        assert!(!raw.contains("hunter2-proxy"), "proxy password reached SQLite: {raw}");

        // A row written by an older build still holds it; reads never hand it out.
        let legacy = DesktopSettings { proxy_password: Some("old".into()), ..settings };
        set_setting_json(&db, DESKTOP_SETTINGS_KEY, &serde_json::to_string(&legacy).unwrap()).unwrap();
        assert_eq!(stored_desktop_settings(&db).unwrap().proxy_password.as_deref(), Some("old"));
        let read = get_desktop_settings(&db).unwrap();
        assert_eq!(read.proxy_password, None);
        assert_eq!(read.proxy_host.as_deref(), Some("proxy.example"));
    }
}

#[cfg(test)]
mod app_db_path_tests {
    use super::*;

    /// The command line and the MCP server looked in a folder of their own and found no connection of the app.
    #[test]
    fn the_command_line_finds_the_database_of_the_app() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], APP_ID);
        let base = crate::test_dir::tempdir().unwrap();
        let [exe, app, old] = ["exe", "app", "old"].map(|name| base.path().join(name));
        for dir in [&exe, &app, &old] {
            std::fs::create_dir(dir).unwrap();
        }
        let find = |custom: Option<&str>| app_db_path(custom, Some(&exe), &app, &old);
        assert_eq!(find(None), app.join(DB_FILE), "nothing there yet");
        std::fs::write(old.join(DB_FILE), "").unwrap();
        assert_eq!(find(None), old.join(DB_FILE), "only the command line was ever used");
        std::fs::write(app.join(DB_FILE), "").unwrap();
        assert_eq!(find(None), app.join(DB_FILE), "the app's own wins");
        assert_eq!(find(Some(" ")), app.join(DB_FILE), "an empty variable is none");
        std::fs::create_dir(exe.join("data")).unwrap();
        assert_eq!(find(None), exe.join("data").join(DB_FILE), "a portable copy");
        assert_eq!(find(Some("elsewhere")), Path::new("elsewhere").join(DB_FILE));
    }
}
