// The Android app around the window: GameActivity (androidx.games) loads the Rust library
// libdizzy_android.so, which `build.py` builds with cargo-ndk into app/src/main/jniLibs.
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}
rootProject.name = "dizzy-spell"
include(":app")
