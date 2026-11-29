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
use wasapi::{initialize_mta, Device, DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, WaveFormat};

use crate::mixer::{self, SourceQueue};
use crate::Microphone;

const TICK: Duration = Duration::from_millis(20);
/// Let the capture queues fill a little before the first tick.
const PREFILL: Duration = Duration::from_millis(40);
const WAIT_MS: u32 = 100;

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
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.writer.abort();
    }
}

#[derive(Clone)]
enum Source {
    PcSound,
    Microphone(String),
}

impl Source {
    fn label(&self) -> &'static str {
        match self {
            Source::PcSound => "o som do PC",
            Source::Microphone(_) => "o microfone",
        }
    }
}

pub fn feed(mut stdin: ChildStdin, pc_sound: bool, mic: Option<String>) -> Result<Feeder, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let sources: Vec<Source> =
        pc_sound.then_some(Source::PcSound).into_iter().chain(mic.map(Source::Microphone)).collect();

    // One capture thread per source; each reports whether its device opened.
    let mut queues = Vec::new();
    for source in sources {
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
            Ok(Ok(())) => queues.push(queue),
            Ok(Err(err)) => {
                stop.store(true, Ordering::Relaxed);
                return Err(format!("Não foi possível capturar {}: {err}", source.label()));
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                return Err(format!("{} não respondeu.", source.label()));
            }
        }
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
    Ok(Feeder { stop, writer })
}

fn open(source: &Source) -> Result<Device, WasapiError> {
    let enumerator = DeviceEnumerator::new()?;
    match source {
        Source::PcSound => enumerator.get_default_device(Direction::Render),
        Source::Microphone(id) => enumerator.get_device(id),
    }
}

fn capture(source: &Source, stop: &AtomicBool, queue: &SourceQueue, ready: &std_mpsc::Sender<Result<(), String>>) -> Result<(), String> {
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let device = open(source).map_err(err)?;
    let mut client = device.get_iaudioclient().map_err(err)?;
    // The audio engine converts whatever the device uses (mono mic, 44.1 kHz…) to this.
    let format = WaveFormat::new(32, 32, SampleType::Float, mixer::SAMPLE_RATE, mixer::CHANNELS, None);
    let (_, min_period) = client.get_device_period().map_err(err)?;
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: min_period };
    // Capture direction on the render device = loopback; on a microphone = normal recording.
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
