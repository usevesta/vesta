// swift-tools-version:5.3
// The panel's native side on iOS and iPadOS, a static library linked into
// the app by the plugin's build script (`tauri_plugin::Builder::ios_path`).
// `.tauri/tauri-api` is Tauri's Swift API, copied next to this folder by
// that build script (not committed).

import PackageDescription

let package = Package(
  name: "tauri-plugin-vesta-panel",
  platforms: [
    .iOS(.v13)
  ],
  products: [
    .library(
      name: "tauri-plugin-vesta-panel",
      type: .static,
      targets: ["tauri-plugin-vesta-panel"])
  ],
  dependencies: [
    .package(name: "Tauri", path: "../.tauri/tauri-api")
  ],
  targets: [
    .target(
      name: "tauri-plugin-vesta-panel",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources")
  ]
)
