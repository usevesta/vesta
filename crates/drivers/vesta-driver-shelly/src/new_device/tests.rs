//! Shelly's "something new", through the pretend radio, against pretend
//! devices out of their box (`MockDevice::fresh_1pm`). Real time, short
//! waits: the pretend devices serve real sockets once they join.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use vesta_core::account::{AddProblem, FlowStep, WifiCredentials, WifiPassword, WifiProblem};
use vesta_core::{AccountFailure, AccountFlow, AccountProvider, DeviceConfig, async_trait};

use super::flow::ShellyNew;
use super::pretend::PretendRadio;
use super::setup::Setup;
use crate::config::{Component, ShellyConfig};
use crate::discovery::{Finder, Heard};
use crate::mock::{MockDevice, MockShelly};

const HOME: &str = "Home";
const RIGHT: &str = "right password SECRET";
/// "Now" comes this long after the check starts.
const NOW_AFTER: Duration = Duration::from_millis(800);
const COUNT: u8 = 3;
/// What a test check lasts: "Now", then the window (`for_pretend_devices`).
const CHECK_LASTS: Duration = Duration::from_millis(800 + 4_000);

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

async fn begin_with(
    announced: Vec<Heard>,
    http_port: u16,
    existing: Vec<DeviceConfig>,
) -> Box<dyn AccountFlow> {
    ShellyNew::with_finder(Arc::new(Announced(announced)))
        .for_pretend_devices(http_port, COUNT, NOW_AFTER)
        .begin(existing)
        .await
        .unwrap()
}

async fn begin(announced: Vec<Heard>, http_port: u16) -> Box<dyn AccountFlow> {
    begin_with(announced, http_port, Vec::new()).await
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

/// A fresh try of the physical check, "Now" still to come.
fn fresh_try(step: &FlowStep) -> bool {
    matches!(step, FlowStep::Wait { now_after: Some(left), .. } if *left > Duration::from_millis(500))
}

/// A try after one that failed.
fn retried(step: &FlowStep) -> bool {
    matches!(step, FlowStep::Wait { help, .. } if help[0].en.starts_with("That didn't match"))
}

/// The person's hand on the wall switch, `times` times, starting `after`
/// "Now".
async fn flip_after_now(mock: &MockShelly, times: u8, after: Duration) {
    tokio::time::sleep(NOW_AFTER + after).await;
    for _ in 0..times {
        mock.flip();
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
}

/// The requests sent over the radio, in order.
fn over_the_air(mock: &MockShelly) -> Vec<(String, Value)> {
    mock.calls()
        .into_iter()
        .filter(|call| call.channel == "ble")
        .map(|call| (call.method, call.params))
        .collect()
}

fn writes(mock: &MockShelly) -> Vec<String> {
    over_the_air(mock)
        .into_iter()
        .map(|(method, _)| method)
        .filter(|method| method.contains(".Set"))
        .collect()
}

/// What may go over the radio: the set-up list's reads, its cloud off,
/// and the home's Wi-Fi (never the access point, nor anything of the home
/// network's part).
fn allowed_over_the_air(method: &str, params: &Value) -> bool {
    let reads = [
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
    ];
    if reads.iter().any(|setup| setup.method() == method) {
        return true;
    }
    match method {
        "Cloud.SetConfig" => *params == json!({ "config": { "enable": false } }),
        "WiFi.SetConfig" => {
            params.pointer("/config/sta").is_some() && params.pointer("/config/ap").is_none()
        }
        _ => false,
    }
}

/// The log of everything run on this thread while it lives.
struct Captured {
    lines: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

#[derive(Clone)]
struct Writer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn start() -> Self {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let writer = Writer(Arc::clone(&lines));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        Self {
            lines,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.lines.lock().unwrap()).into_owned()
    }
}

#[tokio::test]
async fn a_new_device_is_found_checked_and_put_on_the_wifi() {
    let log = Captured::start();
    tracing::info!("the log is captured");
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
    assert!(writes(&mock).is_empty(), "nothing written before the check");

    flip_after_now(&mock, COUNT, Duration::from_millis(300)).await;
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
    // saved first with a password of the home's, marked.
    let entries = flow.finish(&[found[0].id.clone()]).await.unwrap();
    let config = ShellyConfig::from_value(&entries[0].config).unwrap();
    assert_eq!(config.host, mock.host());
    assert_eq!(
        config.device_id.as_deref(),
        Some("shellyplus1pm-00005e005310")
    );
    assert!(config.protection_pending);
    let password = config.password.clone().expect("a password of the home's");
    assert!(password.expose().len() >= 40);

    // Then protected, in the work after saving.
    let home = Arc::new(PretendHome::default());
    run_after(&mut flow, &entries[0], home.clone()).await;
    assert_eq!(
        mock.ha1(),
        Some(crate::digest::ha1(
            "admin",
            "shellyplus1pm-00005e005310",
            password.expose()
        )),
        "only its ha1, as Shelly's SetAuth asks"
    );
    assert_eq!(
        mock.open_ways(),
        (false, false),
        "access point and Bluetooth RPC off"
    );
    let done = home.done();
    let [Done::SetConfig(id, saved)] = done.as_slice() else {
        panic!("{done:?}");
    };
    assert_eq!(id, &entries[0].id);
    assert!(!ShellyConfig::from_value(saved).unwrap().protection_pending);
    // The password itself never went anywhere: not over the air, not on
    // the network.
    assert!(
        mock.calls()
            .iter()
            .all(|call| !call.params.to_string().contains(password.expose()))
    );
    assert!(
        mock.calls()
            .iter()
            .filter(|call| call.method == "Shelly.SetAuth")
            .all(|call| call.channel != "ble")
    );

    // Its cloud off before it joined; only the set-up list over the air;
    // the password twice and nothing else written.
    assert!(!mock.cloud_on());
    for (method, params) in over_the_air(&mock) {
        assert!(allowed_over_the_air(&method, &params), "{method} {params}");
    }
    assert_eq!(
        writes(&mock),
        ["Cloud.SetConfig", "WiFi.SetConfig", "WiFi.SetConfig"]
    );
    assert_eq!(radio.connects(), 1);
    // The password is in no log.
    let text = log.text();
    assert!(text.contains("the log is captured"));
    assert!(!text.contains("SECRET"), "{text}");
}

#[tokio::test]
async fn the_check_reads_at_one_pace_whatever_happens() {
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
    let reads = || {
        over_the_air(&mock)
            .iter()
            .filter(|(method, _)| method == "Input.GetStatus")
            .count()
    };
    // A first try with no flip at all, read to its end.
    until(&mut flow, 10, fresh_try).await;
    let first = reads();
    until(&mut flow, 15, retried).await;
    let quiet = reads() - first;
    // A second try with exactly the right flips: read just as long.
    let second = reads();
    flip_after_now(&mock, COUNT, Duration::from_millis(300)).await;
    until(&mut flow, 15, |step| matches!(step, FlowStep::Wifi { .. })).await;
    let flipped = reads() - second;
    assert!(
        quiet.abs_diff(flipped) <= 2,
        "read {quiet} times without flips and {flipped} with them"
    );
    let expected = usize::try_from(CHECK_LASTS.as_millis() / 250).unwrap();
    assert!(
        flipped + 4 >= expected,
        "{flipped} reads, about {expected} expected"
    );
}

#[tokio::test]
async fn flips_too_late_too_early_or_too_many_are_not_it() {
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
    // Right count, but the first flip long after Now.
    until(&mut flow, 10, fresh_try).await;
    flip_after_now(&mock, COUNT, Duration::from_millis(2_300)).await;
    let retry = until(&mut flow, 15, |step| {
        retried(step) || matches!(step, FlowStep::Wifi { .. })
    })
    .await;
    assert!(retried(&retry), "{retry:?}");
    // One flip before Now: a pretend device guessing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    mock.flip();
    tokio::time::sleep(CHECK_LASTS).await;
    let retry = until(&mut flow, 15, |step| {
        fresh_try(step) || stopped(step).is_some()
    })
    .await;
    assert!(fresh_try(&retry), "{retry:?}");
    // One flip too many.
    flip_after_now(&mock, COUNT + 1, Duration::from_millis(300)).await;
    let step = until(&mut flow, 15, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::NoMatch));
    assert!(writes(&mock).is_empty(), "nothing sent to it");
}

#[tokio::test]
async fn a_meter_is_checked_by_the_code_on_its_label() {
    let mock = fresh(MockDevice::fresh_pm_mini(HOME, RIGHT)).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
    let ask = until(&mut flow, 10, |step| matches!(step, FlowStep::Ask { .. })).await;
    assert!(matches!(ask, FlowStep::Ask { error: None, .. }));
    assert_eq!(
        flow.answer("0000").await.err(),
        Some(AccountFailure::WrongAnswer)
    );
    flow.answer(" 5311 ").await.unwrap();
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
}

#[tokio::test]
async fn a_pretend_meter_cannot_pass_the_label_check() {
    // One whose address ends like the real one's: both refused, neither
    // connected to.
    let real = fresh(MockDevice::fresh_pm_mini(HOME, RIGHT)).await;
    let fake = fresh(MockDevice::fresh_pm_mini(HOME, RIGHT).sharing_the_label()).await;
    let radio = Arc::new(PretendRadio::new(vec![Arc::clone(&real), fake]));
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(radio.clone());
    let pick = until(&mut flow, 10, |step| matches!(step, FlowStep::Pick { .. })).await;
    let FlowStep::Pick { options, .. } = pick else {
        unreachable!()
    };
    flow.pick(&options[0].id).await.unwrap();
    assert_eq!(stopped(&flow.step().await), Some(AddProblem::TwoClaim));
    assert_eq!(radio.connects(), 0);

    // One that says nothing of its address over the air: no label check.
    let hidden = fresh(MockDevice::fresh_pm_mini(HOME, RIGHT).as_twin()).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&hidden)])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::NotSupported));
    assert!(writes(&hidden).is_empty());
}

#[tokio::test]
async fn a_changed_device_is_told_nothing() {
    for what in ["mqtt", "script", "sta1", "default_config"] {
        let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT).changed(what)).await;
        let mut flow = begin(Vec::new(), 1).await;
        flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&mock)])));
        let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
        assert_eq!(stopped(&step), Some(AddProblem::Changed), "{what}");
        assert!(writes(&mock).is_empty(), "{what}");
    }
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

    // Someone put a password on it.
    let taken = fresh(MockDevice::fresh_1pm(HOME, RIGHT).with_password("theirs")).await;
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![taken])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::PasswordTaken));

    // One the home has already, by its Shelly id: never set up twice, and
    // never told the Wi-Fi.
    let here = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let existing = entry_of("hall_light", "192.0.2.10", Some("the home's"));
    let mut flow = begin_with(Vec::new(), 1, vec![existing]).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(&here)])));
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::AlreadySetUp));
    assert!(writes(&here).is_empty());
}

/// The home's entry for the device of Shelly id `shellyplus1pm-00005e005310`.
fn entry_of(id: &str, host: &str, password: Option<&str>) -> DeviceConfig {
    let mut config = ShellyConfig::new(host, vec![Component::Switch { id: 0, power: true }]);
    config.device_id = Some("shellyplus1pm-00005e005310".to_owned());
    config.password = password.map(crate::config::Password::new);
    serde_json::from_value(json!({
        "id": id,
        "name": "Hall light",
        "driver": crate::DRIVER,
        "config": serde_json::to_value(&config).unwrap(),
    }))
    .unwrap()
}

/// What the work after saving asked of the home.
#[derive(Debug, Clone, PartialEq)]
enum Done {
    SetConfig(vesta_core::DeviceId, Value),
    Remove(vesta_core::DeviceId),
}

/// A pretend home for the work after saving: says yes, and remembers.
#[derive(Default)]
struct PretendHome(Mutex<Vec<Done>>, std::sync::atomic::AtomicBool);

impl PretendHome {
    fn done(&self) -> Vec<Done> {
        self.0.lock().unwrap().clone()
    }

    /// The household takes the entry out.
    fn take_out(&self) {
        self.1.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl vesta_core::account::SavedDevices for PretendHome {
    async fn still_there(&self, _id: &vesta_core::DeviceId) -> bool {
        !self.1.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn set_config(
        &self,
        id: &vesta_core::DeviceId,
        config: Value,
    ) -> Result<(), vesta_core::account::SavedError> {
        self.0
            .lock()
            .unwrap()
            .push(Done::SetConfig(id.clone(), config));
        Ok(())
    }

    async fn remove(
        &self,
        id: &vesta_core::DeviceId,
    ) -> Result<(), vesta_core::account::SavedError> {
        self.0.lock().unwrap().push(Done::Remove(id.clone()));
        Ok(())
    }
}

/// Plays the Hub: the entry saved under its own id, then the work after.
async fn run_after(flow: &mut Box<dyn AccountFlow>, entry: &DeviceConfig, home: Arc<PretendHome>) {
    let added = [vesta_core::account::AddedDevice {
        asked: entry.id.clone(),
        id: entry.id.clone(),
    }];
    let work = flow.saved(&added).await.expect("work after saving");
    work.run(home).await;
}

/// Walks a fresh device from the radio to its entry.
async fn set_up(
    mock: &Arc<MockShelly>,
    existing: Vec<DeviceConfig>,
) -> (Box<dyn AccountFlow>, DeviceConfig) {
    let mut flow = begin_with(vec![heard(mock)], 1, existing).await;
    flow.attach_radio(Arc::new(PretendRadio::new(vec![Arc::clone(mock)])));
    until(&mut flow, 10, fresh_try).await;
    flip_after_now(mock, COUNT, Duration::from_millis(300)).await;
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let review = until(&mut flow, 15, |step| {
        matches!(step, FlowStep::Review { .. }) || stopped(step).is_some()
    })
    .await;
    assert!(matches!(review, FlowStep::Review { .. }), "{review:?}");
    let mut entries = flow.finish(&["device".to_owned()]).await.unwrap();
    (flow, entries.remove(0))
}

#[tokio::test]
async fn taken_or_changed_after_the_save_and_the_entry_goes() {
    // Someone else put a password on it between the save and SetAuth.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let (mut flow, entry) = set_up(&mock, Vec::new()).await;
    mock.take_with_password("theirs");
    let home = Arc::new(PretendHome::default());
    run_after(&mut flow, &entry, home.clone()).await;
    assert_eq!(home.done(), [Done::Remove(entry.id.clone())]);
    assert!(mock.ha1().is_none(), "never given the home's password");

    // Someone changed it on the way: found when it is checked again.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let (mut flow, entry) = set_up(&mock, Vec::new()).await;
    mock.someone_changes("script");
    let home = Arc::new(PretendHome::default());
    run_after(&mut flow, &entry, home.clone()).await;
    assert_eq!(home.done(), [Done::Remove(entry.id.clone())]);
}

#[tokio::test]
async fn protection_runs_again_safely_and_never_for_an_entry_taken_out() {
    // Not reached: nothing done, the mark stays (no change asked).
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let (mut flow, entry) = set_up(&mock, Vec::new()).await;
    mock.set_away(true);
    let home = Arc::new(PretendHome::default());
    run_after(&mut flow, &entry, home.clone()).await;
    assert!(home.done().is_empty());
    assert!(mock.ha1().is_none());

    // The household took the entry out meanwhile: no SetAuth, nothing
    // that cannot be taken back.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let (mut flow, entry) = set_up(&mock, Vec::new()).await;
    let home = Arc::new(PretendHome::default());
    home.take_out();
    run_after(&mut flow, &entry, home.clone()).await;
    assert!(
        mock.ha1().is_none(),
        "never locked with a discarded password"
    );
    assert!(home.done().is_empty());

    // Its password already the home's (a run before got that far): done,
    // not taken.
    let mock = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let (mut flow, entry) = set_up(&mock, Vec::new()).await;
    let password = ShellyConfig::from_value(&entry.config)
        .unwrap()
        .password
        .unwrap();
    mock.take_with_password(password.expose());
    let home = Arc::new(PretendHome::default());
    run_after(&mut flow, &entry, home.clone()).await;
    assert!(
        matches!(home.done().as_slice(), [Done::SetConfig(id, _)] if *id == entry.id),
        "{:?}",
        home.done()
    );
}

#[tokio::test]
async fn two_claiming_one_address_are_both_refused() {
    // Both advertise the address: neither is connected to.
    let real = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let impostor = fresh(MockDevice::fresh_1pm(HOME, RIGHT).as_impostor()).await;
    let radio = Arc::new(PretendRadio::new(vec![Arc::clone(&real), impostor]));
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

    // A twin that copies its id and address and hides the address over
    // the air: caught once connected, by the real one's advertisement.
    let twin = fresh(MockDevice::fresh_1pm(HOME, RIGHT).as_twin()).await;
    let radio = Arc::new(PretendRadio::new(vec![
        Arc::clone(&real),
        Arc::clone(&twin),
    ]));
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(radio);
    let pick = until(&mut flow, 10, |step| matches!(step, FlowStep::Pick { .. })).await;
    let FlowStep::Pick { options, .. } = pick else {
        unreachable!()
    };
    // The twin is louder: listed first.
    flow.pick(&options[0].id).await.unwrap();
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::TwoClaim));
    assert!(writes(&twin).is_empty());
}

#[tokio::test]
async fn one_that_turns_up_before_the_password_stops_it() {
    let real = fresh(MockDevice::fresh_1pm(HOME, RIGHT)).await;
    let impostor = fresh(MockDevice::fresh_1pm(HOME, RIGHT).as_impostor()).await;
    let radio = PretendRadio::new(vec![Arc::clone(&real)]).appearing_later(impostor);
    let mut flow = begin(Vec::new(), 1).await;
    flow.attach_radio(Arc::new(radio));
    until(&mut flow, 10, fresh_try).await;
    flip_after_now(&real, COUNT, Duration::from_millis(300)).await;
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let step = until(&mut flow, 10, |step| stopped(step).is_some()).await;
    assert_eq!(stopped(&step), Some(AddProblem::TwoClaim));
    assert!(writes(&real).is_empty(), "the password never left");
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
    until(&mut flow, 10, fresh_try).await;
    flip_after_now(&lost, COUNT, Duration::from_millis(300)).await;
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
    until(&mut flow, 10, fresh_try).await;
    flip_after_now(&mock, COUNT, Duration::from_millis(300)).await;
    until(&mut flow, 10, |step| matches!(step, FlowStep::Wifi { .. })).await;
    flow.wifi(credentials(HOME, RIGHT)).await.unwrap();
    let step = until(&mut flow, 15, |step| {
        matches!(step, FlowStep::Review { .. }) || stopped(step).is_some()
    })
    .await;
    assert!(matches!(step, FlowStep::Review { .. }), "{step:?}");
}
