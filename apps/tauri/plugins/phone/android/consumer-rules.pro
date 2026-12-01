# Merged into the app's release build (R8). The wall tablet's Rust side
# calls these two methods through JNI by name (apps/tauri/src-tauri/src/hub/
# android_seal.rs, `com/usevesta/phone/KeySeal`): the class and the methods
# must keep their names, or a home started by its service could not open its
# own key.
-keep class com.usevesta.phone.KeySeal {
    public static byte[] sealHubKey(byte[]);
    public static byte[] openHubKey(byte[]);
}
