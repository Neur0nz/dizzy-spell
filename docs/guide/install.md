# Installing

Every download is on the [releases page](https://github.com/Neur0nz/dizzy-spell/releases/latest).
None of them installs a service, and only the `.rpm` needs an administrator.

**Settings > About**, at the bottom, says which version you have. On Windows and Linux, "Check for
updates" there asks GitHub whether there is a newer one.

## Windows

Windows 10 or later.

- **`DizzySpell-win-Setup.exe`** installs the window and the `dizzy` command line for you alone. It
  puts `dizzy` on your PATH, starts Dizzy Spell with Windows, and looks for a new version on GitHub
  once a day: it is downloaded in the background and goes in when Dizzy Spell next quits or starts,
  or at once with "Restart now" in Settings > About. Take it out again in Windows' own list of
  installed apps.
- **`dizzy-spell-windows.exe`** is the window alone, in one file: put it anywhere and run it. It
  does not update itself. `dizzy-windows.exe` is the command line in the same way. To carry your
  settings and index with it, on a USB stick or a network drive, see
  [a portable copy](files.md#a-portable-copy).

The programs are not signed yet, so SmartScreen may warn about an unknown publisher the first time.

## Linux

x86-64, on X11 or Wayland, with glibc 2.35 or later: Fedora 36, Ubuntu 22.04, Debian 12 and
anything newer.

- **`dizzy-spell-linux-x86_64.rpm`** is for Fedora. Run the same line with a newer download to
  update:

  ```sh
  sudo dnf install ./dizzy-spell-linux-x86_64.rpm
  ```

  `sudo dnf remove dizzy-spell` takes it out again.
- **`dizzy-spell-linux-x86_64.tar.gz`** is for any other system. It has both programs and an
  installer:

  ```sh
  tar xzf dizzy-spell-linux-x86_64.tar.gz
  cd dizzy-spell-linux-x86_64
  ./install.sh
  ```

  It puts the programs in `~/.local/bin` and Dizzy Spell in the applications menu, with no root. Add
  `--dz` for the [folder jump](command-line.md#jumping-to-folders). Run a newer download's
  `install.sh` to update, and `./install.sh --uninstall` to take it out.

  Every desktop has the libraries the window needs. A bare Debian or Ubuntu may not:
  `sudo apt install libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0`.
- **`dizzy-spell-linux`** is the window alone and `dizzy-linux` the command line: `chmod +x` the file
  and run it.

On Wayland a program cannot claim a shortcut by itself: bind `dizzy-spell --summon` to a key in your
desktop's shortcut settings.

## Android

Android 8 or later, on a 64-bit ARM phone or tablet, which is nearly all of them.

Open **`dizzy-spell-android-arm64.apk`** on the phone. Android asks once whether your browser or file
manager may install apps. The app then asks for access to all files, since it can only find what it
may see. To update, open a newer download: your index and settings stay. The app has no internet
permission, so nothing it reads can leave the phone; Settings > About opens the newest release in your
browser.

If you built the app yourself before, uninstall that one first: Android takes an update only with
the same signature. [Its readme](../../crates/android/README.md) says how to build it.

## From source

Install [rustup](https://rustup.rs), then:

```sh
git clone https://github.com/Neur0nz/dizzy-spell
cd dizzy-spell
cargo build --release -p dizzy-ui -p cli
```

The window is `target/release/dizzy-spell` and the command line `target/release/dizzy`.
[CONTRIBUTING.md](../../CONTRIBUTING.md#build) says what else a Linux system needs for it.

## The first start

Dizzy Spell reads your home folder, and you can search while it reads. [The window](window.md) says
what is where; Settings > Folders adds other drives and folders. Uninstalling leaves your index,
history and settings: [where things are kept](files.md) lists the folders to delete.
