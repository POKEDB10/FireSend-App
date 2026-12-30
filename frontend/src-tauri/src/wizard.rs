use std::{
    fs,
    path::{Path, PathBuf},
};

use uuid::Uuid;

use crate::{
    models::{ApiResponse, WizardScaffoldPayload, WizardScaffoldRequest},
    state::AppState,
};

fn sanitize_folder_name(value: &str) -> String {
    let trimmed = value.trim();
    let cleaned = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if cleaned.is_empty() {
        "NewServer".into()
    } else {
        cleaned
    }
}

fn remote_join(base: &str, name: &str) -> String {
    let normalized = base.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        format!("/{name}")
    } else {
        format!("{trimmed}/{name}")
    }
}

fn write_text(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, content).map_err(|e| e.to_string())
}

pub fn prepare_scaffold(state: &AppState, request: WizardScaffoldRequest) -> ApiResponse<WizardScaffoldPayload> {
    let folder_name = sanitize_folder_name(&request.folder_name);
    let base_dir = state
        .db_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wizard-staging")
        .join(Uuid::new_v4().to_string());
    let root = base_dir.join(&folder_name);

    if let Err(err) = fs::create_dir_all(&root).map_err(|e| e.to_string()) {
        return ApiResponse::err(err);
    }

    let mut created = Vec::new();
    let mut notes = Vec::new();

    let result = match request.app_type.as_str() {
        "mc_paper" | "mc_purpur" => {
            let server_type = if request.app_type == "mc_paper" { "PaperMC" } else { "Purpur" };
            let eula = root.join("eula.txt");
            let props = root.join("server.properties");
            let start = root.join("start.sh");
            let readme = root.join("README-FIRESEND.txt");

            write_text(&eula, "eula=true\n")
                .and_then(|_| write_text(&props, &format!("server-port={}\nmotd=A FireSend Generated Server\n", request.port)))
                .and_then(|_| write_text(&start, &format!("#!/usr/bin/env sh\njava -Xms{}G -Xmx{}G -jar server.jar nogui\n", request.ram_gb.max(1), request.ram_gb.max(1))))
                .and_then(|_| write_text(&readme, &format!(
                    "FireSend prepared this {} scaffold safely on your desktop.\n\nNext steps after upload:\n1. Upload your approved server.jar into this folder.\n2. Review server.properties.\n3. Make start.sh executable if your host requires it.\n4. Start the server manually from your hosting panel or SSH session.\n",
                    server_type
                )))
                .map(|_| {
                    created.extend([
                        "eula.txt".to_string(),
                        "server.properties".to_string(),
                        "start.sh".to_string(),
                        "README-FIRESEND.txt".to_string(),
                    ]);
                    notes.push(format!("{} scaffold created locally without remote shell execution.", server_type));
                    notes.push("Upload your approved server jar separately after the folder upload finishes.".into());
                })
        }
        "node_express" => {
            let package_json = root.join("package.json");
            let index_js = root.join("index.js");
            let env_example = root.join(".env.example");
            let readme = root.join("README-FIRESEND.txt");

            write_text(
                &package_json,
                &format!(
                    "{{\n  \"name\": \"{}\",\n  \"version\": \"1.0.0\",\n  \"private\": true,\n  \"main\": \"index.js\",\n  \"scripts\": {{\n    \"start\": \"node index.js\"\n  }},\n  \"dependencies\": {{\n    \"express\": \"^4.21.2\"\n  }}\n}}\n",
                    folder_name
                ),
            )
            .and_then(|_| write_text(&index_js, &format!(
                "const express = require('express');\nconst app = express();\nconst port = process.env.PORT || {};\n\napp.get('/', (_req, res) => {{\n  res.send('Hello from FireSend Node.js Template!');\n}});\n\napp.listen(port, () => {{\n  console.log(`App listening on port ${{port}}`);\n}});\n",
                request.port.max(1)
            )))
            .and_then(|_| write_text(&env_example, &format!("PORT={}\n", request.port.max(1))))
            .and_then(|_| write_text(&readme, "FireSend prepared this Node scaffold locally and safely.\n\nNext steps after upload:\n1. Run npm install on the server using your panel or SSH.\n2. Start the app with npm start.\n3. Update the app code and dependencies as needed.\n"))
            .map(|_| {
                created.extend([
                    "package.json".to_string(),
                    "index.js".to_string(),
                    ".env.example".to_string(),
                    "README-FIRESEND.txt".to_string(),
                ]);
                notes.push("Node.js scaffold created locally without remote shell execution.".into());
                notes.push("Dependencies are not installed automatically; run npm install manually after upload.".into());
            })
        }
        _ => Err("Unsupported wizard template".into()),
    };

    if let Err(err) = result {
        let _ = fs::remove_dir_all(&base_dir);
        return ApiResponse::err(err);
    }

    ApiResponse::ok(WizardScaffoldPayload {
        local_folder: root.to_string_lossy().to_string(),
        remote_folder: remote_join(&request.current_path, &folder_name),
        files_created: created,
        notes,
    })
}
