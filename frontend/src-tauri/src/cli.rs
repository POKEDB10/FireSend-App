//! What the command line says and asks: the help of each command, questions at the terminal, `server:path`.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crate::app_db;
use crate::models::{ProfileInput, ProfileRecord, TransferSettings};

pub struct Command {
    /// The first one is the name, the others work too.
    pub names: &'static [&'static str],
    pub usage: &'static str,
    pub what: &'static str,
    pub more: &'static str,
}

const fn command(names: &'static [&'static str], usage: &'static str, what: &'static str, more: &'static str) -> Command {
    Command { names, usage, what, more }
}

pub const COMMANDS: &[Command] = &[
    command(&["add"], "add [name] user@server[:port]", "Save a server. Asks for the password and tests it", "\
  firesend add mia@example.com
  firesend add web mia@example.com
  firesend add web mia@example.com:2022 --key ~/.ssh/id_ed25519
  firesend add shop ftps://mia@ftp.example.com                    also: ftp, s3
  firesend add cloud https://mia@cloud.example.com/dav            WebDAV

It shows the server's fingerprint first and asks if you trust it. The password goes into the password
store of your system, never into a file. Leave it empty to sign in with your SSH key.
From a script nothing can be asked: the server is saved, and `firesend login` finishes it later."),
    command(&["login"], "login <server>", "Type the password of a saved server again", "\
  firesend login web
  firesend login web --key ~/.ssh/id_ed25519"),
    command(&["servers", "profiles", "list"], "servers", "Your saved servers", "\
  firesend servers
  firesend servers --json"),
    command(&["remove"], "remove <server>", "Forget a saved server and its password", "\
  firesend remove web

Nothing is deleted on the server itself."),
    command(&["import-ssh-config"], "import-ssh-config [file]", "Save the servers of your SSH config", "\
  firesend import-ssh-config

Reads ~/.ssh/config unless you name another file. Servers you already have are left as they are."),
    command(&["ls"], "ls [server:][folder]", "Look at a folder on the server", "\
  firesend ls web:
  firesend ls web:/var/www"),
    command(&["put", "upload"], "put <file or folder> [server:][path]", "Upload a file or a folder", "\
  firesend put site.zip web:
  firesend put site.zip web:/var/www/
  firesend put ./site web:/var/www/

A path that ends in / is a folder: the file goes into it under its own name.
Without a path it goes into the start folder of the server."),
    command(&["get", "download"], "get [server:]<path> [here]", "Download a file or a folder", "\
  firesend get web:/var/www/site.zip
  firesend get web:/var/www ./backup"),
    command(&["sync"], "sync <from> <to>", "Send or fetch only what is new or newer", "\
  firesend sync ./site web:/var/www              to the server
  firesend sync web:/var/www ./site              from the server
  firesend sync ./site web:/var/www --dry-run    only show what would happen (-n)

  --delete          also delete what the source does not have
  --mode twoway     both directions
  --config <file>   take everything from a file (YAML or JSON)

A file that is newer on the other side is left alone and named."),
    command(&["rm"], "rm [server:]<path>", "Delete a file or a folder on the server", "\
  firesend rm web:/var/www/old

Asks first; -y does not ask, and a script is never asked. A server has no recycle bin."),
    command(&["relay"], "relay <server:file> <server:file>", "Copy a file from one server to another", "\
  firesend relay web:/data.tar backup:/data.tar"),
    command(&["watch"], "watch [server:]<folder>", "Show changes in a server folder until Ctrl+C", "\
  firesend watch web:/var/log"),
    command(&["mcp"], "mcp <install|access>", "AI assistants: set them up, or limit them", "\
  firesend mcp install cursor         also: claude, windsurf, vscode, copilot, antigravity
  firesend mcp access                 what assistants may do
  firesend mcp access read-only       they may look, and nothing else
  firesend mcp access read-write      take that back (only by hand, not from a script)

Your assistant starts these itself:
  firesend mcp --stdio
  firesend mcp --http [address]       on this PC only, default 127.0.0.1:41920. Needs a token from the variable
                                      FIRESEND_MCP_TOKEN or the file named in FIRESEND_MCP_TOKEN_FILE;
                                      without one it makes a token and shows it."),
    command(&["status"], "status", "Version, saved servers, where your data is", "\
  firesend status"),
    command(&["mount"], "mount [server:]<folder> <folder here>", "Not ready yet: no files appear in it", ""),
];

const OPTIONS: &str = "\
Options for every command:
  --json               Answer as JSON, for scripts
  -y, --yes            Do not ask before deleting
  -h, --help           Help for a command
  -v, --version        Version
  --db <file>          Use another FireSend database

Another way to name the server:
  --profile <name>     A saved server. Paths are then written without `server:`
  --host <address>     A server that is not saved, with --user, --port (-p) and --password or --key (-i)
  --protocol <kind>    Not SFTP: ftp, ftps, ftps-implicit, webdav, webdav-http, s3, s3-http (with add or --host)
  --password <text>    Others on this PC can see it in the list of running programs. Better: firesend add

Something goes wrong: FIRESEND_VERBOSE=1 as an environment variable shows technical notes.

Fingerprints:
  --hostkey <SHA256:…> Go on only if the server shows exactly this one
  --accept-new         Trust a server that is new, without being asked. Not from a script
";

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.names.contains(&name))
}

/// Without a topic the overview; "options", "all" or a command. `None`: there is no such topic.
pub fn help(topic: Option<&str>) -> Option<String> {
    Some(match topic {
        None => overview(),
        Some("options") => OPTIONS.into(),
        Some("all") => {
            let each = COMMANDS.iter().map(command_help).collect::<Vec<_>>().join("\n");
            format!("{}\n{each}\n{OPTIONS}", overview())
        }
        Some(name) => command_help(find(name)?),
    })
}

fn overview() -> String {
    let mut text = String::from("FireSend copies files to and from your servers.\n\nStart with these:\n  \
        firesend add web mia@example.com        save your server as \"web\"\n  \
        firesend put site.zip web:/var/www/     upload\n  \
        firesend get web:/var/www/site.zip      download\n\nCommands:\n");
    for command in COMMANDS.iter().filter(|command| command.names[0] != "mount") {
        text.push_str(&format!("  {:<38}{}\n", command.usage, command.what));
    }
    text.push_str("\nWith only one server saved you can leave out `web:`.\nMore: firesend help put, firesend help options\n");
    text
}

fn command_help(command: &Command) -> String {
    let mut text = format!("firesend {}\n{}.\n", command.usage, command.what);
    if command.names.len() > 1 {
        text.push_str(&format!("The same: {}\n", command.names[1..].join(", ")));
    }
    if !command.more.is_empty() {
        text.push_str(&format!("\n  {}\n", command.more));
    }
    text
}

/// The command a mistyped one may have meant.
pub fn closest(typed: &str) -> Option<&'static str> {
    let other = |word| match word {
        "delete" | "del" | "remove-file" => Some("rm"),
        "connect" | "new" | "create" | "save" => Some("add"),
        "dir" => Some("ls"),
        "copy" | "cp" | "send" | "push" => Some("put"),
        "pull" | "fetch" => Some("get"),
        "forget" => Some("remove"),
        _ => None,
    };
    let names = || COMMANDS.iter().flat_map(|command| command.names.iter().copied());
    let typed = typed.to_ascii_lowercase();
    other(typed.as_str()).or_else(|| names().map(|name| (distance(&typed, name), name)).filter(|(d, name)| *d <= 2 && *d < name.len()).min().map(|(_, name)| name))
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let here = (before + usize::from(x != *y)).min(row[j] + 1).min(row[j + 1] + 1);
            before = std::mem::replace(&mut row[j + 1], here);
        }
    }
    row[b.len()]
}

// ── server:path ──────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub enum Place {
    /// `web:/var/www`: name or id of a saved server, and the path.
    Saved(String, String),
    /// `mia@example.com:/var/www`: a server that is not saved.
    Direct { user: String, host: String, path: String },
    /// No server in it.
    Path(String),
}

/// `here`: the argument may also be a path on this PC, so a name nobody saved is no mistake.
pub fn place(typed: &str, saved: &[ProfileRecord], here: bool) -> Result<Place, String> {
    // Where a path on this PC may stand, `c:` is a drive.
    let drive = |name: &str| cfg!(windows) && here && name.len() == 1;
    let names = || saved.iter().flat_map(|p| [&p.name, &p.id]).filter(|name| !name.is_empty() && !drive(name));
    // The longest first: an unnamed connection is called by its address, which may hold a colon itself.
    let before_colon = |name: &&String| typed.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name)) && typed[name.len()..].starts_with(':');
    if let Some(name) = names().filter(before_colon).max_by_key(|name| name.len()) {
        return Ok(Place::Saved(name.clone(), typed[name.len() + 1..].to_string()));
    }
    let (before, path) = if let (Some(at), Some(end)) = (typed.find("@["), typed.find("]:")) {
        if at < end { typed.split_at(end + 1) } else { (typed, "") }
    } else {
        typed.find(':').map_or((typed, ""), |at| typed.split_at(at))
    };
    let Some(path) = path.strip_prefix(':').filter(|_| !before.is_empty() && !before.contains(['/', '\\'])) else {
        return Ok(Place::Path(typed.to_string()));
    };
    if let Some((user, host)) = before.rsplit_once('@').filter(|(user, host)| !user.is_empty() && !host.is_empty()) {
        let first = path.split('/').next().unwrap_or_default();
        if first.contains(':') || (!first.is_empty() && first.chars().all(|c| c.is_ascii_digit())) {
            return Err(format!("It is not clear where the server ends in \"{typed}\". A port goes in front of it: -p 2022. An IPv6 address \
                needs brackets: mia@[2001:db8::1]:/folder. For a file with such a name write ./ before it."));
        }
        return Ok(Place::Direct { user: user.into(), host: host.trim_matches(['[', ']']).into(), path: path.into() });
    }
    if here {
        return Ok(Place::Path(typed.to_string()));
    }
    Err(format!("There is no saved server \"{before}\". {}", saved_names(saved)))
}

pub fn saved_names(saved: &[ProfileRecord]) -> String {
    if saved.is_empty() {
        return "Save one first: firesend add user@example.com".into();
    }
    let names: Vec<_> = saved.iter().take(20).map(|p| p.name.as_str()).collect();
    format!("Saved: {}{}", names.join(", "), if saved.len() > 20 { ", … (firesend servers)" } else { "" })
}

/// "mia@example.com", "mia@[2001:db8::1]:2022"
pub fn shown(user: &str, host: &str, port: i64) -> String {
    let host = if host.contains(':') { format!("[{host}]") } else { host.into() };
    if port == 22 { format!("{user}@{host}") } else { format!("{user}@{host}:{port}") }
}

const COLON_IN_USER: &str = "A user name has no colon in it. If that was a password: leave it out, it is asked for.";

/// `[user@]host[:port]`, also as an `sftp://` or `ssh://` address.
pub fn address(typed: &str) -> Result<(Option<String>, String, Option<u16>), String> {
    // What stands before the @ may hold a password.
    if typed.rsplit_once('@').is_some_and(|(user, _)| user.trim_start_matches("sftp://").trim_start_matches("ssh://").contains(':')) {
        return Err(COLON_IN_USER.into());
    }
    let wrong = || format!("\"{typed}\" is not a server. Write it like mia@example.com or mia@example.com:2022");
    let bare = typed.strip_prefix("sftp://").or_else(|| typed.strip_prefix("ssh://")).unwrap_or(typed).trim_end_matches('/');
    let (user, rest) = bare.rsplit_once('@').map_or((None, bare), |(user, rest)| (Some(user.to_string()), rest));
    let (host, port) = match rest.strip_prefix('[').and_then(|v6| v6.split_once(']')) {
        Some((host, "")) => (host, None),
        Some((host, port)) => (host, Some(port.strip_prefix(':').ok_or_else(wrong)?)),
        // Two colons without brackets: an IPv6 address.
        None if rest.matches(':').count() > 1 => (rest, None),
        None => rest.split_once(':').map_or((rest, None), |(host, port)| (host, Some(port))),
    };
    let port = port.map(|port| port.parse::<u16>().ok().filter(|port| *port != 0).ok_or_else(wrong)).transpose()?;
    if host.is_empty() || host.contains(['/', '\\', ' ']) || user.as_deref() == Some("") {
        return Err(wrong());
    }
    Ok((user, host.to_string(), port))
}

/// The kind of server, the server and the folder of an address that is not SFTP, such as `https://mia@example.com/dav`.
pub fn other_address(typed: &str) -> Option<(&'static str, &str, String)> {
    let (scheme, rest) = typed.split_once("://")?;
    let kind = match scheme.to_ascii_lowercase().as_str() {
        "ftp" => "ftp",
        "ftps" => "ftps",
        "s3" => "s3",
        "https" | "davs" | "webdavs" => "webdav",
        "http" | "dav" | "webdav" => "webdav-http",
        _ => return None,
    };
    let (server, folder) = rest.split_once('/').unwrap_or((rest, ""));
    Some((kind, server, format!("/{}", crate::remote::decode(folder.trim_end_matches('/')))))
}

/// What a server is called when nobody says: "example" for www.example.com, an IP address as it is.
pub fn name_for(host: &str) -> String {
    if host.contains(':') || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return host.replace(':', "-").trim_matches('-').to_string();
    }
    let parts: Vec<_> = host.split('.').filter(|part| *part != "www").collect();
    parts.get(parts.len().saturating_sub(2)).unwrap_or(&host).to_string()
}

/// A name as it has to be typed.
pub fn quoted(name: &str) -> String {
    if name.contains(' ') { format!("\"{name}\"") } else { name.into() }
}

/// A server to save, from the command line or an assistant. Refuses a name in use or one that `name:path` cannot hold.
pub fn new_server(db_path: &Path, name: &str, user: &str, host: &str, port: u16, commands: bool, protocol: &str) -> Result<ProfileInput, String> {
    let name = name.trim();
    // An assistant's answer puts the name into a command that a person copies into a terminal.
    if name.is_empty() || name.len() > 100 || name.starts_with('-') || !name.chars().all(|c| c.is_alphanumeric() || " -_.".contains(c)) {
        return Err(format!("\"{}\" cannot be the name of a server. Use letters, digits, spaces and - _ .", name.escape_debug()));
    }
    if name.len() == 1 {
        return Err(format!("\"{name}\" is too short for a name: {name}: is a drive on Windows."));
    }
    if user.contains(':') || host.contains('@') {
        return Err(COLON_IN_USER.into());
    }
    if let Some(known) = app_db::list_profiles(db_path)?.iter().find(|p| p.name.eq_ignore_ascii_case(name)) {
        // Without its address: an assistant may ask about a server that is hidden from it.
        return Err(format!("\"{}\" is already saved. Choose another name.", known.name));
    }
    let target = crate::ssh::sanitize_connection_target(host, port.into(), user)?;
    Ok(ProfileInput {
        name: name.into(),
        host: target.host,
        port: target.port,
        username: target.username,
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: commands,
        protocol: Some(Some(protocol.into())),
        ..Default::default()
    })
}

/// A saved server as input for a login that changes nothing else about it.
pub fn as_input(p: &ProfileRecord) -> ProfileInput {
    ProfileInput {
        id: Some(p.id.clone()),
        name: p.name.clone(),
        host: p.host.clone(),
        port: p.port,
        username: p.username.clone(),
        auth_kind: p.auth_kind.clone(),
        default_remote_path: p.default_remote_path.clone(),
        allow_remote_exec: p.allow_remote_exec,
        transfer_settings: TransferSettings { sent_keys: Some(Vec::new()), ..Default::default() },
        ..Default::default()
    }
}

// ── Questions ────────────────────────────────────────────────────────────────

/// A person at a console, not a script: only then anything is asked.
pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Asks at the terminal. Questions go to standard error, because standard output belongs to the answer.
pub fn ask(question: &str) -> Result<String, String> {
    eprint!("{question}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) => Err("Cancelled.".into()),
        Ok(_) => Ok(line.trim_end_matches(['\r', '\n']).to_string()),
        Err(err) => Err(format!("The answer could not be read: {err}")),
    }
}

pub fn yes(question: &str) -> Result<bool, String> {
    Ok(matches!(ask(&format!("{question} [y/N] "))?.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Like `ask`, but what is typed does not show. Where that cannot be done nothing is asked.
pub fn ask_hidden(question: &str) -> Result<String, String> {
    let _hidden = hide_typing().ok_or("This terminal cannot hide a password while you type it. Use PowerShell, or another terminal.")?;
    let answer = ask(question);
    // The Windows console shows the Enter by itself.
    if cfg!(unix) {
        std::eprintln!();
    }
    answer
}

/// Runs its closure when it goes out of scope.
struct Restore<F: FnMut()>(F);
impl<F: FnMut()> Drop for Restore<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

// shortcut: Ctrl+C at the question leaves the echo off; PowerShell, cmd, bash, zsh and fish turn it on again themselves.
#[cfg(windows)]
fn hide_typing() -> Option<impl Drop> {
    use std::os::windows::io::AsRawHandle;
    const ENABLE_ECHO_INPUT: u32 = 0x4;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut core::ffi::c_void, mode: u32) -> i32;
    }
    let handle = io::stdin().as_raw_handle().cast();
    let mut mode = 0;
    // SAFETY: the handle is this process's standard input, which stays open; `mode` outlives the call.
    let done = unsafe { GetConsoleMode(handle, &mut mode) != 0 && SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) != 0 };
    // SAFETY: as above.
    done.then(|| Restore(move || { unsafe { SetConsoleMode(handle, mode) }; }))
}

#[cfg(unix)]
fn hide_typing() -> Option<impl Drop> {
    // SAFETY: termios is plain data that tcgetattr fills in; standard input stays open.
    let mut before: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut before) } != 0 {
        return None;
    }
    let mut quiet = before;
    quiet.c_lflag &= !libc::ECHO;
    // SAFETY: `quiet` is a complete copy of the terminal's own settings.
    let done = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &quiet) == 0 };
    // SAFETY: puts back what tcgetattr gave.
    done.then(|| Restore(move || { unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &before) }; }))
}

// ── Numbers and times ────────────────────────────────────────────────────────

/// 1000-based, like the app: "4.1 KB", "30 MB".
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 999.5 {
            return if unit == "B" || value >= 99.95 { format!("{value:.0} {unit}") } else { format!("{value:.1} {unit}") };
        }
        value /= 1000.0;
    }
    format!("{value:.1} TB")
}

pub fn seconds(secs: f64) -> String {
    match secs {
        s if s < 60.0 => format!("{s:.1} s"),
        s if s < 3600.0 => format!("{} min {} s", s as u64 / 60, s as u64 % 60),
        s => format!("{} h {} min", s as u64 / 3600, s as u64 % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(names: &[&str]) -> Vec<ProfileRecord> {
        let db = crate::test_dir::tempdir().unwrap();
        let db = db.path().join("cli-names.sqlite");
        app_db::init(&db).unwrap();
        names.iter().enumerate().map(|(i, name)| {
            let input = ProfileInput { id: Some(format!("cli-id-{i}")), name: (*name).into(), host: "h".into(), port: 22, username: "u".into(), auth_kind: "password".into(), default_remote_path: "/".into(), ..Default::default() };
            app_db::save_profile(&db, &input).unwrap()
        }).collect()
    }

    #[test]
    fn a_place_names_its_server() {
        let all = saved(&["web", "My server", "mia@10.0.0.1:22"]);
        let is = |typed: &str, here| place(typed, &all, here);
        let on = |name: &str, path: &str| Ok(Place::Saved(name.into(), path.into()));
        let path = |path: &str| Ok(Place::Path(path.into()));
        assert_eq!(is("web:/var/www", false), on("web", "/var/www"));
        assert_eq!(is("WEB:", false), on("web", ""));
        assert_eq!(is("My server:a b.txt", false), on("My server", "a b.txt"));
        assert_eq!(is("mia@10.0.0.1:22:/x", false), on("mia@10.0.0.1:22", "/x"));
        assert_eq!(is("cli-id-1:/x", false), on("cli-id-1", "/x"));
        // Without the colon it is a file: `put a.txt web` always was.
        assert_eq!(is("web", false), path("web"));
        assert_eq!(is("/a:b", false), path("/a:b"));
        assert_eq!(is("./a:b", false), path("./a:b"));
        assert_eq!(is("C:\\site", true), path("C:\\site"));
        assert_eq!(is("C:site", true), path("C:site"));
        let direct = |user: &str, host: &str, path: &str| Ok(Place::Direct { user: user.into(), host: host.into(), path: path.into() });
        assert_eq!(is("mia@example.com:/x:y", false), direct("mia", "example.com", "/x:y"));
        assert_eq!(is("mia@[::1]:/x", false), direct("mia", "::1", "/x"));
        let c = saved(&["c"]);
        assert_eq!(place("c:/x", &c, true), if cfg!(windows) { path("c:/x") } else { on("c", "/x") }, "a drive");
        assert_eq!(place("c:/x", &c, false), on("c", "/x"));
        for typed in ["mia@2001:db8::1:/x", "mia@example.com:2022:/x", "mia@example.com:2022", "mia@fe80::1"] {
            assert!(is(typed, false).unwrap_err().contains("not clear where the server ends"), "{typed}");
        }
        // A typo must not become a file name on whichever server is saved.
        assert!(is("wbe:/var", false).unwrap_err().contains("no saved server \"wbe\". Saved: web, My server"));
        assert!(place("web:/x", &[], false).unwrap_err().contains("firesend add"));
    }

    #[test]
    fn an_address_is_read_as_people_write_it() {
        let ok = |typed: &str| address(typed).unwrap();
        assert_eq!(ok("mia@example.com"), (Some("mia".into()), "example.com".into(), None));
        assert_eq!(ok("mia@example.com:2022"), (Some("mia".into()), "example.com".into(), Some(2022)));
        assert_eq!(ok("sftp://mia@example.com:2022/"), (Some("mia".into()), "example.com".into(), Some(2022)));
        assert_eq!(ok("example.com"), (None, "example.com".into(), None));
        // Game panels use names like this one.
        assert_eq!(ok("mia.ab12@panel.example.com:2022"), (Some("mia.ab12".into()), "panel.example.com".into(), Some(2022)));
        assert_eq!(ok("mia@[fe80::1]:22"), (Some("mia".into()), "fe80::1".into(), Some(22)));
        assert_eq!(ok("mia@fe80::1"), (Some("mia".into()), "fe80::1".into(), None));
        for typed in ["", "@example.com", "mia@", "mia@example.com:0", "mia@example.com:99999", "mia@example.com:22o", "mia@example.com/var"] {
            assert!(address(typed).is_err(), "{typed}");
        }
        for typed in ["mia:secret@example.com", "sftp://mia:secret@example.com", "mia:sec@ret@example.com:99999"] {
            let err = address(typed).unwrap_err();
            assert!(err.contains("leave it out") && !err.contains("sec"), "{err}");
        }
        assert_eq!(other_address("ftps://mia@example.com:2121/"), Some(("ftps", "mia@example.com:2121", "/".into())));
        assert_eq!(other_address("HTTPS://mia@example.com/dav/my%20files/"), Some(("webdav", "mia@example.com", "/dav/my files".into())));
        assert_eq!((other_address("sftp://mia@example.com"), other_address("mia@example.com")), (None, None));
        assert_eq!(shown("mia", "2001:db8::1", 2022), "mia@[2001:db8::1]:2022");
        assert_eq!(shown("mia", "example.com", 22), "mia@example.com");
        for (host, name) in [("www.example.com", "example"), ("example.com", "example"), ("localhost", "localhost"), ("10.0.0.1", "10.0.0.1"), ("fe80::1", "fe80--1")] {
            assert_eq!(name_for(host), name);
        }
    }

    #[test]
    fn a_new_server_gets_a_name_that_can_be_typed_and_is_free() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("cli-new.sqlite");
        app_db::init(&db).unwrap();
        let new = |name: &str| new_server(&db, name, "mia", "example.com", 22, false, "sftp");
        for name in ["", " ", "c", "-n", "a:b", "a/b", "x; rm -rf ~", "$(x)", "a`b", "a\"b", "a\nb"] {
            assert!(new(name).is_err(), "{name:?}");
        }
        assert!(new("Büro 2").is_ok());
        app_db::save_profile(&db, &new("web").unwrap()).unwrap();
        assert!(new("WEB").unwrap_err().contains("already saved"));
        for (user, host) in [("mia:secret", "example.com"), ("mia", "mia:secret@example.com")] {
            assert!(!new_server(&db, "b2", user, host, 22, false, "sftp").unwrap_err().contains("secret"));
        }
    }

    #[test]
    fn help_is_short_and_every_command_has_its_own() {
        let first = help(None).unwrap();
        assert!(first.lines().count() <= 30 && first.lines().all(|line| line.chars().count() <= 100), "{first}");
        for command in COMMANDS {
            let own = help(Some(command.names[0])).unwrap();
            assert!(own.starts_with(&format!("firesend {}", command.names[0])) && own.lines().count() <= 25, "{own}");
            assert!(command.names[0] == "mount" || first.contains(command.usage));
        }
        assert!(help(Some("bogus")).is_none());
        assert_eq!(closest("sycn"), Some("sync"));
        assert_eq!(closest("delete"), Some("rm"));
        assert_eq!(closest("frobnicate"), None);
    }

    #[test]
    fn sizes_and_times_read_well() {
        assert_eq!([0, 999, 1000, 4_096, 30_000_000, 999_600, 5_368_709_120].map(size), ["0 B", "999 B", "1.0 KB", "4.1 KB", "30.0 MB", "1.0 MB", "5.4 GB"]);
        assert_eq!([0.42, 61.0, 3_700.0].map(seconds), ["0.4 s", "1 min 1 s", "1 h 1 min"]);
    }
}
