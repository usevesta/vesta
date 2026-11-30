//! Finding chargers, against pretend chargers on loopback only: every
//! search here asks addresses on `127.0.0.1` and nothing else (`begin`
//! refuses anything else in a test build, and the last test proves it).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::any;
use serde_json::{Value, json};
use vesta_core::{DeviceDriver, DriverContext};

use super::*;
use crate::V2cDriver;
use crate::mock::MockCharger;
use crate::tests::dead_host;

fn fast() -> Waits {
    Waits {
        connect: Duration::from_millis(300),
        answer: Duration::from_millis(800),
    }
}

fn at(mocks: &[&MockCharger]) -> V2cChargers {
    let fast = fast();
    V2cChargers::only(mocks.iter().map(|mock| mock.addr())).with_waits(fast.connect, fast.answer)
}

fn with_id(id: &str) -> Value {
    let mut data = MockCharger::sample();
    data["ID"] = json!(id);
    data
}

fn home_charger(id: &str, name: &str, host: &str, charger_id: Option<&str>) -> DeviceConfig {
    let mut config = json!({ "host": host });
    if let Some(charger_id) = charger_id {
        config["charger_id"] = json!(charger_id);
    }
    serde_json::from_value(json!({
        "id": id, "name": name, "driver": "v2c", "config": config,
    }))
    .unwrap()
}

/// Asks for the step until the search is done.
async fn settled(flow: &mut Box<dyn AccountFlow>) -> FlowStep {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let step = flow.step().await;
        if !matches!(step, FlowStep::Working { .. }) {
            return step;
        }
        assert!(Instant::now() < deadline, "still looking after 10 s");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn listed(step: &FlowStep) -> Vec<(String, FoundStatus)> {
    let FlowStep::Review { found } = step else {
        panic!("expected the list, got {step:?}");
    };
    assert!(
        found
            .iter()
            .all(|thing| thing.kind == EndpointType::EvCharger),
        "{found:?}"
    );
    found
        .iter()
        .map(|thing| (thing.name.clone(), thing.status))
        .collect()
}

fn ids(step: &FlowStep) -> Vec<String> {
    let FlowStep::Review { found } = step else {
        panic!("expected the list, got {step:?}");
    };
    found.iter().map(|thing| thing.id.clone()).collect()
}

fn owned(list: &[(&str, FoundStatus)]) -> Vec<(String, FoundStatus)> {
    list.iter()
        .map(|(name, status)| ((*name).to_owned(), *status))
        .collect()
}

#[tokio::test]
async fn a_charger_found_becomes_an_ordinary_entry() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let provider = at(&[&charger]);
    let mut flow = provider.begin(Vec::new()).await.unwrap();
    assert!(matches!(flow.step().await, FlowStep::Working { .. }));
    let step = settled(&mut flow).await;
    assert_eq!(listed(&step), owned(&[("Car charger", FoundStatus::Ready)]));
    // Asked once, with the one request the driver makes anyway.
    assert_eq!(charger.requests(), ["GET /RealTimeData"]);
    // Asking again does not search again.
    let _ = flow.step().await;
    assert_eq!(charger.reads(), 1);

    let entries = flow.finish(&ids(&step)).await.unwrap();
    assert_eq!(entries.len(), 1);
    let entry = serde_json::to_value(&entries[0]).unwrap();
    assert_eq!(entry["id"], "car_charger");
    assert_eq!(entry["name"], "Car charger");
    assert_eq!(entry["driver"], "v2c");
    // The address it answered at, its ID, the default readings.
    assert_eq!(
        entry["config"],
        json!({ "host": charger.host(), "charger_id": "ABC123" })
    );
    let driver = V2cDriver::from_config(&entries[0].config, &DriverContext::in_memory()).unwrap();
    let endpoints: Vec<String> = driver
        .describe()
        .endpoints
        .iter()
        .map(|endpoint| endpoint.id.to_string())
        .collect();
    assert_eq!(endpoints, ["charger", "grid", "house"]);
    // Nothing was ever written to it.
    assert!(charger.writes().is_empty());
    // Handed over once.
    assert_eq!(flow.finish(&ids(&step)).await, Err(AccountFailure::Gone));
}

#[tokio::test]
async fn a_charger_already_in_the_home_is_not_offered_again() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let elsewhere = dead_host().await;
    // Known by its ID, saved at an address where it no longer answers.
    let by_id = vec![home_charger(
        "garage",
        "Garage charger",
        &elsewhere,
        Some("ABC123"),
    )];
    let mut flow = at(&[&charger]).begin(by_id).await.unwrap();
    assert_eq!(
        listed(&settled(&mut flow).await),
        owned(&[("Garage charger", FoundStatus::AlreadyAdded)])
    );
    // Written by hand without its ID: the ID it answers with at its
    // address is its own.
    let by_address = vec![home_charger(
        "garage",
        "Garage charger",
        &charger.host(),
        None,
    )];
    let mut flow = at(&[&charger]).begin(by_address).await.unwrap();
    let step = settled(&mut flow).await;
    assert_eq!(
        listed(&step),
        owned(&[("Garage charger", FoundStatus::AlreadyAdded)])
    );
    assert!(flow.finish(&ids(&step)).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_charger_of_the_home_that_does_not_answer_is_not_found() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let gone = dead_host().await;
    let home = vec![
        home_charger("car_charger", "Car charger", &gone, Some("XYZ789")),
        home_charger("other", "Another charger", &gone, None),
    ];
    let mut flow = at(&[&charger]).begin(home).await.unwrap();
    let step = settled(&mut flow).await;
    // The new one gets a name and an id the home does not use yet.
    assert_eq!(
        listed(&step),
        owned(&[
            ("Car charger 2", FoundStatus::Ready),
            ("Another charger", FoundStatus::NotFound),
            ("Car charger", FoundStatus::NotFound),
        ])
    );
    let entries = flow.finish(&ids(&step)).await.unwrap();
    assert_eq!(entries.len(), 1, "only what is ready is handed over");
    assert_eq!(entries[0].id, "car_charger_2");
}

#[tokio::test]
async fn nothing_found_is_said() {
    let dead = dead_host().await;
    let fast = fast();
    let provider = V2cChargers::only([dead.parse::<SocketAddr>().unwrap()])
        .with_waits(fast.connect, fast.answer);
    let mut flow = provider.begin(Vec::new()).await.unwrap();
    assert_eq!(
        settled(&mut flow).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    // Nowhere to ask at all.
    let mut flow = V2cChargers::only([]).begin(Vec::new()).await.unwrap();
    assert_eq!(
        settled(&mut flow).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    assert_eq!(flow.finish(&[]).await, Err(AccountFailure::Gone));
}

#[tokio::test]
async fn two_chargers_are_both_offered() {
    let first = MockCharger::start(with_id("ABC123")).await;
    let second = MockCharger::start(with_id("DEF456")).await;
    let mut flow = at(&[&first, &second]).begin(Vec::new()).await.unwrap();
    let step = settled(&mut flow).await;
    assert_eq!(
        listed(&step),
        owned(&[
            ("Car charger", FoundStatus::Ready),
            ("Car charger 2", FoundStatus::Ready),
        ])
    );
    // One of them chosen: only that one.
    let entries = flow.finish(&ids(&step)[1..]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "car_charger_2");
    assert_eq!(entries[0].config["host"], json!(second.host()));
    assert_eq!(entries[0].config["charger_id"], "DEF456");

    // The same charger answering at two addresses is one charger.
    let twin = MockCharger::start(with_id("ABC123")).await;
    let mut flow = at(&[&first, &twin]).begin(Vec::new()).await.unwrap();
    assert_eq!(
        listed(&settled(&mut flow).await),
        owned(&[("Car charger", FoundStatus::Ready)])
    );
}

#[tokio::test]
async fn something_else_at_that_path_is_not_a_charger() {
    let others = [
        MockCharger::not_a_charger(200, "<html><body>Router</body></html>").await,
        MockCharger::not_a_charger(404, "Not found").await,
        MockCharger::not_a_charger(200, r#"{"status":"ok"}"#).await,
        MockCharger::not_a_charger(200, r#"[{"ID":"ABC123","ChargeState":2}]"#).await,
        // Something that only looks a little like one.
        MockCharger::start(json!({ "ID": "ABC123" })).await,
        MockCharger::start(json!({ "ChargeState": 2 })).await,
        MockCharger::not_a_charger(200, &"x".repeat(100 * 1024)).await,
    ];
    let charger = MockCharger::start(MockCharger::sample()).await;
    let mut asked: Vec<&MockCharger> = others.iter().collect();
    asked.push(&charger);
    let mut flow = at(&asked).begin(Vec::new()).await.unwrap();
    let step = settled(&mut flow).await;
    assert_eq!(listed(&step), owned(&[("Car charger", FoundStatus::Ready)]));
    let entries = flow.finish(&ids(&step)).await.unwrap();
    assert_eq!(entries[0].config["host"], json!(charger.host()));
    for other in &others {
        assert_eq!(
            other.requests(),
            ["GET /RealTimeData"],
            "asked once, only that"
        );
        assert!(other.writes().is_empty());
    }

    // Only things that are not chargers: nothing found.
    let mut flow = at(&others.iter().collect::<Vec<_>>())
        .begin(Vec::new())
        .await
        .unwrap();
    assert_eq!(
        settled(&mut flow).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
}

/// Many addresses that all answer slowly, counting how many are asked at
/// once.
#[derive(Default)]
struct Crowd {
    delay_ms: u64,
    now: AtomicUsize,
    most: AtomicUsize,
    asked: AtomicUsize,
}

async fn slow_nobody(State(crowd): State<Arc<Crowd>>) -> StatusCode {
    crowd.asked.fetch_add(1, Ordering::SeqCst);
    let now = crowd.now.fetch_add(1, Ordering::SeqCst) + 1;
    crowd.most.fetch_max(now, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(crowd.delay_ms)).await;
    crowd.now.fetch_sub(1, Ordering::SeqCst);
    StatusCode::NOT_FOUND
}

/// `n` addresses on loopback that answer `404` after `delay_ms`.
async fn start_crowd(n: usize, delay_ms: u64) -> (Arc<Crowd>, V2cChargers) {
    let crowd = Arc::new(Crowd {
        delay_ms,
        ..Crowd::default()
    });
    let mut addresses = Vec::new();
    for _ in 0..n {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        addresses.push(listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(slow_nobody))
            .with_state(Arc::clone(&crowd));
        tokio::spawn(async move { axum::serve(listener, app).await });
    }
    let fast = fast();
    let provider = V2cChargers::only(addresses).with_waits(fast.connect, fast.answer);
    (crowd, provider)
}

#[tokio::test]
async fn the_search_is_bounded() {
    let (crowd, provider) = start_crowd(50, 100).await;
    let mut flow = provider.begin(Vec::new()).await.unwrap();
    assert_eq!(
        settled(&mut flow).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    assert_eq!(crowd.asked.load(Ordering::SeqCst), 50, "each address once");
    let most = crowd.most.load(Ordering::SeqCst);
    assert!(most <= PARALLEL, "{most} at once");
    assert!(most > 1, "asked one at a time");

    // An address that takes the connection and never answers is given up
    // after the answer's wait.
    let stuck = MockCharger::start(MockCharger::sample()).await;
    stuck.set_delay(10_000);
    let started = Instant::now();
    let mut flow = at(&[&stuck]).begin(Vec::new()).await.unwrap();
    assert_eq!(
        settled(&mut flow).await,
        FlowStep::Failed {
            reason: AccountFailure::NothingFound
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );

    // A search whose sign-in is dropped (cancelled, idle, pushed out)
    // stops asking.
    let (crowd, provider) = start_crowd(40, 300).await;
    let flow = provider.begin(Vec::new()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(flow);
    tokio::time::sleep(Duration::from_millis(700)).await;
    let asked = crowd.asked.load(Ordering::SeqCst);
    assert!(asked <= PARALLEL, "{asked} asked after the sign-in went");
}

#[test]
fn every_search_has_a_bound() {
    const {
        assert!(PARALLEL == 16);
        assert!(MAX_ADDRESSES >= 253 + PARALLEL);
        assert!(MAX_SEARCH.as_secs() <= 60);
    }
    // The home network is one /24 at most, whatever its size (more in
    // `discovery`), and a pretend list is cut too.
    let many = (1..=400u16).map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
    let provider = V2cChargers::only(many);
    assert_eq!(
        provider.place.addresses(&Home::default()).len(),
        MAX_ADDRESSES
    );
}

#[tokio::test]
#[should_panic(expected = "a test never asks the home network")]
async fn a_test_cannot_ask_the_home_network() {
    let _ = V2cChargers::on_the_home_network().begin(Vec::new()).await;
}

#[tokio::test]
#[should_panic(expected = "a test never asks the home network")]
async fn a_test_cannot_ask_another_machine() {
    let elsewhere = SocketAddr::from(([192, 0, 2, 10], 80));
    let _ = V2cChargers::only([elsewhere]).begin(Vec::new()).await;
}

#[test]
fn the_words_are_plain() {
    let provider = V2cChargers::only([]);
    let info = provider.info();
    assert_eq!(info.id, "v2c_chargers");
    assert_eq!(info.name, "V2C");
    for words in [info.summary, looking()] {
        for text in [&words.en, &words.es] {
            assert!(!text.trim().is_empty());
            let lower = text.to_lowercase();
            for jargon in [
                "ip",
                "address",
                "dirección",
                "network",
                " red ",
                " id",
                "api",
                "token",
                "server",
                "servidor",
                "http",
                "port",
                "puerto",
                "wifi",
                "wi-fi",
            ] {
                assert!(!lower.contains(jargon), "{jargon:?} in {text:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The key, once chargers are chosen
// ---------------------------------------------------------------------------

use crate::tests::{CLOUD_KEY as RIGHT_KEY, CloudMock, assert_only_the_closed_list};

/// A flow at its list, with a pretend cloud for the key.
async fn at_the_list(
    chargers: &[&MockCharger],
    cloud: &CloudMock,
) -> (Box<dyn AccountFlow>, Vec<String>) {
    let mut flow = at(chargers)
        .with_cloud(&cloud.base())
        .begin(Vec::new())
        .await
        .unwrap();
    let step = settled(&mut flow).await;
    (flow, ids(&step))
}

fn the_key_step(step: &FlowStep) -> Option<AccountFailure> {
    let FlowStep::Ask {
        input, help, error, ..
    } = step
    else {
        panic!("expected the key's step, got {step:?}");
    };
    assert_eq!(input.kind, vesta_core::AccountInputKind::Secret);
    assert_eq!(
        input.skip,
        Some(text("Go on without it", "Seguir sin ella"))
    );
    assert_eq!(*help, key_help());
    *error
}

#[tokio::test]
async fn the_key_is_asked_for_and_can_be_left_out() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let cloud = CloudMock::start().await;
    let (mut flow, chosen) = at_the_list(&[&charger], &cloud).await;
    assert!(flow.more_to_ask(&chosen).await.unwrap());
    assert_eq!(the_key_step(&flow.step().await), None);
    // Asked again while asking: still asking.
    assert!(flow.more_to_ask(&chosen).await.unwrap());

    flow.skip().await.unwrap();
    assert!(!flow.more_to_ask(&chosen).await.unwrap());
    let entries = flow.finish(&chosen).await.unwrap();
    assert_eq!(entries[0].config.get("cloud_api_key"), None);
    assert!(cloud.calls().is_empty(), "nothing asked of the cloud");
    // Nothing left to skip.
    assert_eq!(flow.skip().await, Err(AccountFailure::Other));
}

#[tokio::test]
async fn a_key_is_checked_before_it_is_taken() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let other = MockCharger::start(with_id("DEF456")).await;
    let cloud = CloudMock::start().await;
    let (mut flow, chosen) = at_the_list(&[&charger, &other], &cloud).await;
    assert!(flow.more_to_ask(&chosen).await.unwrap());

    // Not a key at all: refused without asking the cloud.
    assert_eq!(
        flow.answer("SECRET has spaces").await,
        Err(AccountFailure::WrongAnswer)
    );
    assert!(cloud.calls().is_empty());
    // A key the cloud does not take; the daily limit; no answer.
    assert_eq!(
        flow.answer("SECRET-not-the-key").await,
        Err(AccountFailure::WrongAnswer)
    );
    assert_eq!(
        the_key_step(&flow.step().await),
        Some(AccountFailure::WrongAnswer)
    );
    cloud.set_status(429);
    assert_eq!(flow.answer(RIGHT_KEY).await, Err(AccountFailure::TryLater));
    cloud.set_status(503);
    assert_eq!(flow.answer(RIGHT_KEY).await, Err(AccountFailure::Offline));
    cloud.set_status(0);

    // The right key: one read per chosen charger, then taken.
    let before = cloud.calls().len();
    flow.answer(&format!("  {RIGHT_KEY} ")).await.unwrap();
    assert!(!flow.more_to_ask(&chosen).await.unwrap());
    let calls = cloud.calls().split_off(before);
    let asked: Vec<&str> = calls.iter().map(|call| call.query[0].1.as_str()).collect();
    assert_eq!(asked, ["ABC123", "DEF456"]);
    assert_only_the_closed_list(&calls, &[], RIGHT_KEY);
    // Every check, refused ones too, was that one read.
    assert!(
        cloud
            .calls()
            .iter()
            .all(|call| call.method == "GET" && call.path == "/device/reported")
    );
    let entries = flow.finish(&chosen).await.unwrap();
    assert_eq!(entries.len(), 2);
    for entry in &entries {
        assert_eq!(entry.config["cloud_api_key"], RIGHT_KEY);
        // An entry the driver builds, hours editable.
        let driver = V2cDriver::from_config(&entry.config, &DriverContext::in_memory()).unwrap();
        let charger = driver.describe().endpoints[0]
            .capabilities
            .ev_charger
            .clone()
            .unwrap();
        assert!(charger.features.charging_schedule.is_some());
    }
    // Nothing was written to the chargers.
    assert!(charger.writes().is_empty() && other.writes().is_empty());
}

#[tokio::test]
async fn no_key_is_asked_for_without_a_charger_to_add() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let cloud = CloudMock::start().await;
    let home = vec![home_charger(
        "garage",
        "Garage charger",
        &charger.host(),
        None,
    )];
    let mut flow = at(&[&charger])
        .with_cloud(&cloud.base())
        .begin(home)
        .await
        .unwrap();
    let step = settled(&mut flow).await;
    assert_eq!(
        listed(&step),
        owned(&[("Garage charger", FoundStatus::AlreadyAdded)])
    );
    assert!(!flow.more_to_ask(&ids(&step)).await.unwrap());
    assert!(flow.finish(&ids(&step)).await.unwrap().is_empty());
}
