//! `vesta-hubd v2c-hours` against a mocked charger and a mocked cloud on
//! loopback (`crate::tests`): never a real charger, never V2C's cloud.
//!
//! Every run is checked by [`check`]: the cloud only ever got the closed
//! list, the charger only ever `GET /RealTimeData`, nothing said holds the
//! key, the charger's ID or address or the network's name, and when the
//! experiment says everything is as it was, the cloud's timers are.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Value, json};

use super::experiment::{Plan, nudged, plan, widest};
use super::*;
use crate::tests::{
    CLOUD_KEY, CloudMock, CloudState, Mock, Wrap, assert_only_the_closed_list, dead_host, sample,
};

/// A "second" is 10 ms here: a two-minute wait takes 1.2 s.
const TIMING: Timing = Timing {
    second: Duration::from_millis(10),
    cloud_timeout: Duration::from_millis(500),
};

/// The charger's ID and network name in the mocked reading.
const CHARGER_ID: &str = "ABC123";
const NETWORK: &str = "example-wifi";

// ---------------------------------------------------------------------------
// A scripted person
// ---------------------------------------------------------------------------

type Action = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Person {
    said: Vec<String>,
    asked: Vec<String>,
    /// Answers in order, each with something done just before it is given
    /// (what the person does in V2C's app or website meanwhile).
    answers: VecDeque<(Option<String>, Option<Action>)>,
    /// Presses Ctrl-C when a line holding this is said.
    stop_when: Option<(String, Stop)>,
}

impl Person {
    fn answering(answers: &[&str]) -> Self {
        Self {
            answers: answers
                .iter()
                .map(|answer| (Some((*answer).to_owned()), None))
                .collect(),
            ..Self::default()
        }
    }

    fn then(mut self, answer: Option<&str>, action: Option<Action>) -> Self {
        self.answers.push_back((answer.map(str::to_owned), action));
        self
    }
}

#[async_trait]
impl Console for Person {
    fn say(&mut self, line: &str) {
        self.said.push(line.to_owned());
        if let Some((pattern, stop)) = &self.stop_when
            && line.contains(pattern.as_str())
        {
            stop.press();
        }
    }

    async fn ask(&mut self, question: &str) -> Option<String> {
        self.asked.push(question.to_owned());
        let (answer, action) = self.answers.pop_front().unwrap_or((None, None));
        if let Some(action) = action {
            action();
        }
        answer
    }
}

// ---------------------------------------------------------------------------
// Timers as the cloud reports them
// ---------------------------------------------------------------------------

fn set(slot: usize, start: &str, end: &str, days: &str) -> Value {
    let (hs, ms) = start.split_once(':').unwrap();
    let (he, me) = end.split_once(':').unwrap();
    json!({
        format!("hourstart_0{slot}"): hs.parse::<u8>().unwrap(),
        format!("minutestart_0{slot}"): ms.parse::<u8>().unwrap(),
        format!("hourend_0{slot}"): he.parse::<u8>().unwrap(),
        format!("minuteend_0{slot}"): me.parse::<u8>().unwrap(),
        format!("daysofweek_0{slot}"): days,
    })
}

/// How the cloud shows a timer that is not set (V2C's website: no day
/// selected, 00:00 to 00:00).
fn unset(slot: usize) -> Value {
    let mut timer = set(slot, "00:00", "00:00", "8");
    timer[format!("daysofweek_0{slot}")] = json!("8");
    timer
}

fn timers(first: Value, second: Value) -> Value {
    let mut all = json!({ "programed": 1, "deviceId": CHARGER_ID, "other": "something" });
    for part in [first, second] {
        for (key, value) in part.as_object().unwrap() {
            all[key] = value.clone();
        }
    }
    all
}

fn night(slot: usize) -> Value {
    set(slot, "22:00", "06:00", "12345")
}

fn set_reported(state: &CloudState, reported: Value) {
    *state.reported.lock().unwrap() = reported;
}

/// The timers as the driver reads them from the mocked cloud now.
fn timers_now(cloud: &CloudMock) -> Option<Vec<ReportedTimer>> {
    cloud::reported_timers(cloud.reported().to_string().as_bytes())
}

// ---------------------------------------------------------------------------
// Running the tool
// ---------------------------------------------------------------------------

struct Setup {
    charger: Mock,
    cloud: CloudMock,
    config: String,
}

fn hub_config(host: &str, extra: Value) -> String {
    let mut config = json!({ "host": host, "cloud_api_key": CLOUD_KEY });
    for (key, value) in extra.as_object().unwrap() {
        config[key] = value.clone();
    }
    json!({
        "schema_version": 1,
        "home_name": "Test home",
        "devices": [
            { "id": "lamp", "name": "Lamp", "driver": "sim", "config": {} },
            { "id": "car_charger", "name": "Car charger", "driver": "v2c", "config": config }
        ]
    })
    .to_string()
}

/// A charger (schedule on) and a cloud holding `reported`.
async fn setup(reported: Value) -> Setup {
    let charger = Mock::start(sample()).await;
    let cloud = CloudMock::start().await;
    set_reported(&cloud.state, reported);
    let config = hub_config(&charger.host(), json!({}));
    Setup {
        charger,
        cloud,
        config,
    }
}

struct Ran {
    report: Report,
    said: Vec<String>,
    asked: Vec<String>,
}

impl Ran {
    fn says(&self, text: &str) -> bool {
        self.said.iter().any(|line| line.contains(text))
    }

    fn last(&self) -> &str {
        self.said.last().map(String::as_str).unwrap_or_default()
    }

    #[track_caller]
    fn assert_asks(&self, text: &str) {
        assert!(
            self.asked.iter().any(|q| q.contains(text)),
            "never asked {text:?}:\n{}",
            self.asked.join("\n")
        );
    }

    #[track_caller]
    fn assert_says(&self, text: &str) {
        assert!(
            self.says(text),
            "never said {text:?}:\n{}",
            self.said.join("\n")
        );
    }
}

fn read() -> Options {
    Options {
        mode: Mode::Read,
        save_shape: None,
    }
}

fn experiment(wait_s: u64) -> Options {
    Options {
        mode: Mode::WriteExperiment(ExperimentPlan::new(wait_s).unwrap()),
        save_shape: None,
    }
}

async fn check(setup: &Setup, options: Options, person: Person) -> Ran {
    check_with(
        setup,
        &setup.config,
        &setup.cloud.base(),
        options,
        person,
        Stop::new(),
    )
    .await
}

/// Runs the tool, then checks what every run must hold.
async fn check_with(
    setup: &Setup,
    config: &str,
    cloud_base: &str,
    options: Options,
    mut person: Person,
    stop: Stop,
) -> Ran {
    let before = timers_now(&setup.cloud);
    let calls_before = setup.cloud.calls().len();
    let requests_before = setup.charger.requests().len();
    let report = run_with(
        config,
        None,
        &options,
        &mut person,
        stop,
        cloud_base,
        TIMING,
    )
    .await;
    let ran = Ran {
        report,
        said: person.said,
        asked: person.asked,
    };
    // Only the closed list reaches the cloud; the charger is only read.
    let calls = setup.cloud.calls().split_off(calls_before);
    let key = serde_json::from_str::<Value>(config)
        .ok()
        .and_then(|config| {
            config["devices"][1]["config"]["cloud_api_key"]
                .as_str()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| CLOUD_KEY.to_owned());
    assert_only_the_closed_list(&calls, &["0", "1", "2"], &key);
    let writes = calls.iter().filter(|c| c.path == "/device/timer").count();
    let reads = calls
        .iter()
        .filter(|c| c.path == "/device/reported")
        .count();
    if cloud_base == setup.cloud.base() {
        assert_eq!(writes, ran.report.cloud_writes as usize, "writes counted");
        assert_eq!(reads, ran.report.cloud_reads as usize, "reads counted");
    }
    for request in setup.charger.requests().split_off(requests_before) {
        assert_eq!(request, "GET /RealTimeData");
    }
    assert!(setup.charger.writes().is_empty());
    // Nothing private is ever said.
    assert_private(&ran.said, &[&setup.charger.host()]);
    assert_private(&ran.asked, &[&setup.charger.host()]);
    // "Everything is as it was" is true.
    if ran.report.outcome == Outcome::Done && matches!(options.mode, Mode::WriteExperiment(_)) {
        assert_eq!(timers_now(&setup.cloud), before, "{}", ran.said.join("\n"));
    }
    // No write, no change (in the watch, the person changes the hours).
    if ran.report.cloud_writes == 0 && !matches!(options.mode, Mode::Watch(_)) {
        assert_eq!(timers_now(&setup.cloud), before);
    }
    ran
}

#[track_caller]
fn assert_private(lines: &[String], more: &[&str]) {
    let text = lines.join("\n");
    for secret in [CLOUD_KEY, CHARGER_ID, NETWORK, "192.0.2.10", "127.0.0.1"]
        .iter()
        .chain(more)
    {
        assert!(!text.contains(secret), "{secret} in:\n{text}");
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reads_every_shape_the_driver_accepts_and_says_what_it_sees() {
    for (wrap, words) in [
        (Wrap::Plain, "Its answer is a JSON object;"),
        (Wrap::List, "inside a list (its first item)"),
        (Wrap::Data, "inside a `data` field"),
        (Wrap::Text, "sent as text inside a JSON string"),
    ] {
        let setup = setup(timers(night(0), unset(1))).await;
        *setup.cloud.state.wrap.lock().unwrap() = wrap;
        let ran = check(&setup, read(), Person::default()).await;
        assert_eq!(ran.report.outcome, Outcome::Done, "{wrap:?}");
        assert_eq!((ran.report.cloud_reads, ran.report.cloud_writes), (1, 0));
        assert_eq!(setup.charger.requests(), ["GET /RealTimeData"]);
        ran.assert_says(words);
        ran.assert_says("The charger answers (firmware 2.5.2).");
        ran.assert_says("Its schedule is switched ON (Timer = 1)");
        ran.assert_says("The cloud accepted the key.");
        ran.assert_says("It knows the charger by the ID the charger reports");
        ran.assert_says("All the timer fields the driver relies on are there.");
        ran.assert_says(
            "The first timer (fields `_00`): 22:00 to 06:00 (past midnight), Monday to Friday.",
        );
        ran.assert_says("The second timer (fields `_01`): not set (its days are \"8\"");
        // What the cloud sent for a timer that is not set, word for word.
        ran.assert_says(
            "as the cloud sends it: hourstart_01 = 0, minutestart_01 = 0, hourend_01 = 0, \
             minuteend_01 = 0, daysofweek_01 = \"8\"",
        );
        ran.assert_says("999 of 1000 calls are left today.");
        ran.assert_says("Nothing was changed.");
        // Only the timers' values: not the others in the answer.
        assert!(!ran.says("something"), "{wrap:?}");
    }
}

#[tokio::test]
async fn names_the_fields_that_are_missing_or_unreadable() {
    let mut reported = timers(night(0), set(1, "13:00", "15:00", "67"));
    reported.as_object_mut().unwrap().remove("hourend_01");
    reported["minutestart_00"] = json!(75);
    let setup = setup(reported).await;
    let ran = check(&setup, read(), Person::default()).await;
    ran.assert_says("Missing, of the fields the driver relies on: `hourend_01`.");
    ran.assert_says(
        "The first timer (fields `_00`): the driver cannot read it (not readable minutestart_00).",
    );
    ran.assert_says(
        "The second timer (fields `_01`): the driver cannot read it (missing hourend_01).",
    );
    ran.assert_says("hourend_01 missing");
}

#[tokio::test]
async fn an_answer_without_timer_fields_may_mean_another_id() {
    let setup = setup(json!({ "status": "unknown device", "code": 7 })).await;
    let ran = check(&setup, read(), Person::default()).await;
    ran.assert_says("with none of the 10 timer fields the driver relies on");
    ran.assert_says("The names in its answer: `code`, `status`.");
    assert!(!ran.says("unknown device"));
    // A body that holds no object at all.
    set_reported(&setup.cloud.state, json!([]));
    let ran = check(&setup, read(), Person::default()).await;
    ran.assert_says("it is an empty list");
}

#[tokio::test]
async fn a_refused_key_the_daily_limit_and_no_internet_are_said_plainly() {
    let setup = setup(timers(night(0), unset(1))).await;
    let other_key = hub_config(
        &setup.charger.host(),
        json!({ "cloud_api_key": "someone-elses-key" }),
    );
    let ran = check_with(
        &setup,
        &other_key,
        &setup.cloud.base(),
        read(),
        Person::default(),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    ran.assert_says("Not read: the cloud did not accept the key (HTTP 401)");
    assert_private(&ran.said, &["someone-elses-key"]);

    setup.cloud.set_status(429);
    let ran = check(&setup, read(), Person::default()).await;
    ran.assert_says("Not read: the cloud's daily limit is reached (HTTP 429)");

    setup.cloud.set_status(400);
    let ran = check(&setup, read(), Person::default()).await;
    ran.assert_says(
        "The cloud accepted the key (it did not answer 401 or 403), but answered HTTP 400",
    );
    ran.assert_says("It may know the charger by another ID");
    setup.cloud.set_status(0);

    let dead = format!("http://{}/kong/v2c_service", dead_host().await);
    let ran = check_with(
        &setup,
        &setup.config,
        &dead,
        read(),
        Person::default(),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    ran.assert_says("Not read: the cloud could not be reached (no internet?).");
}

#[tokio::test]
async fn a_charger_that_does_not_answer_or_is_another_one() {
    let setup = setup(timers(night(0), unset(1))).await;
    let away = dead_host().await;
    let ran = check_with(
        &setup,
        &hub_config(&away, json!({})),
        &setup.cloud.base(),
        read(),
        Person::default(),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    ran.assert_says("The charger did not answer on the home network.");
    assert!(setup.cloud.calls().is_empty());
    assert_private(&ran.said, &[&away]);

    // With its ID in the config, the cloud can still be read.
    let ran = check_with(
        &setup,
        &hub_config(&away, json!({ "charger_id": CHARGER_ID })),
        &setup.cloud.base(),
        read(),
        Person::default(),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Done);
    ran.assert_says("The \"charger_id\" in the config is used for the cloud.");
    assert_eq!(setup.cloud.calls()[0].query("deviceId"), Some(CHARGER_ID));

    // Another charger at the address: nothing more is done.
    let calls = setup.cloud.calls().len();
    let ran = check_with(
        &setup,
        &hub_config(&setup.charger.host(), json!({ "charger_id": "ZZZ999" })),
        &setup.cloud.base(),
        read(),
        Person::default(),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    ran.assert_says("reports another ID than the \"charger_id\" in the config");
    assert_private(&ran.said, &["ZZZ999"]);
    assert_eq!(setup.cloud.calls().len(), calls);
}

#[tokio::test]
async fn the_config_is_read_without_ever_saying_the_key() {
    let charger = |id: &str, config: Value| json!({ "id": id, "name": id, "driver": "v2c", "config": config });
    let with = |devices: Vec<Value>| {
        json!({ "schema_version": 1, "home_name": "", "devices": devices }).to_string()
    };
    let cases: Vec<(String, Option<&str>, &str)> = vec![
        (
            "not json".to_owned(),
            None,
            "The config file is not JSON VESTA can read (line 1",
        ),
        (with(vec![]), None, "The config has no V2C charger"),
        (
            with(vec![
                charger(
                    "one",
                    json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY }),
                ),
                charger(
                    "two",
                    json!({ "host": "192.0.2.11", "cloud_api_key": CLOUD_KEY }),
                ),
            ]),
            None,
            "The config has 2 V2C chargers: `one`, `two`. Say which one with --device.",
        ),
        (
            with(vec![charger(
                "one",
                json!({ "host": "192.0.2.10", "cloud_api_key": CLOUD_KEY }),
            )]),
            Some("three"),
            "no V2C charger with the id `three`. Its chargers: `one`.",
        ),
        (
            with(vec![charger("one", json!({ "host": "192.0.2.10" }))]),
            None,
            "The charger has no \"cloud_api_key\" in the config.",
        ),
        (
            with(vec![charger(
                "one",
                json!({ "host": "192.0.2.10", "cloud_api_key": format!("{CLOUD_KEY} x") }),
            )]),
            None,
            "The charger's settings in the config are not valid: cloud_api_key must be",
        ),
        (
            with(vec![charger(
                "one",
                json!({ "host": "http://192.0.2.10/", "cloud_api_key": CLOUD_KEY }),
            )]),
            None,
            "The charger's settings in the config are not valid: host:",
        ),
    ];
    for (config, device, expected) in cases {
        let mut person = Person::default();
        let report = run_with(
            &config,
            device,
            &read(),
            &mut person,
            Stop::new(),
            "http://127.0.0.1:9",
            TIMING,
        )
        .await;
        assert_eq!(report.outcome, Outcome::Stopped);
        assert_eq!((report.cloud_reads, report.cloud_writes), (0, 0));
        let said = person.said.join("\n");
        assert!(said.contains(expected), "{expected:?} not in {said}");
        assert_private(&person.said, &["http://192.0.2.10/"]);
    }
}

// ---------------------------------------------------------------------------
// The shape
// ---------------------------------------------------------------------------

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vesta-v2c-hours-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn the_saved_shape_keeps_names_and_no_value() {
    let dir = scratch("shape");
    let path = dir.join("reported-shape.json");
    let mut reported = timers(set(0, "21:37", "05:43", "1357"), unset(1));
    reported["owner"] = json!({ "email": "someone@example.com", "phone": "+00 000 111 222" });
    reported["power"] = json!(4321.5);
    reported["flags"] = json!([true, null, "zebra"]);
    // A name that is the charger's ID is hidden too.
    reported[CHARGER_ID] = json!({ "ssid": NETWORK });
    for wrap in [Wrap::Plain, Wrap::Text] {
        let _ = std::fs::remove_file(&path);
        let setup = setup(reported.clone()).await;
        *setup.cloud.state.wrap.lock().unwrap() = wrap;
        let options = Options {
            mode: Mode::Read,
            save_shape: Some(path.clone()),
        };
        let ran = check(&setup, options.clone(), Person::default()).await;
        ran.assert_says("Saved the shape of this answer to reported-shape.json");
        let saved = std::fs::read_to_string(&path).unwrap();
        for value in [
            "21",
            "37",
            "05",
            "43",
            "1357",
            "someone@example.com",
            "000",
            "4321",
            "zebra",
            CHARGER_ID,
            NETWORK,
            CLOUD_KEY,
            "127.0.0.1",
            "something",
        ] {
            assert!(!saved.contains(value), "{value} in {saved}");
        }
        let document: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            document["sent_as_text_inside_a_json_string"],
            json!(wrap == Wrap::Text)
        );
        let shape = &document["shape"];
        assert_eq!(shape["hourstart_00"], json!("<number>"));
        assert_eq!(shape["daysofweek_00"], json!("<string>"));
        assert_eq!(shape["owner"]["email"], json!("<string>"));
        assert_eq!(shape["power"], json!("<number>"));
        assert_eq!(shape["flags"], json!(["<boolean>", "<null>", "<string>"]));
        assert_eq!(shape["<hidden name 1>"], json!({ "ssid": "<string>" }));
        // Never over an existing file.
        let ran = check(&setup, options, Person::default()).await;
        ran.assert_says("reported-shape.json already exists (it is never overwritten)");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn every_value_becomes_its_type() {
    let value = json!({ "a": [1, "x", { "b": false }], "c": null, "d": 2.5 });
    assert_eq!(
        shape::of(&value, &|_| false),
        json!({ "a": ["<number>", "<string>", { "b": "<boolean>" }], "c": "<null>", "d": "<number>" })
    );
}

// ---------------------------------------------------------------------------
// The watch
// ---------------------------------------------------------------------------

#[test]
fn the_watch_is_bounded() {
    assert!(
        WatchPlan::new(9, 5).is_err(),
        "never more often than every 10 s"
    );
    assert!(WatchPlan::new(10, 0).is_err());
    assert!(WatchPlan::new(10, MAX_WATCH_TIMES + 1).is_err());
    assert!(WatchPlan::new(601, 1).is_err());
    let plan = WatchPlan::new(10, MAX_WATCH_TIMES).unwrap();
    assert_eq!((plan.every_s(), plan.times()), (10, 120));
    assert!(ExperimentPlan::new(9).is_err());
    assert!(ExperimentPlan::new(601).is_err());
    assert_eq!(ExperimentPlan::new(DEFAULT_WAIT_S).unwrap().wait_s(), 120);
}

fn watching(every_s: u64, times: u32) -> Options {
    Options {
        mode: Mode::Watch(WatchPlan::new(every_s, times).unwrap()),
        save_shape: None,
    }
}

#[tokio::test]
async fn the_watch_says_when_the_hours_changed_and_after_how_long() {
    let setup = setup(timers(night(0), unset(1))).await;
    let state = Arc::clone(&setup.cloud.state);
    // The person saves new hours in V2C's app as they press Enter; the
    // cloud's copy shows them 250 ms ("25 s") later.
    let person = Person::default().then(
        Some(""),
        Some(Box::new(move || {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut reported = state.reported.lock().unwrap();
                reported["hourend_00"] = json!(7);
            });
        })),
    );
    let ran = check(&setup, watching(10, 6), person).await;
    assert_eq!(ran.report.outcome, Outcome::Done);
    ran.assert_says("Watching: 6 reads of the cloud's copy, one every 10 s (up to 50 s). That spends 6 of today's calls");
    ran.assert_says("after you pressed Enter (read 4 of 6): the cloud's copy shows new hours.");
    ran.assert_says(
        "The first timer (fields `_00`): 22:00 to 07:00 (past midnight), Monday to Friday \
         (before: 22:00 to 06:00 (past midnight), Monday to Friday).",
    );
    assert_eq!(ran.report.cloud_reads, 1 + 4, "stops once the change shows");
    assert_eq!(ran.report.cloud_writes, 0);
}

#[tokio::test]
async fn the_watch_spends_no_more_than_it_said_and_stops_on_ctrl_c() {
    let setup = setup(timers(night(0), unset(1))).await;
    let ran = check(&setup, watching(10, 3), Person::answering(&[""])).await;
    assert_eq!(ran.report.cloud_reads, 1 + 3);
    ran.assert_says("No change in 3 reads (20 s).");

    let calls = setup.cloud.calls().len();
    let stop = Stop::new();
    let person = Person {
        stop_when: Some(("(read 1 of 5)".to_owned(), stop.clone())),
        ..Person::answering(&[""])
    };
    let ran = check_with(
        &setup,
        &setup.config,
        &setup.cloud.base(),
        watching(10, 5),
        person,
        stop,
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    ran.assert_says("Stopped after 1 of 5 reads. Nothing was written.");
    assert_eq!(setup.cloud.calls().len(), calls + 2);

    // No answer to "press Enter": nothing more is read.
    let ran = check(&setup, watching(10, 5), Person::default()).await;
    assert_eq!(ran.report.cloud_reads, 1);
}

// ---------------------------------------------------------------------------
// The experiment: which write, whatever the cloud does
// ---------------------------------------------------------------------------

fn window(start: &str, end: &str, days: &[Weekday]) -> ChargingWindow {
    ChargingWindow {
        start: start.parse().unwrap(),
        end: end.parse().unwrap(),
        days: days.to_vec(),
    }
}

use vesta_core::{ChargingWindow, Weekday};

#[test]
fn a_nudge_moves_the_end_by_one_minute_and_keeps_the_window_whole() {
    use Weekday::*;
    let w = |s, e| window(s, e, &[Monday]);
    assert_eq!(nudged(&w("22:00", "06:00")), Some(w("22:00", "06:01")));
    assert_eq!(
        nudged(&w("08:00", "23:59")),
        Some(w("08:00", "23:58")),
        "never past midnight"
    );
    assert_eq!(nudged(&w("00:00", "23:59")), Some(w("00:00", "23:58")));
    assert_eq!(
        nudged(&w("10:00", "09:59")),
        Some(w("10:00", "09:58")),
        "never empty"
    );
    assert_eq!(nudged(&w("23:00", "00:00")), Some(w("23:00", "00:01")));
    assert_eq!(widest(), window("00:00", "23:59", &Weekday::ALL));
}

/// AGENTS.md rule 7 for the experiment: whatever the timers and whichever
/// way the cloud numbers them, a write either changes nothing, moves the
/// end of a timer that is set by one minute, or (only when none is set)
/// stores the widest timer in one that is not.
#[test]
fn every_write_is_harmless_whatever_the_numbering() {
    use ReportedTimer::{NotSet, Set};
    use Weekday::*;
    let windows = [
        window(
            "22:00",
            "06:00",
            &[Monday, Tuesday, Wednesday, Thursday, Friday],
        ),
        window("00:00", "08:00", &Weekday::ALL),
        window("13:00", "23:59", &[Saturday, Sunday]),
        window("10:00", "09:59", &[Sunday]),
    ];
    let mut cases = vec![vec![NotSet, NotSet]];
    for a in &windows {
        cases.push(vec![Set(a.clone()), NotSet]);
        cases.push(vec![NotSet, Set(a.clone())]);
        for b in &windows {
            cases.push(vec![Set(a.clone()), Set(b.clone())]);
        }
    }
    for before in cases {
        let plan = plan(&before).unwrap();
        let probes = match &plan {
            Plan::Nudge(probes) => probes.clone(),
            Plan::Store(probe) => vec![probe.clone()],
        };
        for probe in probes {
            let mut lands = 0;
            for numbering in [Numbering::FromZero, Numbering::FromOne] {
                let after = probe.predicts(&before, numbering);
                let changed: Vec<usize> = (0..2).filter(|i| after[*i] != before[*i]).collect();
                lands += changed.len();
                assert!(changed.len() <= 1, "{before:?} {probe:?}");
                for slot in changed {
                    match (&before[slot], &after[slot], &plan) {
                        (Set(was), Set(now), Plan::Nudge(_)) => {
                            assert_eq!((was.start, &was.days), (now.start, &now.days));
                            let moved = (i32::from(now.end.minutes())
                                - i32::from(was.end.minutes()))
                            .rem_euclid(1440);
                            assert!(moved == 1 || moved == 1439, "{was:?} → {now:?}");
                        }
                        (NotSet, Set(now), Plan::Store(_)) => assert_eq!(*now, widest()),
                        other => panic!("{other:?}"),
                    }
                }
            }
            assert!(lands >= 1, "some numbering lands it: {before:?} {probe:?}");
        }
    }
}

/// The experiment, start to end: `answers` typed by the person.
async fn experiment_with(setup: &Setup, wait_s: u64, person: Person) -> Ran {
    check(setup, experiment(wait_s), person).await
}

fn timer_ids(setup: &Setup) -> Vec<String> {
    setup
        .cloud
        .calls()
        .iter()
        .filter_map(|call| call.query("timerId").map(str::to_owned))
        .collect()
}

fn ends(setup: &Setup) -> Vec<String> {
    setup
        .cloud
        .calls()
        .iter()
        .filter_map(|call| {
            call.body
                .as_ref()
                .map(|body| body["timeEnd"].as_str().unwrap().to_owned())
        })
        .collect()
}

#[tokio::test]
async fn two_equal_timers_numbered_0_1_one_write_and_it_is_put_back() {
    let setup = setup(timers(night(0), night(1))).await;
    let ran = experiment_with(&setup, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.numbering, Some(Numbering::FromZero));
    assert_eq!(timer_ids(&setup), ["1", "1"]);
    assert_eq!(ends(&setup), ["06:01", "06:00"]);
    ran.assert_asks("Type \"change\"");
    ran.assert_says("If the cloud numbers its timers 1/2: the first timer (fields `_00`)");
    ran.assert_says("timerId 1 changed the second timer (fields `_01`): the cloud numbers its timers 0/1. That is what the driver assumes.");
    ran.assert_says("The copy showed the write at the first read");
    ran.assert_says("Back as before:");
    assert_eq!(
        ran.last(),
        "Everything is as it was. The charger's schedule switch was not touched."
    );
}

#[tokio::test]
async fn two_equal_timers_numbered_1_2() {
    let setup = setup(timers(night(0), night(1))).await;
    setup.cloud.state.first_timer_id.store(1, Ordering::SeqCst);
    let ran = experiment_with(&setup, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.numbering, Some(Numbering::FromOne));
    assert_eq!(timer_ids(&setup), ["1", "1"]);
    ran.assert_says("timerId 1 changed the first timer (fields `_00`): the cloud numbers its timers 1/2. The driver assumes 0/1: it must be corrected");
}

#[tokio::test]
async fn different_timers_numbered_0_1() {
    let setup = setup(timers(night(0), set(1, "13:00", "15:00", "67"))).await;
    let ran = experiment_with(&setup, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.numbering, Some(Numbering::FromZero));
    assert_eq!(timer_ids(&setup), ["0", "0"]);
    ran.assert_says("Only if the cloud refuses that outright: write timerId 2: 13:00 to 15:01, Saturday and Sunday.");
}

#[tokio::test]
async fn different_timers_numbered_1_2_the_second_step_after_a_refusal() {
    let setup = setup(timers(night(0), set(1, "13:00", "15:00", "67"))).await;
    setup.cloud.state.first_timer_id.store(1, Ordering::SeqCst);
    let ran = experiment_with(&setup, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.numbering, Some(Numbering::FromOne));
    assert_eq!(timer_ids(&setup), ["0", "2", "2"]);
    assert_eq!(ends(&setup), ["06:01", "15:01", "15:00"]);
    ran.assert_says("The cloud refused it (HTTP 400).");
    ran.assert_says(
        "timerId 2 changed the second timer (fields `_01`): the cloud numbers its timers 1/2.",
    );
}

#[tokio::test]
async fn one_timer_set_and_timer_id_0_refused_stops_with_nothing_changed() {
    let setup = setup(timers(night(0), unset(1))).await;
    setup.cloud.state.first_timer_id.store(1, Ordering::SeqCst);
    let ran = experiment_with(&setup, 120, Person::answering(&["change"])).await;
    assert_eq!(
        ran.report.outcome,
        Outcome::Stopped,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.numbering, None);
    assert_eq!(timer_ids(&setup), ["0"]);
    ran.assert_says("If it refused timerId 0, that points to 1/2 numbering");
}

#[tokio::test]
async fn a_copy_that_lags_is_measured_and_what_it_means_for_the_driver_said() {
    let first = setup(timers(night(0), night(1))).await;
    // Each write shows 70 ms ("7 s") after it was accepted.
    first.cloud.state.lag_ms.store(70, Ordering::SeqCst);
    let ran = experiment_with(&first, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.numbering, Some(Numbering::FromZero));
    ran.assert_says("The copy showed the write only at read 5");
    // Within the 9 s the driver reads its copy after saving.
    ran.assert_says("which reads its copy for up to 9 s after saving, would see it");
    ran.assert_says("The copy showed the put-back only at read 5");
    ran.assert_says("What this run found:");

    // Later than that: the panel would say sent, not confirmed yet.
    let later = setup(timers(night(0), night(1))).await;
    later.cloud.state.lag_ms.store(120, Ordering::SeqCst);
    let ran = experiment_with(&later, 120, Person::answering(&["change"])).await;
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    ran.assert_says("later than the driver reads its copy after saving (9 s)");
    ran.assert_says("the hours were sent and not confirmed yet, not that the save failed");
}

/// The answer to the person's "press Enter when you have done that".
fn and_then_no(person: Person) -> Person {
    person.then(Some("no"), None)
}

#[tokio::test]
async fn a_cloud_that_says_ok_and_changes_nothing_gets_one_write() {
    let setup = setup(timers(night(0), night(1))).await;
    setup.cloud.state.applies.store(false, Ordering::SeqCst);
    let ran = experiment_with(&setup, 20, and_then_no(Person::answering(&["change"]))).await;
    assert_eq!(
        ran.report.outcome,
        Outcome::PutRightByHand,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.cloud_writes, 1, "nothing more is written");
    ran.assert_says("Nothing changed in 20 s");
    ran.assert_says("It may still reach the charger.");
    ran.assert_says(
        "The hours before the experiment were: the first timer (fields `_00`): 22:00 to 06:00",
    );
    ran.assert_says("set the timers back to the hours before the experiment");
    // The copy shows the hours as before already: no offer to read until
    // it does, which would prove nothing.
    assert_eq!(ran.asked.len(), 1, "{:?}", ran.asked);
    ran.assert_says(
        "Run the reading (the same command without --write-experiment) in a few minutes",
    );
    assert_eq!(
        ran.last(),
        "One timer may now end at 06:01 instead of as before: the second timer (fields `_01`) if \
         the cloud numbers its timers 0/1, or the first timer (fields `_00`) if the cloud numbers \
         its timers 1/2."
    );
}

#[tokio::test]
async fn a_cloud_that_changes_both_timers_gets_one_write() {
    for (first, second) in [
        (night(0), night(1)),
        (night(0), set(1, "13:00", "15:00", "67")),
    ] {
        let setup = setup(timers(first, second)).await;
        setup.cloud.state.writes_both.store(true, Ordering::SeqCst);
        let ran = experiment_with(&setup, 20, and_then_no(Person::answering(&["change"]))).await;
        assert_eq!(
            ran.report.outcome,
            Outcome::PutRightByHand,
            "{}",
            ran.said.join("\n")
        );
        assert_eq!(ran.report.cloud_writes, 1);
        ran.assert_says("The copy shows a change neither numbering predicts");
        assert_eq!(
            ran.last(),
            "The timers may not be as they were before the experiment."
        );
    }
}

#[tokio::test]
async fn the_internet_dropping_after_the_first_write() {
    let setup = setup(timers(night(0), night(1))).await;
    setup
        .cloud
        .state
        .down_after_writes
        .store(1, Ordering::SeqCst);
    let ran = experiment_with(&setup, 10, and_then_no(Person::answering(&["change"]))).await;
    assert_eq!(
        ran.report.outcome,
        Outcome::PutRightByHand,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.cloud_writes, 1);
    ran.assert_says("not read: the cloud did not answer in time.");
    ran.assert_says("The copy could not be read at all in 10 s since the write (no internet?).");
    assert!(
        ran.last().starts_with("One timer may now end at 06:01"),
        "{}",
        ran.last()
    );
}

#[tokio::test]
async fn nothing_is_written_without_the_typed_word_or_after_ctrl_c_at_the_question() {
    for person in [
        Person::default(),
        Person::answering(&["yes"]),
        Person::answering(&[" Change "]),
    ] {
        let setup = setup(timers(night(0), night(1))).await;
        let typed_change = person
            .answers
            .front()
            .is_some_and(|(a, _)| a.as_deref() == Some(" Change "));
        let ran = experiment_with(&setup, 10, person).await;
        if typed_change {
            assert_eq!(
                ran.report.outcome,
                Outcome::Done,
                "case and spaces do not matter"
            );
        } else {
            assert_eq!(ran.report.outcome, Outcome::Stopped);
            assert_eq!(ran.report.cloud_writes, 0);
            assert_eq!(ran.last(), "Stopped. Nothing was written.");
        }
    }
}

#[tokio::test]
async fn ctrl_c_after_the_first_write_says_what_to_put_back() {
    let setup = setup(timers(night(0), night(1))).await;
    let stop = Stop::new();
    let person = Person {
        stop_when: Some(("The cloud accepted it".to_owned(), stop.clone())),
        ..Person::answering(&["change"])
    };
    let ran = check_with(
        &setup,
        &setup.config,
        &setup.cloud.base(),
        experiment(120),
        person,
        stop,
    )
    .await;
    assert_eq!(
        ran.report.outcome,
        Outcome::PutRightByHand,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.cloud_writes, 1);
    ran.assert_says("Stopped (Ctrl-C).");
    assert!(
        ran.last().starts_with("One timer may now end at 06:01"),
        "{}",
        ran.last()
    );
    assert_eq!(ran.asked.len(), 1, "no more questions after Ctrl-C");
}

#[tokio::test]
async fn ctrl_c_once_the_change_showed_names_the_timer_to_put_back() {
    let setup = setup(timers(night(0), night(1))).await;
    let stop = Stop::new();
    let person = Person {
        stop_when: Some(("changed the second timer".to_owned(), stop.clone())),
        ..Person::answering(&["change"])
    };
    let ran = check_with(
        &setup,
        &setup.config,
        &setup.cloud.base(),
        experiment(120),
        person,
        stop,
    )
    .await;
    assert_eq!(
        ran.report.outcome,
        Outcome::PutRightByHand,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.numbering, Some(Numbering::FromZero));
    assert_eq!(ran.report.cloud_writes, 1);
    ran.assert_says("Stopped (Ctrl-C) before putting it back.");
    assert_eq!(
        ran.last(),
        "The second timer (fields `_01`) may still end at 06:01 instead of 06:00."
    );
}

#[tokio::test]
async fn a_put_back_that_does_not_show_is_said_and_can_be_checked_after_fixing_it() {
    let setup = setup(timers(night(0), night(1))).await;
    let state = Arc::clone(&setup.cloud.state);
    // The cloud takes the test write, then stops applying writes: the
    // put-back is accepted but never shows. The person sets it back in
    // V2C's app; the tool then sees the hours as before.
    let stop_applying = Arc::clone(&state);
    let person = Person {
        stop_when: None,
        ..Person::answering(&["change"])
    }
    .then(
        Some(""),
        Some(Box::new(move || {
            let mut reported = state.reported.lock().unwrap();
            reported["minuteend_01"] = json!(0);
        })),
    );
    let ran = {
        let watcher = tokio::spawn(async move {
            // Once the first write showed, the cloud stops applying.
            for _ in 0..200 {
                if stop_applying.reported.lock().unwrap()["minuteend_01"] == json!(1) {
                    stop_applying.applies.store(false, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let ran = experiment_with(&setup, 20, person).await;
        watcher.abort();
        ran
    };
    assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
    assert_eq!(ran.report.cloud_writes, 2);
    ran.assert_says("The original hours were sent back, but the cloud's copy has not shown them.");
    ran.assert_says("The cloud's copy shows the hours as before");
    assert!(
        ran.last().ends_with("Everything is as it was."),
        "{}",
        ran.last()
    );
}

#[tokio::test]
async fn hours_changed_in_the_app_while_the_plan_is_read_are_never_overwritten() {
    for (first, second, word) in [
        (night(0), night(1), "change"),
        (unset(0), unset(1), "store"),
    ] {
        let setup = setup(timers(first, second)).await;
        schedule(&setup, false);
        let state = Arc::clone(&setup.cloud.state);
        // Someone changes the hours in V2C's app while the person reads.
        let mut person = Person::default().then(
            Some(word),
            Some(Box::new(move || {
                let mut reported = state.reported.lock().unwrap();
                for (key, value) in set(0, "01:00", "07:00", "67").as_object().unwrap() {
                    reported[key] = value.clone();
                }
            })),
        );
        let setup_before = timers_now(&setup.cloud);
        let report = run_with(
            &setup.config,
            None,
            &experiment(10),
            &mut person,
            Stop::new(),
            &setup.cloud.base(),
            TIMING,
        )
        .await;
        assert_eq!(report.outcome, Outcome::Stopped);
        assert_eq!(report.cloud_writes, 0, "{word}");
        assert_ne!(
            timers_now(&setup.cloud),
            setup_before,
            "the app's change stays"
        );
    }
}

#[tokio::test]
async fn read_only_chargers_are_never_written() {
    let setup = setup(timers(night(0), night(1))).await;
    let config = hub_config(&setup.charger.host(), json!({ "read_only": true }));
    let ran = check_with(
        &setup,
        &config,
        &setup.cloud.base(),
        experiment(10),
        Person::answering(&["change"]),
        Stop::new(),
    )
    .await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    assert_eq!(ran.report.cloud_writes, 0);
    ran.assert_says("monitoring only");
    assert!(ran.asked.is_empty());
}

// ---------------------------------------------------------------------------
// The experiment with no timer set (this household's charger)
// ---------------------------------------------------------------------------

/// The charger's schedule switch, as the charger reports it.
fn schedule(setup: &Setup, on: bool) {
    setup.charger.set("Timer", json!(i32::from(on)));
}

#[tokio::test]
async fn no_timer_set_and_the_schedule_on_nothing_is_written() {
    let setup = setup(timers(unset(0), unset(1))).await;
    schedule(&setup, true);
    let ran = experiment_with(&setup, 10, Person::answering(&["store"])).await;
    assert_eq!(ran.report.outcome, Outcome::Stopped);
    assert_eq!(ran.report.cloud_writes, 0);
    ran.assert_says("No timer is set on the charger, and its schedule is switched ON.");
    ran.assert_says("this tool never switches it");
    assert!(ran.asked.is_empty(), "not even asked");
    // Nothing on the charger was written either (checked for every run).
}

#[tokio::test]
async fn no_timer_set_stores_the_widest_one_says_where_and_sees_it_cleared() {
    for first_timer_id in [0, 1] {
        let setup = setup(timers(unset(0), unset(1))).await;
        schedule(&setup, false);
        setup
            .cloud
            .state
            .first_timer_id
            .store(first_timer_id, Ordering::SeqCst);
        let landed = if first_timer_id == 0 { 1 } else { 0 };
        let state = Arc::clone(&setup.cloud.state);
        // The person clears it on V2C's website, then presses Enter.
        let person = Person::answering(&["store"]).then(
            Some(""),
            Some(Box::new(move || {
                let mut reported = state.reported.lock().unwrap();
                for (key, value) in unset(landed).as_object().unwrap() {
                    reported[key] = value.clone();
                }
            })),
        );
        let ran = experiment_with(&setup, 20, person).await;
        assert_eq!(ran.report.outcome, Outcome::Done, "{}", ran.said.join("\n"));
        assert_eq!(timer_ids(&setup), ["1"], "one write");
        let body = setup
            .cloud
            .calls()
            .into_iter()
            .find(|call| call.path == "/device/timer")
            .and_then(|call| call.body)
            .unwrap();
        assert_eq!(
            body,
            json!({ "timeStart": "00:00", "timeEnd": "23:59", "daysOfWeek": "1234567" })
        );
        ran.assert_asks("Type \"store\"");
        ran.assert_says("STORES ONE TIMER, AND CANNOT REMOVE IT");
        ran.assert_says("A timer from 00:00 to 00:00 might mean all day or never");
        ran.assert_says("Open \"Programar carga\"");
        let which = if landed == 1 { "second" } else { "first" };
        ran.assert_says(&format!("timerId 1 changed the {which} timer"));
        ran.assert_says("What is left: a timer that only you can clear.");
        assert_eq!(
            ran.report.numbering,
            Some(if first_timer_id == 0 {
                Numbering::FromZero
            } else {
                Numbering::FromOne
            })
        );
        assert!(
            ran.last().ends_with("Everything is as it was."),
            "{}",
            ran.last()
        );
    }
}

#[tokio::test]
async fn a_stored_timer_not_cleared_is_the_last_thing_said() {
    let setup = setup(timers(unset(0), unset(1))).await;
    schedule(&setup, false);
    let ran = experiment_with(&setup, 10, and_then_no(Person::answering(&["store"]))).await;
    assert_eq!(
        ran.report.outcome,
        Outcome::PutRightByHand,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(
        ran.last(),
        "A timer is stored on the charger that was not there before: 00:00 to 23:59, every day, \
         in the second timer (fields `_01`)."
    );
    // The person cleared nothing: it is still there.
    assert_eq!(
        timers_now(&setup.cloud).unwrap()[1],
        ReportedTimer::Set(widest())
    );
}

#[tokio::test]
async fn the_schedule_switched_on_before_storing_stops_without_writing() {
    let setup = setup(timers(unset(0), unset(1))).await;
    schedule(&setup, false);
    let charger = setup.charger.shared();
    // Someone switches the schedule on while the person reads the plan.
    let person = Person::default().then(
        Some("store"),
        Some(Box::new(move || charger.set("Timer", json!(1)))),
    );
    let ran = experiment_with(&setup, 10, person).await;
    assert_eq!(
        ran.report.outcome,
        Outcome::Stopped,
        "{}",
        ran.said.join("\n")
    );
    assert_eq!(ran.report.cloud_writes, 0);
    ran.assert_says("The charger's schedule has just been switched on: nothing was written.");
}

#[tokio::test]
async fn no_timer_set_and_a_write_that_never_shows() {
    let setup = setup(timers(unset(0), unset(1))).await;
    schedule(&setup, false);
    setup.cloud.state.applies.store(false, Ordering::SeqCst);
    let ran = experiment_with(&setup, 10, and_then_no(Person::answering(&["store"]))).await;
    assert_eq!(ran.report.outcome, Outcome::PutRightByHand);
    assert_eq!(
        ran.report.cloud_writes, 1,
        "never the other numbering's write"
    );
    assert_eq!(
        ran.last(),
        "A timer may be stored on the charger that was not there before: 00:00 to 23:59, every \
         day, in the second timer (fields `_01`) if the cloud numbers its timers 0/1, or in the \
         first timer (fields `_00`) if the cloud numbers its timers 1/2."
    );
}

// ---------------------------------------------------------------------------
// The closed list, for every mode at once
// ---------------------------------------------------------------------------

/// Every mode of the tool, one after the other against the same mocks:
/// only `POST /device/timer` and `GET /device/reported` reach the cloud,
/// only `GET /RealTimeData` reaches the charger (never a write, never its
/// schedule switch), and the charger's ID only ever goes to the cloud as
/// `deviceId`.
#[tokio::test]
async fn the_tool_only_ever_sends_the_closed_list() {
    let setup = setup(timers(night(0), set(1, "13:00", "15:00", "67"))).await;
    setup.cloud.state.first_timer_id.store(1, Ordering::SeqCst);
    let dir = scratch("closed-list");
    let options = [
        Options {
            mode: Mode::Read,
            save_shape: Some(dir.join("shape.json")),
        },
        watching(10, 2),
        experiment(10),
    ];
    let answers: [&[&str]; 3] = [&[], &[""], &["change"]];
    for (options, answers) in options.into_iter().zip(answers) {
        check(&setup, options, and_then_no(Person::answering(answers))).await;
    }
    schedule(&setup, false);
    set_reported(&setup.cloud.state, timers(unset(0), unset(1)));
    check(
        &setup,
        experiment(10),
        and_then_no(Person::answering(&["store"])),
    )
    .await;

    let calls = setup.cloud.calls();
    assert_only_the_closed_list(&calls, &["0", "1", "2"], CLOUD_KEY);
    assert!(calls.iter().any(|c| c.path == "/device/timer"));
    for call in &calls {
        assert_eq!(call.query("deviceId"), Some(CHARGER_ID));
    }
    let requests = setup.charger.requests();
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|r| r == "GET /RealTimeData"),
        "{requests:?}"
    );
    assert!(setup.charger.writes().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}
