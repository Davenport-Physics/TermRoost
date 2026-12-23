//! Plain data types describing everything TerminalRooster persists.
//!
//! These are the read model handed to a GUI via [`crate::Core::state`]. They
//! contain no terminal or database handles, so any front end can render them.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::AgentSession;
use crate::follow::Follow;
use crate::layout::Layout;
use crate::run::RunSpec;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub i64);

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id_type!(
    /// Identifier of a [`Project`].
    ProjectId
);
id_type!(
    /// Identifier of a [`Tab`].
    TabId
);
id_type!(
    /// Identifier of a [`Pane`] (one terminal).
    PaneId
);
id_type!(
    /// Identifier of a [`Task`].
    TaskId
);
id_type!(
    /// Identifier of a [`ProjectGroup`].
    GroupId
);
id_type!(
    /// Identifier of a [`Note`].
    NoteId
);
id_type!(
    /// Identifier of a [`RunCommand`].
    RunCommandId
);
id_type!(
    /// Identifier of an [`SshConnection`].
    ConnectionId
);

/// A project: a named working directory that owns tabs and tasks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub working_dir: PathBuf,
    /// Shell command line override for this project (e.g. `pwsh -NoLogo`).
    pub shell: Option<String>,
    /// The SSH host the project's folder is on (as `ssh` takes it:
    /// `droplet`, `me@example.com`); `None` on this computer. Its terminals,
    /// files and git are there (see [`crate::remote`]).
    #[serde(default)]
    pub host: Option<String>,
    pub sort_order: i64,
    /// The tab shown when this project is selected.
    pub active_tab: Option<TabId>,
    /// The group the project is listed in.
    pub group: Option<GroupId>,
    pub created_at: i64,
}

/// Projects listed together under a name. A group's projects are next to each
/// other in [`AppState::projects`], and the group is where they are. It has at
/// least one: it goes away with its last.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectGroup {
    pub id: GroupId,
    pub name: String,
    /// The list shows the group without its projects.
    pub collapsed: bool,
    pub created_at: i64,
}

/// A tab: a named group of terminal panes arranged in a split layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub project: ProjectId,
    pub title: String,
    /// Overrides the project working directory for terminals in this tab.
    pub working_dir: Option<PathBuf>,
    pub layout: Layout,
    pub focused_pane: Option<PaneId>,
    pub sort_order: i64,
    pub created_at: i64,
}

/// A pane: one terminal inside a tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pane {
    pub id: PaneId,
    pub tab: TabId,
    /// Command typed into the fresh shell when this pane is restored
    /// (used when no tracked agent is set).
    pub resume_command: Option<String>,
    /// Coding agent launched in this pane, with its session id once known.
    pub agent: Option<AgentSession>,
    /// Directory the shell was last in, as the shell reported it. The shell
    /// starts here again when the pane is restored; `None` means the tab's
    /// working directory (the shell reported none, or one without a path on
    /// this computer, or on a network share the session isn't on).
    pub cwd: Option<PathBuf>,
    /// The terminal's program runs under a helper process of its own and
    /// keeps running when TerminalRooster quits (see [`crate::host`]).
    #[serde(default)]
    pub keep_running: bool,
    /// The command the terminal runs instead of a shell, for a session made
    /// to run one ([`crate::Command::Run`]). It isn't run again on its own
    /// after a restart.
    #[serde(default)]
    pub run: Option<Box<RunSpec>>,
    /// The sub-agents the terminal shows instead of running a shell, until
    /// one is started in it ([`crate::Command::AddTab`]).
    #[serde(default)]
    pub follow: Option<Box<Follow>>,
    pub created_at: i64,
}

/// A to-do item belonging to a project, optionally linked to one tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub project: ProjectId,
    pub tab: Option<TabId>,
    pub title: String,
    pub notes: String,
    pub done: bool,
    pub sort_order: i64,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

/// Text kept for a while, like a scratch file: it stays, across restarts,
/// until it is closed. Each project has notes of its own.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub project: ProjectId,
    pub title: String,
    pub text: String,
    pub sort_order: i64,
    pub created_at: i64,
}

/// A command a project keeps, to run in a session of its own (see
/// [`crate::Command::Run`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunCommand {
    pub id: RunCommandId,
    pub project: ProjectId,
    pub name: String,
    /// A command line in the language of the project's shell.
    pub line: String,
    /// Where it runs, below the folder of the session it is run from (its
    /// worktree, say); `None`: that folder.
    pub folder: Option<PathBuf>,
    pub sort_order: i64,
    pub created_at: i64,
}

/// Another computer reached over SSH, to make projects on. Every host a
/// project is on has one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SshConnection {
    pub id: ConnectionId,
    /// What the user calls it; empty: it goes by its host.
    pub name: String,
    /// The host as `ssh` takes it, which its projects name
    /// ([`Project::host`]). No other connection has it.
    pub host: String,
    pub created_at: i64,
}

impl SshConnection {
    /// What it is shown as.
    pub fn label(&self) -> &str {
        if self.name.is_empty() { &self.host } else { &self.name }
    }
}

impl std::fmt::Debug for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the text: logs must not show what people paste (passwords, keys).
        f.debug_struct("Note")
            .field("id", &self.id)
            .field("project", &self.project)
            .field("title", &self.title)
            .field("bytes", &self.text.len())
            .field("sort_order", &self.sort_order)
            .finish()
    }
}

/// A project taken out of the list ([`crate::Command::ArchiveProject`]) with
/// everything it had. Its sessions, tasks and notes wait here, its terminals
/// stopped, until it is restored.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedProject {
    /// Its `sort_order` is where it was in the list when it was archived.
    pub project: Project,
    /// When it was archived.
    pub archived_at: i64,
    pub tabs: Vec<Tab>,
    pub panes: Vec<Pane>,
    pub tasks: Vec<Task>,
    pub notes: Vec<Note>,
    pub commands: Vec<RunCommand>,
}

/// Global settings stored in the database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Default shell command line; `None` picks the platform default.
    pub default_shell: Option<String>,
    /// Maximum number of lines of scrollback saved per pane.
    pub saved_scrollback_lines: usize,
    /// Lines of scrollback kept in memory per terminal.
    pub scrollback_lines: usize,
    /// Start bash and PowerShell with TerminalRooster's integration, which
    /// reports each command's exit status (see `session::integration`).
    pub shell_integration: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { default_shell: None, saved_scrollback_lines: 5_000, scrollback_lines: 10_000, shell_integration: true }
    }
}

/// Everything the GUI needs to draw the project/tab/task lists.
#[derive(Clone, Debug, Default)]
pub struct AppState {
    /// Sorted by `sort_order`, except that a group's projects stay together.
    pub projects: Vec<Project>,
    /// Sorted by id; a group's place in the list is that of its projects.
    /// Groups of archived projects are here too, also those with no project
    /// in the list, which the list doesn't show.
    pub groups: Vec<ProjectGroup>,
    /// Projects out of the list, the last archived first. Nothing of theirs
    /// is in the other fields.
    pub archived: Vec<ArchivedProject>,
    /// Sorted by project, then `sort_order`.
    pub tabs: Vec<Tab>,
    pub panes: HashMap<PaneId, Pane>,
    /// Sorted by project, then `sort_order`.
    pub tasks: Vec<Task>,
    /// Sorted by project, then `sort_order`.
    pub notes: Vec<Note>,
    /// Sorted by project, then `sort_order`.
    pub commands: Vec<RunCommand>,
    /// Sorted by what they are shown as.
    pub connections: Vec<SshConnection>,
    pub selected_project: Option<ProjectId>,
    pub settings: Settings,
    /// Opaque key/value storage for front ends (window geometry, panel widths...).
    pub gui: HashMap<String, String>,
}

impl AppState {
    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub(crate) fn project_mut(&mut self, id: ProjectId) -> Option<&mut Project> {
        self.projects.iter_mut().find(|p| p.id == id)
    }

    pub fn group(&self, id: GroupId) -> Option<&ProjectGroup> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub(crate) fn group_mut(&mut self, id: GroupId) -> Option<&mut ProjectGroup> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    /// Projects of a group in display order.
    pub fn projects_in(&self, group: GroupId) -> impl Iterator<Item = &Project> {
        self.projects.iter().filter(move |p| p.group == Some(group))
    }

    pub fn archived(&self, id: ProjectId) -> Option<&ArchivedProject> {
        self.archived.iter().find(|a| a.project.id == id)
    }

    /// The archived projects of a group, the last archived first.
    pub fn archived_in(&self, group: GroupId) -> impl Iterator<Item = &ArchivedProject> {
        self.archived.iter().filter(move |a| a.project.group == Some(group))
    }

    /// Moves a listed project, with its tabs, panes, tasks and notes, into
    /// the archive. `false` if it isn't listed.
    pub(crate) fn take_into_archive(&mut self, project: ProjectId, archived_at: i64) -> bool {
        let Some(index) = self.projects.iter().position(|p| p.id == project) else { return false };
        let project = self.projects.remove(index);
        let id = project.id;
        let (tabs, kept): (Vec<Tab>, Vec<Tab>) =
            std::mem::take(&mut self.tabs).into_iter().partition(|t| t.project == id);
        self.tabs = kept;
        let ids: Vec<PaneId> =
            self.panes.values().filter(|p| tabs.iter().any(|t| t.id == p.tab)).map(|p| p.id).collect();
        let mut panes: Vec<Pane> = ids.iter().filter_map(|p| self.panes.remove(p)).collect();
        panes.sort_by_key(|p| p.id);
        let (tasks, kept) = std::mem::take(&mut self.tasks).into_iter().partition(|t| t.project == id);
        self.tasks = kept;
        let (notes, kept) = std::mem::take(&mut self.notes).into_iter().partition(|n| n.project == id);
        self.notes = kept;
        let (commands, kept) = std::mem::take(&mut self.commands).into_iter().partition(|c| c.project == id);
        self.commands = kept;
        // First: the last archived of those archived in the same second.
        self.archived.insert(0, ArchivedProject { project, archived_at, tabs, panes, tasks, notes, commands });
        self.sort();
        true
    }

    /// Moves an archived project and all it had back among the listed
    /// ones, where its `sort_order` puts it. `None` if it isn't archived.
    pub(crate) fn take_from_archive(&mut self, project: ProjectId) -> Option<i64> {
        let index = self.archived.iter().position(|a| a.project.id == project)?;
        let a = self.archived.remove(index);
        self.projects.push(a.project);
        self.tabs.extend(a.tabs);
        self.panes.extend(a.panes.into_iter().map(|p| (p.id, p)));
        self.tasks.extend(a.tasks);
        self.notes.extend(a.notes);
        self.commands.extend(a.commands);
        self.sort();
        Some(a.archived_at)
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub(crate) fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn task(&self, id: TaskId) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub(crate) fn task_mut(&mut self, id: TaskId) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.get(&id)
    }

    pub fn note(&self, id: NoteId) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    pub(crate) fn note_mut(&mut self, id: NoteId) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == id)
    }

    pub fn command(&self, id: RunCommandId) -> Option<&RunCommand> {
        self.commands.iter().find(|c| c.id == id)
    }

    pub(crate) fn command_mut(&mut self, id: RunCommandId) -> Option<&mut RunCommand> {
        self.commands.iter_mut().find(|c| c.id == id)
    }

    pub fn connection(&self, id: ConnectionId) -> Option<&SshConnection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// The connection to `host`.
    pub fn connection_to(&self, host: &str) -> Option<&SshConnection> {
        self.connections.iter().find(|c| c.host == host)
    }

    /// The projects on `host`, archived ones too.
    pub fn projects_on<'a>(&'a self, host: &'a str) -> impl Iterator<Item = &'a Project> {
        let all = self.projects.iter().chain(self.archived.iter().map(|a| &a.project));
        all.filter(move |p| p.host.as_deref() == Some(host))
    }

    /// Tabs of a project in display order.
    pub fn tabs_of(&self, project: ProjectId) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().filter(move |t| t.project == project)
    }

    /// Tasks of a project in display order.
    pub fn tasks_of(&self, project: ProjectId) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(move |t| t.project == project)
    }

    /// Notes of a project in display order.
    pub fn notes_of(&self, project: ProjectId) -> impl Iterator<Item = &Note> {
        self.notes.iter().filter(move |n| n.project == project)
    }

    /// The commands a project keeps, in display order.
    pub fn commands_of(&self, project: ProjectId) -> impl Iterator<Item = &RunCommand> {
        self.commands.iter().filter(move |c| c.project == project)
    }

    /// Number of unfinished tasks linked to a tab.
    pub fn open_task_count(&self, tab: TabId) -> usize {
        self.tasks.iter().filter(|t| t.tab == Some(tab) && !t.done).count()
    }

    /// The tab currently shown for the selected project.
    pub fn active_tab(&self) -> Option<&Tab> {
        let project = self.project(self.selected_project?)?;
        self.tab(project.active_tab?)
    }

    /// Working directory a new terminal in `tab` starts in.
    pub fn tab_working_dir(&self, tab: &Tab) -> PathBuf {
        tab.working_dir
            .clone()
            .or_else(|| self.project(tab.project).map(|p| p.working_dir.clone()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
    }

    /// The directory a terminal is in: where its shell last said it was, else
    /// where it started.
    pub fn pane_dir(&self, pane: PaneId) -> Option<PathBuf> {
        self.pane(pane)?.cwd.clone().or_else(|| self.pane_start(pane))
    }

    /// Where a terminal starts anew: its command's directory, or its tab's.
    pub(crate) fn pane_start(&self, pane: PaneId) -> Option<PathBuf> {
        let p = self.pane(pane)?;
        match &p.run {
            Some(run) => Some(run.cwd.clone()),
            None => self.tab(p.tab).map(|t| self.tab_working_dir(t)),
        }
    }

    pub fn gui_value(&self, key: &str) -> Option<&str> {
        self.gui.get(key).map(String::as_str)
    }

    pub(crate) fn sort(&mut self) {
        // A group's projects follow its first one, even if saved out of order.
        let mut first: HashMap<GroupId, (i64, ProjectId)> = HashMap::new();
        for p in &self.projects {
            if let Some(g) = p.group {
                let key = (p.sort_order, p.id);
                first.entry(g).and_modify(|k| *k = (*k).min(key)).or_insert(key);
            }
        }
        self.projects.sort_by_key(|p| {
            let own = (p.sort_order, p.id);
            (p.group.and_then(|g| first.get(&g).copied()).unwrap_or(own), own)
        });
        self.groups.sort_by_key(|g| g.id);
        self.connections.sort_by_cached_key(|c| (c.label().to_lowercase(), c.id));
        let order: HashMap<ProjectId, usize> = self.projects.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
        let rank = |p: &ProjectId| order.get(p).copied().unwrap_or(usize::MAX);
        self.tabs.sort_by_key(|t| (rank(&t.project), t.sort_order, t.id));
        self.tasks.sort_by_key(|t| (rank(&t.project), t.sort_order, t.id));
        self.notes.sort_by_key(|n| (rank(&n.project), n.sort_order, n.id));
        self.commands.sort_by_key(|c| (rank(&c.project), c.sort_order, c.id));
        // Stable: those archived in the same second stay as they are.
        self.archived.sort_by_key(|a| std::cmp::Reverse(a.archived_at));
        for a in &mut self.archived {
            a.tabs.sort_by_key(|t| (t.sort_order, t.id));
            a.tasks.sort_by_key(|t| (t.sort_order, t.id));
            a.notes.sort_by_key(|n| (n.sort_order, n.id));
            a.commands.sort_by_key(|c| (c.sort_order, c.id));
        }
    }
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Invocation;

    #[test]
    fn a_terminal_is_where_its_shell_says_else_where_it_started() {
        let (id, tab) = (PaneId(1), TabId(1));
        let pane = Pane {
            id,
            tab,
            resume_command: None,
            agent: None,
            cwd: None,
            keep_running: false,
            run: None,
            follow: None,
            created_at: 0,
        };
        let mut s = AppState::default();
        s.tabs.push(Tab {
            id: tab,
            project: ProjectId(1),
            title: "t".into(),
            working_dir: Some("/work".into()),
            layout: Layout::Pane(id),
            focused_pane: Some(id),
            sort_order: 0,
            created_at: 0,
        });
        assert_eq!(s.pane_dir(id), None, "no such terminal");
        s.panes.insert(id, pane);
        assert_eq!(s.pane_dir(id), Some("/work".into()));

        s.panes.get_mut(&id).unwrap().run = Some(Box::new(RunSpec {
            key: "own:1".into(),
            name: "build".into(),
            invocation: Invocation::Line("make".into()),
            cwd: "/work/app".into(),
            env: Vec::new(),
            stop_input: None,
            reload: None,
        }));
        assert_eq!(s.pane_dir(id), Some("/work/app".into()), "where its command runs");

        s.panes.get_mut(&id).unwrap().cwd = Some("/elsewhere".into());
        assert_eq!(s.pane_dir(id), Some("/elsewhere".into()));
    }
}
