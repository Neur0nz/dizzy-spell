# Where things are kept

The index is saved under `%LOCALAPPDATA%\dizzy-spell\index` on Windows and
`$XDG_DATA_HOME/dizzy-spell/index` (or `~/.local/share/dizzy-spell/index`) on Linux. It is a
cache: delete it and it is rebuilt. Your usage history (`usage.tsv`) sits beside it and never
leaves your machine.

Your settings, with the places you index (`indexing.conf`) and the memory limit
(`memory.conf`), are in `%APPDATA%\dizzy-spell` on Windows and `$XDG_CONFIG_HOME/dizzy-spell`
(or `~/.config/dizzy-spell`) on Linux.

Nothing is written on your network shares, unless you turn on
[sharing their listings](network-shares.md#several-computers-on-one-share): then a folder
`.dizzy-spell-shared` on each holds the list of its files.

## The index on another drive

**Settings > Memory > Index folder** keeps the index in a folder you choose, from the next start on.
It may be on a network drive. There the index is held in memory while Dizzy Spell runs, whatever
the storage setting, so searches do not wait on the network. They go on while the drive is away, and
so does following changes; what changes meanwhile is saved once it is back. (An index built afresh while the drive
is away stays in memory until the next start; the status says so.) Each computer has a folder of its own in the one chosen,
named after the computer and you. If the drive is not connected yet when Dizzy Spell starts, it
waits for it.

Whoever can open the folder can read the names of your files in the index.

## A portable copy

Make a folder named `dizzy-spell-data` beside the program, and Dizzy Spell keeps everything in it:
settings, index and history. Nothing goes to the folders above. That works on a USB stick and on a
network drive. With `DizzySpell-win-Portable.zip` from the releases page, put it beside
`Update.exe`, not in `current`, which updates replace.

Your settings go with you to every computer. What is a computer's own stays apart in the same
folder: its index, the folders it indexes or keeps ready to search inside, its memory limit and its
history. So two computers can
run the same copy at the same time. The `dizzy` command line uses the folder too when it is beside
it.

Dizzy Spell still uses the computer's temporary folder, and "Start with Windows" and `dizzy init`
still change that computer when you ask for them.

On Windows the program is loaded into memory as it starts from a network drive or a USB stick, so it
goes on when that goes away. Windows treats most external hard drives as built in, and Linux reads
a program from its file as it runs: there, keep the drive connected.
