# Merged into the app's release build (R8). NativeHome's methods are
# implemented in the app's Rust library under their Java names
# (`Java_com_usevesta_panel_NativeHome_*`, apps/tauri/src-tauri/src/entry.rs):
# the class and those methods must keep their names.
-keepclasseswithmembernames,includedescriptorclasses class com.usevesta.panel.NativeHome {
    native <methods>;
}
