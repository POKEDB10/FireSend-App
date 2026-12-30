use std::{
    env,
    fs,
    path::PathBuf,
};

use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::UpdaterExt;
use url::Url;

use crate::models::{ApiResponse, UpdaterCheckResult, UpdaterInstallResult, UpdaterStatus};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct UpdaterConfigFile {
    endpoint: Option<String>,
    endpoints: Vec<String>,
    pubkey: Option<String>,
    check_on_startup: Option<bool>,
    timeout_secs: Option<u64>,
}

fn is_portable() -> bool {
    #[cfg(target_os = "windows")]
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            return !installed_in(parent);
        }
    }
    false
}

/// An installer put the app in `dir`: its uninstaller is there. Tauri's installer calls it `uninstall.exe`; looking for
/// another name made every installed copy "portable", with its database in the program folder.
pub fn installed_in(dir: &std::path::Path) -> bool {
    dir.join("uninstall.exe").exists() || dir.join("Uninstall FireSend Desktop.exe").exists()
}

/// What an update of a portable copy calls the program it replaces.
fn old_copy(exe: &std::path::Path) -> std::path::PathBuf {
    exe.with_extension("old.exe")
}

/// What updates leave behind: the program a portable copy has replaced (an installed one never makes it, so there it is
/// the user's), and the setups the updater plugin has downloaded, once they are an hour old.
pub fn remove_left_overs(exe: &std::path::Path, temp: &std::path::Path, now: std::time::SystemTime) {
    let old = old_copy(exe);
    let ours = old.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("firesend"));
    if ours && !exe.parent().is_some_and(installed_in) {
        let _ = fs::remove_file(old);
    }
    let Ok(entries) = fs::read_dir(temp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old = entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age.as_secs() > 3600));
        if !old || !name.starts_with("FireSend Desktop-") || !name.contains("-updater-") {
            continue;
        }
        for file in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("FireSend Desktop-") && name.ends_with("-installer.exe") {
                let _ = fs::remove_file(file.path());
            }
        }
        let _ = fs::remove_dir(entry.path()); // only when nothing else is in it
    }
}

#[derive(Debug, Clone)]
struct ResolvedUpdaterConfig {
    endpoints: Vec<String>,
    pubkey: String,
    check_on_startup: bool,
    timeout_secs: u64,
    source: String,
}

fn app_version<R: Runtime>(app: &AppHandle<R>) -> String {
    app.package_info().version.to_string()
}

fn parse_updater_file(contents: &str, source: &str) -> Result<Option<ResolvedUpdaterConfig>, String> {
    let raw = serde_json::from_str::<UpdaterConfigFile>(contents).map_err(|err| {
        format!("Updater config at {source} is invalid JSON: {err}")
    })?;

    let mut endpoints = raw
        .endpoints
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();

    if endpoints.is_empty() {
        if let Some(endpoint) = raw.endpoint {
            let endpoint = endpoint.trim().to_string();
            if !endpoint.is_empty() {
                endpoints.push(endpoint);
            }
        }
    }

    let pubkey = raw.pubkey.unwrap_or_default().trim().to_string();
    if endpoints.is_empty() || pubkey.is_empty() {
        return Ok(None);
    }

    Ok(Some(ResolvedUpdaterConfig {
        endpoints,
        pubkey,
        check_on_startup: raw.check_on_startup.unwrap_or(true),
        timeout_secs: raw.timeout_secs.unwrap_or(20),
        source: source.to_string(),
    }))
}

fn env_config() -> Result<Option<ResolvedUpdaterConfig>, String> {
    let endpoints_value = env::var("FIRESEND_UPDATE_ENDPOINTS")
        .ok()
        .or_else(|| env::var("FIRESEND_UPDATE_ENDPOINT").ok());
    let pubkey = env::var("FIRESEND_UPDATE_PUBLIC_KEY").ok();

    let Some(endpoints_value) = endpoints_value else {
        return Ok(None);
    };
    let Some(pubkey) = pubkey else {
        return Ok(None);
    };

    let endpoints = endpoints_value
        .split([',', ';', '\n'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();

    if endpoints.is_empty() || pubkey.trim().is_empty() {
        return Ok(None);
    }

    let check_on_startup = env::var("FIRESEND_UPDATE_CHECK_ON_STARTUP")
        .ok()
        .map(|value| !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let timeout_secs = env::var("FIRESEND_UPDATE_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(20);

    Ok(Some(ResolvedUpdaterConfig {
        endpoints,
        pubkey: pubkey.trim().to_string(),
        check_on_startup,
        timeout_secs,
        source: "environment variables".into(),
    }))
}

fn candidate_paths<R: Runtime>(app: &AppHandle<R>) -> Vec<(String, PathBuf)> {
    let mut paths = Vec::new();

    if let Ok(exe_path) = env::current_exe() {
        if let Some(dir) = exe_path.parent() {
            paths.push((
                "next to the executable".into(),
                dir.join("updater-config.json"),
            ));
        }
    }

    if let Ok(resource_dir) = app.path().resource_dir() {
        paths.push((
            "bundled resources".into(),
            resource_dir.join("updater-config.json"),
        ));
    }

    if let Ok(app_data_dir) = app.path().app_data_dir() {
        paths.push((
            "app data".into(),
            app_data_dir.join("updater-config.json"),
        ));
    }

    paths
}

fn load_updater_config<R: Runtime>(app: &AppHandle<R>) -> Result<Option<ResolvedUpdaterConfig>, String> {
    if crate::local_fs::in_store_package() {
        return Ok(None);
    }
    if let Some(config) = env_config()? {
        return Ok(Some(config));
    }

    for (source, path) in candidate_paths(app) {
        if !path.exists() {
            continue;
        }
        let contents = fs::read_to_string(&path).map_err(|err| {
            format!("Failed to read updater config from {} ({}): {}", source, path.display(), err)
        })?;
        if let Some(config) = parse_updater_file(&contents, &format!("{source} ({})", path.display()))? {
            return Ok(Some(config));
        }
    }

    Ok(None)
}

async fn fetch_update<R: Runtime>(
    app: &AppHandle<R>,
    config: &ResolvedUpdaterConfig,
) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let endpoints = config
        .endpoints
        .iter()
        .map(|value| {
            let mut val = value.to_string();
            if is_portable() && val.ends_with("/latest.json") {
                val = val.replace("/latest.json", "/latest-portable.json");
            }
            Url::parse(&val).map_err(|err| format!("Invalid updater endpoint `{value}`: {err}"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let updater = app
        .updater_builder()
        .pubkey(config.pubkey.clone())
        .endpoints(endpoints)
        .map_err(|err| format!("Failed to configure updater endpoints: {err}"))?
        .timeout(std::time::Duration::from_secs(config.timeout_secs))
        .configure_client(|client| client.read_timeout(NOTHING_ARRIVES))
        .build()
        .map_err(|err| format!("Failed to build updater: {err}"))?;

    // The time limit is for the question only: the plugin does not pass it on to the download.
    updater
        .check()
        .await
        .map_err(|err| format!("Failed to check for updates: {err}"))
}

/// A download ends with an error when nothing arrives for so long.
const NOTHING_ARRIVES: std::time::Duration = std::time::Duration::from_secs(30);

pub fn status<R: Runtime>(app: &AppHandle<R>) -> ApiResponse<UpdaterStatus> {
    match load_updater_config(app) {
        Ok(Some(config)) => ApiResponse::ok(UpdaterStatus {
            configured: true,
            current_version: app_version(app),
            endpoint: config.endpoints.first().cloned(),
            source: Some(config.source),
            check_on_startup: config.check_on_startup,
        }),
        Ok(None) => ApiResponse::ok(UpdaterStatus {
            configured: false,
            current_version: app_version(app),
            endpoint: None,
            source: crate::local_fs::in_store_package().then(|| "Microsoft Store".into()),
            check_on_startup: false,
        }),
        Err(err) => ApiResponse::err(err),
    }
}

pub async fn check<R: Runtime>(app: AppHandle<R>) -> ApiResponse<UpdaterCheckResult> {
    let config = match load_updater_config(&app) {
        Ok(config) => config,
        Err(err) => return ApiResponse::err(err),
    };

    let Some(config) = config else {
        return ApiResponse::ok(UpdaterCheckResult {
            configured: false,
            current_version: app_version(&app),
            available: false,
            installable: false,
            version: None,
            notes: None,
            pub_date: None,
            endpoint: None,
            source: None,
        });
    };

    look(&app, config).await
}

async fn look<R: Runtime>(app: &AppHandle<R>, config: ResolvedUpdaterConfig) -> ApiResponse<UpdaterCheckResult> {
    match fetch_update(app, &config).await {
        Ok(Some(update)) => ApiResponse::ok(UpdaterCheckResult {
            configured: true,
            current_version: app_version(app),
            available: true,
            installable: !update.signature.is_empty(),
            version: Some(update.version.clone().to_string()),
            notes: update.body.clone(),
            pub_date: update.date.map(|value| value.to_string()),
            endpoint: config.endpoints.first().cloned(),
            source: Some(config.source),
        }),
        Ok(None) => ApiResponse::ok(UpdaterCheckResult {
            configured: true,
            current_version: app_version(app),
            available: false,
            installable: false,
            version: None,
            notes: None,
            pub_date: None,
            endpoint: config.endpoints.first().cloned(),
            source: Some(config.source),
        }),
        Err(err) => ApiResponse::err(err),
    }
}

/// For a version that is not signed with our key, and so is never installed by the app itself.
pub fn open_download_page() -> ApiResponse<serde_json::Value> {
    match crate::edit_external::open_default(std::path::Path::new("https://firesend.pokedb.site/download")) {
        Ok(()) => ApiResponse::ok(serde_json::Value::Null),
        Err(err) => ApiResponse::err(err),
    }
}

/// Linux: the updater plugin picks its installer from the bundle type the bundler wrote into the binary (deb: pkexec
/// `dpkg -i`, rpm: `rpm -U`); anything else is treated as an AppImage and the running file is overwritten. So only a
/// .deb/.rpm install or a running AppImage updates itself; other copies are told to update another way.
#[cfg(target_os = "linux")]
fn linux_self_update_refusal(bundle: Option<tauri::utils::config::BundleType>, running_appimage: bool) -> Option<String> {
    use tauri::utils::config::BundleType;
    match bundle {
        Some(BundleType::Deb | BundleType::Rpm) => None,
        Some(BundleType::AppImage) if running_appimage => None,
        _ => Some(
            concat!(
                "This copy of FireSend was not installed from a .deb, .rpm or AppImage package, so it cannot update ",
                "itself. Update it with your package manager or install the new version by hand."
            )
            .to_string(),
        ),
    }
}

const UNSAVED: &str = "The editor has unsaved changes. Save or close those files, then install the update.";

pub async fn install<R: Runtime>(app: AppHandle<R>) -> ApiResponse<UpdaterInstallResult> {
    // Installing ends the app.
    if crate::file_windows::any_unsaved() {
        return ApiResponse::err(UNSAVED);
    }
    #[cfg(target_os = "linux")]
    if let Some(refusal) = linux_self_update_refusal(tauri::utils::platform::bundle_type(), app.env().appimage.is_some()) {
        return ApiResponse::err(refusal);
    }
    let config = match load_updater_config(&app) {
        Ok(config) => config,
        Err(err) => return ApiResponse::err(err),
    };

    let Some(config) = config else {
        return ApiResponse::err("Updater is not configured yet. Add updater-config.json or set FIRESEND_UPDATE_ENDPOINT/FIRESEND_UPDATE_PUBLIC_KEY before building a release.");
    };

    let Some(update) = (match fetch_update(&app, &config).await {
        Ok(update) => update,
        Err(err) => return ApiResponse::err(err),
    }) else {
        return ApiResponse::ok(UpdaterInstallResult {
            installed: false,
            version: None,
            will_exit: false,
        });
    };

    let target_version = update.version.clone().to_string();

    if is_portable() {
        return install_portable(app, &target_version, update).await;
    }

    let mut downloaded_bytes = 0_u64;
    let _ = app.emit(
        "desktop:update-state",
        serde_json::json!({
            "phase": "installing",
            "version": target_version,
        }),
    );

    let downloaded = update
        .download(
            |chunk_length, content_length| {
                downloaded_bytes = downloaded_bytes.saturating_add(chunk_length as u64);
                let _ = app.emit(
                    "desktop:update-progress",
                    serde_json::json!({
                        "version": target_version,
                        "downloaded": downloaded_bytes,
                        "chunkLength": chunk_length,
                        "contentLength": content_length,
                    }),
                );
            },
            || {
                let _ = app.emit(
                    "desktop:update-state",
                    serde_json::json!({
                        "phase": "downloaded",
                        "version": target_version,
                    }),
                );
            },
        )
        .await
        .map_err(|err| {
            use tauri_plugin_updater::Error::{Base64, Minisign, SignatureUtf8};
            eprintln!("[UPDATER] download: {err}");
            match err {
                Minisign(_) | Base64(_) | SignatureUtf8(_) => {
                    "The downloaded file is not a genuine FireSend update, so it was not installed. Try again later.".to_string()
                }
                err => format!("The update could not be downloaded: {err}"),
            }
        });
    // Something can have been typed during the download.
    let installed = downloaded.and_then(|bytes| {
        if crate::file_windows::any_unsaved() {
            return Err(UNSAVED.to_string());
        }
        update.install(bytes).map_err(|err| format!("Failed to install update: {err}"))
    });
    if let Err(message) = installed {
        let _ = app.emit(
            "desktop:update-state",
            serde_json::json!({
                "phase": "error",
                "version": target_version,
                "error": message,
            }),
        );
        return ApiResponse::err(message);
    }

    let _ = app.emit(
        "desktop:update-state",
        serde_json::json!({
            "phase": "installed",
            "version": target_version,
        }),
    );

    #[cfg(not(target_os = "windows"))]
    app.request_restart();

    ApiResponse::ok(UpdaterInstallResult {
        installed: true,
        version: Some(target_version),
        will_exit: cfg!(target_os = "windows"),
    })
}

async fn install_portable<R: Runtime>(
    app: AppHandle<R>,
    target_version: &str,
    update: tauri_plugin_updater::Update,
) -> ApiResponse<UpdaterInstallResult> {
    let _ = app.emit(
        "desktop:update-state",
        serde_json::json!({
            "phase": "installing",
            "version": target_version,
        }),
    );

    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => return ApiResponse::err(format!("Failed to get current executable path: {}", e)),
    };
    let parent = match current_exe.parent() {
        Some(path) => path,
        None => return ApiResponse::err("No parent directory for executable".to_string()),
    };

    // SECURITY: Use update.download() instead of reqwest::get() so that the
    // Tauri updater plugin can verify the minisign cryptographic signature
    // before any bytes are written to disk.  The raw reqwest path bypasses
    // signature checking entirely, allowing a compromised update server or a
    // MITM attacker to replace the binary with arbitrary code.
    let mut downloaded_bytes = 0_u64;
    let bytes = match update.download(
        |chunk_length, content_length| {
            downloaded_bytes = downloaded_bytes.saturating_add(chunk_length as u64);
            let _ = app.emit(
                "desktop:update-progress",
                serde_json::json!({
                    "version": target_version,
                    "downloaded": downloaded_bytes,
                    "chunkLength": chunk_length,
                    "contentLength": content_length,
                }),
            );
        },
        || {},
    ).await {
        Ok(b) => b,
        Err(e) => return ApiResponse::err(format!("Failed to download and verify portable update: {}", e)),
    };
    // Something can have been typed during the download.
    if crate::file_windows::any_unsaved() {
        return ApiResponse::err(UNSAVED);
    }

    let temp_download = parent.join(format!(
        "firesend.new.{}.exe",
        uuid::Uuid::new_v4().to_string().chars().take(8).collect::<String>()
    ));

    if let Err(e) = std::fs::write(&temp_download, &bytes) {
        return ApiResponse::err(format!("Failed to write portable update to disk: {}", e));
    }

    let _ = app.emit(
        "desktop:update-state",
        serde_json::json!({
            "phase": "downloaded",
            "version": target_version,
        }),
    );

    let old_exe = old_copy(&current_exe);

    // Attempt rename sequence
    if let Err(e) = std::fs::rename(&current_exe, &old_exe) {
        let _ = std::fs::remove_file(&temp_download);
        return ApiResponse::err(format!("Failed to rename running executable: {}", e));
    }
    
    if let Err(e) = std::fs::rename(&temp_download, &current_exe) {
        return ApiResponse::err(match std::fs::rename(&old_exe, &current_exe) {
            Ok(()) => {
                let _ = std::fs::remove_file(&temp_download);
                format!("The update could not be put in place, so nothing was changed: {e}")
            }
            Err(back) => format!(
                "The update could not be put in place ({e}), and the old program could not get its name back ({back}). It is here now: {}. Rename it to {} to start it again.",
                old_exe.display(),
                current_exe.file_name().unwrap_or_default().to_string_lossy()
            ),
        });
    }

    let _ = app.emit(
        "desktop:update-state",
        serde_json::json!({
            "phase": "installed",
            "version": target_version,
        }),
    );

    app.restart();

    // `restart` ends the process; this satisfies the return type for static analysis.
    #[allow(unreachable_code)]
    ApiResponse::ok(UpdaterInstallResult {
        installed: true,
        version: Some(target_version.to_string()),
        will_exit: true,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copy_with_the_installers_uninstaller_is_not_portable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!super::installed_in(dir.path()));
        std::fs::write(dir.path().join("uninstall.exe"), b"").unwrap();
        assert!(super::installed_in(dir.path()), "the name Tauri's NSIS installer uses");
    }

    /// Every start used to delete all files named *.old.exe next to the program.
    #[test]
    fn only_our_own_old_copy_is_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let now = std::time::SystemTime::now();
        for name in ["firesend_desktop.old.exe", "Tools.old.exe", "other.old.exe"] {
            std::fs::write(at(name), b"").unwrap();
        }
        super::remove_left_overs(&at("Tools.exe"), &at("none"), now);
        super::remove_left_overs(&at("firesend_desktop.exe"), &at("none"), now);
        assert!(!at("firesend_desktop.old.exe").exists());
        assert!(at("Tools.old.exe").exists() && at("other.old.exe").exists());
        std::fs::write(at("firesend_desktop.old.exe"), b"").unwrap();
        std::fs::write(at("uninstall.exe"), b"").unwrap();
        super::remove_left_overs(&at("firesend_desktop.exe"), &at("none"), now);
        assert!(at("firesend_desktop.old.exe").exists(), "an installed copy makes none, so this one is the user's");
    }

    /// The time limit of the check ended every download that took longer: on a slow line no update ever arrived.
    #[test]
    fn a_download_may_take_longer_than_the_check() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0_u8; 4096];
                let read = stream.read(&mut request).unwrap();
                if String::from_utf8_lossy(&request[..read]).starts_with("GET /latest") {
                    let body = format!(r#"{{"version":"99.0.0","url":"http://{address}/setup.exe","signature":"none"}}"#);
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                } else {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
                    for _ in 0..6 {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        let _ = stream.write_all(b"x").and_then(|()| stream.flush());
                    }
                }
            }
        });
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert("updater".into(), serde_json::json!({ "pubkey": "", "endpoints": [] }));
        let app = tauri::test::mock_builder().plugin(tauri_plugin_updater::Builder::new().build()).build(context).unwrap();
        let config = super::ResolvedUpdaterConfig {
            endpoints: vec![format!("http://{address}/latest.json")],
            pubkey: "none".into(),
            check_on_startup: true,
            timeout_secs: 1,
            source: "test".into(),
        };
        let (mut arrived, mut finished) = (0, false);
        let result = tauri::async_runtime::block_on(async {
            let update = super::fetch_update(app.handle(), &config).await.unwrap().expect("a newer version");
            update.download(|chunk, _| arrived += chunk, || finished = true).await
        });
        assert_eq!((arrived, finished), (6, true), "{:?}", result.err());
        assert!(result.is_err(), "a file without a valid signature is never taken");
    }

    /// Every copy up to test release 14 asked an address that never existed, so nobody ever heard of a new version.
    #[test]
    fn a_new_version_is_told_with_and_without_a_signature() {
        use std::io::{Read, Write};
        let file = super::parse_updater_file(include_str!("../resources/updater-config.json"), "test").unwrap().unwrap();
        assert_eq!(file.endpoints, ["https://firesend.pokedb.site/latest.json"]);
        assert!(file.check_on_startup);
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert("updater".into(), serde_json::json!({ "pubkey": "", "endpoints": [] }));
        let app = tauri::test::mock_builder().plugin(tauri_plugin_updater::Builder::new().build()).build(context).unwrap();
        for (version, signature, expected) in [("99.0.0", "", (true, false)), ("99.0.0", "c2ln", (true, true)), ("0.0.1", "c2ln", (false, false))] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = server.local_addr().unwrap();
            let body = format!(r#"{{"version":"{version}","notes":"New","url":"https://example.com/setup.exe","signature":"{signature}"}}"#);
            std::thread::spawn(move || {
                let (mut stream, _) = server.accept().unwrap();
                let _ = stream.read(&mut [0_u8; 4096]);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            });
            let config = super::ResolvedUpdaterConfig { endpoints: vec![format!("http://{address}/latest.json")], ..file.clone() };
            let answer = tauri::async_runtime::block_on(super::look(app.handle(), config));
            let found = answer.data.unwrap_or_else(|| panic!("{:?}", answer.error));
            assert_eq!((found.available, found.installable), expected, "{version} {signature:?}");
        }
    }

    /// The updater plugin keeps each setup it has downloaded.
    #[test]
    fn downloaded_setups_are_removed_after_an_hour() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str, file: &str| {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join(file), b"").unwrap();
            folder
        };
        let done = folder("FireSend Desktop-0.3.2-updater-a1", "FireSend Desktop-0.3.2-installer.exe");
        let theirs = folder("Other-1.0-updater-c3", "Other-1.0-installer.exe");
        let mixed = folder("FireSend Desktop-0.3.2-updater-d4", "notes.txt");
        let (exe, now) = (temp.path().join("x.exe"), std::time::SystemTime::now());
        super::remove_left_overs(&exe, temp.path(), now);
        assert!(done.exists(), "it may be running");
        super::remove_left_overs(&exe, temp.path(), now + std::time::Duration::from_secs(7200));
        assert!(!done.exists());
        assert!(theirs.exists() && mixed.join("notes.txt").exists());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_update_tests {
    use super::linux_self_update_refusal;
    use tauri::utils::config::BundleType;

    #[test]
    fn only_deb_rpm_and_a_running_appimage_update_themselves() {
        assert_eq!(linux_self_update_refusal(Some(BundleType::Deb), false), None);
        assert_eq!(linux_self_update_refusal(Some(BundleType::Rpm), false), None);
        assert_eq!(linux_self_update_refusal(Some(BundleType::AppImage), true), None);
        assert!(linux_self_update_refusal(Some(BundleType::AppImage), false).is_some(), "extracted AppImage");
        let plain = linux_self_update_refusal(None, false).unwrap();
        assert!(plain.contains("package manager"), "{plain}");
        // A cargo-built binary (this test) carries no bundle type.
        assert!(tauri::utils::platform::bundle_type().is_none());
    }
}

#[cfg(test)]
mod update_key_tests {
    /// Installed into a folder with other things in it, the installer emptied its "logs", "cache" and "tmp" and the
    /// uninstaller removed all of it.
    #[test]
    fn the_installer_deletes_only_what_belongs_to_firesend() {
        let ours = [
            r"firesend_desktop.old.exe", r"FireSend Desktop.old.exe", r"FireSend Desktop.exe", r"${EXE}", r"uninstall.exe",
            r"heavy_stress_bench.exe", r"measure_agent_handles.exe", r"phase1_bench.exe", r"recovery_probe.exe", r"transfer_bench.exe",
            r"resources\updater-config.example.json", r"resources\updater-config.json", r"\{{this.[1]}}", r"\{{this}}",
            r"data\firesend-desktop.sqlite", r"data\firesend-desktop.sqlite-wal", r"data\firesend-desktop.sqlite-shm",
            r"firesend_desktop.exe.firesend-old", r"firesend.exe.firesend-old", r"uninstall.exe.firesend-old", r"${name}",
            r"${name}.firesend-new", r"${name}.firesend-old", r"${name}.firesend-none",
        ];
        let our_folders = [r".webview2-fixed-runtime", r"data\viewer_cache"];
        for file in [include_str!("../installer-assets/installer-hooks.nsh"), include_str!("../installer-assets/installer.nsi")] {
            // NSIS deletes through links: each folder is looked at first.
            let lines: Vec<&str> = file.lines().map(str::trim).collect();
            for (at, line) in lines.iter().enumerate().filter(|(_, line)| line.starts_with("RMDir /r")) {
                let folder = &line["RMDir /r ".len()..];
                assert!(lines[at - 2].starts_with("!insertmacro HasLink") && lines[at - 2].ends_with(folder), "not looked at: {line}");
            }
            for line in file.lines().map(str::trim).filter(|line| line.contains("$INSTDIR")) {
                let named = |names: &[&str]| names.iter().any(|name| line.ends_with(&format!("\"$INSTDIR\\{name}\"")));
                if line.starts_with("RMDir /r") {
                    assert!(named(&our_folders), "deletes other people's folders: {line}");
                } else if line.starts_with("Delete ") {
                    assert!(named(&ours), "deletes other people's files: {line}");
                }
            }
        }
    }

    /// Tauri puts every program it finds in `src/bin` into the setup, whatever Cargo.toml calls it.
    #[test]
    fn only_the_command_line_is_installed_next_to_the_app() {
        let programs = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/bin")).unwrap();
        assert_eq!(programs.map(|entry| entry.unwrap().file_name()).collect::<Vec<_>>(), ["firesend.rs"]);
    }

    /// Tauri fills in the setup's template, comments too: braces with anything else in them ended the release build, and a tag
    /// behind a single backslash stays as it is.
    #[test]
    fn the_setup_template_holds_only_tags_tauri_can_read() {
        let template = include_str!("../installer-assets/installer.nsi");
        for (at, _) in template.match_indices("\\{{") {
            assert!(template[..at].ends_with('\\'), "not filled in: {}", &template[at..at + 20]);
        }
        for tag in template.split("{{").skip(1) {
            let tag = tag.split("}}").next().unwrap();
            let name = tag.trim_start_matches("#each ").trim_start_matches("no-escape ").trim_end_matches(" as |protocol| ~");
            let known = |c: char| c.is_ascii_alphanumeric() || "_@/.[]".contains(c);
            assert!(!name.is_empty() && !name.contains("..") && name.chars().all(known), "not a tag: {{{{{tag}}}}}");
        }
    }

    /// They held two different keys: updates are signed for one of them and checked with the other.
    #[test]
    fn both_config_files_hold_the_same_update_key() {
        let read = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        let bundler = read(include_str!("../tauri.conf.json"));
        let app = read(include_str!("../resources/updater-config.json"));
        let key = app["pubkey"].as_str().unwrap();
        assert!(!key.is_empty());
        assert_eq!(bundler["plugins"]["updater"]["pubkey"], key);
    }

    /// `candidate_paths` looks next to the program; the file used to be installed in a folder below it, so no installed copy
    /// ever found an update.
    #[test]
    fn the_update_settings_are_installed_where_the_app_looks() {
        let bundler: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(bundler["bundle"]["resources"]["resources/updater-config.json"], "updater-config.json");
    }
}
