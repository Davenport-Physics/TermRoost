//! The terminal area: header plus the split pane grid of the visible tab.

use iced::widget::{center, column, container, pane_grid, pick_list, responsive, row, space, stack, text, tooltip};
use iced::{Alignment, Element, Length, Padding};
use termroost_core::{AgentKind, Axis, PaneId, Tab};

use crate::agent_icon::{agent_icon, terminal_icon};
use crate::app::{App, Message};
use crate::branches::BranchesMsg;
use crate::dictation::DictationMsg;
use crate::icons::Icon;
use crate::keymap::Action;
use crate::leave_room::leave_room;
use crate::notify::Category;
use crate::recent::RecentMsg;
use crate::reveal;
use crate::side_panel::SideTab;
use crate::sidebar::{branch_label, muted_text, place_label, place_path};
use crate::terminal_view::TerminalView;
use crate::theme::{self, SEMIBOLD, Tone};
use crate::ui::{self, ICON_BUTTON_WIDTH, icon_button, tip};
use crate::worktree::WorktreeMsg;

/// Space between the buttons of a terminal's title bar.
const CONTROL_SPACING: f32 = 2.0;
/// Width of the four buttons narrow terminals get, which the title leaves room for.
const COMPACT_CONTROLS_WIDTH: f32 = 4.0 * ICON_BUTTON_WIDTH + 3.0 * CONTROL_SPACING;
/// Space between a terminal's title and its buttons.
const TITLE_GAP: f32 = 8.0;
/// Space between a session's folder and the button that copies it.
const PLACE_SPACING: f32 = 2.0;
/// Height of the bar over the terminals.
const HEADER_HEIGHT: f32 = 40.0;

/// A message in the middle of the terminal area, with what to do about it.
fn empty_state<'a>(title: String, about: &'a str, action: &'a str, msg: Message) -> Element<'a, Message> {
    center(
        column![
            terminal_icon(48.0),
            column![text(title).size(theme::TEXT_PAGE).font(SEMIBOLD), text(about).size(theme::TEXT).style(ui::muted)]
                .spacing(4)
                .align_x(Alignment::Center),
            ui::primary(action).on_press(msg),
        ]
        .spacing(18)
        .align_x(Alignment::Center),
    )
    .into()
}

impl App {
    pub(crate) fn view_main(&self) -> Element<'_, Message> {
        let s = self.core.state();
        let Some(project) = s.selected_project.and_then(|p| s.project(p)) else {
            return empty_state(
                crate::DISPLAY_NAME.to_owned(),
                "Projects keep their terminals, splits and tasks, even across restarts and crashes.",
                "New project",
                Message::NewProject,
            );
        };
        let Some(tab) = s.active_tab() else {
            return empty_state(
                format!("{} has no sessions", project.name),
                "A session is a set of terminals, split side by side, that comes back after a restart.",
                "New session",
                Message::NewTab,
            );
        };

        let open: usize = s.tasks_of(project.id).filter(|t| !t.done).count();
        let git = self.git_of(tab);
        // While the right panel is hidden, buttons bring it back on any of its
        // tabs (Git only for a session in a repository).
        let panel_buttons: Element<'_, Message> = if self.prefs.panel_open {
            space::horizontal().width(0).into()
        } else {
            let mut choices = vec![(format!("Tasks ({open})"), false, Message::ShowPanel(SideTab::Tasks))];
            if git.is_some() {
                choices.push(("Git".into(), false, Message::ShowPanel(SideTab::Git)));
            }
            choices.push(("Files".into(), false, Message::ShowPanel(SideTab::Files)));
            choices.push(("Run".into(), false, Message::ShowPanel(SideTab::Run)));
            choices.push(("Notes".into(), false, Message::ShowPanel(SideTab::Notes)));
            if self.usages_in_panel() {
                choices.push(("Usages".into(), false, Message::ShowPanel(SideTab::Usages)));
            }
            ui::segmented(choices)
        };
        let mut header = row![text(&tab.title).size(14).font(SEMIBOLD)];
        if let Some(head) = git.and_then(|g| g.head.as_ref()) {
            header = header.push(branch_label(head, 12.0, 40));
        }
        let dir = s.tab_working_dir(tab);
        let machine = self.core.tab_machine(tab.id);
        if let Some(badge) = self.gone_badge(tab) {
            header = header.push(badge);
        }
        // The folder takes the room the rest leaves, and is cut to it.
        let (label, full) = (place_label(&machine, &dir), place_path(&machine, &dir));
        let place = responsive(move |room| {
            let label = muted_text(label(room.width - PLACE_SPACING - ICON_BUTTON_WIDTH));
            let copy = icon_button(Icon::Copy, Message::CopyText(full.clone()), "Copy path");
            row![label.wrapping(text::Wrapping::None), copy].spacing(PLACE_SPACING).align_y(Alignment::Center).into()
        });
        header = header.push(place.height(ICON_BUTTON_WIDTH));
        // Always something here, so what follows keeps its place in the row
        // as the meter comes and goes.
        header = header.push(self.view_meter(&machine).unwrap_or_else(|| space::horizontal().width(0).into()));
        if git.is_some() {
            header = header.push(tip(
                ui::small("Branches", theme::button_tonal).on_press(Message::Branches(BranchesMsg::Open)),
                "See which branches are merged, and delete them",
                tooltip::Position::Bottom,
            ));
            header = header.push(tip(
                ui::small("Worktrees", theme::button_tonal).on_press(Message::Worktree(WorktreeMsg::Open(tab.id))),
                "Switch this session to another git worktree, or make a new one",
                tooltip::Position::Bottom,
            ));
        }
        let header = container(header.push(panel_buttons).spacing(10).align_y(Alignment::Center))
            .padding([0, 12])
            .height(HEADER_HEIGHT)
            .center_y(HEADER_HEIGHT);

        // The terminals reach the edges of their area; an open file keeps a margin.
        let (body, margin): (Element<'_, Message>, f32) = match (self.shown_doc(), self.grids.get(&tab.id)) {
            (Some(doc), _) => (self.view_doc(doc), 6.0),
            (None, Some(grid)) => (
                pane_grid(grid, move |_, pane, _| self.pane_content(*pane, tab))
                    .spacing(4)
                    .on_click(Message::PaneClicked)
                    .on_drag(Message::PaneDragged)
                    .on_resize(8, Message::PaneResized)
                    .style(theme::pane_grid_style)
                    .into(),
                0.0,
            ),
            (None, None) => (center(text("…")).into(), 0.0),
        };
        // An empty column still takes up its padding, which would leave a gap
        // over the terminals, so it only has padding around a banner: 8 px,
        // under it too, counting the body's margin.
        let pad = if self.error.is_some() || self.notice.is_some() { 8.0 } else { 0.0 };
        let bottom = (pad - margin).max(0.0);
        let mut banners = column![].spacing(6).padding(Padding { top: pad, right: pad, bottom, left: pad });
        let messages =
            [(&self.error, Message::DismissError, Tone::Danger), (&self.notice, Message::DismissNotice, Tone::Accent)];
        for (message, dismiss, tone) in messages {
            if let Some(message) = message {
                let line = row![
                    text(message).size(theme::TEXT).width(Length::Fill),
                    icon_button(Icon::Close, dismiss, "Dismiss")
                ]
                .spacing(8)
                .align_y(Alignment::Center);
                banners = banners.push(ui::note(tone, line));
            }
        }
        // Each part keeps its place in the column whether it shows anything or
        // not: widgets are matched to their state by position, so a banner
        // coming and going would otherwise reset the editor and the terminals.
        column![
            header,
            ui::divider(),
            self.view_file_strip(),
            banners,
            container(body).padding(margin).height(Length::Fill)
        ]
        .into()
    }

    fn pane_content<'a>(&'a self, pane: PaneId, tab: &'a Tab) -> pane_grid::Content<'a, Message> {
        let s = self.core.state();
        let active = tab.focused_pane == Some(pane);
        let handle = self.core.terminal(pane);

        let keeps_running = s.pane(pane).is_some_and(|p| p.keep_running);
        let elsewhere = handle.as_ref().is_some_and(|h| h.is_shown_elsewhere());
        // It shows what sub-agents do: a shell starts below, and leaves that.
        let follows = handle.as_ref().is_some_and(|h| h.following().is_some());
        let body: Element<'_, Message> = match handle.clone() {
            Some(_) if elsewhere => center(
                column![
                    text("In its own window").style(ui::muted),
                    ui::small("Bring back", theme::button_secondary).on_press(Message::BringBack(pane)),
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .into(),
            Some(h) => TerminalView::new(
                h,
                self.keymap.clone(),
                self.keyboard_focus.clone(),
                active && self.terminals_take_keys(),
                self.prefs.font_size,
                Message::FocusPane(pane),
                if follows { Message::Split(pane, Axis::Horizontal) } else { Message::RestartPane(pane) },
            )
            .on_typed(self.last_typed.clone(), Message::Recent(RecentMsg::Typed(pane)))
            .runs_command(s.pane(pane).is_some_and(|p| p.run.is_some()))
            .into(),
            None => center(text("Starting…").style(ui::muted)).into(),
        };

        let title = handle.as_ref().and_then(|h| h.title()).unwrap_or_else(|| "Terminal".to_owned());
        let agent = s.pane(pane).and_then(|p| p.agent.as_ref()).map(|a| {
            let label = match &a.session_id {
                Some(id) => format!("{} · {}", a.kind.label(), &id[..id.len().min(8)]),
                None => format!("{} · new session", a.kind.label()),
            };
            (a.kind, label)
        });
        // Nothing wraps; when space runs out the last item is cut off first, so
        // they go in order of importance. The gap on the right keeps the title
        // off the buttons.
        let mut title_row = row![].spacing(8).align_y(Alignment::Center).padding(Padding::ZERO.right(TITLE_GAP));
        // An alert the user hasn't seen. It goes away when the user focuses this terminal.
        let notice = self.notices.get(&pane).and_then(|n| n.first());
        if let Some(n) = notice {
            let label = match &n.detail {
                Some(d) if n.category == Category::Error => format!("{} {} · {d}", n.glyph(), n.headline),
                _ => format!("{} {}", n.glyph(), n.headline),
            };
            title_row = title_row.push(
                container(text(label).size(11).wrapping(text::Wrapping::None))
                    .padding([1, 7])
                    .style(theme::badge(theme::notice_tone(n.category)))
                    .clip(true),
            );
        }
        if let Some((kind, label)) = agent {
            let icon = agent_icon(kind, 12.0, theme::ink);
            // The label is cut inside the badge's padding, so a short badge keeps its rounded end.
            let label = container(text(label).size(11).wrapping(text::Wrapping::None)).clip(true);
            let badge = row![icon, label].spacing(4).align_y(Alignment::Center);
            title_row = title_row.push(container(badge).padding([1, 7]).style(theme::badge(Tone::Neutral)).clip(true));
        }
        // A command's reloading, as it goes.
        if let Some(state) = self.run_state(pane)
            && matches!(state, crate::runs::RunState::Reloading | crate::runs::RunState::ReloadFailed)
        {
            title_row = title_row.push(ui::badge(state.label(), state.tone()));
        }
        if keeps_running {
            let mark = text("∞").size(13).style(ui::muted);
            title_row =
                title_row.push(tip(mark, "Keeps running when Terminal Rooster quits", tooltip::Position::Bottom));
        }
        title_row = title_row.push(container(text(title).size(12).wrapping(text::Wrapping::None)).clip(true));

        let k = &self.keymap;
        let remote = self.core.tab_machine(tab.id).host().is_some();
        // This computer's file manager can't show another one's folders, and
        // where a terminal goes while it shows in another window isn't known here.
        let folder = s.pane_dir(pane).filter(|_| !remote && !elsewhere);
        let settings = |about| icon_button(Icon::Settings, Message::PaneSettings(pane), about);
        let split_and_close = || {
            [
                icon_button(
                    Icon::SplitRight,
                    Message::Split(pane, Axis::Vertical),
                    k.tip("Split right", Action::SplitRight),
                ),
                icon_button(
                    Icon::SplitDown,
                    Message::Split(pane, Axis::Horizontal),
                    k.tip("Split down", Action::SplitDown),
                ),
                icon_button(Icon::Close, Message::ClosePane(pane), k.tip("Close terminal", Action::CloseTerminal)),
            ]
        };
        let full = || {
            let pop_out = (keeps_running && !elsewhere && !remote && crate::host_exe::WINDOWS_OF_THEIR_OWN)
                .then(|| icon_button(Icon::Open, Message::OpenInWindow(pane), "Open in its own window"));
            let folder = folder.as_ref().map(|dir| {
                let label = format!("{}\n{}", reveal::label(true), dir.display());
                icon_button(Icon::Folder, Message::OpenFolder(dir.clone()), label)
            });
            // A terminal that runs a command stops it or runs it again instead.
            // One that shows sub-agents does neither.
            let first: Option<Element<'_, Message>> = match self.run_control(pane) {
                Some(control) => Some(control),
                None if follows => None,
                None => Some(
                    pick_list(&AgentKind::ALL[..], None::<AgentKind>, move |k| Message::StartAgent(pane, k))
                        .placeholder("Start agent")
                        .text_size(12)
                        .padding([2, 8])
                        .style(theme::dropdown)
                        .menu_style(theme::dropdown_menu)
                        .into(),
                ),
            };
            row![]
                .push(first)
                .push(pop_out)
                .push(folder)
                .push(icon_button(
                    Icon::Mic,
                    Message::Dictation(DictationMsg::Toggle(pane)),
                    k.tip("Dictate", Action::Dictate),
                ))
                .push(settings("Terminal settings & resume command"))
                .extend(split_and_close())
                .spacing(CONTROL_SPACING)
                .align_y(Alignment::Center)
        };
        // Narrow panes get only the essentials. Keep `COMPACT_CONTROLS_WIDTH` in step.
        let compact = row![settings("Terminal settings, agents & resume command")]
            .extend(split_and_close())
            .spacing(CONTROL_SPACING)
            .align_y(Alignment::Center);

        let title_bar = pane_grid::TitleBar::new(leave_room(title_row, full(), COMPACT_CONTROLS_WIDTH))
            .controls(pane_grid::Controls::dynamic(full(), compact))
            .always_show_controls()
            .padding(Padding { top: 3.0, right: 4.0, bottom: 3.0, left: 10.0 })
            .style(theme::title_bar(active));

        // The frame's fill shows behind the title bar; the terminal sits inside its edges.
        // The dictation layer is always there, so the terminal keeps its place in the tree.
        let body = container(stack![body, self.view_dictation(pane)])
            .padding(Padding { top: 0.0, right: 1.0, bottom: 1.0, left: 1.0 })
            .width(Length::Fill)
            .height(Length::Fill);
        pane_grid::Content::new(body).title_bar(title_bar).style(theme::pane_frame(active))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use iced::{Point, Size};
    use termroost_core::Event;

    use super::*;
    use crate::notify::Notice;

    /// Windows from one too narrow for all of a terminal's buttons to a wide one.
    const WIDTHS: [f32; 5] = [200.0, 320.0, 420.0, 600.0, 1200.0];

    /// What a click on the terminal's button `from_right` places from its
    /// right edge sends, with the terminal alone in a window `width` wide.
    fn clicked(app: &App, width: f32, from_right: f32) -> Vec<Message> {
        let settings = iced::Settings {
            default_font: theme::UI,
            default_text_size: theme::TEXT.into(),
            fonts: theme::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect(),
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, Size::new(width, 400.0), app.view_main());
        let x = width - 4.0 - ICON_BUTTON_WIDTH / 2.0 - from_right * (ICON_BUTTON_WIDTH + CONTROL_SPACING);
        ui.point_at(Point::new(x, HEADER_HEIGHT + 3.0 + ICON_BUTTON_WIDTH / 2.0 + 1.0));
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().collect()
    }

    /// The folders a click on the folder button of the only terminal opens.
    fn opened(app: &App) -> Vec<PathBuf> {
        // Close, two splits, settings and dictation are to the right of it.
        let sent = clicked(app, 1200.0, 5.0).into_iter();
        sent.filter_map(|m| if let Message::OpenFolder(dir) = m { Some(dir) } else { None }).collect()
    }

    /// The title bar swaps its buttons for fewer when the title leaves them no
    /// room: a long title took the split buttons away from a wide terminal.
    #[test]
    fn a_terminal_can_be_split_whatever_its_title_and_width() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), dir.path());
        app.prefs.panel_open = false;
        let pane = app.core.state().active_tab().unwrap().focused_pane.unwrap();
        for long in [false, true] {
            if long {
                // In the title bar with the title, and here at once: a title
                // comes from the shell, some time after it starts.
                let headline = "UCRT64:/d/projects/windows/a-project-with-a-long-name ".repeat(4);
                let notice = Notice { category: Category::Error, headline, detail: None, at: Instant::now() };
                app.notices.entry(pane).or_default().add(notice);
            }
            for width in WIDTHS {
                let close = clicked(&app, width, 0.0);
                assert!(close.iter().any(|m| matches!(m, Message::ClosePane(p) if *p == pane)), "{width}: {close:?}");
                for (from_right, axis) in [(1.0, Axis::Horizontal), (2.0, Axis::Vertical)] {
                    let sent = clicked(&app, width, from_right);
                    let split = |m: &Message| matches!(m, Message::Split(p, a) if *p == pane && *a == axis);
                    assert!(sent.iter().any(split), "{axis:?} at {width}, long title: {long}: {sent:?}");
                }
                // All the buttons, where there is room for them and some title.
                if width > 400.0 {
                    let sent = clicked(&app, width, 4.0);
                    let dictates = |m: &Message| matches!(m, Message::Dictation(DictationMsg::Toggle(p)) if *p == pane);
                    assert!(sent.iter().any(dictates), "Dictate at {width}, long title: {long}: {sent:?}");
                }
            }
        }
    }

    #[test]
    fn the_folder_button_opens_the_folder_the_terminal_is_in() {
        let dir = tempfile::tempdir().unwrap();
        let (project, other) = (dir.path().join("project"), dir.path().join("other"));
        std::fs::create_dir(&project).unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), &project);
        let pane = app.core.state().active_tab().unwrap().focused_pane.unwrap();
        assert_eq!(opened(&app), [project.as_path()], "its shell hasn't said where it is");
        let _ = app.update(Message::Core(Event::CwdChanged { pane, dir: Some(other.clone()) }));
        assert_eq!(opened(&app), [other.as_path()]);
        let _ = app.update(Message::Core(Event::CwdChanged { pane, dir: None }));
        assert_eq!(opened(&app), [project.as_path()], "it went where this computer has no path for");
    }

    #[test]
    fn a_folder_that_could_not_be_opened_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), dir.path());
        let gone = reveal::reveal(Path::new("/no/such/folder"), true);
        let _ = app.update(Message::FolderOpened(gone));
        let error = app.error.as_deref().unwrap();
        assert!(error.contains("doesn't exist"), "{error}");
    }
}
