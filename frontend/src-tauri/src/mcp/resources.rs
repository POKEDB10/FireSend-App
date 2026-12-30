use std::sync::{atomic::Ordering, Arc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::{
    app_db,
    mcp::{security, tools, McpServerContext},
    models::ActivityLogListRequest,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResourceTemplate {
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpPromptArgument {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpPrompt {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<McpPromptArgument>,
}

pub fn list_static_resources() -> Vec<McpResource> {
    vec![
        McpResource {
            uri: "firesend://status".to_string(),
            name: "FireSend Core Status".to_string(),
            description: Some("Real-time telemetry, active connections, pool sizes, and transfer speed counters".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        McpResource {
            uri: "firesend://profiles".to_string(),
            name: "Configured SSH/SFTP Profiles".to_string(),
            description: Some("List of available SFTP server profiles with MCP security policies (credentials scrubbed)".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        McpResource {
            uri: "firesend://queue/active".to_string(),
            name: "Active Transfer Queue".to_string(),
            description: Some("Currently queued, active, and recently completed file transfers with live progress".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        McpResource {
            uri: "firesend://logs/recent".to_string(),
            name: "Recent Activity Logs".to_string(),
            description: Some("Recent operational, file mutation, and audit events from SQLite activity log".to_string()),
            mime_type: Some("application/json".to_string()),
        },
    ]
}

pub fn list_resource_templates() -> Vec<McpResourceTemplate> {
    vec![
        McpResourceTemplate {
            uri_template: "sftp://{profile_id}/{+remote_path}".to_string(),
            name: "Remote SFTP Filesystem Access".to_string(),
            description: Some("Read remote directory listing (if path is directory) or file preview (if path is file)".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        McpResourceTemplate {
            uri_template: "firesend://transfers/{transfer_id}".to_string(),
            name: "Individual Transfer Telemetry".to_string(),
            description: Some("Detailed progress, throughput, and error status for a specific transfer ID".to_string()),
            mime_type: Some("application/json".to_string()),
        },
    ]
}

pub async fn read_resource(ctx: &Arc<McpServerContext>, uri: &str) -> Result<Value, String> {
    // Transfers and log lines of a connection with MCP access off are not shown.
    let access = |profile_id: &str| {
        ctx.security.check_profile_access(&security::get_profile_policy(&ctx.state.db_path, profile_id), true, false)
    };
    if uri == "firesend://status" {
        let active_transfers = ctx.state.active_transfer_count.load(Ordering::SeqCst);
        let russh_success = ctx.state.russh_success_count.load(Ordering::SeqCst);
        let russh_fallback = ctx.state.russh_fallback_count.load(Ordering::SeqCst);
        let connected_agents = ctx.active_client_count.load(Ordering::SeqCst);
        let total_tool_calls = ctx.total_tool_calls.load(Ordering::SeqCst);

        let data = json!({
            "status": "online",
            "mode": if ctx.gui.is_some() { "gui_bridge" } else { "headless_cli" },
            "active_transfers": active_transfers,
            "russh_success_count": russh_success,
            "russh_fallback_count": russh_fallback,
            "connected_mcp_agents": connected_agents,
            "total_tool_calls": total_tool_calls,
            "version": env!("CARGO_PKG_VERSION")
        });

        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": data.to_string()
            }]
        }));
    }

    if uri == "firesend://profiles" {
        const MOST: usize = 100; // a readable size for an assistant
        let profiles = app_db::list_profiles(&ctx.state.db_path)?;
        let more = profiles.len().saturating_sub(MOST);
        let read_only = security::only_reads(&ctx.state.db_path);
        let mut sanitized = Vec::new();
        for p in profiles.into_iter().take(MOST) {
            let policy = security::policy_under(&ctx.state.db_path, &p.id, read_only);
            sanitized.push(json!({
                "id": p.id,
                "name": p.name,
                "host": p.host,
                "port": p.port,
                "username": p.username,
                "auth_kind": p.auth_kind,
                "default_remote_path": p.default_remote_path,
                "allow_remote_exec": p.allow_remote_exec,
                "protocol": p.protocol,
                "compression": p.compression,
                "mcp_policy": policy,
            }));
        }
        if more > 0 {
            sanitized.push(json!({ "more_connections": more, "see": "firesend_list_profiles" }));
        }

        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string(&sanitized).unwrap_or_default()
            }]
        }));
    }

    if uri == "firesend://queue/active" {
        let mut transfers = app_db::list_unfinished_transfers(&ctx.state.db_path).unwrap_or_default();
        transfers.sort_by_key(|t| std::cmp::Reverse((t.updated_at, t.started_at)));
        let mut known = std::collections::HashMap::new();
        transfers.retain(|t| *known.entry(t.profile_id.clone()).or_insert_with(|| access(&t.profile_id).is_ok()));
        transfers.truncate(200); // a readable size for an assistant
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string(&transfers).unwrap_or_default()
            }]
        }));
    }

    if uri == "firesend://logs/recent" {
        let req = ActivityLogListRequest {
            profile_id: None,
            category: None,
            search: None,
            limit: Some(50),
            offset: None,
        };
        let mut logs = app_db::activity_log_list(&ctx.state.db_path, &req).unwrap_or_default();
        logs.retain(|line| line.profile_id.as_deref().is_none_or(|id| access(id).is_ok()));
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string(&logs).unwrap_or_default()
            }]
        }));
    }

    if let Some(transfer_id) = uri.strip_prefix("firesend://transfers/") {
        let clean_id = transfer_id.trim();
        if let Some(t) = app_db::get_transfer(&ctx.state.db_path, clean_id)? {
            access(&t.profile_id)?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string(&t).unwrap_or_default()
                }]
            }));
        } else {
            return Err(format!("Transfer '{clean_id}' not found in database"));
        }
    }

    if let Some(rest) = uri.strip_prefix("sftp://") {
        let mut parts = rest.splitn(2, '/');
        let profile_id = parts.next().unwrap_or_default();
        let remote_path = format!("/{}", parts.next().unwrap_or_default());

        let prof = security::resolve_profile(&ctx.state.db_path, profile_id)?;
        let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
        let validated_path = ctx.security.validate_remote_path(&policy, &remote_path)?;

        let list_args = json!({
            "profile_id": prof.id,
            "path": validated_path,
            "max_results": 100
        });

        // Try listing as directory first
        match tools::handle_list_remote_dir(ctx, &list_args).await {
            Ok(dir_val) => {
                return Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string(&dir_val).unwrap_or_default()
                    }]
                }));
            }
            Err(_) => {
                // If directory list failed, try reading first 64 KiB as file preview
                let read_args = json!({
                    "profile_id": prof.id,
                    "path": validated_path,
                    "mode": "utf8",
                    "length_bytes": 65536
                });
                let file_val = tools::handle_read_remote_file(ctx, &read_args).await?;
                return Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "text/plain",
                        "text": file_val.get("note").or(file_val.get("content")).and_then(|c| c.as_str()).unwrap_or_default()
                    }]
                }));
            }
        }
    }

    Err(format!("Resource not found for URI: '{uri}'"))
}

pub fn list_prompts() -> Vec<McpPrompt> {
    vec![
        McpPrompt {
            name: "firesend_server_audit".to_string(),
            description: Some("Comprehensive remote server audit: verify connectivity, host key fingerprint, disk space, and directory tree".to_string()),
            arguments: vec![
                McpPromptArgument {
                    name: "profile_id".to_string(),
                    description: Some("Target SFTP profile ID or human-readable name".to_string()),
                    required: true,
                },
            ],
        },
        McpPrompt {
            name: "firesend_sync_reconciliation".to_string(),
            description: Some("Inspect file differences, mtime drift, and hash divergences between local and remote directories without modifying disk".to_string()),
            arguments: vec![
                McpPromptArgument {
                    name: "profile_id".to_string(),
                    description: Some("SFTP profile ID or name".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "local_dir".to_string(),
                    description: Some("Local directory path".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "remote_dir".to_string(),
                    description: Some("Remote directory path".to_string()),
                    required: true,
                },
            ],
        },
        McpPrompt {
            name: "firesend_incident_bundle".to_string(),
            description: Some("Gather remote diagnostics, recent error logs, file metadata, and package for incident triage".to_string()),
            arguments: vec![
                McpPromptArgument {
                    name: "profile_id".to_string(),
                    description: Some("Target SFTP profile ID or name".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "log_path".to_string(),
                    description: Some("Remote path to application/system log file (e.g. /var/log/app.log)".to_string()),
                    required: true,
                },
            ],
        },
        McpPrompt {
            name: "firesend_deployment_checklist".to_string(),
            description: Some("Step-by-step safe deployment workflow: pre-flight checks, sync drift preview, staged upload, and post-deploy hash verification".to_string()),
            arguments: vec![
                McpPromptArgument {
                    name: "profile_id".to_string(),
                    description: Some("Target SFTP profile ID or human-readable name".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "local_dir".to_string(),
                    description: Some("Local build/distribution directory".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "remote_dir".to_string(),
                    description: Some("Destination directory on the remote SFTP server".to_string()),
                    required: true,
                },
            ],
        },
        McpPrompt {
            name: "firesend_quick_patch".to_string(),
            description: Some("Safely patch a single remote file with automatic backup, content upload, and checksum verification".to_string()),
            arguments: vec![
                McpPromptArgument {
                    name: "profile_id".to_string(),
                    description: Some("Target SFTP profile ID or name".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "remote_path".to_string(),
                    description: Some("Remote destination file path".to_string()),
                    required: true,
                },
                McpPromptArgument {
                    name: "local_path".to_string(),
                    description: Some("Local source file path".to_string()),
                    required: true,
                },
            ],
        },
    ]
}

pub fn get_prompt(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "firesend_server_audit" | "inspect-remote-logs" => {
            let prof = args.get("profile_id").and_then(|v| v.as_str()).unwrap_or("<profile_id>");
            let log_path = args.get("log_path").and_then(|v| v.as_str()).unwrap_or("/var/log/syslog");
            Ok(json!({
                "description": "Comprehensive remote server audit and diagnostics",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Please perform a complete server audit for profile '{prof}':\n\
                            1. Connect using firesend_test_connection.\n\
                            2. Stat root or home directory using firesend_stat_path.\n\
                            3. Inspect recent entries in '{log_path}' using firesend_read_remote_file (tail_bytes).\n\
                            4. Check recent activity in the resource firesend://logs/recent.\n\
                            5. Report overall connectivity, permissions, and health status."
                        )
                    }
                }]
            }))
        }
        "firesend_sync_reconciliation" | "audit-sync-drift" => {
            let prof = args.get("profile_id").and_then(|v| v.as_str()).unwrap_or("<profile_id>");
            let local = args.get("local_dir").and_then(|v| v.as_str()).unwrap_or("<local_dir>");
            let remote = args.get("remote_dir").and_then(|v| v.as_str()).unwrap_or("<remote_dir>");

            Ok(json!({
                "description": "Sync drift reconciliation and plan generation",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Reconcile sync drift between local '{local}' and remote '{remote}' on profile '{prof}':\n\
                            1. Call firesend_sync_preview with mode='twoway' to compare trees.\n\
                            2. Identify missing, modified, or conflicted files.\n\
                            3. Produce a risk-ranked reconciliation report before any transfer is triggered."
                        )
                    }
                }]
            }))
        }
        "firesend_incident_bundle" => {
            let prof = args.get("profile_id").and_then(|v| v.as_str()).unwrap_or("<profile_id>");
            let log_path = args.get("log_path").and_then(|v| v.as_str()).unwrap_or("/var/log/nginx/error.log");

            Ok(json!({
                "description": "Incident response diagnostic bundle collector",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Gather incident triage artifacts from profile '{prof}':\n\
                            1. Read error log tail from '{log_path}' with firesend_read_remote_file.\n\
                            2. Check recent FireSend activity in the resource firesend://logs/recent.\n\
                            3. Snapshot target directory structure using firesend_list_remote_dir.\n\
                            4. Compile a concise root-cause timeline with actionable next steps."
                        )
                    }
                }]
            }))
        }
        "firesend_deployment_checklist" | "deploy-and-verify" => {
            let prof = args.get("profile_id").and_then(|v| v.as_str()).unwrap_or("<profile_id>");
            let local = args.get("local_dir").and_then(|v| v.as_str()).unwrap_or("<local_dir>");
            let remote = args.get("remote_dir").and_then(|v| v.as_str()).unwrap_or("<remote_dir>");

            Ok(json!({
                "description": "Safe deployment plan and verification workflow",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Please perform a safe deployment to profile '{prof}':\n\
                            1. Stat local directory '{local}' and list files to upload.\n\
                            2. Check remote directory '{remote}' using firesend_list_remote_dir.\n\
                            3. Upload new/changed files using firesend_upload.\n\
                            4. Verify file presence and permissions on remote server.\n\
                            5. Report summary of transferred files and total bytes."
                        )
                    }
                }]
            }))
        }
        "firesend_quick_patch" | "safe-remote-cleanup" => {
            let prof = args.get("profile_id").and_then(|v| v.as_str()).unwrap_or("<profile_id>");
            let remote = args.get("remote_path").or_else(|| args.get("target_dir")).and_then(|v| v.as_str()).unwrap_or("<remote_path>");
            let local = args.get("local_path").and_then(|v| v.as_str()).unwrap_or("<local_path>");

            Ok(json!({
                "description": "Atomic quick patch with verification",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Execute atomic file patch for remote '{remote}' using local '{local}' on profile '{prof}':\n\
                            1. Stat existing remote file using firesend_stat_path.\n\
                            2. Create a remote backup copy if necessary.\n\
                            3. Upload updated file using firesend_upload.\n\
                            4. Verify updated file size and checksum on remote server."
                        )
                    }
                }]
            }))
        }
        "cross-server-migration" => {
            let src = args.get("source_profile_id").and_then(|v| v.as_str()).unwrap_or("<source_profile_id>");
            let tgt = args.get("target_profile_id").and_then(|v| v.as_str()).unwrap_or("<target_profile_id>");
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("<path>");

            Ok(json!({
                "description": "Server-to-server direct relay workflow",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Directly migrate path '{path}' from source profile '{src}' to target profile '{tgt}':\n\
                            1. Stat path on source server to determine file size.\n\
                            2. Verify target directory exists or create it using firesend_mkdir_batch.\n\
                            3. Execute firesend_relay_server_to_server to stream data directly.\n\
                            4. Verify file sizes on target server upon completion."
                        )
                    }
                }]
            }))
        }
        _ => Err(format!("Unknown prompt: '{name}'")),
    }
}
