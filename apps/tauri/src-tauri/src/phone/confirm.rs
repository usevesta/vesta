//! The phone's own check before a sensitive command: opening or unlocking a
//! door, gate, garage or lock, or unlocking a charger (`AGENTS.md`, rule 8:
//! "biometric confirmation on mobile"; `away-from-home.md`, "Sensitive
//! commands").
//!
//! The page asks with `phone_confirm_command`: the sentence to show and the
//! command. On Android and iOS the app shows the system's own prompt
//! (Tauri's biometric plugin); only when the system says it is the person
//! does the app send the command itself
//! ([`PhoneProxy::send_confirmed_command`]), and the home's result goes back
//! to the page. Anything else, and nothing is sent: it fails closed. The
//! page never gets the plugin's own commands.
//!
//! - **Biometrics only, by default** ([`PHONE_CODE_ALLOWED`]): the phone's
//!   screen-lock code never stands in for its face or fingerprint here.
//!   - Android: a strong (Class 3) face or fingerprint, through a key in
//!     the Android Keystore that only that check unlocks
//!     (`biometric_cipher`); no "use PIN" button. A phone with only a weak
//!     (Class 2) face unlock cannot confirm.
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
//! - **Builds without the prompt** (a computer) answer
//!   [`ConfirmOutcome::Unavailable`], and the page asks on screen as
//!   before. The home can tell the difference (`vesta_core::Confirmation`).
//! - **What it is not:** the app's word. A copied key, or an app built to
//!   lie, can send the same header without any prompt; only a
//!   hardware-bound confirmation, which the home could verify, would close
//!   that (`away-from-home.md`, "What else changes").
//! - **Nor a check of whose face or finger it is.** Anyone who knows the
//!   phone's code can add a face or a finger of their own in the phone's
//!   settings (unless iOS's Stolen Device Protection or Android's Identity
//!   Check stops them), and that one then passes the prompt. Tying the
//!   check to the faces and fingers set up when the phone joined is the
//!   next step (`away-from-home.md`).
//! - **The sentence is the page's.** The page is the app's own (a home
//!   cannot put code in it); a page that was not could show one thing and
//!   send another. The hardware-bound confirmation signs the command
//!   itself.

// On a computer only `Unavailable` is ever answered: the rest is the
// phones' (Android and iOS builds, checked by their own clippy runs).
#![cfg_attr(not(mobile), allow(dead_code))]

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Runtime};
use vesta_core::{CommandRequest, CommandResult, Confirmation};
use vesta_link::proxy::{CommandSendError, HomeOnScreen, PhoneProxy};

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

/// How the phone's prompt confirms, with this build's policy.
pub const fn confirmation() -> Confirmation {
    if PHONE_CODE_ALLOWED {
        Confirmation::PhoneBiometricsOrCode
    } else {
        Confirmation::PhoneBiometrics
    }
}

/// What the plugin's rejection code says (`BiometricPlugin.kt`,
/// `BiometricPlugin.swift`: the same names on both). Anything unknown is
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

/// Asks the phone whether it is the person: `Ok` with how it confirmed,
/// or what to tell the page.
pub async fn check<R: Runtime>(
    app: &AppHandle<R>,
    prompt: String,
    cancel: String,
) -> Result<Confirmation, ConfirmOutcome> {
    #[cfg(mobile)]
    {
        let app = app.clone();
        let prompt = clean_prompt(&prompt);
        let cancel = clean_prompt(&cancel);
        // The plugin waits for the person on this thread; a prompt that
        // never answers sends nothing (a late "yes" is dropped).
        let asked =
            tauri::async_runtime::spawn_blocking(move || mobile::prompt(&app, prompt, cancel));
        match tokio::time::timeout(PROMPT_TIMEOUT, asked).await {
            Ok(Ok(Ok(()))) => Ok(confirmation()),
            Ok(Ok(Err(outcome))) => Err(outcome),
            Ok(Err(_)) | Err(_) => Err(ConfirmOutcome::CannotCheck),
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, prompt, cancel);
        Err(ConfirmOutcome::Unavailable)
    }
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

#[cfg(mobile)]
mod mobile {
    use tauri::plugin::mobile::PluginInvokeError;
    use tauri::{AppHandle, Runtime};
    use tauri_plugin_biometric::{AuthOptions, BiometricExt, Error};

    use super::{ConfirmOutcome, PHONE_CODE_ALLOWED, refusal};

    /// The system's prompt, waited for on this thread.
    pub(super) fn prompt<R: Runtime>(
        app: &AppHandle<R>,
        prompt: String,
        cancel: String,
    ) -> Result<(), ConfirmOutcome> {
        let biometric = app.biometric();
        if !PHONE_CODE_ALLOWED {
            // What the system says now (on iOS: as the app started), so that
            // a phone with nothing set up hears so rather than "cannot
            // check".
            let status = biometric
                .status()
                .map_err(|_| ConfirmOutcome::CannotCheck)?;
            if !status.is_available {
                return Err(refusal(status.error_code.as_deref()));
            }
        }
        let options = AuthOptions {
            allow_device_credential: PHONE_CODE_ALLOWED,
            cancel_title: Some(cancel),
            // iOS: an empty title hides "Enter Password" (the code), so
            // only Face ID or Touch ID can answer.
            fallback_title: (!PHONE_CODE_ALLOWED).then(String::new),
            // Android: the app's name above the sentence.
            title: Some("VESTA".to_owned()),
            subtitle: None,
            // Android: a face recognised still needs a tap on "Confirm".
            confirmation_required: Some(true),
            data_to_encrypt: None,
            data_to_decrypt: None,
        };
        let answered = if cfg!(target_os = "android") && !PHONE_CODE_ALLOWED {
            // A strong (Class 3) face or fingerprint only: the plugin's
            // plain check would also take a weak one.
            let options = AuthOptions {
                data_to_encrypt: Some("vesta".to_owned()),
                ..options
            };
            biometric.biometric_cipher(prompt, options).map(|_| ())
        } else {
            biometric.authenticate(prompt, options)
        };
        answered.map_err(|error| match error {
            Error::PluginInvoke(PluginInvokeError::InvokeRejected(response)) => {
                refusal(response.code.as_deref())
            }
            _ => ConfirmOutcome::CannotCheck,
        })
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
