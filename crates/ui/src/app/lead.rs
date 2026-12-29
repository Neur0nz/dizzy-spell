//! The line above the results that is no file: the answer to a sum typed in the query
//! (`appcore::sums`), or a command to run in a terminal. An answer stands over the files a clear
//! sum also finds, and has the selection until the arrows leave it; what follows an `=` is only
//! worked out, and what follows a `>` is only run, by Enter. Those search nothing.

use crate::*;
use appcore::sums::{self, Answer};

#[derive(Clone, Debug, PartialEq)]
pub enum Lead {
    Answer(Answer),
    /// Why what follows the `=` has no answer; empty while there is nothing to work out.
    NoAnswer(String),
    /// The command after the `>`.
    Run(String),
    /// A `>` with nothing after it yet.
    NoCommand,
}

/// What makes the rest of the query a command, as its first character.
pub(crate) const COMMAND: char = '>';

/// What an answer depends on besides the dice: the text, whether it is the whole query line,
/// whether clear sums are answered and commands run, and the day (`today + 3 weeks`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Of(String, bool, [bool; 2], chrono::NaiveDate);

impl App {
    /// What follows `sign` at the very start of the query line, which is then no search. (After a
    /// filter or a folder it is not at the start.) Not in the disk space window, which only sizes
    /// files, nor on a phone.
    fn after(&self, sign: char) -> Option<&str> {
        let first = self.line.filters.is_empty() && self.line.scope.is_none();
        let here = self.space.is_none() && !cfg!(target_os = "android");
        let text = self.line.text.strip_prefix(sign);
        text.filter(|_| first && here)
    }

    fn forced_sum(&self) -> Option<&str> {
        self.after(sums::FORCE)
    }

    fn typed_command(&self) -> Option<&str> {
        self.after(COMMAND).filter(|_| self.run_commands)
    }

    /// Whether the query line is no search.
    pub fn no_search(&self) -> bool {
        self.forced_sum().is_some() || self.typed_command().is_some()
    }

    /// Work out what is typed. The same text searched again (in another order, once the keyboard's
    /// layouts are read) keeps its answer, the dice that were rolled and the selection.
    pub(crate) fn work_out(&mut self) {
        let first = self.line.filters.is_empty() && self.line.scope.is_none();
        let today = chrono::Local::now().date_naive();
        let on = [self.answer_sums, self.run_commands];
        let of = Of(self.line.text.clone(), first, on, today);
        if self.lead_of.as_ref() == Some(&of) {
            return;
        }
        self.lead_of = Some(of);
        let clear =
            first && self.answer_sums && self.space.is_none() && !cfg!(target_os = "android");
        let command = self.typed_command().map(|c| match c.trim() {
            "" => Lead::NoCommand,
            c => Lead::Run(c.into()),
        });
        self.lead = match self.forced_sum() {
            _ if command.is_some() => command,
            Some(sum) if sum.trim().is_empty() => Some(Lead::NoAnswer(String::new())),
            Some(sum) => Some(match sums::forced(sum) {
                Ok(answer) => Lead::Answer(answer),
                Err(why) => Lead::NoAnswer(why),
            }),
            None if clear => sums::clear(&self.line.text).map(Lead::Answer),
            None => None,
        };
        self.lead_left = false;
    }

    /// The answer over the results.
    pub fn answer(&self) -> Option<&Answer> {
        match self.lead.as_ref()? {
            Lead::Answer(answer) => Some(answer),
            _ => None,
        }
    }

    /// The command that Enter runs.
    pub fn command(&self) -> Option<&str> {
        match self.lead.as_ref()? {
            Lead::Run(command) => Some(command),
            _ => None,
        }
    }

    /// Whether there is an answer or a command over the results.
    pub fn leads(&self) -> bool {
        self.answer().is_some() || self.command().is_some()
    }

    /// Whether the answer or the command has the selection: until the arrows or a click go to a result, and while
    /// there is none.
    pub fn on_lead(&self) -> bool {
        let alone = self.list.row_count() == 0 && self.top.is_empty();
        self.leads() && !(self.lead_left && !alone) && !self.home()
    }

    /// The person chose a result: the selection leaves the answer.
    pub(crate) fn note_moved(&mut self) {
        self.moved = true;
        self.in_listing = false;
        self.lead_left = true;
    }

    pub(crate) fn copy_lead(&mut self) -> Task<Message> {
        let copied = match &self.lead {
            Some(Lead::Answer(answer)) => Acted::Copy("answer", answer.copied.clone()),
            Some(Lead::Run(command)) => Acted::Copy("command", command.clone()),
            _ => return Task::none(),
        };
        self.update(Message::Acted(copied))
    }

    /// Enter or a click: copy the answer, or run the command. A second click while the terminal
    /// starts runs no second one, nor does an Enter held down (`keymap`).
    pub(crate) fn use_lead(&mut self) -> Task<Message> {
        let Some(command) = self.command().map(String::from) else {
            return self.copy_lead();
        };
        if self.opening {
            return Task::none();
        }
        self.start_open(String::new(), move || match system::run_command(&command) {
            Ok(()) => Acted::Revealed,
            Err(e) => Acted::Notice(Some(e)),
        })
    }

    /// Whether Tab rolls the dice again.
    pub(crate) fn rolls(&self) -> bool {
        self.answer().is_some_and(|a| a.rolled)
    }

    pub(crate) fn roll_again(&mut self) -> Task<Message> {
        let left = self.lead_left;
        self.lead_of = None;
        self.work_out();
        self.lead_left = left;
        Task::none()
    }

    /// Answer clear sums among the files, or only those after an `=`.
    pub(crate) fn set_answer_sums(&mut self, on: bool) -> Task<Message> {
        self.answer_sums = on;
        if let Some(dir) = &self.store_dir {
            // Not saved only means the choice lasts until the app closes.
            keep_switch(dir, store::PREF_ANSWER_SUMS, on);
        }
        self.work_out();
        // The selection may have gone from the answer to the first file, or back.
        self.load_preview()
    }

    /// Take what follows a `>` for a command, or search for it.
    pub(crate) fn set_run_commands(&mut self, on: bool) -> Task<Message> {
        self.run_commands = on;
        if let Some(dir) = &self.store_dir {
            keep_switch(dir, store::PREF_RUN_COMMANDS, on);
        }
        match self.line.text.starts_with(COMMAND) {
            true => self.search(),
            false => Task::none(),
        }
    }

    /// Show the answer the window `other` has for the same query, not one of its own: dice would
    /// come out otherwise.
    pub(crate) fn take_lead(&mut self, other: Taken) {
        (self.lead, self.lead_left, self.lead_of) = other;
    }

    pub(crate) fn lead_taken(&self) -> Taken {
        (self.lead.clone(), self.lead_left, self.lead_of.clone())
    }
}

/// An answer on its way to another window.
pub(crate) type Taken = (Option<Lead>, bool, Option<Of>);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    fn typed(text: &str) -> App {
        let mut app = app();
        let _ = app.update(Message::QueryChanged(text.into()));
        app
    }

    fn shown(app: &App) -> Option<&str> {
        app.answer().map(|a| a.shown.as_str())
    }

    #[test]
    fn a_clear_sum_has_the_selection_until_the_arrows_go_to_the_files() {
        let mut app = typed("20% of 350");
        assert!(shown(&app) == Some("70") && app.on_lead() && !app.no_search());
        let _ = app.update(page(&app, 0, rows(3), false));
        assert!(app.selected_item().is_none(), "Enter would open it");
        let _ = app.update(Message::Open);
        assert_eq!(app.notice.as_deref(), Some("Copied the answer"));
        let _ = app.update(Message::Move(1));
        assert!(!app.on_lead());
        assert_eq!(app.list.selected, 0);
        assert!(app.selected_item().is_some());
        let _ = app.update(Message::Move(1));
        assert_eq!(app.list.selected, 1);
        let _ = app.update(Message::Move(-5));
        assert!(app.on_lead(), "back up over the first");
        let _ = app.update(Message::Move(i64::MAX / 2));
        assert_eq!((app.on_lead(), app.list.selected), (false, 2));
        app.list.height = 20.0;
        app.list.scroll_by(30.0);
        assert!(app.list.scroll > 0.0);
        let _ = app.update(Message::Key(Press::CtrlHome));
        assert!(app.on_lead() && app.list.scroll == 0.0);
        // A click on a file leaves it too, and what is typed next has it again.
        let _ = app.update(Message::Move(i64::MIN / 2));
        let _ = app.update(Message::Click(0));
        assert!(!app.on_lead() && app.selected_item().is_some());
        let _ = app.search();
        assert!(!app.on_lead(), "the same search again");
        let _ = app.update(Message::QueryChanged("20% of 35".into()));
        assert!(app.on_lead() && shown(&app) == Some("7"));
    }

    #[test]
    fn the_arrows_go_from_the_answer_through_the_top_hits() {
        let mut app = typed("20% of 350");
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(top_hits(&app, &["/r/top", "/r/other"]));
        assert!(app.on_lead() && app.selected_top().is_none());
        let _ = app.update(Message::Move(1));
        assert_eq!((app.on_lead(), app.top_at), (false, Some(0)));
        let _ = app.update(Message::Move(2));
        assert_eq!((app.top_at, app.list.selected), (None, 0));
        let _ = app.update(Message::Move(-3));
        assert!(app.on_lead());
    }

    #[test]
    fn what_follows_an_equals_sign_searches_nothing() {
        let mut app = typed("=type:pdf 2");
        assert!(app.no_search() && app.line.filters.is_empty(), "no token");
        assert!(app.run.handle.is_none() && !app.waiting());
        assert!(matches!(&app.lead, Some(Lead::NoAnswer(why)) if !why.is_empty()));
        let _ = app.update(Message::QueryChanged("=".into()));
        assert_eq!(app.lead, Some(Lead::NoAnswer(String::new())));
        let _ = app.update(Message::QueryChanged("=2024-05".into()));
        assert_eq!(shown(&app), Some("2,019"));
        // The rows of the search before are gone, and none come for a change to the index.
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        assert_eq!((shown(&app), app.list.row_count()), (None, 3));
        let _ = app.update(Message::QueryChanged("=1+1".into()));
        assert_eq!(app.list.row_count(), 0);
        // As high as its line, though the preview is on.
        (app.summon, app.preview, app.width) = (true, Some(true), shell::SUMMON.width);
        assert!(app.narrow() && app.preview_on());
        assert!(app.summon_height() < shell::SUMMON.height);
        (app.summon, app.preview, app.width) = (false, None, 1000.0);
        let _ = app.rerun_quietly();
        let task = app.update(Message::EngineChanged);
        assert_eq!(
            task.units(),
            0,
            "the status is drawn, with nothing to wait for"
        );
        assert!(app.run.handle.is_none() && shown(&app) == Some("2"));
        // After a filter it is not at the start.
        let _ = app.update(Message::QueryChanged("type:pdf =1+1".into()));
        assert!(!app.no_search() && app.lead.is_none());
    }

    #[test]
    fn tab_rolls_the_dice_again_and_nothing_else_does() {
        let mut app = typed("roll 10d1000000");
        let first = app.answer().cloned();
        assert!(first.is_some());
        let _ = app.rerun();
        assert_eq!(app.answer().cloned(), first, "the index changed");
        let _ = app.search();
        assert_eq!(app.answer().cloned(), first, "searched in another order");
        let _ = app.update(Message::Key(Press::Tab));
        assert_ne!(app.answer().cloned(), first);
        assert_eq!(app.line.text, "roll 10d1000000");
    }

    #[test]
    fn sums_can_be_left_to_the_equals_sign() {
        let mut app = typed("2+2");
        assert_eq!(shown(&app), Some("4"));
        let off = settings::Msg::AnswerSums(false);
        let _ = app.update(Message::Settings(off));
        assert_eq!(app.lead, None);
        let _ = app.update(Message::QueryChanged("3+3".into()));
        assert_eq!(app.lead, None);
        let _ = app.update(Message::QueryChanged("=3+3".into()));
        assert_eq!(shown(&app), Some("6"));
    }

    #[test]
    fn what_follows_a_greater_than_sign_is_a_command_and_searches_nothing() {
        let mut app = typed("> type:pdf git status ");
        assert_eq!(app.command(), Some("type:pdf git status"));
        assert!(app.no_search() && app.on_lead() && app.answer().is_none());
        assert!(app.line.filters.is_empty() && app.run.handle.is_none());
        assert!(!app.opening, "nothing runs before Enter");
        let _ = app.update(Message::Key(Press::CtrlC));
        assert_eq!(app.notice.as_deref(), Some("Copied the command"));
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "> type:pdf git status ");
        // After a filter it is not at the start.
        app.line.filters = vec![Filter::parse("type:code").unwrap()];
        assert!(!app.no_search());
        app.line.filters.clear();
        // Only as the first character, and with something after it.
        for (text, lead) in [
            (">", Some(Lead::NoCommand)),
            ("a > b", None),
            (" >ls", None),
        ] {
            let _ = app.update(Message::QueryChanged(text.into()));
            assert_eq!(app.lead, lead, "{text}");
            assert_eq!(app.no_search(), text == ">", "{text}");
            assert!(app.command().is_none() && !app.on_lead(), "{text}");
        }
    }

    #[test]
    fn no_command_is_left_under_the_running_programs() {
        let mut app = typed(">ls");
        assert!(app.command().is_some());
        let _ = app.update(Message::QueryChanged("ps:".into()));
        assert!(app.lead.is_none() && !app.on_lead());
    }

    #[test]
    fn a_command_runs_once_for_an_enter_and_puts_the_summon_window_away() {
        let mut app = typed(">true");
        app.summon = true;
        // (The task that would start the terminal is dropped, and so never runs.)
        let task = app.update(Message::Open);
        assert!(app.opening && task.units() > 0);
        let again = app.update(Message::Open);
        assert_eq!(again.units(), 0, "a double click");
        let _ = app.update(Message::OpenDone(Acted::Revealed));
        assert!(!app.opening && app.dismiss);
    }

    #[test]
    fn commands_can_be_turned_off() {
        let mut app = typed(">ls");
        let _ = app.update(Message::Settings(settings::Msg::RunCommands(false)));
        assert!(app.lead.is_none() && !app.no_search() && app.run.handle.is_some());
        let _ = app.update(Message::QueryChanged(">l".into()));
        assert!(app.lead.is_none());
        let _ = app.update(Message::QueryChanged("=1+1".into()));
        assert_eq!(shown(&app), Some("2"), "an equals sign is no command");
    }

    #[test]
    fn ctrl_c_copies_the_answer() {
        let mut app = typed("=6*7");
        let _ = app.update(Message::Key(Press::CtrlC));
        assert_eq!(app.notice.as_deref(), Some("Copied the answer"));
    }
}
