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
