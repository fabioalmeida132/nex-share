//! Windows system audio ("what you hear") via WASAPI loopback, fed to FFmpeg's stdin as
//! 48 kHz stereo f32 PCM.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use wasapi::{initialize_mta, DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, WaveFormat};

const CHUNK_FRAMES: usize = 960; // 20 ms at 48 kHz
const SILENCE_WAIT_MS: u32 = 100;

/// Stops the capture thread and the writer when dropped.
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

pub fn feed(mut stdin: ChildStdin) -> Result<Feeder, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let thread_stop = stop.clone();
    std::thread::Builder::new()
        .name("telashare-loopback".into())
        .spawn(move || {
            let result = capture(&thread_stop, &tx, &ready_tx);
            if let Err(err) = result {
                let _ = ready_tx.send(Err(err.clone()));
                eprintln!("[telashare] captura de áudio: {err}");
            }
        })
        .map_err(|e| e.to_string())?;

    // Report setup errors (no audio device, etc.) synchronously.
    match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(format!("Não foi possível capturar o som do PC: {err}")),
        Err(_) => return Err("O som do PC não respondeu.".into()),
    }

    let writer = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if stdin.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    Ok(Feeder { stop, writer })
}

fn capture(
    stop: &AtomicBool,
    tx: &mpsc::Sender<Vec<u8>>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let device = DeviceEnumerator::new().map_err(err)?.get_default_device(Direction::Render).map_err(err)?;
    let mut client = device.get_iaudioclient().map_err(err)?;
    let format = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
    let block = format.get_blockalign() as usize;
    let (_, min_period) = client.get_device_period().map_err(err)?;
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: min_period };
    // Capture direction on a render device = loopback.
    client.initialize_client(&format, Direction::Capture, mode, None).map_err(err)?;
    let event = client.set_get_eventhandle().map_err(err)?;
    let capture = client.get_audiocaptureclient().map_err(err)?;
    client.start_stream().map_err(err)?;
    let _ = ready.send(Ok(()));

    let chunk_bytes = block * CHUNK_FRAMES;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(block * 48000);
    while !stop.load(Ordering::Relaxed) {
        match event.wait_for_event(SILENCE_WAIT_MS) {
            Ok(()) => {
                while let Some(frames) = capture.get_next_packet_size().map_err(err)? {
                    if frames == 0 {
                        break;
                    }
                    capture.read_from_device_to_deque(&mut queue).map_err(err)?;
                }
            }
            // Nothing is playing: WASAPI sends nothing, so keep the timeline going with silence.
            Err(WasapiError::EventTimeout) => queue.resize(queue.len() + block * 48 * SILENCE_WAIT_MS as usize, 0),
            Err(e) => return Err(e.to_string()),
        }
        while queue.len() >= chunk_bytes {
            let chunk: Vec<u8> = queue.drain(..chunk_bytes).collect();
            if tx.blocking_send(chunk).is_err() {
                return Ok(());
            }
        }
    }
    let _ = client.stop_stream();
    Ok(())
}
