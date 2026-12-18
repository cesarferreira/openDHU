//! WebCodecs takes one Annex-B access unit per decode call, not arbitrary HTTP reads.
//! Prefix each picture with its big-endian byte length, IDR flag, three AVC codec bytes and the
//! big-endian left and top pixels to skip. Chrome's decoder ignores the SPS left/top crop, so those
//! offsets are zeroed in the stream and the page applies them when drawing.
use std::{convert::Infallible, io::Read};

use axum::{body::Body, http::header, response::Response};
use tokio_stream::wrappers::ReceiverStream;

use crate::session;

pub async fn stream() -> Response {
    let generation = session::generation();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(4);
    tokio::task::spawn_blocking(move || {
        let Ok(mut video) = session::client().and_then(|c| c.video()) else {
            return;
        };
        let mut split = Pictures::default();
        let mut buf = vec![0; 64 * 1024];
        while let Ok(n) = video.read(&mut buf) {
            if n == 0 || generation != session::generation() || tx.is_closed() {
                break;
            }
            if split
                .feed(&buf[..n], |frame| tx.blocking_send(Ok(frame)).is_ok())
                .is_err()
            {
                break;
            }
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .expect("static headers are valid")
}

#[derive(Default)]
struct Pictures {
    buf: Vec<u8>,
    scan: usize,
    codec: [u8; 3],
    origin: (u16, u16),
    picture: Option<bool>,
}

impl Pictures {
    fn feed(&mut self, bytes: &[u8], mut send: impl FnMut(Vec<u8>) -> bool) -> Result<(), ()> {
        self.buf.extend_from_slice(bytes);
        let mut start = 0;
        // Leave enough lookahead for the NAL header and SPS profile/constraints/level.
        while let Some(i) = memchr::memmem::find(&self.buf[self.scan..], &[0, 0, 1]) {
            let at = self.scan + i;
            let Some(header) = self.buf.get(at + 3) else {
                self.scan = at;
                break;
            };
            let kind = header & 31;
            let slice = matches!(kind, 1 | 5);
            if (kind == 7 && self.buf.len() < at + 7) || (slice && self.buf.len() < at + 5) {
                self.scan = at;
                break;
            }
            // Android encoders send slices in order. Exp-Golomb first_mb_in_slice=0
            // starts with a one bit; subsequent slices belong to the same picture.
            let first = slice && self.buf[at + 4] & 0x80 != 0;
            if first || matches!(kind, 6..=9 | 12) {
                let end = if at > start && self.buf[at - 1] == 0 {
                    at - 1
                } else {
                    at
                };
                if let Some(key) = self.picture.take() {
                    let (payload, origin) =
                        opendhu_native::crop::keep_origin_stream(&self.buf[start..end]);
                    if let Some((x, y)) = origin {
                        self.origin = (x as u16, y as u16);
                    }
                    let mut packet = Vec::with_capacity(12 + payload.len());
                    packet.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                    packet.push(u8::from(key));
                    packet.extend_from_slice(&self.codec);
                    packet.extend_from_slice(&self.origin.0.to_be_bytes());
                    packet.extend_from_slice(&self.origin.1.to_be_bytes());
                    packet.extend_from_slice(&payload);
                    if !send(packet) {
                        return Err(());
                    }
                    start = end;
                }
            }
            if kind == 7 {
                self.codec.copy_from_slice(&self.buf[at + 4..at + 7]);
            }
            if first {
                self.picture = Some(kind == 5);
            }
            self.scan = at + 4;
        }
        self.scan = self.scan.max(self.buf.len().saturating_sub(6));
        self.buf.drain(..start);
        self.scan -= start;
        // Bound incomplete or unsupported streams; closing triggers the MJPEG fallback.
        if self.buf.len() > 16 * 1024 * 1024 {
            return Err(());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_reads_preserve_parameter_sets_and_multiple_slices() {
        let key: &[u8] = &[
            0, 0, 0, 1, 0x67, 100, 0, 40, 0, 0, 1, 0x68, 7, 0, 0, 1, 0x65, 0x80, 0, 0, 1, 0x65,
            0x40,
        ];
        let delta: &[u8] = &[0, 0, 0, 1, 0x41, 0x80, 9];
        // The daemon sends this filler even when the screen stops changing.
        let stream = [key, delta, &[0, 0, 0, 1, 12, 255]].concat();
        for size in 1..=stream.len() {
            let mut split = Pictures::default();
            let mut frames = Vec::new();
            for chunk in stream.chunks(size) {
                split
                    .feed(chunk, |frame| {
                        frames.push(frame);
                        true
                    })
                    .unwrap();
            }
            assert_eq!(frames.len(), 2);
            for (frame, payload, idr) in [(&frames[0], key, 1), (&frames[1], delta, 0)] {
                assert_eq!(frame[..4], (payload.len() as u32).to_be_bytes());
                assert_eq!(frame[4..8], [idr, 100, 0, 40]);
                assert_eq!(frame[8..12], [0; 4]);
                assert_eq!(&frame[12..], payload);
            }
        }
    }

    #[test]
    fn disconnected_viewer_stops_the_burst() {
        let mut split = Pictures::default();
        assert!(
            split
                .feed(&[0, 0, 1, 0x65, 128, 0, 0, 1, 9], |_| false)
                .is_err()
        );
    }
}
