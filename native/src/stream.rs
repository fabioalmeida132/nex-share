//! Parsers for what FFmpeg writes to its stdout pipe.
//!
//! - Video: raw H.264 Annex B with access unit delimiters (`h264_metadata=aud=insert`), split
//!   into one access unit (= one frame) per sample. SPS/PPS are re-sent before every IDR so a
//!   viewer joining mid-stream can decode from the next keyframe, whatever the encoder does.
//! - Audio: Ogg/Opus, split into Opus packets (one 20 ms frame each).

const START_CODE: [u8; 4] = [0, 0, 0, 1];
const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;

/// Positions of NAL units (start of the start code, start of the payload) in `data`.
fn nal_starts(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                out.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                out.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Splits an Annex B byte stream into access units.
#[derive(Default)]
pub struct H264Splitter {
    buf: Vec<u8>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

pub struct AccessUnit {
    /// Annex B, start codes included.
    pub data: Vec<u8>,
    #[allow(dead_code)] // checked by the tests
    pub keyframe: bool,
}

impl H264Splitter {
    /// Feeds bytes read from the pipe; returns the access units completed by them.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<AccessUnit> {
        self.buf.extend_from_slice(bytes);
        let starts = nal_starts(&self.buf);
        let auds: Vec<usize> = starts
            .iter()
            .filter(|(_, payload)| self.buf.get(*payload).is_some_and(|b| b & 0x1f == NAL_AUD))
            .map(|(start, _)| *start)
            .collect();
        if auds.len() < 2 {
            return Vec::new();
        }
        let mut units = Vec::new();
        for pair in auds.windows(2) {
            let raw = self.buf[pair[0]..pair[1]].to_vec();
            if let Some(unit) = self.finish(raw) {
                units.push(unit);
            }
        }
        let last = *auds.last().unwrap();
        self.buf.drain(..last);
        units
    }

    fn finish(&mut self, raw: Vec<u8>) -> Option<AccessUnit> {
        let mut nals: Vec<&[u8]> = Vec::new();
        let starts = nal_starts(&raw);
        for (k, (_, payload)) in starts.iter().enumerate() {
            let end = starts.get(k + 1).map_or(raw.len(), |(next, _)| *next);
            // Trailing zero bytes belong to the next start code, not to this NAL.
            let mut end = end;
            while end > *payload && raw[end - 1] == 0 {
                end -= 1;
            }
            if end > *payload {
                nals.push(&raw[*payload..end]);
            }
        }
        let kind = |nal: &[u8]| nal[0] & 0x1f;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut keyframe = false;
        for nal in &nals {
            match kind(nal) {
                NAL_SPS => {
                    has_sps = true;
                    self.sps = Some(nal.to_vec());
                }
                NAL_PPS => {
                    has_pps = true;
                    self.pps = Some(nal.to_vec());
                }
                NAL_IDR => keyframe = true,
                _ => {}
            }
        }
        let mut data = Vec::with_capacity(raw.len() + 64);
        if keyframe {
            if let (false, Some(sps)) = (has_sps, &self.sps) {
                data.extend_from_slice(&START_CODE);
                data.extend_from_slice(sps);
            }
            if let (false, Some(pps)) = (has_pps, &self.pps) {
                data.extend_from_slice(&START_CODE);
                data.extend_from_slice(pps);
            }
        }
        for nal in nals.iter().filter(|nal| kind(nal) != NAL_AUD) {
            data.extend_from_slice(&START_CODE);
            data.extend_from_slice(nal);
        }
        (!data.is_empty()).then_some(AccessUnit { data, keyframe })
    }
}

/// Extracts Opus packets from an Ogg stream (skips the OpusHead/OpusTags header packets).
#[derive(Default)]
pub struct OggOpusReader {
    buf: Vec<u8>,
    partial: Vec<u8>,
    packets_seen: u64,
}

impl OggOpusReader {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut packets = Vec::new();
        loop {
            // Resynchronise on the capture pattern.
            match self.buf.windows(4).position(|w| w == b"OggS") {
                Some(0) => {}
                Some(pos) => {
                    self.buf.drain(..pos);
                }
                None => {
                    let keep = self.buf.len().min(3);
                    self.buf.drain(..self.buf.len() - keep);
                    return packets;
                }
            }
            if self.buf.len() < 27 {
                return packets;
            }
            let segments = self.buf[26] as usize;
            let header_len = 27 + segments;
            if self.buf.len() < header_len {
                return packets;
            }
            let lacing = self.buf[27..header_len].to_vec();
            let body_len: usize = lacing.iter().map(|&l| l as usize).sum();
            if self.buf.len() < header_len + body_len {
                return packets;
            }
            let mut offset = header_len;
            for &len in &lacing {
                self.partial.extend_from_slice(&self.buf[offset..offset + len as usize]);
                offset += len as usize;
                if len < 255 {
                    let packet = std::mem::take(&mut self.partial);
                    self.packets_seen += 1;
                    if self.packets_seen > 2 {
                        packets.push(packet);
                    }
                }
            }
            self.buf.drain(..header_len + body_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut v = START_CODE.to_vec();
        v.push(kind);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn splits_access_units_and_repeats_parameter_sets() {
        let mut stream = Vec::new();
        for part in [
            nal(NAL_AUD, &[0xf0]),
            nal(0x67, &[1, 2]), // SPS (nal_ref_idc bits set)
            nal(0x68, &[3]),    // PPS
            nal(0x65, &[9, 9]), // IDR
            nal(NAL_AUD, &[0xf0]),
            nal(0x41, &[7]), // non-IDR slice
            nal(NAL_AUD, &[0xf0]),
            nal(0x65, &[8]), // IDR without SPS/PPS
            nal(NAL_AUD, &[0xf0]),
        ] {
            stream.extend(part);
        }
        let mut splitter = H264Splitter::default();
        // Feed in small chunks to exercise buffering.
        let units: Vec<AccessUnit> = stream.chunks(3).flat_map(|c| splitter.push(c)).collect();
        assert_eq!(units.len(), 3);
        assert!(units[0].keyframe);
        assert!(!units[1].keyframe);
        assert_eq!(units[1].data, nal(0x41, &[7]));
        let expected: Vec<u8> = [nal(0x67, &[1, 2]), nal(0x68, &[3]), nal(0x65, &[8])].concat();
        assert_eq!(units[2].data, expected);
    }

    fn ogg_page(packets: &[&[u8]]) -> Vec<u8> {
        let mut lacing = Vec::new();
        let mut body = Vec::new();
        for p in packets {
            let mut len = p.len();
            while len >= 255 {
                lacing.push(255);
                len -= 255;
            }
            lacing.push(len as u8);
            body.extend_from_slice(p);
        }
        let mut page = b"OggS".to_vec();
        page.extend_from_slice(&[0; 22]);
        page.push(lacing.len() as u8);
        page.extend(lacing);
        page.extend(body);
        page
    }

    #[test]
    fn reads_opus_packets_after_headers() {
        let big = vec![7u8; 300];
        let stream = [ogg_page(&[b"OpusHead"]), ogg_page(&[b"OpusTags"]), ogg_page(&[&[1, 2, 3], &big])].concat();
        let mut reader = OggOpusReader::default();
        let packets: Vec<Vec<u8>> = stream.chunks(10).flat_map(|c| reader.push(c)).collect();
        assert_eq!(packets, vec![vec![1, 2, 3], big]);
    }
}
