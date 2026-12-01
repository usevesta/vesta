// The app's own code reader (`../android/src/main/java/QrReader.kt`) tested
// on a computer: plain JVM, no Android, no phone. CI runs it with the
// Android project's Gradle wrapper (`.github/workflows/ci.yml`):
//
//   apps/tauri/src-tauri/gen/android/gradlew -p apps/tauri/plugins/phone/reader-tests test
//
// The versions are the ones the app's Android build uses: the same Kotlin
// as `gen/android/build.gradle.kts`, the same ZXing as the plugin.

import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.dsl.KotlinJvmProjectExtension

buildscript {
    repositories {
        mavenCentral()
    }
    dependencies {
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.10")
    }
}

apply(plugin = "org.jetbrains.kotlin.jvm")

repositories {
    mavenCentral()
}

configure<KotlinJvmProjectExtension> {
    jvmToolchain(17)
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
        allWarningsAsErrors.set(true)
    }
    // Only the reader itself and the radio's rules: the rest of the plugin
    // is Android.
    sourceSets.getByName("main").kotlin.apply {
        setSrcDirs(listOf("../android/src/main/java"))
        include("QrReader.kt", "RadioRules.kt")
    }
}

dependencies {
    // Keep in sync with `../android/build.gradle.kts`.
    "implementation"("com.google.zxing:core:3.5.3")
    "testImplementation"("junit:junit:4.13.2")
}

tasks.withType<Test>().configureEach {
    // The limits each test finds are printed: `pairing.md` quotes them.
    testLogging {
        showStandardStreams = true
        events("passed", "failed")
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
    systemProperty("java.awt.headless", "true")
}
