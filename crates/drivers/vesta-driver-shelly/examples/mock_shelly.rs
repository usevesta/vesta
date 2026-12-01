//! A pretend Shelly device on this machine, to try "add things from the
//! panel" and the driver without hardware.
//!
//! ```sh
//! cargo run -p vesta-driver-shelly --features mock --example mock_shelly -- \
//!     --kind plug --name "Desk lamp" [--port 18181] [--password secret] [--https] [--no-announce]
//! ```
//!
//! It answers on `127.0.0.1` only and announces itself (`_shelly._tcp`)
//! **on the loopback interface only**, so a hub on the same machine finds
//! it and nothing else on the home network hears of it. Kinds: `plug`,
//! `pro4pm`, `dimmer`, `shutter`, `pro3em`, `proem`, `pmmini`, `sensor`,
//! and `gateway`: a relay that hears two Bluetooth sensors, a door and a
//! motion sensor, with two more nearby that are not paired yet (an H&T, and
//! a door sensor locked with a code) for "Connect an app" → "Shelly BLU".
//! Type `door`, `motion`, `still` or `ht` (the new H&T, once paired) and
//! Enter (and `quit`) to make them speak. `--https`: a device from the
//! factory with firmware 2.0.0 or later, which serves HTTPS with a key of
//! its own on a second port and redirects plain HTTP there. Stop it with
//! Ctrl-C.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use vesta_driver_shelly::mock::{DOOR, MOTION, MockDevice, MockShelly, NEW_HT};

fn usage() -> ! {
    eprintln!(
        "usage: mock_shelly [--kind plug|pro4pm|dimmer|shutter|pro3em|proem|pmmini|sensor|gateway] \
         [--name NAME] [--port PORT] [--password PASSWORD] [--https] [--no-announce]"
    );
    std::process::exit(2)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut kind = "plug".to_owned();
    let mut name: Option<String> = None;
    let mut port = 0u16;
    let mut password: Option<String> = None;
    let mut announce = true;
    let mut https = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--kind" => kind = args.next().unwrap_or_else(|| usage()),
            "--name" => name = Some(args.next().unwrap_or_else(|| usage())),
            "--port" => {
                port = args
                    .next()
                    .and_then(|p| p.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--password" => password = Some(args.next().unwrap_or_else(|| usage())),
            "--no-announce" => announce = false,
            "--https" => https = true,
            _ => usage(),
        }
    }
    let mut device = match kind.as_str() {
        "plug" => MockDevice::plug(),
        "pro4pm" => MockDevice::pro_4pm(),
        "dimmer" => MockDevice::dimmer(),
        "shutter" => MockDevice::shutter(true),
        "pro3em" => MockDevice::pro_3em(),
        "proem" => MockDevice::pro_em(),
        "pmmini" => MockDevice::pm_mini(),
        "sensor" => MockDevice::sensor(),
        "gateway" => MockDevice::gateway_with_new_sensors(),
        _ => usage(),
    };
    if let Some(name) = &name {
        device = device.with_name(name);
    }
    if let Some(password) = &password {
        device = device.with_password(password);
    }
    if https {
        device = device.factory_2();
    }
    let id = device.id().to_owned();
    let mock = MockShelly::start_on(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), device).await?;
    println!(
        "pretend Shelly `{id}` ({kind}) answering on http://{}/rpc",
        mock.host()
    );
    if let (Some(port), Some(pin)) = (mock.https_port(), mock.key_pin()) {
        println!(
            "it asks for HTTPS: plain HTTP is redirected to https://127.0.0.1:{port}/rpc, \
             where it shows the key {pin}"
        );
    }

    let daemon = if announce {
        let daemon = ServiceDaemon::new()?;
        // Loopback only: nothing on the home network hears of it.
        daemon.disable_interface(IfKind::All)?;
        daemon.enable_interface(IfKind::LoopbackV4)?;
        let properties: HashMap<String, String> = [("gen", "2"), ("app", "mock")]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let info = ServiceInfo::new(
            "_shelly._tcp.local.",
            &id,
            &format!("{id}.local."),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            mock.addr().port(),
            properties,
        )?;
        daemon.register(info)?;
        println!("announced as `{id}._shelly._tcp.local.` on loopback only");
        Some(daemon)
    } else {
        None
    };

    if kind == "gateway" {
        println!(
            "it hears a door ({DOOR}) and a motion sensor ({MOTION}), and has an H&T ({NEW_HT}) nearby to pair: type `door` (open/close), `motion`, `still`, `ht` or `quit`"
        );
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let mut open = false;
        loop {
            tokio::select! {
                line = lines.next_line() => match line?.as_deref().map(str::trim) {
                    Some("door") => {
                        open = !open;
                        mock.hear(DOOR, &[(45, json!(open))]);
                        println!("the door is {}", if open { "open" } else { "closed" });
                    }
                    Some("motion") => {
                        mock.hear(MOTION, &[(33, json!(true))]);
                        println!("motion");
                    }
                    Some("still") => {
                        mock.hear(MOTION, &[(33, json!(false))]);
                        println!("no motion");
                    }
                    Some("ht") => {
                        mock.hear(NEW_HT, &[(0x45, json!(21.5)), (0x2E, json!(45))]);
                        println!("21.5 °C, 45 %");
                    }
                    Some("quit") | None => break,
                    Some(_) => println!("door, motion, still, ht or quit"),
                },
                _ = tokio::signal::ctrl_c() => break,
            }
        }
    } else {
        tokio::signal::ctrl_c().await?;
    }
    if let Some(daemon) = daemon {
        let _ = daemon.shutdown();
    }
    let requests = mock.methods();
    println!("{} requests received: {requests:?}", requests.len());
    Ok(())
}
