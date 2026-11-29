//! Runs the native sharer without the app, for testing:
//!   NEXSHARE_TEST_SOURCE=1 cargo run --bin tela-host -- ws://127.0.0.1:8090/ws
//! Prints every state change as JSON.

use std::sync::Arc;

#[tokio::main]
async fn main() {
    let url = std::env::args().nth(1).unwrap_or_else(|| "ws://127.0.0.1:8090/ws".into());
    let sharing = tela_native::Sharing::new(
        url,
        Arc::new(|state| println!("{}", serde_json::to_string(&state).unwrap_or_default())),
    );
    let options = tela_native::ShareOptions { screen: 0, window: None, quality: "1080".into(), fps: 60, pc_audio: tela_native::PcAudio::All, audio_window: None, mic: std::env::var("NEXSHARE_TEST_MIC").ok(), webcam: std::env::var("NEXSHARE_TEST_WEBCAM").ok().map(|shape| tela_native::Webcam { device: "test".into(), position: tela_native::CamPosition::BottomRight, shape: if shape == "circle" { tela_native::CamShape::Circle } else { tela_native::CamShape::Rounded }, size: tela_native::CamSize::Medium }) };
    if let Err(err) = sharing.start(options).await {
        eprintln!("erro: {err}");
        std::process::exit(1);
    }
    let _ = tokio::signal::ctrl_c().await;
    sharing.end();
}
