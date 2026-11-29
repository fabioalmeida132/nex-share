//! Windows audio capture with WASAPI: the PC's sound ("what you hear", loopback of the default
//! output) and/or a chosen microphone, mixed into 48 kHz stereo f32 PCM for FFmpeg's stdin.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use wasapi::{initialize_mta, AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, WaveFormat};

use crate::ffmpeg::PcSound;
use crate::mixer::{self, SourceQueue};
use crate::Microphone;

const TICK: Duration = Duration::from_millis(20);
/// Let the capture queues fill a little before the first tick.
const PREFILL: Duration = Duration::from_millis(40);
const WAIT_MS: u32 = 100;
/// Per-process loopback can't report a device period; any reasonable buffer works.
const PROCESS_LOOPBACK_BUFFER_HNS: i64 = 200_000;
const DISCORD_EXES: &[&str] = &["discord.exe", "discordptb.exe", "discordcanary.exe"];

/// The top Discord process (its children render the call audio), if Discord is running.
pub fn discord_pid() -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    let mut procs: Vec<(u32, u32, String)> = Vec::new(); // (pid, parent, exe)
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            procs.push((entry.th32ProcessID, entry.th32ParentProcessID, exe));
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    let is_discord = |exe: &str| DISCORD_EXES.contains(&exe);
    procs
        .iter()
        .filter(|(_, _, exe)| is_discord(exe))
        .find(|(_, parent, _)| !procs.iter().any(|(pid, _, exe)| pid == parent && is_discord(exe)))
        .map(|(pid, _, _)| *pid)
}

/// Process that owns a window (for "only the shared app's sound").
pub fn window_pid(hwnd: u64) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as usize as *mut _), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Active microphones (and other capture devices, e.g. line-in).
pub fn microphones() -> Result<Vec<Microphone>, String> {
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let enumerator = DeviceEnumerator::new().map_err(err)?;
    let default_id = enumerator.get_default_device(Direction::Capture).and_then(|d| d.get_id()).ok();
    let devices = enumerator.get_device_collection(Direction::Capture).map_err(err)?;
    let count = devices.get_nbr_devices().map_err(err)?;
    let mut mics = Vec::new();
    for i in 0..count {
        let Ok(device) = devices.get_device_at_index(i) else { continue };
        let (Ok(id), Ok(name)) = (device.get_id(), device.get_friendlyname()) else { continue };
        mics.push(Microphone { default: default_id.as_deref() == Some(id.as_str()), id, name });
    }
    Ok(mics)
}

/// Stops the capture threads and the writer when dropped.
pub struct Feeder {
    stop: Arc<AtomicBool>,
    writer: tokio::task::JoinHandle<()>,
    /// Set when per-app capture wasn't available and all PC sound is used instead.
    pub warning: Option<String>,
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.writer.abort();
    }
}

#[derive(Clone)]
enum Source {
    Pc(PcSound),
    Microphone(String),
}

impl Source {
    fn label(&self) -> &'static str {
        match self {
            Source::Pc(_) => "o som do PC",
            Source::Microphone(_) => "o microfone",
        }
    }
}

/// Starts a capture thread for `source`; returns its queue once the device is open.
fn start_source(source: &Source, stop: &Arc<AtomicBool>) -> Result<SourceQueue, String> {
    let queue: SourceQueue = Arc::new(Mutex::new(VecDeque::new()));
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(), String>>();
    let (thread_stop, thread_queue, thread_source) = (stop.clone(), queue.clone(), source.clone());
    std::thread::Builder::new()
        .name("telashare-audio".into())
        .spawn(move || {
            if let Err(err) = capture(&thread_source, &thread_stop, &thread_queue, &ready_tx) {
                let _ = ready_tx.send(Err(err.clone()));
                eprintln!("[telashare] captura de áudio: {err}");
            }
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(queue),
        Ok(Err(err)) => Err(format!("Não foi possível capturar {}: {err}", source.label())),
        Err(_) => Err(format!("{} não respondeu.", source.label())),
    }
}

pub fn feed(mut stdin: ChildStdin, pc: PcSound, mic: Option<String>) -> Result<Feeder, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let fail = |err: String| {
        stop.store(true, Ordering::Relaxed);
        err
    };
    let mut queues = Vec::new();
    let mut warning = None;
    if pc.on() {
        let queue = match start_source(&Source::Pc(pc), &stop) {
            Ok(queue) => queue,
            // Per-app loopback needs Windows 10 2004+/11: fall back to all PC sound.
            Err(err) if matches!(pc, PcSound::Except(_) | PcSound::Only(_)) => {
                eprintln!("[telashare] áudio por aplicativo indisponível: {err}");
                warning = Some("Este Windows não separa o som por aplicativo: transmitindo todo o som do PC.".into());
                start_source(&Source::Pc(PcSound::All), &stop).map_err(&fail)?
            }
            Err(err) => return Err(fail(err)),
        };
        queues.push(queue);
    }
    if let Some(id) = mic {
        queues.push(start_source(&Source::Microphone(id), &stop).map_err(&fail)?);
    }

    // Mixer clock: one 20 ms chunk per tick, scheduled against a fixed start so it doesn't drift.
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let mixer_stop = stop.clone();
    std::thread::Builder::new()
        .name("telashare-mixer".into())
        .spawn(move || {
            let start = Instant::now() + PREFILL;
            let mut tick = 0u32;
            while !mixer_stop.load(Ordering::Relaxed) {
                let due = start + TICK * tick;
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                tick += 1;
                let chunk = mixer::to_bytes(&mixer::mix_chunk(&queues));
                if tx.blocking_send(chunk).is_err() {
                    return;
                }
            }
        })
        .map_err(|e| e.to_string())?;

    let writer = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if stdin.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    Ok(Feeder { stop, writer, warning })
}

/// Opens the audio client for a source; returns it with the buffer duration to request.
fn open(source: &Source) -> Result<(AudioClient, i64), WasapiError> {
    let device_client = |device: wasapi::Device| -> Result<(AudioClient, i64), WasapiError> {
        let client = device.get_iaudioclient()?;
        let (_, min_period) = client.get_device_period()?;
        Ok((client, min_period))
    };
    let enumerator = DeviceEnumerator::new()?;
    match source {
        Source::Pc(PcSound::Except(pid)) => {
            Ok((AudioClient::new_application_loopback_client(*pid, false)?, PROCESS_LOOPBACK_BUFFER_HNS))
        }
        Source::Pc(PcSound::Only(pid)) => {
            Ok((AudioClient::new_application_loopback_client(*pid, true)?, PROCESS_LOOPBACK_BUFFER_HNS))
        }
        // Capture direction on the render device = loopback of everything it plays.
        Source::Pc(_) => device_client(enumerator.get_default_device(Direction::Render)?),
        Source::Microphone(id) => device_client(enumerator.get_device(id)?),
    }
}

fn capture(source: &Source, stop: &AtomicBool, queue: &SourceQueue, ready: &std_mpsc::Sender<Result<(), String>>) -> Result<(), String> {
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let (mut client, buffer_hns) = open(source).map_err(err)?;
    // The audio engine converts whatever the device uses (mono mic, 44.1 kHz…) to this.
    let format = WaveFormat::new(32, 32, SampleType::Float, mixer::SAMPLE_RATE, mixer::CHANNELS, None);
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: buffer_hns };
    client.initialize_client(&format, Direction::Capture, mode, None).map_err(err)?;
    let event = client.set_get_eventhandle().map_err(err)?;
    let capture = client.get_audiocaptureclient().map_err(err)?;
    client.start_stream().map_err(err)?;
    let _ = ready.send(Ok(()));

    let mut bytes: VecDeque<u8> = VecDeque::new();
    while !stop.load(Ordering::Relaxed) {
        match event.wait_for_event(WAIT_MS) {
            Ok(()) => {
                while let Some(frames) = capture.get_next_packet_size().map_err(err)? {
                    if frames == 0 {
                        break;
                    }
                    capture.read_from_device_to_deque(&mut bytes).map_err(err)?;
                }
                let whole = bytes.len() / 4 * 4;
                let samples: Vec<f32> = bytes
                    .drain(..whole)
                    .collect::<Vec<u8>>()
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect();
                mixer::push(queue, samples);
            }
            // Loopback sends nothing while nothing plays; the mixer pads with silence.
            Err(WasapiError::EventTimeout) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let _ = client.stop_stream();
    Ok(())
}
