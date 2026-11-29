//! Developer loop: join a home from a pairing link, as a phone would after
//! scanning the QR code, then connect once to prove the key works.
//!
//! ```sh
//! cargo run -p vesta-link --features client --example join -- <dir for this phone's keys>
//! ```
//!
//! The link is read from standard input (it holds a secret: keep it out of
//! the shell history and the process list). The key lands in the given
//! directory as a `0600` file; real apps use the OS keystore.

use std::io::BufRead;

use vesta_link::client::{self, ClientOptions, FileKeyStore, KeyStore};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: join <dir for this phone's keys>   (the link is read from stdin)")?;
    let name = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "Developer's computer".to_owned());

    eprintln!("Paste the pairing link and press Enter:");
    let mut link = String::new();
    std::io::stdin().lock().read_line(&mut link)?;

    let options = ClientOptions::default();
    let joined = client::pair(link.trim(), &name, &options).await?;
    let keys = FileKeyStore::new(&dir);
    keys.save(&joined.home.hub, &joined.key)?;
    println!(
        "\"{}\" is ready ({:?}{})",
        joined.home.home_name,
        joined.home.role,
        joined
            .home
            .expires_at
            .map(|until| format!(" until {until}"))
            .unwrap_or_default()
    );

    let connection = client::connect(&joined.home, joined.key, &options).await?;
    println!("connected to the home with this computer's key");
    connection.close().await;
    Ok(())
}
