//! Proof, not for merging: hold a camera's last seconds in memory, and on a
//! (simulated) ring write a clip that starts **before** the ring, as an
//! ordinary MP4 file, without re-encoding. See README.md.
//!
//! ```text
//! doorbell-clip --url rtsp://127.0.0.1:8554/doorcam --pre 5 --post 10 \
//!               --ring-at 60,100 --out clips
//! ```
//!
//! The camera's user name and password come from `CAMERA_USER` and
//! `CAMERA_PASSWORD` and are never printed. Only loopback addresses are
//! accepted: this proof never talks to anything off the machine.

#![forbid(unsafe_code)]

mod clip;
mod preroll;

use std::net::IpAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use retina::client::{
    Credentials, PlayOptions, Session, SessionOptions, SetupOptions, TcpTransportOptions, Transport,
};
use retina::codec::{CodecItem, FrameFormat, ParametersRef};
use url::{Host, Url};

use preroll::{Frame, Params, Preroll};

struct Args {
    url: Url,
    pre: f64,
    post: f64,
    rings: Vec<f64>,
    out: PathBuf,
}

fn args() -> Result<Args> {
    let mut url = None;
    let (mut pre, mut post) = (5.0, 10.0);
    let mut rings = vec![60.0];
    let mut out = PathBuf::from("clips");
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut v = || it.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--url" => url = Some(Url::parse(&v()?)?),
            "--pre" => pre = v()?.parse()?,
            "--post" => post = v()?.parse()?,
            "--ring-at" => rings = v()?.split(',').map(str::parse).collect::<Result<_, _>>()?,
            "--out" => out = v()?.into(),
            _ => bail!("unknown argument {a}"),
        }
    }
    let url = url.context("--url is required")?;
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        // `rtsp:` is not a "special" scheme to the URL standard, so an IPv4
        // address arrives as an opaque host.
        Some(Host::Domain(d)) => d.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
        None => false,
    };
    if !loopback {
        bail!("this proof only talks to a loopback address (127.0.0.1 or [::1])");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("put the camera's credentials in CAMERA_USER / CAMERA_PASSWORD, not the URL");
    }
    Ok(Args {
        url,
        pre,
        post,
        rings,
        out,
    })
}

/// A clip being recorded: frames go to its writer's thread until `until`.
struct Recording {
    n: usize,
    start_ts: i64,
    ring_ts: i64,
    until: i64,
    tx: mpsc::Sender<clip::Msg>,
    handle: std::thread::JoinHandle<Result<clip::Report>>,
}

/// A recording ends at most this long after it starts, however many rings.
const MAX_CLIP_SECS: f64 = 120.0;

fn mb(bytes: usize) -> f64 {
    bytes as f64 / 1e6
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let a = args()?;
    std::fs::create_dir_all(&a.out)?;
    let started = Instant::now();
    let t = || started.elapsed().as_secs_f64();

    let creds = match (
        std::env::var("CAMERA_USER"),
        std::env::var("CAMERA_PASSWORD"),
    ) {
        (Ok(username), Ok(password)) => Some(Credentials { username, password }),
        _ => None,
    };
    let mut session = Session::describe(
        a.url.clone(),
        SessionOptions::default()
            .creds(creds)
            .user_agent("vesta-doorbell-clip-proof".to_owned()),
    )
    .await
    .context("DESCRIBE")?;
    let video = session
        .streams()
        .iter()
        .position(|s| s.media() == "video" && s.encoding_name() == "h264")
        .context("the camera offers no H.264 video")?;
    session
        .setup(
            video,
            SetupOptions::default()
                .transport(Transport::Tcp(TcpTransportOptions::default()))
                .frame_format(FrameFormat::MP4),
        )
        .await
        .context("SETUP")?;
    let mut session = Box::pin(
        session
            // A camera whose clock jumps (by more than 10 s) ends the session
            // instead of making the buffer's arithmetic go wrong.
            .play(
                PlayOptions::default()
                    .enforce_timestamps_with_max_jump_secs(NonZeroU32::MIN.saturating_add(9)),
            )
            .await
            .context("PLAY")?
            .demuxed()?,
    );
    let clock_rate = session.streams()[video].clock_rate_hz();
    let hz = i64::from(clock_rate);
    println!(
        "[{:7.3}] connected (RTSP over TCP, loopback); H.264 at {clock_rate} Hz; holding the last {} s",
        t(),
        a.pre
    );

    let mut buffer = Preroll::new((a.pre * hz as f64) as i64);
    let mut params: Option<Arc<Params>> = None;
    let mut rings = a.rings.clone();
    rings.sort_by(f64::total_cmp);
    let mut rings = rings.into_iter().peekable();
    let mut recording: Option<Recording> = None;
    let mut written = Vec::new();
    let mut last_ts = None;
    let mut stream_start = 0i64;
    let secs = |ticks: i64| ticks as f64 / hz as f64;
    let mut frames_seen = 0u64;
    let mut stats = tokio::time::interval(Duration::from_secs(10));
    stats.tick().await;

    loop {
        let ring_in = rings
            .peek()
            .map(|r| Duration::from_secs_f64((r - t()).max(0.0)));
        tokio::select! {
            item = session.next() => {
                let Some(item) = item else { bail!("the camera ended the stream") };
                let CodecItem::VideoFrame(f) = item? else { continue };
                if f.has_new_parameters() || params.is_none() {
                    let Some(ParametersRef::Video(v)) = session.streams()[video].parameters() else {
                        bail!("no video parameters");
                    };
                    let (w, h) = v.pixel_dimensions();
                    params = Some(Arc::new(Params {
                        avcc: v.extra_data().to_vec(),
                        width: u16::try_from(w)?,
                        height: u16::try_from(h)?,
                    }));
                }
                let frame = Frame {
                    ts: f.timestamp().timestamp(),
                    keyframe: f.is_random_access_point(),
                    params: params.clone().context("no parameters yet")?,
                    data: Arc::from(f.into_data()),
                };
                if frames_seen == 0 {
                    stream_start = frame.ts;
                }
                frames_seen += 1;
                last_ts = Some(frame.ts);
                if let Some(r) = &recording {
                    let _ = r.tx.send(clip::Msg::Frame(frame.clone()));
                    if frame.ts >= r.until {
                        let r = recording.take().context("recording")?;
                        let _ = r.tx.send(clip::Msg::End);
                        let report = r.handle.join().map_err(|_| anyhow::anyhow!("writer panicked"))??;
                        println!(
                            "[{:7.3}] ring {} written: {} — stream time {:.3} s to {:.3} s, {:.2} s of video, \
                             {} frames ({} keyframes), {:.2} MB, {}; the clip starts {:.2} s before the ring \
                             and ends {:.2} s after it; the writer's thread was busy {:.1} ms in all",
                            t(), r.n, report.path.display(),
                            secs(report.first_ts - stream_start), secs(report.last_ts - stream_start),
                            secs(report.last_ts - report.first_ts),
                            report.frames, report.keyframes, report.bytes as f64 / 1e6,
                            if report.faststart { "index at the front (fast start)" } else { "index at the end" },
                            secs(r.ring_ts - report.first_ts),
                            secs(report.last_ts - r.ring_ts),
                            report.busy.as_secs_f64() * 1e3,
                        );
                        written.push(report);
                        if rings.peek().is_none() {
                            break;
                        }
                    }
                }
                buffer.push(frame);
            }
            _ = async { tokio::time::sleep(ring_in.unwrap_or(Duration::MAX)).await }, if ring_in.is_some() => {
                rings.next();
                let n = written.len() + 1 + usize::from(recording.is_some());
                let Some(ring_ts) = last_ts else {
                    println!("[{:7.3}] ring {n}: no video yet, nothing to keep", t());
                    continue;
                };
                if let Some(r) = &mut recording {
                    // A second ring while recording: the same clip goes on, up
                    // to MAX_CLIP_SECS from its start.
                    r.until = r
                        .until
                        .max(ring_ts + (a.post * hz as f64) as i64)
                        .min(r.start_ts + (MAX_CLIP_SECS * hz as f64) as i64);
                    println!("[{:7.3}] ring {n} during clip {}: it now ends later", t(), r.n);
                    continue;
                }
                let start = ring_ts - (a.pre * hz as f64) as i64;
                let held = buffer.from(start);
                let Some(first) = held.first().map(|f| f.ts) else { continue };
                println!(
                    "[{:7.3}] RING {n} (simulated) at stream time {:.3} s; the buffer gives {} frames \
                     from the keyframe at {:.3} s, {:.2} s before the ring",
                    t(),
                    secs(ring_ts - stream_start),
                    held.len(),
                    secs(first - stream_start),
                    secs(ring_ts - first),
                );
                let (tx, rx) = mpsc::channel();
                let dir = a.out.clone();
                let name = format!("ring-{n}.mp4");
                // The index's space for the longest a recording can be (the
                // seconds before, MAX_CLIP_SECS, one keyframe interval more) at
                // 60 fps, so that it stays at the front even when extended.
                let max_frames = ((a.pre + MAX_CLIP_SECS + 10.0) * 60.0) as usize;
                let handle = std::thread::Builder::new()
                    .name(format!("clip-{n}"))
                    .spawn(move || clip::write(&dir, &name, clock_rate, max_frames, rx))?;
                for f in held {
                    let _ = tx.send(clip::Msg::Frame(f));
                }
                recording = Some(Recording {
                    n,
                    start_ts: first,
                    ring_ts,
                    until: ring_ts + (a.post * hz as f64) as i64,
                    tx,
                    handle,
                });
            }
            _ = stats.tick() => {
                println!(
                    "[{:7.3}] {}: {frames_seen} frames received; the buffer holds {:.2} s, {} frames, {:.2} MB (peak {:.2} MB)",
                    t(),
                    if recording.is_some() { "recording" } else { "waiting" },
                    buffer.span_secs(clock_rate), buffer.len(), mb(buffer.bytes()), mb(buffer.peak_bytes),
                );
            }
        }
    }
    println!(
        "[{:7.3}] done: {} clip(s); the buffer's peak was {:.2} MB in {} frames",
        t(),
        written.len(),
        mb(buffer.peak_bytes),
        buffer.peak_frames
    );
    Ok(())
}
