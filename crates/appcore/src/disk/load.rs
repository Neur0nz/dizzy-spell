//! Making a page.

use super::*;

/// Rows read beyond those in view, on either side, so that a small scroll shows them at once.
pub(super) const AHEAD: usize = 40;

/// Make the page `ask` wants, from `old` where that still holds, with what fits of `beside`.
/// `fresh` looks at the index as it is now; without it `old`'s state of the index is kept.
///
/// A folder that has gone shows as the nearest one above it that is there (`Page::ask` says
/// which), from its first row, and a selected entry that has gone is no longer selected.
pub fn load(
    engine: &Engine,
    beside: &Arc<Beside>,
    mut ask: Ask,
    old: Option<&Page>,
    fresh: bool,
    stop: &Stop,
) -> Result<Page, No> {
    ask.lens = ask.lens.trim().to_string();
    let changed = |s: &State| engine.generation() != s.generation || engine.roots() != s.roots;
    let seen = old.filter(|p| p.ask.lens == ask.lens && !(fresh && changed(&p.state)));
    let state = match seen {
        Some(p) if p.is_with(beside) => p.state.clone(),
        _ => {
            let seen = match seen.map(|p| &p.state) {
                Some(s) => (s.space.clone(), s.generation, s.lens.clone()),
                None => look(engine, &ask.lens, stop)?,
            };
            let old = old.map(|p| &*p.state);
            Arc::new(State::new(engine, beside, old, seen))
        }
    };
    // Its lists and its map are the same with the same measures in them, or with none.
    let alike = |s: &State| s.lens.is_some() || Arc::ptr_eq(&s.rest, &state.rest);
    let kept = seen.filter(|p| alike(&p.state));
    let space = &state.space;
    let at = loop {
        match state.folder(&ask.folder) {
            Some(f) => break f,
            None if !ask.folder.pop() => {
                ask.folder = PathBuf::new();
                break state.folder(&ask.folder).expect("the top is always there");
            }
            None => ask.rows = 0..ask.rows.len(),
        }
    };
    // Of the same folder in the same state.
    let kept = kept.filter(|p| p.ask.folder == ask.folder);
    let tree = Weighed(&state);

    // The map and the types each read all that is beneath the folder: side by side.
    let (picture, types) = std::thread::scope(|s| {
        let picture = s.spawn(|| {
            let area = ask.area.filter(|a| a.width > 0 && a.height > 0)?;
            let kept = kept.and_then(|p| p.picture.clone());
            let kept = kept.filter(|p| p.map.area == area);
            if let Some(p) = &kept {
                if p.colours == ask.colours {
                    return kept;
                }
            }
            let map = match kept {
                Some(p) => p.map.clone(),
                None => treemap::lay(&tree, at, area, &|| stop.stopped())?,
            };
            // Much the same as before a change: the picture stays, so that nothing jumps.
            let before = old.filter(|p| p.ask.folder == ask.folder && p.ask.lens == ask.lens);
            let before = before.and_then(|p| p.picture.as_ref());
            if let Some(b) = before.filter(|b| b.colours == ask.colours && b.map.looks_like(&map)) {
                return Some(Arc::new(Picture {
                    map: map.placed_as(&b.map),
                    pixels: b.pixels.clone(),
                    colours: b.colours,
                }));
            }
            let pixels = Pixels::new(map.paint(&ask.colours));
            Some(Arc::new(Picture {
                map,
                pixels,
                colours: ask.colours,
            }))
        });
        let types = match kept {
            Some(p) => Some(p.types.clone()),
            None => match (&state.lens, at.index) {
                (_, None) => Some(Vec::new()),
                (Some((h, lens)), Some(i)) => space.matched_by_type(h, lens, i, &stop.watch),
                (None, Some(i)) => space.by_type(i, &stop.watch),
            }
            .map(Arc::new),
        };
        (picture.join().expect("the map is laid out"), types)
    });
    if stop.stopped() {
        return Err(No::Stopped);
    }
    let types = types.ok_or(No::NoIndex)?;
    let kinds = match kept {
        Some(p) => p.kinds.clone(),
        None => Arc::new(by_kind(&types, &state.beside(at.rest))),
    };
    let lines = match kept.filter(|p| p.ask.open == ask.open) {
        Some(p) => p.lines.clone(),
        None => {
            let open = ask.open.iter().filter_map(|p| state.folder(p)).collect();
            let mut lines = Vec::new();
            contents(&tree, at, 0, &open, &mut lines);
            Arc::new(lines)
        }
    };
    let largest = match kept.and_then(|p| p.largest.clone()) {
        Some(l) => Some(l),
        None if ask.tab == Tab::Largest => Some(Arc::new(largest(&tree, at, LARGEST, stop)?)),
        None => None,
    };
    let (bytes, files) = match &state.lens {
        Some(_) => (tree.of(at), types.iter().map(|t| t.files).sum()),
        None => state.total(at),
    };
    let found = kept.filter(|p| Arc::ptr_eq(&p.ask.found, &ask.found));
    let tidy = match found {
        Some(p) => p.tidy.clone(),
        None => Arc::new(suggestions(&state, &ask, bytes)),
    };
    let tidy_lines = match found.filter(|p| p.ask.rules == ask.rules) {
        Some(p) => p.tidy_lines.clone(),
        None => Arc::new(tidy_lines(&tidy, &ask.rules, bytes)),
    };
    let mut page = Page {
        tidy,
        tidy_lines,
        bytes,
        files,
        whole: state.total(at).0,
        online: match &state.lens {
            Some(_) => 0,
            None => state.online(at),
        },
        at_least: state.at_least(at),
        closed: state.closed(at),
        picture,
        types,
        kinds,
        lines,
        largest,
        entries: (0, Arc::default()),
        selected: None,
        drive: state.drive_of(at),
        state: state.clone(),
        ask,
    };
    page.entries = match kept.filter(|p| {
        p.ask.tab == page.ask.tab
            && p.ask.open == page.ask.open
            && p.has_found(&page.ask)
            && p.covers(&page.ask.rows)
    }) {
        Some(p) => p.entries.clone(),
        None => {
            let (lines, rows) = (page.lines(), &page.ask.rows);
            // A list that got shorter is scrolled back to its last rows.
            let last = lines.len().saturating_sub(rows.len());
            let from = rows.start.min(last).saturating_sub(AHEAD);
            let to = (rows.end + AHEAD).clamp(from, lines.len());
            let read = lines[from..to].iter().map(|l| entry(&state, l.item));
            (from, Arc::new(read.collect()))
        }
    };
    // One that shows nowhere, such as a file the search does not match, is let go: what is done
    // to the selected entry must not be done to one nobody sees.
    let selected = page.ask.selected.as_ref().and_then(|p| page.find(p));
    page.selected = selected.filter(|s| s.line.is_some() || s.tile.is_some());
    if page.selected.is_none() {
        page.ask.selected = None;
    }
    if !stop.finish() {
        return Err(No::Stopped);
    }
    Ok(page)
}

/// The index as it is now, with `lens` weighed over it.
pub(super) fn look(engine: &Engine, lens: &str, stop: &Stop) -> Result<Seen, No> {
    let generation = engine.generation();
    let failed = || match stop.stopped() {
        true => No::Stopped,
        false => No::NoIndex,
    };
    if lens.is_empty() {
        let space = engine.space(&stop.watch).ok_or_else(failed)?;
        return Ok((Arc::new(space), generation, None));
    }
    let refused =
        |e: engine::ParseError| No::Lens(format!("\u{201c}{}\u{201d}: {}", e.word, e.reason));
    let h = engine.search(lens, Sort::default()).map_err(refused)?;
    if let Some(why) = h.refused() {
        return Err(No::Lens(why.to_string()));
    }
    if !h.query().content.is_empty() {
        return Err(No::Lens("A search inside files cannot be weighed".into()));
    }
    let h = Arc::new(h);
    stop.searching(&h);
    let space = engine.space_of(&h, &stop.watch).ok_or_else(failed)?;
    let Some(lens) = space.lens(&h) else {
        return Err(match stop.stopped() {
            true => No::Stopped,
            false => No::Lens("Too many matches to weigh with this memory setting".into()),
        });
    };
    if let Some(e) = h.too_large() {
        return Err(refused(e));
    }
    Ok((Arc::new(space), generation, Some((h, Arc::new(lens)))))
}
