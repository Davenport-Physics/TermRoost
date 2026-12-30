//! Places an agent shows the user on the map, one after the other, with
//! what it says of each: where something happens in code the user may not
//! know.

use std::path::{Path, PathBuf};
use std::time::Instant;

use iced::widget::{Column, button, column, container, row, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::TabId;
use termroost_core::code_map::graph::is_test_file;
use termroost_core::code_map::said;
use termroost_core::code_map::scene::{Options, Part, Sight, with_folder};
use termroost_core::mcp::{Call, Stop, ToolResult};

use super::{Goal, KEPT_UP, MapDoc, MapMsg, READ_WITHIN, Reader, too_wide, whole};
use crate::app::{App, Message};
use crate::editor::{DocId, DocKind};
use crate::icons::{Icon, icon};
use crate::sidebar::muted_text;
use crate::theme::{self, MONO, SEMIBOLD, TEXT_SM};
use crate::ui;

/// What an agent asks of the map.
pub(super) enum Asked {
    /// What it says of a place (`absolute path#name`).
    Of(String),
    /// What has these words in its name.
    Find(String),
    /// To show these, in the session called so; whether that is on screen.
    Show { trail: Wanted, session: String, on_screen: bool },
}

/// What an agent wants to show, its places as `file#name`.
#[derive(Clone, Debug)]
pub struct Wanted {
    title: String,
    by: Option<&'static str>,
    stops: Vec<(String, Option<String>)>,
}

/// The places an agent wants to show, once they were looked for.
#[derive(Clone, Debug)]
pub struct Located {
    call: Call,
    tab: TabId,
    title: String,
    notes: Vec<Option<String>>,
    /// The project's folder, and each place from there.
    found: Result<(PathBuf, Vec<String>), String>,
}

impl Located {
    /// Looks for the places: in the project of the map that session `tab` has
    /// `open`, or else from the folder the session works in (see
    /// [`said::locate`]). Reads their files.
    pub(super) fn of(
        call: Call,
        tab: TabId,
        title: String,
        stops: Vec<Stop>,
        open: Option<(&Path, bool)>,
        folder: &Path,
    ) -> Located {
        let (places, notes): (Vec<String>, Vec<_>) = stops.into_iter().map(|stop| (stop.place, stop.note)).unzip();
        Located { call, tab, title, notes, found: said::locate(&places, open, folder) }
    }
}

/// What an agent shows.
#[derive(Debug)]
pub(super) struct Trail {
    title: String,
    /// The agent, if it is one that is known.
    by: Option<&'static str>,
    pub steps: Vec<Step>,
    /// The one that is looked at; `None`: all of them.
    pub at: Option<usize>,
}

#[derive(Debug)]
pub(super) struct Step {
    pub part: Part,
    note: Option<String>,
}

impl MapDoc {
    /// The part an agent's `file#name` is, if it is on the map. With tests,
    /// whether those are shown or not.
    fn part_at_end(&self, end: &str) -> Option<Part> {
        self.part_called(&self.root.join(end).to_string_lossy()).ok()
    }

    /// Whether all an agent wants to show is on the map.
    fn has_all(&self, wanted: &Wanted) -> bool {
        wanted.stops.iter().all(|(end, _)| self.part_at_end(end).is_some())
    }

    /// Shows what an agent wants to, as far as it is there. Returns what
    /// the agent hears.
    pub(super) fn show_trail(&mut self, wanted: Wanted, session: &str, on_screen: bool) -> ToolResult {
        let (mut steps, mut gone) = (Vec::new(), Vec::new());
        for (end, note) in wanted.stops {
            match self.part_at_end(&end) {
                Some(part) => steps.push((end, Step { part, note })),
                None => gone.push(end),
            }
        }
        if steps.is_empty() {
            return ToolResult::error(format!(
                "None of it is on the map: {}. What Git ignores, and files over 1 MB, aren't.",
                gone.join(", ")
            ));
        }
        self.back.extend(self.spot());
        let is_test = |part: &Part| match part {
            Part::Item(place) => self.now.places.get(place).is_some_and(|about| about.test),
            Part::File(file) => is_test_file(file),
            // As its files are.
            Part::Folder(folder) => is_test_file(&format!("{folder}/x")),
            Part::Outside(_) => false,
        };
        if !self.options.tests && steps.iter().any(|(_, step)| is_test(&step.part)) {
            self.options.tests = true;
            self.overall.starts_over = true;
        }
        // What is there now, rather than in some commit.
        self.compared = None;
        self.is_whole = true;
        self.picked = None;
        self.query.clear();
        let (ends, steps): (Vec<String>, Vec<Step>) = steps.into_iter().unzip();
        self.overall.fly(Goal::Parts(steps.iter().map(|step| step.part.clone()).collect()));
        self.trail = Some(Trail { title: wanted.title, by: wanted.by, steps, at: None });
        self.look(false);

        let places = if ends.len() == 1 { "1 place".to_owned() } else { format!("{} places", ends.len()) };
        let mut said = vec![format!("Showing {places} on the code map, in the session {session}.")];
        if !on_screen {
            said.push("That session is not the one on screen: the map shows once the user selects it.".into());
        }
        if !gone.is_empty() {
            said.push(format!("Left out, as they aren't on the map: {}.", gone.join(", ")));
        }
        let apart = self.stops.windows(2).enumerate().filter(|(_, ends)| !ends[0].joined);
        let apart: Vec<String> = apart.map(|(at, _)| format!("{} and {}", ends[at], ends[at + 1])).collect();
        if !self.knows_all() {
            said.push("The map is still finding out what uses what.".into());
        } else if !apart.is_empty() {
            said.push(format!(
                "Nothing in the code joins these directly, so the line between them is dashed: {}. If something is \
                 missing between them, show it too; if they are connected in a way that can't be seen in the code, \
                 link_code says how.",
                apart.join("; ")
            ));
        }
        ToolResult::ok(said.join(" "))
    }

    /// Finds where the places an agent shows are on the map now.
    pub(super) fn find_stops(&mut self) {
        let Some(trail) = &self.trail else {
            self.stops.clear();
            return;
        };
        // By all there is in the code now, whatever of it is shown.
        let options = Options { tests: true, types: true };
        let parts: Vec<Part> = trail.steps.iter().map(|step| step.part.clone()).collect();
        let joined = Sight { now: &self.now, before: None, options }.joined(&parts);
        let stop = |(part, joined)| whole::Stop { node: self.overall.parts.nearest(part), joined };
        // Nothing comes after the last.
        self.stops = parts.iter().zip(joined.into_iter().chain([false])).map(stop).collect();
    }

    /// Goes to one of the places an agent shows, or shows them all.
    pub(super) fn step_to(&mut self, step: Option<usize>) {
        let spot = self.spot();
        let Some(trail) = &mut self.trail else { return };
        let goal = match step.map(|at| trail.steps.get(at)) {
            None => Goal::Parts(trail.steps.iter().map(|step| step.part.clone()).collect()),
            Some(Some(step)) => Goal::Parts(vec![step.part.clone()]),
            Some(None) => return,
        };
        trail.at = step;
        self.back.extend(spot);
        self.picked = None;
        self.overall.fly(goal);
        if std::mem::replace(&mut self.is_whole, true) { self.gather() } else { self.look(false) }
    }

    pub(super) fn end_trail(&mut self) {
        self.trail = None;
        self.find_stops();
        self.version += 1;
    }
}

impl App {
    /// The map of the project `path` is in, for an agent that asks about it.
    /// The innermost: a repository may hold another.
    fn map_of(&mut self, path: &Path) -> Option<(DocId, &mut MapDoc)> {
        let maps = self.editors.values().flat_map(|f| &f.open).filter(|d| matches!(d.kind, DocKind::Map(_)));
        let of = maps.filter(|d| termroost_core::git::is_within(path, &d.path));
        let id = of.max_by_key(|d| d.path.as_os_str().len()).map(|d| d.id)?;
        Some((id, self.map_mut(id)?))
    }

    /// An agent asks what the map of a project says of `place` (`absolute
    /// path#name`).
    pub(crate) fn read_code_map(&mut self, call: Call, place: String) -> Task<Message> {
        let path = PathBuf::from(place.split('#').next().unwrap_or_default());
        self.ask_map_of(call, &path, Asked::Of(place))
    }

    /// An agent looks for what is called like `query` in the project `path`
    /// is in.
    pub(crate) fn search_code_map(&mut self, call: Call, path: &Path, query: String) -> Task<Message> {
        self.ask_map_of(call, path, Asked::Find(query))
    }

    /// An agent asks something of the map of the project `path` is in. It is
    /// told once the map has caught up with the files: it may have written
    /// some just now, and the map may not be on screen.
    fn ask_map_of(&mut self, call: Call, path: &Path, asked: Asked) -> Task<Message> {
        if call.host.is_some() {
            call.answer(ToolResult::error(crate::mcp::NO_REMOTE_MAP));
            return Task::none();
        }
        let Some((id, _)) = self.map_of(path) else {
            call.answer(ToolResult::error(
                "No map of that project is open. The user opens it with the map button of the Files tab, \
                 or Ctrl+Shift+G; show_on_code_map opens it too.",
            ));
            return Task::none();
        };
        self.wait_for_map(id, call, asked)
    }

    /// Answers an agent once map `id` can.
    fn wait_for_map(&mut self, id: DocId, call: Call, asked: Asked) -> Task<Message> {
        let Some(map) = self.map_mut(id) else { return Task::none() };
        let now = Instant::now();
        // It may not have heard yet of what the agent wrote just before.
        let look = map.scanner.look_now();
        map.readers.push(Reader { call, asked, since: now, look, looked: None });
        map.kept_up = Some(now + KEPT_UP);
        self.ask_map(id)
    }

    /// Tells the agents that wait what map `id` says, once it has caught up
    /// or they waited long enough.
    pub(super) fn answer_readers(&mut self, id: DocId) {
        let Some(map) = self.map_mut(id) else { return };
        let drawn = map.is_drawn();
        let is_settled = map.read && !map.stale && !map.drawing;
        let due = |reader: &Reader| {
            // Whether the map has what was written before the agent asked.
            let has_news =
                reader.looked.is_some_and(|looked| is_settled || map.drawn_of.is_some_and(|of| of >= looked));
            let is_ready = match &reader.asked {
                Asked::Of(_) => drawn && has_news,
                // Names are known long before what uses what is.
                Asked::Find(_) => has_news,
                // The user sees the map come along.
                Asked::Show { trail, .. } => map.has_all(trail) || has_news,
            };
            is_ready || reader.since.elapsed() >= READ_WITHIN
        };
        let due: Vec<bool> = map.readers.iter().map(due).collect();
        let (due, waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut map.readers).into_iter().zip(due).partition(|(_, due)| *due);
        map.readers = waiting.into_iter().map(|(reader, _)| reader).collect();
        for (Reader { call, asked, .. }, _) in due {
            call.answer(match asked {
                Asked::Of(place) => map.says_of(&place),
                Asked::Find(query) => map.tells_of(&query),
                Asked::Show { trail, session, on_screen } => map.show_trail(trail, &session, on_screen),
            });
        }
    }

    /// An agent wants to show the user places on the map, in its own
    /// session, as it opens files there. They are looked for on a thread:
    /// their files are read.
    pub(crate) fn agent_shows(&mut self, call: Call, title: String, stops: Vec<Stop>) -> Task<Message> {
        if call.host.is_some() {
            call.answer(ToolResult::error(crate::mcp::NO_REMOTE_MAP));
            return Task::none();
        }
        let Some((tab, folder)) = self.opens_in(&call.ancestors, None) else {
            call.answer(ToolResult::error(
                "Terminal Rooster has no session to open the map in: it opens in place of a session's terminals.",
            ));
            return Task::none();
        };
        if self.core.tab_machine(tab).host().is_some() {
            call.answer(ToolResult::error(
                "The session on screen is on another computer, and the map opens in a session of its own. Start the \
                 agent in one of this computer's sessions in Terminal Rooster.",
            ));
            return Task::none();
        }
        let open = self.editors.get(&tab).into_iter().flat_map(|files| &files.open);
        let open = open.filter_map(|doc| match &doc.kind {
            DocKind::Map(map) => {
                let file = |stop: &Stop| stop.place.split('#').next().unwrap_or_default().trim().to_owned();
                Some((doc.path.clone(), stops.iter().all(|stop| map.part_called(&file(stop)).is_ok())))
            }
            _ => None,
        });
        let open = open.take(1).next();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let open = open.as_ref().map(|(root, has_all)| (root.as_path(), *has_all));
            let _ = tx.send_blocking(Located::of(call, tab, title, stops, open, &folder));
        });
        Task::future(async move { rx.recv().await.ok() })
            .and_then(|located| Task::done(Message::Map(MapMsg::Located(Box::new(located)))))
    }

    /// Opens the map an agent wants to show places on, once they were found.
    pub(super) fn show_located(&mut self, located: Located) -> Task<Message> {
        let Located { call, tab, title, notes, found } = located;
        let found = found.and_then(
            |(root, ends)| {
                if too_wide(&root) { Err(super::no_map_of(&root)) } else { Ok((root, ends)) }
            },
        );
        let (root, ends) = match found {
            Ok(found) => found,
            Err(why) => {
                call.answer(ToolResult::error(why));
                return Task::none();
            }
        };
        let s = self.core.state();
        let Some(session) = s.tab(tab).map(|session| crate::mcp::session_name(s, session)) else {
            call.answer(ToolResult::error("The session it was to open in closed meanwhile."));
            return Task::none();
        };
        let by = self.callers_agent(&call.ancestors);
        tracing::info!(%tab, places = ends.len(), "an agent shows places on the map");
        let opened = self.show_map_in(tab, root);
        let Some(id) = self.editors.get(&tab).and_then(|files| files.shown) else { return opened };
        let trail = Wanted { title, by, stops: ends.into_iter().zip(notes).collect() };
        let on_screen = self.active_tab_id() == Some(tab);
        let waits = self.wait_for_map(id, call, Asked::Show { trail, session, on_screen });
        Task::batch([opened, waits])
    }
}

/// What an agent shows: all of its places, to go to, with what it says of
/// each.
pub(super) fn view_trail<'a>(id: DocId, trail: &'a Trail) -> Element<'a, Message> {
    let by = trail.by.map_or_else(|| "Shown by an agent".to_owned(), |agent| format!("Shown by {agent}"));
    let end = ui::icon_button(Icon::Close, Message::Map(MapMsg::EndTrail(id)), "Done: take these off the map");
    let title = text(trail.title.as_str()).size(14).font(SEMIBOLD).wrapping(text::Wrapping::WordOrGlyph);
    let top = column![row![title.width(Length::Fill), end].spacing(6), muted_text(by)].spacing(3);

    let count = trail.steps.len();
    let go = |label: &'static str, to: Option<Option<usize>>| {
        ui::small(label, theme::button_secondary).on_press_maybe(to.map(|to| Message::Map(MapMsg::Step(id, to))))
    };
    let previous = trail.at.map(|at| at.checked_sub(1));
    let next = match trail.at {
        None => Some(Some(0)),
        Some(at) => (at + 1 < count).then_some(Some(at + 1)),
    };
    let all = trail.at.is_some().then(|| go("Show all", Some(None)));
    let label = if trail.at.is_none() { "Start" } else { "Next" };
    let steps = row![go("Previous", previous), go(label, next), all].spacing(6);

    let mut list = Column::new().spacing(2);
    for (at, step) in trail.steps.iter().enumerate() {
        let (name, font, file) = match &step.part {
            Part::Folder(path) | Part::File(path) => {
                let name = path.strip_suffix("/src").unwrap_or(path);
                (name.rsplit('/').next().unwrap_or(name), SEMIBOLD, &**path)
            }
            Part::Item(place) => (&*place.name, MONO, with_folder(&place.file)),
            Part::Outside(place) => (place.outside_name().unwrap_or_default(), SEMIBOLD, "Not code of this project"),
        };
        let number = container(text(at + 1).size(11).font(theme::BOLD)).center(20).style(theme::step_mark);
        let note = step
            .note
            .as_ref()
            .map(|note| text(note.as_str()).size(TEXT_SM).width(Length::Fill).wrapping(text::Wrapping::WordOrGlyph));
        let what = column![
            note,
            text(name).size(11.5).font(font).wrapping(text::Wrapping::Glyph),
            muted_text(file).size(11).wrapping(text::Wrapping::Glyph),
        ]
        .spacing(2);
        let here = trail.at == Some(at);
        let go = button(row![number, what].spacing(9))
            .width(Length::Fill)
            .padding([7, 7])
            .style(theme::list_button(here))
            .on_press(Message::Map(MapMsg::Step(id, Some(at))));
        list = list.push(go);
        if here {
            let more = ui::small("What uses it", theme::button_ghost)
                .on_press(Message::Map(MapMsg::Go(id, step.part.scope())));
            let code = match &step.part {
                Part::Item(place) => Some(place.clone()),
                Part::File(file) => Some(termroost_core::code_map::graph::Place::top(file.clone())),
                _ => None,
            };
            let code = code.map(|place| {
                ui::small("Show code", theme::button_ghost).on_press(Message::Map(MapMsg::OpenCode(id, place)))
            });
            list = list.push(container(row![more, code].spacing(4)).padding(iced::Padding::default().left(30)));
        }
    }
    column![top, steps, container(ui::scroll(list)).height(Length::Fill)].spacing(10).into()
}

/// A line that leads back from a part to the list one came from.
pub(super) fn view_back<'a>(id: DocId, map: &'a MapDoc) -> Option<Element<'a, Message>> {
    let to = match (&map.trail, map.query.trim()) {
        (_, query) if !query.is_empty() => format!("Found for “{query}”"),
        (Some(trail), _) => trail.title.clone(),
        _ => return None,
    };
    map.picked.as_ref()?;
    let label = text(to).size(TEXT_SM).wrapping(text::Wrapping::None);
    let label = row![icon(Icon::ChevronLeft, 10.0, theme::muted), label].spacing(5).align_y(Alignment::Center);
    let back = button(container(label).clip(true)).padding([3, 6]).style(theme::button_ghost);
    Some(back.width(Length::Fill).on_press(Message::Map(MapMsg::Unpick(id))).into())
}
