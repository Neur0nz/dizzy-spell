# The window

Start `dizzy-spell`. The first start reads your home folder, and you can search while it reads.
Type, then press Enter to open the selected result; every other action is a labelled button.
Alt+Space summons the window from anywhere. On Wayland, bind `dizzy-spell --summon` to a key in
your desktop's shortcut settings.

- **Settings > Folders** chooses what is indexed: add folders or drives, leave folders out (and
  bring back one inside a left-out folder), and pick which network shares to index.
- **Settings > Memory** sets how much RAM the index may use (Auto, 512 MB, 1, 2, 4 or 8 GB) and
  shows what it holds in memory and on disk.
- **Settings > Background work**: Linux limits how many folders a program may watch for changes.
  Where that is too few, the rest are looked at in turn, and a button here raises the limit once,
  with an administrator's password. It writes `/etc/sysctl.d/zz-dizzy-spell.conf`; delete that file
  to go back.

Up to five **top hits** sit above the results while they are ordered newest first, ranked by what you
open, how recently, and what you typed to get there. With an empty box you see suggestions.
As with a result, a click selects one, and a double-click or Enter opens it. The actions menu (Ctrl+K)
can pin an entry, lower it, or forget it.

The **status** at the left of the bottom bar opens a panel that says what the index is doing: how far
a walk is, the entries in each place and how fresh they are, what the index takes, and every folder
that could not be read, with the reason. Page Up and Page Down scroll it.

## The results table

Click a title to sort by it, and again to turn the order round. The button over the icons chooses
the columns and how high the rows are; Tall and Large show a photo's own picture. Drag the line
between two titles to resize, a title to move its column, and a row's bottom edge, under its icon,
to change the height of them all. A double-click on the line fits the column to its contents. The
menus do the same without a mouse: a right-click on a title, or Ctrl+K > "Columns…".

The dates a file was created and last opened, its owner and its marks can be columns too, once the
index keeps them. The button's menu can turn that on, as Settings > Extra details does.
