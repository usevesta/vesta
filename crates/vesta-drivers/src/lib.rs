//! Composition root for drivers.
//!
//! This is the **only** crate that maps a config `driver` key to a driver
//! crate. Each driver sits behind its own Cargo feature:
//!
//! | `driver` key | Feature | Crate |
//! |---|---|---|
//! | `sim` | `sim` (default) | `vesta-driver-sim` |
//! | `v2c` | `v2c` | `vesta-driver-v2c` (V2C Trydan EV chargers) |
//! | `tuya` | `tuya` | `vesta-driver-tuya` (Tuya devices, local protocol 3.3–3.5) |
//! | `shelly` | `shelly` | `vesta-driver-shelly` (Shelly devices, Gen2 and later: relays, plugs, dimmers, covers, energy meters; local RPC API) |
//!
//! The Hub asks a [`Registry`] to build one driver per configured device and
//! never learns which crate it came from. Each factory gets the device's
//! driver config and a [`DriverContext`] (e.g. the device's own durable
//! state).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use vesta_core::{
    AccountFailure, AccountFlow, AccountProvider, AccountProviderInfo, DeviceConfig, DeviceDriver,
    DeviceId, DriverContext, DriverError,
};

/// The built-in simulated home (`config.json` + `dashboard.json`), for
/// `vesta-hubd --dev` and for the app before a home is set up.
#[cfg(feature = "sim")]
pub use vesta_driver_sim::demo;

/// Bringing Tuya devices in from tinytuya's device list
/// (`vesta-hubd tuya-import`), and reading one device's status.
#[cfg(feature = "tuya")]
pub mod tuya {
    pub use vesta_driver_tuya::import::*;
    pub use vesta_driver_tuya::{Discovery, Status, TuyaConfig, Version, read_status};
}

/// The apps a household can bring things in from in this build ("connect an
/// app"), one per driver feature that has one. The Hub only ever sees them
/// as `Arc<dyn AccountProvider>`; an empty list means there is nothing to
/// offer.
///
/// | App | Feature | Offered when |
/// |---|---|---|
/// | Smart Life / Tuya Smart | `tuya` | the environment holds a registration: `VESTA_TUYA_CLIENT_ID` and `VESTA_TUYA_SCHEMA` (`vesta_driver_tuya::account`) |
/// | Shelly (found on the home network, no sign-in) | `shelly` | always (`vesta_driver_shelly::ShellyDevices`) |
pub fn account_providers() -> Vec<Arc<dyn AccountProvider>> {
    #[allow(unused_mut)]
    let mut providers: Vec<Arc<dyn AccountProvider>> = Vec::new();
    // Nothing to register with: the devices are found on the home network.
    #[cfg(feature = "shelly")]
    providers.push(own_devices_only(
        vesta_driver_shelly::DRIVER,
        Arc::new(vesta_driver_shelly::ShellyDevices::on_the_home_network()),
    ));
    // `None` without a registration: the app is then simply not offered.
    #[cfg(feature = "tuya")]
    providers.extend(
        vesta_driver_tuya::account::provider_from_env()
            .map(|app| own_devices_only(vesta_driver_tuya::import::DRIVER, app)),
    );
    providers
}

/// Wraps an app so that a sign-in only ever sees the devices of its own
/// driver. The Hub hands [`AccountProvider::begin`] the whole home (so a
/// flow can tell what is already added), and every entry carries its
/// driver's secrets: one driver has no business reading another's. This
/// crate is the only place that knows which driver an app belongs to.
#[cfg_attr(
    not(any(feature = "sim", feature = "tuya", feature = "shelly")),
    allow(dead_code)
)]
fn own_devices_only(
    driver: &'static str,
    app: Arc<dyn AccountProvider>,
) -> Arc<dyn AccountProvider> {
    Arc::new(OwnDevicesOnly { driver, app })
}

struct OwnDevicesOnly {
    driver: &'static str,
    app: Arc<dyn AccountProvider>,
}

#[vesta_core::async_trait]
impl AccountProvider for OwnDevicesOnly {
    fn info(&self) -> AccountProviderInfo {
        self.app.info()
    }

    async fn begin(
        &self,
        mut existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        existing.retain(|device| device.driver == self.driver);
        self.app.begin(existing).await
    }
}

/// A made-up app with made-up devices, for the development loop and tests
/// (`vesta-hubd --dev`). Never offered by a real hub.
#[cfg(feature = "sim")]
pub fn demo_account_providers() -> Vec<Arc<dyn AccountProvider>> {
    vec![own_devices_only(
        "sim",
        Arc::new(vesta_driver_sim::DemoApp::new()),
    )]
}

/// The made-up app itself, for tests that need other waits.
#[cfg(feature = "sim")]
pub use vesta_driver_sim::DemoApp;

/// Builds a driver from a device's driver-specific `config` object and
/// what the Hub hands it for that device.
pub type DriverFactory = dyn Fn(&serde_json::Value, &DriverContext) -> Result<Arc<dyn DeviceDriver>, DriverError>
    + Send
    + Sync;

/// Why a device's driver could not be built. Hub-side only: these messages
/// name driver keys and must never reach a client.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("device `{device}` uses unknown driver `{driver}`")]
    UnknownDriver { device: DeviceId, driver: String },
    #[error("device `{device}`: {source}")]
    Driver {
        device: DeviceId,
        #[source]
        source: DriverError,
    },
}

/// Driver keys and the factories behind them. Cheap to clone (the Hub keeps
/// one to build devices that are added while it runs).
#[derive(Clone)]
pub struct Registry {
    factories: BTreeMap<String, Arc<DriverFactory>>,
}

impl Registry {
    /// A registry without any driver.
    pub fn empty() -> Self {
        Self {
            factories: BTreeMap::new(),
        }
    }

    /// Every driver compiled into this build.
    pub fn builtin() -> Self {
        #[allow(unused_mut)]
        let mut registry = Self::empty();
        #[cfg(feature = "sim")]
        registry.register("sim", |config, context| {
            Ok(
                Arc::new(vesta_driver_sim::SimDriver::from_config(config, context)?)
                    as Arc<dyn DeviceDriver>,
            )
        });
        #[cfg(feature = "v2c")]
        registry.register("v2c", |config, context| {
            Ok(
                Arc::new(vesta_driver_v2c::V2cDriver::from_config(config, context)?)
                    as Arc<dyn DeviceDriver>,
            )
        });
        #[cfg(feature = "tuya")]
        registry.register(vesta_driver_tuya::import::DRIVER, |config, _context| {
            Ok(
                Arc::new(vesta_driver_tuya::TuyaDriver::from_config(config)?)
                    as Arc<dyn DeviceDriver>,
            )
        });
        #[cfg(feature = "shelly")]
        registry.register(vesta_driver_shelly::DRIVER, |config, context| {
            Ok(Arc::new(vesta_driver_shelly::ShellyDriver::from_config(
                config, context,
            )?) as Arc<dyn DeviceDriver>)
        });
        registry
    }

    /// Adds (or replaces) the factory for `driver`.
    pub fn register<F>(&mut self, driver: impl Into<String>, factory: F) -> &mut Self
    where
        F: Fn(&serde_json::Value, &DriverContext) -> Result<Arc<dyn DeviceDriver>, DriverError>
            + Send
            + Sync
            + 'static,
    {
        self.factories.insert(driver.into(), Arc::new(factory));
        self
    }

    pub fn contains(&self, driver: &str) -> bool {
        self.factories.contains_key(driver)
    }

    /// Registered driver keys, sorted.
    pub fn drivers(&self) -> impl Iterator<Item = &str> {
        self.factories.keys().map(String::as_str)
    }

    /// Builds the driver for one configured device, with what the Hub
    /// hands it (`context`).
    pub fn build(
        &self,
        device: &DeviceConfig,
        context: &DriverContext,
    ) -> Result<Arc<dyn DeviceDriver>, BuildError> {
        let factory =
            self.factories
                .get(&device.driver)
                .ok_or_else(|| BuildError::UnknownDriver {
                    device: device.id.clone(),
                    driver: device.driver.clone(),
                })?;
        factory(&device.config, context).map_err(|source| BuildError::Driver {
            device: device.id.clone(),
            source,
        })
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("drivers", &self.factories.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vesta_core::{Command, DeviceDescriptor, EndpointId, EventSink, OnOffCommand, async_trait};

    use super::*;

    fn ctx() -> DriverContext {
        DriverContext::in_memory()
    }

    fn device(driver: &str, config: serde_json::Value) -> DeviceConfig {
        serde_json::from_value(json!({
            "id": "test_device",
            "name": "Test",
            "driver": driver,
            "config": config,
        }))
        .unwrap()
    }

    #[test]
    fn unknown_driver_is_a_typed_error() {
        let err = Registry::builtin()
            .build(&device("does_not_exist", json!({})), &ctx())
            .err()
            .unwrap();
        match err {
            BuildError::UnknownDriver { device, driver } => {
                assert_eq!(device, "test_device");
                assert_eq!(driver, "does_not_exist");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            Registry::empty()
                .build(&device("sim", json!({ "model": "light" })), &ctx())
                .is_err()
        );
    }

    #[cfg(feature = "sim")]
    #[test]
    fn builds_the_simulator() {
        let registry = Registry::builtin();
        assert!(registry.contains("sim"));
        let drivers: Vec<&str> = registry.drivers().collect();
        assert!(drivers.contains(&"sim"));
        assert!(drivers.is_sorted(), "{drivers:?}");

        let driver = registry
            .build(&device("sim", json!({ "model": "ceiling_fan" })), &ctx())
            .unwrap();
        assert_eq!(driver.describe().endpoints.len(), 2);
    }

    #[cfg(feature = "v2c")]
    #[test]
    fn builds_the_v2c_charger() {
        let registry = Registry::builtin();
        assert!(registry.contains("v2c"));
        let driver = registry
            .build(
                &device("v2c", json!({ "host": "192.0.2.10", "read_only": true })),
                &ctx(),
            )
            .unwrap();
        let endpoints = driver.describe().endpoints;
        assert_eq!(endpoints.len(), 3);
        assert_eq!(
            endpoints[0].endpoint_type,
            vesta_core::EndpointType::EvCharger
        );
        assert!(matches!(
            registry.build(
                &device("v2c", json!({ "host": "http://192.0.2.10/" })),
                &ctx()
            ),
            Err(BuildError::Driver {
                source: DriverError::InvalidConfig(_),
                ..
            })
        ));
    }

    #[cfg(feature = "tuya")]
    #[test]
    fn builds_a_tuya_device() {
        let registry = Registry::builtin();
        assert!(registry.contains("tuya"));
        let driver = registry
            .build(
                &device(
                    "tuya",
                    json!({
                        "device_id": "bf00000000000000000000",
                        "local_key": "0123456789abcdef",
                        "protocol_version": "3.5",
                        "category": "cz",
                        "mapping": { "1": { "code": "switch_1", "type": "Boolean" } },
                        "read_only": true
                    }),
                ),
                &ctx(),
            )
            .unwrap();
        let endpoints = driver.describe().endpoints;
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].endpoint_type, vesta_core::EndpointType::Outlet);
        let Err(BuildError::Driver {
            source: DriverError::InvalidConfig(message),
            ..
        }) = registry.build(
            &device(
                "tuya",
                json!({ "device_id": "bf00000000000000000000", "local_key": "short",
                    "protocol_version": "3.5", "category": "cz" }),
            ),
            &ctx(),
        )
        else {
            panic!("a bad key must be refused");
        };
        assert!(!message.contains("short"), "{message}");
    }

    #[cfg(feature = "shelly")]
    #[test]
    fn builds_a_shelly_device() {
        let registry = Registry::builtin();
        assert!(registry.contains("shelly"));
        let driver = registry
            .build(
                &device(
                    "shelly",
                    json!({
                        "host": "192.0.2.21",
                        "device_id": "shellypro4pm-000000000001",
                        "components": [
                            { "type": "switch", "id": 0, "power": true },
                            { "type": "switch", "id": 1, "power": true }
                        ]
                    }),
                ),
                &ctx(),
            )
            .unwrap();
        let endpoints = driver.describe().endpoints;
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[1].id, "switch_1");
        let Err(BuildError::Driver {
            source: DriverError::InvalidConfig(message),
            ..
        }) = registry.build(
            &device(
                "shelly",
                json!({ "host": "192.0.2.21", "password": "SECRET",
                        "components": [{ "type": "lamp", "id": 0 }] }),
            ),
            &ctx(),
        )
        else {
            panic!("an unknown part must be refused");
        };
        assert!(!message.contains("SECRET"), "{message}");
    }

    /// Finding Shelly devices needs no registration: offered whenever the
    /// driver is built in (and the Hub saves what is added).
    #[cfg(feature = "shelly")]
    #[test]
    fn the_shelly_devices_are_offered() {
        let offered: Vec<String> = account_providers()
            .iter()
            .map(|provider| provider.info().id)
            .collect();
        assert!(
            offered.contains(&"shelly_devices".to_owned()),
            "{offered:?}"
        );
    }

    /// An app that only records which devices a sign-in was shown.
    struct Recorder(std::sync::Mutex<Vec<String>>);

    #[vesta_core::async_trait]
    impl AccountProvider for Recorder {
        fn info(&self) -> AccountProviderInfo {
            AccountProviderInfo {
                id: "recorder".to_owned(),
                name: "Recorder".to_owned(),
                summary: vesta_core::LocalizedText::new("Test", "Prueba"),
            }
        }

        async fn begin(
            &self,
            existing: Vec<DeviceConfig>,
        ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
            *self.0.lock().unwrap() = existing
                .iter()
                .map(|device| device.driver.clone())
                .collect();
            Err(AccountFailure::Other)
        }
    }

    #[tokio::test]
    async fn a_sign_in_only_sees_its_own_drivers_devices() {
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let app = own_devices_only("mine", recorder.clone());
        assert_eq!(app.info().id, "recorder");

        let home = vec![
            device("mine", json!({ "secret": "a" })),
            device("other", json!({ "secret": "b" })),
            device("mine", json!({ "secret": "c" })),
            device("another", json!({ "secret": "d" })),
        ];
        assert!(app.begin(home).await.is_err());
        assert_eq!(*recorder.0.lock().unwrap(), ["mine", "mine"]);
    }

    #[cfg(feature = "sim")]
    #[test]
    fn the_demo_app_is_separate_from_the_real_ones() {
        let demo = demo_account_providers();
        assert_eq!(demo.len(), 1);
        assert_eq!(demo[0].info().id, DemoApp::ID);
        assert!(
            account_providers()
                .iter()
                .all(|provider| provider.info().id != DemoApp::ID),
            "a real hub never offers the made-up app"
        );
    }

    /// Only reads the environment: it belongs to the whole process and
    /// tests run in parallel, so nothing here sets or clears a variable.
    #[cfg(feature = "tuya")]
    #[test]
    fn the_tuya_apps_are_offered_only_with_a_registration() {
        use vesta_driver_tuya::account::{ENV_CLIENT_ID, ENV_SCHEMA, provider_from_env};

        let offered = account_providers()
            .iter()
            .any(|provider| provider.info().id == "smart_life");
        let registered =
            std::env::var_os(ENV_CLIENT_ID).is_some() && std::env::var_os(ENV_SCHEMA).is_some();
        if !registered {
            assert!(!offered, "offered without a registration");
            assert!(
                account_providers()
                    .iter()
                    .all(|provider| provider.info().id != "smart_life")
            );
        }
        assert_eq!(offered, provider_from_env().is_some());
    }

    #[test]
    fn a_registry_can_be_cloned() {
        let mut registry = Registry::empty();
        registry.register("nothing", |_, _| {
            Ok(Arc::new(Nothing) as Arc<dyn DeviceDriver>)
        });
        let copy = registry.clone();
        assert!(copy.contains("nothing"));
        assert!(copy.build(&device("nothing", json!({})), &ctx()).is_ok());
    }

    #[cfg(feature = "sim")]
    #[test]
    fn invalid_driver_config_is_a_typed_error() {
        let err = Registry::builtin()
            .build(&device("sim", json!({ "model": "toaster" })), &ctx())
            .err()
            .unwrap();
        assert!(matches!(
            err,
            BuildError::Driver {
                source: DriverError::InvalidConfig(_),
                ..
            }
        ));
    }

    struct Nothing;

    #[async_trait]
    impl DeviceDriver for Nothing {
        fn describe(&self) -> DeviceDescriptor {
            DeviceDescriptor::default()
        }
        async fn execute(&self, _: &EndpointId, _: Command) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }
        async fn run(&self, _: EventSink) -> Result<(), DriverError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn custom_factories_can_be_registered() {
        let mut registry = Registry::empty();
        registry.register("nothing", |_, _| {
            Ok(Arc::new(Nothing) as Arc<dyn DeviceDriver>)
        });
        let driver = registry
            .build(&device("nothing", json!({})), &ctx())
            .unwrap();
        assert!(matches!(
            driver
                .execute(&EndpointId::main(), Command::OnOff(OnOffCommand::On))
                .await,
            Err(DriverError::Unsupported)
        ));
    }
}
