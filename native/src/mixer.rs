//! Mixes several live audio sources (48 kHz stereo f32, interleaved) on a fixed 20 ms clock.
//!
//! Each capture device runs on its own clock and delivers in bursts, so every source has a
//! small queue: a tick takes 20 ms from each (padding with silence when a source is behind,
//! e.g. WASAPI loopback sends nothing while nothing plays) and drops the oldest audio when a
//! source runs ahead, so latency never builds up.

#![cfg_attr(not(windows), allow(dead_code))] // Linux mixes inside FFmpeg; tests run everywhere

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const SAMPLE_RATE: usize = 48_000;
pub const CHANNELS: usize = 2;
/// 20 ms of interleaved stereo samples.
pub const CHUNK: usize = SAMPLE_RATE / 50 * CHANNELS;
/// At most this much audio may wait in a source queue beyond the next chunk (100 ms).
const MAX_BACKLOG: usize = SAMPLE_RATE / 10 * CHANNELS;
/// Hard cap while nobody is reading (1 s).
const MAX_QUEUE: usize = SAMPLE_RATE * CHANNELS;

pub type SourceQueue = Arc<Mutex<VecDeque<f32>>>;

/// Appends captured samples to a source queue, bounded so a stalled mixer can't grow it forever.
pub fn push(queue: &SourceQueue, samples: impl IntoIterator<Item = f32>) {
    let mut q = queue.lock().unwrap();
    q.extend(samples);
    if q.len() > MAX_QUEUE {
        let excess = q.len() - MAX_QUEUE;
        q.drain(..excess);
    }
}

/// Takes one chunk from every source and sums them (clamped to [-1, 1]).
pub fn mix_chunk(sources: &[SourceQueue]) -> Vec<f32> {
    let mut out = vec![0.0f32; CHUNK];
    for source in sources {
        let mut q = source.lock().unwrap();
        if q.len() > CHUNK + MAX_BACKLOG {
            let excess = q.len() - CHUNK - MAX_BACKLOG;
            q.drain(..excess);
        }
        let n = q.len().min(CHUNK) & !1; // whole stereo frames only
        for (dst, src) in out.iter_mut().zip(q.drain(..n)) {
            *dst += src;
        }
    }
    for s in &mut out {
        *s = s.clamp(-1.0, 1.0);
    }
    out
}

pub fn to_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(samples: Vec<f32>) -> SourceQueue {
        Arc::new(Mutex::new(samples.into()))
    }

    #[test]
    fn sums_sources_and_pads_with_silence() {
        let pc = queue(vec![0.25; CHUNK]);
        let mic = queue(vec![0.5; 10]); // mic is behind: only 5 frames available
        let out = mix_chunk(&[pc.clone(), mic.clone()]);
        assert_eq!(out.len(), CHUNK);
        assert_eq!(out[0], 0.75);
        assert_eq!(out[10], 0.25);
        assert!(pc.lock().unwrap().is_empty() && mic.lock().unwrap().is_empty());
    }

    #[test]
    fn clamps_and_drops_backlog() {
        let loud = queue(vec![0.9; CHUNK * 10]);
        let out = mix_chunk(&[loud.clone(), queue(vec![0.9; CHUNK])]);
        assert_eq!(out[0], 1.0);
        // Only one chunk + the allowed backlog survives; the oldest audio was dropped.
        assert_eq!(loud.lock().unwrap().len(), MAX_BACKLOG);
    }

    #[test]
    fn queue_is_bounded() {
        let q = queue(vec![]);
        push(&q, std::iter::repeat(0.1).take(MAX_QUEUE + 500));
        assert_eq!(q.lock().unwrap().len(), MAX_QUEUE);
    }

    #[test]
    fn bytes_are_little_endian_f32() {
        assert_eq!(to_bytes(&[1.0]), 1.0f32.to_le_bytes().to_vec());
    }
}
