//! `firesend://` deep-link forwarding.
//!
//! The OS-level URI scheme is registered by `tauri-plugin-deep-link` via the
//! `plugins.deep-link.desktop.schemes` config in `tauri.conf.json`. This module
//! is the single glue layer that turns arrivals into a typed Tauri event the
//! frontend can consume with its existing `listen()` pattern.
//!
//! Two arrival cases are handled:
//! - **Cold start**: the app was launched *because* a link was clicked. We read
//!   `DeepLinkExt::current` at setup and emit any pending URLs once.
//! - **Warm activation**: the app was already running. `DeepLinkExt::on_open_url`
//!   fires per click; we re-emit each URL immediately.

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};
use tauri_plugin_deep_link::DeepLinkExt;

/// Event name emitted to the frontend for every `firesend://` arrival.
pub const DEEP_LINK_EVENT: &str = "firesend://deep-link";

/// Payload broadcast for each incoming deep-link URL.
#[derive(Clone, Debug, Serialize)]
pub struct DeepLinkPayload {
    /// The raw `firesend://...` URL as received from the OS.
    pub url: String,
    /// `"cold"` when the app launched on the link, `"warm"` when it was running.
    pub origin: &'static str,
}

/// Register the warm-activation listener and flush any cold-start URLs.
///
/// Called once from `setup`. Safe to call on platforms without deep-link
/// support — the `on_open_url` registration is a no-op there and `current`
/// returns an empty list.
pub fn forward_arrivals<R: Runtime>(app: &AppHandle<R>) {
    let app_handle = app.clone();

    // Warm: app already running, user clicked a firesend:// link.
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            let url = url.to_string();
            if url.is_empty() {
                continue;
            }
            // Scheme only: a link can carry a user name or path.
            eprintln!("[DEEP_LINK] warm {}: link received", url.split(':').next().unwrap_or(""));
            let _ = app_handle.emit(
                DEEP_LINK_EVENT,
                DeepLinkPayload {
                    url,
                    origin: "warm",
                },
            );
        }
    });

    // Cold start: app launched by a link. Emit anything captured before we
    // were listening. This is best-effort — failures are logged, not fatal.
    let cold_urls = match app.deep_link().get_current() {
        Ok(Some(urls)) => urls,
        _ => Vec::new(),
    };
    for url in cold_urls {
        let url_string = url.to_string();
        if url_string.is_empty() {
            continue;
        }
        eprintln!("[DEEP_LINK] cold {}: link received", url.scheme());
        let _ = app.emit(
            DEEP_LINK_EVENT,
            DeepLinkPayload {
                url: url_string,
                origin: "cold",
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tauri::{Listener, Manager};

    /// The single-instance plugin (deep-link feature) hands a second start's argv to `DeepLink::handle_cli_arguments`;
    /// that must reach the frontend as one warm `firesend://deep-link` event. Same path on Windows and Linux.
    #[test]
    fn a_second_start_argv_reaches_the_frontend_as_a_warm_link() {
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert(
            "deep-link".into(),
            serde_json::json!({ "desktop": { "schemes": ["firesend", "sftp", "ssh"] } }),
        );
        let app = tauri::test::mock_builder().plugin(tauri_plugin_deep_link::init()).build(context).unwrap();
        let (tx, rx) = mpsc::channel();
        app.listen_any(DEEP_LINK_EVENT, move |event| {
            let _ = tx.send(event.payload().to_string());
        });
        forward_arrivals(app.handle());

        let deep_link = app.state::<tauri_plugin_deep_link::DeepLink<tauri::test::MockRuntime>>();
        deep_link.handle_cli_arguments(["firesend_desktop", "firesend://connect?profile=work"].iter());
        let payload: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(payload, serde_json::json!({ "url": "firesend://connect?profile=work", "origin": "warm" }));

        // A plain second start (no link) or an unknown scheme sends nothing.
        deep_link.handle_cli_arguments(["firesend_desktop"].iter());
        deep_link.handle_cli_arguments(["firesend_desktop", "http://example.com/"].iter());
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err());
    }
}
