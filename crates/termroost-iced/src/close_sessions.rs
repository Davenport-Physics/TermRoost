//! Closing every session of a project at once, after asking. The project
//! stays, with its tasks and notes.

use iced::Task;
use iced::widget::column;
use termroost_core::{Command, ProjectId, TabId};

use crate::app::{App, Dialog, Message, RunningTerminal};
use crate::dialogs::{DialogParts, para, running_list, unsaved_note};

impl App {
    /// Asks before closing the sessions of `project`, if it has any.
    pub(crate) fn ask_close_sessions(&mut self, project: ProjectId) -> Task<Message> {
        if self.core.state().tabs_of(project).next().is_none() {
            return Task::none();
        }
        self.rename = None;
        let running = self.running_in(&[project]);
        self.dialog = Some(Dialog::CloseSessions { project, running });
        Task::none()
    }

    /// Closes the sessions of `project` without asking.
    pub(crate) fn close_sessions(&mut self, project: ProjectId) -> Task<Message> {
        let tabs: Vec<TabId> = self.core.state().tabs_of(project).map(|t| t.id).collect();
        if self.dispatch(Command::DeleteAllTabs(project)).is_some() {
            tracing::info!(%project, sessions = tabs.len(), "closed all sessions of a project");
            self.let_go_of_sessions(&tabs);
        }
        self.after_select()
    }

    /// Asks before closing all sessions: what it ends, and what stays.
    pub(crate) fn view_close_sessions<'a>(
        &'a self,
        project: ProjectId,
        running: &'a [RunningTerminal],
    ) -> DialogParts<'a> {
        let s = self.core.state();
        let name = s.project(project).map_or("project", |p| p.name.as_str());
        let sessions = s.tabs_of(project).count();
        let terms: usize = s.tabs_of(project).map(|t| t.layout.panes().len()).sum();
        let title = match sessions {
            1 => format!("Close the session of “{name}”?"),
            n => format!("Close all {n} sessions of “{name}”?"),
        };
        let mut col = column![para(format!(
            "This closes {terms} terminal(s) and deletes their saved scrollback. The project stays, with its tasks \
             and notes. This cannot be undone.{}",
            unsaved_note(self.unsaved_of(&[project]))
        ))]
        .spacing(14);
        if !running.is_empty() {
            col = col
                .push(para(match running.len() {
                    1 => "A terminal is still running a program. Closing stops it.".to_owned(),
                    n => format!("{n} terminals are still running programs. Closing stops them."),
                }))
                .push(running_list(running));
        }
        DialogParts::new(title, col).confirm(if sessions == 1 { "Close session" } else { "Close all" }, true)
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::{Config, Core, Outcome};

    use super::*;
    use crate::theme;

    /// An app with projects "p" and "q", "p" on screen with three sessions.
    fn app_in(dir: &std::path::Path) -> (App, ProjectId, ProjectId) {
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
        let mut project = |name: &str| {
            let created =
                Command::CreateProject { name: name.into(), working_dir: dir.into(), shell: None, host: None };
            let Ok(Outcome::Project(p)) = core.dispatch(created) else { panic!("no project") };
            p
        };
        let (q, p) = (project("q"), project("p"));
        for _ in 0..2 {
            core.dispatch(Command::CreateTab { project: p, title: None, working_dir: None }).unwrap();
        }
        (App::new(core, None).0, p, q)
    }

    fn sessions(app: &App, project: ProjectId) -> usize {
        app.core.state().tabs_of(project).count()
    }

    /// Clicks what says `label`, and lets the app handle what that sends.
    fn click(app: &mut App, label: &str) {
        let settings = iced::Settings {
            default_font: theme::UI,
            default_text_size: theme::TEXT.into(),
            fonts: theme::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect(),
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, iced::Size::new(1200.0, 700.0), app.view());
        ui.click(label).unwrap_or_else(|e| panic!("{label}: {e}"));
        for message in ui.into_messages().collect::<Vec<_>>() {
            let _ = app.update(message);
        }
    }

    #[test]
    fn the_button_asks_then_closes_them_all() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, p, q) = app_in(dir.path());
        let _ = app.update(Message::SelectProject(p));
        let task = Command::CreateTask { project: p, title: "t".into(), tab: app.active_tab_id() };
        let Some(Outcome::Task(task)) = app.dispatch(task) else { panic!() };
        let closing = |app: &App| matches!(app.dialog, Some(Dialog::CloseSessions { project, .. }) if project == p);

        click(&mut app, "Close all");
        assert!(closing(&app), "it asks first");
        click(&mut app, "Cancel");
        assert!(app.dialog.is_none());
        assert_eq!(sessions(&app, p), 3, "nothing closed");

        let _ = app.update(Message::AskCloseSessions(p));
        let _ = app.update(Message::Enter);
        assert!(app.dialog.is_none());
        assert_eq!((sessions(&app, p), sessions(&app, q)), (0, 1), "only this project's");
        let s = app.core.state();
        assert_eq!(s.selected_project, Some(p), "the project stays, and on screen");
        assert_eq!(s.task(task).unwrap().tab, None, "its task too, linked to no session");
        assert!(app.grids.keys().all(|t| s.tab(*t).is_some()), "no layout is kept for them");

        // Nothing left to close, and a new session can be made.
        let _ = app.update(Message::AskCloseSessions(p));
        assert!(app.dialog.is_none());
        click(&mut app, "New session");
        assert_eq!(sessions(&app, p), 1);
    }

    #[test]
    fn the_question_goes_with_the_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, p, _) = app_in(dir.path());
        let _ = app.update(Message::AskCloseSessions(p));
        // As when agents close them meanwhile.
        let tabs: Vec<TabId> = app.core.state().tabs_of(p).map(|t| t.id).collect();
        for tab in tabs {
            assert!(app.dialog.is_some());
            app.dispatch(Command::DeleteTab(tab)).unwrap();
            let _ = app.update(Message::Tick);
        }
        assert!(app.dialog.is_none());
    }
}
