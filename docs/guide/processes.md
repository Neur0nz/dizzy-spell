# What is running

`ps:` lists what is running, the heaviest first, in place of the results: one line per program, its
processes added up, with the memory only it uses and its share of the whole processor. Type on to
find one (`ps:chrome`), click a title to sort by it, and press Tab to see a program's processes one
by one. The list renews itself every second while it shows. Ctrl+Shift+P opens it from any Dizzy
Spell window, as do Processes in the tray icon's menu, "Show its processes" in an app's right-click
menu and `dizzy-spell --processes`; Settings can give it a shortcut that works from anywhere.

Enter there shows what can be done with the program and ends nothing. In `kill:chrome`, the same
list, Enter asks the program to close. On Windows that is what its own close button does, so it can
offer to save; on Linux most programs just end, so you are asked first. "Force kill" ends it at
once, and always asks you first. Programs of other users and of the system are in the list too, but
closing them takes an administrator, and what your desktop session needs to run is not closed at
all.

"What is using this file" in a file's right-click menu lists the programs that have it open, for
when it cannot be deleted or moved, with the same ways to close them. Esc brings your search back.
Programs of other users may be missing from it.
