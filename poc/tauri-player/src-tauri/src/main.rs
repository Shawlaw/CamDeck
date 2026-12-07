// Minimal Tauri 2 shell for the C03 playback PoC.
//
// The webview is created programmatically so navigation can be locked to bundled
// assets only. No plugins (fs/shell/http/process) are installed; the only custom
// command returns the harness configuration from environment variables.
//
// C03_* environment variables (set by scripts/poc/c03_measure.mjs for the shell
// check; unset in interactive use):
//   C03_ENGINE_BASE  engine API origin (default http://127.0.0.1:19840)
//   C03_SINK         harness result sink origin, e.g. http://127.0.0.1:19841
//   C03_PLAN         JSON probe plan
//   C03_AUTO         1 = run the plan automatically once the page is ready
//   C03_RUN_ID       label recorded in the JSON result

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::env;

#[tauri::command]
fn poc_config() -> Value {
    let engine_base = env::var("C03_ENGINE_BASE")
        .unwrap_or_else(|_| "http://127.0.0.1:19840".to_string());
    let sink = env::var("C03_SINK").ok();
    let auto = env::var("C03_AUTO").map(|v| v == "1").unwrap_or(false);
    let run_id = env::var("C03_RUN_ID").ok();
    let plan: Value = env::var("C03_PLAN")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| {
            json!({
                "planId": "tauri-default",
                "engineBase": engine_base,
                "streams": {
                    "h264": { "src": "h264", "kind": "video", "mseCodec": "avc1.42E01E" }
                },
                "tests": [
                    { "id": "codec-probe", "type": "codecProbe" },
                    { "id": "renderer-info", "type": "rendererInfo" },
                    { "id": "webrtc-h264", "type": "webrtc", "stream": "h264", "seconds": 5, "reps": 1 }
                ]
            })
        });
    json!({
        "shell": "tauri",
        "engineBase": engine_base,
        "sink": sink,
        "auto": auto,
        "runId": run_id,
        "plan": plan,
        "grid": { "tiles": [1, 4, 9], "streamPattern": "h264_{n}", "seconds": 10 }
    })
}

fn main() {
    eprintln!(
        "camdeck-poc-player starting: pid={} engine={}",
        std::process::id(),
        env::var("C03_ENGINE_BASE").unwrap_or_else(|_| "<default>".to_string())
    );
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![poc_config])
        .setup(|app| {
            // Default is the bundled frontend (tauri://localhost). The measurement
            // harness can instead point the same page at a loopback static server
            // (C03_PAGE_URL) to separate "WebView2 can decode" from "the bundled
            // origin may call the engine across origins". Never a remote URL.
            let webview_url = match env::var("C03_PAGE_URL") {
                Ok(raw) => {
                    let url: tauri::Url = raw
                        .parse()
                        .expect("C03_PAGE_URL must be a valid loopback URL");
                    let host = url.host_str().unwrap_or("");
                    assert!(
                        url.scheme() == "http" && (host == "127.0.0.1" || host == "localhost"),
                        "C03_PAGE_URL must be a loopback http URL, got {url}"
                    );
                    eprintln!("using external loopback page {url}");
                    tauri::WebviewUrl::External(url)
                }
                Err(_) => tauri::WebviewUrl::App("index.html".into()),
            };
            let window = tauri::WebviewWindowBuilder::new(app, "main", webview_url)
            .title("CamDeck Fork — C03 Playback PoC")
            .inner_size(1280.0, 800.0)
            .on_navigation(|url| {
                // Bundled assets (tauri://localhost, or http://tauri.localhost on
                // some platforms) and, for the headless measurement mode only, a
                // loopback http page. Everything else (remote http(s), file://,
                // data:) is refused before navigation.
                let host = url.host_str().unwrap_or("");
                let allowed = url.scheme() == "tauri"
                    || (url.scheme() == "http"
                        && (host == "tauri.localhost" || host == "127.0.0.1" || host == "localhost"));
                if !allowed {
                    eprintln!("blocked navigation to {url}");
                }
                allowed
            })
            .build()?;
            window.set_focus().ok();
            eprintln!("main window created (label=main)");
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
