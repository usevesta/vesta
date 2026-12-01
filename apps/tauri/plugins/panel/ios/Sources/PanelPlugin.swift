// The panel window on iOS and iPadOS. Called from Rust only
// (`tauri-plugin-vesta-panel`); the plugin has no permissions, so the page
// cannot reach these commands.
//
// The safe area needs nothing here: with the page's `viewport-fit=cover`,
// WKWebView lays the page out under the status bar, the Dynamic Island and
// the home indicator and reports them in `env(safe-area-inset-*)` by
// itself (measured in the simulator, README "iOS and iPadOS"). Android's
// WebView does not, hence its `SafeArea.kt`.
//
// The phone's face or fingerprint check before a sensitive command, tied to
// what was set up when the phone joined each home (`away-from-home.md`,
// section 3): `confirmBiometry` shows the system's prompt (Face ID or
// Touch ID only, "Enter Password" hidden) and answers the biometry state
// read from that same check; `biometryState` answers it without a prompt.
// Rust keeps the state at joining and compares it on each check
// (`phone/confirm.rs`). Apple's headers: "If biometric database was
// modified (fingers, faces were removed or added), `stateHash` data will
// change." Tauri's biometric plugin cannot read it.
//
// The phone's vibration as the doorbell's notice shows with VESTA open
// (`web/src/live/phone-doorbell.ts`): `vibrate`, two brief vibrations.
// Apple: `kSystemSoundID_Vibrate` with `AudioServicesPlayAlertSound`
// invokes "a brief vibration"; a device without one does nothing. No
// sound: "System-supplied alert sounds and system-supplied user-interface
// sound effects are not available to your iOS application." When the app
// records sound some day (the doorbell's two-way audio), mind Apple's note
// on that call: the device "does not vibrate if your app's audio session
// is configured with the playAndRecord or record audio session category".

import AudioToolbox
import LocalAuthentication
import Tauri
import UIKit

struct KeepScreenOnArgs: Decodable {
  let on: Bool
}

struct ConfirmBiometryArgs: Decodable {
  /// The sentence the prompt shows, and its cancel button.
  let prompt: String
  let cancel: String
}

class PanelPlugin: Plugin {
  /// The idle timer: while it is off, the screen does not dim and lock by
  /// itself. iOS only honours it while the app is in the foreground, and
  /// it needs no permission.
  ///
  /// Answers at once and changes the flag on the main thread (UIKit's)
  /// right after, in the order the calls came. Tauri runs this on its own
  /// queue while Rust waits for the answer, on the main thread for the
  /// app's synchronous commands: waiting for the main thread here would
  /// never end.
  @objc public func setKeepScreenOn(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(KeepScreenOnArgs.self)
    DispatchQueue.main.async {
      UIApplication.shared.isIdleTimerDisabled = args.on
    }
    invoke.resolve()
  }

  /// Two brief vibrations, a moment apart: a "ding-dong". Answers at once.
  @objc public func vibrate(_ invoke: Invoke) throws {
    AudioServicesPlayAlertSoundWithCompletion(kSystemSoundID_Vibrate) {
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
        AudioServicesPlayAlertSound(kSystemSoundID_Vibrate)
      }
    }
    invoke.resolve()
  }

  /// What is set up now, without a prompt: `{"stateHash": base64?,
  /// "domainState": base64?}`, or a rejection naming why no check can be
  /// made (`biometryNotEnrolled`, `biometryNotAvailable`, `passcodeNotSet`,
  /// `biometryLockout`).
  @objc public func biometryState(_ invoke: Invoke) throws {
    let context = LAContext()
    var error: NSError?
    if context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error) {
      invoke.resolve(Self.states(of: context))
    } else {
      Self.refuse(invoke, error)
    }
  }

  /// The system's prompt, Face ID or Touch ID only, then the state read
  /// from that same check (as `biometryState`). Rejects with the reason's
  /// name (`userCancel`, `authenticationFailed`, …).
  @objc public func confirmBiometry(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(ConfirmBiometryArgs.self)
    let context = LAContext()
    // An empty title hides "Enter Password": the code never answers.
    context.localizedFallbackTitle = ""
    context.localizedCancelTitle = args.cancel
    context.touchIDAuthenticationAllowableReuseDuration = 0
    var error: NSError?
    guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error)
    else {
      Self.refuse(invoke, error)
      return
    }
    context.evaluatePolicy(
      .deviceOwnerAuthenticationWithBiometrics, localizedReason: args.prompt
    ) { success, error in
      if success {
        invoke.resolve(Self.states(of: context))
      } else {
        Self.refuse(invoke, error)
      }
    }
  }

  /// Both forms when the system has both: `domainState.biometry.stateHash`
  /// (iOS 18 and later) and `evaluatedPolicyDomainState` (older, still
  /// answered), so a phone tied before an update still compares.
  private static func states(of context: LAContext) -> JsonObject {
    var answer: JsonObject = [:]
    if #available(iOS 18.0, *) {
      if let hash = context.domainState.biometry.stateHash {
        answer["stateHash"] = hash.base64EncodedString()
      }
    }
    if let legacy = context.evaluatedPolicyDomainState {
      answer["domainState"] = legacy.base64EncodedString()
    }
    return answer
  }

  /// The same names Rust reads for Android (`phone/confirm.rs`, `refusal`).
  private static func refuse(_ invoke: Invoke, _ error: Error?) {
    let name: String
    switch (error as? LAError)?.code {
    case .userCancel?: name = "userCancel"
    case .systemCancel?: name = "systemCancel"
    case .appCancel?: name = "appCancel"
    case .userFallback?: name = "userFallback"
    case .authenticationFailed?: name = "authenticationFailed"
    case .biometryLockout?: name = "biometryLockout"
    case .biometryNotEnrolled?: name = "biometryNotEnrolled"
    case .biometryNotAvailable?: name = "biometryNotAvailable"
    case .passcodeNotSet?: name = "passcodeNotSet"
    case .invalidContext?: name = "invalidContext"
    case .notInteractive?: name = "notInteractive"
    default: name = "unknown"
    }
    invoke.reject(name, code: name)
  }
}

@_cdecl("init_plugin_vesta_panel")
func initPlugin() -> Plugin {
  return PanelPlugin()
}
