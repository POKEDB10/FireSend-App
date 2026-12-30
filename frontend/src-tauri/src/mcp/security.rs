use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ts_rs::TS;
use crate::models::ProfileRecord;
#[cfg(target_os = "linux")]
use super::beneath;
#[cfg(target_os = "linux")]
use rustix::fs::{Mode, OFlags};
#[cfg(target_os = "linux")]
use std::{
    ffi::{OsStr, OsString},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
#[derive(Default)]
pub enum McpAccessMode {
    Disabled,
    ReadOnly,
    #[default]
    ReadWriteNoDelete,
    FullAccess,
}


#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileMcpPolicy {
    #[serde(default)]
    pub access_mode: McpAccessMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_remote_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_local_root: Option<String>,
}

impl Default for ProfileMcpPolicy {
    fn default() -> Self {
        Self {
            access_mode: McpAccessMode::ReadWriteNoDelete,
            allowed_remote_root: None,
            allowed_local_root: None,
        }
    }
}

/// The rule for this connection as an assistant meets it: with the app-wide "read only" on, nobody may do more than read.
pub fn get_profile_policy(db_path: &Path, profile_id: &str) -> ProfileMcpPolicy {
    policy_under(db_path, profile_id, only_reads(db_path))
}

/// The app-wide "read only"; a limit that cannot be read counts as on.
pub(crate) fn only_reads(db_path: &Path) -> bool {
    get_global_policy(db_path).map_or(true, |all| all.read_only)
}

/// `get_profile_policy` for a list: the app-wide rule is asked for once.
pub(crate) fn policy_under(db_path: &Path, profile_id: &str, read_only: bool) -> ProfileMcpPolicy {
    let mut policy = saved_profile_policy(db_path, profile_id);
    if policy.access_mode != McpAccessMode::Disabled && read_only {
        policy.access_mode = McpAccessMode::ReadOnly;
    }
    policy
}

/// The rule for this connection as the user saved it, for the settings page.
pub fn saved_profile_policy(db_path: &Path, profile_id: &str) -> ProfileMcpPolicy {
    // A saved rule that cannot be read counts as "no access", never as "no rule".
    match crate::app_db::get_setting_json(db_path, &format!("mcp_policy:{profile_id}")) {
        Ok(None) => Some(ProfileMcpPolicy::default()),
        Ok(Some(json_str)) => serde_json::from_str(&json_str).ok(),
        Err(_) => None,
    }
    .unwrap_or_else(|| ProfileMcpPolicy { access_mode: McpAccessMode::Disabled, ..Default::default() })
}

pub fn set_profile_policy(db_path: &Path, profile_id: &str, policy: &ProfileMcpPolicy) -> Result<(), String> {
    let json_str = serde_json::to_string(policy).map_err(|e| e.to_string())?;
    crate::app_db::set_setting_json(db_path, &format!("mcp_policy:{profile_id}"), &json_str)
}

/// App-wide MCP limits. They bind AI assistants only; the app's own file panes ignore them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct McpGlobalPolicy {
    /// Every local path an MCP tool touches must be inside this folder. `None` = no limit.
    #[serde(default)]
    pub allowed_local_root: Option<String>,
    /// AI assistants may move local files to the Recycle Bin. Off by default.
    #[serde(default)]
    pub allow_local_delete: bool,
    /// AI assistants may only look, on every connection and on this PC. Off by default.
    #[serde(default)]
    pub read_only: bool,
}

pub const READ_ONLY: &str = "The user set assistants to read only: listing and reading work, changes, transfers and commands do not. Only the user can change this, in FireSend.";

const GLOBAL_POLICY_KEY: &str = "mcp_global_policy";

/// Read on every check, so a change made in the GUI also reaches a headless MCP server process.
pub fn get_global_policy(db_path: &Path) -> Result<McpGlobalPolicy, String> {
    match crate::app_db::get_setting_json(db_path, GLOBAL_POLICY_KEY)? {
        Some(json_str) => serde_json::from_str(&json_str)
            .map_err(|e| format!("The saved app-wide MCP policy cannot be read: {e}")),
        None => Ok(McpGlobalPolicy::default()),
    }
}

/// Blank or whitespace clears the limit; otherwise the folder must be a full, existing directory path.
pub fn set_global_policy(db_path: &Path, policy: &McpGlobalPolicy) -> Result<(), String> {
    let root = match policy.allowed_local_root.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => Some(checked_global_local_root(raw)?),
    };
    let stored = McpGlobalPolicy { allowed_local_root: root, allow_local_delete: policy.allow_local_delete, read_only: policy.read_only };
    let json_str = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
    crate::app_db::set_setting_json(db_path, GLOBAL_POLICY_KEY, &json_str)
}

fn checked_global_local_root(raw: &str) -> Result<String, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("Use a full folder path, not a relative one: {raw}"));
    }
    let normalized = lexical_normalize(path).map_err(|reason| format!("This folder path is not allowed ({reason}): {raw}"))?;
    match std::fs::metadata(&normalized) {
        Ok(meta) if meta.is_dir() => Ok(normalized.to_string_lossy().into_owned()),
        Ok(_) => Err(format!("Not a folder: {raw}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("Folder not found: {raw}")),
        Err(e) => Err(format!("Folder cannot be opened: {raw} ({e})")),
    }
}

pub fn resolve_profile(db_path: &Path, id_or_name: &str) -> Result<ProfileRecord, String> {
    if let Some(profile) = crate::app_db::get_profile(db_path, id_or_name)? {
        return Ok(profile);
    }
    let mut found = crate::app_db::list_profiles(db_path)?;
    found.retain(|p| p.name.eq_ignore_ascii_case(id_or_name));
    if found.len() > 1 {
        // Picking one could change or delete files on the wrong server.
        let ids: Vec<_> = found.iter().map(|p| format!("{} ({}@{}:{})", p.id, p.username, p.host, p.port)).collect();
        return Err(format!("Several connections are called '{id_or_name}'; use the id: {}", ids.join(", ")));
    }
    found.pop().ok_or_else(|| format!("Profile not found for identifier or name: '{id_or_name}'"))
}

/// How long a two-phase confirmation token stays valid.
pub const CONFIRMATION_TOKEN_TTL_SECS: u64 = 300;

#[derive(Clone)]
pub struct McpSecurityManager {
    hmac_secret: [u8; 32],
}

impl Default for McpSecurityManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpSecurityManager {
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        let uuid1 = uuid::Uuid::new_v4();
        let uuid2 = uuid::Uuid::new_v4();
        key[..16].copy_from_slice(uuid1.as_bytes());
        key[16..].copy_from_slice(uuid2.as_bytes());
        Self { hmac_secret: key }
    }

    pub fn with_secret(secret: [u8; 32]) -> Self {
        Self { hmac_secret: secret }
    }

    pub fn check_profile_access(
        &self,
        policy: &ProfileMcpPolicy,
        is_read_only_tool: bool,
        is_destructive_tool: bool,
    ) -> Result<(), String> {
        match policy.access_mode {
            McpAccessMode::Disabled => {
                Err("MCP access is disabled for this profile by security policy".to_string())
            }
            McpAccessMode::ReadOnly => {
                if !is_read_only_tool {
                    Err("Profile policy is ReadOnly; write/mutation operations are denied".to_string())
                } else {
                    Ok(())
                }
            }
            McpAccessMode::ReadWriteNoDelete => {
                if is_destructive_tool {
                    Err("Profile policy is ReadWriteNoDelete; delete and destructive operations are denied".to_string())
                } else {
                    Ok(())
                }
            }
            McpAccessMode::FullAccess => Ok(()),
        }
    }

    pub fn validate_remote_path(
        &self,
        policy: &ProfileMcpPolicy,
        remote_path: &str,
    ) -> Result<String, String> {
        // Read as "/", it would name another file than the one the server lists.
        if remote_path.contains('\\') {
            return Err(format!("Server paths use \"/\"; names with a backslash are not supported here: '{remote_path}'"));
        }
        let normalized = normalize_posix_path(remote_path);
        if is_sensitive_path(&normalized) {
            return Err(format!("Access to sensitive remote path denied: '{remote_path}'"));
        }

        if let Some(allowed_root) = &policy.allowed_remote_root {
            let norm_root = normalize_posix_path(allowed_root);
            let prefix = if norm_root.ends_with('/') { norm_root.clone() } else { format!("{norm_root}/") };
            let is_subpath = norm_root == "/" || normalized == norm_root || normalized.starts_with(&prefix);

            if !is_subpath {
                return Err(format!(
                    "Path '{remote_path}' violates remote chroot jail (allowed root: '{allowed_root}')"
                ));
            }
        }

        Ok(normalized)
    }

    pub fn validate_local_path(
        &self,
        policy: Option<&ProfileMcpPolicy>,
        local_path: &str,
    ) -> Result<PathBuf, String> {
        self.validate_local_path_with_app_root(policy, None, local_path)
    }

    /// `app_root` is the app-wide limit (`McpGlobalPolicy`). With a profile root too, the path must be inside both.
    pub fn validate_local_path_with_app_root(
        &self,
        policy: Option<&ProfileMcpPolicy>,
        app_root: Option<&str>,
        local_path: &str,
    ) -> Result<PathBuf, String> {
        // Block Windows NTFS Alternate Data Streams (e.g. file.txt:stream)
        if local_path.bytes().skip(2).any(|b| b == b':') {
            return Err("Access denied: NTFS Alternate Data Streams are prohibited".to_string());
        }

        crate::local_fs::refuse_lossy_path(local_path)?;
        let normalized_path_str = local_path.replace('\\', "/");
        if is_sensitive_path(&normalized_path_str) {
            return Err(format!("Access to sensitive local path denied: '{local_path}'"));
        }

        // Check reserved Windows device names
        for segment in normalized_path_str.split('/') {
            let bare = segment.split('.').next().unwrap_or(segment).trim();
            if is_windows_reserved_device_name(bare) {
                return Err(format!(
                    "Access denied: Path contains reserved device name '{bare}'"
                ));
            }
        }

        let path = PathBuf::from(local_path);
        let absolute = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .map_err(|e| format!("Failed to get current dir: {e}"))?
                .join(path)
        };
        let absolute = lexical_normalize(&absolute)
            .map_err(|reason| format!("Access denied for '{local_path}': {reason}"))?;
        // The file that would be opened: a short name (SSH~1) or a link can lead to a secret one.
        let real = resolve_existing_prefix(&absolute).unwrap_or_else(|_| absolute.clone());
        if is_sensitive_path(&real.to_string_lossy()) {
            return Err(format!("Access to sensitive local path denied: '{local_path}'"));
        }

        if let Some(allowed_root) = policy.and_then(|pol| pol.allowed_local_root.as_deref()) {
            check_inside_local_root(&absolute, local_path, allowed_root, "local chroot jail")?;
        }
        if let Some(allowed_root) = app_root {
            check_inside_local_root(&absolute, local_path, allowed_root, "app-wide MCP folder limit")?;
        }

        Ok(absolute)
    }

    pub fn issue_confirmation_token(
        &self,
        op: &str,
        profile_id: &str,
        paths: &[String],
    ) -> String {
        let exp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            + u128::from(CONFIRMATION_TOKEN_TTL_SECS) * 1000;
        self.issue_confirmation_token_expiring_at(op, profile_id, paths, exp_ms)
    }

    /// Token that expires at `exp_ms` (Unix ms). Tests use it to make an expired token.
    pub(crate) fn issue_confirmation_token_expiring_at(
        &self,
        op: &str,
        profile_id: &str,
        paths: &[String],
        exp_ms: u128,
    ) -> String {
        let mut sorted_paths = paths.to_vec();
        sorted_paths.sort();
        let paths_digest = hex::encode(Sha256::digest(sorted_paths.join("\n").as_bytes()));

        let payload = format!("{op}:{profile_id}:{paths_digest}:{exp_ms}");
        let sig = compute_hmac_sha256(&self.hmac_secret, payload.as_bytes());
        format!("{exp_ms}.{sig}")
    }

    pub fn verify_confirmation_token(
        &self,
        token_str: &str,
        expected_op: &str,
        expected_profile_id: &str,
        paths: &[String],
    ) -> Result<(), String> {
        let parts: Vec<&str> = token_str.split('.').collect();
        if parts.len() != 2 {
            return Err("Malformed confirmation token".to_string());
        }
        let exp_ms: u128 = parts[0]
            .parse()
            .map_err(|_| "Invalid confirmation token timestamp".to_string())?;
        let token_sig = parts[1];

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();

        if now_ms > exp_ms {
            return Err(format!("Confirmation token has expired (TTL is {CONFIRMATION_TOKEN_TTL_SECS} seconds)"));
        }

        let mut sorted_paths = paths.to_vec();
        sorted_paths.sort();
        let paths_digest = hex::encode(Sha256::digest(sorted_paths.join("\n").as_bytes()));

        let payload = format!("{expected_op}:{expected_profile_id}:{paths_digest}:{exp_ms}");
        let expected_sig = compute_hmac_sha256(&self.hmac_secret, payload.as_bytes());

        if token_sig != expected_sig {
            return Err("Invalid confirmation token signature or parameter mismatch".to_string());
        }

        Ok(())
    }

    pub fn scrub_secrets(&self, input: &str) -> String {
        let mut scrubbed = input.to_string();

        // Redact PEM private key blocks
        while let Some(start_idx) = scrubbed.find("-----BEGIN") {
            if let Some(end_idx) = scrubbed[start_idx..].find("-----END") {
                let full_end = start_idx + end_idx;
                if let Some(line_end) = scrubbed[full_end..].find('\n') {
                    let replace_range = start_idx..(full_end + line_end);
                    scrubbed.replace_range(replace_range, "[REDACTED_PRIVATE_KEY]");
                } else {
                    let replace_range = start_idx..scrubbed.len();
                    scrubbed.replace_range(replace_range, "[REDACTED_PRIVATE_KEY]");
                }
            } else {
                break;
            }
        }

        // Scrub simple password / token assignments
        for keyword in &["password", "passphrase", "secret", "private_key", "token"] {
            for delim in &[r#"=""#, r#"='"#, r#": ""#, r#": '"#, r#"= ""#, r#"= '"#] {
                let search_pat = format!("{keyword}{delim}");
                let mut search_from = 0;
                while let Some(pos) = scrubbed[search_from..].to_ascii_lowercase().find(&search_pat) {
                    let actual_start = search_from + pos + search_pat.len();
                    let quote_char = if delim.ends_with('\'') { '\'' } else { '"' };
                    if let Some(end_quote) = scrubbed[actual_start..].find(quote_char) {
                        let actual_end = actual_start + end_quote;
                        scrubbed.replace_range(actual_start..actual_end, "[REDACTED]");
                        search_from = actual_start + 10;
                    } else {
                        break;
                    }
                }
            }
        }

        scrubbed
    }
}

/// The MCP folder limits a transfer was queued under, stored with the queued item (`transfer_queue.mcp_local_roots`)
/// so the engine re-checks its local files with the same `LocalPathGuard`. Not an IPC type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpLocalRoots {
    pub profile_root: Option<String>,
    pub app_root: Option<String>,
}

impl McpLocalRoots {
    pub fn guard(&self) -> LocalPathGuard {
        LocalPathGuard::new(self.profile_root.as_deref(), self.app_root.as_deref())
    }
}

/// Folder handles held by `LocalPathGuard::hold_ancestors`; dropping it releases them.
#[derive(Debug)]
pub struct HeldAncestors {
    _handles: Vec<std::fs::File>,
    /// Linux with a root: the folder that holds the path, opened beneath the innermost root without following any
    /// link, and the path's last name, for `*at()` calls (`rename_to`, `parent_at`).
    #[cfg(target_os = "linux")]
    at: Option<(OwnedFd, OsString)>,
}

impl HeldAncestors {
    /// Renames the held path (`from`) to the path `to` holds (`to_path`). Linux with a root: `renameat` on the two
    /// held folders, so neither name is resolved again (a folder swapped for a link meanwhile is not followed).
    /// Otherwise `std::fs::rename(from, to_path)` as before.
    pub fn rename_to(&self, from: &Path, to: &HeldAncestors, to_path: &Path) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            if let (Some((from_dir, from_name)), Some((to_dir, to_name))) = (&self.at, &to.at) {
                return Ok(rustix::fs::renameat(from_dir, from_name.as_os_str(), to_dir, to_name.as_os_str())?);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = to;
        std::fs::rename(from, to_path)
    }

    /// `rename_to` that never replaces what is at the new name.
    pub(crate) fn rename_new(&self, from: &Path, to: &HeldAncestors, to_path: &Path) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            if let (Some((from_dir, from_name)), Some((to_dir, to_name))) = (&self.at, &to.at) {
                use rustix::fs::{renameat_with, RenameFlags};
                let renamed = renameat_with(from_dir, from_name.as_os_str(), to_dir, to_name.as_os_str(), RenameFlags::NOREPLACE);
                return crate::transfer::mcp_guard::or_look_first(renamed.map_err(Into::into), to_path, || self.rename_to(from, to, to_path));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = to;
        crate::transfer::mcp_guard::rename_new(from, to_path)
    }

    /// Linux with a root: the held folder of the path and the path's last name.
    #[cfg(target_os = "linux")]
    pub(crate) fn parent_at(&self) -> Option<(BorrowedFd<'_>, &OsStr)> {
        self.at.as_ref().map(|(dir, name)| (dir.as_fd(), name.as_os_str()))
    }
}

/// Re-checks real locations right at the OS call, after `validate_local_path`: before each read, write or create,
/// and on the opened handle itself, so a link or junction swapped in after validation cannot lead outside the
/// MCP folder limits. With no root set every check passes.
#[derive(Debug, Clone, Default)]
pub struct LocalPathGuard {
    /// (allowed root as configured, name of the limit for messages)
    roots: Vec<(String, &'static str)>,
}

impl LocalPathGuard {
    pub fn new(profile_root: Option<&str>, app_root: Option<&str>) -> Self {
        let roots = [(profile_root, "local chroot jail"), (app_root, "app-wide MCP folder limit")]
            .into_iter()
            .filter_map(|(root, jail)| root.map(|r| (r.to_string(), jail)))
            .collect();
        Self { roots }
    }

    /// The real location of `path` (links followed) must be inside every root. `path` must be absolute and
    /// lexically normalized: a path `validate_local_path` returned, or one joined to it from checked names.
    pub fn check(&self, path: &Path) -> Result<(), String> {
        let shown = path.to_string_lossy();
        self.roots.iter().try_for_each(|(root, jail)| check_inside_local_root(path, &shown, root, jail))
    }

    /// Checks what the OS really opened, by handle (not by name).
    pub fn check_opened(&self, file: &std::fs::File, path: &Path) -> Result<(), String> {
        if self.roots.is_empty() {
            return Ok(());
        }
        let real = opened_file_real_path(file, path)
            .map_err(|e| format!("Access denied for '{}': cannot resolve the opened file: {e}", path.display()))?;
        for (root, jail) in &self.roots {
            let real_root = std::fs::canonicalize(root)
                .map(crate::local_fs::strip_verbatim)
                .map_err(|e| format!("Local root '{root}' cannot be resolved: {e}"))?;
            if !path_within(&real, &real_root) {
                return Err(format!("Path '{}' resolves outside the {jail} (allowed root: '{root}')", path.display()));
            }
        }
        Ok(())
    }

    /// Opens an existing file for reading; refused (and closed) if the handle is outside a root. Linux with a root:
    /// opened beneath the root with no link followed (`beneath`).
    pub fn open_read(&self, path: &Path) -> Result<std::fs::File, String> {
        self.check(path)?;
        #[cfg(target_os = "linux")]
        {
            if let Some((root, rel)) = self.beneath(path)? {
                let file = beneath::open(root.as_fd(), &rel, OFlags::RDONLY, Mode::empty())
                    .map(std::fs::File::from)
                    .map_err(|e| beneath_error(path, "Cannot open", e))?;
                self.check_opened(&file, path)?;
                return Ok(file);
            }
        }
        let file = std::fs::File::open(path).map_err(|e| format!("Cannot open '{}': {e}", path.display()))?;
        self.check_opened(&file, path)?;
        Ok(file)
    }

    /// Opens `path` for writing (empty), creating it and missing parent folders. An existing file is only
    /// truncated after the handle check passed; if the check fails, a file this call created is removed.
    /// Linux with a root: created with `openat` in the held parent folder, the last name not followed.
    pub fn create_file(&self, path: &Path) -> Result<std::fs::File, String> {
        use std::fs::OpenOptions;
        if let Some(parent) = path.parent() {
            self.create_dir_all(parent)?;
        }
        self.check(path)?;
        #[cfg(target_os = "linux")]
        {
            if let Some((dir, name)) = self.held_parent(path)? {
                return self.create_file_at(&dir, &name, path);
            }
        }
        let open_err = |e: std::io::Error| format!("Cannot create '{}': {e}", path.display());
        let (file, created) = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => (file, true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                (OpenOptions::new().write(true).open(path).map_err(open_err)?, false)
            }
            Err(e) => return Err(open_err(e)),
        };
        if let Err(e) = self.check_opened(&file, path) {
            drop(file);
            if created {
                let _ = std::fs::remove_file(path);
            }
            return Err(e);
        }
        file.set_len(0).map_err(open_err)?;
        Ok(file)
    }

    /// `create_dir_all` one level at a time, re-checking the parent right before each folder is made.
    pub fn create_dir_all(&self, dir: &Path) -> Result<(), String> {
        let mut missing = Vec::new();
        let mut existing = dir;
        while std::fs::symlink_metadata(existing).is_err() {
            missing.push(existing);
            match existing.parent() {
                Some(parent) => existing = parent,
                None => break,
            }
        }
        for folder in missing.into_iter().rev() {
            if let Some(parent) = folder.parent() {
                self.check(parent)?;
            }
            // Linux with a root: `mkdirat` in the parent folder opened beneath the root with no link followed.
            #[cfg(target_os = "linux")]
            let made = match self.held_parent(folder)? {
                Some((dir, name)) => rustix::fs::mkdirat(&dir, name.as_os_str(), Mode::from_bits_truncate(0o777))
                    .map_err(std::io::Error::from),
                None => std::fs::create_dir(folder),
            };
            #[cfg(not(target_os = "linux"))]
            let made = std::fs::create_dir(folder);
            match made {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(format!("Cannot create folder '{}': {e}", folder.display()));
                }
                _ => {}
            }
        }
        self.check(dir)
    }

    /// Holds the folders on the way to `path` while a name-based OS call (`read_dir`, `rename`, `symlink_metadata`,
    /// Recycle Bin move) runs: keep the result alive across the call. On Windows every existing folder from the
    /// outermost root down to `path`'s parent (and `path` itself with `include_self`) is opened as itself
    /// (reparse points not followed) without `FILE_SHARE_DELETE`, so it cannot be renamed, deleted or replaced by a
    /// junction while held; each handle's final path must be inside the roots, and with all of them held the real
    /// location of `path` is checked once more (a junction on the way that leads outside is refused).
    /// On Linux the innermost root is opened by its real location and `path`'s parent folder (and `path` itself with
    /// `include_self`) is opened beneath it with no link followed (`beneath`); a link anywhere on the way, even one
    /// that stays inside the root, is refused. The held parent serves `*at()` calls (`HeldAncestors::rename_to`);
    /// name-based calls made while it is held still resolve the name again (see the report of round 11).
    /// Other OSes hold nothing: it is the plain check right before the call.
    pub fn hold_ancestors(&self, path: &Path, include_self: bool) -> Result<HeldAncestors, String> {
        #[cfg(windows)]
        let handles = self.open_ancestors_held(path, include_self)?;
        #[cfg(target_os = "linux")]
        let (handles, at) = self.open_beneath_held(path, include_self)?;
        #[cfg(all(not(windows), not(target_os = "linux")))]
        let handles = {
            let _ = include_self;
            Vec::new()
        };
        self.check(path)?;
        Ok(HeldAncestors {
            _handles: handles,
            #[cfg(target_os = "linux")]
            at,
        })
    }

    /// The innermost root, opened by its real location without following links, and `path` relative to it.
    /// `None` when no root is set. Every root's real location must contain the innermost one.
    #[cfg(target_os = "linux")]
    fn beneath(&self, path: &Path) -> Result<Option<(OwnedFd, PathBuf)>, String> {
        let roots = self
            .roots
            .iter()
            .map(|(root, jail)| {
                let lexical = lexical_normalize(Path::new(root))
                    .map_err(|reason| format!("Invalid local root '{root}': {reason}"))?;
                let real = std::fs::canonicalize(&lexical)
                    .map_err(|e| format!("Local root '{root}' cannot be resolved: {e}"))?;
                Ok::<_, String>((lexical, real, root.as_str(), *jail))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let Some((lexical, real, root, jail)) = roots.iter().max_by_key(|(lexical, ..)| lexical.components().count())
        else {
            return Ok(None);
        };
        if let Some((_, _, outer, outer_jail)) = roots.iter().find(|(_, outer_real, ..)| !path_within(real, outer_real)) {
            return Err(format!("Path '{}' resolves outside the {outer_jail} (allowed root: '{outer}')", path.display()));
        }
        let rel = path
            .strip_prefix(lexical)
            .map_err(|_| format!("Path '{}' violates {jail} (allowed root: '{root}')", path.display()))?;
        let fd = beneath::open_real_dir(real).map_err(|e| format!("Local root '{root}' cannot be opened: {e}"))?;
        Ok(Some((fd, rel.to_path_buf())))
    }

    /// `path`'s parent folder opened beneath the innermost root (no link followed) and `path`'s last name. `None`
    /// when no root is set, or when `path` is the root itself.
    #[cfg(target_os = "linux")]
    pub(crate) fn held_parent(&self, path: &Path) -> Result<Option<(OwnedFd, OsString)>, String> {
        let Some((root, rel)) = self.beneath(path)? else {
            return Ok(None);
        };
        let (Some(parent), Some(name)) = (rel.parent(), rel.file_name()) else {
            return Ok(None);
        };
        let dir = beneath::open(root.as_fd(), parent, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| beneath_error(path, "Cannot open the folder of", e))?;
        Ok(Some((dir, name.to_os_string())))
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::type_complexity)]
    fn open_beneath_held(
        &self,
        path: &Path,
        include_self: bool,
    ) -> Result<(Vec<std::fs::File>, Option<(OwnedFd, OsString)>), String> {
        let mut handles = Vec::new();
        if include_self {
            if let Some((root, rel)) = self.beneath(path)? {
                let fd = beneath::open(root.as_fd(), &rel, OFlags::PATH, Mode::empty())
                    .map_err(|e| beneath_error(path, "Cannot open", e))?;
                handles.push(std::fs::File::from(fd));
            }
        }
        Ok((handles, self.held_parent(path)?))
    }

    /// `create_file` on Linux with a root: `O_CREAT | O_EXCL` first, then an existing file without `O_TRUNC` (a link
    /// at the name fails with `ELOOP`); truncated only after the handle check; a file this call created and the
    /// check refused is removed with `unlinkat` in the same held folder.
    #[cfg(target_os = "linux")]
    fn create_file_at(&self, dir: &OwnedFd, name: &OsStr, path: &Path) -> Result<std::fs::File, String> {
        use rustix::{fs::openat, io::Errno};
        let open_err = |e: Errno| beneath_error(path, "Cannot create", e.into());
        let flags = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let (fd, created) = match openat(dir, name, flags | OFlags::CREATE | OFlags::EXCL, Mode::from_bits_truncate(0o666)) {
            Ok(fd) => (fd, true),
            Err(Errno::EXIST) => (openat(dir, name, flags, Mode::empty()).map_err(open_err)?, false),
            Err(e) => return Err(open_err(e)),
        };
        let file = std::fs::File::from(fd);
        if let Err(e) = self.check_opened(&file, path) {
            drop(file);
            if created {
                let _ = rustix::fs::unlinkat(dir, name, rustix::fs::AtFlags::empty());
            }
            return Err(e);
        }
        file.set_len(0).map_err(|e| format!("Cannot create '{}': {e}", path.display()))?;
        Ok(file)
    }

    #[cfg(windows)]
    fn open_ancestors_held(&self, path: &Path, include_self: bool) -> Result<Vec<std::fs::File>, String> {
        let Some(outer) = self
            .roots
            .iter()
            .filter_map(|(root, _)| lexical_normalize(Path::new(root)).ok())
            .min_by_key(|root| root.components().count())
        else {
            return Ok(Vec::new());
        };
        let mut chain: Vec<&Path> =
            path.ancestors().skip(usize::from(!include_self)).take_while(|dir| path_within(dir, &outer)).collect();
        chain.reverse();
        let mut handles = Vec::new();
        for dir in chain {
            if std::fs::symlink_metadata(dir).is_err() {
                break; // the rest does not exist yet
            }
            let held = open_dir_held(dir)?;
            // A folder between the outer root and an inner one (e.g. the app-wide folder above a connection's
            // folder) is checked against the roots that contain it; `path` itself is checked against all below.
            let covering = self
                .roots
                .iter()
                .filter(|(root, _)| lexical_normalize(Path::new(root)).is_ok_and(|r| path_within(dir, &r)))
                .cloned()
                .collect();
            LocalPathGuard { roots: covering }.check_opened(&held, dir)?;
            handles.push(held);
        }
        Ok(handles)
    }
}

/// A refused `beneath` open (a link on the way, or out of the root) gets one clear text; other errors keep theirs.
#[cfg(target_os = "linux")]
fn beneath_error(path: &Path, verb: &str, error: std::io::Error) -> String {
    if beneath::is_refusal(&error) {
        format!(
            "Path '{}' leads through a symbolic link or out of the MCP folder limit; AI assistant file operations \
             on Linux do not follow links",
            path.display()
        )
    } else {
        format!("{verb} '{}': {error}", path.display())
    }
}

/// Opens `dir` (a folder, or a link as itself) sharing read and write only, so it cannot be renamed, deleted or
/// replaced while the handle is open.
#[cfg(windows)]
fn open_dir_held(dir: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .map_err(|e| {
            format!("Cannot lock folder '{}' for this operation (another program may be using it): {e}", dir.display())
        })
}

/// Final path of an open file, from its handle.
#[cfg(windows)]
fn opened_file_real_path(file: &std::fs::File, _path: &Path) -> std::io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(file: *mut std::ffi::c_void, path: *mut u16, len: u32, flags: u32) -> u32;
    }
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open for the lifetime of `file`; `buf` is writable for `buf.len()` u16s.
        // Flags 0 = FILE_NAME_NORMALIZED | VOLUME_NAME_DOS (a `\\?\C:\...` or `\\?\UNC\...` path).
        let len = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < buf.len() {
            buf.truncate(len);
            return Ok(crate::local_fs::strip_verbatim(PathBuf::from(std::ffi::OsString::from_wide(&buf))));
        }
        buf.resize(len, 0); // too small: `len` is the size needed, terminator included
    }
}

/// Final path of an open file, from the kernel's own record of the handle (`/proc/self/fd`). Fails closed: if that
/// link cannot be read (no `/proc`, a hardened mount) or names no file path, the check refuses instead of resolving
/// the name again, which could find a different file than the one opened.
#[cfg(target_os = "linux")]
fn opened_file_real_path(file: &std::fs::File, _path: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::io::AsRawFd;
    let real = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if !real.is_absolute() {
        return Err(std::io::Error::other(format!("the handle is not a file path ({})", real.display())));
    }
    Ok(real)
}

/// Unix without `/proc` (macOS): the name is resolved again and must still lead to the opened file (same device
/// and inode as the handle), so a swap right after the open is refused.
#[cfg(all(unix, not(target_os = "linux")))]
fn opened_file_real_path(file: &std::fs::File, path: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let real = std::fs::canonicalize(path)?;
    let (opened, named) = (file.metadata()?, std::fs::metadata(&real)?);
    if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(std::io::Error::other("the path no longer leads to the opened file"));
    }
    Ok(real)
}

/// `absolute` must already be lexically normalized. Checks the path text, then the real locations.
fn check_inside_local_root(absolute: &Path, local_path: &str, allowed_root: &str, jail: &str) -> Result<(), String> {
    let norm_allowed = lexical_normalize(Path::new(allowed_root))
        .map_err(|reason| format!("Invalid local root '{allowed_root}': {reason}"))?;
    if !path_within(absolute, &norm_allowed) {
        return Err(format!("Path '{local_path}' violates {jail} (allowed root: '{allowed_root}')"));
    }
    // A symlink or junction inside the root may point outside it: compare real locations too.
    let real_root = std::fs::canonicalize(&norm_allowed)
        .map(crate::local_fs::strip_verbatim)
        .map_err(|e| format!("Local root '{allowed_root}' cannot be resolved: {e}"))?;
    let real_target = resolve_existing_prefix(absolute)
        .map_err(|e| format!("Access denied for '{local_path}': cannot resolve the path: {e}"))?;
    if !path_within(&real_target, &real_root) {
        return Err(format!("Path '{local_path}' resolves outside the {jail} (allowed root: '{allowed_root}')"));
    }
    Ok(())
}

/// Resolves `.` and `..` without touching the disk. Refuses `..` above the root and Windows
/// verbatim/device paths (`\\?\`, `\\.\`), which bypass the OS's own path normalization.
fn lexical_normalize(path: &Path) -> Result<PathBuf, String> {
    use std::path::{Component, Prefix};
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                if matches!(
                    prefix.kind(),
                    Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..) | Prefix::DeviceNS(_)
                ) {
                    return Err("verbatim and device paths are not allowed".to_string());
                }
                out.push(component.as_os_str());
            }
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return Err("'..' climbs above the root".to_string());
                }
                out.pop();
                depth -= 1;
            }
            Component::Normal(name) => {
                out.push(name);
                depth += 1;
            }
        }
    }
    Ok(out)
}

/// Real location of `path`: canonicalizes the deepest entry that exists (following links) and
/// re-appends the rest. An entry that exists but cannot be resolved (e.g. a dangling link) is an error.
fn resolve_existing_prefix(path: &Path) -> std::io::Result<PathBuf> {
    let mut existing = path;
    let mut tail = Vec::new();
    while let Err(e) = std::fs::symlink_metadata(existing) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                existing = parent;
            }
            _ => break, // nothing on disk at all: canonicalize below reports it
        }
    }
    let mut real = crate::local_fs::strip_verbatim(std::fs::canonicalize(existing)?);
    real.extend(tail.iter().rev());
    Ok(real)
}

/// Component-wise prefix check (`C:\rootX` is not inside `C:\root`), case-insensitive on Windows.
fn path_within(path: &Path, root: &Path) -> bool {
    if cfg!(windows) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(path).starts_with(lower(root))
    } else {
        path.starts_with(root)
    }
}

pub fn normalize_posix_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let is_absolute = replaced.starts_with('/');

    let mut segments: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !segments.is_empty() && *segments.last().unwrap() != ".." {
                    segments.pop();
                } else if !is_absolute {
                    segments.push("..");
                }
            }
            s => segments.push(s),
        }
    }

    if is_absolute {
        format!("/{}", segments.join("/"))
    } else if segments.is_empty() {
        ".".to_string()
    } else {
        segments.join("/")
    }
}

pub fn is_windows_reserved_device_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn is_sensitive_path(path_posix: &str) -> bool {
    // Windows opens "key.pem" for "key.pem." and "key.pem ".
    let lower: Vec<_> = path_posix.split(['/', '\\']).map(|name| name.trim_end_matches(['.', ' ']).to_lowercase()).collect();
    let lower = lower.join("/");
    let file_name = lower.split('/').next_back().unwrap_or(&lower);

    // Block private keys and SSH items
    if file_name.starts_with("id_rsa")
        || file_name.starts_with("id_ed25519")
        || file_name.starts_with("id_ecdsa")
        || file_name == "authorized_keys"
    {
        return true;
    }

    // Block certificate / keystore formats
    if file_name.ends_with(".pem")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".kdbx")
    {
        return true;
    }

    // Block environment secret files (.env, .env.local, .env.production, etc.), except templates
    if (file_name == ".env" || file_name.starts_with(".env."))
        && !file_name.ends_with(".example") && !file_name.ends_with(".template") {
            return true;
        }

    // Block database storage files
    if file_name == "firesend.db"
        || file_name.starts_with("firesend-desktop.sqlite")
    {
        return true;
    }

    // Path segment blocks
    if lower.contains("/.ssh/") || lower.ends_with("/.ssh") || lower.starts_with(".ssh/") {
        return true;
    }
    if lower.contains("/.aws/credentials") || lower.ends_with("/.aws/credentials") {
        return true;
    }
    if lower.contains("/.kube/config") || lower.ends_with("/.kube/config") {
        return true;
    }
    if lower.contains("/etc/shadow") || lower == "/etc/shadow" {
        return true;
    }
    if lower.contains("/system32/config/") || lower.contains("/windows/system32/config/") {
        return true;
    }

    false
}

fn compute_hmac_sha256(key: &[u8; 32], message: &[u8]) -> String {
    let mut key_pad_ipad = [0x36u8; 64];
    let mut key_pad_opad = [0x5cu8; 64];

    for i in 0..32 {
        key_pad_ipad[i] ^= key[i];
        key_pad_opad[i] ^= key[i];
    }

    let mut inner = Sha256::new();
    inner.update(key_pad_ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(key_pad_opad);
    outer.update(inner_hash);
    let outer_hash = outer.finalize();

    hex::encode(outer_hash)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn test_sensitive_path_detection() {
        assert!(is_sensitive_path("/home/user/.ssh/id_rsa"));
        assert!(is_sensitive_path("/home/user/.ssh/id_ed25519"));
        assert!(is_sensitive_path("C:\\Users\\admin\\.ssh\\authorized_keys"));
        assert!(is_sensitive_path("/opt/certs/privkey.pem"));
        assert!(is_sensitive_path("keystore.p12"));
        assert!(is_sensitive_path("passwords.kdbx"));
        assert!(is_sensitive_path("/app/.env"));
        assert!(is_sensitive_path("/app/.env.production"));
        assert!(!is_sensitive_path("/app/.env.example"));
        assert!(!is_sensitive_path("/app/.env.template"));
        assert!(is_sensitive_path("/etc/shadow"));
        assert!(is_sensitive_path("C:\\Windows\\System32\\config\\SAM"));
        assert!(is_sensitive_path("/home/user/firesend.db"));
        assert!(is_sensitive_path("firesend-desktop.sqlite"));
        assert!(!is_sensitive_path("/var/log/nginx/access.log"));
    }

    #[test]
    fn test_remote_chroot_jail() {
        let mgr = McpSecurityManager::new();
        let policy = ProfileMcpPolicy {
            access_mode: McpAccessMode::ReadWriteNoDelete,
            allowed_remote_root: Some("/var/www".to_string()),
            allowed_local_root: None,
        };

        assert!(mgr.validate_remote_path(&policy, "/var/www/index.html").is_ok());
        assert!(mgr.validate_remote_path(&policy, "/var/www/uploads/file.png").is_ok());
        assert!(mgr.validate_remote_path(&policy, "/var/www/../www/index.html").is_ok());

        // Path traversal out of jail
        assert!(mgr.validate_remote_path(&policy, "/var/www/../../etc/passwd").is_err());
        assert!(mgr.validate_remote_path(&policy, "/etc/passwd").is_err());
        assert!(mgr.validate_remote_path(&policy, "/var/www/a\\b").is_err(), "not the file a/b");
    }

    #[test]
    fn test_local_path_guards() {
        let mgr = McpSecurityManager::new();

        // NTFS Alternate Data Streams blocked
        assert!(mgr.validate_local_path(None, "C:\\data\\file.txt:stream").is_err());

        // Windows reserved device names blocked
        assert!(mgr.validate_local_path(None, "C:\\data\\CON").is_err());
        assert!(mgr.validate_local_path(None, "C:\\data\\aux.txt").is_err());
        assert!(mgr.validate_local_path(None, "C:\\data\\nul").is_err());
        assert!(mgr.validate_local_path(None, "COM1").is_err());
    }

    fn jail(root: &str) -> ProfileMcpPolicy {
        ProfileMcpPolicy {
            access_mode: McpAccessMode::ReadWriteNoDelete,
            allowed_remote_root: None,
            allowed_local_root: Some(root.to_string()),
        }
    }

    #[cfg(windows)]
    #[test]
    fn test_local_jail_normalizes_before_root_check() {
        let mgr = McpSecurityManager::new();
        let policy = jail(r"C:\root");
        let check = |p: &str| mgr.validate_local_path(Some(&policy), p);

        assert!(check(r"C:\root\..\Windows\x").is_err());
        assert!(check(r"C:\root\a\..\..\x").is_err());
        assert!(check(r"C:\root\..\..\..\x").is_err());
        assert!(check(r"C:\rootX\f.txt").is_err());
        assert!(check(r"\\srv\share\root\f.txt").is_err());
        assert!(check(r"\\?\C:\root\f.txt").is_err());
        assert!(check(r"\\?\UNC\srv\share\f.txt").is_err());
        assert!(check(r"\\.\C:\root\f.txt").is_err());
        assert!(check(r"C:\root\f.txt").is_err(), "a root that does not exist cannot be resolved");

        // The real-location check needs a root that exists.
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().to_str().unwrap().to_string();
        let policy = jail(&root);
        let check = |p: &str| mgr.validate_local_path(Some(&policy), p);
        let under = |rel: &str| dir.path().join(rel);
        assert_eq!(check(&format!(r"{root}\.\a\f.txt")).unwrap(), under(r"a\f.txt"));
        assert_eq!(check(&format!("{}/./a/f.txt", root.replace('\\', "/"))).unwrap(), under(r"a\f.txt"));
        assert_eq!(check(&format!(r"{root}\a\..\b.txt")).unwrap(), under("b.txt"));
        assert!(check(&format!(r"{}\f.txt", root.to_uppercase())).is_ok(), "drive paths compare case-insensitively");
        assert!(check(&root).is_ok());
    }

    /// Creates a directory link: a junction on Windows (no admin needed), a symlink elsewhere.
    pub(crate) fn make_dir_link(link: &Path, target: &Path) {
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn test_local_jail_follows_links() {
        let mgr = McpSecurityManager::new();
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(root.join("nested").join("deep")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"x").unwrap();
        std::fs::write(root.join("nested").join("ok.txt"), b"x").unwrap();
        make_dir_link(&root.join("escape"), &outside);
        make_dir_link(&root.join("alias"), &root.join("nested"));

        let policy = jail(root.to_str().unwrap());
        let check = |p: &Path| mgr.validate_local_path(Some(&policy), p.to_str().unwrap());

        // (a) a link inside the root that points outside is refused, existing file or not
        assert!(check(&root.join("escape").join("secret.txt")).is_err());
        assert!(check(&root.join("escape").join("new.txt")).is_err());
        assert!(check(&root.join("escape").join("newdir").join("new.txt")).is_err());
        assert!(check(&root.join("escape")).is_err());
        // (b) normal nested paths and files that do not exist yet still pass
        assert!(check(&root.join("nested").join("ok.txt")).is_ok());
        assert!(check(&root.join("nested").join("deep").join("new.txt")).is_ok());
        assert!(check(&root.join("missing").join("dir").join("new.txt")).is_ok());
        // (c) a link to another place inside the root passes
        assert!(check(&root.join("alias").join("ok.txt")).is_ok());
        assert!(check(&root.join("alias").join("new.txt")).is_ok());
    }

    /// The paths pass `validate_local_path`, then `sub` is swapped for a link to outside before the OS call.
    /// `make_dir_link` makes a junction on Windows and a `std::os::unix::fs::symlink` elsewhere.
    #[test]
    fn guard_refuses_a_link_swapped_in_after_validation() {
        let mgr = McpSecurityManager::new();
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        for dir in [&sub, &outside] {
            std::fs::write(dir.join("read.txt"), b"keep").unwrap();
            std::fs::write(dir.join("write.txt"), b"keep").unwrap();
        }
        let root_str = root.to_str().unwrap();
        let validate = |p: &Path| mgr.validate_local_path_with_app_root(None, Some(root_str), p.to_str().unwrap());
        let (read, write, new_file, new_dir) =
            (sub.join("read.txt"), sub.join("write.txt"), sub.join("new.txt"), sub.join("newdir").join("deep"));
        for p in [&read, &write, &new_file, &new_dir] {
            assert!(validate(p).is_ok(), "first check passes: {}", p.display());
        }

        std::fs::remove_dir_all(&sub).unwrap();
        make_dir_link(&sub, &outside);
        let guard = LocalPathGuard::new(None, Some(root_str));
        let refused = |res: Result<(), String>, what: &str| {
            let err = res.expect_err(what);
            assert!(err.contains("resolves outside the app-wide MCP folder limit"), "{what}: {err}");
        };
        refused(guard.open_read(&read).map(drop), "read");
        refused(guard.create_file(&write).map(drop), "write over an existing file");
        refused(guard.create_file(&new_file).map(drop), "new file");
        refused(guard.create_dir_all(&new_dir), "new folder");
        // A file opened through the link before the name check could run is caught by its handle.
        let opened = std::fs::File::open(&read).unwrap();
        refused(guard.check_opened(&opened, &read), "handle check");
        drop(opened);

        assert_eq!(std::fs::read(outside.join("write.txt")).unwrap(), b"keep", "outside file not truncated");
        assert!(!outside.join("new.txt").exists() && !outside.join("newdir").exists(), "nothing created outside");

        // Real paths inside the root still work, and no root means no limit.
        let inside = root.join("real").join("f.txt");
        guard.create_file(&inside).unwrap();
        guard.open_read(&inside).unwrap();
        LocalPathGuard::default().open_read(&outside.join("read.txt")).unwrap();
    }

    /// The handle check uses the kernel's record of the handle and fails closed when it names no file path; it never
    /// falls back to resolving the name again (which here would find a real file inside the root).
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_check_fails_closed_and_follows_the_handle_not_the_name() {
        use std::os::fd::FromRawFd;
        let base = crate::test_dir::tempdir().unwrap();
        let (root, outside) = (base.path().join("root"), base.path().join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let guard = LocalPathGuard::new(None, Some(root.to_str().unwrap()));
        let named = root.join("f.txt");
        std::fs::write(&named, b"x").unwrap();

        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe() writes.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: both descriptors were just created by pipe() and are owned by these Files only.
        let (pipe_read, _pipe_write) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
        let err = guard.check_opened(&pipe_read, &named).unwrap_err();
        assert!(err.contains("cannot resolve the opened file"), "{err}");

        // A file moved out of the root after it was opened is refused by its handle, though the name is free again.
        let opened = std::fs::File::open(&named).unwrap();
        guard.check_opened(&opened, &named).unwrap();
        std::fs::rename(&named, outside.join("f.txt")).unwrap();
        let err = guard.check_opened(&opened, &named).unwrap_err();
        assert!(err.contains("resolves outside"), "{err}");
    }

    /// The Linux twin of the Windows held-ancestor test: the folder is swapped for a link to outside after it was
    /// held; the rename runs on the held folder fds, so it happens in the moved original folder and nothing outside
    /// is touched. Once the link is there, a new hold refuses it, and so does a link that stays inside the root.
    #[cfg(target_os = "linux")]
    #[test]
    fn held_folder_swapped_for_a_link_mid_call_keeps_the_rename_inside() {
        use std::os::unix::fs::symlink;
        let base = crate::test_dir::tempdir().unwrap();
        let (root, outside) = (base.path().join("root"), base.path().join("outside"));
        let b = root.join("a").join("b");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(b.join("x.txt"), b"inside").unwrap();
        std::fs::write(outside.join("x.txt"), b"outside").unwrap();
        let guard = LocalPathGuard::new(None, Some(root.to_str().unwrap()));
        let (from, to) = (b.join("x.txt"), b.join("y.txt"));
        let held_from = guard.hold_ancestors(&from, false).unwrap();
        let held_to = guard.hold_ancestors(&to, false).unwrap();

        std::fs::rename(&b, root.join("a").join("moved")).unwrap();
        symlink(&outside, &b).unwrap();
        held_from.rename_to(&from, &held_to, &to).unwrap();
        assert_eq!(std::fs::read(outside.join("x.txt")).unwrap(), b"outside");
        assert!(!outside.join("y.txt").exists(), "nothing renamed outside");
        assert_eq!(std::fs::read(root.join("a").join("moved").join("y.txt")).unwrap(), b"inside");

        let err = guard.hold_ancestors(&b.join("z.txt"), false).unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        symlink(root.join("a").join("moved"), root.join("alias")).unwrap();
        let err = guard.hold_ancestors(&root.join("alias").join("y.txt"), false).unwrap_err();
        assert!(err.contains("symbolic link"), "a link inside the root is not followed either: {err}");
        let err = guard.create_file(&root.join("alias").join("new.txt")).unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        assert!(!root.join("a").join("moved").join("new.txt").exists());
        // No root: nothing is held and the plain rename runs as before.
        let free = LocalPathGuard::default();
        let (p, q) = (outside.join("x.txt"), outside.join("x2.txt"));
        free.hold_ancestors(&p, false).unwrap().rename_to(&p, &free.hold_ancestors(&q, false).unwrap(), &q).unwrap();
        assert!(q.exists());
    }

    /// The fd layer refuses on its own what the name checks would also refuse: a link folder and `..` out of the
    /// root (paths given to the guard unnormalized on purpose).
    #[cfg(target_os = "linux")]
    #[test]
    fn held_parent_refuses_link_and_dotdot_escapes() {
        use std::os::unix::fs::symlink;
        let base = crate::test_dir::tempdir().unwrap();
        let (root, outside) = (base.path().join("root"), base.path().join("outside"));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("link")).unwrap();
        let guard = LocalPathGuard::new(Some(root.to_str().unwrap()), Some(base.path().to_str().unwrap()));
        let refused = |p: PathBuf| {
            let err = guard.held_parent(&p).map(|_| ()).unwrap_err();
            assert!(err.contains("symbolic link or out of the MCP folder limit"), "{}: {err}", p.display());
        };
        refused(root.join("link").join("new.txt"));
        refused(root.join("a").join("..").join("..").join("outside").join("new.txt"));
        refused(root.join("link").join("deeper").join("new.txt"));
        let (dir, name) = guard.held_parent(&root.join("a").join("f.txt")).unwrap().unwrap();
        assert_eq!(name, "f.txt");
        drop(dir);
        assert!(guard.held_parent(&root).unwrap().is_none(), "the root itself has no held parent");
        assert!(LocalPathGuard::default().held_parent(&root.join("a").join("f.txt")).unwrap().is_none());
    }

    /// A file replaced by a link before the rename: `renameat` moves the link itself and never follows it, so the
    /// file it points at stays where it is, unchanged.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_replaced_by_a_link_before_rename_is_moved_as_a_link() {
        use std::os::unix::fs::symlink;
        let base = crate::test_dir::tempdir().unwrap();
        let (root, outside) = (base.path().join("root"), base.path().join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("f.txt"), b"inside").unwrap();
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let guard = LocalPathGuard::new(None, Some(root.to_str().unwrap()));
        let (from, to) = (root.join("f.txt"), root.join("g.txt"));
        let (held_from, held_to) = (guard.hold_ancestors(&from, false).unwrap(), guard.hold_ancestors(&to, false).unwrap());
        std::fs::remove_file(&from).unwrap();
        symlink(outside.join("secret.txt"), &from).unwrap();
        held_from.rename_to(&from, &held_to, &to).unwrap();
        assert!(std::fs::symlink_metadata(&to).unwrap().file_type().is_symlink(), "the link itself was moved");
        assert_eq!(std::fs::read(outside.join("secret.txt")).unwrap(), b"secret");
        let err = guard.open_read(&to).unwrap_err();
        assert!(err.contains("resolves outside"), "and it is still refused by name: {err}");
    }

    /// While `hold_ancestors` holds the folders, the parent can be neither renamed nor removed (so not replaced by
    /// a junction); work inside it goes on; a junction on the way that leads outside is refused.
    #[cfg(windows)]
    #[test]
    fn held_ancestors_cannot_be_swapped_and_a_junction_to_outside_is_refused() {
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        let parent = root.join("a").join("b");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let guard = LocalPathGuard::new(None, Some(root.to_str().unwrap()));
        {
            let _held = guard.hold_ancestors(&parent.join("f.txt"), false).unwrap();
            assert!(std::fs::rename(&parent, root.join("a").join("moved")).is_err(), "rename of the held parent");
            assert!(std::fs::rename(root.join("a"), root.join("a2")).is_err(), "rename of a held ancestor");
            assert!(std::fs::remove_dir(&parent).is_err(), "removing the parent to put a junction there");
            // Normal work inside the held folder still runs.
            std::fs::write(parent.join("x.txt"), b"x").unwrap();
            std::fs::rename(parent.join("x.txt"), parent.join("f.txt")).unwrap();
            assert!(std::fs::read_dir(&parent).unwrap().count() == 1);
        }
        std::fs::rename(&parent, root.join("a").join("b2")).expect("released after drop");

        make_dir_link(&root.join("escape"), &outside);
        let err = guard.hold_ancestors(&root.join("escape").join("f.txt"), false).unwrap_err();
        assert!(err.contains("resolves outside the app-wide MCP folder limit"), "{err}");
        let err = guard.hold_ancestors(&root.join("escape"), true).unwrap_err();
        assert!(err.contains("resolves outside"), "{err}");
        // A junction that stays inside the root is fine; no root holds nothing and allows all.
        make_dir_link(&root.join("alias"), &root.join("a"));
        guard.hold_ancestors(&root.join("alias").join("b2").join("f.txt"), false).unwrap();
        LocalPathGuard::default().hold_ancestors(&outside, true).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn test_local_jail_unc_root() {
        let mgr = McpSecurityManager::new();
        let policy = jail(r"\\srv\share\root");
        let check = |p: &str| mgr.validate_local_path(Some(&policy), p);
        // Lexical part only: the real-location check would need a live share.
        let root = lexical_normalize(Path::new(r"\\srv\share\root")).unwrap();
        assert!(path_within(&lexical_normalize(Path::new(r"\\srv\share\root\f.txt")).unwrap(), &root));
        assert!(check(r"\\srv\share\root\..\x.txt").is_err());
        assert!(check(r"\\srv\share\rootX\f.txt").is_err());
        assert!(check(r"C:\root\f.txt").is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn test_local_jail_normalizes_before_root_check() {
        let mgr = McpSecurityManager::new();
        let policy = jail("/srv/root");
        let check = |p: &str| mgr.validate_local_path(Some(&policy), p);
        assert!(check("/srv/root/../etc/x").is_err());
        assert!(check("/srv/root/a/../../x").is_err());
        assert!(check("/srv/rootX/f").is_err());
        assert_eq!(
            lexical_normalize(Path::new("/srv/root/./a/f")).unwrap(),
            PathBuf::from("/srv/root/a/f")
        );
    }

    #[test]
    fn export_mcp_global_policy_binding() {
        McpGlobalPolicy::export_all_to(Path::new("../src/types/generated")).unwrap();
    }

    #[test]
    fn test_confirmation_token_lifecycle() {
        let mgr = McpSecurityManager::new();
        let paths = vec!["/var/www/old1.txt".to_string(), "/var/www/old2.txt".to_string()];

        let token = mgr.issue_confirmation_token("delete_remote", "prof_123", &paths);
        assert!(mgr.verify_confirmation_token(&token, "delete_remote", "prof_123", &paths).is_ok());

        // Path tampering rejected
        let tampered_paths = vec!["/var/www/old1.txt".to_string(), "/var/www/other.txt".to_string()];
        assert!(mgr.verify_confirmation_token(&token, "delete_remote", "prof_123", &tampered_paths).is_err());

        // Operation tampering rejected
        assert!(mgr.verify_confirmation_token(&token, "chmod", "prof_123", &paths).is_err());

        // Profile tampering rejected
        assert!(mgr.verify_confirmation_token(&token, "delete_remote", "prof_999", &paths).is_err());
    }

    #[test]
    fn a_secret_file_under_another_spelling_is_refused() {
        for path in ["C:/x/key.pem.", "C:/x/key.pem ", "C:/x/.ssh./config", "/home/u/.ssh /known", "/d/firesend-desktop.sqlite-wal"] {
            assert!(is_sensitive_path(path), "{path}");
        }
        for path in ["/x/..", "/x/notes.pem.txt", "/x/.sshd/config", "C:\\x\\a.txt"] {
            assert!(!is_sensitive_path(path), "{path}");
        }
        let dir = crate::test_dir::tempdir().unwrap();
        let secret = dir.path().join(".aws");
        std::fs::create_dir(&secret).unwrap();
        std::fs::write(secret.join("credentials"), b"k").unwrap();
        let refused = |path: PathBuf| McpSecurityManager::new().validate_local_path(None, &path.to_string_lossy()).is_err();
        assert!(refused(secret.join("credentials")) && refused(secret.join(".").join("credentials")));
        let link = dir.path().join("plain");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&secret).output().unwrap().status.success();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&secret, &link).is_ok();
        assert!(made && refused(link.join("credentials")));
        assert!(!refused(dir.path().join("a.txt")));
    }

    #[test]
    fn a_name_two_connections_share_is_not_guessed() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("names.sqlite");
        crate::app_db::init(&db).unwrap();
        for (id, name) in [("a", "web"), ("b", "Web"), ("c", "a"), ("d", "mail")] {
            let input = crate::models::ProfileInput { id: Some(id.into()), name: name.into(), host: "h".into(), port: 22, ..Default::default() };
            crate::app_db::save_profile(&db, &input).unwrap();
        }
        let id = |name: &str| resolve_profile(&db, name).map(|p| p.id);
        assert_eq!(id("mail").unwrap(), "d");
        assert_eq!(id("a").unwrap(), "a", "an id comes before a name");
        let refused = id("web").unwrap_err();
        assert!(refused.contains("use the id") && refused.contains("a (") && refused.contains("b ("), "{refused}");
    }

    #[test]
    fn a_letter_that_grows_in_lower_case_does_not_crash_the_scrubber() {
        let text = format!("{} password=\"x\u{e9}y\" end", "\u{130}".repeat(5));
        let out = McpSecurityManager::new().scrub_secrets(&text);
        assert!(out.ends_with("password=\"[REDACTED]\" end"), "{out}");
    }

    #[test]
    fn test_secret_scrubber() {
        let mgr = McpSecurityManager::new();
        let sample = "Error connecting: password=\"SuperSecret123!\" host=\"1.2.3.4\"";
        let scrubbed = mgr.scrub_secrets(sample);
        assert!(!scrubbed.contains("SuperSecret123!"));
        assert!(scrubbed.contains("[REDACTED]"));

        let pem_sample = "Failed with key:\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0...\n-----END RSA PRIVATE KEY-----\nConnection refused";
        let pem_scrubbed = mgr.scrub_secrets(pem_sample);
        assert!(!pem_scrubbed.contains("MIIEowIBAAKCAQEA0"));
        assert!(pem_scrubbed.contains("[REDACTED_PRIVATE_KEY]"));
    }
}
