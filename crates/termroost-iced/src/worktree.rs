//! The Worktrees dialog: switching a session to another git worktree of its
//! repository, opening a new session in one, or making a new worktree (in a
//! new session, or this one when asked).
//!
//! New worktrees go beside the repository (so on the same drive), named
//! `<repository>-<branch>`. Removing one is in [`crate::worktree_remove`].

use std::path::{Path, PathBuf};

use iced::widget::{column, container, operation, pick_list, row, space, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::git::{self, Branches, Head, Plan, Repo, Worktree};
use termroost_core::{Command, Machine, Outcome, ProjectId, TabId};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message, expand_home};
use crate::dialogs::DialogParts;
use crate::sidebar::{branch_label, display_dir, muted_text, short_dir};
use crate::theme::{self, SEMIBOLD, TEXT, Tone};
use crate::ui::{self, field};
use crate::worktree_remove::{Removal, RemoveMsg};

/// State of the Worktrees dialog.
#[derive(Clone, Debug)]
pub struct WorktreeForm {
    pub tab: TabId,
    /// The session's project, which remembers where new branches start.
    pub project: ProjectId,
    /// The session's directory when the dialog opened.
    pub from: PathBuf,
    pub repo: Repo,
    pub head: Option<Head>,
    pub branch: String,
    /// The branch a new branch starts from; `None`: the session's current
    /// commit. Starts as the project's last one.
    pub base: Option<String>,
    pub path: String,
    /// The location was typed in, so it no longer follows the branch name.
    pub path_edited: bool,
    /// A new worktree takes this session along; otherwise it gets a new session.
    pub move_session: bool,
    /// Branches and worktrees, read in the background when the dialog opens.
    pub branches: Option<Result<Branches, String>>,
    /// git is making the worktree.
    pub creating: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum WorktreeMsg {
    /// Open the dialog for this session, on screen or not.
    Open(TabId),
    Loaded(TabId, Result<Branches, String>),
    /// Move the session to this existing worktree.
    Switch(PathBuf),
    /// Open a new session in this existing worktree.
    NewSession(PathBuf),
    MoveSession(bool),
    Branch(String),
    Base(String),
    Path(String),
    Submit,
    Created {
        tab: TabId,
        branch: String,
        path: PathBuf,
        plan: Plan,
        base: Option<String>,
        result: Result<(), String>,
    },
}

impl WorktreeForm {
    /// What submitting would do; `None` until there is a branch name and the
    /// branches are known.
    fn plan(&self) -> Option<Plan> {
        let name = self.branch.trim();
        match &self.branches {
            Some(Ok(b)) if !name.is_empty() => Some(b.plan(name)),
            _ => None,
        }
    }

    /// The typed location; a relative one is taken beside the working tree.
    fn target(&self) -> Option<PathBuf> {
        let typed = self.path.trim();
        if typed.is_empty() {
            return None;
        }
        let machine = &self.repo.machine;
        let path = match machine {
            Machine::Local => expand_home(typed),
            // `~` is the home folder there.
            Machine::Remote(host) => match (typed.strip_prefix("~/").or((typed == "~").then_some("")), host.home()) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => typed.into(),
            },
        };
        if path.is_absolute() {
            return Some(path);
        }
        self.repo.worktree.parent().map(|beside| machine.native(beside.join(path)))
    }

    /// The commit a new branch starts from, as shown to the user.
    fn base_label(&self) -> String {
        match (&self.base, &self.head) {
            (Some(base), _) => base.clone(),
            (None, Some(Head::Branch(b))) => b.clone(),
            (None, Some(Head::Detached(c))) => c.clone(),
            (None, None) => "HEAD".into(),
        }
    }

    /// The branch shown picked in the Start from menu: the session's own
    /// until another is picked. `None` when the session is on no branch.
    fn base_picked(&self) -> Option<String> {
        self.base.clone().or_else(|| match &self.head {
            Some(Head::Branch(b)) => Some(b.clone()),
            _ => None,
        })
    }

    /// Forgets a remembered base branch the repository no longer has.
    fn drop_missing_base(&mut self) {
        if let (Some(base), Some(Ok(b))) = (&self.base, &self.branches)
            && !b.local.contains(base)
            && !b.remote.contains(base)
        {
            self.base = None;
        }
    }

    /// What making it would do to the branches, or why it can't be made.
    /// `listed`: the worktrees there are show above.
    pub(crate) fn view_hint(&self, listed: bool) -> Element<'_, Message> {
        let name = self.branch.trim();
        let (hint, problem) = match (&self.branches, self.plan()) {
            (None, _) => ("Looking up branches…".to_owned(), false),
            (Some(Err(_)), _) => ("git could not list the branches.".to_owned(), true),
            (_, None) => ("A new branch, or one that already exists.".to_owned(), false),
            (_, Some(Plan::NewBranch)) => (format!("Creates the branch {name} from {}.", self.base_label()), false),
            (_, Some(Plan::Existing)) => (format!("Checks out the existing branch {name}."), false),
            (_, Some(Plan::Track(remote))) => (format!("Creates {name} tracking {remote}."), false),
            (Some(Ok(b)), Some(Plan::CheckedOut(dir))) if b.worktrees.iter().any(|w| w.path == dir && w.prunable) => (
                format!("{name} is checked out in {}, which is gone. Run git worktree prune first.", display_dir(&dir)),
                true,
            ),
            (_, Some(Plan::CheckedOut(_))) if listed => {
                (format!("{name} has a worktree already; switch to it above."), true)
            }
            (_, Some(Plan::CheckedOut(_))) => (format!("{name} has a worktree already."), true),
        };
        if problem { problem_text(hint).into() } else { muted_text(hint).size(12).into() }
    }

    /// The menu of branches a new one can start from: the local ones, then
    /// the remotes'.
    pub(crate) fn view_base(&self) -> Element<'_, Message> {
        let names: Vec<String> = match &self.branches {
            Some(Ok(b)) => b.local.iter().chain(&b.remote).cloned().collect(),
            _ => Vec::new(),
        };
        let detached = self.head.as_ref().map(|h| h.to_string()).unwrap_or_else(|| "HEAD".into());
        pick_list(names, self.base_picked(), |v| msg(WorktreeMsg::Base(v)))
            .placeholder(detached)
            .text_size(TEXT)
            .padding([6, 10])
            .width(Length::Fill)
            .style(theme::dropdown)
            .menu_style(theme::dropdown_menu)
            .into()
    }

    pub(crate) fn can_submit(&self) -> bool {
        match self.plan() {
            _ if self.creating => false,
            None | Some(Plan::CheckedOut(_)) => false,
            Some(_) => self.target().is_some(),
        }
    }
}

fn msg(m: WorktreeMsg) -> Message {
    Message::Worktree(m)
}

/// Reads the repository's branches and worktrees on a thread, for the
/// Worktrees dialog of `tab`.
fn load_worktrees(tab: TabId, repo: Repo) -> Task<Message> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(repo.branches());
    });
    Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |r| {
        msg(WorktreeMsg::Loaded(tab, r))
    })
}

/// Width of a worktree's Remove button, kept free on the main one's row.
const REMOVE_WIDTH: f32 = 66.0;

fn small_button(label: &str) -> iced::widget::Button<'_, Message> {
    ui::small(label, theme::button_secondary)
}

/// A heading over a part of the dialog.
fn subheading(label: &str) -> text::Text<'_> {
    text(label).size(13).font(SEMIBOLD)
}

/// Small text about something that went wrong.
fn problem_text<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).size(12).style(|t: &iced::Theme| text::Style { color: Some(t.extended_palette().danger.base.color) })
}

/// A row of the worktree list: its branch and folder, why removing it
/// failed (if it did), then `actions`.
fn worktree_row<'a>(
    head: Option<&Head>,
    path: &Path,
    removal: Option<&Removal>,
    actions: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut about = column![].spacing(2).width(Length::Fill);
    if let Some(head) = head {
        about = about.push(branch_label(head, 13.0, 40));
    }
    about = about.push(muted_text(short_dir(path, 52)).size(12).wrapping(text::Wrapping::None));
    if let Some(r) = removal
        && let Some(e) = &r.failed
    {
        about = about.push(problem_text(if r.leftover {
            format!("Gone from git, but part of its folder is left: {e}")
        } else {
            format!("git did not remove it: {e}")
        }));
    }
    row(std::iter::once(about.into()).chain(actions)).spacing(8).align_y(Alignment::Center).padding([8, 12]).into()
}

impl App {
    pub(crate) fn update_worktree(&mut self, m: WorktreeMsg) -> Task<Message> {
        match m {
            WorktreeMsg::Open(tab) => return self.open_worktree_dialog(tab),
            WorktreeMsg::Loaded(tab, result) => {
                let Some(f) = self.worktrees_of_tab(tab) else { return Task::none() };
                let common_dir = f.repo.common_dir.clone();
                let listed: Option<Vec<PathBuf>> =
                    result.as_ref().ok().map(|b| b.worktrees.iter().map(|w| w.path.clone()).collect());
                f.branches = Some(result);
                f.drop_missing_base();
                if let Some(listed) = listed {
                    self.settle_removals(&common_dir, &listed);
                }
                // The name suggested so far may be taken.
                return self.suggest_mythos_branch();
            }
            WorktreeMsg::Switch(path) => {
                let Some(f) = self.worktree_form().filter(|f| !f.creating) else { return Task::none() };
                let (tab, dir) = (f.tab, f.repo.same_place_in(&f.from, &path));
                return self.move_session(tab, dir);
            }
            WorktreeMsg::NewSession(path) => {
                let Some(f) = self.worktree_form().filter(|f| !f.creating) else { return Task::none() };
                let dir = f.repo.same_place_in(&f.from, &path);
                let title = f
                    .branches
                    .as_ref()
                    .and_then(|b| b.as_ref().ok())
                    .and_then(|b| b.worktrees.iter().find(|w| w.path == path))
                    .and_then(|w| match &w.head {
                        Some(Head::Branch(b)) => Some(b.clone()),
                        _ => None,
                    })
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()));
                return self.open_session(title, dir);
            }
            WorktreeMsg::MoveSession(on) => {
                if let Some(f) = self.worktree_form() {
                    f.move_session = on;
                }
            }
            WorktreeMsg::Branch(v) => {
                if let Some(f) = self.worktree_form() {
                    if !f.path_edited {
                        let name = v.trim();
                        let suggested = (!name.is_empty()).then(|| f.repo.suggest_worktree_path(name)).flatten();
                        f.path = suggested.map(|p| p.display().to_string()).unwrap_or_default();
                    }
                    f.branch = v;
                    f.error = None;
                }
            }
            WorktreeMsg::Base(v) => {
                if let Some(f) = self.worktree_form() {
                    f.base = Some(v);
                }
            }
            WorktreeMsg::Path(v) => {
                if let Some(f) = self.worktree_form() {
                    f.path_edited = !v.trim().is_empty();
                    f.path = v;
                    f.error = None;
                }
            }
            WorktreeMsg::Submit => return self.submit_worktree(),
            WorktreeMsg::Created { tab, branch, path, plan, base, result } => {
                let Some(f) = self.worktree_form().filter(|f| f.tab == tab) else { return Task::none() };
                f.creating = false;
                match result {
                    Ok(()) => {
                        let dir = f.repo.same_place_in(&f.from, &path);
                        let (project, move_session) = (f.project, f.move_session);
                        tracing::info!(%tab, path = %path.display(), "worktree created");
                        if plan == Plan::NewBranch {
                            self.remember_base(project, base);
                        }
                        if matches!(self.dialog, Some(Dialog::Mythos(_))) {
                            return self.start_mythos(branch, dir);
                        }
                        return if move_session {
                            self.move_session(tab, dir)
                        } else {
                            self.open_session(Some(branch), dir)
                        };
                    }
                    Err(e) => {
                        tracing::warn!(%tab, path = %path.display(), error = %e, "creating a worktree failed");
                        f.error = Some(e);
                    }
                }
            }
        }
        Task::none()
    }

    fn worktree_form(&mut self) -> Option<&mut WorktreeForm> {
        match &mut self.dialog {
            Some(Dialog::Worktree(f)) => Some(f),
            Some(Dialog::Mythos(f)) => f.worktree.as_deref_mut(),
            _ => None,
        }
    }

    /// The Worktrees dialog, shown or behind the question whether to remove one.
    fn worktrees_behind(&mut self) -> Option<&mut WorktreeForm> {
        match &mut self.dialog {
            Some(Dialog::Worktree(f)) => Some(f),
            Some(Dialog::RemoveWorktree(f)) => f.back.as_deref_mut(),
            _ => None,
        }
    }

    fn worktrees_of_tab(&mut self, tab: TabId) -> Option<&mut WorktreeForm> {
        let form =
            if matches!(self.dialog, Some(Dialog::Mythos(_))) { self.worktree_form() } else { self.worktrees_behind() };
        form.filter(|f| f.tab == tab)
    }

    /// The Worktrees dialog (shown or behind) when it lists the worktrees of
    /// the repository whose shared git directory is `common_dir`.
    pub(crate) fn worktrees_of(&mut self, common_dir: &Path) -> Option<&mut WorktreeForm> {
        self.worktrees_behind().filter(|f| git::same_path(&f.repo.common_dir, common_dir))
    }

    /// Reads the worktrees again for the Worktrees dialog, if it lists the
    /// repository's; the old list stays until then.
    pub(crate) fn reload_worktrees(&mut self, common_dir: &Path) -> Task<Message> {
        match self.worktrees_of(common_dir) {
            Some(f) => load_worktrees(f.tab, f.repo.clone()),
            None => Task::none(),
        }
    }

    fn open_worktree_dialog(&mut self, tab: TabId) -> Task<Message> {
        let s = self.core.state();
        let Some(tab) = s.tab(tab) else { return Task::none() };
        let from = s.tab_working_dir(tab);
        // A remote host's as its last read saw it: asking it here would hold up the window.
        let status =
            if self.core.tab_machine(tab.id).is_remote() { self.git_of(tab).cloned() } else { git::Status::of(&from) };
        let Some(status) = status else {
            self.error = Some(format!("{} is not in a git repository.", display_dir(&from)));
            return Task::none();
        };
        let (form, loaded) = self.worktree_form_in(tab.id, tab.project, from, status);
        self.dialog = Some(Dialog::Worktree(form));
        Task::batch([loaded, operation::focus(DIALOG_FIRST_INPUT)])
    }

    /// A new worktree for a session opened from `tab`, and reading the
    /// repository's branches for it; `None` outside a repository.
    pub(crate) fn new_worktree_form(&self, tab: TabId) -> Option<(Box<WorktreeForm>, Task<Message>)> {
        let s = self.core.state();
        let tab = s.tab(tab)?;
        let from = s.tab_working_dir(tab);
        let status = git::Status::of(&from)?;
        Some(self.worktree_form_in(tab.id, tab.project, from, status))
    }

    fn worktree_form_in(
        &self,
        tab: TabId,
        project: ProjectId,
        from: PathBuf,
        status: git::Status,
    ) -> (Box<WorktreeForm>, Task<Message>) {
        let loaded = load_worktrees(tab, status.repo.clone());
        let form = Box::new(WorktreeForm {
            tab,
            project,
            from,
            repo: status.repo,
            head: status.head,
            branch: String::new(),
            base: self.prefs.worktree_base.get(&project).cloned(),
            path: String::new(),
            path_edited: false,
            move_session: false,
            branches: None,
            creating: false,
            error: None,
        });
        (form, loaded)
    }

    fn submit_worktree(&mut self) -> Task<Message> {
        let Some(f) = self.worktree_form() else { return Task::none() };
        if !f.can_submit() {
            return Task::none();
        }
        let tab = f.tab;
        let branch = f.branch.trim().to_owned();
        let plan = f.plan().expect("checked by can_submit");
        let path = f.target().expect("checked by can_submit");
        let base = if plan == Plan::NewBranch { f.base.clone() } else { None };
        f.creating = true;
        f.error = None;
        let repo = f.repo.clone();
        let (tx, rx) = async_channel::bounded(1);
        let (target, name, how, from) = (path.clone(), branch.clone(), plan.clone(), base.clone());
        std::thread::spawn(move || {
            let _ = tx.send_blocking(repo.add_worktree(&target, &name, &how, from.as_deref()));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |result| {
            let (branch, path, plan, base) = (branch.clone(), path.clone(), plan.clone(), base.clone());
            msg(WorktreeMsg::Created { tab, branch, path, plan, base, result })
        })
    }

    /// Makes `base` where the project's next new branch starts (`None`: the
    /// session's current commit).
    fn remember_base(&mut self, project: ProjectId, base: Option<String>) {
        let bases = &mut self.prefs.worktree_base;
        let changed = match base {
            Some(b) => bases.insert(project, b.clone()).as_ref() != Some(&b),
            None => bases.remove(&project).is_some(),
        };
        if changed {
            self.mark_prefs();
        }
    }

    /// Opens a new session of this project in `dir`, closing the dialog.
    fn open_session(&mut self, title: Option<String>, dir: PathBuf) -> Task<Message> {
        let Some(Dialog::Worktree(f)) = self.dialog.take() else { return Task::none() };
        let Some(project) = self.core.state().tab(f.tab).map(|t| t.project) else { return Task::none() };
        self.dispatch(Command::CreateTab { project, title, working_dir: Some(dir) });
        self.after_select()
    }

    /// Moves the session to `dir`, closes the dialog and says which terminals
    /// stayed behind.
    fn move_session(&mut self, tab: TabId, dir: PathBuf) -> Task<Message> {
        self.dialog = None;
        // Said over the session on screen, which may be another.
        let other = self.core.state().tab(tab).filter(|t| self.active_tab_id() != Some(t.id));
        let moved = other.map_or_else(|| "Moved".to_owned(), |t| format!("Moved “{}”", t.title));
        if let Some(Outcome::Relocated { left_running }) =
            self.dispatch(Command::RelocateTab { tab, working_dir: dir.clone() })
        {
            self.notice = match left_running {
                0 => None,
                1 => Some(format!(
                    "{moved} to {}. One terminal is still running a program, so it stays in the old directory; restart \
                     it to move it.",
                    display_dir(&dir)
                )),
                n => Some(format!(
                    "{moved} to {}. {n} terminals are still running programs, so they stay in the old directory; \
                     restart them to move them.",
                    display_dir(&dir)
                )),
            };
        }
        Task::batch([self.read_git(), self.focus_active()])
    }

    /// The repository's worktrees, each with what can be done with it. One
    /// being removed says so; one git failed to remove says why.
    fn view_worktree_list<'a>(&'a self, f: &'a WorktreeForm) -> Element<'a, Message> {
        let b = match &f.branches {
            None => return muted_text("Looking up worktrees…").size(12).into(),
            Some(Err(e)) => return ui::note_text(Tone::Danger, e),
            Some(Ok(b)) => b,
        };
        // git lists the main working tree first.
        let main = b.worktrees.first().map(|w| &w.path);
        let listed: Vec<&Worktree> = b.worktrees.iter().filter(|w| w.usable()).collect();
        // Removals git no longer lists (being deleted, or left over) stay until done.
        let unlisted = self.removals.iter().filter(|r| {
            git::same_path(&r.common_dir, &f.repo.common_dir)
                && !listed.iter().any(|w| git::same_path(&w.path, &r.path))
        });
        let idle = !f.creating;
        let remove = |path: &Path| {
            ui::small("Remove", theme::button_link(Tone::Danger))
                .width(REMOVE_WIDTH)
                .on_press_maybe(idle.then(|| Message::RemoveWorktree(RemoveMsg::Ask(path.to_path_buf()))))
                .into()
        };
        let removing = || muted_text("Removing…").size(12).into();
        let rows = listed
            .iter()
            .map(|w| {
                let removal = self.removal(&w.path);
                let actions = if removal.is_some_and(|r| r.failed.is_none()) {
                    vec![removing()]
                } else {
                    let switch: Element<'_, Message> = if git::same_path(&w.path, &f.repo.worktree) {
                        muted_text("this session").size(12).into()
                    } else {
                        small_button("Switch")
                            .on_press_maybe(idle.then(|| msg(WorktreeMsg::Switch(w.path.clone()))))
                            .into()
                    };
                    let open = small_button("New session")
                        .on_press_maybe(idle.then(|| msg(WorktreeMsg::NewSession(w.path.clone()))));
                    // The main working tree holds the repository; git won't remove it.
                    let remove = if main == Some(&w.path) {
                        space::horizontal().width(REMOVE_WIDTH).into()
                    } else {
                        remove(&w.path)
                    };
                    vec![switch, open.into(), remove]
                };
                worktree_row(w.head.as_ref(), &w.path, removal, actions)
            })
            .chain(unlisted.map(|r| {
                let actions = if r.failed.is_none() { vec![removing()] } else { vec![remove(&r.path)] };
                worktree_row(r.head.as_ref(), &r.path, Some(r), actions)
            }));
        // A hairline between each worktree and the next.
        let mut list = column![];
        for (i, r) in rows.enumerate() {
            if i > 0 {
                list = list.push(ui::divider());
            }
            list = list.push(r);
        }
        container(ui::scroll(list).height(Length::Shrink)).max_height(240).style(theme::list_box).into()
    }

    pub(crate) fn view_worktree<'a>(&'a self, f: &'a WorktreeForm) -> DialogParts<'a> {
        let s = self.core.state();
        let session = s.tab(f.tab).map(|t| t.title.as_str()).unwrap_or("This session");
        let on = f.head.as_ref().map(|h| h.to_string()).unwrap_or_else(|| "an unknown commit".into());
        let plan = f.plan();

        let mut col = column![
            text(format!("{session} is on {on} in {}.", display_dir(&f.repo.worktree))).size(13),
            column![subheading("Existing worktrees"), self.view_worktree_list(f)].spacing(8),
            subheading("New worktree"),
            column![
                field(
                    "Branch",
                    ui::input("feature/my-change", &f.branch)
                        .id(DIALOG_FIRST_INPUT)
                        .on_input(|v| msg(WorktreeMsg::Branch(v)))
                        .on_submit(msg(WorktreeMsg::Submit)),
                ),
                f.view_hint(true),
            ]
            .spacing(6),
        ]
        .spacing(16);

        // Always there, so the start can be picked before the name is typed;
        // only a new branch uses it.
        col = col.push(field("Start from", f.view_base()));
        if !matches!(plan, Some(Plan::CheckedOut(_))) {
            let beside = f.repo.worktree.parent().map(display_dir).unwrap_or_default();
            col = col.push(
                column![
                    field(
                        "Location",
                        ui::input(&format!("{beside}/…"), &f.path)
                            .on_input(|v| msg(WorktreeMsg::Path(v)))
                            .on_submit(msg(WorktreeMsg::Submit)),
                    ),
                    muted_text("Beside the repository, so on the same drive. A relative path is taken from there.")
                        .size(12),
                ]
                .spacing(6),
            );
        }
        if !matches!(plan, Some(Plan::CheckedOut(_))) {
            col = col.push(
                column![
                    ui::check(f.move_session)
                        .label(format!("Move “{session}” into it"))
                        .on_toggle(|on| msg(WorktreeMsg::MoveSession(on))),
                    container(muted_text("Otherwise it opens in a new session named after the branch.").size(12))
                        .padding(iced::Padding { left: 23.0, ..iced::Padding::ZERO }),
                ]
                .spacing(4),
            );
        }
        col = col.push(
            muted_text(
                "Moving a session restarts its idle terminals there (keeping their scrollback); terminals running a \
                 program or an agent are left as they are.",
            )
            .size(12),
        );
        if let Some(e) = &f.error {
            col = col.push(ui::note_text(Tone::Danger, e));
        }

        let confirm = if f.creating { "Creating…" } else { "Create worktree" };
        let cancel = ui::secondary("Cancel");
        let mut parts = DialogParts::new("Worktrees", col)
            .button(if f.creating { cancel } else { cancel.on_press(Message::DialogCancel) })
            .button(ui::primary(confirm).on_press_maybe(f.can_submit().then(|| msg(WorktreeMsg::Submit))));
        parts.closable = !f.creating;
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::app_in;
    use crate::worktree_remove::tests::app_with_worktree;

    fn form(app: &App) -> &WorktreeForm {
        match &app.dialog {
            Some(Dialog::Worktree(f)) => f,
            other => panic!("{other:?}"),
        }
    }

    /// Opens the dialog for `tab`, with the repository read as the thread
    /// would.
    fn open(app: &mut App, tab: TabId) {
        let _ = app.update(msg(WorktreeMsg::Open(tab)));
        let branches = form(app).repo.branches();
        let _ = app.update(msg(WorktreeMsg::Loaded(tab, branches)));
        assert!(matches!(form(app).branches, Some(Ok(_))));
    }

    #[test]
    fn the_dialog_is_for_the_session_it_was_opened_from() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, feature, worktree)) = app_with_worktree(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let root = dir.path().join("app");
        let main = app.core.state().tabs.iter().find(|t| t.id != feature).unwrap().id;
        let folder = |app: &App, tab: TabId| {
            let s = app.core.state();
            s.tab_working_dir(s.tab(tab).unwrap())
        };
        assert_eq!(app.active_tab_id(), Some(feature));

        open(&mut app, main);
        let f = form(&app);
        assert_eq!((f.tab, &f.from, &f.repo.worktree), (main, &root, &root));
        assert_eq!(f.head, Some(Head::Branch("main".into())), "a new branch starts there");
        assert_eq!(app.active_tab_id(), Some(feature), "not on screen for it");

        // A new session in another worktree goes at the end, and is shown.
        let _ = app.update(msg(WorktreeMsg::NewSession(worktree.clone())));
        assert!(app.dialog.is_none());
        let new = app.core.state().tabs.last().unwrap().id;
        assert_eq!((app.active_tab_id(), folder(&app, new)), (Some(new), worktree.clone()));

        // One git has made is for it too, whatever is on screen by then.
        open(&mut app, main);
        let _ = app.update(Message::SelectTab(feature));
        let made = |tab| {
            let (branch, path, plan) = ("more".to_owned(), dir.path().join("app-more"), Plan::NewBranch);
            msg(WorktreeMsg::Created { tab, branch, path, plan, base: None, result: Ok(()) })
        };
        let _ = app.update(made(feature));
        assert_eq!(form(&app).tab, main, "not what was asked for from another session");
        let _ = app.update(msg(WorktreeMsg::MoveSession(true)));
        std::fs::create_dir(dir.path().join("app-more")).unwrap();
        let _ = app.update(made(main));
        assert!(app.dialog.is_none());
        assert_eq!(folder(&app, main), dir.path().join("app-more"));
        assert_eq!((app.active_tab_id(), folder(&app, feature)), (Some(feature), worktree.clone()));

        // Moved to one that is there, the other stays on screen as well.
        let _ = app.dispatch(Command::RelocateTab { tab: main, working_dir: root });
        open(&mut app, main);
        let _ = app.update(msg(WorktreeMsg::Switch(worktree.clone())));
        assert!(app.dialog.is_none());
        assert_eq!((app.active_tab_id(), folder(&app, main)), (Some(feature), worktree));
    }

    #[test]
    fn a_remote_session_not_on_screen_has_the_dialog_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let (working_dir, host) = (PathBuf::from("/srv/app"), Some("droplet".to_owned()));
        let new = Command::CreateProject { name: "app".into(), working_dir, shell: None, host };
        let Some(Outcome::Project(project)) = app.dispatch(new) else { panic!("no project") };
        let first = app.active_tab_id().unwrap();
        let elsewhere = Some("/srv/notes".into());
        app.dispatch(Command::CreateTab { project, title: None, working_dir: elsewhere }).unwrap();
        assert_ne!(app.active_tab_id(), Some(first));

        // As its host said last: only that session is in a repository.
        let repo = Repo {
            machine: app.core.tab_machine(first),
            worktree: "/srv/app".into(),
            git_dir: "/srv/app/.git".into(),
            common_dir: "/srv/app/.git".into(),
        };
        let place = app.tab_place(app.core.state().tab(first).unwrap());
        app.git.insert(place, Some(git::Status { repo: repo.clone(), head: Some(Head::Branch("main".into())) }));
        let _ = app.update(msg(WorktreeMsg::Open(first)));
        let f = form(&app);
        assert_eq!((f.tab, &f.repo, f.from.to_str()), (first, &repo, Some("/srv/app")));
        assert!(app.error.is_none());
    }
}
