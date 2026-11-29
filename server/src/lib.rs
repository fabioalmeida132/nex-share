//! NexShare server (runs on the VPS).
//!
//! The sharer's app creates a room and gets a short code; viewers join with that code.
//! The server only relays WebRTC signaling and hands out short-lived TURN credentials:
//! video goes from the sharer to each viewer directly (or through TURN when a network
//! blocks direct connections). It also serves the web UI, which is watch-only.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::prelude::{Engine, BASE64_STANDARD};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use sha1::Sha1;
use tokio::sync::mpsc;

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // no 0/O, 1/I
const CODE_LEN: usize = 6;
const MAX_ROOMS: usize = 1000;
/// Video is sent from the sharer to each viewer separately, so its upload is the real limit.
const MAX_VIEWERS: usize = 10;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
/// How long a room survives after the sharer's app disconnects (reload, network hiccup).
const HOST_GRACE: Duration = Duration::from_secs(120);
const REAP_INTERVAL: Duration = Duration::from_secs(15);
const TURN_CREDENTIAL_TTL: u64 = 12 * 3600;
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// Codes are the only secret protecting a stream, so guessing must be slow.
const MAX_FAILED_JOINS: u32 = 10;
const MAX_ROOMS_CREATED: u32 = 5;

const UI_FILES: &[(&str, &str, &[u8])] = &[
    ("index.html", "text/html; charset=utf-8", include_bytes!("../../ui/index.html")),
    ("style.css", "text/css; charset=utf-8", include_bytes!("../../ui/style.css")),
    ("boot.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/boot.js")),
    ("app.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/app.js")),
    ("common.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/common.js")),
    ("config.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/config.js")),
    ("share.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/share.js")),
    ("watch.js", "text/javascript; charset=utf-8", include_bytes!("../../ui/watch.js")),
    ("logo.svg", "image/svg+xml", include_bytes!("../../ui/logo.svg")),
    ("fonts/outfit.woff2", "font/woff2", include_bytes!("../../ui/fonts/outfit.woff2")),
];

pub struct Config {
    pub stun_urls: Vec<String>,
    pub turn: Option<Turn>,
    /// Take the client IP from X-Forwarded-For. Only enable behind a reverse proxy that sets it.
    pub trust_proxy: bool,
}

pub struct Turn {
    pub urls: Vec<String>,
    /// Same value as coturn's `static-auth-secret`.
    pub secret: String,
}

type Tx = mpsc::UnboundedSender<String>;

struct Peer {
    name: String,
    tx: Tx,
}

struct Room {
    secret: String,
    host: Option<(u64, Tx)>,
    host_left_at: Option<Instant>,
    viewers: HashMap<u64, Peer>,
}

#[derive(Default)]
struct Limit {
    window_start: Option<Instant>,
    failed_joins: u32,
    rooms_created: u32,
}

#[derive(Default)]
struct Hub {
    next_id: u64,
    rooms: HashMap<String, Room>,
    limits: HashMap<IpAddr, Limit>,
}

impl Hub {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn limit(&mut self, ip: IpAddr) -> &mut Limit {
        let limit = self.limits.entry(ip).or_default();
        if limit.window_start.map_or(true, |start| start.elapsed() > RATE_WINDOW) {
            *limit = Limit { window_start: Some(Instant::now()), ..Limit::default() };
        }
        limit
    }

    fn close_room(&mut self, code: &str, reason: &str) {
        if let Some(room) = self.rooms.remove(code) {
            for viewer in room.viewers.values() {
                let _ = viewer.tx.send(ended(reason));
            }
            if let Some((_, host)) = room.host {
                let _ = host.send(ended(reason));
            }
        }
    }
}

struct AppState {
    config: Config,
    hub: Mutex<Hub>,
}

pub async fn serve(listener: tokio::net::TcpListener, config: Config) -> std::io::Result<()> {
    let state = Arc::new(AppState { config, hub: Mutex::new(Hub::default()) });
    tokio::spawn(reap_rooms(state.clone()));
    let app = Router::new()
        .route("/", get(|| ui_file(Path("index.html".to_string()))))
        .route("/ws", get(ws_upgrade))
        .route("/*file", get(ui_file))
        .with_state(state);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await
}

/* ------------------------------------------------------------------ http */

async fn ui_file(Path(file): Path<String>) -> Response {
    let Some((_, mime, body)) = UI_FILES.iter().find(|(name, _, _)| *name == file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, *mime),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'",
            ),
        ],
        *body,
    )
        .into_response()
}

/// Rooms whose sharer never came back are closed so their codes stop working.
async fn reap_rooms(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(REAP_INTERVAL);
    loop {
        tick.tick().await;
        let mut hub = state.hub.lock().unwrap();
        let expired: Vec<String> = hub
            .rooms
            .iter()
            .filter(|(_, room)| room.host_left_at.is_some_and(|at| at.elapsed() > HOST_GRACE))
            .map(|(code, _)| code.clone())
            .collect();
        for code in expired {
            hub.close_room(&code, "A transmissão terminou.");
        }
        hub.limits.retain(|_, l| l.window_start.is_some_and(|start| start.elapsed() <= RATE_WINDOW));
    }
}

/* ------------------------------------------------------------- signaling */

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Hello {
    /// Without code/secret: create a room. With them: reattach to that room after a reconnect.
    Host {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        secret: Option<String>,
    },
    Viewer {
        code: String,
        #[serde(default)]
        name: String,
    },
}

#[derive(Deserialize)]
struct ClientMessage {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    to: Option<u64>,
    #[serde(default)]
    data: Value,
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ip = client_ip(&state.config, addr, &headers);
    ws.max_message_size(MAX_MESSAGE_BYTES).on_upgrade(move |socket| handle_socket(socket, state, ip))
}

fn client_ip(config: &Config, addr: SocketAddr, headers: &HeaderMap) -> IpAddr {
    if config.trust_proxy {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse().ok());
        if let Some(ip) = forwarded {
            return ip;
        }
    }
    addr.ip()
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, ip: IpAddr) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    // Single writer task; once every sender for this peer is dropped the socket closes.
    // Pings keep reverse proxies (nginx closes after 60 s of silence) from cutting idle sockets.
    tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
        loop {
            let message = tokio::select! {
                text = rx.recv() => match text {
                    Some(text) => Message::Text(text),
                    None => break,
                },
                _ = keepalive.tick() => Message::Ping(Vec::new()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let hello = match tokio::time::timeout(HELLO_TIMEOUT, next_text(&mut stream)).await {
        Ok(Some(text)) => serde_json::from_str::<Hello>(&text).ok(),
        _ => None,
    };
    match hello {
        Some(Hello::Host { code, secret }) => run_host(&state, ip, tx, &mut stream, code, secret).await,
        Some(Hello::Viewer { code, name }) => run_viewer(&state, ip, tx, &mut stream, &code, clean_name(&name)).await,
        None => {}
    }
}

async fn run_host(
    state: &AppState,
    ip: IpAddr,
    tx: Tx,
    stream: &mut WsStream,
    code: Option<String>,
    secret: Option<String>,
) {
    let (code, id) = {
        let mut hub = state.hub.lock().unwrap();
        let id = hub.next_id();
        let reattach = match (code, secret) {
            (Some(code), Some(secret)) => hub
                .rooms
                .get(&code)
                .is_some_and(|room| constant_time_eq(&room.secret, &secret))
                .then_some(code),
            _ => None,
        };
        let code = match reattach {
            Some(code) => code,
            None => {
                let limit = hub.limit(ip);
                if limit.rooms_created >= MAX_ROOMS_CREATED {
                    let _ = tx.send(ended("Muitas transmissões criadas em pouco tempo. Aguarde um minuto."));
                    return;
                }
                limit.rooms_created += 1;
                if hub.rooms.len() >= MAX_ROOMS {
                    let _ = tx.send(ended("O servidor está cheio. Tente de novo mais tarde."));
                    return;
                }
                let code = loop {
                    let candidate = random_code();
                    if !hub.rooms.contains_key(&candidate) {
                        break candidate;
                    }
                };
                let room = Room { secret: random_string(24), host: None, host_left_at: None, viewers: HashMap::new() };
                hub.rooms.insert(code.clone(), room);
                code
            }
        };
        let room = hub.rooms.get_mut(&code).expect("room exists");
        if let Some((_, old)) = room.host.replace((id, tx.clone())) {
            let _ = old.send(ended("Esta transmissão foi aberta em outra janela."));
        }
        room.host_left_at = None;
        let viewers: Vec<Value> = room.viewers.iter().map(|(id, v)| json!({ "id": id, "name": v.name })).collect();
        let _ = tx.send(
            json!({
                "type": "welcome",
                "code": code,
                "secret": room.secret,
                "viewers": viewers,
                "iceServers": ice_servers(&state.config),
            })
            .to_string(),
        );
        (code, id)
    };
    drop(tx);

    while let Some(text) = next_text(stream).await {
        let Ok(msg) = serde_json::from_str::<ClientMessage>(&text) else { continue };
        let mut hub = state.hub.lock().unwrap();
        match msg.kind.as_str() {
            "signal" => {
                let viewer = hub.rooms.get(&code).and_then(|room| room.viewers.get(&msg.to?));
                if let Some(viewer) = viewer {
                    let _ = viewer.tx.send(json!({ "type": "signal", "data": msg.data }).to_string());
                }
            }
            "end" => {
                hub.close_room(&code, "A transmissão terminou.");
                return;
            }
            _ => {}
        }
    }

    let mut hub = state.hub.lock().unwrap();
    if let Some(room) = hub.rooms.get_mut(&code) {
        if room.host.as_ref().is_some_and(|(host_id, _)| *host_id == id) {
            room.host = None;
            room.host_left_at = Some(Instant::now());
            for viewer in room.viewers.values() {
                let _ = viewer.tx.send(json!({ "type": "host-offline" }).to_string());
            }
        }
    }
}

async fn run_viewer(state: &AppState, ip: IpAddr, tx: Tx, stream: &mut WsStream, code: &str, name: String) {
    let code = normalize_code(code);
    let id = {
        let mut hub = state.hub.lock().unwrap();
        if hub.limit(ip).failed_joins >= MAX_FAILED_JOINS {
            let _ = tx.send(ended("Muitos códigos errados. Aguarde um minuto e tente de novo."));
            return;
        }
        let id = hub.next_id();
        let Some(room) = hub.rooms.get_mut(&code) else {
            hub.limit(ip).failed_joins += 1;
            let _ = tx.send(ended("Código não encontrado. Confira o código ou peça um novo."));
            return;
        };
        if room.viewers.len() >= MAX_VIEWERS {
            let _ = tx.send(ended("A transmissão está cheia."));
            return;
        }
        let _ = tx.send(
            json!({ "type": "welcome", "hostOnline": room.host.is_some(), "iceServers": ice_servers(&state.config) })
                .to_string(),
        );
        if let Some((_, host)) = &room.host {
            let _ = host.send(json!({ "type": "viewer-joined", "id": id, "name": name }).to_string());
        }
        room.viewers.insert(id, Peer { name, tx });
        id
    };

    while let Some(text) = next_text(stream).await {
        let Ok(msg) = serde_json::from_str::<ClientMessage>(&text) else { continue };
        if msg.kind != "signal" {
            continue;
        }
        let hub = state.hub.lock().unwrap();
        if let Some((_, host)) = hub.rooms.get(&code).and_then(|room| room.host.as_ref()) {
            let _ = host.send(json!({ "type": "signal", "from": id, "data": msg.data }).to_string());
        }
    }

    let mut hub = state.hub.lock().unwrap();
    if let Some(room) = hub.rooms.get_mut(&code) {
        room.viewers.remove(&id);
        if let Some((_, host)) = &room.host {
            let _ = host.send(json!({ "type": "viewer-left", "id": id }).to_string());
        }
    }
}

type WsStream = futures_util::stream::SplitStream<WebSocket>;

async fn next_text(stream: &mut WsStream) -> Option<String> {
    while let Some(Ok(message)) = stream.next().await {
        match message {
            Message::Text(text) => return Some(text),
            Message::Close(_) => return None,
            _ => {}
        }
    }
    None
}

/* --------------------------------------------------------------- helpers */

/// coturn REST-API credentials (`use-auth-secret`): valid for a limited time, no per-user setup.
fn ice_servers(config: &Config) -> Value {
    let mut servers = vec![json!({ "urls": config.stun_urls })];
    if let Some(turn) = &config.turn {
        let expiry = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() + TURN_CREDENTIAL_TTL;
        let username = format!("{expiry}:{}", random_string(8));
        let credential = turn_credential(&turn.secret, &username);
        servers.push(json!({ "urls": turn.urls, "username": username, "credential": credential }));
    }
    Value::Array(servers)
}

fn turn_credential(secret: &str, username: &str) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(username.as_bytes());
    BASE64_STANDARD.encode(mac.finalize().into_bytes())
}

fn ended(reason: &str) -> String {
    json!({ "type": "ended", "reason": reason }).to_string()
}

/// Accepts "k7p-2qx", "K7P2QX", " k7p 2qx " ...
fn normalize_code(code: &str) -> String {
    code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

fn random_code() -> String {
    let mut rng = rand::thread_rng();
    (0..CODE_LEN).map(|_| CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())] as char).collect()
}

fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
    let name = name.trim();
    if name.is_empty() {
        "Espectador".into()
    } else {
        name.into()
    }
}

fn random_string(len: usize) -> String {
    rand::thread_rng().sample_iter(&Alphanumeric).take(len).map(char::from).collect()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_normalized() {
        assert_eq!(normalize_code(" k7p-2qx "), "K7P2QX");
        let code = random_code();
        assert_eq!(code.len(), CODE_LEN);
        assert_eq!(normalize_code(&code), code);
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(clean_name("  Ana  "), "Ana");
        assert_eq!(clean_name("\u{0007}"), "Espectador");
        assert_eq!(clean_name(&"x".repeat(100)).len(), 32);
    }

    #[test]
    fn token_comparison() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }

    #[test]
    fn turn_credential_matches_coturn_formula() {
        // base64(hmac-sha1("secret", "1700000000:user")), computed independently with openssl.
        assert_eq!(turn_credential("secret", "1700000000:user"), include_str!("../tests/expected_turn_credential.txt").trim());
    }

    #[test]
    fn failed_joins_are_rate_limited_per_ip() {
        let mut hub = Hub::default();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        hub.limit(ip).failed_joins = MAX_FAILED_JOINS;
        assert_eq!(hub.limit(ip).failed_joins, MAX_FAILED_JOINS);
        assert_eq!(hub.limit("203.0.113.8".parse().unwrap()).failed_joins, 0);
    }
}
