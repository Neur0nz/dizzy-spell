# Search in two keyboard layouts

People who type in two languages often type a query on the wrong layout: `invoice` typed
while the keyboard is on Hebrew comes out as `ןמהםןבק`. With this setting on, every query also
runs as if the same keys had been pressed on the other layout, and the window shows what that
reading finds.

## Layouts come from the system

- **Windows:** the layouts in the language bar (`GetKeyboardLayoutList`). Each key of the main
  block is read without and with Shift through `ToUnicodeEx` with flag `0x4` (Windows 10 1607
  and later), so reading a dead key never changes what the person types next.
- **Linux:** the layouts `XKB_DEFAULT_LAYOUT` names, or else the X server's layouts (`_XKB_RULES_NAMES`, as `setxkbmap -query` shows them). Each
  is built from the system's XKB files with libxkbcommon (loaded at run time, already in the tree
  through winit). Names come from `rules/evdev.lst`, a variant's own name ("Hebrew
  (phonetic)") before its layout's. Without X, there are none yet.
- Keys are PC scan codes (set 1). Linux evdev numbers the main block the same way.
- `engine::layout::tables` has fixed US and Hebrew tables. The tests use them, and on Linux a
  test checks that the XKB files give the same Hebrew letters.
- `ui::layouts::latin_for(code)` gives the character a physical key types on the first installed
  Latin layout. It is for shortcuts (Ctrl+ל is Ctrl+K).

## Reading a query on the other layout (`engine::layout::Pair`)

- A word was typed on the layout that types more of its characters that the other cannot. Each
  character is read at the same key and Shift level on the other layout. Characters both
  layouts type (digits, and the Latin capitals that Hebrew types with Shift) stay as they are.
- Only search words are read, both included and `!`excluded ones. Filters and the folder scope
  stay as typed. All the words flip together, so there is one other reading, never a mix.

## Which reading fills the list

- The typed reading fills the list. The other one runs beside it on another core, asking only for
  its first 3 rows and its count. The type tabs are counted only for the reading in the list.
- When the typed reading finds nothing and the other finds something, the other fills the list.
  A small line above the query names it ("EN invoice · showing 214 results"). The typed text
  turns faint, with "no results as typed" beside it.
- When both find something, up to 3 rows of the other reading sit above the list under "As
  Hebrew בה", with "Show all" beside them, and the list is headed "As typed". Tab, or a click
  on either, swaps the two: the typed reading's rows then sit above the list under "As typed
  cv", and the list is headed "As Hebrew בה". The typed text turns faint only when the typed
  reading found nothing, never after a swap by choice. After Tab, the counts no longer choose
  until the query changes.
- When the other reading finds nothing, nothing extra shows.
- The two lists are never interleaved: they are almost always disjoint, and the sorted list stays
  exact. The highlight in each row follows the reading that found it.
- While typing on, the list keeps the reading it showed until the new counts choose, so typing
  on the wrong layout does not flash an empty list.

## Filters on any layout

- A word with a colon whose name, read on the Latin layout, is a filter name exactly becomes that
  filter as it is typed: `קסא:` becomes `ext:`, and `קסא:פגכ` becomes `ext:pdf`. Values are read
  in Latin too, except a folder (`in:`) or a user (`owner:`). Only characters the Latin layout
  cannot type are read, so `ext:tar.gz` keeps its dot. A colon in the wrong place makes no
  filter, as on English. Windows names cannot hold a colon, so no file is hidden by this.
- A word that starts with a colon (`:e`) is a filter being written. It reads in Latin from its
  first key, the line above the query lists the names it may become, and Tab takes the first
  (`ext:`). Once the name is complete (`:ext:pdf`), the leading colon goes. Until then, the word
  asks nothing of the search. This works without a second layout too.
- This reading of filters uses the chosen pair when one of the two is Latin and the other is
  not, or else the first Latin and the first other installed layout. It does not need the
  setting. With no such pair, nothing is read, but the leading colon still completes.

## Settings

"Search in two keyboard layouts" in Settings, under Search, is off by default. While it is on,
the installed layouts are listed, and the two chosen are tinted. A click on another replaces the
one chosen longer ago; a chosen layout that is no longer installed goes first. Both choices
are kept in `prefs.tsv` (`two_layouts`, `layouts`). Opening Settings reads the installed
layouts again, and the search runs again if the pair changed.

## Cost

Reading a query on the other layout takes microseconds. The second query runs on another core
at the same time as the first, so a keystroke still takes about as long as one query (about
1 ms at 10M entries). Its count runs off the interface thread. With the setting off, nothing
extra runs.

## Later

- Usage ranking (frecency): top hits should test both readings, and the usage store should
  record the reading that found the opened row.
- Switching the system keyboard to the reading picked (Windows `ActivateKeyboardLayout`).
- More than two layouts, macOS (`UCKeyTranslate`), Wayland without X.
- Hebrew final letters treated as their plain forms, with the search folding rules.
