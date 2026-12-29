# Patched dependencies

Copies of crates from crates.io with changes the app needs, wired in with `[patch.crates-io]`
in the root `Cargo.toml`. `python scripts/vendor_diff.py <crate>` prints what a copy changes in
the published crate, as a diff to carry to the next version; this page says why.

| Crate | From | For | Remove it when |
|---|---|---|---|
| [`iced_graphics`](#iced_graphics) | 0.14.0 | Hebrew and mixed-direction text, how glyphs are placed and drawn, fonts loaded when needed, exact redraws | iced places the caret by a glyph's direction (0.15's development version of December 2026 still adds up widths from the left, which is wrong in Hebrew) and does the other changes below |
| [`iced_winit`](#iced_winit) | 0.14.1 | Android, screen readers, hidden windows, fewer frames, freeze log | iced has an Android entry point, a way in for a screen reader and a say in which windows draw |
| [`iced_wgpu`](#iced_wgpu) | 0.14.0 | less GPU memory, a limit on how long a graphics driver may take to start, going on when the graphics card is lost | iced makes the atlas size a setting or starts it small, and falls back from a driver that hangs |
| [`iced_tiny_skia`](#iced_tiny_skia) | 0.14.1 | the software renderer's speed | iced's software renderer does the same |
| [`cryoglyph`](#cryoglyph) | 0.1.0 | sharper text | iced's own text renderer does gamma-aware coverage and subpixel smoothing, or the UI moves past iced 0.14 |
| [`winit`](#winit) | 0.30.13, without examples, tests, the changelog, and the web, iOS and Orbital back ends | the soft keyboard and dark theme on Android, scale changes on X11, a window with a shadow and no title bar on Windows | winit's Android backend sends `Ime` events itself, its X11 one keeps the scale, and `with_undecorated_shadow` shows the whole client area |
| [`zbus`](#zbus) | 5.19.0, without examples, tests, benchmarks and the changelog | staying on D-Bus when a message has something unknown in its header (RUSTSEC-2026-0724) | accesskit_unix, atspi, ksni, mundy and opener are on zbus 6.9 or later |

The tests of every copy but `winit` and `zbus` run in the gate's `ui` step. `zbus` is tested from
`crates/ui` (`system_linux.rs`).

Two more are not crates and are not changed: [`tesseract`](#tesseract-and-leptonica) and
`leptonica`, C++ and C, built by `crates/ocr/build.rs`.

## iced_graphics

- `src/text/paragraph.rs` (`grapheme_position` and the new `caret_x`): the text caret is placed
  by the logical position of the grapheme and the direction of its glyph, so it lands in the
  right place in Hebrew, Arabic and mixed-direction text. Upstream assumed every glyph runs
  left to right. `Paragraph::grapheme_boxes` is new: each grapheme's left and right x and
  direction, for the query field's caret and selection by what is on screen
  (`crates/ui/src/field`).
- `src/text/paragraph.rs`, `span_bounds` (with the new `span_stretches`): a span's background
  box covers its glyphs in visual order, one rectangle per stretch that sits together on
  screen, so a match in a Hebrew or mixed-direction name is boxed on the right letters.
  Upstream took the span's glyphs as one stretch growing rightwards from the first.
- `src/text/paragraph.rs`: two weak references to paragraphs are equal only when they are to
  the same one. Upstream compared their size and font but not their words, so with
  `iced_tiny_skia`'s partial redraws a number could stay on screen when another as wide took
  its place.
- `src/text.rs`: text that is centred or ends at its position (a sheet's numbers) counts as
  changed over its whole cell. Upstream looked beside it.
- `src/text.rs`, `to_weight`: `Weight::Medium` is 450 instead of 500, IBM Plex's Text weight,
  which the window bundles for its dark theme (`crates/ui/src/fonts.rs`). cosmic-text matches a
  fallback font (Plex Sans Hebrew) only at the exact weight asked for, and iced's `Weight` has
  no 450 of its own.
- `src/text.rs`, `align`: a single line that runs right to left and is given a side to align to is
  laid out again at its own width. Upstream left it at the far end of its bounds, so the Hebrew
  cells of a sheet were blank. Fixed in iced 0.15 (39d4b226).
- System fonts are loaded only when text needs them (`crates/ui/src/fonts.rs`). In
  `src/text.rs`, `font_system()` no longer reads every installed font at start (cosmic-text's
  `FontSystem::new` does, on the window's thread): it starts with iced's own fonts and the
  locale from `sys-locale`. Laying text out (`paragraph.rs`, `text/cache.rs`) calls
  `note_missing`, which collects the characters drawn as `.notdef` (not the default-ignorable
  ones, such as an emoji's variation selector, which show nothing) and calls the hook set with
  `on_missing`; the app reads them with `take_missing`, reads the font that has them
  (`FontFile`, apart from the font system, whose lock the window's text waits for) and adds it
  with the new `FontSystem::add_font_file`. Loading a font bumps a process-wide version that
  `text/cache.rs` checks at a frame's first text, dropping its cached layouts so they are made
  again with the new font (not mid-frame: iced_wgpu looks up every text it allocated in the
  same frame). The new `current_version` reads it without the font system's lock, for the
  app's own caches of laid-out text (the text-file preview's lines, `crates/ui/src/lines.rs`);
  a `Paragraph` sees it in `compare`. `load_font` no longer copies a borrowed font's bytes.
- `src/text/glyph.rs` (new): where each glyph goes on the screen's pixels (`Placer`) and its
  picture (`Rasterizer`), for both renderers.
  - With `set_smoothing`, glyphs are smoothed by the red, green and blue stripes of an LCD's
    pixels below a scale factor of 2, at quarter-pixel offsets; the app follows Windows'
    ClearType setting (`crates/ui/src/smoothing.rs`). cosmic-text only makes pictures in shades
    of grey, and swash's own for stripes are cut off at the glyph's edges, which colours them.
  - In shades of grey, below a scale factor of 1.5, each glyph starts on a whole pixel, so
    vertical strokes land on one pixel column; it can move by up to half a pixel. Marks move
    with their letter, and scripts whose letters touch (Arabic, Devanagari) are left alone, since
    moving each letter opened gaps in the joins.
  - A line's baseline depends only on where it ends up. Upstream rounded two parts of it in two
    ways, so the same height could give two rows of pixels.
  - Bold text in a font with no bold face is thickened: of a system font for some script the app
    loads only the regular file.
- `src/text/native.rs` (new, Windows only): DirectWrite makes the picture of each glyph. swash and
  `src/text/fitted.rs` still do on other systems, for glyphs with colours of their own, for bold
  ones made of regular ones, for those DirectWrite has no picture of, and on Windows before 10
  version 1803. Against text that Windows paints itself, in twelve fonts at 14 to 32 pixels, the
  mean difference went from 8.5 to 1.5 of 255 with stripes and from 6.8 to 0.2 in shades of grey,
  and a new glyph takes 2 to 3 µs instead of 5 to 17. It mattered most for Chinese at 150% and
  200%, where swash's fitting of Microsoft YaHei runs strokes together. Starting it takes 2 ms.
- `src/text/fitted.rs` (new): small letters drawn as Windows draws them. A font says in its `gasp`
  table up to which size its letters are to be fitted to the rows of pixels and not smoothed from
  top to bottom (16 pixels for IBM Plex); swash smooths them at every size, which spread the flat
  parts of a letter over two rows and read as blur. The rule and the shades of an edge (6 or 8
  samples of a pixel's middle line) were measured on what DirectWrite draws.
- `src/text/emoji.rs` (new): emoji drawn with gradients (`COLR` version 1, the Noto Color Emoji
  of recent Linux distributions), which swash does not draw. Gradients that go around a point
  are drawn in one colour, as tiny-skia has none.
- `src/text.rs`, `to_attributes`: italics are the upright letters, slanted. Asked for by its
  style, an italic font shuts out all others in cosmic-text: with none bundled, Latin was drawn
  upright and every other script as boxes.
- `src/layout.rs` (new): `iced_winit` lays each window out in a `layout::pass`, by which
  `iced_wgpu` knows the measures of a whole window's layout, which go over every picture it
  has, from those widgets make as they draw or a menu is laid out by itself.

## iced_winit

Android (`crates/android`):

- `src/lib.rs`: `ANDROID_APP`, which the app's `android_main` sets to its activity before it
  runs the window, and `run` hands to winit's event loop (`with_android_app`), the one thing
  an Android event loop cannot start without. Upstream has no way to pass it.
- `src/lib.rs`, `Runner`: on Android a window can only be made once the activity has handed
  over its surface (winit's `resumed`); windows asked for before that (the app's first one,
  at boot) wait in `deferred` and are made then. Upstream made it at once and the renderer
  panicked on an unavailable window handle. The same holds each time the app goes to the
  background: from `suspended` until the next `resumed` nothing draws, and on `resumed` each
  window gets a new wgpu surface on the activity's new one. Upstream drew on, found the
  surface lost, and panicked making a new one before Android had handed it over. What a window
  had on the graphics card (its surface, pictures and letters) goes as it is suspended
  (`Window::rest`), as an app in the background is ended sooner the more it holds.
- `src/conversion.rs`: key events on Android take the Wasm path (`logical_key`, `text`),
  since winit has no `modifier_supplement` there.

What is drawn, and when:

- `src/lib.rs` (`park`, `unpark`) and `src/window.rs` (`Window::hidden`, `Window::redraw`): a
  hidden window is neither drawn nor has its view built. Upstream rebuilt every window's view
  after every message and asked every window for a frame, and X11 draws a hidden window's
  frames like a shown one's: with the summon window kept hidden (`crates/ui/src/shell.rs`),
  half the frames drawn while scrolling, resizing or typing in the full window were its. Hiding
  is known from the program's own ask (`window::set_mode` with `Mode::Hidden`), not asked of
  the window system each frame. A window made with `visible: false` is drawn, as upstream,
  until the program hides it that way: its first frames make its surface and renderer ready
  while nobody waits (the shell hides its summon window after one). A window that hides keeps
  its user interface as a cache (widget state such as focus and scroll offsets stays); widget
  operations do not reach it while hidden. As it shows, its view is built from what the program
  holds then, before the window maps, and a frame is asked for; until that frame the window
  system shows what the window last drew while shown, which is why the shell keeps the summon
  window that goes on screen until its fresh first view is drawn.
- `src/lib.rs` (`unchanged`, `only`, `every`): the program's `update` can say which windows show
  what a message changed: none, one, or all of them, as of one that it says nothing of. All that
  is said of one message counts, and a batch changes what its messages do together (`Draws`).
  Upstream built every window's view after every batch and drew every window: here only those
  named are built, and asked for a frame, so that typing in one or scrolling it costs the others
  nothing. The shell (`crates/ui/src/shell.rs`) says it of every message to a window
  (`Message::shows`): of a change to the index that starts a search in each, say, that it changes
  none, as the results come as one later message with the new status, and drawing for the change
  too would draw the old results again.
- `src/lib.rs` (`soon`) and `src/window.rs` (`Window::soon`): the program's `update` can also say
  that a change is worth drawing with the next one, which is about to come. The window is drawn with
  that, or by itself after the time given: a typed letter is drawn with its results.
- `src/lib.rs` (`wake`): a window that is not built stays a cache, as a hidden one does, until it
  gets an event, a frame or a widget operation. An operation (moving the focus) reaches every
  window, and draws them all. At the next pointer event of
  a window left without a frame (`undrawn`), its widgets are told of a frame that is not drawn,
  with the pointer where the last one had it (`drawn_with`): iced's notice a change of hover only
  against what they showed in a frame.
- `src/lib.rs`, `Action::Close`: the window is hidden before it is let go. It is destroyed with
  its last handle, and a graphics driver that hung while it started (iced_wgpu's `Rules` below)
  may keep one until the program ends.
- `src/lib.rs`, `park`: a window that hides resets its renderer to a rectangle of nothing, at
  which `iced_wgpu` and `iced_tiny_skia` let go of the pictures it showed (a document's pages
  are about 5 MB each). It uploads them again if it shows them when it comes back.
- `src/lib.rs`, `restart_graphics`: when a frame fails because the graphics card was lost (its
  driver was updated or reset, the card was taken out) or is out of memory, the compositor and
  every window's surface and renderer are made again, through the same fallback as at the
  start. Upstream ended the program for either. All the old ones go first (`Window::release`,
  `Made`): while anything holds the lost device, Direct3D 12 makes no other for the card, and
  Android no second surface for a window. A surface that is lost by itself is replaced in the
  same order (`renew_surface`). Any other failed frame is tried again after 100 ms rather than
  at once, which kept a processor busy for as long as the error stayed.
- `src/window.rs` (`Window::show`, `Window::presented`): on Windows a window is cloaked from when
  it is shown, or shown again after it was hidden, until its next frame. Upstream showed it blank
  for that long, a flash of white, or with what it last drew.
  Each time a new surface has its first frame, `FIRST_FRAME` is called: the Android activity
  keeps the system's start screen until then.
- `src/lib.rs`: the program can ask for the system's theme before its first window and gets the
  right answer. Upstream looked for it as the event loop first ran, before `resumed` had sent it,
  so on Windows and Android it was none, and the real one came after the first frame. As a window is
  made the event loop is asked again, not the window: on X11 and Wayland that knows no theme, and
  took back what the desktop's portal had said, so a dark desktop's window ended up light.
- `src/window.rs` (`Pace` and `Refresh`): the software renderer draws at most as often as the
  display the window is on refreshes, 60 times a second where the system does not say. Nothing
  made it wait for the screen, and an animation drew over 200.

What the app is told:

- `src/a11y.rs` (new) and `src/lib.rs`: a way in for a screen reader, which iced 0.14 lacks.
  After each frame a window draws, the reader the app sets (`a11y::set_reader`) may run a
  widget operation over it; `crates/ui/src/a11y` reads the texts, fields and lists it
  shows. What the screen reader asks back (`a11y::send`: a tap, a wheel turn) is turned into
  that window's own touch and wheel events at the start of `AboutToWait`, so every
  widget answers it as it would a finger. Sending wakes the loop with a `RedrawAll`. The
  reader also hears of each window as it is made, before it is shown, and of its events:
  the desktop's accessibility (accesskit_winit, `crates/ui/src/a11y/desktop.rs`) needs both.
- `src/lib.rs`: `graphics`, the backend and adapter of the renderer once it is made. iced
  falls back to its software renderer by itself when no graphics adapter works and does not
  tell the program; the window uses this to draw for the renderer it really got and to name it
  in its crash log (`crates/ui/src/crash.rs`). Upstream has it only through `system::information`,
  behind the `sysinfo` feature, which reads every process on the machine.
- `src/turn.rs` (new): each turn of the window's thread is timed, and the program told of the
  long ones, with what they were spent on, for its log of freezes (`crates/ui/src/slow.rs`).
  iced's own spans (`iced/debug`) go to a viewer over the network and are not in a released
  build.

It also allows `deprecated`: upstream calls `try_next`, which newer `futures` deprecates.

## iced_wgpu

- `src/image/atlas.rs` (and the one call in `src/image/cache.rs` that asked for the atlas's bind
  group whether or not it used it): each window renderer's image atlas, which holds the icons,
  file icons and row pictures it draws, has layers of 512 by 512 (1 MiB) instead of 2048 by
  2048 (16 MiB), and its texture is made at its first upload rather than with the renderer. The
  full window and the hidden summon window took 32 of the 47 MB of GPU memory the app used at
  rest, for icons that fit in a fraction of a layer; now they take 2 MiB. A picture larger than
  a layer is split across layers, as upstream splits one larger than 2048; the preview pane's
  pictures do not go through this atlas (iced uploads them to one of their own).
- `src/image/atlas.rs`, `src/image/atlas/`, `src/image/mod.rs` and `src/image/cache.rs`: a picture
  with an atlas of its own gets one of its own width and height, or of equal parts of it where a
  side is longer than 2048. Upstream's is a square of the longer side: 8 MB for a page of 1000 by
  1414, which takes 5.7. A picture one pixel narrower or lower than its layer has padding at the
  far side too (`atlas/allocator.rs`): upstream's had none, and blended with what the texture
  held there. `image::tests` draws pictures of every shape and reads them back, where there is a
  graphics driver.
- `src/image/cache.rs` and `src/image/atlas.rs` (`upload_alone`): a picture of 2 MB or more is
  uploaded with the first frame that has it. Upstream gave it to its worker thread and drew
  nothing in its place until a later frame, so the preview flashed at every photo and page it
  went to, or back to. `image::tests` reads back that first frame.
- `src/window/compositor.rs`, `window::prepare` (new): the app starts making the wgpu instance on
  a thread of its own once it knows it will open a window, and the compositor takes it when it
  is made for the backends it asks for. Making the instance loads the system's graphics
  drivers, which upstream did on the main thread after the window was made: about 50 of the 100
  to 150 ms the first frame took on a software Vulkan driver (llvmpipe), where the first frame now
  comes about 25 ms sooner.
- `src/window/compositor.rs`, `watch` and `on_device`: a device that is lost, or out of memory, is
  noticed (wgpu tells only a callback), and the frame drawn on it ends with
  `SurfaceError::DeviceLost` (new in `iced_graphics`) instead of a panic; `iced_winit` then
  starts the graphics card again. Lost three times in ten minutes, it is given up for the run
  (`start::lost`), and the processor draws the windows: on Windows through WARP, its own
  Direct3D 12 adapter, also when a lost card does not start at all, and elsewhere, or once WARP
  is lost as often, through iced's software renderer. That one draws with GDI on Windows, which
  shows nothing of it in a window a Direct3D 12 swapchain has presented to. `was_lost` tells the
  app, for its words in Settings. A loss asks for a frame, since the thread that uploads
  pictures may be the one to find it. `Unwound` lets go of a frame's texture
  when drawing it unwinds: on Vulkan, wgpu panics when a surface is dropped with one still out.
  To see it work, patch in a `wgpu-core` that returns `DeviceError::Lost` from its submit,
  present, acquire or buffer call every so many times; `Device::destroy` takes another path.
- `src/window/compositor.rs`: the device is asked for the card's own largest texture. Upstream
  asked for 8192 pixels, or 2048 on an old card, and a window larger than that was an error
  that ended the program.
- `src/image/vector.rs`: installed fonts are read only once an SVG asks for one, for its words,
  as in `iced_tiny_skia`; upstream read all of them for each window's first icon, on the
  window's thread. An SVG that is laid out but out of view stays parsed.
- `src/image/raster.rs`, `trim`, and `src/image/cache.rs`: the first frame after a layout
  (`iced_graphics`'s `layout::pass`) takes the pictures off the graphics card that the window no
  longer has: that layout did not measure them, nor were they drawn since. Pages scrolled out of
  view stay, up to 48 MB of them (`AWAY`), so scrolling back finds them there. Upstream
  looked only when a new picture came, and kept the last one's until then. The staging memory
  of a large upload goes with it.
- `src/quad.rs`: a layer's buffers start with room for 64 quads and one gradient instead of 2,000
  of each: 768 KiB for every layer of every window, of which the app fills a few.
- `src/triangle.rs`, `src/quad/gradient.rs`: the pipelines that draw meshes and gradients are made
  the first time one is drawn. Upstream compiles their shaders with the renderer, before the first
  frame, and the app draws neither. They work as before if it ever does.
- `Cargo.toml`: guillotiere 0.7, which vello brings in anyway, instead of a second copy at 0.6.
- `src/window/compositor.rs`, `Rules`, which `prepare` takes: how long the first compositor may
  take, counted from that call. The instance, and then the adapter, the device and the
  pipelines, are made on threads of their own; one that is late is left behind, `request`
  returns an error, and iced falls back to its software renderer. Upstream waits for as long as
  a driver takes, with no window on screen. A card that was lost has 20 seconds to start again
  (`AGAIN`): the whole program waits for it. `steps` and `late` say how far the graphics card got
  and when, for the app's log of slow starts (`crates/ui/src/startup.rs`).

- `src/window/compositor.rs`, `desktops_adapter`: of several graphics cards the one the desktop is
  on, which the system names first. Upstream asks for the fastest, which in a laptop with two
  wakes the one that otherwise sleeps, for as long as the program runs. `WGPU_POWER_PREF`
  (`low`, `high`) still decides.
- `src/window/compositor.rs`, `Rules::processor`: an adapter that draws with the processor
  (llvmpipe, WARP) is passed over for iced's software renderer, which is better at it
  (`crates/ui/src/launch.rs` has the numbers), but for WARP once a card was lost.
- `src/window/surface.rs` (new): on Windows with Direct3D 12, a window's frames are the content of a
  DirectComposition visual, over a sheet of the program's background colour. A swapchain made for
  the window itself, wgpu's way, has its last frame stretched to the window's new size from each
  step of a resize until the next frame, so that all in it jumped up or down and back; a visual
  shows it as it is. The sheet is what shows in the strip that a larger size uncovers, which is
  see-through without it. Recorded from the screen of a PC with an RTX 2070 (2026-12-25), with the
  bottom edge moved 8 pixels at a time: rows out of place in 348 of 782 frames wgpu's way, and in
  none of 776 this way. With the top edge it is the footer that is a step late.
  Where the visuals cannot be made, and with `WGPU_DX12_PRESENTATION_SYSTEM=hwnd`, it is wgpu's
  way.
- `src/window/compositor.rs`, `create_renderer`: what the renderer before it had on the card is let
  go at once; wgpu would hold on to it until the next frame.

## iced_tiny_skia

The software renderer, which the window gets where no graphics card works, with changes to
what a frame costs. The pixels stay the same (tests in the crate compare them; a shape's blend
may round by a few in 255), but for text, which is drawn as the graphics card draws it. Measured
under Xvfb (the results list with the preview pane, 2026-12-22): a frame of wheel scrolling went from 87 ms to 2 at 1280 by 800, and from about 3 s
to 8 ms at 3840 by 2160 (200%). It relies on two of `iced_graphics`'s changes above, the weak
references and the area of centred text.

- `src/clip.rs` (new): the clip is a rectangle, and the mask tiny-skia wants for it is made only
  when a shape crosses the clip's edge. Upstream cleared and filled a mask of the whole window
  for every layer in every damaged region and for every cut text: most of a frame.
- `src/damage.rs` (new), `Layer::damage`, `layers_damage` in `src/window/compositor.rs`: two frames'
  primitives are lined up before they are compared, so one more quad or layer (a row under the
  pointer, a menu) does not make everything after it count as changed. Regions are joined
  wherever that is cheaper, not only with the next one by distance from the corner.
- `src/engine.rs`, `cut_to`: a plain box is cut to the clip instead of blended whole through the
  mask. A shadow is clipped like the rest; upstream drew it over what was not redrawn.
- `src/engine.rs`, `trim`: icons and pictures stay cached while any layer shows them. Upstream
  dropped those outside the damaged regions, and parsed and drew them again next time.
- `src/raster.rs`, `dimensions`: a picture given as pixels is measured by the size it says, not
  by making the copy it is drawn from. Laying out a PDF's pages made one of every page, in view
  or not: 4 MB each.
- `src/text.rs`: glyphs are placed and drawn as with the graphics card (`text::glyph`), their
  coverage corrected alike. They are blended directly instead of through a tiny-skia pipeline each, and
  cached as coverage, not once per colour, so fading text is not rasterized again every frame.
- `src/window/compositor.rs`: a font loaded since the last frame redraws the whole window.
- `src/vector.rs`: installed fonts are read only once an SVG asks for one, for its words. Upstream
  read all of them for each window's first icon.
- `Cargo.toml`: kurbo 0.11, which resvg brings in anyway, instead of a second copy at 0.10.

## cryoglyph

iced's wgpu text renderer. Where a glyph goes and its picture come from `iced_graphics`'s
`text::glyph` (above), as they do for the software renderer.

- `src/shader.wgsl`, `text_coverage`: iced blends on sRGB values (`web-colors`, an iced default),
  which draws the edges of light text too faint and of dark text too heavy. Coverage is corrected
  for the text's colour as DirectWrite does it, by a gamma and a contrast (`text::glyph::Tone`,
  given to the pipeline as constants), which on Windows are the system's own. `Tone::corrected` is
  the same in Rust. The formula is Windows Terminal's (MIT, `iced_graphics/LICENSE-MICROSOFT`).
- `src/stripes.wgsl` and `src/cache.rs` (`BY_CHANNEL`): text smoothed by an LCD's stripes, whose
  pictures sit in the colour atlas. Each channel is covered by an amount of its own, which takes
  dual-source blending: `iced_wgpu`'s compositor asks the card for it only when such text is
  wanted, and without it text is smoothed by shades of grey.
- `src/text_atlas.rs`: the glyph rasterizer lives as long as the atlas. Upstream made one for
  every layer of every frame. An atlas that grows is copied by the card; upstream drew every
  glyph in it again.
- `src/shader.wgsl`: an emoji fades with its text.

## winit

GameActivity hands the soft keyboard's text over as a whole buffer with a composing region
(`InputEvent::TextEvent`) and its action key as `TextAction`, and upstream dropped both, so only
hardware keys reached the app.

- `src/platform_impl/android/ime.rs` keeps a copy of the committed buffer and turns each new
  one into Backspace presses (one per grapheme, as the query field deletes) for what was taken
  back, `Ime::Commit` for what was added and `Ime::Preedit` for the word being composed. Edits
  are counted from the end of the text, which is how a search line is typed. Java's offsets
  are UTF-16 units. Its tests run in `crates/ui` (`field::soft_keyboard` compiles the file in).
- `src/platform_impl/android/mod.rs`: the two events are handled (the action key is sent as
  Enter); `set_ime_allowed(true)` empties the keyboard's buffer and the copy together, and
  `set_ime_allowed(false)` leaves both, since the keyboard commits its last word as it closes.
  `set_ime_allowed(true)` no longer shows the keyboard: iced allows input whenever a field has
  focus, which on a phone is at start and on every return from another app, so the keyboard
  covered half the screen uninvited. The app shows it when a field is tapped
  (`crates/ui/src/touch.rs`).
- `src/platform_impl/android/mod.rs`: `Window::theme` and the system theme read the
  configuration's night mode, and a `ConfigChanged` that flips it sends `ThemeChanged`.
  Upstream answered `None`, so the app's "System" theme stayed light in Android's dark mode.
  The NDK's configuration keeps the night mode the activity started with when the activity
  takes a uiMode change in place (as ours does), so `platform::android::set_night_mode` lets
  the app answer instead (`crates/android` asks `MainActivity.isNight`).
- `src/platform/android.rs`: `empty_soft_keyboard`, which the app calls when it clears the
  search line itself (Esc or Back), so the keyboard does not go on from words that are gone.
- `Cargo.toml`: `unicode-segmentation` on Android too, and no dependencies for the back ends
  left out.
- `src/platform/windows.rs` (`WindowExtWindows::set_cloaked`): keeps a shown window off the
  screen, for `iced_winit`'s `Window::show`.
- `src/platform_impl/windows/event_loop.rs` (`WM_NCCALCSIZE`) and `window_state.rs`
  (`adjust_rect`): a window without decorations that has a shadow (the summon window) has one line
  above its client area, which Windows needs for the shadow, and is that much higher. Upstream
  moved the client area down by the line but left the window as high as it, so the last line lay
  outside. Windows then squeezed each frame into the lines that show, 460 into 459, which blurred
  all the text. The sizes winit answers do not tell.
- `src/platform_impl/linux/x11/window.rs` (`refresh_dpi_for_monitor`): when the desktop's scale
  setting changes, the window keeps the new scale. Upstream sent the event with it but went on
  answering `scale_factor` with the old one, so the resize that follows put the window back to
  the old scale: a larger window with everything drawn small.

## zbus

The advisory is fixed in 6.9.0 only, and five libraries the window needs still ask for zbus 5.
cargo-deny does not look at a crate in this folder, so nothing warns of a later advisory on it.

- `src/message/field_code.rs` and `src/message/fields.rs`: a header field with a code that zbus does
  not know is skipped, as the D-Bus specification has it. Upstream took the message for a broken one
  and stopped reading, so another program on the session's bus could end the app's connection, and
  with it the tray icon, the screen reader's and the desktop's answers.
- `src/connection/socket/mod.rs` (`receive_readable`): a message whose header fields cannot be read
  (code 0, say, which the specification forbids) is dropped, and the next one read. zvariant 5 still
  fails on some that are allowed: an unknown field that names a file descriptor the message did not
  bring, or one that nests 32 arrays or structures.
- `src/message/header.rs`, `known_flags`: a flag that zbus does not know is left out of the message's.
  Upstream stopped reading there too, and this one every bus passes on; unknown fields only some do
  (dbus-broker, and dbus-daemon before 1.13).

## tesseract and leptonica

Tesseract 5.5.6 reads scanned pages, and Leptonica 1.87.0 is the picture library it stands on. Both
are the released sources, with nothing changed but files left out: Tesseract's training tools,
older recognizer and output formats, and every Leptonica file that the program does not link.
Neither is built with a library for reading picture files, since pages come as pixels.

`crates/ocr/build.rs` compiles them with the `cc` crate, so a build needs a C++ compiler but no
CMake. What their own build systems would generate (`config_auto.h`, `version.h`, `endianness.h`)
is in `crates/ocr/native`. For a new version, copy its files over these, and add one that the
linker asks for. A pull request that touches them is built and tested with Microsoft's
compiler too (`.github/workflows/ocr.yml`).
