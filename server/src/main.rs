//! Configuration (environment variables):
//!   PORT          default 8080
//!   STUN_URLS     comma separated, default Google's public STUN
//!   TURN_URLS     comma separated, e.g. turn:exemplo.com:3478?transport=udp
//!   TURN_SECRET   coturn static-auth-secret (TURN is enabled when both TURN vars are set)
//!   TRUST_PROXY   "1" when running behind a reverse proxy that sets X-Forwarded-For

fn list(var: &str) -> Vec<String> {
    std::env::var(var)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let mut stun_urls = list("STUN_URLS");
    if stun_urls.is_empty() {
        stun_urls.push("stun:stun.l.google.com:19302".into());
    }
    let turn_urls = list("TURN_URLS");
    let turn = match std::env::var("TURN_SECRET") {
        Ok(secret) if !secret.is_empty() && !turn_urls.is_empty() => Some(tela_server::Turn { urls: turn_urls, secret }),
        _ => None,
    };
    if turn.is_none() {
        eprintln!("[tela-server] TURN desativado: algumas redes não vão conseguir conectar.");
    }
    let config = tela_server::Config {
        stun_urls,
        turn,
        trust_proxy: std::env::var("TRUST_PROXY").is_ok_and(|v| v == "1"),
    };

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    println!("[tela-server] ouvindo na porta {port}");
    tokio::select! {
        result = tela_server::serve(listener, config) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
