//! The Matter driver against a virtual white-tone light, all on loopback.
//!
//! - Adding it: refused against the roots a real home trusts (its
//!   credentials are the CHIP SDK's test ones), with nothing left on it;
//!   added once the household says "add anyway", marked unverified; and
//!   verified against the CHIP SDK's test root (`test-support`), the panels'
//!   tag as its administrator.
//! - Its descriptor read into a device entry, switched, dimmed and toned
//!   through the `DeviceDriver` with the state coming back through the
//!   subscription, the controller restarted from the same folder (same
//!   fabric, same device), and VESTA taken off the device.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use vesta_core::bus::BusEvent;
use vesta_core::capability::CapabilityState;
use vesta_core::command::{ColorTemperatureCommand, LevelCommand, OnOffCommand};
use vesta_core::units::Percent;
use vesta_core::{Command, DeviceDriver, DeviceId, EndpointId, EventSink};
use vesta_driver_matter::config::MatterConfig;
use vesta_driver_matter::testing::light::{PASSCODE, VirtualLight};
use vesta_driver_matter::testing::test_roots;
use vesta_driver_matter::{
    ControllerOptions, MatterController, MatterDevice, NotAdded, Policy, Unsealed, Unverified,
    Verdict, endpoints_from,
};

/// The panels' CASE Authenticated Tag as an access-control subject.
const PANELS_SUBJECT: u64 = 0xFFFF_FFFD_5645_0001;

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

    // Against the roots a real home trusts: not recognised, refused, and
    // nothing left on the light.
    let refused = controller
        .commission(light.address, PASSCODE, Unverified::Refuse)
        .await;
    assert!(
        matches!(refused, Err(NotAdded::NotVerified(Verdict::NotRecognised))),
        "{refused:?}"
    );
    assert_eq!(light.fabrics(), 0);

    // The household is asked; "no" refuses, as above.
    let (questions, mut asked) = mpsc::unbounded_channel();
    let answering = tokio::spawn(async move {
        let question: vesta_driver_matter::Question = asked.recv().await.unwrap();
        assert!(matches!(question.verdict, Verdict::NotRecognised));
        question.answer.send(false).unwrap();
    });
    let refused = controller
        .commission(light.address, PASSCODE, Unverified::Ask(questions))
        .await;
    answering.await.unwrap();
    assert!(
        matches!(refused, Err(NotAdded::NotVerified(_))),
        "{refused:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(light.fabrics(), 0);

    // "Add anyway" (another light): added, marked unverified for good.
    let other = VirtualLight::start();
    let (questions, mut asked) = mpsc::unbounded_channel();
    let answering = tokio::spawn(async move {
        let question: vesta_driver_matter::Question = asked.recv().await.unwrap();
        question.answer.send(true).unwrap();
    });
    let anyway = controller
        .commission(other.address, PASSCODE, Unverified::Ask(questions))
        .await
        .unwrap();
    answering.await.unwrap();
    assert!(!anyway.verified);
    assert_eq!(other.fabrics(), 1);
    drop(other);

    // Verified against the CHIP SDK's test root, the panels as its admin.
    let added = controller
        .commission_with(
            light.address,
            PASSCODE,
            test_roots(),
            Policy::TestDevices,
            Unverified::Refuse,
        )
        .await
        .unwrap();
    assert!(added.verified);
    assert_eq!((added.vendor_id, added.product_id), (0xFFF1, 0x8001));
    assert!(added.fabric_index >= 1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !light.admins().contains(&PANELS_SUBJECT) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the panels' tag administers the light");
    assert!(
        !light.admins().contains(&controller.controller_node_id()),
        "{:x?}",
        light.admins()
    );
    let described = controller.describe(added.node_id).await.unwrap();
    let endpoints = endpoints_from(&described);
    assert_eq!(endpoints.len(), 1, "{described:?}");
    let entry = serde_json::to_value(MatterConfig {
        node_id: added.node_id,
        fabric_index: added.fabric_index,
        verified: added.verified,
        address: Some(added.address),
        endpoints,
    })
    .unwrap();
    let config = MatterConfig::from_value(&entry).unwrap();
    let main = &config.endpoints[0];
    assert!(config.verified);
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
    controller.remove(added.node_id).await.unwrap();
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

/// The flow behind "It's already in another app", without the Hub: a
/// number that is well formed but not the light's is refused by the light
/// and asked again; the right one lists it; leaving at the list releases it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_light_wrong_number_then_left_at_the_list_is_released() {
    use rs_matter::BasicCommData;
    use rs_matter::pairing::{Spake2pVerifierPassword, Spake2pVerifierPasswordRef};
    use rs_matter::dm::devices::test::TEST_BASIC_COMM;
    use vesta_core::account::{AccountFailure, AccountProvider, FlowStep};
    use vesta_driver_matter::SharedDevices;
    use vesta_driver_matter::discover::Fixed;
    use vesta_driver_matter::testing::light_code;

    let light = VirtualLight::start();
    let home = temp_home();
    let controller =
        MatterController::start(&home, Arc::new(Unsealed), ControllerOptions::loopback()).unwrap();
    let provider = SharedDevices::for_test_devices(
        controller.clone(),
        Arc::new(Fixed {
            commissionable: vec![light.address],
        }),
    );
    let mut flow = provider.begin(Vec::new()).await.unwrap();
    assert!(matches!(flow.step().await, FlowStep::Ask { error: None, .. }));

    async fn settle(flow: &mut Box<dyn vesta_core::account::AccountFlow>) -> FlowStep {
        for _ in 0..600 {
            let step = flow.step().await;
            if !matches!(step, FlowStep::Working { .. }) {
                return step;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("still working after 30 s");
    }

    // Well formed, check digit right, not the light's passcode.
    let other = BasicCommData {
        password: Spake2pVerifierPassword::new_from_ref(Spake2pVerifierPasswordRef::new(
            &20_202_024u32.to_le_bytes(),
        )),
        discriminator: TEST_BASIC_COMM.discriminator,
    }
    .compute_pairing_code();
    flow.answer(other.as_str()).await.unwrap();
    let step = settle(&mut flow).await;
    assert!(
        matches!(
            step,
            FlowStep::Ask {
                error: Some(AccountFailure::WrongAnswer),
                ..
            }
        ),
        "{step:?}"
    );
    assert_eq!(light.fabrics(), 0);

    // Its own number: listed, so on the home's fabric already.
    flow.answer(&light_code()).await.unwrap();
    let step = settle(&mut flow).await;
    assert!(matches!(step, FlowStep::Review { .. }), "{step:?}");
    assert_eq!(light.fabrics(), 1);

    // The person leaves: VESTA is taken off the light again.
    drop(flow);
    tokio::time::timeout(Duration::from_secs(10), async {
        while light.fabrics() != 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the light released");
    controller.stop();
    std::fs::remove_dir_all(home).unwrap();
}
