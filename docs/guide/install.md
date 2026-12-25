# Installing

Every download is on the [releases page](https://github.com/Neur0nz/dizzy-spell/releases/latest).
None of them needs an administrator, and none installs a service.

## Windows

Windows 10 or later.

- **`DizzySpell-win-Setup.exe`** installs the window and the `dizzy` command line for you alone. It
  puts `dizzy` on your PATH, starts Dizzy Spell with Windows, and looks for a new version on GitHub
  once a day. Take it out again in Windows' own list of installed apps.
- **`dizzy-spell-windows.exe`** is the window alone, in one file: put it anywhere and run it. It
  does not update itself. `dizzy-windows.exe` is the command line in the same way.

The programs are not signed yet, so SmartScreen may warn about an unknown publisher the first time.

## Linux

x86-64, on X11 or Wayland.

- **`dizzy-spell-linux-x86_64.tar.gz`** has both programs and an installer:

  ```sh
  tar xzf dizzy-spell-linux-x86_64.tar.gz
  cd dizzy-spell-linux-x86_64
  ./install.sh
  ```

  It puts the programs in `~/.local/bin` and Dizzy Spell in the applications menu, with no root. Add
  `--dz` for the [folder jump](command-line.md#jumping-to-folders). Run a newer download's
  `install.sh` to update, and `./install.sh --uninstall` to take it out.
- **`dizzy-spell-linux`** is the window alone and `dizzy-linux` the command line: `chmod +x` the file
  and run it.

On Wayland a program cannot claim a shortcut by itself: bind `dizzy-spell --summon` to a key in your
desktop's shortcut settings.

## Android

There is an app, which you build yourself for now: see
[its readme](../../crates/android/README.md).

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
