# Using Dizzy Spell

- [The window](#the-window): [the results table](#the-results-table),
  [search inside files](#search-inside-files), [sums](#sums), [commands](#commands),
  [disk space](#disk-space), [what is running](#what-is-running)
- [The command line](#the-command-line): [searching in the terminal](#searching-in-the-terminal),
  [jumping to folders](#jumping-to-folders)
- [Search syntax](#search-syntax)
- [Network shares](#network-shares)
- [Two keyboard layouts](#two-keyboard-layouts)
- [Where things are kept](#where-things-are-kept)

## The window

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
open, how recently, and what you typed to get there. With an empty box you see suggestions. The
actions menu (Ctrl+K) can pin an entry, lower it, or forget it.

### The results table

Click a title to sort by it, and again to turn the order round. The button over the icons chooses
the columns and how high the rows are; Tall and Large show a photo's own picture. Drag the line
between two titles to resize, a title to move its column, and a row's bottom edge, under its icon,
to change the height of them all. A double-click on the line fits the column to its contents. The
menus do the same without a mouse: a right-click on a title, or Ctrl+K > "Columns…".

The dates a file was created and last opened, its owner and its marks can be columns too, once the
index keeps them. The button's menu can turn that on, as Settings > Extra details does.

### Search inside files

`content:budget` reads the files that match the rest of the search and lists those whose text holds
the word.

Settings > Inside files keeps folders ready for this: their files are read ahead in the background,
and the ones that hold your words show under the names as you type. Turn on Documents, a share, or
any folder you add (its right-click menu does it too), and choose the types and the folders in it to
leave out. Only which words each file holds is kept, not its text: under 2% of the documents' size,
encrypted on Windows.

### Sums

Type `72 kg to lb`, `20% of 350`, `(12+30)/4`, `sin 30°`, `255 to hex`, `roll 2d6` or
`today + 3 weeks`, and the answer shows above the files. Enter copies it, and the arrow down goes on
to the files. Names that only look like sums, such as `2024-05`, stay names. An `=` in front has
anything worked out and searches nothing (`=2024-05`, `=log 1000`). There are no currencies, as
rates come from the internet. Settings > Search > "Answer sums" leaves it to the `=`.

### Commands

A `>` in front makes the rest a command: `>ping example.com`, then Enter, opens a terminal in your
home folder and runs it there. Nothing runs before Enter, and the terminal stays open afterwards. On
Windows it is Command Prompt that runs it, elsewhere your own shell. "Run commands with >" in
Settings > Search turns it off.

### Disk space

Ctrl+Shift+D, the tray icon's menu, or `dizzy-spell --disk-space` opens a window that shows what
takes up the room in the folders the index covers: a map with one box per file, coloured by type, a
list to open folder by folder, the largest files, and totals by type. Its search bar is the main
window's and weighs only what it matches, such as `ext:iso` or `dm:<2024-01`. Right-click a folder
in any results list for "Show disk space".

- **Delete deletes nothing yet.** It sets the selected file or folder aside, in a list to look over
  and then move to the Recycle Bin (Trash on Linux) in one go. What changed meanwhile stays, and
  anything the bin would not hold is asked about first.
- **"Clean up" lists what can likely go**, by why. Usually safe: build output, the caches of package
  managers, `node_modules` beside a lock file, and old temporary files. To check first: old
  installers in Downloads, crash dumps and large logs, and, once asked to look, large files whose
  contents are the same as another's. Nothing in a cloud service's folder that the app knows of is
  suggested.
- **Skipped folders count too.** What searches skip in your folders, such as `node_modules` and
  `.git`, is added up in the background when the window opens, at most once a day.
- **"Measure the rest"** adds up what lies outside the indexed folders, for its size only: it shows
  in the map and the lists, is not searched and cannot be set aside. It is measured again when the
  window opens, at most once a day, and the window says how old it is.
- **On Windows**, files that OneDrive or another cloud service keeps online only take up no space, so
  they are left out of the sizes, with a line that says how much they are. With Settings >
  Background work > "Use administrator access" on, measuring reads the drive's own list of files,
  which also counts the folders only an administrator can open: each shows how much is in it, and
  nothing of what that is. Windows asks you for it each time, so the app does not repeat such a
  measure by itself. When you choose other folders to index or bring something back from the bin, it
  measures without those rights, and what it cannot open is missing again until you measure once
  more.

### What is running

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

## The command line

```
dizzy                          # search as you type
dizzy report 2024              # names containing both words
dizzy -l -s size --desc ext:iso    # the biggest .iso files, with sizes and times
dizzy -c folder: node_modules  # how many node_modules folders
```

`dizzy` searches the folders the window indexes unless you name others with `-r <folder>`. It
answers from the index the window saved for the same folders, without disturbing the window, and
walks the folders itself when nothing is saved. `dizzy --help` lists every option.

### Searching in the terminal

`dizzy` alone searches as you type, and `dizzy -i report` does so starting from a word. Enter opens the selected file, Alt+E opens it in your editor (`$VISUAL` or `$EDITOR`), Alt+R shows
it in the file manager, Alt+C copies its path and Alt+G closes `dizzy` and leaves the shell in its
folder (after `dizzy init --install`, below). Ctrl+K lists everything that can be done with it,
Ctrl+F filters and Alt+O changes the order. In a terminal of 100 columns or more a preview shows
what the file holds, documents included: Alt+P hides it, Alt+Up and Alt+Down scroll it. Tab takes
the suggestion, F5 reads the folders again, and Esc clears the words, then quits. Where a command
takes the output, Enter prints the path instead: `vim "$(dizzy)"`.

### Jumping to folders

`dz` jumps to folders the way zoxide does. `dizzy init --install` adds the jump command to your
shells (PowerShell, bash, zsh, fish); in a new terminal, `dz proj` jumps to the folder you use
most that matches `proj`, and `dzi proj` lists the matches and asks which. When your history
knows no match, `dz` takes a matching folder from the index, or the folder of a matching file.
`dizzy init --uninstall` takes it out again, and `dizzy init bash` (or `zsh`, `fish`,
`powershell`) prints the code to add by hand; `--cmd <name>` picks another name, such as `z`.
`dizzy import zoxide` or `dizzy import recent` brings in your existing history.

## Search syntax

The same in the window and the command line:

| Write | Finds |
|---|---|
| `report 2024` | names containing every word, in any order, ignoring case and accents |
| `"q 3"`, `!draft` | a phrase with spaces; names without a word |
| `ext:pdf`, `*.rs`, `*.tar.gz` | an extension |
| `rep*.txt`, `a?c` | whole names with wildcards |
| `*.pdf\|*.docx`, `report <draft\|final>` | either of several, grouped with `< >` |
| `file:`, `folder:`, `type:code\|doc\|image\|other\|folder\|app` | a kind |
| `size:>10mb`, `size:1k..2k` | a size range |
| `dm:today`, `dm:7d`, `dm:2024-05`, `dm:>2024-01` | modified recently, in, after or before (UTC) |
| `in:"C:\Some Path"` | beneath a folder |
| `in:docs`, `in:projects\app` | beneath every folder named `docs`, or every `app` folder inside a `projects` folder, wherever they are; on Windows a folder's shown name works too (`in:הורדות` for Downloads on a Hebrew Windows) |
| `docs\report`, `docs/report`, `docs/` | `report` in the name, beneath a folder with `docs` in its name (`\` on Windows only); everything beneath such folders |
| `content:budget`, `content:"net total"` | files whose text holds it: plain text, PDF, Word, Excel, PowerPoint and OpenDocument (in the window only) |
| `content: net total` | the same for all the words: files whose text holds "net" and "total" |
| `case:Report`, `ww:port` | a word with its case, or as a whole word |
| `startwith:rep`, `endwith:.txt`, `regex:^\d{4}-` | how the name starts or ends, or a regular expression |
| `path:docs/*.pdf` | a pattern tested on the whole path |
| `dc:7d`, `da:today`, `owner:alice`, `attrib:h` | created, last opened, owner, hidden or read-only: once Settings keeps them in the index |
| `ps:`, `ps:chrome`, `kill:chrome` | what is running, in place of files: at the start of the search, in the window only (`proc:` is the same as `ps:`) |
| `using:"/a/file.txt"` | what has that file open, in the window only; the file's menu writes it |
| `accents: résumé`, `noaccents: resume` | make accents count for this search, or not |

## Network shares

A share is indexed only if you choose it, whole or just some folders inside it, in Settings >
Folders. Its folders are listed many at a time, so a slow link costs far less. A share that is
offline keeps its entries in the index and is picked up again when it comes back. Shares are read
again on a schedule you set: never, every 6 hours, daily or weekly.

## Two keyboard layouts

Typed `ןמהםןבק` because the keyboard was still on Hebrew? Turn on Settings > Search > two layouts
and that query also finds `invoice`. When both readings match, the other reading's best rows show on
top and Tab swaps them. Filters work on any layout too (`קסא:פגכ` becomes `ext:pdf`), and so do the
keyboard shortcuts.

## Where things are kept

The index is saved under `%LOCALAPPDATA%\dizzy-spell\index` on Windows and
`$XDG_DATA_HOME/dizzy-spell/index` (or `~/.local/share/dizzy-spell/index`) on Linux. It is a
cache: delete it and it is rebuilt. Your usage history (`usage.tsv`) sits beside it and never
leaves your machine.

Your settings, with the places you index (`indexing.conf`) and the memory limit
(`memory.conf`), are in `%APPDATA%\dizzy-spell` on Windows and `$XDG_CONFIG_HOME/dizzy-spell`
(or `~/.config/dizzy-spell`) on Linux.
