//! The probe of step 0 (`docs/architecture/new-devices.md`): asks a real
//! Shelly what only a real device can tell, and prints it, for the owner to
//! send back. Never part of a product build.
//!
//! ```text
//! cargo run -p vesta-driver-shelly --example shelly_probe -- scan
//! cargo run -p vesta-driver-shelly --example shelly_probe -- read <last 4 of its address>
//! cargo run -p vesta-driver-shelly --example shelly_probe -- watch <last 4>
//! cargo run -p vesta-driver-shelly --example shelly_probe -- join <last 4> "<network>"
//! cargo run -p vesta-driver-shelly --example shelly_probe -- http <device address>
//! ```
//!
//! - `scan`, `read`, `watch` and `join` use this Mac's Bluetooth (macOS
//!   only: the system asks once whether Terminal may use it). They talk
//!   to a device still waiting to be set up. `scan` lists every
//!   advertisement under Allterco's company id, raw and read. `read`
//!   connects to one, lists its services and characteristics with what
//!   each allows, and asks it read-only questions through the driver's own
//!   framing. `watch` prints its switch input for 30 s while you flip the
//!   wall switch. `join` is the only one that changes the device: it asks
//!   for your Wi-Fi's password here (it is never printed), waits for a
//!   typed `yes`, sends one `WiFi.SetConfig`, and prints how joining goes.
//! - `http` (any computer) asks a device on the home network how it
//!   answers plain HTTP (a redirect to HTTPS, and where to), its WebSocket,
//!   and its HTTPS certificate, saved as `shelly-probe-cert.pem` in the
//!   system's temporary folder (it prints where) for `openssl x509 -in
//!   <it> -noout -text`.
//!
//! Questions go to the terminal (stderr), answers to stdout: send stdout
//! to a file and still see every question.
//!
//! What it prints holds your devices' ids and addresses: keep it out of the
//! repository, and send it privately.

use std::time::Duration;

use base64::Engine;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["http", address] => http(address).await,
        #[cfg(target_os = "macos")]
        ["scan"] => air::scan().await,
        #[cfg(target_os = "macos")]
        ["read", tail] => air::read(tail).await,
        #[cfg(target_os = "macos")]
        ["watch", tail] => air::watch(tail).await,
        #[cfg(target_os = "macos")]
        ["join", tail, network] => air::join(tail, network).await,
        _ => Err(
            "usage: shelly_probe scan | read <last 4> | watch <last 4> | join <last 4> <network> | http <address>\n\
             (scan, read, watch and join on macOS only)"
                .to_owned(),
        ),
    };
    if let Err(error) = done {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

// Only the Bluetooth half (macOS) prints answers.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

// ---------------------------------------------------------------------------
// On the home network: how it answers plain HTTP, and its certificate
// ---------------------------------------------------------------------------

/// One raw HTTP/1.1 exchange; the status line and headers of the answer.
async fn raw(address: &str, request: String) -> Result<String, String> {
    let exchange = async {
        let mut stream = TcpStream::connect(address)
            .await
            .map_err(|e| format!("could not connect: {e}"))?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut answer = vec![0u8; 4096];
        let read = stream.read(&mut answer).await.map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&answer[..read]).into_owned();
        Ok::<_, String>(text.split("\r\n\r\n").next().unwrap_or("").to_owned())
    };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .map_err(|_| "no answer within 5 s".to_owned())?
}

async fn http(address: &str) -> Result<(), String> {
    let address = if address.contains(':') {
        address.to_owned()
    } else {
        format!("{address}:80")
    };
    let host = address.split(':').next().unwrap_or("").to_owned();
    let body = r#"{"id":1,"src":"probe","method":"Shelly.GetDeviceInfo"}"#;
    println!("== POST /rpc over plain HTTP");
    let rpc = format!(
        "POST /rpc HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    println!("{}", raw(&address, rpc).await.unwrap_or_else(|e| e));
    println!("\n== GET /shelly over plain HTTP");
    let shelly = format!("GET /shelly HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    println!("{}", raw(&address, shelly).await.unwrap_or_else(|e| e));
    println!("\n== WebSocket upgrade at /rpc over plain HTTP");
    let upgrade = format!(
        "GET /rpc HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    println!("{}", raw(&address, upgrade).await.unwrap_or_else(|e| e));
    println!("\n== HTTPS on port 443");
    match tls::certificate(&host).await {
        Ok((der, version)) => {
            use sha2::Digest;
            println!("TLS: {version}");
            println!(
                "certificate: {} bytes, SHA-256 {}",
                der.len(),
                hex(&sha2::Sha256::digest(&der))
            );
            // Outside the repository: it names the device.
            let path = std::env::temp_dir().join("shelly-probe-cert.pem");
            std::fs::write(&path, pem(&der)).map_err(|e| e.to_string())?;
            println!(
                "saved as {}: `openssl x509 -in {} -noout -text` shows its names and key",
                path.display(),
                path.display()
            );
        }
        Err(error) => println!("{error}"),
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn pem(der: &[u8]) -> String {
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in text.as_bytes().chunks(64) {
        pem.push_str(&String::from_utf8_lossy(line));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// The device's certificate, read without trusting it: nothing is sent
/// over that connection but the handshake.
mod tls {
    use std::sync::{Arc, Mutex};

    use rustls::DigitallySignedStruct;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    #[derive(Debug, Default)]
    struct Keep(Mutex<Option<Vec<u8>>>);

    impl ServerCertVerifier for Keep {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            if let Ok(mut kept) = self.0.lock() {
                *kept = Some(end_entity.to_vec());
            }
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    pub async fn certificate(host: &str) -> Result<(Vec<u8>, String), String> {
        let keep = Arc::new(Keep::default());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(keep.clone())
        .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let name = ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
        let connect = async {
            let tcp = tokio::net::TcpStream::connect((host, 443))
                .await
                .map_err(|e| format!("no HTTPS here: {e}"))?;
            let stream = connector
                .connect(name, tcp)
                .await
                .map_err(|e| format!("the TLS handshake failed: {e}"))?;
            let version = format!("{:?}", stream.get_ref().1.protocol_version());
            Ok::<_, String>(version)
        };
        let version = tokio::time::timeout(std::time::Duration::from_secs(5), connect)
            .await
            .map_err(|_| "no answer on port 443 within 5 s".to_owned())??;
        let der = keep
            .0
            .lock()
            .ok()
            .and_then(|kept| kept.clone())
            .ok_or("no certificate was shown")?;
        Ok((der, version))
    }
}

// ---------------------------------------------------------------------------
// Over Bluetooth (macOS)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod air {
    use std::time::Duration;

    use btleplug::api::{
        Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter,
        WriteType,
    };
    use btleplug::platform::{Adapter, Manager, Peripheral};
    use serde_json::Value;
    use vesta_core::account::{GattLink, GattUuid, RadioError};
    use vesta_core::async_trait;
    use vesta_driver_shelly::new_device::air::{ALLTERCO, ShellyAdvert, flag};
    use vesta_driver_shelly::new_device::gatt::BleRpc;
    use vesta_driver_shelly::new_device::setup::Setup;

    use super::pretty;

    const LISTEN: Duration = Duration::from_secs(8);

    async fn adapter() -> Result<Adapter, String> {
        let manager = Manager::new().await.map_err(|e| e.to_string())?;
        manager
            .adapters()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .next()
            .ok_or_else(|| "no Bluetooth on this Mac".to_owned())
    }

    /// The devices heard with Allterco's id, loudest first.
    async fn heard(
        adapter: &Adapter,
    ) -> Result<Vec<(Peripheral, btleplug::api::PeripheralProperties)>, String> {
        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(|e| e.to_string())?;
        tokio::time::sleep(LISTEN).await;
        let _ = adapter.stop_scan().await;
        let mut heard = Vec::new();
        for peripheral in adapter.peripherals().await.map_err(|e| e.to_string())? {
            if let Ok(Some(properties)) = peripheral.properties().await
                && properties.manufacturer_data.contains_key(&ALLTERCO)
            {
                heard.push((peripheral, properties));
            }
        }
        heard.sort_by_key(|(_, properties)| std::cmp::Reverse(properties.rssi.unwrap_or(i16::MIN)));
        Ok(heard)
    }

    fn tail(advert: &ShellyAdvert) -> Option<String> {
        advert
            .mac
            .map(|mac| format!("{:02X}{:02X}", mac[4], mac[5]))
    }

    fn flags(flags: u16) -> String {
        let names = [
            (flag::DISCOVERABLE, "discoverable"),
            (flag::AUTH, "auth"),
            (flag::RPC, "rpc"),
            (flag::BUZZER, "buzzer"),
            (flag::PAIRING, "pairing"),
            (flag::LOCKED, "locked"),
        ];
        let set: Vec<&str> = names
            .iter()
            .filter(|(bit, _)| flags & bit != 0)
            .map(|(_, name)| *name)
            .collect();
        format!("{flags:#06x} ({})", set.join(", "))
    }

    pub async fn scan() -> Result<(), String> {
        let adapter = adapter().await?;
        println!("listening for {} s…", LISTEN.as_secs());
        let heard = heard(&adapter).await?;
        if heard.is_empty() {
            println!("nothing heard with Allterco's id (0x0BA9)");
        }
        for (_, properties) in &heard {
            println!(
                "\n== {}",
                properties.local_name.as_deref().unwrap_or("(no name)")
            );
            println!("signal: {:?} dBm", properties.rssi);
            for (id, data) in &properties.manufacturer_data {
                println!("manufacturer data {id:#06x}: {}", super::hex(data));
            }
            if let Some(data) = properties.manufacturer_data.get(&ALLTERCO) {
                let advert = ShellyAdvert::read(data);
                println!(
                    "read as Shelly's blocks: flags {}, address {:?}, model {:?}",
                    advert.flags.map(flags).unwrap_or_else(|| "none".to_owned()),
                    advert.mac.map(|mac| super::hex(&mac)),
                    advert.model.map(|model| format!("{model:#06x}")),
                );
                if let Some(tail) = tail(&advert) {
                    println!("to read it: shelly_probe read {tail}");
                }
            }
            for service in &properties.services {
                println!("advertised service: {service}");
            }
            for (service, data) in &properties.service_data {
                println!("service data {service}: {}", super::hex(data));
            }
        }
        Ok(())
    }

    /// Connects to the device whose address ends in `wanted`.
    async fn connect(wanted: &str) -> Result<(Peripheral, BleRpc), String> {
        let (peripheral, rpc, _) = connect_to(wanted).await?;
        Ok((peripheral, rpc))
    }

    /// [`connect`], and the address its advertisement gave.
    async fn connect_to(wanted: &str) -> Result<(Peripheral, BleRpc, Option<[u8; 6]>), String> {
        let adapter = adapter().await?;
        let heard = heard(&adapter).await?;
        let wanted = wanted.to_ascii_uppercase();
        let (peripheral, heard_as) = heard
            .into_iter()
            .find(|(_, properties)| {
                properties
                    .manufacturer_data
                    .get(&ALLTERCO)
                    .map(|data| ShellyAdvert::read(data))
                    .and_then(|advert| tail(&advert))
                    .as_deref()
                    == Some(wanted.as_str())
            })
            .ok_or_else(|| {
                format!("no device heard whose address ends in {wanted}: run `scan` first")
            })?;
        peripheral
            .connect()
            .await
            .map_err(|e| format!("could not connect: {e}"))?;
        peripheral
            .discover_services()
            .await
            .map_err(|e| format!("could not list its services: {e}"))?;
        println!("== connected; what it offers (MTU {})", peripheral.mtu());
        for service in peripheral.services() {
            println!(
                "service {}{}",
                service.uuid,
                if service.primary { "" } else { " (secondary)" }
            );
            for characteristic in &service.characteristics {
                println!(
                    "  characteristic {}: {}",
                    characteristic.uuid,
                    properties(characteristic.properties)
                );
            }
        }
        let link = ProbeLink {
            characteristics: peripheral.characteristics().into_iter().collect(),
            mtu: usize::from(peripheral.mtu().saturating_sub(3)).max(20),
            peripheral: peripheral.clone(),
        };
        let advertised = heard_as
            .manufacturer_data
            .get(&ALLTERCO)
            .and_then(|data| ShellyAdvert::read(data).mac);
        Ok((peripheral, BleRpc::new(Box::new(link)), advertised))
    }

    fn properties(flags: CharPropFlags) -> String {
        format!("{flags:?}")
    }

    async fn ask(rpc: &mut BleRpc, setup: &Setup<'_>) -> Value {
        match rpc.call(setup).await {
            Ok(result) => result,
            Err(error) => Value::String(format!("failed: {error}")),
        }
    }

    pub async fn read(tail: &str) -> Result<(), String> {
        let (peripheral, mut rpc, advertised) = connect_to(tail).await?;
        let info = ask(&mut rpc, &Setup::GetDeviceInfo).await;
        let reported = info.get("mac").and_then(Value::as_str).unwrap_or("(none)");
        let advertised =
            advertised.map_or_else(|| "(no address block)".to_owned(), |mac| super::hex(&mac));
        println!(
            "\n== its address: advertised {advertised}, reported {reported}; the same: {}",
            advertised.eq_ignore_ascii_case(reported)
        );
        let config = ask(&mut rpc, &Setup::GetConfig).await;
        println!(
            "\n== the request's length went to {}",
            match rpc.length_swapped() {
                Some(false) => "TX control as the knowledge base names it (…5f74-785f63746c5f)",
                Some(true) =>
                    "the other characteristic (…5f72-785f63746c5f), as Shelly's API page names it",
                None => "neither: the device refused both",
            }
        );
        println!("\n== Shelly.GetConfig\n{}", pretty(&config));
        let mut asks = vec![
            Setup::GetDeviceInfo,
            Setup::GetStatus,
            Setup::WifiGetConfig,
            Setup::WifiGetStatus,
            Setup::ScriptList,
            Setup::WebhookList,
            Setup::ScheduleList,
            Setup::KvsList,
            Setup::SysGetStatus,
            Setup::BleGetConfig,
            Setup::WifiScan,
        ];
        if config.get("matter").is_some() {
            asks.push(Setup::MatterGetStatus);
        }
        for setup in &asks {
            println!(
                "\n== {}\n{}",
                setup.method(),
                pretty(&ask(&mut rpc, setup).await)
            );
        }
        let _ = peripheral.disconnect().await;
        Ok(())
    }

    pub async fn watch(tail: &str) -> Result<(), String> {
        let (peripheral, mut rpc) = connect(tail).await?;
        println!("\n== flip the wall switch now; watching for 30 s");
        let started = tokio::time::Instant::now();
        let (mut input, mut output) = (None, None);
        while started.elapsed() < Duration::from_secs(30) {
            let now_input = ask(&mut rpc, &Setup::InputGetStatus { id: 0 })
                .await
                .get("state")
                .cloned();
            let now_output = ask(&mut rpc, &Setup::SwitchGetStatus { id: 0 })
                .await
                .get("output")
                .cloned();
            if now_input != input || now_output != output {
                println!(
                    "{:>6} ms  input {:?}  output {:?}",
                    started.elapsed().as_millis(),
                    now_input,
                    now_output
                );
                (input, output) = (now_input, now_output);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let _ = peripheral.disconnect().await;
        Ok(())
    }

    pub async fn join(tail: &str, network: &str) -> Result<(), String> {
        eprintln!("Password for {network} (not shown as you type, never printed):");
        let password = secret()?;
        eprintln!(
            "This sends {network}'s password to the device once, over Bluetooth, without pairing:\n\
             that is what this checks (have the sniffer recording). Type yes to send it:"
        );
        let yes = line(false)?;
        if yes.trim() != "yes" {
            return Err("nothing sent".to_owned());
        }
        let (peripheral, mut rpc) = connect(tail).await?;
        let pass = (!password.is_empty()).then_some(password.as_str());
        println!(
            "\n== WiFi.SetConfig\n{}",
            pretty(
                &ask(
                    &mut rpc,
                    &Setup::WifiJoin {
                        ssid: network,
                        pass
                    }
                )
                .await
            )
        );
        drop(password);
        let started = tokio::time::Instant::now();
        let mut last = None;
        while started.elapsed() < Duration::from_secs(40) {
            let status = ask(&mut rpc, &Setup::WifiGetStatus).await;
            if Some(&status) != last.as_ref() {
                println!("{:>6} ms  {}", started.elapsed().as_millis(), status);
                last = Some(status.clone());
            }
            if status.get("status").and_then(Value::as_str) == Some("got ip") {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        println!(
            "\n== Shelly.GetDeviceInfo after\n{}",
            pretty(&ask(&mut rpc, &Setup::GetDeviceInfo).await)
        );
        let _ = peripheral.disconnect().await;
        Ok(())
    }

    /// One line typed on the terminal itself (not stdin, which may be a
    /// file), read a byte at a time into room set aside first, so nothing
    /// typed is left in a buffer that is not wiped. `hidden`: without echo,
    /// or not at all.
    fn line(hidden: bool) -> Result<zeroize::Zeroizing<String>, String> {
        use std::io::Read;
        let mut tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| format!("no terminal to ask on: {e}"))?;
        let stty = |tty: &std::fs::File, arg: &str| {
            tty.try_clone()
                .ok()
                .and_then(|input| {
                    std::process::Command::new("stty")
                        .arg(arg)
                        .stdin(input)
                        .status()
                        .ok()
                })
                .is_some_and(|status| status.success())
        };
        if hidden && !stty(&tty, "-echo") {
            return Err("could not hide what is typed: nothing asked".to_owned());
        }
        if hidden {
            eprintln!(
                "(if you stop it with Ctrl-C now, type `stty echo` to see your typing again)"
            );
        }
        let mut typed = zeroize::Zeroizing::new(Vec::with_capacity(256));
        let mut byte = [0u8; 1];
        let read = loop {
            match tty.read(&mut byte) {
                Ok(0) => break Ok(()),
                Ok(_) if byte[0] == b'\n' => break Ok(()),
                Ok(_) if typed.len() < 256 => typed.push(byte[0]),
                Ok(_) => {}
                Err(error) => break Err(error.to_string()),
            }
        };
        zeroize::Zeroize::zeroize(&mut byte);
        if hidden {
            stty(&tty, "echo");
            eprintln!();
        }
        read?;
        while typed.last() == Some(&b'\r') {
            typed.pop();
        }
        let text = std::str::from_utf8(&typed).map_err(|_| "not text".to_owned())?;
        let mut line = zeroize::Zeroizing::new(String::with_capacity(typed.len()));
        line.push_str(text);
        Ok(line)
    }

    fn secret() -> Result<zeroize::Zeroizing<String>, String> {
        line(true)
    }

    /// The driver's framing over this Mac's Bluetooth.
    struct ProbeLink {
        peripheral: Peripheral,
        characteristics: Vec<Characteristic>,
        mtu: usize,
    }

    impl ProbeLink {
        fn find(
            &self,
            service: GattUuid,
            characteristic: GattUuid,
        ) -> Result<&Characteristic, RadioError> {
            let (service, characteristic) = (
                uuid::Uuid::from_u128(service.0),
                uuid::Uuid::from_u128(characteristic.0),
            );
            self.characteristics
                .iter()
                .find(|c| c.uuid == characteristic && c.service_uuid == service)
                .ok_or(RadioError::Refused)
        }
    }

    #[async_trait]
    impl GattLink for ProbeLink {
        fn mtu(&self) -> usize {
            self.mtu
        }

        async fn write(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
            bytes: &[u8],
        ) -> Result<(), RadioError> {
            let found = self.find(service, characteristic)?;
            self.peripheral
                .write(found, bytes, WriteType::WithResponse)
                .await
                .map_err(|error| {
                    eprintln!("  writing {characteristic}: {error}");
                    RadioError::Refused
                })
        }

        async fn read(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
        ) -> Result<Vec<u8>, RadioError> {
            let found = self.find(service, characteristic)?;
            self.peripheral.read(found).await.map_err(|error| {
                eprintln!("  reading {characteristic}: {error}");
                RadioError::Refused
            })
        }

        async fn subscribe(
            &mut self,
            _service: GattUuid,
            _characteristic: GattUuid,
        ) -> Result<tokio::sync::mpsc::Receiver<Vec<u8>>, RadioError> {
            Err(RadioError::Refused)
        }

        async fn close(self: Box<Self>) {
            let _ = self.peripheral.disconnect().await;
        }
    }
}
