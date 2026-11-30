//! A hub for looking at the V2C screens in a browser, with nothing real:
//! everything it talks to is pretend and on `127.0.0.1`.
//! - **A charger already in the home** ("Car charger", no key yet), to see
//!   its settings: solar panels, a battery, the key.
//! - **A second charger** for "Connect an app" → V2C to find, with its
//!   optional key step.
//! - **A pretend V2C cloud**: it takes the key `demo-key-1234` and refuses
//!   any other, and answers `no-internet` as if the home had no internet.
//!   It holds the charger's timers: the charging hours read and saved from
//!   the panel go to it, never to V2C. Its second timer is set (Saturday
//!   and Sunday, 10:00 to 16:30), as if on V2C's website, to see hours set
//!   elsewhere.
//!
//! The hub has sign-in off, keeps its things in `<dir>/config.json` and
//! serves the panel from `<ui>`. With `with-key`, the charger starts with
//! the key, so its hours can be opened at once:
//!
//! ```sh
//! cd web && pnpm build && cd ..
//! cargo run -p vesta-drivers --features v2c --example v2c_panel -- 18999 web/dist /tmp/v2c-panel [with-key]
//! ```
//!
//! For development only: never a way to reach a real charger or V2C's cloud.

// An example: a broken set-up is said loudly.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use vesta_core::{Dashboard, HubConfig};
use vesta_driver_v2c::mock::{MockCharger, MockCloud};
use vesta_driver_v2c::{DRIVER, V2cChargers, V2cDriver, V2cSettings};
use vesta_drivers::Registry;
use vesta_hub::{ApiAuth, Hub, HubOptions, JsonConfigStore, StateStorage, UiFiles, bind_loopback};

const KEY: &str = "demo-key-1234";

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let usage = "usage: v2c_panel <port> <web/dist> <dir> [with-key]";
    let port: u16 = args.next().expect(usage).parse().expect(usage);
    let ui = PathBuf::from(args.next().expect(usage));
    let dir = PathBuf::from(args.next().expect(usage));
    let with_key = match args.next().as_deref() {
        None => false,
        Some("with-key") => true,
        Some(_) => panic!("{usage}"),
    };
    std::fs::create_dir_all(&dir).unwrap();

    let home_charger = MockCharger::start(MockCharger::sample()).await;
    let mut other = MockCharger::sample();
    other["ID"] = json!("DEF456");
    other["ChargeState"] = json!(0);
    other["ChargePower"] = json!(0.0);
    let new_charger = MockCharger::start(other).await;
    let cloud = MockCloud::start(KEY).await;
    cloud.answer("no-internet", 503);
    cloud.set_reported(json!({
        "hourstart_01": "10", "minutestart_01": "0", "hourend_01": "16", "minuteend_01": "30",
        "daysofweek_01": "67"
    }));
    let mut charger_config = json!({ "host": home_charger.host(), "charger_id": "ABC123" });
    if with_key {
        charger_config["cloud_api_key"] = json!(KEY);
    }

    let config = json!({
        "schema_version": 1,
        "home_name": "Casa de prueba",
        "devices": [{
            "id": "car_charger", "name": "Car charger", "room": "garage", "driver": "v2c",
            "config": charger_config
        }]
    });
    let path = dir.join("config.json");
    std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    let dashboard: Value = json!({
        "schema_version": 1,
        "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
        "kiosk": { "screensaver_timeout_sec": 3600 },
        "pages": [{ "id": "energy", "title": "Energy", "icon": "ev_charger", "grid_columns": 4,
            "widgets": [{ "type": "ev-charger", "target": "car_charger/charger", "col_span": 4, "row_span": 1 }] }]
    });

    let mut registry = Registry::builtin();
    // Every V2C driver this hub builds talks to the pretend cloud, never
    // to V2C's: also once the key is put in from the panel.
    let base = cloud.base();
    registry.register(DRIVER, move |config, context| {
        let driver: Arc<dyn vesta_core::DeviceDriver> =
            Arc::new(V2cDriver::with_cloud(config, context, &base)?);
        Ok(driver)
    });
    registry.register_settings("v2c", Arc::new(V2cSettings::with_cloud(&cloud.base())));
    let v2c = V2cChargers::only([home_charger.addr(), new_charger.addr()])
        .with_waits(Duration::from_millis(300), Duration::from_secs(2))
        .with_cloud(&cloud.base());
    let hub = Hub::start(
        &HubConfig::from_json(&config.to_string()).unwrap(),
        Dashboard::from_json(&dashboard.to_string()).unwrap(),
        &registry,
        HubOptions {
            auth: ApiAuth::Disabled,
            ui: Some(Arc::new(UiFiles::load_dir(&ui).expect("the built panel"))),
            driver_state: StateStorage::Dir(dir.join("state")),
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
    .with_config_store(JsonConfigStore::new(&path))
    .with_accounts(vec![Arc::new(v2c)]);
    let listener = bind_loopback(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .unwrap();
    println!("ready on http://127.0.0.1:{port}/");
    hub.serve(listener, std::future::pending()).await.unwrap();
}
