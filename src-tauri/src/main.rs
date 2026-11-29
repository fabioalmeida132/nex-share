// Hides the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use tauri::{Emitter, Manager, RunEvent, State};
use tela_native::{AppWindow, Microphone, Screen, ShareOptions, ShareState, Sharing, WebcamDevice};

/// Validated by build.rs (no quotes or backslashes), so `{:?}` yields a valid JS string literal.
const SERVER_URL: &str = env!("NEXSHARE_SERVER");

// Commands are async so they run on Tauri's tokio runtime, which the sharing engine needs.

#[tauri::command]
async fn share_screens(sharing: State<'_, Sharing>) -> Result<Vec<Screen>, String> {
    sharing.screens()
}

#[tauri::command]
async fn share_windows(sharing: State<'_, Sharing>) -> Result<Vec<AppWindow>, String> {
    sharing.windows()
}

#[tauri::command]
async fn share_webcams(sharing: State<'_, Sharing>) -> Result<Vec<WebcamDevice>, String> {
    sharing.webcams().await
}

#[tauri::command]
async fn share_mics(sharing: State<'_, Sharing>) -> Result<Vec<Microphone>, String> {
    sharing.microphones()
}

#[tauri::command]
async fn share_state(sharing: State<'_, Sharing>) -> Result<ShareState, String> {
    Ok(sharing.state())
}

#[tauri::command]
async fn share_start(sharing: State<'_, Sharing>, options: ShareOptions) -> Result<(), String> {
    sharing.start(options).await
}

#[tauri::command]
async fn share_update(sharing: State<'_, Sharing>, options: ShareOptions) -> Result<(), String> {
    sharing.update(options);
    Ok(())
}

#[tauri::command]
async fn share_pause(sharing: State<'_, Sharing>) -> Result<(), String> {
    sharing.pause();
    Ok(())
}

#[tauri::command]
async fn share_end(sharing: State<'_, Sharing>) -> Result<(), String> {
    sharing.end();
    Ok(())
}

fn main() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            app.manage(Sharing::new(
                SERVER_URL,
                Arc::new(move |state: ShareState| {
                    let _ = handle.emit("share-state", state);
                }),
            ));
            // The window is created here (not from tauri.conf.json) to inject the server address
            // before the UI scripts run.
            let config = app.config().app.windows.first().cloned().expect("janela 'main' em tauri.conf.json");
            let _window = tauri::WebviewWindowBuilder::from_config(app, &config)?
                .initialization_script(format!("window.__NEXSHARE_SERVER__ = {SERVER_URL:?};"))
                .build()?;
            #[cfg(target_os = "linux")]
            enable_webkit_media(&_window);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            share_screens,
            share_mics,
            share_windows,
            share_webcams,
            share_state,
            share_start,
            share_update,
            share_pause,
            share_end
        ])
        .build(tauri::generate_context!())
        .expect("falha ao iniciar o NexShare");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            // End the room (so the code stops working) and stop FFmpeg before quitting.
            let sharing = handle.state::<Sharing>();
            tauri::async_runtime::block_on(sharing.shutdown());
        }
    });
}

/// WebKitGTK ships WebRTC and getUserMedia/getDisplayMedia disabled and denies media
/// permission requests by default. This only helps when the distro's WebKitGTK was built
/// with WebRTC; the UI detects and explains when it wasn't.
#[cfg(target_os = "linux")]
fn enable_webkit_media(window: &tauri::WebviewWindow) {
    use webkit2gtk::glib::prelude::ObjectExt;
    use webkit2gtk::{PermissionRequestExt, SettingsExt, UserMediaPermissionRequest, WebViewExt};

    let result = window.with_webview(|webview| {
        let view = webview.inner();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_webrtc(true);
            settings.set_enable_media_stream(true);
        }
        // Screen capture still goes through the desktop's own picker (xdg-desktop-portal).
        view.connect_permission_request(|_, request| {
            if request.is::<UserMediaPermissionRequest>() {
                request.allow();
                true
            } else {
                false
            }
        });
    });
    if let Err(err) = result {
        eprintln!("[nexshare] não consegui configurar o WebKitGTK: {err}");
    }
}
