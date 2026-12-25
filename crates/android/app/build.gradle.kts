plugins {
    id("com.android.application")
}

// The version every program says, from the root Cargo.toml; 1.2.3 is version code 10203.
val appVersion = rootDir.resolve("../../Cargo.toml").readLines()
    .first { it.startsWith("version = ") }.substringAfter('"').substringBefore('"')
val appVersionCode = appVersion.substringBefore('-').split('.')
    .fold(0) { code, part -> code * 100 + part.toInt() }

android {
    namespace = "io.github.neur0nz.dizzyspell"
    compileSdk = 36

    defaultConfig {
        applicationId = "io.github.neur0nz.dizzyspell"
        // Android 8: inotify on shared storage, and GameActivity's floor with room to spare.
        minSdk = 26
        targetSdk = 36
        versionCode = appVersionCode
        versionName = appVersion
        // The ABIs build.py builds: phones (arm64) and the emulator on a PC (x86_64).
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // For installing by hand. The release workflow signs its build again, with the
            // release key (.github/workflows/release.yml).
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            // The library is stored uncompressed in the APK and loaded from it in place, not
            // copied out at install (what the manifest's extractNativeLibs="false" used to say).
            useLegacyPackaging = false
            // Packaged as cargo-ndk built it (cargo-ndk 4 no longer strips): the release
            // profile already leaves out debug info (Rust's default `strip = "debuginfo"`),
            // and the symbols that stay name the Rust frames of a native crash in logcat.
            keepDebugSymbols += "**/libdizzy_android.so"
        }
    }
}

dependencies {
    // The version android-activity 0.6 is written against (its README); do NOT enable the
    // library's prefab C++ glue: android-activity brings its own.
    implementation("androidx.games:games-activity:4.4.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    // OnBackPressedCallback's predictive back steps (handleOnBackProgressed), from 1.8.
    implementation("androidx.activity:activity:1.10.1")
    implementation("androidx.core:core:1.16.0")
    testImplementation("junit:junit:4.13.2")
}
