//! Shelly's "something new", through the pretend radio, against pretend
//! devices out of their box (`MockDevice::fresh_1pm`). Real time, short
//! waits: the pretend devices serve real sockets once they join.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use vesta_core::account::{AddProblem, FlowStep, WifiCredentials, WifiPassword, WifiProblem};
use vesta_core::{AccountFlow, AccountProvider, async_trait};

use super::flow::ShellyNew;
use super::pretend::PretendRadio;
use super::setup::Setup;
use crate::config::ShellyConfig;
use crate::discovery::{Finder, Heard};
use crate::mock::{MockDevice, MockShelly};

const HOME: &str = "Home";
const RIGHT: &str = "right password";
/// "Now" comes this long after the check starts.
const NOW_AFTER: Duration = Duration::from_millis(800);
const COUNT: u8 = 3;

/// The devices announced on the home network.
struct Announced(Vec<Heard>);

#[async_trait]
impl Finder for Announced {
    async fn find(&self, _within: Duration) -> Vec<Heard> {
        self.0.clone()
    }
}

fn heard(mock: &MockShelly) -> Heard {
    Heard {
        ip: Ipv4Addr::LOCALHOST,
        port: mock.addr().port(),
    }
}

async fn fresh(device: MockDevice) -> Arc<MockShelly> {
    Arc::new(MockShelly::start(device).await.unwrap())
}

async fn begin(announced: Vec<Heard>, http_port: u16) -> Box<dyn AccountFlow> {
    ShellyNew::with_finder(Arc::new(Announced(announced)))
        .for_pretend_devices(http_port, COUNT, NOW_AFTER)
        .begin(Vec::new())
        .await
        .unwrap()
}

fn credentials(network: &str, password: &str) -> WifiCredentials {
    WifiCredentials {
        network: network.to_owned(),
        password: Some(WifiPassword::new(password.to_owned())),
    }
}

/// Asks the flow what to show until `wanted`, at most `secs`.
async fn until(
    flow: &mut Box<dyn AccountFlow>,
    secs: u64,
    wanted: impl Fn(&FlowStep) -> bool,
) -> FlowStep {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let step = flow.step().await;
        if wanted(&step) {
            return step;
        }
        assert!(tokio::time::Instant::now() < deadline, "still {step:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn stopped(step: &FlowStep) -> Option<AddProblem> {
    match step {
        FlowStep::Stopped { reason, .. } => Some(*reason),
        _ => None,
    }
}

/// The person's hand on the wall switch, `times` times after "Now".
async fn flip_after_now(mock: &MockShelly, times: u8) {
    tokio::time::sleep(NOW_AFTER + Duration::from_millis(300)).await;
    for _ in 0..times {
        mock.flip();
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
}

/// The methods sent over the radio, in order.
fn over_the_air(mock: &MockShelly) -> Vec<String> {
    mock.calls()
        .into_iter()
        .filter(|call| call.channel == "ble")
        .map(|call| call.method)
        .collect()
}

/// Every method of the set-up's closed list.
fn closed_list() -> Vec<&'static str> {
    [
        Setup::GetDeviceInfo,
        Setup::GetStatus,
        Setup::GetConfig,
        Setup::InputGetStatus { id: 0 },
        Setup::SwitchGetStatus { id: 0 },
        Setup::WifiGetConfig,
        Setup::WifiGetStatus,
        Setup::WifiScan,
        Setup::ScriptList,
        Setup::WebhookList,
        Setup::ScheduleList,
        Setup::KvsList,
        Setup::SysGetStatus,
        Setup::MatterGetStatus,
        Setup::BleGetConfig,
        Setup::CloudOff,
        Setup::ApOff,
    ]
    .iter()
    .map(Setup::method)
    .collect()
}

#[tokio::test]
async fn a_new_device_is_found_checked_and_put_on_the_wifi() {
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(vec![heard(&mock)], 1).await;
    assert!(matches!(flow.step().await, FlowStep::Nearby { .. }));

    // A phone lends its radio: the only one near goes straight on.
    let radio = Arc::new(PretendRadio::new(vec![Arc::clone(&mock)]));
    flow.attach_radio(radio.clone());
    let wait = until(&mut flow, 10, |step| matches!(step, FlowStep::Wait { .. })).await;
    let FlowStep::Wait {
        help, now_after, ..
    } = wait
    else {
        unreachable!()
    };
    assert!(
        help.iter().any(|text| text.en.contains("3 times")),
        "{help:?}"
    );
    assert!(now_after.is_some(), "Now has not come yet");
    // Nothing written before the check.
    assert!(
        over_the_air(&mock)
            .iter()
            .all(|method| !method.contains("Set"))
    );

    flip_after_now(&mock, COUNT).await;
    let wifi = until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    let FlowStep::Wifi { networks, error } = wifi else {
        unreachable!()
    };
    assert_eq!(error, None);
    assert_eq!(networks[0].name.as_deref(), Some(HOME), "strongest first");

    // A wrong password: it does not join.
    flow.wifi(credentials(HOME, "wrong")).await.unwrap();
    let again = until(&mut flow, 10, |step| {
        matches!(step, FlowStep::Wifi { error: Some(_), .. })
    })
    .await;
    assert!(matches!(
        again,
        FlowStep::Wifi {
            error: Some(WifiProblem::CouldNotJoin),
            ..
        }
    ));
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let review = until(&mut flow, 15, |step| {
        matches!(step, FlowStep::Review { .. }) || stopped(step).is_some()
    })
    .await;
    let FlowStep::Review { found } = review else {
        panic!("{review:?}");
    };
    assert_eq!(found.len(), 1);

    // Found on the home network (its reported address is no network's),
    // and handed over as the search does, still without a password (4a).
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    let config = ShellyConfig::from_value(&entries[0].config).unwrap();
    assert_eq!(config.host, mock.host());
    assert_eq!(
        config.device_id.as_deref(),
        Some("shellyplus1pm-00005e005310")
    );
    assert!(config.password.is_none());

    // Its cloud off before it joined; only the set-up list over the air,
    // the password sent twice and nothing else written.
    assert!(!mock.cloud_on());
    let methods = over_the_air(&mock);
    let list = closed_list();
    assert!(
        methods.iter().all(|method| list.contains(&method.as_str())),
        "{methods:?}"
    );
    let writes: Vec<&String> = methods.iter().filter(|m| m.contains("Set")).collect();
    assert_eq!(
        writes,
        ["Cloud.SetConfig", "WiFi.SetConfig", "WiFi.SetConfig"]
    );
    assert_eq!(radio.connects(), 1);
}

#[tokio::test]
async fn a_changed_device_is_told_nothing() {
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT).changed("mqtt")).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::Changed));
    assert!(
        over_the_air(&mock)
            .iter()
            .all(|method| !method.contains("Set"))
    );

    let script = fresh(MockDevice::fresh_1pm(HOME, RIGHT).changed("script")).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![script])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::Changed));
}

#[tokio::test]
async fn what_stops_it_before_anything_is_sent() {
    // It waited too long: locked.
    let locked = fresh(MockDevice::fresh_1pm(HOME, RIGHT).waited_too_long()).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![locked])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::StoppedWaiting));

    // Nothing near at all.
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(Vec::new())));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::NothingNear));

    // Two claim to be it: neither is connected to.
    let real = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let impostor = fresh(MockDevice::fresh_1pm(HOME, RIGHT).as_impostor()).await;
    let radio = Arc::new(PretendRadio::new(vec![real, impostor]));
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(radio.clone());
    let pick = until(&mut flow, 10, |step| matches!(step, FlowStep::Pick { .. })).await;
    let FlowStep::Pick { options, .. } = pick else {
        unreachable!()
    };
    assert_eq!(options.len(), 2);
    flow.pick(&options[1].id).await.unwrap();
    assert_eq!(stopped(&flow.step().await), Some(AddProblem::TwoClaim));
    assert_eq!(radio.connects(), 0);

    // Someone put a password on it.
    let taken = fresh(MockDevice::fresh_1pm(HOME, RIGHT).with_password("theirs")).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![taken])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::PasswordTaken));
}

#[tokio::test]
async fn three_wrong_counts_and_nothing_is_sent() {
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
    for round in 0..3 {
        // A fresh try: "Now" still to come.
        let wait = until(&mut flow, 10, |step| {
            matches!(step, FlowStep::Wait { now_after: Some(left), .. } if *left > Duration::from_millis(500))
                || stopped(step).is_some()
        })
        .await;
        let FlowStep::Wait { help, .. } = wait else {
            panic!("{wait:?}");
        };
        if round > 0 {
            assert!(help[0].en.starts_with("That didn't match"), "{help:?}");
        }
        // Flipped before Now (once the check has its first reading): a
        // pretend device guessing.
        tokio::time::sleep(Duration::from_millis(300)).await;
        mock.flip();
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::NoMatch));
    assert!(
        over_the_air(&mock)
            .iter()
            .all(|method| !method.contains("Set"))
    );
}

#[tokio::test]
async fn the_radio_going_and_a_device_the_home_cannot_find() {
    // Gone before anything was connected: waits for a radio again.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    let radio = Arc::new(PretendRadio::new(vec![Arc::clone(&mock)]));
    radio.go();
    flow.attach_radio(radio);
    let step = until(&mut flow, 10, |step| {
        matches!(step, FlowStep::Nearby { .. })
    })
    .await;
    assert!(matches!(step, FlowStep::Nearby { .. }));

    // Gone in the middle of the check: stopped.
    let mut flow = begin(Vec::new(), 1).await;
    let radio = Arc::new(PretendRadio::new(vec![Arc::clone(&mock)]));
    flow.attach_radio(radio.clone());
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wait { .. })).await;
    radio.go();
    flow.radio_gone();
    assert_eq!(stopped(&flow.step().await), Some(AddProblem::NoRadio));

    // Joined, but nowhere the home looks: not found, nothing handed over.
    let lost = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&lost)])));
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wait { .. })).await;
    flip_after_now(&lost, COUNT).await;
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let step = until(&mut flow, 15, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::NotFoundOnNetwork));
}

#[tokio::test]
async fn found_where_it_says_it_is_and_with_the_other_uuids() {
    // It reports its own address: asked there, nothing announced needed.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT).reporting("127.0.0.1")).await;
    let mut flow = begin(Vec::new(), mock.addr().port()).await;
    // A device that takes the request's length where Shelly's API page
    // says.
    flow.attach_radio(Arc::new(
        PretendRadio::new(vec![Arc::clone(&mock)]).swapped(),
    ));
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wait { .. })).await;
    flip_after_now(&mock, COUNT).await;
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let step = until(&mut flow, 15, |step| {
        matches!(step, FlowStep::Review { .. }) || stopped(step).is_some()
    })
    .await;
    assert!(matches!(step, FlowStep::Review { .. }), "{step:?}");
}
