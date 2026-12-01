import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.usevesta.phone"
    compileSdk = 36

    defaultConfig {
        minSdk = 24
        // KeySeal's methods the wall tablet calls through JNI keep their names.
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

dependencies {
    // Tauri's Android library; the plugin's build script copies it into `.tauri/`.
    implementation(project(":tauri-android"))
    // `AppCompatActivity` in the plugin's lifecycle callbacks. Tauri's
    // library uses it but does not export it; the app already ships this
    // exact version.
    implementation("androidx.appcompat:appcompat:1.7.1")

    // The face or fingerprint prompt before a sensitive command, tied to
    // the home's own Keystore key (ConfirmTie.kt): the same version Tauri's
    // biometric plugin shipped before (Apache-2.0, AndroidX).
    implementation("androidx.biometric:biometric:1.1.0")

    // The app's own scanner (CodeScanner.kt, QrReader.kt): the camera and
    // its frames, the same CameraX version Tauri's barcode-scanner plugin
    // ships (Apache-2.0, AndroidX), and ZXing's decoder (Apache-2.0, plain
    // Java, no dependencies; `../reader-tests` uses the same version).
    val camerax = "1.5.1"
    implementation("androidx.camera:camera-core:$camerax")
    implementation("androidx.camera:camera-camera2:$camerax")
    implementation("androidx.camera:camera-lifecycle:$camerax")
    implementation("androidx.camera:camera-view:$camerax")
    implementation("com.google.zxing:core:3.5.3")

    // SystemReader.kt asks whether Google's scanner can read right now. It
    // compiles against Google's classes without bringing them: the
    // barcode-scanner plugin ships them (this exact version). Goes with it.
    compileOnly("com.google.android.gms:play-services-mlkit-barcode-scanning:18.1.0")

    // Only so that Android merges this plugin's manifest before the
    // barcode-scanner plugin's (a library's manifest outranks those of its
    // dependencies): there, `android:required="false"` on the camera wins
    // over that plugin's required one (AndroidManifest.xml). The plugin is
    // in the app anyway; this adds nothing to it. Goes with it.
    rootProject.findProject(":tauri-plugin-barcode-scanner")?.let { runtimeOnly(it) }
}
