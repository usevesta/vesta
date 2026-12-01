//! Writing one clip as an ordinary MP4 file, **without re-encoding**: the
//! camera's H.264 frames go into the file byte for byte; only the boxes
//! around them (the sample tables in `moov`) are made here, by
//! `shiguredo_mp4`.
//!
//! The file is written as the clip goes: the frames held from before the
//! ring at once, then each new frame as it arrives (one frame late: an MP4
//! sample's duration is the time to the next one). Space for `moov` is kept
//! at the front, so the finished file starts with its index ("fast start")
//! and a player can begin before it has read all of it. It is written to
//! `<name>.part`, flushed to the disk, and renamed only when complete: a
//! clip interrupted by a crash or a power cut is never mistaken for a whole
//! one.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use shiguredo_mp4::boxes::{Avc1Box, AvccBox, SampleEntry, VisualSampleEntryFields};
use shiguredo_mp4::mux::{
    Mp4FileMuxer, Mp4FileMuxerOptions, Sample, estimate_maximum_moov_box_size,
};
use shiguredo_mp4::{TrackKind, Uint};

use crate::preroll::{Frame, Params};

pub enum Msg {
    Frame(Frame),
    End,
}

pub struct Report {
    pub path: PathBuf,
    pub frames: usize,
    pub keyframes: usize,
    pub bytes: u64,
    pub first_ts: i64,
    pub last_ts: i64,
    pub faststart: bool,
    /// Time spent in this thread on the file, from the first frame to the
    /// rename (most of the clip is spent waiting for frames, not writing).
    pub busy: Duration,
}

/// The `avcC` record (ISO/IEC 14496-15, 5.3.3.1) as `shiguredo_mp4` wants
/// it. The camera's own SPS and PPS, as retina hands them over.
fn avcc_box(avcc: &[u8]) -> Result<AvccBox> {
    let mut r = avcc;
    let mut take = |n: usize| -> Result<&[u8]> {
        if r.len() < n {
            bail!("avcC record too short");
        }
        let (a, b) = r.split_at(n);
        r = b;
        Ok(a)
    };
    let head = take(6)?;
    if head[0] != 1 {
        bail!("avcC version {} unknown", head[0]);
    }
    let (profile, compat, level) = (head[1], head[2], head[3]);
    let length_size_minus_one = head[4] & 0b11;
    let n_sps = usize::from(head[5] & 0b1_1111);
    let mut sps_list = Vec::with_capacity(n_sps);
    for _ in 0..n_sps {
        let len = take(2)?;
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        sps_list.push(take(len)?.to_vec());
    }
    let n_pps = usize::from(take(1)?[0]);
    let mut pps_list = Vec::with_capacity(n_pps);
    for _ in 0..n_pps {
        let len = take(2)?;
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        pps_list.push(take(len)?.to_vec());
    }
    if length_size_minus_one != 3 {
        bail!("frames must carry 4-byte NAL lengths");
    }
    // Profiles 66, 77 and 88 (baseline, main, extended) carry nothing more;
    // higher ones may append chroma format and bit depths, which retina's
    // record leaves out for 8-bit 4:2:0: what nearly every camera sends.
    Ok(AvccBox {
        avc_profile_indication: profile,
        profile_compatibility: compat,
        avc_level_indication: level,
        length_size_minus_one: Uint::new(length_size_minus_one),
        sps_list,
        pps_list,
        chroma_format: None,
        bit_depth_luma_minus8: None,
        bit_depth_chroma_minus8: None,
        sps_ext_list: Vec::new(),
    })
}

fn sample_entry(p: &Params) -> Result<SampleEntry> {
    Ok(SampleEntry::Avc1(Avc1Box {
        visual: VisualSampleEntryFields {
            data_reference_index: NonZeroU16::MIN,
            width: p.width,
            height: p.height,
            horizresolution: VisualSampleEntryFields::DEFAULT_HORIZRESOLUTION,
            vertresolution: VisualSampleEntryFields::DEFAULT_VERTRESOLUTION,
            frame_count: VisualSampleEntryFields::DEFAULT_FRAME_COUNT,
            compressorname: VisualSampleEntryFields::NULL_COMPRESSORNAME,
            depth: VisualSampleEntryFields::DEFAULT_DEPTH,
        },
        avcc_box: avcc_box(&p.avcc)?,
        unknown_boxes: Vec::new(),
    }))
}

struct Writer {
    file: BufWriter<File>,
    muxer: Mp4FileMuxer,
    pos: u64,
    timescale: NonZeroU32,
    last_params: Option<Arc<Params>>,
    frames: usize,
    keyframes: usize,
    first_ts: Option<i64>,
    last_ts: i64,
}

impl Writer {
    fn sample(&mut self, f: &Frame, duration: u32) -> Result<()> {
        let entry = match &self.last_params {
            Some(p) if Arc::ptr_eq(p, &f.params) || **p == *f.params => None,
            _ => Some(sample_entry(&f.params)?),
        };
        self.last_params = Some(f.params.clone());
        self.file.write_all(&f.data)?;
        self.muxer
            .append_sample(&Sample {
                track_kind: TrackKind::Video,
                sample_entry: entry,
                keyframe: f.keyframe,
                timescale: self.timescale,
                duration,
                composition_time_offset: None,
                data_offset: self.pos,
                data_size: f.data.len(),
            })
            .map_err(|e| anyhow::anyhow!("mp4: {e:?}"))?;
        self.pos += f.data.len() as u64;
        self.frames += 1;
        self.keyframes += usize::from(f.keyframe);
        self.first_ts.get_or_insert(f.ts);
        self.last_ts = f.ts;
        Ok(())
    }
}

/// Runs on a thread of its own, so that the camera's stream is never held
/// up by the disk. `max_frames` sizes the space kept for the index. A
/// recording that does not end cleanly (the sender gone without `End`, a
/// clock that went back, a disk error) is deleted, never renamed.
pub fn write(
    dir: &Path,
    name: &str,
    clock_rate: u32,
    max_frames: usize,
    rx: Receiver<Msg>,
) -> Result<Report> {
    let part = dir.join(format!("{name}.part"));
    let result = write_part(dir, name, &part, clock_rate, max_frames, rx);
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn write_part(
    dir: &Path,
    name: &str,
    part: &Path,
    clock_rate: u32,
    max_frames: usize,
    rx: Receiver<Msg>,
) -> Result<Report> {
    let path = dir.join(name);
    let mut busy = Duration::ZERO;
    let t = Instant::now();

    let options = Mp4FileMuxerOptions {
        reserved_moov_box_size: estimate_maximum_moov_box_size(&[max_frames]),
        creation_timestamp: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default(),
        ..Default::default()
    };
    let muxer = Mp4FileMuxer::with_options(options).map_err(|e| anyhow::anyhow!("mp4: {e:?}"))?;
    let mut file =
        BufWriter::new(File::create(part).with_context(|| format!("creating {}", part.display()))?);
    let initial = muxer.initial_boxes_bytes();
    file.write_all(initial)?;
    let pos = initial.len() as u64;
    let mut w = Writer {
        file,
        muxer,
        pos,
        timescale: NonZeroU32::new(clock_rate).context("clock rate 0")?,
        last_params: None,
        frames: 0,
        keyframes: 0,
        first_ts: None,
        last_ts: 0,
    };
    busy += t.elapsed();

    let mut pending: Option<Frame> = None;
    let mut last_duration: u32 = clock_rate / 15;
    loop {
        let Ok(msg) = rx.recv() else {
            bail!("the recording was cut short");
        };
        let t = Instant::now();
        match msg {
            Msg::Frame(f) => {
                if let Some(prev) = pending.take() {
                    // Frames come in decoding order with presentation times;
                    // without B-frames (what cameras send) those only grow.
                    // B-frames, or a clock that went back, would need
                    // composition offsets this proof does not write.
                    if f.ts <= prev.ts {
                        bail!(
                            "a frame's time did not grow (B-frames, or the camera's clock went back)"
                        );
                    }
                    let d = u32::try_from(f.ts - prev.ts)
                        .context("a gap too long between two frames")?;
                    last_duration = d;
                    w.sample(&prev, d)?;
                }
                pending = Some(f);
                busy += t.elapsed();
            }
            Msg::End => {
                if let Some(prev) = pending.take() {
                    w.sample(&prev, last_duration)?;
                }
                break;
            }
        }
    }

    let t = Instant::now();
    let finalized = w
        .muxer
        .finalize()
        .map_err(|e| anyhow::anyhow!("mp4: {e:?}"))?;
    let faststart = finalized.is_faststart_enabled();
    let pairs: Vec<(u64, Vec<u8>)> = finalized
        .offset_and_bytes_pairs()
        .map(|(o, b)| (o, b.to_vec()))
        .collect();
    for (offset, bytes) in pairs {
        w.file.seek(SeekFrom::Start(offset))?;
        w.file.write_all(&bytes)?;
    }
    let file = w.file.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    let bytes = file.metadata()?.len();
    drop(file);
    std::fs::rename(part, &path)?;
    File::open(dir)?.sync_all()?;
    busy += t.elapsed();

    Ok(Report {
        path,
        frames: w.frames,
        keyframes: w.keyframes,
        bytes,
        first_ts: w.first_ts.unwrap_or(0),
        last_ts: w.last_ts,
        faststart,
        busy,
    })
}
