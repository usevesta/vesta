//! PROOF, NOT FOR MERGING (`--features go2rtc-spike`, Android only): go2rtc
//! inside the wall tablet's app. See `proofs/go2rtc-android/README.md`.
//!
//! When the home starts (from the panel or from its foreground service),
//! this thread:
//! 1. finds the app's native library folder (where the libraries of this
//!    process were loaded from) and whether `libgo2rtc.so` was extracted
//!    there;
//! 2. shows W^X: a copy of the program in the app's own folder cannot be
//!    started;
//! 3. starts go2rtc from the native library folder with the configuration
//!    `docs/architecture/cameras.md` asks for (a Unix socket in a `0700`
//!    folder of the app's, a password even for local callers, only the paths
//!    the Hub needs, no RTSP server, the camera's password in go2rtc's
//!    environment), built as JSON;
//! 4. checks the socket: no password, the allowed paths, the others;
//! 5. plays the made-up camera (on the computer running the emulator,
//!    `10.0.2.2`) through go2rtc's WebSocket stream (MSE, fragmented MP4),
//!    as the Hub would relay it to a phone away from home, and logs go2rtc's
//!    memory every 10 s;
//! 6. restarts go2rtc when it exits, as the design's supervisor would;
//! 7. on request (a file `phantoms` in its folder, written with `run-as`),
//!    starts extra child processes to cross Android's limit on phantom
//!    processes, and logs who is killed.
//!
//! Every line it logs starts with `SPIKE` (go2rtc's own output with
//! `GO2RTC`), in `adb logcat -s RustStdoutStderr:V`.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;

/// The made-up camera: go2rtc and ffmpeg on the computer running the
/// emulator, on its loopback, which the emulator reaches as `10.0.2.2`.
const CAMERA: &str = "10.0.2.2:28654/doorcam";
const ALLOWED: &[&str] = &["/api", "/api/webrtc", "/api/ws", "/api/frame.mp4"];

static STARTED: OnceLock<()> = OnceLock::new();

/// Starts the spike once per process, on a thread of its own.
pub fn start_once(data_dir: &Path) {
    if STARTED.set(()).is_err() {
        return;
    }
    let data_dir = data_dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("go2rtc-spike".into())
        .spawn(move || {
            if let Err(error) = run(&data_dir) {
                tracing::error!("SPIKE failed: {error:#}");
            }
        });
    if let Err(error) = spawned {
        tracing::error!("SPIKE could not start its thread: {error}");
    }
}

fn run(data_dir: &Path) -> Result<()> {
    tracing::info!("SPIKE start: pid {}", std::process::id());
    let native = native_lib_dir()?;
    tracing::info!("SPIKE native library folder: {}", native.display());
    if !native.exists() {
        bail!(
            "libgo2rtc.so is not a file on this tablet (libraries not extracted): nothing to start"
        );
    }
    for entry in fs::read_dir(&native).context("listing the native library folder")? {
        let entry = entry?;
        let meta = entry.metadata()?;
        tracing::info!(
            "SPIKE   {} {} bytes, mode {:o}",
            entry.file_name().to_string_lossy(),
            meta.len(),
            meta.permissions().mode() & 0o7777
        );
    }
    let exe = native.join("libgo2rtc.so");
    if !exe.exists() {
        bail!("libgo2rtc.so is not in the native library folder");
    }

    let work = data_dir.join("no_backup").join("go2rtc");
    fs::create_dir_all(&work)?;
    fs::set_permissions(&work, fs::Permissions::from_mode(0o700))?;

    // W^X: the same program, copied into the app's own folder.
    let copy = work.join("go2rtc-copy");
    fs::copy(&exe, &copy)?;
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700))?;
    match Command::new(&copy).arg("--version").output() {
        Ok(out) => tracing::warn!(
            "SPIKE W^X: a copy in the app's folder STARTED: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ),
        Err(error) => tracing::info!("SPIKE W^X: a copy in the app's folder cannot start: {error}"),
    }
    let _ = fs::remove_file(&copy);

    let version = Command::new(&exe).arg("--version").output()?;
    tracing::info!(
        "SPIKE from the native library folder: {} (exit {})",
        String::from_utf8_lossy(&version.stdout).trim(),
        version.status
    );

    let api_password = random_hex(16)?;
    let camera_password = random_hex(8)?;
    let address = local_ipv4().unwrap_or_else(|| "0.0.0.0".into());
    write_config(&work, &api_password, &address)?;
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("hub:{api_password}"))
    );

    let mut child = start(&exe, &work, &camera_password)?;
    let socket = work.join("g.sock");
    wait_for(&socket)?;
    let started = Instant::now();
    checks(&socket, &auth, &work, &camera_password);
    log_memory("idle, no viewer", child.id());

    let viewer_socket = socket.clone();
    let viewer_auth = auth.clone();
    std::thread::Builder::new()
        .name("go2rtc-viewer".into())
        .spawn(move || viewer(&viewer_socket, &viewer_auth))?;

    let mut phantoms: Vec<Child> = Vec::new();
    let mut restarts = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(10));
        match child.try_wait() {
            Ok(Some(status)) => {
                restarts += 1;
                tracing::warn!(
                    "SPIKE go2rtc exited after {} s: {status}; restarting it (restart {restarts})",
                    started.elapsed().as_secs()
                );
                std::thread::sleep(Duration::from_secs(2));
                child = start(&exe, &work, &camera_password)?;
                wait_for(&socket)?;
            }
            Ok(None) => log_memory("running", child.id()),
            Err(error) => tracing::warn!("SPIKE go2rtc's state unknown: {error}"),
        }
        let trigger = work.join("phantoms");
        if trigger.exists() {
            let _ = fs::remove_file(&trigger);
            let n = 40;
            tracing::info!("SPIKE starting {n} extra child processes (/system/bin/sleep)");
            for _ in 0..n {
                match Command::new("/system/bin/sleep").arg("3600").spawn() {
                    Ok(c) => phantoms.push(c),
                    Err(error) => tracing::warn!("SPIKE could not start a sleep: {error}"),
                }
            }
        }
        if !phantoms.is_empty() {
            let mut alive = 0;
            for c in phantoms.iter_mut() {
                if matches!(c.try_wait(), Ok(None)) {
                    alive += 1;
                }
            }
            tracing::info!(
                "SPIKE phantoms: {alive} of {} extra children alive; go2rtc pid {} alive: {}",
                phantoms.len(),
                child.id(),
                matches!(child.try_wait(), Ok(None))
            );
        }
    }
}

/// The folder this process's own library was loaded from (`/proc/self/maps`).
/// Left inside the APK (Android's default packaging), the library is mapped
/// straight from `base.apk` and nothing was extracted: then the folder
/// Android would have extracted into, which does not exist.
fn native_lib_dir() -> Result<PathBuf> {
    let maps = fs::read_to_string("/proc/self/maps")?;
    let paths = || maps.lines().filter_map(|l| l.split_whitespace().nth(5));
    if let Some(path) = paths().find(|p| p.ends_with("/libvesta_app_lib.so")) {
        return Ok(Path::new(path)
            .parent()
            .context("a library without a folder")?
            .to_path_buf());
    }
    let apk = paths()
        .find(|p| p.ends_with("/base.apk"))
        .context("neither the library nor the APK is mapped")?;
    let dir = Path::new(apk)
        .parent()
        .context("an APK without a folder")?
        .join("lib/arm64");
    tracing::info!(
        "SPIKE the app's libraries are mapped from {apk}: not extracted; {} exists: {}",
        dir.display(),
        dir.exists()
    );
    Ok(dir)
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// The tablet's own IPv4 address toward the computer (no packet is sent).
fn local_ipv4() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.0.2.2:9").ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

fn write_config(work: &Path, api_password: &str, address: &str) -> Result<()> {
    let config = serde_json::json!({
        "app": { "modules": ["api", "ws", "rtsp", "webrtc", "mp4"] },
        "log": { "level": "info" },
        "api": {
            "listen": "",
            "unix_listen": "g.sock",
            "local_auth": true,
            "username": "hub",
            "password": api_password,
            "allow_paths": ALLOWED,
        },
        "rtsp": { "listen": "" },
        "srtp": { "listen": "" },
        "webrtc": {
            "listen": format!("{address}:8555"),
            "ice_servers": [],
            "filters": { "candidates": [address], "networks": ["udp4", "tcp4"] },
        },
        "streams": {
            "cam": format!("rtsp://vesta:${{CAM_PW}}@{CAMERA}#backchannel=0#media=video"),
        },
    });
    let path = work.join("go2rtc.json");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(serde_json::to_string_pretty(&config)?.as_bytes())?;
    Ok(())
}

fn start(exe: &Path, work: &Path, camera_password: &str) -> Result<Child> {
    let mut child = Command::new(exe)
        .args(["-config", "go2rtc.json"])
        .current_dir(work)
        .env_clear()
        .env("CAM_PW", camera_password)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting go2rtc")?;
    tracing::info!("SPIKE go2rtc started: pid {}", child.id());
    for out in [
        child
            .stdout
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let secret = camera_password.to_owned();
        let _ = std::thread::Builder::new()
            .name("go2rtc-log".into())
            .spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    let line = line.replace(&secret, "<camera password>");
                    tracing::info!("GO2RTC {line}");
                }
            });
    }
    Ok(child)
}

fn wait_for(socket: &Path) -> Result<()> {
    for _ in 0..100 {
        if UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("go2rtc's socket did not appear")
}

/// One HTTP request over the socket: the status code and the body's length.
fn request(socket: &Path, path: &str, auth: Option<&str>) -> Result<(u16, usize, Vec<u8>)> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let auth = auth
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: x\r\n{auth}Connection: close\r\n\r\n"
    )?;
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let head_end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(response.len(), |p| p + 4);
    let status_line = String::from_utf8_lossy(&response[..head_end.min(response.len())]);
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = response[head_end..].to_vec();
    Ok((code, body.len(), body))
}

fn checks(socket: &Path, auth: &str, work: &Path, camera_password: &str) {
    let mode = |p: &Path| {
        fs::symlink_metadata(p)
            .map(|m| format!("{:o}", m.permissions().mode() & 0o7777))
            .unwrap_or_else(|e| e.to_string())
    };
    tracing::info!(
        "SPIKE folder {} mode {}; socket mode {}; config mode {}",
        work.display(),
        mode(work),
        mode(socket),
        mode(&work.join("go2rtc.json"))
    );
    let in_file = fs::read_to_string(work.join("go2rtc.json"))
        .map(|c| c.contains(camera_password))
        .unwrap_or(false);
    tracing::info!("SPIKE the camera's password in the configuration file: {in_file}");
    match request(socket, "/api", None) {
        Ok((code, _, _)) => tracing::info!("SPIKE check no password: /api -> {code}"),
        Err(error) => tracing::warn!("SPIKE check no password: {error}"),
    }
    for path in [
        "/api",
        "/api/webrtc?src=cam",
        "/api/ws?src=cam",
        "/api/frame.mp4?src=cam",
        "/api/config",
        "/api/exit",
        "/api/streams",
        "/api/stream.mp4?src=cam",
        "/api/frame.jpeg?src=cam",
        "/api/restart",
        "/onvif/device_service",
    ] {
        match request(socket, path, Some(auth)) {
            Ok((code, len, body)) => {
                let ftyp = body.get(4..8) == Some(b"ftyp".as_slice());
                tracing::info!(
                    "SPIKE check with password: {path} -> {code} ({len} bytes{})",
                    if ftyp { ", an MP4" } else { "" }
                );
            }
            Err(error) => tracing::warn!("SPIKE check {path}: {error}"),
        }
    }
}

/// go2rtc's memory, and this process's, from `/proc` (same user).
fn log_memory(when: &str, pid: u32) {
    let field = |file: &str, name: &str| -> String {
        fs::read_to_string(file)
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with(name))
                    .map(|l| l[name.len()..].trim().to_owned())
            })
            .unwrap_or_else(|| "?".into())
    };
    tracing::info!(
        "SPIKE memory ({when}): go2rtc VmRSS {} VmHWM {} Pss {} threads {}; the app's process VmRSS {}",
        field(&format!("/proc/{pid}/status"), "VmRSS:"),
        field(&format!("/proc/{pid}/status"), "VmHWM:"),
        field(&format!("/proc/{pid}/smaps_rollup"), "Pss:"),
        field(&format!("/proc/{pid}/status"), "Threads:"),
        field("/proc/self/status", "VmRSS:"),
    );
}

/// A viewer as the Hub would be one for a phone away from home: go2rtc's
/// WebSocket, MSE (fragmented MP4), reconnecting when go2rtc restarts.
fn viewer(socket: &Path, auth: &str) {
    loop {
        match view(socket, auth) {
            Ok(()) => tracing::info!("SPIKE viewer: the stream ended"),
            Err(error) => tracing::warn!("SPIKE viewer: {error:#}"),
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn view(socket: &Path, auth: &str) -> Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    write!(
        stream,
        "GET /api/ws?src=cam HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
        if head.len() > 8192 {
            bail!("an endless handshake");
        }
    }
    let head = String::from_utf8_lossy(&head);
    if !head.starts_with("HTTP/1.1 101") {
        bail!("no WebSocket: {}", head.lines().next().unwrap_or(""));
    }
    send_text(
        &mut stream,
        r#"{"type":"mse","value":"avc1.640029,avc1.64002A,avc1.640033,avc1.4D4029,avc1.4D401F,mp4a.40.2"}"#,
    )?;
    let started = Instant::now();
    let mut last = Instant::now();
    let (mut bytes, mut total, mut frames) = (0usize, 0usize, 0usize);
    loop {
        let (opcode, payload) = read_frame(&mut stream)?;
        match opcode {
            1 => tracing::info!("SPIKE viewer: {}", String::from_utf8_lossy(&payload)),
            2 => {
                bytes += payload.len();
                total += payload.len();
                frames += 1;
            }
            8 => return Ok(()),
            9 => send_frame(&mut stream, 10, &payload)?,
            _ => {}
        }
        if last.elapsed() >= Duration::from_secs(10) {
            tracing::info!(
                "SPIKE viewer: {:.0} kbit/s over the last {:.0} s, {} MB and {frames} messages since it began {:.0} s ago",
                bytes as f64 * 8.0 / 1000.0 / last.elapsed().as_secs_f64(),
                last.elapsed().as_secs_f64(),
                total / 1_000_000,
                started.elapsed().as_secs_f64()
            );
            bytes = 0;
            last = Instant::now();
        }
    }
}

fn send_text(stream: &mut UnixStream, text: &str) -> Result<()> {
    send_frame(stream, 1, text.as_bytes())
}

/// A client's frame: always masked (RFC 6455, 5.3).
fn send_frame(stream: &mut UnixStream, opcode: u8, payload: &[u8]) -> Result<()> {
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => frame.push(0x80 | n as u8),
        n if n < 65_536 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    stream.write_all(&frame)?;
    Ok(())
}

fn read_frame(stream: &mut UnixStream) -> Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head)?;
    let opcode = head[0] & 0x0f;
    let masked = head[1] & 0x80 != 0;
    let mut len = u64::from(head[1] & 0x7f);
    if len == 126 {
        let mut b = [0u8; 2];
        stream.read_exact(&mut b)?;
        len = u64::from(u16::from_be_bytes(b));
    } else if len == 127 {
        let mut b = [0u8; 8];
        stream.read_exact(&mut b)?;
        len = u64::from_be_bytes(b);
    }
    if len > 16 * 1024 * 1024 {
        bail!("a WebSocket message of {len} bytes");
    }
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; usize::try_from(len)?];
    stream.read_exact(&mut payload)?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok((opcode, payload))
}
