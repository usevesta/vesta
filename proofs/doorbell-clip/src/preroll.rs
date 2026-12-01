//! The last seconds of the camera's stream, always held in memory.
//!
//! A clip must start before the ring, and a player can only start at a
//! keyframe. So the buffer keeps every frame from the **last keyframe that is
//! at least `keep` old**: whatever the ring's moment, the frames from a
//! keyframe at or before `ring - keep` are still there. What it holds is
//! `keep` plus at most one keyframe interval (a camera's "GOP", typically 1
//! to 4 s). Frames are the camera's own bytes: nothing is decoded or encoded.

use std::collections::VecDeque;
use std::sync::Arc;

/// One frame as the camera sent it (H.264, NAL units with 4-byte lengths, as
/// an MP4 file stores them).
#[derive(Clone)]
pub struct Frame {
    /// The stream's own clock (RTP, 90 kHz for video), extended to 64 bits.
    pub ts: i64,
    pub keyframe: bool,
    pub data: Arc<[u8]>,
    /// The codec's set-up (SPS and PPS) in force for this frame.
    pub params: Arc<Params>,
}

/// What a decoder needs before the first frame: the `avcC` record and the
/// picture's size. Changes only if the camera changes its settings.
#[derive(Debug, PartialEq, Eq)]
pub struct Params {
    pub avcc: Vec<u8>,
    pub width: u16,
    pub height: u16,
}

/// Hard limits, whatever the camera sends: a camera that never sends another
/// keyframe, or sends enormous frames, must not eat the Hub's memory.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_FRAMES: usize = 4_000;

pub struct Preroll {
    frames: VecDeque<Frame>,
    /// How far back a clip must be able to start, in the stream's ticks.
    keep_ticks: i64,
    bytes: usize,
    pub peak_bytes: usize,
    pub peak_frames: usize,
}

impl Preroll {
    pub fn new(keep_ticks: i64) -> Self {
        Self {
            frames: VecDeque::new(),
            keep_ticks,
            bytes: 0,
            peak_bytes: 0,
            peak_frames: 0,
        }
    }

    pub fn push(&mut self, frame: Frame) {
        // Time never goes back in a stream: if it does (a camera restarted
        // its clock), what is held no longer lines up with what comes, so
        // start again.
        if self.frames.back().is_some_and(|b| frame.ts <= b.ts) {
            self.clear();
        }
        // A buffer starts at a keyframe: frames before the first one cannot
        // be decoded by anybody.
        if self.frames.is_empty() && !frame.keyframe {
            return;
        }
        self.bytes += frame.data.len();
        self.frames.push_back(frame);
        self.trim();
        self.cap();
        self.peak_bytes = self.peak_bytes.max(self.bytes);
        self.peak_frames = self.peak_frames.max(self.frames.len());
    }

    /// Drops whole keyframe intervals that are no longer needed: while the
    /// *next* keyframe is itself at least `keep` old, everything before it
    /// can go.
    fn trim(&mut self) {
        let Some(newest) = self.frames.back().map(|f| f.ts) else {
            return;
        };
        let horizon = newest - self.keep_ticks;
        loop {
            let next_key = self
                .frames
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, f)| f.keyframe)
                .map(|(i, f)| (i, f.ts));
            match next_key {
                Some((i, ts)) if ts <= horizon => {
                    for f in self.frames.drain(..i) {
                        self.bytes -= f.data.len();
                    }
                }
                _ => break,
            }
        }
    }

    /// Over a hard limit: drop the oldest keyframe interval; with no second
    /// keyframe to cut at, drop everything (nothing held can be used).
    fn cap(&mut self) {
        while self.bytes > MAX_BYTES || self.frames.len() > MAX_FRAMES {
            let next_key = self
                .frames
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, f)| f.keyframe)
                .map(|(i, _)| i);
            match next_key {
                Some(i) => {
                    for f in self.frames.drain(..i) {
                        self.bytes -= f.data.len();
                    }
                }
                None => self.clear(),
            }
        }
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
    }

    /// The frames a clip starting at `start_ts` begins with: from the last
    /// keyframe at or before `start_ts` (or the oldest one held, if the
    /// stream is younger than that) to the newest frame.
    pub fn from(&self, start_ts: i64) -> Vec<Frame> {
        let first = self
            .frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f.keyframe && f.ts <= start_ts)
            .map(|(i, _)| i)
            .next_back()
            .unwrap_or(0);
        self.frames.iter().skip(first).cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// How many seconds of video the buffer holds, at `clock_rate`.
    pub fn span_secs(&self, clock_rate: u32) -> f64 {
        match (self.frames.front(), self.frames.back()) {
            (Some(a), Some(b)) => (b.ts - a.ts) as f64 / f64::from(clock_rate),
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: i64 = 90_000;

    fn params() -> Arc<Params> {
        Arc::new(Params {
            avcc: vec![1],
            width: 16,
            height: 16,
        })
    }

    /// A camera at `fps` with a keyframe every `gop` frames, `n` frames,
    /// each frame 100 bytes.
    fn stream(fps: i64, gop: usize, n: usize) -> Vec<Frame> {
        let p = params();
        (0..n)
            .map(|i| Frame {
                ts: 1_000 + i as i64 * HZ / fps,
                keyframe: i % gop == 0,
                data: Arc::from(vec![0u8; 100]),
                params: p.clone(),
            })
            .collect()
    }

    #[test]
    fn holds_keep_plus_at_most_one_interval() {
        // 15 fps, a keyframe every 2 s, keep 5 s, 60 s of stream.
        let mut buf = Preroll::new(5 * HZ);
        for f in stream(15, 30, 900) {
            buf.push(f);
            let span = buf.span_secs(90_000);
            if buf.frames.back().unwrap().ts - 1_000 >= 7 * HZ {
                assert!(span >= 5.0 - 1e-9, "span {span} < keep");
            }
            assert!(span < 5.0 + 2.0, "span {span} >= keep + one interval");
            assert!(buf.frames.front().unwrap().keyframe);
        }
        assert_eq!(buf.bytes(), buf.len() * 100);
    }

    #[test]
    fn a_clip_starts_at_a_keyframe_before_the_moment_asked() {
        let mut buf = Preroll::new(5 * HZ);
        let frames = stream(15, 30, 900);
        for f in frames.iter().cloned() {
            buf.push(f);
        }
        let ring = frames.last().unwrap().ts;
        let clip = buf.from(ring - 5 * HZ);
        assert!(clip[0].keyframe);
        assert!(clip[0].ts <= ring - 5 * HZ);
        assert!(ring - clip[0].ts < 7 * HZ);
        assert_eq!(clip.last().unwrap().ts, ring);
    }

    #[test]
    fn frames_before_the_first_keyframe_are_never_held() {
        let mut buf = Preroll::new(5 * HZ);
        let mut frames = stream(15, 30, 100);
        frames.drain(..7); // joined mid-interval
        for f in frames {
            buf.push(f);
        }
        assert!(buf.frames.front().unwrap().keyframe);
    }

    #[test]
    fn a_clock_that_goes_back_starts_the_buffer_again() {
        let mut buf = Preroll::new(5 * HZ);
        let frames = stream(15, 30, 100);
        for f in frames.iter().cloned() {
            buf.push(f);
        }
        // The camera restarts its clock: the next frame is older.
        let mut back = frames[0].clone();
        back.keyframe = false;
        buf.push(back);
        assert_eq!(buf.len(), 0, "a non-keyframe after a reset is dropped");
        buf.push(frames[0].clone());
        assert_eq!(buf.len(), 1);
    }

    #[test]
    fn a_camera_without_keyframes_cannot_fill_the_memory() {
        let mut buf = Preroll::new(5 * HZ);
        let p = params();
        // One keyframe, then frames for ever, each 1 MB, faster than `keep`
        // would ever trim.
        for i in 0..200 {
            buf.push(Frame {
                ts: 1_000 + i,
                keyframe: i == 0,
                data: Arc::from(vec![0u8; 1024 * 1024]),
                params: p.clone(),
            });
            assert!(buf.bytes() <= MAX_BYTES);
        }
        assert!(buf.peak_bytes <= MAX_BYTES);
    }

    #[test]
    fn a_young_stream_gives_what_it_has() {
        let mut buf = Preroll::new(5 * HZ);
        let frames = stream(15, 30, 20);
        for f in frames.iter().cloned() {
            buf.push(f);
        }
        let clip = buf.from(frames.last().unwrap().ts - 5 * HZ);
        assert_eq!(clip.len(), 20);
    }
}
