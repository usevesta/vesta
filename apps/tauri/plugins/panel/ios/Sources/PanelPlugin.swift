// The panel window on iOS and iPadOS. Called from Rust only
// (`tauri-plugin-vesta-panel`); the plugin has no permissions, so the page
// cannot reach these commands.
//
// The safe area needs nothing here: with the page's `viewport-fit=cover`,
// WKWebView lays the page out under the status bar, the Dynamic Island and
// the home indicator and reports them in `env(safe-area-inset-*)` by
// itself (measured in the simulator, README "iOS and iPadOS"). Android's
// WebView does not, hence its `SafeArea.kt`.

import Tauri
import UIKit

struct KeepScreenOnArgs: Decodable {
  let on: Bool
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
}

@_cdecl("init_plugin_vesta_panel")
func initPlugin() -> Plugin {
  return PanelPlugin()
}
