//! "Add a phone" from start to finish, in one process on loopback:
//!
//! ```sh
//! cargo run -p vesta-link --all-features --example pair_in_process
//! ```
//!
//! A home starts, opens the pairing window, a phone joins from the link
//! (the text of the QR code), connects, and is removed again.

use std::net::SocketAddr;

use vesta_core::pairing::{PairingGrant, PhoneLink, PhoneRole};
use vesta_link::client::{self, ClientOptions};
use vesta_link::{LinkHost, LinkOptions};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let loopback: SocketAddr = "127.0.0.1:0".parse()?;
    let dir = std::env::temp_dir().join(format!("vesta-link-example-{}", std::process::id()));

    // The home: identity.key and clients.json appear in `dir`.
    let mut options = LinkOptions::new(&dir, "Example home");
    options.bind = Some(loopback);
    let home = LinkHost::start(options).await?;
    let mut events = home.subscribe();

    // The panel: "Add a phone" for someone who lives here. The Hub draws
    // `ticket.link` as a QR code and never logs it.
    let ticket = home
        .open_window(PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        })
        .await?;
    println!("panel: showing a code until {}", ticket.closes_at);

    // The phone: scans the code, makes a key for this home, joins.
    let phone = ClientOptions {
        bind: Some(loopback),
    };
    let joined = client::pair(&ticket.link, "Example phone", &phone).await?;
    println!(
        "phone: \"{}\" is ready ({:?})",
        joined.home.home_name, joined.home.role
    );
    println!("panel: {:?}", events.recv().await?);
    home.close_window().await;

    // Later: the phone connects with its key for this home.
    let connection = client::connect(&joined.home, joined.key.clone(), &phone).await?;
    println!("panel: {:?}", events.recv().await?);
    let phones = home.phones().await;
    println!(
        "panel: {} phone(s); \"{}\" connected: {}",
        phones.len(),
        phones[0].name,
        phones[0].connected
    );

    // "Remove": its connection ends at once and the next one is refused.
    home.remove_phone(&phones[0].id).await?;
    println!("phone: {}", connection.closed().await);
    let again = client::connect(&joined.home, joined.key, &phone).await;
    println!("phone, trying again: {:?}", again.err());

    home.shutdown().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
