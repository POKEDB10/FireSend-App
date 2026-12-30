//! End-to-end suite for the `firesend` CLI (round 28): every subcommand and flag of `firesend --help`, run as the real
//! binary against `tools/sftp_test_server.py` (port 0, never 2241/2242). Each case checks the exit code, the text on
//! stdout/stderr and the files on both sides (SHA-256). Every run has its own temp data dir and `--db`, stdin is the
//! null device (batch mode), `SSH_AUTH_SOCK` points nowhere and USERNAME/USER are unique, so no case touches the
//! user's app data, SSH agent or a running FireSend GUI. Host keys are trusted the way the app does
//! (`common::trust_test_server`). How to run and what it needs: `tools/e2e/README.md`.
//!
//! Not run on purpose: `mount` success (registers a Windows Cloud Files sync root, a system change),
//! `mcp install` into the real home (the success case writes to a temp APPDATA / XDG_CONFIG_HOME only), an
//! interactive `--accept-new` (needs a terminal; batch refusal is in `host_key_cli_live.rs`).

mod common;

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

// ── Fixture server ───────────────────────────────────────────────────────────

struct Fixture {
    child: Child,
    port: u16,
    root: PathBuf,
    log: Arc<Mutex<Vec<String>>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn log_lines(&self, needle: &str) -> Vec<String> {
        self.log.lock().unwrap().iter().filter(|l| l.contains(needle)).cloned().collect()
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

/// `tools/sftp_test_server.py --port 0 --root <root> --username user --password pass <extra>`.
fn fixture(root: &Path, extra: &[&str]) -> Fixture {
    std::fs::create_dir_all(root).unwrap();
    let mut child = Command::new("python")
        .arg(repo_root().join("tools/sftp_test_server.py"))
        .args(["--host", "127.0.0.1", "--port", "0", "--root"])
        .arg(root)
        .args(["--username", "user", "--password", "pass"])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tools/sftp_test_server.py (python with asyncssh on PATH)");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let port = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "fixture exited before listening");
        if let Some(rest) = line.split("listening on 127.0.0.1:").nth(1) {
            break rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u16>().unwrap();
        }
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    std::thread::spawn(move || {
        for l in reader.lines().map_while(Result::ok) {
            sink.lock().unwrap().push(l);
        }
    });
    Fixture { child, port, root: root.to_path_buf(), log }
}

// ── CLI runner ───────────────────────────────────────────────────────────────

/// One isolated CLI home: temp data dir, its own database.
struct Env {
    dir: firesend_desktop::test_dir::TestDir,
    db: PathBuf,
}

fn env() -> Env {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("cli.sqlite");
    firesend_desktop::app_db::init(&db).unwrap();
    Env { dir, db }
}

#[derive(Debug)]
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self) -> &Self {
        assert_eq!(self.code, 0, "expected success:\n{self}");
        self
    }
    fn fails_with(&self, text: &str) -> &Self {
        assert_ne!(self.code, 0, "expected a failure:\n{self}");
        assert!(self.stderr.contains(text) || self.stdout.contains(text), "expected {text:?} in the output:\n{self}");
        self
    }
    fn json(&self) -> serde_json::Value {
        // Transfers print progress lines before the JSON document in some modes: parse from the first '{' or '['.
        let start = self.stdout.find(['{', '[']).unwrap_or_else(|| panic!("no JSON in stdout:\n{self}"));
        serde_json::from_str(&self.stdout[start..]).unwrap_or_else(|e| panic!("bad JSON ({e}):\n{self}"))
    }
}

impl std::fmt::Display for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit {}\n--- stdout\n{}\n--- stderr\n{}", self.code, self.stdout, self.stderr)
    }
}

fn spawn_cli(env: &Env, args: &[&str]) -> Child {
    spawn_cli_db(env, args, true)
}

/// `with_db = false`: the args as given (for flags that would swallow an appended `--db`).
fn spawn_cli_db(env: &Env, args: &[&str], with_db: bool) -> Child {
    let user = format!("firesend-cli-e2e-{}", std::process::id());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_firesend"));
    cmd.args(args);
    if with_db {
        cmd.arg("--db").arg(&env.db);
    }
    cmd.current_dir(env.dir.path())
        .env("FIRESEND_DATA_DIR", env.dir.path())
        .env("SSH_AUTH_SOCK", env.dir.path().join("no-agent"))
        .env("USERNAME", &user)
        .env("USER", &user)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run firesend")
}

/// Runs `firesend <args> --db <db>` to the end (at most 180 s).
fn cli(env: &Env, args: &[&str]) -> Out {
    finish(spawn_cli(env, args), Duration::from_secs(180), args)
}

fn finish(mut child: Child, limit: Duration, args: &[&str]) -> Out {
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            panic!("firesend {args:?} did not finish in {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Out { code: status.code().unwrap_or(-1), stdout: out_t.join().unwrap(), stderr: err_t.join().unwrap() }
}

/// Ad-hoc connection flags for a fixture.
fn adhoc(port: u16) -> Vec<String> {
    ["--host", "127.0.0.1", "--port", &port.to_string(), "--user", "user", "--password", "pass"].map(String::from).to_vec()
}

fn with<'a>(head: &[&'a str], tail: &'a [String]) -> Vec<&'a str> {
    head.iter().copied().chain(tail.iter().map(String::as_str)).collect()
}

fn trust(env: &Env, fx: &Fixture) {
    common::trust_test_server(&env.db, "127.0.0.1", fx.port);
}

/// On Linux all tests of a program share one database, and the system gives a free port out again.
#[test]
fn a_test_server_on_a_reused_port_is_trusted() {
    use firesend_desktop::app_db;
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    let host = app_db::canonical_host_key_id("127.0.0.1", fx.port);
    assert!(app_db::add_host_key(&env.db, &host, "ssh-rsa", "SHA256:earlier-server", "test", false).unwrap());
    trust(&env, &fx);
}

// ── Files ────────────────────────────────────────────────────────────────────

/// Deterministic, incompressible-enough bytes (xorshift), so every file has its own SHA-256.
fn data(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn sha(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))))
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ── Help and argument parsing ────────────────────────────────────────────────

/// Every command and option `firesend help all` shows. A new one fails this test until it gets a case here.
const COMMANDS: &[&str] = &[
    "add", "login", "servers", "remove", "import-ssh-config", "ls", "put", "get", "sync", "rm", "relay", "watch", "mcp",
    "status", "mount",
];
const OPTIONS: &[&str] = &[
    "--json", "--mode", "--dry-run", "--delete", "--config", "--profile", "--protocol", "--host", "--port", "--user", "--password",
    "--key", "--db", "--hostkey", "--accept-new", "--help", "--version", "--stdio", "--http", "--yes",
];

#[test]
fn cli_live_help_lists_every_subcommand_and_option_and_bad_arguments_fail() {
    let env = env();
    let help = cli(&env, &["--help"]).ok().stdout.clone();
    for same in [&["-h"][..], &["help"]] {
        assert_eq!(cli(&env, same).ok().stdout, help, "{same:?}");
    }
    assert_eq!(finish(spawn_cli_db(&env, &[], false), Duration::from_secs(60), &[]).ok().stdout, help);
    assert!(help.lines().count() <= 30, "one screen:\n{help}");
    let names: Vec<_> = firesend_desktop::cli::COMMANDS.iter().map(|c| c.names[0]).collect();
    assert_eq!(names, COMMANDS, "a command this suite does not cover");
    for name in COMMANDS {
        let own = cli(&env, &["help", name]).ok().stdout.clone();
        assert!(own.starts_with(&format!("firesend {name}")), "{own}");
        assert_eq!(cli(&env, &[name, "--help"]).ok().stdout, own);
    }
    cli(&env, &["help", "frobnicate"]).fails_with("no help for 'frobnicate'");
    let all = cli(&env, &["help", "all"]).ok().stdout.clone();
    let opts: BTreeSet<String> = all
        .split(|c: char| c.is_whitespace() || ",[]`;".contains(c))
        .filter(|w| w.starts_with("--") && w.len() > 2 && w[2..].chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .map(str::to_string)
        .collect();
    assert_eq!(opts, OPTIONS.iter().map(|s| s.to_string()).collect(), "help lists an option this suite does not cover");

    for v in ["-v", "--version"] {
        assert!(cli(&env, &[v]).ok().stdout.starts_with(&format!("firesend {} ", env!("CARGO_PKG_VERSION"))));
    }
    cli(&env, &["status", "--bogus"]).fails_with("Unknown option: --bogus");
    cli(&env, &["frobnicate"]).fails_with("There is no command 'frobnicate'. See: firesend help");
    cli(&env, &["sycn"]).fails_with("Did you mean sync?");
    let none = Env { db: env.dir.path().join("none.sqlite"), dir: firesend_desktop::test_dir::tempdir().unwrap() };
    cli(&none, &["sycn"]).fails_with("Did you mean sync?");
    assert!(!none.db.exists(), "a mistyped command makes no database");
    assert_eq!(cli(&env, &["status", "--json=yes"]).fails_with("--json takes no value").stdout, "");
    for flag in ["--mode", "--profile", "--protocol", "--host", "--port", "--user", "--password", "--key", "--db", "--config", "--hostkey"] {
        let args = ["status", flag];
        finish(spawn_cli_db(&env, &args, false), Duration::from_secs(60), &args).fails_with(&format!("{flag} requires"));
    }
    // A port that is not a number must not silently become 22 (another server).
    cli(&env, &["ls", "/", "--host", "127.0.0.1", "--port", "22o0"]).fails_with("--port must be a number from 1 to 65535");
    cli(&env, &["ls", "/", "--host", "127.0.0.1", "--port=99999"]).fails_with("--port must be a number from 1 to 65535");
    cli(&env, &["ls", "/", "--host", "127.0.0.1", "-p", "0"]).fails_with("--port must be a number from 1 to 65535");
}

/// What the uninstaller runs when everything has to go.
#[test]
fn cli_forget_everything_empties_the_database_and_the_password_store() {
    let env = env();
    let id = format!("cli-forget-{}", std::process::id());
    let input = firesend_desktop::models::ProfileInput {
        id: Some(id.clone()),
        name: "forget".into(),
        host: "10.0.0.9".into(),
        port: 22,
        username: "root".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        ..Default::default()
    };
    firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
    firesend_desktop::ssh::store_profile_secret(&id, r#"{"password":"forget_me"}"#).unwrap();
    cli(&env, &["forget-everything"]).ok();
    assert!(firesend_desktop::app_db::list_profiles(&env.db).unwrap().is_empty());
    let entry = keyring::Entry::new(firesend_desktop::state::KEYCHAIN_SERVICE, &format!("profile:{id}")).unwrap();
    assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry)), "the saved password must be gone");

    // A word it does not know must never end in a reset of everything.
    firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
    cli(&env, &["forget-everything", "assistants"]).fails_with("Usage: firesend forget-everything");
    for args in [&["forget-something"][..], &["forget-assistants"], &["forget-proxy", "now"]] {
        finish(spawn_cli_db(&env, args, false), Duration::from_secs(60), args).fails_with("Usage: firesend forget-everything");
    }
    for args in [&["forget-everything", "--dry-run"][..], &["forget-everything", "--profile", "forget"]] {
        cli(&env, args).fails_with("This command takes no other options.");
    }
    let joined = format!("--db={}", s(&env.db));
    let args = ["forget-everything", &joined, "--dry-run"];
    finish(spawn_cli_db(&env, &args, false), Duration::from_secs(60), &args).fails_with("This command takes no other options.");
    assert_eq!(firesend_desktop::app_db::list_profiles(&env.db).unwrap().len(), 1);

    // Nothing there: nothing is made either.
    // Not about a database.
    cli(&env, &["forget-assistants", "x"]).fails_with("This command takes no other options.");
    let none = env.dir.path().join("none.sqlite");
    let args = ["forget-everything", "--db", &s(&none)];
    assert!(spawn_cli_db(&env, &args, false).wait().unwrap().success());
    assert!(!none.exists());
}

// ── Local commands: status, profiles, import-ssh-config ──────────────────────

#[test]
fn cli_live_status_profiles_and_import_ssh_config() {
    let env = env();
    let db = s(&env.db);
    let status = cli(&env, &["status"]);
    assert!(status.ok().stdout.contains(&db), "{status}");
    let v = cli(&env, &["status", "--json"]).json();
    assert_eq!((v["db_path"].as_str(), v["profiles_count"].as_u64()), (Some(db.as_str()), Some(0)));

    assert_eq!(cli(&env, &["profiles", "--json"]).json(), serde_json::json!([]));
    // A remote command with neither a saved profile nor --host.
    cli(&env, &["ls", "/"]).fails_with("firesend add user@example.com");

    let config = env.dir.path().join("ssh_config");
    std::fs::write(&config, "Host alpha\n  HostName 127.0.0.1\n  User u1\n  Port 2200\n\nHost beta\n  HostName 192.0.2.7\n  User u2\n").unwrap();
    let imported = cli(&env, &["import-ssh-config", &s(&config)]);
    assert!(imported.ok().stdout.contains("2 imported, 0 skipped"), "{imported}");
    let profiles = cli(&env, &["profiles", "--json"]).json();
    let hosts: BTreeSet<(String, i64, String)> = profiles
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["host"].as_str().unwrap().into(), p["port"].as_i64().unwrap(), p["username"].as_str().unwrap().into()))
        .collect();
    assert_eq!(hosts, BTreeSet::from([("127.0.0.1".into(), 2200, "u1".into()), ("192.0.2.7".into(), 22, "u2".into())]));
    let table = cli(&env, &["profiles"]);
    assert!(table.ok().stdout.contains("alpha") && table.stdout.contains("192.0.2.7"), "{table}");
    let again = cli(&env, &["import-ssh-config", &s(&config), "--json"]).json();
    assert_eq!((again["importedCount"].as_u64(), again["skippedCount"].as_u64()), (Some(0), Some(2)), "{again}");

    cli(&env, &["import-ssh-config", &s(&env.dir.path().join("missing_config"))]).fails_with("SSH config file not found");
    cli(&env, &["ls", "/", "--profile", "nosuch"]).fails_with("Profile 'nosuch' not found");
    // It took the one saved last, also to delete on.
    cli(&env, &["rm", "/x"]).fails_with("Which server? Write its name before the path, like");
}

// ── Remote single-file commands: ls, put/upload, get/download, rm ─────────────

/// Ids of the ad-hoc profiles the CLI left saved in this database.
fn adhoc_ids(env: &Env) -> Vec<String> {
    let conn = rusqlite::Connection::open(&env.db).unwrap();
    let mut stmt = conn.prepare("SELECT id FROM profiles WHERE id LIKE 'adhoc_%'").unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Ids of every ad-hoc profile the CLI used here: the profile is removed when the command ends, its transfers stay.
fn used_adhoc_ids(env: &Env) -> Vec<String> {
    let conn = rusqlite::Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT id FROM profiles WHERE id LIKE 'adhoc_%' UNION SELECT profile_id FROM transfer_queue WHERE profile_id LIKE 'adhoc_%'")
        .unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Round 39 item 5: a run killed before it could remove its one-off (`--host`) profile leaves it saved; the next start
/// removes it. One-off profiles of runs still going (here, the test process's own) and saved profiles are kept; an
/// `adhoc_<uuid>` from before Round 39 is removed only when it is more than a day old.
#[test]
fn cli_live_a_killed_runs_one_off_profile_is_removed_at_the_next_start() {
    let env = env();
    let fx = fixture(&env.dir.path().join("root"), &[]);
    trust(&env, &fx);
    let db = &env.db;
    let live_id = firesend_desktop::app_db::one_off_profile_id();
    let old_fresh = format!("adhoc_{}", uuid::Uuid::new_v4().simple());
    let old_aged = format!("adhoc_{}", uuid::Uuid::new_v4().simple());
    for id in [live_id.as_str(), "saved", "adhoc-not-one-off", old_fresh.as_str(), old_aged.as_str()] {
        let input = firesend_desktop::models::ProfileInput {
            id: Some(id.into()),
            name: id.into(),
            host: "127.0.0.1".into(),
            port: fx.port as i64,
            username: "user".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            ..Default::default()
        };
        firesend_desktop::app_db::save_profile(db, &input).unwrap();
    }
    let two_days_ago = chrono::Utc::now().timestamp_millis() - 48 * 3600 * 1000;
    rusqlite::Connection::open(db)
        .unwrap()
        .execute("UPDATE profiles SET created_at = ?1 WHERE id = ?2", rusqlite::params![two_days_ago, old_aged])
        .unwrap();

    // `watch` runs until it is stopped: kill it once its one-off profile is saved.
    let a = adhoc(fx.port);
    let mut watch = spawn_cli(&env, &with(&["watch", "/"], &a));
    let started = Instant::now();
    let killed_id = loop {
        let new: Vec<String> = adhoc_ids(&env).into_iter().filter(|id| ![&live_id, &old_fresh, &old_aged].contains(&id)).collect();
        if let [id] = new.as_slice() {
            break id.clone();
        }
        assert!(started.elapsed() < Duration::from_secs(60), "the watch run saved no one-off profile");
        std::thread::sleep(Duration::from_millis(100));
    };
    std::thread::sleep(Duration::from_millis(500));
    watch.kill().unwrap();
    watch.wait().unwrap();
    assert!(adhoc_ids(&env).contains(&killed_id), "a killed run cannot remove its own profile");

    let next = cli(&env, &["profiles", "--json"]);
    next.ok();
    let mut left: Vec<String> = next.json().as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect();
    left.sort();
    let mut expected = vec![live_id.clone(), "saved".to_string(), "adhoc-not-one-off".to_string(), old_fresh.clone()];
    expected.sort();
    assert_eq!(left, expected, "only the killed run's and the aged old-style one-off profiles are removed:\n{next}");
    assert_no_keyring_secret(&env);
}

/// The ad-hoc `--password` must stay in the process: nothing may be written to the OS keyring. If an entry is found
/// (a regression), it is removed again here so the test never leaves a secret behind, then the test fails.
fn assert_no_keyring_secret(env: &Env) {
    let mut leaked = Vec::new();
    for id in used_adhoc_ids(env) {
        let entry = keyring::Entry::new(firesend_desktop::state::KEYCHAIN_SERVICE, &format!("profile:{id}")).unwrap();
        if entry.get_password().is_ok() {
            let _ = entry.delete_credential();
            leaked.push(id);
        }
    }
    assert!(leaked.is_empty(), "the CLI stored the ad-hoc password in the OS keyring for {leaked:?} (removed again by the test)");
}

#[test]
fn cli_live_single_file_put_ls_get_rm_and_their_failures() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    let a = adhoc(fx.port);
    let local = env.dir.path().join("local");
    std::fs::create_dir_all(&local).unwrap();

    // Unknown host in batch mode: refused before any login, nothing stored.
    cli(&env, &with(&["ls", "/"], &a)).fails_with("HOST_KEY_UNKNOWN");
    trust(&env, &fx);

    let src = local.join("up.bin");
    std::fs::write(&src, data(3 * 1024 * 1024 + 17, 1)).unwrap();
    let put = cli(&env, &with(&["put", &s(&src), "/up.bin"], &a));
    assert!(put.ok().stdout.contains("Uploaded /up.bin (3.1 MB, "), "{put}");
    assert_eq!(sha(&fx.root.join("up.bin")), sha(&src));
    assert_no_keyring_secret(&env);

    let src2 = local.join("second.txt");
    std::fs::write(&src2, b"second file\n").unwrap();
    let v = cli(&env, &with(&["upload", &s(&src2), "/second.txt", "--json"], &a)).json();
    assert_eq!((v["status"].as_str(), v["bytes"].as_u64()), (Some("completed"), Some(12)), "{v}");
    assert_eq!(std::fs::read(fx.root.join("second.txt")).unwrap(), b"second file\n");

    let listing = cli(&env, &with(&["ls", "/"], &a));
    assert!(listing.ok().stdout.contains("up.bin") && listing.stdout.contains("second.txt"), "{listing}");
    let entries = cli(&env, &with(&["ls", "/", "--json"], &a)).json();
    let up = entries.as_array().unwrap().iter().find(|e| e["name"] == "up.bin").expect("up.bin listed");
    assert_eq!(up["size"].as_u64(), Some(3 * 1024 * 1024 + 17));

    let down = local.join("down.bin");
    let get = cli(&env, &with(&["get", "/up.bin", &s(&down)], &a));
    assert!(get.ok().stdout.contains("Downloaded"), "{get}");
    assert_eq!(sha(&down), sha(&src));
    let down2 = local.join("down2.txt");
    let v = cli(&env, &with(&["download", "/second.txt", &s(&down2), "--json"], &a)).json();
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(std::fs::read(&down2).unwrap(), b"second file\n");

    let rm = cli(&env, &with(&["rm", "/second.txt"], &a));
    assert!(rm.ok().stdout.contains("Deleted /second.txt"), "{rm}");
    assert!(!fx.root.join("second.txt").exists());
    let v = cli(&env, &with(&["rm", "/up.bin", "--json"], &a)).json();
    assert_eq!(v["status"], "deleted");
    assert!(!fx.root.join("up.bin").exists());

    // Failures: bad local path, bad remote path, missing argument.
    cli(&env, &with(&["put", &s(&local.join("missing.bin")), "/x.bin"], &a)).fails_with("Local file does not exist");
    assert!(!fx.root.join("x.bin").exists());
    let missing = local.join("missing-down.bin");
    cli(&env, &with(&["get", "/missing.bin", &s(&missing)], &a)).fails_with("Download failed");
    assert!(!missing.exists(), "a failed download leaves no file");
    cli(&env, &with(&["ls", "/no/such/dir"], &a)).fails_with("Command failed");
    // A missing path is an error on every server (it used to count as removed when the server said "No such
    // file", i.e. on OpenSSH and on Linux).
    cli(&env, &with(&["rm", "/no-such-file"], &a)).fails_with("/no-such-file does not exist on the server");
    cli(&env, &with(&["get"], &a)).fails_with("Which file?");
    // Never the whole server or the login folder itself, however it is written.
    std::fs::create_dir(fx.root.join("keep")).unwrap();
    std::fs::write(fx.root.join("keep/me.txt"), b"keep").unwrap();
    for path in ["/", "//", "/.", "/keep/..", ".", "..", "keep/.."] {
        let out = cli(&env, &with(&["rm", path], &a));
        assert_ne!(out.code, 0, "rm {path}: {out}");
        assert!(fx.root.join("keep/me.txt").exists(), "rm {path} deleted files");
    }
    cli(&env, &with(&["rm", "/keep/"], &a)).ok();
    assert!(!fx.root.join("keep").exists());
    #[cfg(windows)]
    cli(&env, &with(&["get", "/a:b.txt"], &a)).fails_with("cannot be saved on Windows");
    #[cfg(not(windows))]
    {
        std::fs::write(fx.root.join("a\u{1b}[31mred"), b"x").unwrap();
        let out = cli(&env, &with(&["ls", "/"], &a));
        assert!(out.ok().stdout.contains("a?[31mred") && !out.stdout.contains('\u{1b}'), "{out}");
    }
    cli(&env, &with(&["put"], &a)).fails_with("Which file?");
    cli(&env, &with(&["rm"], &a)).fails_with("What should be deleted?");

    // Wrong password and no credentials at all: the login fails, nothing is written on the server.
    let port = fx.port.to_string();
    let wrong = ["--host", "127.0.0.1", "--port", &port, "--user", "user", "--password", "nope"];
    std::fs::write(local.join("w.txt"), b"w").unwrap();
    let out = cli(&env, &with(&["put", &s(&local.join("w.txt")), "/w.txt"], &wrong.map(String::from)));
    assert_ne!(out.code, 0, "{out}");
    let none = ["--host", "127.0.0.1", "--port", &port, "--user", "user"];
    let out = cli(&env, &with(&["put", &s(&local.join("w.txt")), "/w.txt"], &none.map(String::from)));
    assert_ne!(out.code, 0, "{out}");
    assert!(!fx.root.join("w.txt").exists());
    assert_no_keyring_secret(&env);
    // Each ad-hoc run removes the profile it saved, on success and on failure alike.
    assert_eq!(adhoc_ids(&env), Vec::<String>::new(), "ad-hoc profiles left behind");
    assert!(!used_adhoc_ids(&env).is_empty(), "the transfers above keep their ad-hoc profile id");

    // A saved profile: by name with --password works; without one (nothing in the keyring) the login fails.
    let saved = firesend_desktop::models::ProfileInput {
        id: Some("e2e-saved".into()),
        name: "e2e-saved".into(),
        host: "127.0.0.1".into(),
        port: fx.port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    firesend_desktop::app_db::save_profile(&env.db, &saved).unwrap();
    std::fs::write(fx.root.join("by-profile.txt"), b"p").unwrap();
    let out = cli(&env, &["ls", "/", "--profile", "E2E-SAVED", "--password", "pass"]);
    assert!(out.ok().stdout.contains("by-profile.txt"), "{out}");
    let out = cli(&env, &["ls", "/", "--profile", "e2e-saved"]);
    assert_ne!(out.code, 0, "no stored credentials must not log in:\n{out}");
}

// ── Conflicts and refusals ───────────────────────────────────────────────────

/// `get` and `put` ignored the app's transfer settings, so the SHA-256 check that is on by default never ran.
#[test]
fn cli_live_get_and_put_follow_the_apps_checksum_setting() {
    use firesend_desktop::{app_db, models::{ProfileInput, TransferSettings}};
    let env = env();
    let fx = fixture(&env.dir.path().join("server"), &["--hash-mode", "wrong"]);
    trust(&env, &fx);
    std::fs::write(fx.root.join("f.bin"), data(200_000, 7)).unwrap();
    let local = env.dir.path().join("mine.bin");
    std::fs::write(&local, data(200_000, 8)).unwrap();
    let profile = ProfileInput {
        id: Some("p".into()),
        name: "p".into(),
        host: "127.0.0.1".into(),
        port: fx.port.into(),
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: true,
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    app_db::save_profile(&env.db, &profile).unwrap();
    let (got, mine) = (s(&env.dir.path().join("got.bin")), s(&local));
    let get = ["get", "/f.bin", &got, "--profile", "p", "--password", "pass"];
    cli(&env, &get).fails_with("SHA-256 integrity mismatch");
    assert!(!Path::new(&got).exists());
    cli(&env, &["put", &mine, "/up.bin", "--profile", "p", "--password", "pass"]).fails_with("SHA-256 integrity mismatch");
    assert!(!fx.root.join("up.bin").exists());

    // An address on the command line: nobody has allowed commands there, so only the size is checked.
    cli(&env, &with(&["get", "/f.bin", &got], &adhoc(fx.port))).ok();
    std::fs::remove_file(&got).unwrap();
    app_db::set_transfer_settings(&env.db, &TransferSettings { integrity_verify_sha256: Some(false), ..TransferSettings::app_defaults() }).unwrap();
    cli(&env, &get).ok();
    assert_eq!(sha(Path::new(&got)), sha(&fx.root.join("f.bin")));
}

/// The CLI has no conflict option: put and get replace an existing file (the new file takes its name only once
/// complete). A server that refuses the final rename leaves the old remote file as it was; a local target the OS
/// refuses fails and touches nothing. Rename/skip are GUI/MCP-queue choices (see the report).
#[test]
fn cli_live_overwrite_on_conflict_and_refused_writes_keep_the_old_file() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    let local = env.dir.path().join("local");
    std::fs::create_dir_all(&local).unwrap();

    std::fs::write(fx.root.join("c.bin"), b"old remote content").unwrap();
    let new = local.join("c.bin");
    std::fs::write(&new, data(300_000, 7)).unwrap();
    cli(&env, &with(&["put", &s(&new), "/c.bin"], &a)).ok();
    assert_eq!(sha(&fx.root.join("c.bin")), sha(&new), "put replaces the remote file");

    let target = local.join("existing.bin");
    std::fs::write(&target, b"old local content").unwrap();
    cli(&env, &with(&["get", "/c.bin", &s(&target)], &a)).ok();
    assert_eq!(sha(&target), sha(&new), "get replaces the local file");
    let leftovers: Vec<_> = std::fs::read_dir(&local).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 2, "no temp file left: {leftovers:?}");

    // A local target under a file (the OS refuses the folder): fails, nothing written.
    let blocker = local.join("blocker");
    std::fs::write(&blocker, b"a file, not a folder").unwrap();
    let out = cli(&env, &with(&["get", "/c.bin", &s(&blocker.join("x.bin"))], &a));
    assert_ne!(out.code, 0, "{out}");
    assert_eq!(std::fs::read(&blocker).unwrap(), b"a file, not a folder");

    // The server refuses to rename the upload into place: the CLI fails and the old remote file stays.
    drop(fx);
    let fx = fixture(&env.dir.path().join("remote"), &["--fail-rename-into-place"]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    let before = sha(&fx.root.join("c.bin"));
    let newer = local.join("newer.bin");
    std::fs::write(&newer, data(100_000, 8)).unwrap();
    cli(&env, &with(&["put", &s(&newer), "/c.bin"], &a)).fails_with("Upload failed");
    assert_eq!(sha(&fx.root.join("c.bin")), before, "a refused finalize keeps the old remote file");
}

/// A second sign-in that nobody needs costs the server work, and some allow only one at a time.
#[test]
fn cli_live_one_command_signs_in_once_and_says_when_no_password_is_there() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    let src = env.dir.path().join("a.txt");
    std::fs::write(&src, b"a").unwrap();
    let back = env.dir.path().join("b.txt");
    let mut before = 0;
    for command in [&["put", &s(&src), "/new/folder/a.txt"][..], &["ls", "/new/folder"], &["get", "/new/folder/a.txt", &s(&back)], &["rm", "/new/folder/a.txt"]] {
        cli(&env, &with(command, &a)).ok();
        let now = fx.log_lines("begin_auth").len();
        assert_eq!(now - before, 1, "{command:?} signed in {} times", now - before);
        before = now;
    }
    assert_eq!(std::fs::read(&back).unwrap(), b"a");

    // JSON is for programs, and every character costs an assistant.
    let listed = cli(&env, &with(&["ls", "/new", "--json"], &a));
    assert_eq!(listed.ok().stdout.trim().lines().count(), 1, "{listed}");

    cli(&env, &["add", "web", &format!("user@127.0.0.1:{}", fx.port)]).ok();
    cli(&env, &["ls", "web:/"]).fails_with("firesend login web");
}

// ── Resume ───────────────────────────────────────────────────────────────────

/// Offsets of the first read/write on each file the fixture opened (`--log-io`), for files whose name contains `name`.
fn io_starts(fx: &Fixture, kind: &str, name: &str) -> Vec<u64> {
    fx.log_lines(&format!("IO_START {kind} "))
        .iter()
        .filter(|l| l.contains(name))
        .filter_map(|l| l.rsplit(' ').next()?.parse().ok())
        .collect()
}

#[test]
fn cli_live_download_and_upload_resume_after_the_connection_drops() {
    let env = env();
    let size = 8 * 1024 * 1024;
    // The server drops the connection once after ~2 MiB sent: the download resumes on a new connection.
    let root = env.dir.path().join("remote");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("big.bin"), data(size, 11)).unwrap();
    let fx = fixture(&root, &["--drop-after-bytes", "2000000", "--log-io"]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    let down = env.dir.path().join("big.bin");
    cli(&env, &with(&["get", "/big.bin", &s(&down)], &a)).ok();
    assert_eq!(sha(&down), sha(&root.join("big.bin")));
    assert!(fx.log_lines("FAULT INJECTION: Dropping socket").len() == 1, "{:?}", fx.log.lock().unwrap());
    let starts = io_starts(&fx, "read", "big.bin");
    assert!(starts.iter().any(|&o| o > 0), "the retry re-read from 0 instead of resuming: {starts:?}");
    drop(fx);

    // Upload: the server's replies pass the threshold after some writes; the upload resumes into its temp file. At 8000 the
    // drop comes while the upload waits for the server's permission to send more: that write waited for ever.
    for drop_after in ["8000", "10000"] {
        let fx = fixture(&root, &["--drop-after-bytes", drop_after, "--log-io"]);
        trust(&env, &fx);
        let a = adhoc(fx.port);
        let up = env.dir.path().join("up.bin");
        std::fs::write(&up, data(size, 12)).unwrap();
        let put = cli(&env, &with(&["put", &s(&up), "/up.bin"], &a));
        put.ok();
        assert_eq!(sha(&root.join("up.bin")), sha(&up));
        let starts = io_starts(&fx, "write", "up.bin");
        assert!(fx.log_lines("Dropping socket").len() == 1);
        // It ran into the older engine and started over at 0, on a server that cannot hash.
        assert!(starts.iter().any(|&o| o > 0), "the upload started over instead of going on: {starts:?}");
    }
}

/// A CLI process killed mid-download leaves `<file>.firesend-part` (+ `.meta`); the next `get` of the same file
/// must give the right file and should continue the part file (a restart from 0 is printed as a GAP).
#[test]
fn cli_live_get_after_a_killed_process_still_gives_the_right_file() {
    let env = env();
    let size = 6 * 1024 * 1024;
    let root = env.dir.path().join("remote");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("big.bin"), data(size, 21)).unwrap();
    // Serving stops for 60 s after ~3 MiB: the first process is killed in that window.
    let fx = fixture(&root, &["--stall-after-bytes", "3000000", "--stall-secs", "60", "--log-io"]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    let down = env.dir.path().join("big.bin");
    let part = || {
        std::fs::read_dir(env.dir.path())
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("big.bin.firesend-part"))
            .map(|e| e.path())
    };
    let down_s = s(&down);
    let args = with(&["get", "/big.bin", &down_s], &a);
    let mut first = spawn_cli(&env, &args);
    // Windows shows a file's size in its folder only after the writer closes it, so wait for the stall instead.
    let started = Instant::now();
    while fx.log_lines("Stalling SFTP").is_empty() {
        if started.elapsed() > Duration::from_secs(60) {
            let _ = first.kill();
            panic!("the download never reached the stall:\n{}", fx.log.lock().unwrap().join("\n"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    first.kill().unwrap();
    let _ = first.wait();
    let first_part = part().unwrap();
    let kept = std::fs::File::open(&first_part).and_then(|f| f.metadata()).map_or(0, |m| m.len());
    assert!(!down.exists(), "the killed run leaves only the part file");

    cli(&env, &args).ok();
    assert_eq!(sha(&down), sha(&root.join("big.bin")));
    let starts = io_starts(&fx, "read", "big.bin");
    let continued = starts.iter().skip(1).any(|&o| o > 0);
    println!("read starts: {starts:?}; left behind: {:?}", part());
    if !continued {
        println!("GAP killed CLI download: {} held {kept} bytes, the second run read from 0", first_part.display());
    }
}

// ── Folders: sync (push, pull, twoway, --delete, --dry-run, --config, --mode) ─

/// Without a target, or with a relative one, `put` wrote to "/" of the server.
#[test]
fn cli_live_put_goes_to_the_start_folder_or_the_login_folder() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &["--login-dir", "/home/user"]);
    trust(&env, &fx);
    for dir in ["home/user/sub", "www"] {
        std::fs::create_dir_all(fx.root.join(dir)).unwrap();
    }
    let file = env.dir.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let save = |start: &str| {
        let profile = firesend_desktop::models::ProfileInput {
            id: Some("p".into()),
            name: "p".into(),
            host: "127.0.0.1".into(),
            port: fx.port.into(),
            username: "user".into(),
            auth_kind: "password".into(),
            default_remote_path: start.into(),
            protocol: Some(Some("sftp".into())),
            ..Default::default()
        };
        firesend_desktop::app_db::save_profile(&env.db, &profile).unwrap();
    };
    let put = |target: Option<&str>| {
        let mut args = vec!["put", file.to_str().unwrap()];
        args.extend(target);
        args.extend(["--profile", "p", "--password", "pass", "--json"]);
        let v = cli(&env, &args).json();
        assert_eq!(v["status"], "completed", "{v}");
        v["remote_path"].as_str().unwrap().to_string()
    };
    save("/www");
    assert_eq!(put(None), "/www/a.txt");
    save("/");
    assert_eq!(put(None), "/home/user/a.txt");
    assert_eq!(put(Some("sub/b.txt")), "/home/user/sub/b.txt");
    assert_eq!(put(Some("/c.txt")), "/c.txt");
    for name in ["www/a.txt", "home/user/a.txt", "home/user/sub/b.txt", "c.txt"] {
        assert!(fx.root.join(name).is_file(), "{name}");
    }
    assert!(!fx.root.join("a.txt").exists());
    cli(&env, &["put", &s(env.dir.path()), "--profile", "p", "--password", "pass"]).ok();
}

/// Round 85: `web:/path` names the server, a path that ends in "/" is a folder, put and get take folders.
#[test]
fn cli_live_the_server_stands_before_the_path_and_folders_are_copied_whole() {
    let env = env();
    let servers = ["web", "My server"].map(|name| {
        let fx = fixture(&env.dir.path().join(name), &["--login-dir", "/home/user"]);
        trust(&env, &fx);
        std::fs::create_dir_all(fx.root.join("home/user")).unwrap();
        let input = firesend_desktop::cli::new_server(&env.db, name, "user", "127.0.0.1", fx.port, true, "sftp").unwrap();
        firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
        fx
    });
    let [web, other] = &servers;
    let run = |args: &[&str]| cli(&env, &[args, &["--password", "pass"]].concat());
    let local = env.dir.path().join("site");
    std::fs::create_dir_all(local.join("sub")).unwrap();
    std::fs::write(local.join("a.txt"), b"a").unwrap();
    std::fs::write(local.join("sub/b.txt"), b"b").unwrap();
    std::fs::create_dir_all(web.root.join("www")).unwrap();

    run(&["put", "site/a.txt", "web:"]).ok();
    run(&["put", "site/a.txt", "web:/www"]).ok();
    run(&["put", "site/a.txt", "WEB:/www/new.txt"]).ok();
    run(&["put", "site/a.txt", "My server:/fresh/"]).ok();
    run(&["put", "site", "web:/www/"]).ok();
    run(&["put", "site", "web:"]).ok();
    for name in ["home/user/a.txt", "www/a.txt", "www/new.txt", "www/site/a.txt", "www/site/sub/b.txt", "home/user/site/sub/b.txt"] {
        assert!(web.root.join(name).is_file(), "{name}");
    }
    assert!(other.root.join("fresh/a.txt").is_file());

    // Without a folder: the one after signing in, not "/".
    for args in [&["ls", "web:"][..], &["ls", "web"]] {
        let listed = run(args).ok().stdout.clone();
        assert!(listed.contains("site/") && listed.contains("1 B  a.txt") && !listed.contains("www"), "{listed}");
    }

    run(&["get", "web:/www/site"]).ok();
    run(&["get", "web:/www/site", "copy/deep"]).ok();
    // Game hosts have everything right below "/".
    run(&["get", "web:/www", "copy/www"]).ok();
    run(&["put", "site", "My server:/"]).ok();
    assert!(env.dir.path().join("copy/www/site/sub/b.txt").is_file() && other.root.join("site/sub/b.txt").is_file());
    run(&["get", "web:/www/new.txt", "copy/"]).ok();
    assert!(local.join("sub/b.txt").is_file());
    assert_eq!(std::fs::read(env.dir.path().join("copy/deep/sub/b.txt")).unwrap(), b"b");
    assert_eq!(std::fs::read(env.dir.path().join("copy/new.txt")).unwrap(), b"a");

    // sync: from left to right, whichever side the server is on.
    std::fs::write(web.root.join("www/site/c.txt"), b"c").unwrap();
    let look = run(&["sync", "web:/www/site", "site", "-n"]).ok().stdout.clone();
    assert!(look.contains("download  c.txt") && look.contains("1 file to download (1 B), 2 the same. Nothing was changed"), "{look}");
    assert!(!local.join("c.txt").exists());
    let done = run(&["sync", "web:/www/site", "site"]).ok().stdout.clone();
    assert!(done.contains("1 file copied, 2 were the same."), "{done}");
    assert_eq!(std::fs::read(local.join("c.txt")).unwrap(), b"c");
    std::fs::write(local.join("d.txt"), b"d").unwrap();
    run(&["sync", "site", "web:/www/site"]).ok();
    assert!(web.root.join("www/site/d.txt").is_file());
    run(&["sync", "web:/www/site", "site", "--mode", "push"]).fails_with("The server comes first");
    run(&["sync", "web:/www", "My server:/www"]).fails_with("Both folders are on a server");

    run(&["relay", "web:/www/new.txt", "My server:/moved.txt"]).ok();
    run(&["relay", "web:/www/new.txt", "web:/x.txt"]).fails_with("on the same server");
    assert!(other.root.join("moved.txt").is_file());
    run(&["rm", "web:/www/new.txt"]).ok();
    assert!(!web.root.join("www/new.txt").exists());
    // Without "/" at the start: from the folder after signing in.
    run(&["get", "web:a.txt", "copy/short.txt"]).ok();
    run(&["get", "web:~/site/a.txt", "copy/home.txt"]).ok();
    assert!(env.dir.path().join("copy/short.txt").is_file() && env.dir.path().join("copy/home.txt").is_file());
    for path in ["web:.", "web:./", "web:site/.."] {
        assert_ne!(run(&["rm", path]).code, 0, "{path}");
    }
    run(&["rm", "web:site"]).ok();
    assert!(!web.root.join("home/user/site").exists() && web.root.join("home/user/a.txt").is_file() && web.root.join("www/site").is_dir());
    // A mistyped folder leaves nothing behind here.
    run(&["sync", "web:/nothing", "copy/nothing"]).fails_with("Command failed");
    assert!(!env.dir.path().join("copy/nothing").exists());

    // Nothing may go to a server that was not meant.
    run(&["put", "site/a.txt", "wbe:/www/x.txt"]).fails_with("There is no saved server \"wbe\". Saved: ");
    run(&["put", "site/a.txt", "/www/x.txt"]).fails_with("Which server?");
    run(&["rm", "web:"]).fails_with("What should be deleted?");
    run(&["remove", "web:/www"]).fails_with("firesend rm");
    assert!(web.root.join("www/a.txt").is_file());
}

/// What a script gets wrong must not reach another place than it says: each of these once deleted, replaced or sent something else.
#[test]
fn cli_live_an_unclear_command_does_nothing() {
    let env = env();
    let fx = fixture(&env.dir.path().join("web"), &["--login-dir", "/home/user"]);
    trust(&env, &fx);
    let home = fx.root.join("home/user");
    std::fs::create_dir_all(home.join("site")).unwrap();
    std::fs::write(home.join("site/index.html"), b"old").unwrap();
    std::fs::write(home.join("keep.txt"), b"keep").unwrap();
    let save = |name: &str| {
        let input = firesend_desktop::cli::new_server(&env.db, name, "user", "127.0.0.1", fx.port, true, "sftp").unwrap();
        firesend_desktop::app_db::save_profile(&env.db, &input).unwrap()
    };
    let web = save("web");
    let run = |args: &[&str]| cli(&env, &[args, &["--password", "pass"]].concat());
    let local = env.dir.path().join("site");
    std::fs::create_dir_all(local.join("empty/below")).unwrap();
    std::fs::write(local.join("index.html"), b"brand new").unwrap();

    for path in ["web:~", "web:~/", "web:~/.", "web:./~", "web:~//", "web:/home/user", "web:/home/user/", "web:/home"] {
        assert_ne!(run(&["rm", path]).code, 0, "{path}");
        assert!(home.join("keep.txt").is_file(), "{path}");
    }
    for args in [&["sync", "site", "", "--delete"][..], &["sync", "site", ""], &["sync", "site", "web:", "--delete"], &["put", "site/index.html", ""]] {
        run(args).fails_with("is empty");
    }
    run(&["rm", "web:keep.txt", "-n"]).fails_with("Nothing was done");
    run(&["remove", "web", "-n"]).fails_with("Nothing was done");
    run(&["put", "site/index.html", "web:x.html", "--delete"]).fails_with("belongs to sync");
    run(&["put", "a.zip", "b.zip", "web:"]).fails_with("one file or one folder at a time");
    run(&["remove", "web", "server"]).fails_with("needs quotes");
    run(&["login", "web", "--key", "nothere.pem"]).fails_with("Command failed");
    run(&["--json"]).fails_with("the command is missing");
    run(&["mcp", "install", "cursor", "-n"]).fails_with("Nothing was done");
    run(&["relay", "web", "/home/user/keep.txt", "web", ""]).fails_with("Usage");
    let out = run(&["add", "My", "server", "sftp://mia:secret@example.com"]);
    assert!(!out.fails_with("too many words").to_string().contains("secret"), "{out}");
    let now = firesend_desktop::app_db::list_profiles(&env.db).unwrap();
    assert_eq!((now.len(), now[0].auth_kind.as_str(), now[0].identity_file.as_deref()), (1, "password", web.identity_file.as_deref()), "a failed login changes nothing");
    assert!(home.join("keep.txt").is_file() && !home.join("index.html").exists() && !home.join("x.html").exists());

    // A server's name without the colon is a file name, as it always was.
    run(&["put", "site/index.html", "web"]).ok();
    assert_eq!(std::fs::read(home.join("web")).unwrap(), b"brand new");

    // Only a look, for a file and for a folder.
    assert!(run(&["put", "site/index.html", "web:", "-n"]).ok().stdout.contains("Would upload"));
    let look = run(&["put", "site", "web:", "-n"]).ok().stdout.clone();
    assert!(look.contains("1 empty folder to create") || look.contains("2 empty folders to create"), "{look}");
    assert!(!home.join("index.html").exists() && !home.join("site/empty").exists());

    // Set to skip: a folder keeps to it like a single file.
    let mut input = firesend_desktop::cli::as_input(&now[0]);
    input.transfer_settings = firesend_desktop::models::TransferSettings { upload_conflict_policy: Some("skip".into()), ..Default::default() };
    firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
    std::fs::File::options().write(true).open(home.join("site/index.html")).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
    let out = run(&["put", "site", "web:~"]);
    assert!(out.ok().stdout.contains("1 file left as they are on the server"), "{out}");
    assert_eq!(std::fs::read(home.join("site/index.html")).unwrap(), b"old");
    // Empty folders come along, in both directions, also as the only thing there is.
    assert!(home.join("site/empty/below").is_dir());
    run(&["get", "web:site/empty", "fetched"]).ok();
    assert!(env.dir.path().join("fetched/below").is_dir());
    run(&["put", "site/empty/below", "web:/a/b/"]).ok();
    assert!(fx.root.join("a/b/below").is_dir());

    // Set to rename: a folder cannot do that, so it says what is missing.
    input.transfer_settings.upload_conflict_policy = Some("rename".into());
    firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
    run(&["put", "site", "web:"]).fails_with("index.html: it is there already");
    assert_eq!(std::fs::read(home.join("site/index.html")).unwrap(), b"old");

    // A copy that leaves something out says so and fails.
    input.transfer_settings.upload_conflict_policy = Some("overwrite".into());
    firesend_desktop::app_db::save_profile(&env.db, &input).unwrap();
    std::fs::File::options().write(true).open(home.join("site/index.html")).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(9_000)).unwrap();
    let out = run(&["put", "site", "web:", "--json"]);
    out.fails_with("Not everything was copied");
    assert_eq!(out.json()["left_alone"][0], "index.html: the one on the server is newer", "{out}");
}

/// Round 85: a connection could only be imported or made in the app.
#[test]
fn cli_live_add_login_servers_and_remove() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    let list = |env: &Env| firesend_desktop::app_db::list_profiles(&env.db).unwrap();
    let address = format!("user@127.0.0.1:{}", fx.port);

    // Nobody to ask for the password: saved, and what is left to do is said.
    let out = cli(&env, &["add", "web", &address]);
    assert!(out.ok().stdout.contains("firesend login web"), "{out}");
    let saved = list(&env).remove(0);
    assert_eq!((saved.name.as_str(), saved.port, saved.allow_remote_exec), ("web", i64::from(fx.port), true));
    cli(&env, &["login", "web"]).fails_with("needs a person at a terminal");
    cli(&env, &["add", "WEB", "mia@example.com"]).fails_with("already saved");
    cli(&env, &["add", "example.com"]).fails_with("user name is missing");
    cli(&env, &["add", "mia@example.com:22o"]).fails_with("is not a server");
    let out = cli(&env, &["add", "sftp://mia:secret@example.com"]);
    assert!(!out.fails_with("leave it out").to_string().contains("secret"), "{out}");
    cli(&env, &["add", "a;b", "mia@example.com"]).fails_with("cannot be the name");
    let v = cli(&env, &["add", "mia@www.example.com", "-p", "2022", "--json"]).json();
    assert_eq!((v["name"].as_str(), v["signed_in"].as_bool()), (Some("example"), Some(false)), "{v}");
    let shown = cli(&env, &["servers"]).ok().stdout.clone();
    assert!(shown.contains("example   mia@www.example.com:2022") && shown.contains("web "), "{shown}");

    // Other kinds of server by the address people have.
    cli(&env, &["add", "shop", "ftps://mia@ftp.example.com"]).ok();
    cli(&env, &["add", "cloud", "https://mia@cloud.example.com/dav/mia/"]).ok();
    cli(&env, &["add", "store", "https://KEY@s3.example.com/photos", "--protocol", "s3"]).ok();
    let kinds: Vec<_> = ["shop", "cloud", "store"].map(|name| list(&env).into_iter().find(|p| p.name == name).unwrap()).into_iter().map(|p| (p.protocol.unwrap(), p.port, p.default_remote_path)).collect();
    assert_eq!(kinds, [("ftps".into(), 21, "/".into()), ("webdav".into(), 443, "/dav/mia".into()), ("s3".into(), 443, "/photos".to_owned())]);
    let shown = cli(&env, &["servers"]).ok().stdout.clone();
    assert!(shown.contains("mia@ftp.example.com:21   ftps"), "{shown}");
    for name in ["shop", "cloud", "store"] {
        cli(&env, &["remove", name]).ok();
    }

    // With a password it signs in first: nothing is trusted or saved when that fails.
    let other = ["add", "two", &address, "--password"];
    cli(&env, &[&other[..], &["pass"]].concat()).fails_with("HOST_KEY_UNKNOWN");
    trust(&env, &fx);
    cli(&env, &[&other[..], &["wrong"]].concat()).fails_with("Command failed");
    assert_eq!(list(&env).len(), 2);
    let out = cli(&env, &[&other[..], &["pass"]].concat());
    assert!(out.ok().stdout.contains("Signed in and saved as \"two\". Try: firesend ls two:"), "{out}");
    let two = list(&env).into_iter().find(|p| p.name == "two").unwrap();
    let entry = keyring::Entry::new(firesend_desktop::state::KEYCHAIN_SERVICE, &format!("profile:{}", two.id)).unwrap();
    if entry.get_password().is_ok() {
        // The saved password is used without being named again.
        cli(&env, &["ls", "two:"]).ok();
    }
    cli(&env, &["remove", "two:"]).ok();
    assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry | keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_))), "the password goes too");
    cli(&env, &["remove", "nosuch"]).fails_with("'nosuch' not found");
    assert_eq!(list(&env).len(), 2);
}

/// What a person sees and is asked: a real terminal (`script` gives one), typed into only when a question is there.
#[cfg(target_os = "linux")]
#[test]
fn cli_live_a_person_at_a_terminal_is_asked_and_the_password_does_not_show() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    std::fs::write(fx.root.join("x.txt"), b"x").unwrap();
    let talk = |line: &str, answers: &[(&str, &str)]| {
        let command = format!("{} {line} --db {}", env!("CARGO_BIN_EXE_firesend"), s(&env.db));
        let mut child = Command::new("script")
            .args(["-qec", &command, "/dev/null"])
            .current_dir(env.dir.path())
            .env("FIRESEND_DATA_DIR", env.dir.path())
            .env("HOME", env.dir.path())
            .env("SSH_AUTH_SOCK", env.dir.path().join("no-agent"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("script (util-linux)");
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let screen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&screen);
        let reader = std::thread::spawn(move || {
            let mut part = [0; 4096];
            while let Ok(n @ 1..) = output.read(&mut part) {
                sink.lock().unwrap().extend_from_slice(&part[..n]);
            }
        });
        let shown = || String::from_utf8_lossy(&screen.lock().unwrap()).into_owned();
        let mut seen = 0;
        for (question, answer) in answers {
            let started = Instant::now();
            while !shown().get(seen..).is_some_and(|new| new.contains(question)) {
                assert!(started.elapsed() < Duration::from_secs(60), "no {question:?}:\n{}", shown());
                std::thread::sleep(Duration::from_millis(50));
            }
            seen = shown().len();
            std::io::Write::write_all(&mut input, format!("{answer}\n").as_bytes()).unwrap();
        }
        let code = child.wait().unwrap().code();
        reader.join().unwrap();
        (code, shown())
    };
    let add = format!("add web user@127.0.0.1:{}", fx.port);
    let host = firesend_desktop::app_db::canonical_host_key_id("127.0.0.1", fx.port);
    let keys = || firesend_desktop::host_key_policy::load_pin_rows(&env.db, &host).unwrap().len();
    let (before, no) = (keys(), talk(&add, &[("Trust this server?", "")]));
    assert!(no.0 == Some(1) && no.1.contains("SHA256:") && no.1.contains("Not connected"), "{}", no.1);
    assert_eq!(keys(), before, "Enter alone must not trust it");
    let (code, screen) = talk(&add, &[("Trust this server?", "y"), ("Password for user@127.0.0.1", "wr0ng"), ("Password for user@127.0.0.1", "pass")]);
    assert!(code == Some(0) && screen.contains("refused this password") && screen.contains("Signed in and saved as \"web\""), "{screen}");
    assert!(!screen.contains("wr0ng") && !screen.contains("pass\r"), "the password shows:\n{screen}");
    let (code, screen) = talk("rm web:/x.txt --password pass", &[("Delete this file for good?", "n")]);
    assert!(code == Some(1) && screen.contains("Nothing was deleted"), "{screen}");
    assert!(fx.root.join("x.txt").exists());
    let (code, screen) = talk("rm web:/x.txt --password pass", &[("Delete this file for good?", "y")]);
    assert!(code == Some(0) && !fx.root.join("x.txt").exists(), "{screen}");
    let (code, screen) = talk("remove web", &[("Forget \"web\"", "y")]);
    assert_eq!(code, Some(0), "{screen}");
}

/// 40 files in nested folders (more than 32: the F2 case) plus an empty one.
fn make_tree(dir: &Path, seed: u64) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for i in 0..40 {
        let rel = PathBuf::from(format!("d{}", i % 4)).join(format!("f{i:02}.bin"));
        std::fs::create_dir_all(dir.join(rel.parent().unwrap())).unwrap();
        std::fs::write(dir.join(&rel), data(1000 + i * 37, seed + i as u64)).unwrap();
        files.push(rel);
    }
    files
}

#[test]
fn cli_live_sync_moves_a_folder_of_40_files_both_ways_and_refuses_bad_input() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    // Sync refuses a remote root less than two levels deep, so everything lives under /data.
    std::fs::create_dir_all(fx.root.join("data")).unwrap();
    let src = env.dir.path().join("src");
    let files = make_tree(&src, 100);

    // --dry-run: a plan, no change.
    let plan = cli(&env, &with(&["sync", &s(&src), "/data/tree", "--dry-run", "--json"], &a)).json();
    assert_eq!((plan["dry_run"].as_bool(), plan["totals"]["uploadNewCount"].as_u64()), (Some(true), Some(40)), "{plan}");
    assert!(!fx.root.join("data").join("tree").exists(), "dry run changed nothing");
    let text = cli(&env, &with(&["sync", &s(&src), "/data/tree", "--dry-run"], &a));
    assert!(text.ok().stdout.contains("40 files to upload (") && text.stdout.contains("Nothing was changed"), "{text}");

    // push (default mode): all 40 arrive with the same content.
    let out = cli(&env, &with(&["sync", &s(&src), "/data/tree"], &a));
    assert!(out.ok().stdout.contains("40 files copied"), "{out}");
    for rel in &files {
        assert_eq!(sha(&fx.root.join("data").join("tree").join(rel)), sha(&src.join(rel)), "{}", rel.display());
    }

    // pull into an empty folder.
    let pulled = env.dir.path().join("pulled");
    std::fs::create_dir_all(&pulled).unwrap();
    let v = cli(&env, &with(&["sync", &s(&pulled), "/data/tree", "--mode", "pull", "--json"], &a)).json();
    assert_eq!(v["status"], "completed", "{v}");
    for rel in &files {
        assert_eq!(sha(&pulled.join(rel)), sha(&src.join(rel)), "{}", rel.display());
    }

    // push --delete removes a remote file the source does not have; without --delete it stays.
    std::fs::write(fx.root.join("data").join("tree").join("only-remote.txt"), b"x").unwrap();
    cli(&env, &with(&["sync", &s(&src), "/data/tree"], &a)).ok();
    assert!(fx.root.join("data").join("tree").join("only-remote.txt").exists());
    cli(&env, &with(&["sync", &s(&src), "/data/tree", "--delete"], &a)).ok();
    assert!(!fx.root.join("data").join("tree").join("only-remote.txt").exists());
    assert_eq!(sha(&fx.root.join("data").join("tree").join(&files[0])), sha(&src.join(&files[0])), "--delete kept the synced files");

    // twoway: a file changed on both sides is a conflict and neither side is overwritten; a new remote file comes down.
    std::fs::write(src.join(&files[1]), b"local edit").unwrap();
    std::fs::write(fx.root.join("data").join("tree").join(&files[1]), b"remote edit, longer").unwrap();
    std::fs::write(fx.root.join("data").join("tree").join("new-remote.txt"), b"from the server").unwrap();
    let plan = cli(&env, &with(&["sync", &s(&src), "/data/tree", "--mode", "twoway", "--dry-run", "--json"], &a)).json();
    assert!(plan["totals"]["conflictCount"].as_u64().unwrap() >= 1, "{plan}");
    cli(&env, &with(&["sync", &s(&src), "/data/tree", "--mode", "twoway"], &a)).ok();
    assert_eq!(std::fs::read(src.join(&files[1])).unwrap(), b"local edit");
    assert_eq!(std::fs::read(fx.root.join("data").join("tree").join(&files[1])).unwrap(), b"remote edit, longer");
    assert_eq!(std::fs::read(src.join("new-remote.txt")).unwrap(), b"from the server");

    // --config: the same push from a declarative file.
    let cfg_src = env.dir.path().join("cfg-src");
    std::fs::create_dir_all(&cfg_src).unwrap();
    std::fs::write(cfg_src.join("c.txt"), b"from config").unwrap();
    let cfg = env.dir.path().join("sync.json");
    std::fs::write(&cfg, serde_json::json!({ "local_path": s(&cfg_src), "remote_path": "/data/cfg", "mode": "push" }).to_string()).unwrap();
    std::fs::create_dir_all(fx.root.join("data").join("cfg")).unwrap();
    cli(&env, &with(&["sync", "--config", &s(&cfg)], &a)).ok();
    assert_eq!(std::fs::read(fx.root.join("data").join("cfg").join("c.txt")).unwrap(), b"from config");

    // Failures.
    cli(&env, &with(&["sync", &s(&src), "/data/tree", "--mode", "sideways"], &a)).fails_with("Invalid sync mode 'sideways'");
    cli(&env, &with(&["sync", &s(&env.dir.path().join("missing")), "/data/tree"], &a)).fails_with("There is no folder");
    cli(&env, &with(&["sync", &s(&src)], &a)).fails_with("Usage: firesend sync");
    cli(&env, &with(&["sync", &s(&src), "/data", "--delete"], &a)).fails_with("remote root path depth is less than 2");
    cli(&env, &with(&["sync", &s(&src), "/", "--delete", "--dry-run"], &a)).fails_with("Unsafe remote root");
    cli(&env, &with(&["sync", "--config", &s(&env.dir.path().join("missing.json"))], &a)).fails_with("Failed to read sync config");
    assert!(fx.root.join("data").join("tree").join(&files[0]).exists(), "a refused sync deletes nothing");
}

/// A script reads the exit code: a sync that could not copy a file must fail, and must end even when the app left a
/// paused transfer in the same list.
/// Round 83: "./site" is how people type a folder. The queue got it like that, and the engine refuses "." and "..".
#[test]
fn cli_live_paths_typed_with_dots_work_in_get_put_and_sync() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    std::fs::create_dir_all(fx.root.join("data")).unwrap();
    // The command runs in env.dir.
    let here = env.dir.path();
    for folder in ["site/a", "pull", "pull2", "backup"] {
        std::fs::create_dir_all(here.join(folder)).unwrap();
    }
    std::fs::write(here.join("site").join("a").join("one.txt"), "one").unwrap();

    cli(&env, &with(&["sync", "./site", "/data/tree"], &a)).ok();
    cli(&env, &with(&["sync", "./pull", "/data/tree", "--mode", "pull"], &a)).ok();
    cli(&env, &with(&["sync", "site/../pull2", "/data/tree", "--mode", "pull"], &a)).ok();
    for folder in ["pull", "pull2"] {
        assert_eq!(std::fs::read_to_string(here.join(folder).join("a").join("one.txt")).unwrap(), "one", "{folder}");
    }

    cli(&env, &with(&["put", "./site/../site/a/one.txt", "/data/one.txt"], &a)).ok();
    for target in ["./backup/one.txt", "site/../backup/two.txt"] {
        cli(&env, &with(&["get", "/data/one.txt", target], &a)).ok();
        assert_eq!(std::fs::read_to_string(here.join(target)).unwrap(), "one", "{target}");
    }
}

#[test]
fn cli_live_sync_reports_failed_files_and_reads_its_config_honestly() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &["--fail-rename-into-place"]);
    trust(&env, &fx);
    let saved = firesend_desktop::models::ProfileInput {
        id: Some("sync-id".into()),
        name: "Sync profile".into(),
        host: "127.0.0.1".into(),
        port: fx.port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    firesend_desktop::app_db::save_profile(&env.db, &saved).unwrap();
    rusqlite::Connection::open(&env.db)
        .unwrap()
        .execute(
            "INSERT INTO transfer_queue (id, profile_id, direction, name, remote_path, status, started_at, updated_at)
             VALUES ('paused-in-the-app', 'sync-id', 'down', 'big.iso', '/big.iso', 'paused', 1, 1)",
            [],
        )
        .unwrap();
    std::fs::create_dir_all(fx.root.join("data/tree")).unwrap();
    std::fs::write(fx.root.join("data/tree/ignored.log"), b"stays").unwrap();
    let src = env.dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("one.txt"), b"one").unwrap();

    // The connection comes from the config file, by name.
    let cfg = env.dir.path().join("sync.json");
    let spec = |extra: serde_json::Value| {
        let mut v = serde_json::json!({ "profile": "sync PROFILE", "local_path": s(&src), "remote_path": "/data/tree" });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        std::fs::write(&cfg, v.to_string()).unwrap();
    };
    spec(serde_json::json!({ "delete_extraneous": true, "ignore_globs": ["*.log"] }));
    let args = ["sync", "--config", &s(&cfg), "--password", "pass"].map(String::from);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    cli(&env, &args).fails_with("ignore_globs");
    assert!(fx.root.join("data/tree/ignored.log").exists(), "deleted a file the config said to ignore");

    spec(serde_json::json!({}));
    let out = cli(&env, &args);
    out.fails_with("could not be synced").fails_with("FAILED: one.txt");
    assert!(!fx.root.join("data/tree/one.txt").exists());
    let row = firesend_desktop::app_db::get_transfer(&env.db, "paused-in-the-app").unwrap().unwrap();
    assert_eq!(row.status, "paused", "the app's transfer is left alone");
}

// ── relay, watch, key auth, mount, mcp ───────────────────────────────────────

#[test]
fn cli_live_relay_copies_between_two_saved_servers() {
    let env = env();
    let fa = fixture(&env.dir.path().join("ra"), &[]);
    let fb = fixture(&env.dir.path().join("rb"), &[]);
    trust(&env, &fa);
    for (id, port) in [("src", fa.port), ("dst", fb.port)] {
        let p = firesend_desktop::models::ProfileInput {
            id: Some(id.into()),
            name: id.into(),
            host: "127.0.0.1".into(),
            port: port as i64,
            username: "user".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            protocol: Some(Some("sftp".into())),
            ..Default::default()
        };
        firesend_desktop::app_db::save_profile(&env.db, &p).unwrap();
    }
    std::fs::write(fa.root.join("r.bin"), data(1_500_000, 31)).unwrap();

    // The destination host is not trusted yet: refused before any login.
    cli(&env, &["relay", "src", "/r.bin", "dst", "/copy.bin", "--password", "pass"]).fails_with("HOST_KEY_UNKNOWN");
    trust(&env, &fb);
    let out = cli(&env, &["relay", "src", "/r.bin", "dst", "/copy.bin", "--password", "pass"]);
    assert!(out.ok().stdout.contains("Copied to dst:/copy.bin (1.5 MB, "), "{out}");
    assert_eq!(sha(&fb.root.join("copy.bin")), sha(&fa.root.join("r.bin")));
    let v = cli(&env, &["relay", "src", "/r.bin", "dst", "/copy2.bin", "--password", "pass", "--json"]).json();
    assert_eq!(v["status"], "completed");
    assert_eq!(sha(&fb.root.join("copy2.bin")), sha(&fa.root.join("r.bin")));

    cli(&env, &["relay", "src", "/r.bin", "nosuch", "/x"]).fails_with("Destination profile 'nosuch' not found");
    cli(&env, &["relay", "src", "/r.bin"]).fails_with("Usage: firesend relay");
    cli(&env, &["relay", "src", "/r.bin", "dst", "/x", "--hostkey", "SHA256:AAAA"]).fails_with("--hostkey names one host");
    cli(&env, &["relay", "src", "/missing.bin", "dst", "/x", "--password", "pass"]).fails_with("Command failed");
    assert!(!fb.root.join("x").exists());
}

#[test]
fn cli_live_watch_reports_created_modified_and_deleted_files() {
    let env = env();
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    let a = adhoc(fx.port);
    cli(&env, &with(&["watch", "/"], &a)).fails_with("HOST_KEY_UNKNOWN");
    trust(&env, &fx);
    std::fs::write(fx.root.join("before.txt"), b"1").unwrap();

    let mut child = spawn_cli(&env, &with(&["watch", "/", "--json"], &a));
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // --json: nothing but JSON on stdout.
    let next = |stdout: &mut BufReader<std::process::ChildStdout>| {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "watch ended");
        line
    };
    std::thread::sleep(Duration::from_millis(3000));
    std::fs::write(fx.root.join("new.txt"), b"hello").unwrap();
    let ev: serde_json::Value = serde_json::from_str(&next(&mut stdout)).unwrap();
    assert_eq!((ev["event"].as_str(), ev["name"].as_str(), ev["size"].as_u64()), (Some("created"), Some("new.txt"), Some(5)));
    std::fs::write(fx.root.join("before.txt"), b"1234").unwrap();
    let ev: serde_json::Value = serde_json::from_str(&next(&mut stdout)).unwrap();
    assert_eq!((ev["event"].as_str(), ev["name"].as_str(), ev["new_size"].as_u64()), (Some("modified"), Some("before.txt"), Some(4)));
    // The same length, other content: only the time tells.
    std::thread::sleep(Duration::from_millis(1200));
    std::fs::write(fx.root.join("before.txt"), b"5678").unwrap();
    let ev: serde_json::Value = serde_json::from_str(&next(&mut stdout)).unwrap();
    assert_eq!((ev["event"].as_str(), ev["name"].as_str(), ev["new_size"].as_u64()), (Some("modified"), Some("before.txt"), Some(4)));
    std::fs::remove_file(fx.root.join("new.txt")).unwrap();
    let ev: serde_json::Value = serde_json::from_str(&next(&mut stdout)).unwrap();
    assert_eq!((ev["event"].as_str(), ev["name"].as_str()), (Some("deleted"), Some("new.txt")));
    let _ = child.kill();
    let _ = child.wait();
    // A folder that is not there ends the command instead of waiting for ever.
    cli(&env, &with(&["watch", "/nowhere"], &a)).fails_with("Command failed");
}

#[test]
fn cli_live_key_authentication_and_a_wrong_or_missing_key() {
    let env = env();
    let keys = env.dir.path().join("keys");
    std::fs::create_dir_all(&keys).unwrap();
    // Two client keys from asyncssh (the fixture's own dependency): "good" is authorized, "other" is not.
    let gen = "import asyncssh,sys\nfor n in ('good','other'):\n k=asyncssh.generate_private_key('ssh-ed25519')\n k.write_private_key(sys.argv[1]+'/'+n)\n k.write_public_key(sys.argv[1]+'/'+n+'.pub')\n";
    let st = Command::new("python").args(["-c", gen]).arg(&keys).status().unwrap();
    assert!(st.success());
    let fx = fixture(&env.dir.path().join("remote"), &["--authorized-key", &s(&keys.join("good.pub"))]);
    trust(&env, &fx);
    std::fs::write(fx.root.join("k.txt"), b"k").unwrap();
    let port = fx.port.to_string();
    let base = ["ls", "/", "--host", "127.0.0.1", "--port", &port, "--user", "user", "--key"];
    let out = cli(&env, &with(&base, &[s(&keys.join("good"))]));
    assert!(out.ok().stdout.contains("k.txt"), "{out}");
    assert_ne!(cli(&env, &with(&base, &[s(&keys.join("other"))])).code, 0, "an unauthorized key must not log in");
    cli(&env, &with(&base, &[s(&keys.join("missing"))])).fails_with("Could not read the key file given with --key");
    assert_no_keyring_secret(&env);
}

#[test]
fn cli_live_mount_refuses_missing_arguments() {
    // The success case registers a Windows Cloud Files sync root (a system change): not run here.
    // Each ad-hoc call saves a profile that a later call without -p would pick, so the no-profile case runs first.
    let env = env();
    cli(&env, &["mount", "/", "x"]).fails_with("No server is saved yet");
    assert!(!env.dir.path().join("x").exists());
    let fx = fixture(&env.dir.path().join("remote"), &[]);
    trust(&env, &fx);
    let a = adhoc(fx.port);
    cli(&env, &with(&["mount"], &a)).fails_with("Usage: firesend mount");
    cli(&env, &with(&["mount", "/"], &a)).fails_with("Usage: firesend mount");
}

/// Round 84: the switch for people without the app. A script or an assistant may turn it on, never off.
#[test]
fn cli_mcp_access_shows_and_sets_read_only_and_a_script_cannot_turn_it_off() {
    let env = env();
    let shown = |env: &Env| cli(env, &["mcp", "access", "--json"]).json()["access"].as_str().unwrap().to_string();
    assert_eq!(shown(&env), "read-write", "the default");
    assert!(cli(&env, &["mcp", "access", "read-only"]).ok().stdout.contains("read-only"));
    assert_eq!(shown(&env), "read-only");
    cli(&env, &["mcp", "access", "read-write"]).fails_with("needs a person at a terminal");
    cli(&env, &["mcp", "access", "everything"]).fails_with("Unknown access 'everything'");
    assert_eq!(shown(&env), "read-only");
}

#[test]
fn cli_live_mcp_install_writes_only_the_named_client_config_and_refuses_bad_input() {
    let env = env();
    let home = env.dir.path().join("home");
    let appdata = env.dir.path().join("appdata");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&appdata).unwrap();
    // VS Code's config folder is under APPDATA (Windows) or XDG_CONFIG_HOME (Linux): both point into the temp dir.
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_firesend"))
            .args(args)
            .env("APPDATA", &appdata)
            .env("XDG_CONFIG_HOME", &appdata)
            .env("HOME", &home)
            .env("FIRESEND_DATA_DIR", env.dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into(),
            stderr: String::from_utf8_lossy(&out.stderr).into(),
        }
    };
    let config = appdata.join("Code").join("User").join("mcp.json");
    let v = run(&["mcp", "install", "vscode"]).json();
    assert_eq!(v["status"], "success", "{v}");
    let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(written["servers"]["firesend"]["args"], serde_json::json!(["mcp", "--stdio"]));

    run(&["mcp", "install", "notepad"]).fails_with("Unknown client target 'notepad'");
    std::fs::write(&config, "// a comment\n{ \"servers\": {} }").unwrap();
    run(&["mcp", "install", "vscode"]).fails_with("is not plain JSON");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "// a comment\n{ \"servers\": {} }", "left unchanged");
    // d17: no token on the command line, loopback only.
    run(&["mcp", "--http", "127.0.0.1:0", "--token", "x"]).fails_with("--token is no longer accepted");
    run(&["mcp", "--http", "0.0.0.0:0"]).fails_with("loopback only");
}
