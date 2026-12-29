//! Project and tab columns. Both lists can be reordered by dragging, and a
//! search box filters the projects. Over the projects are the recent ones
//! (see `recent`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use iced::advanced::text::{Paragraph as _, Renderer};
use iced::alignment::Vertical;
use iced::widget::{
    Column, MouseArea, button, column, container, hover, mouse_area, opaque, responsive, row, space, stack, text,
    tooltip,
};
use iced::{Alignment, Element, Length, Padding, Size};
use termroost_core::git::{self, Head};
use termroost_core::{AgentKind, Machine, PaneId, Project, ProjectGroup, RemoteStatus, Tab, TabId};

use crate::agent_icon::{agent_icon, terminal_icon};
use crate::app::{App, DropTarget, Message, PROJECT_SEARCH, RENAME_INPUT, RenameTarget};
use crate::archive::ArchiveMsg;
use crate::branches::unmerged_label;
use crate::busy::busy_mark;
use crate::connections::ConnectionsMsg;
use crate::context_menu::context_menu;
use crate::groups::{self, Row};
use crate::icons::{Icon, icon};
use crate::keymap::Action;
use crate::mythos::MythosMsg;
use crate::notify::{Category, Notice};
use crate::on_escape::on_escape;
use crate::reorder::reorder;
use crate::resizable::{DIVIDER, Resize, Widths, resizable};
use crate::standing::{count_text, uncommitted_label};
use crate::theme::{self, BOLD, SEMIBOLD, Tone};
use crate::ui::{self, ICON_BUTTON_WIDTH, icon_button, tip};
use crate::worktree::WorktreeMsg;
use crate::worktree_remove::RemoveMsg;

/// Width of the edit/delete buttons in the selected list item.
pub(crate) const ACTIONS_WIDTH: f32 = 26.0;
/// Space between the items of the project and session lists.
pub(crate) const LIST_SPACING: f32 = 2.0;
/// How far right a group's projects are.
const GROUP_INDENT: f32 = 12.0;
/// Space between a column's edges and its list.
pub const COLUMN_PADDING: f32 = 8.0;
/// The padding of a column's header, which lines its text up with the list's.
const HEADER_PADDING: Padding = Padding { top: 10.0, right: COLUMN_PADDING, bottom: 6.0, left: 16.0 };
/// The room "Projects" needs over the list of them.
const HEADING_WIDTH: f32 = 46.0;
const HEADING_HEIGHT: f32 = 18.0;

/// The most either column can be made to take.
const MOST_WIDTH: f32 = 480.0;
/// What the terminals keep of the window's width, however wide the columns
/// were made: enough for some forty characters a line.
pub const TERMINALS_ROOM: f32 = 340.0;

/// A column at the left, as wide as the user makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideColumn {
    Projects,
    Sessions,
}

impl SideColumn {
    pub const fn default_width(self) -> f32 {
        match self {
            Self::Projects => 190.0,
            Self::Sessions => 210.0,
        }
    }

    /// The least its buttons fit in. The projects header has nothing to spare
    /// once all of its show, with their counts; a session's leave room for
    /// how many terminals it has.
    const fn least_width(self) -> f32 {
        match self {
            Self::Projects => 190.0,
            Self::Sessions => 176.0,
        }
    }
}

const NEW_WORKTREE_TIP: &str = "New worktree\nIn a session of its own, or open an existing one";

/// Powerline's branch symbol, which the bundled JetBrains Mono has.
const BRANCH_SYMBOL: &str = "\u{E0A0}";

/// A git branch (or detached commit) with the branch symbol, cut to `max` characters.
pub fn branch_label<'a>(head: &Head, size: f32, max: usize) -> Element<'a, Message> {
    let name = cut_end(&head.to_string(), |s| s.chars().count() <= max);
    with_branch_symbol(text(name).size(size).wrapping(text::Wrapping::None), size)
}

/// [`branch_label`] in the size of [`muted_text`], as much of it as the width
/// it is given has room for.
fn fitted_branch<'a>(head: &Head) -> Element<'a, Message> {
    let name = head.to_string();
    let name = responsive(move |room| {
        let name = cut_end(&name, |s| muted_width(s) <= room.width);
        text(name).size(MUTED_SIZE).wrapping(text::Wrapping::None).into()
    });
    with_branch_symbol(name.height(text::LineHeight::default().to_absolute(MUTED_SIZE.into())), MUTED_SIZE)
}

/// As much of the start of `name` as `fits`, with "…" for the rest.
fn cut_end(name: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(name) {
        return name.to_owned();
    }
    let mut starts = name.char_indices().rev().map(|(end, _)| format!("{}…", &name[..end]));
    starts.find(|s| fits(s)).unwrap_or_else(|| "…".to_owned())
}

fn with_branch_symbol<'a>(name: impl Into<Element<'a, Message>>, size: f32) -> Element<'a, Message> {
    row![
        text(BRANCH_SYMBOL)
            .font(theme::MONO)
            .size(size)
            .style(|t: &iced::Theme| text::Style { color: Some(theme::accent(t)) }),
        name.into(),
    ]
    .spacing(4)
    .align_y(Alignment::Center)
    .into()
}

/// Text size of [`muted_text`].
const MUTED_SIZE: f32 = 11.0;

pub fn muted_text<'a>(s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
    text(s).size(MUTED_SIZE).style(ui::muted)
}

/// Shows a path with the home directory abbreviated to `~`.
pub fn display_dir(path: &std::path::Path) -> String {
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf())
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
    }
    path.display().to_string()
}

/// Like [`display_dir`], in at most `max` characters (see [`shorten`]).
pub fn short_dir(path: &std::path::Path, max: usize) -> String {
    shorten(None, &display_dir(path), |s| s.chars().count() <= max)
}

/// A folder of a computer as [`muted_text`] shows it in a given width: on a
/// remote host after its name, scp style (`droplet:~/app`), with `~` for the
/// home folder there once it is known.
pub fn place_label(machine: &Machine, path: &Path) -> impl Fn(f32) -> String + 'static {
    let (host, dir) = (machine.host().map(str::to_owned), shown_dir(machine, path));
    move |width| shorten(host.as_deref(), &dir, |s| muted_width(s) <= width)
}

/// [`place_label`] on a line of its own.
pub fn place_line<'a>(machine: &Machine, path: &Path) -> Element<'a, Message> {
    let label = place_label(machine, path);
    responsive(move |room| muted_text(label(room.width)).wrapping(text::Wrapping::None).into())
        .height(text::LineHeight::default().to_absolute(MUTED_SIZE.into()))
        .into()
}

/// `path` with `~` for the home folder of the computer it is on.
fn shown_dir(machine: &Machine, path: &Path) -> String {
    let Machine::Remote(host) = machine else { return display_dir(path) };
    match host.home().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// How wide `s` is as [`muted_text`]: its characters' widths, each measured
/// once, as this is asked for every line each time the window is laid out.
fn muted_width(s: &str) -> f32 {
    thread_local! {
        static WIDTHS: RefCell<HashMap<char, f32>> = RefCell::default();
    }
    let measure = |s: &str| {
        let paragraph = <iced::Renderer as Renderer>::Paragraph::with_text(iced::advanced::Text {
            content: s,
            bounds: Size::INFINITE,
            size: MUTED_SIZE.into(),
            line_height: text::LineHeight::default(),
            font: theme::UI,
            align_x: text::Alignment::Left,
            align_y: Vertical::Top,
            shaping: text::Shaping::default(),
            wrapping: text::Wrapping::None,
        });
        paragraph.min_width()
    };
    // Between two others: a space alone has no width.
    let of = |c: char| measure(&format!("|{c}|")) - measure("||");
    WIDTHS.with_borrow_mut(|widths| s.chars().map(|c| *widths.entry(c).or_insert_with(|| of(c))).sum())
}

/// `path` with the host in front for a remote one (`droplet:/srv/app`), as
/// `scp` and `rsync` take it.
pub fn place_path(machine: &Machine, path: &Path) -> String {
    match machine.host() {
        Some(host) => format!("{host}:{}", path.display()),
        None => path.display().to_string(),
    }
}

/// The folder `path`, after its `host` if it is on another, as much of it as
/// `fits`. The first folders go first, then the user at the host, then the
/// middle of the last folder's name, then of the host's.
fn shorten(host: Option<&str>, path: &str, fits: impl Fn(&str) -> bool) -> String {
    /// What is left at least of a name that loses its middle.
    const LEAST: usize = 8;
    let at = |host: Option<&str>, path: &str| host.map_or_else(|| path.to_owned(), |host| format!("{host}:{path}"));
    let full = at(host, path);
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if fits(&full) {
        return full;
    }
    let last = parts.last().copied().unwrap_or(path);
    // `~` and `/` have nothing before them to leave out.
    let before = if last == path { "" } else { "…/" };
    let ends = (1..parts.len()).map(|from| at(host, &format!("…/{}", parts[from..].join("/"))));
    let address = host.map(|h| h.rsplit_once('@').map_or(h, |(_, address)| address));
    let lengths = |name: &str| (LEAST..=name.chars().count().max(LEAST)).rev();
    let cut_folder = |max| format!("{before}{}", ui::middle_cut(last, max));
    let folder_cut = lengths(last).map(|max| at(address, &cut_folder(max)));
    let host_cut = lengths(address.unwrap_or_default())
        .map(|max| at(address.map(|a| ui::middle_cut(a, max)).as_deref(), &cut_folder(LEAST)));
    let mut shortest = full;
    for shorter in ends.chain(folder_cut).chain(host_cut) {
        if fits(&shorter) {
            return shorter;
        }
        shortest = shorter;
    }
    shortest
}

/// Whether a project matches the projects search: each word of `query` is in
/// its name, its group's name or its folder's name, ignoring case. An empty
/// query matches all.
pub fn matches_search(name: &str, group: Option<&str>, dir: &Path, query: &str) -> bool {
    let mut words = query.split_whitespace().map(str::to_lowercase).peekable();
    if words.peek().is_none() {
        return true;
    }
    let name = name.to_lowercase();
    let group = group.unwrap_or_default().to_lowercase();
    // Not the whole path: its first folders are often shared by every project.
    let folder = dir.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
    words.all(|w| name.contains(&w) || group.contains(&w) || folder.contains(&w))
}

/// The menu of a row of the projects list, while it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListMenu {
    pub row: Row,
    /// Opened by a right-click, where it was; else under the row's ⋯ button.
    pub at_pointer: bool,
}

/// Width of the menu of a row of the projects list.
const MENU_WIDTH: f32 = 170.0;

/// A menu of actions, each a label and what it sends.
pub(crate) fn menu<'a>(items: impl IntoIterator<Item = (&'a str, Message)>) -> Element<'a, Message> {
    let items = items.into_iter().map(|(label, msg)| {
        button(text(label).size(13)).width(Length::Fill).padding([5, 10]).style(theme::row_button).on_press(msg).into()
    });
    container(Column::with_children(items)).padding(4).width(MENU_WIDTH).style(theme::menu).into()
}

/// The button over the projects that opens the archive, with how many
/// projects are in it: counted like the bell's, but quiet, as nothing there
/// waits for the user.
fn archive_button<'a>(count: usize) -> Element<'a, Message> {
    let ink = |t: &iced::Theme| theme::ink(t).scale_alpha(0.78);
    let content = row![icon(Icon::Archive, 14.0, ink), ui::count_label(count)].spacing(4).align_y(Alignment::Center);
    let button = button(content)
        .padding(Padding::new(4.0).right(6.0))
        .style(theme::button_ghost)
        .on_press(Message::Archive(ArchiveMsg::Open));
    tip(button, "Archived projects", tooltip::Position::Bottom)
}

/// Text size of a list item's name.
pub(crate) const NAME_SIZE: f32 = 14.0;
/// Space around the text of a list item.
pub(crate) const ITEM_PADDING: Padding = Padding { top: 7.0, right: 6.0, bottom: 7.0, left: 6.0 };

/// `content` centered on the first line of a list item's name, where it
/// stays when the name wraps.
fn on_first_line<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    let line = text::LineHeight::default().to_absolute(NAME_SIZE.into());
    container(content).height(line).align_y(Alignment::Center).into()
}

/// A list item: the bar that marks the selected one, `body` (which takes the
/// clicks) and room for `actions`, in a list that has them. The widgets are
/// the same whether it's selected or not, so the mouse area keeps its click
/// state and a double click on an unselected item still registers.
/// `drop_target` outlines it while a task is held over it.
pub(crate) fn list_item<'a>(
    body: MouseArea<'a, Message>,
    actions: Option<Element<'a, Message>>,
    selected: bool,
    drop_target: bool,
) -> Element<'a, Message> {
    let bar = container(space()).width(3).height(Length::Fill).style(theme::selection_bar(selected));
    // The bar gets its height from the actions, being laid out before the
    // body: without them, that of the two buttons other items have there.
    let height = if actions.is_some() { Length::Fill } else { (2.0 * ICON_BUTTON_WIDTH).into() };
    let bar = container(bar).padding([9, 0]).height(height);
    // As tall as the body. Without the explicit height the bar would make the
    // whole item fill, and a project in a group (beside the group's rail,
    // which fills too) would have no height at all.
    let line =
        row![bar, body].push(actions.map(|actions| container(actions).width(ACTIONS_WIDTH))).height(Length::Shrink);
    container(line.align_y(Alignment::Center)).width(Length::Fill).style(theme::list_item(selected, drop_target)).into()
}

/// The edit and delete buttons of the selected item; room for them on the others.
fn item_actions<'a>(selected: bool, edit: (Message, &'a str), delete: (Message, &'a str)) -> Element<'a, Message> {
    if selected {
        column![icon_button(Icon::Edit, edit.0, edit.1), icon_button(Icon::Trash, delete.0, delete.1)].into()
    } else {
        space::horizontal().width(ACTIONS_WIDTH).into()
    }
}

/// A button that copies `dir`, for over the end of the folder line that ends a
/// list item.
fn copy_dir_button<'a>(dir: String, selected: bool) -> Element<'a, Message> {
    over_last_line(icon_button(Icon::Copy, Message::CopyText(dir), "Copy path"), ICON_BUTTON_WIDTH, selected)
}

/// `buttons`, that tall, over the end of the small text that ends a list item.
/// They sit on the item's own fill, which hides the end of a long line rather
/// than letting it run under them.
fn over_last_line<'a>(buttons: Element<'a, Message>, height: f32, selected: bool) -> Element<'a, Message> {
    let buttons =
        container(buttons).padding(Padding { left: 4.0, ..Padding::ZERO }).style(theme::list_item_cover(selected));
    // Centered on the line.
    let line = text::LineHeight::default().to_absolute(MUTED_SIZE.into()).0;
    let bottom = ITEM_PADDING.bottom + (line - height) / 2.0;
    container(buttons)
        .padding(Padding { right: ITEM_PADDING.right, bottom, ..Padding::ZERO })
        .align_right(Length::Fill)
        .align_bottom(Length::Fill)
        .into()
}

/// The line down the left of a group's projects, as wide as they are indented.
fn group_rail<'a>() -> Element<'a, Message> {
    let line = container(space::horizontal()).width(1).height(Length::Fill).style(theme::divider);
    container(line).padding(Padding { left: 6.0, ..Padding::ZERO }).width(GROUP_INDENT).height(Length::Fill).into()
}

/// "+ New …" under the last item of a list, as wide as the list.
fn add_item<'a>(msg: Message, label: &'a str) -> Element<'a, Message> {
    let content =
        row![icon(Icon::Plus, 13.0, theme::muted), text(label).size(theme::TEXT)].spacing(8).align_y(Alignment::Center);
    button(content).width(Length::Fill).padding([6, 11]).style(theme::add_item_button).on_press(msg).into()
}

fn activity_dot<'a>(on: bool) -> Element<'a, Message> {
    if on {
        text("●").size(10).style(|t: &iced::Theme| text::Style { color: Some(theme::accent(t)) }).into()
    } else {
        space::horizontal().width(0).into()
    }
}

/// What a list item shows next to its name: the mark of an unseen alert
/// (✗ a failure, ✓ an agent), else a dot for new output.
fn marker<'a>(notice: Option<&Notice>, activity: bool) -> Element<'a, Message> {
    let Some(n) = notice else { return activity_dot(activity) };
    let category = n.category;
    tip(
        text(n.glyph())
            .size(13)
            .font(BOLD)
            .style(move |t: &iced::Theme| text::Style { color: Some(theme::notice_color(t, category)) }),
        n.headline.clone(),
        tooltip::Position::Bottom,
    )
}

/// A mark at the end of a session's branch line, or of a folder's in the
/// Files tab: an icon and how many of what it stands for, in the color of
/// `tone`; `label` says it in words.
pub fn standing_mark<'a>(glyph: Icon, n: usize, tone: Tone, label: String) -> Element<'a, Message> {
    let color = move |t: &iced::Theme| theme::tone_text(t, tone);
    let count =
        text(count_text(n)).size(MUTED_SIZE).font(SEMIBOLD).style(move |t| text::Style { color: Some(color(t)) });
    let mark = row![icon(glyph, 12.0, color), count].spacing(2).align_y(Alignment::Center);
    tip(mark, label, tooltip::Position::Bottom)
}

impl App {
    /// For a remote project whose host isn't connected: a line saying so,
    /// with why in its tooltip when connecting failed.
    fn connection_note<'a>(&self, p: &Project) -> Option<Element<'a, Message>> {
        let host = p.host.as_deref()?;
        let (line, tone, why) = match self.core.remote_status(host) {
            RemoteStatus::Connecting => ("connecting…", Tone::Warning, None),
            RemoteStatus::Copying => ("copying Terminal Rooster's helper there…", Tone::Warning, None),
            RemoteStatus::Lost => ("connection lost", Tone::Warning, None),
            RemoteStatus::Failed(e) => ("can't connect", Tone::Danger, Some(e)),
            RemoteStatus::NoHelper { system, .. } if termroost_core::remote::helpers::can_build(&system) => {
                // The connections say what it takes, and do it, or show it.
                let (line, why) = match self.helpers.is_building() {
                    true => (
                        "building a helper…",
                        format!("Building Terminal Rooster's helper for {system}\nClick to see it"),
                    ),
                    false => (
                        "needs a helper",
                        format!("There is no Terminal Rooster helper for {system} here yet\nClick to build it"),
                    ),
                };
                let note = text(line).size(MUTED_SIZE).style(theme::tone_text_style(Tone::Warning));
                let open = mouse_area(note)
                    .on_press(Message::Connections(ConnectionsMsg::Open))
                    .interaction(iced::mouse::Interaction::Pointer);
                return Some(tip(open, why, tooltip::Position::Bottom));
            }
            RemoteStatus::NoHelper { why, .. } => ("can't connect", Tone::Danger, Some(why)),
            RemoteStatus::Idle | RemoteStatus::Connected => return None,
        };
        let note = text(line).size(MUTED_SIZE).wrapping(text::Wrapping::None).style(theme::tone_text_style(tone));
        Some(match why {
            // Clicked, it tries again now, and SSH may ask what it needs.
            Some(why) => {
                let again = mouse_area(note)
                    .on_press(Message::ConnectHost(host.to_owned()))
                    .interaction(iced::mouse::Interaction::Pointer);
                tip(again, format!("{why}\nClick to try again"), tooltip::Position::Bottom)
            }
            None => note.into(),
        })
    }

    /// The alert to show for a set of terminals: a failure before an agent.
    fn notice_of(&self, panes: impl IntoIterator<Item = PaneId>) -> Option<&Notice> {
        let found: Vec<&Notice> = panes.into_iter().filter_map(|p| self.notices.get(&p)?.first()).collect();
        found.iter().find(|n| n.category == Category::Error).or(found.first()).copied()
    }

    fn tab_notice(&self, tab: &Tab) -> Option<&Notice> {
        self.notice_of(tab.layout.panes())
    }

    /// What a row shows beside its name for the `projects` it stands for:
    /// the speaker of a file of theirs that plays, what runs in their
    /// terminals, then their alert, or a dot for new output.
    pub(crate) fn marks_of<'a>(&'a self, projects: &[&Project]) -> [Element<'a, Message>; 3] {
        let s = self.core.state();
        let tabs = || projects.iter().flat_map(|p| s.tabs_of(p.id));
        let notice = self.notice_of(tabs().flat_map(|t| t.layout.panes()));
        let busy = self.busy_in(tabs().flat_map(|t| t.layout.panes()));
        let speaker = self
            .sounding()
            .filter(|playing| tabs().any(|t| t.id == playing.tab))
            .map(|playing| crate::editor::media::speaker(&playing, 13.0, true));
        [speaker.into(), busy_mark(busy, theme::accent), marker(notice, tabs().any(|t| self.activity.contains(&t.id)))]
    }

    fn rename_input(&self, target: RenameTarget) -> Option<Element<'_, Message>> {
        let r = self.rename.as_ref().filter(|r| r.target == target)?;
        Some(
            ui::input("Name", &r.value)
                .id(RENAME_INPUT)
                .on_input(Message::RenameInput)
                .on_submit(Message::RenameCommit)
                .into(),
        )
    }

    /// The two columns at the left, with `beside` right of them, which keeps
    /// `room` of the window's width.
    pub(crate) fn view_columns<'a>(&'a self, beside: Element<'a, Message>, room: f32) -> Element<'a, Message> {
        let column = |column: SideColumn, content, rest, beside| {
            let widths =
                Widths { width: self.column_width(column), least: column.least_width(), most: MOST_WIDTH, beside };
            resizable(content, rest, widths, move |resize| Message::ResizeColumn(column, resize)).into()
        };
        // In a small window the sessions give way first, down to their least.
        let sessions = column(SideColumn::Sessions, self.view_tabs(), beside, room);
        let room = room + DIVIDER + SideColumn::Sessions.least_width();
        column(SideColumn::Projects, self.view_projects(), sessions, room)
    }

    fn column_width(&self, column: SideColumn) -> f32 {
        match column {
            SideColumn::Projects => self.prefs.projects_width,
            SideColumn::Sessions => self.prefs.sessions_width,
        }
    }

    pub(crate) fn resize_column(&mut self, column: SideColumn, resize: Resize) {
        let width = match column {
            SideColumn::Projects => &mut self.prefs.projects_width,
            SideColumn::Sessions => &mut self.prefs.sessions_width,
        };
        match resize {
            Resize::To(to) => {
                *width = to;
                return;
            }
            Resize::Done => {}
            Resize::Reset => *width = column.default_width(),
        }
        // Not at every step of a drag.
        self.mark_prefs();
    }

    pub(crate) fn view_projects(&self) -> Element<'_, Message> {
        let s = self.core.state();
        // The heading takes what the buttons leave, and goes if that's too
        // little for it: archived projects and many notifications need it.
        let heading = responsive(|room| match room.width >= HEADING_WIDTH {
            true => ui::heading("Projects").wrapping(text::Wrapping::None).into(),
            false => space::horizontal().into(),
        })
        .height(HEADING_HEIGHT);
        let mut header = row![heading];
        // The archive, while something is in it. Its button leaves the others
        // no room to spare, so they lose the space between them: their own
        // padding parts them.
        let archived = !s.archived.is_empty();
        if archived {
            header = header.push(archive_button(s.archived.len()));
        }
        let header = header
            .push(self.view_bell())
            .push(icon_button(Icon::Settings, Message::OpenSettings, "Settings"))
            .push(icon_button(Icon::Connections, Message::Connections(ConnectionsMsg::Open), "SSH connections"))
            .push(icon_button(Icon::Plus, Message::NewProject, self.keymap.tip("New project", Action::NewProject)))
            .spacing(if archived { 0 } else { 2 })
            .align_y(Alignment::Center)
            .padding(HEADER_PADDING);

        let shown: Vec<&Project> = self.listed_projects().collect();
        // While searching, groups show the projects found in them.
        let searching = self.searching_projects();
        let open = |g| searching || s.group(g).is_some_and(|g| !g.collapsed);
        let (rows, depths): (Vec<Row>, Vec<u8>) =
            groups::rows(&groups::entries(shown.iter().copied()), open).into_iter().unzip();
        let rows_view = rows.iter().zip(&depths).map(|(row, depth)| {
            let item = match *row {
                Row::Group(g) => s.group(g).map(|g| self.group_item(g, searching)),
                Row::Project(p) => s.project(p).map(|p| self.project_item(p, *depth > 0)),
            };
            item.unwrap_or_else(|| space::horizontal().width(0).into())
        });
        // While searching, a place in the list isn't the same place among all projects.
        let all = groups::entries(&s.projects);
        let list = reorder(rows_view)
            .spacing(LIST_SPACING)
            .nested(depths, GROUP_INDENT)
            .on_drop_if(self.rename.is_none(), move |from, target| {
                groups::drop_command(&all, &rows, from, target).map(Message::ArrangeProjects)
            });
        let mut items = column![list].spacing(LIST_SPACING).padding([0.0, COLUMN_PADDING]);
        if shown.is_empty() && !s.projects.is_empty() {
            items = items.push(container(muted_text("No projects match")).padding([6, 10]));
        }
        let items = items.push(add_item(Message::NewProject, "New project"));
        let list = ui::scroll(items).height(Length::Fill);
        // Over it the recent projects, while there are some; it can then be
        // folded away under its heading, which the section ends with. It
        // stays in its place when the section comes and goes, and keeps
        // where it was scrolled to and a rename's box.
        let (recent, list): (Element<'_, Message>, Element<'_, Message>) = match self.view_recent() {
            None => (space().into(), list.into()),
            Some(recent) if self.prefs.all_folded => (recent, space::vertical().into()),
            Some(recent) => (recent, list.into()),
        };
        container(column![header, self.project_search_box(), recent, list, self.all_tasks_button()])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::side_column)
            .into()
    }

    /// The projects the list shows: those matching the search, in their order.
    pub(crate) fn listed_projects(&self) -> impl Iterator<Item = &Project> {
        let s = self.core.state();
        let query = self.project_search.as_str();
        s.projects.iter().filter(move |p| {
            let group = p.group.and_then(|g| s.group(g)).map(|g| g.name.as_str());
            matches_search(&p.name, group, &p.working_dir, query)
        })
    }

    pub(crate) fn searching_projects(&self) -> bool {
        self.project_search.split_whitespace().next().is_some()
    }

    /// The box that filters the projects list, with a ✕ to empty it.
    fn project_search_box(&self) -> Element<'_, Message> {
        // Room on the left for the magnifier, and on the right for the ✕ while
        // there is one, so the text doesn't run under them.
        let right = if self.project_search.is_empty() { 8.0 } else { 28.0 };
        let input = ui::input(&self.keymap.hint("Search", Action::SearchProjects), &self.project_search)
            .id(PROJECT_SEARCH)
            .on_input(Message::ProjectSearch)
            .on_submit(Message::ProjectSearchSubmit)
            .padding(Padding { top: 5.0, right, bottom: 5.0, left: 29.0 });
        let magnifier = container(icon(Icon::Search, 13.0, theme::faint))
            .padding(Padding { left: 11.0, ..Padding::ZERO })
            .center_y(Length::Fill);
        // The input stays the first layer, so it keeps its focus when the ✕ comes and goes.
        let mut field = stack![on_escape(input, Message::ProjectSearchEscape), magnifier];
        if !self.project_search.is_empty() {
            let clear = icon_button(Icon::Close, Message::ProjectSearchClear, "Clear search");
            field = field.push(container(clear).padding([0, 3]).align_right(Length::Fill).center_y(Length::Fill));
        }
        container(field).padding(Padding { top: 0.0, right: COLUMN_PADDING, bottom: 8.0, left: COLUMN_PADDING }).into()
    }

    /// A group's row: a click shows or hides its projects.
    fn group_item<'a>(&'a self, group: &'a ProjectGroup, searching: bool) -> Element<'a, Message> {
        if let Some(input) = self.rename_input(RenameTarget::Group(group.id)) {
            return input;
        }
        let s = self.core.state();
        let projects: Vec<&Project> = s.projects_in(group.id).collect();
        let open = searching || !group.collapsed;
        let chevron = icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 12.0, theme::muted);
        let mut label = row![
            chevron,
            text(&group.name).size(13).font(SEMIBOLD).width(Length::Fill).wrapping(text::Wrapping::WordOrGlyph)
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let mut selected = false;
        if !open {
            // Closed, it stands for its projects: their alerts, and the selection.
            selected = projects.iter().any(|p| s.selected_project == Some(p.id));
            label = label.extend(self.marks_of(&projects));
        }
        let label = label.push(ui::badge(projects.len().to_string(), Tone::Neutral));
        let item = Row::Group(group.id);
        let mut body = mouse_area(container(label).padding(ITEM_PADDING).width(Length::Fill))
            .on_double_click(Message::GroupDoubleClicked(group.id))
            .on_right_press(Message::ListMenu(Some(ListMenu { row: item, at_pointer: true })));
        if !searching {
            // On release, so pressing it to drag it doesn't open or close it.
            body = body.on_release(Message::ToggleGroup(group.id));
        }
        // The same menu under the ⋯ button, or where the row was right-clicked.
        let menu_at = |at_pointer| {
            (self.list_menu == Some(ListMenu { row: item, at_pointer })).then(|| {
                menu([
                    ("Rename", Message::StartRename(RenameTarget::Group(group.id))),
                    ("Archive group", Message::Archive(ArchiveMsg::Archive(item))),
                    ("Delete group…", Message::AskDeleteGroup(group.id)),
                ])
            })
        };
        let more = icon_button(Icon::More, Message::ListMenu(Some(ListMenu { row: item, at_pointer: false })), "More");
        // Its right edge under the button's.
        let more = context_menu(more, menu_at(false), Message::ListMenu(None))
            .indent(ICON_BUTTON_WIDTH - MENU_WIDTH)
            .content_toggles();
        context_menu(list_item(body, Some(more.into()), selected, false), menu_at(true), Message::ListMenu(None))
            .at_pointer()
            .into()
    }

    /// A project's row; `nested` in a group, it is drawn further right.
    fn project_item<'a>(&'a self, p: &'a Project, nested: bool) -> Element<'a, Message> {
        let item = self.project_row(p);
        if nested { row![group_rail(), item].into() } else { item }
    }

    fn project_row<'a>(&'a self, p: &'a Project) -> Element<'a, Message> {
        if let Some(input) = self.rename_input(RenameTarget::Project(p.id)) {
            return input;
        }
        let s = self.core.state();
        let machine = self.core.project_machine(p.id);
        let selected = s.selected_project == Some(p.id);
        let label = column![
            row![text(&p.name).size(NAME_SIZE).width(Length::Fill).wrapping(text::Wrapping::WordOrGlyph)]
                .extend(self.marks_of(&[p]))
                .spacing(4)
                .align_y(Alignment::Center),
            place_line(&machine, &p.working_dir),
        ]
        .spacing(1);
        let label = match self.connection_note(p) {
            Some(note) => label.push(note),
            None => label,
        };
        // The folder can be copied without opening the project, from a button
        // that shows while the pointer is over it.
        let label = container(label).padding(ITEM_PADDING).width(Length::Fill);
        let item = Row::Project(p.id);
        let body = mouse_area(hover(label, copy_dir_button(place_path(&machine, &p.working_dir), selected)))
            .on_press(Message::SelectProject(p.id))
            .on_double_click(Message::StartRename(RenameTarget::Project(p.id)))
            .on_right_press(Message::ListMenu(Some(ListMenu { row: item, at_pointer: true })));
        let actions = item_actions(
            selected,
            (Message::EditProject(p.id), "Edit project"),
            (Message::AskDeleteProject(p.id), "Delete project"),
        );
        let menu = (self.list_menu.map(|m| m.row) == Some(item)).then(|| {
            menu([
                ("Edit…", Message::EditProject(p.id)),
                ("Archive", Message::Archive(ArchiveMsg::Archive(item))),
                ("Delete…", Message::AskDeleteProject(p.id)),
            ])
        });
        context_menu(list_item(body, Some(actions), selected, false), menu, Message::ListMenu(None)).at_pointer().into()
    }

    pub(crate) fn view_tabs(&self) -> Element<'_, Message> {
        let s = self.core.state();
        let Some(project) = s.selected_project.and_then(|p| s.project(p)) else {
            return container(space::horizontal())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::side_column)
                .into();
        };
        let mut header = row![
            column![
                text(&project.name).size(15).font(SEMIBOLD).wrapping(text::Wrapping::WordOrGlyph),
                place_line(&self.core.project_machine(project.id), &project.working_dir),
            ]
            .spacing(1)
            .width(Length::Fill),
            icon_button(Icon::Terminal, Message::NewTab, self.keymap.tip("New session", Action::NewSession)),
        ];
        // In a repository, the Worktrees dialog too: a new worktree gets a
        // session of its own.
        if let Some(tab) = self.active_tab_id().filter(|_| self.in_repo()) {
            header =
                header.push(icon_button(Icon::Branch, Message::Worktree(WorktreeMsg::Open(tab)), NEW_WORKTREE_TIP));
        }
        if project.host.is_none() {
            header = header.push(icon_button(Icon::Shield, Message::Mythos(MythosMsg::Open), "New Mythos session"));
        }
        let header = header.spacing(2).align_y(Alignment::Center).padding(HEADER_PADDING);
        let ids: Vec<TabId> = s.tabs_of(project.id).map(|t| t.id).collect();
        let list = reorder(s.tabs_of(project.id).map(|t| self.tab_item(project, t)))
            .spacing(LIST_SPACING)
            .on_move_if(self.rename.is_none(), move |from, to| Message::MoveTab(ids[from], to));
        let items = column![list].spacing(LIST_SPACING).padding([0.0, COLUMN_PADDING]);
        let mut heading = row![container(ui::heading("Sessions")).width(Length::Fill)].align_y(Alignment::Center);
        if s.tabs_of(project.id).next().is_some() {
            let close_all = ui::small("Close all", theme::button_ghost).on_press(Message::AskCloseSessions(project.id));
            heading = heading.push(tip(close_all, "Close all sessions", tooltip::Position::Bottom));
        }
        let heading = heading.padding(Padding { left: HEADER_PADDING.left, right: COLUMN_PADDING, ..Padding::ZERO });
        container(column![header, heading, ui::scroll(items).height(Length::Fill)].spacing(6))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::side_column)
            .into()
    }

    /// A session's branch, and at the end of its line what its work still
    /// waits for: changes to be committed, then commits to be merged into
    /// a main branch. There the marks of the sessions line up.
    fn branch_line<'a>(&self, tab: &Tab, head: &Head) -> Element<'a, Message> {
        let standing = self.standing_of(tab);
        let uncommitted = standing.and_then(|s| s.uncommitted()).map(|n| n.waiting()).filter(|n| *n > 0);
        let unmerged = standing.and_then(|s| s.unmerged.as_ref()).filter(|u| u.commits > 0);
        let marks: Vec<Element<'a, Message>> = [
            uncommitted.map(|n| standing_mark(Icon::Modified, n, Tone::Warning, uncommitted_label(n))),
            unmerged.map(|u| standing_mark(Icon::Commit, u.commits, Tone::Accent, unmerged_label(u.commits, &u.mains))),
        ]
        .into_iter()
        .flatten()
        .collect();
        // The branch gives up the room for them.
        let line = row![fitted_branch(head)].spacing(6).align_y(Alignment::Center);
        if marks.is_empty() { line.into() } else { line.push(row(marks).spacing(6)).into() }
    }

    fn tab_item<'a>(&'a self, project: &'a Project, tab: &'a Tab) -> Element<'a, Message> {
        if let Some(input) = self.rename_input(RenameTarget::Tab(tab.id)) {
            return input;
        }
        let s = self.core.state();
        let selected = project.active_tab == Some(tab.id);
        let panes = tab.layout.panes();
        let agents: Vec<&str> =
            panes.iter().filter_map(|p| s.pane(*p)?.agent.as_ref()).map(|a| a.kind.label()).collect();
        // A session that runs a command says how its run stands.
        let run = panes.iter().find_map(|p| self.run_state(*p));
        let mut subtitle = format!("{} terminal{}", panes.len(), if panes.len() == 1 { "" } else { "s" });
        if let Some(state) = run {
            subtitle = match panes.len() {
                1 => state.label(),
                _ => format!("{} · {subtitle}", state.label()),
            };
        }
        if !agents.is_empty() {
            subtitle.push_str(" · ");
            subtitle.push_str(&agents.join(", "));
        }
        let open = s.open_task_count(tab.id);
        let badge: Element<'_, Message> = if open > 0 {
            tip(ui::badge(open.to_string(), Tone::Neutral), "Open tasks", tooltip::Position::Bottom)
        } else {
            space::horizontal().width(0).into()
        };
        let mut marks =
            row![marker(self.tab_notice(tab), self.activity.contains(&tab.id))].spacing(4).align_y(Alignment::Center);
        // One logo per kind of agent, in terminal order.
        let mut kinds: Vec<AgentKind> = Vec::new();
        for kind in panes.iter().filter_map(|p| Some(s.pane(*p)?.agent.as_ref()?.kind)) {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        // A session without an agent is plain terminals: TerminalRooster's own
        // icon; or it runs a command.
        if let Some(state) = run.filter(|_| kinds.is_empty()) {
            let tone = state.tone();
            let mark = crate::icons::icon(Icon::Run, NAME_SIZE, move |t| theme::tone_color(t, tone));
            marks = marks.push(tip(mark, "Runs a command", tooltip::Position::Bottom));
        } else if kinds.is_empty() {
            marks = marks.push(tip(terminal_icon(NAME_SIZE), "Terminal", tooltip::Position::Bottom));
        }
        for kind in kinds {
            marks = marks.push(tip(agent_icon(kind, NAME_SIZE, theme::ink), kind.label(), tooltip::Position::Bottom));
        }
        // A long name wraps, breaking inside a word too when one doesn't fit.
        let name = text(&tab.title).size(NAME_SIZE).width(Length::Fill).wrapping(text::Wrapping::WordOrGlyph);
        let busy = on_first_line(busy_mark(self.busy_in(panes.iter().copied()), theme::accent));
        // The speaker of a file of the session's that plays.
        let speaker = self
            .sounding()
            .filter(|playing| playing.tab == tab.id)
            .map(|playing| on_first_line(crate::editor::media::speaker(&playing, NAME_SIZE, true)));
        let mut label =
            column![row![on_first_line(marks), name, speaker, busy, on_first_line(badge)].spacing(6)].spacing(2);
        if let Some(badge) = self.gone_badge(tab) {
            label = label.push(badge);
        } else if let Some(head) = self.git_of(tab).and_then(|g| g.head.as_ref()) {
            label = label.push(self.branch_line(tab, head));
        }
        let label = label.push(muted_text(subtitle));
        let target = DropTarget::Session(tab.id);
        // While a task is held, the session is where it can be dropped.
        let buttons = if self.task_drag.is_some() { space().into() } else { self.tab_buttons(tab, selected) };
        let body = mouse_area(hover(container(label).padding(ITEM_PADDING).width(Length::Fill), buttons))
            .on_press(Message::SelectTab(tab.id))
            .on_double_click(Message::StartRename(RenameTarget::Tab(tab.id)));
        // A task dragged from the task panel can be dropped here to link it to this session.
        let mut item = mouse_area(list_item(body, None, selected, self.is_drop_target(target)));
        if self.task_drag.is_some() {
            item = item
                .on_enter(Message::TaskDragOver(target, true))
                .on_exit(Message::TaskDragOver(target, false))
                .on_release(Message::TaskDrop(target));
        }
        item.into()
    }

    /// The buttons of a session, over the end of its last line while the
    /// pointer is over it. They act on it whether it is on screen or not.
    fn tab_buttons<'a>(&self, tab: &Tab, selected: bool) -> Element<'a, Message> {
        let gone = self.gone.contains(&self.tab_place(tab));
        let new_worktree = self.git_of(tab).filter(|_| !gone).map(|_| {
            ui::line_button(Icon::Branch, Some(Message::Worktree(WorktreeMsg::Open(tab.id))), NEW_WORKTREE_TIP)
        });
        let rename = Message::StartRename(RenameTarget::Tab(tab.id));
        let rename = ui::line_button(Icon::Edit, Some(rename), "Rename session");
        // In a linked worktree, removing that too, without the Worktrees dialog.
        let remove = self.worktree_of(tab).map(|status| {
            let looking = self.looking_over.iter().any(|p| git::same_path(p, &status.repo.worktree));
            ui::line_button(
                Icon::RemoveWorktree,
                (!looking).then_some(Message::RemoveWorktree(RemoveMsg::Quick(tab.id))),
                "Remove worktree\nWith its sessions; asks first if work would be lost",
            )
        });
        let delete = ui::line_button(Icon::Trash, Some(Message::AskDeleteTab(tab.id)), "Delete session");
        let buttons = [new_worktree, Some(rename), remove, Some(delete)].into_iter().flatten();
        // One that is disabled doesn't let the click through to the session.
        over_last_line(opaque(row(buttons)), ui::LINE_BUTTON_HEIGHT, selected)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iced::Event;
    use termroost_core::Command;

    use super::*;
    use crate::app::Dialog;
    use crate::connections::tests::{app_in, shot, shot_at, shows};
    use crate::resizable::tests::{PRESS, RELEASE, Window};
    use crate::standing::tests::stand;
    use crate::worktree_remove::tests::app_with_worktree;

    fn dir(parts: &[&str]) -> PathBuf {
        parts.iter().collect()
    }

    #[test]
    fn long_names_and_folders_stay_in_their_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let local = dir.path().join("a-folder-with-quite-a-long-name-of-its-own");
        std::fs::create_dir(&local).unwrap();
        let mut create = |name: &str, working_dir: PathBuf, host: Option<&str>| {
            let host = host.map(str::to_owned);
            app.dispatch(Command::CreateProject { name: name.into(), working_dir, shell: None, host }).unwrap();
        };
        create("a_local_project_with_a_long_name", local, None);
        create(
            "warehousescannermobile-mac",
            "/Users/someonehere/Software/warehousescannermobile".into(),
            Some("someonehere@10.0.0.20"),
        );
        let _ = app.update(Message::ShowPanel(crate::side_panel::SideTab::Files));
        for (i, name) in ["columns-local", "columns-remote"].into_iter().enumerate() {
            let project = app.core.state().projects[i].id;
            let _ = app.update(Message::SelectProject(project));
            shot(&app, name);
        }
        // As narrow as they get, and wide enough for all of it. The right
        // panel leaves them less in this window.
        let _ = app.update(Message::ClosePanel);
        for (name, projects, sessions) in [("columns-narrow", 0.0, 0.0), ("columns-wide", 400.0, 380.0)] {
            (app.prefs.projects_width, app.prefs.sessions_width) = (projects, sessions);
            shot(&app, name);
        }
        shot_at(&app, iced::Point::new(400.0, 500.0), "columns-edge-pointed-at");
    }

    #[test]
    fn a_wider_column_shows_more_of_a_branch() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let working_dir = dir.path().to_path_buf();
        app.dispatch(Command::CreateProject { name: "app".into(), working_dir, shell: None, host: None }).unwrap();
        let branch = "feature/a-branch-named-after-all-that-it-is-for";
        let repo = git::Repo {
            machine: Default::default(),
            worktree: dir.path().into(),
            git_dir: dir.path().join(".git"),
            common_dir: dir.path().join(".git"),
        };
        let status = git::Status { repo, head: Some(Head::Branch(branch.into())) };
        let place = app.tab_place(app.core.state().active_tab().unwrap());
        app.git.insert(place, Some(status));
        // (The bar over the terminals has it too, but cut.)
        assert!(!shows(&app, branch));
        app.prefs.sessions_width = 400.0;
        assert!(shows(&app, branch));
    }

    /// The app with a session in a repository, "Session 1", and one in a
    /// worktree of it, "feature", which is on screen. `None` without git.
    fn sessions(dir: &Path) -> Option<(Window, [TabId; 2], PathBuf)> {
        let (app, feature, worktree) = app_with_worktree(dir)?;
        let main = app.core.state().tabs.iter().find(|t| t.id != feature).unwrap().id;
        Some((Window::new(app), [main, feature], worktree))
    }

    /// Where the buttons of the `row`th session are, from the right.
    fn buttons(w: &mut Window, row: usize) -> [iced::Point; 4] {
        let line = w.places("1 terminal")[row];
        let right = w.app.prefs.projects_width + DIVIDER + w.app.prefs.sessions_width;
        let right = right - COLUMN_PADDING - ITEM_PADDING.right;
        [0.5, 1.5, 2.5, 3.5].map(|i| iced::Point::new(right - i * ICON_BUTTON_WIDTH, line.center_y()))
    }

    #[test]
    fn a_session_s_buttons_act_on_it_and_leave_the_one_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut w, [main, feature], worktree)) = sessions(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let on_screen = |w: &Window| w.app.active_tab_id();
        assert_eq!(on_screen(&w), Some(feature));
        let pointer = iced::mouse::Interaction::Pointer;

        // In the main checkout there is no worktree to remove.
        let [delete, rename, new_worktree, none] = buttons(&mut w, 0);
        w.moves(none.x, none.y);
        assert_ne!(w.looks(), pointer);

        let messages = w.clicks(delete.x, delete.y);
        assert!(matches!(messages[..], [Message::AskDeleteTab(t)] if t == main), "{messages:?}");
        assert!(matches!(w.app.dialog, Some(Dialog::ConfirmDeleteTab(t)) if t == main), "it asks");
        let _ = w.app.update(Message::DialogCancel);

        let messages = w.clicks(new_worktree.x, new_worktree.y);
        assert!(matches!(messages[..], [Message::Worktree(WorktreeMsg::Open(t))] if t == main), "{messages:?}");
        let root = dir.path().join("app");
        assert!(matches!(&w.app.dialog, Some(Dialog::Worktree(f)) if f.tab == main && f.from == root));
        let _ = w.app.update(Message::DialogCancel);

        let messages = w.clicks(rename.x, rename.y);
        assert!(matches!(messages[..], [Message::StartRename(RenameTarget::Tab(t))] if t == main), "{messages:?}");
        assert_eq!(on_screen(&w), Some(feature));
        // Renamed, it has a box, and no buttons.
        w.moves(delete.x, delete.y);
        assert_ne!(w.looks(), pointer);
        let _ = w.app.update(Message::RenameCancel);

        // One in a worktree, not on screen either.
        let _ = w.app.update(Message::SelectTab(main));
        let [_, remove, rename, new_worktree] = buttons(&mut w, 1);
        for button in [rename, new_worktree] {
            w.moves(button.x, button.y);
            assert_eq!(w.looks(), pointer);
        }
        let messages = w.clicks(remove.x, remove.y);
        assert!(matches!(messages[..], [Message::RemoveWorktree(RemoveMsg::Quick(t))] if t == feature), "{messages:?}");
        assert_eq!(w.app.looking_over, [worktree]);
        // Clicked again meanwhile, nothing happens: not to the session either.
        assert!(w.clicks(remove.x, remove.y).is_empty());
        assert!(w.clicks(remove.x, remove.y).is_empty());
        assert_eq!(on_screen(&w), Some(main));
        assert!(w.app.rename.is_none());

        // Beside them, it is selected as ever.
        let name = w.places("feature")[0];
        w.clicks(name.x, name.center_y());
        assert_eq!(on_screen(&w), Some(feature));

        // Deleted once that is confirmed, it leaves the one on screen there.
        w.clicks(delete.x, delete.y);
        let _ = w.app.update(Message::DialogSubmit);
        assert!(w.app.core.state().tab(main).is_none());
        assert_eq!(on_screen(&w), Some(feature));
    }

    /// Pictures of them, beside long names and the counts of what is not
    /// committed and not merged.
    #[test]
    fn a_session_s_buttons_leave_the_rest_of_it_to_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut w, [main, feature], worktree)) = sessions(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let _ = w.app.update(Message::ClosePanel);
        stand(&mut w.app, &worktree, 12, 3);
        for (tab, title) in [(main, "Look into the flaky upload test"), (feature, "Uploads go on where they stopped")] {
            w.app.dispatch(Command::RenameTab { tab, title: title.into() }).unwrap();
        }
        for (width, narrow) in [("default", None), ("narrowest", Some(0.0))] {
            if let Some(narrow) = narrow {
                (w.app.prefs.projects_width, w.app.prefs.sessions_width) = (narrow, narrow);
            }
            for (row, session) in ["other", "worktree"].into_iter().enumerate() {
                let line = w.places("1 terminal")[row];
                let at = iced::Point::new(line.x + 4.0, line.center_y());
                shot_at(&w.app, at, &format!("buttons-{width}-{session}"));
            }
            let _ = w.app.update(Message::SelectTab(main));
            let line = w.places("1 terminal")[1];
            let at = iced::Point::new(line.x + 4.0, line.center_y());
            shot_at(&w.app, at, &format!("buttons-{width}-worktree-not-on-screen"));
            shot(&w.app, &format!("buttons-{width}-not-pointed-at"));
            let _ = w.app.update(Message::SelectTab(feature));
        }
    }

    #[test]
    fn a_session_outside_a_repository_makes_no_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let working_dir = dir.path().to_path_buf();
        app.dispatch(Command::CreateProject { name: "app".into(), working_dir, shell: None, host: None }).unwrap();
        let mut w = Window::new(app);
        let looks = buttons(&mut w, 0).map(|at| {
            w.moves(at.x, at.y);
            w.looks() == iced::mouse::Interaction::Pointer
        });
        assert_eq!(looks, [true, true, false, false], "to delete and to rename it");
    }

    #[test]
    fn a_session_shows_its_buttons_only_while_pointed_at() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut w, [main, _], _)) = sessions(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        w.size = Size::new(900.0, 400.0);
        w.app.prefs.panel_open = false;
        // Whether something is drawn where the buttons of each session are.
        let shown = |w: &mut Window| {
            [0, 1].map(|row| {
                let [last, .., first] = buttons(w, row);
                let picture = w.picture();
                let mut pixels = (first.x as u32..last.x as u32 + 8)
                    .flat_map(|x| (last.y as u32 - 6..last.y as u32 + 6).map(move |y| (x, y)))
                    .map(|(x, y)| *picture.get_pixel(x, y));
                let fill = pixels.next().unwrap();
                pixels.any(|p| p != fill)
            })
        };
        let lines = |w: &mut Window| ["1 terminal", "Session 1", "feature"].map(|text| w.places(text));
        let still = lines(&mut w);
        assert_eq!(shown(&mut w), [false, false], "nor those of the one on screen");
        for row in [0, 1] {
            // Anywhere over it.
            let line = w.places("1 terminal")[row];
            w.moves(line.x + 2.0, line.y - 20.0);
            assert_eq!(shown(&mut w), [row == 0, row == 1]);
            assert_eq!(lines(&mut w), still, "nothing moves for them");
        }

        // Not while a session is dragged, over whichever it is.
        let [above, below] = w.places("1 terminal")[..] else { unreachable!() };
        w.moves(above.x + 2.0, above.center_y());
        w.happens(&[PRESS]);
        for y in [above.center_y() + 12.0, below.center_y()] {
            w.moves(above.x + 2.0, y);
            assert_eq!(w.looks(), iced::mouse::Interaction::Grabbing);
            assert_eq!(shown(&mut w), [false, false], "at {y}");
        }
        w.happens(&[Event::Window(iced::window::Event::Unfocused), RELEASE]);

        // Nor while a task is.
        let project = w.app.core.state().tab(main).unwrap().project;
        let task = w.app.dispatch(Command::CreateTask { project, tab: None, title: "x".into() });
        let Some(termroost_core::Outcome::Task(task)) = task else { panic!("{task:?}") };
        w.moves(above.x + 2.0, above.center_y());
        assert_eq!(shown(&mut w), [true, false]);
        let _ = w.app.update(Message::TaskGrab(task));
        assert_eq!(shown(&mut w), [false, false]);
        let _ = w.app.update(Message::TaskDragEnd);
        assert_eq!(shown(&mut w), [true, false]);
    }

    #[test]
    fn a_branch_is_cut_at_its_end_to_what_fits() {
        let to = |max| cut_end("bugfix/größe", |s| s.chars().count() <= max);
        assert_eq!(to(12), "bugfix/größe");
        assert_eq!(to(11), "bugfix/grö…");
        assert_eq!(to(2), "b…");
        assert_eq!((to(1), to(0)), ("…".to_owned(), "…".to_owned()), "there is always something to show");
    }

    #[test]
    fn a_folder_is_shortened_to_what_fits() {
        let host = Some("someonehere@10.0.0.20");
        let path = "~/Software/warehousescannermobile";
        let to = |host, path, max| shorten(host, path, |s| s.chars().count() <= max);
        assert_eq!(to(host, path, 60), "someonehere@10.0.0.20:~/Software/warehousescannermobile");
        // The first folders go, then the user, then what's in the middle.
        assert_eq!(to(host, path, 50), "someonehere@10.0.0.20:…/warehousescannermobile");
        assert_eq!(to(host, path, 40), "10.0.0.20:…/warehousescannermobile");
        assert_eq!(to(host, path, 26), "10.0.0.20:…/warehou…mobile");
        assert_eq!(to(None, path, 24), "…/warehousescannermobile");
        assert_eq!(to(None, path, 14), "…/wareho…obile");
        assert_eq!(to(None, r"D:\projects\TermRoost\crates", 20), "…/TermRoost/crates");
        let long = Some("me@ec2-203-0-113-7.compute-1.example.com");
        assert_eq!(to(long, "/srv/app", 26), "ec2-203-0-…ample.com:…/app");
        // There is always something left to show.
        assert_eq!(to(None, "/", 0), "/");
        assert_eq!(to(None, "~", 0), "~");
        assert_eq!(to(host, "~", 12), "10.0.0.20:~");
        assert_eq!(to(host, "/", 12), "10.0.0.20:/");
        for max in 0..70 {
            for (host, path) in [(host, path), (None, path), (long, "/srv/app"), (None, "/srv")] {
                let label = to(host, path, max);
                assert!(label.chars().count() <= max.max(19), "{max}: {label}");
            }
        }
    }

    #[test]
    fn search_matches_each_word_in_the_name_or_folder() {
        let worktree = dir(&["projects", "TermRoost-feature-search"]);
        let m = |query| matches_search("TerminalRooster", None, &worktree, query);
        assert!(m(""), "no search: every project");
        assert!(m("   "));
        assert!(m("rooster"), "in the name, any case");
        assert!(m("FEATURE"), "in the folder");
        assert!(m("search rooster"), "each word on its own, in any order");
        assert!(!m("rooster blog"), "every word has to match");
        assert!(!m("projects"), "the folders above the project's own don't count");
        assert!(!m("roosterterm"));
    }

    #[test]
    fn search_copes_with_folders_without_a_name() {
        assert!(matches_search("Root", None, Path::new("/"), "root"));
        assert!(!matches_search("Root", None, Path::new("/"), "home"));
    }

    #[test]
    fn search_finds_a_group_by_its_name() {
        let api = dir(&["work", "api"]);
        assert!(matches_search("api", Some("Client work"), &api, "client"), "every project of the group");
        assert!(matches_search("api", Some("Client work"), &api, "client api"), "each word anywhere");
        assert!(!matches_search("api", Some("Client work"), &api, "client web"));
        assert!(!matches_search("api", None, &api, "client"));
    }
}
