import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "org.usevesta.panel"
    compileSdk = 36

    defaultConfig {
        minSdk = 24
        // Keeps the names the app's Rust library implements (NativeHome).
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
    // `AppCompatActivity` and `ActivityResult` in the plugin's lifecycle and
    // activity-result callbacks. Tauri's library uses them but does not
    // export them; the app already ships this exact version.
    implementation("androidx.appcompat:appcompat:1.7.1")
    // KeySeal.kt, which seals the phone's keys and the wall tablet's own key
    // alike: compiled against here, not brought in (the app ships the phone
    // plugin in every build, the wall tablet's included). `compileOnly`
    // also leaves the order in which the plugins' manifests merge as it is.
    compileOnly(project(":tauri-plugin-vesta-phone"))
}
