//! Coding agents acting on the app through its MCP server (see
//! `termroost_core::mcp`), while it is turned on in Settings: they list
//! the sessions, close one, open one in a git worktree (such as a
//! sub-agent's) for the user to follow, remove a worktree with its
//! sessions, as the Worktrees dialog does, show the user a file as the
//! Files tab does, or list the projects, and read, add to, check off and
//! remove from the task list of one.
//! What they do with the code map is in `code_map::trail`.

use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};

use iced::Task;
use serde_json::{Value, json};
use termroost_core::code_map::said;
use termroost_core::detect;
use termroost_core::files::FsError;
use termroost_core::git::{self, Branch, BranchStanding, Head, Repo};
use termroost_core::mcp::{BranchChoice, Call, Guidance, Listener, Tool, ToolResult};
use termroost_core::{
    AppState, Command, Follow, FollowChoice, Machine, Outcome, PaneId, ProjectId, Tab, TabId, TaskId,
};

use crate::app::{App, Message};
use crate::branches::unmerged_label;
use crate::editor::DocId;
use crate::git_panel::shorten;
use crate::notify::TaskChange;
use crate::sidebar::display_dir;
use crate::tasks::one_line;
use crate::worktree_remove::{RemovalPlan, program_list};

/// The most characters of a task's text the notification about it shows.
const TASK_CHARS: usize = 80;

/// The MCP server while it is on.
pub(crate) struct McpServer {
    _listener: Listener,
    calls: async_channel::Receiver<Call>,
    /// Tells this run of the server from earlier ones, whose calls ended.
    run: u64,
}

/// Hashable wrapper for where an [`McpServer`]'s calls arrive.
pub(crate) struct Calls(pub async_channel::Receiver<Call>, u64);

impl Hash for Calls {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "terminalrooster-mcp".hash(state);
        self.1.hash(state);
    }
}

impl McpServer {
    pub fn calls(&self) -> Calls {
        Calls(self.calls.clone(), self.run)
    }
}

#[derive(Clone, Debug)]
pub enum McpMsg {
    /// Settings: the MCP server is on.
    Enable(bool),
    /// Settings: agents are told to use the tools on their own.
    Instructive(bool),
    /// An agent calls a tool.
    Call(Call),
    /// A worktree an agent asked to remove, as looked over on a thread
    /// (`None`: its folder was deleted already).
    Checked(Call, PathBuf, Result<Option<Box<Checked>>, String>),
    /// A file an agent asked to open in a session, at a line if given, as
    /// looked for on a thread: the file as the session names it, or why it
    /// can't be opened.
    Found(Call, TabId, Option<u32>, Result<PathBuf, String>),
    /// A folder an agent asked a session for, as looked over on a thread:
    /// what its worktree has checked out, or why it gets no session.
    Looked(Box<SessionAsk>, Result<Option<Head>, String>),
}

/// An agent's request for a session in a worktree.
#[derive(Clone, Debug)]
pub struct SessionAsk {
    call: Call,
    project: ProjectId,
    path: PathBuf,
    title: Option<String>,
}

/// A worktree an agent may remove, and what goes with it.
#[derive(Clone, Debug)]
pub struct Checked {
    repo: Repo,
    head: Option<Head>,
    discard: bool,
    /// The branch to delete with it, at the commit it was looked up at.
    branch: Option<(Branch, String)>,
    /// Why its branch stays, when it does.
    kept: Option<String>,
}

/// An agent's request to remove a worktree, while git is at it.
#[derive(Clone, Debug)]
pub(crate) struct McpRemoval {
    call: Call,
    /// The sessions that were closed.
    closed: Vec<String>,
    /// Why its branch stays, when it does.
    kept: Option<String>,
}

/// An agent's request to open a file, until the file is read.
#[derive(Clone, Debug)]
pub(crate) struct McpOpening {
    call: Call,
    doc: DocId,
    /// The file and the session, as the agent is told of them.
    name: String,
    session: String,
    /// The line it asked for.
    line: Option<u32>,
    /// The session wasn't the one on screen.
    off_screen: bool,
}

impl App {
    /// Starts the MCP server if it is turned on, or says why it can't.
    pub(crate) fn start_mcp(&mut self) {
        self.mcp = None;
        self.mcp_error = None;
        if !self.prefs.mcp_server {
            return;
        }
        self.mcp_exe = server_exe(self.core.data_dir());
        match Listener::start(self.core.data_dir()) {
            Ok((listener, calls)) => {
                self.mcp_runs += 1;
                self.mcp = Some(McpServer { _listener: listener, calls, run: self.mcp_runs });
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not start the MCP server");
                self.mcp_error = Some(format!("Could not start: {e}"));
            }
        }
    }

    pub(crate) fn update_mcp(&mut self, m: McpMsg) -> Task<Message> {
        match m {
            McpMsg::Enable(on) => {
                self.prefs.mcp_server = on;
                self.mark_prefs();
                self.start_mcp();
            }
            McpMsg::Instructive(on) => {
                self.prefs.mcp_instructive = on;
                self.mark_prefs();
            }
            McpMsg::Call(call) => match call.tool.clone() {
                Tool::Guidance => call.answer(Guidance::new(self.prefs.mcp_instructive).answer()),
                Tool::ListSessions => call.answer(self.list_sessions(&call.ancestors, call.host.as_deref())),
                Tool::CloseSession { session } => return self.agent_closes(&call, session),
                Tool::OpenWorktreeSession { path, title, project } => {
                    return self.look_at_worktree(call, path, title, project);
                }
                Tool::RemoveWorktree { path, discard_changes, branch } => {
                    return self.check_worktree(call, path, discard_changes, branch);
                }
                Tool::OpenFile { path, line } => return self.find_file(call, path, line),
                Tool::ListProjects => call.answer(self.list_projects(&call.ancestors, call.host.as_deref())),
                Tool::ListTasks { project } => call.answer(self.list_tasks(&call, project)),
                Tool::AddTask { title, project } => return self.agent_adds_task(&call, title, project),
                Tool::CheckTask { task, done } => return self.agent_checks_task(&call, task, done),
                Tool::RemoveTask { task } => return self.agent_removes_task(&call, task),
                Tool::ReadCodeMap { place } => return self.read_code_map(call, place),
                Tool::SearchCodeMap { path, query } => return self.search_code_map(call, &path, query),
                Tool::ShowOnCodeMap { title, stops } => return self.agent_shows(call, title, stops),
                Tool::LinkCode { from, to, label } => {
                    on_code(call, move || said::add(&from, to.as_deref(), &label));
                }
                Tool::UnlinkCode { path, from, to, label } => {
                    on_code(call, move || said::remove_in(&path, &from, to.as_deref(), label.as_deref()));
                }
                Tool::ListCodeLinks { path } => on_code(call, move || {
                    said::list(&path).map(|links| serde_json::to_string_pretty(&links).expect("serializes"))
                }),
            },
            McpMsg::Checked(call, path, checked) => return self.agent_removes(call, path, checked),
            McpMsg::Found(call, tab, line, found) => return self.agent_opens(call, tab, line, found),
            McpMsg::Looked(ask, looked) => return self.agent_opens_session(*ask, looked),
        }
        Task::none()
    }

    /// The session whose terminal the agent runs in, if it is one of ours.
    /// `host`: the remote host the agent runs on, whose processes
    /// `ancestors` are (`None`: this computer).
    fn caller(&self, ancestors: &[u32], host: Option<&str>) -> Option<TabId> {
        Some(self.core.state().pane(self.callers_terminal(ancestors, host)?)?.tab)
    }

    /// The terminal the agent runs in, if it is one of ours (see `caller`).
    fn callers_terminal(&self, ancestors: &[u32], host: Option<&str>) -> Option<PaneId> {
        let s = self.core.state();
        let shell = |pane| {
            let terminal = self.core.terminal(pane)?;
            match host {
                None => terminal.shell_pid(),
                // The shells of that host's terminals, as numbered there.
                Some(host) => terminal.remote().filter(|h| h.name() == host).and(terminal.remote_shell_pid()),
            }
        };
        let shells: Vec<(u32, PaneId)> = s.panes.values().filter_map(|p| Some((shell(p.id)?, p.id))).collect();
        ancestors.iter().find_map(|pid| shells.iter().find(|(shell, _)| shell == pid).map(|(_, pane)| *pane))
    }

    /// What the agent with `ancestors`, on this computer, is called, if it
    /// is one that is known in one of our terminals.
    pub(crate) fn callers_agent(&self, ancestors: &[u32]) -> Option<&'static str> {
        let pane = self.callers_terminal(ancestors, None)?;
        Some(self.core.state().pane(pane)?.agent.as_ref()?.kind.label())
    }

    fn list_sessions(&self, ancestors: &[u32], host: Option<&str>) -> ToolResult {
        let s = self.core.state();
        let yours = self.caller(ancestors, host);
        let sessions: Vec<Value> = s
            .tabs
            .iter()
            .map(|t| {
                let folder = s.tab_working_dir(t);
                let mut panes: Vec<_> = s.panes.values().filter(|p| p.tab == t.id).collect();
                panes.sort_by_key(|p| p.id);
                let agents: Vec<&str> = panes.iter().filter_map(|p| Some(p.agent.as_ref()?.kind.label())).collect();
                let mut session = json!({
                    "id": t.id.0,
                    "title": t.title,
                    "project": s.project(t.project).map(|p| p.name.as_str()),
                    "folder": folder,
                });
                // The computer its folder is on, when that is another one.
                if let Some(host) = s.project(t.project).and_then(|p| p.host.as_deref()) {
                    session["host"] = json!(host);
                }
                if !agents.is_empty() {
                    session["agents"] = json!(agents);
                }
                if self.gone.contains(&self.tab_place(t)) {
                    session["folder_deleted"] = json!(true);
                }
                if yours == Some(t.id) {
                    session["yours"] = json!(true);
                }
                session
            })
            .collect();
        ToolResult::ok(serde_json::to_string_pretty(&json!({ "sessions": sessions })).expect("serializes"))
    }

    fn agent_closes(&mut self, call: &Call, tab: TabId) -> Task<Message> {
        let s = self.core.state();
        let Some(name) = s.tab(tab).map(|t| session_name(s, t)) else {
            call.answer(ToolResult::error(format!("There is no session {tab}. list_sessions gives their ids.")));
            return Task::none();
        };
        if self.dispatch(Command::DeleteTab(tab)).is_none() {
            let why = self.error.clone().unwrap_or_default();
            call.answer(ToolResult::error(format!("Could not close the session {name}: {why}")));
            return Task::none();
        }
        tracing::info!(%tab, "an agent closed a session");
        self.grids.remove(&tab);
        self.activity.remove(&tab);
        self.drop_session_files(tab);
        self.notice = Some(format!("An agent closed the session {name}."));
        // The agent's own session included: it may be gone before this arrives.
        call.answer(ToolResult::ok(format!("Closed the session {name}.")));
        self.after_select()
    }

    /// Looks the worktree over on a thread, as the Remove dialog does
    /// before it lets it go.
    fn check_worktree(&mut self, call: Call, path: PathBuf, discard: bool, branch: BranchChoice) -> Task<Message> {
        if self.removal(&path).is_some_and(|r| r.failed.is_none()) {
            call.answer(ToolResult::error(format!("git is removing {} already.", path.display())));
            return Task::none();
        }
        let shells = self.core.shell_pids();
        // The folder is on the computer the agent runs on.
        let machine = self.core.machine(call.host.as_deref());
        let (tx, rx) = async_channel::bounded(1);
        let dir = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(check(&machine, &dir, discard, branch, &shells));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |checked| {
            Message::Mcp(McpMsg::Checked(call.clone(), path.clone(), checked))
        })
    }

    /// Removes the worktree an agent asked to remove, once it passed.
    fn agent_removes(
        &mut self,
        call: Call,
        path: PathBuf,
        checked: Result<Option<Box<Checked>>, String>,
    ) -> Task<Message> {
        let checked = match checked {
            Ok(Some(c)) => *c,
            Ok(None) => return self.agent_closes_gone(call, &path),
            Err(why) => {
                call.answer(ToolResult::error(why));
                return Task::none();
            }
        };
        // Started meanwhile.
        if self.removal(&path).is_some_and(|r| r.failed.is_none()) {
            call.answer(ToolResult::error(format!("git is removing {} already.", path.display())));
            return Task::none();
        }
        // Someone was asked whether to remove it: that's answered now.
        if self.remove_form().is_some_and(|f| git::same_path(&f.path, &path)) {
            self.cancel_remove();
        }
        let closed = self.sessions_in(checked.repo.machine.host(), &path);
        tracing::info!(path = %path.display(), sessions = closed.len(), "an agent removes a worktree");
        let name = path.file_name().map_or_else(|| display_dir(&path), |n| n.to_string_lossy().into_owned());
        self.notice = Some(match closed.as_slice() {
            [] => format!("An agent is removing the worktree {name}."),
            [one] => format!("An agent is removing the worktree {name}, and closed its session {one}."),
            many => format!("An agent is removing the worktree {name}, and closed its sessions {}.", many.join(", ")),
        });
        let plan = RemovalPlan {
            repo: checked.repo,
            path,
            head: checked.head,
            end: Vec::new(),
            force: checked.discard,
            leftover: false,
            branch: checked.branch,
        };
        // A dialog about its sessions, or a Git tab question about it, goes
        // as the update ends (see `App::update`).
        let removed = self.start_removal(plan, Some(McpRemoval { call, closed, kept: checked.kept }));
        Task::batch([removed, self.after_select()])
    }

    /// The worktree an agent asked to remove was deleted already, such as
    /// by the agent itself: the sessions that worked there are closed, as
    /// removing it would have.
    fn agent_closes_gone(&mut self, call: Call, path: &Path) -> Task<Message> {
        let host = call.host.clone();
        let closed = self.sessions_in(host.as_deref(), path);
        if closed.is_empty() {
            call.answer(ToolResult::error(format!("There is no folder {}.", path.display())));
            return Task::none();
        }
        tracing::info!(path = %path.display(), sessions = closed.len(), "an agent closes the sessions of a deleted worktree");
        self.leave_folder(host.as_deref(), path);
        let name = path.file_name().map_or_else(|| display_dir(path), |n| n.to_string_lossy().into_owned());
        let (sessions, list) = match closed.as_slice() {
            [one] => ("session", one.clone()),
            many => ("sessions", many.join(", ")),
        };
        self.notice = Some(format!("An agent closed the {sessions} of the deleted worktree {name}: {list}."));
        call.answer(ToolResult::ok(format!(
            "The folder {} was deleted already. Closed its {sessions} {list}.",
            path.display()
        )));
        self.after_select()
    }

    /// The sessions working in `path` (or below it), on the computer `host`
    /// (`None`: this one), as an agent is told of them.
    fn sessions_in(&self, host: Option<&str>, path: &Path) -> Vec<String> {
        let s = self.core.state();
        s.tabs
            .iter()
            .filter(|t| s.project(t.project).is_some_and(|p| p.host.as_deref() == host))
            .filter(|t| git::is_within(&s.tab_working_dir(t), path))
            .map(|t| session_name(s, t))
            .collect()
    }
}

impl App {
    /// The session the agent runs in, if that is one of ours, and the
    /// project it is in.
    fn callers_session(&self, ancestors: &[u32], host: Option<&str>) -> Option<(TabId, ProjectId)> {
        let session = self.caller(ancestors, host)?;
        Some((session, self.core.state().tab(session)?.project))
    }

    /// The projects in the list. Archived ones are left out: they take no
    /// tasks until they are restored.
    fn list_projects(&self, ancestors: &[u32], host: Option<&str>) -> ToolResult {
        let s = self.core.state();
        let yours = self.callers_session(ancestors, host).map(|(_, project)| project);
        let projects: Vec<Value> = s
            .projects
            .iter()
            .map(|p| {
                let mut project = json!({ "id": p.id.0, "name": p.name, "folder": p.working_dir });
                if let Some(group) = p.group.and_then(|g| s.group(g)) {
                    project["group"] = json!(group.name);
                }
                // The computer its folder is on, when that is another one.
                if let Some(host) = p.host.as_deref() {
                    project["host"] = json!(host);
                }
                if yours == Some(p.id) {
                    project["yours"] = json!(true);
                }
                project
            })
            .collect();
        ToolResult::ok(serde_json::to_string_pretty(&json!({ "projects": projects })).expect("serializes"))
    }

    /// The project whose task list a call is about: the one it named, else
    /// the one the agent's session is in; with its name. Or why there is
    /// none: `unknown` says what isn't known without one, and `archived`
    /// what an archived one does once it is restored.
    fn task_list(
        &self,
        call: &Call,
        project: Option<ProjectId>,
        unknown: &str,
        archived: &str,
    ) -> Result<(ProjectId, String), String> {
        let own = self.callers_session(&call.ancestors, call.host.as_deref());
        // Not the project on screen: a task in the wrong list is not seen
        // to be there.
        let Some(project) = project.or(own.map(|(_, project)| project)) else {
            return Err(format!(
                "Terminal Rooster can't tell which session you run in, so it doesn't know {unknown}. Give project: \
                 list_projects gives the ids."
            ));
        };
        let s = self.core.state();
        match (s.project(project), s.archived(project)) {
            (Some(p), _) => Ok((project, p.name.clone())),
            (None, Some(a)) => {
                Err(format!("The project {} is archived: {archived} once the user restores it.", a.project.name))
            }
            (None, None) => Err(format!("There is no project {project}. list_projects gives their ids.")),
        }
    }

    /// The agent that calls, as the sessions list names it, when that is
    /// known.
    fn calling_agent(&self, call: &Call) -> Option<&'static str> {
        let pane = self.callers_terminal(&call.ancestors, call.host.as_deref())?;
        Some(self.core.state().pane(pane)?.agent.as_ref()?.kind.label())
    }

    /// The tasks of a project's list, in its order, done ones too: as the
    /// Tasks tab lists them with "Show done" checked, whatever is checked
    /// there.
    fn list_tasks(&self, call: &Call, project: Option<ProjectId>) -> ToolResult {
        let (project, name) = match self.task_list(call, project, "whose tasks to list", "they can be listed") {
            Ok(list) => list,
            Err(why) => return ToolResult::error(why),
        };
        let s = self.core.state();
        let yours = self.caller(&call.ancestors, call.host.as_deref());
        let tasks: Vec<Value> = s
            .tasks_of(project)
            .map(|t| {
                let mut task = json!({ "id": t.id.0, "title": t.title, "done": t.done });
                if !t.notes.is_empty() {
                    task["notes"] = json!(t.notes);
                }
                if let Some(tab) = t.tab.and_then(|tab| s.tab(tab)) {
                    task["session"] = json!({ "id": tab.id.0, "title": tab.title });
                    if yours == Some(tab.id) {
                        task["yours"] = json!(true);
                    }
                }
                task
            })
            .collect();
        ToolResult::ok(serde_json::to_string_pretty(&json!({ "project": name, "tasks": tasks })).expect("serializes"))
    }

    /// Adds the task an agent asked for to a project's list: the project it
    /// named, else the one its own session is in. It goes to the end of the
    /// list, as one typed into the Tasks tab of the agent's session does:
    /// linked to no session, or, while "This session only" is checked, to
    /// that session, whose tasks are the ones the tab then lists. The user
    /// is told as of other things agents do (see `App::task_changed`): the
    /// list may be out of sight, or another project's.
    fn agent_adds_task(&mut self, call: &Call, title: String, project: Option<ProjectId>) -> Task<Message> {
        let refused = |why: String| {
            call.answer(ToolResult::error(why));
            Task::none()
        };
        let (project, name) = match self.task_list(call, project, "which project the task is for", "it takes tasks") {
            Ok(list) => list,
            Err(why) => return refused(why),
        };
        let agent = self.calling_agent(call);
        // A session of another project can't have it.
        let own = self.callers_session(&call.ancestors, call.host.as_deref());
        let linked = self.prefs.tasks_this_tab_only;
        let tab = own.filter(|(_, its)| linked && *its == project).map(|(session, _)| session);
        let shown = shorten(&one_line(&title), TASK_CHARS);
        let Some(Outcome::Task(task)) = self.dispatch(Command::CreateTask { project, title, tab }) else {
            let why = self.error.clone().unwrap_or_default();
            return refused(format!("Could not add the task to the project {name}: {why}"));
        };
        tracing::info!(%project, "an agent added a task");
        call.answer(ToolResult::ok(format!("Added the task to the project {name}.")));
        self.task_changed(project, Some(task), TaskChange::Added, agent, &shown)
    }

    /// The task an agent named, and the name of its project; or why it
    /// can't be changed.
    fn task_named(&self, task: TaskId) -> Result<(termroost_core::Task, String), String> {
        let s = self.core.state();
        if let Some(t) = s.task(task) {
            let name = s.project(t.project).map(|p| p.name.clone()).unwrap_or_default();
            return Ok((t.clone(), name));
        }
        Err(match s.archived.iter().find(|a| a.tasks.iter().any(|t| t.id == task)) {
            Some(a) => format!(
                "The task is on the list of the project {}, which is archived: it can be changed once the user \
                 restores the project.",
                a.project.name
            ),
            None => format!("There is no task {task}. list_tasks gives their ids."),
        })
    }

    /// Checks off the task an agent named, as its box in the Tasks tab
    /// does, or puts it back to do. The user is told as of a task added:
    /// the list is theirs.
    fn agent_checks_task(&mut self, call: &Call, task: TaskId, done: bool) -> Task<Message> {
        let refused = |why: String| {
            call.answer(ToolResult::error(why));
            Task::none()
        };
        let (found, name) = match self.task_named(task) {
            Ok(found) => found,
            Err(why) => return refused(why),
        };
        if found.done == done {
            let was = if done { "checked off" } else { "to do" };
            call.answer(ToolResult::ok(format!("The task was {was} already, on the list of the project {name}.")));
            return Task::none();
        }
        if self.dispatch(Command::SetTaskDone { task, done }).is_none() {
            let why = self.error.clone().unwrap_or_default();
            return refused(format!("Could not change the task: {why}"));
        }
        tracing::info!(project = %found.project, done, "an agent checked a task");
        let (did, change) =
            if done { ("Checked off", TaskChange::CheckedOff) } else { ("Put back to do", TaskChange::Unchecked) };
        call.answer(ToolResult::ok(format!("{did} the task on the list of the project {name}.")));
        let agent = self.calling_agent(call);
        self.task_changed(found.project, Some(task), change, agent, &shorten(&one_line(&found.title), TASK_CHARS))
    }

    /// Takes the task an agent named off its list, as its trash button in
    /// the Tasks tab does; not while the user is editing it, which would
    /// throw away what they typed. The user is told: it can't be brought
    /// back.
    fn agent_removes_task(&mut self, call: &Call, task: TaskId) -> Task<Message> {
        let refused = |why: String| {
            call.answer(ToolResult::error(why));
            Task::none()
        };
        let (found, name) = match self.task_named(task) {
            Ok(found) => found,
            Err(why) => return refused(why),
        };
        if self.task_edit.as_ref().is_some_and(|e| e.task == task) {
            return refused("The user is editing the task right now, so it stays.".to_owned());
        }
        if self.dispatch(Command::DeleteTask(task)).is_none() {
            let why = self.error.clone().unwrap_or_default();
            return refused(format!("Could not remove the task: {why}"));
        }
        tracing::info!(project = %found.project, "an agent removed a task");
        call.answer(ToolResult::ok(format!("Removed the task from the list of the project {name}.")));
        let agent = self.calling_agent(call);
        self.task_changed(
            found.project,
            None,
            TaskChange::Removed,
            agent,
            &shorten(&one_line(&found.title), TASK_CHARS),
        )
    }
}

impl App {
    /// Looks the folder an agent asked a session for over, on a thread: it
    /// is to be in a linked worktree of the repository of the project the
    /// session is for, the one named, else the one of the agent's session.
    fn look_at_worktree(
        &mut self,
        call: Call,
        path: PathBuf,
        title: Option<String>,
        project: Option<ProjectId>,
    ) -> Task<Message> {
        let (project, machine, root, name) = match self.project_for_session(&call, project) {
            Ok(found) => found,
            Err(why) => {
                call.answer(ToolResult::error(why));
                return Task::none();
            }
        };
        let (tx, rx) = async_channel::bounded(1);
        let dir = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(look(&machine, &dir, &root, &name));
        });
        let ask = SessionAsk { call, project, path, title };
        Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |looked| {
            Message::Mcp(McpMsg::Looked(Box::new(ask.clone()), looked))
        })
    }

    /// The project of the session an agent asks for: the one named, else
    /// the one of the agent's own session. With the computer its folder is
    /// on, that folder, and its name.
    fn project_for_session(
        &self,
        call: &Call,
        project: Option<ProjectId>,
    ) -> Result<(ProjectId, Machine, PathBuf, String), String> {
        let own = self.callers_session(&call.ancestors, call.host.as_deref());
        let Some(project) = project.or(own.map(|(_, project)| project)) else {
            return Err("Terminal Rooster can't tell which session you run in, so it doesn't know which project the \
                        session is for. Give project: list_projects gives the ids."
                .to_owned());
        };
        let s = self.core.state();
        let Some(p) = s.project(project) else {
            return Err(match s.archived(project) {
                Some(a) => {
                    format!(
                        "The project {} is archived: it gets sessions again once the user restores it.",
                        a.project.name
                    )
                }
                None => format!("There is no project {project}. list_projects gives their ids."),
            });
        };
        // The folder is on the computer the agent runs on.
        if p.host.as_deref() != call.host.as_deref() {
            let on = |host: Option<&str>| host.map_or_else(|| "this computer".to_owned(), str::to_owned);
            return Err(format!(
                "The project {} is on {}, and you run on {}: its sessions work in folders of its own computer.",
                p.name,
                on(p.host.as_deref()),
                on(call.host.as_deref()),
            ));
        }
        Ok((project, self.core.project_machine(project), p.working_dir.clone(), p.name.clone()))
    }

    /// Opens the session an agent asked for, once its folder passed. It
    /// goes after the agent's own session and the ones the agent opened
    /// from there before, and leaves the user where they are: they are told
    /// as of a task added.
    fn agent_opens_session(&mut self, ask: SessionAsk, looked: Result<Option<Head>, String>) -> Task<Message> {
        let SessionAsk { call, project, path, title } = ask;
        let refused = |why: String| {
            call.answer(ToolResult::error(why));
            Task::none()
        };
        let head = match looked {
            Ok(head) => head,
            Err(why) => return refused(why),
        };
        {
            let s = self.core.state();
            if s.project(project).is_none() {
                return refused(format!("The project {project} was closed meanwhile."));
            }
        }
        let terminal = self.callers_terminal(&call.ancestors, call.host.as_deref());
        let follow = match terminal.map(|pane| self.core.follow_choice(pane, &path)) {
            Some(FollowChoice::Follow(follow)) => Some(Box::new(follow)),
            Some(FollowChoice::Unresolved(kind)) => {
                return refused(format!(
                    "{} is running, but Terminal Rooster cannot tell which session it is in yet. No session was \
                     opened; try again once its session id is known.",
                    kind.label()
                ));
            }
            Some(FollowChoice::OrdinaryShell) | None => None,
        };
        let duplicates: Vec<TabId> = {
            let s = self.core.state();
            s.tabs_of(project).filter(|tab| git::same_path(&s.tab_working_dir(tab), &path)).map(|tab| tab.id).collect()
        };
        if let Some(wanted) = follow.as_deref() {
            // One matching active view is enough. It must be following the
            // requested agent and session, not merely have a saved follow
            // record: a different agent or a view that fell back to a shell
            // does not show this agent's sub-agents.
            let active = {
                let s = self.core.state();
                duplicates.iter().find_map(|id| {
                    let tab = s.tab(*id)?;
                    let following = tab.layout.panes().into_iter().any(|pane| {
                        let Some(record) = s.pane(pane) else { return false };
                        let Some(existing) = record.follow.as_deref() else { return false };
                        same_follow(existing, wanted)
                            && self.core.terminal(pane).is_some_and(|handle| handle.following().is_some())
                    });
                    following.then(|| (*id, session_name(s, tab)))
                })
            };
            if let Some((id, named)) = active {
                call.answer(ToolResult::ok(format!(
                    "The session {named} (id {}) works in {} already. Nothing was opened.",
                    id.0,
                    path.display()
                )));
                return Task::none();
            }
            // A waiting ordinary session can be converted without displacing
            // anything. Try every matching tab: an earlier started one must
            // not hide a later waiting one.
            let mut refused: Option<String> = None;
            for id in &duplicates {
                self.error = None;
                let converted = self.dispatch(Command::FollowTab { tab: *id, follow: Box::new(wanted.clone()) });
                if refused.is_none() {
                    refused = self.error.clone();
                }
                if converted.is_some() {
                    let s = self.core.state();
                    let named = s.tab(*id).map(|tab| session_name(s, tab)).unwrap_or_default();
                    call.answer(ToolResult::ok(format!(
                        "The session {named} (id {}) works in {} already. Its waiting terminals now show what your \
                         sub-agents do there. Nothing else was opened.",
                        id.0,
                        path.display()
                    )));
                    return Task::none();
                }
            }
            if let Some(id) = duplicates.first().copied() {
                let named = {
                    let s = self.core.state();
                    s.tab(id).map(|tab| session_name(s, tab)).unwrap_or_default()
                };
                let why = refused
                    .or_else(|| self.error.clone())
                    .unwrap_or_else(|| "no matching waiting terminal could be converted".into());
                call.answer(ToolResult::error(format!(
                    "The session {named} (id {}) works in {} already, but no compatible read-only sub-agent view is \
                     active and its terminals were left unchanged: {why}. Nothing was opened.",
                    id.0,
                    path.display()
                )));
                return Task::none();
            }
        } else {
            // No follow view is wanted. An ordinary session in the folder is
            // still enough; a read-only follow view is not an ordinary shell.
            let ordinary = {
                let s = self.core.state();
                duplicates.iter().find_map(|id| {
                    let tab = s.tab(*id)?;
                    let ordinary = tab
                        .layout
                        .panes()
                        .into_iter()
                        .any(|pane| s.pane(pane).is_some_and(|record| record.follow.is_none()));
                    ordinary.then(|| (*id, session_name(s, tab)))
                })
            };
            if let Some((id, named)) = ordinary {
                call.answer(ToolResult::ok(format!(
                    "The session {named} (id {}) works in {} already. Nothing was opened.",
                    id.0,
                    path.display()
                )));
                return Task::none();
            }
        }
        let s = self.core.state();
        let title = title
            .or(match head {
                Some(Head::Branch(branch)) => Some(branch),
                _ => None,
            })
            .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()));
        let own = terminal.and_then(|pane| s.pane(pane)).map(|p| p.tab).filter(|t| {
            // A session of another project has no place in this one's list.
            s.tab(*t).is_some_and(|t| t.project == project)
        });
        let after = own.map(|own| {
            let ids: Vec<TabId> = s.tabs_of(project).map(|t| t.id).collect();
            let at = ids.iter().position(|t| *t == own).unwrap_or_default();
            let opened_here = |t: &&TabId| **t == own || self.opened_from.get(*t) == Some(&own);
            ids[at..].iter().take_while(opened_here).last().copied().unwrap_or(own)
        });
        // What its sub-agents do there shows, rather than a shell.
        let agent = terminal
            .and_then(|pane| Some(s.pane(pane)?.agent.as_ref()?.kind.label()))
            .or_else(|| follow.as_ref().map(|f| f.agent.label()));
        let follows = follow.is_some();
        let added = Command::AddTab { project, title, working_dir: Some(path.clone()), after, follow };
        let Some(Outcome::Tab(tab)) = self.dispatch(added) else {
            let why = self.error.clone().unwrap_or_default();
            return refused(format!("Could not open a session in {}: {why}", path.display()));
        };
        tracing::info!(%tab, "an agent opened a session in a worktree");
        let s = self.core.state();
        self.opened_from.retain(|t, _| s.tab(*t).is_some());
        if let Some(own) = own {
            self.opened_from.insert(tab, own);
        }
        let named = s.tab(tab).map(|t| session_name(s, t)).unwrap_or_default();
        let where_ = if own.is_some() { ", after yours" } else { "" };
        let shows = if follows {
            " Its terminal shows what your sub-agents do there: each one once it runs a command or opens a file in \
             that folder."
        } else {
            ""
        };
        call.answer(ToolResult::ok(format!(
            "Opened the session {named} (id {}) in {}{where_}. The user sees it in the sessions list, and was \
             told.{shows} When the work there is merged or dropped, remove the worktree with remove_worktree: that \
             closes the session too.",
            tab.0,
            path.display()
        )));
        let folder = path.file_name().map_or_else(|| display_dir(&path), |n| n.to_string_lossy().into_owned());
        // The project on screen had no session: this one shows now.
        let shown = if self.active_tab_id() == Some(tab) { self.after_select() } else { Task::none() };
        // Its branch and changes show in the list.
        Task::batch([self.session_opened(tab, agent, &folder), self.read_git(), shown])
    }
}

impl App {
    /// Looks for the file an agent asked to see, on a thread: its drive may
    /// be slow. It is to open in the agent's own session, where the user
    /// asked for it; an agent started elsewhere gets the visible session.
    fn find_file(&mut self, call: Call, path: PathBuf, line: Option<u32>) -> Task<Message> {
        let Some((tab, root)) = self.opens_in(&call.ancestors, call.host.as_deref()) else {
            call.answer(ToolResult::error(
                "Terminal Rooster has no session to open it in: files open in place of a session's terminals.",
            ));
            return Task::none();
        };
        // A session shows the files of the computer it is on.
        let machine = self.core.tab_machine(tab);
        if machine.host() != call.host.as_deref() {
            let there = |host: Option<&str>| host.map_or_else(|| "this computer".to_owned(), str::to_owned);
            call.answer(ToolResult::error(format!(
                "The session on screen is on {}, and the file on {}: it opens in a session of its own computer. \
                 Start the agent in one of that computer's sessions in Terminal Rooster.",
                there(machine.host()),
                there(call.host.as_deref()),
            )));
            return Task::none();
        }
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(find(&machine, &path, &root));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |found| {
            Message::Mcp(McpMsg::Found(call.clone(), tab, line, found.clone()))
        })
    }

    /// The session a file opens in for the agent with `ancestors`, and the
    /// folder it works in.
    pub(crate) fn opens_in(&self, ancestors: &[u32], host: Option<&str>) -> Option<(TabId, PathBuf)> {
        let s = self.core.state();
        let session = s.tab(self.caller(ancestors, host).or_else(|| self.active_tab_id())?)?;
        Some((session.id, s.tab_working_dir(session)))
    }

    /// Opens the file an agent asked to see, once it was found, as a click
    /// in the Files tab does: in the editor files open in, in place of the
    /// terminals of session `tab`. The keyboard stays where the user has
    /// it: they may be typing, to the agent itself as likely as not.
    fn agent_opens(
        &mut self,
        call: Call,
        tab: TabId,
        line: Option<u32>,
        found: Result<PathBuf, String>,
    ) -> Task<Message> {
        let path = match found {
            Ok(path) => path,
            Err(why) => {
                call.answer(ToolResult::error(why));
                return Task::none();
            }
        };
        let s = self.core.state();
        let Some(session) = s.tab(tab) else {
            call.answer(ToolResult::error("The session it was to open in closed meanwhile."));
            return Task::none();
        };
        // Named as the session has it open, when it does: a file outside
        // the session's folder may be written in more than one way.
        let open = self.editors.get(&tab).and_then(|files| {
            files.open.iter().find(|doc| doc.is_file() && git::same_path(&doc.path, &path)).map(|doc| doc.path.clone())
        });
        let path = open.unwrap_or(path);
        let name = self.file_label(Some(tab), &path);
        let session = session_name(s, session);
        tracing::info!(%tab, at_line = line.is_some(), "an agent opens a file");
        let (doc, reading) = self.open_file_in(tab, path, line);
        let Some(doc) = doc else {
            call.answer(ToolResult::error(self.error.clone().unwrap_or_default()));
            return reading;
        };
        let off_screen = self.active_tab_id() != Some(tab);
        // Answered as the update ends, or once the file is read (see
        // `tell_opened`).
        self.mcp_opening.push(McpOpening { call, doc, name, session, line, off_screen });
        reading
    }

    /// Whether an agent asked for file `doc`, which is still being read.
    pub(crate) fn agent_asked_for(&self, doc: DocId) -> bool {
        self.mcp_opening.iter().any(|opening| opening.doc == doc)
    }

    /// Tells the agents whose files are there to see now that they are.
    /// One still being read, or whose editor is being started, is waited
    /// for; one closed meanwhile is let go of, which tells its agent that
    /// nothing was done. Called after every update.
    pub(crate) fn tell_opened(&mut self) {
        let editors = &self.editors;
        let open = |doc: DocId| editors.values().flat_map(|files| &files.open).find(|d| d.id == doc);
        // It took the place of what was shown before for good.
        self.shown_before.retain(|id, _| open(*id).is_some_and(|doc| doc.is_unopened()));
        self.mcp_opening.retain(|opening| match open(opening.doc) {
            Some(doc) if doc.is_unopened() => true,
            Some(doc) => {
                opening.call.answer(ToolResult::ok(opening.opened(doc.goes_to_lines())));
                false
            }
            None => false,
        });
    }

    /// Tells the agents that asked for file `doc` why it can't be shown.
    pub(crate) fn tell_unopened(&mut self, doc: DocId, why: &str) {
        self.mcp_opening.retain(|opening| {
            if opening.doc == doc {
                opening.call.answer(ToolResult::error(why));
            }
            opening.doc != doc
        });
    }
}

impl McpOpening {
    /// What its agent is told once the file is open, in an editor that
    /// `goes_to_lines` or one that doesn't.
    fn opened(&self, goes_to_lines: bool) -> String {
        let McpOpening { name, session, line, .. } = self;
        let mut opened = match line {
            Some(line) if goes_to_lines => format!("Opened {name} at line {line} in the session {session}."),
            _ => format!("Opened {name} in the session {session}."),
        };
        if line.is_some() && !goes_to_lines {
            opened.push_str(
                " Pictures and media have no lines. An editor other than Neovim or Vim opens a file at its top.",
            );
        }
        if self.off_screen {
            opened.push_str(" That session is not the one on screen: the file shows once the user selects it.");
        }
        opened
    }
}

impl McpRemoval {
    /// Tells the agent how removing the worktree at `path` went.
    pub(crate) fn answer(
        self,
        path: &Path,
        result: &Result<(), String>,
        leftover: bool,
        branch: Option<&(String, Result<(), String>)>,
    ) {
        let mut lines = vec![match result {
            Ok(()) => format!("Removed the worktree {}.", path.display()),
            Err(e) if leftover => {
                format!("git no longer has the worktree {}, but part of its folder is left: {e}", path.display())
            }
            Err(e) => format!("git did not remove the worktree {}: {e}", path.display()),
        }];
        match self.closed.as_slice() {
            [] => {}
            [one] => lines.push(format!("Closed its session {one}.")),
            many => lines.push(format!("Closed its sessions {}.", many.join(", "))),
        }
        match branch {
            Some((name, Ok(()))) => lines.push(format!("Deleted the branch {name}.")),
            Some((name, Err(e))) => lines.push(format!("Did not delete the branch {name}: {e}")),
            // Only said when the worktree went.
            None if result.is_ok() => lines.extend(self.kept),
            None => {}
        }
        let text = lines.join(" ");
        self.call.answer(if result.is_ok() { ToolResult::ok(text) } else { ToolResult::error(text) });
    }
}

/// Does an agent's `work` on what is said of a project's code, on a thread:
/// it reads the files that names. The map hears of it from the disk.
fn on_code(call: Call, work: impl FnOnce() -> Result<String, String> + Send + 'static) {
    if call.host.is_some() {
        return call.answer(ToolResult::error(NO_REMOTE_MAP));
    }
    std::thread::spawn(move || {
        call.answer(match work() {
            Ok(done) => ToolResult::ok(done),
            Err(why) => ToolResult::error(why),
        });
    });
}

pub(crate) const NO_REMOTE_MAP: &str = "Projects on another computer have no code map yet.";

/// The program agents start as their MCP server, with the argument `mcp`.
///
/// On Windows it is a copy of this executable in the data folder, which
/// agents can keep running while this one is updated or rebuilt (see
/// [`termroost_core::mcp::keep_copy`]).
fn server_exe(data_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| tracing::warn!(error = %e, "can't find this executable")).ok()?;
    #[cfg(windows)]
    let exe = termroost_core::mcp::keep_copy(&exe, &data_dir.join("mcp")).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "can't copy this executable for agents; they run the original");
        exe
    });
    #[cfg(not(windows))]
    let _ = data_dir;
    Some(exe)
}

/// The file at `path` for a session working in `root` to open, named as
/// the session names its files (see [`as_listed`]), or why there is none to
/// open. An editor given a path with nothing at it would start a new file
/// there. Blocks on the disk.
fn find(machine: &Machine, path: &Path, root: &Path) -> Result<PathBuf, String> {
    let shown = path.display();
    match machine.metadata(path) {
        Ok(meta) if meta.is_file => Ok(as_listed(machine, path, root)),
        Ok(_) if machine.are_dirs(&[path.to_path_buf()]) == Some(vec![true]) => {
            Err(format!("{shown} is a folder, not a file."))
        }
        Ok(_) => Err(format!("{shown} is not a file.")),
        Err(FsError::NotFound) => Err(format!("There is no file {shown}.")),
        Err(e) => Err(format!("Can't read {shown}: {e}")),
    }
}

/// The file at `path` as the Files tab of a session working in `root`
/// names it: under `root` as that is written, by whichever way the agent
/// came to it (through a link to the folder, with `..` in the path, in
/// other letter case on Windows). The same file opened from either then is
/// one open file. A file outside `root` keeps its path. Blocks on the disk.
fn as_listed(machine: &Machine, path: &Path, root: &Path) -> PathBuf {
    let plain = !path.components().any(|part| part == Component::ParentDir);
    // (A host's links aren't followed from here: the path stays as given.)
    if plain && path.starts_with(root) || machine.is_remote() {
        return path.to_path_buf();
    }
    let (Ok(real), Ok(real_root)) = (path.canonicalize(), root.canonicalize()) else { return path.to_path_buf() };
    match real.strip_prefix(&real_root) {
        Ok(inside) if !inside.as_os_str().is_empty() => root.join(inside),
        _ => path.to_path_buf(),
    }
}

/// Whether two follow views read the same agent's session in the same folder.
fn same_follow(existing: &Follow, wanted: &Follow) -> bool {
    existing.agent == wanted.agent
        && existing.session == wanted.session
        && git::same_path(&existing.folder, &wanted.folder)
}

/// "agents (TermRoost)".
pub(crate) fn session_name(s: &AppState, t: &Tab) -> String {
    match s.project(t.project) {
        Some(p) => format!("{} ({})", t.title, p.name),
        None => t.title.clone(),
    }
}

/// Whether `path` is a folder of a linked worktree of the repository the
/// project `name` is in (its folder: `root`), and what that worktree has
/// checked out. Blocks on git.
fn look(machine: &Machine, path: &Path, root: &Path, name: &str) -> Result<Option<Head>, String> {
    let shown = path.display();
    match machine.are_dirs(&[path.to_path_buf()]).as_deref() {
        Some([true]) => {}
        Some(_) => return Err(format!("There is no folder {shown}.")),
        None => return Err(format!("Terminal Rooster isn't connected to the computer {shown} is on.")),
    }
    let repo = machine.repo_of(path).ok_or_else(|| format!("{shown} is not in a git repository."))?;
    if !repo.is_linked() {
        return Err(format!(
            "{shown} is in the repository's main working tree, not in a linked worktree. The project's own sessions \
             work there."
        ));
    }
    let Some(projects) = machine.repo_of(root) else {
        return Err(format!("The project {name} is not in a git repository, so it has no worktrees."));
    };
    if !git::same_path(&projects.common_dir, &repo.common_dir) {
        return Err(format!("{shown} is a worktree of another repository than the project {name}'s."));
    }
    Ok(repo.head())
}

/// Whether the worktree at `path` may go, as the Remove dialog would let it,
/// and what goes with it; `None` when its folder was deleted already.
/// `shells`: the terminals' shells, whose programs stop with their
/// sessions. Blocks on git.
fn check(
    machine: &Machine,
    path: &Path,
    discard: bool,
    choice: BranchChoice,
    shells: &[u32],
) -> Result<Option<Box<Checked>>, String> {
    let shown = path.display();
    match machine.are_dirs(&[path.to_path_buf()]).as_deref() {
        Some([true]) => {}
        Some(_) => return deleted(machine, path).map(|()| None),
        None => return Err(format!("Terminal Rooster isn't connected to the computer {shown} is on.")),
    }
    let repo = machine.repo_of(path).ok_or_else(|| format!("{shown} is not in a git repository."))?;
    if !git::same_path(&repo.worktree, path) {
        return Err(format!("{shown} is inside the worktree {}. Give its top folder.", repo.worktree.display()));
    }
    if !repo.is_linked() {
        return Err(format!("{shown} is the repository's main working tree, which isn't removed."));
    }
    match repo.changes(path) {
        Ok(n) if n > 0 && !discard => {
            let s = if n == 1 { "" } else { "s" };
            return Err(format!(
                "It has {n} uncommitted change{s}: edited files, or new files git does not ignore. Commit them, or \
                 call again with discard_changes to delete them."
            ));
        }
        // When git can't count them, it checks again as it removes.
        _ => {}
    }
    // (A host's other programs aren't looked for: git says if they keep it.)
    let others = if machine.is_remote() { Vec::new() } else { detect::processes_in(path, shells) };
    if !others.is_empty() {
        return Err(format!(
            "Programs outside Terminal Rooster's terminals work in it, and it can't be deleted while they run: {}. \
             Stop them first.",
            program_list(others.iter().map(|p| p.name.as_str()))
        ));
    }
    let head = repo.head();
    let (branch, kept) = match &head {
        Some(Head::Branch(name)) => branch_fate(name, repo.branch_standing(name), choice),
        _ => (None, None),
    };
    Ok(Some(Box::new(Checked { repo, head, discard, branch, kept })))
}

/// Whether `path`, which is no folder, was deleted, rather than out of
/// reach for now: a drive or share that dropped out, a folder that can't be
/// read. The folder it was in must be there to tell. Blocks on the disk.
fn deleted(machine: &Machine, path: &Path) -> Result<(), String> {
    let shown = path.display();
    let Some(parent) = path.parent() else { return Err(format!("There is no folder {shown}.")) };
    if !matches!(machine.are_dirs(&[parent.to_path_buf()]).as_deref(), Some([true])) {
        return Err(format!("There is no folder {shown}, nor {}.", parent.display()));
    }
    // A host says only whether it is a folder.
    if machine.is_remote() {
        return Ok(());
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Can't read {shown}: {e}")),
        Ok(_) => Err(format!("{shown} is not a folder.")),
    }
}

/// Whether the worktree's branch `name` goes too (at the commit it was
/// looked up at), or why it stays.
fn branch_fate(
    name: &str,
    standing: Result<BranchStanding, String>,
    choice: BranchChoice,
) -> (Option<(Branch, String)>, Option<String>) {
    let s = match standing {
        Ok(s) => s,
        Err(e) => return (None, Some(format!("Kept the branch {name}: could not check it: {e}"))),
    };
    let keep = |why: String| (None, Some(format!("Kept the branch {name}{why}.")));
    if s.kept {
        return keep(": it is marked main or Keep in Terminal Rooster".to_owned());
    }
    match (choice, s.unmerged) {
        (BranchChoice::Keep, _) => keep(String::new()),
        (BranchChoice::Delete, _) | (BranchChoice::DeleteIfMerged, Some(0)) => {
            (Some((Branch { remote: None, name: name.to_owned() }, s.commit)), None)
        }
        (BranchChoice::DeleteIfMerged, Some(n)) => keep(format!(": it has {}", unmerged_label(n, &s.mains))),
        (BranchChoice::DeleteIfMerged, None) => {
            keep(": there is no main branch to tell whether it is merged".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::{Config, Core};

    use super::*;
    use crate::editor::{DocKind, EditorMsg, FileEditor, OpenAs, OpenFile, disk, picture};
    use crate::notify::{About, Level};
    use crate::side_panel::SideTab;

    /// An app with a project in each of the folders `dir/<name>`, each with
    /// a session whose terminal runs a program that only waits.
    fn app_with(dir: &Path, names: &[&str]) -> (App, Vec<ProjectId>) {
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
        let waits = if cfg!(windows) { "cmd /c more" } else { "sh -c \"exec cat\"" };
        core.dispatch(Command::SetDefaultShell(Some(waits.into()))).unwrap();
        let projects = names
            .iter()
            .map(|name| {
                let root = dir.join(name);
                std::fs::create_dir_all(&root).unwrap();
                let created =
                    Command::CreateProject { name: (*name).into(), working_dir: root, shell: None, host: None };
                let Ok(Outcome::Project(p)) = core.dispatch(created) else { panic!("no project") };
                p
            })
            .collect();
        (App::new(core, None).0, projects)
    }

    /// The session of `project`, and what the MCP server of an agent
    /// running in its terminal has above it.
    fn session_of(app: &App, project: ProjectId) -> (TabId, Vec<u32>) {
        let s = app.core.state();
        let tab = s.tabs_of(project).next().expect("a session").id;
        let pane = s.panes.values().find(|p| p.tab == tab).expect("a terminal").id;
        let terminal = app.core.terminal(pane).expect("started");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let shell = loop {
            if let Some(pid) = terminal.shell_pid() {
                break pid;
            }
            assert!(std::time::Instant::now() < until, "a shell");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        // The agent, then the shell it was started from. No process has these ids.
        (tab, vec![u32::MAX, u32::MAX - 1, shell])
    }

    /// An agent with `ancestors` asks to see `path`, which is looked for as
    /// the thread would. Returns where its answer arrives.
    fn asks_for(
        app: &mut App,
        path: &Path,
        line: Option<u32>,
        ancestors: &[u32],
    ) -> async_channel::Receiver<ToolResult> {
        let (msg, answered) = asking_for(app, path, line, ancestors);
        let _ = app.update(msg);
        answered
    }

    /// [`asks_for`], for a file a terminal editor opens: it is looked for,
    /// and answered.
    fn asks_for_in_an_editor(app: &mut App, path: &Path, line: Option<u32>, ancestors: &[u32]) -> ToolResult {
        let (msg, answered) = asking_for(app, path, line, ancestors);
        crate::run_through(app, msg);
        // Its terminal says how starting it went.
        let events = app.core.events();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if let Ok(answer) = answered.try_recv() {
                return answer;
            }
            assert!(std::time::Instant::now() < until, "no answer");
            match events.try_recv() {
                Ok(event) => crate::run_through(app, Message::Core(event)),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }

    fn asking_for(
        app: &App,
        path: &Path,
        line: Option<u32>,
        ancestors: &[u32],
    ) -> (Message, async_channel::Receiver<ToolResult>) {
        let (call, answered) = Call::new(Tool::OpenFile { path: path.into(), line }, ancestors.to_vec());
        let msg = match app.opens_in(ancestors, None) {
            Some((tab, root)) => McpMsg::Found(call, tab, line, find(&Machine::Local, path, &root)),
            // Answered at once.
            None => McpMsg::Call(call),
        };
        (Message::Mcp(msg), answered)
    }

    /// The file shown in session `tab`, read as the thread would read it.
    fn read_shown(app: &mut App, tab: TabId) -> DocId {
        let files = &app.editors[&tab];
        let doc = files.open.iter().find(|d| Some(d.id) == files.shown).expect("a file is shown");
        let (id, path) = (doc.id, doc.path.clone());
        let read = match picture::kind_of(&path) {
            Some(_) => EditorMsg::PictureLoaded(id, picture::read(&termroost_core::Machine::Local, &path)),
            None => EditorMsg::Loaded(id, disk::read(&termroost_core::Machine::Local, &path)),
        };
        let _ = app.update(Message::Editor(read));
        id
    }

    #[test]
    fn an_agent_shows_a_file_in_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let main = dir.path().join("a").join("src").join("main.rs");
        let notes = dir.path().join("b").join("notes.md");
        let other = dir.path().join("b").join("other.md");
        std::fs::create_dir_all(main.parent().unwrap()).unwrap();
        for file in [&main, &notes, &other] {
            std::fs::write(file, "one\ntwo\nthree\n").unwrap();
        }
        let _ = app.update(Message::SelectProject(a));
        let (in_a, from_a) = session_of(&app, a);
        let (in_b, from_b) = session_of(&app, b);
        let name = |app: &App, tab| {
            let s = app.core.state();
            session_name(s, s.tab(tab).unwrap())
        };
        assert_eq!(app.active_tab_id(), Some(in_a));

        // Asked for from the session on screen, its path written the long
        // way: answered once it is read, and named as the Files tab has it.
        let dotted = main.parent().unwrap().join("..").join("src").join("main.rs");
        let answered = asks_for(&mut app, &dotted, Some(2), &from_a);
        assert!(answered.try_recv().is_err(), "it is still being read");
        let doc = read_shown(&mut app, in_a);
        let opened = format!("Opened src/main.rs at line 2 in the session {}.", name(&app, in_a));
        assert_eq!(answered.try_recv().unwrap(), ToolResult::ok(opened));
        assert!(app.go_to.is_empty(), "sent to the line");
        assert_eq!(app.editors[&in_a].open[0].path.as_os_str(), main.as_os_str());

        // Open already: shown again, at once, and a click in the Files tab
        // finds the same open file.
        let _ = app.update(Message::Editor(EditorMsg::Show(None)));
        let answered = asks_for(&mut app, &main, None, &from_a);
        let opened = format!("Opened src/main.rs in the session {}.", name(&app, in_a));
        assert_eq!(answered.try_recv().unwrap(), ToolResult::ok(opened));
        let _ = app.open_file(main.clone());
        let files = &app.editors[&in_a];
        assert_eq!((files.open.len(), files.shown), (1, Some(doc)));

        // Asked for by the agent of a session that is not on screen: the
        // user is left where they are, and the file waits there.
        let answered = asks_for(&mut app, &notes, Some(3), &from_b);
        assert_eq!(app.active_tab_id(), Some(in_a));
        let waiting = read_shown(&mut app, in_b);
        let opened = format!(
            "Opened notes.md at line 3 in the session {}. That session is not the one on screen: the file shows \
             once the user selects it.",
            name(&app, in_b)
        );
        assert_eq!(answered.try_recv().unwrap(), ToolResult::ok(opened));
        assert_eq!(app.go_to.get(&waiting), Some(&3), "the built-in editor goes to a line on screen only");
        let _ = app.update(Message::SelectProject(b));
        assert!(app.go_to.is_empty(), "sent to the line as it comes on screen");

        // An agent started outside the terminals: the session on screen.
        let answered = asks_for(&mut app, &main, None, &[u32::MAX]);
        let _ = read_shown(&mut app, in_b);
        let opened = answered.try_recv().unwrap();
        assert!(!opened.is_error && opened.text.ends_with(&format!(" in the session {}.", name(&app, in_b))));
        assert_eq!((app.editors[&in_a].open.len(), app.editors[&in_b].open.len()), (1, 2));
    }

    #[test]
    fn a_line_that_waited_gives_way_to_where_the_user_goes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let notes = dir.path().join("b").join("notes.md");
        let other = dir.path().join("b").join("other.md");
        for file in [&notes, &other] {
            std::fs::write(file, "one\ntwo\nthree\n").unwrap();
        }
        let _ = app.update(Message::SelectProject(a));
        let (in_b, from_b) = session_of(&app, b);

        // Two files opened off screen: the first waits behind the second.
        let _ = asks_for(&mut app, &notes, Some(3), &from_b);
        let waiting = read_shown(&mut app, in_b);
        let _ = asks_for(&mut app, &other, None, &from_b);
        let _ = read_shown(&mut app, in_b);
        let _ = app.update(Message::SelectProject(b));
        assert_eq!(app.go_to.get(&waiting), Some(&3), "it is not the file on screen yet");

        // The user goes to another of its lines, as from a search.
        let _ = app.open_file_at(notes.clone(), Some(1));
        assert!(app.go_to.is_empty(), "the line it waited for would win otherwise");
        assert_eq!(app.editors[&in_b].shown, Some(waiting));
    }

    #[test]
    fn a_line_waits_while_settings_are_open() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a"]);
        let file = dir.path().join("a").join("a.rs");
        std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
        let (tab, from) = session_of(&app, projects[0]);
        let _ = app.update(Message::OpenSettings);
        let answered = asks_for(&mut app, &file, Some(3), &from);
        let doc = read_shown(&mut app, tab);
        assert!(!answered.try_recv().unwrap().is_error);
        assert_eq!(app.go_to.get(&doc), Some(&3), "the editor is not laid out behind the settings");
        let _ = app.update(Message::CloseSettings);
        assert!(app.go_to.is_empty());
    }

    #[test]
    fn an_agent_hears_what_can_not_be_shown() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a"]);
        let root = dir.path().join("a");
        let (tab, from) = session_of(&app, projects[0]);
        let open = |app: &App| app.editors.get(&tab).map_or(0, |files| files.open.len());

        // Not there, or not a file: nothing opens.
        let missing = root.join("gone.rs");
        let refused = asks_for(&mut app, &missing, Some(4), &from).try_recv().unwrap();
        assert_eq!(refused, ToolResult::error(format!("There is no file {}.", missing.display())));
        let refused = asks_for(&mut app, &root, None, &from).try_recv().unwrap();
        assert_eq!(refused, ToolResult::error(format!("{} is a folder, not a file.", root.display())));
        assert_eq!(open(&app), 0);

        // Not text: said once it was read, as the banner says it. The
        // terminals are back, not the file open beside them.
        let text = root.join("a.rs");
        std::fs::write(&text, "x\n").unwrap();
        let _ = asks_for(&mut app, &text, None, &from);
        let beside = read_shown(&mut app, tab);
        let _ = app.update(Message::Editor(EditorMsg::Show(None)));
        let blob = root.join("blob.bin");
        std::fs::write(&blob, [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
        let answered = asks_for(&mut app, &blob, None, &from);
        read_shown(&mut app, tab);
        let refused = answered.try_recv().unwrap();
        assert!(refused.is_error && refused.text.starts_with("Can't open blob.bin: "), "{refused:?}");
        assert_eq!(app.error.take(), Some(refused.text));
        assert_eq!((open(&app), app.editors[&tab].shown), (1, None));
        assert!(app.shown_before.is_empty());

        // Closed while it was read: let go of, which says nothing was done.
        let _ = app.update(Message::Editor(EditorMsg::Show(Some(beside))));
        let late = root.join("b.rs");
        std::fs::write(&late, "x\n").unwrap();
        let answered = asks_for(&mut app, &late, None, &from);
        let doc = app.editors[&tab].shown.unwrap();
        let _ = app.update(Message::Editor(EditorMsg::Close(doc)));
        assert!(answered.is_closed() && answered.is_empty());
        assert!(app.mcp_opening.is_empty());
        assert_eq!(app.editors[&tab].shown, Some(beside), "what it took the place of is back");
        let _ = app.update(Message::Editor(EditorMsg::Discard(vec![beside])));

        // An editor that does not start.
        app.prefs.file_editor = FileEditor::Terminal;
        app.prefs.editor_command = "no-such-editor-anywhere".into();
        let refused = asks_for_in_an_editor(&mut app, &text, None, &from);
        assert!(refused.is_error && refused.text.contains("no-such-editor-anywhere"), "{refused:?}");
        assert_eq!(open(&app), 0);

        // One that is found, but can't be run: what was shown is back.
        if cfg!(unix) {
            let script = dir.path().join("not-executable.sh");
            std::fs::write(&script, "").unwrap();
            std::fs::write(root.join("c.rs"), "x\n").unwrap();
            app.prefs.file_editor = FileEditor::Builtin;
            let _ = asks_for(&mut app, &text, None, &from);
            read_shown(&mut app, tab);
            let _ = app.update(Message::Editor(EditorMsg::Show(None)));
            app.prefs.file_editor = FileEditor::Terminal;
            app.prefs.editor_command = script.display().to_string();
            let refused = asks_for_in_an_editor(&mut app, &root.join("c.rs"), None, &from);
            assert!(refused.is_error && refused.text.contains("not-executable.sh"), "{refused:?}");
            assert_eq!((open(&app), app.editors[&tab].shown), (1, None), "the terminals, not the other file");
            assert!(app.shown_before.is_empty());
            let left = app.editors[&tab].open[0].id;
            let _ = app.update(Message::Editor(EditorMsg::Discard(vec![left])));
            app.prefs.editor_command = "no-such-editor-anywhere".into();
        }

        // Nor does it for a picture that can't be drawn, which would open
        // as text.
        let drawing = root.join("drawing.svg");
        std::fs::write(&drawing, "<svg").unwrap();
        let refused = asks_for_in_an_editor(&mut app, &drawing, None, &from);
        assert!(refused.is_error && refused.text.contains("no-such-editor-anywhere"), "{refused:?}");
        assert_eq!(open(&app), 0);

        // Nor for a file kept open from before a restart.
        let kept = DocId::of(900);
        let files = app.editors.entry(tab).or_default();
        files.open.push(OpenFile { id: kept, path: text.clone(), kind: DocKind::Restored(OpenAs::Terminal) });
        let refused = asks_for_in_an_editor(&mut app, &text, None, &from);
        assert!(refused.is_error && refused.text.contains("no-such-editor-anywhere"), "{refused:?}");
        assert_eq!(open(&app), 0);

        // No session to open it in.
        let (mut empty, _) = app_with(&dir.path().join("empty"), &[]);
        let refused = asks_for(&mut empty, &text, None, &from).try_recv().unwrap();
        assert!(refused.is_error && refused.text.starts_with("Terminal Rooster has no session"), "{refused:?}");
    }

    #[test]
    fn an_agent_hears_when_the_line_is_not_gone_to() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a"]);
        let root = dir.path().join("a");
        let (tab, from) = session_of(&app, projects[0]);
        let not_at = " Pictures and media have no lines. An editor other than Neovim or Vim opens a file at its top.";

        let drawing = root.join("drawing.svg");
        std::fs::write(&drawing, r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"/>"#).unwrap();
        let answered = asks_for(&mut app, &drawing, Some(12), &from);
        read_shown(&mut app, tab);
        let opened = answered.try_recv().unwrap();
        assert!(!opened.is_error, "{opened:?}");
        assert!(opened.text.starts_with("Opened drawing.svg in the session ") && opened.text.ends_with(not_at));

        // An editor command of the user's own, which ends right away here.
        if cfg!(unix) {
            let text = root.join("a.rs");
            std::fs::write(&text, "x\n").unwrap();
            app.prefs.file_editor = FileEditor::Terminal;
            app.prefs.editor_command = "cat".into();
            let opened = asks_for_in_an_editor(&mut app, &text, Some(3), &from);
            assert!(!opened.is_error, "{opened:?}");
            assert!(opened.text.starts_with("Opened a.rs in the session ") && opened.text.ends_with(not_at));
        }
    }

    /// An agent with `ancestors` calls `tool`, which is answered at once.
    fn calls(app: &mut App, tool: Tool, ancestors: &[u32]) -> ToolResult {
        let (call, answered) = Call::new(tool, ancestors.to_vec());
        let _ = app.update(Message::Mcp(McpMsg::Call(call)));
        answered.try_recv().expect("answered at once")
    }

    fn add_task(title: &str, project: Option<ProjectId>) -> Tool {
        Tool::AddTask { title: title.into(), project }
    }

    #[test]
    fn agents_are_told_to_use_the_tools_on_their_own_once_the_user_asks() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with(dir.path(), &["a"]);
        assert!(!app.prefs.mcp_instructive, "off at first");
        assert_eq!(calls(&mut app, Tool::Guidance, &[]), Guidance::Plain.answer());
        let _ = app.update(Message::Mcp(McpMsg::Instructive(true)));
        assert!(app.prefs.mcp_instructive);
        assert_eq!(calls(&mut app, Tool::Guidance, &[]), Guidance::Instructive.answer());
    }

    #[test]
    fn an_agent_adds_a_task_to_its_project_or_the_one_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let _ = app.update(Message::SelectProject(a));
        let (_, from_b) = session_of(&app, b);
        let titles =
            |app: &App, project| app.core.state().tasks_of(project).map(|t| t.title.clone()).collect::<Vec<_>>();

        // No project named: the one its session is in, which is not the
        // one on screen here. A pop-up says so (the terminal here runs no
        // agent to name).
        let added = calls(&mut app, add_task("Fix the build", None), &from_b);
        assert_eq!(added, ToolResult::ok("Added the task to the project b."));
        assert_eq!((titles(&app, a), titles(&app, b)), (Vec::new(), vec!["Fix the build".to_owned()]));
        assert_eq!(popped_up(&app), ["An agent added a task: Fix the build (Tasks · b)"]);
        let task = &app.core.state().tasks[0];
        assert_eq!((task.tab, task.done), (None, false), "to do, and linked to no session");
        assert_eq!(app.toasts[0].about, About::Task { project: b, task: Some(task.id) });

        // A project named: that one, whoever asks. It goes below the tasks
        // the list has. Its pop-up takes the place of the project's last,
        // and names it by its first line; the bell's list keeps both.
        let docs = "Write the docs\n\n- the tools\n- other computers";
        let added = calls(&mut app, add_task(docs, Some(b)), &[u32::MAX]);
        assert_eq!(added, ToolResult::ok("Added the task to the project b."));
        assert_eq!(titles(&app, b), ["Fix the build", docs]);
        assert_eq!(popped_up(&app), ["An agent added a task: Write the docs… (Tasks · b)"]);
        assert_eq!((app.inbox.entries().count(), app.inbox.unread()), (2, 2));

        // Another project than its own, and a long line.
        let long = "x".repeat(200);
        let added = calls(&mut app, add_task(&long, Some(a)), &from_b);
        assert_eq!(added, ToolResult::ok("Added the task to the project a."));
        assert_eq!(titles(&app, a), [long]);
        let cut = format!("An agent added a task: {}… (Tasks · a)", "x".repeat(79));
        assert_eq!(popped_up(&app), ["An agent added a task: Write the docs… (Tasks · b)".to_owned(), cut]);
        assert!(app.notice.is_none() && app.error.is_none(), "no banner moves the terminals");
    }

    /// What the pop-ups say, the oldest first: "headline: detail (place)".
    fn popped_up(app: &App) -> Vec<String> {
        let said = |t: &crate::notify::Toast| {
            format!("{}: {} ({})", t.notice.headline, t.notice.detail.as_deref().unwrap_or_default(), t.place)
        };
        app.toasts.iter().map(said).collect()
    }

    #[test]
    fn an_added_task_is_told_as_loudly_as_what_agents_do() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a"]);
        let (_, from) = session_of(&app, projects[0]);

        // Subtle: in the list under the bell only.
        app.prefs.notify_agents = Level::Subtle;
        let added = calls(&mut app, add_task("Fix the build", None), &from);
        assert!(!added.is_error, "{added:?}");
        assert_eq!((app.toasts.len(), app.inbox.unread()), (0, 1));

        // Off: added all the same, and said nowhere.
        app.prefs.notify_agents = Level::Off;
        let added = calls(&mut app, add_task("Write the docs", None), &from);
        assert!(!added.is_error, "{added:?}");
        assert_eq!(app.core.state().tasks.len(), 2);
        assert_eq!((app.toasts.len(), app.inbox.entries().count()), (0, 1));

        // Prominent: the pop-up too. Dismissed, it is seen in the list.
        app.prefs.notify_agents = Level::Prominent;
        let _ = calls(&mut app, add_task("Ship it", None), &from);
        assert_eq!((app.toasts.len(), app.inbox.unread()), (1, 2));
        let _ = app.update(Message::DismissToast(app.toasts[0].entry));
        assert_eq!((app.toasts.len(), app.inbox.unread(), app.inbox.entries().count()), (0, 1, 2));

        // A task that is deleted takes what was said of it along.
        let _ = calls(&mut app, add_task("Rest", None), &from);
        let About::Task { task: Some(task), .. } = app.toasts[0].about else { panic!("about a task") };
        let _ = app.update(Message::DeleteTask(task));
        assert_eq!((app.toasts.len(), app.inbox.entries().count()), (0, 2));
    }

    #[test]
    fn a_tasks_notification_shows_the_tasks_of_its_project() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let (in_b, from_b) = session_of(&app, b);
        // A second session in b, which is the one b shows from here on.
        let more = Command::CreateTab { project: b, title: None, working_dir: None };
        app.dispatch(more).expect("a session");
        let other = app.active_tab_id().expect("on screen");
        assert_ne!(other, in_b);
        let _ = app.update(Message::SelectProject(a));
        let _ = app.update(Message::ClosePanel);
        let shows_tasks = |app: &App| app.prefs.panel_open && app.shown_side_tab() == SideTab::Tasks;

        // "Show" on the pop-up, its entry under the bell, a click on the
        // desktop notification: the project, with its tasks.
        let _ = calls(&mut app, add_task("Fix the build", None), &from_b);
        let _ = app.update(Message::ShowNotified(app.toasts[0].about));
        assert_eq!(app.core.state().selected_project, Some(b));
        assert_eq!(app.active_tab_id(), Some(other), "the session b showed last");
        assert!(shows_tasks(&app));
        assert!(app.toasts.is_empty());
        assert_eq!((app.inbox.unread(), app.inbox.entries().count()), (0, 1), "seen, and kept");

        // A task linked to the agent's session ("This session only" was
        // checked as it was added): in that session, where the tab lists it.
        let _ = app.update(Message::SelectProject(a));
        app.prefs.tasks_this_tab_only = true;
        let _ = calls(&mut app, add_task("Tidy up", None), &from_b);
        let _ = app.update(Message::ShowNotified(app.toasts[0].about));
        assert_eq!(app.active_tab_id(), Some(in_b));
        assert!(app.prefs.tasks_this_tab_only && shows_tasks(&app));

        // One linked to no session would not be listed while only the
        // session's are: all of the project's are listed, then.
        let _ = app.update(Message::SelectProject(a));
        let _ = calls(&mut app, add_task("Ship it", Some(b)), &[u32::MAX]);
        let _ = app.update(Message::ShowNotified(app.toasts[0].about));
        assert_eq!(app.core.state().selected_project, Some(b));
        assert!(!app.prefs.tasks_this_tab_only && shows_tasks(&app));

        // Its entry under the bell, pressed after the task was deleted or
        // its project archived, is gone by then: nothing happens.
        let _ = app.update(Message::SelectProject(a));
        let gone = About::Task { project: b, task: Some(TaskId(i64::MAX)) };
        let _ = app.update(Message::ShowNotified(gone));
        assert_eq!(app.core.state().selected_project, Some(a));
    }

    #[test]
    fn a_task_is_linked_as_one_typed_in_its_session_would_be() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let (in_b, from_b) = session_of(&app, b);
        let link =
            |app: &App, title: &str| app.core.state().tasks.iter().find(|t| t.title == title).expect("added").tab;

        // "This session only" lists the tasks linked to the session on
        // screen, and links what is typed there to it: so is what the
        // agent of a session adds, or the list would not show it.
        app.prefs.tasks_this_tab_only = true;
        let _ = calls(&mut app, add_task("Fix the build", None), &from_b);
        assert_eq!(link(&app, "Fix the build"), Some(in_b));
        let _ = calls(&mut app, add_task("Tidy up", Some(b)), &from_b);
        assert_eq!(link(&app, "Tidy up"), Some(in_b));

        // Not one for another project, whose sessions are not the
        // agent's, nor one from outside the terminals.
        let added = calls(&mut app, add_task("Write the docs", Some(a)), &from_b);
        assert_eq!(added, ToolResult::ok("Added the task to the project a."));
        assert_eq!(link(&app, "Write the docs"), None);
        let _ = calls(&mut app, add_task("Ship it", Some(b)), &[u32::MAX]);
        assert_eq!(link(&app, "Ship it"), None);

        // Unchecked: linked to none, as before.
        app.prefs.tasks_this_tab_only = false;
        let _ = calls(&mut app, add_task("Rest", None), &from_b);
        assert_eq!(link(&app, "Rest"), None);
        assert!(app.error.is_none());
    }

    #[test]
    fn a_task_is_added_to_listed_projects_only() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let b = projects[1];

        // An agent started outside the terminals has no project of its
        // own: not the one on screen.
        let refused = calls(&mut app, add_task("Fix the build", None), &[u32::MAX]);
        assert!(
            refused.is_error && refused.text.ends_with("Give project: list_projects gives the ids."),
            "{refused:?}"
        );

        let nowhere = ProjectId(b.0 + 1000);
        let refused = calls(&mut app, add_task("Fix the build", Some(nowhere)), &[]);
        let no_project = format!("There is no project {nowhere}. list_projects gives their ids.");
        assert_eq!(refused, ToolResult::error(no_project));

        app.dispatch(Command::ArchiveProject(b)).expect("archived");
        let refused = calls(&mut app, add_task("Fix the build", Some(b)), &[]);
        let archived = "The project b is archived: it takes tasks once the user restores it.";
        assert_eq!(refused, ToolResult::error(archived));

        let s = app.core.state();
        assert!(s.tasks.is_empty() && s.archived(b).is_some_and(|a| a.tasks.is_empty()));
        assert!(app.toasts.is_empty() && app.inbox.is_empty() && app.error.is_none());
    }

    /// The tasks `list_tasks` gives, as `(title, done, linked to, yours)`.
    fn listed_tasks(listed: &ToolResult) -> Vec<(String, bool, Option<i64>, bool)> {
        assert!(!listed.is_error, "{listed:?}");
        let listed: Value = serde_json::from_str(&listed.text).unwrap();
        let task = |t: &Value| {
            let title = t["title"].as_str().unwrap().to_owned();
            (title, t["done"].as_bool().unwrap(), t["session"]["id"].as_i64(), t["yours"] == json!(true))
        };
        listed["tasks"].as_array().unwrap().iter().map(task).collect()
    }

    /// The id of the task called `title`.
    fn task_called(app: &App, title: &str) -> TaskId {
        app.core.state().tasks.iter().find(|t| t.title == title).expect("there").id
    }

    #[test]
    fn an_agent_lists_checks_off_and_removes_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let _ = app.update(Message::SelectProject(a));
        let (in_b, from_b) = session_of(&app, b);
        for title in ["Fix the build", "Write the docs"] {
            let _ = calls(&mut app, add_task(title, None), &from_b);
        }
        let _ = calls(&mut app, add_task("Ship it", Some(a)), &from_b);
        app.prefs.tasks_this_tab_only = true;
        let _ = calls(&mut app, add_task("Tidy up", None), &from_b);

        // Its own project's, in the list's order, with the one linked to
        // its session marked; or the project named.
        let listed = calls(&mut app, Tool::ListTasks { project: None }, &from_b);
        let task = |title: &str, done, linked: Option<TabId>| (title.to_owned(), done, linked.map(|t| t.0), false);
        let mine = |title: &str| (title.to_owned(), false, Some(in_b.0), true);
        let open = [task("Fix the build", false, None), task("Write the docs", false, None), mine("Tidy up")];
        assert_eq!(listed_tasks(&listed), open);
        let named: Value = serde_json::from_str(&listed.text).unwrap();
        assert_eq!(named["project"], "b");
        let listed = calls(&mut app, Tool::ListTasks { project: Some(a) }, &[u32::MAX]);
        assert_eq!(listed_tasks(&listed), [task("Ship it", false, None)]);

        // Checked off, as with its box: it stays on the list, done, and the
        // user is told as of a task added.
        let fix = task_called(&app, "Fix the build");
        let checked = calls(&mut app, Tool::CheckTask { task: fix, done: true }, &from_b);
        assert_eq!(checked, ToolResult::ok("Checked off the task on the list of the project b."));
        let listed = calls(&mut app, Tool::ListTasks { project: Some(b) }, &[u32::MAX]);
        assert_eq!(listed_tasks(&listed)[0], task("Fix the build", true, None));
        assert!(app.core.state().task(fix).is_some_and(|t| t.done && t.completed_at.is_some()));
        assert_eq!(popped_up(&app).last().unwrap(), "An agent checked off a task: Fix the build (Tasks · b)");
        assert_eq!(app.toasts.last().unwrap().about, About::Task { project: b, task: Some(fix) });

        // Again: nothing changes, and nothing is said.
        let said = app.inbox.entries().count();
        let again = calls(&mut app, Tool::CheckTask { task: fix, done: true }, &from_b);
        assert_eq!(again, ToolResult::ok("The task was checked off already, on the list of the project b."));
        assert_eq!(app.inbox.entries().count(), said);

        // Put back to do.
        let back = calls(&mut app, Tool::CheckTask { task: fix, done: false }, &from_b);
        assert_eq!(back, ToolResult::ok("Put back to do the task on the list of the project b."));
        assert!(app.core.state().task(fix).is_some_and(|t| !t.done && t.completed_at.is_none()));
        assert_eq!(popped_up(&app).last().unwrap(), "An agent unchecked a task: Fix the build (Tasks · b)");

        // Removed, as with its trash button: what was said of its adding
        // goes with it, and the user is told of the project's list.
        let docs = task_called(&app, "Write the docs");
        let removed = calls(&mut app, Tool::RemoveTask { task: docs }, &from_b);
        assert_eq!(removed, ToolResult::ok("Removed the task from the list of the project b."));
        assert!(app.core.state().task(docs).is_none());
        assert_eq!(popped_up(&app).last().unwrap(), "An agent removed a task: Write the docs (Tasks · b)");
        assert_eq!(app.toasts.last().unwrap().about, About::Task { project: b, task: None });
        let details: Vec<_> = app.inbox.entries().filter_map(|e| e.notice.detail.clone()).collect();
        assert_eq!(details.iter().filter(|d| *d == "Write the docs").count(), 1, "{details:?}");
        let listed = calls(&mut app, Tool::ListTasks { project: Some(b) }, &from_b);
        assert_eq!(listed_tasks(&listed), [task("Fix the build", false, None), mine("Tidy up")]);
        let again = calls(&mut app, Tool::RemoveTask { task: docs }, &from_b);
        assert_eq!(again, ToolResult::error(format!("There is no task {docs}. list_tasks gives their ids.")));
        assert!(app.notice.is_none() && app.error.is_none(), "no banner moves the terminals");
    }

    #[test]
    fn a_notification_of_a_changed_task_shows_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let (_, from_b) = session_of(&app, b);
        let _ = calls(&mut app, add_task("Fix the build", None), &from_b);
        let _ = calls(&mut app, add_task("Tidy up", None), &from_b);
        let shows_tasks = |app: &App| app.prefs.panel_open && app.shown_side_tab() == SideTab::Tasks;

        // A task checked off would not be listed without "Show done".
        app.prefs.show_done = false;
        let _ = app.update(Message::SelectProject(a));
        let fix = task_called(&app, "Fix the build");
        let _ = calls(&mut app, Tool::CheckTask { task: fix, done: true }, &from_b);
        let _ = app.update(Message::ShowNotified(app.toasts.last().unwrap().about));
        assert_eq!(app.core.state().selected_project, Some(b));
        assert!(shows_tasks(&app) && app.prefs.show_done);

        // One removed: the list it was on.
        let _ = app.update(Message::SelectProject(a));
        let _ = app.update(Message::ClosePanel);
        let tidy = task_called(&app, "Tidy up");
        let _ = calls(&mut app, Tool::RemoveTask { task: tidy }, &from_b);
        let about = app.toasts.last().unwrap().about;
        let _ = app.update(Message::ShowNotified(about));
        assert_eq!(app.core.state().selected_project, Some(b));
        assert!(shows_tasks(&app));
        assert_eq!(app.inbox.unread(), 0, "seen");

        // Its project archived, it is gone, and pressing it does nothing.
        let _ = app.update(Message::SelectProject(a));
        app.dispatch(Command::ArchiveProject(b)).expect("archived");
        let _ = app.update(Message::ShowNotified(about));
        assert_eq!(app.core.state().selected_project, Some(a));
        assert!(app.inbox.entries().all(|e| e.about != about));
    }

    #[test]
    fn tasks_are_changed_where_the_user_can_see_them_only() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b"]);
        let [a, b] = projects[..] else { unreachable!() };
        let (_, from_a) = session_of(&app, a);
        let _ = calls(&mut app, add_task("Fix the build", Some(a)), &from_a);
        let _ = calls(&mut app, add_task("Ship it", Some(b)), &from_a);

        // An agent started outside the terminals has no project of its own.
        let refused = calls(&mut app, Tool::ListTasks { project: None }, &[u32::MAX]);
        let unknown = "Terminal Rooster can't tell which session you run in, so it doesn't know whose tasks to \
                       list. Give project: list_projects gives the ids.";
        assert_eq!(refused, ToolResult::error(unknown));
        let nowhere = ProjectId(b.0 + 1000);
        let refused = calls(&mut app, Tool::ListTasks { project: Some(nowhere) }, &from_a);
        assert_eq!(
            refused,
            ToolResult::error(format!("There is no project {nowhere}. list_projects gives their ids."))
        );

        // The user is editing it: what they typed would go with it.
        let fix = task_called(&app, "Fix the build");
        let _ = app.update(Message::SelectProject(a));
        let _ = app.update(Message::EditTask(fix, crate::app::TaskList::Tab));
        let refused = calls(&mut app, Tool::RemoveTask { task: fix }, &from_a);
        assert_eq!(refused, ToolResult::error("The user is editing the task right now, so it stays."));
        assert!(app.core.state().task(fix).is_some() && app.task_edit.is_some());
        // Checking it off leaves what they type alone.
        let checked = calls(&mut app, Tool::CheckTask { task: fix, done: true }, &from_a);
        assert!(!checked.is_error && app.task_edit.is_some(), "{checked:?}");

        // An archived project's tasks wait for it to be restored.
        let ship = task_called(&app, "Ship it");
        app.dispatch(Command::ArchiveProject(b)).expect("archived");
        let archived = "The task is on the list of the project b, which is archived: it can be changed once the \
                        user restores the project.";
        for tool in [Tool::CheckTask { task: ship, done: true }, Tool::RemoveTask { task: ship }] {
            assert_eq!(calls(&mut app, tool, &from_a), ToolResult::error(archived));
        }
        let refused = calls(&mut app, Tool::ListTasks { project: Some(b) }, &from_a);
        let archived = "The project b is archived: they can be listed once the user restores it.";
        assert_eq!(refused, ToolResult::error(archived));
        let kept = app.core.state().archived(b).map(|a| a.tasks.iter().map(|t| (t.id, t.done)).collect::<Vec<_>>());
        assert_eq!(kept, Some(vec![(ship, false)]));
        assert!(app.error.is_none());
    }

    #[test]
    fn an_agent_lists_the_projects() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["a", "b", "c"]);
        let [a, b, c] = projects[..] else { unreachable!() };
        let grouped = Command::GroupProjects { project: c, with: b };
        let Some(Outcome::Group(group)) = app.dispatch(grouped) else { panic!("no group") };
        app.dispatch(Command::RenameGroup { group, name: "Work".into() }).expect("renamed");
        let (_, from_b) = session_of(&app, b);
        let listed = |app: &mut App, ancestors: &[u32]| -> Value {
            let listed = calls(app, Tool::ListProjects, ancestors);
            assert!(!listed.is_error, "{listed:?}");
            serde_json::from_str(&listed.text).expect("JSON")
        };
        let folder = |name: &str| dir.path().join(name);

        assert_eq!(
            listed(&mut app, &from_b),
            json!({ "projects": [
                { "id": a.0, "name": "a", "folder": folder("a") },
                { "id": b.0, "name": "b", "folder": folder("b"), "group": "Work", "yours": true },
                { "id": c.0, "name": "c", "folder": folder("c"), "group": "Work" },
            ]})
        );

        // Asked by an agent started outside the terminals: none is its
        // own. An archived project is not listed.
        app.dispatch(Command::ArchiveProject(c)).expect("archived");
        assert_eq!(
            listed(&mut app, &[u32::MAX]),
            json!({ "projects": [
                { "id": a.0, "name": "a", "folder": folder("a") },
                { "id": b.0, "name": "b", "folder": folder("b"), "group": "Work" },
            ]})
        );
    }

    #[test]
    fn a_file_is_named_as_its_session_lists_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let file = root.join("src").join("main.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x\n").unwrap();
        let listed = |path: &Path| find(&Machine::Local, path, &root).unwrap();
        assert_eq!(listed(&file).as_os_str(), file.as_os_str());
        let dotted = root.join("src").join("..").join("src").join("main.rs");
        assert_eq!(listed(&dotted).as_os_str(), file.as_os_str());

        // Outside the session's folder: as the agent wrote it.
        let outside = dir.path().join("notes.md");
        std::fs::write(&outside, "x\n").unwrap();
        assert_eq!(listed(&outside).as_os_str(), outside.as_os_str());
        let around = root.join("..").join("notes.md");
        assert_eq!(listed(&around).as_os_str(), around.as_os_str());

        // The folder reached through a link, as a home folder may be.
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&root, &link).unwrap();
            let through = link.join("src").join("main.rs");
            assert_eq!(listed(&through).as_os_str(), file.as_os_str());
            // And the other way: the session works in the link.
            assert_eq!(find(&Machine::Local, &file, &link).unwrap().as_os_str(), through.as_os_str());
            assert_eq!(find(&Machine::Local, &through, &link).unwrap().as_os_str(), through.as_os_str());
        }
        #[cfg(windows)]
        {
            let shouted = PathBuf::from(file.to_string_lossy().to_uppercase());
            assert_eq!(listed(&shouted).as_os_str(), file.as_os_str());
        }
    }

    fn standing(kept: bool, unmerged: Option<usize>) -> Result<BranchStanding, String> {
        Ok(BranchStanding { commit: "abc".into(), kept, unmerged, mains: vec!["master".into()] })
    }

    #[test]
    fn branches_go_as_asked() {
        let gone = (Some((Branch { remote: None, name: "feature".into() }, "abc".to_owned())), None);
        let fate = |s, c| branch_fate("feature", s, c);
        assert_eq!(fate(standing(false, Some(0)), BranchChoice::DeleteIfMerged), gone);
        assert_eq!(fate(standing(false, Some(2)), BranchChoice::Delete), gone);
        assert_eq!(fate(standing(false, None), BranchChoice::Delete), gone);
        assert_eq!(
            fate(standing(false, Some(2)), BranchChoice::DeleteIfMerged),
            (None, Some("Kept the branch feature: it has 2 commits not in master.".into()))
        );
        assert_eq!(
            fate(standing(false, None), BranchChoice::DeleteIfMerged),
            (None, Some("Kept the branch feature: there is no main branch to tell whether it is merged.".into()))
        );
        assert_eq!(fate(standing(false, Some(0)), BranchChoice::Keep), (None, Some("Kept the branch feature.".into())));
        assert_eq!(
            fate(standing(true, Some(0)), BranchChoice::Delete),
            (None, Some("Kept the branch feature: it is marked main or Keep in Terminal Rooster.".into()))
        );
        assert_eq!(
            fate(Err("broken marks".into()), BranchChoice::Delete),
            (None, Some("Kept the branch feature: could not check it: broken marks".into()))
        );
    }

    #[test]
    fn only_linked_worktrees_go() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nothing-here");
        let checked = |p: &Path| check(&Machine::Local, p, false, BranchChoice::Keep, &[]);
        assert!(matches!(checked(&missing), Ok(None)), "deleted already");
        // Not when the folder it was in is gone too, as with a drive that
        // dropped out: then nothing tells it was deleted.
        let offline = dir.path().join("offline").join("app-feature");
        let refused = checked(&offline).unwrap_err();
        assert!(refused.starts_with("There is no folder") && refused.contains(", nor "), "{refused}");
        // Nor a file.
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(checked(&file).unwrap_err().ends_with("is not a folder."));
        let refused = checked(dir.path()).unwrap_err();
        assert!(refused.ends_with("is not in a git repository."), "{refused}");
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        let mut git = std::process::Command::new("git");
        git.args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]);
        git.arg("-C").arg(dir).args(args).output().is_ok_and(|o| o.status.success())
    }

    /// Makes `root` a repository with a commit, and a worktree beside it
    /// for each of `branches`, named `app-<branch>`; `false` without git.
    fn repo_with_worktrees(root: &Path, branches: &[&str]) -> bool {
        git(root, &["init", "-q", "-b", "main"])
            && git(root, &["commit", "-q", "--allow-empty", "-m", "first"])
            && branches.iter().all(|b| git(root, &["worktree", "add", "-q", "-b", b, &format!("../app-{b}")]))
    }

    /// An agent with `ancestors` asks for a session in `path`, which is
    /// looked over as the thread would. Returns its answer.
    fn opens_session(
        app: &mut App,
        path: &Path,
        title: Option<&str>,
        project: Option<ProjectId>,
        ancestors: &[u32],
    ) -> ToolResult {
        let title = title.map(str::to_owned);
        let tool = Tool::OpenWorktreeSession { path: path.into(), title: title.clone(), project };
        let (call, answered) = Call::new(tool, ancestors.to_vec());
        let msg = match app.project_for_session(&call, project) {
            Ok((project, machine, root, name)) => {
                let looked = look(&machine, path, &root, &name);
                McpMsg::Looked(Box::new(SessionAsk { call, project, path: path.into(), title }), looked)
            }
            // Answered at once.
            Err(_) => McpMsg::Call(call),
        };
        let _ = app.update(Message::Mcp(msg));
        answered.try_recv().expect("answered")
    }

    fn titles(app: &App, project: ProjectId) -> Vec<String> {
        app.core.state().tabs_of(project).map(|t| t.title.clone()).collect()
    }

    fn tab_called(app: &App, title: &str) -> TabId {
        app.core.state().tabs.iter().find(|t| t.title == title).expect("a session").id
    }

    #[test]
    fn an_agent_opens_a_session_in_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app", "other"]);
        let [ours, other] = projects[..] else { unreachable!() };
        if !repo_with_worktrees(&dir.path().join("app"), &["feature", "fix", "docs"]) {
            return eprintln!("git not available; skipping");
        }
        app.prefs.notify_agents = Level::Prominent;
        let (own, from) = session_of(&app, ours);
        let own_title = app.core.state().tab(own).unwrap().title.clone();
        let later = Command::CreateTab { project: ours, title: Some("later".into()), working_dir: None };
        let Some(Outcome::Tab(later)) = app.dispatch(later) else { panic!("no session") };
        let _ = app.update(Message::SelectProject(other));
        let worktree = |name: &str| dir.path().join(format!("app-{name}"));

        // After the agent's own session, called after its branch. The user
        // stays where they are, and is told; its terminal waits for them.
        let opened = opens_session(&mut app, &worktree("feature"), None, None, &from);
        let feature = tab_called(&app, "feature");
        let said = format!(
            "Opened the session feature (app) (id {}) in {}, after yours.",
            feature.0,
            worktree("feature").display()
        );
        assert!(opened.text.starts_with(&said) && !opened.is_error, "{opened:?}");
        assert_eq!(titles(&app, ours), [own_title.as_str(), "feature", "later"]);
        let s = app.core.state();
        assert_eq!((s.selected_project, s.project(ours).unwrap().active_tab), (Some(other), Some(later)));
        let pane = s.tab(feature).unwrap().layout.first_pane();
        assert!(app.core.terminal(pane).is_none(), "not started");
        assert_eq!(popped_up(&app), ["An agent opened a session: In app-feature (feature · app)"]);

        // The next one goes after that one, called as asked.
        let opened = opens_session(&mut app, &worktree("fix"), Some("Fix the login"), None, &from);
        assert!(!opened.is_error, "{opened:?}");
        assert_eq!(titles(&app, ours), [own_title.as_str(), "feature", "Fix the login", "later"]);

        // One session in a folder is enough.
        let again = opens_session(&mut app, &worktree("feature"), Some("Again"), None, &from);
        let said = format!(
            "The session feature (app) (id {}) works in {} already. Nothing was opened.",
            feature.0,
            worktree("feature").display()
        );
        assert_eq!(again, ToolResult::ok(said));
        assert_eq!(titles(&app, ours).len(), 4);

        // Not the main working tree, another project's worktree, or no folder.
        let refused = opens_session(&mut app, &dir.path().join("app"), None, None, &from);
        assert!(refused.is_error && refused.text.contains("main working tree"), "{refused:?}");
        let refused = opens_session(&mut app, &worktree("docs"), None, Some(other), &from);
        assert_eq!(refused, ToolResult::error("The project other is not in a git repository, so it has no worktrees."));
        let missing = worktree("gone");
        let refused = opens_session(&mut app, &missing, None, None, &from);
        assert_eq!(refused, ToolResult::error(format!("There is no folder {}.", missing.display())));
        assert_eq!(titles(&app, ours).len(), 4);

        // From outside the terminals, the project is named, and it goes last.
        let refused = opens_session(&mut app, &worktree("docs"), None, None, &[u32::MAX]);
        assert!(refused.is_error && refused.text.contains("can't tell which session"), "{refused:?}");
        let opened = opens_session(&mut app, &worktree("docs"), None, Some(ours), &[u32::MAX]);
        assert!(!opened.is_error && !opened.text.contains("after yours"), "{opened:?}");
        assert_eq!(titles(&app, ours).last().map(String::as_str), Some("docs"));

        // Show in its pop-up goes there.
        let shown = app.toasts.iter().find(|t| t.place == "feature · app").expect("a pop-up").about;
        let _ = app.update(Message::ShowNotified(shown));
        assert_eq!(app.active_tab_id(), Some(feature));
    }

    #[test]
    fn a_session_claude_code_opens_shows_its_sub_agents() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let pane = app.core.state().tab(own).unwrap().layout.first_pane();
        let started = Command::StartAgent { pane, kind: termroost_core::AgentKind::Claude, args: String::new() };
        assert!(app.dispatch(started).is_some());
        let worktree = dir.path().join("app-feature");
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(!opened.is_error && opened.text.contains("shows what your sub-agents do there"), "{opened:?}");

        let tab = tab_called(&app, "feature");
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        let follow = app.core.state().pane(pane).unwrap().follow.clone().expect("shows them");
        assert_eq!(follow.agent, termroost_core::AgentKind::Claude);
        assert_eq!(follow.folder, worktree);
        let handle = app.core.terminal(pane).expect("at once");
        assert_eq!(handle.following(), Some(vec![]));

        // The bar says how they stand, and there is no agent to start in it.
        let _ = app.update(Message::SelectTab(tab));
        let mut ui = iced_test::simulator(app.view());
        assert!(ui.find("Start agent").is_err());
        drop(ui);
        // Enter: a shell below, and it still shows them.
        let _ = app.update(Message::Split(pane, termroost_core::Axis::Horizontal));
        assert_eq!(app.core.state().tab(tab).unwrap().layout.panes().len(), 2);
        assert_eq!(handle.following(), Some(vec![]));
    }

    #[test]
    fn a_session_antigravity_opens_shows_its_sub_agents() {
        const CONV: &str = "6f641129-ea90-4277-82e1-8061aa6db358";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        app.prefs.notify_agents = Level::Prominent;
        let (own, from) = session_of(&app, projects[0]);
        let pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Antigravity,
                session_id: Some(CONV.into()),
                pid: 0,
            }),
        });
        let worktree = dir.path().join("app-feature");
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(!opened.is_error && opened.text.contains("shows what your sub-agents do there"), "{opened:?}");
        assert_eq!(popped_up(&app), ["Antigravity opened a session: In app-feature (feature · app)"]);

        let tab = tab_called(&app, "feature");
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        let follow = app.core.state().pane(pane).unwrap().follow.clone().expect("shows them");
        assert_eq!(follow.agent, termroost_core::AgentKind::Antigravity);
        assert_eq!(follow.folder, worktree);
        assert_eq!(follow.session, CONV);
        let handle = app.core.terminal(pane).expect("at once");
        assert_eq!(handle.following(), Some(vec![]));

        let _ = app.update(Message::SelectTab(tab));
        let mut ui = iced_test::simulator(app.view());
        assert!(ui.find("Start agent").is_err());
        drop(ui);
        let _ = app.update(Message::Split(pane, termroost_core::Axis::Horizontal));
        assert_eq!(app.core.state().tab(tab).unwrap().layout.panes().len(), 2);
        assert_eq!(handle.following(), Some(vec![]));
    }

    #[test]
    fn a_session_vibe_opens_shows_its_sub_agents() {
        const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        app.prefs.notify_agents = Level::Prominent;
        let (own, from) = session_of(&app, projects[0]);
        let pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(SESSION.into()),
                pid: 0,
            }),
        });
        let worktree = dir.path().join("app-feature");
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(!opened.is_error && opened.text.contains("shows what your sub-agents do there"), "{opened:?}");
        assert_eq!(popped_up(&app), ["Mistral Vibe opened a session: In app-feature (feature · app)"]);

        let tab = tab_called(&app, "feature");
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        let follow = app.core.state().pane(pane).unwrap().follow.clone().expect("shows them");
        assert_eq!(follow.agent, termroost_core::AgentKind::Vibe);
        assert_eq!(follow.folder, worktree);
        assert_eq!(follow.session, SESSION);
        let handle = app.core.terminal(pane).expect("at once");
        assert_eq!(handle.following(), Some(vec![]));

        let _ = app.update(Message::SelectTab(tab));
        let mut ui = iced_test::simulator(app.view());
        assert!(ui.find("Start agent").is_err());
        drop(ui);
        let _ = app.update(Message::Split(pane, termroost_core::Axis::Horizontal));
        assert_eq!(app.core.state().tab(tab).unwrap().layout.panes().len(), 2);
        assert_eq!(handle.following(), Some(vec![]));
    }

    #[test]
    fn a_repeated_vibe_open_upgrades_only_a_waiting_session() {
        const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature", "fix"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let own_pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane: own_pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(SESSION.into()),
                pid: 0,
            }),
        });

        let waiting = dir.path().join("app-feature");
        let added = Command::AddTab {
            project: projects[0],
            title: Some("feature".into()),
            working_dir: Some(waiting.clone()),
            after: None,
            follow: None,
        };
        let Some(Outcome::Tab(tab)) = app.dispatch(added) else { panic!("no waiting session") };
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        assert!(app.core.terminal(pane).is_none());
        let opened = opens_session(&mut app, &waiting, None, None, &from);
        assert!(!opened.is_error && opened.text.contains("waiting terminals"), "{opened:?}");
        let handle = app.core.terminal(pane).expect("the follow view starts");
        assert_eq!(handle.following(), Some(vec![]));
        assert!(!handle.is_running());
        assert_eq!(app.core.state().pane(pane).unwrap().follow.as_ref().map(|f| f.session.as_str()), Some(SESSION));

        let running = dir.path().join("app-fix");
        let created =
            Command::CreateTab { project: projects[0], title: Some("fix".into()), working_dir: Some(running.clone()) };
        let Some(Outcome::Tab(tab)) = app.dispatch(created) else { panic!("no running session") };
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        let handle = app.core.terminal(pane).expect("the ordinary shell starts");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while handle.shell_pid().is_none() {
            assert!(std::time::Instant::now() < until, "a shell");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let opened = opens_session(&mut app, &running, None, None, &from);
        assert!(opened.is_error && opened.text.contains("left unchanged"), "{opened:?}");
        assert!(handle.is_running());
        assert_eq!(handle.following(), None);
        assert!(app.core.state().pane(pane).unwrap().follow.is_none());
    }

    #[test]
    fn an_unresolved_vibe_session_does_not_open_an_ordinary_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: None,
                pid: 0,
            }),
        });
        let before = app.core.state().tabs_of(projects[0]).count();
        let worktree = dir.path().join("app-feature");
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(opened.is_error && opened.text.contains("cannot tell which session"), "{opened:?}");
        assert_eq!(app.core.state().tabs_of(projects[0]).count(), before, "nothing was opened");
        assert!(
            app.core.state().panes.values().all(|pane| pane.follow.is_none()),
            "no follow view was invented either"
        );
    }

    #[test]
    fn a_duplicate_follow_view_must_match_the_requested_agent_and_session() {
        const VIBE: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
        const CLAUDE: &str = "0b7e0c4e-1d8f-4a43-9a43-1f0c3f9b2a11";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let own_pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane: own_pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(VIBE.into()),
                pid: 0,
            }),
        });
        let worktree = dir.path().join("app-feature");
        let existing =
            Follow { agent: termroost_core::AgentKind::Claude, folder: worktree.clone(), session: CLAUDE.into() };
        let added = Command::AddTab {
            project: projects[0],
            title: Some("feature".into()),
            working_dir: Some(worktree.clone()),
            after: None,
            follow: Some(Box::new(existing.clone())),
        };
        let Some(Outcome::Tab(tab)) = app.dispatch(added) else { panic!("no existing view") };
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        let handle = app.core.terminal(pane).expect("the existing view starts");
        assert_eq!(handle.following(), Some(vec![]));

        let before = app.core.state().tabs_of(projects[0]).count();
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(opened.is_error && opened.text.contains("left unchanged"), "{opened:?}");
        assert_eq!(app.core.state().tabs_of(projects[0]).count(), before);
        assert_eq!(app.core.state().pane(pane).unwrap().follow.as_deref(), Some(&existing));
        assert_eq!(handle.following(), Some(vec![]), "the existing reader is untouched");
    }

    #[test]
    fn a_saved_vibe_view_resumes_after_a_restart() {
        const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let project = projects[0];
        let own = app.core.state().tabs_of(project).next().unwrap().id;
        let own_pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane: own_pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(SESSION.into()),
                pid: 0,
            }),
        });
        let worktree = dir.path().join("app-feature");
        let follow =
            Follow { agent: termroost_core::AgentKind::Vibe, folder: worktree.clone(), session: SESSION.into() };
        let added = Command::AddTab {
            project,
            title: Some("feature".into()),
            working_dir: Some(worktree.clone()),
            after: None,
            follow: Some(Box::new(follow)),
        };
        let Some(Outcome::Tab(tab)) = app.dispatch(added) else { panic!("no follow view") };
        let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
        assert!(app.core.terminal(pane).unwrap().following().is_some());
        drop(app);

        // The app starts again with the saved tab but no reader. Starting the
        // agent's own session gives it the shell the agent calls through.
        let agents = dir.path().join("agent-homes");
        let config = Config {
            data_dir: Some(dir.path().join("data")),
            agent_homes: termroost_core::AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            ..Default::default()
        };
        let core = Core::open(config).unwrap();
        let mut app = App::new(core, None).0;
        assert!(app.core.terminal(pane).is_none(), "a reader waits for the session to be shown");
        app.core.dispatch(Command::SelectTab(own)).unwrap();
        let terminal = app.core.terminal(own_pane).expect("the agent's shell starts again");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let pid = loop {
            if let Some(pid) = terminal.shell_pid() {
                break pid;
            }
            assert!(std::time::Instant::now() < until, "a shell");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane: own_pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(SESSION.into()),
                pid: 0,
            }),
        });
        let before = app.core.state().tabs_of(project).count();
        let opened = opens_session(&mut app, &worktree, None, None, &[pid]);
        assert!(!opened.is_error, "{opened:?}");
        assert_eq!(app.core.state().tabs_of(project).count(), before, "no second view is opened");
        let handle = app.core.terminal(pane).expect("the saved view starts");
        assert!(handle.following().is_some());
    }

    #[test]
    fn a_started_duplicate_does_not_hide_a_waiting_one() {
        const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let own_pane = app.core.state().tab(own).unwrap().layout.first_pane();
        app.core.apply_event(&termroost_core::Event::AgentObserved {
            pane: own_pane,
            agent: Some(termroost_core::ObservedAgent {
                kind: termroost_core::AgentKind::Vibe,
                session_id: Some(SESSION.into()),
                pid: 0,
            }),
        });
        let worktree = dir.path().join("app-feature");
        let created = Command::CreateTab {
            project: projects[0],
            title: Some("started".into()),
            working_dir: Some(worktree.clone()),
        };
        let Some(Outcome::Tab(started)) = app.dispatch(created) else { panic!("no started session") };
        let started_pane = app.core.state().tab(started).unwrap().layout.first_pane();
        let started_handle = app.core.terminal(started_pane).expect("the ordinary shell starts");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while started_handle.shell_pid().is_none() {
            assert!(std::time::Instant::now() < until, "a shell");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pid = started_handle.shell_pid();
        let waiting = Command::AddTab {
            project: projects[0],
            title: Some("waiting".into()),
            working_dir: Some(worktree.clone()),
            after: None,
            follow: None,
        };
        let Some(Outcome::Tab(waiting)) = app.dispatch(waiting) else { panic!("no waiting session") };
        let waiting_pane = app.core.state().tab(waiting).unwrap().layout.first_pane();
        assert!(app.core.terminal(waiting_pane).is_none());

        let before = app.core.state().tabs_of(projects[0]).count();
        let opened = opens_session(&mut app, &worktree, None, None, &from);
        assert!(!opened.is_error && opened.text.contains("waiting terminals"), "{opened:?}");
        assert_eq!(app.core.state().tabs_of(projects[0]).count(), before);
        assert_eq!(started_handle.shell_pid(), pid);
        assert!(started_handle.is_running(), "the started shell was not stopped");
        assert_eq!(app.core.state().pane(started_pane).unwrap().follow, None);
        let waiting_handle = app.core.terminal(waiting_pane).expect("the waiting view starts");
        assert_eq!(waiting_handle.following(), Some(vec![]));
        assert_eq!(
            app.core.state().pane(waiting_pane).unwrap().follow.as_ref().map(|f| f.session.as_str()),
            Some(SESSION)
        );
    }

    #[test]
    fn removing_a_worktree_closes_the_sessions_agents_opened_there() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        let root = dir.path().join("app");
        if !repo_with_worktrees(&root, &["feature", "fix"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, from) = session_of(&app, projects[0]);
        let own_title = app.core.state().tab(own).unwrap().title.clone();
        let (feature, fix) = (dir.path().join("app-feature"), dir.path().join("app-fix"));
        for path in [&feature, &fix] {
            assert!(!opens_session(&mut app, path, None, None, &from).is_error);
        }
        let removes = |app: &mut App, path: &Path| {
            let tool =
                Tool::RemoveWorktree { path: path.into(), discard_changes: false, branch: BranchChoice::default() };
            let (call, answered) = Call::new(tool, from.clone());
            let checked = check(&Machine::Local, path, false, BranchChoice::default(), &app.core.shell_pids());
            let _ = app.update(Message::Mcp(McpMsg::Checked(call, path.into(), checked)));
            answered
        };

        // Its session closes at once; the agent's own stays.
        let _answered_once_git_is_done = removes(&mut app, &feature);
        assert_eq!(titles(&app, projects[0]), [own_title.as_str(), "fix"]);
        let said = "An agent is removing the worktree app-feature, and closed its session feature (app).";
        assert_eq!(app.notice.take().as_deref(), Some(said));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while feature.exists() {
            assert!(std::time::Instant::now() < deadline, "git did not remove the worktree");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        // Deleted already, as by the agent itself: its session closes all the same.
        assert!(git(&root, &["worktree", "remove", "--force", "../app-fix"]));
        let answered = removes(&mut app, &fix);
        let said = format!("The folder {} was deleted already. Closed its session fix (app).", fix.display());
        assert_eq!(answered.try_recv().unwrap(), ToolResult::ok(said));
        assert_eq!(titles(&app, projects[0]), [own_title.as_str()]);
        let said = "An agent closed the session of the deleted worktree app-fix: fix (app).";
        assert_eq!(app.notice.as_deref(), Some(said));
        // With none left there, it says so as before.
        let refused = removes(&mut app, &fix).try_recv().unwrap();
        assert_eq!(refused, ToolResult::error(format!("There is no folder {}.", fix.display())));
    }

    #[test]
    fn a_session_opened_in_the_project_on_screen_shows_if_it_had_none() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["app"]);
        if !repo_with_worktrees(&dir.path().join("app"), &["feature"]) {
            return eprintln!("git not available; skipping");
        }
        let (own, _) = session_of(&app, projects[0]);
        app.dispatch(Command::DeleteTab(own));
        let _ = app.update(Message::SelectProject(projects[0]));
        assert_eq!(app.active_tab_id(), None);
        let opened = opens_session(&mut app, &dir.path().join("app-feature"), None, Some(projects[0]), &[u32::MAX]);
        assert!(!opened.is_error, "{opened:?}");
        let tab = tab_called(&app, "feature");
        assert_eq!(app.active_tab_id(), Some(tab));
        assert!(app.grids.contains_key(&tab), "its terminals are laid out, not a placeholder");
    }

    /// What the agent hears once git is done.
    fn heard(
        closed: &[&str],
        kept: Option<&str>,
        result: Result<(), String>,
        branch: Option<(&str, Result<(), String>)>,
    ) -> ToolResult {
        let path = PathBuf::from("app-feature");
        let (call, answered) = Call::new(Tool::ListSessions, Vec::new());
        let asked =
            McpRemoval { call, closed: closed.iter().map(|s| s.to_string()).collect(), kept: kept.map(Into::into) };
        let branch = branch.map(|(name, r)| (name.to_owned(), r));
        asked.answer(&path, &result, false, branch.as_ref());
        answered.try_recv().unwrap()
    }

    #[test]
    fn answers() {
        assert_eq!(
            heard(&["agents (app)"], None, Ok(()), Some(("feature", Ok(())))),
            ToolResult::ok(
                "Removed the worktree app-feature. Closed its session agents (app). Deleted the branch feature."
            )
        );
        assert_eq!(
            heard(&["a (app)", "b (app)"], Some("Kept the branch feature."), Ok(()), None),
            ToolResult::ok(
                "Removed the worktree app-feature. Closed its sessions a (app), b (app). Kept the branch feature."
            )
        );
        assert_eq!(
            heard(&[], Some("Kept the branch feature."), Err("Permission denied".into()), None),
            ToolResult::error("git did not remove the worktree app-feature: Permission denied")
        );
    }
}
