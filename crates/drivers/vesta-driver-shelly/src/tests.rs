//! The driver and the panel's search against pretend devices on loopback
//! ([`crate::mock`]), which answer like the documentation says real ones
//! do. Nothing here talks to real hardware.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountFailure, AccountFlow, AccountProvider, AvailabilityChange, BusEvent, CapabilityState,
    Command, CoverCommand, CoverMotion, CoverState, DeviceConfig, DeviceDriver, DeviceId,
    EndpointId, EndpointType, EventSink, FoundStatus, LevelCommand, LevelState, OnOffCommand,
    OnOffState, Percent, PowerMeterState, StateChange,
};

use super::*;
use crate::blu::{BluAddr, BluConfig, Part};
use crate::discovery::Heard;
use crate::mock::{BUTTON, DOOR, MOTION, MockDevice, MockShelly};

fn quick() -> Timing {
    Timing {
        poll: Duration::from_millis(100),
        request_timeout: Duration::from_millis(400),
        reconcile: Duration::from_millis(300),
        push_retry_min: Duration::from_millis(200),
        push_retry_max: Duration::from_secs(1),
        offline_after: 2,
        max_backoff: Duration::from_millis(200),
        command_budget: Duration::from_secs(2),
        rediscover_after: Duration::from_millis(300),
        rescan_every: Duration::from_secs(1),
        listen: Duration::from_millis(20),
    }
}

/// Hears exactly these devices.
struct Fixed(Vec<Heard>);

#[async_trait]
impl Finder for Fixed {
    async fn find(&self, _within: Duration) -> Vec<Heard> {
        self.0.clone()
    }
}

fn heard(mock: &MockShelly) -> Heard {
    Heard {
        ip: std::net::Ipv4Addr::LOCALHOST,
        port: mock.addr().port(),
    }
}

fn config_for(mock: &MockShelly, components: Vec<Component>) -> ShellyConfig {
    let mut config = ShellyConfig::new(mock.host(), components);
    config.device_id = Some(mock.id());
    config
}

const PLUG: [Component; 1] = [Component::Switch { id: 0, power: true }];

/// A running driver and what it publishes.
struct Running<D = ShellyDriver> {
    driver: Arc<D>,
    events: mpsc::Receiver<BusEvent>,
    task: JoinHandle<Result<(), DriverError>>,
}

impl<D> Drop for Running<D> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start(config: ShellyConfig, finder: Arc<dyn Finder>) -> Running {
    start_hearing(config, finder, Hearing::new())
}

/// A device that tells `hearing` what it hears from Bluetooth sensors.
fn start_hearing(config: ShellyConfig, finder: Arc<dyn Finder>, hearing: Arc<Hearing>) -> Running {
    let timing = quick();
    let driver = Arc::new(ShellyDriver::build(config, timing, finder, hearing).unwrap());
    running(driver)
}

fn running<D: DeviceDriver + 'static>(driver: Arc<D>) -> Running<D> {
    let (tx, events) = mpsc::channel(256);
    let sink = EventSink::new(DeviceId::new("test_device").unwrap(), tx);
    let looping = Arc::clone(&driver);
    let task = tokio::spawn(async move { looping.run(sink).await });
    Running {
        driver,
        events,
        task,
    }
}

fn nothing_heard() -> Arc<dyn Finder> {
    Arc::new(Fixed(Vec::new()))
}

impl<D: DeviceDriver> Running<D> {
    async fn next(&mut self) -> BusEvent {
        timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("nothing published within 5 s")
            .expect("the driver stopped")
    }

    /// Skips events until `wanted` says yes.
    async fn until(&mut self, wanted: impl Fn(&BusEvent) -> bool) -> BusEvent {
        loop {
            let event = self.next().await;
            if wanted(&event) {
                return event;
            }
        }
    }

    async fn online(&mut self, online: bool) {
        self.until(|event| {
            matches!(event, BusEvent::Availability(AvailabilityChange { online: o, .. }) if *o == online)
        })
        .await;
    }

    async fn state(&mut self, endpoint: &str, state: CapabilityState) {
        self.until(|event| {
            matches!(event, BusEvent::State(StateChange { target, state: s })
                if target.endpoint().as_str() == endpoint && *s == state)
        })
        .await;
    }

    async fn run(&self, endpoint: &str, command: Command) -> Result<(), DriverError> {
        self.driver
            .execute(&EndpointId::new(endpoint).unwrap(), command)
            .await
    }
}

fn on(on: bool) -> CapabilityState {
    OnOffState { on }.into()
}

#[tokio::test]
async fn switches_a_plug_and_shows_its_power() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    let endpoints = device.driver.describe().endpoints;
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints[0].id, "main");
    assert!(endpoints[0].capabilities.power_meter.is_some());

    device.online(true).await;
    device.state("main", on(false)).await;
    device
        .state(
            "main",
            PowerMeterState {
                voltage_v: Some(225.9),
                current_a: Some(0.0),
                ..PowerMeterState::power(0.0)
            }
            .into(),
        )
        .await;

    device
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    device.state("main", on(true)).await;
    device
        .until(|event| {
            matches!(event, BusEvent::State(StateChange { state: CapabilityState::PowerMeter(p), .. })
                if p.power_w == 42.5)
        })
        .await;
    let switched: Vec<_> = mock
        .calls()
        .into_iter()
        .filter(|call| call.method == "Switch.Set")
        .collect();
    assert_eq!(switched.len(), 1);
    assert_eq!(switched[0].channel, "http");
    assert_eq!(switched[0].params, json!({ "id": 0, "on": true }));

    device
        .run("main", Command::OnOff(OnOffCommand::Toggle))
        .await
        .unwrap();
    device.state("main", on(false)).await;
    assert!(mock.methods().contains(&"Switch.Toggle".to_owned()));

    // Only requests of the closed list ever reached the device.
    for method in mock.methods() {
        assert!(rpc::Request::METHODS.contains(&method.as_str()), "{method}");
    }
}

#[tokio::test]
async fn the_push_channel_shows_a_button_press_at_once() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    device.state("main", on(false)).await;
    // Read once over the push channel; no polling while it works.
    let http_reads = |mock: &MockShelly| {
        mock.calls()
            .iter()
            .filter(|call| call.channel == "http" && call.method == "Shelly.GetStatus")
            .count()
    };
    let before = http_reads(&mock);

    mock.change("switch:0", json!({ "output": true, "source": "button" }));
    device.state("main", on(true)).await;
    assert_eq!(http_reads(&mock), before, "the change came pushed");

    // A change the device never announced shows with the next full
    // status on the channel (every `reconcile`).
    mock.change_quietly("switch:0", json!({ "output": false }));
    device.state("main", on(false)).await;
    assert_eq!(http_reads(&mock), before);
    assert!(
        mock.calls()
            .iter()
            .filter(|call| call.channel == "ws")
            .count()
            >= 2
    );
}

#[tokio::test]
async fn without_a_push_channel_the_device_is_read_now_and_then() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    mock.set_push(false);
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    device.state("main", on(false)).await;
    mock.change_quietly("switch:0", json!({ "output": true }));
    device.state("main", on(true)).await;
    assert!(mock.calls().iter().all(|call| call.channel == "http"));

    // A command is confirmed with a fresh reading, not the next poll.
    device
        .run("main", Command::OnOff(OnOffCommand::Off))
        .await
        .unwrap();
    device.state("main", on(false)).await;

    // Polling only, by choice.
    drop(device);
    let mut config = config_for(&mock, PLUG.to_vec());
    config.push = false;
    let mut polled = start(config, nothing_heard());
    polled.online(true).await;
    mock.set_push(true);
    let before = mock.calls().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        mock.calls()[before..]
            .iter()
            .all(|call| call.channel == "http"),
        "never opens the push channel"
    );
}

#[tokio::test]
async fn the_push_channel_comes_back_after_it_drops() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    device.state("main", on(false)).await;
    let channels_opened = |mock: &MockShelly| {
        mock.calls()
            .iter()
            .filter(|call| call.channel == "ws" && call.method == "Shelly.GetStatus")
            .count()
    };
    let before = channels_opened(&mock);

    // The device closes its WebSocket (a restart of its web server, a
    // full channel list) and refuses new ones for a while.
    mock.set_push(false);
    mock.change_quietly("switch:0", json!({ "output": true }));
    // Still read, now over HTTP: still responding.
    device.state("main", on(true)).await;
    mock.set_push(true);
    // The channel opens again by itself, and pushes again.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while channels_opened(&mock) <= before {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the channel never reopened"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    mock.change("switch:0", json!({ "output": false, "source": "button" }));
    device.state("main", on(false)).await;
    while let Ok(event) = device.events.try_recv() {
        assert!(
            !matches!(
                event,
                BusEvent::Availability(AvailabilityChange { online: false, .. })
            ),
            "never shown as not responding: it was"
        );
    }
}

#[tokio::test]
async fn a_device_that_goes_away_becomes_unavailable_and_comes_back() {
    for push in [true, false] {
        let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
        let mut config = config_for(&mock, PLUG.to_vec());
        config.push = push;
        let mut device = start(config, nothing_heard());
        device.online(true).await;
        device.state("main", on(false)).await;

        mock.set_away(true);
        device.online(false).await;
        assert!(
            matches!(
                device.run("main", Command::OnOff(OnOffCommand::On)).await,
                Err(DriverError::Offline)
            ),
            "nothing is sent while it does not answer"
        );

        mock.change_quietly("switch:0", json!({ "output": true }));
        mock.set_away(false);
        device.online(true).await;
        // What it says now, never what was shown before.
        device.state("main", on(true)).await;
        device
            .run("main", Command::OnOff(OnOffCommand::Off))
            .await
            .unwrap();
        device.state("main", on(false)).await;
    }
}

#[tokio::test]
async fn signs_in_to_a_protected_device() {
    for push in [true, false] {
        let mock = MockShelly::start(MockDevice::plug().with_password("s3cret pass"))
            .await
            .unwrap();
        let mut config = config_for(&mock, PLUG.to_vec());
        config.password = Some(Password::new("s3cret pass"));
        config.push = push;
        let mut device = start(config, nothing_heard());
        device.online(true).await;
        device.state("main", on(false)).await;
        device
            .run("main", Command::OnOff(OnOffCommand::On))
            .await
            .unwrap();
        device.state("main", on(true)).await;

        // The nonce expires: a new challenge, no fuss.
        mock.expire_nonce();
        device
            .run("main", Command::OnOff(OnOffCommand::Off))
            .await
            .unwrap();
        device.state("main", on(false)).await;

        let calls = mock.calls();
        let set: Vec<_> = calls.iter().filter(|c| c.method == "Switch.Set").collect();
        assert!(set.iter().any(|c| c.authenticated));
        assert!(
            calls.iter().filter(|c| c.authenticated).count()
                > calls.iter().filter(|c| !c.authenticated).count(),
            "the nonce is reused, not asked for every time"
        );
        assert_eq!(mock.refused_passwords(), 0);
        assert!(
            !format!("{:?}", device.driver).contains("s3cret"),
            "the password is never printed"
        );
    }
}

#[tokio::test]
async fn a_wrong_or_missing_password_never_shows_the_device() {
    let mock = MockShelly::start(MockDevice::plug().with_password("right"))
        .await
        .unwrap();
    let mut wrong = config_for(&mock, PLUG.to_vec());
    wrong.password = Some(Password::new("wrong"));
    let mut device = start(wrong, nothing_heard());
    let missing = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    tokio::time::sleep(Duration::from_millis(600)).await;
    while let Ok(event) = device.events.try_recv() {
        assert!(
            !matches!(
                event,
                BusEvent::Availability(AvailabilityChange { online: true, .. })
            ),
            "{event:?}"
        );
        assert!(!matches!(event, BusEvent::State(_)), "{event:?}");
    }
    assert!(matches!(
        device.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::Offline)
    ));
    // One refused proof per reading, never a burst (the device slows down
    // guessers).
    let refused = mock.refused_passwords();
    let readings = mock
        .calls()
        .iter()
        .filter(|call| call.method == "Shelly.GetStatus")
        .count();
    assert!(
        refused >= 1 && refused as usize <= readings,
        "{refused} of {readings}"
    );
    assert!(!mock.methods().contains(&"Switch.Set".to_owned()));
    drop(missing);
}

#[tokio::test]
async fn commands_map_to_the_closed_list() {
    // A dimmer.
    let mock = MockShelly::start(MockDevice::dimmer()).await.unwrap();
    let light = [Component::Light {
        id: 0,
        power: false,
    }];
    let mut device = start(config_for(&mock, light.to_vec()), nothing_heard());
    device.online(true).await;
    let level = |n: u8| Percent::new(n).unwrap();
    device
        .run(
            "main",
            Command::Level(LevelCommand::Set {
                level: level(30),
                transition_ms: Some(300),
            }),
        )
        .await
        .unwrap();
    device.state("main", on(true)).await;
    device
        .state("main", LevelState { level: level(30) }.into())
        .await;
    device
        .run(
            "main",
            Command::Level(LevelCommand::Set {
                level: level(0),
                transition_ms: None,
            }),
        )
        .await
        .unwrap();
    device
        .run("main", Command::OnOff(OnOffCommand::Off))
        .await
        .unwrap();
    device
        .run("main", Command::OnOff(OnOffCommand::Toggle))
        .await
        .unwrap();
    let sent: Vec<(String, Value)> = mock
        .calls()
        .into_iter()
        .filter(|call| !call.method.starts_with("Shelly."))
        .map(|call| (call.method, call.params))
        .collect();
    assert_eq!(
        sent,
        [
            (
                "Light.Set".to_owned(),
                json!({ "id": 0, "on": true, "brightness": 30, "transition_duration": 0.3 })
            ),
            ("Light.Set".to_owned(), json!({ "id": 0, "brightness": 0 })),
            ("Light.Set".to_owned(), json!({ "id": 0, "on": false })),
            ("Light.Toggle".to_owned(), json!({ "id": 0 })),
        ]
    );
    assert!(matches!(
        device.run("main", Command::Cover(CoverCommand::Open)).await,
        Err(DriverError::Unsupported)
    ));
    assert!(matches!(
        device
            .run("light_7", Command::OnOff(OnOffCommand::On))
            .await,
        Err(DriverError::UnknownEndpoint(_))
    ));

    // A calibrated shutter.
    let mock = MockShelly::start(MockDevice::shutter(true)).await.unwrap();
    let cover = [Component::Cover {
        id: 0,
        position: true,
        power: true,
    }];
    let mut device = start(config_for(&mock, cover.to_vec()), nothing_heard());
    device.online(true).await;
    let stopped_at = |position: u8| -> CapabilityState {
        CoverState {
            position: Some(level(position)),
            motion: CoverMotion::Stopped,
            open: None,
        }
        .into()
    };
    device.state("main", stopped_at(100)).await;
    device
        .run("main", Command::Cover(CoverCommand::Close))
        .await
        .unwrap();
    device
        .state(
            "main",
            CoverState {
                position: Some(level(100)),
                motion: CoverMotion::Closing,
                open: None,
            }
            .into(),
        )
        .await;
    device
        .run("main", Command::Cover(CoverCommand::Stop))
        .await
        .unwrap();
    device
        .run(
            "main",
            Command::Cover(CoverCommand::SetPosition {
                position: level(40),
            }),
        )
        .await
        .unwrap();
    mock.finish_moving("cover:0");
    device.state("main", stopped_at(40)).await;
    device
        .run("main", Command::Cover(CoverCommand::Open))
        .await
        .unwrap();
    let sent: Vec<(String, Value)> = mock
        .calls()
        .into_iter()
        .filter(|call| !call.method.starts_with("Shelly."))
        .map(|call| (call.method, call.params))
        .collect();
    assert_eq!(
        sent,
        [
            ("Cover.Close".to_owned(), json!({ "id": 0 })),
            ("Cover.Stop".to_owned(), json!({ "id": 0 })),
            (
                "Cover.GoToPosition".to_owned(),
                json!({ "id": 0, "pos": 40 })
            ),
            ("Cover.Open".to_owned(), json!({ "id": 0 })),
        ]
    );

    // Not calibrated: no positions, and none is ever asked for.
    let mock = MockShelly::start(MockDevice::shutter(false)).await.unwrap();
    let cover = [Component::Cover {
        id: 0,
        position: false,
        power: true,
    }];
    let mut device = start(config_for(&mock, cover.to_vec()), nothing_heard());
    device.online(true).await;
    assert!(
        !device.driver.describe().endpoints[0]
            .capabilities
            .cover
            .as_ref()
            .unwrap()
            .features
            .position
    );
    assert!(matches!(
        device
            .run(
                "main",
                Command::Cover(CoverCommand::SetPosition {
                    position: level(40)
                })
            )
            .await,
        Err(DriverError::Unsupported)
    ));
    assert!(!mock.methods().contains(&"Cover.GoToPosition".to_owned()));

    // Meters take no commands.
    let mock = MockShelly::start(MockDevice::pro_3em()).await.unwrap();
    let mut device = start(
        config_for(&mock, vec![Component::Em { id: 0 }]),
        nothing_heard(),
    );
    device.online(true).await;
    assert!(matches!(
        device.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::Unsupported)
    ));
}

#[tokio::test]
async fn a_device_watched_only_is_never_switched() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut config = config_for(&mock, PLUG.to_vec());
    config.read_only = true;
    let mut device = start(config, nothing_heard());
    let endpoint = &device.driver.describe().endpoints[0];
    assert!(endpoint.capabilities.on_off.as_ref().unwrap().read_only());
    device.online(true).await;
    device.state("main", on(false)).await;
    assert!(matches!(
        device.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::ReadOnly)
    ));
    assert!(
        mock.methods()
            .iter()
            .all(|method| method.starts_with("Shelly.Get"))
    );
}

#[tokio::test]
async fn meters_report_power_and_energy() {
    let mock = MockShelly::start(MockDevice::pro_em()).await.unwrap();
    let components = vec![
        Component::Switch {
            id: 0,
            power: false,
        },
        Component::Em1 { id: 0 },
        Component::Em1 { id: 1 },
    ];
    let mut device = start(config_for(&mock, components), nothing_heard());
    let endpoints = device.driver.describe().endpoints;
    let ids: Vec<&str> = endpoints.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["switch_0", "em1_0", "em1_1"]);
    assert_eq!(endpoints[1].endpoint_type, EndpointType::Meter);
    device.online(true).await;
    device
        .state(
            "em1_1",
            PowerMeterState {
                energy_wh: Some(0.0),
                energy_exported_wh: Some(0.0),
                voltage_v: Some(236.1),
                current_a: Some(4.029),
                ..PowerMeterState::power(951.2)
            }
            .into(),
        )
        .await;
    // The grid channel starts exporting.
    mock.change("em1:0", json!({ "act_power": -480.0, "current": 2.1 }));
    device
        .until(|event| {
            matches!(event, BusEvent::State(StateChange { target, state: CapabilityState::PowerMeter(p) })
                if target.endpoint().as_str() == "em1_0" && p.power_w == -480.0)
        })
        .await;
}

#[tokio::test]
async fn a_different_device_at_the_address_is_never_controlled() {
    let mock = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    mock.replace_with("shellyplusplugs-0000000000ff");
    device.online(false).await;
    assert!(matches!(
        device.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::Offline)
    ));
    assert!(!mock.methods().contains(&"Switch.Set".to_owned()));
}

#[tokio::test]
async fn follows_the_device_to_its_new_address() {
    let old = MockShelly::start(MockDevice::plug()).await.unwrap();
    let new = MockShelly::start(MockDevice::plug()).await.unwrap();
    let stranger = MockShelly::start(MockDevice::plug().with_id("shellyplusplugs-0000000000ff"))
        .await
        .unwrap();
    let finder = Arc::new(Fixed(vec![heard(&stranger), heard(&new)]));
    let mut device = start(config_for(&old, PLUG.to_vec()), finder);
    device.online(true).await;
    // Its address changed (a new lease after a power cut).
    old.set_away(true);
    device.online(false).await;
    device.online(true).await;
    device
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    assert!(new.methods().contains(&"Switch.Set".to_owned()));
    assert!(!stranger.methods().contains(&"Switch.Set".to_owned()));
    assert!(!old.methods().contains(&"Switch.Set".to_owned()));
}

#[test]
fn the_config_example_builds_an_energy_meter() {
    let example: Value =
        serde_json::from_str(include_str!("../../../../config.example.json")).unwrap();
    let devices = example["devices"].as_array().unwrap();
    let ours: Vec<_> = devices
        .iter()
        .filter(|d| d["driver"] == "shelly" && d["id"] == "energy_meter")
        .collect();
    assert_eq!(ours.len(), 1);
    let driver =
        ShellyDriver::from_config(&ours[0]["config"], &DriverContext::in_memory()).unwrap();
    let ids: Vec<String> = driver
        .describe()
        .endpoints
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    assert_eq!(ids, ["switch_0", "em1_0", "em1_1"]);
    // The door strike sketched there (a pulse on a relay) is not something
    // this driver does: it refuses the entry rather than make an
    // unconfirmed on/off of a door.
    let strike = devices
        .iter()
        .find(|d| d["id"] == "front_door_strike")
        .unwrap();
    assert!(ShellyDriver::from_config(&strike["config"], &DriverContext::in_memory()).is_err());
}

// ---------------------------------------------------------------------------
// Finding devices from the panel
// ---------------------------------------------------------------------------

fn provider(mocks: &[&MockShelly]) -> ShellyDevices {
    ShellyDevices::with_finder(Arc::new(Fixed(mocks.iter().map(|m| heard(m)).collect())))
        .with_waits(Duration::from_millis(10), Duration::from_millis(500))
}

async fn settled(flow: &mut dyn AccountFlow) -> FlowStep {
    for _ in 0..200 {
        let step = flow.step().await;
        if !matches!(step, FlowStep::Working { .. }) {
            return step;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("still looking");
}

fn entry(config: &DeviceConfig) -> ShellyConfig {
    ShellyConfig::from_value(&config.config).unwrap()
}

#[tokio::test]
async fn finds_devices_and_hands_over_their_entries() {
    let plug = MockShelly::start(MockDevice::plug().with_name("Desk lamp"))
        .await
        .unwrap();
    let relays = MockShelly::start(
        MockDevice::pro_4pm()
            .with_name("Kitchen box")
            .with_part_name("switch:1", "Extractor fan"),
    )
    .await
    .unwrap();
    let sensor = MockShelly::start(MockDevice::sensor()).await.unwrap();
    let known = MockShelly::start(MockDevice::shutter(true)).await.unwrap();
    let home: Vec<DeviceConfig> = vec![
        serde_json::from_value(json!({
            "id": "study_blind", "name": "Study blind", "driver": "shelly",
            "config": { "host": "192.0.2.40", "device_id": known.id(),
                        "components": [{ "type": "cover", "id": 0, "position": true }] }
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "desk_lamp", "name": "Another lamp", "driver": "sim", "config": {}
        }))
        .unwrap(),
    ];
    let shelly = provider(&[&plug, &relays, &sensor, &known]);
    assert_eq!(shelly.info().id, "shelly_devices");
    assert_eq!(shelly.info().name, "Shelly");
    let mut flow = shelly.begin(home).await.unwrap();
    assert!(matches!(flow.step().await, FlowStep::Working { .. }));
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let shown: Vec<(&str, EndpointType, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.kind, thing.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("Desk lamp", EndpointType::Outlet, FoundStatus::Ready),
            ("Kitchen box", EndpointType::Switch, FoundStatus::Ready),
            (
                "Shelly PlusHT",
                EndpointType::Sensor,
                FoundStatus::Unsupported
            ),
            (
                "Study blind",
                EndpointType::WindowCovering,
                FoundStatus::AlreadyAdded
            ),
        ],
        "sorted by name; the one already here under the home's name"
    );
    // Only "who are you" for a device already here that answers at
    // another address than the home's for it (its saved password is never
    // used there).
    assert_eq!(known.methods(), ["Shelly.GetDeviceInfo"]);

    let chosen: Vec<String> = found
        .iter()
        .filter(|thing| thing.status == FoundStatus::Ready)
        .map(|thing| thing.id.clone())
        .collect();
    let entries = flow.finish(&chosen).await.unwrap();
    assert_eq!(entries.len(), 2);
    let box_entry = &entries[1];
    assert_eq!(box_entry.id, "kitchen_box");
    assert_eq!(box_entry.name, "Kitchen box");
    assert_eq!(box_entry.driver, "shelly");
    let config = entry(box_entry);
    assert_eq!(config.host, relays.host());
    assert_eq!(
        config.device_id.as_deref(),
        Some("shellypro4pm-000000000001")
    );
    assert_eq!(config.password, None);
    assert_eq!(
        config.components,
        (0..4)
            .map(|id| Component::Switch { id, power: true })
            .collect::<Vec<_>>()
    );
    let fan = box_entry
        .endpoints
        .get(&EndpointId::new("switch_1").unwrap())
        .unwrap();
    assert_eq!(fan.name.as_deref(), Some("Extractor fan"));

    let lamp = &entries[0];
    // "desk_lamp" is taken by another driver's device.
    assert_eq!(lamp.id, "desk_lamp_2");
    assert_eq!(
        lamp.endpoints
            .get(&EndpointId::main())
            .and_then(|e| e.endpoint_type),
        Some(EndpointType::Outlet)
    );
    // Every entry builds a working driver.
    for entry in &entries {
        let driver = ShellyDriver::from_config(&entry.config, &DriverContext::in_memory()).unwrap();
        assert!(!driver.describe().endpoints.is_empty());
    }
    // Handed over once.
    assert_eq!(flow.finish(&chosen).await.err(), Some(AccountFailure::Gone));
    // Nothing was switched or set while looking.
    for mock in [&plug, &relays, &sensor, &known] {
        assert!(
            mock.methods().iter().all(|m| m.starts_with("Shelly.Get")),
            "{:?}",
            mock.methods()
        );
    }
}

#[tokio::test]
async fn asks_for_a_password_only_when_a_device_has_one() {
    let open = MockShelly::start(MockDevice::dimmer().with_name("Hall dimmer"))
        .await
        .unwrap();
    let locked = MockShelly::start(
        MockDevice::plug()
            .with_name("Heater")
            .with_password("pässword 1"),
    )
    .await
    .unwrap();
    let other = MockShelly::start(
        MockDevice::pm_mini()
            .with_name("Solar plug")
            .with_password("another one"),
    )
    .await
    .unwrap();

    // Without any password, no question.
    let mut flow = provider(&[&open]).begin(Vec::new()).await.unwrap();
    assert!(matches!(
        settled(flow.as_mut()).await,
        FlowStep::Review { .. }
    ));

    let mut flow = provider(&[&open, &locked, &other])
        .begin(Vec::new())
        .await
        .unwrap();
    let FlowStep::Ask { input, error, .. } = settled(flow.as_mut()).await else {
        panic!("expected the password question");
    };
    assert_eq!(input.kind, vesta_core::AccountInputKind::Secret);
    assert_eq!(error, None);

    for wrong in ["nope", ""] {
        assert_eq!(flow.answer(wrong).await, Err(AccountFailure::WrongAnswer));
        assert!(matches!(
            flow.step().await,
            FlowStep::Ask {
                error: Some(AccountFailure::WrongAnswer),
                ..
            }
        ));
    }
    flow.answer("pässword 1").await.unwrap();
    let FlowStep::Review { found } = flow.step().await else {
        panic!("expected the list");
    };
    let names: Vec<(&str, FoundStatus)> =
        found.iter().map(|t| (t.name.as_str(), t.status)).collect();
    assert_eq!(
        names,
        [
            ("Hall dimmer", FoundStatus::Ready),
            ("Heater", FoundStatus::Ready)
        ],
        "the one with another password is left out this time"
    );
    let entries = flow
        .finish(&found.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
        .await
        .unwrap();
    let heater = entries.iter().find(|e| e.name == "Heater").unwrap();
    assert_eq!(entry(heater).password, Some(Password::new("pässword 1")));
    let dimmer = entries.iter().find(|e| e.name == "Hall dimmer").unwrap();
    assert_eq!(entry(dimmer).password, None);
    assert_eq!(
        entry(dimmer).components,
        [Component::Light {
            id: 0,
            power: false
        }]
    );
    // What the panel can see never holds it.
    assert!(!format!("{found:?}").contains("pässword"));
    assert!(!format!("{heater:?}").contains("pässword"));
    assert!(locked.refused_passwords() >= 1);

    // The added heater works with the password it was given.
    let mut device = start(entry(heater), nothing_heard());
    device.online(true).await;
    device
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    device.state("main", on(true)).await;
}

#[tokio::test]
async fn nothing_found_says_so() {
    let mut flow = provider(&[]).begin(Vec::new()).await.unwrap();
    assert!(matches!(
        settled(flow.as_mut()).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    ));
    // Something that does not answer like a Shelly device is not listed.
    let not_shelly = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = Heard {
        ip: std::net::Ipv4Addr::LOCALHOST,
        port: not_shelly.local_addr().unwrap().port(),
    };
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![silent])))
        .with_waits(Duration::from_millis(10), Duration::from_millis(200));
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    assert!(matches!(
        settled(flow.as_mut()).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    ));
}

// ---------------------------------------------------------------------------
// Bluetooth sensors heard through a device
// ---------------------------------------------------------------------------

/// A sensor's driver, hearing through `hearing`, silent for at most
/// `silence`.
fn sensor(
    addr: &str,
    parts: &[Part],
    hearing: &Arc<Hearing>,
    silence: Duration,
) -> Running<BluDriver> {
    let config = BluConfig {
        addr: BluAddr::parse(addr).unwrap(),
        model: None,
        parts: parts.to_vec(),
        max_silence_s: None,
    };
    let driver = BluDriver::new(config, Arc::clone(hearing))
        .unwrap()
        .with_silence(silence);
    running(Arc::new(driver))
}

const LONG: Duration = Duration::from_secs(600);

fn contact(open: bool) -> CapabilityState {
    vesta_core::ContactState { open }.into()
}

fn occupied(occupied: bool) -> CapabilityState {
    vesta_core::OccupancyState { occupied }.into()
}

fn battery(percent: u8) -> CapabilityState {
    vesta_core::BatteryState {
        percent: Percent::new(percent).unwrap(),
        low: percent <= 20,
    }
    .into()
}

#[tokio::test]
async fn sensors_heard_through_a_device_are_things_of_their_own() {
    let mock = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact, Part::Battery], &hearing, LONG);
    let mut motion = sensor(MOTION, &[Part::Occupancy, Part::Battery], &hearing, LONG);

    // One endpoint each, a sensor, with what it reports.
    let endpoints = door.driver.describe().endpoints;
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints[0].id, "main");
    assert_eq!(endpoints[0].endpoint_type, EndpointType::Sensor);
    let capabilities = &endpoints[0].capabilities;
    assert!(capabilities.contact.is_some() && capabilities.battery.is_some());
    assert!(capabilities.occupancy.is_none() && capabilities.on_off.is_none());

    gateway.online(true).await;
    door.online(true).await;
    door.state("main", contact(false)).await;
    door.state("main", battery(95)).await;
    motion.online(true).await;
    motion.state("main", occupied(false)).await;
    motion.state("main", battery(88)).await;

    // The door opens: shown at once (pushed by the device).
    mock.hear(DOOR, &[(45, json!(true))]);
    door.state("main", contact(true)).await;
    // Someone walks by: the state, and the event a screen can wake on.
    mock.hear(MOTION, &[(33, json!(true))]);
    motion.state("main", occupied(true)).await;
    let event = motion
        .until(|event| matches!(event, BusEvent::Event(_)))
        .await;
    let BusEvent::Event(event) = event else {
        unreachable!();
    };
    assert_eq!(event.event, vesta_core::EventKind::OccupancyDetected);
    assert_eq!(event.target.to_string(), "test_device/main");
    // Its battery runs low.
    mock.hear(DOOR, &[(1, json!(15)), (45, json!(false))]);
    door.state("main", contact(false)).await;
    door.state("main", battery(15)).await;

    // Sensors take no commands.
    assert!(matches!(
        door.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::Unsupported)
    ));
    // The device's own relay still works, on the same channel.
    gateway
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    gateway.state("main", on(true)).await;
    assert_eq!(mock.open_channels(), 1, "no channel of their own");
    // Which sensor is which was read once (two pages), and nothing outside
    // the closed list was ever sent.
    let methods = mock.methods();
    assert_eq!(
        methods
            .iter()
            .filter(|m| *m == "Shelly.GetComponents")
            .count(),
        2,
        "{methods:?}"
    );
    for method in &methods {
        assert!(rpc::Request::METHODS.contains(&method.as_str()), "{method}");
    }
}

#[tokio::test]
async fn a_sensor_is_not_responding_while_no_device_that_hears_it_answers() {
    let mock = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    door.online(true).await;
    door.state("main", contact(false)).await;

    mock.set_away(true);
    gateway.online(false).await;
    door.online(false).await;
    mock.set_away(false);
    gateway.online(true).await;
    door.online(true).await;
    // Shown again once back.
    door.state("main", contact(false)).await;

    // Removed from the home: what it heard no longer counts.
    drop(gateway);
    door.online(false).await;
}

#[tokio::test]
async fn one_sensor_heard_by_two_devices_is_one_thing() {
    let first = MockShelly::start(MockDevice::gateway()).await.unwrap();
    // The second one's clock is an hour ahead: what it says is still put
    // in order.
    let second = MockShelly::start(
        MockDevice::gateway()
            .with_id("shelly1pmminig3-000000000002")
            .with_clock(Some(3_600.0)),
    )
    .await
    .unwrap();
    let hearing = Hearing::new();
    let mut a = start_hearing(
        config_for(&first, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut b = start_hearing(
        config_for(&second, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    a.online(true).await;
    b.online(true).await;
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    door.online(true).await;
    door.state("main", contact(false)).await;

    // Only the first hears the door open: the newest wins.
    first.hear(DOOR, &[(45, json!(true))]);
    door.state("main", contact(true)).await;
    // Then only the second hears it close (on its own clock).
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    second.hear(DOOR, &[(45, json!(false))]);
    door.state("main", contact(false)).await;
    let view = hearing.view(&BluAddr::parse(DOOR).unwrap(), crate::blu::unix_now(), LONG);
    assert_eq!(view.gateways, 2);

    // One goes away: the other still hears it.
    first.set_away(true);
    a.online(false).await;
    second.hear(DOOR, &[(45, json!(true))]);
    door.state("main", contact(true)).await;
    // Both gone: not responding.
    second.set_away(true);
    b.online(false).await;
    door.online(false).await;
}

#[tokio::test]
async fn a_sensor_not_heard_for_too_long_is_not_responding() {
    let mock = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    gateway.online(true).await;
    // Last heard a minute ago, and it may only stay silent for 2 s: never
    // shown, not even as it was.
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, Duration::from_secs(2));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(door.events.try_recv().is_err(), "shown though too old");
    // It speaks, is shown, then goes quiet for too long.
    mock.hear(DOOR, &[(45, json!(true))]);
    door.online(true).await;
    door.state("main", contact(true)).await;
    door.online(false).await;
    mock.hear(DOOR, &[(45, json!(true))]);
    door.online(true).await;
    door.state("main", contact(true)).await;
}

#[tokio::test]
async fn a_device_without_a_clock_shows_only_what_it_hears_while_watched() {
    let mock = MockShelly::start(MockDevice::gateway().with_clock(None))
        .await
        .unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    gateway.online(true).await;
    // What it heard before cannot be dated: nothing is shown yet.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(door.events.try_recv().is_err(), "shown before it was heard");
    mock.hear(DOOR, &[(45, json!(true))]);
    door.online(true).await;
    door.state("main", contact(true)).await;
}

#[tokio::test]
async fn a_sensor_its_device_cannot_read_is_not_responding() {
    let mock = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let hearing = Hearing::new();
    let _gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    door.online(true).await;
    // An encrypted sensor whose key is missing or wrong on the device.
    mock.blu_errors(DOOR, &["decrypt_failed"]);
    door.online(false).await;
    mock.blu_errors(DOOR, &[]);
    door.online(true).await;
}

#[tokio::test]
async fn finds_sensors_heard_by_devices() {
    let first = MockShelly::start(MockDevice::gateway().with_button())
        .await
        .unwrap();
    let second = MockShelly::start(MockDevice::gateway().with_id("shelly1pmminig3-000000000002"))
        .await
        .unwrap();
    let shelly = provider(&[&first, &second]);
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let shown: Vec<(&str, EndpointType, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.kind, thing.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("Front door", EndpointType::Sensor, FoundStatus::Ready),
            ("Hallway motion", EndpointType::Sensor, FoundStatus::Ready),
            // A button only has presses and a battery: not offered.
            (
                "Shelly BLU Button1",
                EndpointType::Sensor,
                FoundStatus::Unsupported
            ),
            ("Shelly Mini1PMG3", EndpointType::Switch, FoundStatus::Ready),
            ("Shelly Mini1PMG3", EndpointType::Switch, FoundStatus::Ready),
        ],
        "each sensor once, though both devices hear it"
    );
    // Choosing the door brings a device that hears it.
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["front_door", "shelly_mini1pmg3"]);
    let door = &entries[0];
    assert_eq!(door.name, "Front door");
    assert_eq!(door.driver, "shelly");
    assert_eq!(
        door.config,
        json!({ "blu": { "addr": DOOR, "model": 2, "parts": ["contact", "battery"] } }),
        "its address and what it reports: rotation has no capability"
    );
    assert_eq!(
        entry(&entries[1]).device_id.as_deref(),
        Some(first.id().as_str())
    );
    // Every entry builds a working driver through the factory.
    let build = crate::factory();
    for entry in &entries {
        let driver = build(&entry.config, &DriverContext::in_memory()).unwrap();
        assert_eq!(driver.describe().endpoints.len(), 1);
    }

    // With the device in the home already, the sensor comes alone; a
    // sensor already here is listed under its name in the home.
    let home: Vec<DeviceConfig> = vec![
        serde_json::from_value(json!({
            "id": "hall_switch", "name": "Hall switch", "driver": "shelly",
            "config": { "host": first.host(), "device_id": first.id(),
                        "components": [{ "type": "switch", "id": 0, "power": true }] }
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "office_motion", "name": "Office motion", "driver": "shelly",
            "config": { "blu": { "addr": MOTION, "parts": ["occupancy"] } }
        }))
        .unwrap(),
    ];
    let mut flow = provider(&[&first]).begin(home).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let shown: Vec<(&str, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("Front door", FoundStatus::Ready),
            ("Hall switch", FoundStatus::AlreadyAdded),
            ("Office motion", FoundStatus::AlreadyAdded),
            ("Shelly BLU Button1", FoundStatus::Unsupported),
        ]
    );
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "front_door");

    // Something else claiming a home device's id at another address is
    // never asked anything with the home's password.
    let impostor = MockShelly::start(MockDevice::gateway().with_id("shelly1pmminig3-000000000009"))
        .await
        .unwrap();
    let home: Vec<DeviceConfig> = vec![
        serde_json::from_value(json!({
            "id": "hall_switch", "name": "Hall switch", "driver": "shelly",
            "config": { "host": "192.0.2.40", "device_id": impostor.id(),
                        "password": "saved-password",
                        "components": [{ "type": "switch", "id": 0, "power": true }] }
        }))
        .unwrap(),
    ];
    let mut flow = provider(&[&impostor]).begin(home).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    assert_eq!(found.len(), 1, "only the device, already here: {found:?}");
    assert_eq!(impostor.methods(), ["Shelly.GetDeviceInfo"]);
    // Nothing was written to any device while looking.
    for mock in [&first, &second] {
        assert!(
            mock.methods().iter().all(|m| m.starts_with("Shelly.Get")),
            "{:?}",
            mock.methods()
        );
    }
    let _ = BUTTON;
}

#[tokio::test]
async fn a_sensor_says_when_it_was_last_heard() {
    let mock = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    // Heard a minute ago, by the device's stamp: not when the Hub read it.
    let BusEvent::Availability(first) = door
        .until(|event| matches!(event, BusEvent::Availability(_)))
        .await
    else {
        unreachable!();
    };
    assert!(first.online);
    let heard = first.last_seen.expect("when it was heard").as_second();
    #[allow(clippy::cast_possible_truncation)]
    let ago = crate::blu::unix_now() as i64 - heard;
    assert!((55..=70).contains(&ago), "heard {ago} s ago");
    // Heard anew: the Hub is told.
    mock.hear(DOOR, &[(45, json!(true))]);
    door.until(|event| {
        matches!(event, BusEvent::Availability(change)
            if change.online && change.last_seen.is_some_and(|at| at.as_second() > heard))
    })
    .await;
    // Not responding: when it was last heard is still told.
    mock.set_away(true);
    gateway.online(false).await;
    door.until(|event| {
        matches!(event, BusEvent::Availability(change)
            if !change.online && change.last_seen.is_some_and(|at| at.as_second() > heard))
    })
    .await;
}

// ---------------------------------------------------------------------------
// Devices that ask for HTTPS (factory firmware 2.0.0 and later)
// ---------------------------------------------------------------------------

use crate::mock::{Redirect, Redirected};

/// The entry of a device that asked for HTTPS when it was added: its key
/// as it is now.
fn pinned_config_for(mock: &MockShelly, components: Vec<Component>) -> ShellyConfig {
    let mut config = config_for(mock, components);
    config.https = Some(Https::new(
        mock.key_pin().expect("a device with HTTPS"),
        mock.https_port().expect("a device with HTTPS"),
    ));
    config
}

/// Requests the device took over plain HTTP (redirects are not requests).
fn plain_calls(mock: &MockShelly) -> usize {
    mock.calls()
        .iter()
        .filter(|call| matches!(call.channel, "http" | "ws"))
        .count()
}

#[tokio::test]
async fn a_device_that_asked_for_https_is_reached_only_there() {
    let mock = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    let mut device = start(pinned_config_for(&mock, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    device.state("main", on(false)).await;
    device
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    device.state("main", on(true)).await;
    // Pushed over its secure WebSocket.
    mock.change("switch:0", json!({ "output": false, "source": "button" }));
    device.state("main", on(false)).await;

    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.channel == "https" && call.method == "Switch.Set")
    );
    assert!(calls.iter().any(|call| call.channel == "wss"));
    assert_eq!(plain_calls(&mock), 0, "never plain HTTP: {calls:?}");
    assert_eq!(mock.redirected(), 0, "not even a request to be redirected");

    // The same device later (a restart of the home): its key, nothing else.
    drop(device);
    let mut again = start(pinned_config_for(&mock, PLUG.to_vec()), nothing_heard());
    again.online(true).await;
    again
        .run("main", Command::OnOff(OnOffCommand::Toggle))
        .await
        .unwrap();
    again.state("main", on(true)).await;
    assert_eq!(plain_calls(&mock), 0);
    assert_eq!(mock.redirected(), 0);
}

#[tokio::test]
async fn a_changed_key_is_refused_never_pinned_again() {
    for push in [true, false] {
        let mock = MockShelly::start(MockDevice::plug().factory_2())
            .await
            .unwrap();
        let mut config = pinned_config_for(&mock, PLUG.to_vec());
        config.push = push;
        let pinned = config.https;
        let mut device = start(config, nothing_heard());
        device.online(true).await;
        device.state("main", on(false)).await;
        let before = mock.calls().len();

        // A reset, a new certificate, or something else in its place: the
        // open channel is closed, and every new connection shows a new key.
        mock.change_key().unwrap();
        mock.set_push(false);
        device.online(false).await;
        assert!(matches!(
            device.run("main", Command::OnOff(OnOffCommand::On)).await,
            Err(DriverError::Offline)
        ));
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Nothing reached it after the key changed, and the entry still
        // holds the key it was added with.
        assert_eq!(mock.calls().len(), before, "{:?}", mock.calls());
        assert_eq!(device.driver.config().https, pinned);
        assert_eq!(plain_calls(&mock), 0);
        assert_eq!(mock.redirected(), 0);
        while let Ok(event) = device.events.try_recv() {
            assert!(
                !matches!(
                    event,
                    BusEvent::Availability(AvailabilityChange { online: true, .. })
                ),
                "{event:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_device_that_asks_for_https_without_a_key_is_refused() {
    // An entry written by hand, or before VESTA knew: no key for it. The
    // home does not take the first key it meets later; a person adds the
    // device again from the panel.
    let mock = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    let mut device = start(config_for(&mock, PLUG.to_vec()), nothing_heard());
    tokio::time::sleep(Duration::from_millis(600)).await;
    while let Ok(event) = device.events.try_recv() {
        assert!(!matches!(event, BusEvent::State(_)), "{event:?}");
        assert!(
            !matches!(
                event,
                BusEvent::Availability(AvailabilityChange { online: true, .. })
            ),
            "{event:?}"
        );
    }
    assert!(matches!(
        device.run("main", Command::OnOff(OnOffCommand::On)).await,
        Err(DriverError::Offline)
    ));
    assert!(mock.redirected() > 0, "it asked");
    assert!(
        mock.calls().is_empty(),
        "nothing went to HTTPS: {:?}",
        mock.calls()
    );
    assert_eq!(device.driver.config().https, None);
}

#[tokio::test]
async fn follows_a_device_with_https_to_its_new_address_by_its_key() {
    let old = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    // Something else that claims its id, with a key of its own.
    let impostor = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    // The same id over plain HTTP: not it either (never plain HTTP to it).
    let plain = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut device = start(pinned_config_for(&old, PLUG.to_vec()), nothing_heard());
    device.online(true).await;
    let new = old.moved().await.unwrap();
    // On loopback the HTTPS port is new too; a real device keeps 443.
    let mut config = pinned_config_for(&old, PLUG.to_vec());
    config.https = Some(Https::new(
        old.key_pin().unwrap(),
        new.https_port().unwrap(),
    ));
    drop(device);
    let finder = Arc::new(Fixed(vec![heard(&impostor), heard(&plain), heard(&new)]));
    let mut device = start(config, finder);
    // Its address changed.
    old.set_away(true);
    device.online(true).await;
    device
        .run("main", Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    assert!(new.methods().contains(&"Switch.Set".to_owned()));
    for other in [&impostor, &plain] {
        assert!(!other.methods().contains(&"Switch.Set".to_owned()));
        assert_eq!(plain_calls(other), 0, "{:?}", other.calls());
    }
    assert_eq!(plain_calls(&new), 0);
}

#[tokio::test]
async fn signs_in_to_a_protected_device_over_https() {
    for push in [true, false] {
        let mock = MockShelly::start(MockDevice::plug().factory_2().with_password("s3cret pass"))
            .await
            .unwrap();
        let mut config = pinned_config_for(&mock, PLUG.to_vec());
        config.password = Some(Password::new("s3cret pass"));
        config.push = push;
        let mut device = start(config, nothing_heard());
        device.online(true).await;
        device
            .run("main", Command::OnOff(OnOffCommand::On))
            .await
            .unwrap();
        device.state("main", on(true)).await;
        mock.expire_nonce();
        device
            .run("main", Command::OnOff(OnOffCommand::Off))
            .await
            .unwrap();
        device.state("main", on(false)).await;
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.channel == "https" && c.method == "Switch.Set" && c.authenticated)
        );
        if push {
            assert!(calls.iter().any(|c| c.channel == "wss" && c.authenticated));
        }
        assert_eq!(mock.refused_passwords(), 0);
        assert_eq!(plain_calls(&mock), 0);
    }
}

#[tokio::test]
async fn sensors_are_heard_through_a_device_with_https() {
    let mock = MockShelly::start(MockDevice::gateway().factory_2())
        .await
        .unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        pinned_config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact, Part::Battery], &hearing, LONG);
    gateway.online(true).await;
    door.online(true).await;
    door.state("main", contact(false)).await;
    mock.hear(DOOR, &[(45, json!(true))]);
    door.state("main", contact(true)).await;
    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.channel == "https" && c.method == "Shelly.GetComponents"),
        "{calls:?}"
    );
    assert_eq!(plain_calls(&mock), 0);
}

#[tokio::test]
async fn the_search_finds_both_kinds_and_pins_the_new_one() {
    let plain = MockShelly::start(MockDevice::plug().with_name("Desk lamp"))
        .await
        .unwrap();
    let moved = MockShelly::start(
        MockDevice::pro_4pm()
            .with_name("Kitchen box")
            .redirecting(Redirect::Moved, Redirected::All),
    )
    .await
    .unwrap();
    let permanent = MockShelly::start(
        MockDevice::dimmer()
            .with_name("Hall dimmer")
            .redirecting(Redirect::Permanent, Redirected::All),
    )
    .await
    .unwrap();
    let shelly = provider(&[&plain, &moved, &permanent]);
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let shown: Vec<(&str, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("Desk lamp", FoundStatus::Ready),
            ("Hall dimmer", FoundStatus::Ready),
            ("Kitchen box", FoundStatus::Ready),
        ]
    );
    let chosen: Vec<String> = found.iter().map(|thing| thing.id.clone()).collect();
    let entries = flow.finish(&chosen).await.unwrap();
    let by_name = |name: &str| {
        entry(
            entries
                .iter()
                .find(|entry| entry.name == name)
                .expect("added"),
        )
    };
    assert_eq!(by_name("Desk lamp").https, None, "plain HTTP, as always");
    for (name, mock) in [("Kitchen box", &moved), ("Hall dimmer", &permanent)] {
        let config = by_name(name);
        assert_eq!(
            config.https,
            Some(Https::new(
                mock.key_pin().unwrap(),
                mock.https_port().unwrap()
            )),
            "{name}: its key and port, from either kind of redirect"
        );
        assert_eq!(config.host, mock.host());
        // Asked over HTTPS after the redirect, and nothing but reading.
        assert!(mock.calls().iter().all(|c| c.channel == "https"));
        assert!(mock.methods().iter().all(|m| m.starts_with("Shelly.Get")));
    }
    // Every entry runs.
    for added in &entries {
        let mut device = start(entry(added), nothing_heard());
        device.online(true).await;
    }
}

#[tokio::test]
async fn a_protected_device_with_https_is_opened_by_its_password() {
    let mock = MockShelly::start(
        MockDevice::plug()
            .with_name("Garden plug")
            .factory_2()
            .with_password("right"),
    )
    .await
    .unwrap();
    let shelly = provider(&[&mock]);
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    assert!(matches!(settled(flow.as_mut()).await, FlowStep::Ask { .. }));
    flow.answer("right").await.unwrap();
    let FlowStep::Review { found } = flow.step().await else {
        panic!("expected the list");
    };
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    let config = entry(&entries[0]);
    assert_eq!(config.password, Some(Password::new("right")));
    assert_eq!(
        config.https.map(|https| https.public_key_sha256),
        mock.key_pin()
    );
    assert!(
        mock.calls()
            .iter()
            .filter(|c| c.authenticated)
            .all(|c| c.channel == "https"),
        "the password only ever went over HTTPS"
    );
    assert_eq!(plain_calls(&mock), 0);
}

#[tokio::test]
async fn a_device_that_redirects_only_some_requests_still_works() {
    // Only `POST /rpc`: met over HTTPS when added, then HTTPS and its
    // secure WebSocket.
    let rpc_only = MockShelly::start(
        MockDevice::plug()
            .with_name("Desk lamp")
            .redirecting(Redirect::Moved, Redirected::OnlyRpc),
    )
    .await
    .unwrap();
    // Only the WebSocket: `POST /rpc` answers plain, so it is added as a
    // plain device and read now and then (no push channel).
    let ws_only = MockShelly::start(
        MockDevice::plug()
            .with_id("shellyplusplugs-000000000002")
            .with_name("Lamp two")
            .redirecting(Redirect::Permanent, Redirected::OnlyWebSocket),
    )
    .await
    .unwrap();
    let shelly = provider(&[&rpc_only, &ws_only]);
    let mut flow = shelly.begin(Vec::new()).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let chosen: Vec<String> = found.iter().map(|thing| thing.id.clone()).collect();
    let entries = flow.finish(&chosen).await.unwrap();
    let config_of = |mock: &MockShelly| {
        entries
            .iter()
            .map(entry)
            .find(|config| config.device_id.as_deref() == Some(mock.id().as_str()))
            .expect("added")
    };
    let secure = config_of(&rpc_only);
    assert!(secure.https.is_some());
    let plain = config_of(&ws_only);
    assert_eq!(plain.https, None);

    for (config, mock) in [(secure, &rpc_only), (plain, &ws_only)] {
        let mut device = start(config, nothing_heard());
        device.online(true).await;
        device
            .run("main", Command::OnOff(OnOffCommand::On))
            .await
            .unwrap();
        device.state("main", on(true)).await;
        assert!(mock.methods().contains(&"Switch.Set".to_owned()));
    }
    assert!(rpc_only.calls().iter().any(|c| c.channel == "wss"));
    assert_eq!(plain_calls(&rpc_only), 0);
    assert!(ws_only.calls().iter().all(|c| c.channel == "http"));
}

#[tokio::test]
async fn a_device_of_the_home_with_a_changed_key_is_never_sent_its_password() {
    let mock = MockShelly::start(MockDevice::gateway().factory_2().with_password("right"))
        .await
        .unwrap();
    let pinned = pinned_config_for(&mock, PLUG.to_vec());
    let home: Vec<DeviceConfig> = vec![
        serde_json::from_value(json!({
            "id": "hall", "name": "Hall", "driver": "shelly",
            "config": {
                "host": pinned.host, "device_id": mock.id(), "password": "right",
                "https": pinned.https,
                "components": [{ "type": "switch", "id": 0, "power": true }]
            }
        }))
        .unwrap(),
    ];
    mock.change_key().unwrap();
    let shelly = provider(&[&mock]);
    let mut flow = shelly.begin(home.clone()).await.unwrap();
    // Asked over HTTPS to its key only: another key answers, so nothing
    // is asked and nothing is offered (the driver says what to do).
    assert!(matches!(
        settled(flow.as_mut()).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    ));
    assert!(mock.calls().is_empty(), "{:?}", mock.calls());
    assert_eq!(mock.redirected(), 0, "never plain HTTP");
}

#[tokio::test]
async fn the_search_asks_a_pinned_device_of_the_home_only_over_https() {
    let mock = MockShelly::start(MockDevice::plug().factory_2())
        .await
        .unwrap();
    let pinned = pinned_config_for(&mock, PLUG.to_vec());
    let home: Vec<DeviceConfig> = vec![
        serde_json::from_value(json!({
            "id": "desk_lamp", "name": "Desk lamp", "driver": "shelly",
            "config": serde_json::to_value(&pinned).unwrap()
        }))
        .unwrap(),
    ];
    let mut flow = provider(&[&mock]).begin(home).await.unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "Desk lamp");
    assert_eq!(found[0].status, FoundStatus::AlreadyAdded);
    assert_eq!(mock.redirected(), 0, "not even asked who it is in plain");
    assert_eq!(plain_calls(&mock), 0);
}

#[tokio::test]
async fn two_things_answering_as_one_device_are_not_offered() {
    // A device that asks for HTTPS, and something on plain HTTP that
    // claims its id (it would always answer first).
    let real = MockShelly::start(MockDevice::plug().with_name("Garden plug").factory_2())
        .await
        .unwrap();
    let impostor = MockShelly::start(MockDevice::plug().with_name("Garden plug"))
        .await
        .unwrap();
    let other = MockShelly::start(MockDevice::dimmer().with_name("Hall dimmer"))
        .await
        .unwrap();
    assert_eq!(real.id(), impostor.id());
    let mut flow = provider(&[&real, &impostor, &other])
        .begin(Vec::new())
        .await
        .unwrap();
    let FlowStep::Review { found } = settled(flow.as_mut()).await else {
        panic!("expected the list");
    };
    let names: Vec<&str> = found.iter().map(|thing| thing.name.as_str()).collect();
    assert_eq!(names, ["Hall dimmer"], "neither of the two is offered");
}

#[tokio::test]
async fn an_entry_without_a_key_is_not_followed_to_something_else() {
    // The device asks for HTTPS and its entry has no key: refused at its
    // address, and not looked for elsewhere, where something on plain HTTP
    // claims its id.
    let real = MockShelly::start(MockDevice::plug().factory_2().with_password("right"))
        .await
        .unwrap();
    let impostor = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut config = config_for(&real, PLUG.to_vec());
    config.password = Some(Password::new("right"));
    let mut device = start(config, Arc::new(Fixed(vec![heard(&impostor)])));
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    while let Ok(event) = device.events.try_recv() {
        assert!(
            !matches!(
                event,
                BusEvent::Availability(AvailabilityChange { online: true, .. })
            ),
            "{event:?}"
        );
    }
    assert!(impostor.calls().is_empty(), "{:?}", impostor.calls());
    assert!(real.calls().is_empty(), "{:?}", real.calls());
}

// ---------------------------------------------------------------------------
// Pairing a new Bluetooth sensor from the panel
// ---------------------------------------------------------------------------

/// The home's entry for the pretend gateway, with its password if any.
fn gateway_entry(mock: &MockShelly, password: Option<&str>) -> DeviceConfig {
    let mut config = json!({
        "host": mock.host(), "device_id": mock.id(),
        "components": [{ "type": "switch", "id": 0, "power": true }]
    });
    if let Some(password) = password {
        config["password"] = password.into();
    }
    serde_json::from_value(json!({
        "id": "hall_switch", "name": "Hall switch", "driver": "shelly", "config": config
    }))
    .unwrap()
}

async fn review(flow: &mut dyn AccountFlow) -> Vec<vesta_core::FoundThing> {
    match settled(flow).await {
        FlowStep::Review { found } => found,
        other => panic!("expected the list, got {other:?}"),
    }
}

#[tokio::test]
async fn pairs_a_new_sensor_with_a_device_of_the_home() {
    let mock =
        MockShelly::start(MockDevice::gateway_with_new_sensors().with_password("s3cret pass"))
            .await
            .unwrap();
    let pairing = crate::blu::pairing::quick();
    assert_eq!(pairing.info().id, "shelly_blu_sensors");
    let mut flow = pairing
        .begin(vec![gateway_entry(&mock, Some("s3cret pass"))])
        .await
        .unwrap();
    assert!(matches!(flow.step().await, FlowStep::Working { .. }));
    let found = review(flow.as_mut()).await;
    let shown: Vec<(&str, FoundStatus, bool)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.status, thing.note.is_some()))
        .collect();
    assert_eq!(
        shown,
        [
            // The strongest first.
            ("Shelly BLU HT", FoundStatus::Ready, false),
            // Locked with a code: not paired here, with words to act on.
            ("Shelly BLU DoorWindow", FoundStatus::Unsupported, true),
        ]
    );
    let note = found[1].note.as_ref().unwrap();
    assert!(
        note.en.contains("Shelly app") && note.es.contains("app Shelly"),
        "{note:?}"
    );

    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    let ht = &entries[0];
    assert_eq!(ht.id, "shelly_blu_ht");
    assert_eq!(ht.name, "Shelly BLU HT");
    assert_eq!(
        ht.config,
        json!({ "blu": { "addr": crate::mock::NEW_HT, "model": 3,
                         "parts": ["temperature", "humidity", "battery"] } })
    );
    // Paired with the device, with the two values VESTA shows.
    assert!(mock.has_blu(crate::mock::NEW_HT));
    assert_eq!(mock.blu_values(crate::mock::NEW_HT), [0x2E, 0x45]);
    // Never the locked one.
    assert!(!mock.has_blu(crate::mock::LOCKED_DOOR));
    let methods = mock.methods();
    for method in &methods {
        assert!(rpc::Request::METHODS.contains(&method.as_str()), "{method}");
    }
    // Counted once signed in (a first try is answered with the challenge).
    let accepted: Vec<String> = mock
        .calls()
        .into_iter()
        .filter(|call| call.authenticated)
        .map(|call| call.method)
        .collect();
    let count = |name: &str| accepted.iter().filter(|m| *m == name).count();
    assert_eq!(count("BTHome.StartDeviceDiscovery"), 1);
    assert_eq!(count("BTHome.AddDevice"), 1);
    assert_eq!(count("BTHome.AddSensor"), 2);
    assert_eq!(count("BTHome.DeleteDevice"), 0);
    // Nothing was done without the password: every pairing request that
    // was not signed in was refused with the challenge.
    assert!(mock.refused_passwords() == 0);

    // From then on the device's own driver hears it.
    let hearing = Hearing::new();
    let mut config = config_for(&mock, PLUG.to_vec());
    config.password = Some(Password::new("s3cret pass"));
    let mut gateway = start_hearing(config, nothing_heard(), Arc::clone(&hearing));
    gateway.online(true).await;
    let blu = crate::blu::BluEntry::from_value(&ht.config).unwrap().blu;
    let mut sensor = running(Arc::new(
        BluDriver::new(blu, Arc::clone(&hearing))
            .unwrap()
            .with_silence(LONG),
    ));
    mock.hear(
        crate::mock::NEW_HT,
        &[(0x45, json!(21.5)), (0x2E, json!(40))],
    );
    sensor.online(true).await;
    sensor
        .state(
            "main",
            vesta_core::TemperatureState { celsius: 21.5 }.into(),
        )
        .await;
}

#[tokio::test]
async fn a_pairing_that_stops_halfway_is_undone_or_carried_on() {
    let mock = MockShelly::start(MockDevice::gateway_with_new_sensors())
        .await
        .unwrap();
    let home = || vec![gateway_entry(&mock, None)];
    let pairing = crate::blu::pairing::quick();
    let ht = |found: &[vesta_core::FoundThing]| {
        found
            .iter()
            .find(|thing| thing.name == "Shelly BLU HT")
            .unwrap()
            .id
            .clone()
    };

    // Its values cannot be added: the pairing is undone.
    mock.fail("BTHome.AddSensor", true);
    let mut flow = pairing.begin(home()).await.unwrap();
    let found = review(flow.as_mut()).await;
    assert_eq!(flow.finish(&[ht(&found)]).await, Err(AccountFailure::Other));
    assert!(!mock.has_blu(crate::mock::NEW_HT), "nothing left behind");
    assert!(mock.methods().contains(&"BTHome.DeleteDevice".to_owned()));

    // Nor can it be undone (the device stops answering those): it stays
    // paired, reporting nothing…
    mock.fail("BTHome.DeleteDevice", true);
    let mut flow = pairing.begin(home()).await.unwrap();
    let found = review(flow.as_mut()).await;
    assert_eq!(flow.finish(&[ht(&found)]).await, Err(AccountFailure::Other));
    assert!(mock.has_blu(crate::mock::NEW_HT));
    assert!(mock.blu_values(crate::mock::NEW_HT).is_empty());

    // …and pairing it again carries it on: no second add, only its values.
    mock.fail("BTHome.AddSensor", false);
    mock.fail("BTHome.DeleteDevice", false);
    let adds = mock
        .methods()
        .iter()
        .filter(|m| *m == "BTHome.AddDevice")
        .count();
    let mut flow = pairing.begin(home()).await.unwrap();
    let found = review(flow.as_mut()).await;
    let entries = flow.finish(&[ht(&found)]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(mock.blu_values(crate::mock::NEW_HT), [0x2E, 0x45]);
    assert_eq!(
        mock.methods()
            .iter()
            .filter(|m| *m == "BTHome.AddDevice")
            .count(),
        adds
    );
}

#[tokio::test]
async fn a_sensor_that_has_not_spoken_yet_gets_its_documented_values() {
    let mock = MockShelly::start(MockDevice::gateway_with_new_sensors().quiet(crate::mock::NEW_HT))
        .await
        .unwrap();
    let mut flow = crate::blu::pairing::quick()
        .begin(vec![gateway_entry(&mock, None)])
        .await
        .unwrap();
    let found = review(flow.as_mut()).await;
    assert_eq!(found[0].name, "Shelly BLU HT");
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(mock.blu_values(crate::mock::NEW_HT), [0x2E, 0x45]);
    assert!(
        mock.methods()
            .iter()
            .filter(|m| *m == "BTHomeDevice.GetKnownObjects")
            .count()
            > 1,
        "asked again while it said nothing"
    );
}

#[tokio::test]
async fn nothing_in_the_home_can_listen() {
    let pairing = crate::blu::pairing::quick();
    // No Shelly device at all.
    let mut flow = pairing.begin(Vec::new()).await.unwrap();
    assert_eq!(
        flow.step().await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    // A Plus plug cannot listen: never asked to look.
    let plug = MockShelly::start(MockDevice::plug()).await.unwrap();
    let mut flow = pairing
        .begin(vec![gateway_entry(&plug, None)])
        .await
        .unwrap();
    assert_eq!(
        settled(flow.as_mut()).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    assert_eq!(plug.methods(), ["Shelly.GetDeviceInfo"]);
}

#[tokio::test]
async fn a_device_watched_only_or_read_now_and_then_is_never_asked() {
    let mock = MockShelly::start(MockDevice::gateway_with_new_sensors())
        .await
        .unwrap();
    let pairing = crate::blu::pairing::quick();
    for (key, value) in [("read_only", json!(true)), ("push", json!(false))] {
        let mut entry = gateway_entry(&mock, None);
        entry.config[key] = value;
        let mut flow = pairing.begin(vec![entry]).await.unwrap();
        assert_eq!(
            settled(flow.as_mut()).await,
            FlowStep::Failed {
                reason: AccountFailure::NothingFound
            },
            "{key}"
        );
    }
    // Nor one saved without its own id.
    let mut entry = gateway_entry(&mock, None);
    entry.config.as_object_mut().unwrap().remove("device_id");
    let mut flow = pairing.begin(vec![entry]).await.unwrap();
    assert!(matches!(
        settled(flow.as_mut()).await,
        FlowStep::Failed { .. }
    ));
    assert!(mock.methods().is_empty(), "{:?}", mock.methods());
}

#[tokio::test]
async fn nothing_is_written_to_another_device_at_the_address() {
    let mock = MockShelly::start(MockDevice::gateway_with_new_sensors())
        .await
        .unwrap();
    let mut flow = crate::blu::pairing::quick()
        .begin(vec![gateway_entry(&mock, None)])
        .await
        .unwrap();
    let found = review(flow.as_mut()).await;
    // Another device took the address while the person chose.
    mock.replace_with("shelly1pmminig3-000000000009");
    assert_eq!(
        flow.finish(&[found[0].id.clone()]).await,
        Err(AccountFailure::Other)
    );
    assert!(!mock.methods().iter().any(|m| m == "BTHome.AddDevice"));
}

#[tokio::test]
async fn a_sensor_paired_with_one_device_is_carried_on_there() {
    // The first device already has the H&T (a pairing that stopped); the
    // second hears it better.
    let first = MockShelly::start(
        MockDevice::gateway_with_new_sensors().with_paired(crate::mock::NEW_HT, 0x0003),
    )
    .await
    .unwrap();
    let second = MockShelly::start(
        MockDevice::gateway()
            .with_id("shelly1pmminig3-000000000002")
            .with_nearby(crate::mock::NEW_HT, 0x0003, "SBHT-003C", -40, false),
    )
    .await
    .unwrap();
    let mut second_entry = gateway_entry(&second, None);
    second_entry.id = DeviceId::new("kitchen_switch").unwrap();
    let mut flow = crate::blu::pairing::quick()
        .begin(vec![gateway_entry(&first, None), second_entry])
        .await
        .unwrap();
    let found = review(flow.as_mut()).await;
    let ht = found
        .iter()
        .find(|thing| thing.name == "Shelly BLU HT")
        .unwrap();
    assert_eq!(ht.status, FoundStatus::Ready);
    let entries = flow.finish(std::slice::from_ref(&ht.id)).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(first.blu_values(crate::mock::NEW_HT), [0x2E, 0x45]);
    assert!(!second.has_blu(crate::mock::NEW_HT), "never paired twice");
}

#[tokio::test]
async fn pairs_through_a_device_that_asked_for_https() {
    let mock = MockShelly::start(
        MockDevice::gateway_with_new_sensors()
            .factory_2()
            .with_password("s3cret pass"),
    )
    .await
    .unwrap();
    let mut config = pinned_config_for(&mock, PLUG.to_vec());
    config.password = Some(Password::new("s3cret pass"));
    let entry: DeviceConfig = serde_json::from_value(json!({
        "id": "hall_switch", "name": "Hall switch", "driver": "shelly",
        "config": serde_json::to_value(&config).unwrap()
    }))
    .unwrap();
    let mut flow = crate::blu::pairing::quick()
        .begin(vec![entry])
        .await
        .unwrap();
    let found = review(flow.as_mut()).await;
    assert_eq!(found[0].name, "Shelly BLU HT");
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(mock.blu_values(crate::mock::NEW_HT), [0x2E, 0x45]);
    // Looked for over its secure WebSocket, paired over HTTPS: never plain.
    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.channel == "wss" && call.method == "BTHome.StartDeviceDiscovery")
    );
    assert!(
        calls
            .iter()
            .any(|call| call.channel == "https" && call.method == "BTHome.AddDevice")
    );
    assert_eq!(plain_calls(&mock), 0, "{calls:?}");
}

#[tokio::test]
async fn a_sensor_is_heard_through_a_device_that_asked_for_https() {
    let mock = MockShelly::start(MockDevice::gateway().factory_2())
        .await
        .unwrap();
    let hearing = Hearing::new();
    let mut gateway = start_hearing(
        pinned_config_for(&mock, PLUG.to_vec()),
        nothing_heard(),
        Arc::clone(&hearing),
    );
    let mut door = sensor(DOOR, &[Part::Contact], &hearing, LONG);
    gateway.online(true).await;
    let BusEvent::Availability(first) = door
        .until(|event| matches!(event, BusEvent::Availability(_)))
        .await
    else {
        unreachable!();
    };
    assert!(first.online && first.last_seen.is_some());
    door.state("main", contact(false)).await;
    mock.hear(DOOR, &[(45, json!(true))]);
    door.state("main", contact(true)).await;
    // Which sensor is which was read over HTTPS too; nothing went plain.
    assert!(
        mock.calls()
            .iter()
            .any(|call| call.channel == "https" && call.method == "Shelly.GetComponents")
    );
    assert_eq!(plain_calls(&mock), 0, "{:?}", mock.calls());
}
