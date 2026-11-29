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
}
