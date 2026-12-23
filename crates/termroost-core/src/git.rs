//! Git awareness for sessions: the branch a directory is on, and working
//! trees made beside a repository. The `diff` module reads what changed, in
//! commits and in the working tree, and stages and commits changes; the
//! `changed` module says which files are not committed, for marks on them;
//! the `ignored` module keeps the changes the user ignored out of the way; the
//! `branch_list` module lists branches with how far they are merged, and
//! deletes them; the `checkout` module moves the working tree to another
//! commit or branch, and reverts commits; the `stash` module sets changes
//! aside and brings them back; the `line_changes` module says which lines
//! of a file being edited differ from the last commit.
//!
//! [`Repo::discover`] and [`Repo::head`] only read files under `.git`, so a
//! front end can poll them for every visible session. Everything else runs
//! the `git` program.

mod branch_list;
mod changed;
mod checkout;
mod diff;
mod ignored;
mod line_changes;
mod stash;
mod tree;

use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub use branch_list::{Branch, BranchInfo, BranchList, BranchMarks, BranchStanding, Unmerged};
pub use changed::{Change, Changed};
pub use checkout::Detached;
pub use diff::{CommitDetails, DiffLine, FileDiff, FileStatus, Hunk, LineKind, Signature, Version, WorkingChanges};
pub use line_changes::{Committed, LineChange, line_changes};
pub use stash::{Stash, Unstashed};
pub use tree::Rev;

use serde::{Deserialize, Serialize};

use crate::remote::Machine;
use crate::remote::wire::GitOp;

/// How long git may take on a remote host: longer than a pull or push may
/// take there (see [`REMOTE_TIMEOUT`]).
const HOST_TIMEOUT: Duration = Duration::from_secs(6 * 60);

/// How long a host gets for what is asked of it on the GUI thread (a small
/// file read or written): the window waits that long at most.
const QUICK_TIMEOUT: Duration = Duration::from_secs(5);

/// The working tree a directory belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// The computer it is on: its methods run git there.
    #[serde(skip)]
    pub machine: Machine,
    /// Top directory of the working tree.
    pub worktree: PathBuf,
    /// The working tree's own git directory: `<worktree>/.git`, or
    /// `<repository>/.git/worktrees/<name>` for a linked worktree.
    pub git_dir: PathBuf,
    /// The git directory shared by all working trees of the repository.
    pub common_dir: PathBuf,
}

impl Repo {
    /// Where the working tree has the file git calls `name`.
    pub fn file(&self, name: &str) -> PathBuf {
        self.machine.native(self.worktree.join(name))
    }
}

/// What a working tree has checked out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Head {
    Branch(String),
    /// No branch; at this commit (abbreviated).
    Detached(String),
}

impl std::fmt::Display for Head {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Head::Branch(b) => f.write_str(b),
            Head::Detached(c) => write!(f, "{c} (detached)"),
        }
    }
}

/// Where a directory stands in git.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub repo: Repo,
    /// `None` when HEAD could not be read.
    pub head: Option<Head>,
}

/// How much of a working tree is not committed (see [`Changed::count`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uncommitted {
    /// Changed files, and new ones git does not ignore.
    pub changes: usize,
    /// How many of them are a change the user ignored and nothing else (see
    /// [`Repo::ignore_change`]).
    pub ignored: usize,
}

impl Uncommitted {
    /// The changes that wait to be committed: all but the ignored ones.
    pub fn waiting(&self) -> usize {
        self.changes.saturating_sub(self.ignored)
    }
}

/// One file (or new folder) of `git status`: what is staged of it and what
/// is not, each as git's letter for it (a space: nothing), and its path from
/// the top of the working tree.
pub(crate) struct StatusEntry<'a> {
    pub staged: char,
    pub unstaged: char,
    pub path: &'a str,
}

/// The entries of `git status --porcelain -z`.
fn status_entries(out: &str) -> Vec<StatusEntry<'_>> {
    let mut entries = Vec::new();
    let mut fields = out.split('\0');
    while let Some(field) = fields.next() {
        let mut chars = field.chars();
        let (Some(staged), Some(unstaged), Some(' ')) = (chars.next(), chars.next(), chars.next()) else { continue };
        // A rename or copy is followed by where the file was.
        if [staged, unstaged].iter().any(|c| matches!(c, 'R' | 'C')) {
            fields.next();
        }
        entries.push(StatusEntry { staged, unstaged, path: chars.as_str() });
    }
    entries
}

impl Status {
    /// Looks up the repository holding `dir` and its checked-out branch.
    /// `None` when `dir` is not in a repository or does not exist (such as a
    /// deleted worktree; a parent repository does not count then).
    pub fn of(dir: &Path) -> Option<Status> {
        if !dir.is_dir() {
            return None;
        }
        let repo = Repo::discover(dir)?;
        let head = repo.head();
        Some(Status { repo, head })
    }
}

impl Repo {
    /// Runs `op` on the repository's remote host, if it is on one: `None`
    /// on this computer. A failure to ask comes back as `failed` makes it.
    fn on_host<T: serde::de::DeserializeOwned>(&self, op: GitOp, failed: impl FnOnce(String) -> T) -> Option<T> {
        let host = self.machine.remote()?;
        let request = crate::remote::wire::Request::Git { repo: self.clone(), op };
        Some(host.call(request, HOST_TIMEOUT).unwrap_or_else(failed))
    }

    /// [`Repo::on_host`] for what is quick and may be asked on the GUI
    /// thread: only of a host that is connected, and not for long.
    fn on_host_quick<T: serde::de::DeserializeOwned>(&self, op: GitOp, failed: impl FnOnce(String) -> T) -> Option<T> {
        let host = self.machine.remote()?;
        let request = crate::remote::wire::Request::Git { repo: self.clone(), op };
        let answer = host.call_if_up(request, QUICK_TIMEOUT);
        Some(answer.unwrap_or_else(|| failed(format!("{} can't be asked right now", host.name()))))
    }

    /// The working tree holding `dir`, found by looking for `.git` in it and
    /// its parents. `None` outside a repository.
    pub fn discover(dir: &Path) -> Option<Repo> {
        for dir in dir.ancestors() {
            let dot_git = dir.join(".git");
            let Ok(meta) = std::fs::metadata(&dot_git) else { continue };
            let git_dir = if meta.is_dir() {
                dot_git
            } else {
                // A linked worktree or submodule: `gitdir: <path>`.
                let text = std::fs::read_to_string(&dot_git).ok()?;
                let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
                normalize(&dir.join(target))
            };
            if !git_dir.join("HEAD").is_file() {
                return None;
            }
            let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
                Ok(rel) => normalize(&git_dir.join(rel.trim())),
                Err(_) => git_dir.clone(),
            };
            return Some(Repo { machine: Machine::Local, worktree: dir.to_path_buf(), git_dir, common_dir });
        }
        None
    }

    /// The checked-out branch, or the commit when detached.
    pub fn head(&self) -> Option<Head> {
        if let Some(out) = self.on_host(GitOp::Head, |_| None) {
            return out;
        }
        let text = std::fs::read_to_string(self.git_dir.join("HEAD")).ok()?;
        let text = text.trim();
        if let Some(target) = text.strip_prefix("ref:") {
            let target = target.trim();
            // The reftable backend keeps HEAD elsewhere and leaves this stub.
            if target == "refs/heads/.invalid" {
                return self.head_from_git();
            }
            return Some(Head::Branch(target.strip_prefix("refs/heads/").unwrap_or(target).to_owned()));
        }
        let is_hex = text.len() >= 7 && text.bytes().all(|b| b.is_ascii_hexdigit());
        is_hex.then(|| Head::Detached(text[..7].to_owned()))
    }

    fn head_from_git(&self) -> Option<Head> {
        if let Ok(branch) = git(&self.worktree, &["symbolic-ref", "--short", "-q", "HEAD"]) {
            return Some(Head::Branch(branch.trim().to_owned()));
        }
        let commit = git(&self.worktree, &["rev-parse", "--short", "HEAD"]).ok()?;
        Some(Head::Detached(commit.trim().to_owned()))
    }

    /// Whether this is a linked worktree (made with `git worktree add`).
    pub fn is_linked(&self) -> bool {
        self.git_dir != self.common_dir
    }

    /// The repository's main working tree, when its git directory is the
    /// usual `.git` inside it.
    pub fn main_worktree(&self) -> Option<PathBuf> {
        let parent = self.common_dir.parent()?;
        (self.common_dir.file_name()? == ".git").then(|| parent.to_path_buf())
    }

    /// Branches and working trees, for planning a new worktree.
    pub fn branches(&self) -> Result<Branches, String> {
        if let Some(out) = self.on_host(GitOp::Branches, Err) {
            return out;
        }
        let refs = git(&self.worktree, &["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes"])?;
        let list = git(&self.worktree, &["worktree", "list", "--porcelain"])?;
        Ok(Branches::parse(&refs, &list))
    }

    /// A free path for a worktree of `branch`, side by side with this working
    /// tree (so on the same drive): `<parent>/<repository>-<branch>`, named
    /// after the main working tree's folder.
    /// On a remote host, which isn't asked for each name typed, the path is
    /// not checked: one that is taken fails when the worktree is made.
    pub fn suggest_worktree_path(&self, branch: &str) -> Option<PathBuf> {
        let parent = self.worktree.parent()?;
        let main = self.main_worktree().unwrap_or_else(|| self.worktree.clone());
        let name = main.file_name()?.to_string_lossy().into_owned();
        let stem = format!("{name}-{}", slug(branch));
        let mut path = parent.join(&stem);
        if self.machine.is_remote() {
            return Some(path);
        }
        let mut n = 2;
        while path.exists() {
            path = parent.join(format!("{stem}-{n}"));
            n += 1;
        }
        Some(path)
    }

    /// Where a session working in `dir` (inside this working tree) belongs in
    /// the working tree at `other`: the same subdirectory when it exists
    /// there, else the top.
    /// On a remote host it is asked only while connected (this is called
    /// on the GUI thread); otherwise the top it is.
    pub fn same_place_in(&self, dir: &Path, other: &Path) -> PathBuf {
        if let Some(host) = self.machine.remote() {
            let op = GitOp::SamePlaceIn { dir: dir.into(), other: other.into() };
            let request = crate::remote::wire::Request::Git { repo: self.clone(), op };
            return host.call_if_up(request, Duration::from_secs(10)).unwrap_or_else(|| other.to_path_buf());
        }
        match dir.strip_prefix(&self.worktree) {
            Ok(rel) if !rel.as_os_str().is_empty() && other.join(rel).is_dir() => other.join(rel),
            _ => other.to_path_buf(),
        }
    }

    /// Makes a working tree for `branch` at `path`, as `plan` says. `base` is
    /// where a new branch starts (`None`: this working tree's HEAD). A new
    /// branch does not track its base, even a remote one (git's default),
    /// since pushing it then fails over the names differing; its first push
    /// gives it an upstream of its own.
    pub fn add_worktree(&self, path: &Path, branch: &str, plan: &Plan, base: Option<&str>) -> Result<(), String> {
        if let Some(out) = self.on_host(
            GitOp::AddWorktree {
                path: path.into(),
                branch: branch.to_owned(),
                plan: plan.clone(),
                base: base.map(str::to_owned),
            },
            Err,
        ) {
            return out;
        }
        let path = path.to_string_lossy();
        let path: &str = &path;
        let mut args: Vec<&str> = vec!["worktree", "add"];
        match plan {
            Plan::NewBranch => {
                args.extend(["--no-track", "-b", branch, path]);
                args.extend(base);
            }
            Plan::Existing => args.extend([path, branch]),
            Plan::Track(remote) => args.extend(["--track", "-b", branch, path, remote]),
            Plan::CheckedOut(dir) => {
                return Err(format!("{branch} is already checked out in {}", dir.display()));
            }
        }
        git(&self.worktree, &args).map(drop)
    }

    /// The uncommitted changes in the working tree at `path` (this one, or
    /// another of the repository's): changed files, and new ones git does
    /// not ignore. `git worktree remove` keeps a working tree with any of
    /// these unless forced. (A new folder counts once.)
    /// It runs in the background, often while an agent works in the
    /// working tree, so it never takes the index lock (`status` otherwise
    /// may, to save what it learned), which would make the agent's git
    /// commands fail.
    pub fn changes(&self, path: &Path) -> Result<usize, String> {
        if let Some(out) = self.on_host(GitOp::Changes(path.into()), Err) {
            return out;
        }
        changes_at(path)
    }

    /// Removes the linked working tree at `path`, deleting its folder; `force`
    /// deletes uncommitted changes too. Branches are kept (see
    /// [`Repo::branch_standing`] for deleting its own). git runs from the
    /// main working tree, so its own working directory is not in the folder
    /// it deletes (Windows cannot delete a folder a process is working in;
    /// see [`crate::detect::processes_in`] for the others).
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), String> {
        if let Some(out) = self.on_host(GitOp::RemoveWorktree { path: path.into(), force }, Err) {
            return out;
        }
        let path = path.to_string_lossy();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path);
        git(&self.main_dir(), &args).map(drop)
    }

    /// Whether git lists a working tree at `path`. git forgets a worktree it
    /// removes even when it cannot delete all of its folder.
    pub fn has_worktree(&self, path: &Path) -> Result<bool, String> {
        if let Some(out) = self.on_host(GitOp::HasWorktree(path.into()), Err) {
            return out;
        }
        let list = git(&self.main_dir(), &["worktree", "list", "--porcelain"])?;
        Ok(Branches::parse("", &list).worktrees.iter().any(|w| same_path(&w.path, path)))
    }

    /// Deletes what is left of the folder of a worktree git removed but
    /// could not delete all of (see [`Repo::has_worktree`]). Refuses while
    /// git still lists it.
    pub fn remove_leftover(&self, path: &Path) -> Result<(), String> {
        if let Some(out) = self.on_host(GitOp::RemoveLeftover(path.into()), Err) {
            return out;
        }
        if self.has_worktree(path)? {
            return Err(format!("{} is still a worktree", path.display()));
        }
        std::fs::remove_dir_all(path).map_err(|e| format!("could not delete {}: {e}", path.display()))
    }

    /// Where git runs for the repository as a whole: the main working tree,
    /// whose folder is never removed.
    fn main_dir(&self) -> PathBuf {
        self.main_worktree().unwrap_or_else(|| self.common_dir.clone())
    }

    /// The repository as seen from its main working tree, which is never
    /// removed: for git about the repository as a whole once a linked
    /// worktree, maybe this one, is gone.
    pub fn at_main_worktree(&self) -> Repo {
        Repo {
            machine: self.machine.clone(),
            worktree: self.main_dir(),
            git_dir: self.common_dir.clone(),
            common_dir: self.common_dir.clone(),
        }
    }

    /// How this working tree's commits stand against the remotes, as of the
    /// last fetch. `unpushed` covers the newest `limit` commits of HEAD
    /// (and of `left`, the branch a detached HEAD was checked out from,
    /// whose commits after it the log lists too), or of every branch when
    /// `all`.
    pub fn tracking(&self, all: bool, limit: usize, left: Option<&str>) -> Result<Tracking, String> {
        if let Some(out) = self.on_host(GitOp::Tracking { all, limit, left: left.map(str::to_owned) }, Err) {
            return out;
        }
        let branch = match self.head() {
            Some(Head::Branch(branch)) => Some(branch),
            _ => None,
        };
        // A new repository has no HEAD commit to list from.
        let listed = all || self.head_commit().is_some();
        let max = format!("--max-count={limit}");
        let left = left.map(|b| format!("refs/heads/{b}"));
        let tips = match (all, &left) {
            (true, _) => vec!["--branches"],
            (false, Some(left)) => vec!["HEAD", left],
            (false, None) => vec!["HEAD"],
        };
        // Starting git is most of what each of these costs, so they run at
        // once, before it is known whether there is a remote at all.
        std::thread::scope(|s| {
            let upstream = branch.map(|branch| {
                s.spawn(move || {
                    let format = "--format=%(upstream:short)%09%(upstream:remotename)%09%(upstream:track,nobracket)";
                    git(&self.worktree, &["for-each-ref", format, &format!("refs/heads/{branch}")])
                })
            });
            let unpushed = listed.then(|| {
                s.spawn(|| {
                    let mut args = vec!["rev-list"];
                    args.extend(&tips);
                    args.extend(["--not", "--remotes", &max]);
                    git(&self.worktree, &args)
                })
            });
            let remotes = self.remotes()?;
            if remotes.is_empty() {
                return Ok(Tracking::default());
            }
            let mut t = Tracking::default();
            if let Some(line) = upstream.map(joined).transpose()? {
                let mut parts = line.trim_end().split('\t');
                let mut part = || parts.next().unwrap_or("");
                let (upstream, remote, track) = (part(), part(), part());
                // The remote the branch is set to use counts even while its
                // branch there is missing: not pushed yet, or deleted.
                t.remote = Some(remote.to_owned()).filter(|r| !r.is_empty());
                // A missing remote branch counts as no upstream.
                if !upstream.is_empty() && track != "gone" {
                    // "ahead 2, behind 1", either alone, or nothing when even.
                    for count in track.split(", ") {
                        match count.split_once(' ') {
                            Some(("ahead", n)) => t.ahead = n.parse().unwrap_or(0),
                            Some(("behind", n)) => t.behind = n.parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                    t.upstream = Some(upstream.to_owned());
                }
            }
            if t.remote.is_none() {
                t.remote = remotes.iter().find(|r| r.name == "origin").or(remotes.first()).map(|r| r.name.clone());
            }
            if let Some(out) = unpushed.map(joined).transpose()? {
                t.unpushed = out.lines().map(str::trim).filter(|l| !l.is_empty()).map(Into::into).collect();
            }
            t.remotes = remotes;
            Ok(t)
        })
    }

    /// The repository's remotes, in the order `git remote` lists them.
    pub fn remotes(&self) -> Result<Vec<Remote>, String> {
        if let Some(out) = self.on_host(GitOp::Remotes, Err) {
            return out;
        }
        // The URLs are read from the config at the same time, so they show
        // as they were set rather than rewritten by `insteadOf`. git fails
        // when no URL is set at all.
        let (names, urls) = std::thread::scope(|s| {
            let urls =
                s.spawn(|| git(&self.worktree, &["config", "-z", "--get-regexp", r"^remote\..*\.(url|pushurl)$"]));
            (git(&self.worktree, &["remote"]), joined(urls))
        });
        let mut remotes: Vec<Remote> = names?
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| Remote { name: name.to_owned(), url: String::new(), push_url: None })
            .collect();
        fill_remote_urls(&mut remotes, &urls.unwrap_or_default());
        Ok(remotes)
    }

    /// Pushes the checked-out branch. A branch without an upstream is pushed
    /// to the remote [`Repo::tracking`] names, and gets it as its upstream.
    /// Returns what happened, in a sentence.
    pub fn push(&self) -> Result<String, String> {
        if let Some(out) = self.on_host(GitOp::Push, Err) {
            return out;
        }
        let Some(Head::Branch(branch)) = self.head() else {
            return Err("Not on a branch: check one out to push it.".into());
        };
        let t = self.tracking(false, 1, None)?;
        let Some(remote) = t.remote else { return Err("This repository has no remote to push to.".into()) };
        match &t.upstream {
            Some(upstream) => {
                git_remote(&self.worktree, &["push"])?;
                Ok(format!("Pushed {branch} to {upstream}."))
            }
            None => {
                git_remote(&self.worktree, &["push", "--set-upstream", &remote, &branch])?;
                Ok(format!("Pushed {branch} to {remote}, which it now tracks."))
            }
        }
    }

    /// Pulls the checked-out branch's upstream, rebasing the branch's own
    /// commits on top of it, or merging it when `rebase` is off. Returns what
    /// happened, in a sentence.
    pub fn pull(&self, rebase: bool) -> Result<String, String> {
        if let Some(out) = self.on_host(GitOp::Pull { rebase }, Err) {
            return out;
        }
        let Some(Head::Branch(branch)) = self.head() else {
            return Err("Not on a branch: check one out to pull into it.".into());
        };
        let t = self.tracking(false, 1, None)?;
        if t.remote.is_none() {
            return Err("This repository has no remote to pull from.".into());
        }
        let Some(upstream) = t.upstream else {
            return Err(format!("{branch} does not track a remote branch yet: push it first."));
        };
        // Whether anything came in shows in HEAD; git's own words vary with
        // the language and with rebasing or merging.
        let before = self.head_commit();
        git_remote(&self.worktree, &["pull", if rebase { "--rebase" } else { "--no-rebase" }])?;
        Ok(if self.head_commit() == before {
            format!("{branch} is up to date with {upstream}.")
        } else if rebase {
            format!("Pulled {upstream} and rebased {branch} on it.")
        } else {
            format!("Pulled {upstream} into {branch}.")
        })
    }

    /// Makes the checked-out branch pull from and push to `remote`, tracking
    /// the same branch it tracks now (or one of its own name) there. The
    /// remote is fetched first, so how the branch stands against it is
    /// current; when that fails, nothing changes. Returns what happened, in
    /// a sentence.
    pub fn use_remote(&self, remote: &str) -> Result<String, String> {
        if let Some(out) = self.on_host(GitOp::UseRemote(remote.to_owned()), Err) {
            return out;
        }
        let Some(Head::Branch(branch)) = self.head() else {
            return Err("Not on a branch: check one out to choose its remote.".into());
        };
        let merge_key = format!("branch.{branch}.merge");
        // git fails when it is not set.
        let merge = git(&self.worktree, &["config", "--get", &merge_key])
            .map(|m| m.trim().to_owned())
            .ok()
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("refs/heads/{branch}"));
        git_remote(&self.worktree, &["fetch", "--", remote])
            .map_err(|e| format!("Could not fetch {remote}, so {branch} was left as it was.\n{e}"))?;
        git(&self.worktree, &["config", &format!("branch.{branch}.remote"), remote])?;
        git(&self.worktree, &["config", &merge_key, &merge])?;
        let name = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
        Ok(match self.tracking(false, 1, None)?.upstream {
            Some(upstream) => format!("{branch} now pulls from and pushes to {upstream}."),
            None => format!("{branch} now uses {remote}, which has no {name} branch yet: Push makes it."),
        })
    }

    /// Adds a remote called `name` at `url`. Nothing is fetched from it yet.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), String> {
        if let Some(out) = self.on_host(GitOp::AddRemote { name: name.to_owned(), url: url.to_owned() }, Err) {
            return out;
        }
        git(&self.worktree, &["remote", "add", "--", name, url]).map(drop)
    }

    /// Points the remote `name` at `url`: fetches come from there, and so do
    /// pushes unless the remote has a push URL of its own.
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<(), String> {
        if let Some(out) = self.on_host(GitOp::SetRemoteUrl { name: name.to_owned(), url: url.to_owned() }, Err) {
            return out;
        }
        git(&self.worktree, &["remote", "set-url", "--", name, url]).map(drop)
    }

    /// The latest `limit` commits of this working tree's HEAD, or of every
    /// branch and tag when `all` (not the stash), newest first. (Those of
    /// the branch a detached HEAD was checked out from that are after it
    /// come with [`Repo::detached`].)
    pub fn log(&self, all: bool, limit: usize) -> Result<Vec<Commit>, String> {
        if let Some(out) = self.on_host(GitOp::Log { all, limit }, Err) {
            return out;
        }
        // Each stash would show as two or three commits.
        let revs: &[&str] = if all { &["--exclude=refs/stash", "--all"] } else { &["HEAD"] };
        match self.commits(revs, limit) {
            Ok(commits) => Ok(commits),
            // A new repository: git complains that there are no commits yet.
            Err(_) if self.head_commit().is_none() && !all => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The latest `limit` commits of `revs`, newest first.
    fn commits(&self, revs: &[&str], limit: usize) -> Result<Vec<Commit>, String> {
        let max = format!("--max-count={limit}");
        // Unit and record separators keep subjects and names unambiguous.
        // Full ref names tell local branches from remote ones.
        let format = "--format=%H%x1f%h%x1f%an%x1f%at%x1f%D%x1f%P%x1f%s%x1e";
        let mut args = vec!["-c", "log.showSignature=false", "log", "--no-color", "--decorate=full", &max, format];
        args.extend(revs);
        args.push("--");
        git(&self.worktree, &args).map(|out| parse_log(&out))
    }

    /// The commit HEAD points at, read from the files under `.git`.
    fn head_commit(&self) -> Option<String> {
        let head = std::fs::read_to_string(self.git_dir.join("HEAD")).ok()?;
        let Some(target) = head.trim().strip_prefix("ref:").map(str::trim) else {
            return Some(head.trim().to_owned());
        };
        if let Ok(id) = std::fs::read_to_string(self.common_dir.join(target)) {
            return Some(id.trim().to_owned());
        }
        let packed = std::fs::read_to_string(self.common_dir.join("packed-refs")).ok()?;
        packed.lines().find_map(|l| l.strip_suffix(target)?.strip_suffix(' ').map(str::to_owned))
    }

    /// A fingerprint of where HEAD and every branch and tag point, of the
    /// stash, and of the repository's config. It changes when a commit,
    /// checkout, reset, rebase or fetch moves a ref, when a stash is made or
    /// taken out, and when a remote or the branch a branch tracks changes. It only reads files, so it can be checked often to decide
    /// when to run `git log`.
    pub fn ref_stamp(&self) -> u64 {
        if let Some(out) = self.on_host(GitOp::RefStamp, |_| 0) {
            return out;
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let read = |p: &Path| std::fs::read(p).ok();
        read(&self.git_dir.join("HEAD")).hash(&mut h);
        // Taking out a stash but the newest only changes the stash's log.
        for file in ["config", "packed-refs", "reftable/tables.list", "logs/refs/stash"] {
            read(&self.common_dir.join(file)).hash(&mut h);
        }
        let mut dirs = vec![self.common_dir.join("refs")];
        let mut loose = Vec::new();
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for e in entries.flatten() {
                match e.file_type() {
                    Ok(t) if t.is_dir() => dirs.push(e.path()),
                    Ok(_) => loose.push(e.path()),
                    Err(_) => {}
                }
            }
        }
        loose.sort();
        for file in loose {
            file.hash(&mut h);
            read(&file).hash(&mut h);
        }
        h.finish()
    }
}

/// [`Repo::changes`] of the working tree at `path`, on this computer.
pub(crate) fn changes_at(path: &Path) -> Result<usize, String> {
    let out = git(path, &["--no-optional-locks", "status", "--porcelain"])?;
    Ok(out.lines().filter(|l| !l.trim().is_empty()).count())
}

/// How a working tree's commits stand against its remotes, from what the
/// last fetch (or pull, or push) saw of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracking {
    /// The remote the checked-out branch pulls from and pushes to: the one
    /// it is set to track, else `origin`, else the first remote. `None` when
    /// the repository has no remote.
    pub remote: Option<String>,
    /// The branch the checked-out branch tracks, such as `origin/main`.
    pub upstream: Option<String>,
    /// Commits on the branch but not on its upstream.
    pub ahead: usize,
    /// Commits on the upstream but not on the branch.
    pub behind: usize,
    /// Commits that are on no remote branch at all.
    pub unpushed: HashSet<String>,
    /// Every remote of the repository.
    pub remotes: Vec<Remote>,
}

/// A remote of a repository: somewhere its branches are fetched from and
/// pushed to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    /// Where it is fetched from, as set; empty when it has no URL.
    pub url: String,
    /// Where pushes go, when that is set apart from `url`.
    pub push_url: Option<String>,
}

/// Fills in the URLs of `remotes` from `git config -z --get-regexp` output:
/// `remote.<name>.url\n<url>\0` per entry. A remote's first URL counts, as
/// for git.
fn fill_remote_urls(remotes: &mut [Remote], out: &str) {
    for entry in out.split('\0') {
        let Some((key, value)) = entry.split_once('\n') else { continue };
        // Remote names may contain dots; the variable is after the last one.
        let Some((name, var)) = key.strip_prefix("remote.").and_then(|k| k.rsplit_once('.')) else { continue };
        let Some(remote) = remotes.iter_mut().find(|r| r.name == name) else { continue };
        match var {
            "url" if remote.url.is_empty() => remote.url = value.to_owned(),
            "pushurl" if remote.push_url.is_none() => remote.push_url = Some(value.to_owned()),
            _ => {}
        }
    }
}

/// One commit, as `git log` lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    /// The abbreviated id.
    pub short: String,
    pub author: String,
    /// When it was authored, in seconds since the epoch.
    pub time: i64,
    pub subject: String,
    /// Branches and tags pointing at it (tags as `tag: v1.0`, remote
    /// branches as `origin/main`).
    pub refs: Vec<String>,
    /// The local branches among `refs`.
    pub branches: Vec<String>,
    /// The working tree's HEAD points at it.
    pub head: bool,
    /// It has more than one parent.
    pub merge: bool,
}

/// Parses `git log --decorate=full` output in the format [`Repo::log`]
/// asks for.
fn parse_log(out: &str) -> Vec<Commit> {
    out.split('\u{1e}')
        .filter_map(|record| {
            let mut f = record.trim_start_matches(['\r', '\n']).split('\u{1f}');
            let id = f.next().filter(|id| !id.is_empty())?.to_owned();
            let short = f.next()?.to_owned();
            let author = f.next()?.to_owned();
            let time = f.next()?.parse().unwrap_or(0);
            let decorations = f.next()?;
            let merge = f.next()?.split_whitespace().count() > 1;
            let subject = f.next()?.trim_end().to_owned();
            let mut head = false;
            let (mut refs, mut branches) = (Vec::new(), Vec::new());
            for d in decorations.split(", ").filter(|d| !d.is_empty()) {
                let d = match d.strip_prefix("HEAD -> ") {
                    Some(branch) => {
                        head = true;
                        branch
                    }
                    None if d == "HEAD" => {
                        head = true;
                        continue;
                    }
                    None => d,
                };
                // `origin/HEAD` only repeats the remote's default branch.
                if d.ends_with("/HEAD") {
                    continue;
                }
                if let Some(branch) = d.strip_prefix("refs/heads/") {
                    branches.push(branch.to_owned());
                    refs.push(branch.to_owned());
                } else if let Some(tag) = d.strip_prefix("tag: refs/tags/") {
                    refs.push(format!("tag: {tag}"));
                } else {
                    refs.push(d.strip_prefix("refs/remotes/").unwrap_or(d).to_owned());
                }
            }
            Some(Commit { id, short, author, time, subject, refs, branches, head, merge })
        })
        .collect()
}

/// Branches of a repository and the working trees that have them checked out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branches {
    pub local: Vec<String>,
    /// Remote-tracking branches, as `<remote>/<branch>`.
    pub remote: Vec<String>,
    /// Every working tree, the main one first.
    pub worktrees: Vec<Worktree>,
}

/// A working tree of a repository, as `git worktree list` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub path: PathBuf,
    /// What it has checked out; `None` for a bare repository.
    pub head: Option<Head>,
    /// Its folder is gone; `git worktree prune` would forget it.
    pub prunable: bool,
}

impl Worktree {
    /// Whether a session can work in it: it has files, and they exist.
    pub fn usable(&self) -> bool {
        self.head.is_some() && !self.prunable
    }
}

/// How a worktree for a branch name would be made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Plan {
    /// No such branch yet: create it.
    NewBranch,
    /// Check out the existing local branch.
    Existing,
    /// Create the branch tracking this remote-tracking branch (`origin/x`).
    Track(String),
    /// The branch is checked out in this working tree already (git allows a
    /// branch in one working tree only).
    CheckedOut(PathBuf),
}

impl Branches {
    /// Parses `git for-each-ref --format=%(refname)` and `git worktree list --porcelain`.
    fn parse(refs: &str, worktrees: &str) -> Branches {
        let mut out = Branches::default();
        for line in refs.lines().map(str::trim) {
            if let Some(b) = line.strip_prefix("refs/heads/") {
                out.local.push(b.to_owned());
            } else if let Some(r) = line.strip_prefix("refs/remotes/")
                && !r.ends_with("/HEAD")
            {
                out.remote.push(r.to_owned());
            }
        }
        for block in worktrees.split("\n\n") {
            let mut path = None;
            let mut commit = None;
            let mut branch = None;
            let mut prunable = false;
            for line in block.lines() {
                if let Some(p) = line.strip_prefix("worktree ") {
                    // Git for Windows lists `D:/src/app`; use native separators.
                    #[cfg(windows)]
                    let p = p.replace('/', "\\");
                    path = Some(PathBuf::from(p));
                } else if let Some(c) = line.strip_prefix("HEAD ") {
                    commit = Some(c.get(..7).unwrap_or(c).to_owned());
                } else if let Some(b) = line.strip_prefix("branch ") {
                    branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
                } else if line == "prunable" || line.starts_with("prunable ") {
                    prunable = true;
                }
            }
            if let Some(path) = path {
                let head = branch.map(Head::Branch).or(commit.map(Head::Detached));
                out.worktrees.push(Worktree { path, head, prunable });
            }
        }
        out
    }

    /// What making a worktree for `branch` would do.
    pub fn plan(&self, branch: &str) -> Plan {
        // Also a worktree whose folder is gone: git refuses until it is pruned.
        if let Some(w) = self.worktrees.iter().find(|w| matches!(&w.head, Some(Head::Branch(b)) if b == branch)) {
            return Plan::CheckedOut(w.path.clone());
        }
        if self.local.iter().any(|b| b == branch) {
            return Plan::Existing;
        }
        // Like `git checkout <branch>`: track a remote's branch of that name,
        // preferring origin when several remotes have one.
        let suffix = format!("/{branch}");
        let remotes: Vec<&String> = self
            .remote
            .iter()
            .filter(|r| r.strip_suffix(&suffix).is_some_and(|remote| !remote.is_empty() && !remote.contains('/')))
            .collect();
        let pick = match remotes.as_slice() {
            [one] => Some(*one),
            many => many.iter().copied().find(|r| r.starts_with("origin/")),
        };
        match pick {
            Some(r) => Plan::Track(r.clone()),
            None => Plan::NewBranch,
        }
    }
}

/// Whether `path` is `dir` or inside it, compared like [`same_path`].
pub fn is_within(path: &Path, dir: &Path) -> bool {
    let (path, dir) = (path_key(path), path_key(dir));
    path == dir || path.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('/'))
}

/// A path as a string that compares equal for the same directory.
fn path_key(p: &Path) -> String {
    let s = normalize(p).to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/');
    if cfg!(windows) { s.to_lowercase() } else { s.to_owned() }
}

/// Whether two paths are the same without asking the disk: git writes
/// `D:/src/app`, Windows `d:\src\app\`.
pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// A branch name made safe for a folder name: `feature/login` -> `feature-login`.
pub fn slug(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.trim().chars() {
        let keep = c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
        if keep {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches(['-', '.']);
    if out.is_empty() { "worktree".to_owned() } else { out.to_owned() }
}

/// Resolves `.` and `..` without touching the disk (unlike `canonicalize`,
/// which yields `\\?\` paths on Windows).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The git program: `git` on PATH or, on Windows, the one in TerminalRooster's own bash.
pub(crate) fn git_program() -> PathBuf {
    #[cfg(windows)]
    if !crate::session::shell::find_in_path("git.exe")
        && let Some(exe) = crate::session::bundled_bash::install_dir().map(|d| d.join("cmd").join("git.exe"))
        && exe.is_file()
    {
        return exe;
    }
    PathBuf::from("git")
}

/// How long a command that talks to a remote may run. It can wait on the
/// network, or on a login: the person answering a password prompt (see
/// [`crate::askpass`]), or a prompt nobody sees when no front end shows them.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(300);

/// git in `dir`, without a console, never asking anything on a terminal.
/// It can't ask for passwords either, unless [`let_ask`] lets it.
fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(git_program());
    cmd.arg("-C").arg(dir);
    // Git for Windows refuses paths past 260 characters unless told
    // otherwise ("Filename too long"). Build tools make such paths: a
    // worktree holding them lost its place in git but kept its folder when
    // removed, and new files that deep were not counted as changes.
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args(args)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        // A merging pull takes git's message instead of opening an editor.
        .env("GIT_MERGE_AUTOEDIT", "no");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::session::shell::CREATE_NO_WINDOW);
    }
    tracing::debug!(dir = %dir.display(), ?args, "running git");
    cmd
}

/// Lets git (and the ssh it runs) ask for passwords and passphrases in the
/// app (see [`crate::askpass`]). Only for commands that run off the UI
/// thread, which has to be free to show the question.
fn let_ask(mut cmd: Command) -> Command {
    crate::askpass::let_ask(&mut cmd);
    cmd
}

fn spawn_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "git is not installed (or not on PATH)".into()
    } else {
        format!("could not run git: {e}")
    }
}

/// git's output when it succeeded, else what it said went wrong: its last
/// lines, or with `every_line` all of them (for a command about many
/// things, such as deleting several branches, which says which failed).
fn outcome(
    args: &[&str],
    status: std::process::ExitStatus,
    stdout: &[u8],
    stderr: &[u8],
    every_line: bool,
) -> Result<String, String> {
    if status.success() {
        return Ok(String::from_utf8_lossy(stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(stderr);
    let message = if every_line { error_lines(&stderr).join("\n") } else { error_message(&stderr) };
    Err(if message.is_empty() { format!("git {} failed ({status})", args.join(" ")) } else { message })
}

/// Runs git in `dir`; returns its output, or what it said went wrong.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git(dir, args, false)
}

/// Like [`git`], with git's messages in English, for a caller that reads
/// them.
fn git_in_english(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = command(dir, args).env("LC_ALL", "C").output().map_err(spawn_error)?;
    outcome(args, out.status, &out.stdout, &out.stderr, false)
}

/// Like [`git`], but a failure keeps every line git wrote (but hints), for
/// a command about many things at once.
fn git_each(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git(dir, args, true)
}

/// What a thread that ran git returned; one that panicked counts as failing.
fn joined<T>(thread: std::thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
    thread.join().unwrap_or_else(|_| Err("reading from git failed".into()))
}

fn run_git(dir: &Path, args: &[&str], every_line: bool) -> Result<String, String> {
    let out = command(dir, args).output().map_err(spawn_error)?;
    outcome(args, out.status, &out.stdout, &out.stderr, every_line)
}

/// Like [`git`], for commands that talk to a remote: they may ask for a
/// login (see [`let_ask`]), and are stopped after [`REMOTE_TIMEOUT`].
fn git_remote(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git_remote(dir, args, false)
}

/// Like [`git_remote`], keeping every line of a failure, as [`git_each`] does.
fn git_remote_each(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git_remote(dir, args, true)
}

fn run_git_remote(dir: &Path, args: &[&str], every_line: bool) -> Result<String, String> {
    let mut child =
        let_ask(command(dir, args)).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(spawn_error)?;
    // Both pipes are read on threads, so a full pipe can't stall git.
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    }
    let (stdout, stderr) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let deadline = Instant::now() + REMOTE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                // The readers are left alone: a helper git started (ssh, a
                // credential prompt) may still hold the pipes open.
                return Err(format!(
                    "git {} took longer than {} minutes and was stopped. It may be waiting for a login; try it \
                     in a terminal.",
                    args[0],
                    REMOTE_TIMEOUT.as_secs() / 60
                ));
            }
            Err(e) => return Err(format!("could not run git: {e}")),
        }
    };
    let (stdout, stderr) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
    outcome(args, status, &stdout, &stderr, every_line)
}

/// What went wrong, from git's error output: its last lines ("error: …",
/// "fatal: …"; progress comes before), without the "hint:" advice git
/// appends, which would push the error itself out of view.
fn error_message(stderr: &str) -> String {
    let lines = error_lines(stderr);
    lines[lines.len().saturating_sub(3)..].join("\n")
}

/// The lines of git's error output, but blank ones and "hint:" advice.
fn error_lines(stderr: &str) -> Vec<&str> {
    stderr.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("hint:")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn finds_the_branch_of_a_main_worktree_from_a_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        write(&root.join(".git/HEAD"), "ref: refs/heads/feature/login\n");
        std::fs::create_dir_all(root.join("src/deep")).unwrap();

        let status = Status::of(&root.join("src/deep")).unwrap();
        assert_eq!(status.repo.worktree, root);
        assert_eq!(status.head, Some(Head::Branch("feature/login".into())));
        assert!(!status.repo.is_linked());
        assert_eq!(status.repo.main_worktree(), Some(root.clone()));
        assert_eq!(Status::of(dir.path()), None);
    }

    #[test]
    fn follows_a_linked_worktree_to_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("app");
        let linked = dir.path().join("app-fix");
        write(&main.join(".git/HEAD"), "ref: refs/heads/main\n");
        let admin = main.join(".git/worktrees/app-fix");
        write(&admin.join("HEAD"), "0123456789abcdef0123456789abcdef01234567\n");
        write(&admin.join("commondir"), "../..\n");
        // Git for Windows writes forward slashes.
        write(&linked.join(".git"), &format!("gitdir: {}\n", admin.display().to_string().replace('\\', "/")));

        let status = Status::of(&linked).unwrap();
        assert_eq!(status.head, Some(Head::Detached("0123456".into())));
        assert!(status.repo.is_linked());
        assert_eq!(status.repo.common_dir, main.join(".git"));
        assert_eq!(status.repo.main_worktree(), Some(main.clone()));
        // Named after the main working tree, beside the linked one.
        assert_eq!(status.repo.suggest_worktree_path("feature/x"), Some(dir.path().join("app-feature-x")));
    }

    #[test]
    fn relative_gitdir_is_resolved_against_the_dot_git_file() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".git/modules/lib/HEAD"), "ref: refs/heads/dev\n");
        write(&dir.path().join("lib/.git"), "gitdir: ../.git/modules/lib\n");
        let repo = Repo::discover(&dir.path().join("lib")).unwrap();
        assert_eq!(repo.git_dir, dir.path().join(".git").join("modules").join("lib"));
        assert_eq!(repo.head(), Some(Head::Branch("dev".into())));
    }

    #[test]
    fn suggested_paths_are_free_and_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        write(&root.join(".git/HEAD"), "ref: refs/heads/main\n");
        let repo = Repo::discover(&root).unwrap();
        assert_eq!(repo.suggest_worktree_path("fix"), Some(dir.path().join("app-fix")));
        std::fs::create_dir(dir.path().join("app-fix")).unwrap();
        assert_eq!(repo.suggest_worktree_path("fix"), Some(dir.path().join("app-fix-2")));
    }

    #[test]
    fn sessions_keep_their_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        write(&root.join(".git/HEAD"), "ref: refs/heads/main\n");
        std::fs::create_dir_all(root.join("crates/core")).unwrap();
        let other = dir.path().join("app-fix");
        std::fs::create_dir_all(other.join("crates/core")).unwrap();
        let repo = Repo::discover(&root).unwrap();
        assert_eq!(repo.same_place_in(&root.join("crates/core"), &other), other.join("crates/core"));
        assert_eq!(repo.same_place_in(&root, &other), other);
        std::fs::create_dir_all(root.join("only-here")).unwrap();
        assert_eq!(repo.same_place_in(&root.join("only-here"), &other), other);
    }

    #[test]
    fn status_entries_skip_where_a_renamed_file_was() {
        let out = "R  new name.rs\0old.rs\0 M src/a b.rs\0MM both.rs\0?? new folder/\0";
        let entries: Vec<(char, char, &str)> =
            status_entries(out).iter().map(|e| (e.staged, e.unstaged, e.path)).collect();
        let expected =
            [('R', ' ', "new name.rs"), (' ', 'M', "src/a b.rs"), ('M', 'M', "both.rs"), ('?', '?', "new folder/")];
        assert_eq!(entries, expected);
        assert!(status_entries("").is_empty());
    }

    #[test]
    fn same_paths() {
        assert!(same_path(Path::new("/src/app/"), Path::new("/src/./app")));
        assert!(!same_path(Path::new("/src/app"), Path::new("/src/app-x")));
        if cfg!(windows) {
            assert!(same_path(Path::new("D:/src/App"), Path::new(r"d:\src\app\")));
        }
    }

    #[test]
    fn within() {
        let dir = Path::new("/src/app-x");
        assert!(is_within(Path::new("/src/app-x"), dir));
        assert!(is_within(Path::new("/src/app-x/crates/core/"), dir));
        assert!(!is_within(Path::new("/src/app-xy"), dir), "a sibling with a longer name");
        assert!(!is_within(Path::new("/src"), dir));
        if cfg!(windows) {
            assert!(is_within(Path::new(r"d:\Src\APP-X\lib"), Path::new("D:/src/app-x")));
        }
    }

    #[test]
    fn error_messages_leave_out_hints() {
        let rejected = "To ../remote.git\n ! [rejected]        main -> main (fetch first)\n\
                        error: failed to push some refs to '../remote.git'\n\
                        hint: Updates were rejected because the remote contains work that you do not\n\
                        hint: have locally.\n";
        assert_eq!(
            error_message(rejected),
            "To ../remote.git\n! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to \
             '../remote.git'"
        );
        assert_eq!(
            error_message("Counting objects: 1\nfatal: not a git repository\n"),
            "Counting objects: 1\nfatal: not a git repository"
        );
        assert_eq!(error_message("hint: only advice\n"), "");
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("feature/login"), "feature-login");
        assert_eq!(slug("  fix: the  thing "), "fix-the-thing");
        assert_eq!(slug("v1.2"), "v1.2");
        assert_eq!(slug("///"), "worktree");
    }

    #[test]
    fn plans() {
        let refs = "refs/heads/main\nrefs/heads/wip\nrefs/remotes/origin/HEAD\nrefs/remotes/origin/main\n\
                    refs/remotes/origin/shared\nrefs/remotes/fork/shared\nrefs/remotes/fork/only-fork\n";
        let list = "worktree D:/src/app\nHEAD abcdef0123\nbranch refs/heads/main\n\n\
                    worktree D:/src/app-old\nHEAD 0123456789\ndetached\n\n\
                    worktree D:/src/app-gone\nHEAD 0123456789\nbranch refs/heads/gone\nprunable gitdir file points to \
                    non-existent location\n\n";
        let b = Branches::parse(refs, list);
        assert_eq!(b.local, vec!["main", "wip"]);
        let main = Worktree { path: "D:/src/app".into(), head: Some(Head::Branch("main".into())), prunable: false };
        let old =
            Worktree { path: "D:/src/app-old".into(), head: Some(Head::Detached("0123456".into())), prunable: false };
        let gone = Worktree { path: "D:/src/app-gone".into(), head: Some(Head::Branch("gone".into())), prunable: true };
        assert_eq!(b.worktrees, vec![main, old, gone.clone()]);
        assert!(!gone.usable());
        assert_eq!(b.plan("main"), Plan::CheckedOut("D:/src/app".into()));
        assert_eq!(b.plan("gone"), Plan::CheckedOut("D:/src/app-gone".into()));
        assert_eq!(b.plan("wip"), Plan::Existing);
        assert_eq!(b.plan("shared"), Plan::Track("origin/shared".into()));
        assert_eq!(b.plan("only-fork"), Plan::Track("fork/only-fork".into()));
        assert_eq!(b.plan("new"), Plan::NewBranch);
        // "fork/only-fork" names a remote branch; as a local name it is new.
        assert_eq!(b.plan("fork/only-fork"), Plan::NewBranch);
    }

    /// The real thing, when git is installed.
    #[test]
    fn adds_worktrees_with_git() {
        let dir = tempfile::tempdir().unwrap();
        // git names folders with links resolved: macOS's temporary folder is
        // under one (`/var` is `/private/var`).
        let root = dir.path().canonicalize().unwrap().join("app");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| git(&root, args);
        if run(&["init", "-q", "-b", "main"]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        run(&[&who[..], &["commit", "-q", "--allow-empty", "-m", "first"]].concat()).unwrap();
        let repo = Repo::discover(&root).unwrap();

        let path = repo.suggest_worktree_path("feature/one").unwrap();
        let branches = repo.branches().unwrap();
        assert_eq!(branches.plan("feature/one"), Plan::NewBranch);
        repo.add_worktree(&path, "feature/one", &Plan::NewBranch, None).unwrap();
        let status = Status::of(&path).unwrap();
        assert_eq!(status.head, Some(Head::Branch("feature/one".into())));
        assert!(status.repo.is_linked());
        assert_eq!(status.repo.main_worktree(), Some(root.clone()));

        // Now checked out there; a second worktree for it is refused by git.
        let branches = repo.branches().unwrap();
        assert!(matches!(branches.plan("feature/one"), Plan::CheckedOut(_)));
        let again = dir.path().join("again");
        let err = repo.add_worktree(&again, "feature/one", &Plan::Existing, None).unwrap_err();
        assert!(!err.is_empty());

        // An existing branch that isn't checked out anywhere.
        run(&["branch", "two"]).unwrap();
        let two = repo.suggest_worktree_path("two").unwrap();
        assert_eq!(repo.branches().unwrap().plan("two"), Plan::Existing);
        repo.add_worktree(&two, "two", &Plan::Existing, None).unwrap();
        assert_eq!(Status::of(&two).unwrap().head, Some(Head::Branch("two".into())));
    }

    /// A new branch started from a remote's branch does not track it, so its
    /// first push gives it its own upstream. With git installed.
    #[test]
    fn new_branches_from_a_remote_track_nothing_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote.git");
        if git(dir.path(), &["init", "-q", "--bare", "-b", "main", &remote.to_string_lossy()]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        let root = dir.path().join("app");
        git(dir.path(), &["clone", "-q", &remote.to_string_lossy(), &root.to_string_lossy()]).unwrap();
        for (key, value) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            git(&root, &["config", key, value]).unwrap();
        }
        git(&root, &["switch", "-q", "-C", "main"]).unwrap();
        git(&root, &["commit", "-q", "--allow-empty", "-m", "first"]).unwrap();
        git(&root, &["push", "-q", "-u", "origin", "main"]).unwrap();
        let repo = Repo::discover(&root).unwrap();

        let path = repo.suggest_worktree_path("fix").unwrap();
        repo.add_worktree(&path, "fix", &Plan::NewBranch, Some("origin/main")).unwrap();
        let fix = Repo::discover(&path).unwrap();
        assert_eq!(fix.head_commit(), repo.head_commit());
        let t = fix.tracking(false, 50, None).unwrap();
        assert_eq!((t.remote.as_deref(), t.upstream.as_deref()), (Some("origin"), None));
        assert_eq!(fix.push().unwrap(), "Pushed fix to origin, which it now tracks.");
    }

    #[test]
    fn parses_the_log() {
        let out = "aaaa1111\u{1f}aaaa1\u{1f}Ann\u{1f}1700000000\u{1f}HEAD -> refs/heads/main, \
                   refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1, refs/heads/fix/a\
                   \u{1f}bbbb2222 cccc3333\u{1f}Add: a thing\u{1e}\n\
                   bbbb2222\u{1f}bbbb2\u{1f}Bo B\u{1f}1690000000\u{1f}\u{1f}cccc3333\u{1f}Fix: x, y\u{1e}\n\
                   cccc3333\u{1f}cccc3\u{1f}Cy\u{1f}1680000000\u{1f}HEAD, refs/stash\u{1f}\u{1f}First\u{1e}\n";
        let log = parse_log(out);
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].refs, vec!["main", "origin/main", "tag: v1", "fix/a"]);
        assert_eq!(log[0].branches, vec!["main", "fix/a"]);
        assert!(log[0].head && log[0].merge);
        assert_eq!((log[0].short.as_str(), log[0].author.as_str(), log[0].time), ("aaaa1", "Ann", 1_700_000_000));
        assert_eq!(log[1].subject, "Fix: x, y");
        assert!(log[1].refs.is_empty() && !log[1].head && !log[1].merge);
        // Detached there.
        assert!(log[2].head && log[2].branches.is_empty());
        assert_eq!(log[2].refs, vec!["refs/stash"]);
        assert!(parse_log("").is_empty());
    }

    /// The log and its stamp follow new commits, with git installed.
    #[test]
    fn log_follows_commits_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| git(&root, args);
        if run(&["init", "-q", "-b", "main"]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        let who = ["-c", "user.name=Tess", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        let commit = |msg: &str| run(&[&who[..], &["commit", "-q", "--allow-empty", "-m", msg]].concat()).unwrap();
        let repo = Repo::discover(&root).unwrap();
        assert_eq!(repo.log(false, 50).unwrap(), Vec::new(), "no commits yet");

        commit("first");
        let stamp = repo.ref_stamp();
        assert_eq!(repo.ref_stamp(), stamp, "nothing moved");
        let log = repo.log(false, 50).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!((log[0].subject.as_str(), log[0].author.as_str()), ("first", "Tess"));
        assert_eq!(log[0].refs, vec!["main"]);
        assert_eq!(log[0].branches, vec!["main"]);
        assert!(log[0].head);

        commit("second");
        assert_ne!(repo.ref_stamp(), stamp);
        assert_eq!(repo.log(false, 50).unwrap()[0].subject, "second");
        assert_eq!(repo.log(false, 1).unwrap().len(), 1);

        // A new remote changes it too, though no ref moved.
        let stamp = repo.ref_stamp();
        run(&["remote", "add", "fork", "../fork.git"]).unwrap();
        assert_ne!(repo.ref_stamp(), stamp);

        // A commit on another branch shows only in the log of every branch.
        run(&["switch", "-q", "-c", "side"]).unwrap();
        commit("on side");
        run(&["switch", "-q", "main"]).unwrap();
        let here: Vec<String> = repo.log(false, 50).unwrap().into_iter().map(|c| c.subject).collect();
        assert_eq!(here, vec!["second", "first"]);
        // Commits made within one second come in no particular order.
        let all = repo.log(true, 50).unwrap();
        let find = |subject: &str| all.iter().find(|c| c.subject == subject).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(find("on side").refs, vec!["side"]);
        assert!(!find("on side").head && find("second").head);

        // Packed refs still resolve.
        run(&["pack-refs", "--all"]).unwrap();
        assert_eq!(repo.head_commit(), Some(find("second").id.clone()));
    }

    /// Removing a worktree keeps its changes unless forced, with git installed.
    #[test]
    fn removes_worktrees_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| git(&root, args);
        if run(&["init", "-q", "-b", "main"]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        run(&[&who[..], &["commit", "-q", "--allow-empty", "-m", "first"]].concat()).unwrap();
        let repo = Repo::discover(&root).unwrap();
        let path = repo.suggest_worktree_path("fix").unwrap();
        repo.add_worktree(&path, "fix", &Plan::NewBranch, None).unwrap();
        assert_eq!(repo.changes(&path), Ok(0));

        // Removing from the worktree's own Repo works too: git runs in the main one.
        let inside = Repo::discover(&path).unwrap();
        std::fs::write(path.join("notes.txt"), "draft").unwrap();
        assert_eq!(repo.changes(&path), Ok(1));
        assert!(inside.remove_worktree(&path, false).is_err(), "a new file keeps it");
        assert!(path.join("notes.txt").is_file());

        inside.remove_worktree(&path, true).unwrap();
        assert!(!path.exists());
        let branches = repo.branches().unwrap();
        assert_eq!(branches.worktrees.len(), 1);
        assert!(branches.local.contains(&"fix".to_owned()), "the branch is kept");
    }

    /// A folder nested past the 260 characters Windows allowed a path for
    /// long, as build tools leave them.
    fn deep_folder(top: &Path) -> PathBuf {
        let deep = (1..=12).fold(top.to_path_buf(), |p, i| p.join(format!("a_rather_long_folder_name_{i}")));
        assert!(deep.as_os_str().len() > 300, "{}", deep.display());
        deep
    }

    /// Paths past that length are counted as changes, and go with the
    /// worktree: git on Windows refuses them unless told otherwise, and then
    /// forgets the worktree but leaves its folder. With git installed.
    #[test]
    fn removes_worktrees_with_long_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| git(&root, args);
        if run(&["init", "-q", "-b", "main"]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        write(&root.join(".gitignore"), "build/\n");
        run(&["add", "."]).unwrap();
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        run(&[&who[..], &["commit", "-q", "-m", "first"]].concat()).unwrap();
        let repo = Repo::discover(&root).unwrap();
        let path = repo.suggest_worktree_path("fix").unwrap();
        repo.add_worktree(&path, "fix", &Plan::NewBranch, None).unwrap();

        // Ignored ones, such as a build's output, are no changes.
        write(&deep_folder(&path.join("build")).join("out.bin"), "built");
        assert_eq!(repo.changes(&path), Ok(0));
        // New work is, however deep.
        let notes = deep_folder(&path.join("notes")).join("draft.txt");
        write(&notes, "draft");
        assert_eq!(repo.changes(&path), Ok(1));
        assert!(repo.remove_worktree(&path, false).is_err(), "a new file keeps it");
        assert!(notes.is_file());

        repo.remove_worktree(&path, true).unwrap();
        assert!(!path.exists());
        assert_eq!(repo.has_worktree(&path), Ok(false));

        // What an earlier removal left of such a folder goes too.
        write(&deep_folder(&path.join("build")).join("out.bin"), "built");
        repo.remove_leftover(&path).unwrap();
        assert!(!path.exists());
    }

    /// On Windows a program working in a worktree's folder keeps git from
    /// deleting all of it, but git forgets the worktree anyway; the rest goes
    /// once the program is ended. With git installed.
    #[cfg(windows)]
    #[test]
    fn removes_what_a_busy_worktree_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| git(&root, args);
        if run(&["init", "-q", "-b", "main"]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        run(&[&who[..], &["commit", "-q", "--allow-empty", "-m", "first"]].concat()).unwrap();
        let repo = Repo::discover(&root).unwrap();
        let path = repo.suggest_worktree_path("fix").unwrap();
        repo.add_worktree(&path, "fix", &Plan::NewBranch, None).unwrap();
        assert!(repo.remove_leftover(&path).unwrap_err().contains("still a worktree"));
        assert!(path.join(".git").exists());

        // A program in a subfolder, started by a shell that is gone at once.
        let sub = path.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::process::Command::new("cmd")
            .args(["/c", "start", "", "/b", "ping", "-n", "60", "127.0.0.1"])
            .current_dir(&sub)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        let found = crate::detect::processes_in(&path, &[]);
        assert!(found.iter().any(|p| p.name.eq_ignore_ascii_case("ping.exe")), "{found:?}");

        assert!(repo.remove_worktree(&path, true).is_err());
        assert!(sub.exists());
        assert_eq!(repo.has_worktree(&path), Ok(false), "git forgets it anyway");
        assert!(repo.remove_leftover(&path).is_err(), "still in use");

        let ended = crate::detect::end_processes(&found);
        assert_eq!(ended.len(), found.len());
        assert!(crate::detect::wait_for_exit(&ended, std::time::Duration::from_secs(10)));
        repo.remove_leftover(&path).unwrap();
        assert!(!path.exists());
    }

    /// Push, pull and tracking against a bare repository standing in for a
    /// remote, with git installed.
    #[test]
    fn pushes_and_pulls_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote.git");
        if git(dir.path(), &["init", "-q", "--bare", "-b", "main", &remote.to_string_lossy()]).is_err() {
            eprintln!("git not available; skipping");
            return;
        }
        // A clone with its own identity, so commits and rebases work anywhere.
        let clone = |name: &str| {
            let path = dir.path().join(name);
            git(dir.path(), &["clone", "-q", &remote.to_string_lossy(), &path.to_string_lossy()]).unwrap();
            for (key, value) in [("user.name", name), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
                git(&path, &["config", key, value]).unwrap();
            }
            git(&path, &["switch", "-q", "-C", "main"]).unwrap();
            Repo::discover(&path).unwrap()
        };
        let commit = |repo: &Repo, msg: &str| {
            git(&repo.worktree, &["commit", "-q", "--allow-empty", "-m", msg]).unwrap();
            repo.head_commit().unwrap()
        };
        let subjects =
            |repo: &Repo| -> Vec<String> { repo.log(false, 50).unwrap().into_iter().map(|c| c.subject).collect() };

        let a = clone("a");
        let one = commit(&a, "one");
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.remote.as_deref(), t.upstream.as_deref()), (Some("origin"), None));
        assert_eq!(t.unpushed, HashSet::from([one.clone()]));
        assert!(a.pull(true).unwrap_err().contains("push it first"));

        // The first push sets the upstream.
        assert_eq!(a.push().unwrap(), "Pushed main to origin, which it now tracks.");
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.upstream.as_deref(), t.ahead, t.behind), (Some("origin/main"), 0, 0));
        assert!(t.unpushed.is_empty());

        // Someone else pushes; a's own commit is then rejected until it pulls.
        let b = clone("b");
        commit(&b, "two");
        assert_eq!(b.push().unwrap(), "Pushed main to origin/main.");
        let three = commit(&a, "three");
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.ahead, t.behind), (1, 0), "a has not fetched yet");
        assert_eq!(t.unpushed, HashSet::from([three]));
        let err = a.push().unwrap_err();
        assert!(err.contains("rejected") && !err.contains("hint:"), "{err}");
        git(&a.worktree, &["fetch", "-q"]).unwrap();
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.ahead, t.behind), (1, 1), "once fetched");

        // Rebasing keeps the history a line: three now sits on two.
        assert_eq!(a.pull(true).unwrap(), "Pulled origin/main and rebased main on it.");
        assert_eq!(subjects(&a), vec!["three", "two", "one"]);
        assert_eq!(a.pull(true).unwrap(), "main is up to date with origin/main.");
        a.push().unwrap();

        // Without rebasing, a pull merges.
        b.pull(true).unwrap();
        commit(&b, "four");
        b.push().unwrap();
        commit(&a, "five");
        assert_eq!(a.pull(false).unwrap(), "Pulled origin/main into main.");
        let parents = git(&a.worktree, &["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "a merge commit has two parents");
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.ahead, t.behind, t.unpushed.len()), (2, 0, 2));

        // Detached where origin is: the two after it, on main, are not pushed.
        git(&a.worktree, &["switch", "-q", "--detach", "origin/main"]).unwrap();
        let left = a.detached_from();
        assert_eq!(left.as_deref(), Some("main"));
        assert!(a.tracking(false, 50, None).unwrap().unpushed.is_empty(), "HEAD's own are");
        assert_eq!(a.tracking(false, 50, left.as_deref()).unwrap().unpushed.len(), 2);
        git(&a.worktree, &["switch", "-q", "main"]).unwrap();

        // No remote, or no branch: nothing to push.
        let lone = dir.path().join("lone");
        git(dir.path(), &["init", "-q", "-b", "main", &lone.to_string_lossy()]).unwrap();
        let lone = Repo::discover(&lone).unwrap();
        assert_eq!(lone.tracking(false, 50, None).unwrap(), Tracking::default());
        assert!(lone.push().unwrap_err().contains("no remote"));
        git(&a.worktree, &["switch", "-q", "--detach"]).unwrap();
        assert!(a.push().unwrap_err().contains("Not on a branch"));
    }

    /// A bare repository in `dir` standing in for a remote; `None` without git.
    fn bare(dir: &Path, name: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        git(dir, &["init", "-q", "--bare", "-b", "main", &path.to_string_lossy()]).ok()?;
        Some(path)
    }

    /// A clone of `remote` in `dir`, on `main`, with its own identity.
    fn clone_repo(dir: &Path, remote: &Path, name: &str) -> Repo {
        let path = dir.join(name);
        git(dir, &["clone", "-q", &remote.to_string_lossy(), &path.to_string_lossy()]).unwrap();
        for (key, value) in [("user.name", name), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            git(&path, &["config", key, value]).unwrap();
        }
        git(&path, &["switch", "-q", "-C", "main"]).unwrap();
        Repo::discover(&path).unwrap()
    }

    /// A branch set to use a remote that does not have it yet is pushed
    /// there, not to origin. With git installed.
    #[test]
    fn pushes_to_the_remote_a_branch_is_set_to_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let Some(origin) = bare(dir.path(), "origin.git") else {
            eprintln!("git not available; skipping");
            return;
        };
        let fork = bare(dir.path(), "fork.git").unwrap();
        let a = clone_repo(dir.path(), &origin, "a");
        git(&a.worktree, &["commit", "-q", "--allow-empty", "-m", "one"]).unwrap();
        a.push().unwrap();
        git(&a.worktree, &["remote", "add", "fork", &fork.to_string_lossy()]).unwrap();
        git(&a.worktree, &["config", "branch.main.remote", "fork"]).unwrap();

        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.remote.as_deref(), t.upstream.as_deref()), (Some("fork"), None));
        assert_eq!(a.push().unwrap(), "Pushed main to fork, which it now tracks.");
        let t = a.tracking(false, 50, None).unwrap();
        assert_eq!((t.remote.as_deref(), t.upstream.as_deref()), (Some("fork"), Some("fork/main")));
    }

    /// Moving a branch from one remote to another, with git installed.
    #[test]
    fn switches_remotes_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let Some(origin) = bare(dir.path(), "origin.git") else {
            eprintln!("git not available; skipping");
            return;
        };
        let fork = bare(dir.path(), "fork.git").unwrap();
        let a = clone_repo(dir.path(), &origin, "a");
        let run = |args: &[&str]| git(&a.worktree, args).unwrap();
        run(&["commit", "-q", "--allow-empty", "-m", "one"]);
        a.push().unwrap();
        run(&["remote", "add", "fork", &fork.to_string_lossy()]);
        let standing = || {
            let t = a.tracking(false, 50, None).unwrap();
            (t.remote.unwrap(), t.upstream, t.ahead, t.behind)
        };

        // fork has no main yet; the first push makes it.
        assert_eq!(a.use_remote("fork").unwrap(), "main now uses fork, which has no main branch yet: Push makes it.");
        assert_eq!(standing(), ("fork".into(), None, 0, 0));
        assert_eq!(a.push().unwrap(), "Pushed main to fork, which it now tracks.");

        // Back on origin, a commit made meanwhile is counted at once.
        run(&["commit", "-q", "--allow-empty", "-m", "two"]);
        assert_eq!(a.use_remote("origin").unwrap(), "main now pulls from and pushes to origin/main.");
        assert_eq!(standing(), ("origin".into(), Some("origin/main".into()), 1, 0));

        // A remote that can't be fetched leaves the branch as it was.
        run(&["remote", "add", "gone", &dir.path().join("gone.git").to_string_lossy()]);
        let err = a.use_remote("gone").unwrap_err();
        assert!(err.starts_with("Could not fetch gone, so main was left as it was.\n"), "{err}");
        assert_eq!(standing().0, "origin");

        // A branch tracking another name keeps tracking that name.
        run(&["switch", "-q", "-c", "feature", "--track", "origin/main"]);
        assert_eq!(a.use_remote("fork").unwrap(), "feature now pulls from and pushes to fork/main.");

        run(&["switch", "-q", "--detach"]);
        assert!(a.use_remote("origin").unwrap_err().contains("Not on a branch"));
    }

    #[test]
    fn reads_remote_urls() {
        let remote = |name: &str| Remote { name: name.into(), url: String::new(), push_url: None };
        let mut remotes = vec![remote("origin"), remote("my.fork"), remote("bare")];
        let out = "remote.origin.url\nhttps://example.com/a.git\0remote.my.fork.url\nD:/My Repos/b.git\0\
                   remote.my.fork.pushurl\ngit@example.com:me/b.git\0remote.origin.url\nsecond\0\
                   remote.gone.url\nx\0";
        fill_remote_urls(&mut remotes, out);
        assert_eq!(remotes[0].url, "https://example.com/a.git", "the first URL counts");
        assert_eq!(remotes[0].push_url, None);
        assert_eq!(remotes[1].url, "D:/My Repos/b.git");
        assert_eq!(remotes[1].push_url.as_deref(), Some("git@example.com:me/b.git"));
        assert_eq!(remotes[2], remote("bare"));
    }

    /// Remotes and their URLs, with git installed.
    #[test]
    fn lists_remotes_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let Some(origin) = bare(dir.path(), "origin.git") else {
            eprintln!("git not available; skipping");
            return;
        };
        let a = clone_repo(dir.path(), &origin, "a");
        let run = |args: &[&str]| git(&a.worktree, args).unwrap();
        run(&["remote", "add", "fork", "../fork.git"]);
        run(&["remote", "set-url", "--push", "fork", "git@example.com:me/fork.git"]);
        // Shown as set, not as rewritten.
        run(&["config", "url.https://example.com/.insteadOf", "ex:"]);
        run(&["remote", "add", "ex", "ex:x.git"]);

        let remotes = a.remotes().unwrap();
        let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["ex", "fork", "origin"]);
        assert_eq!(remotes[0].url, "ex:x.git");
        assert_eq!(remotes[1].url, "../fork.git");
        assert_eq!(remotes[1].push_url.as_deref(), Some("git@example.com:me/fork.git"));
        assert!(remotes[2].url.ends_with("origin.git"), "{}", remotes[2].url);
        assert_eq!(a.tracking(false, 50, None).unwrap().remotes, remotes);

        // Adding and changing them.
        a.add_remote("up", "https://example.com/up.git").unwrap();
        assert!(a.add_remote("up", "x").unwrap_err().contains("already exists"));
        assert!(a.add_remote("a b", "x").unwrap_err().contains("not a valid remote name"));
        a.set_remote_url("fork", "https://example.com/fork.git").unwrap();
        assert!(a.set_remote_url("nope", "x").unwrap_err().contains("No such remote"));
        let remotes = a.remotes().unwrap();
        let find = |name: &str| remotes.iter().find(|r| r.name == name).unwrap();
        assert_eq!(find("up").url, "https://example.com/up.git");
        assert_eq!(find("fork").url, "https://example.com/fork.git");
        assert_eq!(find("fork").push_url.as_deref(), Some("git@example.com:me/fork.git"), "kept");

        let lone = dir.path().join("lone");
        git(dir.path(), &["init", "-q", &lone.to_string_lossy()]).unwrap();
        assert_eq!(Repo::discover(&lone).unwrap().remotes().unwrap(), Vec::new());
    }
}
