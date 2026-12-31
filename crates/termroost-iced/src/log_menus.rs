//! The right-click menus of the Git tab's log. A commit's checks it out,
//! or the branch at it, or reverts it once that is confirmed. The
//! uncommitted changes' stashes them; a stash's pops or applies it, or
//! deletes it once that is confirmed.

use iced::widget::{Column, button, column, container, text};
use iced::{Element, Length, Task};
use termroost_core::git::{Commit, Detached, Head, Repo, Stash};

use crate::app::{App, Dialog, Message};
use crate::code_map::MapMsg;
use crate::dialogs::{DialogParts, para};
use crate::git_panel::{GitOp, ago, shorten};
use crate::sidebar::display_dir;
use crate::theme;

/// Width of a menu of the log.
const MENU_WIDTH: f32 = 200.0;

/// Which item of the log has its menu open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogMenu {
    /// The uncommitted changes.
    Changes,
    /// A stash, by id.
    Stash(String),
    /// A commit, by id.
    Commit(String),
}

/// A revert waiting to be confirmed, with the repository it was asked
/// for: the session on screen may change before it is.
#[derive(Clone, Debug)]
pub struct RevertQuestion {
    pub repo: Repo,
    /// The branch checked out there when asked, if any.
    pub branch: Option<String>,
    pub commit: Commit,
}

/// Deleting a stash, waiting to be confirmed, as [`RevertQuestion`].
#[derive(Clone, Debug)]
pub struct DropStashQuestion {
    pub repo: Repo,
    pub stash: Stash,
}

/// A checkout that leaves commits behind (on no branch, at a detached
/// HEAD), waiting to be confirmed, as [`RevertQuestion`].
#[derive(Clone, Debug)]
pub struct LeaveQuestion {
    pub repo: Repo,
    pub op: GitOp,
    /// The branch, or the abbreviated commit, checked out.
    pub target: String,
    /// How many commits are left behind.
    pub count: usize,
}

/// Checkout `op`, told to leave commits behind; any other op as it is.
pub(crate) fn leaving_behind(op: GitOp) -> GitOp {
    match op {
        GitOp::CheckOutCommit { id, .. } => GitOp::CheckOutCommit { id, leave_behind: true },
        GitOp::CheckOutBranch { branch, .. } => GitOp::CheckOutBranch { branch, leave_behind: true },
        other => other,
    }
}

/// An item of a menu, greyed out without `press`.
fn item<'a>(label: String, press: Option<Message>) -> Element<'a, Message> {
    button(text(label).size(13))
        .width(Length::Fill)
        .padding([5, 10])
        .style(theme::row_button)
        .on_press_maybe(press)
        .into()
}

fn menu<'a>(items: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    container(Column::with_children(items)).padding(4).width(MENU_WIDTH).style(theme::menu).into()
}

impl App {
    /// The menu of commit `c` of the log, while it is open: check out a
    /// branch at it (but the one checked out), or the commit itself; or
    /// revert it, unless it is `later` than a detached HEAD.
    pub(crate) fn commit_menu(&self, c: &Commit, head: Option<&Head>, later: bool) -> Option<Element<'_, Message>> {
        if self.log_menu.as_ref() != Some(&LogMenu::Commit(c.id.clone())) {
            return None;
        }
        // git does none of it while a rebase is under way.
        let rebasing = self.git_log().and_then(|l| l.detached.as_ref()).is_some_and(|d| d.rebasing);
        let idle = self.running_op().is_none() && !rebasing;
        let when_idle = |op: GitOp| idle.then_some(Message::GitOp(op));
        // git checks out no branch another working tree has.
        let elsewhere = |b: &String| self.git_log().is_some_and(|l| l.elsewhere.contains(b));
        let mut items: Vec<Element<'_, Message>> = c
            .branches
            .iter()
            .filter(|b| !matches!(head, Some(Head::Branch(h)) if h == *b))
            .map(|b| {
                let op = GitOp::CheckOutBranch { branch: b.clone(), leave_behind: false };
                let press = if elsewhere(b) { None } else { when_idle(op) };
                item(format!("Check out {}", shorten(b, 22)), press)
            })
            .collect();
        let detach = GitOp::CheckOutCommit { id: c.id.clone(), leave_behind: false };
        let detach = (!c.head).then_some(detach).and_then(when_idle);
        items.push(item("Check out this commit".into(), detach));
        let revert = (idle && !later).then(|| Message::AskRevert(c.id.clone()));
        items.push(item("Revert…".into(), revert));
        // The map is of this computer's files.
        if self.active_repo().is_some_and(|repo| !repo.machine.is_remote()) {
            let show = Message::Map(MapMsg::OpenCommit(c.clone()));
            items.push(item("Show on the code map".into(), Some(show)));
        }
        Some(menu(items))
    }

    /// Does `op` to the Git tab's repository (from a menu of its log, or a
    /// button), but asks first when a checkout would leave commits behind.
    pub(crate) fn git_op(&mut self, op: GitOp) -> Task<Message> {
        self.log_menu = None;
        let count = self.git_log().and_then(|l| l.detached.as_ref()).map_or(0, |d| d.orphaned);
        let target = match &op {
            GitOp::CheckOutCommit { id, leave_behind: false } => Some(id.get(..7).unwrap_or(id).to_owned()),
            GitOp::CheckOutBranch { branch, leave_behind: false } => Some(branch.clone()),
            _ => None,
        };
        if count > 0
            && let Some(target) = target
            && let Some(repo) = self.active_repo().cloned()
        {
            self.dialog = Some(Dialog::ConfirmLeave(Box::new(LeaveQuestion { repo, op, target, count })));
            return Task::none();
        }
        self.start_op(op)
    }

    /// The question before a checkout leaves commits behind.
    pub(crate) fn view_confirm_leave<'a>(&'a self, q: &'a LeaveQuestion) -> DialogParts<'a> {
        let (commits, they, them) = match q.count {
            1 => ("1 commit".to_owned(), "It is", "it"),
            n => (format!("{n} commits"), "They are", "them"),
        };
        let body = para(format!(
            "{they} on no branch: once {} is checked out, only git's reflog has {them}. Make a branch at HEAD \
             first to keep {them}.",
            q.target
        ));
        DialogParts::new(format!("Leave {commits} behind?"), body).confirm("Check out", true)
    }

    /// Asks before reverting commit `id` of the log on screen.
    pub(crate) fn ask_revert(&mut self, id: &str) {
        self.log_menu = None;
        let Some(repo) = self.active_repo().cloned() else { return };
        let head = self.core.state().active_tab().and_then(|t| self.git_of(t)).and_then(|g| g.head.as_ref());
        let branch = match head {
            Some(Head::Branch(b)) => Some(b.clone()),
            _ => None,
        };
        let commits = self.git_log().and_then(|l| l.commits.as_ref()?.as_ref().ok());
        if let Some(c) = commits.and_then(|cs| cs.iter().find(|c| c.id == id)) {
            let question = RevertQuestion { repo, branch, commit: c.clone() };
            self.dialog = Some(Dialog::ConfirmRevert(Box::new(question)));
        }
    }

    /// The question before reverting a commit: what it makes, and where.
    pub(crate) fn view_confirm_revert<'a>(&'a self, q: &'a RevertQuestion) -> DialogParts<'a> {
        let c = &q.commit;
        let place = match &q.branch {
            Some(b) => format!("on {b}"),
            None => "on top of HEAD, on no branch,".into(),
        };
        let what = format!("A new commit {place} undoes the changes of {}, which stays in the history.", c.short);
        let mut body = column![para(what)].spacing(10);
        if c.merge {
            body = body.push(para(format!("{} is a merge: what it merged in is undone.", c.short)));
        }
        DialogParts::new(format!("Revert “{}”?", shorten(&c.subject, 48)), body).confirm("Revert", false)
    }

    /// The menu of the uncommitted changes (`count` of them, when known),
    /// while it is open: stash them.
    pub(crate) fn changes_menu(&self, count: Option<usize>) -> Option<Element<'_, Message>> {
        if self.log_menu != Some(LogMenu::Changes) {
            return None;
        }
        let stash = (self.running_op().is_none() && count != Some(0)).then_some(Message::GitOp(GitOp::Stash));
        Some(menu(vec![item("Stash changes".into(), stash)]))
    }

    /// The menu of stash `s`, while it is open: pop it, apply it (keeping
    /// it), or delete it.
    pub(crate) fn stash_menu(&self, s: &Stash) -> Option<Element<'_, Message>> {
        if self.log_menu.as_ref() != Some(&LogMenu::Stash(s.id.clone())) {
            return None;
        }
        let idle = self.running_op().is_none();
        let unstash = |keep| idle.then(|| Message::GitOp(GitOp::Unstash { id: s.id.clone(), keep }));
        Some(menu(vec![
            item("Pop".into(), unstash(false)),
            item("Apply".into(), unstash(true)),
            item("Delete…".into(), idle.then(|| Message::AskDropStash(s.id.clone()))),
        ]))
    }

    /// Asks before deleting stash `id`.
    pub(crate) fn ask_drop_stash(&mut self, id: &str) {
        self.log_menu = None;
        let Some(repo) = self.active_repo().cloned() else { return };
        if let Some(s) = self.git_log().and_then(|l| l.stashes.iter().find(|s| s.id == id)) {
            let question = DropStashQuestion { repo, stash: s.clone() };
            self.dialog = Some(Dialog::ConfirmDropStash(Box::new(question)));
        }
    }

    /// The question before deleting a stash.
    pub(crate) fn view_confirm_drop_stash<'a>(&'a self, q: &'a DropStashQuestion) -> DialogParts<'a> {
        let s = &q.stash;
        let name = s.message.as_deref().map_or_else(|| "Stashed changes".to_owned(), |m| format!("“{m}”"));
        let place = s.branch.as_ref().map(|b| format!(" on {b}")).unwrap_or_default();
        let when = ago(s.time, chrono::Utc::now().timestamp());
        let body = para(format!("{name}, stashed{place} {when}. Its changes are lost."));
        DialogParts::new(format!("Delete stash@{{{}}}?", s.index), body).confirm("Delete", true)
    }

    /// Closes the menu of an item of the log, if one is open.
    pub(crate) fn close_log_menu(&mut self) -> bool {
        self.log_menu.take().is_some()
    }

    /// Whether a question about `repo` can still be done as confirmed: its
    /// worktree may have been removed while it was up, by hand or by git.
    /// When not, says so (`not_done`, "Not reverted") rather than have git
    /// fail in a folder that is gone.
    pub(crate) fn still_there(&mut self, repo: &Repo, not_done: &str) -> bool {
        let removing = self.removal(&repo.worktree).is_some_and(|r| r.failed.is_none());
        let there = match repo.machine.host() {
            // A host is asked in the background: as it said last.
            Some(host) => !self.gone.contains(&(Some(host.to_owned()), repo.worktree.clone())),
            None => repo.worktree.is_dir(),
        };
        if !removing && there {
            return true;
        }
        self.error = Some(format!("{not_done}: {} was removed.", display_dir(&repo.worktree)));
        false
    }
}

/// Where a detached HEAD stands against the branch it was checked out
/// from: "3 commits behind the head of main".
pub(crate) fn detached_status(d: Option<&Detached>) -> String {
    if let Some(d) = d.filter(|d| d.rebasing) {
        return d.branch.as_ref().map_or_else(|| "Rebasing.".to_owned(), |b| format!("Rebasing {b}."));
    }
    let Some((d, branch)) = d.and_then(|d| Some((d, d.branch.as_ref()?))) else {
        return "Not on a branch.".into();
    };
    let commits = |n: usize| if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") };
    match (d.behind, d.ahead) {
        (0, 0) => format!("At the head of {branch}, but not on it."),
        (behind, 0) => format!("{} behind the head of {branch}.", commits(behind)),
        (0, ahead) => format!("{} ahead of {branch}, on no branch.", commits(ahead)),
        (behind, ahead) => format!("{} behind the head of {branch}, and {ahead} not on it.", commits(behind)),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use termroost_core::git::{Repo, Status};
    use termroost_core::{Command, Outcome};

    use super::*;
    use crate::git_panel::{Done, GitLog, GitRun};
    use crate::worktree_remove::Removal;

    fn git(dir: &Path, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// A repository in `root` with two commits, "first" and "second".
    fn two_commits(root: &Path) -> Option<Repo> {
        std::fs::create_dir(root).unwrap();
        git(root, &["init", "-q", "-b", "main"])?;
        // Files are compared as written, whatever the machine's setting.
        let settings =
            [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")];
        for (key, value) in settings {
            git(root, &["config", key, value]).unwrap();
        }
        for (file, msg) in [("a.txt", "first"), ("b.txt", "second")] {
            std::fs::write(root.join(file), "x\n").unwrap();
            git(root, &["add", "-A"]).unwrap();
            git(root, &["commit", "-q", "-m", msg]).unwrap();
        }
        Repo::discover(root)
    }

    /// An app on a database of its own, its one project in a repository
    /// with two commits, its log read.
    fn app_in_a_repo(dir: &Path) -> Option<(App, Repo)> {
        let root = dir.join("repo");
        two_commits(&root)?;
        let agents = dir.join("agent-homes");
        let config = termroost_core::Config {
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
        let mut core = termroost_core::Core::open(config).unwrap();
        let waits = if cfg!(windows) { "cmd /c more" } else { "sh -c \"exec cat\"" };
        core.dispatch(Command::SetDefaultShell(Some(waits.into()))).unwrap();
        let created = Command::CreateProject { name: "p".into(), working_dir: root.clone(), shell: None, host: None };
        let Ok(Outcome::Project(_)) = core.dispatch(created) else { panic!("no project") };
        let mut app = App::new(core, None).0;
        let s = app.core.state();
        let place = s.tab_working_dir(s.active_tab().unwrap());
        let _ = app
            .update(Message::GitStatus { statuses: vec![((None, place.clone()), Status::of(&place))], gone: vec![] });
        let repo = app.active_repo().unwrap().clone();
        let log = GitLog { commits: Some(repo.log(false, 50)), ..GitLog::default() };
        app.git_logs.insert(repo.worktree.clone(), log);
        Some((app, repo))
    }

    #[test]
    fn reverting_a_hunk_updates_the_uncommitted_count() {
        check_revert_count("false");
    }

    #[test]
    fn reverting_a_hunk_updates_the_uncommitted_count_with_crlf_conversion() {
        check_revert_count("true");
    }

    fn check_revert_count(autocrlf: &str) {
        use iced_test::Simulator;
        use iced_test::futures::futures::{StreamExt, executor::block_on};
        use iced_test::runtime;

        fn update(app: &mut App, message: Message) {
            let Some(mut actions) = runtime::task::into_stream(app.update(message)) else { return };
            while let Some(action) = block_on(actions.next()) {
                if let runtime::Action::Output(message) = action {
                    update(app, message);
                }
            }
        }

        fn panel(app: &App) -> Simulator<'_, Message> {
            Simulator::with_size(iced::Settings::default(), iced::Size::new(1280.0, 900.0), app.view())
        }

        fn click(app: &mut App, label: &'static str) {
            let mut ui = panel(app);
            ui.click(label).unwrap();
            for message in ui.into_messages() {
                update(app, message);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let Some(repo) = two_commits(&root) else { return eprintln!("git not available; skipping") };
        git(&root, &["config", "core.autocrlf", autocrlf]).unwrap();
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), &root);
        update(&mut app, Message::GitPoll);
        update(&mut app, Message::ShowPanel(crate::side_panel::SideTab::Git));
        panel(&app).find("1 change").unwrap();

        click(&mut app, "Uncommitted changes");
        click(&mut app, "Revert hunk");
        panel(&app).find("Reverted a hunk of a.txt.").unwrap();
        assert!(git(&root, &["diff", "HEAD"]).unwrap().is_empty());
        assert_eq!(repo.changes(&root), Ok(0));
        panel(&app).find("Nothing to commit").unwrap();
        update(&mut app, Message::GitPoll);
        panel(&app).find("Nothing to commit").unwrap();

        click(&mut app, "Undo");
        assert!(!git(&root, &["diff", "HEAD"]).unwrap().is_empty());
        panel(&app).find("1 change").unwrap();
        update(&mut app, Message::GitPoll);
        panel(&app).find("1 change").unwrap();
    }

    #[test]
    fn a_commit_is_reverted_once_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, repo)) = app_in_a_repo(dir.path()) else { return eprintln!("git not available; skipping") };
        let second = git(&repo.worktree, &["rev-parse", "HEAD"]).unwrap();

        let _ = app.update(Message::LogMenu(Some(LogMenu::Commit(second.clone()))));
        let _ = app.update(Message::AskRevert(second.clone()));
        assert!(app.log_menu.is_none());
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmRevert(q)) if q.commit.id == second));
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog.is_none() && app.git_run.is_none(), "nothing happens");

        let _ = app.update(Message::AskRevert(second.clone()));
        let _ = app.update(Message::Enter);
        assert!(app.dialog.is_none());
        assert_eq!(app.running_op(), Some(&GitOp::Revert(second)));
        let deadline = Instant::now() + Duration::from_secs(20);
        while git(&repo.worktree, &["log", "-1", "--format=%s"]).as_deref() != Some("Revert \"second\"") {
            assert!(Instant::now() < deadline, "not reverted");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!repo.worktree.join("b.txt").exists());
    }

    /// A revert asked in one repository and confirmed once another one's
    /// session is on screen (a notification clicked meanwhile) happens in
    /// the first.
    #[test]
    fn a_confirmed_revert_happens_where_it_was_asked() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, on_screen)) = app_in_a_repo(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        let asked = two_commits(&dir.path().join("asked")).unwrap();
        let commit = asked.log(false, 5).unwrap().remove(0);
        let question = RevertQuestion { repo: asked.clone(), branch: Some("main".into()), commit };
        app.dialog = Some(Dialog::ConfirmRevert(Box::new(question)));
        let _ = app.update(Message::Enter);
        let subject = |repo: &Repo| git(&repo.worktree, &["log", "-1", "--format=%s"]).unwrap_or_default();
        wait_for("reverting", || subject(&asked) == "Revert \"second\"");
        assert_eq!(subject(&on_screen), "second", "the one on screen is left alone");
    }

    /// A question about a worktree goes once git is removing it (as an
    /// agent can ask while it is up), and one confirmed after its folder
    /// went says so rather than have git fail there.
    #[test]
    fn a_question_goes_with_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, _)) = app_in_a_repo(dir.path()) else { return eprintln!("git not available; skipping") };
        let asked = two_commits(&dir.path().join("asked")).unwrap();
        let commit = asked.log(false, 5).unwrap().remove(0);
        let question = || {
            let q = RevertQuestion { repo: asked.clone(), branch: Some("main".into()), commit: commit.clone() };
            Some(Dialog::ConfirmRevert(Box::new(q)))
        };
        let removal = |failed: Option<&str>| Removal {
            common_dir: asked.common_dir.clone(),
            path: asked.worktree.clone(),
            host: None,
            head: None,
            failed: failed.map(Into::into),
            leftover: false,
            banner: None,
            asked: None,
        };

        app.dialog = question();
        app.removals.push(removal(None));
        let _ = app.update(Message::Noop);
        assert!(app.dialog.is_none(), "git is removing it");
        app.removals = vec![removal(Some("Permission denied"))];
        app.dialog = question();
        let _ = app.update(Message::Noop);
        assert!(app.dialog.is_some(), "git failed to: still there");
        app.removals.clear();

        // Gone some other way while the question was up.
        std::fs::rename(&asked.worktree, dir.path().join("moved")).unwrap();
        let _ = app.update(Message::Enter);
        assert!(app.dialog.is_none());
        assert!(app.git_run.is_none(), "git isn't run there");
        let said = format!("Not reverted: {} was removed.", display_dir(&asked.worktree));
        assert_eq!(app.error, Some(said));
    }

    /// A git failure in a repository the Git tab doesn't show is shown over
    /// the terminals, saying where.
    #[test]
    fn a_failure_elsewhere_is_shown_and_says_where() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, on_screen)) = app_in_a_repo(dir.path()) else {
            return eprintln!("git not available; skipping");
        };
        app.prefs.panel_open = true;
        app.prefs.side_tab = crate::side_panel::SideTab::Git;
        assert!(app.git_tab_shown());
        let elsewhere = dir.path().join("elsewhere");
        let running = |worktree: &Path| Some(GitRun { worktree: worktree.into(), op: GitOp::Stash, result: None });
        let failed =
            |worktree: &Path| Message::GitOpDone(worktree.into(), Err("error: no local changes to save".into()));

        app.git_run = running(&elsewhere);
        let _ = app.update(failed(&elsewhere));
        let said = format!("{}: error: no local changes to save", display_dir(&elsewhere));
        assert_eq!(app.error.take(), Some(said));
        assert!(app.git_run.is_none());

        // The one on screen says it in the Git tab.
        app.git_run = running(&on_screen.worktree);
        let _ = app.update(failed(&on_screen.worktree));
        assert!(app.error.is_none());
        assert!(matches!(&app.git_run, Some(GitRun { result: Some(Err(_)), .. })));
    }

    /// Checking out a branch from a detached HEAD with a commit on no
    /// branch asks first.
    #[test]
    fn leaving_a_commit_behind_is_asked_first() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, repo)) = app_in_a_repo(dir.path()) else { return eprintln!("git not available; skipping") };
        git(&repo.worktree, &["switch", "-q", "--detach", "HEAD~1"]).unwrap();
        git(&repo.worktree, &["commit", "-q", "--allow-empty", "-m", "made here"]).unwrap();
        let left = repo.detached_from();
        let detached = repo.detached(left.as_deref(), 50).unwrap();
        assert_eq!(detached.as_ref().map(|d| d.orphaned), Some(1));
        app.git_logs.get_mut(&repo.worktree).unwrap().detached = detached;
        let back = || Message::GitOp(GitOp::CheckOutBranch { branch: "main".into(), leave_behind: false });
        let head = || git(&repo.worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap();

        let _ = app.update(back());
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmLeave(q)) if q.count == 1 && q.target == "main"));
        assert!(app.git_run.is_none(), "not yet");
        let _ = app.update(Message::DialogCancel);
        assert_eq!(head(), "HEAD", "still detached");

        let _ = app.update(back());
        let _ = app.update(Message::Enter);
        let leave = GitOp::CheckOutBranch { branch: "main".into(), leave_behind: true };
        assert_eq!(app.running_op(), Some(&leave));
        wait_for("checking out", || head() == "main");
    }

    /// Waits until `done` holds, for git working on a thread.
    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "{what} took too long");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn changes_are_stashed_and_popped_from_the_menus() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, repo)) = app_in_a_repo(dir.path()) else { return eprintln!("git not available; skipping") };
        let file = repo.worktree.join("a.txt");
        std::fs::write(&file, "changed\n").unwrap();
        let stashed = || git(&repo.worktree, &["stash", "list"]).unwrap_or_default();

        let _ = app.update(Message::LogMenu(Some(LogMenu::Changes)));
        assert_eq!(app.log_menu, Some(LogMenu::Changes));
        let _ = app.update(Message::GitOp(GitOp::Stash));
        assert!(app.log_menu.is_none());
        // git takes the stash before it puts the files back, and lets go
        // of the index last: only then can the next git use it.
        let lock = repo.git_dir.join("index.lock");
        let back = || std::fs::read_to_string(&file).unwrap() == "x\n";
        wait_for("stashing", || !stashed().is_empty() && back() && !lock.exists());
        let _ =
            app.update(Message::GitOpDone(repo.worktree.clone(), Ok(Done { said: "Stashed.".into(), noted: false })));
        assert!(app.git_run.is_none(), "the log shows it: no note");

        let stashes = repo.stashes().unwrap();
        let id = stashes[0].id.clone();
        app.git_logs.get_mut(&repo.worktree).unwrap().stashes = stashes;
        let _ = app.update(Message::LogMenu(Some(LogMenu::Stash(id.clone()))));
        let _ = app.update(Message::AskDropStash(id.clone()));
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmDropStash(q)) if q.stash.id == id));
        let _ = app.update(Message::DialogCancel);
        assert!(app.git_run.is_none(), "kept");

        let _ = app.update(Message::GitOp(GitOp::Unstash { id, keep: false }));
        wait_for("popping", || stashed().is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\n");
    }

    #[test]
    fn only_outcomes_worth_saying_leave_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut app, repo)) = app_in_a_repo(dir.path()) else { return eprintln!("git not available; skipping") };
        let running = || {
            let op = GitOp::Unstash { id: "1234567".into(), keep: false };
            Some(GitRun { worktree: repo.worktree.clone(), op, result: None })
        };
        let done = |said: &str, noted| Message::GitOpDone(repo.worktree.clone(), Ok(Done { said: said.into(), noted }));

        app.git_run = running();
        let _ = app.update(done("Popped the stash.", false));
        assert!(app.git_run.is_none(), "the log shows it");

        app.git_run = running();
        let said = "Popped the stash. What was staged in it no longer stages here, so it came back unstaged.";
        let _ = app.update(done(said, true));
        assert_eq!(app.git_run.and_then(|r| r.result), Some(Ok(said.to_owned())));
    }

    #[test]
    fn detached_statuses() {
        let d = |branch: Option<&str>, behind, ahead| Detached {
            branch: branch.map(Into::into),
            behind,
            ahead,
            ..Detached::default()
        };
        let status = |d: Detached| detached_status(Some(&d));
        assert_eq!(status(d(Some("main"), 3, 0)), "3 commits behind the head of main.");
        assert_eq!(status(d(Some("main"), 1, 0)), "1 commit behind the head of main.");
        assert_eq!(status(d(Some("main"), 0, 0)), "At the head of main, but not on it.");
        assert_eq!(status(d(Some("main"), 0, 2)), "2 commits ahead of main, on no branch.");
        assert_eq!(status(d(Some("main"), 2, 1)), "2 commits behind the head of main, and 1 not on it.");
        assert_eq!(status(d(None, 0, 0)), "Not on a branch.");
        assert_eq!(status(Detached { rebasing: true, ..d(Some("fix/a"), 2, 1) }), "Rebasing fix/a.");
        assert_eq!(detached_status(None), "Not on a branch.");
    }
}
