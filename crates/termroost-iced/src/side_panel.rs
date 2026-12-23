//! The right panel: the project's tasks, the git log of the session on
//! screen, the files of the session's folder, the notes, the usages an
//! editor listed, or the commands to run.

use iced::widget::{column, container, row, space};
use iced::{Alignment, Element, Length};
use serde::{Deserialize, Serialize};

use crate::app::{App, Message};
use crate::icons::Icon;
use crate::keymap::Action;
use crate::theme;
use crate::ui::{self, icon_button};

/// How wide the right panel is.
pub const PANEL_WIDTH: f32 = 300.0;

/// Which tab the right panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SideTab {
    // Stored as "Tasks" and "Git", as before the Files tab came; a build of
    // the Files tab alone stored lowercase names.
    #[default]
    #[serde(alias = "tasks")]
    Tasks,
    Git,
    #[serde(alias = "files")]
    Files,
    Notes,
    // Stored as "Tasks": a build from before this tab reads none of the
    // preferences when it finds a tab it doesn't know. Nothing is listed
    // after a restart anyway.
    #[serde(rename(serialize = "Tasks"))]
    Usages,
    // Stored as "Tasks" too, for the same reason; `Prefs::side_run` says it
    // was this one.
    #[serde(rename(serialize = "Tasks"))]
    Run,
}

impl SideTab {
    pub const ALL: [SideTab; 6] =
        [SideTab::Tasks, SideTab::Git, SideTab::Files, SideTab::Run, SideTab::Notes, SideTab::Usages];

    pub fn label(self) -> &'static str {
        match self {
            SideTab::Tasks => "Tasks",
            SideTab::Git => "Git",
            SideTab::Files => "Files",
            SideTab::Notes => "Notes",
            SideTab::Usages => "Usages",
            SideTab::Run => "Run",
        }
    }

    /// The shortcut that shows or hides the panel on this tab, if it has one.
    pub fn action(self) -> Option<Action> {
        match self {
            SideTab::Tasks => Some(Action::ToggleTasks),
            SideTab::Git | SideTab::Usages => None,
            SideTab::Run => Some(Action::ToggleRun),
            SideTab::Files => Some(Action::ToggleFiles),
            SideTab::Notes => Some(Action::ToggleNotes),
        }
    }
}

impl App {
    /// Whether the panel has `tab`: the Git tab needs a session in a
    /// repository, the Usages tab usages showing in the panel.
    pub(crate) fn has_side_tab(&self, tab: SideTab) -> bool {
        match tab {
            SideTab::Git => self.in_repo(),
            SideTab::Usages => self.usages_in_panel(),
            SideTab::Tasks | SideTab::Files | SideTab::Notes | SideTab::Run => true,
        }
    }

    /// The tab on screen: the tasks, when the panel doesn't have the one
    /// last shown.
    pub(crate) fn shown_side_tab(&self) -> SideTab {
        Some(self.prefs.side_tab).filter(|tab| self.has_side_tab(*tab)).unwrap_or(SideTab::Tasks)
    }

    pub(crate) fn view_side_panel(&self) -> Element<'_, Message> {
        let current = self.shown_side_tab();
        let tabs = SideTab::ALL
            .into_iter()
            .filter(|tab| self.has_side_tab(*tab))
            .map(|tab| (tab.label().to_owned(), tab == current, Message::ShowPanel(tab)));
        let hide = match current.action() {
            Some(action) => self.keymap.tip("Hide panel", action),
            None => "Hide panel".to_owned(),
        };
        let header =
            row![ui::segmented(tabs), space::horizontal(), icon_button(Icon::Close, Message::ClosePanel, hide)]
                .align_y(Alignment::Center);

        let body = match current {
            SideTab::Tasks => self.view_tasks(),
            SideTab::Git => self.view_git_log(),
            SideTab::Files => self.view_files(),
            SideTab::Notes => self.view_notes(),
            SideTab::Usages => self.view_usages(),
            SideTab::Run => self.view_runs(),
        };
        container(column![header, body].spacing(12).padding([10, 12]))
            .width(PANEL_WIDTH)
            .height(Length::Fill)
            .style(theme::side_column)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::SideTab;

    #[test]
    fn stored_tabs_still_read() {
        // A tab that doesn't read would reset every preference to its default.
        for (stored, tab) in [
            ("\"Tasks\"", SideTab::Tasks),
            ("\"Git\"", SideTab::Git),
            ("\"Files\"", SideTab::Files),
            ("\"Notes\"", SideTab::Notes),
            ("\"tasks\"", SideTab::Tasks),
            ("\"files\"", SideTab::Files),
        ] {
            assert_eq!(serde_json::from_str::<SideTab>(stored).unwrap(), tab, "{stored}");
        }
    }

    #[test]
    fn earlier_builds_read_what_is_stored() {
        // They know these four; the Usages tab, which came later, is stored
        // as one of them.
        let known = ["\"Tasks\"", "\"Git\"", "\"Files\"", "\"Notes\""];
        for tab in SideTab::ALL {
            let stored = serde_json::to_string(&tab).unwrap();
            assert!(known.contains(&stored.as_str()), "{tab:?} is stored as {stored}");
        }
    }
}
