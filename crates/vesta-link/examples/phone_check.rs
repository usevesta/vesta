//! A phone's whole path in one run, to check that it works on a platform
//! (first of all inside the iOS simulator, where there is no shell): join
//! a home with its pairing link, start the local proxy the app's WebView
//! would talk to, sign in to it like the WebView, and read the home's
//! `GET /api/v1/devices` through it, over the encrypted link.
//!
//! ```sh
//! # On this computer
//! cargo run -p vesta-link --features client --example phone_check -- /tmp/vesta-check < link.txt
//! # Inside an iOS simulator (it shares this Mac's network)
//! cargo build -p vesta-link --features client --example phone_check --target aarch64-apple-ios-sim
//! xcrun simctl spawn <device> target/aarch64-apple-ios-sim/debug/examples/phone_check \
//!     /tmp/vesta-check --link-file link.txt
//! ```
//!
//! The link holds a secret: it is read from standard input or from a file,
//! never from the command line, and never printed (nor is the sign-in code
//! or the cookie). The folder gets this run's key for the home as a `0600`
//! file, like the `phone` example. Prints what it saw and how long each
//! step took; exits with an error unless the home answered `200` with its
//! list of devices.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::header::{COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use vesta_link::client::{self, ClientOptions, FileKeyStore};
use vesta_link::homes::Homes;
use vesta_link::proxy::{PhoneProxy, ProxyOptions, SESSION_COOKIE, UiFiles};

const USAGE: &str = "usage: phone_check <dir> [--link-file <file>] [--name <name>]
  (without --link-file the pairing link is read from standard input)";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().ok_or(USAGE)?);
    let mut link_file = None;
    let mut name = "Phone check".to_owned();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--link-file" => link_file = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--name" => name = args.next().ok_or(USAGE)?,
            _ => return Err(USAGE.into()),
        }
    }
    let link = match link_file {
        Some(file) => std::fs::read_to_string(file)?,
        None => {
            let mut link = String::new();
            std::io::stdin().read_to_string(&mut link)?;
            link
        }
    };
    println!(
        "platform: {}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let started = Instant::now();
    let homes = Arc::new(Homes::open(&dir, FileKeyStore::new(dir.join("keys")))?);
    let joined = client::pair(link.trim(), &name, &ClientOptions::default()).await?;
    drop(link);
    let entry = homes.add(joined)?;
    homes.set_active(Some(&entry.home.hub))?;
    println!(
        "joined \"{}\" as {:?} in {} ms",
        entry.display_name(),
        entry.home.role,
        started.elapsed().as_millis()
    );

    // No UI: only the API is checked.
    let proxy = PhoneProxy::start(ProxyOptions::new(Arc::new(UiFiles::new())), homes).await?;
    println!("proxy listening on {}", proxy.origin());
    let checked = read_devices(&proxy).await;
    proxy.shutdown().await;
    checked
}

/// Signs in like the WebView, then reads the devices through the proxy.
async fn read_devices(proxy: &PhoneProxy) -> Result<()> {
    let origin = proxy.origin();
    let host = origin.trim_start_matches("http://").to_owned();
    let login = proxy.login_url()?;
    let path = login
        .as_str()
        .strip_prefix(origin.as_str())
        .ok_or("the sign-in link is not on the proxy's origin")?
        .to_owned();

    let signed_in = get(proxy, &path, &host, None, None).await?;
    let cookie = signed_in
        .cookie
        .ok_or("signing in gave no session cookie")?;
    println!(
        "signed in: {} (to {})",
        signed_in.status,
        signed_in.location.as_deref().unwrap_or("nowhere")
    );

    let started = Instant::now();
    let devices = get(
        proxy,
        "/api/v1/devices",
        &host,
        Some(&origin),
        Some(&format!("{SESSION_COOKIE}={cookie}")),
    )
    .await?;
    println!(
        "GET /api/v1/devices through the proxy: {} in {} ms",
        devices.status,
        started.elapsed().as_millis()
    );
    if devices.status != StatusCode::OK {
        return Err(format!("the home answered {}", devices.status).into());
    }
    let snapshot: serde_json::Value = serde_json::from_slice(&devices.body)?;
    let names: Vec<&str> = snapshot
        .get("devices")
        .and_then(serde_json::Value::as_array)
        .ok_or("no list of devices in the answer")?
        .iter()
        .filter_map(|device| device.get("name").and_then(serde_json::Value::as_str))
        .collect();
    println!("{} devices: {}", names.len(), names.join(", "));
    Ok(())
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    /// The session cookie's value, when the answer set it.
    cookie: Option<String>,
    body: Bytes,
}

/// One HTTP/1.1 request to the proxy on its own connection.
async fn get(
    proxy: &PhoneProxy,
    path: &str,
    host: &str,
    origin: Option<&str>,
    cookie: Option<&str>,
) -> Result<Answer> {
    let stream = TcpStream::connect(proxy.addr()).await?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let mut request = Request::get(path).header(HOST, host);
    if let Some(origin) = origin {
        request = request.header(ORIGIN, origin);
    }
    if let Some(cookie) = cookie {
        request = request.header(COOKIE, cookie);
    }
    let response = sender.send_request(request.body(Empty::new())?).await?;
    let status = response.status();
    let header = |name| {
        response
            .headers()
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let location = header(LOCATION).into_iter().next();
    let cookie = header(SET_COOKIE).into_iter().find_map(|set| {
        set.split(';')
            .next()
            .and_then(|pair| pair.strip_prefix(&format!("{SESSION_COOKIE}=")))
            .map(str::to_owned)
    });
    let body = response.into_body().collect().await?.to_bytes();
    Ok(Answer {
        status,
        location,
        cookie,
        body,
    })
}
