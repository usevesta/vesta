//! A phone on a computer, for the developer loop and end-to-end checks:
//! join a home, list the homes, and run the local proxy a phone's WebView
//! would talk to.
//!
//! ```sh
//! # Join (the link from the QR code is read from standard input: it holds
//! # a secret, so keep it out of the shell history and the process list)
//! cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone
//! cargo run -p vesta-link --features client --example phone -- homes /tmp/vesta-phone
//! cargo run -p vesta-link --features client --example phone -- use /tmp/vesta-phone 2
//! cargo run -p vesta-link --features client --example phone -- remove /tmp/vesta-phone 2
//! # Serve the UI (a built web/dist) and the active home's API on 127.0.0.1
//! cargo run -p vesta-link --features client --example phone -- run /tmp/vesta-phone --ui web/dist
//! # The same, and look the home up on the home network (multicast DNS) when
//! # nobody answers where it was: its address or port changed
//! cargo run -p vesta-link --features client,mdns --example phone -- run /tmp/vesta-phone --ui web/dist
//! ```
//!
//! `run` prints a one-time sign-in URL (valid once, for 60 s; press Enter
//! for another) to open in a browser on this computer, or to use with
//! `curl -c jar -b jar`. The folder holds this computer's keys for its
//! homes as `0600` files: a real app keeps them in the OS keystore.

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;

use vesta_link::client::{self, ClientOptions, FileKeyStore};
use vesta_link::homes::{HomeEntry, Homes};
use vesta_link::proxy::{LinkState, PhoneProxy, ProxyOptions, UiFiles};

const USAGE: &str = "usage:
  phone join <dir> [name]       join a home (the link is read from standard input)
  phone homes <dir>             list the homes of this computer
  phone use <dir> <number>      make that home the active one
  phone remove <dir> <number>   remove that home (its key and its entry)
  phone run <dir> --ui <dir> [--port <port>] [--allow-origin <origin>]";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(dir)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let dir = PathBuf::from(dir);
    let homes = Homes::open(&dir, FileKeyStore::new(dir.join("keys")))?;
    let rest = &args[2..];
    match command.as_str() {
        "join" => join(homes, rest).await,
        "homes" => {
            list(&homes);
            Ok(())
        }
        "use" => {
            let home = pick(&homes, rest)?;
            homes.set_active(Some(&home.home.hub))?;
            list(&homes);
            Ok(())
        }
        "remove" => {
            let home = pick(&homes, rest)?;
            homes.remove(&home.home.hub)?;
            list(&homes);
            Ok(())
        }
        "run" => run(homes, rest).await,
        _ => Err(USAGE.into()),
    }
}

async fn join(homes: Homes, rest: &[String]) -> Result<()> {
    let name = rest
        .first()
        .cloned()
        .unwrap_or_else(|| "Developer's computer".to_owned());
    eprintln!("Paste the pairing link and press Enter:");
    let mut link = String::new();
    std::io::stdin().lock().read_line(&mut link)?;
    let options = ClientOptions::default();
    let joined = client::pair(link.trim(), &name, &options).await?;
    let key = joined.key.clone();
    let home = joined.home.clone();
    let entry = homes.add(joined)?;
    println!("\"{}\" is ready ({})", entry.display_name(), role(&entry));

    let connection = client::connect(&home, key, &options).await?;
    println!("connected to the home with this computer's key");
    connection.close().await;
    Ok(())
}

fn role(entry: &HomeEntry) -> String {
    let role = format!("{:?}", entry.home.role).to_lowercase();
    match entry.home.expires_at {
        Some(until) => format!("{role} until {until}"),
        None => role,
    }
}

fn list(homes: &Homes) {
    let active = homes.active().map(|entry| entry.home.hub);
    let all = homes.list();
    if all.is_empty() {
        println!("no homes yet: join one with `phone join`");
    }
    for (number, entry) in all.iter().enumerate() {
        let mark = if Some(entry.home.hub) == active {
            '*'
        } else {
            ' '
        };
        println!(
            "{mark} {}. {} ({})",
            number + 1,
            entry.display_name(),
            role(entry)
        );
    }
}

fn pick(homes: &Homes, rest: &[String]) -> Result<HomeEntry> {
    let number: usize = rest.first().ok_or(USAGE)?.parse()?;
    homes
        .list()
        .into_iter()
        .nth(number.wrapping_sub(1))
        .ok_or_else(|| format!("there is no home number {number}").into())
}

async fn run(homes: Homes, rest: &[String]) -> Result<()> {
    let mut ui = None;
    let mut port = 0;
    let mut extra_origins = Vec::new();
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ui" => ui = args.next().map(PathBuf::from),
            "--port" => port = args.next().ok_or(USAGE)?.parse()?,
            "--allow-origin" => extra_origins.push(args.next().ok_or(USAGE)?.clone()),
            _ => return Err(USAGE.into()),
        }
    }
    let ui = ui.ok_or(USAGE)?;
    let files = UiFiles::load_dir(&ui).map_err(|err| {
        format!(
            "{}: {err} (build it with `pnpm build` in web/)",
            ui.display()
        )
    })?;
    let mut options = ProxyOptions::new(Arc::new(files));
    options.port = port;
    options.extra_origins = extra_origins;
    #[cfg(feature = "mdns")]
    {
        options.finder = Some(Arc::new(vesta_link::lookup::Mdns::new()));
        eprintln!("Looks the home up on the home network when it moves");
    }
    let homes = Arc::new(homes);
    let proxy = PhoneProxy::start(options, homes.clone()).await?;
    eprintln!("Listening on {}", proxy.origin());
    print_login(&proxy)?;

    // A new sign-in URL whenever Enter is pressed.
    let (lines_tx, mut lines) = tokio::sync::mpsc::channel::<()>(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if line.is_err() || lines_tx.blocking_send(()).is_err() {
                break;
            }
        }
    });

    let mut status = proxy.status();
    loop {
        {
            let now = status.borrow_and_update().clone();
            let name = now
                .hub
                .and_then(|hub| homes.get(&hub))
                .map(|entry| entry.display_name().to_owned())
                .unwrap_or_default();
            eprintln!("{}", describe(now.state, &name));
        }
        tokio::select! {
            changed = status.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
            }
            Some(()) = lines.recv() => print_login(&proxy)?,
        }
    }
}

fn print_login(proxy: &PhoneProxy) -> Result<()> {
    let url = proxy.login_url()?;
    eprintln!("Sign in once (valid for 60 s; press Enter for a new one):");
    println!("{}", url.as_str());
    Ok(())
}

/// A developer's wording; the app says this in its own, translated words.
fn describe(state: LinkState, name: &str) -> String {
    match state {
        LinkState::NoHome => {
            "No home is active: join one (`phone join`) or pick one (`phone use`)".to_owned()
        }
        LinkState::Connecting => format!("Connecting to \"{name}\"…"),
        LinkState::Connected => format!("Connected to \"{name}\""),
        LinkState::Unreachable { attempts } => {
            format!("\"{name}\" does not answer right now ({attempts} tries); trying again")
        }
        LinkState::Removed => format!("This computer was removed from \"{name}\""),
        LinkState::GuestTimeOver => format!("The time as a guest of \"{name}\" is over"),
        LinkState::AddAgain => {
            format!("This computer's key for \"{name}\" is gone: add it to the home again")
        }
    }
}
