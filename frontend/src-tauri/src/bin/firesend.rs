//! FireSend Native Rust CLI Binary.
//!
//! Provides headless, scriptable, lightning-fast SFTP operations powered by the
//! unified `firesend_desktop` core library crate.

use std::{
    collections::HashMap,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use firesend_desktop::{
    app_db, cli,
    connection_state::{reason_for_error, REASON_REFUSED},
    delete_engine::normalize_remote_path,
    models::{ConnectionTestInput, ProfileInput, ProfileRecord, TransferListItem, TransferSettings},
    progress_batcher::ProgressBatcher,
    remote,
    russh_client::{
        russh_remote_exists, russh_remote_list_quick, russh_remote_remove_file, russh_remote_stat,
        russh_remove_recursive, with_russh_transfer_sftp_sync,
    },
    ssh::{self, ensure_session_pool, prime_session_pool},
    state::{AppState, TransferAutotuneState},
    sync_config,
    sync_plan,
    transfer::{
        conflict_rule, folder_or_size, local_name_for_remote, make_remote_folders, prepare_direct_upload, remote_is_folder, run_direct,
        run_russh_pipelined_relay,
    },
    transfer_observer::TransferObserver,
};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

struct CliTransferObserver {
    json_mode: bool,
    quiet_individual: bool,
    /// One line that is written over again; only where somebody looks, a file or a script gets the result alone.
    live: bool,
    last_print: Mutex<Instant>,
    completed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    /// Why it was interrupted; said once, not at every try.
    interrupted: Mutex<String>,
    done_bytes: Arc<Mutex<u64>>,
}

impl CliTransferObserver {
    fn new(json_mode: bool, quiet_individual: bool) -> Self {
        Self {
            json_mode,
            quiet_individual,
            live: !json_mode && !quiet_individual && io::stdout().is_terminal(),
            last_print: Mutex::new(Instant::now()),
            completed: Arc::new(AtomicBool::new(false)),
            error: Arc::new(Mutex::new(None)),
            interrupted: Mutex::default(),
            done_bytes: Arc::new(Mutex::new(0)),
        }
    }
}

/// Writes over the line before. Shorter than a narrow window, so it never wraps and leaves a rest behind.
fn live_line(text: &str) {
    let text: String = text.chars().take(78).collect();
    print!("\r{text:<78}");
    let _ = io::stdout().flush();
}

fn clear_live_line() {
    print!("\r{:<78}\r", "");
    let _ = io::stdout().flush();
}

/// "  45%   13.5 MB of 30.0 MB   12.3 MB/s   2 s left"
fn progress(done: u64, total: u64, speed: u64) -> String {
    let left = (total.saturating_sub(done)).checked_div(speed).filter(|_| total > 0);
    let percent = (done.min(total) * 100).checked_div(total).map(|percent| format!("{percent:>3}%   ")).unwrap_or_default();
    let of = if total > 0 { format!(" of {}", cli::size(total)) } else { String::new() };
    let left = left.map(|secs| format!("   {} left", if secs < 60 { format!("{secs} s") } else { cli::seconds(secs as f64) })).unwrap_or_default();
    let rate = if speed > 0 { format!("   {}/s", cli::size(speed)) } else { String::new() };
    format!("  {percent}{}{of}{rate}{left}", cli::size(done))
}

/// "2.1 s, 14.3 MB/s"
fn took(bytes: u64, elapsed: f64) -> String {
    format!("{}, {}/s", cli::seconds(elapsed), cli::size((bytes as f64 / elapsed) as u64))
}

impl TransferObserver for CliTransferObserver {
    fn on_state_changed(&self, transfer: &TransferListItem) {
        if transfer.status == "completed" {
            self.completed.store(true, Ordering::SeqCst);
        }
    }

    fn on_progress(&self, transfer: &TransferListItem) {
        *self.done_bytes.lock().unwrap() = transfer.done;
        if self.live {
            let mut last = self.last_print.lock().unwrap();
            if last.elapsed() >= Duration::from_millis(200) {
                live_line(&progress(transfer.done, transfer.size, transfer.speed));
                *last = Instant::now();
            }
        }
    }

    fn on_completed(&self, transfer: &TransferListItem) {
        *self.done_bytes.lock().unwrap() = transfer.done;
        if self.live {
            clear_live_line();
        }
        if let Some(warning) = transfer.error.as_deref().filter(|_| !self.quiet_individual) {
            eprintln!("Warning: {warning}");
        }
        self.completed.store(true, Ordering::SeqCst);
    }

    fn on_error(&self, transfer: &TransferListItem) {
        let err = transfer
            .error
            .clone()
            .unwrap_or_else(|| "Unknown transfer error".to_string());
        // The engine also reports an error it will retry (status retry_wait): only a final one ends the command.
        if transfer.status == "retry_wait" {
            let mut said = self.interrupted.lock().unwrap();
            if !self.json_mode && *said != err {
                if self.live {
                    clear_live_line();
                }
                eprintln!("Interrupted, trying again: {err}");
                *said = err;
            }
            return;
        }
        if self.live {
            clear_live_line();
        }
        *self.error.lock().unwrap() = Some(err);
    }
}

#[derive(Default, Debug)]
struct CliOptions {
    subcommand: String,
    args: Vec<String>,
    json_mode: bool,
    mode: Option<String>,
    dry_run: bool,
    delete: bool,
    profile: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    key: Option<String>,
    db: Option<String>,
    http: Option<String>,
    stdio: bool,
    config: Option<String>,
    /// What stands in `config`: read once, or a file changed meanwhile would mix two jobs.
    spec: Option<sync_config::DeclarativeSyncSpec>,
    hostkey: Option<String>,
    accept_new: bool,
    protocol: Option<String>,
    help: bool,
    yes: bool,
    /// `mia@example.com:/path`: nobody typed a password yet, so one is asked for.
    direct: bool,
    /// The server was written before the path: `web:` alone then means its start folder.
    named: bool,
    /// `sync` runs for `put` or `get` with a folder.
    copy: bool,
}

/// Somebody can be asked. With --json or a redirected answer it is a script, also in a terminal window.
fn interactive(opts: &CliOptions) -> bool {
    !opts.json_mode && io::stdout().is_terminal() && cli::is_interactive()
}

fn parse_cli_args() -> Result<CliOptions, String> {
    let mut args = std::env::args().skip(1).peekable();
    let mut opts = CliOptions::default();
    while let Some(typed) = args.next() {
        // `--port=2022` is `--port 2022`.
        let (arg, mut joined) = match typed.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_string(), Some(value.to_string())),
            _ => (typed.clone(), None),
        };
        let mut value = |what: &str| joined.take().or_else(|| args.next()).ok_or_else(|| format!("{arg} requires {what}"));
        match arg.as_str() {
            "-h" | "--help" => opts.help = true,
            "-v" | "-V" | "--version" => {
                println!("firesend {} (native rust core)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--json" => opts.json_mode = true,
            "--mode" => opts.mode = Some(value("push, pull or twoway")?),
            "--dry-run" | "-n" => opts.dry_run = true,
            "--delete" => opts.delete = true,
            "-y" | "--yes" => opts.yes = true,
            "--profile" => opts.profile = Some(value("the name of a saved server")?),
            "--protocol" => {
                let kind = value("a kind of server")?;
                if kind != "sftp" && remote::default_port(&kind).is_none() {
                    return Err(format!("--protocol must be sftp, {}, not '{kind}'", remote::PROTOCOLS.join(", ")));
                }
                opts.protocol = Some(kind);
            }
            "--host" => opts.host = Some(value("an address")?),
            "--port" | "-p" => {
                let port = value("a number")?;
                // A typo must not fall back to port 22 (another server).
                let number = port.parse().ok().filter(|p| *p != 0);
                opts.port = Some(number.ok_or_else(|| format!("--port must be a number from 1 to 65535, not '{port}'"))?);
            }
            "--user" => opts.user = Some(value("a name")?),
            "--password" => opts.password = Some(value("a password")?),
            "--key" | "-i" => opts.key = Some(value("the path of a private key")?),
            "--db" => opts.db = Some(value("a path")?),
            "--config" => opts.config = Some(value("a path")?),
            "--hostkey" => opts.hostkey = Some(value("a fingerprint (SHA256:...)")?),
            "--accept-new" => opts.accept_new = true,
            "--stdio" => opts.stdio = true,
            "--http" => {
                let address = joined.take().or_else(|| args.next_if(|next| !next.starts_with('-')));
                opts.http = Some(address.unwrap_or_else(|| "127.0.0.1:41920".to_string()));
            }
            "--token" => {
                return Err("--token is no longer accepted: a token on the command line shows in the process list. \
                            Set FIRESEND_MCP_TOKEN, or FIRESEND_MCP_TOKEN_FILE to a file that holds it."
                    .into());
            }
            _ if arg.starts_with('-') => return Err(format!("Unknown option: {arg}")),
            _ if opts.subcommand.is_empty() => {
                opts.subcommand = typed;
                continue;
            }
            _ => {
                opts.args.push(typed);
                continue;
            }
        }
        if joined.is_some() {
            return Err(format!("{arg} takes no value"));
        }
    }
    Ok(opts)
}

fn resolve_db_path(custom: Option<&str>) -> PathBuf {
    if let Some(p) = custom {
        return PathBuf::from(p);
    }
    let path = own_db_path();
    if let Some(dir) = path.parent() {
        app_db::ensure_private_data_dir(dir);
    }
    path
}

/// The database the app itself uses.
fn own_db_path() -> PathBuf {
    let folder = |dir: Option<PathBuf>, name: &str| dir.unwrap_or_else(|| PathBuf::from(".")).join(name);
    let exe = std::env::current_exe().ok();
    app_db::app_db_path(
        std::env::var("FIRESEND_DATA_DIR").ok().as_deref(),
        exe.as_deref().and_then(Path::parent),
        &folder(dirs::data_dir(), app_db::APP_ID),
        &folder(dirs::data_local_dir(), "FireSendDesktop"),
    )
}

fn init_cli_state(db_path: PathBuf) -> Result<Arc<AppState>, String> {
    app_db::init(&db_path).map_err(|e| format!("DB initialization error: {e}"))?;
    // Round 39 item 5: one-off profiles of runs that were killed before they could remove theirs.
    match app_db::remove_stale_one_off_profiles(&db_path) {
        Ok(removed) if !removed.is_empty() => eprintln!("[CLI] removed {} one-off profile(s) left by ended runs", removed.len()),
        Ok(_) => {}
        Err(err) => eprintln!("Warning: could not check for left-over one-off profiles: {err}"),
    }
    // The app's own settings, as in the app: SHA-256 check, speed limits, timeouts, what to do with existing files.
    let transfer_settings = app_db::saved_transfer_settings(&db_path);
    ssh::apply_connect_settings(&transfer_settings);
    Ok(Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(transfer_settings),
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    }))
}

/// The host-key step before any login (`ssh::host_key_preflight`): an unknown host is refused unless `--accept-new`
/// runs interactively or the person at the terminal says yes; `--hostkey` only compares. Hosts behind ProxyJump are checked by the engine only.
fn host_key_step(state: &AppState, opts: &CliOptions, host: &str, port: i64, proxy_jump: Option<&str>) -> Result<(), String> {
    if proxy_jump.is_some_and(|jump| !jump.trim().is_empty()) {
        if opts.hostkey.is_some() || opts.accept_new {
            return Err("--hostkey and --accept-new are not supported for a profile with ProxyJump; trust the host in the app.".into());
        }
        return Ok(());
    }
    // A person is asked, like ssh does; a script gets the refusal below.
    if opts.hostkey.is_none() && !opts.accept_new && interactive(opts) {
        if let Some((fingerprint, kind)) = ssh::untrusted_key(&state.db_path, host, port)? {
            eprintln!("{host} is new. It shows this fingerprint:\n  {fingerprint} ({kind})\nYour host can tell you if it is the right one.");
            if !cli::yes("Trust this server?")? {
                return Err("Not connected: the server is not trusted. No password was sent.".into());
            }
            return ssh::host_key_preflight(&state.db_path, host, port, Some(&fingerprint), true, true);
        }
        return Ok(());
    }
    ssh::host_key_preflight(&state.db_path, host, port, opts.hostkey.as_deref(), opts.accept_new, interactive(opts))
}

/// Ad-hoc profiles saved by this run; `main` removes them when the command ends.
static ADHOC_PROFILES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A saved connection by id or name; a name two of them share is refused.
fn saved_profile(state: &AppState, target: &str, what: &str) -> Result<ProfileRecord, String> {
    firesend_desktop::mcp::security::resolve_profile(&state.db_path, target)
        .map_err(|err| if err.starts_with("Profile not found") { format!("{what} '{target}' not found. See: firesend servers") } else { err })
}

fn resolve_profile(
    state: &AppState,
    opts: &CliOptions,
) -> Result<String, String> {
    // 1. Ad-hoc connection takes highest priority
    if let Some(host) = &opts.host {
        let profile_id = app_db::one_off_profile_id();
        let protocol = opts.protocol.clone().unwrap_or_else(|| "sftp".into());
        let other = remote::default_port(&protocol);
        let port = opts.port.or(other).unwrap_or(22) as i64;
        let key = opts.key.as_ref().map(|k| match std::fs::read_to_string(k) {
            Ok(content) => Ok((content, Some(k.clone()))),
            Err(_) if k.contains("PRIVATE KEY") => Ok((k.clone(), None)), // the key itself: never into the database
            Err(e) => Err(format!("Could not read the key file given with --key: {e}")),
        });
        let (key, key_file) = key.transpose()?.unzip();
        let sec_key = key.map(|key| Arc::new(SecretString::new(key.into())));
        if other.is_none() {
            host_key_step(state, opts, host, port, None)?;
        }
        let username = opts.user.clone().unwrap_or_else(|| if other.is_some() { String::new() } else { "root".into() });
        let profile = ProfileInput {
            id: Some(profile_id.clone()),
            name: format!("Adhoc ({host}:{port})"),
            host: host.clone(),
            port,
            username,
            auth_kind: if opts.key.is_some() { "key".into() } else { "password".into() },
            identity_file: Some(key_file.flatten()),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            transfer_settings: TransferSettings {
                pipeline_depth: Some(128),
                sftp_request_kib: Some(64),
                // The check runs a command on the server, which nobody has allowed for a connection made on the fly.
                integrity_verify_sha256: Some(false),
                ..TransferSettings::default()
            },
            protocol: Some(Some(protocol)),
            ..Default::default()
        };
        let prof_rec = app_db::save_profile(&state.db_path, &profile)?;
        ADHOC_PROFILES.lock().unwrap().push(profile_id.clone());
        let typed = if opts.direct { typed_password(opts, &profile.username, host)? } else { None };
        let sec_pwd = opts.password.clone().or(typed).map(|p| Arc::new(SecretString::new(p.into())));
        // In-process only: an ad-hoc login is for this run, so its secret never goes to the OS keyring.
        firesend_desktop::ssh::set_ephemeral_secret(&profile_id, sec_pwd.clone(), sec_key.clone(), None);
        if other.is_some() {
            certificate_step(state, opts, &profile_id)?;
        } else {
            prime_session_pool(state, &prof_rec, sec_pwd, sec_key, None);
        }
        return Ok(profile_id);
    }

    // 2. Named profile
    let target_prof = match &opts.profile {
        Some(target) => saved_profile(state, target, "Profile")?,
        None => {
            let mut profiles = app_db::list_profiles(&state.db_path)?;
            profiles.retain(|p| !p.id.starts_with("adhoc_")); // another run's own
            // Which server a command (also `rm`) works on is never a guess.
            if profiles.len() > 1 {
                return Err(format!("Which server? Write its name before the path, like {}:/folder. {}", profiles[0].name, cli::saved_names(&profiles)));
            }
            profiles.pop().ok_or("No server is saved yet. Save one: firesend add user@example.com")?
        }
    };

    prime_saved_profile(state, opts, &target_prof)?;
    Ok(target_prof.id)
}

/// `host_key_step` for a server with a certificate. Without these options the command itself says what is wrong.
fn certificate_step(state: &AppState, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    if opts.accept_new {
        return remote::app::accept_certificate(&state.db_path, profile_id, opts.hostkey.as_deref(), interactive(opts));
    }
    if opts.hostkey.is_some() {
        return Err("--hostkey alone compares SSH keys; for this kind of server use it together with --accept-new.".into());
    }
    Ok(())
}

/// Only SFTP has a pool of sessions; the others sign in when they are asked something.
fn start_pool(state: &AppState, profile_id: &str) -> Result<(), String> {
    if other_server(state, profile_id)?.is_none() {
        ensure_session_pool(state, profile_id)?;
    }
    Ok(())
}

/// The server of a connection that is not SFTP.
fn other_server(state: &AppState, profile_id: &str) -> Result<Option<Arc<remote::Remote>>, String> {
    remote::for_profile(state, profile_id)
}

/// Checks the host key and starts a saved profile's connection with its stored login; `--password` wins.
fn prime_saved_profile(state: &AppState, opts: &CliOptions, target_prof: &ProfileRecord) -> Result<(), String> {
    if remote::app::is_other(target_prof.protocol.as_deref()) {
        if let Some(password) = &opts.password {
            ssh::set_ephemeral_secret(&target_prof.id, Some(Arc::new(SecretString::new(password.clone().into()))), None, None);
        }
        return certificate_step(state, opts, &target_prof.id);
    }
    host_key_step(state, opts, &target_prof.host, target_prof.port, target_prof.proxy_jump.as_deref())?;
    let (keyring_pwd, keyring_key, keyring_pass) = firesend_desktop::ssh::load_profile_secret(&target_prof.id).unwrap_or((None, None, None));
    let nothing_saved = keyring_pwd.is_none() && keyring_key.is_none() && target_prof.auth_kind == "password";
    let typed = if nothing_saved { typed_password(opts, &target_prof.username, &target_prof.host)? } else { None };
    let sec_pwd = opts.password.clone().or(typed).map(|p| Arc::new(SecretString::new(p.into()))).or(keyring_pwd);
    prime_session_pool(state, target_prof, sec_pwd, keyring_key, keyring_pass);
    Ok(())
}

fn note(text: &str) {
    if !firesend_desktop::HIDE_NOTES.load(Ordering::Relaxed) {
        eprintln!("[CIRCUIT_BREAKER] {text}");
    }
}

/// `web:file` and `web:~/file` start at the folder after signing in. Not every server takes them that way itself.
fn from_login_folder(state: &AppState, profile_id: &str, path: &str) -> Result<String, String> {
    if path.starts_with('/') {
        return Ok(path.into());
    }
    Ok(below_login_folder(sync_plan::resolve_remote_root(state, profile_id, ".")?, path))
}

fn below_login_folder(login_folder: String, path: &str) -> String {
    let below = path.strip_prefix("~/").unwrap_or(path).trim_start_matches("./");
    let whole = format!("{}/{below}", login_folder.trim_end_matches('/'));
    if matches!(below, "" | ".") || path == "~" { login_folder } else { whole }
}

/// Asks for the password this run needs, where a person can answer. `None`: none was typed, so the SSH agent is tried.
fn typed_password(opts: &CliOptions, user: &str, host: &str) -> Result<Option<String>, String> {
    if opts.password.is_some() || opts.key.is_some() || !interactive(opts) {
        return Ok(None);
    }
    Ok(Some(cli::ask_hidden(&format!("Password for {user}@{host}: "))?).filter(|typed| !typed.is_empty()))
}

/// Takes `web:` or `mia@example.com:` off the arguments that are places on a server, and remembers that server.
/// With --profile or --host the paths are taken as they are.
fn take_server(state: &AppState, opts: &mut CliOptions) -> Result<(), String> {
    let mut at = match opts.subcommand.as_str() {
        "ls" | "get" | "download" | "rm" | "watch" | "mount" | "sync" => 0,
        "put" | "upload" => 1,
        _ => return Ok(()),
    };
    if opts.profile.is_some() || opts.host.is_some() || opts.config.is_some() {
        return Ok(());
    }
    let mut saved = app_db::list_profiles(&state.db_path)?;
    saved.retain(|p| !p.id.starts_with("adhoc_"));
    if opts.subcommand == "sync" {
        let on_server = |typed: Option<&String>| -> Result<bool, String> {
            Ok(typed.is_some_and(|typed| !matches!(cli::place(typed, &saved, true), Ok(cli::Place::Path(_)))))
        };
        let (from, to) = (on_server(opts.args.first())?, on_server(opts.args.get(1))?);
        if from && to {
            return Err("Both folders are on a server. sync needs one of them on this PC; relay copies a single file between servers.".into());
        }
        let drive = |name: &str| opts.args.iter().any(|arg| arg.as_bytes().get(1) == Some(&b':') && arg[..1].eq_ignore_ascii_case(name));
        if let Some(p) = saved.iter().find(|p| cfg!(windows) && !from && !to && p.name.len() == 1 && drive(&p.name)) {
            return Err(format!("{0}: is a drive of this PC here. For the server {0} add --profile {0}, and write its folder without {0}:", p.name));
        }
        if from && opts.args.len() > 1 {
            if opts.mode.as_deref().is_some_and(|mode| mode.eq_ignore_ascii_case("push")) {
                return Err("The server comes first, so its files would be fetched. For the other way: firesend sync <folder here> <server:folder>".into());
            }
            opts.args.swap(0, 1);
            opts.mode.get_or_insert_with(|| "pull".into());
        }
        at = 1;
    }
    let Some(typed) = opts.args.get(at) else { return Ok(()) };
    // Looking does no harm, so there the name is enough.
    let only_name = opts.subcommand == "ls" && saved.iter().any(|p| p.name.eq_ignore_ascii_case(typed));
    let typed = if only_name { format!("{typed}:") } else { typed.clone() };
    let place = cli::place(&typed, &saved, false)?;
    opts.named = !matches!(place, cli::Place::Path(_));
    opts.args[at] = match place {
        cli::Place::Path(path) => path,
        cli::Place::Saved(name, path) => {
            opts.profile = Some(name);
            path
        }
        cli::Place::Direct { user, host, path } => {
            (opts.user, opts.host, opts.direct) = (Some(user), Some(host), true);
            path
        }
    };
    Ok(())
}

/// The folder a server opens with: its start folder, or the one after signing in ("/" is what a connection has when
/// nobody chose a folder).
fn start_folder(state: &AppState, profile_id: &str) -> Result<String, String> {
    let start = app_db::get_profile(&state.db_path, profile_id)?.map(|p| p.default_remote_path).unwrap_or_default();
    Ok(if start.trim_end_matches('/').is_empty() { ".".into() } else { start })
}

/// `firesend add [name] user@host[:port]`
fn cmd_add(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    const USAGE: &str = "Usage: firesend add [name] user@example.com";
    let (name, typed) = match &opts.args[..] {
        [] if opts.host.is_some() => (None, opts.host.clone()),
        [name] if opts.host.is_some() => (Some(name.clone()), opts.host.clone()),
        [] if interactive(opts) => (None, Some(cli::ask("Address (like mia@example.com): ")?)),
        [typed] => (None, Some(typed.clone())),
        [typed, name] if typed.contains('@') && !name.contains('@') => (Some(name.clone()), Some(typed.clone())),
        [name, typed] => (Some(name.clone()), Some(typed.clone())),
        _ => (None, None),
    };
    let typed = typed.ok_or(USAGE)?;
    let (kind, server, folder) = cli::other_address(typed.trim()).map_or((None, typed.trim(), None), |(kind, server, folder)| (Some(kind), server, Some(folder)));
    let (user, host, port) = cli::address(server)?;
    let user = match user.or_else(|| opts.user.clone()) {
        Some(user) => user,
        None if interactive(opts) => cli::ask("User name: ")?,
        None => return Err(format!("The user name is missing. {USAGE}")),
    };
    let name = match name {
        Some(name) => name,
        None => {
            let short = cli::name_for(&host);
            let typed = if interactive(opts) { cli::ask(&format!("A short name for it [{short}]: "))? } else { String::new() };
            if typed.trim().is_empty() { short } else { typed }
        }
    };
    // "https://" stands for WebDAV, but S3 storage has such an address too: --protocol says so.
    let protocol = opts.protocol.as_deref().or(kind).unwrap_or("sftp");
    let other = remote::default_port(protocol);
    if other.is_some() && opts.key.is_some() {
        return Err("Only SFTP servers take a key. This kind asks for a password.".into());
    }
    let port = opts.port.or(port).or(other).unwrap_or(22);
    let mut input = cli::new_server(&state.db_path, &name, user.trim(), &host, port, other.is_none(), protocol)?;
    if let Some(folder) = folder {
        input.default_remote_path = folder;
    }
    if !interactive(opts) && opts.password.is_none() && opts.key.is_none() {
        let saved = app_db::save_profile(&state.db_path, &input)?;
        if opts.json_mode {
            println!("{}", serde_json::json!({ "status": "saved", "id": saved.id, "name": saved.name, "signed_in": false }));
        } else {
            println!("Saved as \"{}\". The password is still missing. Type this in a terminal window: firesend login {}", saved.name, cli::quoted(&saved.name));
        }
        return Ok(());
    }
    sign_in(state, opts, input)
}

fn cmd_login(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    let name = opts.args.first().or(opts.profile.as_ref()).ok_or("Usage: firesend login <server>")?;
    let known = saved_profile(state, name.trim_end_matches(':'), "Server")?;
    if !interactive(opts) && opts.password.is_none() && opts.key.is_none() {
        return Err("login asks for the password, so it needs a person at a terminal window.".into());
    }
    sign_in(state, opts, cli::as_input(&known))
}

/// Asks about a certificate that no authority vouches for. `false`: the error is about something else.
fn trust_certificate(state: &AppState, refusal: &str) -> Result<bool, String> {
    let asked: serde_json::Value = serde_json::from_str(refusal).unwrap_or_default();
    let (Some("HOST_KEY_UNKNOWN"), Some(host), Some(shown)) = (asked["code"].as_str(), asked["host"].as_str(), asked["receivedFingerprint"].as_str()) else {
        return Ok(false);
    };
    eprintln!("The certificate of {host} is not signed by a known authority. That is common for a NAS or a home server. Its fingerprint:\n  {shown}");
    if !cli::yes("Trust this server?")? {
        return Err("Not connected: the server is not trusted. No password was sent.".into());
    }
    firesend_desktop::host_key_policy::trust(&state.db_path, host, shown)?;
    Ok(true)
}

/// Checks the server's key, asks for what is missing, signs in with exactly that, and only then saves it.
fn sign_in(state: &AppState, opts: &CliOptions, mut input: ProfileInput) -> Result<(), String> {
    let interactive = interactive(opts);
    let known = input.id.as_deref().map(|id| app_db::get_profile(&state.db_path, id)).transpose()?.flatten();
    let protocol = input.protocol.clone().flatten().or_else(|| known.as_ref().and_then(|p| p.protocol.clone()));
    let other = remote::app::is_other(protocol.as_deref());
    if other && (opts.hostkey.is_some() || opts.accept_new) {
        return Err("add and login show the certificate and ask, so --hostkey and --accept-new do not go with this kind of server.".into());
    }
    if !other {
        host_key_step(state, opts, &input.host, input.port, known.as_ref().and_then(|p| p.proxy_jump.as_deref()))?;
    }
    let use_key = |input: &mut ProfileInput, file: String| {
        input.auth_kind = "key".into();
        input.identity_file = Some(Some(file));
    };
    let mut password = opts.password.clone();
    let (mut private_key, mut passphrase) = (None, None);
    if let Some(file) = &opts.key {
        // PowerShell and cmd leave the "~" as it is.
        let file = firesend_desktop::ssh_config::expand_tilde(file, None);
        use_key(&mut input, whole_local_path(&file)?.to_string_lossy().into_owned());
    } else if password.is_some() {
        input.auth_kind = "password".into();
    } else if let Some(known) = known.as_ref().filter(|p| p.auth_kind == "key") {
        // `login` alone goes on with the key this server has.
        let (_, key, phrase) = ssh::load_profile_secret(&known.id)?;
        let text = |secret: Option<Arc<SecretString>>| secret.map(|secret| secret.expose_secret().to_string());
        (private_key, passphrase) = (text(key), text(phrase));
    }
    let mut ask_password = input.auth_kind != "key" && password.is_none();
    // The password typed before the question about the certificate is still good.
    let mut typed_before = false;
    for tries_left in (0..3).rev() {
        if ask_password && !std::mem::take(&mut typed_before) {
            let or_key = if other { "" } else { " (empty: sign in with your SSH key)" };
            let typed = cli::ask_hidden(&format!("Password for {}@{}{or_key}: ", input.username, input.host))?;
            password = Some(typed).filter(|typed| !typed.is_empty());
            // Without a key file here either, the SSH agent is asked.
            let ssh_folder = dirs::home_dir().unwrap_or_default().join(".ssh");
            let key = ["id_ed25519", "id_ecdsa", "id_rsa"].map(|name| ssh_folder.join(name)).into_iter().find(|key| key.is_file());
            match key.filter(|_| password.is_none() && !other) {
                Some(key) => {
                    use_key(&mut input, key.to_string_lossy().into_owned());
                    ask_password = false;
                }
                None => input.auth_kind = "password".into(),
            }
        }
        let secret = |text: &Option<String>| text.clone().map(|text| SecretString::new(text.into()));
        let answer = ssh::connection_test(&state.db_path, ConnectionTestInput {
            // Without the id: what is stored would be tried too, and a wrong password would look right.
            profile_id: None,
            host: input.host.clone(),
            port: input.port,
            username: input.username.clone(),
            auth_kind: input.auth_kind.clone(),
            protocol: protocol.clone(),
            password: secret(&password),
            private_key: secret(&private_key),
            passphrase: secret(&passphrase),
            remote_path: None,
            fingerprint: None,
            proxy_jump: known.as_ref().and_then(|p| p.proxy_jump.clone()),
            identity_file: input.identity_file.clone().flatten().or_else(|| known.as_ref().and_then(|p| p.identity_file.clone())),
        });
        let Some(info) = answer.data.filter(|_| answer.ok) else {
            let err = answer.error.unwrap_or_else(|| "The sign-in failed.".into());
            // The certificate is looked at before the password is sent.
            if other && interactive && trust_certificate(state, &err)? {
                typed_before = true;
                continue;
            }
            let wrong_passphrase = passphrase.is_some() && err.contains("extract public key");
            if interactive && tries_left > 0 && input.auth_kind == "key" && (wrong_passphrase || err.contains("passphrase")) {
                if wrong_passphrase {
                    eprintln!("This passphrase does not open the key. Try again.");
                }
                passphrase = Some(cli::ask_hidden("Passphrase of the key: ")?);
                continue;
            }
            if wrong_passphrase {
                return Err("The passphrase does not open the key.".into());
            }
            if ask_password && tries_left > 0 && password.is_some() && reason_for_error(&err) == REASON_REFUSED {
                eprintln!("The server refused this password. Try again.");
                continue;
            }
            return Err(err);
        };
        let saved = app_db::save_profile(&state.db_path, &input)?;
        let stored = ssh::save_profile_secret_json(&saved.id, secret(&password).as_ref(), secret(&private_key).as_ref(), secret(&passphrase).as_ref());
        if let Err(why) = stored.as_ref().map_err(String::as_str) {
            eprintln!("Warning: the password could not be saved, so it is asked for each time: {why}");
        }
        if opts.json_mode {
            println!("{}", serde_json::json!({ "status": "saved", "id": saved.id, "name": input.name, "signed_in": true, "folder": info.real_path }));
        } else {
            println!("Signed in and saved as \"{0}\". Try: firesend ls {1}", input.name, cli::quoted(&format!("{}:", input.name)));
        }
        return Ok(());
    }
    unreachable!("the last try returns")
}

fn cmd_remove(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    let name = opts.args.first().ok_or("Usage: firesend remove <server>")?;
    // `remove web:/file` was meant for a file on the server.
    if !name.ends_with(':') && matches!(cli::place(name, &app_db::list_profiles(&state.db_path)?, true), Ok(cli::Place::Saved(..))) {
        return Err(format!("remove forgets a saved server. To delete on the server: firesend rm {}", cli::quoted(name)));
    }
    let known = saved_profile(state, name.trim_end_matches(':'), "Server")?;
    let address = cli::shown(&known.username, &known.host, known.port);
    if !opts.yes && interactive(opts) && !cli::yes(&format!("Forget \"{}\" ({address}) and its password?", known.name))? {
        return Err("Nothing was changed.".into());
    }
    if let Err(err) = ssh::load_profile_secret(&known.id) {
        eprintln!("Warning: the password store cannot be read, so a saved password may stay in it (entry profile:{}): {err}", known.id);
    }
    let has_secret = || ssh::load_profile_secret(&known.id).is_ok_and(|(password, key, phrase)| password.is_some() || key.is_some() || phrase.is_some());
    let had_secret = has_secret();
    let answer = ssh::delete_profile(&state.db_path, &known.id);
    if !answer.ok {
        return Err(answer.error.unwrap_or_else(|| "The server could not be removed.".into()));
    }
    if had_secret && has_secret() {
        return Err(format!("\"{}\" was removed, but the password store of this system did not delete its password (entry profile:{}).", known.name, known.id));
    }
    if opts.json_mode {
        println!("{}", serde_json::json!({ "status": "removed", "id": known.id, "name": known.name }));
    } else {
        println!("Forgot \"{}\" ({address}).", known.name);
    }
    Ok(())
}

fn cmd_status(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    let profiles = app_db::list_profiles(&state.db_path)?;
    // Of the app too: they share the queue.
    let queue = app_db::transfer_queue_summary(&state.db_path)?;

    if opts.json_mode {
        let v = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "db_path": state.db_path.to_string_lossy(),
            "profiles_count": profiles.len(),
            "active_transfers": queue.live,
            "bytes_left": queue.live_bytes_left,
            "failed_transfers": queue.failed,
        });
        println!("{}", serde_json::to_string(&v).unwrap());
    } else {
        println!("FireSend {}", env!("CARGO_PKG_VERSION"));
        println!("Saved servers: {}", profiles.len());
        println!("Transfers:     {} under way or waiting, {} failed", queue.live, queue.failed);
        println!("Your data:     {}", state.db_path.display());
    }
    Ok(())
}

fn cmd_profiles(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    let profiles = app_db::list_profiles(&state.db_path)?;
    if opts.json_mode {
        println!("{}", serde_json::to_string(&profiles).unwrap());
    } else {
        if profiles.is_empty() {
            println!("No server is saved yet. Save one: firesend add user@example.com");
        }
        let width = profiles.iter().map(|p| p.name.chars().count()).max().unwrap_or(0);
        for p in &profiles {
            // Two servers with one name can only be told apart by their id.
            let twin = profiles.iter().filter(|other| other.name.eq_ignore_ascii_case(&p.name)).count() > 1;
            let kind = p.protocol.as_deref().filter(|kind| remote::app::is_other(Some(kind))).map(|kind| format!("   {kind}")).unwrap_or_default();
            println!("{:<width$}   {}{kind}{}", p.name, cli::shown(&p.username, &p.host, p.port), if twin { format!("   id {}", p.id) } else { String::new() });
        }
    }
    Ok(())
}

fn cmd_import_ssh_config(state: &AppState, opts: &CliOptions) -> Result<(), String> {
    let path = if let Some(p) = opts.args.first() {
        PathBuf::from(p)
    } else {
        dirs::home_dir()
            .map(|h| h.join(".ssh/config"))
            .unwrap_or_else(|| PathBuf::from("~/.ssh/config"))
    };

    if !path.exists() {
        return Err(format!("SSH config file not found: {}", path.display()));
    }

    let existing = app_db::list_profiles(&state.db_path)?;
    let scan_res = firesend_desktop::ssh_config::scan_ssh_config(
        &firesend_desktop::ssh_config::RealFileReader,
        path.to_str(),
        dirs::home_dir(),
        &existing,
    )?;

    if scan_res.entries.is_empty() && !scan_res.global_warnings.is_empty() {
        return Err(scan_res.global_warnings.join("\n"));
    }
    for warning in &scan_res.global_warnings {
        eprintln!("Note: {warning}");
    }
    let items: Vec<firesend_desktop::ssh_config::SshConfigImportItem> = scan_res
        .entries
        .into_iter()
        .map(|c| firesend_desktop::ssh_config::SshConfigImportItem {
            alias: c.alias,
            host_name: c.host_name,
            user: c.user,
            port: c.port,
            identity_file: c.identity_file,
            proxy_jump: c.proxy_jump,
        })
        .collect();

    let report = firesend_desktop::ssh_config::import_ssh_config_entries(
        &state.db_path,
        items,
        firesend_desktop::ssh_config::SshConfigImportStrategy::SkipExisting,
    )?;

    if opts.json_mode {
        println!("{}", serde_json::to_string(&report).unwrap());
    } else {
        println!("{} imported, {} skipped (already saved) from {}", report.imported_count, report.skipped_count, path.display());
        for err in &report.errors {
            eprintln!("Not imported: {err}");
        }
        if report.imported_count > 0 {
            println!("See them: firesend servers");
        }
    }
    match report.errors.len() {
        0 => Ok(()),
        n => Err(format!("{n} of the servers in {} could not be imported", path.display())),
    }
}

/// A server's file name for the console: a control character in it could move the cursor or recolour the screen.
/// `--json` escapes names itself.
fn printable(name: &str) -> String {
    name.replace(char::is_control, "?")
}

fn list_folder(state: &AppState, profile_id: &str, path: &str) -> Result<firesend_desktop::models::RemoteListPayload, String> {
    if let Some(remote) = other_server(state, profile_id)? {
        let listed = remote::app::list(Ok(remote), path);
        return listed.data.ok_or_else(|| listed.error.unwrap_or_default());
    }
    start_pool(state, profile_id)?;
    let path = path.to_owned();
    with_russh_transfer_sftp_sync(state, profile_id, move |stream| async move { russh_remote_list_quick(stream, &path).await })
}

fn cmd_ls(state: &AppState, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let remote_path = match opts.args.first() {
        Some(path) if !path.is_empty() => path.clone(),
        _ => start_folder(state, profile_id)?,
    };

    start_pool(state, profile_id)?;
    let remote_path = from_login_folder(state, profile_id, &remote_path)?;
    let res = list_folder(state, profile_id, &remote_path);
    let other = other_server(state, profile_id)?.is_some();

    let mut list = match res {
        Err(err) if other => return Err(err),
        Ok(payload) => payload.list,
        Err(err) => {
            note(&format!("russh ls failed ({err}); falling back to legacy ssh2 engine"));
            state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
            let r_path = remote_path.clone();
            ssh::with_transfer_sftp(state, profile_id, move |sftp| {
                let real = sftp
                    .realpath(Path::new(&r_path))
                    .unwrap_or_else(|_| PathBuf::from(&r_path));
                let entries = ssh::read_dir(sftp, &real).map_err(|e| e.to_string())?;
                let mut list = Vec::new();
                for (path, stat) in entries {
                    let name = match path.file_name().and_then(|v| v.to_str()) {
                        Some(".") | Some("..") | None => continue,
                        Some(value) => value.to_string(),
                    };
                    let kind_char = if ssh::is_directory_stat(&stat) { "d" } else { "-" };
                    list.push(firesend_desktop::models::RemoteEntry {
                        path: format!("{}/{}", real.to_string_lossy().trim_end_matches('/'), name),
                        name: name.clone(),
                        entry_type: kind_char.to_string(),
                        is_hidden: name.starts_with('.'),
                        size: stat.size.unwrap_or_default(),
                        mtime: stat.mtime.map(|v| v as i64).unwrap_or_default(),
                        permissions: stat.perm.map(|p| p & 0o7777),
                        permissions_octal: stat.perm.map(|p| format!("{:04o}", p & 0o7777)),
                        uid: stat.uid,
                        gid: stat.gid,
                    });
                }
                Ok(list)
            })?
        }
    };

    if opts.json_mode {
        println!("{}", serde_json::to_string(&list).unwrap());
    } else {
        let folder = |entry_type: &str| entry_type == "d" || entry_type == "dir";
        list.sort_by_cached_key(|e| (!folder(&e.entry_type), e.name.to_lowercase()));
        for e in &list {
            let folder = folder(&e.entry_type);
            let changed = chrono::DateTime::from_timestamp(e.mtime, 0).map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
            println!("{changed:<16}  {:>9}  {}{}", if folder { String::new() } else { cli::size(e.size) }, printable(&e.name), if folder { "/" } else { "" });
        }
        if list.is_empty() {
            println!("The folder is empty.");
        }
    }
    Ok(())
}

/// A path as typed ("./site", "../backup"), made whole: the queue keeps it, another run may go on with it from another
/// folder, and the engine refuses "." and ".." in it.
fn whole_local_path(typed: &str) -> Result<PathBuf, String> {
    let named = |err: std::io::Error| format!("Local path {typed}: {err}");
    let whole = std::path::absolute(typed).map_err(named)?;
    // Unix leaves ".." in: after a link it means the folder above the link's target, so the system has to say.
    if !whole.components().any(|part| part == std::path::Component::ParentDir) {
        return Ok(whole);
    }
    match (whole.parent(), whole.file_name()) {
        (Some(folder), Some(name)) => Ok(folder.canonicalize().map_err(named)?.join(name)),
        _ => whole.canonicalize().map_err(named),
    }
}

/// `put` and `get` with a folder: a one-way sync that deletes nothing.
fn copy_folder(state: &Arc<AppState>, opts: &CliOptions, profile_id: &str, local: &Path, remote: String, mode: &str) -> Result<(), String> {
    let opts = CliOptions { args: vec![local.to_string_lossy().into_owned(), remote], mode: Some(mode.into()), json_mode: opts.json_mode, dry_run: opts.dry_run, copy: true, ..Default::default() };
    cmd_sync(state, &opts, profile_id)
}

fn cmd_get(state: &Arc<AppState>, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let remote_path = opts.args.first().filter(|path| !path.is_empty()).ok_or("Which file? Like this: firesend get web:/var/www/site.zip")?;
    // The same rules as in the app: "a:b" would otherwise be a stream of the file "a" on Windows.
    let name = || local_name_for_remote(remote_path.trim_end_matches('/').rsplit('/').next().unwrap_or_default());
    let local_path = match opts.args.get(1) {
        Some(typed) => {
            let whole = whole_local_path(typed)?;
            if whole.is_dir() || typed.ends_with(['/', std::path::MAIN_SEPARATOR]) { whole.join(name()?) } else { whole }
        }
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(name()?),
    };

    start_pool(state, profile_id)?;
    let remote_path = &from_login_folder(state, profile_id, remote_path)?;
    let (folder, size) = folder_or_size(state, profile_id, remote_path)?;
    if folder {
        return copy_folder(state, opts, profile_id, &local_path, remote_path.clone(), "pull");
    }
    if opts.dry_run {
        return only_a_look(opts, "Would download", remote_path, &local_path);
    }

    let transfer_id = format!("cli_get_{}", Uuid::new_v4().simple());
    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: local_path.file_name().unwrap_or_default().to_string_lossy().to_string(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: Some(local_path.to_string_lossy().to_string()),
        remote_path: remote_path.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(format!("{}.firesend-part", local_path.display())),
        remote_temp_path: None,
        transport_mode: Some("single".into()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(248 * 1024),
        scheduler_lane: None,
        size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: true,
        session_label: Some("cli-get".into()),
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let observer = Arc::new(CliTransferObserver::new(opts.json_mode, false));
    let start = Instant::now();

    run_direct(observer.clone(), Arc::clone(state), item);

    let mut last_progress_time = Instant::now();
    let mut last_done = 0u64;
    let inactivity_timeout = Duration::from_secs(300);
    while !observer.completed.load(Ordering::SeqCst) {
        if let Some(err) = observer.error.lock().unwrap().clone() {
            return Err(format!("Download failed: {err}"));
        }
        let cur_done = *observer.done_bytes.lock().unwrap();
        if cur_done > last_done {
            last_done = cur_done;
            last_progress_time = Instant::now();
        } else if last_progress_time.elapsed() > inactivity_timeout {
            return Err("Download timed out (no progress for 300s)".into());
        }
        thread::sleep(Duration::from_millis(10));
    }

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let mut done = *observer.done_bytes.lock().unwrap();
    if done == 0 {
        done = std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
    }
    let speed = (done as f64 / 1_048_576.0) / elapsed;

    if opts.json_mode {
        let v = serde_json::json!({
            "status": "completed",
            "bytes": done,
            "elapsed_seconds": elapsed,
            "speed_mb_s": speed,
            "local_path": local_path.to_string_lossy(),
            "remote_path": remote_path
        });
        println!("{}", serde_json::to_string(&v).unwrap());
    } else {
        println!("Downloaded {} ({}, {})", local_path.display(), cli::size(done), took(done, elapsed));
    }
    Ok(())
}

fn cmd_put(state: &Arc<AppState>, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let local_path_str = opts.args.first().ok_or("Which file? Like this: firesend put site.zip web:/var/www/")?;
    let local_path = whole_local_path(local_path_str)?;
    if !local_path.exists() {
        return Err(format!("Local file does not exist: {}", local_path.display()));
    }
    let size = std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);

    start_pool(state, profile_id)?;

    let name = local_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let typed = opts.args.get(1).filter(|path| !path.is_empty());
    let place = match typed {
        Some(path) => path.clone(),
        // An empty variable in a script, not a wish.
        None if opts.args.len() > 1 && !opts.named => return Err("The place on the server is empty.".into()),
        None => start_folder(state, profile_id)?,
    };
    let place = from_login_folder(state, profile_id, &place)?;
    let into = typed.is_none() || place.ends_with('/') || remote_is_folder(state, profile_id, &place)?;
    let remote_path = if into { format!("{}/{name}", place.trim_end_matches('/')) } else { place };
    if local_path.is_dir() {
        return copy_folder(state, opts, profile_id, &local_path, remote_path, "push");
    }
    if opts.dry_run {
        return only_a_look(opts, "Would upload", &remote_path, &local_path);
    }

    let transfer_id = format!("cli_put_{}", Uuid::new_v4().simple());
    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: local_path.file_name().unwrap_or_default().to_string_lossy().to_string(),
        direction: "up".into(),
        status: "queued".into(),
        local_path: Some(local_path.to_string_lossy().to_string()),
        remote_path: remote_path.clone(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: Some("single".into()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(248 * 1024),
        scheduler_lane: None,
        size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: Some("cli-put".into()),
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    // The profile's upload conflict policy, as the app's queue applies it (Skip / Rename never replace a file).
    if !prepare_direct_upload(state, profile_id, &mut item)? {
        return print_put_skipped(opts, &remote_path);
    }
    item.remote_temp_path = Some(format!("{}.firesend-part-{transfer_id}", item.remote_path));
    // Stored first: a resume needs the mark of the source file, which is kept in this row.
    firesend_desktop::app_db::upsert_transfer(&state.db_path, profile_id, &item, None, item.remote_temp_path.as_deref())?;

    let observer = Arc::new(CliTransferObserver::new(opts.json_mode, false));
    let start = Instant::now();

    run_direct(observer.clone(), Arc::clone(state), item);

    let mut last_progress_time = Instant::now();
    let mut last_done = 0u64;
    let inactivity_timeout = Duration::from_secs(300);
    while !observer.completed.load(Ordering::SeqCst) {
        if let Some(err) = observer.error.lock().unwrap().clone() {
            return Err(format!("Upload failed: {err}"));
        }
        let cur_done = *observer.done_bytes.lock().unwrap();
        if cur_done > last_done {
            last_done = cur_done;
            last_progress_time = Instant::now();
        } else if last_progress_time.elapsed() > inactivity_timeout {
            return Err("Upload timed out (no progress for 300s)".into());
        }
        thread::sleep(Duration::from_millis(10));
    }

    // The engine may have skipped or renamed it at finalize (a target that appeared meanwhile).
    let row = app_db::get_transfer(&state.db_path, &transfer_id)?;
    if row.as_ref().is_some_and(|row| row.status == "skipped") {
        return print_put_skipped(opts, &remote_path);
    }
    let remote_path = row.map(|row| row.remote_path).unwrap_or(remote_path);
    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let speed = (size as f64 / 1_048_576.0) / elapsed;

    if opts.json_mode {
        let v = serde_json::json!({
            "status": "completed",
            "bytes": size,
            "elapsed_seconds": elapsed,
            "speed_mb_s": speed,
            "local_path": local_path.to_string_lossy(),
            "remote_path": remote_path
        });
        println!("{}", serde_json::to_string(&v).unwrap());
    } else {
        println!("Uploaded {} ({}, {})", printable(&remote_path), cli::size(size), took(size, elapsed));
    }
    Ok(())
}

fn only_a_look(opts: &CliOptions, what: &str, remote: &str, local: &Path) -> Result<(), String> {
    if opts.json_mode {
        println!("{}", serde_json::json!({ "dry_run": true, "local_path": local.to_string_lossy(), "remote_path": remote }));
    } else {
        println!("{what}: {} on this PC, {} on the server. Nothing was changed.", local.display(), printable(remote));
    }
    Ok(())
}

fn print_put_skipped(opts: &CliOptions, remote_path: &str) -> Result<(), String> {
    if opts.json_mode {
        println!("{}", serde_json::json!({ "status": "skipped", "remote_path": remote_path }));
    } else {
        println!("Skipped: {remote_path} already exists on the server, and this server is set to skip such files.");
    }
    Ok(())
}

fn cmd_rm(state: &AppState, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let remote_path = opts.args.first().filter(|path| !path.is_empty()).ok_or("What should be deleted? Like this: firesend rm web:/var/www/old")?.clone();
    // The app's own delete rules: never the root and no "..". A relative path stays relative to the login folder, so
    // the folder itself ("." or "") is refused the same way.
    let checked = normalize_remote_path(&if remote_path.starts_with('/') { remote_path.clone() } else { format!("/{remote_path}") })?;

    let other = other_server(state, profile_id)?;
    start_pool(state, profile_id)?;
    let login_folder = from_login_folder(state, profile_id, ".")?;
    let remote_path = if remote_path.starts_with('/') { checked } else {
        normalize_remote_path(&below_login_folder(login_folder.clone(), checked.trim_start_matches('/')))?
    };
    if format!("{}/", login_folder.trim_end_matches('/')).starts_with(&format!("{remote_path}/")) {
        return Err("That is the whole folder you land in after signing in. Name what should be deleted in it.".into());
    }

    // A missing path is an error on every server (the shared remove counts "no such file" as done). If the check
    // cannot run, the remove below and its ssh2 fallback still fail on a missing path.
    let p_clone = remote_path.clone();
    let exists = match &other {
        Some(remote) => match remote.store.shown(&remote_path) {
            Err(remote::RemoteError::NotFound) => Ok(false),
            found => found.map(|_| true).map_err(|err| err.to_string()),
        },
        None => with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| {
            let target = p_clone.clone();
            async move { russh_remote_exists(&mut stream, &target).await }
        }),
    };
    if exists == Ok(false) {
        return Err(format!("{remote_path} does not exist on the server."));
    }
    if !opts.yes && interactive(opts) {
        let what = if remote_is_folder(state, profile_id, &remote_path)? { "the folder with everything in it" } else { "this file" };
        let server = app_db::get_profile(&state.db_path, profile_id)?.map(|p| p.name).unwrap_or_default();
        if !cli::yes(&format!("{server}:{}\nDelete {what} for good?", printable(&remote_path)))? {
            return Err("Nothing was deleted.".into());
        }
    }
    if let Some(remote) = other {
        remote::app::delete(&remote, &remote_path).map_err(|err| err.to_string())?;
        return print_removed(opts, &remote_path);
    }

    let p_clone = remote_path.clone();
    let res = with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| {
        let target = p_clone.clone();
        async move { russh_remove_recursive(&mut stream, &target).await }
    });

    if let Err(err) = res {
        note(&format!("russh rm failed ({err}); falling back to legacy ssh2 engine"));
        state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
        ssh::refuse_ssh2_backslash(&remote_path)?;
        let r_path = remote_path.clone();
        ssh::with_transfer_sftp(state, profile_id, move |sftp| {
            ssh::remove_recursive(sftp, Path::new(&r_path))
        })?;
    }
    print_removed(opts, &remote_path)
}

fn print_removed(opts: &CliOptions, remote_path: &str) -> Result<(), String> {
    if opts.json_mode {
        let v = serde_json::json!({
            "status": "deleted",
            "remote_path": remote_path
        });
        println!("{}", serde_json::to_string(&v).unwrap());
    } else {
        println!("Deleted {}", printable(remote_path));
    }
    Ok(())
}

fn cmd_relay(state: &Arc<AppState>, opts: &CliOptions) -> Result<(), String> {
    const USAGE: &str = "Usage: firesend relay web:/data.tar backup:/data.tar";
    let saved = app_db::list_profiles(&state.db_path)?;
    let place = |typed: &str| match cli::place(typed, &saved, false)? {
        cli::Place::Saved(name, path) if !path.is_empty() => Ok((name, path)),
        cli::Place::Direct { .. } => Err("relay works between saved servers. Save it first: firesend add".to_string()),
        _ => Err(USAGE.to_string()),
    };
    let ((src_prof_arg, src_remote), (dst_prof_arg, dst_remote)) = match &opts.args[..] {
        [from, to] => (place(from)?, place(to)?),
        [from, file, to, copy] => ((from.clone(), file.clone()), (to.clone(), copy.clone())),
        _ => return Err(USAGE.into()),
    };
    // An empty variable in a script would mean the folder after signing in.
    if src_remote.is_empty() || dst_remote.is_empty() {
        return Err(USAGE.into());
    }

    let src_prof = saved_profile(state, &src_prof_arg, "Source profile")?;
    let dst_prof = saved_profile(state, &dst_prof_arg, "Destination profile")?;

    if src_prof.id == dst_prof.id {
        return Err("Both are on the same server. relay copies from one server to another.".into());
    }
    if opts.hostkey.is_some() {
        return Err("--hostkey names one host; relay connects to two. Check or trust each host first (ls).".into());
    }
    prime_saved_profile(state, opts, &src_prof)?;
    prime_saved_profile(state, opts, &dst_prof)?;

    let _ = ensure_session_pool(state, &src_prof.id)?;
    let _ = ensure_session_pool(state, &dst_prof.id)?;

    let src_remote = from_login_folder(state, &src_prof.id, &src_remote)?;
    let mut dst_remote = from_login_folder(state, &dst_prof.id, &dst_remote)?;
    if remote_is_folder(state, &dst_prof.id, &dst_remote)? && !dst_remote.ends_with('/') {
        dst_remote.push('/');
    }
    if dst_remote.ends_with('/') {
        dst_remote.push_str(src_remote.rsplit('/').next().unwrap_or_default());
    }

    // Check size of source file
    let p_clone = src_remote.clone();
    let stat = with_russh_transfer_sftp_sync(state, &src_prof.id, move |mut stream| {
        let target = p_clone.clone();
        async move { russh_remote_stat(&mut stream, &target).await }
    })?;
    let total_size = stat.size;

    let transfer_id = format!("cli_relay_{}", Uuid::new_v4().simple());
    let remote_temp = format!("{dst_remote}.firesend-relay-{transfer_id}");
    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: dst_prof.id.clone(),
        name: Path::new(&dst_remote).file_name().unwrap_or_default().to_string_lossy().to_string(),
        direction: "relay".into(),
        status: "queued".into(),
        local_path: None,
        remote_path: dst_remote.clone(),
        remote_source_path: Some(src_remote.clone()),
        source_profile_id: Some(src_prof.id.clone()),
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp.clone()),
        transport_mode: Some("single".into()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: total_size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: Some("cli-relay".into()),
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let start = Instant::now();
    let observer: Arc<dyn TransferObserver> = Arc::new(CliTransferObserver::new(opts.json_mode, false));

    run_russh_pipelined_relay(
        &observer,
        state,
        &mut item,
        &src_prof.id,
        &dst_prof.id,
        &src_remote,
        &remote_temp,
        total_size,
    )?;

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let speed = (total_size as f64 / 1_048_576.0) / elapsed;

    if opts.json_mode {
        let v = serde_json::json!({
            "status": "completed",
            "bytes": total_size,
            "elapsed_seconds": elapsed,
            "speed_mb_s": speed,
            "source": format!("{}:{}", src_prof.name, src_remote),
            "destination": format!("{}:{}", dst_prof.name, dst_remote),
        });
        println!("{}", serde_json::to_string(&v).unwrap());
    } else {
        println!("Copied to {}:{} ({}, {})", dst_prof.name, printable(&dst_remote), cli::size(total_size), took(total_size, elapsed));
    }
    Ok(())
}

fn cmd_watch(state: &AppState, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let remote_path = match opts.args.first() {
        Some(path) if !path.is_empty() => path.clone(),
        _ => start_folder(state, profile_id)?,
    };

    start_pool(state, profile_id)?;
    let remote_path = from_login_folder(state, profile_id, &remote_path)?;

    let clock = || chrono::Local::now().format("%H:%M:%S");
    if !opts.json_mode {
        println!("Watching {remote_path}. Stop with Ctrl+C.");
    }
    // Initial baseline; without one every file would be reported as new.
    let mut last_entries: HashMap<String, (u64, i64)> = list_folder(state, profile_id, &remote_path)?
    .list
    .into_iter()
    .map(|e| (e.name, (e.size, e.mtime)))
    .collect();

    let mut failing = false;
    loop {
        thread::sleep(Duration::from_millis(500));
        let list_res = list_folder(state, profile_id, &remote_path);

        if let Err(err) = &list_res {
            if !failing {
                eprintln!("Could not list {remote_path}, trying again: {err}");
            }
        }
        failing = list_res.is_err();
        if let Ok(res) = list_res {
            let mut current: HashMap<String, (u64, i64)> = HashMap::new();
            for e in res.list {
                current.insert(e.name.clone(), (e.size, e.mtime));
                if let Some(&(prev_size, prev_mtime)) = last_entries.get(&e.name) {
                    if (prev_size, prev_mtime) != (e.size, e.mtime) {
                        let now = chrono::Utc::now().to_rfc3339();
                        if opts.json_mode {
                            let v = serde_json::json!({
                                "event": "modified",
                                "name": e.name,
                                "old_size": prev_size,
                                "new_size": e.size,
                                "time": now
                            });
                            println!("{}", serde_json::to_string(&v).unwrap());
                        } else {
                            println!("{}  changed  {} ({})", clock(), printable(&e.name), cli::size(e.size));
                        }
                    }
                } else {
                    let now = chrono::Utc::now().to_rfc3339();
                    if opts.json_mode {
                        let v = serde_json::json!({
                            "event": "created",
                            "name": e.name,
                            "size": e.size,
                            "time": now
                        });
                        println!("{}", serde_json::to_string(&v).unwrap());
                    } else {
                        println!("{}  new      {} ({})", clock(), printable(&e.name), cli::size(e.size));
                    }
                }
            }

            for old_name in last_entries.keys() {
                if !current.contains_key(old_name) {
                    let now = chrono::Utc::now().to_rfc3339();
                    if opts.json_mode {
                        let v = serde_json::json!({
                            "event": "deleted",
                            "name": old_name,
                            "time": now
                        });
                        println!("{}", serde_json::to_string(&v).unwrap());
                    } else {
                        println!("{}  deleted  {}", clock(), printable(old_name));
                    }
                }
            }
            last_entries = current;
        }
    }
}

/// The plan's own count has the folders in it.
fn same_files(entries: &[sync_plan::SyncPlanEntry]) -> usize {
    entries.iter().filter(|e| e.action == sync_plan::SyncPlanAction::Identical && e.entry_type == sync_plan::SyncEntryType::File).count()
}

fn plan_word(action: &sync_plan::SyncPlanAction) -> Option<&'static str> {
    use sync_plan::SyncPlanAction as A;
    match action {
        A::UploadNew | A::UploadNewer => Some("upload"),
        A::DownloadNew | A::DownloadNewer => Some("download"),
        A::DeleteExtraneous => Some("delete"),
        A::Conflict => Some("conflict"),
        _ => None,
    }
}

const KEPT: &str = "It is there already, and this server is set to keep such files";
const NOT_RENAMED: &str = "it is there already, and a folder cannot be copied under new names as this server is set";

/// What a plan does not do, with its reason. Not what only the other side has.
fn left_alone(e: &sync_plan::SyncPlanEntry) -> Option<String> {
    let why = match &e.action {
        sync_plan::SyncPlanAction::Conflict => e.conflict_reason.as_deref().unwrap_or("different on both sides"),
        sync_plan::SyncPlanAction::Skipped { reason } if reason != KEPT && !reason.starts_with("Extraneous") => reason,
        _ => return None,
    };
    let why = match why {
        "Remote is newer - push won't overwrite" => "the one on the server is newer",
        "Local is newer - pull won't overwrite" => "the one here is newer",
        other => other,
    };
    Some(format!("{}: {why}", e.relative_path))
}

/// Folders to make here and on the server that no copied file brings along.
fn empty_folders(entries: &[sync_plan::SyncPlanEntry], local: &[sync_plan::SyncItemStat], remote: &[sync_plan::SyncItemStat], mode: sync_plan::SyncPlanMode) -> (Vec<String>, Vec<String>) {
    use sync_plan::{SyncPlanAction as A, SyncPlanMode as M};
    use std::collections::HashSet;
    let names = |items: &[sync_plan::SyncItemStat]| items.iter().map(|item| item.relative_path.clone()).collect::<HashSet<_>>();
    let (local, remote) = (names(local), names(remote));
    let mut filled = HashSet::new();
    for e in entries.iter().filter(|e| matches!(e.action, A::UploadNew | A::UploadNewer | A::DownloadNew | A::DownloadNewer)) {
        filled.extend(e.relative_path.match_indices('/').map(|(end, _)| &e.relative_path[..end]));
    }
    let folders = || entries.iter().filter(|e| e.entry_type == sync_plan::SyncEntryType::Directory && e.action == A::Identical && !filled.contains(e.relative_path.as_str())).map(|e| &e.relative_path);
    let only_in = |here: &HashSet<String>, there: &HashSet<String>| folders().filter(|name| here.contains(*name) && !there.contains(*name)).cloned().collect();
    (if mode == M::LocalToRemote { Vec::new() } else { only_in(&remote, &local) }, if mode == M::RemoteToLocal { Vec::new() } else { only_in(&local, &remote) })
}

fn files(count: usize) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

/// "3 files to upload (4.1 KB), 2 to delete, 1 left alone (newer on the other side), 40 the same"
fn plan_summary(t: &sync_plan::SyncPlanTotals, new_folders: usize, same: usize) -> String {
    let (up, down) = (t.upload_new_count + t.upload_newer_count, t.download_new_count + t.download_newer_count);
    let mut parts = Vec::new();
    if up > 0 {
        parts.push(format!("{} to upload ({})", files(up), cli::size(t.upload_new_bytes + t.upload_newer_bytes)));
    }
    if down > 0 {
        parts.push(format!("{} to download ({})", files(down), cli::size(t.download_new_bytes + t.download_newer_bytes)));
    }
    if new_folders > 0 {
        parts.push(format!("{new_folders} empty folder{} to create", if new_folders == 1 { "" } else { "s" }));
    }
    if t.delete_extraneous_count > 0 {
        parts.push(format!("{} to delete", t.delete_extraneous_count));
    }
    if parts.is_empty() {
        parts.push("Nothing to do".into());
    }
    if t.conflict_count > 0 {
        parts.push(format!("{} left alone (changed on the other side)", t.conflict_count));
    }
    if t.skipped_count > 0 {
        parts.push(format!("{} skipped", t.skipped_count));
    }
    if same > 0 {
        parts.push(format!("{same} the same"));
    }
    parts.join(", ")
}

fn cmd_sync(state: &Arc<AppState>, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    let (local_dir_buf, remote_dir_buf, mode_opt, delete_opt) =
        if let Some(spec) = opts.spec.clone() {
            // Syncing (and deleting) what the file says to leave alone would be worse than not syncing.
            if spec.ignore_globs.is_some_and(|globs| !globs.is_empty()) {
                return Err("ignore_globs in the sync config is not supported yet; nothing was synced. Remove it, or sync the folders one by one.".into());
            }
            if spec.conflict_policy.is_some() || spec.schedule.is_some() || spec.delta_sync.is_some_and(|delta| delta.enabled) {
                eprintln!("Note: conflict_policy, schedule and delta_sync in the sync config have no effect; conflicts are always left alone.");
            }
            (
                spec.local_path,
                spec.remote_path,
                spec.mode,
                spec.delete_extraneous,
            )
        } else {
            let l = opts
                .args
                .first()
                .ok_or("Usage: firesend sync ./site web:/var/www (or the other way round)")?
                .clone();
            let r = opts
                .args
                .get(1)
                .ok_or("Usage: firesend sync ./site web:/var/www (or the other way round)")?
                .clone();
            (l, r, None, None)
        };

    let local_path = whole_local_path(&local_dir_buf)?;
    let local_dir = &local_path.to_string_lossy().into_owned();
    let deletes = opts.delete || delete_opt.unwrap_or(false);
    // An empty variable in a script must not turn into the start folder of the server, least of all to delete there.
    if remote_dir_buf.is_empty() && (deletes || !opts.named) {
        return Err("The folder on the server is empty. Write it, like web:/var/www".into());
    }
    let remote_dir = &if remote_dir_buf.is_empty() { start_folder(state, profile_id)? } else { remote_dir_buf };
    start_pool(state, profile_id)?;
    let remote_dir = &from_login_folder(state, profile_id, remote_dir)?;

    if !local_path.exists() {
        // Fetching into a new folder is no mistake; sending one that is not there is.
        if !opts.mode.as_deref().or(mode_opt.as_deref()).is_some_and(|mode| mode.eq_ignore_ascii_case("pull")) {
            return Err(format!("There is no folder {}", local_path.display()));
        }
    }

    sync_plan::is_safe_sync_root(local_dir, false).map_err(|e| format!("Unsafe local root: {e}"))?;
    if remote_dir.split(['/', '\\']).any(|part| part == "..") {
        return Err("The server folder must not contain \"..\".".into());
    }

    let mode_str = opts.mode.as_deref().or(mode_opt.as_deref()).unwrap_or("push");
    let mode_enum = match mode_str.to_lowercase().as_str() {
        "pull" => sync_plan::SyncPlanMode::RemoteToLocal,
        "twoway" => sync_plan::SyncPlanMode::TwoWay,
        "push" => sync_plan::SyncPlanMode::LocalToRemote,
        other => return Err(format!("Invalid sync mode '{other}'. Supported: push, pull, twoway")),
    };

    let delete_extraneous = deletes;
    if delete_extraneous {
        // Sending and fetching works everywhere; a folder right below "/" is refused only where something is deleted.
        sync_plan::is_safe_sync_root(remote_dir, true).map_err(|e| format!("Unsafe remote root: {e}"))?;
        sync_plan::is_unsafe_root_for_deletion(local_dir, false)?;
        sync_plan::is_unsafe_root_for_deletion(remote_dir, true)?;
    }

    start_pool(state, profile_id)?;

    if !opts.json_mode {
        println!("Comparing {local_dir} with {remote_dir} on the server");
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    // Only a look at what would be fetched into a folder that is not there yet comes here without one.
    let local_items = if local_path.exists() { sync_plan::walk_local_sync(&local_path, &cancel_flag, None)? } else { Vec::new() };
    let (remote_root, remote_items) = sync_plan::scan_remote(
        state,
        profile_id,
        remote_dir,
        mode_enum,
        delete_extraneous,
        &cancel_flag,
        None,
    )?;

    let mut entries = sync_plan::plan_sync_entries(&local_items, &remote_items, mode_enum, delete_extraneous);
    let mut kept = 0;
    let rule = conflict_rule(state, profile_id, mode_enum == sync_plan::SyncPlanMode::LocalToRemote);
    if opts.copy && rule != "overwrite" {
        for e in entries.iter_mut().filter(|e| matches!(e.action, sync_plan::SyncPlanAction::UploadNewer | sync_plan::SyncPlanAction::DownloadNewer)) {
            e.action = sync_plan::SyncPlanAction::Skipped { reason: if rule == "skip" { KEPT } else { NOT_RENAMED }.into() };
            kept += usize::from(rule == "skip");
        }
    }
    let entries = entries;
    let (new_here, new_there) = empty_folders(&entries, &local_items, &remote_items, mode_enum);
    let left: Vec<String> = entries.iter().filter_map(left_alone).collect();
    let totals = sync_plan::compute_totals(&entries);
    let same = same_files(&entries);
    // Only now: a mistyped server folder must not leave an empty one here.
    if !opts.dry_run {
        std::fs::create_dir_all(&local_path).map_err(|err| format!("{}: {err}", local_path.display()))?;
    }
    let plan_id = format!("cli_sync_{}", Uuid::new_v4().simple());

    if opts.dry_run {
        if opts.json_mode {
            let v = serde_json::json!({
                "dry_run": true,
                "mode": mode_str,
                "local_dir": local_dir,
                "remote_dir": remote_dir,
                "totals": totals,
                "entries": entries,
                "new_folders": new_here.iter().chain(&new_there).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string(&v).unwrap());
        } else {
            const SHOWN: usize = 50;
            let planned: Vec<_> = entries.iter().filter_map(|e| plan_word(&e.action).map(|word| (word, e))).collect();
            for (word, e) in planned.iter().take(SHOWN) {
                println!("  {word:<9} {}", printable(&e.relative_path));
            }
            if planned.len() > SHOWN {
                println!("  … and {} more (--json lists all)", planned.len() - SHOWN);
            }
            println!("{}. Nothing was changed, this was only a look.", plan_summary(&totals, new_here.len() + new_there.len(), same));
        }
        return Ok(());
    }

    // Execute sync plan
    let stored_plan = Arc::new(sync_plan::StoredSyncPlan {
        plan_id: plan_id.clone(),
        profile_id: profile_id.to_string(),
        local_root: local_path.clone(),
        remote_root: remote_root.clone(),
        mode: mode_enum,
        delete_extraneous,
        entries: entries.clone(),
        totals: totals.clone(),
        created_at: Instant::now(),
        expires_at: Instant::now() + Duration::from_secs(3600),
        is_complete: true,
    });
    sync_plan::store_sync_plan(stored_plan);

    let selected_entry_ids: Vec<String> = entries
        .iter()
        .filter(|e| matches!(
            e.action,
            sync_plan::SyncPlanAction::UploadNew
                | sync_plan::SyncPlanAction::UploadNewer
                | sync_plan::SyncPlanAction::DownloadNew
                | sync_plan::SyncPlanAction::DownloadNewer
                | sync_plan::SyncPlanAction::DeleteExtraneous
        ))
        .map(|e| e.id.clone())
        .collect();

    let observer: Arc<dyn TransferObserver> = Arc::new(CliTransferObserver::new(opts.json_mode, true));
    let apply_input = sync_plan::SyncApplyInput {
        plan_id: plan_id.clone(),
        selected_entry_ids,
        options: Some(sync_plan::SyncApplyOptions {
            delete_extraneous: Some(delete_extraneous),
            confirm_deletes: Some(true),
        }),
    };

    // Rows that were there before (an app's paused transfers, say) are not this run's.
    let rows_before = app_db::last_transfer_row(&state.db_path)?;
    let start_time = Instant::now();
    let resp = tauri::async_runtime::block_on(async {
        sync_plan::sync_apply_core(Arc::clone(state), observer, apply_input).await
    })?;

    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "Sync apply failed".into()));
    }

    if let Some(ref data) = resp.data {
        if data.queued_transfers > 0 {
            let live = !opts.json_mode && io::stdout().is_terminal();
            let mut last_print = Instant::now();
            while state.active_transfer_count.load(Ordering::SeqCst) > 0
                || app_db::transfer_progress_summary(&state.db_path, profile_id, rows_before)?.waiting_count > 0 {
                if live && last_print.elapsed() >= Duration::from_millis(500) {
                    if let Ok(sum) = app_db::transfer_progress_summary(&state.db_path, profile_id, rows_before) {
                        live_line(&progress(sum.done_bytes, sum.total_bytes, sum.current_speed));
                    }
                    last_print = Instant::now();
                }
                thread::sleep(Duration::from_millis(10));
            }
            if live {
                clear_live_line();
            }
            // The window does this at its start; on a server there may be none.
            let _ = app_db::prune_history_operations(&state.db_path);
        }
    }

    let elapsed = start_time.elapsed().as_secs_f64().max(0.001);
    if let Some(data) = resp.data {
        let mut failures = app_db::unfinished_transfer_errors(&state.db_path, profile_id, rows_before)?;
        failures.extend(data.results.iter().filter(|r| r.status == "error").map(|r| {
            format!("{}: {}", r.relative_path, r.message.as_deref().unwrap_or("failed"))
        }));
        // After the files: most folders are there by then.
        for rel in &new_here {
            let made = rel.split('/').map(local_name_for_remote).collect::<Result<PathBuf, _>>().and_then(|below| std::fs::create_dir_all(local_path.join(below)).map_err(|err| err.to_string()));
            failures.extend(made.err().map(|err| format!("{rel}: {err}")));
        }
        let mut there: Vec<String> = new_there.iter().map(|rel| format!("{}/{rel}", remote_root.trim_end_matches('/'))).collect();
        if (!there.is_empty() || (opts.copy && data.queued_transfers == 0)) && !remote_is_folder(state, profile_id, &remote_root)? && mode_enum != sync_plan::SyncPlanMode::RemoteToLocal {
            there.extend(remote_root.match_indices('/').skip(1).map(|(end, _)| remote_root[..end].to_string()).chain([remote_root.clone()]));
        }
        if !there.is_empty() {
            let missing = make_remote_folders(state, profile_id, there)?;
            failures.extend(missing.into_iter().filter(|path| path.starts_with(&remote_root)).map(|path| format!("{path}: the server did not create this folder")));
        }
        // What the plan left out and what turned out different since.
        let mut left = left;
        left.extend(data.results.iter().filter(|r| matches!(r.status.as_str(), "stale" | "skipped")).map(|r| format!("{}: {}", r.relative_path, r.message.as_deref().unwrap_or("skipped"))));
        if opts.json_mode {
            let v = serde_json::json!({
                "status": if failures.is_empty() { "completed" } else { "completed_with_errors" },
                "elapsed_seconds": elapsed,
                "failed": failures,
                "queued_transfers": data.queued_transfers,
                "deleted_entries": data.deleted_entries,
                "stale_entries": data.stale_entries,
                "skipped_entries": data.skipped_entries,
                "left_alone": left,
                "kept_existing": kept,
            });
            println!("{}", serde_json::to_string(&v).unwrap());
        } else {
            let mut parts = vec![format!("{} copied", files(data.queued_transfers))];
            if !new_here.is_empty() || !new_there.is_empty() {
                parts.push(format!("{} empty folder(s) created", new_here.len() + new_there.len()));
            }
            if data.deleted_entries > 0 {
                parts.push(format!("{} deleted", data.deleted_entries));
            }
            if kept > 0 {
                parts.push(format!("{} left as they are on the {}, as this server is set", files(kept), if mode_enum == sync_plan::SyncPlanMode::LocalToRemote { "server" } else { "PC" }));
            }
            if same > 0 {
                parts.push(format!("{same} were the same"));
            }
            // How many of them arrived is not known when some did not.
            if failures.is_empty() {
                println!("Done in {}: {}.", cli::seconds(elapsed), parts.join(", "));
            }
            for name in left.iter().take(20) {
                println!("Left alone: {}", printable(name));
            }
            if left.len() > 20 {
                println!("… and {} more (--json lists all)", left.len() - 20);
            }
        }
        if !failures.is_empty() {
            if !opts.json_mode {
                for failure in &failures {
                    eprintln!("FAILED: {}", printable(failure));
                }
            }
            return Err(format!("{} item(s) could not be synced.", failures.len()));
        }
        // sync leaves such files alone by design; who copies a folder expects all of it.
        if opts.copy && !left.is_empty() {
            return Err(format!("Not everything was copied: {} left alone.", files(left.len())));
        }
    }

    Ok(())
}

fn cmd_mount(state: &AppState, opts: &CliOptions, profile_id: &str) -> Result<(), String> {
    if other_server(state, profile_id)?.is_some() {
        return Err(remote::app::ONLY_SFTP.into());
    }
    let remote = opts
        .args
        .first()
        .ok_or("Usage: firesend mount web:/folder <folder here>")?
        .clone();
    let local = opts
        .args
        .get(1)
        .ok_or("Usage: firesend mount web:/folder <folder here>")?
        .clone();

    let local_path = PathBuf::from(&local);
    let mount_info = firesend_desktop::cfapi_mount::CfapiMountManager::mount_remote_sync_root(
        profile_id,
        &remote,
        &local_path,
    )?;

    if opts.json_mode {
        println!("{}", serde_json::to_string(&mount_info).unwrap());
    } else {
        println!(
            "Successfully mounted remote '{}' (profile '{}') to '{}'",
            mount_info.remote_path, mount_info.profile_id, mount_info.local_mount_path.display()
        );
        println!("Windows Cloud Files placeholder root is now active.");
    }
    Ok(())
}

fn cmd_mcp(db_path: &Path, opts: &CliOptions) -> Result<(), String> {
    use firesend_desktop::mcp::security;
    let sub = opts.args.first().map(|s| s.as_str()).unwrap_or("");
    if sub == "install" {
        let target = opts.args.get(1).map(|s| s.as_str()).unwrap_or("all");
        let res = firesend_desktop::mcp::install_mcp_into_clients(target)?;
        if res["config_paths"].as_array().is_none_or(Vec::is_empty) {
            return Err("None of these apps was found: Claude Desktop, Cursor, Windsurf, VS Code, Copilot, Antigravity. Nothing was changed.".into());
        }
        if opts.json_mode || !io::stdout().is_terminal() {
            println!("{}", serde_json::to_string(&res).unwrap_or_default());
        } else {
            println!("Done. Restart the app, then ask your assistant to list your servers.");
        }
        return Ok(());
    }
    // A person who only typed `firesend mcp` would look at a program that waits for JSON.
    if sub.is_empty() && !opts.stdio && opts.http.is_none() && cli::is_interactive() {
        print!("{}", cli::help(Some("mcp")).unwrap_or_default());
        return Ok(());
    }

    if sub == "access" {
        app_db::init(db_path)?;
        let mut policy = security::get_global_policy(db_path)?;
        match opts.args.get(1).map(String::as_str) {
            None => {}
            // An assistant with a terminal of its own must not give itself more.
            Some("read-write") if policy.read_only && !cli::is_interactive() => {
                return Err("Turning read-only off needs a person at a terminal, or the FireSend app.".into());
            }
            Some(word @ ("read-only" | "read-write")) => {
                policy.read_only = word == "read-only";
                security::set_global_policy(db_path, &policy)?;
            }
            Some(other) => return Err(format!("Unknown access '{other}'. Use read-only or read-write.")),
        }
        let word = if policy.read_only { "read-only" } else { "read-write" };
        if opts.json_mode {
            println!("{}", serde_json::json!({ "access": word }));
        } else {
            println!("Assistants: {word}{}", if policy.read_only { ", on all servers and this computer" } else { ", within the access of each server" });
        }
        return Ok(());
    }

    if let Some(ref bind_addr) = opts.http {
        let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
        rt.block_on(firesend_desktop::mcp::run_cli_http_server(db_path.to_path_buf(), bind_addr))?;
        return Ok(());
    }

    // Stdio router: locks stdout and connects to Desktop GUI named pipe if open, or headless fallback
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(firesend_desktop::mcp::run_cli_stdio_router(db_path.to_path_buf(), opts.db.is_some()))?;
    Ok(())
}

/// Words and options a command would read and then not keep to: `remove My server` must not remove "My".
fn check_use(command: &str, opts: &CliOptions) -> Result<(), String> {
    let most = match command {
        "servers" | "status" => 0,
        "ls" | "rm" | "watch" | "login" | "remove" | "import-ssh-config" => 1,
        "relay" => 4,
        _ => 2,
    };
    if opts.args.len() > most {
        let one = if matches!(command, "put" | "get") { " It takes one file or one folder at a time." } else { "" };
        return Err(format!("These are too many words for {command}.{one} A name with spaces needs quotes. See: firesend help {command}"));
    }
    if opts.dry_run && !matches!(command, "sync" | "put" | "get") {
        return Err(format!("{command} cannot only show what it would do (--dry-run). Nothing was done."));
    }
    if opts.delete && command != "sync" {
        return Err("--delete belongs to sync. Nothing was done.".into());
    }
    if opts.protocol.is_some() && opts.host.is_none() && command != "add" {
        return Err("--protocol goes with --host or with add. A saved server knows its kind. Nothing was done.".into());
    }
    Ok(())
}

fn main() {
    firesend_desktop::share_memory_pools();
    let mut opts = match parse_cli_args() {
        Ok(o) => o,
        Err(err) => {
            eprintln!("Error: {err}\nSee: firesend help");
            std::process::exit(1);
        }
    };
    // `firesend`, `firesend help put`, `firesend put --help`
    if opts.subcommand.is_empty() && !opts.help && std::env::args().len() > 1 {
        // An empty variable in a script is no question for help.
        eprintln!("Error: the command is missing\nSee: firesend help");
        std::process::exit(1);
    }
    if opts.help || matches!(opts.subcommand.as_str(), "" | "help") {
        let asked = if opts.subcommand == "help" { opts.args.first() } else { Some(&opts.subcommand).filter(|name| !name.is_empty()) };
        match cli::help(asked.map(String::as_str)) {
            Some(text) => print!("{text}"),
            None => {
                eprintln!("There is no help for '{}'. See: firesend help", asked.map_or("", String::as_str));
                std::process::exit(1);
            }
        }
        return;
    }

    let db_path = resolve_db_path(opts.db.as_deref());
    // For the uninstaller: the passwords in the system's store and the rows of a database, the one proxy password of this
    // user, or the entries in the settings of AI apps that start the copy in a folder. Commands of their own, because
    // versions that do not know one refuse it; a word after `forget-everything` they would not notice.
    if opts.subcommand.starts_with("forget-") {
        // `--dry-run` or `--profile` would be read and then not kept to.
        let known = 1 + opts.args.len() + if opts.db.is_some() && opts.subcommand == "forget-everything" { 2 } else { 0 };
        let done = match (opts.subcommand.as_str(), &opts.args[..]) {
            _ if std::env::args().len() - 1 != known || std::env::args().any(|arg| arg.starts_with("--db=")) => Err("This command takes no other options.".into()),
            ("forget-everything", []) if db_path.exists() => app_db::init(&db_path).and_then(|_| ssh::factory_reset(&db_path)),
            ("forget-everything", []) => Ok(()),
            ("forget-proxy", []) => ssh::set_proxy_password(""),
            ("forget-assistants", [folder]) => firesend_desktop::mcp::remove_mcp_from_clients(Path::new(folder)),
            _ => Err("Usage: firesend forget-everything [--db <file>] | forget-proxy | forget-assistants <folder>".into()),
        };
        if let Err(err) = done {
            eprintln!("{err}");
            std::process::exit(1);
        }
        return;
    }
    if opts.subcommand == "mcp" {
        if let Err(err) = check_use("mcp", &opts).and_then(|()| cmd_mcp(&db_path, &opts)) {
            eprintln!("MCP Error: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Before the database: a mistyped command must not make one.
    let command = cli::find(&opts.subcommand).map_or("", |command| command.names[0]);
    let checked = if command.is_empty() {
        let meant = cli::closest(&opts.subcommand).map(|name| format!(" Did you mean {name}?")).unwrap_or_default();
        Err(format!("There is no command '{}'.{meant} See: firesend help", opts.subcommand))
    } else {
        check_use(command, &opts)
    };
    if let Err(err) = checked {
        eprintln!("Command failed: {err}");
        std::process::exit(1);
    }

    let state = match init_cli_state(db_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
    };

    firesend_desktop::ssh::COMMAND_LINE.store(true, Ordering::Relaxed);
    firesend_desktop::HIDE_NOTES.store(std::env::var_os("FIRESEND_VERBOSE").is_none(), Ordering::Relaxed);

    let res = (|| match command {
        "add" => cmd_add(&state, &opts),
        "login" => cmd_login(&state, &opts),
        "remove" => cmd_remove(&state, &opts),
        "status" => cmd_status(&state, &opts),
        "servers" => cmd_profiles(&state, &opts),
        "import-ssh-config" => cmd_import_ssh_config(&state, &opts),
        "relay" => cmd_relay(&state, &opts),
        _ => {
            if let ("sync", Some(path)) = (command, &opts.config) {
                let spec = sync_config::DeclarativeSyncSpec::load_from_path(path)?;
                // The connection the file names, unless the command line names one.
                if opts.profile.is_none() && opts.host.is_none() {
                    opts.profile.clone_from(&spec.profile);
                }
                opts.spec = Some(spec);
            }
            take_server(&state, &mut opts)?;
            let id = resolve_profile(&state, &opts)?;
            match command {
                "ls" => cmd_ls(&state, &opts, &id),
                "get" => cmd_get(&state, &opts, &id),
                "put" => cmd_put(&state, &opts, &id),
                "rm" => cmd_rm(&state, &opts, &id),
                "watch" => cmd_watch(&state, &opts, &id),
                "sync" => cmd_sync(&state, &opts, &id),
                _ => cmd_mount(&state, &opts, &id),
            }
        }
    })();

    // An ad-hoc login is for this run only (a killed run's profile is removed at the next start; its transfers keep
    // the id).
    for id in ADHOC_PROFILES.lock().unwrap().drain(..) {
        if let Err(err) = app_db::delete_profile(&state.db_path, &id) {
            eprintln!("Warning: could not remove ad-hoc profile {id}: {err}");
        }
    }

    if let Err(err) = res {
        // An unknown certificate is a question for the page; here it is a text.
        let err = match err.find("{\"code\":\"HOST_KEY_UNKNOWN\"").and_then(|at| serde_json::from_str::<serde_json::Value>(&err[at..]).ok()) {
            Some(asked) => format!(
                "HOST_KEY_UNKNOWN: no authority vouches for the certificate of {}, and it is not trusted yet. It shows {}. Check this fingerprint with the server's admin, then trust it in the app, or run in a terminal with --accept-new.",
                asked["host"].as_str().unwrap_or_default(),
                asked["receivedFingerprint"].as_str().unwrap_or_default(),
            ),
            None => err,
        };
        // A HOST_KEY_MISMATCH payload prints as the plain text it always was (D1).
        let mut err = firesend_desktop::host_key_policy::plain_error(err);
        if err.contains("No password or key is given") {
            err += &match &opts.profile {
                Some(name) if command != "add" => format!(" Save the password once: firesend login {name}"),
                _ => " Give it with --password or --key.".into(),
            };
        }
        eprintln!("Command failed: {}", err.replace("[SFTP(2)] no such file", "there is no such file or folder on the server").replace("[SFTP(3)] permission denied", "the server does not allow it"));
        std::process::exit(1);
    }
}
