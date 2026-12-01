//! A supervised check of a charger's charging hours against V2C's cloud:
//! the live test the cloud part of this driver never had (`README.md`, "The
//! live check"). It runs as `vesta-hubd v2c-hours`, by the person who owns
//! the charger's V2C account, with V2C's app or website next to them.
//!
//! - **Reading** (the default): one local read and one cloud read. Says, in
//!   plain sentences, whether the cloud took the key, whether it knows the
//!   charger by the ID the charger reports, how its answer was shaped,
//!   which of the fields the driver relies on are there, the two timers as
//!   the driver understands them, whether the charger's schedule is on, and
//!   how many calls are left today. Changes nothing.
//! - **The shape** (`save_shape`): the cloud's answer with every value
//!   replaced by its type, names kept, for a fixture ([`shape`]).
//! - **Watching**: the cloud read again, a bounded number of times and never
//!   more often than every 10 s, to see how quickly hours changed in V2C's
//!   app reach the cloud's copy ([`watch`]).
//! - **The write experiment**: how the cloud numbers the timers, and how
//!   long after an accepted write its copy shows it. With timers set, one is
//!   moved by a minute and put back; with none set, one is stored that only
//!   the person can clear, and only while the charger's schedule is off
//!   ([`experiment`]).
//!
//! It sends exactly what the driver may send: the cloud requests of
//! [`CloudRequest`] (the timer write, `/device/reported`) and the local
//! read (`GET /RealTimeData`). Never a local write: the charger's schedule
//! switch is never touched. The key comes from the hub's config file only.
//! Nothing it says or saves holds the key, the charger's ID, its address,
//! the network's name, or any value of the cloud's answer but the timers'
//! hours and days; everything it says goes through [`Out`], which also hides
//! those should one ever slip into a sentence.

mod experiment;
mod shape;
#[cfg(test)]
mod tests;
mod watch;
mod words;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Notify;
use tokio::time::Instant;
use vesta_core::{DriverError, async_trait};

use crate::DRIVER;
use crate::api::Reading;
use crate::cloud::{
    self, CLOUD_BASE, Cloud, CloudRequest, NoObject, Outer, Reply, ReportedTimer, TIMER_FIELDS,
    TIMER_IDS, Unanswered, Wrapping,
};
use crate::config::{Address, V2cConfig};
use crate::http::Http;
use crate::settings::{SITE_API_MENU, SITE_KEY_BUTTON_EN, SITE_USER_MENU_EN};

pub use experiment::Numbering;

/// Shortest time between two reads of the watch.
pub const MIN_WATCH_EVERY_S: u64 = 10;
/// Longest time between two reads of the watch.
pub const MAX_WATCH_EVERY_S: u64 = 600;
/// Most reads one watch may spend (of the 1000 a day).
pub const MAX_WATCH_TIMES: u32 = 120;
/// How long the experiment reads the cloud's copy after each write, by
/// default, and at most.
pub const DEFAULT_WAIT_S: u64 = 120;
pub const MIN_WAIT_S: u64 = 10;
pub const MAX_WAIT_S: u64 = 600;
/// Calls the cloud allows per day (V2C's documentation).
const CALLS_PER_DAY: u64 = 1000;

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// One local read and one cloud read. Changes nothing.
    Read,
    /// The reading, then the cloud's copy read again and again.
    Watch(WatchPlan),
    /// The reading, then the write experiment (after a typed confirmation).
    WriteExperiment(ExperimentPlan),
}

/// How often and how many times the watch reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchPlan {
    every_s: u64,
    times: u32,
}

impl WatchPlan {
    /// A read every `every_s` seconds (10 to 600), `times` times (1 to 120).
    pub fn new(every_s: u64, times: u32) -> Result<Self, String> {
        if !(MIN_WATCH_EVERY_S..=MAX_WATCH_EVERY_S).contains(&every_s) {
            return Err(format!(
                "the watch reads every {MIN_WATCH_EVERY_S} to {MAX_WATCH_EVERY_S} seconds, never \
                 more often (it was asked for every {every_s} s)"
            ));
        }
        if !(1..=MAX_WATCH_TIMES).contains(&times) {
            return Err(format!(
                "the watch reads 1 to {MAX_WATCH_TIMES} times (it was asked for {times})"
            ));
        }
        Ok(Self { every_s, times })
    }

    pub fn every_s(self) -> u64 {
        self.every_s
    }

    pub fn times(self) -> u32 {
        self.times
    }
}

/// How long the experiment reads after each write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExperimentPlan {
    wait_s: u64,
}

impl ExperimentPlan {
    /// Reads after each write for up to `wait_s` seconds (10 to 600).
    pub fn new(wait_s: u64) -> Result<Self, String> {
        if !(MIN_WAIT_S..=MAX_WAIT_S).contains(&wait_s) {
            return Err(format!(
                "the experiment reads after each write for {MIN_WAIT_S} to {MAX_WAIT_S} s (it was \
                 asked for {wait_s} s)"
            ));
        }
        Ok(Self { wait_s })
    }

    pub fn wait_s(self) -> u64 {
        self.wait_s
    }
}

/// What the person asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// Save the shape of the cloud's answer to this new file.
    pub save_shape: Option<PathBuf>,
}

/// Where the tool talks to the person.
#[async_trait]
pub trait Console: Send {
    /// Shows a line to the person.
    fn say(&mut self, line: &str);
    /// Asks the person and waits for their answer; `None` when there is
    /// none (end of input).
    async fn ask(&mut self, question: &str) -> Option<String>;
}

/// The person's Ctrl-C: asks the tool to stop at the next step. A request
/// already sent is always finished first (each has a time limit), so a
/// write is never cut in half and the tool can say where things stand.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<StopInner>);

#[derive(Debug, Default)]
struct StopInner {
    pressed: AtomicBool,
    notify: Notify,
}

impl Stop {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn press(&self) {
        self.0.pressed.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_pressed(&self) -> bool {
        self.0.pressed.load(Ordering::SeqCst)
    }

    /// Returns once stop was pressed.
    pub async fn pressed(&self) {
        loop {
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_pressed() {
                return;
            }
            notified.await;
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Did what was asked, and nothing is left changed.
    Done,
    /// Stopped before the end (a refusal, no answer, nothing to do, the
    /// person's Ctrl-C or "no"), with nothing left changed.
    Stopped,
    /// Something is, or may be, left changed on the charger: the tool said
    /// what, and how to put it right in V2C's app or website.
    PutRightByHand,
}

/// What a run did and found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub outcome: Outcome,
    /// `GET /device/reported` requests sent.
    pub cloud_reads: u32,
    /// `POST /device/timer` requests sent.
    pub cloud_writes: u32,
    /// How the cloud numbers the timers, when the experiment found out.
    pub numbering: Option<Numbering>,
}

/// Runs the check against V2C's cloud, for the `v2c` charger `device` (or
/// the only one) in the hub config `config_text`.
pub async fn run(
    config_text: &str,
    device: Option<&str>,
    options: &Options,
    console: &mut dyn Console,
    stop: Stop,
) -> Report {
    run_with(
        config_text,
        device,
        options,
        console,
        stop,
        CLOUD_BASE,
        Timing::REAL,
    )
    .await
}

/// How the tool paces itself. Tests make a "second" much shorter.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// One second.
    pub second: Duration,
    /// Each cloud request (as the driver).
    pub cloud_timeout: Duration,
    /// What it waits with and measures time by.
    pub clock: Clock,
}

impl Timing {
    pub(crate) const REAL: Self = Self {
        second: Duration::from_secs(1),
        cloud_timeout: Duration::from_secs(5),
        clock: Clock::Tokio,
    };

    pub(crate) fn seconds(self, seconds: u64) -> Duration {
        self.second
            .saturating_mul(u32::try_from(seconds).unwrap_or(u32::MAX))
    }
}

/// The clock the tool waits with and measures time by: tokio's; in tests
/// also one that moves only when the tool waits ([`TestClock`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Clock {
    Tokio,
    #[cfg(test)]
    Test(&'static TestClock),
}

impl Clock {
    pub(crate) fn now(self) -> Instant {
        match self {
            Self::Tokio => Instant::now(),
            #[cfg(test)]
            Self::Test(clock) => clock.now(),
        }
    }

    /// Time since `since`.
    pub(crate) fn since(self, since: Instant) -> Duration {
        self.now().saturating_duration_since(since)
    }

    async fn sleep_until(self, until: Instant) {
        match self {
            Self::Tokio => tokio::time::sleep_until(until).await,
            #[cfg(test)]
            Self::Test(clock) => {
                clock.advance_to(until);
                tokio::task::yield_now().await;
            }
        }
    }
}

/// A clock for tests that moves only when the tool waits, straight to the
/// end of the wait, and never while a request is on its way: what the tool
/// measures (when a read happened, how long after a write) no longer
/// depends on how long the machine takes to answer or to wake it. A mock
/// that shares it (`CloudState::clock`) lags by the same time. Not tokio's
/// paused time: that also moves while the tool waits for an answer from a
/// mock on loopback, to the next timer due, a request's timeout included.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestClock {
    start: Instant,
    gone: std::sync::Mutex<Duration>,
}

#[cfg(test)]
impl TestClock {
    /// One for a whole test (it lives as long as the test binary).
    pub(crate) fn new() -> &'static Self {
        Box::leak(Box::new(Self {
            start: Instant::now(),
            gone: std::sync::Mutex::default(),
        }))
    }

    pub(crate) fn now(&self) -> Instant {
        self.start
            + *self
                .gone
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn advance_to(&self, until: Instant) {
        let mut gone = self
            .gone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *gone = (*gone).max(until.saturating_duration_since(self.start));
    }
}

pub(crate) async fn run_with(
    config_text: &str,
    device: Option<&str>,
    options: &Options,
    console: &mut dyn Console,
    stop: Stop,
    cloud_base: &str,
    timing: Timing,
) -> Report {
    let mut out = Out::new(console, stop.clone());
    let mut report = Report {
        outcome: Outcome::Stopped,
        cloud_reads: 0,
        cloud_writes: 0,
        numbering: None,
    };
    let charger = match find_charger(config_text, device, &mut out) {
        Ok(charger) => charger,
        Err(why) => {
            out.say(why);
            return report;
        }
    };
    let (address, cloud) = match connect(&charger.config, cloud_base, timing) {
        Ok(found) => found,
        Err(why) => {
            out.say(why);
            return report;
        }
    };
    out.hide(&address.host);
    out.hide(&address.to_string());
    let http = match Http::new(charger.config.request_timeout()) {
        Ok(http) => http,
        Err(_) => {
            out.say("Could not set up the connection to the charger.");
            return report;
        }
    };
    let mut session = Session {
        out,
        http,
        address,
        cloud,
        device_id: String::new(),
        timing,
        stop,
        calls_left: None,
        calls_per_day: None,
        reads: 0,
        writes: 0,
        found: Vec::new(),
    };
    session
        .out
        .say(format!("The charger `{}` in the config.", charger.device));
    let outcome = match session.reading(&charger, options).await {
        Ok(start) => match &options.mode {
            Mode::Read => {
                session.out.say("");
                session
                    .out
                    .say("Nothing was changed. Hold these hours next to V2C's app: do they agree?");
                Outcome::Done
            }
            Mode::Watch(plan) => session.watch(*plan, &start).await,
            Mode::WriteExperiment(plan) => {
                let (outcome, numbering) = session
                    .experiment(*plan, &start, charger.config.read_only)
                    .await;
                report.numbering = numbering;
                outcome
            }
        },
        Err(()) => Outcome::Stopped,
    };
    report.outcome = outcome;
    report.cloud_reads = session.reads;
    report.cloud_writes = session.writes;
    report
}

/// The charger to check: a `v2c` device of the hub's config.
struct Charger {
    /// Its device id in the hub's config (VESTA's, not the charger's ID).
    device: String,
    config: V2cConfig,
}

/// Finds the charger in the hub's config, and tells `out` to hide every
/// charger's address, key and ID before anything is said.
fn find_charger(text: &str, wanted: Option<&str>, out: &mut Out<'_>) -> Result<Charger, String> {
    let config: Value = serde_json::from_str(text).map_err(|error| {
        format!(
            "The config file is not JSON VESTA can read (line {}, column {}).",
            error.line(),
            error.column()
        )
    })?;
    let chargers: Vec<&Value> = config
        .get("devices")
        .and_then(Value::as_array)
        .map(|devices| {
            devices
                .iter()
                .filter(|device| device.get("driver").and_then(Value::as_str) == Some(DRIVER))
                .collect()
        })
        .unwrap_or_default();
    for charger in &chargers {
        for key in ["host", "cloud_api_key", "charger_id"] {
            if let Some(secret) = charger
                .get("config")
                .and_then(|config| config.get(key))
                .and_then(Value::as_str)
            {
                out.hide(secret);
            }
        }
    }
    let id = |device: &Value| {
        device
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let charger = match (wanted, chargers.as_slice()) {
        (_, []) => {
            return Err(
                "The config has no V2C charger (a device with \"driver\": \"v2c\").".to_owned(),
            );
        }
        (Some(wanted), chargers) => chargers
            .iter()
            .find(|device| id(device) == wanted)
            .ok_or_else(|| {
                format!(
                    "The config has no V2C charger with the id `{wanted}`. Its chargers: {}.",
                    chargers
                        .iter()
                        .map(|c| format!("`{}`", id(c)))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
        (None, [only]) => only,
        (None, chargers) => {
            return Err(format!(
                "The config has {} V2C chargers: {}. Say which one with --device.",
                chargers.len(),
                chargers
                    .iter()
                    .map(|c| format!("`{}`", id(c)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    };
    let config =
        V2cConfig::from_value(charger.get("config").unwrap_or(&Value::Null)).map_err(|error| {
            match error {
                DriverError::InvalidConfig(why) => {
                    format!("The charger's settings in the config are not valid: {why}.")
                }
                _ => "The charger's settings in the config are not valid.".to_owned(),
            }
        })?;
    if config.cloud_api_key().is_none() {
        return Err(format!(
            "The charger has no \"cloud_api_key\" in the config. Make one on the v2c.cloud \
             website (\"{SITE_USER_MENU_EN}\", then \"{SITE_API_MENU}\", then \
             \"{SITE_KEY_BUTTON_EN}\") and put it in the charger's \"config\" in the hub's \
             config file (the driver's README, \"Enabling it\"). Never on the command line."
        ));
    }
    Ok(Charger {
        device: id(charger),
        config,
    })
}

fn connect(
    config: &V2cConfig,
    cloud_base: &str,
    timing: Timing,
) -> Result<(Address, Cloud), String> {
    let address = config
        .address()
        .map_err(|_| "The charger's address in the config is not valid.".to_owned())?;
    let key = config.cloud_api_key().unwrap_or_default();
    let cloud = Cloud::new(cloud_base, key, timing.cloud_timeout).map_err(|_| {
        "The \"cloud_api_key\" in the config is not a key the cloud could take (no spaces or \
         line breaks)."
            .to_owned()
    })?;
    Ok((address, cloud))
}

/// The person's console, through which everything is said: it hides the
/// charger's key, ID and address should one ever slip into a sentence, and
/// a question gets no answer once stop is pressed.
pub(crate) struct Out<'a> {
    console: &'a mut dyn Console,
    stop: Stop,
    /// Longest first, so a secret inside another is hidden whole.
    secrets: Vec<String>,
}

/// Shorter strings are not hidden: they would garble ordinary words and
/// numbers. Keys, IDs and addresses are longer.
const SHORTEST_SECRET: usize = 4;
const HIDDEN: &str = "<hidden>";

impl<'a> Out<'a> {
    fn new(console: &'a mut dyn Console, stop: Stop) -> Self {
        Self {
            console,
            stop,
            secrets: Vec::new(),
        }
    }

    /// Never says `secret` from now on.
    pub(crate) fn hide(&mut self, secret: &str) {
        let secret = secret.trim();
        if secret.len() >= SHORTEST_SECRET && !self.secrets.iter().any(|known| known == secret) {
            self.secrets.push(secret.to_owned());
            self.secrets
                .sort_by_key(|known| std::cmp::Reverse(known.len()));
        }
    }

    /// Whether `text` holds something to hide.
    pub(crate) fn holds_secret(&self, text: &str) -> bool {
        self.secrets
            .iter()
            .any(|secret| text.contains(secret.as_str()))
    }

    fn clean(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in &self.secrets {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), HIDDEN);
            }
        }
        text
    }

    pub(crate) fn say(&mut self, line: impl AsRef<str>) {
        let line = self.clean(line.as_ref());
        self.console.say(&line);
    }

    /// `None` when the person gives no answer or presses stop.
    pub(crate) async fn ask(&mut self, question: impl AsRef<str>) -> Option<String> {
        if self.stop.is_pressed() {
            return None;
        }
        let question = self.clean(question.as_ref());
        let stop = self.stop.clone();
        tokio::select! {
            answer = self.console.ask(&question) => answer,
            () = stop.pressed() => None,
        }
    }
}

/// Why a cloud request did not give a usable answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// 401 or 403.
    KeyRefused(u16),
    /// 429.
    DailyLimit,
    /// Any other status that is not a success.
    Status(u16),
    NoAnswer(Unanswered),
}

impl Trouble {
    /// Nothing more can be asked of the cloud today, or at all.
    pub(crate) fn is_final(&self) -> bool {
        matches!(self, Self::KeyRefused(_) | Self::DailyLimit)
    }

    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::KeyRefused(status) => format!(
                "the cloud did not accept the key (HTTP {status}). If it was made again on \
                 v2c.cloud, the old one stopped working: put the new one in the config"
            ),
            Self::DailyLimit => {
                "the cloud's daily limit is reached (HTTP 429): try again tomorrow".to_owned()
            }
            Self::Status(status) => format!("the cloud answered HTTP {status}"),
            Self::NoAnswer(Unanswered::Timeout) => "the cloud did not answer in time".to_owned(),
            Self::NoAnswer(Unanswered::Unreachable) => {
                "the cloud could not be reached (no internet?)".to_owned()
            }
            Self::NoAnswer(Unanswered::TooLarge) => {
                "the cloud's answer was larger than the driver accepts".to_owned()
            }
            Self::NoAnswer(Unanswered::Other(_)) => "the request to the cloud failed".to_owned(),
        }
    }
}

/// One `/device/reported` answer.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub body: Vec<u8>,
    pub object: Result<(Wrapping, Map<String, Value>), NoObject>,
    /// The timers as the driver reads them; `None` when it could not.
    pub timers: Option<Vec<ReportedTimer>>,
}

impl Seen {
    fn of(body: Vec<u8>) -> Self {
        let object = cloud::reported_object(&body);
        let timers = object.as_ref().ok().and_then(|(_, object)| {
            (0..TIMER_IDS.len())
                .map(|slot| cloud::timer_in(object, slot).ok())
                .collect()
        });
        Self {
            body,
            object,
            timers,
        }
    }
}

/// What the run learned before doing what was asked.
#[derive(Debug, Clone)]
pub(crate) struct Start {
    pub seen: Seen,
}

/// One run: the charger on the home network and the cloud.
pub(crate) struct Session<'a> {
    pub out: Out<'a>,
    http: Http,
    address: Address,
    cloud: Cloud,
    /// The charger's ID, for the cloud.
    device_id: String,
    pub timing: Timing,
    pub stop: Stop,
    /// From the cloud's last answer.
    pub calls_left: Option<u64>,
    calls_per_day: Option<u64>,
    pub reads: u32,
    pub writes: u32,
    /// What the experiment found, for its summary.
    pub found: Vec<String>,
}

impl Session<'_> {
    /// One read of the charger (`GET /RealTimeData`), its only local
    /// request: never a write.
    pub(crate) async fn read_local(&mut self) -> Result<Reading, &'static str> {
        self.http
            .read(&self.address)
            .await
            .map_err(|error| match error {
                DriverError::Offline => {
                    "The charger did not answer on the home network. Is this computer on the same \
                 network as the charger, and is the charger on?"
                }
                DriverError::Timeout => {
                    "The charger did not answer in time on the home network. It drops now and then \
                 (it sits behind a Wi-Fi extender): try again in a minute."
                }
                _ => "The charger answered on the home network, but not with its usual reading.",
            })
    }

    /// Sends one cloud request: only [`CloudRequest`]s exist.
    pub(crate) async fn call(&mut self, request: &CloudRequest) -> Result<Reply, Trouble> {
        match request {
            CloudRequest::Timer { .. } => self.writes += 1,
            CloudRequest::Reported => self.reads += 1,
        }
        let reply = self
            .cloud
            .exchange(&self.device_id, request)
            .await
            .map_err(Trouble::NoAnswer)?;
        if reply.calls_left.is_some() {
            self.calls_left = reply.calls_left;
        }
        if reply.calls_per_day.is_some() {
            self.calls_per_day = reply.calls_per_day;
        }
        match reply.status {
            200..=299 => Ok(reply),
            status @ (401 | 403) => Err(Trouble::KeyRefused(status)),
            429 => Err(Trouble::DailyLimit),
            status => Err(Trouble::Status(status)),
        }
    }

    pub(crate) async fn read_reported(&mut self) -> Result<Seen, Trouble> {
        let reply = self.call(&CloudRequest::Reported).await?;
        Ok(Seen::of(reply.body))
    }

    /// "Calls left today: 997 of 1000."
    pub(crate) fn calls_left_text(&self) -> String {
        match (self.calls_left, self.calls_per_day) {
            (Some(left), Some(per_day)) => format!("{left} of {per_day} calls are left today"),
            (Some(left), None) => format!("{left} calls are left today"),
            (None, _) => format!(
                "the cloud did not say how many calls are left today (it allows {CALLS_PER_DAY} \
                 a day)"
            ),
        }
    }

    /// Whether `needed` more calls fit in what is left today (or it is
    /// not known).
    pub(crate) fn calls_fit(&self, needed: u64) -> bool {
        self.calls_left.is_none_or(|left| left >= needed)
    }

    /// Sleeps `duration`; `false` when stop was pressed (at once).
    pub(crate) async fn pause(&self, until: Instant) -> bool {
        if self.stop.is_pressed() {
            return false;
        }
        tokio::select! {
            () = self.timing.clock.sleep_until(until) => true,
            () = self.stop.pressed() => false,
        }
    }

    /// The reading: the charger on the home network, then the cloud.
    /// `Err` when there is nothing more to do (already said why).
    async fn reading(&mut self, charger: &Charger, options: &Options) -> Result<Start, ()> {
        self.out.say("");
        self.out.say(
            "On the home network (GET /RealTimeData, a read; nothing is written to the charger):",
        );
        match self.read_local().await {
            Ok(reading) => {
                self.out.say(format!(
                    "  The charger answers (firmware {}).",
                    reading.firmware.as_deref().unwrap_or("not reported")
                ));
                self.out.say(match reading.timer {
                    Some(true) => {
                        "  Its schedule is switched ON (Timer = 1): it charges only within the \
                         hours stored in it."
                    }
                    Some(false) => {
                        "  Its schedule is switched OFF (Timer = 0): it charges whenever a car is \
                         plugged in; hours stored in it do nothing until it is switched on."
                    }
                    None => "  It does not say whether its schedule is on (no Timer field).",
                });
                match (reading.id.as_deref(), charger.config.charger_id.as_deref()) {
                    (Some(id), Some(configured)) if id.trim() != configured.trim() => {
                        self.out.hide(id);
                        self.out.say(
                            "  The charger at this address reports another ID than the \
                             \"charger_id\" in the config (neither is shown here). VESTA would \
                             not control it; nothing more is done.",
                        );
                        return Err(());
                    }
                    (Some(id), _) => {
                        self.out.hide(id);
                        self.device_id = id.trim().to_owned();
                    }
                    (None, Some(configured)) => {
                        self.out.say(
                            "  It does not report its ID: the \"charger_id\" in the config is \
                             used for the cloud.",
                        );
                        self.device_id = configured.trim().to_owned();
                    }
                    (None, None) => {
                        self.out.say(
                            "  It does not report its ID, and the config has no \"charger_id\": \
                             the cloud cannot be asked about it.",
                        );
                        return Err(());
                    }
                }
            }
            Err(why) => {
                self.out.say(format!("  {why}"));
                match charger.config.charger_id.as_deref() {
                    Some(configured) if !matches!(options.mode, Mode::WriteExperiment(_)) => {
                        self.out
                            .say("  The \"charger_id\" in the config is used for the cloud.");
                        self.device_id = configured.trim().to_owned();
                    }
                    _ => return Err(()),
                }
            }
        }
        if self.stop.is_pressed() {
            self.out.say("Stopped. Nothing was written.");
            return Err(());
        }

        self.out.say("");
        self.out
            .say("V2C's cloud (GET /device/reported, a read; nothing is written to the charger):");
        let seen = match self.read_reported().await {
            Ok(seen) => seen,
            Err(trouble) => {
                self.out.say(match &trouble {
                    Trouble::Status(status) => format!(
                        "  The cloud accepted the key (it did not answer 401 or 403), but \
                         answered HTTP {status} for the ID the charger reports on the home \
                         network. It may know the charger by another ID, or not at all: the \
                         driver could neither read nor save hours."
                    ),
                    other => format!("  Not read: {}.", other.sentence()),
                });
                return Err(());
            }
        };
        self.out.say("  The cloud accepted the key.");
        self.describe(&seen);
        self.out
            .say(format!("  {}.", capitalized(&self.calls_left_text())));
        if let Some(path) = &options.save_shape {
            self.save_shape(path, &seen);
        }
        Ok(Start { seen })
    }

    /// Says how the answer was shaped, which of the fields the driver
    /// relies on are there, and the timers.
    fn describe(&mut self, seen: &Seen) {
        let (wrapping, object) = match &seen.object {
            Ok(found) => found,
            Err(why) => {
                self.out.say(format!(
                    "  Its answer holds no object to read the timers from: {}. The driver \
                     could neither read nor check hours with it.",
                    match why {
                        NoObject::NotJson => "it is not JSON".to_owned(),
                        NoObject::TextNotJson =>
                            "it is a JSON string whose text is not JSON".to_owned(),
                        NoObject::EmptyList => "it is an empty list".to_owned(),
                        NoObject::Not(kind) =>
                            format!("where the object should be, it has a {kind}"),
                    }
                ));
                return;
            }
        };
        let wanted: Vec<String> = (0..TIMER_IDS.len())
            .flat_map(|slot| {
                TIMER_FIELDS
                    .iter()
                    .map(move |name| cloud::timer_field(name, slot))
            })
            .collect();
        let present = wanted
            .iter()
            .filter(|name| object.contains_key(*name))
            .count();
        if present == 0 {
            let mut names: Vec<&str> = object.keys().map(String::as_str).collect();
            names.sort_unstable();
            let names: Vec<String> = names
                .into_iter()
                .take(100)
                .map(|name| format!("`{name}`"))
                .collect();
            self.out.say(format!(
                "  It answered for the charger's ID, but with none of the {} timer fields the \
                 driver relies on: it may not know the charger by this ID, or it names them \
                 otherwise. The names in its answer: {}.",
                wanted.len(),
                if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                }
            ));
        } else {
            self.out.say(
                "  It knows the charger by the ID the charger reports on the home network: it \
                 answered for that ID with timer fields.",
            );
        }
        self.out.say(format!(
            "  Its answer is {}; it has {} field{}, of which the driver uses {}.",
            words::wrapping(*wrapping),
            object.len(),
            if object.len() == 1 { "" } else { "s" },
            wanted.len()
        ));
        let missing: Vec<&String> = wanted
            .iter()
            .filter(|name| !object.contains_key(*name))
            .collect();
        if missing.is_empty() {
            self.out
                .say("  All the timer fields the driver relies on are there.");
        } else {
            self.out.say(format!(
                "  Missing, of the fields the driver relies on: {}.",
                missing
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for slot in 0..TIMER_IDS.len() {
            let name = words::timer_name(slot);
            match cloud::timer_in(object, slot) {
                Ok(ReportedTimer::Set(window)) => self.out.say(format!(
                    "  {}: {}.",
                    capitalized(&name),
                    words::window(&window)
                )),
                Ok(ReportedTimer::NotSet) => self.out.say(format!(
                    "  {}: not set (its days are \"8\", how the cloud marks a timer that is not \
                     set).",
                    capitalized(&name)
                )),
                Err(problem) => {
                    let mut why = Vec::new();
                    if !problem.missing.is_empty() {
                        why.push(format!("missing {}", problem.missing.join(", ")));
                    }
                    if !problem.unreadable.is_empty() {
                        why.push(format!("not readable {}", problem.unreadable.join(", ")));
                    }
                    self.out.say(format!(
                        "  {}: the driver cannot read it ({}).",
                        capitalized(&name),
                        why.join("; ")
                    ));
                }
            }
            self.out.say(format!(
                "    as the cloud sends it: {}",
                words::fields(object, slot)
            ));
        }
    }
}

/// The first letter in upper case.
pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `Outer` in words, for [`words::wrapping`].
pub(crate) fn outer_words(outer: Outer) -> &'static str {
    match outer {
        Outer::Object => "a JSON object",
        Outer::List => "a JSON object inside a list (its first item)",
        Outer::Data => "a JSON object inside a `data` field",
    }
}
