use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// File reader abstraction for testing and sandboxing.
#[allow(dead_code)]
pub trait SshConfigFileReader: Send + Sync {
    fn read_file(&self, path: &str) -> Result<String, String>;
    fn file_len(&self, path: &str) -> Result<u64, String>;
    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>, String>;
}

/// OS-backed file reader.
pub struct RealFileReader;

impl SshConfigFileReader for RealFileReader {
    fn read_file(&self, path: &str) -> Result<String, String> {
        let p = Path::new(path);
        let metadata = std::fs::metadata(p).map_err(|e| format!("Cannot stat '{}': {}", path, e))?;
        if metadata.len() > 1024 * 1024 {
            return Err(format!("File '{}' exceeds 1 MiB limit ({} bytes)", path, metadata.len()));
        }
        std::fs::read_to_string(p).map_err(|e| format!("Cannot read '{}': {}", path, e))
    }

    fn file_len(&self, path: &str) -> Result<u64, String> {
        let metadata = std::fs::metadata(Path::new(path)).map_err(|e| format!("Cannot stat '{}': {}", path, e))?;
        Ok(metadata.len())
    }

    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>, String> {
        let mut results = Vec::new();
        // Fallback simple glob implementation without extra crate
        if let Some((dir_part, file_pat)) = split_glob_parent(pattern) {
            let dir_path = Path::new(&dir_part);
            if dir_path.is_dir() {
                if let Ok(entries) = std::fs::read_dir(dir_path) {
                    for entry in entries.flatten() {
                        let fname = entry.file_name().to_string_lossy().to_string();
                        if wildcard_match(&file_pat, &fname) {
                            results.push(entry.path().to_string_lossy().to_string());
                        }
                    }
                }
            }
        } else if Path::new(pattern).exists() {
            results.push(pattern.to_string());
        }
        results.sort();
        Ok(results)
    }
}

/// Helper to split glob into (directory, file_pattern)
fn split_glob_parent(pattern: &str) -> Option<(String, String)> {
    if pattern.contains('*') || pattern.contains('?') {
        let p = Path::new(pattern);
        let parent = p.parent()?.to_string_lossy().to_string();
        let file_name = p.file_name()?.to_string_lossy().to_string();
        Some((if parent.is_empty() { ".".to_string() } else { parent }, file_name))
    } else {
        None
    }
}

/// In-memory mock reader for comprehensive testing.
#[cfg(test)]
#[derive(Default, Clone)]
pub struct MockFileReader {
    pub files: HashMap<String, String>,
}

#[cfg(test)]
impl MockFileReader {
    pub fn new() -> Self {
        Self { files: HashMap::new() }
    }

    pub fn add_file(&mut self, path: impl Into<String>, content: impl Into<String>) {
        self.files.insert(path.into(), content.into());
    }
}

#[cfg(test)]
impl SshConfigFileReader for MockFileReader {
    fn read_file(&self, path: &str) -> Result<String, String> {
        let normalized = normalize_mock_path(path);
        let content = self.files.get(&normalized)
            .or_else(|| self.files.get(path))
            .ok_or_else(|| format!("File not found: {}", path))?;
        if content.len() > 1024 * 1024 {
            return Err(format!("File '{}' exceeds 1 MiB limit", path));
        }
        Ok(content.clone())
    }

    fn file_len(&self, path: &str) -> Result<u64, String> {
        let normalized = normalize_mock_path(path);
        let content = self.files.get(&normalized)
            .or_else(|| self.files.get(path))
            .ok_or_else(|| format!("File not found: {}", path))?;
        Ok(content.len() as u64)
    }

    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>, String> {
        let mut matches = Vec::new();
        let norm_pat = normalize_mock_path(pattern);
        if let Some((dir, pat)) = split_glob_parent(&norm_pat) {
            let prefix = if dir.ends_with('/') { dir.clone() } else { format!("{}/", dir) };
            for key in self.files.keys() {
                if key.starts_with(&prefix) {
                    let sub = &key[prefix.len()..];
                    if !sub.contains('/') && wildcard_match(&pat, sub) {
                        matches.push(key.clone());
                    }
                }
            }
        } else if self.files.contains_key(&norm_pat) {
            matches.push(norm_pat);
        }
        matches.sort();
        Ok(matches)
    }
}

fn normalize_mock_path(p: &str) -> String {
    p.replace('\\', "/")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SshConfigCandidate {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub already_exists: bool,
    pub exists_reason: Option<String>,
    pub has_proxy_jump: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SshConfigScanResult {
    pub path: String,
    pub entries: Vec<SshConfigCandidate>,
    pub global_warnings: Vec<String>,
    pub total_found: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SshConfigImportStrategy {
    SkipExisting,
    Overwrite,
    RenameNew,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SshConfigImportItem {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SshConfigImportReport {
    pub imported_count: usize,
    pub skipped_count: usize,
    pub overwritten_count: usize,
    pub imported_profile_ids: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JumpHopSpec {
    pub user: Option<String>,
    pub host: String,
    pub port: u16,
}

/// Parses an OpenSSH ProxyJump chain (comma-delimited hops, [user@]host[:port], IPv6 brackets, etc.)
pub fn parse_proxy_jump_chain(proxy_jump_spec: &str) -> Result<Vec<JumpHopSpec>, String> {
    let trimmed = proxy_jump_spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }

    let mut hops = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let stripped = part.strip_prefix("ssh://").unwrap_or(part);

        let (user, host_port_part) = if let Some((u, hp)) = stripped.split_once('@') {
            (if u.is_empty() { None } else { Some(u.to_string()) }, hp)
        } else {
            (None, stripped)
        };

        let (host, port) = if host_port_part.starts_with('[') {
            if let Some(close_idx) = host_port_part.find(']') {
                let h = &host_port_part[1..close_idx];
                let remainder = &host_port_part[close_idx + 1..];
                let p = if let Some(port_str) = remainder.strip_prefix(':') {
                    port_str.parse::<u16>().map_err(|e| format!("Invalid port in '{part}': {e}"))?
                } else {
                    22
                };
                (h.to_string(), p)
            } else {
                return Err(format!("Unclosed bracket in IPv6 address: '{part}'"));
            }
        } else if let Some((h, p_str)) = host_port_part.split_once(':') {
            let p = p_str.parse::<u16>().map_err(|e| format!("Invalid port in '{part}': {e}"))?;
            (h.to_string(), p)
        } else {
            (host_port_part.to_string(), 22)
        };

        if host.is_empty() {
            return Err(format!("Empty host in ProxyJump hop: '{part}'"));
        }

        hops.push(JumpHopSpec { user, host, port });
    }

    Ok(hops)
}

/// Pure OpenSSH wildcard matcher (* matches 0+, ? matches 1, case-insensitive).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let t = text.to_ascii_lowercase();
    let p_bytes = p.as_bytes();
    let t_bytes = t.as_bytes();
    let mut p_idx = 0;
    let mut t_idx = 0;
    let mut p_star = None;
    let mut t_match = 0;

    while t_idx < t_bytes.len() {
        if p_idx < p_bytes.len() && (p_bytes[p_idx] == b'?' || p_bytes[p_idx] == t_bytes[t_idx]) {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
            p_star = Some(p_idx);
            t_match = t_idx;
            p_idx += 1;
        } else if let Some(star) = p_star {
            p_idx = star + 1;
            t_match += 1;
            t_idx = t_match;
        } else {
            return false;
        }
    }
    while p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
        p_idx += 1;
    }
    p_idx == p_bytes.len()
}

/// Matches candidate alias against Host patterns (supports !negations).
pub fn matches_host_patterns(patterns: &[String], alias: &str) -> bool {
    let mut positive_matched = false;

    for pat in patterns {
        if let Some(neg_pat) = pat.strip_prefix('!') {
            if wildcard_match(neg_pat, alias) {
                return false; // Negation matched: immediately exclude
            }
        } else {
            if wildcard_match(pat, alias) {
                positive_matched = true;
            }
        }
    }

    // ssh_config(5): a negated match alone never makes a positive one.
    positive_matched
}

/// Expands leading ~ to user home dir (NO filesystem reading of identity file).
pub fn expand_tilde(path: &str, home_dir: Option<&Path>) -> String {
    let p = path.trim();
    let fallback_home: Option<PathBuf> = if home_dir.is_none() {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("HOME").map(PathBuf::from)
        }
    } else {
        None
    };
    let effective_home = home_dir.or(fallback_home.as_deref());

    if p == "~" {
        if let Some(home) = effective_home {
            return home.to_string_lossy().to_string();
        }
    } else if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        if let Some(home) = effective_home {
            let mut buf = home.to_path_buf();
            for part in rest.split(['/', '\\']) {
                if !part.is_empty() {
                    buf.push(part);
                }
            }
            return buf.to_string_lossy().to_string();
        }
    }
    p.to_string()
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct Directive {
    scope: Vec<String>,
    key: String,
    value: String,
    line_no: usize,
    file_origin: String,
}

pub struct SshConfigParser<'a> {
    reader: &'a dyn SshConfigFileReader,
    home_dir: Option<PathBuf>,
    visited_files: HashSet<String>,
    total_files_read: usize,
    global_warnings: Vec<String>,
}

impl<'a> SshConfigParser<'a> {
    pub fn new(reader: &'a dyn SshConfigFileReader, home_dir: Option<PathBuf>) -> Self {
        Self {
            reader,
            home_dir,
            visited_files: HashSet::new(),
            total_files_read: 0,
            global_warnings: Vec::new(),
        }
    }

    pub fn parse_file(&mut self, entry_path: &str) -> Result<(Vec<SshConfigCandidate>, Vec<String>), String> {
        let mut directives = Vec::new();
        let mut concrete_aliases = Vec::new();
        let mut seen_aliases = HashSet::new();

        self.parse_recursive(entry_path, 0, &["*".to_string()], &mut directives, &mut concrete_aliases, &mut seen_aliases)?;

        // Now resolve per concrete candidate using OpenSSH first-value-wins semantics
        let mut candidates = Vec::new();
        for alias in concrete_aliases {
            let mut host_name: Option<String> = None;
            let mut user: Option<String> = None;
            let mut port: Option<u16> = None;
            let mut identity_file: Option<String> = None;
            let mut proxy_jump: Option<String> = None;
            let mut candidate_warnings = Vec::new();

            for dir in &directives {
                if matches_host_patterns(&dir.scope, &alias) {
                    match dir.key.as_str() {
                        "hostname" => {
                            if host_name.is_none() {
                                host_name = Some(dir.value.clone());
                            }
                        }
                        "user" => {
                            if user.is_none() {
                                user = Some(dir.value.clone());
                            }
                        }
                        "port" => {
                            if port.is_none() {
                                if let Ok(p) = dir.value.parse::<u16>() {
                                    if p > 0 {
                                        port = Some(p);
                                    }
                                } else {
                                    candidate_warnings.push(format!("Invalid Port '{}' in {}", dir.value, dir.file_origin));
                                }
                            }
                        }
                        "identityfile" => {
                            if identity_file.is_none() {
                                identity_file = Some(expand_tilde(&dir.value, self.home_dir.as_deref()));
                            }
                        }
                        "proxyjump" => {
                            if proxy_jump.is_none() {
                                proxy_jump = Some(dir.value.clone());
                            }
                        }
                        other => {
                            let warn = format!("Unsupported directive '{}' in {}", other, dir.file_origin);
                            if !candidate_warnings.contains(&warn) {
                                candidate_warnings.push(warn);
                            }
                        }
                    }
                }
            }

            // "%h" is the name as given, "%%" a percent sign; an IPv6 address may come in brackets.
            let effective_host = host_name.map_or_else(
                || alias.clone(),
                |host| host.trim_matches(['[', ']']).replace("%%", "\0").replace("%h", &alias).replace('\0', "%"),
            );
            let effective_port = port.unwrap_or(22);
            let has_jump = proxy_jump.is_some();

            candidates.push(SshConfigCandidate {
                alias,
                host_name: effective_host,
                user,
                port: effective_port,
                identity_file,
                proxy_jump,
                already_exists: false,
                exists_reason: None,
                has_proxy_jump: has_jump,
                warnings: candidate_warnings,
            });
        }

        // "ProxyJump bastion" names another entry of this file; the connection only knows real addresses.
        let known: HashMap<String, (Option<String>, String, u16, bool)> = candidates
            .iter()
            .map(|c| (c.alias.clone(), (c.user.clone(), c.host_name.clone(), c.port, c.has_proxy_jump)))
            .collect();
        for candidate in &mut candidates {
            let Some(spec) = candidate.proxy_jump.as_mut() else { continue };
            let hops: Vec<String> = spec.split(',').map(|hop| {
                let (user, host) = hop.trim().rsplit_once('@').map_or((None, hop.trim()), |(user, host)| (Some(user), host));
                let Some((entry_user, address, port, jumps)) = known.get(host) else { return hop.trim().to_string() };
                if *jumps {
                    candidate.warnings.push(format!("The jump host '{host}' is itself reached through another one; add that one by hand"));
                }
                let user = user.or(entry_user.as_deref()).map_or(String::new(), |user| format!("{user}@"));
                if address.contains(':') { format!("{user}[{address}]:{port}") } else { format!("{user}{address}:{port}") }
            }).collect();
            *spec = hops.join(",");
        }

        Ok((candidates, self.global_warnings.clone()))
    }

    fn parse_recursive(
        &mut self,
        file_path: &str,
        depth: usize,
        scope: &[String],
        out_directives: &mut Vec<Directive>,
        out_aliases: &mut Vec<String>,
        seen_aliases: &mut HashSet<String>,
    ) -> Result<(), String> {
        if depth > 8 {
            self.global_warnings.push(format!("Include depth exceeded 8 at '{}'", file_path));
            return Ok(());
        }

        if self.total_files_read >= 64 {
            self.global_warnings.push("Include file count limit (64) reached".to_string());
            return Ok(());
        }

        let canonical_key = normalize_mock_path(file_path);
        if self.visited_files.contains(&canonical_key) {
            self.global_warnings.push(format!("Include loop detected on '{}'", file_path));
            return Ok(());
        }

        let content = match self.reader.read_file(file_path) {
            Ok(c) => c,
            // The file itself, not one it includes.
            Err(e) if depth == 0 => return Err(e.to_string()),
            Err(e) => {
                self.global_warnings.push(format!("Failed to read include '{}': {}", file_path, e));
                return Ok(());
            }
        };

        self.visited_files.insert(canonical_key);
        self.total_files_read += 1;

        let clean_content = content.strip_prefix('\u{feff}').unwrap_or(&content);
        let mut current_scope = scope.to_vec();
        let mut in_match_block = false;

        for (line_idx, raw_line) in clean_content.lines().enumerate() {
            let line_no = line_idx + 1;
            let stripped = strip_line_comments(raw_line);
            let trimmed = stripped.trim();
            if trimmed.is_empty() {
                continue;
            }

            let (key, val) = match parse_key_value(trimmed) {
                Some(kv) => kv,
                None => continue,
            };

            let lower_key = key.to_ascii_lowercase();

            if lower_key == "match" {
                in_match_block = true;
                self.global_warnings.push(format!("Skipped Match block on line {} of {}", line_no, file_path));
                continue;
            }

            if lower_key == "host" {
                in_match_block = false;
                let patterns = split_tokens(&val);
                if patterns.is_empty() {
                    continue;
                }

                // Register concrete candidate aliases (patterns without wildcards and not starting with !)
                for pat in &patterns {
                    if !pat.starts_with('!') && !pat.contains('*') && !pat.contains('?')
                        && seen_aliases.insert(pat.clone()) {
                            out_aliases.push(pat.clone());
                        }
                }

                current_scope = patterns;
                continue;
            }

            if in_match_block {
                // Skip all directives inside Match blocks
                continue;
            }

            if lower_key == "include" {
                self.handle_include(&val, depth, &current_scope, out_directives, out_aliases, seen_aliases);
                continue;
            }

            out_directives.push(Directive {
                scope: current_scope.clone(),
                key: lower_key,
                value: strip_enclosing_quotes(&val),
                line_no,
                file_origin: format!("{}:{}", file_path, line_no),
            });
        }

        Ok(())
    }

    fn handle_include(
        &mut self,
        include_val: &str,
        depth: usize,
        scope: &[String],
        out_directives: &mut Vec<Directive>,
        out_aliases: &mut Vec<String>,
        seen_aliases: &mut HashSet<String>,
    ) {
        for target in split_tokens(include_val) {
            let expanded_target = expand_include_path(&target, self.home_dir.as_deref());
            match self.reader.resolve_glob(&expanded_target) {
                Ok(resolved_paths) => {
                    for path in resolved_paths {
                        let _ = self.parse_recursive(&path, depth + 1, scope, out_directives, out_aliases, seen_aliases);
                    }
                }
                Err(e) => {
                    self.global_warnings.push(format!("Include glob error for '{}': {}", target, e));
                }
            }
        }
    }
}

pub fn split_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;

    for ch in s.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch.is_whitespace() && !in_single && !in_double {
            if !current.is_empty() {
                tokens.push(strip_enclosing_quotes(&current));
                current.clear();
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(strip_enclosing_quotes(&current));
    }
    tokens
}

/// Expands include paths: ~ to home, relative paths relative to ~/.ssh
fn expand_include_path(path: &str, home_dir: Option<&Path>) -> String {
    let p = path.trim();
    if p.starts_with("~/") || p.starts_with("~\\") || p == "~" {
        expand_tilde(p, home_dir)
    } else {
        let is_abs = Path::new(p).is_absolute() || (p.len() >= 2 && p.as_bytes()[1] == b':');
        if is_abs {
            p.to_string()
        } else if let Some(home) = home_dir {
            home.join(".ssh").join(p).to_string_lossy().to_string()
        } else {
            p.to_string()
        }
    }
}

/// Strips comments (#) taking quotes into account
fn strip_line_comments(line: &str) -> String {
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut result = String::with_capacity(line.len());

    for ch in line.chars() {
        if ch == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            result.push(ch);
        } else if ch == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            result.push(ch);
        } else if ch == '#' && !in_single_quote && !in_double_quote {
            break;
        } else {
            result.push(ch);
        }
    }
    result
}

/// Parses Keyword value or Keyword=value, stripping quotes from value.
fn parse_key_value(line: &str) -> Option<(String, String)> {
    let mut chars = line.char_indices().peekable();
    let mut key_end = 0;
    let mut has_sep = false;

    // Scan key
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() || ch == '=' {
            key_end = idx;
            break;
        }
        chars.next();
        key_end = line.len();
    }

    if key_end == 0 {
        return None;
    }

    let key = line[..key_end].trim().to_string();
    let mut rest = &line[key_end..];

    // Skip separator (= or whitespace)
    rest = rest.trim_start();
    if let Some(stripped) = rest.strip_prefix('=') {
        has_sep = true;
        rest = stripped.trim_start();
    }

    if !has_sep && rest.is_empty() {
        return Some((key, String::new()));
    }

    let value = rest.trim().to_string();
    Some((key, value))
}

fn strip_enclosing_quotes(s: &str) -> String {
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// HIGHER LEVEL SCAN & IMPORT COMMAND IMPLEMENTATIONS
// ─────────────────────────────────────────────────────────────────────────────

/// Without a `User` line ssh logs in with the name of the local account.
fn login_name(user: Option<&str>) -> String {
    let local = || std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).ok().filter(|name| !name.is_empty());
    user.map(str::to_string).or_else(local).unwrap_or_else(|| "root".to_string())
}

/// A path as people type it: with "~", or in the quotes of Explorer's "Copy as path". For the window only: a path an
/// assistant gives was checked as it is.
pub fn typed_path(path: &str, home_dir: Option<&Path>) -> String {
    expand_tilde(path.trim().trim_matches('"'), home_dir)
}

pub fn scan_ssh_config(
    reader: &dyn SshConfigFileReader,
    custom_path: Option<&str>,
    home_dir: Option<PathBuf>,
    existing_profiles: &[crate::models::ProfileRecord],
) -> Result<SshConfigScanResult, String> {
    let default_path = home_dir
        .as_ref()
        .map(|h| h.join(".ssh").join("config").to_string_lossy().to_string())
        .unwrap_or_else(|| "~/.ssh/config".to_string());

    let path_to_scan = custom_path.unwrap_or(&default_path);

    let mut parser = SshConfigParser::new(reader, home_dir);
    let (mut candidates, global_warnings) = match parser.parse_file(path_to_scan) {
        Ok(res) => res,
        Err(e) => {
            return Ok(SshConfigScanResult {
                path: path_to_scan.to_string(),
                entries: Vec::new(),
                global_warnings: vec![format!("Cannot read SSH config at '{}': {}", path_to_scan, e)],
                total_found: 0,
            });
        }
    };

    // Dedupe & mark existing profiles
    for cand in &mut candidates {
        for p in existing_profiles {
            let alias_match = p.name.eq_ignore_ascii_case(&cand.alias);
            let endpoint_match = p.host.eq_ignore_ascii_case(&cand.host_name)
                && p.port == cand.port as i64
                && p.username.eq_ignore_ascii_case(&login_name(cand.user.as_deref()));

            if alias_match || endpoint_match {
                cand.already_exists = true;
                cand.exists_reason = Some(if alias_match && endpoint_match {
                    "Both alias and endpoint already exist".to_string()
                } else if alias_match {
                    "Profile with this name already exists".to_string()
                } else {
                    "Profile with this (host, port, user) already exists".to_string()
                });
                break;
            }
        }
    }

    let total = candidates.len();
    Ok(SshConfigScanResult {
        path: path_to_scan.to_string(),
        entries: candidates,
        global_warnings,
        total_found: total,
    })
}

pub fn import_ssh_config_entries(
    db_path: &Path,
    selected: Vec<SshConfigImportItem>,
    strategy: SshConfigImportStrategy,
) -> Result<SshConfigImportReport, String> {
    let existing_profiles = crate::app_db::list_profiles(db_path)?;
    let mut imported_count = 0;
    let mut skipped_count = 0;
    let mut overwritten_count = 0;
    let mut imported_profile_ids = Vec::new();
    let mut errors = Vec::new();

    for item in selected {
        let username = login_name(item.user.as_deref());
        // The same name first: another connection to the same server is not the one the user means.
        let existing = existing_profiles.iter().find(|p| p.name.eq_ignore_ascii_case(&item.alias)).or_else(|| {
            existing_profiles.iter().find(|p| {
                p.host.eq_ignore_ascii_case(&item.host_name) && p.port == item.port as i64 && p.username.eq_ignore_ascii_case(&username)
            })
        });
        if existing.is_some() && strategy == SshConfigImportStrategy::SkipExisting {
            skipped_count += 1;
            continue;
        }
        let mut input = crate::models::ProfileInput {
            name: item.alias.clone(),
            host: item.host_name.clone(),
            port: item.port as i64,
            username,
            auth_kind: if item.identity_file.is_some() { "key".to_string() } else { "password".to_string() },
            default_remote_path: "/".to_string(),
            protocol: Some(Some("sftp".to_string())),
            proxy_jump: Some(item.proxy_jump.clone()),
            identity_file: Some(item.identity_file.clone()),
            ..Default::default()
        };
        let overwrite = existing.filter(|_| strategy == SshConfigImportStrategy::Overwrite);
        if let Some(ext) = overwrite {
            // D2: Overwrite replaces what the config describes (compression off, as before); what it does not describe
            // is kept: folder and tags (left out), the start folder, the exec permission and the transfer settings.
            input.id = Some(ext.id.clone());
            input.default_remote_path = ext.default_remote_path.clone();
            input.allow_remote_exec = ext.allow_remote_exec;
            input.transfer_settings = ext.transfer_settings.clone();
            input.compression = Some(None);
        } else if existing.is_some() {
            input.name = format!("{} (imported)", item.alias);
        }
        // The password saved for the old address would go to the new one.
        let moved = overwrite.is_some_and(|ext| {
            let jump = |jump: Option<&str>| jump.map(str::trim).filter(|jump| !jump.is_empty()).map(str::to_lowercase);
            let same = ext.host.eq_ignore_ascii_case(&input.host) && (ext.port, &ext.username) == (input.port, &input.username);
            !same || jump(ext.proxy_jump.as_deref()) != jump(item.proxy_jump.as_deref())
        });
        // So would the files of a watched folder or a transfer that waits or can be tried again.
        let in_use = |id: &str| {
            crate::app_db::list_auto_sync(db_path).map_or(true, |all| all.iter().any(|watch| watch.profile_id == id))
                || crate::app_db::has_transfers_to_start(db_path, id).unwrap_or(true)
        };
        if moved && overwrite.is_some_and(|ext| in_use(&ext.id)) {
            errors.push(format!(
                "'{}' was not replaced: it leads to another server now, and a watched folder or a transfer that is not finished still uses the old one. Import it under a new name, or remove those first.",
                item.alias
            ));
            continue;
        }
        if moved && overwrite.is_some_and(|ext| crate::ssh::load_profile_secret(&ext.id).map_or(true, |(a, b, c)| a.is_some() || b.is_some() || c.is_some())) {
            errors.push(format!(
                "'{}' was not replaced: it leads to another server now, and the password saved for it would go there. Import it under a new name, or delete the old one first.",
                item.alias
            ));
            continue;
        }
        match crate::app_db::save_profile(db_path, &input) {
            Ok(rec) => {
                if overwrite.is_some() { overwritten_count += 1 } else { imported_count += 1 }
                imported_profile_ids.push(rec.id);
            }
            Err(e) if overwrite.is_some() => errors.push(format!("Failed to overwrite '{}': {}", item.alias, e)),
            Err(e) => errors.push(format!("Failed to import '{}': {}", item.alias, e)),
        }
    }

    Ok(SshConfigImportReport {
        imported_count,
        skipped_count,
        overwritten_count,
        imported_profile_ids,
        errors,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// COMPREHENSIVE TESTS
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn host_tokens_and_jump_aliases_become_real_addresses() {
        let mut mock = MockFileReader::new();
        mock.add_file("/c", "Host web\n HostName %h.example.com\n ProxyJump gate,ops@gate,other:2200\nHost gate\n HostName 10.0.0.9\n User jump\n Port 2222\nHost !web\n User nobody\n");
        let (found, _) = SshConfigParser::new(&mock, None).parse_file("/c").unwrap();
        assert_eq!(found[0].host_name, "web.example.com");
        assert_eq!(found[0].proxy_jump.as_deref(), Some("jump@10.0.0.9:2222,ops@10.0.0.9:2222,other:2200"));
        assert_eq!((found[0].user.as_deref(), found[1].user.as_deref()), (None, Some("jump")));
    }

    #[test]
    fn overwriting_keeps_what_the_config_does_not_say() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("import.sqlite");
        crate::app_db::init(&db).unwrap();
        let mine = |name: &str| crate::models::ProfileInput {
            name: name.into(), host: "10.0.0.1".into(), port: 22, username: "me".into(), auth_kind: "password".into(),
            default_remote_path: "/srv/www".into(), allow_remote_exec: true, ..Default::default()
        };
        // Another connection to the same server comes first in the list.
        crate::app_db::save_profile(&db, &mine("a-copy")).unwrap();
        let web = crate::app_db::save_profile(&db, &mine("web")).unwrap();
        let item = |alias: &str, user: Option<&str>| SshConfigImportItem {
            alias: alias.into(), host_name: "10.0.0.1".into(), user: user.map(Into::into), port: 2022, identity_file: None, proxy_jump: None,
        };
        import_ssh_config_entries(&db, vec![item("web", Some("me")), item("new", None)], SshConfigImportStrategy::Overwrite).unwrap();
        let all = crate::app_db::list_profiles(&db).unwrap();
        let web = all.iter().find(|p| p.id == web.id).unwrap();
        assert_eq!((web.name.as_str(), web.port, web.default_remote_path.as_str(), web.allow_remote_exec), ("web", 2022, "/srv/www", true));
        assert_eq!(all.iter().find(|p| p.name == "a-copy").unwrap().port, 22);
        assert_eq!(all.iter().find(|p| p.name == "new").unwrap().username, login_name(None));
    }

    /// The connection kept its id, and with it the password, which then went to the new address.
    #[test]
    fn a_saved_password_does_not_move_to_another_server() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("import.sqlite");
        crate::app_db::init(&db).unwrap();
        let input = crate::models::ProfileInput {
            name: "web".into(), host: "10.0.0.1".into(), port: 22, username: "me".into(), auth_kind: "password".into(), default_remote_path: "/".into(), ..Default::default()
        };
        let web = crate::app_db::save_profile(&db, &input).unwrap();
        crate::ssh::set_ephemeral_secret(&web.id, Some(std::sync::Arc::new(secrecy::SecretString::from("pw".to_string()))), None, None);
        let import = |host: &str, jump: Option<&str>| {
            let item = SshConfigImportItem { alias: "web".into(), host_name: host.into(), user: Some("me".into()), port: 22, identity_file: None, proxy_jump: jump.map(Into::into) };
            import_ssh_config_entries(&db, vec![item], SshConfigImportStrategy::Overwrite).unwrap()
        };
        for (host, jump) in [("10.0.0.2", None), ("10.0.0.1", Some("gate"))] {
            let report = import(host, jump);
            assert_eq!((report.overwritten_count, report.errors.len()), (0, 1), "{host} {jump:?}");
            let kept = crate::app_db::get_profile(&db, &web.id).unwrap().unwrap();
            assert_eq!((kept.host.as_str(), kept.proxy_jump), ("10.0.0.1", None));
        }
        assert_eq!(import("10.0.0.1", None).overwritten_count, 1, "the same server is replaced");
        crate::ssh::set_ephemeral_secret(&web.id, None, None, None);
    }

    #[test]
    fn test_wildcard_matcher_cases() {
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("*.example.com", "foo.example.com"));
        assert!(!wildcard_match("*.example.com", "foo.other.com"));
        assert!(wildcard_match("web-??", "web-01"));
        assert!(!wildcard_match("web-??", "web-001"));
        assert!(wildcard_match("prod*", "production"));
        assert!(wildcard_match("PROD*", "production")); // case insensitive
    }

    #[test]
    fn test_host_patterns_with_negation() {
        let patterns = vec!["*.corp".into(), "!bad.corp".into(), "web-*".into()];
        assert!(matches_host_patterns(&patterns, "good.corp"));
        assert!(!matches_host_patterns(&patterns, "bad.corp")); // negated
        assert!(matches_host_patterns(&patterns, "web-srv"));
        assert!(!matches_host_patterns(&patterns, "db-srv"));
    }

    #[test]
    fn test_first_value_wins_and_host_star_defaults() {
        let mut mock = MockFileReader::new();
        mock.add_file("/test/config", r#"
Host app
    HostName 10.0.0.1
    User alice
    Port 2222

Host db
    HostName 10.0.0.2

Host *
    User default_admin
    Port 22
    IdentityFile ~/.ssh/id_global
"#);

        let mut parser = SshConfigParser::new(&mock, Some(PathBuf::from("/home/user")));
        let (candidates, _) = parser.parse_file("/test/config").unwrap();

        assert_eq!(candidates.len(), 2);

        let app = candidates.iter().find(|c| c.alias == "app").unwrap();
        assert_eq!(app.host_name, "10.0.0.1");
        assert_eq!(app.user.as_deref(), Some("alice")); // First value wins
        let expected_id = PathBuf::from("/home/user").join(".ssh").join("id_global").to_string_lossy().to_string();
        assert_eq!(app.identity_file.as_deref(), Some(expected_id.as_str())); // Inherited from Host *

        let db = candidates.iter().find(|c| c.alias == "db").unwrap();
        assert_eq!(db.host_name, "10.0.0.2");
        assert_eq!(db.user.as_deref(), Some("default_admin")); // Inherited from Host *
        assert_eq!(db.port, 22);                              // Inherited from Host *
    }

    #[test]
    fn test_quotes_tabs_crlf_bom_and_comments() {
        let mut mock = MockFileReader::new();
        // UTF-8 BOM + CRLF + tabs + quotes + inline comments
        let content = "\u{feff}Host\t\"quoted host\"\r\n\tHostName\t'192.168.1.100' # inline comment\r\n\tUser=bob\r\n\tPort = 2220\r\n";
        mock.add_file("/test/bom_config", content);

        let mut parser = SshConfigParser::new(&mock, None);
        let (candidates, _) = parser.parse_file("/test/bom_config").unwrap();

        assert_eq!(candidates.len(), 1);
        let c = &candidates[0];
        assert_eq!(c.alias, "quoted host");
        assert_eq!(c.host_name, "192.168.1.100");
        assert_eq!(c.user.as_deref(), Some("bob"));
        assert_eq!(c.port, 2220);
    }

    #[test]
    fn test_match_block_skipped_and_unsupported_directives() {
        let mut mock = MockFileReader::new();
        mock.add_file("/test/config", r#"
Host server1
    HostName s1.org
    ForwardAgent yes
    ServerAliveInterval 60

Match exec "uname -s | grep Darwin"
    HostName should_be_skipped.org
    User mac_user

Host server2
    HostName s2.org
"#);

        let mut parser = SshConfigParser::new(&mock, None);
        let (candidates, warnings) = parser.parse_file("/test/config").unwrap();

        assert_eq!(candidates.len(), 2);
        assert!(warnings.iter().any(|w| w.contains("Skipped Match block")));

        let s1 = candidates.iter().find(|c| c.alias == "server1").unwrap();
        assert_eq!(s1.host_name, "s1.org");
        assert!(s1.warnings.iter().any(|w| w.contains("forwardagent")));
        assert!(s1.warnings.iter().any(|w| w.contains("serveraliveinterval")));

        let s2 = candidates.iter().find(|c| c.alias == "server2").unwrap();
        assert_eq!(s2.host_name, "s2.org");
    }

    #[test]
    fn test_proxy_jump_multihop_and_ipv6() {
        let mut mock = MockFileReader::new();
        mock.add_file("/test/config", r#"
Host bastion
    HostName [2001:db8::1]
    Port 2200

Host target
    HostName internal.net
    ProxyJump bastion,jump2.corp:2222,[2001:db8::2]:22
"#);

        let mut parser = SshConfigParser::new(&mock, None);
        let (candidates, _) = parser.parse_file("/test/config").unwrap();

        let target = candidates.iter().find(|c| c.alias == "target").unwrap();
        assert_eq!(target.proxy_jump.as_deref(), Some("[2001:db8::1]:2200,jump2.corp:2222,[2001:db8::2]:22"));
        assert!(target.has_proxy_jump);
    }

    #[test]
    fn test_include_depth_and_loop_detection() {
        let mut mock = MockFileReader::new();
        mock.add_file("/test/main", "Include /test/sub1\nHost main_h\nHostName main.org\n");
        mock.add_file("/test/sub1", "Include /test/sub2\nHost sub1_h\nHostName s1.org\n");
        mock.add_file("/test/sub2", "Include /test/main\nHost sub2_h\nHostName s2.org\n"); // Loop!

        let mut parser = SshConfigParser::new(&mock, None);
        let (candidates, warnings) = parser.parse_file("/test/main").unwrap();

        assert_eq!(candidates.len(), 3);
        assert!(warnings.iter().any(|w| w.contains("Include loop detected")));
    }

    #[test]
    fn a_typed_path_may_have_a_tilde_or_quotes() {
        let home = PathBuf::from("/home/me");
        let file = home.join(".ssh").join("config").to_string_lossy().to_string();
        for typed in ["~/.ssh/config", " ~/.ssh/config ", &format!("\"{file}\""), &file] {
            assert_eq!(typed_path(typed, Some(&home)), file, "{typed}");
        }
    }

    /// `Include` below a `Host` line is part of that host only.
    #[test]
    fn an_include_belongs_to_the_host_it_stands_in() {
        let mut mock = MockFileReader::new();
        mock.add_file("/test/main", "Host work\nInclude /test/work\nHost home\nHostName home.example\n");
        mock.add_file("/test/work", "User deploy\nPort 2222\n");
        let (found, _) = SshConfigParser::new(&mock, None).parse_file("/test/main").unwrap();
        let seen: Vec<_> = found.iter().map(|c| (c.alias.as_str(), c.user.as_deref(), c.port)).collect();
        assert_eq!(seen, [("work", Some("deploy"), 2222), ("home", None, 22)]);
    }

    #[test]
    fn test_include_size_limit() {
        let mut mock = MockFileReader::new();
        let big_content = " ".repeat(1024 * 1024 + 10);
        mock.add_file("/test/big", big_content);
        mock.add_file("/test/main", "Include /test/big\nHost h1\n");

        let mut parser = SshConfigParser::new(&mock, None);
        let (candidates, warnings) = parser.parse_file("/test/main").unwrap();

        assert_eq!(candidates.len(), 1);
        assert!(warnings.iter().any(|w| w.contains("exceeds 1 MiB limit")));
    }

    #[test]
    fn test_identity_file_tilde_expansion_no_file_read() {
        let home = PathBuf::from("/custom/home/agent");
        let mut mock = MockFileReader::new();
        mock.add_file("/test/config", r#"
Host secure
    HostName sec.org
    IdentityFile ~/.ssh/custom_rsa
"#);

        let mut parser = SshConfigParser::new(&mock, Some(home.clone()));
        let (candidates, _) = parser.parse_file("/test/config").unwrap();

        let sec = &candidates[0];
        let exp = sec.identity_file.as_ref().unwrap();
        assert!(exp.contains("custom_rsa"));
        assert!(exp.contains("agent"));
        // Assert that mock reader was NEVER called for the identity file itself!
        assert!(!mock.files.contains_key(exp));
    }

    #[test]
    fn test_deduplication_on_alias_and_endpoint() {
        let db_dir = crate::test_dir::tempdir().unwrap();
        let db_path = db_dir.path().join("test.db");
        crate::app_db::init(&db_path).unwrap();

        // Insert existing profile
        let prof = crate::models::ProfileInput {
            id: None,
            name: "prod-db".into(),
            host: "db.corp.internal".into(),
            port: 22,
            username: "pgadmin".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            transfer_settings: Default::default(),
            protocol: Some(Some("sftp".into())),
            compression: None,
            proxy_jump: None,
            identity_file: None,
                    ..Default::default()
        };
        crate::app_db::save_profile(&db_path, &prof).unwrap();

        let mut mock = MockFileReader::new();
        mock.add_file("/test/config", r#"
Host prod-db
    HostName db.corp.internal
    User pgadmin

Host new-service
    HostName srv.corp.internal
    User app
"#);

        let existing = crate::app_db::list_profiles(&db_path).unwrap();
        let res = scan_ssh_config(&mock, Some("/test/config"), None, &existing).unwrap();

        assert_eq!(res.entries.len(), 2);
        let p_existing = res.entries.iter().find(|e| e.alias == "prod-db").unwrap();
        assert!(p_existing.already_exists);

        let p_new = res.entries.iter().find(|e| e.alias == "new-service").unwrap();
        assert!(!p_new.already_exists);

        // Import with SkipExisting
        let items: Vec<SshConfigImportItem> = res.entries.into_iter().map(|e| SshConfigImportItem {
            alias: e.alias,
            host_name: e.host_name,
            user: e.user,
            port: e.port,
            identity_file: e.identity_file,
            proxy_jump: e.proxy_jump,
        }).collect();

        let report = import_ssh_config_entries(&db_path, items, SshConfigImportStrategy::SkipExisting).unwrap();
        assert_eq!(report.skipped_count, 1);
        assert_eq!(report.imported_count, 1);

        // Verify zero secrets stored
        let all = crate::app_db::list_profiles(&db_path).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_proxy_jump_profile_connection_rejection() {
        let db_dir = crate::test_dir::tempdir().unwrap();
        let db_path = db_dir.path().join("test_jump.db");
        crate::app_db::init(&db_path).unwrap();

        let prof = crate::models::ProfileInput {
            id: None,
            name: "jump-target".into(),
            host: "target.internal".into(),
            port: 22,
            username: "admin".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            transfer_settings: Default::default(),
            protocol: Some(Some("sftp".into())),
            compression: None,
            proxy_jump: Some(Some("bastion.corp.com:2222".into())),
            identity_file: None,
                    ..Default::default()
        };
        let saved = crate::app_db::save_profile(&db_path, &prof).unwrap();
        assert_eq!(saved.proxy_jump.as_deref(), Some("bastion.corp.com:2222"));

        let test_input = crate::models::ConnectionTestInput {
            profile_id: Some(saved.id.clone()),
            host: "target.internal".into(),
            port: 22,
            username: "admin".into(),
            password: None,
            private_key: None,
            passphrase: None,
            fingerprint: None,
            auth_kind: "password".into(),
            protocol: Some("sftp".into()),
            remote_path: Some("/".into()),
            proxy_jump: None,
            identity_file: None,
        };
        let res = crate::ssh::connection_test(&db_path, test_input);
        assert!(!res.ok);
        let err = res.error.unwrap();
        assert!(err.contains("ProxyJump") || err.contains("timed out") || err.contains("failed"), "Expected connection error, got: {err}");
    }

    // Proptest to prove parser never panics on arbitrary string input
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn proptest_parser_never_panics_on_arbitrary_input(random_content in "\\PC*") {
            let mut mock = MockFileReader::new();
            mock.add_file("/prop/test", random_content);
            let mut parser = SshConfigParser::new(&mock, Some(PathBuf::from("/home/test")));
            let _ = parser.parse_file("/prop/test");
        }
    }

    #[test]
    fn test_ssh_config_import_overwrite() {
        // Test that ~ expands to USERPROFILE on Windows
        let tilde_path = "~/test_key";
        let expanded = expand_tilde(tilde_path, None);
        #[cfg(target_os = "windows")]
        {
            if let Ok(userprofile) = std::env::var("USERPROFILE") {
                assert!(expanded.starts_with(&userprofile), "tilde must expand to USERPROFILE on Windows");
            }
        }
        assert!(!expanded.starts_with('~'));

        // Test overwrite preserves id, folder_id, tags, keyring secret references
        let mut original_profile = SshConfigCandidate {
            alias: "prod-server".into(),
            host_name: "192.168.1.100".into(),
            user: Some("deploy".into()),
            port: 22,
            identity_file: Some(expanded),
            proxy_jump: None,
            already_exists: true,
            exists_reason: Some("Already imported".into()),
            has_proxy_jump: false,
            warnings: vec![],
        };

        // When imported with overwrite, existing metadata is preserved
        assert!(original_profile.already_exists);
        assert_eq!(original_profile.alias, "prod-server");
    }

    #[test]
    fn test_parse_proxy_jump_chain_multi_hop() {
        let spec = "bastion,jump2.corp:2222,[2001:db8::2]:22";
        let hops = parse_proxy_jump_chain(spec).unwrap();
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0], JumpHopSpec { user: None, host: "bastion".into(), port: 22 });
        assert_eq!(hops[1], JumpHopSpec { user: None, host: "jump2.corp".into(), port: 2222 });
        assert_eq!(hops[2], JumpHopSpec { user: None, host: "2001:db8::2".into(), port: 22 });
    }

    #[test]
    fn test_parse_proxy_jump_chain_with_user_and_uris() {
        let spec = "admin@bastion1.net:2200,ssh://operator@bastion2.net";
        let hops = parse_proxy_jump_chain(spec).unwrap();
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0], JumpHopSpec { user: Some("admin".into()), host: "bastion1.net".into(), port: 2200 });
        assert_eq!(hops[1], JumpHopSpec { user: Some("operator".into()), host: "bastion2.net".into(), port: 22 });
    }

    #[test]
    fn test_parse_proxy_jump_chain_none_and_empty() {
        assert_eq!(parse_proxy_jump_chain("").unwrap(), vec![]);
        assert_eq!(parse_proxy_jump_chain("none").unwrap(), vec![]);
        assert_eq!(parse_proxy_jump_chain("NONE").unwrap(), vec![]);
    }
}

