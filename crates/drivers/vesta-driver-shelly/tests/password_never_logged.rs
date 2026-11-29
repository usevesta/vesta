//! The device's password never reaches the log: not when it is right, not
//! when it is wrong, not when the panel's search asks for it. Alone in its
//! own test binary, so that every log line of every task is captured (a
//! scoped subscriber misses lines when other tests run beside it).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::timeout;
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountProvider, AvailabilityChange, BusEvent, Command, DeviceDriver, DeviceId, EndpointId,
    EventSink, OnOffCommand, async_trait,
};
use vesta_driver_shelly::discovery::{Finder, Heard};
use vesta_driver_shelly::mock::{MockDevice, MockShelly};
use vesta_driver_shelly::{Component, Password, ShellyConfig, ShellyDevices, ShellyDriver};

const SECRET: &str = "hunter2-SECRET";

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

async fn run_for_a_while(mock: &MockShelly, password: Option<&str>) {
    let mut config = ShellyConfig::new(mock.host(), vec![Component::Switch { id: 0, power: true }]);
    config.device_id = Some(mock.id());
    config.password = password.map(Password::new);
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

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for expected in [
        "the Shelly device answers",
        "did not accept the password",
        "has a password and none is set",
        "what was added",
    ] {
        assert!(
            log.contains(expected),
            "`{expected}` is not in the log:\n{log}"
        );
    }
    assert!(!log.contains("SECRET"), "{log}");
}
