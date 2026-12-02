//! VESTA domain model.
//!
//! Hardware is described as **Device → Endpoint → Capability** (see
//! `docs/architecture/capabilities.md`). Everything here is plain, serializable
//! data: capabilities, their static `features` and dynamic `state`, typed
//! commands, events, WebSocket messages, scenes and the versioned
//! config/dashboard schemas. Brands never appear in this crate; they live in
//! `crates/drivers/*`.
//!
//! Wire types derive [`ts_rs::TS`] and are exported to
//! `web/src/api/generated/` by `cargo test -p vesta-core`. [`HubConfig`] is
//! deliberately **not** exported: it holds driver config (hosts, keys,
//! passwords) that must never reach a client.

pub mod account;
pub mod activity;
pub mod bus;
pub mod capability;
pub mod command;
pub mod config;
pub mod dashboard;
pub mod device;
pub mod driver;
pub mod driver_state;
pub mod event;
pub mod home;
pub mod id;
pub mod invitation;
pub mod message;
pub mod pairing;
pub mod presentation;
pub mod room;
pub mod scene;
pub mod settings;
pub mod text;
pub mod units;

pub use async_trait::async_trait;
pub use jiff::Timestamp;

pub use account::{
    ACCOUNT_SESSION_IDLE_SECS, AccountAnswer, AccountChoice, AccountFailure, AccountFlow,
    AccountInput, AccountInputKind, AccountProvider, AccountProviderInfo, AccountProviders,
    AccountSession, AccountStep, FlowStep, FoundStatus, FoundThing, LocalizedText,
    MAX_ACCOUNT_ANSWER_CHARS, MAX_ACCOUNT_SESSIONS,
};
pub use activity::{
    ActivityChange, ActivityItem, ActivityKind, ActivityNotice, ActivityPage, ActivityThing,
    ActivityUpdate, ActivityWeight, SeenActivity,
};
pub use activity::{ActivityCharge, ActivityCleaning, ActivityNeed};
pub use bus::{BusEvent, BusRecv, EventBus, Subscription};
pub use capability::{
    BatteryCapability, BatteryState, CameraCapability, CameraFeatures, CameraState, Capabilities,
    CapabilityKind, CapabilityState, ChargingSchedule, ChargingScheduleFeatures, ChargingWindow,
    ColorCapability, ColorState, ColorTemperatureCapability, ColorTemperatureFeatures,
    ColorTemperatureState, ContactCapability, ContactState, CoverCapability, CoverFeatures,
    CoverKind, CoverMotion, CoverState, DoorbellCapability, EvChargeMode, EvChargerCapability,
    EvChargerFeatures, EvChargerState, EvChargerStatus, EvChargerWaitReason, FanCapability,
    FanDirection, FanFeatures, FanState, HumidityCapability, HumidityState, LevelCapability,
    LevelState, LockCapability, LockFeatures, LockState, LockStatus, MeterRole,
    OccupancyCapability, OccupancyState, OnOffCapability, OnOffFeatures, OnOffState,
    PowerMeterCapability, PowerMeterFeatures, PowerMeterState, RobotVacuumCapability,
    RobotVacuumFeatures, RobotVacuumState, RobotVacuumStatus, ScheduleError, ScheduleOrigin,
    ScheduleSource, TemperatureCapability, TemperatureState, TriggerCapability, Weekday,
};
pub use command::{
    CONFIRMED_BY_HEADER, ColorCommand, ColorTemperatureCommand, Command, CommandError,
    CommandRequest, CommandResult, Confirmation, CoverCommand, EvChargerCommand, FanCommand,
    LevelCommand, LockCommand, OnOffCommand, RejectReason, RobotVacuumCommand,
    SLOW_COMMAND_TIMEOUT, TriggerCommand,
};
pub use config::{
    CONFIG_SCHEMA_VERSION, ConfigError, DeviceConfig, EndpointOverride, Go2rtcSettings, HubConfig,
    HubSettings, NotificationsConfig, RoomConfig,
};
pub use dashboard::{
    DASHBOARD_SCHEMA_VERSION, Dashboard, DoorbellOverlay, EventRef, JsonObject, Kiosk,
    MAX_GRID_COLUMNS, MAX_PAGES, MAX_ROW_SPAN, MAX_TITLE_CHARS, MAX_WIDGET_TYPE_LEN,
    MAX_WIDGETS_PER_PAGE, Page, Theme, TouchScale, Widget,
};
pub use device::{Device, DeviceDescriptor, Endpoint, EndpointType};
pub use driver::{DeviceDriver, DriverContext, DriverError, EventSink};
pub use driver_state::{
    DriverState, InvalidStateKey, MAX_STATE_KEY_LEN, MemoryState, SecretInState, StateKey,
    check_no_secrets,
};
pub use event::{EndpointEvent, EventKind};
pub use home::{HomeInfo, HomeUpdate, MAX_HOME_NAME_CHARS, SetupState, typed_home_name};
pub use id::{DeviceId, EndpointId, IdError, RoomId, SceneId, Target};
pub use invitation::{
    Invitation, InvitationAlert, InvitationList, InvitationMade, InvitationNotice,
    InvitationReason, InvitationState, InviteRequest, Inviter, LetInRequest, LetInResult,
    MakeInvitation, Notice, NoticeList, NoticePhone, SeenNotices,
};
pub use message::{
    AvailabilityChange, ClientMessage, DashboardChanged, ServerMessage, Snapshot, StateChange,
};
pub use pairing::{
    AwayState, LinkError, LinkEvent, MAX_PAIRING_WINDOW_SECS, MAX_PHONE_NAME_CHARS, OpenPairing,
    PAIRING_SECRET_ROTATION_SECS, PairingAlert, PairingAlertKind, PairingGrant, PairingStatus,
    PairingTicket, PairingWindow, Phone, PhoneLink, PhoneList, PhoneRole, PhoneStream, PhoneUpdate,
    PhonesChanged, QrMatrix, RemovePhone, SetPin, StreamIo, UseAway, UseAwayChange,
    clean_phone_name, typed_phone_name,
};
pub use presentation::{DeviceUpdate, EndpointUpdate, MAX_DEVICE_NAME_CHARS, RoomChoice};
pub use room::{MAX_ROOM_NAME_CHARS, Room};
pub use scene::{
    CaptureScene, CapturedScene, MAX_SCENE_NAME_CHARS, MAX_SCENE_STEPS, MAX_SCENES,
    SCENES_SCHEMA_VERSION, Scene, SceneError, SceneFailure, SceneFileError, SceneResult, SceneStep,
    SceneUpdate, Scenes, typed_scene_name, valid_scene_icon, valid_scene_name,
};
pub use settings::{
    DeviceSetting, DeviceSettings, HouseholdSettings, MAX_SETTING_SECRET_CHARS, NewSetting,
    SettingChange, SettingRefusal, SettingValue, SettingsChange,
};
pub use text::{clean_name, typed_name};
pub use units::{Hue, InvalidTimeOfDay, OutOfRange, Percent, TimeOfDay};
