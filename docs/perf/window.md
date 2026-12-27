# The window's own speed

What the window's thread does while someone types, scrolls and moves the pointer: how often it
draws, how many messages it handles, and which step took longest. Three ways to look, cheapest
first.

## Counted in every gate: `scripts/window_speed.py`

A scripted session in the real window, on a virtual screen (Linux; `apt-get install xvfb
xdotool`), about 25 seconds:

```
python3 scripts/window_speed.py                  # once, and the table
CARGO_PROFILE_GATE_INCREMENTAL=false python3 scripts/window_speed.py --profile gate   # times worth reading
python3 scripts/window_speed.py --check          # over bench/window_baseline.json; exit 1 when worse
python3 scripts/window_speed.py --update         # only when a change is meant to move the counts
python3 scripts/window_speed.py --spans OUT.tsv  # every step with its time, window and message
```

`frames` are those of the main window, `other` those of the disk space window beside it, which
has no reason to draw while the first is scrolled. `views` are how often a window's widgets were
built. `busy ms` is all the time the window's thread worked in that part, and `slowest` its
longest single step.

The check compares counts only. They differ by one or two between runs, while times on a shared
machine differ by half; a part may use a fifth more than its baseline, or three more, and where
the baseline is 0 nothing at all. It draws in software (`ICED_BACKEND=tiny-skia`) with animations
off, so it says nothing of the graphics card or of how smooth an animation is.

What keeps the counts down:

- Results that come are compared with what the last frame showed (`crates/ui/src/app/seen.rs`), so a
  search run again because some other file changed draws nothing.
- A typed letter is drawn with its results, in one frame, where the last search's came within 8 ms
  (`App::results_are_quick`; `iced_winit::soon`). A frame for the letter alone takes the screen's next
  refresh, and results ready 2 ms after the key then wait for the one after: on 1,200 files they
  showed 19 ms after the key instead of 4. When the results take longer after all, the letter is
  drawn without them once the 8 ms are over.
- No caret blinks, in iced's own text fields either (`touch::text_field`): each blink draws the
  whole window.
- An animation asks for its next frame only while it moves (`Tween::follow`), and what a widget
  learns in a frame, such as that a row scrolled under the pointer, shows in that frame.
- One step is one operation: the Tab key moves the focus and scrolls to it in the same frame
  (`crates/ui/src/focus.rs`).

## Watched live: Comet

`cargo run --profile gate -p dizzy-ui --features iced/debug` sends the same steps to Comet, iced's
viewer (`cargo install iced_comet --version 0.14.0`, start it first), which draws them as they
come. Good for one thing you can do by hand. It shows the text of messages, so what you type and
the names of files are in it; nothing leaves the computer.

## On someone's computer: `slow.log`

The released program writes `slow.log` beside `startup.log` (Settings > Troubleshooting > Logs
folder; `crates/ui/src/slow.rs`) when a turn of the window's thread took 100 ms or more, with what
it was spent on and the slowest message's name, and when a search's first rows took over a second,
with the kinds of its conditions and the size of the index. Never what was typed or a file's name.
`slow_log = never` in `advanced.conf` turns it off.
