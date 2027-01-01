# The window

Start `dizzy-spell`. The first start reads your home folder, and you can search while it reads.
Type, then press Enter to open the selected result; every other action is a labelled button.
Alt+Space summons the window from anywhere. On Wayland, bind `dizzy-spell --summon` to a key in
your desktop's shortcut settings. The small window that comes has the same menu (Ctrl+K) and keys;
Ctrl+, or the Settings button there opens the full window at Settings.

On Windows, **Settings > Open search with the Windows key** makes a tap of that key open search
instead of the Start menu. It is off until you turn it on. Win+E, Win+L and the other combinations
work as before, Alt+Space still works, and the Start button and Ctrl+Esc still open the Start menu.
While a program running as administrator is in front, Windows keeps the key from Dizzy Spell, and it
opens the Start menu. Should it open the Start menu elsewhere too, turn the setting off and on:
Windows can drop what listens for the key without saying so.

- **Settings > Folders** chooses what is indexed: add folders or drives, leave folders out (and
  bring back one inside a left-out folder), and pick which network shares to index.
- **Settings > Memory** sets how much RAM the index may use (Auto, 512 MB, 1, 2, 4 or 8 GB) and
  shows what it holds in memory and on disk.
- **Settings > Background work**: Linux limits how many folders a program may watch for changes.
  Where that is too few, the rest are looked at in turn, and a button here raises the limit once,
  with an administrator's password. It writes `/etc/sysctl.d/zz-dizzy-spell.conf`; delete that file
  to go back.

Up to five **top hits** sit above the results while they are ordered newest first, ranked by what
you open, how recently, and what you typed to get there. With an empty box you see five suggestions,
the last five other things you opened in Dizzy Spell, newest first, and your saved filters. As with
a result, a click selects one, and a double-click or Enter opens it. An entry's right-click menu can
pin it, lower it, or forget it.

## Two menus

**A right-click on a file**, Shift+F10 or the Menu key shows what can be done with that file:
open it, show it in its folder, copy its path, move it to the Recycle Bin. On Windows its last line,
"More options", is Explorer's own menu, with what your other programs add to it. **Ctrl+K**, or the
Actions button, shows what the window can do whatever is selected: filters, the order, the columns,
disk space, what is running, settings.

**Settings** has a button of its own beside Actions, a gear alone where the window is narrow (on a
phone it is in the empty search bar). "Back to search" at the top left, or Esc, leaves it.

In the preview of a folder, a double-click on a file or folder opens it (on a touch screen a tap), and
a right-click has the same menu. What the preview of an archive lists has neither: it is not on the
disk.

## Deleting

Among the results, Delete moves the file or folder you clicked or moved to into the Recycle Bin
(Trash on Linux), as "Move to the Recycle Bin" in its menu does. Its row fades at once and goes from the results as soon as
it is off the disk. While there is text after the cursor in the search box, the key deletes that
instead. Where the bin cannot take it (a USB stick or a network share, a bin that is turned off, a
file larger than the bin) the window says why and asks before it deletes anything for good.
Shift+Delete asks that at once. A folder that the system, your account or a program needs is not
deleted for good from here.

The **status** at the left of the bottom bar opens a panel that says what the index is doing: how far
a walk is, the entries in each place and how fresh they are, what the index takes, and every folder
that could not be read, with the reason. Page Up and Page Down scroll it. At the right of a wide
window's bottom bar is what the app itself uses: its memory, the index on disk and its share of the
processor. "Show use in the bottom bar" in Settings hides it.

## The results table

Click a title to sort by it, and again to turn the order round. The button over the icons chooses
the columns and how high the rows are; Tall and Large show a photo's own picture. Drag the line
between two titles to resize, a title to move its column, and a row's bottom edge, under its icon,
to change the height of them all. A double-click on the line fits the column to its contents. The
menus do the same without a mouse: a right-click on a title, or Ctrl+K > "Columns…".

A name, folder or other value that is too long for its place is cut with a "…". A folder keeps the ones
from the top down that fit, and the last: `C:\Users\ada\…\Reports`. Rest the mouse on it to see all of
it.

The date a file was created can be a column too. So can the date it was last opened, its owner and
its marks, once the index keeps them. The button's menu can turn that on, as Settings > Extra details
does. There the created date, which a new install keeps, can be turned off to make the index smaller.
