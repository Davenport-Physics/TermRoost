//! Removing a git worktree from the Worktrees dialog. The sessions working
//! in it are closed, and git deletes the folder once the processes that ran
//! there have exited (Windows cannot delete a folder a process works in).
//! That goes on in the background: the dialog goes back to the list, which
//! marks the worktree until git is done.
//!
//! A session working in a linked worktree has a quick button for the same:
//! it removes the worktree at once when nothing would be lost, and else
//! asks the same question by itself, with no list to go back to.
//!
//! The branch it has checked out goes with it, unless it is marked main or
//! Keep. When it has commits in no main branch (or there is no main branch
//! to tell), it only goes when asked to.

use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::detect::{self, FolderProcess};
use termroost_core::git::{self, Branch, BranchStanding, Head, Repo};
use termroost_core::{LeftDir, TabId};

use crate::app::{App, Dialog, Message, RunningTerminal};
use crate::branches::unmerged_label;
use crate::dialogs::DialogParts;
use crate::mcp::McpRemoval;
use crate::sidebar::{branch_label, display_dir, muted_text};
use crate::theme::{self, Tone};
use crate::ui;
use crate::worktree::WorktreeForm;

/// How long to wait for the stopped terminals' processes before git deletes
/// the folder anyway.
const EXIT_WAIT: Duration = Duration::from_secs(10);

/// State of the "Remove worktree?" dialog.
#[derive(Clone, Debug)]
pub struct RemoveForm {
    /// The Worktrees dialog to go back to, when it was asked from there.
    pub back: Option<Box<WorktreeForm>>,
    /// The session it was asked from.
    pub tab: TabId,
    /// The repository the worktree is of.
    pub repo: Repo,
    pub path: PathBuf,
    pub head: Option<Head>,
    /// The sessions working in it, which get closed.
    pub sessions: Vec<TabId>,
    /// Terminals of those sessions running a program, and the terminal
    /// editors open in them.
    pub running: Vec<RunningTerminal>,
    /// Files open in those sessions with unsaved changes, which are lost.
    pub unsaved: usize,
    /// Terminals of other sessions in the folder running a program: they
    /// stay, and can keep git from deleting the folder.
    pub blocking: Vec<RunningTerminal>,
    /// Programs outside the terminals working in the folder, looked for in
    /// the background. git cannot delete the folder while they run.
    pub others: Option<Vec<FolderProcess>>,
    /// End `others` first.
    pub end_others: bool,
    /// Uncommitted changes, counted in the background.
    pub changes: Option<Result<usize, String>>,
    /// Delete uncommitted changes too.
    pub discard: bool,
    /// How the branch it has checked out stands, looked up in the
    /// background; `None` until then, or when it has no branch.
    pub branch: Option<Result<BranchStanding, String>>,
    /// Delete that branch too, once the worktree is gone.
    pub delete_branch: bool,
    /// An earlier attempt removed the worktree from git but left part of
    /// its folder.
    pub leftover: bool,
    /// Why an earlier attempt failed.
    pub error: Option<String>,
}

/// A worktree being removed in the background, or whose removal failed
/// (see [`App::removals`]).
#[derive(Clone, Debug)]
pub struct Removal {
    /// The repository's shared git directory, to tell its worktrees from
    /// other repositories'.
    pub common_dir: PathBuf,
    pub path: PathBuf,
    /// The host it is on (`None`: this computer).
    pub host: Option<String>,
    pub head: Option<Head>,
    /// Why git did not remove it; `None` while it is at it.
    pub failed: Option<String>,
    /// git no longer knows the worktree, but part of its folder is left.
    pub leftover: bool,
    /// The error banner put up about the failure, taken down on a retry.
    pub banner: Option<String>,
    /// The agent that asked for it, waiting to hear how it went.
    pub asked: Option<McpRemoval>,
}

/// What removing a worktree does, once decided.
pub(crate) struct RemovalPlan {
    pub repo: Repo,
    pub path: PathBuf,
    pub head: Option<Head>,
    /// Programs outside the terminals working in it, to end first.
    pub end: Vec<FolderProcess>,
    /// Delete uncommitted changes too.
    pub force: bool,
    /// git removed it earlier, but left part of its folder: delete that.
    pub leftover: bool,
    /// The branch to delete once it is gone, at the commit it was looked up at.
    pub branch: Option<(Branch, String)>,
}

/// A worktree looked over in the background for a session's quick remove
/// button, as the question whether to remove it looks it over.
#[derive(Clone, Debug)]
pub struct LookedOver {
    repo: Repo,
    head: Option<Head>,
    changes: Result<usize, String>,
    others: Vec<FolderProcess>,
    /// How its branch stands, when it has one checked out.
    branch: Option<Result<BranchStanding, String>>,
    /// It has no branch checked out, and its commits may be in no main
    /// branch either.
    loose: bool,
}

/// Why a session's quick remove button asks rather than removes, besides
/// what the question's form says (see [`RemoveForm::loses_nothing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    /// What it has checked out may be in no main branch.
    Loose,
    /// An agent is at work in one of its sessions, or in the session of the
    /// agent that opened one of them (perhaps for a sub-agent working there).
    AgentWorking,
    /// Another project's own folder is in it.
    ProjectFolder,
}

#[derive(Clone, Debug)]
pub enum RemoveMsg {
    /// Ask before removing this worktree (from the Worktrees dialog).
    Ask(PathBuf),
    /// Remove the worktree this session works in, at once if nothing would
    /// be lost, else after asking (its quick button).
    Quick(TabId),
    /// The worktree at the path, as the quick button of the session looked
    /// it over; `None` if that failed.
    LookedOver(TabId, PathBuf, Option<Box<LookedOver>>),
    Changes(PathBuf, Result<usize, String>),
    Others(PathBuf, Vec<FolderProcess>),
    Branch(PathBuf, Result<BranchStanding, String>),
    Discard(bool),
    EndOthers(bool),
    DeleteBranch(bool),
    Confirm,
    Removed {
        path: PathBuf,
        result: Result<(), String>,
        /// Part of the folder is left, and git no longer knows the worktree.
        leftover: bool,
        /// The branch that was to go too, and how deleting it went.
        branch: Option<(String, Result<(), String>)>,
    },
}

impl RemoveForm {
    /// The name of the branch the worktree has checked out, when what is
    /// left of it is still a worktree.
    fn branch_name(&self) -> Option<&str> {
        match &self.head {
            Some(Head::Branch(name)) if !self.leftover => Some(name),
            _ => None,
        }
    }

    /// Takes in how the branch stands. A merged one goes by default; one
    /// that may hold work found nowhere else only when asked to.
    fn took_branch(&mut self, standing: Result<BranchStanding, String>) {
        self.delete_branch = standing.as_ref().is_ok_and(|s| !s.kept && s.unmerged == Some(0));
        self.branch = Some(standing);
    }

    /// The branch to delete with the worktree, at the commit it was looked up at.
    fn branch_to_delete(&self) -> Option<(Branch, String)> {
        let name = self.branch_name()?;
        let standing = self.branch.as_ref()?.as_ref().ok()?;
        (self.delete_branch && !standing.kept)
            .then(|| (Branch { remote: None, name: name.to_owned() }, standing.commit.clone()))
    }

    /// What removing it does, as the form stands.
    fn plan(&self) -> RemovalPlan {
        let end = if self.end_others { self.others.clone().unwrap_or_default() } else { Vec::new() };
        RemovalPlan {
            repo: self.repo.clone(),
            path: self.path.clone(),
            head: self.head.clone(),
            end,
            force: self.discard,
            leftover: self.leftover,
            branch: self.branch_to_delete(),
        }
    }

    /// Removing it as the form stands loses nothing: it has no uncommitted
    /// changes, nothing else works in its folder, its branch, when it goes,
    /// has all its commits in a main branch (a kept one stays), and its
    /// sessions have no unsaved file, editor or program of the user's open.
    fn loses_nothing(&self) -> bool {
        let branch = match (self.branch_name(), &self.branch) {
            (None, _) => true,
            (Some(_), Some(Ok(s))) => s.kept || s.unmerged == Some(0),
            (Some(_), _) => false,
        };
        let others = self.others.as_ref().is_some_and(Vec::is_empty);
        // An editor's buffers, a dev server the user started: idle agents and
        // what they left running stop without asking.
        let users = self.running.iter().any(|t| t.users);
        !self.leftover
            && self.error.is_none()
            && self.changes == Some(Ok(0))
            && others
            && self.blocking.is_empty()
            && branch
            && self.unsaved == 0
            && !users
    }

    fn can_remove(&self) -> bool {
        // Whether the branch goes too is known before anything goes.
        let branch = self.branch_name().is_none() || self.branch.is_some();
        let changes = self.leftover
            || match &self.changes {
                None => false,
                Some(Ok(n)) => *n == 0 || self.discard,
                // git checks again, and refuses without `discard`.
                Some(Err(_)) => true,
            };
        // Deleting around a program would leave part of the folder.
        let others = self.others.as_ref().is_some_and(|o| o.is_empty() || self.end_others);
        branch && changes && others
    }
}

fn msg(m: RemoveMsg) -> Message {
    Message::RemoveWorktree(m)
}

impl App {
    pub(crate) fn update_remove(&mut self, m: RemoveMsg) -> Task<Message> {
        match m {
            RemoveMsg::Ask(path) => return self.ask_remove(path),
            RemoveMsg::Quick(tab) => return self.quick_remove(tab),
            RemoveMsg::LookedOver(tab, path, looked) => return self.looked_over(tab, path, looked),
            RemoveMsg::Changes(path, changes) => {
                if let Some(f) = self.remove_form().filter(|f| f.path == path) {
                    f.changes = Some(changes);
                }
            }
            RemoveMsg::Others(path, found) => {
                if let Some(f) = self.remove_form().filter(|f| f.path == path) {
                    f.others = Some(found);
                }
            }
            RemoveMsg::Branch(path, standing) => {
                if let Err(e) = &standing {
                    tracing::warn!(path = %path.display(), error = %e, "looking up a worktree's branch failed");
                }
                if let Some(f) = self.remove_form().filter(|f| f.path == path) {
                    f.took_branch(standing);
                }
            }
            RemoveMsg::Discard(on) => {
                if let Some(f) = self.remove_form() {
                    f.discard = on;
                }
            }
            RemoveMsg::EndOthers(on) => {
                if let Some(f) = self.remove_form() {
                    f.end_others = on;
                }
            }
            RemoveMsg::DeleteBranch(on) => {
                if let Some(f) = self.remove_form() {
                    f.delete_branch = on;
                }
            }
            RemoveMsg::Confirm => return self.confirm_remove(),
            RemoveMsg::Removed { path, result, leftover, branch } => {
                return self.removed(path, result, leftover, branch);
            }
        }
        Task::none()
    }

    fn remove_form_ref(&self) -> Option<&RemoveForm> {
        match &self.dialog {
            Some(Dialog::RemoveWorktree(f)) => Some(f),
            _ => None,
        }
    }

    pub(crate) fn remove_form(&mut self) -> Option<&mut RemoveForm> {
        match &mut self.dialog {
            Some(Dialog::RemoveWorktree(f)) => Some(f),
            _ => None,
        }
    }

    /// The removal of the worktree at `path`, running or failed.
    pub(crate) fn removal(&self, path: &Path) -> Option<&Removal> {
        self.removals.iter().find(|r| git::same_path(&r.path, path))
    }

    /// Folders of the worktrees git is removing now, for the quit dialog.
    pub(crate) fn removing_worktrees(&self) -> Vec<String> {
        self.removals.iter().filter(|r| r.failed.is_none()).map(|r| display_dir(&r.path)).collect()
    }

    /// Swaps the Worktrees dialog for the question whether to remove `path`.
    fn ask_remove(&mut self, path: PathBuf) -> Task<Message> {
        let Some(Dialog::Worktree(back)) = self.dialog.take() else { return Task::none() };
        if self.removal(&path).is_some_and(|r| r.failed.is_none()) {
            // git is at it already.
            self.dialog = Some(Dialog::Worktree(back));
            return Task::none();
        }
        let head = back
            .branches
            .as_ref()
            .and_then(|b| b.as_ref().ok())
            .and_then(|b| b.worktrees.iter().find(|w| w.path == path))
            .and_then(|w| w.head.clone());
        let (repo, tab) = (back.repo.clone(), back.tab);
        let form = self.remove_form_for(repo, tab, path, head, Some(back));
        self.dialog = Some(Dialog::RemoveWorktree(Box::new(form)));
        self.look_over_removal()
    }

    /// The question whether to remove the worktree at `path` of `repo`,
    /// asked from the session `tab`, with what is known of it at once:
    /// the sessions that close, the terminals that stop, and how an earlier
    /// attempt went. `head`: what it has checked out, as listed.
    pub(crate) fn remove_form_for(
        &self,
        repo: Repo,
        tab: TabId,
        path: PathBuf,
        head: Option<Head>,
        back: Option<Box<WorktreeForm>>,
    ) -> RemoveForm {
        let earlier = self.removal(&path).cloned();
        let leftover = earlier.as_ref().is_some_and(|r| r.leftover);
        let s = self.core.state();
        let host = repo.machine.host();
        let sessions = self.sessions_working_in(host, &path);
        let in_folder = |pane| self.stays_in(pane, host, &path);
        let (mut running, blocking): (Vec<_>, _) = self
            .running_terminals()
            .into_iter()
            .filter(|t| s.pane(t.pane).is_some_and(|p| sessions.contains(&p.tab)) || in_folder(t.pane))
            .partition(|t| s.pane(t.pane).is_some_and(|p| sessions.contains(&p.tab)));
        running.extend(self.running_editors(|t| sessions.contains(&t)));
        let unsaved = sessions.iter().map(|t| self.unsaved_in(*t)).sum();
        let head = head.or_else(|| earlier.as_ref().and_then(|r| r.head.clone()));
        RemoveForm {
            back,
            tab,
            repo,
            path,
            head,
            sessions,
            running,
            unsaved,
            blocking,
            others: None,
            end_others: false,
            changes: None,
            discard: false,
            branch: None,
            delete_branch: false,
            leftover,
            error: earlier.and_then(|r| r.failed),
        }
    }

    /// The sessions working in `path` (or below it) on the computer `host`
    /// (`None`: this one), which close with it.
    fn sessions_working_in(&self, host: Option<&str>, path: &Path) -> Vec<TabId> {
        let s = self.core.state();
        let here = |t: &termroost_core::Tab| s.project(t.project).is_some_and(|p| p.host.as_deref() == host);
        s.tabs.iter().filter(|t| here(t) && git::is_within(&s.tab_working_dir(t), path)).map(|t| t.id).collect()
    }

    /// Whether terminal `pane` has its shell in `path` on `host`: one of
    /// another session stays, moved out when idle (see `Core::leave_dir`).
    fn stays_in(&self, pane: termroost_core::PaneId, host: Option<&str>, path: &Path) -> bool {
        let s = self.core.state();
        s.pane(pane)
            .filter(|p| s.tab(p.tab).and_then(|t| s.project(t.project)).is_some_and(|p| p.host.as_deref() == host))
            .and_then(|p| p.cwd.as_deref())
            .is_some_and(|cwd| git::is_within(cwd, path))
    }

    /// The shells whose processes leave `path` another way when it goes:
    /// those of the sessions working there, which stop, and of terminals
    /// whose shell is there (see `Core::leave_dir`). What other terminals
    /// run there, such as a sub-agent's build started from its agent's
    /// terminal elsewhere, counts as another program working there.
    fn shells_leaving(&self, host: Option<&str>, path: &Path) -> Vec<u32> {
        let sessions = self.sessions_working_in(host, path);
        let s = self.core.state();
        s.panes
            .values()
            .filter(|p| sessions.contains(&p.tab) || self.stays_in(p.id, host, path))
            .filter_map(|p| self.core.terminal(p.id)?.shell_pid())
            .collect()
    }

    /// Looks the worktree of the question shown over in the background:
    /// programs working in it, its uncommitted changes, and how its branch
    /// stands.
    pub(crate) fn look_over_removal(&mut self) -> Task<Message> {
        let Some((path, leftover)) = self.remove_form_ref().map(|f| (f.path.clone(), f.leftover)) else {
            return Task::none();
        };
        let others = self.look_for_others(path.clone());
        // What is left of a worktree git forgot has no changes to count, and
        // no branch checked out.
        if leftover {
            return others;
        }
        let (tx, rx) = async_channel::bounded(1);
        let dir = path.clone();
        let repo = self.remove_form().map(|f| f.repo.clone());
        std::thread::spawn(move || {
            let _ = tx.send_blocking(repo.ok_or_else(|| "no repository".to_owned()).and_then(|r| r.changes(&dir)));
        });
        let at = path.clone();
        let changes = Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |c| {
            msg(RemoveMsg::Changes(at.clone(), c))
        });
        let branch = match self.remove_form().and_then(|f| Some((f.branch_name()?.to_owned(), f.repo.clone()))) {
            Some((name, repo)) => {
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(repo.branch_standing(&name));
                });
                Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |s| {
                    msg(RemoveMsg::Branch(path.clone(), s))
                })
            }
            None => Task::none(),
        };
        Task::batch([changes, others, branch])
    }

    /// The linked worktree session `tab` works in, as the last git read
    /// found it, unless its folder was deleted. Not the one the project's
    /// own folder is in: that goes with the project.
    pub(crate) fn worktree_of(&self, tab: &termroost_core::Tab) -> Option<&git::Status> {
        if self.gone.contains(&self.tab_place(tab)) {
            return None;
        }
        let status = self.git_of(tab).filter(|g| g.repo.is_linked())?;
        let project = self.core.state().project(tab.project)?;
        (!git::is_within(&project.working_dir, &status.repo.worktree)).then_some(status)
    }

    /// The session's quick remove button: looks the worktree it works in
    /// over in the background, as the question whether to remove it would,
    /// then removes it at once or asks (see `looked_over`).
    fn quick_remove(&mut self, tab: TabId) -> Task<Message> {
        let s = self.core.state();
        let Some(status) = s.tab(tab).and_then(|t| self.worktree_of(t)) else { return Task::none() };
        let (repo, head) = (status.repo.clone(), status.head.clone());
        let path = repo.worktree.clone();
        if self.looking_over.iter().any(|p| git::same_path(p, &path)) {
            return Task::none();
        }
        match self.removal(&path) {
            // git is at it already.
            Some(r) if r.failed.is_none() => return Task::none(),
            // It failed before: the question says why, and tries again.
            Some(_) => return self.ask_remove_alone(repo, tab, head),
            None => {}
        }
        self.looking_over.push(path.clone());
        let shells = self.shells_leaving(repo.machine.host(), &path);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(look_over(repo, &shells));
        });
        Task::perform(async move { rx.recv().await.ok() }, move |looked| {
            msg(RemoveMsg::LookedOver(tab, path.clone(), looked.map(Box::new)))
        })
    }

    /// The worktree of session `tab` at `path`, looked over: it goes at
    /// once, with its sessions and its merged branch, when nothing would be
    /// lost, nor an agent's work in progress in one of its sessions. Else
    /// the question whether to remove it says what would be.
    fn looked_over(&mut self, tab: TabId, path: PathBuf, looked: Option<Box<LookedOver>>) -> Task<Message> {
        self.looking_over.retain(|p| !git::same_path(p, &path));
        // Closed meanwhile, or removed from the Worktrees dialog.
        if self.core.state().tab(tab).is_none() || self.removal(&path).is_some_and(|r| r.failed.is_none()) {
            return Task::none();
        }
        let Some(looked) = looked else {
            let s = self.core.state();
            let Some(status) = s.tab(tab).and_then(|t| self.worktree_of(t)) else { return Task::none() };
            let (repo, head) = (status.repo.clone(), status.head.clone());
            return self.ask_remove_alone(repo, tab, head);
        };
        let LookedOver { repo, head, changes, others, branch, loose } = *looked;
        let mut form = self.remove_form_for(repo, tab, path, head, None);
        form.changes = Some(changes);
        form.others = Some(others);
        if let Some(standing) = branch {
            form.took_branch(standing);
        }
        let asks = self.quick_asks(&form, loose);
        let same = |f: &RemoveForm| git::same_path(&f.path, &form.path);
        if form.loses_nothing() && asks.is_empty() {
            tracing::info!(path = %form.path.display(), "removing a worktree from its session's button");
            // Asked about from the Worktrees dialog meanwhile: answered now.
            if self.remove_form_ref().is_some_and(same) {
                self.cancel_remove();
            }
            let removed = self.start_removal(form.plan(), None);
            return Task::batch([removed, self.after_select()]);
        }
        tracing::info!(path = %form.path.display(), ?asks, "a session's quick remove button asks first");
        // Asked about already.
        if self.remove_form_ref().is_some_and(same) {
            return Task::none();
        }
        // Not in place of another question.
        if self.dialog.is_some() {
            let name = form.path.file_name().map_or_else(|| display_dir(&form.path), |n| n.to_string_lossy().into());
            self.notice = Some(format!(
                "The worktree {name} wasn't removed: close the dialog, then click its remove button again to see why."
            ));
            return Task::none();
        }
        self.dialog = Some(Dialog::RemoveWorktree(Box::new(form)));
        Task::none()
    }

    /// Why the quick button asks about the worktree of `form` beyond what
    /// the form says. `loose`: as in [`LookedOver`].
    fn quick_asks(&self, form: &RemoveForm, loose: bool) -> Vec<Asks> {
        let s = self.core.state();
        // The agents that opened its sessions may have a sub-agent at work there.
        let openers: Vec<TabId> = form.sessions.iter().filter_map(|t| self.opened_from.get(t).copied()).collect();
        let mut panes = s.panes.values().filter(|p| form.sessions.contains(&p.tab) || openers.contains(&p.tab));
        let working = panes.any(|p| self.core.terminal(p.id).is_some_and(|h| h.agent_working()));
        let host = form.repo.machine.host();
        let projects =
            s.projects.iter().any(|p| p.host.as_deref() == host && git::is_within(&p.working_dir, &form.path));
        [(loose, Asks::Loose), (working, Asks::AgentWorking), (projects, Asks::ProjectFolder)]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, a)| a)
            .collect()
    }

    /// Asks whether to remove the worktree of `repo` that session `tab`
    /// works in, with no Worktrees dialog to go back to.
    fn ask_remove_alone(&mut self, repo: Repo, tab: TabId, head: Option<Head>) -> Task<Message> {
        if self.dialog.is_some() {
            return Task::none();
        }
        let path = repo.worktree.clone();
        let form = self.remove_form_for(repo, tab, path, head, None);
        self.dialog = Some(Dialog::RemoveWorktree(Box::new(form)));
        self.look_over_removal()
    }

    /// Looks for programs working in the folder other than the terminals'.
    fn look_for_others(&self, path: PathBuf) -> Task<Message> {
        // Only Windows keeps a folder that programs work in from being
        // deleted, and remote hosts don't run it.
        if self.remove_form_ref().is_some_and(|f| f.repo.machine.is_remote()) {
            return Task::done(msg(RemoveMsg::Others(path, Vec::new())));
        }
        let shells = self.shells_leaving(None, &path);
        let (tx, rx) = async_channel::bounded(1);
        let dir = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(detect::processes_in(&dir, &shells));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_default() }, move |found| {
            msg(RemoveMsg::Others(path.clone(), found))
        })
    }

    /// Back to the Worktrees dialog it was asked from, unless its session
    /// was closed meanwhile; else just closed.
    pub(crate) fn cancel_remove(&mut self) {
        if let Some(Dialog::RemoveWorktree(f)) = self.dialog.take()
            && let Some(back) = f.back
            && self.core.state().tab(back.tab).is_some()
        {
            self.dialog = Some(Dialog::Worktree(back));
        }
    }

    /// Removes the worktree as the dialog says. Meanwhile the Worktrees
    /// dialog it was asked from is back, unless its own session closed.
    fn confirm_remove(&mut self) -> Task<Message> {
        if !self.remove_form().is_some_and(|f| f.can_remove()) {
            return Task::none();
        }
        // Removed meanwhile from elsewhere, such as a session's quick button.
        if self.remove_form_ref().is_some_and(|f| self.removal(&f.path).is_some_and(|r| r.failed.is_none())) {
            self.cancel_remove();
            return Task::none();
        }
        let Some(Dialog::RemoveWorktree(f)) = self.dialog.take() else { return Task::none() };
        let removed = self.start_removal(f.plan(), None);
        if let Some(back) = f.back
            && self.core.state().tab(back.tab).is_some()
        {
            self.dialog = Some(Dialog::Worktree(back));
        }
        Task::batch([removed, self.after_select()])
    }

    /// Closes the worktree's sessions (and ends `plan.end`), then has git
    /// remove it on a thread once their processes are gone. After git left
    /// part of the folder, deletes the rest. The agent that asked for it, if
    /// one did, hears how it went. The sessions closed: follow with
    /// [`App::after_select`].
    pub(crate) fn start_removal(&mut self, plan: RemovalPlan, asked: Option<McpRemoval>) -> Task<Message> {
        let RemovalPlan { repo, path, head, end: others, force, leftover: was_leftover, branch } = plan;
        let mut left = self.leave_folder(repo.machine.host(), &path);
        // Nor do language servers let go of it, started for a file or a map,
        // nor a map that another session has open of it.
        if repo.machine.host().is_none() {
            self.close_maps_in(&path);
            left.pids.extend(self.lsp.hub.end_in(&path));
        }
        if let Some(earlier) = self.removal(&path)
            && earlier.banner.is_some()
            && earlier.banner == self.error
        {
            self.error = None;
        }
        self.removals.retain(|r| !git::same_path(&r.path, &path));
        self.removals.push(Removal {
            common_dir: repo.common_dir.clone(),
            path: path.clone(),
            host: repo.machine.host().map(str::to_owned),
            head,
            failed: None,
            leftover: false,
            banner: None,
            asked,
        });
        let (tx, rx) = async_channel::bounded(1);
        let target = path.clone();
        std::thread::spawn(move || {
            left.pids.extend(detect::end_processes(&others));
            if !left.wait(EXIT_WAIT) {
                tracing::warn!(path = %target.display(), "processes still running in a worktree being removed");
            }
            let result =
                if was_leftover { repo.remove_leftover(&target) } else { repo.remove_worktree(&target, force) };
            let exists = || repo.machine.are_dirs(std::slice::from_ref(&target)).is_some_and(|d| d == [true]);
            let leftover = result.is_err() && exists() && repo.has_worktree(&target) == Ok(false);
            // Once git no longer has it checked out. The worktree `repo` was
            // found in may be the one just removed.
            let branch = branch.filter(|_| result.is_ok() || leftover).map(|(branch, commit)| {
                let deleted = repo.at_main_worktree().delete_branches(&[(branch.clone(), commit)]);
                (branch.name, deleted)
            });
            let _ = tx.send_blocking((result, leftover, branch));
        });
        Task::perform(
            async move { rx.recv().await.unwrap_or_else(|e| (Err(e.to_string()), false, None)) },
            move |(result, leftover, branch)| msg(RemoveMsg::Removed { path: path.clone(), result, leftover, branch }),
        )
    }

    /// Closes the sessions working in `path` on the computer `host` (`None`:
    /// this one), as [`termroost_core::Core::leave_dir`] does, and what the
    /// app keeps of them. The processes to wait for include the editors of
    /// their open files.
    pub(crate) fn leave_folder(&mut self, host: Option<&str>, path: &Path) -> LeftDir {
        let mut left = self.core.leave_dir(host, path);
        for tab in left.closed.clone() {
            self.grids.remove(&tab);
            self.activity.remove(&tab);
            // A file open in Neovim keeps it running in the folder.
            let editors = self.drop_session_files(tab);
            left.pids.extend(editors);
        }
        left
    }

    /// git is done with the worktree at `path`: it is gone, or the Worktrees
    /// dialog says why not on its row (a banner does when the dialog is closed).
    /// Its branch was deleted too, or the dialog (or a banner) says why not.
    fn removed(
        &mut self,
        path: PathBuf,
        result: Result<(), String>,
        leftover: bool,
        branch: Option<(String, Result<(), String>)>,
    ) -> Task<Message> {
        let Some(i) = self.removals.iter().position(|r| r.path == path) else { return Task::none() };
        let common_dir = self.removals[i].common_dir.clone();
        if let Some(asked) = self.removals[i].asked.take() {
            asked.answer(&path, &result, leftover, branch.as_ref());
        }
        // The banner put up about the worktree.
        let mut banner_up = None;
        match result {
            Ok(()) => {
                tracing::info!(path = %path.display(), "worktree removed");
                self.removals.remove(i);
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, leftover, "removing a worktree failed");
                let banner = self.worktrees_of(&common_dir).is_none().then(|| {
                    let name =
                        path.file_name().map_or_else(|| display_dir(&path), |n| n.to_string_lossy().into_owned());
                    if leftover {
                        format!("The worktree {name} is gone from git, but part of its folder is left: {e}")
                    } else {
                        format!("git did not remove the worktree {name}: {e}")
                    }
                });
                if banner.is_some() {
                    self.error.clone_from(&banner);
                    banner_up.clone_from(&banner);
                }
                let r = &mut self.removals[i];
                r.failed = Some(e);
                r.leftover = leftover;
                r.banner = banner;
            }
        }
        match branch {
            Some((name, Ok(()))) => tracing::info!(branch = %name, "deleted the branch of a removed worktree"),
            Some((name, Err(e))) => {
                tracing::warn!(branch = %name, error = %e, "deleting the branch of a removed worktree failed");
                let line = format!("Did not delete the branch {name}: {e}");
                match self.worktrees_of(&common_dir) {
                    Some(f) => f.error = Some(line),
                    // Under the one about the worktree, if it put one up.
                    None => {
                        self.error = Some(match banner_up {
                            Some(b) => format!("{b}\n{line}"),
                            None => line,
                        });
                    }
                }
            }
            None => {}
        }
        Task::batch([self.reload_worktrees(&common_dir), self.read_git()])
    }

    /// Brings the failed removals of a repository in line with git's list
    /// of its worktrees: one whose folder is gone meanwhile is dropped, one
    /// git no longer lists is left over, one it still lists is not.
    pub(crate) fn settle_removals(&mut self, common_dir: &Path, listed: &[PathBuf]) {
        self.removals.retain_mut(|r| {
            if r.failed.is_none() || !git::same_path(&r.common_dir, common_dir) {
                return true;
            }
            // (What is left on a host shows until it is deleted from here.)
            if r.host.is_none() && !r.path.exists() {
                return false;
            }
            r.leftover = !listed.iter().any(|p| git::same_path(p, &r.path));
            true
        });
    }

    pub(crate) fn view_remove<'a>(&'a self, f: &'a RemoveForm) -> DialogParts<'a> {
        let s = self.core.state();
        let project = s.tab(f.tab).map(|t| t.project);
        let mut col = column![].spacing(12);

        let mut what = row![].spacing(8).align_y(Alignment::Center);
        if let Some(head) = &f.head {
            what = what.push(branch_label(head, 13.0, 40));
        }
        col = col.push(
            container(what.push(muted_text(display_dir(&f.path)).size(12)))
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::list_box),
        );
        col = col.push(
            text(match (f.branch_name(), &f.branch) {
                (Some(b), Some(Ok(s))) if s.kept => {
                    format!("This deletes the folder and everything in it. The branch {b} is kept.")
                }
                _ => "This deletes the folder and everything in it.".to_owned(),
            })
            .size(13),
        );

        let names: Vec<String> = f
            .sessions
            .iter()
            .filter_map(|t| s.tab(*t))
            .map(|t| match s.project(t.project) {
                Some(p) if Some(t.project) != project => format!("{} ({})", t.title, p.name),
                _ => t.title.clone(),
            })
            .collect();
        // Said when it was asked from another worktree's list.
        let from_list = f.back.as_ref().is_some_and(|b| f.sessions.contains(&b.tab));
        let this_one = if from_list { ", this one included" } else { "" };
        col = col.push(
            text(match names.len() {
                0 => "No session works there.".to_owned(),
                1 => format!("It closes the session working there{this_one}: {}.", names[0]),
                n => format!("It closes the {n} sessions working there{this_one}: {}.", names.join(", ")),
            })
            .size(13),
        );
        if f.unsaved > 0 {
            col = col.push(ui::note_text(Tone::Warning, crate::dialogs::unsaved_note(f.unsaved).trim().to_owned()));
        }
        if !f.running.is_empty() {
            let lines = f.running.iter().map(|t| muted_text(format!("{}: {}", t.place, t.programs)).size(12).into());
            col = col.push(column![text("These stop:").size(13), column(lines).spacing(2).padding([0, 12])].spacing(4));
        }
        for t in &f.blocking {
            col = col.push(ui::note_text(
                Tone::Danger,
                format!(
                    "{} has a terminal in this folder running {}. Stop it first, or git may not be able to delete \
                     the folder.",
                    t.place, t.programs
                ),
            ));
        }
        if let Some(others) = f.others.as_ref().filter(|o| !o.is_empty()) {
            col = col.push(ui::note(
                Tone::Warning,
                column![
                    text(format!(
                        "Other programs work in this folder, and it cannot be deleted while they run: {}.",
                        program_list(others.iter().map(|p| p.name.as_str()))
                    ))
                    .size(13),
                    ui::check(f.end_others).label("End them").on_toggle(|on| msg(RemoveMsg::EndOthers(on))),
                ]
                .spacing(8),
            ));
        }

        let changes: Element<'_, Message> = match &f.changes {
            None => muted_text("Checking for uncommitted changes…").size(12).into(),
            Some(Ok(0)) => muted_text("No uncommitted changes.").size(12).into(),
            Some(Ok(n)) => ui::note(
                Tone::Warning,
                column![
                    text(format!(
                        "It has {n} uncommitted change{}: edited files, or new files git does not ignore.",
                        if *n == 1 { "" } else { "s" }
                    ))
                    .size(13),
                    ui::check(f.discard).label("Delete them too").on_toggle(|on| msg(RemoveMsg::Discard(on))),
                ]
                .spacing(8),
            ),
            Some(Err(e)) => ui::note_text(Tone::Danger, format!("git could not check for changes: {e}")),
        };
        // Once the worktree is gone from git, what is left of it just goes.
        if !f.leftover {
            col = col.push(changes);
        }
        if let Some(b) = f.branch_name()
            && let Some(branch) = view_branch(f, b)
        {
            col = col.push(branch);
        }
        if let Some(e) = &f.error {
            col = col.push(ui::note_text(
                Tone::Danger,
                if f.leftover {
                    format!("The worktree is gone from git, but part of its folder is left: {e}")
                } else {
                    format!("git did not remove it: {e}")
                },
            ));
        }

        let label = if f.leftover { "Delete the rest" } else { "Remove worktree" };
        let back = if f.back.is_some() { "Back" } else { "Cancel" };
        DialogParts::new("Remove worktree?", col)
            .button(ui::secondary(back).on_press(Message::DialogCancel))
            .button(ui::danger(label).on_press_maybe(f.can_remove().then(|| msg(RemoveMsg::Confirm))))
    }
}

/// Looks the worktree of `repo` over for a session's quick remove button.
/// `shells`: those whose programs leave the folder another way (see
/// `App::shells_leaving`). Blocks on git.
pub(crate) fn look_over(repo: Repo, shells: &[u32]) -> LookedOver {
    let dir = repo.worktree.clone();
    // As it is now: the last read may be from before a checkout.
    let head = repo.head();
    let changes = repo.changes(&dir);
    // As `look_for_others`: only Windows keeps a folder programs work in.
    let others = if repo.machine.is_remote() { Vec::new() } else { detect::processes_in(&dir, shells) };
    let branch = match &head {
        Some(Head::Branch(name)) => Some(repo.branch_standing(name)),
        _ => None,
    };
    let loose = branch.is_none() && !matches!(repo.unmerged(), Ok(Some(u)) if u.commits == 0);
    LookedOver { repo, head, changes, others, branch, loose }
}

/// Whether the worktree's branch `b` goes too: ticked for a merged one, a
/// warning to tick through for one that may hold work found nowhere else.
/// Nothing for one that is kept, which the dialog says.
fn view_branch<'a>(f: &RemoveForm, b: &str) -> Option<Element<'a, Message>> {
    let toggle =
        |label: String| ui::check(f.delete_branch).label(label).on_toggle(|on| msg(RemoveMsg::DeleteBranch(on)));
    let standing = match &f.branch {
        None => return Some(muted_text(format!("Checking the branch {b}…")).size(12).into()),
        Some(Err(e)) => {
            return Some(ui::note_text(Tone::Danger, format!("Could not check the branch {b}, so it is kept: {e}")));
        }
        Some(Ok(s)) if s.kept => return None,
        Some(Ok(s)) => s,
    };
    let warning = match standing.unmerged {
        Some(0) => return Some(toggle(format!("Delete the branch {b} too")).into()),
        Some(n) => format!("{b} has {}.", unmerged_label(n, &standing.mains)),
        None => format!("There is no main branch to tell whether {b} is merged."),
    };
    Some(ui::note(
        Tone::Warning,
        column![text(warning).size(13), toggle("Delete the branch too".to_owned())].spacing(8),
    ))
}

/// Program names with how many of each run, most first:
/// `conhost.exe ×3, cmd.exe ×2, more.com`.
pub(crate) fn program_list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match counts.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let items: Vec<String> =
        counts.iter().map(|(name, n)| if *n == 1 { (*name).to_owned() } else { format!("{name} ×{n}") }).collect();
    items.join(", ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn program_lists() {
        let names = ["cmd.exe", "conhost.exe", "more.com", "conhost.exe", "cmd.exe", "conhost.exe"];
        assert_eq!(program_list(names.into_iter()), "conhost.exe ×3, cmd.exe ×2, more.com");
        assert_eq!(program_list(["node.exe"].into_iter()), "node.exe");
    }

    fn form(head: Option<Head>) -> RemoveForm {
        let repo = Repo {
            machine: Default::default(),
            worktree: "/app".into(),
            git_dir: "/app/.git".into(),
            common_dir: "/app/.git".into(),
        };
        let back = WorktreeForm {
            tab: TabId(1),
            project: termroost_core::ProjectId(1),
            from: "/app".into(),
            repo,
            head: None,
            branch: String::new(),
            base: None,
            path: String::new(),
            path_edited: false,
            move_session: false,
            branches: None,
            creating: false,
            error: None,
        };
        RemoveForm {
            repo: back.repo.clone(),
            tab: back.tab,
            back: Some(Box::new(back)),
            path: "/app-feature".into(),
            head,
            sessions: Vec::new(),
            running: Vec::new(),
            unsaved: 0,
            blocking: Vec::new(),
            others: Some(Vec::new()),
            end_others: false,
            changes: Some(Ok(0)),
            discard: false,
            branch: None,
            delete_branch: false,
            leftover: false,
            error: None,
        }
    }

    fn standing(kept: bool, unmerged: Option<usize>) -> Result<BranchStanding, String> {
        Ok(BranchStanding { commit: "abc".into(), kept, unmerged, mains: vec!["master".into()] })
    }

    #[test]
    fn a_merged_branch_goes_with_its_worktree() {
        let mut f = form(Some(Head::Branch("feature".into())));
        assert!(!f.can_remove(), "not until it is known whether the branch goes");
        f.took_branch(standing(false, Some(0)));
        assert!(f.can_remove());
        let feature = Branch { remote: None, name: "feature".into() };
        assert_eq!(f.branch_to_delete(), Some((feature, "abc".to_owned())));
        f.delete_branch = false;
        assert_eq!(f.branch_to_delete(), None, "unticked");
    }

    #[test]
    fn other_branches_stay_unless_asked() {
        let mut f = form(Some(Head::Branch("feature".into())));
        f.took_branch(standing(false, Some(2)));
        assert_eq!(f.branch_to_delete(), None, "commits in no main branch");
        f.delete_branch = true;
        assert!(f.branch_to_delete().is_some());

        f.took_branch(standing(false, None));
        assert_eq!(f.branch_to_delete(), None, "no main branch to tell");

        f.took_branch(standing(true, Some(0)));
        f.delete_branch = true;
        assert_eq!(f.branch_to_delete(), None, "marked main or Keep");

        f.took_branch(Err("broken marks".into()));
        assert!(f.can_remove() && f.branch_to_delete().is_none());

        // Detached, or what is left of a worktree git forgot: no branch to wait for.
        assert!(form(Some(Head::Detached("abc1234".into()))).can_remove());
        let mut left = form(Some(Head::Branch("feature".into())));
        left.leftover = true;
        assert!(left.can_remove() && left.branch_name().is_none());
    }

    #[test]
    fn nothing_is_lost_when_the_work_is_elsewhere_too() {
        let mut f = form(Some(Head::Branch("feature".into())));
        f.took_branch(standing(false, Some(0)));
        assert!(f.loses_nothing());
        f.took_branch(standing(true, Some(4)));
        assert!(f.loses_nothing(), "a kept branch stays");
        for unmerged in [Some(2), None] {
            f.took_branch(standing(false, unmerged));
            assert!(!f.loses_nothing(), "{unmerged:?}");
        }
        f.took_branch(Err("broken marks".into()));
        assert!(!f.loses_nothing());

        let lost = |change: fn(&mut RemoveForm)| {
            let mut f = form(Some(Head::Branch("feature".into())));
            f.took_branch(standing(false, Some(0)));
            change(&mut f);
            !f.loses_nothing()
        };
        assert!(lost(|f| f.changes = Some(Ok(1))));
        assert!(lost(|f| f.changes = Some(Err("no git".into()))));
        assert!(lost(|f| f.changes = None));
        assert!(lost(|f| f.others = None));
        assert!(lost(|f| {
            let pane = termroost_core::PaneId(9);
            let place = "logs · app".into();
            f.blocking = vec![RunningTerminal { pane, place, programs: "vim".into(), agent: false, users: true }];
        }));
        // In a session that closes: a program of the user's, an editor
        // included, or a file not saved. An idle agent stops without asking.
        assert!(lost(|f| {
            let pane = termroost_core::PaneId(9);
            let place = "feature · app".into();
            f.running = vec![RunningTerminal { pane, place, programs: "vim".into(), agent: false, users: true }];
        }));
        assert!(lost(|f| f.unsaved = 1));
        assert!(!lost(|f| {
            let pane = termroost_core::PaneId(9);
            let (place, programs) = ("feature · app".into(), "Claude Code".into());
            f.running = vec![RunningTerminal { pane, place, programs, agent: true, users: false }];
        }));
        assert!(lost(|f| f.leftover = true));
        assert!(lost(|f| f.error = Some("Permission denied".into())));
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        let mut git = std::process::Command::new("git");
        git.args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]);
        git.arg("-C").arg(dir).args(args).output().is_ok_and(|o| o.status.success())
    }

    /// An app whose project is a repository with a worktree beside it on
    /// the branch `feature`, with a session there, its git read. `None`
    /// without git.
    pub(crate) fn app_with_worktree(dir: &Path) -> Option<(App, TabId, PathBuf)> {
        use termroost_core::{Command, Config, Core, Outcome};

        let root = dir.join("app");
        std::fs::create_dir_all(&root).unwrap();
        let made = git(&root, &["init", "-q", "-b", "main"])
            && git(&root, &["commit", "-q", "--allow-empty", "-m", "first"])
            && git(&root, &["worktree", "add", "-q", "-b", "feature", "../app-feature"]);
        if !made {
            return None;
        }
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
        // A shell at its prompt, with nothing of the user's running in it.
        let waits = if cfg!(windows) { "cmd /q" } else { "sh" };
        core.dispatch(Command::SetDefaultShell(Some(waits.into()))).unwrap();
        let created = Command::CreateProject { name: "app".into(), working_dir: root.clone(), shell: None, host: None };
        let Ok(Outcome::Project(project)) = core.dispatch(created) else { panic!("no project") };
        let worktree = dir.join("app-feature");
        let created =
            Command::CreateTab { project, title: Some("feature".into()), working_dir: Some(worktree.clone()) };
        let Ok(Outcome::Tab(tab)) = core.dispatch(created) else { panic!("no session") };
        let mut app = App::new(core, None).0;
        let statuses = [&root, &worktree].map(|d| ((None, d.clone()), git::Status::of(d))).to_vec();
        let _ = app.update(Message::GitStatus { statuses, gone: Vec::new() });
        Some((app, tab, worktree))
    }

    #[test]
    fn only_the_shells_that_leave_the_worktree_are_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let Some((app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let shell = |tab: TabId| {
            let pane = app.core.state().tab(tab).unwrap().layout.first_pane();
            let terminal = app.core.terminal(pane).expect("a terminal");
            // It starts in the background.
            wait_for("a shell", || terminal.shell_pid().is_some());
            terminal.shell_pid().unwrap()
        };
        // Its session's shell stops with it. What runs below another
        // terminal's, working elsewhere, is another program if it works there.
        let main = app.core.state().tabs.iter().find(|t| t.id != tab).unwrap().id;
        let (here, elsewhere) = (shell(tab), shell(main));
        assert_eq!(app.shells_leaving(None, &worktree), [here]);
        assert_ne!(elsewhere, here);
    }

    /// Clicks the quick remove button of session `tab`, and has the
    /// worktree looked over as the thread would.
    fn quick_remove(app: &mut App, tab: TabId, worktree: &Path) {
        let _ = app.update(msg(RemoveMsg::Quick(tab)));
        assert_eq!(app.looking_over, [worktree.to_path_buf()], "looked over in the background");
        let s = app.core.state();
        let status = s.tab(tab).and_then(|t| app.worktree_of(t)).expect("in a worktree");
        let looked = look_over(status.repo.clone(), &app.shells_leaving(None, worktree));
        let _ = app.update(msg(RemoveMsg::LookedOver(tab, worktree.to_path_buf(), Some(Box::new(looked)))));
        assert!(app.looking_over.is_empty());
    }

    fn shown_form(app: &App) -> &RemoveForm {
        match &app.dialog {
            Some(Dialog::RemoveWorktree(f)) => f,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_quick_button_removes_a_worktree_at_once_when_nothing_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        // Only sessions in a linked worktree have the button.
        let s = app.core.state();
        let main = s.tabs.iter().find(|t| t.id != tab).unwrap();
        assert!(app.worktree_of(main).is_none());

        quick_remove(&mut app, tab, &worktree);
        assert!(app.dialog.is_none(), "nothing asked");
        assert!(app.core.state().tab(tab).is_none(), "its session closed at once");
        assert!(app.removal(&worktree).is_some_and(|r| r.failed.is_none()));
        // git removes it in the background, then its merged branch.
        let root = dir.path().join("app");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while worktree.exists() || git(&root, &["rev-parse", "--verify", "-q", "refs/heads/feature"]) {
            assert!(std::time::Instant::now() < deadline, "the worktree or its branch is still there");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[test]
    fn the_quick_button_of_another_session_leaves_the_one_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let main = app.core.state().tabs.iter().find(|t| t.id != tab).unwrap().id;
        let _ = app.update(Message::SelectTab(main));
        quick_remove(&mut app, tab, &worktree);
        assert!(app.dialog.is_none(), "nothing asked");
        assert!(app.core.state().tab(tab).is_none(), "its session closed at once");
        assert_eq!(app.active_tab_id(), Some(main));
        // git is done before its folder goes.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let root = dir.path().join("app");
        while worktree.exists() || git(&root, &["rev-parse", "--verify", "-q", "refs/heads/feature"]) {
            assert!(std::time::Instant::now() < deadline, "the worktree or its branch is still there");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[test]
    fn the_quick_button_asks_when_work_would_be_lost() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };

        // An uncommitted change: asked, with no Worktrees dialog to go back
        // to. Cancelled, nothing happens.
        std::fs::write(worktree.join("notes.txt"), "x\n").unwrap();
        quick_remove(&mut app, tab, &worktree);
        let f = shown_form(&app);
        assert!(f.back.is_none() && f.sessions == [tab]);
        assert_eq!(f.changes, Some(Ok(1)), "looked over already");
        assert!(!f.can_remove(), "until the changes are to go too");
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog.is_none() && app.core.state().tab(tab).is_some() && app.removals.is_empty());

        // Committed, on the branch only: asked, the branch unticked.
        assert!(git(&worktree, &["add", "-A"]) && git(&worktree, &["commit", "-q", "-m", "notes"]));
        quick_remove(&mut app, tab, &worktree);
        let f = shown_form(&app);
        assert_eq!(f.branch.as_ref().and_then(|b| b.as_ref().ok()).and_then(|b| b.unmerged), Some(1));
        assert!(f.can_remove() && !f.delete_branch);

        // Removed from there, the branch stays.
        let _ = app.update(msg(RemoveMsg::Confirm));
        assert!(app.dialog.is_none() && app.core.state().tab(tab).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while worktree.exists() {
            assert!(std::time::Instant::now() < deadline, "git did not remove the worktree");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(git(&dir.path().join("app"), &["rev-parse", "--verify", "-q", "refs/heads/feature"]));
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[test]
    fn the_quick_button_looks_at_what_is_checked_out_now() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        // Since the last read, a commit on no branch, as a rebase stopped
        // halfway leaves one.
        assert!(git(&worktree, &["checkout", "-q", "--detach"]));
        assert!(git(&worktree, &["commit", "-q", "--allow-empty", "-m", "loose"]));
        quick_remove(&mut app, tab, &worktree);
        let f = shown_form(&app);
        assert!(matches!(f.head, Some(Head::Detached(_))), "{:?}", f.head);
        assert!(app.core.state().tab(tab).is_some() && app.removals.is_empty());
    }

    #[test]
    fn programs_another_terminal_runs_in_the_worktree_are_asked_about() {
        use termroost_core::{Command, Outcome};

        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        // A sub-agent's build in the worktree, started from its agent's
        // terminal elsewhere.
        let elsewhere = dir.path().join("agents");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let builds = if cfg!(windows) {
            format!("cmd /c \"cd /d {} && ping -n 60 127.0.0.1 > nul\"", worktree.display())
        } else {
            format!("sh -c \"cd '{}' && exec sleep 60\"", worktree.display())
        };
        let agents =
            Command::CreateProject { name: "agents".into(), working_dir: elsewhere, shell: Some(builds), host: None };
        let Some(Outcome::Project(agents)) = app.dispatch(agents) else { panic!("no project") };
        let agents = app.core.state().tabs_of(agents).next().unwrap().id;
        wait_for("the build starts", || !detect::processes_in(&worktree, &[]).is_empty());

        quick_remove(&mut app, tab, &worktree);
        let f = shown_form(&app);
        assert!(f.others.as_ref().is_some_and(|o| !o.is_empty()), "{:?}", f.others);
        assert!(app.core.state().tab(tab).is_some() && app.removals.is_empty());
        let _ = app.update(Message::DialogCancel);
        app.dispatch(Command::DeleteTab(agents));
    }

    #[test]
    fn a_worktree_with_a_projects_folder_in_it_is_asked_about() {
        use termroost_core::{Command, Outcome};

        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let own =
            Command::CreateProject { name: "feature".into(), working_dir: worktree.clone(), shell: None, host: None };
        let Some(Outcome::Project(own)) = app.dispatch(own) else { panic!("no project") };
        // Its own sessions have no button: the folder goes with the project.
        let s = app.core.state();
        assert!(app.worktree_of(s.tabs_of(own).next().unwrap()).is_none());
        // Another project's session there asks before it goes.
        quick_remove(&mut app, tab, &worktree);
        assert!(shown_form(&app).sessions.len() == 2 && app.removals.is_empty());
    }

    #[test]
    fn a_worktree_asked_about_meanwhile_is_removed_once() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, tab, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let s = app.core.state();
        let main = s.tabs.iter().find(|t| t.id != tab).unwrap().id;
        let status = s.tab(tab).and_then(|t| app.worktree_of(t)).unwrap();
        let (repo, head) = (status.repo.clone(), status.head.clone());
        // Ready to confirm, as from the Worktrees dialog.
        let asked = |app: &App| {
            let mut f = app.remove_form_for(repo.clone(), main, worktree.clone(), head.clone(), None);
            (f.changes, f.others) = (Some(Ok(0)), Some(Vec::new()));
            f.took_branch(standing(false, Some(0)));
            Some(Dialog::RemoveWorktree(Box::new(f)))
        };

        // Asked about while the quick button looks it over: that question
        // is answered when it goes.
        let _ = app.update(msg(RemoveMsg::Quick(tab)));
        app.dialog = asked(&app);
        let looked = look_over(repo.clone(), &app.shells_leaving(None, &worktree));
        let _ = app.update(msg(RemoveMsg::LookedOver(tab, worktree.clone(), Some(Box::new(looked)))));
        assert!(app.dialog.is_none());
        assert!(app.core.state().tab(tab).is_none() && app.removals.len() == 1);

        // A question still open can't start it again.
        app.dialog = asked(&app);
        let _ = app.update(msg(RemoveMsg::Confirm));
        assert!(app.dialog.is_none() && app.removals.len() == 1);
        wait_for("git removes the worktree", || !worktree.exists());
    }
}
