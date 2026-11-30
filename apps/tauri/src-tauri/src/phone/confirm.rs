//! The phone's own check before a sensitive command: opening or unlocking a
//! door, gate, garage or lock, or unlocking a charger (`AGENTS.md`, rule 8:
//! "biometric confirmation on mobile"; `away-from-home.md`, "Sensitive
//! commands").
//!
//! The page asks with `phone_confirm_command`: the sentence to show and the
//! command. On Android and iOS the app shows the system's own prompt
//! (through the app's own plugins: `ConfirmTie.kt`, `PanelPlugin.swift`);
//! only when the system says it is the person, and the phone's faces and
//! fingers are still those of the tie, does the app send the command itself
//! ([`PhoneProxy::send_confirmed_command`]), and the home's result goes back
//! to the page. Anything else, and nothing is sent: it fails closed. The
//! page never gets the plugins' commands.
//!
//! - **Biometrics only, by default** ([`PHONE_CODE_ALLOWED`]): the phone's
//!   screen-lock code never stands in for its face or fingerprint here.
//!   - Android: a strong (Class 3) face or fingerprint, through the home's
//!     key in the Android Keystore that only that check unlocks; no "use
//!     PIN" button. A phone with only a weak (Class 2) face unlock cannot
//!     confirm.
//!   - iOS: `deviceOwnerAuthenticationWithBiometrics` (Face ID or Touch
//!     ID), its "Enter Password" button hidden.
//!   - After too many failed tries the system locks the face or
//!     fingerprint check, and the phone must be unlocked with its code on
//!     its own lock screen first; the code typed there never confirms a
//!     command.
//! - **With the code allowed** (not built: the owner decided against it,
//!   2026-11-30, `away-from-home.md`, decision 7): the
//!   system's prompt also offers the phone's PIN, pattern, password or
//!   passcode, and a phone with no face or fingerprint set up confirms with
//!   its code alone.
//! - **Tied to the faces and fingers set up at joining**
//!   (`away-from-home.md`, section 3): each home of a member's or an
//!   admin's phone keeps a tie ([`HomeEntry::tie`]), made when the phone
//!   joins ([`tie`]), and every check must match it.
//!   - Android: a key of the home's own in the Keystore, which a face or
//!     finger added invalidates, must open the bytes it sealed at the tie
//!     (`ConfirmTie.kt`).
//!   - iOS: the biometry state read from the check must be the one kept at
//!     the tie (`PanelPlugin.swift`).
//!   - [`ConfirmOutcome::Changed`] when it does not match, at home and
//!     away: the phone is set up again at home, with the settings PIN.
//!     [`ConfirmOutcome::NotTied`] for a phone that joined before this
//!     version (or skipped the prompt at joining): once at home, no PIN.
//!   - Tauri's biometric plugin is not used: it keeps one key for the whole
//!     app, makes a new one when it is invalidated, and cannot read iOS's
//!     state.
//! - **Builds without the prompt** (a computer) answer
//!   [`ConfirmOutcome::Unavailable`], and the page asks on screen as
//!   before. The home can tell the difference (`vesta_core::Confirmation`).
//! - **What it is not:** the app's word. A copied key, or an app built to
//!   lie, can send the same header without any prompt; only a
//!   hardware-bound confirmation, which the home could verify, would close
//!   that (`away-from-home.md`, "What else changes").
//! - **Nor proof against someone who knows the settings PIN too**: they
//!   can set the phone up again at home after adding a face of their own.
//! - **The sentence is the page's.** The page is the app's own (a home
//!   cannot put code in it); a page that was not could show one thing and
//!   send another. The hardware-bound confirmation signs the command
//!   itself.

// On a computer only `Unavailable` is ever answered: the rest is the
// phones' (Android and iOS builds, checked by their own clippy runs).
#![cfg_attr(not(mobile), allow(dead_code))]

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use vesta_core::pairing::PhoneRole;
use vesta_core::{CommandRequest, CommandResult, Confirmation};
use vesta_link::homes::HomeEntry;
use vesta_link::proxy::{CommandSendError, HomeOnScreen, PhoneCheckError, PhoneProxy};

/// Whether the phone's screen-lock code (PIN, pattern, password, passcode)
/// may stand in for its face or fingerprint. No: the owner's decision
/// (2026-11-30), not a setting anywhere. Someone who watched the code being
/// typed, then took the phone, could otherwise open the home's doors.
pub const PHONE_CODE_ALLOWED: bool = false;

/// The longest sentence the page may have the system show.
const MAX_PROMPT_CHARS: usize = 200;

/// What the system shows when the page gives nothing to show (iOS refuses
/// an empty sentence outright).
const PROMPT_FALLBACK: &str = "VESTA";

/// How long the phone's prompt may stay open. Past it nothing is sent,
/// even if the system answers later.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// What became of a command the page asked the phone to confirm and send.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConfirmOutcome {
    /// Confirmed by the phone and sent by the app: the home's answer.
    Sent { result: CommandResult },
    /// This build has no prompt (a computer): the page asks on screen.
    /// Never answered on a phone.
    #[cfg_attr(mobile, allow(dead_code))]
    Unavailable,
    /// The person (or the system: a call, the app sent to the background)
    /// cancelled the prompt. Nothing was sent.
    Cancelled,
    /// No face or fingerprint set up (with the code allowed: no screen
    /// lock either). Nothing was sent.
    NotSetUp,
    /// No screen lock on the phone: no check is possible. Nothing was sent.
    NoScreenLock,
    /// Too many failed tries: the phone's own lock screen first. Nothing
    /// was sent.
    LockedOut,
    /// The face or fingerprint was not recognised. Nothing was sent.
    NotRecognised,
    /// The phone could not check: VESTA may not use the face or fingerprint
    /// check (iOS settings), the phone has none strong enough (Android), or
    /// the prompt did not answer in time. Nothing was sent.
    CannotCheck,
    /// This phone has not confirmed it is the person for this home yet (it
    /// joined before the check was tied, or skipped it): once at home, on
    /// its Wi-Fi. No prompt was shown; nothing was sent.
    NotTied,
    /// The faces or fingerprints on this phone changed since the tie: set
    /// it up again at home with the settings PIN. Nothing was sent.
    Changed,
    /// A guest's phone: no sensitive commands. Nothing was sent.
    NotAllowed,
    /// Confirmed, but the home could not be reached, or another home came
    /// on screen meanwhile: nothing was sent.
    NotSent,
    /// Confirmed, but the home needs an update to take a command confirmed
    /// this way: nothing was done.
    HomeTooOld,
    /// Confirmed and sent, but no answer came back: it may have been done.
    /// The page waits for the device to show it, as for a lost answer.
    Unanswered,
}

/// Whether this phone's check is tied for a home, as far as the phone can
/// tell without a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(rename_all = "snake_case")]
pub enum TieState {
    /// Tied, and the faces and fingers have not changed since (as far as
    /// the phone can tell before a prompt).
    Tied,
    /// Not tied yet: confirm once at home.
    NotTied,
    /// Changed since the tie: set up again at home, with the settings PIN.
    Changed,
    /// A guest's phone: no sensitive commands, nothing to tie.
    NotNeeded,
    /// No prompt on this device (a computer): the page asks on screen.
    #[cfg_attr(mobile, allow(dead_code))]
    Unavailable,
}

/// What became of setting up the check for a home (`phone_tie`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TieOutcome {
    /// Tied: doors open from this phone again, after its prompt.
    Tied,
    /// The prompt did not confirm (cancelled, nothing set up, …): nothing
    /// was kept.
    NotConfirmed { why: ConfirmOutcome },
    /// The home refused, before any prompt: `error` is its reason
    /// (`at_home_only`, `not_allowed`, or a PIN refusal such as
    /// `pin_required`, `pin_wrong`, `pin_locked`), with the seconds until a
    /// locked PIN may be tried again.
    Refused {
        error: String,
        #[cfg_attr(test, ts(optional))]
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after: Option<u64>,
    },
    /// A guest's phone, or one with no prompt (a computer): nothing to tie.
    NotNeeded,
    /// The home needs an update before it can be asked.
    HomeTooOld,
    /// The home could not be asked, or the tie could not be kept.
    Failed,
}

/// What a home's tie holds ([`HomeEntry::tie`]), as this app writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Tie {
    /// Android: the home's Keystore key and the bytes it sealed at the tie
    /// (base64).
    AndroidKey { alias: String, sealed: String },
    /// iOS: the biometry state at the tie (base64), in both forms when the
    /// system had both.
    IosState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain_state: Option<String>,
    },
}

/// What a home's entry says about its tie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// None yet.
    None,
    /// One this app can read.
    Tie(Tie),
    /// One this app cannot read (damaged, or from a newer version): it
    /// counts as changed, never as "not tied yet", which needs no PIN.
    Unreadable,
}

impl Kept {
    pub fn of(entry: &HomeEntry) -> Self {
        match &entry.tie {
            None => Self::None,
            Some(value) => serde_json::from_value(value.clone())
                .map(Self::Tie)
                .unwrap_or(Self::Unreadable),
        }
    }
}

/// Whether the state read now is the one kept at the tie: every form both
/// have must match, and they must have one in common. Neither form says
/// anything about the other (Apple: they are opaque), so a tie with no
/// form in common with what is read now counts as changed.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn same_state(
    kept_hash: Option<&str>,
    kept_domain: Option<&str>,
    now_hash: Option<&str>,
    now_domain: Option<&str>,
) -> bool {
    let pairs = [(kept_hash, now_hash), (kept_domain, now_domain)];
    let mut common = false;
    for pair in pairs {
        if let (Some(kept), Some(now)) = pair {
            if kept != now {
                return false;
            }
            common = true;
        }
    }
    common
}

/// Whether a face or fingerprint prompt is open: one at a time. A second
/// one answers "cancelled" (nothing was sent), never a prompt for another
/// home's tie in the middle of the first.
static PROMPTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Holds [`PROMPTING`] while it lives: through the prompt and its timeout.
struct OnePrompt;

impl OnePrompt {
    fn take() -> Option<Self> {
        (!PROMPTING.swap(true, std::sync::atomic::Ordering::SeqCst)).then_some(Self)
    }
}

impl Drop for OnePrompt {
    fn drop(&mut self) {
        PROMPTING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How the phone's prompt confirms, with this build's policy.
pub const fn confirmation() -> Confirmation {
    if PHONE_CODE_ALLOWED {
        Confirmation::PhoneBiometricsOrCode
    } else {
        Confirmation::PhoneBiometrics
    }
}

/// What the plugins' rejection names say (`ConfirmTie.kt`,
/// `PanelPlugin.swift`: the same names on both). Anything unknown is
/// [`ConfirmOutcome::CannotCheck`]: never a confirmation, never the
/// on-screen question.
pub fn refusal(code: Option<&str>) -> ConfirmOutcome {
    match code {
        Some(
            "userCancel" | "systemCancel" | "appCancel" | "userFallback" | "notInteractive"
            | "invalidContext",
        ) => ConfirmOutcome::Cancelled,
        Some("biometryNotEnrolled") => ConfirmOutcome::NotSetUp,
        // Also iOS with Face ID turned off for VESTA in its settings.
        Some("biometryNotAvailable") => ConfirmOutcome::CannotCheck,
        Some("passcodeNotSet") => ConfirmOutcome::NoScreenLock,
        Some("biometryLockout") => ConfirmOutcome::LockedOut,
        Some("authenticationFailed") => ConfirmOutcome::NotRecognised,
        Some("changed") => ConfirmOutcome::Changed,
        _ => ConfirmOutcome::CannotCheck,
    }
}

/// The sentence for the system's prompt: one short line, never empty.
pub fn clean_prompt(prompt: &str) -> String {
    let prompt: String = prompt
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PROMPT_CHARS)
        .collect();
    match prompt.trim() {
        "" => PROMPT_FALLBACK.to_owned(),
        line => line.to_owned(),
    }
}

/// What to do before a prompt, from the home's role and its tie: `Ok`
/// with the tie to check, or what to tell the page without a prompt.
pub fn before_check(entry: &HomeEntry) -> Result<Tie, ConfirmOutcome> {
    if entry.home.role == PhoneRole::Guest {
        return Err(ConfirmOutcome::NotAllowed);
    }
    match Kept::of(entry) {
        Kept::None => Err(ConfirmOutcome::NotTied),
        Kept::Unreadable => Err(ConfirmOutcome::Changed),
        Kept::Tie(tie) => Ok(tie),
    }
}

/// Asks the phone whether it is the person, against `entry`'s tie: `Ok`
/// with how it confirmed, or what to tell the page.
pub async fn check<R: Runtime>(
    app: &AppHandle<R>,
    entry: &HomeEntry,
    prompt: String,
    cancel: String,
) -> Result<Confirmation, ConfirmOutcome> {
    #[cfg(mobile)]
    {
        let tie = before_check(entry)?;
        let Some(_one) = OnePrompt::take() else {
            return Err(ConfirmOutcome::Cancelled);
        };
        let prompt = clean_prompt(&prompt);
        let cancel = clean_prompt(&cancel);
        // A prompt that never answers sends nothing: a late "yes" is
        // dropped with the future, and no thread waits for it.
        match tokio::time::timeout(PROMPT_TIMEOUT, native::check(app, &tie, &prompt, &cancel)).await
        {
            Ok(Ok(())) => Ok(confirmation()),
            Ok(Err(outcome)) => Err(outcome),
            Err(_) => Err(ConfirmOutcome::CannotCheck),
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, entry, prompt, cancel);
        Err(ConfirmOutcome::Unavailable)
    }
}

/// The tie state of `entry`, without a prompt.
pub async fn state<R: Runtime>(app: &AppHandle<R>, entry: &HomeEntry) -> TieState {
    if entry.home.role == PhoneRole::Guest {
        return TieState::NotNeeded;
    }
    #[cfg(mobile)]
    {
        let tie = match Kept::of(entry) {
            Kept::None => return TieState::NotTied,
            Kept::Unreadable => return TieState::Changed,
            Kept::Tie(tie) => tie,
        };
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || native::state(&app, &tie))
            .await
            .unwrap_or(TieState::Tied)
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        TieState::Unavailable
    }
}

/// Sets up the check for `entry`, the home on screen as `home`: the home
/// is asked first (at home only; with the settings PIN once the phone has
/// a tie for it, which only someone who knows it can replace), then the
/// prompt makes the tie, which is kept in place of the one before. The
/// Android key of that one is forgotten.
pub async fn tie<R: Runtime>(
    app: &AppHandle<R>,
    proxy: &PhoneProxy,
    entry: &HomeEntry,
    home: HomeOnScreen,
    pin: Option<String>,
    prompt: String,
    cancel: String,
) -> TieOutcome {
    if entry.home.role == PhoneRole::Guest || !cfg!(mobile) {
        return TieOutcome::NotNeeded;
    }
    let first = matches!(Kept::of(entry), Kept::None);
    // A tie is replaced only with the PIN: this is what a thief who added
    // a face of their own would need. Away from home, say so first rather
    // than ask for a PIN that cannot be used there.
    if !first && pin.is_none() {
        return match proxy.ask_phone_check(None, home).await {
            Ok(()) => TieOutcome::Refused {
                error: "pin_required".to_owned(),
                retry_after: None,
            },
            Err(refused) => checked_outcome(refused),
        };
    }
    match proxy.ask_phone_check(pin.as_deref(), home).await {
        Ok(()) => {}
        // A home from before this check cannot be asked. A first tie needs
        // no PIN, so it goes ahead without the home (its doors keep
        // working, now tied); one after a change waits for the update.
        Err(PhoneCheckError::TooOld) if first => {}
        Err(refused) => return checked_outcome(refused),
    }
    #[cfg(mobile)]
    {
        let hub = entry.home.hub;
        let Some(_one) = OnePrompt::take() else {
            return TieOutcome::NotConfirmed {
                why: ConfirmOutcome::Cancelled,
            };
        };
        let prompt = clean_prompt(&prompt);
        let cancel = clean_prompt(&cancel);
        let made =
            match tokio::time::timeout(PROMPT_TIMEOUT, native::tie(app, &hub, &prompt, &cancel))
                .await
            {
                Ok(Ok(made)) => made,
                Ok(Err(why)) => return TieOutcome::NotConfirmed { why },
                // The key of a tie never answered is swept later (`sweep`).
                Err(_) => {
                    return TieOutcome::NotConfirmed {
                        why: ConfirmOutcome::CannotCheck,
                    };
                }
            };
        let Ok(value) = serde_json::to_value(&made) else {
            return TieOutcome::Failed;
        };
        let homes = proxy.homes().clone();
        let kept = tauri::async_runtime::spawn_blocking(move || homes.set_tie(&hub, value)).await;
        match kept {
            Ok(Ok(before)) => {
                if let Some(Ok(before)) = before.map(serde_json::from_value::<Tie>) {
                    let app = app.clone();
                    let _ =
                        tauri::async_runtime::spawn_blocking(move || native::forget(&app, &before))
                            .await;
                }
                TieOutcome::Tied
            }
            _ => {
                tracing::warn!("a new tie could not be kept");
                let app = app.clone();
                let _ =
                    tauri::async_runtime::spawn_blocking(move || native::forget(&app, &made)).await;
                TieOutcome::Failed
            }
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, prompt, cancel);
        TieOutcome::NotNeeded
    }
}

/// What the page is told when the home did not let the phone tie.
pub fn checked_outcome(error: PhoneCheckError) -> TieOutcome {
    match error {
        PhoneCheckError::Refused { error, retry_after } => {
            TieOutcome::Refused { error, retry_after }
        }
        PhoneCheckError::TooOld => TieOutcome::HomeTooOld,
        PhoneCheckError::NotSent | PhoneCheckError::NoAnswer => TieOutcome::Failed,
    }
}

/// Forgets every Android key of this kind that no home keeps: a tie that
/// never finished, a home joined again, one removed while its key could not
/// be forgotten. At start, before any prompt can be open.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn sweep<R: Runtime>(app: &AppHandle<R>, homes: &vesta_link::homes::Homes) {
    #[cfg(target_os = "android")]
    {
        let keep: Vec<String> = homes
            .list()
            .iter()
            .filter_map(|entry| match Kept::of(entry) {
                Kept::Tie(Tie::AndroidKey { alias, .. }) => Some(alias),
                _ => None,
            })
            .collect();
        native::sweep(app, &keep);
    }
    #[cfg(not(target_os = "android"))]
    let _ = (app, homes);
}

/// Forgets what a home's tie held on the phone (its Android key): the home
/// was removed from this phone.
pub async fn forget<R: Runtime>(app: &AppHandle<R>, entry: &HomeEntry) {
    #[cfg(mobile)]
    if let Kept::Tie(tie) = Kept::of(entry) {
        let app = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || native::forget(&app, &tie)).await;
    }
    #[cfg(not(mobile))]
    let _ = (app, entry);
}

/// Sends the confirmed command to `home`, the home on screen when the
/// person asked, and says how it went.
pub async fn send(
    proxy: &PhoneProxy,
    request: &CommandRequest,
    confirmation: Confirmation,
    home: HomeOnScreen,
) -> ConfirmOutcome {
    match proxy
        .send_confirmed_command(request, confirmation, home)
        .await
    {
        Ok(result) => ConfirmOutcome::Sent { result },
        Err(error) => {
            tracing::info!("a confirmed command did not go through: {error}");
            sent_outcome(error)
        }
    }
}

/// What the page is told when sending did not give the home's result.
pub fn sent_outcome(error: CommandSendError) -> ConfirmOutcome {
    match error {
        CommandSendError::NoAnswer => ConfirmOutcome::Unanswered,
        CommandSendError::TooOld => ConfirmOutcome::HomeTooOld,
        CommandSendError::NotConfirmed
        | CommandSendError::NoHome
        | CommandSendError::Unreachable
        | CommandSendError::NotPaired
        | CommandSendError::Busy
        | CommandSendError::Refused => ConfirmOutcome::NotSent,
    }
}

/// The app's own plugins: on Android the phone plugin's `ConfirmTie.kt`, on
/// iOS the panel plugin's Swift.
#[cfg(mobile)]
mod native {
    use tauri::{AppHandle, Manager, Runtime};
    use vesta_link::EndpointId;

    use super::{ConfirmOutcome, Tie, TieState, refusal};

    #[cfg(target_os = "android")]
    fn plugin<R: Runtime>(
        app: &AppHandle<R>,
    ) -> Result<tauri::State<'_, tauri_plugin_vesta_phone::Phone<R>>, ConfirmOutcome> {
        app.try_state::<tauri_plugin_vesta_phone::Phone<R>>()
            .ok_or(ConfirmOutcome::CannotCheck)
    }

    #[cfg(target_os = "ios")]
    fn plugin<R: Runtime>(
        app: &AppHandle<R>,
    ) -> Result<tauri::State<'_, tauri_plugin_vesta_panel::Panel<R>>, ConfirmOutcome> {
        app.try_state::<tauri_plugin_vesta_panel::Panel<R>>()
            .ok_or(ConfirmOutcome::CannotCheck)
    }

    /// iOS: whether the state read now (no prompt) is the tie's; `None`
    /// when it cannot be read (then the check after the prompt decides).
    #[cfg(target_os = "ios")]
    fn same_now(
        native: &tauri_plugin_vesta_panel::Panel<impl Runtime>,
        state_hash: Option<&str>,
        domain_state: Option<&str>,
    ) -> Option<bool> {
        match native.biometry_state() {
            Ok(now) => Some(super::same_state(
                state_hash,
                domain_state,
                now.state_hash.as_deref(),
                now.domain_state.as_deref(),
            )),
            // Every face and finger removed since the tie.
            Err(why) if why.0.as_deref() == Some("biometryNotEnrolled") => Some(false),
            // A lockout, Face ID turned off for VESTA: the prompt says so.
            Err(_) => None,
        }
    }

    /// The prompt, checked against `tie`. Waits for the person. A tie that
    /// has changed refuses before any prompt.
    pub(super) async fn check<R: Runtime>(
        app: &AppHandle<R>,
        tie: &Tie,
        prompt: &str,
        cancel: &str,
    ) -> Result<(), ConfirmOutcome> {
        let native = plugin(app)?;
        match tie {
            #[cfg(target_os = "android")]
            Tie::AndroidKey { alias, sealed } => native
                .check(alias, sealed, prompt, cancel)
                .await
                .map_err(|why| refusal(why.0.as_deref())),
            #[cfg(target_os = "ios")]
            Tie::IosState {
                state_hash,
                domain_state,
            } => {
                if same_now(&native, state_hash.as_deref(), domain_state.as_deref()) == Some(false)
                {
                    return Err(ConfirmOutcome::Changed);
                }
                let now = native
                    .confirm_biometry(prompt, cancel)
                    .await
                    .map_err(|why| refusal(why.0.as_deref()))?;
                if super::same_state(
                    state_hash.as_deref(),
                    domain_state.as_deref(),
                    now.state_hash.as_deref(),
                    now.domain_state.as_deref(),
                ) {
                    Ok(())
                } else {
                    Err(ConfirmOutcome::Changed)
                }
            }
            // A tie made on the other system (a backup restored across):
            // it cannot be checked here.
            #[allow(unreachable_patterns)]
            _ => {
                let _ = (native, prompt, cancel);
                Err(ConfirmOutcome::Changed)
            }
        }
    }

    /// The tie state, without a prompt.
    pub(super) fn state<R: Runtime>(app: &AppHandle<R>, tie: &Tie) -> TieState {
        let Ok(native) = plugin(app) else {
            return TieState::Tied;
        };
        match tie {
            #[cfg(target_os = "android")]
            Tie::AndroidKey { alias, sealed } => {
                match native.tie_status(Some(alias), Some(sealed)).as_deref() {
                    Ok("changed") => TieState::Changed,
                    Ok("notTied") => TieState::NotTied,
                    // Tied, or the plugin could not be asked: the check
                    // itself decides.
                    _ => TieState::Tied,
                }
            }
            #[cfg(target_os = "ios")]
            Tie::IosState {
                state_hash,
                domain_state,
            } => match same_now(&native, state_hash.as_deref(), domain_state.as_deref()) {
                Some(false) => TieState::Changed,
                _ => TieState::Tied,
            },
            #[allow(unreachable_patterns)]
            _ => TieState::Changed,
        }
    }

    /// A new tie for `hub`, through the prompt. Waits for the person.
    pub(super) async fn tie<R: Runtime>(
        app: &AppHandle<R>,
        hub: &EndpointId,
        prompt: &str,
        cancel: &str,
    ) -> Result<Tie, ConfirmOutcome> {
        let native = plugin(app)?;
        #[cfg(target_os = "android")]
        {
            let made = native
                .tie(&hub.to_string(), prompt, cancel)
                .await
                .map_err(|why| refusal(why.0.as_deref()))?;
            Ok(Tie::AndroidKey {
                alias: made.alias,
                sealed: made.sealed,
            })
        }
        #[cfg(target_os = "ios")]
        {
            let _ = hub;
            let now = native
                .confirm_biometry(prompt, cancel)
                .await
                .map_err(|why| refusal(why.0.as_deref()))?;
            if now.state_hash.is_none() && now.domain_state.is_none() {
                // Nothing to compare with later: no tie.
                return Err(ConfirmOutcome::CannotCheck);
            }
            Ok(Tie::IosState {
                state_hash: now.state_hash,
                domain_state: now.domain_state,
            })
        }
    }

    /// Forgets what `tie` holds on the phone: its Android key. Nothing on
    /// iOS.
    pub(super) fn forget<R: Runtime>(app: &AppHandle<R>, tie: &Tie) {
        #[cfg(target_os = "android")]
        if let (Ok(native), Tie::AndroidKey { alias, .. }) = (plugin(app), tie)
            && let Err(error) = native.forget_tie(alias)
        {
            tracing::warn!(%error, "could not forget a home's key");
        }
        #[cfg(target_os = "ios")]
        let _ = (app, tie);
    }

    /// Android: forgets every key of this kind but `keep`.
    #[cfg(target_os = "android")]
    pub(super) fn sweep<R: Runtime>(app: &AppHandle<R>, keep: &[String]) {
        match plugin(app).map(|native| native.keep_ties(keep)) {
            Ok(Ok(0)) => {}
            Ok(Ok(forgotten)) => tracing::info!(forgotten, "keys no home keeps were forgotten"),
            Ok(Err(error)) => tracing::warn!(%error, "could not sweep the homes' keys"),
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every answer of the system's prompt but success sends nothing, and
    /// nothing a phone answers ever means "ask on screen instead".
    #[test]
    fn every_refusal_fails_closed() {
        let codes = [
            ("userCancel", ConfirmOutcome::Cancelled),
            ("systemCancel", ConfirmOutcome::Cancelled),
            ("appCancel", ConfirmOutcome::Cancelled),
            ("userFallback", ConfirmOutcome::Cancelled),
            ("biometryNotEnrolled", ConfirmOutcome::NotSetUp),
            ("biometryNotAvailable", ConfirmOutcome::CannotCheck),
            ("passcodeNotSet", ConfirmOutcome::NoScreenLock),
            ("biometryLockout", ConfirmOutcome::LockedOut),
            ("authenticationFailed", ConfirmOutcome::NotRecognised),
            ("changed", ConfirmOutcome::Changed),
            ("", ConfirmOutcome::CannotCheck),
            ("somethingNew", ConfirmOutcome::CannotCheck),
        ];
        for (code, outcome) in &codes {
            assert_eq!(&refusal(Some(code)), outcome, "{code}");
        }
        assert_eq!(refusal(None), ConfirmOutcome::CannotCheck);
        for (code, _) in &codes {
            let outcome = refusal(Some(code));
            assert_ne!(outcome, ConfirmOutcome::Unavailable, "{code}");
            assert!(!matches!(outcome, ConfirmOutcome::Sent { .. }), "{code}");
        }
    }

    /// The owner's decision: biometrics only.
    #[test]
    fn biometrics_only_until_the_owner_decides() {
        const { assert!(!PHONE_CODE_ALLOWED) };
        assert_eq!(confirmation(), Confirmation::PhoneBiometrics);
    }

    /// A command that may have reached the home is never "nothing was
    /// sent"; everything that happened before sending is.
    #[test]
    fn a_command_that_may_have_run_is_never_said_unsent() {
        assert_eq!(
            sent_outcome(CommandSendError::NoAnswer),
            ConfirmOutcome::Unanswered
        );
        assert_eq!(
            sent_outcome(CommandSendError::TooOld),
            ConfirmOutcome::HomeTooOld
        );
        for before in [
            CommandSendError::NoHome,
            CommandSendError::Unreachable,
            CommandSendError::Busy,
            CommandSendError::Refused,
        ] {
            assert_eq!(sent_outcome(before), ConfirmOutcome::NotSent, "{before:?}");
        }
    }

    fn entry(role: PhoneRole, tie: Option<serde_json::Value>) -> HomeEntry {
        HomeEntry {
            home: vesta_link::client::Home {
                hub: vesta_link::SecretKey::from_bytes(&[7; 32]).public(),
                home_id: "id".to_owned(),
                home_name: "Home".to_owned(),
                role,
                expires_at: None,
                addrs: Vec::new(),
                lookup: None,
                relays: None,
            },
            name: None,
            added_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            tie,
        }
    }

    /// Before any prompt: a guest has nothing to confirm, a phone that
    /// joined before the tie is "not tied yet" (once at home, no PIN), and
    /// a tie this app cannot read counts as changed (the PIN), never as
    /// not tied.
    #[test]
    fn the_tie_decides_before_any_prompt() {
        assert_eq!(
            before_check(&entry(PhoneRole::Guest, None)),
            Err(ConfirmOutcome::NotAllowed)
        );
        assert_eq!(
            before_check(&entry(PhoneRole::Member, None)),
            Err(ConfirmOutcome::NotTied)
        );
        for unreadable in [
            serde_json::json!({ "kind": "a_newer_kind" }),
            serde_json::json!("damaged"),
            serde_json::json!({ "kind": "android_key", "alias": "a" }),
        ] {
            assert_eq!(
                before_check(&entry(PhoneRole::Admin, Some(unreadable.clone()))),
                Err(ConfirmOutcome::Changed),
                "{unreadable}"
            );
        }
        let tie = Tie::AndroidKey {
            alias: "vesta-confirm-x-1".to_owned(),
            sealed: "AQID".to_owned(),
        };
        let kept = serde_json::to_value(&tie).unwrap();
        assert_eq!(
            kept,
            serde_json::json!({ "kind": "android_key", "alias": "vesta-confirm-x-1", "sealed": "AQID" })
        );
        assert_eq!(before_check(&entry(PhoneRole::Member, Some(kept))), Ok(tie));
        let ios = serde_json::json!({ "kind": "ios_state", "state_hash": "AAEC" });
        assert_eq!(
            before_check(&entry(PhoneRole::Member, Some(ios))),
            Ok(Tie::IosState {
                state_hash: Some("AAEC".to_owned()),
                domain_state: None
            })
        );
    }

    /// iOS: every form both have must match, with at least one in common;
    /// a tie with nothing in common with what is read now has changed.
    #[test]
    fn the_biometry_state_must_be_the_one_kept() {
        assert!(same_state(Some("a"), Some("b"), Some("a"), Some("b")));
        assert!(same_state(Some("a"), None, Some("a"), Some("c")));
        assert!(same_state(None, Some("b"), Some("x"), Some("b")));
        assert!(!same_state(Some("a"), Some("b"), Some("a"), Some("c")));
        assert!(!same_state(Some("a"), None, Some("z"), None));
        // A tie of the older form only, read on a system that answers the
        // newer one only.
        assert!(!same_state(None, Some("b"), Some("a"), None));
        assert!(!same_state(None, None, Some("a"), Some("b")));
    }

    /// The home's refusals reach the page as they are, with the PIN's
    /// wait; anything else is "failed".
    #[test]
    fn the_homes_answer_to_a_tie() {
        assert_eq!(
            checked_outcome(PhoneCheckError::Refused {
                error: "pin_locked".to_owned(),
                retry_after: Some(30)
            }),
            TieOutcome::Refused {
                error: "pin_locked".to_owned(),
                retry_after: Some(30)
            }
        );
        assert_eq!(
            checked_outcome(PhoneCheckError::TooOld),
            TieOutcome::HomeTooOld
        );
        assert_eq!(
            checked_outcome(PhoneCheckError::NotSent),
            TieOutcome::Failed
        );
        assert_eq!(
            checked_outcome(PhoneCheckError::NoAnswer),
            TieOutcome::Failed
        );
    }

    #[test]
    fn the_prompt_is_one_short_line() {
        assert_eq!(
            clean_prompt("  Confirm it's you\n to open\u{7} it "),
            "Confirm it's you to open it"
        );
        assert_eq!(
            clean_prompt(&"a".repeat(500)).chars().count(),
            MAX_PROMPT_CHARS
        );
        // iOS stops the app on an empty sentence.
        assert_eq!(clean_prompt(" \n\u{7} "), PROMPT_FALLBACK);
    }
}
