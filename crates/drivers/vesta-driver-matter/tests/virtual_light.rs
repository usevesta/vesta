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

use std::net::SocketAddr;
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
    ControllerOptions, Failure, MatterController, MatterDevice, NotAdded, Policy, Unsealed,
    Unverified, Verdict, endpoints_from,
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

    // Against the roots a real home trusts: test credentials, refused, and
    // nothing left on the light.
    let refused = controller
        .commission(light.address, PASSCODE, Unverified::Refuse)
        .await;
    assert!(
        matches!(
            refused,
            Err(NotAdded::NotVerified(Verdict::Failed(
                Failure::TestMaterial
            )))
        ),
        "{refused:?}"
    );
    assert_eq!(light.fabrics(), 0);

    // The household is asked; "no" refuses, as above.
    let (questions, mut asked) = mpsc::unbounded_channel();
    let answering = tokio::spawn(async move {
        let question: vesta_driver_matter::Question = asked.recv().await.unwrap();
        assert!(matches!(
            question.verdict,
            Verdict::Failed(Failure::TestMaterial)
        ));
        // What it says it is, asked over PASE: a white-tone light.
        assert!(
            question.device_types.contains(&0x010C),
            "{:x?}",
            question.device_types
        );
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

/// The flow behind "It's already in another app", without the Hub: against
/// the shipped roots the light stops as "didn't pass the check"; a number
/// that is well formed but not the light's is refused by the light and
/// asked again; the right one lists it; handed to a Hub that then fails to
/// save it, it is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_light_wrong_number_then_a_failed_save_is_released() {
    use rs_matter::BasicCommData;
    use rs_matter::dm::devices::test::TEST_BASIC_COMM;
    use rs_matter::pairing::{Spake2pVerifierPassword, Spake2pVerifierPasswordRef};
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

    // Against the roots a real home trusts, the light's test credentials
    // stop it: "didn't pass VESTA's check", in both languages, nothing left.
    let shipped = SharedDevices::new(
        controller.clone(),
        Arc::new(Fixed {
            commissionable: vec![light.address],
        }),
    );
    assert_eq!(
        shipped.info().way,
        Some(vesta_core::account::AddWay::Shared)
    );
    let mut flow = shipped.begin(Vec::new()).await.unwrap();
    flow.answer(&light_code()).await.unwrap();
    let step = settle(&mut flow).await;
    let FlowStep::Stopped { reason, help } = step else {
        panic!("{step:?}");
    };
    assert_eq!(reason, vesta_core::account::AddProblem::FailedCheck);
    assert!(help[0].es.contains("comprobación"), "{help:?}");
    assert_eq!(light.fabrics(), 0);
    drop(flow);

    let mut flow = provider.begin(Vec::new()).await.unwrap();
    assert!(matches!(
        flow.step().await,
        FlowStep::Ask { error: None, .. }
    ));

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

    // Handed to the Hub, whose save then fails: the Hub cancels the flow,
    // and VESTA is taken off the light again.
    let entries = flow.finish(&["device".to_owned()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    flow.cancel().await;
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

/// A pretend device on loopback that answers PASE's first message with
/// `iterations`, then says whether the next message (Pake1) came, which
/// only happens if the answer was taken.
fn pbkdf_answerer(iterations: u32) -> (SocketAddr, std::sync::mpsc::Receiver<bool>) {
    use std::net::UdpSocket;

    let fake = UdpSocket::bind("[::1]:0").unwrap();
    let address = fake.local_addr().unwrap();
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 1500];
        let Ok((len, from)) = fake.recv_from(&mut buffer) else {
            return;
        };
        let request = buffer[..len].to_vec();
        // The message header: flags, session id, security flags, counter,
        // then the node ids the flags announce.
        let flags = request[0];
        let counter = &request[4..8];
        let mut at = 8;
        let source = (flags & 0x04 != 0).then(|| {
            at += 8;
            request[at - 8..at].to_vec()
        });
        at += match flags & 0x03 {
            1 => 8,
            2 => 2,
            _ => 0,
        };
        // The protocol header: exchange flags, opcode, exchange id,
        // protocol id, then an acknowledged counter if any.
        let exchange_flags = request[at];
        let exchange = &request[at + 2..at + 4];
        at += 6;
        if exchange_flags & 0x02 != 0 {
            at += 4;
        }
        let payload = &request[at..];
        let random_at = payload
            .windows(3)
            .position(|w| w == [0x30, 0x01, 0x20])
            .expect("the initiator's random")
            + 3;
        let initiator_random = &payload[random_at..random_at + 32];

        let mut answer = Vec::new();
        answer.push(if source.is_some() { 0x01 } else { 0x00 });
        answer.extend_from_slice(&[0, 0, 0]);
        answer.extend_from_slice(&7u32.to_le_bytes());
        if let Some(source) = &source {
            answer.extend_from_slice(source);
        }
        // Acknowledging the request, reliable, PBKDFParamResponse.
        answer.extend_from_slice(&[0x06, 0x21]);
        answer.extend_from_slice(exchange);
        answer.extend_from_slice(&[0x00, 0x00]);
        answer.extend_from_slice(counter);
        answer.extend_from_slice(&[0x15, 0x30, 0x01, 0x20]);
        answer.extend_from_slice(initiator_random);
        answer.extend_from_slice(&[0x30, 0x02, 0x20]);
        answer.extend_from_slice(&[0x5A; 32]);
        answer.extend_from_slice(&[0x25, 0x03, 0x34, 0x12]);
        answer.extend_from_slice(&[0x35, 0x04, 0x26, 0x01]);
        answer.extend_from_slice(&iterations.to_le_bytes());
        answer.extend_from_slice(&[0x30, 0x02, 0x10]);
        answer.extend_from_slice(&[0xA5; 16]);
        answer.extend_from_slice(&[0x18, 0x18]);
        let _ = fake.send_to(&answer, from);

        // Pake1 (opcode 0x22) comes only if the answer was taken.
        fake.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut pake1 = false;
        while let Ok((len, _)) = fake.recv_from(&mut buffer) {
            let flags = buffer[0];
            let mut at = 8 + if flags & 0x04 != 0 { 8 } else { 0 };
            at += match flags & 0x03 {
                1 => 8,
                2 => 2,
                _ => 0,
            };
            if len > at + 1 && buffer[at + 1] == 0x22 {
                pake1 = true;
                break;
            }
        }
        let _ = said.send(pake1);
    });
    (address, heard)
}

/// A host answering in a device's place asks for 4,294,967,295 PBKDF
/// iterations: the patched PASE (`vendor/rs-matter-sc`) refuses before any
/// PBKDF runs. Without the bound this would hold the controller's only
/// thread for hours. The same pretend device with a count Matter allows
/// gets PASE's next message, so the answer itself is well formed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_asking_for_billions_of_iterations_is_refused_at_once() {
    let home = temp_home();
    let controller =
        MatterController::start(&home, Arc::new(Unsealed), ControllerOptions::loopback()).unwrap();

    // A count Matter allows: taken, and PASE goes on (to nobody).
    let (address, heard) = pbkdf_answerer(1_000);
    let tried = controller
        .commission(address, PASSCODE, Unverified::Refuse)
        .await;
    assert!(
        matches!(tried, Err(NotAdded::NoSession { .. })),
        "{tried:?}"
    );
    assert!(heard.recv().unwrap(), "a well-formed answer is taken");

    // Billions: refused at once, and PASE goes no further.
    let (address, heard) = pbkdf_answerer(u32::MAX);
    let started = std::time::Instant::now();
    let tried = tokio::time::timeout(
        Duration::from_secs(20),
        controller.commission(address, PASSCODE, Unverified::Refuse),
    )
    .await
    .expect("refused, not after billions of iterations");
    assert!(
        matches!(tried, Err(NotAdded::NoSession { .. })),
        "{tried:?}"
    );
    // The refusal itself is at once; the stack then resends its status
    // report to a device that never acknowledges it, for a few seconds.
    // Billions of iterations would take hours.
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "refused, not computed: {:?}",
        started.elapsed()
    );
    assert!(!heard.recv().unwrap(), "PASE went no further");
    controller.stop();
    std::fs::remove_dir_all(home).unwrap();
}
