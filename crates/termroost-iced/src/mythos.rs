//! The New Mythos session dialog: what to do, what it may do without
//! asking, and where: in a new worktree, or the session's own folder. The
//! new session's terminal asks for the API key (see
//! `termroost_core::agent::key`), then starts Claude Code on it.

use std::path::{Path, PathBuf};

use iced::Task;
use iced::keyboard::{Key, key::Named};
use iced::widget::text_editor::{Action, Binding, Content, KeyPress, Status};
use iced::widget::{column, operation, text, text_editor};
use termroost_core::agent::key::{self, Permission};
use termroost_core::git::Plan;
use termroost_core::{Command, Error, Outcome, ProjectId};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message};
use crate::dialogs::DialogParts;
use crate::keymap::Keymap;
use crate::sidebar::{muted_text, short_dir};
use crate::theme::{self, TEXT, Tone};
use crate::ui::{self, field};
use crate::worktree::{WorktreeForm, WorktreeMsg};

/// Words of the task a new branch is named after, and its longest name.
const BRANCH_WORDS: usize = 5;
const BRANCH_LEN: usize = 40;

/// State of the New Mythos session dialog.
#[derive(Clone, Debug)]
pub struct MythosForm {
    pub project: ProjectId,
    /// What the session is called, when it works in `dir`.
    title: String,
    /// The folder of the session on screen, else the project's.
    pub dir: PathBuf,
    pub task: Content,
    /// The worktree it would make; `None` outside a repository.
    pub worktree: Option<Box<WorktreeForm>>,
    /// Work in a new worktree, rather than in `dir`.
    pub in_worktree: bool,
    /// The branch was typed in, so it no longer follows the task.
    pub branch_typed: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum MythosMsg {
    Open,
    Task(Action),
    Permission(Permission),
    InWorktree(bool),
    Branch(String),
    Start,
}

impl MythosMsg {
    /// Whether the message can be logged: not the text of the task.
    pub fn loggable(&self) -> bool {
        !matches!(self, MythosMsg::Task(_))
    }
}

impl MythosForm {
    /// The worktree to make, if it is to work in a new one.
    fn new_worktree(&self) -> Option<&WorktreeForm> {
        self.worktree.as_deref().filter(|_| self.in_worktree)
    }

    pub fn creating(&self) -> bool {
        self.worktree.as_ref().is_some_and(|w| w.creating)
    }

    fn can_start(&self) -> bool {
        self.new_worktree().is_none_or(WorktreeForm::can_submit)
    }

    /// A name for the branch of the task as typed so far, one that is free;
    /// empty when it has no words for one.
    fn suggested_branch(&self) -> String {
        let name = branch_name(&self.task.text());
        let taken = |name: &str| match self.worktree.as_ref().and_then(|w| w.branches.as_ref()) {
            Some(Ok(b)) => b.plan(name) != Plan::NewBranch,
            _ => false,
        };
        if name.is_empty() || !taken(&name) {
            return name;
        }
        (2..).map(|n| format!("{name}-{n}")).find(|n| !taken(n)).unwrap_or(name)
    }
}

/// The first words of `task` as a branch name: "Research X's parser!" is
/// `research-x-s-parser`.
fn branch_name(task: &str) -> String {
    let mut name = String::new();
    let words = task.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    for word in words.take(BRANCH_WORDS) {
        let word = word.to_lowercase();
        if !name.is_empty() && name.chars().count() + word.chars().count() >= BRANCH_LEN {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.extend(word.chars().take(BRANCH_LEN));
    }
    name
}

fn permission_label(p: Permission) -> &'static str {
    match p {
        Permission::Plan => "Plan",
        Permission::Ask => "Ask",
        Permission::Edit => "Edit",
        Permission::Auto => "Auto",
    }
}

fn permission_hint(p: Permission) -> &'static str {
    match p {
        Permission::Plan => "Reads, then proposes a plan.",
        Permission::Ask => "Asks before edits and commands.",
        Permission::Edit => "Edits files, asks before most commands.",
        Permission::Auto => "Doesn't ask; Claude Code checks each action and blocks risky ones.",
    }
}

fn msg(m: MythosMsg) -> Message {
    Message::Mythos(m)
}

/// Keys in the task: Ctrl+Enter starts, the app's shortcuts reach the app,
/// and the rest type.
fn task_keys(keymap: &Keymap, press: KeyPress) -> Option<Binding<Message>> {
    // iced's own bindings check this; a replacement has to as well.
    if !matches!(press.status, Status::Focused { .. }) {
        return None;
    }
    if press.modifiers.command() && matches!(press.key.as_ref(), Key::Named(Named::Enter)) {
        return Some(Binding::Custom(msg(MythosMsg::Start)));
    }
    if keymap.action(&press.key, press.physical_key, press.modifiers).is_some_and(|a| !a.in_terminal()) {
        return None;
    }
    crate::keymap::text_keys(press)
}

impl App {
    pub(crate) fn update_mythos(&mut self, m: MythosMsg) -> Task<Message> {
        if matches!(m, MythosMsg::Open) {
            return self.open_mythos();
        }
        if let MythosMsg::Permission(p) = m {
            self.prefs.mythos_permission = p;
            self.mark_prefs();
            return Task::none();
        }
        let Some(Dialog::Mythos(f)) = &mut self.dialog else { return Task::none() };
        if f.creating() {
            return Task::none();
        }
        match m {
            MythosMsg::Open | MythosMsg::Permission(_) => {}
            MythosMsg::Task(action) => {
                let edits = action.is_edit();
                f.task.perform(action);
                if edits {
                    return self.suggest_mythos_branch();
                }
            }
            MythosMsg::InWorktree(on) => f.in_worktree = on,
            MythosMsg::Branch(name) => {
                f.branch_typed = !name.trim().is_empty();
                return self.update_worktree(WorktreeMsg::Branch(name));
            }
            MythosMsg::Start => return self.submit_mythos(),
        }
        Task::none()
    }

    fn open_mythos(&mut self) -> Task<Message> {
        let s = self.core.state();
        let Some(project) = s.selected_project.and_then(|p| s.project(p)) else { return Task::none() };
        if let Err(e) = self.core.key_shell(project.id) {
            self.error = Some(e.to_string());
            return Task::none();
        }
        let (project, home) = (project.id, project.working_dir.clone());
        let tab = s.active_tab().map(|t| (t.id, s.tab_working_dir(t)));
        let (worktree, loaded) = match tab.as_ref().and_then(|(tab, _)| self.new_worktree_form(*tab)) {
            Some((form, loaded)) => (Some(form), loaded),
            None => (None, Task::none()),
        };
        self.dialog = Some(Dialog::Mythos(Box::new(MythosForm {
            project,
            title: "Mythos".into(),
            dir: tab.map_or(home, |(_, dir)| dir),
            task: Content::new(),
            in_worktree: worktree.is_some(),
            worktree,
            branch_typed: false,
            error: None,
        })));
        Task::batch([loaded, operation::focus(DIALOG_FIRST_INPUT)])
    }

    /// Names the new branch after the task, until a name is typed in.
    pub(crate) fn suggest_mythos_branch(&mut self) -> Task<Message> {
        match &self.dialog {
            Some(Dialog::Mythos(f)) if !f.branch_typed && f.worktree.is_some() => {
                let name = f.suggested_branch();
                self.update_worktree(WorktreeMsg::Branch(name))
            }
            _ => Task::none(),
        }
    }

    fn submit_mythos(&mut self) -> Task<Message> {
        let Some(Dialog::Mythos(f)) = &mut self.dialog else { return Task::none() };
        if !f.can_start() {
            return Task::none();
        }
        // Before a worktree is made for it.
        if key::too_long(&f.task.text()) {
            f.error = Some(format!(
                "This is longer than {} characters. Put it in a file, and say here where that is.",
                key::MAX_TASK
            ));
            return Task::none();
        }
        f.error = None;
        if f.new_worktree().is_some() {
            // Once git has made it, the session opens there: see `WorktreeMsg::Created`.
            return self.update_worktree(WorktreeMsg::Submit);
        }
        let (title, dir) = (f.title.clone(), f.dir.clone());
        // Its terminal would start in another folder.
        if !dir.is_dir() {
            f.error = Some(format!("{} is gone.", short_dir(&dir, 60)));
            return Task::none();
        }
        self.start_mythos(title, dir)
    }

    /// Opens the session in `dir` and starts Claude Code there, closing the
    /// dialog. When that fails the dialog stays, with the task, and says why.
    pub(crate) fn start_mythos(&mut self, title: String, dir: PathBuf) -> Task<Message> {
        let Some(Dialog::Mythos(mut f)) = self.dialog.take() else { return Task::none() };
        if let Err(e) = self.open_mythos_session(&f, &title, &dir) {
            tracing::warn!(error = %e, "starting a Mythos session failed");
            if f.new_worktree().is_some() {
                // That is made: trying again goes there.
                (f.title, f.dir) = (title, dir);
                (f.worktree, f.in_worktree) = (None, false);
            }
            f.error = Some(e.to_string());
            self.dialog = Some(Dialog::Mythos(f));
        }
        self.after_select()
    }

    /// Leaves no session behind when it fails.
    fn open_mythos_session(&mut self, f: &MythosForm, title: &str, dir: &Path) -> Result<(), Error> {
        let before = self.active_tab_id();
        let new = Command::CreateTab { project: f.project, title: Some(title.into()), working_dir: Some(dir.into()) };
        let Outcome::Tab(tab) = self.core.dispatch(new)? else { return Ok(()) };
        let Some(pane) = self.core.state().tab(tab).map(|t| t.layout.first_pane()) else { return Ok(()) };
        let start = Command::StartMythos { pane, permission: self.prefs.mythos_permission, task: f.task.text() };
        let started = self.core.dispatch(start).map(|_| ());
        if started.is_err() {
            self.dispatch(Command::DeleteTab(tab));
            if let Some(tab) = before {
                self.dispatch(Command::SelectTab(tab));
            }
        }
        started
    }

    pub(crate) fn view_mythos<'a>(&'a self, f: &'a MythosForm) -> DialogParts<'a> {
        let creating = f.creating();
        let keymap = self.keymap.clone();
        let mut task = text_editor(&f.task)
            .id(DIALOG_FIRST_INPUT)
            .placeholder("Research X and write a summary to notes/summary.md")
            .size(TEXT)
            .padding([8, 10])
            .height(112)
            .wrapping(text::Wrapping::WordOrGlyph)
            .key_binding(move |press| task_keys(&keymap, press))
            .style(theme::text_box);
        if !creating {
            task = task.on_action(|a| msg(MythosMsg::Task(a)));
        }
        let picked = self.prefs.mythos_permission;
        let permissions = ui::segmented(
            Permission::ALL.map(|p| (permission_label(p).to_owned(), p == picked, msg(MythosMsg::Permission(p)))),
        );
        let mut body = column![
            field("What to do", task),
            field("Permissions", column![permissions, muted_text(permission_hint(picked)).size(12)].spacing(6)),
        ]
        .spacing(16);

        let here = || muted_text(short_dir(&f.dir, 60)).size(12).wrapping(text::Wrapping::None);
        if let Some(w) = &f.worktree {
            let place = ui::segmented([
                ("New worktree".to_owned(), f.in_worktree, msg(MythosMsg::InWorktree(true))),
                ("This folder".to_owned(), !f.in_worktree, msg(MythosMsg::InWorktree(false))),
            ]);
            let mut place = column![place].spacing(6);
            if !f.in_worktree {
                place = place.push(here());
            }
            body = body.push(field("Work in", place));
            if f.in_worktree {
                let branch = ui::input("feature/my-change", &w.branch)
                    .on_input(|v| msg(MythosMsg::Branch(v)))
                    .on_submit(msg(MythosMsg::Start));
                body = body.push(column![field("Branch", branch), w.view_hint(false)].spacing(6));
                body = body.push(field("Start from", w.view_base()));
            }
        } else {
            body = body.push(field("Work in", here()));
        }
        let error = f.error.as_ref().or_else(|| f.new_worktree().and_then(|w| w.error.as_ref()));
        if let Some(e) = error {
            body = body.push(ui::note_text(Tone::Danger, e));
        }
        body = body.push(muted_text("The terminal asks for your API key and gives it to Claude Code only.").size(12));

        let cancel = ui::secondary("Cancel");
        let start = ui::primary(if creating { "Creating worktree…" } else { "Start" });
        let mut parts = DialogParts::new("New Mythos session", body)
            .button(if creating { cancel } else { cancel.on_press(Message::DialogCancel) })
            .button(start.on_press_maybe((!creating && f.can_start()).then(|| msg(MythosMsg::Start))));
        parts.closable = !creating;
        parts
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iced::widget::text_editor::Edit;
    use termroost_core::{Config, Core, TabId};

    use super::*;

    /// An app with a project in `dir` whose shell can ask for a key. It runs
    /// a program that only reads what is typed, so nothing starts.
    fn app_in(dir: &Path) -> App {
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
        core.dispatch(Command::SetDefaultShell(Some(shell(true).into()))).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        core.dispatch(Command::CreateProject { name: "p".into(), working_dir: work, shell: None, host: None }).unwrap();
        App::new(core, None).0
    }

    /// A shell that only reads what is typed, and can ask for a key, or
    /// (`false`) can't.
    fn shell(asks: bool) -> &'static str {
        match (cfg!(windows), asks) {
            (true, true) => "powershell -NoLogo -NoProfile -Command more.com",
            (true, false) => "cmd /q",
            (false, true) => "bash -c cat",
            (false, false) => "sh -c cat",
        }
    }

    /// Has the project's terminals start `shell`.
    fn set_shell(app: &mut App, shell: &str) {
        app.core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
    }

    /// Makes the project's folder a repository with one commit; `false`
    /// without git.
    fn repo_in(dir: &Path) -> bool {
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args);
            git.current_dir(dir.join("work")).output().is_ok_and(|o| o.status.success())
        };
        std::fs::create_dir_all(dir.join("work")).unwrap();
        git(&["init", "-b", "main"]) && git(&["commit", "--allow-empty", "-m", "first"])
    }

    fn form(app: &App) -> &MythosForm {
        match &app.dialog {
            Some(Dialog::Mythos(f)) => f,
            other => panic!("{other:?}"),
        }
    }

    fn send(app: &mut App, m: MythosMsg) {
        let _ = app.update(msg(m));
    }

    fn type_task(app: &mut App, task: &str) {
        send(app, MythosMsg::Task(Action::SelectAll));
        send(app, MythosMsg::Task(Action::Edit(Edit::Paste(Arc::new(task.into())))));
    }

    /// Has the branches read, as the task [`App::open_mythos`] returns does.
    fn load(app: &mut App) -> TabId {
        let w = form(app).worktree.as_ref().unwrap();
        let (tab, read) = (w.tab, w.repo.branches());
        let _ = app.update(Message::Worktree(WorktreeMsg::Loaded(tab, read)));
        tab
    }

    fn sessions(app: &App) -> Vec<(String, Option<String>)> {
        let s = app.core.state();
        let agent = |t: &termroost_core::Tab| {
            let a = s.pane(t.layout.first_pane())?.agent.as_ref()?;
            assert!(a.asks_key, "with the key its terminal asks for");
            Some(a.args.clone())
        };
        s.tabs.iter().map(|t| (t.title.clone(), agent(t))).collect()
    }

    #[test]
    fn branches_are_named_after_the_task() {
        assert_eq!(branch_name("Research X's parser!\nAnd write it up in notes"), "research-x-s-parser-and");
        assert_eq!(branch_name("  -- /../ "), "");
        assert_eq!(branch_name(&"long".repeat(30)).len(), BRANCH_LEN);
        assert_eq!(branch_name("Größe prüfen"), "größe-prüfen");
    }

    #[test]
    fn a_session_in_this_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        assert!(form(&app).worktree.is_none(), "not a repository");
        type_task(&mut app, "look around");
        assert!(form(&app).can_start());
        send(&mut app, MythosMsg::Permission(Permission::Plan));
        assert_eq!(app.prefs.mythos_permission, Permission::Plan, "kept for the next one");
        let folder = form(&app).dir.clone();
        let _ = app.start_mythos("Mythos".into(), folder);
        assert!(app.dialog.is_none());
        let plan = "--model claude-mythos-5-2 --permission-mode plan";
        assert_eq!(sessions(&app), [("Session 1".into(), None), ("Mythos".into(), Some(plan.into()))]);
        assert!(!MythosMsg::Task(Action::SelectAll).loggable(), "what is typed isn't logged");

        // Its settings don't offer its arguments for other agents.
        let s = app.core.state();
        let pane = s.active_tab().unwrap().layout.first_pane();
        let _ = app.update(Message::PaneSettings(pane));
        match &app.dialog {
            Some(Dialog::Pane { args, .. }) => assert_eq!(args, ""),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_task_that_is_too_long_stays_in_the_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        type_task(&mut app, &"long ".repeat(key::MAX_TASK / 5 + 1));
        send(&mut app, MythosMsg::Start);
        assert!(form(&app).error.as_ref().is_some_and(|e| e.contains("16000")), "{:?}", form(&app).error);
        assert_eq!(sessions(&app).len(), 1, "nothing started");
        type_task(&mut app, "short");
        send(&mut app, MythosMsg::Start);
        assert!(app.dialog.is_none());
        assert_eq!(sessions(&app).len(), 2);
    }

    #[test]
    fn a_session_in_a_new_worktree() {
        let dir = tempfile::tempdir().unwrap();
        if !repo_in(dir.path()) {
            eprintln!("git not available; skipping");
            return;
        }
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        assert!(form(&app).in_worktree && !form(&app).can_start(), "no branch yet");
        type_task(&mut app, "main");
        load(&mut app);
        let branch = |app: &App| form(app).worktree.as_ref().unwrap().branch.clone();
        assert_eq!(branch(&app), "main-2", "there is a main already");
        type_task(&mut app, "Research X and write a summary");
        assert_eq!(branch(&app), "research-x-and-write-a");
        send(&mut app, MythosMsg::Branch("mine".into()));
        type_task(&mut app, "Research Y");
        assert_eq!(branch(&app), "mine", "a typed one stays");
        assert!(form(&app).can_start());

        // git makes the worktree off the UI thread; a failure shows, and the task stays.
        let w = form(&app).worktree.as_ref().unwrap();
        let (tab, path, plan) = (w.tab, PathBuf::from(&w.path), Plan::NewBranch);
        let created = |result| {
            let (path, plan) = (path.clone(), plan.clone());
            Message::Worktree(WorktreeMsg::Created { tab, branch: "mine".into(), path, plan, base: None, result })
        };
        let _ = app.update(created(Err("no".into())));
        assert_eq!(form(&app).worktree.as_ref().unwrap().error.as_deref(), Some("no"));
        assert_eq!(form(&app).task.text().trim(), "Research Y");
        w_repo(&app).add_worktree(&path, "mine", &plan, None).unwrap();
        let _ = app.update(created(Ok(())));
        assert!(app.dialog.is_none());
        let auto = "--model claude-mythos-5-2 --permission-mode auto";
        assert_eq!(sessions(&app), [("Session 1".into(), None), ("mine".into(), Some(auto.into()))]);
        let s = app.core.state();
        assert!(termroost_core::git::same_path(&s.tab_working_dir(s.active_tab().unwrap()), &path));
    }

    #[test]
    fn the_dialog_outlives_the_session_it_was_opened_from() {
        let dir = tempfile::tempdir().unwrap();
        if !repo_in(dir.path()) {
            eprintln!("git not available; skipping");
            return;
        }
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        type_task(&mut app, "Research X");
        let w = form(&app).worktree.as_ref().unwrap();
        let (tab, project, repo) = (w.tab, w.project, w.repo.clone());
        // An agent closes it, before the branches are read and the worktree is made.
        app.core.dispatch(Command::DeleteTab(tab)).unwrap();
        let _ = app.update(Message::Tick);
        assert_eq!(form(&app).task.text().trim(), "Research X");
        load(&mut app);
        assert!(form(&app).can_start());
        let path = PathBuf::from(&form(&app).worktree.as_ref().unwrap().path);
        repo.add_worktree(&path, "research-x", &Plan::NewBranch, None).unwrap();
        let (branch, plan) = ("research-x".to_owned(), Plan::NewBranch);
        let created = WorktreeMsg::Created { tab, branch, path, plan, base: None, result: Ok(()) };
        let _ = app.update(Message::Worktree(created));
        assert!(app.dialog.is_none());
        let auto = "--model claude-mythos-5-2 --permission-mode auto";
        assert_eq!(sessions(&app), [("research-x".into(), Some(auto.into()))]);

        // Without its project it has nowhere to start.
        send(&mut app, MythosMsg::Open);
        app.core.dispatch(Command::DeleteProject(project)).unwrap();
        let _ = app.update(Message::Tick);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn one_that_does_not_start_stays_in_the_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let has_git = repo_in(dir.path());
        let mut app = app_in(dir.path());
        let before = app.active_tab_id();
        let stays = |app: &App, task: &str| {
            assert!(form(app).error.is_some() && app.error.is_none());
            assert_eq!(form(app).task.text().trim(), task);
            assert_eq!(app.active_tab_id(), before);
            assert_eq!(sessions(app), [("Session 1".into(), None)], "no empty session is left");
        };
        send(&mut app, MythosMsg::Open);
        // The project's shell is changed meanwhile to one that can't ask for
        // the key. (A task that can't be saved is found out only once the
        // dialog has gone, as the window doesn't wait for the disk: see the
        // core's `busy_disk` tests.)
        set_shell(&mut app, shell(false));
        send(&mut app, MythosMsg::InWorktree(false));
        type_task(&mut app, "Research Y");
        send(&mut app, MythosMsg::Start);
        stays(&app, "Research Y");
        assert_eq!(form(&app).worktree.is_some(), has_git, "it can still be made");

        if !has_git {
            eprintln!("git not available; skipping");
            return;
        }
        // The worktree is made, then it fails: the next try is in that one.
        send(&mut app, MythosMsg::InWorktree(true));
        let tab = load(&mut app);
        let path = PathBuf::from(&form(&app).worktree.as_ref().unwrap().path);
        w_repo(&app).add_worktree(&path, "research-y", &Plan::NewBranch, None).unwrap();
        let (branch, plan) = ("research-y".to_owned(), Plan::NewBranch);
        let created = WorktreeMsg::Created { tab, branch, path: path.clone(), plan, base: None, result: Ok(()) };
        let _ = app.update(Message::Worktree(created));
        stays(&app, "Research Y");
        set_shell(&mut app, shell(true));
        send(&mut app, MythosMsg::Start);
        assert!(app.dialog.is_none());
        let s = app.core.state();
        let tab = s.active_tab().unwrap();
        assert_eq!((tab.title.as_str(), s.tabs.len()), ("research-y", 2));
        assert!(termroost_core::git::same_path(&s.tab_working_dir(tab), &path));
    }

    #[test]
    fn a_folder_that_is_gone_is_not_started_in() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        let Some(Dialog::Mythos(f)) = &mut app.dialog else { panic!() };
        f.dir = dir.path().join("removed");
        send(&mut app, MythosMsg::Start);
        assert!(form(&app).error.as_ref().is_some_and(|e| e.ends_with("is gone.")), "{:?}", form(&app).error);
        assert_eq!(sessions(&app).len(), 1);
    }

    #[test]
    fn says_so_when_its_script_could_not_be_written() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/shell-integration"), "").unwrap();
        let mut app = app_in(dir.path());
        send(&mut app, MythosMsg::Open);
        assert!(app.dialog.is_none());
        assert!(app.error.as_ref().is_some_and(|e| e.contains("could not be written")), "{:?}", app.error);
    }

    fn w_repo(app: &App) -> termroost_core::git::Repo {
        form(app).worktree.as_ref().unwrap().repo.clone()
    }
}
