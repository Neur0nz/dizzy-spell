# The engine in a web page (experiment)

The app's own engine as a WebAssembly module, searching a home folder made up in the visitor's
browser. Not part of the app or the site yet.

    rustup target add wasm32-wasip1
    cd crates/web && cargo build --release --target wasm32-wasip1
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext \
      target/wasm32-wasip1/release/dizzy_web.wasm -o engine.wasm

`demo/` is the page: `engine.js` gives the module a clock and random numbers, `worker.js` runs it on
a thread of its own. `index.html` also needs `site/style.css`, `site/fonts`, `site/images`, the
`tokens.css` that `scripts/site.py` writes, and `{{icons}}` filled in from
`crates/ui/assets/symbols`.

Two sources of files (`src/made_up.rs`): `Home::fill` makes them, and `Home::from_list` reads a list
made beforehand.

Known limits: a page has one thread for the engine, so `content:` goes through every file found
before it answers (0.9 s among a million). Nothing is read from a disk or saved.
