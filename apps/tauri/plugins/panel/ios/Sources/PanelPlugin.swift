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
// The path the system uses (the Network framework's `NWPathMonitor`), so
// the phone knows when it is on mobile data, as Android's `NetworkWatch.kt`
// does: `watchNetwork` starts the monitors on a queue of its own (never the
// main thread) and answers the path once the system first said it; each
// change that matters is sent as a `panel` event. Beside the path in use,
// one monitor each for Wi-Fi and Ethernet tells whether such a network is
// joined at all, used or not (a Wi-Fi with no internet, while iOS carries
// the traffic over mobile data), as Android's second callback does. Only
// facts leave this file (which kinds of interface the path uses and has,
// whether it is usable, whether it costs), never an address; Rust turns
// them into the kind of network (`NetworkPath::class`).
//
// The phone's vibration as the doorbell's notice shows with VESTA on
// screen (`web/src/phone/doorbell.ts`): `vibrate`, two brief vibrations.
// Apple: `kSystemSoundID_Vibrate` with `AudioServicesPlayAlertSound`
// invokes "a brief vibration" on an iPhone ("On the iPod touch, does
// nothing"); Apple documents nothing more on which of the phone's settings
// silence it. No sound: the phone's own alert sounds are not for apps
// ("System-supplied alert sounds and system-supplied user-interface sound
// effects are not available to your iOS application"), so a sound would be
// one of VESTA's own, a choice for later. When the app
// records sound some day (the doorbell's two-way audio), mind Apple's note
// on that call: the device "does not vibrate if your app's audio session
// is configured with the playAndRecord or record audio session category".

import AudioToolbox
import LocalAuthentication
import Network
import Tauri
import UIKit

struct KeepScreenOnArgs: Decodable {
  let on: Bool
}

/// What the path monitor says of the path in use: `NetworkPath` in Rust.
struct NetworkPathFacts: Encodable {
  let satisfied: Bool
  let usesWifi: Bool
  let usesWired: Bool
  let usesCellular: Bool
  let usesOther: Bool
  let hasWifi: Bool
  let hasWired: Bool
  let hasCellular: Bool
  let expensive: Bool

  /// `path`: the path in use; `wifi` and `wired`: the paths of the
  /// monitors kept to Wi-Fi and to Ethernet, usable when such a network is
  /// joined, whether or not the path in use goes through it.
  init(_ path: NWPath, wifi: NWPath?, wired: NWPath?) {
    let has = { (type: NWInterface.InterfaceType) in
      path.availableInterfaces.contains { $0.type == type }
    }
    satisfied = path.status == .satisfied
    usesWifi = path.usesInterfaceType(.wifi)
    usesWired = path.usesInterfaceType(.wiredEthernet)
    usesCellular = path.usesInterfaceType(.cellular)
    usesOther = path.usesInterfaceType(.other)
    hasWifi = has(.wifi) || wifi?.status == .satisfied
    hasWired = has(.wiredEthernet) || wired?.status == .satisfied
    hasCellular = has(.cellular)
    expensive = path.isExpensive
  }

  /// What decides the kind of network (`NetworkPath::class`), to send
  /// only what matters: a signal of mobile data coming and going while on
  /// Wi-Fi is no change.
  var decides: String {
    "\(satisfied) \(usesWifi) \(usesWired) \(usesCellular) \(hasWifi) \(hasWired)"
  }
}

/// The `panel` event for a change of path (`PanelEvent::NetworkPath`).
struct NetworkPathEvent: Encodable {
  let kind = "network_path"
  let path: NetworkPathFacts
}

/// `watchNetwork`'s answer: the path now.
struct NetworkPathAnswer: Encodable {
  let path: NetworkPathFacts
}

struct ConfirmBiometryArgs: Decodable {
  /// The sentence the prompt shows, and its cancel button.
  let prompt: String
  let cancel: String
}

class PanelPlugin: Plugin {
  /// The path monitor's queue: its answers, what it last sent, and the
  /// events sent from it. Never the main thread.
  private let networkQueue = DispatchQueue(label: "com.usevesta.panel.network")
  /// The path in use, and the paths kept to Wi-Fi and to Ethernet.
  private var monitor: NWPathMonitor?
  private var wifiMonitor: NWPathMonitor?
  private var wiredMonitor: NWPathMonitor?
  /// The path in use has had its first update: before it, `currentPath`
  /// is an empty, unusable one.
  private var firstUpdate = false
  /// `watchNetwork` calls waiting for that first update.
  private var waiting: [Invoke] = []
  /// What was last sent, to send only changes: what decides the kind, and
  /// which Wi-Fi or Ethernet is in use (its interface and gateways, which
  /// tell one Wi-Fi from another). Kept here, never sent.
  private var lastPath: String?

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

  /// Starts the monitors, once, and answers the path: `{"path": {…}}`,
  /// as soon as the system first said it (at most half a second: then as
  /// it is). Rust calls it after registering its `panel` listener, so the
  /// listeners Tauri keeps are only read once events flow, and before the
  /// phone first tries its home, so that try knows the network. Answers
  /// from the monitors' queue: nothing here waits for the main thread.
  @objc public func watchNetwork(_ invoke: Invoke) throws {
    networkQueue.async {
      if let monitor = self.monitor, self.firstUpdate {
        invoke.resolve(NetworkPathAnswer(path: self.facts(monitor)))
        return
      }
      self.waiting.append(invoke)
      guard self.monitor == nil else {
        return
      }
      let monitor = NWPathMonitor()
      monitor.pathUpdateHandler = { [weak self] _ in
        self?.firstUpdate = true
        self?.pathsChanged()
      }
      let wifi = NWPathMonitor(requiredInterfaceType: .wifi)
      wifi.pathUpdateHandler = { [weak self] _ in self?.pathsChanged() }
      let wired = NWPathMonitor(requiredInterfaceType: .wiredEthernet)
      wired.pathUpdateHandler = { [weak self] _ in self?.pathsChanged() }
      self.monitor = monitor
      self.wifiMonitor = wifi
      self.wiredMonitor = wired
      wifi.start(queue: self.networkQueue)
      wired.start(queue: self.networkQueue)
      monitor.start(queue: self.networkQueue)
      self.networkQueue.asyncAfter(deadline: .now() + 0.5) { [weak self] in
        self?.answerWaiting()
      }
    }
  }

  /// The facts now, from the path in use and the Wi-Fi and Ethernet
  /// monitors (on their queue).
  private func facts(_ monitor: NWPathMonitor) -> NetworkPathFacts {
    NetworkPathFacts(
      monitor.currentPath, wifi: wifiMonitor?.currentPath, wired: wiredMonitor?.currentPath)
  }

  private func answerWaiting() {
    guard let monitor = monitor, !waiting.isEmpty else {
      return
    }
    let answer = NetworkPathAnswer(path: facts(monitor))
    for invoke in waiting {
      invoke.resolve(answer)
    }
    waiting.removeAll()
  }

  /// On the monitors' queue: answers who waits, then sends the path when
  /// what decides its kind, or which Wi-Fi or Ethernet it uses, changed.
  private func pathsChanged() {
    guard firstUpdate, let monitor = monitor else {
      return
    }
    answerWaiting()
    let path = monitor.currentPath
    let facts = facts(monitor)
    let local = path.availableInterfaces
      .filter { ($0.type == .wifi || $0.type == .wiredEthernet) && path.usesInterfaceType($0.type) }
      .map { $0.name }
    let seen = "\(facts.decides) \(local) \(local.isEmpty ? "" : "\(path.gateways)")"
    if seen == lastPath {
      return
    }
    lastPath = seen
    do {
      try trigger("panel", data: NetworkPathEvent(path: facts))
    } catch {
      Logger.error("cannot send the network path: \(error)")
    }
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
