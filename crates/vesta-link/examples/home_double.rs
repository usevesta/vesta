//! A stand-in for a home that answers HTTP on the link, for trying the
//! phone's side (`phone` example) without a hub that serves its API there.
//! It is the double the proxy tests use (`tests/support/mod.rs`): a real
//! `LinkHost` (pairing, keys, the list of phones) whose API streams get a
//! tiny HTTP server with `/api/v1/health`, `/api/v1/echo` (what the home
//! saw: method, path, headers), a WebSocket echo at `/api/v1/ws`, and a
//! hostile `/api/v1/html`.
//!
//! ```sh
//! cargo run -p vesta-link --all-features --example home_double -- \
//!     [--bind 127.0.0.1:<port>] [--dir <data dir>] [--name <home name>] [--role member|admin]
//! ```
//!
//! The pairing link goes to standard output, one line, for
//! `phone join` to read; everything else goes to standard error. The link
//! carries a secret, like the QR code on a panel. Without `--dir` the home
//! lives in a new temporary folder.

#[path = "../tests/support/mod.rs"]
mod support;

use std::time::Duration;

use support::{HomeDouble, TestClock, temp_dir};
use vesta_core::pairing::{LinkEvent, PairingGrant, PhoneLink, PhoneRole};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> Result<()> {
    let mut bind = "127.0.0.1:0".to_owned();
    let mut dir = None;
    let mut name = "Test home".to_owned();
    let mut role = PhoneRole::Member;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or("every option needs a value")?;
        match arg.as_str() {
            "--bind" => bind = value,
            "--dir" => dir = Some(value.into()),
            "--name" => name = value,
            "--role" => {
                role = match value.as_str() {
                    "member" => PhoneRole::Member,
                    "admin" => PhoneRole::Admin,
                    _ => return Err("--role is member or admin".into()),
                }
            }
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    let dir = dir.unwrap_or_else(|| temp_dir("vesta-home-double"));
    let home = HomeDouble::start_in(dir.clone(), &name, bind.parse()?, TestClock::new()).await;
    eprintln!("\"{name}\" keeps its key and phones in {}", dir.display());
    eprintln!("listening on {:?}", home.host.local_addrs());
    let mut events = home.host.subscribe();
    let ticket = home
        .host
        .open_window(PairingGrant {
            role,
            guest_until: None,
        })
        .await?;
    eprintln!("pairing link (for `phone join`; the window closes in 10 minutes):");
    println!("{}", ticket.link);

    let mut seen = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(LinkEvent::PhoneAdded(phone)) => eprintln!("\"{}\" joined", phone.name),
                Ok(LinkEvent::PhonesChanged) => {}
                Ok(other) => eprintln!("{other:?}"),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return Ok(()),
            },
            _ = tick.tick() => {
                let log = home.log.all();
                for request in &log[seen..] {
                    eprintln!("{} {} (stream {})", request.method, request.target, request.stream);
                }
                seen = log.len();
            }
        }
    }
}
