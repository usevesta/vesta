//! The charger's settings from the screen, against the mocked charger and
//! the mocked cloud on loopback.

use serde_json::json;

use super::*;
use crate::tests::{
    CLOUD_KEY as RIGHT_KEY, CloudMock, Mock, assert_only_the_closed_list, dead_host,
};

fn change(key: &str, to: NewSetting) -> SettingChange {
    SettingChange {
        key: key.to_owned(),
        to,
    }
}

fn secret(value: &str) -> NewSetting {
    NewSetting::Secret {
        value: value.to_owned(),
    }
}

fn values(settings: &[DeviceSetting]) -> Vec<(&str, SettingValue)> {
    settings
        .iter()
        .map(|setting| (setting.key.as_str(), setting.value))
        .collect()
}

const KEY_SETTING: SettingValue = SettingValue::Secret {
    set: false,
    max_chars: 512,
};

#[test]
fn what_the_household_may_set() {
    let v2c = V2cSettings::new();
    let plain = json!({ "host": "192.0.2.10" });
    assert_eq!(
        values(&v2c.settings(&plain)),
        [
            ("solar", SettingValue::Switch { on: false }),
            ("battery", SettingValue::Switch { on: false }),
            ("cloud_key", KEY_SETTING),
        ]
    );
    let full = json!({
        "host": "192.0.2.10", "meters": { "solar": true, "battery": true },
        "cloud_api_key": "SECRET-value-1",
    });
    let settings = v2c.settings(&full);
    assert_eq!(
        values(&settings),
        [
            ("solar", SettingValue::Switch { on: true }),
            ("battery", SettingValue::Switch { on: true }),
            (
                "cloud_key",
                SettingValue::Secret {
                    set: true,
                    max_chars: 512
                }
            ),
        ]
    );
    // Only whether a key is set: never the key.
    let shown = serde_json::to_string(&settings).unwrap();
    assert!(!shown.contains("SECRET"), "{shown}");
    // Monitoring only: no hours to change, so no key.
    let watched = json!({ "host": "192.0.2.10", "read_only": true });
    assert_eq!(
        values(&v2c.settings(&watched))
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>(),
        ["solar", "battery"]
    );
    // An entry the driver cannot read offers nothing.
    assert!(v2c.settings(&json!({ "host": "" })).is_empty());
    // Every word in both languages.
    for setting in v2c.settings(&plain) {
        for text in std::iter::once(&setting.label).chain(&setting.help) {
            assert!(!text.en.trim().is_empty() && !text.es.trim().is_empty());
            // A website's own label is quoted as it is; VESTA's own words
            // never say "token".
            for words in [&text.en, &text.es] {
                let own = words.replace("“Get token”", "").replace("«Get token»", "");
                assert!(!own.to_lowercase().contains("token"), "{words}");
            }
        }
    }
}

#[test]
fn changes_keep_everything_else() {
    let v2c = V2cSettings::new();
    let config = json!({
        "host": "192.0.2.10", "charger_id": "ABC123", "poll_interval_ms": 5000,
        "meters": { "grid": false },
    });
    let next = v2c
        .apply(
            &config,
            &[
                change("solar", NewSetting::Switch { on: true }),
                change("cloud_key", secret("  k3y-from-the-website  ")),
            ],
        )
        .unwrap();
    assert_eq!(
        next,
        json!({
            "host": "192.0.2.10", "charger_id": "ABC123", "poll_interval_ms": 5000,
            "meters": { "grid": false, "solar": true },
            "cloud_api_key": "k3y-from-the-website",
        })
    );
    // Taken out again; the battery switched on.
    let after = v2c
        .apply(
            &next,
            &[
                change("cloud_key", NewSetting::Clear),
                change("battery", NewSetting::Switch { on: true }),
            ],
        )
        .unwrap();
    assert_eq!(after.get("cloud_api_key"), None);
    assert_eq!(
        after["meters"],
        json!({ "grid": false, "solar": true, "battery": true })
    );
}

#[test]
fn what_is_refused_and_never_quoted() {
    let v2c = V2cSettings::new();
    let config = json!({ "host": "192.0.2.10" });
    for (changes, refusal) in [
        (
            vec![change("cloud_key", secret("SECRET with a space"))],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("cloud_key", secret("   "))],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("cloud_key", secret(&"S".repeat(513)))],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("cloud_key", secret("SECRET\u{7}bell"))],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("cloud_key", NewSetting::Switch { on: true })],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("solar", secret("SECRET"))],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("solar", NewSetting::Clear)],
            SettingRefusal::Invalid,
        ),
        (
            vec![change("host", secret("SECRET"))],
            SettingRefusal::UnknownSetting,
        ),
        (
            vec![change("contracted_power", NewSetting::Switch { on: true })],
            SettingRefusal::UnknownSetting,
        ),
    ] {
        let refused = v2c.apply(&config, &changes).unwrap_err();
        assert_eq!(refused, refusal, "{changes:?}");
        let shown = format!("{refused} {refused:?} {changes:?}");
        assert!(!shown.contains("SECRET"), "{shown}");
    }
    // Monitoring only: the key is not a setting there.
    let watched = json!({ "host": "192.0.2.10", "read_only": true });
    assert_eq!(
        v2c.apply(&watched, &[change("cloud_key", secret("k3y"))]),
        Err(SettingRefusal::UnknownSetting)
    );
}

#[tokio::test]
async fn a_new_key_is_checked_with_one_read() {
    let cloud = CloudMock::start().await;
    let v2c = V2cSettings::with_cloud(&cloud.base());
    let before = json!({ "host": "192.0.2.10", "charger_id": "ABC123" });
    let with = |key: &str| {
        v2c.apply(&before, &[change("cloud_key", secret(key))])
            .unwrap()
    };

    // The right key: taken, after one read for this charger.
    let after = v2c.check(&before, with(RIGHT_KEY)).await.unwrap();
    assert_eq!(after, with(RIGHT_KEY));
    let calls = cloud.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].path, "/device/reported");
    assert_eq!(
        calls[0].query,
        [("deviceId".to_owned(), "ABC123".to_owned())]
    );
    assert_only_the_closed_list(&calls, &[], RIGHT_KEY);

    // A wrong one: not accepted.
    assert_eq!(
        v2c.check(&before, with("not-the-key")).await,
        Err(SettingRefusal::NotAccepted)
    );
    // Not this charger with it, the daily limit, the cloud in trouble.
    for (status, refusal) in [
        (400, SettingRefusal::NotAccepted),
        (403, SettingRefusal::NotAccepted),
        (429, SettingRefusal::TryLater),
        (500, SettingRefusal::Offline),
        (503, SettingRefusal::Offline),
    ] {
        cloud.set_status(status);
        assert_eq!(
            v2c.check(&before, with(RIGHT_KEY)).await,
            Err(refusal),
            "{status}"
        );
    }
    cloud.set_status(0);
    // No internet.
    let offline = V2cSettings::with_cloud(&format!("http://{}/kong", dead_host().await));
    assert_eq!(
        offline.check(&before, with(RIGHT_KEY)).await,
        Err(SettingRefusal::Offline)
    );

    // Nothing new to check: no call at all.
    let calls = cloud.calls().len();
    let kept = with(RIGHT_KEY);
    assert_eq!(v2c.check(&kept, kept.clone()).await.unwrap(), kept);
    let cleared = v2c
        .apply(&kept, &[change("cloud_key", NewSetting::Clear)])
        .unwrap();
    assert_eq!(v2c.check(&kept, cleared.clone()).await.unwrap(), cleared);
    let solar = v2c
        .apply(&before, &[change("solar", NewSetting::Switch { on: true })])
        .unwrap();
    assert!(v2c.check(&before, solar).await.is_ok());
    assert_eq!(cloud.calls().len(), calls);
}

#[tokio::test]
async fn an_entry_without_its_id_learns_it_from_the_charger() {
    let charger = Mock::start(Mock::sample()).await;
    let cloud = CloudMock::start().await;
    let v2c = V2cSettings::with_cloud(&cloud.base());
    let before = json!({ "host": charger.host() });
    let after = v2c
        .apply(&before, &[change("cloud_key", secret(RIGHT_KEY))])
        .unwrap();
    let checked = v2c.check(&before, after).await.unwrap();
    assert_eq!(checked["charger_id"], "ABC123");
    assert_eq!(cloud.calls()[0].query[0].1, "ABC123");
    // The charger was only read.
    assert_eq!(charger.requests(), ["GET /RealTimeData"]);

    // A charger that does not answer: the key cannot be checked.
    let gone = json!({ "host": dead_host().await });
    let after = v2c
        .apply(&gone, &[change("cloud_key", secret(RIGHT_KEY))])
        .unwrap();
    assert_eq!(v2c.check(&gone, after).await, Err(SettingRefusal::Offline));
}
