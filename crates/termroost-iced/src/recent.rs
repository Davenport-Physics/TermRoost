//! The Recent section over the projects list: the projects the user typed
//! into last, or that had something to say (an alert), so the ones being
//! worked on are together at the top however long the list is. They keep the
//! order they have in the list: what is recent decides which projects are
//! there, not where, so rows only come and go. Under it is the whole list,
//! which can be folded away.
//!
//! It shows once turned on (Settings → Appearance): with few projects there
//! is nothing to find in a long list. What is used is kept all the same, so
//! the section has its projects as soon as it is turned on.

use iced::widget::{Column, Row, button, column, container, hover, mouse_area, row, slider, space, text};
use iced::{Alignment, Element, Length, Padding};
use termroost_core::{PaneId, Project, ProjectId};

use crate::app::{App, Message, Rename, RenameTarget};
use crate::context_menu::context_menu;
use crate::icons::{Icon, icon};
use crate::sidebar::{
    ACTIONS_WIDTH, COLUMN_PADDING, ITEM_PADDING, LIST_SPACING, NAME_SIZE, list_item, menu, place_path,
};
use crate::theme::{self, Tone};
use crate::ui::{self, ICON_BUTTON_WIDTH, icon_button};

/// The choices of the heading's menu of how many projects show.
pub const COUNTS: [usize; 4] = [3, 5, 7, 10];
/// How many it shows until the user picks.
pub const DEFAULT_COUNT: usize = 5;
/// The most it can show: where the setting's slider ends.
pub const MAX_COUNT: u8 = 20;

/// Width of the menu of how many to show.
const COUNT_MENU_WIDTH: f32 = 110.0;
/// Space around a heading's text, and around a recent project's name: less
/// above and below than in the list, as they are one line.
const LINE_PADDING: Padding = Padding { top: 5.0, bottom: 5.0, ..ITEM_PADDING };
/// Space between the section and the heading of the list under it.
const SECTION_GAP: f32 = 6.0;
/// About how much of the window's height the projects column needs for
/// what is around the section's rows: its header, the search box, the two
/// headings and the button under the list.
const AROUND: f32 = 190.0;
/// How much of it the list under the section keeps, while it shows.
const LIST_ROOM: f32 = 130.0;
/// The rows get this much however small the window.
const LEAST_ROOM: f32 = 64.0;

#[derive(Clone, Debug)]
pub enum RecentMsg {
    /// The user's typing moved to this terminal.
    Typed(PaneId),
    /// Fold a section, or unfold it.
    Fold(Section),
    /// The setting was switched.
    Show(bool),
    /// Show this many projects.
    Count(usize),
    /// Take a project out, until it is typed into or heard from again.
    Remove(ProjectId),
    /// Open a menu, or close it (`None`).
    Menu(Option<RecentMenu>),
}

/// The two parts of the projects list while something is recent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Recent,
    /// Every project, as the list is without the section.
    All,
}

/// A menu of the section, while it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentMenu {
    /// How many projects to show, under the heading's ⋯ button.
    Count,
    /// A project's, where it was right-clicked.
    Project(ProjectId),
}

/// Puts `project` first among the `recent` ones; whether it wasn't.
fn touch(recent: &mut Vec<ProjectId>, project: ProjectId) -> bool {
    if recent.first() == Some(&project) {
        return false;
    }
    recent.retain(|p| *p != project);
    recent.insert(0, project);
    true
}

/// The `count` latest of the `recent` projects that are `listed`, in the
/// list's order.
fn shown(recent: &[ProjectId], listed: &[ProjectId], count: usize) -> Vec<ProjectId> {
    let latest: Vec<ProjectId> = recent.iter().copied().filter(|p| listed.contains(p)).take(count).collect();
    listed.iter().copied().filter(|p| latest.contains(p)).collect()
}

/// What a heading says: whether it is folded, and its name.
fn heading_label<'a>(name: &'a str, folded: bool) -> Row<'a, Message> {
    let chevron = icon(if folded { Icon::ChevronRight } else { Icon::ChevronDown }, 12.0, theme::muted);
    row![chevron, ui::heading(name).width(Length::Fill)].spacing(6).align_y(Alignment::Center)
}

/// What goes where a list item has its buttons, for an item of one line of
/// text of `size`: `button`, or just the room. It is as tall as the line,
/// and the item's selection bar with it: the bar is as tall as this place,
/// not as the text beside it.
fn beside_line<'a>(size: f32, button: Option<Element<'a, Message>>) -> Element<'a, Message> {
    let height = text::LineHeight::default().to_absolute(size.into()).0 + LINE_PADDING.top + LINE_PADDING.bottom;
    match button {
        Some(button) => container(button).center_y(height).into(),
        None => space().width(ACTIONS_WIDTH).height(height).into(),
    }
}

/// The setting of how many projects the section shows: a slider, and the
/// number it is at.
pub(crate) fn count_slider<'a>(now: usize) -> Element<'a, Message> {
    let now = u8::try_from(now).unwrap_or(MAX_COUNT).clamp(1, MAX_COUNT);
    row![
        slider(1..=MAX_COUNT, now, |count| Message::Recent(RecentMsg::Count(count.into())))
            .width(220)
            .style(theme::slider_track),
        text(now.to_string()).size(theme::TEXT).font(theme::MONO).width(24),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

/// The menu of how many projects the section shows, the number it shows now
/// checked: among the choices also when the slider set another.
fn count_menu<'a>(now: usize) -> Element<'a, Message> {
    let mut counts = COUNTS.to_vec();
    if !counts.contains(&now) {
        counts.push(now);
        counts.sort_unstable();
    }
    let items = counts.into_iter().map(|count| {
        let check = text(if count == now { "✓" } else { "" }).size(13);
        let label = row![text(format!("Show {count}")).size(13).width(Length::Fill), check].align_y(Alignment::Center);
        button(label)
            .width(Length::Fill)
            .padding([5, 10])
            .style(theme::row_button)
            .on_press(Message::Recent(RecentMsg::Count(count)))
            .into()
    });
    container(Column::with_children(items)).padding(4).width(COUNT_MENU_WIDTH).style(theme::menu).into()
}

impl App {
    /// The projects of the Recent section, in the list's order. None while
    /// the section doesn't show: it is turned off, nothing is recent yet,
    /// there is one project only, or the list shows what a search found.
    pub(crate) fn recent_projects(&self) -> Vec<&Project> {
        let s = self.core.state();
        if !self.prefs.show_recent || self.searching_projects() || s.projects.len() < 2 {
            return Vec::new();
        }
        let listed: Vec<ProjectId> = s.projects.iter().map(|p| p.id).collect();
        // Never none of them: the menu that says how many is in the section.
        let shown = shown(&self.prefs.recent_projects, &listed, self.prefs.recent_count.max(1));
        shown.into_iter().filter_map(|p| s.project(p)).collect()
    }

    /// The projects the shortcuts that go to the next project, or move one,
    /// go through: those the list shows, in its order. That is the recent
    /// ones alone while the others are folded away.
    pub(crate) fn walked(&self) -> Vec<&Project> {
        let recent = self.recent_projects();
        if !recent.is_empty() && self.prefs.all_folded && !self.prefs.recent_folded {
            return recent;
        }
        self.listed_projects().collect()
    }

    /// The ids of the projects `walked` gives.
    pub(crate) fn walked_projects(&self) -> Vec<ProjectId> {
        self.walked().iter().map(|p| p.id).collect()
    }

    /// Lets go of what of the section left the screen: a menu whose row is
    /// gone (another project took its place, a search hid the section)
    /// would be open again when it is back, and a rename in the list folded
    /// away would keep the keyboard. Whether a rename was dropped.
    pub(crate) fn drop_hidden_recent(&mut self) -> bool {
        let recent = self.recent_projects();
        let menu_shown = match self.recent_menu {
            None => true,
            Some(RecentMenu::Count) => !recent.is_empty(),
            Some(RecentMenu::Project(p)) => !self.prefs.recent_folded && recent.iter().any(|r| r.id == p),
        };
        let list_folded = !recent.is_empty() && self.prefs.all_folded;
        if !menu_shown {
            self.recent_menu = None;
        }
        let in_list =
            matches!(self.rename, Some(Rename { target: RenameTarget::Project(_) | RenameTarget::Group(_), .. }));
        if list_folded && in_list {
            self.rename = None;
            return true;
        }
        false
    }

    /// The project of `pane` becomes the latest of the recent ones; whether
    /// it wasn't.
    fn put_first(&mut self, pane: PaneId) -> bool {
        let s = self.core.state();
        // Scratch terminals are no project's.
        let Some(project) = s.pane(pane).and_then(|p| s.tab(p.tab)).map(|t| t.project) else { return false };
        if !touch(&mut self.prefs.recent_projects, project) {
            return false;
        }
        // Deleted projects go; archived ones are back where they were when
        // they are restored.
        self.prefs.recent_projects.retain(|p| s.project(*p).is_some() || s.archived(*p).is_some());
        self.mark_prefs();
        true
    }

    /// Something was done in `pane`'s project that didn't come from typing
    /// into a terminal's widget: it sent an alert, or was dictated into.
    pub(crate) fn project_used(&mut self, pane: PaneId) {
        if self.put_first(pane) {
            // The terminal typed into last is no longer the latest
            // project's: its next key says so again.
            self.last_typed.forget();
        }
    }

    pub(crate) fn update_recent(&mut self, msg: RecentMsg) {
        match msg {
            RecentMsg::Typed(pane) => {
                self.put_first(pane);
            }
            RecentMsg::Show(on) => {
                self.recent_menu = None;
                self.prefs.show_recent = on;
                self.mark_prefs();
            }
            RecentMsg::Fold(section) => {
                let folded = match section {
                    Section::Recent => &mut self.prefs.recent_folded,
                    Section::All => &mut self.prefs.all_folded,
                };
                *folded = !*folded;
                self.recent_menu = None;
                self.mark_prefs();
            }
            RecentMsg::Count(count) => {
                self.recent_menu = None;
                self.prefs.recent_count = count.clamp(1, MAX_COUNT.into());
                self.mark_prefs();
            }
            RecentMsg::Remove(project) => {
                self.recent_menu = None;
                self.prefs.recent_projects.retain(|p| *p != project);
                // It comes back when typed into, also by the terminal typed
                // into last.
                self.last_typed.forget();
                self.mark_prefs();
            }
            RecentMsg::Menu(menu) => {
                // The ⋯ button that opened the menu closes it.
                let again = menu == Some(RecentMenu::Count) && menu == self.recent_menu;
                self.recent_menu = if again { None } else { menu };
                if self.recent_menu.is_some() {
                    self.list_menu = None;
                }
            }
        }
    }

    /// How tall the section's rows get before they scroll: what the window
    /// leaves them, so that the heading under them, and some of its list,
    /// stay on screen in a small window.
    fn recent_room(&self) -> f32 {
        // Its size is not known until it was resized once: moving it first
        // keeps its place but no size.
        let Some(window) = self.prefs.window.filter(|w| w.height > 0.0) else { return f32::INFINITY };
        let list = if self.prefs.all_folded { 0.0 } else { LIST_ROOM };
        (window.height - AROUND - list).max(LEAST_ROOM)
    }

    /// A project of the section: its name and marks on one line. Its folder
    /// is in the list under.
    fn recent_item<'a>(&'a self, p: &'a Project) -> Element<'a, Message> {
        let selected = self.core.state().selected_project == Some(p.id);
        let name =
            container(text(&p.name).size(NAME_SIZE).wrapping(text::Wrapping::None)).width(Length::Fill).clip(true);
        let label = row![name].extend(self.marks_of(&[p])).spacing(4).align_y(Alignment::Center);
        let body = mouse_area(container(label).padding(LINE_PADDING).width(Length::Fill))
            .on_press(Message::SelectProject(p.id))
            .on_right_press(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Project(p.id)))));
        // The marks line up with the list's, which leaves room for buttons.
        let item = list_item(body, Some(beside_line(NAME_SIZE, None)), selected, false);
        // The folder can be copied from that room, while the pointer is over
        // the row: there it hides neither the name nor the marks.
        let dir = place_path(&self.core.project_machine(p.id), &p.working_dir);
        let copy = container(icon_button(Icon::Copy, Message::CopyText(dir), "Copy path"))
            .center_x(ACTIONS_WIDTH)
            .center_y(Length::Fill);
        let item = hover(item, container(copy).align_right(Length::Fill));
        let menu = (self.recent_menu == Some(RecentMenu::Project(p.id)))
            .then(|| menu([("Remove from Recent", Message::Recent(RecentMsg::Remove(p.id)))]));
        context_menu(item, menu, Message::Recent(RecentMsg::Menu(None))).at_pointer().into()
    }

    /// The Recent section and the heading of the list under it, for over
    /// the projects list; `None` while nothing recent shows.
    pub(crate) fn view_recent(&self) -> Option<Element<'_, Message>> {
        let recent = self.recent_projects();
        if recent.is_empty() {
            return None;
        }
        let s = self.core.state();
        let others: Vec<&Project> = s.projects.iter().filter(|p| recent.iter().all(|r| r.id != p.id)).collect();
        let selected = |projects: &[&Project]| projects.iter().any(|p| s.selected_project == Some(p.id));
        let fold = |section| Message::Recent(RecentMsg::Fold(section));

        // Folded, a heading stands for its projects: their marks, and the
        // selection.
        let folded = self.prefs.recent_folded;
        let mut label = heading_label("Recent", folded);
        if folded {
            label = label.extend(self.marks_of(&recent));
        }
        let body =
            mouse_area(container(label).padding(LINE_PADDING).width(Length::Fill)).on_press(fold(Section::Recent));
        let more =
            icon_button(Icon::More, Message::Recent(RecentMsg::Menu(Some(RecentMenu::Count))), "How many to show");
        let count_menu = (self.recent_menu == Some(RecentMenu::Count)).then(|| count_menu(self.prefs.recent_count));
        // Its right edge under the button's.
        let more = context_menu(more, count_menu, Message::Recent(RecentMsg::Menu(None)))
            .indent(ICON_BUTTON_WIDTH - COUNT_MENU_WIDTH)
            .content_toggles();
        let more = beside_line(theme::TEXT_SM, Some(more.into()));
        let mut section =
            column![list_item(body, Some(more), folded && selected(&recent), false)].spacing(LIST_SPACING);
        if !folded {
            let rows = Column::with_children(recent.iter().map(|p| self.recent_item(p))).spacing(LIST_SPACING);
            section = section.push(container(ui::scroll(rows)).max_height(self.recent_room()));
        }

        // The other projects are in no row while their list is folded.
        let folded = self.prefs.all_folded;
        let mut label = heading_label("All projects", folded);
        if folded {
            label = label.extend(self.marks_of(&others));
        }
        let label = label.push(ui::badge(s.projects.len().to_string(), Tone::Neutral));
        let body = mouse_area(container(label).padding(LINE_PADDING).width(Length::Fill)).on_press(fold(Section::All));
        let all = list_item(body, Some(beside_line(theme::TEXT_SM, None)), folded && selected(&others), false);

        let sections = column![section, space().height(SECTION_GAP), all];
        Some(
            container(sections)
                .padding(Padding { bottom: LIST_SPACING, ..Padding::from([0.0, COLUMN_PADDING]) })
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::{AgentEvent, Alert, Command, Config, Core, Event, Outcome};

    use super::*;
    use crate::app::Prefs;
    use crate::archive::ArchiveMsg;
    use crate::groups;
    use crate::keymap::Action;

    fn ids(n: &[i64]) -> Vec<ProjectId> {
        n.iter().map(|n| ProjectId(*n)).collect()
    }

    #[test]
    fn the_project_used_last_is_first() {
        let mut recent = Vec::new();
        assert!(touch(&mut recent, ProjectId(1)));
        assert!(touch(&mut recent, ProjectId(2)));
        assert!(!touch(&mut recent, ProjectId(2)), "already the latest");
        assert!(touch(&mut recent, ProjectId(3)));
        assert_eq!(recent, ids(&[3, 2, 1]));
        assert!(touch(&mut recent, ProjectId(1)), "once in the list, and at its front");
        assert_eq!(recent, ids(&[1, 3, 2]));
    }

    #[test]
    fn the_latest_show_in_the_order_of_the_list() {
        let listed = ids(&[1, 2, 3, 4, 5]);
        let recent = ids(&[4, 9, 1, 5, 2]);
        assert_eq!(shown(&recent, &listed, 3), ids(&[1, 4, 5]), "9 is not listed, and takes no place");
        assert_eq!(shown(&recent, &listed, 10), ids(&[1, 2, 4, 5]));
        assert_eq!(shown(&recent, &listed, 1), ids(&[4]));
        assert_eq!(shown(&[], &listed, 3), []);
    }

    /// An app with projects named `names`, in `dir`, whose shells wait at
    /// their prompt; the section is turned on.
    fn app_with(dir: &std::path::Path, names: &[&str]) -> (App, Vec<ProjectId>) {
        let agents = dir.join("agent-homes");
        let config = Config {
            data_dir: Some(dir.join("data")),
            agent_homes: termroost_core::AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            ..Default::default()
        };
        let mut core = Core::open(config).unwrap();
        let shell = if cfg!(windows) { "cmd /k" } else { "sh" };
        core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
        let projects = names
            .iter()
            .map(|name| {
                let created =
                    Command::CreateProject { name: (*name).into(), working_dir: dir.into(), shell: None, host: None };
                let Ok(Outcome::Project(p)) = core.dispatch(created) else { panic!("no project") };
                p
            })
            .collect();
        let mut app = App::new(core, None).0;
        let _ = app.update(Message::Recent(RecentMsg::Show(true)));
        (app, projects)
    }

    /// What the simulator draws with: the app's fonts.
    fn simulated() -> iced::Settings {
        iced::Settings {
            default_font: theme::UI,
            default_text_size: theme::TEXT.into(),
            fonts: theme::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect(),
            ..Default::default()
        }
    }

    /// A terminal of `project`.
    fn pane_of(app: &App, project: ProjectId) -> PaneId {
        app.core.state().tabs_of(project).next().unwrap().layout.panes()[0]
    }

    fn typed(app: &mut App, project: ProjectId) {
        let pane = pane_of(app, project);
        let _ = app.update(Message::Recent(RecentMsg::Typed(pane)));
    }

    fn recent(app: &App) -> Vec<ProjectId> {
        app.recent_projects().iter().map(|p| p.id).collect()
    }

    #[test]
    fn projects_typed_into_and_heard_from_are_recent() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c", "d"]);
        let [a, b, c, d] = projects[..] else { unreachable!() };
        let _ = app.update(Message::SelectProject(a));
        assert!(recent(&app).is_empty() && app.view_recent().is_none(), "looking at a project is not using it");

        typed(&mut app, c);
        typed(&mut app, a);
        assert_eq!(app.prefs.recent_projects, [a, c], "the latest first");
        assert_eq!(recent(&app), [a, c], "shown in the list's order");
        assert!(app.view_recent().is_some());

        // An agent of another project is done: the project is heard from.
        let done = Alert::Agent { agent: None, event: AgentEvent::Done, message: None };
        let alert = |app: &mut App, project| {
            let pane = pane_of(app, project);
            let _ = app.update(Message::Core(Event::Alert { pane, alert: done.clone() }));
        };
        alert(&mut app, d);
        assert_eq!(app.prefs.recent_projects, [d, a, c]);
        // The terminal on screen sends none: the user is looking at it.
        let _ = app.update(Message::SelectProject(b));
        alert(&mut app, b);
        assert_eq!(app.prefs.recent_projects, [d, a, c]);

        let _ = app.update(Message::Recent(RecentMsg::Count(2)));
        assert_eq!(recent(&app), [a, d], "the two latest");
        let _ = app.update(Message::Recent(RecentMsg::Remove(d)));
        assert_eq!(recent(&app), [a, c], "the one before takes its place");
        typed(&mut app, d);
        assert_eq!(recent(&app), [a, d], "typed into again, it is back");
    }

    #[test]
    fn keys_typed_into_a_terminal_tell_the_app_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with(dir.path(), &["a", "b"]);
        // The project on screen: its terminal has started.
        let project = app.core.state().selected_project.unwrap();
        let pane = pane_of(&app, project);
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(1200.0, 700.0), app.view());
        // The terminal is in the middle of the window; a click gives it
        // the keyboard.
        ui.point_at(iced::Point::new(640.0, 400.0));
        let _ = ui.simulate(iced_test::simulator::click());
        let _ = ui.typewrite("dir");
        let messages: Vec<Message> = ui.into_messages().collect();
        let told = |m: &&Message| matches!(m, Message::Recent(RecentMsg::Typed(p)) if *p == pane);
        assert_eq!(messages.iter().filter(told).count(), 1, "at the first key, not at each");
        for message in messages {
            let _ = app.update(message);
        }
        assert_eq!(app.prefs.recent_projects, [project]);
    }

    #[test]
    fn the_section_shows_once_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        let _ = app.update(Message::Recent(RecentMsg::Show(false)));
        typed(&mut app, c);
        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::All)));
        assert!(recent(&app).is_empty() && app.view_recent().is_none(), "turned off");
        assert_eq!(app.walked_projects(), [a, b, c], "the whole list, though it was folded");

        // What was used meanwhile is there as soon as it is turned on.
        let _ = app.update(Message::Recent(RecentMsg::Show(true)));
        assert!(app.prefs.show_recent);
        assert_eq!(recent(&app), [c]);
        assert_eq!(app.walked_projects(), [c]);
    }

    #[test]
    fn the_setting_is_with_the_appearance() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with(dir.path(), &["a", "b"]);
        // Settings as they open, without looking for what is installed.
        app.settings = Some(crate::app::SettingsState::default());
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(1200.0, 3200.0), app.view());
        assert!(ui.find("Show recent projects").is_ok());
        drop(ui);

        // How many, while it is on: the slider is left of its number.
        let _ = app.update(Message::Recent(RecentMsg::Count(17)));
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(1200.0, 3200.0), app.view());
        assert!(ui.find("Recent projects to show").is_ok());
        let number = ui.find("17").unwrap().bounds();
        ui.point_at(iced::Point::new(number.x - 12.0 - 218.0, number.center_y()));
        let _ = ui.simulate(iced_test::simulator::click());
        let messages: Vec<Message> = ui.into_messages().collect();
        assert!(messages.iter().any(|m| matches!(m, Message::Recent(RecentMsg::Count(1)))), "{messages:?}");

        let _ = app.update(Message::Recent(RecentMsg::Show(false)));
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(1200.0, 3200.0), app.view());
        assert!(ui.find("Show recent projects").is_ok());
        assert!(ui.find("Recent projects to show").is_err(), "nothing to count while it is off");
    }

    #[test]
    fn the_count_goes_from_one_to_the_most() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        for p in &projects {
            typed(&mut app, *p);
        }
        let mut count = |n| {
            let _ = app.update(Message::Recent(RecentMsg::Count(n)));
            app.prefs.recent_count
        };
        assert_eq!(count(0), 1);
        assert_eq!(count(99), usize::from(MAX_COUNT));
        assert_eq!(count(12), 12);
        assert_eq!(recent(&app), projects, "more than there are: all of them");

        // The heading's menu has the slider's number among its own.
        let _ = app.update(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Count))));
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(190.0, 620.0), app.view_projects());
        assert!(ui.find("Show 12").is_ok() && ui.find("Show 10").is_ok());
    }

    #[test]
    fn a_recent_project_s_folder_can_be_copied() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["first-one", "b"]);
        typed(&mut app, projects[0]);
        let mut ui = iced_test::Simulator::with_size(simulated(), iced::Size::new(190.0, 620.0), app.view_projects());
        // Its row in the section, over its row in the list.
        let name = ui.find("first-one").unwrap().bounds();
        // The button is in the room at the row's right end.
        ui.point_at(iced::Point::new(190.0 - COLUMN_PADDING - ACTIONS_WIDTH / 2.0, name.center_y()));
        let _ = ui.simulate(iced_test::simulator::click());
        let messages: Vec<Message> = ui.into_messages().collect();
        let dir = place_path(&app.core.project_machine(projects[0]), dir.path());
        assert!(messages.iter().any(|m| matches!(m, Message::CopyText(t) if *t == dir)), "{messages:?}");
        assert!(!messages.iter().any(|m| matches!(m, Message::SelectProject(_))), "the row isn't clicked");
    }

    #[test]
    fn the_sections_fold_and_the_shortcuts_walk_what_shows() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b-side", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        typed(&mut app, c);
        typed(&mut app, a);
        assert_eq!(app.walked_projects(), [a, b, c], "the whole list shows");

        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::All)));
        assert!(app.prefs.all_folded);
        assert_eq!(app.walked_projects(), [a, c], "only the recent ones show");
        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::Recent)));
        assert_eq!(app.walked_projects(), [a, b, c], "no project shows: none is left out");
        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::Recent)));

        // A search shows what it finds, among all projects. (It looks at
        // the folder's name too, which they share: a temporary folder's
        // has no dash.)
        let _ = app.update(Message::ProjectSearch("b-s".into()));
        assert!(recent(&app).is_empty() && app.view_recent().is_none());
        assert_eq!(app.walked_projects(), [b]);
        let _ = app.update(Message::ProjectSearch(String::new()));

        // With nothing recent the list is whole again, though folded.
        let _ = app.update(Message::Recent(RecentMsg::Remove(a)));
        let _ = app.update(Message::Recent(RecentMsg::Remove(c)));
        assert!(app.view_recent().is_none());
        assert_eq!(app.walked_projects(), [a, b, c]);
    }

    #[test]
    fn a_project_moves_past_those_folded_away() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        typed(&mut app, a);
        typed(&mut app, c);
        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::All)));
        let _ = app.update(Message::SelectProject(c));
        let _ = app.update(Message::Shortcut(Action::MoveProjectUp));
        let listed: Vec<ProjectId> = app.core.state().projects.iter().map(|p| p.id).collect();
        assert_eq!(listed, [c, a, b]);
        assert_eq!(recent(&app), [c, a], "a move that shows");
    }

    #[test]
    fn what_leaves_the_screen_is_let_go() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        let _ = app.update(Message::Recent(RecentMsg::Count(1)));
        typed(&mut app, a);
        let _ = app.update(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Project(a)))));
        typed(&mut app, a);
        assert_eq!(app.recent_menu, Some(RecentMenu::Project(a)), "its row is still there");
        typed(&mut app, b);
        assert_eq!(app.recent_menu, None, "its row went");
        typed(&mut app, a);
        assert_eq!(app.recent_menu, None, "and came back without it");

        let _ = app.update(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Count))));
        typed(&mut app, c);
        assert_eq!(app.recent_menu, Some(RecentMenu::Count));
        let _ = app.update(Message::ProjectSearch("zzz".into()));
        let _ = app.update(Message::ProjectSearch(String::new()));
        assert_eq!(app.recent_menu, None, "a search hid it");

        let _ = app.update(Message::StartRename(RenameTarget::Project(b)));
        assert!(app.rename.is_some());
        let _ = app.update(Message::Recent(RecentMsg::Fold(Section::All)));
        assert!(app.rename.is_none(), "its box was folded away");
    }

    #[test]
    fn a_window_of_unknown_size_leaves_the_rows_room() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with(dir.path(), &["a", "b"]);
        // Moved before it was ever resized.
        let _ = app.update(Message::WindowMoved(iced::Point::new(10.0, 10.0)));
        assert_eq!(app.recent_room(), f32::INFINITY);
        let _ = app.update(Message::WindowResized(iced::Size::new(1200.0, 700.0)));
        assert_eq!(app.recent_room(), 700.0 - AROUND - LIST_ROOM);
    }

    #[test]
    fn menus_of_the_list_close_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        typed(&mut app, projects[0]);
        let count = Message::Recent(RecentMsg::Menu(Some(RecentMenu::Count)));
        let _ = app.update(count.clone());
        assert_eq!(app.recent_menu, Some(RecentMenu::Count));
        let _ = app.update(count.clone());
        assert_eq!(app.recent_menu, None, "the button that opened it closes it");

        let _ = app.update(count);
        let row = crate::sidebar::ListMenu { row: groups::Row::Project(projects[1]), at_pointer: true };
        let _ = app.update(Message::ListMenu(Some(row)));
        assert!(app.recent_menu.is_none() && app.list_menu.is_some());
        let _ = app.update(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Project(projects[0])))));
        assert!(app.recent_menu.is_some() && app.list_menu.is_none());
        let _ = app.update(Message::Escape);
        assert!(app.recent_menu.is_none());

        let _ = app.update(Message::Recent(RecentMsg::Menu(Some(RecentMenu::Count))));
        let _ = app.update(Message::Recent(RecentMsg::Count(7)));
        assert!(app.recent_menu.is_none() && app.prefs.recent_count == 7);
    }

    #[test]
    fn archived_projects_come_back_recent_and_deleted_ones_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        typed(&mut app, a);
        typed(&mut app, b);
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(groups::Row::Project(a))));
        assert!(app.core.state().archived(a).is_some());
        assert_eq!(recent(&app), [b], "out of the list, out of the section");
        typed(&mut app, c);
        assert_eq!(app.prefs.recent_projects, [c, b, a], "its place is kept");
        let _ = app.update(Message::Archive(ArchiveMsg::Restore(groups::Row::Project(a))));
        assert_eq!(recent(&app), [a, b, c]);

        app.dispatch(Command::DeleteProject(b));
        assert_eq!(recent(&app), [a, c]);
        typed(&mut app, a);
        assert_eq!(app.prefs.recent_projects, [a, c], "forgotten when the next project is used");
    }

    #[test]
    fn deleting_a_project_forgets_it_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        typed(&mut app, c);
        typed(&mut app, b);
        typed(&mut app, a);
        // A new project can have its id after a restart.
        let _ = app.update(Message::AskDeleteProject(b));
        let _ = app.update(Message::Enter);
        assert!(app.core.state().project(b).is_none());
        assert_eq!(app.prefs.recent_projects, [a, c]);

        // From the archive too.
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(groups::Row::Project(c))));
        let _ = app.update(Message::Archive(ArchiveMsg::Open));
        let _ = app.update(Message::Archive(ArchiveMsg::AskDelete(groups::Row::Project(c))));
        let _ = app.update(Message::Enter);
        assert!(app.core.state().archived(c).is_none());
        assert_eq!(app.prefs.recent_projects, [a]);
    }

    #[test]
    fn the_section_is_kept_with_the_preferences() {
        let prefs = Prefs {
            show_recent: true,
            recent_projects: ids(&[3, 1]),
            recent_count: 7,
            all_folded: true,
            ..Prefs::default()
        };
        let saved = serde_json::to_string(&prefs).unwrap();
        let read: Prefs = serde_json::from_str(&saved).unwrap();
        assert_eq!(read.recent_projects, ids(&[3, 1]));
        assert!(read.show_recent && read.recent_count == 7 && read.all_folded && !read.recent_folded);
        // Preferences saved before there was a section: it is off, as it
        // comes.
        let old: Prefs = serde_json::from_str("{}").unwrap();
        assert!(!old.show_recent && old.recent_projects.is_empty());
        assert!(old.recent_count == DEFAULT_COUNT && !old.all_folded);
    }
}
