//! FFmpeg processes: screen capture + hardware H.264 encoding, and system audio to Opus.
//!
//! Windows uses the bundled ffmpeg.exe (next to the app's exe); Linux uses the system ffmpeg.
//! `NEXSHARE_FFMPEG` overrides the path (handy for tests).

use std::path::PathBuf;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::stream::{AccessUnit, H264Splitter, OggOpusReader};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // each platform probes only some of these
pub enum Encoder {
    Nvenc,
    Amf,
    Qsv,
    MediaFoundation,
    X264,
}

impl Encoder {
    pub fn label(self) -> &'static str {
        match self {
            Encoder::Nvenc => "NVIDIA NVENC",
            Encoder::Amf => "AMD AMF",
            Encoder::Qsv => "Intel QuickSync",
            Encoder::MediaFoundation => "Windows Media Foundation",
            Encoder::X264 => "x264 (CPU)",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Amf => "h264_amf",
            Encoder::Qsv => "h264_qsv",
            Encoder::MediaFoundation => "h264_mf",
            Encoder::X264 => "libx264",
        }
    }

    /// NVENC and AMF read the GPU textures from the Desktop Duplication capture directly.
    fn accepts_gpu_frames(self) -> bool {
        matches!(self, Encoder::Nvenc | Encoder::Amf)
    }

    /// Low-latency constant bitrate, no B-frames, one keyframe per second, constrained
    /// baseline profile (the only one Firefox's WebRTC decoder supports).
    fn args(self, kbps: u32, fps: u32) -> Vec<String> {
        let b = format!("{kbps}k");
        let buf = format!("{}k", kbps / 2);
        let g = fps.to_string();
        let mut args: Vec<String> = vec!["-c:v".into(), self.name().into()];
        let extra: &[&str] = match self {
            Encoder::Nvenc => &["-preset", "p4", "-tune", "ll", "-rc", "cbr", "-zerolatency", "1", "-profile:v", "baseline"],
            Encoder::Amf => &["-usage", "ultralowlatency", "-quality", "speed", "-rc", "cbr", "-profile:v", "constrained_baseline"],
            Encoder::Qsv => &["-preset", "veryfast", "-look_ahead", "0", "-profile:v", "baseline"],
            Encoder::MediaFoundation => &["-rate_control", "cbr", "-scenario", "display_remoting", "-profile:v", "baseline"],
            Encoder::X264 => &["-preset", "veryfast", "-tune", "zerolatency", "-profile:v", "baseline"],
        };
        args.extend(extra.iter().map(|s| s.to_string()));
        args.extend(["-b:v", &b, "-maxrate", &b, "-bufsize", &buf, "-bf", "0", "-g", &g].map(String::from));
        args
    }
}

#[cfg(windows)]
const CANDIDATES: &[Encoder] = &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv, Encoder::MediaFoundation];
#[cfg(not(windows))]
const CANDIDATES: &[Encoder] = &[Encoder::Nvenc, Encoder::X264];

pub fn ffmpeg_path() -> PathBuf {
    if let Some(path) = std::env::var_os("NEXSHARE_FFMPEG") {
        return path.into();
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) {
        return dir.join("ffmpeg.exe");
    }
    "ffmpeg".into()
}

fn command() -> Command {
    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(["-hide_banner", "-nostats", "-loglevel", "error"]).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// First encoder that can actually encode on this machine (drivers present, GPU supported).
pub async fn probe_encoder() -> Result<Encoder, String> {
    let mut errors = Vec::new();
    for &enc in CANDIDATES {
        let mut cmd = command();
        cmd.args(["-f", "lavfi", "-i", "color=c=black:s=1280x720:r=30", "-frames:v", "5", "-vf", "format=nv12"])
            .args(enc.args(2500, 30))
            .args(["-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match cmd.output().await {
            Ok(out) if out.status.success() => return Ok(enc),
            Ok(out) => errors.push(format!("{}: {}", enc.name(), last_line(&out.stderr))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("FFmpeg não encontrado ({}).", ffmpeg_path().display()))
            }
            Err(err) => errors.push(format!("{}: {err}", enc.name())),
        }
    }
    Err(format!("Nenhum codificador H.264 funcionou: {}", errors.join("; ")))
}

fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("falhou").trim().to_string()
}

pub struct VideoOptions {
    pub screen: u32,
    /// Capture this window (HWND) instead of the screen (Windows only).
    pub window: Option<u64>,
    pub max_height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub encoder: Encoder,
    /// Webcam picture-in-picture over the screen, Twitch-style.
    pub webcam: Option<Webcam>,
    /// Expected output height (to size the webcam); 0 when unknown.
    pub out_height: u32,
}

#[derive(serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Webcam {
    /// Device id from `webcams()`.
    pub device: String,
    #[serde(default)]
    pub position: CamPosition,
    #[serde(default)]
    pub shape: CamShape,
    #[serde(default)]
    pub size: CamSize,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CamPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CamShape {
    Square,
    #[default]
    Rounded,
    Circle,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CamSize {
    Small,
    #[default]
    Medium,
    Large,
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct WebcamDevice {
    pub id: String,
    pub name: String,
}

impl Webcam {
    /// Filter chain for the camera input: square crop, mask, sized relative to the output.
    fn chain(&self, input: usize, out_height: u32) -> (String, String) {
        let fraction = match self.size {
            CamSize::Small => 0.18,
            CamSize::Medium => 0.25,
            CamSize::Large => 0.33,
        };
        let side = ((out_height as f64 * fraction) as u32).max(64) & !1;
        let margin = ((out_height as f64 * 0.025) as u32).max(8);
        // Alpha masks with a 1 px soft edge. RGBA keeps the mask exact (YUV chroma is subsampled).
        let mask = match self.shape {
            CamShape::Square => None,
            CamShape::Circle => Some("255*clip(W/2-hypot(X-W/2+0.5\\,Y-H/2+0.5)+0.5\\,0\\,1)".to_string()),
            CamShape::Rounded => {
                let r = side as f64 * 0.18;
                Some(format!(
                    "255*clip({r}-hypot(max(0\\,abs(X-W/2+0.5)-(W/2-{r}))\\,max(0\\,abs(Y-H/2+0.5)-(H/2-{r})))+0.5\\,0\\,1)"
                ))
            }
        };
        let masked = match mask {
            Some(a) => format!(",format=rgba,geq=r='r(X\\,Y)':g='g(X\\,Y)':b='b(X\\,Y)':a='{a}'"),
            None => String::new(),
        };
        let cam = format!(
            "[{input}:v]scale={side}:{side}:force_original_aspect_ratio=increase,crop={side}:{side}{masked},{TIMESTAMPS}[cam]"
        );
        let (x, y) = match self.position {
            CamPosition::TopLeft => (format!("{margin}"), format!("{margin}")),
            CamPosition::TopRight => (format!("main_w-overlay_w-{margin}"), format!("{margin}")),
            CamPosition::BottomLeft => (format!("{margin}"), format!("main_h-overlay_h-{margin}")),
            CamPosition::BottomRight => (format!("main_w-overlay_w-{margin}"), format!("main_h-overlay_h-{margin}")),
        };
        let overlay = format!("[bg][cam]overlay=x={x}:y={y}:format=yuv420:eof_action=repeat");
        (cam, overlay)
    }

    fn input_args(&self) -> Vec<String> {
        if test_source() {
            return ["-re", "-f", "lavfi", "-i", "testsrc=size=640x480:rate=30"].map(String::from).to_vec();
        }
        let mut args: Vec<String> = ["-thread_queue_size", "64"].map(String::from).to_vec();
        if cfg!(windows) {
            args.extend(["-f", "dshow", "-rtbufsize", "128M", "-i"].map(String::from));
            args.push(format!("video={}", self.device));
        } else {
            args.extend(["-f", "v4l2", "-i"].map(String::from));
            args.push(self.device.clone());
        }
        args
    }
}

/// Both branches get wall-clock timestamps so the overlay pairs frames by arrival time even
/// when the camera starts a second after the screen capture.
const TIMESTAMPS: &str = "setpts=(RTCTIME-RTCSTART)/(TB*1000000)";

/// Cameras: DirectShow devices on Windows (listed by FFmpeg), V4L2 on Linux.
pub async fn webcams() -> Result<Vec<WebcamDevice>, String> {
    if test_source() {
        return Ok(vec![WebcamDevice { id: "test".into(), name: "Câmera de teste".into() }]);
    }
    if cfg!(windows) {
        let out = command()
            .args(["-loglevel", "info", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| format!("Não foi possível listar as câmeras: {e}"))?;
        Ok(parse_dshow_cameras(&String::from_utf8_lossy(&out.stderr)))
    } else {
        Ok(v4l2_cameras())
    }
}

/// `"Name" (video)` lines followed by `Alternative name "@device_pnp_…"` (a unique id
/// that survives two cameras with the same name).
fn parse_dshow_cameras(log: &str) -> Vec<WebcamDevice> {
    let quoted = |line: &str| {
        let start = line.find('"')? + 1;
        let end = line.rfind('"')?;
        (end > start).then(|| line[start..end].to_string())
    };
    let mut cams: Vec<WebcamDevice> = Vec::new();
    for line in log.lines() {
        if line.contains("Alternative name") {
            if let (Some(last), Some(alt)) = (cams.last_mut(), quoted(line)) {
                if last.id == last.name {
                    last.id = alt;
                }
            }
        } else if line.trim_end().ends_with("(video)") {
            if let Some(name) = quoted(line) {
                cams.push(WebcamDevice { id: name.clone(), name });
            }
        }
    }
    cams
}

fn v4l2_cameras() -> Vec<WebcamDevice> {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else { return Vec::new() };
    let mut cams: Vec<WebcamDevice> = entries
        .flatten()
        .filter(|e| std::fs::read_to_string(e.path().join("index")).is_ok_and(|i| i.trim() == "0"))
        .map(|e| {
            let node = e.file_name().to_string_lossy().to_string();
            let name = std::fs::read_to_string(e.path().join("name")).unwrap_or_else(|_| node.clone());
            WebcamDevice { id: format!("/dev/{node}"), name: name.trim().to_string() }
        })
        .collect();
    cams.sort_by(|a, b| a.id.cmp(&b.id));
    cams
}

/// `NEXSHARE_TEST_SOURCE=1` replaces the screen and sound with FFmpeg's test pattern and tone.
fn test_source() -> bool {
    std::env::var("NEXSHARE_TEST_SOURCE").is_ok_and(|v| v == "1")
}

/// `gpu`: keep frames on the GPU end to end (Windows + NVENC/AMF): Desktop Duplication →
/// D3D11 scaler/converter → encoder. Without it, frames are copied to system memory and
/// scaled on the CPU, which stalls when a game keeps the GPU busy. The webcam overlay runs on
/// the CPU, so it always uses the CPU path.
fn video_command(o: &VideoOptions, gpu: bool) -> Command {
    let mut cmd = command();
    // Even height: NV12/H.264 need even dimensions (windows can have any size).
    let height = format!("trunc(min(ih\\,{})/2)*2", o.max_height);
    let scale = format!("scale=-2:{height}");

    // The screen either comes from an input (#0) or from a capture filter inside the graph.
    let screen = if test_source() {
        cmd.args(["-re", "-f", "lavfi", "-i", &format!("testsrc2=size=1920x1080:rate={}", o.fps)]);
        "[0:v]".to_string()
    } else if cfg!(windows) {
        match o.window {
            // Windows Graphics Capture of one window: works while it's covered, follows resizes.
            Some(hwnd) => format!(
                "gfxcapture=hwnd={hwnd}:max_framerate={}:capture_cursor=1:display_border=0:resize_mode=scale_aspect,",
                o.fps
            ),
            None => format!("ddagrab=output_idx={}:framerate={}:draw_mouse=1,", o.screen, o.fps),
        }
    } else {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        let _ = (o.screen, o.window); // x11grab captures the whole X screen
        cmd.args(["-f", "x11grab", "-framerate", &o.fps.to_string(), "-draw_mouse", "1", "-i", &display]);
        "[0:v]".to_string()
    };
    let screen_inputs = if screen.starts_with('[') { 1 } else { 0 };
    let download = if cfg!(windows) && !test_source() { "hwdownload,format=bgra," } else { "" };

    let graph = match &o.webcam {
        Some(cam) => {
            cmd.args(cam.input_args());
            let out_height = if o.out_height > 0 { o.out_height } else { o.max_height };
            let (cam_chain, overlay) = cam.chain(screen_inputs, out_height);
            format!("{screen}{download}{scale},{TIMESTAMPS}[bg];{cam_chain};{overlay},format=nv12")
        }
        None if gpu => format!("{screen}scale_d3d11=width=-2:height={height}:format=nv12"),
        None => format!("{screen}{download}{scale},format=nv12"),
    };
    cmd.args(["-filter_complex", &graph]);
    cmd.args(o.encoder.args(o.kbps, o.fps))
        .args(["-an", "-bsf:v", "h264_metadata=aud=insert", "-f", "h264", "-flush_packets", "1", "pipe:1"]);
    cmd
}

/// Which part of the PC's sound to capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PcSound {
    #[default]
    Off,
    /// Everything played on the default output.
    All,
    /// Only this process and its children (e.g. the shared game).
    Only(u32),
}

impl PcSound {
    pub fn on(self) -> bool {
        self != PcSound::Off
    }
}

/// What goes into the audio track.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioSources {
    pub pc: PcSound,
    /// Microphone id (Windows: WASAPI endpoint id; Linux: PulseAudio/PipeWire source name).
    pub mic: Option<String>,
}

/// Windows mixes in the app (see `loopback`) and pipes one stream in; Linux lets FFmpeg read
/// and mix the PulseAudio sources.
fn audio_command(sources: &AudioSources) -> Command {
    let mut cmd = command();
    let mut inputs = 0;
    if test_source() {
        for (on, freq) in [(sources.pc.on(), 440), (sources.mic.is_some(), 880)] {
            if on {
                cmd.args(["-re", "-f", "lavfi", "-i", &format!("sine=frequency={freq}:sample_rate=48000")]);
                inputs += 1;
            }
        }
    } else if cfg!(windows) {
        cmd.args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"]);
        inputs = 1;
    } else {
        if sources.pc.on() {
            // Linux can't separate apps here: any PC-sound mode captures everything.
            cmd.args(["-f", "pulse", "-i", "@DEFAULT_MONITOR@"]);
            inputs += 1;
        }
        if let Some(mic) = &sources.mic {
            cmd.args(["-f", "pulse", "-i", mic]);
            inputs += 1;
        }
    }
    if inputs > 1 {
        cmd.args(["-filter_complex", &format!("amix=inputs={inputs}:duration=longest:normalize=0")]);
    }
    cmd.args([
        "-vn", "-ac", "2", "-ar", "48000", "-c:a", "libopus", "-b:a", "128k", "-application", "lowdelay",
        "-frame_duration", "20", "-page_duration", "20000", "-flush_packets", "1", "-f", "ogg", "pipe:1",
    ]);
    cmd
}

/// Linux microphones: PulseAudio/PipeWire sources, minus the output monitors.
#[cfg(not(windows))]
pub fn microphones() -> Result<Vec<crate::Microphone>, String> {
    let out = std::process::Command::new("pactl")
        .args(["list", "short", "sources"])
        .output()
        .map_err(|_| "Não encontrei o pactl (PulseAudio/PipeWire) para listar microfones.".to_string())?;
    let default = std::process::Command::new("pactl")
        .arg("get-default-source")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split('\t').nth(1))
        .filter(|name| !name.ends_with(".monitor"))
        .map(|name| crate::Microphone { id: name.to_string(), name: name.to_string(), default: name == default })
        .collect())
}

/// Spawns with stdout piped; stderr goes to a background reader that keeps the last line.
fn spawn(mut cmd: Command, stdin: Stdio) -> Result<(Child, tokio::task::JoinHandle<String>), String> {
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Não foi possível iniciar o FFmpeg: {err}"))?;
    let stderr = child.stderr.take().expect("stderr piped");
    let errors = tokio::spawn(async move {
        let mut last = String::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                eprintln!("[ffmpeg] {line}");
                last = line;
            }
        }
        last
    });
    Ok((child, errors))
}

/// Runs the capture until FFmpeg exits (or the future is dropped, which kills it).
/// If the all-GPU pipeline fails before producing a frame (old driver, missing D3D11 video
/// processor), retries once with the CPU pipeline.
/// A webcam that fails to open (busy in another app, unplugged) doesn't stop the share: the
/// capture restarts without it and `on_warning` says why.
pub async fn run_video(mut o: VideoOptions, tx: mpsc::Sender<AccessUnit>, on_warning: impl FnOnce(String)) -> Result<(), String> {
    let gpu = cfg!(windows) && !test_source() && o.encoder.accepts_gpu_frames() && o.webcam.is_none();
    let result = match run_video_once(&o, &tx, gpu).await {
        Err(Failure { frames: 0, message }) if gpu => {
            eprintln!("[nexshare] pipeline na GPU falhou ({message}); usando a CPU");
            run_video_once(&o, &tx, false).await
        }
        result => result,
    };
    match result {
        Err(Failure { frames: 0, message }) if o.webcam.is_some() => {
            eprintln!("[nexshare] webcam falhou ({message}); transmitindo sem ela");
            on_warning("Não foi possível abrir a webcam (está em uso por outro programa?). Transmitindo sem ela.".into());
            o.webcam = None;
            let gpu = cfg!(windows) && !test_source() && o.encoder.accepts_gpu_frames();
            match run_video_once(&o, &tx, gpu).await {
                Err(Failure { frames: 0, .. }) if gpu => run_video_once(&o, &tx, false).await,
                result => result,
            }
            .map_err(|f| f.message)
        }
        result => result.map_err(|f| f.message),
    }
}

struct Failure {
    frames: u64,
    message: String,
}

async fn run_video_once(o: &VideoOptions, tx: &mpsc::Sender<AccessUnit>, gpu: bool) -> Result<(), Failure> {
    let fail = |frames, message| Failure { frames, message };
    let (mut child, errors) = spawn(video_command(o, gpu), Stdio::null()).map_err(|m| fail(0, m))?;
    #[cfg(windows)]
    priority::boost(&child);
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut splitter = H264Splitter::default();
    let mut buf = vec![0u8; 256 * 1024];
    let mut frames = 0u64;
    loop {
        match stdout.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for unit in splitter.push(&buf[..n]) {
                    frames += 1;
                    if tx.send(unit).await.is_err() {
                        return Ok(()); // receiver gone: stopping on purpose
                    }
                }
            }
        }
    }
    let status = child.wait().await.map_err(|e| fail(frames, e.to_string()))?;
    let last = errors.await.unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let reason = if last.is_empty() { status.to_string() } else { last };
        Err(fail(frames, format!("A captura de vídeo parou: {reason}")))
    }
}

/// `on_warning` reports a non-fatal downgrade (e.g. per-app audio unsupported → all sound).
pub async fn run_audio(
    sources: AudioSources,
    tx: mpsc::Sender<Vec<u8>>,
    on_warning: impl FnOnce(String),
) -> Result<(), String> {
    let use_wasapi = cfg!(windows) && !test_source();
    let stdin = if use_wasapi { Stdio::piped() } else { Stdio::null() };
    let (mut child, errors) = spawn(audio_command(&sources), stdin)?;

    #[cfg(windows)]
    let _feeder = match child.stdin.take() {
        Some(stdin) => {
            let feeder = crate::loopback::feed(stdin, sources.pc, sources.mic.clone())?;
            if let Some(warning) = feeder.warning.clone() {
                on_warning(warning);
            }
            Some(feeder)
        }
        None => None,
    };
    #[cfg(not(windows))]
    let _ = on_warning;

    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut reader = OggOpusReader::default();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match stdout.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for packet in reader.push(&buf[..n]) {
                    if tx.send(packet).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let last = errors.await.unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(format!("A captura de áudio parou: {}", if last.is_empty() { status.to_string() } else { last }))
    }
}

/// Like OBS and Sunshine: ask Windows to schedule the capture/encode process ahead of the
/// game on the GPU (and CPU). "High", not "realtime": realtime is known to freeze NVIDIA drivers.
#[cfg(windows)]
pub mod priority {
    use std::sync::atomic::{AtomicU8, Ordering};

    use tokio::process::Child;
    use windows::core::{s, w};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::{SetPriorityClass, HIGH_PRIORITY_CLASS};

    const D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH: i32 = 4;
    static GPU: AtomicU8 = AtomicU8::new(0); // 0 unknown, 1 normal, 2 high

    pub fn boost(child: &Child) {
        let Some(raw) = child.raw_handle() else { return };
        let handle = HANDLE(raw as _);
        unsafe {
            let _ = SetPriorityClass(handle, HIGH_PRIORITY_CLASS);
        }
        let ok = unsafe {
            LoadLibraryW(w!("gdi32.dll")).ok().and_then(|gdi| GetProcAddress(gdi, s!("D3DKMTSetProcessSchedulingPriorityClass"))).is_some_and(|f| {
                let set: unsafe extern "system" fn(HANDLE, i32) -> i32 = std::mem::transmute(f);
                set(handle, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH) == 0 // STATUS_SUCCESS
            })
        };
        if !ok {
            eprintln!("[nexshare] não foi possível subir a prioridade de GPU da captura");
        }
        GPU.store(if ok { 2 } else { 1 }, Ordering::Relaxed);
    }

    pub fn label() -> Option<&'static str> {
        match GPU.load(Ordering::Relaxed) {
            2 => Some("GPU: prioridade alta"),
            1 => Some("GPU: prioridade normal"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dshow_camera_list() {
        let log = r#"[dshow @ 0000] "Integrated Camera" (video)
[dshow @ 0000]   Alternative name "@device_pnp_\\?\usb#vid_04f2&pid_b6dd#a"
[dshow @ 0000] "Microfone (Realtek)" (audio)
[dshow @ 0000]   Alternative name "@device_cm_{33D9A762}\wave_{abc}"
[dshow @ 0000] "OBS Virtual Camera" (video)
"#;
        let cams = parse_dshow_cameras(log);
        assert_eq!(cams.len(), 2);
        assert_eq!(cams[0].name, "Integrated Camera");
        assert!(cams[0].id.starts_with("@device_pnp_"));
        assert_eq!(cams[1].id, "OBS Virtual Camera"); // no alternative name: falls back to the name
    }
}
