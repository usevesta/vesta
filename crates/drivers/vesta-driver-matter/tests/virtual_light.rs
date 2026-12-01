//! The Matter driver against a virtual white-tone light, all on loopback:
//! added to the home's fabric (without attestation: `test-support`), its
//! descriptor read into a device entry, switched, dimmed and toned through
//! the `DeviceDriver` with the state coming back through the subscription,
//! the controller restarted from the same folder (same fabric, same device),
//! and VESTA taken off the device.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use support::light::{PASSCODE, VirtualLight};
use tokio::sync::mpsc;
use vesta_core::bus::BusEvent;
use vesta_core::capability::CapabilityState;
use vesta_core::command::{ColorTemperatureCommand, LevelCommand, OnOffCommand};
use vesta_core::units::Percent;
use vesta_core::{Command, DeviceDriver, DeviceId, EndpointId, EventSink};
use vesta_driver_matter::config::MatterConfig;
use vesta_driver_matter::{
    ControllerOptions, MatterController, MatterDevice, Unsealed, endpoints_from,
};

fn temp_home() -> PathBuf {
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "vesta-matter-it-{}",
        suffix
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits for the capability state `want` to be published.
async fn state(rx: &mut mpsc::Receiver<BusEvent>, want: impl Fn(&CapabilityState) -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await {
                Some(BusEvent::State(change)) if want(&change.state) => return,
                Some(_) => continue,
                None => panic!("the driver stopped"),
            }
        }
    })
    .await
    .expect("the state within 20 s");
}

async fn online(rx: &mut mpsc::Receiver<BusEvent>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await {
                Some(BusEvent::Availability(change)) if change.online => return,
                Some(_) => continue,
                None => panic!("the driver stopped"),
            }
        }
    })
    .await
    .expect("online within 20 s");
}

fn run_device(
    device: Arc<MatterDevice>,
) -> (mpsc::Receiver<BusEvent>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(256);
    let sink = EventSink::new(DeviceId::new("lamp").unwrap(), tx);
    let task = tokio::spawn(async move {
        let _ = device.run(sink).await;
    });
    (rx, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_light_is_added_switched_kept_and_removed() {
    let light = VirtualLight::start();
    let home = temp_home();
    let controller =
        MatterController::start(&home, Arc::new(Unsealed), ControllerOptions::loopback()).unwrap();

    // Added to the home's fabric, then described.
    let added = controller
        .commission_unverified(light.address, PASSCODE)
        .await
        .unwrap();
    assert!(added.fabric_index >= 1);
    let described = controller.describe(added.node_id).await.unwrap();
    let endpoints = endpoints_from(&described);
    assert_eq!(endpoints.len(), 1, "{described:?}");
    let entry = serde_json::to_value(MatterConfig {
        node_id: added.node_id,
        fabric_index: added.fabric_index,
        verified: false,
        address: Some(added.address),
        endpoints,
    })
    .unwrap();
    let config = MatterConfig::from_value(&entry).unwrap();
    let main = &config.endpoints[0];
    assert!(main.on_off && main.level);
    let range = main.color_temperature.expect("white tone");
    assert_eq!((range.min_kelvin, range.max_kelvin), (2000, 6536));

    // Through the driver: the subscription's first report, then commands
    // confirmed by the reports that follow.
    let device = Arc::new(MatterDevice::from_config(&entry, controller.clone()).unwrap());
    let (mut rx, task) = run_device(device.clone());
    online(&mut rx).await;
    let main_id = EndpointId::main();
    device
        .execute(&main_id, Command::OnOff(OnOffCommand::On))
        .await
        .unwrap();
    state(
        &mut rx,
        |s| matches!(s, CapabilityState::OnOff(on) if on.on),
    )
    .await;
    device
        .execute(
            &main_id,
            Command::Level(LevelCommand::Set {
                level: Percent::new(30).unwrap(),
                transition_ms: None,
            }),
        )
        .await
        .unwrap();
    state(
        &mut rx,
        |s| matches!(s, CapabilityState::Level(l) if l.level.get() == 30),
    )
    .await;
    device
        .execute(
            &main_id,
            Command::ColorTemperature(ColorTemperatureCommand::Set {
                kelvin: 3000,
                transition_ms: None,
            }),
        )
        .await
        .unwrap();
    state(
        &mut rx,
        |s| matches!(s, CapabilityState::ColorTemperature(t) if t.kelvin.abs_diff(3000) <= 10),
    )
    .await;
    // What the light does not have is refused, not faked.
    assert!(
        device
            .execute(
                &EndpointId::new("other").unwrap(),
                Command::OnOff(OnOffCommand::Off)
            )
            .await
            .is_err()
    );
    task.abort();
    controller.stop();
    drop(controller);

    // The same home after a restart: the same fabric reaches the same light.
    let controller =
        MatterController::start(&home, Arc::new(Unsealed), ControllerOptions::loopback()).unwrap();
    let device = Arc::new(MatterDevice::from_config(&entry, controller.clone()).unwrap());
    let (mut rx, task) = run_device(device.clone());
    online(&mut rx).await;
    device
        .execute(&main_id, Command::OnOff(OnOffCommand::Off))
        .await
        .unwrap();
    state(
        &mut rx,
        |s| matches!(s, CapabilityState::OnOff(on) if !on.on),
    )
    .await;
    task.abort();

    // VESTA taken off the light: its fabric is gone from it.
    let before = light.fabrics();
    assert!(before >= 1);
    controller
        .remove(added.node_id, added.fabric_index)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while light.fabrics() >= before {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the fabric removed");
    controller.stop();
    std::fs::remove_dir_all(home).unwrap();
}
