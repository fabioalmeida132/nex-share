//! Native screen sharing: FFmpeg capture + hardware H.264 (and Opus audio), sent with WebRTC
//! (webrtc-rs) to every viewer. Signaling uses the same NexShare server protocol as the
//! viewers' pages, so the web page and the app's watch tab are unchanged.

mod ffmpeg;
#[cfg(windows)]
mod loopback;
mod screens;
mod mixer;
mod stream;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::{APIBuilder, API};
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

pub use ffmpeg::{CamPosition, CamShape, CamSize, Webcam, WebcamDevice};
pub use screens::{AppWindow, Screen};

/// Receives every state change (the app forwards it to the UI).
pub type StateListener = Arc<dyn Fn(ShareState) + Send + Sync>;

const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/* ------------------------------------------------------------ public api */

#[derive(Deserialize, Clone)]
pub struct ShareOptions {
    pub screen: u32,
    /// Capture this application window (HWND from `Sharing::windows`) instead of the screen.
    #[serde(default)]
    pub window: Option<u64>,
    pub quality: String,
    pub fps: u32,
    /// Which part of the PC's sound to send.
    #[serde(default)]
    pub pc_audio: PcAudio,
    /// Window whose application is heard, for `PcAudio::Window`.
    #[serde(default)]
    pub audio_window: Option<u64>,
    /// Microphone to mix in (id from `Sharing::microphones`).
    #[serde(default)]
    pub mic: Option<String>,
    /// Webcam picture-in-picture (corner, shape, size).
    #[serde(default)]
    pub webcam: Option<Webcam>,
}

/// PC sound choice, as offered in the UI.
#[derive(Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PcAudio {
    /// Only the shared window's application (falls back to everything for a monitor).
    /// Other apps (Discord included) stay out, so nobody in a call hears themselves twice.
    #[default]
    App,
    /// Only the application of `audio_window` (e.g. Spotify while sharing a monitor).
    Window,
    All,
    None,
}

#[derive(Serialize, Clone, Debug)]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub default: bool,
}

impl ShareOptions {
    /// (max height, bitrate in kbps)
    fn profile(&self) -> (u32, u32) {
        let (height, kbps) = match self.quality.as_str() {
            "720" => (720, 3000),
            "1440" => (1440, 10000),
            "source" => (2160, 14000),
            _ => (1080, 6000),
        };
        // 30 fps needs ~60% of the bits for the same quality.
        (height, if self.fps <= 30 { kbps * 6 / 10 } else { kbps })
    }

    fn fps(&self) -> u32 {
        self.fps.clamp(15, 60)
    }
}

#[derive(Serialize, Clone, Default)]
pub struct ShareState {
    room: Option<RoomInfo>,
    live: bool,
    viewers: Vec<ViewerInfo>,
    stats: Option<Stats>,
    status: Option<StatusInfo>,
}

#[derive(Serialize, Clone)]
struct RoomInfo {
    code: String,
}

#[derive(Serialize, Clone)]
struct ViewerInfo {
    id: u64,
    name: String,
    state: &'static str,
}

#[derive(Serialize, Clone)]
struct Stats {
    width: u32,
    height: u32,
    fps: f64,
    kbps: f64,
    encoder: &'static str,
    /// What the audio track carries, e.g. "som do aplicativo + microfone".
    sound: String,
    /// Windows: whether the capture got high GPU priority.
    gpu_priority: Option<&'static str>,
}

#[derive(Serialize, Clone)]
struct StatusInfo {
    kind: &'static str,
    text: String,
}

/// Tauri-managed handle. All methods are cheap; the work happens in background tasks.
pub struct Sharing {
    inner: Arc<Mutex<Inner>>,
}

impl Sharing {
    pub fn new(server_url: impl Into<String>, listener: StateListener) -> Self {
        // TLS for the wss:// signaling connection (ring: no C toolchain surprises on Windows).
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self { inner: Arc::new(Mutex::new(Inner { listener, server_url: server_url.into(), session: None, status: None })) }
    }

    pub async fn webcams(&self) -> Result<Vec<WebcamDevice>, String> {
        ffmpeg::webcams().await
    }

    pub fn microphones(&self) -> Result<Vec<Microphone>, String> {
        #[cfg(windows)]
        return loopback::microphones();
        #[cfg(not(windows))]
        ffmpeg::microphones()
    }

    pub fn windows(&self) -> Result<Vec<AppWindow>, String> {
        screens::windows()
    }

    pub fn screens(&self) -> Result<Vec<Screen>, String> {
        screens::list()
    }

    pub fn state(&self) -> ShareState {
        self.inner.lock().unwrap().snapshot()
    }

    pub async fn start(&self, options: ShareOptions) -> Result<(), String> {
        let encoder = probe_cached().await?;
        let screen_size = source_size(&options);
        let mut inner = self.inner.lock().unwrap();
        inner.status = None;
        if inner.session.is_none() {
            let session = Session::new()?;
            inner.session = Some(session);
            spawn_signaling(self.inner.clone());
        }
        let session = inner.session.as_mut().unwrap();
        if session.capture.is_some() {
            return Ok(());
        }
        session.options = Some(options.clone());
        session.screen_size = screen_size;
        session.encoder = Some(encoder);
        start_capture(&self.inner, session);
        let offers: Vec<u64> = session.viewers.keys().copied().collect();
        inner.emit();
        drop(inner);
        for id in offers {
            spawn_offer(self.inner.clone(), id);
        }
        Ok(())
    }

    /// Restarts the video capture with new source/quality/fps; audio and viewers stay connected.
    pub fn update(&self, options: ShareOptions) {
        let size = source_size(&options);
        let mut inner = self.inner.lock().unwrap();
        let Some(session) = inner.session.as_mut() else { return };
        let Some(stats) = session.capture.as_ref().map(|c| c.stats.clone()) else { return };
        // Audio choices can't change while live (the UI locks them)…
        let (pc_audio, audio_window, mic) =
            session.options.as_ref().map(|o| (o.pc_audio, o.audio_window, o.mic.clone())).unwrap_or_default();
        session.options = Some(ShareOptions { pc_audio, audio_window, mic, ..options });
        session.screen_size = size;
        let video = spawn_video(&self.inner, session, stats);
        // …but "only the shared app" follows the newly chosen window.
        let (sources, sound) = resolve_audio(session.options.as_ref().unwrap());
        let restart_audio = session.capture.as_ref().is_some_and(|c| c.sources != sources);
        let audio = restart_audio.then(|| spawn_audio_if_any(&self.inner, session, sources.clone()));
        if let Some(capture) = session.capture.as_mut() {
            std::mem::replace(&mut capture.video, video).abort();
            if let Some(audio) = audio {
                if let Some(old) = std::mem::replace(&mut capture.audio, audio) {
                    old.abort();
                }
                capture.sources = sources;
                capture.sound = sound;
            }
        }
        inner.emit();
    }

    pub fn pause(&self) {
        let mut inner = self.inner.lock().unwrap();
        let Some(session) = inner.session.as_mut() else { return };
        session.stop_capture();
        inner.emit();
    }

    pub fn end(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(mut session) = inner.session.take() {
            session.send(json!({ "type": "end" }));
            session.stop_capture();
            session.close();
        }
        inner.status = Some(StatusInfo { kind: "", text: "Transmissão encerrada. O código antigo não funciona mais.".into() });
        inner.emit();
    }

    /// Ends the room and gives the "end" message a moment to reach the server before exit.
    pub async fn shutdown(&self) {
        self.end();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/* ---------------------------------------------------------------- state */

struct Inner {
    listener: StateListener,
    server_url: String,
    session: Option<Session>,
    status: Option<StatusInfo>,
}

impl Inner {
    fn snapshot(&self) -> ShareState {
        let Some(s) = &self.session else {
            return ShareState { status: self.status.clone(), ..Default::default() };
        };
        let live = s.capture.is_some();
        ShareState {
            room: s.room.as_ref().map(|r| RoomInfo { code: r.code.clone() }),
            live,
            viewers: s
                .viewers
                .iter()
                .map(|(id, v)| ViewerInfo {
                    id: *id,
                    name: v.name.clone(),
                    state: if v.connected { "connected" } else { "connecting" },
                })
                .collect(),
            stats: s.capture.as_ref().and_then(|c| c.stats.lock().unwrap().clone()),
            status: self.status.clone().or_else(|| s.status.clone()),
        }
    }

    fn emit(&self) {
        (self.listener)(self.snapshot());
    }
}

struct Room {
    code: String,
    secret: String,
}

struct Viewer {
    name: String,
    pc: Option<Arc<RTCPeerConnection>>,
    offer_id: u64,
    connected: bool,
}

struct Capture {
    video: JoinHandle<()>,
    audio: Option<JoinHandle<()>>,
    stats: Arc<Mutex<Option<Stats>>>,
    /// What the audio task captures, and how the stats line describes it.
    sources: ffmpeg::AudioSources,
    sound: String,
}

struct Session {
    api: Arc<API>,
    video: Arc<TrackLocalStaticSample>,
    audio: Arc<TrackLocalStaticSample>,
    room: Option<Room>,
    ice_servers: Vec<RTCIceServer>,
    out: Option<mpsc::UnboundedSender<String>>,
    viewers: HashMap<u64, Viewer>,
    next_offer: u64,
    options: Option<ShareOptions>,
    screen_size: Option<(u32, u32)>,
    encoder: Option<ffmpeg::Encoder>,
    capture: Option<Capture>,
    status: Option<StatusInfo>,
    closed: bool,
}

impl Session {
    fn new() -> Result<Self, String> {
        let mut media = MediaEngine::default();
        media.register_default_codecs().map_err(|e| e.to_string())?;
        let registry = register_default_interceptors(Registry::new(), &mut media).map_err(|e| e.to_string())?;
        let api = APIBuilder::new().with_media_engine(media).with_interceptor_registry(registry).build();
        let video = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_H264.to_owned(),
                clock_rate: 90000,
                channels: 0,
                sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
                rtcp_feedback: vec![],
            },
            "video".to_owned(),
            "nexshare".to_owned(),
        ));
        let audio = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                rtcp_feedback: vec![],
            },
            "audio".to_owned(),
            "nexshare".to_owned(),
        ));
        Ok(Self {
            api: Arc::new(api),
            video,
            audio,
            room: None,
            ice_servers: Vec::new(),
            out: None,
            viewers: HashMap::new(),
            next_offer: 0,
            options: None,
            screen_size: None,
            encoder: None,
            capture: None,
            status: None,
            closed: false,
        })
    }

    fn send(&self, msg: Value) {
        if let Some(out) = &self.out {
            let _ = out.send(msg.to_string());
        }
    }

    fn stop_capture(&mut self) {
        if let Some(capture) = self.capture.take() {
            capture.video.abort(); // dropping the task kills FFmpeg (kill_on_drop)
            if let Some(audio) = capture.audio {
                audio.abort();
            }
        }
        for (id, viewer) in self.viewers.iter_mut() {
            if let Some(pc) = viewer.pc.take() {
                tokio::spawn(async move {
                    let _ = pc.close().await;
                });
            }
            viewer.connected = false;
            let _ = self.out.as_ref().map(|o| o.send(json!({ "type": "signal", "to": id, "data": { "stop": true } }).to_string()));
        }
    }

    fn close(&mut self) {
        self.closed = true;
        self.out = None; // drops the writer: the WebSocket closes
    }
}

/* -------------------------------------------------------------- capture */

static ENCODER: tokio::sync::OnceCell<ffmpeg::Encoder> = tokio::sync::OnceCell::const_new();

async fn probe_cached() -> Result<ffmpeg::Encoder, String> {
    ENCODER.get_or_try_init(ffmpeg::probe_encoder).await.copied()
}

fn session_video_options(session: &Session) -> ffmpeg::VideoOptions {
    let options = session.options.as_ref().expect("options set before capture");
    let (max_height, kbps) = options.profile();
    ffmpeg::VideoOptions {
        screen: options.screen,
        window: options.window,
        max_height,
        fps: options.fps(),
        kbps,
        encoder: session.encoder.expect("encoder probed"),
        webcam: options.webcam.clone(),
        // Final height (to size the webcam): the source's, capped by the chosen quality.
        out_height: session.screen_size.map_or(0, |(_, h)| h.min(max_height) & !1),
    }
}

/// Called with the `Inner` lock held: must not lock it again.
fn start_capture(inner: &Arc<Mutex<Inner>>, session: &mut Session) {
    let options = session.options.clone().expect("options set");
    let stats = Arc::new(Mutex::new(None));
    let video = spawn_video(inner, session, stats.clone());
    let (sources, sound) = resolve_audio(&options);
    let audio = spawn_audio_if_any(inner, session, sources.clone());
    session.capture = Some(Capture { video, audio, stats, sources, sound });
}

fn spawn_audio_if_any(inner: &Arc<Mutex<Inner>>, session: &Session, sources: ffmpeg::AudioSources) -> Option<JoinHandle<()>> {
    (sources.pc.on() || sources.mic.is_some()).then(|| spawn_audio(inner, session.audio.clone(), sources))
}

/// Turns the UI choice into concrete capture targets (the chosen window's
/// process) and a description for the stats line.
fn resolve_audio(options: &ShareOptions) -> (ffmpeg::AudioSources, String) {
    use ffmpeg::PcSound;
    #[cfg(windows)]
    let window_app = |w: u64| loopback::window_pid(w);
    #[cfg(not(windows))]
    let window_app = |_: u64| None::<u32>;

    let (pc, pc_label) = match options.pc_audio {
        PcAudio::None => (PcSound::Off, None),
        PcAudio::All => (PcSound::All, Some("som do PC")),
        PcAudio::App => match options.window.and_then(window_app) {
            Some(pid) => (PcSound::Only(pid), Some("som do aplicativo")),
            None => (PcSound::All, Some("som do PC")), // sharing a monitor: no single app
        },
        PcAudio::Window => match options.audio_window.and_then(window_app) {
            Some(pid) => (PcSound::Only(pid), Some("som do aplicativo")),
            None => (PcSound::All, Some("som do PC")), // window closed (or Linux)
        },
    };
    let label = match (pc_label, options.mic.is_some()) {
        (Some(pc), true) => format!("{pc} + microfone"),
        (Some(pc), false) => pc.to_string(),
        (None, true) => "microfone".to_string(),
        (None, false) => "sem som".to_string(),
    };
    (ffmpeg::AudioSources { pc, mic: options.mic.clone() }, label)
}

/// Called with the `Inner` lock held: must not lock it again.
fn spawn_video(inner: &Arc<Mutex<Inner>>, session: &Session, stats: Arc<Mutex<Option<Stats>>>) -> JoinHandle<()> {
    let o = session_video_options(session);
    let (width, height) = match session.screen_size {
        Some((w, h)) if h > o.max_height => ((w * o.max_height / h) & !1, o.max_height),
        Some((w, h)) => (w, h),
        None => (0, 0),
    };
    let frame = Duration::from_secs_f64(1.0 / o.fps as f64);
    let max_gap = Duration::from_secs(1);
    let encoder = o.encoder.label();
    let track = session.video.clone();
    let inner = inner.clone();
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<stream::AccessUnit>(8);
        let warn_inner = inner.clone();
        let capture = ffmpeg::run_video(o, tx, move |warning| {
            let mut guard = warn_inner.lock().unwrap();
            if let Some(session) = guard.session.as_mut() {
                session.status = Some(StatusInfo { kind: "warn", text: warning });
            }
            guard.emit();
        });
        let send = async {
            let mut window = (Instant::now(), 0u32, 0usize);
            let mut last: Option<Instant> = None;
            while let Some(unit) = rx.recv().await {
                // Window capture only delivers frames when the window changes, so each frame
                // lasts until the next one: measure it instead of assuming 1/fps.
                let now = Instant::now();
                let duration = last.map_or(frame, |t| now.duration_since(t).clamp(Duration::from_millis(1), max_gap));
                last = Some(now);
                window.1 += 1;
                window.2 += unit.data.len();
                let sample = Sample { data: unit.data.into(), duration, ..Default::default() };
                let _ = track.write_sample(&sample).await;
                let elapsed = window.0.elapsed().as_secs_f64();
                if elapsed >= 1.0 {
                    let guard = inner.lock().unwrap();
                    let sound = guard.session.as_ref().map_or_else(|| "sem som".to_string(), sound_label);
                    *stats.lock().unwrap() = Some(Stats {
                        width,
                        height,
                        fps: window.1 as f64 / elapsed,
                        kbps: window.2 as f64 * 8.0 / elapsed / 1000.0,
                        encoder,
                        sound,
                        gpu_priority: gpu_priority_label(),
                    });
                    guard.emit();
                    drop(guard);
                    window = (Instant::now(), 0, 0);
                }
            }
        };
        let (result, ()) = tokio::join!(capture, send);
        if let Err(err) = result {
            let mut guard = inner.lock().unwrap();
            if let Some(session) = guard.session.as_mut() {
                session.stop_capture();
                session.status = Some(StatusInfo { kind: "error", text: err });
            }
            guard.emit();
        }
    })
}

/// Native size of the chosen monitor or window, used for the stats line.
fn source_size(options: &ShareOptions) -> Option<(u32, u32)> {
    match options.window {
        Some(id) => screens::windows().ok()?.into_iter().find(|w| w.id == id).map(|w| (w.width, w.height)),
        None => screens::list().ok()?.into_iter().find(|s| s.index == options.screen).map(|s| (s.width, s.height)),
    }
}

fn sound_label(session: &Session) -> String {
    match &session.capture {
        Some(c) if c.audio.is_some() => c.sound.clone(),
        _ => "sem som".to_string(),
    }
}

fn spawn_audio(inner: &Arc<Mutex<Inner>>, track: Arc<TrackLocalStaticSample>, sources: ffmpeg::AudioSources) -> JoinHandle<()> {
    let inner = inner.clone();
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(50);
        let with_mic = sources.mic.is_some();
        let warn_inner = inner.clone();
        let capture = ffmpeg::run_audio(sources, tx, move |warning| {
            // Per-app capture unavailable: it's sending all PC sound now; say so.
            let mut guard = warn_inner.lock().unwrap();
            if let Some(session) = guard.session.as_mut() {
                if let Some(capture) = session.capture.as_mut() {
                    capture.sound = if with_mic { "som do PC + microfone".into() } else { "som do PC".into() };
                }
                session.status = Some(StatusInfo { kind: "warn", text: warning });
            }
            guard.emit();
        });
        let send = async {
            while let Some(packet) = rx.recv().await {
                let sample = Sample { data: packet.into(), duration: Duration::from_millis(20), ..Default::default() };
                let _ = track.write_sample(&sample).await;
            }
        };
        let (result, ()) = tokio::join!(capture, send);
        if let Err(err) = result {
            // Audio failing shouldn't stop the video: report it and carry on without sound.
            let mut guard = inner.lock().unwrap();
            if let Some(capture) = guard.session.as_mut().and_then(|s| s.capture.as_mut()) {
                capture.audio = None;
            }
            if let Some(session) = guard.session.as_mut() {
                session.status = Some(StatusInfo { kind: "warn", text: format!("Transmitindo sem som. {err}") });
            }
            guard.emit();
        }
    })
}

fn gpu_priority_label() -> Option<&'static str> {
    #[cfg(windows)]
    return ffmpeg::priority::label();
    #[cfg(not(windows))]
    None
}

/* ------------------------------------------------------------ signaling */

#[derive(Deserialize)]
struct IceServerJson {
    #[serde(default)]
    urls: UrlList,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum UrlList {
    One(String),
    Many(Vec<String>),
    #[default]
    None,
}

fn parse_ice_servers(value: &Value) -> Vec<RTCIceServer> {
    serde_json::from_value::<Vec<IceServerJson>>(value.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|s| RTCIceServer {
            urls: match s.urls {
                UrlList::One(u) => vec![u],
                UrlList::Many(u) => u,
                UrlList::None => vec![],
            },
            username: s.username,
            credential: s.credential,
            ..Default::default()
        })
        .collect()
}

fn spawn_signaling(inner: Arc<Mutex<Inner>>) {
    tokio::spawn(async move {
        loop {
            let (url, hello) = {
                let guard = inner.lock().unwrap();
                let Some(session) = guard.session.as_ref().filter(|s| !s.closed) else { return };
                let hello = match &session.room {
                    Some(room) => json!({ "type": "host", "code": room.code, "secret": room.secret }),
                    None => json!({ "type": "host" }),
                };
                (guard.server_url.clone(), hello)
            };
            let had_room = inner.lock().unwrap().session.as_ref().is_some_and(|s| s.room.is_some());
            match run_signaling(&inner, &url, hello).await {
                Ok(()) => {}
                Err(err) if !had_room => {
                    // Never got a room: give up and tell the user.
                    let mut guard = inner.lock().unwrap();
                    if let Some(mut session) = guard.session.take() {
                        session.stop_capture();
                        session.close();
                    }
                    guard.status = Some(StatusInfo { kind: "error", text: format!("Não foi possível conectar ao servidor: {err}") });
                    guard.emit();
                    return;
                }
                Err(_) => {}
            }
            {
                let mut guard = inner.lock().unwrap();
                match guard.session.as_mut() {
                    Some(session) if !session.closed => {
                        session.out = None;
                        session.status = Some(StatusInfo { kind: "warn", text: "Reconectando ao servidor…".into() });
                    }
                    _ => return,
                }
                guard.emit();
            }
            tokio::time::sleep(RECONNECT_DELAY).await;
        }
    });
}

async fn run_signaling(inner: &Arc<Mutex<Inner>>, url: &str, hello: Value) -> Result<(), String> {
    let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(|e| e.to_string())?;
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Text(hello.to_string().into())).await.map_err(|e| e.to_string())?;

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    if let Some(session) = inner.lock().unwrap().session.as_mut() {
        session.out = Some(tx);
    }
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    while let Some(message) = stream.next().await {
        let text = match message {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => continue,
        };
        let Ok(msg) = serde_json::from_str::<Value>(&text) else { continue };
        handle_server_message(inner, msg).await;
        if inner.lock().unwrap().session.as_ref().map_or(true, |s| s.closed) {
            break;
        }
    }
    writer.abort();
    Ok(())
}

async fn handle_server_message(inner: &Arc<Mutex<Inner>>, msg: Value) {
    let id = msg["id"].as_u64();
    match msg["type"].as_str().unwrap_or_default() {
        "welcome" => {
            let offers = {
                let mut guard = inner.lock().unwrap();
                let Some(session) = guard.session.as_mut() else { return };
                session.room = Some(Room {
                    code: msg["code"].as_str().unwrap_or_default().to_owned(),
                    secret: msg["secret"].as_str().unwrap_or_default().to_owned(),
                });
                session.ice_servers = parse_ice_servers(&msg["iceServers"]);
                session.status = None;
                // After a reconnect the video keeps flowing peer to peer: keep healthy
                // connections, drop viewers that left, (re)offer to the rest.
                let listed: HashMap<u64, String> = msg["viewers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| Some((v["id"].as_u64()?, v["name"].as_str().unwrap_or("Espectador").to_owned())))
                    .collect();
                session.viewers.retain(|id, _| listed.contains_key(id));
                for (id, name) in &listed {
                    session.viewers.entry(*id).or_insert(Viewer { name: name.clone(), pc: None, offer_id: 0, connected: false });
                }
                let live = session.capture.is_some();
                let offers: Vec<u64> =
                    if live { session.viewers.iter().filter(|(_, v)| !v.connected).map(|(id, _)| *id).collect() } else { vec![] };
                guard.emit();
                offers
            };
            for id in offers {
                spawn_offer(inner.clone(), id);
            }
        }
        "viewer-joined" => {
            let Some(id) = id else { return };
            let live = {
                let mut guard = inner.lock().unwrap();
                let Some(session) = guard.session.as_mut() else { return };
                let name = msg["name"].as_str().unwrap_or("Espectador").to_owned();
                session.viewers.insert(id, Viewer { name, pc: None, offer_id: 0, connected: false });
                let live = session.capture.is_some();
                guard.emit();
                live
            };
            if live {
                spawn_offer(inner.clone(), id);
            }
        }
        "viewer-left" => {
            let Some(id) = id else { return };
            let mut guard = inner.lock().unwrap();
            if let Some(viewer) = guard.session.as_mut().and_then(|s| s.viewers.remove(&id)) {
                if let Some(pc) = viewer.pc {
                    tokio::spawn(async move {
                        let _ = pc.close().await;
                    });
                }
            }
            guard.emit();
        }
        "signal" => {
            let Some(from) = msg["from"].as_u64() else { return };
            let data = &msg["data"];
            let pc = {
                let guard = inner.lock().unwrap();
                let Some(viewer) = guard.session.as_ref().and_then(|s| s.viewers.get(&from)) else { return };
                // Replies to an offer we already replaced are ignored.
                if data["offerId"].as_u64() != Some(viewer.offer_id) {
                    return;
                }
                viewer.pc.clone()
            };
            let Some(pc) = pc else { return };
            if data["description"]["type"] == "answer" {
                if let Some(sdp) = data["description"]["sdp"].as_str() {
                    if let Ok(answer) = RTCSessionDescription::answer(sdp.to_owned()) {
                        if let Err(err) = pc.set_remote_description(answer).await {
                            eprintln!("[nexshare] answer inválida: {err}");
                        }
                    }
                }
            } else if !data["candidate"].is_null() {
                if let Ok(candidate) = serde_json::from_value::<RTCIceCandidateInit>(data["candidate"].clone()) {
                    let _ = pc.add_ice_candidate(candidate).await;
                }
            }
        }
        "host-offline" => {}
        "ended" => {
            let mut guard = inner.lock().unwrap();
            if let Some(mut session) = guard.session.take() {
                session.stop_capture();
                session.close();
            }
            let reason = msg["reason"].as_str().unwrap_or("A transmissão terminou.").to_owned();
            guard.status = Some(StatusInfo { kind: "error", text: reason });
            guard.emit();
        }
        _ => {}
    }
}

/* ---------------------------------------------------------------- peers */

fn spawn_offer(inner: Arc<Mutex<Inner>>, id: u64) {
    tokio::spawn(async move {
        if let Err(err) = offer(&inner, id).await {
            eprintln!("[nexshare] não consegui conectar ao espectador {id}: {err}");
        }
    });
}

async fn offer(inner: &Arc<Mutex<Inner>>, id: u64) -> Result<(), String> {
    let (api, config, video, audio, with_audio, offer_id, old) = {
        let mut guard = inner.lock().unwrap();
        let Some(session) = guard.session.as_mut() else { return Ok(()) };
        if session.capture.is_none() {
            return Ok(());
        }
        session.next_offer += 1;
        let offer_id = session.next_offer;
        let with_audio = session.capture.as_ref().is_some_and(|c| c.audio.is_some());
        let config = RTCConfiguration { ice_servers: session.ice_servers.clone(), ..Default::default() };
        let Some(viewer) = session.viewers.get_mut(&id) else { return Ok(()) };
        viewer.offer_id = offer_id;
        viewer.connected = false;
        let old = viewer.pc.take();
        (session.api.clone(), config, session.video.clone(), session.audio.clone(), with_audio, offer_id, old)
    };
    if let Some(old) = old {
        let _ = old.close().await;
    }

    let pc = Arc::new(api.new_peer_connection(config).await.map_err(|e| e.to_string())?);
    let mut tracks: Vec<Arc<dyn TrackLocal + Send + Sync>> = vec![video];
    if with_audio {
        tracks.push(audio);
    }
    for track in tracks {
        let sender = pc.add_track(track).await.map_err(|e| e.to_string())?;
        // Reading RTCP drives the interceptors (NACK retransmissions, receiver reports).
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while sender.read(&mut buf).await.is_ok() {}
        });
    }

    let signal_inner = inner.clone();
    pc.on_ice_candidate(Box::new(move |candidate: Option<RTCIceCandidate>| {
        let inner = signal_inner.clone();
        Box::pin(async move {
            let Some(candidate) = candidate else { return };
            let Ok(init) = candidate.to_json() else { return };
            if let Some(session) = inner.lock().unwrap().session.as_ref() {
                session.send(json!({ "type": "signal", "to": id, "data": { "candidate": init, "offerId": offer_id } }));
            }
        })
    }));

    let state_inner = inner.clone();
    pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
        let inner = state_inner.clone();
        Box::pin(async move {
            let mut guard = inner.lock().unwrap();
            if let Some(viewer) = guard.session.as_mut().and_then(|s| s.viewers.get_mut(&id)) {
                if viewer.offer_id == offer_id {
                    viewer.connected = state == RTCPeerConnectionState::Connected;
                }
            }
            guard.emit();
        })
    }));

    let offer = pc.create_offer(None).await.map_err(|e| e.to_string())?;
    pc.set_local_description(offer).await.map_err(|e| e.to_string())?;
    let local = pc.local_description().await.ok_or("sem descrição local")?;

    let current = {
        let mut guard = inner.lock().unwrap();
        let viewer = guard.session.as_mut().and_then(|s| s.viewers.get_mut(&id)).filter(|v| v.offer_id == offer_id);
        let current = viewer.map(|viewer| viewer.pc = Some(pc.clone())).is_some();
        if current {
            if let Some(session) = guard.session.as_ref() {
                session.send(json!({
                    "type": "signal",
                    "to": id,
                    "data": { "description": { "type": "offer", "sdp": local.sdp }, "offerId": offer_id },
                }));
            }
            guard.emit();
        }
        current
    };
    if !current {
        // Viewer left or a newer offer replaced this one while we were negotiating.
        let _ = pc.close().await;
    }
    Ok(())
}
