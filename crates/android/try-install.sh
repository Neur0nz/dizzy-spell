#!/bin/bash
# Install a release's APK on the emulator that is running, let it index, and take a picture.
#
#   try-install.sh dizzy-spell-android-arm64.apk shot.png
set -euo pipefail

apk=$1
shot=$2
app=io.github.neur0nz.dizzyspell

adb install "$apk"
adb shell appops set --uid "$app" MANAGE_EXTERNAL_STORAGE allow
adb shell appops get "$app" MANAGE_EXTERNAL_STORAGE
adb shell "mkdir -p /sdcard/Documents; echo > '/sdcard/Documents/quarterly otter report.txt'"
adb logcat -c
adb shell am start -W -n "$app/.MainActivity"
sleep 30
pid=$(adb shell pidof "$app") || { adb logcat -d | tail -n 200; echo "the app closed by itself" >&2; exit 1; }
# A search as another app would hand it over.
adb shell am start -W -a "$app.SEARCH" -n "$app/.MainActivity" --es query "otter"
sleep 10
adb exec-out screencap -p > "$shot"
[ "$(adb shell pidof "$app")" = "$pid" ] || { adb logcat -d | tail -n 200; echo "the app restarted" >&2; exit 1; }
adb uninstall "$app"
