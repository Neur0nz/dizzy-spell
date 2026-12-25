//! The terminal: taken over whole while the interface shows, and given back as it was, also when
//! the program panics.

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute, style::Print};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{self, BufWriter, IsTerminal, Write};
#[cfg(unix)]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Leave the characters of a line in the order written: ECMA-48's bidirectional support mode,
/// off. `text` puts names in reading order; a terminal that does too would undo it.
const KEEP_ORDER: &str = "\x1b[8l";
const REORDER: &str = "\x1b[8h";

type Out = BufWriter<Box<dyn Write>>;

/// Standard output, or standard error while the output is taken for the path picked.
fn out(picks: bool) -> Box<dyn Write> {
    match picks {
        true => Box::new(io::stderr()),
        false => Box::new(io::stdout()),
    }
}

/// Whether the interface can show, and then whether it picks a path: a terminal to read keys
/// from, and one to draw on. `$(dizzy)` takes the output, and the drawing goes beside it.
pub fn possible() -> Option<bool> {
    let dumb = std::env::var_os("TERM").is_some_and(|t| t == "dumb");
    if dumb || !io::stdin().is_terminal() {
        return None;
    }
    match (io::stdout().is_terminal(), io::stderr().is_terminal()) {
        (true, _) => Some(false),
        (false, true) => Some(true),
        (false, false) => None,
    }
}

pub struct Screen {
    pub terminal: Terminal<CrosstermBackend<Out>>,
    picks: bool,
    /// The signal that asked the program to end, or 0.
    #[cfg(unix)]
    told: Arc<AtomicUsize>,
}

impl Screen {
    pub fn open(picks: bool) -> io::Result<Screen> {
        let backend = CrosstermBackend::new(BufWriter::new(out(picks)));
        let screen = Screen {
            terminal: Terminal::new(backend)?,
            picks,
            #[cfg(unix)]
            told: Arc::default(),
        };
        #[cfg(unix)]
        for signal in [libc::SIGTERM, libc::SIGINT] {
            let told = Arc::clone(&screen.told);
            signal_hook::flag::register_usize(signal, told, signal as usize)?;
        }
        let main = std::thread::current().id();
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            give_back(picks);
            before(info);
            // The interface would wait for a dead thread forever.
            if std::thread::current().id() != main {
                std::process::exit(101);
            }
        }));
        screen.take()?;
        Ok(screen)
    }

    fn take(&self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        execute!(
            out(self.picks),
            EnterAlternateScreen,
            Print(KEEP_ORDER),
            // GNOME's terminal keeps the mode with each line, from when the line was last cleared.
            Clear(ClearType::All),
            EnableMouseCapture,
            EnableBracketedPaste,
            cursor::SetCursorStyle::SteadyBar,
        )
    }

    /// Give the terminal to `f`, such as an editor, and take it back.
    pub fn lend<T>(&mut self, f: impl FnOnce() -> T) -> io::Result<T> {
        give_back(self.picks);
        let out = f();
        self.take()?;
        // Ctrl+C in an editor is a signal to every program of the terminal, and meant for it.
        #[cfg(unix)]
        let _ = self.told.compare_exchange(
            libc::SIGINT as usize,
            0,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        // Not `clear`, which asks for the cursor's place on standard output, also where that is
        // the shell's to read.
        let size = self.terminal.size()?;
        self.terminal.resize(size.into())?;
        Ok(out)
    }

    /// Whether another program asked this one to end.
    pub fn told_to_end(&self) -> bool {
        #[cfg(unix)]
        return self.told.load(Ordering::Relaxed) != 0;
        #[cfg(not(unix))]
        false
    }

    /// Give the terminal back; then end as a signal does, if one asked for that.
    pub fn close(self) {
        #[cfg(unix)]
        let told = self.told.load(Ordering::Relaxed);
        drop(self);
        #[cfg(unix)]
        if told != 0 {
            let _ = signal_hook::low_level::emulate_default_handler(told as libc::c_int);
        }
    }

    /// Ask the terminal to put `text` on the clipboard of the computer it runs on: the only way
    /// there over SSH.
    pub fn copy(&self, text: &str) -> io::Result<()> {
        use crossterm::clipboard::CopyToClipboard;
        execute!(out(self.picks), CopyToClipboard::to_clipboard_from(text))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        give_back(self.picks);
    }
}

fn give_back(picks: bool) {
    let _ = execute!(
        out(picks),
        DisableBracketedPaste,
        DisableMouseCapture,
        Print(REORDER),
        cursor::SetCursorStyle::DefaultUserShape,
        cursor::Show,
        LeaveAlternateScreen,
    );
    let _ = terminal::disable_raw_mode();
}
