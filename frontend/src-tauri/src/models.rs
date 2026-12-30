use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ApiResponse<T> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl<T> ApiResponse<T>
where
    T: Serialize,
{
    pub fn ok(data: T) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
            code: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(message.into()),
            code: None,
        }
    }

    pub fn err_with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(message.into()),
            code: Some(code.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(default, rename_all = "camelCase")]
#[ts(export)]
pub struct TransferSettings {
    pub max_parallel_files: Option<i64>,
    pub max_parallel_downloads: Option<i64>,
    pub max_parallel_uploads: Option<i64>,
    pub session_pool_size: Option<i64>,
    pub max_connections_per_server: Option<i64>,
    pub keepalive_interval_secs: Option<i64>,
    pub connect_timeout_secs: Option<i64>,
    pub status_timeout_secs: Option<i64>,
    pub sftp_request_kib: Option<i64>,
    pub pipeline_depth: Option<i64>,
    pub large_file_parallel_threshold_mb: Option<i64>,
    pub large_file_streams: Option<i64>,
    pub tcp_buffer_size_kb: Option<i64>,
    pub tcp_keepalive_time_secs: Option<i64>,
    pub retry_cap: Option<i64>,
    pub retry_backoff_ms: Option<i64>,
    pub max_retry_delay_secs: Option<i64>,
    pub resume_on_restart: Option<bool>,
    pub upload_bandwidth_limit_kbps: Option<i64>,
    pub download_bandwidth_limit_kbps: Option<i64>,
    pub alt_rate_limits_enabled: Option<bool>,
    pub alt_upload_bandwidth_limit_kbps: Option<i64>,
    pub alt_download_bandwidth_limit_kbps: Option<i64>,
    pub alt_rate_schedule_from: Option<String>,
    pub alt_rate_schedule_to: Option<String>,
    pub alt_rate_schedule_days: Option<String>,
    pub rate_limit_lan_peers: Option<bool>,
    pub default_download_dir: Option<String>,
    pub upload_conflict_policy: Option<String>,
    pub download_conflict_policy: Option<String>,
    pub case_sensitive_collision_check: Option<bool>,
    pub sanitize_windows_filenames: Option<bool>,
    pub exclude_file_masks: Option<String>,
    pub include_file_masks: Option<String>,
    pub skip_zero_byte_files: Option<bool>,
    pub show_hidden_files: Option<bool>,
    pub mask_match_case_sensitive: Option<bool>,
    pub preserve_timestamps: Option<bool>,
    pub preserve_permissions: Option<bool>,
    pub preserve_owner_group: Option<bool>,
    pub calculate_directory_sizes_before_transfer: Option<bool>,
    pub integrity_verify_sha256: Option<bool>,
    pub quick_verify_size_mtime_first: Option<bool>,
    pub fail_fast_on_hash_mismatch: Option<bool>,
    pub sftp_posix_rename_enabled: Option<bool>,
    pub sftp_fsync_before_close: Option<bool>,
    pub temp_download_directory: Option<String>,
    pub temp_download_file_extension: Option<String>,
    pub text_transfer_mode_newline: Option<String>,
    pub text_transfer_encoding: Option<String>,
    pub text_transfer_extensions: Option<String>,
    pub pause_on_metered_network: Option<bool>,
    pub pause_on_battery_power: Option<bool>,
    pub pause_on_cpu_threshold: Option<i64>,
    pub sync_mode_policy: Option<String>,
    pub sync_delete_extraneous_files: Option<bool>,
    pub sync_comparison_criteria: Option<String>,
    pub sync_preserve_symlinks: Option<String>,
    pub preserve_temp_files_on_failure: Option<bool>,
    pub auto_clear_completed: Option<String>,
    pub enable_experimental_multistream: Option<bool>,
    /// Set only when a profile save's JSON was read (`ProfileInput`): the keys it sent. A save writes those and keeps
    /// the stored value of every other key; `None` (built in Rust) writes the whole set.
    #[serde(skip)]
    #[ts(skip)]
    pub sent_keys: Option<Vec<String>>,
}

impl TransferSettings {
    /// The settings the desktop app starts with. Not `Default` (all `None`): that would turn SHA-256 verification off.
    pub fn app_defaults() -> Self {
        TransferSettings {
            max_parallel_files: Some(24),
            session_pool_size: Some(12),
            keepalive_interval_secs: Some(10),
            connect_timeout_secs: Some(10),
            status_timeout_secs: Some(120),
            sftp_request_kib: Some(4096),
            pipeline_depth: Some(16),
            large_file_parallel_threshold_mb: Some(32),
            large_file_streams: Some(6),
            retry_cap: Some(6),
            retry_backoff_ms: Some(250),
            resume_on_restart: Some(true),
            preserve_temp_files_on_failure: Some(false),
            show_hidden_files: Some(true),
            integrity_verify_sha256: Some(true),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(default, rename_all = "camelCase")]
#[ts(export)]
pub struct DesktopSettings {
    // Shell, Tray & Windows Taskbar
    pub close_to_tray_when_idle: bool,
    pub minimize_to_tray_on_minimize: bool,
    pub start_minimized_to_tray: bool,
    pub start_with_windows: bool,
    /// Sign in to the server used last when the app starts.
    pub reconnect_on_start: bool,
    pub taskbar_progress_enabled: bool,
    pub taskbar_progress_color_mode: Option<String>,
    pub tray_click_action: Option<String>,
    pub show_tray_speed_tooltip: bool,

    // Power Management
    pub prevent_system_sleep_during_transfer: bool,
    pub on_all_transfers_complete_action: Option<String>,

    // Theme, Appearance & Layout
    pub theme: Option<String>,
    pub theme_mode: Option<String>,
    pub accent_color: Option<String>,
    pub ui_density: Option<String>,
    pub ui_font_size: Option<String>,
    pub high_contrast_mode: bool,
    pub file_list_view_mode: Option<String>,
    pub show_file_type_icons: bool,
    pub show_breadcrumbs_bar: bool,
    pub show_quick_filter_bar: bool,
    pub double_click_action: Option<String>,
    pub network_stats_overlay_enabled: bool,

    // Notifications, Audio & Webhooks
    pub desktop_notifications_enabled: bool,
    pub notify_on_transfer_complete: bool,
    pub notify_on_transfer_error: bool,
    pub notify_on_queue_empty: bool,
    pub sound_alerts_enabled: bool,
    pub sound_alert_kind: Option<String>,
    pub suppress_notifications_in_fullscreen: bool,
    pub webhook_notifications_enabled: bool,
    pub webhook_url: Option<String>,
    pub webhook_events_json: Option<String>,

    // SSH, Security & Proxy
    pub ssh_compression_level: Option<String>,
    pub ssh_cipher_preference: Option<String>,
    pub ssh_kex_algorithms: Option<String>,
    pub ssh_mac_algorithms: Option<String>,
    pub ssh_host_key_algorithms: Option<String>,
    pub ssh_host_key_policy: Option<String>,
    pub ssh_agent_forwarding: bool,
    pub ssh_session_rekey_bytes_mb: Option<i64>,
    pub ssh_session_rekey_time_mins: Option<i64>,
    pub custom_ssh_config_file_path: Option<String>,
    pub known_hosts_file_path: Option<String>,
    pub proxy_type: Option<String>,
    pub proxy_host: Option<String>,
    pub proxy_port: Option<i64>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    pub auto_reconnect_on_drop: bool,
    pub auto_reconnect_max_attempts: Option<i64>,
    pub remote_directory_cache_ttl_secs: Option<i64>,

    // Terminal & SSH Console
    pub terminal_font_family: Option<String>,
    pub terminal_font_size: Option<i64>,
    pub terminal_cursor_style: Option<String>,
    pub terminal_cursor_blink: bool,
    pub terminal_scrollback_lines: Option<i64>,
    pub terminal_color_scheme: Option<String>,
    pub terminal_copy_on_select: bool,
    pub terminal_right_click_paste: bool,
    pub terminal_bell_sound: bool,

    // External Diff & Comparison Tools
    pub diff_tool_preset: Option<String>,
    pub diff_tool_executable_path: Option<String>,
    pub diff_tool_arguments_template: Option<String>,

    // External & Built-in Editor
    pub external_editor_preset: Option<String>,
    pub external_editor_executable_path: Option<String>,
    pub external_editor_arguments_template: Option<String>,
    pub external_editor_auto_upload_on_save: bool,
    pub editor_font_family: Option<String>,
    pub editor_font_size: Option<i64>,
    pub editor_tab_size: Option<i64>,
    pub editor_word_wrap: bool,
    pub editor_line_numbers: bool,
    pub editor_highlight_active_line: bool,
    pub viewer_large_file_behavior: Option<String>,
    pub viewer_max_preview_mb: Option<i64>,
    pub viewer_hex_preview_bytes: Option<i64>,

    // Archive Engine
    pub archive_default_format: Option<String>,
    pub archive_compression_level: Option<i64>,
    pub archive_extract_mode: Option<String>,
    pub archive_auto_delete_source_after_extraction: bool,
    pub archive_test_integrity_after_creation: bool,

    // Security & Privacy Vault
    pub master_password_vault_enabled: bool,
    pub auto_lock_vault_timeout_mins: Option<i64>,
    pub clear_clipboard_after_paste_secs: Option<i64>,
    pub sanitize_log_credentials: bool,

    // Diagnostics & Logging
    pub low_resource_mode: bool,
    pub force_reduced_motion: bool,
    pub system_stats_enabled: bool,
    pub suppress_delete_confirm: bool,
    pub suppress_drag_drop_confirm: bool,
    pub suppress_exit_with_active_transfers_confirm: bool,
    pub log_level: Option<String>,
    pub packet_trace_logging: bool,
    pub sftp_raw_command_log: bool,
    pub save_debug_logs_to_disk: bool,
    pub max_log_file_size_mb: Option<i64>,
    pub telemetry_anonymous_crash_reports: bool,

    // Layout & State Migration
    pub local_storage_migration_version: Option<i64>,
    pub local_storage_migration_backup_json: Option<String>,
    pub editor_theme_id: Option<String>,
    pub fullscreen_editor_theme: Option<String>,
    pub custom_editor_themes_json: Option<String>,
    pub local_columns_json: Option<String>,
    pub remote_columns_json: Option<String>,
    pub hide_disconnected_hint: bool,
    pub sidebar_width: Option<i64>,
    pub bottom_dock_height: Option<i64>,
    pub utility_drawer_width: Option<i64>,
    pub workbench_split_ratio: Option<f64>,
    pub local_tree_ratio: Option<f64>,
    pub remote_tree_ratio: Option<f64>,
    pub local_tree_collapsed: bool,
    pub remote_tree_collapsed: bool,
    pub utility_drawer_collapsed: bool,

    // Additional Customizations & Persisted State
    pub custom_themes_json: Option<String>,
    pub hidden_themes_json: Option<String>,
    pub active_theme_id: Option<String>,
    pub window_state_json: Option<String>,
    pub quick_hud_position_json: Option<String>,
    pub bookmarks_json: Option<String>,
    pub sound_volume: Option<f64>,
    pub sound_scheme: Option<String>,
    pub show_hidden_files_pref: Option<bool>,
    pub performance_prefs_json: Option<String>,
    /// What the user changed of the page's own preferences (`services/prefs.js`), a JSON object.
    pub ui_prefs_json: Option<String>,
    pub onboarding_completed: bool,

    // Display formats (spec f8). Any other value reads as None (the app's default).
    /// `auto` | `decimal_si` | `french` | `cyrillic` | `binary_iec` | `bytes`
    #[serde(deserialize_with = "filesize_display_format")]
    pub filesize_display_format: Option<String>,
    /// `iso` | `locale` | `relative`
    #[serde(deserialize_with = "datetime_display_format")]
    pub datetime_display_format: Option<String>,
}

fn filesize_display_format<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    one_of(d, &["auto", "decimal_si", "french", "cyrillic", "binary_iec", "bytes"])
}

fn datetime_display_format<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    one_of(d, &["iso", "locale", "relative"])
}

/// The value when it is one of `allowed`, else None; never an error, so one unknown value cannot fail a settings save.
fn one_of<'de, D: serde::Deserializer<'de>>(d: D, allowed: &[&str]) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_str().filter(|v| allowed.contains(v)).map(str::to_string))
}

impl DesktopSettings {
    /// Fresh-install and factory-reset values (the UI's factory defaults). `Default` (all off) only fills keys missing
    /// from a stored row, and a stored row always has every key.
    pub fn app_defaults() -> Self {
        Self { taskbar_progress_enabled: true, prevent_system_sleep_during_transfer: true, ..Default::default() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WindowState {
    pub width: u32,
    pub height: u32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1480,
            height: 920,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
#[derive(Default)]
pub enum ImportStrategy {
    #[default]
    Merge,
    Replace,
}


#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ImportSummary {
    pub profiles_imported: usize,
    pub settings_restored: bool,
    pub custom_themes_count: usize,
    pub profiles_needing_credentials: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DesktopBackupPayload {
    pub version: u32,
    pub exported_at: i64,
    pub app_version: String,
    pub profiles: Vec<ProfileRecord>,
    pub settings: DesktopSettings,
    pub window_state: Option<WindowState>,
    pub custom_themes_json: Option<String>,
    pub hidden_themes_json: Option<String>,
    pub bookmarks_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<crate::profile_tree::ProfileFolder>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub transfer_settings: Option<TransferSettings>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(default, rename_all = "camelCase")]
#[ts(export)]
pub struct TransferSettingsPatch {
    pub max_parallel_files: Option<i64>,
    pub max_parallel_downloads: Option<i64>,
    pub max_parallel_uploads: Option<i64>,
    pub session_pool_size: Option<i64>,
    pub max_connections_per_server: Option<i64>,
    pub keepalive_interval_secs: Option<i64>,
    pub connect_timeout_secs: Option<i64>,
    pub status_timeout_secs: Option<i64>,
    pub sftp_request_kib: Option<i64>,
    pub pipeline_depth: Option<i64>,
    pub large_file_parallel_threshold_mb: Option<i64>,
    pub large_file_streams: Option<i64>,
    pub tcp_buffer_size_kb: Option<i64>,
    pub tcp_keepalive_time_secs: Option<i64>,
    pub retry_cap: Option<i64>,
    pub retry_backoff_ms: Option<i64>,
    pub max_retry_delay_secs: Option<i64>,
    pub resume_on_restart: Option<bool>,
    pub upload_bandwidth_limit_kbps: Option<i64>,
    pub download_bandwidth_limit_kbps: Option<i64>,
    pub alt_rate_limits_enabled: Option<bool>,
    pub alt_upload_bandwidth_limit_kbps: Option<i64>,
    pub alt_download_bandwidth_limit_kbps: Option<i64>,
    pub alt_rate_schedule_from: Option<String>,
    pub alt_rate_schedule_to: Option<String>,
    pub alt_rate_schedule_days: Option<String>,
    pub rate_limit_lan_peers: Option<bool>,
    pub default_download_dir: Option<String>,
    pub upload_conflict_policy: Option<String>,
    pub download_conflict_policy: Option<String>,
    pub case_sensitive_collision_check: Option<bool>,
    pub sanitize_windows_filenames: Option<bool>,
    pub exclude_file_masks: Option<String>,
    pub include_file_masks: Option<String>,
    pub skip_zero_byte_files: Option<bool>,
    pub show_hidden_files: Option<bool>,
    pub mask_match_case_sensitive: Option<bool>,
    pub preserve_timestamps: Option<bool>,
    pub preserve_permissions: Option<bool>,
    pub preserve_owner_group: Option<bool>,
    pub calculate_directory_sizes_before_transfer: Option<bool>,
    pub integrity_verify_sha256: Option<bool>,
    pub quick_verify_size_mtime_first: Option<bool>,
    pub fail_fast_on_hash_mismatch: Option<bool>,
    pub sftp_posix_rename_enabled: Option<bool>,
    pub sftp_fsync_before_close: Option<bool>,
    pub temp_download_directory: Option<String>,
    pub temp_download_file_extension: Option<String>,
    pub text_transfer_mode_newline: Option<String>,
    pub text_transfer_encoding: Option<String>,
    pub text_transfer_extensions: Option<String>,
    pub pause_on_metered_network: Option<bool>,
    pub pause_on_battery_power: Option<bool>,
    pub pause_on_cpu_threshold: Option<i64>,
    pub sync_mode_policy: Option<String>,
    pub sync_delete_extraneous_files: Option<bool>,
    pub sync_comparison_criteria: Option<String>,
    pub sync_preserve_symlinks: Option<String>,
    pub preserve_temp_files_on_failure: Option<bool>,
    pub auto_clear_completed: Option<String>,
    pub enable_experimental_multistream: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemStatsPayload {
    pub cpu_percent: Option<f32>,
    pub used_memory_bytes: Option<u64>,
    pub total_memory_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsSamplePayload {
    pub timestamp: i64,
    pub upload_speed: u64,
    pub download_speed: u64,
    pub relay_speed: u64,
    pub active_transfers: u64,
    pub queued_transfers: u64,
    pub failed_transfers: u64,
    pub active_delete_jobs: u64,
    pub cpu_percent: Option<f32>,
    pub used_memory_bytes: Option<u64>,
    pub total_memory_bytes: Option<u64>,
    /// Upload and download speed of each server with running transfers, by the connection's id.
    #[ts(type = "{ [id in string]: [number, number] }")]
    pub servers: std::collections::BTreeMap<String, (u64, u64)>,
}

/// One uploaded or downloaded folder with work left: all its files, also the finished ones and those not listed.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferFolderTotals {
    pub batch_id: String,
    #[ts(type = "number")]
    pub files: u64,
    #[ts(type = "number")]
    pub done_files: u64,
    #[ts(type = "number")]
    pub failed_files: u64,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub done_bytes: u64,
}

/// The whole queue in numbers; `transfer_list` holds only its first rows.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferQueueSummary {
    #[ts(type = "number")]
    pub live: u64,
    /// Still to send or receive.
    #[ts(type = "number")]
    pub live_bytes_left: u64,
    #[ts(type = "number")]
    pub failed: u64,
    pub folders: Vec<TransferFolderTotals>,
    /// Changes whenever `transfer_list_completed` would answer something else: that list is long and seldom new.
    pub finished: String,
}

/// A folder row of the queue: `path` below the batch's own folder, empty for all of it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferFolderRef {
    pub batch_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsQueueComposition {
    pub queued: u64,
    pub connecting: u64,
    pub running: u64,
    pub retry_wait: u64,
    pub finalizing: u64,
    pub paused: u64,
    pub failed: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub delete_active: u64,
    pub delete_failed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsProfileTotal {
    pub profile_id: Option<String>,
    pub profile_name: String,
    pub host: Option<String>,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub relay_bytes: u64,
    pub files_transferred: u64,
    pub failed_transfers: u64,
    pub last_activity: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsSessionPoolHealth {
    pub profile_id: String,
    pub profile_name: String,
    pub target_sessions: u64,
    pub total_sessions: u64,
    pub idle_sessions: u64,
    #[serde(default)]
    pub russh_handles: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsWorkerHealth {
    pub active_transfer_count: u64,
    pub pool_count: u64,
    pub total_sessions: u64,
    pub idle_sessions: u64,
    pub target_sessions: u64,
    pub autotune_parallel_limit: u64,
    pub autotune_session_pool_size: u64,
    pub pools: Vec<StatsSessionPoolHealth>,
    #[serde(default)]
    pub russh_success_count: u64,
    #[serde(default)]
    pub russh_fallback_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsConnectionDetails {
    pub connected: bool,
    pub profile_id: Option<String>,
    pub host: Option<String>,
    #[ts(type = "number | null")]
    pub port: Option<i64>,
    pub username: Option<String>,
    pub auth_method: Option<String>,
    pub cipher: Option<String>,
    pub allow_remote_exec: Option<bool>,
    pub session_id: Option<String>,
}

// shortcut: nothing sends this any more; it goes when the user agrees that its export test may go.
#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsErrorRates {
    pub total_attempts: u64,
    pub retry_attempts: u64,
    pub failed_transfers: u64,
    pub total_transfers: u64,
    pub error_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatsSummaryPayload {
    pub generated_at: i64,
    pub session_started_at: i64,
    pub session_duration_ms: i64,
    pub session_upload_bytes: u64,
    pub session_download_bytes: u64,
    pub session_relay_bytes: u64,
    pub session_files_transferred: u64,
    pub queue: StatsQueueComposition,
    pub profiles: Vec<StatsProfileTotal>,
    pub connection: StatsConnectionDetails,
    pub worker_health: StatsWorkerHealth,
    pub system_stats_enabled: bool,
    pub system: Option<SystemStatsPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdaterStatus {
    pub configured: bool,
    pub current_version: String,
    pub endpoint: Option<String>,
    pub source: Option<String>,
    pub check_on_startup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdaterCheckResult {
    pub configured: bool,
    pub current_version: String,
    pub available: bool,
    /// Signed with our key, so the app installs it itself; else the page offers the website.
    pub installable: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub endpoint: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdaterInstallResult {
    pub installed: bool,
    pub version: Option<String>,
    pub will_exit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileRecord {
    pub id: String,
    pub name: String,
    pub host: String,
    #[ts(type = "number")]
    pub port: i64,
    pub username: String,
    pub auth_kind: String,
    pub default_remote_path: String,
    pub allow_remote_exec: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compression: Option<String>,
    pub transfer_settings: TransferSettings,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileInput {
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    #[ts(type = "number")]
    pub port: i64,
    pub username: String,
    #[serde(default = "default_auth_kind", alias = "authMethod", alias = "auth_method")]
    pub auth_kind: String,
    #[serde(default = "default_remote_path", alias = "remotePath", alias = "remote_path")]
    pub default_remote_path: String,
    #[serde(default)]
    pub allow_remote_exec: bool,
    /// Round 39: like the fields below, per key: a key left out keeps the stored value, `null` clears it, a value
    /// sets it (the sidebar sends only the three it edits).
    #[serde(default = "no_settings_sent", deserialize_with = "settings_with_sent_keys")]
    pub transfer_settings: TransferSettings,
    /// Round 34 (D2), this and the five fields below: absent (`None`) keeps the stored value, `null` or "" (an
    /// empty list for tags) clears it (`Some(None)`), a value sets it. A save that leaves a field out never wipes it.
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub protocol: Option<Option<String>>,
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub compression: Option<Option<String>>,
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub proxy_jump: Option<Option<String>>,
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub identity_file: Option<Option<String>>,
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub folder_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "keep_clear_or_set", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tags: Option<Option<Vec<String>>>,
}

/// A profile save whose JSON has no `transferSettings`: it sent none, so every stored key is kept.
fn no_settings_sent() -> TransferSettings {
    TransferSettings { sent_keys: Some(Vec::new()), ..TransferSettings::default() }
}

/// The transfer settings of a profile save, with the keys it sent (`null` or no object: none, so every key is kept).
fn settings_with_sent_keys<'de, D>(deserializer: D) -> Result<TransferSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let sent = value.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let mut settings = if value.is_object() {
        serde_json::from_value::<TransferSettings>(value).map_err(serde::de::Error::custom)?
    } else {
        TransferSettings::default()
    };
    settings.sent_keys = Some(sent);
    Ok(settings)
}

/// A present field, `null` included, is `Some`; serde's `default` leaves an absent one `None` (keep).
fn keep_clear_or_set<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalCreatePathRequest {
    pub local_path: String,
    pub create_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalRenameRequest {
    pub local_path: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalDeleteRequest {
    pub local_paths: Vec<String>,
    /// Delete for good; otherwise the items go to the Recycle Bin (Linux: the Trash).
    #[serde(default)]
    pub permanent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalDeleteProblem {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalDeleteResult {
    pub deleted: Vec<String>,
    /// Still there, because the Recycle Bin cannot take them. Only the user may have them deleted for good.
    pub not_recyclable: Vec<LocalDeleteProblem>,
    pub failed: Vec<LocalDeleteProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SftpReadFileRequest {
    pub profile_id: String,
    pub remote_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SftpWriteFileRequest {
    pub profile_id: String,
    pub remote_path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TerminalWriteInput {
    pub id: String,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TerminalResizeInput {
    pub id: String,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AutoSyncStartInput {
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub mirror_deletions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncWatcherState {
    pub id: String,
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub mirror_deletions: bool,
    pub active: bool,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteDirectoryChangedPayload {
    pub profile_id: String,
    pub path: String,
    pub events: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncDryRunInput {
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncAction {
    pub action: String,
    pub relative_path: String,
    pub local_size: Option<u64>,
    pub remote_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryListRequest {
    pub profile_id: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub event_type_filter: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryRecord {
    pub id: String,
    pub profile_id: Option<String>,
    pub action: String,
    pub subject: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ActivityLogEntry {
    pub id: String,
    pub category: String,
    pub action: String,
    pub subject: String,
    pub details: Option<String>,
    pub profile_id: Option<String>,
    pub status: String,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ActivityLogListRequest {
    pub profile_id: Option<String>,
    pub category: Option<String>,
    pub search: Option<String>,
    #[ts(type = "number | null")]
    pub limit: Option<i64>,
    #[ts(type = "number | null")]
    pub offset: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotSaveRequest {
    pub profile_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotListRequest {
    pub profile_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotActionRequest {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferSnapshot {
    pub id: String,
    pub profile_id: String,
    pub name: String,
    pub items_json: String,
    pub created_at: i64,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SecretInput {
    #[ts(type = "string | null")]
    pub password: Option<secrecy::SecretString>,
    #[ts(type = "string | null")]
    pub private_key: Option<secrecy::SecretString>,
    #[ts(type = "string | null")]
    pub passphrase: Option<secrecy::SecretString>,
}

fn default_auth_kind() -> String {
    "password".to_string()
}

fn default_remote_path() -> String {
    "/".to_string()
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConnectionTestInput {
    pub profile_id: Option<String>,
    pub host: String,
    #[ts(type = "number")]
    pub port: i64,
    pub username: String,
    #[allow(dead_code)]
    #[serde(default = "default_auth_kind", alias = "authMethod", alias = "auth_method")]
    pub auth_kind: String,
    #[allow(dead_code)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[ts(type = "string | null")]
    pub password: Option<secrecy::SecretString>,
    #[ts(type = "string | null")]
    pub private_key: Option<secrecy::SecretString>,
    #[ts(type = "string | null")]
    pub passphrase: Option<secrecy::SecretString>,
    #[serde(default, alias = "defaultRemotePath", alias = "default_remote_path")]
    pub remote_path: Option<String>,
    #[serde(default, alias = "hostFingerprint", alias = "host_fingerprint")]
    pub fingerprint: Option<String>,
    /// Left out: as saved in the connection `profileId`; "" for none.
    #[serde(default)]
    #[ts(optional)]
    pub proxy_jump: Option<String>,
    /// As `proxyJump`.
    #[serde(default)]
    #[ts(optional)]
    pub identity_file: Option<String>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConnectionOpenInput {
    pub profile: ProfileInput,
    pub secret: SecretInput,
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConnectionInfo {
    pub session_id: String,
    pub profile_id: String,
    /// `user@host:port`, with the jump host if there is one: an open file keeps it (`viewer::remote_profile`).
    pub server: String,
    pub host_fingerprint: String,
    pub real_path: String,
    /// Weak host-key type banner (info only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_key_notice: Option<HostKeyNotice>,
    /// Connected, but the system's password store refused the password or key: it is asked for again after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub secret_not_saved: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConnectionProbePayload {
    pub host: String,
    #[ts(type = "number")]
    pub port: i64,
    pub reachable: bool,
    pub latency_ms: Option<i64>,
    pub auth_methods: Vec<String>,
    pub banner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ActiveConnectionInfo {
    pub session_id: String,
    pub profile_id: String,
    /// As in `ConnectionInfo`.
    pub server: String,
    pub host: String,
    #[ts(type = "number")]
    pub port: i64,
    pub username: String,
    pub host_fingerprint: String,
    pub real_path: String,
    pub allow_remote_exec: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

/// State of the primary session as the sidebar shows it (`connection:state` event, `connection_alive`,
/// `connection_reconnect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ConnectionState {
    Connected,
    Reconnecting,
    Disconnected,
    /// Round 34 (D9): a reconnect was refused because the server's key has no pin (HOST_KEY_UNKNOWN). Nothing
    /// retries by itself; the session stays down until the user trusts the key and reconnects.
    #[serde(rename = "needsTrust")]
    NeedsTrust,
}

/// Payload of the `connection:state` event and of `connection_alive` / `connection_reconnect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConnectionStatePayload {
    pub session_id: String,
    pub profile_id: String,
    pub state: ConnectionState,
    /// Short text the UI can show ("Server unreachable", "Server key changed", ...). Absent after a user Disconnect
    /// and while connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub path: String,
    pub is_hidden: bool,
    pub size: u64,
    pub mtime: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_octal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteListPayload {
    pub list: Vec<RemoteEntry>,
    pub real_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteStat {
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub size: u64,
    pub mtime: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_octal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteSetPermissionsRequest {
    pub remote_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atime: Option<u64>,
    pub recursive: bool,
    pub apply_to_subdirs: bool,
    pub apply_to_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteReadPayload {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteDirSizePayload {
    pub path: String,
    pub size: u64,
    /// True if the walk hit a safety cap (very large tree) and the size is a
    /// lower bound. The UI may show a "~" prefix in that case.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteExecPayload {
    pub output: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalPathRequest {
    pub local_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalSearchRequest {
    pub local_path: Option<String>,
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub is_hidden: bool,
    pub size: u64,
    pub mtime: i64,
    /// Off Windows: the name is not valid UTF-8, so `name` and `path` carry U+FFFD instead of the real bytes and
    /// every operation on this entry is refused. Always false on Windows.
    #[serde(default)]
    pub non_utf8_name: bool,
}

/// Search results. `truncated`: the search ended before it had looked everywhere (time or result limit, a folder that
/// cannot be read).
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalSearchPayload {
    pub list: Vec<LocalEntry>,
    pub truncated: bool,
}

/// See [`LocalSearchPayload`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteSearchPayload {
    pub list: Vec<RemoteEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalListPayload {
    pub list: Vec<LocalEntry>,
    pub real_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalStat {
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LocalDirSizePayload {
    pub path: String,
    pub size: u64,
    /// True if the walk hit the safety cap (very large tree) and the size is a
    /// lower bound. The UI may show a "~" prefix in that case.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyTrustInput {
    pub host: String,
    pub fingerprint: String,
}

/// Info banner data for a host whose key type is weaker than Ed25519 (`ssh-rsa`, ECDSA). Never an error: the
/// connect goes on. `code` is `HOST_KEY_WEAK_TYPE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyNotice {
    pub code: String,
    pub key_type: String,
    pub message: String,
}

/// One host key as the mismatch screen shows it. `fingerprint` is lower-case hex as stored; `fingerprintSha256` the
/// OpenSSH form (`SHA256:...`), absent for a legacy MD5 row. Times are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyView {
    /// None: a legacy row stored before key types were recorded.
    pub key_type: Option<String>,
    pub fingerprint: String,
    pub fingerprint_sha256: Option<String>,
    #[ts(type = "number | null")]
    pub first_trusted_at: Option<i64>,
    #[ts(type = "number | null")]
    pub last_seen_at: Option<i64>,
    /// e2: this stored key was learned with the server's proof (round 36, `hostkeys-prove`) and not added again
    /// since. Always false for a key that is not stored (the mismatch screen's received key).
    #[serde(default)]
    pub learned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyDetailsInput {
    /// The `host` of the HOST_KEY_UNKNOWN / HOST_KEY_MISMATCH refusal (or host / host:port).
    pub host: String,
    /// A fingerprint the user pasted to compare with the key the server showed (`SHA256:...`, hex, `MD5:...`).
    #[serde(default)]
    pub pasted: Option<String>,
}

/// Everything the host-key mismatch screen needs: the stored keys with their dates, the key the server showed on
/// the last refused connect of this app run, and what the Trust step does.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyDetails {
    pub host: String,
    pub known_keys: Vec<HostKeyView>,
    /// The key of the last refused connect (unknown or changed) since the app started, None if there was none;
    /// its `lastSeenAt` is when that connect saw it, `firstTrustedAt` is null.
    pub received: Option<HostKeyView>,
    /// Always false since round 21b: the Trust step only adds a key of a type the host has no pin for.
    pub trust_replaces: bool,
    /// Whether the screen may offer Trust for the received key. False for a changed key of a pinned type, a host
    /// with an untyped (legacy) key, a DSA key, or when no refused key is known; then `reason` says why.
    pub can_trust: bool,
    /// Why Trust is not offered (a sentence for the screen, e.g. remove the old key in Known Hosts first); None when
    /// `canTrust` is true.
    pub reason: Option<String>,
    /// Weak-type banner data for the received key.
    pub received_notice: Option<HostKeyNotice>,
    /// Whether `pasted` names the received key; None when nothing was pasted or nothing was received.
    pub pasted_matches: Option<bool>,
}

/// One stored key of the host in a `HostKeyMismatch` payload. Times are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StoredHostKey {
    /// None: a legacy row stored before key types were recorded.
    pub key_type: Option<String>,
    /// OpenSSH form (`SHA256:...`); lower-case hex for a legacy MD5 row.
    pub fingerprint: String,
    #[ts(type = "number | null")]
    pub first_trusted: Option<i64>,
    #[ts(type = "number | null")]
    pub last_seen: Option<i64>,
}

/// Round 34 (D1): the `HOST_KEY_MISMATCH` error. Every refused host key of a pinned host (or a key that is not the
/// fingerprint given for the connect) is this object as a JSON string, built by `host_key_policy::mismatch_error`
/// from the stored keys the failed check read. `error` (also its Display) is the plain text users saw before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HostKeyMismatch {
    /// Always `HOST_KEY_MISMATCH`.
    pub code: String,
    /// The plain text, word for word as before (logs, CLI, toasts).
    pub error: String,
    /// Host id as `known_host_trust` takes it (`host` or `[host]:port`).
    pub host: String,
    pub port: u16,
    pub key_type_presented: String,
    /// The key the server presented, OpenSSH form (`SHA256:...`).
    pub presented_fingerprint: String,
    pub stored: Vec<StoredHostKey>,
    /// Whether the screen may offer Trust (`host_key_policy::trust_refusal`); false for a changed key of a pinned type.
    pub trust_allowed: bool,
    pub trust_refused_reason: Option<String>,
    /// As before for the connect dialog: the first stored fingerprint, lower-case hex ("" when none).
    pub known_fingerprint: String,
    /// As before for the connect dialog: the presented key, lower-case hex (what `known_host_trust` takes).
    pub received_fingerprint: String,
}

impl std::fmt::Display for HostKeyMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

/// One pinned host in the Known Hosts list: its id (`host` or `[host]:port`) and its keys with their dates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct KnownHost {
    pub host: String,
    pub keys: Vec<HostKeyView>,
}

/// Known Hosts removal of one pin. `fingerprint` is the one the user confirmed (`SHA256:...` or hex as listed); the
/// pin is removed only if it is still exactly that key.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct KnownHostRemoveInput {
    /// The `host` of the Known Hosts entry (or host / host:port).
    pub host: String,
    /// The key's `keyType` as listed; null (or "") for an untyped legacy key.
    #[serde(default)]
    pub key_type: Option<String>,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemotePathRequest {
    pub remote_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteWriteRequest {
    pub remote_path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteMkdirRequest {
    pub remote_path: String,
    pub new_dir_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteDeleteRequest {
    pub remote_path: String,
    pub target_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteDeleteJobRequest {
    pub remote_paths: Vec<String>,
    /// The connection these paths were listed on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeleteJobStatusRequest {
    pub job_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeleteItemError {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeleteJobStatus {
    pub id: String,
    pub profile_id: String,
    pub status: String,
    /// In progress events only the first ones; `root_count` is the full number.
    pub root_paths: Vec<String>,
    pub root_count: u64,
    pub total_items: u64,
    pub discovered_files: u64,
    pub discovered_dirs: u64,
    pub deleted_files: u64,
    pub deleted_dirs: u64,
    pub failed_items: u64,
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<DeleteItemError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteRenameRequest {
    pub remote_path: String,
    pub old_name: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteSearchRequest {
    pub remote_path: String,
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteExecRequest {
    pub cwd: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UploadRequest {
    pub local_paths: Vec<String>,
    pub remote_dir: String,
    pub conflict_policy: Option<String>,
    #[serde(default)]
    pub relative_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DownloadRequest {
    pub remote_path: String,
    pub local_dir: String,
    pub conflict_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DownloadBatchRequest {
    pub remote_paths: Vec<String>,
    pub local_dir: String,
    pub conflict_policy: Option<String>,
    #[serde(default)]
    pub files_only: Option<bool>,
    #[serde(default)]
    pub relative_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DownloadArchiveRequest {
    pub remote_paths: Vec<String>,
    pub local_dir: String,
    pub archive_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveOpenRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    /// The tab's server, as in `ViewerSaveRequest`. Absent: the active connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveEntryPayload {
    pub path: String,
    pub name: String,
    pub parent: String,
    pub entry_type: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveOpenPayload {
    pub source: String,
    pub path: String,
    pub archive_kind: String,
    pub entries: Vec<ArchiveEntryPayload>,
    pub unsupported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveExtractRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    /// The tab's server, as in `ViewerSaveRequest`. Absent: the active connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
    pub entries: Vec<String>,
    /// "remote" or "local".
    pub destination_source: String,
    pub destination: String,
    /// Replace files that are already there; without it they are named in an `ARCHIVE_TARGET_EXISTS` error.
    #[serde(default)]
    #[ts(optional)]
    pub overwrite: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveExtractPayload {
    pub destination: String,
    pub extracted: u64,
    /// Entries that were not written, with the reason.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveCreateRequest {
    /// "remote" or "local".
    pub source: String,
    pub source_paths: Vec<String>,
    /// "remote" or "local".
    pub destination_source: String,
    pub archive_path: String,
    /// Replace an archive that is already there; without it the answer is an `ARCHIVE_TARGET_EXISTS` error.
    #[serde(default)]
    #[ts(optional)]
    pub overwrite: Option<bool>,
    /// The server, for a remote side; without it the active one.
    #[serde(default)]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveCreatePayload {
    pub archive_path: String,
    pub archive_kind: String,
    pub source_count: u64,
    pub bytes_written: u64,
    /// Sources that were left out, with the reason.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveReadEntryRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    /// The tab's server, as in `ViewerSaveRequest`. Absent: the active connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
    pub entry_path: String,
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ArchiveReadEntryPayload {
    pub entry_path: String,
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerOpenRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    /// The tab's server. Given: only that server is used, and a server that is not connected is an error (never
    /// another server). Absent: the active connection (older frontends).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerOpenPayload {
    pub source: String,
    pub path: String,
    pub name: String,
    pub extension: String,
    pub mime: String,
    pub viewer_kind: String,
    pub size: u64,
    /// Modification time in Unix seconds, when the file system reports one.
    pub mtime: Option<u64>,
    pub large: bool,
    pub binary: bool,
    /// The whole file, when it is a text of at most 8 KiB: it was read to see what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub content: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerReadRangeRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    pub offset: u64,
    pub length: u64,
    /// The tab's server. Given: only that server is used, and a server that is not connected is an error (never
    /// another server). Absent: the active connection (older frontends).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerReadRangePayload {
    pub path: String,
    pub offset: u64,
    pub total_size: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerMaterializeTempRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    /// The tab's server. Given: only that server is used, and a server that is not connected is an error (never
    /// another server). Absent: the active connection (older frontends).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerMaterializeTempPayload {
    pub temp_id: String,
    pub path: String,
    pub size: u64,
    pub mime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerSaveRequest {
    /// "remote" or "local".
    pub source: String,
    pub path: String,
    pub content: String,
    /// The tab's server. Given: only that server is used, and a server that is not connected is an error (never
    /// another server). Absent: the active connection (older frontends).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
    /// Modification time (Unix seconds) and size the file had when it was opened (`ViewerOpenPayload.mtime` /
    /// `.size`, or the previous save's answer). Given and different from the file now: `REMOTE_CHANGED:` error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_mtime: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_size: Option<u64>,
    /// Skips only the `REMOTE_CHANGED` check (the "Overwrite" answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerCleanupTempRequest {
    pub temp_id: Option<String>,
    pub path: Option<String>,
}

/// Answer of `viewer_edit_external` and `viewer_open_with` (request: `ViewerMaterializeTempRequest`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerEditExternalPayload {
    /// Server file: the id for `viewer_edit_external_stop` and the `edit-external:state` events. Local file: absent
    /// (opened in place, nothing is watched).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub edit_id: Option<String>,
    /// The local file the app opened (the temp copy for a server file).
    pub local_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerEditExternalStopRequest {
    pub edit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ViewerEditExternalStopPayload {
    pub edit_id: String,
    /// The temp copy, kept because its last version never reached the server. Absent: it was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kept_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum EditExternalState {
    /// The saved copy replaced the server file.
    Uploaded,
    /// The server file changed since it was downloaded or last uploaded: nothing was uploaded, the copy is kept.
    Conflict,
    /// The upload failed (e.g. not connected); the copy is kept and the next save tries again.
    Failed,
    /// No longer watched.
    Stopped,
}

/// Payload of the `edit-external:state` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EditExternalStatePayload {
    pub edit_id: String,
    /// The server file.
    pub path: String,
    pub state: EditExternalState,
    /// The local copy.
    pub local_path: String,
    /// `conflict`: the server file's mtime now (Unix seconds); absent when it is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remote_mtime: Option<u64>,
    /// `uploaded`: when (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub at: Option<u64>,
    /// `failed`: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    /// `stopped`: true when the copy was kept because its last version never reached the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kept: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteCopyRequest {
    pub remote_paths: Vec<String>,
    pub remote_dest_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteRelayRequest {
    pub remote_paths: Vec<String>,
    pub remote_dest_dir: String,
    /// Must match the active secondary (relay) connection profile id.
    pub dest_profile_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteUrlUploadRequest {
    pub url: String,
    pub remote_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_auth_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_auth_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_headers: Option<std::collections::HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_server_exec: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RemoteUrlProbeResponse {
    pub url: String,
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub accept_ranges: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferListItem {
    pub id: String,
    pub profile_id: String,
    pub name: String,
    pub direction: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    pub remote_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_temp_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_temp_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_count: Option<i64>,
    /// Finished files of a folder's row; the list holds only the newest of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_files: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduler_lane: Option<String>,
    pub size: u64,
    pub done: u64,
    pub speed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub indeterminate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    pub resume_capable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub attempts: i64,
    pub started_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferCommandRequest {
    pub transfer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WizardScaffoldRequest {
    pub current_path: String,
    pub folder_name: String,
    pub app_type: String,
    pub ram_gb: i64,
    pub port: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WizardScaffoldPayload {
    pub local_folder: String,
    pub remote_folder: String,
    pub files_created: Vec<String>,
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_export_all_typescript_bindings() {
        let path = std::path::Path::new("../src/types/generated");
        let _ = std::fs::create_dir_all(path);
        
        ApiResponse::<TransferListItem>::export_all_to(path).unwrap();
        TransferSettings::export_all_to(path).unwrap();
        DesktopSettings::export_all_to(path).unwrap();
        WindowState::export_all_to(path).unwrap();
        ImportStrategy::export_all_to(path).unwrap();
        ImportSummary::export_all_to(path).unwrap();
        DesktopBackupPayload::export_all_to(path).unwrap();
        TransferSettingsPatch::export_all_to(path).unwrap();
        SystemStatsPayload::export_all_to(path).unwrap();
        StatsSamplePayload::export_all_to(path).unwrap();
        StatsQueueComposition::export_all_to(path).unwrap();
        StatsProfileTotal::export_all_to(path).unwrap();
        StatsSessionPoolHealth::export_all_to(path).unwrap();
        StatsWorkerHealth::export_all_to(path).unwrap();
        StatsConnectionDetails::export_all_to(path).unwrap();
        StatsErrorRates::export_all_to(path).unwrap();
        StatsSummaryPayload::export_all_to(path).unwrap();
        UpdaterStatus::export_all_to(path).unwrap();
        UpdaterCheckResult::export_all_to(path).unwrap();
        UpdaterInstallResult::export_all_to(path).unwrap();
        ProfileRecord::export_all_to(path).unwrap();
        ProfileInput::export_all_to(path).unwrap();
        LocalCreatePathRequest::export_all_to(path).unwrap();
        LocalRenameRequest::export_all_to(path).unwrap();
        LocalDeleteRequest::export_all_to(path).unwrap();
        LocalDeleteResult::export_all_to(path).unwrap();
        SftpReadFileRequest::export_all_to(path).unwrap();
        SftpWriteFileRequest::export_all_to(path).unwrap();
        TerminalWriteInput::export_all_to(path).unwrap();
        TerminalResizeInput::export_all_to(path).unwrap();
        AutoSyncStartInput::export_all_to(path).unwrap();
        SyncWatcherState::export_all_to(path).unwrap();
        RemoteDirectoryChangedPayload::export_all_to(path).unwrap();
        SyncDryRunInput::export_all_to(path).unwrap();
        SyncAction::export_all_to(path).unwrap();
        HistoryListRequest::export_all_to(path).unwrap();
        HistoryRecord::export_all_to(path).unwrap();
        ActivityLogEntry::export_all_to(path).unwrap();
        ActivityLogListRequest::export_all_to(path).unwrap();
        SnapshotSaveRequest::export_all_to(path).unwrap();
        SnapshotListRequest::export_all_to(path).unwrap();
        SnapshotActionRequest::export_all_to(path).unwrap();
        TransferSnapshot::export_all_to(path).unwrap();
        SecretInput::export_all_to(path).unwrap();
        ConnectionTestInput::export_all_to(path).unwrap();
        ConnectionOpenInput::export_all_to(path).unwrap();
        ConnectionInfo::export_all_to(path).unwrap();
        ConnectionProbePayload::export_all_to(path).unwrap();
        ActiveConnectionInfo::export_all_to(path).unwrap();
        RemoteEntry::export_all_to(path).unwrap();
        RemoteListPayload::export_all_to(path).unwrap();
        RemoteStat::export_all_to(path).unwrap();
        RemoteSetPermissionsRequest::export_all_to(path).unwrap();
        RemoteReadPayload::export_all_to(path).unwrap();
        RemoteDirSizePayload::export_all_to(path).unwrap();
        RemoteExecPayload::export_all_to(path).unwrap();
        LocalPathRequest::export_all_to(path).unwrap();
        LocalSearchRequest::export_all_to(path).unwrap();
        LocalEntry::export_all_to(path).unwrap();
        LocalListPayload::export_all_to(path).unwrap();
        LocalSearchPayload::export_all_to(path).unwrap();
        RemoteSearchPayload::export_all_to(path).unwrap();
        LocalStat::export_all_to(path).unwrap();
        LocalDirSizePayload::export_all_to(path).unwrap();
        HostKeyTrustInput::export_all_to(path).unwrap();
        RemotePathRequest::export_all_to(path).unwrap();
        RemoteWriteRequest::export_all_to(path).unwrap();
        RemoteMkdirRequest::export_all_to(path).unwrap();
        RemoteDeleteRequest::export_all_to(path).unwrap();
        RemoteDeleteJobRequest::export_all_to(path).unwrap();
        DeleteJobStatusRequest::export_all_to(path).unwrap();
        DeleteItemError::export_all_to(path).unwrap();
        DeleteJobStatus::export_all_to(path).unwrap();
        RemoteRenameRequest::export_all_to(path).unwrap();
        RemoteSearchRequest::export_all_to(path).unwrap();
        RemoteExecRequest::export_all_to(path).unwrap();
        UploadRequest::export_all_to(path).unwrap();
        DownloadRequest::export_all_to(path).unwrap();
        DownloadBatchRequest::export_all_to(path).unwrap();
        DownloadArchiveRequest::export_all_to(path).unwrap();
        ArchiveOpenRequest::export_all_to(path).unwrap();
        ArchiveEntryPayload::export_all_to(path).unwrap();
        ArchiveOpenPayload::export_all_to(path).unwrap();
        ArchiveExtractRequest::export_all_to(path).unwrap();
        ArchiveExtractPayload::export_all_to(path).unwrap();
        ArchiveCreateRequest::export_all_to(path).unwrap();
        ArchiveCreatePayload::export_all_to(path).unwrap();
        ArchiveReadEntryRequest::export_all_to(path).unwrap();
        ArchiveReadEntryPayload::export_all_to(path).unwrap();
        ViewerOpenRequest::export_all_to(path).unwrap();
        ViewerOpenPayload::export_all_to(path).unwrap();
        ViewerReadRangeRequest::export_all_to(path).unwrap();
        ViewerReadRangePayload::export_all_to(path).unwrap();
        ViewerMaterializeTempRequest::export_all_to(path).unwrap();
        ViewerMaterializeTempPayload::export_all_to(path).unwrap();
        ViewerSaveRequest::export_all_to(path).unwrap();
        ViewerCleanupTempRequest::export_all_to(path).unwrap();
        ViewerEditExternalPayload::export_all_to(path).unwrap();
        ViewerEditExternalStopRequest::export_all_to(path).unwrap();
        ViewerEditExternalStopPayload::export_all_to(path).unwrap();
        EditExternalStatePayload::export_all_to(path).unwrap();
        RemoteCopyRequest::export_all_to(path).unwrap();
        RemoteRelayRequest::export_all_to(path).unwrap();
        RemoteUrlUploadRequest::export_all_to(path).unwrap();
        RemoteUrlProbeResponse::export_all_to(path).unwrap();
        TransferListItem::export_all_to(path).unwrap();
        TransferCommandRequest::export_all_to(path).unwrap();
        WizardScaffoldRequest::export_all_to(path).unwrap();
        WizardScaffoldPayload::export_all_to(path).unwrap();
        crate::ssh_config::SshConfigCandidate::export_all_to(path).unwrap();
        crate::ssh_config::SshConfigScanResult::export_all_to(path).unwrap();
        crate::ssh_config::SshConfigImportStrategy::export_all_to(path).unwrap();
        crate::ssh_config::SshConfigImportItem::export_all_to(path).unwrap();
        crate::ssh_config::SshConfigImportReport::export_all_to(path).unwrap();
        crate::commands::SshConfigImportInput::export_all_to(path).unwrap();
    }
}
