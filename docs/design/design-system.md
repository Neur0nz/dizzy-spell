# Dizzy Spell design system

The look of the app as built: colour, type, spacing, radii, sizes and motion, and the rules each part
of the window follows.

## Where it lives

- Every number and colour is in `crates/appcore/src/tokens.rs`, shared by the desktop and Android
  apps; `crates/ui/src/tokens.rs` turns the colours into Iced's. Code does not write its own.
- Every control's look (buttons, chips, tabs, fields, switches, scrollbars, tooltips) is in
  `crates/ui/src/styles.rs`. A view picks a style; it does not build one.
- `docs/design/tokens.json` mirrors `tokens.rs`. The test `tokens::tests` fails when they
  differ, so change both together:
  `cargo test -p appcore --lib tokens::`.
- A theme change is a change to `tokens.rs` (and the JSON), or to `themes.rs` beside it for the
  other colour sets. Nothing else should need to move.

## Colour

There are two themes, light and dark, with the same token names. Light is the default; the
person switches theme in the app, the choice is kept, and the colours blend over 200 ms. On top of
that, Settings > Appearance offers a look, "Looks" below. This table, the numbers under it and
`tokens.json` are of the app's own look, Dizzy.

| Role | Tokens | What it is for |
|---|---|---|
| Grounds | `ground`, `surface`, `surface-raised`, `surface-sunken` | `surface` is the window's main fill. `ground` sits behind it (the status bar). `raised` and `sunken` are one step lighter or darker, for secondary buttons, panels, code and hovered tabs. |
| Layers | `overlay`, `overlay-edge` | Menus and tooltips floating over the window. In light they are white with a soft shadow; in dark they are the lightest grey on screen with a lighter rim, because a shadow does not show on a near-black ground. |
| Lines | `hairline`, `divider`, `border-strong` | `divider` separates the window's parts. `hairline` outlines things that are also shown some other way. `border-strong` outlines a control that must be seen. |
| Ink | `ink`, `ink-muted`, `ink-faint` | Three levels of text: main, secondary (sizes, dates, labels), tertiary (folders, counts, hints). |
| Accent | `spell`, `spell-fill`, `on-spell`, `spell-soft` | Blue. `spell` for lines and text and the selected row's 3 px bar, `spell-fill` for the one primary button and switches that are on, `on-spell` on that fill, `spell-soft` as a tint for the selected row, chips and text selection. |
| Pointer | `hover` | A row or quiet control under the pointer. |
| Match | `match-bg`, `match-ink` | The matched letters in a name, with semibold text. |
| Search glass | `spark-strong`, `on-spark` | The glass at rest and lit. |
| Status | `live`, `busy`, `offline`, `danger` | Green when the index is ready, amber while it works, grey with no index, red for errors. The status dot always has a word next to it, so colour is never the only sign. |
| Kinds of file | `kind-media`, `kind-pictures`, `kind-code`, `kind-documents`, `kind-archives`, `kind-apps`, `kind-other` | The disk space window's boxes and its bars by type. Any two are told apart with red-green colour blindness too (OKLab distance 10 or more), and a name always stands beside the colour in the list by type. |
| Key caps | `cap-bg`, `cap-border`, `cap-ink` | Shortcut hints and the keys list. |

`spark` and `on-spell-muted` are defined but not used at present.

Dark is neutral grey, not blue-grey: the accent and the selection carry the blue, so the selected
row stands apart from the hovered one (1.2:1 between their fills). Text in dark is
set in IBM Plex Sans Text (450): light strokes on a dark ground read thinner and softer than dark
on light, and Plex's Text weight is drawn for small sizes.

### Looks

Settings > Appearance, under light and dark (`appcore::themes`, applied in this order):

- **Colours**: Dizzy, Paper, Pine, Catppuccin, Nord or Gruvbox, each with a light and a dark side.
  A set gives a dozen seeds, and the other tokens follow from them.
- **Pure black**: the dark theme's `ground` and `surface` are black.
- **Accent**: the set's own, the system's, or one of seven colours. It moves the `spell` tokens and
  `hover`. The system's is Windows' accent colour, the desktop portal's `accent-color` on Linux, and
  the colour Android 12 takes from the wallpaper; the choice shows only where there is one.
- **More contrast**: text at 7:1 or more on a white or black ground, and outlines that show. Also
  when the system asks for it: a contrast theme on Windows, the portal's `contrast` on Linux, the
  contrast setting of Android 14. What the system said last is kept, so that the next start's first
  frame is right before it has answered.

Whatever is chosen, colours are moved until they can be read. `every_look_can_be_read` checks every
combination, with accents a system might give, black and white among them: main text at 5.5:1 or
more on every fill, other text and the accent at 4.35:1 or more on the window's fills (Dizzy's own
least), and `rows_are_told_apart` that the selected row stands out. The boxes of the disk space
window (`kind-*`) and code in the preview keep to light and dark.

`dizzy` in the terminal has the same look, read as it starts. Light or dark is the terminal's, whose
background stays as it is, and a terminal of 16 colours shows its own.

### As a window opens

The first thing on screen has the theme's `surface`, never a white that turns dark:

- While the theme follows the system's, the first window opens once the system has said which it
  is (`Shell::opening`).
- Windows shows a window's first frame, not the blank it has before (`Window::show` in
  `vendor/iced_winit`).
- Android's start screen has the same colour (`res/values/themes.xml`) and stays until the first
  frame is drawn (`MainActivity.holdUntilDrawn`), also as the app comes back from the background.
  A theme or a look chosen in Settings goes to the system too, which draws that screen: one style
  for each `Look::ground`. Android 11 and older have no way to say it: there the start screen
  follows the system's theme, in the app's own look.

### Contrast

Ratios of the app's own look, against the fill each token is used on (WCAG; 4.5:1 is the bar for
text):

- `ink` is 14:1 or more on every fill in both themes.
- `ink-muted` is 5.7:1 or more on every fill.
- `ink-faint` is 4.4 to 5.0:1 on `surface`, `ground` and `hover` in light, 5.3 to 6.7:1 in
  dark (4.9:1 on `spell-soft`). On `surface-sunken` and `spell-soft` it drops to about 4.0:1 in light. Use
  `ink-muted` for text on those fills.
- `on-spell` on `spell-fill` is 7.3:1 (light) and 6.6:1 (dark).
- `border-strong` is about 3.7:1 on `surface`, enough for a control's outline. `hairline`
  and `divider` are 1.2 to 1.4:1 and are decoration only.
- Status colours are 5:1 or more on `surface` in both themes.

## Type

| Face | Used for |
|---|---|
| IBM Plex Sans (400, 450 Text in dark, 600) | All interface text, the query included. SemiBold (600) for headings, a match, and the primary button. Bold (700) only for strong text in previewed Markdown and sheet headers. |
| IBM Plex Mono (400) | Sizes and dates in rows (not their titles), filter syntax, the keys list, code and text in the preview. |
| IBM Plex Sans Hebrew (400, 450 Text in dark, 600) | Hebrew letters in any of the above. It is bundled and comes before any system font, so Hebrew names match Plex Sans. |

All fonts are bundled with the app (`crates/ui/fonts`). There are four sizes, on a touch screen the
same but for a `query` of 18:

| Token | Size | Used for |
|---|---|---|
| `query` | 20 | The search field, the settings page title (semibold) |
| `heading` | 18 | The name at the top of the preview, settings sections (semibold) |
| `body` | 16 | Names in rows, menu entries, settings text |
| `caption` | 14 | Every column but the name, the header over the results, counts, the status bar, buttons, labels, the names on the disk space window's boxes |

Line height is Iced's default, 1.3 times the size. Text does not wrap in rows; long names are
cut in the middle, long folders at the start and the other columns at the end.

What is cut is whole in a tooltip over it (`whole_over`, `crates/ui/src/tip.rs`), once the mouse has
come to rest on it for 350 ms; what shows whole has none. It opens only for a pointer that moved, so
results that come under one lying still open nothing, and a press, a key or the wheel closes it.

Letters are drawn as Windows draws them, on every system. Up to 16 pixels, where the font asks for it
(IBM Plex does), they are fitted to the rows of pixels and smoothed only from side to side, by an
LCD's stripes where the system does so; larger ones are smoothed both ways. Their coverage is
corrected for the colour of the text by Windows' gamma and contrast, or what its ClearType tuner was
told (`vendor/README.md`, `iced_graphics`). A body of 16 is the largest that has such letters at a
display scale of 100%.

## Spacing

Every gap and padding is one of these steps, or a named size such as `row-pad`.

| Token | px | Used for |
|---|---|---|
| `space-xxs` | 2 | Between two key caps; between a mark and its words |
| `space-xs` | 4 | Inside key caps and chips; between action buttons |
| `space-sm` | 6 | Between list and menu items, and around the list |
| `space-md` | 8 | Inside buttons; between an icon and its words |
| `space-lg` | 12 | Left and right padding of rows and bands; between groups in a row |
| `space-xl` | 16 | Between the sections of a panel |
| `space-xxl` | 24 | Outer margin of a page or dialog; before a settings section |

## Radii

| Token | px | Used for |
|---|---|---|
| `radius-sm` | 4 | Buttons, chips, tabs, key caps, text fields |
| `radius-md` | 6 | Rows, menu entries, tooltips, preview panels |
| `radius-lg` | 10 | Menus and other floating boxes |

## Sizes

| Token | px | What |
|---|---|---|
| `row` | 28 | A line of the first view and of a folder's or archive's preview; a result row by default (the list keeps the height in use) |
| `row-tall` | 44 | The least height of a row with a second line: the selected row where the Folder column has no room, with its folder under the name. From this height a photo's row shows its picture |
| `header` | 28 | The header over the results, its hairline included (`touch-target` and the hairline on a tablet) |
| `control` | 24 | Buttons and chips |
| `key-cap` | 18 | A key cap |
| `query-line` | 56 | The query line |
| `footer` | 32 | The status bar (`touch-target` and its line on a touch screen) |
| `icon` | 16 | File icons and most glyphs |
| `list-pad` | 6 | Around the list |
| `row-pad` | 10 | Inside a row, left and right |
| `menu-w` | 360 | The actions menu |

Layout widths: the results table fills its list, and Name and Folder share the room its other columns
leave. A line of the first view stops at `content-max` (1100, which the size of the text makes
1283). The preview pane is `pane` (420) wide, or what the window has past a list of `content-max`,
which grows by what the columns past those of a new table need. It can be dragged down to `pane-min` (300), is on by default from `preview-from` (1200), and lies
over the list under `narrow` (900). In a line of the first view or of an archive's preview that holds
the folder too, and in a phone's row of one line, the name gets at most `name-share` (60%). Where that
would leave the folder under `folder-min` (120), the name comes first: the phone's row drops the
folder, and the others give it what the name leaves.

## The search line, the summon window and the preview

- **The search line** stands in the middle of its band. What can go over it, the suggestions or
  another reading of the words, lies on the band's top edge and moves nothing.
- **What is wrong with a filter** shows in the bar in `danger`, but in `ink-muted` while the word
  can still become a right one ("type:im").
- **The summon window** is as high as what it shows, up to its full height: the first view, or the
  results with the lines over and under them. It has its full height while a menu is open, and
  while the preview is on and anything listed has one, whichever line is selected. While a row's
  edge is dragged it stays as it is. Hidden, it already takes the height it opens with
  (`fit_summon` in `crates/ui/src/shell.rs`). Settings asked for in it open in the full window, and
  it goes away.
- **"Search inside N files"** is a line like the others: selected, it has the same mark at its left,
  and the bar's first action is "Search inside".
- **The answer to a sum** is one line over the results, under their header, as high as a two-line
  row: its mark in `spell`, the answer semibold at the query's size, what else to say of it in
  `ink-muted`. It has the selection first, so Enter copies it; the arrow down goes on to the files.
  Under it, that no file matches is one faint line, not an empty state. What follows an `=` and has
  no answer says why where the results would be. It scrolls with the results.
- **A command** after a `>` is the same line with the terminal's mark, and "Enter to run in a
  terminal" at its end; one faint line under it says where. Only Enter, a click on it or its
  entry in the actions menu runs it, once however long the key is held, and the summon window then
  goes away.
- **A preview pane with nothing to show** says why in one line of `ink-faint` in its middle, and
  nothing at all where there are no results.
- **From file to file** the preview pane changes in one step. It keeps the last file, its name and
  contents together, until the next one's preview is read, for at most 300 ms (`HOLD` in
  `crates/ui/src/app/pane.rs`). A file that takes longer has its name and facts then, over the empty
  box its preview will stand in. A phone's page opens on the tapped file at once.
- **The find line** (F3) stands between a file's facts and its preview: the field, with the count at
  its end, then the buttons to the match before and the next, and a cross. The current match has a
  1.5 px ring in `spell` over the marks' fill. It is there only over a preview with text in it, stays
  from file to file, and moves nothing of the preview's own when it comes. Enter and Esc are the
  line's while it has the focus (`crates/ui/src/focus_told.rs`), and the arrows still go through the
  results. A file that is slow to
  read (a PDF, a large workbook) has a "…" for its count until that is known; in others it is
  known too soon for a word to do more than flash.
- **Selected text** in a preview has `spell` at 30% over it (`styles::selected`), so that the marks of
  words found show through. The selection goes over lines and paragraphs (`crates/ui/src/select.rs`),
  and in a text file a line that goes on to the next has a sliver past its end, so that an empty one
  shows too. In a sheet it is a block of whole cells, with a 1.5 px edge in `spell`. The pointer is a
  text cursor over text and a hand over a link, whose press is the link's. A press elsewhere, or
  another file, ends the selection. A finger scrolls and selects nothing.
- **A picture** shows whole, as large as the pane allows and never larger than it is. One more than
  three times as high as it is wide takes the pane's width and scrolls.
- **A folder or an archive** lists what it holds in lines that look as the results do: icon, name,
  the archive's folder in `ink-faint`, and size. The date comes last, in its short or its long form,
  once a name keeps the 220 px it has in the table. The first view's lines are drawn by the same code
  (`crates/ui/src/view/plain.rs`). The lines are there to read, not to click, so on a touch screen
  they are only as high as their text needs.
- **Titles over a list with a scrollbar**, as in the disk space window: the scrollbar has its own 6
  px at the right whether it shows or not, so that figures stay under their titles.

## The results table

With a mouse the results are a table. Its columns, their widths and the height of its rows are
the person's (`Table` in `crates/appcore/src/columns.rs`, which also holds every column's title,
widths and first direction, and lays them out). The full window and the summon window share the
columns and the height; each has widths and a header of its own. A tablet has the table too, and a
phone a few of the same columns under each name ("On a touch screen", below).

- **Header.** The titles are `caption` in `ink-muted` on `surface-raised`, each right over its
  cells, with a `divider` line under them. It stands over everything in the results, and only
  while rows show. A click on a title orders the results by it, a second turns the order round.
  The title they are ordered by is in `ink`, with an arrow on the side its words do not start
  or end at: pointing down for largest or newest first, up for A to Z. The arrow is never cut.
- **Columns button.** Over the rows' icons, the `icon` of three columns in `ink-muted`, `ink` on a
  tint of `surface-sunken` (`control` wide) under the pointer and while its menu is open. All the
  space from the window's edge to the first title is the button's.
- **Dividers.** Between the titles, 1 px of `hairline`, 6 px clear of the header's edges, and
  `border-strong` while the pointer is over the header. There are none between the rows.
- **Cells.** Words start at their column's left edge, figures end at its right one. Cells are 14 px
  apart, and 28 where figures meet the words after them. The name is in `ink`, figures in
  `ink-muted`, other words in `ink-faint` (`ink-muted` on the selected row). Dates are in their
  short form for a whole column at a time, once the long one has no room.
- **Too narrow.** Dates get short, then the name gives, then the last column drops, never the one
  the results are ordered by. A dropped folder shows under the selected row's name, which makes that
  row `row-tall`.
- **Rows** are 24 to 72 px high. From `row-tall` every row has room for a second line: the text
  found inside the file, or the folder where it has no column. The place for the icon is then a
  square, `space-sm` clear of the row's top and bottom, in every row, so that names stay in line. A
  photo's own picture fills it, its corners rounded, and other icons stay in its middle. A folder
  with no column goes before a text from inside the file, in up to 40% of the line.
- **Pictures** come as they are read, in the background, for the rows on screen only
  (`crates/ui/src/thumbs.rs`). Until then, and where there is none, a photo has its type's icon.
  A row never fetches a file for one: not from a network share, nor from a cloud service or
  any other file system that may be one (`engine::may_fetch`).
- **No header.** A folder right after the name then starts where the name ends.
- **Top hits** show in the Newest order only: above any other they would look like a mistake in it.
  They leave the list room for three rows, and there is always one: in the summon window all five
  show at Normal, two at Tall. Apps and pages of the system's settings, which the list has not, show
  as far as there is room.
- **Pages of the system's settings** stand between the apps and the top hits, under a heading of
  their own, two at most, with a gear and where in Settings they are. A top hit picked or pinned for
  the words typed goes above them until one of them has been opened, so that Enter still opens it.
- **Apps and pages with no file under them** stand over the words that say that no name matches, and
  Enter is for them.
- **One scroll.** What stands over the results (an answer or a command, the other keyboard layout's
  rows, apps, pages of the settings, top hits) is the start of the list, not a part of its own beside it: the wheel, a
  finger, the arrows and the scrollbar take it out of view with the rows, and the results then have
  the whole height. Only the query line, the column titles and the bottom bar stay. A block added
  there goes in the column over the rows in `view/results.rs` and has its height counted in
  `above_list`. None scrolls inside itself: one that may be long shows a few lines and a button for
  the rest.
- **Beside the preview**, and where it lies over the list, the columns have the room it leaves.
- **Screen readers** hear a title as a button with its order, and a row as it shows: the name, the
  type its icon tells, then each value in the table's order, with its column's title where the value
  says nothing alone ("Created 14 Nov 2023"), dates in full.

Three parts of it can be dragged with a mouse, though not with a finger, which scrolls. Each follows
the pointer from where it was pressed, outside the window too, and the table is changed, for both
windows and the next start, as the button comes up. Esc puts back what was, and so does a change
that takes the dragged part from under the pointer. Keys, the wheel and menus do nothing meanwhile,
and nothing that the pointer passes lights up.

- **A line between two titles** makes the column on the side that grows wider by what those on the
  other side give, the nearest first. It is 11 px wide to the pointer, and shows as 2 px of `spell`
  as high as the header while the pointer is over it or drags it. It moves once the pointer has
  gone 3 px, so that a double-click, which fits the column left of it, may shake.
- **A title**, but Name's, takes its column to another place once it has gone 6 px to a side; less is
  a click. Its ink fades (40% of `ink`), and 2 px of `spell`, over the header and the rows, stand
  where it lands: before the first title whose middle the pointer has not passed, never before
  Name, nor where the column would have no room.
- **A row's bottom edge**, the last 5 px of it under its icon, makes every row higher or lower. While
  it is dragged only that row changes, with 2 px of `spell` along the edge and its height ("36 px")
  beside it; it sticks to each height the menu has within 2 px. Let go, it keeps its place and the
  others follow, photos with their pictures, except that a list at its top stays there. Under 3 px
  it is a click on the row. The summon window takes its new height then too.

What can be changed is in menus too, so all of it has a key:

- **Columns menu.** From the button, a right-click on the header past its titles, "Columns…" in the
  Order menu or Ctrl+K. Name, then a box before each column the index can show, the table's own
  first; a tick shows in the table behind the menu at once, and moves no line. A column that is
  ticked and has no room says "Hidden, no room". Under a line: the height of the rows (Compact 24,
  Normal 28, Roomy 36, Tall 44, Large 56), the header, for this window alone, and the table as it
  was at first. Under 420 px high with every column there is.
- **Columns that need indexing.** Created, Last opened, Owner and Marks, while the index does not
  keep them (by default it keeps Created), are a line after the other columns, "3 more need
  indexing", which opens a page. Each says its cost there, and unfolds, one at a time, to what Settings says of it and "Index it and
  show". That turns it on as Settings would and ticks the column, which shows, in every window, once
  the index has it: the tick is the wish, so it is kept for the next start, and a pass that fails
  leaves it. Meanwhile its line is greyed and says how far the pass is, "Indexing, 45%", or "After
  this pass" for one that a pass already under way does not bring; the line in the menu has the
  percent. A pass that failed, or settings that could not be saved, say so under the column, over
  "Try again". Turned off in Settings, a column goes from the table and is back on the page.
- **Title menu.** From a right-click on a title, and as a page of the Columns menu from the right
  arrow, or a click on the arrow drawn there (left, Backspace or Esc goes back): the column's two
  orders in its own words, its width, its place, and hiding it. Wider and Narrower are steps of
  28 px. Fit takes the widest value on screen, and leaves a date in the form it has.
- **Order menu.** Newest, Largest and A to Z, then the orders by the other columns that show, then
  Reverse, which is ticked while the results run the other way than that column's first. Ctrl+K
  lists the same orders, and reverses the one in use.

Ticks, steps, moves and heights keep a menu open for the next; orders, Fit, Hide and Reset close it.
What would change nothing now is greyed in its place, so that no line moves under the pointer. The
two table menus open on the header's lower edge, or where it would be, and scroll in a low window.

### On a touch screen

The table is the same there, and a new one has the same columns. The rows are `touch-row-tall` (64)
high, or Large, `touch-row-more` (24) higher, for photos: a choice of its own in the preferences
(`table_touch_row`), so that a file shared with a desktop keeps a height for the mouse and one for
the finger.

- **A tablet**, a window from `narrow` up, has the table: the header, its titles `touch-target` (48)
  high, and rows of one line at the touch sizes, every width as much larger as the text is. A tap on
  a title orders by it, and a finger held there opens its menu. Nothing in it is dragged: the menus
  have the widths and the places.
- **A phone's rows** have two lines beside the icon or the photo's picture, which stand in a place of
  one width (`touch-lead`, 40), so that all names start in one line. Under the name stand the
  first three columns of the table, in its order, in `caption` and `ink-faint`, with a middle dot
  between them; one that a file has no value for leaves no dot. The folder is cut at its start,
  down to 80 px; past that the last of them goes, and so on, never half a value. An index without a
  column's detail leaves it out.
- **At a phone's right end** stands what the results are ordered by, in the table or not, in the look
  of its cells; the date modified where that is the name or the folder. Dates are in their short
  form. Where the name would have less than 10 em beside it (large text), it stands under the name
  too, at the right.
- **A short window**, a phone on its side with the soft keyboard up, has no header and rows of one
  line: the name, the folder where that is among the three, and the right end.
- **Fields**, "Fields…" in the Order and Actions sheets, is a phone's Columns menu. It has no Name,
  which is always there, no widths and no header: a box for each field, those that need indexing,
  the rows' height (Normal, Large), and "Reset fields". The field at the right end says "On the
  right", and one past the third "Hidden, no room". Ticked, a field takes the third place if they are
  all taken, so that it is seen. The arrow beside a ticked field, a button of its own 48 px wide,
  opens its page: its two orders, and "Earlier" and "Later", which move it in the line.
- **Order** is a sheet on a tablet too, with the same lines as with a mouse. A tablet's Columns menu
  opens under the header, with Normal and Large in place of the mouse's heights.

What else is a phone's own:

- **The preview** is a page in place of the list under 660 px, with an arrow back at its top left, and
  lies over the list's right in a wider window. The type, size and time share a line under the name.
  The bottom bar has the entry's actions: Open, filled, then Share (Show in folder for a folder, or
  where the system shares nothing), and Actions at the end. Under a page they are all it has; beside
  a list still in sight they follow the status, the count and the order. Where large text leaves
  them no room, the second goes, its picture first under a page. A tablet has the buttons in the
  pane, and so has a short window, which has no bar: the pane is the name and the buttons there,
  and the preview in what is left.
- **A message** ("Copied the path", or why something failed) stands over the bottom bar, whole, in as
  many lines as it takes. A tap puts it away.
- **Filters** in the search line leave the words at least 72 px. One is cut to its room; where they
  still have none, the Filter button says how many there are.
- **The first view** has two lines a row, 56 px high.
- **Text in previews** is `touch-body` and `touch-caption`, on a tablet too, and follows the system's
  text size, but for a spreadsheet's cells.

## The running programs

`ps:` and `kill:` show a list of their own in place of the results (`crates/ui/src/procs/view.rs`),
with a mouse and keyboard only.

- **A line** is `row` high: the arrow that opens a program of several processes, its icon, its name,
  how many they are in a chip, and in `ink-faint` what tells it from others, which is how
  it was started, else its file, cut in its middle. Memory and CPU stand at the right under their
  titles; a nothing is in `ink-faint`. The processes of an open program are set in under it, each
  with its number.
- **Titles** order the list as the table's do. There are no widths to drag and no columns to choose.
- **It holds still.** New figures come each second, or where a reading takes long only after twenty
  times as long, 10 seconds at most, so that it never keeps the computer busy. But once a line is chosen, a menu is open
  or the pointer moves over the list, the lines keep their places, and with `kill:` always. The order
  in use takes over again with a new search or title. Where the selected program ends, none is
  selected.
- **The first line is selected but not chosen**: with `kill:` Enter closes it only if the words
  typed are in its name. Otherwise Enter shows its actions, and the bar says which of the two it does.
- **Closing.** The line says "Closing…", and after 6 seconds "Still open", as the program may be
  asking whether to save. A question stands in the menu's place before every force kill, with Cancel
  selected, and before closing several programs of one name or, on Linux, any, with the yes selected.
  It is about the processes that the line stood for then. An answer within a double-click's time
  counts for nothing, and neither does Enter held down.
- **What is using a file** is the same list, over the search that Esc goes back to: the programs of
  which any process has the file open, each whole. With none it says so in the list's place, and also
  when earlier ones still wait for a drive or server that does not answer.
- **The bar** has how many processes the list holds, and from 560 px how busy the processor and the
  memory are.
- **The summon window** is as high as the list, as with results.
- **Esc** clears a line that was typed. Where a key or a menu showed the list, it takes the words
  typed after `ps:` first, then goes back to the search from before, or puts away the window that the
  shortcut summoned.

## The system's settings

`settings:` puts the pages of the system's settings in the place of the results, as rows of the same
list (`crates/ui/src/app/pages.rs`): a gear, the page's name, and where in Settings it is. They have
no size or date, so there are no titles, no order to choose, no filters and no preview. The bar has
how many there are. A page's menu holds only Open and Copy name.

## Menus

There are two of actions, and no line is in both. **An entry's**, from a right-click, a long press,
Shift+F10 or the Menu key, holds what is done with that entry, and is the same whichever of them
opened it. **The window's**, from Ctrl+K or the Actions button, holds what does not depend on what is
selected. "More options", which leads to Explorer's menu, is the last line of the first.

An entry is 30 px high: its picture or its box, its name in `body`, then at the end, in `caption`, a
value in `ink-muted` and its keys in `ink-faint`. The choice in use is semibold, with a 6 px dot in
`spell`. A box is for a line that is on or off by itself, never for one of several choices: filled in
`spell` when ticked. A line that does nothing now is in `ink-faint`. Groups have a heading, or, in
the menus at the pointer, the table's and Order, a hairline between them.

On a touch screen an entry is `touch-row` (48) high and shows no keys: where one has a page, an arrow
to tap. Actions and Order are sheets there, and on a phone every menu: from the window's bottom edge
up, at most 640 px wide, a grip and a title over their entries, which scroll under the query line,
with the window dimmed behind (black at 32%). A sheet's upper corners are 28 px round. One as wide
as the window has no edge but a hairline along its top; one under the title shows once entries have
scrolled under it. Behind the system's bars the screen is dimmed as the window is, and under a sheet
as wide as the window it has the sheet's colour, so that the sheet reaches the screen's edge.

A sheet slides in and out (see Motion) and follows a finger 1:1: from its grip, title and field, and
from its entries where they are at their first, in the same go as the scroll that brought them there.
Let go with 40% of it out of the window, or flung down at 500 px a second, it goes; else it comes
back. A tap beside it closes it. While it goes the window already takes what is tapped. Android's
back gesture takes it down by up to 56 px as the finger moves, and lets it come back when taken back.

A line whose name does not say enough has words over it, in `caption` and `ink-muted`, and an edge of
`border-strong` of its own, as a button has. It unfolds under the line it is about, whose arrow then
points down. A screen reader hears the words with the line, and whether the one above is unfolded.

### Deleting

- **The Delete key** is of a row that was chosen, by a click or the arrows: the first result is
  selected as results come, and nobody chose that one. It is the search field's while there is text
  after the caret or a selection, and held down it takes no second file.
- **The row fades** to 40% at once and stays in its place until results come without it. After
  300 ms the bar says "Moving … to the Recycle Bin…"; most are gone sooner.
- **Moving to the bin asks nothing**, as it can be taken back. Where no bin takes the entry, the
  menu's place holds a question with the reason in its words, "Delete for good" and Cancel, with
  Cancel selected. Where the person is at something else by then, the bar says that the entry is
  still there and why. No dialog of the system asks, save the one for administrator rights.

## Elevation

Menus and tooltips float. On the GPU renderer they have a soft black shadow (menu: 6 px down,
20 px blur, 16% light and 50% dark; tooltip: 3 px down, 10 px blur, 12% and 45%). The
software renderer cannot draw that, so a menu gets a 3 px ring of `shadow` (ink at 8%)
instead.

## Motion

Motion is for rare events only. Each animation eases out (cubic) and lasts at most 200 ms:

| What | Duration |
|---|---|
| A menu coming in (it also rises 4 px) | 120 ms |
| A filter token settling in | 120 ms |
| The similar section's arrow turning | 120 ms |
| A notice in the status bar coming or going | 150 ms |
| The preview pane opening or shutting | 160 ms |
| The search glass brightening and growing under the pointer | 180 ms |
| The colours blending to the other theme | 200 ms |

The search glass's curl is an exception, as it is the app's own mark. When the pointer comes to it, it
winds up tight, holds for a moment and springs open, once, in a second (`crates/ui/src/glass.rs`).

A touch screen's sheets are another. They move as a spring that never swings past its rest,
from wherever they are and as fast as they already go, so one caught half-way, let go or replaced by
another menu's turns without a jolt: in within 300 ms, out within 150. The window dims with as much
of the sheet as shows. Where a sheet gets more or fewer entries (another page, a line that unfolds,
Order after Actions), its top edge goes to the new height from where it was. It is placed at whole
screen pixels, so its text is as sharp on the way as at rest (`appcore::sheet`,
`crates/ui/src/bottom_sheet.rs`).

Typing, results, moving the selection, hover and the summon window appearing are always
instant.

Nothing moves on its own while the window waits: the caret does not blink and the status dot
does not pulse while the index is read, so an idle window draws no frames.

### Settings, in and out

The bottom bar of every window has a Settings button before Actions: a gear and its word, or the
gear alone where the bar is narrow. The app's own use goes first, then the word. A phone has the gear
in the empty query line instead. Settings starts its top line with the way out, a secondary button
("← Back to search", Esc beside it), then the title; on a touch screen it is the arrow of an app bar.

### What stays in place

Only what the person moves may move under them. Something that comes, goes or grows on its own has
its room kept, or stands where nothing comes after it:

- **The bottom bar** has the status and the order button first. The count, what was read and "Stop"
  change their width with every key, so they come after them. "Stop" shows once a reading has gone
  on for a moment, not in each short one.
- **Under the query** 2 px are kept for the line that says the index is being read, and the divider
  stands in them the rest of the time.
- **A menu with a field** opens as high as its whole list and keeps the field there while the list
  gets shorter under it.
- **The folders over a preview** take one line: those in the middle that have no room are a "…"
  that goes to the last of them. On a touch screen they wrap.
- **The first results** wait up to 50 ms for the top hits (`TOP_WAIT`, `crates/ui/src/work.rs`),
  which would push them down. Rows keep their height until the next search's rows are here.

In a window too narrow for the Folder column the selected row still grows by its folder's line,
downwards, so that a row that is clicked stays under the pointer.

The "Animations" setting (Settings, Look) turns all of it off. It is also off when the system
asks for reduced motion (Windows "Animation effects", GNOME "enable-animations", Android "Remove
animations") or when `DIZZY_MOTION=off` is set. With motion off every change happens at once; a
sheet still follows a finger. The durations live in `crates/appcore/src/motion.rs`.
