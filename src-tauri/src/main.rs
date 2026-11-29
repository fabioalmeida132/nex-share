// Hides the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "linux")]
            if let Some(window) = app.get_webview_window("main") {
                enable_webkit_media(&window);
            }
            #[cfg(not(target_os = "linux"))]
            let _ = app;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("falha ao iniciar o TelaShare");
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
        eprintln!("[telashare] não consegui configurar o WebKitGTK: {err}");
    }
}
