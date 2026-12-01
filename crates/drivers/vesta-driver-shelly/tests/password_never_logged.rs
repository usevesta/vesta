//! The device's password never reaches the log: not when it is right, not
//! when it is wrong, not when the panel's search asks for it, over plain
//! HTTP or over HTTPS. A device whose key changed, or that asks for HTTPS
//! with no key noted, is said in words a person can act on. Nor does a
//! Bluetooth sensor's encryption key, even from a device that shows it
//! (the documentation says none does), and it never reaches the sensor's
//! entry. Alone in its own test binary, so that every log line of every
//! task is captured (a scoped subscriber misses lines when other tests run
//! beside it).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::timeout;
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountProvider, AvailabilityChange, BusEvent, Command, DeviceConfig, DeviceDriver, DeviceId,
    EndpointId, EventSink, OnOffCommand, async_trait,
};
use vesta_driver_shelly::blu::{BluAddr, BluConfig, BluDriver, BluPairing, Hearing, Part};
use vesta_driver_shelly::discovery::{Finder, Heard};
use vesta_driver_shelly::mock::{DOOR, MockDevice, MockShelly};
use vesta_driver_shelly::{Component, Https, Password, ShellyConfig, ShellyDevices, ShellyDriver};

const SECRET: &str = "hunter2-SECRET";
/// A sensor's AES key, as 32 hex digits ("BTHomeDevice" settings, `key`).
const KEY: &str = "feedfacefeedfacefeedfacefeedface";

/// A writer that keeps what the log says.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Fixed(Vec<Heard>);

#[async_trait]
impl Finder for Fixed {
    async fn find(&self, _within: Duration) -> Vec<Heard> {
        self.0.clone()
    }
}

/// A protected device that hears the door, and the door's own driver.
async fn hear_the_door(mock: &MockShelly) {
    let mut config = ShellyConfig::new(mock.host(), vec![Component::Switch { id: 0, power: true }]);
    config.device_id = Some(mock.id());
    config.password = Some(Password::new(SECRET));
    config.rediscover = false;
    config.request_timeout_ms = 500;
    let hearing = Hearing::new();
    let gateway = Arc::new(ShellyDriver::with_hearing(config, Arc::clone(&hearing)).unwrap());
    let door = Arc::new(
        BluDriver::new(
            BluConfig {
                addr: BluAddr::parse(DOOR).unwrap(),
                model: Some(2),
                parts: vec![Part::Contact, Part::Battery],
                max_silence_s: None,
            },
            hearing,
        )
        .unwrap(),
    );
    let (tx, _gateway_events) = mpsc::channel(64);
    let sink = EventSink::new(DeviceId::new("gateway").unwrap(), tx);
    let looping = Arc::clone(&gateway);
    let gateway_task = tokio::spawn(async move { looping.run(sink).await });
    let (tx, mut events) = mpsc::channel(64);
    let sink = EventSink::new(DeviceId::new("door").unwrap(), tx);
    let looping = Arc::clone(&door);
    let door_task = tokio::spawn(async move { looping.run(sink).await });
    loop {
        let event = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(event, BusEvent::State(_)) {
            break;
        }
    }
    tracing::info!(?door, "the door is heard");
    gateway_task.abort();
    door_task.abort();
}

/// Its entry: plain HTTP, or HTTPS to its key as it is now.
fn https_of(mock: &MockShelly) -> Option<Https> {
    Some(Https::new(mock.key_pin()?, mock.https_port()?))
}

async fn run_for_a_while(mock: &MockShelly, password: Option<&str>) {
    run_pinned(mock, password, https_of(mock)).await;
}

async fn run_pinned(mock: &MockShelly, password: Option<&str>, https: Option<Https>) {
    let mut config = ShellyConfig::new(mock.host(), vec![Component::Switch { id: 0, power: true }]);
    config.device_id = Some(mock.id());
    config.password = password.map(Password::new);
    config.https = https;
    config.rediscover = false;
    config.poll_interval_ms = 1_000;
    config.request_timeout_ms = 500;
    let driver = Arc::new(ShellyDriver::new(config).unwrap());
    assert!(!format!("{driver:?}").contains("SECRET"));
    let (tx, mut events) = mpsc::channel(64);
    let sink = EventSink::new(DeviceId::new("plug").unwrap(), tx);
    let looping = Arc::clone(&driver);
    let task = tokio::spawn(async move { looping.run(sink).await });
    if password == Some(SECRET) {
        loop {
            let event = timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(
                event,
                BusEvent::Availability(AvailabilityChange { online: true, .. })
            ) {
                break;
            }
        }
        driver
            .execute(&EndpointId::main(), Command::OnOff(OnOffCommand::On))
            .await
            .unwrap();
    } else {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            driver
                .execute(&EndpointId::main(), Command::OnOff(OnOffCommand::Off))
                .await
                .is_err()
        );
    }
    task.abort();
}

/// `current_thread`: every task logs on this thread, to this subscriber.
#[tokio::test]
async fn the_password_is_never_logged() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let mock = MockShelly::start(MockDevice::plug().with_password(SECRET))
        .await
        .unwrap();
    run_for_a_while(&mock, Some(SECRET)).await;
    run_for_a_while(&mock, Some("wrong-SECRET-guess")).await;
    run_for_a_while(&mock, None).await;

    // And through the panel's search, with a wrong and a right answer.
    let heard = Heard {
        ip: std::net::Ipv4Addr::LOCALHOST,
        port: mock.addr().port(),
    };
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![heard])))
        .with_waits(Duration::from_millis(10), Duration::from_millis(500));
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let mut step = flow.step().await;
    while matches!(step, FlowStep::Working { .. }) {
        tokio::time::sleep(Duration::from_millis(10)).await;
        step = flow.step().await;
    }
    assert!(matches!(step, FlowStep::Ask { .. }), "{step:?}");
    assert!(flow.answer("wrong-SECRET-guess").await.is_err());
    flow.answer(SECRET).await.unwrap();
    let FlowStep::Review { found } = flow.step().await else {
        panic!("expected the list");
    };
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    tracing::info!(?entries, ?found, "what was added");

    // A protected device that hears an encrypted sensor, and shows its key.
    let gateway = MockShelly::start(
        MockDevice::gateway()
            .with_password(SECRET)
            .with_shown_key(DOOR, KEY),
    )
    .await
    .unwrap();
    hear_the_door(&gateway).await;
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![Heard {
        ip: std::net::Ipv4Addr::LOCALHOST,
        port: gateway.addr().port(),
    }])))
    .with_waits(Duration::from_millis(10), Duration::from_millis(500));
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let mut step = flow.step().await;
    while matches!(step, FlowStep::Working { .. }) {
        tokio::time::sleep(Duration::from_millis(10)).await;
        step = flow.step().await;
    }
    assert!(matches!(step, FlowStep::Ask { .. }), "{step:?}");
    flow.answer(SECRET).await.unwrap();
    let FlowStep::Review { found } = flow.step().await else {
        panic!("expected the list");
    };
    let door = found
        .iter()
        .find(|thing| thing.name == "Front door")
        .expect("the door is offered");
    let entries = flow.finish(std::slice::from_ref(&door.id)).await.unwrap();
    assert_eq!(entries.len(), 2, "the door and the device that hears it");
    tracing::info!(?entries, ?found, "the sensor was added");
    let written = serde_json::to_string(&entries).unwrap();
    assert!(!written.contains(KEY), "{written}");
    assert!(
        written.contains(SECRET),
        "the device's own entry keeps its password"
    );

    // The same over HTTPS: a device from the factory with 2.0.0, found by
    // the search, then run with the right password, a wrong one, none.
    let secure = MockShelly::start(MockDevice::plug().factory_2().with_password(SECRET))
        .await
        .unwrap();
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![Heard {
        ip: std::net::Ipv4Addr::LOCALHOST,
        port: secure.addr().port(),
    }])))
    .with_waits(Duration::from_millis(10), Duration::from_millis(500));
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let mut step = flow.step().await;
    while matches!(step, FlowStep::Working { .. }) {
        tokio::time::sleep(Duration::from_millis(10)).await;
        step = flow.step().await;
    }
    assert!(matches!(step, FlowStep::Ask { .. }), "{step:?}");
    assert!(flow.answer("wrong-SECRET-guess").await.is_err());
    flow.answer(SECRET).await.unwrap();
    let FlowStep::Review { found } = flow.step().await else {
        panic!("expected the list");
    };
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    tracing::info!(?entries, "added over HTTPS");
    run_for_a_while(&secure, Some(SECRET)).await;
    run_for_a_while(&secure, Some("wrong-SECRET-guess")).await;
    // Its key changes: refused, in words.
    let noted = https_of(&secure);
    secure.change_key().unwrap();
    run_pinned(&secure, Some("wrong-SECRET-guess"), noted).await;
    // A device that asks for HTTPS, with an entry that has no key for it.
    let unnoted = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    let mut config = ShellyConfig::new(
        unnoted.host(),
        vec![Component::Switch { id: 0, power: true }],
    );
    config.device_id = Some(unnoted.id());
    config.request_timeout_ms = 500;
    let driver = Arc::new(ShellyDriver::new(config).unwrap());
    let (tx, _events) = mpsc::channel(64);
    let sink = EventSink::new(DeviceId::new("unnoted").unwrap(), tx);
    let looping = Arc::clone(&driver);
    let task = tokio::spawn(async move { looping.run(sink).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    task.abort();

    // Pairing a new sensor through a protected device (looking for it on
    // a push channel of its own, then adding it over HTTP).
    let nearby = MockShelly::start(MockDevice::gateway_with_new_sensors().with_password(SECRET))
        .await
        .unwrap();
    let home: DeviceConfig = serde_json::from_value(serde_json::json!({
        "id": "hall_switch", "name": "Hall switch", "driver": "shelly",
        "config": { "host": nearby.host(), "device_id": nearby.id(), "password": SECRET,
                    "components": [{ "type": "switch", "id": 0, "power": true }] }
    }))
    .unwrap();
    let pairing =
        BluPairing::new().with_waits(Duration::from_millis(500), 1, Duration::from_millis(300));
    let mut flow = pairing.begin(vec![home]).await.unwrap();
    let mut step = flow.step().await;
    while matches!(step, FlowStep::Working { .. }) {
        tokio::time::sleep(Duration::from_millis(10)).await;
        step = flow.step().await;
    }
    let FlowStep::Review { found } = step else {
        panic!("expected the list, got {step:?}");
    };
    let ht = found
        .iter()
        .find(|thing| thing.name == "Shelly BLU HT")
        .expect("the new sensor is offered");
    let paired = flow.finish(std::slice::from_ref(&ht.id)).await.unwrap();
    tracing::info!(?paired, ?found, "the sensor was paired");
    assert!(!serde_json::to_string(&paired).unwrap().contains(SECRET));

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for expected in [
        "added over HTTPS",
        "another key than the one noted when it was added",
        "asks for a secure connection and the home has no key noted for it",
        "remove it from the home and add it again from the panel",
        "the Shelly device answers",
        "did not accept the password",
        "has a password and none is set",
        "what was added",
        "the Bluetooth sensor is heard",
        "the door is heard",
        "the sensor was added",
        "a Shelly device looked for sensors nearby",
        "a Bluetooth sensor was paired with a Shelly device",
        "the sensor was paired",
    ] {
        assert!(
            log.contains(expected),
            "`{expected}` is not in the log:\n{log}"
        );
    }
    assert!(!log.contains("SECRET"), "{log}");
    assert!(!log.contains("feedface"), "{log}");
}
