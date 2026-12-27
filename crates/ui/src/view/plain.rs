//! A line that looks like a row of the results and is none: it has no columns to choose, no matches
//! and no copies. The first view's lines and the entries of a previewed folder or archive are such.

use super::*;
use std::borrow::Cow;
use std::path::Path;

/// What a line shows, from its start to its end.
pub(crate) struct Plain<'a, 's> {
    pub icon: El<'a>,
    /// As it is shown (`data::shown`), whole.
    pub name: &'s str,
    pub font: iced::Font,
    /// Where it is, or what it is: in the caption size, in the room the name leaves.
    pub place: Place<'s>,
    /// Figures at the line's end, each in a column so wide.
    pub ends: Vec<(Cow<'a, str>, f32)>,
}

/// What stands after a name.
pub(crate) enum Place<'a> {
    Nothing,
    /// A folder, which keeps its end.
    Folder(&'a str),
    /// Words, which keep their start.
    Words(&'a str),
}

/// Less room than this for what stands after a name shows no more than a letter or two of it.
const PLACE_LEAST: f32 = 32.0;

/// The room a line `width` wide has for its name and place, beside its icon and its `ends`.
pub(crate) fn plain_room(width: f32, ends: impl IntoIterator<Item = f32>) -> f32 {
    let ends: f32 = ends.into_iter().map(|w| w + COL_GAP).sum();
    (width - tk::sizes().icon - 2.0 * COL_GAP - ends).max(0.0)
}

/// `line` in `width` pixels. In a wide line the name leaves the place its share, as in the results
/// (`tk::NAME_SHARE`); in one where that would be less than `tk::FOLDER_MIN` the name comes first,
/// and the place has what is left.
pub(crate) fn plain_row<'a>(t: Tokens, line: Plain<'a, '_>, width: f32) -> El<'a> {
    let s = tk::sizes();
    let room = plain_room(width, line.ends.iter().map(|(_, w)| *w));
    let share = room * tk::NAME_SHARE;
    let name_room = match line.place {
        Place::Nothing => room,
        _ if room - share < tk::FOLDER_MIN => room,
        _ => share,
    };
    let name = fit_text(line.name, name_room, s.body);
    let left = room - sans_width(&name, s.body);
    let name = label(data::name_shown(&name).into_owned(), s.body, t.ink).font(line.font);
    let place: El = match line.place {
        _ if left < PLACE_LEAST => Space::new().into(),
        Place::Nothing => Space::new().into(),
        Place::Folder(folder) => folder_label(folder, left, t.ink_faint).into(),
        Place::Words(words) => {
            let width = |g: &str| sans_width(g, s.caption);
            let words = cut_text(words, left, Cut::End, width);
            label(words, s.caption, t.ink_faint).into()
        }
    };
    let ends = line.ends.into_iter().map(|(words, w)| {
        container(mono(words, t.ink_muted).size(s.caption))
            .width(w)
            .align_x(Alignment::End)
            .into()
    });
    row![
        line.icon,
        // Clipped where the estimate of a name's width is short, so that the ends stay in line.
        container(name).max_width(name_room).clip(true),
        container(place).width(Length::Fill).clip(true),
    ]
    .extend(ends)
    .spacing(COL_GAP)
    .align_y(Alignment::Center)
    .into()
}

/// The extension of `path` as an icon is asked for by it: ASCII-lowercased, without its dot.
pub(crate) fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}
