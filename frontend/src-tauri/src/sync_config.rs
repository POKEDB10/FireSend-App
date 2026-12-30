use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeltaSyncConfig {
    pub enabled: bool,
    pub min_file_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeclarativeSyncSpec {
    pub version: Option<String>,
    pub profile: Option<String>,
    pub local_path: String,
    pub remote_path: String,
    pub mode: Option<String>, // "push", "pull", "twoway"
    pub delete_extraneous: Option<bool>,
    pub delta_sync: Option<DeltaSyncConfig>,
    pub ignore_globs: Option<Vec<String>>,
    pub conflict_policy: Option<String>, // "newer", "local", "remote", "skip"
    pub schedule: Option<String>,
}

impl DeclarativeSyncSpec {
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, String> {
        let p = path.as_ref();
        let content = fs::read_to_string(p)
            .map_err(|e| format!("Failed to read sync config from {}: {e}", p.display()))?;
        Self::parse_str(&content)
    }

    pub fn parse_str(content: &str) -> Result<Self, String> {
        let trimmed = content.trim();
        if trimmed.starts_with('{') {
            return serde_json::from_str(trimmed)
                .map_err(|e| format!("Failed to parse sync config JSON: {e}"));
        }

        // Lightweight line-oriented YAML parser for firesend.yaml. What it cannot read is an error: a skipped line may
        // be the one that keeps files from being sent or deleted.
        let mut spec = DeclarativeSyncSpec::default();
        let mut section = "";
        for (number, line) in trimmed.lines().enumerate() {
            let text = line.trim();
            if text.is_empty() || text.starts_with('#') || text == "---" {
                continue;
            }
            let fail = |what: &str| format!("Sync config, line {}: {what}: {text}", number + 1);
            if let Some(item) = text.strip_prefix("- ") {
                if section != "ignore_globs" {
                    return Err(fail("unexpected list item"));
                }
                spec.ignore_globs.get_or_insert_default().push(scalar(item).map_err(fail)?);
                continue;
            }
            let (key, value) = text.split_once(':').ok_or_else(|| fail("expected \"key: value\""))?;
            let (key, value) = (key.trim_end(), scalar(value).map_err(fail)?);
            let yes = || match value.to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(fail("expected true or false")),
            };
            if line.starts_with([' ', '\t']) && section == "delta_sync" {
                let delta = spec.delta_sync.get_or_insert_default();
                match key {
                    "enabled" => delta.enabled = yes()?,
                    "min_file_size_bytes" => delta.min_file_size_bytes = Some(value.parse().map_err(|_| fail("expected a number"))?),
                    _ => return Err(fail("unknown setting")),
                }
                continue;
            }
            section = key;
            match key {
                "delta_sync" | "ignore_globs" if value.is_empty() => {}
                "version" => spec.version = Some(value),
                "profile" => spec.profile = Some(value),
                "local_path" => spec.local_path = value,
                "remote_path" => spec.remote_path = value,
                "mode" => spec.mode = Some(value.to_ascii_lowercase()),
                "delete_extraneous" => spec.delete_extraneous = Some(yes()?),
                "conflict_policy" => spec.conflict_policy = Some(value.to_ascii_lowercase()),
                "schedule" => spec.schedule = Some(value),
                _ => return Err(fail("unknown setting")),
            }
        }

        if spec.local_path.is_empty() || spec.remote_path.is_empty() {
            return Err("Sync config must specify local_path and remote_path".into());
        }

        Ok(spec)
    }
}

/// One YAML value: quoted text, or plain text up to a comment.
fn scalar(raw: &str) -> Result<String, &'static str> {
    let raw = raw.trim();
    if let Some(quote) = raw.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let (value, rest) = raw[1..].split_once(quote).ok_or("missing closing quote")?;
        let rest = rest.trim_start();
        return if rest.is_empty() || rest.starts_with('#') { Ok(value.to_string()) } else { Err("text after the closing quote") };
    }
    if raw.starts_with(['[', '{', '&', '*', '|', '>', '!']) {
        return Err("this form is not supported (write lists one \"- item\" per line and quote special characters)");
    }
    Ok(if raw.starts_with('#') { "" } else { raw.split(" #").next().unwrap_or(raw).trim_end() }.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_declarative_yaml_config() {
        let yaml = r#"
# FireSend declarative sync specification
version: "1"
profile: "production-server"
local_path: "./build/assets"
remote_path: "/var/www/site/assets"
mode: "push"
delete_extraneous: true
conflict_policy: "newer"
schedule: "0 */4 * * *"
delta_sync:
  enabled: true
  min_file_size_bytes: 1048576
ignore_globs:
  - ".git/**"
  - "node_modules/**"
  - "*.tmp"
"#;
        let spec = DeclarativeSyncSpec::parse_str(yaml).expect("parse yaml");
        assert_eq!(spec.version.as_deref(), Some("1"));
        assert_eq!(spec.profile.as_deref(), Some("production-server"));
        assert_eq!(spec.local_path, "./build/assets");
        assert_eq!(spec.remote_path, "/var/www/site/assets");
        assert_eq!(spec.mode.as_deref(), Some("push"));
        assert_eq!(spec.delete_extraneous, Some(true));
        assert_eq!(spec.conflict_policy.as_deref(), Some("newer"));
        assert_eq!(spec.schedule.as_deref(), Some("0 */4 * * *"));

        let delta = spec.delta_sync.expect("delta sync config");
        assert!(delta.enabled);
        assert_eq!(delta.min_file_size_bytes, Some(1048576));

        let globs = spec.ignore_globs.expect("ignore globs");
        assert_eq!(globs, vec![".git/**", "node_modules/**", "*.tmp"]);
    }

    #[test]
    fn test_parse_declarative_json_config() {
        let json = r#"{
            "version": "1",
            "profile": "staging",
            "local_path": "/home/user/app",
            "remote_path": "/opt/app",
            "mode": "twoway",
            "delete_extraneous": false
        }"#;
        let spec = DeclarativeSyncSpec::parse_str(json).expect("parse json");
        assert_eq!(spec.profile.as_deref(), Some("staging"));
        assert_eq!(spec.mode.as_deref(), Some("twoway"));
        assert_eq!(spec.delete_extraneous, Some(false));
    }

    /// A line the reader did not understand was skipped, and what it should have kept out was sent.
    #[test]
    fn what_cannot_be_read_is_refused() {
        let paths = "local_path: ./site\nremote_path: /srv/site\n";
        for (line, why) in [
            ("ignore_globs: [\"*.tmp\"]", "not supported"),
            ("ignore_glob:\n  - \"*.tmp\"", "unknown setting"),
            ("delete_extraneous: yes please", "true or false"),
            ("delta_sync:\n  enable: true", "unknown setting"),
            ("mode \"pull\"", "expected"),
            ("profile: \"web", "closing quote"),
            ("- \"*.tmp\"", "unexpected list item"),
        ] {
            let error = DeclarativeSyncSpec::parse_str(&format!("{paths}{line}\n")).expect_err(line);
            assert!(error.contains(why) && error.contains("line 3") | error.contains("line 4"), "{line}: {error}");
        }
        assert!(DeclarativeSyncSpec::parse_str("local_path: ./site\n").is_err(), "one path is missing");
        assert!(DeclarativeSyncSpec::parse_str(r#"{"local_path":"a","remote_path":"b","ignore":["x"]}"#).is_err());
    }

    #[test]
    fn comments_and_quotes_are_not_part_of_a_value() {
        let spec = DeclarativeSyncSpec::parse_str(
            "---\nlocal_path: C:\\web\\site # build output\nremote_path: \"/srv/a #1\" # the live site\ndelete_extraneous: true # mirror\nprofile: it's mine\nschedule: # none\n",
        )
        .unwrap();
        assert_eq!((spec.local_path.as_str(), spec.remote_path.as_str()), ("C:\\web\\site", "/srv/a #1"));
        assert_eq!((spec.delete_extraneous, spec.profile.as_deref()), (Some(true), Some("it's mine")));
    }
}
