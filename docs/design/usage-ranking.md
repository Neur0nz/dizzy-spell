# Usage ranking

What Dizzy Spell remembers of what you open, and how that ranks the top hits, the suggestions and
`dizzy z`. The code is `crates/engine/src/usage`.

## 1. Decisions

| # | Question | Decision | Why |
|---|---|---|---|
| 1 | How smart to start | A linear score over explainable features, with hand-tuned weights, and a replay of the person's own history from day one. Fitting weights per person comes later, only when replay shows it wins | A linear score can say why a row is first, costs nothing to compute, and tuned on fitted personas it already beats zoxide's formula and "most recent" (section 7). Too little real data to fit anything richer |
| 2 | Where usage shows | Up to 5 top hits above the exact list, for any query with words, in the newest order, the one every window starts in; and the first view's suggestions before typing | The exact list keeps its meaning and count; the top hits are rows of it too, so above a list the person ordered another way (by size, by name) they would look like a broken order. |
| 3 | Storage | Our own append-only `usage.tsv`, not SQLite | One line per event, appended in one write, so several processes (window, CLI, shell hook) share it without a server or locks. Readable, and easy to forget a path in. It is never synced between machines |
| 4 | Starting history | The window's own list of opened entries, once, automatically. zoxide and the system's recent files only by `dizzy import`, never on their own | Nothing outside the app is read without being asked |
| 5 | Shell | `dizzy z`, `dizzy init bash\|zsh\|fish\|powershell`, `dizzy add`, `dizzy import zoxide\|recent` | The terminal is where zoxide saves most time; one history serves both |
| 6 | Live experiments (interleaving) | Not yet | Replay answers the same question offline without showing anyone a worse ranking |
| 7 | Half-lives | Short 1 day, long 180 days | On real document use (RLKWiC) a 1-day short half-life put the next document in the empty view's top 5 most often; the long one keeps habits of months |
| 8 | Similar names (letters in order, `rprt` for `report.txt`) | A top hit only once picked for this text (one pick is enough) or pinned for it; use alone never qualifies. In the Similar section use adds a capped bonus to the match score | Replay: all of the keystroke gain with no exact opens pushed off row 1; usage-only candidates gained nothing more and put a surprising row first in 1 open in 9 (section 5) |

## 2. What is recorded

`usage.tsv` sits beside the saved index (`~/.local/share/dizzy-spell/usage.tsv`,
`%LOCALAPPDATA%\dizzy-spell\usage.tsv`). Its first line is `# dizzy-spell usage 1 <generation>`;
each other line is `unix-seconds TAB kind TAB path TAB typed-text`, with `\\ \t \n \r` and `\xHH`
for bytes that are not UTF-8.

| Kind | Written when | Weight |
|---|---|---|
| `open` | An entry is opened from the window | 1 |
| `reveal`, `copy` | Shown in its folder, or its path or name copied | 0.5 |
| `jump` | The shell went into a folder (`dizzy add` from the hook) | 1 |
| `seed <w>` | Imported history | w |
| `pin`, `unpin` | Always first for the text, or stop | - |
| `home`, `unhome` | Pinned to the first view, or not | - |
| `lower`, `unlower` | Never suggested, or again | - |

The typed text is the query's words, without its filters. Every process appends, and reads its
own events back with the others', so each counts once; a reader notices new lines by size and a
rewrite by the generation. `forget` and `clear` rewrite the file (to a temporary file, then a
rename, with a new generation). At 200,000 events it is compacted: uses older than 730 days go,
and the newest are kept up to 100,000 events, every pin, home and lower among them. A rewrite
holds the lock file `usage.tsv.lock` alone from before it reads the file to the rename, and each
append holds it shared, so no append is lost to a rewrite. A file that cannot be read is
reported and search goes on without it.

## 3. The score

Each item keeps two decayed scores, stored so that time never has to be written back:
`v = t + ln(score)/λ`; a use of weight `w` at `t` adds to it, and its value now is
`exp(λ(v - now))`. A use also adds half its weight to its folder's short score.

Features of an item for the words typed:

| Feature | What it is |
|---|---|
| equal, start, word | The name equals the first word, starts with it, or has it at a word boundary |
| short, long | `ln(1 + score)` at the 1-day and 180-day half-lives |
| typed | Picks for this text: `c = 0.9c + 1` per pick, boost `c/(c+2)`, doubled for the exact text. A stored text counts for any text it starts with |
| follows | Opened within 10 minutes after the last item used (if that was in the last 30), `min(1, n/3)` |
| fresh | A file changed in the last 7 days: `1/(1 + age/6 h)`. Never for folders, whose time changes when anything is added |
| folder | `ln(1 + short score of its folder)` |
| depth | Path components |
| generated | Under node_modules, .git, \_\_pycache\_\_, .cache, .venv, site-packages, .tox, .gradle, .npm, .nuget |

The score is the weighted sum (`usage/mod.rs`, `WEIGHTS`):

| equal | start | word | short | long | typed | follows | fresh | folder | depth | generated |
|---|---|---|---|---|---|---|---|---|---|---|
| 1.6 | 0.6 | 0.8 | 1.1 | 0.4 | 3.0 | 2.0 | 3.8 | 1.3 | -0.04 | -1.0 |

They come from a coordinate search (section 7), except three the simulation cannot see: `long`
(the simulated windows are 45 to 120 days, too short for habits of months; it tuned to 0), `start`
(simulated typing is not real typing; it tuned to 0) and `generated` (the personas have no
generated folders). Those keep a hand value.

## 4. Top hits and suggestions

**Top hits** (`Engine::top_hits`), for a query with at least one word:

1. Candidates: items used before (not lowered) whose names hold the words, items picked or pinned
   for this text whose names are only similar (section 5), and the item pinned for this text: a pin holds when the words typed start with its words, the last of which may be
   the start of the word typed (a pin for "rep" holds for "reply", so it stays while the word
   is finished).
2. Each is found in the index by its folder (cached per snapshot) and name, then tested against the
   whole query, filters and scope included (`RowTest::holds`, checked against both oracles). So a
   top hit is always a row of the exact list, or for a similar name of the Similar section.
3. Ranked best first; resolving stops once no later candidate can reach the fifth.
4. Added: files changed in the last 7 days directly in one of the 64 most used folders, or in
   Downloads or Desktop, not in a generated folder. They are listed per folder once per snapshot
   version, so the cost does not grow with the index.
5. The pin comes first, then by score. At most 5.

**Suggestions** (`Engine::suggestions`), the first view before typing: pins to it first, in the
order pinned, then by usage. Only entries in the index now.

**Recently opened** (`Engine::last_opened`), under the suggestions: what was opened last, newest
first, whatever its score. The score is by habit, so a file opened once, a minute ago, ranked 16th
behind 15 files opened daily for five days. Only the `open` kind counts: a shell's jumps would fill
the list. The first view (`appcore::home::used`) has 5 suggestions, or all the pins if there are
more (12 at most), then up to 5 of these, none of them listed twice. A lowered entry is in neither.

**Why**: each top hit carries what made it one, shown in words in the footer when selected:
"Used 12 times, last yesterday; picked for this text 4 times". For a similar name it leads with
the text and ends by saying how it matched: "Picked for "rprt" 3 times; Used 3 times, last
yesterday · letters in order", and the window marks the matched letters in the row.

## 5. Similar names

The Similar section (`Engine::similar`, below the exact list) holds the names whose words are
there only as letters in order: every word a substring, or for 3 letters or more a
subsequence, and not every word a substring (`index_core::fuzzy`). Filters, scope, folder
words and `!` words apply as to the exact list; in `docs/rprt` the folder word stays exact. Usage
meets it in these places:

1. **Learned top hits.** A used item whose name is similar becomes a top-hit candidate when it
   has a typed-text pick for the text typed now (`typed` above: a stored text that starts with
   it). One pick is enough. It is scored with the same weights, with no penalty, and `equal`,
   `start` and `word` at 0. It must hold for the query with its name words tested as the Similar
   section tests them (`SimilarTest`, checked against the section's reference over every entry).
   Only these items are tested, a handful, so top hits never wait on the section's name pass.
2. **Pins** for a text hold for a similar name the same way.
3. **Use alone does not qualify.** A much-used `report.docx` is not a top hit for `rprt` until it
   was picked once for `rprt` (or a text starting with it).
4. **Section order**: the match score (`fuzzy.rs` units, 16 a matched character) plus
   `min(64, round(24 ln(1 + short + long)))` from the item's decayed scores: at most four matched
   characters' worth, Arke's cap, so use reorders close matches and never lifts a clearly worse
   one. Then the long-term score, name and path. A lowered item gets no bonus. Used items the
   section's cut left out are tested one by one, so a short cut keeps the best by this order.

A top hit stays in its section, as exact top hits stay in the exact list. The exact list and its
count never change.

**Simulated** (keystrokes per open, 4 persona worlds, 30% of files abbreviated by their consonant
skeleton or initials; the share is a guess):

| Policy | all | exact opens | abbreviated | exact pushed off row 1 | wrong row 1 |
|---|---|---|---|---|---|
| Similar never a top hit | 6.60 | 5.82 | 9.38 | 0 | 0 |
| Any used similar item, penalty −3 | 6.21 | 5.86 | 7.45 | 0.18% | 11.7% |
| **Learned picks only (shipped)** | **6.17** | **5.82** | **7.38** | **0** | **3.0%** |
| Learned, 2 picks required | 6.32 | 5.82 | 8.07 | 0 | 0.9% |
| Never, with the section's usage bonus | 6.36 | 5.82 | 8.25 | 0 | 0 |

At a 15% share learned picks take 5.99 keystrokes an open against 6.31. One pick is enough rather
than two: the surprises fall from 3.0% to 0.9% with two, but a third of the gain goes.
`dizzy usage replay` counts the similar picks in the person's own history (opens whose typed
words are not all in the name) and their share, and credits learned similar top hits, so the
real abbreviation share can replace the guess.

## 6. Interfaces

**Window.** The top hits sit above the results under "Top hits", then "All matches", while the
results are in the newest order; apps, which are no rows of the list, in every order. A new query's
first top hit takes the selection when it arrives, unless the person moved it; the arrows go
through the top hits into the results and back. The first view lists "Suggested", then
"Recently opened", then the saved filters. An entry's menu (a right-click, Shift+F10) adds: Always
first for "text" (or Unpin), Pin to the first view (or Unpin), Never suggest it (or Suggest it
again), Forget its history.

**Command line.**

```text
dizzy usage [list] [-n N]          the history, by short-term score
dizzy usage top <query>            the top hits for a query, and why
dizzy usage suggest [-n N]         the first view's suggestions, and why
dizzy usage pin|unpin <path> <words...>
dizzy usage home|unhome|lower|unlower|forget <path>
dizzy usage clear --yes
dizzy usage replay                 keystrokes past opens would take now
dizzy usage file
dizzy add <path>                   a jump, from the shell hook (never the home folder)
dizzy z [-l] <keywords...>         the folder to jump to
dizzy init bash|zsh|fish|powershell [--cmd <name>]
dizzy import zoxide [-] | recent
```

`dizzy z` follows zoxide's rule: keywords in order, case and accents ignored, the last one ending in
the last component (`src/app` names both). A folder's score counts its own jumps and opens and half
the uses of what is directly in it. With no keywords it goes home; with one that names a folder,
there; with nothing in the history, to the index's matching folder with the shortest path.

## 7. Measurements

**Accuracy** (a simulation of people opening files, keystrokes per open, lower is better). On personas refitted to the
RLKWiC dataset (real document use of 8 researchers): most recent 5.0, zoxide's formula 5.7,
this score with a 1-day short half-life 3.9. Empty-view top 5 on the real documents: 47% at 1 day,
45% for zoxide and for most recent. Tuning (coordinate search, two sweeps, 1-day half-life) on
those personas, trained on four worlds of 45 to 60 days and checked on four others of 90 to
120 days: the hand weights took 5.98 keystrokes per open (6.90 with a 14-day short half-life),
the tuned ones 5.14, and the weights shipped (tuned, with `long`, `start` and `generated` kept by
hand) 5.28, 12% fewer than the hand weights. The empty view's top 5 held the next item 56% of the
time either way. A 0.5-day half-life did 1% better than 1 day, within noise, so the 1 day backed
by the real data stays.

**Speed** (`cargo run --release -p engine --example usage_bench -- 10000000`, 4 cores, 10M
entries, 3,000 used items, 50,000 events):

| Step | ms |
|---|---|
| Top hits, one word ("r", 3.6M matches) | 2.0 |
| Top hits, other queries | 0.45 to 0.9 |
| Top hits, abbreviations picked before (`rprt`, `cnfg`: similar names among them) | 0.46 to 0.59 |
| Suggestions (12) | 2.6 |
| `dizzy z rep` candidates | 1.7 |
| Record one use (one append) | 0.015 |
| Read the history (7.7 MB) | 29 |
| Replay the whole history | 1,400 |

Similar top hits cost nothing measurable. Recent files are listed per folder rather than asked of the
index at each keystroke, which took 1 to 14 ms at 1M entries and grew with the index.

## 8. Later

- Fitting weights per person (pairwise, from replay) once enough real history exists; the replay
  harness is the gate: a change ships when replay on real history improves.
- Relevance tiers in the exact list.
- Recording settings: folders never recorded, pause, how long to keep.
- Context features (time of day, the app in front).
- macOS recent items import.
