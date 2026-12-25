//! The "Inside files" section: the folders whose files are kept ready to search inside, what is
//! known of each, and what the words kept take. Its model is `appcore::inside`.

use iced::widget::{column, row};

use super::*;
use crate::inside::{scan_words, state_words, Edit, Folder, Group, Model, Page, Tone, LANGUAGES};

fn say(e: Edit) -> Message {
    Message::Settings(Msg::Inside(e))
}

pub(super) fn section_of(app: &App) -> El<'_> {
    let t = app.tokens;
    let head = section(
        t,
        Section::Inside,
        "The files of these folders are read ahead, so that words in them are found as you type. \
         Other files are read only when you search inside them (content:report).",
    );
    let Some(page) = &app.settings.inside else {
        let words = note_text_owned(crate::inside::why_none(), t.ink_faint);
        let words = container(words).padding([tk::SPACE_MD, 0.0]);
        return boxed(t, head, vec![words.into()]);
    };
    let mut rows: Vec<El> = page.rows().iter().map(|f| folder(app, page, f)).collect();
    let mut adds = column![row![secondary(
        t,
        label("Add folders…", caption(), t.ink),
        Message::Settings(Msg::PickInside(None)),
    )]]
    .spacing(tk::SPACE_SM);
    let problems = page.problem.iter().chain(&page.report.problem);
    adds = adds.extend(problems.map(|p| note_text(p, t.danger)));
    rows.push(container(adds).padding([tk::SPACE_MD, 0.0]).into());
    let mut c = column![boxed(t, head, rows)];
    if page.chosen.any_on() {
        c = c.push(Space::new().height(tk::SPACE_MD));
        c = c.push(card(t, vec![scans(app, page)]));
    }
    if page.report.bytes > 0 {
        c = c.push(Space::new().height(tk::SPACE_MD));
        c = c.push(card(t, vec![kept(app, page.report.bytes)]));
    }
    c.into()
}

/// A folder: its path and state with the switch at the right, and under them what is open.
fn folder<'a>(app: &'a App, page: &'a Page, f: &Folder) -> El<'a> {
    let t = app.tokens;
    let path = f.path.clone();
    let share = if page.is_share(&path) { "Share" } else { "" };
    let ink = if f.on { t.ink } else { t.ink_muted };
    // As the results name a folder: from Home, where it is under it.
    let name = crate::data::place_path(&path);
    let title = path_line(t, name.clone(), ink, share.into(), t.ink_faint);
    let asking = page.asking.contains(&path);
    let changing = page.changing.as_ref() == Some(&path);
    let found = page.report.of(&path);

    let (words, tone) = match asking {
        true => (share_words(found), Tone::Plain),
        false => state_words(f, &page.report),
    };
    let ink = match tone {
        Tone::Plain => t.ink_muted,
        Tone::Busy => t.busy,
    };
    let mut state = row![note_text_owned(words, ink)].spacing(tk::SPACE_MD);
    let unread = found.filter(|r| f.on && r.unread > 0);
    let naming = page.naming.as_ref() == Some(&path);
    if let Some(r) = unread {
        let words = format!("{} could not be read", group(r.unread));
        state = state.push(link(t, words, Edit::Name(path.clone())));
    }
    if !asking {
        let words = if changing { "Done" } else { "Change types" };
        state = state.push(link(t, words.into(), Edit::Change(path.clone())));
    }

    let turned = path.clone();
    let switch = crate::switch::switch(t, f.on, switch_h(), move |on| {
        say(Edit::Turn(turned.clone(), on))
    });
    let switch = ringed(t, switch_h() / 2.0, switch);
    let mut end = row![crate::a11y::switch(switch, &name, f.on)]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
    // One that is offered comes back by itself.
    if !f.on && !page.offered.contains(&path) {
        end = end.push(remove(t, say(Edit::Remove(path.clone()))));
    }
    let head = column![title, state.wrap()].spacing(tk::SPACE_XXS);
    let mut c = column![row![head.width(Length::Fill), end]
        .spacing(tk::SPACE_XXL)
        .align_y(Alignment::Center)]
    .spacing(tk::SPACE_SM);
    if let Some(r) = unread.filter(|_| naming) {
        c = c.push(unread_files(t, f, r));
    }
    if asking {
        c = c.push(
            row![
                primary(t, "Read them", say(Edit::Answer(path.clone(), true))),
                secondary(
                    t,
                    label("Not now", caption(), t.ink),
                    say(Edit::Answer(path, false))
                ),
            ]
            .spacing(tk::SPACE_SM),
        );
    } else if changing {
        c = c.push(types(app, page, f)).push(except(app, f));
    }
    container(c).padding([tk::SPACE_MD, 0.0]).into()
}

/// What turning a share on does.
fn share_words(found: Option<&crate::inside::Found>) -> String {
    let files = match found.filter(|f| f.files > 0) {
        Some(f) => format!("{} ({})", counted(f.files, "file"), data::size(f.bytes)),
        None => "its files".into(),
    };
    format!("This reads {files} over the network once, and later only what changes.")
}

/// The files that cannot be read, by their place in the folder.
fn unread_files<'a>(t: Tokens, f: &Folder, found: &crate::inside::Found) -> El<'a> {
    let first = found.unread_first.iter().map(|p| {
        let inner = p.strip_prefix(&f.path).unwrap_or(p);
        note_text_owned(inner.display().to_string(), t.ink_muted)
    });
    let more = found.unread - found.unread_first.len() as u64;
    let more =
        (more > 0).then(|| note_text_owned(format!("And {} more.", group(more)), t.ink_faint));
    column![note_text(
        "Damaged, locked with a password, or too big. Their names are still found.",
        t.ink_faint
    )]
    .extend(first)
    .extend(more)
    .spacing(tk::SPACE_XXS)
    .into()
}

/// The kinds of files to read: a chip each, those typed, and a field for more.
fn types<'a>(app: &'a App, page: &'a Page, f: &Folder) -> El<'a> {
    let t = app.tokens;
    let groups = Group::ALL.map(|g| {
        let on = f.groups.contains(&g);
        toggle(t, g.name(), on, say(Edit::Group(f.path.clone(), g)))
    });
    let typed = f.types.iter().map(|ext| {
        let gone = say(Edit::RemoveType(f.path.clone(), ext.clone()));
        chip(t, &format!(".{ext}"), choices_room(app), gone)
    });
    let field = add_field(
        t,
        "Add a type, such as .log",
        &page.type_field,
        |text| say(Edit::TypeField(text)),
        say(Edit::AddTypes(f.path.clone())),
    );
    choices(
        app,
        "Types",
        groups.into_iter().chain(typed).collect(),
        field,
    )
}

/// The folders in it that are left out.
fn except<'a>(app: &App, f: &Folder) -> El<'a> {
    let t = app.tokens;
    let left_out = f.except.iter().map(|p| {
        let gone = say(Edit::RemoveExcept(f.path.clone(), p.clone()));
        chip(t, &f.inner_words(p), choices_room(app), gone)
    });
    let more = secondary(
        t,
        label("Leave out a subfolder…", caption(), t.ink),
        Message::Settings(Msg::PickInside(Some(f.path.clone()))),
    );
    choices(app, "Except", left_out.collect(), row![more].into())
}

/// The switch for scanned pages, and once it is on the languages they are read in.
fn scans<'a>(app: &'a App, page: &'a Page) -> El<'a> {
    let t = app.tokens;
    let chosen = &page.chosen.scans;
    let (words, _) = scan_words(&page.chosen, &page.report);
    let switch = switch_row(
        t,
        "Read scanned pages",
        "Finds PDFs that are only pictures of pages by the words on them (OCR). They are read on \
         this device, in the background, in about a second a page.",
        words,
        chosen.on,
        |on| say(Edit::Scans(on, Vec::new())),
    );
    if !chosen.on {
        return switch;
    }
    let shown = LANGUAGES
        .iter()
        .filter(|l| page.languages || chosen.languages.contains(l));
    let chips = shown.map(|l| {
        let on = chosen.languages.contains(&l);
        toggle(t, l.name, on, say(Edit::Language(l, !on)))
    });
    let all = if page.languages {
        "Show fewer"
    } else {
        "More languages"
    };
    let mut more = column![link(t, all.into(), Edit::Languages(!page.languages))];
    let mut failed = false;
    for (l, m) in &page.report.models {
        let words = match m {
            Model::Here => continue,
            Model::Coming(got) => {
                let (got, all) = (data::size(*got), data::size(l.bytes));
                note_text_owned(format!("{}: {got} of {all} downloaded", l.name), t.busy)
            }
            Model::Failed(why) => {
                failed = true;
                note_text_owned(format!("{}: {why}.", l.name), t.danger)
            }
        };
        more = more.push(words);
    }
    if failed {
        more = more.push(link(t, "Try again".into(), Edit::Fetch));
    }
    if chosen.languages.iter().any(|l| l.model == "heb_rivok") {
        let credit = "Hebrew is read with heb_rivok by Rivok Labs (CC BY-SA 4.0).";
        more = more.push(note_text(credit, t.ink_faint));
    }
    let more = more.spacing(tk::SPACE_XS);
    let languages = choices(app, "Languages", chips.collect(), more.into());
    let languages = container(languages).padding(Padding::ZERO.bottom(tk::SPACE_MD));
    column![switch, languages].into()
}

/// How wide the names of `choices` are, so that the chips line up.
const NAME_W: f32 = 72.0;

fn choices_room(app: &App) -> f32 {
    card_room(app)
        - if phone(app) {
            0.0
        } else {
            NAME_W + tk::SPACE_MD
        }
}

/// What can be chosen, by name: chips that wrap, and under them what adds one.
fn choices<'a>(app: &App, name: &'a str, chips: Vec<El<'a>>, more: El<'a>) -> El<'a> {
    let t = app.tokens;
    let mut c = column![].spacing(tk::SPACE_SM).width(Length::Fill);
    if !chips.is_empty() {
        c = c.push(
            row(chips)
                .spacing(tk::SPACE_SM)
                .wrap()
                .vertical_spacing(tk::SPACE_SM),
        );
    }
    let c = c.push(more);
    let name = label(name, caption(), t.ink_muted);
    if phone(app) {
        return column![name, c].spacing(tk::SPACE_XS).into();
    }
    let name = container(name)
        .width(NAME_W)
        .height(control())
        .align_y(Alignment::Center);
    row![name, c].spacing(tk::SPACE_MD).into()
}

/// The check of a kind that is read.
const CHECK: f32 = 14.0;

/// A kind that is read or not: tinted, with a check, when it is.
fn toggle<'a>(t: Tokens, words: &'a str, on: bool, msg: Message) -> El<'a> {
    let check = on.then(|| icon(icons::check(t.spell), CHECK));
    let words = label(words, caption(), if on { t.ink } else { t.ink_muted });
    let b = button(mid(row![]
        .push(check)
        .push(words)
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center)))
    .height(control())
    .padding([0.0, tk::SPACE_MD])
    .on_press(msg)
    .style(crate::styles::kind(t, tk::RADIUS_SM, on));
    ringed(t, tk::RADIUS_SM, b)
}

/// Words that do something, among other words.
fn link<'a>(t: Tokens, words: String, e: Edit) -> El<'a> {
    let b = button(label(words, caption(), t.spell))
        .padding(0)
        .on_press(say(e))
        .style(crate::styles::link(t));
    ringed(t, tk::RADIUS_SM, b)
}

/// What the words take on disk, and the way to drop them.
fn kept<'a>(app: &App, bytes: u64) -> El<'a> {
    let t = app.tokens;
    let (name, words) = if cfg!(windows) {
        (
            format!("Kept on this PC: {}, encrypted", data::size(bytes)),
            "Which words each file holds, without their order. Not the text.",
        )
    } else {
        (
            format!("Kept on this device: {}", data::size(bytes)),
            "Which words each file holds, without their order. Not the text. Only you can read it.",
        )
    };
    let clear = secondary(t, label("Clear", caption(), t.ink), say(Edit::Clear));
    action_row(app, name, vec![note_text(words, t.ink_faint)], vec![clear])
}
