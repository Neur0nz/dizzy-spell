#!/usr/bin/env python3
"""Build the Android app (APK), and optionally install, start and screenshot it.

Needs, on the machine that builds (Windows, Linux or macOS):
- Android Studio, or the Android SDK command-line tools, with an NDK installed
  (SDK Manager > SDK Tools > NDK (Side by side)). Found through ANDROID_HOME, else the usual
  SDK folder (%LOCALAPPDATA%\\Android\\Sdk, ~/Android/Sdk, ~/Library/Android/sdk).
- A JDK 17 or newer: JAVA_HOME, else the one Android Studio ships (jbr).
- rustup; this adds the Android targets and installs cargo-ndk if they are missing.

    python crates/android/build.py                  # APK for phone and emulator
    python crates/android/build.py --abi x86_64 --emulator Pixel_9 --run --shot shot.png
    python crates/android/build.py --install --run  # on the phone plugged in by USB

The Java code's unit tests (app/src/test) run before the APK is made; on their own, with no NDK:
`gradlew testDebugUnitTest` in this folder.

The APK is app/build/outputs/apk/<profile>/app-<profile>.apk, signed with this machine's debug key:
for installing by hand. A phone that has the released app refuses it until that one is uninstalled.
"""

import argparse
import glob
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
PACKAGE = 'io.github.neur0nz.dizzyspell'
ABIS = {'arm64-v8a': 'aarch64-linux-android', 'x86_64': 'x86_64-linux-android'}
WINDOWS = os.name == 'nt'


def say(*words):
    print('[android]', *words, flush=True)


def run(cmd, **kw):
    say('$', ' '.join(cmd))
    subprocess.run(cmd, check=True, **kw)


def sdk_dir():
    for var in ('ANDROID_HOME', 'ANDROID_SDK_ROOT'):
        if os.environ.get(var) and os.path.isdir(os.environ[var]):
            return os.environ[var]
    home = os.path.expanduser('~')
    for guess in (os.path.join(os.environ.get('LOCALAPPDATA', ''), 'Android', 'Sdk'),
                  os.path.join(home, 'Android', 'Sdk'),
                  os.path.join(home, 'Library', 'Android', 'sdk')):
        if os.path.isdir(guess):
            return guess
    sys.exit('No Android SDK: install Android Studio, or set ANDROID_HOME')


def ndk_dir(sdk):
    for var in ('ANDROID_NDK_HOME', 'ANDROID_NDK_ROOT'):
        if os.environ.get(var) and os.path.isdir(os.environ[var]):
            return os.environ[var]
    found = sorted(glob.glob(os.path.join(sdk, 'ndk', '*')),
                   key=lambda p: [int(x) if x.isdigit() else 0
                                  for x in os.path.basename(p).split('.')])
    if not found:
        sys.exit('No NDK: Android Studio > SDK Manager > SDK Tools > NDK (Side by side)')
    return found[-1]


def java_home():
    if os.environ.get('JAVA_HOME'):
        return os.environ['JAVA_HOME']
    for guess in (r'C:\Program Files\Android\Android Studio\jbr',
                  '/opt/android-studio/jbr',
                  os.path.expanduser('~/android-studio/jbr'),
                  '/Applications/Android Studio.app/Contents/jbr/Contents/Home'):
        if os.path.isdir(guess):
            return guess
    return None  # java on PATH, if any


def tool(sdk, *parts):
    path = os.path.join(sdk, *parts)
    return path + ('.exe' if WINDOWS else '')


def build(args, env):
    targets = [ABIS[a] for a in args.abi]
    installed = subprocess.run(['rustup', 'target', 'list', '--installed'],
                               capture_output=True, text=True).stdout.split()
    missing = [t for t in targets if t not in installed]
    if missing:
        run(['rustup', 'target', 'add', *missing], cwd=ROOT)
    if subprocess.run(['cargo', 'ndk', '--version'], capture_output=True,
                      cwd=ROOT).returncode != 0:
        run(['cargo', 'install', 'cargo-ndk', '--locked'], cwd=ROOT)
    libs = os.path.join(HERE, 'app', 'src', 'main', 'jniLibs')
    shutil.rmtree(libs, ignore_errors=True)
    cmd = ['cargo', 'ndk', '--platform', '26', '-o', libs]
    for a in args.abi:
        cmd += ['-t', a]
    cmd += ['build', '-p', 'dizzy-android']
    if args.profile == 'release':
        cmd.append('--release')
    run(cmd, cwd=ROOT, env=env)
    gradlew = os.path.join(HERE, 'gradlew.bat' if WINDOWS else 'gradlew')
    # Gradle makes unit tests for the debug build only; they test the same code.
    run([gradlew, '--no-daemon', 'testDebugUnitTest', f'assemble{args.profile.capitalize()}'],
        cwd=HERE, env=env)
    apk = os.path.join(HERE, 'app', 'build', 'outputs', 'apk', args.profile,
                       f'app-{args.profile}.apk')
    say('APK:', apk, f'({os.path.getsize(apk) / 2**20:.1f} MiB)')
    return apk


def start_emulator(sdk, name):
    emulator = tool(sdk, 'emulator', 'emulator')
    if not name:
        avds = subprocess.run([emulator, '-list-avds'], capture_output=True,
                              text=True).stdout.split()
        if not avds:
            sys.exit('No emulator: make one in Android Studio > Device Manager')
        name = avds[0]
    say('starting emulator', name)
    subprocess.Popen([emulator, '-avd', name, '-no-snapshot-save', '-no-boot-anim'],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def wait_booted(adb):
    run([adb, 'wait-for-device'])
    for _ in range(180):
        got = subprocess.run([adb, 'shell', 'getprop', 'sys.boot_completed'],
                             capture_output=True, text=True).stdout.strip()
        if got == '1':
            return
        time.sleep(2)
    sys.exit('The device did not finish starting in 6 minutes')


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--abi', nargs='+', choices=list(ABIS), default=list(ABIS))
    p.add_argument('--profile', choices=['release', 'debug'], default='release')
    p.add_argument('--no-build', action='store_true', help='use the APK built last')
    p.add_argument('--emulator', nargs='?', const='', metavar='AVD',
                   help='start this emulator (default: the first one) before installing')
    p.add_argument('--install', action='store_true')
    p.add_argument('--run', action='store_true', help='install, grant file access, start')
    p.add_argument('--shot', metavar='PNG', help='after --run, wait and save a screenshot')
    p.add_argument('--wait', type=float, default=8, help='seconds before the screenshot')
    p.add_argument('--log', metavar='TXT', help='after --run, save the app\'s log here')
    args = p.parse_args()

    sdk = sdk_dir()
    env = dict(os.environ, ANDROID_HOME=sdk, ANDROID_NDK_HOME=ndk_dir(sdk))
    if java_home():
        env['JAVA_HOME'] = java_home()
    apk = os.path.join(HERE, 'app', 'build', 'outputs', 'apk', args.profile,
                       f'app-{args.profile}.apk') if args.no_build else build(args, env)

    adb = tool(sdk, 'platform-tools', 'adb')
    if args.emulator is not None:
        start_emulator(sdk, args.emulator)
    if args.emulator is not None or args.install or args.run:
        wait_booted(adb)
        run([adb, 'install', '-r', apk])
    if args.run:
        # What the app asks for at its first start, granted here so that a test run indexes.
        subprocess.run([adb, 'shell', 'appops', 'set', '--uid', PACKAGE,
                        'MANAGE_EXTERNAL_STORAGE', 'allow'])
        subprocess.run([adb, 'logcat', '-c'])
        run([adb, 'shell', 'am', 'start', '-W', '-n', f'{PACKAGE}/.MainActivity'])
        time.sleep(args.wait)
        if args.shot:
            with open(args.shot, 'wb') as f:
                f.write(subprocess.run([adb, 'exec-out', 'screencap', '-p'],
                                       capture_output=True, check=True).stdout)
            say('screenshot:', args.shot)
        if args.log:
            with open(args.log, 'w', encoding='utf-8') as f:
                f.write(subprocess.run([adb, 'logcat', '-d', '-v', 'time'],
                                       capture_output=True, text=True,
                                       errors='replace').stdout)
            say('log:', args.log)


if __name__ == '__main__':
    main()
