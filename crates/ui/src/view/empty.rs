//! What stands in the list's place while a search reads files, and when it finds nothing.

use super::results::inside_words;
use super::*;
use crate::app::lead::Lead;

/// Where the empty state's words sit: in line with the names, where rows would be; on a touch
/// screen with the words typed over them.
fn empty_pad() -> Padding {
    let side = tk::LIST_PAD + tk::ROW_PAD + tk::sizes().icon + COL_GAP;
    Padding {
        right: if crate::system::touch() {
            tk::SPACE_XL
        } else {
            side
        },
        ..Padding::from([tk::SPACE_XL, side])
    }
}

/// The bottom bar's words for a search inside files: how many files it read, of how many.
pub(crate) fn read_so_far(p: &engine::ContentProgress) -> Option<String> {
    let unread = if p.unread > 0 {
        format!(", {} unreadable", group(p.unread))
    } else {
        String::new()
    };
    Some(match p {
        _ if p.unavailable => "Can't read files now".to_string(),
        _ if p.held => return None,
        _ if p.done => format!("Searched {}{unread}", files(p.read)),
        _ if !p.listed => format!("Finding files to read… {}", group(p.candidates)),
        _ => format!(
            "Searched {} of {}{unread}",
            group(p.read),
            files(p.candidates)
        ),
    })
}

/// The same in as few words as a phone's bar has room for, beside the button that stops it.
pub(crate) fn read_in_short(p: &engine::ContentProgress) -> Option<String> {
    Some(match p {
        _ if p.unavailable || p.held => return read_so_far(p),
        _ if p.done => files(p.read),
        _ if !p.listed => format!("{}…", group(p.candidates)),
        _ => format!("{} of {}", group(p.read), group(p.candidates)),
    })
}

/// Empty results of a search inside files: the question it asks before a long read, how far
/// it got, or why nothing came. `None` for any other search.
fn reading_state(app: &App) -> Option<El<'_>> {
    let t = app.tokens;
    let h = app.run.handle.as_ref()?;
    if h.query().content.is_empty() {
        return None;
    }
    let col = |title: String, detail: String| said(t, title, detail);
    let Some(p) = app.run.reading else {
        // No reader here (`Engine::set_text_source`), or a refusal the engine names.
        let why = app.run.refused.clone().unwrap_or_default();
        return Some(
            col("Can't search inside files".into(), sentence(&why))
                .padding(empty_pad())
                .into(),
        );
    };
    let c = if p.held {
        // Those an earlier search shows not to match are counted as read already.
        let to_read = p.candidates - p.read;
        let size = data::size(p.bytes - p.read_bytes);
        let mut detail = if p.listed {
            format!(
                "It reads {} ({size}), which can take a while.",
                files(to_read)
            )
        } else {
            format!(
                "It reads more than {} ({size} so far), which can take a while.",
                files(to_read)
            )
        };
        if p.share_candidates > 0 {
            let on = if p.share_candidates == to_read {
                "All of them are".to_string()
            } else {
                format!("{} of them are", group(p.share_candidates))
            };
            detail.push_str(&format!(
                " {on} on network shares, read over the network ({}).",
                data::size(p.share_bytes)
            ));
        }
        let anyway = primary(
            t,
            "Search anyway",
            tk::sizes().caption,
            tk::sizes().control,
            Message::ReadAnyway,
        );
        let ways = row![anyway]
            .extend(key_hint(t, "Enter"))
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center);
        col("Search inside these files?".into(), detail).push(container(ways).padding(Padding {
            top: tk::SPACE_SM,
            ..Padding::ZERO
        }))
    } else if p.unavailable {
        col(
            "Can't read files now".into(),
            "The file reader would not start. Try again in a moment.".into(),
        )
    } else if !p.done {
        col(
            "Searching inside files".into(),
            format!(
                "Read {} of {} so far; matches show here as they are found.",
                group(p.read),
                files(p.candidates)
            ),
        )
    } else if !p.listed {
        // Stopped before it had listed what it would read.
        let detail = match p.read {
            0 => "It stopped before it had found the files to read.".to_string(),
            n => format!(
                "It stopped while still finding files to read, with {} searched.",
                files(n)
            ),
        };
        col("Stopped".into(), detail)
    } else if p.candidates == 0 {
        col(
            "No files to search inside".into(),
            "None of the matching files is a kind this can read: text, Word, Excel, \
             PowerPoint, OpenDocument, HTML or PDF."
                .into(),
        )
    } else {
        let unread = if p.unread > 0 {
            format!(" {} could not be read.", group(p.unread))
        } else {
            String::new()
        };
        let one = h.query().content.len() == 1 && !h.query().content[0].contains(' ');
        col(
            format!(
                "No file holds {}",
                if one { "this word" } else { "these words" }
            ),
            format!("Searched {}.{unread}", files(p.read)),
        )
    };
    Some(c.padding(empty_pad()).into())
}

/// One faint line under the answer to a sum or a command.
fn under_lead<'a>(t: Tokens, words: &'static str) -> El<'a> {
    let words = label(words, tk::sizes().caption, t.ink_faint);
    let pad = Padding::from([tk::SPACE_MD, 0.0]).left(empty_pad().left);
    container(words).padding(pad).into()
}

/// Empty results say why, and what is true now.
pub(crate) fn empty_state(app: &App) -> El<'_> {
    let t = app.tokens;
    match &app.lead {
        Some(Lead::NoAnswer(why)) => {
            let title = match why.is_empty() {
                true => "Work something out",
                false => why.as_str(),
            };
            let such = "Try 20% of 350, 72 kg to lb, sin 30°, 255 to hex, roll 2d6 or \
                        today + 3 weeks.";
            return said(t, title, such).padding(empty_pad()).into();
        }
        Some(Lead::NoCommand) => {
            let such = "Such as ping example.com. Enter opens a terminal in your home folder and \
                        runs it there.";
            return said(t, "Run a command", such).padding(empty_pad()).into();
        }
        Some(Lead::Run(_)) => {
            let words = "It runs in your home folder, and the terminal stays open after it.";
            return under_lead(t, words);
        }
        // The answer is what was asked for: that no file has such a name is no trouble.
        Some(Lead::Answer(_)) if app.no_search() => return Space::new().into(),
        Some(Lead::Answer(_)) if app.run.error.is_none() && app.run.refused.is_none() => {
            let words = match &app.status {
                Status::Ready { .. } | Status::ReadOnly(_) => "No files match",
                Status::Failed(_) => "No files match, but indexing stopped",
                Status::Idle | Status::Indexing(_) | Status::CatchingUp(_) => "No files match yet",
            };
            return under_lead(t, words);
        }
        _ => {}
    }
    if let Some(ask) = app.asks_pages() {
        let (title, detail) = match ask.words.is_empty() {
            true => (
                "No settings to list",
                "This desktop does not say which pages its settings have.",
            ),
            false => (
                "No such page in the settings",
                "Try another word for it, or settings: alone for all of them.",
            ),
        };
        return said(t, title, detail).padding(empty_pad()).into();
    }
    if let Some(e) = reading_state(app) {
        return e;
    }
    if let Some(e) = &app.run.error {
        let why = format!("\u{201c}{}\u{201d}: {}.", data::shown(&e.word), e.reason);
        return said(t, "This search cannot be read", why)
            .padding(empty_pad())
            .into();
    }
    // A filter on an attribute the index does not keep: say so, and where to turn it on,
    // rather than "no matches".
    if let Some(why) = &app.run.refused {
        let mut words = capitalized(why);
        words.push_str(
            ", so this search cannot be answered. Turn it on under Extra details in Settings.",
        );
        let c = said(t, "Not indexed", words).push(
            container(quiet_at(
                t,
                row![label("Open settings", tk::sizes().caption, t.ink)]
                    .extend(key_hint(t, "Ctrl ,"))
                    .spacing(tk::SPACE_SM)
                    .align_y(Alignment::Center),
                false,
                Message::OpenSettings,
                tk::sizes().control,
            ))
            .padding(Padding {
                top: tk::SPACE_SM,
                // The button's words line up with the text above.
                left: -tk::SPACE_MD,
                ..Padding::ZERO
            }),
        );
        return c.padding(empty_pad()).into();
    }
    let inside = app.files_instead();
    let (title, detail) = match (
        &app.status,
        app.line.text.trim().is_empty() && app.line.filters.is_empty() && app.line.scope.is_none(),
    ) {
        (Status::Idle, _) | (Status::Indexing(_), true) => (
            "Reading your files",
            "Results appear here as soon as the first folders are read. You can type now."
                .to_string(),
        ),
        (Status::Failed(m), _) => ("Indexing stopped", m.clone()),
        (s @ (Status::Indexing(_) | Status::CatchingUp(_)), _) => (
            "No matches yet",
            crate::status::more_to_come_words(s).unwrap_or_default(),
        ),
        (Status::ReadOnly(m), _) => ("No matches", format!("Results as last saved: {m}")),
        // Advice that fits what narrows this search: its filters, its folder, or its words.
        (Status::Ready { .. }, _) => match (!app.line.filters.is_empty(), app.line.scope.is_some())
        {
            (true, _) => (
                "No matches with these filters",
                if crate::system::touch() {
                    "Other files may match without them.".to_string()
                } else {
                    "Remove a filter with its \u{d7}, or press Esc twice to start over.".to_string()
                },
            ),
            (false, true) => (
                "No matches in this folder",
                "Try fewer words, or search all your places.".to_string(),
            ),
            (false, false) if inside.is_some() => (
                "No names match",
                match app.list_words().len() {
                    1 => "The word can still be inside a file.".to_string(),
                    _ => "The words can still be inside a file.".to_string(),
                },
            ),
            (false, false) if app.look_inside.as_ref().is_some_and(|l| l.known > 0) => (
                "No matches",
                "Neither a name nor a file searched inside has it. Try fewer or shorter words."
                    .to_string(),
            ),
            (false, false) => (
                "No matches",
                "Try fewer or shorter words. Search looks at names and folders.".to_string(),
            ),
        },
    };
    let mut c = said(t, title, detail);
    // What else could find it: the same words inside files, or in other folders.
    let s = tk::sizes();
    let mut ways = row![].spacing(tk::SPACE_SM).align_y(Alignment::Center);
    if inside.is_some() {
        let words = inside_words(app);
        ways = ways
            .push(primary(
                t,
                words,
                s.caption,
                s.control,
                Message::SearchInside,
            ))
            // Enter opens what is selected over these words, if anything is.
            .extend(app.top_at.is_none().then(|| key_hint(t, "Enter")).flatten());
    }
    let scoped = app.line.scope.is_some() && matches!(app.status, Status::Ready { .. });
    if scoped {
        ways = ways.push(quiet_at(
            t,
            label("Search all places", s.caption, t.spell),
            false,
            Message::ClearScope,
            s.control,
        ));
    }
    // A keyboard has Esc for these.
    let filtered = crate::system::touch()
        && !app.line.filters.is_empty()
        && matches!(app.status, Status::Ready { .. });
    if filtered {
        ways = ways.push(quiet_at(
            t,
            label("Remove the filters", s.caption, t.spell),
            false,
            Message::ClearFilters,
            s.control,
        ));
    }
    if inside.is_some() || scoped || filtered {
        c = c.push(container(ways.wrap()).padding(Padding {
            top: tk::SPACE_SM,
            // A quiet button's words line up with the text above.
            left: if inside.is_some() { 0.0 } else { -tk::SPACE_MD },
            ..Padding::ZERO
        }));
    }
    c.padding(empty_pad()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use engine::Progress;
    use iced::Size;

    /// A touch screen has no Esc: a search that its filters leave empty has a button that takes
    /// them off, large enough for a finger.
    #[test]
    fn an_empty_search_by_touch_offers_to_remove_its_filters() {
        let size = Size::new(411.0, 860.0);
        let mut app = touch_window(Default::default(), size, 1.0);
        let _ = app.update(Message::QueryChanged("ext:pdf notes".into()));
        assert_eq!(app.line.filters.len(), 1);
        app.status = Status::Ready {
            unsaved: None,
            entries: 5,
        };
        app.list.set_total(0);
        let shown = placed(&app, size);
        assert!(!shown.iter().any(|(s, _)| s.contains("Esc")), "{shown:?}");
        let button = shown.iter().find(|(s, _)| s == "Remove the filters");
        let at = button.unwrap_or_else(|| panic!("{shown:?}")).1;
        let mut live = Live::new(app);
        live.press(at.center_x(), at.center_y() - 16.0);
        live.release();
        assert!(live.app.line.filters.is_empty());
        assert_eq!(live.app.line.text, "notes");
    }

    /// What follows an `=` and has no answer says why, where the results would be.
    #[test]
    fn a_sum_without_an_answer_says_why() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        let mut said = |text: &str| -> Vec<String> {
            let _ = app.update(Message::QueryChanged(text.into()));
            let texts = placed(&app, Size::new(1000.0, 600.0));
            texts.into_iter().map(|(s, _)| s).collect()
        };
        let has = |texts: &[String], s: &str| texts.iter().any(|t| t.contains(s));
        let texts = said("=100 usd to eur");
        assert!(has(&texts, "Currencies are left out"), "{texts:?}");
        assert!(has(&said("="), "Work something out"));
        let texts = said("=6*7");
        assert!(has(&texts, "42") && !has(&texts, "Try "), "{texts:?}");
    }

    /// Under the answer to a sum it says that no file matches, and only when that is known.
    #[test]
    fn under_an_answer_no_file_is_missed_before_all_are_read() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        let _ = app.update(Message::QueryChanged("6*7".into()));
        app.list.set_total(0);
        let ready = Status::Ready {
            unsaved: None,
            entries: 5,
        };
        for (status, words) in [
            (ready, "No files match"),
            (
                Status::Indexing(Progress::listing(5, None)),
                "No files match yet",
            ),
            (
                Status::Failed("why".into()),
                "No files match, but indexing stopped",
            ),
        ] {
            app.status = status;
            let shown = placed(&app, Size::new(1000.0, 600.0));
            assert!(shown.iter().any(|(s, _)| s == words), "{words}: {shown:?}");
        }
    }
}
