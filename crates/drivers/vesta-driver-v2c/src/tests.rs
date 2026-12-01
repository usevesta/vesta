//! The driver against a mocked charger: a small HTTP server on loopback that
//! answers `RealTimeData` like the real one, records every write and can be
//! made slow, failing or forgetful. Nothing here talks to real hardware.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use vesta_core::{
    AvailabilityChange, BusEvent, CapabilityState, DeviceId, EvChargeMode, EvChargerState,
    EvChargerStatus, MemoryState, StateChange, Weekday,
};

use super::*;

pub(crate) use crate::mock::MockCharger as Mock;

pub(crate) fn sample() -> Value {
    Mock::sample()
}

fn fast_timing() -> Timing {
    Timing {
        poll: Duration::from_millis(60),
        request_timeout: Duration::from_millis(300),
        max_backoff: Duration::from_millis(150),
        offline_after: 3,
        rediscover_after: Duration::from_millis(100),
        rescan_every: Duration::from_secs(5),
        probe_timeout: Duration::from_millis(300),
        write_spacing: Duration::from_millis(5),
        command_budget: Duration::from_millis(1_500),
        cloud_timeout: Duration::from_millis(400),
        schedule_budget: Duration::from_millis(3_000),
        read_every: Duration::from_millis(400),
        read_back_every: Duration::from_millis(50),
        read_back_for: Duration::from_millis(300),
    }
}

/// Nobody listens here: a driver built with it never reaches a cloud.
const NO_CLOUD: &str = "http://127.0.0.1:9";

fn driver_with(config: Value, scan: Scan) -> Arc<V2cDriver> {
    driver_with_cloud(config, scan, NO_CLOUD)
}

fn driver_with_cloud(config: Value, scan: Scan, cloud: &str) -> Arc<V2cDriver> {
    driver_full(
        config,
        scan,
        cloud,
        fast_timing(),
        DriverContext::in_memory(),
    )
}

fn driver_full(
    config: Value,
    scan: Scan,
    cloud: &str,
    timing: Timing,
    context: DriverContext,
) -> Arc<V2cDriver> {
    let config = V2cConfig::from_value(&config).unwrap();
    Arc::new(V2cDriver::build(config, timing, scan, cloud, context).unwrap())
}

fn driver(config: Value) -> Arc<V2cDriver> {
    driver_with(config, Scan::Fixed(Vec::new()))
}

struct Running {
    rx: mpsc::Receiver<BusEvent>,
    task: JoinHandle<Result<(), DriverError>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Running {
    async fn next(&mut self) -> BusEvent {
        timeout(Duration::from_secs(10), self.rx.recv())
            .await
            .expect("driver went quiet")
            .expect("driver stopped")
    }

    /// The next state for `endpoint`, skipping everything else.
    async fn state_of(&mut self, endpoint: &str) -> CapabilityState {
        loop {
            if let BusEvent::State(StateChange { target, state }) = self.next().await
                && target.endpoint().as_str() == endpoint
            {
                return state;
            }
        }
    }

    async fn charger(&mut self) -> EvChargerState {
        match self.state_of("charger").await {
            CapabilityState::EvCharger(state) => state,
            other => panic!("expected the charger, got {other:?}"),
        }
    }

    async fn availability(&mut self) -> bool {
        loop {
            if let BusEvent::Availability(AvailabilityChange { online, .. }) = self.next().await {
                return online;
            }
        }
    }

    /// Everything published within `wait`.
    async fn drain(&mut self, wait: Duration) -> Vec<BusEvent> {
        let mut events = Vec::new();
        while let Ok(Some(event)) = timeout(wait, self.rx.recv()).await {
            events.push(event);
        }
        events
    }
}

fn run(driver: &Arc<V2cDriver>) -> Running {
    let (tx, rx) = mpsc::channel(256);
    let sink = EventSink::new(DeviceId::new("car_charger").unwrap(), tx);
    let driver = Arc::clone(driver);
    let task = tokio::spawn(async move { driver.run(sink).await });
    Running { rx, task }
}

fn ev(cmd: EvChargerCommand) -> Command {
    Command::EvCharger(cmd)
}

fn charger_ep() -> EndpointId {
    EndpointId::new("charger").unwrap()
}

/// A port nobody listens on, so connecting is refused at once, and that no
/// test's mock charger can be given. Mocks bind `127.0.0.1:0`, so the
/// system picks their ports from its range for that (from 32768 on Linux,
/// 49152 on macOS); this picks one below it, free when chosen. A port the
/// system picked and freed again could be handed to another test's mock
/// starting meanwhile (tests run in parallel), which then answered at the
/// "dead" address: `does_not_look_elsewhere_without_knowing_the_charger`
/// failed now and then.
pub(crate) async fn dead_host() -> String {
    const FIRST: usize = 20_000;
    const SPAN: usize = 10_000;
    // Another test run on this machine at the same time starts elsewhere.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let offset = std::process::id() as usize;
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let port = u16::try_from(FIRST + (offset + n) % SPAN).unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpListener::bind(addr).is_ok() {
            return addr.to_string();
        }
    }
    panic!("no free port below the system's range for 127.0.0.1:0");
}

// ---------------------------------------------------------------------------
// Description
// ---------------------------------------------------------------------------

#[test]
fn describes_the_charger_and_the_meters_it_was_told_about() {
    let ids = |config: Value| {
        driver(config)
            .describe()
            .endpoints
            .into_iter()
            .map(|e| (e.id.as_str().to_owned(), e.endpoint_type))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(json!({ "host": "192.0.2.10" })),
        [
            ("charger".to_owned(), EndpointType::EvCharger),
            ("grid".to_owned(), EndpointType::Meter),
            ("house".to_owned(), EndpointType::Meter),
        ]
    );
    assert_eq!(
        ids(json!({ "host": "192.0.2.10", "meters": { "solar": true, "battery": true } })).len(),
        5
    );
    assert_eq!(
        ids(json!({ "host": "192.0.2.10", "meters": { "grid": false, "house": false } })),
        [("charger".to_owned(), EndpointType::EvCharger)]
    );

    let endpoints =
        driver(json!({ "host": "192.0.2.10", "meters": { "solar": true, "battery": true } }))
            .describe()
            .endpoints;
    let roles: Vec<_> = endpoints[1..]
        .iter()
        .map(|e| e.capabilities.power_meter.as_ref().unwrap().features)
        .map(|f| (f.role, f.bidirectional))
        .collect();
    assert_eq!(
        roles,
        [
            (MeterRole::Grid, true),
            (MeterRole::House, false),
            (MeterRole::Solar, false),
            (MeterRole::Battery, true),
        ]
    );
}

#[test]
fn the_config_example_builds_a_charger() {
    let example: Value =
        serde_json::from_str(include_str!("../../../../config.example.json")).unwrap();
    let devices = example["devices"].as_array().unwrap();
    let chargers: Vec<_> = devices.iter().filter(|d| d["driver"] == "v2c").collect();
    assert_eq!(chargers.len(), 1);
    let driver =
        V2cDriver::from_config(&chargers[0]["config"], &DriverContext::in_memory()).unwrap();
    assert_eq!(driver.config().host, "192.0.2.10");
    assert_eq!(driver.describe().endpoints.len(), 3);
}

#[test]
fn features_are_honest() {
    let features = |config: Value| {
        driver(config).describe().endpoints[0]
            .capabilities
            .ev_charger
            .clone()
            .unwrap()
            .features
    };
    let plain = features(json!({ "host": "192.0.2.10" }));
    assert_eq!((plain.min_current_a, plain.max_current_a), (6.0, 32.0));
    assert!(plain.pause && plain.adjustable_current && plain.lock && plain.schedule);
    assert!(plain.modes.is_empty(), "solar modes need solar panels");

    let solar = features(json!({ "host": "192.0.2.10", "meters": { "solar": true } }));
    assert_eq!(
        solar.modes,
        [
            EvChargeMode::Manual,
            EvChargeMode::Solar,
            EvChargeMode::SolarGrid
        ]
    );

    let monitoring =
        features(json!({ "host": "192.0.2.10", "read_only": true, "meters": { "solar": true } }));
    assert!(!monitoring.pause && !monitoring.adjustable_current);
    assert!(!monitoring.lock && !monitoring.schedule);
    assert!(monitoring.modes.is_empty());
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reports_the_charger_and_only_publishes_changes() {
    let mock = Mock::start(sample()).await;
    let charger = driver(json!({ "host": mock.host() }));
    let mut running = run(&charger);

    assert!(running.availability().await);
    let state = running.charger().await;
    assert_eq!(state.status, EvChargerStatus::Charging);
    assert_eq!(state.power_w, 5092.0);
    assert_eq!(state.current_a, 23.0);
    match running.state_of("grid").await {
        CapabilityState::PowerMeter(grid) => {
            assert_eq!(grid.power_w, 5739.0);
            assert_eq!(grid.limit_w, Some(5700.0));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        running.state_of("house").await,
        CapabilityState::PowerMeter(_)
    ));

    // Same readings: nothing new, though the charger keeps being read.
    let reads = mock.reads();
    assert!(running.drain(Duration::from_millis(250)).await.is_empty());
    assert!(mock.reads() > reads);

    // One change: only that endpoint.
    mock.set("HousePower", json!(5800.0));
    let events = running.drain(Duration::from_millis(250)).await;
    assert_eq!(events.len(), 1, "{events:?}");
    match &events[0] {
        BusEvent::State(change) => assert_eq!(change.target.endpoint().as_str(), "house"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn meter_errors_hide_the_meters_but_not_the_charger() {
    let mut data = sample();
    data["SlaveError"] = json!(5);
    let mock = Mock::start(data).await;
    let charger = driver(json!({ "host": mock.host() }));
    let mut running = run(&charger);
    assert!(running.availability().await);
    let events = running.drain(Duration::from_millis(250)).await;
    let endpoints: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            BusEvent::State(change) => Some(change.target.endpoint().as_str().to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(endpoints, ["charger"]);
}

#[tokio::test]
async fn goes_offline_after_failures_and_recovers_by_itself() {
    let mock = Mock::start(sample()).await;
    let charger = driver(json!({ "host": mock.host() }));
    let mut running = run(&charger);
    assert!(running.availability().await);

    // One dropped answer is not enough (the Wi-Fi extender drops now and
    // then)...
    mock.set_failing(true);
    tokio::time::sleep(Duration::from_millis(80)).await;
    mock.set_failing(false);
    let quiet = running.drain(Duration::from_millis(200)).await;
    assert!(
        quiet
            .iter()
            .all(|event| !matches!(event, BusEvent::Availability(_))),
        "{quiet:?}"
    );

    // ...three in a row are.
    mock.set_failing(true);
    assert!(!running.availability().await);
    mock.set_failing(false);
    assert!(running.availability().await);
    assert!(mock.reads() > 4);
}

#[tokio::test]
async fn slow_answers_time_out() {
    let mock = Mock::start(sample()).await;
    mock.set_delay(800);
    let charger = driver(json!({ "host": mock.host() }));
    let mut running = run(&charger);
    // Never online while every answer is too slow.
    assert!(running.drain(Duration::from_millis(1_000)).await.is_empty());
    mock.set_delay(0);
    assert!(running.availability().await);
}

#[tokio::test]
async fn a_different_charger_at_the_same_address_is_not_ours() {
    let mock = Mock::start(sample()).await;
    let charger =
        driver(json!({ "host": mock.host(), "charger_id": "OTHER9", "rediscover": false }));
    let mut running = run(&charger);
    assert!(running.drain(Duration::from_millis(400)).await.is_empty());
    assert!(mock.reads() >= 2);
    // Never controlled either.
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Pause))
            .await,
        Err(DriverError::Offline)
    ));
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn stops_controlling_when_another_charger_takes_the_address() {
    let (mock, charger, mut running) = connected(json!({}), sample()).await;
    mock.set("ID", json!("XYZ789"));
    // The next reading is refused...
    let reads = mock.reads();
    while mock.reads() < reads + 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // ...and so are commands, at once.
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Pause))
            .await,
        Err(DriverError::Offline)
    ));
    assert!(mock.writes().is_empty());
    assert!(!running.availability().await);
}

#[tokio::test]
async fn finds_the_charger_at_its_new_address() {
    let ours = Mock::start(sample()).await;
    let mut other = sample();
    other["ID"] = json!("XYZ789");
    let stranger = Mock::start(other).await;
    let old = dead_host().await;
    let candidates = vec![
        Address::parse(&dead_host().await).unwrap(),
        Address::parse(&stranger.host()).unwrap(),
        Address::parse(&ours.host()).unwrap(),
    ];
    let charger = driver_with(
        json!({ "host": old, "charger_id": "ABC123" }),
        Scan::Fixed(candidates),
    );
    let mut running = run(&charger);
    assert!(running.availability().await);
    assert_eq!(charger.address().to_string(), ours.host());
    assert!(stranger.reads() >= 1);
    assert_eq!(running.charger().await.status, EvChargerStatus::Charging);
    // It never wrote anything while looking.
    assert!(ours.writes().is_empty() && stranger.writes().is_empty());
}

#[tokio::test]
async fn does_not_look_elsewhere_without_knowing_the_charger() {
    let stranger = Mock::start(sample()).await;
    let charger = driver_with(
        json!({ "host": dead_host().await }),
        Scan::Fixed(vec![Address::parse(&stranger.host()).unwrap()]),
    );
    let mut running = run(&charger);
    assert!(running.drain(Duration::from_millis(500)).await.is_empty());
    assert_eq!(stranger.reads(), 0);
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// A running driver connected to a mock, past its first reading.
async fn connected(config: Value, data: Value) -> (Mock, Arc<V2cDriver>, Running) {
    let mock = Mock::start(data).await;
    let mut config = config;
    config["host"] = json!(mock.host());
    let charger = driver(config);
    let mut running = run(&charger);
    assert!(running.availability().await);
    running.charger().await;
    (mock, charger, running)
}

#[tokio::test]
async fn every_command_sends_exactly_its_write() {
    let mut data = sample();
    data["PauseDynamic"] = json!(1); // the charger does not set the current itself
    data["DynamicPowerMode"] = json!(4);
    let (mock, charger, _running) = connected(json!({ "meters": { "solar": true } }), data).await;
    let cases = [
        (EvChargerCommand::Pause, "/write/Paused=1"),
        (EvChargerCommand::Resume, "/write/Paused=0"),
        (EvChargerCommand::Lock, "/write/Locked=1"),
        (EvChargerCommand::Unlock, "/write/Locked=0"),
        (
            EvChargerCommand::SetSchedule { enabled: false },
            "/write/Timer=0",
        ),
        (
            EvChargerCommand::SetSchedule { enabled: true },
            "/write/Timer=1",
        ),
        (
            EvChargerCommand::SetCurrent { amps: 16.0 },
            "/write/Intensity=16",
        ),
        (
            EvChargerCommand::SetCurrent { amps: 40.0 },
            "/write/Intensity=30",
        ),
        (
            EvChargerCommand::SetCurrent { amps: 2.0 },
            "/write/Intensity=6",
        ),
        (
            EvChargerCommand::SetCurrent { amps: 9.6 },
            "/write/Intensity=10",
        ),
        (
            EvChargerCommand::SetMode {
                mode: EvChargeMode::Solar,
            },
            "/write/DynamicPowerMode=3",
        ),
        (
            EvChargerCommand::SetMode {
                mode: EvChargeMode::SolarGrid,
            },
            "/write/DynamicPowerMode=2",
        ),
        (
            EvChargerCommand::SetMode {
                mode: EvChargeMode::Manual,
            },
            "/write/DynamicPowerMode=4",
        ),
    ];
    for (i, (cmd, expected)) in cases.into_iter().enumerate() {
        charger
            .execute(&charger_ep(), ev(cmd.clone()))
            .await
            .unwrap();
        let writes = mock.writes();
        assert_eq!(writes.len(), i + 1, "one write per command");
        assert_eq!(writes[i], expected, "{cmd:?}");
    }
}

#[tokio::test]
async fn the_new_state_is_on_screen_before_the_command_returns() {
    let (mock, charger, mut running) = connected(json!({}), sample()).await;
    let reads = mock.reads();
    charger
        .execute(&charger_ep(), ev(EvChargerCommand::Pause))
        .await
        .unwrap();
    assert!(mock.reads() > reads, "read again right after the write");
    let state = running.charger().await;
    assert_eq!(state.status, EvChargerStatus::Paused);
    assert_eq!(state.power_w, 0.0);
}

#[tokio::test]
async fn read_only_never_sends_anything() {
    let (mock, charger, _running) = connected(json!({ "read_only": true }), sample()).await;
    for cmd in [
        EvChargerCommand::Pause,
        EvChargerCommand::Resume,
        EvChargerCommand::SetCurrent { amps: 10.0 },
        EvChargerCommand::SetMode {
            mode: EvChargeMode::Solar,
        },
        EvChargerCommand::Lock,
        EvChargerCommand::Unlock,
        EvChargerCommand::SetSchedule { enabled: false },
        EvChargerCommand::SetChargingSchedule {
            enabled: true,
            windows: vec![night()],
        },
        EvChargerCommand::RefreshChargingSchedule,
    ] {
        assert!(
            matches!(
                charger.execute(&charger_ep(), ev(cmd.clone())).await,
                Err(DriverError::ReadOnly)
            ),
            "{cmd:?}"
        );
    }
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn refuses_what_the_charger_decides_itself() {
    // The real sample: dynamic control on (it sets the current) and the
    // power profiles from its app (mode 0).
    let (mock, charger, _running) =
        connected(json!({ "meters": { "solar": true } }), sample()).await;
    assert!(matches!(
        charger
            .execute(
                &charger_ep(),
                ev(EvChargerCommand::SetCurrent { amps: 16.0 })
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(matches!(
        charger
            .execute(
                &charger_ep(),
                ev(EvChargerCommand::SetMode {
                    mode: EvChargeMode::Solar
                })
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn refuses_modes_it_cannot_offer() {
    let mut data = sample();
    data["DynamicPowerMode"] = json!(4);
    // No solar panels: no solar modes.
    let (mock, charger, _running) = connected(json!({}), data.clone()).await;
    assert!(matches!(
        charger
            .execute(
                &charger_ep(),
                ev(EvChargerCommand::SetMode {
                    mode: EvChargeMode::Solar
                })
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(mock.writes().is_empty());

    let (mock, charger, _running) = connected(json!({ "meters": { "solar": true } }), data).await;
    assert!(matches!(
        charger
            .execute(
                &charger_ep(),
                ev(EvChargerCommand::SetMode {
                    mode: EvChargeMode::Scheduled
                })
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn commands_need_a_reading_and_the_right_endpoint() {
    let charger = driver(json!({ "host": dead_host().await }));
    assert!(matches!(
        charger
            .execute(
                &charger_ep(),
                ev(EvChargerCommand::SetCurrent { amps: 10.0 })
            )
            .await,
        Err(DriverError::Offline)
    ));
    assert!(matches!(
        charger
            .execute(
                &EndpointId::new("grid").unwrap(),
                ev(EvChargerCommand::Pause)
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(matches!(
        charger
            .execute(
                &EndpointId::new("garage").unwrap(),
                ev(EvChargerCommand::Pause)
            )
            .await,
        Err(DriverError::UnknownEndpoint(_))
    ));
    assert!(matches!(
        charger
            .execute(&charger_ep(), Command::OnOff(vesta_core::OnOffCommand::On))
            .await,
        Err(DriverError::Unsupported)
    ));
    // Never read: nothing is sent.
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Pause))
            .await,
        Err(DriverError::Offline)
    ));
}

#[tokio::test]
async fn writes_the_charger_does_not_accept_are_errors() {
    let (mock, charger, _running) = connected(json!({}), sample()).await;
    mock.set_write_reply("ERROR");
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Lock))
            .await,
        Err(DriverError::Protocol(_))
    ));
    mock.set_write_reply("OK");
    mock.set_failing(true);
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Lock))
            .await,
        Err(DriverError::Protocol(_))
    ));
    mock.set_failing(false);
    mock.set_delay(800);
    assert!(matches!(
        charger
            .execute(&charger_ep(), ev(EvChargerCommand::Lock))
            .await,
        Err(DriverError::Timeout)
    ));
}

// ---------------------------------------------------------------------------
// AGENTS.md rule 7: the charger's safety settings are never written
// ---------------------------------------------------------------------------

fn reading(changes: &[(&str, Value)]) -> Reading {
    let mut data = sample();
    for (key, value) in changes {
        data[*key] = value.clone();
    }
    Reading::parse(data.to_string().as_bytes()).unwrap()
}

#[test]
fn no_command_can_touch_the_chargers_safety_settings() {
    let allowed = |path: &str| -> bool {
        let Some((key, value)) = path
            .strip_prefix("/write/")
            .and_then(|kv| kv.split_once('='))
        else {
            return false;
        };
        let Ok(value) = value.parse::<i64>() else {
            return false;
        };
        match key {
            "Paused" | "Locked" | "Timer" => (0..=1).contains(&value),
            "Intensity" => (6..=32).contains(&value),
            "DynamicPowerMode" => (2..=4).contains(&value),
            _ => false,
        }
    };

    let mut commands = vec![
        EvChargerCommand::Pause,
        EvChargerCommand::Resume,
        EvChargerCommand::Lock,
        EvChargerCommand::Unlock,
        EvChargerCommand::SetSchedule { enabled: true },
        EvChargerCommand::SetSchedule { enabled: false },
        // Not local writes at all (see the cloud guard below).
        EvChargerCommand::SetChargingSchedule {
            enabled: true,
            windows: vec![night()],
        },
        EvChargerCommand::RefreshChargingSchedule,
    ];
    for mode in [
        EvChargeMode::Manual,
        EvChargeMode::Solar,
        EvChargeMode::SolarGrid,
        EvChargeMode::Scheduled,
    ] {
        commands.push(EvChargerCommand::SetMode { mode });
    }
    for tenth in -500..=1_000 {
        commands.push(EvChargerCommand::SetCurrent {
            amps: f64::from(tenth) / 10.0,
        });
    }
    for amps in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::MIN,
    ] {
        commands.push(EvChargerCommand::SetCurrent { amps });
    }

    let mut sent = 0;
    for solar in [false, true] {
        let charger = driver(json!({ "host": "192.0.2.10", "meters": { "solar": solar } }));
        for dynamic in [0, 1] {
            for pause_dynamic in [0, 1] {
                for mode in -1..=8 {
                    for (min, max) in [(6, 30), (0, 99), (20, 10), (-1, -1)] {
                        *lock(&charger.last) = Some(reading(&[
                            ("Dynamic", json!(dynamic)),
                            ("PauseDynamic", json!(pause_dynamic)),
                            ("DynamicPowerMode", json!(mode)),
                            ("MinIntensity", json!(min)),
                            ("MaxIntensity", json!(max)),
                        ]));
                        for cmd in &commands {
                            if let Ok(write) = charger.plan(cmd.clone()) {
                                let path = write.path();
                                assert!(allowed(&path), "{cmd:?} → {path}");
                                sent += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(sent > 10_000, "the guard really ran ({sent} writes)");
}

#[test]
fn the_current_is_only_set_when_the_charger_lets_it() {
    let charger = driver(json!({ "host": "192.0.2.10" }));
    let set = |amps| EvChargerCommand::SetCurrent { amps };
    // Dynamic control modulating: the charger decides.
    *lock(&charger.last) = Some(reading(&[]));
    assert!(matches!(
        charger.plan(set(16.0)),
        Err(DriverError::Unsupported)
    ));
    // Modulation paused (by the household, in the charger's app) or no
    // dynamic control: the setpoint is ours, within its limits.
    *lock(&charger.last) = Some(reading(&[("PauseDynamic", json!(1))]));
    assert_eq!(charger.plan(set(31.0)).unwrap(), Write::Intensity(30));
    *lock(&charger.last) = Some(reading(&[("Dynamic", json!(0))]));
    assert_eq!(charger.plan(set(12.0)).unwrap(), Write::Intensity(12));
}

// ---------------------------------------------------------------------------
// Charging hours, saved through the cloud (mocked: never V2C's real cloud)
// ---------------------------------------------------------------------------

pub(crate) const CLOUD_KEY: &str = "test-key-not-real";

fn window(start: &str, end: &str, days: &[Weekday]) -> ChargingWindow {
    ChargingWindow {
        start: start.parse().unwrap(),
        end: end.parse().unwrap(),
        days: days.to_vec(),
    }
}

fn night() -> ChargingWindow {
    use Weekday::*;
    window(
        "22:00",
        "06:00",
        &[Monday, Tuesday, Wednesday, Thursday, Friday],
    )
}

/// One request the mocked cloud received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CloudCall {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub key: Option<String>,
    pub body: Option<Value>,
}

impl CloudCall {
    pub(crate) fn query(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// How the mocked cloud wraps the object `/device/reported` answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Wrap {
    #[default]
    Plain,
    List,
    Data,
    /// As text inside a JSON string.
    Text,
}

/// A write the mocked cloud accepted: the fields it changes, and when they
/// show in `/device/reported`.
type Pending = (tokio::time::Instant, Vec<(String, Value)>);

#[derive(Default)]
pub(crate) struct CloudState {
    calls: Mutex<Vec<CloudCall>>,
    /// What `/device/reported` answers (the timers, as the cloud names them).
    pub reported: Mutex<Value>,
    /// Timer writes change `reported`, like the real charger.
    pub applies: AtomicBool,
    /// Answer every request with this status instead (0: normal).
    status: AtomicUsize,
    /// Answer `/device/reported` with nothing useful.
    pub silent: AtomicBool,
    /// Answer `/device/reported` with this status instead (0: normal).
    pub reads_status: AtomicUsize,
    /// The `timerId` of the first timer: 0 (ids 0 and 1) or 1 (ids 1 and
    /// 2). Others are refused with 400, or ignored with `ignores_bad_ids`.
    pub first_timer_id: AtomicUsize,
    pub ignores_bad_ids: AtomicBool,
    /// A write shows in `reported` only this long after it was accepted.
    pub lag_ms: AtomicUsize,
    /// A write changes both timers.
    pub writes_both: AtomicBool,
    /// After this many timer writes, the internet is gone: later requests
    /// never get an answer (0: never).
    pub down_after_writes: AtomicUsize,
    timer_writes: AtomicUsize,
    /// Changes accepted but not shown yet, and when they show.
    pending: Mutex<Vec<Pending>>,
    pub wrap: Mutex<Wrap>,
    /// The clock `lag_ms` is measured by: tokio's unless a test gives the
    /// hours check's ([`crate::hours_check::TestClock`]), so the lag and
    /// the tool's reads run on the same time.
    pub clock: Mutex<Option<&'static crate::hours_check::TestClock>>,
}

impl CloudState {
    fn now(&self) -> tokio::time::Instant {
        match *self.clock.lock().unwrap() {
            Some(clock) => clock.now(),
            None => tokio::time::Instant::now(),
        }
    }

    /// Shows `changes` in `reported` `after` from now on this state's
    /// clock: hours saved elsewhere (in V2C's app) that the copy shows late.
    pub(crate) fn show_later(&self, changes: Vec<(String, Value)>, after: Duration) {
        let at = self.now() + after;
        self.pending.lock().unwrap().push((at, changes));
    }
}

pub(crate) struct CloudMock {
    addr: SocketAddr,
    pub state: Arc<CloudState>,
    task: JoinHandle<()>,
}

impl Drop for CloudMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl CloudMock {
    pub(crate) async fn start() -> Self {
        let state = Arc::new(CloudState {
            reported: Mutex::new(json!({
                "programed": 0, "daysofweek_00": "8", "daysofweek_01": "8",
                "hourstart_00": 0, "minutestart_00": 0, "hourend_00": 0, "minuteend_00": 0,
                "hourstart_01": 0, "minutestart_01": 0, "hourend_01": 0, "minuteend_01": 0
            })),
            applies: AtomicBool::new(true),
            ..CloudState::default()
        });
        let app = Router::new()
            .fallback(cloud_handler)
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { addr, state, task }
    }

    pub(crate) fn base(&self) -> String {
        format!("http://{}/kong/v2c_service", self.addr)
    }

    pub(crate) fn calls(&self) -> Vec<CloudCall> {
        self.state.calls.lock().unwrap().clone()
    }

    /// The timers' fields as `/device/reported` shows them now.
    pub(crate) fn reported(&self) -> Value {
        apply_due(&self.state);
        self.state.reported.lock().unwrap().clone()
    }

    pub(crate) fn set_status(&self, status: u16) {
        self.state
            .status
            .store(usize::from(status), Ordering::SeqCst);
    }
}

async fn cloud_handler(
    State(state): State<Arc<CloudState>>,
    method: axum::http::Method,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let query: Vec<(String, String)> = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let path = uri
        .path()
        .trim_start_matches("/kong/v2c_service")
        .to_owned();
    let call = CloudCall {
        method: method.to_string(),
        path: path.clone(),
        query: query.clone(),
        key: headers
            .get("apikey")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
        body: serde_json::from_slice(&body).ok(),
    };
    state.calls.lock().unwrap().push(call.clone());
    let down_after = state.down_after_writes.load(Ordering::SeqCst);
    if down_after > 0 && state.timer_writes.load(Ordering::SeqCst) >= down_after {
        // The internet is gone: no answer, ever.
        tokio::time::sleep(Duration::from_secs(60)).await;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let forced = state.status.load(Ordering::SeqCst);
    if forced != 0 {
        return StatusCode::from_u16(u16::try_from(forced).unwrap())
            .unwrap()
            .into_response();
    }
    if call.key.as_deref() != Some(CLOUD_KEY) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let left = 1000usize.saturating_sub(state.calls.lock().unwrap().len());
    let limits = [
        ("ratelimit-limit", "1000".to_owned()),
        ("ratelimit-remaining", left.to_string()),
    ];
    match (method.as_str(), path.as_str()) {
        ("POST", "/device/timer") => {
            let id = query
                .iter()
                .find(|(k, _)| k == "timerId")
                .and_then(|(_, v)| v.parse::<usize>().ok());
            let first = state.first_timer_id.load(Ordering::SeqCst);
            let slot = id
                .and_then(|id| id.checked_sub(first))
                .filter(|slot| *slot <= 1);
            let (Some(slot), Some(body)) = (slot, call.body) else {
                if id.is_some() && state.ignores_bad_ids.load(Ordering::SeqCst) {
                    return (limits, "Command executed successfully").into_response();
                }
                return StatusCode::BAD_REQUEST.into_response();
            };
            state.timer_writes.fetch_add(1, Ordering::SeqCst);
            if state.applies.load(Ordering::SeqCst) {
                let time = |field: &str| {
                    let text = body[field].as_str().unwrap().to_owned();
                    let (h, m) = text.split_once(':').unwrap();
                    (h.parse::<u8>().unwrap(), m.parse::<u8>().unwrap())
                };
                let (hs, ms) = time("timeStart");
                let (he, me) = time("timeEnd");
                let slots = if state.writes_both.load(Ordering::SeqCst) {
                    vec![0, 1]
                } else {
                    vec![slot]
                };
                let mut changes = Vec::new();
                for slot in slots {
                    changes.push((format!("hourstart_0{slot}"), json!(hs)));
                    changes.push((format!("minutestart_0{slot}"), json!(ms)));
                    changes.push((format!("hourend_0{slot}"), json!(he)));
                    changes.push((format!("minuteend_0{slot}"), json!(me)));
                    changes.push((format!("daysofweek_0{slot}"), body["daysOfWeek"].clone()));
                }
                changes.push(("programed".to_owned(), json!(1)));
                let lag = Duration::from_millis(state.lag_ms.load(Ordering::SeqCst) as u64);
                state
                    .pending
                    .lock()
                    .unwrap()
                    .push((state.now() + lag, changes));
            }
            (limits, "Command executed successfully").into_response()
        }
        ("GET", "/device/reported") => {
            let reads_status = state.reads_status.load(Ordering::SeqCst);
            if reads_status != 0 {
                return StatusCode::from_u16(u16::try_from(reads_status).unwrap())
                    .unwrap()
                    .into_response();
            }
            if state.silent.load(Ordering::SeqCst) {
                return "{}".into_response();
            }
            apply_due(&state);
            let reported = state.reported.lock().unwrap().clone();
            let wrap = *state.wrap.lock().unwrap();
            let body = match wrap {
                Wrap::Plain => reported,
                Wrap::List => json!([reported]),
                Wrap::Data => json!({ "data": reported }),
                Wrap::Text => json!(reported.to_string()),
            };
            (
                limits,
                [("content-type", "application/json")],
                body.to_string(),
            )
                .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Shows the accepted writes whose time has come.
fn apply_due(state: &CloudState) {
    let now = state.now();
    let mut pending = state.pending.lock().unwrap();
    let mut reported = state.reported.lock().unwrap();
    pending.retain(|(at, changes)| {
        if *at > now {
            return true;
        }
        for (key, value) in changes {
            reported[key.as_str()] = value.clone();
        }
        false
    });
}

/// A running driver with a cloud key, connected to a mocked charger and a
/// mocked cloud, past its first reading.
async fn with_cloud(config: Value) -> (Mock, CloudMock, Arc<V2cDriver>, Running) {
    with_cloud_and(config, fast_timing(), DriverContext::in_memory()).await
}

async fn with_cloud_and(
    config: Value,
    timing: Timing,
    context: DriverContext,
) -> (Mock, CloudMock, Arc<V2cDriver>, Running) {
    let mock = Mock::start(sample()).await;
    let cloud = CloudMock::start().await;
    let mut config = config;
    config["host"] = json!(mock.host());
    if config.get("cloud_api_key").is_none() {
        config["cloud_api_key"] = json!(CLOUD_KEY);
    }
    let charger = driver_full(
        config,
        Scan::Fixed(Vec::new()),
        &cloud.base(),
        timing,
        context,
    );
    let mut running = run(&charger);
    assert!(running.availability().await);
    running.charger().await;
    (mock, cloud, charger, running)
}

fn refresh() -> Command {
    ev(EvChargerCommand::RefreshChargingSchedule)
}

/// State kept in memory, shared between a test and its drivers.
fn shared_state() -> (Arc<MemoryState>, DriverContext) {
    let state = Arc::new(MemoryState::new());
    let context = DriverContext::new(Arc::clone(&state) as Arc<dyn vesta_core::DriverState>);
    (state, context)
}

/// The next charger state that carries charging hours.
async fn schedule_of(running: &mut Running) -> ChargingSchedule {
    loop {
        if let Some(schedule) = running.charger().await.charging_schedule {
            return schedule;
        }
    }
}

/// Like the charger's own app changed its timers.
fn set_elsewhere(cloud: &CloudMock, timers: Value) {
    let mut reported = cloud.state.reported.lock().unwrap();
    for (key, value) in timers.as_object().unwrap() {
        reported[key] = value.clone();
    }
}

fn save(enabled: bool, windows: Vec<ChargingWindow>) -> Command {
    ev(EvChargerCommand::SetChargingSchedule { enabled, windows })
}

fn schedule_features(charger: &V2cDriver) -> Option<ChargingScheduleFeatures> {
    charger.describe().endpoints[0]
        .capabilities
        .ev_charger
        .as_ref()
        .unwrap()
        .features
        .charging_schedule
}

#[test]
fn charging_hours_are_editable_only_with_a_cloud_key() {
    let plain = driver(json!({ "host": "192.0.2.10" }));
    assert_eq!(schedule_features(&plain), None, "set in V2C's app");
    let keyed = driver(json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY }));
    let features = schedule_features(&keyed).unwrap();
    assert_eq!(features.max_windows, 1, "the first timer only");
    assert!(features.editable && features.weekdays && features.overnight);
    assert!(
        !features.reports_windows,
        "the local API does not report them"
    );
    assert!(features.saving_needs_internet);
    assert!(features.refreshable, "read from the cloud when asked");
    let watched =
        driver(json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY, "read_only": true }));
    assert_eq!(schedule_features(&watched), None);
    // The key never shows.
    assert!(!format!("{keyed:?}").contains(CLOUD_KEY));
    assert!(!format!("{:?}", keyed.config()).contains(CLOUD_KEY));
}

#[tokio::test]
async fn saves_charging_hours_in_the_charger_through_the_cloud() {
    let (mock, cloud, charger, mut running) = with_cloud(json!({})).await;
    // Daily operation never touches the cloud.
    running.drain(Duration::from_millis(300)).await;
    assert!(cloud.calls().is_empty(), "{:?}", cloud.calls());

    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    let calls = cloud.calls();
    let summary: Vec<(&str, &str)> = calls
        .iter()
        .map(|c| (c.method.as_str(), c.path.as_str()))
        .collect();
    assert_eq!(
        summary,
        [("POST", "/device/timer"), ("GET", "/device/reported")]
    );
    for (call, timer) in calls.iter().zip(["0", ""]) {
        assert_eq!(call.key.as_deref(), Some(CLOUD_KEY));
        assert!(
            call.query
                .contains(&("deviceId".to_owned(), "ABC123".to_owned()))
        );
        if call.path == "/device/timer" {
            assert!(
                call.query
                    .contains(&("timerId".to_owned(), timer.to_owned()))
            );
            // One window, into the first timer only.
            assert_eq!(
                call.body,
                Some(json!({ "timeStart": "22:00", "timeEnd": "06:00", "daysOfWeek": "12345" }))
            );
        }
    }
    // On or off is local.
    assert_eq!(mock.writes(), ["/write/Timer=1"]);
    let state = running.charger().await;
    assert_eq!(state.schedule_enabled, Some(true));
    let schedule = state.charging_schedule.unwrap();
    assert!(schedule.enabled);
    assert_eq!(schedule.windows, [night()]);
    let origin = schedule.origin.unwrap();
    assert_eq!(origin.source, ScheduleSource::Saved);
    assert!(!origin.restored);
}

#[tokio::test]
async fn only_the_first_timer_is_written_and_a_second_set_elsewhere_is_shown() {
    use Weekday::*;
    let (mock, cloud, charger, mut running) = with_cloud(json!({})).await;
    // Two windows would need the second timer: refused before anything is
    // sent.
    let weekend = window("10:00", "16:30", &[Sunday, Saturday]);
    let refused = charger
        .execute(&charger_ep(), save(true, vec![night(), weekend.clone()]))
        .await
        .unwrap_err();
    assert!(matches!(refused, DriverError::Unsupported), "{refused:?}");
    assert!(cloud.calls().is_empty());
    assert!(mock.writes().is_empty());

    // The second timer set elsewhere (on V2C's website, say).
    set_elsewhere(
        &cloud,
        json!({ "hourstart_01": 10, "minutestart_01": 0, "hourend_01": 16, "minuteend_01": 30,
                "daysofweek_01": "67" }),
    );
    charger
        .execute(&charger_ep(), save(false, vec![night()]))
        .await
        .unwrap();
    // One write, to the first timer; the second is as it was.
    let writes: Vec<(String, Option<Value>)> = cloud
        .calls()
        .into_iter()
        .filter(|c| c.method == "POST")
        .map(|c| (c.query("timerId").unwrap().to_owned(), c.body))
        .collect();
    assert_eq!(
        writes,
        [(
            "0".to_owned(),
            Some(json!({ "timeStart": "22:00", "timeEnd": "06:00", "daysOfWeek": "12345" }))
        )]
    );
    assert_eq!(cloud.reported()["daysofweek_01"], json!("67"));
    assert_eq!(cloud.reported()["hourend_01"], json!(16));
    assert_eq!(mock.writes(), ["/write/Timer=0"]);
    // Shown: the saved hours, and the second timer's as set elsewhere.
    let weekend = window("10:00", "16:30", &[Saturday, Sunday]);
    let schedule = loop {
        let schedule = schedule_of(&mut running).await;
        if schedule
            .origin
            .is_some_and(|o| o.source == ScheduleSource::Saved)
        {
            break schedule;
        }
    };
    assert!(!schedule.enabled);
    assert_eq!(schedule.windows, [night()]);
    assert_eq!(schedule.set_elsewhere, std::slice::from_ref(&weekend));

    // Read again: the same. The same hours in both timers show once.
    tokio::time::sleep(fast_timing().read_every).await;
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let known = charger.known_schedule().unwrap();
    assert_eq!(known.windows, [night()]);
    assert_eq!(known.set_elsewhere, [weekend]);
    tokio::time::sleep(fast_timing().read_every).await;
    set_elsewhere(
        &cloud,
        json!({ "hourstart_01": 22, "minutestart_01": 0, "hourend_01": 6, "minuteend_01": 0,
                "daysofweek_01": "12345" }),
    );
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let known = charger.known_schedule().unwrap();
    assert_eq!(known.windows, [night()]);
    assert!(known.set_elsewhere.is_empty());
    // Only the second timer set: the first shows no hours, the second as
    // set elsewhere.
    tokio::time::sleep(fast_timing().read_every).await;
    set_elsewhere(&cloud, json!({ "daysofweek_00": "8" }));
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let known = charger.known_schedule().unwrap();
    assert!(known.windows.is_empty());
    assert_eq!(known.set_elsewhere, [night()]);
}

#[tokio::test]
async fn cloud_errors_change_nothing_on_the_charger() {
    for status in [401, 403, 429, 500, 400] {
        let (mock, cloud, charger, _running) = with_cloud(json!({})).await;
        cloud.set_status(status);
        let result = charger
            .execute(&charger_ep(), save(true, vec![night()]))
            .await;
        let error = result.unwrap_err();
        assert!(
            matches!(error, DriverError::Protocol(_)),
            "{status}: {error:?}"
        );
        assert!(!error.to_string().contains(CLOUD_KEY), "{error}");
        assert!(!error.to_string().contains("ABC123"), "{error}");
        assert_eq!(cloud.calls().len(), 1, "{status}: stops at the first error");
        assert!(mock.writes().is_empty(), "{status}: Timer untouched");
        assert_eq!(charger.known_schedule(), None);
    }
}

#[tokio::test]
async fn a_wrong_key_is_an_error() {
    let (mock, _cloud, charger, _running) =
        with_cloud(json!({ "cloud_api_key": "someone-elses-key" })).await;
    let error = charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("API key"), "{error}");
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn no_internet_is_an_error_not_a_charger_offline() {
    let mock = Mock::start(sample()).await;
    let config = json!({ "host": mock.host(), "cloud_api_key": CLOUD_KEY });
    let dead = format!("http://{}", dead_host().await);
    let charger = driver_with_cloud(config, Scan::Fixed(Vec::new()), &dead);
    let mut running = run(&charger);
    running.charger().await;
    let error = charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap_err();
    assert!(matches!(error, DriverError::Protocol(_)), "{error:?}");
    assert!(mock.writes().is_empty());
}

// ---------------------------------------------------------------------------
// The read-back: the cloud's copy lags (on a real charger, 2026-11-30, a
// write showed after 2.1 s and the put-back after 4.1 s)
// ---------------------------------------------------------------------------

/// The read-back timed as on a real charger (and the cloud's share of the
/// command's time); everything else fast.
fn real_read_back() -> Timing {
    let real = Timing::new(&V2cConfig::from_value(&json!({ "host": "192.0.2.10" })).unwrap());
    Timing {
        read_back_every: real.read_back_every,
        read_back_for: real.read_back_for,
        cloud_timeout: real.cloud_timeout,
        schedule_budget: real.schedule_budget,
        command_budget: real.command_budget,
        ..fast_timing()
    }
}

fn reads_of(cloud: &CloudMock) -> usize {
    cloud
        .calls()
        .iter()
        .filter(|call| call.path == "/device/reported")
        .count()
}

/// Saves the night's hours, switched on, against a cloud whose copy shows
/// a write `lag` after it was accepted (`None`: never), with the read-back
/// timed as on a real charger. Returns how long the save took.
async fn save_with_lag(
    lag: Option<Duration>,
) -> (Mock, CloudMock, Arc<V2cDriver>, Running, Duration) {
    let (mock, cloud, charger, running) =
        with_cloud_and(json!({}), real_read_back(), DriverContext::in_memory()).await;
    match lag {
        Some(lag) => cloud
            .state
            .lag_ms
            .store(usize::try_from(lag.as_millis()).unwrap(), Ordering::SeqCst),
        None => cloud.state.applies.store(false, Ordering::SeqCst),
    }
    let began = Instant::now();
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    (mock, cloud, charger, running, began.elapsed())
}

fn source_of(charger: &V2cDriver) -> ScheduleSource {
    charger.known_schedule().unwrap().origin.source
}

#[tokio::test]
async fn a_copy_that_shows_the_hours_after_2_s_is_a_save() {
    let (mock, cloud, charger, _running, took) =
        save_with_lag(Some(Duration::from_millis(2_100))).await;
    // Read at 1.5 s (not yet) and 3 s (there).
    assert_eq!(reads_of(&cloud), 2);
    assert_eq!(source_of(&charger), ScheduleSource::Saved);
    assert_eq!(mock.writes(), ["/write/Timer=1"]);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[tokio::test]
async fn a_copy_that_shows_the_hours_after_4_s_is_a_save() {
    let (mock, cloud, charger, _running, took) =
        save_with_lag(Some(Duration::from_millis(4_100))).await;
    // Read at 1.5, 3 and 4.5 s.
    assert_eq!(reads_of(&cloud), 3);
    assert_eq!(source_of(&charger), ScheduleSource::Saved);
    assert_eq!(mock.writes(), ["/write/Timer=1"]);
    assert!(took < Duration::from_secs(7), "{took:?}");
}

#[tokio::test]
async fn hours_the_copy_shows_only_after_the_bound_are_sent_not_failed() {
    let (mock, cloud, charger, mut running, took) =
        save_with_lag(Some(Duration::from_secs(10))).await;
    // Six reads (1.5 s to 9 s), then it stops: one write and six reads,
    // inside the time the Hub gives a slow command.
    assert_eq!(reads_of(&cloud), 6);
    assert_eq!(cloud.calls().len(), 7);
    assert!(took < Duration::from_secs(18), "{took:?}");
    // Not a failure: sent, not confirmed yet; switched on as asked.
    assert_eq!(source_of(&charger), ScheduleSource::Sent);
    assert_eq!(mock.writes(), ["/write/Timer=1"]);
    let shown = loop {
        let schedule = schedule_of(&mut running).await;
        if schedule
            .origin
            .is_some_and(|o| o.source == ScheduleSource::Sent)
        {
            break schedule;
        }
    };
    assert_eq!(shown.windows, [night()]);
    // Once the copy shows them, reading tells: they were taken.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let known = charger.known_schedule().unwrap();
    assert_eq!(known.origin.source, ScheduleSource::Charger);
    assert_eq!(known.windows, [night()]);
}

#[tokio::test]
async fn hours_the_copy_never_shows_are_sent_not_failed() {
    let (mock, cloud, charger, _running, took) = save_with_lag(None).await;
    assert_eq!(reads_of(&cloud), 6);
    assert!(took < Duration::from_secs(18), "{took:?}");
    assert_eq!(source_of(&charger), ScheduleSource::Sent);
    assert_eq!(mock.writes(), ["/write/Timer=1"]);
    // Reading tells (the read-back counts as a read, so after the usual
    // interval): the charger still has no hours.
    tokio::time::sleep(fast_timing().read_every).await;
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let known = charger.known_schedule().unwrap();
    assert_eq!(known.origin.source, ScheduleSource::Charger);
    assert!(known.windows.is_empty(), "{:?}", known.windows);
}

#[tokio::test]
async fn a_read_back_that_cannot_tell_is_sent_not_failed() {
    // The day's calls spent (or the key no longer taken) after the writes:
    // one read, then no more.
    for status in [429, 401] {
        let (mock, cloud, charger, _running) = with_cloud(json!({})).await;
        cloud.state.reads_status.store(status, Ordering::SeqCst);
        charger
            .execute(&charger_ep(), save(true, vec![night()]))
            .await
            .unwrap();
        assert_eq!(reads_of(&cloud), 1, "{status}");
        assert_eq!(source_of(&charger), ScheduleSource::Sent, "{status}");
        assert_eq!(mock.writes(), ["/write/Timer=1"]);
    }
    // An answer without the timer fields: it cannot say.
    let (_mock, cloud, charger, _running) = with_cloud(json!({})).await;
    cloud.state.silent.store(true, Ordering::SeqCst);
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    assert_eq!(reads_of(&cloud), 1);
    assert_eq!(source_of(&charger), ScheduleSource::Sent);
    // The internet gone right after the writes: reads go unanswered until
    // the cloud's share of the time is spent.
    let (_mock, cloud, charger, _running) = with_cloud(json!({})).await;
    cloud.state.down_after_writes.store(1, Ordering::SeqCst);
    let began = Instant::now();
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    assert!(began.elapsed() < fast_timing().schedule_budget);
    assert_eq!(source_of(&charger), ScheduleSource::Sent);
}

#[test]
fn the_read_back_is_bounded_by_what_was_measured_and_the_commands_time() {
    let t = Timing::new(&V2cConfig::from_value(&json!({ "host": "192.0.2.10" })).unwrap());
    let slowest_seen = Duration::from_millis(4_100);
    // The slowest seen shows by the third read; reads go on to twice it.
    assert!(t.read_back_every * 3 >= slowest_seen);
    assert!(t.read_back_for >= slowest_seen * 2);
    // At most six reads: a save spends at most seven of the day's calls.
    let reads = t.read_back_for.as_millis() / t.read_back_every.as_millis();
    assert_eq!(1 + reads, 7);
    // The write keeps at least 4 s of the cloud's share; the whole save
    // stays under the 20 s the Hub gives a slow command.
    assert!(t.schedule_budget - t.command_budget - t.read_back_for >= Duration::from_secs(4));
    assert!(t.schedule_budget < Duration::from_secs(20));
}

#[tokio::test]
async fn without_a_key_or_with_hours_that_do_not_fit_nothing_is_sent() {
    use Weekday::*;
    // No key: the hours are set in V2C's app.
    let (mock, charger, _running) = connected(json!({}), sample()).await;
    assert!(matches!(
        charger
            .execute(&charger_ep(), save(true, vec![night()]))
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(mock.writes().is_empty());

    let (mock, cloud, charger, _running) = with_cloud(json!({})).await;
    for windows in [
        Vec::new(),
        vec![night(), night(), night()],
        vec![window("22:00", "22:00", &[Monday])],
        vec![window("22:00", "06:00", &[])],
        vec![window("22:00", "06:00", &[Monday, Monday])],
    ] {
        assert!(
            matches!(
                charger
                    .execute(&charger_ep(), save(true, windows.clone()))
                    .await,
                Err(DriverError::Unsupported)
            ),
            "{windows:?}"
        );
    }
    assert!(cloud.calls().is_empty());
    assert!(mock.writes().is_empty());
}

#[tokio::test]
async fn a_cloud_that_never_answers_gives_up_within_the_budget() {
    let mock = Mock::start(sample()).await;
    // Accepts connections and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}", listener.local_addr().unwrap());
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let config = json!({ "host": mock.host(), "cloud_api_key": CLOUD_KEY });
    let charger = driver_with_cloud(config, Scan::Fixed(Vec::new()), &silent);
    let mut running = run(&charger);
    running.charger().await;
    let started = std::time::Instant::now();
    let error = charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap_err();
    assert!(matches!(error, DriverError::Protocol(_)), "{error:?}");
    assert!(started.elapsed() < fast_timing().schedule_budget + Duration::from_millis(500));
    assert!(mock.writes().is_empty());
    hold.abort();
}

/// The cloud's closed list (`cloud::CloudRequest`), for the driver and for
/// `vesta-hubd v2c-hours` alike: timer writes (with `timer_ids`) and
/// `/device/reported`, with exactly their query keys and body fields, and
/// always the `key`. Nothing else ever reaches the cloud.
pub(crate) fn assert_only_the_closed_list(calls: &[CloudCall], timer_ids: &[&str], key: &str) {
    for call in calls {
        let mut query: Vec<&str> = call.query.iter().map(|(k, _)| k.as_str()).collect();
        query.sort_unstable();
        assert_eq!(call.key.as_deref(), Some(key));
        match (call.method.as_str(), call.path.as_str()) {
            ("POST", "/device/timer") => {
                assert_eq!(query, ["deviceId", "timerId"], "{call:?}");
                assert!(
                    timer_ids.contains(&call.query("timerId").unwrap()),
                    "{call:?}"
                );
                let body = call.body.as_ref().unwrap().as_object().unwrap();
                let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
                keys.sort_unstable();
                assert_eq!(keys, ["daysOfWeek", "timeEnd", "timeStart"], "{call:?}");
            }
            ("GET", "/device/reported") => {
                assert_eq!(query, ["deviceId"], "{call:?}");
                assert!(call.body.is_none(), "{call:?}");
            }
            other => panic!("the cloud got {other:?}"),
        }
    }
}

/// AGENTS.md rule 7 for the cloud: whatever is asked, the only requests
/// that ever reach it are timer writes, the read-back after them, and the
/// read someone asks for (`refresh_charging_schedule`). Never the
/// contracted power, the dynamic power control, the current limits or
/// anything else, and nothing at all while the charger just runs.
#[tokio::test]
async fn the_cloud_only_ever_gets_timers() {
    use Weekday::*;
    let mut data = sample();
    data["PauseDynamic"] = json!(1);
    data["DynamicPowerMode"] = json!(4);
    let mock = Mock::start(data).await;
    let cloud = CloudMock::start().await;
    let config = json!({
        "host": mock.host(), "cloud_api_key": CLOUD_KEY, "meters": { "solar": true }
    });
    // Every read asked for really goes out, so each one is counted.
    let timing = Timing {
        read_every: Duration::ZERO,
        ..fast_timing()
    };
    let charger = driver_full(
        config,
        Scan::Fixed(Vec::new()),
        &cloud.base(),
        timing,
        DriverContext::in_memory(),
    );
    let mut running = run(&charger);
    running.charger().await;
    // Running by itself: never the cloud.
    running.drain(Duration::from_millis(300)).await;
    assert!(cloud.calls().is_empty(), "{:?}", cloud.calls());

    let mut commands = vec![
        EvChargerCommand::Pause,
        EvChargerCommand::Resume,
        EvChargerCommand::Lock,
        EvChargerCommand::Unlock,
        EvChargerCommand::SetSchedule { enabled: true },
        EvChargerCommand::SetSchedule { enabled: false },
        EvChargerCommand::SetCurrent { amps: 12.0 },
    ];
    for mode in [
        EvChargeMode::Manual,
        EvChargeMode::Solar,
        EvChargeMode::Scheduled,
    ] {
        commands.push(EvChargerCommand::SetMode { mode });
    }
    let saves = [
        vec![night()],
        vec![window("00:00", "23:59", &Weekday::ALL)],
        vec![night(), window("13:00", "15:00", &[Saturday])],
        vec![window("06:00", "05:59", &[Sunday])],
    ];
    for windows in &saves {
        for enabled in [true, false] {
            commands.push(EvChargerCommand::SetChargingSchedule {
                enabled,
                windows: windows.clone(),
            });
        }
    }
    // A read after every command, and a few in a row.
    let mut all = Vec::new();
    for cmd in commands {
        all.push(cmd);
        all.push(EvChargerCommand::RefreshChargingSchedule);
    }
    all.extend(std::iter::repeat_n(
        EvChargerCommand::RefreshChargingSchedule,
        3,
    ));
    let reads = all
        .iter()
        .filter(|cmd| **cmd == EvChargerCommand::RefreshChargingSchedule)
        .count();
    for cmd in all {
        let _ = charger.execute(&charger_ep(), ev(cmd)).await;
    }

    // A one-window save is one write and its read-back; two windows are
    // refused before anything is sent.
    let accepted = saves.iter().filter(|windows| windows.len() == 1).count();
    let calls = cloud.calls();
    assert_eq!(calls.len(), accepted * 2 * 2 + reads, "{calls:?}");
    // Only ever the first timer.
    assert_only_the_closed_list(&calls, &["0"], CLOUD_KEY);
    // Locally, still only the allowed writes, and reading the hours wrote
    // nothing.
    for path in mock.writes() {
        let key = path
            .trim_start_matches("/write/")
            .split('=')
            .next()
            .unwrap()
            .to_owned();
        assert!(
            ["Paused", "Locked", "Timer", "Intensity", "DynamicPowerMode"].contains(&key.as_str()),
            "{path}"
        );
    }
    let timers = mock
        .writes()
        .iter()
        .filter(|path| path.starts_with("/write/Timer="))
        .count();
    assert_eq!(
        timers,
        2 + accepted * 2,
        "one Timer write per on/off and per save taken"
    );
}

// ---------------------------------------------------------------------------
// Charging hours, read from the cloud when someone asks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reads_the_hours_set_on_the_charger_when_asked() {
    use Weekday::*;
    let (state, context) = shared_state();
    let (mock, cloud, charger, mut running) =
        with_cloud_and(json!({}), fast_timing(), context).await;
    // Unknown until read or saved; running never asks the cloud.
    running.drain(Duration::from_millis(300)).await;
    assert!(cloud.calls().is_empty());
    assert_eq!(charger.known_schedule(), None);

    // Changed in V2C's own app.
    set_elsewhere(
        &cloud,
        json!({
            "programed": 1,
            "hourstart_00": 1, "minutestart_00": 30, "hourend_00": 7, "minuteend_00": 0,
            "daysofweek_00": "135",
            "hourstart_01": 1, "minutestart_01": 30, "hourend_01": 7, "minuteend_01": 0,
            "daysofweek_01": "135"
        }),
    );
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let calls = cloud.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        (calls[0].method.as_str(), calls[0].path.as_str()),
        ("GET", "/device/reported")
    );
    assert_eq!(
        calls[0].query,
        [("deviceId".to_owned(), "ABC123".to_owned())]
    );
    // On screen before the command returns: the same hours twice are
    // shown once.
    let schedule = schedule_of(&mut running).await;
    assert_eq!(
        schedule.windows,
        [window("01:30", "07:00", &[Monday, Wednesday, Friday])]
    );
    assert_eq!(
        schedule.enabled,
        sample()["Timer"] == json!(1),
        "on/off comes from the charger itself"
    );
    let origin = schedule.origin.unwrap();
    assert_eq!(origin.source, ScheduleSource::Charger);
    assert!(!origin.restored);
    // Kept for the next start; nothing written to the charger.
    assert_eq!(state.values().len(), 1);
    assert!(mock.writes().is_empty());

    // No hours set at all.
    tokio::time::sleep(fast_timing().read_every).await;
    set_elsewhere(
        &cloud,
        json!({ "daysofweek_00": "8", "daysofweek_01": "8" }),
    );
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let none = loop {
        let schedule = schedule_of(&mut running).await;
        if schedule.windows.is_empty() {
            break schedule;
        }
    };
    assert_eq!(none.origin.unwrap().source, ScheduleSource::Charger);
}

/// `/device/reported` exactly as the real cloud shaped it (2026-11-30, a
/// Trydan on firmware 2.5.2): one plain JSON object, 94 fields, every
/// value a string. The names as the live check saved them; the values
/// made up, the timers as the cloud sent them when neither was set.
const REPORTED_AS_SEEN: &str = include_str!("../fixtures/cloud-reported.json");

/// The next charger state whose hours were read from the charger.
async fn read_schedule_of(running: &mut Running) -> ChargingSchedule {
    loop {
        let schedule = schedule_of(running).await;
        if schedule
            .origin
            .is_some_and(|origin| origin.source == ScheduleSource::Charger)
        {
            return schedule;
        }
    }
}

#[tokio::test]
async fn reads_the_hours_from_an_answer_shaped_like_the_real_clouds() {
    use Weekday::*;
    let seen: Value = serde_json::from_str(REPORTED_AS_SEEN).unwrap();
    let fields = seen.as_object().unwrap();
    assert_eq!(fields.len(), 94);
    assert!(
        fields.values().all(Value::is_string),
        "every value a string"
    );
    for slot in 0..TIMER_IDS.len() {
        for name in crate::cloud::TIMER_FIELDS {
            let field = crate::cloud::timer_field(name, slot);
            assert!(fields.contains_key(&field), "{field}");
        }
    }
    let (how, _) = crate::cloud::reported_object(REPORTED_AS_SEEN.as_bytes()).unwrap();
    assert_eq!(
        how,
        crate::cloud::Wrapping {
            as_text: false,
            outer: crate::cloud::Outer::Object
        }
    );

    let (_mock, cloud, charger, mut running) = with_cloud(json!({})).await;
    // Neither timer set, as the real cloud sent it: hours and minutes
    // "0", days "8".
    *cloud.state.reported.lock().unwrap() = seen.clone();
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let schedule = read_schedule_of(&mut running).await;
    assert!(schedule.windows.is_empty(), "{:?}", schedule.windows);

    // The same answer with the first timer set: still 94 fields, all
    // strings.
    tokio::time::sleep(fast_timing().read_every).await;
    let mut set = seen;
    for (name, value) in [
        ("hourstart_00", "22"),
        ("minutestart_00", "0"),
        ("hourend_00", "6"),
        ("minuteend_00", "30"),
        ("daysofweek_00", "12345"),
    ] {
        set[name] = json!(value);
    }
    assert_eq!(set.as_object().unwrap().len(), 94);
    *cloud.state.reported.lock().unwrap() = set;
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let schedule = loop {
        let schedule = read_schedule_of(&mut running).await;
        if !schedule.windows.is_empty() {
            break schedule;
        }
    };
    assert_eq!(
        schedule.windows,
        [window(
            "22:00",
            "06:30",
            &[Monday, Tuesday, Wednesday, Thursday, Friday]
        )]
    );
    // One read each time, and nothing else.
    let calls = cloud.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|call| (call.method.as_str(), call.path.as_str()) == ("GET", "/device/reported"))
    );
}

#[tokio::test]
async fn reads_the_cloud_at_most_once_per_interval() {
    let (_mock, cloud, charger, _running) = with_cloud(json!({})).await;
    for _ in 0..5 {
        charger.execute(&charger_ep(), refresh()).await.unwrap();
    }
    assert_eq!(cloud.calls().len(), 1, "asked five times, read once");
    tokio::time::sleep(fast_timing().read_every).await;
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    assert_eq!(cloud.calls().len(), 2);

    // A save reads the hours back: a read right after needs no call.
    tokio::time::sleep(fast_timing().read_every).await;
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    let after_save = cloud.calls().len();
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    assert_eq!(cloud.calls().len(), after_save);
    assert_eq!(
        charger.known_schedule().unwrap().origin.source,
        ScheduleSource::Saved
    );
}

#[tokio::test]
async fn failed_reads_change_nothing_and_never_say_the_key() {
    for status in [401, 403, 429, 500, 400] {
        let (mock, cloud, charger, _running) = with_cloud(json!({})).await;
        cloud.set_status(status);
        let error = charger.execute(&charger_ep(), refresh()).await.unwrap_err();
        assert!(
            matches!(error, DriverError::Protocol(_)),
            "{status}: {error:?}"
        );
        for secret in [CLOUD_KEY, "ABC123", mock.host().as_str()] {
            assert!(!error.to_string().contains(secret), "{error}");
        }
        assert_eq!(charger.known_schedule(), None);
        // Asking again at once does not spend another call (the daily
        // limit), and still says it did not work.
        assert!(charger.execute(&charger_ep(), refresh()).await.is_err());
        assert_eq!(cloud.calls().len(), 1, "{status}");
        assert!(mock.writes().is_empty());
    }

    // An answer without the timers.
    let (_mock, cloud, charger, _running) = with_cloud(json!({})).await;
    cloud.state.silent.store(true, Ordering::SeqCst);
    assert!(matches!(
        charger.execute(&charger_ep(), refresh()).await,
        Err(DriverError::Protocol(_))
    ));
    assert_eq!(charger.known_schedule(), None);

    // No internet: an error, not "the charger is not responding".
    let mock = Mock::start(sample()).await;
    let config = json!({ "host": mock.host(), "cloud_api_key": CLOUD_KEY });
    let dead = format!("http://{}", dead_host().await);
    let charger = driver_with_cloud(config, Scan::Fixed(Vec::new()), &dead);
    let mut running = run(&charger);
    running.charger().await;
    let error = charger.execute(&charger_ep(), refresh()).await.unwrap_err();
    assert!(matches!(error, DriverError::Protocol(_)), "{error:?}");
    assert!(!error.to_string().contains(CLOUD_KEY));
}

#[tokio::test]
async fn without_a_key_the_hours_are_never_read() {
    let (mock, charger, _running) = connected(json!({}), sample()).await;
    assert!(matches!(
        charger.execute(&charger_ep(), refresh()).await,
        Err(DriverError::Unsupported)
    ));
    assert!(mock.writes().is_empty());
}

// ---------------------------------------------------------------------------
// Charging hours, kept across restarts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_last_known_hours_come_back_after_a_restart() {
    let (state, context) = shared_state();
    let (_mock, cloud, charger, _running) =
        with_cloud_and(json!({}), fast_timing(), context.clone()).await;
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    let saved = charger.known_schedule().unwrap();
    drop(charger);

    // The Hub restarts: same state, a new driver.
    let mock = Mock::start(sample()).await;
    let config = json!({ "host": mock.host(), "cloud_api_key": CLOUD_KEY });
    let calls = cloud.calls().len();
    let again = driver_full(
        config,
        Scan::Fixed(Vec::new()),
        &cloud.base(),
        fast_timing(),
        context,
    );
    let mut running = run(&again);
    let schedule = schedule_of(&mut running).await;
    assert_eq!(schedule.windows, [night()]);
    let origin = schedule.origin.unwrap();
    assert!(origin.restored, "marked as the last known hours");
    assert_eq!(origin.source, ScheduleSource::Saved);
    assert_eq!(origin.at, saved.origin.at);
    assert_eq!(cloud.calls().len(), calls, "restoring never asks the cloud");
    assert_eq!(state.values().len(), 1);

    // Reading them again makes them current.
    again.execute(&charger_ep(), refresh()).await.unwrap();
    let origin = again.known_schedule().unwrap().origin;
    assert!(!origin.restored);
    assert_eq!(origin.source, ScheduleSource::Charger);
}

#[tokio::test]
async fn unreadable_or_unusable_kept_hours_are_ignored() {
    let key = StateKey::new("charging_schedule").unwrap();
    let kept = json!({
        "windows": [{ "start": "22:00", "end": "06:00", "days": ["monday"] }],
        "source": "saved", "at": "2026-11-28T09:30:00Z"
    });
    let restored = |value: Value, config: Value| {
        let context =
            DriverContext::new(Arc::new(MemoryState::with_values([(key.clone(), value)])));
        driver_full(
            config,
            Scan::Fixed(Vec::new()),
            NO_CLOUD,
            fast_timing(),
            context,
        )
        .known_schedule()
    };
    let keyed = json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY });
    let known = restored(kept.clone(), keyed.clone()).unwrap();
    assert!(known.origin.restored);
    assert_eq!(known.origin.at.to_string(), "2026-11-28T09:30:00Z");
    assert!(known.set_elsewhere.is_empty());
    let mut with_second = kept.clone();
    with_second["set_elsewhere"] =
        json!([{ "start": "01:00", "end": "02:00", "days": ["sunday"] }]);
    let known = restored(with_second, keyed.clone()).unwrap();
    assert_eq!(known.set_elsewhere.len(), 1);
    for broken in [
        json!("not hours"),
        json!({ "windows": [], "source": "elsewhere", "at": "2026-11-28T09:30:00Z" }),
        json!({ "windows": [{ "start": "25:00", "end": "06:00", "days": [] }],
                "source": "saved", "at": "2026-11-28T09:30:00Z" }),
        json!({ "windows": [kept["windows"][0], kept["windows"][0], kept["windows"][0]],
                "source": "saved", "at": "2026-11-28T09:30:00Z" }),
        // Kept by an older VESTA that wrote both timers: which was which is
        // not known.
        json!({ "windows": [kept["windows"][0], { "start": "01:00", "end": "02:00", "days": ["sunday"] }],
                "source": "saved", "at": "2026-11-28T09:30:00Z" }),
    ] {
        assert_eq!(restored(broken.clone(), keyed.clone()), None, "{broken}");
    }
    // Without a key, or monitoring only, the hours are not shown at all.
    assert_eq!(
        restored(kept.clone(), json!({ "host": "192.0.2.10" })),
        None
    );
    let watched = json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY, "read_only": true });
    assert_eq!(restored(kept, watched), None);
}

/// The device's state holds device data only: never the cloud key, the
/// charger's ID or its address.
#[tokio::test]
async fn the_kept_state_never_holds_secrets() {
    let (state, context) = shared_state();
    let (mock, cloud, charger, _running) = with_cloud_and(
        json!({ "charger_id": "ABC123" }),
        Timing {
            read_every: Duration::ZERO,
            ..fast_timing()
        },
        context,
    )
    .await;
    charger
        .execute(&charger_ep(), save(true, vec![night()]))
        .await
        .unwrap();
    let kept_json = || {
        let map: serde_json::Map<String, Value> = state
            .values()
            .into_iter()
            .map(|(key, value)| (key.as_str().to_owned(), value))
            .collect();
        Value::Object(map).to_string()
    };
    let after_save = kept_json();
    set_elsewhere(
        &cloud,
        json!({ "hourstart_01": 3, "minutestart_01": 0, "hourend_01": 5, "minuteend_01": 0,
                "daysofweek_01": "67" }),
    );
    charger.execute(&charger_ep(), refresh()).await.unwrap();
    let after_read = kept_json();
    for kept in [&after_save, &after_read] {
        for secret in [
            CLOUD_KEY,
            "ABC123",
            mock.host().as_str(),
            "127.0.0.1",
            "apikey",
        ] {
            assert!(!kept.contains(secret), "{secret} in {kept}");
        }
        let value: Value = serde_json::from_str(kept).unwrap();
        let mut keys: Vec<&str> = value["charging_schedule"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert!(
            keys.iter()
                .all(|key| ["at", "set_elsewhere", "source", "windows"].contains(key)),
            "{kept}"
        );
    }
    assert!(after_read.contains("\"charger\""), "{after_read}");
    // The second timer, set elsewhere, is kept too.
    assert!(after_read.contains("\"set_elsewhere\""), "{after_read}");
}
