# What is indexed: one list of places

Which folders, drives and network shares are walked, what is left out of them, and how Settings
shows it.

## 1. The rules

What decides whether an entry is indexed. Places, below, are the one list a person edits; the other
rules apply everywhere, by name or by attribute.

| Rule | Kind | Where it is applied | In the window |
|---|---|---|---|
| Places (below) | include and exclude | walk roots; `Rules::skip`, checked per child in `list::list` | Settings > Folders |
| The app's own files (index folder, settings files) | exclude | `Rules::skip`, from `Engine::watch_options` | No |
| `.dizzy-spell-shared`, the listings computers share (`shared::FOLDER`) | exclude | `Rules::by_name` | No |
| `skip_names` (globs) | exclude | `Rules::by_name` | Leave out > By name |
| `skip_hidden` | exclude | `Rules::by_name` (dot names), `Rules::by_meta` (Windows attribute) | Leave out switch |
| `skip_system`: `SYSTEM_NAMES`, hidden+system files, NAS snapshot and recycle folders (`is_share_copy`) | exclude | `Rules::by_name`, `Rules::by_meta` | Leave out switch |
| `skip_system`: `/proc`, `/sys` and other pseudo mounts | listed, not entered | `Rules::no_descend`, from the mount table | Part of the same switch |
| `show_unreadable` | show or hide the folder | `list::list` | Folders you cannot open |
| Links | never followed | `list::list` | No |
| Windows cloud placeholders | listed, not entered | `list::list` | No |

## 2. The model: places, nearest wins

What is indexed is one saved list of **places**. A place is a path and a choice,
*Index* or *Leave out*. An entry is indexed when the nearest place at or above it says Index.
Nothing else is needed to express:

| Want | Places |
|---|---|
| Home folder (the default) | `Index ~` |
| Home without Downloads | `Index ~`, `Leave out ~/Downloads` |
| …but keep `~/Downloads/keep` | add `Index ~/Downloads/keep` |
| A NAS share, whole | `Index \\nas\media` |
| Only two folders of it | `Index \\nas\media\Photos`, `Index \\nas\media\Music` |
| A Linux share mounted at `~/nas`, left out | nothing: see below |

**Shares are left out until chosen.** Every share the app can see carries an implied
`Leave out` at its own path: Linux network mount points (`NetMounts`, the same list the
poller uses) and, on Windows, mapped network drives and remembered connections (by their
`\\server\share` path, as roots already normalise). A place at or below the share overrides
it. Only a share that is not inside another carries one: a share mounted inside a share goes
with it, as the share list shows only the outer one. So choosing a share is adding
`Index <share>`, and narrowing it is replacing that with `Index` places for the folders inside it.

### How it is applied (one code path for all of it)

- `IndexSettings` holds `places: Vec<Place>`, written as `index = <path>` and
  `leave_out = <path>` lines.
- **Walk roots** are the outermost Index places (`ingest::walk_roots`). An Index place inside
  a Leave out one is not a root: listing the left-out folder keeps only the way down to it
  (`Rules::way`), so one walk covers both. A place that is gone (deleted since it was chosen,
  or on a share whose mount point is there while the share is not mounted) does not stop the
  others: its entries are removed as for any folder that is gone, and it is watched for and
  walked once it is there again. A folder named on the command line that is not there still
  fails.
- **`Rules::skip`** holds the Leave out places, the implied share ones included, minus those
  with an Index at the same path. It costs `list::list` one
  `HashSet` lookup per child.
- The watcher's `root_of` takes the deepest root a path is under, so
  an event under a nested Index place is judged against that place and not the excluded
  folder above it. `share_targets` and polling see only shares that are walked, so a share
  left out is never stat'ed, rescanned or woken. A share chosen by folders inside it is still
  rescanned from its top folder, whose listing keeps only the way to those folders.
- **Changing places while the app runs.** A change of places only, whatever it moves (a
  drive or share added or dropped, a folder left out or taken back, a file left out), is made
  by the running watcher (`WatchHandle::change_places`), not by a rebuild or a walk of every
  root. It removes what the old roots held that the new ones do not (`places::left_behind`:
  the highest folder at or above a dropped root that leads to no root left), walks each root
  added, and for each place inside a kept root whose mark changed (`places::changed_places`)
  removes it when it is now left out, lists its folder again when it is a file, and walks it
  otherwise; inside a left-out place, from the top of the way down to what it re-includes,
  since those folders list only the way. Nothing else is read, and the index then holds what
  a fresh walk of the new places finds (tested against one for each kind of change). The
  watcher takes the new roots and rules, its journal and settings key, and keeps the last full
  listing of the shares under the new key: every share folder in the index was listed since,
  or just now. Other settings changed with the places (names, attributes) walk again.
- **Identity.** The save keeps the name it was made under (its roots then) while places change
  under it. With roots from the places, a save of other roots and the same attributes is
  opened as it is (`saved_for_places`), what it holds outside the roots now is removed
  (`outside_roots`, which looks only into the folders on the way to a root), and the catch-up
  walks the roots it lacks, which no journal mark names. So a change made while the app was
  closed costs the same walk, not a rebuild. Other attributes still rebuild.
- **Settings key.** The key of the walk settings (`watch::settings_key`) guards the full listing and
  the journal marks: other settings, another key, and the folders are walked again.
- **Command line.** Folders named on the command line (window or `dizzy -r`) replace the saved
  Index places for that run, and are never left out as shares: naming a share is
  choosing it. Without them both the window and the CLI read the places from the saved
  settings, so they still find the same saved index.

### Files from before places

Every file has a `places = listed` line. One without it was written by a version from before places
and is upgraded once, when it is read (`ingest::places::upgraded`): home becomes an Index place, each
`skip_path` a `leave_out`, and each network mount under home that is mounted then an Index place, so
that nothing already indexed is lost. The file is then saved in the new form. One that cannot be read
is not saved over, so the person can still see what was wrong.

## 3. The settings screen

One section, **Folders**. Names, hidden and system files are under Leave out.

- Each row is a place: an Index / Leave out control, the path (faint when left out), a quiet
  tag (Home, Share), and remove. A place inside another is indented under it, so the
  nearest-wins rule is visible rather than explained. No change leaves no place marked
  Index (removing it, leaving it out, picking it to leave out, stopping the only share), and
  Apply refuses settings with none.
- **Index folders…** and **Leave out folders…** open the system's own folder picker
  (Explorer's on Windows, the desktop portal's on Linux, through `rfd`), several folders at
  a time. A picked folder that is already as asked adds nothing; one outside every place
  becomes a new folder to walk.
- **Network shares** lists each share the app can see with its state: Not indexed, Indexed,
  or Only N folders. Index whole share / Stop indexing, and **Choose folders…**, which opens
  the picker at the share. The rescan interval sits under the list.
