//! Archiving: a project, or a group's projects, leaves the list with all it
//! had, its terminals stopped, and comes back from the archive as it was.

use std::collections::HashSet;

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length, Padding, Task};
use termroost_core::{ArchivedProject, Command, NoteId, ProjectGroup, ProjectId, TabId};

use crate::app::{App, Dialog, Message, RunningTerminal};
use crate::dialogs::{DialogParts, para, running_list, unsaved_note};
use crate::git_panel::ago;
use crate::groups::Row;
use crate::icons::Icon;
use crate::sidebar::{muted_text, short_dir};
use crate::theme::{self, SEMIBOLD, Tone};
use crate::ui::{self, icon_button};

#[derive(Clone, Debug)]
pub enum ArchiveMsg {
    /// Archive a listed project, or a group's listed projects, asking first
    /// when that stops programs or closes files with unsaved changes.
    Archive(Row),
    /// Show what is archived.
    Open,
    /// Put an archived project, or a group's, back in the list.
    Restore(Row),
    /// Delete an archived project, or a group's, after asking.
    AskDelete(Row),
    /// The archived projects whose folders are gone, as the archive opened.
    Missing(HashSet<ProjectId>),
}

/// What the app keeps for listed projects besides the core's state.
pub(crate) struct Kept {
    tabs: Vec<TabId>,
    notes: Vec<NoteId>,
}

impl App {
    pub(crate) fn update_archive(&mut self, msg: ArchiveMsg) -> Task<Message> {
        match msg {
            ArchiveMsg::Archive(item) => {
                self.list_menu = None;
                // Archived instead of deleted.
                if matches!(self.dialog, Some(Dialog::ConfirmDeleteProject(_) | Dialog::ConfirmDeleteGroup(_))) {
                    self.dialog = None;
                }
                let projects = self.listed_of(item);
                let running = self.running_in(&projects);
                if running.is_empty() && self.unsaved_of(&projects) == 0 {
                    return self.archive_now(item);
                }
                self.rename = None;
                self.dialog = Some(Dialog::ConfirmArchive { item, running });
                Task::none()
            }
            ArchiveMsg::Open => {
                self.list_menu = None;
                self.rename = None;
                self.dialog = Some(Dialog::Archive { missing: HashSet::new() });
                self.look_for_missing()
            }
            ArchiveMsg::Missing(gone) => {
                if let Some(Dialog::Archive { missing }) = &mut self.dialog {
                    *missing = gone;
                }
                Task::none()
            }
            ArchiveMsg::Restore(item) => {
                let cmd = match item {
                    Row::Project(p) => Command::RestoreProject(p),
                    Row::Group(g) => Command::RestoreGroup(g),
                };
                if self.dispatch(cmd).is_some() {
                    // Their notes, to edit again.
                    self.notes.adopt(&self.core.state().notes);
                }
                let looked = self.reopen_archive();
                Task::batch([looked, self.after_select()])
            }
            ArchiveMsg::AskDelete(item) => {
                self.dialog = Some(Dialog::ConfirmDeleteArchived(item));
                Task::none()
            }
        }
    }

    /// Archives a listed project without asking.
    pub(crate) fn archive_now(&mut self, item: Row) -> Task<Message> {
        let projects = self.listed_of(item);
        // What the notes and layouts hold now is saved with them.
        self.flush_pending();
        let kept = self.kept_for(&projects);
        let cmd = match item {
            Row::Project(p) => Command::ArchiveProject(p),
            Row::Group(g) => Command::ArchiveGroup(g),
        };
        if self.dispatch(cmd).is_some() {
            self.let_go(kept);
        }
        self.after_select()
    }

    /// Deletes an archived project, then shows the archive again if
    /// anything is left in it.
    pub(crate) fn delete_archived(&mut self, item: Row) -> Task<Message> {
        let projects = self.archived_of(item);
        let cmd = match item {
            Row::Project(p) => Command::DeleteProject(p),
            Row::Group(group) => Command::DeleteGroup { group, archived: true },
        };
        if self.dispatch(cmd).is_some() {
            self.forget_prefs_of(&projects);
        }
        Task::batch([self.reopen_archive(), self.focus_active()])
    }

    /// Shows the archive while there is something in it.
    pub(crate) fn reopen_archive(&mut self) -> Task<Message> {
        let any = !self.core.state().archived.is_empty();
        self.dialog = any.then(|| Dialog::Archive { missing: HashSet::new() });
        if any { self.look_for_missing() } else { Task::none() }
    }

    /// Looks, on a thread, for the archived projects whose folders are gone,
    /// which can't be restored.
    fn look_for_missing(&self) -> Task<Message> {
        let archived = self.core.state().archived.iter().map(|a| &a.project);
        // A folder on another computer isn't looked for: it shows as gone once restored.
        let folders: Vec<(ProjectId, std::path::PathBuf)> =
            archived.filter(|p| p.host.is_none()).map(|p| (p.id, p.working_dir.clone())).collect();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let gone = folders.into_iter().filter(|(_, dir)| !dir.is_dir()).map(|(id, _)| id).collect();
            let _ = tx.send_blocking(gone);
        });
        Task::perform(async move { rx.recv().await.unwrap_or_default() }, |gone| {
            Message::Archive(ArchiveMsg::Missing(gone))
        })
    }

    /// The listed projects of a row of the projects list.
    pub(crate) fn listed_of(&self, item: Row) -> Vec<ProjectId> {
        let s = self.core.state();
        match item {
            Row::Project(p) => s.project(p).map(|p| p.id).into_iter().collect(),
            Row::Group(g) => s.projects_in(g).map(|p| p.id).collect(),
        }
    }

    /// The archived projects of a project or group of the archive.
    pub(crate) fn archived_of(&self, item: Row) -> Vec<ProjectId> {
        let s = self.core.state();
        match item {
            Row::Project(p) => s.archived(p).map(|a| a.project.id).into_iter().collect(),
            Row::Group(g) => s.archived_in(g).map(|a| a.project.id).collect(),
        }
    }

    /// The terminals of `projects` running programs, and their terminal
    /// editors, which archiving them or closing their sessions stops.
    pub(crate) fn running_in(&self, projects: &[ProjectId]) -> Vec<RunningTerminal> {
        let s = self.core.state();
        let ours = |tab: TabId| s.tab(tab).is_some_and(|t| projects.contains(&t.project));
        let terminals = self.running_terminals().into_iter().filter(|r| s.pane(r.pane).is_some_and(|p| ours(p.tab)));
        terminals.chain(self.running_editors(ours)).collect()
    }

    /// How many files with unsaved changes the sessions of `projects` have.
    pub(crate) fn unsaved_of(&self, projects: &[ProjectId]) -> usize {
        let s = self.core.state();
        projects.iter().flat_map(|p| s.tabs_of(*p)).map(|t| self.unsaved_in(t.id)).sum()
    }

    /// What the app keeps for listed `projects`, to let go of once they
    /// leave the list ([`App::let_go`]).
    pub(crate) fn kept_for(&self, projects: &[ProjectId]) -> Kept {
        let s = self.core.state();
        let tabs = projects.iter().flat_map(|p| s.tabs_of(*p)).map(|t| t.id).collect();
        let notes = projects.iter().flat_map(|p| s.notes_of(*p)).map(|n| n.id).collect();
        Kept { tabs, notes }
    }

    /// Lets go of what was kept for projects that left the list: their
    /// notes' text, and what was kept for their sessions.
    pub(crate) fn let_go(&mut self, kept: Kept) {
        self.notes.forget(&kept.notes);
        self.let_go_of_sessions(&kept.tabs);
    }

    /// Lets go of what was kept for sessions that are gone: their layouts,
    /// their open files (terminal editors end) and what their terminals were
    /// doing.
    pub(crate) fn let_go_of_sessions(&mut self, tabs: &[TabId]) {
        for t in tabs {
            self.grids.remove(t);
            self.activity.remove(t);
            self.drop_session_files(*t);
        }
        let s = self.core.state();
        self.busy.retain(|p, _| s.pane(*p).is_some());
    }

    /// Forgets the preferences kept for deleted projects: after a restart a
    /// new project can have the id one of them had.
    pub(crate) fn forget_prefs_of(&mut self, projects: &[ProjectId]) {
        let mut changed = false;
        for p in projects {
            changed |= self.prefs.worktree_base.remove(p).is_some();
            changed |= self.prefs.shown_notes.remove(p).is_some();
            changed |= self.prefs.run_choices.remove(p).is_some();
        }
        let recent = self.prefs.recent_projects.len();
        self.prefs.recent_projects.retain(|p| !projects.contains(p));
        changed |= self.prefs.recent_projects.len() != recent;
        if changed {
            self.mark_prefs();
        }
    }

    /// The archive: each project with when it was archived, to restore or
    /// delete, the last archived first. A group's projects are together
    /// under its name, where its last archived one is.
    pub(crate) fn view_archive<'a>(&'a self, missing: &'a HashSet<ProjectId>) -> DialogParts<'a> {
        let s = self.core.state();
        let now = chrono::Utc::now().timestamp();
        let mut shown = HashSet::new();
        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        for a in &s.archived {
            match a.project.group.and_then(|g| s.group(g)) {
                Some(g) if shown.insert(g.id) => {
                    // In the order the list had them.
                    let mut projects: Vec<&ArchivedProject> = s.archived_in(g.id).collect();
                    projects.sort_by_key(|a| a.project.sort_order);
                    let any = projects.iter().any(|a| !missing.contains(&a.project.id));
                    let mut section = column![archived_group(g, projects.len(), any)];
                    for a in projects {
                        let row = archived_row(a, missing.contains(&a.project.id), now);
                        section = section.push(container(row).padding(Padding { left: GROUP_INDENT, ..Padding::ZERO }));
                    }
                    rows.push(section.into());
                }
                Some(_) => {}
                None => rows.push(archived_row(a, missing.contains(&a.project.id), now)),
            }
        }
        let list = container(ui::scroll(ui::framed(rows.into_iter())).height(Length::Shrink)).max_height(420);
        DialogParts::new("Archived projects", list)
    }

    /// Asks before archiving what stops programs or closes unsaved files.
    pub(crate) fn view_confirm_archive<'a>(&'a self, item: Row, running: &'a [RunningTerminal]) -> DialogParts<'a> {
        let s = self.core.state();
        let title = match item {
            Row::Project(p) => format!("Archive “{}”?", s.project(p).map_or("project", |p| p.name.as_str())),
            Row::Group(g) => format!("Archive group “{}”?", s.group(g).map_or("group", |g| g.name.as_str())),
        };
        let mut col = column![].spacing(14);
        if !running.is_empty() {
            let n = running.len();
            col = col
                .push(para(if n == 1 {
                    "A terminal is still running a program. Archiving stops it.".to_owned()
                } else {
                    format!("{n} terminals are still running programs. Archiving stops them.")
                }))
                .push(running_list(running));
            if running.iter().any(|r| r.agent) {
                col = col.push(ui::note_text(
                    Tone::Neutral,
                    "Coding agents come back in the same conversation when it is restored, but a reply they are \
                     writing now is cut off.",
                ));
            }
        }
        let unsaved = unsaved_note(self.unsaved_of(&self.listed_of(item)));
        if !unsaved.is_empty() {
            col = col.push(para(unsaved.trim().to_owned()));
        }
        DialogParts::new(title, col).confirm("Archive", true)
    }

    /// Asks before deleting an archived project.
    pub(crate) fn view_delete_archived(&self, item: Row) -> DialogParts<'_> {
        let s = self.core.state();
        let projects: Vec<&ArchivedProject> = self.archived_of(item).iter().filter_map(|p| s.archived(*p)).collect();
        let tabs: usize = projects.iter().map(|a| a.tabs.len()).sum();
        let tasks: usize = projects.iter().map(|a| a.tasks.len()).sum();
        let notes = match projects.iter().map(|a| a.notes.len()).sum() {
            0 => String::new(),
            n => format!(", {n} note(s)"),
        };
        let dirs = if projects.len() == 1 { "The directory on disk is" } else { "The directories on disk are" };
        let body = para(format!(
            "This deletes {tabs} session(s), {tasks} task(s){notes} and all saved scrollback. {dirs} not touched. \
             This cannot be undone."
        ));
        let (title, confirm) = match (item, projects.as_slice()) {
            (Row::Project(_), [a, ..]) => (format!("Delete project “{}”?", a.project.name), "Delete project"),
            (Row::Group(g), [_]) => {
                let group = s.group(g).map_or("group", |g| g.name.as_str());
                (format!("Delete the archived project of “{group}”?"), "Delete project")
            }
            (_, all) => {
                let group = match item {
                    Row::Group(g) => s.group(g).map_or("group", |g| g.name.as_str()),
                    Row::Project(_) => "group",
                };
                (format!("Delete the {} archived projects of “{group}”?", all.len()), "Delete projects")
            }
        };
        DialogParts::new(title, body).confirm(confirm, true)
    }
}

/// How far right a group's archived projects are.
const GROUP_INDENT: f32 = 16.0;

/// The name of a group with archived projects, with Restore (not while all
/// of their folders are gone) and Delete for all of them.
fn archived_group(g: &ProjectGroup, count: usize, restorable: bool) -> Element<'_, Message> {
    let name = row![text(&g.name).size(13).font(SEMIBOLD), ui::badge(count.to_string(), Tone::Neutral)]
        .spacing(6)
        .align_y(Alignment::Center)
        .width(Length::Fill);
    let item = Row::Group(g.id);
    let restore = ui::small("Restore", theme::button_secondary)
        .on_press_maybe(restorable.then_some(Message::Archive(ArchiveMsg::Restore(item))));
    let delete = icon_button(Icon::Trash, Message::Archive(ArchiveMsg::AskDelete(item)), "Delete all");
    row![name, restore, delete].spacing(8).align_y(Alignment::Center).padding([8, 12]).into()
}

/// An archived project: its name, folder and when it was archived, with
/// Restore (not while its folder is gone) and Delete.
fn archived_row(a: &ArchivedProject, gone: bool, now: i64) -> Element<'_, Message> {
    let p = &a.project;
    let mut name = row![text(&p.name).size(13)].spacing(6).align_y(Alignment::Center);
    if gone {
        name = name.push(ui::badge("Folder not found", Tone::Warning));
    }
    let about = format!("{} · archived {}", short_dir(&p.working_dir, 48), ago(a.archived_at, now));
    let info = column![name, muted_text(about).size(12).wrapping(text::Wrapping::None)].spacing(3).width(Length::Fill);
    let item = Row::Project(p.id);
    let restore = ui::small("Restore", theme::button_secondary)
        .on_press_maybe((!gone).then_some(Message::Archive(ArchiveMsg::Restore(item))));
    let delete = icon_button(Icon::Trash, Message::Archive(ArchiveMsg::AskDelete(item)), "Delete");
    row![info, restore, delete].spacing(8).align_y(Alignment::Center).padding([8, 12]).into()
}

#[cfg(test)]
mod tests {
    use iced::widget::text_editor::{Action, Edit};
    use termroost_core::{Config, Core, Outcome};

    use super::*;
    use crate::notes::NotesMsg;
    use crate::sidebar::ListMenu;

    /// An app with projects named `names`, in `dir`, whose shells wait at
    /// their prompt with nothing running below them.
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
        (App::new(core, None).0, projects)
    }

    fn archived(app: &App) -> Vec<ProjectId> {
        app.core.state().archived.iter().map(|a| a.project.id).collect()
    }

    #[test]
    fn projects_go_to_the_archive_and_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p", "q"]);
        let [p, q] = projects[..] else { unreachable!() };
        let _ = app.update(Message::SelectProject(p));
        let _ = app.update(Message::Notes(NotesMsg::New));
        let note = app.core.state().notes_of(p).next().unwrap().id;
        let _ = app.update(Message::Notes(NotesMsg::Action(Some(note), Action::Edit(Edit::Insert('x')))));
        assert!(app.prefs.shown_notes.contains_key(&p));

        let item = Row::Project(p);
        let _ = app.update(Message::ListMenu(Some(ListMenu { row: item, at_pointer: true })));
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(item)));
        assert!(app.dialog.is_none(), "nothing runs and nothing is unsaved: archived without asking");
        assert!(app.list_menu.is_none());
        assert_eq!(archived(&app), [p]);
        assert_eq!(app.core.state().selected_project, Some(q));
        assert_eq!(app.core.state().archived(p).unwrap().notes[0].text, "x", "what was typed is kept");

        let _ = app.update(Message::Archive(ArchiveMsg::Open));
        assert!(matches!(&app.dialog, Some(Dialog::Archive { missing }) if missing.is_empty()));
        let _ = app.update(Message::Archive(ArchiveMsg::Restore(item)));
        assert!(app.dialog.is_none(), "nothing is left to show");
        assert!(app.core.state().archived.is_empty());
        assert_eq!(app.core.state().selected_project, Some(p), "back, and shown");
        // Its note can be written in again.
        let _ = app.update(Message::Notes(NotesMsg::Action(Some(note), Action::Edit(Edit::Insert('y')))));
        app.flush_pending();
        assert_eq!(app.core.state().note(note).unwrap().text, "xy");

        // Deleting from the archive asks first, and comes back to it.
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(item)));
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(Row::Project(q))));
        assert_eq!(app.core.state().selected_project, None);
        let _ = app.update(Message::Archive(ArchiveMsg::Open));
        let _ = app.update(Message::Archive(ArchiveMsg::AskDelete(item)));
        assert!(matches!(app.dialog, Some(Dialog::ConfirmDeleteArchived(_))));
        let _ = app.update(Message::DialogCancel);
        assert!(matches!(app.dialog, Some(Dialog::Archive { .. })), "not deleting: back to the archive");
        let _ = app.update(Message::Archive(ArchiveMsg::AskDelete(item)));
        let _ = app.update(Message::Enter);
        assert_eq!(archived(&app), [q]);
        assert!(matches!(app.dialog, Some(Dialog::Archive { .. })), "the rest of the archive");
        assert!(!app.prefs.shown_notes.contains_key(&p), "its preferences go with it");
    }

    #[test]
    fn deleting_offers_archiving_instead() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p"]);
        let _ = app.update(Message::AskDeleteProject(projects[0]));
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(Row::Project(projects[0]))));
        assert!(app.dialog.is_none());
        assert_eq!(archived(&app), projects);
        assert!(app.core.state().projects.is_empty());
    }

    #[test]
    fn groups_go_to_the_archive_together_and_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c", "d"]);
        let [a, b, c, d] = projects[..] else { unreachable!() };
        let listed = |app: &App| app.core.state().projects.iter().map(|p| p.id).collect::<Vec<_>>();
        let Some(Outcome::Group(g)) = app.dispatch(Command::GroupProjects { project: c, with: b }) else { panic!() };

        let more = ListMenu { row: Row::Group(g), at_pointer: false };
        let _ = app.update(Message::ListMenu(Some(more)));
        assert_eq!(app.list_menu, Some(more));
        let _ = app.update(Message::ListMenu(Some(more)));
        assert_eq!(app.list_menu, None, "its button closes it again");
        let _ = app.update(Message::ListMenu(Some(more)));
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(Row::Group(g))));
        assert!(app.dialog.is_none() && app.list_menu.is_none());
        assert_eq!(listed(&app), [a, d]);
        let mut gone = archived(&app);
        gone.sort();
        assert_eq!(gone, [b, c]);

        let _ = app.update(Message::Archive(ArchiveMsg::Open));
        let _ = app.update(Message::Archive(ArchiveMsg::Restore(Row::Group(g))));
        assert_eq!(listed(&app), [a, b, c, d]);
        assert!(app.dialog.is_none());

        let _ = app.update(Message::AskDeleteGroup(g));
        assert!(matches!(app.dialog, Some(Dialog::ConfirmDeleteGroup(_))));
        let _ = app.update(Message::Escape);
        assert!(app.dialog.is_none());
        assert_eq!(listed(&app), [a, b, c, d], "not deleted");
        let _ = app.update(Message::AskDeleteGroup(g));
        let _ = app.update(Message::Enter);
        assert_eq!(listed(&app), [a, d]);
        assert!(app.core.state().group(g).is_none());

        // Archived instead, then deleted from the archive.
        let Some(Outcome::Group(h)) = app.dispatch(Command::GroupProjects { project: d, with: a }) else { panic!() };
        let _ = app.update(Message::AskDeleteGroup(h));
        let _ = app.update(Message::Archive(ArchiveMsg::Archive(Row::Group(h))));
        assert!(app.dialog.is_none());
        assert!(listed(&app).is_empty());
        let _ = app.update(Message::Archive(ArchiveMsg::Open));
        let _ = app.update(Message::Archive(ArchiveMsg::AskDelete(Row::Group(h))));
        let _ = app.update(Message::Enter);
        assert!(app.core.state().archived.is_empty() && app.core.state().groups.is_empty());
        assert!(app.dialog.is_none(), "nothing left to show");
    }
}
