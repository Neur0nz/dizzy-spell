//! The desktop binary: everything is in the library (`../lib.rs`).

// A window program on Windows: no console window opens beside it (closing one would close
// the app). What it prints to stderr, such as `DIZZY_TRACE_STARTUP` timings, then goes
// nowhere unless redirected.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> iced::Result {
    dizzy_ui::main()
}
