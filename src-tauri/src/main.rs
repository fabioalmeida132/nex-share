// Hides the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Validated by build.rs (no quotes or backslashes), so `{:?}` yields a valid JS string literal.
const SERVER_URL: &str = env!("TELASHARE_SERVER");

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            // The window is created here (not from tauri.conf.json) to inject the server address
            // before the UI scripts run.
            let config = app.config().app.windows.first().cloned().expect("janela 'main' em tauri.conf.json");
            let _window = tauri::WebviewWindowBuilder::from_config(app, &config)?
                .initialization_script(format!("window.__TELASHARE_SERVER__ = {SERVER_URL:?};"))
                .build()?;
            #[cfg(target_os = "linux")]
            enable_webkit_media(&_window);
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
