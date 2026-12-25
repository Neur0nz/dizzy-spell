// The Android app around the window: GameActivity (androidx.games) loads the Rust library
// libdizzy_android.so, which `build.py` builds with cargo-ndk into app/src/main/jniLibs.
// Google's mirror of Maven Central comes before Central itself, which turns away build machines that
// share an address ("429 Too Many Requests").
pluginManagement {
    repositories {
        google()
        maven("https://maven-central.storage-download.googleapis.com/maven2/")
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        maven("https://maven-central.storage-download.googleapis.com/maven2/")
        mavenCentral()
    }
}
rootProject.name = "dizzy-spell"
include(":app")
